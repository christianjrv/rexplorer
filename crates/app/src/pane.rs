//! Una pestaña: contenido de una carpeta, seleccion, orden, filtro y vista.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, Entity, EventEmitter, ExternalPaths,
    FocusHandle, Focusable, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, PlatformInput, Point, Render, RenderImage, Role,
    ScrollStrategy, SharedString, Task, UniformListScrollHandle, Window, actions, canvas, div, img,
    point, prelude::*, px, uniform_list,
};
use rx_core::{
    Direction, Entry, History, Query, Selection, SortBy, fold, format_date, format_size,
    sort_entries,
};
use rx_fs::{Cancel, ListEvent, Watcher, list_sorted, run_on_volume, volume_key, watch};
use rx_ops::Kind;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_SHIFT,
};

use crate::bench::ScrollBench;
use crate::clipboard::CutFiles;
use crate::drag_out::{drag_files, is_ours};
use crate::folder_sizes::{FolderSizes, Shown, Wanted};
use crate::operations::{Request, text_button};
use crate::search::{self, Ask, Scope, SharedSort, Source, Update};
pub use crate::settings::ViewMode;
use crate::settings::{Column, FolderView, Settings};
use crate::shell::{ImageKey, Shell};
use crate::tags::{Tag, Tags};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{Theme, Tooltip, accessible, cell, chip, dot, glyph, icon, plural, thousands};

const ROW_HEIGHT: Pixels = px(32.);
/// Aire a los lados de cada fila.
const INSET: Pixels = px(6.);
const TILE_WIDTH: Pixels = px(116.);
const TILE_HEIGHT: Pixels = px(116.);
const DRAG_THRESHOLD: f32 = 5.;
/// Zona sensible para cambiar el ancho de una columna.
const GRIP: Pixels = px(5.);
/// Filtrar esto cuesta menos que un fotograma.
const FILTER_AT_ONCE: u32 = 10_000;
const DETAILS_WIDTH: Pixels = px(272.);
/// Con la ventana mas estrecha, los detalles dejarian sin sitio a la lista.
pub const ROOM_FOR_DETAILS: Pixels = px(860.);
/// Con el nombre mas estrecho, de las etiquetas solo se ve el color.
const ROOM_FOR_CHIPS: f32 = 300.;
const SCROLLBAR_WIDTH: Pixels = px(12.);
/// Espera antes de avisar de que un disco tarda.
const SLOW_AFTER: Duration = Duration::from_secs(1);
/// El servicio revisa los cambios dos veces por segundo.
const INDEX_DELAY: Duration = Duration::from_millis(800);
const TYPE_AHEAD: Duration = Duration::from_millis(900);

actions!(
    pane,
    [
        Up,
        Down,
        Left,
        Right,
        PageUp,
        PageDown,
        First,
        Last,
        ExtendUp,
        ExtendDown,
        ExtendLeft,
        ExtendRight,
        ExtendFirst,
        ExtendLast,
        Open,
        GoBack,
        GoForward,
        GoUp,
        Refresh,
        SelectAll,
        ClearSelection,
        FocusFilter,
        ViewDetails,
        ViewIcons,
        Rename,
        Delete,
        DeleteForever,
        Copy,
        Cut,
        Paste,
        NewFolder,
        Undo,
        ShowMenu,
        SortName,
        SortModified,
        SortKind,
        SortSize,
        OpenLocation
    ]
);

