use anyhow::Result;
use semver::Version;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

#[derive(Serialize)]
pub(crate) struct Update {
    version: String,
    url: String,
}

fn latest_update(current: &Version, releases: Vec<Release>) -> Option<Update> {
    let (version, tag) = releases
        .into_iter()
        .filter_map(|release| {
            let tag = release.tag_name;
            let version = Version::parse(tag.strip_prefix('v').unwrap_or(&tag)).ok()?;
            if release.draft || (current.pre.is_empty() && (release.prerelease || !version.pre.is_empty())) {
                return None;
            }
            version.cmp_precedence(current).is_gt().then_some((version, tag))
        })
        .max_by(|(a, _), (b, _)| a.cmp_precedence(b))?;
    Some(Update { version: version.to_string(), url: format!("https://github.com/ZephieT/LocalModelManager/releases/tag/{tag}") })
}

pub(crate) async fn check() -> Result<Option<Update>> {
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let http = reqwest::Client::builder().user_agent("Local-Model-Manager").build()?;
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
            let releases = tags.iter().map(|&(tag, prerelease, draft)| Release { tag_name: tag.into(), prerelease, draft }).collect();
            latest_update(&Version::parse(installed).unwrap(), releases).map(|u| u.version)
        };
        let tags = [("v1.1.0-alpha.10", true, false), ("v1.1.0-alpha.4", true, false), ("v1.0.1", false, false), ("v2.0.0", false, true)];
        assert_eq!(check("1.0.0", &tags).as_deref(), Some("1.0.1"));
        assert_eq!(check("1.1.0-alpha.4", &tags).as_deref(), Some("1.1.0-alpha.10"));
        assert_eq!(check("1.1.0-rc.1", &[("v1.1.0", false, false)]).as_deref(), Some("1.1.0"));
        assert_eq!(check("1.1.0", &tags), None);
        assert_eq!(check("1.0.1", &[("v1.0.1+build.2", false, false)]), None);
    }
}
