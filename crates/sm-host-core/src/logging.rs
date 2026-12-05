//! Per-run log files for later analysis.
//!
//! Every run writes `<log dir>/sm-<command>-<UTC timestamp>-<pid>.log`:
//!
//! * structured events with stable names and `key=value` fields (`start`, `exit`,
//!   `bootstrap`, `mft`, `journal`, `scan`, `rescan`, `poll`, `resolve`, `minute`,
//!   `lost_sync`, `resolve_gave_up`, ...), parsed by `scripts/check-logs.ps1`;
//! * every line printed to the console, under target `out`;
//! * panics, under target `panic`.
//!
//! The level comes from `--log-level` (default `debug`) or the `SM_LOG` environment
//! variable (`EnvFilter` syntax, e.g. `SM_LOG=trace` or `SM_LOG=info,sm_core=debug`).
//! Warnings and errors are also printed to stderr.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context;
use tracing::Level;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{fmt, EnvFilter};

/// Prints a line to stdout and records it in the log under target `out`.
#[macro_export]
macro_rules! out {
    ($($t:tt)*) => {{
        let line = format!($($t)*);
        println!("{line}");
        tracing::info!(target: "out", "{line}");
    }};
}

/// Installs the subscriber and the panic hook. Returns the log file path.
pub fn init(dir: &Path, command: &str, level: &str) -> anyhow::Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("creating log directory {}", dir.display()))?;
    let path = dir.join(format!("sm-{command}-{}-{}.log", stamp(now_secs()), std::process::id()));
    let file = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
    let filter = EnvFilter::try_from_env("SM_LOG").unwrap_or_else(|_| EnvFilter::new(level));
    let file_layer = fmt::layer().with_ansi(false).with_writer(Mutex::new(file)).with_filter(filter);
    let console = fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_filter(filter_fn(|m| m.target() != "out" && *m.level() <= Level::WARN));
    tracing_subscriber::registry().with(file_layer).with(console).try_init().context("installing the logger")?;
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(target: "panic", "{info}");
        prev(info);
    }));
    Ok(path)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `YYYYMMDD-HHMMSS` (UTC) for unix seconds.
pub fn stamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::stamp;

    #[test]
    fn stamps() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(951_782_400), "20000229-000000", "leap day");
        assert_eq!(stamp(1_792_756_799), "20261023-115959");
    }
}
