//! Locating and streaming `$MFT` over an abstract sector reader.
//!
//! The Windows layer passes `Volume::read_at`; tests pass a synthetic disk image. Everything
//! here is arithmetic over reads: run assembly, record offsets, chunking, the valid-length
//! clamp and record numbering across runs.

use std::io;

use anyhow::{bail, ensure, Context};

use crate::boot::BootSector;
use crate::record::{self, FixupMode, ATTR_DATA};
use crate::runs::{self, Run};

/// Reads `buf.len()` bytes at a volume byte offset (sector-aligned offset and length).
pub type ReadAt<'a> = dyn FnMut(u64, &mut [u8]) -> io::Result<()> + 'a;

/// Where `$MFT` lives on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MftLayout {
    /// Runs of the unnamed `$DATA` of `$MFT`, sorted by VCN.
    pub runs: Vec<Run>,
    pub record_size: u32,
    pub cluster: u32,
    /// Bytes of `$MFT` holding initialized records (`MftValidDataLength`).
    pub valid_len: u64,
}

impl MftLayout {
    pub fn records(&self) -> u64 {
        self.valid_len / self.record_size as u64
    }

    /// Volume byte offset of a record, if it lies in an allocated run.
    pub fn record_offset(&self, record_no: u64) -> Option<u64> {
        let cl = self.cluster as u64;
        let byte = record_no * self.record_size as u64;
        let vcn = byte / cl;
        let r = self.runs.iter().find(|r| vcn >= r.vcn && vcn < r.vcn + r.len)?;
        Some(r.lcn? * cl + (byte - r.vcn * cl))
    }
}

/// Reads one record at a volume offset; returns it with the decoded runs of its unnamed
/// non-resident `$DATA` extents.
fn read_record_runs(read: &mut ReadAt<'_>, offset: u64, record_size: u32) -> anyhow::Result<(record::Record, Vec<Run>)> {
    let mut buf = vec![0u8; record_size as usize];
    read(offset, &mut buf)?;
    record::apply_fixup(&mut buf, FixupMode::Strict)?;
    let r = record::parse(&buf)?;
    let mut out = Vec::new();
    for d in r.data.iter().filter(|d| !d.named) {
        if let Some(range) = d.runs.clone() {
            out.extend(runs::decode(&buf[range], d.start_vcn)?);
        }
    }
    Ok((r, out))
}

/// Reads record 0 (`$MFT` itself) and assembles its run list, following the attribute list
/// into extension records when `$MFT` is fragmented beyond one record.
pub fn layout(read: &mut ReadAt<'_>, boot: &BootSector, valid_len: u64) -> anyhow::Result<MftLayout> {
    let (r0, runs) = read_record_runs(read, boot.mft_offset(), boot.record_size).context("reading $MFT record 0")?;
    let mut layout = MftLayout { runs, record_size: boot.record_size, cluster: boot.bytes_per_cluster, valid_len };
    let mut ext: Vec<u64> =
        r0.attr_list.iter().filter(|e| e.attr_type == ATTR_DATA && !e.named && e.record.key != 0).map(|e| e.record.key).collect();
    ext.sort();
    ext.dedup();
    for no in ext {
        let off = layout.record_offset(no).with_context(|| format!("$MFT extension record {no} outside known runs"))?;
        let (_, more) = read_record_runs(read, off, boot.record_size)?;
        layout.runs.extend(more);
        layout.runs.sort_by_key(|r| r.vcn);
        layout.runs.dedup();
    }
    if layout.runs.is_empty() {
        bail!("$MFT has no data runs");
    }
    Ok(layout)
}

/// Streams every initialized record to `f(record_no, raw_bytes)` in record order, reading
/// `chunk` bytes at a time (a multiple of the cluster size). Returns records visited.
pub fn stream(read: &mut ReadAt<'_>, layout: &MftLayout, chunk: u64, mut f: impl FnMut(u64, &mut [u8])) -> anyhow::Result<u64> {
    let rs = layout.record_size as u64;
    let cl = layout.cluster as u64;
    ensure!(chunk >= cl && chunk % cl == 0, "chunk must be a positive multiple of the cluster size");
    let limit = layout.valid_len / rs * rs;
    let mut buf = vec![0u8; chunk as usize];
    let mut visited = 0;
    for run in &layout.runs {
        let Some(lcn) = run.lcn else { continue };
        let start = run.vcn * cl;
        let end = ((run.vcn + run.len) * cl).min(limit);
        let mut pos = start;
        while pos < end {
            let n = (end - pos).min(chunk);
            let n_read = n.div_ceil(cl) * cl;
            let piece = &mut buf[..n_read as usize];
            read(lcn * cl + (pos - start), piece).with_context(|| format!("reading $MFT at stream offset {pos}"))?;
            let mut off = 0;
            while off + rs <= n {
                f((pos + off) / rs, &mut piece[off as usize..(off + rs) as usize]);
                visited += 1;
                off += rs;
            }
            pos += n;
        }
    }
    Ok(visited)
}
