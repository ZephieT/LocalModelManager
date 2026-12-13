//! Advisory single-adapter estimate. DXGI reports a per-process budget,
//! not the amount of physical memory free on the whole machine.
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Adapter {
    name: String,
    total_bytes: u64,
    budget_bytes: u64,
}

#[cfg(not(windows))]
pub fn adapter() -> Option<Adapter> {
    None
}

#[cfg(windows)]
pub fn adapter() -> Option<Adapter> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Dxgi::*;

    // SAFETY: COM handles are scoped to this call, and info is writable for
    // the duration of QueryVideoMemoryInfo. Only owned values escape.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut best: Option<Adapter> = None;
        for index in 0.. {
            let Ok(device) = factory.EnumAdapters1(index) else { break };
            let Ok(desc) = device.GetDesc1() else { continue };
            let total_bytes = desc.DedicatedVideoMemory as u64;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || total_bytes < 1 << 30 {
                continue;
            }
            let Ok(device) = device.cast::<IDXGIAdapter3>() else { continue };
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if device.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).is_err() || info.Budget == 0 {
                continue;
            }
            let budget_bytes = total_bytes.min(info.Budget).saturating_sub(512 << 20);
            if best.as_ref().is_none_or(|old| budget_bytes > old.budget_bytes) {
                let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
                best = Some(Adapter { name, total_bytes, budget_bytes });
            }
        }
        best
    }
}

#[derive(Serialize)]
pub(crate) struct Estimate {
    adapter: Adapter,
    estimated_bytes: u64,
    suggested_layers: u64,
    layers: u64,
    over_budget: bool,
}

impl Adapter {
    pub(crate) fn estimate(self, weights: u64, full_bytes: u64, layers: u64, requested: Option<u64>) -> Option<Estimate> {
        if layers == 0 || weights == 0 || full_bytes < weights {
            return None;
        }
        // Reserve the entire KV, draft, projection and overhead estimate. Only
        // scale main weights; layer sizes vary and offload may include output.
        let fixed = full_bytes - weights;
        let per_layer = weights.div_ceil(layers);
        let suggested_layers = if full_bytes <= self.budget_bytes { layers } else { self.budget_bytes.saturating_sub(fixed) / per_layer };
        let count = requested.unwrap_or(layers).min(layers);
        let estimated_bytes = fixed.saturating_add(count.saturating_mul(per_layer).min(weights));
        let over_budget = count > 0 && estimated_bytes > self.budget_bytes;
        Some(Estimate { adapter: self, estimated_bytes, suggested_layers, layers, over_budget })
    }
}

#[test]
fn reserve_non_weight_allocations_before_suggesting_layers() {
    let gpu = Adapter { name: "test".into(), total_bytes: 8 << 30, budget_bytes: 6 << 30 };
    let full = gpu.clone().estimate(8 << 30, 10 << 30, 32, None).unwrap();
    assert!(full.over_budget);
    assert_eq!(full.suggested_layers, 16);
    let partial = gpu.clone().estimate(8 << 30, 10 << 30, 32, Some(16)).unwrap();
    assert_eq!(partial.estimated_bytes, 6 << 30);
    assert!(!partial.over_budget);
    assert_eq!(gpu.clone().estimate(8 << 30, 15 << 30, 32, Some(99)).unwrap().suggested_layers, 0);
    assert!(gpu.estimate(1, 2, 0, None).is_none());
}
