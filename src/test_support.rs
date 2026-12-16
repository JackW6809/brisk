//! Helpers for tests that drive a cookie session: a scratch directory, a
//! fake HTTP server and a counting sign-in helper command.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Serialises tests that read or set a sign-in environment variable.
pub static ENV_LOCK: Mutex<()> = Mutex::new(());

pub fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new empty directory under the system temp dir.
pub fn scratch_dir(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("brisk-test-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A shell command that appends a line to `counter` on every run and then
/// prints `<head>run<N>` followed by `tail` (N = how many runs so far).
#[cfg(unix)]
pub fn counting_helper(counter: &std::path::Path, head: &str, tail: &str) -> String {
    let c = counter.display();
    format!("echo x >> {c}; printf '{head}run%s{tail}' \"$(wc -l < {c} | tr -d ' ')\"")
}

/// Count the lines with find, then print the helper's reply through cmd.
#[cfg(windows)]
pub fn counting_helper(counter: &std::path::Path, head: &str, tail: &str) -> String {
    let c = counter.display();
    let tail = tail.replace('\n', "&echo(");
    format!(r#"echo x>>"{c}"&for /f %n in ('find /v /c "" ^< "{c}"') do @echo {head}run%n{tail}"#)
}

/// How many times a `counting_helper` (or any helper appending to
/// `counter`) has run.
pub fn runs(counter: &std::path::Path) -> usize {
    std::fs::read_to_string(counter).map_or(0, |t| t.lines().count())
}

#[cfg(unix)]
pub fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// One canned answer: status line text, content type, body.
pub type Answer = (&'static str, &'static str, &'static str);

/// A local server that answers every request with `answer(cookie_header)`.
/// Returns its base URL and the number of requests it has seen.
pub fn fake_server(answer: impl Fn(&str) -> Answer + Send + 'static) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            h.fetch_add(1, Ordering::SeqCst);
            let text = String::from_utf8_lossy(&buf).to_string();
            let cookie = text
                .lines()
                .find_map(|l| l.strip_prefix("Cookie: ").or_else(|| l.strip_prefix("cookie: ")))
                .unwrap_or("")
                .trim()
                .to_string();
            let (status, ctype, body) = answer(&cookie);
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, hits)
}
