//! The bench's measurements: latency percentiles, the process memory
//! footprint read from inside the process, and the host line.
//!
//! Why: the owner compares the backends on the same host, against a 75 MiB
//! idle and a 150 MiB active goal, with no new dependency.
//! What: [`Stats`] (nearest-rank p50 and p95); [`Mem::sample`] (peak RSS
//! by [`PEAK_METHOD`], plus the macOS physical footprint from
//! `proc_pid_rusage`, or `VmRSS`/`VmHWM` from `/proc/self/status` on
//! Linux); [`reset_peak`]; [`host`] (OS, release, machine, CPU, logical CPUs, memory).
//! Test: run time only; this is a bench.

use std::ffi::CStr;
use std::time::Duration;

/// Latency samples of one operation.
pub struct Stats(Vec<Duration>);

impl Stats {
    /// The samples, sorted.
    pub fn new(mut v: Vec<Duration>) -> Self {
        v.sort_unstable();
        Self(v)
    }

    /// The nearest-rank percentile `p` (0..=100), in milliseconds.
    pub fn pct_ms(&self, p: usize) -> f64 {
        if self.0.is_empty() {
            return 0.0;
        }
        let rank = (p * self.0.len()).div_ceil(100).clamp(1, self.0.len());
        self.0[rank - 1].as_secs_f64() * 1e3
    }
}

/// One memory sample, in bytes; `None` where the host has no such figure.
#[derive(Debug, Clone, Copy)]
pub struct Mem {
    /// The judged peak resident set of this process image: `ru_maxrss` on
    /// macOS, `VmHWM` on Linux (see [`PEAK_METHOD`]).
    pub peak_rss: Option<u64>,
    /// `getrusage(RUSAGE_SELF).ru_maxrss` as bytes, for reference. On Linux
    /// it keeps the pre-exec peak of the fork, so it is not judged there.
    pub rusage_maxrss: Option<u64>,
    /// The current physical footprint (macOS) or `VmRSS` (Linux).
    pub now: Option<u64>,
    /// The lifetime peak footprint (macOS) or `VmHWM` (Linux).
    pub peak: Option<u64>,
}

/// How [`Mem::peak_rss`] is read, printed with every memory figure.
#[cfg(target_os = "macos")]
pub const PEAK_METHOD: &str = "macOS: getrusage ru_maxrss (bytes) of an exec'd child that only \
    loads and refreshes; footprint from proc_pid_rusage(RUSAGE_INFO_V4)";
/// How [`Mem::peak_rss`] is read, printed with every memory figure.
#[cfg(not(target_os = "macos"))]
pub const PEAK_METHOD: &str = "Linux: VmHWM from /proc/self/status of an exec'd child \
    (a fresh address space), reset with clear_refs=5 at child start; \
    getrusage ru_maxrss (KiB) shown for reference only";

impl Mem {
    /// Samples the process now.
    pub fn sample() -> Self {
        let (now, peak) = footprint();
        let rusage_maxrss = max_rss();
        let peak_rss = if cfg!(target_os = "macos") {
            rusage_maxrss
        } else {
            peak
        };
        Self {
            peak_rss,
            rusage_maxrss,
            now,
            peak,
        }
    }
}

/// Resets the peak resident set where the kernel allows it (Linux:
/// `echo 5 > /proc/self/clear_refs` resets `VmHWM`); `false` elsewhere or
/// when the write fails.
pub fn reset_peak() -> bool {
    cfg!(target_os = "linux") && std::fs::write("/proc/self/clear_refs", "5").is_ok()
}

fn max_rss() -> Option<u64> {
    // SAFETY: `rusage` is plain integers, so all-zero is a valid value.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is a valid, writable `rusage` for the call.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut ru) } != 0 {
        return None;
    }
    let v = u64::try_from(ru.ru_maxrss).ok()?;
    // macOS reports bytes; Linux reports KiB.
    Some(if cfg!(target_os = "macos") {
        v
    } else {
        v * 1024
    })
}

#[cfg(target_os = "macos")]
fn footprint() -> (Option<u64>, Option<u64>) {
    // SAFETY: `rusage_info_v4` is plain integers, so all-zero is valid.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let Ok(pid) = libc::c_int::try_from(std::process::id()) else {
        return (None, None);
    };
    // SAFETY: `info` is a `rusage_info_v4`, the struct the V4 flavor
    // writes; the call takes it as a `rusage_info_t *`.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V4,
            (&raw mut info).cast::<libc::rusage_info_t>(),
        )
    };
    if rc != 0 {
        return (None, None);
    }
    (
        Some(info.ri_phys_footprint),
        Some(info.ri_lifetime_max_phys_footprint),
    )
}

#[cfg(target_os = "linux")]
fn footprint() -> (Option<u64>, Option<u64>) {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return (None, None);
    };
    let field = |name: &str| {
        let rest = text.lines().find_map(|l| l.strip_prefix(name))?;
        let kib: u64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kib * 1024)
    };
    (field("VmRSS:"), field("VmHWM:"))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn footprint() -> (Option<u64>, Option<u64>) {
    (None, None)
}

/// The text of a NUL-terminated `c_char` array.
fn c_text(chars: &[libc::c_char]) -> String {
    // SAFETY: uname fills each field with a NUL-terminated string.
    unsafe { CStr::from_ptr(chars.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(target_os = "macos")]
fn sysctl(name: &CStr) -> Option<Vec<u8>> {
    let mut len: libc::size_t = 0;
    // SAFETY: a null buffer asks for the value's length only.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` holds `len` writable bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then(|| {
        buf.truncate(len);
        buf
    })
}

#[cfg(target_os = "macos")]
fn cpu_and_mem() -> (Option<String>, Option<u64>) {
    let cpu = sysctl(c"machdep.cpu.brand_string").map(|b| {
        String::from_utf8_lossy(&b)
            .trim_end_matches('\0')
            .to_owned()
    });
    let mem = sysctl(c"hw.memsize").and_then(|b| Some(u64::from_ne_bytes(b.try_into().ok()?)));
    (cpu, mem)
}

#[cfg(not(target_os = "macos"))]
fn cpu_and_mem() -> (Option<String>, Option<u64>) {
    let cpu = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|t| {
        let line = t.lines().find(|l| l.starts_with("model name"))?;
        Some(line.split_once(':')?.1.trim().to_owned())
    });
    let mem = std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
        let rest = t.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
        let kib: u64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kib * 1024)
    });
    (cpu, mem)
}

/// `"<os> <release> <machine> | <cpu> | <n> logical CPUs | <mem> GiB RAM"`.
pub fn host() -> String {
    // SAFETY: `utsname` is plain `c_char` arrays, so all-zero is valid.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `u` is a valid, writable `utsname`.
    let os = if unsafe { libc::uname(&raw mut u) } == 0 {
        format!(
            "{} {} {}",
            c_text(&u.sysname),
            c_text(&u.release),
            c_text(&u.machine)
        )
    } else {
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
    };
    let (cpu, mem) = cpu_and_mem();
    let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    let mem = mem.map_or_else(
        || "? GiB".to_owned(),
        |b| format!("{:.0} GiB", b as f64 / GIB),
    );
    let cpu = cpu.unwrap_or_else(|| "unknown CPU".to_owned());
    format!("{os} | {cpu} | {cpus} logical CPUs | {mem} RAM")
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Bytes as MiB.
pub fn mib(b: u64) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}
