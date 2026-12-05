//! The tools as plain functions over the state, returning JSON. Paths, sizes and times only,
//! never file contents; results are capped; nothing is deleted, moved or stopped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use sm_core::fmt::bytes;
use sm_core::{Index, Touched};
use sm_host_core::{snapshot, space, Backend, Progress, Target};

/// Hard cap on rows returned by any tool.
pub const MAX_ROWS: usize = 200;
/// A saved snapshot younger than this is used as is; an older one only when the index
/// cannot be built (a whole drive without administrator rights).
const FRESH_SECS: i64 = 600;

pub struct Loaded {
    pub index: Index,
    /// Unix seconds the index reflects.
    pub as_of: i64,
    /// "snapshot" (SpaceMonitor Lite's saved index) or "built" (by this server).
    pub source: &'static str,
    pub note: Option<String>,
}

pub struct State {
    pub target: Option<Target>,
    pub index: RwLock<Option<Loaded>>,
    pub progress: Arc<Progress>,
    pub error: Mutex<Option<String>>,
}

impl State {
    pub fn new(target: Option<Target>) -> Arc<State> {
        Arc::new(State { target, index: RwLock::new(None), progress: Arc::new(Progress::default()), error: Mutex::new(None) })
    }

    /// Loads or builds the index on a background thread; tools report progress until it is
    /// ready (the MCP handshake never waits for it). The saved snapshot is only read.
    pub fn start_indexing(self: &Arc<Self>) {
        let Some(t) = self.target.clone() else { return };
        let me = self.clone();
        std::thread::spawn(move || {
            let saved = snapshot::load(&snapshot::path_for(&t), &t).ok().flatten();
            let now = sm_host_core::unix_now();
            let loaded = match saved {
                Some((meta, ix)) if now - meta.saved_unix < FRESH_SECS => Ok(Loaded { index: ix, as_of: meta.saved_unix, source: "snapshot", note: None }),
                saved => match Backend::open_with(&t, Vec::new(), Some(me.progress.clone())) {
                    Ok(mut b) => Ok(Loaded { index: b.take_index(), as_of: sm_host_core::unix_now(), source: "built", note: None }),
                    Err(e) => match saved {
                        Some((meta, ix)) => Ok(Loaded {
                            index: ix,
                            as_of: meta.saved_unix,
                            source: "snapshot",
                            note: Some(format!("could not read {} now ({e:#}); answering from SpaceMonitor Lite's last snapshot", t.label())),
                        }),
                        None if t.whole_volume() => Err(format!(
                            "{e:#}. Either point --target at a folder ({}\\ reads the drive as a folder), or open the drive once in SpaceMonitor Lite as administrator: its saved index is then used",
                            t.label()
                        )),
                        None => Err(format!("{e:#}")),
                    },
                },
            };
            match loaded {
                Ok(l) => {
                    tracing::info!(target = %t.label(), nodes = l.index.len(), source = l.source, "mcp_index_ready");
                    *me.index.write().unwrap() = Some(l);
                }
                Err(e) => {
                    tracing::error!(target = %t.label(), error = %e, "mcp_index_failed");
                    *me.error.lock().unwrap() = Some(e);
                }
            }
        });
    }

    /// Runs `f` on the index, or says why it cannot.
    fn with_index<T>(&self, f: impl FnOnce(&Index, &Target) -> T) -> Result<T> {
        let Some(t) = &self.target else { bail!("no target: start the server with --target <folder or drive>") };
        if let Some(e) = self.error.lock().unwrap().clone() {
            bail!("indexing {} failed: {e}", t.label());
        }
        match self.index.read().unwrap().as_ref() {
            Some(l) => Ok(f(&l.index, t)),
            None => {
                let (done, total) = self.progress.get();
                let pct = if total > 0 { format!("{}%", done * 100 / total) } else { format!("{done} entries scanned") };
                Err(anyhow!("index of {} is still being built ({pct}); retry in a few seconds", t.label()))
            }
        }
    }
}

fn limit(args: &Value, default: usize) -> usize {
    args["limit"].as_u64().map_or(default, |l| l as usize).clamp(1, MAX_ROWS)
}

