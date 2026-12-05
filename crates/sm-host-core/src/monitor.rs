//! The live loop behind `sm watch` and the app, as a step function.
//!
//! [`Monitor::step`] does one iteration without sleeping:
//!
//! 1. NTFS: drain the USN journal, translate, apply, resolve due files.
//!    Scan: start a rescan on a background thread when due; apply its diff when it is done.
//!    A rescan of a large tree takes minutes, and the caller's loop (search, the Storage
//!    tree, duplicates) must not wait for it.
//! 2. On `LostSync` (seen by the previous step) rebuild the index from scratch first.
//!
//! The index is loaded from a snapshot when one is usable ([`crate::snapshot`]). The first
//! step then catches up (journal replay or a rescan) without counting the changes as
//! growth of the current minute, and reports them as [`MonitorEvent::CaughtUp`].
//! 3. Close finished minutes and sample used space for the unexplained residual.
//!
//! The caller sleeps [`Monitor::sleep_ms`] between steps and reads [`Monitor::engine`].

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use sm_core::{Engine, EngineConfig};
use sm_scan::{diff, scan};

use crate::backend::{Backend, Progress, Source};
use crate::target::Target;
use crate::{space, unix_now};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorEvent {
    /// A minute closed.
    Minute {
        start: i64,
        physical: i64,
        changes: u64,
        pending: usize,
        used: Option<u64>,
        used_delta: Option<i64>,
        /// Used-space change not explained by the index (whole volumes only).
        unexplained: Option<i64>,
    },
    /// The index was rebuilt after the source lost sync.
    Rebuilt { reason: String, ms: u64 },
    /// A snapshot was loaded and brought up to date: what changed while nobody watched.
    CaughtUp {
        /// Seconds between the snapshot and now.
        away_secs: i64,
        /// Net change of the indexed size meanwhile.
        physical: i64,
        /// Where most of the growth went (path, bytes), when one place dominates.
        culprit: Option<(String, i64)>,
        ms: u64,
    },
}

pub struct Monitor {
    pub target: Target,
    exclude: Vec<PathBuf>,
    rescan_secs: u64,
    progress: Option<Arc<Progress>>,
    backend: Backend,
    pub engine: Engine,
    start: Instant,
    next_minute: i64,
    next_rescan: u64,
    pub rebuilds: u32,
    /// (minute start, used bytes) samples, last 24 h.
    used: VecDeque<(i64, u64)>,
    /// Time the current index took to build.
    pub index_ms: u64,
    /// The index came from a snapshot and the first step must catch up.
    catch_up: Option<crate::backend::Restored>,
    /// A folder rescan running on its own thread; `Restored` when it is the catch-up.
    scan_job: Option<ScanJob>,
    /// Follows changes (journal, periodic rescans). Off: the index stays as built and changes
    /// only on [`Monitor::rescan_now`] (a snapshot).
    live: bool,
    /// A refresh was asked for while not live.
    refresh: bool,
}

struct ScanJob {
    handle: std::thread::JoinHandle<std::io::Result<sm_scan::ScanResult>>,
    started: Instant,
    catch_up: Option<crate::backend::Restored>,
}

fn minute(t: i64) -> i64 {
    t - t.rem_euclid(60)
}

impl Monitor {
    /// Builds the index (blocking) and prepares the live loop.
    pub fn open(target: &Target, exclude: Vec<PathBuf>, rescan_secs: u64, progress: Option<Arc<Progress>>) -> Result<Self> {
        let start = Instant::now();
        let mut backend = Backend::open_cached(target, exclude.clone(), progress.clone())?;
        let index_ms = start.elapsed().as_millis() as u64;
        let catch_up = backend.restored.take();
        let engine = Engine::new(backend.take_index(), EngineConfig::default(), minute(unix_now()));
        let mut used = VecDeque::new();
        if let Ok((t, f)) = space::disk_space(target) {
            used.push_back((minute(unix_now()), t - f));
        }
        let now = start.elapsed().as_millis() as u64;
        Ok(Self {
            target: target.clone(),
            exclude,
            rescan_secs,
            progress,
            backend,
            engine,
            start,
            next_minute: minute(unix_now()) + 60,
            next_rescan: now + rescan_secs * 1000,
            rebuilds: 0,
            used,
            index_ms,
            catch_up,
            scan_job: None,
            live: true,
            refresh: false,
        })
    }

