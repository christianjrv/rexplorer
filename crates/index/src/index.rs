//! El indice en memoria de un disco.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use rayon::prelude::*;
use rx_core::{Facts, Query, fold};

use crate::record::{Name, Record};

pub const ROOT: u32 = 5;
const NONE: u32 = u32::MAX;
/// Los primeros registros son archivos internos de NTFS.
const FIRST_USER: u32 = 24;
/// Carpeta interna `$Extend`.
const EXTEND: u32 = 11;
const HIDDEN: u32 = 0x2;
const DIRECTORY: u32 = 0x10;
/// Tope por si una union corrupta formara un ciclo.
const MAX_DEPTH: usize = 1024;

/// Un nombre. Sin huecos: se guarda en disco tal cual.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub record: u32,
    pub parent: u32,
    /// Otro nombre del mismo archivo.
    next: u32,
    name_at: u32,
    key_at: u32,
    pub attributes: u32,
    name_length: u16,
    key_length: u16,
    _reserved: u32,
    pub size: u64,
    pub modified: u64,
}

impl Node {
    fn is_dead(&self) -> bool {
        self.name_length == 0
    }

    fn is_dir(&self) -> bool {
        self.attributes & DIRECTORY != 0
    }
}

#[derive(Default)]
pub struct Index {
    pub(crate) nodes: Vec<Node>,
    /// Nombres y claves de comparacion, seguidos.
    pub(crate) text: Vec<u8>,
    /// Primer nodo de cada registro.
    pub(crate) by_record: Vec<u32>,
    dead: usize,
}

pub struct Found {
    /// Los mejores, ordenados.
    pub nodes: Vec<Node>,
    pub total: usize,
}

impl Index {
    /// Reconstruye el indice guardado. `None` si no es coherente.
    pub(crate) fn from_parts(mut nodes: Vec<Node>, text: Vec<u8>) -> Option<Self> {
        let fits = |at: u32, length: u16| {
            text.get(at as usize..at as usize + length as usize)
                .is_some()
        };
        let valid = nodes.par_iter().all(|n| {
            fits(n.name_at, n.name_length)
                && fits(n.key_at, n.key_length)
                && (n.key_length == 0
                    || str::from_utf8(slice(&text, n.key_at, n.key_length)).is_ok())
        });
        if !valid || nodes.len() >= NONE as usize {
            return None;
        }
        nodes.retain(|n| !n.is_dead());
        let mut index = Self {
            nodes,
            text,
            ..Default::default()
        };
        index.link_records();
        Some(index)
    }

    fn link_records(&mut self) {
        let highest = self.nodes.par_iter().map(|n| n.record).max();
        // Un registro absurdo no debe reservar gigas de memoria.
        let size = highest.map_or(0, |n| n as usize + 1);
        self.by_record = vec![NONE; size];
        for (at, node) in self.nodes.iter_mut().enumerate() {
            let first = &mut self.by_record[node.record as usize];
            node.next = std::mem::replace(first, at as u32);
        }
        self.dead = 0;
    }

    pub fn len(&self) -> usize {
        self.nodes.len() - self.dead
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn name(&self, node: &Node) -> &[u8] {
        slice(&self.text, node.name_at, node.name_length)
    }

    fn key(&self, node: &Node) -> &str {
        // Las claves vienen de `fold`, y las leidas del disco se comprueban al cargarlas.
        str::from_utf8(slice(&self.text, node.key_at, node.key_length)).unwrap_or_default()
    }

    fn first(&self, record: u32) -> Option<&Node> {
        let at = *self.by_record.get(record as usize)?;
        self.nodes.get(at as usize)
    }

    fn chain(&self, record: u32) -> impl Iterator<Item = usize> + '_ {
        let mut at = self.by_record.get(record as usize).copied().unwrap_or(NONE);
        std::iter::from_fn(move || {
            let current = at as usize;
            at = self.nodes.get(current)?.next;
            Some(current)
        })
    }

    /// Añade los nombres de un registro que no estaba.
    pub fn insert(&mut self, record: u32, data: &Record) {
        if record < FIRST_USER && record != ROOT {
            return;
        }
        for name in data.names.iter().filter(|n| n.parent != EXTEND) {
            self.add(record, name, data);
        }
    }

