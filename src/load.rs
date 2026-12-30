//! Server mode, "Auto": how many runners may run at once, from what the host has to do.
//!
//! Every `SAMPLE` seconds it reads the host's /proc (a container sees the host's values there), and once per
//! window of `SAMPLE * SAMPLES` seconds `decide` moves the limit by one, or leaves it. A lower limit ends no
//! job: `plan` starts no more runners and lets idle ones go.

use crate::autoscale::{self, event};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// Seconds between two looks at /proc, and looks per window: a window is 30 s.
const SAMPLE: u64 = 5;
const SAMPLES: usize = 6;
/// One more runner only below this CPU use, one less above that one (percent, mean of a window).
const CPU_UP: f64 = 60.0;
const CPU_DOWN: f64 = 85.0;
/// So many windows in a row have to be too busy before the limit falls: 60 s.
const HOT_WINDOWS: u32 = 2;
/// Windows between two changes: 60 s. And after a step down until the next one up: 5 minutes, or the
/// limit would swing around the value the host can just not carry.
const COOLDOWN: u32 = 2;
const COOLDOWN_AFTER_DOWN: u32 = 10;
/// Free memory (MemAvailable): enough for one more runner, and too little. The smaller of percent of the
/// memory and MiB counts.
const MEM_UP: (f64, f64) = (20.0, 4096.0);
const MEM_DOWN: (f64, f64) = (10.0, 1024.0);
/// No more runners above this load average per core: little CPU use and a high load is a busy disk.
const LOAD_UP: f64 = 1.5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoMax {
    /// Off = `Config::max_runners` counts.
    pub enabled: bool,
    pub min: u32,
    /// Never more than this, however little the host has to do.
    pub max: u32,
}

impl Default for AutoMax {
    fn default() -> Self {
        AutoMax { enabled: false, min: 1, max: 8 }
    }
}

/// What the host does: means of a window.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Host {
    cpu: f64,
    /// Load average of the last minute per core.
    load: f64,
    mem_free: f64,
    mem_total: f64,
}

impl Host {
    fn frees(&self, (percent, mib): (f64, f64)) -> bool {
        self.mem_free >= mib.min(self.mem_total * percent / 100.0)
    }
}

/// What `decide` remembers from window to window.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Limit {
    n: u32,
    /// Windows in a row that were too busy.
    hot: u32,
    /// Windows since the last change, and whether that went down.
    rest: u32,
    fell: bool,
}

impl Limit {
    fn new(n: u32) -> Limit {
        Limit { n, hot: 0, rest: COOLDOWN, fell: false }
    }
}

/// What the runners do.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Work {
    busy: u32,
    /// Jobs wait that only the limit keeps from starting.
    demand: bool,
}

/// Why the limit is what it is; the UI has the words.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Why {
    Measuring,
    Raised,
    /// Too busy: a step down, or waiting for the window that confirms it.
    LoweredCpu,
    LoweredMemory,
    HotCpu,
    HotMemory,
    /// At the bottom, or every runner has a job: it cannot fall now.
    Floor,
    NoDemand,
    Ceiling,
    Cooldown,
    /// Between the two thresholds.
    Cpu,
    Memory,
    Load,
}

/// The limit after this window. One step ahead of the busy runners is enough: the step takes effect when the
/// next job ends (`effective`).
fn decide(was: Limit, h: &Host, w: Work, a: &AutoMax) -> (Limit, Why) {
    let mut l = Limit { n: was.n.clamp(a.min, a.max), rest: was.rest.saturating_add(1), ..was };
    let low = !h.frees(MEM_DOWN);
    l.hot = if h.cpu > CPU_DOWN || low { was.hot.saturating_add(1) } else { 0 };
    if l.hot > 0 {
        if l.n <= a.min || l.n < w.busy {
            return (l, Why::Floor);
        }
        if l.hot < HOT_WINDOWS || l.rest < COOLDOWN {
            return (l, if low { Why::HotMemory } else { Why::HotCpu });
        }
        return (Limit { n: l.n - 1, hot: l.hot, rest: 0, fell: true }, if low { Why::LoweredMemory } else { Why::LoweredCpu });
    }
    let why = if l.n >= a.max {
        Why::Ceiling
    } else if !w.demand {
        Why::NoDemand
    } else if h.cpu >= CPU_UP {
        Why::Cpu
    } else if !h.frees(MEM_UP) {
        Why::Memory
    } else if h.load > LOAD_UP {
        Why::Load
    } else if l.rest < if l.fell { COOLDOWN_AFTER_DOWN } else { COOLDOWN } {
        Why::Cooldown
    } else {
        return (Limit { n: l.n + 1, hot: 0, rest: 0, fell: false }, Why::Raised);
    };
    (l, why)
}

