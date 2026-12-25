//! iD's Square (actionOrthogonalize), Merge (actionJoin and actionMerge)
//! and Extract (actionExtract), on the edit store. Each is one undo step.
//! Geometry is worked out in Web Mercator metres, as iD works in its
//! (Mercator) screen projection.

use super::model::*;
use super::store::{reverse_tags, Store};
use crate::geo::{project, unproject};
use std::collections::{HashMap, HashSet};

/// iD's corner threshold: angles within this many degrees of straight or
/// square are adjusted, the rest are left alone.
pub const SQUARE_THRESHOLD_DEG: f64 = 13.0;
const SQUARE_EPSILON: f64 = 1e-4;
/// The OSM API's limit on nodes in one way.
const MAX_WAY_NODES: usize = 2000;

/// Why Square can't run, as iD says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SquareBlock {
    NotSquarish,
    SquareEnough,
    EndVertex,
    NotDownloaded,
}

impl SquareBlock {
    pub fn reason(self) -> &'static str {
        match self {
            SquareBlock::NotSquarish => "This can't be made square because it is not squarish.",
            SquareBlock::SquareEnough => "This can't be made more square than it already is.",
            SquareBlock::EndVertex => "This can't be squared because it is an end node.",
            SquareBlock::NotDownloaded => "This can't be made square because parts of it have not yet been downloaded.",
        }
    }
}

/// A question to `square_blocked` (the revision, the way, the corner) and
/// its answer.
pub(super) type SquareAsked = ((u64, Id, Option<Id>), Option<SquareBlock>);

/// iD's osmIsInterestingTag: any tag but a few bookkeeping ones.
pub fn is_interesting_key(k: &str) -> bool {
    !matches!(k, "attribution" | "created_by" | "source" | "odbl") && !k.starts_with("source:") && !k.starts_with("tiger:")
}

pub fn has_interesting_tags(tags: &Tags) -> bool {
    tags.keys().any(|k| is_interesting_key(k))
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn len(a: [f64; 2]) -> f64 {
    a[0].hypot(a[1])
}

fn normalize(a: [f64; 2]) -> [f64; 2] {
    let l = len(a);
    if l == 0.0 {
        [0.0, 0.0]
    } else {
        [a[0] / l, a[1] / l]
    }
}

/// iD's geoVecNormalizedDot: the cosine of the angle a-origin-b.
fn normalized_dot(a: [f64; 2], b: [f64; 2], origin: [f64; 2]) -> f64 {
    let (p, q) = (normalize(sub(a, origin)), normalize(sub(b, origin)));
    p[0] * q[0] + p[1] * q[1]
}

fn thresholds(threshold: f64) -> (f64, f64) {
    ((90.0 - threshold).to_radians().cos(), threshold.to_radians().cos())
}

/// iD's geoOrthoFilterDotProduct.
fn filter_dot(dotp: f64, lower: f64, upper: f64, allow_straight: bool) -> Option<f64> {
    let val = dotp.abs();
    if val < SQUARE_EPSILON || (allow_straight && (val - 1.0).abs() < SQUARE_EPSILON) {
        Some(0.0)
    } else if val < lower || val > upper {
        Some(dotp)
    } else {
        None
    }
}

/// iD's geoOrthoCanOrthogonalize: None when no corner is near square or
/// straight (not squarish), Some(0) when all are square already.
pub fn can_square(coords: &[[f64; 2]], closed: bool, allow_straight: bool) -> Option<u8> {
    let (lower, upper) = thresholds(SQUARE_THRESHOLD_DEG);
    let n = coords.len();
    let (first, last) = if closed { (0, n) } else { (1, n.saturating_sub(1)) };
    let mut score = None;
    for i in first..last {
        let (a, o, b) = (coords[(i + n - 1) % n], coords[i], coords[(i + 1) % n]);
        let Some(d) = filter_dot(normalized_dot(a, b, o), lower, upper, allow_straight) else { continue };
        if d.abs() > 0.0 {
            return Some(1);
        }
        score = Some(0);
    }
    score
}

/// iD's geoOrthoCalcScore.
fn square_score(coords: &[[f64; 2]], closed: bool) -> f64 {
    let (lower, upper) = thresholds(SQUARE_THRESHOLD_DEG);
    let n = coords.len();
    let (first, last) = if closed { (0, n) } else { (1, n.saturating_sub(1)) };
    let mut score = 0.0;
    for i in first..last {
        let (a, o, b) = (coords[(i + n - 1) % n], coords[i], coords[(i + 1) % n]);
        let dot = if o == a || o == b { 1.0 } else { normalized_dot(a, b, o) };
        let Some(d) = filter_dot(dot, lower, upper, false) else { continue };
        score += 2.0 * (d - 1.0).abs().min(d.abs().min((d + 1.0).abs()));
    }
    score
}

/// iD's geoVecProject: the nearest point to `a` on the polyline.
fn project_on(a: [f64; 2], pts: &[[f64; 2]]) -> Option<[f64; 2]> {
    let mut best: Option<(f64, [f64; 2])> = None;
    for w in pts.windows(2) {
        let (o, s) = (w[0], sub(w[1], w[0]));
        let ss = s[0] * s[0] + s[1] * s[1];
        let v = sub(a, o);
        let t = if ss == 0.0 { 0.0 } else { (v[0] * s[0] + v[1] * s[1]) / ss };
        let p = if t < 0.0 {
            o
        } else if t > 1.0 {
            w[1]
        } else {
            [o[0] + t * s[0], o[1] + t * s[1]]
        };
        let d = len(sub(p, a));
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, p));
        }
    }
    best.map(|(_, p)| p)
}

/// What Square does to a ring or line: new places for the corners, and
/// the points on nearly straight stretches, with the place on the squared
/// outline each would move to (iD deletes the plain ones instead).
#[derive(Debug, Default)]
pub struct SquarePlan {
    pub moves: Vec<(usize, [f64; 2])>,
    pub straights: Vec<(usize, [f64; 2])>,
}

/// The points on nearly straight stretches, which Square leaves out of the
/// squaring. The tip of a sharp spike is one only if Square may drop it
/// (`drops`): moved onto the outline it would land on its neighbour, so one
/// that has to stay is a corner like any other.
fn straight_points(pts: &[[f64; 2]], closed: bool, drops: &[bool]) -> Vec<usize> {
    let (_, upper) = thresholds(SQUARE_THRESHOLD_DEG);
    let n = pts.len();
    (0..n)
        .filter(|&i| {
            if !closed && (i == 0 || i == n - 1) {
                return false;
            }
            let (a, b, o) = (pts[(i + n - 1) % n], pts[(i + 1) % n], pts[i]);
            let dot = normalized_dot(a, b, o);
            o == a || o == b || dot < -upper || (dot > upper && drops[i])
        })
        .collect()
}

/// iD's actionOrthogonalize on `pts` (an open line's points, or a closed
/// ring's without the repeated last one). `repeated[i]` marks a point
/// whose node appears more than once (a self-intersection): it stays put.
/// `drops[i]` marks a point Square may delete (see `straight_points`).
pub fn square_points(pts: &[[f64; 2]], closed: bool, repeated: &[bool], drops: &[bool]) -> SquarePlan {
    let (lower, upper) = thresholds(SQUARE_THRESHOLD_DEG);
    let mut plan = SquarePlan::default();
    // The motion iD gives point i of `arr` (indices into the original
    // points in `idx`); it also notes the last near-square corner.
    let motion = |arr: &[[f64; 2]], idx: &[usize], i: usize, corner: &mut (usize, f64)| -> [f64; 2] {
        let n = arr.len();
        if (!closed && (i == 0 || i == n - 1)) || repeated[idx[i]] {
            return [0.0, 0.0];
        }
        let (a, o, b) = (arr[(i + n - 1) % n], arr[i], arr[(i + 1) % n]);
        let (p, q) = (sub(a, o), sub(b, o));
        let scale = 2.0 * len(p).min(len(q));
        let (p, q) = (normalize(p), normalize(q));
        let dotp = p[0] * q[0] + p[1] * q[1];
        if dotp.abs() < lower {
            *corner = (i, dotp.abs());
            let v = normalize([p[0] + q[0], p[1] + q[1]]);
            return [v[0] * 0.1 * dotp * scale, v[1] * 0.1 * dotp * scale];
        }
        [0.0, 0.0]
    };

    // Straight is about 180 degrees: a spike's near 0 has no line to move to.
    if pts.len() == 3 && !closed && !repeated[1] && normalized_dot(pts[0], pts[2], pts[1]) < -upper {
        // One nearly straight corner: straighten it, moving it onto the
        // line between its neighbours.
        if let Some(p) = project_on(pts[1], &[pts[0], pts[2]]) {
            if p != pts[1] {
                plan.moves.push((1, p));
            }
        }
        return plan;
    }
    if pts.len() == 3 {
        // A right triangle, or one corner: only one point moves.
        let idx = [0, 1, 2];
        let mut arr = pts.to_vec();
        let mut corner = (0usize, 1.0f64);
        for _ in 0..1000 {
            let m: Vec<[f64; 2]> = (0..3).map(|i| motion(&arr, &idx, i, &mut corner)).collect();
            let c = corner.0;
            arr[c] = [arr[c][0] + m[c][0], arr[c][1] + m[c][1]];
            if corner.1 < SQUARE_EPSILON {
                break;
            }
        }
        // Squaring one corner can make another near square, which takes
        // over: every one that moved goes in.
        for (c, p) in arr.iter().enumerate() {
            if *p != pts[c] {
                plan.moves.push((c, *p));
            }
        }
        return plan;
    }

    // Leave out points on nearly straight stretches, square the rest.
    let straights = straight_points(pts, closed, drops);
    let idx: Vec<usize> = (0..pts.len()).filter(|i| !straights.contains(i)).collect();
    let mut simple: Vec<[f64; 2]> = idx.iter().map(|&i| pts[i]).collect();
    let mut best = simple.clone();
    let mut score = f64::INFINITY;
    let mut corner = (0usize, 1.0f64);
    // The outline is scored before any corner moves: one square enough as
    // it is stays put, or each press would nudge a large one again. Only
    // its straight sides are still tidied.
    let rounds = if square_score(&simple, closed) < SQUARE_EPSILON { 0 } else { 1000 };
    for _ in 0..rounds {
        let m: Vec<[f64; 2]> = (0..simple.len()).map(|i| motion(&simple, &idx, i, &mut corner)).collect();
        for (p, d) in simple.iter_mut().zip(&m) {
            *p = [p[0] + d[0], p[1] + d[1]];
        }
        let s = square_score(&simple, closed);
        if s < score {
            best = simple.clone();
            score = s;
        }
        if score < SQUARE_EPSILON {
            break;
        }
    }
    for (k, &i) in idx.iter().enumerate() {
        if best[k] != pts[i] {
            plan.moves.push((i, best[k]));
        }
    }
    let mut outline = best.clone();
    if closed {
        if let Some(&f) = best.first() {
            outline.push(f);
        }
    }
    for i in straights {
        if repeated[i] {
            continue;
        }
        if let Some(p) = project_on(pts[i], &outline) {
            plan.straights.push((i, p));
        }
    }
    plan
}

