//! La ventana: pestañas, barra de herramientas, ruta y barra lateral.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gpui::{
    App, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable, Image, ImageFormat,
    KeyBinding, MouseButton, NavigationDirection, Pixels, Point, Render, Role, SharedString,
    Subscription, Window, WindowBounds, WindowControlArea, actions, div, img, prelude::*, px,
    relative,
};
use rx_core::format_size;
use rx_fs::{Drive, DriveDetails, DriveKind, Place, PlaceKind};
use rx_ops::{Kind, OnConflict};

use crate::clipboard::{self, CutFiles};
use crate::context_menu::{self, Choice, ContextMenu, MenuEvent, Own};
use crate::folder_sizes::FolderSizes;
use crate::operations::{Operations, OperationsEvent, Question, Request, summarize, text_button};
use crate::pane::{
    self, FocusFilter, GoBack, GoForward, GoUp, NewFolder, Pane, PaneEvent, ROOM_FOR_DETAILS,
    Refresh, ViewDetails, ViewIcons, ViewMode, drop_request, wake_mouse_on_file_drag,
};
use crate::search::Scope;
use crate::settings::{Column, Settings, WindowPlace};
use crate::settings_view::{self, SettingsEvent, SettingsView};
use crate::shell::{Shell, ShellEvent};
use crate::tags::{Tag, Tags};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, Theme, Tooltip, accessible, dot, glyph, icon, icon_button, plural};
use crate::windows_list::{self, Opening, home};

const TITLE_HEIGHT: f32 = 40.;
const SIDEBAR_WIDTH: Pixels = px(232.);
/// Con la ventana mas estrecha, las ordenes se quedan solo con el simbolo.
const ROOM_FOR_LABELS: Pixels = px(1080.);

/// Lo que ocupan los botones y la busqueda junto a la ruta, y una letra de ella.
const BESIDE_PATH: f32 = 590.;
const CRUMB_LETTER: f32 = 7.5;

static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    let bytes = include_bytes!("../assets/icono.png").to_vec();
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes))
});
const DRIVES_EVERY: Duration = Duration::from_secs(3);

actions!(
    workspace,
    [
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        EditPath,
        ToggleHidden,
        SearchSubfolders,
        SearchEverywhere,
        FocusNext,
        FocusPrevious,
        CloseDialog,
        ReopenTab,
        NewWindow,
        SwitchRegion,
        CopyPath,
        ShowSettings,
        ToggleDetails
    ]
);

pub fn bind_keys(cx: &mut App) {
    pane::bind_keys(cx);
    context_menu::bind_keys(cx);
    settings_view::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-l", EditPath, None),
        KeyBinding::new("alt-d", EditPath, None),
        KeyBinding::new("ctrl-h", ToggleHidden, None),
        KeyBinding::new("f3", SearchSubfolders, None),
        KeyBinding::new("ctrl-shift-f", SearchEverywhere, None),
        KeyBinding::new("ctrl-shift-t", ReopenTab, None),
        KeyBinding::new("ctrl-n", NewWindow, None),
        KeyBinding::new("f6", SwitchRegion, None),
        KeyBinding::new("ctrl-shift-c", CopyPath, None),
        KeyBinding::new("ctrl-,", ShowSettings, None),
        KeyBinding::new("alt-p", ToggleDetails, None),
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrevious, None),
        KeyBinding::new("escape", CloseDialog, Some("Dialog")),
    ]);
}

#[derive(Clone, Copy)]
enum Answer {
    Yes,
    Conflict(OnConflict),
}

struct Tab {
    pane: Entity<Pane>,
    _events: [Subscription; 2],
}

pub struct Workspace {
    tabs: Vec<Tab>,
    active: usize,
    show_hidden: bool,
    path_input: Entity<TextInput>,
    editing_path: bool,
    places: Vec<Place>,
    drives: Vec<(Drive, Option<DriveDetails>)>,
    operations: Entity<Operations>,
    dialog_focus: FocusHandle,
    menu: Option<(Entity<ContextMenu>, Subscription)>,
    settings: Option<(Entity<SettingsView>, Subscription)>,
    /// Etiqueta cuyo nombre se esta escribiendo en la barra lateral.
    naming_tag: Option<(u32, Entity<TextInput>, Subscription)>,
    /// Carpetas de las pestañas cerradas, la ultima al final.
    closed: Vec<PathBuf>,
    quitting: bool,
}

