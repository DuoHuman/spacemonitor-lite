//! Applies backend [`Change`]s to the [`Index`] and accounts every size delta in time.
//!
//! * Size re-reads are batched: a file closed by its writer is resolved after a short
//!   debounce; a file still open (no close seen) is re-polled with exponential backoff,
//!   because journals report a growing file only once per open handle.
//! * Every delta lands in the current one-minute [`Bucket`]. Closed buckets form a ring
//!   history from which [`Engine::window`] sums arbitrary windows.
//! * [`Engine::culprit`] walks down from the root while a single child explains most of the
//!   parent's growth, producing `D:\dev\foo\target\debug +28 GB` instead of `D:\ +46 GB`.

use std::collections::{HashMap, VecDeque};

use crate::index::{DeltaSink, Index};
use crate::model::{Change, FileId, Resolved, Resolver, Sizes};

#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Delay between a close event and the size re-read; coalesces bursts.
    pub debounce_ms: u64,
    /// Upper bound for debouncing a file that keeps being re-opened and closed.
    pub max_debounce_ms: u64,
    /// First re-poll interval for a file that is dirty but not closed.
    pub repoll_ms: u64,
    /// Backoff ceiling for re-polling unchanged open files.
    pub repoll_max_ms: u64,
    /// Stop polling an open file that has not changed for this long.
    pub drop_unchanged_ms: u64,
    /// Number of closed minutes kept in memory.
    pub history_minutes: usize,
    /// When a minute closes, per-file deltas smaller than this are dropped.
    pub keep_file_min_bytes: u64,
    /// When a minute closes, at most this many per-file deltas are kept (largest first).
    pub keep_files_per_minute: usize,
    /// Resolver failures tolerated per file before giving up on it.
    pub max_resolve_errors: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 500,
            max_debounce_ms: 5_000,
            repoll_ms: 20_000,
            repoll_max_ms: 300_000,
            drop_unchanged_ms: 3_600_000,
            history_minutes: 24 * 60,
            keep_file_min_bytes: 64 * 1024,
            keep_files_per_minute: 2_000,
            max_resolve_errors: 5,
        }
    }
}

/// Delta of one directory within a time span.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirDelta {
    /// Net change of the directory's subtree.
    pub alloc: i64,
    /// The part of `alloc` caused by moves (files entering or leaving the subtree intact).
    pub moved: i64,
}

impl DirDelta {
    /// Change not explained by moves: real growth or shrinkage.
    pub fn growth(&self) -> i64 {
        self.alloc - self.moved
    }
}

/// Everything that happened during one minute.
#[derive(Clone, Debug, Default)]
pub struct Bucket {
    /// Start of the minute, unix seconds.
    pub start: i64,
    pub dirs: HashMap<FileId, DirDelta>,
    pub files: HashMap<FileId, i64>,
    /// Net allocation change of the volume (moves excluded).
    pub physical: i64,
    pub changes: u64,
    pub resolves: u64,
}

impl DeltaSink for Bucket {
    fn file(&mut self, id: FileId, d_alloc: i64, _d_logical: i64) {
        *self.files.entry(id).or_default() += d_alloc;
        self.physical += d_alloc;
    }

    fn dir(&mut self, id: FileId, d_alloc: i64, moved: bool) {
        let e = self.dirs.entry(id).or_default();
        e.alloc += d_alloc;
        if moved {
            e.moved += d_alloc;
        }
    }
}

/// Sum of buckets over a time window.
#[derive(Clone, Debug, Default)]
pub struct Window {
    pub minutes: usize,
    pub dirs: HashMap<FileId, DirDelta>,
    pub files: HashMap<FileId, i64>,
    pub physical: i64,
}

impl Window {
    fn add(&mut self, b: &Bucket) {
        for (id, d) in &b.dirs {
            let e = self.dirs.entry(*id).or_default();
            e.alloc += d.alloc;
            e.moved += d.moved;
        }
        for (id, d) in &b.files {
            *self.files.entry(*id).or_default() += d;
        }
        self.physical += b.physical;
    }

