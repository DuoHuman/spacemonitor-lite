//! Index construction for a target and the live change source that follows it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[cfg(not(windows))]
use anyhow::bail;
use anyhow::{Context, Result};
use sm_core::Index;
use sm_scan::{scan, ScanOptions, ScanStats};

use crate::target::Target;

/// Progress of an index build, readable from another thread.
#[derive(Debug, Default)]
pub struct Progress {
    /// MFT records (NTFS) or directory entries (scan) processed so far.
    pub done: AtomicU64,
    /// Expected `done` at the end; 0 = unknown (scan).
    pub total: AtomicU64,
}

impl Progress {
    pub fn get(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

/// A live source of changes after bootstrap.
pub enum Source {
    #[cfg(windows)]
    Ntfs {
        vol: sm_ntfs::win::Volume,
        tail: sm_ntfs::win::JournalTail,
        stats: sm_ntfs::bootstrap::BootstrapStats,
        /// Maximum size of the USN journal in bytes.
        journal_max: u64,
    },
    Scan {
        root: PathBuf,
        opts: ScanOptions,
        stats: ScanStats,
    },
}

pub struct Backend {
    pub source: Source,
    index: Option<Index>,
    /// Set when the index came from a snapshot and has to catch up.
    pub restored: Option<Restored>,
}

/// An index loaded from a snapshot instead of being built.
#[derive(Clone, Debug)]
pub struct Restored {
    /// Unix seconds the snapshot reflects.
    pub saved_unix: i64,
    /// Files whose size was still to be re-read when it was saved.
    pub pending: Vec<sm_core::FileId>,
    /// Time to load it.
    pub load_ms: u64,
}

impl Backend {
    pub fn open(target: &Target, exclude: Vec<PathBuf>) -> Result<Self> {
        Self::open_with(target, exclude, None)
    }

    /// Loads the saved index of `target` when it is still usable, otherwise builds it like
    /// [`Backend::open_with`]. A restored backend has `restored` set: its index is as of the
    /// snapshot and must catch up (journal replay or rescan, see `Monitor`).
    pub fn open_cached(target: &Target, exclude: Vec<PathBuf>, progress: Option<Arc<Progress>>) -> Result<Self> {
        match Self::restore(target, &exclude) {
            Ok(Some(b)) => return Ok(b),
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(target = %target.label(), error = %format!("{e:#}"), "snapshot_unusable");
                crate::snapshot::remove(target);
            }
        }
        Self::open_with(target, exclude, progress)
    }

    fn restore(target: &Target, exclude: &[PathBuf]) -> Result<Option<Self>> {
        use crate::snapshot::{load, path_for, SourceState};
        let t0 = Instant::now();
        let path = path_for(target);
        let Some((meta, index)) = load(&path, target)? else { return Ok(None) };
        let load_ms = t0.elapsed().as_millis() as u64;
        let restored = Restored { saved_unix: meta.saved_unix, pending: meta.pending.clone(), load_ms };
        let source = match (target, &meta.source) {
            #[cfg(windows)]
            (Target::Drive(c), SourceState::Ntfs { journal_id, next_usn }) => {
                // No rights or no journal right now: build as usual, keep the snapshot for a
                // start that can use it.
                let vol = match sm_ntfs::win::Volume::open(*c) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::info!(error = %format!("{e:#}"), "snapshot_volume_unavailable");
                        return Ok(None);
                    }
                };
                let j = match vol.query_journal() {
                    Ok(j) => j,
                    Err(e) => {
                        tracing::info!(error = %format!("{e:#}"), "snapshot_journal_unavailable");
                        return Ok(None);
                    }
                };
                // Another journal (recreated, another volume) or one that no longer holds
                // the saved position: the changes in between are unknown.
                if j.id != *journal_id || *next_usn < j.first_usn || *next_usn > j.next_usn {
                    tracing::info!(saved_id = journal_id, id = j.id, saved_usn = next_usn, first_usn = j.first_usn, "snapshot_journal_gone");
                    return Ok(None);
                }
                Source::Ntfs {
                    vol,
                    tail: sm_ntfs::win::JournalTail::new(j.id, *next_usn),
                    stats: Default::default(),
                    journal_max: j.max_size,
                }
            }
            (Target::Path(p), SourceState::Scan) => Source::Scan {
                root: p.clone(),
                opts: ScanOptions { one_filesystem: true, exclude: exclude.to_vec(), ..ScanOptions::default() },
                stats: Default::default(),
            },
            _ => return Ok(None),
        };
        tracing::info!(
            target = %target.label(),
            path = %path.display(),
            nodes = index.len(),
            total = index.total(),
            age_s = crate::unix_now() - meta.saved_unix,
            ms = load_ms,
            "snapshot_loaded"
        );
        Ok(Some(Self { source, index: Some(index), restored: Some(restored) }))
    }

    /// Like [`Backend::open`], reporting progress into `progress`.
    pub fn open_with(target: &Target, exclude: Vec<PathBuf>, progress: Option<Arc<Progress>>) -> Result<Self> {
        match target {
            Target::Drive(c) => open_ntfs(*c, progress),
            Target::Path(p) => {
                let counter = progress.as_ref().map(|_| Arc::new(AtomicU64::new(0)));
                let opts = ScanOptions { one_filesystem: true, exclude, progress: counter.clone(), ..ScanOptions::default() };
                let t0 = Instant::now();
                // Mirror the scanner's counter into `progress` while it runs.
                let stop = AtomicU64::new(0);
                let r = std::thread::scope(|s| {
                    if let (Some(c), Some(p)) = (&counter, &progress) {
                        let stop = &stop;
                        s.spawn(move || {
                            while stop.load(Ordering::Relaxed) == 0 {
                                p.done.store(c.load(Ordering::Relaxed), Ordering::Relaxed);
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                        });
                    }
                    let r = scan(p, &opts);
                    stop.store(1, Ordering::Relaxed);
                    r
                })
                .with_context(|| format!("scanning {}", p.display()))?;
                let s = &r.stats;
                tracing::info!(
                    root = %p.display(),
                    ms = t0.elapsed().as_millis() as u64,
                    files = s.files,
                    dirs = s.dirs,
                    symlinks = s.symlinks,
                    hard_links = s.hard_links,
                    other_fs = s.other_fs,
                    errors = s.errors,
                    total = r.index.total(),
                    "scan"
                );
                // The live rescans need no progress reporting.
                let opts = ScanOptions { progress: None, ..opts };
                Ok(Self { source: Source::Scan { root: p.clone(), opts, stats: r.stats }, index: Some(r.index), restored: None })
            }
        }
    }

    pub fn index(&self) -> &Index {
        self.index.as_ref().expect("index not taken")
    }

    pub fn take_index(&mut self) -> Index {
        self.index.take().expect("index not taken")
    }

    /// Maximum USN journal size, for NTFS targets.
    pub fn journal_max(&self) -> Option<u64> {
        match &self.source {
            #[cfg(windows)]
            Source::Ntfs { journal_max, .. } => Some(*journal_max),
            Source::Scan { .. } => None,
        }
    }

    pub fn stats_line(&self) -> String {
        match &self.source {
            #[cfg(windows)]
            Source::Ntfs { stats, .. } => format!(
                "MFT records {}  in use {}  files {}  dirs {}  extensions {}  nameless {}  unreadable {}  corrupt {}",
                stats.records, stats.in_use, stats.files, stats.dirs, stats.extensions, stats.nameless, stats.unreadable, stats.corrupt
            ),
            Source::Scan { stats, .. } => format!(
                "files {}  dirs {}  symlinks {}  hard links {}  other fs {}  errors {}",
                stats.files, stats.dirs, stats.symlinks, stats.hard_links, stats.other_fs, stats.errors
            ),
        }
    }
}

