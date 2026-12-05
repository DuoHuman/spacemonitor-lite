//! In-memory file tree with incrementally maintained subtree sizes.
//!
//! Nodes live in a dense arena (`Vec<Node>`) addressed by *slot*. How a backend [`FileId`]
//! maps to a slot depends on [`KeyMode`]:
//!
//! * [`KeyMode::Direct`]: NTFS record numbers are dense, so `slot == key` and the node keeps
//!   the record's sequence number as its generation. No hash map, no per-node overhead.
//! * [`KeyMode::Hashed`]: inode numbers are sparse, so a `HashMap<key, slot>` maps them and
//!   freed slots are reused with a bumped internal generation.
//!
//! Every node stores `subtree = allocated + Σ subtree(children)`. A size change of one file
//! is propagated to all ancestors by walking `parent` pointers; each step validates the
//! parent's generation so a stale pointer (parent deleted and its slot reused) stops the walk
//! instead of corrupting an unrelated directory.
//!
//! Invariant (tested as a property): `subtree(root) == Σ allocated` over all live nodes whose
//! parent chain reaches the root. Hard-linked files are a single node filed under one primary
//! parent, so they are counted once.

use std::collections::HashMap;

use crate::model::{FileId, Sizes};

pub const NO_SLOT: u32 = u32::MAX;
/// Upper bound for parent walks; protects against cycles produced by inconsistent input.
pub const MAX_DEPTH: usize = 4096;

const F_LIVE: u16 = 1;
const F_DIR: u16 = 2;
const F_MULTI_LINK: u16 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMode {
    Direct,
    Hashed,
}

#[derive(Clone, Copy, Debug, Default)]
///
/// 40 bytes. The key is not stored: in Direct mode it is the slot, in Hashed mode it lives in
/// `Index::slot_keys`. The logical size is stored as `slack = allocated - logical` when that
/// fits below [`SLACK_BIG`] (files rounded up to clusters, folders); other files (sparse,
/// compressed, cloud placeholders) keep it in `Index::big_logical`.
struct Node {
    allocated: u64,
    subtree: u64,
    parent: u32,
    name_off: u32,
    /// Last activity of this object, minutes since the Unix epoch; 0 = unknown.
    /// See [`crate::model::Touched`].
    touched: u32,
    name_len: u16,
    gen: u16,
    parent_gen: u16,
    flags: u16,
    slack: u16,
}

/// `slack` value meaning "the logical size is in `big_logical`".
const SLACK_BIG: u16 = u16::MAX;

impl Node {
    fn live(&self) -> bool {
        self.flags & F_LIVE != 0
    }
}

/// Receives every size delta the index applies. The engine uses it to fill minute buckets.
pub trait DeltaSink {
    /// `id`'s own allocation changed by `d_alloc` (not called for moves).
    fn file(&mut self, id: FileId, d_alloc: i64, d_logical: i64);
    /// Directory `id`'s subtree changed by `d_alloc`; `moved` marks deltas caused by a move.
    fn dir(&mut self, id: FileId, d_alloc: i64, moved: bool);
}

/// A sink that discards everything.
pub struct NullSink;

impl DeltaSink for NullSink {
    fn file(&mut self, _: FileId, _: i64, _: i64) {}
    fn dir(&mut self, _: FileId, _: i64, _: bool) {}
}

/// Read-only view of a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeInfo<'a> {
    pub id: FileId,
    pub parent: Option<FileId>,
    pub name: &'a str,
    pub is_dir: bool,
    pub multi_link: bool,
    pub sizes: Sizes,
    pub subtree: u64,
    /// Last activity of this object itself (not its subtree), minutes since the Unix epoch;
    /// 0 = unknown.
    pub touched: u32,
}

pub struct Index {
    mode: KeyMode,
    nodes: Vec<Node>,
    /// Hashed mode: the key of each slot (empty in Direct mode, where key = slot).
    slot_keys: Vec<u64>,
    /// Logical sizes that do not fit a node's `slack`, by slot.
    big_logical: HashMap<u32, u64>,
    keys: HashMap<u64, u32>,
    free: Vec<u32>,
    /// Built (finalized or loaded): the arrays then grow by about 1/16, not by doubling.
    settled: bool,
    names: Vec<u8>,
    garbage: usize,
    root: u32,
    live: usize,
}

fn add_signed(v: u64, d: i64) -> u64 {
    if d >= 0 {
        v.saturating_add(d as u64)
    } else {
        v.saturating_sub(d.unsigned_abs())
    }
}

impl Index {
    pub fn new(mode: KeyMode) -> Self {
        Self {
            mode,
            nodes: Vec::new(),
            slot_keys: Vec::new(),
            big_logical: HashMap::new(),
            keys: HashMap::new(),
            free: Vec::new(),
            settled: false,
            names: Vec::new(),
            garbage: 0,
            root: NO_SLOT,
            live: 0,
        }
    }

    pub fn mode(&self) -> KeyMode {
        self.mode
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Approximate heap usage in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<Node>()
            + self.slot_keys.capacity() * 8
            + self.big_logical.capacity() * (std::mem::size_of::<(u32, u64)>() + 8)
            + self.names.capacity()
            + self.keys.capacity() * (std::mem::size_of::<(u64, u32)>() + 8)
            + self.free.capacity() * 4
    }

    // ----- slot mapping -------------------------------------------------------------------

    fn slot(&self, id: FileId) -> Option<u32> {
        match self.mode {
            KeyMode::Direct => {
                let s = u32::try_from(id.key).ok()?;
                let n = self.nodes.get(s as usize)?;
                (n.live() && n.gen == id.gen).then_some(s)
            }
            KeyMode::Hashed => self.keys.get(&id.key).copied(),
        }
    }

