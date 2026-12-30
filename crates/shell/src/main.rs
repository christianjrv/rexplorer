//! Proceso que carga las extensiones de otros programas: menus, iconos y miniaturas.
//! Si una falla o se cuelga, muere este proceso y no la ventana.
//!
//! `rexplorer-shell [--bloquear={clsid}]...`. Se maneja por la entrada y salida estandar.

#![windows_subsystem = "windows"]

mod block;
mod culprit;
mod images;
mod linger;
mod menu;
mod open;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::os::windows::io::FromRawHandle;
use std::sync::{Arc, Mutex};

use rx_ipc::{Command, Reply, Request, Response, read_message, write_message};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
};
use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE, SetStdHandle};
use windows::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

/// Salida compartida por todos los hilos.
#[derive(Clone)]
pub struct Output(Arc<Mutex<BufWriter<File>>>);

impl Output {
    pub fn send(&self, id: u64, reply: Reply) {
        // Si la ventana ya se cerro no hay a quien responder.
        let _ = write_message(&mut *self.0.lock().unwrap(), &Response { id, reply });
    }
}

/// Prepara COM y OLE en un hilo que hablara con el shell.
pub fn init_apartment() {
    // SAFETY: el apartamento dura lo que el hilo; este proceso se termina de golpe al final.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let _ = OleInitialize(None);
    }
}

fn main() {
    // SAFETY: configuracion del proceso antes de crear ningun hilo.
    let output = unsafe {
        // Un fallo de una extension no debe abrir ventanas de error.
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // La salida real queda en exclusiva: lo que imprima una extension no se mezcla.
        let handle = GetStdHandle(STD_OUTPUT_HANDLE).expect("sin salida estandar");
        let _ = SetStdHandle(STD_OUTPUT_HANDLE, Default::default());
        Output(Arc::new(Mutex::new(BufWriter::new(File::from_raw_handle(
            handle.0,
        )))))
    };
    let testing = std::env::var_os("RX_SHELL_TEST").is_some();
    block::init(std::env::args().filter_map(|a| a.strip_prefix("--bloquear=").map(str::to_owned)));
    let images = images::Images::new(output.clone());
    let mut menus: HashMap<u64, menu::Menu> = HashMap::new();
    let mut input = BufReader::new(std::io::stdin());
    // Este hilo solo reparte: siempre puede atender un cierre, aunque los demas esten colgados.
    while let Ok(Some(Request { id, command })) = read_message(&mut input) {
        match command {
            Command::Icon { .. } | Command::Thumbnail { .. } => images.push(id, command),
            Command::ItemMenu { paths, extended } => {
                menus.insert(
                    id,
                    menu::Menu::open(id, menu::Of::Items(paths), extended, &output),
                );
            }
            Command::FolderMenu { folder, extended } => {
                menus.insert(
                    id,
                    menu::Menu::open(id, menu::Of::Folder(folder), extended, &output),
                );
            }
            Command::Invoke { menu, item } => match menus.get(&menu) {
                Some(menu) => menu.invoke(id, item),
                None => output.send(id, Reply::Failed("El menú ya no existe".into())),
            },
            Command::CloseMenu { menu } => {
                menus.remove(&menu);
            }
            Command::Open { path } => open::open(id, path, output.clone()),
            Command::Properties { paths } => open::properties(id, paths, output.clone()),
            Command::TestCrash if testing => std::process::abort(),
            Command::TestCrash => {}
        }
    }
    drop(menus);
    linger::wait_until_idle();
    // Salir de forma ordenada ejecutaria codigo de extensiones que pueden estar colgadas.
    // SAFETY: termina este mismo proceso.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
}
