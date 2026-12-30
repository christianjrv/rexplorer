use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};

/// Pasa un FILETIME de UTC a hora local, con el horario de verano que regia en esa fecha.
/// No accede al disco: se puede llamar desde la interfaz.
pub fn to_local(filetime: u64) -> u64 {
    let input = FILETIME {
        dwLowDateTime: filetime as u32,
        dwHighDateTime: (filetime >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut output = FILETIME::default();
    // SAFETY: todos los punteros son validos durante las llamadas.
    let converted = unsafe {
        FileTimeToSystemTime(&input, &mut utc)
            .and_then(|_| SystemTimeToTzSpecificLocalTime(None, &utc, &mut local))
            .and_then(|_| SystemTimeToFileTime(&local, &mut output))
    };
    match converted {
        Ok(()) => (u64::from(output.dwHighDateTime) << 32) | u64::from(output.dwLowDateTime),
        Err(_) => filetime,
    }
}

/// Hora actual y diferencia con UTC, para interpretar fechas escritas por el usuario.
pub fn clock() -> rx_core::Clock {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let filetime = (now as u64 + 11_644_473_600) * 10_000_000;
    let offset = to_local(filetime) as i64 - filetime as i64;
    rx_core::Clock {
        now,
        offset: offset / 10_000_000,
    }
}
