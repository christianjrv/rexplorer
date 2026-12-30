//! Con que se abrio la aplicacion, y pasarlo a la que ya este en marcha.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use rx_ipc::{WidePath, read_limited, write_message};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::HSTRING;

/// Si la otra ventana no contesta, se abre una nueva.
const PATIENCE: Duration = Duration::from_secs(2);
const MAX_MESSAGE: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Carpeta; si resulta ser un archivo, se muestra en la suya.
    Open(PathBuf),
    Select(PathBuf),
    /// Papelera, Panel de control y demas: los sabe mostrar el Explorador.
    Special(String),
}

#[derive(Serialize, Deserialize)]
enum Message {
    Open(WidePath),
    Select(WidePath),
    Special(String),
}

/// `This PC` e `Inicio`: aqui equivalen a abrir sin carpeta.
const START: [&str; 3] = [
    "::{20d04fe0-3aea-1069-a2d8-08002b30309d}",
    "::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}",
    "::{679f85cb-0220-4080-b29b-5540cc05aab6}",
];

/// Interpreta un argumento como lo haria el Explorador. `None` si no aporta nada.
pub fn parse(argument: &OsString, current: &Path) -> Option<Target> {
    let absolute = |path: &str| {
        // `"D:\"` llega como `D:"`: la barra se come la comilla de cierre.
        let mut path = path.trim().trim_matches('"').to_owned();
        if path.len() == 2 && path.ends_with(':') {
            path.push('\\');
        }
        std::path::absolute(current.join(path)).ok()
    };
    let Some(text) = argument.to_str() else {
        return Some(Target::Open(current.join(argument)));
    };
    let lower = text.trim().to_lowercase();
    if lower.is_empty() || START.contains(&lower.as_str()) {
        return None;
    }
    if let Some(rest) = lower.strip_prefix("/select,") {
        let text = text.trim();
        return absolute(&text[text.len() - rest.len()..]).map(Target::Select);
    }
    if lower.starts_with("::") || lower.starts_with("shell:") {
        return Some(Target::Special(text.trim().into()));
    }
    absolute(text).map(Target::Open)
}

/// Abre algo que solo sabe mostrar el Explorador. `false` si acaba de intentarse: seria que
/// Windows nos lo devuelve, y sin esto no pararia nunca.
pub fn open_special(name: &str) -> bool {
    const AGAIN: Duration = Duration::from_secs(5);
    let mark = std::env::temp_dir().join("rexplorer-especial.txt");
    let recent = std::fs::metadata(&mark)
        .and_then(|m| m.modified())
        .is_ok_and(|at| {
            SystemTime::now()
                .duration_since(at)
                .is_ok_and(|d| d < AGAIN)
        });
    if recent && std::fs::read_to_string(&mark).is_ok_and(|text| text == name) {
        return false;
    }
    if std::fs::write(&mark, name).is_err() {
        return false;
    }
    let explorer = std::env::var_os("SystemRoot").map_or_else(
        || PathBuf::from("explorer.exe"),
        |root| Path::new(&root).join("explorer.exe"),
    );
    std::process::Command::new(explorer)
        .arg(name)
        .spawn()
        .is_ok()
}

/// Nombre de la canalizacion: una por usuario y sesion. `extra` separa las de prueba.
pub fn pipe_name(extra: &str) -> String {
    let user = rx_index::setup::current_user().unwrap_or_default();
    let session = std::env::var("SESSIONNAME").unwrap_or_default();
    let extra: String = extra
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    format!(r"\\.\pipe\rexplorer-{user}-{session}{extra}")
}

/// Pasa el encargo a la aplicacion que ya este abierta. `false` si no hay o no contesta.
pub fn hand_over(pipe: &str, targets: &[Target]) -> bool {
    let (pipe, targets) = (pipe.to_owned(), targets.to_vec());
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(send(&pipe, &targets).is_ok());
    });
    receiver.recv_timeout(PATIENCE).unwrap_or(false)
}

fn send(pipe: &str, targets: &[Target]) -> io::Result<()> {
    let mut pipe = OpenOptions::new().read(true).write(true).open(pipe)?;
    let mut process = 0;
    // SAFETY: la canalizacion vive durante la llamada. Sin el permiso, Windows no dejaria que la
    // otra ventana pasara delante.
    unsafe {
        if GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut process).is_ok() {
            let _ = AllowSetForegroundWindow(process);
        }
    }
    let messages: Vec<Message> = targets
        .iter()
        .map(|target| match target {
            Target::Open(path) => Message::Open(path.as_path().into()),
            Target::Select(path) => Message::Select(path.as_path().into()),
            Target::Special(name) => Message::Special(name.clone()),
        })
        .collect();
    write_message(&mut pipe, &messages)?;
    pipe.read_exact(&mut [0])
}

