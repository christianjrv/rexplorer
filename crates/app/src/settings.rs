//! Ajustes y vistas por carpeta. Se leen una vez al arrancar; despues, un hilo aparte escribe
//! los cambios, asi que la interfaz nunca espera al disco.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, Global};
use rusqlite::Connection;
use rx_core::{Direction, SortBy};
use serde::{Deserialize, Serialize};

use crate::tags::{Tag, Tagged, Tags};

/// Si el disco no responde, se arranca con los valores de siempre.
const PATIENCE: Duration = Duration::from_secs(1);
/// Carpetas recordadas; se olvidan las que hace mas que no cambian.
const MAX_FOLDERS: u32 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    Details,
    Icons,
}

/// Columnas ademas del nombre, de izquierda a derecha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Column {
    /// Solo en resultados de busqueda.
    Location,
    Modified,
    Kind,
    Size,
}

impl Column {
    pub const ALL: [Self; 4] = [Self::Location, Self::Modified, Self::Kind, Self::Size];

    pub fn label(self) -> &'static str {
        match self {
            Self::Location => "Ubicación",
            Self::Modified => "Modificado",
            Self::Kind => "Tipo",
            Self::Size => "Tamaño",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnState {
    pub width: f32,
    pub visible: bool,
}

/// Como se ve una carpeta.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FolderView {
    pub view: ViewMode,
    pub sort: (SortBy, Direction),
    /// En el orden de [`Column::ALL`].
    pub columns: [ColumnState; 4],
}

impl Default for FolderView {
    fn default() -> Self {
        Self {
            view: ViewMode::Details,
            sort: (SortBy::Name, Direction::Ascending),
            columns: [260., 140., 120., 90.].map(|width| ColumnState {
                width,
                visible: true,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowPlace {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub theme: ThemeChoice,
    pub show_hidden: bool,
    pub reopen_tabs: bool,
    /// Calcular cuanto ocupan las carpetas a la vista.
    pub folder_sizes: bool,
    /// Panel de detalles a la derecha.
    pub details: bool,
    /// Pestañas al cerrar por ultima vez.
    pub tabs: Vec<String>,
    pub active_tab: usize,
    pub window: Option<WindowPlace>,
    /// Vista de las carpetas en las que no se ha cambiado nada.
    pub default_view: FolderView,
    /// Extensiones de otros programas que se colgaron: CLSID y nombre.
    pub blocked: BTreeMap<String, String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            show_hidden: false,
            reopen_tabs: true,
            folder_sizes: true,
            details: false,
            tabs: Vec::new(),
            active_tab: 0,
            window: None,
            default_view: FolderView::default(),
            blocked: BTreeMap::new(),
        }
    }
}

pub enum Write {
    Folder(String, String),
    ForgetFolders,
    Preferences(String),
    /// Todas las etiquetas.
    Tags(String),
    /// Un archivo etiquetado; `None` si ya no lo esta.
    Tagged(String, Option<String>),
    Flush(mpsc::Sender<()>),
}

#[derive(Default)]
struct Loaded {
    preferences: Preferences,
    folders: HashMap<String, FolderView>,
    /// `None` la primera vez.
    tags: Option<Vec<Tag>>,
    tagged: HashMap<String, Tagged>,
}

pub struct Settings {
    preferences: Preferences,
    folders: HashMap<String, FolderView>,
    /// Sin el, los cambios duran lo que la aplicacion.
    writer: Option<mpsc::Sender<Write>>,
}

struct SharedSettings(Entity<Settings>);

impl Global for SharedSettings {}

/// `%LOCALAPPDATA%\rexplorer`.
pub fn data_folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("rexplorer"))
}

/// Windows no distingue mayusculas en las rutas.
pub fn key(folder: &Path) -> String {
    folder.to_string_lossy().to_lowercase()
}

impl Settings {
    /// `folder` es donde se guardan. Sin ella, nada se guarda.
    pub fn install(folder: Option<PathBuf>, cx: &mut App) {
        let (loaded, writer) = match folder {
            Some(folder) => Self::open(folder),
            None => Default::default(),
        };
        Tags::install(loaded.tags, loaded.tagged, writer.clone(), cx);
        let settings = Self {
            preferences: loaded.preferences,
            folders: loaded.folders,
            writer,
        };
        let settings = cx.new(|_| settings);
        cx.set_global(SharedSettings(settings.clone()));
        cx.on_app_quit(move |cx| {
            settings.read(cx).flush();
            async {}
        })
        .detach();
    }

