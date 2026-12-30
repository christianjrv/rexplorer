use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::*;
use crate::settings::Settings;

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rx-app-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sample(name: &str) -> TempDir {
    let dir = TempDir::new(name);
    for folder in ["alfa", "beta"] {
        std::fs::create_dir(dir.0.join(folder)).unwrap();
    }
    for (file, size) in [("Árbol.txt", 10), ("foto2.png", 300), ("foto10.png", 20)] {
        std::fs::write(dir.0.join(file), vec![b'x'; size]).unwrap();
    }
    std::fs::write(dir.0.join("alfa").join("dentro.txt"), "x").unwrap();
    dir
}

fn open<'a>(
    path: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    // Los discos se leen en hilos reales, fuera del planificador de pruebas.
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        bind_keys(cx);
        Settings::install(None, cx);
        Shell::install(None, cx);
        FolderSizes::install(cx);
    });
    let opening = Opening {
        tabs: vec![path.to_path_buf()],
        ..Default::default()
    };
    cx.add_window_view(|window, cx| Workspace::new(opening, window, cx))
}

/// Espera, en tiempo real, a que se cumpla una condicion.
#[track_caller]
fn wait(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    what: &str,
    condition: impl Fn(&Workspace, &App) -> bool,
) {
    for _ in 0..300 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        if cx.read(|cx| condition(ws.read(cx), cx)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let state = cx.read(|cx| {
        let ws = ws.read(cx);
        let ops = ws.operations.read(cx);
        format!(
            "{:?}, ocupado {}, pregunta {}, fallos {:?}",
            names(ws, cx),
            ops.is_busy(),
            ops.question().is_some(),
            ops.failures()
        )
    });
    panic!("no se cumplio: {what}: {state}");
}

fn names(ws: &Workspace, cx: &App) -> Vec<String> {
    ws.pane().read(cx).visible_names()
}

const SORTED: [&str; 5] = ["alfa", "beta", "Árbol.txt", "foto2.png", "foto10.png"];

#[gpui::test]
fn navigates_with_keyboard_and_history(cx: &mut TestAppContext) {
    let dir = sample("teclado");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga inicial", |ws, cx| names(ws, cx) == SORTED);

    cx.simulate_keystrokes("down enter");
    wait(&ws, cx, "entrar en alfa", |ws, cx| {
        names(ws, cx) == ["dentro.txt"]
    });
    cx.simulate_keystrokes("backspace");
    wait(&ws, cx, "subir", |ws, cx| names(ws, cx) == SORTED);
    // Al subir queda seleccionada la carpeta de la que se sale.
    let selected = cx.read(|cx| ws.read(cx).pane().read(cx).selected_paths());
    assert_eq!(selected, [dir.0.join("alfa")]);

    cx.simulate_keystrokes("alt-left");
    wait(&ws, cx, "atras", |ws, cx| names(ws, cx) == ["dentro.txt"]);
    cx.simulate_keystrokes("alt-right");
    wait(&ws, cx, "adelante", |ws, cx| names(ws, cx) == SORTED);
}

#[gpui::test]
fn tabs_open_switch_and_close(cx: &mut TestAppContext) {
    let dir = sample("pestanas");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("ctrl-t");
    wait(&ws, cx, "segunda", |ws, cx| {
        ws.tab_count() == 2 && names(ws, cx) == SORTED
    });
    cx.simulate_keystrokes("down enter");
    wait(&ws, cx, "navega la segunda", |ws, cx| {
        names(ws, cx) == ["dentro.txt"]
    });
    cx.simulate_keystrokes("ctrl-tab");
    wait(&ws, cx, "la primera no cambio", |ws, cx| {
        names(ws, cx) == SORTED
    });
    cx.simulate_keystrokes("ctrl-w");
    wait(&ws, cx, "queda la otra", |ws, cx| {
        ws.tab_count() == 1 && names(ws, cx) == ["dentro.txt"]
    });
}

#[gpui::test]
fn path_can_be_typed_and_errors_are_shown(cx: &mut TestAppContext) {
    let dir = sample("ruta");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input(&dir.0.join("alfa").display().to_string());
    cx.simulate_keystrokes("enter");
    wait(&ws, cx, "ruta escrita", |ws, cx| {
        names(ws, cx) == ["dentro.txt"]
    });
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("no existe");
    cx.simulate_keystrokes("enter");
    wait(&ws, cx, "error visible", |ws, cx| {
        ws.pane().read(cx).error().is_some()
    });
    cx.simulate_keystrokes("alt-left");
    wait(&ws, cx, "se recupera", |ws, cx| {
        names(ws, cx) == ["dentro.txt"]
    });
}

#[gpui::test]
fn external_changes_appear_and_keep_selection(cx: &mut TestAppContext) {
    let dir = sample("cambios");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // Escribir selecciona, ignorando acentos.
    cx.simulate_keystrokes("a a r");
    cx.simulate_keystrokes("end");
    std::fs::write(dir.0.join("aaa.txt"), "x").unwrap();
    wait(&ws, cx, "archivo nuevo", |ws, cx| {
        names(ws, cx).contains(&"aaa.txt".into())
    });
    let selected = cx.read(|cx| ws.read(cx).pane().read(cx).selected_paths());
    assert_eq!(selected, [dir.0.join("foto10.png")]);
    std::fs::remove_file(dir.0.join("aaa.txt")).unwrap();
    wait(&ws, cx, "archivo borrado", |ws, cx| names(ws, cx) == SORTED);
}

#[gpui::test]
fn sorts_and_filters(cx: &mut TestAppContext) {
    let dir = sample("orden");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    ws.update(cx, |ws, cx| {
        ws.pane().update(cx, |p, cx| p.sort_by_size_for_test(cx))
    });
    wait(&ws, cx, "por tamaño", |ws, cx| {
        names(ws, cx)[2..] == ["foto2.png", "foto10.png", "Árbol.txt"]
    });
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("arbol");
    wait(&ws, cx, "filtro sin acentos", |ws, cx| {
        names(ws, cx) == ["Árbol.txt"]
    });
}

#[test]
fn parses_typed_paths() {
    let here = Path::new(r"C:\uno\dos");
    let parse = |t| parse_path(t, here).unwrap().display().to_string();
    assert_eq!(parse(r#"  "D:/a b/c"  "#), r"D:\a b\c");
    assert_eq!(parse("D:"), r"D:\");
    assert_eq!(parse(".."), r"C:\uno");
    assert_eq!(parse(r"tres\x"), r"C:\uno\dos\tres\x");
    assert_eq!(parse(r"%SystemDrive%\x"), r"C:\x");
    assert_eq!(parse("100%"), r"C:\uno\dos\100%");
    assert!(parse_path("  ", here).is_none());
}

#[test]
fn splits_breadcrumbs() {
    let crumbs = |p| -> Vec<(String, String)> {
        breadcrumbs(Path::new(p))
            .into_iter()
            .map(|(l, p)| (l.to_string(), p.display().to_string()))
            .collect()
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        crumbs(r"C:\a\b"),
        [pair("C:", r"C:\"), pair("a", r"C:\a"), pair("b", r"C:\a\b")]
    );
    assert_eq!(
        crumbs(r"\\nas\fotos\x")[0],
        pair(r"\\nas\fotos", r"\\nas\fotos\")
    );
}

fn read(dir: &TempDir, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.0.join(name)).ok()
}

fn has(ws: &Workspace, cx: &App, name: &str) -> bool {
    names(ws, cx).iter().any(|n| n == name)
}

/// Espera a que no quede ninguna operacion en marcha.
#[track_caller]
fn settle(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    wait(ws, cx, "fin de la operacion", |ws, cx| {
        !ws.operations.read(cx).is_busy()
    });
}

#[gpui::test]
fn renames_inline_and_undoes(cx: &mut TestAppContext) {
    let dir = sample("renombrar");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // Fin, F2: solo se sustituye el nombre, no la extension.
    cx.simulate_keystrokes("end f2");
    cx.simulate_input("retrato ñ");
    cx.simulate_keystrokes("enter");
    wait(&ws, cx, "nombre nuevo", |ws, cx| {
        has(ws, cx, "retrato ñ.png")
    });
    assert!(!dir.0.join("foto10.png").exists());
    settle(&ws, cx);
    cx.simulate_keystrokes("ctrl-z");
    wait(&ws, cx, "deshecho", |ws, cx| names(ws, cx) == SORTED);
    // Escape no cambia nada, y un nombre invalido se explica.
    cx.simulate_keystrokes("end f2");
    cx.simulate_input("otro");
    cx.simulate_keystrokes("escape f2");
    cx.simulate_input("a:b");
    cx.simulate_keystrokes("enter");
    wait(&ws, cx, "error visible", |ws, cx| {
        ws.operations
            .read(cx)
            .failures()
            .iter()
            .any(|f| f.message.contains(':'))
    });
    assert!(dir.0.join("foto10.png").exists());
}

#[gpui::test]
fn new_folder_asks_for_its_name_and_undo_removes_it(cx: &mut TestAppContext) {
    let dir = sample("crear");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("ctrl-shift-n");
    wait(&ws, cx, "campo de nombre", |ws, cx| {
        ws.pane().read(cx).is_renaming()
    });
    cx.simulate_input("Fotos");
    cx.simulate_keystrokes("enter");
    wait(&ws, cx, "carpeta", |ws, cx| has(ws, cx, "Fotos"));
    settle(&ws, cx);
    // Deshace el nombre y despues la creacion.
    cx.simulate_keystrokes("ctrl-z");
    wait(&ws, cx, "nombre original", |ws, cx| {
        has(ws, cx, "Nueva carpeta")
    });
    settle(&ws, cx);
    cx.simulate_keystrokes("ctrl-z");
    wait(&ws, cx, "sin carpeta", |ws, cx| names(ws, cx) == SORTED);
    settle(&ws, cx);
    let binned = cx.read(|cx| ws.read(cx).operations.read(cx).binned.clone());
    assert_eq!(binned.len(), 1);
    assert!(rx_ops::restore(&binned).1.is_empty());
}

#[gpui::test]
fn deletes_to_the_bin_and_restores(cx: &mut TestAppContext) {
    let dir = sample("borrar");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("end shift-up delete");
    wait(&ws, cx, "borrados", |ws, cx| names(ws, cx) == SORTED[..3]);
    settle(&ws, cx);
    cx.simulate_keystrokes("ctrl-z");
    wait(&ws, cx, "restaurados", |ws, cx| names(ws, cx) == SORTED);
    settle(&ws, cx);
}

#[gpui::test]
fn permanent_delete_needs_confirmation(cx: &mut TestAppContext) {
    let dir = sample("permanente");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    let asking = |ws: &Workspace, cx: &App| {
        matches!(
            ws.operations.read(cx).question(),
            Some(Question::DeleteForever { .. })
        )
    };
    cx.simulate_keystrokes("end shift-delete");
    wait(&ws, cx, "pregunta", asking);
    // Ni Intro ni Supr la aceptan; Escape la descarta.
    cx.simulate_keystrokes("enter delete");
    wait(&ws, cx, "sigue preguntando", asking);
    cx.simulate_keystrokes("escape");
    wait(&ws, cx, "sin pregunta", |ws, cx| {
        ws.operations.read(cx).question().is_none()
    });
    assert!(dir.0.join("foto10.png").exists());

    cx.simulate_keystrokes("shift-delete");
    wait(&ws, cx, "pregunta otra vez", asking);
    ws.update_in(cx, |ws, window, cx| {
        ws.answer(Some(Answer::Yes), window, cx)
    });
    wait(&ws, cx, "borrado", |ws, cx| names(ws, cx) == SORTED[..4]);
}

#[gpui::test]
fn dropping_files_copies_and_conflicts_are_asked(cx: &mut TestAppContext) {
    let dir = sample("soltar");
    let outside = TempDir::new("soltar-fuera");
    let file = outside.0.join("Árbol.txt");
    std::fs::write(&file, "de fuera").unwrap();
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // Segunda fila: la carpeta «beta».
    let row = |index: usize, ws: &Entity<Workspace>, cx: &mut VisualTestContext| {
        cx.read(|cx| ws.read(cx).pane().read(cx).row_position_for_test(index))
    };
    let drop_at = |position, cx: &mut VisualTestContext| {
        let paths = ExternalPaths(vec![file.clone()].into());
        cx.simulate_event(gpui::FileDropEvent::Entered { position, paths });
        cx.simulate_event(gpui::FileDropEvent::Pending { position });
        cx.simulate_event(gpui::FileDropEvent::Submit { position });
    };
    let beta = row(1, &ws, cx);
    drop_at(beta, cx);
    settle(&ws, cx);
    wait(&ws, cx, "copiado en beta", |_, _| {
        read(&dir, r"beta\Árbol.txt").is_some()
    });
    assert_eq!(read(&dir, r"beta\Árbol.txt").as_deref(), Some("de fuera"));
    assert!(file.exists(), "lo de otras apps se copia, no se mueve");

    // En el fondo de la lista ya existe: hay que preguntar.
    let empty = row(9, &ws, cx);
    drop_at(empty, cx);
    wait(&ws, cx, "conflicto", |ws, cx| {
        matches!(
            ws.operations.read(cx).question(),
            Some(Question::Conflict { count: 1, .. })
        )
    });
    let both = Answer::Conflict(OnConflict::KeepBoth);
    ws.update_in(cx, |ws, window, cx| ws.answer(Some(both), window, cx));
    wait(&ws, cx, "los dos", |ws, cx| has(ws, cx, "Árbol (2).txt"));
    assert_eq!(read(&dir, "Árbol.txt").unwrap(), "x".repeat(10));
    settle(&ws, cx);
}

#[gpui::test]
fn closing_while_busy_asks_first(cx: &mut TestAppContext) {
    let dir = sample("cerrar");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    assert!(ws.update(cx, |ws, cx| ws.may_close(cx)));
    std::fs::write(dir.0.join("beta").join("foto2.png"), "ya existe").unwrap();
    // La pregunta por el conflicto mantiene la operacion en marcha.
    let sources = vec![dir.0.join("foto2.png")];
    let request = Request::Transfer {
        kind: Kind::Copy,
        sources,
        folder: dir.0.join("beta"),
    };
    ws.update(cx, |ws, cx| ws.request(request, cx));
    wait(&ws, cx, "conflicto", |ws, cx| {
        ws.operations.read(cx).question().is_some()
    });
    assert!(!ws.update(cx, |ws, cx| ws.may_close(cx)));
    ws.update_in(cx, |ws, window, cx| ws.answer(None, window, cx));
    settle(&ws, cx);
    assert_eq!(read(&dir, r"beta\foto2.png").as_deref(), Some("ya existe"));
}

/// Ejecutar con `rx-bench aislado <exe de pruebas> --ignored --test-threads=1`: usa otro
/// portapapeles.
#[gpui::test]
#[ignore = "escribe en el portapapeles"]
fn clipboard_copies_and_cuts(cx: &mut TestAppContext) {
    let dir = sample("portapapeles");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // Copiar y pegar en la misma carpeta duplica.
    let before = clipboard::sequence();
    cx.simulate_keystrokes("end ctrl-c");
    wait(&ws, cx, "copiado", |_, _| clipboard::sequence() != before);
    assert_eq!(
        clipboard::read_files().unwrap(),
        Some((vec![dir.0.join("foto10.png")], false))
    );
    cx.simulate_keystrokes("ctrl-v");
    wait(&ws, cx, "duplicado", |ws, cx| {
        has(ws, cx, "foto10 - copia.png")
    });
    settle(&ws, cx);

    // Cortar y pegar en otra mueve, y el portapapeles queda vacio.
    ws.update(cx, |ws, cx| {
        ws.pane().update(cx, |p, cx| {
            p.select_when_loaded(vec![dir.0.join("Árbol.txt")], false, cx)
        })
    });
    wait(&ws, cx, "seleccion", |ws, cx| {
        ws.pane().read(cx).selected_paths() == [dir.0.join("Árbol.txt")]
    });
    cx.simulate_keystrokes("ctrl-x");
    wait(&ws, cx, "cortado", |_, cx| {
        cx.global::<CutFiles>().is_current()
    });
    let beta = dir.0.join("beta");
    ws.update(cx, |ws, cx| {
        ws.pane().update(cx, |p, cx| p.navigate(beta, cx))
    });
    wait(&ws, cx, "en beta", |ws, cx| {
        ws.pane().read(cx).path().ends_with("beta")
    });
    cx.simulate_keystrokes("ctrl-v");
    wait(&ws, cx, "movido", |ws, cx| names(ws, cx) == ["Árbol.txt"]);
    assert!(!dir.0.join("Árbol.txt").exists());
    assert_eq!(clipboard::read_files().unwrap(), None);
}

/// Intercambio con las herramientas de Windows, en los dos sentidos.
#[test]
#[ignore = "escribe en el portapapeles"]
fn clipboard_interoperates_with_windows() {
    let dir = sample("portapapeles-windows");
    let shell = |command: String| {
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Sta", "-Command", &command])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    // PowerShell responde con la forma larga; la carpeta temporal puede venir en la corta (8.3).
    let base = std::fs::canonicalize(&dir.0).unwrap().display().to_string();
    let base = PathBuf::from(base.trim_start_matches(r"\\?\"));
    let paths = vec![base.join("foto2.png"), base.join("alfa")];
    clipboard::write_files(&paths, true).unwrap();
    let count = shell("(Get-Clipboard -Format FileDropList).FullName -join '|'".into());
    assert_eq!(
        count,
        format!("{}|{}", paths[0].display(), paths[1].display())
    );
    shell(format!(
        "Set-Clipboard -LiteralPath '{}'",
        paths[0].display()
    ));
    assert_eq!(
        clipboard::read_files().unwrap(),
        Some((vec![paths[0].clone()], false))
    );
}

fn menu_view(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<ContextMenu>> {
    cx.read(|cx| ws.read(cx).menu.as_ref().map(|(view, _)| view.clone()))
}

fn right_click(ws: &Entity<Workspace>, row: usize, cx: &mut VisualTestContext) {
    let at = cx.read(|cx| ws.read(cx).pane().read(cx).row_position_for_test(row));
    cx.simulate_mouse_down(at, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(at, MouseButton::Right, Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn context_menu_runs_our_actions(cx: &mut TestAppContext) {
    let dir = sample("menu");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga inicial", |ws, cx| names(ws, cx) == SORTED);
    // Sobre una carpeta: se selecciona y ofrece abrirla en otra pestaña.
    right_click(&ws, 0, cx);
    let menu = menu_view(&ws, cx).expect("menu");
    let labels = cx.read(|cx| menu.read(cx).labels());
    assert_eq!(labels[..2], ["Abrir", "Abrir en pestaña nueva"]);
    assert!(!labels.contains(&"Borrar para siempre".to_owned()));
    let at = cx.read(|cx| menu.read(cx).position_of("Abrir en pestaña nueva"));
    cx.simulate_click(at, Default::default());
    assert!(menu_view(&ws, cx).is_none());
    assert_eq!(cx.read(|cx| ws.read(cx).tab_count()), 2);
    // Sobre un archivo, con el teclado: Cambiar nombre.
    right_click(&ws, 2, cx);
    let labels = cx.read(|cx| ws.read(cx).menu.as_ref().unwrap().0.read(cx).labels());
    assert!(!labels.contains(&"Abrir en pestaña nueva".to_owned()));
    cx.simulate_keystrokes("down down down down enter");
    assert!(cx.read(|cx| ws.read(cx).pane().read(cx).is_renaming()));
    cx.simulate_keystrokes("escape");
    // Pulsar fuera cierra sin hacer nada, y el foco vuelve a la lista.
    cx.simulate_keystrokes("shift-f10");
    assert!(menu_view(&ws, cx).is_some());
    cx.simulate_click(gpui::point(px(5.), px(400.)), Default::default());
    assert!(menu_view(&ws, cx).is_none());
    cx.simulate_keystrokes("home enter");
    wait(&ws, cx, "abrir alfa", |ws, cx| {
        names(ws, cx) == ["dentro.txt"]
    });
    // Fondo de la carpeta.
    right_click(&ws, 8, cx);
    let menu = menu_view(&ws, cx).expect("menu del fondo");
    let at = cx.read(|cx| menu.read(cx).position_of("Nueva carpeta"));
    cx.simulate_click(at, Default::default());
    wait(&ws, cx, "carpeta creada", |ws, cx| {
        names(ws, cx).len() == 2 && ws.pane().read(cx).is_renaming()
    });
}

#[gpui::test]
fn foreign_options_join_the_menu(cx: &mut TestAppContext) {
    use rx_ipc::MenuItem;
    let item = |label: &str, verb: Option<&str>, id, children| MenuItem {
        label: label.into(),
        id,
        verb: verb.map(str::to_owned),
        enabled: true,
        checked: false,
        separator: label.is_empty(),
        icon: None,
        children,
    };
    let (view, cx) = cx.add_window_view(|window, cx| {
        crate::context_menu::bind_keys(cx);
        let own = [Some((Own::Open, true)), None, Some((Own::Properties, true))];
        let at = gpui::point(px(50.), px(50.));
        let view = ContextMenu::new(&own, Some(1), at, window.viewport_size(), cx);
        window.focus(&view.focus_handle(cx), cx);
        view
    });
    let chosen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let chosen = chosen.clone();
        cx.subscribe(&view, move |_, event, _| {
            if let MenuEvent::Chosen(choice) = event {
                chosen.borrow_mut().push(*choice);
            }
        })
        .detach();
    });
    let sub = vec![
        item("Zip", None, Some(7), vec![]),
        item("7z", None, Some(8), vec![]),
    ];
    let items = vec![
        item("Abrir", Some("open"), Some(1), vec![]),
        item("", None, None, vec![]),
        item("Comprimir", None, None, sub),
        item("", None, None, vec![]),
        item("Propiedades", Some("properties"), Some(2), vec![]),
    ];
    view.update(cx, |v, cx| v.set_foreign(items, Some("Lenta".into()), cx));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| view.read(cx).labels()),
        [
            "Abrir",
            "",
            "Propiedades",
            "",
            "Se omitió «Lenta»: no responde",
            "",
            "Comprimir"
        ]
    );
    // Entrar en el submenu con el teclado y elegir su segunda opcion.
    cx.simulate_keystrokes("up right down enter");
    assert_eq!(chosen.take(), [Choice::Shell(8)]);
    // Con el raton: la fila abre el submenu a su derecha.
    let at = cx.read(|cx| view.read(cx).position_of("Comprimir"));
    cx.simulate_mouse_move(at, None, Default::default());
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    cx.simulate_click(at + gpui::point(px(300.), px(0.)), Default::default());
    assert_eq!(chosen.take(), [Choice::Shell(7)]);
}

fn deep(name: &str) -> TempDir {
    let dir = sample(name);
    let inner = dir.0.join("alfa").join("muy dentro");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(inner.join("foto2.png"), "x").unwrap();
    std::fs::write(inner.join("otra foto.PNG"), "xx").unwrap();
    dir
}

#[gpui::test]
fn searches_subfolders_and_goes_back(cx: &mut TestAppContext) {
    let dir = deep("busca");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // F3 busca con subcarpetas; los filtros y las tildes funcionan igual que en la carpeta.
    cx.simulate_keystrokes("f3");
    cx.simulate_input("foto ext:png");
    let found = ["foto2.png", "foto2.png", "foto10.png", "otra foto.PNG"];
    wait(&ws, cx, "resultados", |ws, cx| names(ws, cx) == found);
    // Dos nombres iguales en carpetas distintas son elementos distintos.
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("shift-down");
    let selected = cx.read(|cx| ws.read(cx).pane().read(cx).selected_paths());
    let mut expected = [
        dir.0.join("foto2.png"),
        dir.0.join(r"alfa\muy dentro\foto2.png"),
    ];
    let mut selected: [PathBuf; 2] = selected.try_into().unwrap();
    selected.sort();
    expected.sort();
    assert_eq!(selected, expected);
    // Escape en el campo vuelve a la carpeta.
    cx.simulate_keystrokes("ctrl-f escape");
    wait(&ws, cx, "de vuelta", |ws, cx| {
        names(ws, cx) == SORTED && !ws.pane().read(cx).is_searching()
    });
}

#[gpui::test]
fn opens_the_location_of_a_result(cx: &mut TestAppContext) {
    let dir = deep("ubicacion");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("f3");
    cx.simulate_input("otra");
    wait(&ws, cx, "resultado", |ws, cx| {
        names(ws, cx) == ["otra foto.PNG"]
    });
    cx.simulate_keystrokes("enter ctrl-enter");
    let folder = dir.0.join(r"alfa\muy dentro");
    wait(&ws, cx, "en su carpeta", |ws, cx| {
        let pane = ws.pane().read(cx);
        pane.path() == folder && pane.selected_paths() == [folder.join("otra foto.PNG")]
    });
    let filter = cx.read(|cx| ws.read(cx).pane().read(cx).filter.read(cx).text());
    assert_eq!(filter, "");
}

#[gpui::test]
fn deleting_a_result_updates_the_search(cx: &mut TestAppContext) {
    let dir = deep("borra-resultado");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("f3");
    cx.simulate_input("otra");
    wait(&ws, cx, "resultado", |ws, cx| names(ws, cx).len() == 1);
    cx.simulate_keystrokes("enter shift-delete");
    let path = dir.0.join(r"alfa\muy dentro\otra foto.PNG");
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.answer(Some(Answer::Yes), window, cx));
    });
    wait(&ws, cx, "sin resultados", |ws, cx| {
        names(ws, cx).is_empty() && ws.pane().read(cx).is_searching()
    });
    assert!(!path.exists());
}

#[gpui::test]
fn each_folder_remembers_its_view(cx: &mut TestAppContext) {
    let dir = sample("vistas");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // En la raiz: iconos, por tamaño.
    cx.simulate_keystrokes("ctrl-2 alt-4");
    let by_size = ["beta", "alfa", "foto2.png", "foto10.png", "Árbol.txt"];
    let sorted = |ws: &Workspace, cx: &App| names(ws, cx)[2..] == by_size[2..];
    wait(&ws, cx, "por tamaño", |ws, cx| {
        names(ws, cx).len() == 5 && sorted(ws, cx)
    });
    // Otra carpeta no se contagia.
    let inside = dir.0.join("alfa");
    let there = inside.clone();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.go_to(there, window, cx)));
    wait(&ws, cx, "dentro", |ws, cx| names(ws, cx) == ["dentro.txt"]);
    cx.read(|cx| assert_eq!(ws.read(cx).pane().read(cx).view(), ViewMode::Details));
    // De vuelta, y en una pestaña nueva, sigue igual.
    cx.simulate_keystrokes("alt-left");
    wait(&ws, cx, "recuerda", |ws, cx| {
        names(ws, cx).len() == 5 && sorted(ws, cx) && ws.pane().read(cx).view() == ViewMode::Icons
    });
}

#[gpui::test]
fn columns_hide_and_resize(cx: &mut TestAppContext) {
    let dir = sample("columnas");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    let size = Column::Size as usize;
    let width = |cx: &VisualTestContext| {
        cx.read(|cx| ws.read(cx).pane().read(cx).look().columns[size].width)
    };
    // El tirador esta en el borde izquierdo de la ultima columna.
    let right = cx.update(|window, _| window.viewport_size().width);
    let first_row = cx.read(|cx| ws.read(cx).pane().read(cx).row_position_for_test(0));
    let y = first_row.y - px(28.);
    let grip = gpui::point(right - px(14. + 90. - 2.), y);
    cx.simulate_mouse_down(grip, MouseButton::Left, Default::default());
    let to = grip - gpui::point(px(40.), px(0.));
    cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
    assert_eq!(width(cx), 130.);
    cx.simulate_mouse_down(to, MouseButton::Right, Default::default());
    cx.run_until_parked();
    let menu = menu_view(&ws, cx).unwrap();
    let labels = cx.read(|cx| menu.read(cx).labels());
    assert_eq!(labels, ["Modificado", "Tipo", "Tamaño"]);
    let at = cx.read(|cx| menu.read(cx).position_of("Tamaño"));
    cx.simulate_click(at, Default::default());
    let shown = cx.read(|cx| {
        let pane = ws.read(cx).pane().read(cx);
        pane.is_column_visible(Column::Size)
    });
    assert!(!shown);
}

#[gpui::test]
fn closed_tabs_come_back(cx: &mut TestAppContext) {
    let dir = sample("recupera");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("ctrl-t");
    wait(&ws, cx, "segunda", |ws, cx| {
        ws.tab_count() == 2 && names(ws, cx) == SORTED
    });
    cx.simulate_keystrokes("down enter");
    wait(&ws, cx, "en alfa", |ws, cx| names(ws, cx) == ["dentro.txt"]);
    cx.simulate_keystrokes("ctrl-w");
    wait(&ws, cx, "una", |ws, _| ws.tab_count() == 1);
    cx.simulate_keystrokes("ctrl-shift-t");
    wait(&ws, cx, "recuperada", |ws, cx| {
        ws.tab_count() == 2 && names(ws, cx) == ["dentro.txt"]
    });
}

#[gpui::test]
fn a_file_opens_in_its_folder(cx: &mut TestAppContext) {
    let dir = sample("archivo");
    let (ws, cx) = open(&dir.0.join("foto2.png"), cx);
    let shown = |ws: &Workspace, cx: &App| {
        names(ws, cx) == SORTED && ws.pane().read(cx).selected_paths() == [dir.0.join("foto2.png")]
    };
    wait(&ws, cx, "al arrancar", shown);
    assert!(!cx.read(|cx| ws.read(cx).pane().read(cx).can_go_back()));
    // Lo mismo con `/select,`, en una pestaña nueva.
    let file = dir.0.join("Árbol.txt");
    let wanted = file.clone();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_path(file, true, window, cx)));
    wait(&ws, cx, "seleccionado", |ws, cx| {
        ws.tab_count() == 2 && ws.pane().read(cx).selected_paths() == [wanted.clone()]
    });
}

#[gpui::test]
fn settings_open_change_and_keep_the_focus(cx: &mut TestAppContext) {
    let dir = sample("ajustes");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("ctrl-,");
    let inside = |ws: &Entity<Workspace>, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let view = ws.read(cx).settings.as_ref().map(|(view, _)| view.clone());
            view.is_some_and(|v| v.focus_handle(cx).contains_focused(window, cx))
        })
    };
    assert!(inside(&ws, cx));
    // El tabulador da la vuelta sin salir del panel.
    for _ in 0..15 {
        cx.simulate_keystrokes("tab");
        assert!(inside(&ws, cx));
    }
    cx.simulate_keystrokes("escape");
    wait(&ws, cx, "cerrado", |ws, _| ws.settings.is_none());
    // De nuevo en la lista.
    cx.simulate_keystrokes("down");
    assert!(cx.read(|cx| ws.read(cx).pane().read(cx).has_selection()));
    cx.simulate_keystrokes("ctrl-h");
    let shown = cx.read(|cx| Settings::global(cx).read(cx).preferences().show_hidden);
    assert!(shown);
}

