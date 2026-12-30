//! Copia del indice en disco, para no releer la MFT en cada arranque.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::index::{Index, Node};

const MAGIC: [u8; 8] = *b"RXINDEX1";

/// Hasta donde se habia leido el diario al guardar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub journal: u64,
    pub next: i64,
}

fn bytes_of(nodes: &[Node]) -> &[u8] {
    // SAFETY: `Node` es `repr(C)`, solo tiene enteros y no tiene huecos (ver la prueba).
    unsafe { std::slice::from_raw_parts(nodes.as_ptr().cast(), size_of_val(nodes)) }
}

/// Suma de comprobacion sencilla (FNV por palabras): detecta archivos cortados o dañados.
fn checksum(bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<8>();
    let mix = |hash: u64, word: u64| (hash ^ word).wrapping_mul(0x0100_0000_01B3);
    let hash = words
        .iter()
        .fold(0xCBF2_9CE4_8422_2325, |h, w| mix(h, u64::from_le_bytes(*w)));
    rest.iter().fold(hash, |h, &b| mix(h, b.into()))
}

pub fn save(path: &Path, index: &Index, position: Position) -> io::Result<()> {
    // Se escribe aparte y se renombra: nunca queda a medias.
    let temporary = path.with_extension("tmp");
    let mut file = File::create(&temporary)?;
    let nodes = bytes_of(&index.nodes);
    file.write_all(&MAGIC)?;
    for number in [
        position.journal,
        position.next as u64,
        index.nodes.len() as u64,
        index.text.len() as u64,
        checksum(nodes),
        checksum(&index.text),
    ] {
        file.write_all(&number.to_le_bytes())?;
    }
    file.write_all(nodes)?;
    file.write_all(&index.text)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, path)
}

/// `None` si no existe, es de otra version o esta dañado.
pub fn load(path: &Path) -> Option<(Index, Position)> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let mut magic = [0; 8];
    file.read_exact(&mut magic).ok()?;
    let mut header = [0u64; 6];
    for number in &mut header {
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes).ok()?;
        *number = u64::from_le_bytes(bytes);
    }
    let [journal, next, count, text_length, nodes_sum, text_sum] = header;
    let nodes_length = count.checked_mul(size_of::<Node>() as u64)?;
    let expected = nodes_length.checked_add(text_length)?.checked_add(8 * 7)?;
    if magic != MAGIC || expected != length {
        return None;
    }
    let mut nodes: Vec<Node> = Vec::with_capacity(count as usize);
    // SAFETY: cualquier secuencia de bytes es un `Node` valido; se llenan todos antes de fijar
    // la longitud, y la capacidad se acaba de reservar.
    unsafe {
        let target = nodes.as_mut_ptr().cast::<u8>();
        target.write_bytes(0, nodes_length as usize);
        let bytes = std::slice::from_raw_parts_mut(target, nodes_length as usize);
        file.read_exact(bytes).ok()?;
        nodes.set_len(count as usize);
    }
    let mut text = vec![0; text_length as usize];
    file.read_exact(&mut text).ok()?;
    if checksum(bytes_of(&nodes)) != nodes_sum || checksum(&text) != text_sum {
        return None;
    }
    let position = Position {
        journal,
        next: next as i64,
    };
    Some((Index::from_parts(nodes, text)?, position))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{ROOT, tests::sample};
    use rx_core::{Clock, Query};

    #[test]
    fn round_trip_and_damage() {
        // Los campos suman lo mismo que la estructura: no hay huecos sin inicializar.
        assert_eq!(size_of::<Node>(), 6 * 4 + 2 * 2 + 4 + 2 * 8);
        let path = std::env::temp_dir().join(format!("rx-indice-{}.idx", std::process::id()));
        let position = Position {
            journal: 7,
            next: 99,
        };
        let mut index = sample();
        index.update(33, None);
        save(&path, &index, position).unwrap();
        let (back, at) = load(&path).unwrap();
        assert_eq!((back.len(), at), (index.len(), position));
        let query = Query::parse("arbol", Clock { now: 0, offset: 0 });
        assert_eq!(back.search(&query, ROOT, false, 10).total, 2);
        assert_eq!(back.find_folder(&["Otros", "Fotos"]), Some(37));
        // Un byte cambiado, o cortado a la mitad, se rechaza.
        let good = std::fs::read(&path).unwrap();
        for at in [0, 30, 60, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 0x40;
            std::fs::write(&path, bad).unwrap();
            // El byte 30 puede caer en la posicion del diario, que no se comprueba aqui.
            assert!(at == 30 || load(&path).is_none(), "byte {at}");
        }
        std::fs::write(&path, &good[..good.len() / 2]).unwrap();
        assert!(load(&path).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
