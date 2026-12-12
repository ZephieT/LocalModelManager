//! Look for optional engines without running them or changing model selection.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::running::ServiceStatus;
use crate::engine;

#[derive(Debug, Serialize)]
pub(crate) struct Discovery {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub preset: String,
    pub base_url: Option<String>,
    pub cli_only: bool,
    pub service_status: Option<ServiceStatus>,
}

#[derive(Deserialize)]
struct Rules {
    program: Vec<Program>,
}

#[derive(Deserialize)]
struct Program {
    id: String,
    name: String,
    cli_name: Option<String>,
    commands: Vec<String>,
    mac_app: Option<String>,
    windows_app: Option<String>,
    #[serde(default)]
    search_dirs: Vec<String>,
    port: Option<u16>,
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

fn app_paths(rule: &Program) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(app) = &rule.mac_app {
            paths.push(Path::new("/Applications").join(app));
            paths.push(engine::expand_home("~/Applications").join(app));
        }
    } else if cfg!(windows) {
        if let Some(app) = &rule.windows_app {
            if let Some(local) = dirs::data_local_dir() {
                paths.push(local.join("Programs").join(app));
            }
            if let Some(root) = std::env::var_os("ProgramFiles") {
                paths.push(PathBuf::from(root).join(app));
            }
        }
    }
    paths
}

fn command_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<_> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(engine::common_dirs());
    let bin = if cfg!(windows) { "Scripts" } else { "bin" };
    for key in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(root) = std::env::var_os(key) {
            dirs.push(PathBuf::from(root).join(bin));
        }
    }
    if cfg!(target_os = "macos") {
        dirs.extend(engine::glob_paths("~/Library/Python/*/bin"));
    } else if cfg!(windows) {
        dirs.extend(engine::glob_paths("~/AppData/Roaming/Python/Python*/Scripts"));
        dirs.extend(engine::glob_paths("~/AppData/Local/Programs/Python/Python*/Scripts"));
    }
    for pattern in [
        "~/.venvs/*",
        "~/venvs/*",
        "~/.virtualenvs/*",
        "~/.conda/envs/*",
        "~/miniconda3/envs/*",
        "~/anaconda3/envs/*",
        "~/miniforge3/envs/*",
        "~/.local/share/uv/tools/*",
        "~/.local/share/pipx/venvs/*",
    ] {
        let mut roots = engine::glob_paths(pattern);
        roots.sort();
        dirs.extend(roots.into_iter().map(|p| p.join(bin)));
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|p| p.is_absolute() && seen.insert(p.clone()));
    dirs
}

fn find_program(rule: &Program, dirs: &[PathBuf]) -> Option<(bool, PathBuf)> {
    if let Some(path) = app_paths(rule).into_iter().find(|p| executable(p)) {
        return Some((false, path));
    }
    let commands: Vec<_> = rule.commands.iter().map(|name| engine::exe_name(name)).collect();
    for dir in rule.search_dirs.iter().map(|s| engine::expand_home(s)).chain(dirs.iter().cloned()) {
        if let Some(path) = commands.iter().map(|cmd| dir.join(cmd)).find(|p| executable(p)) {
            return Some((rule.cli_name.is_some(), path));
        }
    }
    None
}

const RULES: &str = include_str!("../../../../engines/discovery.toml");

pub(crate) fn discover() -> Vec<Discovery> {
    let rules: Rules = toml::from_str(RULES).expect("invalid engine discovery rules");
    let dirs = command_dirs();
    let presets = crate::wizard::presets();
    let mut found = Vec::new();
    for rule in rules.program {
        let preset = if rule.port.is_some() { "remote" } else { &rule.id };
        if !presets.iter().any(|p| p.id == preset && p.supported_here) {
            continue;
        }
        let Some((cli_only, path)) = find_program(&rule, &dirs) else { continue };
        found.push(Discovery {
            name: if cli_only { rule.cli_name.unwrap_or(rule.name) } else { rule.name },
            cli_only,
            service_status: rule.port.map(|_| ServiceStatus::Unchecked),
            path,
            preset: preset.to_string(),
            id: rule.id,
            base_url: rule.port.map(|port| format!("http://127.0.0.1:{port}/v1")),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_matches_wizard_and_skips_invalid_commands() {
        let rules: Rules = toml::from_str(RULES).unwrap();
        let presets = crate::wizard::presets();
        let root = tempfile::tempdir().unwrap();
        let dirs = [root.path().join("first"), root.path().join("env with spaces")];
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
        }
        for rule in rules.program {
            if rule.port.is_none() {
                let preset = presets.iter().find(|p| p.id == rule.id).unwrap();
                let manifest = preset.manifest.as_ref().unwrap();
                assert!(rule.commands.contains(&manifest.executable));
            }
            if rule.mac_app.is_some() || rule.windows_app.is_some() {
                continue;
            }
            let command = engine::exe_name(&rule.commands[0]);
            let invalid = dirs[0].join(&command);
            std::fs::create_dir(&invalid).unwrap();
            assert!(find_program(&rule, &dirs).is_none());
            #[cfg(unix)]
            {
                std::fs::remove_dir(&invalid).unwrap();
                std::fs::write(&invalid, b"").unwrap();
                assert!(find_program(&rule, &dirs).is_none());
            }
            let valid = dirs[1].join(&command);
            std::fs::write(&valid, b"").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&valid, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            assert_eq!(find_program(&rule, &dirs).unwrap().1, valid);
        }
    }
}
