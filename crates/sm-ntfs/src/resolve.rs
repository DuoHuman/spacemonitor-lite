//! Turns the live file record(s) of one file into an [`Entry`].
//!
//! The record source is abstract so the logic is testable without a volume: on Windows it
//! is `FSCTL_GET_NTFS_FILE_RECORD`, in tests a map of synthetic records.
//!
//! `FSCTL_GET_NTFS_FILE_RECORD` returns the *nearest in-use record at or below* the requested
//! number, so the returned number must be compared with the requested one: a mismatch means
//! the requested record is free, i.e. the file is gone.

use sm_core::{Entry, FileId, Resolved, Resolver, Sizes};

use crate::record::{self, sizes_of, FixupMode, Record};

/// Fetches a raw file record: `Ok(None)` if nothing at or below `record_no` is in use,
/// otherwise `(returned record number, record bytes)`.
pub trait RecordFetch {
    fn fetch(&mut self, record_no: u64) -> anyhow::Result<Option<(u64, Vec<u8>)>>;

    /// Fallback size source for files whose `$DATA` could not be read from records.
    fn sizes_by_id(&mut self, _id: FileId) -> anyhow::Result<Option<Sizes>> {
        Ok(None)
    }
}

/// Adapts a [`RecordFetch`] to the engine's [`Resolver`] trait.
pub struct NtfsResolver<F: RecordFetch>(pub F);

