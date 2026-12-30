//! Busqueda en subcarpetas o en todo el equipo: pregunta al indice y recorre lo que no cubre.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rx_core::{Direction, Entry, Query, SortBy, natural_cmp, sort_entries};
use rx_fs::{Cancel, DriveKind, SearchRoot};
use rx_index::client::{Client, Results};

/// Mas no se pueden repasar a ojo; mejor afinar la busqueda.
pub const LIMIT: usize = 5000;
/// Recorrer carpetas a cada tecla seria trabajo perdido: se espera a que pare de escribir.
const SETTLE: Duration = Duration::from_millis(150);
const REPORT_EVERY: Duration = Duration::from_millis(150);
/// El indice contesta en milisegundos; si no, se recorre como si no estuviera.
const INDEX_PATIENCE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Here,
    Subfolders,
    Everywhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Index,
    Walk,
    Both,
    /// La lista de archivos etiquetados.
    Tags,
}

/// Orden elegido por el usuario. Sin el, por parecido con lo buscado.
pub type SharedSort = Arc<Mutex<Option<(SortBy, Direction)>>>;

pub struct Ask {
    pub text: String,
    /// `None`: todo el equipo.
    pub folder: Option<PathBuf>,
    pub hidden: bool,
    pub sort: SharedSort,
    /// Los que tienen las etiquetas pedidas, si se pidio alguna.
    pub tagged: Option<Vec<PathBuf>>,
}

/// Cada aviso sustituye al anterior.
pub struct Update {
    pub entries: Vec<Entry>,
    pub source: Source,
    /// Coincidencias, aunque no se muestren todas.
    pub total: u64,
    /// Hay mas de las que se muestran.
    pub limited: bool,
    pub done: bool,
}

/// Conexiones con el servicio sin usar.
static CLIENTS: Mutex<Vec<Client>> = Mutex::new(Vec::new());

fn ask_index(ask: &Ask) -> Option<Results> {
    // Las pruebas no deben depender de si el servicio esta instalado.
    if cfg!(test) {
        return None;
    }
    let (sender, receiver) = mpsc::channel();
    let (text, folder, hidden) = (ask.text.clone(), ask.folder.clone(), ask.hidden);
    std::thread::spawn(move || {
        let mut client = CLIENTS.lock().unwrap().pop().unwrap_or_default();
        let clock = rx_fs::clock();
        let result = client.search(&text, clock, folder.as_deref(), hidden, LIMIT as u32);
        if let Ok(results) = result {
            CLIENTS.lock().unwrap().push(client);
            let _ = sender.send(results);
        }
    });
    receiver.recv_timeout(INDEX_PATIENCE).ok()
}

fn threads(path: &std::path::Path) -> usize {
    // En un disco duro, algo de paralelismo aun ayuda: Windows ordena las lecturas.
    rx_ops::parallelism(path).max(2)
}

/// Lo que el indice no ha cubierto.
fn roots(ask: &Ask, covered: &[String]) -> Vec<SearchRoot> {
    if let Some(folder) = &ask.folder {
        if !covered.is_empty() {
            return Vec::new();
        }
        return vec![SearchRoot {
            threads: threads(folder),
            path: folder.clone(),
        }];
    }
    let local = |kind| matches!(kind, DriveKind::Fixed | DriveKind::Removable);
    let drives = rx_fs::drives().into_iter().filter(|d| local(d.kind));
    drives
        .filter(|d| {
            let root = d.root.to_string_lossy();
            !covered.iter().any(|c| root.starts_with(c.as_str()))
        })
        .map(|d| SearchRoot {
            threads: threads(&d.root),
            path: d.root,
        })
        .collect()
}

pub fn order(entries: &mut [Entry], query: &Query, sort: Option<(SortBy, Direction)>) {
    match sort {
        Some((by, direction)) => sort_entries(entries, by, direction),
        None => entries.sort_by(|a, b| {
            let score = |e: &Entry| (query.rank(&e.key), !e.is_dir(), e.key.len());
            score(a)
                .cmp(&score(b))
                .then_with(|| natural_cmp(&a.key, &b.key))
        }),
    }
}

