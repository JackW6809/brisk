//! Osmose QA issues, as iD's "Osmose Issues" layer shows them, from
//! osmose.openstreetmap.fr's API 0.3.
//!
//! Osmose checks live OpenStreetMap data, so the app shows it only on live
//! OSM, never with a test server or a plugin's server. Only the map area is
//! sent (and an issue's id when you open or mark it), with Brisk's generic
//! User-Agent. Blocking: call these from worker threads.

use crate::osm::{ERef, Kind};
use serde_json::Value;
use std::time::Duration;

pub const API: &str = "https://osmose.openstreetmap.fr/api/0.3";
/// Issues asked for per area.
pub const LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    /// Osmose's uuid.
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    pub item: u32,
    pub class: u32,
    /// 1 (major), 2 (normal) or 3 (minor): the item's most serious level
    /// until the issue is opened, then the issue's own.
    pub level: u8,
    /// None until the issue is opened (the quick area query has no titles).
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub elems: Vec<ERef>,
}

/// What opening an issue adds: its own text and the item's explanation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detail {
    /// The issue's item and class (the area query has no class).
    pub item: u32,
    pub class: u32,
    pub level: Option<u8>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub detail: Option<String>,
    pub fix: Option<String>,
    pub trap: Option<String>,
    /// The affected elements, each with its tags as Osmose saw them.
    pub elems: Vec<(ERef, Vec<(String, String)>)>,
}

/// Each Osmose item's most serious level, from Osmose's `/items` list
/// (Dec 2026), so markers can be coloured without asking for every
/// issue's details (the area query only gives the item). Unknown items
/// count as 2.
const ITEM_LEVELS: &[(u32, u8)] = &[
    (0, 1), (1, 3), (1010, 2), (1040, 1), (1050, 1), (1060, 2), (1070, 2), (1080, 1), (1090, 1), (1100, 3), (1110, 1), (1120, 1), (1140, 3),
    (1150, 3), (1160, 1), (1170, 1), (1180, 2), (1190, 2), (1200, 2), (1210, 1), (1220, 2), (1221, 2), (1230, 1), (1240, 2), (1250, 3),
    (1260, 2), (1270, 1), (1280, 3), (1290, 2), (1300, 2), (1310, 3), (2010, 1), (2020, 3), (2030, 1), (2040, 3), (2060, 2), (2080, 1),
    (2090, 2), (2100, 3), (2110, 2), (2120, 3), (2130, 2), (2140, 3), (2150, 1), (2160, 3), (3010, 2), (3020, 1), (3030, 2), (3031, 2),
    (3032, 1), (3033, 3), (3040, 1), (3050, 1), (3060, 3), (3070, 2), (3080, 3), (3090, 3), (3091, 1), (3092, 2), (3093, 2), (3100, 3),
    (3110, 3), (3120, 3), (3130, 3), (3150, 1), (3160, 2), (3161, 1), (3170, 2), (3180, 2), (3190, 3), (3200, 3), (3210, 2), (3220, 1),
    (3230, 2), (3240, 2), (3250, 3), (3260, 3), (3350, 2), (3360, 2), (4010, 2), (4020, 1), (4030, 1), (4040, 1), (4060, 2), (4061, 2),
    (4070, 1), (4080, 1), (4090, 1), (4100, 3), (4110, 2), (4130, 3), (5010, 1), (5020, 2), (5030, 1), (5040, 2), (5050, 2), (5060, 1),
    (5070, 2), (5080, 1), (6010, 1), (6020, 3), (6030, 1), (6040, 1), (6060, 1), (7010, 3), (7011, 3), (7012, 2), (7020, 2), (7040, 2),
    (7050, 3), (7051, 3), (7070, 3), (7080, 3), (7090, 2), (7100, 3), (7110, 1), (7120, 1), (7130, 3), (7150, 3), (7160, 3), (7170, 2),
    (7190, 3), (7220, 3), (7240, 3), (7250, 3), (8010, 3), (8011, 3), (8012, 3), (8020, 3), (8021, 3), (8022, 3), (8025, 3), (8026, 3),
    (8030, 3), (8031, 3), (8032, 3), (8040, 3), (8042, 3), (8050, 3), (8051, 3), (8060, 3), (8070, 3), (8080, 3), (8090, 3), (8091, 3),
    (8100, 1), (8101, 3), (8110, 3), (8120, 3), (8121, 3), (8122, 3), (8130, 3), (8131, 3), (8132, 3), (8140, 3), (8150, 3), (8151, 3),
    (8152, 3), (8160, 3), (8161, 3), (8162, 3), (8170, 3), (8180, 3), (8182, 3), (8190, 3), (8191, 3), (8192, 3), (8200, 3), (8201, 3),
    (8202, 3), (8210, 3), (8211, 3), (8212, 3), (8221, 3), (8230, 3), (8240, 3), (8250, 3), (8260, 3), (8270, 2), (8280, 3), (8281, 3),
    (8282, 3), (8290, 3), (8292, 3), (8300, 2), (8310, 3), (8320, 3), (8330, 3), (8331, 3), (8340, 3), (8341, 3), (8350, 3), (8351, 3),
    (8360, 1), (8370, 3), (8380, 3), (8381, 3), (8382, 3), (8390, 3), (8391, 3), (8392, 3), (8400, 3), (8401, 3), (8410, 3), (8411, 3),
    (8412, 3), (8420, 3), (8430, 3), (8431, 3), (8450, 3), (8460, 3), (8470, 2), (8480, 1), (8490, 1), (8500, 1), (8510, 2), (8520, 3),
    (8530, 2), (8540, 3), (9000, 3), (9001, 2), (9002, 2), (9003, 2), (9004, 2), (9005, 3), (9006, 2), (9007, 2), (9009, 2), (9010, 3),
    (9011, 2), (9014, 2), (9015, 2), (9016, 2), (9017, 3), (9018, 2), (9019, 3), (9020, 3), (9100, 2),
];

