# Spec: file search (Everything-like)

Source: `crates/sm-core/src/search.rs` (parser, matcher, ranking; no OS calls), app tab
"Search", CLI `sm search <target> "<query>" [--fuzzy] [--limit N]`.

The search runs over the live index of the current target:
* whole NTFS drives (MFT, kept current by the USN journal);
* folders (portable scanner, refreshed by rescans).

It covers names and paths, not file contents.

## Syntax

All matching is case-insensitive, Cyrillic included.

| Query | Meaning |
|---|---|
| `foo bar` | name contains `foo` and `bar` |
| `apk\|aab` | either alternative |
| `!tmp` | name does not contain `tmp` |
| `*.apk`, `app-?.log` | wildcards over the **whole** name (`*` any run, `?` one char) |
| term with `\` or `/` | matched against the full path, e.g. `_wt_rel_14213\ *.apk` |
| `ext:apk;aab` | extension is one of |
| `size:>1gb`, `size:<10mb`, `size:1mb..1gb` | allocated size; folders use their subtree size |
| `age:<7d`, `age:>30d` (`m`, `h`, `d`, `w`) | time since last activity (`max(created, modified)`) |
| `file:` / `folder:` | only files / only folders |
| `path:proj` | full path contains `proj` |
| `regex:^v\d+\.log$`, `!regex:…` | regular expression (Rust `regex`, case-insensitive, unanchored unless `^…$`) on the name; on the full path when it contains `\\` (an escaped backslash) or `/`. No spaces inside (use `\s`). An invalid expression is reported (app notice, CLI `error:`) and matches nothing |

**Fuzzy mode** (the toggle in the app, `--fuzzy` in the CLI) joins the free text into one
subsequence pattern: `rlsapk` finds `release-app.apk`. Scoring is fzf-like: consecutive
letters and word starts (after `-_. +([` or a camelCase hump) score higher, gaps cost.
Modifiers still apply.

## Results

* At most 2000 rows are kept: the best fuzzy score, or otherwise the largest. The total
  count covers every match ("N objects").
* SpaceMonitor Lite searches as you type; only the latest query runs. Right-click a row to
  open it, show it in the file manager or copy its path.

## Performance

`sm search` on `D:\Projects\apk_mas` (418 k nodes, release build):

| Query | Time |
|---|---|
| `*.apk` | 76 ms |
| `app*release*` | 36 ms |
| `release` | 49 ms |
| `--fuzzy wtrel` | 79 ms |

That is roughly 0.6–1.2 s for a 6.5 M-node drive.

ASCII names are matched without allocation:
* substring search uses `eq_ignore_ascii_case` windows;
* wildcards are matched on bytes;
* fuzzy matching first does a cheap subsequence rejection.

Full paths are built only for nodes that already passed the name terms. Before these fast
paths, `*.apk` took 483 ms.

Possible next steps:
* split the node range across threads;
* add a name index (sorted lowercase names, or a trigram index) if 6.5 M nodes feel slow.

## Not yet

* Content search.
* Searching several drives at once: one target is indexed at a time.