    fn add(&mut self, record: u32, name: &Name, data: &Record) {
        let name_at = self.text.len();
        let key = fold(&String::from_utf8_lossy(&name.text));
        // Los limites de `u32` equivalen a miles de millones de archivos.
        if name.text.is_empty() || name_at + name.text.len() + key.len() > u32::MAX as usize {
            return;
        }
        self.text.extend(&name.text);
        let key_at = if key.as_bytes() == name.text {
            name_at
        } else {
            self.text.extend(key.as_bytes());
            name_at + name.text.len()
        };
        if self.by_record.len() <= record as usize {
            self.by_record.resize(record as usize + 1, NONE);
        }
        let at = self.nodes.len() as u32;
        let next = std::mem::replace(&mut self.by_record[record as usize], at);
        self.nodes.push(Node {
            record,
            parent: name.parent,
            next,
            name_at: name_at as u32,
            key_at: key_at as u32,
            attributes: data.attributes,
            name_length: name.text.len() as u16,
            key_length: key.len() as u16,
            _reserved: 0,
            size: data.size.unwrap_or(0),
            modified: data.modified,
        });
    }

    /// Deja un registro como esta ahora en el disco. `None` si se borro.
    pub fn update(&mut self, record: u32, data: Option<&Record>) {
        let old: Vec<usize> = self.chain(record).collect();
        if let Some(data) = data {
            // Lo habitual es que cambie el contenido y no el nombre.
            let same = old.len() == data.names.len()
                && old.iter().all(|&at| {
                    let node = &self.nodes[at];
                    let mut names = data.names.iter();
                    names.any(|n| n.parent == node.parent && n.text == self.name(node))
                });
            if same {
                for at in old {
                    let node = &mut self.nodes[at];
                    node.size = data.size.unwrap_or(node.size);
                    (node.modified, node.attributes) = (data.modified, data.attributes);
                }
                return;
            }
        }
        for &at in &old {
            let node = &mut self.nodes[at];
            (node.name_length, node.key_length) = (0, 0);
        }
        self.dead += old.len();
        if let Some(first) = self.by_record.get_mut(record as usize) {
            *first = NONE;
        }
        if let Some(data) = data {
            self.insert(record, data);
        }
        if self.dead > 20_000 && self.dead > self.nodes.len() / 4 {
            self.compact();
        }
    }

    fn compact(&mut self) {
        let mut text = Vec::with_capacity(self.text.len());
        let mut nodes = std::mem::take(&mut self.nodes);
        nodes.retain(|n| !n.is_dead());
        for node in &mut nodes {
            let same = node.name_at == node.key_at;
            let at = text.len() as u32;
            text.extend(slice(&self.text, node.name_at, node.name_length));
            let key_at = if same { at } else { text.len() as u32 };
            if !same {
                text.extend(slice(&self.text, node.key_at, node.key_length));
            }
            (node.name_at, node.key_at) = (at, key_at);
        }
        (self.nodes, self.text) = (nodes, text);
        self.link_records();
    }

    /// Nombre exacto y ruta de su carpeta, relativa a la raiz del disco.
    pub fn locate(&self, node: &Node) -> Option<(&OsStr, PathBuf)> {
        let mut parts = Vec::new();
        let mut parent = node.parent;
        while parent != ROOT {
            let folder = self.first(parent)?;
            parts.push(os(self.name(folder)));
            parent = folder.parent;
            if parts.len() > MAX_DEPTH {
                return None;
            }
        }
        Some((os(self.name(node)), parts.into_iter().rev().collect()))
    }

    /// Registro de una carpeta, dada su ruta relativa a la raiz.
    pub fn find_folder(&self, path: &[&str]) -> Option<u32> {
        let Some((last, above)) = path.split_last() else {
            return Some(ROOT);
        };
        let key = fold(last);
        let equal =
            |a: &[u8], b: &str| String::from_utf8_lossy(a).to_lowercase() == b.to_lowercase();
        let found = self.nodes.par_iter().find_any(|node| {
            if !node.is_dir()
                || node.attributes & crate::record::LINK != 0
                || self.key(node) != key
                || !equal(self.name(node), last)
            {
                return false;
            }
            let mut parent = node.parent;
            for part in above.iter().rev() {
                match self.first(parent) {
                    Some(folder) if equal(self.name(folder), part) => parent = folder.parent,
                    _ => return false,
                }
            }
            parent == ROOT
        });
        found.map(|n| n.record)
    }

