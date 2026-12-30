//! Archivos en el portapapeles, compatibles con el Explorador y otras aplicaciones.
//! Puede esperar a que otro programa lo suelte: usar un hilo de trabajo.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use gpui::Global;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_MOVE};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{Error, Result, w};

use crate::drag_out::drop_files_block;

/// Lo que se corto, para atenuarlo mientras siga en el portapapeles.
#[derive(Default)]
pub struct CutFiles {
    pub paths: HashSet<PathBuf>,
    pub sequence: u32,
}

impl Global for CutFiles {}

impl CutFiles {
    pub fn is_current(&self) -> bool {
        !self.paths.is_empty() && self.sequence == sequence()
    }
}

/// Cambia cada vez que alguien escribe en el portapapeles. No bloquea.
pub fn sequence() -> u32 {
    // SAFETY: sin argumentos.
    unsafe { GetClipboardSequenceNumber() }
}

/// Portapapeles abierto. Se cierra al soltarlo.
struct Clipboard {
    owner: HWND,
}

impl Clipboard {
    fn open() -> Result<Self> {
        // SAFETY: la ventana, solo de mensajes, pertenece a este hilo y se destruye en Drop.
        // Sin una ventana propietaria, vaciar el portapapeles impediria escribir en el.
        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?
        };
        let mut last = Error::empty();
        for _ in 0..40 {
            // SAFETY: `owner` es una ventana valida de este hilo.
            match unsafe { OpenClipboard(Some(owner)) } {
                Ok(()) => return Ok(Self { owner }),
                Err(error) => last = error,
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // SAFETY: creada arriba.
        let _ = unsafe { DestroyWindow(owner) };
        Err(last)
    }

    fn put(&self, format: u32, bytes: &[u8]) -> Result<()> {
        // SAFETY: se copian los bytes en un bloque del mismo tamaño; al aceptarlo, el sistema
        // pasa a ser su dueño, y si lo rechaza se libera aqui.
        unsafe {
            let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let target = GlobalLock(global);
            if target.is_null() {
                let error = Error::from_thread();
                let _ = GlobalFree(Some(global));
                return Err(error);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
            let _ = GlobalUnlock(global);
            if let Err(error) = SetClipboardData(format, Some(HANDLE(global.0))) {
                let _ = GlobalFree(Some(global));
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: lo abrio este hilo con esta ventana.
        unsafe {
            let _ = CloseClipboard();
            let _ = DestroyWindow(self.owner);
        }
    }
}

fn drop_effect_format() -> u32 {
    // SAFETY: cadena constante.
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// Copia o corta archivos. Devuelve el numero de secuencia resultante.
pub fn write_files(paths: &[PathBuf], cut: bool) -> Result<u32> {
    let clipboard = Clipboard::open()?;
    // SAFETY: el portapapeles esta abierto por nosotros.
    unsafe { EmptyClipboard()? };
    clipboard.put(CF_HDROP.0.into(), &drop_files_block(paths))?;
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    clipboard.put(drop_effect_format(), &effect.0.to_le_bytes())?;
    drop(clipboard);
    Ok(sequence())
}

/// Archivos del portapapeles y si se cortaron. `None` si no hay archivos.
pub fn read_files() -> Result<Option<(Vec<PathBuf>, bool)>> {
    let _clipboard = Clipboard::open()?;
    // SAFETY: los datos pertenecen al portapapeles y son validos mientras siga abierto.
    unsafe {
        let Ok(handle) = GetClipboardData(CF_HDROP.0.into()) else {
            return Ok(None);
        };
        let drop = HDROP(handle.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let paths = (0..count)
            .map(|i| {
                let mut name = vec![0; DragQueryFileW(drop, i, None) as usize + 1];
                let length = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                PathBuf::from(OsString::from_wide(&name[..length]))
            })
            .collect();
        let mut cut = false;
        if let Ok(handle) = GetClipboardData(drop_effect_format()) {
            let global = HGLOBAL(handle.0);
            let data = GlobalLock(global).cast::<u32>();
            if !data.is_null() && GlobalSize(global) >= 4 {
                cut = data.read_unaligned() & DROPEFFECT_MOVE.0 != 0;
            }
            let _ = GlobalUnlock(global);
        }
        Ok(Some((paths, cut)))
    }
}

/// Vacia el portapapeles tras pegar lo cortado, si nadie lo cambio entretanto.
pub fn clear_if(expected: u32) {
    if sequence() == expected
        && let Ok(_clipboard) = Clipboard::open()
        && sequence() == expected
    {
        // SAFETY: el portapapeles esta abierto por nosotros.
        let _ = unsafe { EmptyClipboard() };
    }
}