    /// Live slot holding `key`, whatever its generation (Direct mode reuse detection).
    fn slot_any_gen(&self, key: u64) -> Option<u32> {
        match self.mode {
            KeyMode::Direct => {
                let s = u32::try_from(key).ok()?;
                self.nodes.get(s as usize).filter(|n| n.live()).map(|_| s)
            }
            KeyMode::Hashed => self.keys.get(&key).copied(),
        }
    }

    fn key_of(&self, slot: u32) -> u64 {
        match self.mode {
            KeyMode::Direct => slot as u64,
            KeyMode::Hashed => self.slot_keys[slot as usize],
        }
    }

    fn id_of(&self, slot: u32) -> FileId {
        match self.mode {
            KeyMode::Direct => FileId::new(slot as u64, self.nodes[slot as usize].gen),
            KeyMode::Hashed => FileId::new(self.slot_keys[slot as usize], 0),
        }
    }

    fn logical_of(&self, slot: u32) -> u64 {
        let n = &self.nodes[slot as usize];
        if n.slack == SLACK_BIG {
            self.big_logical.get(&slot).copied().unwrap_or(0)
        } else {
            n.allocated.saturating_sub(n.slack as u64)
        }
    }

    /// Stores `logical` for a slot whose `allocated` is already set.
    fn set_logical(&mut self, slot: u32, logical: u64) {
        let n = &mut self.nodes[slot as usize];
        match n.allocated.checked_sub(logical).filter(|d| *d < SLACK_BIG as u64) {
            Some(d) => {
                if n.slack == SLACK_BIG {
                    self.big_logical.remove(&slot);
                }
                n.slack = d as u16;
            }
            None => {
                n.slack = SLACK_BIG;
                self.big_logical.insert(slot, logical);
            }
        }
    }

    /// The (slot, generation) pair a child stores to reference `parent`.
    fn parent_link(&self, parent: FileId) -> (u32, u16) {
        match self.mode {
            KeyMode::Direct => match u32::try_from(parent.key) {
                Ok(s) => (s, parent.gen),
                Err(_) => (NO_SLOT, 0),
            },
            KeyMode::Hashed => match self.keys.get(&parent.key) {
                Some(&s) => (s, self.nodes[s as usize].gen),
                None => (NO_SLOT, 0),
            },
        }
    }

    fn alloc_slot(&mut self, id: FileId) -> Option<u32> {
        match self.mode {
            KeyMode::Direct => {
                let s = u32::try_from(id.key).ok().filter(|&s| s != NO_SLOT)?;
                if self.nodes.len() <= s as usize {
                    let (fine, extra) = (self.settled, s as usize + 1 - self.nodes.len());
                    grow(&mut self.nodes, extra, fine);
                    self.nodes.resize(s as usize + 1, Node::default());
                }
                self.nodes[s as usize].gen = id.gen;
                Some(s)
            }
            KeyMode::Hashed => {
                let s = match self.free.pop() {
                    Some(s) => {
                        let n = &mut self.nodes[s as usize];
                        n.gen = n.gen.wrapping_add(1);
                        s
                    }
                    None => {
                        let s = u32::try_from(self.nodes.len()).ok().filter(|&s| s != NO_SLOT)?;
                        let fine = self.settled;
                        grow(&mut self.nodes, 1, fine);
                        grow(&mut self.slot_keys, 1, fine);
                        self.nodes.push(Node::default());
                        self.slot_keys.push(0);
                        s
                    }
                };
                self.slot_keys[s as usize] = id.key;
                self.keys.insert(id.key, s);
                Some(s)
            }
        }
    }

    fn push_name(&mut self, name: &str) -> (u32, u16) {
        let bytes = name.as_bytes();
        let len = bytes.len().min(u16::MAX as usize);
        let off = self.names.len() as u32;
        let fine = self.settled;
        grow(&mut self.names, len, fine);
        self.names.extend_from_slice(&bytes[..len]);
        (off, len as u16)
    }