impl Workspace {
    pub fn new(opening: Opening, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path_input = cx.new(|cx| {
            let mut input = TextInput::new("Escribe una ruta", cx);
            input.emit_blur(window, cx);
            input
        });
        cx.subscribe_in(
            &path_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Submit => this.submit_path(window, cx),
                InputEvent::Cancel => this.stop_editing(window, cx),
                InputEvent::Blur => {
                    this.editing_path = false;
                    cx.notify();
                }
            },
        )
        .detach();
        let operations = cx.new(|_| Operations::default());
        cx.observe_in(&operations, window, |this, operations, window, cx| {
            if operations.read(cx).question().is_some() {
                window.focus(&this.dialog_focus, cx);
            }
            cx.notify();
        })
        .detach();
        cx.subscribe_in(&operations, window, Self::on_operations_event)
            .detach();
        cx.subscribe_in(&Shell::global(cx), window, Self::on_shell_event)
            .detach();
        cx.default_global::<CutFiles>();
        let workspace = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            workspace
                .update(cx, |this, cx| {
                    let close = this.may_close(cx);
                    if close {
                        this.save_session(window, cx);
                    }
                    close
                })
                .unwrap_or(true)
        });
        let mut this = Self {
            tabs: Vec::new(),
            active: 0,
            show_hidden: Settings::global(cx).read(cx).preferences().show_hidden,
            path_input,
            editing_path: false,
            places: Vec::new(),
            drives: Vec::new(),
            operations,
            dialog_focus: cx.focus_handle(),
            menu: None,
            settings: None,
            naming_tag: None,
            closed: Vec::new(),
            quitting: false,
        };
        let mut tabs = opening.tabs;
        if tabs.is_empty() {
            tabs.push(home());
        }
        let active = opening.active.min(tabs.len() - 1);
        for (index, path) in tabs.into_iter().enumerate() {
            this.active = index.saturating_sub(1);
            this.add_tab(path, false, opening.bench, window, cx);
        }
        this.activate(active, window, cx);
        cx.observe_in(&Settings::global(cx), window, |this, settings, _, cx| {
            let show = settings.read(cx).preferences().show_hidden;
            for tab in &this.tabs {
                tab.pane.update(cx, |pane, cx| {
                    pane.reload_look(cx);
                    if show != this.show_hidden {
                        pane.set_show_hidden(show, cx);
                    }
                });
            }
            this.show_hidden = show;
            cx.notify();
        })
        .detach();
        cx.observe(&Tags::global(cx), |_, _, cx| cx.notify())
            .detach();
        // Al volver a la ventana se repasa lo que pudo cambiar mientras tanto.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.pane().update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
        this.watch_places(cx);
        this
    }

    pub fn pane(&self) -> &Entity<Pane> {
        &self.tabs[self.active].pane
    }

    #[cfg(test)]
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    fn add_tab(
        &mut self,
        path: PathBuf,
        activate: bool,
        bench: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let show_hidden = self.show_hidden;
        let pane = cx.new(|cx| Pane::new(path, show_hidden, bench, cx));
        let events = cx.subscribe_in(&pane, window, |this, _, event, window, cx| match event {
            PaneEvent::Changed => cx.notify(),
            PaneEvent::OpenInNewTab(path) => this.add_tab(path.clone(), false, false, window, cx),
            PaneEvent::Request(request) => this.request(request.clone(), cx),
            PaneEvent::DeleteForever(paths) => {
                let question = Question::DeleteForever {
                    paths: paths.clone(),
                    forced: false,
                };
                this.operations.update(cx, |ops, cx| ops.ask(question, cx));
            }
            PaneEvent::Clipboard { paths, cut } => this.copy(paths.clone(), *cut, cx),
            PaneEvent::Paste(folder) => this.paste(folder.clone(), cx),
            PaneEvent::Menu { at, extended } => this.open_menu(*at, *extended, window, cx),
            PaneEvent::ColumnMenu(at) => this.open_column_menu(*at, window, cx),
        });
        let filter = pane.read(cx).filter.clone();
        let search = cx.subscribe_in(&filter, window, |this, input, event, window, cx| {
            match event {
                InputEvent::Submit => this.pane().update(cx, |pane, cx| pane.select_first(cx)),
                InputEvent::Cancel => input.update(cx, |input, cx| input.set_text("", 0..0, cx)),
                InputEvent::Blur => return,
            }
            this.focus_pane(window, cx);
        });
        // Junto a la actual, como en los navegadores.
        let at = if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.tabs.insert(
            at,
            Tab {
                pane,
                _events: [events, search],
            },
        );
        if activate {
            self.activate(at, window, cx);
        }
        cx.notify();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index;
        self.editing_path = false;
        self.focus_pane(window, cx);
        cx.notify();
    }

    fn focus_pane(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.pane().focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() == 1 {
            if self.may_close(cx) {
                self.close_window(window, cx);
            }
            return;
        }
        let tab = self.tabs.remove(index);
        self.closed.push(tab.pane.read(cx).path().to_path_buf());
        let active = if index < self.active {
            self.active - 1
        } else {
            self.active
        };
        self.activate(active.min(self.tabs.len() - 1), window, cx);
    }

    fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.closed.pop() {
            self.add_tab(path, true, false, window, cx);
        }
    }

    /// Abre `path` en una pestaña nueva. Con `select`, lo muestra en la carpeta que lo contiene.
    pub fn open_path(
        &mut self,
        path: PathBuf,
        select: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match path.parent().filter(|_| select).map(Path::to_path_buf) {
            Some(folder) => {
                self.add_tab(folder, true, false, window, cx);
                self.pane().update(cx, |pane, cx| {
                    pane.select_when_loaded(vec![path], false, cx)
                });
            }
            None => self.add_tab(path, true, false, window, cx),
        }
    }

    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_session(window, cx);
        window.remove_window();
    }

    /// Recuerda pestañas y ventana para la proxima vez.
    fn save_session(&self, window: &Window, cx: &mut Context<Self>) {
        let tabs = self.tabs.iter();
        let tabs = tabs.filter_map(|t| t.pane.read(cx).path().to_str().map(str::to_owned));
        let tabs: Vec<String> = tabs.collect();
        let bounds = window.window_bounds();
        let area = bounds.get_bounds();
        let place = WindowPlace {
            x: area.origin.x.into(),
            y: area.origin.y.into(),
            width: area.size.width.into(),
            height: area.size.height.into(),
            maximized: matches!(bounds, WindowBounds::Maximized(_)),
        };
        let active = self.active;
        Settings::global(cx).update(cx, |settings, cx| {
            settings.change(
                |p| {
                    p.tabs = tabs;
                    p.active_tab = active;
                    p.window = Some(place);
                },
                cx,
            )
        });
    }

    // --- Ajustes y foco ---

    fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let view = cx.new(SettingsView::new);
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
            SettingsEvent::Closed => {
                this.settings = None;
                this.focus_pane(window, cx);
                cx.notify();
            }
            SettingsEvent::UseThisView => {
                let look = this.pane().read(cx).look().clone();
                Settings::global(cx).update(cx, |settings, cx| {
                    settings.change(|p| p.default_view = look, cx)
                });
            }
        });
        window.focus(&view.focus_handle(cx), cx);
        self.settings = Some((view, events));
        cx.notify();
    }

    /// Con los ajustes abiertos, el tabulador no sale de ellos.
    fn move_focus(&self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        const MAX_STOPS: usize = 500;
        let inside = self
            .settings
            .as_ref()
            .map(|(view, _)| view.focus_handle(cx));
        for _ in 0..MAX_STOPS {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            if inside
                .as_ref()
                .is_none_or(|i| i.contains_focused(window, cx))
            {
                return;
            }
        }
    }

    fn switch_region(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        if self.pane().focus_handle(cx).is_focused(window) {
            self.start_search(None, window, cx);
        } else {
            self.focus_pane(window, cx);
        }
    }

    /// Copia como texto la ruta de lo seleccionado o, sin seleccion, la de la carpeta.
    fn copy_path(&mut self, cx: &mut Context<Self>) {
        let pane = self.pane().read(cx);
        let mut paths = pane.selected_paths();
        if paths.is_empty() {
            paths.push(pane.path().to_path_buf());
        }
        let lines = paths.iter().map(|p| p.display().to_string());
        let text = lines.collect::<Vec<_>>().join("\r\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.pane().update(cx, |pane, cx| {
            pane.show_message("Ruta copiada como texto", cx)
        });
    }

    fn cycle(&mut self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate((self.active + step) % self.tabs.len(), window, cx);
    }

    fn go_to(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().update(cx, |pane, cx| pane.navigate(path, cx));
        self.stop_editing(window, cx);
    }

    // --- Operaciones ---

    fn request(&mut self, request: Request, cx: &mut Context<Self>) {
        self.operations.update(cx, |ops, cx| ops.start(request, cx));
    }

    fn on_operations_event(
        &mut self,
        _: &Entity<Operations>,
        event: &OperationsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            OperationsEvent::Created(paths) => {
                for tab in &self.tabs {
                    tab.pane.update(cx, |pane, cx| {
                        if pane.is_searching() {
                            return;
                        }
                        let here: Vec<_> = paths
                            .iter()
                            .filter(|p| p.parent() == Some(pane.path()))
                            .cloned()
                            .collect();
                        if !here.is_empty() {
                            pane.select_when_loaded(here, false, cx);
                        }
                    });
                }
            }
            OperationsEvent::NameIt(path) => self.pane().update(cx, |pane, cx| {
                if path.parent() == Some(pane.path()) {
                    pane.select_when_loaded(vec![path.clone()], true, cx);
                }
            }),
            OperationsEvent::Moved(pairs) => {
                Tags::global(cx).update(cx, |tags, cx| tags.moved(pairs, cx))
            }
            OperationsEvent::Idle if self.quitting => self.close_window(window, cx),
            OperationsEvent::Idle => {
                FolderSizes::global(cx).update(cx, |sizes, cx| {
                    sizes.expire();
                    cx.notify();
                });
                for tab in &self.tabs {
                    tab.pane.update(cx, |pane, cx| pane.search_again(cx));
                }
            }
        }
    }

    /// Cerrar a mitad de una copia la dejaria incompleta: se pregunta antes.
    fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.operations.read(cx).is_busy() {
            return true;
        }
        self.operations.update(cx, |ops, cx| {
            if !matches!(ops.question(), Some(Question::Quit)) {
                ops.ask(Question::Quit, cx);
            }
        });
        false
    }

    fn copy(&mut self, paths: Vec<PathBuf>, cut: bool, cx: &mut Context<Self>) {
        let (sender, receiver) = async_channel::bounded(1);
        let files = paths.clone();
        std::thread::spawn(move || {
            let _ = sender.send_blocking(clipboard::write_files(&files, cut));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok(sequence) => {
                    let paths = if cut {
                        paths.into_iter().collect()
                    } else {
                        Default::default()
                    };
                    cx.set_global(CutFiles { paths, sequence });
                    this.pane().update(cx, |_, cx| cx.notify());
                }
                Err(error) => this.pane().update(cx, |pane, cx| {
                    pane.show_message(format!("No se pudo copiar: {}", error.message()), cx)
                }),
            });
        })
        .detach();
    }

    fn paste(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let (sender, receiver) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let files = clipboard::read_files();
            let sequence = clipboard::sequence();
            // Lo cortado se pega una sola vez.
            if let Ok(Some((_, true))) = &files {
                clipboard::clear_if(sequence);
            }
            let _ = sender.send_blocking(files);
        });
        cx.spawn(async move |this, cx| {
            let Ok(files) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match files {
                Ok(Some((sources, cut))) => {
                    let kind = if cut { Kind::Move } else { Kind::Copy };
                    this.request(
                        Request::Transfer {
                            kind,
                            sources,
                            folder,
                        },
                        cx,
                    );
                }
                Ok(None) => this.pane().update(cx, |pane, cx| {
                    pane.show_message("No hay archivos en el portapapeles", cx)
                }),
                Err(error) => this.pane().update(cx, |pane, cx| {
                    pane.show_message(format!("No se pudo pegar: {}", error.message()), cx)
                }),
            });
        })
        .detach();
    }

    // --- Menu contextual y proceso auxiliar ---

    fn open_menu(
        &mut self,
        at: Point<Pixels>,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        let pane = self.pane().read(cx);
        let (paths, folder) = (pane.selected_paths(), pane.path().to_path_buf());
        let folders = pane.only_folders_selected();
        let can_undo = self.operations.read(cx).can_undo();
        let on = |own| Some((own, true));
        let mut own = Vec::new();
        if paths.is_empty() {
            own.extend([on(Own::NewFolder), on(Own::NewFile), None, on(Own::Paste)]);
            own.extend([Some((Own::Undo, can_undo)), None, on(Own::Refresh)]);
        } else {
            own.push(on(Own::Open));
            if folders {
                own.push(on(Own::OpenInNewTab));
            }
            if pane.is_searching() && paths.len() == 1 {
                own.push(on(Own::OpenLocation));
            }
            own.extend([None, on(Own::Cut), on(Own::Copy), None]);
            own.extend([on(Own::Rename), on(Own::Delete)]);
            if extended {
                own.push(on(Own::DeleteForever));
            }
        }
        own.extend([None, on(Own::Properties)]);
        let menu = Shell::global(cx).update(cx, |shell, cx| {
            if paths.is_empty() {
                shell.folder_menu(&folder, extended, cx)
            } else {
                shell.item_menu(&paths, extended, cx)
            }
        });
        let size = window.viewport_size();
        let view = cx.new(|cx| {
            let view = ContextMenu::new(&own, menu, at, size, cx);
            if paths.is_empty() {
                view
            } else {
                view.with_tags(&tags_on(&paths, cx), Theme::of(window))
            }
        });
        self.show_menu(view, paths, folder, window, cx);
    }

    fn show_menu(
        &mut self,
        view: Entity<ContextMenu>,
        paths: Vec<PathBuf>,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
            this.close_menu_after(event, &paths, &folder, window, cx)
        });
        window.focus(&view.focus_handle(cx), cx);
        self.menu = Some((view, events));
        cx.notify();
    }

    /// Las etiquetas de lo seleccionado, desde la barra de ordenes.
    fn open_tags_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let pane = self.pane().read(cx);
        let (paths, folder) = (pane.selected_paths(), pane.path().to_path_buf());
        let tags = tags_on(&paths, cx);
        let (theme, size) = (Theme::of(window), window.viewport_size());
        let view = cx.new(|cx| ContextMenu::tags(&tags, theme, at, size, cx));
        self.show_menu(view, paths, folder, window, cx);
    }

    /// Lo que se puede hacer con una etiqueta de la barra lateral.
    fn open_tag_options(
        &mut self,
        id: u32,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        let Some(tag) = Tags::global(cx).read(cx).tag(id).cloned() else {
            return;
        };
        let (theme, size) = (Theme::of(window), window.viewport_size());
        let view = cx.new(|cx| ContextMenu::tag_options(&tag, theme, at, size, cx));
        self.show_menu(view, Vec::new(), PathBuf::new(), window, cx);
    }

    // --- Etiquetas ---

    /// Hace lo elegido en un menu si tiene que ver con etiquetas.
    fn choose_tag(
        &mut self,
        own: Own,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tags = Tags::global(cx);
        match own {
            Own::Tag { id, on } => tags.update(cx, |tags, cx| tags.set(paths, id, !on, cx)),
            Own::NewTag => self.new_tag(paths, window, cx),
            Own::RenameTag(id) => self.name_tag(id, window, cx),
            Own::RecolorTag { id, color } => {
                tags.update(cx, |tags, cx| tags.recolor(id, color, cx))
            }
            Own::DeleteTag(id) => {
                let count = tags.read(cx).count(id);
                let Some(tag) = tags.read(cx).tag(id).cloned() else {
                    return true;
                };
                if count == 0 {
                    tags.update(cx, |tags, cx| tags.delete(id, cx));
                } else {
                    let name = tag.name;
                    let question = Question::DeleteTag { id, name, count };
                    self.operations.update(cx, |ops, cx| ops.ask(question, cx));
                }
            }
            _ => return false,
        }
        true
    }

    fn new_tag(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let id = Tags::global(cx).update(cx, |tags, cx| {
            let id = tags.create(cx);
            tags.set(paths, id, true, cx);
            id
        });
        self.name_tag(id, window, cx);
    }

    /// Cambia el nombre en la propia barra lateral.
    fn name_tag(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tag) = Tags::global(cx).read(cx).tag(id).cloned() else {
            return;
        };
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Nombre", cx);
            input.set_text(tag.name.to_string(), 0..tag.name.len(), cx);
            input.emit_blur(window, cx);
            input
        });
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Submit => {
                if this.keep_tag_name(cx) {
                    this.naming_tag = None;
                    this.focus_pane(window, cx);
                }
            }
            InputEvent::Cancel => {
                this.naming_tag = None;
                this.focus_pane(window, cx);
                cx.notify();
            }
            InputEvent::Blur => {
                this.keep_tag_name(cx);
                this.naming_tag = None;
                cx.notify();
            }
        });
        window.focus(&input.focus_handle(cx), cx);
        self.naming_tag = Some((id, input, events));
        cx.notify();
    }

    /// `false` si ya hay otra que se llama asi.
    fn keep_tag_name(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((id, input, _)) = &self.naming_tag else {
            return true;
        };
        let (id, name) = (*id, input.read(cx).text());
        let tags = Tags::global(cx);
        let old = tags.read(cx).tag(id).map(|t| t.name.clone());
        let kept = tags.update(cx, |tags, cx| tags.rename(id, &name, cx));
        if !kept {
            self.pane().update(cx, |pane, cx| {
                pane.show_message(format!("Ya hay una etiqueta «{}»", name.trim()), cx)
            });
            return false;
        }
        // Las pestañas que la estaban mostrando siguen con el nombre nuevo.
        let new = tags.read(cx).tag(id).map(|t| t.name.clone());
        if let (Some(old), Some(new)) = (old, new)
            && old != new
        {
            for tab in &self.tabs {
                if tab.pane.read(cx).is_showing_tag(&old) {
                    tab.pane.update(cx, |pane, cx| pane.show_tag(&new, cx));
                }
            }
        }
        true
    }

    fn show_tag(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tag) = Tags::global(cx).read(cx).tag(id).cloned() else {
            return;
        };
        self.pane()
            .update(cx, |pane, cx| pane.show_tag(&tag.name, cx));
        self.stop_editing(window, cx);
    }

    fn open_column_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let pane = self.pane().read(cx);
        let own: Vec<_> = Column::ALL
            .into_iter()
            .filter(|&c| c != Column::Location || pane.is_searching())
            .map(|column| {
                let shown = pane.is_column_visible(column);
                Some((Own::Column { column, shown }, true))
            })
            .collect();
        let view = cx.new(|cx| ContextMenu::new(&own, None, at, window.viewport_size(), cx));
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.close_menu(window, cx);
            if let MenuEvent::Chosen(Choice::Own(Own::Column { column, .. })) = event {
                this.pane()
                    .update(cx, |pane, cx| pane.toggle_column(*column, cx));
            }
        });
        window.focus(&view.focus_handle(cx), cx);
        self.menu = Some((view, events));
        cx.notify();
    }

    fn close_menu_after(
        &mut self,
        event: &MenuEvent,
        paths: &[PathBuf],
        folder: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let MenuEvent::Chosen(Choice::Shell(item)) = event
            && let Some(menu) = self.menu.as_ref().and_then(|(view, _)| view.read(cx).menu)
        {
            Shell::global(cx).update(cx, |shell, cx| shell.invoke(menu, *item, cx));
        }
        self.close_menu(window, cx);
        let MenuEvent::Chosen(Choice::Own(own)) = event else {
            return;
        };
        if self.choose_tag(*own, paths, window, cx) {
            return;
        }
        if *own == Own::Properties {
            let folder = [folder.to_path_buf()];
            let of = if paths.is_empty() { &folder } else { paths };
            return Shell::global(cx).update(cx, |shell, cx| shell.properties(of, cx));
        }
        self.pane().update(cx, |pane, cx| match own {
            Own::Open => pane.open_selection(cx),
            Own::OpenInNewTab => pane.open_in_new_tabs(cx),
            Own::Cut => pane.copy_selection(true, cx),
            Own::Copy => pane.copy_selection(false, cx),
            Own::Paste => pane.paste(cx),
            Own::Rename => pane.begin_rename(window, cx),
            Own::Delete => pane.delete_selection(false, cx),
            Own::DeleteForever => pane.delete_selection(true, cx),
            Own::NewFolder => pane.new_folder(cx),
            Own::NewFile => pane.new_file(cx),
            Own::Undo => cx.emit(PaneEvent::Request(Request::Undo)),
            Own::Refresh => pane.refresh(cx),
            Own::OpenLocation => pane.open_location(cx),
            // Ya atendidas, o de otro menu.
            Own::Properties
            | Own::Column { .. }
            | Own::Tag { .. }
            | Own::NewTag
            | Own::RenameTag(_)
            | Own::RecolorTag { .. }
            | Own::DeleteTag(_) => {}
        });
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((view, _)) = self.menu.take() {
            if let Some(menu) = view.read(cx).menu {
                Shell::global(cx).update(cx, |shell, _| shell.close_menu(menu));
            }
            self.focus_pane(window, cx);
            cx.notify();
        }
    }

    fn on_shell_event(
        &mut self,
        _: &Entity<Shell>,
        event: &ShellEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.menu.as_ref().map(|(view, _)| view.clone());
        #[cfg(feature = "guion")]
        crate::script::mark("respuesta del proceso auxiliar");
        let is_open = |id: u64, cx: &App| open.clone().filter(|v| v.read(cx).menu == Some(id));
        match event {
            ShellEvent::Menu {
                menu,
                items,
                skipped,
            } => {
                if let Some(view) = is_open(*menu, cx) {
                    let (items, skipped) = (items.clone(), skipped.clone());
                    view.update(cx, |view, cx| view.set_foreign(items, skipped, cx));
                }
            }
            ShellEvent::MenuFailed { menu, reason } => {
                if let Some(view) = is_open(*menu, cx) {
                    view.update(cx, |view, cx| view.set_foreign_failed(reason.clone(), cx));
                }
            }
            ShellEvent::OpenFolder(path) => self.go_to(path.clone(), window, cx),
            ShellEvent::Failed(text) => self
                .pane()
                .update(cx, |pane, cx| pane.show_message(text.clone(), cx)),
        }
    }

    /// Responde a la pregunta en pantalla. `None` es «cancelar».
    fn answer(&mut self, answer: Option<Answer>, window: &mut Window, cx: &mut Context<Self>) {
        let question = self.operations.update(cx, |ops, cx| ops.take_question(cx));
        match (question, answer) {
            (Some(Question::Conflict { reply, .. }), answer) => {
                let _ = reply.send(match answer {
                    Some(Answer::Conflict(choice)) => Some(choice),
                    _ => None,
                });
            }
            (Some(Question::DeleteForever { paths, .. }), Some(Answer::Yes)) => {
                self.request(Request::DeleteForever(paths), cx)
            }
            (Some(Question::DeleteTag { id, .. }), Some(Answer::Yes)) => {
                Tags::global(cx).update(cx, |tags, cx| tags.delete(id, cx))
            }
            (Some(Question::Quit), Some(Answer::Yes)) => {
                self.quitting = true;
                self.operations.update(cx, |ops, cx| ops.cancel_all(cx));
                if !self.operations.read(cx).is_busy() {
                    self.close_window(window, cx);
                    return;
                }
            }
            _ => {}
        }
        if self.operations.read(cx).question().is_none() {
            self.focus_pane(window, cx);
        }
        cx.notify();
    }

    fn dialog(&self, theme: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let question = self.operations.read(cx).question()?;
        let (title, text, buttons): (String, String, Vec<(&'static str, Answer, bool)>) =
            match question {
                Question::Conflict { count, example, .. } => (
                    match count {
                        1 => "Ya existe un archivo con ese nombre".into(),
                        n => format!("Ya existen {n} archivos con el mismo nombre"),
                    },
                    format!("{}", example.display()),
                    vec![
                        ("Reemplazar", Answer::Conflict(OnConflict::Replace), false),
                        ("Omitir", Answer::Conflict(OnConflict::Skip), false),
                        (
                            "Conservar ambos",
                            Answer::Conflict(OnConflict::KeepBoth),
                            false,
                        ),
                    ],
                ),
                Question::DeleteForever { paths, forced } => (
                    format!("¿Borrar {} para siempre?", summarize(paths)),
                    if *forced {
                        "No cabe en la Papelera o ese disco no tiene. No se podrá recuperar.".into()
                    } else {
                        "No pasará por la Papelera y no se podrá recuperar.".into()
                    },
                    vec![("Borrar para siempre", Answer::Yes, true)],
                ),
                Question::DeleteTag { name, count, .. } => (
                    format!("¿Eliminar la etiqueta «{name}»?"),
                    format!(
                        "La tienen {}. No se borra ningún archivo, solo la etiqueta.",
                        plural(*count, "elemento", "elementos")
                    ),
                    vec![("Eliminar etiqueta", Answer::Yes, true)],
                ),
                Question::Quit => (
                    "Hay operaciones en marcha".into(),
                    "Si sales ahora se cancelan. Lo que falte por copiar no se copiará.".into(),
                    vec![("Cancelar y salir", Answer::Yes, true)],
                ),
            };
        let stay = if matches!(question, Question::Quit) {
            "Seguir"
        } else {
            "Cancelar"
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.4))
                .key_context("Dialog")
                .track_focus(&self.dialog_focus)
                .on_action(
                    cx.listener(|this, _: &CloseDialog, window, cx| this.answer(None, window, cx)),
                )
                .child(
                    div()
                        .w(px(460.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_5()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.panel)
                        .shadow_lg()
                        .child(div().text_size(px(17.)).child(title))
                        .child(div().text_color(theme.muted).child(text))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .pt_2()
                                .children(buttons.into_iter().map(|(label, answer, danger)| {
                                    text_button(label, label, theme)
                                        .when(danger, |b| b.text_color(theme.danger))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.answer(Some(answer), window, cx)
                                        }))
                                }))
                                .child(text_button("dialogo-no", stay, theme).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.answer(None, window, cx)
                                    }),
                                )),
                        ),
                ),
        )
    }

    /// Las acciones mas usadas, a un clic.
    fn command_bar(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = self.pane().read(cx).has_selection();
        let can_undo = self.operations.read(cx).can_undo();
        let details = Settings::global(cx).read(cx).preferences().details;
        let width = window.viewport_size().width;
        let labels = width >= ROOM_FOR_LABELS;
        let command = |label: &'static str, name: &'static str, symbol, enabled: bool| {
            let button = div().id(label);
            let menu_open = self.menu.is_some();
            // Al desactivado se le puede preguntar que es, pero el tabulador lo salta.
            if enabled {
                accessible(button, label, theme)
            } else {
                button.role(Role::Button).aria_label(label)
            }
            // Taparia el menu que abre el propio boton.
            .when(!menu_open, |b| {
                b.tooltip(move |_, cx| cx.new(|_| Tooltip(label.into())).into())
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap_2()
            .px(px(10.))
            .h(px(32.))
            .rounded_md()
            .child(icon(symbol, px(15.)).text_color(if enabled {
                theme.accent
            } else {
                theme.muted
            }))
            .when(labels && !name.is_empty(), |b| b.child(name))
            .when(!enabled, |b| b.opacity(0.45))
            .when(enabled, |b| {
                b.hover(|s| s.bg(theme.hover))
                    .active(|s| s.bg(theme.pressed))
            })
        };
        type Action = fn(&mut Pane, &mut Window, &mut Context<Pane>);
        let on_pane = |action: Action| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.pane().update(cx, |pane, cx| action(pane, window, cx))
            })
        };
        let separator = || {
            div()
                .w(px(1.))
                .h(px(20.))
                .mx_1()
                .flex_none()
                .bg(theme.border)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .px_2()
            .py(px(6.))
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .child(
                command(
                    "Nueva carpeta (Ctrl+Mayús+N)",
                    "Nueva carpeta",
                    glyph::NEW_FOLDER,
                    true,
                )
                .on_click(on_pane(|p, _, cx| p.new_folder(cx))),
            )
            .child(
                command("Nuevo archivo", "", glyph::NEW_FILE, true)
                    .on_click(on_pane(|p, _, cx| p.new_file(cx))),
            )
            .child(separator())
            .child(
                command("Cortar (Ctrl+X)", "", glyph::CUT, selected).when(selected, |b| {
                    b.on_click(on_pane(|p, _, cx| p.copy_selection(true, cx)))
                }),
            )
            .child(
                command("Copiar (Ctrl+C)", "", glyph::COPY, selected).when(selected, |b| {
                    b.on_click(on_pane(|p, _, cx| p.copy_selection(false, cx)))
                }),
            )
            .child(
                command("Pegar (Ctrl+V)", "", glyph::PASTE, true)
                    .on_click(on_pane(|p, _, cx| p.paste(cx))),
            )
            .child(separator())
            .child(
                command(
                    "Cambiar nombre (F2)",
                    "Cambiar nombre",
                    glyph::RENAME,
                    selected,
                )
                .when(selected, |b| {
                    b.on_click(on_pane(|p, window, cx| p.begin_rename(window, cx)))
                }),
            )
            .child(
                command(
                    "Etiquetar lo seleccionado",
                    "Etiquetar",
                    glyph::TAG,
                    selected,
                )
                .when(selected, |b| {
                    b.on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                        let under = gpui::point(px(0.), px(22.));
                        this.open_tags_menu(event.position() + under, window, cx)
                    }))
                }),
            )
            .child(
                command("Eliminar (Supr)", "Eliminar", glyph::DELETE, selected)
                    .when(selected, |b| {
                        b.on_click(on_pane(|p, _, cx| p.delete_selection(false, cx)))
                    }),
            )
            .child(separator())
            .child(
                command("Deshacer (Ctrl+Z)", "Deshacer", glyph::UNDO, can_undo).when(
                    can_undo,
                    |b| {
                        b.on_click(on_pane(|_, _, cx| {
                            cx.emit(PaneEvent::Request(Request::Undo))
                        }))
                    },
                ),
            )
            .child(div().flex_1())
            .child(
                command("Detalles (Alt+P)", "Detalles", glyph::DETAILS_PANE, true)
                    .aria_toggled(details.into())
                    .when(details, |b| b.bg(theme.selected))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_details(window, cx))),
            )
    }

    fn toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut on = false;
        Settings::global(cx).update(cx, |settings, cx| {
            settings.change(
                |p| {
                    p.details = !p.details;
                    on = p.details;
                },
                cx,
            )
        });
        if on && window.viewport_size().width < ROOM_FOR_DETAILS {
            self.pane().update(cx, |pane, cx| {
                pane.show_message("Los detalles se verán al ensanchar la ventana", cx)
            });
        }
    }

    /// Lleva a escribir en la busqueda, con el ambito indicado o el que hubiera.
    fn start_search(&mut self, scope: Option<Scope>, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        if let Some(scope) = scope {
            pane.update(cx, |pane, cx| pane.set_scope(scope, cx));
        }
        let handle = pane.read(cx).filter.focus_handle(cx);
        window.focus(&handle, cx);
    }

    // --- Ruta ---

    fn edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.pane().read(cx).path().display().to_string();
        self.path_input.update(cx, |input, cx| {
            let end = text.len();
            input.set_text(text, 0..end, cx);
        });
        self.editing_path = true;
        let handle = self.path_input.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn stop_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_path = false;
        self.focus_pane(window, cx);
        cx.notify();
    }

    fn submit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.path_input.read(cx).text();
        match parse_path(&text, self.pane().read(cx).path()) {
            Some(path) => self.go_to(path, window, cx),
            None => self.stop_editing(window, cx),
        }
    }

    // --- Barra lateral ---

    /// Lee las carpetas personales una vez y las unidades cada pocos segundos.
    fn watch_places(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (sender, receiver) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let _ = sender.send_blocking(rx_fs::places());
            });
            if let Ok(places) = receiver.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.places = places;
                    cx.notify();
                });
            }
            loop {
                let (drives, contrast) = cx
                    .background_executor()
                    .spawn(async { (rx_fs::drives(), theme::read_high_contrast()) })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if contrast {
                            cx.refresh_windows();
                        }
                        this.set_drives(drives, cx)
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor().timer(DRIVES_EVERY).await;
            }
        })
        .detach();
    }

    fn set_drives(&mut self, drives: Vec<Drive>, cx: &mut Context<Self>) {
        let same = self.drives.len() == drives.len()
            && self
                .drives
                .iter()
                .zip(&drives)
                .all(|((a, _), b)| a.root == b.root);
        if same {
            return;
        }
        let known = std::mem::take(&mut self.drives);
        for drive in drives {
            let details = known
                .iter()
                .find(|(d, _)| d.root == drive.root)
                .and_then(|(_, details)| details.clone());
            if details.is_none() {
                self.load_drive_details(drive.root.clone(), cx);
            }
            self.drives.push((drive, details));
        }
        cx.notify();
    }

    fn load_drive_details(&self, root: PathBuf, cx: &mut Context<Self>) {
        let (sender, receiver) = async_channel::bounded(1);
        let target = root.clone();
        rx_fs::run_on_volume(&root, move || {
            let _ = sender.send_blocking(rx_fs::drive_details(&target));
        });
        cx.spawn(async move |this, cx| {
            let Ok(details) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(drive) = this.drives.iter_mut().find(|(d, _)| d.root == root) {
                    drive.1 = details;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // --- Dibujo ---

    fn title_bar(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tabs = self.tabs.iter().enumerate().map(|(index, tab)| {
            let active = index == self.active;
            let title = tab.pane.read(cx).title();
            accessible(div().id(("pestana", index)), title.clone(), theme)
                .role(Role::Tab)
                .aria_selected(active)
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        // Con el raton ya cambio al pulsar.
                        if event.is_keyboard() {
                            this.activate(index, window, cx)
                        }
                    }),
                )
                .occlude()
                .flex()
                .items_center()
                .gap_2()
                .h(px(32.))
                .pl_3()
                .pr_1()
                .min_w(px(80.))
                .max_w(px(220.))
                .flex_1()
                .rounded_t_md()
                .when(active, |t| t.bg(theme.panel))
                .when(!active, |t| {
                    t.hover(|s| s.bg(theme.hover)).text_color(theme.muted)
                })
                .child(icon(glyph::FOLDER, px(14.)).text_color(theme.folder))
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    icon(glyph::CLOSE, px(9.))
                        .id(("cerrar", index))
                        .size(px(24.))
                        .rounded_md()
                        .hover(|s| s.bg(theme.pressed))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_tab(index, window, cx)
                        })),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| this.activate(index, window, cx)),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| this.close_tab(index, window, cx)),
                )
        });
        let control = |id: &'static str, symbol, area| {
            icon(symbol, px(10.))
                .id(id)
                .w(px(46.))
                .h_full()
                .window_control_area(area)
                .hover(move |s| {
                    if area == WindowControlArea::Close {
                        s.bg(gpui::rgb(0xc42b1c)).text_color(gpui::white())
                    } else {
                        s.bg(theme.hover)
                    }
                })
        };
        let maximize = if window.is_maximized() {
            glyph::RESTORE
        } else {
            glyph::MAXIMIZE
        };
        div()
            .flex()
            .flex_none()
            .h(px(TITLE_HEIGHT))
            .bg(theme.title)
            .child(
                div()
                    .flex()
                    .items_end()
                    .flex_1()
                    .min_w_0()
                    .pl_3()
                    .gap_1()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .h(px(32.))
                            .pr_2()
                            .child(img(LOGO.clone()).size(px(20.))),
                    )
                    .children(tabs)
                    .child(
                        icon_button("Pestaña nueva (Ctrl+T)", glyph::ADD, true, theme)
                            .occlude()
                            .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
                    )
                    // Hueco para poder agarrar siempre la ventana.
                    .child(div().w(px(60.)).flex_none()),
            )
            .child(control(
                "minimizar",
                glyph::MINIMIZE,
                WindowControlArea::Min,
            ))
            .child(control("maximizar", maximize, WindowControlArea::Max))
            .child(control(
                "cerrar-ventana",
                glyph::CLOSE,
                WindowControlArea::Close,
            ))
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path().to_path_buf();
        self.add_tab(path, true, false, window, cx);
    }

    fn toolbar(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let pane = self.pane().read(cx);
        let view = pane.view();
        let filter = pane.filter.clone();
        let searching = !filter.read(cx).text().is_empty();
        let (back, forward, up) = (pane.can_go_back(), pane.can_go_forward(), pane.can_go_up());
        let path_bar = self.path_bar(theme, window, cx);
        let button = |id, symbol, enabled, action: fn(&mut Pane, &mut Context<Pane>)| {
            icon_button(id, symbol, enabled, theme).when(enabled, |b| {
                b.on_click(cx.listener(move |this, _, _, cx| this.pane().update(cx, action)))
            })
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .p_2()
            .child(button(
                "Atrás (Alt+Izquierda)",
                glyph::BACK,
                back,
                Pane::go_back,
            ))
            .child(button(
                "Adelante (Alt+Derecha)",
                glyph::FORWARD,
                forward,
                Pane::go_forward,
            ))
            .child(button("Subir (Alt+Arriba)", glyph::UP, up, Pane::go_up))
            .child(button(
                "Actualizar (F5)",
                glyph::REFRESH,
                true,
                Pane::refresh,
            ))
            .child(path_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .w(px(240.))
                    .h(px(32.))
                    .flex_none()
                    .pl_2()
                    .border_1()
                    .border_color(if searching {
                        theme.accent
                    } else {
                        theme.border
                    })
                    .rounded_md()
                    .bg(theme.background)
                    .child(icon(glyph::SEARCH, px(12.)).text_color(theme.muted))
                    .child(div().flex_1().min_w_0().child(filter.clone()))
                    .when(searching, |d| {
                        d.child(
                            icon_button("Borrar la búsqueda (Esc)", glyph::CLOSE, true, theme)
                                .size(px(24.))
                                .mr(px(3.))
                                .text_size(px(9.))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let filter = this.pane().read(cx).filter.clone();
                                    filter.update(cx, |input, cx| input.set_text("", 0..0, cx));
                                    this.focus_pane(window, cx);
                                })),
                        )
                    }),
            )
            .child(
                // Una de las dos: van juntas y se ve cual esta puesta.
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(32.))
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .children(
                        [
                            ("Ver detalles (Ctrl+1)", glyph::DETAILS, ViewMode::Details),
                            ("Ver iconos (Ctrl+2)", glyph::GRID, ViewMode::Icons),
                        ]
                        .map(|(label, symbol, mode)| {
                            icon_button(label, symbol, true, theme)
                                .h(px(26.))
                                .aria_toggled((view == mode).into())
                                .when(view == mode, |b| {
                                    b.bg(theme.selected).text_color(theme.accent)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pane().update(cx, |p, cx| p.set_view(mode, cx))
                                }))
                        }),
                    ),
            )
            .child(
                icon_button("Mostrar ocultos (Ctrl+H)", glyph::HIDDEN, true, theme)
                    .aria_toggled(self.show_hidden.into())
                    .when(self.show_hidden, |b| {
                        b.bg(theme.selected).text_color(theme.accent)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_hidden(cx))),
            )
            .child(
                icon_button("Ajustes (Ctrl+,)", glyph::SETTINGS, true, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.show_settings(window, cx))),
            )
    }

    fn path_bar(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let bar = div()
            .id("ruta")
            .flex()
            .flex_1()
            .min_w_0()
            .h(px(32.))
            .items_center()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .bg(theme.background);
        if self.editing_path {
            return bar
                .border_color(theme.accent)
                .child(self.path_input.clone());
        }
        let crumbs = breadcrumbs(self.pane().read(cx).path());
        // Si no caben todas, se ven las ultimas: son las que importan.
        let bar_width = f32::from(window.viewport_size().width) - BESIDE_PATH;
        let mut room = (bar_width / CRUMB_LETTER).max(0.) as usize;
        let mut first = crumbs.len();
        while first > 0 {
            let width = crumbs[first - 1].0.chars().count() + 4;
            if width > room && first < crumbs.len() {
                break;
            }
            room = room.saturating_sub(width);
            first -= 1;
        }
        bar.px_1()
            .when(first > 0, |b| {
                b.child(div().px_1().text_color(theme.muted).child("…"))
            })
            .children(
                crumbs
                    .into_iter()
                    .enumerate()
                    .skip(first)
                    .map(|(i, (label, path))| {
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(i > 0, |d| {
                                d.child(icon(glyph::CHEVRON, px(8.)).text_color(theme.muted))
                            })
                            .child(
                                accessible(div().id(("tramo", i)), label.clone(), theme)
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_md()
                                    .hover(|s| s.bg(theme.hover))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.go_to(path.clone(), window, cx)
                                    })),
                            )
                    }),
            )
            .on_click(cx.listener(|this, _, window, cx| this.edit_path(window, cx)))
    }

    fn sidebar(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pane = self.pane().read(cx);
        let tags = Tags::global(cx).read(cx);
        let tags: Vec<(Tag, usize, bool)> = tags
            .list()
            .iter()
            .map(|t| (t.clone(), tags.count(t.id), pane.is_showing_tag(&t.name)))
            .collect();
        // Mirando una etiqueta no se esta en ninguna carpeta.
        let in_tag = tags.iter().any(|(_, _, shown)| *shown);
        let current = (!in_tag).then(|| pane.path().to_path_buf());
        let row = |id: SharedString, symbol, label: SharedString, path: PathBuf| {
            let open = path.clone();
            let tab = path.clone();
            accessible(div().id(id), label.clone(), theme)
                .flex()
                .relative()
                .items_center()
                .gap_2()
                .h(px(32.))
                .px_3()
                .rounded_md()
                .map(|r| mark_current(r, current.as_ref() == Some(&path), theme))
                .child(icon(symbol, px(15.)).w(px(20.)).text_color(theme.accent))
                .child(div().flex_1().truncate().child(label))
                .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.selected))
                .on_drop(cx.listener({
                    let folder = path.clone();
                    move |this, paths: &ExternalPaths, _, cx| {
                        if let Some(request) = drop_request(paths.paths(), folder.clone()) {
                            this.request(request, cx);
                        }
                    }
                }))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.go_to(open.clone(), window, cx)),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        this.add_tab(tab.clone(), false, false, window, cx)
                    }),
                )
        };
        let heading = |text: &'static str| {
            div()
                .flex()
                .items_center()
                .h(px(32.))
                .mt_2()
                .px_3()
                .text_size(px(12.))
                .text_color(theme.muted)
                .child(div().flex_1().child(text))
        };
        let places = self.places.iter().map(|place| {
            let (symbol, label) = match place.kind {
                PlaceKind::Home => (glyph::HOME, "Carpeta personal"),
                PlaceKind::Desktop => (glyph::DESKTOP, "Escritorio"),
                PlaceKind::Downloads => (glyph::DOWNLOADS, "Descargas"),
                PlaceKind::Documents => (glyph::DOCUMENTS, "Documentos"),
                PlaceKind::Pictures => (glyph::IMAGE, "Imágenes"),
                PlaceKind::Music => (glyph::AUDIO, "Música"),
                PlaceKind::Videos => (glyph::VIDEO, "Vídeos"),
            };
            row(label.into(), symbol, label.into(), place.path.clone())
        });
        let drives = self.drives.iter().map(|(drive, details)| {
            let letter = drive
                .root
                .display()
                .to_string()
                .trim_end_matches('\\')
                .to_owned();
            let symbol = match drive.kind {
                DriveKind::Fixed => glyph::DRIVE,
                DriveKind::Removable => glyph::USB,
                DriveKind::Network => glyph::NETWORK,
                DriveKind::Optical => glyph::DISC,
            };
            let label = match details {
                Some(d) if !d.label.is_empty() => format!("{} ({letter})", d.label),
                _ => format!("Disco ({letter})"),
            };
            let usage = details.as_ref().filter(|d| d.total > 0).map(|d| {
                let used = 1. - d.free as f32 / d.total as f32;
                div()
                    .pl(px(40.))
                    .pr_3()
                    .pb_2()
                    .child(
                        div().h(px(3.)).rounded_sm().bg(theme.border).child(
                            div()
                                .h_full()
                                .w(relative(used))
                                .rounded_sm()
                                .bg(if used > 0.9 {
                                    theme.danger
                                } else {
                                    theme.accent
                                }),
                        ),
                    )
                    .child(
                        div()
                            .pt(px(2.))
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(format!("{} libres", format_size(d.free))),
                    )
            });
            div()
                .child(row(letter.into(), symbol, label.into(), drive.root.clone()))
                .children(usage)
        });
        let tag_rows: Vec<_> = tags
            .iter()
            .map(|(tag, count, shown)| self.tag_row(tag, *count, *shown, theme, cx))
            .collect();
        div()
            .id("lateral")
            .w(SIDEBAR_WIDTH)
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .child(heading("Acceso rápido").mt_0())
            .children(places)
            .child(
                heading("Etiquetas").pr_1().child(
                    icon_button("Nueva etiqueta", glyph::ADD, true, theme)
                        .size(px(24.))
                        .text_size(px(12.))
                        .on_click(cx.listener(|this, _, window, cx| this.new_tag(&[], window, cx))),
                ),
            )
            .children(tag_rows)
            .child(heading("Este equipo"))
            .children(drives)
    }

    fn tag_row(
        &self,
        tag: &Tag,
        count: usize,
        shown: bool,
        theme: Theme,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let id = tag.id;
        let color = theme.tag(tag.color);
        if let Some((_, input, _)) = self.naming_tag.as_ref().filter(|(of, ..)| *of == id) {
            return div()
                .flex()
                .items_center()
                .gap_2()
                .h(px(32.))
                .px_3()
                .rounded_md()
                .bg(theme.background)
                .border_1()
                .border_color(theme.accent)
                .child(dot(color))
                .child(div().flex_1().min_w_0().child(input.clone()))
                .into_any_element();
        }
        let label = format!("{}, {}", tag.name, plural(count, "elemento", "elementos"));
        let number = theme::thousands(count);
        let group = SharedString::from(format!("etiqueta-{id}"));
        accessible(div().id(("etiqueta", id as usize)), label, theme)
            .group(group.clone())
            .flex()
            .relative()
            .items_center()
            .gap_2()
            .h(px(32.))
            .pl_3()
            .pr_1()
            .rounded_md()
            .map(|r| mark_current(r, shown, theme))
            .child(div().flex().w(px(20.)).justify_center().child(dot(color)))
            .child(div().flex_1().min_w_0().truncate().child(tag.name.clone()))
            .when(count > 0, |r| {
                let count = div().text_size(px(12.)).text_color(theme.muted);
                r.child(count.child(number))
            })
            .child(
                icon(glyph::MORE, px(12.))
                    .id(("opciones", id as usize))
                    .role(Role::Button)
                    .aria_label(format!("Opciones de {}", tag.name))
                    .tab_index(0)
                    .size(px(24.))
                    .rounded_md()
                    .opacity(0.)
                    .group_hover(group, |s| s.opacity(1.))
                    .focus_visible(|s| s.opacity(1.))
                    .hover(|s| s.bg(theme.pressed))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_tag_options(id, event.position(), window, cx)
                        }),
                    ),
            )
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.selected))
            .on_drop(cx.listener(move |_, paths: &ExternalPaths, _, cx| {
                Tags::global(cx).update(cx, |tags, cx| tags.set(paths.paths(), id, true, cx))
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.show_tag(id, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, event: &gpui::MouseDownEvent, window, cx| {
                    // Al terminar el clic: si no, la fila le quitaria el foco al menu.
                    let at = event.position;
                    cx.defer_in(window, move |this, window, cx| {
                        this.open_tag_options(id, at, window, cx)
                    })
                }),
            )
            .into_any_element()
    }

    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        for tab in &self.tabs {
            tab.pane
                .update(cx, |pane, cx| pane.set_show_hidden(self.show_hidden, cx));
        }
        let show = self.show_hidden;
        Settings::global(cx).update(cx, |settings, cx| {
            settings.change(|p| p.show_hidden = show, cx)
        });
        cx.notify();
    }
}

