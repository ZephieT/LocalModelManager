//! Advisory single-adapter estimate. DXGI reports a per-process budget,
//! not the amount of physical memory free on the whole machine.
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Adapter {
    name: String,
    total_bytes: u64,
    budget_bytes: u64,
    #[serde(skip)]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) luid: Option<(i32, u32)>,
}

impl Adapter {
    pub(crate) fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }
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
                let luid = Some((desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart));
                best = Some(Adapter { name, total_bytes, budget_bytes, luid });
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
    /// Dedicated VRAM currently used by other processes on this adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    other_used_bytes: Option<u64>,
    /// Remaining dedicated VRAM budget after subtracting other processes' usage.
    #[serde(skip_serializing_if = "Option::is_none")]
    available_bytes: Option<u64>,
    /// Smaller context length that fits in dedicated VRAM without offloading layers.
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested_ctx: Option<u64>,
    /// Quantized KV cache type (e.g. "q8_0") that fits the current context in VRAM.
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested_cache_type: Option<&'static str>,
}

impl Estimate {
    /// What the launch needs, what there is for it, and whether that is too little.
    pub(crate) fn verdict(&self) -> (u64, u64, bool) {
        (self.estimated_bytes, self.available_bytes.unwrap_or(self.adapter.budget_bytes), self.over_budget)
    }
}

impl Adapter {
    #[cfg(test)]
    pub(crate) fn for_tests(budget_bytes: u64) -> Self {
        Self { name: "test".into(), total_bytes: budget_bytes, budget_bytes, luid: None }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn estimate(self, weights: u64, full_bytes: u64, layers: u64, requested: Option<u64>) -> Option<Estimate> {
        self.estimate_with_live(weights, full_bytes, layers, requested, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn estimate_with_live(
        self,
        weights: u64,
        full_bytes: u64,
        layers: u64,
        requested: Option<u64>,
        other_used: Option<u64>,
        suggested_ctx: Option<u64>,
        suggested_cache_type: Option<&'static str>,
    ) -> Option<Estimate> {
        if layers == 0 || weights == 0 || full_bytes < weights {
            return None;
        }
        let available = other_used.map(|u| self.budget_bytes.saturating_sub(u));
        let limit = available.unwrap_or(self.budget_bytes);
        // Reserve the entire KV, draft, projection and overhead estimate. Only
        // scale main weights; layer sizes vary and offload may include output.
        let fixed = full_bytes - weights;
        let per_layer = weights.div_ceil(layers);
        let suggested_layers = if full_bytes <= limit { layers } else { limit.saturating_sub(fixed) / per_layer };
        let count = requested.unwrap_or(layers).min(layers);
        let estimated_bytes = fixed.saturating_add(count.saturating_mul(per_layer).min(weights));
        let over_budget = count > 0 && estimated_bytes > limit;
        Some(Estimate {
            adapter: self,
            estimated_bytes,
            suggested_layers,
            layers,
            over_budget,
            other_used_bytes: other_used.filter(|&u| u > 0),
            available_bytes: available,
            suggested_ctx: over_budget.then_some(suggested_ctx).flatten(),
            suggested_cache_type: over_budget.then_some(suggested_cache_type).flatten(),
        })
    }
}

#[test]
fn reserve_non_weight_allocations_before_suggesting_layers() {
    let gpu = Adapter { name: "test".into(), total_bytes: 8 << 30, budget_bytes: 6 << 30, luid: None };
    let full = gpu.clone().estimate(8 << 30, 10 << 30, 32, None).unwrap();
    assert!(full.over_budget);
    assert_eq!(full.suggested_layers, 16);
    let partial = gpu.clone().estimate(8 << 30, 10 << 30, 32, Some(16)).unwrap();
    assert_eq!(partial.estimated_bytes, 6 << 30);
    assert!(!partial.over_budget);
    assert_eq!(gpu.clone().estimate(8 << 30, 15 << 30, 32, Some(99)).unwrap().suggested_layers, 0);
    assert!(gpu.clone().estimate(1, 2, 0, None).is_none());

    // Live VRAM used by other apps lowers the effective budget and surfaces suggested_ctx / cache type.
    let live = gpu.estimate_with_live(4 << 30, 5 << 30, 32, None, Some(2 << 30), Some(32768), Some("q8_0")).unwrap();
    assert!(live.over_budget);
    assert_eq!(live.available_bytes, Some(4 << 30));
    assert_eq!(live.other_used_bytes, Some(2 << 30));
    assert_eq!(live.suggested_ctx, Some(32768));
    assert_eq!(live.suggested_cache_type, Some("q8_0"));
    assert_eq!(live.suggested_layers, 24);
}
