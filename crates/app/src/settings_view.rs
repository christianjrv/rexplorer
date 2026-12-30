//! Panel de ajustes (Ctrl+coma).

use std::io;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    MouseButton, Render, Role, SharedString, Stateful, Toggled, Window, actions, div, prelude::*,
    px,
};
use rx_index::protocol::VolumeStatus;
use rx_index::setup::{self, Outcome};

use crate::integration::{Integration, Manager};
use crate::operations::text_button;
use crate::settings::{Settings, ThemeChoice, data_folder};
use crate::shell::Shell;
use crate::theme::{Theme, accessible, glyph, icon, icon_button, plural, thousands};

actions!(settings, [CloseSettings]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseSettings, Some("Settings"))]);
}

pub enum SettingsEvent {
    Closed,
    /// Usar la vista de la carpeta actual en las que no tengan la suya.
    UseThisView,
}

/// Lo que hay que consultar fuera: se pide aparte y llega cuando llega.
#[derive(Clone)]
enum Fetched<T> {
    Waiting,
    Ready(T),
    Failed(SharedString),
}

#[derive(Clone)]
enum Index {
    /// No esta el programa del servicio junto a la aplicacion.
    Missing,
    NotInstalled,
    Running(Vec<VolumeStatus>),
    Stopped,
}

#[derive(Clone)]
struct DefaultState {
    manager: Manager,
    can_restore: bool,
}

pub struct SettingsView {
    focus: FocusHandle,
    index: Fetched<Index>,
    default: Fetched<DefaultState>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

const SHORTCUTS: [(&str, &str); 27] = [
    ("Ctrl+F", "Buscar en esta carpeta"),
    ("F3", "Buscar también en subcarpetas"),
    ("Ctrl+Mayús+F", "Buscar en todo el equipo"),
    ("Ctrl+Entrar", "Abrir la ubicación del archivo"),
    ("Ctrl+L", "Escribir una ruta"),
    ("Alt+Flechas", "Atrás, adelante y subir"),
    ("Ctrl+T / Ctrl+W", "Abrir y cerrar pestaña"),
    ("Ctrl+Mayús+T", "Recuperar la pestaña cerrada"),
    ("Ctrl+Tab", "Pestaña siguiente"),
    ("Ctrl+N", "Ventana nueva"),
    ("Ctrl+1 / Ctrl+2", "Ver detalles o iconos"),
    ("Alt+1 … Alt+4", "Ordenar por nombre, fecha, tipo o tamaño"),
    ("Alt+P", "Mostrar u ocultar los detalles"),
    ("Ctrl+H", "Mostrar u ocultar lo oculto"),
    ("Ctrl+Mayús+N", "Nueva carpeta"),
    ("F2", "Cambiar nombre"),
    ("Ctrl+C / X / V", "Copiar, cortar y pegar"),
    ("Ctrl+Mayús+C", "Copiar la ruta como texto"),
    ("Supr", "Enviar a la Papelera"),
    ("Mayús+Supr", "Borrar para siempre"),
    ("Ctrl+Z", "Deshacer"),
    ("Ctrl+A", "Seleccionar todo"),
    ("F5", "Actualizar"),
    ("F6", "Pasar entre la búsqueda y la lista"),
    ("Tab", "Recorrer los botones"),
    ("Mayús+F10", "Menú contextual"),
    ("Ctrl+,", "Estos ajustes"),
];

fn index_program() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.with_file_name("rexplorer-index.exe")).filter(|p| p.exists())
}

fn index_state() -> io::Result<Index> {
    if setup::is_installed() {
        let status = rx_index::client::Client::default().status();
        return Ok(status.map_or(Index::Stopped, Index::Running));
    }
    Ok(match index_program() {
        Some(_) => Index::NotInstalled,
        None => Index::Missing,
    })
}

fn integration() -> io::Result<Integration> {
    Integration::new(data_folder().ok_or_else(|| io::Error::other("no se encuentra la carpeta"))?)
}

