use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use rx_ipc::{MenuItem, Reply, WidePath};
use windows::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_CANCELLED, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFObject, BHID_SFUIObject, CMF_CANRENAME, CMF_EXTENDEDVERBS, CMF_ITEMMENU, CMF_NORMAL,
    CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2,
    IContextMenu3, ILFree, IShellFolder, IShellItem, IShellItemArray, SEE_MASK_UNICODE,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DestroyMenu, GetCursorPos, GetMenuItemCount,
    GetMenuItemInfoW, HMENU, MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR, MIIM_BITMAP,
    MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, SW_SHOWNORMAL, WINDOW_EX_STYLE,
    WM_INITMENUPOPUP, WS_POPUP,
};
use windows::core::{HRESULT, HSTRING, Interface, PCSTR, PCWSTR, PSTR, PWSTR, Result, w};

use crate::{Output, block, culprit, images, linger, open};

/// Lo que puede tardar un menu en estar listo.
const TIME_LIMIT: Duration = Duration::from_secs(3);
const FIRST_ID: u32 = 1;
const LAST_ID: u32 = 0x7FFF;
const MAX_DEPTH: usize = 4;

pub enum Of {
    Items(Vec<WidePath>),
    Folder(WidePath),
}

enum Order {
    Invoke { id: u64, item: u32 },
}

/// Un menu vivo en su propio hilo. Al soltarlo se libera.
pub struct Menu(Sender<Order>);

struct ThreadHandle(HANDLE);
// SAFETY: es un descriptor del sistema, valido en cualquier hilo del proceso.
unsafe impl Send for ThreadHandle {}

impl Menu {
    pub fn open(id: u64, of: Of, extended: bool, output: &Output) -> Self {
        let (orders, pending) = channel();
        let (progress, watched) = channel();
        let worker = output.clone();
        std::thread::spawn(move || run(id, of, extended, pending, progress, worker));
        let output = output.clone();
        std::thread::spawn(move || watch(id, &watched, &output));
        Self(orders)
    }

    pub fn invoke(&self, id: u64, item: u32) {
        let _ = self.0.send(Order::Invoke { id, item });
    }
}

/// Vigila que el menu se construya a tiempo; si no, busca al responsable.
fn watch(id: u64, progress: &Receiver<Option<ThreadHandle>>, output: &Output) {
    let Ok(Some(thread)) = progress.recv() else {
        return;
    };
    // Solo el agotamiento del plazo es un cuelgue; `Ok(None)` indica que termino.
    if let Err(RecvTimeoutError::Timeout) = progress.recv_timeout(TIME_LIMIT) {
        output.send(id, Reply::MenuStuck(culprit::find(thread.0)));
    }
}

