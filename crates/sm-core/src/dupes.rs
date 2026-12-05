//! Duplicate files: candidate groups from the index alone.
//!
//! This module never touches the OS. It groups files by metadata (logical size, name) so the
//! host layer (`sm_host::dupes`) only has to read the contents of files that can possibly
//! be equal. Groups found here are *candidates*: equal size does not mean equal content.
//!
//! Spec: `docs/specs/dupes.md`.

use std::collections::HashMap;

use crate::index::Index;
use crate::model::FileId;

/// Default smallest file considered: below it duplicates waste too little to be worth reading.
pub const DEFAULT_MIN_SIZE: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Same logical size, confirmed by content hash in the host layer. The index stage is
    /// the same as [`Mode::Size`].
    #[default]
    Hash,
    /// Same logical size only (unconfirmed).
    Size,
    /// Same name (case-insensitive) and same logical size (unconfirmed).
    ByName,
    /// Same name regardless of size: copies of one file that may have diverged.
    NameOnly,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Hash => "hash",
            Mode::Size => "size",
            Mode::ByName => "name",
            Mode::NameOnly => "name-only",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "hash" => Some(Mode::Hash),
            "size" => Some(Mode::Size),
            "name" | "by-name" | "byname" => Some(Mode::ByName),
            "name-only" | "nameonly" => Some(Mode::NameOnly),
            _ => None,
        }
    }

    /// True if members of a group are required to have the same size.
    pub fn same_size(self) -> bool {
        self != Mode::NameOnly
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    /// Files whose allocated size is below this are ignored. Zero-length files always are.
    pub min_size: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self { mode: Mode::Hash, min_size: DEFAULT_MIN_SIZE }
    }
}

/// What the members of a group have in common.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    Size(u64),
    /// Lower-cased name and logical size.
    NameSize(String, u64),
    /// Lower-cased name.
    Name(String),
}

/// One member of a candidate group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: FileId,
    /// Logical size (bytes the user sees; what a content comparison reads).
    pub size: u64,
    /// Allocated size.
    pub allocated: u64,
    /// [`crate::model::Touched`] minutes, 0 = unknown.
    pub touched: u32,
}

/// A candidate group: at least two files that may be copies of each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub key: Key,
    /// Logical size of the largest member (all members for size-based modes).
    pub size: u64,
    /// Members ordered by id (deterministic across runs of the same index).
    pub ids: Vec<FileId>,
    /// Per member details, same order as `ids`.
    pub members: Vec<Member>,
}

impl Group {
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Sum of logical sizes of all members.
    pub fn total(&self) -> u64 {
        self.members.iter().map(|m| m.size).sum()
    }

    /// Bytes that would be freed by keeping one copy (the largest): `size * (n - 1)` when
    /// all members have the same size.
    pub fn wasted(&self) -> u64 {
        wasted(self.total(), self.size)
    }

    /// Newest and oldest member activity (0 = unknown, ignored unless all are unknown).
    pub fn touched_range(&self) -> (u32, u32) {
        touched_range(self.members.iter().map(|m| m.touched))
    }
}

/// `total - keep`, saturating.
pub fn wasted(total: u64, keep: u64) -> u64 {
    total.saturating_sub(keep)
}

/// `(newest, oldest)` of known times; `(0, 0)` when none is known.
pub fn touched_range(it: impl Iterator<Item = u32>) -> (u32, u32) {
    let mut newest = 0u32;
    let mut oldest = u32::MAX;
    for t in it.filter(|&t| t != 0) {
        newest = newest.max(t);
        oldest = oldest.min(t);
    }
    if newest == 0 {
        (0, 0)
    } else {
        (newest, oldest)
    }
}