    fn name_of(&self, slot: u32) -> &str {
        let n = &self.nodes[slot as usize];
        let b = &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize];
        // Names are pushed from &str and truncated only at u16::MAX, which never splits a
        // real file name (NTFS: 255 UTF-16 units, APFS: 255 UTF-8 bytes).
        std::str::from_utf8(b).unwrap_or("?")
    }

    // ----- queries ------------------------------------------------------------------------

    pub fn contains(&self, id: FileId) -> bool {
        self.slot(id).is_some()
    }

    pub fn get(&self, id: FileId) -> Option<NodeInfo<'_>> {
        self.slot(id).map(|s| self.info(s))
    }

    fn info(&self, s: u32) -> NodeInfo<'_> {
        let n = &self.nodes[s as usize];
        NodeInfo {
            id: self.id_of(s),
            parent: self.valid_parent(s).map(|p| self.id_of(p)),
            name: self.name_of(s),
            is_dir: n.flags & F_DIR != 0,
            multi_link: n.flags & F_MULTI_LINK != 0,
            sizes: Sizes::new(self.logical_of(s), n.allocated),
            subtree: n.subtree,
            touched: n.touched,
        }
    }

    fn valid_parent(&self, s: u32) -> Option<u32> {
        if s == self.root {
            return None;
        }
        let n = &self.nodes[s as usize];
        let p = self.nodes.get(n.parent as usize)?;
        (n.parent != s && p.live() && p.gen == n.parent_gen).then_some(n.parent)
    }

    pub fn root(&self) -> Option<FileId> {
        (self.root != NO_SLOT && self.nodes[self.root as usize].live()).then(|| self.id_of(self.root))
    }

    /// Total allocated bytes reachable from the root.
    pub fn total(&self) -> u64 {
        self.root().map_or(0, |_| self.nodes[self.root as usize].subtree)
    }

    pub fn parent_of(&self, id: FileId) -> Option<FileId> {
        self.slot(id).and_then(|s| self.valid_parent(s)).map(|p| self.id_of(p))
    }

    /// Depth below the root (root = 0), `None` if the chain does not reach the root.
    pub fn depth(&self, id: FileId) -> Option<usize> {
        let mut s = self.slot(id)?;
        for d in 0..MAX_DEPTH {
            if s == self.root {
                return Some(d);
            }
            s = self.valid_parent(s)?;
        }
        None
    }

    /// Path components from the root (exclusive) down to `id`.
    /// `None` if the node is unknown or its chain does not reach the root.
    pub fn components(&self, id: FileId) -> Option<Vec<&str>> {
        let mut s = self.slot(id)?;
        let mut out = Vec::new();
        for _ in 0..MAX_DEPTH {
            if s == self.root {
                out.reverse();
                return Some(out);
            }
            out.push(self.name_of(s));
            s = self.valid_parent(s)?;
        }
        None
    }

    /// Full path, `prefix` + components joined by `sep`. Unreachable nodes render as
    /// `prefix<sep>?<sep>name`.
    pub fn path(&self, id: FileId, prefix: &str, sep: char) -> String {
        match self.components(id) {
            Some(c) => {
                let joined = c.join(&sep.to_string());
                if prefix.ends_with(sep) {
                    format!("{prefix}{joined}")
                } else {
                    format!("{prefix}{sep}{joined}")
                }
            }
            None => {
                let name = self.slot_any_gen(id.key).map_or("<gone>", |s| self.name_of(s));
                format!("{prefix}{sep}?{sep}{name}")
            }
        }
    }

    /// Finds full paths (`prefix` + components, as [`Index::path`] renders them) in one pass
    /// over the index: by the last component, confirmed by the whole chain. Case-insensitive,
    /// `/` and `sep` both separate, a trailing separator is ignored. The prefix itself is the
    /// root. `None` for a path outside `prefix` or not in the index.
    pub fn find_paths(&self, prefix: &str, sep: char, paths: &[&str]) -> Vec<Option<FileId>> {
        let split = |p: &str| -> Option<Vec<String>> {
            let lp = p.to_lowercase();
            let lpre = prefix.to_lowercase();
            let lpre = lpre.trim_end_matches([sep, '/']);
            let rest = lp.strip_prefix(lpre)?;
            if !(rest.is_empty() || rest.starts_with([sep, '/'])) {
                return None;
            }
            Some(rest.split([sep, '/']).filter(|c| !c.is_empty()).map(String::from).collect())
        };
        let wanted: Vec<Option<Vec<String>>> = paths.iter().map(|p| split(p)).collect();
        let mut out: Vec<Option<FileId>> = vec![None; paths.len()];
        let mut by_last: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, w) in wanted.iter().enumerate() {
            match w {
                Some(c) if c.is_empty() => out[i] = self.root(),
                Some(c) => by_last.entry(c.last().map(String::as_str).unwrap_or_default()).or_default().push(i),
                None => {}
            }
        }
        if by_last.is_empty() {
            return out;
        }
        for n in self.iter() {
            let Some(list) = by_last.get(n.name.to_lowercase().as_str()) else { continue };
            let Some(chain) = self.components(n.id) else { continue };
            for &i in list {
                let w = wanted[i].as_ref().expect("listed paths are inside the prefix");
                if out[i].is_none() && chain.len() == w.len() && chain.iter().zip(w).all(|(a, b)| a.to_lowercase() == *b) {
                    out[i] = Some(n.id);
                }
            }
        }
        out
    }

    pub fn iter(&self) -> impl Iterator<Item = NodeInfo<'_>> + '_ {
        (0..self.nodes.len() as u32).filter(|&s| self.nodes[s as usize].live()).map(|s| self.info(s))
    }

    /// True if the stored location differs from `parent`/`name`.
    pub fn location_differs(&self, id: FileId, parent: FileId, name: &str) -> bool {
        let Some(s) = self.slot(id) else { return true };
        let (ps, pg) = self.parent_link(parent);
        let n = &self.nodes[s as usize];
        n.parent != ps || n.parent_gen != pg || self.name_of(s) != name
    }

    // ----- bulk load ----------------------------------------------------------------------

    /// Inserts a node without propagating sizes. Use for bootstrap, then call [`finalize`].
    /// Replaces any live node with the same key. Returns false if the key does not fit.
    ///
    /// [`finalize`]: Index::finalize
    pub fn insert(&mut self, id: FileId, parent: FileId, name: &str, is_dir: bool, sizes: Sizes) -> bool {
        if let Some(old) = self.slot_any_gen(id.key) {
            self.kill(old);
        }
        let Some(s) = self.alloc_slot(id) else { return false };
        let (ps, pg) = self.parent_link(parent);
        let (off, len) = self.push_name(name);
        let n = &mut self.nodes[s as usize];
        n.parent = ps;
        n.parent_gen = pg;
        n.name_off = off;
        n.name_len = len;
        n.flags = F_LIVE | if is_dir { F_DIR } else { 0 };
        n.allocated = sizes.allocated;
        n.subtree = sizes.allocated;
        n.touched = 0;
        n.slack = 0;
        self.set_logical(s, sizes.logical);
        self.live += 1;
        true
    }

    /// Records the last activity of `id` (minutes since the Unix epoch). Keeps the later
    /// of the stored and the given value. Returns false if `id` is unknown.
    pub fn set_touched(&mut self, id: FileId, minutes: u32) -> bool {
        let Some(s) = self.slot(id) else { return false };
        let n = &mut self.nodes[s as usize];
        n.touched = n.touched.max(minutes);
        true
    }

    /// Marks `id` as the root. Its parent pointer is ignored from now on.
    pub fn set_root(&mut self, id: FileId) -> bool {
        match self.slot(id) {
            Some(s) => {
                self.root = s;
                self.nodes[s as usize].parent = NO_SLOT;
                true
            }
            None => false,
        }
    }

    pub fn set_multi_link(&mut self, id: FileId, multi: bool) {
        if let Some(s) = self.slot(id) {
            let n = &mut self.nodes[s as usize];
            if multi {
                n.flags |= F_MULTI_LINK;
            } else {
                n.flags &= !F_MULTI_LINK;
            }
        }
    }

    /// Recomputes every subtree size from scratch. O(nodes × depth).
    pub fn finalize(&mut self) {
        for n in self.nodes.iter_mut() {
            n.subtree = if n.live() { n.allocated } else { 0 };
        }
        for s in 0..self.nodes.len() as u32 {
            let n = self.nodes[s as usize];
            if n.live() && n.allocated > 0 {
                self.walk_up(s, n.allocated as i64, false, &mut NullSink);
            }
        }
        // A bootstrap grows the arrays by doubling; drop the unused half once it is done.
        self.nodes.shrink_to_fit();
        self.slot_keys.shrink_to_fit();
        self.names.shrink_to_fit();
        self.keys.shrink_to_fit();
        // From here on the arrays grow by about 1/16 (see `grow`).
        self.settled = true;
    }

    // ----- incremental updates ------------------------------------------------------------

    /// Adds `d` to every valid ancestor of `slot` (not to `slot` itself).
    fn walk_up(&mut self, slot: u32, d: i64, moved: bool, sink: &mut dyn DeltaSink) {
        if slot == self.root {
            return;
        }
        let mut child = slot;
        for _ in 0..MAX_DEPTH {
            let Some(p) = self.valid_parent(child) else { return };
            let n = &mut self.nodes[p as usize];
            n.subtree = add_signed(n.subtree, d);
            let id = self.id_of(p);
            sink.dir(id, d, moved);
            if p == self.root {
                return;
            }
            child = p;
        }
    }

    /// Creates a node with zero size. Stale nodes with the same key but another generation
    /// are removed first. Returns false if `id` already exists.
    pub fn create(&mut self, id: FileId, parent: FileId, name: &str, is_dir: bool, sink: &mut dyn DeltaSink) -> bool {
        if self.contains(id) {
            return false;
        }
        if let Some(old) = self.slot_any_gen(id.key) {
            let old_id = self.id_of(old);
            self.remove(old_id, sink);
        }
        self.insert(id, parent, name, is_dir, Sizes::default())
    }

    fn kill(&mut self, s: u32) {
        let n = &mut self.nodes[s as usize];
        n.flags = 0;
        n.subtree = 0;
        n.allocated = 0;
        n.touched = 0;
        if n.slack == SLACK_BIG {
            self.big_logical.remove(&s);
        }
        n.slack = 0;
        self.garbage += n.name_len as usize;
        self.live -= 1;
        if self.mode == KeyMode::Hashed {
            let key = self.slot_keys[s as usize];
            self.keys.remove(&key);
            self.free.push(s);
        }
        if s == self.root {
            self.root = NO_SLOT;
        }
    }

    /// Removes `id`, subtracting its whole subtree from its ancestors.
    /// Returns the allocated bytes that left the tree, or `None` if `id` is unknown.
    pub fn remove(&mut self, id: FileId, sink: &mut dyn DeltaSink) -> Option<i64> {
        let s = self.slot(id)?;
        let n = self.nodes[s as usize];
        let d = -(n.subtree as i64);
        let logical = self.logical_of(s);
        if d != 0 || logical != 0 {
            sink.file(self.id_of(s), d, -(logical as i64));
            self.walk_up(s, d, false, sink);
        }
        self.kill(s);
        self.maybe_compact();
        Some(d)
    }

    /// Sets a node's own sizes and propagates the allocation delta.
    /// Returns the allocation delta, or `None` if `id` is unknown.
    pub fn set_sizes(&mut self, id: FileId, sizes: Sizes, sink: &mut dyn DeltaSink) -> Option<i64> {
        let s = self.slot(id)?;
        let d_logical = sizes.logical as i64 - self.logical_of(s) as i64;
        let n = &mut self.nodes[s as usize];
        let d_alloc = sizes.allocated as i64 - n.allocated as i64;
        n.allocated = sizes.allocated;
        n.subtree = add_signed(n.subtree, d_alloc);
        self.set_logical(s, sizes.logical);
        if d_alloc != 0 || d_logical != 0 {
            sink.file(self.id_of(s), d_alloc, d_logical);
        }
        if d_alloc != 0 {
            self.walk_up(s, d_alloc, false, sink);
        }
        Some(d_alloc)
    }

    /// Moves/renames `id` under `parent` as `name`. The subtree size leaves the old ancestor
    /// chain and enters the new one, both reported with `moved = true`.
    /// Returns false if `id` is unknown, nothing changed, or the move would create a cycle.
    pub fn relocate(&mut self, id: FileId, parent: FileId, name: &str, sink: &mut dyn DeltaSink) -> bool {
        let Some(s) = self.slot(id) else { return false };
        if !self.location_differs(id, parent, name) {
            return false;
        }
        let (ps, pg) = self.parent_link(parent);
        // Refuse to move a node under itself.
        let mut cur = ps;
        for _ in 0..MAX_DEPTH {
            if cur == s {
                return false;
            }
            match self.nodes.get(cur as usize) {
                Some(n) if n.live() && cur != self.root => cur = n.parent,
                _ => break,
            }
        }
        let size = self.nodes[s as usize].subtree as i64;
        if size != 0 {
            self.walk_up(s, -size, true, sink);
        }
        let old_name_len = self.nodes[s as usize].name_len as usize;
        let same_name = self.name_of(s) == name;
        let (off, len) = if same_name {
            let n = &self.nodes[s as usize];
            (n.name_off, n.name_len)
        } else {
            self.garbage += old_name_len;
            self.push_name(name)
        };
        let n = &mut self.nodes[s as usize];
        n.parent = ps;
        n.parent_gen = pg;
        n.name_off = off;
        n.name_len = len;
        if size != 0 {
            self.walk_up(s, size, true, sink);
        }
        self.maybe_compact();
        true
    }

    fn maybe_compact(&mut self) {
        if self.garbage > 1 << 20 && self.garbage * 2 > self.names.len() {
            self.compact_names();
        }
    }

    /// Rewrites the name arena without garbage.
    pub fn compact_names(&mut self) {
        let mut names = Vec::with_capacity(self.names.len() - self.garbage);
        for n in self.nodes.iter_mut().filter(|n| n.live()) {
            let off = names.len() as u32;
            names.extend_from_slice(&self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]);
            n.name_off = off;
        }
        self.names = names;
        self.garbage = 0;
    }

    /// Directories ordered by subtree size, at most `max_depth` levels below the root.
    pub fn largest_dirs(&self, max_depth: usize, limit: usize) -> Vec<(FileId, u64, usize)> {
        let mut v: Vec<(FileId, u64, usize)> = self
            .iter()
            .filter(|n| n.is_dir)
            .filter_map(|n| self.depth(n.id).filter(|&d| d >= 1 && d <= max_depth).map(|d| (n.id, n.subtree, d)))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(limit);
        v
    }

    /// Brute-force check of the subtree invariant. Returns the first offending node.
    /// O(nodes × depth); for tests and `--verify` runs.
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut expect = vec![0u64; self.nodes.len()];
        for s in 0..self.nodes.len() as u32 {
            let n = &self.nodes[s as usize];
            if !n.live() {
                continue;
            }
            expect[s as usize] += n.allocated;
            let mut c = s;
            if c == self.root {
                continue;
            }
            for _ in 0..MAX_DEPTH {
                let Some(p) = self.valid_parent(c) else { break };
                expect[p as usize] += n.allocated;
                if p == self.root {
                    break;
                }
                c = p;
            }
        }
        for (s, n) in self.nodes.iter().enumerate() {
            if n.live() && n.subtree != expect[s] {
                return Err(format!("slot {s} ({}): subtree {} != expected {}", self.name_of(s as u32), n.subtree, expect[s]));
            }
        }
        Ok(())
    }
}

