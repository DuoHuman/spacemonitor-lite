//! Index snapshots between runs.
//!
//! The index lives in memory; without a snapshot every start rebuilds it (about 30 s for an
//! NTFS drive, minutes for a large folder). A snapshot holds the index, the files still
//! waiting for a size re-read, and where the live source stood:
//! * NTFS: the journal id and the next USN. At start the journal is replayed from there; a
//!   different journal id or a USN that is no longer in the journal means a full rebuild.
//! * Folders: nothing; the snapshot is shown at once and the first rescan catches up.
//!
//! Files are written to a temporary name and renamed, so a crash never leaves half a file.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sm_core::{FileId, Index};

use crate::target::Target;

/// Version 02: folder targets on Windows use file indexes as ids (01 used path hashes).
const MAGIC: &[u8; 8] = b"SMSNAP02";

/// Where the live source stood when the snapshot was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceState {
    Ntfs { journal_id: u64, next_usn: i64 },
    Scan,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub target: String,
    /// Unix seconds the index reflects.
    pub saved_unix: i64,
    pub source: SourceState,
    /// Files whose size was still to be re-read.
    pub pending: Vec<FileId>,
}

/// Where an app built on this crate keeps its data: (folder name, variable that overrides
/// the index directory). SpaceMonitor's unless the app sets its own at start ([`set_app`]),
/// so two apps never share or overwrite each other's index.
static APP: std::sync::OnceLock<(&'static str, &'static str)> = std::sync::OnceLock::new();

/// Sets the data folder name and the override variable; once, before the first [`dir`].
pub fn set_app(folder: &'static str, env_var: &'static str) {
    let _ = APP.set((folder, env_var));
}

/// Directory of the snapshots, next to the history database (`SPACEMONITOR_INDEX_DIR`, or the
/// app's own variable, overrides it, for tests).
pub fn dir() -> PathBuf {
    let (folder, var) = *APP.get_or_init(|| ("SpaceMonitor", "SPACEMONITOR_INDEX_DIR"));
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    if let Some(d) = env(var) {
        return d;
    }
    let home = env("USERPROFILE").or_else(|| env("HOME")).unwrap_or_else(|| PathBuf::from("."));
    let base = if cfg!(windows) {
        env("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local")).join(folder)
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support").join(folder)
    } else {
        env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join(folder.to_lowercase())
    };
    base.join("index")
}

/// Snapshot file of a target: a readable name plus a hash of the full label.
pub fn path_for(target: &Target) -> PathBuf {
    let label = target.label().to_lowercase();
    let readable: String = label.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(40).collect();
    let h = xxhash_rust::xxh3::xxh3_64(label.as_bytes());
    dir().join(format!("{readable}-{h:016x}.smix"))
}

fn put_str(w: &mut impl Write, s: &str) -> std::io::Result<()> {
    w.write_all(&(s.len() as u32).to_le_bytes())?;
    w.write_all(s.as_bytes())
}

fn get<const N: usize>(r: &mut impl Read) -> std::io::Result<[u8; N]> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

pub fn write(w: &mut impl Write, meta: &Meta, index: &Index) -> std::io::Result<()> {
    w.write_all(MAGIC)?;
    put_str(w, &meta.target)?;
    w.write_all(&meta.saved_unix.to_le_bytes())?;
    match meta.source {
        SourceState::Ntfs { journal_id, next_usn } => {
            w.write_all(&[1])?;
            w.write_all(&journal_id.to_le_bytes())?;
            w.write_all(&next_usn.to_le_bytes())?;
        }
        SourceState::Scan => w.write_all(&[0])?,
    }
    w.write_all(&(meta.pending.len() as u64).to_le_bytes())?;
    for id in &meta.pending {
        w.write_all(&id.key.to_le_bytes())?;
        w.write_all(&id.gen.to_le_bytes())?;
    }
    index.write_to(w)
}