/// Bloquea hasta terminar: llamar en un hilo aparte.
pub fn run(ask: &Ask, cancel: &Cancel, send: impl Fn(Update) + Sync) {
    let query = Query::parse(&ask.text, rx_fs::clock());
    if let Some(tagged) = &ask.tagged {
        return run_tagged(ask, tagged, &query, cancel, send);
    }
    let indexed = ask_index(ask);
    if cancel.is_cancelled() {
        return;
    }
    let (first, total, covered) = match indexed {
        Some(r) => (r.entries, r.total, r.covered),
        None => Default::default(),
    };
    let roots = roots(ask, &covered);
    let source = match (covered.is_empty(), roots.is_empty()) {
        (false, true) => Source::Index,
        (false, false) => Source::Both,
        (true, _) => Source::Walk,
    };
    let indexed = first.len();
    let found = Mutex::new(first);
    let report = |full: bool, done: bool| {
        let mut entries = found.lock().unwrap().clone();
        order(&mut entries, &query, *ask.sort.lock().unwrap());
        let total = total + (entries.len() - indexed) as u64;
        let limited = full || total > entries.len() as u64;
        entries.truncate(LIMIT);
        send(Update {
            limited,
            entries,
            source,
            total,
            done,
        });
    };
    if roots.is_empty() {
        return report(false, true);
    }
    if indexed > 0 {
        report(false, false);
    }
    for _ in 0..15 {
        std::thread::sleep(SETTLE / 15);
        if cancel.is_cancelled() {
            return;
        }
    }
    let finished = AtomicBool::new(false);
    let full = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut sent = indexed;
            while !finished.load(Relaxed) && !cancel.is_cancelled() {
                std::thread::park_timeout(REPORT_EVERY);
                let count = found.lock().unwrap().len();
                if count != sent && !finished.load(Relaxed) {
                    sent = count;
                    report(false, false);
                }
            }
        });
        let limit = LIMIT.saturating_sub(indexed);
        let full = rx_fs::search(roots, &query, ask.hidden, limit, cancel, |batch| {
            found.lock().unwrap().extend(batch);
        });
        finished.store(true, Relaxed);
        full
    });
    if !cancel.is_cancelled() {
        report(full, true);
    }
}

/// Se sabe donde estan: solo hay que mirar cada uno.
fn run_tagged(
    ask: &Ask,
    tagged: &[PathBuf],
    query: &Query,
    cancel: &Cancel,
    send: impl Fn(Update) + Sync,
) {
    let mut volumes: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    let inside = |path: &&PathBuf| ask.folder.as_ref().is_none_or(|f| path.starts_with(f));
    for path in tagged.iter().filter(inside) {
        let volume = volumes.entry(rx_fs::volume_key(path)).or_default();
        volume.push(path);
    }
    let found = Mutex::new(Vec::new());
    let report = |done: bool| {
        let mut entries = found.lock().unwrap().clone();
        order(&mut entries, query, *ask.sort.lock().unwrap());
        send(Update {
            source: Source::Tags,
            total: entries.len() as u64,
            limited: false,
            entries,
            done,
        });
    };
    std::thread::scope(|scope| {
        // Un disco dormido no retrasa a los demas.
        for paths in volumes.into_values() {
            let (found, report) = (&found, &report);
            scope.spawn(move || {
                let entries = paths.iter().filter_map(|path| {
                    let entry = rx_fs::entry(path).filter(|_| !cancel.is_cancelled())?;
                    let shown = ask.hidden || !entry.is_hidden();
                    (shown && query.matches(&entry.key, entry.facts())).then_some(entry)
                });
                let entries: Vec<Entry> = entries.collect();
                found.lock().unwrap().extend(entries);
                if !cancel.is_cancelled() {
                    report(false);
                }
            });
        }
    });
    if !cancel.is_cancelled() {
        report(true);
    }
}
