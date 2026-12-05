//! End-to-end tests of the NTFS translation layer against the model file system:
//! model → synthetic MFT records → bootstrap → index, and
//! model operations → USN byte buffers → parse → translate → engine → resolve from records.

use sm_core::sim::{ModelFs, Rng};
use sm_core::{Change, Engine, EngineConfig};
use sm_ntfs::bootstrap::Bootstrap;
use sm_ntfs::resolve::NtfsResolver;
use sm_ntfs::testkit::{journal_for_op, read_buffer, render_model, ModelRecords, RecordBuilder};
use sm_ntfs::usn::{parse_read_buffer, translate};

fn model(seed: u64, ops: usize) -> (ModelFs, Rng) {
    let mut rng = Rng::new(seed);
    let mut m = ModelFs::new(5, 16, true);
    m.resident_limit = 200;
    for _ in 0..ops {
        let op = m.random_op(&mut rng);
        m.apply(&op, &mut rng);
    }
    (m, rng)
}

fn bootstrap(m: &ModelFs, rng: &mut Rng) -> Bootstrap {
    let mut b = Bootstrap::new();
    // Walk record numbers like a raw $MFT pass: in-use records, free ones, never-used zeros.
    let mut prev = 0;
    for (k, mut buf) in render_model(m) {
        for no in prev..k.min(prev + 64) {
            let mut filler = if rng.chance(50) { vec![0u8; 1024] } else { RecordBuilder::new(no, 1).free().build() };
            b.feed(no, &mut filler);
        }
        b.feed(k, &mut buf);
        prev = k + 1;
    }
    b
}

#[test]
fn bootstrap_reproduces_model() {
    for seed in 0..60 {
        let (m, mut rng) = model(seed, 250);
        let (ix, stats) = bootstrap(&m, &mut rng).finish();
        if let Err(e) = m.check_index(&ix) {
            panic!("seed {seed}: {e}");
        }
        assert_eq!(stats.files + stats.dirs, m.nodes.len() as u64);
        assert_eq!(stats.corrupt, 0);
    }
}

#[test]
fn journal_replay_tracks_model() {
    for seed in 0..60 {
        let (mut m, mut rng) = model(seed + 500, 80);
        let (ix, _) = bootstrap(&m, &mut rng).finish();
        let cfg = EngineConfig { keep_file_min_bytes: 0, keep_files_per_minute: usize::MAX, ..EngineConfig::default() };
        let mut engine = Engine::new(ix, cfg, 0);
        let mut usn = 0x1000i64;
        let mut pending_bytes: Vec<sm_ntfs::usn::UsnRecord> = Vec::new();
        let mut t = 0u64;
        for step in 0..200 {
            let op = m.random_op(&mut rng);
            let major = if rng.chance(50) { 2 } else { 3 };
            pending_bytes.extend(journal_for_op(&mut m, &op, &mut rng, &mut usn, major));
            // Deliver in reads of random size, so rename pairs straddle buffers.
            if rng.chance(60) {
                let n = rng.below(pending_bytes.len() as u64 + 1) as usize;
                let batch: Vec<_> = pending_bytes.drain(..n).collect();
                let buf = read_buffer(usn, &batch);
                let (_, recs) = parse_read_buffer(&buf).unwrap();
                assert_eq!(recs, batch);
                let mut changes: Vec<Change> = Vec::new();
                for r in &recs {
                    translate(r, &mut changes);
                }
                t += 1_000;
                engine.apply(changes, t);
            }
            if rng.chance(30) {
                t += 10_000;
                engine.resolve_due(&mut NtfsResolver(ModelRecords(&m)), t);
            }
            if let Err(e) = engine.index.check_invariants() {
                panic!("seed {seed} step {step}: {e}");
            }
        }
        // Flush remaining records and resolves.
        let mut changes = Vec::new();
        for r in pending_bytes.drain(..) {
            translate(&r, &mut changes);
        }
        engine.apply(changes, t + 1);
        for _ in 0..3 {
            t += 1_000_000;
            let stats = engine.resolve_due(&mut NtfsResolver(ModelRecords(&m)), t);
            assert_eq!(stats.errors, 0, "seed {seed}");
        }
        if let Err(e) = m.check_index(&engine.index) {
            panic!("seed {seed}: {e}");
        }
        assert!(engine.lost_sync().is_none());
    }
}