    fn start_scan(&mut self, catch_up: Option<crate::backend::Restored>) {
        let Source::Scan { root, opts, .. } = &self.backend.source else { return };
        let (root, opts) = (root.clone(), opts.clone());
        let handle = std::thread::Builder::new().name("sm-rescan".into()).spawn(move || scan(&root, &opts));
        match handle {
            Ok(handle) => self.scan_job = Some(ScanJob { handle, started: Instant::now(), catch_up }),
            Err(e) => tracing::warn!(error = %e, "rescan_spawn_failed"),
        }
    }

    /// A rescan is running in the background.
    pub fn scanning(&self) -> bool {
        self.scan_job.is_some()
    }

    /// Age in seconds of the snapshot the index was loaded from, while catching up.
    pub fn restored_age(&self) -> i64 {
        self.catch_up.as_ref().map_or(0, |r| unix_now() - r.saved_unix)
    }

    /// True while the index is a loaded snapshot that has not caught up yet.
    pub fn catching_up(&self) -> bool {
        self.catch_up.is_some() || self.scan_job.as_ref().is_some_and(|j| j.catch_up.is_some())
    }

    /// Saves the index for the next start. Skipped while catching up (the snapshot on disk is
    /// still the right one) and after a loss of sync (the index is about to be rebuilt).
    pub fn save_snapshot(&self) -> Result<Option<u64>> {
        use crate::snapshot::{path_for, save, Meta, SourceState};
        if self.catching_up() || self.engine.lost_sync().is_some() || self.engine.index.is_empty() {
            return Ok(None);
        }
        let source = match &self.backend.source {
            #[cfg(windows)]
            Source::Ntfs { tail, .. } => SourceState::Ntfs { journal_id: tail.journal_id, next_usn: tail.next_usn },
            Source::Scan { .. } => SourceState::Scan,
        };
        let meta = Meta { target: self.target.label(), saved_unix: unix_now(), source, pending: self.engine.pending_ids() };
        let t0 = Instant::now();
        let path = path_for(&self.target);
        let size = save(&path, &meta, &self.engine.index)?;
        tracing::info!(target = %self.target.label(), path = %path.display(), bytes = size, ms = t0.elapsed().as_millis() as u64, "snapshot_saved");
        Ok(Some(size))
    }

    /// Brings a loaded snapshot up to date, outside the minute accounting. NTFS replays the
    /// journal now; a folder starts a background rescan and reports when it is applied.
    fn catch_up(&mut self, r: crate::backend::Restored) -> Result<Option<MonitorEvent>> {
        let t0 = Instant::now();
        let now = self.now_ms();
        if matches!(self.backend.source, Source::Scan { .. }) {
            self.start_scan(Some(r));
            return Ok(None);
        }
        self.engine.begin_catch_up();
        // Files that were still growing when the snapshot was taken: re-read them.
        self.engine.apply(r.pending.iter().map(|id| sm_core::Change::Dirty { id: *id, closed: true }), now);
        let away = match &mut self.backend.source {
            #[cfg(windows)]
            Source::Ntfs { vol, tail, .. } => {
                use sm_ntfs::resolve::NtfsResolver;
                use sm_ntfs::win::{poll_journal, LiveRecords, Poll};
                let mut records = 0usize;
                // Replay until the journal is drained (bounded, in case it keeps growing).
                for _ in 0..100_000 {
                    match poll_journal(tail, vol)? {
                        Poll::Records(recs) if recs.is_empty() => break,
                        Poll::Records(recs) => {
                            records += recs.len();
                            let mut changes = Vec::with_capacity(recs.len() * 2);
                            for rec in &recs {
                                sm_ntfs::usn::translate(rec, &mut changes);
                            }
                            self.engine.apply(changes, now);
                        }
                        Poll::Lost(reason) => {
                            self.engine.apply([sm_core::Change::LostSync { reason }], now);
                            break;
                        }
                    }
                }
                tracing::info!(records, next_usn = tail.next_usn, "snapshot_replay");
                self.engine.end_catch_up(Some(&mut NtfsResolver(LiveRecords(vol))), now)
            }
            Source::Scan { .. } => unreachable!("handled above"),
        };
        Ok(Some(self.caught_up(&away, &r, t0)))
    }