/// A way (or one corner of it) as Square sees it.
struct SquareShape {
    way: Id,
    nodes: Vec<Id>,
    closed: bool,
    pts: Vec<[f64; 2]>,
    repeated: Vec<bool>,
    /// The points Square may delete from a straight side or a spike.
    drops: Vec<bool>,
    /// No corner is left to square, only straight sides to tidy.
    square: bool,
}

/// A way's nodes for Square: consecutive repeats dropped, and a closed
/// way's last node left off. With `vertex`, only that corner and its
/// neighbours (None if it is an end of an open way).
fn square_nodes(w: &Way, vertex: Option<Id>) -> Option<(Vec<Id>, bool)> {
    let mut nodes = w.nodes.clone();
    nodes.dedup();
    let closed = nodes.len() > 2 && nodes.first() == nodes.last();
    if closed {
        nodes.pop();
    }
    let Some(v) = vertex else { return Some((nodes, closed)) };
    let n = nodes.len();
    let (first, last) = if closed { (0, n) } else { (1, n.saturating_sub(1)) };
    // An open triple, even on a closed way: only the selected corner moves,
    // never its neighbours.
    (first..last).find(|&i| nodes[i] == v).map(|i| (vec![nodes[(i + n - 1) % n], nodes[i], nodes[(i + 1) % n]], false))
}

/// Which of `nodes` appear more than once (a self-intersection).
fn repeated_nodes(nodes: &[Id]) -> Vec<bool> {
    let mut count: HashMap<Id, usize> = HashMap::new();
    for n in nodes {
        *count.entry(*n).or_default() += 1;
    }
    nodes.iter().map(|n| count[n] > 1).collect()
}

/// Ways joined end to end: (way, reversed) in order, and the nodes they make.
pub type JoinSequence = (Vec<(Id, bool)>, Vec<Id>);

/// The order and direction iD joins ways in (osmJoinWays): sequences of
/// (way, reversed) and the node list each makes. `ways` are (id, nodes).
pub fn join_sequences(ways: &[(Id, Vec<Id>)]) -> Vec<JoinSequence> {
    let mut todo: Vec<&(Id, Vec<Id>)> = ways.iter().filter(|(_, n)| !n.is_empty()).collect();
    let mut out = Vec::new();
    while !todo.is_empty() {
        let first = todo.remove(0);
        let mut seq = vec![(first.0, false)];
        let mut nodes = first.1.clone();
        loop {
            let (start, end) = (nodes[0], *nodes.last().unwrap());
            let mut found = None;
            for (i, (id, n)) in todo.iter().enumerate() {
                let (a, z) = (n[0], *n.last().unwrap());
                found = if a == end {
                    Some((i, *id, false, true, n[1..].to_vec()))
                } else if z == end {
                    Some((i, *id, true, true, n[..n.len() - 1].iter().rev().copied().collect()))
                } else if z == start {
                    Some((i, *id, false, false, n[..n.len() - 1].to_vec()))
                } else if a == start {
                    Some((i, *id, true, false, n[1..].iter().rev().copied().collect()))
                } else {
                    None
                };
                if found.is_some() {
                    break;
                }
            }
            let Some((i, id, rev, at_end, add)) = found else { break };
            if at_end {
                seq.push((id, rev));
                nodes.extend(add);
            } else {
                seq.insert(0, (id, rev));
                nodes.splice(0..0, add);
            }
            todo.remove(i);
        }
        out.push((seq, nodes));
    }
    out
}

/// Entity changes as `Store::commit` takes them.
type Changes = Vec<(ERef, Option<Entity>)>;

/// iD's utilCompareIDs: an existing feature is older than a new one; of
/// two existing ones the lower id, of two new ones the one nearer zero.
fn older(a: Id, b: Id) -> bool {
    match (a > 0, b > 0) {
        (true, true) => a < b,
        (false, false) => a > b,
        (true, false) => true,
        (false, true) => false,
    }
}

fn oldest(ids: &[Id]) -> Option<Id> {
    ids.iter().copied().reduce(|a, b| if older(b, a) { b } else { a })
}

/// Counts iD adds up when ways are joined, and shares out when one is split.
pub(crate) const SUMMABLE_TAGS: [&str; 4] = ["step_count", "parking:both:capacity", "parking:left:capacity", "parking:right:capacity"];

fn summable(k: &str, a: &Tags, b: &Tags) -> bool {
    SUMMABLE_TAGS.contains(&k)
        && a.get(k).and_then(|v| v.parse::<f64>().ok()).is_some_and(f64::is_finite)
        && b.get(k).and_then(|v| v.parse::<f64>().ok()).is_some_and(f64::is_finite)
}

fn sum_value(a: &str, b: &str) -> String {
    let s = a.parse::<f64>().unwrap_or(0.0) + b.parse::<f64>().unwrap_or(0.0);
    format!("{s}")
}

/// iD's mergeTags: a key only one side has is added; differing values are
/// joined as "a;b" (each value once).
pub fn merge_tags(into: &Tags, from: &Tags) -> Tags {
    let mut out = into.clone();
    for (k, v2) in from {
        match into.get(k) {
            None => {
                out.insert(k.clone(), v2.clone());
            }
            Some(v1) if v1 != v2 => {
                let mut vals: Vec<&str> = v1.split(';').map(str::trim).collect();
                for v in v2.split(';').map(str::trim) {
                    if !vals.contains(&v) {
                        vals.push(v);
                    }
                }
                out.insert(k.clone(), vals.join(";").chars().take(255).collect());
            }
            _ => {}
        }
    }
    out
}

/// A way's tags as Reverse leaves them (see `Store::reverse_way`).
fn reversed_way_tags(tags: &Tags) -> Tags {
    let implicit = !tags.contains_key("oneway")
        && (tags.get("highway").is_some_and(|h| h == "motorway")
            || tags.get("junction").is_some_and(|j| j == "roundabout" || j == "circular"));
    let mut t = reverse_tags(tags);
    if implicit {
        t.insert("oneway".into(), "-1".into());
    }
    t
}

/// iD's osmWay.isSided: a line whose sides differ (a cliff, coastline, kerb...).
fn is_sided(tags: &Tags) -> bool {
    if tags.get("two_sided").is_some_and(|v| v == "yes") {
        return false;
    }
    tags.iter().any(|(k, v)| {
        let k = k.split_once(':').filter(|(p, _)| matches!(*p, "disused" | "abandoned" | "demolished" | "was" | "construction" | "proposed")).map_or(k.as_str(), |(_, k)| k);
        matches!(
            (k, v.as_str()),
            ("natural", "cliff" | "coastline" | "earth_bank")
                | ("barrier", "retaining_wall" | "kerb" | "guard_rail" | "city_wall")
                | ("man_made", "embankment" | "quay")
                | ("waterway", "weir")
        )
    })
}

fn is_restriction(rel: &Relation) -> bool {
    let t = rel.tags.get("type").map(String::as_str).unwrap_or("");
    t == "restriction" || t.starts_with("restriction:") || t == "connectivity"
}

/// iD's geoLineIntersection, for the "paths would cross" check.
fn segment_cross(p: [f64; 2], p2: [f64; 2], q: [f64; 2], q2: [f64; 2]) -> Option<[f64; 2]> {
    let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
    let (r, s) = (sub(p2, p), sub(q2, q));
    let un = cross(sub(q, p), r);
    let den = cross(r, s);
    if un == 0.0 || den == 0.0 {
        return None;
    }
    let u = un / den;
    let t = cross(sub(q, p), s) / den;
    ((0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u)).then(|| [p[0] + t * r[0], p[1] + t * r[1]])
}

/// iD's relation.replaceMember: `old` becomes `new`, without a second
/// membership with the same role.
fn replace_member(rel: &Relation, old: ERef, new: ERef) -> Relation {
    let mut r = rel.clone();
    r.members.clear();
    for m in &rel.members {
        if !(m.kind == old.kind && m.id == old.id) {
            r.members.push(m.clone());
        } else if !rel.members.iter().any(|x| x.kind == new.kind && x.id == new.id && x.role == m.role) {
            r.members.push(Member { kind: new.kind, id: new.id, role: m.role.clone() });
        }
    }
    r
}

/// A planned Join: the way that stays, its nodes, and the ways to reverse first.
struct JoinPlan {
    survivor: Id,
    order: Vec<(Id, bool)>,
    nodes: Vec<Id>,
}

impl Store {
    fn point_of(&self, id: Id) -> Option<[f64; 2]> {
        self.cur.nodes.get(&id).map(|n| project(n.lon, n.lat))
    }

    /// Whether a way is a line (not an area) to iD.
    fn is_line(&self, wid: Id) -> bool {
        self.cur.ways.get(&wid).is_some_and(|w| !w.is_closed() || !crate::style::is_area(&w.tags))
    }

    // ------------------------------------------------------------ square

    /// Why `wid` (or its corner at `vertex`) can't be squared, if it can't.
    /// Asked in every frame while the way is selected, so the answer is kept
    /// until the map changes.
    pub fn square_blocked(&self, wid: Id, vertex: Option<Id>) -> Option<SquareBlock> {
        let key = (self.revision, wid, vertex);
        // A plain value, so it is whole whatever happened to another holder.
        let mut seen = self.square_seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((asked, block)) = *seen {
            if asked == key {
                return block;
            }
        }
        let block = self.square_shape(wid, vertex).and_then(|s| self.square_plan(&s)).err();
        *seen = Some((key, block));
        block
    }

    /// What Square would work on, unless the shape rules it out.
    fn square_shape(&self, wid: Id, vertex: Option<Id>) -> Result<SquareShape, SquareBlock> {
        let w = self.cur.ways.get(&wid).ok_or(SquareBlock::NotSquarish)?;
        if w.nodes.iter().any(|n| !self.cur.nodes.contains_key(n)) {
            return Err(SquareBlock::NotDownloaded);
        }
        let (nodes, closed) = square_nodes(w, vertex).ok_or(SquareBlock::EndVertex)?;
        let pts: Vec<[f64; 2]> = nodes.iter().filter_map(|n| self.point_of(*n)).collect();
        let square = match can_square(&pts, closed, vertex.is_some()) {
            None => return Err(SquareBlock::NotSquarish),
            score => score == Some(0),
        };
        let repeated = repeated_nodes(&nodes);
        // Three points or fewer lose none.
        let drops: Vec<bool> = nodes.iter().zip(&repeated).map(|(&id, &twice)| nodes.len() > 3 && !twice && self.square_drops(id)).collect();
        // A finely drawn curve or a thin sliver counts as straight nearly
        // everywhere: dropping those nodes could leave no shape at all, and
        // moving the ones that stay would flatten it.
        if nodes.len() > 3 {
            let straights = straight_points(&pts, closed, &drops);
            let gone: HashSet<Id> = straights.iter().filter(|&&i| drops[i]).map(|&i| nodes[i]).collect();
            let left: HashSet<Id> = w.nodes.iter().copied().filter(|n| !gone.contains(n)).collect();
            if left.len() < if closed { 3 } else { 2 } || (closed && nodes.len() - straights.len() < 3) {
                return Err(SquareBlock::NotSquarish);
            }
        }
        Ok(SquareShape { way: wid, nodes, closed, pts, repeated, drops, square })
    }

