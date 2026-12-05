//! `$MFT` location and streaming over a synthetic disk image: non-contiguous runs (one with
//! a negative LCN offset), a fragmented `$MFT` described through its attribute list, a valid
//! length ending mid-cluster, and small read chunks crossing run boundaries.

use std::collections::BTreeSet;

use sm_core::sim::{ModelFs, Rng};
use sm_core::Index;
use sm_ntfs::boot::BootSector;
use sm_ntfs::bootstrap::Bootstrap;
use sm_ntfs::mft;
use sm_ntfs::runs::Run;
use sm_ntfs::testkit::{render_model, volume_image, EXT_BASE};

fn snapshot(ix: &Index) -> Vec<(String, u64, u64, bool)> {
    let mut v: Vec<_> = ix.iter().map(|n| (ix.path(n.id, "", '/'), n.sizes.logical, n.sizes.allocated, n.is_dir)).collect();
    v.sort();
    v
}

#[test]
fn streams_mft_from_image() {
    for seed in 0..12u64 {
        let fragmented = seed % 2 == 1;
        let mut rng = Rng::new(seed + 900);
        let mut m = ModelFs::new(5, 16, true);
        m.resident_limit = 200;
        for _ in 0..200 {
            let op = m.random_op(&mut rng);
            m.apply(&op, &mut rng);
        }
        let recs = render_model(&m);
        let max = *recs.keys().next_back().unwrap();
        assert!(max >= EXT_BASE, "extension records present");
        // Valid length ends mid-cluster (4 records per cluster).
        let valid = max + 1 + seed % 3;
        let clusters = (valid * 1024).div_ceil(4096) + 3;
        let (a, b) = (clusters / 3, clusters / 3);
        // Second run lies before the first: negative LCN offset in the run list.
        let runs = [(a, 3000), (b, 200), (clusters - a - b, 3000 + a + 50)];
        let (img, all) = volume_image(&recs, valid, &runs, fragmented);

        let mut reads = 0;
        let mut read = |off: u64, buf: &mut [u8]| -> std::io::Result<()> {
            assert_eq!(off % 512, 0, "unaligned offset");
            assert_eq!(buf.len() % 512, 0, "unaligned length");
            buf.copy_from_slice(&img[off as usize..off as usize + buf.len()]);
            reads += 1;
            Ok(())
        };
        let boot = BootSector::parse(&img[..512]).unwrap();
        let layout = mft::layout(&mut read, &boot, valid * 1024).unwrap();
        let mut vcn = 0;
        let expect: Vec<Run> = runs
            .iter()
            .map(|&(len, lcn)| {
                let r = Run { vcn, len, lcn: Some(lcn) };
                vcn += len;
                r
            })
            .collect();
        assert_eq!(layout.runs, expect, "seed {seed}");
        assert_eq!(layout.records(), valid);

        let mut seen = Vec::new();
        let mut from_image = Bootstrap::new();
        let visited = mft::stream(&mut read, &layout, 3 * 4096, |no, buf| {
            seen.push(no);
            from_image.feed(no, buf);
        })
        .unwrap();
        assert_eq!(visited, valid, "seed {seed}");
        assert_eq!(seen, (0..valid).collect::<Vec<_>>(), "every record once, in order");
        assert!(reads > 3);

        let mut direct = Bootstrap::new();
        for (no, mut bytes) in all.into_iter().filter(|(no, _)| *no < valid) {
            direct.feed(no, &mut bytes);
        }
        let (ix_img, st_img) = from_image.finish();
        let (ix_dir, _) = direct.finish();
        assert_eq!(snapshot(&ix_img), snapshot(&ix_dir), "seed {seed}");
        assert_eq!(st_img.corrupt, 0);
        let mft_node = ix_img.iter().find(|n| n.name == "$MFT").expect("$MFT indexed");
        assert_eq!(mft_node.sizes.allocated, clusters * 4096);
        let model: BTreeSet<String> = m.nodes.keys().filter(|k| **k != m.root).map(|k| format!("/{}", m.path(*k))).collect();
        let indexed: BTreeSet<String> =
            ix_img.iter().filter(|n| n.name != "$MFT" && n.parent.is_some()).map(|n| ix_img.path(n.id, "", '/')).collect();
        assert_eq!(indexed, model, "seed {seed}");
    }
}

#[test]
fn chunk_must_be_cluster_multiple() {
    let layout = mft::MftLayout { runs: vec![Run { vcn: 0, len: 1, lcn: Some(1) }], record_size: 1024, cluster: 4096, valid_len: 4096 };
    let mut read = |_: u64, _: &mut [u8]| Ok(());
    assert!(mft::stream(&mut read, &layout, 1000, |_, _| {}).is_err());
}

#[test]
fn record_offsets_follow_runs() {
    let layout = mft::MftLayout {
        runs: vec![Run { vcn: 0, len: 2, lcn: Some(100) }, Run { vcn: 2, len: 2, lcn: Some(10) }],
        record_size: 1024,
        cluster: 4096,
        valid_len: 16 * 1024,
    };
    assert_eq!(layout.record_offset(0), Some(100 * 4096));
    assert_eq!(layout.record_offset(5), Some(101 * 4096 + 1024));
    assert_eq!(layout.record_offset(9), Some(10 * 4096 + 1024));
    assert_eq!(layout.record_offset(16), None);
}
