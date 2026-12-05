//! File name search over the [`Index`], in the spirit of Everything.
//!
//! Query syntax (case-insensitive):
//!
//! | Syntax | Meaning |
//! |---|---|
//! | `foo bar` | name contains `foo` **and** `bar` |
//! | `apk\|aab` | either alternative |
//! | `!tmp` | name does not contain `tmp` |
//! | `*.apk`, `app-?.log` | wildcards: `*` any run, `?` one character; matched against the **whole** name |
//! | `releases\2.0` (contains `\` or `/`) | matched against the full path |
//! | `ext:apk;aab` | extension is one of |
//! | `size:>1gb`, `size:<10mb`, `size:1mb..1gb` | allocated size (directories: whole subtree) |
//! | `age:<7d`, `age:>30d` (`m`, `h`, `d`) | time since last activity |
//! | `file:` / `folder:` | only files / only folders |
//! | `path:proj` | full path contains `proj` |
//! | `regex:^v\d+\.log$`, `!regex:…` | regular expression on the name, case-insensitive; on the full path when it contains `\\` or `/`; no spaces (use `\s`) |
//!
//! Fuzzy mode treats the free text as one subsequence pattern (`rlsapk` finds
//! `release-app.apk`) and ranks by an fzf-like score. Modifiers still apply.
//!
//! Matching runs over every node, so it avoids allocation for ASCII names; full paths are
//! only built for nodes that already passed the name terms.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::index::Index;
use crate::model::FileId;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pat {
    /// Substring (lower-case).
    Sub(String),
    /// Wildcard over the whole text (lower-case).
    Glob(String),
    /// Regular expression, found anywhere in the text (anchor with `^…$`).
    Re(Re),
}

/// A compiled expression, compared by its source.
#[derive(Clone, Debug)]
struct Re(regex::Regex);

impl PartialEq for Re {
    fn eq(&self, o: &Self) -> bool {
        self.0.as_str() == o.0.as_str()
    }
}

impl Eq for Re {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    alts: Vec<Pat>,
    negate: bool,
    on_path: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    terms: Vec<Term>,
    ext: Vec<String>,
    size: Option<(u64, u64)>,
    /// Age in minutes, inclusive range.
    age: Option<(u32, u32)>,
    /// `Some(true)` folders only, `Some(false)` files only.
    dirs: Option<bool>,
    fuzzy: Option<String>,
    path_sub: Vec<String>,
    /// A `regex:` term that does not compile; the query then matches nothing.
    error: Option<String>,
}

impl Query {
    /// Why the query cannot run (an invalid `regex:`), for the UI.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
            && self.ext.is_empty()
            && self.size.is_none()
            && self.age.is_none()
            && self.fuzzy.is_none()
            && self.path_sub.is_empty()
            // `file:` or `folder:` alone is a query too (all files, all folders).
            && self.dirs.is_none()
    }
}

/// Parses `1gb`, `10mb`, `512k`, `100` (bytes).
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mul) = [
        ("tb", 1u64 << 40),
        ("gb", 1 << 30),
        ("mb", 1 << 20),
        ("kb", 1 << 10),
        ("t", 1 << 40),
        ("g", 1 << 30),
        ("m", 1 << 20),
        ("k", 1 << 10),
        ("b", 1),
    ]
    .iter()
    .find_map(|(suf, m)| s.strip_suffix(suf).map(|n| (n.to_string(), *m)))
    .unwrap_or((s.clone(), 1));
    let v: f64 = num.trim().parse().ok()?;
    (v >= 0.0).then_some((v * mul as f64) as u64)
}

/// Parses `30m`, `5h`, `7d`, `2w` to minutes.
fn parse_age(s: &str) -> Option<u32> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mul) = [("w", 7 * 1440u32), ("d", 1440), ("h", 60), ("m", 1)]
        .iter()
        .find_map(|(suf, m)| s.strip_suffix(suf).map(|n| (n.to_string(), *m)))?;
    let v: f64 = num.trim().parse().ok()?;
    Some((v * mul as f64) as u32)
}

/// `>x`, `<x`, `>=x`, `<=x`, `a..b`, `x` (exact-ish: treated as >= x).
fn parse_range<T: Copy + Ord + Default>(s: &str, max: T, one: impl Fn(&str) -> Option<T>) -> Option<(T, T)> {
    if let Some((a, b)) = s.split_once("..") {
        return Some((one(a)?, one(b)?));
    }
    if let Some(r) = s.strip_prefix(">=").or_else(|| s.strip_prefix('>')) {
        return Some((one(r)?, max));
    }
    if let Some(r) = s.strip_prefix("<=").or_else(|| s.strip_prefix('<')) {
        return Some((T::default(), one(r)?));
    }
    Some((one(s)?, max))
}

