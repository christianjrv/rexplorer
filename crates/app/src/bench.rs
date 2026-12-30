//! `--bench-scroll`: desplaza la lista sola y mide el tiempo entre fotogramas.

use std::time::{Duration, Instant};

use gpui::{App, Pixels, ScrollHandle, Window, point, px};

const LENGTH: Duration = Duration::from_secs(8);

#[derive(Default)]
pub struct ScrollBench {
    started: Option<Instant>,
    last: Option<Instant>,
    frames: Vec<f64>,
}

impl ScrollBench {
    /// Avanza un fotograma. Devuelve `false` al terminar, tras imprimir el resultado y salir.
    pub fn step(
        &mut self,
        handle: &ScrollHandle,
        row: Pixels,
        max: Pixels,
        loaded: (Duration, Duration),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let now = Instant::now();
        let started = *self.started.get_or_insert(now);
        // El primer medio segundo incluye crear la ventana y el atlas de letras.
        if let Some(last) = self.last.replace(now)
            && now - started > Duration::from_millis(500)
        {
            self.frames.push((now - last).as_secs_f64() * 1000.);
        }
        let elapsed = now - started;
        if elapsed >= LENGTH {
            self.frames.sort_by(f64::total_cmp);
            let at = |q: f64| self.frames[((self.frames.len() - 1) as f64 * q) as usize];
            println!(
                "scroll: {} fotogramas, ms p50 {:.2} p95 {:.2} p99 {:.2} max {:.2}, >25ms {}",
                self.frames.len(),
                at(0.5),
                at(0.95),
                at(0.99),
                at(1.),
                self.frames.iter().filter(|&&f| f > 25.).count(),
            );
            println!(
                "carga: primeras filas {:?}, completa {:?}",
                loaded.0, loaded.1
            );
            cx.quit();
            return false;
        }
        // Mitad despacio (3 filas por fotograma), mitad a saltos como al arrastrar la barra.
        let t = elapsed.as_secs_f32();
        let y = if t < LENGTH.as_secs_f32() / 2. {
            row * 3. * (t * 60.)
        } else {
            max * (t * 0.9).fract()
        };
        handle.set_offset(point(px(0.), -y.min(max)));
        window.request_animation_frame();
        true
    }
}
