//! Small operating-system helpers: process CPU time, memory, the monotonic clock, OS version.

#[cfg(windows)]
pub use crate::platform::system::{calibrate_cycles_per_second, process_cycles};
pub use crate::platform::system::{monotonic_hns, process_cpu_seconds, working_set_bytes};

/// Number of logical processors.
pub fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Operating system description.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OsInfo {
    /// Product name.
    pub name: String,
    /// Marketing version.
    pub version: String,
    /// Build (kernel) version.
    pub build: String,
    /// Long description.
    pub long_version: String,
}

/// Describe the operating system.
pub fn os_info() -> OsInfo {
    OsInfo {
        name: sysinfo::System::name().unwrap_or_default(),
        version: sysinfo::System::os_version().unwrap_or_default(),
        build: sysinfo::System::kernel_version().unwrap_or_default(),
        long_version: sysinfo::System::long_os_version().unwrap_or_default(),
    }
}

/// Milliseconds since the Unix epoch.
pub fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
