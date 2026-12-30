//! Lectura de registros de la MFT de NTFS.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const REPARSE_POINT: u32 = 0xC0;
const END: u32 = 0xFFFF_FFFF;
const DIRECTORY: u32 = 0x10;
/// Bit que Windows no usa: marca los enlaces simbolicos y las uniones.
pub const LINK: u32 = 0x8000_0000;

/// Numero de registro, sin la secuencia de los 16 bits altos.
pub fn record_number(reference: u64) -> u32 {
    (reference & 0xFFFF_FFFF_FFFF) as u32
}

#[derive(Clone, Debug, PartialEq)]
pub struct Name {
    pub parent: u32,
    /// Codificacion propia de `OsStr`: admite nombres que no son Unicode valido.
    pub text: Vec<u8>,
}

/// Lo que nos interesa de un registro.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// 0 en los registros base; si no, el registro al que este amplia.
    pub base: u32,
    /// Varios si tiene enlaces fisicos.
    pub names: Vec<Name>,
    pub size: Option<u64>,
    pub modified: u64,
    pub attributes: u32,
    /// Registros que continuan este.
    pub more: Vec<u32>,
    /// La lista de continuaciones no cabe en el registro y esta en otra parte del disco.
    pub list_elsewhere: Option<Vec<Run>>,
}

/// Tramo contiguo de un archivo, en clusteres. Sin `start`, es un hueco.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Run {
    pub start: Option<u64>,
    pub length: u64,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// Deshace la proteccion contra escrituras a medias: los dos ultimos bytes de cada sector se
/// guardan aparte. `false` si el registro no esta protegido o quedo a medio escribir.
pub fn restore_sectors(record: &mut [u8]) -> bool {
    const SECTOR: usize = 512;
    let header = (|| {
        let at = u16_at(record, 4)? as usize;
        let count = u16_at(record, 6)? as usize;
        let saved = record.get(at..at + count * 2)?.to_vec();
        Some(saved)
    })();
    let Some(saved) = header else { return false };
    let (Some(mark), true) = (saved.get(..2), saved.len() / 2 == record.len() / SECTOR + 1) else {
        return false;
    };
    let tails = |i: usize| i * SECTOR + SECTOR - 2..i * SECTOR + SECTOR;
    let sectors = saved.len() / 2 - 1;
    if (0..sectors).any(|i| &record[tails(i)] != mark) {
        return false;
    }
    for i in 0..sectors {
        record[tails(i)].copy_from_slice(&saved[i * 2 + 2..i * 2 + 4]);
    }
    true
}

struct Attribute<'a> {
    kind: u32,
    named: bool,
    bytes: &'a [u8],
}

impl<'a> Attribute<'a> {
    /// Contenido, si esta en el propio registro.
    fn value(&self) -> Option<&'a [u8]> {
        if *self.bytes.get(8)? != 0 {
            return None;
        }
        let length = u32_at(self.bytes, 0x10)? as usize;
        let at = u16_at(self.bytes, 0x14)? as usize;
        self.bytes.get(at..at + length)
    }

    fn is_elsewhere(&self) -> bool {
        self.bytes.get(8).is_some_and(|&b| b != 0)
    }

    /// Primer cluster logico que describe este trozo.
    fn first_cluster(&self) -> Option<u64> {
        u64_at(self.bytes, 0x10)
    }

    fn runs(&self) -> Vec<Run> {
        u16_at(self.bytes, 0x20)
            .and_then(|at| self.bytes.get(at as usize..))
            .map(decode_runs)
            .unwrap_or_default()
    }
}

fn attributes(record: &[u8]) -> impl Iterator<Item = Attribute<'_>> {
    let mut at = u16_at(record, 0x14).map_or(usize::MAX, usize::from);
    std::iter::from_fn(move || {
        let kind = u32_at(record, at)?;
        if kind == END {
            return None;
        }
        let length = u32_at(record, at + 4)? as usize;
        if length < 0x18 {
            return None;
        }
        let bytes = record.get(at..at + length)?;
        at += length;
        Some(Attribute {
            kind,
            named: bytes[9] != 0,
            bytes,
        })
    })
}