/// Resalta donde se esta, tambien con una marca para no depender del color de fondo.
fn mark_current(
    row: gpui::Stateful<gpui::Div>,
    current: bool,
    theme: Theme,
) -> gpui::Stateful<gpui::Div> {
    if !current {
        return row
            .hover(|s| s.bg(theme.hover))
            .active(|s| s.bg(theme.pressed));
    }
    row.aria_selected(true).bg(theme.selected).child(
        div()
            .absolute()
            .left_0()
            .top(px(8.))
            .w(px(3.))
            .h(px(16.))
            .rounded_full()
            .bg(theme.accent),
    )
}

/// Todas las etiquetas, y si las tienen todos estos archivos.
fn tags_on(paths: &[PathBuf], cx: &App) -> Vec<(Tag, bool)> {
    let tags = Tags::global(cx).read(cx);
    let list = tags.list().iter();
    list.map(|t| (t.clone(), tags.all_have(paths, t.id)))
        .collect()
}

/// Interpreta lo escrito en la barra de ruta: comillas, `%VARIABLES%`, `D:` y rutas relativas.
fn parse_path(text: &str, current: &Path) -> Option<PathBuf> {
    let text = text.trim().trim_matches('"').trim();
    if text.is_empty() {
        return None;
    }
    let mut expanded = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        expanded.push_str(before);
        match after
            .split_once('%')
            .and_then(|(name, tail)| Some((std::env::var(name).ok()?, tail)))
        {
            Some((value, tail)) => {
                expanded.push_str(&value);
                rest = tail;
            }
            None => {
                expanded.push('%');
                rest = after;
            }
        }
    }
    expanded.push_str(rest);
    // `D:` a secas significaria "la carpeta actual de D:".
    if expanded.len() == 2 && expanded.ends_with(':') {
        expanded.push('\\');
    }
    let path = current.join(expanded.replace('/', "\\"));
    std::path::absolute(path).ok()
}

