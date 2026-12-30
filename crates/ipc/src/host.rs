use std::ffi::OsString;
use std::io::{BufReader, BufWriter};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use crate::{Command, Request, Response, read_message, write_message};

#[derive(Default)]
struct State {
    child: Option<Child>,
    killed: bool,
}

/// Un proceso `rexplorer-shell`. Al soltarlo se cierra solo, cuando termine lo que el usuario
/// haya puesto en marcha desde el (por ejemplo, una ventana de propiedades).
pub struct Host {
    state: Arc<Mutex<State>>,
    requests: Sender<Request>,
}

impl Host {
    /// Vuelve al instante: el proceso se crea en otro hilo, porque leer el ejecutable es tocar
    /// el disco. `on_response` se llama desde hilos propios; con `None`, una sola vez, cuando
    /// el proceso termina o si no pudo arrancar.
    pub fn start(
        program: PathBuf,
        args: Vec<OsString>,
        mut on_response: impl FnMut(Option<Response>) + Send + 'static,
    ) -> Self {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let (requests, pending) = channel::<Request>();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            let spawned = std::process::Command::new(program)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            let Ok(mut child) = spawned else {
                return on_response(None);
            };
            let mut input = BufWriter::new(child.stdin.take().expect("entrada redirigida"));
            let mut output = BufReader::new(child.stdout.take().expect("salida redirigida"));
            {
                let mut state = shared.lock().unwrap();
                if state.killed {
                    let _ = child.kill();
                }
                state.child = Some(child);
            }
            std::thread::spawn(move || {
                while let Ok(Some(response)) = read_message(&mut output) {
                    on_response(Some(response));
                }
                on_response(None);
            });
            // Escribir puede bloquear si el proceso no lee: por eso va en este hilo.
            for request in pending {
                if write_message(&mut input, &request).is_err() {
                    return;
                }
            }
        });
        Self { state, requests }
    }

    pub fn send(&self, id: u64, command: Command) {
        // Si el proceso murio, quien escucha ya recibe `None`.
        let _ = self.requests.send(Request { id, command });
    }

    /// `None` si aun no ha arrancado.
    pub fn process_id(&self) -> Option<u32> {
        self.state.lock().unwrap().child.as_ref().map(Child::id)
    }

    /// Termina el proceso al instante, aunque este colgado.
    pub fn kill(self) {
        let mut state = self.state.lock().unwrap();
        state.killed = true;
        if let Some(child) = &mut state.child {
            let _ = child.kill();
        }
    }
}
