//! Process priority, CPU time and memory for the benchmark (Windows; no-ops elsewhere).

#[derive(Clone, Copy, Default, Debug)]
pub struct Mem {
    pub working_set: u64,
    pub peak_working_set: u64,
    pub private: u64,
    pub peak_private: u64,
}

#[cfg(windows)]
mod imp {
    use super::Mem;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetProcessTimes, GetSystemTimes,
        NORMAL_PRIORITY_CLASS, SetPriorityClass,
    };

    /// Below-normal (or normal) priority for the whole process: onnxruntime's worker threads
    /// inherit it.
    pub fn set_priority(below_normal: bool) -> bool {
        let class = if below_normal { BELOW_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
        // SAFETY: pseudo-handle of our own process.
        unsafe { SetPriorityClass(GetCurrentProcess(), class) != 0 }
    }

    /// Machine-wide (idle, kernel+user) time in seconds summed over all logical CPUs; kernel
    /// time includes idle, so busy = total - idle.
    pub fn system_times() -> (f64, f64) {
        let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut i, mut k, mut u) = (z, z, z);
        // SAFETY: valid out-pointers.
        unsafe { GetSystemTimes(&mut i, &mut k, &mut u) };
        (ft(i) as f64 * 1e-7, (ft(k) + ft(u)) as f64 * 1e-7)
    }

    fn ft(f: FILETIME) -> u64 {
        ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
    }

    /// User + kernel CPU time of this process, in seconds.
    pub fn cpu_secs() -> f64 {
        let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (z, z, z, z);
        // SAFETY: valid out-pointers, our own process.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        (ft(k) + ft(u)) as f64 * 1e-7
    }

    pub fn mem() -> Mem {
        // SAFETY: zeroed POD out-struct with its size set, our own process.
        unsafe {
            let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            m.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
            Mem {
                working_set: m.WorkingSetSize as u64,
                peak_working_set: m.PeakWorkingSetSize as u64,
                private: m.PagefileUsage as u64,
                peak_private: m.PeakPagefileUsage as u64,
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Mem;
    pub fn set_priority(_below_normal: bool) -> bool {
        false
    }
    pub fn system_times() -> (f64, f64) {
        (0.0, 0.0)
    }
    pub fn cpu_secs() -> f64 {
        0.0
    }
    pub fn mem() -> Mem {
        Mem::default()
    }
}

pub use imp::*;
