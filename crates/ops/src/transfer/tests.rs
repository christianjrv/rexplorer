use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::testing::{TempDir, lock};

/// Contenido completo de una carpeta: ruta relativa y datos (`None` en carpetas).
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if sys::is_real_dir(&path) {
                out.insert(relative, None);
                walk(root, &path, out);
            } else {
                out.insert(relative, std::fs::read(&path).ok());
            }
        }
    }
    let mut out = BTreeMap::new();
    let root = extended(root);
    walk(&root, &root, &mut out);
    out
}

fn sample(dir: &TempDir) -> PathBuf {
    dir.file(r"origen\a.txt", b"uno");
    dir.file(r"origen\sub\b.bin", &vec![7; 3_000_000]);
    dir.file(r"origen\sub\vacio", b"");
    dir.file(r"origen\ñ 日本.txt", b"dos");
    std::fs::create_dir(dir.0.join(r"origen\hueca")).unwrap();
    std::fs::create_dir(dir.0.join("destino")).unwrap();
    dir.0.join("origen")
}

fn no_questions(_: Conflicts) -> Option<OnConflict> {
    panic!("no deberia preguntar")
}

fn run(kind: Kind, from: &Path, folder: &Path) -> TransferReport {
    let (pairs, failures) = into_folder(kind, &[from.to_path_buf()], folder);
    assert!(failures.is_empty(), "{failures:?}");
    transfer(kind, pairs, no_questions, &Job::default())
}

/// Carpeta en otro volumen, dentro de los datos de prueba del proyecto. `None` si no lo hay.
fn other_volume(name: &str) -> Option<TempDir> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\target");
    let project = std::path::absolute(project).unwrap();
    (sys::volume_serial(&project)? != sys::volume_serial(&std::env::temp_dir())?)
        .then(|| TempDir::under(&project, name))
}

#[test]
fn copies_a_tree_exactly() {
    let dir = TempDir::new("copiar");
    let from = sample(&dir);
    let before = tree(&from);
    let job = Job::default();
    let (pairs, _) = into_folder(
        Kind::Copy,
        std::slice::from_ref(&from),
        &dir.0.join("destino"),
    );
    let report = transfer(Kind::Copy, pairs, no_questions, &job);
    assert!(report.failures.is_empty(), "{report:?}");
    let to = dir.0.join(r"destino\origen");
    assert_eq!(tree(&to), before);
    assert_eq!(tree(&from), before);
    assert_eq!(report.created, std::slice::from_ref(&to));
    let modified = |p: PathBuf| p.metadata().unwrap().last_write_time();
    assert_eq!(modified(from.join("a.txt")), modified(to.join("a.txt")));
    let end = job.snapshot();
    assert_eq!((end.items_done, end.bytes_done), (4, 3_000_006));
    assert_eq!(end.bytes_done, end.bytes_total);
}

#[test]
fn copy_next_to_itself_gets_a_new_name() {
    let dir = TempDir::new("duplicar");
    let file = dir.file("a.txt", b"x");
    let report = run(Kind::Copy, &file, &dir.0);
    assert_eq!(report.created, [dir.0.join("a - copia.txt")]);
    assert!(run(Kind::Move, &file, &dir.0).created.is_empty());
    assert!(file.exists());
}

#[test]
fn refuses_to_copy_into_itself() {
    let dir = TempDir::new("dentro");
    let from = sample(&dir);
    for target in [from.clone(), from.join("sub")] {
        let (pairs, failures) = into_folder(Kind::Copy, std::slice::from_ref(&from), &target);
        assert!(pairs.is_empty() && failures.len() == 1);
    }
    // Tambien a traves de una union.
    dir.junction("atajo", r"origen\sub");
    let (pairs, _) = into_folder(Kind::Move, &[from], &dir.0.join("atajo"));
    assert!(pairs.is_empty());
}

#[test]
fn moves_within_a_volume_and_merges() {
    let dir = TempDir::new("mover");
    let from = sample(&dir);
    let before = tree(&from);
    let to = dir.0.join(r"destino\origen");
    let report = run(Kind::Move, &from, &dir.0.join("destino"));
    assert!(report.failures.is_empty() && !from.exists());
    assert_eq!(tree(&to), before);
    // Mover otra carpeta con el mismo nombre las combina.
    dir.file(r"origen\sub\nuevo.txt", b"n");
    let report = run(Kind::Move, &from, &dir.0.join("destino"));
    assert!(report.failures.is_empty() && !from.exists(), "{report:?}");
    assert_eq!(report.created, [to.join(r"sub\nuevo.txt")]);
    assert_eq!(tree(&to).len(), before.len() + 1);
}

