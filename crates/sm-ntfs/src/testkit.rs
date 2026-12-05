//! Synthetic NTFS structures for tests (feature `testkit`).
//!
//! * [`RecordBuilder`] writes FILE records byte by byte, including the update sequence
//!   array, so parsing is tested against the on-disk layout rather than a mirror of it.
//! * [`encode_usn`] / [`read_buffer`] produce `FSCTL_READ_USN_JOURNAL` output.
//! * [`render_model`] / [`ModelRecords`] / [`journal_for_op`] render an
//!   [`sm_core::sim::ModelFs`] as an NTFS volume: MFT records (with extension records and
//!   attribute lists) and the USN records an operation would generate.

use std::collections::BTreeMap;

use sm_core::sim::{ModelFs, Op, Rng};
use sm_core::{FileId, Sizes};

use crate::record::{
    ATTR_ATTRIBUTE_LIST, ATTR_DATA, ATTR_END, ATTR_FILE_NAME, ATTR_STANDARD_INFORMATION, FLAG_DIRECTORY, FLAG_IN_USE, NS_DOS, NS_WIN32,
};
use crate::resolve::RecordFetch;
use crate::runs;
use crate::usn::{reason, UsnRecord, FILE_ATTRIBUTE_DIRECTORY};

pub const RECORD_SIZE: usize = 1024;
/// Update sequence number stamped by the builder.
pub const TEST_USN: u16 = 7;
const FIRST_ATTR: usize = 0x38;

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

pub struct RecordBuilder {
    record_no: u32,
    seq: u16,
    flags: u16,
    base: u64,
    attrs: Vec<Vec<u8>>,
    next_id: u16,
}

impl RecordBuilder {
    pub fn new(record_no: u64, seq: u16) -> Self {
        Self { record_no: record_no as u32, seq, flags: FLAG_IN_USE, base: 0, attrs: Vec::new(), next_id: 0 }
    }

    pub fn dir(mut self) -> Self {
        self.flags |= FLAG_DIRECTORY;
        self
    }

    pub fn free(mut self) -> Self {
        self.flags &= !FLAG_IN_USE;
        self
    }

    pub fn base(mut self, base: FileId) -> Self {
        self.base = base.to_ntfs_ref();
        self
    }

