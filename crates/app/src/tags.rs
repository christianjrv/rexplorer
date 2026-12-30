//! Etiquetas: un nombre y un color que se ponen a archivos y carpetas. No modifican el archivo:
//! se guardan aparte, con la ruta y con el numero que Windows da al archivo, para no perderlas
//! si otro programa le cambia el nombre o lo mueve.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use gpui::{App, AppContext, Context, Entity, Global, SharedString};
use rx_core::fold;
use rx_fs::FileId;
use rx_ops::Pair;
use serde::{Deserialize, Serialize};

use crate::settings::{Write, key};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub id: u32,
    pub name: SharedString,
    /// Posicion en [`crate::theme::TAG_COLORS`].
    pub color: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tagged {
    pub path: PathBuf,
    pub tags: Vec<u32>,
    pub id: Option<FileId>,
}

pub struct Tags {
    list: Vec<Tag>,
    files: HashMap<String, Tagged>,
    writer: Option<mpsc::Sender<Write>>,
}

struct SharedTags(Entity<Tags>);

impl Global for SharedTags {}

/// Las de la primera vez; se pueden cambiar o borrar.
fn starter() -> Vec<Tag> {
    let names = [
        ("Importante", 0),
        ("Pendiente", 1),
        ("Terminado", 3),
        ("Trabajo", 5),
        ("Personal", 6),
    ];
    let numbered = names.into_iter().zip(1..);
    numbered
        .map(|((name, color), id)| Tag {
            id,
            name: name.into(),
            color,
        })
        .collect()
}

impl Tags {
    pub fn install(
        list: Option<Vec<Tag>>,
        files: HashMap<String, Tagged>,
        writer: Option<mpsc::Sender<Write>>,
        cx: &mut App,
    ) {
        let tags = cx.new(|_| Self {
            list: list.unwrap_or_else(starter),
            files,
            writer,
        });
        cx.set_global(SharedTags(tags));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SharedTags>().0.clone()
    }

    pub fn list(&self) -> &[Tag] {
        &self.list
    }

    pub fn tag(&self, id: u32) -> Option<&Tag> {
        self.list.iter().find(|t| t.id == id)
    }

    /// Las de un archivo, en el orden de la lista.
    pub fn of(&self, path: &Path) -> Vec<&Tag> {
        if self.files.is_empty() {
            return Vec::new();
        }
        let Some(file) = self.files.get(&key(path)) else {
            return Vec::new();
        };
        let has = |t: &&Tag| file.tags.contains(&t.id);
        self.list.iter().filter(has).collect()
    }

    /// Todos estos archivos la tienen.
    pub fn all_have(&self, paths: &[PathBuf], tag: u32) -> bool {
        let has = |path: &PathBuf| {
            let file = self.files.get(&key(path));
            file.is_some_and(|f| f.tags.contains(&tag))
        };
        !paths.is_empty() && paths.iter().all(has)
    }

    pub fn count(&self, tag: u32) -> usize {
        let files = self.files.values();
        files.filter(|f| f.tags.contains(&tag)).count()
    }

    /// Archivos con todas las etiquetas pedidas. Vale el principio del nombre, para que haya
    /// resultados mientras se escribe, salvo que alguna se llame justo asi.
    pub fn matching(&self, names: &[String]) -> Vec<PathBuf> {
        let groups: Vec<Vec<u32>> = names
            .iter()
            .map(|name| {
                let exact = self.list.iter().filter(|t| fold(&t.name) == *name);
                let exact: Vec<u32> = exact.map(|t| t.id).collect();
                if !exact.is_empty() {
                    return exact;
                }
                let similar = self.list.iter().filter(|t| fold(&t.name).starts_with(name));
                similar.map(|t| t.id).collect()
            })
            .collect();
        let has_all = |file: &&Tagged| {
            let has = |group: &Vec<u32>| group.iter().any(|id| file.tags.contains(id));
            groups.iter().all(has)
        };
        let files = self.files.values().filter(has_all);
        files.map(|f| f.path.clone()).collect()
    }

    fn write(&self, write: Write) {
        if let Some(writer) = &self.writer {
            let _ = writer.send(write);
        }
    }

    fn save_list(&self) {
        if let Ok(text) = serde_json::to_string(&self.list) {
            self.write(Write::Tags(text));
        }
    }

