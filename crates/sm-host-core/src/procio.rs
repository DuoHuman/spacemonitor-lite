//! Who is doing disk I/O right now.
//!
//! * [`ProcIo`] samples per-process I/O counters periodically and reports read/write rates
//!   over a window (top talkers):
//!   * Windows: `GetProcessIoCounters`. The counts include all `ReadFile`/`WriteFile`
//!     traffic of the process: files, pipes and devices, cached or not.
//!   * Linux: `/proc/<pid>/io` `read_bytes`/`write_bytes` (bytes that reached storage).
//!   * macOS: `proc_pid_rusage` disk I/O bytes.
//! * [`holders`] tells which processes have a given file open (Windows Restart Manager).
//!   It is used for files that are growing right now, to name the writer.
//!
//! Without administrator/root rights only processes of the current user can be read; the
//! rest are counted in [`ProcIo::denied`]. Nothing here changes any process.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// One process at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcSample {
    pub pid: u32,
    /// Process start time (or 0): with `pid` it identifies a process even when PIDs are reused.
    pub start: u64,
    pub name: String,
    pub exe: String,
    pub read: u64,
    pub write: u64,
    /// Memory and CPU, read on the same handle.
    pub mem: MemCounters,
}

/// Memory and CPU of a process (0 = unknown).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemCounters {
    /// Committed private memory (Windows `PrivateUsage`, macOS `phys_footprint`): grows with
    /// a leak whether or not it is paged out — the leak signal.
    pub commit: u64,
    /// In RAM now (trimmed by the OS; shown only).
    pub working_set: u64,
    pub handles: u32,
    /// Kernel + user CPU time since start, in 100 ns units.
    pub cpu_100ns: u64,
}

/// Read/write rates of one process over a window.
#[derive(Clone, Debug, PartialEq)]
pub struct IoRate {
    pub pid: u32,
    /// Process start time (or 0): with `pid` it names this process, not a later one with the same PID.
    pub start: u64,
    pub name: String,
    pub exe: String,
    /// Bytes per second.
    pub read_bps: f64,
    pub write_bps: f64,
    /// Bytes within the window.
    pub read: u64,
    pub write: u64,
}

type Key = (u32, u64);
/// (read, write) counters per process at one sample.
type Counters = HashMap<Key, (u64, u64)>;

#[derive(Default)]
pub struct ProcIo {
    hist: VecDeque<(Instant, Counters)>,
    names: HashMap<Key, (String, String)>,
    /// Processes that could not be opened at the last sample (other users, protected).
    pub denied: u32,
    pub total: u32,
}

/// History kept: enough for the longest window offered (60 s) plus one sample.
const KEEP: Duration = Duration::from_secs(70);

impl ProcIo {
    /// Takes one sample from the OS.
    pub fn sample(&mut self, now: Instant) {
        let (procs, denied) = imp::snapshot();
        self.push_snapshot(now, procs, denied);
    }

    /// Adds a snapshot taken with [`snapshot`] (when the caller also needs the raw samples).
    pub fn push_snapshot(&mut self, now: Instant, procs: Vec<ProcSample>, denied: u32) {
        self.denied = denied;
        self.total = procs.len() as u32 + denied;
        self.push(now, procs);
    }

    /// Adds a sample (separate from [`ProcIo::sample`] for tests).
    pub fn push(&mut self, now: Instant, procs: Vec<ProcSample>) {
        let mut m = HashMap::with_capacity(procs.len());
        for p in procs {
            let k = (p.pid, p.start);
            m.insert(k, (p.read, p.write));
            self.names.entry(k).or_insert((p.name, p.exe));
        }
        self.hist.push_back((now, m));
        while self.hist.front().is_some_and(|(t, _)| now.duration_since(*t) > KEEP) {
            self.hist.pop_front();
        }
        // Forget names of processes that left the history.
        if self.names.len() > 4 * self.hist.back().map_or(0, |h| h.1.len()) + 256 {
            let live: std::collections::HashSet<Key> = self.hist.iter().flat_map(|(_, m)| m.keys().copied()).collect();
            self.names.retain(|k, _| live.contains(k));
        }
    }

