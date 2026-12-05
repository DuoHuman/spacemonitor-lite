# Spec: sm-ntfs (Windows NTFS backend)

Source: `crates/sm-ntfs`. Tests: unit tests per module, `tests/model_volume.rs`, `tests/mft_image.rs`.

## Boot sector

| Offset | Field |
|---|---|
| 0x03 | OEM id `"NTFS    "` |
| 0x0B | bytes per sector (u16) |
| 0x0D | sectors per cluster (u8; values > 0x80 mean 2^(256 − v)) |
| 0x28 | total sectors (u64) |
| 0x30 | `$MFT` LCN (u64) |
| 0x38 | `$MFTMirr` LCN (u64) |
| 0x40 | clusters per record (i8; negative means 2^(−v) bytes) |
| 0x48 | serial (u64) |

## FILE records

### Update sequence (fixup)

Header 0x04: USA offset, 0x06: USA count = sectors + 1. The last two bytes of every 512-byte
stride must equal USA[0]; they are restored from USA[1..].

* `Strict` (raw `$MFT` reads): any mismatch is an error (torn or never-written record).
* `Lenient` (`FSCTL_GET_NTFS_FILE_RECORD` output): if the tails are not all stamped with
  USA[0] but every tail equals its saved original in USA[1..], the buffer is already fixed
  and accepted as-is (this also covers original data that happens to equal USA[0]).
  Anything else is an error.
  **Unverified on a live system**: whether the FSCTL returns fixed-up buffers. Lenient mode
  handles both cases.

### Header

0x10 sequence, 0x14 first attribute offset, 0x16 flags (0x01 in use, 0x02 directory),
0x18 bytes in use, 0x20 base record reference (non-zero for extension records),
0x2C record number (when first attribute offset ≥ 0x30).

### Attributes

Common header: 0x00 type, 0x04 length (multiple of 8, ≥ 0x10, within bytes in use),
0x08 non-resident, 0x09 name length, 0x0C flags (0x00FF compressed, 0x8000 sparse).

* `$FILE_NAME` (0x30, resident): 0x00 parent reference, 0x40 name length (chars),
  0x41 namespace, 0x42 UTF-16 name. Namespace 2 (DOS-only) is skipped; more than one
  remaining name means hard links.
* `$DATA` (0x80): resident → logical = value length, allocated = 0. Non-resident → 0x10 start
  VCN, 0x20 runs offset, 0x28 allocated size, 0x30 data size, 0x40 total allocated
  (present when compressed or sparse and runs offset ≥ 0x48). Allocated = total allocated
  if present, else allocated size. Only first extents (start VCN 0) carry sizes.
* `$STANDARD_INFORMATION` (0x10, resident): 0x00 created, 0x08 modified (FILETIME).
  `touched = max(created, modified)` in minutes since the Unix epoch.
* `$ATTRIBUTE_LIST` (0x20): resident entries `type, length, name length, start VCN, record
  reference`. Non-resident lists are flagged, not decoded.

### File sizes

`logical` = data size of the unnamed stream; `allocated` = Σ allocated of all streams
(named streams / ADS included). Directories count 0.

**`$BadClus` (record 8) always counts 0.** Its `$Bad` stream is declared as long as the
volume, and its non-sparse "allocated size" header field equals the volume size. Counting it
doubled the total on the first live run (D:, 466 GB: Σ allocated 856 GB vs 394 GB used).
`effective_sizes()` applies the rule in both bootstrap and resolver.

### Primary name

Smallest `(parent record, name)` among non-DOS names. Used identically by bootstrap and
resolver so a refresh never moves a file spuriously.

## Data runs

Header byte: low nibble = length bytes (1..8), high nibble = offset bytes (0..8, 0 =
sparse). Offset is signed and relative to the previous LCN. Zero header terminates. Errors:
missing terminator, truncated body, zero length, negative LCN, overflow.

## Bootstrap

Feed every record of `$MFT` in order (`feed(record_no, raw)`):

1. strict fixup; failure → `unreadable` (includes never-used zeroed records);
2. parse; failure → `corrupt`;
3. not in use → skip;
4. extension record → collect its names and first-extent `$DATA` under the base record;
5. base record with an attribute list or without names → staged;
6. otherwise insert into the index immediately.

`finish()` merges staged base records with their extensions, sets record 5 as root and
computes subtree sizes.

## USN records

`FSCTL_READ_USN_JOURNAL` output: 8-byte next USN, then records. V2 (64-bit ids) and V3
(128-bit ids; NTFS uses the low 64 bits) are decoded. Other versions are rejected.

