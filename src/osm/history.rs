//! A feature's history on the OSM server: who last edited it, when, in
//! which changeset. The map data Brisk loads keeps only the version, so
//! the rest comes from /api/0.6/<type>/<id>/history.

use super::model::{Id, Kind};
use anyhow::{Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

/// One version of a feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub version: u32,
    pub user: Option<String>,
    /// As the server writes it, e.g. "2024-05-01T12:34:56Z".
    pub timestamp: Option<String>,
    pub changeset: Option<i64>,
    pub visible: bool,
}

/// Parses a /history response: one entry per version, oldest first.
pub fn parse_history(bytes: &[u8]) -> Result<Vec<Entry>> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    loop {
        match reader.read_event_into(&mut buf).context("reading OSM history XML")? {
            Event::Start(e) | Event::Empty(e) if matches!(e.name().as_ref(), b"node" | b"way" | b"relation") => {
                let mut entry = Entry { version: 0, user: None, timestamp: None, changeset: None, visible: true };
                for a in e.attributes().with_checks(false) {
                    let a = a?;
                    let v = a.unescape_value()?.into_owned();
                    match a.key.as_ref() {
                        b"version" => entry.version = v.parse().unwrap_or(0),
                        b"user" => entry.user = Some(v).filter(|u| !u.is_empty()),
                        b"timestamp" => entry.timestamp = Some(v),
                        b"changeset" => entry.changeset = v.parse().ok(),
                        b"visible" => entry.visible = v != "false",
                        _ => {}
                    }
                }
                out.push(entry);
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    out.sort_by_key(|e| e.version);
    Ok(out)
}

/// The entry for the version loaded, or the newest one if that isn't there.
pub fn pick(entries: &[Entry], version: u32) -> Option<&Entry> {
    entries.iter().find(|e| e.version == version).or_else(|| entries.last())
}

/// Where the server's own web pages live, for links: only the live OSM
/// database, whose site is openstreetmap.org. Other servers (a local test
/// server, a dev instance) have no web base Brisk knows of.
pub fn web_base(live: bool) -> Option<&'static str> {
    live.then_some("https://www.openstreetmap.org")
}

pub fn history_url(base: &str, kind: Kind, id: Id) -> String {
    format!("{}/{}/{id}/history", base.trim_end_matches('/'), kind.as_str())
}

pub fn changeset_url(base: &str, changeset: i64) -> String {
    format!("{}/changeset/{changeset}", base.trim_end_matches('/'))
}

/// "2024-05-01T12:34:56Z" as (year, month, day, hour, minute).
pub fn split_timestamp(ts: &str) -> Option<(i64, i64, i64, i64, i64)> {
    let (date, time) = ts.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>());
    let mut t = time.split([':', 'Z', '+', '.']).map(|p| p.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let (h, mi) = (t.next()?.ok()?, t.next()?.ok()?);
    Some((y, m, day, h, mi))
}

/// A timestamp in the computer's date style, marked UTC; the raw text if it isn't understood.
pub fn timestamp_text(ts: &str) -> String {
    match split_timestamp(ts) {
        Some((y, m, d, h, mi)) => format!("{} UTC", crate::datefmt::system().format(y, m, d, h, mi)),
        None => ts.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<osm version="0.6" generator="OpenStreetMap server">
 <way id="42" visible="true" version="2" changeset="200" timestamp="2024-05-01T12:34:56Z" user="Bob &amp; Co" uid="9">
  <nd ref="1"/><tag k="highway" v="residential"/>
 </way>
 <way id="42" visible="true" version="1" changeset="100" timestamp="2023-01-02T03:04:05Z" user="alice" uid="3">
  <nd ref="1"/>
 </way>
</osm>"#;

    #[test]
    fn history_comes_back_oldest_first_with_who_when_and_changeset() {
        let h = parse_history(XML.as_bytes()).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].version, 1);
        assert_eq!(h[0].user.as_deref(), Some("alice"));
        assert_eq!(h[1].user.as_deref(), Some("Bob & Co"));
        assert_eq!(h[1].timestamp.as_deref(), Some("2024-05-01T12:34:56Z"));
        assert_eq!(h[1].changeset, Some(200));
        assert!(h[1].visible);
    }

    #[test]
    fn an_anonymous_or_deleted_version_is_read() {
        let x = r#"<osm><node id="1" version="3" visible="false" changeset="5" timestamp="2020-01-01T00:00:00Z"/></osm>"#;
        let h = parse_history(x.as_bytes()).unwrap();
        assert_eq!((h[0].user.clone(), h[0].visible, h[0].changeset), (None, false, Some(5)));
    }

    #[test]
    fn the_loaded_version_is_picked_else_the_newest() {
        let h = parse_history(XML.as_bytes()).unwrap();
        assert_eq!(pick(&h, 1).unwrap().changeset, Some(100));
        assert_eq!(pick(&h, 9).unwrap().version, 2);
        assert!(pick(&[], 1).is_none());
    }

    #[test]
    fn bad_xml_is_an_error() {
        assert!(parse_history(b"<osm><way version=\"1\"></osm>").is_err());
    }

    #[test]
    fn links_go_to_openstreetmap_org() {
        let base = web_base(true).unwrap();
        assert_eq!(history_url(base, Kind::Way, 42), "https://www.openstreetmap.org/way/42/history");
        assert_eq!(history_url(base, Kind::Node, 7), "https://www.openstreetmap.org/node/7/history");
        assert_eq!(changeset_url(base, 200), "https://www.openstreetmap.org/changeset/200");
        assert_eq!(changeset_url("https://example.org/", 1), "https://example.org/changeset/1");
    }

    #[test]
    fn only_live_osm_has_a_web_base() {
        assert_eq!(web_base(false), None);
    }

    #[test]
    fn timestamps_split_and_fall_back() {
        assert_eq!(split_timestamp("2024-05-01T12:34:56Z"), Some((2024, 5, 1, 12, 34)));
        assert_eq!(split_timestamp("nonsense"), None);
        assert_eq!(timestamp_text("nonsense"), "nonsense");
        assert!(timestamp_text("2024-05-01T12:34:56Z").ends_with(" UTC"));
    }
}