pub fn bind_keys(cx: &mut App) {
    let list = Some("Pane");
    cx.bind_keys([
        KeyBinding::new("up", Up, list),
        KeyBinding::new("down", Down, list),
        KeyBinding::new("left", Left, list),
        KeyBinding::new("right", Right, list),
        KeyBinding::new("pageup", PageUp, list),
        KeyBinding::new("pagedown", PageDown, list),
        KeyBinding::new("home", First, list),
        KeyBinding::new("end", Last, list),
        KeyBinding::new("shift-up", ExtendUp, list),
        KeyBinding::new("shift-down", ExtendDown, list),
        KeyBinding::new("shift-left", ExtendLeft, list),
        KeyBinding::new("shift-right", ExtendRight, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        KeyBinding::new("enter", Open, list),
        KeyBinding::new("backspace", GoUp, list),
        KeyBinding::new("ctrl-a", SelectAll, list),
        KeyBinding::new("escape", ClearSelection, list),
        KeyBinding::new("f2", Rename, list),
        KeyBinding::new("delete", Delete, list),
        KeyBinding::new("ctrl-d", Delete, list),
        KeyBinding::new("shift-delete", DeleteForever, list),
        KeyBinding::new("ctrl-c", Copy, list),
        KeyBinding::new("ctrl-x", Cut, list),
        KeyBinding::new("ctrl-v", Paste, list),
        KeyBinding::new("ctrl-z", Undo, list),
        KeyBinding::new("menu", ShowMenu, list),
        KeyBinding::new("shift-f10", ShowMenu, list),
        KeyBinding::new("alt-1", SortName, list),
        KeyBinding::new("alt-2", SortModified, list),
        KeyBinding::new("alt-3", SortKind, list),
        KeyBinding::new("alt-4", SortSize, list),
        KeyBinding::new("ctrl-enter", OpenLocation, list),
        KeyBinding::new("ctrl-shift-n", NewFolder, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("alt-up", GoUp, None),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new("ctrl-r", Refresh, None),
        KeyBinding::new("ctrl-f", FocusFilter, None),
        KeyBinding::new("ctrl-1", ViewDetails, None),
        KeyBinding::new("ctrl-2", ViewIcons, None),
    ]);
}

pub enum PaneEvent {
    /// Cambio la carpeta, o su estado de carga.
    Changed,
    OpenInNewTab(PathBuf),
    Request(Request),
    DeleteForever(Vec<PathBuf>),
    Clipboard {
        paths: Vec<PathBuf>,
        cut: bool,
    },
    Paste(PathBuf),
    /// Menu contextual de la seleccion o, sin ella, de la carpeta.
    Menu {
        at: Point<Pixels>,
        extended: bool,
    },
    /// Menu para elegir columnas.
    ColumnMenu(Point<Pixels>),
}

impl EventEmitter<PaneEvent> for Pane {}

enum LoadState {
    Loading { slow: bool },
    Ready,
    Failed(SharedString),
}

pub struct Pane {
    history: History,
    entries: Arc<Vec<Entry>>,
    /// Indices de `entries` que se muestran, en orden de pantalla.
    visible: Arc<Vec<u32>>,
    /// Lista de la que salio `visible`.
    filtered: Arc<Vec<Entry>>,
    selection: Selection,
    /// Vista, orden y columnas de esta carpeta.
    look: FolderView,
    /// Columna que se esta ensanchando, posicion del raton al empezar y ancho de entonces.
    resizing: Option<(Column, Pixels, f32)>,
    show_hidden: bool,
    scope: Scope,
    search: Option<Search>,
    search_sort: SharedSort,
    /// Contenido de la carpeta mientras se ven resultados de busqueda.
    folder: Arc<Vec<Entry>>,
    pub filter: Entity<TextInput>,
    filter_text: SharedString,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Distancia entre el raton y el borde superior del tirador.
    thumb_grab: Option<Pixels>,
    press: Option<Press>,
    renaming: Option<Renaming>,
    typed: (String, Option<Instant>),
    /// Nombre que se seleccionara al terminar de cargar (al subir, la carpeta de la que se sale).
    select_after_load: Vec<PathBuf>,
    rename_after_load: bool,
    state: LoadState,
    first_rows: Option<Duration>,
    list_time: Duration,
    message: SharedString,
    /// Iconos y miniaturas a la vista que aun no han llegado.
    missing: RefCell<Vec<ImageKey>>,
    /// Carpetas a la vista cuyo tamaño hay que calcular.
    unsized_folders: RefCell<Vec<Wanted>>,
    /// Se ordena por tamaño: repetirlo cuando se sepan todos.
    sort_when_sized: bool,
    cancel: Cancel,
    watcher: Option<Watcher>,
    refresh_pending: bool,
    _load: Task<()>,
    _slow: Task<()>,
    _filtering: Task<()>,
    _sorting: Task<()>,
    bench: Option<ScrollBench>,
}

/// Busqueda en marcha o terminada. Al soltarla, se detiene.
struct Search {
    source: Option<Source>,
    total: u64,
    limited: bool,
    done: bool,
    cancel: Cancel,
    _task: Task<()>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Renaming {
    index: u32,
    input: Entity<TextInput>,
}

struct Press {
    origin: Point<Pixels>,
    /// Se pulso algo ya seleccionado: si no se arrastra, al soltar queda como unica seleccion.
    collapse_to: Option<u32>,
}

enum LoadEvent {
    List(ListEvent),
    Watching(Watcher),
    Changed,
    Failed(std::io::Error),
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Focusable for Pane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Pane {
    pub fn new(path: PathBuf, show_hidden: bool, bench: bool, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new("Buscar", cx));
        cx.observe(&filter, |this, input, cx| {
            let text = input.read(cx).text();
            if text != this.filter_text {
                this.filter_text = text;
                this.selection.clear();
                this.search_or_filter(cx);
            }
        })
        .detach();
        cx.observe(&Shell::global(cx), |_, _, cx| cx.notify())
            .detach();
        cx.observe(&FolderSizes::global(cx), |this, sizes, cx| {
            if this.sort_when_sized && !sizes.read(cx).is_working_for(cx.entity_id()) {
                this.sort_when_sized = false;
                this.sort_now(cx);
            }
            cx.notify();
        })
        .detach();
        cx.observe(&Tags::global(cx), |this, _, cx| {
            let query = Query::parse(&this.filter_text, rx_fs::clock());
            if !query.tags().is_empty() {
                this.search_or_filter(cx);
            }
            cx.notify();
        })
        .detach();
        let id = cx.entity_id();
        cx.on_release(move |_, cx| FolderSizes::global(cx).update(cx, |s, _| s.release(id)))
            .detach();
        let look = Settings::global(cx).read(cx).folder_view(&path);
        let mut this = Self {
            history: History::new(path),
            entries: Arc::default(),
            visible: Arc::default(),
            selection: Selection::default(),
            look,
            resizing: None,
            show_hidden,
            scope: Scope::Here,
            search: None,
            search_sort: SharedSort::default(),
            folder: Arc::default(),
            filter,
            filter_text: "".into(),
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            thumb_grab: None,
            press: None,
            renaming: None,
            typed: (String::new(), None),
            select_after_load: Vec::new(),
            rename_after_load: false,
            state: LoadState::Loading { slow: false },
            first_rows: None,
            list_time: Duration::ZERO,
            message: "".into(),
            filtered: Arc::default(),
            missing: RefCell::default(),
            unsized_folders: RefCell::default(),
            sort_when_sized: false,
            cancel: Cancel::default(),
            watcher: None,
            refresh_pending: false,
            _load: Task::ready(()),
            _slow: Task::ready(()),
            _filtering: Task::ready(()),
            _sorting: Task::ready(()),
            bench: bench.then(ScrollBench::default),
        };
        this.load(cx);
        this
    }

    pub fn path(&self) -> &Path {
        self.history.current()
    }

    pub fn title(&self) -> SharedString {
        let path = self.path();
        match path.file_name() {
            Some(name) => name.to_string_lossy().into_owned().into(),
            None => path
                .display()
                .to_string()
                .trim_end_matches('\\')
                .to_owned()
                .into(),
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_go_forward()
    }

    pub fn can_go_up(&self) -> bool {
        self.path().parent().is_some()
    }

    pub fn view(&self) -> ViewMode {
        self.look.view
    }

    pub fn navigate(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // Con una busqueda a la vista, ir a la misma carpeta es volver a ella.
        if path != self.path() || !self.filter_text.is_empty() {
            self.history.visit(path);
            self.arrive(cx);
        }
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        let left = self.path().to_path_buf();
        if self.history.go_back() {
            self.select_after_load = vec![left];
            self.arrive(cx);
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if self.history.go_forward() {
            self.arrive(cx);
        }
    }

    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        let left = self.path().to_path_buf();
        if let Some(parent) = left.parent() {
            self.history.visit(parent.to_path_buf());
            self.select_after_load = vec![left];
            self.arrive(cx);
        }
    }

    pub fn set_view(&mut self, view: ViewMode, cx: &mut Context<Self>) {
        self.look.view = view;
        self.remember_look(cx);
        self.reveal_cursor();
        cx.notify();
    }

    pub fn set_show_hidden(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_hidden = show;
        self.search_or_filter(cx);
    }

    /// Guarda como se ve esta carpeta. Solo cuando el usuario cambia algo.
    fn remember_look(&self, cx: &mut Context<Self>) {
        let (path, look) = (self.path().to_path_buf(), self.look.clone());
        Settings::global(cx).update(cx, |settings, _| settings.remember(&path, look));
    }

    pub fn look(&self) -> &FolderView {
        &self.look
    }

    /// Los ajustes cambiaron: puede que esta carpeta ya no tenga vista propia.
    pub fn reload_look(&mut self, cx: &mut Context<Self>) {
        let look = Settings::global(cx).read(cx).folder_view(self.path());
        if look != self.look {
            let resort = look.sort != self.look.sort;
            self.look = look;
            if resort && self.search.is_none() {
                self.load(cx);
            }
            cx.notify();
        }
    }

    pub fn toggle_column(&mut self, column: Column, cx: &mut Context<Self>) {
        let state = &mut self.look.columns[column as usize];
        state.visible = !state.visible;
        self.remember_look(cx);
        cx.notify();
    }

    pub fn is_column_visible(&self, column: Column) -> bool {
        self.look.columns[column as usize].visible
            && (column != Column::Location || self.is_searching())
    }

    // --- Busqueda ---

    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.search_or_filter(cx);
            cx.notify();
        }
    }

    /// Repite la busqueda, por ejemplo tras borrar uno de los resultados.
    pub fn search_again(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &self.search else { return };
        // El indice se entera de los cambios un instante despues que nosotros.
        let wait = match search.source {
            Some(Source::Walk) => Duration::ZERO,
            _ => INDEX_DELAY,
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if this.search.is_some() {
                    this.search_or_filter(cx);
                }
            });
        })
        .detach();
    }

    fn search_or_filter(&mut self, cx: &mut Context<Self>) {
        let query = Query::parse(&self.filter_text, rx_fs::clock());
        if self.scope != Scope::Here && !query.is_empty() {
            self.start_search(cx);
        } else if self.search.take().is_some() {
            self.entries = std::mem::take(&mut self.folder);
            self.selection.clear();
            self.renaming = None;
            self.apply_filter(cx);
            // Mientras se buscaba no se vigilaba la carpeta.
            self.load(cx);
        } else {
            self.apply_filter(cx);
        }
    }

    /// Archivos con las etiquetas que se piden en la busqueda, si se pide alguna.
    fn tagged(&self, cx: &App) -> Option<Vec<PathBuf>> {
        let query = Query::parse(&self.filter_text, rx_fs::clock());
        (!query.tags().is_empty()).then(|| Tags::global(cx).read(cx).matching(query.tags()))
    }

    /// Busca en todo el equipo lo que tenga esta etiqueta.
    pub fn show_tag(&mut self, name: &str, cx: &mut Context<Self>) {
        let text = tag_query(name);
        self.scope = Scope::Everywhere;
        self.selection.clear();
        self.filter_text = text.clone().into();
        let end = text.len();
        self.filter
            .update(cx, |input, cx| input.set_text(text, end..end, cx));
        self.search_or_filter(cx);
        Tags::global(cx).update(cx, |tags, cx| tags.reconcile(None, cx));
    }

    pub fn is_showing_tag(&self, name: &str) -> bool {
        self.scope == Scope::Everywhere && *self.filter_text == *tag_query(name)
    }

    fn start_search(&mut self, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.cancel.cancel();
            self._load = Task::ready(());
            self._filtering = Task::ready(());
            self._sorting = Task::ready(());
            self.watcher = None;
            self.refresh_pending = false;
            if matches!(self.state, LoadState::Ready) {
                self.folder = self.entries.clone();
            }
            self.state = LoadState::Ready;
            self.renaming = None;
            *self.search_sort.lock().unwrap() = None;
        }
        let ask = Ask {
            text: self.filter_text.to_string(),
            folder: (self.scope == Scope::Subfolders).then(|| self.path().to_path_buf()),
            hidden: self.show_hidden,
            sort: self.search_sort.clone(),
            tagged: self.tagged(cx),
        };
        let cancel = Cancel::default();
        let (sender, receiver) = async_channel::unbounded();
        let stop = cancel.clone();
        std::thread::spawn(move || {
            search::run(&ask, &stop, |update| {
                let _ = sender.send_blocking(update);
            })
        });
        let task = cx.spawn(async move |this, cx| {
            while let Ok(update) = receiver.recv().await {
                if this
                    .update(cx, |this, cx| this.on_search(update, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
        // Lo anterior sigue a la vista hasta que llegue algo: asi no parpadea al escribir.
        self.search = Some(Search {
            source: self.search.as_ref().and_then(|s| s.source),
            total: 0,
            limited: false,
            done: false,
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn on_search(&mut self, update: Update, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        search.source = Some(update.source);
        search.total = update.total;
        search.limited = update.limited;
        search.done = update.done;
        self.install(update.entries, cx);
    }

    /// Vacia el campo de busqueda y vuelve a mostrar solo esta carpeta.
    fn clear_filter(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.folder = Arc::default();
        self.scope = Scope::Here;
        self.filter_text = "".into();
        self.filter
            .update(cx, |input, cx| input.set_text("", 0..0, cx));
    }

    /// Al pulsar Intro en la busqueda: a la lista, por el primer resultado.
    pub fn select_first(&mut self, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            self.move_to_row(0, false, cx);
        }
    }

    /// Va a la carpeta del elemento seleccionado y lo deja seleccionado.
    pub fn open_location(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_paths().into_iter().next() else {
            return;
        };
        if let Some(folder) = path.parent().map(Path::to_path_buf) {
            self.show(folder, vec![path], cx);
        }
    }

    /// Muestra `folder` con `select` seleccionado.
    pub fn show(&mut self, folder: PathBuf, select: Vec<PathBuf>, cx: &mut Context<Self>) {
        if folder != self.path() {
            self.history.visit(folder);
        }
        self.select_after_load = select;
        self.arrive(cx);
    }

    /// Deja la vista limpia para la carpeta actual del historial y la carga.
    fn arrive(&mut self, cx: &mut Context<Self>) {
        self.entries = Arc::default();
        self.visible = Arc::default();
        self.filtered = self.entries.clone();
        self.selection.clear();
        self.message = "".into();
        self.renaming = None;
        self.clear_filter(cx);
        self.look = Settings::global(cx).read(cx).folder_view(self.path());
        self.sort_when_sized = false;
        let id = cx.entity_id();
        FolderSizes::global(cx).update(cx, |sizes, _| sizes.release(id));
        self.scroll_to_top();
        self.load(cx);
    }

    fn scroll_to_top(&self) {
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(Point::default());
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        Shell::global(cx).update(cx, |shell, _| shell.forget_failures());
        FolderSizes::global(cx).update(cx, |sizes, _| sizes.expire());
        if self.is_searching() {
            self.search_or_filter(cx);
        } else {
            self.load(cx);
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        // Cancelar el listado anterior y soltar su tarea descarta tambien sus respuestas tardias.
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.watcher = None;
        self.refresh_pending = false;
        self._sorting = Task::ready(());
        self.first_rows = None;
        self.state = LoadState::Loading { slow: false };
        // Al recargar se conserva lo que ya se ve hasta tener la lista completa.
        let replacing = !self.entries.is_empty();

        let (sender, receiver) = async_channel::unbounded();
        let (path, cancel) = (self.path().to_path_buf(), self.cancel.clone());
        let (by, direction) = self.look.sort;
        let started = Instant::now();
        run_on_volume(&path.clone(), move || {
            if cancel.is_cancelled() {
                return;
            }
            // Se vigila antes de listar: asi ningun cambio cae entre ambas cosas.
            let changes = sender.clone();
            if let Ok(watcher) = watch(&path, move |ok| {
                // Si dejo de poder vigilarse (por ejemplo, se borro), releer muestra el motivo.
                let _ = ok;
                let _ = changes.send_blocking(LoadEvent::Changed);
            }) {
                let _ = sender.send_blocking(LoadEvent::Watching(watcher));
            }
            let result = list_sorted(&path, by, direction, &cancel, |event| {
                let _ = sender.send_blocking(LoadEvent::List(event));
            });
            if let Err(error) = result {
                let _ = sender.send_blocking(LoadEvent::Failed(error));
            }
        });
        self._load = cx.spawn(async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                let updated = this.update(cx, |this, cx| {
                    this.on_load_event(event, replacing, started, cx)
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        self._slow = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if let LoadState::Loading { slow } = &mut this.state {
                    *slow = true;
                    cx.notify();
                }
            });
        });
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn on_load_event(
        &mut self,
        event: LoadEvent,
        replacing: bool,
        started: Instant,
        cx: &mut Context<Self>,
    ) {
        match event {
            LoadEvent::Watching(watcher) => self.watcher = Some(watcher),
            LoadEvent::Changed => self.refresh_soon(cx),
            LoadEvent::List(ListEvent::Partial(entries)) => {
                self.first_rows.get_or_insert(started.elapsed());
                if !replacing {
                    self.install(entries, cx);
                }
            }
            LoadEvent::List(ListEvent::Done(entries)) => {
                self.first_rows.get_or_insert(started.elapsed());
                self.list_time = started.elapsed();
                self.state = LoadState::Ready;
                let folder = self.path().to_path_buf();
                Tags::global(cx).update(cx, |tags, cx| tags.reconcile(Some(&folder), cx));
                if self.look.sort.0 == SortBy::Size && entries.iter().any(Entry::is_dir) {
                    // Al listar no se sabe lo que ocupan las carpetas.
                    self.sort_then(entries, cx, |this, entries, cx| {
                        this.install(entries, cx);
                        this.select_pending();
                        cx.emit(PaneEvent::Changed);
                    });
                    return;
                }
                self.install(entries, cx);
                self.select_pending();
                cx.emit(PaneEvent::Changed);
            }
            LoadEvent::Failed(error) => {
                // Era un archivo: se muestra en su carpeta.
                if error.kind() == std::io::ErrorKind::NotADirectory
                    && let Some(folder) = self.path().parent().map(Path::to_path_buf)
                {
                    let file = self.path().to_path_buf();
                    self.history.replace(folder.clone());
                    return self.show(folder, vec![file], cx);
                }
                if error.kind() != std::io::ErrorKind::Interrupted {
                    self.entries = Arc::default();
                    self.state = LoadState::Failed(describe(&error).into());
                    self.apply_filter(cx);
                    cx.emit(PaneEvent::Changed);
                }
            }
        }
    }

    /// Agrupa rafagas de cambios: una copia de miles de archivos no relee la carpeta miles de veces.
    fn refresh_soon(&mut self, cx: &mut Context<Self>) {
        if self.refresh_pending || matches!(self.state, LoadState::Failed(_)) {
            return;
        }
        self.refresh_pending = true;
        let wait = Duration::from_millis(120).max(self.list_time * 3);
        let path = self.path().to_path_buf();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if this.refresh_pending && this.path() == path {
                    this.load(cx);
                }
            });
        })
        .detach();
    }

    /// Sustituye los elementos y conserva la seleccion por nombre y ubicacion.
    fn install(&mut self, entries: Vec<Entry>, cx: &mut Context<Self>) {
        if self.selection.cursor().is_some() || !self.selection.is_empty() {
            let old = self.entries.clone();
            let wanted: HashMap<(Option<&Path>, &str), u32> = self
                .selection
                .iter()
                .chain(self.selection.cursor())
                .filter_map(|i| Some((identity(old.get(i as usize)?), i)))
                .collect();
            let moved: HashMap<u32, u32> = entries
                .iter()
                .enumerate()
                .filter_map(|(new, e)| Some((*wanted.get(&identity(e))?, new as u32)))
                .collect();
            self.selection.remap(|i| moved.get(&i).copied());
        }
        if let Some(renaming) = &mut self.renaming {
            let old = identity(&self.entries[renaming.index as usize]);
            match entries.iter().position(|e| identity(e) == old) {
                Some(index) => renaming.index = index as u32,
                None => self.renaming = None,
            }
        }
        self.entries = Arc::new(entries);
        self.apply_filter(cx);
    }

    /// Selecciona estos archivos cuando aparezcan en la carpeta.
    /// Con `rename`, ademas ofrece cambiar el nombre.
    pub fn select_when_loaded(
        &mut self,
        paths: Vec<PathBuf>,
        rename: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_searching() {
            self.entries = std::mem::take(&mut self.folder);
            self.selection.clear();
            self.clear_filter(cx);
            self.apply_filter(cx);
        }
        self.select_after_load = paths;
        self.rename_after_load = rename;
        self.load(cx);
    }

    fn select_pending(&mut self) {
        let wanted = std::mem::take(&mut self.select_after_load);
        let names: Vec<_> = wanted.iter().filter_map(|p| p.file_name()).collect();
        if names.is_empty() {
            return;
        }
        let found: Vec<u32> = (0..self.entries.len() as u32)
            .filter(|&i| {
                let entry = &self.entries[i as usize];
                names.iter().any(|n| n.eq_ignore_ascii_case(&*entry.name))
            })
            .collect();
        if !found.is_empty() {
            self.selection.select_many(found);
            self.reveal_cursor();
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let entries = self.entries.clone();
        let show_hidden = self.show_hidden;
        let shown = move |i: &u32| show_hidden || !entries[*i as usize].is_hidden();
        let count = self.entries.len() as u32;
        if self.filter_text.is_empty() || self.is_searching() {
            self._filtering = Task::ready(());
            self.filtered = self.entries.clone();
            self.visible = Arc::new((0..count).filter(shown).collect());
            cx.notify();
            return;
        }
        let query = Query::parse(&self.filter_text, rx_fs::clock());
        let tagged = self
            .tagged(cx)
            .map(|paths| Tags::names_in(&paths, self.path()));
        let entries = self.entries.clone();
        let filter = move || {
            (0..count)
                .filter(shown)
                .filter(|&i| {
                    let entry = &entries[i as usize];
                    query.matches(&entry.key, entry.facts())
                        && tagged
                            .as_ref()
                            .is_none_or(|names| names.contains(&entry.name.to_lowercase()))
                })
                .collect::<Vec<_>>()
        };
        // Las filas son posiciones en `entries`: con otra lista señalarian a otros archivos.
        if !Arc::ptr_eq(&self.filtered, &self.entries) {
            self.filtered = self.entries.clone();
            if count <= FILTER_AT_ONCE {
                self._filtering = Task::ready(());
                self.visible = Arc::new(filter());
                cx.notify();
                return;
            }
            self.visible = Arc::default();
        }
        let search = cx.background_executor().spawn(async move { filter() });
        self._filtering = cx.spawn(async move |this, cx| {
            let visible = search.await;
            let _ = this.update(cx, |this, cx| {
                this.visible = Arc::new(visible);
                cx.notify();
            });
        });
    }

    /// `None`: por parecido con lo buscado.
    fn current_sort(&self) -> Option<(SortBy, Direction)> {
        if self.is_searching() {
            *self.search_sort.lock().unwrap()
        } else {
            Some(self.look.sort)
        }
    }

    pub fn sort_by(&mut self, by: SortBy, cx: &mut Context<Self>) {
        let direction = match self.current_sort() {
            Some((current, Direction::Ascending)) if current == by => Direction::Descending,
            Some((current, Direction::Descending)) if current == by => Direction::Ascending,
            // Lo mas util primero: lo reciente y lo grande.
            _ if matches!(by, SortBy::Modified | SortBy::Size) => Direction::Descending,
            _ => Direction::Ascending,
        };
        if self.is_searching() {
            *self.search_sort.lock().unwrap() = Some((by, direction));
        } else {
            self.look.sort = (by, direction);
            self.remember_look(cx);
        }
        if !matches!(self.state, LoadState::Ready) {
            self.load(cx);
            return;
        }
        self.sort_then(self.entries.to_vec(), cx, |this, entries, cx| {
            this.install(entries, cx);
            this.scroll_to_top();
        });
        cx.notify();
    }

    /// Repite el orden elegido, sin mover la vista.
    fn sort_now(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, LoadState::Ready) && self.current_sort().is_some() {
            self.sort_then(self.entries.to_vec(), cx, Self::install);
        }
    }

    /// Ordena en segundo plano. Por tamaño, pide antes el de las carpetas que falten y las
    /// coloca con lo que se sepa; cuando se sepan todos, se repite.
    fn sort_then(
        &mut self,
        mut entries: Vec<Entry>,
        cx: &mut Context<Self>,
        then: fn(&mut Self, Vec<Entry>, &mut Context<Self>),
    ) {
        let Some((by, direction)) = self.current_sort() else {
            return;
        };
        if by == SortBy::Size && self.measures_folders(cx) {
            let sizes = FolderSizes::global(cx);
            let mut wanted = Vec::new();
            for entry in entries.iter_mut().filter(|e| e.is_dir() && !e.is_link()) {
                let folder = entry.location.as_deref().unwrap_or(self.path());
                let path = folder.join(entry.os_name());
                entry.size = match sizes.read(cx).get(&path) {
                    Some(Shown::Exact(size)) => size.bytes,
                    _ => 0,
                };
                wanted.push((path, entry.modified));
            }
            let id = cx.entity_id();
            self.sort_when_sized = sizes.update(cx, |sizes, cx| {
                sizes.want(id, wanted, cx);
                sizes.is_working_for(id)
            });
        }
        let sorted = cx.background_executor().spawn(async move {
            sort_entries(&mut entries, by, direction);
            entries
        });
        self._sorting = cx.spawn(async move |this, cx| {
            let entries = sorted.await;
            let _ = this.update(cx, |this, cx| then(this, entries, cx));
        });
    }

    fn measures_folders(&self, cx: &App) -> bool {
        Settings::global(cx).read(cx).preferences().folder_sizes
    }

    /// Lo que ocupa una carpeta, si se sabe. Si se ve y no se sabe, se pide.
    fn folder_size(&self, index: u32, cx: &App) -> Option<Shown> {
        let entry = &self.entries[index as usize];
        if !entry.is_dir() || entry.is_link() || !self.measures_folders(cx) {
            return None;
        }
        let path = self.full_path(index);
        let size = FolderSizes::global(cx).read(cx).get(&path);
        self.unsized_folders
            .borrow_mut()
            .push((path, entry.modified));
        size
    }

    fn full_path(&self, index: u32) -> PathBuf {
        let entry = &self.entries[index as usize];
        let folder = entry.location.as_deref().unwrap_or(self.path());
        folder.join(entry.os_name())
    }

    /// Rutas seleccionadas, en orden de pantalla.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection.iter().map(|i| self.full_path(i)).collect()
    }

    fn open_index(&mut self, index: u32, cx: &mut Context<Self>) {
        let path = self.full_path(index);
        if self.entries[index as usize].is_dir() {
            self.navigate(path, cx);
        } else {
            self.launch(path, cx);
        }
    }

    fn launch(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        Shell::global(cx).update(cx, |shell, cx| shell.open(&path, cx));
    }

    pub fn open_selection(&mut self, cx: &mut Context<Self>) {
        let selected: Vec<u32> = self.selection.iter().collect();
        match selected[..] {
            [only] => self.open_index(only, cx),
            _ => {
                for index in selected {
                    let path = self.full_path(index);
                    if self.entries[index as usize].is_dir() {
                        cx.emit(PaneEvent::OpenInNewTab(path));
                    } else {
                        self.launch(path, cx);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub fn visible_names(&self) -> Vec<String> {
        self.visible
            .iter()
            .map(|&i| self.entries[i as usize].name.to_string())
            .collect()
    }

    #[cfg(test)]
    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    #[cfg(test)]
    pub fn row_position_for_test(&self, row: usize) -> Point<Pixels> {
        let bounds = self.scroll.0.borrow().base_handle.bounds();
        bounds.origin + point(px(120.), ROW_HEIGHT * (row as f32 + 0.5))
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<SharedString> {
        match &self.state {
            LoadState::Failed(error) => Some(error.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn sort_by_size_for_test(&mut self, cx: &mut Context<Self>) {
        self.sort_by(SortBy::Size, cx);
    }

    // --- Teclado ---

    fn columns(&self) -> usize {
        match self.look.view {
            ViewMode::Details => 1,
            ViewMode::Icons => {
                let width = self.scroll.0.borrow().base_handle.bounds().size.width;
                (((width - SCROLLBAR_WIDTH) / TILE_WIDTH) as usize).max(1)
            }
        }
    }

    fn line_height(&self) -> Pixels {
        match self.look.view {
            ViewMode::Details => ROW_HEIGHT,
            ViewMode::Icons => TILE_HEIGHT,
        }
    }

    fn lines(&self) -> usize {
        self.visible.len().div_ceil(self.columns())
    }

    fn reveal_cursor(&self) {
        let row = self
            .selection
            .cursor()
            .and_then(|c| self.visible.iter().position(|&i| i == c));
        if let Some(row) = row {
            self.scroll
                .scroll_to_item(row / self.columns(), ScrollStrategy::Nearest);
        }
    }

    fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        if let Some(row) = self.selection.step(delta, &self.visible) {
            self.move_to_row(row, extend, cx);
        }
    }

    fn move_to_row(&mut self, row: usize, extend: bool, cx: &mut Context<Self>) {
        if self.renaming.is_some() || row >= self.visible.len() {
            return;
        }
        let index = self.visible[row];
        if extend {
            self.selection.extend_to(index, false, &self.visible);
        } else {
            self.selection.select_only(index);
        }
        self.reveal_cursor();
        cx.notify();
    }

    fn page(&self) -> isize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((height / self.line_height()) as isize - 1).max(1) * self.columns() as isize
    }

    /// Escribir selecciona el primer elemento que empieza por lo tecleado.
    fn type_ahead(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let Some(text) = event.keystroke.key_char.as_deref() else {
            return;
        };
        if modifiers.control || modifiers.platform || text.chars().any(char::is_control) {
            return;
        }
        let now = Instant::now();
        if self.typed.1.is_none_or(|at| now - at > TYPE_AHEAD) {
            self.typed.0.clear();
        }
        if self.typed.0.is_empty() && text == " " {
            return;
        }
        self.typed.0.push_str(&fold(text));
        self.typed.1 = Some(now);
        let typed = &self.typed.0;
        // Repetir la misma letra pasa al siguiente que empieza por ella.
        let first = typed.chars().next().unwrap_or_default();
        let repeated = typed.chars().count() > 1 && typed.chars().all(|c| c == first);
        let prefix = if repeated {
            first.to_string()
        } else {
            typed.clone()
        };
        let current = self
            .selection
            .cursor()
            .and_then(|c| self.visible.iter().position(|&i| i == c));
        let single = prefix.chars().count() == 1;
        let start = current.map_or(0, |row| row + usize::from(single));
        let count = self.visible.len();
        let found = (0..count)
            .map(|step| self.visible[(start + step) % count])
            .find(|&i| self.entries[i as usize].key.starts_with(&prefix));
        if let Some(index) = found {
            self.selection.select_only(index);
            self.reveal_cursor();
        }
        cx.stop_propagation();
        cx.notify();
    }

    // --- Operaciones ---

    /// Empieza a escribir el nombre del elemento con el cursor, en su propio sitio.
    pub fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = match (self.selection.cursor(), self.selection.len()) {
            (Some(cursor), 1..) if self.selection.contains(cursor) => cursor,
            _ => return,
        };
        let entry = &self.entries[index as usize];
        let name = entry.name.to_string();
        // La extension queda fuera de la seleccion, para no cambiarla sin querer.
        let stem = match entry.extension() {
            "" => name.len(),
            _ if entry.is_dir() => name.len(),
            extension => name.len() - extension.len() - 1,
        };
        self.selection.select_only(index);
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Nombre", cx);
            input.set_text(name, 0..stem, cx);
            input.emit_blur(window, cx);
            input
        });
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Submit => {
                this.finish_rename(true, cx);
                window.focus(&this.focus, cx);
            }
            InputEvent::Cancel => {
                this.finish_rename(false, cx);
                window.focus(&this.focus, cx);
            }
            // Como en Windows, pulsar fuera acepta el nombre.
            InputEvent::Blur => this.finish_rename(true, cx),
        })
        .detach();
        window.focus(&input.focus_handle(cx), cx);
        self.renaming = Some(Renaming { index, input });
        self.reveal_cursor();
        cx.notify();
    }

    fn finish_rename(&mut self, accept: bool, cx: &mut Context<Self>) {
        let Some(Renaming { index, input }) = self.renaming.take() else {
            return;
        };
        cx.notify();
        let name = input.read(cx).text().trim().to_owned();
        let old = self.entries.get(index as usize).map(|e| e.name.clone());
        if accept && old.is_some_and(|old| *old != *name) && !name.is_empty() {
            let path = self.full_path(index);
            cx.emit(PaneEvent::Request(Request::Rename { path, name }));
        }
    }

    pub fn delete_selection(&mut self, forever: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        cx.emit(if forever {
            PaneEvent::DeleteForever(paths)
        } else {
            PaneEvent::Request(Request::Recycle(paths))
        });
    }

    /// Abre las carpetas seleccionadas en pestañas nuevas.
    pub fn open_in_new_tabs(&mut self, cx: &mut Context<Self>) {
        for index in self.selection.iter() {
            if self.entries[index as usize].is_dir() {
                cx.emit(PaneEvent::OpenInNewTab(self.full_path(index)));
            }
        }
    }

    /// Lo seleccionado son solo carpetas.
    pub fn only_folders_selected(&self) -> bool {
        self.has_selection()
            && self
                .selection
                .iter()
                .all(|i| self.entries[i as usize].is_dir())
    }

    fn show_menu_at_cursor(&mut self, cx: &mut Context<Self>) {
        self.reveal_cursor();
        let list = self.scroll.0.borrow().base_handle.clone();
        let mut at = list.bounds().origin + point(px(40.), px(8.));
        let row = self
            .selection
            .cursor()
            .filter(|_| self.has_selection())
            .and_then(|c| self.visible.iter().position(|&i| i == c));
        if let Some(row) = row {
            let (line, column) = (row / self.columns(), row % self.columns());
            let y = self.line_height() * (line as f32 + 0.7) + list.offset().y;
            at.x += TILE_WIDTH * column as f32 * f32::from(u8::from(self.columns() > 1));
            at.y += y.clamp(px(0.), list.bounds().size.height - px(8.));
        }
        cx.emit(PaneEvent::Menu {
            at,
            extended: false,
        });
    }

    pub fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if !paths.is_empty() {
            cx.emit(PaneEvent::Clipboard { paths, cut });
        }
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        cx.emit(PaneEvent::Paste(self.path().to_path_buf()));
    }

    pub fn new_folder(&mut self, cx: &mut Context<Self>) {
        cx.emit(PaneEvent::Request(Request::NewFolder(
            self.path().to_path_buf(),
        )));
    }

    pub fn new_file(&mut self, cx: &mut Context<Self>) {
        cx.emit(PaneEvent::Request(Request::NewFile(
            self.path().to_path_buf(),
        )));
    }

    pub fn show_message(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.message = text.into();
        cx.notify();
    }

    pub fn has_selection(&self) -> bool {
        !self.selection.is_empty()
    }

    fn drop_files(&mut self, paths: &ExternalPaths, folder: PathBuf, cx: &mut Context<Self>) {
        if let Some(request) = drop_request(paths.paths(), folder) {
            cx.emit(PaneEvent::Request(request));
        }
        cx.stop_propagation();
    }

    // --- Raton ---

    fn press_item(&mut self, index: u32, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            self.finish_rename(true, cx);
        }
        let m = event.modifiers;
        if event.click_count == 2 && !m.control && !m.shift {
            self.press = None;
            self.open_index(index, cx);
            return;
        }
        let mut collapse_to = None;
        if m.shift {
            self.selection.extend_to(index, m.control, &self.visible);
        } else if m.control {
            self.selection.toggle(index);
        } else if self.selection.contains(index) {
            collapse_to = Some(index);
        } else {
            self.selection.select_only(index);
        }
        self.press = Some(Press {
            origin: event.position,
            collapse_to,
        });
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = &self.press else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            self.press = None;
            return;
        }
        let delta = event.position - press.origin;
        if delta.x.abs().max(delta.y.abs()) > px(DRAG_THRESHOLD) {
            self.press = None;
            self.start_drag(cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.press.take().and_then(|p| p.collapse_to) {
            self.selection.select_only(index);
            cx.notify();
        }
    }

    fn start_drag(&mut self, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        // En una tarea aparte: OLE procesa mensajes de la ventana mientras dura el arrastre.
        cx.spawn(async move |_, _| {
            drag_files(paths);
        })
        .detach();
    }

    // --- Dibujo ---

    fn scroll_metrics(&self) -> (Bounds<Pixels>, Pixels, Pixels) {
        let bounds = self.scroll.0.borrow().base_handle.bounds();
        let content = self.line_height() * self.lines() as f32;
        let max = (content - bounds.size.height).max(px(0.));
        let thumb = (bounds.size.height * (bounds.size.height / content.max(px(1.)))).max(px(32.));
        (bounds, max, thumb)
    }

    fn scrollbar(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (bounds, max, thumb) = self.scroll_metrics();
        let offset = -self.scroll.0.borrow().base_handle.offset().y;
        let track = bounds.size.height - thumb;
        let top = if max > px(0.) {
            track * (offset / max).clamp(0., 1.)
        } else {
            px(0.)
        };
        let entity = cx.entity();
        div()
            .absolute()
            .top_0()
            .right_0()
            .w(SCROLLBAR_WIDTH)
            .h_full()
            .child({
                // `bounds` es del dibujo anterior: si la lista ya mide otra cosa, se repite.
                let (scroll, entity) = (self.scroll.clone(), entity.clone());
                canvas(
                    move |_, _, cx| {
                        if scroll.0.borrow().base_handle.bounds() != bounds {
                            cx.defer(move |cx| entity.update(cx, |_, cx| cx.notify()));
                        }
                    },
                    |_, _, _, _| (),
                )
            })
            .when(max > px(0.), |bar| {
                bar.child(
                    div()
                        .id("tirador")
                        // Sin esto, la fila de debajo tambien recibe el clic y empieza a arrastrarse.
                        .occlude()
                        .absolute()
                        .top(top)
                        .right(px(2.))
                        .w(px(8.))
                        .h(thumb)
                        .rounded_md()
                        .bg(theme.muted.opacity(0.5))
                        .hover(|s| s.bg(theme.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.thumb_grab = Some(event.position.y - bounds.origin.y - top);
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(
                    canvas(
                        |_, _, _| (),
                        // Eventos de toda la ventana: el raton puede salirse de la barra al arrastrar.
                        move |_, _, window, _| {
                            window.on_mouse_event({
                                let entity = entity.clone();
                                move |event: &MouseMoveEvent, _, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        let Some(grab) = this.thumb_grab else { return };
                                        let y = event.position.y - bounds.origin.y - grab;
                                        let position = (y / track).clamp(0., 1.);
                                        let handle = this.scroll.0.borrow().base_handle.clone();
                                        handle.set_offset(point(px(0.), -max * position));
                                        cx.notify();
                                    })
                                }
                            });
                            window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                                entity.update(cx, |this, _| this.thumb_grab = None)
                            });
                        },
                    )
                    .size_full(),
                )
            })
    }

    /// Lo que lee un lector de pantalla.
    fn spoken(&self, entry: &Entry, tags: &[Tag]) -> String {
        let mut text = if entry.is_dir() {
            format!("{}, carpeta", entry.name)
        } else {
            format!("{}, {}", entry.name, format_size(entry.size))
        };
        for tag in tags {
            text += &format!(", {}", tag.name);
        }
        text
    }

    fn tags_of(&self, index: u32, cx: &App) -> Vec<Tag> {
        let tags = Tags::global(cx).read(cx);
        tags.of(&self.full_path(index))
            .into_iter()
            .cloned()
            .collect()
    }

    #[cfg(test)]
    pub fn forget_folder_for_test(&mut self) {
        self.folder = Arc::default();
    }

    #[cfg(test)]
    pub fn size_text(&self, name: &str, cx: &App) -> Option<String> {
        let index = self.entries.iter().position(|e| *e.name == *name)?;
        let size = self.folder_size(index as u32, cx);
        self.unsized_folders.take();
        size.map(Shown::text)
    }

    fn item_background(
        &self,
        index: u32,
        item: gpui::Stateful<gpui::Div>,
        theme: Theme,
    ) -> gpui::Stateful<gpui::Div> {
        if self.selection.contains(index) {
            item.bg(theme.selected)
        } else {
            item.hover(|s| s.bg(theme.hover))
        }
    }

    fn item(
        &self,
        index: u32,
        tags: &[Tag],
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let entry = &self.entries[index as usize];
        let selected = self.selection.contains(index);
        let item = div()
            .id(index as usize)
            .role(Role::ListBoxOption)
            .aria_label(self.spoken(entry, tags))
            .aria_selected(selected)
            .when(self.selection.cursor() == Some(index), |i| {
                i.aria_active_descendant()
            });
        self.item_background(index, item, theme)
            .when(entry.is_dir() && !entry.is_link(), |item| {
                item.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.selected))
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                        this.drop_files(paths, this.full_path(index), cx)
                    }))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.press_item(index, event, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.finish_rename(true, cx);
                    if !this.selection.contains(index) {
                        this.selection.select_only(index);
                        cx.notify();
                    }
                    cx.emit(PaneEvent::Menu {
                        at: event.position,
                        extended: event.modifiers.shift,
                    });
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, _, cx| {
                    if this.entries[index as usize].is_dir() {
                        cx.emit(PaneEvent::OpenInNewTab(this.full_path(index)));
                    }
                }),
            )
    }

    fn lines_content(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(window);
        let scale = window.scale_factor();
        let lines = match self.look.view {
            ViewMode::Details => range
                .filter_map(|row| self.visible.get(row).copied())
                .map(|index| self.detail_row(index, theme, scale, cx).into_any_element())
                .collect(),
            ViewMode::Icons => {
                let columns = self.columns();
                range
                    .map(|line| {
                        let cells = line * columns..((line + 1) * columns).min(self.visible.len());
                        let indices: Vec<u32> = self.visible[cells].to_vec();
                        div()
                            .flex()
                            .h(TILE_HEIGHT)
                            .children(indices.into_iter().map(|i| self.tile(i, theme, scale, cx)))
                            .into_any_element()
                    })
                    .collect()
            }
        };
        // Los iconos cuestan poco y llenan la pantalla antes: van delante de las miniaturas.
        let mut missing = self.missing.take();
        missing.sort_by_key(|key| matches!(key, ImageKey::Thumbnail { .. }));
        Shell::global(cx).update(cx, |shell, cx| shell.want(missing, cx));
        let folders = self.unsized_folders.take();
        if !folders.is_empty() {
            let id = cx.entity_id();
            let working = FolderSizes::global(cx).update(cx, |sizes, cx| {
                sizes.want(id, folders, cx);
                sizes.is_working_for(id)
            });
            let by_size = self
                .current_sort()
                .is_some_and(|(by, _)| by == SortBy::Size);
            self.sort_when_sized |= working && by_size;
        }
        lines
    }

    fn detail_row(
        &self,
        index: u32,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let entry = &self.entries[index as usize];
        let dir = entry.is_dir();
        let tags = self.tags_of(index, cx);
        let columns: f32 = self.shown_columns().map(|(_, width)| width).sum();
        let list = self.scroll.0.borrow().base_handle.bounds().size.width;
        let labels = f32::from(list) - columns > ROOM_FOR_CHIPS;
        let row = self
            .item(index, &tags, theme, cx)
            .flex()
            .items_center()
            .size_full()
            .px_2()
            .rounded_md()
            .child(
                self.entry_icon(index, px(16.), scale, theme, cx)
                    .w(px(24.))
                    .when(self.is_faded(index, cx), |i| i.opacity(0.5)),
            )
            .child(self.name_or_input(index, theme, cx).unwrap_or_else(|| {
                let name = div()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(entry.name.clone()));
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(name)
                    .child(tag_marks(&tags, labels, theme))
            }))
            .children(self.shown_columns().map(|(column, width)| {
                let cell = cell(Some(width)).text_color(theme.muted);
                match column {
                    Column::Location => cell.children(
                        entry
                            .location
                            .as_ref()
                            .map(|l| SharedString::from(l.display().to_string())),
                    ),
                    Column::Modified => cell.child(format_date(rx_fs::to_local(entry.modified))),
                    Column::Kind => cell.child(kind_of(entry)),
                    Column::Size => cell
                        .text_right()
                        .when(!dir, |c| c.child(format_size(entry.size)))
                        .children(self.folder_size(index, cx).map(Shown::text)),
                }
            }));
        div().w_full().h(ROW_HEIGHT).px(INSET).py(px(1.)).child(row)
    }

    fn shown_columns(&self) -> impl Iterator<Item = (Column, f32)> {
        let shown = Column::ALL.into_iter();
        shown
            .filter(|&c| self.is_column_visible(c))
            .map(|c| (c, self.look.columns[c as usize].width))
    }

    fn tile(
        &self,
        index: u32,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let entry = &self.entries[index as usize];
        let tags = self.tags_of(index, cx);
        self.item(index, &tags, theme, cx)
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .w(TILE_WIDTH - px(8.))
            .h(TILE_HEIGHT - px(8.))
            .m(px(4.))
            .p_1()
            .rounded_md()
            .child(
                self.thumbnail_or_icon(index, 64., 48., scale, theme, cx)
                    .h(px(64.))
                    .when(self.is_faded(index, cx), |i| i.opacity(0.5)),
            )
            .child(self.name_or_input(index, theme, cx).unwrap_or_else(|| {
                div()
                    .w_full()
                    .text_center()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .line_clamp(2)
                    .child(SharedString::from(entry.name.clone()))
            }))
            .child(
                div()
                    .absolute()
                    .top_1()
                    .right_1()
                    .child(tag_marks(&tags, false, theme)),
            )
    }

    /// El campo de texto que sustituye al nombre mientras se cambia.
    fn name_or_input(&self, index: u32, theme: Theme, cx: &App) -> Option<gpui::Div> {
        let renaming = self.renaming.as_ref().filter(|r| r.index == index)?;
        let tile = self.look.view == ViewMode::Icons;
        Some(
            div()
                .when(tile, |d| d.w_full())
                .when(!tile, |d| d.flex_1().min_w_0())
                .h(px(26.))
                .overflow_hidden()
                .rounded_md()
                .border_1()
                .border_color(theme.accent)
                .bg(theme.background)
                .cursor(gpui::CursorStyle::IBeam)
                // Los clics son para el campo, no para la fila.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .key_context("Renaming")
                .track_focus(&renaming.input.focus_handle(cx))
                .child(renaming.input.clone()),
        )
    }

    /// Oculto o cortado: se ve atenuado.
    fn is_faded(&self, index: u32, cx: &App) -> bool {
        if self.entries[index as usize].is_hidden() {
            return true;
        }
        cx.try_global::<CutFiles>()
            .is_some_and(|cut| cut.is_current() && cut.paths.contains(&self.full_path(index)))
    }

    /// La imagen, si ya ha llegado. Si falta, se apunta para pedirla.
    fn image(&self, key: ImageKey, cx: &App) -> Option<Arc<RenderImage>> {
        match Shell::global(cx).read(cx).image(&key) {
            Some(image) => image,
            None => {
                self.missing.borrow_mut().push(key);
                None
            }
        }
    }

    fn thumbnail_or_icon(
        &self,
        index: u32,
        side: f32,
        icon: f32,
        scale: f32,
        theme: Theme,
        cx: &App,
    ) -> gpui::Div {
        let entry = &self.entries[index as usize];
        let key = ImageKey::thumbnail(entry, || self.full_path(index), (side * scale) as u32);
        match key.and_then(|key| self.image(key, cx)) {
            Some(image) => picture(image, px(side)),
            None => self.entry_icon(index, px(icon), scale, theme, cx),
        }
    }

    fn entry_icon(
        &self,
        index: u32,
        size: Pixels,
        scale: f32,
        theme: Theme,
        cx: &App,
    ) -> gpui::Div {
        let entry = &self.entries[index as usize];
        let pixels = (f32::from(size) * scale).round() as u32;
        let own = ImageKey::icon(entry, || self.full_path(index), pixels);
        let generic = ImageKey::generic_icon(entry, pixels);
        let is_generic = own == generic;
        let image = self
            .image(own, cx)
            .or_else(|| (!is_generic).then(|| self.image(generic, cx)).flatten());
        match image {
            Some(image) => picture(image, size),
            None => symbol(entry, size, theme),
        }
    }
}

