//! Lectura de un disco: MFT completa la primera vez y, despues, su diario de cambios.
//! Necesita permisos de administrador. Los datos del disco solo se leen.

use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;
use windows::Win32::Foundation::{
    ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL, FSCTL_GET_NTFS_FILE_RECORD,
    FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
    NTFS_VOLUME_DATA_BUFFER, READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0,
};

use crate::index::Index;
use crate::record::{self, Record, Run, record_number};
use crate::store::Position;

/// Lo leido directamente del disco puede ir por detras de lo que Windows tiene en memoria:
/// tras leer la MFT se repasan los cambios de los ultimos minutos.
const REPLAY: Duration = Duration::from_secs(5 * 60);
const CHUNK: usize = 4 * 1024 * 1024;

pub struct Volume {
    file: File,
    data: NTFS_VOLUME_DATA_BUFFER,
}

impl Volume {
    /// `drive` es como `C:`.
    pub fn open(drive: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
            .open(format!(r"\\.\{drive}"))?;
        let mut data = NTFS_VOLUME_DATA_BUFFER::default();
        // SAFETY: la respuesta es esta estructura de enteros.
        unsafe { control(&file, FSCTL_GET_NTFS_VOLUME_DATA, &(), as_bytes(&mut data)) }?;
        Ok(Self { file, data })
    }

    pub fn serial(&self) -> u64 {
        self.data.VolumeSerialNumber as u64
    }

    fn cluster(&self) -> u64 {
        self.data.BytesPerCluster.into()
    }

    fn record_size(&self) -> usize {
        self.data.BytesPerFileRecordSegment as usize
    }

    /// Estado del diario; lo activa si el disco no lo tenia.
    pub fn journal(&self) -> io::Result<USN_JOURNAL_DATA_V0> {
        let query = || {
            let mut journal = USN_JOURNAL_DATA_V0::default();
            // SAFETY: la respuesta es esta estructura de enteros.
            unsafe {
                control(
                    &self.file,
                    FSCTL_QUERY_USN_JOURNAL,
                    &(),
                    as_bytes(&mut journal),
                )
            }
            .map(|_| journal)
        };
        match query() {
            Err(e) if is(&e, ERROR_JOURNAL_NOT_ACTIVE.0) => {
                let settings = CREATE_USN_JOURNAL_DATA {
                    MaximumSize: 32 * 1024 * 1024,
                    AllocationDelta: 4 * 1024 * 1024,
                };
                // SAFETY: la entrada es la estructura que pide esta orden.
                unsafe { control(&self.file, FSCTL_CREATE_USN_JOURNAL, &settings, &mut []) }?;
                query()
            }
            other => other,
        }
    }

    /// Lee un registro concreto. `None` si ya no existe.
    fn record(&self, number: u32) -> io::Result<Option<Vec<u8>>> {
        const HEADER: usize = 12;
        let mut out = vec![0u8; HEADER + self.record_size() + 8];
        let input = i64::from(number);
        // SAFETY: entrada de 8 bytes; la salida es un bufer de bytes.
        let length = unsafe { control(&self.file, FSCTL_GET_NTFS_FILE_RECORD, &input, &mut out) }?;
        // Si esta libre, Windows devuelve el anterior que no lo este.
        let actual = u64::from_le_bytes(out[..8].try_into().unwrap());
        if record_number(actual) != number || length <= HEADER {
            return Ok(None);
        }
        out.truncate((HEADER + self.record_size()).min(length));
        out.drain(..HEADER);
        // Windows suele entregarlo ya restaurado, y entonces no hay nada que hacer.
        record::restore_sectors(&mut out);
        Ok(Some(out))
    }

    fn read_runs(&self, runs: &[Run], mut on_chunk: impl FnMut(&mut [u8])) -> io::Result<()> {
        let mut buffer = vec![0u8; CHUNK];
        for run in runs {
            let (mut at, mut left) = (
                run.start.unwrap_or(0) * self.cluster(),
                run.length * self.cluster(),
            );
            while left > 0 {
                let part = &mut buffer[..left.min(CHUNK as u64) as usize];
                match run.start {
                    Some(_) => read_exact_at(&self.file, part, at)?,
                    None => part.fill(0),
                }
                on_chunk(part);
                at += part.len() as u64;
                left -= part.len() as u64;
            }
        }
        Ok(())
    }

    /// Registros que continuan a uno muy fragmentado.
    fn continuations(&self, record: &Record) -> io::Result<Vec<u32>> {
        let Some(runs) = &record.list_elsewhere else {
            return Ok(record.more.clone());
        };
        let mut list = Vec::new();
        self.read_runs(runs, |chunk| list.extend_from_slice(chunk))?;
        Ok(record::parse_list(&list))
    }

