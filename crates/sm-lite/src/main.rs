//! SpaceMonitor Lite: where the space on a drive or in a folder is, search by name, duplicates.
//!
//! ```text
//! spacemonitor-lite [--target D: | --target <folder>] [--tab overview|storage|processes|search|dupes|mcp|about] [--lang en|ru]
//!         [--query "*.iso"] [--log-dir <dir>] [--size 1134x747] [--screenshot out.bmp [--screenshot-after 8]]
//! ```
//!
//! A whole NTFS drive (`D:`) is read from its file table in seconds with administrator rights;
//! any folder is walked without them. The app shows a snapshot and refreshes it on request; it
//! never deletes or moves anything. Its data (index snapshots, logs, settings) lives in its own
//! folder, `%LOCALAPPDATA%\SpaceMonitorLite` (`~/Library/Application Support/SpaceMonitorLite`,
//! `$XDG_DATA_HOME/spacemonitorlite`); `SM_LITE_INDEX_DIR` moves the index elsewhere.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
// The design kit is shared with SpaceMonitor's app (generated); not every widget is used here.
#[allow(dead_code)]
mod kit;
mod platform;
mod procs;
#[allow(dead_code)]
mod theme;
#[allow(dead_code)]
mod tree;
#[allow(dead_code)]
mod treemap;
#[allow(dead_code)]
mod units;
mod worker;

use std::path::PathBuf;

/// The app's name in the title and its data folder: one place to rename it.
pub const APP_NAME: &str = "SpaceMonitor Lite";
const DATA_FOLDER: &str = "SpaceMonitorLite";
const INDEX_VAR: &str = "SM_LITE_INDEX_DIR";

/// Logical size of the window on the first start.
const START_SIZE: [f32; 2] = [1134.0, 747.0];

#[derive(Default)]
struct Args {
    target: Option<String>,
    tab: Option<String>,
    lang: Option<String>,
    query: Option<String>,
    log_dir: Option<PathBuf>,
    size: Option<[f32; 2]>,
    shot: Option<PathBuf>,
    shot_after: u64,
}

fn parse_args() -> Args {
    let mut a = Args { shot_after: 8, ..Args::default() };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--target" => a.target = it.next(),
            "--tab" => a.tab = it.next(),
            "--lang" => a.lang = it.next(),
            "--query" => a.query = it.next(),
            "--log-dir" => a.log_dir = it.next().map(PathBuf::from),
            "--screenshot" => a.shot = it.next().map(PathBuf::from),
            "--screenshot-after" => a.shot_after = it.next().and_then(|v| v.parse().ok()).unwrap_or(8),
            "--size" => {
                a.size = it.next().and_then(|v| {
                    let (w, h) = v.split_once('x')?;
                    Some([w.parse().ok()?, h.parse().ok()?])
                })
            }
            _ => {}
        }
    }
    a
}

/// The app's data folder for the platform.
fn data_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let home = env("USERPROFILE").or_else(|| env("HOME")).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(windows) {
        env("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local")).join(DATA_FOLDER)
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support").join(DATA_FOLDER)
    } else {
        env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join(DATA_FOLDER.to_lowercase())
    }
}

/// Logs older than 30 days go; the newest 20 always stay.
fn prune_logs(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86_400);
    for (t, p) in logs.into_iter().skip(20) {
        if t < old {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn main() -> eframe::Result<()> {
    let args = parse_args();
    // Before anything reads the index folder: never another app's.
    sm_host_core::snapshot::set_app(DATA_FOLDER, INDEX_VAR);
    let log_dir = args.log_dir.clone().unwrap_or_else(|| data_dir().join("logs"));
    prune_logs(&log_dir);
    if let Err(e) = sm_host_core::logging::init(&log_dir, "lite", "info") {
        eprintln!("warning: logging disabled: {e:#}");
    }
    tracing::info!(version = env!("CARGO_PKG_VERSION"), os = std::env::consts::OS, "start");
    let fixed = args.size.is_some() || args.shot.is_some();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size(args.size.unwrap_or(START_SIZE))
            .with_min_inner_size([760.0, 480.0])
            .with_title(APP_NAME)
            .with_icon(std::sync::Arc::new(eframe::egui::IconData { rgba: include_bytes!("../assets/app-64.rgba").to_vec(), width: 64, height: 64 })),
        persist_window: !fixed,
        // Screenshot runs keep their own settings, so they never change the user's.
        persistence_path: Some(if args.shot.is_some() { std::env::temp_dir().join("sm-lite-shot.ron") } else { data_dir().join("settings.ron") }),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                app::Launch {
                    target: args.target,
                    tab: args.tab,
                    lang: args.lang,
                    query: args.query,
                    shot: args.shot.map(|p| (p, args.shot_after)),
                },
            )))
        }),
    )
}
