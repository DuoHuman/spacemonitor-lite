//! GPU memory and load, without administrator rights.
//!
//! Windows: performance counters (PDH) `GPU Adapter Memory`, `GPU Process Memory` and
//! `GPU Engine` — the same source as Task Manager — and the adapter's name and video memory
//! size from the display class key in the registry (WMI's `AdapterRAM` is a 32-bit field and
//! says 4 GB for a 10 GB card). Elsewhere: nothing yet.
//!
//! A process's «dedicated usage» counts allocations resident in video memory for it; shared
//! resources (the compositor's surfaces) can appear in several processes, so per-process
//! numbers may add up to more than the adapter's.

use std::collections::HashMap;

/// One reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuLoad {
    /// The adapter with the most video memory (the discrete card when there is one).
    pub name: String,
    /// Its video memory (0 = unknown).
    pub vram_total: u64,
    /// Video memory in use on it.
    pub vram_used: u64,
    /// System memory used by the GPU (shared), all adapters.
    pub shared_used: u64,
    /// Busiest engine type (3D, copy, video…), percent; `None` on the first reading.
    pub util_pct: Option<f32>,
    /// Per process: (pid, dedicated video memory, busiest engine percent).
    pub procs: Vec<(u32, u64, f32)>,
}

/// `pid_26640_luid_0x00000000_0x0001cc55_phys_0_eng_0_engtype_3D` → (26640, Some("3D")).
pub fn parse_instance(name: &str) -> (Option<u32>, Option<&str>) {
    let pid = name.strip_prefix("pid_").and_then(|r| r.split('_').next()).and_then(|p| p.parse().ok());
    let eng = name.rsplit_once("engtype_").map(|(_, e)| e);
    (pid, eng)
}

/// Engine utilization instances → (overall, per pid): for each engine type the sum over its
/// engines, then the busiest type (Task Manager's way), capped at 100.
pub fn utilization(items: &[(String, f64)]) -> (f32, HashMap<u32, f32>) {
    let mut by_type: HashMap<&str, f64> = HashMap::new();
    let mut by_pid: HashMap<(u32, &str), f64> = HashMap::new();
    for (name, v) in items {
        let (pid, eng) = parse_instance(name);
        let eng = eng.unwrap_or("");
        *by_type.entry(eng).or_default() += v;
        if let Some(p) = pid {
            *by_pid.entry((p, eng)).or_default() += v;
        }
    }
    let overall = by_type.values().copied().fold(0.0, f64::max).min(100.0) as f32;
    let mut per: HashMap<u32, f32> = HashMap::new();
    for ((pid, _), v) in by_pid {
        let e = per.entry(pid).or_default();
        *e = e.max(v.min(100.0) as f32);
    }
    (overall, per)
}