    /// Directories with the largest growth (moves excluded), descending.
    pub fn top_dirs(&self, limit: usize) -> Vec<(FileId, DirDelta)> {
        let mut v: Vec<_> = self.dirs.iter().filter(|(_, d)| d.growth() > 0).map(|(k, v)| (*k, *v)).collect();
        v.sort_by(|a, b| b.1.growth().cmp(&a.1.growth()).then(a.0.cmp(&b.0)));
        v.truncate(limit);
        v
    }

    /// Files with the largest growth, descending.
    pub fn top_files(&self, limit: usize) -> Vec<(FileId, i64)> {
        let mut v: Vec<_> = self.files.iter().filter(|(_, d)| **d > 0).map(|(k, v)| (*k, *v)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(limit);
        v
    }
}

/// Where the growth of a window concentrates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Culprit {
    /// Growth at the root (the whole volume), moves excluded.
    pub total: i64,
    /// Path of dominant nodes from the root's child down to the stopping point.
    pub chain: Vec<(FileId, i64)>,
    /// Largest growing children of the last node in `chain` (or of the root).
    pub children: Vec<(FileId, i64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolveStats {
    pub resolved: usize,
    pub gone: usize,
    pub errors: usize,
}

#[derive(Clone, Debug)]
struct Pending {
    first_ms: u64,
    due_ms: u64,
    closed: bool,
    backoff_ms: u64,
    last: Option<Sizes>,
    unchanged_since_ms: u64,
    errors: u32,
}

pub struct Engine {
    pub index: Index,
    cfg: EngineConfig,
    pending: HashMap<FileId, Pending>,
    current: Bucket,
    history: VecDeque<Bucket>,
    lost_sync: Option<String>,
    /// Applying changes that happened while nobody was watching (see [`Engine::begin_catch_up`]).
    catch_up: bool,
    /// Renames and moves seen (the object, its old parent and old name), for the history to
    /// follow the path; drained by the caller ([`Engine::take_moves`]). Bounded.
    moves: Vec<(FileId, FileId, String)>,
    /// Files given up on that were already reported: a file written all the time comes back
    /// with every journal record and fails the same way (one warning each, not one a minute).
    /// Bounded: cleared at [`GAVE_UP_MAX`].
    gave_up: std::collections::HashSet<FileId>,
    /// Changes and resolves applied since the start: the index differs from a saved snapshot
    /// when this moved since the save.
    revision: u64,
}

const GAVE_UP_MAX: usize = 100_000;

impl Engine {
    pub fn new(index: Index, cfg: EngineConfig, minute_start: i64) -> Self {
        Self {
            index,
            cfg,
            pending: HashMap::new(),
            current: Bucket { start: minute_start, ..Bucket::default() },
            history: VecDeque::new(),
            lost_sync: None,
            catch_up: false,
            moves: Vec::new(),
            gave_up: std::collections::HashSet::new(),
            revision: 0,
        }
    }

    /// Changes and resolves applied since the start (see the field).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Renames and moves since the last call: (object, old parent, old name). The new place
    /// is the object's place in the index now.
    pub fn take_moves(&mut self) -> Vec<(FileId, FileId, String)> {
        std::mem::take(&mut self.moves)
    }

    // ----- catching up after a restart ----------------------------------------------------

    /// Starts applying changes that happened while the app was not running (a journal
    /// replayed from a saved index, or the first rescan of a folder). They do not stamp
    /// activity with the current minute, and [`Engine::end_catch_up`] removes them from the
    /// current minute, so they never show up as growth "now" or trigger alerts.
    pub fn begin_catch_up(&mut self) {
        self.catch_up = true;
    }

    /// Ends the catch-up and returns what it changed, for a "while you were away" summary.
    /// Pending size re-reads are resolved first, so their deltas belong to the catch-up too.
    pub fn end_catch_up(&mut self, resolver: Option<&mut dyn Resolver>, now_ms: u64) -> Window {
        if let Some(r) = resolver {
            // Due "now" for everything still pending; a second pass catches re-polls.
            for _ in 0..2 {
                if self.pending.is_empty() {
                    break;
                }
                self.resolve_due(r, u64::MAX / 2);
            }
            // Open files are polled again later, from now.
            for p in self.pending.values_mut() {
                p.due_ms = now_ms + self.cfg.repoll_ms;
                p.unchanged_since_ms = now_ms;
            }
        }
        let w = self.window(1);
        let start = self.current.start;
        self.current = Bucket { start, ..Bucket::default() };
        self.catch_up = false;
        w
    }

    /// Files whose size is waiting to be re-read (saved with an index snapshot).
    pub fn pending_ids(&self) -> Vec<FileId> {
        let mut v: Vec<FileId> = self.pending.keys().copied().collect();
        v.sort();
        v
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    /// Set when a backend reported [`Change::LostSync`]; the caller must rebuild the index.
    pub fn lost_sync(&self) -> Option<&str> {
        self.lost_sync.as_deref()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn current(&self) -> &Bucket {
        &self.current
    }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = &Bucket> {
        self.history.iter()
    }

    // ----- applying changes ---------------------------------------------------------------

    pub fn apply<I: IntoIterator<Item = Change>>(&mut self, changes: I, now_ms: u64) {
        for c in changes {
            self.current.changes += 1;
            self.revision += 1;
            match c {
                Change::Upsert { id, parent, name, is_dir, sizes, authoritative } => {
                    self.upsert(id, parent, &name, is_dir, sizes, authoritative, now_ms);
                    self.stamp(id);
                }
                Change::Remove { id } => {
                    self.index.remove(id, &mut self.current);
                    self.pending.remove(&id);
                }
                Change::Dirty { id, closed } => {
                    if let Some(n) = self.index.get(id) {
                        if !n.is_dir {
                            self.schedule(id, closed, now_ms);
                        }
                        self.stamp(id);
                    }
                }
                Change::LostSync { reason } => {
                    tracing::warn!(reason = %reason, "lost_sync");
                    self.lost_sync = Some(reason);
                }
            }
        }
    }

    /// Marks `id` as active during the current minute (wall clock of the bucket).
    fn stamp(&mut self, id: FileId) {
        if self.catch_up {
            return;
        }
        let t = crate::model::Touched::from_unix_secs(self.current.start);
        self.index.set_touched(id, t);
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert(&mut self, id: FileId, parent: FileId, name: &str, is_dir: bool, sizes: Option<Sizes>, authoritative: bool, now_ms: u64) {
        if !self.index.contains(id) {
            self.index.create(id, parent, name, is_dir, &mut self.current);
            match sizes {
                Some(s) => {
                    self.index.set_sizes(id, s, &mut self.current);
                }
                None if !is_dir => self.schedule(id, false, now_ms),
                None => {}
            }
            return;
        }
        if self.index.location_differs(id, parent, name) {
            let multi = self.index.get(id).is_some_and(|n| n.multi_link);
            if authoritative || !multi {
                if let Some(n) = self.index.get(id) {
                    if let Some(old_parent) = n.parent {
                        if self.moves.len() < 5000 {
                            self.moves.push((id, old_parent, n.name.to_string()));
                        }
                    }
                }
                self.index.relocate(id, parent, name, &mut self.current);
            } else {
                // A secondary hard link name changed; ask the resolver for the primary one.
                self.schedule(id, true, now_ms);
            }
        }
        if let Some(s) = sizes {
            self.index.set_sizes(id, s, &mut self.current);
        }
    }

    fn schedule(&mut self, id: FileId, closed: bool, now_ms: u64) {
        let cfg = &self.cfg;
        let e = self.pending.entry(id).or_insert_with(|| Pending {
            first_ms: now_ms,
            due_ms: now_ms + if closed { cfg.debounce_ms } else { cfg.repoll_ms },
            closed: false,
            backoff_ms: cfg.repoll_ms,
            last: None,
            unchanged_since_ms: now_ms,
            errors: 0,
        });
        if closed {
            if !e.closed {
                e.closed = true;
                e.first_ms = now_ms;
            }
            e.due_ms = (now_ms + cfg.debounce_ms).min(e.first_ms + cfg.max_debounce_ms);
        }
    }

    /// Re-reads sizes of all files whose debounce/poll time has come.
    pub fn resolve_due(&mut self, resolver: &mut dyn Resolver, now_ms: u64) -> ResolveStats {
        let mut due: Vec<FileId> = self.pending.iter().filter(|(_, p)| p.due_ms <= now_ms).map(|(id, _)| *id).collect();
        due.sort();
        let mut stats = ResolveStats::default();
        for id in due {
            match resolver.resolve(id) {
                Ok(Resolved::Gone) => {
                    stats.gone += 1;
                    self.revision += 1;
                    self.index.remove(id, &mut self.current);
                    self.pending.remove(&id);
                }
                Ok(Resolved::Present(e)) => {
                    stats.resolved += 1;
                    self.current.resolves += 1;
                    self.revision += 1;
                    let sizes = e.sizes;
                    self.upsert(e.id, e.parent, &e.name, e.is_dir, Some(sizes), true, now_ms);
                    self.index.set_multi_link(e.id, e.extra_links > 0);
                    self.after_resolve(id, sizes, now_ms);
                }
                Err(e) => {
                    stats.errors += 1;
                    let max = self.cfg.max_resolve_errors;
                    let retry = self.cfg.repoll_ms;
                    if let Some(p) = self.pending.get_mut(&id) {
                        p.errors += 1;
                        p.due_ms = now_ms + retry;
                        tracing::debug!(key = id.key, gen = id.gen, attempt = p.errors, error = %format!("{e:#}"), "resolve_failed");
                        if p.errors >= max {
                            if self.gave_up.len() >= GAVE_UP_MAX {
                                self.gave_up.clear();
                            }
                            if self.gave_up.insert(id) {
                                tracing::debug!(key = id.key, gen = id.gen, error = %format!("{e:#}"), "resolve_gave_up");
                            } else {
                                tracing::debug!(key = id.key, gen = id.gen, error = %format!("{e:#}"), "resolve_gave_up_again");
                            }
                            self.pending.remove(&id);
                        }
                    }
                }
            }
        }
        stats
    }

    fn after_resolve(&mut self, id: FileId, sizes: Sizes, now_ms: u64) {
        let cfg = &self.cfg;
        let Some(p) = self.pending.get_mut(&id) else { return };
        if p.closed {
            self.pending.remove(&id);
            return;
        }
        if p.last == Some(sizes) {
            if now_ms.saturating_sub(p.unchanged_since_ms) >= cfg.drop_unchanged_ms {
                self.pending.remove(&id);
                return;
            }
            p.backoff_ms = (p.backoff_ms * 2).min(cfg.repoll_max_ms);
        } else {
            p.unchanged_since_ms = now_ms;
            p.backoff_ms = cfg.repoll_ms;
        }
        p.last = Some(sizes);
        p.errors = 0;
        p.due_ms = now_ms + p.backoff_ms;
    }

    /// Earliest time a pending resolve becomes due.
    pub fn next_due_ms(&self) -> Option<u64> {
        self.pending.values().map(|p| p.due_ms).min()
    }

    // ----- time accounting ----------------------------------------------------------------

    /// Closes the current minute and starts a new one at `next_start` (unix seconds).
    /// Returns the closed bucket after pruning small per-file deltas.
    pub fn close_minute(&mut self, next_start: i64) -> &Bucket {
        let mut b = std::mem::replace(&mut self.current, Bucket { start: next_start, ..Bucket::default() });
        let min = self.cfg.keep_file_min_bytes as i64;
        b.files.retain(|_, d| d.abs() >= min);
        if b.files.len() > self.cfg.keep_files_per_minute {
            let mut v: Vec<_> = b.files.drain().collect();
            v.sort_by_key(|(id, d)| (std::cmp::Reverse(d.abs()), *id));
            v.truncate(self.cfg.keep_files_per_minute);
            b.files = v.into_iter().collect();
        }
        b.dirs.retain(|_, d| d.alloc != 0 || d.moved != 0);
        // A busy minute grows its maps; kept for a day, they should hold what is left only.
        b.files.shrink_to_fit();
        b.dirs.shrink_to_fit();
        self.history.push_back(b);
        while self.history.len() > self.cfg.history_minutes {
            self.history.pop_front();
        }
        self.history.back().expect("just pushed")
    }

    /// Sums the current minute and the last `minutes - 1` closed minutes.
    pub fn window(&self, minutes: usize) -> Window {
        let mut w = Window { minutes, ..Window::default() };
        w.add(&self.current);
        for b in self.history.iter().rev().take(minutes.saturating_sub(1)) {
            w.add(b);
        }
        w
    }

    /// Descends from the root while one child explains at least `dominance` (0..1) of its
    /// parent's growth.
    pub fn culprit(&self, w: &Window, dominance: f64) -> Culprit {
        let Some(root) = self.index.root() else {
            return Culprit { total: w.physical, chain: Vec::new(), children: Vec::new() };
        };
        let growth = |id: &FileId| -> i64 {
            if let Some(d) = w.dirs.get(id) {
                d.growth()
            } else {
                w.files.get(id).copied().unwrap_or(0)
            }
        };
        let mut kids: HashMap<FileId, Vec<(FileId, i64)>> = HashMap::new();
        let candidates = w.dirs.keys().chain(w.files.keys().filter(|k| !w.dirs.contains_key(k)));
        for id in candidates {
            let g = growth(id);
            if g > 0 {
                if let Some(p) = self.index.parent_of(*id) {
                    kids.entry(p).or_default().push((*id, g));
                }
            }
        }
        for v in kids.values_mut() {
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        }
        let total = growth(&root);
        let mut chain = Vec::new();
        let mut cur = root;
        let mut cur_growth = total;
        for _ in 0..crate::index::MAX_DEPTH {
            let Some(&(best, g)) = kids.get(&cur).and_then(|v| v.first()) else { break };
            if cur_growth <= 0 || (g as f64) < dominance * cur_growth as f64 {
                break;
            }
            chain.push((best, g));
            cur = best;
            cur_growth = g;
        }
        let mut children = kids.remove(&cur).unwrap_or_default();
        children.truncate(5);
        Culprit { total, chain, children }
    }
}

#[cfg(test)]
mod catch_up_tests {
    use super::*;
    use crate::index::KeyMode;

    #[test]
    fn catch_up_changes_are_not_growth_now() {
        let mut ix = Index::new(KeyMode::Hashed);
        let root = FileId::new(1, 0);
        ix.insert(root, root, "", true, Sizes::default());
        ix.set_root(root);
        ix.insert(FileId::new(2, 0), root, "proj", true, Sizes::default());
        ix.finalize();
        let mut e = Engine::new(ix, EngineConfig::default(), 600);
        e.begin_catch_up();
        e.apply(
            [Change::Upsert { id: FileId::new(3, 0), parent: FileId::new(2, 0), name: "big".into(), is_dir: false, sizes: Some(Sizes::new(1 << 20, 1 << 20)), authoritative: true }],
            0,
        );
        let away = e.end_catch_up(None, 0);
        assert_eq!(away.physical, 1 << 20);
        let c = e.culprit(&away, 0.8);
        assert_eq!(c.chain.first().map(|x| x.0), Some(FileId::new(2, 0)));
        // Nothing in the current minute, nothing stamped, the size is in the index.
        assert_eq!(e.window(5).physical, 0);
        assert_eq!(e.index.get(FileId::new(3, 0)).unwrap().touched, 0);
        assert_eq!(e.index.total(), 1 << 20);
        // Later changes count as usual.
        e.apply([Change::Upsert { id: FileId::new(4, 0), parent: FileId::new(2, 0), name: "new".into(), is_dir: false, sizes: Some(Sizes::new(10, 4096)), authoritative: true }], 0);
        assert_eq!(e.window(5).physical, 4096);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::KeyMode;
    use crate::model::Entry;

    fn id(k: u64) -> FileId {
        FileId::new(k, 1)
    }

    fn base() -> Index {
        let mut ix = Index::new(KeyMode::Direct);
        ix.insert(id(5), id(5), "", true, Sizes::default());
        ix.set_root(id(5));
        ix.insert(id(10), id(5), "proj", true, Sizes::default());
        ix.insert(id(11), id(10), "target", true, Sizes::default());
        ix.insert(id(12), id(5), "tmp", true, Sizes::default());
        ix.finalize();
        ix
    }

    /// Resolver backed by a map; counts calls.
    #[derive(Default)]
    struct MapResolver {
        state: HashMap<FileId, Entry>,
        calls: usize,
    }
    impl Resolver for MapResolver {
        fn resolve(&mut self, id: FileId) -> anyhow::Result<Resolved> {
            self.calls += 1;
            Ok(self.state.get(&id).cloned().map_or(Resolved::Gone, Resolved::Present))
        }
    }
    impl MapResolver {
        fn put(&mut self, k: u64, parent: u64, name: &str, alloc: u64) {
            self.state.insert(
                id(k),
                Entry { id: id(k), parent: id(parent), name: name.into(), is_dir: false, sizes: Sizes::new(alloc, alloc), extra_links: 0 },
            );
        }
    }

    fn upsert(k: u64, parent: u64, name: &str) -> Change {
        Change::Upsert { id: id(k), parent: id(parent), name: name.into(), is_dir: false, sizes: None, authoritative: false }
    }

    #[test]
    fn closed_file_resolves_after_debounce() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        r.put(20, 11, "a.rlib", 1 << 30);
        e.apply([upsert(20, 11, "a.rlib"), Change::Dirty { id: id(20), closed: true }], 1_000);
        assert_eq!(e.resolve_due(&mut r, 1_200).resolved, 0, "debouncing");
        assert_eq!(e.resolve_due(&mut r, 1_500).resolved, 1);
        assert_eq!(e.pending_len(), 0);
        assert_eq!(e.index.total(), 1 << 30);
        let w = e.window(5);
        assert_eq!(w.physical, 1 << 30);
        assert_eq!(w.dirs[&id(11)].growth(), 1 << 30);
    }

    #[test]
    fn repeated_closes_are_capped_by_max_debounce() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        r.put(20, 11, "a", 4096);
        e.apply([upsert(20, 11, "a")], 0);
        for t in (0..=5_000).step_by(400) {
            e.apply([Change::Dirty { id: id(20), closed: true }], t);
        }
        assert_eq!(e.resolve_due(&mut r, 5_000).resolved, 1, "max debounce reached");
    }

    #[test]
    fn open_file_is_repolled_with_backoff_until_closed() {
        let cfg = EngineConfig::default();
        let mut e = Engine::new(base(), cfg.clone(), 0);
        let mut r = MapResolver::default();
        r.put(20, 12, "ext4.vhdx", 1 << 30);
        e.apply([upsert(20, 12, "ext4.vhdx"), Change::Dirty { id: id(20), closed: false }], 0);
        let mut t = cfg.repoll_ms;
        assert_eq!(e.resolve_due(&mut r, t).resolved, 1);
        assert_eq!(e.index.total(), 1 << 30);
        // Grows with no further journal records.
        r.put(20, 12, "ext4.vhdx", 3 << 30);
        t += cfg.repoll_ms;
        assert_eq!(e.resolve_due(&mut r, t).resolved, 1);
        assert_eq!(e.index.total(), 3 << 30);
        // Unchanged: interval doubles.
        t += cfg.repoll_ms;
        e.resolve_due(&mut r, t);
        let before = r.calls;
        e.resolve_due(&mut r, t + cfg.repoll_ms);
        assert_eq!(r.calls, before, "backed off to 2x");
        e.resolve_due(&mut r, t + 2 * cfg.repoll_ms);
        assert_eq!(r.calls, before + 1);
        // Close ends polling.
        e.apply([Change::Dirty { id: id(20), closed: true }], t + 2 * cfg.repoll_ms);
        e.resolve_due(&mut r, t + 3 * cfg.repoll_ms);
        assert_eq!(e.pending_len(), 0);
    }

    #[test]
    fn unchanged_open_file_is_eventually_dropped() {
        let cfg = EngineConfig { drop_unchanged_ms: 100_000, ..EngineConfig::default() };
        let mut e = Engine::new(base(), cfg, 0);
        let mut r = MapResolver::default();
        r.put(20, 12, "log", 4096);
        e.apply([upsert(20, 12, "log")], 0);
        for t in (0..1_000_000).step_by(10_000) {
            e.resolve_due(&mut r, t);
        }
        assert_eq!(e.pending_len(), 0);
    }

    #[test]
    fn resolve_gone_removes_node() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        e.apply([upsert(20, 11, "tmp.o"), Change::Dirty { id: id(20), closed: true }], 0);
        let s = e.resolve_due(&mut r, 10_000);
        assert_eq!(s.gone, 1);
        assert!(!e.index.contains(id(20)));
    }

    #[test]
    fn renames_are_remembered_for_the_history() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        e.apply([upsert(20, 11, "old.bin")], 0);
        assert!(e.take_moves().is_empty(), "a new object is not a move");
        e.apply([Change::Upsert { id: id(20), parent: id(12), name: "new.bin".into(), is_dir: false, sizes: None, authoritative: true }], 10);
        let m = e.take_moves();
        assert_eq!(m, vec![(id(20), id(11), "old.bin".to_string())]);
        assert!(e.take_moves().is_empty(), "drained");
    }

    #[test]
    fn resolver_errors_retry_then_give_up() {
        struct Failing;
        impl Resolver for Failing {
            fn resolve(&mut self, _: FileId) -> anyhow::Result<Resolved> {
                anyhow::bail!("access denied")
            }
        }
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        e.apply([upsert(20, 11, "x"), Change::Dirty { id: id(20), closed: true }], 0);
        let mut t = 1_000;
        for _ in 0..10 {
            e.resolve_due(&mut Failing, t);
            t += 60_000;
        }
        assert_eq!(e.pending_len(), 0);
    }

    #[test]
    fn hardlinked_rename_triggers_refresh_instead_of_move() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        r.put(20, 11, "lib.dll", 8192);
        e.apply([upsert(20, 11, "lib.dll"), Change::Dirty { id: id(20), closed: true }], 0);
        e.resolve_due(&mut r, 1_000);
        e.index.set_multi_link(id(20), true);
        // A USN record for the secondary name "copy.dll" in tmp.
        e.apply([upsert(20, 12, "copy.dll")], 2_000);
        assert_eq!(e.index.parent_of(id(20)), Some(id(11)), "not moved");
        assert_eq!(e.pending_len(), 1, "refresh scheduled");
    }

    #[test]
    fn moves_do_not_count_as_growth() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        r.put(20, 11, "big.bin", 10 << 30);
        e.apply([upsert(20, 11, "big.bin"), Change::Dirty { id: id(20), closed: true }], 0);
        e.resolve_due(&mut r, 1_000);
        e.close_minute(60);
        e.apply([upsert(20, 12, "big.bin")], 61_000);
        let w = e.window(1);
        assert_eq!(w.physical, 0);
        assert_eq!(w.dirs[&id(12)].alloc, 10 << 30);
        assert_eq!(w.dirs[&id(12)].growth(), 0);
        assert!(w.top_dirs(10).is_empty());
    }

