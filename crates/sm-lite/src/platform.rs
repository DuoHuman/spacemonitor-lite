//! Small OS integrations: the drive list, elevation, opening and revealing a path.

use std::path::Path;

/// Fixed drives (`C:`, `D:`, …) on Windows; common roots elsewhere.
pub fn drives() -> Vec<String> {
    imp::drives()
}

pub fn is_elevated() -> bool {
    sm_host_core::space::is_elevated().unwrap_or(false)
}

/// Shows `path` selected in Explorer / Finder, or opens its parent folder.
pub fn reveal(path: &str) {
    let p = Path::new(path);
    let r = if cfg!(windows) {
        imp::explorer_select(path)
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg("-R").arg(p).spawn().map(|_| ())
    } else {
        std::process::Command::new("xdg-open").arg(p.parent().unwrap_or(p)).spawn().map(|_| ())
    };
    if let Err(e) = r {
        tracing::warn!(path, error = %e, "reveal_failed");
    }
}

/// Opens a file with its default program, or a folder in the file manager.
pub fn open(path: &str) {
    if let Err(e) = imp::open(path) {
        tracing::warn!(path, error = %e, "open_failed");
    }
}

/// The system's properties dialog of a file (Windows) or Finder's info window (macOS).
pub fn properties(path: &str) {
    if let Err(e) = imp::properties(path) {
        tracing::warn!(path, error = %e, "properties_failed");
    }
}

/// Starts this program again elevated (UAC prompt) with `args`. Windows only.
pub fn relaunch_elevated(args: &str) -> anyhow::Result<()> {
    imp::relaunch_elevated(args)
}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;

    pub fn drives() -> Vec<String> {
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
        const DRIVE_FIXED: u32 = 3;
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| (b'A' + i) as char)
            .filter(|c| {
                let root: Vec<u16> = format!("{c}:\\").encode_utf16().chain(Some(0)).collect();
                // SAFETY: NUL-terminated buffer that outlives the call.
                unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
            })
            .map(|c| format!("{c}:"))
            .collect()
    }

    pub fn explorer_select(path: &str) -> std::io::Result<()> {
        // Explorer parses its own command line; quote the path after `/select,`.
        std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn().map(|_| ())
    }

    fn shell_execute(verb: &str, file: &str, params: &str) -> std::io::Result<()> {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        let (v, f, a) = (wide(verb), wide(file), wide(params));
        // SAFETY: all strings are NUL-terminated and outlive the call.
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), v.as_ptr(), f.as_ptr(), a.as_ptr(), std::ptr::null(), SW_SHOWNORMAL) };
        // ShellExecute returns a value > 32 on success.
        if r as isize <= 32 {
            return Err(std::io::Error::other(format!("ShellExecute {verb} failed (code {})", r as isize)));
        }
        Ok(())
    }

    pub fn open(path: &str) -> std::io::Result<()> {
        shell_execute("open", path, "")
    }

    pub fn properties(path: &str) -> std::io::Result<()> {
        use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let p = path.to_string();
        // The sheet belongs to the shell; its thread is kept alive while the sheet is open.
        std::thread::spawn(move || {
            let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
            let (v, f) = (wide("properties"), wide(&p));
            // SAFETY: plain C struct; all-zero is valid, strings outlive the call.
            let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOASYNC | SEE_MASK_INVOKEIDLIST;
            info.lpVerb = v.as_ptr();
            info.lpFile = f.as_ptr();
            info.nShow = SW_SHOWNORMAL;
            // SAFETY: `info` is initialised as documented.
            if unsafe { ShellExecuteExW(&mut info) } == 0 {
                tracing::warn!(path = %p, "properties_failed");
            }
            std::thread::sleep(std::time::Duration::from_secs(600));
        });
        Ok(())
    }

    pub fn relaunch_elevated(args: &str) -> anyhow::Result<()> {
        let exe = std::env::current_exe()?;
        shell_execute("runas", &exe.display().to_string(), args).map_err(|e| anyhow::anyhow!("elevation was cancelled or failed: {e}"))
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn drives() -> Vec<String> {
        let mut v = vec![if cfg!(target_os = "macos") { "/System/Volumes/Data".to_string() } else { "/".to_string() }];
        if let Some(h) = std::env::var_os("HOME") {
            v.push(std::path::PathBuf::from(h).display().to_string());
        }
        v
    }

    pub fn explorer_select(_: &str) -> std::io::Result<()> {
        Ok(())
    }

    pub fn open(path: &str) -> std::io::Result<()> {
        let cmd = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(cmd).arg(path).spawn().map(|_| ())
    }

    pub fn properties(path: &str) -> std::io::Result<()> {
        if cfg!(target_os = "macos") {
            let script = format!("tell application \"Finder\" to open information window of (POSIX file \"{}\" as alias)", path.replace('"', "\\\""));
            std::process::Command::new("osascript").arg("-e").arg(script).spawn().map(|_| ())
        } else {
            Err(std::io::Error::other("no properties dialog on this platform"))
        }
    }

    pub fn relaunch_elevated(_: &str) -> anyhow::Result<()> {
        anyhow::bail!("run the app with sudo to read whole volumes")
    }
}
