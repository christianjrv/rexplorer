//! Operaciones en marcha: hilos, avance, preguntas, errores y deshacer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{Context, EventEmitter, Render, SharedString, Window, div, prelude::*, px, relative};
use rx_core::format_size;
use rx_ops::{Conflicts, Failure, Job, Kind, OnConflict, Pair, Snapshot};

use crate::theme::{Theme, accessible, glyph, icon, icon_button, plural};

const UNDO_LIMIT: usize = 50;
/// Las operaciones mas cortas no llegan a mostrar el panel.
const SHOW_AFTER: Duration = Duration::from_millis(400);
const REFRESH: Duration = Duration::from_millis(100);
/// Los planes recorren arboles de forma recursiva; una ruta larga tiene miles de niveles.
const STACK: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub enum Request {
    Transfer {
        kind: Kind,
        sources: Vec<PathBuf>,
        folder: PathBuf,
    },
    Retry {
        kind: Kind,
        pairs: Vec<Pair>,
    },
    Recycle(Vec<PathBuf>),
    DeleteForever(Vec<PathBuf>),
    Rename {
        path: PathBuf,
        name: String,
    },
    NewFolder(PathBuf),
    NewFile(PathBuf),
    Undo,
}

#[derive(Clone, Debug)]
enum Undo {
    Created(Vec<PathBuf>),
    Moved(Vec<Pair>),
    Recycled(Vec<(PathBuf, PathBuf)>),
}

pub enum OperationsEvent {
    /// Aparecieron estos elementos: conviene seleccionarlos si estan a la vista.
    Created(Vec<PathBuf>),
    /// Recien creado: se ofrece ponerle nombre.
    NameIt(PathBuf),
    /// Cambiaron de sitio o de nombre.
    Moved(Vec<Pair>),
    /// Ya no queda nada en marcha.
    Idle,
}

impl EventEmitter<OperationsEvent> for Operations {}

/// Resultado de un hilo de trabajo.
#[derive(Default)]
struct Outcome {
    failures: Vec<Failure>,
    /// Con que repetir los fallos.
    retry: Option<Kind>,
    undo: Option<Undo>,
    created: Vec<PathBuf>,
    moved: Vec<Pair>,
    name_it: bool,
    needs_permanent: Vec<PathBuf>,
    #[cfg(test)]
    binned: Vec<(PathBuf, PathBuf)>,
}

enum Message {
    Ask(Conflicts, mpsc::Sender<Option<OnConflict>>),
    Done(Outcome),
}

struct Operation {
    id: usize,
    title: SharedString,
    job: Arc<Job>,
    started: Instant,
    snapshot: Snapshot,
    /// Bytes por segundo, suavizados.
    speed: f64,
    measured: Instant,
    /// Al terminar con errores se queda a la vista hasta que se cierre.
    outcome: Option<Outcome>,
}

pub enum Question {
    Conflict {
        count: usize,
        example: PathBuf,
        reply: mpsc::Sender<Option<OnConflict>>,
    },
    /// `forced`: no se pidio borrar para siempre, pero la Papelera no lo admite.
    DeleteForever {
        paths: Vec<PathBuf>,
        forced: bool,
    },
    /// Quitar una etiqueta que tienen `count` elementos.
    DeleteTag {
        id: u32,
        name: SharedString,
        count: usize,
    },
    Quit,
}

#[derive(Default)]
pub struct Operations {
    running: Vec<Operation>,
    undo: Vec<Undo>,
    /// Se muestran de una en una.
    questions: Vec<Question>,
    next_id: usize,
    /// Lo que deshacer envio a la Papelera, para que las pruebas no dejen nada en ella.
    #[cfg(test)]
    pub binned: Vec<(PathBuf, PathBuf)>,
}

