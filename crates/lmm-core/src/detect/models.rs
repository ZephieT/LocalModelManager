//! Read-only scan of common model folders. Files are never moved or changed.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::gguf::{read_gguf, GgufInfo};
use crate::config::AppConfig;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelFormat {
    Gguf,
    Mlx,
    /// Not on disk; the engine resolves `model_ref` itself (e.g. splash with a Hugging Face reference).
    Remote,
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogEntry {
    pub id: String,
    pub display_name: String,
    pub format: ModelFormat,
    pub path: Option<PathBuf>,
    pub shard_count: usize,
    pub size_bytes: u64,
    /// Where it was found: "huggingface", "llama.cpp", "lmstudio", "folder", "config".
    pub source: String,
    /// Hugging Face `owner/repo` when the file sits in the HF cache.
    pub repo: Option<String>,
    pub model_ref: Option<String>,
    pub gguf: Option<GgufInfo>,
    pub quant: Option<String>,
    pub is_draft: bool,
    pub mmproj: Option<PathBuf>,
    pub draft_candidates: Vec<String>,
    /// Installed engines that can run this model, best first.
    pub engines: Vec<String>,
    /// Engine named by a custom model entry in config.toml.
    pub preferred_engine: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderReport {
    pub path: PathBuf,
    pub source: &'static str,
    pub state: &'static str,
    pub models: usize,
    pub drafts: usize,
}

pub struct ScanRoot {
    pub path: PathBuf,
    pub source: &'static str,
    /// How many folder levels to go down.
    pub depth: usize,
}

impl ScanRoot {
    pub fn new(path: PathBuf, source: &'static str) -> Self {
        Self { path, source, depth: 7 }
    }
}

pub fn default_roots(cfg: &AppConfig) -> Vec<ScanRoot> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut roots = Vec::new();
    let hf = if let Ok(p) = std::env::var("HF_HUB_CACHE") {
        PathBuf::from(p)
    } else if let Ok(p) = std::env::var("HF_HOME") {
        PathBuf::from(p).join("hub")
    } else {
        home.join(".cache/huggingface/hub")
    };
    roots.push(ScanRoot::new(hf, "huggingface"));
    let llama_cache = if let Ok(p) = std::env::var("LLAMA_CACHE") {
        PathBuf::from(p)
    } else if cfg!(target_os = "macos") {
        home.join("Library/Caches/llama.cpp")
    } else if cfg!(windows) {
        dirs::data_local_dir().unwrap_or_default().join("llama.cpp")
    } else {
        home.join(".cache/llama.cpp")
    };
    roots.push(ScanRoot::new(llama_cache, "llama.cpp"));
    roots.push(ScanRoot::new(home.join(".lmstudio/models"), "lmstudio"));
    roots.push(ScanRoot::new(home.join(".cache/lm-studio/models"), "lmstudio"));
    for d in &cfg.model_dirs {
        roots.push(ScanRoot::new(d.clone(), "folder"));
    }
    roots
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// "Model-Q4_K_M-00001-of-00003" -> ("Model-Q4_K_M", Some((1, 3)))
fn split_shard(stem: &str) -> (&str, Option<(u32, u32)>) {
    if let Some(idx) = stem.rfind("-of-") {
        let total = &stem[idx + 4..];
        let before = &stem[..idx];
        if let Some(dash) = before.rfind('-') {
            let part = &before[dash + 1..];
            if let (Ok(p), Ok(t)) = (part.parse::<u32>(), total.parse::<u32>()) {
                return (&before[..dash], Some((p, t)));
            }
        }
    }
    (stem, None)
}

/// Size (all shards) and metadata of a custom model whose reference is a local GGUF file.
/// Another kind of file, or a folder holding one model, gives the size alone.
/// None for a Hugging Face reference or any other name the engine resolves itself.
fn local_files(model_ref: &str) -> Option<(u64, Option<GgufInfo>)> {
    let path = crate::engine::expand_home(model_ref.trim());
    if path.is_absolute() && path.is_dir() {
        return Some((dir_size(&path), None));
    }
    let is_gguf = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    if !is_gguf {
        return Some((std::fs::metadata(&path).ok()?.len(), None));
    }
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let size = match (split_shard(&stem), path.parent()) {
        ((base, Some(_)), Some(dir)) => std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter(|f| {
                let p = f.path();
                let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) && matches!(split_shard(&name), (b, Some(_)) if b == base)
            })
            .filter_map(|f| f.metadata().ok())
            .map(|m| m.len())
            .sum(),
        _ => std::fs::metadata(&path).ok()?.len(),
    };
    Some((size, read_gguf(&path).ok()))
}

/// For `.../hub/models--owner--repo/snapshots/<rev>/x.gguf` returns "owner/repo".
fn hf_repo(path: &Path) -> Option<String> {
    path.ancestors().find_map(|a| {
        let name = a.file_name()?.to_str()?;
        let rest = name.strip_prefix("models--")?;
        Some(rest.replacen("--", "/", 1))
    })
}

pub(crate) fn folder_error(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => "missing",
        ErrorKind::NotADirectory => "not_directory",
        ErrorKind::PermissionDenied => "permission",
        _ => "unreadable",
    }
}

