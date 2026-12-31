//! Tells the user when an engine's project has released a newer version than the one
//! installed. Runs only when asked; nothing is downloaded or installed.
//!
//! Where releases live is manifest data (`[releases]`, see docs/ENGINES.md), and a manifest
//! may come from anywhere. So it names only a GitHub repository: every address is built here,
//! nothing but api.github.com is contacted, and no link is taken from an answer.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use anyhow::{bail, Result};
use futures_util::future::join_all;
use futures_util::StreamExt;
use reqwest::{redirect, StatusCode};
use semver::Prerelease;
use serde::{Deserialize, Serialize};

const API: &str = "https://api.github.com";
const SITE: &str = "https://github.com";
const TIMEOUT: Duration = Duration::from_secs(15);

/// An answer larger than this isn't a release list. Ten llama.cpp builds take about 350 KB.
const MAX_ANSWER: usize = 4 << 20;

/// Where an engine's project publishes its releases.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Releases {
    /// "owner/repo" on GitHub.
    pub github: String,
    /// Letters before the number in the tags of numbered builds ("b" for "b13005"). Such a
    /// project publishes its builds as prereleases beside the stable versions; an installed
    /// engine that only knows its build number is compared with those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_tag: Option<String>,
}

impl Releases {
    pub fn validate(&self) -> Result<()> {
        if self.repository().is_none() {
            bail!("releases.github must be a GitHub repository written as \"owner/repo\"");
        }
        if self.build_tag.as_ref().is_some_and(|t| t.is_empty() || t.len() > 20 || !t.bytes().all(|b| b.is_ascii_alphabetic())) {
            bail!("releases.build_tag must be the letters before the build number, such as \"b\"");
        }
        Ok(())
    }

    /// The repository, only when it can't change which address is asked.
    fn repository(&self) -> Option<&str> {
        let (owner, name) = self.github.split_once('/')?;
        let owner_ok = (1..=39).contains(&owner.len())
            && !owner.starts_with('-')
            && !owner.ends_with('-')
            && owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let name_ok = (1..=100).contains(&name.len()) && !matches!(name, "." | "..") && name.bytes().all(tag_byte);
        (owner_ok && name_ok).then_some(self.github.as_str())
    }
}

fn tag_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

/// An installed engine to look up.
pub struct Installed {
    pub id: String,
    /// What the engine printed as its version.
    pub version: Option<String>,
    pub releases: Releases,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct EngineUpdate {
    pub id: String,
    /// The version text this result is about; it is out of date once the engine reports another.
    pub version: Option<String>,
    pub installed: Option<String>,
    pub latest: Option<String>,
    /// None when that can't be told; `code` then says why.
    pub newer: Option<bool>,
    /// The page of the newest release.
    pub url: Option<String>,
    pub code: Option<Code>,
}

/// A stable code the page has a text for.
type Code = &'static str;

/// A version number: "1.7.7", "1.123.1", "1.3.0-rc.1", or a build number alone.
#[derive(Debug, Clone, PartialEq)]
struct Version {
    numbers: Vec<u64>,
    pre: Prerelease,
}

/// Words that make what follows a hyphen a prerelease. Anything else there ("-arm64",
/// "-15-gabc1234") doesn't make a version older.
const PRERELEASE: &[&str] = &["alpha", "beta", "rc", "dev", "pre", "preview", "nightly", "canary"];

impl Version {
    /// Reads the first number in a text that can be a version. When that one is written in a
    /// way we don't know there is no version, rather than a guess from a later number.
    fn read(text: &str, build_tag: Option<&str>) -> Option<Self> {
        let bytes = text.as_bytes();
        let mut at = 0;
        loop {
            at += bytes[at..].iter().position(u8::is_ascii_digit)?;
            let word = at - bytes[..at].iter().rev().take_while(|b| b.is_ascii_alphanumeric()).count();
            let lead = &text[word..at];
            if lead.is_empty() || lead.eq_ignore_ascii_case("v") || Some(lead) == build_tag {
                break;
            }
            // Part of a name, like "arm64".
            at += bytes[at..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
        }
        let digits = bytes[at..].iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
        let number = text[at..at + digits].trim_end_matches('.');
        let rest = &text[at + number.len()..];
        // "0a069810e" is a commit; "1.0rc1" and "1.0.dev2" are spellings we can't order.
        if rest.trim_start_matches('.').starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        let numbers = number
            .split('.')
            // "0.00.012" is a time in a log line, "2026.01.05" a date.
            .map(|n| if n.len() > 1 && n.starts_with('0') { None } else { n.parse().ok() })
            .collect::<Option<Vec<u64>>>()?;
        let pre = match rest.strip_prefix('-') {
            Some(suffix) if PRERELEASE.contains(&&suffix[..suffix.bytes().take_while(u8::is_ascii_alphabetic).count()]) => {
                let end = suffix.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')).count();
                Prerelease::new(&suffix[..end]).ok()?
            }
            _ => Prerelease::EMPTY,
        };
        Some(Self { numbers, pre })
    }

    /// The installed version, from the text the engine printed.
    fn installed(text: &str, build_tag: Option<&str>) -> Option<Self> {
        // Building without the project's history numbers a build 0 or 1.
        Self::read(text, build_tag).filter(|v| !v.is_build() || v.numbers[0] > 1)
    }

    fn is_build(&self) -> bool {
        self.numbers.len() == 1
    }

    /// None for a build number against a version: they count different things.
    fn compare(&self, other: &Self) -> Option<Ordering> {
        if self.is_build() != other.is_build() {
            return None;
        }
        let length = self.numbers.len().max(other.numbers.len());
        let padded = |v: &Self| (0..length).map(|i| v.numbers.get(i).copied().unwrap_or(0)).collect::<Vec<_>>();
        Some(padded(self).cmp(&padded(other)).then_with(|| self.pre.cmp(&other.pre)))
    }

    /// As the project writes it: "b13005", "1.7.7".
    fn label(&self, build_tag: Option<&str>) -> String {
        format!("{}{self}", build_tag.filter(|_| self.is_build()).unwrap_or_default())
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.numbers.iter().map(u64::to_string).collect::<Vec<_>>().join("."))?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
}

/// Which release of a repository to look for: the latest stable one, or the highest build.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Lookup {
    repository: String,
    build_tag: Option<String>,
}

impl Lookup {
    fn new(engine: &Installed, installed: Option<&Version>) -> Option<Self> {
        engine.releases.validate().ok()?;
        Some(Self {
            repository: engine.releases.repository()?.to_owned(),
            build_tag: engine.releases.build_tag.clone().filter(|_| installed.is_some_and(Version::is_build)),
        })
    }