/// Where it begins: with the runners that are there, or half a runner per core.
fn first(running: u32, cores: u32, a: &AutoMax) -> u32 {
    running.max(cores / 2).clamp(a.min, a.max)
}

// ---- /proc -------------------------------------------------------------------------------

/// The time all cores have worked and have been there, in ticks, and how many there are.
fn parse_stat(s: &str) -> Option<(u64, u64, u32)> {
    // user nice system idle iowait irq softirq steal; the guests after them are part of user and nice
    let t: Vec<u64> = s.lines().next()?.strip_prefix("cpu ")?.split_whitespace().take(8).filter_map(|n| n.parse().ok()).collect();
    let total: u64 = t.iter().sum();
    let idle = t.get(3)? + t.get(4).unwrap_or(&0);
    let cores = s.lines().filter(|l| l.strip_prefix("cpu").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))).count();
    Some((total - idle, total, cores.max(1) as u32))
}

/// Free (without swapping) and all memory, MiB.
fn parse_meminfo(s: &str) -> Option<(f64, f64)> {
    let of = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.split_whitespace().next()?.parse::<f64>().ok()).map(|kb| kb / 1024.0);
    Some((of("MemAvailable:")?, of("MemTotal:")?))
}

/// CPU use in percent between two looks.
fn percent(a: (u64, u64), b: (u64, u64)) -> Option<f64> {
    let total = b.1.checked_sub(a.1).filter(|t| *t > 0)?;
    // iowait may run backwards
    Some((b.0.saturating_sub(a.0) as f64 / total as f64 * 100.0).min(100.0))
}

struct Sample {
    cpu: (u64, u64),
    cores: u32,
    load: f64,
    mem: (f64, f64),
}

fn sample() -> Option<Sample> {
    let read = |f: &str| std::fs::read_to_string(format!("/proc/{f}")).ok();
    let (busy, total, cores) = parse_stat(&read("stat")?)?;
    let load = read("loadavg")?.split_whitespace().next()?.parse().ok()?;
    Some(Sample { cpu: (busy, total), cores, load, mem: parse_meminfo(&read("meminfo")?)? })
}

// ---- shared state ------------------------------------------------------------------------

struct State {
    /// `None` while Auto is off.
    limit: Option<Limit>,
    why: Why,
    work: Work,
    host: Option<Host>,
    cores: u32,
}

static STATE: Mutex<State> =
    Mutex::new(State { limit: None, why: Why::Measuring, work: Work { busy: 0, demand: false }, host: None, cores: 0 });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The limit that counts: never below the jobs that run.
fn effective(l: Limit, w: Work, a: &AutoMax) -> u32 {
    l.n.max(w.busy).clamp(a.min, a.max)
}

/// The most runners now, if Auto is on. `running` and `busy`: the containers there are.
pub fn limit(a: &AutoMax, running: usize, busy: usize) -> Option<u32> {
    let mut s = state();
    s.work.busy = busy as u32;
    if !a.enabled {
        s.limit = None;
        s.why = Why::Measuring;
        return None;
    }
    let cores = if s.cores > 0 { s.cores } else { std::thread::available_parallelism().map_or(2, |n| n.get() as u32) };
    let l = *s.limit.get_or_insert_with(|| Limit::new(first(running as u32, cores, a)));
    Some(effective(l, s.work, a))
}

/// Whether jobs wait that only the limit keeps from starting.
pub fn demand(yes: bool) {
    state().work.demand = yes;
}