    /// Processes with I/O over the last `window`, by write rate then read rate.
    pub fn top(&self, window: Duration, limit: usize) -> Vec<IoRate> {
        let Some((t1, last)) = self.hist.back() else { return Vec::new() };
        // Oldest sample inside the window (but not the last one itself).
        let Some((t0, first)) = self.hist.iter().find(|(t, _)| t1.duration_since(*t) <= window && t != t1) else { return Vec::new() };
        let secs = t1.duration_since(*t0).as_secs_f64().max(0.001);
        let mut v: Vec<IoRate> = last
            .iter()
            .filter_map(|(k, (r1, w1))| {
                // A process that started inside the window counts from zero.
                let (r0, w0) = first.get(k).copied().unwrap_or((0, 0));
                let (r, w) = (r1.saturating_sub(r0), w1.saturating_sub(w0));
                if r == 0 && w == 0 {
                    return None;
                }
                let (name, exe) = self.names.get(k).cloned().unwrap_or_default();
                Some(IoRate { pid: k.0, start: k.1, name, exe, read_bps: r as f64 / secs, write_bps: w as f64 / secs, read: r, write: w })
            })
            .collect();
        v.sort_by(|a, b| b.write.cmp(&a.write).then(b.read.cmp(&a.read)));
        v.truncate(limit);
        v
    }
}

/// A process holding a file open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    pub name: String,
}

/// One snapshot of all readable processes, plus how many could not be read.
pub fn snapshot() -> (Vec<ProcSample>, u32) {
    imp::snapshot()
}

/// Parent PID of every running process (`pid -> parent pid`). A parent PID may have been
/// reused by a newer process: callers must check that the parent started before the child.
pub fn parents() -> HashMap<u32, u32> {
    imp::parents()
}

/// Processes holding any of `files` open (one Restart Manager session for all of them),
/// each process once. Windows only; elsewhere empty.
pub fn holders_any(files: &[String]) -> Vec<Holder> {
    imp::holders_any(files)
}

