//! Indice de nombres de los discos NTFS.
//!
//! El servicio `rexplorer-index` lee la tabla de archivos (MFT) y sigue el diario de cambios
//! (USN); la aplicacion le pregunta por una canalizacion. Solo entrega nombres y metadatos.

pub mod check;
pub mod client;
pub mod index;
pub mod protocol;
pub mod record;
pub mod server;
pub mod setup;
pub mod store;
pub mod volume;
