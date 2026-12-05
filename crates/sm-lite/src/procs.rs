//! Programs running now: memory, CPU and disk per program (its processes summed), and the
//! system's memory and CPU. A thread samples every 2 s; the UI reads the latest view.
//! Read-only: nothing here stops a process.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sm_host_core::procio::{self, ProcSample};
use sm_host_core::sysload::{Meter, SysLoad};

const EVERY: Duration = Duration::from_secs(2);

/// One program: its processes with the same executable summed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    pub name: String,
    pub exe: String,
    pub pids: Vec<u32>,
    /// Committed private memory and memory in RAM, bytes.
    pub commit: u64,
    pub working_set: u64,
    /// Share of the whole processor over the last interval, 0..100.
    pub cpu: f32,
    /// Bytes per second read and written over the last interval.
    pub read_bps: f64,
    pub write_bps: f64,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub load: SysLoad,
    pub programs: Vec<Program>,
    /// Processes that could not be opened, of all.
    pub denied: u32,
    pub total: u32,
}

/// Groups one sample into programs; CPU and disk come from the difference to `prev`
/// (keyed by pid and start, so a reused PID starts from zero) over `secs` seconds.
pub fn group(prev: &HashMap<(u32, u64), ProcSample>, now: &[ProcSample], secs: f64, cpus: f64) -> Vec<Program> {
    let mut by: HashMap<String, Program> = HashMap::new();
    for p in now {
        let key = if p.exe.is_empty() { p.name.to_lowercase() } else { p.exe.to_lowercase() };
        let e = by.entry(key).or_insert_with(|| Program { name: p.name.clone(), exe: p.exe.clone(), ..Program::default() });
        e.pids.push(p.pid);
        e.commit += p.mem.commit;
        e.working_set += p.mem.working_set;
        if let Some(q) = prev.get(&(p.pid, p.start)) {
            let cpu = p.mem.cpu_100ns.saturating_sub(q.mem.cpu_100ns) as f64;
            e.cpu += (cpu / (secs * 1e7 * cpus.max(1.0)) * 100.0) as f32;
            e.read_bps += p.read.saturating_sub(q.read) as f64 / secs;
            e.write_bps += p.write.saturating_sub(q.write) as f64 / secs;
        }
    }
    let mut v: Vec<Program> = by.into_values().collect();
    for p in &mut v {
        p.cpu = p.cpu.clamp(0.0, 100.0);
    }
    v.sort_by(|a, b| b.commit.cmp(&a.commit));
    v
}

pub struct Sampler {
    view: Arc<Mutex<Arc<View>>>,
}

impl Sampler {
    pub fn start() -> Self {
        let view = Arc::new(Mutex::new(Arc::new(View::default())));
        let out = view.clone();
        let _ = std::thread::Builder::new().name("sm-lite-procs".into()).spawn(move || {
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
            let mut meter = Meter::default();
            let mut prev: HashMap<(u32, u64), ProcSample> = HashMap::new();
            let mut at = Instant::now();
            loop {
                let (procs, denied) = procio::snapshot();
                let load = meter.read();
                let secs = at.elapsed().as_secs_f64().max(0.1);
                at = Instant::now();
                let programs = group(&prev, &procs, secs, cpus);
                let total = procs.len() as u32 + denied;
                prev = procs.into_iter().map(|p| ((p.pid, p.start), p)).collect();
                if let Ok(mut v) = out.lock() {
                    *v = Arc::new(View { load, programs, denied, total });
                }
                std::thread::sleep(EVERY);
            }
        });
        Self { view }
    }

    pub fn view(&self) -> Arc<View> {
        self.view.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sm_host_core::procio::MemCounters;

    fn s(pid: u32, start: u64, exe: &str, commit: u64, cpu: u64, write: u64) -> ProcSample {
        let name = exe.rsplit('\\').next().unwrap().to_string();
        ProcSample { pid, start, name, exe: exe.into(), read: 0, write, mem: MemCounters { commit, working_set: commit / 2, handles: 1, cpu_100ns: cpu } }
    }

    #[test]
    fn processes_of_one_program_are_summed_and_rates_come_from_the_difference() {
        let prev: HashMap<(u32, u64), ProcSample> =
            [s(1, 10, r"C:\a\node.exe", 100, 0, 0), s(2, 20, r"C:\a\node.exe", 100, 0, 0)].into_iter().map(|p| ((p.pid, p.start), p)).collect();
        // Over 2 s on 2 cores: 1 s of CPU in total is 25 % of the processor.
        let now = [
            s(1, 10, r"C:\a\node.exe", 300, 5_000_000, 4_000),
            s(2, 20, r"C:\a\node.exe", 100, 5_000_000, 0),
            s(2, 99, r"C:\b\other.exe", 50, 9_999_999, 0), // a reused PID: no rate yet
        ];
        let v = group(&prev, &now, 2.0, 2.0);
        assert_eq!(v[0].name, "node.exe");
        assert_eq!((v[0].pids.len(), v[0].commit), (2, 400));
        assert!((v[0].cpu - 25.0).abs() < 0.01, "{}", v[0].cpu);
        assert!((v[0].write_bps - 2000.0).abs() < 0.01);
        assert_eq!((v[1].name.as_str(), v[1].cpu), ("other.exe", 0.0));
    }
}
