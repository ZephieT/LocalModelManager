//! Leftovers of the app's old identifier. Up to 1.1.1 it was `dev.localmodelmanager.app`.
//!
//! The config folder never depended on it. The web view's storage does, and up to 1.1.1
//! the theme lived only there. So the first start under the new identifier copies that
//! storage; the page then moves the theme into settings.json as it does on any upgrade.
//! The old folder stays, so going back to an older version still works.

use std::path::{Path, PathBuf};

const OLD: &str = "dev.localmodelmanager.app";

/// Where the web view keeps localStorage for an identifier, and the part of it to copy.
fn storage(identifier: &str) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(dirs::home_dir()?.join("Library/WebKit").join(identifier))
    } else if cfg!(windows) {
        // The rest of the WebView2 folder is cache.
        Some(dirs::data_local_dir()?.join(identifier).join(r"EBWebView\Default\Local Storage"))
    } else {
        Some(dirs::data_local_dir()?.join(identifier).join("localstorage"))
    }
}

/// Runs before the window exists, so nothing has the storage open.
pub fn carry_over_storage(identifier: &str) {
    let (Some(old), Some(new)) = (storage(OLD), storage(identifier)) else {
        return;
    };
    match copy_once(&old, &new) {
        Ok(true) => tracing::info!("copied the web view storage of {OLD}"),
        Ok(false) => {}
        // Only the theme is lost; the app works without it.
        Err(e) => tracing::warn!("cannot copy the web view storage of {OLD}: {e}"),
    }
}

/// Copies `old` to `new` unless `new` exists. A copy that fails halfway leaves no `new`.
fn copy_once(old: &Path, new: &Path) -> std::io::Result<bool> {
    if !old.is_dir() || new.exists() {
        return Ok(false);
    }
    let Some(parent) = new.parent() else {
        return Ok(false);
    };
    std::fs::create_dir_all(parent)?;
    let partial = new.with_extension("copying");
    let _ = std::fs::remove_dir_all(&partial);
    copy_dir(old, &partial).and_then(|()| std::fs::rename(&partial, new)).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&partial);
    })?;
    Ok(true)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &to.join(entry.file_name()))?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_is_copied_once_and_the_old_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("dev.old.app"), dir.path().join("deep/dev.new.desktop"));
        assert!(!copy_once(&old, &new).unwrap(), "nothing to copy on a fresh install");
        std::fs::create_dir_all(old.join("WebsiteData/Default")).unwrap();
        std::fs::write(old.join("WebsiteData/Default/salt"), "s").unwrap();
        assert!(copy_once(&old, &new).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("WebsiteData/Default/salt")).unwrap(), "s");
        assert!(old.join("WebsiteData/Default/salt").exists());
        std::fs::write(new.join("WebsiteData/Default/salt"), "newer").unwrap();
        assert!(!copy_once(&old, &new).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("WebsiteData/Default/salt")).unwrap(), "newer");
        assert!(!dir.path().join("deep/dev.new.copying").exists());
    }
}