/// Atiende a las siguientes aplicaciones que se abran. `None` si ya lo hace otra.
pub fn listen(pipe: String) -> Option<async_channel::Receiver<Vec<Target>>> {
    let first = create(&pipe, true).ok()?;
    let (sender, receiver) = async_channel::unbounded();
    std::thread::spawn(move || {
        let mut next = Some(first);
        loop {
            let Ok(mut client) = next.take().map_or_else(|| create(&pipe, false), Ok) else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            // Se crea antes de atender, para que nunca falte una libre.
            if wait_for_client(&client).is_err() {
                continue;
            }
            next = create(&pipe, false).ok();
            let sender = sender.clone();
            std::thread::spawn(move || {
                let Ok(Some(messages)) = read_limited::<Vec<Message>>(&mut client, MAX_MESSAGE)
                else {
                    return;
                };
                let targets = messages.into_iter().map(|message| match message {
                    Message::Open(path) => Target::Open((&path).into()),
                    Message::Select(path) => Target::Select((&path).into()),
                    Message::Special(name) => Target::Special(name),
                });
                if sender.send_blocking(targets.collect()).is_ok() {
                    let _ = client.write_all(&[1]);
                    let _ = client.flush();
                    // Cerrarla ya podria descartar la respuesta: se espera a que se vaya.
                    let _ = client.read(&mut [0]);
                }
            });
        }
    });
    Some(receiver)
}

/// Con los permisos por defecto: escribir solo puede el mismo usuario (y los administradores).
fn create(name: &str, first: bool) -> io::Result<File> {
    let mut mode = PIPE_ACCESS_DUPLEX;
    if first {
        mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // SAFETY: el nombre vive toda la llamada y el descriptor devuelto es nuestro.
    unsafe {
        let pipe = CreateNamedPipeW(
            &HSTRING::from(name),
            mode,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            16,
            4096,
            4096,
            0,
            None,
        );
        if pipe.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(pipe.0))
    }
}

fn wait_for_client(pipe: &File) -> io::Result<()> {
    // SAFETY: el descriptor es valido toda la llamada.
    match unsafe { ConnectNamedPipe(HANDLE(pipe.as_raw_handle()), None) } {
        Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_what_windows_sends() {
        let current = Path::new(r"D:\aqui");
        let parse = |text: &str| parse(&text.into(), current);
        let open = |path: &str| Some(Target::Open(path.into()));
        assert_eq!(parse(r"C:\Fotos"), open(r"C:\Fotos"));
        assert_eq!(parse("D:\""), open(r"D:\"));
        assert_eq!(parse("D:"), open(r"D:\"));
        assert_eq!(parse("sub"), open(r"D:\aqui\sub"));
        assert_eq!(parse(r"\\nas\fotos"), open(r"\\nas\fotos"));
        let select = |path: &str| Some(Target::Select(path.into()));
        assert_eq!(parse(r"/select,C:\Ñ\a.txt"), select(r"C:\Ñ\a.txt"));
        assert_eq!(parse("/Select,\"C:\\a b.txt\""), select(r"C:\a b.txt"));
        assert_eq!(parse("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), None);
        assert_eq!(parse(""), None);
        let bin = "::{645FF040-5081-101B-9F08-00AA002F954E}";
        assert_eq!(parse(bin), Some(Target::Special(bin.into())));
        let downloads = Some(Target::Special("shell:Downloads".into()));
        assert_eq!(parse("shell:Downloads"), downloads);
    }

    #[test]
    fn a_second_copy_hands_over_to_the_first() {
        let pipe = pipe_name(&format!("-prueba-{}", std::process::id()));
        let targets = [
            Target::Open(r"D:\uno".into()),
            Target::Select(r"D:\ñ\dos.txt".into()),
        ];
        assert!(!hand_over(&pipe, &targets));
        let receiver = listen(pipe.clone()).unwrap();
        assert!(listen(pipe.clone()).is_none());
        for _ in 0..3 {
            assert!(hand_over(&pipe, &targets));
            assert_eq!(receiver.recv_blocking().unwrap(), targets);
        }
        // Sin carpeta tambien vale: es lo que hace Win+E.
        assert!(hand_over(&pipe, &[]));
        assert!(receiver.recv_blocking().unwrap().is_empty());
    }
}
