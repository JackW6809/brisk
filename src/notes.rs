//! OpenStreetMap notes, as iD's "OpenStreetMap Notes" layer shows them:
//! read from the server in use (`/api/0.6/notes.json`), and commented on,
//! closed, reopened and created there when signed in.
//!
//! Only OSM servers have notes; Brisk never asks a server of another kind.
//! Writing needs the OAuth `write_notes` permission: a token from before
//! Brisk asked for it is refused (403), and the error says to sign in again.
//! Blocking: call these from worker threads.

use crate::osm::api::Server;
use serde_json::Value;
use std::time::Duration;

/// Notes asked for per request (the API allows up to 10000).
pub const LIMIT: usize = 1000;
/// Closed notes are shown for this many days after closing, as on the website.
pub const CLOSED_DAYS: u32 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Open,
    Closed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    /// As the API gives it: "2026-10-23 13:45:47 UTC".
    pub date: String,
    /// None for an anonymous comment.
    pub user: Option<String>,
    /// "opened", "commented", "closed", "reopened" or "hidden".
    pub action: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: i64,
    pub lon: f64,
    pub lat: f64,
    pub status: Status,
    pub date_created: String,
    pub closed_at: Option<String>,
    pub comments: Vec<Comment>,
}

impl Comment {
    /// "opened", "commented"… as words for the panel.
    pub fn verb(&self) -> &str {
        match self.action.as_str() {
            "opened" => "opened",
            "commented" => "commented",
            "closed" => "resolved",
            "reopened" => "reactivated",
            "hidden" => "hid",
            other => other,
        }
    }
}

/// Year, month, day, hour, minute of an API date ("2026-10-23 13:45:47 UTC").
pub fn date_parts(s: &str) -> Option<(i64, i64, i64, i64, i64)> {
    let (date, time) = s.trim().split_once(' ')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, dd) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.get(..2).unwrap_or(p).parse::<i64>().ok());
    let (h, mi) = (t.next()??, t.next()??);
    Some((y, m, dd, h, mi))
}

fn feature(f: &Value) -> Option<Note> {
    let coords = f.get("geometry")?.get("coordinates")?.as_array()?;
    let (lon, lat) = (coords.first()?.as_f64()?, coords.get(1)?.as_f64()?);
    let p = f.get("properties")?;
    let status = match p.get("status")?.as_str()? {
        "open" => Status::Open,
        "closed" => Status::Closed,
        // Hidden notes are only shown to moderators.
        _ => return None,
    };
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let comments = p
        .get("comments")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .map(|c| Comment {
                    date: s(c, "date").unwrap_or_default(),
                    user: s(c, "user"),
                    action: s(c, "action").unwrap_or_default(),
                    text: s(c, "text").unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Note {
        id: p.get("id")?.as_i64()?,
        lon,
        lat,
        status,
        date_created: s(p, "date_created").unwrap_or_default(),
        closed_at: s(p, "closed_at"),
        comments,
    })
}

/// The notes in a FeatureCollection (a bbox query).
pub fn parse_collection(body: &str) -> Result<Vec<Note>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Unexpected reply: {e}"))?;
    let fs = v.get("features").and_then(Value::as_array).ok_or("Unexpected reply: no features")?;
    Ok(fs.iter().filter_map(feature).collect())
}

/// One note (a Feature), as a write returns it.
pub fn parse_one(body: &str) -> Result<Note, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Unexpected reply: {e}"))?;
    feature(&v).ok_or_else(|| "Unexpected reply: not a note".to_string())
}

/// The message for a refused request. 401 and 403 mean the sign-in can't
/// write notes: tokens from before Brisk asked for `write_notes` can't.
pub fn http_error(code: u16, body: &str) -> String {
    let body: String = body.trim().chars().take(200).collect();
    match code {
        401 | 403 => "The server refused: sign out and sign in again in the Map data pane, so Brisk gets the \"Modify notes\" permission.".into(),
        404 => "That note isn't on this server.".into(),
        409 => format!("The note changed meanwhile: {body}"),
        410 => "That note was deleted.".into(),
        _ if body.is_empty() => format!("HTTP {code}"),
        _ => format!("HTTP {code}: {body}"),
    }
}

