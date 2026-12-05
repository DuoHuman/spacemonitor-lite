//! System load: memory commit against its limit, physical memory, total CPU.
//! No administrator rights needed.
//!
//! The commit limit is RAM plus the pagefile; with a system-managed pagefile it grows, so a
//! forecast says «at the current pagefile size».

/// One reading.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SysLoad {
    /// Committed memory of the whole system and its current limit, bytes.
    pub commit: u64,
    pub commit_limit: u64,
    pub phys_total: u64,
    pub phys_avail: u64,
    /// Total CPU busy over the last interval, 0..100 (None on the first reading).
    pub cpu_pct: Option<f32>,
    /// Open handles of the whole system and the kernel's memory pools: where leaked kernel
    /// objects (handles, GDI) end up — not in any process's commit.
    pub handles: u32,
    pub kernel_paged: u64,
    pub kernel_nonpaged: u64,
    pub processes: u32,
    pub threads: u32,
    /// macOS memory pressure: 1 normal, 2 warning, 4 critical (0 = not known / not macOS).
    pub pressure: u8,
}

impl SysLoad {
    pub fn commit_pct(&self) -> f32 {
        if self.commit_limit == 0 {
            0.0
        } else {
            self.commit as f32 * 100.0 / self.commit_limit as f32
        }
    }

    pub fn phys_used_pct(&self) -> f32 {
        if self.phys_total == 0 {
            0.0
        } else {
            (self.phys_total - self.phys_avail.min(self.phys_total)) as f32 * 100.0 / self.phys_total as f32
        }
    }
}

/// Reads the load; keeps the previous CPU times to turn them into a percentage.
#[derive(Default)]
pub struct Meter {
    prev: Option<(u64, u64)>,
}

