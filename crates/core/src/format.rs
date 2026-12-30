/// Segundos entre 1601 (FILETIME) y 1970 (Unix).
const EPOCH_DIFFERENCE: i64 = 11_644_473_600;

pub fn to_unix_seconds(filetime: u64) -> i64 {
    (filetime / 10_000_000) as i64 - EPOCH_DIFFERENCE
}

/// Tamaño legible con coma decimal: `1,5 MB`.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023,5 se redondearia a "1024 KB".
    while value >= 1023.5 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let text = if value < 9.95 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    format!("{} {}", text.replace('.', ","), UNITS[unit])
}

/// `29/12/2026 16:05`. Muestra la fecha tal cual: pasarla antes a hora local.
pub fn format_date(filetime: u64) -> String {
    if filetime == 0 {
        return String::new();
    }
    let seconds = to_unix_seconds(filetime);
    let (days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Dias a fecha civil (algoritmo de Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{day:02}/{month:02}/{year} {:02}:{:02}",
        time / 3600,
        time % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filetime(unix: i64) -> u64 {
        ((unix + EPOCH_DIFFERENCE) * 10_000_000) as u64
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1,5 KB");
        assert_eq!(format_size(1024 * 1024 - 1), "1,0 MB");
        assert_eq!(format_size(12_000_119_746_560), "11 TB");
    }

    #[test]
    fn dates() {
        assert_eq!(format_date(filetime(0)), "01/01/1970 00:00");
        assert_eq!(format_date(filetime(951_782_400)), "29/02/2000 00:00");
        assert_eq!(format_date(filetime(-5 * 3600)), "31/12/1969 19:00");
        assert_eq!(format_date(0), "");
    }
}
