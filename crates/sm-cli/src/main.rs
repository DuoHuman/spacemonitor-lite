//! `sm`: the SpaceMonitor engine on the command line.
//!
//! Targets are either a Windows drive (`D:`), served by the NTFS backend (MFT + USN, needs an
//! elevated terminal), or any directory path, served by the portable scan backend.
//! Every run writes a log file; see [`logging`].

mod backend;
mod report;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Result;
use clap::{Parser, Subcommand};
use sm_core::fmt::{bytes, delta};

use sm_host_core::{logging, out, space, Backend, Target};

#[derive(Parser)]
#[command(name = "sm", version, about = "SpaceMonitor: what grew on my disk, where and when")]
struct Cli {
    /// Directory for log files (one file per run).
    #[arg(long, global = true, default_value = "logs")]
    log_dir: PathBuf,
    /// Log level for the file: error, warn, info, debug, trace. `SM_LOG` overrides it.
    #[arg(long, global = true, default_value = "debug")]
    log_level: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show volume geometry, USN journal and free space (NTFS drives).
    Info { target: String },
    /// Build the size index once and print statistics.
    Bootstrap {
        target: String,
        /// Also verify every subtree size (slow).
        #[arg(long)]
        verify: bool,
    },
    /// Largest directories.
    Top {
        target: String,
        #[arg(long, default_value_t = 2)]
        depth: usize,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Print journal events as they happen (NTFS drives).
    Tail {
        target: String,
        /// Do not bootstrap; print record numbers instead of paths.
        #[arg(long)]
        no_paths: bool,
    },
    /// Track growth continuously and report every interval.
    Watch {
        target: String,
        /// Report interval in seconds.
        #[arg(long, default_value_t = 60)]
        interval: u64,
        /// Growth window in minutes used for the culprit and top lists.
        #[arg(long, default_value_t = 5)]
        window: usize,
        /// Rescan period in seconds for the scan backend.
        #[arg(long, default_value_t = 300)]
        rescan: u64,
        /// Exclude subtrees (scan backend).
        #[arg(long)]
        exclude: Vec<PathBuf>,
    },
    /// Search file and folder names (Everything-like syntax: `*.apk`, `ext:log size:>100mb`,
    /// `!tmp`, `a|b`, `path:proj`, `age:<7d`, `file:`/`folder:`; `--fuzzy` for subsequences).
    Search {
        target: String,
        /// The query; quote it when it contains spaces.
        query: String,
        #[arg(long)]
        fuzzy: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Find duplicate files. Default mode `hash`: same size, then confirmed by content
    /// (xxh3-128 of first+last 64 KiB, then of the whole file). Cloud placeholders and
    /// offline files are never read; hard links are not duplicates. Read-only.
    Dupes {
        target: String,
        /// Ignore files smaller than this many MB (allocated size).
        #[arg(long, default_value_t = 1)]
        min_mb: u64,
        /// hash (confirmed by content), size, name (same name and size), name-only.
        #[arg(long, default_value = "hash")]
        mode: String,
        /// Maximum number of groups printed.
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Stop after reading this many GB; unconfirmed groups are not reported.
        #[arg(long)]
        budget_gb: Option<f64>,
    },
    /// Show the USN journal, or resize it with --ensure-mb (changes system state).
    Journal {
        target: String,
        /// Make the journal at least this many MB (creates it if missing).
        #[arg(long)]
        ensure_mb: Option<u64>,
    },
}

impl Cmd {
    fn name(&self) -> &'static str {
        match self {
            Cmd::Info { .. } => "info",
            Cmd::Bootstrap { .. } => "bootstrap",
            Cmd::Top { .. } => "top",
            Cmd::Tail { .. } => "tail",
            Cmd::Watch { .. } => "watch",
            Cmd::Journal { .. } => "journal",
            Cmd::Search { .. } => "search",
            Cmd::Dupes { .. } => "dupes",
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let command = cli.cmd.name();
    match logging::init(&cli.log_dir, command, &cli.log_level) {
        Ok(path) => eprintln!("log: {}", path.display()),
        Err(e) => eprintln!("warning: logging disabled: {e:#}"),
    }
    let args: Vec<String> = std::env::args().collect();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        command,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        elevated = %space::is_elevated().map_or("unknown", |e| if e { "true" } else { "false" }),
        cwd = %std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        args = ?args,
        "start"
    );
    let t0 = Instant::now();
    match run(cli.cmd) {
        Ok(()) => {
            tracing::info!(command, ms = t0.elapsed().as_millis() as u64, "exit");
            ExitCode::SUCCESS
        }
        Err(e) => {
            tracing::error!(command, ms = t0.elapsed().as_millis() as u64, error = %format!("{e:#}"), "exit_error");
            ExitCode::FAILURE
        }
    }
}

fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Info { target } => backend::info(&Target::parse(&target)?),
        Cmd::Journal { target, ensure_mb } => backend::journal(&Target::parse(&target)?, ensure_mb),
        Cmd::Tail { target, no_paths } => backend::tail(&Target::parse(&target)?, no_paths),
        Cmd::Bootstrap { target, verify } => bootstrap(&Target::parse(&target)?, verify),
        Cmd::Top { target, depth, limit } => {
            let target = Target::parse(&target)?;
            let b = Backend::open(&target, Vec::new())?;
            report::top(b.index(), &target, depth, limit);
            Ok(())
        }
        Cmd::Search { target, query, fuzzy, limit } => {
            let target = Target::parse(&target)?;
            let b = Backend::open(&target, Vec::new())?;
            report::search(b.index(), &target, &query, fuzzy, limit);
            Ok(())
        }
        Cmd::Dupes { target, min_mb, mode, limit, budget_gb } => {
            let mode =
                sm_core::dupes::Mode::parse(&mode).ok_or_else(|| anyhow::anyhow!("unknown --mode {mode} (hash, size, name, name-only)"))?;
            let target = Target::parse(&target)?;
            let b = Backend::open(&target, Vec::new())?;
            let opts =
                sm_host_core::dupes::Options { mode, min_size: min_mb << 20, budget: budget_gb.map(|g| (g * (1u64 << 30) as f64) as u64) };
            report::dupes(b.index(), &target, &opts, limit);
            Ok(())
        }
        Cmd::Watch { target, interval, window, rescan, exclude } => {
            backend::watch(&Target::parse(&target)?, interval, window, rescan, exclude)
        }
    }
}