impl Meter {
    pub fn read(&mut self) -> SysLoad {
        let mut s = imp::memory();
        if let Some((idle, total)) = imp::cpu_times() {
            if let Some((pi, pt)) = self.prev {
                let (di, dt) = (idle.saturating_sub(pi), total.saturating_sub(pt));
                if dt > 0 {
                    s.cpu_pct = Some(((dt - di.min(dt)) as f32 * 100.0 / dt as f32).clamp(0.0, 100.0));
                }
            }
            self.prev = Some((idle, total));
        }
        s
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    use super::SysLoad;

    pub fn memory() -> SysLoad {
        // SAFETY: plain struct out-parameter with its size set.
        unsafe {
            let mut p: PERFORMANCE_INFORMATION = std::mem::zeroed();
            p.cb = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
            if GetPerformanceInfo(&mut p, p.cb) == 0 {
                return SysLoad::default();
            }
            let page = p.PageSize as u64;
            SysLoad {
                commit: p.CommitTotal as u64 * page,
                commit_limit: p.CommitLimit as u64 * page,
                phys_total: p.PhysicalTotal as u64 * page,
                phys_avail: p.PhysicalAvailable as u64 * page,
                cpu_pct: None,
                handles: p.HandleCount,
                kernel_paged: p.KernelPaged as u64 * page,
                kernel_nonpaged: p.KernelNonpaged as u64 * page,
                processes: p.ProcessCount,
                threads: p.ThreadCount,
                pressure: 0,
            }
        }
    }

    /// (idle, kernel + user) in 100 ns; kernel time includes idle time.
    pub fn cpu_times() -> Option<(u64, u64)> {
        let ft = |f: &FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        // SAFETY: plain out-parameters.
        unsafe {
            let (mut i, mut k, mut u): (FILETIME, FILETIME, FILETIME) = (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed());
            (GetSystemTimes(&mut i, &mut k, &mut u) != 0).then(|| (ft(&i), ft(&k) + ft(&u)))
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::SysLoad;

    fn sysctl<T: Copy + Default>(name: &str) -> Option<T> {
        let c = std::ffi::CString::new(name).ok()?;
        let mut v = T::default();
        let mut len = std::mem::size_of::<T>();
        // SAFETY: `v` is a plain value of `len` bytes; no new value is set.
        let r = unsafe { libc::sysctlbyname(c.as_ptr(), &mut v as *mut T as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) };
        (r == 0 && len == std::mem::size_of::<T>()).then_some(v)
    }

    /// macOS has no commit charge: «committed» is memory in use plus swap used, its limit
    /// RAM plus swap; the pressure level is what the system itself acts on.
    pub fn memory() -> SysLoad {
        let total: u64 = sysctl("hw.memsize").unwrap_or(0);
        let page: u64 = sysctl::<libc::c_int>("hw.pagesize").map_or(16384, |p| p as u64);
        // SAFETY: vm_statistics64 out-parameter with its count in natural_t units.
        let vm = unsafe {
            let mut v: libc::vm_statistics64 = std::mem::zeroed();
            let mut n = (std::mem::size_of::<libc::vm_statistics64>() / std::mem::size_of::<libc::integer_t>()) as libc::mach_msg_type_number_t;
            #[allow(deprecated)]
            let host = libc::mach_host_self();
            (libc::host_statistics64(host, libc::HOST_VM_INFO64, &mut v as *mut _ as libc::host_info64_t, &mut n) == 0).then_some(v)
        };
        let avail = vm.map_or(0, |v| (v.free_count as u64 + v.inactive_count as u64 + v.speculative_count as u64 + v.purgeable_count as u64) * page).min(total);
        let swap: Option<libc::xsw_usage> = sysctl("vm.swapusage");
        let (swap_total, swap_used) = swap.map_or((0, 0), |s| (s.xsu_total, s.xsu_used));
        SysLoad {
            commit: total - avail + swap_used,
            commit_limit: total + swap_total,
            phys_total: total,
            phys_avail: avail,
            pressure: sysctl::<libc::c_int>("kern.memorystatus_vm_pressure_level").map_or(0, |l| l.clamp(0, 4) as u8),
            ..Default::default()
        }
    }

    /// (idle, total) in ticks of all CPUs.
    pub fn cpu_times() -> Option<(u64, u64)> {
        // SAFETY: host_cpu_load_info out-parameter with its count in natural_t units.
        unsafe {
            let mut v: libc::host_cpu_load_info = std::mem::zeroed();
            let mut n = (std::mem::size_of::<libc::host_cpu_load_info>() / std::mem::size_of::<libc::integer_t>()) as libc::mach_msg_type_number_t;
            #[allow(deprecated)]
            let host = libc::mach_host_self();
            if libc::host_statistics(host, libc::HOST_CPU_LOAD_INFO, &mut v as *mut _ as libc::host_info_t, &mut n) != 0 {
                return None;
            }
            let t = v.cpu_ticks.map(|x| x as u64);
            Some((t[libc::CPU_STATE_IDLE as usize], t.iter().sum()))
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::SysLoad;

    /// Linux: not read yet (MemAvailable and swap are the equivalents).
    pub fn memory() -> SysLoad {
        SysLoad::default()
    }

    pub fn cpu_times() -> Option<(u64, u64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn reads_the_system_load() {
        let mut m = Meter::default();
        let a = m.read();
        assert!(a.commit_limit > a.commit && a.commit > 0, "{a:?}");
        assert!(a.handles > 1000 && a.kernel_nonpaged > 0 && a.processes > 10 && a.threads > a.processes, "{a:?}");
        assert!(a.phys_total >= a.phys_avail && a.phys_avail > 0, "{a:?}");
        assert!(a.cpu_pct.is_none(), "no interval yet");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let b = m.read();
        assert!(b.cpu_pct.is_some_and(|c| (0.0..=100.0).contains(&c)), "{b:?}");
        assert!(b.commit_pct() > 0.0 && b.commit_pct() < 100.0);
    }

    #[test]
    fn percentages() {
        let s = SysLoad { commit: 45, commit_limit: 100, phys_total: 200, phys_avail: 50, ..Default::default() };
        assert_eq!(s.commit_pct(), 45.0);
        assert_eq!(s.phys_used_pct(), 75.0);
        assert_eq!(SysLoad::default().commit_pct(), 0.0);
    }
}
