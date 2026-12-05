//! Bounds-checked little-endian readers.

use crate::error::ParseError;

pub(crate) fn slice<'a>(b: &'a [u8], off: usize, len: usize, what: &'static str) -> Result<&'a [u8], ParseError> {
    off.checked_add(len).and_then(|end| b.get(off..end)).ok_or(ParseError::Truncated { what, offset: off })
}

pub(crate) fn u8_at(b: &[u8], off: usize, what: &'static str) -> Result<u8, ParseError> {
    Ok(slice(b, off, 1, what)?[0])
}

pub(crate) fn u16_at(b: &[u8], off: usize, what: &'static str) -> Result<u16, ParseError> {
    Ok(u16::from_le_bytes(slice(b, off, 2, what)?.try_into().expect("2 bytes")))
}

pub(crate) fn u32_at(b: &[u8], off: usize, what: &'static str) -> Result<u32, ParseError> {
    Ok(u32::from_le_bytes(slice(b, off, 4, what)?.try_into().expect("4 bytes")))
}

pub(crate) fn u64_at(b: &[u8], off: usize, what: &'static str) -> Result<u64, ParseError> {
    Ok(u64::from_le_bytes(slice(b, off, 8, what)?.try_into().expect("8 bytes")))
}

pub(crate) fn i64_at(b: &[u8], off: usize, what: &'static str) -> Result<i64, ParseError> {
    Ok(u64_at(b, off, what)? as i64)
}

/// Decodes `chars` UTF-16LE code units starting at `off`. Invalid surrogates become U+FFFD.
pub(crate) fn utf16_at(b: &[u8], off: usize, chars: usize, what: &'static str) -> Result<String, ParseError> {
    let raw = slice(b, off, chars * 2, what)?;
    let units = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    Ok(char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect())
}
