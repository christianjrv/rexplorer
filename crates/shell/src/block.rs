//! Impide que el shell cargue ciertas extensiones, solo dentro de este proceso.
//!
//! COM consulta las clases registradas por el propio proceso antes que el registro de Windows:
//! registrar aqui una fabrica que siempre falla equivale a que la extension no exista.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoRegisterClassObject, IClassFactory, IClassFactory_Impl,
    REGCLS_MULTIPLEUSE,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, Ref, Result, implement, s};

static BLOCKED: OnceLock<Vec<GUID>> = OnceLock::new();

pub fn init(classes: impl Iterator<Item = String>) {
    let _ = BLOCKED.set(classes.filter_map(|c| parse(&c)).collect());
}

pub fn parse(class: &str) -> Option<GUID> {
    GUID::try_from(class.trim_matches(['{', '}'])).ok()
}

#[implement(IClassFactory)]
struct Refuse;

impl IClassFactory_Impl for Refuse_Impl {
    fn CreateInstance(&self, _: Ref<IUnknown>, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
        Err(E_FAIL.into())
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Aplica los bloqueos al apartamento de este hilo. Duran lo que el proceso.
pub fn apply() {
    for class in BLOCKED.get().into_iter().flatten() {
        let factory: IClassFactory = Refuse.into();
        // SAFETY: COM esta inicializado en este hilo; la fabrica la retiene COM.
        let _ = unsafe {
            CoRegisterClassObject(class, &factory, CLSCTX_INPROC_SERVER, REGCLS_MULTIPLEUSE)
        };
    }
    if std::env::var_os("RX_SHELL_TEST").is_some() {
        fake();
    }
}

/// Pruebas: `RX_SHELL_FAKE={clsid}=ruta.dll` sustituye una extension por la de esa DLL.
fn fake() {
    type GetClassObject =
        unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    let Ok(value) = std::env::var("RX_SHELL_FAKE") else {
        return;
    };
    let Some((class, dll)) = value.split_once('=') else {
        return;
    };
    let Some(class) = parse(class) else { return };
    if BLOCKED.get().is_some_and(|b| b.contains(&class)) {
        return;
    }
    // SAFETY: es la DLL de prueba del propio proyecto, con la firma que exige COM.
    unsafe {
        let module: HMODULE = LoadLibraryW(&HSTRING::from(dll)).expect("DLL de prueba");
        let get = GetProcAddress(module, s!("DllGetClassObject")).expect("DllGetClassObject");
        let get: GetClassObject = std::mem::transmute(get);
        let mut factory = std::ptr::null_mut();
        get(&class, &IClassFactory::IID, &mut factory)
            .ok()
            .expect("fabrica de prueba");
        let factory = IClassFactory::from_raw(factory);
        CoRegisterClassObject(&class, &factory, CLSCTX_INPROC_SERVER, REGCLS_MULTIPLEUSE)
            .expect("registro de prueba");
    }
}
