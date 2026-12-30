//! Envoltorios de Win32. Todas las rutas se pasan en su forma larga.

use std::fs::{Metadata, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

use rx_fs::extended;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_DISK_FULL, ERROR_FILE_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_FILENAME_EXCED_RANGE, ERROR_HANDLE_DISK_FULL, ERROR_LOCK_VIOLATION,
    ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, HANDLE,
    WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, COPYFILE_FLAGS,
    COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetFileInformationByHandle, MOVE_FILE_FLAGS,
    MOVEFILE_REPLACE_EXISTING, MoveFileExW,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows::Win32::System::RestartManager::{
    RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmStartSession,
};
use windows::core::{Error, HSTRING, PCWSTR, PWSTR, Result};

use crate::job::Job;

fn wide(path: &Path) -> HSTRING {
    HSTRING::from(extended(path).as_os_str())
}

/// Existe algo con ese nombre, aunque sea un enlace roto.
pub fn exists(path: &Path) -> bool {
    metadata(path).is_ok()
}

/// Metadatos del propio elemento, sin seguir enlaces.
pub fn metadata(path: &Path) -> std::io::Result<Metadata> {
    std::fs::symlink_metadata(extended(path))
}

/// Carpeta que se puede recorrer: ni un enlace ni una union.
pub fn is_real_dir(path: &Path) -> bool {
    metadata(path).is_ok_and(|m| m.is_dir())
}

/// Tamaño y fecha: lo que debe coincidir para dar por buena una copia.
pub fn stamp(meta: &Metadata) -> (u64, u64) {
    (meta.file_size(), meta.last_write_time())
}

pub fn move_file(from: &Path, to: &Path, replace: bool) -> Result<()> {
    let flags = if replace {
        MOVEFILE_REPLACE_EXISTING
    } else {
        MOVE_FILE_FLAGS(0)
    };
    // SAFETY: ambas cadenas viven toda la llamada.
    unsafe { MoveFileExW(&wide(from), &wide(to), flags) }
}

struct CopyState<'a> {
    job: &'a Job,
    /// Bytes de este archivo ya sumados al total.
    counted: u64,
}

/// Copia un archivo a un nombre que no debe existir. Atiende pausa y cancelacion.
pub fn copy_file(from: &Path, to: &Path, size: u64, job: &Job) -> Result<()> {
    let mut state = CopyState { job, counted: 0 };
    let parameters = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: COPYFILE_FLAGS(COPY_FILE_FAIL_IF_EXISTS.0),
        pfCancel: std::ptr::null_mut(),
        pProgressRoutine: Some(on_copy_progress),
        pvCallbackContext: (&raw mut state).cast(),
    };
    // SAFETY: cadenas, parametros y estado viven hasta que la copia, sincrona, termina.
    let result = unsafe { CopyFile2(&wide(from), &wide(to), Some(&parameters)) };
    match result {
        Ok(()) => {
            job.bytes_done
                .fetch_add(size.saturating_sub(state.counted), Relaxed);
        }
        // Lo que no se llego a copiar no cuenta como avance.
        Err(_) => {
            job.bytes_done.fetch_sub(state.counted, Relaxed);
        }
    }
    result
}

unsafe extern "system" fn on_copy_progress(
    message: *const COPYFILE2_MESSAGE,
    context: *const core::ffi::c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: `context` es el CopyState de copy_file, que solo usa esta copia, y el mensaje es
    // valido durante la llamada; ChunkFinished es el campo que corresponde a ese tipo.
    unsafe {
        let state = &mut *context.cast_mut().cast::<CopyState>();
        if (*message).Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
            let done = (*message).Info.ChunkFinished.uliTotalBytesTransferred;
            state
                .job
                .bytes_done
                .fetch_add(done.saturating_sub(state.counted), Relaxed);
            state.counted = state.counted.max(done);
        }
        if state.job.proceed() {
            COPYFILE2_PROGRESS_CONTINUE
        } else {
            COPYFILE2_PROGRESS_CANCEL
        }
    }
}

/// Numero de serie del volumen que contiene `path`.
pub fn volume_serial(path: &Path) -> Option<u32> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(extended(path))
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: el archivo sigue abierto e `info` es escribible.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    Some(info.dwVolumeSerialNumber)
}