fn default_state() -> io::Result<DefaultState> {
    let integration = integration()?;
    Ok(DefaultState {
        manager: integration.manager()?,
        can_restore: integration.can_restore(),
    })
}

impl SettingsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus: cx.focus_handle(),
            index: Fetched::Waiting,
            default: Fetched::Waiting,
        };
        cx.observe(&Settings::global(cx), |_, _, cx| cx.notify())
            .detach();
        // Las pruebas no deben mirar el sistema de quien las ejecuta.
        if !cfg!(test) {
            this.fetch(index_state, |this| &mut this.index, cx);
            this.fetch(default_state, |this| &mut this.default, cx);
            this.follow_index(cx);
        }
        this
    }

    /// Hace `work` en un hilo aparte y deja el resultado en `slot`.
    fn fetch<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
        slot: fn(&mut Self) -> &mut Fetched<T>,
        cx: &mut Context<Self>,
    ) {
        let (sender, receiver) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = sender.send_blocking(work());
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                *slot(this) = match result {
                    Ok(value) => Fetched::Ready(value),
                    Err(error) => Fetched::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Mientras el servicio lee los discos, muestra como avanza.
    fn follow_index(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let updated = this.update(cx, |this, cx| {
                    let pending = match &this.index {
                        Fetched::Ready(Index::Running(v)) => {
                            v.is_empty() || v.iter().any(|v| !v.ready)
                        }
                        Fetched::Ready(Index::Stopped) => true,
                        _ => false,
                    };
                    if pending {
                        this.fetch(index_state, |this| &mut this.index, cx);
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn setup_index(&mut self, install: bool, cx: &mut Context<Self>) {
        self.index = Fetched::Waiting;
        cx.notify();
        let work = move || {
            let exe = index_program().ok_or_else(|| io::Error::other("falta el programa"))?;
            match setup::request(&exe, install)? {
                Outcome::Done | Outcome::Declined => index_state(),
            }
        };
        self.fetch(work, |this| &mut this.index, cx);
    }

    fn set_default(&mut self, enable: bool, cx: &mut Context<Self>) {
        self.default = Fetched::Waiting;
        cx.notify();
        let work = move || {
            let integration = integration()?;
            if enable {
                integration.enable()?;
            } else {
                integration.restore()?;
            }
            default_state()
        };
        self.fetch(work, |this| &mut this.default, cx);
    }

    fn index_section(&self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let button = |label: &'static str, install: bool| {
            text_button(label, label, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.setup_index(install, cx)))
        };
        let about = "Un servicio de Windows que solo lee nombres, tamaños y fechas, y solo te \
                     responde a ti. Al instalarlo, Windows pedirá permiso de administrador.";
        let (text, action): (SharedString, Option<Stateful<Div>>) = match &self.index {
            Fetched::Waiting => ("Un momento…".into(), None),
            Fetched::Failed(error) => (
                format!("No se pudo: {error}").into(),
                Some(button("Reintentar", true)),
            ),
            Fetched::Ready(Index::Missing) => (
                "Falta rexplorer-index.exe junto a la aplicación.".into(),
                None,
            ),
            Fetched::Ready(Index::NotInstalled) => (
                "Sin índice: se recorren las carpetas en cada búsqueda.".into(),
                Some(button("Instalar índice", true)),
            ),
            Fetched::Ready(Index::Stopped) => (
                "Instalado, pero no responde.".into(),
                Some(button("Quitar índice", false)),
            ),
            Fetched::Ready(Index::Running(volumes)) => {
                let parts = volumes.iter().map(|v| match (&v.error, v.ready) {
                    (Some(error), _) => format!("{} {error}", v.drive),
                    (None, false) => format!("{} leyendo…", v.drive),
                    (None, true) => format!("{} {}", v.drive, thousands(v.files as usize)),
                });
                let list = parts.collect::<Vec<_>>().join("  ·  ");
                (
                    format!("Funcionando. {list}").into(),
                    Some(button("Quitar índice", false)),
                )
            }
        };
        vec![row(text, Some(about.into()), action, theme)]
    }

    fn default_section(&self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let button = |label: &'static str, enable: bool| {
            text_button(label, label, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.set_default(enable, cx)))
        };
        let check =
            || {
                text_button("Comprobar", "Comprobar", theme).on_click(cx.listener(
                    |this, _, _, cx| this.fetch(default_state, |this| &mut this.default, cx),
                ))
            };
        let mut about: SharedString =
            "Guarda antes lo que hubiera, para poder volver atrás.".into();
        let (text, action): (SharedString, Option<Stateful<Div>>) = match &self.default {
            Fetched::Waiting => ("Un momento…".into(), None),
            Fetched::Failed(error) => (format!("No se pudo: {error}").into(), Some(check())),
            Fetched::Ready(state) => match &state.manager {
                Manager::Ours => {
                    about = match data_folder() {
                        Some(folder) => format!(
                            "Sin la aplicación, también vale restaurar-gestor.cmd en {}",
                            folder.display()
                        )
                        .into(),
                        None => about,
                    };
                    (
                        "rexplorer abre las carpetas y Win+E.".into(),
                        state.can_restore.then(|| button("Restaurar", false)),
                    )
                }
                Manager::Windows => (
                    "Las abre el Explorador de Windows.".into(),
                    Some(button("Usar rexplorer", true)),
                ),
                Manager::Other {
                    program,
                    installed: true,
                } => {
                    let name = std::path::Path::new(program)
                        .file_stem()
                        .map_or(program.clone(), |n| n.to_string_lossy().into_owned());
                    about = format!(
                        "Desactívalo primero en los ajustes de {name}, para que no compitan."
                    )
                    .into();
                    (format!("Ahora las abre {name}.").into(), Some(check()))
                }
                Manager::Other { program, .. } => {
                    about = format!("{program} ya no existe.").into();
                    (
                        "El programa que las abría ya no está.".into(),
                        Some(button("Usar rexplorer", true)),
                    )
                }
            },
        };
        vec![row(text, Some(about), action, theme)]
    }

    fn toggle(
        &self,
        label: &'static str,
        on: bool,
        theme: Theme,
        cx: &mut Context<Self>,
        change: fn(&mut crate::settings::Preferences),
    ) -> AnyElement {
        let mark = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(18.))
            .rounded_sm()
            .border_1()
            .border_color(if on { theme.accent } else { theme.muted })
            .when(on, |m| {
                m.child(icon(glyph::CHECK, px(12.)).text_color(theme.accent))
            });
        accessible(div().id(label), label, theme)
            .role(Role::CheckBox)
            .aria_toggled(Toggled::from(on))
            .flex()
            .items_center()
            .gap_3()
            .py_1()
            .rounded_md()
            .child(mark)
            .child(label)
            .on_click(cx.listener(move |_, _, _, cx| {
                Settings::global(cx).update(cx, |settings, cx| settings.change(change, cx))
            }))
            .into_any_element()
    }
}

