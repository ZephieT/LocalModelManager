//! Windows reports separate GPU memory counters for each PID and adapter LUID.

use std::collections::HashMap;
#[cfg(windows)]
use windows_sys::Win32::System::Performance::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuMemory {
    pub dedicated: u64,
    pub shared: u64,
}

/// Dedicated memory left in `budget`, 0 when unknown. The processes' use of all cards counts
/// together, so with several cards this is too low rather than too high.
pub(crate) fn free(by_pid: &HashMap<u32, GpuMemory>, budget: u64) -> u64 {
    let used = by_pid.values().fold(0u64, |sum, m| sum.saturating_add(m.dedicated));
    if used == 0 {
        return 0;
    }
    budget.saturating_sub(used)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn add_instance(totals: &mut HashMap<u32, GpuMemory>, name: &str, value: i64, shared: bool) {
    let Some((pid, _)) = name.strip_prefix("pid_").and_then(|s| s.split_once("_luid_")) else {
        return;
    };
    if let (Ok(pid), Ok(bytes)) = (pid.parse::<u32>(), u64::try_from(value)) {
        let entry = totals.entry(pid).or_default();
        if shared {
            entry.shared = entry.shared.saturating_add(bytes);
        } else {
            entry.dedicated = entry.dedicated.saturating_add(bytes);
        }
    }
}

/// Parses an adapter LUID instance name such as `luid_0x00000000_0x00012508_phys_0`.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_luid(name: &str) -> Option<(i32, u32)> {
    let rest = name.strip_prefix("luid_")?;
    let mut parts = rest.split('_');
    let hi = parts.next()?.strip_prefix("0x")?;
    let lo = parts.next()?.strip_prefix("0x")?;
    let hi = u32::from_str_radix(hi, 16).ok()? as i32;
    let lo = u32::from_str_radix(lo, 16).ok()?;
    Some((hi, lo))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn add_adapter_instance(totals: &mut HashMap<(i32, u32), u64>, name: &str, value: i64) {
    let Some(luid) = parse_luid(name) else {
        return;
    };
    if let Ok(bytes) = u64::try_from(value) {
        let entry = totals.entry(luid).or_default();
        *entry = entry.saturating_add(bytes);
    }
}

/// Read one snapshot of both dedicated and shared GPU memory for all processes.
/// Both counters are gauges, so a single collection suffices.
#[cfg(windows)]
pub(crate) fn by_pid() -> HashMap<u32, GpuMemory> {
    use std::ptr::{null, null_mut};

    let mut query = null_mut();
    let mut dedicated = null_mut();
    let mut shared = null_mut();
    let dedicated_path = windows_sys::s!(r"\GPU Process Memory(*)\Dedicated Usage");
    let shared_path = windows_sys::s!(r"\GPU Process Memory(*)\Shared Usage");
    // SAFETY: PDH owns both counters until the query is closed. Paths are static
    // NUL-terminated strings and all output pointers refer to live locals.
    unsafe {
        if PdhOpenQueryA(null(), 0, &mut query) != 0 {
            return HashMap::new();
        }
        let has_ded = PdhAddEnglishCounterA(query, dedicated_path, 0, &mut dedicated) == 0;
        let has_shd = PdhAddEnglishCounterA(query, shared_path, 0, &mut shared) == 0;
        let mut totals = HashMap::new();
        if (has_ded || has_shd) && PdhCollectQueryData(query) == 0 {
            if has_ded {
                read_counter(dedicated, |name, val| add_instance(&mut totals, name, val, false));
            }
            if has_shd {
                read_counter(shared, |name, val| add_instance(&mut totals, name, val, true));
            }
        }
        PdhCloseQuery(query);
        totals
    }
}

/// Read current dedicated VRAM in use across all processes, grouped by adapter LUID.
#[cfg(windows)]
pub(crate) fn adapter_dedicated_by_luid() -> HashMap<(i32, u32), u64> {
    use std::ptr::{null, null_mut};

    let mut query = null_mut();
    let mut counter = null_mut();
    let path = windows_sys::s!(r"\GPU Adapter Memory(*)\Dedicated Usage");
    // SAFETY: PDH owns the counter until the query is closed. The path is a
    // static NUL-terminated string and all output pointers refer to live locals.
    unsafe {
        if PdhOpenQueryA(null(), 0, &mut query) != 0 {
            return HashMap::new();
        }
        let mut totals = HashMap::new();
        if PdhAddEnglishCounterA(query, path, 0, &mut counter) == 0 && PdhCollectQueryData(query) == 0 {
            read_counter(counter, |name, val| add_adapter_instance(&mut totals, name, val));
        }
        PdhCloseQuery(query);
        totals
    }
}

/// The counter must belong to an open query with a collected sample.
#[cfg(windows)]
unsafe fn read_counter(counter: PDH_HCOUNTER, mut visit: impl FnMut(&str, i64)) {
    let mut size = 0;
    let mut count = 0;
    if PdhGetRawCounterArrayA(counter, &mut size, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA {
        return;
    }
    // PDH stores both the aligned items and their NUL-terminated names in this buffer.
    let len = (size as usize).div_ceil(size_of::<PDH_RAW_COUNTER_ITEM_A>());
    let mut items = vec![PDH_RAW_COUNTER_ITEM_A::default(); len];
    if PdhGetRawCounterArrayA(counter, &mut size, &mut count, items.as_mut_ptr()) != 0 {
        return;
    }
    for item in items.iter().take(count as usize) {
        if item.szName.is_null() || !matches!(item.RawValue.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
            continue;
        }
        if let Ok(name) = std::ffi::CStr::from_ptr(item.szName.cast()).to_str() {
            visit(name, item.RawValue.FirstValue);
        }
    }
}

#[test]
fn sums_adapters_by_pid_and_distinguishes_zero_from_missing() {
    let mut totals = HashMap::new();
    add_instance(&mut totals, "pid_42_luid_0x0_0x1_phys_0", 5 << 30, false);
    add_instance(&mut totals, "pid_42_luid_0x0_0x2_phys_0", 2 << 30, false);
    add_instance(&mut totals, "pid_42_luid_0x0_0x1_phys_0", 1 << 30, true);
    add_instance(&mut totals, "pid_420_luid_0x0_0x1_phys_0", 0, false);
    add_instance(&mut totals, "pid_77_luid_0x0_0x1_phys_0", -1, false);
    add_instance(&mut totals, "_Total", 7 << 30, false);
    assert_eq!(
        totals,
        HashMap::from([(42, GpuMemory { dedicated: 7 << 30, shared: 1 << 30 }), (420, GpuMemory { dedicated: 0, shared: 0 }),])
    );
}

#[test]
fn parses_and_sums_adapter_luid_usage() {
    let mut totals = HashMap::new();
    add_adapter_instance(&mut totals, "luid_0x00000000_0x00012508_phys_0", 12 << 30);
    add_adapter_instance(&mut totals, "luid_0x00000000_0x00012508_phys_1", 1 << 30);
    add_adapter_instance(&mut totals, "luid_0xFFFFFFFF_0x00000010_phys_0", 512 << 20);
    add_adapter_instance(&mut totals, "_Total", 20 << 30);
    assert_eq!(totals, HashMap::from([((0, 0x12508), 13 << 30), ((-1, 0x10), 512 << 20)]));
}

#[test]
fn free_memory_counts_every_process_and_is_zero_when_unknown() {
    let used = |gib: &[u64]| gib.iter().enumerate().map(|(i, g)| (i as u32, GpuMemory { dedicated: g << 30, shared: 4 << 30 })).collect();
    assert_eq!(free(&used(&[8, 3]), 16 << 30), 5 << 30);
    assert_eq!(free(&used(&[12, 9]), 16 << 30), 0);
    assert_eq!(free(&HashMap::new(), 16 << 30), 0);
}
