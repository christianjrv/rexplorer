//! Modelo de datos del explorador. Sin Windows ni interfaz.

mod entry;
mod format;
mod history;
mod query;
mod selection;
mod sort;

pub use entry::Entry;
pub use format::{format_date, format_size, to_unix_seconds};
pub use history::History;
pub use query::{Clock, Facts, Query};
pub use selection::Selection;
pub use sort::{Direction, SortBy, fold, natural_cmp, sort_entries};
