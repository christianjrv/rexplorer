//! Pruebas contra el proceso real.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use rx_ipc::{Command, Host, IconOf, MenuItem, Reply, Response};

struct Shell {
    host: Option<Host>,
    responses: Receiver<Option<Response>>,
}

impl Shell {
    fn start(args: &[&str]) -> Self {
        let (sender, responses) = channel();
        let program = PathBuf::from(env!("CARGO_BIN_EXE_rexplorer-shell"));
        let args = args.iter().map(Into::into).collect();
        let host = Host::start(program, args, move |r| {
            let _ = sender.send(r);
        });
        Self {
            host: Some(host),
            responses,
        }
    }

    fn send(&self, id: u64, command: Command) {
        self.host.as_ref().unwrap().send(id, command);
    }

    /// Respuesta a `id`; `None` si el proceso termino.
    #[track_caller]
    fn wait(&self, id: u64) -> Option<Reply> {
        loop {
            let response = self
                .responses
                .recv_timeout(Duration::from_secs(20))
                .expect("respuesta");
            match response {
                Some(r) if r.id == id => return Some(r.reply),
                Some(_) => {}
                None => return None,
            }
        }
    }

    #[track_caller]
    fn menu(&self, id: u64, path: &Path) -> Vec<MenuItem> {
        self.send(
            id,
            Command::ItemMenu {
                paths: vec![path.into()],
                extended: false,
            },
        );
        match self.wait(id) {
            Some(Reply::Menu(items)) => items,
            other => panic!("se esperaba un menu: {other:?}"),
        }
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let base = PathBuf::from(base.display().to_string().trim_start_matches(r"\\?\"));
        let path = base.join(format!("rx-shell-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Imagen BMP de 64x32: mitad izquierda roja y mitad derecha azul.
fn bmp() -> Vec<u8> {
    let (width, height) = (64u32, 32u32);
    let size = width * height * 4;
    let mut out = Vec::from(*b"BM");
    for value in [
        54 + size,
        0,
        54,
        40,
        width,
        height,
        1 | 32 << 16,
        0,
        size,
        0,
        0,
        0,
        0,
    ] {
        out.extend(value.to_le_bytes());
    }
    for _ in 0..height {
        for x in 0..width {
            out.extend(if x < width / 2 {
                [0, 0, 255, 255]
            } else {
                [255, 0, 0, 255]
            });
        }
    }
    out
}

#[test]
fn icons_and_thumbnails() {
    let dir = TempDir::new("imagenes");
    let picture = dir.file("foto.bmp", &bmp());
    let shell = Shell::start(&[]);
    let icons = [
        IconOf::Folder,
        IconOf::Extension("txt".into()),
        IconOf::Extension("extension-desconocida".into()),
        IconOf::Path(Path::new(r"C:\Windows\explorer.exe").into()),
    ];
    let mut seen = Vec::new();
    for (id, of) in icons.into_iter().enumerate() {
        shell.send(id as u64, Command::Icon { of, size: 48 });
        let Some(Reply::Image(Some(image))) = shell.wait(id as u64) else {
            panic!("icono {id}")
        };
        assert_eq!((image.width, image.height), (48, 48));
        assert_eq!(image.bgra.len(), 48 * 48 * 4);
        assert!(
            image.bgra.iter().skip(3).step_by(4).any(|&a| a > 200),
            "icono {id} vacio"
        );
        assert!(
            image.bgra.iter().skip(3).step_by(4).any(|&a| a == 0),
            "icono {id} sin fondo"
        );
        assert!(!seen.contains(&image));
        seen.push(image);
    }
    shell.send(
        10,
        Command::Thumbnail {
            path: (&*picture).into(),
            size: 32,
        },
    );
    let Some(Reply::Image(Some(image))) = shell.wait(10) else {
        panic!("miniatura")
    };
    assert!(image.width == 32 && image.height == 16, "{image:?}");
    let middle = (image.width * image.height / 2) as usize * 4;
    assert_eq!(
        image.bgra[middle..middle + 4],
        [0, 0, 255, 255],
        "rojo a la izquierda"
    );
    // Sin miniatura posible y sin archivo.
    let text = dir.file("vacio.xyz", b"");
    for (id, path) in [(11, text), (12, dir.0.join("no existe.png"))] {
        shell.send(
            id,
            Command::Thumbnail {
                path: (&*path).into(),
                size: 32,
            },
        );
        assert_eq!(shell.wait(id), Some(Reply::Image(None)));
    }
}

#[test]
fn a_menu_lists_and_runs_commands() {
    let dir = TempDir::new("menu");
    let file = dir.file("nota.txt", b"x");
    let shell = Shell::start(&[]);
    let items = shell.menu(1, &file);
    let verbs: Vec<_> = items.iter().filter_map(|i| i.verb.as_deref()).collect();
    assert!(
        verbs.contains(&"copy") && verbs.contains(&"properties"),
        "{verbs:?}"
    );
    assert!(
        items.iter().any(|i| !i.children.is_empty()),
        "debe haber submenus (Enviar a)"
    );
    assert!(
        items
            .iter()
            .all(|i| i.separator || !i.label.contains('&') || i.label.contains(" & "))
    );
    // «Crear acceso directo» es el unico verbo propio de Windows con efecto visible en disco.
    let link = items
        .iter()
        .find(|i| i.verb.as_deref() == Some("link"))
        .expect("link");
    shell.send(
        2,
        Command::Invoke {
            menu: 1,
            item: link.id.unwrap(),
        },
    );
    assert_eq!(shell.wait(2), Some(Reply::Done));
    let created = || {
        std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.path().extension().is_some_and(|x| x == "lnk"))
    };
    let started = Instant::now();
    while !created() && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(created());
    // Fondo de la carpeta y seleccion multiple.
    shell.send(
        3,
        Command::FolderMenu {
            folder: (&*dir.0).into(),
            extended: false,
        },
    );
    assert!(matches!(shell.wait(3), Some(Reply::Menu(items)) if !items.is_empty()));
    let other = dir.file("otra.txt", b"y");
    let paths = vec![(&*file).into(), (&*other).into()];
    shell.send(
        4,
        Command::ItemMenu {
            paths,
            extended: true,
        },
    );
    assert!(matches!(shell.wait(4), Some(Reply::Menu(items)) if !items.is_empty()));
    shell.send(5, Command::Invoke { menu: 999, item: 0 });
    assert!(matches!(shell.wait(5), Some(Reply::Failed(_))));
    // Al cerrarse la ventana termina por si solo, tras el margen para trabajo pendiente.
    let mut shell = shell;
    shell.host = None;
    assert_eq!(shell.wait(6), None);
}

#[test]
fn shortcuts_to_folders_are_followed() {
    let dir = TempDir::new("enlace");
    let target = dir.0.join("destino ñ");
    std::fs::create_dir(&target).unwrap();
    let link = dir.0.join("atajo.lnk");
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.Save()",
        link.display(),
        target.display()
    );
    let status = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .status();
    assert!(status.unwrap().success());
    let shell = Shell::start(&[]);
    shell.send(
        1,
        Command::Open {
            path: (&*link).into(),
        },
    );
    assert_eq!(shell.wait(1), Some(Reply::Folder((&*target).into())));
    shell.send(
        2,
        Command::Open {
            path: (&*dir.0.join("no existe.txt")).into(),
        },
    );
    assert!(matches!(shell.wait(2), Some(Reply::Failed(_))));
}

/// Una extension que no vuelve: se identifica, y al bloquearla el menu sale sin ella.
#[test]
fn a_stuck_extension_is_named_and_can_be_blocked() {
    // La de Windows Defender, presente en todos los equipos, se sustituye por la de prueba.
    const CLASS: &str = "{09A47860-11B0-4DA5-AFA5-26D86198A780}";
    let bin = Path::new(env!("CARGO_BIN_EXE_rexplorer-shell"));
    let dll = find_test_dll(bin);
    // SAFETY: las demas pruebas no leen estas variables.
    unsafe {
        std::env::set_var("RX_SHELL_TEST", "1");
        std::env::set_var("RX_SHELL_FAKE", format!("{CLASS}={}", dll.display()));
    }
    let dir = TempDir::new("colgada");
    let file = dir.file("nota.txt", b"x");
    let shell = Shell::start(&[]);
    let started = Instant::now();
    shell.send(
        1,
        Command::ItemMenu {
            paths: vec![(&*file).into()],
            extended: false,
        },
    );
    let Some(Reply::MenuStuck(Some(culprit))) = shell.wait(1) else {
        panic!("sin responsable")
    };
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    assert!(culprit.name.contains("rx_hang_ext"), "{culprit:?}");
    assert_eq!(culprit.classes, [CLASS]);
    // Aun colgado, el proceso se puede terminar.
    let Shell { host, responses } = shell;
    host.unwrap().kill();
    while let Ok(Some(_)) = responses.recv_timeout(Duration::from_secs(5)) {}

    let shell = Shell::start(&[&format!("--bloquear={CLASS}")]);
    let items = shell.menu(1, &file);
    assert!(items.iter().any(|i| i.verb.as_deref() == Some("copy")));
    // SAFETY: ver arriba.
    unsafe { std::env::remove_var("RX_SHELL_FAKE") };

    // Un fallo mortal solo se lleva a este proceso.
    shell.send(9, Command::TestCrash);
    assert_eq!(shell.wait(9), None);
}

/// Cargo no indica donde deja la DLL de una dependencia: se busca junto al ejecutable.
fn find_test_dll(bin: &Path) -> PathBuf {
    fn search(dir: &Path, depth: usize) -> Option<PathBuf> {
        let entries: Vec<_> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .collect();
        let is_it = |p: &&PathBuf| {
            p.extension().is_some_and(|e| e == "dll")
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("rx_hang_ext"))
        };
        entries.iter().find(is_it).cloned().or_else(|| {
            let dirs = entries.iter().filter(|p| depth > 0 && p.is_dir());
            dirs.into_iter().find_map(|d| search(d, depth - 1))
        })
    }
    let root = bin
        .ancestors()
        .find(|p| p.join("build").is_dir() || p.join("deps").is_dir());
    search(root.unwrap(), 4).expect("falta rx_hang_ext.dll")
}

#[test]
fn closing_the_input_ends_the_process() {
    let mut shell = Shell::start(&[]);
    shell.send(
        1,
        Command::Icon {
            of: IconOf::Folder,
            size: 16,
        },
    );
    assert!(shell.wait(1).is_some());
    let started = Instant::now();
    shell.host = None;
    assert_eq!(shell.wait(2), None);
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// La ventana de propiedades sobrevive al cierre de la aplicacion.
/// Abre una ventana: ejecutar con `rx-bench aislado`, fuera del escritorio del usuario.
#[test]
#[ignore = "abre una ventana"]
fn properties_outlive_the_app() {
    let dir = TempDir::new("propiedades");
    let file = dir.file("nota.txt", b"x");
    let other = dir.file("otra.txt", b"x");
    for paths in [
        vec![(&*file).into()],
        vec![(&*file).into(), (&*other).into()],
    ] {
        let mut shell = Shell::start(&[]);
        shell.send(1, Command::Properties { paths });
        assert_eq!(shell.wait(1), Some(Reply::Done));
        let id = shell.host.as_ref().unwrap().process_id().unwrap();
        shell.host = None;
        // Sin ventana terminaria tras el margen de tres segundos.
        let early = shell.responses.recv_timeout(Duration::from_secs(6));
        let killed = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &id.to_string()])
            .output()
            .unwrap();
        assert!(early.is_err() && killed.status.success(), "se cerro antes");
    }
}
