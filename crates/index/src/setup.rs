//! Instalar y quitar el servicio. Requiere administrador, salvo [`request`] e [`is_installed`].

use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE,
    ERROR_SERVICE_NOT_ACTIVE, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::CreateDirectoryW;
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_QUERY_STATUS,
    SERVICE_STATUS, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

pub const SERVICE: PCWSTR = w!("rexplorer-index");
const EXE: &str = "rexplorer-index.exe";

struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: descriptor propio.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

/// `C:\Program Files\rexplorer`. Ahi solo escriben los administradores: un servicio del sistema
/// nunca debe ejecutarse desde una carpeta que el usuario, o un virus, pueda modificar.
pub fn folder() -> io::Result<PathBuf> {
    // SAFETY: Windows reserva la cadena y aqui se libera.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let text = std::ffi::OsString::from_wide(path.as_wide());
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(text).join("rexplorer"))
    }
}

pub fn data_folder() -> io::Result<PathBuf> {
    Ok(folder()?.join("indice"))
}

fn text_of(sid: PSID) -> io::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: `sid` es valido; la cadena la reserva Windows y se libera aqui.
    unsafe {
        ConvertSidToStringSidW(sid, &mut text)?;
        let out = text.to_string().map_err(io::Error::other);
        LocalFree(Some(HLOCAL(text.0.cast())));
        out
    }
}

/// SID de quien ejecuta este programa.
pub fn current_user() -> io::Result<String> {
    // SAFETY: el bufer esta alineado y sobra para un TOKEN_USER con su SID.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut buffer = [0u64; 32];
        let mut length = 0;
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut length,
        );
        let _ = CloseHandle(token);
        result?;
        text_of((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// El SID acaba dentro de un descriptor de seguridad: solo se acepta en su forma exacta.
pub fn is_valid_sid(text: &str) -> bool {
    let mut sid = PSID::default();
    // SAFETY: la cadena vive toda la llamada y el resultado se libera aqui.
    unsafe {
        if ConvertStringSidToSidW(&HSTRING::from(text), &mut sid).is_err() {
            return false;
        }
        let same = text_of(sid).is_ok_and(|back| back == text);
        LocalFree(Some(HLOCAL(sid.0)));
        same
    }
}

fn manager(access: u32) -> io::Result<Service> {
    // SAFETY: gestor local.
    Ok(Service(unsafe { OpenSCManagerW(None, None, access) }?))
}

fn open(access: u32) -> io::Result<Option<Service>> {
    let manager = manager(SC_MANAGER_CONNECT)?;
    // SAFETY: el gestor vive toda la llamada.
    match unsafe { OpenServiceW(manager.0, SERVICE, access) } {
        Ok(service) => Ok(Some(Service(service))),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn is_installed() -> bool {
    matches!(open(SERVICE_QUERY_STATUS), Ok(Some(_)))
}

pub fn install(user: &str) -> io::Result<()> {
    if !is_valid_sid(user) {
        return Err(io::Error::other("usuario no válido"));
    }
    remove_service()?;
    let folder = folder()?;
    std::fs::create_dir_all(&folder)?;
    let exe = folder.join(EXE);
    let current = std::env::current_exe()?;
    if current != exe {
        std::fs::copy(current, &exe)?;
    }
    create_private(&data_folder()?)?;
    let command = format!("\"{}\" servicio {user}", exe.display());
    let manager = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let started = Instant::now();
    let service = loop {
        // SAFETY: todas las cadenas viven toda la llamada.
        let created = unsafe {
            CreateServiceW(
                manager.0,
                SERVICE,
                w!("Índice de rexplorer"),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                &HSTRING::from(command.as_str()),
                None,
                None,
                None,
                None,
                None,
            )
        };
        match created {
            Ok(service) => break Service(service),
            // El anterior tarda un instante en desaparecer del todo.
            Err(e)
                if e.code() == ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult()
                    && started.elapsed() < Duration::from_secs(10) =>
            {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e.into()),
        }
    };
    let mut text: Vec<u16> =
        "Mantiene un índice de nombres de archivo para que rexplorer busque al instante. Solo lee nombres, tamaños y fechas."
            .encode_utf16()
            .chain([0])
            .collect();
    let description = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(text.as_mut_ptr()),
    };
    // SAFETY: la descripcion vive toda la llamada.
    unsafe {
        let _ = ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&raw const description).cast()),
        );
        StartServiceW(service.0, None)?;
    }
    Ok(())
}

/// Carpeta para el sistema y los administradores: contiene nombres de archivo de todos.
fn create_private(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: las cadenas viven durante las llamadas y el descriptor se libera al final.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let result = CreateDirectoryW(&HSTRING::from(path.as_os_str()), Some(&attributes));
        LocalFree(Some(HLOCAL(descriptor.0)));
        result?;
    }
    Ok(())
}

fn remove_service() -> io::Result<()> {
    let Some(service) = open(SERVICE_ALL_ACCESS)? else {
        return Ok(());
    };
    let mut status = SERVICE_STATUS::default();
    // SAFETY: el servicio y `status` viven durante las llamadas.
    unsafe {
        match ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) {
            Err(e) if e.code() != ERROR_SERVICE_NOT_ACTIVE.to_hresult() => return Err(e.into()),
            _ => {}
        }
        let started = Instant::now();
        while QueryServiceStatus(service.0, &mut status).is_ok()
            && status.dwCurrentState != SERVICE_STOPPED
        {
            if started.elapsed() > Duration::from_secs(30) {
                return Err(io::Error::other("el servicio no se detiene"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        DeleteService(service.0)?;
    }
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    remove_service()?;
    // Solo lo que puso `install`; la carpeta se quita si queda vacia.
    let data = data_folder()?;
    if data.is_dir() {
        std::fs::remove_dir_all(data)?;
    }
    let folder = folder()?;
    let exe = folder.join(EXE);
    let started = Instant::now();
    while exe.exists() {
        // El proceso puede tardar un instante en soltar su archivo tras detenerse.
        match std::fs::remove_file(&exe) {
            Err(e) if started.elapsed() > Duration::from_secs(5) => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
            Ok(()) => {}
        }
    }
    let _ = std::fs::remove_dir(folder);
    Ok(())
}

pub enum Outcome {
    Done,
    /// El usuario dijo que no en el aviso de Windows.
    Declined,
}

/// Pide a Windows ejecutar `exe` como administrador (sale su aviso) y espera a que termine.
pub fn request(exe: &Path, install: bool) -> io::Result<Outcome> {
    let arguments = if install {
        format!("instalar {}", current_user()?)
    } else {
        "desinstalar".into()
    };
    let (file, arguments) = (HSTRING::from(exe.as_os_str()), HSTRING::from(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: las cadenas viven toda la llamada; el proceso devuelto se cierra aqui.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return if e.code() == ERROR_CANCELLED.to_hresult() {
                Ok(Outcome::Declined)
            } else {
                Err(e.into())
            };
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 0;
        let result = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        result?;
        match code {
            0 => Ok(Outcome::Done),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_sids_are_accepted() {
        assert!(is_valid_sid(&current_user().unwrap()));
        assert!(is_valid_sid("S-1-5-18"));
        // `BA` y `WD` son abreviaturas que abririan la puerta a otros.
        for bad in ["", "WD", "BA", "S-1-5-18)(A;;GA;;;WD", "s-1-5-18 "] {
            assert!(!is_valid_sid(bad), "{bad}");
        }
    }
}