    fn caught_up(&self, away: &sm_core::Window, r: &crate::backend::Restored, t0: Instant) -> MonitorEvent {
        let c = self.engine.culprit(away, 0.8);
        let (prefix, sep) = self.target.path_style();
        let culprit = c.chain.last().filter(|(_, g)| *g > 0).map(|(id, g)| (self.engine.index.path(*id, &prefix, sep), *g));
        let ms = t0.elapsed().as_millis() as u64;
        let away_secs = unix_now() - r.saved_unix;
        tracing::info!(away_s = away_secs, physical = away.physical, ms, "snapshot_caught_up");
        MonitorEvent::CaughtUp { away_secs, physical: away.physical, culprit, ms }
    }

    /// The change journal's read position (NTFS): how far the journal has been consumed.
    pub fn journal_pos(&self) -> Option<u64> {
        match &self.backend.source {
            #[cfg(windows)]
            Source::Ntfs { tail, .. } => Some(tail.next_usn as u64),
            Source::Scan { .. } => None,
        }
    }

    /// Milliseconds since [`Monitor::open`] (the engine's clock).
    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    /// How long to sleep between steps.
    pub fn sleep_ms(&self) -> u64 {
        match self.backend.source {
            #[cfg(windows)]
            Source::Ntfs { .. } => 500,
            Source::Scan { .. } => 1000,
        }
    }

    /// The next [`Monitor::step`] will rebuild the index (the source lost sync).
    pub fn rebuild_pending(&self) -> bool {
        self.engine.lost_sync().is_some()
    }

    /// Asks the scan backend to rescan on the next step; when not live, also refreshes a drive
    /// (a full rebuild: about a minute and a half for a full drive).
    pub fn rescan_now(&mut self) {
        self.next_rescan = 0;
        self.refresh = true;
    }

    /// Following changes on or off (see `live`).
    pub fn set_live(&mut self, on: bool) {
        if self.live != on {
            tracing::info!(target = %self.target.label(), live = on, "monitor_live");
            self.live = on;
        }
    }

    pub fn is_live(&self) -> bool {
        self.live
    }

