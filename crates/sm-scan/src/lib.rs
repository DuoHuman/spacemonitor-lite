//! Portable backend: walks a directory tree with `std::fs` and diffs successive scans.
//!
//! This is the baseline that works everywhere (macOS, Linux, exFAT/ReFS/network volumes on
//! Windows). It is slower than journal-driven backends because it rescans; the planned
//! macOS FSEvents backend will reuse [`scan`] for bootstrap and replace periodic rescans
//! with event-driven updates.
//!
//! Identity of objects:
//! * Unix: the inode number, so renames are seen as moves and hard links are counted once.
//! * Windows: the file index of the volume (`GetFileInformationByHandle`, one handle per
//!   entry as `std` uses for metadata), with the same effect. Before, a hash of the path
//!   counted every hard link name (613 GB instead of 124 GB on a folder with toolchains).
//! * Elsewhere: a hash of the path (renames look like delete + create; hard links are
//!   counted per name).
//!
//! Parallel walk: worker threads list directories and read entries (the slow part: one
//! system call or handle per entry); the calling thread builds the index from their
//! results in the same depth-first order as a sequential walk, so the first name of a hard
//! link, and therefore every id and parent, is the same from scan to scan.
//!
//! Allocated size:
//! * Unix: `st_blocks * 512`, i.e. what the file really occupies (sparse files, APFS
//!   compression are accounted correctly; APFS clones are counted per file).
//! * Elsewhere: the logical size rounded up to 4 KiB.

use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};

use sm_core::{Change, FileId, Index, KeyMode, Sizes};

#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    /// Do not descend into other mounted file systems (Unix only).
    pub one_filesystem: bool,
    /// Subtrees to skip entirely.
    pub exclude: Vec<PathBuf>,
    /// Incremented once per directory entry seen, for progress displays.
    pub progress: Option<Arc<AtomicU64>>,
    /// Worker threads; 0 picks from the number of cores.
    pub threads: usize,
}

impl ScanOptions {
    fn workers(&self) -> usize {
        match self.threads {
            0 => std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8),
            n => n,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    /// Directories or entries that could not be read (permissions, races).
    pub errors: u64,
    /// Mount points skipped because of `one_filesystem`.
    pub other_fs: u64,
    /// Additional names of already seen inodes.
    pub hard_links: u64,
}

pub struct ScanResult {
    pub index: Index,
    pub stats: ScanStats,
}

/// Identity of a path's object.
pub fn file_id(path: &Path, meta: &Metadata) -> FileId {
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::MetadataExt;
        FileId::new(meta.ino(), 0)
    }
    #[cfg(not(unix))]
    {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let _ = meta;
        let mut h = DefaultHasher::new();
        path.as_os_str().to_string_lossy().to_lowercase().hash(&mut h);
        FileId::new(h.finish(), 0)
    }
}

/// Logical and allocated size of a regular file.
/// Sizes of a regular file. `path` is only used on Windows, for sparse and compressed
/// files whose on-disk size differs from their length (emulator and VM images, OneDrive
/// placeholders, WSL/Docker disks).
pub fn sizes(path: &Path, meta: &Metadata) -> Sizes {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        Sizes::new(meta.len(), meta.blocks() * 512)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const SPARSE: u32 = 0x200;
        const COMPRESSED: u32 = 0x800;
        let len = meta.len();
        let on_disk = if meta.file_attributes() & (SPARSE | COMPRESSED) != 0 { win::compressed_size(path).unwrap_or(len) } else { len };
        Sizes::new(len, on_disk.div_ceil(4096) * 4096)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        let len = meta.len();
        Sizes::new(len, len.div_ceil(4096) * 4096)
    }
}