#[gpui::test]
fn buttons_work_with_the_keyboard(cx: &mut TestAppContext) {
    let dir = sample("botones");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // Cada intento parte de la lista y activa el boton siguiente. Algunos cambian de carpeta.
    let icons = |ws: &Workspace, cx: &App| ws.pane().read(cx).view() == ViewMode::Icons;
    for stops in 1..70 {
        cx.update(|window, cx| ws.update(cx, |ws, cx| ws.focus_pane(window, cx)));
        cx.simulate_keystrokes(&vec!["shift-tab"; stops].join(" "));
        let keystroke = gpui::Keystroke::parse("space").unwrap();
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        if cx.read(|cx| icons(ws.read(cx), cx)) {
            return;
        }
        cx.simulate_keystrokes("escape");
        // El boton de crear etiquetas alejaria el siguiente cada vez.
        cx.update(|_, cx| {
            Tags::global(cx).update(cx, |tags, cx| {
                let last = tags.list().last().map(|t| t.id);
                last.filter(|id| *id > 5).map(|id| tags.delete(id, cx))
            })
        });
    }
    panic!("no se llega a «Ver iconos» con el teclado");
}

#[gpui::test]
fn folder_sizes_appear_sort_and_refresh(cx: &mut TestAppContext) {
    let dir = sample("tamaños");
    std::fs::create_dir(dir.0.join("alfa").join("mas")).unwrap();
    std::fs::write(dir.0.join("alfa").join("mas").join("b"), vec![0; 2999]).unwrap();
    std::fs::write(dir.0.join("beta").join("c"), vec![0; 5 * 1024]).unwrap();
    let (ws, cx) = open(&dir.0, cx);
    let size = |ws: &Workspace, cx: &App, name: &str| ws.pane().read(cx).size_text(name, cx);
    wait(&ws, cx, "los tamaños", |ws, cx| {
        size(ws, cx, "alfa") == Some(format_size(3000))
            && size(ws, cx, "beta") == Some(format_size(5 * 1024))
    });
    // De mayor a menor: por nombre seria al reves.
    ws.update(cx, |ws, cx| {
        ws.pane()
            .update(cx, |p, cx| p.sort_by(rx_core::SortBy::Size, cx))
    });
    wait(&ws, cx, "el orden por tamaño", |ws, cx| {
        names(ws, cx)[..2] == ["beta", "alfa"]
    });
    // Al cambiar algo dentro se vuelve a calcular, y la carpeta se recoloca.
    std::fs::write(dir.0.join("alfa").join("grande"), vec![0; 9000]).unwrap();
    cx.simulate_keystrokes("f5");
    wait(&ws, cx, "el tamaño nuevo", |ws, cx| {
        size(ws, cx, "alfa") == Some(format_size(12_000)) && names(ws, cx)[..2] == ["alfa", "beta"]
    });
    cx.update(|_, cx| {
        Settings::global(cx).update(cx, |s, cx| s.change(|p| p.folder_sizes = false, cx))
    });
    wait(&ws, cx, "sin tamaños", |ws, cx| {
        size(ws, cx, "alfa").is_none()
    });
}

