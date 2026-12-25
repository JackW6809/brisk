//! Checks on edited features, modelled on iD's validators: missing tags,
//! crossing ways, disconnected roads, almost-junctions, unclosed areas and
//! very close nodes. Errors block upload; warnings don't.

use crate::geo::{ground_factor, project, segment_cells, unproject};
use crate::osm::{ChangeKind, ERef, Graph, Id, Kind, Store, Tags, Way};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub severity: Severity,
    /// Short type, e.g. "Crossing ways".
    pub kind: &'static str,
    pub message: String,
    pub entity: ERef,
    /// Where to look (Mercator metres).
    pub at: [f64; 2],
}

impl Issue {
    pub fn blocks_upload(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// Which features to check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Edited,
    Everything,
}

const ROUTABLE: &[&str] = &[
    "motorway", "motorway_link", "trunk", "trunk_link", "primary", "primary_link", "secondary", "secondary_link",
    "tertiary", "tertiary_link", "unclassified", "residential", "living_street", "service", "road", "track", "path",
    "footway", "cycleway", "bridleway", "pedestrian", "steps", "busway",
];

fn is_routable(t: &Tags) -> bool {
    t.get("highway").is_some_and(|h| ROUTABLE.contains(&h.as_str()))
}

/// iD's crossing_ways feature type: "highway", "railway", "waterway",
/// "building" or "aeroway". Railways and waterways count only as lines.
fn crossing_class(w: &Way) -> Option<&'static str> {
    const HIGHWAY: &[&str] = &[
        "motorway", "trunk", "primary", "secondary", "tertiary", "residential", "motorway_link", "trunk_link",
        "primary_link", "secondary_link", "tertiary_link", "unclassified", "road", "service", "track", "living_street",
        "bus_guideway", "busway", "path", "footway", "cycleway", "bridleway", "pedestrian", "corridor", "steps", "ladder",
    ];
    const RAILWAY: &[&str] =
        &["rail", "light_rail", "tram", "subway", "monorail", "funicular", "miniature", "narrow_gauge", "disused", "preserved"];
    const WATERWAY: &[&str] = &["canal", "ditch", "drain", "fish_pass", "flowline", "river", "stream", "tidal_channel"];
    let t = &w.tags;
    let is = |k: &str, values: &[&str]| t.get(k).is_some_and(|v| values.contains(&v.as_str()));
    if is("aeroway", &["runway", "taxiway"]) {
        return Some("aeroway");
    }
    if has_tag(t, "building") && !is("building", &["demolished", "dismantled", "proposed", "razed"]) {
        return Some("building");
    }
    if is("highway", HIGHWAY) {
        return Some("highway");
    }
    if w.is_closed() && crate::style::is_area(t) {
        return None;
    }
    if is("railway", RAILWAY) {
        Some("railway")
    } else if is("waterway", WATERWAY) {
        Some("waterway")
    } else {
        None
    }
}

fn has_tag(t: &Tags, k: &str) -> bool {
    t.get(k).is_some_and(|v| v != "no")
}

/// iD's isLegitCrossing: a bridge or tunnel over or under something that
/// isn't one, bridges or tunnels on different layers, indoor features on
/// different levels, and buildings on different layers. Otherwise a layer
/// tag alone doesn't make a crossing of roads, railways or rivers fine.
fn legit_crossing(t1: &Tags, f1: &str, t2: &Tags, f2: &str) -> bool {
    let indoor = |t: &Tags| has_tag(t, "indoor") || has_tag(t, "level") || t.get("highway").is_some_and(|h| h == "corridor");
    let val = |t: &Tags, k: &str| t.get(k).cloned().unwrap_or_else(|| "0".into());
    if indoor(t1) && indoor(t2) && val(t1, "level") != val(t2, "level") {
        return true;
    }
    let (l1, l2) = (val(t1, "layer"), val(t2, "layer"));
    let bridge_ok = |f: &str| matches!(f, "highway" | "railway" | "waterway" | "aeroway");
    let tunnel_ok = |f: &str| matches!(f, "highway" | "railway" | "waterway");
    for (key, ok) in [("bridge", &bridge_ok as &dyn Fn(&str) -> bool), ("tunnel", &tunnel_ok)] {
        let (a, b) = (has_tag(t1, key), has_tag(t2, key));
        if ok(f1) && ok(f2) {
            if a != b || (a && b && l1 != l2) {
                return true;
            }
        } else if (ok(f1) && a) || (ok(f2) && b) {
            return true;
        }
    }
    let pier = |t: &Tags| t.get("man_made").is_some_and(|m| m == "pier");
    if (f1 == "waterway" && f2 == "highway" && pier(t2)) || (f2 == "waterway" && f1 == "highway" && pier(t1)) {
        return true;
    }
    (f1 == "building" || f2 == "building" || indoor(t1) || indoor(t2)) && l1 != l2
}