    /// Un archivo tal como esta ahora, con sus continuaciones. `None` si ya no existe.
    fn current(&self, number: u32) -> io::Result<Option<Record>> {
        let Some(raw) = self.record(number)? else {
            return Ok(None);
        };
        let Some(mut data) = record::parse(&raw).filter(|r| r.base == 0) else {
            return Ok(None);
        };
        for more in self.continuations(&data)? {
            if more != number
                && let Some(extra) = self.record(more)?.as_deref().and_then(record::parse)
                && extra.base == number
            {
                merge(&mut data, extra);
            }
        }
        Ok(Some(data))
    }

    /// Donde esta la propia MFT.
    fn table_runs(&self) -> io::Result<Vec<Run>> {
        let missing = || io::Error::other("no se entiende la MFT de este disco");
        let raw = self.record(0)?.ok_or_else(missing)?;
        let data = record::parse(&raw).ok_or_else(missing)?;
        let mut parts: Vec<_> = record::data_runs(&raw).into_iter().collect();
        for more in self.continuations(&data)? {
            if more != 0 {
                parts.extend(self.record(more)?.as_deref().and_then(record::data_runs));
            }
        }
        parts.sort_by_key(|(first, _)| *first);
        Ok(parts.into_iter().flat_map(|(_, runs)| runs).collect())
    }

    /// Lee el disco entero.
    pub fn scan(&self) -> io::Result<(Index, Position)> {
        // Antes de empezar: lo que cambie mientras tanto se repasa despues.
        let journal = self.journal()?;
        let size = self.record_size();
        let mut index = Index::default();
        let mut extras: HashMap<u32, Vec<Record>> = HashMap::new();
        let mut fragmented: Vec<u32> = Vec::new();
        let mut first = 0u32;
        let mut left = self.data.MftValidDataLength as u64;
        self.read_runs(&self.table_runs()?, |chunk| {
            let length = (chunk.len() as u64).min(left) as usize;
            left -= length as u64;
            let records: Vec<(u32, Record)> = chunk[..length]
                .par_chunks_exact_mut(size)
                .enumerate()
                .filter_map(|(i, raw)| {
                    let whole = raw.starts_with(b"FILE") && record::restore_sectors(raw);
                    Some((first + i as u32, record::parse(raw).filter(|_| whole)?))
                })
                .collect();
            for (number, data) in records {
                if data.base != 0 {
                    extras.entry(data.base).or_default().push(data);
                } else if !data.more.is_empty() || data.list_elsewhere.is_some() {
                    fragmented.push(number);
                    extras.entry(number).or_default().insert(0, data);
                } else {
                    index.insert(number, &data);
                }
            }
            first += (length / size) as u32;
        })?;
        for number in fragmented {
            let mut parts = extras.remove(&number).unwrap_or_default();
            // El registro base se pudo leer despues que alguna de sus continuaciones.
            if let Some(at) = parts.iter().position(|p| p.base == 0) {
                let mut data = parts.swap_remove(at);
                parts.into_iter().for_each(|part| merge(&mut data, part));
                index.insert(number, &data);
            }
        }
        let since = SystemTime::now() - REPLAY;
        let mut position = Position {
            journal: journal.UsnJournalID,
            next: journal.FirstUsn,
        };
        self.catch_up(&mut index, &mut position, Some(since))?;
        Ok((index, position))
    }

    /// Aplica lo ocurrido desde `position`. `Ok(false)` si el diario ya no llega tan atras y
    /// hay que volver a leer el disco.
    pub fn catch_up(
        &self,
        index: &mut Index,
        position: &mut Position,
        since: Option<SystemTime>,
    ) -> io::Result<bool> {
        let Some(changed) = self.changes(position, since)? else {
            return Ok(false);
        };
        for number in changed {
            let data = self.current(number)?;
            index.update(number, data.as_ref());
        }
        Ok(true)
    }

