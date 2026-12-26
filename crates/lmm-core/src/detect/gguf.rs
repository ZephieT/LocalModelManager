//! Minimal GGUF header reader: pulls the scalar metadata we need for the model
//! library and memory estimates, and skips everything else (vocab arrays etc.).

use std::collections::BTreeMap;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{bail, Result};
use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct GgufInfo {
    pub version: u32,
    pub architecture: Option<String>,
    #[serde(skip)]
    pub(crate) reasoning: Option<crate::reasoning::Reasoning>,
    /// Whether the chat template renders tool definitions; None without a template.
    #[serde(skip)]
    pub(crate) template_tools: Option<bool>,
    pub name: Option<String>,
    pub size_label: Option<String>,
    pub file_type: Option<u32>,
    pub context_length: Option<u64>,
    pub block_count: Option<u64>,
    pub embedding_length: Option<u64>,
    pub head_count: Option<u64>,
    pub head_count_kv: Option<u64>,
    pub key_length: Option<u64>,
    pub value_length: Option<u64>,
    pub expert_count: Option<u64>,
    /// Sum of KV heads over all layers when the file lists them per layer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_count_kv_total: Option<u64>,
    /// Layers with at least one KV head, when the file lists them per layer. Hybrid models
    /// write 0 for layers without a KV cache.
    #[serde(skip)]
    pub kv_layers: Option<u64>,
    /// Global and sliding layers can have both different KV head counts and different head widths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swa_kv_heads: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_length_swa: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_length_swa: Option<u64>,
    /// Sliding-window attention size, for models that mix local and global layers.
    pub sliding_window: Option<u64>,
    /// Number of sliding-window layers, when the file says which layers they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swa_layer_count: Option<u64>,
    /// Every n-th layer is global (others sliding-window), as an integer pattern.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swa_pattern: Option<u64>,
    /// Hybrid models (e.g. linear attention): every n-th layer keeps a KV cache.
    pub full_attention_interval: Option<u64>,
    /// How the model turns a text into one vector, as llama.cpp numbers it: 0 not at all,
    /// 1 mean, 2 first token, 3 last token, 4 a rerank score. Chat models don't have it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pooling_type: Option<u64>,
}

impl GgufInfo {
    /// True when the file looks like a speculative-decoding drafter (e.g. DFlash).
    pub fn is_draft(&self) -> bool {
        self.architecture.as_deref().map(|a| a.contains("dflash") || a.contains("eagle") || a.contains("draft")).unwrap_or(false)
    }

    /// True when the model turns texts into vectors.
    pub fn is_embedding(&self) -> bool {
        matches!(self.pooling_type, Some(1..=3))
    }

    /// Bytes of KV cache per token at the given element size (2.0 for f16).
    pub fn kv_bytes_per_token(&self, bytes_per_elem: f64) -> Option<f64> {
        self.kv_bytes_for_windows(1, 1, bytes_per_elem)
    }

    /// (layers with a full KV cache, sliding-window layers). Recurrent layers of hybrid
    /// models keep a small fixed state and are left out.
    pub fn attention_layers(&self) -> Option<(u64, u64)> {
        let l = self.block_count?;
        if let Some(k) = self.full_attention_interval.filter(|k| *k > 0) {
            return Some((l.div_ceil(k), 0));
        }
        if self.sliding_window.is_none() {
            return Some((l, 0));
        }
        if let Some(swa) = self.swa_layer_count {
            return Some((l.saturating_sub(swa), swa.min(l)));
        }
        let n = self.swa_pattern.filter(|n| *n > 0).or_else(|| {
            // Gemma families keep one global layer in six when the file doesn't say.
            self.architecture.as_deref().filter(|a| a.starts_with("gemma")).map(|_| 6)
        });
        match n {
            Some(n) => {
                let full = l.div_ceil(n);
                Some((full, l - full))
            }
            None => Some((l, 0)),
        }
    }

    /// KV cache size for a context length, counting sliding-window and recurrent layers.
    pub fn kv_bytes_for_context(&self, ctx: u64, bytes_per_elem: f64) -> Option<f64> {
        self.kv_bytes_for_windows(ctx, self.sliding_window.unwrap_or(ctx).min(ctx), bytes_per_elem)
    }