/// Last activity as [`sm_core::model::Touched`] minutes: the latest of modification,
/// creation and (Unix) status change time. Creation/change time matters because package
/// extractors preserve archive modification times.
pub fn touched(meta: &Metadata) -> u32 {
    use std::time::UNIX_EPOCH;
    let secs =
        |t: io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    #[allow(unused_mut)]
    let mut best = secs(meta.modified()).max(secs(meta.created()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        best = best.max(meta.ctime());
    }
    sm_core::model::Touched::from_unix_secs(best)
}

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;

    const INVALID_FILE_SIZE: u32 = u32::MAX;

    /// NUL-terminated wide path. Long paths get the `\\?\` prefix (as `std` does), or the
    /// Win32 calls fail with "path not found" past 260 characters.
    pub fn wide(path: &Path) -> Vec<u16> {
        let s = path.as_os_str().to_string_lossy();
        let long = s.len() >= 240 && !s.starts_with(r"\\?\");
        let p: String = if !long {
            s.into_owned()
        } else if let Some(unc) = s.strip_prefix(r"\\") {
            format!(r"\\?\UNC\{}", unc.replace('/', "\\"))
        } else {
            format!(r"\\?\{}", s.replace('/', "\\"))
        };
        std::ffi::OsStr::new(&p).encode_wide().chain(Some(0)).collect()
    }

    /// Attributes, size, times, file index and volume of a path, through one handle opened
    /// for attributes only (no data access, every sharing mode, symlinks not followed).
    pub struct Stat {
        pub attrs: u32,
        pub len: u64,
        pub file_index: u64,
        pub volume: u32,
        /// Unix seconds.
        pub modified: i64,
        pub created: i64,
    }

    fn unix_secs(t: windows_sys::Win32::Foundation::FILETIME) -> i64 {
        let ticks = ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        (ticks as i64 - 116_444_736_000_000_000) / 10_000_000
    }

    pub fn stat(path: &Path) -> std::io::Result<Stat> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call; no security attributes or
        // template handle.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: zeroed is a valid BY_HANDLE_FILE_INFORMATION; `h` is a valid handle.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(h, &mut info) };
        let err = std::io::Error::last_os_error();
        // SAFETY: `h` was opened above and is closed once.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(Stat {
            attrs: info.dwFileAttributes,
            len: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
            file_index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
            volume: info.dwVolumeSerialNumber,
            modified: unix_secs(info.ftLastWriteTime),
            created: unix_secs(info.ftCreationTime),
        })
    }

    /// Bytes actually allocated for a sparse or compressed file.
    pub fn compressed_size(path: &Path) -> Option<u64> {
        let wide = wide(path);
        let mut high = 0u32;
        // SAFETY: `wide` is NUL-terminated and outlives the call; `high` is a valid out pointer.
        let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
        if low == INVALID_FILE_SIZE && std::io::Error::last_os_error().raw_os_error() != Some(0) {
            return None;
        }
        Some(((high as u64) << 32) | low as u64)
    }
}

/// What the walk needs to know about one directory entry.
struct Entry {
    id: FileId,
    is_dir: bool,
    is_symlink: bool,
    /// Volume / device, for `one_filesystem`.
    dev: u64,
    sizes: Sizes,
    touched: u32,
}

/// Reads an entry without following symlinks. Queried by path, not taken from the
/// directory listing: on NTFS the listing keeps the size a file had when it was last
/// closed, so a file growing under an open handle (a log, a download, a build output)
/// would show its old size until it is closed.
#[cfg(not(windows))]
fn entry(path: &Path) -> io::Result<Entry> {
    let meta = fs::symlink_metadata(path)?;
    let ft = meta.file_type();
    #[cfg(unix)]
    let dev = {
        use std::os::unix::fs::MetadataExt;
        meta.dev()
    };
    #[cfg(not(unix))]
    let dev = 0;
    Ok(Entry {
        id: file_id(path, &meta),
        is_dir: ft.is_dir(),
        is_symlink: ft.is_symlink(),
        dev,
        sizes: if ft.is_file() { sizes(path, &meta) } else { Sizes::default() },
        touched: touched(&meta),
    })
}

#[cfg(windows)]
fn entry(path: &Path) -> io::Result<Entry> {
    const DIRECTORY: u32 = 0x10;
    const REPARSE: u32 = 0x400;
    const SPARSE: u32 = 0x200;
    const COMPRESSED: u32 = 0x800;
    let st = win::stat(path)?;
    // Symlinks and junctions are reparse points; so are cloud placeholders and deduplicated
    // files, which are real data. Ask `std` only for the rare reparse points.
    let is_symlink = st.attrs & REPARSE != 0 && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let is_dir = st.attrs & DIRECTORY != 0;
    let sizes = if is_dir {
        Sizes::default()
    } else {
        let on_disk = if st.attrs & (SPARSE | COMPRESSED) != 0 { win::compressed_size(path).unwrap_or(st.len) } else { st.len };
        Sizes::new(st.len, on_disk.div_ceil(4096) * 4096)
    };
    Ok(Entry {
        id: FileId::new(st.file_index, 0),
        is_dir,
        is_symlink,
        dev: st.volume as u64,
        sizes,
        touched: sm_core::model::Touched::from_unix_secs(st.modified.max(st.created)),
    })
}