fn bootstrap(target: &Target, verify: bool) -> Result<()> {
    let t0 = Instant::now();
    let b = Backend::open(target, Vec::new())?;
    let ms = t0.elapsed().as_millis() as u64;
    let ix = b.index();
    out!("{}: {} nodes indexed in {:.2?}", target.label(), ix.len(), t0.elapsed());
    out!("{}", b.stats_line());
    let rss = space::process_rss();
    out!("index memory  ~{}", bytes(ix.memory_bytes() as u64));
    if let Some(rss) = rss {
        out!("process RSS    {}", bytes(rss));
    }
    out!("allocated sum  {}", bytes(ix.total()));
    let space = space::disk_space(target).ok();
    let whole = target.whole_volume();
    let (used, unexplained) = match space {
        Some((total, free)) => (Some(total - free), whole.then(|| (total - free) as i64 - ix.total() as i64)),
        None => (None, None),
    };
    match (used, unexplained) {
        (Some(u), Some(x)) => out!("volume used    {}  (unexplained {})", bytes(u), delta(x)),
        (Some(u), None) => out!("volume used    {}  (target is a subtree; no reconciliation)", bytes(u)),
        _ => {}
    }
    tracing::info!(
        target = %target.label(),
        nodes = ix.len(),
        ms,
        index_bytes = ix.memory_bytes(),
        rss = rss.unwrap_or(0),
        total = ix.total(),
        used = used.unwrap_or(0),
        whole_volume = whole,
        unexplained = unexplained.unwrap_or(0),
        "bootstrap"
    );
    if verify {
        let t = Instant::now();
        let r = ix.check_invariants();
        let ok = r.is_ok();
        tracing::info!(ok, ms = t.elapsed().as_millis() as u64, "verify");
        r.map_err(anyhow::Error::msg)?;
        out!("invariants ok ({:.2?})", t.elapsed());
    }
    Ok(())
}