/// Tags that only make sense on a closed area.
fn needs_area(t: &Tags) -> bool {
    t.contains_key("building") && t.get("building").is_some_and(|b| b != "no")
        || t.contains_key("landuse")
        || t.get("amenity").is_some_and(|a| a == "parking")
        || t.get("leisure").is_some_and(|l| matches!(l.as_str(), "pitch" | "park" | "playground"))
        || t.get("area").is_some_and(|a| a == "yes")
}


/// A short description of a way, e.g. "Gower Street (residential road)".
pub fn describe_way(w: &Way) -> String {
    way_label(w)
}

fn way_label(w: &Way) -> String {
    let t = &w.tags;
    let kind = t
        .get("highway")
        .map(|h| match h.as_str() {
            "footway" => "footpath".to_string(),
            "path" => "path".to_string(),
            "cycleway" => "cycle path".to_string(),
            "bridleway" => "bridleway".to_string(),
            "steps" => "steps".to_string(),
            "pedestrian" => "pedestrian street".to_string(),
            "track" => "track".to_string(),
            h => format!("{} road", h.replace("_link", " link").replace('_', " ")),
        })
        .or_else(|| t.get("building").map(|_| "building".to_string()))
        .or_else(|| t.get("railway").map(|r| r.replace('_', " ")))
        .or_else(|| t.get("waterway").map(|r| r.replace('_', " ")))
        .unwrap_or_else(|| "line".into());
    match t.get("name").or_else(|| t.get("ref")) {
        Some(n) => format!("{n} ({kind})"),
        None => kind,
    }
}

const CELL: f64 = 200.0;

/// The longest key or value the OSM API takes, in characters.
pub const MAX_TAG_CHARS: usize = 255;

fn cell(p: [f64; 2]) -> (i64, i64) {
    ((p[0] / CELL).floor() as i64, (p[1] / CELL).floor() as i64)
}

struct Ctx<'a> {
    g: &'a Graph,
    parents: HashMap<Id, Vec<Id>>,
    /// Segments (way, index) of crossing-class ways by grid cell.
    grid: HashMap<(i64, i64), Vec<(Id, usize)>>,
    pts_of: HashMap<Id, Vec<[f64; 2]>>,
}

impl Ctx<'_> {
    fn pos(&self, id: Id) -> Option<[f64; 2]> {
        // A position that isn't a number (bad data) is treated as missing.
        self.g.nodes.get(&id).map(|n| project(n.lon, n.lat)).filter(|p| p[0].is_finite() && p[1].is_finite())
    }

    fn way_pts(&self, w: &Way) -> Vec<[f64; 2]> {
        w.nodes.iter().filter_map(|n| self.pos(*n)).collect()
    }

    fn mid(&self, w: &Way) -> [f64; 2] {
        w.nodes.get(w.nodes.len() / 2).and_then(|n| self.pos(*n)).unwrap_or([0.0, 0.0])
    }

    /// Somewhere on the feature, to zoom to.
    fn entity_pos(&self, e: &crate::osm::Entity) -> [f64; 2] {
        match e {
            crate::osm::Entity::Node(n) => project(n.lon, n.lat),
            crate::osm::Entity::Way(w) => self.mid(w),
            crate::osm::Entity::Relation(rel) => rel
                .members
                .iter()
                .find_map(|m| match m.kind {
                    Kind::Node => self.pos(m.id),
                    Kind::Way => self.g.ways.get(&m.id).map(|w| self.mid(w)),
                    Kind::Relation => None,
                })
                .unwrap_or([0.0, 0.0]),
        }
    }

    fn metres(&self, a: [f64; 2], b: [f64; 2]) -> f64 {
        (a[0] - b[0]).hypot(a[1] - b[1]) * ground_factor(unproject(a).1)
    }
}