    async fn tag(&self, http: &reqwest::Client, api: &str) -> Result<String, Code> {
        let releases = format!("{api}/repos/{}/releases", self.repository);
        let Some(prefix) = &self.build_tag else {
            let release: Release = answer(http.get(format!("{releases}/latest"))).await?;
            return Ok(release.tag_name);
        };
        let builds: Vec<Release> = answer(http.get(releases).query(&[("per_page", 10)])).await?;
        let number = |r: Release| r.tag_name.strip_prefix(prefix.as_str())?.parse::<u64>().ok().filter(|_| !r.draft);
        builds.into_iter().filter_map(number).max().map(|n| format!("{prefix}{n}")).ok_or("no_release")
    }
}

async fn answer<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, Code> {
    let failed = |e: reqwest::Error| if e.is_timeout() { "timeout" } else { "network" };
    let response = request.header("Accept", "application/vnd.github+json").send().await.map_err(failed)?;
    let (status, headers) = (response.status(), response.headers().clone());
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        body.extend_from_slice(&chunk.map_err(failed)?);
        if body.len() > MAX_ANSWER {
            return Err("bad_response");
        }
    }
    match status {
        StatusCode::OK => serde_json::from_slice(&body).map_err(|_| "bad_response"),
        StatusCode::NOT_FOUND => Err("no_release"),
        StatusCode::TOO_MANY_REQUESTS => Err("rate_limited"),
        // A proxy or firewall answers 403 too, so look for GitHub's own signs.
        StatusCode::FORBIDDEN
            if headers.get("x-ratelimit-remaining").is_some_and(|n| n == "0")
                || headers.contains_key("retry-after")
                || String::from_utf8_lossy(&body).to_lowercase().contains("rate limit") =>
        {
            Err("rate_limited")
        }
        _ => Err("http_error"),
    }
}

