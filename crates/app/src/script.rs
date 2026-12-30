//! Solo con `--features guion`: maneja la ventana desde un archivo de texto, sin quitar la
//! pantalla a quien usa el equipo. Cada linea añadida al archivo es una orden:
//! `tecla ctrl-t`, `escribe hola`, `clic x y [ctrl|shift]`, `doble x y`, `derecho x y`,
//! `espera ms`, `claro`, `suelta x y ruta`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, ExternalPaths, FileDropEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PlatformInput, Window, point, px,
};

/// `claro`: prueba el tema claro sin cambiar el de Windows.
pub static LIGHT: AtomicBool = AtomicBool::new(false);

static CLOCK: Mutex<Option<Instant>> = Mutex::new(None);

/// Anota en la salida cuanto ha pasado desde el ultimo clic derecho del guion.
pub fn mark(what: &str) {
    if let Some(start) = *CLOCK.lock().unwrap() {
        eprintln!(
            "guion: {what}: {:.1} ms",
            start.elapsed().as_secs_f64() * 1000.
        );
    }
}

pub fn run(file: PathBuf, window: &Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let mut done = 0;
            loop {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                let lines: Vec<String> = text.lines().skip(done).map(str::to_owned).collect();
                for line in lines {
                    done += 1;
                    if let Some(ms) = line.strip_prefix("espera ") {
                        let ms = ms.trim().parse().unwrap_or(0);
                        cx.background_executor()
                            .timer(Duration::from_millis(ms))
                            .await;
                    } else if cx.update(|window, cx| step(&line, window, cx)).is_err() {
                        return;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(30))
                        .await;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        })
        .detach();
}

fn step(line: &str, window: &mut Window, cx: &mut App) {
    let (order, rest) = line.split_once(' ').unwrap_or((line, ""));
    match order {
        "tecla" => {
            for key in rest.split_whitespace() {
                // gpui pide una cadena estatica; en una herramienta de prueba la fuga no importa.
                match Keystroke::parse(key.to_owned().leak()) {
                    Ok(key) => drop(window.dispatch_keystroke(key, cx)),
                    Err(_) => eprintln!("guion: tecla desconocida: {key}"),
                }
            }
        }
        "escribe" => {
            for c in rest.chars() {
                let key = Keystroke {
                    key: c.to_string(),
                    key_char: Some(c.to_string()),
                    ..Default::default()
                };
                window.dispatch_keystroke(key, cx);
            }
        }
        "clic" => click(rest, MouseButton::Left, 1, window, cx),
        "derecho" => {
            *CLOCK.lock().unwrap() = Some(Instant::now());
            click(rest, MouseButton::Right, 1, window, cx);
            // El primer fotograma lo dibuja; el segundo empieza cuando ya esta en pantalla.
            window.on_next_frame(|window, _| {
                window.on_next_frame(|_, _| mark("menu dibujado"));
                window.refresh();
            });
        }
        "doble" => {
            click(rest, MouseButton::Left, 1, window, cx);
            click(rest, MouseButton::Left, 2, window, cx);
        }
        "suelta" => {
            let mut parts = rest.splitn(3, ' ');
            let mut number = || parts.next().and_then(|n| n.parse::<f32>().ok());
            let (Some(x), Some(y)) = (number(), number()) else {
                return;
            };
            let position = point(px(x), px(y));
            let paths = ExternalPaths(vec![PathBuf::from(parts.next().unwrap_or(""))].into());
            for event in [
                FileDropEvent::Entered { position, paths },
                FileDropEvent::Pending { position },
                FileDropEvent::Submit { position },
            ] {
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            }
        }
        "claro" => {
            LIGHT.store(true, Ordering::Relaxed);
            window.refresh();
        }
        "" => {}
        _ => eprintln!("guion: orden desconocida: {line}"),
    }
}

fn click(at: &str, button: MouseButton, click_count: usize, window: &mut Window, cx: &mut App) {
    let mut parts = at.split_whitespace();
    let mut number = || parts.next().and_then(|n| n.parse::<f32>().ok());
    let (Some(x), Some(y)) = (number(), number()) else {
        return;
    };
    let position = point(px(x), px(y));
    let mut modifiers = Modifiers::default();
    for word in parts {
        modifiers.control |= word == "ctrl";
        modifiers.shift |= word == "shift";
    }
    for event in [
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        }),
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count,
        }),
    ] {
        window.dispatch_event(event, cx);
    }
}