/// Builds candidate groups from `index`: files only, `allocated >= min_size`, logical size
/// above zero, two or more members. Sorted by [`sort`].
///
/// Hard links: NTFS and Unix indexes store one node per file, so links never form a group
/// here. The portable scanner on Windows keys nodes by path and may list links separately;
/// the host layer collapses them by file identity.
pub fn candidates(index: &Index, opts: &Options) -> Vec<Group> {
    let mut map: HashMap<Key, Vec<Member>> = HashMap::new();
    for n in index.iter() {
        if n.is_dir || n.sizes.logical == 0 || n.sizes.allocated < opts.min_size {
            continue;
        }
        let key = match opts.mode {
            Mode::Hash | Mode::Size => Key::Size(n.sizes.logical),
            Mode::ByName => Key::NameSize(n.name.to_lowercase(), n.sizes.logical),
            Mode::NameOnly => Key::Name(n.name.to_lowercase()),
        };
        map.entry(key).or_default().push(Member { id: n.id, size: n.sizes.logical, allocated: n.sizes.allocated, touched: n.touched });
    }
    let mut groups: Vec<Group> = map
        .into_iter()
        .filter(|(_, m)| m.len() >= 2)
        .map(|(key, mut members)| {
            members.sort_by_key(|m| m.id);
            let size = members.iter().map(|m| m.size).max().unwrap_or(0);
            Group { key, size, ids: members.iter().map(|m| m.id).collect(), members }
        })
        .collect();
    sort(&mut groups);
    groups
}

/// Deterministic order: most wasted bytes first, then larger size, then key, then first id.
pub fn sort(groups: &mut [Group]) {
    groups.sort_by(|a, b| {
        b.wasted()
            .cmp(&a.wasted())
            .then(b.size.cmp(&a.size))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.ids.first().cmp(&b.ids.first()))
    });
}