pub fn free_space(folder: &Path) -> Option<u64> {
    let mut free = 0;
    // SAFETY: la cadena y el entero viven toda la llamada.
    unsafe { GetDiskFreeSpaceExW(&wide(folder), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Cuantos archivos conviene copiar a la vez en el disco de `path`.
pub fn parallelism(path: &Path) -> usize {
    let key = rx_fs::volume_key(path);
    if key.starts_with(r"\\") {
        return 4;
    }
    match has_seek_penalty(&key) {
        Some(false) => 8,
        // Un disco duro, o un USB que no lo dice: saltar de un archivo a otro lo hace mas lento.
        _ => 1,
    }
}

fn has_seek_penalty(drive: &str) -> Option<bool> {
    let volume = OpenOptions::new()
        .access_mode(0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(format!(r"\\.\{drive}"))
        .ok()?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut written = 0;
    // SAFETY: entrada y salida son structs vivos con los tamaños indicados.
    unsafe {
        DeviceIoControl(
            HANDLE(volume.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of_val(&query) as u32,
            Some((&raw mut answer).cast()),
            size_of_val(&answer) as u32,
            Some(&mut written),
            None,
        )
    }
    .ok()?;
    Some(answer.IncursSeekPenalty != 0)
}

fn is(error: &Error, codes: &[WIN32_ERROR]) -> bool {
    codes.iter().any(|c| error.code() == c.to_hresult())
}

pub fn is_in_use(error: &Error) -> bool {
    is(error, &[ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION])
}

pub fn describe(error: &Error) -> String {
    if is_in_use(error) {
        "Lo está usando otro programa".into()
    } else if is(error, &[ERROR_ACCESS_DENIED]) {
        "Windows denegó el acceso (sin permiso, de solo lectura o en uso)".into()
    } else if is(error, &[ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]) {
        "Ya no existe".into()
    } else if is(error, &[ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL]) {
        "El disco de destino está lleno".into()
    } else if is(error, &[ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS]) {
        "Ya existe un elemento con ese nombre".into()
    } else if is(error, &[ERROR_FILENAME_EXCED_RANGE]) {
        "El nombre es demasiado largo para ese disco".into()
    } else if is(error, &[ERROR_CANCELLED]) {
        "Cancelado".into()
    } else {
        error.message()
    }
}

/// Programas que tienen abierto `path`, segun Restart Manager. Solo consulta: no cierra nada.
pub fn blockers(path: &Path) -> Vec<String> {
    let plain = HSTRING::from(path.as_os_str());
    let mut session = 0;
    let mut key = [0u16; 33];
    let mut found: Vec<String> = Vec::new();
    // SAFETY: los buferes viven durante las llamadas y la sesion se cierra siempre.
    unsafe {
        if RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) != ERROR_SUCCESS {
            return found;
        }
        let files = [PCWSTR(plain.as_ptr())];
        if RmRegisterResources(session, Some(&files), None, None) == ERROR_SUCCESS {
            let mut list = vec![RM_PROCESS_INFO::default(); 8];
            for _ in 0..3 {
                let (mut needed, mut count, mut reasons) = (0, list.len() as u32, 0);
                let result = RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    Some(list.as_mut_ptr()),
                    &mut reasons,
                );
                if result == ERROR_MORE_DATA {
                    list.resize(needed as usize + 4, RM_PROCESS_INFO::default());
                    continue;
                }
                if result == ERROR_SUCCESS {
                    for process in &list[..count as usize] {
                        let end = process
                            .strAppName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(256);
                        let name = String::from_utf16_lossy(&process.strAppName[..end]);
                        if !found.contains(&name) {
                            found.push(name);
                        }
                    }
                }
                break;
            }
        }
        let _ = RmEndSession(session);
    }
    found
}

/// Borra un archivo o enlace, aunque sea de solo lectura.
pub fn remove_file(path: &Path) -> std::io::Result<()> {
    let long = extended(path);
    let Err(error) = std::fs::remove_file(&long) else {
        return Ok(());
    };
    let meta = std::fs::symlink_metadata(&long)?;
    if !meta.permissions().readonly() {
        return Err(error);
    }
    let mut permissions = meta.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&long, permissions)?;
    let result = std::fs::remove_file(&long);
    if result.is_err() {
        let _ = std::fs::set_permissions(&long, meta.permissions());
    }
    result
}

/// Ruta real, para saber si dos nombres llevan al mismo sitio.
pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(extended(path)).unwrap_or_else(|_| extended(path))
}

pub fn is_exists(error: &Error) -> bool {
    is(error, &[ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS])
}

pub fn set_attributes(path: &Path, attributes: u32) {
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    // Es un detalle cosmetico: si falla, la carpeta copiada sigue siendo valida.
    // SAFETY: la cadena vive toda la llamada.
    let _ = unsafe { SetFileAttributesW(&wide(path), FILE_FLAGS_AND_ATTRIBUTES(attributes)) };
}