    fn resident(&mut self, ty: u32, name: &str, value: &[u8]) {
        let name_b = utf16(name);
        let value_off = align8(0x18 + name_b.len());
        let len = align8(value_off + value.len());
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 0;
        a[9] = (name_b.len() / 2) as u8;
        a[0x0A..0x0C].copy_from_slice(&0x18u16.to_le_bytes());
        a[0x0E..0x10].copy_from_slice(&self.next_id.to_le_bytes());
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&(value_off as u16).to_le_bytes());
        a[0x18..0x18 + name_b.len()].copy_from_slice(&name_b);
        a[value_off..value_off + value.len()].copy_from_slice(value);
        self.next_id += 1;
        self.attrs.push(a);
    }

    #[allow(clippy::too_many_arguments)]
    fn non_resident(
        &mut self,
        ty: u32,
        name: &str,
        flags: u16,
        start_vcn: u64,
        runs: &[(u64, Option<u64>)],
        alloc: u64,
        data: u64,
        total: Option<u64>,
    ) {
        let name_b = utf16(name);
        let header = if total.is_some() { 0x48 } else { 0x40 };
        let runs_off = align8(header + name_b.len());
        let run_bytes = runs::encode(runs);
        let len = align8(runs_off + run_bytes.len());
        let clusters: u64 = runs.iter().map(|r| r.0).sum();
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[9] = (name_b.len() / 2) as u8;
        a[0x0A..0x0C].copy_from_slice(&(header as u16).to_le_bytes());
        a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        a[0x0E..0x10].copy_from_slice(&self.next_id.to_le_bytes());
        a[0x10..0x18].copy_from_slice(&start_vcn.to_le_bytes());
        a[0x18..0x20].copy_from_slice(&(start_vcn + clusters.max(1) - 1).to_le_bytes());
        a[0x20..0x22].copy_from_slice(&(runs_off as u16).to_le_bytes());
        a[0x28..0x30].copy_from_slice(&alloc.to_le_bytes());
        a[0x30..0x38].copy_from_slice(&data.to_le_bytes());
        a[0x38..0x40].copy_from_slice(&data.to_le_bytes());
        if let Some(t) = total {
            a[0x40..0x48].copy_from_slice(&t.to_le_bytes());
        }
        a[header..header + name_b.len()].copy_from_slice(&name_b);
        a[runs_off..runs_off + run_bytes.len()].copy_from_slice(&run_bytes);
        self.next_id += 1;
        self.attrs.push(a);
    }

    pub fn name(mut self, parent: FileId, name: &str, namespace: u8) -> Self {
        let n = utf16(name);
        let mut v = vec![0u8; 0x42 + n.len()];
        v[0..8].copy_from_slice(&parent.to_ntfs_ref().to_le_bytes());
        v[0x40] = (n.len() / 2) as u8;
        v[0x41] = namespace;
        v[0x42..].copy_from_slice(&n);
        self.resident(ATTR_FILE_NAME, "", &v);
        self
    }

    /// `$STANDARD_INFORMATION` with creation and modification FILETIMEs.
    pub fn times(mut self, created: u64, modified: u64) -> Self {
        let mut v = vec![0u8; 0x48];
        v[0..8].copy_from_slice(&created.to_le_bytes());
        v[8..16].copy_from_slice(&modified.to_le_bytes());
        v[0x10..0x18].copy_from_slice(&modified.to_le_bytes());
        v[0x18..0x20].copy_from_slice(&modified.to_le_bytes());
        self.resident(ATTR_STANDARD_INFORMATION, "", &v);
        self
    }

    pub fn resident_data(mut self, len: usize) -> Self {
        let v: Vec<u8> = (0..len).map(|i| i as u8).collect();
        self.resident(ATTR_DATA, "", &v);
        self
    }

    pub fn nonresident_data(mut self, logical: u64, allocated: u64, runs: &[(u64, Option<u64>)]) -> Self {
        self.non_resident(ATTR_DATA, "", 0, 0, runs, allocated, logical, None);
        self
    }

    pub fn named_nonresident_data(mut self, name: &str, logical: u64, allocated: u64, runs: &[(u64, Option<u64>)]) -> Self {
        self.non_resident(ATTR_DATA, name, 0, 0, runs, allocated, logical, None);
        self
    }

    /// Sparse (`flags = 0x8000`) or compressed (`0x0001`) stream with a "total allocated".
    pub fn packed_data(mut self, logical: u64, alloc_size: u64, total_alloc: u64, flags: u16, runs: &[(u64, Option<u64>)]) -> Self {
        self.non_resident(ATTR_DATA, "", flags, 0, runs, alloc_size, logical, Some(total_alloc));
        self
    }

    /// A non-first extent of the unnamed `$DATA` (as found in extension records).
    pub fn extent_data(mut self, start_vcn: u64, runs: &[(u64, Option<u64>)]) -> Self {
        self.non_resident(ATTR_DATA, "", 0, start_vcn, runs, 0, 0, None);
        self
    }

    /// Resident `$ATTRIBUTE_LIST` with entries (type, start VCN, record holding it).
    pub fn attr_list(mut self, entries: &[(u32, u64, FileId)]) -> Self {
        let mut v = Vec::new();
        for (i, (ty, vcn, rec)) in entries.iter().enumerate() {
            let mut e = vec![0u8; 0x20];
            e[0..4].copy_from_slice(&ty.to_le_bytes());
            e[4..6].copy_from_slice(&0x20u16.to_le_bytes());
            e[7] = 0x1A;
            e[8..16].copy_from_slice(&vcn.to_le_bytes());
            e[0x10..0x18].copy_from_slice(&rec.to_ntfs_ref().to_le_bytes());
            e[0x18..0x1A].copy_from_slice(&(i as u16).to_le_bytes());
            v.extend_from_slice(&e);
        }
        self.resident(ATTR_ATTRIBUTE_LIST, "", &v);
        self
    }

    /// Serializes to a 1 KB record with the update sequence applied (as on disk).
    pub fn build(self) -> Vec<u8> {
        let mut b = vec![0u8; RECORD_SIZE];
        let mut off = FIRST_ATTR;
        // Attributes must be ordered by type on disk.
        let mut attrs = self.attrs;
        attrs.sort_by_key(|a| u32::from_le_bytes([a[0], a[1], a[2], a[3]]));
        for a in &attrs {
            assert!(off + a.len() + 8 <= RECORD_SIZE, "attributes overflow the record");
            b[off..off + a.len()].copy_from_slice(a);
            off += a.len();
        }
        b[off..off + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        let used = off + 8;
        b[0..4].copy_from_slice(b"FILE");
        b[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        b[6..8].copy_from_slice(&3u16.to_le_bytes());
        b[0x10..0x12].copy_from_slice(&self.seq.to_le_bytes());
        b[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
        b[0x14..0x16].copy_from_slice(&(FIRST_ATTR as u16).to_le_bytes());
        b[0x16..0x18].copy_from_slice(&self.flags.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&(used as u32).to_le_bytes());
        b[0x1C..0x20].copy_from_slice(&(RECORD_SIZE as u32).to_le_bytes());
        b[0x20..0x28].copy_from_slice(&self.base.to_le_bytes());
        b[0x28..0x2A].copy_from_slice(&self.next_id.to_le_bytes());
        b[0x2C..0x30].copy_from_slice(&self.record_no.to_le_bytes());
        // Update sequence: save each sector's last two bytes, stamp the USN there.
        b[0x30..0x32].copy_from_slice(&TEST_USN.to_le_bytes());
        for i in 0..RECORD_SIZE / 512 {
            let t = (i + 1) * 512 - 2;
            let orig = [b[t], b[t + 1]];
            b[0x32 + 2 * i..0x34 + 2 * i].copy_from_slice(&orig);
            b[t..t + 2].copy_from_slice(&TEST_USN.to_le_bytes());
        }
        b
    }
}

/// Encodes a USN record as V2 or V3 according to `r.major`.
pub fn encode_usn(r: &UsnRecord) -> Vec<u8> {
    let name = utf16(&r.name);
    let (base, name_off) = match r.major {
        2 => (24usize, 60usize),
        3 => (40, 76),
        v => panic!("unsupported USN version {v}"),
    };
    let len = align8(name_off + name.len());
    let mut b = vec![0u8; len];
    b[0..4].copy_from_slice(&(len as u32).to_le_bytes());
    b[4..6].copy_from_slice(&r.major.to_le_bytes());
    if r.major == 2 {
        b[8..16].copy_from_slice(&r.frn.to_ntfs_ref().to_le_bytes());
        b[16..24].copy_from_slice(&r.parent.to_ntfs_ref().to_le_bytes());
    } else {
        b[8..16].copy_from_slice(&r.frn.to_ntfs_ref().to_le_bytes());
        b[24..32].copy_from_slice(&r.parent.to_ntfs_ref().to_le_bytes());
    }
    b[base..base + 8].copy_from_slice(&r.usn.to_le_bytes());
    b[base + 8..base + 16].copy_from_slice(&r.timestamp.to_le_bytes());
    b[base + 16..base + 20].copy_from_slice(&r.reason.to_le_bytes());
    b[base + 28..base + 32].copy_from_slice(&r.attributes.to_le_bytes());
    b[base + 32..base + 34].copy_from_slice(&(name.len() as u16).to_le_bytes());
    b[base + 34..base + 36].copy_from_slice(&(name_off as u16).to_le_bytes());
    b[name_off..name_off + name.len()].copy_from_slice(&name);
    b
}

/// An `FSCTL_READ_USN_JOURNAL` output buffer.
pub fn read_buffer(next_usn: i64, recs: &[UsnRecord]) -> Vec<u8> {
    let mut b = next_usn.to_le_bytes().to_vec();
    for r in recs {
        b.extend_from_slice(&encode_usn(r));
    }
    b
}

// ----- model rendering ------------------------------------------------------------------

/// The extension record of model file `k` is `EXT_BASE + k` (models must keep keys below).
pub const EXT_BASE: u64 = 4096;

/// Whether model file `key` is rendered with its `$DATA` in an extension record.
pub fn uses_extension(key: u64) -> bool {
    key % 7 == 3
}

fn data_for(rb: RecordBuilder, m: &ModelFs, s: Sizes) -> RecordBuilder {
    if s.logical <= m.resident_limit && s.allocated == 0 {
        rb.resident_data(s.logical as usize)
    } else {
        let clusters = s.allocated / m.cluster;
        let runs: Vec<(u64, Option<u64>)> = if clusters == 0 { vec![] } else { vec![(clusters, Some(1000))] };
        rb.nonresident_data(s.logical, s.allocated, &runs)
    }
}

/// Renders all MFT records of a model whose root key is 5 (NTFS layout).
pub fn render_model(m: &ModelFs) -> BTreeMap<u64, Vec<u8>> {
    assert_eq!(m.root, crate::ROOT_RECORD, "NTFS models must use record 5 as root");
    let mut out = BTreeMap::new();
    for (&k, n) in &m.nodes {
        let id = m.id(k);
        let mut rb = RecordBuilder::new(k, id.gen);
        if n.is_dir {
            rb = rb.dir();
        }
        let links: Vec<(FileId, String)> =
            if k == m.root { vec![(id, ".".to_string())] } else { n.links.iter().map(|(p, name)| (m.id(*p), name.clone())).collect() };
        let sizes = m.sizes(k);
        if !n.is_dir && (uses_extension(k) || links.len() > 4) {
            // First name stays in the base record; further names and $DATA go to an
            // extension record, like NTFS does when a record overflows.
            rb = rb.name(links[0].0, &links[0].1, NS_WIN32);
            let mut list = vec![(ATTR_FILE_NAME, 0, id)];
            assert!(k < EXT_BASE && links.len() <= 7, "model too large for the NTFS rendering");
            let ext_id = FileId::new(EXT_BASE + k, 1);
            let mut eb = RecordBuilder::new(ext_id.key, 1).base(id);
            for (p, name) in &links[1..] {
                eb = eb.name(*p, name, NS_WIN32);
                list.push((ATTR_FILE_NAME, 0, ext_id));
            }
            eb = data_for(eb, m, sizes);
            list.push((ATTR_DATA, 0, ext_id));
            out.insert(ext_id.key, eb.build());
            rb = rb.attr_list(&list);
        } else {
            for (i, (p, name)) in links.iter().enumerate() {
                rb = rb.name(*p, name, NS_WIN32);
                if i == 0 && k % 5 == 1 {
                    rb = rb.name(*p, "SHORT~1", NS_DOS);
                }
            }
            if !n.is_dir {
                rb = data_for(rb, m, sizes);
            }
        }
        out.insert(k, rb.build());
    }
    out
}

/// [`RecordFetch`] over a model, with FSCTL "nearest at or below" semantics.
pub struct ModelRecords<'a>(pub &'a ModelFs);

impl RecordFetch for ModelRecords<'_> {
    fn fetch(&mut self, no: u64) -> anyhow::Result<Option<(u64, Vec<u8>)>> {
        Ok(render_model(self.0).range(..=no).next_back().map(|(k, v)| (*k, v.clone())))
    }
}