    /// What Square does to `s`: the button and the press both go by it.
    fn square_plan(&self, s: &SquareShape) -> Result<SquarePlan, SquareBlock> {
        let (nodes, pts, closed) = (&s.nodes, &s.pts, s.closed);
        let dot = |i: usize| normalized_dot(pts[(i + 2) % 3], pts[(i + 1) % 3], pts[i]);
        // With a right angle already, no other corner of a triple is near one.
        let right = || (if closed { 0..3 } else { 1..2 }).any(|i| dot(i).abs() < SQUARE_EPSILON);
        if s.square || (nodes.len() == 3 && right()) {
            return Err(SquareBlock::SquareEnough);
        }
        let plan = square_points(pts, closed, &s.repeated, &s.drops);
        // Under a millimetre on the ground is no move.
        let lat = self.cur.nodes.get(&nodes[0]).map_or(0.0, |n| n.lat);
        let moves = |&(i, p): &(usize, [f64; 2])| len(sub(p, pts[i])) * crate::geo::ground_factor(lat) >= 0.001;
        if plan.moves.iter().any(moves) || plan.straights.iter().any(|m| s.drops[m.0] || moves(m)) {
            // Thin and tangled shapes can fold up as their corners square.
            if self.square_would_pile(s, &plan) {
                return Err(SquareBlock::NotSquarish);
            }
            return Ok(plan);
        }
        // Square on three points moves at most corners near square and (open)
        // a straight one; a sharp or blunt one counts as squarish all the same.
        if nodes.len() == 3 {
            let straight = !closed && (dot(1) + 1.0).abs() < SQUARE_EPSILON;
            return Err(if plan.moves.is_empty() && !straight { SquareBlock::NotSquarish } else { SquareBlock::SquareEnough });
        }
        // With more, it takes a corner near square or straight to be square
        // enough: a sharp one that has to stay doesn't make a shape squarish.
        let (lower, upper) = thresholds(SQUARE_THRESHOLD_DEG);
        let n = pts.len();
        let (first, last) = if closed { (0, n) } else { (1, n - 1) };
        let squarish = (first..last).any(|i| {
            let dot = normalized_dot(pts[(i + n - 1) % n], pts[(i + 1) % n], pts[i]);
            dot.abs() < lower || dot < -upper
        });
        Err(if squarish { SquareBlock::SquareEnough } else { SquareBlock::NotSquarish })
    }

    /// Whether `plan` would put two points of the way on top of each other:
    /// more than half a metre apart now, within a centimetre after.
    fn square_would_pile(&self, s: &SquareShape, plan: &SquarePlan) -> bool {
        let Some(w) = self.cur.ways.get(&s.way) else { return false };
        let factor = self.cur.nodes.get(&s.nodes[0]).map_or(1.0, |n| crate::geo::ground_factor(n.lat));
        let new: HashMap<Id, [f64; 2]> = plan.moves.iter().chain(&plan.straights).map(|&(i, p)| (s.nodes[i], p)).collect();
        let gone: HashSet<Id> = plan.straights.iter().filter(|m| s.drops[m.0]).map(|m| s.nodes[m.0]).collect();
        let ids: HashSet<Id> = w.nodes.iter().copied().filter(|n| !gone.contains(n)).collect();
        // Where each will be and was, from west to east so that only close
        // ones are compared.
        let mut at: Vec<([f64; 2], [f64; 2])> = ids.iter().filter_map(|id| self.point_of(*id).map(|was| (new.get(id).copied().unwrap_or(was), was))).collect();
        at.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
        at.iter().enumerate().any(|(i, a)| {
            at[i + 1..]
                .iter()
                .take_while(|b| (b.0[0] - a.0[0]) * factor < 0.01)
                .any(|b| len(sub(a.0, b.0)) * factor < 0.01 && len(sub(a.1, b.1)) * factor > 0.5)
        })
    }

    /// A node Square may drop from a straight side: only this way uses it
    /// and it says nothing.
    fn square_drops(&self, id: Id) -> bool {
        self.parent_ways(id).len() == 1
            && self.parent_relations(ERef::node(id)).is_empty()
            && !has_interesting_tags(&self.cur.nodes[&id].tags)
    }

    /// Squares the corners of a way, or one corner (iD's Square, Q).
    pub fn square(&mut self, wid: Id, vertex: Option<Id>) -> Result<(), String> {
        let shape = self.square_shape(wid, vertex).map_err(SquareBlock::reason)?;
        let plan = self.square_plan(&shape).map_err(SquareBlock::reason)?;
        let SquareShape { nodes, closed, drops, .. } = shape;
        let mut w = self.cur.ways.get(&wid).cloned().ok_or("no such way")?;
        w.nodes.dedup();
        let mut changes: Vec<(ERef, Option<Entity>)> = Vec::new();
        let place = |s: &Self, id: Id, p: [f64; 2]| {
            let mut n = s.cur.nodes[&id].clone();
            (n.lon, n.lat) = unproject(p);
            (ERef::node(id), Some(Entity::Node(n)))
        };
        for (i, p) in &plan.moves {
            changes.push(place(self, nodes[*i], *p));
        }
        let mut gone = HashSet::new();
        for (i, p) in &plan.straights {
            let id = nodes[*i];
            if drops[*i] {
                gone.insert(id);
                changes.push((ERef::node(id), None));
            } else {
                changes.push(place(self, id, *p));
            }
        }
        if !gone.is_empty() {
            w.nodes.retain(|n| !gone.contains(n));
            if closed && w.nodes.first() != w.nodes.last() {
                if let Some(&f) = w.nodes.first() {
                    w.nodes.push(f);
                }
            }
            // The tip of a spur may have gone from between two visits.
            w.nodes.dedup();
        }
        // As iD: a squared feature is no longer "nonsquare".
        w.tags.remove("nonsquare");
        // The way first, so deleted nodes are no longer in it.
        changes.insert(0, (ERef::way(wid), Some(Entity::Way(w))));
        self.commit(if vertex.is_some() { "Square a corner" } else { "Square" }, changes);
        Ok(())
    }

    // -------------------------------------------------------------- join

    fn join_plan(&self, ids: &[Id]) -> Result<JoinPlan, String> {
        let not_eligible = || "These features can't be merged.".to_string();
        if ids.len() < 2 || ids.iter().any(|id| !self.is_line(*id)) {
            return Err(not_eligible());
        }
        let mut ways: Vec<&Way> = ids.iter().filter_map(|id| self.cur.ways.get(id)).collect();
        // A one-node way (real, if rare, in OSM data) has no ends to join.
        if ways.iter().any(|w| w.nodes.len() < 2) {
            return Err(not_eligible());
        }
        if ways.iter().any(|w| w.nodes.iter().any(|n| !self.cur.nodes.contains_key(n))) {
            return Err("These features can't be merged because not all of them have loaded.".into());
        }
        // Sided ways first, so they set the direction (iD #6033).
        ways.sort_by_key(|w| !is_sided(&w.tags));
        let input: Vec<(Id, Vec<Id>)> = ways.iter().map(|w| (w.id, w.nodes.clone())).collect();
        let seqs = join_sequences(&input);
        if seqs.len() != 1 || seqs[0].0.len() != ids.len() {
            return Err("These features can't be merged because their ends aren't connected.".into());
        }
        let (mut order, mut nodes) = seqs.into_iter().next().unwrap();
        // A one-sided way (a cliff, a coastline) can't be reversed: its
        // tags don't say which side it faces, its direction does. If every
        // sided way would be reversed, join the other way round instead;
        // if some would and some wouldn't, they face opposite ways.
        let sided = |id: Id| self.cur.ways.get(&id).is_some_and(|w| is_sided(&w.tags));
        let flips: Vec<bool> = order.iter().filter(|(id, _)| sided(*id)).map(|(_, rev)| *rev).collect();
        if flips.iter().any(|r| *r) {
            if flips.iter().all(|r| *r) {
                order.reverse();
                for (_, rev) in order.iter_mut() {
                    *rev = !*rev;
                }
                nodes.reverse();
            } else {
                return Err("These features can't be merged because they face opposite ways.".into());
            }
        }
        // The same relations (turn restrictions aside) for every way.
        let rels = |id: Id| {
            let mut v: Vec<Id> = self
                .parent_relations(ERef::way(id))
                .into_iter()
                .filter(|r| self.cur.relations.get(r).is_some_and(|r| !is_restriction(r)))
                .collect();
            v.sort_unstable();
            v
        };
        let first = rels(ids[0]);
        if ids[1..].iter().any(|id| rels(*id) != first) {
            return Err("These features can't be merged because they belong to conflicting relations.".into());
        }
        // And the same role in each: an inner and an outer ring of one
        // multipolygon can't become one way. A route's forward/backward
        // role is read as it will be once the way is reversed.
        let roles = |id: Id, rev: bool| -> Vec<(Id, String)> {
            let mut v: Vec<(Id, String)> = first
                .iter()
                .flat_map(|rid| {
                    self.cur.relations[rid].members.iter().filter(|m| m.kind == Kind::Way && m.id == id).map(|m| {
                        let role = match (rev, m.role.as_str()) {
                            (true, "forward" | "forwards") => "backward".to_string(),
                            (true, "backward" | "backwards") => "forward".to_string(),
                            (_, r) => r.to_string(),
                        };
                        (*rid, role)
                    })
                })
                .collect();
            v.sort();
            v
        };
        let first_roles = roles(order[0].0, order[0].1);
        if order[1..].iter().any(|(id, rev)| roles(*id, *rev) != first_roles) {
            return Err("These features can't be merged because they have different roles in a relation.".into());
        }
        // A route lists its ways in the order they're travelled: the joined
        // ways must sit next to each other there, once each, or the route
        // would lose what lay between them (a detour, say).
        let joined_ids: HashSet<Id> = ids.iter().copied().collect();
        for rid in &first {
            let rel = &self.cur.relations[rid];
            if !rel.tags.get("type").is_some_and(|t| t == "route" || t == "superroute") {
                continue;
            }
            let at: Vec<usize> = rel.members.iter().enumerate().filter(|(_, m)| m.kind == Kind::Way && joined_ids.contains(&m.id)).map(|(i, _)| i).collect();
            if at.len() != ids.len() || at.windows(2).any(|w| w[1] != w[0] + 1) {
                return Err("These features can't be merged because they aren't next to each other in a route.".into());
            }
        }
        // The joined line mustn't cross itself, except at its own nodes.
        let at_nodes: Vec<[f64; 2]> = nodes.iter().filter_map(|n| self.point_of(*n)).collect();
        let path = |id: Id| -> Vec<[f64; 2]> { self.cur.ways[&id].nodes.iter().filter_map(|n| self.point_of(*n)).collect() };
        for i in 0..ids.len() {
            for j in i + 1..ids.len() {
                let (a, b) = (path(ids[i]), path(ids[j]));
                for s in a.windows(2) {
                    for t in b.windows(2) {
                        if let Some(x) = segment_cross(s[0], s[1], t[0], t[1]) {
                            if !at_nodes.iter().any(|p| len(sub(*p, x)) < 1e-3) {
                                return Err("These features can't be merged because the resulting path would intersect itself.".into());
                            }
                        }
                    }
                }
            }
        }
        // A turn restriction through a node that would end up mid-way, one
        // that two of the ways belong to (from and via, say, which would
        // become one way), or one using a way as its via (joining changes
        // where the via way ends).
        let inner: HashSet<Id> = nodes[1..nodes.len() - 1].iter().copied().collect();
        let joined: HashSet<Id> = order.iter().map(|(id, _)| *id).collect();
        for (id, _) in &order {
            for rid in self.parent_relations(ERef::way(*id)) {
                let Some(rel) = self.cur.relations.get(&rid) else { continue };
                // A via node, or a via way's end (where the from and to
                // ways meet it), that would end up mid-way.
                let through_node = rel.members.iter().any(|m| match m.kind {
                    Kind::Node => inner.contains(&m.id),
                    Kind::Way if m.role == "via" => self
                        .cur
                        .ways
                        .get(&m.id)
                        .is_some_and(|v| [v.nodes.first(), v.nodes.last()].into_iter().flatten().any(|n| inner.contains(n))),
                    _ => false,
                });
                let ways_in: HashSet<Id> = rel.members.iter().filter(|m| m.kind == Kind::Way && joined.contains(&m.id)).map(|m| m.id).collect();
                let as_via = rel.members.iter().any(|m| m.kind == Kind::Way && m.id == *id && m.role == "via");
                if is_restriction(rel) && (through_node || ways_in.len() > 1 || as_via) {
                    let what = if rel.tags.get("type").is_some_and(|t| t == "connectivity") { "Lane Connectivity" } else { "Turn Restriction" };
                    return Err(format!("These features can't be merged because it would damage a \u{201c}{what}\u{201d} relation."));
                }
            }
        }
        // Tags, as each way will be once reversed: a different value of an
        // interesting tag is a conflict.
        let mut tags = Tags::new();
        for (id, rev) in &order {
            let t = &self.cur.ways[id].tags;
            let t = if *rev { reversed_way_tags(t) } else { t.clone() };
            for (k, v) in &t {
                match tags.get(k) {
                    None => {
                        tags.insert(k.clone(), v.clone());
                    }
                    Some(_) if summable(k, &tags, &t) => {
                        let s = sum_value(&tags[k], v);
                        tags.insert(k.clone(), s);
                    }
                    Some(old) if is_interesting_key(k) && old != v => {
                        return Err(format!(
                            "These features can't be merged because some of their tags have conflicting values ({k}={old} and {k}={v})."
                        ));
                    }
                    _ => {}
                }
            }
        }
        if nodes.len() > MAX_WAY_NODES {
            return Err("These features can't be merged because the resulting path would have too many points.".into());
        }
        let survivor = oldest(ids).unwrap();
        Ok(JoinPlan { survivor, order, nodes })
    }