fn walk(root: &Path, max_depth: usize, out: &mut Vec<PathBuf>, dirs_out: &mut Vec<PathBuf>) -> &'static str {
    let mut state = "ok";
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if depth == 0 => return folder_error(&e),
            Err(_) => {
                state = "partial";
                continue;
            }
        };
        for ent in rd {
            let Ok(ent) = ent else {
                state = "partial";
                continue;
            };
            seen += 1;
            if seen > 200_000 {
                return "limited";
            }
            let p = ent.path();
            let name = ent.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "blobs" {
                continue;
            }
            // metadata() follows symlinks (the HF cache links snapshot files to blobs).
            let Ok(md) = std::fs::metadata(&p) else {
                state = "partial";
                continue;
            };
            if md.is_dir() {
                if depth < max_depth {
                    dirs_out.push(p.clone());
                    stack.push((p, depth + 1));
                }
            } else if md.is_file() {
                out.push(p);
            }
        }
    }
    state
}

fn is_mlx_dir(dir: &Path) -> bool {
    let cfg = dir.join("config.json");
    let Ok(text) = std::fs::read_to_string(&cfg) else { return false };
    let has_weights =
        std::fs::read_dir(dir).map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".safetensors"))).unwrap_or(false);
    let name = dir.to_string_lossy().to_lowercase();
    has_weights && (text.contains("\"quantization\"") || name.contains("mlx"))
}

/// A draft model kept as a folder (e.g. a DFlash2 draft for splash):
/// the folder name says draft/dflash/eagle and it holds weights or a config.
fn is_draft_dir(dir: &Path) -> bool {
    let name = dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !(name.contains("dflash") || name.contains("eagle") || name.contains("draft")) {
        return false;
    }
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n == "config.json" || n.ends_with(".safetensors")
            })
        })
        .unwrap_or(false)
}

/// The model file inside a folder: the first shard of the largest GGUF set, never mmproj.
/// Used when a model "file" turns out to be a folder named like `x.gguf`.
pub fn resolve_gguf_file(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("gguf")) == Some(true))
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            !n.starts_with('.') && !n.contains("mmproj")
        })
        .collect();
    files.sort();
    let mut sets: BTreeMap<String, (u64, PathBuf)> = BTreeMap::new();
    for f in files {
        let stem = f.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let (base, _) = split_shard(&stem);
        let size = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        let e = sets.entry(base.to_string()).or_insert((0, f.clone()));
        e.0 += size;
    }
    for (_, (size, first)) in sets {
        if best.as_ref().map(|(s, _)| size > *s).unwrap_or(true) {
            best = Some((size, first));
        }
    }
    best.map(|(_, p)| p)
}

fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter_map(|e| std::fs::metadata(e.path()).ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

fn looks_like_draft(name: &str, info: Option<&GgufInfo>) -> bool {
    let n = name.to_lowercase();
    info.map(|i| i.is_draft()).unwrap_or(false) || n.contains("dflash") || n.contains("-draft") || n.contains("eagle")
}

/// First word of a model name, used to pair drafts with targets ("qwen4", "gemma-4" -> "gemma").
fn family(name: &str) -> String {
    name.to_lowercase()
        .split(['-', '_', '.', '/'])
        .find(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or("")
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .to_string()
}

/// `extra` are folders named by installed engines (e.g. drafts next to a runtime); only
/// their first level is scanned.
pub fn scan_models(cfg: &AppConfig, extra: &[PathBuf]) -> Vec<CatalogEntry> {
    scan_with_report(cfg, extra).0
}

pub(crate) fn scan_with_report(cfg: &AppConfig, extra: &[PathBuf]) -> (Vec<CatalogEntry>, Vec<FolderReport>) {
    let mut roots = default_roots(cfg);
    for d in extra {
        roots.push(ScanRoot { path: d.clone(), source: "engine", depth: 1 });
    }
    roots.extend(cfg.folders.added.iter().map(|d| ScanRoot::new(d.clone(), "app")));
    scan_report(&roots, cfg)
}

pub fn scan_roots(roots: &[ScanRoot], cfg: &AppConfig) -> Vec<CatalogEntry> {
    scan_report(roots, cfg).0
}

fn scan_report(roots: &[ScanRoot], cfg: &AppConfig) -> (Vec<CatalogEntry>, Vec<FolderReport>) {
    let mut folders = Vec::new();
    let mut entries: Vec<CatalogEntry> = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut seen_mlx: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        let start = entries.len();
        let mut files = Vec::new();
        // The selected directory may itself contain the MLX weights.
        let mut dirs = vec![root.path.clone()];
        let state = if root.source == "folder" && cfg.folders.paused.contains(&root.path) {
            "paused"
        } else {
            walk(&root.path, root.depth, &mut files, &mut dirs)
        };
        let source = if root.source == "app" { "folder" } else { root.source };

        // GGUF files, grouped by shard set.
        let mut groups: BTreeMap<(PathBuf, String), Vec<PathBuf>> = BTreeMap::new();
        let mut mmprojs: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        for f in files {
            if f.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("gguf")) != Some(true) {
                continue;
            }
            let canon = std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone());
            if !seen_files.insert(canon) {
                continue;
            }
            let stem = f.file_stem().unwrap_or_default().to_string_lossy().to_string();
            let parent = f.parent().map(Path::to_path_buf).unwrap_or_default();
            if stem.to_lowercase().contains("mmproj") {
                mmprojs.insert(parent, f);
                continue;
            }
            let (base, _) = split_shard(&stem);
            groups.entry((parent, base.to_string())).or_default().push(f);
        }
        for ((parent, base), mut shards) in groups {
            shards.sort();
            let first = shards[0].clone();
            let size = shards.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
            let info = read_gguf(&first).ok();
            let is_draft = looks_like_draft(&base, info.as_ref());
            entries.push(CatalogEntry {
                id: slugify(&base),
                display_name: info.as_ref().and_then(|i| i.name.clone()).unwrap_or_else(|| base.clone()),
                format: ModelFormat::Gguf,
                path: Some(first.clone()),
                shard_count: shards.len(),
                size_bytes: size,
                source: source.into(),
                repo: hf_repo(&first),
                model_ref: None,
                quant: info.as_ref().and_then(|i| i.quant_name()).map(str::to_string),
                gguf: info,
                is_draft,
                mmproj: mmprojs.get(&parent).cloned(),
                draft_candidates: vec![],
                engines: vec![],
                preferred_engine: None,
            });
        }

        // MLX folders and folder drafts (splash only).
        if !matches!(state, "ok" | "partial" | "limited") {
            dirs.clear();
        }
        for d in dirs {
            if !is_mlx_dir(&d) && !is_draft_dir(&d) {
                continue;
            }
            let canon = std::fs::canonicalize(&d).unwrap_or_else(|_| d.clone());
            if !seen_mlx.insert(canon) {
                continue;
            }
            let repo = hf_repo(&d);
            let base = match &repo {
                Some(r) => r.rsplit('/').next().unwrap_or(r).to_string(),
                None => d.file_name().unwrap_or_default().to_string_lossy().to_string(),
            };
            entries.push(CatalogEntry {
                id: slugify(&base),
                display_name: base.clone(),
                format: ModelFormat::Mlx,
                path: Some(d.clone()),
                shard_count: 1,
                size_bytes: dir_size(&d),
                source: source.into(),
                repo,
                model_ref: None,
                gguf: None,
                quant: Some("MLX".into()),
                is_draft: looks_like_draft(&base, None) || is_draft_dir(&d),
                mmproj: None,
                draft_candidates: vec![],
                engines: vec![],
                preferred_engine: None,
            });
        }
        let discovered = &entries[start..];
        let drafts = discovered.iter().filter(|e| e.is_draft).count();
        folders.push(FolderReport { path: root.path.clone(), source: root.source, state, models: discovered.len() - drafts, drafts });
    }

    for m in &cfg.custom_models {
        // The engine still gets `model_ref` by name; a file or folder behind it only
        // gives the catalog real size and metadata for memory estimates.
        let (size_bytes, gguf) = local_files(&m.model_ref).unwrap_or_default();
        entries.push(CatalogEntry {
            id: slugify(&m.id),
            display_name: m.id.clone(),
            format: ModelFormat::Remote,
            path: None,
            shard_count: 0,
            size_bytes,
            source: "config".into(),
            repo: None,
            model_ref: Some(m.model_ref.clone()),
            quant: gguf.as_ref().and_then(|i| i.quant_name()).map(str::to_string),
            gguf,
            is_draft: false,
            mmproj: None,
            draft_candidates: m.draft_model.iter().cloned().collect(),
            engines: vec![],
            preferred_engine: Some(m.engine.clone()),
        });
    }

    // Unique ids: later duplicates get a numeric suffix.
    let mut used: HashSet<String> = HashSet::new();
    for e in entries.iter_mut() {
        let mut id = e.id.clone();
        let mut n = 2;
        while !used.insert(id.clone()) {
            id = format!("{}-{n}", e.id);
            n += 1;
        }
        e.id = id;
    }

    // Pair drafts with targets of the same family. A draft kept as a folder works with
    // any local target of an engine that takes folder drafts (splash), so it pairs with both.
    let drafts: Vec<(String, String, ModelFormat, bool)> = entries
        .iter()
        .filter(|e| e.is_draft)
        .map(|e| {
            let folder = e.path.as_ref().map(|p| p.is_dir()).unwrap_or(false);
            (e.id.clone(), family(&e.display_name), e.format, folder)
        })
        .collect();
    for e in entries.iter_mut().filter(|e| !e.is_draft && e.format != ModelFormat::Remote) {
        let fam = family(&e.display_name);
        for (id, dfam, fmt, folder) in &drafts {
            if !fam.is_empty() && *dfam == fam && (*fmt == e.format || *folder) {
                e.draft_candidates.push(id.clone());
            }
        }
    }

    entries.sort_by(|a, b| a.is_draft.cmp(&b.is_draft).then(a.id.cmp(&b.id)));
    (entries, folders)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::gguf::tests::write_fake_gguf;

    #[test]
    fn scan_reports_the_selected_mlx_folder_once_and_distinguishes_missing_and_paused() {
        let tmp = tempfile::tempdir().unwrap();
        let mlx = tmp.path().join("Local MLX");
        std::fs::create_dir(&mlx).unwrap();
        std::fs::write(mlx.join("config.json"), r#"{"quantization":{"bits":4}}"#).unwrap();
        std::fs::write(mlx.join("model.safetensors"), b"x").unwrap();
        let roots = [
            ScanRoot::new(tmp.path().into(), "folder"),
            ScanRoot::new(mlx.clone(), "app"),
            ScanRoot::new(tmp.path().join("offline"), "app"),
        ];
        let mut cfg = AppConfig::default();
        cfg.folders.paused.push(tmp.path().into());
        let (entries, folders) = scan_report(&roots, &cfg);
        assert_eq!(folders[0].state, "paused");
        assert_eq!(folders[1].models, 1);
        assert_eq!(folders[2].state, "missing");
        assert_eq!(entries[0].path.as_ref(), Some(&mlx));
        cfg.folders.paused.clear();
        let (entries, folders) = scan_report(&roots, &cfg);
        assert_eq!(entries.len(), 1);
        assert_eq!(folders[0].models, 1);
        assert_eq!(folders[1].models, 0);
    }

    #[test]
    fn custom_model_with_a_local_gguf_gets_size_and_metadata() {
        let dir = tempfile::tempdir().unwrap();
        write_fake_gguf(&dir.path().join("Muse-30B-Q4_K_M-00001-of-00002.gguf"), "qwen4");
        write_fake_gguf(&dir.path().join("Muse-30B-Q4_K_M-00002-of-00002.gguf"), "qwen4");
        write_fake_gguf(&dir.path().join("Other-Q8_0.gguf"), "qwen4");
        let first = dir.path().join("Muse-30B-Q4_K_M-00001-of-00002.gguf");
        let shard = std::fs::metadata(&first).unwrap().len();
        let mut cfg = AppConfig::default();
        let folder = dir.path().join("glimmer");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("model.pte"), [0; 3000]).unwrap();
        std::fs::write(folder.join("pos_embed.bin"), [0; 200]).unwrap();
        for (id, model_ref) in [
            ("local", first.to_string_lossy().to_string()),
            ("hf", "OWNER/REPO:Q4_K_M".to_string()),
            ("pte", folder.join("model.pte").to_string_lossy().to_string()),
            ("folder", folder.to_string_lossy().to_string()),
            ("gone", folder.join("no.pte").to_string_lossy().to_string()),
        ] {
            cfg.custom_models.push(crate::config::CustomModel {
                id: id.into(),
                engine: "custom".into(),
                model_ref,
                draft_model: None,
                notes: None,
            });
        }
        let found = scan_roots(&[], &cfg);
        let local = found.iter().find(|e| e.id == "local").unwrap();
        assert_eq!(local.format, ModelFormat::Remote);
        assert!(local.path.is_none());
        assert_eq!(local.size_bytes, 2 * shard);
        assert!(local.gguf.is_some());
        let hf = found.iter().find(|e| e.id == "hf").unwrap();
        assert_eq!((hf.size_bytes, hf.gguf.is_none()), (0, true));
        let size = |id: &str| found.iter().find(|e| e.id == id).unwrap().size_bytes;
        assert_eq!([size("pte"), size("folder"), size("gone")], [3000, 3200, 0]);
    }

    #[test]
    fn shard_split() {
        assert_eq!(split_shard("Qwen4-Q4_K_M-00001-of-00003"), ("Qwen4-Q4_K_M", Some((1, 3))));
        assert_eq!(split_shard("gemma-4-26b"), ("gemma-4-26b", None));
    }

    #[test]
    fn scans_hf_layout_and_pairs_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let snap = dir.path().join("models--unsloth--Qwen4-GGUF/snapshots/abc");
        std::fs::create_dir_all(&snap).unwrap();
        write_fake_gguf(&snap.join("Qwen4-35B-A3B-Q4_K_M-00001-of-00002.gguf"), "qwen4");
        write_fake_gguf(&snap.join("Qwen4-35B-A3B-Q4_K_M-00002-of-00002.gguf"), "qwen4");
        write_fake_gguf(&snap.join("Qwen4-DFlash-draft.gguf"), "dflash");
        write_fake_gguf(&snap.join("mmproj-F16.gguf"), "clip");
        let mlx = dir.path().join("models--mlx-community--gemma-4-4bit/snapshots/x");
        std::fs::create_dir_all(&mlx).unwrap();
        std::fs::write(mlx.join("config.json"), r#"{"quantization":{"bits":4}}"#).unwrap();
        std::fs::write(mlx.join("model.safetensors"), b"x").unwrap();

        let roots = vec![ScanRoot::new(dir.path().to_path_buf(), "huggingface")];
        let cfg = AppConfig::default();
        let found = scan_roots(&roots, &cfg);
        let target = found.iter().find(|e| e.id == "qwen4-35b-a3b-q4_k_m").expect("target");
        assert_eq!(target.shard_count, 2);
        assert_eq!(target.repo.as_deref(), Some("unsloth/Qwen4-GGUF"));
        assert!(target.mmproj.is_some());
        assert_eq!(target.draft_candidates, vec!["qwen4-dflash-draft".to_string()]);
        let mlx_e = found.iter().find(|e| e.format == ModelFormat::Mlx).expect("mlx");
        assert_eq!(mlx_e.quant.as_deref(), Some("MLX"));
        assert!(found.iter().any(|e| e.is_draft));
    }

    #[test]
    fn gguf_named_folder_resolves_to_inner_file() {
        let dir = tempfile::tempdir().unwrap();
        let wrap = dir.path().join("gemma-4-26B-A4B-it-Q4_K_S.gguf");
        std::fs::create_dir_all(&wrap).unwrap();
        write_fake_gguf(&wrap.join("gemma-4-26B-A4B-it-Q4_K_S.gguf"), "gemma4");
        write_fake_gguf(&wrap.join("gemma-4-26B-A4B-it-mmproj-BF16.gguf"), "clip");
        std::fs::write(wrap.join(".DS_Store"), b"x").unwrap();

        assert_eq!(resolve_gguf_file(&wrap), Some(wrap.join("gemma-4-26B-A4B-it-Q4_K_S.gguf")));

        let found = scan_roots(&[ScanRoot::new(dir.path().to_path_buf(), "folder")], &AppConfig::default());
        assert_eq!(found.len(), 1, "{found:?}");
        let e = &found[0];
        assert_eq!(e.path.as_deref(), Some(wrap.join("gemma-4-26B-A4B-it-Q4_K_S.gguf").as_path()));
        assert!(e.path.as_ref().unwrap().is_file());
        assert_eq!(e.mmproj.as_deref(), Some(wrap.join("gemma-4-26B-A4B-it-mmproj-BF16.gguf").as_path()));
    }

    #[test]
    fn resolve_picks_first_shard_of_split_model() {
        let dir = tempfile::tempdir().unwrap();
        write_fake_gguf(&dir.path().join("Qwen4-Q4_K_M-00002-of-00002.gguf"), "qwen4");
        write_fake_gguf(&dir.path().join("Qwen4-Q4_K_M-00001-of-00002.gguf"), "qwen4");
        write_fake_gguf(&dir.path().join("mmproj-Qwen4-BF16.gguf"), "clip");
        assert_eq!(resolve_gguf_file(dir.path()), Some(dir.path().join("Qwen4-Q4_K_M-00001-of-00002.gguf")));
    }

    #[test]
    fn folder_draft_next_to_runtime_pairs_with_gguf_target() {
        let models = tempfile::tempdir().unwrap();
        let w = models.path().join("qwen4");
        std::fs::create_dir_all(&w).unwrap();
        write_fake_gguf(&w.join("Qwen4-35B-A3B-UD-Q4_K_M-00001-of-00002.gguf"), "qwen4");
        write_fake_gguf(&w.join("Qwen4-35B-A3B-UD-Q4_K_M-00002-of-00002.gguf"), "qwen4");

        let runtime_parent = tempfile::tempdir().unwrap();
        let draft = runtime_parent.path().join("Qwen4-35B-A3B-Dflash2");
        std::fs::create_dir_all(&draft).unwrap();
        std::fs::write(draft.join("config.json"), "{}").unwrap();
        std::fs::write(draft.join("model.safetensors"), b"x").unwrap();
        // The runtime itself sits next to the draft and must not be scanned deeply.
        let deep = runtime_parent.path().join("splash-1.7.7/python/lib/site/x");
        std::fs::create_dir_all(&deep).unwrap();
        write_fake_gguf(&deep.join("stray.gguf"), "x");

        let roots = vec![
            ScanRoot::new(models.path().to_path_buf(), "folder"),
            ScanRoot { path: runtime_parent.path().to_path_buf(), source: "engine", depth: 1 },
        ];
        let found = scan_roots(&roots, &AppConfig::default());
        assert!(!found.iter().any(|e| e.id == "stray"), "{found:?}");
        let d = found.iter().find(|e| e.is_draft).expect("draft");
        assert_eq!(d.path.as_deref(), Some(draft.as_path()));
        let t = found.iter().find(|e| !e.is_draft).expect("target");
        assert_eq!(t.shard_count, 2);
        assert_eq!(t.draft_candidates, vec![d.id.clone()]);
    }
}