pub fn item_level(item: u32) -> u8 {
    ITEM_LEVELS.binary_search_by_key(&item, |(i, _)| *i).map_or(2, |k| ITEM_LEVELS[k].1)
}

pub fn level_name(level: u8) -> &'static str {
    match level {
        1 => "Major issue",
        2 => "Issue",
        _ => "Minor issue",
    }
}

/// Osmose's translated text: `{"auto": "…"}` or `{"en": "…"}`, or a string.
fn text(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Object(m) => m.get("en").or_else(|| m.get("auto")).or_else(|| m.values().next())?.as_str()?.to_string(),
        _ => return None,
    };
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// A number that may come as text ("2090", "52.67").
fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// An element: `{"type": "W", "id": 1}` (issue lists) or
/// `{"type": "way", "id": 1}` (an issue's details).
fn elem(e: &Value) -> Option<ERef> {
    let id = e.get("id")?.as_i64()?;
    let kind = match e.get("type")?.as_str()? {
        "N" | "node" => Kind::Node,
        "W" | "way" => Kind::Way,
        "R" | "relation" => Kind::Relation,
        _ => return None,
    };
    Some(ERef { kind, id })
}

/// An Osmose issue id: a uuid, so hex digits and dashes only.
fn is_issue_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn issue(v: &Value) -> Option<Issue> {
    let item = num(v.get("item")).unwrap_or(0.0) as u32;
    Some(Issue {
        // Goes into URL paths: only an Osmose uuid (hex and dashes).
        id: v.get("id")?.as_str().filter(|id| is_issue_id(id))?.to_string(),
        lon: num(v.get("lon"))?,
        lat: num(v.get("lat"))?,
        item,
        class: num(v.get("class")).unwrap_or(0.0) as u32,
        level: num(v.get("level")).map_or_else(|| item_level(item), |l| l.clamp(1.0, 3.0) as u8),
        title: text(v.get("title")),
        subtitle: text(v.get("subtitle")),
        elems: v.get("elems").and_then(Value::as_array).map(|es| es.iter().filter_map(elem).collect()).unwrap_or_default(),
    })
}

/// The issues in an `/issues` reply (with or without `full=true`).
pub fn parse_issues(body: &str) -> Result<Vec<Issue>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Unexpected reply from Osmose: {e}"))?;
    let list = v.get("issues").and_then(Value::as_array).ok_or("Unexpected reply from Osmose")?;
    Ok(list.iter().filter_map(issue).collect())
}

/// An `/issue/<uuid>` reply (the explanation is filled in by [`parse_class`]).
pub fn parse_detail(body: &str) -> Result<Detail, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Unexpected reply from Osmose: {e}"))?;
    if !v.is_object() {
        return Err("Unexpected reply from Osmose".into());
    }
    let elems = v
        .get("elems")
        .and_then(Value::as_array)
        .map(|es| {
            es.iter()
                .filter_map(|e| {
                    let r = elem(e)?;
                    let tags = e
                        .get("tags")
                        .and_then(Value::as_array)
                        .map(|ts| ts.iter().filter_map(|t| Some((t.get("k")?.as_str()?.to_string(), t.get("v")?.as_str()?.to_string()))).collect())
                        .unwrap_or_default();
                    Some((r, tags))
                })
                .collect()
        })
        .unwrap_or_default();
    let level = num(v.get("level")).map(|l| l.clamp(1.0, 3.0) as u8);
    let (item, class) = (num(v.get("item")).unwrap_or(0.0) as u32, num(v.get("class")).unwrap_or(0.0) as u32);
    Ok(Detail { item, class, level, title: text(v.get("title")), subtitle: text(v.get("subtitle")), elems, ..Default::default() })
}

