//! What to monitor.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `D:` exactly: a whole NTFS volume through MFT + USN (Windows, elevated).
    Drive(char),
    /// Any directory, through the portable scan backend.
    Path(PathBuf),
}

impl Target {
    pub fn parse(s: &str) -> Result<Self> {
        let b = s.as_bytes();
        if cfg!(windows) && b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            return Ok(Target::Drive(b[0].to_ascii_uppercase() as char));
        }
        let p = std::path::absolute(Path::new(s)).with_context(|| format!("bad path {s}"))?;
        Ok(Target::Path(p))
    }

    /// True if the target covers a whole volume, so free space can be reconciled with it.
    pub fn whole_volume(&self) -> bool {
        match self {
            Target::Drive(_) => true,
            Target::Path(p) => p.parent().is_none() || is_mount_point(p),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Target::Drive(c) => format!("{c}:"),
            Target::Path(p) => p.display().to_string(),
        }
    }

    /// Prefix and separator used to render paths.
    pub fn path_style(&self) -> (String, char) {
        match self {
            Target::Drive(c) => (format!("{c}:"), '\\'),
            Target::Path(p) => (p.display().to_string(), std::path::MAIN_SEPARATOR),
        }
    }
}

/// A directory whose device differs from its parent's is a mount point
/// (e.g. `/System/Volumes/Data` on macOS).
#[cfg(unix)]
fn is_mount_point(p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(p), p.parent().map(std::fs::metadata)) {
        (Ok(a), Some(Ok(b))) => a.dev() != b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_mount_point(_: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        if cfg!(windows) {
            assert_eq!(Target::parse("d:").unwrap(), Target::Drive('D'));
            assert!(matches!(Target::parse("D:\\").unwrap(), Target::Path(_)), "trailing slash selects the scan backend");
        }
        assert!(matches!(Target::parse(".").unwrap(), Target::Path(p) if p.is_absolute()));
    }

    #[test]
    fn path_style() {
        assert_eq!(Target::Drive('E').path_style(), ("E:".to_string(), '\\'));
    }
}
