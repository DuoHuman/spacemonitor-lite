//! Property tests: random file system histories against the model.
//!
//! The core invariant: after any sequence of create / resize / move / delete / hard link
//! operations, delivered either journal-style (sizes resolved later) or scan-style
//! (authoritative sizes), the index matches the model exactly and
//! `subtree(root) == Σ allocated`, with hard-linked files counted once.

use sm_core::sim::{ModelFs, Rng};
use sm_core::{Engine, EngineConfig, KeyMode};

const SEEDS: u64 = 150;
const STEPS: usize = 250;

fn cfg() -> EngineConfig {
    EngineConfig { keep_file_min_bytes: 0, keep_files_per_minute: usize::MAX, history_minutes: 100_000, ..EngineConfig::default() }
}

fn run_journal(seed: u64, mode: KeyMode, use_gens: bool, eager: bool) {
    let mut rng = Rng::new(seed);
    let mut model = ModelFs::new(5, 16, use_gens);
    let mut engine = Engine::new(model.build_index(mode), cfg(), 0);
    let initial = engine.index.total();
    let mut t = 0u64;
    for step in 0..STEPS {
        let op = model.random_op(&mut rng);
        let changes = model.apply_journal(&op, &mut rng);
        t += 1_000;
        engine.apply(changes, t);
        if eager || rng.chance(20) {
            t += 10_000;
            engine.resolve_due(&mut model, t);
        }
        if let Err(e) = engine.index.check_invariants() {
            panic!("seed {seed} step {step} after {op:?}: {e}");
        }
        if step % 60 == 59 {
            engine.close_minute((t / 1000) as i64);
        }
    }
    // Let every pending resolve (including open-file polls) run.
    for _ in 0..3 {
        t += 1_000_000;
        engine.resolve_due(&mut model, t);
    }
    if let Err(e) = model.check_index(&engine.index) {
        panic!("seed {seed} (mode {mode:?}, gens {use_gens}, eager {eager}): {e}");
    }
    if eager {
        let w = engine.window(usize::MAX);
        assert_eq!(
            w.physical,
            engine.index.total() as i64 - initial as i64,
            "seed {seed}: physical deltas must add up to the total change"
        );
    }
}

#[test]
fn journal_style_direct_keys_with_generations_eager() {
    for seed in 0..SEEDS {
        run_journal(seed, KeyMode::Direct, true, true);
    }
}

#[test]
fn journal_style_direct_keys_with_generations_lazy() {
    for seed in 0..SEEDS {
        run_journal(seed + 10_000, KeyMode::Direct, true, false);
    }
}

#[test]
fn journal_style_hashed_keys_lazy() {
    for seed in 0..SEEDS {
        run_journal(seed + 20_000, KeyMode::Hashed, false, false);
    }
}

#[test]
fn scan_style_hashed_keys() {
    for seed in 0..SEEDS {
        let mut rng = Rng::new(seed + 30_000);
        let mut model = ModelFs::new(2, 100, false);
        let mut engine = Engine::new(model.build_index(KeyMode::Hashed), cfg(), 0);
        for step in 0..STEPS {
            let op = model.random_op(&mut rng);
            let changes = model.apply_scan(&op, &mut rng);
            engine.apply(changes, step as u64 * 1000);
            if let Err(e) = model.check_index(&engine.index) {
                panic!("seed {seed} step {step} after {op:?}: {e}");
            }
        }
        assert_eq!(engine.window(usize::MAX).physical, engine.index.total() as i64);
        assert_eq!(engine.pending_len(), 0, "scan changes carry sizes, nothing to resolve");
    }
}

#[test]
fn bootstrap_from_model_matches() {
    for seed in 0..50 {
        let mut rng = Rng::new(seed + 40_000);
        let mut model = ModelFs::new(5, 16, true);
        for _ in 0..300 {
            let op = model.random_op(&mut rng);
            model.apply(&op, &mut rng);
        }
        for mode in [KeyMode::Direct, KeyMode::Hashed] {
            let ix = model.build_index(mode);
            model.check_index(&ix).unwrap_or_else(|e| panic!("seed {seed} {mode:?}: {e}"));
        }
    }
}