    pub fn kv_bytes_for_windows(&self, ctx: u64, window: u64, bytes_per_elem: f64) -> Option<f64> {
        let (full, swa) = self.attention_layers()?;
        let (global_heads, local_heads) = match (self.head_count_kv_total, self.swa_kv_heads) {
            (Some(total), Some(local)) if swa > 0 => ((total - local) as f64, local as f64),
            // The list already leaves out layers without a KV cache, so its sum is the
            // whole count even when `full_attention_interval` also says which layers keep one.
            (Some(total), _) if swa == 0 && self.kv_layers.zip(self.block_count).is_some_and(|(n, l)| n < l) => (total as f64, 0.0),
            _ => {
                let per_layer = match self.head_count_kv_total {
                    Some(total) => total as f64 / self.block_count?.max(1) as f64,
                    None => self.head_count_kv.or(self.head_count)? as f64,
                };
                (full as f64 * per_layer, swa as f64 * per_layer)
            }
        };
        let k = match self.key_length {
            Some(n) => n as f64,
            None => self.embedding_length? as f64 / self.head_count?.max(1) as f64,
        };
        let v = self.value_length.map_or(k, |n| n as f64);
        let local_k = self.key_length_swa.map_or(k, |n| n as f64);
        let local_v = self.value_length_swa.map_or(v, |n| n as f64);
        let global = global_heads * (k + v) * ctx as f64;
        let local = local_heads * (local_k + local_v) * window.min(ctx) as f64;
        Some((global + local) * bytes_per_elem)
    }

    /// llama.cpp `general.file_type` as a quantization name.
    pub fn quant_name(&self) -> Option<&'static str> {
        Some(match self.file_type? {
            0 => "F32",
            1 => "F16",
            2 => "Q4_0",
            3 => "Q4_1",
            7 => "Q8_0",
            8 => "Q5_0",
            9 => "Q5_1",
            10 => "Q2_K",
            11 => "Q3_K_S",
            12 => "Q3_K_M",
            13 => "Q3_K_L",
            14 => "Q4_K_S",
            15 => "Q4_K_M",
            16 => "Q5_K_S",
            17 => "Q5_K_M",
            18 => "Q6_K",
            19 => "IQ2_XXS",
            20 => "IQ2_XS",
            21 => "Q2_K_S",
            22 => "IQ3_XS",
            23 => "IQ3_XXS",
            24 => "IQ1_S",
            25 => "IQ4_NL",
            26 => "IQ3_S",
            27 => "IQ3_M",
            28 => "IQ2_S",
            29 => "IQ2_M",
            30 => "IQ4_XS",
            31 => "IQ1_M",
            32 => "BF16",
            36 => "TQ1_0",
            37 => "TQ2_0",
            38 => "MXFP4",
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
enum Val {
    Uint(u64),
    Int(i64),
    Str(String),
    /// Small integer or boolean arrays (per-layer settings).
    Arr(Vec<i64>),
    Other,
}

struct R<T: Read> {
    inner: T,
}

impl<T: Read> R<T> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0u8; N];
        self.inner.read_exact(&mut b)?;
        Ok(b)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes::<4>()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes::<8>()?))
    }
    fn skip(&mut self, n: u64) -> Result<()> {
        let copied = std::io::copy(&mut (&mut self.inner).take(n), &mut std::io::sink())?;
        if copied != n {
            bail!("unexpected end of file");
        }
        Ok(())
    }
    fn string(&mut self) -> Result<String> {
        let len = self.u64()?;
        if len > 16 * 1024 * 1024 {
            bail!("string too long");
        }
        let mut buf = vec![0u8; len as usize];
        self.inner.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
    fn value(&mut self, ty: u32) -> Result<Val> {
        self.value_at(ty, 0)
    }
    /// `depth` counts arrays inside arrays: a damaged or hostile file could nest them
    /// deep enough to overflow the stack of the scan.
    fn value_at(&mut self, ty: u32, depth: usize) -> Result<Val> {
        Ok(match ty {
            0 => Val::Uint(self.bytes::<1>()?[0] as u64),
            1 => Val::Int(self.bytes::<1>()?[0] as i8 as i64),
            2 => Val::Uint(u16::from_le_bytes(self.bytes::<2>()?) as u64),
            3 => Val::Int(i16::from_le_bytes(self.bytes::<2>()?) as i64),
            4 => Val::Uint(self.u32()? as u64),
            5 => Val::Int(i32::from_le_bytes(self.bytes::<4>()?) as i64),
            6 => {
                self.skip(4)?;
                Val::Other
            }
            7 => Val::Uint(self.bytes::<1>()?[0] as u64),
            8 => Val::Str(self.string()?),
            9 => {
                if depth >= MAX_ARRAY_DEPTH {
                    bail!("GGUF arrays are nested too deeply");
                }
                let elem = self.u32()?;
                let n = self.u64()?;
                if n <= 4096 && matches!(elem, 0 | 1 | 2 | 3 | 4 | 5 | 7 | 10 | 11) {
                    let mut v = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        v.push(match self.value_at(elem, depth + 1)? {
                            Val::Uint(x) => x as i64,
                            Val::Int(x) => x,
                            _ => 0,
                        });
                    }
                    return Ok(Val::Arr(v));
                }
                match fixed_size(elem) {
                    Some(sz) => self.skip(sz.checked_mul(n).ok_or_else(|| anyhow::anyhow!("GGUF array is too large"))?)?,
                    None => {
                        for _ in 0..n {
                            self.value_at(elem, depth + 1)?;
                        }
                    }
                }
                Val::Other
            }
            10 => Val::Uint(self.u64()?),
            11 => Val::Int(self.u64()? as i64),
            12 => {
                self.skip(8)?;
                Val::Other
            }
            t => bail!("unknown GGUF value type {t}"),
        })
    }
}