    /// Why these ways can't be joined, if they can't (iD's wording).
    pub fn join_blocked(&self, ids: &[Id]) -> Option<String> {
        self.join_plan(ids).err()
    }

    /// Joins lines that meet end to end into one (iD's Merge of lines).
    /// The oldest way stays; the others are reversed as needed, their tags
    /// merged into it, their relation memberships moved to it, and deleted.
    /// One undo step. Returns the way that stays.
    pub fn join(&mut self, ids: &[Id]) -> Result<Id, String> {
        let plan = self.join_plan(ids)?;
        let steps = self.undo.len();
        // reverse_way flips direction tags on each way's nodes, so a node
        // shared by two reversed ways (a stop sign where they meet) would
        // be flipped back again: count the flips, and give every such node
        // one net flip, as the joined way is reversed there only once.
        let mut flips: HashMap<Id, usize> = HashMap::new();
        for (id, rev) in &plan.order {
            if *rev {
                let mut seen = HashSet::new();
                for n in self.cur.ways[id].nodes.iter().filter(|n| seen.insert(**n)) {
                    *flips.entry(*n).or_default() += 1;
                }
                self.reverse_way(*id);
            }
        }
        let mut refix: Vec<Id> = flips.into_iter().filter(|(_, c)| *c >= 2 && c % 2 == 0).map(|(n, _)| n).collect();
        refix.sort_unstable();
        let refix: Vec<(ERef, Option<Entity>)> = refix
            .into_iter()
            .filter_map(|id| {
                let n = self.cur.nodes.get(&id)?;
                let t = reverse_tags(&n.tags);
                (t != n.tags).then(|| {
                    let mut n = n.clone();
                    n.tags = t;
                    (ERef::node(id), Some(Entity::Node(n)))
                })
            })
            .collect();
        if !refix.is_empty() {
            self.commit("Merge", refix);
        }
        let mut survivor = self.cur.ways[&plan.survivor].clone();
        survivor.nodes = plan.nodes.clone();
        let mut changes: Vec<(ERef, Option<Entity>)> = Vec::new();
        let mut rels: HashMap<Id, Relation> = HashMap::new();
        for (id, _) in &plan.order {
            if *id == plan.survivor {
                continue;
            }
            let w = self.cur.ways[id].clone();
            for rid in self.parent_relations(ERef::way(*id)) {
                let rel = rels.get(&rid).cloned().unwrap_or_else(|| self.cur.relations[&rid].clone());
                rels.insert(rid, replace_member(&rel, ERef::way(*id), ERef::way(plan.survivor)));
            }
            let mut tags = merge_tags(&survivor.tags, &w.tags);
            for k in w.tags.keys() {
                if summable(k, &w.tags, &survivor.tags) {
                    tags.insert(k.clone(), sum_value(&w.tags[k], &survivor.tags[k]));
                }
            }
            survivor.tags = tags;
            changes.push((ERef::way(*id), None));
        }
        changes.insert(0, (ERef::way(plan.survivor), Some(Entity::Way(survivor))));
        let mut rels: Vec<Relation> = rels.into_values().collect();
        rels.sort_by_key(|r| r.id);
        changes.extend(rels.into_iter().map(|r| (ERef::relation(r.id), Some(Entity::Relation(r)))));
        self.commit("Merge", changes);
        while self.undo.len() > steps + 1 {
            self.merge_last_two("Merge");
        }
        if let Some(step) = self.undo.last_mut() {
            step.joined.extend(plan.order.iter().filter(|(id, _)| *id != plan.survivor).map(|(id, _)| (*id, plan.survivor)));
        }
        Ok(plan.survivor)
    }

    // ------------------------------------------------- point into a way

    /// Why these points can't be merged into the way, if they can't.
    pub fn merge_points_blocked(&self, points: &[Id], way: Id) -> Option<String> {
        let ok = !points.is_empty()
            && self.cur.ways.contains_key(&way)
            && points.iter().all(|p| self.cur.nodes.contains_key(p) && self.parent_ways(*p).is_empty());
        (!ok).then(|| "These features can't be merged.".into())
    }

    /// Merges standalone points into a line or area (iD's actionMerge): the
    /// way takes their tags and relation memberships, and the points go.
    /// A point already on the server keeps its id by taking the place of
    /// one of the way's plain nodes, as iD does. One undo step.
    pub fn merge_points(&mut self, points: &[Id], way: Id) -> Result<(), String> {
        if let Some(why) = self.merge_points_blocked(points, way) {
            return Err(why);
        }
        let mut target = self.cur.ways[&way].clone();
        let mut changes: Vec<(ERef, Option<Entity>)> = Vec::new();
        let mut rels: HashMap<Id, Relation> = HashMap::new();
        let mut used: HashSet<Id> = HashSet::new();
        for &pid in points {
            let point = self.cur.nodes[&pid].clone();
            target.tags = merge_tags(&target.tags, &point.tags);
            for rid in self.parent_relations(ERef::node(pid)) {
                let rel = rels.get(&rid).cloned().unwrap_or_else(|| self.cur.relations[&rid].clone());
                rels.insert(rid, replace_member(&rel, ERef::node(pid), ERef::way(way)));
            }
            let mut remove = pid;
            if pid > 0 {
                let mut seen = HashSet::new();
                let kids: Vec<Node> =
                    target.nodes.iter().filter(|n| seen.insert(**n)).filter_map(|n| self.cur.nodes.get(n).cloned()).collect();
                let free = |n: &Node| {
                    n.id != pid && !used.contains(&n.id) && self.parent_ways(n.id).len() <= 1 && self.parent_relations(ERef::node(n.id)).is_empty()
                };
                let pick = kids.iter().find(|n| free(n) && n.id < 0).or_else(|| {
                    if !has_interesting_tags(&point.tags) {
                        return None;
                    }
                    kids.iter()
                        .find(|n| free(n) && !has_interesting_tags(&n.tags))
                        .or_else(|| kids.iter().find(|n| free(n) && older(pid, n.id)))
                });
                if let Some(n) = pick {
                    let moved = Node { tags: n.tags.clone(), lon: n.lon, lat: n.lat, ..point.clone() };
                    for x in target.nodes.iter_mut().filter(|x| **x == n.id) {
                        *x = pid;
                    }
                    used.insert(pid);
                    changes.push((ERef::node(pid), Some(Entity::Node(moved))));
                    remove = n.id;
                }
            }
            changes.push((ERef::node(remove), None));
        }
        // As iD: area=yes goes once the tags make it an area anyway.
        if target.tags.get("area").is_some_and(|v| v == "yes") {
            let mut t = target.tags.clone();
            t.remove("area");
            if crate::style::is_area(&t) {
                target.tags = t;
            }
        }
        changes.insert(0, (ERef::way(way), Some(Entity::Way(target))));
        let mut rels: Vec<Relation> = rels.into_values().collect();
        rels.sort_by_key(|r| r.id);
        changes.extend(rels.into_iter().map(|r| (ERef::relation(r.id), Some(Entity::Relation(r)))));
        self.commit("Merge", changes);
        Ok(())
    }

    // ----------------------------------------------------- node into node

    /// Works out connecting `nodes` into one (iD's actionConnect): the
    /// surviving node and every change. The survivor is the oldest node
    /// with interesting tags that is already on the server, else the oldest
    /// of all (a node in a restriction relation always stays, and two such
    /// nodes are refused); it ends at the place of the last node listed.
    fn connect_plan(&self, nodes: &[Id]) -> Result<(Id, Changes), String> {
        let cant = || "These features can't be connected.".to_string();
        let mut ids: Vec<Id> = Vec::new();
        for &n in nodes {
            if !ids.contains(&n) {
                ids.push(n);
            }
        }
        if ids.len() < 2 || ids.iter().any(|n| !self.cur.nodes.contains_key(n)) {
            return Err(cant());
        }
        // A node in a turn restriction or lane connectivity has to stay, so
        // it is the survivor; two of them can't be told apart, so those are
        // refused.
        let restricted: Vec<Id> = ids
            .iter()
            .copied()
            .filter(|n| self.parent_relations(ERef::node(*n)).into_iter().filter_map(|r| self.cur.relations.get(&r)).any(is_restriction))
            .collect();
        if restricted.len() > 1 {
            return Err("These features can't be connected because they would alter the relation.".into());
        }
        let interesting: Vec<Id> = ids.iter().copied().filter(|n| *n > 0 && has_interesting_tags(&self.cur.nodes[n].tags)).collect();
        let survivor = match restricted.first() {
            Some(&r) => r,
            None => oldest(if interesting.is_empty() { &ids } else { &interesting }).unwrap(),
        };
        let last = &self.cur.nodes[nodes.last().unwrap()];
        let (lon, lat) = (last.lon, last.lat);
        let gone: Vec<Id> = ids.iter().copied().filter(|n| *n != survivor).collect();
        let mut node = self.cur.nodes[&survivor].clone();
        (node.lon, node.lat) = (lon, lat);
        for g in &gone {
            node.tags = merge_tags(&node.tags, &self.cur.nodes[g].tags);
        }
        let mut way_ids: Vec<Id> = gone.iter().flat_map(|g| self.parent_ways(*g).to_vec()).collect();
        way_ids.sort_unstable();
        way_ids.dedup();
        let mut changes: Vec<(ERef, Option<Entity>)> = vec![(ERef::node(survivor), Some(Entity::Node(node)))];
        for wid in way_ids {
            let mut w = self.cur.ways[&wid].clone();
            let closed = w.is_closed();
            for n in w.nodes.iter_mut().filter(|n| gone.contains(n)) {
                *n = survivor;
            }
            w.nodes.dedup();
            let distinct: HashSet<_> = w.nodes.iter().collect();
            if distinct.len() < 2 || (closed && distinct.len() < 3) {
                return Err("These features can't be connected because they would collapse a line or area.".into());
            }
            changes.push((ERef::way(wid), Some(Entity::Way(w))));
        }
        let mut rels: HashMap<Id, Relation> = HashMap::new();
        for g in &gone {
            for rid in self.parent_relations(ERef::node(*g)) {
                let rel = rels.get(&rid).cloned().unwrap_or_else(|| self.cur.relations[&rid].clone());
                rels.insert(rid, replace_member(&rel, ERef::node(*g), ERef::node(survivor)));
            }
        }
        let mut rels: Vec<Relation> = rels.into_values().collect();
        rels.sort_by_key(|r| r.id);
        changes.extend(rels.into_iter().map(|r| (ERef::relation(r.id), Some(Entity::Relation(r)))));
        changes.extend(gone.iter().map(|g| (ERef::node(*g), None)));
        Ok((survivor, changes))
    }

