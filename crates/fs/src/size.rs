//! Cuanto ocupa una carpeta con todo lo que contiene.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::walk::{SearchRoot, walk};
use crate::{Cancel, enumerate};

const REPORT_EVERY: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderSize {
    /// Suma de los tamaños de los archivos. No lee su contenido ni descarga los de la nube.
    pub bytes: u64,
    pub files: u64,
    pub folders: u64,
    /// Alguna carpeta no se pudo leer: ocupa al menos esto.
    pub partial: bool,
}

/// No sigue enlaces: lo que hay al otro lado no esta dentro. `None` si se cancela.
/// `on_progress` recibe lo sumado hasta el momento, unas pocas veces por segundo.
pub fn folder_size(
    path: PathBuf,
    threads: usize,
    cancel: &Cancel,
    on_progress: impl Fn(FolderSize) + Sync,
) -> Option<FolderSize> {
    let total = Mutex::new((FolderSize::default(), Instant::now()));
    let denied = AtomicBool::new(false);
    let root = SearchRoot { path, threads };
    walk(
        vec![root],
        || cancel.is_cancelled(),
        |folder, inside| {
            let mut here = FolderSize::default();
            let result = enumerate(folder, cancel, |block| {
                for entry in block {
                    if !entry.is_dir() {
                        here.bytes += entry.size;
                        here.files += 1;
                    } else if !entry.is_link() {
                        here.folders += 1;
                        inside.push(folder.join(entry.os_name()));
                    }
                }
            });
            if result.is_err() {
                denied.store(true, Relaxed);
            }
            let mut total = total.lock().unwrap();
            total.0.bytes += here.bytes;
            total.0.files += here.files;
            total.0.folders += here.folders;
            let report = (total.1.elapsed() >= REPORT_EVERY).then(|| {
                total.1 = Instant::now();
                total.0
            });
            drop(total);
            if let Some(so_far) = report {
                on_progress(so_far);
            }
        },
    );
    let (mut size, _) = total.into_inner().unwrap();
    size.partial = denied.into_inner();
    (!cancel.is_cancelled()).then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn adds_everything_inside_without_following_links() {
        let base = std::env::temp_dir().join(format!("rx-tamano-{}", std::process::id()));
        let mut expected = 0;
        for i in 0..20u64 {
            let deep = base.join(format!("a{i}")).join("b").join("c");
            fs::create_dir_all(&deep).unwrap();
            fs::write(deep.join("x"), vec![0; i as usize * 100]).unwrap();
            fs::write(base.join(format!("a{i}")).join("y"), "123").unwrap();
            expected += i * 100 + 3;
        }
        let link = base.join("union");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &base])
            .output()
            .unwrap();
        assert!(made.status.success());
        let size = folder_size(base.clone(), 4, &Cancel::default(), |_| {}).unwrap();
        let cancelled = Cancel::default();
        cancelled.cancel();
        let none = folder_size(base.clone(), 4, &cancelled, |_| {});
        let missing = folder_size(base.join("no"), 1, &Cancel::default(), |_| {}).unwrap();
        fs::remove_dir(link).unwrap();
        fs::remove_dir_all(base).unwrap();
        let expected = FolderSize {
            bytes: expected,
            files: 40,
            folders: 60,
            partial: false,
        };
        assert_eq!(size, expected);
        assert!(none.is_none() && missing.partial);
    }
}