/// Lo que se escribe para buscar una etiqueta.
fn tag_query(name: &str) -> String {
    if name.contains(' ') {
        format!("etiqueta:\"{name}\"")
    } else {
        format!("etiqueta:{name}")
    }
}

fn kind_of(entry: &Entry) -> SharedString {
    match (entry.is_dir(), entry.extension()) {
        _ if entry.is_link() => "Enlace".into(),
        (true, _) => "Carpeta".into(),
        (_, "") => "Archivo".into(),
        (_, extension) => format!("Archivo {}", extension.to_uppercase()).into(),
    }
}

/// Las etiquetas de un elemento, con su nombre si caben. Siempre se pueden leer al señalarlas.
fn tag_marks(tags: &[Tag], labels: bool, theme: Theme) -> AnyElement {
    const MAX: usize = 2;
    if tags.is_empty() {
        return div().into_any_element();
    }
    let names: Vec<&str> = tags.iter().map(|t| &*t.name).collect();
    let all = SharedString::from(names.join(", "));
    let marks = div()
        .id("etiquetas")
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .tooltip(move |_, cx| cx.new(|_| Tooltip(all.clone())).into());
    if labels {
        let more = tags.len().saturating_sub(MAX);
        marks
            .children(tags.iter().take(MAX).map(|t| chip(t, theme)))
            .when(more > 0, |m| {
                let more = format!("+{more}");
                m.child(div().text_size(px(12.)).text_color(theme.muted).child(more))
            })
    } else {
        marks.children(tags.iter().map(|t| dot(theme.tag(t.color))))
    }
    .into_any_element()
}

