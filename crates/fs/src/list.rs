use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rx_core::{Direction, Entry, SortBy, sort_entries};
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileFullDirectoryInfo, GetFileInformationByHandleEx,
};

/// Primer bloque pequeño para pintar cuanto antes; el resto, grande para hacer menos viajes.
const FIRST_BLOCK: usize = 16 * 1024;
const BLOCK: usize = 256 * 1024;
/// Cada cuanto se avisa del progreso en carpetas lentas.
const PARTIAL_EVERY: Duration = Duration::from_millis(250);

/// Señal compartida para abandonar un listado.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub enum ListEvent {
    /// Lo leido hasta ahora, ya ordenado. Cada evento sustituye al anterior.
    Partial(Vec<Entry>),
    Done(Vec<Entry>),
}

/// Lee una carpeta por bloques y entrega cada uno a `on_block`.
/// Devuelve `ErrorKind::Interrupted` si se cancela.
pub fn enumerate(
    path: &Path,
    cancel: &Cancel,
    mut on_block: impl FnMut(Vec<Entry>),
) -> io::Result<()> {
    let dir = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(crate::extended(path))?;
    let handle = HANDLE(dir.as_raw_handle());

    // u64 garantiza la alineacion de 8 bytes que exige FILE_FULL_DIR_INFO.
    let mut buffer = vec![0u64; BLOCK / 8];
    let mut size = FIRST_BLOCK;
    loop {
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // SAFETY: `buffer` es valido, escribible y mide al menos `size` bytes.
        let result = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileFullDirectoryInfo,
                buffer.as_mut_ptr().cast(),
                size as u32,
            )
        };
        if let Err(error) = result {
            if error.code() == ERROR_NO_MORE_FILES.to_hresult() {
                return Ok(());
            }
            if dir.metadata().is_ok_and(|m| !m.is_dir()) {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            return Err(io::Error::from_raw_os_error(error.code().0 & 0xFFFF));
        }
        // SAFETY: la llamada anterior lleno el bufer con registros validos.
        on_block(unsafe { parse_block(&buffer) });
        size = BLOCK;
    }
}

/// # Safety
/// `buffer` debe contener una lista de `FILE_FULL_DIR_INFO` escrita por Windows.
unsafe fn parse_block(buffer: &[u64]) -> Vec<Entry> {
    let mut entries = Vec::with_capacity(256);
    let mut cursor = buffer.as_ptr().cast::<u8>();
    loop {
        // SAFETY: `cursor` apunta a un registro alineado dentro del bufer.
        let (info, name) = unsafe {
            let info = cursor.cast::<FILE_FULL_DIR_INFO>();
            let name = std::slice::from_raw_parts(
                (&raw const (*info).FileName).cast::<u16>(),
                (*info).FileNameLength as usize / 2,
            );
            (&*info, name)
        };
        if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
            entries.push(
                Entry::from_utf16(
                    name,
                    info.EndOfFile as u64,
                    info.LastWriteTime as u64,
                    info.FileAttributes,
                )
                // En los puntos de analisis, este campo contiene la etiqueta y no el tamaño de EA.
                .with_reparse_tag(info.EaSize),
            );
        }
        if info.NextEntryOffset == 0 {
            return entries;
        }
        // SAFETY: Windows garantiza que el desplazamiento lleva al registro siguiente.
        cursor = unsafe { cursor.add(info.NextEntryOffset as usize) };
    }
}

/// Lista y ordena una carpeta. El primer bloque se entrega enseguida; luego, avances periodicos.
pub fn list_sorted(
    path: &Path,
    by: SortBy,
    direction: Direction,
    cancel: &Cancel,
    mut on_event: impl FnMut(ListEvent),
) -> io::Result<()> {
    let mut all: Vec<Entry> = Vec::new();
    let mut last_partial: Option<Instant> = None;
    enumerate(path, cancel, |block| {
        all.extend(block);
        if last_partial.is_none_or(|at| at.elapsed() >= PARTIAL_EVERY) {
            sort_entries(&mut all, by, direction);
            on_event(ListEvent::Partial(all.clone()));
            last_partial = Some(Instant::now());
        }
    })?;
    sort_entries(&mut all, by, direction);
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    on_event(ListEvent::Done(all));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("rx-fs-{}-{name}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(crate::extended(&self.0));
        }
    }

    fn collect(path: &Path) -> io::Result<Vec<Entry>> {
        let mut all = Vec::new();
        enumerate(path, &Cancel::default(), |block| all.extend(block))?;
        Ok(all)
    }

    #[test]
    fn matches_std_across_several_blocks() {
        let dir = TempDir::new("blocks");
        for i in 0..3000 {
            fs::write(dir.0.join(format!("archivo ñ {i}.txt")), vec![0; i % 7]).unwrap();
        }
        fs::create_dir(dir.0.join("sub")).unwrap();
        let ours = collect(&dir.0).unwrap();
        let expected: BTreeSet<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let m = e.metadata().unwrap();
                (e.file_name().into_string().unwrap(), m.len(), m.is_dir())
            })
            .collect();
        assert_eq!(ours.len(), 3001);
        let ours: BTreeSet<_> = ours
            .iter()
            .map(|e| (e.name.to_string(), e.size, e.is_dir()))
            .collect();
        assert_eq!(ours, expected);
    }

    #[test]
    fn empty_folder_and_errors() {
        let dir = TempDir::new("empty");
        assert!(collect(&dir.0).unwrap().is_empty());
        let missing = collect(&dir.0.join("no existe")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        fs::write(dir.0.join("archivo"), "").unwrap();
        assert!(collect(&dir.0.join("archivo")).is_err());
    }

    #[test]
    fn paths_longer_than_260() {
        let dir = TempDir::new("long");
        let mut deep = dir.0.clone();
        while deep.as_os_str().len() < 400 {
            deep.push("carpeta con un nombre bastante largo");
        }
        fs::create_dir_all(crate::extended(&deep)).unwrap();
        fs::write(crate::extended(&deep.join("fin.txt")), "x").unwrap();
        assert_eq!(&*collect(&deep).unwrap()[0].name, "fin.txt");
    }

    #[test]
    fn cancel_stops_without_done() {
        let dir = TempDir::new("cancel");
        for i in 0..500 {
            fs::write(dir.0.join(format!("{i}")), "").unwrap();
        }
        let cancel = Cancel::default();
        let mut done = false;
        let result = list_sorted(
            &dir.0,
            SortBy::Name,
            Direction::Ascending,
            &cancel,
            |event| match event {
                ListEvent::Partial(_) => cancel.cancel(),
                ListEvent::Done(_) => done = true,
            },
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!done);
    }
}