    /// Why these nodes can't be connected, if they can't (iD's wording).
    pub fn connect_blocked(&self, nodes: &[Id]) -> Option<String> {
        self.connect_plan(nodes).err()
    }

    /// Connects nodes into one (iD's actionConnect): the survivor (see
    /// `connect_plan`) takes the others' tags, ways and relation
    /// memberships and sits where the last node listed was, so dropping a
    /// dragged node on another is `connect(&[dragged, target])`. One undo
    /// step. Returns the node that stays.
    pub fn connect(&mut self, nodes: &[Id]) -> Result<Id, String> {
        let (survivor, changes) = self.connect_plan(nodes)?;
        self.commit("Connect", changes);
        Ok(survivor)
    }

    // ----------------------------------------------------------- extract

    /// Pulls a tagged vertex out of its ways (iD's Extract): the node, with
    /// its tags, id and relation memberships, becomes a standalone point
    /// `offset_m` metres to the side of the way, and a new plain node takes
    /// its place in the ways. One undo step. Returns the point's id.
    /// Why a vertex can't be extracted: it is part of a turn restriction or
    /// lane connectivity, which needs it to stay on the roads.
    pub fn extract_blocked(&self, id: Id) -> Option<String> {
        self.parent_relations(ERef::node(id)).into_iter().filter_map(|r| self.cur.relations.get(&r)).find(|r| is_restriction(r)).map(|rel| {
            let what = if rel.tags.get("type").is_some_and(|t| t == "connectivity") { "Lane Connectivity" } else { "Turn Restriction" };
            format!("This can't be extracted because it is part of a \u{201c}{what}\u{201d} relation.")
        })
    }