/// Lo que distingue a un elemento: en una busqueda puede haber nombres repetidos.
fn identity(entry: &Entry) -> (Option<&Path>, &str) {
    (entry.location.as_deref(), &entry.name)
}

fn picture(image: Arc<RenderImage>, size: Pixels) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .child(img(image).size(size).object_fit(ObjectFit::Contain))
}

/// Mientras no hay icono, o si no se consigue.
fn symbol(entry: &Entry, size: Pixels, theme: Theme) -> gpui::Div {
    if entry.is_dir() {
        return icon(glyph::FOLDER, size).text_color(theme.folder);
    }
    let symbol = match entry.extension().to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "heic" | "svg" => glyph::IMAGE,
        "mp4" | "mkv" | "mov" | "avi" | "webm" => glyph::VIDEO,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => glyph::AUDIO,
        "zip" | "rar" | "7z" | "gz" | "tar" => glyph::ARCHIVE,
        "exe" | "msi" | "bat" | "cmd" | "ps1" => glyph::APP,
        _ => glyph::FILE,
    };
    icon(symbol, size).text_color(theme.muted)
}

impl Pane {
    fn header(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let sort = self.current_sort();
        let label = |by: SortBy, text: &'static str| {
            let arrow = sort
                .filter(|(current, _)| *current == by)
                .map(|s| match s.1 {
                    Direction::Ascending => glyph::SORT_UP,
                    Direction::Descending => glyph::SORT_DOWN,
                });
            cell(None)
                .id(text)
                .h_full()
                .flex()
                .items_center()
                .gap_1()
                .when(by == SortBy::Size, |c| c.justify_end())
                .rounded_sm()
                .hover(|s| s.bg(theme.hover))
                .when(arrow.is_some(), |c| c.text_color(theme.text))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(by, cx)))
                .child(text)
                .children(arrow.map(|a| icon(a, px(9.))))
        };
        let columns = self.shown_columns().map(|(column, width)| {
            let by = match column {
                Column::Location => None,
                Column::Modified => Some(SortBy::Modified),
                Column::Kind => Some(SortBy::Kind),
                Column::Size => Some(SortBy::Size),
            };
            let title = match by {
                Some(by) => label(by, column.label()).into_any_element(),
                None => cell(None).child(column.label()).into_any_element(),
            };
            let grip = div()
                .id(("tirador-columna", column as usize))
                .flex_none()
                .w(GRIP)
                .h_full()
                .cursor(gpui::CursorStyle::ResizeLeftRight)
                .child(div().w(px(1.)).h_full().bg(theme.border))
                .hover(|s| s.bg(theme.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if event.click_count == 2 {
                            let usual = FolderView::default().columns[column as usize].width;
                            this.look.columns[column as usize].width = usual;
                            this.remember_look(cx);
                            cx.notify();
                            return;
                        }
                        this.resizing = Some((column, event.position.x, width));
                    }),
                );
            div()
                .flex()
                .flex_none()
                .h_full()
                .items_center()
                .w(px(width))
                .child(grip)
                .child(title)
        });
        let columns: Vec<_> = columns.collect();
        let entity = cx.entity();
        div()
            .id("cabecera")
            .relative()
            .flex()
            .flex_none()
            .h(ROW_HEIGHT)
            .items_center()
            .px(INSET + px(8.))
            .text_size(px(12.))
            .text_color(theme.muted)
            .border_b_1()
            .border_color(theme.border)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(PaneEvent::ColumnMenu(event.position));
                }),
            )
            .child(div().w(px(24.)).flex_none())
            .child(label(SortBy::Name, "Nombre"))
            .children(columns)
            .child(
                canvas(
                    |_, _, _| (),
                    // De toda la ventana: el raton se sale de la cabecera al arrastrar.
                    move |_, _, window, _| {
                        window.on_mouse_event({
                            let entity = entity.clone();
                            move |event: &MouseMoveEvent, _, _, cx| {
                                entity.update(cx, |this, cx| this.resize_column(event, cx))
                            }
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                            entity.update(cx, |this, cx| {
                                if this.resizing.take().is_some() {
                                    this.remember_look(cx);
                                }
                            })
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
    }

    fn resize_column(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        const LIMITS: (f32, f32) = (50., 700.);
        if let Some((column, from, width)) = self.resizing {
            // Las columnas estan pegadas a la derecha: tirar a la izquierda ensancha.
            let width = width + f32::from(from - event.position.x);
            self.look.columns[column as usize].width = width.clamp(LIMITS.0, LIMITS.1);
            cx.notify();
        }
    }

    /// Donde se busca, y como. Aparece al escribir.
    fn scope_bar(&self, theme: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.filter_text.is_empty() && self.scope == Scope::Here {
            return None;
        }
        let scopes = [
            (Scope::Here, "En esta carpeta"),
            (Scope::Subfolders, "Con subcarpetas"),
            (Scope::Everywhere, "Todo el equipo"),
        ];
        let note = self.search.as_ref().map(|search| {
            let source = match search.source {
                None => return "Buscando…".to_owned(),
                Some(Source::Index) => "Índice",
                Some(Source::Walk) => "Recorrido normal, sin índice",
                Some(Source::Both) => "Índice y recorrido normal",
                Some(Source::Tags) => "Por etiqueta",
            };
            let running = if search.done { "" } else { " · buscando…" };
            format!("{source}{running}")
        });
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(theme.border)
                .text_size(px(12.))
                .children(scopes.map(|(scope, label)| {
                    let chosen = scope == self.scope;
                    accessible(div().id(label), label, theme)
                        .role(Role::RadioButton)
                        .aria_toggled(chosen.into())
                        .px_2()
                        .py(px(3.))
                        .rounded_md()
                        .when(chosen, |b| b.bg(theme.selected))
                        .when(!chosen, |b| b.hover(|s| s.bg(theme.hover)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_scope(scope, cx)))
                        // Intro es de la lista, salvo aqui.
                        .on_action(
                            cx.listener(move |this, _: &Open, _, cx| this.set_scope(scope, cx)),
                        )
                }))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_right()
                        .text_color(theme.muted)
                        .children(note),
                ),
        )
    }

    /// Texto que ocupa el lugar de la lista cuando no hay nada que mostrar.
    fn placeholder(
        &self,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.visible.is_empty() {
            return None;
        }
        type Action = fn(&mut Pane, &mut Context<Pane>);
        let clear: Action = |this, cx| {
            this.filter
                .update(cx, |input, cx| input.set_text("", 0..0, cx));
            this.set_scope(Scope::Here, cx);
        };
        let everything: Action = |_, cx| {
            Settings::global(cx).update(cx, |settings, cx| {
                settings.change(|p| p.show_hidden = true, cx)
            });
        };
        let searching = self.search.as_ref();
        let (symbol, title, hint, actions): (_, SharedString, &str, Vec<(&'static str, Action)>) =
            match &self.state {
                LoadState::Failed(error) => (
                    glyph::WARNING,
                    error.clone(),
                    "",
                    vec![("Reintentar", Self::refresh), ("Subir", Self::go_up)],
                ),
                LoadState::Loading { slow: true } => (
                    glyph::DRIVE,
                    format!("Esperando al disco {}", volume_key(self.path())).into(),
                    "Puede estar arrancando. Mientras, puedes seguir en otra pestaña.",
                    vec![("Cancelar", Self::give_up)],
                ),
                LoadState::Loading { slow: false } => return None,
                LoadState::Ready if searching.is_some_and(|s| !s.done) => {
                    (glyph::SEARCH, "Buscando…".into(), "", Vec::new())
                }
                LoadState::Ready if searching.is_some_and(|s| s.source == Some(Source::Tags)) => (
                    glyph::TAG,
                    "Nada con esta etiqueta todavía".into(),
                    "Clic derecho en un archivo y elige Etiquetas, o arrástralo sobre ella.",
                    vec![("Volver a la carpeta", clear)],
                ),
                LoadState::Ready if !self.filter_text.is_empty() => {
                    let mut actions = vec![("Borrar la búsqueda", clear)];
                    if self.scope == Scope::Here {
                        let wider: Action = |this, cx| this.set_scope(Scope::Subfolders, cx);
                        actions.insert(0, ("Buscar en subcarpetas", wider));
                    }
                    (
                        glyph::SEARCH,
                        "Ningún elemento coincide".into(),
                        "Prueba con menos palabras, o con filtros como ext:pdf o fecha:hoy.",
                        actions,
                    )
                }
                LoadState::Ready if !self.entries.is_empty() => (
                    glyph::HIDDEN,
                    "Aquí solo hay elementos ocultos".into(),
                    "",
                    vec![("Mostrar ocultos", everything)],
                ),
                LoadState::Ready => (
                    glyph::FOLDER_OPEN,
                    "Esta carpeta está vacía".into(),
                    "Arrastra archivos aquí o pega lo que hayas copiado.",
                    vec![("Nueva carpeta", Self::new_folder), ("Pegar", Self::paste)],
                ),
            };
        let actions = actions.into_iter().map(|(label, action)| {
            text_button(label, label, theme)
                .text_color(theme.text)
                // Intro es de la lista, salvo aqui.
                .on_action(cx.listener(move |this, _: &Open, _, cx| action(this, cx)))
                .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        });
        let actions: Vec<_> = actions.collect();
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(72.))
                .px_4()
                .gap_2()
                .text_color(theme.muted)
                .child(icon(symbol, px(40.)).pb_2())
                .child(div().text_size(px(16.)).text_color(theme.text).child(title))
                .when(!hint.is_empty(), |d| d.child(hint))
                .child(div().flex().gap_2().pt_2().children(actions)),
        )
    }

    /// Deja de esperar a un disco que no responde. Su hilo queda bloqueado, pero solo el suyo.
    fn give_up(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self._load = Task::ready(());
        self.state = LoadState::Failed("Carga cancelada (F5 para reintentar)".into());
        cx.notify();
    }

    /// Suma de lo seleccionado. `None` si no se sabe de nada.
    fn selected_size(&self, cx: &App) -> Option<String> {
        let (mut bytes, mut known, mut unknown) = (0, false, false);
        let sizes = FolderSizes::global(cx).read(cx);
        for index in self.selection.iter() {
            let entry = &self.entries[index as usize];
            let size = if entry.is_dir() {
                match sizes.get(&self.full_path(index)) {
                    Some(Shown::Exact(size)) if !size.partial => Some(size.bytes),
                    _ => None,
                }
            } else {
                Some(entry.size)
            };
            bytes += size.unwrap_or(0);
            known |= size.is_some();
            unknown |= size.is_none();
        }
        let more = if unknown { "al menos " } else { "" };
        known.then(|| format!("{more}{}", format_size(bytes)))
    }

    /// Lo que se sabe de lo seleccionado, y sus etiquetas a un clic.
    fn details(
        &self,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected: Vec<u32> = self.selection.iter().collect();
        let line = |name: &'static str, value: SharedString| {
            div()
                .flex()
                .flex_col()
                .child(div().text_size(px(12.)).text_color(theme.muted).child(name))
                .child(value)
        };
        let mut lines = Vec::new();
        let (picture, title) = match selected[..] {
            [] => (
                icon(glyph::FOLDER_OPEN, px(56.)).text_color(theme.folder),
                self.title(),
            ),
            [index] => {
                let entry = &self.entries[index as usize];
                lines.push(line("Tipo", kind_of(entry)));
                if !entry.is_dir() {
                    lines.push(line("Tamaño", format_size(entry.size).into()));
                } else if let Some(size) = self.folder_size(index, cx) {
                    lines.push(line("Tamaño", size.text().into()));
                    if let Shown::Exact(size) = size {
                        let files = plural(size.files as usize, "archivo", "archivos");
                        let folders = plural(size.folders as usize, "carpeta", "carpetas");
                        lines.push(line("Contiene", format!("{files}, {folders}").into()));
                    }
                }
                let modified = format_date(rx_fs::to_local(entry.modified));
                lines.push(line("Modificado", modified.into()));
                if let Some(folder) = &entry.location {
                    lines.push(line("Ubicación", folder.display().to_string().into()));
                }
                (
                    self.thumbnail_or_icon(index, 160., 64., scale, theme, cx),
                    entry.name.clone().into(),
                )
            }
            _ => {
                if let Some(size) = self.selected_size(cx) {
                    lines.push(line("Tamaño", size.into()));
                }
                (
                    icon(glyph::COPY, px(48.)).text_color(theme.muted),
                    plural(selected.len(), "elemento", "elementos"),
                )
            }
        };
        let tags = Tags::global(cx).read(cx);
        let paths = self.selected_paths();
        let toggles: Vec<(Tag, bool)> = tags
            .list()
            .iter()
            .map(|t| (t.clone(), tags.all_have(&paths, t.id)))
            .collect();
        let toggles = toggles.into_iter().map(|(tag, on)| {
            let id = tag.id;
            accessible(div().id(("poner", id as usize)), tag.name.clone(), theme)
                .role(Role::CheckBox)
                .aria_toggled(on.into())
                .rounded_full()
                .border_1()
                .border_color(if on {
                    theme.tag(tag.color)
                } else {
                    theme.border
                })
                .hover(|s| s.border_color(theme.tag(tag.color)))
                .child(
                    chip(&tag, theme)
                        .when(!on, |c| c.bg(theme.panel))
                        .when(on, |c| c.child(icon(glyph::CHECK, px(10.)))),
                )
                .on_action(cx.listener(move |this, _: &Open, _, cx| this.set_tag(id, !on, cx)))
                .on_click(cx.listener(move |this, _, _, cx| this.set_tag(id, !on, cx)))
        });
        let toggles: Vec<_> = toggles.collect();
        div()
            .id("detalles")
            .role(Role::Complementary)
            .aria_label("Detalles")
            .w(DETAILS_WIDTH)
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(theme.panel)
            .border_l_1()
            .border_color(theme.border)
            // Pulsar aqui no quita la seleccion.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(168.))
                    .items_center()
                    .justify_center()
                    .child(picture),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(15.))
                    .line_clamp(3)
                    .child(title),
            )
            .children(lines)
            .map(|d| {
                if paths.is_empty() {
                    let hint = "Selecciona algo para ver sus detalles y ponerle etiquetas.";
                    return d.child(div().text_color(theme.muted).child(hint));
                }
                let heading = div().text_size(px(12.)).text_color(theme.muted);
                d.child(heading.child("Etiquetas"))
                    .child(div().flex().flex_wrap().gap_1().children(toggles))
            })
    }

    fn set_tag(&mut self, id: u32, on: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        Tags::global(cx).update(cx, |tags, cx| tags.set(&paths, id, on, cx));
    }

    fn status_bar(&self, theme: Theme, cx: &App) -> impl IntoElement + use<> {
        let mut parts = vec![plural(self.visible.len(), "elemento", "elementos").to_string()];
        if self.visible.len() != self.entries.len() && !self.filter_text.is_empty() {
            parts[0] = format!("{} de {}", parts[0], thousands(self.entries.len()));
        }
        if let Some(search) = &self.search {
            parts[0] = plural(self.visible.len(), "resultado", "resultados").to_string();
            if search.limited {
                let more = if search.total > self.visible.len() as u64 {
                    format!(
                        "los primeros {} de {}",
                        thousands(self.visible.len()),
                        thousands(search.total as usize)
                    )
                } else {
                    format!("los primeros {}", thousands(self.visible.len()))
                };
                parts[0] = format!("{more}: escribe algo más para afinar");
            }
        }
        if !self.selection.is_empty() {
            let mut text =
                plural(self.selection.len(), "seleccionado", "seleccionados").to_string();
            if let Some(size) = self.selected_size(cx) {
                text += &format!(", {size}");
            }
            parts.push(text);
        }
        let right = match &self.state {
            LoadState::Loading { slow: true } if !self.entries.is_empty() => {
                format!("Esperando al disco {}…", volume_key(self.path())).into()
            }
            _ => self.message.clone(),
        };
        div()
            .flex()
            .flex_none()
            .justify_between()
            .gap_4()
            .px_3()
            .py_1()
            .bg(theme.panel)
            .border_t_1()
            .border_color(theme.border)
            .text_color(theme.muted)
            .text_size(px(12.))
            .child(div().flex_none().child(parts.join("   ·   ")))
            .child(div().truncate().child(right))
    }
}