// ----- persistence ------------------------------------------------------------------------

const SNAP_MAGIC: &[u8; 8] = b"SMIX\0\0\0\x01";
const SNAP_END: &[u8; 8] = b"SMIXEND\x01";

fn put_u16(w: &mut impl std::io::Write, v: u16) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn put_u32(w: &mut impl std::io::Write, v: u32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn put_u64(w: &mut impl std::io::Write, v: u64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn get<const N: usize>(r: &mut impl std::io::Read) -> std::io::Result<[u8; N]> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}
fn bad(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_string())
}

impl Index {
    /// Writes the index in a compact binary form: live slots only, names compacted.
    /// Read back with [`Index::read_from`].
    pub fn write_to(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        // Compact names: offsets are rewritten for live nodes.
        let mut names: Vec<u8> = Vec::with_capacity(self.names.len().saturating_sub(self.garbage));
        let live: Vec<u32> = (0..self.nodes.len() as u32).filter(|&s| self.nodes[s as usize].live()).collect();
        let mut offs: Vec<u32> = Vec::with_capacity(live.len());
        for &s in &live {
            let n = &self.nodes[s as usize];
            offs.push(names.len() as u32);
            names.extend_from_slice(&self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]);
        }
        w.write_all(SNAP_MAGIC)?;
        w.write_all(&[match self.mode {
            KeyMode::Direct => 0,
            KeyMode::Hashed => 1,
        }])?;
        put_u32(w, self.root)?;
        put_u64(w, self.nodes.len() as u64)?;
        put_u64(w, live.len() as u64)?;
        put_u64(w, names.len() as u64)?;
        for (&s, &off) in live.iter().zip(&offs) {
            let n = &self.nodes[s as usize];
            put_u32(w, s)?;
            put_u64(w, self.key_of(s))?;
            put_u32(w, n.parent)?;
            put_u32(w, off)?;
            put_u16(w, n.name_len)?;
            put_u16(w, n.gen)?;
            put_u16(w, n.parent_gen)?;
            put_u16(w, n.flags)?;
            put_u64(w, self.logical_of(s))?;
            put_u64(w, n.allocated)?;
            put_u64(w, n.subtree)?;
            put_u32(w, n.touched)?;
        }
        w.write_all(&names)?;
        // Free slots (Hashed mode reuses them), in order.
        put_u64(w, self.free.len() as u64)?;
        for &f in &self.free {
            put_u32(w, f)?;
        }
        w.write_all(SNAP_END)
    }

    /// Reads an index written by [`Index::write_to`]. Rejects files of another format
    /// version and structurally broken data (slots, parents and names out of range).
    pub fn read_from(r: &mut impl std::io::Read) -> std::io::Result<Index> {
        if &get::<8>(r)? != SNAP_MAGIC {
            return Err(bad("not an index snapshot of this version"));
        }
        let mode = match get::<1>(r)?[0] {
            0 => KeyMode::Direct,
            1 => KeyMode::Hashed,
            _ => return Err(bad("unknown key mode")),
        };
        let root = u32::from_le_bytes(get(r)?);
        let slots = u64::from_le_bytes(get(r)?) as usize;
        let live = u64::from_le_bytes(get(r)?) as usize;
        let names_len = u64::from_le_bytes(get(r)?) as usize;
        if slots > u32::MAX as usize || live > slots || names_len > (u32::MAX as usize) {
            return Err(bad("sizes out of range"));
        }
        let mut ix = Index::new(mode);
        ix.nodes = vec![Node::default(); slots];
        if mode == KeyMode::Hashed {
            ix.slot_keys = vec![0; slots];
        }
        ix.live = live;
        ix.root = root;
        for _ in 0..live {
            let s = u32::from_le_bytes(get(r)?) as usize;
            if s >= slots {
                return Err(bad("slot out of range"));
            }
            let key = u64::from_le_bytes(get(r)?);
            let n = Node {
                parent: u32::from_le_bytes(get(r)?),
                name_off: u32::from_le_bytes(get(r)?),
                name_len: u16::from_le_bytes(get(r)?),
                gen: u16::from_le_bytes(get(r)?),
                parent_gen: u16::from_le_bytes(get(r)?),
                flags: u16::from_le_bytes(get(r)?),
                ..Node::default()
            };
            let logical = u64::from_le_bytes(get(r)?);
            let n = Node { allocated: u64::from_le_bytes(get(r)?), subtree: u64::from_le_bytes(get(r)?), touched: u32::from_le_bytes(get(r)?), ..n };
            if n.flags & F_LIVE == 0 || (n.parent != NO_SLOT && n.parent as usize >= slots) {
                return Err(bad("broken node"));
            }
            if n.name_off as usize + n.name_len as usize > names_len {
                return Err(bad("name out of range"));
            }
            match mode {
                // Direct mode: the slot is the key.
                KeyMode::Direct if key != s as u64 => return Err(bad("key is not its slot")),
                KeyMode::Direct => {}
                KeyMode::Hashed => {
                    ix.keys.insert(key, s as u32);
                    ix.slot_keys[s] = key;
                }
            }
            ix.nodes[s] = n;
            ix.set_logical(s as u32, logical);
        }
        ix.names = vec![0u8; names_len];
        r.read_exact(&mut ix.names)?;
        if std::str::from_utf8(&ix.names).is_err() {
            // Names are concatenated &str, so the whole buffer is valid UTF-8.
            return Err(bad("names are not UTF-8"));
        }
        let free = u64::from_le_bytes(get(r)?) as usize;
        if free > slots {
            return Err(bad("free list out of range"));
        }
        for _ in 0..free {
            let f = u32::from_le_bytes(get(r)?);
            if f as usize >= slots {
                return Err(bad("free slot out of range"));
            }
            ix.free.push(f);
        }
        if &get::<8>(r)? != SNAP_END {
            return Err(bad("truncated snapshot"));
        }
        if root != NO_SLOT && !ix.nodes.get(root as usize).is_some_and(|n| n.live()) {
            return Err(bad("root is not a live node"));
        }
        // Loaded at its exact size.
        ix.settled = true;
        Ok(ix)
    }
}

