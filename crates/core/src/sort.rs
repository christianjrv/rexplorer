use std::cmp::Ordering;

use crate::Entry;
use rayon::slice::ParallelSliceMut;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortBy {
    Name,
    Modified,
    Kind,
    Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Ascending,
    Descending,
}

/// Normaliza para comparar: minusculas y sin acentos. La `ñ` va despues de toda `n`, como en español.
pub fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len() + 4);
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => out.push('a'),
            'é' | 'è' | 'ë' | 'ê' => out.push('e'),
            'í' | 'ì' | 'ï' | 'î' => out.push('i'),
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => out.push('o'),
            'ú' | 'ù' | 'ü' | 'û' => out.push('u'),
            'ç' => out.push('c'),
            'ñ' => out.push_str("n\u{303}"),
            // Marcas combinantes: nombres descompuestos (macOS). Se conserva la tilde de la ñ.
            '\u{303}' if out.ends_with('n') => out.push(c),
            '\u{300}'..='\u{36F}' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Orden natural: `foto2` antes que `foto10`. Espera textos ya normalizados con [`fold`].
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (run_a, run_b) = (digit_run(&a[i..]), digit_run(&b[j..]));
            let (num_a, num_b) = (trim_zeros(run_a), trim_zeros(run_b));
            // Sin convertir a entero: los nombres pueden tener numeros larguisimos.
            let order = num_a.len().cmp(&num_b.len()).then_with(|| num_a.cmp(num_b));
            if order != Ordering::Equal {
                return order;
            }
            i += run_a.len();
            j += run_b.len();
        } else if a[i] == b[j] {
            i += 1;
            j += 1;
        } else {
            return a[i].cmp(&b[j]);
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn digit_run(s: &[u8]) -> &[u8] {
    let end = s
        .iter()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(s.len());
    &s[..end]
}

fn trim_zeros(s: &[u8]) -> &[u8] {
    let start = s.iter().position(|&c| c != b'0').unwrap_or(s.len());
    &s[start..]
}

/// Ordena con las carpetas siempre primero, en ambas direcciones.
pub fn sort_entries(entries: &mut [Entry], by: SortBy, direction: Direction) {
    entries.par_sort_unstable_by(|a, b| {
        b.is_dir().cmp(&a.is_dir()).then_with(|| {
            let names = || natural_cmp(&a.key, &b.key).then_with(|| a.name.cmp(&b.name));
            let order = match by {
                SortBy::Name => names(),
                SortBy::Modified => a.modified.cmp(&b.modified).then_with(names),
                SortBy::Size => a.size.cmp(&b.size).then_with(names),
                SortBy::Kind => fold(a.extension())
                    .cmp(&fold(b.extension()))
                    .then_with(names),
            };
            match direction {
                Direction::Ascending => order,
                Direction::Descending => order.reverse(),
            }
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64, dir: bool) -> Entry {
        let raw: Vec<u16> = name.encode_utf16().collect();
        Entry::from_utf16(&raw, size, 0, if dir { 0x10 } else { 0 })
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut entries: Vec<_> = names.iter().map(|n| entry(n, 0, false)).collect();
        sort_entries(&mut entries, SortBy::Name, Direction::Ascending);
        entries.iter().map(|e| e.name.to_string()).collect()
    }

    #[test]
    fn numbers_sort_by_value() {
        assert_eq!(
            sorted(&["foto10", "foto2", "Foto1"]),
            ["Foto1", "foto2", "foto10"]
        );
        let long = "9".repeat(60);
        assert_eq!(natural_cmp(&long, "1"), Ordering::Greater);
        assert_eq!(natural_cmp("a007b", "a7c"), Ordering::Less);
    }

    #[test]
    fn spanish_accents_and_enie() {
        assert_eq!(
            sorted(&["ñu", "nube", "oso", "nz", "árbol", "azul", "abeja"]),
            ["abeja", "árbol", "azul", "nube", "nz", "ñu", "oso"]
        );
        assert_eq!(fold("n\u{303}u"), fold("ñu"));
        assert_eq!(fold("a\u{301}rbol"), "arbol");
    }

    #[test]
    fn folders_first_in_both_directions() {
        let base = [
            entry("b", 5, false),
            entry("z", 0, true),
            entry("a", 9, false),
        ];
        for (direction, expected) in [
            (Direction::Ascending, ["z", "b", "a"]),
            (Direction::Descending, ["z", "a", "b"]),
        ] {
            let mut entries = base.to_vec();
            sort_entries(&mut entries, SortBy::Size, direction);
            assert_eq!(
                entries.iter().map(|e| &*e.name).collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn order_is_total_when_names_fold_equal() {
        assert_eq!(sorted(&["a1", "A1", "a01", "á1"]).len(), 4);
        let one = sorted(&["a1", "A1", "á1"]);
        let two = sorted(&["á1", "a1", "A1"]);
        assert_eq!(one, two);
    }
}