/// Applies `op` to the model and returns the USN records NTFS would write for it.
pub fn journal_for_op(m: &mut ModelFs, op: &Op, rng: &mut Rng, usn: &mut i64, major: u16) -> Vec<UsnRecord> {
    let mut mk = |m: &ModelFs, key: u64, gen_id: Option<FileId>, parent: u64, name: &str, reason: u32| {
        *usn += 0x60;
        let is_dir = m.nodes.get(&key).map(|n| n.is_dir).unwrap_or(false);
        UsnRecord {
            major,
            frn: gen_id.unwrap_or_else(|| m.id(key)),
            parent: m.id(parent),
            usn: *usn,
            timestamp: 0,
            reason,
            attributes: if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { 0x20 },
            name: name.to_string(),
        }
    };
    use reason::*;
    match op {
        Op::Mkdir { parent, name } => {
            let k = m.apply(op, rng);
            vec![mk(m, k, None, *parent, name, FILE_CREATE), mk(m, k, None, *parent, name, FILE_CREATE | CLOSE)]
        }
        Op::Create { parent, name } => {
            let k = m.apply(op, rng);
            vec![mk(m, k, None, *parent, name, FILE_CREATE), mk(m, k, None, *parent, name, FILE_CREATE | DATA_EXTEND | CLOSE)]
        }
        Op::Resize { key, logical } => {
            let grow = *logical >= m.nodes[key].logical;
            let (p, name) = m.nodes[key].links[0].clone();
            m.apply(op, rng);
            let r = if grow { DATA_EXTEND } else { DATA_TRUNCATION };
            vec![mk(m, *key, None, p, &name, r), mk(m, *key, None, p, &name, r | CLOSE)]
        }
        Op::Rename { key, link, parent, name } => {
            let (op_, oname) = m.nodes[key].links[*link].clone();
            let old = mk(m, *key, None, op_, &oname, RENAME_OLD_NAME);
            m.apply(op, rng);
            vec![old, mk(m, *key, None, *parent, name, RENAME_NEW_NAME), mk(m, *key, None, *parent, name, RENAME_NEW_NAME | CLOSE)]
        }
        Op::Delete { key } => {
            let id = m.id(*key);
            let (p, name) = m.nodes[key].links[0].clone();
            let r = mk(m, *key, Some(id), p, &name, FILE_DELETE | CLOSE);
            m.apply(op, rng);
            vec![r]
        }
        Op::Link { key, parent, name } => {
            m.apply(op, rng);
            vec![mk(m, *key, None, *parent, name, HARD_LINK_CHANGE), mk(m, *key, None, *parent, name, HARD_LINK_CHANGE | CLOSE)]
        }
        Op::Unlink { key, link } => {
            let (p, name) = m.nodes[key].links[*link].clone();
            let r = mk(m, *key, None, p, &name, HARD_LINK_CHANGE | CLOSE);
            m.apply(op, rng);
            vec![r]
        }
    }
}

