//! Averigua que extension tiene detenido a un hilo.

use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rx_ipc::Culprit;
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext,
};
use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::ProcessStatus::{
    EnumProcessModules, GetModuleFileNameExW, GetModuleInformation, MODULEINFO,
};
use windows::Win32::System::Threading::{GetCurrentProcess, ResumeThread, SuspendThread};
use windows::core::{HSTRING, w};

#[repr(align(16))]
struct Aligned(CONTEXT);

struct Module {
    start: usize,
    end: usize,
    path: PathBuf,
}

/// La extension mas reciente en la pila del hilo que no sea de Windows ni nuestra.
pub fn find(thread: HANDLE) -> Option<Culprit> {
    let ours = std::env::current_exe().ok()?;
    let windows = PathBuf::from(std::env::var_os("SystemRoot")?);
    let foreign: Vec<Module> = modules()
        .into_iter()
        .filter(|m| m.path != ours && !starts_with(&m.path, &windows))
        .collect();
    let stack = copy_stack(thread)?;
    let module = stack
        .iter()
        .find_map(|&value| foreign.iter().find(|m| (m.start..m.end).contains(&value)))?;
    let dll = &module.path;
    let name = description(dll)
        .or_else(|| Some(dll.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_default();
    Some(Culprit {
        name,
        dll: (&**dll).into(),
        classes: classes(dll),
    })
}

/// Los controladores de video y similares cuelgan de `DriverStore`: tambien son de terceros.
fn starts_with(path: &Path, windows: &Path) -> bool {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    let path = lower(path);
    path.starts_with(&lower(windows)) && !path.contains("driverstore")
}

/// Primero el contador de programa y despues la pila, de lo mas reciente a lo mas antiguo.
fn copy_stack(thread: HANDLE) -> Option<Vec<usize>> {
    const LIMIT: usize = 64 * 1024;
    // Todo reservado de antemano: con el hilo suspendido no se puede pedir memoria, porque
    // podria tener cogido el cerrojo del monton.
    let mut values = vec![0usize; LIMIT + 1];
    let mut context = Aligned(CONTEXT {
        ContextFlags: CONTEXT_CONTROL_AMD64,
        ..Default::default()
    });
    let mut memory = MEMORY_BASIC_INFORMATION::default();
    let mut count = 0;
    // SAFETY: el hilo pertenece a este proceso y esta suspendido mientras se copia su pila; se
    // leen solo direcciones de la region confirmada que contiene su puntero de pila.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return None;
        }
        if GetThreadContext(thread, &mut context.0).is_ok() {
            let stack = context.0.Rsp as usize;
            let size = size_of::<MEMORY_BASIC_INFORMATION>();
            if VirtualQuery(Some(stack as *const _), &mut memory, size) != 0 {
                let end = memory.BaseAddress as usize + memory.RegionSize;
                count = ((end - stack) / size_of::<usize>()).min(LIMIT);
                values[0] = context.0.Rip as usize;
                std::ptr::copy_nonoverlapping(
                    stack as *const usize,
                    values.as_mut_ptr().add(1),
                    count,
                );
            }
        }
        ResumeThread(thread);
    }
    values.truncate(count + 1);
    (count > 0).then_some(values)
}

fn modules() -> Vec<Module> {
    let mut handles = vec![HMODULE::default(); 2048];
    let mut needed = 0;
    // SAFETY: consultas sobre este mismo proceso con buferes de los tamaños indicados.
    unsafe {
        let process = GetCurrentProcess();
        let bytes = size_of_val(&handles[..]) as u32;
        if EnumProcessModules(process, handles.as_mut_ptr(), bytes, &mut needed).is_err() {
            return Vec::new();
        }
        handles.truncate(needed as usize / size_of::<HMODULE>());
        handles
            .into_iter()
            .filter_map(|handle| {
                let mut info = MODULEINFO::default();
                let size = size_of::<MODULEINFO>() as u32;
                GetModuleInformation(process, handle, &mut info, size).ok()?;
                let mut name = [0u16; 1024];
                let length = GetModuleFileNameExW(Some(process), Some(handle), &mut name);
                let start = info.lpBaseOfDll as usize;
                Some(Module {
                    start,
                    end: start + info.SizeOfImage as usize,
                    path: std::ffi::OsString::from_wide(&name[..length as usize]).into(),
                })
            })
            .collect()
    }
}

/// Nombre legible segun la informacion de version del archivo.
fn description(dll: &Path) -> Option<String> {
    let path = HSTRING::from(dll.as_os_str());
    // SAFETY: los punteros devueltos apuntan dentro de `data`, que vive hasta el final.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).ok()?;
        let query = |key: &HSTRING| {
            let mut pointer = std::ptr::null_mut();
            let mut length = 0;
            VerQueryValueW(data.as_ptr().cast(), key, &mut pointer, &mut length)
                .as_bool()
                .then_some((pointer.cast::<u16>(), length as usize))
        };
        let (language, _) = query(&HSTRING::from(
            w!("\\VarFileInfo\\Translation").to_string().ok()?,
        ))?;
        let (language, codepage) = (*language, *language.add(1));
        for field in ["FileDescription", "ProductName"] {
            let key = format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\{field}");
            if let Some((text, length)) = query(&HSTRING::from(key)) {
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
                let text = text.trim_end_matches('\0').trim();
                if !text.is_empty() {
                    return Some(text.to_owned());
                }
            }
        }
        None
    }
}

/// Clases que declara esa DLL en el registro. Solo lectura.
fn classes(dll: &Path) -> Vec<String> {
    if let Some((class, fake)) = std::env::var("RX_SHELL_FAKE")
        .ok()
        .as_deref()
        .and_then(|v| v.split_once('='))
        && same_file(Path::new(fake), dll)
    {
        return vec![class.to_owned()];
    }
    let Ok(root) = windows_registry::CLASSES_ROOT.open("CLSID") else {
        return Vec::new();
    };
    let Ok(keys) = root.keys() else {
        return Vec::new();
    };
    keys.filter(|class| {
        root.open(format!("{class}\\InprocServer32"))
            .and_then(|key| key.get_string(""))
            .is_ok_and(|server| same_file(Path::new(server.trim_matches('"')), dll))
    })
    .collect()
}

/// Compara el nombre antes de tocar el disco: el registro tiene miles de entradas.
fn same_file(a: &Path, b: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_ascii_lowercase());
    name(a) == name(b)
        && match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}
