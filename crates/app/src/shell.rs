//! Trato con `rexplorer-shell`: imagenes, menus de otros programas y abrir archivos.
//!
//! Hay dos procesos: uno para imagenes, que se termina sin miramientos si algo se cuelga, y otro
//! para lo que pide el usuario, que puede tener ventanas abiertas y nunca se mata.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext, Context, Entity, EventEmitter, Global, RenderImage};
use image::{Frame, RgbaImage};
use rx_core::Entry;
use rx_ipc::{Command, Host, IconOf, Image, MenuItem, Reply, Response};
use smallvec::smallvec;
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// Tantos como hilos tiene el proceso: asi lo que tarda es culpa de quien esta en curso.
use crate::settings::Settings;

const IMAGES_AT_ONCE: usize = 4;
const IMAGE_LIMIT: Duration = Duration::from_secs(10);
const MAX_IMAGES: usize = 4000;
/// Margen sobre el limite que ya aplica el propio proceso.
const MENU_LIMIT: Duration = Duration::from_secs(6);
/// Arranques permitidos por minuto antes de darlo por inservible.
const MAX_STARTS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ImageKey {
    Icon(IconOf, u32),
    Thumbnail {
        path: PathBuf,
        modified: u64,
        size: u32,
    },
}

impl ImageKey {
    /// Icono de `entry`. El de los programas y accesos directos esta en el propio archivo.
    pub fn icon(entry: &Entry, path: impl FnOnce() -> PathBuf, size: u32) -> Self {
        const READONLY_OR_SYSTEM: u32 = 0x1 | 0x4;
        let own = if entry.is_dir() {
            // Asi marca Windows las carpetas con icono propio.
            entry.attributes & READONLY_OR_SYSTEM != 0
        } else {
            let own = [
                "exe", "lnk", "ico", "url", "msc", "cpl", "scr", "cur", "ani",
            ];
            own.iter()
                .any(|e| entry.extension().eq_ignore_ascii_case(e))
        };
        let of = if own && !entry.is_cloud_only() {
            IconOf::Path((&*path()).into())
        } else {
            Self::generic(entry)
        };
        Self::Icon(of, size)
    }

    /// El de su tipo, que sirve mientras llega el propio.
    pub fn generic_icon(entry: &Entry, size: u32) -> Self {
        Self::Icon(Self::generic(entry), size)
    }

    fn generic(entry: &Entry) -> IconOf {
        if entry.is_dir() {
            IconOf::Folder
        } else {
            IconOf::Extension(entry.extension().to_lowercase())
        }
    }

    /// `None` si no puede tener miniatura, o si pedirla descargaria el archivo.
    pub fn thumbnail(entry: &Entry, path: impl FnOnce() -> PathBuf, size: u32) -> Option<Self> {
        let possible = !entry.is_dir()
            && !entry.is_cloud_only()
            && entry.size > 0
            && !matches!(
                entry.extension().to_ascii_lowercase().as_str(),
                "" | "exe" | "dll" | "lnk" | "txt" | "zip" | "iso" | "bin"
            );
        possible.then(|| Self::Thumbnail {
            path: path(),
            modified: entry.modified,
            size,
        })
    }

    fn command(&self) -> Command {
        match self {
            Self::Icon(of, size) => Command::Icon {
                of: of.clone(),
                size: *size,
            },
            Self::Thumbnail { path, size, .. } => Command::Thumbnail {
                path: (&**path).into(),
                size: *size,
            },
        }
    }
}

struct Slot {
    /// `None`: se intento y no tiene.
    image: Option<Arc<RenderImage>>,
    last_used: Cell<u64>,
}

struct InFlight {
    id: u64,
    key: ImageKey,
    since: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Images,
    User,
}

/// Uno de los dos procesos, que se relanza al necesitarlo.
#[derive(Default)]
struct Process {
    host: Option<Host>,
    /// Distingue las respuestas del proceso actual de las de uno ya abandonado.
    generation: u64,
    starts: Vec<Instant>,
}

pub enum ShellEvent {
    Menu {
        menu: u64,
        items: Vec<MenuItem>,
        /// Extension que hubo que omitir.
        skipped: Option<String>,
    },
    MenuFailed {
        menu: u64,
        reason: String,
    },
    /// Lo que se abrio era un acceso directo a una carpeta.
    OpenFolder(PathBuf),
    Failed(String),
}

