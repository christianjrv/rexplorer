use std::fs::FileType;
use std::os::windows::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use rx_fs::extended;

use crate::job::{Job, VolumeTurn};
use crate::{Failure, names, sys};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
}

/// Que hacer con los archivos que ya existen en el destino.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnConflict {
    Replace,
    Skip,
    KeepBoth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub from: PathBuf,
    pub to: PathBuf,
}

pub struct Conflicts {
    pub count: usize,
    /// El primero, como ejemplo para la pregunta.
    pub example: PathBuf,
}

#[derive(Debug, Default)]
pub struct TransferReport {
    /// Lo nuevo en el destino, sin repetir lo que hay dentro de una carpeta ya incluida.
    pub created: Vec<PathBuf>,
    /// Al mover: de donde salio cada elemento de `created`.
    pub moved: Vec<Pair>,
    pub done: usize,
    pub skipped: usize,
    pub replaced: usize,
    pub failures: Vec<Failure>,
    pub cancelled: bool,
}

/// Destinos de `sources` dentro de `folder`. Copiar en la misma carpeta crea «- copia».
pub fn into_folder(kind: Kind, sources: &[PathBuf], folder: &Path) -> (Vec<Pair>, Vec<Failure>) {
    let real_folder = sys::canonical(folder);
    let (mut pairs, mut failures) = (Vec::new(), Vec::new());
    for from in sources {
        let Some(name) = from.file_name() else {
            failures.push(Failure::new(
                from,
                "Un disco entero no se puede copiar ni mover así",
            ));
            continue;
        };
        if sys::is_real_dir(from) && real_folder.starts_with(sys::canonical(from)) {
            failures.push(Failure::new(
                from,
                "Una carpeta no puede ir dentro de sí misma",
            ));
            continue;
        }
        let same_folder = from
            .parent()
            .is_some_and(|p| sys::canonical(p) == real_folder);
        let to = folder.join(name);
        match (same_folder, kind) {
            (true, Kind::Move) => {}
            (true, Kind::Copy) => pairs.push(Pair {
                from: from.clone(),
                to: names::unique(&to, true),
            }),
            (false, _) => pairs.push(Pair {
                from: from.clone(),
                to,
            }),
        }
    }
    (pairs, failures)
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    /// Cambio de nombre dentro del mismo volumen: mueve un arbol entero de una vez.
    Rename,
    Copy,
}

struct FileStep {
    from: PathBuf,
    to: PathBuf,
    action: Action,
    stamp: (u64, u64),
    conflict: bool,
    replace: bool,
    /// No esta dentro de una carpeta creada por esta misma operacion.
    top: bool,
}

struct DirStep {
    from: PathBuf,
    to: PathBuf,
    create: bool,
    attributes: u32,
    top: bool,
}

struct Planner<'a> {
    kind: Kind,
    job: &'a Job,
    files: Vec<FileStep>,
    dirs: Vec<DirStep>,
    failures: Vec<Failure>,
}

fn is_link(kind: FileType) -> bool {
    kind.is_symlink() || kind.is_symlink_dir() || kind.is_symlink_file()
}