/// Tramos de la ruta con la carpeta a la que lleva cada uno.
fn breadcrumbs(path: &Path) -> Vec<(SharedString, PathBuf)> {
    let mut out: Vec<(SharedString, PathBuf)> = Vec::new();
    let mut so_far = PathBuf::new();
    for component in path.components() {
        so_far.push(component);
        match component {
            Component::Prefix(prefix) => {
                let text = prefix.as_os_str().to_string_lossy();
                out.push((
                    text.trim_start_matches(r"\\?\").to_owned().into(),
                    PathBuf::new(),
                ));
            }
            Component::RootDir => {
                if let Some(last) = out.last_mut() {
                    last.1 = so_far.clone();
                }
            }
            other => out.push((
                other.as_os_str().to_string_lossy().into_owned().into(),
                so_far.clone(),
            )),
        }
    }
    out
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let title = self.pane().read(cx).title();
        window.set_window_title(&title);
        let on_pane = |action: fn(&mut Pane, &mut Context<Pane>)| {
            move |this: &mut Self, cx: &mut Context<Self>| this.pane().update(cx, action)
        };
        let (back, forward) = (on_pane(Pane::go_back), on_pane(Pane::go_forward));
        let (up, refresh) = (on_pane(Pane::go_up), on_pane(Pane::refresh));
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.panel)
            .text_color(theme.text)
            .text_size(px(13.))
            .font_family("Segoe UI")
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.new_tab(window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| {
                    this.close_tab(this.active, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.cycle(this.tabs.len() - 1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &EditPath, window, cx| this.edit_path(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.toggle_hidden(cx)))
            .on_action(cx.listener(move |this, _: &GoBack, _, cx| back(this, cx)))
            .on_action(cx.listener(move |this, _: &GoForward, _, cx| forward(this, cx)))
            .on_action(cx.listener(move |this, _: &GoUp, _, cx| up(this, cx)))
            .on_action(cx.listener(move |this, _: &Refresh, _, cx| refresh(this, cx)))
            .on_action(cx.listener(|this, _: &NewFolder, _, cx| {
                this.pane().update(cx, |pane, cx| pane.new_folder(cx))
            }))
            .on_action(cx.listener(|this, _: &ReopenTab, window, cx| this.reopen_tab(window, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| {
                let tabs = vec![this.pane().read(cx).path().to_path_buf()];
                let opening = Opening {
                    tabs,
                    ..Default::default()
                };
                cx.defer(|cx| windows_list::open(opening, cx));
            }))
            .on_action(
                cx.listener(|this, _: &SwitchRegion, window, cx| this.switch_region(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleDetails, window, cx| this.toggle_details(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(cx)))
            .on_action(
                cx.listener(|this, _: &ShowSettings, window, cx| this.show_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusFilter, window, cx| {
                    this.start_search(None, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &SearchSubfolders, window, cx| {
                this.start_search(Some(Scope::Subfolders), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SearchEverywhere, window, cx| {
                this.start_search(Some(Scope::Everywhere), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &FocusNext, window, cx| this.move_focus(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusPrevious, window, cx| {
                    this.move_focus(false, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ViewDetails, _, cx| {
                this.pane()
                    .update(cx, |p, cx| p.set_view(ViewMode::Details, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ViewIcons, _, cx| {
                this.pane()
                    .update(cx, |p, cx| p.set_view(ViewMode::Icons, cx));
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(move |this, _, _, cx| back(this, cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(move |this, _, _, cx| forward(this, cx)),
            )
            .child(wake_mouse_on_file_drag())
            .child(self.title_bar(theme, window, cx))
            .child(self.toolbar(theme, window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(theme, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            // El contenido es una tarjeta sobre el fondo de los paneles.
                            .rounded_tl_lg()
                            .border_l_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .bg(theme.background)
                            .child(self.command_bar(theme, window, cx))
                            .child(div().flex_1().min_h_0().child(self.pane().clone())),
                    ),
            )
            .child(self.operations.clone())
            .children(self.menu.as_ref().map(|(view, _)| view.clone()))
            .children(self.settings.as_ref().map(|(view, _)| view.clone()))
            .children(self.dialog(theme, cx))
    }
}

#[cfg(test)]
mod tests;
