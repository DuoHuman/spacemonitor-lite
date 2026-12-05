//! Platform-neutral core of SpaceMonitor.
//!
//! Backends (NTFS MFT/USN on Windows, a portable directory walker, later FSEvents on macOS)
//! translate whatever their OS reports into a stream of [`Change`]s. The [`Engine`] applies
//! them to an in-memory [`Index`] of the file tree, keeps per-directory subtree sizes up to
//! date incrementally and accounts every size delta into per-minute buckets, from which it
//! answers "what grew, where, and by how much".
//!
//! Nothing in this crate touches the operating system.

pub mod dupes;
pub mod engine;
pub mod fmt;
pub mod index;
pub mod model;
pub mod search;

#[cfg(feature = "testkit")]
pub mod sim;

pub use engine::{Culprit, Engine, EngineConfig, ResolveStats, Window};
pub use index::{DeltaSink, Index, KeyMode, NodeInfo, NullSink};
pub use model::{Change, Entry, FileId, Resolved, Resolver, Sizes, Touched};
