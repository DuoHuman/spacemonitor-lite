//! The worker thread: builds the index of one drive or folder, answers the UI's questions
//! (folder tree, search, duplicates) and publishes a [`State`]. The backend is created inside
//! the thread, so OS handles never cross threads.
//!
//! The app shows a snapshot: changes are not followed; «Refresh» rebuilds a drive's index or
//! rescans a folder. A loaded snapshot of the last run first catches up (a drive through its
//! change journal), so a start is a matter of seconds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sm_host_core::{space, Monitor, MonitorEvent, Progress, Target};

use crate::tree::{self, TreeRequest, TreeView};

/// Results kept per search (the table); the total counts all matches.
const SEARCH_LIMIT: usize = 2000;
/// Children listed per folder in the tree.
const TREE_LIMIT: usize = 500;

#[derive(Clone, Debug, Default)]
pub enum Phase {
    #[default]
    Idle,
    Indexing {
        since: Instant,
        rebuild: bool,
    },
    Ready,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct SearchRow {
    pub name: String,
    /// The containing folder.
    pub folder: String,
    pub size: u64,
    pub is_dir: bool,
    /// Minutes since the epoch, 0 = unknown.
    pub touched: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SearchView {
    pub gen: u64,
    pub rows: Vec<SearchRow>,
    pub total: usize,
    pub ms: u64,
    pub now_min: u32,
    pub error: Option<String>,
}

/// What the UI shows; replaced as a whole on every change.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub target_label: String,
    pub whole_volume: bool,
    pub phase: Phase,
    pub nodes: usize,
    pub total: u64,
    /// (size, free) of the drive the target is on.
    pub disk: Option<(u64, u64)>,
    pub index_ms: u64,
    /// When the index was last built or refreshed (Unix seconds).
    pub built_unix: i64,
    // Shared, so a frame's copy of the state is cheap.
    pub tree: Option<Arc<TreeView>>,
    pub search: Option<Arc<SearchView>>,
    pub dupes: Option<Arc<sm_host_core::dupes::Report>>,
    pub dupes_running: bool,
    /// Largest folders two levels down: (path, size), largest first.
    pub largest: Vec<(String, u64)>,
    /// Large files written in the last [`RECENT_DAYS`]: (path, size, minutes ago), largest first.
    pub recent: Vec<(String, u64, u32)>,
}

/// Large recent files on the dashboard: at least [`RECENT_MIN`], written in the last week.
pub const RECENT_MIN: u64 = 500 << 20;
pub const RECENT_DAYS: u32 = 7;

/// Files of at least `min` bytes created or written in the last `days`, largest first.
fn recent_large(ix: &sm_core::Index, target: &Target, min: u64, days: u32, limit: usize) -> Vec<(String, u64, u32)> {
    let (prefix, sep) = target.path_style();
    let now = sm_core::Touched::from_unix_secs(sm_host_core::unix_now());
    let mut v: Vec<(sm_core::FileId, u64, u32)> = ix
        .iter()
        .filter(|n| !n.is_dir && n.sizes.allocated >= min && n.touched != 0 && now.saturating_sub(n.touched) <= days * 1440)
        .map(|n| (n.id, n.sizes.allocated, now.saturating_sub(n.touched)))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.truncate(limit);
    v.into_iter().map(|(id, size, age)| (ix.path(id, &prefix, sep), size, age)).collect()
}

fn largest(ix: &sm_core::Index, target: &Target, limit: usize) -> Vec<(String, u64)> {
    let (prefix, sep) = target.path_style();
    ix.largest_dirs(2, limit).into_iter().map(|(id, size, _)| (ix.path(id, &prefix, sep), size)).collect()
}

pub enum Cmd {
    Tree(TreeRequest),
    Search { query: String, fuzzy: bool, gen: u64 },
    Dupes { opts: sm_host_core::dupes::Options },
    Refresh,
}

struct Shared {
    state: Mutex<State>,
    progress: Arc<Progress>,
    dupes: sm_host_core::dupes::Control,
    stop: AtomicBool,
}

pub struct Worker {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn start(target: Target, ctx: eframe::egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            progress: Arc::new(Progress::default()),
            dupes: sm_host_core::dupes::Control::default(),
            stop: AtomicBool::new(false),
        });
        let s = shared.clone();
        let handle = std::thread::Builder::new().name("sm-lite-worker".into()).spawn(move || run(target, s, rx, ctx)).ok();
        Self { tx, shared, handle }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    pub fn state(&self) -> State {
        self.shared.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// (done, expected) while indexing; expected 0 = unknown.
    pub fn progress(&self) -> (u64, u64) {
        self.shared.progress.get()
    }

    pub fn dupes_control(&self) -> &sm_host_core::dupes::Control {
        &self.shared.dupes
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.dupes.cancel.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn update(shared: &Shared, ctx: &eframe::egui::Context, f: impl FnOnce(&mut State)) {
    if let Ok(mut s) = shared.state.lock() {
        f(&mut s);
    }
    ctx.request_repaint();
}

fn search(m: &Monitor, target: &Target, query: &str, fuzzy: bool, gen: u64) -> SearchView {
    let (prefix, sep) = target.path_style();
    let now_min = sm_core::Touched::from_unix_secs(sm_host_core::unix_now());
    let t0 = Instant::now();
    let q = sm_core::search::parse(query, fuzzy);
    if let Some(e) = q.error() {
        return SearchView { gen, error: Some(e.to_string()), now_min, ..SearchView::default() };
    }
    let r = sm_core::search::search_ordered(&m.engine.index, &q, &prefix, sep, now_min, SEARCH_LIMIT, sm_core::search::Order::Best);
    let ix = &m.engine.index;
    let rows = r
        .hits
        .iter()
        .filter_map(|h| {
            let n = ix.get(h.id)?;
            let path = ix.path(h.id, &prefix, sep);
            let folder = path.rsplit_once(sep).map_or(String::new(), |(p, _)| p.to_string());
            Some(SearchRow { name: n.name.to_string(), folder, size: h.size, is_dir: n.is_dir, touched: n.touched })
        })
        .collect();
    let ms = t0.elapsed().as_millis() as u64;
    tracing::info!(query, fuzzy, total = r.total, ms, "search");
    SearchView { gen, rows, total: r.total, ms, now_min, error: None }
}

fn run(target: Target, shared: Arc<Shared>, rx: Receiver<Cmd>, ctx: eframe::egui::Context) {
    let label = target.label();
    update(&shared, &ctx, |s| {
        s.target_label = label.clone();
        s.whole_volume = target.whole_volume();
        s.phase = Phase::Indexing { since: Instant::now(), rebuild: false };
    });
    tracing::info!(target = %label, "index_start");
    let mut m = match Monitor::open(&target, Vec::new(), 3600, Some(shared.progress.clone())) {
        Ok(m) => m,
        Err(e) => {
            let msg = format!("{e:#}");
            tracing::error!(target = %label, error = %msg, "index_failed");
            update(&shared, &ctx, |s| s.phase = Phase::Failed(msg));
            return;
        }
    };
    m.set_live(false);
    tracing::info!(target = %label, nodes = m.engine.index.len(), ms = m.index_ms, "index_ready");
    let mut publish = true;
    let mut tree_req: Option<TreeRequest> = Some(TreeRequest::default());
    let mut pending_search: Option<(String, bool, u64)> = None;
    while !shared.stop.load(Ordering::Relaxed) {
        loop {
            match rx.try_recv() {
                Ok(Cmd::Tree(r)) => tree_req = Some(r),
                Ok(Cmd::Search { query, fuzzy, gen }) => pending_search = Some((query, fuzzy, gen)),
                Ok(Cmd::Refresh) => {
                    m.rescan_now();
                    if target.whole_volume() {
                        update(&shared, &ctx, |s| s.phase = Phase::Indexing { since: Instant::now(), rebuild: true });
                    }
                }
                Ok(Cmd::Dupes { opts }) => {
                    let cands = sm_host_core::dupes::plan(&m.engine.index, &target, &opts);
                    let ctl = shared.dupes.clone();
                    ctl.cancel.store(false, Ordering::Relaxed);
                    let (s2, c2) = (shared.clone(), ctx.clone());
                    update(&shared, &ctx, |s| s.dupes_running = true);
                    std::thread::spawn(move || {
                        let t0 = Instant::now();
                        let mut r = sm_host_core::dupes::confirm(cands, &opts, &ctl);
                        r.elapsed = t0.elapsed();
                        tracing::info!(groups = r.groups.len(), wasted = r.wasted(), ms = r.elapsed.as_millis() as u64, "dupes");
                        update(&s2, &c2, |s| {
                            s.dupes = Some(Arc::new(r));
                            s.dupes_running = false;
                        });
                    });
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if publish {
            publish = false;
            let disk = space::disk_space(&target).ok();
            let (nodes, total, ms) = (m.engine.index.len(), m.engine.index.total(), m.index_ms);
            let big = largest(&m.engine.index, &target, 10);
            let recent = recent_large(&m.engine.index, &target, RECENT_MIN, RECENT_DAYS, 10);
            update(&shared, &ctx, |s| {
                s.phase = Phase::Ready;
                s.nodes = nodes;
                s.total = total;
                s.index_ms = ms;
                s.disk = disk;
                s.built_unix = sm_host_core::unix_now();
                s.largest = big;
                s.recent = recent;
            });
            // The tree and the last search follow the new index.
            tree_req = tree_req.or_else(|| Some(TreeRequest::default()));
        }
        if let Some(r) = tree_req.take() {
            let v = tree::tree(&m.engine.index, &target, &r, TREE_LIMIT);
            update(&shared, &ctx, |s| s.tree = v.map(Arc::new));
        }
        if let Some((q, fuzzy, gen)) = pending_search.take() {
            let v = search(&m, &target, &q, fuzzy, gen);
            update(&shared, &ctx, |s| s.search = Some(Arc::new(v)));
        }
        match m.step() {
            Ok(events) => {
                for e in events {
                    match e {
                        MonitorEvent::Rebuilt { ms, .. } => {
                            tracing::info!(ms, "refreshed");
                            publish = true;
                        }
                        MonitorEvent::CaughtUp { ms, .. } => {
                            tracing::info!(ms, "caught_up");
                            publish = true;
                            save(&m);
                        }
                        _ => publish = true,
                    }
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                tracing::error!(error = %msg, "step_failed");
                update(&shared, &ctx, |s| s.phase = Phase::Failed(msg));
                return;
            }
        }
        if m.rebuild_pending() {
            update(&shared, &ctx, |s| s.phase = Phase::Indexing { since: Instant::now(), rebuild: true });
        }
        std::thread::sleep(Duration::from_millis(m.sleep_ms().clamp(50, 250)));
    }
    // The next start loads this instead of building the index again.
    save(&m);
    tracing::info!(target = %label, "worker_stopped");
}

fn save(m: &Monitor) {
    if let Err(e) = m.save_snapshot() {
        tracing::warn!(error = %format!("{e:#}"), "snapshot_save_failed");
    }
}