    pub fn extract_vertex(&mut self, id: Id, offset_m: f64) -> Result<Id, String> {
        let node = self.cur.nodes.get(&id).cloned().ok_or("no such node")?;
        let parents: Vec<Id> = self.parent_ways(id).to_vec();
        if parents.is_empty() || !has_interesting_tags(&node.tags) {
            return Err("Only a tagged vertex can be extracted.".into());
        }
        if let Some(why) = self.extract_blocked(id) {
            return Err(why);
        }
        let at = project(node.lon, node.lat);
        // Beside the first way: at right angles to it at this node.
        let w = &self.cur.ways[&parents[0]];
        let i = w.nodes.iter().position(|n| *n == id).unwrap_or(0);
        let prev = if i > 0 { w.nodes.get(i - 1) } else { None }.and_then(|n| self.point_of(*n));
        let next = w.nodes.get(i + 1).and_then(|n| self.point_of(*n));
        let dir = match (prev, next) {
            (Some(a), Some(b)) => sub(b, a),
            (Some(a), None) => sub(at, a),
            (None, Some(b)) => sub(b, at),
            _ => [1.0, 0.0],
        };
        let d = normalize(dir);
        let side = if d == [0.0, 0.0] { [1.0, 0.0] } else { [d[1], -d[0]] };
        let new_id = self.new_id();
        let plain = Node { id: new_id, version: 0, lon: node.lon, lat: node.lat, tags: Tags::new() };
        let mut changes = vec![(ERef::node(new_id), Some(Entity::Node(plain)))];
        for wid in parents {
            let mut w = self.cur.ways[&wid].clone();
            for n in w.nodes.iter_mut().filter(|n| **n == id) {
                *n = new_id;
            }
            changes.push((ERef::way(wid), Some(Entity::Way(w))));
        }
        let mut point = node;
        (point.lon, point.lat) = unproject([at[0] + side[0] * offset_m, at[1] + side[1] * offset_m]);
        changes.push((ERef::node(id), Some(Entity::Node(point))));
        self.commit("Extract", changes);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A store from (id, x metres, y metres) nodes and (id, nodes, tags) ways.
    type TestWay<'a> = (Id, &'a [Id], &'a [(&'a str, &'a str)]);

    fn store(nodes: &[(Id, f64, f64)], ways: &[TestWay]) -> Store {
        let mut g = Graph::default();
        for &(id, x, y) in nodes {
            let (lon, lat) = unproject([x, y]);
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        for (id, n, t) in ways {
            g.put(Entity::Way(Way { id: *id, version: 1, nodes: n.to_vec(), tags: tags(t) }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn at(s: &Store, id: Id) -> [f64; 2] {
        let n = &s.cur.nodes[&id];
        project(n.lon, n.lat)
    }

    fn angle_deg(s: &Store, a: Id, o: Id, b: Id) -> f64 {
        normalized_dot(at(s, a), at(s, b), at(s, o)).clamp(-1.0, 1.0).acos().to_degrees()
    }

    #[test]
    fn square_makes_a_skewed_building_square() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.5), (3, 10.3, 10.0), (4, -0.4, 9.6)],
            &[(10, &[1, 2, 3, 4, 1], &[("building", "yes"), ("nonsquare", "yes")])],
        );
        assert_eq!(s.square_blocked(10, None), None);
        s.square(10, None).unwrap();
        for (a, o, b) in [(4, 1, 2), (1, 2, 3), (2, 3, 4), (3, 4, 1)] {
            assert!((angle_deg(&s, a, o, b) - 90.0).abs() < 0.5, "corner {o}: {}", angle_deg(&s, a, o, b));
        }
        assert!(!s.cur.ways[&10].tags.contains_key("nonsquare"));
        assert_eq!(s.square_blocked(10, None), Some(SquareBlock::SquareEnough));
        assert_eq!(s.undo.len(), 1);
        s.undo();
        assert!(len(sub(at(&s, 2), [10.0, 0.5])) < 1e-6);
        assert!(s.cur.ways[&10].tags.contains_key("nonsquare"));
    }

    #[test]
    fn square_drops_plain_nodes_on_straight_sides() {
        // A plain node halfway along a side goes; a tagged one stays on the line.
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 5.0, 0.2), (3, 10.0, 0.5), (4, 10.3, 10.0), (5, 5.0, 9.9), (6, -0.4, 9.6)],
            &[(10, &[1, 2, 3, 4, 5, 6, 1], &[("building", "yes")])],
        );
        let mut n5 = s.cur.nodes[&5].clone();
        n5.tags = tags(&[("entrance", "yes")]);
        s.commit("tag", vec![(ERef::node(5), Some(Entity::Node(n5)))]);
        s.square(10, None).unwrap();
        assert!(!s.cur.nodes.contains_key(&2));
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 3, 4, 5, 6, 1]);
        let (a, b, p) = (at(&s, 4), at(&s, 6), at(&s, 5));
        let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        assert!(cross.abs() / len(sub(b, a)) < 0.01, "entrance off the side by {}", cross.abs() / len(sub(b, a)));
    }

    #[test]
    fn square_closed_way_corner_moves_only_that_corner() {
        // A quadrilateral whose corner at 2 is about 85 degrees, beside a
        // very short side (2-3): only node 2 may move.
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 100.0, 8.7), (3, 100.0, 9.7), (4, 0.0, 30.0)],
            &[(10, &[1, 2, 3, 4, 1], &[("building", "yes")])],
        );
        let before: Vec<[f64; 2]> = [1, 3, 4].iter().map(|n| at(&s, *n)).collect();
        let moved = at(&s, 2);
        s.square(10, Some(2)).unwrap();
        let after: Vec<[f64; 2]> = [1, 3, 4].iter().map(|n| at(&s, *n)).collect();
        for (b, a) in before.iter().zip(&after) {
            assert!(len(sub(*a, *b)) < 1e-6, "a neighbour moved");
        }
        assert!(len(sub(at(&s, 2), moved)) > 1e-3, "the corner itself moved");
    }

    #[test]
    fn square_refuses_shapes_that_are_not_squarish() {
        // An equilateral-ish triangle: 60° corners.
        let s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 5.0, 8.66)], &[(10, &[1, 2, 3, 1], &[("building", "yes")])]);
        assert_eq!(s.square_blocked(10, None), Some(SquareBlock::NotSquarish));
        // An open line's end can't be squared as a corner.
        let s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 10.5, 10.0)], &[(10, &[1, 2, 3], &[("highway", "service")])]);
        assert_eq!(s.square_blocked(10, Some(1)), Some(SquareBlock::EndVertex));
        assert_eq!(s.square_blocked(10, Some(2)), None);
    }

    #[test]
    fn square_one_corner_moves_only_that_node() {
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 10.5, 10.0)], &[(10, &[1, 2, 3], &[("highway", "service")])]);
        let (p1, p3) = (at(&s, 1), at(&s, 3));
        s.square(10, Some(2)).unwrap();
        assert!((angle_deg(&s, 1, 2, 3) - 90.0).abs() < 0.5);
        assert_eq!(at(&s, 1), p1);
        assert_eq!(at(&s, 3), p3);
    }

    #[test]
    fn join_order_and_reversal() {
        // 10: 1→2, 11: 3→2 (points the other way), 12: 4→1.
        let seqs = join_sequences(&[(10, vec![1, 2]), (11, vec![3, 2]), (12, vec![4, 1])]);
        assert_eq!(seqs.len(), 1);
        assert_eq!(seqs[0].0, vec![(12, false), (10, false), (11, true)]);
        assert_eq!(seqs[0].1, vec![4, 1, 2, 3]);
        // Not touching: two sequences.
        assert_eq!(join_sequences(&[(10, vec![1, 2]), (11, vec![3, 4])]).len(), 2);
    }

    #[test]
    fn join_keeps_the_oldest_way_and_reverses_tags() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)],
            &[
                (20, &[1, 2], &[("highway", "residential"), ("oneway", "yes"), ("name", "A")]),
                (15, &[3, 2], &[("highway", "residential"), ("oneway", "-1"), ("surface", "asphalt")]),
            ],
        );
        let mut rel = Relation { id: 50, version: 1, members: vec![], tags: tags(&[("type", "route")]) };
        rel.members.push(Member { kind: Kind::Way, id: 20, role: String::new() });
        rel.members.push(Member { kind: Kind::Way, id: 15, role: String::new() });
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        let steps = s.undo.len();
        assert_eq!(s.join_blocked(&[20, 15]), None);
        assert_eq!(s.join(&[20, 15]).unwrap(), 15);
        assert_eq!(s.undo.len(), steps + 1);
        let w = &s.cur.ways[&15];
        assert!(!s.cur.ways.contains_key(&20));
        assert_eq!(w.nodes, vec![1, 2, 3]);
        assert_eq!(w.tags.get("oneway").map(String::as_str), Some("yes"));
        assert_eq!(w.tags.get("name").map(String::as_str), Some("A"));
        assert_eq!(w.tags.get("surface").map(String::as_str), Some("asphalt"));
        let members: Vec<Id> = s.cur.relations[&50].members.iter().map(|m| m.id).collect();
        assert_eq!(members, vec![15]);
        s.undo();
        assert!(s.cur.ways.contains_key(&20));
        assert_eq!(s.cur.ways[&15].nodes, vec![3, 2]);
    }

    #[test]
    fn join_refuses_conflicting_tags_and_gaps() {
        let s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 5.0), (5, 40.0, 5.0)],
            &[
                (10, &[1, 2], &[("highway", "residential"), ("name", "A")]),
                (11, &[2, 3], &[("highway", "residential"), ("name", "B"), ("source", "x")]),
                (12, &[2, 3], &[("highway", "residential"), ("source", "y")]),
                (13, &[4, 5], &[("highway", "residential")]),
                // One way 1→2, the other also pointing at 2: opposite directions.
                (14, &[3, 2], &[("highway", "residential"), ("oneway", "yes")]),
                (15, &[1, 2], &[("highway", "residential"), ("oneway", "yes")]),
            ],
        );
        let why = s.join_blocked(&[10, 11]).unwrap();
        assert!(why.contains("conflicting values") && why.contains("name"), "{why}");
        // source isn't interesting: no conflict.
        assert_eq!(s.join_blocked(&[10, 12]), None);
        assert!(s.join_blocked(&[10, 13]).unwrap().contains("ends aren't connected"));
        assert!(s.join_blocked(&[15, 14]).unwrap().contains("oneway"));
        assert!(s.join_blocked(&[10]).unwrap().contains("can't be merged"));
    }

    #[test]
    fn join_refuses_a_turn_restriction_through_the_join() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 10.0, 10.0)],
            &[(10, &[1, 2], &[("highway", "residential")]), (11, &[2, 3], &[("highway", "residential")]), (12, &[2, 4], &[("highway", "residential")])],
        );
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 10, role: "from".into() },
                Member { kind: Kind::Node, id: 2, role: "via".into() },
                Member { kind: Kind::Way, id: 12, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_left_turn")]),
        };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        assert!(s.join_blocked(&[10, 11]).unwrap().contains("Turn Restriction"));
    }

    #[test]
    fn join_refuses_ways_of_a_via_way_restriction() {
        let road = &[("highway", "residential")][..];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 0.0), (5, 40.0, 0.0)],
            &[(10, &[1, 2], road), (11, &[2, 3], road), (12, &[3, 4], road), (13, &[4, 5], road)],
        );
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 10, role: "from".into() },
                Member { kind: Kind::Way, id: 11, role: "via".into() },
                Member { kind: Kind::Way, id: 12, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_u_turn")]),
        };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        // From and via would become one way.
        assert!(s.join_blocked(&[10, 11]).unwrap().contains("Turn Restriction"));
        // The to way may grow, but not one of two members, nor the via way.
        assert!(s.join_blocked(&[12, 13]).is_none());
    }

    #[test]
    fn join_flips_a_shared_stop_sign_once() {
        let road = &[("highway", "residential")][..];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 0.0)],
            &[(10, &[1, 2], road), (11, &[3, 2], road), (12, &[4, 3], road)],
        );
        let mut n = s.cur.nodes[&3].clone();
        n.tags = tags(&[("highway", "stop"), ("direction", "forward")]);
        s.commit("tag", vec![(ERef::node(3), Some(Entity::Node(n)))]);
        let kept = s.join(&[10, 11, 12]).unwrap();
        assert_eq!(s.cur.ways[&kept].nodes, vec![1, 2, 3, 4]);
        assert_eq!(s.cur.nodes[&3].tags["direction"], "backward");
    }

    #[test]
    fn join_refuses_different_roles_in_one_relation() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)],
            &[(10, &[1, 2], &[]), (11, &[2, 3], &[])],
        );
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![Member { kind: Kind::Way, id: 10, role: "outer".into() }, Member { kind: Kind::Way, id: 11, role: "inner".into() }],
            tags: tags(&[("type", "multipolygon"), ("building", "yes")]),
        };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        assert!(s.join_blocked(&[10, 11]).unwrap().contains("different roles"));
    }

    #[test]
    fn join_refuses_moving_a_via_ways_end_mid_way() {
        let road = &[("highway", "residential")][..];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 0.0), (5, 10.0, -10.0)],
            &[(10, &[1, 2], road), (11, &[2, 3], road), (12, &[3, 4], road), (13, &[2, 5], road)],
        );
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 10, role: "from".into() },
                Member { kind: Kind::Way, id: 11, role: "via".into() },
                Member { kind: Kind::Way, id: 12, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_u_turn")]),
        };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        // From way 10 joined with 13 at node 2, where the via way starts.
        assert!(s.join_blocked(&[10, 13]).unwrap().contains("Turn Restriction"));
    }

    #[test]
    fn join_refuses_ways_apart_in_a_route() {
        let road = &[("highway", "residential")][..];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 10.0, 10.0)],
            &[(10, &[1, 2], road), (11, &[2, 4, 2], road), (12, &[2, 3], road)],
        );
        let way = |id| Member { kind: Kind::Way, id, role: String::new() };
        let rel = Relation { id: 50, version: 1, members: vec![way(10), way(11), way(12)], tags: tags(&[("type", "route"), ("route", "bus")]) };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        assert!(s.join_blocked(&[10, 12]).unwrap().contains("next to each other"));
        // Side by side, they may join.
        let rel = Relation { id: 50, version: 2, members: vec![way(10), way(12), way(11)], tags: tags(&[("type", "route"), ("route", "bus")]) };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        assert!(s.join_blocked(&[10, 12]).is_none());
    }

    #[test]
    fn join_keeps_one_sided_ways_facing_their_way() {
        let cliff = &[("natural", "cliff")][..];
        // Opposite ways: refused.
        let s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)], &[(10, &[1, 2], cliff), (11, &[3, 2], cliff)]);
        assert!(s.join_blocked(&[10, 11]).unwrap().contains("opposite ways"));
        // The same way, whichever is listed first: joined unreversed.
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)], &[(10, &[2, 3], cliff), (11, &[1, 2], cliff)]);
        let kept = s.join(&[10, 11]).unwrap();
        assert_eq!(s.cur.ways[&kept].nodes, vec![1, 2, 3]);
    }

    #[test]
    fn square_straightens_a_nearly_straight_corner() {
        let plan = square_points(&[[0.0, 0.0], [10.0, 0.5], [20.0, 0.0]], false, &[false; 3], &[false; 3]);
        assert_eq!(plan.moves.len(), 1);
        let (i, p) = plan.moves[0];
        assert_eq!(i, 1);
        assert!(p[1].abs() < 1e-9 && (p[0] - 10.0).abs() < 1e-9, "{p:?}");
    }

    #[test]
    fn merge_tags_joins_differing_values() {
        let a = tags(&[("shop", "bakery"), ("name", "A")]);
        let b = tags(&[("shop", "cafe;bakery"), ("opening_hours", "24/7")]);
        let m = merge_tags(&a, &b);
        assert_eq!(m["shop"], "bakery;cafe");
        assert_eq!(m["name"], "A");
        assert_eq!(m["opening_hours"], "24/7");
    }

    #[test]
    fn merge_point_into_area_moves_tags_and_keeps_the_old_id() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 10.0, 10.0), (4, 0.0, 10.0), (7, 5.0, 5.0)],
            &[(10, &[1, 2, 3, 4, 1], &[("building", "yes")])],
        );
        let mut p = s.cur.nodes[&7].clone();
        p.tags = tags(&[("shop", "bakery"), ("name", "Crumbs")]);
        s.commit("tag", vec![(ERef::node(7), Some(Entity::Node(p)))]);
        let p2 = s.add_node(1.0, 1.0, tags(&[("amenity", "cafe")]));
        assert!(s.merge_points_blocked(&[1], 10).is_some(), "a vertex isn't a point");
        s.merge_points(&[7, p2], 10).unwrap();
        let w = &s.cur.ways[&10];
        assert_eq!(w.tags["shop"], "bakery");
        assert_eq!(w.tags["amenity"], "cafe");
        assert!(!s.cur.nodes.contains_key(&p2));
        // Point 7 is on the server, so it keeps its id by taking the place
        // of one of the way's plain nodes, as iD does.
        assert!(s.cur.nodes.contains_key(&7));
        assert!(w.nodes.contains(&7));
        assert!(s.cur.nodes[&7].tags.is_empty());
        assert_eq!(w.nodes.len(), 5);
    }

    #[test]
    fn extract_leaves_a_plain_vertex_and_a_point_beside_it() {
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)], &[(10, &[1, 2, 3], &[("highway", "residential")])]);
        let mut n = s.cur.nodes[&2].clone();
        n.tags = tags(&[("highway", "crossing")]);
        s.commit("tag", vec![(ERef::node(2), Some(Entity::Node(n)))]);
        let id = s.extract_vertex(2, 3.0).unwrap();
        assert_eq!(id, 2);
        assert!(s.parent_ways(2).is_empty());
        let w = &s.cur.ways[&10];
        assert_eq!(w.nodes.len(), 3);
        let v = w.nodes[1];
        assert!(v < 0 && s.cur.nodes[&v].tags.is_empty());
        assert_eq!(s.cur.nodes[&2].tags["highway"], "crossing");
        let d = len(sub(at(&s, 2), at(&s, v)));
        assert!((d - 3.0).abs() < 0.01, "{d}");
        assert!(s.extract_vertex(1, 3.0).is_err(), "untagged");
    }

    #[test]
    fn extract_refuses_a_turn_restriction_via_node() {
        let road = &[("highway", "residential")][..];
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 10.0, 10.0)], &[(10, &[1, 2, 3], road), (12, &[2, 4], road)]);
        let mut n = s.cur.nodes[&2].clone();
        n.tags = tags(&[("highway", "traffic_signals")]);
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 10, role: "from".into() },
                Member { kind: Kind::Node, id: 2, role: "via".into() },
                Member { kind: Kind::Way, id: 12, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_left_turn")]),
        };
        s.commit("tag", vec![(ERef::node(2), Some(Entity::Node(n))), (ERef::relation(50), Some(Entity::Relation(rel)))]);
        assert!(s.extract_blocked(2).unwrap().contains("Turn Restriction"));
        assert!(s.extract_vertex(2, 3.0).is_err());
        assert_eq!(s.parent_ways(2).len(), 2, "left on the roads");
    }

    #[test]
    fn interesting_keys_skip_bookkeeping_tags() {
        for k in ["source", "created_by", "attribution", "odbl", "source:name", "tiger:cfcc"] {
            assert!(!is_interesting_key(k), "{k}");
        }
        for k in ["highway", "name", "sources", "tiger", "source_ref"] {
            assert!(is_interesting_key(k), "{k}");
        }
        assert!(!has_interesting_tags(&tags(&[("source", "survey"), ("tiger:county", "x")])));
        assert!(has_interesting_tags(&tags(&[("source", "survey"), ("name", "x")])));
        assert!(!has_interesting_tags(&Tags::new()));
    }

    #[test]
    fn can_square_scores_corners() {
        let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        assert_eq!(can_square(&sq, true, false), Some(0), "already square");
        let skew = [[0.0, 0.0], [10.0, 0.5], [10.3, 10.0], [-0.4, 9.6]];
        assert_eq!(can_square(&skew, true, false), Some(1));
        let tri = [[0.0, 0.0], [10.0, 0.0], [5.0, 8.66]];
        assert_eq!(can_square(&tri, true, false), None, "60 degree corners are not squarish");
        // An open line only looks at its inner corners.
        let line = [[0.0, 0.0], [10.0, 0.0], [10.5, 10.0]];
        assert_eq!(can_square(&line, false, false), Some(1));
        assert_eq!(can_square(&line[..2], false, false), None);
    }

    #[test]
    fn can_square_treats_straight_corners_as_squarable_only_when_allowed() {
        let straight = [[0.0, 0.0], [5.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        assert_eq!(can_square(&straight, true, true), Some(0));
        assert_eq!(can_square(&straight, true, false), Some(1), "a straight corner is not squarish unless allowed");
        let line = [[0.0, 0.0], [5.0, 0.0], [10.0, 0.0]];
        assert_eq!(can_square(&line, false, true), Some(0));
        assert_eq!(can_square(&line, false, false), Some(1), "a straight inner corner is not squarish unless allowed");
    }

    #[test]
    fn merge_tags_keeps_equal_values_and_caps_length() {
        let a = tags(&[("name", "A"), ("ref", "1")]);
        let b = tags(&[("name", "A"), ("ref", "2"), ("lanes", "2")]);
        assert_eq!(merge_tags(&a, &b), tags(&[("name", "A"), ("ref", "1;2"), ("lanes", "2")]));
        // A value already in the list is not added twice.
        assert_eq!(merge_tags(&tags(&[("ref", "1;2")]), &tags(&[("ref", "2")]))["ref"], "1;2");
        let long = "x".repeat(200);
        let m = merge_tags(&tags(&[("k", long.as_str())]), &tags(&[("k", long.replace('x', "y").as_str())]));
        assert_eq!(m["k"].chars().count(), 255);
    }

    #[test]
    fn join_undo_restores_both_ways_and_tags() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)],
            &[(10, &[1, 2], &[("highway", "service")]), (11, &[2, 3], &[("highway", "service"), ("name", "Lane")])],
        );
        let before = (s.cur.ways.clone(), s.cur.nodes.clone());
        let kept = s.join(&[10, 11]).unwrap();
        assert_eq!(kept, 10);
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 2, 3]);
        assert_eq!(s.cur.ways[&10].tags["name"], "Lane");
        assert!(!s.cur.ways.contains_key(&11));
        assert_eq!(s.undo.len(), 1);
        s.undo();
        assert_eq!((s.cur.ways.clone(), s.cur.nodes.clone()), before);
        assert!(!s.has_changes());
    }

    #[test]
    fn connect_makes_two_ways_share_one_node_at_the_last_place() {
        let road = &[("highway", "residential")][..];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 5.0), (4, 30.0, 5.0)],
            &[(10, &[1, 2], road), (11, &[3, 4], road)],
        );
        let (p2, p3) = (at(&s, 2), at(&s, 3));
        assert_eq!(s.connect_blocked(&[2, 3]), None);
        let kept = s.connect(&[2, 3]).unwrap();
        assert_eq!(kept, 2, "the older existing node stays");
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 2]);
        assert_eq!(s.cur.ways[&11].nodes, vec![2, 4]);
        assert!(!s.cur.nodes.contains_key(&3));
        let p = at(&s, 2);
        assert!((p[0] - p3[0]).abs() < 1e-6 && (p[1] - p3[1]).abs() < 1e-6);
        assert!((p[0] - p2[0]).abs() > 1.0);
        assert_eq!(s.undo.len(), 1);
        assert_eq!(s.undo[0].label, "Connect");
    }

    #[test]
    fn connect_prefers_an_existing_node_and_merges_tags() {
        let road = &[("highway", "residential")][..];
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 0.0)], &[(10, &[1, 2], road), (11, &[3, 4], road)]);
        // A new node dropped on an existing one: the existing id stays.
        let new = s.new_id();
        let n = Node { id: new, version: 0, lon: s.cur.nodes[&2].lon, lat: s.cur.nodes[&2].lat + 0.0001, tags: tags(&[("crossing", "zebra")]) };
        s.commit("new", vec![(ERef::node(new), Some(Entity::Node(n)))]);
        s.commit("tag", vec![(ERef::node(3), Some(Entity::Node(Node { tags: tags(&[("crossing", "marked")]), ..s.cur.nodes[&3].clone() })))]);
        let kept = s.connect(&[new, 3]).unwrap();
        assert_eq!(kept, 3);
        assert_eq!(s.cur.nodes[&3].tags["crossing"], "marked;zebra");
        // Two existing nodes: the lower id stays, whatever the order.
        let kept = s.connect(&[4, 1]).unwrap();
        assert_eq!(kept, 1);
    }

    #[test]
    fn connect_refuses_a_collapsed_way_and_a_restriction() {
        let road = &[("highway", "residential")][..];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 10.0, 10.0)],
            &[(10, &[1, 2], road), (11, &[2, 3], road), (12, &[2, 4], road)],
        );
        assert!(s.connect_blocked(&[1, 2]).unwrap().contains("collapse"));
        assert!(s.connect(&[1, 2]).is_err());
        assert!(s.connect_blocked(&[1]).is_some());
        assert!(s.connect_blocked(&[1, 99]).is_some());
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 10, role: "from".into() },
                Member { kind: Kind::Node, id: 2, role: "via".into() },
                Member { kind: Kind::Way, id: 12, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_left_turn")]),
        };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        // A restricted node survives even when it is the newer one.
        let v = |id| Node { id, version: 1, lon: 0.001, lat: 0.001 * id as f64, tags: Tags::new() };
        s.commit(
            "more",
            vec![
                (ERef::node(7), Some(Entity::Node(v(7)))),
                (ERef::node(8), Some(Entity::Node(v(8)))),
                (ERef::way(14), Some(Entity::Way(Way { id: 14, version: 1, nodes: vec![7, 8], tags: tags(&[("highway", "residential")]) }))),
                (
                    ERef::relation(51),
                    Some(Entity::Relation(Relation {
                        id: 51,
                        version: 1,
                        members: vec![Member { kind: Kind::Node, id: 7, role: "via".into() }],
                        tags: tags(&[("type", "restriction")]),
                    })),
                ),
            ],
        );
        assert_eq!(s.connect_blocked(&[7, 3]), None);
        assert_eq!(s.connect_blocked(&[3, 7]), None);
        assert_eq!(s.connect(&[7, 3]).unwrap(), 7);
        assert_eq!(s.cur.ways[&11].nodes, vec![2, 7]);
        // Two restricted nodes are refused.
        assert!(s.connect_blocked(&[2, 7]).unwrap().contains("relation"));
        assert!(s.connect_blocked(&[4, 8]).is_none());
    }

    #[test]
    fn connect_moves_relation_membership_and_undoes_in_one_step() {
        let road = &[("highway", "residential")][..];
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 0.0)], &[(10, &[1, 2], road), (11, &[3, 4], road)]);
        let rel = Relation {
            id: 50,
            version: 1,
            members: vec![Member { kind: Kind::Node, id: 3, role: "stop".into() }],
            tags: tags(&[("type", "route"), ("route", "bus")]),
        };
        s.commit("rel", vec![(ERef::relation(50), Some(Entity::Relation(rel)))]);
        let before = (s.cur.ways.clone(), s.cur.nodes.clone(), s.cur.relations.clone());
        let steps = s.undo.len();
        assert_eq!(s.connect(&[3, 2]).unwrap(), 2);
        assert_eq!(s.cur.relations[&50].members.len(), 1);
        assert_eq!(s.cur.relations[&50].members[0].id, 2);
        assert_eq!(s.undo.len(), steps + 1);
        s.undo();
        assert_eq!((s.cur.ways.clone(), s.cur.nodes.clone(), s.cur.relations.clone()), before);
    }

    #[test]
    fn add_node_to_way_uses_the_existing_node() {
        let road = &[("highway", "residential")][..];
        let mut s = store(&[(1, 0.0, 0.0), (2, 20.0, 0.0), (3, 10.0, 5.0), (4, 10.0, 15.0)], &[(10, &[1, 2], road), (11, &[3, 4], road)]);
        let (lon, lat) = unproject([10.0, 0.0]);
        assert!(!s.add_node_to_way(10, 5, 3, lon, lat), "stale index");
        assert!(!s.add_node_to_way(10, 0, 1, lon, lat), "already in the way");
        assert!(s.add_node_to_way(10, 0, 3, lon, lat));
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 3, 2]);
        assert_eq!(s.cur.ways[&11].nodes, vec![3, 4]);
        assert_eq!(s.undo.len(), 1);
        s.undo();
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 2]);
    }

    #[test]
    fn extract_vertex_undo_restores_the_way() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)],
            &[(10, &[1, 2, 3], &[("highway", "service")])],
        );
        let mut n2 = s.cur.nodes[&2].clone();
        n2.tags = tags(&[("amenity", "bench")]);
        s.commit("tag", vec![(ERef::node(2), Some(Entity::Node(n2.clone())))]);
        let before = (s.cur.ways.clone(), s.cur.nodes.clone());
        assert_eq!(s.extract_vertex(2, 3.0).unwrap(), 2);
        assert_eq!(s.cur.nodes[&2].tags, n2.tags, "the tagged node becomes the point");
        let v = s.cur.ways[&10].nodes[1];
        assert!(v < 0 && s.cur.nodes[&v].tags.is_empty(), "the way gets a plain new vertex");
        assert_eq!(s.cur.ways[&10].nodes, vec![1, v, 3]);
        assert!(s.parent_ways(2).is_empty());
        s.undo();
        assert_eq!(s.parent_ways(2), &[10]);
        assert_eq!((s.cur.ways.clone(), s.cur.nodes.clone()), before);
    }

    #[test]
    fn square_blocked_reports_missing_data_and_unknown_ways() {
        let s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0)], &[(10, &[1, 2, 3, 1], &[("building", "yes")])]);
        assert_eq!(s.square_blocked(10, None), Some(SquareBlock::NotDownloaded));
        assert_eq!(s.square_blocked(99, None), Some(SquareBlock::NotSquarish));
        assert_eq!(SquareBlock::NotDownloaded.reason(), SquareBlock::NotDownloaded.reason());
    }
}

