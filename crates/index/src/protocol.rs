//! Mensajes entre la aplicacion y el servicio.

use rx_ipc::WidePath;
use serde::{Deserialize, Serialize};

pub const PIPE: &str = r"\\.\pipe\rexplorer-index";
/// Una pregunta ocupa mucho menos; mas es un error o un abuso.
pub const MAX_REQUEST: usize = 256 * 1024;
/// Resultados que el servicio entrega como mucho, pida lo que pida el cliente.
pub const MAX_RESULTS: u32 = 200_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    Search(Search),
    Status,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Search {
    pub text: String,
    /// Hora del usuario: «hoy» depende de su zona horaria, no de la del servicio.
    pub now: i64,
    pub offset: i64,
    /// Carpeta en la que buscar. `None`: todos los discos.
    pub folder: Option<WidePath>,
    pub hidden: bool,
    pub limit: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Response {
    Found(Found),
    Status(Vec<VolumeStatus>),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Found {
    pub folders: Vec<WidePath>,
    pub items: Vec<Item>,
    pub total: u64,
    /// Discos que si se consultaron, como `C:`. Los demas hay que recorrerlos.
    pub covered: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    /// Posicion en `folders`.
    pub folder: u32,
    pub name: WidePath,
    pub size: u64,
    pub modified: u64,
    pub attributes: u32,
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VolumeStatus {
    /// Como `C:`.
    pub drive: String,
    /// `false` mientras se lee por primera vez.
    pub ready: bool,
    pub files: u64,
    pub error: Option<String>,
}
