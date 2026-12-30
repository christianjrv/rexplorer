use std::sync::Mutex;

use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};

use crate::settings::ThemeChoice;
use crate::tags::Tag;
use gpui::{
    BoxShadow, Context, Div, Hsla, Pixels, Point, Render, Role, SharedString, Window,
    WindowAppearance, div, prelude::*, px, rgb,
};

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub background: Hsla,
    pub panel: Hsla,
    pub title: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub selected: Hsla,
    pub accent: Hsla,
    pub folder: Hsla,
    pub danger: Hsla,
}

static CHOICE: Mutex<ThemeChoice> = Mutex::new(ThemeChoice::System);
static HIGH_CONTRAST: Mutex<Option<Theme>> = Mutex::new(None);

pub fn set_choice(choice: ThemeChoice) {
    *CHOICE.lock().unwrap() = choice;
}

/// Consulta si Windows esta en contraste alto. Devuelve si cambio algo.
pub fn read_high_contrast() -> bool {
    let mut state = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `state` es la estructura que rellena esta consulta.
    let on = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            state.cbSize,
            Some((&raw mut state).cast()),
            Default::default(),
        )
    }
    .is_ok()
        && state.dwFlags.contains(HCF_HIGHCONTRASTON);
    let theme = on.then(|| {
        let color = |index| -> Hsla {
            // SAFETY: consulta sin punteros. El color viene como 0x00BBGGRR.
            let c = unsafe { GetSysColor(index) };
            rgb((c & 0xFF) << 16 | c & 0xFF00 | c >> 16 & 0xFF).into()
        };
        let (background, text) = (color(COLOR_WINDOW), color(COLOR_WINDOWTEXT));
        let highlight = color(COLOR_HIGHLIGHT);
        Theme {
            dark: background.l < 0.5,
            background,
            panel: background,
            title: background,
            border: text,
            text,
            muted: text,
            hover: background.blend(highlight.opacity(0.25)),
            pressed: background.blend(highlight.opacity(0.4)),
            selected: background.blend(highlight.opacity(0.5)),
            accent: highlight,
            folder: text,
            danger: text,
        }
    });
    let mut current = HIGH_CONTRAST.lock().unwrap();
    let changed = current.is_some() != theme.is_some()
        || current.is_some_and(|a| theme.is_some_and(|b| a.background != b.background));
    *current = theme;
    changed
}

impl Theme {
    pub fn of(window: &Window) -> Self {
        if let Some(theme) = *HIGH_CONTRAST.lock().unwrap() {
            return theme;
        }
        let dark = match *CHOICE.lock().unwrap() {
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
            ThemeChoice::System => matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };
        #[cfg(feature = "guion")]
        let dark = dark && !crate::script::LIGHT.load(std::sync::atomic::Ordering::Relaxed);
        Self::palette(dark)
    }

    /// Tres superficies de menos a mas protagonismo: titulo, paneles y contenido.
    fn palette(dark: bool) -> Self {
        let c = |light: u32, night: u32| rgb(if dark { night } else { light }).into();
        Self {
            dark,
            background: c(0xffffff, 0x1c1d21),
            panel: c(0xf5f7fa, 0x24262b),
            title: c(0xe4e9f0, 0x16171a),
            border: c(0xdde2e9, 0x373a41),
            text: c(0x1b1c20, 0xf3f4f6),
            muted: c(0x565d68, 0xaeb4be),
            hover: c(0xebeff4, 0x2e3138),
            pressed: c(0xdfe5ec, 0x3a3e47),
            selected: c(0xd6e8f9, 0x2b455c),
            accent: c(0x0067c0, 0x4cc2ff),
            folder: c(0xd9a520, 0xf2c94c),
            danger: c(0xc42b1c, 0xff99a4),
        }
    }

    /// Color de una etiqueta. Siempre acompaña a su nombre: solo con el color no basta.
    pub fn tag(&self, color: usize) -> Hsla {
        let (_, light, night) = TAG_COLORS[color % TAG_COLORS.len()];
        rgb(if self.dark { night } else { light }).into()
    }
}

/// Nombre, y tono para fondos claros y oscuros.
pub const TAG_COLORS: [(&str, u32, u32); 8] = [
    ("Rojo", 0xc93434, 0xff7b7b),
    ("Naranja", 0xb85c00, 0xffa24d),
    ("Amarillo", 0x8f6f00, 0xf0cb4a),
    ("Verde", 0x2a7d3f, 0x6cd287),
    ("Turquesa", 0x007a80, 0x4fd1d1),
    ("Azul", 0x1f66c7, 0x7ab4ff),
    ("Morado", 0x7a46c2, 0xc29bff),
    ("Gris", 0x5b626d, 0xb4bac4),
];