    /// One iteration of the live loop.
    pub fn step(&mut self) -> Result<Vec<MonitorEvent>> {
        let mut events = Vec::new();
        // A loss of sync detected by the previous step is handled first, so callers can see
        // `rebuild_pending()` and show it before the (long) rebuild starts.
        if let Some(reason) = self.engine.lost_sync().map(str::to_string) {
            self.rebuilds += 1;
            tracing::warn!(target = %self.target.label(), reason = %reason, rebuilds = self.rebuilds, "rebuild");
            let t0 = Instant::now();
            self.backend = Backend::open_with(&self.target, self.exclude.clone(), self.progress.clone())?;
            self.engine = Engine::new(self.backend.take_index(), EngineConfig::default(), minute(unix_now()));
            let ms = t0.elapsed().as_millis() as u64;
            self.index_ms = ms;
            tracing::info!(ms, nodes = self.engine.index.len(), "rebuild_done");
            events.push(MonitorEvent::Rebuilt { reason, ms });
            return Ok(events);
        }
        if let Some(r) = self.catch_up.take() {
            events.extend(self.catch_up(r)?);
            return Ok(events);
        }
        let now = self.now_ms();
        // Not live: no journal, no periodic rescans, no minutes (nothing is followed). A drive is
        // refreshed by a rebuild, a folder by a rescan; a rescan already running finishes.
        if !self.live {
            let asked = std::mem::take(&mut self.refresh);
            match &self.backend.source {
                #[cfg(windows)]
                Source::Ntfs { .. } => {
                    if asked {
                        self.engine.apply([sm_core::Change::LostSync { reason: "refresh".into() }], now);
                    }
                    return Ok(events);
                }
                Source::Scan { .. } => {
                    if asked {
                        self.next_rescan = 0;
                    } else if self.scan_job.is_none() {
                        return Ok(events);
                    }
                }
            }
        }
        match &mut self.backend.source {
            #[cfg(windows)]
            Source::Ntfs { vol, tail, .. } => {
                use sm_ntfs::resolve::NtfsResolver;
                use sm_ntfs::win::{poll_journal, LiveRecords, Poll};
                match poll_journal(tail, vol)? {
                    Poll::Records(recs) => {
                        if !recs.is_empty() {
                            let mut changes = Vec::with_capacity(recs.len() * 2);
                            for r in &recs {
                                sm_ntfs::usn::translate(r, &mut changes);
                            }
                            tracing::debug!(records = recs.len(), changes = changes.len(), next_usn = tail.next_usn, "poll");
                            self.engine.apply(changes, now);
                        }
                    }
                    Poll::Lost(reason) => self.engine.apply([sm_core::Change::LostSync { reason }], now),
                }
                let s = self.engine.resolve_due(&mut NtfsResolver(LiveRecords(vol)), now);
                if s.resolved + s.gone + s.errors > 0 {
                    tracing::debug!(
                        resolved = s.resolved,
                        gone = s.gone,
                        errors = s.errors,
                        pending = self.engine.pending_len(),
                        "resolve"
                    );
                }
            }
            Source::Scan { .. } => {
                if self.scan_job.as_ref().is_some_and(|j| j.handle.is_finished()) {
                    let job = self.scan_job.take().expect("checked");
                    let fresh = job.handle.join().map_err(|_| anyhow::anyhow!("rescan thread panicked"))??;
                    let changes = diff(&self.engine.index, &fresh.index);
                    tracing::info!(
                        ms = job.started.elapsed().as_millis() as u64,
                        changes = changes.len(),
                        nodes = fresh.index.len(),
                        errors = fresh.stats.errors,
                        catch_up = job.catch_up.is_some(),
                        "rescan"
                    );
                    // Applied with the clock of now: the diff is what the tree looks like now.
                    let now = self.now_ms();
                    match job.catch_up {
                        Some(r) => {
                            self.engine.begin_catch_up();
                            self.engine.apply(changes, now);
                            let away = self.engine.end_catch_up(None, now);
                            events.push(self.caught_up(&away, &r, job.started));
                        }
                        None => self.engine.apply(changes, now),
                    }
                    // Real modification times from the scan. A catch-up does not stamp what
                    // changed while away, so without this a build made then looked idle for
                    // as long as the app was closed.
                    for n in fresh.index.iter() {
                        if n.touched != 0 {
                            self.engine.index.set_touched(n.id, n.touched);
                        }
                    }
                    // Schedule from the end of the scan, so slow scans do not run back to back.
                    self.next_rescan = self.now_ms() + self.rescan_secs * 1000;
                } else if self.scan_job.is_none() && now >= self.next_rescan {
                    self.start_scan(None);
                }
            }
        }

        let t = unix_now();
        while t >= self.next_minute {
            let pending = self.engine.pending_len();
            let total = self.engine.index.total();
            let b = self.engine.close_minute(self.next_minute);
            let (start_ts, physical, changes, resolves) = (b.start, b.physical, b.changes, b.resolves);
            let sample = space::disk_space(&self.target).ok().map(|(tot, f)| tot - f);
            let used_delta = match (sample, self.used.back()) {
                (Some(u), Some((_, prev))) => Some(u as i64 - *prev as i64),
                _ => None,
            };
            if let Some(u) = sample {
                self.used.push_back((self.next_minute, u));
                while self.used.len() > 24 * 60 + 1 {
                    self.used.pop_front();
                }
            }
            let unexplained = used_delta.filter(|_| self.target.whole_volume()).map(|d| d - physical);
            tracing::info!(
                minute = start_ts,
                physical,
                changes,
                resolves,
                pending,
                total,
                used = sample.unwrap_or(0),
                used_delta = used_delta.unwrap_or(0),
                unexplained = unexplained.unwrap_or(0),
                "minute"
            );
            events.push(MonitorEvent::Minute { start: start_ts, physical, changes, pending, used: sample, used_delta, unexplained });
            self.next_minute += 60;
        }
        Ok(events)
    }

