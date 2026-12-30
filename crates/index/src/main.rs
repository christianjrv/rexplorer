//! `rexplorer-index instalar <SID> | desinstalar | servicio <SID> | estado | buscar <texto>`
//!
//! Los dos primeros requieren administrador. `servicio` solo lo usa Windows.

use std::io;
use std::sync::{Arc, OnceLock};

use rx_index::client::Client;
use rx_index::server::Server;
use rx_index::setup;
use windows::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};
use windows::core::PWSTR;

static SERVER: OnceLock<Arc<Server>> = OnceLock::new();
static USER: OnceLock<String> = OnceLock::new();
static STATUS: OnceLock<isize> = OnceLock::new();

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["instalar", user] => setup::install(user),
        ["desinstalar"] => setup::uninstall(),
        ["servicio", user] => serve(user),
        ["estado"] => status(),
        ["buscar", text] => search(text),
        // El resultado va a un archivo: al ejecutar como administrador no hay consola.
        ["comprobar", folder, scratch, output] => {
            rx_index::check::check(folder.as_ref(), scratch.as_ref())
                .or_else(|e| Ok(format!("ERROR: {e}")))
                .and_then(|text| std::fs::write(output, text))
        }
        _ => Err(io::Error::other(
            "uso: rexplorer-index instalar <SID> | desinstalar | estado | buscar <texto>",
        )),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        // Quien lo lanzo como administrador solo recibe este numero.
        const GENERIC_FAILURE: i32 = 31;
        std::process::exit(error.raw_os_error().map_or(GENERIC_FAILURE, win32_code));
    }
}

/// Los errores de COM envuelven el codigo de Windows en los 16 bits bajos.
fn win32_code(code: i32) -> i32 {
    if code < 0 { code & 0xFFFF } else { code }
}

fn status() -> io::Result<()> {
    for volume in Client::default().status()? {
        let state = match (&volume.error, volume.ready) {
            (Some(error), _) => error.as_str(),
            (None, true) => "listo",
            (None, false) => "leyendo",
        };
        println!("{} {state}, {} nombres", volume.drive, volume.files);
    }
    Ok(())
}

fn search(text: &str) -> io::Result<()> {
    let started = std::time::Instant::now();
    let found = Client::default().search(text, rx_fs::clock(), None, true, 50)?;
    for entry in &found.entries {
        let folder = entry.location.as_deref().map(|f| f.display().to_string());
        println!("{}\\{}", folder.unwrap_or_default(), entry.name);
    }
    println!("{} en {:?}", found.total, started.elapsed());
    Ok(())
}

fn serve(user: &str) -> io::Result<()> {
    if !setup::is_valid_sid(user) {
        return Err(io::Error::other("usuario no válido"));
    }
    let _ = USER.set(user.into());
    let mut name: Vec<u16> = "rexplorer-index\0".encode_utf16().collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: la tabla y el nombre viven hasta que el servicio termina.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }?;
    Ok(())
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    let server = SERVER.get_or_init(Arc::default).clone();
    // SAFETY: el nombre es estatico y `control` no usa el contexto.
    let handle = unsafe { RegisterServiceCtrlHandlerExW(setup::SERVICE, Some(control), None) };
    let Ok(handle) = handle else { return };
    let _ = STATUS.set(handle.0 as isize);
    report(SERVICE_RUNNING, 0);
    let user = USER.get().map_or("", String::as_str);
    let result = setup::data_folder().and_then(|folder| server.run(folder, user));
    let code = result.map_or_else(|e| win32_code(e.raw_os_error().unwrap_or(31)), |()| 0);
    report(SERVICE_STOPPED, code as u32);
}

unsafe extern "system" fn control(
    code: u32,
    _: u32,
    _: *mut core::ffi::c_void,
    _: *mut core::ffi::c_void,
) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, 0);
            if let Some(server) = SERVER.get() {
                server.stop();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

fn report(state: SERVICE_STATUS_CURRENT_STATE, code: u32) {
    let Some(&handle) = STATUS.get() else { return };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: code,
        // Guardar los indices puede llevar unos segundos.
        dwWaitHint: if state == SERVICE_STOP_PENDING {
            30_000
        } else {
            0
        },
        ..Default::default()
    };
    // SAFETY: el descriptor de estado es valido hasta que el servicio termina.
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(handle as *mut _), &status) };
}
