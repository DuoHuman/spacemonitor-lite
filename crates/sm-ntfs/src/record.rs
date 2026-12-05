//! MFT FILE records.
//!
//! Layout references: the NTFS documentation in the Linux kernel (`fs/ntfs3`) and
//! "NTFS Documentation" by Richard Russon & Yuval Fledel. Only the attributes needed for
//! sizes and names are decoded: `$FILE_NAME` (0x30), `$DATA` (0x80), `$ATTRIBUTE_LIST`
//! (0x20). Everything else is skipped by its length field.

use std::ops::Range;

use sm_core::{FileId, Sizes};

use crate::error::ParseError;
use crate::le::{slice, u16_at, u32_at, u64_at, u8_at, utf16_at};

pub const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub const ATTR_FILE_NAME: u32 = 0x30;
pub const ATTR_DATA: u32 = 0x80;
pub const ATTR_END: u32 = 0xFFFF_FFFF;

pub const NS_POSIX: u8 = 0;
pub const NS_WIN32: u8 = 1;
pub const NS_DOS: u8 = 2;
pub const NS_WIN32_AND_DOS: u8 = 3;

pub const FLAG_IN_USE: u16 = 0x01;
pub const FLAG_DIRECTORY: u16 = 0x02;

const ATTR_FLAG_COMPRESSED: u16 = 0x00FF;
const ATTR_FLAG_SPARSE: u16 = 0x8000;

/// Update sequence fixups are applied per 512-byte stride regardless of sector size.
pub const FIXUP_STRIDE: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixupMode {
    /// Every sector must carry the update sequence number (raw reads of `$MFT`).
    Strict,
    /// Records returned by `FSCTL_GET_NTFS_FILE_RECORD` may already have fixups applied:
    /// if every sector tail equals its saved original the buffer is accepted as-is.
    Lenient,
}

