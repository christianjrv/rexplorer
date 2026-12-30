use std::collections::HashMap;
use std::path::{Component, Path, Prefix};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};

const THREADS_PER_VOLUME: usize = 4;

type Job = Box<dyn FnOnce() + Send>;

static POOLS: LazyLock<Mutex<HashMap<String, Sender<Job>>>> = LazyLock::new(Mutex::default);

/// Identifica el disco o recurso de red de una ruta: `C:`, `\\nas\fotos`…
pub fn volume_key(path: &Path) -> String {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return String::new();
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            format!("{}:", letter.to_ascii_uppercase() as char)
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
            r"\\{}\{}",
            server.to_string_lossy(),
            share.to_string_lossy()
        )
        .to_lowercase(),
        _ => prefix.as_os_str().to_string_lossy().to_lowercase(),
    }
}

/// Ejecuta `job` en los hilos del disco de `path`.
/// Un disco dormido o una red caida solo bloquean a sus propios hilos.
pub fn run_on_volume(path: &Path, job: impl FnOnce() + Send + 'static) {
    let mut pools = POOLS.lock().unwrap();
    let sender = pools.entry(volume_key(path)).or_insert_with(|| {
        let (sender, receiver) = channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..THREADS_PER_VOLUME {
            let receiver = receiver.clone();
            std::thread::spawn(move || worker(&receiver));
        }
        sender
    });
    let _ = sender.send(Box::new(job));
}

fn worker(receiver: &Mutex<Receiver<Job>>) {
    loop {
        // El cerrojo se suelta antes de ejecutar el trabajo.
        let job = receiver.lock().unwrap().recv();
        let Ok(job) = job else { return };
        // Un fallo en un trabajo no debe dejar al disco sin hilos.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn keys() {
        for (path, key) in [
            (r"c:\a\b", "C:"),
            (r"\\?\C:\a", "C:"),
            (r"\\NAS\Fotos\x", r"\\nas\fotos"),
            (r"\\?\UNC\nas\fotos", r"\\nas\fotos"),
        ] {
            assert_eq!(volume_key(Path::new(path)), key);
        }
    }

    #[test]
    fn a_stuck_volume_does_not_block_others() {
        let (release, wait) = channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        for _ in 0..THREADS_PER_VOLUME * 2 {
            let wait = wait.clone();
            run_on_volume(Path::new(r"\\colgado\x\"), move || {
                let _ = wait.lock().unwrap().recv();
            });
        }
        let (done, finished) = channel();
        run_on_volume(Path::new(r"Q:\"), move || done.send(()).unwrap());
        finished
            .recv_timeout(Duration::from_secs(2))
            .expect("el otro disco debe responder");
        drop(release);
    }

    #[test]
    fn survives_a_panicking_job() {
        for _ in 0..THREADS_PER_VOLUME + 1 {
            run_on_volume(Path::new(r"R:\"), || panic!("fallo de prueba"));
        }
        let (done, finished) = channel();
        run_on_volume(Path::new(r"R:\"), move || done.send(()).unwrap());
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
