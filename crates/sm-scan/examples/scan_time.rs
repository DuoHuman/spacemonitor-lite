//! Times a scan: `cargo run --release -p sm-scan --example scan_time -- <dir> [threads...]`.

fn main() {
    let mut args = std::env::args().skip(1);
    let root = std::path::PathBuf::from(args.next().expect("directory"));
    let threads: Vec<usize> = args.map(|a| a.parse().expect("thread count")).collect();
    for t in if threads.is_empty() { vec![0] } else { threads } {
        let t0 = std::time::Instant::now();
        let r = sm_scan::scan(&root, &sm_scan::ScanOptions { threads: t, ..Default::default() }).expect("scan");
        println!(
            "threads {t:>2}: {:>7.1} s  files {} dirs {} errors {} hard_links {} total {:.1} GB",
            t0.elapsed().as_secs_f64(),
            r.stats.files,
            r.stats.dirs,
            r.stats.errors,
            r.stats.hard_links,
            r.index.total() as f64 / 1e9
        );
    }
}
