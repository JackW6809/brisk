//! OpenStreetMap sign-in: OAuth 2.0 with PKCE, as iD and JOSM do it.
//!
//! Brisk opens the server's own sign-in page in the browser. After the user
//! approves, the browser is sent back to a one-shot listener on
//! 127.0.0.1:8771, which takes the code. Brisk swaps the code for a token
//! and keeps it in the macOS Keychain (see `crate::secrets`). The password
//! is only ever typed into the server's own page.

use super::api::Server;
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The redirect URI registered with the server's OAuth 2 application.
pub const REDIRECT_PORT: u16 = 8771;
pub const REDIRECT_PATH: &str = "/brisk/callback";
/// Read the user's details (to show who is signed in), edit the map, and
/// comment on, close and open notes.
pub const SCOPES: &str = "read_prefs write_api write_notes";

/// Brisk's OAuth 2 application on openstreetmap.org. A client ID for a
/// public (PKCE) client is not a secret. Empty until the app is registered.
pub const LIVE_CLIENT_ID: &str = "";

pub fn redirect_uri() -> String {
    format!("http://127.0.0.1:{REDIRECT_PORT}{REDIRECT_PATH}")
}

/// Where the sign-in pages live: openstreetmap.org's API is on
/// api.openstreetmap.org but its sign-in on www.openstreetmap.org.
pub fn auth_base(server: &Server) -> String {
    if let Some(a) = server.auth_url.as_deref().filter(|a| !a.is_empty()) {
        return a.trim_end_matches('/').to_string();
    }
    let url = server.url.trim_end_matches('/');
    match url {
        "https://api.openstreetmap.org" => "https://www.openstreetmap.org".into(),
        "https://master.apis.dev.openstreetmap.org" => "https://master.apis.dev.openstreetmap.org".into(),
        _ => url.to_string(),
    }
}

/// The client ID to sign in with: the server's own, or Brisk's for live OSM.
pub fn client_id(server: &Server) -> Option<String> {
    if let Some(c) = server.client_id.as_deref().filter(|c| !c.is_empty()) {
        return Some(c.to_string());
    }
    (auth_base(server) == "https://www.openstreetmap.org" && !LIVE_CLIENT_ID.is_empty()).then(|| LIVE_CLIENT_ID.to_string())
}

fn random_token(bytes: usize) -> Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::getrandom(&mut b).map_err(|e| anyhow!("no secure random numbers: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

/// PKCE S256: the challenge is base64url(sha256(verifier)).
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn authorize_url(server: &Server, client_id: &str, state: &str, challenge: &str) -> Result<String> {
    let base = auth_base(server);
    let mut u = url::Url::parse(&format!("{base}/oauth2/authorize")).with_context(|| format!("{base} is not a URL"))?;
    u.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri())
        .append_pair("scope", SCOPES)
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(u.into())
}

/// Opens a URL in the default browser.
pub fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(url).spawn().context("could not open the browser")?;
    Ok(())
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Brisk</title>\
<body style=\"font:16px -apple-system,sans-serif;margin:3em;color:#222\">\
<h2>Brisk is signed in</h2><p>You can close this tab and go back to Brisk.</p>";

fn reply(stream: &mut std::net::TcpStream, status: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// The longest request line the listener reads. The real callback's is a
/// few hundred bytes.
const MAX_REQUEST_LINE: u64 = 8192;

/// Reads the first line of a request ("GET /path HTTP/1.1"), or `None` if
/// the client sent nothing usable in time.
fn request_line(stream: &std::net::TcpStream) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut line = String::new();
    BufReader::new(std::io::Read::take(stream, MAX_REQUEST_LINE)).read_line(&mut line).ok()?;
    line.ends_with('\n').then_some(line)
}

/// Waits for the browser to come back to the redirect URI; returns the code.
/// A connection that sends nothing, junk or an over-long line is dropped
/// and the wait goes on: browsers open spare connections, and anything on
/// this Mac can connect to the port.
fn wait_for_code(listener: &TcpListener, state: &str, cancel: &AtomicBool, timeout: Duration) -> Result<String> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("sign-in cancelled");
        }
        if start.elapsed() > timeout {
            bail!("sign-in timed out; try again");
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let Some(line) = request_line(&stream) else {
            reply(&mut stream, "400 Bad Request", "Bad request");
            continue;
        };
        // "GET /brisk/callback?code=…&state=… HTTP/1.1"
        let target = line.split_whitespace().nth(1).unwrap_or("");
        let Ok(u) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
            reply(&mut stream, "400 Bad Request", "Bad request");
            continue;
        };
        if u.path() != REDIRECT_PATH {
            reply(&mut stream, "404 Not Found", "Not found");
            continue;
        }
        let q: BTreeMap<String, String> = u.query_pairs().into_owned().collect();
        if q.get("state").map(String::as_str) != Some(state) {
            reply(&mut stream, "400 Bad Request", "This sign-in link is out of date. Start again from Brisk.");
            continue;
        }
        if let Some(err) = q.get("error") {
            let why = q.get("error_description").cloned().unwrap_or_else(|| err.clone());
            reply(&mut stream, "200 OK", "<p>Sign-in was not completed. You can close this tab.</p>");
            bail!("the server said: {why}");
        }
        let Some(code) = q.get("code").cloned() else {
            reply(&mut stream, "400 Bad Request", "No code");
            continue;
        };
        reply(&mut stream, "200 OK", DONE_PAGE);
        return Ok(code);
    }
}

