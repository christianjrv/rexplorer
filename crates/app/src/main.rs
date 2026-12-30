//! Explorador de archivos: `rexplorer [carpetas | /select,archivo]`.
//!
//! Para desarrollo: `--bench-scroll`, `--en=x,y` y `--datos=carpeta` (ajustes aparte).
// Sin consola al abrirlo desde Windows. En depuracion se conserva, para ver los avisos.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bench;
mod clipboard;
mod context_menu;
mod drag_out;
mod folder_sizes;
mod integration;
mod launch;
mod operations;
mod pane;
#[cfg(feature = "guion")]
mod script;
mod search;
mod settings;
mod settings_view;
mod shell;
mod tags;
mod text_input;
mod theme;
mod windows_list;
mod workspace;

use std::path::PathBuf;

use gpui::{App, point, px};

use launch::Target;
use settings::Settings;
use windows_list::Opening;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let current = std::env::current_dir().unwrap_or_else(|_| r"C:\".into());
    let mut opening = Opening::default();
    let mut data = None;
    let mut targets = Vec::new();
    let mut testing = false;
    for arg in std::env::args_os().skip(1) {
        let text = arg.to_str().unwrap_or_default();
        if text == "--bench-scroll" {
            opening.bench = true;
        } else if let Some(folder) = text.strip_prefix("--datos=") {
            data = Some(PathBuf::from(folder));
        } else if let Some(value) = text.strip_prefix("--en=") {
            opening.position = value
                .split_once(',')
                .and_then(|(x, y)| Some(point(px(x.parse().ok()?), px(y.parse().ok()?))));
        } else if let Some(file) = text.strip_prefix("--guion=") {
            opening.script = Some(PathBuf::from(file));
            testing = true;
        } else {
            targets.extend(launch::parse(&arg, &current));
        }
    }
    testing |= opening.bench;
    let extra = data
        .as_ref()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    // Las pruebas no tocan ni los ajustes ni las ventanas de quien usa el equipo.
    let data = data.or_else(|| settings::data_folder().filter(|_| !testing));
    let mut launches = None;
    if data.is_some() {
        let pipe = launch::pipe_name(&extra);
        if launch::hand_over(&pipe, &targets) {
            return;
        }
        launches = launch::listen(pipe);
    }
    let special = |t: &Target| matches!(t, Target::Special(_));
    if !targets.is_empty() && targets.iter().all(special) {
        let mut opened = true;
        for target in &targets {
            if let Target::Special(name) = target {
                opened &= launch::open_special(name);
            }
        }
        if opened {
            return;
        }
    }
    targets.retain(|t| !special(t));

    gpui_platform::application().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        workspace::bind_keys(cx);
        Settings::install(data, cx);
        let settings = Settings::global(cx);
        theme::set_choice(settings.read(cx).preferences().theme);
        theme::read_high_contrast();
        cx.observe(&settings, |settings, cx| {
            theme::set_choice(settings.read(cx).preferences().theme);
            cx.refresh_windows();
        })
        .detach();
        let shell = std::env::current_exe().map(|exe| exe.with_file_name("rexplorer-shell.exe"));
        shell::Shell::install(shell.ok(), cx);
        folder_sizes::FolderSizes::install(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        windows_list::open_first(opening, targets, cx);
        if let Some(launches) = launches {
            cx.spawn(async move |cx| {
                while let Ok(targets) = launches.recv().await {
                    cx.update(|cx| windows_list::receive(targets, cx));
                }
            })
            .detach();
        }
        cx.activate(true);
    });
}
