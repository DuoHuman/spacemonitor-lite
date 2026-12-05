//! USN change journal records and their translation into [`Change`]s.
//!
//! `FSCTL_READ_USN_JOURNAL` returns an 8-byte "next USN" followed by packed USN_RECORD_V2
//! or V3 structures. Reason bits accumulate per open handle: a writer that keeps a file
//! open produces one record per *new* reason bit, then a final record with `CLOSE`.
//! Records carry no sizes; translation marks files dirty and the engine re-reads them.

use sm_core::{Change, FileId};

use crate::error::ParseError;
use crate::le::{i64_at, u16_at, u32_at, u64_at, utf16_at};

pub mod reason {
    pub const DATA_OVERWRITE: u32 = 0x0000_0001;
    pub const DATA_EXTEND: u32 = 0x0000_0002;
    pub const DATA_TRUNCATION: u32 = 0x0000_0004;
    pub const NAMED_DATA_OVERWRITE: u32 = 0x0000_0010;
    pub const NAMED_DATA_EXTEND: u32 = 0x0000_0020;
    pub const NAMED_DATA_TRUNCATION: u32 = 0x0000_0040;
    pub const FILE_CREATE: u32 = 0x0000_0100;
    pub const FILE_DELETE: u32 = 0x0000_0200;
    pub const EA_CHANGE: u32 = 0x0000_0400;
    pub const SECURITY_CHANGE: u32 = 0x0000_0800;
    pub const RENAME_OLD_NAME: u32 = 0x0000_1000;
    pub const RENAME_NEW_NAME: u32 = 0x0000_2000;
    pub const INDEXABLE_CHANGE: u32 = 0x0000_4000;
    pub const BASIC_INFO_CHANGE: u32 = 0x0000_8000;
    pub const HARD_LINK_CHANGE: u32 = 0x0001_0000;
    pub const COMPRESSION_CHANGE: u32 = 0x0002_0000;
    pub const ENCRYPTION_CHANGE: u32 = 0x0004_0000;
    pub const OBJECT_ID_CHANGE: u32 = 0x0008_0000;
    pub const REPARSE_POINT_CHANGE: u32 = 0x0010_0000;
    pub const STREAM_CHANGE: u32 = 0x0020_0000;
    pub const TRANSACTED_CHANGE: u32 = 0x0040_0000;
    pub const INTEGRITY_CHANGE: u32 = 0x0080_0000;
    pub const CLOSE: u32 = 0x8000_0000;

    /// Reasons after which a file's size must be re-read.
    pub const SIZE_AFFECTING: u32 = DATA_OVERWRITE
        | DATA_EXTEND
        | DATA_TRUNCATION
        | NAMED_DATA_OVERWRITE
        | NAMED_DATA_EXTEND
        | NAMED_DATA_TRUNCATION
        | FILE_CREATE
        | HARD_LINK_CHANGE
        | COMPRESSION_CHANGE
        | ENCRYPTION_CHANGE
        | REPARSE_POINT_CHANGE
        | STREAM_CHANGE;

    const NAMES: [(u32, &str); 23] = [
        (DATA_OVERWRITE, "DATA_OVERWRITE"),
        (DATA_EXTEND, "DATA_EXTEND"),
        (DATA_TRUNCATION, "DATA_TRUNCATION"),
        (NAMED_DATA_OVERWRITE, "NAMED_DATA_OVERWRITE"),
        (NAMED_DATA_EXTEND, "NAMED_DATA_EXTEND"),
        (NAMED_DATA_TRUNCATION, "NAMED_DATA_TRUNCATION"),
        (FILE_CREATE, "FILE_CREATE"),
        (FILE_DELETE, "FILE_DELETE"),
        (EA_CHANGE, "EA_CHANGE"),
        (SECURITY_CHANGE, "SECURITY_CHANGE"),
        (RENAME_OLD_NAME, "RENAME_OLD_NAME"),
        (RENAME_NEW_NAME, "RENAME_NEW_NAME"),
        (INDEXABLE_CHANGE, "INDEXABLE_CHANGE"),
        (BASIC_INFO_CHANGE, "BASIC_INFO_CHANGE"),
        (HARD_LINK_CHANGE, "HARD_LINK_CHANGE"),
        (COMPRESSION_CHANGE, "COMPRESSION_CHANGE"),
        (ENCRYPTION_CHANGE, "ENCRYPTION_CHANGE"),
        (OBJECT_ID_CHANGE, "OBJECT_ID_CHANGE"),
        (REPARSE_POINT_CHANGE, "REPARSE_POINT_CHANGE"),
        (STREAM_CHANGE, "STREAM_CHANGE"),
        (TRANSACTED_CHANGE, "TRANSACTED_CHANGE"),
        (INTEGRITY_CHANGE, "INTEGRITY_CHANGE"),
        (CLOSE, "CLOSE"),
    ];