    #[test]
    fn window_sums_minutes_and_history_is_bounded() {
        let cfg = EngineConfig { history_minutes: 3, ..EngineConfig::default() };
        let mut e = Engine::new(base(), cfg, 0);
        let mut r = MapResolver::default();
        for m in 0..5u64 {
            r.put(100 + m, 12, &format!("f{m}"), 1 << 20);
            e.apply([upsert(100 + m, 12, &format!("f{m}")), Change::Dirty { id: id(100 + m), closed: true }], m * 60_000);
            e.resolve_due(&mut r, m * 60_000 + 1_000);
            e.close_minute((m as i64 + 1) * 60);
        }
        assert_eq!(e.history().count(), 3);
        assert_eq!(e.window(2).physical, 1 << 20, "current (empty) + last closed");
        assert_eq!(e.window(4).physical, 3 << 20);
        assert_eq!(e.window(100).physical, 3 << 20);
    }

    #[test]
    fn close_minute_prunes_small_files() {
        let cfg = EngineConfig { keep_file_min_bytes: 1000, keep_files_per_minute: 2, ..EngineConfig::default() };
        let mut e = Engine::new(base(), cfg, 0);
        let mut r = MapResolver::default();
        for (k, sz) in [(20, 10), (21, 5000), (22, 7000), (23, 9000)] {
            r.put(k, 12, "f", sz);
            e.apply([upsert(k, 12, "f"), Change::Dirty { id: id(k), closed: true }], 0);
        }
        e.resolve_due(&mut r, 1_000);
        let b = e.close_minute(60);
        let mut kept: Vec<u64> = b.files.keys().map(|k| k.key).collect();
        kept.sort();
        assert_eq!(kept, vec![22, 23]);
        assert_eq!(b.physical, 21_010, "physical keeps the full sum");
    }