#[cfg(test)]
mod persist_tests {
    use super::*;

    fn sample(mode: KeyMode) -> Index {
        let mut ix = Index::new(mode);
        let k = |n: u64| FileId::new(n, if mode == KeyMode::Direct { 3 } else { 0 });
        ix.insert(k(5), k(5), "", true, Sizes::default());
        ix.set_root(k(5));
        ix.insert(k(7), k(5), "проект", true, Sizes::default());
        ix.insert(k(9), k(7), "a.bin", false, Sizes::new(100, 4096));
        ix.insert(k(11), k(7), "b.log", false, Sizes::new(10, 512));
        ix.set_touched(k(9), 1234);
        ix.set_multi_link(k(11), true);
        ix.finalize();
        ix.remove(k(11), &mut NullSink);
        ix
    }

    /// id, parent, name, is_dir, multi_link, sizes, subtree, touched.
    type Row = (FileId, Option<FileId>, String, bool, bool, Sizes, u64, u32);

    fn dump(ix: &Index) -> Vec<Row> {
        let mut v: Vec<_> = ix.iter().map(|n| (n.id, n.parent, n.name.to_string(), n.is_dir, n.multi_link, n.sizes, n.subtree, n.touched)).collect();
        v.sort_by_key(|x| x.0);
        v
    }

