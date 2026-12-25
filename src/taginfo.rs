//! Suggestions from taginfo.openstreetmap.org, as iD makes them: popular
//! values for a tag key (combo lists, plain text fields, the raw tag
//! editor) and popular keys while typing a new one.
//!
//! What is sent is only the tag key and, for typed suggestions, the text
//! typed so far, with Brisk's generic User-Agent; never anything about you
//! or the feature. Keys whose values are names, addresses, contact details
//! and the like ([`suggests_values`]) are never looked up. Requests run on
//! their own threads and wait until typing pauses; replies are cached for
//! the session, and a failed request (e.g. offline) just shows nothing.

use eframe::egui;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const API: &str = "https://taginfo.openstreetmap.org/api/4/key/values";
const KEYS_API: &str = "https://taginfo.openstreetmap.org/api/4/keys/all";
/// Rows asked for per values request; a full page means there may be more.
const VALUES_PAGE: usize = 25;
const KEYS_PAGE: usize = 10;
/// How long typing must pause before a typed-text request is sent.
pub const DEBOUNCE: Duration = Duration::from_millis(300);
/// A failed request is tried again after this long.
const RETRY: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub enum Values {
    Loading,
    Ready(Vec<Suggestion>),
    Failed,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub value: String,
    pub count: u64,
    pub description: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    data: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    value: String,
    count: u64,
    #[serde(default)]
    fraction: f64,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
struct KeysReply {
    data: Vec<KeyRow>,
}

#[derive(Deserialize)]
struct KeyRow {
    key: String,
    #[serde(default)]
    count_all: u64,
}

/// One request to taginfo.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Query {
    /// Values of a key; `like` is typed text to match ("" for the most used).
    Values { key: String, like: String },
    /// Keys matching typed text.
    Keys { like: String },
}

#[derive(Clone, Default)]
pub struct Taginfo {
    cache: Arc<Mutex<HashMap<Query, Values>>>,
    /// Typed-text requests waiting for typing to pause, and since when.
    pending: Arc<Mutex<HashMap<Query, Instant>>>,
    /// Requests whose reply filled a whole page (there may be more).
    full: Arc<Mutex<HashSet<Query>>>,
    /// When each failed request failed, to try it again later.
    failed_at: Arc<Mutex<HashMap<Query, Instant>>>,
}

impl Taginfo {
    /// Values for `key`, starting a fetch the first time it is asked for.
    pub fn values(&self, ctx: &egui::Context, key: &str) -> Values {
        if key.is_empty() || key.contains('\0') {
            return Values::Failed;
        }
        self.ask(ctx, Query::Values { key: key.to_string(), like: String::new() }, false)
    }

    /// Values of `key` to offer for the text `typed`, best first: the most
    /// used values, and if taginfo had more than one page of them, values
    /// matching the text (once typing pauses).
    pub fn values_like(&self, ctx: &egui::Context, key: &str, typed: &str) -> Values {
        if !suggests_values(key) || !plain_key(key) {
            return Values::Failed;
        }
        let typed = typed.trim();
        let top = match self.values(ctx, key) {
            Values::Ready(v) => v,
            other => return other,
        };
        let full = self.full.lock().unwrap().contains(&Query::Values { key: key.to_string(), like: String::new() });
        let mut all = top;
        if full && !typed.is_empty() {
            match self.ask(ctx, Query::Values { key: key.to_string(), like: typed.to_string() }, true) {
                Values::Ready(more) => {
                    for s in more {
                        if !all.iter().any(|f| f.value == s.value) {
                            all.push(s);
                        }
                    }
                }
                Values::Loading if matching(&all, typed).is_empty() => return Values::Loading,
                _ => {}
            }
        }
        Values::Ready(matching(&all, typed))
    }

