//! Stable model ids. A catalog id comes from the file or folder name, and clients
//! (synced OpenCode and Open WebUI configs, shared devices, saved settings) keep
//! it. Once an id is published it stays with its file, whatever order the folders
//! are scanned in. When the file is renamed or moved, the new name becomes the id
//! and the old id keeps working as an alias.
//!
//! Kept in `model-ids.json`. Older versions don't read it, so they still start.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::detect::{CatalogEntry, ModelFormat};

/// How a pinned id recognizes its model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Pin {
    /// The GGUF file (first shard) or the model folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// A custom model's id as written in config.toml.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
    #[serde(default)]
    pub size: u64,
    /// GGUF `general.name` and the quantization, to recognize a renamed file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant: Option<String>,
    /// When a scan last found the model (Unix seconds, updated at most daily).
    /// A missing model keeps its id reserved for `RESERVE_SECS` after that.
    #[serde(default)]
    pub seen: u64,
}

/// How long the id of a model that disappeared (an unplugged drive) stays reserved.
const RESERVE_SECS: u64 = 30 * 86_400;
const DAY: u64 = 86_400;

impl Pin {
    pub fn of(entry: &CatalogEntry, now: u64) -> Option<Self> {
        let custom = (entry.format == ModelFormat::Remote).then(|| entry.display_name.clone());
        if entry.path.is_none() && custom.is_none() {
            return None;
        }
        Some(Self {
            path: entry.path.clone(),
            custom,
            size: entry.size_bytes,
            name: entry.gguf.as_ref().and_then(|g| g.name.clone()),
            quant: entry.quant.clone(),
            seen: now,
        })
    }

    /// Everything but `seen`.
    fn same_identity(&self, other: &Pin) -> bool {
        Pin { seen: 0, ..self.clone() } == Pin { seen: 0, ..other.clone() }
    }

    fn same_place(&self, entry: &CatalogEntry) -> bool {
        if let Some(custom) = &self.custom {
            return entry.format == ModelFormat::Remote && entry.display_name == *custom;
        }
        match (&self.path, &entry.path) {
            (Some(a), Some(b)) => entry.format != ModelFormat::Remote && same_path(a, b),
            _ => false,
        }
    }

    /// The same model in another place: same size and either the same file name or
    /// the same GGUF name and quantization.
    fn same_model(&self, entry: &CatalogEntry) -> bool {
        let (Some(old), Some(new)) = (&self.path, &entry.path) else { return false };
        if self.custom.is_some() || self.size == 0 || self.size != entry.size_bytes || entry.format == ModelFormat::Remote {
            return false;
        }
        let file = |p: &Path| p.file_name().map(|n| n.to_owned());
        let named = self.name.is_some() && self.name == entry.gguf.as_ref().and_then(|g| g.name.clone()) && self.quant == entry.quant;
        file(old) == file(new) || named
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ModelIds {
    /// Published ids and the model each one belongs to.
    pub pinned: BTreeMap<String, Pin>,
    /// Old id → the id that replaced it after a rename or move.
    pub aliases: BTreeMap<String, String>,
}

/// An alias created by a scan: the model's old id and its new one.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Aliased {
    pub old: String,
    pub new: String,
}

impl ModelIds {
    pub fn load(dir: &Path) -> Self {
        crate::config::read_json(&dir.join(FILE)).ok().flatten().unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        crate::config::save_json(&dir.join(FILE), self)
    }

    /// The current id for `id`: itself when it's a current id, otherwise the end of
    /// its alias chain when that is a current id.
    pub fn resolve(&self, id: &str, current: impl Fn(&str) -> bool) -> Option<String> {
        if current(id) {
            return Some(id.to_owned());
        }
        let mut next = self.aliases.get(id)?;
        for _ in 0..16 {
            if current(next) {
                return Some(next.clone());
            }
            next = self.aliases.get(next)?;
        }
        None
    }

    /// Old ids that lead to `id`, nearest first.
    pub fn aliases_of(&self, id: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut targets = vec![id.to_owned()];
        while let Some(target) = targets.pop() {
            for (old, new) in &self.aliases {
                if *new == target && old != id && !found.contains(old) {
                    found.push(old.clone());
                    targets.push(old.clone());
                }
            }
        }
        found
    }

