//! Builds an [`Index`] from a sequential pass over all `$MFT` records.
//!
//! Records arrive in record-number order but extension records (`base != 0`) may come
//! before or after their base record. Extension contributions (additional `$FILE_NAME`s,
//! first extents of `$DATA`) are collected separately and merged in [`Bootstrap::finish`],
//! so the attribute list itself never has to be decoded during bootstrap.

use std::collections::HashMap;

use sm_core::{FileId, Index, KeyMode, Sizes};

use crate::record::{self, FileName, FixupMode};
use crate::ROOT_RECORD;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BootstrapStats {
    /// Records fed, including free and unreadable ones.
    pub records: u64,
    pub in_use: u64,
    pub files: u64,
    pub dirs: u64,
    pub extensions: u64,
    /// In-use base records without any Win32/POSIX name (metadata internals).
    pub nameless: u64,
    /// Records failing signature or fixup checks (never written, or torn).
    pub unreadable: u64,
    /// Records that parsed but were structurally invalid.
    pub corrupt: u64,
}

#[derive(Default)]
struct Ext {
    names: Vec<FileName>,
    logical: Option<u64>,
    allocated: u64,
}

struct Base {
    seq: u16,
    is_dir: bool,
    names: Vec<FileName>,
    sizes: Sizes,
    touched: u32,
}

pub struct Bootstrap {
    index: Index,
    /// Base records that need merging with extensions or had no local name.
    staged: HashMap<u64, Base>,
    ext: HashMap<u64, Ext>,
    root: Option<FileId>,
    pub stats: BootstrapStats,
}

impl Default for Bootstrap {
    fn default() -> Self {
        Self::new()
    }
}

impl Bootstrap {
    pub fn new() -> Self {
        Self {
            index: Index::new(KeyMode::Direct),
            staged: HashMap::new(),
            ext: HashMap::new(),
            root: None,
            stats: BootstrapStats::default(),
        }
    }

    /// Feeds one raw record (fixups not yet applied). `buf` is modified in place.
    pub fn feed(&mut self, record_no: u64, buf: &mut [u8]) {
        self.stats.records += 1;
        if record::apply_fixup(buf, FixupMode::Strict).is_err() {
            self.stats.unreadable += 1;
            return;
        }
        let rec = match record::parse(buf) {
            Ok(r) => r,
            Err(_) => {
                self.stats.corrupt += 1;
                return;
            }
        };
        if !rec.in_use {
            return;
        }
        self.stats.in_use += 1;
        if let Some(base) = rec.base {
            self.stats.extensions += 1;
            let e = self.ext.entry(base.key).or_default();
            e.names.extend(rec.names);
            for d in rec.data.iter().filter(|d| d.start_vcn == 0) {
                if !d.named {
                    e.logical = Some(d.logical);
                }
                e.allocated += d.allocated;
            }
            return;
        }
        let id = FileId::new(record_no, rec.seq);
        if record_no == ROOT_RECORD {
            self.root = Some(id);
        }
        let sizes = rec.sizes();
        let needs_merge = !rec.attr_list.is_empty() || rec.attr_list_nonresident || rec.names.is_empty();
        if needs_merge {
            self.staged.insert(record_no, Base { seq: rec.seq, is_dir: rec.is_dir, names: rec.names, sizes, touched: rec.touched });
            return;
        }
        self.insert(id, rec.is_dir, &rec.names, sizes, rec.touched);
    }

    fn insert(&mut self, id: FileId, is_dir: bool, names: &[FileName], sizes: Sizes, touched: u32) {
        let Some(primary) = names.iter().min_by(|a, b| (a.parent.key, &a.name).cmp(&(b.parent.key, &b.name))) else {
            self.stats.nameless += 1;
            return;
        };
        let sizes = crate::effective_sizes(id.key, is_dir, sizes);
        self.index.insert(id, primary.parent, &primary.name, is_dir, sizes);
        self.index.set_touched(id, touched);
        if names.len() > 1 {
            self.index.set_multi_link(id, true);
        }
        if is_dir {
            self.stats.dirs += 1;
        } else {
            self.stats.files += 1;
        }
    }