    /// Busca bajo la carpeta `scope`. Sin `hidden`, omite lo oculto y lo que cuelga de ello.
    pub fn search(&self, query: &Query, scope: u32, hidden: bool, limit: usize) -> Found {
        type Hit = (u8, bool, u16, u32);
        // Por cada carpeta: 0 sin mirar, 1 dentro, 2 fuera. Evita recorrer mil veces la misma.
        let known: Vec<AtomicU8> = if scope == ROOT && hidden {
            Vec::new()
        } else {
            (0..self.by_record.len())
                .map(|_| AtomicU8::new(0))
                .collect()
        };
        let trim = |hits: &mut Vec<Hit>, limit: usize| {
            if hits.len() > limit && limit > 0 {
                hits.select_nth_unstable(limit - 1);
            }
            hits.truncate(limit);
        };
        let (mut hits, total) = self
            .nodes
            .par_iter()
            .enumerate()
            .with_min_len(16 * 1024)
            .fold(
                || (Vec::<Hit>::new(), 0usize),
                |(mut hits, mut total), (at, node)| {
                    let key = self.key(node);
                    let facts = Facts {
                        size: node.size,
                        modified: node.modified,
                        is_dir: node.is_dir(),
                    };
                    if !node.is_dead()
                        && node.record != ROOT
                        && query.matches(key, facts)
                        && (hidden || node.attributes & HIDDEN == 0)
                        && self.is_inside(node.parent, scope, hidden, &known)
                    {
                        total += 1;
                        let rank = query.rank(key);
                        hits.push((rank, !node.is_dir(), node.key_length, at as u32));
                        if hits.len() >= limit.saturating_mul(2).max(1024) {
                            trim(&mut hits, limit);
                        }
                    }
                    (hits, total)
                },
            )
            .reduce(
                || (Vec::new(), 0),
                |(mut a, n), (b, m)| {
                    a.extend(b);
                    trim(&mut a, limit);
                    (a, n + m)
                },
            );
        trim(&mut hits, limit);
        hits.par_sort_unstable();
        Found {
            nodes: hits.iter().map(|h| self.nodes[h.3 as usize]).collect(),
            total,
        }
    }

    fn is_inside(&self, folder: u32, scope: u32, hidden: bool, known: &[AtomicU8]) -> bool {
        const INSIDE: u8 = 1;
        const OUTSIDE: u8 = 2;
        if known.is_empty() {
            return true;
        }
        let mut answer = OUTSIDE;
        let mut visited = 0;
        let mut at = folder;
        for _ in 0..MAX_DEPTH {
            if at == scope {
                answer = INSIDE;
                break;
            }
            let Some(state) = known.get(at as usize) else {
                break;
            };
            match state.load(Relaxed) {
                0 => {}
                state => {
                    answer = state;
                    break;
                }
            }
            let Some(node) = self.first(at) else { break };
            if at == ROOT || !hidden && node.attributes & HIDDEN != 0 {
                break;
            }
            visited += 1;
            at = node.parent;
        }
        // Lo aprendido vale para todas las carpetas del camino.
        let mut at = folder;
        for _ in 0..visited {
            known[at as usize].store(answer, Relaxed);
            let Some(node) = self.first(at) else { break };
            at = node.parent;
        }
        answer == INSIDE
    }
}

fn slice(text: &[u8], at: u32, length: u16) -> &[u8] {
    &text[at as usize..at as usize + length as usize]
}