fn decode_runs(mut bytes: &[u8]) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut position = 0i64;
    while let [header, rest @ ..] = bytes {
        let (length_size, offset_size) = ((header & 15) as usize, (header >> 4) as usize);
        if length_size == 0 || length_size > 8 || offset_size > 8 {
            break;
        }
        let Some((fields, next)) = rest.split_at_checked(length_size + offset_size) else {
            break;
        };
        let (length, offset) = fields.split_at(length_size);
        let mut buffer = [0; 8];
        buffer[..length_size].copy_from_slice(length);
        let length = u64::from_le_bytes(buffer);
        let start = offset.last().map(|&top| {
            // Con signo: es la distancia al tramo anterior.
            let mut buffer = [if top & 0x80 != 0 { 0xFF } else { 0 }; 8];
            buffer[..offset_size].copy_from_slice(offset);
            position = position.wrapping_add(i64::from_le_bytes(buffer));
            position as u64
        });
        runs.push(Run { start, length });
        bytes = next;
    }
    runs
}

/// Interpreta un registro ya restaurado. `None` si esta libre o no se entiende.
pub fn parse(record: &[u8]) -> Option<Record> {
    if record.get(..4)? != b"FILE" {
        return None;
    }
    let flags = u16_at(record, 0x16)?;
    if flags & 1 == 0 {
        return None;
    }
    let mut out = Record {
        base: record_number(u64_at(record, 0x20)?),
        ..Default::default()
    };
    for attribute in attributes(record) {
        match attribute.kind {
            STANDARD_INFORMATION => {
                if let Some(value) = attribute.value() {
                    out.modified = u64_at(value, 8)?;
                    out.attributes |= u32_at(value, 0x20)? & !LINK;
                }
            }
            FILE_NAME => out.names.extend(attribute.value().and_then(parse_name)),
            DATA if !attribute.named => {
                if let Some(value) = attribute.value() {
                    out.size = Some(value.len() as u64);
                } else if attribute.first_cluster() == Some(0) {
                    out.size = u64_at(attribute.bytes, 0x30);
                }
            }
            REPARSE_POINT => {
                const NAME_SURROGATE: u32 = 0x2000_0000;
                let tag = attribute.value().and_then(|v| u32_at(v, 0));
                if tag.is_some_and(|tag| tag & NAME_SURROGATE != 0) {
                    out.attributes |= LINK;
                }
            }
            ATTRIBUTE_LIST if attribute.is_elsewhere() => {
                out.list_elsewhere = Some(attribute.runs())
            }
            ATTRIBUTE_LIST => out.more = parse_list(attribute.value()?),
            _ => {}
        }
    }
    if flags & 2 != 0 {
        out.attributes |= DIRECTORY;
    }
    Some(out)
}

fn parse_name(value: &[u8]) -> Option<Name> {
    const DOS_ONLY: u8 = 2;
    let length = *value.get(0x40)? as usize;
    // El nombre corto 8.3 es un duplicado.
    if *value.get(0x41)? == DOS_ONLY {
        return None;
    }
    let text = value.get(0x42..0x42 + length * 2)?;
    let text: Vec<u16> = text
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    Some(Name {
        parent: record_number(u64_at(value, 0)?),
        text: OsString::from_wide(&text).into_encoded_bytes(),
    })
}

