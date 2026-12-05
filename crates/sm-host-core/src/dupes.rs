//! Duplicate files on the live file system: candidate groups from `sm_core::dupes`,
//! confirmed by content.
//!
//! Pipeline per candidate group (groups with the most potentially wasted bytes first):
//! 1. metadata: skip cloud placeholders / offline files (never read: reading downloads them),
//!    reparse points and symlinks, files whose size changed since the index was built;
//!    collapse hard links (same volume + file index / dev + inode) into one file;
//! 2. partial hash: xxh3-128 of the first and last 64 KiB;
//! 3. full hash, only for files whose partial hashes still collide.
//!
//! Read-only: files are opened for reading (or with no access at all for metadata); nothing
//! is ever written, renamed or deleted.
//!
//! [`plan`] needs the index and is fast; [`confirm`] owns its input and does the I/O, so a
//! UI can take a plan under its index lock and hash on a worker thread.
//!
//! Spec: `docs/specs/dupes.md`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sm_core::dupes::{self, Key, Mode};
use sm_core::{FileId, Index};
use xxhash_rust::xxh3::Xxh3Default;

use crate::target::Target;

/// Bytes hashed from each end of a file in the partial stage.
pub const PARTIAL: u64 = 64 << 10;
/// Read buffer of the full stage.
pub const BUF: usize = 1 << 20;
/// Error samples kept in a [`Report`].
pub const MAX_ERROR_SAMPLES: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    /// Smallest allocated size considered (default 1 MiB).
    pub min_size: u64,
    /// Stop after reading this many bytes; groups not confirmed by then are not reported.
    pub budget: Option<u64>,
}

impl Default for Options {
    fn default() -> Self {
        Self { mode: Mode::Hash, min_size: dupes::DEFAULT_MIN_SIZE, budget: None }
    }
}

/// One file of a candidate group, detached from the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandFile {
    pub id: FileId,
    pub path: String,
    /// Logical size recorded in the index.
    pub size: u64,
    /// [`sm_core::Touched`] minutes, 0 = unknown.
    pub touched: u32,
}

/// A candidate group from the index, with paths resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub key: Key,
    pub size: u64,
    pub files: Vec<CandFile>,
}

/// Candidate groups of `ix`, most potentially wasted bytes first. Cheap (no I/O).
pub fn plan(ix: &Index, target: &Target, opts: &Options) -> Vec<Candidate> {
    let (prefix, sep) = target.path_style();
    let core = dupes::Options { mode: opts.mode, min_size: opts.min_size };
    dupes::candidates(ix, &core)
        .into_iter()
        .map(|g| Candidate {
            files: g
                .members
                .iter()
                .map(|m| CandFile { id: m.id, path: ix.path(m.id, &prefix, sep), size: m.size, touched: m.touched })
                .collect(),
            key: g.key,
            size: g.size,
        })
        .collect()
}

/// Every file of `ix` at or above the minimum size, by key, singletons included: one drive's
/// share of a search across drives (see [`merge`]). Cheap (no I/O).
pub fn keyed(ix: &Index, target: &Target, opts: &Options) -> std::collections::HashMap<Key, Vec<CandFile>> {
    let (prefix, sep) = target.path_style();
    let mut map: std::collections::HashMap<Key, Vec<CandFile>> = std::collections::HashMap::new();
    for n in ix.iter() {
        if n.is_dir || n.sizes.logical == 0 || n.sizes.allocated < opts.min_size {
            continue;
        }
        let key = match opts.mode {
            Mode::Hash | Mode::Size => Key::Size(n.sizes.logical),
            Mode::ByName => Key::NameSize(n.name.to_lowercase(), n.sizes.logical),
            Mode::NameOnly => Key::Name(n.name.to_lowercase()),
        };
        map.entry(key).or_default().push(CandFile { id: n.id, path: ix.path(n.id, &prefix, sep), size: n.sizes.logical, touched: n.touched });
    }
    map
}

/// Candidate groups across drives: files with the same key on any of them, most potentially
/// wasted bytes first. Hard links are told apart later by volume and file index.
pub fn merge(parts: Vec<std::collections::HashMap<Key, Vec<CandFile>>>) -> Vec<Candidate> {
    let mut all: std::collections::HashMap<Key, Vec<CandFile>> = std::collections::HashMap::new();
    for part in parts {
        for (k, v) in part {
            all.entry(k).or_default().extend(v);
        }
    }
    let mut out: Vec<Candidate> = all
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .map(|(key, mut files)| {
            files.sort_by(|a, b| a.path.cmp(&b.path));
            let size = files.iter().map(|f| f.size).max().unwrap_or(0);
            Candidate { key, size, files }
        })
        .collect();
    out.sort_by(|a, b| (b.size * (b.files.len() as u64 - 1)).cmp(&(a.size * (a.files.len() as u64 - 1))).then_with(|| a.files[0].path.cmp(&b.files[0].path)));
    out
}

