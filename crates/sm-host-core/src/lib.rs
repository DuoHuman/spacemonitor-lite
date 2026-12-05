//! Host layer of the SpaceMonitor engine: targets, backends (NTFS or a directory walk),
//! the live monitor, index snapshots, logging, disk space, duplicates.

pub mod backend;
pub mod dupes;
pub mod gpu;
pub mod i18n;
pub mod journal;
pub mod logging;
pub mod monitor;
pub mod procio;
pub mod snapshot;
pub mod space;
pub mod sysload;
pub mod target;

pub use backend::{Backend, Progress, Source};
pub use monitor::{Monitor, MonitorEvent};
pub use target::Target;

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
