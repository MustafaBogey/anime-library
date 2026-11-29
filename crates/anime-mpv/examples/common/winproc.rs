//! Process CPU time and memory, for the examples' measurements.

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_nonpaged: usize,
    quota_nonpaged: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessTimes(h: isize, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn K32GetProcessMemoryInfo(h: isize, counters: *mut MemoryCounters, cb: u32) -> i32;
}

/// Kernel + user CPU time of this process, in seconds.
#[cfg(windows)]
pub fn cpu_seconds() -> f64 {
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: pseudo-handle for this process; four FILETIME-sized outputs.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    (k + u) as f64 / 1e7
}

/// (working set, private bytes) in MiB.
#[cfg(windows)]
pub fn memory_mib() -> (f64, f64) {
    let mut m = MemoryCounters { cb: std::mem::size_of::<MemoryCounters>() as u32, ..Default::default() };
    // SAFETY: the struct is PROCESS_MEMORY_COUNTERS_EX with `cb` set.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) };
    (m.working_set as f64 / 1048576.0, m.private as f64 / 1048576.0)
}

// Unix: getrusage. Only the two leading timevals and ru_maxrss are read; the rest is padding.
#[cfg(unix)]
#[repr(C)]
struct Rusage {
    utime: [i64; 2],
    stime: [i64; 2],
    maxrss: i64,
    _rest: [i64; 13],
}

#[cfg(unix)]
unsafe extern "C" {
    fn getrusage(who: i32, usage: *mut Rusage) -> i32;
}

#[cfg(unix)]
fn rusage() -> Rusage {
    let mut r = Rusage { utime: [0; 2], stime: [0; 2], maxrss: 0, _rest: [0; 13] };
    // SAFETY: RUSAGE_SELF (0) into a struct the size of `struct rusage`.
    unsafe { getrusage(0, &mut r) };
    r
}

/// User + system CPU time of this process, in seconds.
#[cfg(unix)]
pub fn cpu_seconds() -> f64 {
    let r = rusage();
    // tv_usec is 32-bit on macOS (padded to 8): its low half is the value either way
    let tv = |t: [i64; 2]| t[0] as f64 + t[1] as i32 as f64 / 1e6;
    tv(r.utime) + tv(r.stime)
}

/// (peak resident, peak resident) in MiB: getrusage has no current figure or private bytes.
#[cfg(unix)]
pub fn memory_mib() -> (f64, f64) {
    // macOS reports bytes, Linux KiB
    let bytes = rusage().maxrss as f64 * if cfg!(target_os = "macos") { 1.0 } else { 1024.0 };
    (bytes / 1048576.0, bytes / 1048576.0)
}

/// CPU use since the last call, as a percentage of one core.
pub struct CpuMeter {
    last: (std::time::Instant, f64),
}

impl CpuMeter {
    pub fn new() -> Self {
        CpuMeter { last: (std::time::Instant::now(), cpu_seconds()) }
    }
    pub fn sample(&mut self) -> f64 {
        let now = (std::time::Instant::now(), cpu_seconds());
        let wall = now.0.duration_since(self.last.0).as_secs_f64().max(1e-6);
        let pct = (now.1 - self.last.1) / wall * 100.0;
        self.last = now;
        pct
    }
}
