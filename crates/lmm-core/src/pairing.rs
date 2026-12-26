//! Pairing codes: a short code typed on another computer instead of a 64-character key.
//!
//! The sharing computer shows an 8-digit code for one device that its user named and gave
//! models. The other Manager sends the code once and gets that device's key back, exactly
//! the key "add device" would have shown. The code itself opens nothing else: it works once,
//! for five minutes, for five tries, only while sharing is on, and is never stored or logged.
//!
//! The exchange is as private as the connection: Tailscale encrypts it, a home network
//! doesn't. The same goes for every later request, which carries the key.
use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) const LIFETIME: Duration = Duration::from_secs(5 * 60);
pub(crate) const TRIES: u8 = 5;
const DIGITS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Waiting,
    Done,
    Expired,
    /// Too many wrong tries.
    Blocked,
    /// The code was right, but the device couldn't be added.
    Failed,
}

/// Both clocks: the steady one stops while the computer sleeps on some systems, and the
/// wall clock can be set back. A code ends when either says so.
#[derive(Clone, Copy)]
pub(crate) struct Moment {
    steady: Instant,
    wall: SystemTime,
}

impl Moment {
    pub fn now() -> Self {
        Self { steady: Instant::now(), wall: SystemTime::now() }
    }

    fn until(self, end: Self) -> Duration {
        end.steady.saturating_duration_since(self.steady).min(end.wall.duration_since(self.wall).unwrap_or_default())
    }
}

/// The one pending pairing, or how the last one ended. Lives in memory only.
pub(crate) struct Pairing {
    id: String,
    name: String,
    models: BTreeSet<String>,
    digest: [u8; 32],
    expires: Moment,
    tries_left: u8,
    state: State,
}

/// Eight random digits, each code equally likely.
fn new_code() -> Result<String> {
    let range = 10u32.pow(DIGITS as u32);
    let limit = u32::MAX - u32::MAX % range;
    loop {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("cannot generate code"))?;
        let n = u32::from_le_bytes(bytes);
        if n < limit {
            return Ok(format!("{:0DIGITS$}", n % range));
        }
    }
}

impl Pairing {
    /// Returns the pairing and its code, which is shown once.
    pub fn new(name: String, models: BTreeSet<String>) -> Result<(Self, String)> {
        let code = new_code()?;
        let now = Moment::now();
        let pairing = Self {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            models,
            digest: Sha256::digest(&code).into(),
            expires: Moment { steady: now.steady + LIFETIME, wall: now.wall + LIFETIME },
            tries_left: TRIES,
            state: State::Waiting,
        };
        Ok((pairing, code))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn check_time(&mut self, now: Moment) {
        if self.state == State::Waiting && now.until(self.expires).is_zero() {
            self.state = State::Expired;
        }
    }

    pub fn is_waiting(&mut self, now: Moment) -> bool {
        self.check_time(now);
        self.state == State::Waiting
    }

    /// The right code was used, but nothing came of it.
    pub fn fail(&mut self) {
        self.state = State::Failed;
    }

    pub fn view(&mut self, now: Moment) -> Value {
        self.check_time(now);
        let left = now.until(self.expires).as_secs_f64().ceil() as u64;
        json!({"id":self.id, "name":self.name, "state":self.state, "expires_in_secs":left, "tries_left":self.tries_left})
    }

    /// Uses the code up when it is right. A wrong one costs a try, and the last try ends it.
    pub fn redeem(&mut self, code: &str, now: Moment) -> Option<(String, BTreeSet<String>)> {
        self.check_time(now);
        if self.state != State::Waiting {
            return None;
        }
        let presented: [u8; 32] = Sha256::digest(code).into();
        if bool::from(self.digest.ct_eq(&presented)) {
            self.state = State::Done;
            return Some((self.name.clone(), self.models.clone()));
        }
        self.tries_left -= 1;
        if self.tries_left == 0 {
            self.state = State::Blocked;
        }
        None
    }
}

/// What the other Manager sends to `POST /pair`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Redeem {
    pub code: String,
}