#[cfg(windows)]
fn open_ntfs(letter: char, progress: Option<Arc<Progress>>) -> Result<Backend> {
    use sm_ntfs::bootstrap::Bootstrap;
    use sm_ntfs::win::{mft_layout, read_mft, JournalTail, Volume};
    let vol = Volume::open(letter)?;
    let b = &vol.boot;
    tracing::info!(
        volume = %format!("{letter}:"),
        sector = b.bytes_per_sector,
        cluster = b.bytes_per_cluster,
        record = b.record_size,
        size = b.volume_bytes(),
        mft_lcn = b.mft_lcn,
        "volume"
    );
    // Position the journal tail *before* reading the MFT, so changes made during the read
    // are replayed afterwards (replays are idempotent).
    let j = vol
        .query_journal()
        .with_context(|| format!("no active USN journal on {letter}: (create one with `sm journal {letter}: --ensure-mb 512`)"))?;
    tracing::info!(id = j.id, first_usn = j.first_usn, next_usn = j.next_usn, max_size = j.max_size, delta = j.allocation_delta, "journal");
    let layout = mft_layout(&vol)?;
    tracing::info!(runs = layout.runs.len(), valid_len = layout.valid_len, records = layout.records(), "mft_layout");
    if let Some(p) = &progress {
        p.total.store(layout.records(), Ordering::Relaxed);
    }
    let t0 = Instant::now();
    let mut boot = Bootstrap::new();
    let visited = read_mft(&vol, &layout, |no, buf| {
        boot.feed(no, buf);
        if no % 4096 == 0 {
            if let Some(p) = &progress {
                p.done.store(no, Ordering::Relaxed);
            }
        }
    })?;
    let read_ms = t0.elapsed().as_millis() as u64;
    let t1 = Instant::now();
    let (index, stats) = boot.finish();
    if let Some(p) = &progress {
        p.done.store(layout.records(), Ordering::Relaxed);
    }
    let mb_s = layout.valid_len as f64 / 1_048_576.0 / (read_ms.max(1) as f64 / 1000.0);
    tracing::info!(
        visited,
        read_ms,
        finish_ms = t1.elapsed().as_millis() as u64,
        mb_per_s = mb_s as u64,
        records = stats.records,
        in_use = stats.in_use,
        files = stats.files,
        dirs = stats.dirs,
        extensions = stats.extensions,
        nameless = stats.nameless,
        unreadable = stats.unreadable,
        corrupt = stats.corrupt,
        total = index.total(),
        "mft"
    );
    Ok(Backend {
        source: Source::Ntfs { vol, tail: JournalTail::new(j.id, j.next_usn), stats, journal_max: j.max_size },
        index: Some(index),
        restored: None,
    })
}

#[cfg(not(windows))]
fn open_ntfs(_letter: char, _progress: Option<Arc<Progress>>) -> Result<Backend> {
    bail!("drive targets are Windows-only; pass a directory path")
}
