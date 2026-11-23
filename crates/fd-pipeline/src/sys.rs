//! What the driver asks the operating system for its own measurements: CPU time and peak memory.
//! Linux only (`/proc`); elsewhere the figures are reported as unknown.

use std::fs;

/// CPU time consumed so far by every live thread of this process, in nanoseconds.
///
/// Sums `/proc/self/task/*/schedstat` (nanosecond resolution). The driver's thread pool lives as
/// long as its session, so the difference of two readings around a run is the CPU time of the
/// run (an underestimate if other threads of the process exit in between).
pub fn process_cpu_nanos() -> Option<u64> {
    let mut total = 0u64;
    let mut seen = false;
    for entry in fs::read_dir("/proc/self/task").ok()? {
        let path = entry.ok()?.path().join("schedstat");
        // A thread may exit between the listing and the read.
        let Ok(text) = fs::read_to_string(path) else { continue };
        if let Some(nanos) = text.split_whitespace().next().and_then(|field| field.parse::<u64>().ok()) {
            total += nanos;
            seen = true;
        }
    }
    seen.then_some(total)
}

/// The peak resident set size of this process so far, in bytes (`VmHWM`).
pub fn peak_rss_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kib = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    Some(kib * 1024)
}

/// The resident memory of this process now: (anonymous, file-backed) bytes (`RssAnon`,
/// `RssFile`).
pub fn rss_now() -> Option<(u64, u64)> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = status.lines().find(|line| line.starts_with(name))?;
        Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
    };
    Some((field("RssAnon:")?, field("RssFile:")?))
}

/// Gives the allocator's free memory back to the system (glibc's `malloc_trim`): what a
/// worker freed after a huge function stays in its thread's heap otherwise, where the other
/// threads cannot use it, and counts in the resident memory until the end of the run.
pub fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` takes no pointer and only returns free pages of the allocator's own
    // heaps to the system; it is thread-safe.
    #[allow(unsafe_code)]
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_are_plausible_on_linux() {
        if !cfg!(target_os = "linux") {
            return;
        }
        let before = process_cpu_nanos().expect("schedstat");
        let mut x = 0u64;
        for i in 0..20_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        std::hint::black_box(x);
        let after = process_cpu_nanos().expect("schedstat");
        assert!(after >= before);
        assert!(peak_rss_bytes().expect("VmHWM") > 100 * 1024);
    }
}
