use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

/// Vigila una carpeta (sin subcarpetas) hasta que se suelta.
///
/// Solo avisa de que algo cambio; quien escucha vuelve a leer la carpeta. Asi un desbordamiento
/// del bufer de Windows no puede dejar la vista desactualizada.
pub struct Watcher {
    stop: Arc<OwnedHandle>,
    _thread: JoinHandle<()>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // No se espera al hilo: soltar un Watcher ocurre en la interfaz.
        // SAFETY: el evento sigue abierto mientras exista `stop`.
        let _ = unsafe { SetEvent(raw(&self.stop)) };
    }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: crea un evento sin nombre del que somos los unicos dueños.
    unsafe {
        let handle = CreateEventW(None, true, false, None).map_err(io::Error::other)?;
        Ok(OwnedHandle::from_raw_handle(handle.0))
    }
}

/// Empieza a vigilar `path`. Puede bloquear: llamar desde un hilo de trabajo.
/// `on_change` recibe `false` si la carpeta deja de poder vigilarse (por ejemplo, se borro).
pub fn watch(path: &Path, mut on_change: impl FnMut(bool) + Send + 'static) -> io::Result<Watcher> {
    let dir = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED).0)
        .open(crate::extended(path))?;
    let stop = Arc::new(new_event()?);
    let changed = new_event()?;
    // El primer registro se hace en el hilo; se espera a que este listo para no perder cambios.
    let (ready, is_ready) = std::sync::mpsc::channel();
    let thread = std::thread::spawn({
        let stop = stop.clone();
        move || {
            let handle = HANDLE(dir.as_raw_handle());
            let mut buffer = vec![0u32; 16 * 1024];
            loop {
                let mut overlapped = OVERLAPPED {
                    hEvent: raw(&changed),
                    ..Default::default()
                };
                // SAFETY: `buffer` y `overlapped` viven hasta que la operacion termina: antes de
                // salir o de repetir, siempre se espera con GetOverlappedResult.
                unsafe {
                    let started = ReadDirectoryChangesW(
                        handle,
                        buffer.as_mut_ptr().cast(),
                        (buffer.len() * 4) as u32,
                        false,
                        FILE_NOTIFY_CHANGE_FILE_NAME
                            | FILE_NOTIFY_CHANGE_DIR_NAME
                            | FILE_NOTIFY_CHANGE_SIZE
                            | FILE_NOTIFY_CHANGE_LAST_WRITE
                            | FILE_NOTIFY_CHANGE_ATTRIBUTES,
                        None,
                        Some(&mut overlapped),
                        None,
                    );
                    let _ = ready.send(());
                    if started.is_err() {
                        on_change(false);
                        return;
                    }
                    let signalled =
                        WaitForMultipleObjects(&[raw(&stop), raw(&changed)], false, INFINITE);
                    let mut bytes = 0;
                    if signalled == WAIT_OBJECT_0 {
                        let _ = CancelIoEx(handle, Some(&overlapped));
                        let _ = GetOverlappedResult(handle, &overlapped, &mut bytes, true);
                        return;
                    }
                    if GetOverlappedResult(handle, &overlapped, &mut bytes, true).is_err() {
                        on_change(false);
                        return;
                    }
                }
                on_change(true);
            }
        }
    });
    let _ = is_ready.recv();
    Ok(Watcher {
        stop,
        _thread: thread,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn reports_changes_and_stops() {
        let dir = std::env::temp_dir().join(format!("rx-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (sender, receiver) = channel();
        let watcher = watch(&dir, move |ok| {
            let _ = sender.send(ok);
        })
        .unwrap();
        let next = || receiver.recv_timeout(Duration::from_secs(3));

        std::fs::write(dir.join("ñ.txt"), "x").unwrap();
        assert!(next().unwrap());
        while receiver.recv_timeout(Duration::from_millis(300)).is_ok() {}
        std::fs::remove_file(dir.join("ñ.txt")).unwrap();
        assert!(next().unwrap());

        drop(watcher);
        // Al parar, el hilo termina y suelta el emisor.
        while let Ok(ok) = receiver.recv_timeout(Duration::from_secs(3)) {
            assert!(ok);
        }
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn missing_folder_is_an_error() {
        assert!(watch(Path::new(r"C:\no existe seguro\x"), |_| {}).is_err());
    }
}