/// One listed directory, as a worker hands it to the index builder.
struct Listing {
    id: FileId,
    /// Entries sorted by name; `None` if the directory could not be read.
    entries: Option<Vec<(String, io::Result<Entry>)>>,
    /// Entries the listing itself failed to return.
    errors: u64,
}

/// Directories waiting to be listed, shared by the workers.
struct Jobs {
    state: Mutex<JobState>,
    ready: Condvar,
}

struct JobState {
    /// A stack, so the workers stay close to the builder's depth-first order and few
    /// listings wait in memory.
    todo: Vec<(PathBuf, FileId)>,
    busy: usize,
    done: bool,
}

impl Jobs {
    fn take(&self) -> Option<(PathBuf, FileId)> {
        let mut s = self.state.lock().expect("scan jobs");
        loop {
            if s.done {
                return None;
            }
            if let Some(j) = s.todo.pop() {
                s.busy += 1;
                return Some(j);
            }
            if s.busy == 0 {
                s.done = true;
                self.ready.notify_all();
                return None;
            }
            s = self.ready.wait(s).expect("scan jobs");
        }
    }

    /// Ends a job, queueing the directories found in it first.
    fn finish(&self, found: Vec<(PathBuf, FileId)>) {
        let mut s = self.state.lock().expect("scan jobs");
        s.busy -= 1;
        s.todo.extend(found);
        if s.busy == 0 && s.todo.is_empty() {
            s.done = true;
        }
        self.ready.notify_all();
    }

    fn stop(&self) {
        self.state.lock().expect("scan jobs").done = true;
        self.ready.notify_all();
    }
}

/// Lists `dir` and reads every entry. Subdirectories this worker is the first to see are
/// returned for queueing; a directory reached by two names (bind mounts, directory hard
/// links) is listed once.
fn list(dir: &Path, id: FileId, opts: &ScanOptions, root_dev: u64, claimed: &Mutex<HashSet<FileId>>) -> (Listing, Vec<(PathBuf, FileId)>) {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            tracing::debug!(path = %dir.display(), error = %e, "read_dir_failed");
            return (Listing { id, entries: None, errors: 1 }, Vec::new());
        }
    };
    let mut errors = 0;
    let mut names: Vec<_> = rd.filter_map(|e| e.map_err(|_| errors += 1).ok()).collect();
    // Sorted traversal makes the primary hard link name deterministic across scans.
    names.sort_by_key(|e| e.file_name());
    if let Some(p) = &opts.progress {
        p.fetch_add(names.len() as u64, Ordering::Relaxed);
    }
    let mut entries = Vec::with_capacity(names.len());
    let mut found = Vec::new();
    for e in names {
        let path = e.path();
        if opts.exclude.iter().any(|x| path.starts_with(x)) {
            continue;
        }
        let en = entry(&path);
        if let Err(err) = &en {
            tracing::debug!(path = %path.display(), error = %err, "metadata_failed");
        }
        if let Ok(en) = &en {
            let descend = en.is_dir && !en.is_symlink && !(opts.one_filesystem && en.dev != root_dev);
            if descend && claimed.lock().expect("scan claims").insert(en.id) {
                found.push((path, en.id));
            }
        }
        entries.push((e.file_name().to_string_lossy().into_owned(), en));
    }
    // Reversed so that the stack pops them in name order.
    found.reverse();
    (Listing { id, entries: Some(entries), errors }, found)
}

/// Walks `root` and builds an index. Unreadable entries are counted and skipped.
pub fn scan(root: &Path, opts: &ScanOptions) -> io::Result<ScanResult> {
    let root_entry = entry(root)?;
    if !root_entry.is_dir {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a directory", root.display())));
    }
    let root_dev = root_entry.dev;
    let root_id = root_entry.id;
    let mut index = Index::new(KeyMode::Hashed);
    index.insert(root_id, root_id, "", true, Sizes::default());
    index.set_root(root_id);
    let mut stats = ScanStats { dirs: 1, ..ScanStats::default() };

    let jobs = Jobs { state: Mutex::new(JobState { todo: vec![(root.to_path_buf(), root_id)], busy: 0, done: false }), ready: Condvar::new() };
    let claimed = Mutex::new(HashSet::from([root_id]));
    let (tx, rx) = mpsc::channel::<Listing>();
    std::thread::scope(|s| {
        for i in 0..opts.workers() {
            let (tx, jobs, claimed) = (tx.clone(), &jobs, &claimed);
            let spawned = std::thread::Builder::new().name(format!("sm-scan-{i}")).spawn_scoped(s, move || {
                while let Some((dir, id)) = jobs.take() {
                    let (listing, found) = list(&dir, id, opts, root_dev, claimed);
                    jobs.finish(found);
                    if tx.send(listing).is_err() {
                        break;
                    }
                }
            });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "scan_worker_spawn_failed");
            }
        }
        drop(tx);
        build(&mut index, &mut stats, root_id, opts.one_filesystem, root_dev, &rx);
        jobs.stop();
    });
    index.finalize();
    Ok(ScanResult { index, stats })
}

