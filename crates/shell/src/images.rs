use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use rx_ipc::{Command, IconOf, Image, Reply, WidePath};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, GetObjectW, HBITMAP, SelectObject,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE, SHIL_JUMBO,
    SHIL_LARGE, SHIL_SMALL, SIIGBF, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_MASK, DI_NORMAL, DestroyIcon, DrawIconEx, HICON};
use windows::core::HSTRING;

use crate::Output;

const THREADS: usize = 4;

/// Hilos que extraen imagenes. El orden y las prioridades los decide la ventana.
pub struct Images(Sender<(u64, Command)>);

impl Images {
    pub fn new(output: Output) -> Self {
        let (sender, receiver) = channel();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..THREADS {
            let (receiver, output) = (receiver.clone(), output.clone());
            std::thread::spawn(move || work(&receiver, &output));
        }
        Self(sender)
    }

    pub fn push(&self, id: u64, command: Command) {
        let _ = self.0.send((id, command));
    }
}

fn work(receiver: &Mutex<Receiver<(u64, Command)>>, output: &Output) {
    crate::init_apartment();
    loop {
        let next = receiver.lock().unwrap().recv();
        let Ok((id, command)) = next else { return };
        let (Command::Icon { size, .. } | Command::Thumbnail { size, .. }) = command else {
            continue;
        };
        let image = match command {
            Command::Icon {
                of: IconOf::Folder,
                size,
            } => generic_icon("carpeta", true, size),
            Command::Icon {
                of: IconOf::Extension(extension),
                size,
            } => generic_icon(&format!("x.{extension}"), false, size),
            Command::Icon {
                of: IconOf::Path(path),
                size,
            } => from_shell(&path, size, SIIGBF_ICONONLY),
            Command::Thumbnail { path, size } => from_shell(&path, size, SIIGBF_THUMBNAILONLY),
            _ => None,
        };
        output.send(id, Reply::Image(image.map(|image| shrink(image, size))));
    }
}

/// Icono que corresponde a un tipo de archivo. No accede al disco.
fn generic_icon(name: &str, folder: bool, size: u32) -> Option<Image> {
    let image = system_icon(name, folder, size)?;
    if size > 48 && is_small_in_corner(&image) {
        return system_icon(name, folder, 48);
    }
    Some(image)
}

/// Los tipos sin icono grande dan uno de 48 en la esquina de un lienzo de 256.
fn is_small_in_corner(image: &Image) -> bool {
    let width = image.width as usize;
    let alpha = image.bgra.as_chunks::<4>().0.iter().map(|p| p[3]);
    alpha
        .enumerate()
        .all(|(i, alpha)| alpha == 0 || (i % width < 64 && i / width < 64))
}

fn system_icon(name: &str, folder: bool, size: u32) -> Option<Image> {
    let attributes = if folder {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut info = SHFILEINFOW::default();
    let list = match size {
        0..=16 => SHIL_SMALL,
        17..=32 => SHIL_LARGE,
        33..=48 => SHIL_EXTRALARGE,
        _ => SHIL_JUMBO,
    };
    // SAFETY: `info` tiene el tamaño indicado y el icono obtenido se destruye aqui.
    unsafe {
        let found = SHGetFileInfoW(
            &HSTRING::from(name),
            attributes,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES,
        );
        if found == 0 {
            return None;
        }
        let images: IImageList = SHGetImageList(list as i32).ok()?;
        let icon = images.GetIcon(info.iIcon, ILD_TRANSPARENT.0).ok()?;
        let side = match list {
            SHIL_SMALL => 16,
            SHIL_LARGE => 32,
            SHIL_EXTRALARGE => 48,
            _ => 256,
        };
        let image = from_icon(icon, side);
        let _ = DestroyIcon(icon);
        image
    }
}

/// Pruebas: con `RX_SHELL_TEST`, ciertos nombres imitan una extension defectuosa.
fn misbehave(path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !name.starts_with("rx-prueba-") || std::env::var_os("RX_SHELL_TEST").is_none() {
        return;
    }
    if name.contains("cuelga") {
        loop {
            std::thread::park();
        }
    }
    if name.contains("revienta") {
        std::process::abort();
    }
}

/// Abrir uno de estos archivos lo descargaria.
fn is_cloud_only(path: &HSTRING) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    // SAFETY: la cadena vive toda la llamada.
    let attributes = unsafe { GetFileAttributesW(path) };
    attributes == INVALID_FILE_ATTRIBUTES
        || attributes & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

fn from_shell(path: &WidePath, size: u32, flags: SIIGBF) -> Option<Image> {
    let path = PathBuf::from(path);
    misbehave(&path);
    let path = HSTRING::from(path.as_os_str());
    if is_cloud_only(&path) {
        return None;
    }
    let size = SIZE {
        cx: size as i32,
        cy: size as i32,
    };
    // SAFETY: el mapa de bits devuelto es nuestro y se libera aqui.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&path, None).ok()?;
        let bitmap = factory.GetImage(size, flags).ok()?;
        let image = from_bitmap(bitmap);
        let _ = DeleteObject(bitmap.into());
        image
    }
}

