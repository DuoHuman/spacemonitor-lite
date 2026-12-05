//! The USN journal of an NTFS volume, for a self-test of a lost journal (manual check
//! M0.5 in the NTFS backend spec). Changes system state: only on an explicit user request, with administrator rights.

use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Journal {
    pub id: u64,
    pub max_size: u64,
    pub allocation_delta: u64,
}

#[cfg(windows)]
pub fn query(letter: char) -> Result<Journal> {
    let j = sm_ntfs::win::Volume::open(letter)?.query_journal()?;
    Ok(Journal { id: j.id, max_size: j.max_size, allocation_delta: j.allocation_delta })
}

/// Deletes the journal (waiting until Windows finished) and creates it again with the same
/// maximum size and allocation delta. Returns the new journal.
#[cfg(windows)]
pub fn recreate(letter: char, old: &Journal) -> Result<Journal> {
    use anyhow::Context;
    let rw = sm_ntfs::win::Volume::open_rw(letter)?;
    tracing::warn!(volume = %format!("{letter}:"), id = old.id, max_size = old.max_size, "selftest_journal_delete");
    let deleted = rw.delete_journal(old.id).context("FSCTL_DELETE_USN_JOURNAL");
    // Recreate even if the delete reported an error: the volume must not stay without one.
    rw.create_journal(old.max_size, old.allocation_delta).context("FSCTL_CREATE_USN_JOURNAL")?;
    deleted?;
    let j = rw.query_journal()?;
    tracing::info!(id = j.id, max_size = j.max_size, "selftest_journal_recreated");
    Ok(Journal { id: j.id, max_size: j.max_size, allocation_delta: j.allocation_delta })
}

#[cfg(not(windows))]
pub fn query(_letter: char) -> Result<Journal> {
    anyhow::bail!("the USN journal exists on NTFS (Windows) only")
}

#[cfg(not(windows))]
pub fn recreate(_letter: char, _old: &Journal) -> Result<Journal> {
    anyhow::bail!("the USN journal exists on NTFS (Windows) only")
}