pub fn status(s: &State) -> Result<Value> {
    let index = match (s.index.read().unwrap().as_ref(), s.error.lock().unwrap().clone()) {
        (Some(l), _) => json!({
            "state": "ready", "nodes": l.index.len(), "bytes": l.index.total(), "size_h": bytes(l.index.total()),
            "source": l.source, "as_of_unix": l.as_of, "age_s": sm_host_core::unix_now() - l.as_of, "note": l.note,
        }),
        (None, Some(e)) => json!({"state": "failed", "error": e}),
        (None, None) if s.target.is_some() => {
            let (done, total) = s.progress.get();
            json!({"state": "building", "done": done, "total": total})
        }
        _ => json!({"state": "none"}),
    };
    let disk = s.target.as_ref().and_then(|t| space::disk_space(t).ok()).map(|(t, f)| json!({"total": t, "free": f, "free_h": bytes(f)}));
    Ok(json!({
        "server": "spacemonitor-lite", "version": env!("CARGO_PKG_VERSION"),
        "target": s.target.as_ref().map(Target::label), "administrator": space::is_elevated(),
        "index": index, "disk": disk,
    }))
}

pub fn largest_dirs(s: &State, args: &Value) -> Result<Value> {
    let depth = args["depth"].as_u64().unwrap_or(2).clamp(1, 6) as usize;
    let n = limit(args, 30);
    s.with_index(|ix, t| {
        let (prefix, sep) = t.path_style();
        let rows: Vec<Value> = ix
            .largest_dirs(depth, n)
            .into_iter()
            .map(|(id, size, d)| json!({"path": ix.path(id, &prefix, sep), "bytes": size, "size_h": bytes(size), "depth": d}))
            .collect();
        json!({"target": t.label(), "total": ix.total(), "folders": rows})
    })
}

pub fn folder_summary(s: &State, args: &Value) -> Result<Value> {
    let path = args["path"].as_str().ok_or_else(|| anyhow!("path is required"))?.to_string();
    let n = limit(args, 20);
    s.with_index(|ix, t| -> Result<Value> {
        let (prefix, sep) = t.path_style();
        let id = ix.find_paths(&prefix, sep, &[path.as_str()]).into_iter().next().flatten().ok_or_else(|| anyhow!("{path} is not in the index of {}", t.label()))?;
        let node = ix.get(id).ok_or_else(|| anyhow!("{path} is gone"))?;
        let (mut files, mut dirs) = (0u64, 0u64);
        let mut children: Vec<(sm_core::FileId, u64, bool)> = Vec::new();
        let mut newest = 0u32;
        for n in ix.iter() {
            if n.parent == Some(id) && n.id != id {
                children.push((n.id, n.subtree, n.is_dir));
                if n.is_dir {
                    dirs += 1;
                } else {
                    files += 1;
                }
                newest = newest.max(n.touched);
            }
        }
        children.sort_by(|a, b| b.1.cmp(&a.1));
        let now = Touched::from_unix_secs(sm_host_core::unix_now());
        let rows: Vec<Value> = children
            .iter()
            .take(n)
            .map(|(cid, size, is_dir)| json!({"path": ix.path(*cid, &prefix, sep), "bytes": size, "size_h": bytes(*size), "folder": is_dir}))
            .collect();
        Ok(json!({
            "path": path, "bytes": node.subtree, "size_h": bytes(node.subtree), "files": files, "folders": dirs,
            "newest_change_min_ago": (newest != 0).then(|| now.saturating_sub(newest)), "largest": rows,
        }))
    })?
}

pub fn search_files(s: &State, args: &Value) -> Result<Value> {
    let query = args["query"].as_str().ok_or_else(|| anyhow!("query is required"))?.to_string();
    let fuzzy = args["fuzzy"].as_bool().unwrap_or(false);
    let n = limit(args, 50);
    s.with_index(|ix, t| -> Result<Value> {
        let (prefix, sep) = t.path_style();
        let q = sm_core::search::parse(&query, fuzzy);
        if let Some(e) = q.error() {
            bail!("{e}");
        }
        let now = Touched::from_unix_secs(sm_host_core::unix_now());
        let r = sm_core::search::search_ordered(ix, &q, &prefix, sep, now, n, sm_core::search::Order::Best);
        let rows: Vec<Value> = r
            .hits
            .iter()
            .filter_map(|h| {
                let node = ix.get(h.id)?;
                Some(json!({"path": ix.path(h.id, &prefix, sep), "bytes": h.size, "size_h": bytes(h.size), "folder": node.is_dir,
                    "changed_min_ago": (node.touched != 0).then(|| now.saturating_sub(node.touched))}))
            })
            .collect();
        Ok(json!({"query": query, "total": r.total, "results": rows}))
    })?
}