/// Registros que menciona una lista de atributos, sin repetir.
pub fn parse_list(mut list: &[u8]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    while let (Some(length), Some(reference)) = (u16_at(list, 4), u64_at(list, 0x10)) {
        out.push(record_number(reference));
        match list.get(length as usize..) {
            Some(rest) if length > 0 => list = rest,
            _ => break,
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Tramos de los datos de un registro, con el primer cluster logico que describen.
pub fn data_runs(record: &[u8]) -> Option<(u64, Vec<Run>)> {
    let data = attributes(record).find(|a| a.kind == DATA && !a.named && a.is_elsewhere())?;
    Some((data.first_cluster()?, data.runs()))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn attribute(kind: u32, named: bool, value: &[u8]) -> Vec<u8> {
        let length = (0x18 + value.len()).next_multiple_of(8);
        let mut out = vec![0; length];
        out[..4].copy_from_slice(&kind.to_le_bytes());
        out[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        out[9] = named.into();
        out[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        out[0x14] = 0x18;
        out[0x18..0x18 + value.len()].copy_from_slice(value);
        out
    }

    fn name(parent: u64, text: &str, space: u8) -> Vec<u8> {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut value = vec![0; 0x42];
        value[..8].copy_from_slice(&parent.to_le_bytes());
        value[0x40] = text.len() as u8;
        value[0x41] = space;
        value.extend(text.iter().flat_map(|c| c.to_le_bytes()));
        attribute(FILE_NAME, false, &value)
    }

    fn information(modified: u64, flags: u32) -> Vec<u8> {
        let mut value = vec![0; 0x30];
        value[8..16].copy_from_slice(&modified.to_le_bytes());
        value[0x20..0x24].copy_from_slice(&flags.to_le_bytes());
        attribute(STANDARD_INFORMATION, false, &value)
    }

    /// Registro de 1024 bytes tal como esta en el disco.
    fn on_disk(flags: u16, base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0u8; 1024];
        out[..4].copy_from_slice(b"FILE");
        out[4] = 0x30;
        out[6] = 3;
        out[0x14] = 0x38;
        out[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        out[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        let body: Vec<u8> = attributes.concat();
        out[0x38..0x38 + body.len()].copy_from_slice(&body);
        out[0x38 + body.len()..][..4].copy_from_slice(&END.to_le_bytes());
        // Proteccion: marca 0xABCD al final de cada sector.
        out[0x30..0x32].copy_from_slice(&[0xCD, 0xAB]);
        for (i, tail) in [510, 1022].into_iter().enumerate() {
            let real = [out[tail], out[tail + 1]];
            out[0x32 + i * 2..][..2].copy_from_slice(&real);
            out[tail..tail + 2].copy_from_slice(&[0xCD, 0xAB]);
        }
        out
    }

    #[test]
    fn reads_a_file_with_two_names() {
        const SEQUENCE: u64 = 7 << 48;
        // Un valor largo cruza el final del primer sector y comprueba la restauracion.
        let long = "ñ".repeat(200);
        let mut record = on_disk(
            1,
            0,
            &[
                information(1234, 0x22),
                name(SEQUENCE | 5, &long, 1),
                name(SEQUENCE | 5, "NOMBRE~1.TXT", 2),
                name(99, "otro nombre", 0),
                attribute(DATA, true, b"flujo alternativo"),
                attribute(DATA, false, b"hola"),
            ],
        );
        assert!(restore_sectors(&mut record));
        let parsed = parse(&record).unwrap();
        assert_eq!(parsed.names.len(), 2);
        assert_eq!(parsed.names[0].text, long.as_bytes());
        assert_eq!(parsed.names[0].parent, 5);
        assert_eq!(parsed.names[1].parent, 99);
        assert_eq!(parsed.size, Some(4));
        assert_eq!((parsed.modified, parsed.attributes), (1234, 0x22));
        // Ya restaurado, no se vuelve a tocar.
        assert!(!restore_sectors(&mut record));
    }

    #[test]
    fn detects_torn_free_and_broken_records() {
        let mut torn = on_disk(1, 0, &[]);
        torn[1022] = 0;
        assert!(!restore_sectors(&mut torn));
        let mut free = on_disk(0, 0, &[]);
        assert!(restore_sectors(&mut free));
        assert!(parse(&free).is_none());
        // Longitudes absurdas no deben hacer fallar al servicio.
        for at in 0..200 {
            for value in [0u8, 1, 0x7F, 0xFF] {
                let mut record = on_disk(1, 0, &[information(1, 0), name(5, "abc", 1)]);
                record[at] = value;
                restore_sectors(&mut record);
                let _ = parse(&record);
                let _ = data_runs(&record);
            }
        }
    }

    #[test]
    fn folders_links_and_continuations() {
        let mut link = on_disk(
            3,
            0,
            &[attribute(
                REPARSE_POINT,
                false,
                &0xA000_0003u32.to_le_bytes(),
            )],
        );
        restore_sectors(&mut link);
        assert_eq!(parse(&link).unwrap().attributes, DIRECTORY | LINK);
        let mut entry = [0u8; 0x20];
        entry[4] = 0x20;
        entry[0x10] = 42;
        let mut list = on_disk(1, 0, &[attribute(ATTRIBUTE_LIST, false, &entry.repeat(2))]);
        restore_sectors(&mut list);
        assert_eq!(parse(&list).unwrap().more, [42]);
        let mut extension = on_disk(1, 3 << 48 | 42, &[]);
        restore_sectors(&mut extension);
        assert_eq!(parse(&extension).unwrap().base, 42);
    }

    #[test]
    fn decodes_runs() {
        // 0x21: un byte de longitud y dos de posicion. El tercero retrocede; el segundo es hueco.
        let bytes = [0x21, 0x18, 0x34, 0x56, 0x01, 0x05, 0x11, 0x02, 0xF0, 0x00];
        let run = |start, length| Run { start, length };
        assert_eq!(
            decode_runs(&bytes),
            [run(Some(0x5634), 0x18), run(None, 5), run(Some(0x5624), 2)]
        );
        assert!(decode_runs(&[0x99, 1]).is_empty());
    }
}
