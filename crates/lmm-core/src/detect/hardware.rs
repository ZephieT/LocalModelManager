use serde::Serialize;
use sysinfo::System;

#[derive(Debug, Clone, Serialize)]
pub struct Hardware {
    pub os: String,
    pub os_version: Option<String>,
    pub arch: String,
    pub cpu: String,
    pub cpu_cores: usize,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    /// True on Apple silicon, where GPU and CPU share one memory pool.
    pub unified_memory: bool,
    pub gpu: Option<super::gpu::Adapter>,
}

pub fn detect_hardware() -> Hardware {
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_all();
    let cpu = sys.cpus().first().map(|c| c.brand().trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".into());
    Hardware {
        os: std::env::consts::OS.into(),
        os_version: System::long_os_version(),
        arch: std::env::consts::ARCH.into(),
        cpu,
        cpu_cores: sys.cpus().len(),
        total_memory_bytes: sys.total_memory(),
        available_memory_bytes: available(&sys),
        unified_memory: cfg!(all(target_os = "macos", target_arch = "aarch64")),
        gpu: super::gpu::adapter(),
    }
}

pub fn available_memory() -> u64 {
    let mut sys = System::new();
    sys.refresh_memory();
    available(&sys)
}

/// Resident app memory, wired memory and physical compressor storage. Inactive
/// anonymous pages still count, while file cache and purgeable pages do not.
#[cfg(target_os = "macos")]
pub fn used_memory() -> Option<u64> {
    // Keep one host send right for the lifetime of the process.
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    #[allow(deprecated)]
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: the zeroed struct is a valid output buffer for HOST_VM_INFO64.
    // The count is in integer_t units. Older kernels can return a shorter struct.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::host_statistics64(host, libc::HOST_VM_INFO64, (&raw mut stats).cast(), &mut count) };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    let app = stats.internal_page_count.saturating_sub(stats.purgeable_count);
    let pages = u64::from(app) + u64::from(stats.wire_count) + u64::from(stats.compressor_page_count);
    Some(pages * page_size)
}

#[cfg(not(target_os = "macos"))]
pub fn used_memory() -> Option<u64> {
    let mut sys = System::new();
    sys.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
    (sys.total_memory() > 0).then(|| sys.used_memory())
}

/// Memory a new process can take without pushing others out, the same
/// figure the sidebar shows as total minus used. 0 means unknown.
///
/// On macOS sysinfo subtracts the compressor's page count from free plus
/// inactive pages, which drops to zero once a loaded model has pushed a few
/// GiB into the compressor, and the old fallback then showed free pages
/// alone, often 0.1 GiB on a healthy Mac. Total minus Activity Monitor's
/// "Memory Used" counts free pages, file cache and purgeable memory instead.
fn available(sys: &System) -> u64 {
    #[cfg(target_os = "macos")]
    let used = used_memory();
    #[cfg(not(target_os = "macos"))]
    let used = (sys.total_memory() > 0).then(|| sys.used_memory());
    available_from(sys.total_memory(), used, sys.available_memory())
}

/// Prefer total minus used. Otherwise take the OS's own available count.
/// Free pages are left out: they understate what can be reclaimed.
fn available_from(total: u64, used: Option<u64>, os_available: u64) -> u64 {
    match used {
        Some(used) if total > 0 && used < total => total - used,
        _ => os_available,
    }
}

/// Memory is nearly gone: under 5% of total remains. On Apple silicon the OS
/// pressure level must also be raised, because inactive app pages still count
/// as used there and the system compresses them before anything slows down.
pub fn memory_low(total: u64, available: u64, pressure: Pressure, unified: bool) -> bool {
    // 0 means the OS didn't tell us; say nothing rather than raise a false alarm.
    if total == 0 || available == 0 || available >= total / 20 {
        return false;
    }
    !unified || pressure != Pressure::Normal
}

/// VM pressure takes file cache reclamation into account. A low free-page
/// count alone is common even on a healthy Mac.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}

pub fn memory_pressure() -> Pressure {
    #[cfg(target_os = "macos")]
    {
        let mut level = 0u32;
        let mut len = std::mem::size_of_val(&level);
        // SAFETY: the name is NUL-terminated, output is a u32 of the supplied
        // length, and no new value is passed. Keep the configured budget if unavailable.
        let result = unsafe {
            libc::sysctlbyname(c"kern.memorystatus_vm_pressure_level".as_ptr(), (&raw mut level).cast(), &mut len, std::ptr::null_mut(), 0)
        };
        if result == 0 && len == std::mem::size_of_val(&level) {
            match level {
                2 => return Pressure::Warning,
                4 => return Pressure::Critical,
                _ => {}
            }
        }
    }
    Pressure::Normal
}

#[cfg(test)]
mod tests {
    use super::*;
    const GIB: u64 = 1 << 30;

    #[test]
    fn available_is_total_minus_used() {
        // A 24 GiB Mac with 21.3 GiB used, where the OS count fell to zero.
        let used = 21 * GIB + 3 * GIB / 10;
        assert_eq!(available_from(24 * GIB, Some(used), 0), 24 * GIB - used);
    }

    #[test]
    fn available_falls_back_to_os_count() {
        assert_eq!(available_from(24 * GIB, None, 5 * GIB), 5 * GIB);
        assert_eq!(available_from(24 * GIB, Some(25 * GIB), 5 * GIB), 5 * GIB);
        assert_eq!(available_from(0, Some(GIB), 0), 0);
    }

    #[test]
    fn low_memory_needs_pressure_on_unified_memory() {
        let total = 24 * GIB;
        assert!(!memory_low(total, 2 * GIB, Pressure::Warning, true));
        assert!(!memory_low(total, GIB, Pressure::Normal, true));
        assert!(memory_low(total, GIB, Pressure::Warning, true));
        assert!(memory_low(total, GIB, Pressure::Critical, true));
        assert!(memory_low(total, GIB, Pressure::Normal, false));
        assert!(!memory_low(total, 0, Pressure::Critical, false));
        assert!(!memory_low(0, GIB, Pressure::Critical, false));
    }
}
