# Spec: sm-scan (portable backend)

Source: `crates/sm-scan`. Tests: `src/lib.rs` (diff property test), `tests/real_fs.rs`.

## Scan

* Depth-first walk with `std::fs::read_dir`, entries sorted by name (deterministic primary
  hard link).
* `symlink_metadata`: symbolic links are counted, never followed.
* `one_filesystem`: directories on another device are skipped (Unix `st_dev`).
* `exclude`: any path starting with an excluded prefix is skipped.
* Errors (permissions, races) are counted and skipped; only an unreadable root fails.

### Identity

| Platform | Key | Consequences |
|---|---|---|
| Unix | inode | renames are moves; hard links counted once (`hard_links` stat) |
| other | hash of the lower-cased full path | renames are delete + create; hard links counted per name |

### Sizes

| Platform | Allocated |
|---|---|
| Unix | `st_blocks × 512` |
| Windows | logical rounded up to 4 KiB; for sparse or compressed files (attributes 0x200 / 0x800), `GetCompressedFileSizeW` rounded up to 4 KiB |
| other | logical rounded up to 4 KiB |

Without the sparse case, emulator images (`userdata-qemu.img`, `*.qcow2`) were counted at
their logical length. `.diagnostics` came out at 65 GB instead of the 44 GB that NTFS reports.

Metadata comes from `DirEntry::metadata()`, which does not follow symlinks. On Windows it is
taken from the directory listing, so the scanner opens no file except sparse/compressed ones.
The speed-up has not been measured: `D:\Projects` (6.3 M files, 0.74 M dirs) still took
375 s.

`touched` = `max(modified, created)` (+ `ctime` on Unix).

## Diff

`diff(old, new)` returns authoritative changes turning `old` into `new`:

1. `Upsert` for every node of `new` that is absent in `old` or differs in sizes, kind or
   location, ordered by depth in `new` (parents first);
2. `Remove` for every node of `old` absent in `new`, deepest first.

Moves are applied before removals, so nothing still inside a removed directory is orphaned.
Applying the diff and diffing again yields nothing (tested as a fixed point).

## Cost

A rescan is a full walk. Fine for project folders and for macOS until the FSEvents backend
exists; not meant for whole multi-terabyte volumes at short intervals.