/// Runs every check. `Scope::Edited` checks created and modified features
/// (as iD does); `Everything` checks all loaded data.
pub fn validate(store: &Store, scope: Scope) -> Vec<Issue> {
    let g = &store.cur;
    let mut parents: HashMap<Id, Vec<Id>> = HashMap::new();
    for w in g.ways.values() {
        for n in &w.nodes {
            parents.entry(*n).or_default().push(w.id);
        }
    }
    let mut cx = Ctx { g, parents, grid: HashMap::new(), pts_of: HashMap::new() };
    for w in g.ways.values() {
        if crossing_class(w).is_none() {
            continue;
        }
        let pts = cx.way_pts(w);
        for (i, s) in pts.windows(2).enumerate() {
            for c in segment_cells(s[0], s[1], CELL) {
                cx.grid.entry(c).or_default().push((w.id, i));
            }
        }
        cx.pts_of.insert(w.id, pts);
    }
    let cx = cx;
    let targets: Vec<ERef> = match scope {
        // As iD's "complete" diff: a moved or retagged node also counts
        // as an edit to every way it is in, so dragging a vertex until its
        // road crosses another is checked like editing the road itself.
        Scope::Edited => {
            let mut seen: HashSet<ERef> = HashSet::new();
            let mut v = Vec::new();
            for c in store.diff().into_iter().filter(|c| c.kind != ChangeKind::Delete) {
                let r = c.entity.eref();
                let parents: Vec<ERef> = match r.kind {
                    Kind::Node => cx.parents.get(&r.id).into_iter().flatten().map(|w| ERef::way(*w)).collect(),
                    _ => Vec::new(),
                };
                for x in std::iter::once(r).chain(parents) {
                    if seen.insert(x) {
                        v.push(x);
                    }
                }
            }
            v
        }
        Scope::Everything => g
            .ways
            .keys()
            .map(|id| ERef::way(*id))
            .chain(g.nodes.values().filter(|n| !n.tags.is_empty()).map(|n| ERef::node(n.id)))
            .chain(g.relations.keys().map(|id| ERef::relation(*id)))
            .collect(),
    };
    let mut out = Vec::new();
    let mut ways: Vec<&Way> = Vec::new();
    // iD makes a missing tag an error only on something you created or
    // changed; on data you haven't touched it is a warning, so it never
    // blocks saving your own edits.
    let edited: HashSet<ERef> = store.diff().iter().map(|c| c.entity.eref()).collect();
    let members: HashSet<ERef> =
        g.relations.values().flat_map(|r| r.members.iter().map(|m| ERef { kind: m.kind, id: m.id })).collect();
    for r in &targets {
        // The OSM API refuses the whole upload (HTTP 400) for a key or
        // value over 255 characters; iD's fields stop typing at 255.
        if let Some(e) = g.get(*r) {
            let long = |s: &String| s.chars().count() > MAX_TAG_CHARS;
            if let Some((k, _)) = e.tags().iter().find(|(k, v)| long(k) || long(v)) {
                let what = if long(k) { "a tag key".to_string() } else { format!("the {k} value") };
                out.push(Issue {
                    severity: Severity::Error,
                    kind: "Tag too long",
                    message: format!("{} {}: {what} is over {MAX_TAG_CHARS} characters", r.kind.as_str(), r.id),
                    entity: *r,
                    at: cx.entity_pos(&e),
                });
            }
        }
        let tags = match r.kind {
            Kind::Node => g.nodes.get(&r.id).map(|n| &n.tags),
            Kind::Way => g.ways.get(&r.id).map(|w| &w.tags),
            Kind::Relation => g.relations.get(&r.id).map(|x| &x.tags),
        };
        let Some(tags) = tags else { continue };
        let vertex = r.kind == Kind::Node && cx.parents.get(&r.id).is_some_and(|p| !p.is_empty());
        // A point the server has deleted is for the check at Save to ask
        // about, not an unused one of yours.
        let deleted = r.kind == Kind::Node && store.gone.contains_key(&r.id);
        if let Some((subtype, message)) = missing_tag(tags, r.kind, vertex, members.contains(r)).filter(|_| !deleted) {
            let at = match r.kind {
                Kind::Node => cx.pos(r.id),
                Kind::Way => g.ways.get(&r.id).map(|w| cx.mid(w)),
                Kind::Relation => g.relations[&r.id].members.iter().find_map(|m| match m.kind {
                    Kind::Node => cx.pos(m.id),
                    Kind::Way => g.ways.get(&m.id).map(|w| cx.mid(w)),
                    Kind::Relation => None,
                }),
            }
            .unwrap_or([0.0, 0.0]);
            let error = edited.contains(r) && subtype != MissingTag::UnknownRoad;
            out.push(Issue {
                severity: if error { Severity::Error } else { Severity::Warning },
                kind: if subtype == MissingTag::UnknownRoad { "Unknown road" } else { "Missing tags" },
                message,
                entity: *r,
                at,
            });
            if subtype != MissingTag::UnknownRoad {
                continue;
            }
        }
        if let Some(w) = g.ways.get(&r.id).filter(|_| r.kind == Kind::Way) {
            if !w.tags.is_empty() {
                ways.push(w);
            }
        }
    }

    for w in &ways {
        let r = ERef::way(w.id);
        if needs_area(&w.tags) && !w.is_closed() {
            out.push(Issue {
                severity: Severity::Warning,
                kind: "Unclosed area",
                message: format!("{} should be a closed area", way_label(w)),
                entity: r,
                at: cx.mid(w),
            });
        }
        close_nodes(&cx, w, &mut out);
        if is_routable(&w.tags) {
            disconnected(&cx, w, &mut out);
            almost_junction(&cx, w, &mut out);
        }
    }
    crossings(&cx, &ways, &mut out);
    duplicate_restrictions(&cx, &targets, &mut out);
    out.sort_by(|a, b| a.severity.cmp(&b.severity).then(a.kind.cmp(b.kind)));
    out
}