fn agent() -> ureq::Agent {
    crate::http::agent_connect(Duration::from_secs(10), Duration::from_secs(30))
}

fn api(server: &Server, path: &str) -> String {
    format!("{}/api/0.6/{path}", server.url.trim_end_matches('/'))
}

fn reply(r: Result<ureq::Response, ureq::Error>) -> Result<String, String> {
    match r {
        Ok(resp) => resp.into_string().map_err(|e| format!("Could not read the reply: {e}")),
        Err(ureq::Error::Status(code, resp)) => Err(http_error(code, &resp.into_string().unwrap_or_default())),
        Err(ureq::Error::Transport(t)) => Err(format!("No connection: {}", t.kind())),
    }
}

/// Notes in a bbox (min_lon, min_lat, max_lon, max_lat): open ones, and
/// ones closed in the last [`CLOSED_DAYS`].
pub fn fetch(server: &Server, bbox: (f64, f64, f64, f64)) -> Result<Vec<Note>, String> {
    let b = format!("{:.6},{:.6},{:.6},{:.6}", bbox.0, bbox.1, bbox.2, bbox.3);
    let r = agent()
        .get(&api(server, "notes.json"))
        .query("bbox", &b)
        .query("limit", &LIMIT.to_string())
        .query("closed", &CLOSED_DAYS.to_string())
        .call();
    parse_collection(&reply(r)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Comment,
    Close,
    Reopen,
}

fn token(server: &Server) -> Result<String, String> {
    let t = server.token.clone().filter(|t| !t.is_empty()).ok_or_else(|| "Sign in to change notes.".to_string())?;
    crate::http::check_credentials_url(&server.url).map_err(|e| e.to_string())?;
    Ok(t)
}

/// Comments on, closes or reopens a note; returns it as it is now.
/// `text` may be empty to close or reopen without a comment.
pub fn act(server: &Server, id: i64, action: Action, text: &str) -> Result<Note, String> {
    let token = token(server)?;
    let verb = match action {
        Action::Comment => "comment",
        Action::Close => "close",
        Action::Reopen => "reopen",
    };
    let req = agent().post(&api(server, &format!("notes/{id}/{verb}.json"))).set("Authorization", &format!("Bearer {token}"));
    let text = text.trim();
    let r = if text.is_empty() { req.call() } else { req.send_form(&[("text", text)]) };
    parse_one(&reply(r)?)
}

/// Opens a new note at a point.
pub fn create(server: &Server, lon: f64, lat: f64, text: &str) -> Result<Note, String> {
    let token = token(server)?;
    let (lat, lon) = (format!("{lat:.7}"), format!("{lon:.7}"));
    let r = agent()
        .post(&api(server, "notes.json"))
        .set("Authorization", &format!("Bearer {token}"))
        .send_form(&[("lat", &lat), ("lon", &lon), ("text", text.trim())]);
    parse_one(&reply(r)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLLECTION: &str = r#"{"type":"FeatureCollection","features":[
      {"type":"Feature","geometry":{"type":"Point","coordinates":[-2.4693033,52.6787564]},"properties":{"id":5596377,
        "url":"https://api.openstreetmap.org/api/0.6/notes/5596377.json","date_created":"2026-10-23 13:45:47 UTC","status":"open",
        "comments":[{"date":"2026-10-23 13:45:47 UTC","uid":1,"user":"someone","user_url":"https://api.openstreetmap.org/user/someone",
          "action":"opened","text":"Is there a shop here?\nhttps://example.com/","html":"<p>…</p>"},
          {"date":"2026-11-01 09:05:00 UTC","action":"commented","text":"Anonymous reply","html":"<p>…</p>"}]}},
      {"type":"Feature","geometry":{"type":"Point","coordinates":[-2.45,52.69]},"properties":{"id":42,
        "date_created":"2026-12-01 10:00:00 UTC","closed_at":"2026-12-05 11:30:00 UTC","status":"closed",
        "comments":[{"date":"2026-12-01 10:00:00 UTC","uid":2,"user":"a","action":"opened","text":"x"},
          {"date":"2026-12-05 11:30:00 UTC","uid":3,"user":"b","action":"closed","text":""}]}},
      {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"id":7,"status":"hidden","comments":[]}}
    ]}"#;

    #[test]
    fn reads_a_bbox_reply() {
        let notes = parse_collection(COLLECTION).unwrap();
        assert_eq!(notes.len(), 2, "hidden notes are left out");
        let n = &notes[0];
        assert_eq!((n.id, n.status), (5596377, Status::Open));
        assert!((n.lon + 2.4693033).abs() < 1e-9 && (n.lat - 52.6787564).abs() < 1e-9);
        assert_eq!(n.comments.len(), 2);
        assert_eq!(n.comments[0].user.as_deref(), Some("someone"));
        assert!(n.comments[0].text.starts_with("Is there a shop here?\n"));
        assert_eq!(n.comments[1].user, None);
        let c = &notes[1];
        assert_eq!(c.status, Status::Closed);
        assert_eq!(c.closed_at.as_deref(), Some("2026-12-05 11:30:00 UTC"));
        assert_eq!(c.comments[1].verb(), "resolved");
    }

    #[test]
    fn reads_one_note_and_rejects_rubbish() {
        let one = r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1.5,2.5]},"properties":{"id":9,"status":"open","comments":[]}}"#;
        let n = parse_one(one).unwrap();
        assert_eq!((n.id, n.lon, n.lat), (9, 1.5, 2.5));
        assert!(parse_one("<html>").is_err());
        assert!(parse_collection(r#"{"error":"x"}"#).is_err());
        assert_eq!(parse_collection(r#"{"type":"FeatureCollection","features":[]}"#).unwrap(), vec![]);
    }

    #[test]
    fn dates() {
        assert_eq!(date_parts("2026-10-23 13:45:47 UTC"), Some((2026, 10, 23, 13, 45)));
        assert_eq!(date_parts("nonsense"), None);
    }

    /// Against the local test server (never a live one): create a note,
    /// comment, close, reopen, and find it in a bbox read.
    /// `cargo test -- --ignored notes_round_trip`
    #[test]
    #[ignore]
    fn notes_round_trip_on_the_test_server() {
        let s = crate::osm::api::load_servers()
            .into_iter()
            .find(|s| !s.live && s.is_osm() && s.url.contains("localhost") && s.token.is_some())
            .expect("a local test server with a token in servers.json");
        let (lon, lat) = (-0.1276, 51.5072);
        let n = create(&s, lon, lat, "Brisk notes test").unwrap();
        assert_eq!(n.status, Status::Open);
        let n = act(&s, n.id, Action::Comment, "a comment").unwrap();
        assert_eq!(n.comments.last().map(|c| c.action.as_str()), Some("commented"));
        let n = act(&s, n.id, Action::Close, "").unwrap();
        assert_eq!(n.status, Status::Closed);
        let n = act(&s, n.id, Action::Reopen, "again").unwrap();
        assert_eq!(n.status, Status::Open);
        let found = fetch(&s, (lon - 0.01, lat - 0.01, lon + 0.01, lat + 0.01)).unwrap();
        assert!(found.iter().any(|f| f.id == n.id && f.comments.len() == 4));
        act(&s, n.id, Action::Close, "done testing").unwrap();
    }

    #[test]
    fn refusals_say_to_sign_in_again() {
        assert!(http_error(403, "").contains("sign in again"));
        assert!(http_error(401, "").contains("Modify notes"));
        assert_eq!(http_error(500, " boom "), "HTTP 500: boom");
        assert!(http_error(409, "The note 1 was closed at …").contains("was closed"));
    }
}
