//! rc154 (`OPENHL_STALL_PROBE=1`, off by default; a diagnostic, nothing changes behaviour): where a long server
//! frame went. A marker schedule runs before every frame schedule (`First` .. `Last`) and every fixed-tick schedule,
//! and after the last, so a frame over `OPENHL_STALL_PROBE_MS` (default 100) logs one `stall probe:` line with:
//! - the wall time of each schedule (fixed schedules summed over the frame's ticks) and the gap outside them (the
//!   runner's own wait between frames);
//! - the CPU the main thread and the whole process spent in that frame, the machine's busy share, and the process's
//!   page faults.
//!
//! Main-thread CPU far under the frame's wall time with the machine near 100 % busy is a starved process (another
//! process held the cores); main-thread CPU near the wall time is the server's own work, in the schedule named.

use std::time::Instant;

use bevy::{
    app::{FixedMainScheduleOrder, MainScheduleOrder},
    ecs::schedule::{InternedScheduleLabel, ScheduleLabel, SingleThreadedExecutor},
    prelude::*,
};

pub fn enabled() -> bool {
    std::env::var("OPENHL_STALL_PROBE").is_ok_and(|v| !matches!(v.trim(), "" | "0" | "off" | "false"))
}

fn threshold_ms() -> f64 {
    std::env::var("OPENHL_STALL_PROBE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(100.0)
}

#[derive(ScheduleLabel, Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Mark(u8);

#[derive(ScheduleLabel, Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FixedMark(u8);

/// CPU counters (100 ns units) at one instant.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Cpu {
    pub thread_user: u64,
    pub thread_kernel: u64,
    pub proc_user: u64,
    pub proc_kernel: u64,
    /// The machine: idle, and kernel + user (kernel includes idle, as `GetSystemTimes` counts it).
    pub sys_idle: u64,
    pub sys_total: u64,
    pub page_faults: u64,
}

#[cfg(windows)]
mod os {
    use core::ffi::c_void;

    #[repr(C)]
    struct MemCounters {
        cb: u32,
        page_faults: u32,
        rest: [usize; 8],
    }

    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetThreadTimes(h: *mut c_void, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn GetProcessTimes(h: *mut c_void, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn GetSystemTimes(i: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn K32GetProcessMemoryInfo(h: *mut c_void, m: *mut MemCounters, cb: u32) -> i32;
        fn GetCurrentProcessorNumber() -> u32;
    }

    /// The calling thread's (user, kernel) CPU time, 100 ns units.
    pub fn thread_times() -> (u64, u64) {
        let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
        // SAFETY: kernel32 on the current thread's pseudo handle; FILETIME is two u32s, so a u64 holds one.
        unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) };
        (u, k)
    }

    pub fn fill(cpu: &mut super::Cpu) {
        let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
        let (mut si, mut sk, mut su) = (0, 0, 0);
        let mut m = MemCounters { cb: std::mem::size_of::<MemCounters>() as u32, page_faults: 0, rest: [0; 8] };
        // SAFETY: as above, on the current process's pseudo handle; `m.cb` is its size.
        unsafe {
            GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
            GetSystemTimes(&mut si, &mut sk, &mut su);
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
        }
        (cpu.proc_user, cpu.proc_kernel) = (u, k);
        (cpu.sys_idle, cpu.sys_total) = (si, sk + su);
        cpu.page_faults = m.page_faults as u64;
    }

    /// The logical processor the calling thread runs on now.
    pub fn processor() -> u32 {
        // SAFETY: no arguments.
        unsafe { GetCurrentProcessorNumber() }
    }
}

#[cfg(not(windows))]
mod os {
    pub fn thread_times() -> (u64, u64) {
        (0, 0)
    }
    pub fn fill(_: &mut super::Cpu) {}
    pub fn processor() -> u32 {
        0
    }
}

pub use os::{processor, thread_times};

impl Cpu {
    pub fn now() -> Cpu {
        let (thread_user, thread_kernel) = os::thread_times();
        let mut c = Cpu { thread_user, thread_kernel, ..Cpu::default() };
        os::fill(&mut c);
        c
    }
}

