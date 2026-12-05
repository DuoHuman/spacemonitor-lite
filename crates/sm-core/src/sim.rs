//! In-memory model file system for property tests (feature `testkit`).
//!
//! [`ModelFs`] holds the ground truth. Random [`Op`]s mutate it and report what a backend
//! would emit: [`ModelFs::apply_journal`] yields journal-style changes (no sizes, dirty
//! markers, secondary hard link names), [`ModelFs::apply_scan`] yields scanner-style
//! authoritative upserts. `ModelFs` also implements [`Resolver`], so the engine can re-read
//! sizes from it. Backend crates render the same model into their native formats (MFT
//! records, USN buffers, real directories) to test their translation layers end to end.

use std::collections::BTreeMap;

use crate::index::Index;
use crate::model::{Change, Entry, FileId, Resolved, Resolver, Sizes};

/// Small deterministic PRNG (xorshift64*), so tests need no external crates.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `0..n` (n > 0).
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len() as u64) as usize]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MNode {
    pub gen: u16,
    pub is_dir: bool,
    pub logical: u64,
    /// All names of the object as (parent key, name). Directories have exactly one.
    pub links: Vec<(u64, String)>,
}

impl MNode {
    /// The primary link: smallest (parent, name). Backends must use the same rule.
    pub fn primary(&self) -> &(u64, String) {
        self.links.iter().min().expect("at least one link")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Mkdir { parent: u64, name: String },
    Create { parent: u64, name: String },
    Resize { key: u64, logical: u64 },
    Rename { key: u64, link: usize, parent: u64, name: String },
    Delete { key: u64 },
    Link { key: u64, parent: u64, name: String },
    Unlink { key: u64, link: usize },
}

#[derive(Clone, Debug)]
pub struct ModelFs {
    pub nodes: BTreeMap<u64, MNode>,
    pub root: u64,
    pub cluster: u64,
    /// Files with `logical <= resident_limit` occupy no clusters (NTFS resident data).
    pub resident_limit: u64,
    /// Whether ids carry generations (NTFS sequence numbers) and keys get reused.
    pub use_gens: bool,
    next_key: u64,
    free: Vec<(u64, u16)>,
}

const NAMES: [&str; 12] =
    ["target", "debug", "deps", "node_modules", ".venv", "cache", "a.rlib", "b.pdb", "data.bin", "x", "Temp", "ext4.vhdx"];

impl ModelFs {
    /// A model with root `root_key` and keys allocated from `first_key` upwards.
    pub fn new(root_key: u64, first_key: u64, use_gens: bool) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(root_key, MNode { gen: 1, is_dir: true, logical: 0, links: vec![(root_key, String::new())] });
        Self { nodes, root: root_key, cluster: 4096, resident_limit: 0, use_gens, next_key: first_key, free: Vec::new() }
    }

    pub fn id(&self, key: u64) -> FileId {
        let gen = if self.use_gens { self.nodes[&key].gen } else { 0 };
        FileId::new(key, gen)
    }

    pub fn allocated_for(&self, logical: u64) -> u64 {
        if logical <= self.resident_limit {
            0
        } else {
            logical.div_ceil(self.cluster) * self.cluster
        }
    }

    pub fn sizes(&self, key: u64) -> Sizes {
        let n = &self.nodes[&key];
        Sizes::new(n.logical, if n.is_dir { 0 } else { self.allocated_for(n.logical) })
    }

    pub fn total_allocated(&self) -> u64 {
        self.nodes.keys().map(|k| self.sizes(*k).allocated).sum()
    }

    pub fn entry(&self, key: u64) -> Entry {
        let n = &self.nodes[&key];
        let (p, name) = n.primary().clone();
        Entry {
            id: self.id(key),
            parent: if key == self.root { self.id(key) } else { self.id(p) },
            name,
            is_dir: n.is_dir,
            sizes: self.sizes(key),
            extra_links: (n.links.len() - 1) as u16,
        }
    }

    /// Path of the primary link, components joined by `/`, root = "".
    pub fn path(&self, key: u64) -> String {
        let mut parts = Vec::new();
        let mut k = key;
        while k != self.root {
            let (p, name) = self.nodes[&k].primary();
            parts.push(name.as_str());
            k = *p;
        }
        parts.reverse();
        parts.join("/")
    }