/// Inserts the listings into the index depth-first, in name order, waiting for each
/// directory's listing as it is reached.
fn build(index: &mut Index, stats: &mut ScanStats, root_id: FileId, one_filesystem: bool, root_dev: u64, rx: &mpsc::Receiver<Listing>) {
    let mut ready: HashMap<FileId, Listing> = HashMap::new();
    let mut stack: Vec<FileId> = vec![root_id];
    while let Some(dir_id) = stack.pop() {
        let listing = loop {
            if let Some(l) = ready.remove(&dir_id) {
                break Some(l);
            }
            match rx.recv() {
                Ok(l) => {
                    ready.insert(l.id, l);
                }
                // Every worker is gone (none could start); nothing more will come.
                Err(_) => break None,
            }
        };
        let Some(listing) = listing else {
            stats.errors += 1;
            continue;
        };
        stats.errors += listing.errors;
        let Some(entries) = listing.entries else {
            stats.errors += 1;
            continue;
        };
        for (name, en) in entries {
            let en = match en {
                Ok(m) => m,
                Err(_) => {
                    stats.errors += 1;
                    continue;
                }
            };
            let id = en.id;
            if en.is_symlink {
                stats.symlinks += 1;
                continue;
            }
            if index.contains(id) {
                // Another name of a file already counted (hard link).
                stats.hard_links += 1;
                index.set_multi_link(id, true);
                continue;
            }
            if en.is_dir {
                if one_filesystem && en.dev != root_dev {
                    stats.other_fs += 1;
                    continue;
                }
                index.insert(id, dir_id, &name, true, Sizes::default());
                index.set_touched(id, en.touched);
                stats.dirs += 1;
                stack.push(id);
            } else {
                index.insert(id, dir_id, &name, false, en.sizes);
                index.set_touched(id, en.touched);
                stats.files += 1;
            }
        }
    }
}

