//! Tamaño de las carpetas a la vista. Se calcula en segundo plano, de una en una por disco, y
//! se abandona al ir a otra carpeta.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{App, AppContext, Context, Entity, EntityId, Global};
use rx_core::format_size;
use rx_fs::{Cancel, DriveKind, FolderSize, volume_key};

/// Los cambios mas adentro no se notan desde fuera, asi que se repasa cada poco lo que se ve:
/// tanto mas a menudo cuanto menos cueste, para no tener el disco siempre ocupado.
const REVIEW_AFTER: std::ops::RangeInclusive<Duration> =
    Duration::from_secs(5)..=Duration::from_secs(300);
const REVIEW_COST: u32 = 50;
const MAX_KNOWN: usize = 50_000;

/// Una carpeta y su fecha: si cambia, el tamaño que se sabia ya no vale.
pub type Wanted = (PathBuf, u64);

struct Known {
    size: FolderSize,
    modified: u64,
    at: Instant,
    /// Lo que costo calcularlo.
    cost: Duration,
}

impl Known {
    fn is_fresh(&self, modified: u64) -> bool {
        let review = self.cost * REVIEW_COST;
        let review = review.clamp(*REVIEW_AFTER.start(), *REVIEW_AFTER.end());
        self.modified == modified && self.at.elapsed() < review
    }
}

#[derive(Default)]
struct Volume {
    /// Se toma la ultima.
    queue: Vec<(EntityId, Wanted)>,
    running: Option<(EntityId, Wanted, Cancel)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Exact(FolderSize),
    /// Sumado hasta ahora.
    Counting(u64),
}

impl Shown {
    pub fn text(self) -> String {
        match self {
            Self::Exact(size) if size.partial => format!("≥ {}", format_size(size.bytes)),
            Self::Exact(size) => format_size(size.bytes),
            Self::Counting(0) => "…".into(),
            Self::Counting(bytes) => format!("{}…", format_size(bytes)),
        }
    }
}

#[derive(Default)]
pub struct FolderSizes {
    known: HashMap<PathBuf, Known>,
    counting: HashMap<PathBuf, u64>,
    volumes: HashMap<String, Volume>,
}

struct SharedSizes(Entity<FolderSizes>);

impl Global for SharedSizes {}

enum Message {
    Progress(FolderSize),
    Done(FolderSize),
}

/// Recorrer una carpeta de red entera cargaria la red sin que nadie lo pidiera.
fn is_local(volume: &str) -> bool {
    !volume.starts_with(r"\\")
        && matches!(
            rx_fs::drive_kind(&format!(r"{volume}\")),
            Some(DriveKind::Fixed | DriveKind::Removable)
        )
}

impl FolderSizes {
    pub fn install(cx: &mut App) {
        let sizes = cx.new(|_| Self::default());
        cx.set_global(SharedSizes(sizes));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SharedSizes>().0.clone()
    }

    pub fn get(&self, path: &Path) -> Option<Shown> {
        // Mientras se repasa, lo que se sabia sirve mas que una suma a medias.
        let known = self.known.get(path).map(|k| Shown::Exact(k.size));
        known.or_else(|| self.counting.get(path).copied().map(Shown::Counting))
    }

    /// Pide estas carpetas para `owner`; las primeras, antes.
    pub fn want(&mut self, owner: EntityId, folders: Vec<Wanted>, cx: &mut Context<Self>) {
        for wanted in folders.into_iter().rev() {
            let fresh = self
                .known
                .get(&wanted.0)
                .is_some_and(|known| known.is_fresh(wanted.1));
            if fresh {
                continue;
            }
            let key = volume_key(&wanted.0);
            if !is_local(&key) {
                continue;
            }
            let volume = self.volumes.entry(key.clone()).or_default();
            let running = volume.running.as_ref();
            if running.is_some_and(|(_, w, _)| w.0 == wanted.0) {
                continue;
            }
            // Si ya esperaba, pasa delante: es lo que se acaba de pedir.
            volume.queue.retain(|(_, w)| w.0 != wanted.0);
            if !self.known.contains_key(&wanted.0) {
                self.counting.entry(wanted.0.clone()).or_default();
            }
            volume.queue.push((owner, wanted));
            self.pump(&key, cx);
        }
    }

    /// `owner` ya no las necesita.
    pub fn release(&mut self, owner: EntityId) {
        for volume in self.volumes.values_mut() {
            volume.queue.retain(|(o, w)| {
                let keep = *o != owner;
                if !keep {
                    self.counting.remove(&w.0);
                }
                keep
            });
            if let Some((o, _, cancel)) = &volume.running
                && *o == owner
            {
                cancel.cancel();
            }
        }
    }

    pub fn is_working_for(&self, owner: EntityId) -> bool {
        self.volumes.values().any(|v| {
            let running = v.running.as_ref();
            running.is_some_and(|(o, ..)| *o == owner) || v.queue.iter().any(|(o, _)| *o == owner)
        })
    }

    /// Algo cambio: se siguen viendo, pero hay que repasarlas.
    pub fn expire(&mut self) {
        for known in self.known.values_mut() {
            known.modified = u64::MAX;
        }
    }

    fn pump(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(volume) = self.volumes.get_mut(key) else {
            return;
        };
        if volume.running.is_some() {
            return;
        }
        let Some((owner, wanted)) = volume.queue.pop() else {
            return;
        };
        let cancel = Cancel::default();
        volume.running = Some((owner, wanted.clone(), cancel.clone()));
        let (sender, receiver) = async_channel::unbounded();
        let path = wanted.0.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            let threads = rx_ops::parallelism(&path);
            let size = rx_fs::folder_size(path, threads, &cancel, |so_far| {
                let _ = sender.send_blocking(Message::Progress(so_far));
            });
            if let Some(size) = size {
                let _ = sender.send_blocking(Message::Done(size));
            }
        });
        let key = key.to_owned();
        cx.spawn(async move |this, cx| {
            // Se cierra al terminar el hilo, tambien si se cancelo.
            while let Ok(message) = receiver.recv().await {
                let _ = this.update(cx, |this, cx| {
                    match message {
                        Message::Progress(so_far) => {
                            if let Some(bytes) = this.counting.get_mut(&wanted.0) {
                                *bytes = so_far.bytes;
                            }
                        }
                        Message::Done(size) => this.learn(&wanted, size, started.elapsed()),
                    }
                    cx.notify();
                });
            }
            let _ = this.update(cx, |this, cx| {
                this.counting.remove(&wanted.0);
                if let Some(volume) = this.volumes.get_mut(&key) {
                    volume.running = None;
                }
                this.pump(&key, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn learn(&mut self, (path, modified): &Wanted, size: FolderSize, cost: Duration) {
        if self.known.len() >= MAX_KNOWN {
            self.known.clear();
        }
        let known = Known {
            size,
            modified: *modified,
            at: Instant::now(),
            cost,
        };
        self.known.insert(path.clone(), known);
    }
}
