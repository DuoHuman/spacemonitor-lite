//! CLI commands built on `sm-host`: watch, info, journal, tail.

use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use anyhow::bail;
use anyhow::Result;
#[cfg(windows)]
use anyhow::{bail, Context};
use sm_host_core::{space, Monitor, Target};

use crate::{out, report};

pub fn watch(target: &Target, interval: u64, window: usize, rescan_secs: u64, exclude: Vec<PathBuf>) -> Result<()> {
    let start = Instant::now();
    tracing::info!(target = %target.label(), interval, window, rescan = rescan_secs, whole_volume = target.whole_volume(), "watch_start");
    let mut m = Monitor::open(target, exclude, rescan_secs, None)?;
    out!("{}: indexed {} nodes in {:.2?}", target.label(), m.engine.index.len(), start.elapsed());
    out!("{}", m.backend().stats_line());
    let mut next_report = m.now_ms() + interval * 1000;
    loop {
        m.step()?;
        let now = m.now_ms();
        if now >= next_report {
            let space_now = space::disk_space(target).ok();
            let used_info = m.used_window(window, space_now);
            report::watch_tick(&m.engine, target, window, used_info, space_now.map(|s| s.1));
            next_report = now + interval * 1000;
        }
        std::thread::sleep(Duration::from_millis(m.sleep_ms()));
    }
}

#[cfg(windows)]
pub fn info(target: &Target) -> Result<()> {
    use sm_core::fmt::bytes;
    let Target::Drive(c) = target else { bail!("info works on NTFS drives like D:") };
    let vol = sm_ntfs::win::Volume::open(*c)?;
    let b = &vol.boot;
    out!("{c}: NTFS  serial {:016X}", b.serial);
    out!(
        "  sector {} B  cluster {} B  record {} B  size {}",
        b.bytes_per_sector,
        b.bytes_per_cluster,
        b.record_size,
        bytes(b.volume_bytes())
    );
    let vd = vol.volume_data()?;
    out!("  $MFT valid {}  (~{} records)", bytes(vd.mft_valid_data_length), vd.mft_valid_data_length / vd.record_size.max(1) as u64);
    let (total, free) = sm_ntfs::win::disk_space(*c)?;
    tracing::info!(
        volume = %format!("{c}:"),
        sector = b.bytes_per_sector,
        cluster = b.bytes_per_cluster,
        record = b.record_size,
        size = b.volume_bytes(),
        mft_valid = vd.mft_valid_data_length,
        total,
        free,
        "volume"
    );
    match vol.query_journal() {
        Ok(j) => {
            out!("  USN journal id {:#x}  max {}  next usn {:#x}  first usn {:#x}", j.id, bytes(j.max_size), j.next_usn, j.first_usn);
            tracing::info!(
                id = j.id,
                first_usn = j.first_usn,
                next_usn = j.next_usn,
                max_size = j.max_size,
                delta = j.allocation_delta,
                "journal"
            );
        }
        Err(e) => {
            out!("  USN journal: {e}");
            tracing::warn!(error = %e, "journal_missing");
        }
    }
    out!("  used {}  free {}", bytes(total - free), bytes(free));
    Ok(())
}

#[cfg(not(windows))]
pub fn info(_: &Target) -> Result<()> {
    bail!("info works on NTFS drives (Windows)")
}