impl Planner<'_> {
    fn fail(&mut self, pair: &Pair, failure: Failure) {
        self.failures.push(failure.retry(pair.clone()));
    }

    /// `inside_new`: el destino esta en una carpeta que aun no existe, asi que no hay conflictos.
    fn add(&mut self, from: PathBuf, to: PathBuf, rename: bool, inside_new: bool) {
        if self.job.is_cancelled() {
            return;
        }
        let pair = Pair { from, to };
        let meta = match sys::metadata(&pair.from) {
            Ok(meta) => meta,
            Err(error) => {
                return self.fail(&pair, Failure::from_error(&pair.from, &error.into()));
            }
        };
        let target = if inside_new {
            None
        } else {
            sys::metadata(&pair.to).ok()
        };
        let link = is_link(meta.file_type());
        let step = |action, conflict| FileStep {
            from: pair.from.clone(),
            to: pair.to.clone(),
            action,
            stamp: sys::stamp(&meta),
            conflict,
            replace: false,
            top: !inside_new,
        };
        match target {
            None if rename => self.files.push(step(Action::Rename, false)),
            None if link => self.fail(
                &pair,
                Failure::new(&pair.from, "Es un enlace; no se copia su contenido"),
            ),
            None if meta.is_dir() => {
                self.add_dir(&pair, meta.file_attributes(), rename, inside_new, true)
            }
            None => self.files.push(step(Action::Copy, false)),
            Some(target) if meta.is_dir() && target.is_dir() => {
                self.add_dir(&pair, meta.file_attributes(), rename, inside_new, false)
            }
            Some(target) if meta.is_file() && target.is_file() => self.files.push(step(
                if rename { Action::Rename } else { Action::Copy },
                true,
            )),
            Some(_) => self.fail(
                &pair,
                Failure::new(
                    &pair.from,
                    "En el destino hay algo distinto con el mismo nombre",
                ),
            ),
        }
    }

    fn add_dir(
        &mut self,
        pair: &Pair,
        attributes: u32,
        rename: bool,
        inside_new: bool,
        create: bool,
    ) {
        self.dirs.push(DirStep {
            from: pair.from.clone(),
            to: pair.to.clone(),
            create,
            attributes,
            top: !inside_new,
        });
        let mut children = Vec::new();
        let listed = rx_fs::enumerate(&pair.from, &self.job.cancel, |block| {
            children.extend(block.into_iter().map(|e| e.os_name()));
        });
        if let Err(error) = listed {
            if !self.job.is_cancelled() {
                self.fail(pair, Failure::from_error(&pair.from, &error.into()));
            }
            return;
        }
        for name in children {
            self.add(
                pair.from.join(&name),
                pair.to.join(&name),
                rename,
                inside_new || create,
            );
        }
    }

    /// Mover dentro del mismo volumen es cambiar de nombre: instantaneo y sin copiar datos.
    fn can_rename(&self, pair: &Pair) -> bool {
        self.kind == Kind::Move
            && pair
                .from
                .parent()
                .and_then(sys::volume_serial)
                .is_some_and(|serial| pair.to.parent().and_then(sys::volume_serial) == Some(serial))
    }
}