/// One frame's CPU summary from two [`Cpu`] samples `wall_ms` apart (ms, ms, %).
pub fn summary(a: &Cpu, b: &Cpu) -> (f64, f64, f64, f64, f64, u64) {
    let ms = |x: u64, y: u64| y.saturating_sub(x) as f64 / 10_000.0;
    let thread = ms(a.thread_user, b.thread_user) + ms(a.thread_kernel, b.thread_kernel);
    let thread_k = ms(a.thread_kernel, b.thread_kernel);
    let proc = ms(a.proc_user, b.proc_user) + ms(a.proc_kernel, b.proc_kernel);
    let proc_k = ms(a.proc_kernel, b.proc_kernel);
    let total = b.sys_total.saturating_sub(a.sys_total) as f64;
    let busy = if total > 0.0 { 100.0 * (1.0 - b.sys_idle.saturating_sub(a.sys_idle) as f64 / total) } else { 0.0 };
    (thread, thread_k, proc, proc_k, busy, b.page_faults.saturating_sub(a.page_faults))
}

#[derive(Resource)]
struct Probe {
    main: Vec<String>,
    fixed: Vec<String>,
    /// This frame's marks (main) and the fixed tick's last mark.
    at: Vec<Option<Instant>>,
    fixed_at: Option<Instant>,
    fixed_ms: Vec<f64>,
    ticks: u32,
    /// The previous frame's end and CPU sample.
    end: Option<(Instant, Cpu)>,
    threshold: f64,
}

impl Probe {
    fn mark(&mut self, i: usize) {
        let now = Instant::now();
        self.at[i] = Some(now);
        if i + 1 == self.at.len() {
            let cpu = Cpu::now();
            if let Some((prev, pcpu)) = self.end {
                let wall = (now - prev).as_secs_f64() * 1000.0;
                if wall > self.threshold {
                    info!("{}", self.line(prev, now, wall, &pcpu, &cpu));
                }
            }
            self.end = Some((Instant::now(), cpu));
            self.at.iter_mut().for_each(|t| *t = None);
            self.fixed_ms.iter_mut().for_each(|t| *t = 0.0);
            self.ticks = 0;
        }
    }

    fn fixed_mark(&mut self, j: usize) {
        let now = Instant::now();
        if j == 0 {
            self.ticks += 1;
        } else if let Some(t) = self.fixed_at {
            self.fixed_ms[j - 1] += (now - t).as_secs_f64() * 1000.0;
        }
        self.fixed_at = Some(now);
    }

    fn line(&self, prev: Instant, now: Instant, wall: f64, a: &Cpu, b: &Cpu) -> String {
        let mut parts = vec![];
        let first = self.at[0].unwrap_or(now);
        parts.push(format!("outside {:.1}", (first - prev).as_secs_f64() * 1000.0));
        for (i, name) in self.main.iter().enumerate() {
            if let (Some(s), Some(e)) = (self.at[i], self.at[i + 1]) {
                let ms = (e - s).as_secs_f64() * 1000.0;
                if ms >= 1.0 {
                    parts.push(format!("{name} {ms:.1}"));
                }
            }
        }
        let fixed: Vec<String> = self.fixed.iter().zip(&self.fixed_ms).filter(|(_, ms)| **ms >= 1.0).map(|(n, ms)| format!("{n} {ms:.1}")).collect();
        let (thread, thread_k, proc, proc_k, busy, faults) = summary(a, b);
        format!(
            "stall probe: {wall:.0} ms frame | {} | {} fixed tick(s): {} | main thread cpu {thread:.0} ms (kernel {thread_k:.0}), process cpu {proc:.0} ms (kernel {proc_k:.0}), machine {busy:.0} % busy, {faults} page faults",
            parts.join(", "),
            self.ticks,
            if fixed.is_empty() { "-".to_owned() } else { fixed.join(", ") }
        )
    }
}