/// Authoritative changes that turn `old` into `new`. Creations and moves come parents
/// first; removals come children first, so applying them in order keeps the tree valid.
pub fn diff(old: &Index, new: &Index) -> Vec<Change> {
    let mut ups: Vec<(usize, Change)> = Vec::new();
    for n in new.iter() {
        if Some(n.id) == new.root() {
            continue;
        }
        let Some(parent) = n.parent else { continue };
        let changed = match old.get(n.id) {
            None => true,
            Some(o) => o.sizes != n.sizes || o.is_dir != n.is_dir || old.location_differs(n.id, parent, n.name),
        };
        if changed {
            let depth = new.depth(n.id).unwrap_or(usize::MAX);
            ups.push((
                depth,
                Change::Upsert { id: n.id, parent, name: n.name.to_string(), is_dir: n.is_dir, sizes: Some(n.sizes), authoritative: true },
            ));
        }
    }
    let mut rems: Vec<(usize, FileId)> = old.iter().filter(|o| !new.contains(o.id)).map(|o| (old.depth(o.id).unwrap_or(0), o.id)).collect();
    ups.sort_by_key(|(d, _)| *d);
    rems.sort_by_key(|(d, id)| (std::cmp::Reverse(*d), *id));
    let mut out: Vec<Change> = Vec::with_capacity(ups.len() + rems.len());
    // Moves first so that nothing still inside a removed directory gets orphaned.
    out.extend(ups.into_iter().map(|(_, c)| c));
    out.extend(rems.into_iter().map(|(_, id)| Change::Remove { id }));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sm_core::sim::{ModelFs, Rng};
    use sm_core::{Engine, EngineConfig};

    /// Hard links are one file: counted once, flagged as multi-link.
    #[test]
    fn hard_links_count_once() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("a")).unwrap();
        std::fs::create_dir(d.path().join("b")).unwrap();
        std::fs::write(d.path().join("a/data.bin"), vec![7u8; 1 << 20]).unwrap();
        std::fs::hard_link(d.path().join("a/data.bin"), d.path().join("b/same.bin")).unwrap();
        std::fs::hard_link(d.path().join("a/data.bin"), d.path().join("b/again.bin")).unwrap();
        let r = scan(d.path(), &ScanOptions::default()).unwrap();
        assert_eq!(r.stats.files, 1);
        assert_eq!(r.stats.hard_links, 2);
        assert_eq!(r.index.total(), 1 << 20);
        let n = r.index.iter().find(|n| !n.is_dir).unwrap();
        assert!(n.multi_link);
        // Rescanning gives the same ids: nothing changed.
        let again = scan(d.path(), &ScanOptions::default()).unwrap();
        assert!(diff(&r.index, &again.index).is_empty());
    }

    /// Worker count does not change the result: same nodes, same first names of hard links.
    #[test]
    fn parallel_walk_is_deterministic() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..30 {
            let dir = d.path().join(format!("d{i}/sub{}", i % 4));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("f.bin"), vec![1u8; 100 * (i + 1)]).unwrap();
            if i > 0 {
                std::fs::hard_link(d.path().join("d0/sub0/f.bin"), dir.join("link.bin")).unwrap();
            }
        }
        let one = scan(d.path(), &ScanOptions { threads: 1, ..ScanOptions::default() }).unwrap();
        for threads in [2, 8, 16] {
            let many = scan(d.path(), &ScanOptions { threads, ..ScanOptions::default() }).unwrap();
            assert_eq!(one.stats, many.stats);
            assert!(diff(&one.index, &many.index).is_empty(), "threads {threads}");
        }
        assert_eq!(one.stats.hard_links, 29);
    }

    /// A rename keeps the identity: one move, not a delete and a create.
    #[test]
    fn rename_is_a_move() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("a")).unwrap();
        std::fs::write(d.path().join("a/x.bin"), vec![1u8; 8192]).unwrap();
        let before = scan(d.path(), &ScanOptions::default()).unwrap();
        std::fs::rename(d.path().join("a/x.bin"), d.path().join("y.bin")).unwrap();
        let after = scan(d.path(), &ScanOptions::default()).unwrap();
        let ch = diff(&before.index, &after.index);
        assert_eq!(ch.len(), 1, "{ch:?}");
        assert!(matches!(&ch[0], Change::Upsert { name, .. } if name == "y.bin"));
    }

    #[cfg(windows)]
    #[test]
    fn long_paths_are_read() {
        let d = tempfile::tempdir().unwrap();
        let mut p = d.path().to_path_buf();
        for i in 0..6 {
            p.push(format!("{i}-{}", "x".repeat(50)));
        }
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("deep.bin"), vec![1u8; 4096]).unwrap();
        assert!(p.join("deep.bin").as_os_str().len() > 300);
        let r = scan(d.path(), &ScanOptions::default()).unwrap();
        assert_eq!((r.stats.errors, r.stats.files), (0, 1));
        assert_eq!(r.index.total(), 4096);
    }

    #[cfg(windows)]
    #[test]
    fn symlinks_are_skipped_and_sizes_are_live() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f.bin"), vec![0u8; 5000]).unwrap();
        let r = scan(d.path(), &ScanOptions::default()).unwrap();
        assert_eq!(r.index.total(), 8192, "rounded to 4 KiB");
        // Creating a symlink needs developer mode or admin; skip when not allowed.
        if std::os::windows::fs::symlink_file(d.path().join("f.bin"), d.path().join("link.bin")).is_ok() {
            let r = scan(d.path(), &ScanOptions::default()).unwrap();
            assert_eq!((r.stats.files, r.stats.symlinks), (1, 1));
        }
    }

    #[test]
    fn diff_replays_model_histories() {
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut m = ModelFs::new(2, 100, false);
            for _ in 0..50 {
                let op = m.random_op(&mut rng);
                m.apply(&op, &mut rng);
            }
            let mut engine = Engine::new(m.build_index(KeyMode::Hashed), EngineConfig::default(), 0);
            for round in 0..10 {
                for _ in 0..rng.below(30) {
                    let op = m.random_op(&mut rng);
                    m.apply(&op, &mut rng);
                }
                let fresh = m.build_index(KeyMode::Hashed);
                let changes = diff(&engine.index, &fresh);
                engine.apply(changes, round * 60_000);
                if let Err(e) = m.check_index(&engine.index) {
                    panic!("seed {seed} round {round}: {e}");
                }
                assert!(diff(&engine.index, &fresh).is_empty(), "seed {seed}: diff must reach a fixed point");
            }
        }
    }
}