/// Texto con su explicacion a la izquierda y un boton a la derecha.
fn row(
    text: SharedString,
    about: Option<SharedString>,
    action: Option<Stateful<Div>>,
    theme: Theme,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(text)
                .children(about.map(|about| {
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child(about)
                })),
        )
        .children(action.map(|a| a.flex_none()))
        .into_any_element()
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let settings: Entity<Settings> = Settings::global(cx);
        let (preferences, remembered) = {
            let settings = settings.read(cx);
            (settings.preferences().clone(), settings.remembered())
        };
        let section = |title: &'static str, content: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .py_3()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id(title)
                        .role(Role::Heading)
                        .aria_label(title)
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child(title),
                )
                .children(content)
        };
        let themes = [
            (ThemeChoice::System, "El de Windows"),
            (ThemeChoice::Light, "Claro"),
            (ThemeChoice::Dark, "Oscuro"),
        ]
        .map(|(choice, label)| {
            let chosen = preferences.theme == choice;
            text_button(label, label, theme)
                .role(Role::RadioButton)
                .aria_toggled(Toggled::from(chosen))
                .when(chosen, |b| b.bg(theme.selected))
                .on_click(cx.listener(move |_, _, _, cx| {
                    Settings::global(cx)
                        .update(cx, |settings, cx| settings.change(|p| p.theme = choice, cx))
                }))
        });
        let forget = text_button("Olvidar todas", "Olvidar todas", theme).on_click(cx.listener(
            |_, _, _, cx| {
                Settings::global(cx).update(cx, |settings, cx| settings.forget_folders(cx))
            },
        ));
        let use_this = text_button("Usar la actual", "Usar la actual", theme)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::UseThisView)));
        let folders = vec![
            self.toggle(
                "Mostrar archivos y carpetas ocultos",
                preferences.show_hidden,
                theme,
                cx,
                |p| p.show_hidden = !p.show_hidden,
            ),
            self.toggle(
                "Al empezar, volver a abrir las pestañas de la última vez",
                preferences.reopen_tabs,
                theme,
                cx,
                |p| p.reopen_tabs = !p.reopen_tabs,
            ),
            self.toggle(
                "Calcular el tamaño de las carpetas a la vista",
                preferences.folder_sizes,
                theme,
                cx,
                |p| p.folder_sizes = !p.folder_sizes,
            ),
            row(
                "Vista de las carpetas nuevas".into(),
                Some("Se aplica a las que no hayas cambiado.".into()),
                Some(use_this),
                theme,
            ),
            row(
                plural(
                    remembered,
                    "carpeta con vista propia",
                    "carpetas con vista propia",
                ),
                None,
                (remembered > 0).then_some(forget),
                theme,
            ),
        ];
        let blocked = preferences.blocked.iter().map(|(class, name)| {
            let class = class.clone();
            let button = text_button(
                SharedString::from(format!("permitir-{class}")),
                "Volver a permitir",
                theme,
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                Shell::global(cx).update(cx, |shell, cx| shell.unblock(&class, cx))
            }));
            row(name.clone().into(), None, Some(button), theme)
        });
        let blocked: Vec<_> = blocked.collect();
        let shortcuts = SHORTCUTS.map(|(keys, what)| {
            div()
                .flex()
                .gap_3()
                .text_size(px(12.))
                .child(
                    div()
                        .w(px(130.))
                        .flex_none()
                        .text_color(theme.muted)
                        .child(keys),
                )
                .child(what)
                .into_any_element()
        });
        let index = self.index_section(theme, cx);
        let default = self.default_section(theme, cx);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(gpui::black().opacity(0.4))
            .key_context("Settings")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &CloseSettings, _, cx| cx.emit(SettingsEvent::Closed)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed)),
            )
            .child(
                div()
                    .id("ajustes")
                    .role(Role::Dialog)
                    .aria_label("Ajustes")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(600.))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel)
                    .shadow_lg()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_between()
                            .px_5()
                            .py_2()
                            .child(div().text_size(px(17.)).child("Ajustes"))
                            .child(
                                icon_button("Cerrar ajustes (Esc)", glyph::CLOSE, true, theme)
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("ajustes-lista")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_5()
                            .pb_3()
                            .child(section(
                                "Tema",
                                vec![div().flex().gap_2().children(themes).into_any_element()],
                            ))
                            .child(section("Carpetas", folders))
                            .child(section("Índice de búsqueda", index))
                            .child(section("Abrir carpetas y Win+E", default))
                            .when(!blocked.is_empty(), |d| {
                                d.child(section("Extensiones omitidas por no responder", blocked))
                            })
                            .child(section("Atajos", shortcuts.into())),
                    ),
            )
    }
}
