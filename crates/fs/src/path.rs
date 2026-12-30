use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};

/// Convierte una ruta absoluta en su forma `\\?\`, sin el limite de 260 caracteres.
/// Las relativas y las que ya son literales se devuelven igual.
pub fn extended(path: &Path) -> PathBuf {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return path.to_path_buf();
    };
    let head = match prefix.kind() {
        Prefix::Disk(_) if path.has_root() => r"\\?\",
        Prefix::UNC(..) => r"\\?\UNC\",
        _ => return path.to_path_buf(),
    };
    // `\\?\` desactiva la normalizacion de Windows, asi que se resuelve `..` y `/` antes.
    let Ok(absolute) = std::path::absolute(path) else {
        return path.to_path_buf();
    };
    let mut out = OsString::from(head);
    if head.ends_with(r"UNC\") {
        let text = absolute.as_os_str().to_string_lossy();
        out.push(text.trim_start_matches('\\'));
    } else {
        out.push(absolute.as_os_str());
    }
    PathBuf::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let cases = [
            (r"C:\a\b", r"\\?\C:\a\b"),
            ("C:/a/../b", r"\\?\C:\b"),
            (r"\\nas\fotos\x", r"\\?\UNC\nas\fotos\x"),
            (r"\\?\C:\a", r"\\?\C:\a"),
            (r"rel\a", r"rel\a"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                extended(Path::new(input)),
                PathBuf::from(expected),
                "{input}"
            );
        }
    }
}