/// Turn restrictions with the same from, via and to as another one. Rules
/// that differ in who or when they apply to (except*, day_*, hour_*,
/// restriction:hgv, restriction:conditional...) are not duplicates.
fn duplicate_restrictions(cx: &Ctx, targets: &[ERef], out: &mut Vec<Issue>) {
    use crate::turns::Via;
    type Key = (Id, Via, Id, Vec<(String, String)>);
    let key = |r: &crate::osm::Relation| -> Option<Key> {
        let (from, via, to) = crate::turns::members(r)?;
        let via = match via {
            Via::Ways(mut v) => {
                v.sort_unstable();
                Via::Ways(v)
            }
            v => v,
        };
        // Tags that say who or when a rule applies to; except lists in any
        // order.
        let who_when = r
            .tags
            .iter()
            .filter(|(k, _)| ["except", "day_", "hour_", "restriction:"].iter().any(|p| k.starts_with(p)))
            .map(|(k, v)| {
                let v = if k.starts_with("except") && !k.contains(":conditional") {
                    let mut parts: Vec<&str> = v.split(';').map(str::trim).collect();
                    parts.sort_unstable();
                    parts.join(";")
                } else {
                    v.clone()
                };
                (k.clone(), v)
            })
            .collect();
        Some((from, via, to, who_when))
    };
    let mut by_key: HashMap<Key, Vec<Id>> = HashMap::new();
    for r in cx.g.relations.values() {
        if let Some(k) = key(r) {
            by_key.entry(k).or_default().push(r.id);
        }
    }
    for t in targets.iter().filter(|t| t.kind == Kind::Relation) {
        let Some(r) = cx.g.relations.get(&t.id) else { continue };
        let Some(k) = key(r) else { continue };
        let mut others: Vec<Id> = by_key[&k].iter().copied().filter(|id| *id != r.id).collect();
        if others.is_empty() {
            continue;
        }
        others.sort_unstable();
        let name = |id: Id| cx.g.ways.get(&id).map_or(format!("way {id}"), way_label);
        let kind = |r: &crate::osm::Relation| r.tags.get("restriction").cloned().unwrap_or_else(|| "restriction".into());
        let other = &cx.g.relations[&others[0]];
        let same = if kind(other) == kind(r) { "the same rule" } else { "a different rule" };
        out.push(Issue {
            severity: Severity::Warning,
            kind: "Duplicate turn restriction",
            message: format!(
                "Turn restriction from {} to {} has the same ways as relation {} ({same}: {})",
                name(k.0),
                name(k.2),
                others[0],
                kind(other)
            ),
            entity: *t,
            at: cx.entity_pos(&crate::osm::Entity::Relation(r.clone())),
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissingTag {
    Any,
    Descriptive,
    RelationType,
    UnknownRoad,
}

/// iD's osmIsInterestingTag: keys that say nothing about what a feature is.
fn interesting_key(k: &str) -> bool {
    const DULL: [&str; 16] = [
        "attribution", "created_by", "import_uuid", "geobase:datasetName", "geobase:uuid", "KSJ2:curve_id", "KSJ2:lat",
        "KSJ2:long", "lat", "latitude", "lon", "longitude", "source", "source_ref", "odbl", "odbl:note",
    ];
    !DULL.contains(&k) && !["source:", "source_ref:", "tiger:"].iter().any(|p| k.starts_with(p))
}

/// iD's missing_tag check. A vertex or a relation member may be untagged;
/// a feature with only a name, note or source still says nothing about
/// what it is; `highway=road` is flagged even on a relation member.
fn missing_tag(t: &Tags, kind: Kind, vertex: bool, member: bool) -> Option<(MissingTag, String)> {
    let what = match kind {
        Kind::Node => "A point",
        Kind::Way => "A line",
        Kind::Relation => "A relation",
    };
    if !vertex && !member {
        let descriptive = t
            .keys()
            .filter(|k| *k != "area" && interesting_key(k))
            .filter(|k| !["description", "name", "start_date", "oneway"].iter().any(|a| *k == a || k.starts_with(&format!("{a}:"))))
            .count();
        if t.is_empty() {
            return Some((MissingTag::Any, format!("{what} has no tags: choose what it is, or delete it")));
        }
        if descriptive == 0 || (kind == Kind::Relation && descriptive == 1 && t.get("type").is_some_and(|v| v == "multipolygon")) {
            return Some((MissingTag::Descriptive, format!("{what} has no descriptive tags: choose what it is")));
        }
        if kind == Kind::Relation && !t.contains_key("type") {
            return Some((MissingTag::RelationType, format!("{what} has no type tag")));
        }
    }
    if kind == Kind::Way && t.get("highway").is_some_and(|h| h == "road") {
        return Some((MissingTag::UnknownRoad, "A road of unknown type (highway=road): choose its type".into()));
    }
    None
}

/// Consecutive nodes under 20 cm apart (iD's "very close points").
fn close_nodes(cx: &Ctx, w: &Way, out: &mut Vec<Issue>) {
    for p in w.nodes.windows(2) {
        let (Some(a), Some(b)) = (cx.pos(p[0]), cx.pos(p[1])) else { continue };
        if p[0] != p[1] && cx.metres(a, b) < 0.2 {
            out.push(Issue {
                severity: Severity::Warning,
                kind: "Very close points",
                message: format!("{} has two points almost on top of each other", way_label(w)),
                entity: ERef::way(w.id),
                at: a,
            });
            return;
        }
    }
}

/// A road whose whole connected network is small and new (iD's
/// "disconnected way"): walks the road network from this way.
fn disconnected(cx: &Ctx, w: &Way, out: &mut Vec<Issue>) {
    if w.tags.get("highway").is_some_and(|h| h == "service" || h == "track" || h == "path" || h == "footway") && w.id > 0 {
        return;
    }
    let mut seen: HashSet<Id> = HashSet::from([w.id]);
    let mut queue = vec![w.id];
    while let Some(id) = queue.pop() {
        let Some(way) = cx.g.ways.get(&id) else { continue };
        for n in &way.nodes {
            if cx.g.nodes.get(n).is_some_and(|n| n.tags.get("noexit").is_some_and(|v| v == "yes") || n.tags.contains_key("entrance")) {
                return;
            }
            for p in cx.parents.get(n).into_iter().flatten() {
                if seen.contains(p) {
                    continue;
                }
                let Some(pw) = cx.g.ways.get(p) else { continue };
                if !is_routable(&pw.tags) {
                    continue;
                }
                // Reaching an existing road, or a big network, means it is connected.
                if *p > 0 || seen.len() > 30 {
                    return;
                }
                seen.insert(*p);
                queue.push(*p);
            }
        }
    }
    if w.id > 0 && seen.len() == 1 {
        // An existing road that touches no other road at all.
        let touches = w.nodes.iter().any(|n| cx.parents.get(n).is_some_and(|p| p.len() > 1));
        if touches {
            return;
        }
    }
    out.push(Issue {
        severity: Severity::Warning,
        kind: "Disconnected road",
        message: format!("{} is not connected to other roads", way_label(w)),
        entity: ERef::way(w.id),
        at: cx.mid(w),
    });
}

/// A road end within 5 m of another road it doesn't join.
fn almost_junction(cx: &Ctx, w: &Way, out: &mut Vec<Issue>) {
    if w.is_closed() {
        return;
    }
    for end in [w.nodes.first(), w.nodes.last()].into_iter().flatten() {
        if cx.parents.get(end).is_some_and(|p| p.len() > 1) {
            continue;
        }
        if cx.g.nodes.get(end).is_some_and(|n| n.tags.get("noexit").is_some_and(|v| v == "yes")) {
            continue;
        }
        let Some(p) = cx.pos(*end) else { continue };
        let scale = ground_factor(unproject(p).1);
        let reach = 5.0 / scale;
        let c = cell(p);
        for x in c.0 - 1..=c.0 + 1 {
            for y in c.1 - 1..=c.1 + 1 {
                for &(oid, j) in cx.grid.get(&(x, y)).into_iter().flatten() {
                    let other = &cx.g.ways[&oid];
                    if oid == w.id || !is_routable(&other.tags) || other.nodes.contains(end) {
                        continue;
                    }
                    let op = &cx.pts_of[&oid];
                    if dist_to_segment(p, op[j], op[j + 1]) < reach {
                        out.push(Issue {
                            severity: Severity::Warning,
                            kind: "Almost junction",
                            message: format!("{} very nearly joins {}", way_label(w), way_label(other)),
                            entity: ERef::way(w.id),
                            at: p,
                        });
                        return;
                    }
                }
            }
        }
    }
}


fn dist_to_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

/// Proper intersection of two segments (not at shared end points).
fn intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> Option<[f64; 2]> {
    let r = [b[0] - a[0], b[1] - a[1]];
    let s = [d[0] - c[0], d[1] - c[1]];
    let den = r[0] * s[1] - r[1] * s[0];
    if den.abs() < 1e-12 {
        return None;
    }
    let t = ((c[0] - a[0]) * s[1] - (c[1] - a[1]) * s[0]) / den;
    let u = ((c[0] - a[0]) * r[1] - (c[1] - a[1]) * r[0]) / den;
    let eps = 1e-9;
    (t > eps && t < 1.0 - eps && u > eps && u < 1.0 - eps).then(|| [a[0] + t * r[0], a[1] + t * r[1]])
}

/// Ways of crossing classes that cross without a shared node, on the same
/// layer and with neither on a bridge or in a tunnel.
fn crossings(cx: &Ctx, ways: &[&Way], out: &mut Vec<Issue>) {
    let (grid, pts_of) = (&cx.grid, &cx.pts_of);
    let mut reported: HashSet<(Id, Id)> = HashSet::new();
    for w in ways {
        let Some(class) = crossing_class(w) else { continue };
        let Some(pts) = pts_of.get(&w.id) else { continue };
        for s in pts.windows(2) {
            for c in segment_cells(s[0], s[1], CELL) {
                for &(oid, j) in grid.get(&c).into_iter().flatten() {
                    if oid == w.id || reported.contains(&(w.id.min(oid), w.id.max(oid))) {
                        continue;
                    }
                    let other = &cx.g.ways[&oid];
                    let oclass = crossing_class(other).unwrap();
                    if legit_crossing(&w.tags, class, &other.tags, oclass) {
                        continue;
                    }
                    let op = &pts_of[&oid];
                    if let Some(at) = intersect(s[0], s[1], op[j], op[j + 1]) {
                        reported.insert((w.id.min(oid), w.id.max(oid)));
                        let what = if class == "building" && oclass == "building" { "Buildings overlap" } else { "Crossing ways" };
                        out.push(Issue {
                            severity: Severity::Warning,
                            kind: what,
                            message: format!("{} crosses {}", way_label(w), way_label(other)),
                            entity: ERef::way(w.id),
                            at,
                        });
                    }
                }
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn finds_crossing_and_missing_tags() {
        let mut s = Store::default();
        let pts = [(-0.001, 0.0), (0.001, 0.0), (0.0, -0.001), (0.0, 0.001)];
        let ids: Vec<Id> = pts.iter().map(|(lon, lat)| s.add_node(*lon, *lat, Tags::new())).collect();
        let a = s.start_way(ids[0], ids[1]);
        let b = s.start_way(ids[2], ids[3]);
        let issues = validate(&s, Scope::Edited);
        assert_eq!(issues.iter().filter(|i| i.kind == "Missing tags").count(), 2);
        s.set_tags(ERef::way(a), tags(&[("highway", "residential")]));
        s.set_tags(ERef::way(b), tags(&[("highway", "residential")]));
        let issues = validate(&s, Scope::Edited);
        assert!(issues.iter().any(|i| i.kind == "Crossing ways"), "{issues:?}");
        assert!(issues.iter().all(|i| !i.blocks_upload()));
    }

    #[test]
    fn nan_and_long_segments_do_not_stall() {
        // A NaN node used to put a segment's far end in cell 0, so the
        // grid filled a box of ~50 million cells.
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, -2.45, 52.68), (2, f64::NAN, 52.68), (3, -2.44, f64::NAN), (4, -2.0, 52.9), (5, -2.449, 52.681)] {
            g.put(crate::osm::Entity::Node(crate::osm::Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let hw = tags(&[("highway", "service")]);
        g.put(crate::osm::Entity::Way(Way { id: 1, version: 1, nodes: vec![1, 2, 3, 4], tags: hw.clone() }));
        g.put(crate::osm::Entity::Way(Way { id: 2, version: 1, nodes: vec![5, 4], tags: hw }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let t = std::time::Instant::now();
        let _ = validate(&s, Scope::Everything);
        assert!(t.elapsed().as_secs() < 2, "{:?}", t.elapsed());
    }

    #[test]
    fn tag_over_255_characters_blocks_upload() {
        let mut s = Store::default();
        let ok = "Ŵ".repeat(255);
        let a = s.add_node(0.0, 0.0, tags(&[("amenity", "cafe"), ("name", &ok)]));
        assert!(!validate(&s, Scope::Edited).iter().any(|i| i.kind == "Tag too long"));
        s.set_tags(ERef::node(a), tags(&[("amenity", "cafe"), ("name", &format!("{ok}x"))]));
        let issues = validate(&s, Scope::Edited);
        let i = issues.iter().find(|i| i.kind == "Tag too long").expect("long value flagged");
        assert!(i.blocks_upload() && i.message.contains("name"), "{}", i.message);
        // A relation's long value is caught under either scope.
        let rel = s.new_id();
        let rt = tags(&[("type", "route"), ("name", &format!("{ok}x"))]);
        s.commit(
            "New relation",
            vec![(ERef::relation(rel), Some(crate::osm::Entity::Relation(crate::osm::Relation { id: rel, version: 0, members: vec![], tags: rt })))],
        );
        for scope in [Scope::Edited, Scope::Everything] {
            assert!(validate(&s, scope).iter().any(|i| i.kind == "Tag too long" && i.entity == ERef::relation(rel)));
        }
    }

    /// Two loaded roads, a west-east one and a short one north of it.
    fn two_roads() -> Store {
        use crate::osm::{Entity, Graph, Node, Way};
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, -0.001, 0.0), (2, 0.001, 0.0), (3, 0.0, 0.0005), (4, 0.0, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let road = tags(&[("highway", "residential")]);
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2], tags: road.clone() }));
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![3, 4], tags: road }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn missing_tags_as_id() {
        let mut s = two_roads();
        // Untouched data: an untagged line is only a warning.
        s.set_tags(ERef::way(10), Tags::new());
        s.undo();
        let mut g = (*s.cur).clone();
        g.ways.get_mut(&11).unwrap().tags = Tags::new();
        let mut t = Store::new();
        t.merge_loaded(g);
        let all = validate(&t, Scope::Everything);
        let m: Vec<_> = all.iter().filter(|i| i.kind == "Missing tags").collect();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].severity, Severity::Warning, "untouched: warning");
        // Edited: an error. A name alone isn't descriptive.
        t.set_tags(ERef::way(11), tags(&[("name", "Foo"), ("source", "survey")]));
        let e = validate(&t, Scope::Edited);
        assert!(e.iter().any(|i| i.kind == "Missing tags" && i.severity == Severity::Error && i.message.contains("descriptive")), "{e:?}");
        // highway=road: a warning of its own, and the road is still checked.
        t.set_tags(ERef::way(11), tags(&[("highway", "road")]));
        let e = validate(&t, Scope::Edited);
        assert!(e.iter().any(|i| i.kind == "Unknown road" && i.severity == Severity::Warning));
        assert!(!e.iter().any(|i| i.kind == "Missing tags"));
        assert!(e.iter().any(|i| i.kind == "Disconnected road"));
    }

    #[test]
    fn dragging_a_vertex_checks_its_road() {
        let mut s = two_roads();
        assert!(validate(&s, Scope::Edited).is_empty());
        // Drag node 3 south of the other road: way 11 now crosses way 10,
        // though only the node is in the diff.
        s.move_node(3, 0.0, -0.0005);
        let issues = validate(&s, Scope::Edited);
        assert!(issues.iter().any(|i| i.kind == "Crossing ways"), "{issues:?}");
    }

    #[test]
    fn duplicate_turn_restrictions_are_flagged() {
        use crate::osm::{Entity, Member, Relation};
        let mut s = two_roads();
        let ways: Vec<Id> = s.cur.ways.keys().copied().collect();
        let (a, b) = (ways[0], ways[1]);
        let via = s.cur.ways[&a].nodes.iter().copied().find(|n| s.cur.ways[&b].nodes.contains(n));
        let rel = |id: Id, kind: &str, via: Vec<Member>, extra: &[(&str, &str)]| {
            let mut members = vec![Member { kind: Kind::Way, id: a, role: "from".into() }];
            members.extend(via);
            members.push(Member { kind: Kind::Way, id: b, role: "to".into() });
            let mut tags = tags(&[("type", "restriction"), ("restriction", kind)]);
            tags.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            (ERef::relation(id), Some(Entity::Relation(Relation { id, version: 0, members, tags })))
        };
        let node = |n: Option<Id>| vec![Member { kind: Kind::Node, id: n.unwrap_or(a), role: "via".into() }];
        let way = |w: Id| vec![Member { kind: Kind::Way, id: w, role: "via".into() }];
        let dupes = |s: &Store| validate(s, Scope::Edited).into_iter().filter(|i| i.kind == "Duplicate turn restriction").count();
        s.commit("one", vec![rel(-100, "no_left_turn", node(via), &[])]);
        assert_eq!(dupes(&s), 0);
        // A bus-only exception is a different rule.
        s.commit("two", vec![rel(-101, "no_left_turn", node(via), &[("except", "bus")])]);
        assert_eq!(dupes(&s), 0);
        // The same ways again, even with another kind: both flagged.
        // The same exceptions in another order are the same rule.
        s.commit("bus again", vec![rel(-105, "no_left_turn", node(via), &[("except", "bicycle;bus")])]);
        s.commit("bus too", vec![rel(-106, "no_left_turn", node(via), &[("except", "bus;bicycle")])]);
        assert_eq!(dupes(&s), 2);
        s.undo();
        s.undo();
        s.commit("three", vec![rel(-102, "only_straight_on", node(via), &[])]);
        assert_eq!(dupes(&s), 2);
        s.undo();
        // Via ways are compared in any order.
        s.commit("four", vec![rel(-103, "no_u_turn", [way(7), way(8)].concat(), &[]), rel(-104, "no_u_turn", [way(8), way(7)].concat(), &[])]);
        assert_eq!(dupes(&s), 2);
    }
}

#[cfg(test)]
mod crossing_tests {
    use super::*;

    fn t(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn crossings_follow_id_rules() {
        let road = t(&[("highway", "residential")]);
        // A layer tag alone doesn't make two roads cross legitimately.
        assert!(!legit_crossing(&road, "highway", &t(&[("highway", "primary"), ("layer", "1")]), "highway"));
        // A bridge over a road is fine; two bridges on one layer are not.
        let bridge = t(&[("highway", "primary"), ("bridge", "yes")]);
        assert!(legit_crossing(&road, "highway", &bridge, "highway"));
        assert!(!legit_crossing(&bridge, "highway", &bridge, "highway"));
        assert!(legit_crossing(&bridge, "highway", &t(&[("highway", "primary"), ("bridge", "yes"), ("layer", "2")]), "highway"));
        // Tunnels likewise; a culvert is a tunnel.
        assert!(legit_crossing(&road, "highway", &t(&[("waterway", "stream"), ("tunnel", "culvert")]), "waterway"));
        assert!(!legit_crossing(&road, "highway", &t(&[("waterway", "stream")]), "waterway"));
        // Buildings: a different layer is enough.
        let b = t(&[("building", "yes")]);
        assert!(!legit_crossing(&road, "highway", &b, "building"));
        assert!(legit_crossing(&t(&[("highway", "footway"), ("layer", "-1")]), "highway", &b, "building"));
        assert!(legit_crossing(&t(&[("highway", "footway"), ("tunnel", "building_passage")]), "highway", &b, "building"));
        // Indoor features on different levels.
        let c = |l: &str| t(&[("highway", "corridor"), ("level", l)]);
        assert!(legit_crossing(&c("1"), "highway", &c("2"), "highway"));
        // Piers over water.
        assert!(legit_crossing(&t(&[("highway", "footway"), ("man_made", "pier")]), "highway", &t(&[("waterway", "river")]), "waterway"));

        let w = |tags: Tags, closed: bool| Way { id: 1, version: 1, nodes: if closed { vec![1, 2, 3, 1] } else { vec![1, 2] }, tags };
        assert_eq!(crossing_class(&w(t(&[("railway", "disused")]), false)), Some("railway"));
        assert_eq!(crossing_class(&w(t(&[("building", "demolished")]), true)), None);
        assert_eq!(crossing_class(&w(t(&[("aeroway", "taxiway")]), false)), Some("aeroway"));
        assert_eq!(crossing_class(&w(t(&[("highway", "ladder")]), false)), Some("highway"));
    }
}
