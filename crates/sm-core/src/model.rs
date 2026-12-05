//! Shared vocabulary between backends and the engine.

/// Stable identity of a file system object as the backend sees it.
///
/// * NTFS: `key` is the MFT record number, `gen` the record's sequence number.
/// * Unix: `key` is the inode number, `gen` is 0.
/// * Fallback walkers on file systems without stable ids: `key` is a hash of the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId {
    pub key: u64,
    pub gen: u16,
}

impl FileId {
    pub const fn new(key: u64, gen: u16) -> Self {
        Self { key, gen }
    }

    /// Splits a 64-bit NTFS file reference (48-bit record number, 16-bit sequence).
    pub const fn from_ntfs_ref(r: u64) -> Self {
        Self { key: r & 0x0000_FFFF_FFFF_FFFF, gen: (r >> 48) as u16 }
    }

    pub const fn to_ntfs_ref(self) -> u64 {
        (self.key & 0x0000_FFFF_FFFF_FFFF) | ((self.gen as u64) << 48)
    }
}

/// Sizes of a single file. `allocated` is what the file costs on disk and is the number
/// SpaceMonitor reasons about; `logical` is the end-of-file the user sees in Explorer/Finder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    pub logical: u64,
    pub allocated: u64,
}

impl Sizes {
    pub const fn new(logical: u64, allocated: u64) -> Self {
        Self { logical, allocated }
    }
}

/// Last-activity timestamps, stored per node as minutes since the Unix epoch (`u32`, 0 =
/// unknown). Backends report `max(created, modified)`: package extractors (npm, pip,
/// cargo) preserve archive modification times, so a fresh `node_modules` can have mtimes
/// years in the past while its creation time is today.
pub struct Touched;

impl Touched {
    /// Converts Unix seconds to stored minutes, clamping to the representable range.
    pub fn from_unix_secs(secs: i64) -> u32 {
        if secs <= 0 {
            0
        } else {
            (secs / 60).min(u32::MAX as i64) as u32
        }
    }

    /// Converts a Windows FILETIME (100 ns ticks since 1601-01-01) to stored minutes.
    pub fn from_filetime(ft: u64) -> u32 {
        const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
        Self::from_unix_secs((ft / 10_000_000) as i64 - EPOCH_DIFF_SECS)
    }

    /// Unix seconds of stored minutes.
    pub fn to_unix_secs(minutes: u32) -> i64 {
        minutes as i64 * 60
    }
}

/// A normalized file system change produced by a backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The object exists at `parent`/`name`.
    ///
    /// Creates the node if it is unknown, moves it if it is known elsewhere.
    /// `sizes: None` means the backend does not know the size yet; the engine schedules a
    /// resolve for files. `authoritative: false` marks locations that may refer to a
    /// secondary hard link name (USN records), so the engine re-resolves hard-linked files
    /// instead of moving them.
    Upsert { id: FileId, parent: FileId, name: String, is_dir: bool, sizes: Option<Sizes>, authoritative: bool },
    /// The object no longer exists.
    Remove { id: FileId },
    /// The object's data changed; its size must be re-read. `closed` tells whether the
    /// writer has closed its handle (sizes are final) or the file may still be growing.
    Dirty { id: FileId, closed: bool },
    /// The backend lost track of changes (journal wrapped, event history dropped).
    /// The index must be rebuilt.
    LostSync { reason: String },
}

/// Authoritative state of one object, as returned by a [`Resolver`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: FileId,
    /// Primary link: the location the index files the object under.
    pub parent: FileId,
    pub name: String,
    pub is_dir: bool,
    pub sizes: Sizes,
    /// Number of additional hard link names besides the primary one.
    pub extra_links: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    Gone,
    Present(Entry),
}

/// Reads the current state of an object from the live file system.
pub trait Resolver {
    fn resolve(&mut self, id: FileId) -> anyhow::Result<Resolved>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touched_conversions() {
        assert_eq!(Touched::from_unix_secs(-5), 0);
        assert_eq!(Touched::from_unix_secs(120), 2);
        // 2026-11-27T00:00:00Z
        let unix = 1_796_169_600i64;
        let ft = (unix as u64 + 11_644_473_600) * 10_000_000;
        assert_eq!(Touched::from_filetime(ft), Touched::from_unix_secs(unix));
        assert_eq!(Touched::from_filetime(0), 0);
    }

    #[test]
    fn ntfs_ref_roundtrip() {
        let r = 0x0005_0000_0000_1234u64;
        let id = FileId::from_ntfs_ref(r);
        assert_eq!(id, FileId::new(0x1234, 5));
        assert_eq!(id.to_ntfs_ref(), r);
    }
}