enum Ask {
    Menu {
        command: Command,
        attempts: u32,
        skipped: Option<String>,
    },
    Action(&'static str),
}

pub struct Shell {
    program: Option<PathBuf>,
    images: Process,
    user: Process,
    next_id: u64,
    slots: HashMap<ImageKey, Slot>,
    clock: Cell<u64>,
    /// Lo que se ve y falta, de mas a menos urgente.
    wanted: Vec<ImageKey>,
    in_flight: Vec<InFlight>,
    /// Veces que el proceso murio con esta imagen en curso.
    strikes: HashMap<ImageKey, u32>,
    asked: HashMap<u64, Ask>,
    blocked: HashSet<String>,
}

impl EventEmitter<ShellEvent> for Shell {}

pub struct SharedShell(pub Entity<Shell>);

impl Global for SharedShell {}

impl Shell {
    /// Sin `program` no hay iconos ni menus ajenos, y todo lo demas funciona igual.
    pub fn install(program: Option<PathBuf>, cx: &mut App) {
        let settings = Settings::global(cx).read(cx);
        let blocked = settings.preferences().blocked.keys().cloned().collect();
        let shell = cx.new(|cx| {
            let mut shell = Self {
                program,
                images: Process::default(),
                user: Process::default(),
                next_id: 1,
                slots: HashMap::new(),
                clock: Cell::new(0),
                wanted: Vec::new(),
                in_flight: Vec::new(),
                strikes: HashMap::new(),
                asked: HashMap::new(),
                blocked,
            };
            // Arrancados de antemano, el primer menu y los primeros iconos salen antes.
            shell.ensure(Role::Images, cx);
            shell.ensure(Role::User, cx);
            shell
        });
        cx.set_global(SharedShell(shell));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SharedShell>().0.clone()
    }

    fn process(&mut self, role: Role) -> &mut Process {
        match role {
            Role::Images => &mut self.images,
            Role::User => &mut self.user,
        }
    }