impl<F: RecordFetch> Resolver for NtfsResolver<F> {
    fn resolve(&mut self, id: FileId) -> anyhow::Result<Resolved> {
        match resolve(&mut self.0, id)? {
            Outcome::Done(r) => Ok(r),
            Outcome::NeedsSizes(mut e) => match self.0.sizes_by_id(id)? {
                Some(s) => {
                    e.sizes = s;
                    Ok(Resolved::Present(e))
                }
                None => anyhow::bail!("sizes of record {} unavailable", id.key),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done(Resolved),
    /// Names are known but `$DATA` lives in a non-resident attribute list or in an extension
    /// record that could not be read; sizes must come from another source
    /// (`GetFileInformationByHandleEx`).
    NeedsSizes(Entry),
}

fn load(fetch: &mut dyn RecordFetch, id: FileId) -> anyhow::Result<Option<Record>> {
    let Some((returned, mut buf)) = fetch.fetch(id.key)? else { return Ok(None) };
    if returned != id.key {
        return Ok(None);
    }
    if record::apply_fixup(&mut buf, FixupMode::Lenient).is_err() {
        // Read while NTFS was writing the record (a file being written): read it once more.
        let Some((returned, again)) = fetch.fetch(id.key)? else { return Ok(None) };
        if returned != id.key {
            return Ok(None);
        }
        buf = again;
        record::apply_fixup(&mut buf, FixupMode::Lenient)?;
    }
    let r = record::parse(&buf)?;
    Ok((r.in_use && r.seq == id.gen).then_some(r))
}

pub fn resolve(fetch: &mut dyn RecordFetch, id: FileId) -> anyhow::Result<Outcome> {
    let Some(base) = load(fetch, id)? else { return Ok(Outcome::Done(Resolved::Gone)) };
    if base.base.is_some() {
        // An extension record is not a file.
        return Ok(Outcome::Done(Resolved::Gone));
    }
    let mut names = base.names.clone();
    let mut data = base.data.clone();
    let mut complete = !base.attr_list_nonresident;
    for ext_id in base.records_elsewhere(id.key) {
        match load(fetch, ext_id)? {
            Some(ext) if ext.base.map(|b| b.key) == Some(id.key) => {
                names.extend(ext.names);
                data.extend(ext.data);
            }
            _ => complete = false,
        }
    }
    let Some(primary) = names.iter().min_by(|a, b| (a.parent.key, &a.name).cmp(&(b.parent.key, &b.name))) else {
        // In use but nameless: NTFS metadata internals. Treat as not part of the tree.
        return Ok(Outcome::Done(Resolved::Gone));
    };
    let sizes = crate::effective_sizes(id.key, base.is_dir, sizes_of(data.iter()));
    let entry =
        Entry { id, parent: primary.parent, name: primary.name.clone(), is_dir: base.is_dir, sizes, extra_links: (names.len() - 1) as u16 };
    Ok(if complete || base.is_dir { Outcome::Done(Resolved::Present(entry)) } else { Outcome::NeedsSizes(entry) })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::record::{ATTR_DATA, ATTR_FILE_NAME, NS_WIN32};
    use crate::testkit::RecordBuilder;

    /// Emulates FSCTL_GET_NTFS_FILE_RECORD: nearest in-use record at or below.
    #[derive(Default)]
    struct Fake(BTreeMap<u64, Vec<u8>>);
    impl RecordFetch for Fake {
        fn fetch(&mut self, no: u64) -> anyhow::Result<Option<(u64, Vec<u8>)>> {
            Ok(self.0.range(..=no).next_back().map(|(k, v)| (*k, v.clone())))
        }
    }

    fn fid(k: u64, g: u16) -> FileId {
        FileId::new(k, g)
    }

    #[test]
    fn present_file() {
        let mut f = Fake::default();
        f.0.insert(30, RecordBuilder::new(30, 4).name(fid(5, 5), "a", NS_WIN32).nonresident_data(100, 4096, &[(1, Some(9))]).build());
        let o = resolve(&mut f, fid(30, 4)).unwrap();
        let Outcome::Done(Resolved::Present(e)) = o else { panic!("{o:?}") };
        assert_eq!((e.parent, e.name.as_str(), e.sizes), (fid(5, 5), "a", Sizes::new(100, 4096)));
    }

    #[test]
    fn lower_record_returned_means_gone() {
        let mut f = Fake::default();
        f.0.insert(30, RecordBuilder::new(30, 4).name(fid(5, 5), "a", NS_WIN32).build());
        assert_eq!(resolve(&mut f, fid(35, 1)).unwrap(), Outcome::Done(Resolved::Gone));
    }

    #[test]
    fn sequence_mismatch_means_gone() {
        let mut f = Fake::default();
        f.0.insert(30, RecordBuilder::new(30, 5).name(fid(5, 5), "reused", NS_WIN32).build());
        assert_eq!(resolve(&mut f, fid(30, 4)).unwrap(), Outcome::Done(Resolved::Gone));
    }

    #[test]
    fn already_fixed_buffer_is_accepted() {
        let mut buf = RecordBuilder::new(30, 4).name(fid(5, 5), "a", NS_WIN32).build();
        record::apply_fixup(&mut buf, FixupMode::Strict).unwrap();
        let mut f = Fake::default();
        f.0.insert(30, buf);
        assert!(matches!(resolve(&mut f, fid(30, 4)).unwrap(), Outcome::Done(Resolved::Present(_))));
    }

    #[test]
    fn data_in_extension_record() {
        let mut f = Fake::default();
        f.0.insert(
            30,
            RecordBuilder::new(30, 4)
                .name(fid(5, 5), "big", NS_WIN32)
                .attr_list(&[(ATTR_FILE_NAME, 0, fid(30, 4)), (ATTR_DATA, 0, fid(31, 1))])
                .build(),
        );
        f.0.insert(31, RecordBuilder::new(31, 1).base(fid(30, 4)).nonresident_data(1 << 30, 1 << 30, &[(262_144, Some(77))]).build());
        let Outcome::Done(Resolved::Present(e)) = resolve(&mut f, fid(30, 4)).unwrap() else { panic!() };
        assert_eq!(e.sizes, Sizes::new(1 << 30, 1 << 30));
    }

    #[test]
    fn unreadable_extension_needs_fallback() {
        let mut f = Fake::default();
        f.0.insert(30, RecordBuilder::new(30, 4).name(fid(5, 5), "big", NS_WIN32).attr_list(&[(ATTR_DATA, 0, fid(31, 2))]).build());
        f.0.insert(31, RecordBuilder::new(31, 1).base(fid(30, 4)).build());
        assert!(matches!(resolve(&mut f, fid(30, 4)).unwrap(), Outcome::NeedsSizes(e) if e.name == "big"));
    }

    #[test]
    fn hard_links_reported() {
        let mut f = Fake::default();
        f.0.insert(30, RecordBuilder::new(30, 4).name(fid(40, 1), "b", NS_WIN32).name(fid(5, 5), "a", NS_WIN32).build());
        let Outcome::Done(Resolved::Present(e)) = resolve(&mut f, fid(30, 4)).unwrap() else { panic!() };
        assert_eq!((e.parent, e.extra_links), (fid(5, 5), 1));
    }

    /// Torn on the first read, whole on the second (the record was being written).
    struct TornOnce(Fake, bool);
    impl RecordFetch for TornOnce {
        fn fetch(&mut self, no: u64) -> anyhow::Result<Option<(u64, Vec<u8>)>> {
            let r = self.0.fetch(no)?;
            if std::mem::replace(&mut self.1, false) {
                return Ok(r.map(|(k, mut b)| {
                    b[510] ^= 1;
                    (k, b)
                }));
            }
            Ok(r)
        }
    }

    #[test]
    fn torn_read_is_read_again() {
        let mut f = Fake::default();
        f.0.insert(30, RecordBuilder::new(30, 4).name(fid(5, 5), "a", NS_WIN32).build());
        let mut t = TornOnce(f, true);
        assert!(matches!(resolve(&mut t, fid(30, 4)).unwrap(), Outcome::Done(Resolved::Present(_))));
    }

    #[test]
    fn torn_record_is_an_error() {
        let mut buf = RecordBuilder::new(30, 4).name(fid(5, 5), "a", NS_WIN32).build();
        buf[510] ^= 1; // only first sector mismatches
        let mut f = Fake::default();
        f.0.insert(30, buf);
        assert!(resolve(&mut f, fid(30, 4)).is_err());
    }
}