/// An `/items/<item>/class/<class>` reply: (detail, fix, trap) for the class.
pub fn parse_class(body: &str, class: u32) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<Value>(body) else { return (None, None, None) };
    let classes = v
        .get("categories")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|c| c.get("items").and_then(Value::as_array).into_iter().flatten())
        .flat_map(|i| i.get("class").and_then(Value::as_array).into_iter().flatten());
    for c in classes {
        if num(c.get("class")) == Some(class as f64) {
            return (text(c.get("detail")), text(c.get("fix")), text(c.get("trap")));
        }
    }
    (None, None, None)
}

fn agent() -> ureq::Agent {
    // Osmose can take most of a minute to answer when it's busy.
    crate::http::agent_connect(Duration::from_secs(10), Duration::from_secs(90))
}

fn reply(r: Result<ureq::Response, ureq::Error>) -> Result<String, String> {
    match r {
        Ok(resp) => resp.into_string().map_err(|e| format!("Could not read Osmose's reply: {e}")),
        Err(ureq::Error::Status(404, _)) => Err("Osmose no longer has this issue.".into()),
        Err(ureq::Error::Status(code, _)) => Err(format!("Osmose said HTTP {code}")),
        Err(ureq::Error::Transport(t)) => Err(format!("Could not reach Osmose: {}", t.kind())),
    }
}

/// Issues in a bbox (min_lon, min_lat, max_lon, max_lat). Not `full=true`:
/// that takes Osmose tens of seconds, so titles and elements come when an
/// issue is opened.
pub fn fetch(bbox: (f64, f64, f64, f64)) -> Result<Vec<Issue>, String> {
    let b = format!("{:.6},{:.6},{:.6},{:.6}", bbox.0, bbox.1, bbox.2, bbox.3);
    let r = agent().get(&format!("{API}/issues")).query("bbox", &b).query("limit", &LIMIT.to_string()).call();
    parse_issues(&reply(r)?)
}

/// An issue's details, with its class's explanation when Osmose has one.
pub fn fetch_detail(issue: &Issue) -> Result<Detail, String> {
    let r = agent().get(&format!("{API}/issue/{}", issue.id)).query("langs", "en").call();
    let mut d = parse_detail(&reply(r)?)?;
    let item = if d.item != 0 { d.item } else { issue.item };
    let r = agent().get(&format!("{API}/items/{item}/class/{}", d.class)).query("langs", "en").call();
    if let Ok(body) = reply(r) {
        (d.detail, d.fix, d.trap) = parse_class(&body, d.class);
    }
    Ok(d)
}

/// Marks an issue fixed (`done`) or a false positive.
pub fn mark(id: &str, done: bool) -> Result<(), String> {
    mark_at(API, id, done)
}

/// Osmose offers these two addresses for GET only, as iD asks for them.
fn mark_at(api: &str, id: &str, done: bool) -> Result<(), String> {
    let what = if done { "done" } else { "false" };
    reply(agent().get(&format!("{api}/issue/{id}/{what}")).call()).map(|_| ())
}

