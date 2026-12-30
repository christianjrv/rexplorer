use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_Videos, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows::core::HSTRING;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
}

#[derive(Clone, Debug)]
pub struct Drive {
    /// `C:\`
    pub root: PathBuf,
    pub kind: DriveKind,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DriveDetails {
    pub label: String,
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceKind {
    Home,
    Desktop,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub kind: PlaceKind,
    pub path: PathBuf,
}

/// `root` es como `C:\\`. Tampoco accede al disco.
pub fn drive_kind(root: &str) -> Option<DriveKind> {
    // SAFETY: la cadena vive durante la llamada.
    Some(match unsafe { GetDriveTypeW(&HSTRING::from(root)) } {
        2 => DriveKind::Removable,
        3 | 6 => DriveKind::Fixed,
        4 => DriveKind::Network,
        5 => DriveKind::Optical,
        _ => return None,
    })
}

/// Unidades presentes. No accede a los discos, asi que no despierta a los que duermen.
pub fn drives() -> Vec<Drive> {
    // SAFETY: sin argumentos ni memoria compartida.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let kind = drive_kind(&root)?;
            Some(Drive {
                root: root.into(),
                kind,
            })
        })
        .collect()
}

/// Nombre y espacio de una unidad. Puede bloquear mucho: usar [`crate::run_on_volume`].
pub fn drive_details(root: &Path) -> Option<DriveDetails> {
    let root = HSTRING::from(root.as_os_str());
    let mut label = [0u16; 261];
    let (mut total, mut free) = (0, 0);
    // SAFETY: todos los punteros son validos durante las llamadas.
    unsafe {
        GetVolumeInformationW(&root, Some(&mut label), None, None, None, None).ok()?;
        GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None).ok()?;
    }
    let end = label.iter().position(|&c| c == 0).unwrap_or(label.len());
    Some(DriveDetails {
        label: String::from_utf16_lossy(&label[..end]),
        total,
        free,
    })
}

/// Carpetas personales, en su ubicacion real aunque se hayan movido (por ejemplo, a OneDrive).
pub fn places() -> Vec<Place> {
    [
        (PlaceKind::Home, FOLDERID_Profile),
        (PlaceKind::Desktop, FOLDERID_Desktop),
        (PlaceKind::Downloads, FOLDERID_Downloads),
        (PlaceKind::Documents, FOLDERID_Documents),
        (PlaceKind::Pictures, FOLDERID_Pictures),
        (PlaceKind::Music, FOLDERID_Music),
        (PlaceKind::Videos, FOLDERID_Videos),
    ]
    .into_iter()
    .filter_map(|(kind, id)| {
        // SAFETY: Windows devuelve una cadena terminada en cero que liberamos nosotros.
        let path = unsafe {
            let text = SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY, None).ok()?;
            let path = std::ffi::OsString::from_wide(text.as_wide());
            CoTaskMemFree(Some(text.as_ptr().cast()));
            path.into()
        };
        Some(Place { kind, path })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_drive_and_home() {
        let c = drives()
            .into_iter()
            .find(|d| d.root == Path::new(r"C:\"))
            .unwrap();
        assert_eq!(c.kind, DriveKind::Fixed);
        let details = drive_details(&c.root).unwrap();
        assert!(details.total > details.free && details.free > 0);
        assert!(drive_details(Path::new(r"C:\Windows\no")).is_none());
        let home = places()
            .into_iter()
            .find(|p| p.kind == PlaceKind::Home)
            .unwrap();
        assert_eq!(Some(home.path), std::env::home_dir());
    }
}
