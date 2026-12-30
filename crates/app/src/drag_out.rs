//! Arrastrar archivos hacia otras aplicaciones. gpui 0.3 no lo implementa en Windows.

use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, E_NOTIMPL,
    GlobalFree, OLE_E_ADVISENOTSUPPORTED, POINT, S_OK,
};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    DoDragDrop, IDropSource, IDropSource_Impl,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DROPFILES, SHCreateStdEnumFmtEtc};
use windows::core::{BOOL, HRESULT, Ref, Result, implement};

static DRAGGING: AtomicBool = AtomicBool::new(false);

/// Lo que se arrastra ahora mismo salio de esta ventana.
pub fn is_ours() -> bool {
    DRAGGING.load(Relaxed)
}

/// Arrastra `paths` hasta que se suelten o se cancele. Devuelve si otra ventana los acepto.
///
/// Ejecuta un bucle de mensajes propio de OLE: llamar en el hilo de la interfaz, con el boton
/// izquierdo pulsado y **sin** ningun prestamo de `App` activo.
pub fn drag_files(paths: Vec<PathBuf>) -> bool {
    let data: IDataObject = FileData {
        block: drop_files_block(&paths),
    }
    .into();
    let source: IDropSource = LeftButtonSource.into();
    let mut effect = DROPEFFECT_NONE;
    // El destino puede mover los archivos el mismo, pero aqui nunca se borra el origen: si una
    // app respondiera "movido" sin haberlo hecho, no se pierde nada.
    let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    DRAGGING.store(true, Relaxed);
    // SAFETY: gpui inicializa OLE en este hilo y ambos objetos viven toda la llamada.
    let result = unsafe { DoDragDrop(&data, &source, allowed, &mut effect) };
    DRAGGING.store(false, Relaxed);
    result == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE
}

/// Contenido de CF_HDROP: cabecera y rutas UTF-16 terminadas en cero, con un cero final.
pub fn drop_files_block(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    // SAFETY: DROPFILES es un struct C empaquetado, sin relleno ni punteros.
    let header = unsafe {
        std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<DROPFILES>())
    };
    let mut block = header.to_vec();
    for path in paths {
        block.extend(
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .flat_map(u16::to_le_bytes),
        );
    }
    block.extend([0, 0]);
    block
}

#[implement(IDataObject)]
struct FileData {
    block: Vec<u8>,
}

fn is_file_drop(format: &FORMATETC) -> bool {
    format.cfFormat == CF_HDROP.0
        && format.dwAspect == DVASPECT_CONTENT.0
        && format.tymed & TYMED_HGLOBAL.0 as u32 != 0
}

impl IDataObject_Impl for FileData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: OLE pasa un puntero valido.
        if !is_file_drop(unsafe { &*format }) {
            return Err(DV_E_FORMATETC.into());
        }
        // SAFETY: se copian `block.len()` bytes en un bloque recien reservado de ese tamaño.
        // Quien recibe el STGMEDIUM lo libera.
        unsafe {
            let global = GlobalAlloc(GMEM_MOVEABLE, self.block.len())?;
            let target = GlobalLock(global);
            if target.is_null() {
                let error = windows::core::Error::from_thread();
                let _ = GlobalFree(Some(global));
                return Err(error);
            }
            std::ptr::copy_nonoverlapping(self.block.as_ptr(), target.cast(), self.block.len());
            let _ = GlobalUnlock(global);
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: global },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        // SAFETY: OLE pasa un puntero valido.
        if is_file_drop(unsafe { &*format }) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: Windows copia la lista de formatos.
        unsafe { SHCreateStdEnumFmtEtc(&[format]) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource)]
struct LeftButtonSource;

impl IDropSource_Impl for LeftButtonSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_double_terminated_utf16() {
        let block = drop_files_block(&[PathBuf::from(r"C:\ñ"), PathBuf::from(r"D:\b")]);
        let start = size_of::<DROPFILES>();
        assert_eq!(start, 20);
        let text: Vec<u16> = block[start..]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&text).unwrap(), "C:\\ñ\0D:\\b\0\0");
    }
}
