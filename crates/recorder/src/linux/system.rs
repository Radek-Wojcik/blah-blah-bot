//! Process CPU time, memory and the monotonic clock.

use rustix::time::{clock_gettime, ClockId, Timespec};

fn seconds(t: Timespec) -> f64 {
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

/// CPU time (user plus kernel) used by this process so far, in seconds.
pub fn process_cpu_seconds() -> f64 {
    seconds(clock_gettime(ClockId::ProcessCPUTime))
}

/// The monotonic clock in 100 ns units: the time base of the timestamps of captured packets.
pub fn monotonic_hns() -> u64 {
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 10_000_000 + t.tv_nsec as u64 / 100
}

/// Value in bytes of a `kB` line of `/proc/self/status`.
fn status_bytes(status: &str, key: &str) -> u64 {
    status
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .map_or(0, |kib| kib * 1024)
}

/// Resident memory of this process: (current, peak) in bytes.
pub fn working_set_bytes() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    (
        status_bytes(&status, "VmRSS"),
        status_bytes(&status, "VmHWM"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_lines_are_read_in_bytes() {
        let status = "Name:\tapp\nVmHWM:\t    2048 kB\nVmRSS:\t    1024 kB\n";
        assert_eq!(status_bytes(status, "VmRSS"), 1024 * 1024);
        assert_eq!(status_bytes(status, "VmHWM"), 2048 * 1024);
        assert_eq!(status_bytes(status, "VmSwap"), 0);
    }

    #[test]
    fn the_clock_runs_in_100_ns_units() {
        let start = monotonic_hns();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let elapsed = monotonic_hns() - start;
        assert!((200_000..20_000_000).contains(&elapsed), "{elapsed}");
    }
}