#[cfg(test)]
mod ops_tests {
    use super::*;

    fn store(points: &[(f64, f64)], way: &[usize]) -> (Store, Id, Vec<Id>) {
        let mut s = Store::new();
        let ids: Vec<Id> = points.iter().map(|&(x, y)| s.add_node(x * 1e-5, y * 1e-5, Tags::new())).collect();
        let w = s.start_way(ids[way[0]], ids[way[1]]);
        for &i in &way[2..] {
            s.append_to_way(w, ids[i]);
        }
        (s, w, ids)
    }

    #[test]
    fn square_refuses_to_collapse_a_finely_drawn_curve() {
        // A flat side and a half circle in 16 steps.
        let points: Vec<(f64, f64)> = (0..=16).map(|i| (std::f64::consts::PI * i as f64 / 16.0).sin_cos()).map(|(y, x)| (100.0 * x, 100.0 * y)).collect();
        let mut way: Vec<usize> = (0..points.len()).collect();
        way.push(0);
        let (mut s, w, _) = store(&points, &way);
        let before = s.cur.ways[&w].nodes.clone();
        assert_eq!(s.square_blocked(w, None), Some(SquareBlock::NotSquarish));
        assert!(s.square(w, None).is_err());
        assert_eq!(s.cur.ways[&w].nodes, before);
    }