fn run(
    id: u64,
    of: Of,
    extended: bool,
    orders: Receiver<Order>,
    progress: Sender<Option<ThreadHandle>>,
    output: Output,
) {
    crate::init_apartment();
    let thread_ref = linger::ThreadRef::install();
    block::apply();
    let mut thread = HANDLE::default();
    // SAFETY: duplica el pseudodescriptor de este hilo para que otro pueda usarlo.
    unsafe {
        let process = GetCurrentProcess();
        let _ = DuplicateHandle(
            process,
            GetCurrentThread(),
            process,
            &mut thread,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        );
    }
    let _ = progress.send(Some(ThreadHandle(thread)));
    let built = build(&of, extended);
    let _ = progress.send(None);
    let (menu, folder) = match built {
        Ok((menu, items, folder)) => {
            output.send(id, Reply::Menu(items));
            (menu, folder)
        }
        Err(error) => return output.send(id, Reply::Failed(error.message())),
    };
    // Algunas extensiones dejan ventanas o avisos en este hilo: hay que seguir atendiendolo.
    loop {
        open::pump();
        match orders.recv_timeout(Duration::from_millis(10)) {
            Ok(Order::Invoke { id, item }) => {
                let _working = linger::Working::start();
                let before = thread_ref.count();
                output.send(
                    id,
                    match invoke(&menu, item, &folder) {
                        Ok(()) => Reply::Done,
                        // Que el usuario diga que no en un aviso no es un fallo.
                        Err(error) if is_cancelled(&error) => Reply::Done,
                        Err(error) => Reply::Failed(error.message()),
                    },
                );
                open::pump_until_done(thread_ref, before);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn is_cancelled(error: &windows::core::Error) -> bool {
    const COPYENGINE_E_USER_CANCELLED: HRESULT = HRESULT(0x8027_0000_u32 as i32);
    [COPYENGINE_E_USER_CANCELLED, ERROR_CANCELLED.to_hresult()].contains(&error.code())
}

struct Built {
    context: IContextMenu,
    window: HWND,
    menu: HMENU,
}

impl Drop for Built {
    fn drop(&mut self) {
        // SAFETY: lo creo `build` en este mismo hilo.
        let _ = unsafe { DestroyMenu(self.menu) };
    }
}

pub fn item_array(paths: &[PathBuf]) -> Result<IShellItemArray> {
    let mut lists: Vec<*const ITEMIDLIST> = Vec::new();
    let mut result = Ok(());
    // SAFETY: cada lista se libera despues de crear la coleccion, que hace su propia copia.
    unsafe {
        for path in paths {
            let mut list = std::ptr::null_mut();
            let path = HSTRING::from(path.as_os_str());
            result = SHParseDisplayName(&path, None, &mut list, 0, None);
            if result.is_err() {
                break;
            }
            lists.push(list);
        }
        let array = result.and_then(|()| SHCreateShellItemArrayFromIDLists(&lists));
        lists.into_iter().for_each(|list| ILFree(Some(list)));
        array
    }
}

fn build(of: &Of, extended: bool) -> Result<(Built, Vec<MenuItem>, PathBuf)> {
    // SAFETY: COM esta inicializado en este hilo; ventana y menu se usan solo aqui.
    unsafe {
        // Las extensiones necesitan una ventana de la que colgar sus dialogos.
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;
        let (context, folder, kind): (IContextMenu, PathBuf, u32) = match of {
            Of::Items(paths) => {
                let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
                let folder = paths
                    .first()
                    .and_then(|p| p.parent())
                    .unwrap_or(Path::new(""));
                let context = item_array(&paths)?.BindToHandler(None, &BHID_SFUIObject)?;
                (context, folder.to_path_buf(), CMF_ITEMMENU | CMF_CANRENAME)
            }
            Of::Folder(path) => {
                let path = PathBuf::from(path);
                let item: IShellItem =
                    SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
                let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject)?;
                (folder.CreateViewObject(window)?, path, CMF_NORMAL)
            }
        };
        let built = Built {
            context,
            window,
            menu: CreatePopupMenu()?,
        };
        let flags = kind | if extended { CMF_EXTENDEDVERBS } else { 0 };
        built
            .context
            .QueryContextMenu(built.menu, 0, FIRST_ID, LAST_ID, flags)
            .ok()?;
        let items = read(&built.context, built.menu, 0);
        Ok((built, items, folder))
    }
}

/// Lee las opciones. Los submenus se rellenan justo antes, como al abrirlos con el raton.
fn read(context: &IContextMenu, menu: HMENU, depth: usize) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = Vec::new();
    // SAFETY: `menu` es valido y los buferes viven durante cada llamada.
    unsafe {
        for index in 0..GetMenuItemCount(Some(menu)).max(0) as u32 {
            let mut text = [0u16; 512];
            let mut info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_STRING | MIIM_SUBMENU | MIIM_BITMAP,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                cch: text.len() as u32,
                ..Default::default()
            };
            if GetMenuItemInfoW(menu, index, true, &mut info).is_err() {
                continue;
            }
            if info.fType.contains(MFT_SEPARATOR) {
                // Ni al principio ni repetidos.
                if items.last().is_some_and(|i| !i.separator) {
                    items.push(separator());
                }
                continue;
            }
            let label = clean(&String::from_utf16_lossy(
                &text[..(info.cch as usize).min(511)],
            ));
            // Lo que dibuja la propia extension no se puede mostrar fuera de su menu.
            if label.is_empty() {
                continue;
            }
            let children = if info.hSubMenu.is_invalid() || depth >= MAX_DEPTH {
                Vec::new()
            } else {
                fill_submenu(context, info.hSubMenu, index);
                read(context, info.hSubMenu, depth + 1)
            };
            if !info.hSubMenu.is_invalid() && children.is_empty() {
                continue;
            }
            let id = (children.is_empty() && (FIRST_ID..=LAST_ID).contains(&info.wID))
                .then(|| info.wID - FIRST_ID);
            items.push(MenuItem {
                label,
                verb: id.and_then(|id| verb(context, id)),
                id,
                enabled: info.fState.0 & MFS_DISABLED.0 == 0,
                checked: info.fState.0 & MFS_CHECKED.0 != 0,
                separator: false,
                icon: icon(info.hbmpItem),
                children,
            });
        }
    }
    if items.last().is_some_and(|i| i.separator) {
        items.pop();
    }
    items
}

fn separator() -> MenuItem {
    MenuItem {
        label: String::new(),
        id: None,
        verb: None,
        enabled: false,
        checked: false,
        separator: true,
        icon: None,
        children: Vec::new(),
    }
}

/// Quita la marca de tecla (`&Abrir`) y el atajo que sigue a un tabulador.
fn clean(label: &str) -> String {
    let label = label.split('\t').next().unwrap_or_default();
    let mut out = String::new();
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
        } else if chars.peek() == Some(&'&') {
            out.push('&');
            chars.next();
        }
    }
    out.trim().to_owned()
}

