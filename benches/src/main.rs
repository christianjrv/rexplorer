//! Generador de carpetas de prueba y mediciones del listado.
//!
//!   rx-bench gen  <carpeta> <cantidad> <bytes>
//!   rx-bench list <carpeta>
//!   rx-bench aislado <programa> [argumentos]   (con su propio portapapeles y escritorio)
//!   rx-bench copy <origen> <carpeta de destino>

use std::path::Path;
use std::time::Instant;
use std::{env, fs, thread};

use rx_core::{Direction, SortBy};
use rx_fs::{Cancel, ListEvent, list_sorted};
use rx_ops::{Job, Kind, into_folder, transfer};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
    GetUserObjectInformationW, SetProcessWindowStation, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, INFINITE, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    STARTUPINFOW, WaitForSingleObject,
};
use windows::core::{PWSTR, w};

const REPEATS: usize = 15;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["gen", dir, count, bytes] => generate(
            Path::new(dir),
            count.parse().unwrap(),
            bytes.parse().unwrap(),
        ),
        ["list", dir] => list(Path::new(dir)),
        ["aislado", program, ..] => std::process::exit(isolated(program, &args[2..])),
        ["copy", from, to] => copy(Path::new(from), Path::new(to)),
        _ => eprintln!(
            "uso: rx-bench gen <carpeta> <cantidad> <bytes> | list <carpeta> | copy <origen> <destino>"
        ),
    }
}

fn generate(dir: &Path, count: usize, bytes: usize) {
    assert!(!dir.exists(), "{} ya existe; no se toca", dir.display());
    fs::create_dir_all(dir).unwrap();
    const EXTENSIONS: [&str; 8] = ["txt", "png", "jpg", "pdf", "docx", "rs", "mp4", "zip"];
    const NAMES: [&str; 6] = [
        "foto",
        "Informe",
        "canción",
        "año",
        "Árbol",
        "nota larga de ejemplo",
    ];
    let threads = 8;
    thread::scope(|scope| {
        for t in 0..threads {
            scope.spawn(move || {
                let data = vec![b'x'; bytes];
                for i in (t..count).step_by(threads) {
                    let name = format!("{} {i}.{}", NAMES[i % 6], EXTENSIONS[i / 6 % 8]);
                    fs::write(dir.join(name), &data).unwrap();
                }
            });
        }
    });
    println!("{count} archivos en {}", dir.display());
}

fn list(dir: &Path) {
    let (mut first, mut done, mut std_time) = (vec![], vec![], vec![]);
    let mut count = 0;
    for _ in 0..REPEATS {
        let start = Instant::now();
        let mut seen = false;
        list_sorted(
            dir,
            SortBy::Name,
            Direction::Ascending,
            &Cancel::default(),
            |event| {
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                if !std::mem::replace(&mut seen, true) {
                    first.push(elapsed);
                }
                if let ListEvent::Done(entries) = event {
                    done.push(elapsed);
                    count = entries.len();
                }
            },
        )
        .unwrap();

        let start = Instant::now();
        let n = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok()?.metadata().ok())
            .count();
        std_time.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(n, count);
    }
    println!("{count} elementos, {REPEATS} repeticiones (ms)");
    report("primeras filas", first);
    report("completa y ordenada", done);
    report("std::fs::read_dir sin ordenar", std_time);
}

/// Ejecuta un programa en una estacion de ventanas nueva: no ve ni toca el portapapeles, el
/// teclado o las ventanas de la sesion del usuario. Devuelve su codigo de salida.
fn isolated(program: &str, args: &[String]) -> i32 {
    let mut command = format!("\"{program}\"");
    for arg in args {
        command += &format!(" \"{arg}\"");
    }
    let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
    const ALL_ACCESS: u32 = 0x000F_037F;
    // SAFETY: todas las cadenas viven durante las llamadas; al terminar el proceso, Windows
    // destruye la estacion y su escritorio.
    unsafe {
        let original = GetProcessWindowStation().unwrap();
        let station = CreateWindowStationW(None, 0, ALL_ACCESS, None).unwrap();
        // El nombre lo pone Windows: elegirlo exige ser administrador.
        let mut name = [0u16; 128];
        GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )
        .unwrap();
        let end = name.iter().position(|&c| c == 0).unwrap();
        let desktop = format!("{}\\d", String::from_utf16_lossy(&name[..end]));
        let desktop: Vec<u16> = desktop.encode_utf16().chain([0]).collect();
        SetProcessWindowStation(station).unwrap();
        let _desktop =
            CreateDesktopW(w!("d"), None, None, DESKTOP_CONTROL_FLAGS(0), 0x01FF, None).unwrap();
        SetProcessWindowStation(original).unwrap();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_ptr().cast_mut()),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessW(
            None,
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &startup,
            &mut process,
        )
        .unwrap();
        WaitForSingleObject(process.hProcess, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(process.hProcess, &mut code).unwrap();
        code as i32
    }
}

fn copy(from: &Path, to: &Path) {
    let start = Instant::now();
    let (pairs, failures) = into_folder(Kind::Copy, &[from.to_path_buf()], to);
    assert!(failures.is_empty(), "{failures:?}");
    let report = transfer(
        Kind::Copy,
        pairs,
        |_| panic!("el destino no esta vacio"),
        &Job::default(),
    );
    println!(
        "{} archivos copiados en {:.1} s, {} fallos",
        report.done,
        start.elapsed().as_secs_f64(),
        report.failures.len()
    );
}

fn report(label: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    println!(
        "  {label:<30} mediana {:>8.2}   max {:>8.2}",
        values[values.len() / 2],
        values[values.len() - 1]
    );
}