pub fn read(r: &mut impl Read) -> Result<(Meta, Index)> {
    if &get::<8>(r)? != MAGIC {
        bail!("not a snapshot of this version");
    }
    let n = u32::from_le_bytes(get(r)?) as usize;
    if n > 4096 {
        bail!("target name too long");
    }
    let mut t = vec![0u8; n];
    r.read_exact(&mut t)?;
    let target = String::from_utf8(t).context("target name")?;
    let saved_unix = i64::from_le_bytes(get(r)?);
    let source = match get::<1>(r)?[0] {
        1 => SourceState::Ntfs { journal_id: u64::from_le_bytes(get(r)?), next_usn: i64::from_le_bytes(get(r)?) },
        0 => SourceState::Scan,
        _ => bail!("unknown source"),
    };
    let np = u64::from_le_bytes(get(r)?) as usize;
    if np > 10_000_000 {
        bail!("pending list too long");
    }
    let mut pending = Vec::with_capacity(np);
    for _ in 0..np {
        pending.push(FileId::new(u64::from_le_bytes(get(r)?), u16::from_le_bytes(get(r)?)));
    }
    let index = Index::read_from(r).context("index")?;
    Ok((Meta { target, saved_unix, source, pending }, index))
}

/// Removes temporary files of saves that were cut off (exit time limit, a kill). Files of
/// a save running right now in another process are younger than `min_age`.
pub fn remove_stale_temps(dir: &Path, min_age: std::time::Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let p = e.path();
        let is_tmp = p.extension().and_then(|x| x.to_str()).is_some_and(|x| x.starts_with("tmp"));
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a >= min_age);
        if is_tmp && old && std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

/// Writes atomically: a temporary file in the same directory, then a rename.
pub fn save(path: &Path, meta: &Meta, index: &Index) -> Result<u64> {
    let parent = path.parent().context("snapshot path has no directory")?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let removed = remove_stale_temps(parent, std::time::Duration::from_secs(10 * 60));
    if removed > 0 {
        tracing::info!(removed, "snapshot_stale_temps_removed");
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let f = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, f);
        write(&mut w, meta, index)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
    }
    let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;
    Ok(size)
}

/// Reads a snapshot for `target`; `None` when there is none or it belongs to another target.
pub fn load(path: &Path, target: &Target) -> Result<Option<(Meta, Index)>> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let (meta, index) = read(&mut BufReader::with_capacity(1 << 20, f)).with_context(|| format!("reading {}", path.display()))?;
    if !meta.target.eq_ignore_ascii_case(&target.label()) {
        return Ok(None);
    }
    Ok(Some((meta, index)))
}

/// Removes the snapshot of a target (a broken or stale one).
pub fn remove(target: &Target) {
    let _ = std::fs::remove_file(path_for(target));
}

#[cfg(test)]
mod tests {
    use super::*;
    use sm_core::{KeyMode, Sizes};

    fn index() -> Index {
        let mut ix = Index::new(KeyMode::Hashed);
        let root = FileId::new(1, 0);
        ix.insert(root, root, "", true, Sizes::default());
        ix.set_root(root);
        ix.insert(FileId::new(2, 0), root, "a", false, Sizes::new(5, 4096));
        ix.finalize();
        ix
    }

    #[test]
    fn save_and_load() {
        let d = tempfile::tempdir().unwrap();
        let target = Target::Path(d.path().to_path_buf());
        let path = d.path().join("x.smix");
        let meta = Meta {
            target: target.label(),
            saved_unix: 1_700_000_000,
            source: SourceState::Ntfs { journal_id: 7, next_usn: 12345 },
            pending: vec![FileId::new(2, 0)],
        };
        save(&path, &meta, &index()).unwrap();
        let (m, ix) = load(&path, &target).unwrap().unwrap();
        assert_eq!(m, meta);
        assert_eq!(ix.total(), 4096);
        // Another target does not get this snapshot.
        assert!(load(&path, &Target::Path(d.path().join("other"))).unwrap().is_none());
        // No file: nothing, not an error.
        assert!(load(&d.path().join("none.smix"), &target).unwrap().is_none());
        // A damaged file is an error.
        std::fs::write(&path, b"SMSNAP02garbage").unwrap();
        assert!(load(&path, &target).is_err());
    }

    #[test]
    fn stale_temps_are_removed_fresh_ones_kept() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.tmp123"), b"x").unwrap();
        std::fs::write(d.path().join("a.smix"), b"x").unwrap();
        assert_eq!(remove_stale_temps(d.path(), std::time::Duration::from_secs(3600)), 0, "young: kept");
        assert_eq!(remove_stale_temps(d.path(), std::time::Duration::ZERO), 1);
        assert!(d.path().join("a.smix").exists());
    }

    #[test]
    fn paths_differ_per_target() {
        let a = path_for(&Target::Path(PathBuf::from("D:\\Projects")));
        let b = path_for(&Target::Path(PathBuf::from("D:\\Projects2")));
        assert_ne!(a, b);
        assert!(a.extension().is_some_and(|e| e == "smix"));
    }
}
