// Synced from the SpaceMonitor app's design kit; local changes may be overwritten by the next sync.
//! Localized size formatting for the window. Units are binary (1 KB = 1024 B), as in
//! Windows Explorer; Russian uses КБ/МБ/ГБ and a decimal comma. The CLI and logs keep the
//! language-neutral `sm_core::fmt`.

use std::sync::atomic::{AtomicBool, Ordering};

use sm_host_core::i18n::Lang;

static RU: AtomicBool = AtomicBool::new(false);

/// Sets the language used by [`bytes`] and [`delta`] (called once per frame).
pub fn set_lang(lang: Lang) {
    RU.store(lang == Lang::Ru, Ordering::Relaxed);
}

fn format(n: u64, ru: bool) -> String {
    const EN: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    const RU_UNITS: [&str; 6] = ["Б", "КБ", "МБ", "ГБ", "ТБ", "ПБ"];
    let units = if ru { RU_UNITS } else { EN };
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let s = if u == 0 {
        format!("{n}")
    } else if v >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    let s = if ru { s.replace('.', ",") } else { s };
    format!("{s} {}", units[u])
}

/// `1.5 GB` / `1,5 ГБ`.
pub fn bytes(n: u64) -> String {
    format(n, RU.load(Ordering::Relaxed))
}

/// A round threshold for a selector: `1 MB`, `10 ГБ` (no `,0`).
pub fn step(n: u64) -> String {
    bytes(n).replace(",0 ", " ").replace(".0 ", " ")
}

/// `+1.5 GB`, `−340 MB`, `0 B`.
pub fn delta(d: i64) -> String {
    let ru = RU.load(Ordering::Relaxed);
    match d {
        0 => format(0, ru),
        d if d > 0 => format!("+{}", format(d as u64, ru)),
        d => format!("−{}", format(d.unsigned_abs(), ru)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages() {
        assert_eq!(format(0, false), "0 B");
        assert_eq!(format(1536, false), "1.5 KB");
        assert_eq!(format(0, true), "0 Б");
        assert_eq!(format(1536, true), "1,5 КБ");
        assert_eq!(format(250 << 20, true), "250 МБ");
        assert_eq!(format(3 << 30, true), "3,0 ГБ");
    }
}
