//! Este proceso sobrevive a la ventana mientras siga vivo algo que el usuario puso en marcha.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{SHCreateThreadRef, SHSetThreadRef};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, IUnknown};

static USED: AtomicBool = AtomicBool::new(false);
static WORKING: AtomicI32 = AtomicI32::new(0);

/// Trabajo en curso pedido por el usuario.
pub struct Working;

impl Working {
    pub fn start() -> Self {
        USED.store(true, SeqCst);
        WORKING.fetch_add(1, SeqCst);
        Self
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        WORKING.fetch_sub(1, SeqCst);
    }
}

/// Referencia del hilo: el shell la retiene mientras trabaja en segundo plano.
#[derive(Clone, Copy)]
pub struct ThreadRef(&'static AtomicI32);

impl ThreadRef {
    pub fn install() -> Self {
        // El contador debe vivir para siempre: lo tocan hilos del shell que no controlamos.
        let count: &'static mut i32 = Box::leak(Box::new(0));
        let pointer = &raw mut *count;
        let mut reference: Option<IUnknown> = None;
        // SAFETY: `count` es estatico y Windows lo modifica de forma atomica.
        unsafe {
            if SHCreateThreadRef(pointer, &mut reference).is_ok() {
                let _ = SHSetThreadRef(reference.as_ref());
                // SHSetThreadRef no toma propiedad: esta referencia vive lo que el proceso.
                std::mem::forget(reference);
            }
            Self(AtomicI32::from_ptr(pointer))
        }
    }

    pub fn count(self) -> i32 {
        self.0.load(SeqCst)
    }
}

pub fn wait_until_idle() {
    if !USED.load(SeqCst) {
        return;
    }
    // Margen para lo que se lanza en otro hilo y aun no ha creado su ventana.
    let earliest = Instant::now() + Duration::from_secs(3);
    loop {
        let busy = WORKING.load(SeqCst) > 0 || has_visible_window();
        if !busy && Instant::now() >= earliest {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Alguna ventana visible de este proceso.
pub fn has_visible_window() -> bool {
    // SAFETY: `window` lo acaba de dar la enumeracion.
    any_window(|window| unsafe { IsWindowVisible(window).as_bool() })
}

/// Algun dialogo creado y todavia sin mostrar.
pub fn has_hidden_dialog() -> bool {
    any_window(|window| {
        let mut class = [0u16; 16];
        // SAFETY: igual que arriba, y el bufer vive toda la llamada.
        let (length, visible) =
            unsafe { (GetClassNameW(window, &mut class), IsWindowVisible(window)) };
        !visible.as_bool() && String::from_utf16_lossy(&class[..length as usize]) == "#32770"
    })
}

fn any_window(matches: fn(HWND) -> bool) -> bool {
    struct Search {
        matches: fn(HWND) -> bool,
        found: bool,
    }
    unsafe extern "system" fn check(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` apunta a la busqueda de la funcion que enumera, aun viva.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut process = 0;
        // SAFETY: consultas sobre una ventana que acaba de dar la enumeracion.
        let ours = unsafe {
            GetWindowThreadProcessId(window, Some(&mut process));
            process == GetCurrentProcessId()
        };
        search.found = ours && (search.matches)(window);
        (!search.found).into()
    }
    let mut search = Search {
        matches,
        found: false,
    };
    // SAFETY: la enumeracion es sincrona y `search` vive toda la llamada.
    let _ = unsafe { EnumWindows(Some(check), LPARAM(&raw mut search as isize)) };
    search.found
}