/// Reduce al tamaño pedido promediando: la tarjeta grafica, al encoger mucho, deja dientes.
fn shrink(image: Image, limit: u32) -> Image {
    let largest = image.width.max(image.height);
    if largest <= limit || limit == 0 {
        return image;
    }
    let scaled = |side: u32| (side * limit / largest).max(1);
    let (width, height) = (scaled(image.width), scaled(image.height));
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    let span = |i: u32, from: u32, to: u32| {
        let start = i * from / to;
        start..((i + 1) * from).div_ceil(to).max(start + 1)
    };
    for y in 0..height {
        for x in 0..width {
            // El color pesa segun su alfa; si no, los bordes se oscurecen.
            let (mut sum, mut alpha, mut count) = ([0u64; 3], 0u64, 0u64);
            for sy in span(y, image.height, height) {
                for sx in span(x, image.width, width) {
                    let at = ((sy * image.width + sx) * 4) as usize;
                    let a = u64::from(image.bgra[at + 3]);
                    for (sum, &c) in sum.iter_mut().zip(&image.bgra[at..at + 3]) {
                        *sum += u64::from(c) * a;
                    }
                    alpha += a;
                    count += 1;
                }
            }
            bgra.extend(sum.map(|c| c.checked_div(alpha).unwrap_or(0) as u8));
            bgra.push((alpha / count) as u8);
        }
    }
    Image {
        width,
        height,
        bgra,
    }
}

fn header(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negativo: filas de arriba abajo.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Convierte un mapa de bits del shell, con alfa premultiplicada, o sin ella si es opaco.
pub fn from_bitmap(bitmap: HBITMAP) -> Option<Image> {
    let mut info = BITMAP::default();
    // SAFETY: `info` y el bufer tienen los tamaños indicados; el DC se libera aqui.
    unsafe {
        let size = size_of::<BITMAP>() as i32;
        if GetObjectW(bitmap.into(), size, Some((&raw mut info).cast())) == 0 {
            return None;
        }
        let (width, height) = (info.bmWidth, info.bmHeight.abs());
        if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
            return None;
        }
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut header(width, height),
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        if lines == 0 {
            return None;
        }
        if info.bmBitsPixel < 32 || bgra.iter().skip(3).step_by(4).all(|&a| a == 0) {
            bgra.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        }
        unpremultiply(&mut bgra);
        Some(Image {
            width: width as u32,
            height: height as u32,
            bgra,
        })
    }
}

fn unpremultiply(bgra: &mut [u8]) {
    for pixel in bgra.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = (u32::from(*channel) * 255 / alpha).min(255) as u8;
            }
        }
    }
}

fn from_icon(icon: HICON, side: i32) -> Option<Image> {
    let mut bgra = draw(icon, side, false)?;
    // Los iconos antiguos no tienen alfa: la da su mascara, negra donde son opacos.
    if bgra.iter().skip(3).step_by(4).all(|&a| a == 0) {
        let mask = draw(icon, side, true)?;
        for (pixel, mask) in bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(mask.as_chunks::<4>().0)
        {
            pixel[3] = if mask[0] == 0 { 255 } else { 0 };
        }
    }
    unpremultiply(&mut bgra);
    Some(Image {
        width: side as u32,
        height: side as u32,
        bgra,
    })
}

fn draw(icon: HICON, side: i32, mask: bool) -> Option<Vec<u8>> {
    let mut bits = std::ptr::null_mut();
    // SAFETY: `bits` apunta a side*side*4 bytes mientras exista el mapa; se copia antes.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bitmap = CreateDIBSection(
            Some(dc),
            &header(side, side),
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        );
        let Ok(bitmap) = bitmap else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bitmap.into());
        let flags = if mask { DI_MASK } else { DI_NORMAL };
        let drawn = DrawIconEx(dc, 0, 0, icon, side, side, 0, None, flags).is_ok();
        let bytes = std::slice::from_raw_parts(bits.cast::<u8>(), (side * side * 4) as usize);
        let bytes = drawn.then(|| bytes.to_vec());
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        bytes
    }
}