/// Copia o mueve. `ask` se llama como mucho una vez, si algo ya existe en el destino;
/// si devuelve `None` se cancela sin haber tocado nada.
pub fn transfer(
    kind: Kind,
    pairs: Vec<Pair>,
    ask: impl FnOnce(Conflicts) -> Option<OnConflict>,
    job: &Job,
) -> TransferReport {
    let mut report = TransferReport::default();
    job.scanning.store(true, Relaxed);
    let mut plan = Planner {
        kind,
        job,
        files: Vec::new(),
        dirs: Vec::new(),
        failures: Vec::new(),
    };
    for pair in pairs {
        let rename = plan.can_rename(&pair);
        plan.add(pair.from, pair.to, rename, false);
    }
    let Planner {
        mut files,
        dirs,
        failures,
        ..
    } = plan;
    report.failures = failures;
    job.scanning.store(false, Relaxed);
    if job.is_cancelled() {
        report.cancelled = true;
        return report;
    }

    let count = files.iter().filter(|f| f.conflict).count();
    if let Some(first) = files.iter().find(|f| f.conflict) {
        let Some(choice) = ask(Conflicts {
            count,
            example: first.to.clone(),
        }) else {
            job.cancel();
            report.cancelled = true;
            return report;
        };
        match choice {
            OnConflict::Skip => {
                files.retain(|f| !f.conflict);
                report.skipped = count;
            }
            OnConflict::Replace => {
                files.iter_mut().for_each(|f| f.replace = f.conflict);
            }
            // El nombre libre se busca al escribir: otro archivo de este lote podria ocuparlo.
            OnConflict::KeepBoth => {}
        }
    }

    job.items_total.store(files.len() as u64, Relaxed);
    let (renames, copies): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|f| f.action == Action::Rename);
    let bytes: u64 = copies.iter().map(|f| f.stamp.0).sum();
    job.bytes_total.store(bytes, Relaxed);

    let out = Mutex::new(report);
    let nothing_to_copy = copies.is_empty();
    // El turno por disco solo hace falta si se van a copiar datos.
    let turn = match dirs
        .first()
        .map(|d| &d.to)
        .or(copies.first().map(|f| &f.to))
    {
        Some(to) if !nothing_to_copy => match VolumeTurn::wait(to, job) {
            Some(turn) => Some(turn),
            None => {
                let mut report = out.into_inner().unwrap();
                report.cancelled = true;
                return report;
            }
        },
        _ => None,
    };
    if let Some(folder) = copies.first().and_then(|f| nearest_existing(&f.to))
        && let Some(free) = sys::free_space(&folder)
        && free < bytes
    {
        let mut report = out.into_inner().unwrap();
        report.failures.push(Failure::new(
            folder,
            format!(
                "No cabe en el disco: hacen falta {} y quedan {} libres",
                rx_core::format_size(bytes),
                rx_core::format_size(free)
            ),
        ));
        return report;
    }

    let missing = create_dirs(kind, &dirs, &out, job);
    let usable = |step: &&FileStep| !missing.iter().any(|dir| step.to.starts_with(dir));
    for step in renames.iter().filter(usable) {
        if !job.proceed() {
            break;
        }
        rename_step(step, &out, job);
    }

    let copies: Vec<_> = copies.iter().filter(usable).collect();
    let next = AtomicUsize::new(0);
    let copied: Vec<AtomicU32> = copies.iter().map(|_| AtomicU32::new(0)).collect();
    let threads = match copies.first() {
        Some(step) => sys::parallelism(&step.from).min(sys::parallelism(&step.to)),
        None => 0,
    };
    std::thread::scope(|scope| {
        for _ in 0..threads.min(copies.len()) {
            scope.spawn(|| {
                while job.proceed() {
                    let index = next.fetch_add(1, Relaxed);
                    let Some(step) = copies.get(index) else {
                        return;
                    };
                    if copy_step(kind, step, &out, job) {
                        copied[index].store(1, Relaxed);
                    }
                }
            });
        }
    });
    drop(turn);

    // Si se cancelo, lo copiado de una mudanza se queda y el origen sigue entero.
    if kind == Kind::Move && !job.is_cancelled() {
        for (step, _) in copies
            .iter()
            .zip(&copied)
            .filter(|(_, done)| done.load(Relaxed) == 1)
        {
            remove_source(step, &out);
        }
        // De dentro hacia fuera. Si queda algo (omitido o fallido), la carpeta no se borra.
        for dir in dirs.iter().rev() {
            let _ = std::fs::remove_dir(extended(&dir.from));
        }
    }
    let mut report = out.into_inner().unwrap();
    report.cancelled = job.is_cancelled();
    report
}

fn nearest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|p| sys::exists(p))
        .map(Path::to_path_buf)
}

/// Crea las carpetas, de fuera hacia dentro. Devuelve las que no se pudieron crear.
fn create_dirs(
    kind: Kind,
    dirs: &[DirStep],
    out: &Mutex<TransferReport>,
    job: &Job,
) -> Vec<PathBuf> {
    const KEPT_ATTRIBUTES: u32 = 0x1 | 0x2 | 0x4; // solo lectura, oculto, sistema
    let mut missing: Vec<PathBuf> = Vec::new();
    for dir in dirs.iter().filter(|d| d.create) {
        if job.is_cancelled() || missing.iter().any(|m| dir.to.starts_with(m)) {
            continue;
        }
        let result = std::fs::create_dir(extended(&dir.to));
        let mut report = out.lock().unwrap();
        match result {
            Ok(()) => {
                let attributes = dir.attributes & KEPT_ATTRIBUTES;
                if attributes != 0 {
                    sys::set_attributes(&dir.to, attributes);
                }
                if dir.top {
                    report.add_created(kind, &dir.from, &dir.to);
                }
            }
            Err(error) => {
                let pair = Pair {
                    from: dir.from.clone(),
                    to: dir.to.clone(),
                };
                report
                    .failures
                    .push(Failure::from_error(&dir.to, &error.into()).retry(pair));
                missing.push(dir.to.clone());
            }
        }
    }
    missing
}

