use std::path::{Path, PathBuf};

const LIMIT: usize = 200;

/// Historial de navegacion de una pestaña.
#[derive(Clone, Debug)]
pub struct History {
    back: Vec<PathBuf>,
    current: PathBuf,
    forward: Vec<PathBuf>,
}

impl History {
    pub fn new(path: PathBuf) -> Self {
        Self {
            back: Vec::new(),
            current: path,
            forward: Vec::new(),
        }
    }

    pub fn current(&self) -> &Path {
        &self.current
    }

    /// Visita una carpeta nueva y descarta lo que hubiera hacia delante.
    pub fn visit(&mut self, path: PathBuf) {
        if path == self.current {
            return;
        }
        self.back.push(std::mem::replace(&mut self.current, path));
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    /// Corrige la ubicacion actual sin añadir otra.
    pub fn replace(&mut self, path: PathBuf) {
        self.current = path;
    }

    pub fn go_back(&mut self) -> bool {
        let Some(path) = self.back.pop() else {
            return false;
        };
        self.forward
            .push(std::mem::replace(&mut self.current, path));
        true
    }

    pub fn go_forward(&mut self) -> bool {
        let Some(path) = self.forward.pop() else {
            return false;
        };
        self.back.push(std::mem::replace(&mut self.current, path));
        true
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_back_and_forward() {
        let mut h = History::new("a".into());
        assert!(!h.go_back() && !h.go_forward());
        h.visit("b".into());
        h.visit("b".into());
        h.visit("c".into());
        assert!(h.go_back() && h.go_back());
        assert_eq!(h.current(), Path::new("a"));
        assert!(!h.can_go_back() && h.go_forward());
        h.visit("d".into());
        assert!(!h.can_go_forward());
        assert!(h.go_back());
        assert_eq!(h.current(), Path::new("b"));
    }
}