/// For the UI; null while Auto is off.
pub fn snapshot(a: &AutoMax) -> Value {
    let s = state();
    let Some(l) = s.limit.filter(|_| a.enabled) else { return Value::Null };
    let round = |f: fn(&Host) -> f64, by: f64| s.host.as_ref().map(|h| (f(h) * by).round() / by);
    json!({
        "limit": effective(l, s.work, a),
        "min": a.min,
        "max": a.max,
        "why": s.why,
        "cpu": round(|h| h.cpu, 1.0),
        "load": round(|h| h.load, 100.0),
        "mem_free_mb": round(|h| h.mem_free, 1.0),
        "mem_total_mb": round(|h| h.mem_total, 1.0),
        "cores": s.cores,
    })
}

/// Measures from now on, whether Auto is on or not: it can begin at once when it is switched on.
pub fn start() {
    std::thread::spawn(|| {
        let mut seen: VecDeque<Sample> = sample().into_iter().collect();
        let mut n = 0;
        loop {
            std::thread::sleep(Duration::from_secs(SAMPLE));
            // no /proc: the limit stays where it began
            let Some(new) = sample() else { continue };
            seen.push_back(new);
            if seen.len() > SAMPLES + 1 {
                seen.pop_front();
            }
            n = (n + 1) % SAMPLES;
            let (old, new) = (&seen[0], &seen[seen.len() - 1]);
            let Some(cpu) = percent(old.cpu, new.cpu) else { continue };
            let host = Host { cpu, load: new.load / new.cores as f64, mem_free: new.mem.0, mem_total: new.mem.1 };
            let a = autoscale::config().auto_max;
            let mut s = state();
            s.host = Some(host);
            s.cores = new.cores;
            let Some(was) = s.limit.filter(|_| n == 0 && a.enabled) else { continue };
            let (l, why) = decide(was, &host, s.work, &a);
            s.limit = Some(l);
            s.why = why;
            drop(s);
            if l.n != was.n {
                let facts = format!("CPU {cpu:.0} %, RAM {:.1}/{:.1} GB", host.mem_free / 1024.0, host.mem_total / 1024.0);
                event("info", format!("Auto: Maximum {} → {} ({facts} frei) / limit {0} → {1} ({facts} free)", was.n, l.n));
                autoscale::kick();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTO: AutoMax = AutoMax { enabled: true, min: 1, max: 4 };

    fn host(cpu: f64) -> Host {
        Host { cpu, load: 0.5, mem_free: 9000.0, mem_total: 16000.0 }
    }

    /// The limits after these windows, with `busy` runners at work and jobs waiting.
    fn run(from: Limit, windows: &[Host], busy: u32) -> Vec<u32> {
        let mut l = from;
        windows
            .iter()
            .map(|h| {
                l = decide(l, h, Work { busy, demand: true }, &AUTO).0;
                l.n
            })
            .collect()
    }

    fn cpus(v: &[f64]) -> Vec<Host> {
        v.iter().map(|c| host(*c)).collect()
    }

    #[test]
    fn rises_by_one_per_cooldown_up_to_the_ceiling() {
        assert_eq!(run(Limit::new(1), &cpus(&[30.0; 8]), 1), [2, 2, 3, 3, 4, 4, 4, 4]);
        assert_eq!(decide(Limit::new(4), &host(5.0), Work { busy: 4, demand: true }, &AUTO).1, Why::Ceiling);
        // nobody waits: nothing to gain
        assert_eq!(decide(Limit::new(2), &host(5.0), Work { busy: 2, demand: false }, &AUTO), (Limit { n: 2, hot: 0, rest: 3, fell: false }, Why::NoDemand));
    }

    #[test]
    fn falls_after_two_busy_windows_and_not_below_the_minimum() {
        assert_eq!(run(Limit::new(4), &cpus(&[95.0; 8]), 0), [4, 3, 3, 2, 2, 1, 1, 1]);
        let two = AutoMax { min: 2, ..AUTO };
        let hot = Limit { hot: 5, ..Limit::new(2) };
        assert_eq!(decide(hot, &host(99.0), Work::default(), &two).1, Why::Floor);
        // a peak of one window is none
        assert_eq!(run(Limit::new(4), &cpus(&[95.0, 70.0, 95.0, 70.0, 95.0]), 0), [4; 5]);
    }

    #[test]
    fn stays_between_the_thresholds_and_does_not_swing() {
        assert_eq!(run(Limit::new(2), &cpus(&[60.0, 72.0, 85.0, 84.0]), 2), [2; 4]);
        assert_eq!(decide(Limit::new(2), &host(70.0), Work { busy: 2, demand: true }, &AUTO).1, Why::Cpu);
        // with one runner less there is room again at once: it waits five minutes with the next try
        let mut windows = cpus(&[95.0, 95.0]);
        windows.extend(cpus(&[40.0; 11]));
        assert_eq!(run(Limit::new(3), &windows, 2), [3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3]);
    }

    #[test]
    fn little_memory_or_a_busy_disk_keep_it_from_rising() {
        let why = |h: Host| decide(Limit::new(2), &h, Work { busy: 2, demand: true }, &AUTO).1;
        assert_eq!(why(host(10.0)), Why::Raised);
        assert_eq!(why(Host { mem_free: 3000.0, ..host(10.0) }), Why::Memory);
        assert_eq!(why(Host { load: 2.0, ..host(10.0) }), Why::Load);
        // much memory: 4 GB are enough, however few percent that is
        assert_eq!(why(Host { mem_free: 5000.0, mem_total: 128_000.0, ..host(10.0) }), Why::Raised);
        // nearly none left: it falls, whatever the CPU does
        let full = Host { mem_free: 500.0, ..host(10.0) };
        assert_eq!(why(full), Why::HotMemory);
        assert_eq!(run(Limit::new(3), &[full; 3], 0), [3, 2, 2]);
        assert_eq!(decide(Limit { hot: 1, ..Limit::new(3) }, &full, Work::default(), &AUTO).1, Why::LoweredMemory);
    }

    #[test]
    fn running_jobs_are_the_floor() {
        // all four work: one step ahead of them, so that the next one that ends is not replaced
        assert_eq!(run(Limit::new(4), &cpus(&[95.0; 8]), 4), [4, 3, 3, 3, 3, 3, 3, 3]);
        let l = Limit::new(3);
        let at = |busy| effective(l, Work { busy, demand: true }, &AUTO);
        assert_eq!((at(4), at(3), at(1)), (4, 3, 3));
    }

    #[test]
    fn begins_with_what_is_there_and_follows_the_settings() {
        assert_eq!((first(0, 1, &AUTO), first(0, 4, &AUTO), first(3, 4, &AUTO), first(9, 32, &AUTO)), (1, 2, 3, 4));
        // the ceiling was lowered, the minimum raised
        let work = Work { busy: 0, demand: false };
        assert_eq!(decide(Limit::new(8), &host(5.0), work, &AUTO).0.n, 4);
        assert_eq!(decide(Limit::new(1), &host(5.0), work, &AutoMax { min: 3, ..AUTO }).0.n, 3);
        assert_eq!(effective(Limit::new(8), work, &AUTO), 4);
    }

    #[test]
    fn reads_proc() {
        let stat = "cpu  100 0 50 800 50 0 0 0 30 0\ncpu0 50 0 25 400 25 0 0 0 15 0\ncpu1 50 0 25 400 25 0 0 0 15 0\nintr 1\n";
        assert_eq!(parse_stat(stat), Some((150, 1000, 2)));
        assert_eq!(parse_stat(""), None);
        assert_eq!(percent((150, 1000), (240, 1100)), Some(90.0));
        assert_eq!(percent((150, 1000), (150, 1000)), None);
        assert_eq!(parse_meminfo("MemTotal:       2048 kB\nMemFree: 1 kB\nMemAvailable:   1024 kB\n"), Some((1.0, 2.0)));
        assert_eq!(parse_meminfo("MemTotal: 2048 kB"), None);
        #[cfg(target_os = "linux")]
        assert!(sample().is_some_and(|s| s.cores > 0 && s.mem.1 > s.mem.0 && s.mem.0 > 0.0));
    }
}
