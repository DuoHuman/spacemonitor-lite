//! Free space and process memory, per platform.

use std::io;

use crate::target::Target;

/// (total, free) bytes of the volume holding `target`.
pub fn disk_space(target: &Target) -> io::Result<(u64, u64)> {
    imp::disk_space(target)
}

pub fn process_rss() -> Option<u64> {
    imp::process_rss()
}

/// Whether the process runs with administrator (Windows) or root (Unix) rights.
pub fn is_elevated() -> Option<bool> {
    imp::is_elevated()
}

#[cfg(windows)]
mod imp {
    use super::*;

    pub fn disk_space(target: &Target) -> io::Result<(u64, u64)> {
        match target {
            Target::Drive(c) => sm_ntfs::win::disk_space(*c),
            Target::Path(p) => {
                use std::os::windows::ffi::OsStrExt;
                use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
                let w: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
                if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut a, &mut t, &mut f) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok((t, f))
            }
        }
    }

    pub fn process_rss() -> Option<u64> {
        sm_ntfs::win::process_rss()
    }

    pub fn is_elevated() -> Option<bool> {
        use std::ffi::c_void;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token: HANDLE = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                &mut e as *mut _ as *mut c_void,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        unsafe { CloseHandle(token) };
        (ok != 0).then_some(e.TokenIsElevated != 0)
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    pub fn disk_space(target: &Target) -> io::Result<(u64, u64)> {
        let Target::Path(p) = target else { return Err(io::Error::other("drive letters are Windows-only")) };
        let c = CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other)?;
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let frsize = s.f_frsize as u64;
        Ok((s.f_blocks as u64 * frsize, s.f_bavail as u64 * frsize))
    }

    pub fn process_rss() -> Option<u64> {
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } != 0 {
            return None;
        }
        // Peak RSS: bytes on macOS, kilobytes on Linux.
        let v = u.ru_maxrss as u64;
        Some(if cfg!(target_os = "macos") { v } else { v * 1024 })
    }

    pub fn is_elevated() -> Option<bool> {
        Some(unsafe { libc::geteuid() } == 0)
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    pub fn disk_space(_: &Target) -> io::Result<(u64, u64)> {
        Err(io::Error::other("unsupported platform"))
    }

    pub fn process_rss() -> Option<u64> {
        None
    }

    pub fn is_elevated() -> Option<bool> {
        None
    }
}

/// The system's own swap and hibernation files in the root of a drive (`C:\`): page file,
/// swap file, hibernation file, with their sizes. Read from the directory listing, so files
/// the system holds open are seen too. Empty where there are none (macOS keeps swap elsewhere).
pub fn swap_files(root: &std::path::Path) -> Vec<(std::path::PathBuf, u64)> {
    const NAMES: [&str; 3] = ["pagefile.sys", "swapfile.sys", "hiberfil.sys"];
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    rd.flatten()
        .filter(|e| NAMES.iter().any(|n| e.file_name().to_string_lossy().eq_ignore_ascii_case(n)))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.len())))
        .collect()
}

#[cfg(all(test, windows))]
mod swap_tests {
    /// Machine-dependent: run by hand (`cargo test -p sm-host swap_files_on_c -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn swap_files_on_c() {
        let f = super::swap_files(std::path::Path::new("C:\\"));
        println!("{f:?}");
        assert!(f.iter().any(|(p, n)| p.to_string_lossy().to_lowercase().ends_with("pagefile.sys") && *n > 0));
    }
}
