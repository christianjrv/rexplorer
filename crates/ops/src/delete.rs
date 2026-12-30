use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

use rx_fs::extended;
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO, FOF_NO_UI, FOF_NORECURSEREPARSE,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{Error, HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

use crate::{Failure, Job, sys};

#[derive(Debug, Default)]
pub struct Recycled {
    /// Ruta original y ruta dentro de la Papelera, para poder deshacer.
    pub items: Vec<(PathBuf, PathBuf)>,
    /// No caben en la Papelera o su disco no tiene. Siguen intactos: hay que preguntar.
    pub needs_permanent: Vec<PathBuf>,
    pub failures: Vec<Failure>,
    pub cancelled: bool,
}

enum Outcome {
    Recycled(PathBuf),
    Refused,
    Failed(HRESULT),
}

type Outcomes = Arc<Mutex<HashMap<String, Outcome>>>;

/// Envia a la Papelera. Nunca borra de forma permanente: si Windows fuera a hacerlo, se impide.
pub fn recycle(paths: &[PathBuf], job: &Arc<Job>) -> Recycled {
    let (paths, job) = (paths.to_vec(), job.clone());
    job.items_total.store(paths.len() as u64, Relaxed);
    // Hilo propio: el shell exige un apartamento de un solo hilo.
    std::thread::spawn(move || {
        let mut report = Recycled::default();
        // SAFETY: se empareja con CoUninitialize al terminar, sin objetos COM vivos.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let mut pending = paths;
        // Rechazar un elemento puede detener el lote: se repite con los que queden.
        while !pending.is_empty() && !job.is_cancelled() {
            let before = pending.len();
            let result = recycle_batch(&mut pending, &job, &mut report);
            if pending.len() == before {
                let error = result.err().unwrap_or_else(|| Error::from(E_ABORT));
                for path in pending.drain(..) {
                    report.failures.push(Failure::from_error(path, &error));
                }
            }
        }
        report.cancelled = job.is_cancelled();
        // SAFETY: ver arriba.
        unsafe { CoUninitialize() };
        report
    })
    .join()
    .unwrap_or_default()
}

/// Procesa `pending` y quita de la lista lo que ya tiene resultado.
fn recycle_batch(pending: &mut Vec<PathBuf>, job: &Arc<Job>, report: &mut Recycled) -> Result<()> {
    let outcomes = Outcomes::default();
    let mut keys: Vec<(String, PathBuf)> = Vec::new();
    // SAFETY: COM esta inicializado en este hilo y todos los objetos se sueltan aqui.
    let result = unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        operation.SetOperationFlags(
            FOF_ALLOWUNDO | FOF_NO_UI | FOF_NORECURSEREPARSE | FOFX_RECYCLEONDELETE,
        )?;
        let sink: IFileOperationProgressSink = Sink {
            outcomes: outcomes.clone(),
            job: job.clone(),
        }
        .into();
        let cookie = operation.Advise(&sink)?;
        let mut broken = Vec::new();
        for path in pending.iter() {
            let item: Result<IShellItem> =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None);
            match item.and_then(|item| {
                operation.DeleteItem(&item, None)?;
                Ok(key_of(&item))
            }) {
                Ok(key) => keys.push((key, path.clone())),
                Err(error) => broken.push((path.clone(), error)),
            }
        }
        for (path, error) in broken {
            pending.retain(|p| *p != path);
            report.failures.push(Failure::from_error(path, &error));
        }
        let result = if keys.is_empty() {
            Ok(())
        } else {
            operation.PerformOperations()
        };
        let _ = operation.Unadvise(cookie);
        result
    };
    let mut outcomes = outcomes.lock().unwrap();
    for (key, path) in keys {
        match outcomes.remove(&key) {
            Some(Outcome::Recycled(bin)) => report.items.push((path.clone(), bin)),
            Some(Outcome::Refused) => report.needs_permanent.push(path.clone()),
            Some(Outcome::Failed(code)) => report
                .failures
                .push(Failure::from_error(&path, &Error::from(code))),
            None => continue,
        }
        pending.retain(|p| *p != path);
    }
    result
}

fn display_name(item: &IShellItem, form: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    // SAFETY: Windows devuelve una cadena que liberamos nosotros.
    unsafe {
        let text = item.GetDisplayName(form).ok()?;
        let name = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.as_ptr().cast()));
        Some(name)
    }
}

