//! Looks for a newer Brisk release on GitHub, at most once a day, on its own
//! thread. Every failure is silent: the app never waits on it or shows a
//! dialog. What it learned (and your choices) is kept in update_check.json
//! in the settings folder.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use eframe::egui;
use serde::{Deserialize, Serialize};

/// Where the newest release is described.
pub const LATEST_URL: &str = "https://api.github.com/repos/JackW6809/brisk/releases/latest";
/// The page to send people to when a release gives no link of its own.
pub const RELEASES_PAGE: &str = "https://github.com/JackW6809/brisk/releases";
/// The version this build is.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// The file in the settings folder.
const FILE: &str = "update_check.json";
/// Seconds between automatic checks.
const INTERVAL_SECS: u64 = 24 * 60 * 60;
/// How long one check may take.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How often a running Brisk looks again whether a check is due, which is
/// also how soon a failed automatic check is tried again.
const RECHECK: Duration = Duration::from_secs(60 * 60);

/// A release: its tag (`v0.1.2`) and the page to download it from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    pub url: String,
}

/// The two fields of GitHub's reply that matter (its own `url` is the API's).
#[derive(Deserialize)]
struct Reply {
    tag_name: String,
    #[serde(default)]
    html_url: String,
}

impl Release {
    /// The version without the leading `v`.
    pub fn version(&self) -> &str {
        self.tag.strip_prefix('v').unwrap_or(&self.tag)
    }

    /// Where "Download" goes.
    pub fn page(&self) -> &str {
        if self.url.starts_with("https://") {
            &self.url
        } else {
            RELEASES_PAGE
        }
    }
}

/// What is kept between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Unix seconds of the last check that worked.
    pub last_checked: u64,
    /// The newest release that check found.
    pub latest_seen: Option<Release>,
    /// A version the user does not want to hear about again.
    pub skipped_version: Option<String>,
    /// Whether to check by itself.
    pub enabled: bool,
}

impl Default for State {
    fn default() -> Self {
        State { last_checked: 0, latest_seen: None, skipped_version: None, enabled: true }
    }
}

impl State {
    fn load() -> State {
        crate::config_file(FILE).and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = crate::config_dir().map(|d| d.join(FILE)) else { return };
        let written = serde_json::to_vec_pretty(self).map_err(anyhow::Error::from).and_then(|b| crate::cookie_session::write_private(&path, &b, "tmp"));
        if let Err(e) = written {
            eprintln!("update check: could not save {FILE}: {e}");
        }
    }
}

/// Whether an automatic check is due: switched on, and none (that worked)
/// in the last day. A clock set back before the last check also counts as due.
pub fn due(state: &State, now: u64) -> bool {
    state.enabled && (now < state.last_checked || now - state.last_checked >= INTERVAL_SECS)
}

/// The numbers of a version ("v1.2.3-beta" is [1, 2, 3]); `None` when it is
/// not a version at all.
fn parse_version(v: &str) -> Option<Vec<u64>> {
    let v = v.trim();
    let v = v.strip_prefix('v').or_else(|| v.strip_prefix('V')).unwrap_or(v);
    v.split(['-', '+']).next()?.split('.').map(|p| p.parse().ok()).collect()
}

/// Whether `remote` is a newer version than `current`. A suffix after `-` or
/// `+` is ignored, so a pre-release is never newer than the plain version it
/// leads up to; anything unreadable is not newer.
pub fn is_newer(remote: &str, current: &str) -> bool {
    let (Some(mut r), Some(mut c)) = (parse_version(remote), parse_version(current)) else { return false };
    let n = r.len().max(c.len());
    r.resize(n, 0);
    c.resize(n, 0);
    r > c
}

/// Reads the release from GitHub's reply.
pub fn parse_release(body: &[u8]) -> Result<Release, String> {
    let r: Reply = serde_json::from_slice(body).map_err(|e| format!("unexpected reply: {e}"))?;
    if r.tag_name.trim().is_empty() {
        return Err("the reply names no release".into());
    }
    Ok(Release { tag: r.tag_name, url: r.html_url })
}

/// Asks GitHub for the newest release.
pub fn fetch_latest() -> Result<Release, String> {
    let resp = crate::http::agent(TIMEOUT)
        .get(LATEST_URL)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("GitHub answered {code}"),
            e => format!("could not reach GitHub: {e}"),
        })?;
    let body = crate::http::read_capped(resp, crate::http::MAX_LOOKUP_BYTES).map_err(|e| e.to_string())?;
    parse_release(&body)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A finished check, and whether the user asked for it.
type Answer = (Result<Release, String>, bool);

/// The update check as the app uses it: start it, poll it each frame, ask
/// what to show.
pub struct Checker {
    state: State,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
    running: bool,
    /// Whether checking is allowed in this run at all (not in benchmarks,
    /// screenshots, tests or with BRISK_NO_UPDATE_CHECK).
    active: bool,
    /// When an automatic check was last considered: none yet, or long
    /// enough ago, means look again.
    auto_looked: Option<std::time::Instant>,
    closed: bool,
    /// The answer to the last "Check for updates", for the Help pane.
    pub message: Option<String>,
}

