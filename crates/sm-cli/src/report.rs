//! Text reports. Every line goes to stdout and to the log (target `out`).

use sm_core::fmt::{bytes, delta};
use sm_core::{Engine, FileId, Index};
use sm_host_core::Target;

use crate::out;

pub fn path(ix: &Index, target: &Target, id: FileId) -> String {
    let (prefix, sep) = target.path_style();
    ix.path(id, &prefix, sep)
}

pub fn top(ix: &Index, target: &Target, depth: usize, limit: usize) {
    let total = ix.total().max(1);
    out!("{:>10}  {:>5}  path", "size", "share");
    for (id, size, _) in ix.largest_dirs(depth, limit) {
        out!("{:>10}  {:>4.1}%  {}", bytes(size), size as f64 * 100.0 / total as f64, path(ix, target, id));
    }
}

pub fn search(ix: &Index, target: &Target, query: &str, fuzzy: bool, limit: usize) {
    let (prefix, sep) = target.path_style();
    let q = sm_core::search::parse(query, fuzzy);
    if let Some(e) = q.error() {
        out!("error: {e}");
        return;
    }
    let now = sm_core::Touched::from_unix_secs(sm_host_core::unix_now());
    let t0 = std::time::Instant::now();
    let r = sm_core::search::search(ix, &q, &prefix, sep, now, limit);
    let ms = t0.elapsed().as_millis() as u64;
    for h in &r.hits {
        out!("{:>10}  {}", bytes(h.size), ix.path(h.id, &prefix, sep));
    }
    out!("{} objects ({} shown) in {} ms over {} nodes", r.total, r.hits.len(), ms, ix.len());
    tracing::info!(query, fuzzy, total = r.total, ms, nodes = ix.len(), "search");
}

pub fn dupes(ix: &Index, target: &Target, opts: &sm_host_core::dupes::Options, limit: usize) {
    use std::sync::atomic::Ordering;
    let ctl = sm_host_core::dupes::Control::default();
    let done = std::sync::atomic::AtomicBool::new(false);
    let r = std::thread::scope(|s| {
        // Progress on stderr every 2 s (not logged).
        s.spawn(|| {
            let p = &ctl.progress;
            let mut last = std::time::Instant::now();
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if last.elapsed().as_secs() >= 2 {
                    last = std::time::Instant::now();
                    eprintln!(
                        "  ... {}/{} files, {} read",
                        p.files_done.load(Ordering::Relaxed),
                        p.files_total.load(Ordering::Relaxed),
                        bytes(p.bytes_done.load(Ordering::Relaxed))
                    );
                }
            }
        });
        let r = sm_host_core::dupes::run(ix, target, opts, &ctl);
        done.store(true, Ordering::Relaxed);
        r
    });
    let confirmed = if r.mode == sm_core::dupes::Mode::Hash { "same content" } else { "UNCONFIRMED, metadata only" };
    out!("  {:>10} {:>5} {:>10}  paths ({})", "wasted", "count", "size", confirmed);
    for g in r.groups.iter().take(limit) {
        out!("  {:>10} {:>5} {:>10}  {}", bytes(g.wasted), format!("x{}", g.paths.len()), bytes(g.size), g.paths[0]);
        for (i, p) in g.paths.iter().enumerate().skip(1) {
            let sz = if g.sizes[i] != g.size { format!("  ({})", bytes(g.sizes[i])) } else { String::new() };
            out!("  {:>10} {:>5} {:>10}  {p}{sz}", "", "", "");
        }
    }
    if r.groups.len() > limit {
        out!("... {} more groups (--limit)", r.groups.len() - limit);
    }
    if !r.hard_links.is_empty() {
        out!("");
        out!("{} hard-linked set(s) skipped (one file under several names, no space wasted)", r.hard_links.len());
        for l in r.hard_links.iter().take(5) {
            out!("  {:>10}  {}", bytes(l.size), l.paths.join("  =  "));
        }
    }
    for (p, e) in r.error_samples.iter().take(5) {
        out!("  error  {p}: {e}");
    }
    out!("");
    let stop = if r.cancelled {
        format!(", CANCELLED, {} candidate groups unconfirmed", r.unconfirmed_groups)
    } else if r.budget_hit {
        format!(", BUDGET reached, {} candidate groups unconfirmed", r.unconfirmed_groups)
    } else {
        String::new()
    };
    out!(
        "{} duplicate groups, {} wasted (mode {}, files >= {}); {} candidate groups / {} files; read {} from {} files; \
         skipped cloud/offline {}, reparse {}, dedup {}, changed {}; shared blocks {} not counted; errors {}; {:.2?}{stop}",
        r.groups.len(),
        bytes(r.wasted()),
        r.mode.label(),
        bytes(opts.min_size),
        r.candidate_groups,
        r.candidate_files,
        bytes(r.hashed_bytes),
        r.files_hashed,
        r.skipped_cloud,
        r.skipped_reparse,
        r.skipped_dedup,
        r.skipped_changed,
        bytes(r.shared_bytes),
        r.errors,
        r.elapsed
    );
    tracing::info!(
        mode = r.mode.label(),
        groups = r.groups.len(),
        wasted = r.wasted(),
        candidates = r.candidate_groups,
        candidate_files = r.candidate_files,
        hashed_bytes = r.hashed_bytes,
        files_hashed = r.files_hashed,
        skipped_cloud = r.skipped_cloud,
        skipped_reparse = r.skipped_reparse,
        skipped_dedup = r.skipped_dedup,
        shared_bytes = r.shared_bytes,
        skipped_changed = r.skipped_changed,
        hard_links = r.hard_links.len(),
        errors = r.errors,
        complete = r.complete(),
        ms = r.elapsed.as_millis() as u64,
        "dupes"
    );
}

/// One `watch` report.
pub fn watch_tick(engine: &Engine, target: &Target, window: usize, used: Option<(u64, i64)>, free: Option<u64>) {
    let w = engine.window(window);
    let mut head = format!("[{}] {}  {} in {}m", hms_now(), target.label(), delta(w.physical), window);
    if let Some(f) = free {
        head.push_str(&format!("  free {}", bytes(f)));
    }
    if let Some((_, used_delta)) = used {
        head.push_str(&format!("  unexplained {}", delta(used_delta - w.physical)));
    }
    head.push_str(&format!("  pending {}", engine.pending_len()));
    out!("{head}");
    let c = engine.culprit(&w, 0.8);
    if c.total > 0 {
        if let Some((id, g)) = c.chain.last() {
            let share = *g as f64 * 100.0 / c.total as f64;
            let p = path(&engine.index, target, *id);
            out!("  culprit   {} {} ({share:.0}% of growth)", delta(*g), p);
            tracing::info!(window, growth = *g, total = c.total, share = share as u64, path = %p, "culprit");
        }
        for (id, g) in c.children.iter().take(3) {
            out!("    child   {} {}", delta(*g), path(&engine.index, target, *id));
        }
    }
    for (id, d) in w.top_dirs(6).into_iter().filter(|(id, _)| Some(*id) != engine.index.root()).take(5) {
        let moved = if d.moved != 0 { format!(" (moved {})", delta(d.moved)) } else { String::new() };
        out!("  dir       {} {}{moved}", delta(d.growth()), path(&engine.index, target, id));
    }
    for (id, d) in w.top_files(5) {
        out!("  file      {} {}", delta(d), path(&engine.index, target, id));
    }
}

/// `HH:MM:SS` in UTC without pulling a date crate.
pub fn hms_now() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{:02}:{:02}:{:02}Z", (s / 3600) % 24, (s / 60) % 60, s % 60)
}