fn result(engine: &Installed, found: Result<&String, Code>) -> EngineUpdate {
    let build_tag = engine.releases.build_tag.as_deref();
    let installed = engine.version.as_deref().and_then(|v| Version::installed(v, build_tag));
    let mut row = EngineUpdate {
        id: engine.id.clone(),
        version: engine.version.clone(),
        installed: installed.as_ref().map(|v| v.label(build_tag)),
        latest: None,
        newer: None,
        url: None,
        code: None,
    };
    let tag = match found {
        Ok(tag) => tag,
        Err(code) => {
            row.code = Some(code);
            return row;
        }
    };
    let latest = Version::read(tag, build_tag);
    row.latest = Some(latest.as_ref().map_or_else(|| tag.clone(), |v| v.label(build_tag)));
    // A tag with other characters would need escaping; its release just gets no link.
    if tag.bytes().all(|b| tag_byte(b) || b == b'+') && !matches!(tag.as_str(), "" | "." | "..") {
        row.url = Some(format!("{SITE}/{}/releases/tag/{tag}", engine.releases.github));
    }
    row.newer = installed.zip(latest).and_then(|(i, l)| l.compare(&i)).map(Ordering::is_gt);
    row.code = row.newer.is_none().then_some("not_comparable");
    row
}

/// Asks once per repository, all at the same time. A repository that can't be read only
/// affects its own engines.
pub async fn check(engines: &[Installed]) -> Vec<EngineUpdate> {
    check_at(API, TIMEOUT, engines).await
}