#[test]
fn asks_once_about_conflicts() {
    for (choice, expected, kept) in [
        (OnConflict::Replace, vec!["nuevo"], None),
        (OnConflict::Skip, vec!["viejo"], None),
        (OnConflict::KeepBoth, vec!["viejo"], Some("nuevo")),
    ] {
        for kind in [Kind::Copy, Kind::Move] {
            let dir = TempDir::new(&format!("conflicto-{choice:?}-{kind:?}"));
            let mut sources = Vec::new();
            for name in ["a.txt", "b.txt"] {
                sources.push(dir.file(name, b"nuevo"));
                dir.file(&format!(r"destino\{name}"), b"viejo");
            }
            sources.push(dir.file("c.txt", b"sin conflicto"));
            let folder = dir.0.join("destino");
            let (pairs, _) = into_folder(kind, &sources, &folder);
            let mut asked = 0;
            let report = transfer(
                kind,
                pairs,
                |conflicts| {
                    asked += conflicts.count;
                    Some(choice)
                },
                &Job::default(),
            );
            assert_eq!(asked, 2);
            assert!(report.failures.is_empty(), "{report:?}");
            for name in ["a", "b"] {
                let read = |n: String| std::fs::read_to_string(folder.join(n)).ok();
                assert_eq!(read(format!("{name}.txt")).as_deref(), Some(expected[0]));
                assert_eq!(read(format!("{name} (2).txt")).as_deref(), kept);
            }
            // Lo omitido al mover se queda en su sitio.
            let stays = kind == Kind::Copy || choice == OnConflict::Skip;
            assert_eq!(sources[0].exists(), stays);
            assert_eq!(sources[2].exists(), kind == Kind::Copy);
        }
    }
}

#[test]
fn cancelling_the_question_changes_nothing() {
    let dir = TempDir::new("conflicto-cancelado");
    dir.file(r"origen\a.txt", b"nuevo");
    dir.file(r"origen\sub\z.txt", b"z");
    dir.file(r"destino\origen\a.txt", b"viejo");
    let before = tree(&dir.0);
    let (pairs, _) = into_folder(Kind::Move, &[dir.0.join("origen")], &dir.0.join("destino"));
    let report = transfer(Kind::Move, pairs, |_| None, &Job::default());
    assert!(report.cancelled);
    assert_eq!(tree(&dir.0), before);
}

#[test]
fn a_locked_file_does_not_stop_the_rest_and_can_be_retried() {
    let dir = TempDir::new("bloqueado");
    let from = sample(&dir);
    let locked = from.join("a.txt");
    let handle = lock(&locked);
    let report = run(Kind::Copy, &from, &dir.0.join("destino"));
    assert_eq!(report.failures.len(), 1, "{report:?}");
    let failure = &report.failures[0];
    assert_eq!(failure.path, locked);
    assert!(
        !failure.blockers.is_empty(),
        "debe decir quien lo usa: {failure:?}"
    );
    assert_eq!(report.done, 3);
    drop(handle);
    let pairs = report
        .failures
        .into_iter()
        .filter_map(|f| f.retry)
        .collect();
    let report = transfer(Kind::Copy, pairs, no_questions, &Job::default());
    assert!(report.failures.is_empty());
    assert_eq!(tree(&dir.0.join(r"destino\origen")), tree(&from));
}

#[test]
fn moves_across_volumes() {
    let dir = TempDir::new("volumenes");
    let Some(other) = other_volume("volumenes") else {
        return;
    };
    let from = sample(&dir);
    let before = tree(&from);
    let handle = lock(&from.join("a.txt"));
    let report = run(Kind::Move, &from, &other.0);
    // El bloqueado se queda; el resto se mueve.
    assert_eq!(report.failures.len(), 1, "{report:?}");
    assert_eq!(
        tree(&from).into_keys().collect::<Vec<_>>(),
        [PathBuf::from("a.txt")]
    );
    drop(handle);
    let report = run(Kind::Move, &from, &other.0);
    assert!(report.failures.is_empty() && !from.exists(), "{report:?}");
    assert_eq!(tree(&other.0.join("origen")), before);
}