pub fn parse(q: &str, fuzzy: bool) -> Query {
    let mut out = Query::default();
    let mut free: Vec<&str> = Vec::new();
    for tok in q.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("ext:") {
            out.ext.extend(v.split([';', ',', '|']).filter(|e| !e.is_empty()).map(|e| e.trim_start_matches('.').to_string()));
        } else if let Some(v) = lower.strip_prefix("size:") {
            out.size = parse_range(v, u64::MAX, parse_size);
        } else if let Some(v) = lower.strip_prefix("age:") {
            out.age = parse_range(v, u32::MAX, parse_age);
        } else if lower == "file:" || lower == "files:" {
            out.dirs = Some(false);
        } else if lower == "folder:" || lower == "folders:" || lower == "dir:" {
            out.dirs = Some(true);
        } else if let Some((negate, v)) = tok.strip_prefix("regex:").map(|v| (false, v)).or_else(|| tok.strip_prefix("!regex:").map(|v| (true, v))) {
            if v.is_empty() {
                continue;
            }
            // A path expression names a separator: `\\` (escaped backslash) or `/`.
            let on_path = v.contains("\\\\") || v.contains('/');
            match regex::RegexBuilder::new(v).case_insensitive(true).size_limit(1 << 20).build() {
                Ok(re) => out.terms.push(Term { alts: vec![Pat::Re(Re(re))], negate, on_path }),
                Err(e) => out.error = Some(format!("regex: {e}")),
            }
        } else if let Some(v) = tok.strip_prefix("path:") {
            if !v.is_empty() {
                out.path_sub.push(v.to_lowercase().replace('/', "\\"));
            }
        } else {
            free.push(tok);
        }
    }
    if fuzzy {
        let f: String = free.concat().to_lowercase();
        if !f.is_empty() {
            out.fuzzy = Some(f);
        }
        return out;
    }
    for tok in free {
        let (negate, body) = match tok.strip_prefix('!') {
            Some(b) if !b.is_empty() => (true, b),
            _ => (false, tok),
        };
        let on_path = body.contains(['\\', '/']);
        let alts = body
            .split('|')
            .filter(|a| !a.is_empty())
            .map(|a| {
                let a = a.to_lowercase();
                let a = if on_path { a.replace('/', "\\") } else { a };
                if a.contains(['*', '?']) {
                    Pat::Glob(a)
                } else {
                    Pat::Sub(a)
                }
            })
            .collect::<Vec<_>>();
        if !alts.is_empty() {
            out.terms.push(Term { alts, negate, on_path });
        }
    }
    out
}

/// Case-insensitive `hay` contains `needle` (already lower-case); no allocation for ASCII.
fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle.is_ascii() {
        let (h, n) = (hay.as_bytes(), needle.as_bytes());
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(needle)
}

