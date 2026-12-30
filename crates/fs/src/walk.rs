//! Recorrido de carpetas en paralelo, compartido por la busqueda y el calculo de tamaños.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// Por donde empezar, y cuantos hilos aguanta ese disco.
#[derive(Clone, Debug)]
pub struct SearchRoot {
    pub path: PathBuf,
    pub threads: usize,
}

struct Pending {
    folders: Vec<PathBuf>,
    /// Hilos con una carpeta entre manos: aun pueden añadir mas.
    working: usize,
}

type Queue = (Mutex<Pending>, Condvar);

/// Llama a `visit` con cada carpeta; lo que añada a su lista tambien se visita.
/// Deja de repartir trabajo en cuanto `stop` devuelve `true`.
pub fn walk(
    roots: Vec<SearchRoot>,
    stop: impl Fn() -> bool + Sync,
    visit: impl Fn(&Path, &mut Vec<PathBuf>) + Sync,
) {
    let (stop, visit) = (&stop, &visit);
    std::thread::scope(|scope| {
        for root in roots {
            // Cada disco tiene su cola: uno lento no retrasa a los demas.
            let queue: Arc<Queue> = Arc::new((
                Mutex::new(Pending {
                    folders: vec![root.path],
                    working: 0,
                }),
                Condvar::new(),
            ));
            for _ in 0..root.threads.max(1) {
                let queue = queue.clone();
                scope.spawn(move || {
                    while let Some(folder) = next(&queue) {
                        let mut inside = Vec::new();
                        let stop = stop();
                        if !stop {
                            visit(&folder, &mut inside);
                        }
                        let mut pending = queue.0.lock().unwrap();
                        pending.working -= 1;
                        if stop {
                            pending.folders.clear();
                        }
                        // Al reves: asi se visitan en su orden, pues se toma la ultima.
                        pending.folders.extend(inside.into_iter().rev());
                        queue.1.notify_all();
                    }
                });
            }
        }
    });
}

fn next(queue: &Queue) -> Option<PathBuf> {
    let mut pending = queue.0.lock().unwrap();
    loop {
        if let Some(folder) = pending.folders.pop() {
            pending.working += 1;
            return Some(folder);
        }
        if pending.working == 0 {
            return None;
        }
        pending = queue.1.wait(pending).unwrap();
    }
}
