//! Busqueda recorriendo carpetas en paralelo, para lo que el indice no cubre.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use rx_core::{Entry, Query};

use crate::walk::walk;
use crate::{Cancel, SearchRoot, enumerate};

/// Coincidencias de una carpeta, con su ubicacion puesta.
pub type Batch = Vec<Entry>;

/// Recorre las carpetas y entrega las coincidencias segun aparecen, en cualquier orden.
/// No sigue enlaces. Se detiene al llegar a `limit` y entonces devuelve `true`.
/// Las carpetas sin permiso se saltan.
pub fn search(
    roots: Vec<SearchRoot>,
    query: &Query,
    hidden: bool,
    limit: usize,
    cancel: &Cancel,
    on_batch: impl Fn(Batch) + Sync,
) -> bool {
    let found = AtomicUsize::new(0);
    let full = AtomicBool::new(false);
    walk(
        roots,
        || cancel.is_cancelled() || full.load(Relaxed),
        |folder, inside| {
            let mut matched = visit(folder, query, hidden, cancel, inside);
            let before = found.fetch_add(matched.len(), Relaxed);
            if before + matched.len() > limit {
                matched.truncate(limit.saturating_sub(before));
                full.store(true, Relaxed);
            }
            if !matched.is_empty() {
                on_batch(matched);
            }
        },
    );
    full.load(Relaxed)
}

fn visit(
    folder: &std::path::Path,
    query: &Query,
    hidden: bool,
    cancel: &Cancel,
    inside: &mut Vec<PathBuf>,
) -> Vec<Entry> {
    let location: Arc<std::path::Path> = folder.into();
    let mut matched = Vec::new();
    let _ = enumerate(folder, cancel, |block| {
        for mut entry in block {
            if entry.is_hidden() && !hidden {
                continue;
            }
            if entry.is_dir() && !entry.is_link() {
                inside.push(folder.join(entry.os_name()));
            }
            if query.matches(&entry.key, entry.facts()) {
                entry.location = Some(location.clone());
                matched.push(entry);
            }
        }
    });
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn tree(name: &str) -> TempDir {
        let base = std::env::temp_dir().join(format!("rx-busca-{}-{name}", std::process::id()));
        for i in 0..30 {
            let sub = base.join(format!("carpeta {i}")).join("dentro");
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join(format!("Árbol {i}.txt")), "x").unwrap();
            fs::write(sub.join("otro.png"), "xx").unwrap();
        }
        TempDir(base)
    }

    fn run(root: &Path, text: &str, limit: usize) -> (Vec<PathBuf>, bool) {
        let found = Mutex::new(Vec::new());
        let root = SearchRoot {
            path: root.to_path_buf(),
            threads: 4,
        };
        let query = Query::parse(text, crate::clock());
        let full = search(
            vec![root],
            &query,
            false,
            limit,
            &Cancel::default(),
            |batch| {
                let paths = batch
                    .iter()
                    .map(|e| e.location.as_ref().unwrap().join(e.os_name()));
                found.lock().unwrap().extend(paths);
            },
        );
        let mut found = found.into_inner().unwrap();
        found.sort();
        (found, full)
    }

    #[test]
    fn finds_everything_once() {
        let dir = tree("todo");
        let (found, full) = run(&dir.0, "arbol", 1000);
        let mut expected: Vec<_> = (0..30)
            .map(|i| dir.0.join(format!(r"carpeta {i}\dentro\Árbol {i}.txt")))
            .collect();
        expected.sort();
        assert_eq!(found, expected);
        assert!(!full);
        assert_eq!(run(&dir.0, "ext:png", 1000).0.len(), 30);
        assert_eq!(run(&dir.0, "tipo:carpeta", 1000).0.len(), 60);
        assert_eq!(run(&dir.0, "fecha:hoy ext:txt", 1000).0.len(), 30);
    }

    #[test]
    fn respects_the_limit_and_missing_roots() {
        let dir = tree("limite");
        let (found, full) = run(&dir.0, "arbol", 7);
        assert!(full && found.len() == 7);
        assert!(run(&dir.0.join("no existe"), "a", 10).0.is_empty());
    }

    #[test]
    fn links_are_not_followed() {
        let dir = tree("enlaces");
        let link = dir.0.join("union");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &dir.0])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert_eq!(run(&dir.0, "arbol", 1000).0.len(), 30);
        assert_eq!(run(&dir.0, "union", 1000).0, std::slice::from_ref(&link));
        fs::remove_dir(link).unwrap();
    }

    #[test]
    fn cancel_stops_soon() {
        let dir = tree("cancela");
        let cancel = Cancel::default();
        let count = AtomicUsize::new(0);
        let root = SearchRoot {
            path: dir.0.clone(),
            threads: 1,
        };
        search(
            vec![root],
            &Query::parse("arbol", crate::clock()),
            false,
            1000,
            &cancel,
            |batch| {
                count.fetch_add(batch.len(), Relaxed);
                cancel.cancel();
            },
        );
        assert_eq!(count.into_inner(), 1);
    }
}
