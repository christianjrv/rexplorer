//! Menu contextual propio: lo nuestro sale al instante y lo de otros programas al llegar.

use std::time::Duration;

use gpui::{
    App, Bounds, Context, EventEmitter, FocusHandle, Focusable, Hsla, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, PlatformInput, Point, Render, RenderImage,
    ScrollHandle, SharedString, Size, Task, Window, actions, div, img, point, prelude::*, px, size,
};
use rx_ipc::MenuItem;
use std::sync::Arc;

use crate::settings::Column;
use crate::shell::to_render;
use crate::tags::Tag;
use crate::theme::{TAG_COLORS, Theme, dot, glyph, icon};

const ROW: Pixels = px(30.);
const SEPARATOR: Pixels = px(9.);
const WIDTH: Pixels = px(300.);
const PADDING: Pixels = px(5.);
const MORE: Pixels = px(18.);
const MARGIN: Pixels = px(6.);
/// Sitio que se guarda para las opciones ajenas: al llegar no deben mover las que ya se ven.
const RESERVED: Pixels = px(240.);
/// Cruzar otra opcion camino del submenu no debe cerrarlo.
const HOVER_DELAY: Duration = Duration::from_millis(250);

actions!(
    context_menu,
    [MenuUp, MenuDown, MenuInto, MenuBack, MenuAccept, MenuClose]
);