    fn put(&mut self, file: Tagged) {
        let key = key(&file.path);
        if file.tags.is_empty() {
            return self.take(&key);
        }
        if let Ok(text) = serde_json::to_string(&file) {
            self.write(Write::Tagged(key.clone(), Some(text)));
        }
        self.files.insert(key, file);
    }

    fn take(&mut self, key: &str) {
        if self.files.remove(key).is_some() {
            self.write(Write::Tagged(key.to_owned(), None));
        }
    }

    /// Pone o quita una etiqueta a estos archivos.
    pub fn set(&mut self, paths: &[PathBuf], tag: u32, on: bool, cx: &mut Context<Self>) {
        for path in paths {
            let old = self.files.get(&key(path));
            let mut file = old.cloned().unwrap_or_else(|| Tagged {
                path: path.clone(),
                tags: Vec::new(),
                id: None,
            });
            file.tags.retain(|t| *t != tag);
            if on {
                file.tags.push(tag);
            }
            self.put(file);
        }
        cx.notify();
        if on {
            self.check(|file| file.id.is_none(), cx);
        }
    }

    /// Crea una con un color que no se este usando.
    pub fn create(&mut self, cx: &mut Context<Self>) -> u32 {
        let id = self.list.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let uses = |color: &usize| self.list.iter().filter(|t| t.color == *color).count();
        let color = (0..crate::theme::TAG_COLORS.len()).min_by_key(uses);
        let name = (1..)
            .map(|n| match n {
                1 => "Etiqueta nueva".to_owned(),
                n => format!("Etiqueta nueva {n}"),
            })
            .find(|name| !self.is_taken(name, id));
        self.list.push(Tag {
            id,
            name: name.unwrap_or_default().into(),
            color: color.unwrap_or(0),
        });
        self.save_list();
        cx.notify();
        id
    }

    fn is_taken(&self, name: &str, except: u32) -> bool {
        let name = fold(name);
        let mut others = self.list.iter().filter(|t| t.id != except);
        others.any(|t| fold(&t.name) == name)
    }

    /// Devuelve `false` si ya hay otra con ese nombre. En blanco, se queda como estaba.
    pub fn rename(&mut self, id: u32, name: &str, cx: &mut Context<Self>) -> bool {
        // Las comillas separan nombres al buscar.
        let name = name.replace('"', "");
        let name = name.trim();
        if self.is_taken(name, id) {
            return false;
        }
        if let Some(tag) = self.list.iter_mut().find(|t| t.id == id)
            && !name.is_empty()
        {
            tag.name = name.to_owned().into();
            self.save_list();
            cx.notify();
        }
        true
    }

    pub fn recolor(&mut self, id: u32, color: usize, cx: &mut Context<Self>) {
        if let Some(tag) = self.list.iter_mut().find(|t| t.id == id) {
            tag.color = color;
            self.save_list();
            cx.notify();
        }
    }

    /// La quita tambien de los archivos, que no se tocan.
    pub fn delete(&mut self, id: u32, cx: &mut Context<Self>) {
        self.list.retain(|t| t.id != id);
        self.save_list();
        let files = self.files.values().filter(|f| f.tags.contains(&id));
        let files: Vec<Tagged> = files.cloned().collect();
        for mut file in files {
            file.tags.retain(|t| *t != id);
            self.put(file);
        }
        cx.notify();
    }

    /// Nosotros movimos o cambiamos el nombre: las etiquetas van detras, tambien las de dentro.
    pub fn moved(&mut self, pairs: &[Pair], cx: &mut Context<Self>) {
        let mut changes = Vec::new();
        for (old, file) in &self.files {
            for pair in pairs {
                let Ok(rest) = file.path.strip_prefix(&pair.from) else {
                    continue;
                };
                let path = if rest.as_os_str().is_empty() {
                    pair.to.clone()
                } else {
                    pair.to.join(rest)
                };
                // En otro disco tendra otro numero.
                let id = None;
                let tags = file.tags.clone();
                changes.push((old.clone(), Tagged { path, tags, id }));
                break;
            }
        }
        if changes.is_empty() {
            return;
        }
        self.apply(changes.into_iter().map(|(old, new)| (old, Some(new))));
        self.check(|file| file.id.is_none(), cx);
        cx.notify();
    }