    #[test]
    fn round_trip_both_modes() {
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let ix = sample(mode);
            let mut buf = Vec::new();
            ix.write_to(&mut buf).unwrap();
            let back = Index::read_from(&mut buf.as_slice()).unwrap();
            assert_eq!(dump(&ix), dump(&back), "{mode:?}");
            assert_eq!(back.len(), ix.len());
            assert_eq!(back.total(), ix.total());
            back.check_invariants().unwrap();
            // Still usable: lookups, paths and new nodes.
            let k = |n: u64| FileId::new(n, if mode == KeyMode::Direct { 3 } else { 0 });
            assert_eq!(back.path(k(9), "R:", '\\'), "R:\\проект\\a.bin");
            let mut back = back;
            assert!(back.create(k(13), k(7), "c", false, &mut NullSink));
            back.set_sizes(k(13), Sizes::new(1, 1024), &mut NullSink);
            assert_eq!(back.total(), ix.total() + 1024);
            back.check_invariants().unwrap();
        }
    }

    #[test]
    fn rejects_damaged_files() {
        let mut buf = Vec::new();
        sample(KeyMode::Hashed).write_to(&mut buf).unwrap();
        assert!(Index::read_from(&mut &buf[..buf.len() - 3]).is_err(), "truncated");
        let mut wrong = buf.clone();
        wrong[7] = 9;
        assert!(Index::read_from(&mut wrong.as_slice()).is_err(), "other version");
        assert!(Index::read_from(&mut &b"junk"[..]).is_err());
    }
}

#[cfg(test)]
mod find_paths_tests {
    use super::*;

