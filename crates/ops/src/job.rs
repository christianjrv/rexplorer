use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

use rx_fs::Cancel;

/// Control y avance de una operacion, compartido entre la interfaz y los hilos de trabajo.
#[derive(Default)]
pub struct Job {
    pub(crate) cancel: Cancel,
    paused: Mutex<bool>,
    resumed: Condvar,
    pub(crate) waiting: AtomicBool,
    pub(crate) scanning: AtomicBool,
    pub(crate) items_total: AtomicU64,
    pub(crate) items_done: AtomicU64,
    pub(crate) bytes_total: AtomicU64,
    pub(crate) bytes_done: AtomicU64,
    current: Mutex<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub paused: bool,
    /// Espera a que termine otra operacion en el mismo disco.
    pub waiting: bool,
    pub scanning: bool,
    pub items_total: u64,
    pub items_done: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub current: String,
}

impl Job {
    pub fn cancel(&self) {
        self.cancel.cancel();
        self.set_paused(false);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn set_paused(&self, paused: bool) {
        *self.paused.lock().unwrap() = paused;
        self.resumed.notify_all();
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            paused: *self.paused.lock().unwrap(),
            waiting: self.waiting.load(Relaxed),
            scanning: self.scanning.load(Relaxed),
            items_total: self.items_total.load(Relaxed),
            items_done: self.items_done.load(Relaxed),
            bytes_total: self.bytes_total.load(Relaxed),
            bytes_done: self.bytes_done.load(Relaxed),
            current: self.current.lock().unwrap().clone(),
        }
    }

    pub(crate) fn set_current(&self, path: &Path) {
        if let Some(name) = path.file_name() {
            *self.current.lock().unwrap() = name.to_string_lossy().into_owned();
        }
    }

    /// Espera si esta en pausa. Devuelve `false` si se cancelo.
    pub(crate) fn proceed(&self) -> bool {
        let mut paused = self.paused.lock().unwrap();
        while *paused && !self.is_cancelled() {
            paused = self.resumed.wait(paused).unwrap();
        }
        !self.is_cancelled()
    }
}

static BUSY: LazyLock<(Mutex<HashSet<String>>, Condvar)> = LazyLock::new(Default::default);

/// Reserva de un disco: dos copias grandes a la vez en el mismo tardan mas que una tras otra.
pub(crate) struct VolumeTurn(String);

impl VolumeTurn {
    /// Espera el turno. `None` si se cancela antes.
    pub fn wait(path: &Path, job: &Job) -> Option<Self> {
        let key = rx_fs::volume_key(path);
        let (busy, freed) = &*BUSY;
        let mut set = busy.lock().unwrap();
        while set.contains(&key) {
            job.waiting.store(true, Relaxed);
            if job.is_cancelled() {
                return None;
            }
            set = freed
                .wait_timeout(set, Duration::from_millis(100))
                .unwrap()
                .0;
        }
        job.waiting.store(false, Relaxed);
        set.insert(key.clone());
        Some(Self(key))
    }
}

impl Drop for VolumeTurn {
    fn drop(&mut self) {
        BUSY.0.lock().unwrap().remove(&self.0);
        BUSY.1.notify_all();
    }
}