fn tagged(name: &str, path: &Path, cx: &App) -> bool {
    let tags = Tags::global(cx).read(cx);
    tags.of(path).iter().any(|t| *t.name == *name)
}

#[gpui::test]
fn tags_follow_files_and_filter(cx: &mut TestAppContext) {
    let dir = sample("etiquetas");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "la carpeta", |ws, cx| has(ws, cx, "Árbol.txt"));
    let inside = dir.0.join("alfa").join("dentro.txt");
    let photo = dir.0.join("foto2.png");
    cx.update(|_, cx| {
        Tags::global(cx).update(cx, |tags, cx| {
            tags.set(&[inside.clone(), photo.clone()], 1, true, cx)
        })
    });
    // Mover o cambiar el nombre de la carpeta se lleva las etiquetas de dentro.
    let request = Request::Rename {
        path: dir.0.join("alfa"),
        name: "gamma".into(),
    };
    ws.update(cx, |ws, cx| ws.request(request, cx));
    let moved = dir.0.join("gamma").join("dentro.txt");
    wait(&ws, cx, "la etiqueta en su sitio nuevo", |_, cx| {
        tagged("Importante", &moved, cx) && !tagged("Importante", &inside, cx)
    });
    ws.update(cx, |ws, cx| ws.request(Request::Undo, cx));
    wait(&ws, cx, "la etiqueta tras deshacer", |_, cx| {
        tagged("Importante", &inside, cx)
    });
    settle(&ws, cx);
    // Pulsar la etiqueta enseña todo lo que la tiene, este donde este.
    ws.update_in(cx, |ws, window, cx| ws.show_tag(1, window, cx));
    wait(&ws, cx, "lo etiquetado", |ws, cx| {
        let mut found = names(ws, cx);
        found.sort();
        found == ["dentro.txt", "foto2.png"]
    });
    // En la carpeta, solo lo suyo.
    ws.update(cx, |ws, cx| {
        ws.pane().update(cx, |p, cx| p.set_scope(Scope::Here, cx))
    });
    wait(&ws, cx, "lo etiquetado aqui", |ws, cx| {
        names(ws, cx) == ["foto2.png"]
    });
    // Copiar no duplica la etiqueta; quitarla actualiza lo que se ve.
    cx.update(|_, cx| {
        Tags::global(cx).update(cx, |tags, cx| {
            tags.set(std::slice::from_ref(&photo), 1, false, cx)
        })
    });
    wait(&ws, cx, "sin resultados", |ws, cx| names(ws, cx).is_empty());
}

