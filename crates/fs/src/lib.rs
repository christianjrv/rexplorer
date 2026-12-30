//! Acceso al sistema de archivos. Casi todo aqui puede bloquear: nunca llamar desde el hilo de la interfaz.

mod identity;
mod list;
mod path;
mod places;
mod pool;
mod search;
mod size;
mod time;
mod walk;
mod watch;

pub use identity::{FileId, entry, file_id, in_recycle_bin, locate};
pub use list::{Cancel, ListEvent, enumerate, list_sorted};
pub use path::extended;
pub use places::{
    Drive, DriveDetails, DriveKind, Place, PlaceKind, drive_details, drive_kind, drives, places,
};
pub use pool::{run_on_volume, volume_key};
pub use search::{Batch, search};
pub use size::{FolderSize, folder_size};
pub use time::{clock, to_local};
pub use walk::SearchRoot;
pub use watch::{Watcher, watch};