    #[test]
    fn finds_folders_by_full_path() {
        let mut ix = Index::new(KeyMode::Hashed);
        let root = FileId::new(1, 0);
        ix.insert(root, root, "", true, Sizes::default());
        ix.set_root(root);
        let a = FileId::new(2, 0);
        let b = FileId::new(3, 0);
        let b2 = FileId::new(4, 0);
        let f = FileId::new(5, 0);
        ix.insert(a, root, "Projects", true, Sizes::default());
        ix.insert(b, a, "target", true, Sizes::default());
        ix.insert(b2, root, "target", true, Sizes::default());
        ix.insert(f, b, "big.bin", false, Sizes::new(100, 100));
        ix.finalize();
        let r = ix.find_paths("D:", '\\', &["D:\\projects\\TARGET\\", "D:/target", "D:\\", "C:\\Projects", "D:\\nope", "D:\\Projectsx"]);
        assert_eq!(r, vec![Some(b), Some(b2), Some(root), None, None, None]);
        assert_eq!(ix.get(b).unwrap().subtree, 100);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Rec {
        files: Vec<(FileId, i64)>,
        dirs: Vec<(FileId, i64, bool)>,
    }
    impl DeltaSink for Rec {
        fn file(&mut self, id: FileId, d: i64, _: i64) {
            self.files.push((id, d));
        }
        fn dir(&mut self, id: FileId, d: i64, moved: bool) {
            self.dirs.push((id, d, moved));
        }
    }

    fn id(k: u64) -> FileId {
        FileId::new(k, 1)
    }

    /// root(5) / a(10) / b(11) / f(20, 4096 bytes)
    fn small(mode: KeyMode) -> Index {
        let mut ix = Index::new(mode);
        ix.insert(id(5), id(5), "", true, Sizes::default());
        ix.set_root(id(5));
        ix.insert(id(10), id(5), "a", true, Sizes::default());
        ix.insert(id(11), id(10), "b", true, Sizes::default());
        ix.insert(id(20), id(11), "f", false, Sizes::new(4000, 4096));
        ix.finalize();
        ix
    }

    #[test]
    fn finalize_and_paths() {
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let ix = small(mode);
            assert_eq!(ix.total(), 4096);
            assert_eq!(ix.get(id(10)).unwrap().subtree, 4096);
            assert_eq!(ix.path(id(20), "D:", '\\'), "D:\\a\\b\\f");
            assert_eq!(ix.path(id(5), "D:", '\\'), "D:\\");
            assert_eq!(ix.path(id(20), "/", '/'), "/a/b/f");
            assert_eq!(ix.path(id(5), "/", '/'), "/");
            assert_eq!(ix.depth(id(20)), Some(3));
            ix.check_invariants().unwrap();
        }
    }

    #[test]
    fn root_self_parent_does_not_loop() {
        let mut ix = Index::new(KeyMode::Direct);
        // NTFS: record 5's $FILE_NAME parent is record 5 itself.
        ix.insert(id(5), id(5), ".", true, Sizes::default());
        ix.insert(id(30), id(5), "x", false, Sizes::new(10, 4096));
        ix.set_root(id(5));
        ix.finalize();
        assert_eq!(ix.total(), 4096);
        assert_eq!(ix.depth(id(5)), Some(0));
    }