/// Restores the original last two bytes of every sector of a FILE/INDX record.
pub fn apply_fixup(buf: &mut [u8], mode: FixupMode) -> Result<(), ParseError> {
    if slice(buf, 0, 4, "record signature")? != b"FILE" {
        return Err(ParseError::BadSignature);
    }
    let usa_off = u16_at(buf, 4, "update sequence offset")? as usize;
    let usa_count = u16_at(buf, 6, "update sequence count")? as usize;
    if usa_count < 2 {
        return Err(ParseError::BadFixup { sector: 0 });
    }
    let sectors = usa_count - 1;
    if sectors * FIXUP_STRIDE > buf.len() {
        return Err(ParseError::Truncated { what: "record sectors", offset: buf.len() });
    }
    let usa = slice(buf, usa_off, usa_count * 2, "update sequence array")?.to_vec();
    let usn = [usa[0], usa[1]];
    let tail = |i: usize| (i + 1) * FIXUP_STRIDE - 2;
    let stamped = (0..sectors).all(|i| buf[tail(i)..tail(i) + 2] == usn);
    if !stamped {
        // Already fixed up: every sector tail holds the original bytes saved in the array
        // (which a fixup leaves in place). This also accepts tails whose original data
        // happens to equal the sequence number.
        let restored = (0..sectors).all(|i| buf[tail(i)..tail(i) + 2] == usa[2 + 2 * i..4 + 2 * i]);
        if mode == FixupMode::Lenient && restored {
            return Ok(());
        }
        let bad = (0..sectors).find(|&i| buf[tail(i)..tail(i) + 2] != usn).unwrap_or(0);
        return Err(ParseError::BadFixup { sector: bad });
    }
    for i in 0..sectors {
        let t = tail(i);
        buf[t..t + 2].copy_from_slice(&usa[2 + 2 * i..4 + 2 * i]);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileName {
    pub parent: FileId,
    pub name: String,
    pub namespace: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataAttr {
    /// Named streams are alternate data streams (`file:stream`).
    pub named: bool,
    pub resident: bool,
    pub start_vcn: u64,
    /// Only meaningful when `start_vcn == 0`.
    pub logical: u64,
    /// Bytes on disk. For sparse/compressed streams this is the "total allocated" field.
    /// Only meaningful when `start_vcn == 0`.
    pub allocated: u64,
    /// Byte range of the run list inside the record buffer (non-resident only).
    pub runs: Option<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrListEntry {
    pub attr_type: u32,
    pub start_vcn: u64,
    /// Record holding the attribute.
    pub record: FileId,
    pub named: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// Record number stored in the header (NTFS 3.1+), if present.
    pub record_no: Option<u32>,
    pub seq: u16,
    pub in_use: bool,
    pub is_dir: bool,
    /// Set for extension records: the base record they belong to.
    pub base: Option<FileId>,
    /// `$FILE_NAME`s excluding DOS-only short names.
    pub names: Vec<FileName>,
    pub data: Vec<DataAttr>,
    pub attr_list: Vec<AttrListEntry>,
    /// The attribute list itself is non-resident and was not decoded.
    pub attr_list_nonresident: bool,
    /// `max(created, modified)` from `$STANDARD_INFORMATION`, as [`sm_core::model::Touched`]
    /// minutes; 0 if absent. Creation time matters because extractors preserve old mtimes.
    pub touched: u32,
}

impl Record {
    /// Primary link: smallest (parent record, name). Deterministic across bootstrap and
    /// resolver, and the same rule as the test model.
    pub fn primary_name(&self) -> Option<&FileName> {
        self.names.iter().min_by(|a, b| (a.parent.key, &a.name).cmp(&(b.parent.key, &b.name)))
    }

    /// Sizes from the `$DATA` attributes present in this record.
    pub fn sizes(&self) -> Sizes {
        sizes_of(self.data.iter())
    }

    /// Records (other than `this`) that hold the first extent of a `$DATA` attribute or a
    /// `$FILE_NAME`, according to the attribute list.
    pub fn records_elsewhere(&self, this: u64) -> Vec<FileId> {
        let mut v: Vec<FileId> = self
            .attr_list
            .iter()
            .filter(|e| e.record.key != this)
            .filter(|e| (e.attr_type == ATTR_DATA && e.start_vcn == 0) || e.attr_type == ATTR_FILE_NAME)
            .map(|e| e.record)
            .collect();
        v.sort();
        v.dedup();
        v
    }
}

/// Logical size of the unnamed stream plus allocation of all streams, first extents only.
pub fn sizes_of<'a>(data: impl Iterator<Item = &'a DataAttr>) -> Sizes {
    let mut s = Sizes::default();
    for d in data.filter(|d| d.start_vcn == 0) {
        if !d.named {
            s.logical = d.logical;
        }
        s.allocated += d.allocated;
    }
    s
}

/// Parses a FILE record whose fixups have already been applied.
pub fn parse(buf: &[u8]) -> Result<Record, ParseError> {
    if slice(buf, 0, 4, "record signature")? != b"FILE" {
        return Err(ParseError::BadSignature);
    }
    let seq = u16_at(buf, 0x10, "sequence")?;
    let first_attr = u16_at(buf, 0x14, "first attribute offset")? as usize;
    let flags = u16_at(buf, 0x16, "flags")?;
    let used = (u32_at(buf, 0x18, "bytes in use")? as usize).min(buf.len());
    let base_ref = u64_at(buf, 0x20, "base reference")?;
    let record_no = if first_attr >= 0x30 { Some(u32_at(buf, 0x2C, "record number")?) } else { None };

    let mut rec = Record {
        record_no,
        seq,
        in_use: flags & FLAG_IN_USE != 0,
        is_dir: flags & FLAG_DIRECTORY != 0,
        base: (base_ref != 0).then(|| FileId::from_ntfs_ref(base_ref)),
        ..Record::default()
    };

    let mut off = first_attr;
    loop {
        let ty = u32_at(buf, off, "attribute type")?;
        if ty == ATTR_END {
            break;
        }
        let len = u32_at(buf, off + 4, "attribute length")? as usize;
        if len < 0x10 || len % 8 != 0 || off + len > used {
            return Err(ParseError::BadAttribute { offset: off });
        }
        let a = &buf[off..off + len];
        let non_resident = u8_at(a, 8, "non-resident flag")? != 0;
        let name_len = u8_at(a, 9, "attribute name length")?;
        let aflags = u16_at(a, 0x0C, "attribute flags")?;
        match ty {
            ATTR_STANDARD_INFORMATION if !non_resident => {
                let v = resident_value(a, off)?;
                let created = u64_at(v, 0, "creation time")?;
                let modified = u64_at(v, 8, "modification time")?;
                rec.touched = sm_core::model::Touched::from_filetime(created.max(modified));
            }
            ATTR_FILE_NAME if !non_resident => {
                let v = resident_value(a, off)?;
                let ns = u8_at(v, 0x41, "file name namespace")?;
                if ns != NS_DOS {
                    let chars = u8_at(v, 0x40, "file name length")? as usize;
                    rec.names.push(FileName {
                        parent: FileId::from_ntfs_ref(u64_at(v, 0, "parent reference")?),
                        name: utf16_at(v, 0x42, chars, "file name")?,
                        namespace: ns,
                    });
                }
            }
            ATTR_DATA => {
                let named = name_len != 0;
                let d = if non_resident {
                    let start_vcn = u64_at(a, 0x10, "start VCN")?;
                    let runs_off = u16_at(a, 0x20, "runs offset")? as usize;
                    if runs_off > len {
                        return Err(ParseError::BadAttribute { offset: off });
                    }
                    let alloc_size = u64_at(a, 0x28, "allocated size")?;
                    let data_size = u64_at(a, 0x30, "data size")?;
                    let packed = aflags & (ATTR_FLAG_COMPRESSED | ATTR_FLAG_SPARSE) != 0;
                    // Compressed/sparse attributes carry the real on-disk total at 0x40.
                    let allocated = if packed && runs_off >= 0x48 { u64_at(a, 0x40, "total allocated")? } else { alloc_size };
                    DataAttr { named, resident: false, start_vcn, logical: data_size, allocated, runs: Some(off + runs_off..off + len) }
                } else {
                    let v = resident_value(a, off)?;
                    DataAttr { named, resident: true, start_vcn: 0, logical: v.len() as u64, allocated: 0, runs: None }
                };
                rec.data.push(d);
            }
            ATTR_ATTRIBUTE_LIST => {
                if non_resident {
                    rec.attr_list_nonresident = true;
                } else {
                    rec.attr_list = parse_attr_list(resident_value(a, off)?)?;
                }
            }
            _ => {}
        }
        off += len;
    }
    Ok(rec)
}

fn resident_value(a: &[u8], off: usize) -> Result<&[u8], ParseError> {
    let vlen = u32_at(a, 0x10, "value length")? as usize;
    let voff = u16_at(a, 0x14, "value offset")? as usize;
    a.get(voff..voff + vlen).ok_or(ParseError::BadAttribute { offset: off })
}

/// Decodes a resident `$ATTRIBUTE_LIST` value.
pub fn parse_attr_list(v: &[u8]) -> Result<Vec<AttrListEntry>, ParseError> {
    let mut out = Vec::new();
    let mut off = 0;
    while off + 0x1A <= v.len() {
        let ty = u32_at(v, off, "attr list type")?;
        let len = u16_at(v, off + 4, "attr list entry length")? as usize;
        if len < 0x1A || off + len > v.len() {
            return Err(ParseError::BadAttribute { offset: off });
        }
        out.push(AttrListEntry {
            attr_type: ty,
            named: u8_at(v, off + 6, "attr list name length")? != 0,
            start_vcn: u64_at(v, off + 8, "attr list start VCN")?,
            record: FileId::from_ntfs_ref(u64_at(v, off + 0x10, "attr list record")?),
        });
        off += len;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::RecordBuilder;

    fn fid(k: u64, g: u16) -> FileId {
        FileId::new(k, g)
    }

    #[test]
    fn fixup_restores_sector_tails() {
        let mut buf = RecordBuilder::new(42, 3).name(fid(5, 5), "a.txt", NS_WIN32).resident_data(10).build();
        // The builder stores original tails in the USA and stamps the USN.
        assert_eq!(&buf[510..512], &[0x07, 0x00]);
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let r = parse(&buf).unwrap();
        assert_eq!(r.seq, 3);
        assert_eq!(r.record_no, Some(42));
        assert_eq!(r.names[0].name, "a.txt");
    }

    #[test]
    fn fixup_detects_torn_write() {
        let mut buf = RecordBuilder::new(42, 3).build();
        buf[1022] ^= 0xFF;
        assert_eq!(apply_fixup(&mut buf.clone(), FixupMode::Strict), Err(ParseError::BadFixup { sector: 1 }));
        assert_eq!(apply_fixup(&mut buf, FixupMode::Lenient), Err(ParseError::BadFixup { sector: 1 }), "partial match is never accepted");
    }

    #[test]
    fn lenient_fixup_accepts_already_fixed_buffer() {
        let mut buf = RecordBuilder::new(42, 3).name(fid(5, 5), "x", NS_WIN32).build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let fixed = buf.clone();
        apply_fixup(&mut buf, FixupMode::Lenient).unwrap();
        assert_eq!(buf, fixed);
        assert!(apply_fixup(&mut buf, FixupMode::Strict).is_err());
    }

    #[test]
    fn lenient_fixup_accepts_tail_equal_to_sequence_number() {
        let mut buf = RecordBuilder::new(42, 3).name(fid(5, 5), "x", NS_WIN32).build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        // Pretend the original data at the end of sector 0 happened to be the USN itself:
        // the saved array entry and the restored tail both hold it.
        let usn = [buf[0x30], buf[0x31]];
        buf[510..512].copy_from_slice(&usn);
        buf[0x32..0x34].copy_from_slice(&usn);
        let fixed = buf.clone();
        apply_fixup(&mut buf, FixupMode::Lenient).unwrap();
        assert_eq!(buf, fixed);
        // A torn buffer (one tail neither stamped nor original) is still rejected.
        buf[1022] ^= 0x55;
        assert!(apply_fixup(&mut buf, FixupMode::Lenient).is_err());
    }

    #[test]
    fn data_attribute_values_survive_sector_boundary() {
        // A long name pushes attributes across offset 510, where fixup bytes live.
        let long = "n".repeat(150);
        let mut buf = RecordBuilder::new(7, 1)
            .name(fid(5, 5), &long, NS_WIN32)
            .name(fid(6, 1), &long, NS_POSIX)
            .nonresident_data(1 << 20, 1 << 20, &[(256, Some(1000))])
            .build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let r = parse(&buf).unwrap();
        assert_eq!(r.names.len(), 2);
        assert_eq!(r.names[1].name, long);
        assert_eq!(r.sizes(), Sizes::new(1 << 20, 1 << 20));
    }

    #[test]
    fn skips_dos_names_and_picks_primary() {
        let mut buf = RecordBuilder::new(30, 1)
            .name(fid(20, 1), "PROGRA~1", NS_DOS)
            .name(fid(20, 1), "Program Files", NS_WIN32)
            .name(fid(9, 1), "zz", NS_POSIX)
            .build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let r = parse(&buf).unwrap();
        assert_eq!(r.names.len(), 2);
        assert_eq!(r.primary_name().unwrap().name, "zz", "smallest parent record wins");
    }

    #[test]
    fn resident_data_has_no_allocation() {
        let mut buf = RecordBuilder::new(30, 1).resident_data(300).build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        assert_eq!(parse(&buf).unwrap().sizes(), Sizes::new(300, 0));
    }

    #[test]
    fn sparse_and_compressed_use_total_allocated() {
        let mut buf = RecordBuilder::new(30, 1)
            .packed_data(1 << 40, 1 << 40, 64 << 20, ATTR_FLAG_SPARSE, &[(16384, Some(500)), (1 << 28, None)])
            .build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let r = parse(&buf).unwrap();
        assert_eq!(r.sizes(), Sizes::new(1 << 40, 64 << 20));
        let runs = crate::runs::decode(&buf[r.data[0].runs.clone().unwrap()], 0).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1].lcn, None);
    }

    #[test]
    fn named_streams_add_allocation_but_not_logical() {
        let mut buf = RecordBuilder::new(30, 1)
            .nonresident_data(10_000, 12_288, &[(3, Some(77))])
            .named_nonresident_data("Zone.Identifier", 5_000, 8_192, &[(2, Some(90))])
            .build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        assert_eq!(parse(&buf).unwrap().sizes(), Sizes::new(10_000, 20_480));
    }

    #[test]
    fn non_first_extent_is_ignored_for_sizes() {
        let mut buf = RecordBuilder::new(31, 1).base(fid(30, 1)).extent_data(4096, &[(10, Some(5))]).build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let r = parse(&buf).unwrap();
        assert_eq!(r.base, Some(fid(30, 1)));
        assert_eq!(r.sizes(), Sizes::default());
    }

    #[test]
    fn attribute_list_points_to_extension_records() {
        let mut buf = RecordBuilder::new(30, 1)
            .name(fid(5, 5), "huge.vhdx", NS_WIN32)
            .attr_list(&[(ATTR_FILE_NAME, 0, fid(30, 1)), (ATTR_DATA, 0, fid(77, 2)), (ATTR_DATA, 9000, fid(78, 1))])
            .build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let r = parse(&buf).unwrap();
        assert_eq!(r.attr_list.len(), 3);
        assert_eq!(r.records_elsewhere(30), vec![fid(77, 2)]);
    }

    #[test]
    fn directory_and_free_flags() {
        let mut d = RecordBuilder::new(40, 2).dir().build();
        apply_fixup(&mut d, FixupMode::Strict).unwrap();
        let r = parse(&d).unwrap();
        assert!(r.is_dir && r.in_use);
        let mut f = RecordBuilder::new(41, 2).free().build();
        apply_fixup(&mut f, FixupMode::Strict).unwrap();
        assert!(!parse(&f).unwrap().in_use);
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse(&[0u8; 1024]), Err(ParseError::BadSignature));
        let mut buf = RecordBuilder::new(30, 1).resident_data(4).build();
        apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        // Corrupt the first attribute's length.
        let first = u16::from_le_bytes([buf[0x14], buf[0x15]]) as usize;
        buf[first + 4..first + 8].copy_from_slice(&3u32.to_le_bytes());
        assert!(matches!(parse(&buf), Err(ParseError::BadAttribute { .. })));
    }
}
