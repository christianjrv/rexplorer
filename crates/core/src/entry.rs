use std::path::Path;
use std::sync::Arc;

use crate::query::Facts;
use crate::sort::fold;

const ATTR_HIDDEN: u32 = 0x2;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE_POINT: u32 = 0x400;
const ATTR_OFFLINE: u32 = 0x1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// Un elemento de una carpeta. Clonarlo es barato.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Nombre para mostrar.
    pub name: Arc<str>,
    /// Nombre exacto en UTF-16, solo si `name` no lo representa fielmente.
    /// NTFS admite nombres que no son Unicode valido; sin esto no se podrian abrir.
    pub raw_name: Option<Arc<[u16]>>,
    /// `name` normalizado para ordenar y filtrar.
    pub key: Arc<str>,
    pub size: u64,
    /// Fecha de modificacion como FILETIME (intervalos de 100 ns desde 1601, UTC).
    pub modified: u64,
    pub attributes: u32,
    /// Tipo de punto de analisis; 0 si no lo es.
    pub reparse_tag: u32,
    /// Carpeta que lo contiene, solo en resultados de busqueda.
    pub location: Option<Arc<Path>>,
}

impl Entry {
    pub fn from_utf16(name: &[u16], size: u64, modified: u64, attributes: u32) -> Self {
        let (text, raw_name) = match String::from_utf16(name) {
            Ok(text) => (text, None),
            Err(_) => (String::from_utf16_lossy(name), Some(Arc::from(name))),
        };
        Self {
            key: fold(&text).into(),
            name: text.into(),
            raw_name,
            size,
            modified,
            attributes,
            reparse_tag: 0,
            location: None,
        }
    }

    pub fn with_reparse_tag(mut self, tag: u32) -> Self {
        if self.attributes & ATTR_REPARSE_POINT != 0 {
            self.reparse_tag = tag;
        }
        self
    }

    /// Enlace simbolico o union: apunta a otra ubicacion y nunca se recorre al copiar o borrar.
    /// Los archivos de OneDrive tambien son puntos de analisis, pero no enlaces.
    pub fn is_link(&self) -> bool {
        const NAME_SURROGATE: u32 = 0x2000_0000;
        self.reparse_tag & NAME_SURROGATE != 0
    }

    /// Nombre exacto para construir rutas.
    pub fn os_name(&self) -> std::ffi::OsString {
        #[cfg(windows)]
        if let Some(raw) = &self.raw_name {
            return std::os::windows::ffi::OsStringExt::from_wide(raw);
        }
        (*self.name).into()
    }

    pub fn facts(&self) -> Facts {
        Facts {
            size: self.size,
            modified: self.modified,
            is_dir: self.is_dir(),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.attributes & ATTR_DIRECTORY != 0
    }

    pub fn is_hidden(&self) -> bool {
        self.attributes & ATTR_HIDDEN != 0
    }

    /// El contenido esta solo en la nube: leerlo provocaria una descarga.
    pub fn is_cloud_only(&self) -> bool {
        self.attributes & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) != 0
    }

    /// Extension sin punto, tal como esta escrita. Vacia en carpetas y en nombres como `.gitignore`.
    pub fn extension(&self) -> &str {
        if self.is_dir() {
            return "";
        }
        match self.name.rfind('.') {
            Some(dot) if dot > 0 => &self.name[dot + 1..],
            _ => "",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, attributes: u32) -> Entry {
        Entry::from_utf16(&name.encode_utf16().collect::<Vec<_>>(), 0, 0, attributes)
    }

    #[test]
    fn extension_ignores_folders_and_dotfiles() {
        assert_eq!(entry("foto.PNG", 0).extension(), "PNG");
        assert_eq!(entry("a.tar.gz", 0).extension(), "gz");
        assert_eq!(entry(".gitignore", 0).extension(), "");
        assert_eq!(entry("sin", 0).extension(), "");
        assert_eq!(entry("v1.2", ATTR_DIRECTORY).extension(), "");
    }

    #[test]
    fn links_are_not_cloud_files() {
        let with = |tag| entry("x", ATTR_REPARSE_POINT).with_reparse_tag(tag);
        assert!(with(0xA000_000C).is_link() && with(0xA000_0003).is_link());
        assert!(!with(0x9000_001A).is_link());
        assert!(!entry("x", 0).with_reparse_tag(0xA000_000C).is_link());
    }

    #[test]
    fn invalid_unicode_keeps_exact_name() {
        let raw = [b'a' as u16, 0xD800, b'b' as u16];
        let e = Entry::from_utf16(&raw, 0, 0, 0);
        assert_eq!(e.raw_name.as_deref(), Some(&raw[..]));
        assert!(entry("ñandú", 0).raw_name.is_none());
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            assert!(e.os_name().encode_wide().eq(raw));
        }
    }
}