/// Los valores pequeños y -1 no son mapas de bits, sino simbolos predefinidos.
fn icon(bitmap: HBITMAP) -> Option<rx_ipc::Image> {
    let value = bitmap.0 as isize;
    (!(-1..=11).contains(&value))
        .then(|| images::from_bitmap(bitmap))
        .flatten()
}

fn fill_submenu(context: &IContextMenu, submenu: HMENU, index: u32) {
    let (wparam, lparam) = (WPARAM(submenu.0 as usize), LPARAM(index as isize));
    // SAFETY: el menu es valido; es el mismo aviso que enviaria Windows al desplegarlo.
    unsafe {
        if let Ok(context) = context.cast::<IContextMenu3>() {
            let _ = context.HandleMenuMsg2(WM_INITMENUPOPUP, wparam, lparam, None);
        } else if let Ok(context) = context.cast::<IContextMenu2>() {
            let _ = context.HandleMenuMsg(WM_INITMENUPOPUP, wparam, lparam);
        }
    }
}

fn verb(context: &IContextMenu, id: u32) -> Option<String> {
    let mut text = [0u16; 128];
    // SAFETY: con GCS_VERBW la extension escribe UTF-16; se le indica un caracter menos.
    unsafe {
        let buffer = PSTR(text.as_mut_ptr().cast());
        let capacity = text.len() as u32 - 1;
        context
            .GetCommandString(id as usize, GCS_VERBW, None, buffer, capacity)
            .ok()?;
    }
    let end = text.iter().position(|&c| c == 0)?;
    let verb = String::from_utf16(&text[..end]).ok()?.to_lowercase();
    (!verb.is_empty()).then_some(verb)
}

fn invoke(menu: &Built, item: u32, folder: &Path) -> Result<()> {
    let wide = HSTRING::from(folder.as_os_str());
    let mut info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: menu.window,
        // Un identificador numerico viaja en el lugar del puntero.
        lpVerb: PCSTR(item as usize as *const u8),
        lpVerbW: PCWSTR(item as usize as *const u16),
        lpDirectoryW: PCWSTR(wide.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: la estructura extendida empieza como la basica e indica su tamaño; las cadenas
    // viven toda la llamada.
    unsafe {
        let _ = GetCursorPos(&mut info.ptInvoke);
        menu.context.InvokeCommand((&raw const info).cast())
    }
}
