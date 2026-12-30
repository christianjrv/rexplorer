use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        Self::under(&std::env::temp_dir(), name)
    }

    pub fn under(parent: &Path, name: &str) -> Self {
        let path = parent.join(format!("rx-ops-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn file(&self, relative: &str, content: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(rx_fs::extended(path.parent().unwrap())).unwrap();
        std::fs::write(rx_fs::extended(&path), content).unwrap();
        path
    }

    /// Union de carpetas: no necesita permisos de administrador.
    pub fn junction(&self, link: &str, target: &str) {
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(self.0.join(link))
            .arg(self.0.join(target))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(rx_fs::extended(&self.0));
    }
}

/// Abre un archivo sin compartirlo, como hace un programa que lo bloquea.
pub fn lock(path: &Path) -> File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}
