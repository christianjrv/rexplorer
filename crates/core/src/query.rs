//! Lenguaje de busqueda: palabras, comodines y filtros como `ext:png tamaño:>10mb fecha:hoy`.

use std::ops::RangeInclusive;

use memchr::memmem::Finder;

use crate::sort::fold;

const DAY: i64 = 24 * 3600;
const TICKS: i64 = 10_000_000;
/// Segundos entre 1601 y 1970.
const EPOCH_DIFFERENCE: i64 = 11_644_473_600;

/// Reloj con el que interpretar fechas. Ambos valores, en segundos.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    /// Hora actual, UTC, desde 1970.
    pub now: i64,
    /// Lo que se suma a UTC para obtener la hora local.
    pub offset: i64,
}

#[derive(Debug)]
enum Term {
    Contains(Box<Finder<'static>>),
    Wildcard(Vec<char>),
}

/// Todas las condiciones deben cumplirse. Los tamaños y fechas incluyen ambos extremos.
#[derive(Debug, Default)]
pub struct Query {
    terms: Vec<Term>,
    excluded: Vec<Term>,
    /// Primera palabra, para ordenar por parecido.
    first: String,
    extensions: Vec<String>,
    /// Etiquetas pedidas. Quien busca sabe que archivos las tienen; `matches` no lo mira.
    tags: Vec<String>,
    folders: Option<bool>,
    size: Option<RangeInclusive<u64>>,
    /// FILETIME en UTC.
    modified: Option<RangeInclusive<u64>>,
}

/// Lo que se sabe de un elemento, ademas del nombre.
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    pub size: u64,
    pub modified: u64,
    pub is_dir: bool,
}

impl Query {
    /// Nunca falla: lo que no se entiende como filtro se busca como texto.
    pub fn parse(text: &str, clock: Clock) -> Self {
        let mut query = Self::default();
        for (word, quoted) in words(text) {
            if !quoted && query.add_filter(&word, clock) {
                continue;
            }
            let folded = fold(&word);
            let (excluded, folded) = match folded.strip_prefix('-') {
                Some(rest) if !quoted && !rest.is_empty() => (true, rest.to_owned()),
                _ => (false, folded),
            };
            let term = if !quoted && folded.contains(['*', '?']) {
                Term::Wildcard(folded.chars().collect())
            } else {
                Term::Contains(Box::new(Finder::new(folded.as_bytes()).into_owned()))
            };
            if excluded {
                query.excluded.push(term);
            } else {
                if query.first.is_empty() {
                    query.first = folded.trim_matches(['*', '?']).to_owned();
                }
                query.terms.push(term);
            }
        }
        query
    }

    /// Sin ninguna condicion coincidiria todo.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
            && self.excluded.is_empty()
            && self.extensions.is_empty()
            && self.tags.is_empty()
            && self.folders.is_none()
            && self.size.is_none()
            && self.modified.is_none()
    }

    /// Nombres de etiqueta normalizados; hay que tenerlas todas.
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    fn add_filter(&mut self, word: &str, clock: Clock) -> bool {
        let Some((name, value)) = word.split_once(':') else {
            return false;
        };
        let value = fold(value);
        match fold(name).as_str() {
            "ext" | "extension" => {
                let list = value.split([',', ';']);
                let list = list.map(|e| e.trim_start_matches(['*', '.']).to_owned());
                let before = self.extensions.len();
                self.extensions.extend(list.filter(|e| !e.is_empty()));
                self.extensions.len() > before
            }
            "etiqueta" | "tag" if !value.is_empty() => {
                self.tags.push(value);
                true
            }
            "tipo" | "type" => {
                self.folders = match value.as_str() {
                    "carpeta" | "carpetas" | "folder" => Some(true),
                    "archivo" | "archivos" | "file" => Some(false),
                    _ => return false,
                };
                true
            }
            "taman\u{303}o" | "tamano" | "size" => set(&mut self.size, parse_sizes(&value)),
            "fecha" | "date" | "modificado" => set(&mut self.modified, parse_dates(&value, clock)),
            _ => false,
        }
    }

    /// `key` es el nombre normalizado con [`fold`].
    pub fn matches(&self, key: &str, facts: Facts) -> bool {
        // Primero el nombre: descarta casi todo.
        self.terms.iter().all(|t| t.matches(key))
            && !self.excluded.iter().any(|t| t.matches(key))
            && self.folders.is_none_or(|folders| folders == facts.is_dir)
            && (self.extensions.is_empty()
                || !facts.is_dir && self.extensions.iter().any(|e| extension(key) == e))
            && self
                .size
                .as_ref()
                .is_none_or(|range| !facts.is_dir && range.contains(&facts.size))
            && self
                .modified
                .as_ref()
                .is_none_or(|range| range.contains(&facts.modified))
    }

    /// Parecido con lo buscado: 0 es el mejor.
    pub fn rank(&self, key: &str) -> u8 {
        if self.first.is_empty() {
            return 3;
        }
        let Some(at) = key.find(&self.first) else {
            return 3;
        };
        let rest = &key[at + self.first.len()..];
        match at {
            0 if rest.is_empty() || rest.starts_with('.') => 0,
            0 => 1,
            _ if !key[..at].ends_with(char::is_alphanumeric) => 2,
            _ => 3,
        }
    }
}

