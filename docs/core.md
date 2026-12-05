# Spec: sm-core (model, index, engine)

Source: `crates/sm-core`. Tests: unit tests in each module, `tests/properties.rs`.

## Model

### FileId

`{ key: u64, gen: u16 }`. Equality includes `gen`. In `KeyMode::Hashed` the index ignores
`gen` on lookup and reports `gen = 0`.

`from_ntfs_ref(r)`: key = low 48 bits, gen = high 16 bits. `to_ntfs_ref` is its inverse.

### Sizes

`{ logical, allocated }` in bytes. Directories have zero sizes of their own.

### Changes

| Change | Meaning | Engine behaviour |
|---|---|---|
| `Upsert { id, parent, name, is_dir, sizes, authoritative }` | the object exists at `parent/name` | unknown id: create (stale generation of the same key is removed first); with `sizes: None` and a file, schedule an open-file resolve. Known id at another location: move, unless the node is hard-linked and `authoritative` is false, in which case schedule a refresh. `sizes: Some` sets sizes. |
| `Remove { id }` | the object is gone | remove node and subtree from ancestor sums; cancel pending resolve. Unknown id or wrong generation: no-op. |
| `Dirty { id, closed }` | data changed | known file: schedule resolve (`closed` → debounce, else poll). Unknown id or directory: ignored. |
| `LostSync { reason }` | backend lost events | engine records it; caller must rebuild. |

All changes are **idempotent under replay**: creating an existing id, removing an absent id,
moving to the current location, setting equal sizes do nothing. Bootstrap starts the journal
tail at a position taken *before* the bootstrap read; replaying those events is harmless.

### Resolver

`resolve(id) -> Gone | Present(Entry)`. `Entry` carries the primary location
(`parent`, `name`), `is_dir`, `sizes`, `extra_links`. The primary link must be chosen
deterministically; NTFS and the test model use the smallest `(parent key, name)`.

## Index

Dense arena of nodes: `key, parent slot, parent gen, name (offset, len) in a UTF-8 arena,
gen, flags (live, dir, multi-link), logical, allocated, subtree, touched`. 56 bytes per node
plus the name. `touched` (u32 minutes since the Unix epoch, 0 = unknown) is the node's own
last activity. Backends set it at bootstrap and the engine stamps the current minute on
`Upsert` and `Dirty`.

### Invariant

For every live node `n`: `subtree(n) = allocated(n) + Σ subtree(c)` over live children `c`
whose stored parent generation matches `n`. Hence `subtree(root)` = Σ allocated over all live
nodes reachable from the root. `check_invariants()` verifies this by brute force.

### Operations

| Operation | Effect | Sink events |
|---|---|---|
| `insert` (bulk) | add node without propagation; replaces live node with same key | none |
| `finalize` | recompute all subtrees, O(n · depth) | none |
| `create` | add zero-size node; removes stale generation first | from the removal |
| `set_sizes` | Δ = new − old allocated, added to node and all ancestors | `file(Δ)`, `dir(Δ, moved=false)` per ancestor |
| `remove` | subtract node's subtree from ancestors, free slot | `file(−subtree)`, `dir(−subtree)` per ancestor |
| `relocate` | subtract subtree from old chain, add to new chain | `dir(−S, moved=true)` old chain, `dir(+S, moved=true)` new chain; no `file` |

Walks stop at the root, at an invalid parent (dead or generation mismatch) or after 4096
steps. `relocate` refuses moves that would create a cycle.

Children of a removed directory (only possible with missed events) become unreachable: they
stay in the arena but no longer count towards the root and stop propagating.

Names: renames append to the arena; the arena is compacted when garbage exceeds half of it
and 1 MB.

## Engine

### Scheduling

| Situation | Due time |
|---|---|
| close seen, first in a burst | now + 500 ms |
| close seen again | min(now + 500 ms, first close + 5 s) |
| dirty without close | first check after 20 s |
| open file resolved, changed | next check after 20 s |
| open file resolved, unchanged | backoff doubles up to 5 min; dropped after 1 h unchanged |
| resolver error | retry after 20 s; dropped after 5 errors |

### Buckets and windows

Current minute plus a ring of closed minutes (default 1440). Closing a minute drops per-file
deltas below 64 KB and keeps at most 2000 files by |Δ|. `physical` is never pruned.
`window(m)` sums the current minute and the last `m − 1` closed ones.

Directory growth = `alloc − moved`.

### Culprit

```
cur = root; G = growth(root)
loop:
  best = child of cur with largest positive growth g
  if G <= 0 or g < 0.8 · growth(cur): stop
  push best; cur = best          # files can be pushed; they have no children
children = top 5 growing children of cur
```

Children are derived from the window's directory and file deltas, grouped by the index's
current parent.

## Testkit (`feature = "testkit"`)

`sim::ModelFs`: ground-truth file system with hard links (max 4 per file), key reuse with
generations, random valid operations, and three renderings: journal-style changes, scan-style
changes, a bootstrap index. `ModelFs` implements `Resolver`.

Property tests (150 seeds × 250 operations each):

* journal-style, direct keys, generations, resolve after every op: index equals model and
  Σ physical deltas = total change;
* journal-style, resolves at random times (deferred, out of order with the model);
* journal-style, hashed keys;
* scan-style, hashed keys: index equals model after every op, nothing left pending;
* bootstrap from model in both key modes.
