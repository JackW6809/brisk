//! Shared ureq setup: every Brisk HTTP client sends the same User-Agent, and
//! a few services share the same "answered N: body" error text.

use std::time::Duration;

use crate::osm::api::USER_AGENT;

/// How many characters of an error response's body go into a message.
pub const BODY_SNIPPET_CHARS: usize = 300;

/// An agent builder that already carries Brisk's User-Agent, for callers
/// that need extra options (redirects, connect timeout).
pub fn builder() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().user_agent(USER_AGENT)
}

/// An agent with Brisk's User-Agent and an overall timeout.
pub fn agent(timeout: Duration) -> ureq::Agent {
    builder().timeout(timeout).build()
}

/// Like [`agent`], with a separate connect timeout.
pub fn agent_connect(connect: Duration, timeout: Duration) -> ureq::Agent {
    builder().timeout_connect(connect).timeout(timeout).build()
}

/// The most a map-data reply (OSM API, plugin servers) may hold.
/// A real reply is far smaller; this only stops a broken or hostile server
/// from filling memory with an endless body.
pub const MAX_DATA_BYTES: u64 = 512 * 1024 * 1024;
/// The most one imagery, flow or icon tile may hold.
pub const MAX_TILE_BYTES: u64 = 16 * 1024 * 1024;
/// The most a small JSON lookup (Nominatim, Wikidata) may hold.
pub const MAX_LOOKUP_BYTES: u64 = 16 * 1024 * 1024;
/// The longest side of a downloaded image Brisk decodes. Map tiles are 256
/// or 512 pixels; a GPU texture over the device's limit (8192 on some
/// Macs) would crash the renderer.
pub const MAX_IMAGE_SIDE: u32 = 8192;

/// Reads a whole response body, failing once it passes `limit` bytes.
pub fn read_capped(resp: ureq::Response, limit: u64) -> std::io::Result<Vec<u8>> {
    read_all_capped(resp.into_reader(), limit)
}

/// Reads everything from `r`, failing once it passes `limit` bytes.
pub fn read_all_capped(r: impl std::io::Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut r.take(limit.saturating_add(1)), &mut out)?;
    if out.len() as u64 > limit {
        return Err(std::io::Error::other(format!("the reply is over {} MB", limit / 1024 / 1024)));
    }
    Ok(out)
}

/// Parses a JSON reply of at most [`MAX_LOOKUP_BYTES`].
pub fn read_json<T: serde::de::DeserializeOwned>(resp: ureq::Response) -> anyhow::Result<T> {
    Ok(serde_json::from_slice(&read_capped(resp, MAX_LOOKUP_BYTES)?)?)
}

/// Decodes a downloaded image, refusing one with a side over `max_side`
/// pixels (or needing over 512 MB) before its pixels are allocated.
pub fn decode_image(bytes: &[u8], max_side: u32) -> image::ImageResult<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    reader.limits(limits);
    reader.decode()
}

/// Whether a token or session cookie may be sent to `url`: only over
/// https, or plain http to this Mac (a local test server). Anything else
/// would show it to everyone on the network path.
pub fn may_send_credentials(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    match u.scheme() {
        "https" => true,
        "http" => match u.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost") || d.to_ascii_lowercase().ends_with(".localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

/// Errs unless a token or cookie may be sent to `url`
/// ([`may_send_credentials`]).
pub fn check_credentials_url(url: &str) -> anyhow::Result<()> {
    if may_send_credentials(url) {
        return Ok(());
    }
    let shown = url::Url::parse(url).map(|u| format!("{}://{}", u.scheme(), u.host_str().unwrap_or(""))).unwrap_or_else(|_| "this address".into());
    anyhow::bail!("Brisk sends sign-ins only over https (or http to this Mac), not to {shown}")
}

/// The first [`BODY_SNIPPET_CHARS`] characters of a response body (empty if
/// it can't be read).
pub fn body_snippet(resp: ureq::Response) -> String {
    resp.into_string().unwrap_or_default().chars().take(BODY_SNIPPET_CHARS).collect()
}

/// "`service` answered `code`: body", the body cut to a snippet.
pub fn answered(service: &str, code: u16, resp: ureq::Response) -> String {
    format!("{service} answered {code}: {}", body_snippet(resp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serves one response, then returns the URL it listened on.
    fn serve_once(status: &'static str, body: String) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        url
    }

    fn status_response(body: String) -> (u16, ureq::Response) {
        match agent(Duration::from_secs(5)).get(&serve_once("500 Internal Server Error", body)).call() {
            Err(ureq::Error::Status(code, resp)) => (code, resp),
            other => panic!("expected a status error, got {other:?}"),
        }
    }

    #[test]
    fn answered_truncates_long_bodies() {
        let (code, resp) = status_response("x".repeat(1000));
        assert_eq!(code, 500);
        assert_eq!(answered("Example", code, resp), format!("Example answered 500: {}", "x".repeat(300)));
    }

    #[test]
    fn body_snippet_counts_chars_not_bytes() {
        let (_, resp) = status_response("é".repeat(400));
        assert_eq!(body_snippet(resp), "é".repeat(300));
    }

    #[test]
    fn short_body_kept_whole() {
        let (code, resp) = status_response("boom".into());
        assert_eq!(answered("Other Server", code, resp), "Other Server answered 500: boom");
    }

    #[test]
    fn refused_connection_is_a_transport_error() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let r = agent_connect(Duration::from_secs(2), Duration::from_secs(2)).get(&format!("http://127.0.0.1:{port}/")).call();
        assert!(matches!(r, Err(ureq::Error::Transport(_))));
    }

    #[test]
    fn sends_the_brisk_user_agent() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        agent(Duration::from_secs(5)).get(&url).call().unwrap();
        assert!(h.join().unwrap().contains(&format!("User-Agent: {USER_AGENT}")));
    }

    #[test]
    fn capped_reads_stop_at_the_limit() {
        assert_eq!(read_all_capped(&[1u8; 10][..], 10).unwrap().len(), 10);
        assert!(read_all_capped(&[1u8; 11][..], 10).is_err());
        // An endless body is cut off, not read into memory.
        assert!(read_all_capped(std::io::repeat(0), 1 << 20).is_err());
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::GrayImage::new(w, h);
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn images_too_big_for_a_texture_are_refused() {
        assert_eq!(decode_image(&png(256, 256), MAX_IMAGE_SIDE).unwrap().width(), 256);
        // Tiny files, but sides no GPU texture can take.
        assert!(decode_image(&png(1, 20_000), MAX_IMAGE_SIDE).is_err());
        assert!(decode_image(&png(20_000, 1), MAX_IMAGE_SIDE).is_err());
    }

    #[test]
    fn credentials_go_only_over_https_or_to_this_mac() {
        for ok in ["https://api.openstreetmap.org", "http://localhost:3000", "http://127.0.0.1:3100/x", "http://[::1]:8080", "http://dev.localhost"] {
            assert!(may_send_credentials(ok), "{ok}");
        }
        for bad in ["http://api.openstreetmap.org", "http://192.168.1.5:3000", "http://localhost.example.com", "ftp://localhost", "file:///etc/passwd", "not a url"] {
            assert!(!may_send_credentials(bad), "{bad}");
        }
        let e = check_credentials_url("http://example.com/api?x=1").unwrap_err().to_string();
        assert!(e.contains("http://example.com") && !e.contains("x=1"));
    }
}