/// Simbolos de la fuente de iconos incluida en Windows 11.
pub mod glyph {
    pub const BACK: &str = "\u{E72B}";
    pub const FORWARD: &str = "\u{E72A}";
    pub const UP: &str = "\u{E74A}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const ADD: &str = "\u{E710}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const CHEVRON: &str = "\u{E76C}";
    pub const SORT_UP: &str = "\u{E70E}";
    pub const SORT_DOWN: &str = "\u{E70D}";
    pub const DETAILS: &str = "\u{E8FD}";
    pub const GRID: &str = "\u{E80A}";
    pub const FOLDER: &str = "\u{E8D5}";
    pub const FILE: &str = "\u{E7C3}";
    pub const IMAGE: &str = "\u{EB9F}";
    pub const VIDEO: &str = "\u{E8B2}";
    pub const AUDIO: &str = "\u{E8D6}";
    pub const ARCHIVE: &str = "\u{F012}";
    pub const APP: &str = "\u{E756}";
    pub const HOME: &str = "\u{E80F}";
    pub const DESKTOP: &str = "\u{E8FC}";
    pub const DOWNLOADS: &str = "\u{E896}";
    pub const DOCUMENTS: &str = "\u{E8A5}";
    pub const DRIVE: &str = "\u{EDA2}";
    pub const USB: &str = "\u{E88E}";
    pub const NETWORK: &str = "\u{E968}";
    pub const DISC: &str = "\u{E958}";
    pub const CUT: &str = "\u{E8C6}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PASTE: &str = "\u{E77F}";
    pub const RENAME: &str = "\u{E8AC}";
    pub const DELETE: &str = "\u{E74D}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const NEW_FOLDER: &str = "\u{E8F4}";
    pub const NEW_FILE: &str = "\u{E7C3}";
    pub const PAUSE: &str = "\u{E769}";
    pub const PLAY: &str = "\u{E768}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const OPEN: &str = "\u{E8E5}";
    pub const PROPERTIES: &str = "\u{E946}";
    pub const CHECK: &str = "\u{E73E}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const SEARCH: &str = "\u{E721}";
    pub const TAG: &str = "\u{E8EC}";
    pub const MORE: &str = "\u{E712}";
    pub const DETAILS_PANE: &str = "\u{E8A0}";
    pub const FOLDER_OPEN: &str = "\u{E838}";
    pub const HIDDEN: &str = "\u{E7B3}";
}

pub fn icon(symbol: &'static str, size: Pixels) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .font_family("Segoe Fluent Icons")
        .text_size(size)
        .child(symbol)
}

/// Se puede alcanzar con el tabulador, se activa con Intro o Espacio y se anuncia como boton.
pub fn accessible(
    element: gpui::Stateful<Div>,
    label: impl Into<SharedString>,
    theme: Theme,
) -> gpui::Stateful<Div> {
    element
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .focus_visible(move |s| s.shadow(focus_ring(theme)))
}

/// Contorno del elemento con el foco. Una sombra no mueve lo que hay alrededor.
fn focus_ring(theme: Theme) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme.accent,
        offset: Point::default(),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: false,
    }]
}

pub struct Tooltip(pub SharedString);

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .text_color(theme.text)
            .shadow_md()
            .text_size(px(12.))
            .font_family("Segoe UI")
            .child(self.0.clone())
    }
}

/// Boton cuadrado con un simbolo. Desactivado, no reacciona al raton.
pub fn icon_button(
    label: &'static str,
    symbol: &'static str,
    enabled: bool,
    theme: Theme,
) -> gpui::Stateful<Div> {
    accessible(icon(symbol, px(14.)).id(label), label, theme)
        .tooltip(move |_, cx| cx.new(|_| Tooltip(label.into())).into())
        .size(px(32.))
        .rounded_md()
        .text_color(if enabled {
            theme.text
        } else {
            theme.muted.opacity(0.4)
        })
        .when(enabled, |b| {
            b.hover(|s| s.bg(theme.hover))
                .active(|s| s.bg(theme.pressed))
        })
}

/// Punto del color de una etiqueta.
pub fn dot(color: Hsla) -> Div {
    div().size(px(9.)).flex_none().rounded_full().bg(color)
}

/// Etiqueta con su nombre. Nunca ocupa dos lineas; si no cabe, se recorta.
pub fn chip(tag: &Tag, theme: Theme) -> Div {
    let color = theme.tag(tag.color);
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .h(px(20.))
        .max_w(px(150.))
        .px_2()
        .rounded_full()
        .bg(color.opacity(0.16))
        .text_size(px(12.))
        .text_color(theme.text)
        .child(dot(color))
        .child(div().min_w_0().truncate().child(tag.name.clone()))
}

/// Celda de una linea. Sin ancho, ocupa el espacio libre.
pub fn cell(width: Option<f32>) -> Div {
    let cell = div()
        .px_2()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis();
    match width {
        Some(width) => cell.w(px(width)).flex_none(),
        None => cell.flex_1().min_w_0(),
    }
}

pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

pub fn plural(n: usize, one: &str, many: &str) -> SharedString {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", thousands(n))
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Rgba;

    fn luminance(color: Hsla) -> f32 {
        let c = Rgba::from(color);
        let linear = |v: f32| match v {
            v if v <= 0.04045 => v / 12.92,
            v => ((v + 0.055) / 1.055).powf(2.4),
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
        a.max(b) / a.min(b)
    }

    /// Los minimos de accesibilidad: 4,5 para texto y 3 para simbolos.
    #[test]
    fn everything_can_be_read_in_both_themes() {
        for dark in [false, true] {
            let t = Theme::palette(dark);
            let surfaces = [t.background, t.panel, t.title, t.hover, t.selected];
            for (i, surface) in surfaces.into_iter().enumerate() {
                for text in [t.text, t.muted] {
                    let ratio = contrast(text, surface);
                    assert!(ratio >= 4.5, "oscuro {dark}, superficie {i}: {ratio}");
                }
                assert!(contrast(t.accent, surface) >= 3., "oscuro {dark}, {i}");
                for color in 0..TAG_COLORS.len() {
                    let ratio = contrast(t.tag(color), surface);
                    assert!(ratio >= 3., "etiqueta {color}, oscuro {dark}, {i}: {ratio}");
                }
            }
            assert!(contrast(t.danger, t.background) >= 4.5);
        }
    }
}