fn describe(error: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match error.kind() {
        NotFound => "Esta carpeta ya no existe o el disco no está conectado".into(),
        PermissionDenied => "No tienes permiso para ver esta carpeta".into(),
        NotADirectory => "Esta ruta no es una carpeta".into(),
        _ => format!("No se pudo abrir la carpeta: {error}"),
    }
}

/// Que hacer al soltar `paths` en `folder`: lo propio se mueve dentro de un disco y se copia
/// entre discos; lo de otras apps se copia. Ctrl fuerza copiar y Mayus, mover.
pub fn drop_request(paths: &[PathBuf], folder: PathBuf) -> Option<Request> {
    // Soltar una carpeta sobre si misma es un clic tembloroso, no una orden.
    if paths.is_empty() || paths.contains(&folder) {
        return None;
    }
    // gpui no indica las teclas pulsadas al soltar.
    let pressed = |key: VIRTUAL_KEY| {
        // SAFETY: solo consulta el teclado. En las pruebas no debe influir quien usa el equipo.
        !cfg!(test) && unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
    };
    let same_volume = paths.iter().all(|p| volume_key(p) == volume_key(&folder));
    let kind = if pressed(VK_CONTROL) {
        Kind::Copy
    } else if pressed(VK_SHIFT) || (is_ours() && same_volume) {
        Kind::Move
    } else {
        Kind::Copy
    };
    Some(Request::Transfer {
        kind,
        sources: paths.to_vec(),
        folder,
    })
}

