//! Tailing the USN journal over an abstract `FSCTL_READ_USN_JOURNAL`.

use std::io;

use anyhow::Context;

use crate::usn::{self, UsnRecord};

pub const ERROR_JOURNAL_DELETE_IN_PROGRESS: i32 = 1178;
pub const ERROR_JOURNAL_NOT_ACTIVE: i32 = 1179;
pub const ERROR_JOURNAL_ENTRY_DELETED: i32 = 1181;

/// True for errors meaning the journal no longer covers our position: full rescan needed.
pub fn is_journal_lost(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(ERROR_JOURNAL_ENTRY_DELETED | ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS))
}

/// One non-blocking read: `(journal_id, start_usn, buffer) -> bytes written`.
pub type ReadJournal<'a> = dyn FnMut(u64, i64, &mut [u8]) -> io::Result<usize> + 'a;

/// Result of one poll.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Records(Vec<UsnRecord>),
    /// The journal no longer covers our position (wrapped, deleted, recreated).
    Lost(String),
}

/// Position in one volume's journal.
pub struct JournalTail {
    pub journal_id: u64,
    pub next_usn: i64,
    buf: Vec<u8>,
}

impl JournalTail {
    pub fn new(journal_id: u64, next_usn: i64) -> Self {
        Self::with_buffer(journal_id, next_usn, 1 << 20)
    }

    pub fn with_buffer(journal_id: u64, next_usn: i64, size: usize) -> Self {
        Self { journal_id, next_usn, buf: vec![0u8; size.max(64)] }
    }

    /// Reads everything available now, issuing reads until the journal returns no records.
    pub fn poll(&mut self, read: &mut ReadJournal<'_>) -> anyhow::Result<Poll> {
        let mut all = Vec::new();
        loop {
            let n = match read(self.journal_id, self.next_usn, &mut self.buf) {
                Ok(n) => n,
                Err(e) if is_journal_lost(&e) => {
                    tracing::warn!(journal_id = self.journal_id, start_usn = self.next_usn, error = %e, "journal_lost");
                    return Ok(Poll::Lost(format!("journal read failed: {e}")));
                }
                Err(e) => return Err(e).context("FSCTL_READ_USN_JOURNAL"),
            };
            if n < 8 {
                break;
            }
            let (next, recs) = usn::parse_read_buffer(&self.buf[..n])?;
            let done = recs.is_empty() || next == self.next_usn;
            all.extend(recs);
            self.next_usn = next;
            if done {
                break;
            }
        }
        Ok(Poll::Records(all))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::read_buffer;
    use sm_core::FileId;

    fn rec(usn: i64) -> UsnRecord {
        UsnRecord {
            major: 2,
            frn: FileId::new(40 + usn as u64, 1),
            parent: FileId::new(5, 5),
            usn,
            timestamp: 0,
            reason: crate::usn::reason::CLOSE,
            attributes: 0x20,
            name: format!("f{usn}"),
        }
    }

    /// A fake journal: records at USN 100, 200, ...; each read returns at most `per_read`
    /// records starting at the first USN >= start.
    fn fake(all: Vec<UsnRecord>, per_read: usize, id: u64) -> impl FnMut(u64, i64, &mut [u8]) -> io::Result<usize> {
        move |jid, start, buf| {
            if jid != id {
                return Err(io::Error::from_raw_os_error(ERROR_JOURNAL_NOT_ACTIVE));
            }
            if start < all.first().map_or(0, |r| r.usn) {
                return Err(io::Error::from_raw_os_error(ERROR_JOURNAL_ENTRY_DELETED));
            }
            let batch: Vec<UsnRecord> = all.iter().filter(|r| r.usn >= start).take(per_read).cloned().collect();
            let next = batch.last().map_or(start, |r| r.usn + 100);
            let b = read_buffer(next, &batch);
            buf[..b.len()].copy_from_slice(&b);
            Ok(b.len())
        }
    }

    #[test]
    fn drains_in_several_reads_and_advances() {
        let all: Vec<_> = (1..=7).map(|i| rec(i * 100)).collect();
        let mut read = fake(all.clone(), 3, 9);
        let mut t = JournalTail::new(9, 100);
        assert_eq!(t.poll(&mut read).unwrap(), Poll::Records(all));
        assert_eq!(t.next_usn, 800);
        assert_eq!(t.poll(&mut read).unwrap(), Poll::Records(vec![]), "nothing new");
        assert_eq!(t.next_usn, 800);
    }

    #[test]
    fn wrapped_journal_is_lost() {
        let mut read = fake((5..=7).map(|i| rec(i * 100)).collect(), 3, 9);
        let mut t = JournalTail::new(9, 100);
        assert!(matches!(t.poll(&mut read).unwrap(), Poll::Lost(_)));
    }

    #[test]
    fn recreated_journal_is_lost() {
        let mut read = fake(vec![rec(100)], 3, 10);
        let mut t = JournalTail::new(9, 100);
        assert!(matches!(t.poll(&mut read).unwrap(), Poll::Lost(_)));
    }

    #[test]
    fn other_errors_propagate() {
        let mut read = |_: u64, _: i64, _: &mut [u8]| -> io::Result<usize> { Err(io::Error::from_raw_os_error(5)) };
        assert!(JournalTail::new(1, 0).poll(&mut read).is_err());
    }
}
