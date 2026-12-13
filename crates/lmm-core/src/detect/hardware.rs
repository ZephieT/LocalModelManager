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

/// Some systems report 0 for "available" memory; fall back to free memory,
/// then to total minus used. 0 still means unknown.
fn available(sys: &System) -> u64 {
    [sys.available_memory(), sys.free_memory(), sys.total_memory().saturating_sub(sys.used_memory())]
        .into_iter()
        .find(|v| *v > 0)
        .unwrap_or(0)
}

/// VM pressure takes file cache reclamation into account. A low free-page
/// count alone is common even on a healthy Mac.
#[derive(Clone, Copy, PartialEq, Eq)]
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