pub fn bind_keys(cx: &mut App) {
    let menu = Some("ContextMenu");
    cx.bind_keys([
        KeyBinding::new("up", MenuUp, menu),
        KeyBinding::new("down", MenuDown, menu),
        KeyBinding::new("right", MenuInto, menu),
        KeyBinding::new("left", MenuBack, menu),
        KeyBinding::new("enter", MenuAccept, menu),
        KeyBinding::new("escape", MenuClose, menu),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    Open,
    OpenInNewTab,
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    DeleteForever,
    NewFolder,
    NewFile,
    Undo,
    Refresh,
    Properties,
    OpenLocation,
    /// Mostrar u ocultar una columna; `shown` es como esta ahora.
    Column {
        column: Column,
        shown: bool,
    },
    /// Poner o quitar una etiqueta; `on` es si la tienen ahora.
    Tag {
        id: u32,
        on: bool,
    },
    NewTag,
    RenameTag(u32),
    RecolorTag {
        id: u32,
        color: usize,
    },
    DeleteTag(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Own(Own),
    Shell(u32),
}

pub enum MenuEvent {
    Chosen(Choice),
    Closed,
}

#[derive(Clone)]
enum RowIcon {
    None,
    Glyph(&'static str),
    Dot(Hsla),
    Image(Arc<RenderImage>),
}

#[derive(Clone)]
struct Row {
    label: SharedString,
    icon: RowIcon,
    shortcut: &'static str,
    choice: Option<Choice>,
    enabled: bool,
    checked: bool,
    children: Vec<Row>,
}

impl Row {
    fn is_separator(&self) -> bool {
        self.label.is_empty()
    }

    fn selectable(&self) -> bool {
        self.enabled && !self.is_separator()
    }

    fn height(&self) -> Pixels {
        if self.is_separator() { SEPARATOR } else { ROW }
    }

    fn separator() -> Self {
        Self::note("")
    }

    /// Texto informativo: no se puede elegir.
    fn note(text: impl Into<SharedString>) -> Self {
        Self {
            label: text.into(),
            icon: RowIcon::None,
            shortcut: "",
            choice: None,
            enabled: false,
            checked: false,
            children: Vec::new(),
        }
    }

    fn own(own: Own, enabled: bool) -> Self {
        let (label, symbol, shortcut) = match own {
            Own::Open => ("Abrir", glyph::OPEN, "Entrar"),
            Own::OpenInNewTab => ("Abrir en pestaña nueva", glyph::ADD, ""),
            Own::Cut => ("Cortar", glyph::CUT, "Ctrl+X"),
            Own::Copy => ("Copiar", glyph::COPY, "Ctrl+C"),
            Own::Paste => ("Pegar", glyph::PASTE, "Ctrl+V"),
            Own::Rename => ("Cambiar nombre", glyph::RENAME, "F2"),
            Own::Delete => ("Eliminar", glyph::DELETE, "Supr"),
            Own::DeleteForever => ("Borrar para siempre", glyph::DELETE, "Mayús+Supr"),
            Own::NewFolder => ("Nueva carpeta", glyph::NEW_FOLDER, "Ctrl+Mayús+N"),
            Own::NewFile => ("Nuevo archivo", glyph::NEW_FILE, ""),
            Own::Undo => ("Deshacer", glyph::UNDO, "Ctrl+Z"),
            Own::Refresh => ("Actualizar", glyph::REFRESH, "F5"),
            Own::Properties => ("Propiedades", glyph::PROPERTIES, ""),
            Own::OpenLocation => ("Abrir ubicación del archivo", glyph::FOLDER, "Ctrl+Entrar"),
            Own::Column { column, shown } => {
                (column.label(), if shown { glyph::CHECK } else { "" }, "")
            }
            Own::NewTag => ("Nueva etiqueta…", glyph::ADD, ""),
            Own::RenameTag(_) => ("Cambiar nombre", glyph::RENAME, ""),
            Own::DeleteTag(_) => ("Eliminar etiqueta", glyph::DELETE, ""),
            // Su nombre depende de cada una: ver `Row::dot`.
            Own::Tag { .. } | Own::RecolorTag { .. } => ("", "", ""),
        };
        Self {
            icon: RowIcon::Glyph(symbol),
            shortcut,
            choice: Some(Choice::Own(own)),
            enabled,
            ..Self::note(label)
        }
    }

    fn dot(label: impl Into<SharedString>, color: Hsla, checked: bool, own: Own) -> Self {
        Self {
            icon: RowIcon::Dot(color),
            choice: Some(Choice::Own(own)),
            enabled: true,
            checked,
            ..Self::note(label)
        }
    }

    fn submenu(label: &'static str, symbol: &'static str, children: Vec<Row>) -> Self {
        Self {
            icon: RowIcon::Glyph(symbol),
            enabled: true,
            children,
            ..Self::note(label)
        }
    }

    fn foreign(item: MenuItem) -> Self {
        if item.separator {
            return Self::separator();
        }
        Self {
            icon: item
                .icon
                .and_then(to_render)
                .map_or(RowIcon::None, RowIcon::Image),
            choice: item.id.map(Choice::Shell),
            enabled: item.enabled,
            checked: item.checked,
            children: item.children.into_iter().map(Self::foreign).collect(),
            ..Self::note(item.label)
        }
    }
}

/// Lo que ya ofrecemos nosotros sobra en la lista de los demas.
fn is_ours(item: &MenuItem) -> bool {
    const VERBS: [&str; 16] = [
        "open",
        "explore",
        "opennewwindow",
        "opennewtab",
        "opennewprocess",
        "cut",
        "copy",
        "paste",
        "delete",
        "rename",
        "properties",
        "undo",
        "redo",
        "refresh",
        "view",
        "arrange",
    ];
    item.verb.as_deref().is_some_and(|v| VERBS.contains(&v))
}

/// Quita los separadores que quedan sueltos al filtrar.
fn tidy(rows: Vec<Row>) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for row in rows {
        if !row.is_separator() || out.last().is_some_and(|last| !last.is_separator()) {
            out.push(row);
        }
    }
    if out.last().is_some_and(Row::is_separator) {
        out.pop();
    }
    out
}

pub struct ContextMenu {
    rows: Vec<Row>,
    /// Hasta aqui, lo propio.
    own: usize,
    /// El menu en `rexplorer-shell`, si se pidio.
    pub menu: Option<u64>,
    /// Fila resaltada en cada nivel; la que tiene hijos muestra el nivel siguiente.
    cursor: Vec<usize>,
    origin: Point<Pixels>,
    scrolls: Vec<ScrollHandle>,
    focus: FocusHandle,
    _hover: Task<()>,
}

impl EventEmitter<MenuEvent> for ContextMenu {}

impl Focusable for ContextMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ContextMenu {
    /// `None` en `own` es un separador.
    pub fn new(
        own: &[Option<(Own, bool)>],
        menu: Option<u64>,
        at: Point<Pixels>,
        window: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut rows: Vec<Row> = own
            .iter()
            .map(|row| row.map_or_else(Row::separator, |(own, on)| Row::own(own, on)))
            .collect();
        let own = rows.len();
        if menu.is_some() {
            rows.push(Row::separator());
            rows.push(Row::note("Cargando opciones de otros programas…"));
        }
        let expected = content_height(&rows[..own]) + RESERVED;
        let lowest = (window.height - expected - MARGIN).max(MARGIN);
        let rightmost = (window.width - WIDTH - MARGIN).max(px(0.));
        Self {
            rows,
            own,
            menu,
            cursor: Vec::new(),
            origin: point(at.x.min(rightmost), at.y.min(lowest)),
            scrolls: vec![ScrollHandle::new()],
            focus: cx.focus_handle(),
            _hover: Task::ready(()),
        }
    }

    fn only(
        rows: Vec<Row>,
        at: Point<Pixels>,
        window: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut menu = Self::new(&[], None, at, window, cx);
        menu.own = rows.len();
        menu.rows = rows;
        menu
    }

    fn tag_rows(tags: &[(Tag, bool)], theme: Theme) -> Vec<Row> {
        let mut rows: Vec<Row> = tags
            .iter()
            .map(|(tag, on)| {
                let own = Own::Tag {
                    id: tag.id,
                    on: *on,
                };
                Row::dot(tag.name.clone(), theme.tag(tag.color), *on, own)
            })
            .collect();
        if !rows.is_empty() {
            rows.push(Row::separator());
        }
        rows.push(Row::own(Own::NewTag, true));
        rows
    }

    /// Añade el submenu de etiquetas antes de las propiedades.
    pub fn with_tags(mut self, tags: &[(Tag, bool)], theme: Theme) -> Self {
        let submenu = Row::submenu("Etiquetas", glyph::TAG, Self::tag_rows(tags, theme));
        let at = self.own.saturating_sub(2);
        self.rows.splice(at..at, [Row::separator(), submenu]);
        self.own += 2;
        self
    }

    /// Solo las etiquetas, para el boton de la barra.
    pub fn tags(
        tags: &[(Tag, bool)],
        theme: Theme,
        at: Point<Pixels>,
        window: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::only(Self::tag_rows(tags, theme), at, window, cx)
    }

    /// Lo que se puede hacer con una etiqueta.
    pub fn tag_options(
        tag: &Tag,
        theme: Theme,
        at: Point<Pixels>,
        window: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Self {
        let id = tag.id;
        let colors = TAG_COLORS.iter().enumerate().map(|(color, (name, ..))| {
            let own = Own::RecolorTag { id, color };
            Row::dot(*name, theme.tag(color), color == tag.color, own)
        });
        let rows = vec![
            Row::own(Own::RenameTag(id), true),
            Row::submenu("Color", glyph::TAG, colors.collect()),
            Row::separator(),
            Row::own(Own::DeleteTag(id), true),
        ];
        Self::only(rows, at, window, cx)
    }

    /// Llegaron las opciones de los demas.
    pub fn set_foreign(
        &mut self,
        items: Vec<MenuItem>,
        skipped: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let items = items.into_iter().filter(|i| !is_ours(i)).map(Row::foreign);
        let mut foreign = tidy(items.collect());
        if let Some(name) = skipped {
            foreign.insert(0, Row::separator());
            foreign.insert(0, Row::note(format!("Se omitió «{name}»: no responde")));
        }
        self.replace_foreign(foreign, cx);
    }

    pub fn set_foreign_failed(&mut self, reason: String, cx: &mut Context<Self>) {
        self.replace_foreign(vec![Row::note(reason)], cx);
    }

    fn replace_foreign(&mut self, foreign: Vec<Row>, cx: &mut Context<Self>) {
        self.rows.truncate(self.own);
        if !foreign.is_empty() {
            self.rows.push(Row::separator());
            self.rows.extend(foreign);
        }
        if self.cursor.first().is_some_and(|&row| row >= self.own) {
            self.cursor.clear();
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn labels(&self) -> Vec<String> {
        self.rows.iter().map(|r| r.label.to_string()).collect()
    }

    /// Centro de una fila del primer nivel.
    #[cfg(test)]
    pub fn position_of(&self, label: &str) -> Point<Pixels> {
        let row = self.rows.iter().position(|r| r.label == label).unwrap();
        let y = content_height(&self.rows[..row]) - PADDING + ROW / 2.;
        self.origin + point(px(60.), y)
    }

    /// Filas del nivel `level`, siguiendo lo resaltado en los anteriores.
    fn rows_at(&self, level: usize) -> &[Row] {
        let path = self.cursor.get(..level).unwrap_or_default();
        path.iter().fold(&self.rows, |rows, &row| {
            rows.get(row).map_or(&rows[..0], |r| &r.children[..])
        })
    }

    /// Niveles a la vista.
    fn levels(&self) -> usize {
        let deepest = self.cursor.len();
        deepest + usize::from(deepest == 0 || !self.rows_at(deepest).is_empty())
    }

    fn highlight(&mut self, level: usize, row: Option<usize>, cx: &mut Context<Self>) {
        self.cursor.truncate(level);
        self.cursor.extend(row);
        self.scrolls.truncate(level + 1);
        self._hover = Task::ready(());
        cx.notify();
    }

    fn on_hover(&mut self, level: usize, row: usize, cx: &mut Context<Self>) {
        if self.cursor.get(level) == Some(&row) {
            // De vuelta en su sitio: se cancela el cambio que estuviera en espera.
            self._hover = Task::ready(());
            return;
        }
        let row = self.rows_at(level)[row].selectable().then_some(row);
        if self.levels() <= level + 1 {
            return self.highlight(level, row, cx);
        }
        self._hover = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                // Quien espera es esta misma tarea: no debe cancelarse a si misma.
                let waiting = std::mem::replace(&mut this._hover, Task::ready(()));
                waiting.detach();
                this.highlight(level, row, cx)
            });
        });
    }

    /// Nivel que maneja el teclado.
    fn active_level(&self) -> usize {
        self.cursor.len().saturating_sub(1)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let level = self.active_level();
        let rows = self.rows_at(level);
        let count = rows.len();
        let start = match (self.cursor.get(level), forward) {
            (Some(&row), _) => row,
            (None, true) => count - 1,
            (None, false) => 0,
        };
        let next = (1..=count)
            .map(|i| (start + if forward { i } else { count - i }) % count)
            .find(|&row| rows[row].selectable());
        self.highlight(level, next, cx);
        if let (Some(row), Some(scroll)) = (next, self.scrolls.get(level)) {
            scroll.scroll_to_item(row);
        }
    }

    fn enter_submenu(&mut self, cx: &mut Context<Self>) {
        let level = self.cursor.len();
        if level > 0 {
            let first = self.rows_at(level).iter().position(Row::selectable);
            if first.is_some() {
                self.highlight(level, first, cx);
            }
        }
    }

    fn leave_submenu(&mut self, cx: &mut Context<Self>) {
        if self.cursor.len() > 1 {
            self.cursor.pop();
            cx.notify();
        }
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let level = self.active_level();
        let Some(row) = self.cursor.last().and_then(|&r| self.rows_at(level).get(r)) else {
            return;
        };
        match row.choice {
            Some(choice) if row.selectable() => cx.emit(MenuEvent::Chosen(choice)),
            _ => self.enter_submenu(cx),
        }
    }

    fn click(&mut self, level: usize, row: usize, cx: &mut Context<Self>) {
        if self.rows_at(level)[row].selectable() {
            self.highlight(level, Some(row), cx);
            // Pulsar algo con submenu solo lo despliega.
            if self.rows_at(level)[row].choice.is_some() {
                self.accept(cx);
            }
        }
    }

    /// Donde va cada panel. Todo tiene altura fija, asi que no hace falta medir.
    fn panels(&self, window: Size<Pixels>) -> Vec<Bounds<Pixels>> {
        let mut panels: Vec<Bounds<Pixels>> = Vec::new();
        for level in 0..self.levels() {
            let content = content_height(self.rows_at(level));
            let origin = match panels.last() {
                None => self.origin,
                Some(parent) => {
                    let row = self.cursor[level - 1];
                    let above = content_height(&self.rows_at(level - 1)[..row]) - PADDING * 2.;
                    let scrolled = self.scrolls.get(level - 1).map_or(px(0.), |s| s.offset().y);
                    let right = parent.right() - px(3.);
                    let x = if right + WIDTH + MARGIN <= window.width {
                        right
                    } else {
                        (parent.left() - WIDTH + px(3.)).max(px(0.))
                    };
                    let lowest = (window.height - content - MARGIN).max(MARGIN);
                    point(x, (parent.top() + above + scrolled).min(lowest))
                }
            };
            let height = content.min(window.height - origin.y - MARGIN);
            panels.push(Bounds::new(origin, size(WIDTH, height)));
        }
        panels
    }

    fn panel(
        &self,
        level: usize,
        bounds: Bounds<Pixels>,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let highlighted = self.cursor.get(level).copied();
        let rows = self.rows_at(level).iter().enumerate().map(|(index, row)| {
            if row.is_separator() {
                return div()
                    .flex_none()
                    .h(SEPARATOR)
                    .py(px(4.))
                    .child(div().h(px(1.)).bg(theme.border))
                    .into_any_element();
            }
            let picture = match &row.icon {
                RowIcon::Glyph(symbol) => icon(symbol, px(14.)),
                RowIcon::Dot(color) => div().child(dot(*color)),
                RowIcon::Image(image) => div().child(
                    img(image.clone())
                        .size(px(16.))
                        .object_fit(gpui::ObjectFit::Contain),
                ),
                RowIcon::None if row.checked => icon(glyph::CHECK, px(12.)),
                RowIcon::None => div(),
            };
            div()
                .id(index)
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .h(ROW)
                .px_2()
                .rounded_md()
                .when(highlighted == Some(index), |r| r.bg(theme.hover))
                .when(!row.enabled, |r| r.text_color(theme.muted))
                .child(
                    picture
                        .w(px(18.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center(),
                )
                .child(div().flex_1().truncate().child(row.label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child(row.shortcut),
                )
                .when(row.checked && !matches!(row.icon, RowIcon::None), |r| {
                    r.child(icon(glyph::CHECK, px(12.)).text_color(theme.accent))
                })
                .when(!row.children.is_empty(), |r| {
                    r.child(icon(glyph::CHEVRON, px(9.)).text_color(theme.muted))
                })
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.on_hover(level, index, cx)
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.click(level, index, cx)))
                .into_any_element()
        });
        let rows: Vec<_> = rows.collect();
        let content = content_height(self.rows_at(level));
        let overflows = content - bounds.size.height > px(1.);
        let scrolled = self.scrolls.get(level).map_or(px(0.), |s| -s.offset().y);
        let more = overflows && content - bounds.size.height + MORE - scrolled > PADDING + px(1.);
        let list = div()
            .id(("menu", level))
            .flex_1()
            .min_h_0()
            .p(PADDING)
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .when_some(self.scrolls.get(level), |d, s| d.track_scroll(s))
            .children(rows);
        div()
            .occlude()
            .absolute()
            .left(bounds.left())
            .top(bounds.top())
            .w(bounds.size.width)
            .h(bounds.size.height)
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .shadow_lg()
            // Los clics no llegan al fondo, que cerraria el menu.
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(list)
            // Franja que avisa de que hay mas abajo.
            .when(overflows, |d| {
                d.child(
                    icon(glyph::SORT_DOWN, px(9.))
                        .h(MORE)
                        .text_color(theme.muted)
                        .when(!more, |i| i.opacity(0.)),
                )
            })
    }
}

/// Alto de un panel con estas filas.
fn content_height(rows: &[Row]) -> Pixels {
    rows.iter()
        .fold(PADDING * 2. + px(2.), |sum, row| sum + row.height())
}

impl Render for ContextMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let bounds = self.panels(window.viewport_size());
        self.scrolls.resize_with(bounds.len(), ScrollHandle::new);
        let panels: Vec<_> = bounds
            .into_iter()
            .enumerate()
            .map(|(level, bounds)| self.panel(level, bounds, theme, cx))
            .collect();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .key_context("ContextMenu")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &MenuUp, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &MenuDown, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &MenuInto, _, cx| this.enter_submenu(cx)))
            .on_action(cx.listener(|this, _: &MenuBack, _, cx| this.leave_submenu(cx)))
            .on_action(cx.listener(|this, _: &MenuAccept, _, cx| this.accept(cx)))
            .on_action(cx.listener(|_, _: &MenuClose, _, cx| cx.emit(MenuEvent::Closed)))
            .on_any_mouse_down(cx.listener(|_, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                cx.emit(MenuEvent::Closed);
                // Otro clic derecho abre el menu de lo que haya debajo, como en Windows.
                if event.button == MouseButton::Right {
                    let event = event.clone();
                    window.on_next_frame(move |window, cx| {
                        window.dispatch_event(PlatformInput::MouseDown(event), cx);
                    });
                }
            }))
            .children(panels)
    }
}