/// Stage of a running [`confirm`], see [`Progress::stage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Idle,
    /// Reading file attributes and identities.
    Metadata,
    /// Reading contents.
    Hashing,
    Done,
}

/// Live counters of a [`confirm`] run; poll them from another thread.
///
/// `files_total` is known when the run starts (all candidate files) and `files_done` reaches
/// it at the end (unless cancelled). `bytes_total` is the bytes planned so far: it starts as
/// the partial reads and grows when files enter the full-hash stage.
#[derive(Debug, Default)]
pub struct Progress {
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    pub bytes_total: AtomicU64,
    pub bytes_done: AtomicU64,
    stage: AtomicU8,
}

impl Progress {
    pub fn stage(&self) -> Stage {
        match self.stage.load(Ordering::Relaxed) {
            1 => Stage::Metadata,
            2 => Stage::Hashing,
            3 => Stage::Done,
            _ => Stage::Idle,
        }
    }

    fn set_stage(&self, s: Stage) {
        let v = match s {
            Stage::Idle => 0,
            Stage::Metadata => 1,
            Stage::Hashing => 2,
            Stage::Done => 3,
        };
        self.stage.store(v, Ordering::Relaxed);
    }

    /// `files_done / files_total` in 0..=1.
    pub fn fraction(&self) -> f32 {
        let t = self.files_total.load(Ordering::Relaxed);
        if t == 0 {
            return if self.stage() == Stage::Done { 1.0 } else { 0.0 };
        }
        (self.files_done.load(Ordering::Relaxed) as f32 / t as f32).min(1.0)
    }
}

/// Progress and cancellation shared with the caller.
#[derive(Clone, Debug, Default)]
pub struct Control {
    pub progress: Arc<Progress>,
    /// Set to stop as soon as possible (checked between 1 MiB reads).
    pub cancel: Arc<AtomicBool>,
}

/// A set of files with the same content (or the same metadata in the unconfirmed modes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupGroup {
    /// Logical size of the largest member (all members for size-based modes).
    pub size: u64,
    /// xxh3-128 of the whole content; `None` in the metadata-only modes.
    pub hash: Option<u128>,
    /// One path per distinct file (hard-linked names are collapsed), sorted.
    pub paths: Vec<String>,
    /// Ids of `paths`, same order.
    pub ids: Vec<FileId>,
    /// Sizes of `paths`, same order (differ only in [`Mode::NameOnly`]).
    pub sizes: Vec<u64>,
    /// Bytes freed by keeping one copy (the largest).
    pub wasted: u64,
    /// Newest and oldest activity of the members ([`sm_core::Touched`] minutes, 0 = unknown).
    pub newest: u32,
    pub oldest: u32,
    /// Copies that share their blocks on disk (block clone on ReFS / Dev Drive): the same
    /// non-zero number for copies with the same clusters, 0 for a copy with its own. Empty
    /// when not checked (metadata-only modes, other systems).
    pub shared: Vec<u32>,
}

impl DupGroup {
    pub fn hash_hex(&self) -> Option<String> {
        self.hash.map(|h| format!("{h:032x}"))
    }
}

/// Names that are hard links of one file. They share storage: not duplicates, no waste.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkSet {
    pub size: u64,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub mode: Mode,
    /// Most wasted bytes first.
    pub groups: Vec<DupGroup>,
    pub hard_links: Vec<LinkSet>,
    /// Candidate groups and files from the index.
    pub candidate_groups: usize,
    pub candidate_files: usize,
    /// Bytes read and files opened for hashing.
    pub hashed_bytes: u64,
    pub files_hashed: u64,
    /// Cloud placeholders and offline files, never read.
    pub skipped_cloud: u64,
    /// Symlinks and other reparse points.
    pub skipped_reparse: u64,
    /// Files optimised by Windows data deduplication: their data lives in a shared chunk
    /// store, so a copy of them frees little or nothing; never read.
    pub skipped_dedup: u64,
    /// Bytes that look duplicated but share their blocks on disk (block clone): not wasted.
    pub shared_bytes: u64,
    /// Gone, no longer a file, or size changed since the index was built.
    pub skipped_changed: u64,
    /// Unreadable files (access denied, sharing violation, I/O error).
    pub errors: u64,
    /// `(path, error)`, at most [`MAX_ERROR_SAMPLES`].
    pub error_samples: Vec<(String, String)>,
    pub cancelled: bool,
    pub budget_hit: bool,
    /// Candidate groups left unconfirmed because of cancellation or the budget.
    pub unconfirmed_groups: usize,
    pub elapsed: Duration,
}

impl Report {
    pub fn wasted(&self) -> u64 {
        self.groups.iter().map(|g| g.wasted).sum()
    }

    /// True if every candidate group was examined.
    pub fn complete(&self) -> bool {
        !self.cancelled && !self.budget_hit
    }
}