/// Real files use plain arrays; nothing needs more than a few levels.
const MAX_ARRAY_DEPTH: usize = 8;

fn fixed_size(ty: u32) -> Option<u64> {
    Some(match ty {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        _ => return None,
    })
}

pub fn read_gguf(path: &Path) -> Result<GgufInfo> {
    let file = std::fs::File::open(path)?;
    let mut r = R { inner: BufReader::with_capacity(1 << 16, file) };
    if &r.bytes::<4>()? != b"GGUF" {
        bail!("not a GGUF file");
    }
    let version = r.u32()?;
    if version < 2 {
        bail!("GGUF v{version} is not supported");
    }
    let _tensors = r.u64()?;
    let kv_count = r.u64()?;
    let mut kv: BTreeMap<String, Val> = BTreeMap::new();
    for _ in 0..kv_count {
        let key = r.string()?;
        let ty = r.u32()?;
        let val = r.value(ty)?;
        if !matches!(val, Val::Other) {
            kv.insert(key, val);
        }
    }
    let s = |k: &str| match kv.get(k) {
        Some(Val::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let arch = s("general.architecture");
    let u = |k: &str| -> Option<u64> {
        let full = match &arch {
            Some(a) => format!("{a}.{k}"),
            None => k.to_string(),
        };
        match kv.get(&full).or_else(|| kv.get(k)) {
            Some(Val::Uint(v)) => Some(*v),
            Some(Val::Int(v)) if *v >= 0 => Some(*v as u64),
            _ => None,
        }
    };
    let arr = |k: &str| -> Option<Vec<i64>> {
        let full = match &arch {
            Some(a) => format!("{a}.{k}"),
            None => k.to_string(),
        };
        match kv.get(&full).or_else(|| kv.get(k)) {
            Some(Val::Arr(v)) => Some(v.clone()),
            _ => None,
        }
    };
    let kv_heads_arr = arr("attention.head_count_kv");
    let swa_arr = arr("attention.sliding_window_pattern");
    let swa_kv_heads = match (&kv_heads_arr, &swa_arr) {
        (Some(heads), Some(pattern)) if heads.len() == pattern.len() => {
            Some(heads.iter().zip(pattern).filter(|(_, flag)| **flag != 0).map(|(n, _)| (*n).max(0) as u64).sum())
        }
        _ => None,
    };
    Ok(GgufInfo {
        version,
        swa_kv_heads,
        key_length_swa: u("attention.key_length_swa"),
        value_length_swa: u("attention.value_length_swa"),
        head_count_kv_total: kv_heads_arr.as_ref().map(|v| v.iter().map(|x| (*x).max(0) as u64).sum()),
        kv_layers: kv_heads_arr.as_ref().map(|v| v.iter().filter(|x| **x > 0).count() as u64),
        sliding_window: u("attention.sliding_window"),
        swa_layer_count: swa_arr.as_ref().map(|v| v.iter().filter(|x| **x != 0).count() as u64),
        swa_pattern: u("attention.sliding_window_pattern"),
        full_attention_interval: u("full_attention_interval"),
        pooling_type: u("pooling_type"),
        name: s("general.name"),
        size_label: s("general.size_label"),
        file_type: match kv.get("general.file_type") {
            Some(Val::Uint(v)) => Some(*v as u32),
            _ => None,
        },
        context_length: u("context_length"),
        block_count: u("block_count"),
        embedding_length: u("embedding_length"),
        head_count: u("attention.head_count"),
        head_count_kv: u("attention.head_count_kv")
            .or_else(|| kv_heads_arr.as_ref().and_then(|v| v.iter().copied().max()).map(|x| x.max(0) as u64)),
        key_length: u("attention.key_length"),
        value_length: u("attention.value_length"),
        expert_count: u("expert_count"),
        template_tools: match kv.get("tokenizer.chat_template") {
            Some(Val::Str(template)) => Some(template_renders_tools(template)),
            _ => None,
        },
        reasoning: match kv.get("tokenizer.chat_template") {
            Some(Val::Str(template)) => crate::reasoning::Reasoning::from_template(template, arch.as_deref()),
            _ => None,
        },
        architecture: arch,
    })
}

/// Templates that support tool calling read the `tools` variable or emit tool calls.
fn template_renders_tools(template: &str) -> bool {
    template.contains("tools") || template.contains("tool_call")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn templates_that_render_tools() {
        assert!(template_renders_tools("{% if tools %}{{ tools | tojson }}{% endif %}"));
        assert!(template_renders_tools("<tool_call>{{ message.content }}</tool_call>"));
        assert!(!template_renders_tools("{% for message in messages %}{{ message.content }}{% endfor %}"));
    }
    use std::io::Write;

    fn put_str(buf: &mut Vec<u8>, s: &str) {
        buf.extend((s.len() as u64).to_le_bytes());
        buf.extend(s.as_bytes());
    }

    /// Writes a tiny but valid GGUF header for tests.
    pub fn write_fake_gguf(path: &Path, arch: &str) {
        let mut b = Vec::new();
        b.extend(b"GGUF");
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(6u64.to_le_bytes());
        put_str(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        put_str(&mut b, arch);
        put_str(&mut b, &format!("{arch}.block_count"));
        b.extend(4u32.to_le_bytes());
        b.extend(32u32.to_le_bytes());
        put_str(&mut b, &format!("{arch}.attention.head_count"));
        b.extend(4u32.to_le_bytes());
        b.extend(32u32.to_le_bytes());
        put_str(&mut b, &format!("{arch}.embedding_length"));
        b.extend(4u32.to_le_bytes());
        b.extend(4096u32.to_le_bytes());
        // A string array (like a vocab) that must be skipped.
        put_str(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        put_str(&mut b, "a");
        put_str(&mut b, "bc");
        put_str(&mut b, "general.file_type");
        b.extend(4u32.to_le_bytes());
        b.extend(15u32.to_le_bytes());
        std::fs::File::create(path).unwrap().write_all(&b).unwrap();
    }

    #[test]
    fn parses_header() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("m.gguf");
        write_fake_gguf(&p, "llama");
        let info = read_gguf(&p).unwrap();
        assert_eq!(info.architecture.as_deref(), Some("llama"));
        assert_eq!(info.block_count, Some(32));
        assert_eq!(info.quant_name(), Some("Q4_K_M"));
        // 32 layers * 32 kv heads * (128 + 128) * 2 bytes
        assert_eq!(info.kv_bytes_per_token(2.0), Some(524288.0));
        assert!(!info.is_draft());
        // No sliding window: same as the per-token figure times the context.
        assert_eq!(info.kv_bytes_for_context(1000, 2.0), Some(524288.0 * 1000.0));
    }

    fn info(arch: &str) -> GgufInfo {
        GgufInfo {
            architecture: Some(arch.into()),
            block_count: Some(30),
            head_count: Some(16),
            head_count_kv: Some(8),
            embedding_length: Some(2048),
            key_length: Some(256),
            value_length: Some(256),
            ..Default::default()
        }
    }

    #[test]
    fn sliding_window_and_hybrid_layers_shrink_kv() {
        let per_layer = 8.0 * 512.0 * 2.0;
        let full = info("llama");
        assert_eq!(full.kv_bytes_for_context(8192, 2.0), Some(per_layer * 30.0 * 8192.0));
        // Gemma without a pattern in the file: 5 of 6 layers are sliding-window.
        let mut g = info("gemma4");
        g.sliding_window = Some(1024);
        assert_eq!(g.attention_layers(), Some((5, 25)));
        assert_eq!(g.kv_bytes_for_context(8192, 2.0), Some(per_layer * (5.0 * 8192.0 + 25.0 * 1024.0)));
        // Per-layer pattern in the file wins.
        g.swa_layer_count = Some(24);
        assert_eq!(g.attention_layers(), Some((6, 24)));
        // Hybrid (linear attention): only every 4th layer keeps a KV cache.
        let mut q = info("qwen3next");
        q.full_attention_interval = Some(4);
        assert_eq!(q.attention_layers(), Some((8, 0)));
        assert_eq!(q.kv_bytes_for_context(8192, 2.0), Some(per_layer * 8.0 * 8192.0));
        // The same model with a per-layer list that writes 0 for the linear layers.
        q.head_count_kv_total = Some(8 * 8);
        q.kv_layers = Some(8);
        assert_eq!(q.kv_bytes_for_context(8192, 2.0), Some(per_layer * 8.0 * 8192.0));
        // A list with every layer filled in keeps meaning heads per layer.
        q.head_count_kv_total = Some(30 * 8);
        q.kv_layers = Some(30);
        assert_eq!(q.kv_bytes_for_context(8192, 2.0), Some(per_layer * 8.0 * 8192.0));
        // Without the interval, the zeros alone say which layers keep a cache.
        q.full_attention_interval = None;
        q.head_count_kv_total = Some(8 * 8);
        q.kv_layers = Some(8);
        assert_eq!(q.kv_bytes_for_context(8192, 2.0), Some(per_layer * 8.0 * 8192.0));
    }

    #[test]
    fn damaged_arrays_are_errors_not_crashes() {
        let dir = tempfile::tempdir().unwrap();
        let header = |kv: &[u8]| {
            let mut b = Vec::new();
            b.extend(b"GGUF");
            b.extend(3u32.to_le_bytes());
            b.extend(0u64.to_le_bytes());
            b.extend(1u64.to_le_bytes());
            put_str(&mut b, "x");
            b.extend(kv);
            b
        };
        // Arrays of arrays, a hundred thousand levels deep.
        let mut deep = Vec::from(9u32.to_le_bytes());
        for _ in 0..100_000 {
            deep.extend(9u32.to_le_bytes());
            deep.extend(1u64.to_le_bytes());
        }
        let p = dir.path().join("deep.gguf");
        std::fs::write(&p, header(&deep)).unwrap();
        assert!(read_gguf(&p).is_err());
        // An element count whose byte size doesn't fit in 64 bits.
        let mut huge = Vec::new();
        huge.extend(9u32.to_le_bytes());
        huge.extend(10u32.to_le_bytes());
        huge.extend((u64::MAX / 4).to_le_bytes());
        let p = dir.path().join("huge.gguf");
        std::fs::write(&p, header(&huge)).unwrap();
        assert!(read_gguf(&p).is_err());
    }

    #[test]
    fn reads_per_layer_arrays() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("g.gguf");
        let mut b = Vec::new();
        b.extend(b"GGUF");
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        put_str(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        put_str(&mut b, "gemma4");
        put_str(&mut b, "gemma4.attention.sliding_window");
        b.extend(4u32.to_le_bytes());
        b.extend(1024u32.to_le_bytes());
        put_str(&mut b, "gemma4.attention.sliding_window_pattern");
        b.extend(9u32.to_le_bytes());
        b.extend(7u32.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend([1u8, 1, 1, 0]);
        put_str(&mut b, "gemma4.attention.head_count_kv");
        b.extend(9u32.to_le_bytes());
        b.extend(4u32.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        for v in [8u32, 8, 8, 2] {
            b.extend(v.to_le_bytes());
        }
        std::fs::File::create(&p).unwrap().write_all(&b).unwrap();
        let i = read_gguf(&p).unwrap();
        assert_eq!(i.sliding_window, Some(1024));
        assert_eq!(i.swa_layer_count, Some(3));
        assert_eq!(i.head_count_kv_total, Some(26));
        assert_eq!(i.swa_kv_heads, Some(24));
        assert_eq!(i.head_count_kv, Some(8));
    }
}
