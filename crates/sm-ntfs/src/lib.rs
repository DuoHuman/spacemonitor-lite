//! NTFS backend.
//!
//! Pure parsing lives in platform-independent modules and is tested on synthetic data:
//!
//! * [`boot`]: boot sector geometry.
//! * [`record`]: MFT FILE records (update sequence fixup, `$FILE_NAME`, `$DATA`,
//!   `$ATTRIBUTE_LIST`).
//! * [`runs`]: non-resident data run lists.
//! * [`usn`]: USN_RECORD_V2/V3 decoding and translation into [`sm_core::Change`]s.
//! * [`bootstrap`]: builds an [`sm_core::Index`] from a full pass over `$MFT`.
//! * [`resolve`]: turns one (or a few) file records into an [`sm_core::Entry`].
//! * [`mft`]: locating and streaming `$MFT` over an abstract reader.
//! * [`tail`]: polling the USN journal over an abstract reader.
//!
//! [`win`] (Windows only) is the thin unsafe layer: raw volume reads, FSCTLs, journal.

pub mod boot;
pub mod bootstrap;
pub mod error;
mod le;
pub mod mft;
pub mod record;
pub mod resolve;
pub mod runs;
pub mod tail;
pub mod usn;

#[cfg(feature = "testkit")]
pub mod testkit;

#[cfg(windows)]
pub mod win;

pub use error::ParseError;

/// MFT record number of the root directory.
pub const ROOT_RECORD: u64 = 5;

/// MFT record number of `$BadClus`. Its `$Bad` stream is declared as long as the whole
/// volume (one sparse run covering every cluster), and the non-sparse "allocated size"
/// header field reports the full volume size. Counting it would double the volume total,
/// so its sizes are always zero.
pub const BADCLUS_RECORD: u64 = 8;

/// Sizes a record contributes to the tree, after metafile exceptions.
pub fn effective_sizes(record_no: u64, is_dir: bool, sizes: sm_core::Sizes) -> sm_core::Sizes {
    if is_dir || record_no == BADCLUS_RECORD {
        sm_core::Sizes::default()
    } else {
        sizes
    }
}