    /// `(used now, used change over the last `window` minutes)` for whole volumes, given the
    /// current `(total, free)`.
    pub fn used_window(&self, window: usize, space_now: Option<(u64, u64)>) -> Option<(u64, i64)> {
        let (tot, f) = space_now.filter(|_| self.target.whole_volume())?;
        let u = tot - f;
        let since = unix_now() - window as i64 * 60;
        let base = self.used.iter().find(|(m, _)| *m >= since).or(self.used.front())?;
        Some((u, u as i64 - base.1 as i64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steps until `done` (rescans run on a thread); returns the events of the last step.
    fn step_until(m: &mut Monitor, done: impl Fn(&Monitor, &[MonitorEvent]) -> bool) -> Vec<MonitorEvent> {
        let t0 = Instant::now();
        loop {
            let ev = m.step().unwrap();
            if done(m, &ev) {
                return ev;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "timed out");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The loop does not wait for a rescan: steps return at once while it runs.
    #[test]
    fn rescans_do_not_block_steps() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..200 {
            std::fs::write(d.path().join(format!("f{i}")), b"x").unwrap();
        }
        let target = Target::Path(d.path().to_path_buf());
        let data = tempfile::tempdir().unwrap();
        std::env::set_var("SPACEMONITOR_INDEX_DIR", data.path());
        let mut m = Monitor::open(&target, Vec::new(), 3600, None).unwrap();
        m.rescan_now();
        m.step().unwrap();
        assert!(m.scanning(), "the rescan runs in the background");
        step_until(&mut m, |m, _| !m.scanning());
    }

    /// A folder target reopened from its snapshot shows the saved index at once, and the
    /// changes made meanwhile come as `CaughtUp`, not as growth of the current minute.
    #[test]
    fn snapshot_restores_and_catches_up() {
        let d = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        // Keep the test's snapshots away from the user's.
        std::env::set_var("SPACEMONITOR_INDEX_DIR", data.path());
        std::fs::create_dir(d.path().join("build")).unwrap();
        std::fs::write(d.path().join("build/a.bin"), vec![1u8; 1 << 16]).unwrap();
        let target = Target::Path(d.path().to_path_buf());
        let total0 = {
            let m = Monitor::open(&target, Vec::new(), 3600, None).unwrap();
            assert!(!m.catching_up());
            assert!(m.save_snapshot().unwrap().is_some());
            m.engine.index.total()
        };
        std::fs::write(d.path().join("build/b.bin"), vec![1u8; 1 << 20]).unwrap();
        let mut m = Monitor::open(&target, Vec::new(), 3600, None).unwrap();
        assert!(m.catching_up());
        assert_eq!(m.engine.index.total(), total0, "the saved index, before catching up");
        assert!(m.save_snapshot().unwrap().is_none(), "no save while catching up");
        let ev = step_until(&mut m, |_, ev| ev.iter().any(|e| matches!(e, MonitorEvent::CaughtUp { .. })));
        let Some(MonitorEvent::CaughtUp { physical, culprit, .. }) = ev.into_iter().find(|e| matches!(e, MonitorEvent::CaughtUp { .. })) else { panic!() };
        assert!(physical >= 1 << 20, "{physical}");
        assert!(culprit.is_some_and(|(p, _)| p.contains("build")));
        assert!(!m.catching_up());
        assert_eq!(m.engine.window(5).physical, 0, "not growth of this minute");
        assert!(m.engine.index.total() > total0);
        // The file written while away carries its real modification time, so the folder
        // does not look idle since the snapshot.
        let b = m.engine.index.iter().find(|n| n.name == "b.bin").unwrap();
        let now_min = sm_core::Touched::from_unix_secs(unix_now());
        assert!(b.touched != 0 && now_min.saturating_sub(b.touched) <= 2, "{} vs {now_min}", b.touched);
    }

    #[test]
    fn scan_monitor_sees_growth_after_rescan() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("build")).unwrap();
        let target = Target::Path(d.path().to_path_buf());
        let mut m = Monitor::open(&target, Vec::new(), 3600, None).unwrap();
        assert!(m.step().unwrap().iter().all(|e| matches!(e, MonitorEvent::Minute { .. })));
        std::fs::write(d.path().join("build/out.bin"), vec![1u8; 1 << 20]).unwrap();
        m.rescan_now();
        step_until(&mut m, |m, _| m.engine.window(5).physical >= 1 << 20);
        let w = m.engine.window(5);
        assert!(w.physical >= 1 << 20, "growth {}", w.physical);
        let c = m.engine.culprit(&w, 0.8);
        let (id, _) = *c.chain.last().unwrap();
        let (prefix, sep) = target.path_style();
        assert!(m.engine.index.path(id, &prefix, sep).ends_with("out.bin"));
    }

    /// Not live (a snapshot): periodic rescans stop; the index changes only when a
    /// refresh is asked for.
    #[test]
    fn a_frozen_monitor_changes_only_on_refresh() {
        let d = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::env::set_var("SPACEMONITOR_INDEX_DIR", data.path());
        let target = Target::Path(d.path().to_path_buf());
        // A rescan every second if it were live.
        let mut m = Monitor::open(&target, Vec::new(), 1, None).unwrap();
        m.set_live(false);
        let total0 = m.engine.index.total();
        std::fs::write(d.path().join("new.bin"), vec![1u8; 1 << 20]).unwrap();
        for _ in 0..40 {
            m.step().unwrap();
            assert!(!m.scanning(), "no periodic rescan while frozen");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(m.engine.index.total(), total0);
        m.rescan_now();
        step_until(&mut m, |m, _| m.engine.index.total() >= total0 + (1 << 20));
    }
}
