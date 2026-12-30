//! Comprobacion: compara lo leido de la MFT con un recorrido normal del disco.
//! Requiere administrador y no modifica nada, salvo activar el diario si faltara.

use std::collections::HashSet;
use std::fmt::Write;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rx_core::Query;
use rx_fs::{Cancel, SearchRoot};

use crate::index::{Index, ROOT};
use crate::volume::Volume;

const EVERYTHING: &str = "*";

fn indexed(index: &Index, drive: &str, scope: u32) -> HashSet<PathBuf> {
    let query = Query::parse(EVERYTHING, rx_fs::clock());
    let found = index.search(&query, scope, true, usize::MAX);
    let root = PathBuf::from(format!("{drive}\\"));
    let paths = found.nodes.iter().filter_map(|n| {
        let (name, folder) = index.locate(n)?;
        Some(root.join(folder).join(name))
    });
    paths.collect()
}

fn walked(folder: &Path, threads: usize) -> HashSet<PathBuf> {
    let out = Mutex::new(HashSet::new());
    let root = SearchRoot {
        path: folder.to_path_buf(),
        threads,
    };
    let query = Query::parse(EVERYTHING, rx_fs::clock());
    rx_fs::search(
        vec![root],
        &query,
        true,
        usize::MAX,
        &Cancel::default(),
        |batch| {
            let paths = batch
                .iter()
                .filter_map(|e| Some(e.location.as_ref()?.join(e.os_name())));
            out.lock().unwrap().extend(paths);
        },
    );
    out.into_inner().unwrap()
}

/// Compara en `folder`, crea, renombra y borra en una carpeta nueva dentro de `scratch`, y
/// comprueba que el diario refleja cada cambio.
pub fn check(folder: &Path, scratch: &Path) -> io::Result<String> {
    let mut out = String::new();
    let mut line = |text: String| {
        let _ = writeln!(out, "{text}");
    };
    let split = |path: &Path| {
        let text = path.to_string_lossy().into_owned();
        let parts: Vec<String> = text[2..]
            .split('\\')
            .filter(|p| !p.is_empty())
            .map(Into::into)
            .collect();
        (text[..2].to_uppercase(), parts)
    };
    let (drive, parts) = split(folder);
    let volume = Volume::open(&drive)?;
    let started = Instant::now();
    let (mut index, mut position) = volume.scan()?;
    line(format!(
        "{drive} lectura de la MFT: {} nombres en {:?}",
        index.len(),
        started.elapsed()
    ));
    let scope = |index: &Index, parts: &[String]| {
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        index.find_folder(&parts)
    };
    let missing = || io::Error::other("la carpeta no aparece en el indice");
    let started = Instant::now();
    let by_walk = walked(folder, 8);
    line(format!(
        "recorrido: {} nombres en {:?}",
        by_walk.len(),
        started.elapsed()
    ));
    volume.catch_up(&mut index, &mut position, None)?;
    let at = scope(&index, &parts).ok_or_else(missing)?;
    let by_index = indexed(&index, &drive, at);
    // Lo que cambio mientras tanto no cuenta: se vuelve a mirar si existe.
    let only_walk: Vec<_> = by_walk
        .difference(&by_index)
        .filter(|p| p.symlink_metadata().is_ok())
        .collect();
    let only_index: Vec<_> = by_index.difference(&by_walk).collect();
    line(format!(
        "solo en el recorrido: {}, solo en el indice: {}",
        only_walk.len(),
        only_index.len()
    ));
    for path in only_walk.iter().take(15) {
        line(format!("  falta en el indice: {}", path.display()));
    }
    for path in only_index.iter().take(15) {
        let state = match path.symlink_metadata() {
            Ok(_) => "existe".into(),
            Err(e) => e.to_string(),
        };
        line(format!(
            "  sobra o sin permiso: {} ({state})",
            path.display()
        ));
    }
    for text in [
        "a",
        "informe",
        "ext:dll",
        "*.png tamaño:>1mb",
        "fecha:semana",
        "zzqqxx",
    ] {
        let query = Query::parse(text, rx_fs::clock());
        let mut times: Vec<Duration> = Vec::new();
        let mut total = 0;
        for _ in 0..9 {
            let started = Instant::now();
            total = index.search(&query, ROOT, false, 5000).total;
            times.push(started.elapsed());
        }
        times.sort();
        line(format!(
            "buscar «{text}»: {total} en {:?} (peor {:?})",
            times[4], times[8]
        ));
    }

    // Cambios en vivo.
    let own = scratch.join(format!("rx-comprobar-{}", std::process::id()));
    std::fs::create_dir(&own)?;
    let (own_drive, own_parts) = split(&own);
    if own_drive != drive {
        std::fs::remove_dir(&own)?;
        return Err(io::Error::other(
            "la carpeta de trabajo debe estar en el mismo disco",
        ));
    }
    let mut step = |name: &str, change: &dyn Fn() -> io::Result<()>| -> io::Result<()> {
        change()?;
        let started = Instant::now();
        volume.catch_up(&mut index, &mut position, None)?;
        let time = started.elapsed();
        let at = scope(&index, &own_parts).ok_or_else(missing)?;
        let same = indexed(&index, &drive, at) == walked(&own, 4);
        line(format!(
            "{name}: {} en {time:?}",
            if same { "IGUAL" } else { "DISTINTO" }
        ));
        Ok(())
    };
    let result = (|| {
        step("crear 500", &|| {
            for i in 0..500 {
                let folder = own.join(format!("carpeta {}", i % 10));
                std::fs::create_dir_all(&folder)?;
                std::fs::write(folder.join(format!("Ñandú {i}.txt")), "x")?;
            }
            Ok(())
        })?;
        step("renombrar carpetas y archivos", &|| {
            std::fs::rename(own.join("carpeta 0"), own.join("renombrada"))?;
            std::fs::rename(own.join(r"carpeta 1\Ñandú 1.txt"), own.join("movido.txt"))
        })?;
        step("enlace fisico", &|| {
            std::fs::hard_link(own.join("movido.txt"), own.join(r"carpeta 2\enlace.txt"))
        })?;
        step("borrar", &|| {
            std::fs::remove_dir_all(own.join("carpeta 3"))?;
            std::fs::remove_file(own.join("movido.txt"))
        })
    })();
    std::fs::remove_dir_all(&own)?;
    result?;
    Ok(out)
}