/// [`plan`] + [`confirm`].
pub fn run(ix: &Index, target: &Target, opts: &Options, ctl: &Control) -> Report {
    let t0 = Instant::now();
    let mut r = confirm(plan(ix, target, opts), opts, ctl);
    r.elapsed = t0.elapsed();
    r
}

/// Why a file was left out.
enum Skip {
    /// Cloud placeholder or offline file (no such notion on Linux).
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    Cloud,
    Reparse,
    /// Windows data deduplication (reparse tag `IO_REPARSE_TAG_DEDUP`).
    #[cfg_attr(not(windows), allow(dead_code))]
    Dedup,
    Changed,
    Error(io::Error),
    /// Cancelled or budget exhausted.
    Stop,
}

impl From<io::Error> for Skip {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => Skip::Changed,
            _ => Skip::Error(e),
        }
    }
}

/// Identity of the storage behind a name: (volume serial, file index) / (dev, inode).
type Ident = (u64, u64);

struct Hasher<'a> {
    ctl: &'a Control,
    budget: Option<u64>,
    buf: Vec<u8>,
    read: u64,
    files: u64,
    budget_hit: bool,
}

impl Hasher<'_> {
    fn stopped(&self) -> bool {
        self.budget_hit || self.ctl.cancel.load(Ordering::Relaxed)
    }

    /// Accounts a read of `n` bytes, refusing it if it would exceed the budget.
    fn take(&mut self, n: u64) -> Result<(), Skip> {
        if self.ctl.cancel.load(Ordering::Relaxed) {
            return Err(Skip::Stop);
        }
        if let Some(b) = self.budget {
            if self.read + n > b {
                self.budget_hit = true;
                return Err(Skip::Stop);
            }
        }
        Ok(())
    }

    fn done(&mut self, n: u64) {
        self.read += n;
        self.ctl.progress.bytes_done.fetch_add(n, Ordering::Relaxed);
    }

    fn read_exact_at(&mut self, f: &mut File, off: u64, len: usize, h: &mut Xxh3Default) -> Result<(), Skip> {
        self.take(len as u64)?;
        f.seek(SeekFrom::Start(off))?;
        let buf = &mut self.buf[..len];
        f.read_exact(buf).map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { Skip::Changed } else { Skip::from(e) })?;
        h.update(buf);
        self.done(len as u64);
        Ok(())
    }

    /// First and last [`PARTIAL`] bytes; the whole file when it is at most twice that, in
    /// which case the result is the full hash.
    fn partial(&mut self, path: &str, size: u64) -> Result<u128, Skip> {
        let mut f = sys::open_read(path)?;
        self.files += 1;
        let mut h = Xxh3Default::new();
        if size <= 2 * PARTIAL {
            self.read_exact_at(&mut f, 0, size as usize, &mut h)?;
        } else {
            self.read_exact_at(&mut f, 0, PARTIAL as usize, &mut h)?;
            self.read_exact_at(&mut f, size - PARTIAL, PARTIAL as usize, &mut h)?;
        }
        Ok(h.digest128())
    }

    /// Whole content, sequentially in [`BUF`] chunks. The size must still match.
    fn full(&mut self, path: &str, size: u64) -> Result<u128, Skip> {
        let mut f = sys::open_read(path)?;
        let mut h = Xxh3Default::new();
        let mut total = 0u64;
        loop {
            // One byte past the expected end detects a file that grew.
            let want = (size - total + 1).min(BUF as u64) as usize;
            self.take(want as u64)?;
            let n = match f.read(&mut self.buf[..want]) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if n == 0 {
                break;
            }
            h.update(&self.buf[..n]);
            total += n as u64;
            self.done(n as u64);
            if total > size {
                return Err(Skip::Changed);
            }
        }
        if total != size {
            return Err(Skip::Changed);
        }
        Ok(h.digest128())
    }
}