/// People copy the code with the space the page shows it with.
fn clean_code(code: &str) -> Option<String> {
    let digits: String = code.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    (digits.len() == DIGITS && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

/// The other Manager's address without a path, from what people type: an IP address, a
/// host name, or the address the sharing card shows. Port 11500 unless they say otherwise.
pub(crate) fn root_url(text: &str) -> Option<reqwest::Url> {
    let text = text.trim();
    let bare_v6 = text.parse::<std::net::Ipv6Addr>().is_ok();
    let text = if bare_v6 { format!("[{text}]") } else { text.to_string() };
    let explicit = text.contains("://");
    let mut url = reqwest::Url::parse(&if explicit { text } else { format!("http://{text}") }).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    if url.scheme() == "http" && url.port().is_none() {
        url.set_port(Some(crate::config::DEFAULT_GATEWAY_PORT)).ok()?;
    }
    url.set_path("");
    Some(url)
}

/// Why pairing with another Manager failed, with a stable code for the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    InvalidCode,
    Unreachable,
    /// The connection broke after the code was sent, so it may be used up.
    NoAnswer,
    /// A manager is there but doesn't serve this computer's network.
    Refused,
    Unsupported,
    Rejected,
    Unavailable,
}

impl Failure {
    pub fn code(self) -> &'static str {
        match self {
            Failure::InvalidCode => "invalid_code",
            Failure::Unreachable => "unreachable",
            Failure::NoAnswer => "no_answer",
            Failure::Refused => "refused",
            Failure::Unsupported => "unsupported",
            Failure::Rejected => "rejected",
            Failure::Unavailable => "unavailable",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Failure::InvalidCode => "a pairing code has 8 digits",
            Failure::Unreachable => "cannot reach that address",
            Failure::NoAnswer => "the connection broke while pairing",
            Failure::Refused => "the other manager refuses connections from this network",
            Failure::Unsupported => "no manager with pairing codes at that address",
            Failure::Rejected => "the pairing code is wrong, expired or already used",
            Failure::Unavailable => "the other manager can't pair right now",
        }
    }
}