    fn is_ancestor(&self, anc: u64, mut k: u64) -> bool {
        loop {
            if k == anc {
                return true;
            }
            if k == self.root {
                return false;
            }
            k = self.nodes[&k].primary().0;
        }
    }

    fn has_children(&self, dir: u64) -> bool {
        self.nodes.iter().any(|(k, n)| *k != dir && n.links.iter().any(|(p, _)| *p == dir))
    }

    fn alloc_key(&mut self, rng: &mut Rng) -> (u64, u16) {
        if self.use_gens && !self.free.is_empty() && rng.chance(50) {
            let i = rng.below(self.free.len() as u64) as usize;
            let (k, g) = self.free.swap_remove(i);
            return (k, g.wrapping_add(1).max(1));
        }
        let k = self.next_key;
        self.next_key += 1;
        (k, 1)
    }

    /// Generates a random valid operation for the current state.
    pub fn random_op(&self, rng: &mut Rng) -> Op {
        let dirs: Vec<u64> = self.nodes.iter().filter(|(_, n)| n.is_dir).map(|(k, _)| *k).collect();
        let files: Vec<u64> = self.nodes.iter().filter(|(_, n)| !n.is_dir).map(|(k, _)| *k).collect();
        let others: Vec<u64> = self.nodes.keys().copied().filter(|k| *k != self.root).collect();
        loop {
            let nm = format!("{}{}", rng.pick(&NAMES), rng.below(4));
            match rng.below(100) {
                0..=14 => return Op::Mkdir { parent: *rng.pick(&dirs), name: nm },
                15..=39 => return Op::Create { parent: *rng.pick(&dirs), name: nm },
                40..=64 if !files.is_empty() => {
                    let logical = match rng.below(4) {
                        0 => 0,
                        1 => rng.below(2_000),
                        2 => rng.below(10 << 20),
                        _ => rng.below(5 << 30),
                    };
                    return Op::Resize { key: *rng.pick(&files), logical };
                }
                65..=76 if !others.is_empty() => {
                    let key = *rng.pick(&others);
                    let parent = *rng.pick(&dirs);
                    if self.is_ancestor(key, parent) {
                        continue;
                    }
                    let link = rng.below(self.nodes[&key].links.len() as u64) as usize;
                    return Op::Rename { key, link, parent, name: nm };
                }
                77..=88 if !others.is_empty() => {
                    let key = *rng.pick(&others);
                    let n = &self.nodes[&key];
                    if n.links.len() > 1 {
                        return Op::Unlink { key, link: rng.below(n.links.len() as u64) as usize };
                    }
                    if n.is_dir && self.has_children(key) {
                        continue;
                    }
                    return Op::Delete { key };
                }
                89..=99 if !files.is_empty() => {
                    let key = *rng.pick(&files);
                    if self.nodes[&key].links.len() >= 4 {
                        continue;
                    }
                    return Op::Link { key, parent: *rng.pick(&dirs), name: nm };
                }
                _ => continue,
            }
        }
    }

    /// Applies `op` to the model. Returns the key it touched (new key for creations).
    pub fn apply(&mut self, op: &Op, rng: &mut Rng) -> u64 {
        match op {
            Op::Mkdir { parent, name } | Op::Create { parent, name } => {
                let (key, gen) = self.alloc_key(rng);
                let is_dir = matches!(op, Op::Mkdir { .. });
                self.nodes.insert(key, MNode { gen, is_dir, logical: 0, links: vec![(*parent, name.clone())] });
                key
            }
            Op::Resize { key, logical } => {
                self.nodes.get_mut(key).expect("file").logical = *logical;
                *key
            }
            Op::Rename { key, link, parent, name } => {
                self.nodes.get_mut(key).expect("node").links[*link] = (*parent, name.clone());
                *key
            }
            Op::Delete { key } => {
                let n = self.nodes.remove(key).expect("node");
                if self.use_gens {
                    self.free.push((*key, n.gen));
                }
                *key
            }
            Op::Link { key, parent, name } => {
                self.nodes.get_mut(key).expect("file").links.push((*parent, name.clone()));
                *key
            }
            Op::Unlink { key, link } => {
                self.nodes.get_mut(key).expect("node").links.remove(*link);
                *key
            }
        }
    }