// ----- synthetic volume image -------------------------------------------------------------

/// A boot sector for 4 KB clusters and 1 KB records with `$MFT` at `mft_lcn`.
pub fn boot_sector(mft_lcn: u64, total_sectors: u64) -> Vec<u8> {
    let mut b = vec![0u8; 512];
    b[3..11].copy_from_slice(b"NTFS    ");
    b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    b[0x0D] = 8;
    b[0x28..0x30].copy_from_slice(&total_sectors.to_le_bytes());
    b[0x30..0x38].copy_from_slice(&mft_lcn.to_le_bytes());
    b[0x38..0x40].copy_from_slice(&2u64.to_le_bytes());
    b[0x40] = 0xF6;
    b
}

/// Builds a volume image whose `$MFT` occupies `runs` (clusters, LCN) in VCN order and
/// contains `records` plus a synthesized record 0 (`$MFT`). With `fragmented`, record 0
/// holds only the first run and points through its attribute list to record 3, which holds
/// the remaining runs. Returns the image and every record written (including 0 and 3).
pub fn volume_image(
    records: &BTreeMap<u64, Vec<u8>>,
    valid_records: u64,
    runs: &[(u64, u64)],
    fragmented: bool,
) -> (Vec<u8>, BTreeMap<u64, Vec<u8>>) {
    const CL: u64 = 4096;
    let total_clusters: u64 = runs.iter().map(|r| r.0).sum();
    assert!(total_clusters * CL >= valid_records * RECORD_SIZE as u64, "runs too small");
    let rel: Vec<(u64, Option<u64>)> = runs.iter().map(|&(len, lcn)| (len, Some(lcn))).collect();
    let mft_id = FileId::new(0, 1);
    let root = FileId::new(crate::ROOT_RECORD, 5);
    let valid_len = valid_records * RECORD_SIZE as u64;
    let mut all = records.clone();
    if fragmented {
        let r0 = RecordBuilder::new(0, 1)
            .name(root, "$MFT", NS_WIN32)
            .attr_list(&[(ATTR_FILE_NAME, 0, mft_id), (ATTR_DATA, 0, mft_id), (ATTR_DATA, runs[0].0, FileId::new(3, 1))])
            .nonresident_data(valid_len, total_clusters * CL, &rel[..1])
            .build();
        let r3 = RecordBuilder::new(3, 1).base(mft_id).extent_data(runs[0].0, &rel[1..]).build();
        all.insert(0, r0);
        all.insert(3, r3);
    } else {
        let r0 = RecordBuilder::new(0, 1).name(root, "$MFT", NS_WIN32).nonresident_data(valid_len, total_clusters * CL, &rel).build();
        all.insert(0, r0);
    }
    let end = runs.iter().map(|&(len, lcn)| (lcn + len) * CL).max().unwrap_or(0);
    let mut img = vec![0u8; end as usize];
    img[..512].copy_from_slice(&boot_sector(runs[0].1, end / 512));
    for (&no, bytes) in &all {
        if no >= valid_records {
            continue;
        }
        let byte = no * RECORD_SIZE as u64;
        let mut vcn0 = 0;
        for &(len, lcn) in runs {
            if byte < (vcn0 + len) * CL {
                let off = (lcn * CL + byte - vcn0 * CL) as usize;
                img[off..off + RECORD_SIZE].copy_from_slice(bytes);
                break;
            }
            vcn0 += len;
        }
    }
    (img, all)
}