#[derive(serde::Deserialize)]
struct TokenReply {
    access_token: String,
}

/// Swaps an authorization code for an access token.
fn exchange(server: &Server, client_id: &str, code: &str, verifier: &str) -> Result<String> {
    let agent = crate::http::agent(Duration::from_secs(30));
    let resp = agent.post(&format!("{}/oauth2/token", auth_base(server))).send_form(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &redirect_uri()),
        ("client_id", client_id),
        ("code_verifier", verifier),
    ]);
    let body = match resp {
        Ok(r) => r.into_string()?,
        Err(ureq::Error::Status(code, r)) => bail!("token request refused ({code}): {}", r.into_string().unwrap_or_default()),
        Err(e) => return Err(e.into()),
    };
    let t: TokenReply = serde_json::from_str(&body).context("unexpected token reply")?;
    Ok(t.access_token)
}

/// The whole sign-in. Blocks until done, cancelled, or 5 minutes pass, so run
/// it on a worker thread. `open` is given the sign-in page URL.
pub fn sign_in(server: &Server, cancel: Arc<AtomicBool>, open: impl Fn(&str) -> Result<()>) -> Result<String> {
    let client = client_id(server).ok_or_else(|| anyhow!("no OAuth 2 client ID for {}", server.name))?;
    // The code and the token travel over these: never in the clear.
    crate::http::check_credentials_url(&auth_base(server))?;
    crate::http::check_credentials_url(&server.url)?;
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT))
        .with_context(|| format!("port {REDIRECT_PORT} is in use; close whatever is using it and try again"))?;
    let verifier = random_token(48)?;
    let state = random_token(16)?;
    open(&authorize_url(server, &client, &state, &challenge(&verifier))?)?;
    let code = wait_for_code(&listener, &state, &cancel, Duration::from_secs(300))?;
    exchange(server, &client, &code, &verifier)
}

/// Asks the server to forget a token (best effort).
pub fn revoke(server: &Server, token: &str) {
    let Some(client) = client_id(server) else { return };
    if !crate::http::may_send_credentials(&auth_base(server)) {
        return;
    }
    let agent = crate::http::agent(Duration::from_secs(15));
    let _ = agent.post(&format!("{}/oauth2/revoke", auth_base(server))).send_form(&[("token", token), ("client_id", &client)]);
}

// ---------------------------------------------------------------- saved tokens

use crate::secrets::OSM_TOKENS;
use std::path::Path;

/// Where an older Brisk kept the tokens (and where they live without a
/// Keychain).
fn tokens_path() -> Option<std::path::PathBuf> {
    crate::config_file(OSM_TOKENS.file)
}

/// Tokens Brisk saved after signing in, keyed by API URL.
pub fn saved_tokens() -> BTreeMap<String, String> {
    read_tokens(tokens_path().as_deref(), false).unwrap_or_default()
}

/// The saved tokens: none if there are none, an error if they can't be
/// read or aren't a token list (so they are never written over). `fresh`
/// rereads them first, before a change is written back.
fn read_tokens(file: Option<&Path>, fresh: bool) -> Result<BTreeMap<String, String>> {
    let text = if fresh { crate::secrets::read_for_update(&OSM_TOKENS, file)? } else { crate::secrets::read(&OSM_TOKENS, file)? };
    match text {
        Some(t) => serde_json::from_str(&t).context("the saved OpenStreetMap sign-ins are damaged; sign in again after removing them"),
        None => Ok(BTreeMap::new()),
    }
}