impl Operations {
    pub fn is_busy(&self) -> bool {
        self.running.iter().any(|op| op.outcome.is_none())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn question(&self) -> Option<&Question> {
        self.questions.first()
    }

    pub fn ask(&mut self, question: Question, cx: &mut Context<Self>) {
        self.questions.push(question);
        cx.notify();
    }

    pub fn take_question(&mut self, cx: &mut Context<Self>) -> Option<Question> {
        cx.notify();
        (!self.questions.is_empty()).then(|| self.questions.remove(0))
    }

    pub fn cancel_all(&mut self, cx: &mut Context<Self>) {
        for op in &self.running {
            op.job.cancel();
        }
        // Soltar las preguntas desbloquea a los hilos que esperan respuesta.
        self.questions.clear();
        cx.notify();
    }

    pub fn start(&mut self, request: Request, cx: &mut Context<Self>) {
        let undo = match request {
            Request::Undo => match self.undo.pop() {
                Some(undo) => Some(undo),
                None => return,
            },
            _ => None,
        };
        let title = title(&request);
        let job = Arc::new(Job::default());
        let (sender, receiver) = async_channel::unbounded();
        let worker_job = job.clone();
        let spawned = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let outcome = match undo {
                    Some(undo) => run_undo(undo, &worker_job),
                    None => run(request, &worker_job, &sender),
                };
                let _ = sender.send_blocking(Message::Done(outcome));
            });
        if let Err(error) = spawned {
            eprintln!("no se pudo crear el hilo de la operacion: {error}");
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let now = Instant::now();
        self.running.push(Operation {
            id,
            title,
            job,
            started: now,
            snapshot: Snapshot::default(),
            speed: 0.,
            measured: now,
            outcome: None,
        });
        cx.spawn(async move |this, cx| {
            while let Ok(message) = receiver.recv().await {
                let _ = this.update(cx, |this, cx| match message {
                    Message::Ask(conflicts, reply) => this.ask(
                        Question::Conflict {
                            count: conflicts.count,
                            example: conflicts.example,
                            reply,
                        },
                        cx,
                    ),
                    Message::Done(outcome) => this.finish(id, outcome, cx),
                });
            }
            // Si el hilo fallara sin avisar, la operacion no debe quedarse para siempre.
            let _ = this.update(cx, |this, cx| {
                if this
                    .running
                    .iter()
                    .any(|op| op.id == id && op.outcome.is_none())
                {
                    let failure = Failure {
                        path: PathBuf::new(),
                        message: "La operación terminó de forma inesperada".into(),
                        blockers: Vec::new(),
                        retry: None,
                    };
                    this.finish(
                        id,
                        Outcome {
                            failures: vec![failure],
                            ..Default::default()
                        },
                        cx,
                    );
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                if !this
                    .update(cx, |this, cx| this.measure(id, cx))
                    .unwrap_or(false)
                {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Actualiza el avance. Devuelve `false` cuando la operacion ya termino.
    fn measure(&mut self, id: usize, cx: &mut Context<Self>) -> bool {
        let Some(op) = self.running.iter_mut().find(|op| op.id == id) else {
            return false;
        };
        if op.outcome.is_some() {
            return false;
        }
        let new = op.job.snapshot();
        let seconds = op.measured.elapsed().as_secs_f64().max(0.001);
        let instant = new.bytes_done.saturating_sub(op.snapshot.bytes_done) as f64 / seconds;
        op.speed = if op.speed == 0. {
            instant
        } else {
            op.speed * 0.9 + instant * 0.1
        };
        op.measured = Instant::now();
        op.snapshot = new;
        if op.started.elapsed() >= SHOW_AFTER {
            cx.notify();
        }
        true
    }

    fn finish(&mut self, id: usize, mut outcome: Outcome, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.binned.append(&mut outcome.binned);
        if let Some(undo) = outcome.undo.take() {
            self.undo.push(undo);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
        let moved = std::mem::take(&mut outcome.moved);
        if !moved.is_empty() {
            cx.emit(OperationsEvent::Moved(moved));
        }
        let created = std::mem::take(&mut outcome.created);
        match (&created[..], outcome.name_it) {
            ([], _) => {}
            ([only], true) => cx.emit(OperationsEvent::NameIt(only.clone())),
            _ => cx.emit(OperationsEvent::Created(created)),
        }
        let paths = std::mem::take(&mut outcome.needs_permanent);
        if !paths.is_empty() {
            self.questions.push(Question::DeleteForever {
                paths,
                forced: true,
            });
        }
        if outcome.failures.is_empty() {
            self.running.retain(|op| op.id != id);
        } else if let Some(op) = self.running.iter_mut().find(|op| op.id == id) {
            op.outcome = Some(outcome);
        }
        if !self.is_busy() {
            cx.emit(OperationsEvent::Idle);
        }
        cx.notify();
    }

    fn close(&mut self, id: usize, cx: &mut Context<Self>) {
        self.running.retain(|op| op.id != id);
        cx.notify();
    }

    fn retry(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(index) = self.running.iter().position(|op| op.id == id) else {
            return;
        };
        let op = self.running.remove(index);
        if let Some(Outcome {
            failures,
            retry: Some(kind),
            ..
        }) = op.outcome
        {
            let pairs = failures.into_iter().filter_map(|f| f.retry).collect();
            self.start(Request::Retry { kind, pairs }, cx);
        }
        cx.notify();
    }
}

fn name_of(path: &Path) -> String {
    match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => path.display().to_string(),
    }
}

/// «archivo.txt» o «12 elementos».
pub fn summarize(paths: &[PathBuf]) -> String {
    match paths {
        [only] => format!("«{}»", name_of(only)),
        _ => plural(paths.len(), "elemento", "elementos").to_string(),
    }
}

fn title(request: &Request) -> SharedString {
    match request {
        Request::Transfer {
            kind,
            sources,
            folder,
        } => {
            let verb = if *kind == Kind::Copy {
                "Copiando"
            } else {
                "Moviendo"
            };
            format!("{verb} {} a {}", summarize(sources), name_of(folder))
        }
        Request::Retry { .. } => "Reintentando".into(),
        Request::Recycle(paths) => format!("Enviando {} a la Papelera", summarize(paths)),
        Request::DeleteForever(paths) => format!("Borrando {}", summarize(paths)),
        Request::Rename { path, .. } => format!("Cambiando el nombre de «{}»", name_of(path)),
        Request::NewFolder(_) => "Creando una carpeta".into(),
        Request::NewFile(_) => "Creando un archivo".into(),
        Request::Undo => "Deshaciendo".into(),
    }
    .into()
}

fn run(request: Request, job: &Arc<Job>, sender: &async_channel::Sender<Message>) -> Outcome {
    match request {
        Request::Transfer {
            kind,
            sources,
            folder,
        } => {
            let (pairs, failures) = rx_ops::into_folder(kind, &sources, &folder);
            run_transfer(kind, pairs, failures, job, sender)
        }
        Request::Retry { kind, pairs } => run_transfer(kind, pairs, Vec::new(), job, sender),
        Request::Recycle(paths) => {
            let report = rx_ops::recycle(&paths, job);
            Outcome {
                undo: (!report.items.is_empty()).then_some(Undo::Recycled(report.items)),
                failures: report.failures,
                needs_permanent: report.needs_permanent,
                ..Default::default()
            }
        }
        Request::DeleteForever(paths) => Outcome {
            failures: rx_ops::delete_permanently(&paths, job),
            ..Default::default()
        },
        Request::Rename { path, name } => {
            let mut outcome = created(rx_ops::rename(&path, &name), |new| {
                Undo::Moved(vec![Pair {
                    from: path,
                    to: new,
                }])
            });
            if let Some(Undo::Moved(pairs)) = &outcome.undo {
                outcome.moved = pairs.clone();
            }
            outcome
        }
        Request::NewFolder(parent) => Outcome {
            name_it: true,
            ..created(rx_ops::create_folder(&parent, "Nueva carpeta"), |p| {
                Undo::Created(vec![p])
            })
        },
        Request::NewFile(parent) => Outcome {
            name_it: true,
            ..created(
                rx_ops::create_file(&parent, "Nuevo documento de texto.txt"),
                |p| Undo::Created(vec![p]),
            )
        },
        Request::Undo => Outcome::default(),
    }
}

fn created(result: Result<PathBuf, Box<Failure>>, undo: impl FnOnce(PathBuf) -> Undo) -> Outcome {
    match result {
        Ok(path) => Outcome {
            created: vec![path.clone()],
            undo: Some(undo(path)),
            ..Default::default()
        },
        Err(failure) => Outcome {
            failures: vec![*failure],
            ..Default::default()
        },
    }
}

fn run_transfer(
    kind: Kind,
    pairs: Vec<Pair>,
    mut failures: Vec<Failure>,
    job: &Job,
    sender: &async_channel::Sender<Message>,
) -> Outcome {
    let ask = |conflicts| {
        let (reply, answer) = mpsc::channel();
        sender.send_blocking(Message::Ask(conflicts, reply)).ok()?;
        answer.recv().ok()?
    };
    let report = rx_ops::transfer(kind, pairs, ask, job);
    failures.extend(report.failures);
    let moved = report.moved.clone();
    let undo = match kind {
        Kind::Copy if !report.created.is_empty() => Some(Undo::Created(report.created.clone())),
        Kind::Move if !report.moved.is_empty() => Some(Undo::Moved(report.moved)),
        _ => None,
    };
    let retry = failures.iter().any(|f| f.retry.is_some()).then_some(kind);
    Outcome {
        failures,
        retry,
        undo,
        moved,
        created: report.created,
        ..Default::default()
    }
}

fn run_undo(undo: Undo, job: &Arc<Job>) -> Outcome {
    match undo {
        Undo::Created(paths) => {
            let report = rx_ops::recycle(&paths, job);
            Outcome {
                failures: report.failures,
                needs_permanent: report.needs_permanent,
                #[cfg(test)]
                binned: report.items,
                ..Default::default()
            }
        }
        Undo::Moved(pairs) => {
            let back = pairs
                .into_iter()
                .map(|p| Pair {
                    from: p.to,
                    to: p.from,
                })
                .collect();
            let mut occupied = None;
            let report = rx_ops::transfer(
                Kind::Move,
                back,
                |conflicts| {
                    occupied = Some(conflicts);
                    // Deshacer nunca sustituye lo que haya ahora en el sitio original.
                    Some(OnConflict::Skip)
                },
                job,
            );
            let mut failures = report.failures;
            if let Some(conflicts) = occupied {
                failures.push(Failure {
                    path: conflicts.example,
                    message: "Ya hay otro elemento en su sitio original".into(),
                    blockers: Vec::new(),
                    retry: None,
                });
            }
            let retry = failures
                .iter()
                .any(|f| f.retry.is_some())
                .then_some(Kind::Move);
            Outcome {
                failures,
                retry,
                moved: report.moved,
                created: report.created,
                ..Default::default()
            }
        }
        Undo::Recycled(items) => {
            let (restored, failures) = rx_ops::restore(&items);
            Outcome {
                failures,
                created: restored,
                ..Default::default()
            }
        }
    }
}

#[cfg(test)]
impl Operations {
    pub fn failures(&self) -> Vec<Failure> {
        let outcomes = self.running.iter().filter_map(|op| op.outcome.as_ref());
        outcomes.flat_map(|o| o.failures.clone()).collect()
    }
}

impl Render for Operations {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let cards: Vec<_> = self
            .running
            .iter()
            .filter(|op| op.outcome.is_some() || op.started.elapsed() >= SHOW_AFTER)
            .map(|op| self.card(op, theme, cx).into_any_element())
            .collect();
        div()
            .absolute()
            .right(px(16.))
            .bottom(px(40.))
            .w(px(380.))
            .flex()
            .flex_col()
            .gap_2()
            .children(cards)
    }
}

impl Operations {
    fn card(
        &self,
        op: &Operation,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = op.id;
        let card = div()
            .occlude()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .shadow_lg();
        let button =
            |name: &'static str, label: &'static str| text_button((name, id), label, theme);
        if let Some(outcome) = &op.outcome {
            let failures = &outcome.failures;
            return card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(glyph::WARNING, px(15.)).text_color(theme.danger))
                        .child(plural(
                            failures.len(),
                            "elemento no se pudo completar",
                            "elementos no se pudieron completar",
                        )),
                )
                .children(failures.iter().take(4).map(|failure| {
                    let blockers = match &failure.blockers[..] {
                        [] => String::new(),
                        names => format!(": {}", names.join(", ")),
                    };
                    div()
                        .text_size(px(12.))
                        .child(div().truncate().child(name_of(&failure.path)))
                        .child(
                            div()
                                .text_color(theme.muted)
                                .child(format!("{}{blockers}", failure.message)),
                        )
                }))
                .when(failures.len() > 4, |c| {
                    c.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(format!("y {} más", failures.len() - 4)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .when(outcome.retry.is_some(), |d| {
                            d.child(
                                button("reintentar", "Reintentar").on_click(
                                    cx.listener(move |this, _, _, cx| this.retry(id, cx)),
                                ),
                            )
                        })
                        .child(
                            button("omitir", "Omitir")
                                .on_click(cx.listener(move |this, _, _, cx| this.close(id, cx))),
                        ),
                );
        }
        let s = &op.snapshot;
        let fraction = if s.bytes_total > 0 {
            s.bytes_done as f32 / s.bytes_total as f32
        } else if s.items_total > 0 {
            s.items_done as f32 / s.items_total as f32
        } else {
            0.
        };
        let status = if s.waiting {
            "En espera: otra operación usa el mismo disco".to_owned()
        } else if s.scanning {
            "Calculando…".to_owned()
        } else if s.bytes_total > 0 {
            let speed = if s.paused {
                "en pausa".to_owned()
            } else {
                format!("{}/s", format_size(op.speed as u64))
            };
            format!(
                "{} de {}  ·  {speed}",
                format_size(s.bytes_done),
                format_size(s.bytes_total)
            )
        } else if s.items_total == 0 {
            "Esperando tu respuesta".to_owned()
        } else {
            format!("{} de {}", s.items_done, s.items_total)
        };
        let paused = s.paused;
        let job = op.job.clone();
        let cancel = op.job.clone();
        card.child(
            div()
                .flex()
                .items_center()
                .child(div().flex_1().truncate().child(op.title.clone()))
                .child(
                    icon_button(
                        "pausa",
                        if paused { glyph::PLAY } else { glyph::PAUSE },
                        true,
                        theme,
                    )
                    .id(("pausa", id))
                    .on_click(move |_, _, _| job.set_paused(!paused)),
                )
                .child(
                    icon_button("cancelar", glyph::CLOSE, true, theme)
                        .id(("cancelar", id))
                        .on_click(move |_, _, _| cancel.cancel()),
                ),
        )
        .child(
            div().h(px(4.)).rounded_sm().bg(theme.border).child(
                div()
                    .h_full()
                    .w(relative(fraction.clamp(0., 1.)))
                    .rounded_sm()
                    .bg(theme.accent),
            ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(theme.muted)
                .child(div().truncate().child(s.current.clone()))
                .child(status),
        )
    }
}

pub fn text_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    theme: Theme,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    accessible(div().id(id), label.clone(), theme)
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .hover(|s| s.bg(theme.hover))
        .child(label)
}