fn set<T>(slot: &mut Option<T>, value: Option<T>) -> bool {
    let understood = value.is_some();
    if understood {
        *slot = value;
    }
    understood
}

impl Term {
    fn matches(&self, key: &str) -> bool {
        match self {
            Self::Contains(finder) => finder.find(key.as_bytes()).is_some(),
            Self::Wildcard(pattern) => wildcard(pattern, key),
        }
    }
}

/// `*` es cualquier texto y `?` un caracter. Compara el nombre entero.
fn wildcard(pattern: &[char], text: &str) -> bool {
    let mut chars = text.chars();
    let mut at = 0;
    // Donde seguir si falla: tras el ultimo asterisco, consumiendo un caracter mas.
    let mut retry: Option<(usize, std::str::Chars)> = None;
    loop {
        if pattern.get(at) == Some(&'*') {
            at += 1;
            retry = Some((at, chars.clone()));
            continue;
        }
        let c = chars.next();
        match (pattern.get(at), c) {
            (None, None) => return true,
            (Some(&p), Some(c)) if p == '?' || p == c => at += 1,
            _ => {
                let Some((from, rest)) = &mut retry else {
                    return false;
                };
                if rest.next().is_none() {
                    return false;
                }
                at = *from;
                chars = rest.clone();
            }
        }
    }
}

fn extension(key: &str) -> &str {
    match key.rfind('.') {
        Some(dot) if dot > 0 => &key[dot + 1..],
        _ => "",
    }
}

/// Separa por espacios. Las comillas agrupan, y lo que va entre ellas es literal.
fn words(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut word = String::new();
    let (mut inside, mut quoted) = (false, false);
    for c in text.chars().chain([' ']) {
        match c {
            '"' => {
                inside = !inside;
                // `ext:"a b"` sigue siendo un filtro: solo es literal si empieza por comillas.
                quoted |= word.is_empty();
            }
            c if c.is_whitespace() && !inside => {
                if !word.is_empty() {
                    out.push((std::mem::take(&mut word), quoted));
                }
                quoted = false;
            }
            c => word.push(c),
        }
    }
    // Comillas sin cerrar, tipico a mitad de escribir.
    let word = word.trim_end();
    if !word.is_empty() {
        out.push((word.to_owned(), quoted));
    }
    out
}

/// Interpreta `>x`, `>=x`, `<x`, `<=x`, `a..b` y `x`, donde cada extremo abarca un intervalo.
fn parse_range<T: Copy>(
    text: &str,
    (lowest, highest): (T, T),
    before: impl Fn(T) -> T,
    after: impl Fn(T) -> T,
    span: impl Fn(&str) -> Option<(T, T)>,
) -> Option<(T, T)> {
    if let Some((from, to)) = text.split_once("..") {
        let from = if from.is_empty() {
            lowest
        } else {
            span(from)?.0
        };
        let to = if to.is_empty() { highest } else { span(to)?.1 };
        return Some((from, to));
    }
    Some(if let Some(rest) = text.strip_prefix(">=") {
        (span(rest)?.0, highest)
    } else if let Some(rest) = text.strip_prefix('>') {
        (after(span(rest)?.1), highest)
    } else if let Some(rest) = text.strip_prefix("<=") {
        (lowest, span(rest)?.1)
    } else if let Some(rest) = text.strip_prefix('<') {
        (lowest, before(span(rest)?.0))
    } else {
        span(text)?
    })
}