    /// Pins the given ids to the models that now have them. Returns whether anything changed.
    pub fn pin<'a>(&mut self, catalog: &[CatalogEntry], ids: impl IntoIterator<Item = &'a str>, now: u64) -> bool {
        let mut changed = false;
        for id in ids {
            let Some(pin) = catalog.iter().find(|e| e.id == id && !e.is_draft).and_then(|e| Pin::of(e, now)) else { continue };
            match self.pinned.get_mut(id) {
                Some(old) if old.same_identity(&pin) => {
                    if now.saturating_sub(old.seen) > DAY {
                        old.seen = now;
                        changed = true;
                    }
                }
                _ => {
                    self.pinned.insert(id.to_owned(), pin);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Gives pinned models their ids back after a scan, renames the others around
    /// them, and turns the pin of a renamed or moved model into an alias.
    pub fn apply(&mut self, entries: &mut [CatalogEntry], now: u64) -> Vec<Aliased> {
        let mut assigned: Vec<Option<String>> = vec![None; entries.len()];
        let mut taken: HashSet<String> = HashSet::new();
        let mut unmatched = Vec::new();
        for (id, pin) in self.pinned.iter_mut() {
            match entries.iter().position(|e| pin.same_place(e)) {
                Some(i) if assigned[i].is_none() => {
                    assigned[i] = Some(id.clone());
                    taken.insert(id.clone());
                    if now.saturating_sub(pin.seen) > DAY {
                        pin.seen = now;
                    }
                }
                Some(_) => {}
                None => unmatched.push(id.clone()),
            }
        }
        // A pinned model that is gone from its place: follow it when exactly one
        // other model is the same file. Otherwise keep the pin (a drive may be unplugged).
        let mut moved = Vec::new();
        for id in unmatched {
            let pin = &self.pinned[&id];
            let candidates: Vec<usize> =
                (0..entries.len()).filter(|&i| assigned[i].is_none() && !entries[i].is_draft && pin.same_model(&entries[i])).collect();
            match candidates[..] {
                [i] if !moved.iter().any(|(_, j)| *j == i) => moved.push((id, i)),
                // Not found (or not sure): nobody else gets its id for a while.
                _ if now.saturating_sub(pin.seen) < RESERVE_SECS => {
                    taken.insert(id);
                }
                _ => {}
            }
        }
        // Everyone else keeps the name the scan gave, unless a pinned model holds it.
        let natural: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        let mut used: HashSet<String> = taken.clone();
        for (i, slot) in assigned.iter().enumerate() {
            if slot.is_none() && !taken.contains(&natural[i]) {
                used.insert(natural[i].clone());
            }
        }
        for i in 0..entries.len() {
            if assigned[i].is_some() {
                continue;
            }
            let mut id = natural[i].clone();
            if taken.contains(&id) {
                // The scan's own "-2" suffix may be what now collides; start from the plain name.
                let base = strip_suffix(&id).to_owned();
                id = std::iter::once(base.clone())
                    .chain((2..).map(|n| format!("{base}-{n}")))
                    .find(|candidate| !used.contains(candidate))
                    .unwrap_or_default();
                used.insert(id.clone());
            }
            assigned[i] = Some(id);
        }
        let renames: BTreeMap<String, String> = natural
            .iter()
            .zip(&assigned)
            .filter_map(|(old, new)| new.as_ref().filter(|n| *n != old).map(|n| (old.clone(), n.clone())))
            .collect();
        for (entry, id) in entries.iter_mut().zip(assigned) {
            entry.id = id.unwrap_or_default();
        }
        for entry in entries.iter_mut() {
            for draft in &mut entry.draft_candidates {
                if let Some(new) = renames.get(draft) {
                    draft.clone_from(new);
                }
            }
        }
        let mut created = Vec::new();
        for (old, i) in moved {
            let new = entries[i].id.clone();
            self.pinned.remove(&old);
            if let Some(pin) = Pin::of(&entries[i], now) {
                self.pinned.insert(new.clone(), pin);
            }
            if old != new {
                self.aliases.insert(old.clone(), new.clone());
                created.push(Aliased { old, new });
            }
        }
        // An alias never hides a current id.
        let current: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        self.aliases.retain(|old, new| !current.contains(old.as_str()) && old != new);
        created
    }
}

pub(crate) const FILE: &str = "model-ids.json";

/// `name-2` → `name`: the suffix the scan adds to tell same-named files apart.
fn strip_suffix(id: &str) -> &str {
    match id.rsplit_once('-') {
        Some((base, n)) if !base.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn entry(id: &str, path: &str, size: u64) -> CatalogEntry {
        CatalogEntry {
            id: id.into(),
            display_name: id.into(),
            format: ModelFormat::Gguf,
            path: Some(PathBuf::from(path)),
            shard_count: 1,
            size_bytes: size,
            source: "folder".into(),
            repo: None,
            model_ref: None,
            gguf: None,
            quant: Some("Q4_K_M".into()),
            is_draft: false,
            mmproj: None,
            draft_candidates: vec![],
            engines: vec![],
            preferred_engine: None,
        }
    }

    fn ids(entries: &[CatalogEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.id.as_str()).collect()
    }

    #[test]
    fn a_pinned_file_keeps_its_id_when_scan_order_changes() {
        let mut first = vec![entry("model", "/a/model.gguf", 10), entry("model-2", "/b/model.gguf", 20)];
        let mut map = ModelIds::default();
        assert!(map.pin(&first, ["model-2"], NOW));
        assert!(!map.pin(&first, ["model-2"], NOW));
        assert!(map.apply(&mut first, NOW).is_empty());
        assert_eq!(ids(&first), ["model", "model-2"]);
        // A folder added in front: the scan now finds /b first.
        let mut next = vec![entry("model", "/b/model.gguf", 20), entry("model-2", "/a/model.gguf", 10)];
        assert!(map.apply(&mut next, NOW).is_empty());
        assert_eq!(ids(&next), ["model-2", "model"]);
        assert_eq!(next[0].path.as_deref(), Some(Path::new("/b/model.gguf")));
    }

    #[test]
    fn other_models_are_renamed_around_a_pinned_one() {
        let mut map = ModelIds::default();
        map.pin(&[entry("model", "/a/model.gguf", 10)], ["model"], NOW);
        let mut scan = vec![entry("model", "/new/model.gguf", 30), entry("model-2", "/a/model.gguf", 10), entry("x", "/x.gguf", 1)];
        scan[2].draft_candidates = vec!["model".into()];
        map.apply(&mut scan, NOW);
        assert_eq!(ids(&scan), ["model-2", "model", "x"]);
        assert_eq!(scan[2].draft_candidates, ["model-2"]);
    }

    #[test]
    fn a_renamed_or_moved_file_keeps_its_old_id_as_an_alias() {
        let mut map = ModelIds::default();
        map.pin(&[entry("old-name", "/m/old-name.gguf", 42)], ["old-name"], NOW);
        let mut renamed = vec![entry("new-name", "/m/new-name.gguf", 42)];
        renamed[0].gguf = None;
        // Renamed: the file name differs, so it needs the GGUF name to match.
        assert!(map.apply(&mut renamed, NOW).is_empty());
        let mut map2 = ModelIds::default();
        let mut pinned = entry("old-name", "/m/old-name.gguf", 42);
        pinned.gguf = Some(crate::detect::gguf::GgufInfo { name: Some("Model".into()), ..Default::default() });
        map2.pin(&[pinned.clone()], ["old-name"], NOW);
        let mut renamed = vec![entry("new-name", "/m/new-name.gguf", 42)];
        renamed[0].gguf = pinned.gguf.clone();
        assert_eq!(map2.apply(&mut renamed, NOW), [Aliased { old: "old-name".into(), new: "new-name".into() }]);
        assert_eq!(map2.resolve("old-name", |id| id == "new-name").as_deref(), Some("new-name"));
        assert_eq!(map2.aliases_of("new-name"), ["old-name"]);
        assert!(map2.pinned.contains_key("new-name") && !map2.pinned.contains_key("old-name"));

        // Moved to another folder: same file name and size.
        let mut moved = vec![entry("old-name", "/elsewhere/old-name.gguf", 42)];
        assert!(map.apply(&mut moved, NOW).is_empty(), "same id, no alias needed");
        assert_eq!(map.pinned["old-name"].path.as_deref(), Some(Path::new("/elsewhere/old-name.gguf")));
        // Moved twice and renamed: aliases chain.
        let mut again = vec![entry("third", "/z/third.gguf", 42)];
        again[0].gguf = pinned.gguf.clone();
        map2.apply(&mut again, NOW);
        assert_eq!(map2.resolve("old-name", |id| id == "third").as_deref(), Some("third"));
        assert_eq!(map2.aliases_of("third"), ["new-name", "old-name"]);
    }

    #[test]
    fn an_ambiguous_or_missing_model_keeps_its_pin_without_an_alias() {
        let mut map = ModelIds::default();
        map.pin(&[entry("m", "/a/m.gguf", 5)], ["m"], NOW);
        // Unplugged drive: nothing matches.
        let mut none = vec![entry("other", "/b/other.gguf", 7)];
        assert!(map.apply(&mut none, NOW).is_empty());
        assert!(map.pinned.contains_key("m"));
        // Two copies: don't guess.
        let mut two = vec![entry("m", "/b/m.gguf", 5), entry("m-2", "/c/m.gguf", 5)];
        assert!(map.apply(&mut two, NOW).is_empty());
        assert!(map.aliases.is_empty());
    }

    #[test]
    fn a_current_id_wins_over_an_alias() {
        let mut map = ModelIds::default();
        map.aliases.insert("a".into(), "b".into());
        let mut scan = vec![entry("a", "/a.gguf", 1), entry("b", "/b.gguf", 2)];
        map.apply(&mut scan, NOW);
        assert!(map.aliases.is_empty());
        let map = ModelIds { aliases: BTreeMap::from([("a".into(), "b".into())]), ..Default::default() };
        assert_eq!(map.resolve("a", |id| id == "a" || id == "b").as_deref(), Some("a"));
        assert_eq!(map.resolve("a", |_| false), None);
    }

    #[test]
    fn a_missing_model_reserves_its_id_for_a_while() {
        let mut map = ModelIds::default();
        map.pin(&[entry("m", "/drive/m.gguf", 5)], ["m"], NOW);
        // The drive is unplugged and another file with the same name appears.
        let mut scan = vec![entry("m", "/home/m.gguf", 9)];
        map.apply(&mut scan, NOW + DAY);
        assert_eq!(ids(&scan), ["m-2"]);
        // Long gone: the id is free again.
        let mut scan = vec![entry("m", "/home/m.gguf", 9)];
        map.apply(&mut scan, NOW + RESERVE_SECS + DAY);
        assert_eq!(ids(&scan), ["m"]);
    }

    #[test]
    fn a_published_custom_model_keeps_its_id_when_a_file_takes_the_name() {
        let mut custom = entry("bar", "/unused", 0);
        custom.path = None;
        custom.format = ModelFormat::Remote;
        custom.display_name = "bar".into();
        let mut map = ModelIds::default();
        assert!(map.pin(&[custom.clone()], ["bar"], NOW));
        // A new folder holds bar.gguf; the scan lists the file first and the custom model as bar-2.
        let mut renamed = custom.clone();
        renamed.id = "bar-2".into();
        let mut scan = vec![entry("bar", "/new/bar.gguf", 3), renamed];
        assert!(map.apply(&mut scan, NOW).is_empty());
        assert_eq!(ids(&scan), ["bar-2", "bar"]);
        assert_eq!(scan[1].format, ModelFormat::Remote);
    }

    #[test]
    fn seen_is_refreshed_at_most_daily() {
        let mut map = ModelIds::default();
        let catalog = [entry("m", "/a/m.gguf", 5)];
        assert!(map.pin(&catalog, ["m"], NOW));
        assert!(!map.pin(&catalog, ["m"], NOW + 60));
        assert!(map.pin(&catalog, ["m"], NOW + 2 * DAY));
        assert_eq!(map.pinned["m"].seen, NOW + 2 * DAY);
    }
}