    #[test]
    fn square_leaves_no_repeat_where_a_spur_was() {
        // Out along a road, on to a tip nearly in line, and back.
        let (mut s, w, ids) = store(&[(0.0, 0.0), (100.0, 0.0), (102.0, 100.0)], &[0, 1, 2, 1]);
        s.square(w, None).unwrap();
        assert_eq!(s.cur.ways[&w].nodes, [ids[0], ids[1]]);
        assert!(!s.cur.nodes.contains_key(&ids[2]));
    }
}

#[cfg(test)]
mod square_triangle_tests {
    use super::*;

    #[test]
    fn a_triangle_with_no_corner_to_square_says_so() {
        // Its corners are about 16, 156 and 8 degrees: none near a right angle.
        let mut g = Graph::default();
        for (id, lon, lat) in [(2, -2.4496737, 52.6801002), (3, -2.4496796, 52.6802176), (4, -2.4498208, 52.6804020)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 2, version: 1, nodes: vec![2, 4, 3, 2], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        assert_eq!(s.square_blocked(2, None), Some(SquareBlock::NotSquarish));
        assert!(s.square(2, None).is_err());
        assert!(s.undo.is_empty());
    }
}

#[cfg(test)]
mod square_spike_tests {
    use super::*;
    #[test]
    fn a_sharp_corner_is_not_put_on_its_neighbour() {
        let mut g = Graph::default();
        for (i, (x, y)) in [(0.0, -20.0), (0.0, 0.0), (30.0, 0.0), (10.0, 2.0), (10.0, 30.0)].into_iter().enumerate() {
            let (lon, lat) = unproject([-272700.0 + x, 6930000.0 + y]);
            g.put(Entity::Node(Node { id: i as Id + 1, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 9, version: 1, nodes: vec![1, 2, 3, 4, 5], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let _ = s.square(9, Some(3));
        let gap = len(sub(s.point_of(3).unwrap(), s.point_of(4).unwrap()));
        assert!(gap > 1.0, "nodes 3 and 4 are {gap} m apart");
    }
}

#[cfg(test)]
mod square_again_tests {
    use super::*;
    #[test]
    fn a_line_just_straightened_has_nothing_left_to_square() {
        let mut g = Graph::default();
        for (i, (x, y)) in [(0.0, 0.0), (11.3, 1.7), (23.9, 2.1)].into_iter().enumerate() {
            let (lon, lat) = unproject([-272700.0 + x, 6930000.0 + y]);
            g.put(Entity::Node(Node { id: i as Id + 1, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 9, version: 1, nodes: vec![1, 2, 3], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.square(9, None).unwrap();
        let before = s.point_of(2).unwrap();
        let steps = s.undo.len();
        let blocked = s.square_blocked(9, None);
        let _ = s.square(9, None);
        assert!(blocked.is_some(), "still offered; it moved the node {:e} m in {} more step", len(sub(s.point_of(2).unwrap(), before)), s.undo.len() - steps);
    }
}

#[cfg(test)]
mod square_marks_tests {
    use super::*;

    /// Way 9 over `pts` (metres), nodes 1 and up. Each of `shared` starts a road of its own too.
    fn store(pts: &[[f64; 2]], closed: bool, shared: &[Id]) -> Store {
        let mut g = Graph::default();
        let mut put = |id: Id, p: [f64; 2]| {
            let (lon, lat) = unproject([-272700.0 + p[0], 6930000.0 + p[1]]);
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        };
        let mut nodes: Vec<Id> = (1..=pts.len() as Id).collect();
        for &id in &nodes {
            put(id, pts[id as usize - 1]);
            put(100 + id, [pts[id as usize - 1][0] + 90.0, 90.0]);
        }
        if closed {
            nodes.push(1);
        }
        g.put(Entity::Way(Way { id: 9, version: 1, nodes, tags: Tags::new() }));
        for &id in shared {
            g.put(Entity::Way(Way { id: 200 + id, version: 1, nodes: vec![id, 100 + id], tags: Tags::new() }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn a_spike_where_another_road_starts_is_not_put_on_its_neighbour() {
        let mut s = store(&[[0.0, -20.0], [0.0, 0.0], [30.0, 0.0], [10.0, 2.0], [10.0, 30.0]], false, &[3]);
        let _ = s.square(9, None);
        let gap = len(sub(s.point_of(3).unwrap(), s.point_of(4).unwrap()));
        assert!(gap > 1.0, "nodes 3 and 4 were 20 m apart, now {gap}");
    }

    #[test]
    fn a_finely_drawn_circle_with_three_roads_is_greyed() {
        let ring: Vec<[f64; 2]> = (0..32).map(|i| f64::from(i) * std::f64::consts::TAU / 32.0).map(|a| [20.0 * a.cos(), 20.0 * a.sin()]).collect();
        assert!(store(&ring, true, &[1, 11]).square_blocked(9, None).is_some());
        let mut s = store(&ring, true, &[1, 11, 21]);
        let blocked = s.square_blocked(9, None);
        let done = s.square(9, None);
        assert!(blocked.is_some(), "offered, answered {done:?}, and made {} steps", s.undo.len());
    }

    #[test]
    fn a_thin_triangle_is_square_after_one_press() {
        let mut s = store(&[[0.0, 0.0], [18.224, -3.005], [19.575, 0.394]], true, &[]);
        s.square(9, None).unwrap();
        let before: Vec<_> = (1..4).map(|n| s.point_of(n).unwrap()).collect();
        let again = s.square(9, None);
        let moved = (1..4).map(|n| len(sub(s.point_of(n).unwrap(), before[n as usize - 1]))).fold(0.0, f64::max);
        assert!(moved < 0.01, "the second press ({again:?}) moved a corner {moved} m");
    }

    #[test]
    fn a_building_with_a_point_on_a_side_is_square_after_one_press() {
        let mut s = store(&[[0.0, 0.0], [6.0, 0.1], [12.0, 0.3], [12.4, 9.0], [0.2, 9.3]], true, &[2]);
        s.square(9, None).unwrap();
        let blocked = s.square_blocked(9, None);
        let _ = s.square(9, None);
        assert!(blocked.is_some() && s.undo.len() == 1, "still offered: {} steps", s.undo.len());
    }

    #[test]
    fn a_sharp_tip_that_stays_is_not_squarish_on_its_own() {
        let s = store(&[[0.0, 0.0], [20.0, 0.0], [2.0, 2.0], [12.0, 19.0]], false, &[2]);
        assert_eq!(s.square_blocked(9, None), Some(SquareBlock::NotSquarish));
    }

    #[test]
    fn a_square_corner_beside_a_sharp_tip_is_square_enough() {
        let s = store(&[[0.0, 10.0], [0.0, 0.0], [20.0, 0.0], [2.0, 2.0]], false, &[3]);
        assert_eq!(s.square_blocked(9, None), Some(SquareBlock::SquareEnough));
    }

    #[test]
    fn squaring_that_would_fold_two_points_together_is_refused() {
        // A sharp point on a building's side, whose tip has a road of its
        // own: squaring would close its 1.9 m foot.
        let pts = [[0.152, 0.109], [6.792, 9.111], [18.263, 1.841], [7.93, 10.654], [14.57, 19.656], [10.869, 22.201], [5.615, 15.163], [1.851, 18.05], [-7.568, 5.557]];
        let mut s = store(&pts, true, &[1, 3, 5]);
        assert_eq!(s.square_blocked(9, None), Some(SquareBlock::NotSquarish));
        assert!(s.square(9, None).is_err());
        assert!(s.undo.is_empty());
    }
}

#[cfg(test)]
mod square_large_tests {
    use super::*;

    /// Way 9, closed, over `pts` (metres on the ground at latitude `lat`),
    /// nodes 1 and up. Node 2 is an entrance and a path starts at node 3.
    fn building(pts: &[[f64; 2]], lat: f64) -> Store {
        let f = crate::geo::ground_factor(lat);
        let y0 = project(0.0, lat)[1];
        let mut g = Graph::default();
        let mut put = |id: Id, p: [f64; 2], tags: Tags| {
            let (lon, lat) = unproject([-272700.0 + p[0] / f, y0 + p[1] / f]);
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags }));
        };
        for (i, p) in pts.iter().enumerate() {
            let tags = if i == 1 { [("entrance".to_string(), "main".to_string())].into_iter().collect() } else { Tags::new() };
            put(i as Id + 1, *p, tags);
        }
        put(100, [-20.0, -20.0], Tags::new());
        let mut nodes: Vec<Id> = (1..=pts.len() as Id).collect();
        nodes.push(1);
        g.put(Entity::Way(Way { id: 9, version: 1, nodes, tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![3, 100], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn a_large_building_with_points_on_a_side_is_square_after_one_press() {
        for lat in [0.0, 30.0, 52.7, 70.0] {
            for width in [12.0, 40.0, 80.0, 100.0, 200.0, 400.0, 1000.0] {
                let k = width / 100.0;
                let mut s = building(&[[0.0, 0.0], [33.0 * k, 0.2 * k], [66.0 * k, 0.5 * k], [100.0 * k, 0.8 * k], [100.9 * k, 60.0 * k], [0.4 * k, 60.5 * k]], lat);
                s.square(9, None).unwrap();
                assert_eq!(s.square_blocked(9, None), Some(SquareBlock::SquareEnough), "{width} m at {lat}");
            }
        }
    }

    /// Corners within the limit for square already: only the point off its
    /// side moves.
    #[test]
    fn tidying_a_side_leaves_square_corners_where_they_are() {
        let mut s = building(&[[0.0, 0.0], [500.0, 1.0], [1000.0, 0.0], [1000.02, 600.0], [0.0, 600.0]], 52.7);
        let corners: Vec<_> = [1, 3, 4, 5].iter().map(|&n| s.point_of(n).unwrap()).collect();
        s.square(9, None).unwrap();
        for (n, was) in [1, 3, 4, 5].into_iter().zip(corners) {
            assert!(len(sub(s.point_of(n).unwrap(), was)) < 1e-6, "corner {n} moved");
        }
        assert_eq!(s.square_blocked(9, None), Some(SquareBlock::SquareEnough));
    }
}