    fn open(folder: PathBuf) -> (Loaded, Option<mpsc::Sender<Write>>) {
        let (sender, receiver) = mpsc::channel();
        let (loaded, result) = mpsc::channel();
        std::thread::spawn(move || {
            let Some(database) = open_database(&folder) else {
                return;
            };
            let _ = loaded.send(read_all(&database));
            for write in receiver {
                // Si un cambio no se puede guardar, sigue valiendo hasta cerrar.
                let _ = apply(&database, write);
            }
        });
        let loaded = result.recv_timeout(PATIENCE).ok();
        // Si no se pudo leer, tampoco se escribe: se perderia lo que hubiera.
        let writer = loaded.is_some().then_some(sender);
        (loaded.unwrap_or_default(), writer)
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SharedSettings>().0.clone()
    }

    fn write(&self, write: Write) {
        if let Some(writer) = &self.writer {
            let _ = writer.send(write);
        }
    }

    /// Espera a que lo pendiente este en el disco.
    pub fn flush(&self) {
        let (sender, receiver) = mpsc::channel();
        self.write(Write::Flush(sender));
        let _ = receiver.recv_timeout(PATIENCE);
    }

    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    pub fn change(&mut self, change: impl FnOnce(&mut Preferences), cx: &mut Context<Self>) {
        let before = self.preferences.clone();
        change(&mut self.preferences);
        if self.preferences != before {
            if let Ok(text) = serde_json::to_string(&self.preferences) {
                self.write(Write::Preferences(text));
            }
            cx.notify();
        }
    }

    pub fn folder_view(&self, folder: &Path) -> FolderView {
        let known = self.folders.get(&key(folder));
        known.unwrap_or(&self.preferences.default_view).clone()
    }

    pub fn remember(&mut self, folder: &Path, view: FolderView) {
        let key = key(folder);
        if let Ok(text) = serde_json::to_string(&view) {
            self.write(Write::Folder(key.clone(), text));
        }
        self.folders.insert(key, view);
    }

    pub fn remembered(&self) -> usize {
        self.folders.len()
    }

