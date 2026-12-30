//! Lado de la aplicacion. Bloquea: usar fuera del hilo de la interfaz.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rx_core::{Clock, Entry};
use rx_ipc::{read_message, write_message};
use windows::Win32::Foundation::ERROR_PIPE_BUSY;
use windows::Win32::Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};

use crate::protocol::{PIPE, Request, Response, Search, VolumeStatus};

/// Conexion con el servicio, que se restablece sola.
#[derive(Default)]
pub struct Client {
    pipe: Option<File>,
}

pub struct Results {
    /// Con su ubicacion puesta, de mas a menos parecido.
    pub entries: Vec<Entry>,
    pub total: u64,
    pub covered: Vec<String>,
}

impl Client {
    fn connect() -> io::Result<File> {
        let mut attempts = 0;
        loop {
            // El servicio puede saber quien pregunta, pero no actuar en su nombre.
            let result = OpenOptions::new()
                .read(true)
                .write(true)
                .security_qos_flags((SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION).0)
                .open(PIPE);
            match result {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) && attempts < 20 => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => return other,
            }
        }
    }

    fn ask(&mut self, request: &Request) -> io::Result<Response> {
        // Una conexion vieja puede estar rota si el servicio se reinicio: se prueba una nueva.
        if let Some(pipe) = &mut self.pipe
            && let Ok(response) = exchange(pipe, request)
        {
            return Ok(response);
        }
        self.pipe = None;
        let mut pipe = Self::connect()?;
        let response = exchange(&mut pipe, request)?;
        self.pipe = Some(pipe);
        Ok(response)
    }

    pub fn status(&mut self) -> io::Result<Vec<VolumeStatus>> {
        match self.ask(&Request::Status)? {
            Response::Status(volumes) => Ok(volumes),
            Response::Found(_) => Err(io::Error::other("respuesta inesperada")),
        }
    }

    pub fn search(
        &mut self,
        text: &str,
        clock: Clock,
        folder: Option<&Path>,
        hidden: bool,
        limit: u32,
    ) -> io::Result<Results> {
        let request = Request::Search(Search {
            text: text.into(),
            now: clock.now,
            offset: clock.offset,
            folder: folder.map(Into::into),
            hidden,
            limit,
        });
        let Response::Found(found) = self.ask(&request)? else {
            return Err(io::Error::other("respuesta inesperada"));
        };
        let folders = found.folders.iter().map(|f| PathBuf::from(f).into());
        let folders: Vec<Arc<Path>> = folders.collect();
        let entries = found.items.iter().map(|item| {
            const ANY_LINK: u32 = 0xA000_000C;
            let mut entry = Entry::from_utf16(
                item.name.as_wide(),
                item.size,
                item.modified,
                item.attributes,
            )
            .with_reparse_tag(if item.link { ANY_LINK } else { 0 });
            entry.location = folders.get(item.folder as usize).cloned();
            entry
        });
        Ok(Results {
            entries: entries.collect(),
            total: found.total,
            covered: found.covered,
        })
    }
}

fn exchange(pipe: &mut File, request: &Request) -> io::Result<Response> {
    write_message(pipe, request)?;
    read_message(pipe)?.ok_or_else(|| io::ErrorKind::BrokenPipe.into())
}
