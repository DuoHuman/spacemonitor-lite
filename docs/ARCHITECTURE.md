# Architecture

```
 backend (per OS)                      sm-core (no OS calls)
 ───────────────                       ─────────────────────
 NTFS: $MFT pass ──► Index   ◄──┐
       USN journal ──► Change ──┼──► Engine ──► minute buckets ──► windows ──► culprit
       FSCTL record ◄── Resolver┘      │
 Portable: walk ──► Index, diff ──► Change
                                       └─► subtree sizes kept up to date incrementally
```

- One pass over the file system builds an in-memory tree with per-directory subtree sizes
  (56 bytes per node plus the name).
- After that only changes are applied: a file grows by 7.5 GB, every ancestor grows by 7.5 GB,
  nothing is rescanned. Changes are idempotent under replay, so the journal tail can start
  before the bootstrap read.
- Every delta lands in one-minute buckets. The culprit search walks down from the root while
  one child explains at least 80 % of its parent's growth: `D:\dev\foo\target\debug +28 GB`
  rather than `D: +46 GB`.
- Moves are tracked apart from growth: moving 30 GB between folders is not disk usage.
- `sm-host-core` saves the index as a snapshot; the next start loads it and catches up from the
  journal (a drive) or one rescan (a folder) instead of building it again.

Details:

- [core.md](core.md): the model, the index and its invariant, the engine, the culprit, the
  property tests.
- [ntfs-backend.md](ntfs-backend.md): MFT records, attributes, the USN journal, manual checks.
- [scan-backend.md](scan-backend.md): the portable directory walk and diff.
- [search.md](search.md): query syntax, ranking, timings.