    /// `"DATA_EXTEND|CLOSE"`.
    pub fn describe(r: u32) -> String {
        let mut parts: Vec<String> = NAMES.iter().filter(|(b, _)| r & b != 0).map(|(_, n)| n.to_string()).collect();
        let known = NAMES.iter().fold(0, |a, (b, _)| a | b);
        if r & !known != 0 {
            parts.push(format!("{:#x}", r & !known));
        }
        parts.join("|")
    }
}

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsnRecord {
    pub major: u16,
    pub frn: FileId,
    pub parent: FileId,
    pub usn: i64,
    /// FILETIME: 100 ns intervals since 1601-01-01 UTC.
    pub timestamp: i64,
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

impl UsnRecord {
    pub fn is_dir(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }
}

/// 128-bit file ids (V3) carry the NTFS 64-bit reference in the low half.
fn ref_from_128(b: &[u8], off: usize, what: &'static str) -> Result<FileId, ParseError> {
    Ok(FileId::from_ntfs_ref(u64_at(b, off, what)?))
}

/// Decodes one record at the start of `b`. Returns the record and its length.
pub fn parse_record(b: &[u8]) -> Result<(UsnRecord, usize), ParseError> {
    let len = u32_at(b, 0, "USN record length")? as usize;
    if len < 0x3C || len > b.len() {
        return Err(ParseError::BadUsnRecord { offset: 0 });
    }
    let b = &b[..len];
    let major = u16_at(b, 4, "USN major version")?;
    let (frn, parent, base) = match major {
        2 => (FileId::from_ntfs_ref(u64_at(b, 8, "FRN")?), FileId::from_ntfs_ref(u64_at(b, 16, "parent FRN")?), 24),
        3 => (ref_from_128(b, 8, "FRN")?, ref_from_128(b, 24, "parent FRN")?, 40),
        _ => return Err(ParseError::Unsupported("USN record version")),
    };
    let name_len = u16_at(b, base + 32, "name length")? as usize;
    let name_off = u16_at(b, base + 34, "name offset")? as usize;
    if name_len % 2 != 0 || name_off + name_len > len {
        return Err(ParseError::BadUsnRecord { offset: 0 });
    }
    let rec = UsnRecord {
        major,
        frn,
        parent,
        usn: i64_at(b, base, "USN")?,
        timestamp: i64_at(b, base + 8, "timestamp")?,
        reason: u32_at(b, base + 16, "reason")?,
        attributes: u32_at(b, base + 28, "attributes")?,
        name: utf16_at(b, name_off, name_len / 2, "file name")?,
    };
    Ok((rec, len))
}

/// Decodes an `FSCTL_READ_USN_JOURNAL` output buffer: next USN + records.
pub fn parse_read_buffer(b: &[u8]) -> Result<(i64, Vec<UsnRecord>), ParseError> {
    let next = i64_at(b, 0, "next USN")?;
    let mut out = Vec::new();
    let mut off = 8;
    while off < b.len() {
        let (r, len) = parse_record(&b[off..]).map_err(|e| match e {
            ParseError::BadUsnRecord { .. } => ParseError::BadUsnRecord { offset: off },
            e => e,
        })?;
        out.push(r);
        off += len;
    }
    Ok((next, out))
}

/// Translates one journal record into engine changes.
///
/// * `FILE_DELETE` removes the object (deleting the last link).
/// * `RENAME_OLD_NAME` records describe the old location and are skipped; the paired
///   `RENAME_NEW_NAME` record carries everything needed, so pairs may straddle reads.
/// * Every other record asserts "the object exists here" (non-authoritative, because the
///   name may be a secondary hard link) and, if a size-affecting reason is set on a file,
///   marks it dirty; `CLOSE` tells the engine the size is final.
pub fn translate(r: &UsnRecord, out: &mut Vec<Change>) {
    use reason::*;
    if r.reason & FILE_DELETE != 0 {
        out.push(Change::Remove { id: r.frn });
        return;
    }
    if r.reason & RENAME_OLD_NAME != 0 && r.reason & RENAME_NEW_NAME == 0 {
        return;
    }
    let is_dir = r.is_dir();
    out.push(Change::Upsert { id: r.frn, parent: r.parent, name: r.name.clone(), is_dir, sizes: None, authoritative: false });
    if !is_dir && r.reason & SIZE_AFFECTING != 0 {
        out.push(Change::Dirty { id: r.frn, closed: r.reason & CLOSE != 0 });
    }
}

/// Converts a FILETIME to unix seconds.
pub fn filetime_to_unix(ft: i64) -> i64 {
    ft / 10_000_000 - 11_644_473_600
}

#[cfg(test)]
mod tests {
    use super::reason::*;
    use super::*;
    use crate::testkit::{encode_usn, read_buffer};

    fn rec(major: u16, reason: u32, name: &str) -> UsnRecord {
        UsnRecord {
            major,
            frn: FileId::new(0x1234, 7),
            parent: FileId::new(5, 5),
            usn: 0x4000,
            timestamp: 133_000_000_000_000_000,
            reason,
            attributes: 0x20,
            name: name.into(),
        }
    }

    #[test]
    fn v2_and_v3_roundtrip() {
        for major in [2, 3] {
            let r = rec(major, DATA_EXTEND | CLOSE, "Cargo.lock");
            let bytes = encode_usn(&r);
            assert_eq!(bytes.len() % 8, 0, "records are 8-byte aligned");
            let (back, len) = parse_record(&bytes).unwrap();
            assert_eq!(back, r);
            assert_eq!(len, bytes.len());
        }
    }

    #[test]
    fn unicode_names() {
        let r = rec(2, CLOSE, "отчёт 📦.txt");
        assert_eq!(parse_record(&encode_usn(&r)).unwrap().0.name, "отчёт 📦.txt");
    }

    #[test]
    fn read_buffer_with_mixed_versions() {
        let a = rec(2, FILE_CREATE, "a");
        let b = rec(3, FILE_CREATE | CLOSE, "b");
        let buf = read_buffer(0x9000, &[a.clone(), b.clone()]);
        let (next, recs) = parse_read_buffer(&buf).unwrap();
        assert_eq!(next, 0x9000);
        assert_eq!(recs, vec![a, b]);
        let (next, recs) = parse_read_buffer(&0x77i64.to_le_bytes()).unwrap();
        assert_eq!((next, recs.len()), (0x77, 0), "empty read");
    }

    #[test]
    fn rejects_bad_records() {
        let mut bytes = encode_usn(&rec(2, CLOSE, "x"));
        bytes[4] = 9;
        assert_eq!(parse_record(&bytes), Err(ParseError::Unsupported("USN record version")));
        let mut buf = read_buffer(1, &[rec(2, CLOSE, "x")]);
        buf[8..12].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(parse_read_buffer(&buf), Err(ParseError::BadUsnRecord { offset: 8 }));
    }

    #[test]
    fn describe_reasons() {
        assert_eq!(describe(DATA_EXTEND | CLOSE), "DATA_EXTEND|CLOSE");
        assert_eq!(describe(0x4000_0000), "0x40000000");
    }

    #[test]
    fn translate_create_write_close() {
        let mut out = Vec::new();
        translate(&rec(2, FILE_CREATE, "a"), &mut out);
        translate(&rec(2, FILE_CREATE | DATA_EXTEND | CLOSE, "a"), &mut out);
        let id = FileId::new(0x1234, 7);
        assert!(matches!(&out[0], Change::Upsert { authoritative: false, sizes: None, .. }));
        assert_eq!(out[1], Change::Dirty { id, closed: false });
        assert_eq!(out[3], Change::Dirty { id, closed: true });
    }

    #[test]
    fn translate_rename_pair_skips_old_name() {
        let mut out = Vec::new();
        translate(&rec(2, RENAME_OLD_NAME, "old"), &mut out);
        assert!(out.is_empty());
        translate(&rec(2, RENAME_NEW_NAME, "new"), &mut out);
        assert!(matches!(&out[..], [Change::Upsert { name, .. }] if name == "new"));
    }

    #[test]
    fn translate_delete_and_dirs() {
        let mut out = Vec::new();
        translate(&rec(2, FILE_DELETE | CLOSE, "gone"), &mut out);
        assert_eq!(out, vec![Change::Remove { id: FileId::new(0x1234, 7) }]);
        out.clear();
        let mut d = rec(2, FILE_CREATE | CLOSE, "dir");
        d.attributes = FILE_ATTRIBUTE_DIRECTORY;
        translate(&d, &mut out);
        assert_eq!(out.len(), 1, "directories are never dirty");
    }

    #[test]
    fn metadata_only_changes_do_not_resolve() {
        let mut out = Vec::new();
        translate(&rec(2, BASIC_INFO_CHANGE | SECURITY_CHANGE | CLOSE, "a"), &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn filetime_conversion() {
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), 0);
    }
}