impl TransferReport {
    fn add_created(&mut self, kind: Kind, from: &Path, to: &Path) {
        self.created.push(to.to_path_buf());
        if kind == Kind::Move {
            self.moved.push(Pair {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
            });
        }
    }
}

/// Da a `from` su nombre definitivo. Devuelve el nombre usado.
fn place(from: &Path, step: &FileStep) -> windows::core::Result<PathBuf> {
    let mut to = step.to.clone();
    // Con «conservar ambos», otro programa puede ocupar el nombre entre buscarlo y usarlo.
    for _ in 0..20 {
        if step.conflict && !step.replace {
            to = names::unique(&step.to, false);
        }
        match sys::move_file(from, &to, step.replace) {
            Err(error) if step.conflict && !step.replace && sys::is_exists(&error) => continue,
            result => return result.map(|()| to),
        }
    }
    sys::move_file(from, &to, false).map(|()| to)
}

fn finish(kind: Kind, step: &FileStep, to: &Path, out: &Mutex<TransferReport>, job: &Job) {
    job.items_done.fetch_add(1, Relaxed);
    let mut report = out.lock().unwrap();
    report.done += 1;
    if step.replace {
        report.replaced += 1;
    } else if step.top {
        report.add_created(kind, &step.from, to);
    }
}

fn rename_step(step: &FileStep, out: &Mutex<TransferReport>, job: &Job) {
    job.set_current(&step.from);
    match place(&step.from, step) {
        Ok(to) => finish(Kind::Move, step, &to, out, job),
        Err(error) => push_failure(step, &error, out),
    }
}

fn push_failure(step: &FileStep, error: &windows::core::Error, out: &Mutex<TransferReport>) {
    let pair = Pair {
        from: step.from.clone(),
        to: step.to.clone(),
    };
    // Restart Manager es lento: con el cerrojo suelto no frena a los demas hilos.
    let failure = Failure::from_error(&step.from, error).retry(pair);
    out.lock().unwrap().failures.push(failure);
}

/// Copia a un nombre temporal, comprueba y renombra. Devuelve si quedo completa.
fn copy_step(kind: Kind, step: &FileStep, out: &Mutex<TransferReport>, job: &Job) -> bool {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    job.set_current(&step.from);
    let temporary = step.to.with_file_name(format!(
        "~rx{:x}-{:x}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Relaxed)
    ));
    let result = sys::copy_file(&step.from, &temporary, step.stamp.0, job).and_then(|()| {
        let copy = sys::metadata(&temporary)?;
        let source = sys::metadata(&step.from)?;
        if copy.file_size() != source.file_size() {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "La copia no coincide con el original",
            ));
        }
        place(&temporary, step)
    });
    match result {
        Ok(to) => {
            finish(kind, step, &to, out, job);
            true
        }
        Err(error) => {
            let _ = sys::remove_file(&temporary);
            if !job.is_cancelled() {
                push_failure(step, &error, out);
            }
            false
        }
    }
}

/// Borra un original ya copiado, salvo que haya cambiado mientras tanto.
fn remove_source(step: &FileStep, out: &Mutex<TransferReport>) {
    let unchanged = sys::metadata(&step.from).is_ok_and(|m| sys::stamp(&m) == step.stamp);
    let failure = if !unchanged {
        Failure::new(
            &step.from,
            "Cambió durante la copia: se copió, pero el original se conserva",
        )
    } else if let Err(error) = sys::remove_file(&step.from) {
        let mut failure = Failure::from_error(&step.from, &error.into());
        failure.message = format!(
            "Se copió, pero no se pudo borrar el original. {}",
            failure.message
        );
        failure
    } else {
        return;
    };
    out.lock().unwrap().failures.push(failure);
}

#[cfg(test)]
mod tests;