| Field | V2 offset | V3 offset |
|---|---|---|
| FRN | 8 | 8 (16 bytes) |
| parent FRN | 16 | 24 (16 bytes) |
| USN | 24 | 40 |
| timestamp | 32 | 48 |
| reason | 40 | 56 |
| attributes | 52 | 68 |
| name length / offset | 56 / 58 | 72 / 74 |

### Translation

| Reasons | Changes |
|---|---|
| contains `FILE_DELETE` | `Remove(frn)` |
| `RENAME_OLD_NAME` without `RENAME_NEW_NAME` | nothing (the new-name record carries the move, so pairs may straddle reads) |
| anything else | `Upsert(frn, parent, name, is_dir, sizes: None, authoritative: false)` |
| plus, for files, any of DATA_*, NAMED_DATA_*, FILE_CREATE, HARD_LINK_CHANGE, COMPRESSION, ENCRYPTION, REPARSE_POINT, STREAM_CHANGE | `Dirty(frn, closed = CLOSE set)` |

`BASIC_INFO_CHANGE`, `SECURITY_CHANGE` etc. do not trigger a resolve.

## Resolver

`resolve(id)`:

1. `fetch(id.key)`; the FSCTL returns the nearest in-use record **at or below** the
   requested number. Returned number ≠ requested → `Gone`.
2. Lenient fixup, parse. Not in use, sequence ≠ `id.gen`, or an extension record → `Gone`.
3. For every other record named by the attribute list as holding a `$FILE_NAME` or a first
   `$DATA` extent: fetch, require its base to be `id`, merge names and data. Missing →
   incomplete.
4. No names → `Gone` (metadata internals).
5. Incomplete or non-resident attribute list → sizes from `OpenFileById` +
   `FileStandardInfo` (`EndOfFile`, `AllocationSize`).

## Windows layer (`win`)

| Function | Call |
|---|---|
| `Volume::open` | `CreateFileW("\\.\X:", GENERIC_READ, share all)`; access denied → hint to elevate |
| `read_at` | `SetFilePointerEx` + `ReadFile`, sector-aligned |
| `volume_data` | `FSCTL_GET_NTFS_VOLUME_DATA` (MFT valid data length) |
| `query_journal` | `FSCTL_QUERY_USN_JOURNAL` |
| `read_journal` | `FSCTL_READ_USN_JOURNAL`, V1 input, versions 2..3, non-blocking |
| `create_journal` | `FSCTL_CREATE_USN_JOURNAL` (explicit user action only) |
| `file_record` | `FSCTL_GET_NTFS_FILE_RECORD` |
| `standard_info` | `OpenFileById` + `GetFileInformationByHandleEx(FileStandardInfo)` |
| `mft_layout` | `mft::layout` over `read_at`: record 0 runs, plus `$MFT` extension records via its attribute list |
| `read_mft` | `mft::stream` over `read_at`: sequential 16 MB reads along the runs, up to the valid data length |
| `poll_journal` | `tail::JournalTail::poll` over `read_journal`: reads until no records are returned |

`mft` and `tail` are platform-independent and tested on a synthetic volume image (three
non-contiguous runs, one with a negative LCN offset, fragmented `$MFT`, valid length ending
mid-cluster, chunks crossing runs) and a fake journal (multi-read drain, wrap, recreation).
The `repr(C)` FSCTL structures have compile-time size assertions (96, 56, 48, 16 bytes).

Journal loss: errors 1178 (delete in progress), 1179 (not active), 1181 (entry deleted) →
`LostSync` → full bootstrap.

Known gap: the raw `$MFT` read can lag NTFS's cached metadata by the lazy-writer delay. A
change journaled just before `query_journal` but not yet flushed is in neither the bootstrap
nor the replay until the file changes again. Mitigation (not implemented): start the tail a
few MB before `next_usn`, clamped to `first_usn`; replay is idempotent.

## Manual verification

Run in an **elevated** terminal. None of these change system state except M0.5.

| Step | Command | Expect |
|---|---|---|
| M0.1 | `sm bootstrap D: --verify` | finishes in seconds; `unreadable` small, `corrupt` 0; unexplained within a few GB of used space; RSS noted |
| M0.2 | `sm top D: --depth 3` | top folders match WizTree/Explorer within a few % |
| M0.3 | `sm tail D:`, then create, rename, delete a file in Explorer | records with correct paths and reasons |
| M0.4 | `sm watch D: --interval 30`, then `cargo build` a large project, `fsutil file createnew D:\t\5g.bin 5368709120`, move a big file between folders, delete it | culprit points at `target\...`; move shows `moved`, not growth; delete shows negative |
| M0.5 | `sm journal D: --ensure-mb 1024` (changes state), then `fsutil usn deletejournal /D D:` **manually** while `sm watch D:` runs | watch prints "lost sync", rebuilds, keeps working |