    /// El proceso, arrancandolo si hace falta. `None` si no esta disponible.
    fn ensure(&mut self, role: Role, cx: &mut Context<Self>) -> Option<&Host> {
        let program = self.program.clone()?;
        let args: Vec<OsString> = self
            .blocked
            .iter()
            .map(|class| format!("--bloquear={class}").into())
            .collect();
        let process = self.process(role);
        if process.host.is_none() {
            let now = Instant::now();
            process
                .starts
                .retain(|&at| now - at < Duration::from_secs(60));
            if process.starts.len() >= MAX_STARTS {
                return None;
            }
            process.starts.push(now);
            process.generation += 1;
            let generation = process.generation;
            let (sender, receiver) = async_channel::unbounded();
            process.host = Some(Host::start(program, args, move |response| {
                let _ = sender.send_blocking(response);
            }));
            cx.spawn(async move |this, cx| {
                while let Ok(response) = receiver.recv().await {
                    let updated = this.update(cx, |this, cx| {
                        if this.process(role).generation != generation {
                            return;
                        }
                        match response {
                            Some(response) => this.on_response(response, cx),
                            None => this.on_death(role, cx),
                        }
                    });
                    if updated.is_err() {
                        return;
                    }
                }
            })
            .detach();
        }
        self.process(role).host.as_ref()
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn on_response(&mut self, Response { id, reply }: Response, cx: &mut Context<Self>) {
        if let Reply::Image(image) = reply {
            if let Some(at) = self.in_flight.iter().position(|f| f.id == id) {
                let key = self.in_flight.swap_remove(at).key;
                self.strikes.remove(&key);
                self.store(key, image.and_then(to_render), cx);
                self.pump(cx);
            }
            return;
        }
        match (self.asked.remove(&id), reply) {
            (Some(Ask::Menu { skipped, .. }), Reply::Menu(items)) => cx.emit(ShellEvent::Menu {
                menu: id,
                items,
                skipped,
            }),
            (
                Some(Ask::Menu {
                    command, attempts, ..
                }),
                Reply::MenuStuck(culprit),
            ) => {
                let name = culprit.as_ref().map(|c| c.name.clone());
                if let Some(culprit) = &culprit {
                    Settings::global(cx).update(cx, |settings, cx| {
                        settings.change(
                            |p| {
                                let class = |c: &String| (c.clone(), culprit.name.clone());
                                p.blocked.extend(culprit.classes.iter().map(class));
                            },
                            cx,
                        )
                    });
                }
                let new = culprit.is_some_and(|c| {
                    // `|` y no `||`: hay que anotarlas todas.
                    c.classes
                        .into_iter()
                        .fold(false, |new, class| self.blocked.insert(class) | new)
                });
                // Se suelta sin matarlo: puede tener ventanas abiertas por el usuario.
                self.abandon_user(cx);
                self.retry_menu(id, command, attempts, new, name, cx);
            }
            (Some(Ask::Menu { .. }), Reply::Failed(reason)) => {
                cx.emit(ShellEvent::MenuFailed { menu: id, reason })
            }
            (Some(Ask::Action(_)), Reply::Folder(path)) => {
                cx.emit(ShellEvent::OpenFolder((&path).into()))
            }
            (Some(Ask::Action(what)), Reply::Failed(reason)) => {
                cx.emit(ShellEvent::Failed(format!("{what}: {reason}")))
            }
            _ => {}
        }
    }

    /// El proceso termino sin que nadie se lo pidiera: una extension lo hizo fallar.
    fn on_death(&mut self, role: Role, cx: &mut Context<Self>) {
        self.process(role).host = None;
        match role {
            Role::Images => {
                for InFlight { key, .. } in std::mem::take(&mut self.in_flight) {
                    let strikes = self.strikes.entry(key.clone()).or_default();
                    *strikes += 1;
                    if *strikes >= 2 {
                        self.store(key, None, cx);
                    }
                }
                cx.notify();
            }
            Role::User => self.fail_pending(cx),
        }
    }

    fn fail_pending(&mut self, cx: &mut Context<Self>) {
        for (id, ask) in std::mem::take(&mut self.asked) {
            match ask {
                Ask::Menu {
                    command, attempts, ..
                } => self.retry_menu(id, command, attempts, false, None, cx),
                Ask::Action(what) => cx.emit(ShellEvent::Failed(format!(
                    "{what}: una extensión hizo fallar el proceso auxiliar"
                ))),
            }
        }
    }

    /// Vuelve a cargar una extension omitida, desde el proximo menu.
    pub fn unblock(&mut self, class: &str, cx: &mut Context<Self>) {
        self.blocked.remove(class);
        Settings::global(cx).update(cx, |settings, cx| {
            settings.change(|p| drop(p.blocked.remove(class)), cx)
        });
        self.abandon_user(cx);
    }

    fn abandon_user(&mut self, cx: &mut Context<Self>) {
        self.user.host = None;
        self.user.generation += 1;
        self.fail_pending(cx);
    }

    // --- Imagenes ---

    /// `None` si aun no se ha pedido; `Some(None)` si no tiene.
    pub fn image(&self, key: &ImageKey) -> Option<Option<Arc<RenderImage>>> {
        let slot = self.slots.get(key)?;
        self.clock.set(self.clock.get() + 1);
        slot.last_used.set(self.clock.get());
        Some(slot.image.clone())
    }

    /// Lo que se esta viendo y falta. Sustituye a lo anterior: lo que ya paso no interesa.
    pub fn want(&mut self, keys: Vec<ImageKey>, cx: &mut Context<Self>) {
        self.wanted = keys;
        self.pump(cx);
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.in_flight.len() < IMAGES_AT_ONCE {
            // Una sospechosa viaja sola, para no culpar a las que coincidan con ella.
            let alone = |key: &ImageKey| self.strikes.contains_key(key);
            if self.in_flight.iter().any(|f| alone(&f.key)) {
                return;
            }
            let busy = !self.in_flight.is_empty();
            let next = self.wanted.iter().position(|key| {
                !(self.slots.contains_key(key)
                    || self.in_flight.iter().any(|f| f.key == *key)
                    || busy && alone(key))
            });
            let Some(next) = next else { return };
            let key = self.wanted.remove(next);
            let id = self.id();
            let Some(host) = self.ensure(Role::Images, cx) else {
                return;
            };
            host.send(id, key.command());
            self.in_flight.push(InFlight {
                id,
                key,
                since: Instant::now(),
            });
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(IMAGE_LIMIT).await;
                let _ = this.update(cx, |this, cx| this.check_stuck(id, cx));
            })
            .detach();
        }
    }

    /// Si `id` sigue en curso, su extension no responde: se omite y se relanza el proceso.
    fn check_stuck(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.in_flight.iter().any(|f| f.id == id) {
            return;
        }
        // Las que llevan poco no tienen la culpa y se vuelven a pedir.
        let almost = IMAGE_LIMIT - Duration::from_millis(500);
        for InFlight { key, since, .. } in std::mem::take(&mut self.in_flight) {
            if since.elapsed() >= almost {
                self.store(key, None, cx);
            }
        }
        self.images.generation += 1;
        if let Some(host) = self.images.host.take() {
            host.kill();
        }
        cx.notify();
    }

    /// Al actualizar la carpeta se da otra oportunidad a lo que fallo.
    pub fn forget_failures(&mut self) {
        self.slots.retain(|_, slot| slot.image.is_some());
        self.strikes.clear();
    }

