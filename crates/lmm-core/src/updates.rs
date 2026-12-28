//! Looks for a newer release of this app on GitHub. A stable version is only offered
//! stable releases, a prerelease also newer prereleases. The desktop shell downloads
//! and installs what is found here when the release carries an update manifest.

use anyhow::Result;
use semver::Version;
use serde::{Deserialize, Serialize};

const REPOSITORY: &str = "https://github.com/ZephieT/LocalModelManager";

/// The release asset that lists the signed packages (see tools/release/update_manifest.py).
const MANIFEST: &str = "latest.json";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Update {
    pub version: String,
    /// The release page.
    pub url: String,
    /// The release carries signed packages the desktop app can install by itself.
    pub in_app: bool,
    #[serde(skip)]
    pub manifest_url: String,
}

fn latest_update(current: &Version, releases: Vec<Release>) -> Option<Update> {
    let (version, tag, in_app) = releases
        .into_iter()
        .filter_map(|release| {
            let in_app = release.assets.iter().any(|a| a.name == MANIFEST);
            let tag = release.tag_name;
            let version = Version::parse(tag.strip_prefix('v').unwrap_or(&tag)).ok()?;
            if release.draft || (current.pre.is_empty() && (release.prerelease || !version.pre.is_empty())) {
                return None;
            }
            version.cmp_precedence(current).is_gt().then_some((version, tag, in_app))
        })
        .max_by(|(a, ..), (b, ..)| a.cmp_precedence(b))?;
    Some(Update {
        version: version.to_string(),
        url: format!("{REPOSITORY}/releases/tag/{tag}"),
        in_app,
        manifest_url: format!("{REPOSITORY}/releases/download/{tag}/{MANIFEST}"),
    })
}

pub async fn check() -> Result<Option<Update>> {
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let http = reqwest::Client::builder()
        .user_agent("Local-Model-Manager")
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let mut releases = Vec::new();
    for page in 1.. {
        let response = http
            .get("https://api.github.com/repos/ZephieT/LocalModelManager/releases")
            .query(&[("per_page", 100), ("page", page)])
            .send()
            .await?
            .error_for_status()?;
        let batch = response.json::<Vec<Release>>().await?;
        let last_page = batch.len() < 100;
        releases.extend(batch);
        if last_page {
            break;
        }
    }
    Ok(latest_update(&current, releases))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_follow_release_channel_and_semver_precedence() {
        let check = |installed: &str, tags: &[(&str, bool, bool)]| {
            let releases =
                tags.iter().map(|&(tag, prerelease, draft)| Release { tag_name: tag.into(), prerelease, draft, assets: vec![] }).collect();
            latest_update(&Version::parse(installed).unwrap(), releases).map(|u| u.version)
        };
        let tags = [("v1.1.0-alpha.10", true, false), ("v1.1.0-alpha.4", true, false), ("v1.0.1", false, false), ("v2.0.0", false, true)];
        assert_eq!(check("1.0.0", &tags).as_deref(), Some("1.0.1"));
        assert_eq!(check("1.1.0-alpha.4", &tags).as_deref(), Some("1.1.0-alpha.10"));
        assert_eq!(check("1.1.0-rc.1", &[("v1.1.0", false, false)]).as_deref(), Some("1.1.0"));
        assert_eq!(check("1.1.0", &tags), None);
        assert_eq!(check("1.0.1", &[("v1.0.1+build.2", false, false)]), None);
        // 1.2: stable copies aren't offered the betas, and a beta moves on to the final version.
        let beta = ("v1.2.0-beta.1", true, false);
        assert_eq!(check("1.1.1", &[beta]), None);
        assert_eq!(check("1.1.2-rc.1", &[beta]).as_deref(), Some("1.2.0-beta.1"));
        assert_eq!(check("1.2.0-beta.1", &[beta, ("v1.1.1", false, false)]), None);
        assert_eq!(check("1.2.0-beta.1", &[beta, ("v1.2.0-beta.2", true, false)]).as_deref(), Some("1.2.0-beta.2"));
        assert_eq!(check("1.2.0-beta.2", &[beta, ("v1.2.0", false, false)]).as_deref(), Some("1.2.0"));
        assert_eq!(check("1.2.0", &[beta]), None);
    }

    #[test]
    fn only_a_release_with_a_manifest_installs_in_the_app() {
        let check = |assets: &str| {
            let releases = format!(r#"[{{"tag_name":"v1.2.0-beta.2","draft":false,"prerelease":true,"assets":{assets}}}]"#);
            latest_update(&Version::parse("1.2.0-beta.1").unwrap(), serde_json::from_str(&releases).unwrap()).unwrap()
        };
        assert!(!check(r#"[{"name":"Local.Model.Manager_1.2.0-beta.2_aarch64.dmg"}]"#).in_app);
        let update = check(r#"[{"name":"latest.json","size":900}]"#);
        assert!(update.in_app);
        assert_eq!(update.manifest_url, "https://github.com/ZephieT/LocalModelManager/releases/download/v1.2.0-beta.2/latest.json");
    }
}