/// Byte-level wildcard match for ASCII text and pattern, without allocation.
fn glob_ascii(t: &[u8], p: &[u8]) -> bool {
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti].to_ascii_lowercase()) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Wildcard match of the whole `text` against lower-case `pat` (`*`, `?`).
pub fn glob_ci(text: &str, pat: &str) -> bool {
    if text.is_ascii() && pat.is_ascii() {
        return glob_ascii(text.as_bytes(), pat.as_bytes());
    }
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn pat_match(text: &str, p: &Pat) -> bool {
    match p {
        Pat::Sub(s) => contains_ci(text, s),
        Pat::Glob(g) => glob_ci(text, g),
        Pat::Re(r) => r.0.is_match(text),
    }
}

/// fzf-like subsequence score of lower-case `pat` in `name`, or `None` if not all characters
/// appear in order. Higher is better: consecutive runs and word starts score more.
pub fn fuzzy_score(name: &str, pat: &str) -> Option<i32> {
    // Cheap rejection first: most names do not contain the pattern as a subsequence.
    if name.is_ascii() && pat.is_ascii() {
        let mut it = pat.bytes().peekable();
        for b in name.bytes() {
            if it.peek().is_some_and(|c| *c == b.to_ascii_lowercase()) {
                it.next();
            }
        }
        if it.peek().is_some() {
            return None;
        }
    }
    let n: Vec<char> = name.chars().collect();
    let lower: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    if lower.len() != n.len() {
        // Rare length-changing lowercase (e.g. 'İ'): fall back to a plain check.
        return contains_ci(name, pat).then_some(1);
    }
    let p: Vec<char> = pat.chars().collect();
    let mut score = 0i32;
    let mut pi = 0;
    let mut prev_match: Option<usize> = None;
    for (i, c) in lower.iter().enumerate() {
        if pi == p.len() {
            break;
        }
        if *c == p[pi] {
            let boundary =
                i == 0 || matches!(n[i - 1], '-' | '_' | '.' | ' ' | '+' | '(' | '[') || (n[i].is_uppercase() && n[i - 1].is_lowercase());
            score += 1;
            if boundary {
                score += 8;
            }
            if i == 0 {
                score += 6;
            }
            match prev_match {
                Some(j) if j + 1 == i => score += 5,
                Some(j) => score -= ((i - j - 1) as i32).min(5),
                None => {}
            }
            prev_match = Some(i);
            pi += 1;
        }
    }
    (pi == p.len()).then(|| score * 100 / (n.len() as i32 + 10))
}

fn ext_of(name: &str) -> Option<&str> {
    name.rsplit_once('.').map(|(_, e)| e).filter(|e| !e.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub id: FileId,
    /// Fuzzy score (0 in normal mode).
    pub score: i32,
    /// Allocated size (directories: subtree).
    pub size: u64,
}

pub struct Results {
    /// Up to `limit` hits in the requested [`Order`].
    pub hits: Vec<Hit>,
    /// All matches, including those beyond `limit`.
    pub total: usize,
}

/// Which matches survive the `limit` and how they are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    /// Best fuzzy score first, otherwise largest first.
    #[default]
    Best,
    /// Most recently touched first; unknown time last.
    Newest,
    /// Least recently touched first; unknown time last.
    Oldest,
}

/// Runs `q` over `index`, best (or largest) first. `now_min` is the
/// [`crate::model::Touched`] time base for `age:`.
pub fn search(index: &Index, q: &Query, prefix: &str, sep: char, now_min: u32, limit: usize) -> Results {
    search_ordered(index, q, prefix, sep, now_min, limit, Order::Best)
}

/// [`search`] keeping the first `limit` matches in `order`: the whole match set is ranked
/// before the cut, so `Order::Newest` returns the newest `limit`, not the largest.
pub fn search_ordered(index: &Index, q: &Query, prefix: &str, sep: char, now_min: u32, limit: usize, order: Order) -> Results {
    // Min-heap of the best `limit` by (time rank, score, size); time rank is 0 for `Best`.
    let mut heap: BinaryHeap<Reverse<(i64, i32, u64, FileId)>> = BinaryHeap::new();
    let mut total = 0usize;
    if q.is_empty() || q.error.is_some() {
        return Results { hits: Vec::new(), total: 0 };
    }
    let root = index.root();
    for n in index.iter() {
        if Some(n.id) == root {
            continue;
        }
        if let Some(d) = q.dirs {
            if n.is_dir != d {
                continue;
            }
        }
        if !q.ext.is_empty() && (n.is_dir || !ext_of(n.name).is_some_and(|e| q.ext.iter().any(|x| e.eq_ignore_ascii_case(x)))) {
            continue;
        }
        let size = if n.is_dir { n.subtree } else { n.sizes.allocated };
        if let Some((lo, hi)) = q.size {
            if size < lo || size > hi {
                continue;
            }
        }
        if let Some((lo, hi)) = q.age {
            if n.touched == 0 {
                continue;
            }
            let age = now_min.saturating_sub(n.touched);
            if age < lo || age > hi {
                continue;
            }
        }
        let mut score = 0;
        if let Some(f) = &q.fuzzy {
            match fuzzy_score(n.name, f) {
                Some(s) => score = s,
                None => continue,
            }
        }
        // Name terms first (cheap), path terms afterwards.
        if !q.terms.iter().filter(|t| !t.on_path).all(|t| t.alts.iter().any(|p| pat_match(n.name, p)) != t.negate) {
            continue;
        }
        if q.terms.iter().any(|t| t.on_path) || !q.path_sub.is_empty() {
            let path = index.path(n.id, prefix, sep).to_lowercase().replace('/', "\\");
            if !q.terms.iter().filter(|t| t.on_path).all(|t| t.alts.iter().any(|p| pat_match(&path, p)) != t.negate) {
                continue;
            }
            if !q.path_sub.iter().all(|s| path.contains(s.as_str())) {
                continue;
            }
        }
        total += 1;
        // Unknown time (0) ranks below every known one in both time orders.
        let rank = match order {
            Order::Best => 0,
            Order::Newest => i64::from(n.touched),
            Order::Oldest if n.touched == 0 => i64::MIN,
            Order::Oldest => -i64::from(n.touched),
        };
        let key = (rank, score, size, n.id);
        if heap.len() < limit {
            heap.push(Reverse(key));
        } else if heap.peek().is_some_and(|Reverse(min)| key > *min) {
            heap.pop();
            heap.push(Reverse(key));
        }
    }
    let mut keys: Vec<(i64, i32, u64, FileId)> = heap.into_iter().map(|Reverse(k)| k).collect();
    keys.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)));
    let hits = keys.into_iter().map(|(_, score, size, id)| Hit { id, score, size }).collect();
    Results { hits, total }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::KeyMode;
    use crate::model::Sizes;

    fn index() -> Index {
        let mut ix = Index::new(KeyMode::Hashed);
        let root = FileId::new(1, 0);
        ix.insert(root, root, "", true, Sizes::default());
        ix.set_root(root);
        let mut next = 2u64;
        let mut dir = |ix: &mut Index, parent: FileId, name: &str| {
            let id = FileId::new(next, 0);
            next += 1;
            ix.insert(id, parent, name, true, Sizes::default());
            id
        };
        let rel = dir(&mut ix, root, "releases");
        let wt = dir(&mut ix, root, "_wt_rel_14213");
        let tmp = dir(&mut ix, root, "Temp");
        let files: [(FileId, &str, u64, u32); 7] = [
            (rel, "pulse-2.0+14213-x86_64.apk", 60 << 20, 1000),
            (rel, "pulse-2.0+14213-arm64-v8a.apk", 55 << 20, 1000),
            (wt, "app-release.apk", 40 << 20, 900),
            (tmp, "full-main-debug-x64.apk", 400 << 20, 10),
            (tmp, "notes.txt", 1 << 10, 10),
            (tmp, "Отчёт.log", 5 << 20, 10),
            // Time unknown.
            (tmp, "unknown.bin", 2 << 20, 0),
        ];
        for (i, (p, name, size, t)) in files.iter().enumerate() {
            let id = FileId::new(100 + i as u64, 0);
            ix.insert(id, *p, name, false, Sizes::new(*size, *size));
            ix.set_touched(id, *t);
        }
        ix.finalize();
        ix
    }

    fn names(ix: &Index, q: &str, fuzzy: bool) -> Vec<String> {
        let r = search(ix, &parse(q, fuzzy), "D:", '\\', 1010, 100);
        r.hits.iter().map(|h| ix.get(h.id).unwrap().name.to_string()).collect()
    }

    #[test]
    fn wildcard_and_order() {
        let ix = index();
        let n = names(&ix, "*.apk", false);
        assert_eq!(n.len(), 4);
        assert_eq!(n[0], "full-main-debug-x64.apk", "largest first");
        assert!(names(&ix, "*.ap", false).is_empty(), "wildcards match the whole name");
        assert_eq!(names(&ix, "pulse-2.0+14213-?86_64.apk", false), vec!["pulse-2.0+14213-x86_64.apk"]);
    }

    #[test]
    fn file_or_folder_alone_is_a_query() {
        let ix = index();
        assert!(!names(&ix, "file:", false).is_empty(), "every file");
        assert!(names(&ix, "file:", false).len() > names(&ix, "*.apk", false).len() - 1);
        assert!(!names(&ix, "folder:", false).is_empty(), "every folder");
    }

    #[test]
    fn and_or_not_and_path() {
        let ix = index();
        assert_eq!(names(&ix, "pulse arm64", false), vec!["pulse-2.0+14213-arm64-v8a.apk"]);
        assert_eq!(names(&ix, "notes|отчёт", false).len(), 2);
        assert_eq!(names(&ix, "*.apk !debug !pulse", false), vec!["app-release.apk"]);
        assert_eq!(names(&ix, "_wt_rel_14213\\ *.apk", false), vec!["app-release.apk"]);
        assert_eq!(names(&ix, "path:temp ext:apk", false), vec!["full-main-debug-x64.apk"]);
        assert_eq!(names(&ix, "ОТЧЁТ", false), vec!["Отчёт.log"], "case-insensitive Cyrillic");
    }

    #[test]
    fn regex_terms() {
        let ix = index();
        assert_eq!(names(&ix, r"regex:^pulse-\d\.\d\+\d+-x86", false), vec!["pulse-2.0+14213-x86_64.apk"]);
        assert_eq!(names(&ix, r"regex:\.(apk|log)$ !regex:pulse|debug", false), vec!["app-release.apk", "Отчёт.log"]);
        assert_eq!(names(&ix, "regex:^ОТЧЁТ", false), vec!["Отчёт.log"], "case-insensitive");
        // On the path: the expression names a separator.
        assert_eq!(names(&ix, r"regex:temp\\.*\.txt$", false), vec!["notes.txt"]);
        let bad = parse("regex:(unclosed", false);
        assert!(bad.error().is_some());
        assert!(search(&ix, &bad, "D:", '\\', 1010, 10).hits.is_empty());
    }

    #[test]
    fn modifiers() {
        let ix = index();
        assert_eq!(names(&ix, "ext:apk size:>100mb", false), vec!["full-main-debug-x64.apk"]);
        assert_eq!(names(&ix, "ext:apk size:50mb..58mb", false), vec!["pulse-2.0+14213-arm64-v8a.apk"]);
        assert_eq!(names(&ix, "age:<2h file:", false).len(), 3);
        assert_eq!(names(&ix, "folder: rel", false), vec!["releases", "_wt_rel_14213"], "folders by subtree size");
        assert_eq!(parse_size("1.5gb"), Some(1610612736));
        assert_eq!(parse_age("2w"), Some(2 * 7 * 1440));
    }

    #[test]
    fn fuzzy_ranks_word_starts() {
        let ix = index();
        let n = names(&ix, "fmd", true);
        assert_eq!(n.first().map(String::as_str), Some("full-main-debug-x64.apk"));
        assert!(names(&ix, "zzz", true).is_empty());
        assert!(fuzzy_score("release-app.apk", "rlsapk").is_some());
        assert!(fuzzy_score("app.apk", "rls").is_none());
        let a = fuzzy_score("app-release.apk", "apre").unwrap();
        let b = fuzzy_score("xaxpxrxe.txt", "apre").unwrap();
        assert!(a > b, "word starts beat scattered matches ({a} vs {b})");
    }

    fn ordered(ix: &Index, q: &str, limit: usize, order: Order) -> Vec<String> {
        let r = search_ordered(ix, &parse(q, false), "D:", '\\', 1010, limit, order);
        r.hits.iter().map(|h| ix.get(h.id).unwrap().name.to_string()).collect()
    }

    #[test]
    fn time_orders_rank_before_the_cap() {
        let ix = index();
        assert_eq!(
            ordered(&ix, "file:", 100, Order::Newest),
            vec![
                "pulse-2.0+14213-x86_64.apk",
                "pulse-2.0+14213-arm64-v8a.apk",
                "app-release.apk",
                "full-main-debug-x64.apk",
                "Отчёт.log",
                "notes.txt",
                "unknown.bin",
            ],
            "newest first, ties by size, unknown last"
        );
        assert_eq!(
            ordered(&ix, "file:", 100, Order::Oldest),
            vec![
                "full-main-debug-x64.apk",
                "Отчёт.log",
                "notes.txt",
                "app-release.apk",
                "pulse-2.0+14213-x86_64.apk",
                "pulse-2.0+14213-arm64-v8a.apk",
                "unknown.bin",
            ],
            "oldest first, unknown still last"
        );
        // The cap keeps the newest, not the largest.
        assert_eq!(ordered(&ix, "file:", 1, Order::Best), vec!["full-main-debug-x64.apk"]);
        assert_eq!(ordered(&ix, "file:", 2, Order::Newest), vec!["pulse-2.0+14213-x86_64.apk", "pulse-2.0+14213-arm64-v8a.apk"]);
        assert_eq!(ordered(&ix, "file:", 1, Order::Oldest), vec!["full-main-debug-x64.apk"]);
        let r = search_ordered(&ix, &parse("file:", false), "D:", '\\', 1010, 6, Order::Newest);
        assert_eq!(r.total, 7);
        assert!(r.hits.iter().all(|h| ix.get(h.id).unwrap().touched != 0), "unknown time is cut first");
        assert_eq!(ordered(&ix, "*.apk", 100, Order::Best), names(&ix, "*.apk", false), "search() is Order::Best");
    }

    #[test]
    fn total_counts_beyond_limit() {
        let ix = index();
        let r = search(&ix, &parse("*.apk", false), "D:", '\\', 0, 2);
        assert_eq!((r.hits.len(), r.total), (2, 4));
    }
}