#[gpui::test]
fn tags_are_created_renamed_and_deleted(cx: &mut TestAppContext) {
    let dir = sample("etiqueta-nueva");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "la carpeta", |ws, cx| has(ws, cx, "Árbol.txt"));
    let file = dir.0.join("Árbol.txt");
    let choose = |own: Own, cx: &mut VisualTestContext| {
        let paths = [file.clone()];
        ws.update_in(cx, |ws, window, cx| {
            ws.choose_tag(own, &paths, window, cx);
        });
        cx.run_until_parked();
    };
    choose(Own::NewTag, cx);
    // Un nombre repetido no se acepta y se puede corregir.
    cx.simulate_input("trabajo");
    cx.simulate_keystrokes("enter");
    assert!(cx.read(|cx| ws.read(cx).naming_tag.is_some()));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Viaje a Roma");
    cx.simulate_keystrokes("enter");
    assert!(cx.read(|cx| ws.read(cx).naming_tag.is_none()));
    assert!(cx.read(|cx| tagged("Viaje a Roma", &file, cx)));
    let id = cx.read(|cx| Tags::global(cx).read(cx).of(&file)[0].id);
    ws.update_in(cx, |ws, window, cx| ws.show_tag(id, window, cx));
    wait(&ws, cx, "lo etiquetado", |ws, cx| {
        names(ws, cx) == ["Árbol.txt"]
    });
    // Si se usa, pregunta antes. El archivo sigue en su sitio.
    choose(Own::DeleteTag(id), cx);
    let asked = |ws: &Workspace, cx: &App| ws.operations.read(cx).question().is_some();
    assert!(cx.read(|cx| asked(ws.read(cx), cx)));
    ws.update_in(cx, |ws, window, cx| {
        ws.answer(Some(Answer::Yes), window, cx)
    });
    assert!(cx.read(|cx| Tags::global(cx).read(cx).tag(id).is_none()));
    assert!(file.exists());
}