    #[test]
    fn set_sizes_propagates_and_reports() {
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let mut ix = small(mode);
            let mut rec = Rec::default();
            assert_eq!(ix.set_sizes(id(20), Sizes::new(10_000, 12_288), &mut rec), Some(8192));
            assert_eq!(rec.files, vec![(ix.get(id(20)).unwrap().id, 8192)]);
            assert_eq!(rec.dirs.len(), 3, "b, a, root");
            assert!(rec.dirs.iter().all(|&(_, d, m)| d == 8192 && !m));
            assert_eq!(ix.total(), 12_288);
            ix.check_invariants().unwrap();
        }
    }

    #[test]
    fn relocate_is_physically_neutral() {
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let mut ix = small(mode);
            ix.insert(id(12), id(5), "c", true, Sizes::default());
            ix.finalize();
            let mut rec = Rec::default();
            assert!(ix.relocate(id(20), id(12), "g", &mut rec));
            assert!(rec.files.is_empty(), "moves never report file deltas");
            assert!(rec.dirs.iter().all(|&(_, _, m)| m));
            let net: i64 = rec.dirs.iter().filter(|d| Some(d.0) == ix.root()).map(|d| d.1).sum();
            assert_eq!(net, 0, "root sees -S then +S");
            assert_eq!(ix.get(id(10)).unwrap().subtree, 0);
            assert_eq!(ix.get(id(12)).unwrap().subtree, 4096);
            assert_eq!(ix.path(id(20), "D:", '\\'), "D:\\c\\g");
            ix.check_invariants().unwrap();
        }
    }

    #[test]
    fn relocate_refuses_cycles() {
        let mut ix = small(KeyMode::Direct);
        assert!(!ix.relocate(id(10), id(11), "loop", &mut NullSink));
        assert!(!ix.relocate(id(10), id(10), "self", &mut NullSink));
        ix.check_invariants().unwrap();
    }

    #[test]
    fn relocate_same_location_is_noop() {
        let mut ix = small(KeyMode::Direct);
        assert!(!ix.relocate(id(20), id(11), "f", &mut NullSink));
    }

    #[test]
    fn remove_subtracts_subtree() {
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let mut ix = small(mode);
            let mut rec = Rec::default();
            assert_eq!(ix.remove(id(20), &mut rec), Some(-4096));
            assert_eq!(ix.total(), 0);
            assert_eq!(ix.remove(id(20), &mut rec), None, "second remove is a no-op");
            ix.check_invariants().unwrap();
        }
    }

    #[test]
    fn stale_generation_is_replaced_on_create() {
        let mut ix = small(KeyMode::Direct);
        // Record 20 reused with sequence 2: the old file must leave the tree.
        assert!(!ix.contains(FileId::new(20, 2)));
        assert!(ix.create(FileId::new(20, 2), id(10), "new", false, &mut NullSink));
        assert!(!ix.contains(id(20)));
        assert_eq!(ix.total(), 0);
        assert_eq!(ix.path(FileId::new(20, 2), "D:", '\\'), "D:\\a\\new");
        ix.check_invariants().unwrap();
    }

    #[test]
    fn create_existing_is_noop() {
        let mut ix = small(KeyMode::Direct);
        assert!(!ix.create(id(20), id(5), "dup", false, &mut NullSink));
        assert_eq!(ix.path(id(20), "D:", '\\'), "D:\\a\\b\\f");
    }

    #[test]
    fn stale_parent_pointer_stops_propagation() {
        let mut ix = small(KeyMode::Direct);
        // Delete dir b although it still has a child (missed events), then reuse its record.
        ix.remove(id(11), &mut NullSink);
        ix.create(FileId::new(11, 2), id(5), "other", true, &mut NullSink);
        // f still points at slot 11 with generation 1: growth must not leak into "other".
        ix.set_sizes(id(20), Sizes::new(1, 8192), &mut NullSink);
        assert_eq!(ix.get(FileId::new(11, 2)).unwrap().subtree, 0);
        assert_eq!(ix.total(), 0);
        assert_eq!(ix.depth(id(20)), None);
        assert!(ix.path(id(20), "D:", '\\').contains("?"));
        ix.check_invariants().unwrap();
    }

    #[test]
    fn hashed_slot_reuse_bumps_generation() {
        let mut ix = small(KeyMode::Hashed);
        ix.remove(id(11), &mut NullSink); // orphan f
        ix.create(FileId::new(99, 0), id(5), "reused", true, &mut NullSink);
        ix.set_sizes(id(20), Sizes::new(1, 8192), &mut NullSink);
        assert_eq!(ix.get(FileId::new(99, 0)).unwrap().subtree, 0);
        ix.check_invariants().unwrap();
    }

    #[test]
    fn node_is_40_bytes_and_logical_sizes_survive() {
        assert_eq!(std::mem::size_of::<Node>(), 40);
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let mut ix = small(mode);
            // Rounded up (slack), sparse (logical > allocated), huge slack, empty.
            let cases = [Sizes::new(5000, 8192), Sizes::new(10 << 30, 4096), Sizes::new(1, 1 << 30), Sizes::new(0, 0)];
            for (i, sz) in cases.iter().enumerate() {
                let f = id(50 + i as u64);
                ix.insert(f, id(11), &format!("f{i}"), false, *sz);
            }
            ix.finalize();
            for (i, sz) in cases.iter().enumerate() {
                assert_eq!(ix.get(id(50 + i as u64)).unwrap().sizes, *sz, "{mode:?} case {i}");
            }
            // Changing sizes moves values in and out of the side table.
            ix.set_sizes(id(51), Sizes::new(4000, 4096), &mut NullSink);
            ix.set_sizes(id(50), Sizes::new(1 << 40, 0), &mut NullSink);
            assert_eq!(ix.get(id(51)).unwrap().sizes, Sizes::new(4000, 4096));
            assert_eq!(ix.get(id(50)).unwrap().sizes, Sizes::new(1 << 40, 0));
            ix.remove(id(50), &mut NullSink);
            // Only f2 (huge slack) is left in the side table: f1 got small, f0 is gone.
            assert_eq!(ix.big_logical.len(), 1, "{mode:?}");
            // A snapshot round trip keeps them.
            let mut buf = Vec::new();
            ix.write_to(&mut buf).unwrap();
            let back = Index::read_from(&mut buf.as_slice()).unwrap();
            for i in 1..cases.len() as u64 {
                assert_eq!(back.get(id(50 + i)).map(|n| n.sizes), ix.get(id(50 + i)).map(|n| n.sizes));
            }
        }
    }

    #[test]
    fn compaction_keeps_names() {
        let mut ix = small(KeyMode::Hashed);
        for i in 0..20_000u64 {
            let long = format!("{i}-{}", "x".repeat(100));
            ix.relocate(id(20), id(11), &long, &mut NullSink);
        }
        ix.compact_names();
        assert!(ix.path(id(20), "D:", '\\').starts_with("D:\\a\\b\\19999-"));
        assert_eq!(ix.path(id(11), "D:", '\\'), "D:\\a\\b");
    }

    #[test]
    fn largest_dirs_orders_by_size() {
        let mut ix = small(KeyMode::Direct);
        ix.insert(id(12), id(5), "big", true, Sizes::default());
        ix.insert(id(21), id(12), "g", false, Sizes::new(1, 1 << 20));
        ix.finalize();
        let top = ix.largest_dirs(1, 10);
        assert_eq!(top.iter().map(|t| t.0.key).collect::<Vec<_>>(), vec![12, 10]);
    }
}

/// Makes room for `extra` more items, growing by about 1/16 of the capacity (at least 4096),
/// not by doubling, once the index is built (`finalize` or a loaded snapshot); while building,
/// doubling. The node and name arrays of a drive are hundreds of MB.
fn grow<T>(v: &mut Vec<T>, extra: usize, fine: bool) {
    if v.len() + extra > v.capacity() {
        if fine {
            let step = (v.capacity() / 16).max(extra).max(4096);
            v.reserve_exact(step);
        } else {
            // Building: amortized doubling (a 1/16 step would copy the arrays ~16 times over).
            v.reserve(extra);
        }
    }
}

#[cfg(test)]
mod grow_tests {
    #[test]
    fn grows_by_a_sixteenth_not_double() {
        let mut v: Vec<u8> = Vec::with_capacity(1 << 20);
        v.resize(1 << 20, 0);
        super::grow(&mut v, 1, true);
        assert!(v.capacity() >= (1 << 20) + 1 && v.capacity() <= (1 << 20) + (1 << 16) + 64, "{}", v.capacity());
        let mut e: Vec<u8> = Vec::new();
        super::grow(&mut e, 10, true);
        assert!(e.capacity() >= 4096);
    }
}