    fn apply(&mut self, changes: impl Iterator<Item = (String, Option<Tagged>)>) {
        // Primero se quitan todos: dos archivos pueden haber intercambiado el nombre.
        let changes: Vec<_> = changes.collect();
        for (old, _) in &changes {
            self.take(old);
        }
        for file in changes.into_iter().filter_map(|(_, new)| new) {
            self.put(file);
        }
    }

    /// Comprueba en segundo plano que los archivos etiquetados de `folder`, o todos, sigan en su
    /// sitio, y busca los que no.
    pub fn reconcile(&mut self, folder: Option<&Path>, cx: &mut Context<Self>) {
        let folder = folder.map(key);
        self.check(
            |file| match (&folder, file.path.parent()) {
                (Some(folder), Some(parent)) => key(parent) == *folder,
                (folder, _) => folder.is_none(),
            },
            cx,
        );
    }

    fn check(&mut self, which: impl Fn(&Tagged) -> bool, cx: &mut Context<Self>) {
        let files: Vec<Tagged> = self.files.values().filter(|f| which(f)).cloned().collect();
        if files.is_empty() {
            return;
        }
        let (sender, receiver) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let changes = files.into_iter().filter_map(|file| {
                let found = whereabouts(&file);
                (found.as_ref() != Some(&file)).then_some((file, found))
            });
            let _ = sender.send_blocking(changes.collect::<Vec<_>>());
        });
        cx.spawn(async move |this, cx| {
            let Ok(changes) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // Lo que cambio entretanto ya no es lo que se comprobo.
                let mut changes = changes;
                changes.retain(|(old, _)| this.files.get(&key(&old.path)) == Some(old));
                // Solo aprender el numero no cambia nada a la vista.
                let visible = |(old, new): &(Tagged, Option<Tagged>)| {
                    new.as_ref().is_none_or(|new| new.path != old.path)
                };
                let notify = changes.iter().any(visible);
                this.apply(changes.into_iter().map(|(old, new)| (key(&old.path), new)));
                if notify {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Los de `folder` que estan entre `paths`, en minusculas.
    pub fn names_in(paths: &[PathBuf], folder: &Path) -> HashSet<String> {
        let folder = key(folder);
        let inside = paths
            .iter()
            .filter(|p| p.parent().is_some_and(|parent| key(parent) == folder));
        inside
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().to_lowercase()))
            .collect()
    }
}

/// Que fue de un archivo etiquetado. `None`: en su sitio hay ahora otro distinto.
fn whereabouts(file: &Tagged) -> Option<Tagged> {
    let here = rx_fs::file_id(&file.path);
    if here.is_some() && here == file.id {
        return Some(file.clone());
    }
    let found = file.id.and_then(|id| rx_fs::locate(id, &file.path));
    match (here, found) {
        // Se movio: la etiqueta va con el, aunque otro ocupe su sitio.
        (_, Some(path)) if !rx_fs::in_recycle_bin(&path) => Some(Tagged {
            path,
            ..file.clone()
        }),
        // El original esta en la Papelera; el nuevo no es el.
        (Some(_), Some(_)) => None,
        // Muchos programas guardan creando otro archivo con el mismo nombre.
        (Some(_), None) => Some(Tagged {
            id: here,
            ..file.clone()
        }),
        // Borrado o en un disco sin conectar: por si vuelve.
        (None, _) => Some(file.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_files_that_others_move() {
        let base = std::env::temp_dir().join(format!("rx-etiquetas-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let base = std::fs::canonicalize(&base).unwrap();
        let base = PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\"));
        let (a, b) = (base.join("a.txt"), base.join("b.txt"));
        std::fs::write(&a, "1").unwrap();
        let file = Tagged {
            path: a.clone(),
            tags: vec![1],
            id: rx_fs::file_id(&a),
        };
        assert_eq!(whereabouts(&file).as_ref(), Some(&file));
        // Otro programa le cambia el nombre y pone uno nuevo en su sitio.
        std::fs::rename(&a, &b).unwrap();
        std::fs::write(&a, "2").unwrap();
        let moved = whereabouts(&file).unwrap();
        assert_eq!((&moved.path, moved.id), (&b, file.id));
        // Guardar sustituyendo el archivo: sigue siendo «el mismo».
        std::fs::remove_file(&b).unwrap();
        let replaced = whereabouts(&file).unwrap();
        assert_eq!((&replaced.path, replaced.id), (&a, rx_fs::file_id(&a)));
        // Si ya no esta, se conserva por si vuelve.
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(whereabouts(&file), Some(file));
    }
}