pub fn find_duplicates(s: &State, args: &Value) -> Result<Value> {
    let min_mb = args["min_mb"].as_u64().unwrap_or(10).max(1);
    let budget_gb = args["budget_gb"].as_f64().unwrap_or(2.0).clamp(0.1, 100.0);
    let n = limit(args, 20);
    let opts = sm_host_core::dupes::Options { mode: sm_core::dupes::Mode::Hash, min_size: min_mb << 20, budget: Some((budget_gb * (1u64 << 30) as f64) as u64) };
    // The plan needs the index; hashing reads files and runs without holding it.
    let (cands, label) = s.with_index(|ix, t| (sm_host_core::dupes::plan(ix, t, &opts), t.label()))?;
    let r = sm_host_core::dupes::confirm(cands, &opts, &sm_host_core::dupes::Control::default());
    let groups: Vec<Value> = r
        .groups
        .iter()
        .take(n)
        .map(|g| json!({"bytes_each": g.size, "size_h": bytes(g.size), "copies": g.paths.len(), "extra_bytes": g.wasted, "paths": g.paths}))
        .collect();
    Ok(json!({
        "target": label, "min_mb": min_mb, "groups": groups, "extra_bytes": r.wasted(), "extra_h": bytes(r.wasted()),
        "complete": r.complete(), "read_bytes": r.hashed_bytes,
        "note": if r.complete() { "" } else { "stopped at the read budget: raise budget_gb to check every group" },
    }))
}

pub fn top_processes(args: &Value) -> Result<Value> {
    let by_cpu = args["by"].as_str() == Some("cpu");
    let n = limit(args, 15);
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let (a, _) = sm_host_core::procio::snapshot();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(1000));
    let (b, denied) = sm_host_core::procio::snapshot();
    let secs = t0.elapsed().as_secs_f64();
    let prev: HashMap<(u32, u64), u64> = a.iter().map(|p| ((p.pid, p.start), p.mem.cpu_100ns)).collect();
    // Programs: processes with the same executable summed.
    let mut by: HashMap<String, (String, String, u32, u64, f64)> = HashMap::new();
    for p in &b {
        let key = if p.exe.is_empty() { p.name.to_lowercase() } else { p.exe.to_lowercase() };
        let e = by.entry(key).or_insert_with(|| (p.name.clone(), p.exe.clone(), 0, 0, 0.0));
        e.2 += 1;
        e.3 += p.mem.commit;
        if let Some(c) = prev.get(&(p.pid, p.start)) {
            e.4 += p.mem.cpu_100ns.saturating_sub(*c) as f64 / (secs * 1e7 * cpus) * 100.0;
        }
    }
    let mut v: Vec<_> = by.into_values().collect();
    if by_cpu {
        v.sort_by(|x, y| y.4.total_cmp(&x.4));
    } else {
        v.sort_by(|x, y| y.3.cmp(&x.3));
    }
    let rows: Vec<Value> = v
        .into_iter()
        .take(n)
        .map(|(name, exe, procs, commit, cpu)| json!({"program": name, "exe": exe, "processes": procs, "memory": commit, "memory_h": bytes(commit), "cpu_pct": (cpu * 10.0).round() / 10.0}))
        .collect();
    Ok(json!({"by": if by_cpu { "cpu" } else { "memory" }, "programs": rows, "unreadable_processes": denied}))
}

/// Tool names, for `--tools`.
pub const TOOL_NAMES: [&str; 6] = ["status", "largest_dirs", "folder_summary", "search_files", "find_duplicates", "top_processes"];

/// Runs a tool by name (the debug `query` mode).
pub fn call(s: &State, name: &str, args: &Value) -> Result<Value> {
    match name {
        "status" => status(s),
        "largest_dirs" => largest_dirs(s, args),
        "folder_summary" => folder_summary(s, args),
        "search_files" => search_files(s, args),
        "find_duplicates" => find_duplicates(s, args),
        "top_processes" => top_processes(args),
        _ => bail!("no tool {name}; tools: {}", TOOL_NAMES.join(", ")),
    }
}