fn label_name(l: &InternedScheduleLabel) -> String {
    format!("{l:?}")
}

/// Adds the markers. Its `finish` runs after every plugin's `build` and before their `cleanup` (where `crash`
/// takes the schedule lists over), so add it last.
pub struct StallProbePlugin;

impl Plugin for StallProbePlugin {
    fn build(&self, _: &mut App) {}

    fn finish(&self, app: &mut App) {
        let main = app.world().resource::<MainScheduleOrder>().labels.clone();
        let fixed = app.world().resource::<FixedMainScheduleOrder>().labels.clone();
        let (n, m) = (main.len().min(250), fixed.len().min(250));
        // Rebuilt in place (an interned label never equals itself through `insert_before`'s `dyn` compare).
        let interleave = |labels: &[InternedScheduleLabel], k: usize, mark: &dyn Fn(usize) -> InternedScheduleLabel| {
            let mut out: Vec<InternedScheduleLabel> = vec![];
            for (i, l) in labels.iter().enumerate() {
                if i < k {
                    out.push(mark(i));
                }
                out.push(*l);
                if i + 1 == k {
                    out.push(mark(k));
                }
            }
            out
        };
        app.world_mut().resource_mut::<MainScheduleOrder>().labels = interleave(&main, n, &|i| Mark(i as u8).intern());
        app.world_mut().resource_mut::<FixedMainScheduleOrder>().labels = interleave(&fixed, m, &|j| FixedMark(j as u8).intern());
        for i in 0..=n {
            app.add_systems(Mark(i as u8), move |w: &mut World| w.resource_mut::<Probe>().mark(i));
            app.edit_schedule(Mark(i as u8), |s| {
                s.set_executor(SingleThreadedExecutor::new());
            });
        }
        for j in 0..=m {
            app.add_systems(FixedMark(j as u8), move |w: &mut World| w.resource_mut::<Probe>().fixed_mark(j));
            app.edit_schedule(FixedMark(j as u8), |s| {
                s.set_executor(SingleThreadedExecutor::new());
            });
        }
        let threshold = threshold_ms();
        app.insert_resource(Probe {
            main: main.iter().take(n).map(label_name).collect(),
            fixed: fixed.iter().take(m).map(label_name).collect(),
            at: vec![None; n + 1],
            fixed_at: None,
            fixed_ms: vec![0.0; m],
            ticks: 0,
            end: None,
            threshold,
        });
        info!("stall probe: on, frames over {threshold:.0} ms are broken down by schedule ({n} frame, {m} fixed-tick schedules)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_marks_every_schedule_and_logs_a_long_frame() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(StallProbePlugin);
        app.add_systems(Update, |mut n: Local<u32>| {
            *n += 1;
            if *n == 3 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        app.finish();
        app.cleanup();
        app.world_mut().resource_mut::<Probe>().threshold = 2.0;
        for _ in 0..4 {
            app.update();
        }
        let p = app.world().resource::<Probe>();
        assert!(p.main.iter().any(|n| n == "Update"), "{:?}", p.main);
        assert!(p.end.is_some());
        let order = &app.world().resource::<MainScheduleOrder>().labels;
        assert_eq!(order.len(), 2 * p.main.len() + 1);
        assert_eq!(order[0], Mark(0).intern());
    }

    #[test]
    fn cpu_summary_reads_deltas() {
        let a = Cpu { thread_user: 0, thread_kernel: 0, proc_user: 0, proc_kernel: 0, sys_idle: 0, sys_total: 0, page_faults: 5 };
        let b = Cpu { thread_user: 20_000, thread_kernel: 10_000, proc_user: 100_000, proc_kernel: 0, sys_idle: 250, sys_total: 1000, page_faults: 9 };
        let (t, tk, p, pk, busy, f) = summary(&a, &b);
        assert_eq!((t, tk, p, pk, f), (3.0, 1.0, 10.0, 0.0, 4));
        assert!((busy - 75.0).abs() < 1e-9);
    }
}
