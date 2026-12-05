//! Non-resident attribute run lists ("mapping pairs").
//!
//! Each run starts with a header byte: low nibble = byte count of the run length (unsigned),
//! high nibble = byte count of the LCN offset (signed, relative to the previous run's LCN).
//! An offset size of 0 marks a sparse run. A zero header byte terminates the list.

use crate::error::ParseError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub len: u64,
    /// `None` for sparse runs.
    pub lcn: Option<u64>,
}

pub fn decode(b: &[u8], start_vcn: u64) -> Result<Vec<Run>, ParseError> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut vcn = start_vcn;
    let mut lcn: i64 = 0;
    loop {
        let Some(&h) = b.get(pos) else {
            return Err(ParseError::BadRun { offset: pos });
        };
        if h == 0 {
            return Ok(runs);
        }
        let len_size = (h & 0x0F) as usize;
        let off_size = (h >> 4) as usize;
        if len_size == 0 || len_size > 8 || off_size > 8 {
            return Err(ParseError::BadRun { offset: pos });
        }
        let body = b.get(pos + 1..pos + 1 + len_size + off_size).ok_or(ParseError::BadRun { offset: pos })?;
        let mut len = 0u64;
        for (i, byte) in body[..len_size].iter().enumerate() {
            len |= (*byte as u64) << (8 * i);
        }
        if len == 0 {
            return Err(ParseError::BadRun { offset: pos });
        }
        let run_lcn = if off_size == 0 {
            None
        } else {
            let mut off = 0i64;
            for (i, byte) in body[len_size..].iter().enumerate() {
                off |= (*byte as i64) << (8 * i);
            }
            // Sign-extend from off_size bytes.
            let shift = 64 - 8 * off_size as u32;
            off = (off << shift) >> shift;
            lcn = lcn.checked_add(off).ok_or(ParseError::BadRun { offset: pos })?;
            if lcn < 0 {
                return Err(ParseError::BadRun { offset: pos });
            }
            Some(lcn as u64)
        };
        runs.push(Run { vcn, len, lcn: run_lcn });
        vcn = vcn.checked_add(len).ok_or(ParseError::BadRun { offset: pos })?;
        pos += 1 + len_size + off_size;
    }
}

/// Smallest number of bytes holding `v` as a two's-complement signed value.
fn signed_size(v: i64) -> usize {
    (1..=8)
        .find(|&n| {
            let shift = 64 - 8 * n as u32;
            (v << shift) >> shift == v
        })
        .unwrap_or(8)
}

fn unsigned_size(v: u64) -> usize {
    (1..=8).find(|&n| n == 8 || v >> (8 * n) == 0).unwrap_or(8)
}

/// Encodes runs given as (length, absolute LCN or None for sparse). Inverse of [`decode`].
pub fn encode(runs: &[(u64, Option<u64>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev: i64 = 0;
    for &(len, lcn) in runs {
        let ls = unsigned_size(len);
        let (os, off) = match lcn {
            Some(l) => {
                let off = l as i64 - prev;
                prev = l as i64;
                (signed_size(off), off)
            }
            None => (0, 0),
        };
        out.push(((os as u8) << 4) | ls as u8);
        out.extend_from_slice(&len.to_le_bytes()[..ls]);
        out.extend_from_slice(&off.to_le_bytes()[..os]);
    }
    out.push(0);
    out
}

/// Sum of allocated (non-sparse) clusters.
pub fn allocated_clusters(runs: &[Run]) -> u64 {
    runs.iter().filter(|r| r.lcn.is_some()).map(|r| r.len).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_known_bytes() {
        // 0x21: len 1 byte, off 2 bytes. len=0x18, off=0x5634 -> LCN 0x5634.
        // 0x11: len 1, off 1. len=0x10, off=-0x10 (0xF0) -> LCN 0x5624.
        // 0x01: sparse run of 8 clusters.
        let b = [0x21, 0x18, 0x34, 0x56, 0x11, 0x10, 0xF0, 0x01, 0x08, 0x00];
        let r = decode(&b, 0).unwrap();
        assert_eq!(
            r,
            vec![
                Run { vcn: 0, len: 0x18, lcn: Some(0x5634) },
                Run { vcn: 0x18, len: 0x10, lcn: Some(0x5624) },
                Run { vcn: 0x28, len: 8, lcn: None },
            ]
        );
        assert_eq!(allocated_clusters(&r), 0x28);
    }

    #[test]
    fn multi_byte_lengths_and_offsets_roundtrip() {
        let runs = [(0x1_0000_0000, Some(0x7FFF_FFFF)), (3, Some(5)), (0x80, None), (1, Some(0xFF_FFFF_FFFF)), (200, Some(0x80))];
        let enc = encode(&runs);
        let dec = decode(&enc, 100).unwrap();
        let back: Vec<_> = dec.iter().map(|r| (r.len, r.lcn)).collect();
        assert_eq!(back, runs.to_vec());
        assert_eq!(dec[0].vcn, 100);
        assert_eq!(dec[1].vcn, 100 + 0x1_0000_0000);
    }

    #[test]
    fn sign_extension_boundaries() {
        // Offsets exactly at byte boundaries: +127, -128, +128 needs two bytes.
        for runs in [vec![(1, Some(127))], vec![(1, Some(200)), (1, Some(72))], vec![(1, Some(128))]] {
            let enc = encode(&runs);
            let back: Vec<_> = decode(&enc, 0).unwrap().iter().map(|r| (r.len, r.lcn)).collect();
            assert_eq!(back, runs);
        }
    }

    #[test]
    fn rejects_malformed() {
        assert!(decode(&[], 0).is_err(), "no terminator");
        assert!(decode(&[0x21, 0x18], 0).is_err(), "truncated body");
        assert!(decode(&[0x10, 0x00], 0).is_err(), "zero length size");
        assert!(decode(&[0x11, 0x01, 0xF0, 0x00], 0).is_err(), "negative absolute LCN");
        assert!(decode(&[0x01, 0x00, 0x00], 0).is_err(), "zero-length run");
    }
}