    pub fn forget_folders(&mut self, cx: &mut Context<Self>) {
        self.folders.clear();
        self.write(Write::ForgetFolders);
        cx.notify();
    }
}

fn open_database(folder: &Path) -> Option<Connection> {
    std::fs::create_dir_all(folder).ok()?;
    let path = folder.join("rexplorer.db");
    let open = || -> rusqlite::Result<Connection> {
        let database = Connection::open(&path)?;
        database.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS ajustes (clave TEXT PRIMARY KEY, valor TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS carpetas (
                 ruta TEXT PRIMARY KEY, vista TEXT NOT NULL, cambiada INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS etiquetados (ruta TEXT PRIMARY KEY, datos TEXT NOT NULL);",
        )?;
        Ok(database)
    };
    let is_damaged = |error: &rusqlite::Error| {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        matches!(
            error.sqlite_error_code(),
            Some(DatabaseCorrupt | NotADatabase)
        )
    };
    match open() {
        Ok(database) => Some(database),
        Err(error) if is_damaged(&error) => {
            // Dañada: se aparta, por si se quiere rescatar, y se empieza otra.
            std::fs::rename(&path, folder.join("rexplorer-dañada.db")).ok()?;
            open().ok()
        }
        Err(_) => None,
    }
}

fn read_all(database: &Connection) -> Loaded {
    fn setting<T: serde::de::DeserializeOwned>(database: &Connection, name: &str) -> Option<T> {
        let query = "SELECT valor FROM ajustes WHERE clave = ?1";
        let text = database.query_row(query, [name], |row| row.get::<_, String>(0));
        serde_json::from_str(&text.ok()?).ok()
    }
    fn table<T: serde::de::DeserializeOwned>(
        database: &Connection,
        query: &str,
    ) -> rusqlite::Result<HashMap<String, T>> {
        let mut query = database.prepare(query)?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?;
        let read = |(path, text): (String, String)| Some((path, serde_json::from_str(&text).ok()?));
        Ok(rows.flatten().filter_map(read).collect())
    }
    let folders = table(database, "SELECT ruta, vista FROM carpetas");
    let tagged = table(database, "SELECT ruta, datos FROM etiquetados");
    Loaded {
        preferences: setting(database, "preferencias").unwrap_or_default(),
        folders: folders.unwrap_or_default(),
        tags: setting(database, "etiquetas"),
        tagged: tagged.unwrap_or_default(),
    }
}

fn save(database: &Connection, name: &str, value: String) -> rusqlite::Result<()> {
    let query = "INSERT OR REPLACE INTO ajustes VALUES (?1, ?2)";
    database.execute(query, [name, &value]).map(drop)
}

fn apply(database: &Connection, write: Write) -> rusqlite::Result<()> {
    match write {
        Write::Folder(path, view) => {
            database.execute(
                "INSERT OR REPLACE INTO carpetas VALUES (?1, ?2, unixepoch('subsec') * 1000)",
                [path, view],
            )?;
            database.execute(
                "DELETE FROM carpetas WHERE ruta IN
                 (SELECT ruta FROM carpetas ORDER BY cambiada DESC LIMIT -1 OFFSET ?1)",
                [MAX_FOLDERS],
            )?;
        }
        Write::ForgetFolders => drop(database.execute("DELETE FROM carpetas", [])?),
        Write::Preferences(text) => save(database, "preferencias", text)?,
        Write::Tags(text) => save(database, "etiquetas", text)?,
        Write::Tagged(path, Some(data)) => {
            database.execute(
                "INSERT OR REPLACE INTO etiquetados VALUES (?1, ?2)",
                [path, data],
            )?;
        }
        Write::Tagged(path, None) => {
            database.execute("DELETE FROM etiquetados WHERE ruta = ?1", [path])?;
        }
        Write::Flush(done) => drop(done.send(())),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn everything_survives_a_restart(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("rx-ajustes-{}", std::process::id()));
        let photos = Path::new(r"D:\Fotos");
        let view = FolderView {
            view: ViewMode::Icons,
            sort: (SortBy::Size, Direction::Descending),
            ..Default::default()
        };
        cx.update(|cx| Settings::install(Some(folder.clone()), cx));
        let settings = cx.read(Settings::global);
        settings.update(cx, |s, cx| {
            assert_eq!(s.folder_view(photos), FolderView::default());
            s.remember(photos, view.clone());
            s.change(|p| p.theme = ThemeChoice::Dark, cx);
        });
        let new = cx.read(Tags::global).update(cx, |tags, cx| {
            assert_eq!(tags.list().len(), 5);
            tags.set(&[photos.to_path_buf()], 1, true, cx);
            tags.set(&[photos.to_path_buf()], 2, true, cx);
            tags.set(&[photos.to_path_buf()], 1, false, cx);
            let new = tags.create(cx);
            assert!(tags.rename(new, " Viajes ", cx) && !tags.rename(new, "trabajo", cx));
            tags.delete(3, cx);
            new
        });
        settings.update(cx, |s, _| s.flush());
        let (again, _) = Settings::open(folder);
        // Windows no distingue mayusculas.
        assert_eq!(again.folders[&key(Path::new(r"d:\fotos"))], view);
        assert_eq!(again.preferences.theme, ThemeChoice::Dark);
        let tags = again.tags.unwrap();
        assert!(tags.iter().any(|t| t.id == new && t.name == "Viajes"));
        assert!(tags.len() == 5 && tags.iter().all(|t| t.id != 3));
        assert_eq!(again.tagged[&key(photos)].tags, [2]);
    }

    #[test]
    fn a_damaged_file_is_set_aside() {
        let folder = std::env::temp_dir().join(format!("rx-dañada-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("rexplorer.db"), "x".repeat(4096)).unwrap();
        let (_, writer) = Settings::open(folder.clone());
        assert!(writer.is_some());
        assert!(folder.join("rexplorer-dañada.db").exists());
    }

    #[test]
    fn older_preferences_still_load() {
        let old: Preferences =
            serde_json::from_str(r#"{"theme":"Light","desconocido":1}"#).unwrap();
        assert_eq!(old.theme, ThemeChoice::Light);
        assert!(old.reopen_tabs);
    }
}