fn parse_sizes(text: &str) -> Option<RangeInclusive<u64>> {
    let exact = |text: &str| parse_size(text).map(|n| (n, n));
    let compared = text.starts_with(['<', '>']) || text.contains("..");
    let (from, to) = parse_range(
        text,
        (0, u64::MAX),
        |n| n.saturating_sub(1),
        |n| n.saturating_add(1),
        exact,
    )?;
    // Nadie busca un tamaño exacto al byte: `tamaño:10mb` significa «a partir de».
    Some(from..=if compared { to } else { u64::MAX })
}

fn parse_size(text: &str) -> Option<u64> {
    let digits = text
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: f64 = number.replace(',', ".").parse().ok()?;
    let factor = match unit.trim() {
        "" | "b" => 0,
        "k" | "kb" => 1,
        "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        _ => return None,
    };
    Some((number * 1024f64.powi(factor)) as u64)
}

fn parse_dates(text: &str, clock: Clock) -> Option<RangeInclusive<u64>> {
    let today = (clock.now + clock.offset).div_euclid(DAY);
    // Dias locales, ambos incluidos.
    let span = |text: &str| -> Option<(i64, i64)> {
        Some(match text {
            "hoy" | "today" => (today, today),
            "ayer" | "yesterday" => (today - 1, today - 1),
            "semana" | "week" => (today - 6, today),
            "mes" | "month" => (today - 29, today),
            "an\u{303}o" | "ano" | "year" => (today - 364, today),
            _ => parse_day(text)?,
        })
    };
    let (from, to) = parse_range(text, (-200_000, 2_000_000), |d| d - 1, |d| d + 1, span)?;
    let ticks = |day: i64| {
        let seconds = day * DAY - clock.offset + EPOCH_DIFFERENCE;
        (seconds * TICKS).max(0) as u64
    };
    Some(ticks(from)..=ticks(to + 1).saturating_sub(1))
}

/// `2026`, `2026-05`, `2026-05-03` o `3/5/2026`, como primer y ultimo dia.
fn parse_day(text: &str) -> Option<(i64, i64)> {
    let numbers: Vec<i64> = text
        .split(['-', '/'])
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    let numbers = match numbers[..] {
        [day, month, year] if year > 1000 => vec![year, month, day],
        _ => numbers,
    };
    let valid = |year: i64, month: i64| (1601..=9999).contains(&year) && (1..=12).contains(&month);
    let next_month = |year, month| {
        if month == 12 {
            days_from_civil(year + 1, 1, 1)
        } else {
            days_from_civil(year, month + 1, 1)
        }
    };
    match numbers[..] {
        [year] if valid(year, 1) => Some((
            days_from_civil(year, 1, 1),
            days_from_civil(year + 1, 1, 1) - 1,
        )),
        [year, month] if valid(year, month) => {
            Some((days_from_civil(year, month, 1), next_month(year, month) - 1))
        }
        [year, month, day] if valid(year, month) && day >= 1 => {
            let date = days_from_civil(year, month, day);
            (date < next_month(year, month)).then_some((date, date))
        }
        _ => None,
    }
}

