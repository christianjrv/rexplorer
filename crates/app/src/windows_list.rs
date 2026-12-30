//! Abrir ventanas y repartir lo que llega de fuera entre las que ya hay.

use std::path::PathBuf;

use gpui::{
    App, Bounds, Pixels, Point, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, point,
    prelude::*, px, size,
};

use crate::launch::{self, Target};
use crate::settings::{Settings, WindowPlace};
use crate::workspace::Workspace;

#[derive(Default)]
pub struct Opening {
    /// Vacio: la carpeta personal.
    pub tabs: Vec<PathBuf>,
    pub active: usize,
    pub bench: bool,
    pub position: Option<Point<Pixels>>,
    pub place: Option<WindowPlace>,
    /// Solo con la opcion `guion`.
    pub script: Option<PathBuf>,
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| r"C:\".into())
}

fn bounds(opening: &Opening, cx: &App) -> WindowBounds {
    let usual = size(px(1100.), px(700.));
    if let Some(origin) = opening.position {
        return WindowBounds::Windowed(Bounds::new(origin, usual));
    }
    if let Some(p) = opening.place {
        let bounds = Bounds::new(
            point(px(p.x), px(p.y)),
            size(px(p.width.max(560.)), px(p.height.max(320.))),
        );
        // El monitor donde estaba puede no estar conectado.
        let grip = Bounds::new(bounds.origin, size(bounds.size.width, px(40.)));
        if cx.displays().iter().any(|d| d.bounds().intersects(&grip)) {
            return if p.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            };
        }
    }
    WindowBounds::Windowed(Bounds::centered(None, usual, cx))
}

pub fn open(opening: Opening, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(bounds(&opening, cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("rexplorer".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        window_min_size: Some(size(px(560.), px(320.))),
        // La medicion no debe depender de que la ventana tenga el foco.
        inactive_frame_interval: None,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        window
            .observe_window_appearance(|window, _| window.refresh())
            .detach();
        #[cfg(feature = "guion")]
        if let Some(file) = opening.script.clone() {
            crate::script::run(file, window, cx);
        }
        cx.new(|cx| Workspace::new(opening, window, cx))
    })
    .detach_and_log_err(cx);
}

/// La primera ventana: lo que se pidio o, si nada, las pestañas de la ultima vez.
pub fn open_first(mut opening: Opening, targets: Vec<Target>, cx: &mut App) {
    let preferences = Settings::global(cx).read(cx).preferences().clone();
    opening.place = preferences.window;
    if targets.is_empty() && preferences.reopen_tabs {
        opening.tabs = preferences.tabs.iter().map(PathBuf::from).collect();
        opening.active = preferences.active_tab;
    }
    for target in targets {
        // Un archivo tambien vale: al no ser carpeta, se muestra en la suya.
        if let Target::Open(path) | Target::Select(path) = target {
            opening.tabs.push(path);
        }
    }
    open(opening, cx);
}

/// La ventana usada mas recientemente.
fn latest(cx: &App) -> Option<WindowHandle<Workspace>> {
    let stack = cx.window_stack().unwrap_or_default();
    let all = cx.active_window().into_iter().chain(stack);
    all.chain(cx.windows())
        .find_map(|window| window.downcast::<Workspace>())
}

/// Otra copia de la aplicacion pasa su encargo.
pub fn receive(targets: Vec<Target>, cx: &mut App) {
    let window = latest(cx);
    let (Some(window), false) = (window, targets.is_empty()) else {
        return open(Opening::default(), cx);
    };
    let _ = window.update(cx, |workspace, window, cx| {
        for target in targets {
            match target {
                Target::Open(path) => workspace.open_path(path, false, window, cx),
                Target::Select(path) => workspace.open_path(path, true, window, cx),
                Target::Special(name) => {
                    std::thread::spawn(move || launch::open_special(&name));
                    continue;
                }
            }
            window.activate_window();
        }
    });
}