impl Checker {
    /// `interactive`: a normal run, with a window someone is using.
    pub fn new(interactive: bool) -> Checker {
        let (tx, rx) = channel();
        let active = interactive && !cfg!(test) && std::env::var_os("BRISK_NO_UPDATE_CHECK").is_none();
        let state = if active { State::load() } else { State::default() };
        Checker { state, tx, rx, running: false, active, auto_looked: None, closed: false, message: None }
    }

    /// Called every frame: takes in an answer, and about once an hour starts
    /// an automatic check if one is due (so a Brisk left open still checks
    /// daily, and switching checks on takes effect without a restart).
    pub fn tick(&mut self, ctx: &egui::Context) {
        while let Ok((result, manual)) = self.rx.try_recv() {
            self.running = false;
            match result {
                Ok(release) => {
                    self.state.last_checked = now_secs();
                    if manual {
                        self.message = Some(if is_newer(release.version(), CURRENT) {
                            format!("Brisk {} is available", release.version())
                        } else {
                            format!("You're up to date ({CURRENT})")
                        });
                        self.closed = false;
                    }
                    self.state.latest_seen = Some(release);
                    self.state.save();
                }
                Err(e) => {
                    eprintln!("update check: {e}");
                    if manual {
                        self.message = Some(format!("Could not check for updates: {e}"));
                    }
                }
            }
        }
        if self.active && !self.running && self.auto_looked.is_none_or(|t| t.elapsed() >= RECHECK) {
            self.auto_looked = Some(std::time::Instant::now());
            if due(&self.state, now_secs()) {
                self.start(ctx, false);
            }
        }
    }

    /// Checks now, whatever the setting says (the Help pane's button).
    pub fn check_now(&mut self, ctx: &egui::Context) {
        if !self.active {
            self.message = Some("Update checks are off in this run".into());
        } else if !self.running {
            self.message = Some("Checking for updates…".into());
            self.start(ctx, true);
        }
    }

    fn start(&mut self, ctx: &egui::Context, manual: bool) {
        self.running = true;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send((fetch_latest(), manual));
            ctx.request_repaint();
        });
    }

    /// The release to tell the user about: newer than this build, not
    /// skipped, not closed this session.
    pub fn available(&self) -> Option<&Release> {
        if !self.active || self.closed {
            return None;
        }
        let r = self.state.latest_seen.as_ref()?;
        (is_newer(r.version(), CURRENT) && self.state.skipped_version.as_deref() != Some(r.version())).then_some(r)
    }

    /// Hides the notice until Brisk starts again.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Stops telling about this version.
    pub fn skip(&mut self) {
        if let Some(r) = &self.state.latest_seen {
            self.state.skipped_version = Some(r.version().to_string());
            self.state.save();
        }
    }

    /// Whether a check is under way.
    pub fn running(&self) -> bool {
        self.running
    }

    pub fn enabled(&self) -> bool {
        self.state.enabled
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.state.enabled = on;
        self.state.save();
        if on {
            self.auto_looked = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(!is_newer("0.1.1", "0.1.1"));
        assert!(is_newer("0.1.2", "0.1.1"));
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(is_newer("v0.1.2", "0.1.1"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.9", "0.1.10"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1", "0.1.0"));
    }

    #[test]
    fn prerelease_is_not_newer_than_its_version() {
        assert!(!is_newer("0.1.1-beta.1", "0.1.1"));
        assert!(!is_newer("v0.1.1+build5", "0.1.1"));
        assert!(is_newer("0.2.0-rc1", "0.1.1"));
    }

    #[test]
    fn garbage_is_not_newer() {
        for bad in ["", "latest", "v", "1.x.3", "..", "nightly-2026"] {
            assert!(!is_newer(bad, "0.1.1"), "{bad}");
        }
        assert!(!is_newer("0.2.0", "garbage"));
    }

    #[test]
    fn throttle() {
        let mut s = State::default();
        assert!(due(&s, 1_000_000));
        s.last_checked = 1_000_000;
        assert!(!due(&s, 1_000_000 + INTERVAL_SECS - 1));
        assert!(due(&s, 1_000_000 + INTERVAL_SECS));
        assert!(due(&s, 999_000));
        s.enabled = false;
        assert!(!due(&s, 1_000_000 + 10 * INTERVAL_SECS));
    }

    #[test]
    fn parses_a_release_reply() {
        let body = br#"{"url":"https://api.github.com/x","tag_name":"v0.1.2","name":"Brisk 0.1.2","html_url":"https://github.com/JackW6809/brisk/releases/tag/v0.1.2","draft":false,"assets":[]}"#;
        let r = parse_release(body).unwrap();
        assert_eq!(r.tag, "v0.1.2");
        assert_eq!(r.version(), "0.1.2");
        assert_eq!(r.page(), "https://github.com/JackW6809/brisk/releases/tag/v0.1.2");
        assert!(parse_release(b"not json").is_err());
        assert!(parse_release(br#"{"message":"Not Found"}"#).is_err());
        assert!(parse_release(br#"{"tag_name":" "}"#).is_err());
        assert_eq!(parse_release(br#"{"tag_name":"v1"}"#).unwrap().page(), RELEASES_PAGE);
    }

    #[test]
    fn state_round_trips_and_defaults() {
        let s: State = serde_json::from_str("{}").unwrap();
        assert!(s.enabled);
        let s = State { last_checked: 5, latest_seen: Some(Release { tag: "v1.0.0".into(), url: "u".into() }), skipped_version: Some("1.0.0".into()), enabled: false };
        let back: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
