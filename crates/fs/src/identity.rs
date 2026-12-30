//! Reconocer un archivo aunque otro programa le cambie el nombre o lo mueva dentro del disco.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};

use rx_core::Entry;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    ExtendedFileIdType, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_128,
    FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    OpenFileById, VOLUME_NAME_DOS,
};

/// Disco y numero del archivo, que no cambian mientras exista en ese disco.
pub type FileId = [u64; 3];

/// Sin pedir acceso al contenido: no descarga los archivos que estan solo en la nube.
fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(crate::extended(path))
}

pub fn file_id(path: &Path) -> Option<FileId> {
    let file = open(path).ok()?;
    let mut info = FILE_ID_INFO::default();
    // SAFETY: `info` es la estructura que pide `FileIdInfo` y se indica su tamaño.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .ok()?;
    let number = u128::from_le_bytes(info.FileId.Identifier);
    Some([
        info.VolumeSerialNumber,
        number as u64,
        (number >> 64) as u64,
    ])
}

/// Donde esta ahora ese archivo. `known` es cualquier ruta de su mismo disco.
/// Lo que esta en la Papelera tambien se encuentra.
pub fn locate(id: FileId, known: &Path) -> Option<PathBuf> {
    let root: PathBuf = known
        .components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect();
    // La letra puede ser ahora de otro disco.
    if file_id(&root)?[0] != id[0] {
        return None;
    }
    let volume = open(&root).ok()?;
    let number = u128::from(id[1]) | u128::from(id[2]) << 64;
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: ExtendedFileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            ExtendedFileId: FILE_ID_128 {
                Identifier: number.to_le_bytes(),
            },
        },
    };
    // SAFETY: el descriptor vive toda la llamada y el resultado pasa a tener dueño.
    let file = unsafe {
        let handle = OpenFileById(
            HANDLE(volume.as_raw_handle()),
            &descriptor,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .ok()?;
        OwnedHandle::from_raw_handle(handle.0)
    };
    let mut name = vec![0u16; 1024];
    loop {
        // SAFETY: el identificador esta abierto y se pasa el bufer con su longitud.
        let length = unsafe {
            GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut name, VOLUME_NAME_DOS)
        } as usize;
        if length == 0 {
            return None;
        }
        if length < name.len() {
            let text = OsString::from_wide(&name[..length]);
            let text = text.to_string_lossy();
            return Some(match text.strip_prefix(r"\\?\UNC\") {
                Some(share) => format!(r"\\{share}").into(),
                None => text.trim_start_matches(r"\\?\").into(),
            });
        }
        name.resize(length + 1, 0);
    }
}

pub fn in_recycle_bin(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

/// Los datos de un solo archivo, con su ubicacion puesta.
pub fn entry(path: &Path) -> Option<Entry> {
    const SYMLINK: u32 = 0xA000_000C;
    let data = std::fs::symlink_metadata(crate::extended(path)).ok()?;
    let name: Vec<u16> = path.file_name()?.encode_wide().collect();
    let kind = data.file_type();
    let link = kind.is_symlink() || kind.is_symlink_dir();
    let mut entry = Entry::from_utf16(
        &name,
        if data.is_dir() { 0 } else { data.file_size() },
        data.last_write_time(),
        data.file_attributes(),
    )
    .with_reparse_tag(if link { SYMLINK } else { 0 });
    entry.location = path.parent().map(Into::into);
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renamed_file_is_found() {
        let base = std::env::temp_dir().join(format!("rx-identidad-{}", std::process::id()));
        std::fs::create_dir_all(base.join("otra")).unwrap();
        let (old, new) = (base.join("uno.txt"), base.join("otra").join("Dós.txt"));
        std::fs::write(&old, "hola").unwrap();
        let id = file_id(&old).unwrap();
        std::fs::rename(&old, &new).unwrap();
        let found = locate(id, &old).unwrap();
        let data = entry(&new).unwrap();
        let expected = std::fs::canonicalize(&new).unwrap();
        std::fs::remove_file(&new).unwrap();
        let gone = locate(id, &old);
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(
            std::path::absolute(&found).unwrap().file_name(),
            new.file_name()
        );
        assert!(expected.ends_with(found.strip_prefix(r"C:\").unwrap_or(&found)));
        assert_eq!(
            (&*data.name, data.size, data.is_dir()),
            ("Dós.txt", 4, false)
        );
        assert!(gone.is_none());
    }
}
