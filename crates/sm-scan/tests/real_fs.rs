//! Scans and diffs of a real directory tree in a temporary folder.

use std::fs::{self, File};
use std::path::Path;

use sm_core::{Engine, EngineConfig};
use sm_scan::{diff, scan, ScanOptions};

fn mkfile(p: &Path, len: u64) {
    File::create(p).unwrap().set_len(len).unwrap();
}

fn paths(ix: &sm_core::Index) -> Vec<(String, u64)> {
    let mut v: Vec<_> = ix.iter().filter(|n| !n.is_dir).map(|n| (ix.path(n.id, "", '/'), n.sizes.logical)).collect();
    v.sort();
    v
}

#[test]
fn scan_builds_tree_with_sizes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("proj/target/debug")).unwrap();
    mkfile(&root.join("proj/target/debug/app.exe"), 3 << 20);
    mkfile(&root.join("proj/Cargo.toml"), 120);
    mkfile(&root.join("empty"), 0);
    let r = scan(root, &ScanOptions::default()).unwrap();
    assert_eq!(r.stats.files, 3);
    assert_eq!(r.stats.dirs, 4);
    assert_eq!(
        paths(&r.index),
        vec![("/empty".into(), 0), ("/proj/Cargo.toml".into(), 120), ("/proj/target/debug/app.exe".into(), 3 << 20)]
    );
    let total = r.index.total();
    assert!(total >= (3 << 20) + 120, "allocated covers logical: {total}");
    r.index.check_invariants().unwrap();
}

#[test]
fn rescan_diff_attributes_growth() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("proj/target")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    mkfile(&root.join("proj/target/a.rlib"), 1 << 20);
    mkfile(&root.join("docs/readme.md"), 1000);
    let first = scan(root, &ScanOptions::default()).unwrap();
    let mut engine = Engine::new(first.index, EngineConfig::default(), 0);
    engine.close_minute(60);

    // A "build": grow one artifact, add another, delete a doc, rename a dir.
    mkfile(&root.join("proj/target/a.rlib"), 40 << 20);
    mkfile(&root.join("proj/target/b.rlib"), 24 << 20);
    fs::remove_file(root.join("docs/readme.md")).unwrap();
    fs::rename(root.join("docs"), root.join("documentation")).unwrap();

    let second = scan(root, &ScanOptions::default()).unwrap();
    let changes = diff(&engine.index, &second.index);
    engine.apply(changes, 61_000);
    assert_eq!(paths(&engine.index), paths(&second.index));
    assert_eq!(engine.index.total(), second.index.total());
    engine.index.check_invariants().unwrap();

    let w = engine.window(1);
    let c = engine.culprit(&w, 0.8);
    let chain: Vec<String> = c.chain.iter().map(|(id, _)| engine.index.path(*id, "", '/')).collect();
    assert_eq!(chain, vec!["/proj".to_string(), "/proj/target".to_string()]);
    assert!(c.total >= (63 << 20) - 4096, "growth {}", c.total);
}

#[test]
fn exclusions_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("keep")).unwrap();
    fs::create_dir_all(root.join("skip/deep")).unwrap();
    mkfile(&root.join("skip/deep/big"), 1 << 20);
    let r = scan(root, &ScanOptions { exclude: vec![root.join("skip")], ..ScanOptions::default() }).unwrap();
    assert_eq!(r.index.total(), 0);
    assert_eq!(r.stats.dirs, 2);
}

#[test]
fn not_a_directory_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("file");
    mkfile(&f, 1);
    assert!(scan(&f, &ScanOptions::default()).is_err());
}

#[cfg(unix)]
#[test]
fn hard_links_count_once_on_unix() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    mkfile(&root.join("a"), 1 << 20);
    fs::hard_link(root.join("a"), root.join("b")).unwrap();
    let r = scan(root, &ScanOptions::default()).unwrap();
    assert_eq!(r.stats.files, 1);
    assert_eq!(r.stats.hard_links, 1);
}

/// A file being written under an open handle must be measured at its current size, not the
/// stale size NTFS keeps in the directory listing until the handle is closed.
#[test]
fn open_file_is_measured_at_current_size() {
    use std::io::Write;
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("growing.log");
    let mut f = std::fs::File::create(&p).unwrap();
    f.write_all(&vec![1u8; 3 << 20]).unwrap();
    f.flush().unwrap();
    let r = scan(d.path(), &ScanOptions::default()).unwrap();
    let size = r.index.iter().find(|n| n.name == "growing.log").unwrap().sizes.logical;
    assert_eq!(size, 3 << 20, "size while the writer still holds the file open");
    drop(f);
}