    /// Keys to offer for the text `typed` (in `Suggestion::value`), keys
    /// that start with it first. Nothing is asked for until two characters
    /// are typed and typing pauses.
    pub fn keys_like(&self, ctx: &egui::Context, typed: &str) -> Values {
        let typed = typed.trim();
        if typed.chars().count() < 2 || !plain_key(typed) {
            return Values::Failed;
        }
        match self.ask(ctx, Query::Keys { like: typed.to_string() }, true) {
            Values::Ready(v) => Values::Ready(matching(&v, typed)),
            other => other,
        }
    }

    /// A request is waiting for typing to pause or for its reply (so a
    /// screenshot can wait for suggestions).
    pub fn busy(&self) -> bool {
        // A pending query nobody asks for again (the box lost focus) is dropped.
        let waiting = self.pending.lock().unwrap().values().any(|since| since.elapsed() < DEBOUNCE * 3);
        waiting || self.cache.lock().unwrap().values().any(|v| matches!(v, Values::Loading))
    }

    /// The cached reply to `q`, or starts fetching it on its own thread.
    /// With `debounce`, a request is only sent once the same query has been
    /// asked for over [`DEBOUNCE`], so typing doesn't send one per key.
    /// Locks are taken one at a time, never nested.
    fn ask(&self, ctx: &egui::Context, q: Query, debounce: bool) -> Values {
        let cached = self.cache.lock().unwrap().get(&q).cloned();
        match cached {
            Some(Values::Failed) => {
                let retry = self.failed_at.lock().unwrap().get(&q).is_none_or(|t| t.elapsed() >= RETRY);
                if !retry {
                    return Values::Failed;
                }
            }
            Some(v) => return v,
            None => {}
        }
        if debounce {
            let mut pending = self.pending.lock().unwrap();
            // Forget queries typed past long ago.
            pending.retain(|p, since| *p == q || since.elapsed() < DEBOUNCE * 3);
            match pending.get(&q) {
                Some(since) if since.elapsed() >= DEBOUNCE => {
                    pending.remove(&q);
                }
                Some(since) => {
                    ctx.request_repaint_after(DEBOUNCE.saturating_sub(since.elapsed()));
                    return Values::Loading;
                }
                None => {
                    pending.insert(q, Instant::now());
                    ctx.request_repaint_after(DEBOUNCE);
                    return Values::Loading;
                }
            }
        }
        self.cache.lock().unwrap().insert(q.clone(), Values::Loading);
        let (cache, full, failed_at, ctx) = (self.cache.clone(), self.full.clone(), self.failed_at.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = match fetch(&q) {
                Some((v, page_full)) => {
                    if page_full {
                        full.lock().unwrap().insert(q.clone());
                    }
                    Values::Ready(v)
                }
                None => {
                    failed_at.lock().unwrap().insert(q.clone(), Instant::now());
                    Values::Failed
                }
            };
            cache.lock().unwrap().insert(q, result);
            crate::pacing::wake(&ctx);
        });
        Values::Loading
    }
}

/// Text that can be sent as a key: no `=`, spaces or control characters.
fn plain_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 255 && !k.contains(|c: char| c == '=' || c.is_whitespace() || c.is_control())
}

/// Suggestions that start with `typed` (any case), then ones that contain
/// it, each most used first; not `typed` itself.
fn matching(list: &[Suggestion], typed: &str) -> Vec<Suggestion> {
    let q = typed.to_lowercase();
    let (mut starts, mut contains) = (Vec::new(), Vec::new());
    let mut list = list.to_vec();
    list.sort_by_key(|s| std::cmp::Reverse(s.count));
    for s in &list {
        let v = s.value.to_lowercase();
        if v == q {
            continue;
        }
        if v.starts_with(&q) {
            starts.push(s.clone());
        } else if v.contains(&q) {
            contains.push(s.clone());
        }
    }
    starts.extend(contains);
    starts
}

