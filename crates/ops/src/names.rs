use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::sys;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    Character(char),
    Ending,
    Reserved,
    TooLong,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("El nombre no puede estar vacío"),
            Self::Character(c) if c.is_control() => {
                f.write_str("El nombre contiene un carácter no permitido")
            }
            Self::Character(c) => write!(f, "El nombre no puede contener {c}"),
            Self::Ending => f.write_str("El nombre no puede terminar en punto ni en espacio"),
            Self::Reserved => f.write_str("Windows reserva ese nombre"),
            Self::TooLong => f.write_str("El nombre es demasiado largo"),
        }
    }
}

/// Comprueba un nombre escrito por el usuario. Con rutas `\\?\` Windows aceptaria nombres que
/// despues casi ningun programa puede abrir.
pub fn check_name(name: &str) -> Result<(), NameError> {
    if name.trim().is_empty() {
        return Err(NameError::Empty);
    }
    if let Some(c) = name
        .chars()
        .find(|c| c.is_control() || r#"<>:"/\|?*"#.contains(*c))
    {
        return Err(NameError::Character(c));
    }
    if name.ends_with(['.', ' ']) {
        return Err(NameError::Ending);
    }
    if name.encode_utf16().count() > 255 {
        return Err(NameError::TooLong);
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            let mut chars = n.chars();
            matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
        })
    };
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
    {
        return Err(NameError::Reserved);
    }
    Ok(())
}

/// Primera variante libre de `path`: `a (2).txt`… Con `copy`, `a - copia.txt`, `a - copia (2).txt`…
pub fn unique(path: &Path, copy: bool) -> PathBuf {
    if !copy && !sys::exists(path) {
        return path.to_path_buf();
    }
    let is_dir = sys::is_real_dir(path);
    let (stem, extension) = match (path.file_stem(), path.extension()) {
        (Some(stem), Some(extension)) if !is_dir => (stem, Some(extension)),
        _ => (path.file_name().unwrap_or_default(), None),
    };
    let candidate = |suffix: &str| {
        let mut name = OsString::from(stem);
        name.push(suffix);
        if let Some(extension) = extension {
            name.push(".");
            name.push(extension);
        }
        path.with_file_name(name)
    };
    if copy {
        let first = candidate(" - copia");
        if !sys::exists(&first) {
            return first;
        }
    }
    let middle = if copy { " - copia" } else { "" };
    (2..)
        .map(|n| candidate(&format!("{middle} ({n})")))
        .find(|p| !sys::exists(p))
        .expect("hay infinitos nombres")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn checks_names() {
        for good in [
            "a",
            "ñandú.txt",
            ".gitignore",
            "COM10",
            "consola.txt",
            "a.b.c",
            "COMA",
        ] {
            assert_eq!(check_name(good), Ok(()), "{good}");
        }
        for (bad, error) in [
            ("", NameError::Empty),
            ("  ", NameError::Empty),
            ("a/b", NameError::Character('/')),
            (r"..\x", NameError::Character('\\')),
            ("a:b", NameError::Character(':')),
            ("a\tb", NameError::Character('\t')),
            ("a.", NameError::Ending),
            ("..", NameError::Ending),
            ("nul", NameError::Reserved),
            ("NUL.txt", NameError::Reserved),
            ("com1.log", NameError::Reserved),
        ] {
            assert_eq!(check_name(bad), Err(error), "{bad}");
        }
        assert_eq!(check_name(&"x".repeat(256)), Err(NameError::TooLong));
    }

    #[test]
    fn finds_free_names() {
        let dir = TempDir::new("unicos");
        let file = dir.file("a.tar.gz", b"");
        assert_eq!(unique(&dir.0.join("libre"), false), dir.0.join("libre"));
        assert_eq!(unique(&file, false), dir.0.join("a.tar (2).gz"));
        assert_eq!(unique(&file, true), dir.0.join("a.tar - copia.gz"));
        dir.file("a.tar - copia.gz", b"");
        assert_eq!(unique(&file, true), dir.0.join("a.tar - copia (2).gz"));
        // En una carpeta, el punto no separa una extension.
        std::fs::create_dir(dir.0.join("v1.2")).unwrap();
        assert_eq!(unique(&dir.0.join("v1.2"), false), dir.0.join("v1.2 (2)"));
    }
}