#[gpui::test]
fn the_menu_and_the_details_show_tags(cx: &mut TestAppContext) {
    let dir = sample("menu-etiquetas");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "la carpeta", |ws, cx| has(ws, cx, "Árbol.txt"));
    cx.simulate_keystrokes("end alt-p");
    cx.run_until_parked();
    assert!(cx.read(|cx| Settings::global(cx).read(cx).preferences().details));
    let selected = cx.read(|cx| ws.read(cx).pane().read(cx).selected_paths());
    assert_eq!(selected.len(), 1);
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tags_menu(Point::default(), window, cx)
    });
    cx.run_until_parked();
    assert!(menu_view(&ws, cx).is_some());
    // La primera es «Importante».
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(menu_view(&ws, cx).is_none());
    assert!(cx.read(|cx| tagged("Importante", &selected[0], cx)));
}

#[gpui::test]
fn a_click_right_after_closing_a_menu_counts(cx: &mut TestAppContext) {
    let dir = sample("clic-tras-menu");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    // La barra lateral empieza bajo el titulo y la barra de rutas; sin carpetas personales aun,
    // se busca la fila de una etiqueta probando hacia abajo.
    let opened = (100..700).step_by(16).any(|y| {
        let at = gpui::point(px(100.), px(y as f32));
        cx.simulate_mouse_move(at, None, Default::default());
        cx.simulate_mouse_down(at, MouseButton::Right, Default::default());
        cx.simulate_mouse_up(at, MouseButton::Right, Default::default());
        cx.run_until_parked();
        menu_view(&ws, cx).is_some()
    });
    assert!(opened);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(menu_view(&ws, cx).is_none());
    let width = cx.update(|window, _| window.viewport_size().width);
    let icons = gpui::point(width - px(100.), px(63.));
    cx.simulate_mouse_move(icons, None, Default::default());
    cx.simulate_click(icons, Default::default());
    cx.run_until_parked();
    assert!(cx.read(|cx| ws.read(cx).pane().read(cx).view()) == ViewMode::Icons);
}

#[gpui::test]
fn rows_never_point_to_another_list(cx: &mut TestAppContext) {
    let dir = sample("filas");
    let (ws, cx) = open(&dir.0, cx);
    wait(&ws, cx, "carga", |ws, cx| names(ws, cx) == SORTED);
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("foto");
    wait(&ws, cx, "filtro", |ws, cx| names(ws, cx).len() == 2);
    // Recien vuelta de una busqueda la lista esta vacia: las filas tambien.
    ws.update(cx, |ws, cx| {
        ws.pane().update(cx, |pane, cx| {
            pane.set_scope(Scope::Everywhere, cx);
            pane.forget_folder_for_test();
            pane.set_scope(Scope::Here, cx);
        })
    });
    assert!(cx.read(|cx| names(ws.read(cx), cx).is_empty()));
    wait(&ws, cx, "la carpeta otra vez", |ws, cx| {
        names(ws, cx) == ["foto2.png", "foto10.png"]
    });
}
