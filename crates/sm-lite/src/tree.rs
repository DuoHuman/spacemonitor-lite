// Synced from the SpaceMonitor app's design kit; local changes may be overwritten by the next sync.
//! The folder tree of the Storage page: children of the open folders, largest first.

use std::collections::HashMap;

use sm_host_core::Target;

// ---- Storage tree ----

/// One child in the Storage tree or table.
#[derive(Clone, Debug)]
pub struct TreeItem {
    pub id: sm_core::FileId,
    pub name: String,
    pub is_dir: bool,
    /// Allocated size of the subtree (of the file itself for files).
    pub size: u64,
    /// Logical size of the object itself (files only; 0 for directories).
    pub logical: u64,
    /// Last activity of the object itself, minutes since the epoch; 0 = unknown.
    pub touched: u32,
    /// Direct children, counted only for the rows of the current folder.
    pub items: Option<u32>,
    pub multi_link: bool,
}

/// Children of one folder: the largest `limit`, and what is left over (count, size).
#[derive(Clone, Debug, Default)]
pub struct TreeLevel {
    pub items: Vec<TreeItem>,
    pub rest: (usize, u64),
}

/// What the Storage page asks for: folders open in the tree, the folder shown in the
/// table, the object in the inspector.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeRequest {
    pub gen: u64,
    pub expanded: Vec<sm_core::FileId>,
    pub current: Option<sm_core::FileId>,
    pub selected: Option<sm_core::FileId>,
}

#[derive(Clone, Debug)]
pub struct TreeView {
    pub root: sm_core::FileId,
    pub total: u64,
    /// Children per folder, for the expanded folders, the root and the current folder.
    pub levels: HashMap<sm_core::FileId, TreeLevel>,
    /// The folder shown in the table (the root when the requested one is gone).
    pub current: sm_core::FileId,
    pub current_size: u64,
    /// Full path of the current folder; a child's path is `current_path + sep + name`.
    pub current_path: String,
    pub sep: char,
    /// Root to the current folder: (id, display name).
    pub crumbs: Vec<(sm_core::FileId, String)>,
    /// The inspected object with its full path and its parent's size.
    pub selected: Option<(TreeItem, String, u64)>,
}

fn tree_item(n: &sm_core::NodeInfo<'_>) -> TreeItem {
    TreeItem {
        id: n.id,
        name: n.name.to_string(),
        is_dir: n.is_dir,
        size: n.subtree,
        logical: if n.is_dir { 0 } else { n.sizes.logical },
        touched: n.touched,
        items: None,
        multi_link: n.multi_link,
    }
}

/// Children of the requested folders in one pass over the index (the index keeps parent
/// links only), the largest `limit` per folder. Ids that no longer exist (after a rebuild)
/// fall back to the root.
pub fn tree(ix: &sm_core::Index, target: &Target, req: &TreeRequest, limit: usize) -> Option<TreeView> {
    let root = ix.root()?;
    let current = req.current.filter(|c| ix.get(*c).is_some_and(|n| n.is_dir)).unwrap_or(root);
    let mut wanted: std::collections::HashSet<sm_core::FileId> = req.expanded.iter().copied().filter(|id| ix.contains(*id)).collect();
    wanted.insert(root);
    wanted.insert(current);
    let mut levels: HashMap<sm_core::FileId, Vec<TreeItem>> = HashMap::new();
    for n in ix.iter() {
        if n.id == root {
            continue;
        }
        if let Some(p) = n.parent.filter(|p| wanted.contains(p)) {
            levels.entry(p).or_default().push(tree_item(&n));
        }
    }
    let mut out: HashMap<sm_core::FileId, TreeLevel> = HashMap::new();
    for (p, mut v) in levels {
        v.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        let rest = v.split_off(v.len().min(limit));
        out.insert(p, TreeLevel { items: v, rest: (rest.len(), rest.iter().map(|i| i.size).sum()) });
    }
    // Direct children of the folders listed in the current table.
    if let Some(level) = out.get(&current) {
        let dirs: std::collections::HashSet<sm_core::FileId> = level.items.iter().filter(|i| i.is_dir).map(|i| i.id).collect();
        if !dirs.is_empty() {
            let mut counts: HashMap<sm_core::FileId, u32> = HashMap::new();
            for n in ix.iter() {
                if let Some(p) = n.parent.filter(|p| dirs.contains(p)) {
                    *counts.entry(p).or_default() += 1;
                }
            }
            if let Some(level) = out.get_mut(&current) {
                for i in level.items.iter_mut().filter(|i| i.is_dir) {
                    i.items = Some(counts.get(&i.id).copied().unwrap_or(0));
                }
            }
        }
    }
    let mut crumbs = Vec::new();
    let mut c = Some(current);
    while let Some(id) = c {
        let name = if id == root { target.label() } else { ix.get(id).map(|n| n.name.to_string()).unwrap_or_default() };
        crumbs.push((id, name));
        c = if id == root { None } else { ix.parent_of(id) };
        if crumbs.len() > sm_core::index::MAX_DEPTH {
            break;
        }
    }
    crumbs.reverse();
    let (prefix, sep) = target.path_style();
    let selected = req.selected.and_then(|s| ix.get(s)).map(|n| {
        let parent_size = n.parent.and_then(|p| ix.get(p)).map_or(n.subtree, |p| p.subtree);
        let path = if n.id == root { target.label() } else { ix.path(n.id, &prefix, sep) };
        let mut item = tree_item(&n);
        if n.id == root {
            item.name = target.label();
        }
        (item, path, parent_size)
    });
    Some(TreeView {
        root,
        total: ix.total(),
        levels: out,
        current,
        current_size: ix.get(current).map_or(0, |n| n.subtree),
        current_path: if current == root { prefix.clone() } else { ix.path(current, &prefix, sep) },
        sep,
        crumbs,
        selected,
    })
}