/// Totals over a list of groups: `(groups, files, wasted bytes)`.
pub fn totals(groups: &[Group]) -> (usize, usize, u64) {
    (groups.len(), groups.iter().map(Group::len).sum(), groups.iter().map(Group::wasted).sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::KeyMode;
    use crate::model::Sizes;

    /// Builds an index from `/`-separated paths; directories end in `/`.
    struct Tree {
        ix: Index,
        ids: HashMap<String, FileId>,
        next: u64,
    }

    impl Tree {
        fn new() -> Self {
            let mut ix = Index::new(KeyMode::Hashed);
            let root = FileId::new(1, 0);
            ix.insert(root, root, "", true, Sizes::default());
            ix.set_root(root);
            let mut ids = HashMap::new();
            ids.insert(String::new(), root);
            Self { ix, ids, next: 2 }
        }

        fn add_sized(&mut self, path: &str, logical: u64, allocated: u64, touched: u32) -> FileId {
            let is_dir = path.ends_with('/');
            let path = path.trim_end_matches('/');
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let pid = match self.ids.get(parent) {
                Some(p) => *p,
                None => self.add(&format!("{parent}/"), 0),
            };
            let id = FileId::new(self.next, 0);
            self.next += 1;
            self.ix.insert(id, pid, name, is_dir, Sizes::new(logical, allocated));
            self.ix.set_touched(id, touched);
            self.ids.insert(path.to_string(), id);
            id
        }

        fn add(&mut self, path: &str, size: u64) -> FileId {
            self.add_sized(path, size, size, 0)
        }

        fn done(mut self) -> Index {
            self.ix.finalize();
            self.ix
        }
    }

    const MB: u64 = 1 << 20;

    fn opts(mode: Mode) -> Options {
        Options { mode, min_size: MB }
    }

    #[test]
    fn groups_by_size_and_orders_by_wasted() {
        let mut t = Tree::new();
        let a1 = t.add("a/x.bin", 10 * MB);
        let a2 = t.add("b/y.bin", 10 * MB);
        t.add("c/big.iso", 40 * MB);
        t.add("d/big2.iso", 40 * MB);
        t.add("e/three1", 2 * MB);
        t.add("e/three2", 2 * MB);
        t.add("e/three3", 2 * MB);
        t.add("f/alone", 5 * MB);
        t.add("g/", 0);
        let ix = t.done();
        let g = candidates(&ix, &opts(Mode::Hash));
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].key, Key::Size(40 * MB));
        assert_eq!(g[0].wasted(), 40 * MB);
        assert_eq!(g[1].key, Key::Size(10 * MB));
        assert_eq!(g[1].ids, vec![a1, a2]);
        assert_eq!(g[2].len(), 3);
        assert_eq!(g[2].wasted(), 4 * MB);
        assert_eq!(totals(&g), (3, 7, 54 * MB));
        // Size mode builds the same groups.
        assert_eq!(candidates(&ix, &opts(Mode::Size)), g);
    }

    #[test]
    fn skips_small_zero_and_directories() {
        let mut t = Tree::new();
        t.add("a/small1", MB - 1);
        t.add("b/small1", MB - 1);
        // Logical size large but allocated tiny (sparse / compressed): below min.
        t.add_sized("c/sparse1", 8 * MB, 4096, 0);
        t.add_sized("d/sparse1", 8 * MB, 4096, 0);
        t.add_sized("e/zero", 0, 2 * MB, 0);
        t.add_sized("f/zero", 0, 2 * MB, 0);
        let ix = t.done();
        assert!(candidates(&ix, &opts(Mode::Hash)).is_empty());
        let all = candidates(&ix, &Options { mode: Mode::Size, min_size: 1 });
        assert_eq!(all.len(), 2, "small pair and sparse pair, never zero-length");
        assert!(all.iter().all(|g| g.size > 0));
    }

    #[test]
    fn by_name_requires_name_and_size() {
        let mut t = Tree::new();
        t.add("a/Setup.EXE", 3 * MB);
        t.add("b/setup.exe", 3 * MB);
        t.add("c/other.exe", 3 * MB);
        t.add("d/setup.exe", 4 * MB);
        let ix = t.done();
        let g = candidates(&ix, &opts(Mode::ByName));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].key, Key::NameSize("setup.exe".into(), 3 * MB));
        assert_eq!(g[0].len(), 2);
        assert_eq!(candidates(&ix, &opts(Mode::Size))[0].len(), 3);
    }

    #[test]
    fn name_only_groups_diverged_copies() {
        let mut t = Tree::new();
        t.add_sized("a/report.docx", 3 * MB, 3 * MB, 100);
        t.add_sized("b/REPORT.docx", 5 * MB, 5 * MB, 300);
        t.add_sized("c/report.docx", 2 * MB, 2 * MB, 0);
        let ix = t.done();
        let g = candidates(&ix, &opts(Mode::NameOnly));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].key, Key::Name("report.docx".into()));
        assert_eq!(g[0].size, 5 * MB, "largest member");
        assert_eq!(g[0].wasted(), 5 * MB, "the two smaller copies");
        assert_eq!(g[0].touched_range(), (300, 100));
    }

    #[test]
    fn ordering_is_deterministic_on_ties() {
        let mut t = Tree::new();
        for i in 0..4 {
            t.add(&format!("x/{i}a"), (2 + i % 2) * MB);
            t.add(&format!("y/{i}b"), (2 + i % 2) * MB);
        }
        // 2 MB x4 (wasted 6 MB) and 3 MB x4 (wasted 9 MB).
        let ix = t.done();
        let a = candidates(&ix, &opts(Mode::Hash));
        let b = candidates(&ix, &opts(Mode::Hash));
        assert_eq!(a, b);
        assert_eq!(a[0].size, 3 * MB);
        assert!(a.iter().all(|g| g.ids.windows(2).all(|w| w[0] < w[1])));
    }

    #[test]
    fn modes_parse_and_label() {
        for m in [Mode::Hash, Mode::Size, Mode::ByName, Mode::NameOnly] {
            assert_eq!(Mode::parse(m.label()), Some(m));
        }
        assert_eq!(Mode::parse("bogus"), None);
        assert_eq!(touched_range([0, 0].into_iter()), (0, 0));
    }
}