/// Rodea un fallo de gpui 0.3: arrastrar archivos desde fuera no cuenta como usar el raton, y si
/// lo ultimo fue una tecla ningun elemento se considera bajo el cursor y lo soltado se pierde.
/// Reenviar el movimiento como evento de raton normal lo saca de ese estado.
pub fn wake_mouse_on_file_drag() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && window.last_input_was_keyboard()
                    && cx.has_active_drag()
                {
                    let event = PlatformInput::MouseMove(event.clone());
                    window.defer(cx, move |window, cx| {
                        window.dispatch_event(event, cx);
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(mut bench) = self.bench.take() {
            let (_, max, _) = self.scroll_metrics();
            let ready = matches!(self.state, LoadState::Ready) && max > px(0.);
            let handle = self.scroll.0.borrow().base_handle.clone();
            let loaded = (self.first_rows.unwrap_or_default(), self.list_time);
            if !ready || bench.step(&handle, ROW_HEIGHT, max, loaded, window, cx) {
                self.bench = Some(bench);
            }
        }
        // Cambiar el nombre necesita la ventana, que no esta disponible al terminar la carga.
        if self.rename_after_load && self.select_after_load.is_empty() {
            self.rename_after_load = false;
            cx.defer_in(window, |this, window, cx| this.begin_rename(window, cx));
        }
        let theme = Theme::of(window);
        let title = self.title();
        self.filter.update(cx, |input, _| {
            input.set_placeholder(format!("Buscar en {title}"))
        });
        let details = Settings::global(cx).read(cx).preferences().details
            && window.viewport_size().width >= ROOM_FOR_DETAILS;
        let details = details.then(|| self.details(theme, window.scale_factor(), cx));
        div()
            .id("panel")
            .role(Role::ListBox)
            .aria_label(format!(
                "{}, {}",
                self.title(),
                plural(self.visible.len(), "elemento", "elementos")
            ))
            .tab_index(0)
            .key_context("Pane")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .on_action(cx.listener(|this, _: &Up, _, cx| {
                this.move_cursor(-(this.columns() as isize), false, cx)
            }))
            .on_action(cx.listener(|this, _: &Down, _, cx| {
                this.move_cursor(this.columns() as isize, false, cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendUp, _, cx| {
                this.move_cursor(-(this.columns() as isize), true, cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendDown, _, cx| {
                this.move_cursor(this.columns() as isize, true, cx)
            }))
            .when(self.look.view == ViewMode::Icons, |d| {
                d.on_action(cx.listener(|this, _: &Left, _, cx| this.move_cursor(-1, false, cx)))
                    .on_action(cx.listener(|this, _: &Right, _, cx| this.move_cursor(1, false, cx)))
                    .on_action(
                        cx.listener(|this, _: &ExtendLeft, _, cx| this.move_cursor(-1, true, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &ExtendRight, _, cx| this.move_cursor(1, true, cx)),
                    )
            })
            .on_action(
                cx.listener(|this, _: &PageUp, _, cx| this.move_cursor(-this.page(), false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PageDown, _, cx| this.move_cursor(this.page(), false, cx)),
            )
            .on_action(cx.listener(|this, _: &First, _, cx| this.move_to_row(0, false, cx)))
            .on_action(cx.listener(|this, _: &Last, _, cx| {
                this.move_to_row(this.visible.len().saturating_sub(1), false, cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendFirst, _, cx| this.move_to_row(0, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendLast, _, cx| {
                this.move_to_row(this.visible.len().saturating_sub(1), true, cx)
            }))
            .on_action(cx.listener(|this, _: &Open, _, cx| this.open_selection(cx)))
            .on_action(cx.listener(|this, _: &GoUp, _, cx| this.go_up(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selection.select_all(&this.visible);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, _, cx| {
                this.selection.clear();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rename, window, cx| this.begin_rename(window, cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.delete_selection(false, cx)))
            .on_action(
                cx.listener(|this, _: &DeleteForever, _, cx| this.delete_selection(true, cx)),
            )
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy_selection(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.copy_selection(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &ShowMenu, _, cx| this.show_menu_at_cursor(cx)))
            .on_action(cx.listener(|_, _: &Undo, _, cx| cx.emit(PaneEvent::Request(Request::Undo))))
            .on_key_down(cx.listener(|this, event, _, cx| this.type_ahead(event, cx)))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_action(cx.listener(|this, _: &SortName, _, cx| this.sort_by(SortBy::Name, cx)))
            .on_action(
                cx.listener(|this, _: &SortModified, _, cx| this.sort_by(SortBy::Modified, cx)),
            )
            .on_action(cx.listener(|this, _: &SortKind, _, cx| this.sort_by(SortBy::Kind, cx)))
            .on_action(cx.listener(|this, _: &SortSize, _, cx| this.sort_by(SortBy::Size, cx)))
            .on_action(cx.listener(|this, _: &OpenLocation, _, cx| this.open_location(cx)))
            .children(self.scope_bar(theme, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .when(self.look.view == ViewMode::Details, |d| {
                                d.child(self.header(theme, cx))
                            })
                            .child(
                                div()
                                    .id("lista")
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                                        style.bg(theme.hover)
                                    })
                                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                                        this.drop_files(paths, this.path().to_path_buf(), cx)
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                            // Llega aqui solo si no se pulso ningun elemento.
                                            if !event.modifiers.control && !event.modifiers.shift {
                                                this.selection.clear();
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                            this.finish_rename(true, cx);
                                            this.selection.clear();
                                            cx.notify();
                                            cx.emit(PaneEvent::Menu {
                                                at: event.position,
                                                extended: event.modifiers.shift,
                                            });
                                        }),
                                    )
                                    .child(
                                        uniform_list(
                                            "filas",
                                            self.lines(),
                                            cx.processor(Self::lines_content),
                                        )
                                        .size_full()
                                        .track_scroll(&self.scroll),
                                    )
                                    .children(self.placeholder(theme, cx))
                                    .child(self.scrollbar(theme, cx)),
                            ),
                    )
                    .children(details),
            )
            .child(self.status_bar(theme, cx))
    }
}
