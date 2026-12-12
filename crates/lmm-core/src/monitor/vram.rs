//! Windows reports a separate GPU Process Memory instance for each PID and adapter.

use std::collections::HashMap;
#[cfg(windows)]
use windows_sys::Win32::System::Performance::*;

fn add_instance(totals: &mut HashMap<u32, u64>, name: &str, value: i64) {
    let Some((pid, _)) = name.strip_prefix("pid_").and_then(|s| s.split_once("_luid_")) else {
        return;
    };
    if let (Ok(pid), Ok(bytes)) = (pid.parse::<u32>(), u64::try_from(value)) {
        *totals.entry(pid).or_default() += bytes;
    }
}

/// Read one snapshot for all engines. Dedicated Usage is a gauge, so a single
/// collection suffices. Shared Usage would count system RAM again.
#[cfg(windows)]
pub(super) fn by_pid() -> HashMap<u32, u64> {
    use std::ptr::{null, null_mut};

    let mut query = null_mut();
    let mut counter = null_mut();
    let path = windows_sys::s!(r"\GPU Process Memory(*)\Dedicated Usage");
    // SAFETY: PDH owns the counter until the query is closed. The path is a
    // static NUL-terminated string and all output pointers refer to live locals.
    unsafe {
        if PdhOpenQueryA(null(), 0, &mut query) != 0 {
            return HashMap::new();
        }
        let totals = if PdhAddEnglishCounterA(query, path, 0, &mut counter) == 0 && PdhCollectQueryData(query) == 0 {
            read_counter(counter)
        } else {
            HashMap::new()
        };
        PdhCloseQuery(query);
        totals
    }
}

/// The counter must belong to an open query with a collected sample.
#[cfg(windows)]
unsafe fn read_counter(counter: PDH_HCOUNTER) -> HashMap<u32, u64> {
    let mut totals = HashMap::new();
    let mut size = 0;
    let mut count = 0;
    if PdhGetRawCounterArrayA(counter, &mut size, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA {
        return totals;
    }
    // PDH stores both the aligned items and their NUL-terminated names in this buffer.
    let len = (size as usize).div_ceil(size_of::<PDH_RAW_COUNTER_ITEM_A>());
    let mut items = vec![PDH_RAW_COUNTER_ITEM_A::default(); len];
    if PdhGetRawCounterArrayA(counter, &mut size, &mut count, items.as_mut_ptr()) != 0 {
        return totals;
    }
    for item in items.iter().take(count as usize) {
        if item.szName.is_null() || !matches!(item.RawValue.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
            continue;
        }
        if let Ok(name) = std::ffi::CStr::from_ptr(item.szName.cast()).to_str() {
            add_instance(&mut totals, name, item.RawValue.FirstValue);
        }
    }
    totals
}

#[test]
fn sums_adapters_by_pid_and_distinguishes_zero_from_missing() {
    let mut totals = HashMap::new();
    add_instance(&mut totals, "pid_42_luid_0x0_0x1_phys_0", 5 << 30);
    add_instance(&mut totals, "pid_42_luid_0x0_0x2_phys_0", 2 << 30);
    add_instance(&mut totals, "pid_420_luid_0x0_0x1_phys_0", 0);
    add_instance(&mut totals, "pid_77_luid_0x0_0x1_phys_0", -1);
    add_instance(&mut totals, "_Total", 7 << 30);
    assert_eq!(totals, HashMap::from([(42, 7 << 30), (420, 0)]));
}