/// False for keys whose values are names, addresses, contact details,
/// dates, notes, links or ids: what you type there is yours, so it isn't
/// sent, and popular values wouldn't help anyway.
pub fn suggests_values(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    if k.is_empty() || k.contains('\0') {
        return false;
    }
    const EXACT: &[&str] = &[
        "name", "ref", "phone", "fax", "email", "website", "url", "note", "description", "fixme", "wikidata", "wikipedia", "image",
        "mapillary", "opening_hours", "collection_times", "service_times", "start_date", "end_date", "check_date", "survey:date",
        "source:date", "inscription", "flickr", "facebook", "instagram", "twitter", "architect", "subject", "branch", "postal_code",
        "wikimedia_commons", "panoramax", "artist_name", "sculptor",
    ];
    const PREFIXES: &[&str] = &[
        "name:", "addr:", "contact:", "ref:", "note:", "description:", "fixme:", "opening_hours:", "check_date:", "phone:", "website:", "url:",
        "gnis:", "subject:", "architect:",
    ];
    const SUFFIXES: &[&str] = &[
        "name", ":ref", ":wikidata", ":wikipedia", ":date", "_date", ":phone", ":email", ":website", ":url", ":conditional", ":ssid", ":id", "_id",
        ":mmsi", ":addr",
    ];
    // CamelCase keys aren't OSM keys (some other data's attributes are).
    let camel = key.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && key.chars().any(|c| c.is_ascii_lowercase());
    !(camel
        || EXACT.contains(&k.as_str())
        || PREFIXES.iter().any(|p| k.starts_with(p))
        || SUFFIXES.iter().any(|s| k.ends_with(s))
        || k.contains(":name:")
        || k.contains(":addr:")
        || k.split(':').any(|p| {
            // Dates, names in any form (alt_name, official_name:en) and
            // contact details anywhere in the key.
            p == "date"
                || p.starts_with("date_")
                || p.ends_with("_date")
                || p.ends_with("name")
                || ["phone", "mobile", "fax", "email", "website", "url", "addr", "contact"].contains(&p)
        }))
}

fn agent() -> ureq::Agent {
    crate::http::agent(Duration::from_secs(10))
}

/// The suggestions, and whether taginfo filled the whole page.
fn fetch(q: &Query) -> Option<(Vec<Suggestion>, bool)> {
    match q {
        Query::Values { key, like } => {
            let mut req = agent()
                .get(API)
                .query("key", key)
                .query("filter", "all")
                .query("lang", "en")
                .query("sortname", "count_all")
                .query("sortorder", "desc")
                .query("page", "1")
                .query("rp", &VALUES_PAGE.to_string())
                .query("qtype", "value");
            if !like.is_empty() {
                req = req.query("query", like);
            }
            values_from(&req.call().ok()?.into_string().ok()?, VALUES_PAGE)
        }
        Query::Keys { like } => {
            let body = agent()
                .get(KEYS_API)
                .query("query", like)
                .query("sortname", "count_all")
                .query("sortorder", "desc")
                .query("page", "1")
                .query("rp", &KEYS_PAGE.to_string())
                .call()
                .ok()?
                .into_string()
                .ok()?;
            keys_from(&body, KEYS_PAGE)
        }
    }
}

fn values_from(body: &str, page: usize) -> Option<(Vec<Suggestion>, bool)> {
    let reply: Reply = serde_json::from_str(body).ok()?;
    let full = reply.data.len() >= page;
    let v = reply
            .data
            .into_iter()
            // iD drops rare values and ones that are clearly not values.
            .filter(|r| r.fraction > 0.0 && !r.value.is_empty() && r.value.len() <= 255 && !r.value.contains(['=', '\n']))
            .map(|r| Suggestion { value: r.value, count: r.count, description: r.description })
            .collect();
    Some((v, full))
}

fn keys_from(body: &str, page: usize) -> Option<(Vec<Suggestion>, bool)> {
    let reply: KeysReply = serde_json::from_str(body).ok()?;
    let full = reply.data.len() >= page;
    let v = reply
            .data
            .into_iter()
            // Unused keys and ones that can't be typed as a key.
            .filter(|r| r.count_all > 0 && !r.key.is_empty() && r.key.len() <= 255 && !r.key.contains(|c: char| c == '=' || c.is_whitespace()))
            .map(|r| Suggestion { value: r.key, count: r.count_all, description: None })
            .collect();
    Some((v, full))
}