    /// Merges extension records and computes subtree sizes.
    pub fn finish(mut self) -> (Index, BootstrapStats) {
        let staged = std::mem::take(&mut self.staged);
        let mut ext = std::mem::take(&mut self.ext);
        for (no, mut base) in staged {
            if let Some(e) = ext.remove(&no) {
                base.names.extend(e.names);
                if let Some(l) = e.logical {
                    base.sizes.logical = l;
                }
                base.sizes.allocated += e.allocated;
            }
            self.insert(FileId::new(no, base.seq), base.is_dir, &base.names, base.sizes, base.touched);
        }
        // Extensions whose base was not in use are leftovers; ignore them.
        if let Some(root) = self.root {
            self.index.set_root(root);
        }
        self.index.finalize();
        (self.index, self.stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{ATTR_DATA, ATTR_FILE_NAME, NS_DOS, NS_WIN32};
    use crate::testkit::RecordBuilder;

    fn fid(k: u64, g: u16) -> FileId {
        FileId::new(k, g)
    }

    fn feed(b: &mut Bootstrap, no: u64, mut buf: Vec<u8>) {
        b.feed(no, &mut buf);
    }

    fn root_and_dir(b: &mut Bootstrap) {
        feed(b, 5, RecordBuilder::new(5, 5).dir().name(fid(5, 5), ".", NS_WIN32).build());
        feed(b, 40, RecordBuilder::new(40, 1).dir().name(fid(5, 5), "proj", NS_WIN32).build());
    }

    #[test]
    fn basic_tree() {
        let mut b = Bootstrap::new();
        root_and_dir(&mut b);
        feed(
            &mut b,
            41,
            RecordBuilder::new(41, 3)
                .name(fid(40, 1), "a.bin", NS_WIN32)
                .name(fid(40, 1), "A~1.BIN", NS_DOS)
                .nonresident_data(5000, 8192, &[(2, Some(100))])
                .build(),
        );
        let (ix, st) = b.finish();
        assert_eq!(ix.total(), 8192);
        assert_eq!(ix.path(fid(41, 3), "D:", '\\'), "D:\\proj\\a.bin");
        assert!(!ix.get(fid(41, 3)).unwrap().multi_link, "DOS alias is not a hard link");
        assert_eq!((st.files, st.dirs), (1, 2));
    }

    #[test]
    fn touched_is_max_of_created_and_modified() {
        // npm keeps the tarball mtime (2019) but the file was created now (2026).
        let ft = |unix: u64| (unix + 11_644_473_600) * 10_000_000;
        let (old, new) = (1_550_000_000u64, 1_796_169_600u64);
        let mut b = Bootstrap::new();
        root_and_dir(&mut b);
        feed(
            &mut b,
            41,
            RecordBuilder::new(41, 1).times(ft(new), ft(old)).name(fid(40, 1), "index.js", NS_WIN32).resident_data(10).build(),
        );
        feed(&mut b, 42, RecordBuilder::new(42, 1).times(ft(old), ft(old)).name(fid(40, 1), "old.js", NS_WIN32).resident_data(10).build());
        let (ix, _) = b.finish();
        assert_eq!(ix.get(fid(41, 1)).unwrap().touched, sm_core::model::Touched::from_unix_secs(new as i64));
        assert_eq!(ix.get(fid(42, 1)).unwrap().touched, sm_core::model::Touched::from_unix_secs(old as i64));
    }

    #[test]
    fn badclus_volume_sized_stream_is_not_counted() {
        // Live D: (466 GB) reported allocated sum 856 GB: $BadClus:$Bad declares the
        // whole volume as allocated. It must stay in the tree but contribute nothing.
        let mut b = Bootstrap::new();
        root_and_dir(&mut b);
        let volume = 466u64 << 30;
        feed(
            &mut b,
            crate::BADCLUS_RECORD,
            RecordBuilder::new(crate::BADCLUS_RECORD, 8)
                .name(fid(5, 5), "$BadClus", NS_WIN32)
                .resident_data(0)
                .named_nonresident_data("$Bad", volume, volume, &[(volume / 4096, None)])
                .build(),
        );
        feed(
            &mut b,
            41,
            RecordBuilder::new(41, 1).name(fid(40, 1), "a.bin", NS_WIN32).nonresident_data(10, 4096, &[(1, Some(100))]).build(),
        );
        let (ix, _) = b.finish();
        assert!(ix.contains(fid(crate::BADCLUS_RECORD, 8)));
        assert_eq!(ix.total(), 4096);
    }

    #[test]
    fn free_zeroed_and_torn_records_are_counted_and_skipped() {
        let mut b = Bootstrap::new();
        root_and_dir(&mut b);
        feed(&mut b, 50, RecordBuilder::new(50, 1).free().name(fid(40, 1), "deleted", NS_WIN32).build());
        feed(&mut b, 51, vec![0u8; 1024]);
        let mut torn = RecordBuilder::new(52, 1).name(fid(40, 1), "torn", NS_WIN32).build();
        torn[1022] ^= 1;
        feed(&mut b, 52, torn);
        let (ix, st) = b.finish();
        assert_eq!(ix.len(), 2);
        assert_eq!(st.unreadable, 2);
        assert_eq!(st.records, 5);
        assert_eq!(st.in_use, 2);
    }

    #[test]
    fn extension_records_merge_in_any_order() {
        for ext_first in [true, false] {
            let mut b = Bootstrap::new();
            root_and_dir(&mut b);
            let base = RecordBuilder::new(60, 2)
                .name(fid(40, 1), "big.vhdx", NS_WIN32)
                .attr_list(&[(ATTR_FILE_NAME, 0, fid(60, 2)), (ATTR_DATA, 0, fid(61, 1)), (ATTR_FILE_NAME, 0, fid(61, 1))])
                .build();
            let ext = RecordBuilder::new(61, 1)
                .base(fid(60, 2))
                .name(fid(5, 5), "alias.vhdx", NS_WIN32)
                .nonresident_data(10 << 30, 10 << 30, &[(2_621_440, Some(9000))])
                .build();
            if ext_first {
                feed(&mut b, 61, ext);
                feed(&mut b, 60, base);
            } else {
                feed(&mut b, 60, base);
                feed(&mut b, 61, ext);
            }
            let (ix, st) = b.finish();
            assert_eq!(ix.total(), 10 << 30);
            let n = ix.get(fid(60, 2)).unwrap();
            assert_eq!(n.sizes, Sizes::new(10 << 30, 10 << 30));
            assert!(n.multi_link);
            assert_eq!(ix.path(fid(60, 2), "D:", '\\'), "D:\\alias.vhdx", "primary = smallest parent record (root)");
            assert!(!ix.contains(fid(61, 1)), "extension is not a node");
            assert_eq!(st.extensions, 1);
        }
    }

    #[test]
    fn hard_links_count_once() {
        let mut b = Bootstrap::new();
        root_and_dir(&mut b);
        feed(
            &mut b,
            70,
            RecordBuilder::new(70, 1)
                .name(fid(40, 1), "x.dll", NS_WIN32)
                .name(fid(5, 5), "y.dll", NS_WIN32)
                .nonresident_data(4096, 4096, &[(1, Some(1))])
                .build(),
        );
        let (ix, _) = b.finish();
        assert_eq!(ix.total(), 4096);
        assert_eq!(ix.get(fid(40, 1)).unwrap().subtree, 0, "filed under root (record 5 < 40)");
    }

    #[test]
    fn directories_never_carry_allocation() {
        let mut b = Bootstrap::new();
        feed(&mut b, 5, RecordBuilder::new(5, 5).dir().name(fid(5, 5), ".", NS_WIN32).build());
        // Directories may have a named $DATA-like attribute in odd cases; ignore.
        feed(&mut b, 80, RecordBuilder::new(80, 1).dir().name(fid(5, 5), "d", NS_WIN32).nonresident_data(0, 4096, &[(1, Some(3))]).build());
        let (ix, _) = b.finish();
        assert_eq!(ix.total(), 0);
    }
}