/// Confirms candidate groups. Runs until done, cancelled or out of budget; never panics on
/// file system errors (they are counted in the report).
pub fn confirm(cands: Vec<Candidate>, opts: &Options, ctl: &Control) -> Report {
    let t0 = Instant::now();
    let p = &ctl.progress;
    let mut r = Report {
        mode: opts.mode,
        candidate_groups: cands.len(),
        candidate_files: cands.iter().map(|c| c.files.len()).sum(),
        ..Default::default()
    };
    p.files_total.store(r.candidate_files as u64, Ordering::Relaxed);
    p.files_done.store(0, Ordering::Relaxed);
    p.bytes_done.store(0, Ordering::Relaxed);
    let hashing = opts.mode == Mode::Hash;
    let planned: u64 = if hashing { cands.iter().flat_map(|c| &c.files).map(|f| f.size.min(2 * PARTIAL)).sum() } else { 0 };
    p.bytes_total.store(planned, Ordering::Relaxed);
    p.set_stage(if hashing { Stage::Hashing } else { Stage::Metadata });

    let mut hs =
        Hasher { ctl, budget: opts.budget, buf: if hashing { vec![0u8; BUF] } else { Vec::new() }, read: 0, files: 0, budget_hit: false };
    for (gi, c) in cands.iter().enumerate() {
        if hs.stopped() {
            r.unconfirmed_groups = cands.len() - gi;
            break;
        }
        // 1. metadata and hard links.
        let mut uniq: Vec<&CandFile> = Vec::new();
        let mut by_ident: HashMap<Ident, usize> = HashMap::new();
        let mut names: Vec<Vec<&str>> = Vec::new();
        for f in &c.files {
            match sys::probe(&f.path, f.size) {
                Ok(ident) => match by_ident.get(&ident) {
                    Some(&i) => {
                        names[i].push(&f.path);
                        p.files_done.fetch_add(1, Ordering::Relaxed);
                        if hashing {
                            p.bytes_total.fetch_sub(f.size.min(2 * PARTIAL), Ordering::Relaxed);
                        }
                    }
                    None => {
                        by_ident.insert(ident, uniq.len());
                        uniq.push(f);
                        names.push(vec![&f.path]);
                    }
                },
                Err(s) => {
                    count_skip(&mut r, s, &f.path);
                    p.files_done.fetch_add(1, Ordering::Relaxed);
                    if hashing {
                        p.bytes_total.fetch_sub(f.size.min(2 * PARTIAL), Ordering::Relaxed);
                    }
                }
            }
        }
        for n in names.iter().filter(|n| n.len() > 1) {
            let mut paths: Vec<String> = n.iter().map(|s| s.to_string()).collect();
            paths.sort();
            r.hard_links.push(LinkSet { size: c.size, paths });
        }
        if uniq.len() < 2 {
            p.files_done.fetch_add(uniq.len() as u64, Ordering::Relaxed);
            if hashing {
                p.bytes_total.fetch_sub(uniq.iter().map(|f| f.size.min(2 * PARTIAL)).sum(), Ordering::Relaxed);
            }
            continue;
        }
        if !hashing {
            p.files_done.fetch_add(uniq.len() as u64, Ordering::Relaxed);
            r.groups.push(group(&uniq, None));
            continue;
        }

        // 2. partial hashes.
        let mut stop = false;
        let mut by_partial: HashMap<u128, Vec<&CandFile>> = HashMap::new();
        for f in &uniq {
            match hs.partial(&f.path, f.size) {
                Ok(h) => by_partial.entry(h).or_default().push(f),
                Err(Skip::Stop) => {
                    stop = true;
                    break;
                }
                Err(s) => {
                    count_skip(&mut r, s, &f.path);
                    p.files_done.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if stop {
            r.unconfirmed_groups = cands.len() - gi;
            break;
        }
        let mut buckets: Vec<(u128, Vec<&CandFile>)> = by_partial.into_iter().collect();
        buckets.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, b) in &buckets {
            if b.len() < 2 {
                p.files_done.fetch_add(b.len() as u64, Ordering::Relaxed);
            }
        }

        // 3. full hashes for files still colliding (small files are already fully hashed).
        let small = c.size <= 2 * PARTIAL;
        let mut confirmed: Vec<(u128, Vec<&CandFile>)> = Vec::new();
        for (h, b) in buckets.into_iter().filter(|(_, b)| b.len() >= 2) {
            if small {
                p.files_done.fetch_add(b.len() as u64, Ordering::Relaxed);
                confirmed.push((h, b));
                continue;
            }
            p.bytes_total.fetch_add(b.iter().map(|f| f.size).sum(), Ordering::Relaxed);
            let mut by_full: HashMap<u128, Vec<&CandFile>> = HashMap::new();
            for f in b {
                match hs.full(&f.path, f.size) {
                    Ok(h) => {
                        by_full.entry(h).or_default().push(f);
                        p.files_done.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(Skip::Stop) => {
                        stop = true;
                        break;
                    }
                    Err(s) => {
                        count_skip(&mut r, s, &f.path);
                        p.files_done.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            if stop {
                break;
            }
            confirmed.extend(by_full.into_iter().filter(|(_, v)| v.len() >= 2));
        }
        if stop {
            // Partial collisions of this group stay unconfirmed: never reported.
            r.unconfirmed_groups = cands.len() - gi;
            break;
        }
        for (h, v) in confirmed {
            let g = group(&v, Some(h));
            r.shared_bytes += shared_saving(&g);
            r.groups.push(g);
        }
    }

    r.groups.sort_by(|a, b| b.wasted.cmp(&a.wasted).then(b.size.cmp(&a.size)).then_with(|| a.paths.cmp(&b.paths)));
    r.hard_links.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.paths.cmp(&b.paths)));
    r.hashed_bytes = hs.read;
    r.files_hashed = hs.files;
    r.budget_hit = hs.budget_hit;
    r.cancelled = ctl.cancel.load(Ordering::Relaxed) && r.unconfirmed_groups > 0;
    r.elapsed = t0.elapsed();
    p.set_stage(Stage::Done);
    r
}

fn count_skip(r: &mut Report, s: Skip, path: &str) {
    match s {
        Skip::Cloud => r.skipped_cloud += 1,
        Skip::Reparse => r.skipped_reparse += 1,
        Skip::Dedup => r.skipped_dedup += 1,
        Skip::Changed | Skip::Stop => r.skipped_changed += 1,
        Skip::Error(e) => {
            r.errors += 1;
            tracing::debug!(path, error = %e, "dupes_read_failed");
            if r.error_samples.len() < MAX_ERROR_SAMPLES {
                r.error_samples.push((path.to_string(), e.to_string()));
            }
        }
    }
}

fn group(files: &[&CandFile], hash: Option<u128>) -> DupGroup {
    let mut v: Vec<&CandFile> = files.to_vec();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    let size = v.iter().map(|f| f.size).max().unwrap_or(0);
    let (newest, oldest) = dupes::touched_range(v.iter().map(|f| f.touched));
    // Confirmed by content: do some copies share their blocks (block clone)?
    let keys: Vec<Option<u64>> = if hash.is_some() { v.iter().map(|f| sys::storage_key(&f.path)).collect() } else { Vec::new() };
    let shared = shared_ids(&keys);
    let sizes: Vec<u64> = v.iter().map(|f| f.size).collect();
    DupGroup {
        size,
        hash,
        paths: v.iter().map(|f| f.path.clone()).collect(),
        ids: v.iter().map(|f| f.id).collect(),
        wasted: wasted_with_sharing(&sizes, &shared),
        sizes,
        newest,
        oldest,
        shared,
    }
}

/// Numbers copies with the same storage key 1, 2, …; a key seen once (or none) is 0.
fn shared_ids(keys: &[Option<u64>]) -> Vec<u32> {
    if keys.is_empty() {
        return Vec::new();
    }
    let mut ids = vec![0u32; keys.len()];
    let mut next = 0u32;
    for i in 0..keys.len() {
        let Some(k) = keys[i] else { continue };
        if ids[i] != 0 || keys.iter().filter(|x| **x == Some(k)).count() < 2 {
            continue;
        }
        next += 1;
        for j in i..keys.len() {
            if keys[j] == Some(k) {
                ids[j] = next;
            }
        }
    }
    ids
}

/// Bytes freed by keeping one copy, counting copies that share blocks once.
pub fn wasted_with_sharing(sizes: &[u64], shared: &[u32]) -> u64 {
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    for (i, s) in sizes.iter().enumerate() {
        let id = shared.get(i).copied().unwrap_or(0);
        if id == 0 || seen.insert(id) {
            total += s;
        }
    }
    dupes::wasted(total, sizes.iter().copied().max().unwrap_or(0))
}

/// What sharing saved compared with counting every copy.
fn shared_saving(g: &DupGroup) -> u64 {
    let plain = dupes::wasted(g.sizes.iter().sum(), g.size);
    plain.saturating_sub(g.wasted)
}

#[cfg(windows)]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};

    use super::{Ident, Skip};

    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

    const CLOUD: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

    /// `\\?\` form for paths `GetFileAttributesW` cannot take as they are (>= MAX_PATH).
    pub(super) fn long_path(p: &str) -> String {
        if p.len() < 240 || p.starts_with(r"\\?\") {
            return p.to_string();
        }
        match p.strip_prefix(r"\\") {
            Some(unc) => format!(r"\\?\UNC\{unc}"),
            None => format!(r"\\?\{p}"),
        }
    }

    fn classify(attrs: u32) -> Result<(), Skip> {
        if attrs & CLOUD != 0 {
            Err(Skip::Cloud)
        } else if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            Err(Skip::Reparse)
        } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            Err(Skip::Changed)
        } else {
            Ok(())
        }
    }

    /// A file optimised by Windows data deduplication (its reparse tag).
    fn is_dedup(path: &str) -> bool {
        use windows_sys::Win32::Storage::FileSystem::{FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_TAG_INFO};
        use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_DEDUP;
        let Ok(f) = OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(long_path(path)) else { return false };
        // SAFETY: plain out-parameter call on a live handle.
        unsafe {
            let mut t: FILE_ATTRIBUTE_TAG_INFO = std::mem::zeroed();
            GetFileInformationByHandleEx(f.as_raw_handle() as _, FileAttributeTagInfo, &mut t as *mut _ as *mut core::ffi::c_void, std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32) != 0
                && t.ReparseTag == IO_REPARSE_TAG_DEDUP
        }
    }

    fn info(f: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: plain out-parameter call on a live handle owned by `f`.
        unsafe {
            let mut i: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(f.as_raw_handle() as _, &mut i) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(i)
        }
    }

    /// Attributes without opening the file, then identity and size from a handle opened
    /// with no data access on the reparse point itself (never triggers a cloud recall).
    pub(super) fn probe(path: &str, size: u64) -> Result<Ident, Skip> {
        let wide: Vec<u16> = long_path(path).encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return Err(io::Error::last_os_error().into());
        }
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && attrs & CLOUD == 0 && is_dedup(path) {
            return Err(Skip::Dedup);
        }
        classify(attrs)?;
        let f = OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
        let i = info(&f)?;
        classify(i.dwFileAttributes)?;
        let len = ((i.nFileSizeHigh as u64) << 32) | i.nFileSizeLow as u64;
        if len != size {
            return Err(Skip::Changed);
        }
        Ok((i.dwVolumeSerialNumber as u64, ((i.nFileIndexHigh as u64) << 32) | i.nFileIndexLow as u64))
    }

    /// The clusters a file occupies, hashed (its extents: next VCN and LCN each). Two files
    /// with the same key share their blocks (block clone). `None` when unknown (resident,
    /// sparse, or the file system does not say).
    pub(super) fn storage_key(path: &str) -> Option<u64> {
        use windows_sys::Win32::System::Ioctl::{FSCTL_GET_RETRIEVAL_POINTERS, RETRIEVAL_POINTERS_BUFFER_0, STARTING_VCN_INPUT_BUFFER};
        use windows_sys::Win32::System::IO::DeviceIoControl;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        let f = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(long_path(path)).ok()?;
        let input = STARTING_VCN_INPUT_BUFFER { StartingVcn: 0 };
        let mut buf = vec![0u8; 64 * 1024];
        let mut got = 0u32;
        // SAFETY: a live handle, a valid input struct, an output buffer of the size given.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle() as _,
                FSCTL_GET_RETRIEVAL_POINTERS,
                &input as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<STARTING_VCN_INPUT_BUFFER>() as u32,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        // ERROR_MORE_DATA still fills the buffer: the first extents are a good enough key.
        if ok == 0 && std::io::Error::last_os_error().raw_os_error() != Some(234) {
            return None;
        }
        if (got as usize) < 16 {
            return None;
        }
        let count = u32::from_le_bytes(buf[0..4].try_into().ok()?) as usize;
        let start = 16usize; // ExtentCount (4) + padding (4) + StartingVcn (8)
        let each = std::mem::size_of::<RETRIEVAL_POINTERS_BUFFER_0>();
        let n = count.min((got as usize).saturating_sub(start) / each);
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        let mut real = 0;
        for i in 0..n {
            let o = start + i * each;
            let next = i64::from_le_bytes(buf[o..o + 8].try_into().ok()?);
            let lcn = i64::from_le_bytes(buf[o + 8..o + 16].try_into().ok()?);
            if lcn >= 0 {
                real += 1;
            }
            h.update(&next.to_le_bytes());
            h.update(&lcn.to_le_bytes());
        }
        (real > 0).then(|| h.digest())
    }

    /// Opens for sequential reading; re-checks the attributes on the handle first.
    pub(super) fn open_read(path: &str) -> Result<File, Skip> {
        let f = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN).open(path)?;
        classify(info(&f)?.dwFileAttributes)?;
        Ok(f)
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    use super::{Ident, Skip};

    /// Block sharing is not checked here yet (APFS clones, reflinks): unknown.
    pub(super) fn storage_key(_: &str) -> Option<u64> {
        None
    }

    /// `SF_DATALESS`: an APFS file whose data lives in the cloud (iCloud Drive, File
    /// Provider). Reading it downloads it.
    #[cfg(target_os = "macos")]
    const SF_DATALESS: u32 = 0x4000_0000;

    fn check(m: &std::fs::Metadata) -> Result<(), Skip> {
        if m.file_type().is_symlink() {
            return Err(Skip::Reparse);
        }
        if !m.is_file() {
            return Err(Skip::Changed);
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt as _;
            if m.st_flags() & SF_DATALESS != 0 {
                return Err(Skip::Cloud);
            }
        }
        Ok(())
    }

    pub(super) fn probe(path: &str, size: u64) -> Result<Ident, Skip> {
        let m = std::fs::symlink_metadata(path)?;
        check(&m)?;
        if m.len() != size {
            return Err(Skip::Changed);
        }
        Ok((m.dev(), m.ino()))
    }

    pub(super) fn open_read(path: &str) -> Result<File, Skip> {
        let f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
        check(&f.metadata()?)?;
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(p: &Path, data: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    }

    fn opts() -> Options {
        Options { mode: Mode::Hash, min_size: 1, budget: None }
    }

    fn scan(p: &Path) -> (Index, Target) {
        let target = Target::Path(p.to_path_buf());
        let ix = crate::Backend::open(&target, Vec::new()).unwrap().take_index();
        (ix, target)
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    #[test]
    fn three_identical_files_form_one_group() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(300_000, 1);
        for n in ["a/x.bin", "b/y.bin", "c/z.bin"] {
            write(&d.path().join(n), &data);
        }
        write(&d.path().join("other.bin"), &pattern(5000, 9));
        let (ix, t) = scan(d.path());
        let ctl = Control::default();
        let r = run(&ix, &t, &opts(), &ctl);
        assert_eq!(r.groups.len(), 1, "{r:?}");
        let g = &r.groups[0];
        assert_eq!(g.paths.len(), 3);
        assert_eq!(g.size, 300_000);
        assert_eq!(g.wasted, 600_000);
        assert_eq!(r.wasted(), 600_000);
        assert!(g.hash.is_some() && g.hash_hex().unwrap().len() == 32);
        assert!(r.complete());
        assert_eq!(r.errors, 0);
        assert_eq!(ctl.progress.stage(), Stage::Done);
        assert_eq!(ctl.progress.files_done.load(Ordering::Relaxed), ctl.progress.files_total.load(Ordering::Relaxed));
        assert_eq!(ctl.progress.bytes_done.load(Ordering::Relaxed), r.hashed_bytes);
        // Partial (2 x 64 KiB) + full read of each of the three.
        assert_eq!(r.hashed_bytes, 3 * (2 * PARTIAL + 300_000));
    }

    #[test]
    fn copies_on_two_targets_are_found_together() {
        // Two separately indexed trees (two drives in the app): one copy on each.
        let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let data = pattern(300_000, 4);
        write(&d1.path().join("a.bin"), &data);
        write(&d2.path().join("b.bin"), &data);
        write(&d2.path().join("lonely.bin"), &pattern(310_000, 5));
        let (ix1, t1) = scan(d1.path());
        let (ix2, t2) = scan(d2.path());
        let o = opts();
        assert!(plan(&ix1, &t1, &o).is_empty() && plan(&ix2, &t2, &o).is_empty(), "no group within one tree");
        let cands = merge(vec![keyed(&ix1, &t1, &o), keyed(&ix2, &t2, &o)]);
        assert_eq!(cands.len(), 1);
        let r = confirm(cands, &o, &Control::default());
        assert_eq!(r.groups.len(), 1, "{r:?}");
        assert_eq!(r.groups[0].paths.len(), 2);
    }

    #[test]
    fn copies_sharing_blocks_are_not_waste() {
        assert_eq!(shared_ids(&[Some(7), None, Some(7), Some(9)]), vec![1, 0, 1, 0]);
        assert_eq!(shared_ids(&[]), Vec::<u32>::new());
        // Three copies of 100, two sharing blocks: one extra copy is wasted, not two.
        assert_eq!(wasted_with_sharing(&[100, 100, 100], &[1, 1, 0]), 100);
        assert_eq!(wasted_with_sharing(&[100, 100, 100], &[]), 200);
        assert_eq!(wasted_with_sharing(&[100, 100], &[1, 1]), 0, "a block-cloned pair frees nothing");
    }

    #[test]
    fn plain_copies_have_their_own_blocks() {
        // A real copy on this disk gets its own clusters: no sharing found.
        let d = tempfile::tempdir().unwrap();
        let data = pattern(300_000, 8);
        write(&d.path().join("a.bin"), &data);
        write(&d.path().join("b.bin"), &data);
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert_eq!(r.groups.len(), 1);
        assert!(r.groups[0].shared.iter().all(|s| *s == 0), "{:?}", r.groups[0].shared);
        #[cfg(windows)]
        {
            let (ka, kb) = (sys::storage_key(&r.groups[0].paths[0]), sys::storage_key(&r.groups[0].paths[1]));
            assert!(ka.is_some() && kb.is_some(), "the cluster map is readable on NTFS");
            assert_ne!(ka, kb);
        }
        assert_eq!(r.shared_bytes, 0);
    }

    #[test]
    fn same_size_different_content_is_not_a_group() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join("a.bin"), &pattern(200_000, 1));
        write(&d.path().join("b.bin"), &pattern(200_000, 2));
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert!(r.groups.is_empty(), "{r:?}");
        assert_eq!(r.candidate_groups, 1);
        assert_eq!(r.hashed_bytes, 2 * 2 * PARTIAL, "eliminated by the partial hash, no full read");
        // The size mode lists them anyway, unconfirmed.
        let s = run(&ix, &t, &Options { mode: Mode::Size, ..opts() }, &Control::default());
        assert_eq!(s.groups.len(), 1);
        assert_eq!(s.groups[0].hash, None);
        assert_eq!(s.hashed_bytes, 0);
    }

    #[test]
    fn partial_collision_is_resolved_by_full_hash() {
        let d = tempfile::tempdir().unwrap();
        let a = pattern(400_000, 3);
        let mut b = a.clone();
        b[200_000] ^= 0xff;
        write(&d.path().join("a.bin"), &a);
        write(&d.path().join("b.bin"), &b);
        write(&d.path().join("c.bin"), &a);
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert_eq!(r.groups.len(), 1, "{r:?}");
        assert_eq!(r.groups[0].paths.len(), 2);
        assert!(r.groups[0].paths.iter().all(|p| !p.ends_with("b.bin")));
        assert_eq!(r.files_hashed, 3);
        assert_eq!(r.hashed_bytes, 3 * (2 * PARTIAL + 400_000));
    }

    #[test]
    fn small_files_need_no_full_pass() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join("a"), &pattern(1000, 4));
        write(&d.path().join("b"), &pattern(1000, 4));
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert_eq!(r.groups.len(), 1);
        assert_eq!(r.hashed_bytes, 2000);
    }

    #[test]
    fn hard_links_are_not_duplicates() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(300_000, 5);
        write(&d.path().join("a/orig.bin"), &data);
        std::fs::create_dir_all(d.path().join("b")).unwrap();
        std::fs::hard_link(d.path().join("a/orig.bin"), d.path().join("b/link.bin")).unwrap();
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert!(r.groups.is_empty(), "{r:?}");
        assert_eq!(r.wasted(), 0);
        // The scanner keeps one node per file (inode, or the NTFS file index on Windows), so
        // there is nothing to read.
        assert_eq!(r.hashed_bytes, 0);

        // A real copy next to the link pair: one group of two distinct files.
        write(&d.path().join("c/copy.bin"), &data);
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert_eq!(r.groups.len(), 1, "{r:?}");
        assert_eq!(r.groups[0].paths.len(), 2);
        assert_eq!(r.groups[0].wasted, 300_000);
    }

    #[test]
    fn cancellation_stops_early() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..5u8 {
            let data = pattern(300_000 + i as usize, i);
            write(&d.path().join(format!("x{i}")), &data);
            write(&d.path().join(format!("y{i}")), &data);
        }
        let (ix, t) = scan(d.path());
        let ctl = Control::default();
        ctl.cancel.store(true, Ordering::Relaxed);
        let r = run(&ix, &t, &opts(), &ctl);
        assert!(r.cancelled);
        assert!(!r.complete());
        assert!(r.groups.is_empty());
        assert_eq!(r.hashed_bytes, 0);
        assert_eq!(r.unconfirmed_groups, 5);
    }

    #[test]
    fn budget_keeps_only_confirmed_groups() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..3u8 {
            let data = pattern(300_000 + i as usize * 1000, i);
            write(&d.path().join(format!("x{i}")), &data);
            write(&d.path().join(format!("y{i}")), &data);
        }
        let (ix, t) = scan(d.path());
        // Enough for the largest group (2 partial + 2 full), not for the second.
        let budget = 2 * (2 * PARTIAL + 302_000) + 2 * PARTIAL + 1000;
        let r = run(&ix, &t, &Options { budget: Some(budget), ..opts() }, &Control::default());
        assert!(r.budget_hit);
        assert_eq!(r.groups.len(), 1, "{r:?}");
        assert_eq!(r.groups[0].size, 302_000);
        assert!(r.hashed_bytes <= budget);
        assert_eq!(r.unconfirmed_groups, 2);
    }

    #[test]
    fn missing_and_changed_files_are_skipped() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(300_000, 7);
        for n in ["a", "b", "c"] {
            write(&d.path().join(n), &data);
        }
        let (ix, t) = scan(d.path());
        std::fs::remove_file(d.path().join("a")).unwrap();
        std::fs::write(d.path().join("b"), &data[..1000]).unwrap();
        let r = run(&ix, &t, &opts(), &Control::default());
        assert!(r.groups.is_empty());
        assert_eq!(r.skipped_changed, 2);
        assert_eq!(r.errors, 0);
    }

    #[cfg(windows)]
    #[test]
    fn offline_files_are_never_read() {
        use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
        let d = tempfile::tempdir().unwrap();
        let data = pattern(300_000, 8);
        for n in ["a", "b", "c"] {
            write(&d.path().join(n), &data);
        }
        let c: Vec<u16> = d.path().join("c").to_str().unwrap().encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: NUL-terminated path. FILE_ATTRIBUTE_OFFLINE (0x1000) is settable on NTFS.
        assert_ne!(unsafe { SetFileAttributesW(c.as_ptr(), 0x1000) }, 0);
        let (ix, t) = scan(d.path());
        let r = run(&ix, &t, &opts(), &Control::default());
        assert_eq!(r.skipped_cloud, 1, "{r:?}");
        assert_eq!(r.groups.len(), 1);
        assert_eq!(r.groups[0].paths.len(), 2);
        assert_eq!(r.hashed_bytes, 2 * (2 * PARTIAL + 300_000), "the offline file was never read");
    }

    #[cfg(windows)]
    #[test]
    fn long_paths_get_the_verbatim_prefix() {
        let long = format!(r"D:\{}", "x".repeat(300));
        assert!(sys::long_path(&long).starts_with(r"\\?\D:\"));
        assert_eq!(sys::long_path(r"C:\a"), r"C:\a");
        assert!(sys::long_path(&format!(r"\\srv\share\{}", "y".repeat(300))).starts_with(r"\\?\UNC\srv\share\"));
    }
}