/// A use count in a few characters: 950, 12k, 3.4M.
pub fn count_text(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=99_999 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        100_000..=999_999 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

/// How iD shows a raw value from taginfo: "parking_aisle" -> "Parking aisle".
pub fn display(v: &str) -> String {
    let s = v.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_short() {
        assert_eq!(count_text(950), "950");
        assert_eq!(count_text(12_345), "12.3k");
        assert_eq!(count_text(40_000), "40k");
        assert_eq!(count_text(345_678), "345k");
        assert_eq!(count_text(3_400_000), "3.4M");
    }

    #[test]
    fn display_values() {
        assert_eq!(display("parking_aisle"), "Parking aisle");
        assert_eq!(display(""), "");
    }

    fn sugg(values: &[&str]) -> Vec<Suggestion> {
        values.iter().map(|v| Suggestion { value: v.to_string(), count: 1, description: None }).collect()
    }

    fn names(v: &[Suggestion]) -> Vec<&str> {
        v.iter().map(|s| s.value.as_str()).collect()
    }

    #[test]
    fn matches_start_first_then_contain() {
        let list = sugg(&["paving_stones", "asphalt", "Paved", "unpaved", "paved"]);
        // Equal counts keep their order; more used comes first.
        let mut counted = sugg(&["recycling", "library", "clinic"]);
        counted[0].count = 597;
        counted[1].count = 114;
        assert_eq!(names(&matching(&counted, "li")), ["library", "recycling", "clinic"]);
        assert_eq!(names(&matching(&list, "pav")), ["paving_stones", "Paved", "paved", "unpaved"]);
        // The value typed in full isn't offered back.
        assert_eq!(names(&matching(&list, "asphalt")), Vec::<&str>::new());
        assert_eq!(matching(&list, "").len(), 5);
    }

    #[test]
    fn personal_and_unique_values_are_not_looked_up() {
        for k in ["name", "name:cy", "alt_name", "official_name", "addr:street", "contact:phone", "phone", "website", "ref", "ref:GB:uprn",
            "note", "wikidata", "brand:wikidata", "check_date:opening_hours", "opening_hours", "maxspeed:conditional", "survey:date", "",
            "architect", "subject", "memorial:addr", "internet_access:ssid", "website:menu", "wikimedia_commons", "fhrs:id", "gnis:feature_id",
            "seamark:radio_station:mmsi", "opening_date", "wreck:date_sunk", "branch",
            "mobile", "contact:mobile", "mobile:phone", "alt_name:en", "official_name:en", "loc_name:cy", "short_name:en", "old_name:1990",
            "emergency:phone", "disused:addr:street"]
        {
            assert!(!suggests_values(k), "{k}");
        }
        for k in ["surface", "cuisine", "operator", "brand", "lanes", "highway", "building:material", "maxspeed"] {
            assert!(suggests_values(k), "{k}");
        }
    }

    #[test]
    fn replies_are_read_and_filtered() {
        let body = r#"{"data":[{"value":"asphalt","count":10,"fraction":0.5},{"value":"a=b","count":3,"fraction":0.1},{"value":"rare","count":1,"fraction":0}]}"#;
        let (v, full) = values_from(body, 25).unwrap();
        assert_eq!(names(&v), ["asphalt"]);
        assert!(!full);
        // A full page counts the rows taginfo sent, not the ones kept.
        assert!(values_from(body, 3).unwrap().1);
        let (k, _) = keys_from(r#"{"data":[{"key":"surface","count_all":100},{"key":"bad key","count_all":5},{"key":"unused","count_all":0}]}"#, 10).unwrap();
        assert_eq!(names(&k), ["surface"]);
        assert!(values_from("not json", 25).is_none());
    }

    #[test]
    fn typed_requests_wait_for_typing_to_pause_and_cache() {
        let ctx = egui::Context::default();
        let t = Taginfo::default();
        // Seed the cache as if replies had come in, so nothing is fetched.
        t.cache.lock().unwrap().insert(Query::Keys { like: "surf".into() }, Values::Ready(sugg(&["surface", "surface:note", "smoothness_surface"])));
        let Values::Ready(k) = t.keys_like(&ctx, "surf") else { panic!() };
        assert_eq!(names(&k), ["surface", "surface:note", "smoothness_surface"]);
        // Too short to ask about.
        assert!(matches!(t.keys_like(&ctx, "s"), Values::Failed));
        // A new query waits: it is pending, not sent.
        assert!(matches!(t.keys_like(&ctx, "highw"), Values::Loading));
        assert!(!t.cache.lock().unwrap().contains_key(&Query::Keys { like: "highw".into() }));
        assert!(t.pending.lock().unwrap().contains_key(&Query::Keys { like: "highw".into() }));
        // Two boxes asking at once each keep their own wait.
        assert!(matches!(t.keys_like(&ctx, "highwa"), Values::Loading));
        let since = t.pending.lock().unwrap()[&Query::Keys { like: "highw".into() }];
        assert!(matches!(t.keys_like(&ctx, "highw"), Values::Loading));
        assert_eq!(t.pending.lock().unwrap()[&Query::Keys { like: "highw".into() }], since, "not restarted");
        assert!(t.busy());
        // Values: a short list is filtered locally, with no typed request.
        t.cache.lock().unwrap().insert(Query::Values { key: "surface".into(), like: String::new() }, Values::Ready(sugg(&["asphalt", "paved", "unpaved"])));
        let Values::Ready(v) = t.values_like(&ctx, "surface", "pa") else { panic!() };
        assert_eq!(names(&v), ["paved", "unpaved"]);
        assert!(!t.pending.lock().unwrap().keys().any(|q| matches!(q, Query::Values { .. })), "no typed request for a short list");
        // Keys that can't be sent as keys.
        assert!(matches!(t.values_like(&ctx, "Joe Bloggs", "x"), Values::Failed));
        assert!(matches!(t.keys_like(&ctx, "name=Jo"), Values::Failed));
        // Keys that aren't looked up.
        assert!(matches!(t.values_like(&ctx, "name", "Th"), Values::Failed));
        // A failed reply shows nothing, until it's time to try again.
        let q = Query::Values { key: "cuisine".into(), like: String::new() };
        t.cache.lock().unwrap().insert(q.clone(), Values::Failed);
        t.failed_at.lock().unwrap().insert(q.clone(), Instant::now());
        assert!(matches!(t.values_like(&ctx, "cuisine", "pi"), Values::Failed));
    }

    /// Needs the network: `cargo test -- --ignored taginfo`.
    #[test]
    #[ignore]
    fn taginfo_fetch_surface() {
        let (v, full) = fetch(&Query::Values { key: "surface".into(), like: String::new() }).expect("taginfo reply");
        assert!(v.iter().any(|s| s.value == "asphalt"), "{v:?}");
        assert!(full);
        let (v, _) = fetch(&Query::Values { key: "cuisine".into(), like: "pi".into() }).expect("taginfo reply");
        assert!(v.iter().any(|s| s.value == "pizza"), "{v:?}");
    }

    /// Needs the network.
    #[test]
    #[ignore]
    fn taginfo_fetch_keys() {
        let (v, _) = fetch(&Query::Keys { like: "surfa".into() }).expect("taginfo reply");
        assert!(v.iter().any(|s| s.value == "surface"), "{v:?}");
    }
}

#[cfg(test)]
impl Taginfo {
    /// Puts a reply for `key` in the cache, so a test needs no request.
    pub(crate) fn seed(&self, key: &str, values: &[&str]) {
        let list = values.iter().map(|v| Suggestion { value: v.to_string(), count: 1, description: None }).collect();
        self.cache.lock().unwrap().insert(Query::Values { key: key.to_string(), like: String::new() }, Values::Ready(list));
    }
}