fn os(name: &[u8]) -> &OsStr {
    // SAFETY: los nombres salen de `OsStr::as_encoded_bytes`. Los leidos del disco vienen de un
    // archivo que solo pueden escribir los administradores y se guardaron con este programa.
    unsafe { OsStr::from_encoded_bytes_unchecked(name) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rx_core::Clock;

    pub fn record(parent: u32, name: &str, attributes: u32) -> Record {
        Record {
            names: vec![Name {
                parent,
                text: name.as_bytes().to_vec(),
            }],
            size: Some(10),
            attributes,
            ..Default::default()
        }
    }

    pub fn sample() -> Index {
        let mut index = Index::default();
        for (number, parent, name, attributes) in [
            (5, 5, ".", 0x16),
            (9, 5, "$Secure", 6),
            (30, 5, "Fotos", 0x10),
            (31, 30, "Árbol.PNG", 0),
            (32, 30, "2026", 0x10),
            (33, 32, "arbolito.png", 0),
            (34, 5, "oculta", 0x12),
            (35, 34, "arbol secreto.txt", 0),
            (36, 5, "Otros", 0x10),
            (37, 36, "Fotos", 0x10),
            (38, 37, "un arbol.txt", 0),
        ] {
            index.insert(number, &record(parent, name, attributes));
        }
        index
    }

    fn find(index: &Index, text: &str, scope: u32, hidden: bool) -> Vec<String> {
        let query = Query::parse(text, Clock { now: 0, offset: 0 });
        let found = index.search(&query, scope, hidden, 100);
        assert_eq!(found.total, found.nodes.len());
        let paths = found.nodes.iter().map(|n| {
            let (name, folder) = index.locate(n).unwrap();
            folder.join(name).display().to_string()
        });
        paths.collect()
    }

    #[test]
    fn searches_by_scope_and_visibility() {
        let index = sample();
        assert_eq!(
            find(&index, "arbol", ROOT, false),
            [
                r"Fotos\Árbol.PNG",
                r"Fotos\2026\arbolito.png",
                r"Otros\Fotos\un arbol.txt"
            ]
        );
        assert_eq!(find(&index, "arbol", ROOT, true).len(), 4);
        assert_eq!(find(&index, "arbol", 30, false).len(), 2);
        // Dentro de una carpeta oculta abierta a proposito si se busca.
        assert_eq!(
            find(&index, "arbol", 34, false),
            [r"oculta\arbol secreto.txt"]
        );
        assert!(find(&index, "secure", ROOT, true).is_empty());
    }

    #[test]
    fn finds_folders_by_path() {
        let index = sample();
        assert_eq!(index.find_folder(&[]), Some(ROOT));
        assert_eq!(index.find_folder(&["fotos"]), Some(30));
        assert_eq!(index.find_folder(&["Otros", "FOTOS"]), Some(37));
        assert_eq!(index.find_folder(&["Fotos", "arbol.png"]), None);
        assert_eq!(index.find_folder(&["Nada", "Fotos"]), None);
    }

    #[test]
    fn follows_changes() {
        let mut index = sample();
        // Renombrar una carpeta cambia las rutas de todo lo que contiene.
        index.update(30, Some(&record(36, "Imágenes", 0x10)));
        assert_eq!(
            find(&index, "arbolito", ROOT, false),
            [r"Otros\Imágenes\2026\arbolito.png"]
        );
        // Mismo nombre, otro tamaño.
        let mut grown = record(32, "arbolito.png", 0);
        grown.size = Some(999);
        index.update(33, Some(&grown));
        assert_eq!(find(&index, "tamaño:900b", ROOT, false).len(), 1);
        index.update(33, None);
        assert!(find(&index, "arbolito", ROOT, false).is_empty());
        assert_eq!(index.len(), 9);
        // Enlace fisico: dos nombres, y luego uno.
        let mut both = record(36, "uno.txt", 0);
        both.names.extend(record(30, "dos.txt", 0).names);
        index.update(50, Some(&both));
        assert_eq!(find(&index, "ext:txt uno", ROOT, false).len(), 1);
        assert_eq!(find(&index, "ext:txt dos", ROOT, false).len(), 1);
        index.update(50, Some(&record(36, "uno.txt", 0)));
        assert!(find(&index, "ext:txt dos", ROOT, false).is_empty());
    }

    #[test]
    fn compacts_without_losing_anything() {
        let mut index = sample();
        for i in 0..60_000u32 {
            index.update(100, Some(&record(30, &format!("Temporal {i}"), 0)));
        }
        assert!(index.nodes.len() < 45_000, "{}", index.nodes.len());
        assert_eq!(
            find(&index, "temporal", ROOT, false),
            [r"Fotos\Temporal 59999"]
        );
        assert_eq!(find(&index, "arbol", ROOT, true).len(), 4);
    }

    #[test]
    fn survives_loops_and_orphans() {
        let mut index = sample();
        index.update(30, Some(&record(32, "bucle", 0x10)));
        index.insert(70, &record(12345, "huerfano", 0));
        assert!(find(&index, "arbolito", ROOT, false).is_empty());
        assert!(find(&index, "huerfano", ROOT, false).is_empty());
        let query = Query::parse("huerfano", Clock { now: 0, offset: 0 });
        let found = index.search(&query, ROOT, true, 10);
        assert!(index.locate(&found.nodes[0]).is_none());
    }

    #[test]
    fn limit_keeps_the_best() {
        let mut index = sample();
        for i in 0..5000 {
            index.insert(1000 + i, &record(30, &format!("x foto {i}"), 0));
        }
        let query = Query::parse("foto", Clock { now: 0, offset: 0 });
        let found = index.search(&query, ROOT, false, 3);
        assert_eq!((found.nodes.len(), found.total), (3, 5002));
        assert_eq!(index.locate(&found.nodes[0]).unwrap().0, "Fotos");
    }
}