    /// Applies `op` and returns what a change journal (USN-like) would report.
    pub fn apply_journal(&mut self, op: &Op, rng: &mut Rng) -> Vec<Change> {
        let removed_id = match op {
            Op::Delete { key } => Some(self.id(*key)),
            _ => None,
        };
        let unlinked = match op {
            Op::Unlink { key, link } => Some(self.nodes[key].links[*link].clone()),
            _ => None,
        };
        let key = self.apply(op, rng);
        let up = |m: &Self, parent: u64, name: &str| Change::Upsert {
            id: m.id(key),
            parent: m.id(parent),
            name: name.to_string(),
            is_dir: m.nodes[&key].is_dir,
            sizes: None,
            authoritative: false,
        };
        match op {
            Op::Mkdir { parent, name } => vec![up(self, *parent, name)],
            Op::Create { parent, name } => vec![up(self, *parent, name), Change::Dirty { id: self.id(key), closed: true }],
            Op::Resize { .. } => vec![Change::Dirty { id: self.id(key), closed: true }],
            Op::Rename { parent, name, .. } => vec![up(self, *parent, name)],
            Op::Delete { .. } => vec![Change::Remove { id: removed_id.expect("set above") }],
            Op::Link { parent, name, .. } => vec![up(self, *parent, name), Change::Dirty { id: self.id(key), closed: true }],
            Op::Unlink { .. } => {
                let (p, name) = unlinked.expect("set above");
                vec![up(self, p, &name), Change::Dirty { id: self.id(key), closed: true }]
            }
        }
    }

    /// Applies `op` and returns what a scanner diff would report (authoritative state).
    pub fn apply_scan(&mut self, op: &Op, rng: &mut Rng) -> Vec<Change> {
        if let Op::Delete { key } = op {
            let id = self.id(*key);
            self.apply(op, rng);
            return vec![Change::Remove { id }];
        }
        let key = self.apply(op, rng);
        let e = self.entry(key);
        vec![Change::Upsert { id: e.id, parent: e.parent, name: e.name, is_dir: e.is_dir, sizes: Some(e.sizes), authoritative: true }]
    }

    /// Builds an index from the model, as a bootstrap would.
    pub fn build_index(&self, mode: crate::index::KeyMode) -> Index {
        let mut ix = Index::new(mode);
        // Parents first so hashed mode can link them.
        let mut keys: Vec<u64> = self.nodes.keys().copied().collect();
        keys.sort_by_key(|k| if *k == self.root { (0, *k) } else { (1 + self.path(*k).split('/').count(), *k) });
        for k in keys {
            let e = self.entry(k);
            ix.insert(e.id, e.parent, &e.name, e.is_dir, e.sizes);
            ix.set_multi_link(e.id, e.extra_links > 0);
        }
        ix.set_root(self.id(self.root));
        ix.finalize();
        ix
    }

    /// Compares an index against the model; returns a description of the first mismatch.
    pub fn check_index(&self, ix: &Index) -> Result<(), String> {
        ix.check_invariants()?;
        if ix.len() != self.nodes.len() {
            return Err(format!("index has {} nodes, model {}", ix.len(), self.nodes.len()));
        }
        if ix.total() != self.total_allocated() {
            return Err(format!("index total {} != model total {}", ix.total(), self.total_allocated()));
        }
        for k in self.nodes.keys() {
            let id = self.id(*k);
            let n = ix.get(id).ok_or_else(|| format!("{id:?} ({}) missing", self.path(*k)))?;
            if n.sizes != self.sizes(*k) {
                return Err(format!("{}: sizes {:?} != {:?}", self.path(*k), n.sizes, self.sizes(*k)));
            }
            let comps = ix.components(id).ok_or_else(|| format!("{} unreachable", self.path(*k)))?;
            if comps.join("/") != self.path(*k) {
                return Err(format!("path {} != {}", comps.join("/"), self.path(*k)));
            }
        }
        Ok(())
    }
}

impl Resolver for ModelFs {
    fn resolve(&mut self, id: FileId) -> anyhow::Result<Resolved> {
        Ok(match self.nodes.get(&id.key) {
            Some(n) if !self.use_gens || n.gen == id.gen => Resolved::Present(self.entry(id.key)),
            _ => Resolved::Gone,
        })
    }
}