#[test]
fn cancelling_midway_keeps_the_source_whole() {
    let dir = TempDir::new("cancelar");
    let Some(other) = other_volume("cancelar") else {
        return;
    };
    for i in 0..40 {
        dir.file(&format!(r"origen\{i}.bin"), &vec![i as u8; 2_000_000]);
    }
    let from = dir.0.join("origen");
    let before = tree(&from);
    let job = Arc::new(Job::default());
    let (pairs, _) = into_folder(Kind::Move, std::slice::from_ref(&from), &other.0);
    let worker = std::thread::spawn({
        let job = job.clone();
        move || transfer(Kind::Move, pairs, no_questions, &job)
    });
    while job.snapshot().bytes_done == 0 {
        std::thread::yield_now();
    }
    // En pausa no avanza.
    job.set_paused(true);
    std::thread::sleep(Duration::from_millis(150));
    let paused = job.snapshot().bytes_done;
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(job.snapshot().bytes_done, paused);
    assert!(paused < 80_000_000, "termino antes de poder cancelar");
    job.cancel();
    let report = worker.join().unwrap();
    assert!(report.cancelled && report.failures.is_empty(), "{report:?}");
    assert_eq!(tree(&from), before, "el origen debe seguir entero");
    // Lo que llego esta completo y no quedan temporales.
    for (name, data) in tree(&other.0) {
        if let Some(data) = data {
            assert_eq!(data.len(), 2_000_000, "{name:?}");
            assert!(!name.to_string_lossy().contains('~'));
        }
    }
}

#[test]
fn long_paths_work() {
    let dir = TempDir::new("larga");
    let deep = ["carpeta con un nombre bastante largo"; 12].join("\\");
    let file = dir.file(&format!(r"origen\{deep}\fin.txt"), b"hondo");
    assert!(file.as_os_str().len() > 400);
    std::fs::create_dir(dir.0.join("destino")).unwrap();
    let from = dir.0.join("origen");
    let report = run(Kind::Copy, &from, &dir.0.join("destino"));
    assert!(report.failures.is_empty(), "{report:?}");
    assert_eq!(tree(&dir.0.join(r"destino\origen")), tree(&from));
    let copied = [dir.0.join("destino")];
    assert!(crate::delete_permanently(&copied, &Job::default()).is_empty());
}

#[test]
fn links_are_reported_and_never_followed() {
    let dir = TempDir::new("enlaces");
    let from = sample(&dir);
    dir.file(r"fuera\secreto.txt", b"s");
    dir.junction(r"origen\union", "fuera");
    let report = run(Kind::Copy, &from, &dir.0.join("destino"));
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].path, from.join("union"));
    assert!(!dir.0.join(r"destino\origen\union").exists());
    // Al mover dentro del volumen, la union viaja tal cual y su destino no se toca.
    let report = run(Kind::Move, &from.join("union"), &dir.0.join("destino"));
    assert!(report.failures.is_empty(), "{report:?}");
    assert!(dir.0.join(r"fuera\secreto.txt").exists());
}

#[test]
fn a_file_changed_during_the_move_is_kept() {
    let dir = TempDir::new("cambiado");
    let file = dir.file("a.txt", b"original");
    let step = FileStep {
        from: file.clone(),
        to: dir.0.join("b.txt"),
        action: Action::Copy,
        stamp: (1, 1),
        conflict: false,
        replace: false,
        top: true,
    };
    let out = Mutex::new(TransferReport::default());
    remove_source(&step, &out);
    assert!(file.exists());
    assert_eq!(out.into_inner().unwrap().failures.len(), 1);
}

#[test]
fn same_volume_jobs_take_turns() {
    let path = Path::new(r"Z:\x");
    let first = VolumeTurn::wait(path, &Job::default()).unwrap();
    let job = Arc::new(Job::default());
    let waiter = std::thread::spawn({
        let job = job.clone();
        move || VolumeTurn::wait(Path::new(r"z:\y"), &job).is_some()
    });
    let started = Instant::now();
    while !job.snapshot().waiting && started.elapsed() < Duration::from_secs(2) {
        std::thread::yield_now();
    }
    assert!(job.snapshot().waiting);
    drop(first);
    assert!(waiter.join().unwrap());
}

#[test]
fn renames_and_creates() {
    let dir = TempDir::new("nombres");
    let file = dir.file("a.txt", b"x");
    dir.file("b.txt", b"y");
    assert!(crate::rename(&file, "b.txt").is_err());
    assert!(crate::rename(&file, r"..\fuera.txt").is_err());
    // Cambiar solo mayusculas es valido.
    let renamed = crate::rename(&file, "A.txt").unwrap();
    assert!(tree(&dir.0).contains_key(Path::new("A.txt")) && renamed.exists());
    let first = crate::create_folder(&dir.0, "Nueva carpeta").unwrap();
    let second = crate::create_folder(&dir.0, "Nueva carpeta").unwrap();
    assert!(first.is_dir() && second.ends_with("Nueva carpeta (2)"));
    assert!(
        crate::create_file(&dir.0, "b.txt")
            .unwrap()
            .ends_with("b (2).txt")
    );
    assert_eq!(std::fs::read(dir.0.join("b.txt")).unwrap(), b"y");
}