/// Saves (or with `None`, forgets) the token for a server.
pub fn store_token(server_url: &str, token: Option<&str>) -> Result<()> {
    store_token_in(tokens_path().as_deref(), server_url, token)
}

fn store_token_in(file: Option<&Path>, server_url: &str, token: Option<&str>) -> Result<()> {
    let mut all = read_tokens(file, true)?;
    match token {
        Some(t) => all.insert(server_url.to_string(), t.to_string()),
        None => all.remove(server_url),
    };
    crate::secrets::write(&OSM_TOKENS, file, &serde_json::to_string_pretty(&all)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(url: &str) -> Server {
        Server { name: "t".into(), url: url.into(), token: None, live: false, ..Default::default() }
    }

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        // Expected value from Python's hashlib + urlsafe_b64encode, unpadded.
        assert_eq!(challenge("dBjftJeZ4CVP-mJ92K9n2Pjp8Q2sY4hEEj5ISHqvi1k"), "IrSOAUks_oOPHOW1jFjOB4tJ59Tf_6la1wqolHj7--E");
    }

    #[test]
    fn auth_pages_and_url() {
        assert_eq!(auth_base(&server("https://api.openstreetmap.org")), "https://www.openstreetmap.org");
        assert_eq!(auth_base(&server("http://localhost:3000/")), "http://localhost:3000");
        let u = authorize_url(&server("http://localhost:3000"), "abc", "st", "ch").unwrap();
        assert!(u.starts_with("http://localhost:3000/oauth2/authorize?response_type=code&client_id=abc"));
        assert!(u.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8771%2Fbrisk%2Fcallback"));
        assert!(u.contains("scope=read_prefs+write_api+write_notes") && u.contains("code_challenge_method=S256"));
    }

    #[test]
    fn callback_gives_the_code_once_state_matches() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let cancel = AtomicBool::new(false);
        let t = std::thread::spawn(move || {
            let get = |path: &str| {
                let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                let mut out = String::new();
                std::io::Read::read_to_string(&mut s, &mut out).unwrap();
                out
            };
            let a = get("/favicon.ico");
            let b = get(&format!("{REDIRECT_PATH}?code=nope&state=wrong"));
            let c = get(&format!("{REDIRECT_PATH}?code=the%20code&state=s1"));
            (a, b, c)
        });
        let code = wait_for_code(&l, "s1", &cancel, Duration::from_secs(10)).unwrap();
        let (a, b, c) = t.join().unwrap();
        assert_eq!(code, "the code");
        assert!(a.starts_with("HTTP/1.1 404") && b.starts_with("HTTP/1.1 400") && c.contains("Brisk is signed in"));
    }

    #[test]
    fn junk_and_idle_connections_do_not_end_the_wait() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let cancel = AtomicBool::new(false);
        let t = std::thread::spawn(move || {
            // Not UTF-8, then an over-long line, then a connection closed
            // with nothing sent; the real callback still gets through.
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(b"\xff\xfe GET / HTTP/1.1\r\n\r\n").unwrap();
            drop(s);
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let _ = s.write_all(&vec![b'a'; 20_000]);
            drop(s);
            drop(std::net::TcpStream::connect(("127.0.0.1", port)).unwrap());
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET {REDIRECT_PATH}?code=ok&state=s2 HTTP/1.1\r\n\r\n").unwrap();
            let mut out = String::new();
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        });
        assert_eq!(wait_for_code(&l, "s2", &cancel, Duration::from_secs(20)).unwrap(), "ok");
        t.join().unwrap();
    }

    #[test]
    fn a_bad_auth_url_is_an_error_not_a_panic() {
        let s = Server { auth_url: Some("not a url".into()), ..server("http://localhost:3000") };
        assert!(authorize_url(&s, "abc", "st", "ch").is_err());
    }

    #[test]
    fn token_file_is_private_and_a_damaged_one_is_kept() {
        let dir = std::env::temp_dir().join(format!("brisk-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("tokens.json");
        store_token_in(Some(&path), "http://a", Some("t1")).unwrap();
        store_token_in(Some(&path), "http://b", Some("t2")).unwrap();
        let all = read_tokens(Some(&path), false).unwrap();
        assert_eq!(all.len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(&path, "{not json").unwrap();
        assert!(store_token_in(Some(&path), "http://c", Some("t3")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
