use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// A structure extends past the end of its buffer.
    Truncated {
        what: &'static str,
        offset: usize,
    },
    /// Missing "FILE" / "NTFS    " magic.
    BadSignature,
    /// The update sequence number at the end of a sector does not match (torn write).
    BadFixup {
        sector: usize,
    },
    /// An attribute header is inconsistent (zero length, overlapping the end, ...).
    BadAttribute {
        offset: usize,
    },
    /// A data run list is malformed.
    BadRun {
        offset: usize,
    },
    /// A USN record header is inconsistent.
    BadUsnRecord {
        offset: usize,
    },
    Unsupported(&'static str),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Truncated { what, offset } => write!(f, "truncated {what} at offset {offset:#x}"),
            ParseError::BadSignature => write!(f, "bad signature"),
            ParseError::BadFixup { sector } => write!(f, "update sequence mismatch in sector {sector}"),
            ParseError::BadAttribute { offset } => write!(f, "malformed attribute at offset {offset:#x}"),
            ParseError::BadRun { offset } => write!(f, "malformed data run at offset {offset:#x}"),
            ParseError::BadUsnRecord { offset } => write!(f, "malformed USN record at offset {offset:#x}"),
            ParseError::Unsupported(what) => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for ParseError {}
