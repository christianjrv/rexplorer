use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rx_ipc::{Reply, WidePath};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    BHID_DataObject, IShellLinkW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    SHMultiFileProperties, SHOP_FILEPATH, SHObjectProperties, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_SHOWNORMAL, TranslateMessage,
};
use windows::core::{HSTRING, Interface, PCWSTR, Result};

use crate::linger::{self, ThreadRef, Working};
use crate::{Output, menu};

pub fn open(id: u64, path: WidePath, output: Output) {
    let working = Working::start();
    std::thread::spawn(move || {
        let _working = working;
        crate::init_apartment();
        let thread = ThreadRef::install();
        let before = thread.count();
        let path = PathBuf::from(&path);
        if let Some(folder) = linked_folder(&path) {
            return output.send(id, Reply::Folder((&*folder).into()));
        }
        output.send(
            id,
            match execute(&path) {
                Ok(()) => Reply::Done,
                Err(error) => Reply::Failed(error.message()),
            },
        );
        pump_until_done(thread, before);
    });
}

/// Carpeta a la que apunta un acceso directo.
fn linked_folder(path: &Path) -> Option<PathBuf> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
    {
        return None;
    }
    let mut target = [0u16; 1024];
    // SAFETY: COM esta inicializado en este hilo y los buferes viven toda la llamada.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .ok()?;
        link.GetPath(&mut target, &mut WIN32_FIND_DATAW::default(), 0)
            .ok()?;
    }
    let end = target.iter().position(|&c| c == 0)?;
    let target = PathBuf::from(String::from_utf16(&target[..end]).ok()?);
    target.is_dir().then_some(target)
}

fn execute(path: &Path) -> Result<()> {
    let file = HSTRING::from(path.as_os_str());
    let folder = HSTRING::from(path.parent().unwrap_or(path).as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: las cadenas viven toda la llamada.
    unsafe { ShellExecuteExW(&mut info) }
}

pub fn properties(id: u64, paths: Vec<WidePath>, output: Output) {
    let working = Working::start();
    std::thread::spawn(move || {
        let _working = working;
        crate::init_apartment();
        let thread = ThreadRef::install();
        let before = thread.count();
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let shown = match &paths[..] {
            // SAFETY: la cadena vive toda la llamada.
            [only] => unsafe {
                SHObjectProperties(None, SHOP_FILEPATH, &HSTRING::from(only.as_os_str()), None).ok()
            },
            _ => menu::item_array(&paths).and_then(|array| {
                // SAFETY: el objeto de datos vive toda la llamada.
                unsafe {
                    let data: IDataObject = array.BindToHandler(None, &BHID_DataObject)?;
                    SHMultiFileProperties(&data, 0)
                }
            }),
        };
        output.send(
            id,
            match shown {
                Ok(()) => Reply::Done,
                Err(error) => Reply::Failed(error.message()),
            },
        );
        pump_until_done(thread, before);
    });
}

/// Atiende los mensajes de este hilo mientras quede algo de lo que puso en marcha: ventanas
/// abiertas o trabajo del shell en segundo plano (mas referencias que `before`).
pub fn pump_until_done(thread: ThreadRef, before: i32) {
    const STEP: Duration = Duration::from_millis(10);
    // Las propiedades tardan un poco en aparecer.
    const QUIET: Duration = Duration::from_secs(2);
    // Hay extensiones que nunca sueltan su referencia.
    const HELD: Duration = Duration::from_secs(60);
    let mut last_window = Instant::now();
    loop {
        pump();
        if linger::has_visible_window() {
            last_window = Instant::now();
        }
        // Un dialogo aun oculto se esta preparando: sus paginas pueden tardar.
        let preparing = thread.count() > before || linger::has_hidden_dialog();
        let limit = if preparing { HELD } else { QUIET };
        if last_window.elapsed() >= limit {
            return;
        }
        std::thread::sleep(STEP);
    }
}

pub fn pump() {
    let mut message = MSG::default();
    // SAFETY: bucle de mensajes corriente de este hilo.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
