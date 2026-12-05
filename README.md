# SpaceMonitor engine and SpaceMonitor Lite

Find out where the space on a drive went, fast. This repository holds the open-source engine of
[SpaceMonitor](https://spacemonitor.duohuman.ai) and three programs built on it:

- **SpaceMonitor Lite** (`spacemonitor-lite`): a small desktop app. An overview of the drive,
  where the space is (a folder map and table, largest first), what runs and how much memory,
  CPU and disk it uses, instant search by name and duplicate files. It is read-only: it opens,
  shows and copies paths and never deletes, moves or stops anything.
- **`spacemonitor-lite-mcp`**: an MCP server, so AI agents (Claude Code, Codex, Cursor and
  others) can ask the same questions: what takes space, where a file is, what is duplicated,
  what runs. Read-only.
- **`sm`**: the engine on the command line, including live growth tracking (`sm watch`).

![SpaceMonitor Lite: overview](docs/images/overview.webp)

On Windows a whole NTFS drive is read straight from its file table (`$MFT`): a drive with
millions of files is indexed in seconds. After that, changes come from the USN change journal,
so nothing is rescanned. Any folder on any system is walked instead, without special rights.

## Get it

Windows builds (x64) are on the [Releases](https://github.com/DuoHuman/spacemonitor-lite/releases) page: unpack
`spacemonitor-lite_<version>_x64.zip` anywhere and run `spacemonitor-lite.exe`. Or build from source with
Rust 1.92 or newer (the engine crates need 1.80):

```sh
cargo build --release
# target/release/spacemonitor-lite(.exe)       the desktop app
# target/release/spacemonitor-lite-mcp(.exe)   the MCP server for agents
# target/release/sm(.exe)                      the command line
```

Reading a whole NTFS drive needs administrator rights (an elevated terminal, or «Restart as
administrator» in the app). Without them, choose a folder, or a drive as a folder (`D:\`).

## SpaceMonitor Lite

```text
spacemonitor-lite [--target D: | --target <folder>] [--tab overview|storage|processes|search|dupes|mcp|about] [--lang en|ru]
```

- **Overview**: free space, what is indexed, the largest folder, duplicates found; the largest
  folders, large files of the last week, the programs using the most memory.
- **Storage**: the drive's size, used and free space; the open folder as a map and a table
  (size, items, last change); double-click a folder to go in, the path at the top to go back.
- **Processes**: committed memory, RAM and CPU of the system; programs (their processes summed)
  by memory, CPU or disk, the three heaviest highlighted. Right-click: open the program's
  folder, the file's properties, copy its path, name or PIDs.
- **Search**: Everything-like syntax over the index (below).
- **Duplicates**: files of the same size are compared by their first and last 64 KiB, then in
  full (xxh3-128). Cloud placeholders are never read; hard links are not duplicates.
- **MCP**: what the server offers and ready-to-copy setups for your agents.
- Right-click any path: open, show in the file manager, copy the path.

![SpaceMonitor Lite: storage](docs/images/storage.webp)

The app shows a snapshot: «Refresh» (top right) rebuilds a drive's index or rescans a folder.
The index of the last run is saved, so the next start opens in seconds. Settings, index
snapshots and logs live in `%LOCALAPPDATA%\SpaceMonitorLite`
(`~/Library/Application Support/SpaceMonitorLite`, `$XDG_DATA_HOME/spacemonitorlite`).

## Screenshots

On a demo folder of typical build and agent leftovers.

| | |
|---|---|
| ![Overview](docs/images/overview.webp) | ![Storage](docs/images/storage.webp) |
| **Overview**: free space, the largest folders, large new files, programs by memory | **Storage**: the open folder as a map and a table, largest first |
| ![Processes](docs/images/processes.webp) | ![Search](docs/images/search.webp) |
| **Processes**: programs by memory, CPU or disk, the heaviest highlighted | **Search**: by name, Everything-like syntax |
| ![Duplicates](docs/images/dupes.webp) | ![MCP](docs/images/mcp.webp) |
| **Duplicates**: same size, then the same content | **MCP**: a ready line for Claude Code, Codex and JSON configs |

## MCP server for AI agents

```text
spacemonitor-lite-mcp --target <folder | D:>                      # stdio, started by the agent
spacemonitor-lite-mcp query <tool> ['<json args>'] --target ...   # try a tool, print JSON
```

Tools, all read-only (paths, sizes and times, never file contents): `status`, `largest_dirs`,
`folder_summary`, `search_files`, `find_duplicates` (reads files up to a budget, 2 GB by
default) and `top_processes`.

```sh
claude mcp add spacemonitor-lite -- "C:\Apps\SpaceMonitorLite\spacemonitor-lite-mcp.exe" --target "D:\"
```

```json
{ "mcpServers": { "spacemonitor-lite": { "command": "C:\\Apps\\SpaceMonitorLite\\spacemonitor-lite-mcp.exe", "args": ["--target", "D:\\"] } } }
```

The server uses SpaceMonitor Lite's saved index when it is younger than 10 minutes, otherwise
it builds its own. A whole drive (`D:`) needs administrator rights, which agents rarely run
with: open the drive once in SpaceMonitor Lite as administrator (the server then answers from
that snapshot and says how old it is), or give the drive as a folder (`D:\`). The server never
writes the snapshot.

## `sm` command line

```sh
sm info D:                       # volume geometry, USN journal, free space (NTFS)
sm bootstrap D: --verify         # build the index once, print statistics, check invariants
sm top D: --depth 3              # largest folders
sm search D: "ext:iso size:>1gb" # search names
sm dupes D: --min-mb 10          # duplicate files (read-only)
sm watch D: --interval 60        # what grows, where and how fast, every minute
sm tail D:                       # journal events as they happen
sm watch ~/dev --rescan 120      # any folder (periodic rescans)
sm journal D: --ensure-mb 1024   # enlarge the USN journal (changes system state)
```

`D:` (two characters) selects the NTFS backend; `D:\` or any other path selects the directory
walk. Every run writes a log file (`--log-dir`, default `logs`).

## Search syntax

| Query | Matches |
|---|---|
| `report` | names containing «report» (case-insensitive) |
| `*.apk`, `log?.txt` | wildcards over the whole name |
| `ext:log;txt` | extensions |
| `size:>100mb`, `size:1gb..5gb` | allocated size |
| `age:<7d`, `age:>1y` | last change |
| `path:project` | the full path contains it |
| `file:`, `folder:` | only files or only folders |
| `regex:^v\d+\.log$` | a regular expression on the name |
| `!tmp`, `a\|b` | exclude, either |

`--fuzzy` (CLI) or «fuzzy» (app) matches the letters in order with gaps (`cfgsrv` finds
`config_server.rs`).

## How it works

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). In short: one pass builds an in-memory tree
with the size of every subtree; after that only changes are applied (a file grows by 7.5 GB,
every ancestor grows by 7.5 GB, nothing is rescanned); every change lands in one-minute buckets,
and the culprit search walks down from the root while one child explains at least 80 % of its
parent's growth.

| Crate | What |
|---|---|
| `sm-core` | platform-neutral: the size index, the change engine, minute buckets, the culprit search, name search, duplicate candidates |
| `sm-ntfs` | `$MFT` reading, USN journal, record resolution (Windows; parsers are portable and tested) |
| `sm-scan` | directory walk and diff (any system) |
| `sm-host-core` | targets, backends, the live monitor, index snapshots, logging, disk space, duplicate confirmation |
| `sm-cli` | the `sm` command |
| `sm-lite` | the desktop app (egui) |
| `sm-lite-mcp` | the MCP server (stdio, `rmcp`) |

## Contributing

Issues and pull requests are welcome: bugs, ideas for what Lite should do next, other platforms. Please
run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` before a pull
request. Contributions are accepted under the same licence (MIT or Apache-2.0).

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Tests run against synthetic NTFS structures (byte-exact MFT records with update sequence
arrays, USN V2/V3 buffers) and a model file system driven by random operation histories; no
privileges needed.

## Privacy

Names, sizes and times only. File contents are not read, except when you compare duplicates.
Nothing is sent anywhere.

## SpaceMonitor

SpaceMonitor (the full app) adds live change tracking with notifications, all drives at once,
what builds, package managers and AI coding agents leave behind with a safety score, guarded
cleanup with a quarantine, processes, history and an MCP server for agents:
https://spacemonitor.duohuman.ai

## License

Code: MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE)). Embedded fonts: Inter and JetBrains Mono (SIL Open Font
License 1.1), icons: Lucide (ISC); see `crates/sm-lite/assets/fonts`. The app icon is drawn by
`scripts/make-icon.py`.