#[cfg(windows)]
mod imp {
    use super::GpuLoad;
    use std::collections::HashMap;
    use windows_sys::Win32::System::Performance::*;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_ANY};

    /// `PDH_FMT_NOCAP100`: values over 100 % are not cut (sums of engines).
    const NOCAP100: u32 = 0x8000;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The registry's display adapters: (name, video memory), largest first.
    fn adapters() -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for i in 0..16 {
            let key = wide(&format!("SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{i:04}"));
            let get = |value: &str, buf: &mut [u8]| -> Option<usize> {
                let v = wide(value);
                let mut len = buf.len() as u32;
                // SAFETY: valid key/value strings and an output buffer of `len` bytes.
                let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), v.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
                (r == 0).then_some(len as usize)
            };
            let mut mem = [0u8; 8];
            let size = match get("HardwareInformation.qwMemorySize", &mut mem) {
                Some(8) => u64::from_le_bytes(mem),
                _ => continue,
            };
            let mut name = [0u8; 512];
            let desc = get("DriverDesc", &mut name).map(|n| {
                let w: Vec<u16> = name[..n].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
                String::from_utf16_lossy(&w)
            });
            out.push((desc.unwrap_or_default(), size));
        }
        out.sort_by(|a, b| b.1.cmp(&a.1));
        out
    }

    pub struct Meter {
        query: isize,
        ded: isize,
        shared: isize,
        proc_ded: isize,
        engine: isize,
        first: bool,
        adapter: Option<(String, u64)>,
    }

    // SAFETY: the PDH handles are used by one thread at a time (the sampling thread's).
    unsafe impl Send for Meter {}

    impl Meter {
        pub fn new() -> Option<Meter> {
            let mut q = 0isize;
            // SAFETY: out-parameter.
            if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut q) } != 0 {
                return None;
            }
            let add = |path: &str| -> isize {
                let p = wide(path);
                let mut c = 0isize;
                // SAFETY: valid query, path and out-parameter.
                if unsafe { PdhAddEnglishCounterW(q, p.as_ptr(), 0, &mut c) } == 0 {
                    c
                } else {
                    0
                }
            };
            let m = Meter {
                query: q,
                ded: add("\\GPU Adapter Memory(*)\\Dedicated Usage"),
                shared: add("\\GPU Adapter Memory(*)\\Shared Usage"),
                proc_ded: add("\\GPU Process Memory(*)\\Dedicated Usage"),
                engine: add("\\GPU Engine(*)\\Utilization Percentage"),
                first: true,
                adapter: adapters().into_iter().next(),
            };
            if m.ded == 0 && m.engine == 0 {
                return None;
            }
            Some(m)
        }

        /// All instances of a counter as (name, value).
        fn array(&self, c: isize) -> Vec<(String, f64)> {
            if c == 0 {
                return Vec::new();
            }
            let (mut size, mut count) = (0u32, 0u32);
            // SAFETY: sizing call with a null buffer.
            let r = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE | NOCAP100, &mut size, &mut count, std::ptr::null_mut()) };
            if r != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            // SAFETY: the buffer has `size` bytes, 8-aligned.
            if unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE | NOCAP100, &mut size, &mut count, items) } != 0 {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                // SAFETY: PDH wrote `count` items; names point into the same buffer.
                unsafe {
                    let it = &*items.add(i);
                    if it.FmtValue.CStatus != 0 {
                        continue;
                    }
                    let mut n = 0;
                    while *it.szName.add(n) != 0 {
                        n += 1;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, n));
                    out.push((name, it.FmtValue.Anonymous.doubleValue));
                }
            }
            out
        }

        pub fn read(&mut self) -> GpuLoad {
            // SAFETY: a valid query.
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return GpuLoad::default();
            }
            let mut g = GpuLoad::default();
            if let Some((n, t)) = &self.adapter {
                g.name = n.clone();
                g.vram_total = *t;
            }
            g.vram_used = self.array(self.ded).iter().map(|x| x.1 as u64).max().unwrap_or(0);
            g.shared_used = self.array(self.shared).iter().map(|x| x.1 as u64).sum();
            let mut per: HashMap<u32, (u64, f32)> = HashMap::new();
            for (name, v) in self.array(self.proc_ded) {
                if let (Some(pid), _) = super::parse_instance(&name) {
                    per.entry(pid).or_default().0 += v as u64;
                }
            }
            // A rate counter: the first collection has no interval yet.
            if !self.first {
                let (overall, by_pid) = super::utilization(&self.array(self.engine));
                g.util_pct = Some(overall);
                for (pid, u) in by_pid {
                    per.entry(pid).or_default().1 = u;
                }
            }
            self.first = false;
            g.procs = per.into_iter().filter(|(_, (m, u))| *m > 0 || *u > 0.0).map(|(p, (m, u))| (p, m, u)).collect();
            g.procs.sort_by(|a, b| b.1.cmp(&a.1));
            g
        }
    }

    impl Drop for Meter {
        fn drop(&mut self) {
            // SAFETY: the query was opened by `new`.
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::GpuLoad;

    pub struct Meter;

    impl Meter {
        pub fn new() -> Option<Meter> {
            None
        }

        pub fn read(&mut self) -> GpuLoad {
            GpuLoad::default()
        }
    }
}

pub use imp::Meter;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names() {
        assert_eq!(parse_instance("pid_26640_luid_0x00000000_0x0001cc55_phys_0_eng_0_engtype_3D"), (Some(26640), Some("3D")));
        assert_eq!(parse_instance("luid_0x00000000_0x0001cc55_phys_0"), (None, None));
    }

    #[test]
    fn busiest_engine_type_wins() {
        let items = vec![
            ("pid_1_luid_x_phys_0_eng_0_engtype_3D".to_string(), 30.0),
            ("pid_2_luid_x_phys_0_eng_0_engtype_3D".to_string(), 25.0),
            ("pid_1_luid_x_phys_0_eng_5_engtype_VideoDecode".to_string(), 40.0),
        ];
        let (all, per) = utilization(&items);
        assert_eq!(all, 55.0, "3D: 30 + 25");
        assert_eq!(per[&1], 40.0);
        assert_eq!(per[&2], 25.0);
    }

    #[cfg(windows)]
    #[test]
    fn reads_the_gpu() {
        let Some(mut m) = Meter::new() else { return };
        let a = m.read();
        assert!(a.util_pct.is_none());
        std::thread::sleep(std::time::Duration::from_millis(300));
        let b = m.read();
        assert!(b.util_pct.is_some_and(|u| (0.0..=100.0).contains(&u)), "{b:?}");
        eprintln!("{} {} MB of {} MB, {:?} %, {} processes", b.name, b.vram_used >> 20, b.vram_total >> 20, b.util_pct, b.procs.len());
    }
}