/// `api` stands in for api.github.com in tests.
async fn check_at(api: &str, timeout: Duration, engines: &[Installed]) -> Vec<EngineUpdate> {
    let lookup = |e: &Installed| {
        let installed = e.version.as_deref().and_then(|v| Version::installed(v, e.releases.build_tag.as_deref()));
        Lookup::new(e, installed.as_ref())
    };
    let home = reqwest::Url::parse(api).map(|u| u.origin());
    // Uses the system's proxy, like the app's own update check. GitHub redirects a renamed
    // repository to another address of the same API; follow it nowhere else.
    let http = reqwest::Client::builder()
        .user_agent("Local-Model-Manager")
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .timeout(timeout)
        .redirect(redirect::Policy::custom(move |next| {
            if next.previous().len() <= 3 && home.as_ref().is_ok_and(|h| *h == next.url().origin()) {
                next.follow()
            } else {
                next.stop()
            }
        }))
        .build();
    let mut found: BTreeMap<Lookup, Result<String, Code>> =
        engines.iter().filter_map(lookup).map(|wanted| (wanted, Err("network"))).collect();
    if let Ok(http) = &http {
        join_all(found.iter_mut().map(|(wanted, tag)| async move { *tag = wanted.tag(http, api).await })).await;
    }
    engines
        .iter()
        .map(|e| match lookup(e) {
            Some(wanted) => result(e, found[&wanted].as_ref().map_err(|code| *code)),
            None => result(e, Err("bad_repository")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, RawQuery, State};
    use axum::http::{HeaderMap, Uri};
    use axum::response::{IntoResponse, Redirect, Response};
    use axum::routing::get;
    use std::sync::{Arc, Mutex};

    fn read(text: &str) -> Option<String> {
        Version::installed(text, Some("b")).map(|v| v.label(Some("b")))
    }

    #[test]
    fn versions_are_read_from_what_engines_print() {
        for (text, version) in [
            ("version: 13005 (0a069810e)", "b13005"),
            // llama.cpp since its 1.0.
            ("version: 1.2.0 (build 13005, commit 0a069810e)", "1.2.0"),
            ("Splash 1.7.7", "1.7.7"),
            ("1.123.1", "1.123.1"),
            ("tool v2.0", "2.0"),
            ("engine 1.3.0-rc.1", "1.3.0-rc.1"),
            ("engine 1.3.0-dev (abc)", "1.3.0-dev"),
            ("Version 1.7.7.", "1.7.7"),
            // Runtime folder names, used when the engine prints nothing.
            ("llama-b13005", "b13005"),
            ("splash-1.7.7-arm64-macos26", "1.7.7"),
            ("arm64 build of llama3 runner 2.1", "2.1"),
            ("1.2.0-15-gabc1234", "1.2.0"),
            ("引擎 1.2.0", "1.2.0"),
        ] {
            assert_eq!(read(text).as_deref(), Some(version), "{text}");
        }
    }

    #[test]
    fn unclear_versions_are_not_guessed() {
        for text in [
            "",
            "unknown",
            "version: unknown (0a069810e)",
            "commit 0a069810e, 1.2.0",
            "0.32.0rc1",
            "0.32.3.dev20261201",
            "0.00.012.345 I log line",
            "version: 0 (unknown)",
            "version: 1 (0a069810e)",
            "1..2",
            "99999999999999999999999",
            "usage: serve [-h]",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn versions_compare_by_number() {
        let compare = |a: &str, b: &str| Version::read(a, Some("b")).unwrap().compare(&Version::read(b, Some("b")).unwrap());
        assert_eq!(compare("b13005", "b9999"), Some(Ordering::Greater));
        assert_eq!(compare("version: 13005 (0a069810e)", "b13005"), Some(Ordering::Equal));
        assert_eq!(compare("1.9.3", "1.10.0"), Some(Ordering::Less));
        assert_eq!(compare("Splash 1.7.7", "v1.7.7"), Some(Ordering::Equal));
        assert_eq!(compare("1.66", "v1.66.0"), Some(Ordering::Equal));
        assert_eq!(compare("1.3.0-rc.2", "1.3.0-rc.10"), Some(Ordering::Less));
        assert_eq!(compare("1.3.0", "1.3.0-rc.10"), Some(Ordering::Greater));
        // A build number says nothing about a version.
        assert_eq!(compare("version: 13005 (0a069810e)", "v1.2.0"), None);
        assert_eq!(compare("1.2.0", "b13005"), None);
    }

    fn engine(id: &str, version: &str, github: &str, build_tag: Option<&str>) -> Installed {
        Installed {
            id: id.into(),
            version: Some(version.into()),
            releases: Releases { github: github.into(), build_tag: build_tag.map(Into::into) },
        }
    }

    #[test]
    fn a_result_never_claims_an_update_it_cannot_tell() {
        let row = |version: &str, tag: &str| result(&engine("e", version, "o/r", Some("b")), Ok(&tag.to_owned()));
        let newer = row("version: 13005 (0a069810e)", "b13120");
        assert_eq!((newer.installed.as_deref(), newer.latest.as_deref(), newer.newer), (Some("b13005"), Some("b13120"), Some(true)));
        assert_eq!(newer.url.as_deref(), Some("https://github.com/o/r/releases/tag/b13120"));
        assert_eq!(newer.code, None);
        assert_eq!(row("Splash 1.9.3", "1.9.3").newer, Some(false));
        assert_eq!(row("Splash 2.0.0", "1.9.3").newer, Some(false), "installed is ahead");
        for (version, tag) in [("garbage", "v1.2.0"), ("1.2.0", "test_data"), ("version: 13005 (0a069810e)", "v1.2.0")] {
            let row = row(version, tag);
            assert_eq!((row.newer, row.code), (None, Some("not_comparable")), "{version} {tag}");
            assert!(row.latest.is_some() && row.url.is_some());
        }
        // The link is built from plain tags only.
        for tag in ["1.2.0/../../../settings", "1.2.0?x", "1.2.0#x", "1.2.0 x", "..", ""] {
            assert_eq!(row("1.0.0", tag).url, None, "{tag}");
        }
    }

    #[test]
    fn a_manifest_names_a_repository_and_nothing_else() {
        let ok = |github: &str| Releases { github: github.into(), build_tag: None }.validate().is_ok();
        for good in ["ggml-org/llama.cpp", "incoai/splash", "a/b_c-d.e"] {
            assert!(ok(good), "{good}");
        }
        for bad in [
            "",
            "owner",
            "/repo",
            "owner/",
            "a/b/c",
            "https://example.com/a",
            "a/..",
            "../b",
            "a/b?x=1",
            "a/b#c",
            "a/b%2f",
            "a@example.com/b",
            "a b/c",
            "-a/b",
            "例/b",
            "a/b\n",
            "a\\b/c",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        for (tag, good) in [("b", true), ("build", true), ("", false), ("b1", false), ("b/", false)] {
            assert_eq!(Releases { github: "a/b".into(), build_tag: Some(tag.into()) }.validate().is_ok(), good, "{tag}");
        }
    }

    type Seen = Arc<Mutex<Vec<String>>>;

    async fn releases(State(seen): State<Seen>, uri: Uri, Path((_, repo)): Path<(String, String)>, RawQuery(query): RawQuery) -> Response {
        seen.lock().unwrap().push(uri.to_string());
        if query.is_some() {
            // The newest build is not always first, and stable versions stand between builds.
            return r#"[{"tag_name":"b13119","prerelease":true},{"tag_name":"v1.3.0"},{"tag_name":"b13120","prerelease":true},
                {"tag_name":"b99999","draft":true},{"tag_name":"b13200-test"}]"#
                .into_response();
        }
        match repo.as_str() {
            "stable" => r#"{"tag_name":"v1.3.0","html_url":"https://example.com/","draft":false}"#.into_response(),
            "limited" => (StatusCode::FORBIDDEN, [("x-ratelimit-remaining", "0")], "{}").into_response(),
            "secondary" => (StatusCode::FORBIDDEN, r#"{"message":"You have exceeded a secondary rate limit."}"#).into_response(),
            "many" => StatusCode::TOO_MANY_REQUESTS.into_response(),
            "blocked" => (StatusCode::FORBIDDEN, "blocked by policy").into_response(),
            "html" => "<html>sign in to this network</html>".into_response(),
            "huge" => vec![b' '; MAX_ANSWER + 1].into_response(),
            "slow" => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                "{}".into_response()
            }
            "renamed" => Redirect::permanent("/repos/o/stable/releases/latest").into_response(),
            // The same server under another name: a different origin.
            "elsewhere" => {
                let headers: HeaderMap = HeaderMap::new();
                let to = seen.lock().unwrap()[0].clone();
                (StatusCode::FOUND, headers, [("location", to)]).into_response()
            }
            "broken" => StatusCode::BAD_GATEWAY.into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn github() -> (String, Seen) {
        let seen = Seen::default();
        let app = axum::Router::new()
            .route("/repos/{owner}/{repo}/releases/latest", get(releases))
            .route("/repos/{owner}/{repo}/releases", get(releases))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (base, seen)
    }

    #[tokio::test]
    async fn each_failure_has_its_own_code_and_spares_the_other_engines() {
        let (base, _) = github().await;
        let cases = [
            ("stable", None),
            ("renamed", None),
            ("missing", Some("no_release")),
            ("limited", Some("rate_limited")),
            ("secondary", Some("rate_limited")),
            ("many", Some("rate_limited")),
            ("blocked", Some("http_error")),
            ("broken", Some("http_error")),
            ("html", Some("bad_response")),
            ("huge", Some("bad_response")),
            ("slow", Some("timeout")),
        ];
        let engines: Vec<_> = cases.iter().map(|(repo, _)| engine(repo, "1.2.0", &format!("o/{repo}"), None)).collect();
        let rows = check_at(&base, Duration::from_secs(3), &engines).await;
        for ((repo, code), row) in cases.iter().zip(&rows) {
            assert_eq!((row.id.as_str(), row.code), (*repo, *code));
            assert_eq!(row.newer, code.is_none().then_some(true), "{repo}");
            assert_eq!(row.installed.as_deref(), Some("1.2.0"));
        }
        assert_eq!(rows[0].url.as_deref(), Some("https://github.com/o/stable/releases/tag/v1.3.0"), "not the answer's own link");

        let gone = check_at("http://127.0.0.1:1", Duration::from_secs(3), &[engine("a", "1.2.0", "o/stable", None)]).await;
        assert_eq!((gone[0].newer, gone[0].code), (None, Some("network")));
    }

    #[tokio::test]
    async fn a_redirect_to_another_server_is_not_followed() {
        let (base, seen) = github().await;
        let (other, reached) = github().await;
        seen.lock().unwrap().push(format!("{other}/repos/o/stable/releases/latest"));
        let rows = check_at(&base, Duration::from_secs(3), &[engine("a", "1.2.0", "o/elsewhere", None)]).await;
        assert_eq!((rows[0].newer, rows[0].code), (None, Some("http_error")));
        assert!(reached.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_repository_is_asked_once_and_a_bad_one_never() {
        let (base, seen) = github().await;
        let engines = [
            engine("old-build", "version: 13005 (0a069810e)", "o/stable", Some("b")),
            engine("new-build", "version: 13120 (0a069810e)", "o/stable", Some("b")),
            engine("version", "version: 1.2.0 (build 13005, commit 0a069810e)", "o/stable", Some("b")),
            engine("silent", "", "o/stable", Some("b")),
            engine("bad", "1.0.0", "o/stable/../../x", None),
        ];
        let rows = check_at(&base, Duration::from_secs(3), &engines).await;
        let brief: Vec<_> = rows.iter().map(|r| (r.latest.as_deref(), r.newer, r.code)).collect();
        assert_eq!(
            brief,
            [
                (Some("b13120"), Some(true), None),
                (Some("b13120"), Some(false), None),
                (Some("1.3.0"), Some(true), None),
                (Some("1.3.0"), None, Some("not_comparable")),
                (None, None, Some("bad_repository")),
            ]
        );
        let mut asked = seen.lock().unwrap().clone();
        asked.sort();
        assert_eq!(asked, ["/repos/o/stable/releases/latest", "/repos/o/stable/releases?per_page=10"]);
    }
}
