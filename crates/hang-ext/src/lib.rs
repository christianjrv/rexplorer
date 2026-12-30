//! Se carga solo si `rexplorer-shell` arranca con `RX_SHELL_FAKE`. No se registra en Windows.

use std::ffi::c_void;
use std::time::Duration;

use windows::Win32::Foundation::S_FALSE;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

#[implement(IClassFactory)]
struct Stuck;

impl IClassFactory_Impl for Stuck_Impl {
    fn CreateInstance(&self, _: Ref<IUnknown>, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// Lo llama COM con punteros validos.
#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(
    _: *const GUID,
    interface: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let factory: IClassFactory = Stuck.into();
    // SAFETY: ver arriba.
    unsafe { factory.query(interface, out) }
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