/// The issue's page on the Osmose website.
pub fn web_url(id: &str) -> String {
    format!("https://osmose.openstreetmap.fr/en/error/{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUES: &str = r#"{"issues":[
      {"lat":52.6810498,"lon":-2.4524339,"id":"7cbc9074-c123-2ce6-d77a-b6ce574b863f","item":"1070","source":14531,"class":8,
       "subtitle":null,"title":{"auto":"Highway intersecting highway"},"level":2,"update":"2026-12-11 05:56:31+00:00",
       "usernames":["a","b"],"osm_ids":{"ways":[448033081,448033090]},
       "elems":[{"id":448033081,"tags":{"highway":"service"},"type":"W","type_long":"way"},{"id":448033090,"type":"W","type_long":"way"}]},
      {"lat":52.67,"lon":-2.43,"id":"0dd0cf2d-ba3b-1d70-261b-c7e28bd5f310","item":"2090","class":1,"level":1,
       "title":{"auto":"Bad"},"subtitle":{"auto":"node 5"},"elems":[{"id":5,"type":"N"},{"id":6,"type":"R"},{"id":7,"type":"X"}]},
      {"lat":52.67,"id":"no-lon"}
    ]}"#;

    #[test]
    fn reads_issues() {
        let v = parse_issues(ISSUES).unwrap();
        assert_eq!(v.len(), 2, "an issue without a position is skipped");
        let a = &v[0];
        assert_eq!((a.item, a.class, a.level), (1070, 8, 2));
        assert_eq!(a.title.as_deref(), Some("Highway intersecting highway"));
        assert_eq!(a.subtitle, None);
        assert_eq!(a.elems, vec![ERef::way(448033081), ERef::way(448033090)]);
        let b = &v[1];
        assert_eq!((b.level, b.subtitle.as_deref()), (1, Some("node 5")));
        assert_eq!(b.elems, vec![ERef::node(5), ERef::relation(6)]);
        assert!(parse_issues("[]").is_err());
        // The quick reply: position, id and item only; the level comes from the item.
        let quick = parse_issues(r#"{"issues":[{"lat":52.67,"lon":-2.43,"id":"a1","item":"4020"},{"lat":1,"lon":2,"id":"b2","item":"99999"}]}"#).unwrap();
        assert_eq!((quick[0].item, quick[0].level, quick[0].title.clone()), (4020, 1, None));
        assert_eq!(quick[1].level, 2, "an unknown item counts as 2");
        assert_eq!(parse_issues(r#"{"issues":[]}"#).unwrap(), vec![]);
    }

    #[test]
    fn item_levels_are_sorted_for_lookup() {
        assert!(ITEM_LEVELS.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(item_level(1070), 2);
        assert_eq!(item_level(4020), 1);
        assert_eq!(item_level(1100), 3);
    }

    #[test]
    fn reads_an_issue_and_its_class() {
        let body = r#"{"lat":"52.6788385","lon":"-2.4374025","uuid":"a5ad","title":{"auto":"Unneeded tag on junction=roundabout"},
          "subtitle":{"auto":"Unnecessary tag oneway"},"level":3,"item":4020,"class":101,
          "elems":[{"way":true,"type":"way","id":37859864,"tags":[{"k":"name","v":"Hollinswood Roundabout"},{"k":"oneway","v":"yes"}]}],"new_elems":[]}"#;
        let d = parse_detail(body).unwrap();
        assert_eq!(d.subtitle.as_deref(), Some("Unnecessary tag oneway"));
        assert_eq!((d.level, d.item, d.class), (Some(3), 4020, 101));
        assert_eq!(d.elems.len(), 1);
        assert_eq!(d.elems[0].0, ERef::way(37859864));
        assert_eq!(d.elems[0].1[0], ("name".to_string(), "Hollinswood Roundabout".to_string()));
        let class = r#"{"categories":[{"id":40,"items":[{"item":4020,"class":[
          {"item":4020,"class":100,"detail":{"auto":"other"}},
          {"item":4020,"class":101,"title":{"auto":"t"},"detail":{"auto":"The tags `oneway=*` are not necessary."},"fix":null,"trap":{"en":"Careful."}}]}]}]}"#;
        let (detail, fix, trap) = parse_class(class, 101);
        assert_eq!(detail.as_deref(), Some("The tags `oneway=*` are not necessary."));
        assert_eq!(fix, None);
        assert_eq!(trap.as_deref(), Some("Careful."));
        assert_eq!(parse_class("nope", 1), (None, None, None));
    }
    #[test]
    fn ids_that_could_change_the_url_are_refused() {
        let body = r#"{"issues":[{"lat":1,"lon":2,"id":"../../user/x?y","item":"1","class":1},{"lat":1,"lon":2,"id":"7CBC9074-c123","item":"1","class":1}]}"#;
        let v = parse_issues(body).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "7CBC9074-c123");
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn marking_an_issue_is_a_get() {
        for (done, end) in [(true, "done"), (false, "false")] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let api = format!("http://{}", server.local_addr().unwrap());
            let asked = std::thread::spawn(move || {
                let (mut s, _) = server.accept().unwrap();
                let mut got = Vec::new();
                let mut buf = [0; 1024];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).unwrap();
                    assert!(n > 0, "the request was cut short");
                    got.extend_from_slice(&buf[..n]);
                }
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                String::from_utf8_lossy(&got).lines().next().unwrap_or_default().to_string()
            });
            mark_at(&api, "abc", done).unwrap();
            assert_eq!(asked.join().unwrap(), format!("GET /issue/abc/{end} HTTP/1.1"));
        }
    }
}
