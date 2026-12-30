//! Mensajes entre la ventana y `rexplorer-shell`, y el control de ese proceso.
//!
//! Van por la entrada y salida estandar del proceso hijo: nadie mas puede conectarse, y si un
//! extremo desaparece el otro lo nota al instante.

mod host;

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub use host::Host;

/// Limite de un mensaje: un tamaño mayor solo puede ser un error.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// Ruta en UTF-16, sin perdidas aunque el nombre no sea texto valido.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WidePath(Vec<u16>);

impl WidePath {
    pub fn as_wide(&self) -> &[u16] {
        &self.0
    }
}

impl From<&OsStr> for WidePath {
    fn from(text: &OsStr) -> Self {
        Self(text.encode_wide().collect())
    }
}

impl From<&Path> for WidePath {
    fn from(path: &Path) -> Self {
        Self(path.as_os_str().encode_wide().collect())
    }
}

impl From<&WidePath> for PathBuf {
    fn from(path: &WidePath) -> Self {
        OsString::from_wide(&path.0).into()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IconOf {
    Folder,
    /// Sin punto. No accede al disco.
    Extension(String),
    /// Icono propio: programas, accesos directos, carpetas personalizadas.
    Path(WidePath),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Command {
    Icon {
        of: IconOf,
        size: u32,
    },
    Thumbnail {
        path: WidePath,
        size: u32,
    },
    /// Menu de unos elementos de una misma carpeta.
    ItemMenu {
        paths: Vec<WidePath>,
        extended: bool,
    },
    /// Menu del fondo de una carpeta.
    FolderMenu {
        folder: WidePath,
        extended: bool,
    },
    /// Ejecuta una opcion de un menu ya entregado.
    Invoke {
        menu: u64,
        item: u32,
    },
    CloseMenu {
        menu: u64,
    },
    /// Abre como un doble clic.
    Open {
        path: WidePath,
    },
    Properties {
        paths: Vec<WidePath>,
    },
    /// Solo con `RX_SHELL_TEST`.
    TestCrash,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub command: Command,
}

/// Pixeles BGRA de arriba abajo, con alfa sin premultiplicar.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MenuItem {
    pub label: String,
    /// `None` en separadores y submenus.
    pub id: Option<u32>,
    /// Nombre interno de la accion, si lo declara.
    pub verb: Option<String>,
    pub enabled: bool,
    pub checked: bool,
    pub separator: bool,
    pub icon: Option<Image>,
    pub children: Vec<MenuItem>,
}

/// Extension que no respondio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Culprit {
    pub name: String,
    pub dll: WidePath,
    /// Identificadores que registra; bloquearlos evita que se vuelva a cargar.
    pub classes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reply {
    /// `None`: no tiene imagen.
    Image(Option<Image>),
    Menu(Vec<MenuItem>),
    /// El menu supero su limite de tiempo. El proceso ya no es de fiar: hay que relanzarlo.
    MenuStuck(Option<Culprit>),
    /// Lo que se queria abrir es un acceso directo a esta carpeta.
    Folder(WidePath),
    Done,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub reply: Reply,
}

pub fn write_message(out: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let bytes = postcard::to_stdvec(message).map_err(io::Error::other)?;
    let length = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    out.write_all(&length.to_le_bytes())?;
    out.write_all(&bytes)?;
    out.flush()
}

/// `None` al cerrarse el otro extremo.
pub fn read_message<T: DeserializeOwned>(input: &mut impl Read) -> io::Result<Option<T>> {
    read_limited(input, MAX_MESSAGE)
}

/// Igual, rechazando mensajes de mas de `limit` bytes sin reservar memoria para ellos.
pub fn read_limited<T: DeserializeOwned>(
    input: &mut impl Read,
    limit: usize,
) -> io::Result<Option<T>> {
    let mut length = [0; 4];
    if let Err(error) = input.read_exact(&mut length) {
        return match error.kind() {
            io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => Ok(None),
            _ => Err(error),
        };
    }
    let length = u32::from_le_bytes(length) as usize;
    if length > limit {
        return Err(io::Error::other("mensaje demasiado grande"));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    postcard::from_bytes(&bytes)
        .map(Some)
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let path = PathBuf::from(OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0xF1]));
        let request = Request {
            id: 7,
            command: Command::Open {
                path: (&*path).into(),
            },
        };
        let mut pipe = Vec::new();
        write_message(&mut pipe, &request).unwrap();
        write_message(
            &mut pipe,
            &Response {
                id: 7,
                reply: Reply::Done,
            },
        )
        .unwrap();
        let mut input = &pipe[..];
        let back: Request = read_message(&mut input).unwrap().unwrap();
        let Command::Open { path: received } = back.command else {
            panic!()
        };
        assert_eq!(PathBuf::from(&received), path);
        let back: Response = read_message(&mut input).unwrap().unwrap();
        assert_eq!(back.reply, Reply::Done);
        assert!(read_message::<Response>(&mut input).unwrap().is_none());
    }

    #[test]
    fn rejects_garbage() {
        assert!(read_message::<Response>(&mut &[0xFF; 32][..]).is_err());
        assert!(read_message::<Response>(&mut &[9, 0, 0, 0, 1][..]).is_err());
        assert!(read_message::<Response>(&mut &[2, 0, 0, 0, 0xFF, 0xFF][..]).is_err());
    }
}
