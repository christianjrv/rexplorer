//! El servicio: vigila los discos y responde preguntas.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::windows::io::FromRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use rx_core::{Clock, Query};
use rx_ipc::{WidePath, read_limited, write_message};
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    PIPE_ACCESS_DUPLEX, QueryDosDeviceW,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::HSTRING;

use crate::index::{Index, ROOT};
use crate::protocol::{
    Found, Item, MAX_REQUEST, MAX_RESULTS, PIPE, Request, Response, Search, VolumeStatus,
};
use crate::record::LINK;
use crate::store::{self, Position};
use crate::volume::Volume;

const POLL: Duration = Duration::from_millis(500);
const LOOK_FOR_DRIVES: Duration = Duration::from_secs(5);
const SAVE_EVERY: Duration = Duration::from_secs(30 * 60);
const MAX_CLIENTS: u32 = 16;

#[derive(Default)]
struct State {
    index: Index,
    position: Position,
    ready: bool,
    error: Option<String>,
}

/// Un disco vigilado.
pub struct Watched {
    drive: String,
    state: RwLock<State>,
}

impl Watched {
    /// Con un indice ya hecho, para pruebas.
    pub fn with_index(drive: &str, index: Index) -> Self {
        Self {
            drive: drive.into(),
            state: RwLock::new(State {
                index,
                ready: true,
                ..Default::default()
            }),
        }
    }
}