/// Dias desde 1970 (algoritmo de Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 29/12/2026 20:00 en Lima (UTC-5): en UTC ya es el dia 30.
    const CLOCK: Clock = Clock {
        now: 1_798_592_400,
        offset: -5 * 3600,
    };

    fn facts(size: u64, modified: u64, is_dir: bool) -> Facts {
        Facts {
            size,
            modified,
            is_dir,
        }
    }

    fn hits(query: &str, name: &str) -> bool {
        Query::parse(query, CLOCK).matches(&fold(name), facts(0, 0, false))
    }

    #[test]
    fn words_and_quotes() {
        assert!(hits("arbol gene", "Árbol genealógico.txt"));
        assert!(hits("gene ARBOL", "Árbol genealógico.txt"));
        assert!(!hits("arbol casa", "Árbol genealógico.txt"));
        assert!(!hits("\"arbol gene\"", "gene arbol.txt"));
        assert!(hits("\"arbol gene", "Árbol genealógico.txt"));
        assert!(!hits("foto -copia", "foto copia.png"));
        assert!(hits("foto -copia", "foto.png"));
        assert!(hits("\"-x\"", "a-x"));
        assert!(!hits("ano", "año"));
        assert!(Query::parse("  \"\" ", CLOCK).is_empty());
    }

    #[test]
    fn wildcards_cover_the_whole_name() {
        for (pattern, name, expected) in [
            ("*.txt", "a.txt", true),
            ("*.txt", "a.txt.bak", false),
            ("foto?.png", "foto1.png", true),
            ("foto?.png", "foto10.png", false),
            ("a*b*c", "aXbXbc", true),
            ("a*b*c", "aXbXb", false),
            ("*", "", true),
            ("ñ*", "ñandú", true),
        ] {
            let pattern: Vec<char> = fold(pattern).chars().collect();
            assert_eq!(wildcard(&pattern, &fold(name)), expected, "{name}");
        }
    }

    #[test]
    fn filters() {
        assert!(hits("ext:png,JPG", "a.jpg") && !hits("ext:png", "png"));
        assert!(hits("ext:.png", "a.png"));
        let q = Query::parse("tamaño:>1,5mb tipo:archivo", CLOCK);
        assert!(q.matches("a", facts(1_572_865, 0, false)));
        assert!(!q.matches("a", facts(1_572_864, 0, false)));
        assert!(!q.matches("a", facts(9_000_000, 0, true)));
        let q = Query::parse("tamano:1kb..2kb", CLOCK);
        assert!(q.matches("a", facts(2048, 0, false)) && !q.matches("a", facts(2049, 0, false)));
        assert!(Query::parse("tamaño:10", CLOCK).matches("a", facts(11, 0, false)));
        assert!(Query::parse("tipo:carpeta", CLOCK).matches("a", facts(0, 0, true)));
        // A medio escribir, o sin sentido, es texto.
        assert!(hits("ext:", "archivo ext: raro") && hits("tamaño:x", "tamaño:x"));
    }

    #[test]
    fn dates_use_local_days() {
        let at = |unix: i64| facts(0, ((unix + EPOCH_DIFFERENCE) * TICKS) as u64, false);
        let midnight = CLOCK.now - 20 * 3600;
        let check = |text: &str, unix: i64| Query::parse(text, CLOCK).matches("a", at(unix));
        assert!(check("fecha:hoy", CLOCK.now) && check("fecha:hoy", midnight));
        assert!(!check("fecha:hoy", midnight - 1) && check("fecha:ayer", midnight - 1));
        assert!(check("fecha:2026", midnight) && check("fecha:2026-12", midnight));
        assert!(check("fecha:29/12/2026", midnight) && check("fecha:2026-12-29", midnight));
        assert!(!check("fecha:2026-11", midnight) && !check("fecha:>2026-12-29", CLOCK.now));
        assert!(check("fecha:<2026-12-29", midnight - 1) && !check("fecha:<hoy", midnight));
        assert!(check("fecha:2026-12-01..hoy", midnight));
        assert!(check("fecha:semana", midnight - 6 * DAY));
        assert!(!check("fecha:semana", midnight - 6 * DAY - 1));
        assert!(parse_day("2026-02-30").is_none() && parse_day("2026-13").is_none());
        assert!(parse_day("2028-02-29").is_some());
    }

    #[test]
    fn ranks_by_similarity() {
        let q = Query::parse("foto", CLOCK);
        let ranks = ["foto.png", "fotografia", "mi foto", "telefoto"].map(|k| q.rank(k));
        assert_eq!(ranks, [0, 1, 2, 3]);
    }

    #[test]
    fn tags_are_collected_with_their_spaces() {
        let clock = Clock { now: 0, offset: 0 };
        let query = Query::parse(r#"etiqueta:"Año nuevo" foto"#, clock);
        assert_eq!(query.tags(), [fold("año nuevo")]);
        assert!(!query.is_empty());
        assert!(Query::parse("etiqueta:", clock).tags().is_empty());
    }
}