    /// Archivos con cambios, sin repetir, avanzando `position`. Permite preparar los datos sin
    /// tener bloqueado el indice.
    pub fn changes(
        &self,
        position: &mut Position,
        since: Option<SystemTime>,
    ) -> io::Result<Option<BTreeSet<u32>>> {
        let journal = self.journal()?;
        if journal.UsnJournalID != position.journal || position.next < journal.FirstUsn {
            return Ok(None);
        }
        let since = since.map_or(0, filetime);
        let mut changed = BTreeSet::new();
        let mut buffer = vec![0u8; 256 * 1024];
        while position.next < journal.NextUsn {
            let input = READ_USN_JOURNAL_DATA_V0 {
                StartUsn: position.next,
                ReasonMask: u32::MAX,
                UsnJournalID: journal.UsnJournalID,
                ..Default::default()
            };
            // SAFETY: la entrada es la estructura que pide esta orden; la salida, bytes.
            let read = unsafe { control(&self.file, FSCTL_READ_USN_JOURNAL, &input, &mut buffer) };
            let length = match read {
                Ok(length) => length,
                Err(e)
                    if is(&e, ERROR_JOURNAL_ENTRY_DELETED.0)
                        || is(&e, ERROR_JOURNAL_DELETE_IN_PROGRESS.0) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            let Some((next, records)) = buffer[..length].split_first_chunk::<8>() else {
                break;
            };
            let next = i64::from_le_bytes(*next);
            if next <= position.next {
                break;
            }
            position.next = next;
            read_changes(records, since, &mut changed);
        }
        Ok(Some(changed))
    }

    /// Estado actual de varios archivos.
    pub fn read_all(&self, numbers: BTreeSet<u32>) -> io::Result<Vec<(u32, Option<Record>)>> {
        let read = |number| Ok((number, self.current(number)?));
        numbers.into_iter().map(read).collect()
    }
}

/// Recorre registros `USN_RECORD_V2`.
fn read_changes(mut records: &[u8], since: i64, changed: &mut BTreeSet<u32>) {
    while let Some(header) = records.first_chunk::<40>() {
        let length = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let version = u16::from_le_bytes(header[4..6].try_into().unwrap());
        let file = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let time = i64::from_le_bytes(header[32..40].try_into().unwrap());
        if version == 2 && time >= since {
            changed.insert(record_number(file));
        }
        match records.get(length..) {
            Some(rest) if length > 0 => records = rest,
            _ => return,
        }
    }
}

fn merge(data: &mut Record, extra: Record) {
    data.names.extend(extra.names);
    data.size = data.size.or(extra.size);
    data.attributes |= extra.attributes;
}

fn filetime(time: SystemTime) -> i64 {
    let unix = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    ((unix.as_secs() + 11_644_473_600) * 10_000_000) as i64
}

fn read_exact_at(file: &File, mut buffer: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        match file.seek_read(buffer, at)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            read => {
                buffer = &mut buffer[read..];
                at += read as u64;
            }
        }
    }
    Ok(())
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

/// Vista en bytes de una estructura para que Windows la rellene.
///
/// # Safety
/// `T` debe admitir cualquier secuencia de bytes.
unsafe fn as_bytes<T>(value: &mut T) -> &mut [u8] {
    // SAFETY: la memoria es del propio `value`; el resto lo garantiza quien llama.
    unsafe { std::slice::from_raw_parts_mut((&raw mut *value).cast(), size_of::<T>()) }
}

/// Devuelve los bytes escritos en `output`.
///
/// # Safety
/// `T` debe ser la entrada que espera `code` (o `()` si no espera ninguna).
unsafe fn control<T>(file: &File, code: u32, input: &T, output: &mut [u8]) -> io::Result<usize> {
    let mut written = 0;
    // SAFETY: ambos buferes viven toda la llamada, con sus tamaños reales.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            code,
            (size_of::<T>() > 0).then_some((&raw const *input).cast()),
            size_of::<T>() as u32,
            (!output.is_empty()).then_some(output.as_mut_ptr().cast()),
            output.len() as u32,
            Some(&mut written),
            None,
        )
    }
    .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
    Ok(written as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_records_are_deduplicated_and_filtered_by_time() {
        let record = |file: u64, time: i64, version: u8| {
            let mut out = vec![0u8; 64];
            out[0] = 64;
            out[4] = version;
            out[8..16].copy_from_slice(&(3 << 48 | file).to_le_bytes());
            out[32..40].copy_from_slice(&time.to_le_bytes());
            out
        };
        let all = [
            record(7, 100, 2),
            record(8, 50, 2),
            record(7, 101, 2),
            record(9, 100, 3),
        ]
        .concat();
        let mut changed = BTreeSet::new();
        read_changes(&all, 60, &mut changed);
        assert_eq!(changed, BTreeSet::from([7]));
        // Cortado o con longitud cero no se queda en bucle.
        read_changes(&all[..70], 0, &mut changed);
        read_changes(&[0; 64], 0, &mut changed);
    }
}
