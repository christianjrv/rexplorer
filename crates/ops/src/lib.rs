//! Operaciones con archivos. Todo bloquea: usar siempre hilos de trabajo.
//!
//! Garantias:
//! - Una copia se escribe con nombre temporal y solo toma el definitivo al terminar.
//! - Mover entre discos borra el origen al final, y solo lo que se copio y comprobo.
//! - Los enlaces y uniones nunca se recorren.
//! - Un error no detiene lo demas: se acumula en el resultado.

mod delete;
mod job;
mod names;
mod sys;
mod transfer;

use std::path::{Path, PathBuf};

pub use delete::{Recycled, delete_permanently, recycle, restore};
pub use job::{Job, Snapshot};
pub use names::{NameError, check_name, unique};
pub use sys::parallelism;
pub use transfer::{Conflicts, Kind, OnConflict, Pair, TransferReport, into_folder, transfer};

/// Algo que no se pudo hacer.
#[derive(Clone, Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub message: String,
    /// Programas que tienen abierto el archivo.
    pub blockers: Vec<String>,
    /// Para repetir solo esta parte.
    pub retry: Option<Pair>,
}

impl Failure {
    pub(crate) fn new(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
            blockers: Vec::new(),
            retry: None,
        }
    }

    pub(crate) fn from_error(path: impl Into<PathBuf>, error: &windows::core::Error) -> Self {
        let path = path.into();
        let blockers = if sys::is_in_use(error) {
            sys::blockers(&path)
        } else {
            Vec::new()
        };
        Self {
            message: sys::describe(error),
            blockers,
            path,
            retry: None,
        }
    }

    pub(crate) fn retry(mut self, pair: Pair) -> Self {
        self.retry = Some(pair);
        self
    }
}

/// Cambia el nombre de un elemento. Nunca sustituye a otro.
pub fn rename(path: &Path, new_name: &str) -> Result<PathBuf, Box<Failure>> {
    check_name(new_name).map_err(|e| Failure::new(path, e.to_string()))?;
    let target = path.with_file_name(new_name);
    sys::move_file(path, &target, false).map_err(|e| Failure::from_error(path, &e))?;
    Ok(target)
}

/// Crea una carpeta con un nombre libre basado en `name`.
pub fn create_folder(parent: &Path, name: &str) -> Result<PathBuf, Box<Failure>> {
    let path = unique(&parent.join(name), false);
    std::fs::create_dir(rx_fs::extended(&path))
        .map_err(|e| Failure::from_error(&path, &e.into()))?;
    Ok(path)
}

/// Crea un archivo vacio con un nombre libre basado en `name`.
pub fn create_file(parent: &Path, name: &str) -> Result<PathBuf, Box<Failure>> {
    let path = unique(&parent.join(name), false);
    std::fs::File::create_new(rx_fs::extended(&path))
        .map_err(|e| Failure::from_error(&path, &e.into()))?;
    Ok(path)
}

#[cfg(test)]
mod testing;