    #[test]
    fn culprit_descends_to_dominant_child() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        // proj/target gets 9 GB in two files, tmp gets 1 GB.
        r.put(20, 11, "a.rlib", 5 << 30);
        r.put(21, 11, "b.rlib", 4 << 30);
        r.put(22, 12, "setup.tmp", 1 << 30);
        for (k, p, n) in [(20, 11, "a.rlib"), (21, 11, "b.rlib"), (22, 12, "setup.tmp")] {
            e.apply([upsert(k, p, n), Change::Dirty { id: id(k), closed: true }], 0);
        }
        e.resolve_due(&mut r, 1_000);
        let c = e.culprit(&e.window(5), 0.8);
        assert_eq!(c.total, 10 << 30);
        assert_eq!(c.chain, vec![(id(10), 9 << 30), (id(11), 9 << 30)]);
        assert_eq!(c.children, vec![(id(20), 5 << 30), (id(21), 4 << 30)], "no single file dominates");
    }

    #[test]
    fn culprit_reaches_single_dominant_file() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        let mut r = MapResolver::default();
        r.put(20, 12, "ext4.vhdx", 50 << 30);
        e.apply([upsert(20, 12, "ext4.vhdx"), Change::Dirty { id: id(20), closed: true }], 0);
        e.resolve_due(&mut r, 1_000);
        let c = e.culprit(&e.window(5), 0.8);
        assert_eq!(c.chain.last(), Some(&(id(20), 50 << 30)));
    }

    #[test]
    fn culprit_on_shrinking_volume_is_empty() {
        let mut ix = base();
        ix.insert(id(20), id(12), "old", false, Sizes::new(1 << 20, 1 << 20));
        ix.finalize();
        let mut e = Engine::new(ix, EngineConfig::default(), 0);
        e.apply([Change::Remove { id: id(20) }], 0);
        let c = e.culprit(&e.window(1), 0.8);
        assert_eq!(c.total, -(1 << 20));
        assert!(c.chain.is_empty());
    }

    #[test]
    fn lost_sync_is_surfaced() {
        let mut e = Engine::new(base(), EngineConfig::default(), 0);
        e.apply([Change::LostSync { reason: "journal wrapped".into() }], 0);
        assert_eq!(e.lost_sync(), Some("journal wrapped"));
    }
}