#[cfg(windows)]
pub fn journal(target: &Target, ensure_mb: Option<u64>) -> Result<()> {
    use sm_core::fmt::bytes;
    let Target::Drive(c) = target else { bail!("journal works on NTFS drives like D:") };
    let vol = sm_ntfs::win::Volume::open(*c)?;
    let current = vol.query_journal().ok();
    match current {
        Some(j) => {
            out!("{c}: journal id {:#x}, max {}, allocation delta {}", j.id, bytes(j.max_size), bytes(j.allocation_delta));
            tracing::info!(
                id = j.id,
                first_usn = j.first_usn,
                next_usn = j.next_usn,
                max_size = j.max_size,
                delta = j.allocation_delta,
                "journal"
            );
        }
        None => {
            out!("{c}: no active journal");
            tracing::warn!("journal_missing");
        }
    }
    let Some(mb) = ensure_mb else { return Ok(()) };
    let want = mb << 20;
    if current.is_some_and(|j| j.max_size >= want) {
        out!("already at least {mb} MB, nothing to do");
        tracing::info!(want, "journal_unchanged");
        return Ok(());
    }
    let (_, free) = sm_ntfs::win::disk_space(*c)?;
    if free < want.saturating_mul(2) {
        bail!("refusing: {c}: has {} free, a {mb} MB journal needs at least twice that free", bytes(free));
    }
    let rw = sm_ntfs::win::Volume::open_rw(*c)?;
    let delta = (want / 16).max(1 << 20);
    tracing::warn!(volume = %format!("{c}:"), old_max = current.map_or(0, |j| j.max_size), new_max = want, delta, "journal_resize");
    rw.create_journal(want, delta).context("FSCTL_CREATE_USN_JOURNAL")?;
    let j = rw.query_journal()?;
    out!("{c}: journal resized: max {}, id {:#x}", bytes(j.max_size), j.id);
    tracing::info!(id = j.id, max_size = j.max_size, delta = j.allocation_delta, "journal_resized");
    Ok(())
}

#[cfg(not(windows))]
pub fn journal(_: &Target, _: Option<u64>) -> Result<()> {
    bail!("journal works on NTFS drives (Windows)")
}

#[cfg(windows)]
pub fn tail(target: &Target, no_paths: bool) -> Result<()> {
    use sm_core::{Engine, EngineConfig};
    use sm_host_core::{Backend, Source};
    use sm_ntfs::resolve::NtfsResolver;
    use sm_ntfs::usn::{reason, translate};
    use sm_ntfs::win::{poll_journal, JournalTail, LiveRecords, Poll, Volume};
    let Target::Drive(c) = target else { bail!("tail works on NTFS drives like D:") };
    let (vol, mut tail, mut engine) = if no_paths {
        let vol = Volume::open(*c)?;
        let j = vol.query_journal()?;
        (vol, JournalTail::new(j.id, j.next_usn), None)
    } else {
        let mut b = Backend::open(target, Vec::new())?;
        let ix = b.take_index();
        let Source::Ntfs { vol, tail, .. } = b.source else { unreachable!() };
        (vol, tail, Some(Engine::new(ix, EngineConfig::default(), 0)))
    };
    // Skip what happened during bootstrap; tail starts now.
    let j = vol.query_journal()?;
    tail.next_usn = j.next_usn;
    let start = Instant::now();
    eprintln!("{c}: tailing USN journal {:#x} (Ctrl+C to stop)", j.id);
    tracing::info!(id = j.id, next_usn = j.next_usn, paths = !no_paths, "tail_start");
    let mut total = 0u64;
    loop {
        match poll_journal(&mut tail, &vol)? {
            Poll::Lost(r) => bail!("journal lost: {r}"),
            Poll::Records(recs) => {
                for r in &recs {
                    let where_ = match &engine {
                        Some(e) if e.index.get(r.parent).is_some() => {
                            format!("{}\\{}", report::path(&e.index, target, r.parent).trim_end_matches('\\'), r.name)
                        }
                        _ => format!("<{}>\\{}", r.parent.key, r.name),
                    };
                    out!("{:>12x} {:<40} {}", r.usn, reason::describe(r.reason), where_);
                    if let Some(e) = engine.as_mut() {
                        let mut ch = Vec::new();
                        translate(r, &mut ch);
                        e.apply(ch, start.elapsed().as_millis() as u64);
                    }
                }
                total += recs.len() as u64;
                if !recs.is_empty() {
                    tracing::debug!(records = recs.len(), total, next_usn = tail.next_usn, "poll");
                }
                if let Some(e) = engine.as_mut() {
                    e.resolve_due(&mut NtfsResolver(LiveRecords(&vol)), start.elapsed().as_millis() as u64);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(not(windows))]
pub fn tail(_: &Target, _: bool) -> Result<()> {
    bail!("tail works on NTFS drives (Windows); the FSEvents tail for macOS is planned")
}