fn key_of(item: &IShellItem) -> String {
    display_name(item, SIGDN_DESKTOPABSOLUTEPARSING)
        .unwrap_or_default()
        .to_lowercase()
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    outcomes: Outcomes,
    job: Arc<Job>,
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> Result<()> {
        if self.job.is_cancelled() {
            return Err(COPYENGINE_E_USER_CANCELLED.into());
        }
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        if let Ok(item) = item.ok() {
            self.outcomes
                .lock()
                .unwrap()
                .insert(key_of(item), Outcome::Refused);
        }
        Err(E_ABORT.into())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        result: HRESULT,
        created: Ref<IShellItem>,
    ) -> Result<()> {
        let Ok(item) = item.ok() else { return Ok(()) };
        let key = key_of(item);
        let mut outcomes = self.outcomes.lock().unwrap();
        if matches!(outcomes.get(&key), Some(Outcome::Refused)) {
            return Ok(());
        }
        let bin = created
            .ok()
            .ok()
            .and_then(|c| display_name(c, SIGDN_FILESYSPATH));
        let outcome = match bin {
            Some(path) if result.is_ok() => Outcome::Recycled(path.into()),
            _ if result.is_ok() => Outcome::Recycled(PathBuf::new()),
            _ => Outcome::Failed(result),
        };
        outcomes.insert(key, outcome);
        self.job.items_done.fetch_add(1, Relaxed);
        Ok(())
    }

    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        if self.job.is_cancelled() {
            Err(COPYENGINE_E_USER_CANCELLED.into())
        } else {
            Ok(())
        }
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

/// Devuelve elementos de la Papelera a su sitio. Nunca sustituye a lo que haya alli.
/// Devuelve los restaurados y los fallos.
pub fn restore(items: &[(PathBuf, PathBuf)]) -> (Vec<PathBuf>, Vec<Failure>) {
    let (mut restored, mut failures) = (Vec::new(), Vec::new());
    for (original, bin) in items {
        if bin.as_os_str().is_empty() {
            failures.push(Failure::new(
                original,
                "Restáuralo desde la Papelera de Windows",
            ));
            continue;
        }
        if let Some(parent) = original.parent() {
            let _ = std::fs::create_dir_all(extended(parent));
        }
        match sys::move_file(bin, original, false) {
            Ok(()) => {
                restored.push(original.clone());
                // `$Rxxxx` son los datos y `$Ixxxx` la ficha que muestra la Papelera.
                if let Some(name) = bin.file_name().and_then(|n| n.to_str())
                    && let Some(rest) = name.strip_prefix("$R")
                {
                    let _ = sys::remove_file(&bin.with_file_name(format!("$I{rest}")));
                }
            }
            Err(error) => failures.push(Failure::from_error(original, &error)),
        }
    }
    (restored, failures)
}

/// Borra sin pasar por la Papelera. Quien llama debe haber pedido confirmacion.
pub fn delete_permanently(paths: &[PathBuf], job: &Job) -> Vec<Failure> {
    let mut failures = Vec::new();
    for path in paths {
        remove_tree(path, job, &mut failures);
    }
    failures
}

/// Devuelve si se borro entero.
fn remove_tree(path: &Path, job: &Job, failures: &mut Vec<Failure>) -> bool {
    if !job.proceed() {
        return false;
    }
    job.set_current(path);
    let mut fail = |error: std::io::Error| {
        failures.push(Failure::from_error(path, &error.into()));
        false
    };
    let meta = match sys::metadata(path) {
        Ok(meta) => meta,
        Err(error) => return fail(error),
    };
    let directory = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x10 != 0;
    // `is_dir` es falso para enlaces y uniones: se borra el enlace y nunca su contenido.
    if meta.is_dir() {
        let mut children = Vec::new();
        let listed = rx_fs::enumerate(path, &job.cancel, |block| {
            children.extend(block.into_iter().map(|e| e.os_name()));
        });
        if let Err(error) = listed {
            return !job.is_cancelled() && fail(error);
        }
        let mut complete = true;
        for name in children {
            complete &= remove_tree(&path.join(name), job, failures);
        }
        if !complete {
            return false;
        }
    }
    let removed = if directory {
        std::fs::remove_dir(extended(path))
    } else {
        sys::remove_file(path)
    };
    match removed {
        Ok(()) => {
            job.items_done.fetch_add(1, Relaxed);
            true
        }
        Err(error) => {
            failures.push(Failure::from_error(path, &error.into()));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn recycles_and_restores() {
        let dir = TempDir::new("papelera");
        let file = dir.file("ñandú.txt", b"contenido");
        let nested = dir.file(r"carpeta\dentro.txt", b"x");
        let folder = dir.0.join("carpeta");
        let report = recycle(&[file.clone(), folder.clone()], &Arc::default());
        assert!(
            report.failures.is_empty() && report.needs_permanent.is_empty(),
            "{report:?}"
        );
        assert_eq!(report.items.len(), 2);
        assert!(!file.exists() && !folder.exists());
        for (_, bin) in &report.items {
            assert!(bin.exists(), "{bin:?}");
        }
        let (restored, failures) = restore(&report.items);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(restored.len(), 2);
        assert_eq!(std::fs::read(&file).unwrap(), b"contenido");
        assert!(nested.exists());
    }

    #[test]
    fn restore_never_overwrites() {
        let dir = TempDir::new("restaurar");
        let file = dir.file("a.txt", b"viejo");
        let report = recycle(std::slice::from_ref(&file), &Arc::default());
        dir.file("a.txt", b"nuevo");
        let (restored, failures) = restore(&report.items);
        assert!(restored.is_empty() && failures.len() == 1);
        assert_eq!(std::fs::read(&file).unwrap(), b"nuevo");
        std::fs::remove_file(&file).unwrap();
        assert!(restore(&report.items).1.is_empty());
    }

    #[test]
    fn one_bad_item_does_not_stop_the_rest() {
        let dir = TempDir::new("papelera-mixta");
        let good = dir.file("bien.txt", b"");
        let missing = dir.0.join("no existe.txt");
        let locked = dir.file("abierto.txt", b"");
        let handle = crate::testing::lock(&locked);
        let report = recycle(
            &[missing.clone(), locked.clone(), good.clone()],
            &Arc::default(),
        );
        assert!(!good.exists() && locked.exists());
        let failed: Vec<_> = report.failures.iter().map(|f| f.path.clone()).collect();
        assert!(
            failed.contains(&missing) && failed.contains(&locked),
            "{report:?}"
        );
        drop(handle);
        assert!(restore(&report.items).1.is_empty());
    }

    #[test]
    fn permanent_delete_removes_links_but_not_their_target() {
        let dir = TempDir::new("borrar");
        let kept = dir.file(r"fuera\importante.txt", b"x");
        dir.file(r"borrar\sub\a.txt", b"x");
        let read_only = dir.file(r"borrar\solo lectura.txt", b"x");
        let mut permissions = read_only.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&read_only, permissions).unwrap();
        dir.junction(r"borrar\union", "fuera");
        let failures = delete_permanently(&[dir.0.join("borrar")], &Job::default());
        assert!(failures.is_empty(), "{failures:?}");
        assert!(!dir.0.join("borrar").exists());
        assert!(kept.exists());
    }

    /// Una ruta de red no tiene Papelera: Windows borraria para siempre sin avisar.
    #[test]
    fn never_deletes_permanently_on_its_own() {
        let dir = TempDir::new("sin-papelera");
        let file = dir.file("importante.txt", b"x");
        let folder = dir.0.join("carpeta");
        dir.file(r"carpeta\dentro.txt", b"x");
        let shared = |p: &Path| {
            let text = p.display().to_string();
            PathBuf::from(format!(r"\\localhost\{}$\{}", &text[..1], &text[3..]))
        };
        if !shared(&file).exists() {
            eprintln!("omitida: este equipo no comparte sus discos con localhost");
            return;
        }
        let paths = [shared(&file), shared(&folder)];
        let report = recycle(&paths, &Arc::default());
        assert!(
            file.exists() && folder.join("dentro.txt").exists(),
            "{report:?}"
        );
        assert_eq!(report.needs_permanent, paths, "{report:?}");
        assert!(report.items.is_empty() && report.failures.is_empty());
    }

    #[test]
    fn cancelled_delete_stops() {
        let dir = TempDir::new("borrar-cancelado");
        let file = dir.file("a.txt", b"x");
        let job = Job::default();
        job.cancel();
        delete_permanently(std::slice::from_ref(&file), &job);
        assert!(recycle(std::slice::from_ref(&file), &Arc::new(job)).cancelled);
        assert!(file.exists());
    }
}