/// Exchanges a code for a device key. Follows no redirect, so the code only goes to the
/// address the user typed.
pub(crate) async fn exchange(root: &reqwest::Url, code: &str) -> Result<String, Failure> {
    let code = clean_code(code).ok_or(Failure::InvalidCode)?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Failure::Unreachable)?;
    let url = root.join("pair").map_err(|_| Failure::Unreachable)?;
    let mut reply = http.post(url).json(&json!({"code":code})).send().await.map_err(|e| match e.is_connect() {
        true => Failure::Unreachable,
        false => Failure::NoAnswer,
    })?;
    // Never more than a manager's answer needs, whatever is on the other end.
    let mut body = Vec::new();
    while let Some(part) = reply.chunk().await.map_err(|_| Failure::NoAnswer)? {
        body.extend_from_slice(&part);
        if body.len() > 4096 {
            return Err(Failure::Unsupported);
        }
    }
    outcome(reply.status().as_u16(), &serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn outcome(status: u16, body: &Value) -> Result<String, Failure> {
    if status == 200 {
        let key = body["key"].as_str().filter(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()));
        return key.map(str::to_owned).ok_or(Failure::Unsupported);
    }
    Err(match (status, body["error"]["code"].as_str()) {
        (_, Some("pairing_rejected")) => Failure::Rejected,
        (_, Some("pairing_unavailable")) => Failure::Unavailable,
        (403, None) => Failure::Refused,
        // A manager from before pairing codes answers 404.
        _ => Failure::Unsupported,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing() -> (Pairing, String) {
        Pairing::new("study".into(), BTreeSet::from(["model-a".to_string()])).unwrap()
    }

    #[test]
    fn a_code_works_once() {
        let now = Moment::now();
        let (mut p, code) = pairing();
        assert!(clean_code(&code).is_some());
        assert_eq!(p.view(now)["state"], "waiting");
        assert!(!p.view(now).to_string().contains(&code));
        assert_eq!(p.redeem(&code, now).unwrap().0, "study");
        assert_eq!(p.view(now)["state"], "done");
        assert!(p.redeem(&code, now).is_none());
    }

    #[test]
    fn a_code_expires() {
        let now = Moment::now();
        let (mut p, code) = pairing();
        let later = LIFETIME + Duration::from_secs(1);
        assert!(p.redeem(&code, Moment { steady: now.steady + later, wall: now.wall + later }).is_none());
        assert_eq!(p.view(now)["state"], "expired");
        assert!(p.redeem(&code, now).is_none(), "once expired, always expired");
        // The computer slept, or somebody set the clock back.
        for later in [Moment { wall: now.wall + later, ..now }, Moment { steady: now.steady + later, wall: now.wall - later }] {
            let (mut p, code) = pairing();
            assert!(p.redeem(&code, later).is_none());
        }
    }

    #[test]
    fn five_wrong_tries_end_a_code() {
        let now = Moment::now();
        let (mut p, code) = pairing();
        let wrong = if code == "00000000" { "00000001" } else { "00000000" };
        for left in (1..TRIES).rev() {
            assert!(p.redeem(wrong, now).is_none());
            assert_eq!(p.view(now)["tries_left"], left);
        }
        assert!(p.redeem("", now).is_none(), "anything wrong counts");
        assert_eq!(p.view(now)["state"], "blocked");
        assert!(p.redeem(&code, now).is_none());
    }

    #[test]
    fn answers_of_the_other_side_are_told_apart() {
        let key = "ab".repeat(32);
        assert_eq!(outcome(200, &json!({"key":key})), Ok(key.clone()));
        for (status, body, failure) in [
            (403, json!({"error":{"code":"pairing_rejected"}}), Failure::Rejected),
            (409, json!({"error":{"code":"pairing_unavailable"}}), Failure::Unavailable),
            (403, Value::Null, Failure::Refused),
            (404, Value::Null, Failure::Unsupported),
            (307, Value::Null, Failure::Unsupported),
            (200, json!({"key":"short"}), Failure::Unsupported),
            (200, json!({"key":format!("{}\n", &key[1..])}), Failure::Unsupported),
        ] {
            assert_eq!(outcome(status, &body), Err(failure), "{status} {body}");
        }
    }

    #[test]
    fn typed_codes_and_addresses_are_cleaned_up() {
        assert_eq!(clean_code(" 1234 5678 ").as_deref(), Some("12345678"));
        assert_eq!(clean_code("1234-5678").as_deref(), Some("12345678"));
        for bad in ["1234567", "123456789", "1234567a", "１２３４５６７８", ""] {
            assert_eq!(clean_code(bad), None, "{bad}");
        }
        for (typed, url) in [
            ("192.168.1.5", "http://192.168.1.5:11500/"),
            (" 192.168.1.5:12000 ", "http://192.168.1.5:12000/"),
            ("http://192.168.1.5:11500/v1", "http://192.168.1.5:11500/"),
            ("http://192.168.1.5:11500/opencode/", "http://192.168.1.5:11500/"),
            ("fd00::5", "http://[fd00::5]:11500/"),
            ("[fd00::5]:12000", "http://[fd00::5]:12000/"),
            ("desktop", "http://desktop:11500/"),
            ("https://lmm.example.com/v1", "https://lmm.example.com/"),
        ] {
            assert_eq!(root_url(typed).map(|u| u.to_string()).as_deref(), Some(url), "{typed}");
        }
        for bad in ["", "http://", "ftp://192.168.1.5", "http://user:pw@192.168.1.5", "192.168.1.5/?x=1", "a b"] {
            assert!(root_url(bad).is_none(), "{bad}");
        }
    }
}