/// Which processes have each of `paths` open. Files nobody holds are absent from the map.
/// Windows only (Restart Manager); elsewhere returns an empty map.
pub fn holders(paths: &[String]) -> HashMap<String, Vec<Holder>> {
    imp::holders(paths)
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::ProcessStatus::{EnumProcesses, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessHandleCount, GetProcessIoCounters, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, IO_COUNTERS, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::{Holder, MemCounters, ProcSample};

    pub fn snapshot() -> (Vec<ProcSample>, u32) {
        let mut pids = vec![0u32; 8192];
        let mut needed = 0u32;
        // SAFETY: buffer and its size in bytes are valid.
        if unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed) } == 0 {
            return (Vec::new(), 0);
        }
        pids.truncate(needed as usize / 4);
        let mut out = Vec::with_capacity(pids.len());
        let mut denied = 0;
        for pid in pids {
            if pid == 0 {
                continue;
            }
            // SAFETY: plain query handle, closed below.
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if h.is_null() {
                denied += 1;
                continue;
            }
            // SAFETY: valid handle and out pointers for every call; the handle is closed.
            unsafe {
                let mut io: IO_COUNTERS = std::mem::zeroed();
                let ok = GetProcessIoCounters(h, &mut io) != 0;
                let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) =
                    (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed());
                let ft = |f: &FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
                let times = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0;
                let start = if times { ft(&c) } else { 0 };
                let mut mem = MemCounters { cpu_100ns: if times { ft(&k) + ft(&u) } else { 0 }, ..Default::default() };
                let mut pm: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
                pm.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                if GetProcessMemoryInfo(h, &mut pm as *mut _ as *mut PROCESS_MEMORY_COUNTERS, pm.cb) != 0 {
                    mem.commit = pm.PrivateUsage as u64;
                    mem.working_set = pm.WorkingSetSize as u64;
                }
                let mut hc = 0u32;
                if GetProcessHandleCount(h, &mut hc) != 0 {
                    mem.handles = hc;
                }
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                let exe = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0 {
                    String::from_utf16_lossy(&buf[..len as usize])
                } else {
                    String::new()
                };
                CloseHandle(h);
                if !ok {
                    denied += 1;
                    continue;
                }
                let name = exe.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                let name = if name.is_empty() { format!("pid {pid}") } else { name };
                out.push(ProcSample { pid, start, name, exe, read: io.ReadTransferCount, write: io.WriteTransferCount, mem });
            }
        }
        (out, denied)
    }

    pub fn parents() -> HashMap<u32, u32> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };
        let mut out = HashMap::new();
        // SAFETY: snapshot handle is checked and closed; the entry struct is sized as required.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                out.insert(e.th32ProcessID, e.th32ParentProcessID);
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    pub fn holders_any(files: &[String]) -> Vec<Holder> {
        let mut out: Vec<Holder> = Vec::new();
        if files.is_empty() {
            return out;
        }
        let wide: Vec<Vec<u16>> = files.iter().map(|p| p.encode_utf16().chain(Some(0)).collect()).collect();
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: out pointers are valid; the wide strings outlive the calls; the session is
        // always ended.
        unsafe {
            if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
                return out;
            }
            let mut ok = true;
            for chunk in wide.chunks(256) {
                let ptrs: Vec<*const u16> = chunk.iter().map(|w| w.as_ptr()).collect();
                if RmRegisterResources(session, ptrs.len() as u32, ptrs.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) != 0 {
                    ok = false;
                    break;
                }
            }
            if ok {
                let mut count = 64u32;
                for _ in 0..3 {
                    let mut needed = 0u32;
                    let mut info: Vec<RM_PROCESS_INFO> = vec![std::mem::zeroed(); count as usize];
                    let mut reasons = 0u32;
                    let mut got = count;
                    let r = RmGetList(session, &mut needed, &mut got, info.as_mut_ptr(), &mut reasons);
                    if r == 234 {
                        // ERROR_MORE_DATA: grow and ask again.
                        count = needed + 16;
                        continue;
                    }
                    if r == 0 {
                        for i in &info[..got as usize] {
                            let n = i.strAppName.iter().position(|&c| c == 0).unwrap_or(i.strAppName.len());
                            let h = Holder { pid: i.Process.dwProcessId, name: String::from_utf16_lossy(&i.strAppName[..n]) };
                            if !out.iter().any(|o| o.pid == h.pid) {
                                out.push(h);
                            }
                        }
                    }
                    break;
                }
            }
            RmEndSession(session);
        }
        out
    }

    pub fn holders(paths: &[String]) -> HashMap<String, Vec<Holder>> {
        let mut out = HashMap::new();
        for p in paths {
            let mut session = 0u32;
            let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
            // SAFETY: out pointers are valid; the session is always ended below.
            unsafe {
                if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
                    continue;
                }
                let wide: Vec<u16> = p.encode_utf16().chain(Some(0)).collect();
                let files = [wide.as_ptr()];
                if RmRegisterResources(session, 1, files.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) == 0 {
                    let mut needed = 0u32;
                    let mut count = 16u32;
                    let mut info: Vec<RM_PROCESS_INFO> = vec![std::mem::zeroed(); count as usize];
                    let mut reasons = 0u32;
                    let r = RmGetList(session, &mut needed, &mut count, info.as_mut_ptr(), &mut reasons);
                    if r == 0 && count > 0 {
                        let list: Vec<Holder> = info[..count as usize]
                            .iter()
                            .map(|i| {
                                let n = i.strAppName.iter().position(|&c| c == 0).unwrap_or(i.strAppName.len());
                                Holder { pid: i.Process.dwProcessId, name: String::from_utf16_lossy(&i.strAppName[..n]) }
                            })
                            .collect();
                        out.insert(p.clone(), list);
                    }
                }
                RmEndSession(session);
            }
        }
        out
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;

    use super::{Holder, ProcSample};

    pub fn snapshot() -> (Vec<ProcSample>, u32) {
        let mut out = Vec::new();
        let mut denied = 0;
        let Ok(rd) = std::fs::read_dir("/proc") else { return (out, 0) };
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(io) = std::fs::read_to_string(e.path().join("io")) else {
                denied += 1;
                continue;
            };
            let field = |k: &str| io.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
            let name = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim().to_string();
            let exe = std::fs::read_link(e.path().join("exe")).map(|p| p.display().to_string()).unwrap_or_default();
            // Field 22 of /proc/<pid>/stat is the start time; after the `)` that ends the name.
            let start = std::fs::read_to_string(e.path().join("stat"))
                .ok()
                .and_then(|s| s.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19).and_then(|v| v.parse().ok())))
                .unwrap_or(0);
            out.push(ProcSample { pid, start, name, exe, read: field("read_bytes:"), write: field("write_bytes:"), ..Default::default() });
        }
        (out, denied)
    }

    pub fn holders_any(_: &[String]) -> Vec<Holder> {
        Vec::new()
    }

    pub fn holders(_: &[String]) -> HashMap<String, Vec<Holder>> {
        HashMap::new()
    }

    pub fn parents() -> HashMap<u32, u32> {
        let mut out = HashMap::new();
        let Ok(rd) = std::fs::read_dir("/proc") else { return out };
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            // Field 4 of /proc/<pid>/stat, after the `)` that ends the name.
            if let Some(pp) = std::fs::read_to_string(e.path().join("stat"))
                .ok()
                .and_then(|s| s.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(1).and_then(|v| v.parse().ok())))
            {
                out.insert(pid, pp);
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashMap;

    use super::{Holder, ProcSample};

    pub fn snapshot() -> (Vec<ProcSample>, u32) {
        let mut pids = vec![0i32; 8192];
        // SAFETY: buffer and its size in bytes are valid.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut libc::c_void, (pids.len() * 4) as libc::c_int) };
        if n <= 0 {
            return (Vec::new(), 0);
        }
        pids.truncate(n as usize);
        let mut out = Vec::new();
        let mut denied = 0;
        for pid in pids.into_iter().filter(|p| *p > 0) {
            // SAFETY: `info` is a valid rusage_info_v2 buffer for the V2 flavor.
            let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, &mut info as *mut _ as *mut libc::rusage_info_t) };
            if r != 0 {
                denied += 1;
                continue;
            }
            let mut name = [0u8; 256];
            // SAFETY: buffer and size are valid.
            let len = unsafe { libc::proc_name(pid, name.as_mut_ptr() as *mut libc::c_void, name.len() as u32) };
            let name = String::from_utf8_lossy(&name[..len.max(0) as usize]).into_owned();
            out.push(ProcSample {
                pid: pid as u32,
                start: info.ri_proc_start_abstime,
                name,
                exe: String::new(),
                read: info.ri_diskio_bytesread,
                write: info.ri_diskio_byteswritten,
                mem: super::MemCounters {
                    commit: info.ri_phys_footprint,
                    working_set: info.ri_resident_size,
                    handles: 0,
                    // Mach absolute time units; close enough to compare a process with itself.
                    cpu_100ns: (info.ri_user_time + info.ri_system_time) / 100,
                },
            });
        }
        (out, denied)
    }

    pub fn holders_any(_: &[String]) -> Vec<Holder> {
        Vec::new()
    }

    pub fn holders(_: &[String]) -> HashMap<String, Vec<Holder>> {
        HashMap::new()
    }

    pub fn parents() -> HashMap<u32, u32> {
        HashMap::new()
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use std::collections::HashMap;

    use super::{Holder, ProcSample};

    pub fn snapshot() -> (Vec<ProcSample>, u32) {
        (Vec::new(), 0)
    }

    pub fn holders_any(_: &[String]) -> Vec<Holder> {
        Vec::new()
    }

    pub fn holders(_: &[String]) -> HashMap<String, Vec<Holder>> {
        HashMap::new()
    }

    pub fn parents() -> HashMap<u32, u32> {
        HashMap::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn holders_any_sees_an_open_file() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.bin"), d.path().join("b.bin"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        let files = vec![a.display().to_string(), b.display().to_string()];
        assert!(holders_any(&files).iter().all(|h| h.pid != std::process::id()), "nothing open yet");
        let _open = std::fs::File::open(&b).unwrap();
        assert!(holders_any(&files).iter().any(|h| h.pid == std::process::id()));
    }

    fn s(pid: u32, start: u64, r: u64, w: u64) -> ProcSample {
        ProcSample { pid, start, name: format!("p{pid}"), exe: String::new(), read: r, write: w, ..Default::default() }
    }

    #[test]
    fn rates_over_window_and_pid_reuse() {
        let t0 = Instant::now();
        let mut io = ProcIo::default();
        io.push(t0, vec![s(1, 10, 0, 0), s(2, 20, 100, 100)]);
        io.push(t0 + Duration::from_secs(5), vec![s(1, 10, 0, 50 << 20), s(2, 20, 100, 100), s(3, 30, 10 << 20, 0)]);
        let top = io.top(Duration::from_secs(5), 10);
        assert_eq!(top.len(), 2, "idle process 2 is not listed");
        assert_eq!((top[0].pid, top[0].write), (1, 50 << 20));
        assert!((top[0].write_bps - (10 << 20) as f64).abs() < 1.0);
        assert_eq!((top[1].pid, top[1].read), (3, 10 << 20), "new process counts from zero");
        // PID 1 reused by another process: its counters start over, no negative rate.
        io.push(t0 + Duration::from_secs(10), vec![s(1, 99, 0, 1000)]);
        let top = io.top(Duration::from_secs(5), 10);
        assert_eq!((top[0].pid, top[0].write), (1, 1000));
    }

    #[test]
    fn live_snapshot_sees_this_process() {
        let mut io = ProcIo::default();
        io.sample(Instant::now());
        let me = std::process::id();
        let (procs, _) = imp::snapshot();
        assert!(procs.iter().any(|p| p.pid == me), "own process is always readable");
        assert!(io.total > 0);
    }

    #[cfg(windows)]
    #[test]
    fn own_commit_grows_with_an_allocation() {
        let me = std::process::id();
        let commit = || imp::snapshot().0.into_iter().find(|p| p.pid == me).map(|p| p.mem).unwrap();
        let before = commit();
        assert!(before.commit > 0 && before.working_set > 0 && before.handles > 0 && before.cpu_100ns > 0, "{before:?}");
        // 200 MB written (committed and touched).
        let big = std::hint::black_box(vec![7u8; 200 << 20]);
        let after = commit();
        assert!(after.commit >= before.commit + (150 << 20), "{before:?} -> {after:?}");
        drop(big);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn parents_include_this_process() {
        let p = parents();
        assert!(p.contains_key(&std::process::id()), "own process has a parent entry");
    }

    #[cfg(windows)]
    #[test]
    fn holders_names_this_process_for_an_open_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("held.log");
        let _f = std::fs::File::create(&p).unwrap();
        let key = p.display().to_string();
        let h = holders(std::slice::from_ref(&key));
        let list = h.get(&key).expect("file is held");
        assert!(list.iter().any(|x| x.pid == std::process::id()));
    }
}