    fn store(&mut self, key: ImageKey, image: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        self.clock.set(self.clock.get() + 1);
        let last_used = self.clock.clone();
        self.slots.insert(key, Slot { image, last_used });
        if self.slots.len() > MAX_IMAGES {
            let mut ages: Vec<u64> = self.slots.values().map(|s| s.last_used.get()).collect();
            let quarter = MAX_IMAGES / 4;
            let (_, &mut limit, _) = ages.select_nth_unstable(quarter);
            let old = self.slots.extract_if(|_, s| s.last_used.get() < limit);
            // Liberar tambien su sitio en la tarjeta grafica.
            for image in old.filter_map(|(_, slot)| slot.image) {
                cx.drop_image(image, None);
            }
        }
        cx.notify();
    }

    // --- Menus y acciones ---

    pub fn item_menu(
        &mut self,
        paths: &[PathBuf],
        extended: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let paths = paths.iter().map(|p| (&**p).into()).collect();
        self.menu(Command::ItemMenu { paths, extended }, cx)
    }

    pub fn folder_menu(
        &mut self,
        folder: &Path,
        extended: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let folder = folder.into();
        self.menu(Command::FolderMenu { folder, extended }, cx)
    }

    fn menu(&mut self, command: Command, cx: &mut Context<Self>) -> Option<u64> {
        let id = self.id();
        self.ask_menu(id, command, 1, None, cx).then_some(id)
    }

    fn ask_menu(
        &mut self,
        id: u64,
        command: Command,
        attempts: u32,
        skipped: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.ensure(Role::User, cx) else {
            return false;
        };
        host.send(id, command.clone());
        self.asked.insert(
            id,
            Ask::Menu {
                command,
                attempts,
                skipped,
            },
        );
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MENU_LIMIT).await;
            let _ = this.update(cx, |this, cx| {
                let same = matches!(this.asked.get(&id), Some(Ask::Menu { attempts: a, .. }) if *a == attempts);
                if same {
                    this.asked.remove(&id);
                    this.abandon_user(cx);
                    cx.emit(ShellEvent::MenuFailed {
                        menu: id,
                        reason: "Otros programas no respondieron".into(),
                    });
                }
            });
        })
        .detach();
        true
    }

    /// Vuelve a pedir un menu tras un fallo, si hay motivos para esperar otro resultado.
    fn retry_menu(
        &mut self,
        id: u64,
        command: Command,
        attempts: u32,
        blocked_more: bool,
        culprit: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let worth_it = if blocked_more {
            attempts < 4
        } else {
            attempts < 2
        };
        if worth_it && self.ask_menu(id, command, attempts + 1, culprit.clone(), cx) {
            return;
        }
        let reason = match culprit {
            Some(name) => format!("«{name}» no responde"),
            None => "Otro programa impide mostrar sus opciones".into(),
        };
        cx.emit(ShellEvent::MenuFailed { menu: id, reason });
    }

    pub fn close_menu(&mut self, menu: u64) {
        self.asked.remove(&menu);
        if let Some(host) = &self.user.host {
            host.send(0, Command::CloseMenu { menu });
        }
    }

    pub fn invoke(&mut self, menu: u64, item: u32, cx: &mut Context<Self>) {
        let command = Command::Invoke { menu, item };
        self.act("No se pudo completar la acción", command, cx);
    }

    pub fn open(&mut self, path: &Path, cx: &mut Context<Self>) {
        let command = Command::Open { path: path.into() };
        self.act("No se pudo abrir", command, cx);
    }

    pub fn properties(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let paths = paths.iter().map(|p| (&**p).into()).collect();
        let command = Command::Properties { paths };
        self.act("No se pudieron mostrar las propiedades", command, cx);
    }

    fn act(&mut self, what: &'static str, command: Command, cx: &mut Context<Self>) {
        let id = self.id();
        let Some(host) = self.ensure(Role::User, cx) else {
            let reason = "falta rexplorer-shell.exe o no consigue arrancar";
            return cx.emit(ShellEvent::Failed(format!("{what}: {reason}")));
        };
        if let Some(process) = host.process_id() {
            // Sin este permiso, lo que abra apareceria detras de esta ventana.
            // SAFETY: solo cede el primer plano a un proceso propio.
            let _ = unsafe { AllowSetForegroundWindow(process) };
        }
        host.send(id, command);
        self.asked.insert(id, Ask::Action(what));
    }
}

/// gpui espera BGRA, que es lo que llega.
pub fn to_render(image: Image) -> Option<Arc<RenderImage>> {
    let buffer = RgbaImage::from_raw(image.width, image.height, image.bgra)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(buffer)])))
}