#[derive(Default)]
pub struct Server {
    volumes: RwLock<Vec<Arc<Watched>>>,
    stopping: AtomicBool,
    /// Uno por disco: guardar al cerrar espera a que terminen.
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl Server {
    pub fn with_volumes(volumes: Vec<Watched>) -> Self {
        Self {
            volumes: RwLock::new(volumes.into_iter().map(Arc::new).collect()),
            ..Default::default()
        }
    }

    pub fn answer(&self, request: Request) -> Response {
        match request {
            Request::Status => Response::Status(self.status()),
            Request::Search(search) => Response::Found(self.search(&search)),
        }
    }

    fn status(&self) -> Vec<VolumeStatus> {
        let volumes = self.volumes.read().unwrap();
        let status = volumes.iter().map(|v| {
            let state = v.state.read().unwrap();
            VolumeStatus {
                drive: v.drive.clone(),
                ready: state.ready,
                files: state.index.len() as u64,
                error: state.error.clone(),
            }
        });
        status.collect()
    }

    fn search(&self, search: &Search) -> Found {
        let clock = Clock {
            now: search.now,
            offset: search.offset,
        };
        let query = Query::parse(&search.text, clock);
        let folder = search.folder.as_ref().map(PathBuf::from);
        let target = match folder.as_deref().map(split_drive) {
            None => None,
            Some(Some(target)) => Some(target),
            // Una ruta de red u otra cosa que aqui no hay.
            Some(None) => return Found::default(),
        };
        let limit = search.limit.min(MAX_RESULTS) as usize;
        let mut out = Found::default();
        let mut folders: HashMap<PathBuf, u32> = HashMap::new();
        let mut all: Vec<(usize, Item)> = Vec::new();
        for volume in self.volumes.read().unwrap().iter() {
            let state = volume.state.read().unwrap();
            if !state.ready {
                continue;
            }
            let scope = match &target {
                None => Some(ROOT),
                Some((drive, parts)) if *drive == volume.drive => {
                    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
                    state.index.find_folder(&parts)
                }
                Some(_) => None,
            };
            let Some(scope) = scope else { continue };
            out.covered.push(volume.drive.clone());
            if query.is_empty() {
                continue;
            }
            let found = state.index.search(&query, scope, search.hidden, limit);
            out.total += found.total as u64;
            for (order, node) in found.nodes.iter().enumerate() {
                let Some((name, folder)) = state.index.locate(node) else {
                    continue;
                };
                let folder = Path::new(&format!("{}\\", volume.drive)).join(folder);
                let next = folders.len() as u32;
                let folder = *folders.entry(folder).or_insert_with_key(|path| {
                    out.folders.push(path.as_path().into());
                    next
                });
                all.push((
                    order,
                    Item {
                        folder,
                        name: WidePath::from(name),
                        size: node.size,
                        modified: node.modified,
                        attributes: node.attributes & !LINK,
                        link: node.attributes & LINK != 0,
                    },
                ));
            }
        }
        // Intercala los discos: lo mejor de cada uno, primero.
        all.sort_by_key(|(order, _)| *order);
        all.truncate(limit);
        out.items = all.into_iter().map(|(_, item)| item).collect();
        out
    }

    // --- Vigilancia de discos ---

    /// Atiende hasta que se llame a [`Self::stop`]. `folder` guarda los indices; `user` es el
    /// SID de la unica persona que puede preguntar.
    pub fn run(self: Arc<Self>, folder: PathBuf, user: &str) -> io::Result<()> {
        let pipe = PipeFactory::new(user)?;
        // Si el nombre ya esta cogido, otro proceso se hace pasar por el servicio: se falla.
        let first = pipe.create(true)?;
        let server = self.clone();
        std::thread::spawn(move || server.serve(&pipe, first));
        let mut looked: Option<Instant> = None;
        while !self.stopping.load(Relaxed) {
            if looked.is_none_or(|at| at.elapsed() >= LOOK_FOR_DRIVES) {
                looked = Some(Instant::now());
                self.look_for_drives(&folder);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        for worker in std::mem::take(&mut *self.workers.lock().unwrap()) {
            let _ = worker.join();
        }
        Ok(())
    }

    pub fn stop(&self) {
        self.stopping.store(true, Relaxed);
    }

    fn look_for_drives(self: &Arc<Self>, folder: &Path) {
        for drive in ntfs_drives() {
            let mut volumes = self.volumes.write().unwrap();
            if volumes.iter().any(|v| v.drive == drive) {
                continue;
            }
            let volume = Arc::new(Watched {
                drive,
                state: RwLock::default(),
            });
            volumes.push(volume.clone());
            let (server, folder) = (self.clone(), folder.to_path_buf());
            let mut workers = self.workers.lock().unwrap();
            workers.retain(|w| !w.is_finished());
            workers.push(std::thread::spawn(move || {
                server.watch(&volume, &folder);
                // Desconectado: si vuelve, se empieza de nuevo.
                let mut volumes = server.volumes.write().unwrap();
                volumes.retain(|v| !Arc::ptr_eq(v, &volume));
            }));
        }
    }

    /// Mantiene al dia un disco hasta que desaparece o se cierra el servicio.
    fn watch(&self, watched: &Watched, folder: &Path) {
        let Ok(volume) = Volume::open(&watched.drive) else {
            // Bloqueado con BitLocker, por ejemplo: se vuelve a intentar mas tarde.
            return self.pause(LOOK_FOR_DRIVES);
        };
        let serial = volume.serial();
        let file = folder.join(format!("{serial:016x}.idx"));
        if let Some((index, position)) = store::load(&file) {
            let mut state = watched.state.write().unwrap();
            (state.index, state.position) = (index, position);
        }
        drop(volume);
        let mut saved = (Instant::now(), watched.state.read().unwrap().position);
        while !self.stopping.load(Relaxed) {
            // El disco se abre un instante en cada vuelta y no se retiene: asi se puede
            // expulsar un USB con normalidad.
            match Volume::open(&watched.drive) {
                Ok(volume) if volume.serial() == serial => {
                    if let Err(error) = refresh(&volume, watched) {
                        watched.state.write().unwrap().error = Some(error.to_string());
                        self.pause(LOOK_FOR_DRIVES);
                    }
                }
                _ => break,
            }
            let position = watched.state.read().unwrap().position;
            if saved.0.elapsed() > SAVE_EVERY && position != saved.1
                || saved.1 == Position::default() && position != saved.1
            {
                save(&file, watched);
                saved = (Instant::now(), position);
            }
            self.pause(POLL);
        }
        if watched.state.read().unwrap().position != saved.1 {
            save(&file, watched);
        }
    }

    fn pause(&self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end && !self.stopping.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    // --- Canalizacion ---

    fn serve(self: Arc<Self>, factory: &PipeFactory, first: File) {
        let mut next = Some(first);
        loop {
            let pipe = match next.take().map_or_else(|| factory.create(false), Ok) {
                Ok(pipe) => pipe,
                Err(_) => {
                    // Todas ocupadas: se espera a que alguna se cierre.
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            if wait_for_client(&pipe).is_err() {
                continue;
            }
            let server = self.clone();
            std::thread::spawn(move || {
                let mut pipe = pipe;
                while let Ok(Some(request)) = read_limited(&mut pipe, MAX_REQUEST) {
                    if write_message(&mut pipe, &server.answer(request)).is_err() {
                        return;
                    }
                }
            });
        }
    }
}

fn save(file: &Path, watched: &Watched) {
    let state = watched.state.read().unwrap();
    if state.ready {
        // Si falla, el proximo arranque leera el disco entero: es solo mas lento.
        let _ = store::save(file, &state.index, state.position);
    }
}

fn refresh(volume: &Volume, watched: &Watched) -> io::Result<()> {
    let mut position = watched.state.read().unwrap().position;
    let changed = if position == Position::default() {
        None
    } else {
        volume.changes(&mut position, None)?
    };
    match changed {
        // Se lee antes de bloquear el indice, para no retrasar las busquedas.
        Some(changed) => {
            let current = volume.read_all(changed)?;
            let mut state = watched.state.write().unwrap();
            for (number, data) in &current {
                state.index.update(*number, data.as_ref());
            }
            state.position = position;
            state.ready = true;
            state.error = None;
        }
        None => {
            // El indice viejo sigue respondiendo mientras tanto, si lo habia.
            let (index, position) = volume.scan()?;
            *watched.state.write().unwrap() = State {
                index,
                position,
                ready: true,
                error: None,
            };
        }
    }
    Ok(())
}

/// `D:\a\b` como `D:` y sus partes.
fn split_drive(path: &Path) -> Option<(String, Vec<String>)> {
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    let mut parts = Vec::new();
    for component in components {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            _ => return None,
        }
    }
    Some((format!("{}:", letter.to_ascii_uppercase() as char), parts))
}

fn ntfs_drives() -> Vec<String> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    // SAFETY: consulta sin parametros.
    let mask = unsafe { GetLogicalDrives() };
    let drives = (0..26u8).filter(|i| mask & 1 << i != 0);
    drives
        .map(|i| format!("{}:", (b'A' + i) as char))
        .filter(|drive| {
            let root = HSTRING::from(format!("{drive}\\"));
            let mut system = [0u16; 32];
            // SAFETY: la cadena y el bufer viven durante las llamadas.
            let readable = unsafe {
                matches!(GetDriveTypeW(&root), REMOVABLE | FIXED)
                    && GetVolumeInformationW(&root, None, None, None, None, Some(&mut system))
                        .is_ok()
            };
            readable && String::from_utf16_lossy(&system).starts_with("NTFS\0") && !is_alias(drive)
        })
        .collect()
}

/// Una letra creada con `subst` es solo otra ruta a una carpeta de un disco ya vigilado.
fn is_alias(drive: &str) -> bool {
    let mut target = [0u16; 512];
    // SAFETY: la cadena y el bufer viven toda la llamada.
    let length = unsafe { QueryDosDeviceW(&HSTRING::from(drive), Some(&mut target)) };
    String::from_utf16_lossy(&target[..length as usize]).starts_with(r"\??\")
}

/// Crea extremos de la canalizacion que solo puede abrir una persona.
struct PipeFactory(PSECURITY_DESCRIPTOR);

// SAFETY: el descriptor no cambia despues de crearse.
unsafe impl Send for PipeFactory {}

impl Drop for PipeFactory {
    fn drop(&mut self) {
        // SAFETY: lo reservo Windows con LocalAlloc.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

impl PipeFactory {
    /// `user` debe ser un SID valido (ver `setup::is_valid_sid`).
    fn new(user: &str) -> io::Result<Self> {
        // Leer y escribir, pero no crear mas extremos: eso permitiria suplantar al servicio.
        const READ_WRITE: &str = "0x12019b";
        Self::with_rights(user, READ_WRITE)
    }

    fn with_rights(user: &str, rights: &str) -> io::Result<Self> {
        // Nada desde la red; el sistema y los administradores, todo.
        let text = format!("D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;{rights};;;{user})");
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: la cadena vive toda la llamada; el resultado se libera en `drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(text),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }?;
        Ok(Self(descriptor))
    }

    fn create(&self, first: bool) -> io::Result<File> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        };
        let mut mode = PIPE_ACCESS_DUPLEX;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: los atributos viven toda la llamada y el descriptor devuelto es nuestro.
        unsafe {
            let pipe = CreateNamedPipeW(
                &HSTRING::from(PIPE),
                mode,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_CLIENTS,
                64 * 1024,
                64 * 1024,
                0,
                Some(&attributes),
            );
            if pipe.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(pipe.0))
        }
    }
}

fn wait_for_client(pipe: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let handle = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    // SAFETY: el descriptor es valido toda la llamada.
    match unsafe { ConnectNamedPipe(handle, None) } {
        Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Client;
    use crate::index::tests::sample;

    fn server() -> Server {
        Server::with_volumes(vec![
            Watched::with_index("Q:", sample()),
            Watched::with_index("R:", sample()),
        ])
    }

    fn search(text: &str, folder: Option<&str>) -> Search {
        Search {
            text: text.into(),
            now: 0,
            offset: 0,
            folder: folder.map(|f| Path::new(f).into()),
            hidden: false,
            limit: 100,
        }
    }

    fn paths(found: &Found) -> Vec<String> {
        let items = found.items.iter().map(|i| {
            let folder = PathBuf::from(&found.folders[i.folder as usize]);
            folder.join(PathBuf::from(&i.name)).display().to_string()
        });
        items.collect()
    }

    #[test]
    fn answers_by_drive_and_folder() {
        let server = server();
        let found = server.search(&search("arbolito", None));
        assert_eq!(found.covered, ["Q:", "R:"]);
        assert_eq!(
            paths(&found),
            [r"Q:\Fotos\2026\arbolito.png", r"R:\Fotos\2026\arbolito.png"]
        );
        let found = server.search(&search("arbol", Some(r"r:\fotos\2026")));
        assert_eq!(paths(&found), [r"R:\Fotos\2026\arbolito.png"]);
        // Lo que no conoce lo dice, para que se recorra de la forma normal.
        for unknown in [r"R:\Nada", r"C:\Windows", r"\\nas\fotos"] {
            assert!(
                server
                    .search(&search("a", Some(unknown)))
                    .covered
                    .is_empty()
            );
        }
        assert_eq!(found.items[0].size, 10);
    }

    /// Por la canalizacion real. No necesita administrador.
    #[test]
    fn serves_over_the_pipe() {
        let user = crate::setup::current_user().unwrap();
        // Con los permisos reales, solo el sistema puede crear mas extremos.
        let strict = PipeFactory::new(&user).unwrap();
        if let Ok(first) = strict.create(true) {
            assert!(strict.create(false).is_err());
            drop(first);
        }
        // La prueba hace de servicio sin serlo, y necesita crearlos.
        let factory = PipeFactory::with_rights(&user, "GA").unwrap();
        let first = match factory.create(true) {
            Ok(first) => first,
            // El servicio de verdad esta instalado: el nombre es suyo, y asi debe ser.
            Err(_) => return,
        };
        assert!(
            factory.create(true).is_err(),
            "nadie mas puede usar el nombre"
        );
        let server = Arc::new(server());
        std::thread::spawn(move || server.serve(&factory, first));
        let mut client = Client::default();
        let clock = Clock { now: 0, offset: 0 };
        let found = client.search("arbolito", clock, None, false, 10).unwrap();
        assert_eq!((found.entries.len(), found.total), (2, 2));
        assert_eq!(
            found.entries[0].location.as_deref(),
            Some(Path::new(r"Q:\Fotos\2026"))
        );
        // Otra conexion a la vez, y una peticion descomunal que solo cierra la suya.
        let mut other = Client::default();
        assert_eq!(other.status().unwrap().len(), 2);
        let huge = "x".repeat(MAX_REQUEST + 1);
        assert!(other.search(&huge, clock, None, false, 10).is_err());
        assert!(client.search("arbol", clock, None, false, 1).is_ok());
    }
}
