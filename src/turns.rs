//! Turn restrictions at a junction node, as in iD's restriction editor.
//!
//! A junction's "legs" are the road ends that meet at it. A rule is a
//! `type=restriction` relation with a "from" way, the junction as its "via"
//! node and a "to" way. Clicking a turn cycles it: allowed → no_* →
//! only_* → allowed. A way that runs on through the junction is split there
//! first, because a rule's ways must start or end at the via node.
//!
//! A rule may also go through one or more short "via" ways (e.g. the gap
//! between the two halves of a dual carriageway). [`far_legs`] finds the
//! road ends reached that way and [`cycle_via`] cycles those turns.

use std::collections::BTreeMap;
use crate::geo::{ground_factor, project};
use crate::osm::model::*;
use crate::osm::store::Store;

/// iD's osmRoutableHighwayTagValues: roads that turn rules apply to.
pub const ROUTABLE: &[&str] = &[
    "motorway",
    "trunk",
    "primary",
    "secondary",
    "tertiary",
    "residential",
    "motorway_link",
    "trunk_link",
    "primary_link",
    "secondary_link",
    "tertiary_link",
    "unclassified",
    "road",
    "service",
    "track",
    "living_street",
    "bus_guideway",
    "busway",
];

pub fn routable(tags: &Tags) -> bool {
    tags.get("highway").is_some_and(|h| ROUTABLE.contains(&h.as_str())) && tags.get("area").is_none_or(|a| a != "yes")
}

/// 1: traffic only in node order, -1: only against it, 0: both ways.
pub fn oneway_dir(tags: &Tags) -> i8 {
    match tags.get("oneway").map(String::as_str) {
        Some("yes" | "1" | "true") => 1,
        Some("-1" | "reverse") => -1,
        Some(_) => 0,
        None => {
            let ring = tags.get("junction").is_some_and(|j| j == "roundabout" || j == "circular");
            let motorway = tags.get("highway").is_some_and(|h| h == "motorway");
            i8::from(ring || motorway)
        }
    }
}

/// One road end at the junction.
#[derive(Clone, Debug)]
pub struct Leg {
    pub way: Id,
    /// The next node along the way: identifies the leg across a split.
    pub neighbour: Id,
    /// Points from the junction outwards, in ground metres east/north of it.
    pub points: Vec<[f64; 2]>,
    /// Traffic may drive along the leg into the junction.
    pub can_enter: bool,
    /// Traffic may drive out of the junction along the leg.
    pub can_exit: bool,
    pub oneway: bool,
    /// The way carries on past the junction, so a rule needs a split first.
    pub through: bool,
    /// A closed way (e.g. a roundabout ring) that cannot be split here.
    pub closed_through: bool,
    pub name: String,
}

/// The road ends at `node`, each traced out to `reach` metres.
pub fn legs(store: &Store, node: Id, reach: f64) -> Vec<Leg> {
    let Some(n) = store.cur.nodes.get(&node) else { return Vec::new() };
    let origin = project(n.lon, n.lat);
    let gf = ground_factor(n.lat);
    let pos = |id: Id| {
        store.cur.nodes.get(&id).map(|m| {
            let p = project(m.lon, m.lat);
            [(p[0] - origin[0]) * gf, (p[1] - origin[1]) * gf]
        })
    };
    let mut out = Vec::new();
    let mut ways: Vec<Id> = store.parent_ways(node).to_vec();
    ways.sort_unstable();
    ways.dedup();
    for wid in ways {
        let Some(w) = store.cur.ways.get(&wid) else { continue };
        if !routable(&w.tags) || w.nodes.len() < 2 {
            continue;
        }
        let closed = w.is_closed();
        let len = w.nodes.len();
        // A closed way's last node repeats its first; count it once.
        let span = if closed { len - 1 } else { len };
        let dir = oneway_dir(&w.tags);
        for i in (0..span).filter(|&i| w.nodes[i] == node) {
            for step in [-1i64, 1] {
                let mut pts = vec![[0.0, 0.0]];
                let mut dist = 0.0;
                let mut neighbour = None;
                // Walk out along the way. If it ends before `reach` at a node
                // where the road just carries on into one other way, keep
                // going (as iD does), so a way only a few
                // metres long still draws as a road you can see and click.
                let (mut cur, mut cur_closed, mut cur_len, mut cur_span) = (w, closed, len, span);
                let mut j = i as i64;
                // The direction along the selected way, for its one-way
                // rule; `step` changes as the walk carries on into others.
                let first_step = step;
                let mut step = step;
                let mut visited = vec![wid];
                'walk: loop {
                    let mut ended = false;
                    for _ in 0..cur_span {
                        j += step;
                        if cur_closed {
                            j = j.rem_euclid(cur_span as i64);
                        } else if j < 0 || j >= cur_len as i64 {
                            ended = true;
                            break;
                        }
                        let id = cur.nodes[j as usize];
                        if id == node {
                            break 'walk;
                        }
                        let Some(p) = pos(id) else { break 'walk };
                        neighbour.get_or_insert(id);
                        let last = *pts.last().unwrap();
                        let d = ((p[0] - last[0]).powi(2) + (p[1] - last[1]).powi(2)).sqrt();
                        if dist + d >= reach && d > 0.0 {
                            let t = (reach - dist) / d;
                            pts.push([last[0] + (p[0] - last[0]) * t, last[1] + (p[1] - last[1]) * t]);
                            break 'walk;
                        }
                        dist += d;
                        if d > 0.0 {
                            pts.push(p);
                        }
                    }
                    // Carry on only from a road walked along: a step off
                    // the end of the selected way at the junction itself
                    // has no road to continue.
                    if !ended || neighbour.is_none() || visited.len() > 16 {
                        break;
                    }
                    let end = cur.nodes[(j - step) as usize];
                    let Some(next) = continuation(store, end, cur.id, &visited) else { break };
                    let Some(nw) = store.cur.ways.get(&next) else { break };
                    let k = nw.nodes.iter().position(|&x| x == end).unwrap_or(0);
                    step = if k == 0 { 1 } else { -1 };
                    j = k as i64;
                    visited.push(next);
                    cur = nw;
                    cur_closed = false;
                    cur_len = nw.nodes.len();
                    cur_span = cur_len;
                }
                let Some(neighbour) = neighbour else { continue };
                if pts.len() < 2 {
                    continue;
                }
                // Driving away from the junction goes with the way's order when step is +1.
                let with_order = first_step == 1;
                let can_exit = dir == 0 || (dir == 1) == with_order;
                let can_enter = dir == 0 || (dir == 1) != with_order;
                // Anywhere on the way, not just on this pass: a loop that
                // ends where it began to branch off still runs through.
                let through = w.nodes[1..len - 1].contains(&node);
                out.push(Leg {
                    way: wid,
                    neighbour,
                    points: pts,
                    can_enter,
                    can_exit,
                    oneway: dir != 0,
                    through,
                    closed_through: closed && through,
                    name: crate::validate::describe_way(w),
                });
            }
        }
    }
    // Clockwise from north, so the diagram and lists read in a steady order.
    out.sort_by(|a, b| bearing(a).total_cmp(&bearing(b)));
    out
}

/// The one way a road carries on into at `end`, the last node of `from`:
/// only when `end` joins exactly two routable ways (no side roads), and the
/// other one starts or ends there and isn't closed.
fn continuation(store: &Store, end: Id, from: Id, visited: &[Id]) -> Option<Id> {
    let mut ways: Vec<Id> = store.parent_ways(end).iter().copied().filter(|x| store.cur.ways.get(x).is_some_and(|w| routable(&w.tags))).collect();
    ways.sort_unstable();
    ways.dedup();
    if ways.len() != 2 || !ways.contains(&from) {
        return None;
    }
    let next = *ways.iter().find(|&&x| x != from)?;
    let w = store.cur.ways.get(&next)?;
    let at_end = w.nodes.first() == Some(&end) || w.nodes.last() == Some(&end);
    (at_end && !w.is_closed() && w.nodes.len() >= 2 && !visited.contains(&next)).then_some(next)
}

/// Degrees clockwise from north of the leg's first step.
pub fn bearing(l: &Leg) -> f64 {
    let (dx, dy) = (l.points[1][0] - l.points[0][0], l.points[1][1] - l.points[0][1]);
    dx.atan2(dy).to_degrees().rem_euclid(360.0)
}

/// A turn rule through `node`.
#[derive(Clone, Debug)]
pub struct Rule {
    pub id: Id,
    pub kind: String,
    pub from: Id,
    pub to: Id,
}

/// What a restriction goes through: a node, or ways in member order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Via {
    Node(Id),
    Ways(Vec<Id>),
}

/// A restriction's one "from" way, its via and its one "to" way. None if it
/// isn't a restriction or its members don't fit that shape.
pub fn members(r: &Relation) -> Option<(Id, Via, Id)> {
    if r.tags.get("type").is_none_or(|t| t != "restriction") {
        return None;
    }
    let one = |role: &str| {
        let mut it = r.members.iter().filter(|m| m.role == role);
        let m = it.next()?;
        (it.next().is_none() && m.kind == Kind::Way).then_some(m.id)
    };
    let vias: Vec<&Member> = r.members.iter().filter(|m| m.role == "via").collect();
    let via = match vias.as_slice() {
        [m] if m.kind == Kind::Node => Via::Node(m.id),
        [] => return None,
        ms if ms.iter().all(|m| m.kind == Kind::Way) => Via::Ways(ms.iter().map(|m| m.id).collect()),
        _ => return None,
    };
    Some((one("from")?, via, one("to")?))
}

/// Simple from/via-node/to restrictions whose via is `node`.
pub fn rules(store: &Store, node: Id) -> Vec<Rule> {
    let mut out: Vec<Rule> = store
        .cur
        .relations
        .values()
        .filter_map(|r| {
            let kind = r.tags.get("restriction")?.clone();
            match members(r)? {
                (from, Via::Node(n), to) if n == node => Some(Rule { id: r.id, kind, from, to }),
                _ => None,
            }
        })
        .collect();
    out.sort_by_key(|r| r.id);
    out
}

/// A restriction through one or more via ways.
#[derive(Clone, Debug)]
pub struct WayRule {
    pub id: Id,
    pub kind: String,
    pub from: Id,
    /// The via ways, as the relation lists them.
    pub via: Vec<Id>,
    pub to: Id,
}

fn ends_at(store: &Store, way: Id, node: Id) -> bool {
    store.cur.ways.get(&way).is_some_and(|w| w.nodes.first() == Some(&node) || w.nodes.last() == Some(&node))
}

/// Via-way restrictions that start at `node`: the "from" way and a via way
/// both end there.
pub fn way_rules(store: &Store, node: Id) -> Vec<WayRule> {
    let mut out: Vec<WayRule> = store
        .cur
        .relations
        .values()
        .filter_map(|r| {
            let kind = r.tags.get("restriction")?.clone();
            let (from, Via::Ways(via), to) = members(r)? else { return None };
            if !(ends_at(store, from, node) && via.iter().any(|v| ends_at(store, *v, node))) {
                return None;
            }
            // In driving order from here, whatever order the relation lists.
            let via = chain(store, node, &via).map_or(via, |(v, _)| v);
            Some(WayRule { id: r.id, kind, from, via, to })
        })
        .collect();
    out.sort_by_key(|r| r.id);
    out
}

/// `ways` in the order a driver meets them leaving `start`, each joined
/// end to end, with the node each one ends at; None if they don't chain.
fn chain(store: &Store, start: Id, ways: &[Id]) -> Option<(Vec<Id>, Vec<Id>)> {
    let mut left: Vec<Id> = ways.to_vec();
    let (mut at, mut order, mut nodes) = (start, Vec::new(), Vec::new());
    while !left.is_empty() {
        let i = left.iter().position(|w| ends_at(store, *w, at))?;
        let w = &store.cur.ways[&left.remove(i)];
        let (first, last) = (*w.nodes.first()?, *w.nodes.last()?);
        at = if first == at { last } else { first };
        order.push(w.id);
        nodes.push(at);
    }
    Some((order, nodes))
}

/// The same via ways, in any order.
pub fn same_ways(a: &[Id], b: &[Id]) -> bool {
    let (mut a, mut b) = (a.to_vec(), b.to_vec());
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turn {
    Allowed,
    /// A no_* rule (relation id).
    No(Id),
    /// An only_* rule for this turn.
    Only(Id),
    /// Blocked because an only_* rule from the same road points elsewhere.
    Implied(Id),
}

pub fn turn(rules: &[Rule], from: &Leg, to: &Leg) -> Turn {
    if let Some(r) = rules.iter().find(|r| r.from == from.way && r.to == to.way) {
        return if r.kind.starts_with("only_") { Turn::Only(r.id) } else { Turn::No(r.id) };
    }
    match rules.iter().find(|r| r.from == from.way && r.kind.starts_with("only_")) {
        Some(r) => Turn::Implied(r.id),
        None => Turn::Allowed,
    }
}

/// The turn from `from` to `to` at `node`, as [`turn`], but also blocked
/// when a via-way only_ rule from `from` leaves by another way.
pub fn junction_turn(store: &Store, node: Id, rules: &[Rule], from: &Leg, to: &Leg) -> Turn {
    match turn(rules, from, to) {
        Turn::Allowed => way_rules(store, node)
            .into_iter()
            .find(|r| r.from == from.way && r.kind.starts_with("only_") && r.via.first() != Some(&to.way))
            .map_or(Turn::Allowed, |r| Turn::Implied(r.id)),
        t => t,
    }
}

/// iD's osmInferRestriction: which no_* rule a turn at one junction is,
/// from the angle.
pub fn infer(from: &Leg, to: &Leg) -> &'static str {
    infer_at(from, to, false)
}

/// [`infer`] for a turn through via ways, where iD allows a wider U-turn.
pub fn infer_via(from: &Leg, to: &Leg) -> &'static str {
    infer_at(from, to, true)
}

fn infer_at(from: &Leg, to: &Leg, via_way: bool) -> &'static str {
    if from.way == to.way && from.neighbour == to.neighbour {
        return "no_u_turn";
    }
    // iD measures in screen space, where y points down.
    let screen = |l: &Leg| {
        let (dx, dy) = (l.points[1][0] - l.points[0][0], l.points[1][1] - l.points[0][1]);
        (-dy).atan2(dx)
    };
    let angle = (screen(from) - screen(to)).to_degrees().rem_euclid(360.0);
    let both_oneway = from.oneway && to.oneway;
    // Two one-ways: within 23° of reversing is a U-turn, or 40° when
    // the turn runs through via ways (iD's thresholds).
    let (lo, hi) = if via_way { (40.0, 319.0) } else { (23.0, 336.0) };
    if both_oneway && !(lo..=hi).contains(&angle) {
        return "no_u_turn";
    }
    if angle < 158.0 {
        "no_right_turn"
    } else if angle > 202.0 {
        "no_left_turn"
    } else {
        "no_straight_on"
    }
}

/// "no_left_turn" → "No left turn".
pub fn kind_label(kind: &str) -> String {
    let s = kind.replace('_', " ");
    let mut c = s.chars();
    c.next().map_or(s.clone(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// Whether the rule `old` can go when a new only_* rule tagged `new` covers
/// it: every vehicle `old` binds is bound by the new one (its `except`
/// covers the new one's), and neither rule is timed.
fn overridden(store: &Store, new: &Tags, old: Id) -> bool {
    let exempt = |t: &Tags| -> std::collections::BTreeSet<String> {
        t.get("except").map(|v| v.split(';').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default()
    };
    let timed = |t: &Tags| ["day_on", "day_off", "hour_on", "hour_off", "restriction:conditional"].iter().any(|k| t.contains_key(*k));
    let Some(old) = store.cur.relations.get(&old) else { return false };
    !timed(new) && !timed(&old.tags) && exempt(new).is_subset(&exempt(&old.tags))
}

const SPLIT_FIRST: &str = "Split this road here first: it carries on through this junction, so a rule on it covers more than one turn.";

/// Splits `ways` at `node` until none of them runs through it (a way can
/// pass the same node more than once), adding the new parts to `ways`.
fn split_through(store: &mut Store, node: Id, ways: &mut Vec<Id>) {
    loop {
        let inner = |w: &Way| !w.is_closed() && w.nodes.len() > 2 && w.nodes[1..w.nodes.len() - 1].contains(&node);
        let open: Vec<Id> = ways.iter().copied().filter(|w| store.cur.ways.get(w).is_some_and(inner)).collect();
        let new = if open.is_empty() { Vec::new() } else { store.split_ways_at(node, Some(&open)) };
        if new.is_empty() {
            return;
        }
        ways.extend(new);
    }
}

/// A closed way that starts and ends at `node` and takes traffic both ways:
/// its two arms there are one road, so a rule on one covers both. On a
/// one-way loop (a roundabout) only one arm can be meant.
fn two_way_loop_at(w: &Way, node: Id) -> bool {
    // A real loop: out and back along one stretch has no arms to tell apart.
    let real = || w.nodes.iter().collect::<std::collections::BTreeSet<_>>().len() >= 3;
    w.is_closed() && w.nodes.first() == Some(&node) && oneway_dir(&w.tags) == 0 && real()
}

/// The leg `l` as it is in `now`, after splits: on its own way if that
/// still has it, else on one of the `parts` split off that way. Another road
/// along the same segment is not it.
fn same_leg<'a>(now: &'a [Leg], l: &Leg, parts: &[Id], usable: impl Fn(&Leg) -> bool) -> Option<&'a Leg> {
    let on = |way: &dyn Fn(Id) -> bool| now.iter().find(|n| n.neighbour == l.neighbour && way(n.way) && usable(n));
    on(&|w| w == l.way).or_else(|| on(&|w| parts.contains(&w)))
}

/// Cuts the road of leg `l` at `node` if it is such a loop, adding the new
/// part to `parts`.
fn cut_loop(store: &mut Store, node: Id, l: &Leg, parts: &mut Vec<Id>) {
    let now = legs(store, node, 1.0);
    let Some(way) = same_leg(&now, l, parts, |_| true).map(|n| n.way) else { return };
    if store.cur.ways.get(&way).is_some_and(|w| two_way_loop_at(w, node)) {
        parts.extend(store.split_ways_at(node, Some(&[way])));
    }
}

/// A U-turn on a stretch run out and back, anywhere along the road. That is
/// no loop, and the road is left whole for it, though it runs through.
fn stub_u_turn(store: &Store, node: Id, from: &Leg, to: &Leg) -> bool {
    let back = [node, from.neighbour, node];
    from.way == to.way && from.neighbour == to.neighbour && store.cur.ways.get(&from.way).is_some_and(|w| w.nodes.windows(3).any(|n| n == back))
}

/// Moves the turn from `from` to `to` on one step (allowed → no → only →
/// allowed) as one undo step. Returns a status line.
pub fn cycle(store: &mut Store, node: Id, from: &Leg, to: &Leg) -> Result<String, String> {
    let rules = rules(store, node);
    let whole = stub_u_turn(store, node, from, to);
    let through = |l: &Leg| l.through && !whole;
    match junction_turn(store, node, &rules, from, to) {
        Turn::Implied(_) => Err("Already blocked: another turn from this road is the only one allowed. Click that turn to change it.".into()),
        // An existing rule on a road that was never split (imported data):
        // it shows on both sides, so don't change it from either.
        Turn::No(_) | Turn::Only(_) if through(from) || through(to) => Err(SPLIT_FIRST.into()),
        Turn::No(id) => {
            // A via-way only_ rule from this road that leaves by another way
            // would contradict an only turn here.
            if let Some(r) = way_rules(store, node).into_iter().find(|r| r.from == from.way && r.kind.starts_with("only_") && r.via.first() != Some(&to.way)) {
                return Err(format!("A restriction through the next roads ({}) already says where to go from this road. Change or remove that one first.", kind_label(&r.kind)));
            }
            // As iD: the ONLY kind comes from the turn's shape, not from the
            // old value, which may be no_entry / no_exit (no only_ form).
            let only = infer(from, to).replacen("no_", "only_", 1);
            let mut rel = store.cur.relations[&id].clone();
            rel.tags.insert("restriction".into(), only.clone());
            // An only_* rule makes the other rules from this road at this
            // junction meaningless, so iD deletes them in the same step. Here
            // only when that is safe: every vehicle an old rule binds must be
            // bound by the new one (its `except` covers the new one's), and
            // the new rule must hold at all times.
            let replaced: Vec<Id> = rules.iter().filter(|r| r.from == from.way && r.id != id && overridden(store, &rel.tags, r.id)).map(|r| r.id).collect();
            let gone: Vec<Id> = replaced.iter().copied().chain(std::iter::once(id)).collect();
            if let Some(c) = conflict(store, &only, &[from.way, node, to.way], &gone) {
                return Err(conflict_error(store, c));
            }
            let mut changes = vec![(ERef::relation(id), Some(Entity::Relation(rel)))];
            for r in replaced {
                store.drop_relation_changes(r, &mut changes);
            }
            store.commit("Change turn restriction", changes);
            Ok(format!("{} from {} to {}", kind_label(&only), from.name, to.name))
        }
        Turn::Only(id) => {
            let mut changes = Vec::new();
            store.drop_relation_changes(id, &mut changes);
            store.commit("Remove turn restriction", changes);
            Ok(format!("Turn from {} to {} allowed again", from.name, to.name))
        }
        Turn::Allowed => {
            if from.closed_through || to.closed_through {
                return Err("One of these roads is a closed loop that carries on through this junction. Split it here first.".into());
            }
            if let Some(c) = conflict(store, infer(from, to), &[from.way, node, to.way], &[]) {
                return Err(conflict_error(store, c));
            }
            // A via-way only_ rule from this road starts with this turn:
            // forbidding it would contradict that rule.
            if let Some(r) = way_rules(store, node).into_iter().find(|r| r.from == from.way && r.kind.starts_with("only_") && r.via.first() == Some(&to.way)) {
                return Err(format!("A restriction through the next roads ({}) needs this turn. Change or remove that one first.", kind_label(&r.kind)));
            }
            let kind = infer(from, to);
            let steps = store.undo.len();
            // The splits below clear redo; a refusal puts it back.
            let redo = store.redo.clone();
            // The ids each leg's road goes by; one list if it is one way.
            let mut parts = BTreeMap::new();
            for l in [from, to] {
                let ids = parts.entry(l.way).or_insert_with(|| vec![l.way]);
                if through(l) {
                    split_through(store, node, ids);
                }
            }
            for l in [from, to].into_iter().filter(|_| !whole) {
                cut_loop(store, node, l, parts.entry(l.way).or_default());
            }
            // After a split the leg's way may have a new id.
            let now = legs(store, node, 1.0);
            let find = |l: &Leg| same_leg(&now, l, &parts[&l.way], |n| !n.closed_through).map(|n| n.way);
            let (Some(f), Some(t)) = (find(from), find(to)) else {
                while store.undo.len() > steps {
                    store.undo();
                }
                store.redo = redo;
                return Err("Could not find the roads after splitting".into());
            };
            let id = store.new_id();
            let rel = Relation {
                id,
                version: 0,
                members: vec![
                    Member { kind: Kind::Way, id: f, role: "from".into() },
                    Member { kind: Kind::Node, id: node, role: "via".into() },
                    Member { kind: Kind::Way, id: t, role: "to".into() },
                ],
                tags: [("type", "restriction"), ("restriction", kind)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            };
            store.commit("Add turn restriction", vec![(ERef::relation(id), Some(Entity::Relation(rel)))]);
            while store.undo.len() > steps + 1 {
                store.merge_last_two("Add turn restriction");
            }
            Ok(format!("{} from {} to {}", kind_label(kind), from.name, to.name))
        }
    }
}

/// Via ways longer than this aren't offered (but existing rules through
/// longer ones are still shown), in metres.
pub const VIA_MAX_LEN: f64 = 40.0;

/// A road end reached from the junction through one or more via ways.
#[derive(Clone, Debug)]
pub struct FarLeg {
    /// The via ways, in order from the junction.
    pub via: Vec<Id>,
    /// The via ways' line, from the junction, in metres east/north of it.
    pub via_points: Vec<[f64; 2]>,
    /// The far end of each via way, in order; the last is `junction`.
    pub via_ends: Vec<Id>,
    /// Where `leg` starts.
    pub junction: Id,
    /// The road end at `junction`; its points are measured from the first
    /// junction, like the via points.
    pub leg: Leg,
}

/// Road ends reached from `node` through up to `max_ways` via ways, each
/// traced out to `reach` metres. A via way must end at both junctions it
/// joins, be drivable away from `node`, and be at most [`VIA_MAX_LEN`] long
/// (or be used by one of `existing`, the via-way rules here). Each road end
/// comes through the fewest via ways (first), and again through each other
/// route an existing rule to it uses; [`shown_far_legs`] picks among them.
pub fn far_legs(store: &Store, node: Id, max_ways: usize, reach: f64, existing: &[WayRule]) -> Vec<FarLeg> {
    let keep: Vec<Id> = existing.iter().flat_map(|r| r.via.iter().copied()).collect();
    let Some(n) = store.cur.nodes.get(&node) else { return Vec::new() };
    let origin = project(n.lon, n.lat);
    let gf = ground_factor(n.lat);
    let pos = |id: Id| {
        store.cur.nodes.get(&id).map(|m| {
            let p = project(m.lon, m.lat);
            [(p[0] - origin[0]) * gf, (p[1] - origin[1]) * gf]
        })
    };
    let mut out: Vec<FarLeg> = Vec::new();
    // (junction, via ways so far, their line, junctions passed)
    let mut level: Vec<(Id, Vec<Id>, Vec<[f64; 2]>, Vec<Id>)> = vec![(node, Vec::new(), vec![[0.0, 0.0]], vec![node])];
    for _ in 0..max_ways {
        let mut next = Vec::new();
        for (j, via, via_pts, seen) in &level {
            let mut ways: Vec<Id> = legs(store, *j, 1.0).into_iter().filter(|l| l.can_exit && !l.through).map(|l| l.way).collect();
            ways.dedup();
            for wid in ways {
                let Some(w) = store.cur.ways.get(&wid) else { continue };
                if via.contains(&wid) || w.is_closed() || w.nodes.len() < 2 {
                    continue;
                }
                let nodes: Vec<Id> = if w.nodes[0] == *j { w.nodes.clone() } else { w.nodes.iter().rev().copied().collect() };
                let end = *nodes.last().unwrap();
                if seen.contains(&end) {
                    continue;
                }
                let Some(pts) = nodes.iter().map(|id| pos(*id)).collect::<Option<Vec<_>>>() else { continue };
                let len: f64 = pts.windows(2).map(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1])).sum();
                if len > VIA_MAX_LEN && !keep.contains(&wid) {
                    continue;
                }
                let mut via = via.clone();
                via.push(wid);
                let mut line = via_pts.clone();
                line.extend_from_slice(&pts[1..]);
                let off = pts[pts.len() - 1];
                let mut ends: Vec<Id> = seen[1..].to_vec();
                ends.push(end);
                for mut l in legs(store, end, reach) {
                    if !l.can_exit || via.contains(&l.way) {
                        continue;
                    }
                    for p in &mut l.points {
                        p[0] += off[0];
                        p[1] += off[1];
                    }
                    out.push(FarLeg { via: via.clone(), via_points: line.clone(), via_ends: ends.clone(), junction: end, leg: l });
                }
                let mut seen = seen.clone();
                seen.push(end);
                next.push((end, via, line, seen));
            }
        }
        level = next;
    }
    // Per road end: the first found (the fewest via ways), plus every other
    // route an existing rule uses.
    let mut kept: Vec<FarLeg> = Vec::new();
    for f in out {
        let same_end = |k: &FarLeg| same_end(k, &f);
        if !kept.iter().any(same_end) || (used_by(existing, None, &f) && !kept.iter().any(|k| same_end(k) && same_ways(&k.via, &f.via))) {
            kept.push(f);
        }
    }
    kept
}

fn same_end(a: &FarLeg, b: &FarLeg) -> bool {
    a.junction == b.junction && a.leg.way == b.leg.way && a.leg.neighbour == b.leg.neighbour
}

/// Whether a rule in `rules` (from `from`, if given) goes along `f`.
fn used_by(rules: &[WayRule], from: Option<Id>, f: &FarLeg) -> bool {
    rules.iter().any(|r| from.is_none_or(|w| r.from == w) && r.to == f.leg.way && same_ways(&r.via, &f.via))
}

/// The far road ends the diagram shows: new routes through at most two via
/// ways (at least as many as the rules here use, up to two, else `via`),
/// and the routes existing rules in `existing` use, however long. With an
/// approach `from` chosen, each road end comes through the routes that
/// approach's rules use, else through the fewest via ways; with none, through
/// the routes any rule uses, else the fewest.
pub fn shown_far_legs(store: &Store, node: Id, via: usize, reach: f64, existing: &[WayRule], from: Option<Id>) -> Vec<FarLeg> {
    let deepest = existing.iter().map(|r| r.via.len()).max().unwrap_or(0);
    let offer = deepest.max(via).min(2);
    let all = far_legs(store, node, deepest.max(offer), reach, existing);
    all.iter()
        .filter(|f| {
            let ruled = all.iter().any(|k| same_end(k, f) && used_by(existing, from, k));
            if ruled {
                used_by(existing, from, f)
            } else {
                // The fewest route to this end (the first), if short enough.
                all.iter().find(|k| same_end(k, f)).is_some_and(|k| std::ptr::eq(k, *f)) && f.via.len() <= offer
            }
        })
        .cloned()
        .collect()
}

/// The state of the turn from `from` (a leg at `node`) through `far`.
pub fn via_turn(store: &Store, node: Id, from: &Leg, far: &FarLeg) -> Turn {
    let way_rules = way_rules(store, node);
    let far_path: Vec<Id> = far.via.iter().copied().chain(std::iter::once(far.leg.way)).collect();
    if let Some(r) = way_rules.iter().find(|r| r.from == from.way && same_ways(&r.via, &far.via) && r.to == far.leg.way) {
        // A "to" way that runs on through the far junction (imported data):
        // both halves would match, so don't change it from here.
        if far.leg.through {
            return Turn::Implied(r.id);
        }
        return if r.kind.starts_with("only_") { Turn::Only(r.id) } else { Turn::No(r.id) };
    }
    if let Some(id) = approach_block(&way_rules, from.way, &far_path, None) {
        return Turn::Implied(id);
    }
    match node_block(store, node, from, far) {
        Some(id) => Turn::Implied(id),
        None => Turn::Allowed,
    }
}

/// A restriction's route: its ways in order with the junction between each
/// pair, `[from, node, via, node, …, to]`, so rules at different junctions
/// of a road (traffic going opposite ways) stay apart.
fn route_of(store: &Store, r: &Relation) -> Option<Vec<Id>> {
    let (from, via, to) = members(r)?;
    match via {
        Via::Node(n) => Some(vec![from, n, to]),
        Via::Ways(v) => {
            // Leave the from way at whichever end the via ways chain from.
            let f = store.cur.ways.get(&from)?;
            let (order, nodes) = [*f.nodes.first()?, *f.nodes.last()?].into_iter().find_map(|start| {
                let (order, nodes) = chain(store, start, &v)?;
                ends_at(store, to, *nodes.last()?).then(|| (order, std::iter::once(start).chain(nodes).collect::<Vec<_>>()))
            })?;
            let ways: Vec<Id> = std::iter::once(from).chain(order).chain(std::iter::once(to)).collect();
            Some(route(&ways, &nodes))
        }
    }
}

/// A route as [`route_of`] gives it, from ways and the junctions between.
fn route(ways: &[Id], junctions: &[Id]) -> Vec<Id> {
    let mut seq = vec![ways[0]];
    for (w, n) in ways[1..].iter().zip(junctions) {
        seq.extend([*n, *w]);
    }
    seq
}

/// Whether the restriction `kind_a` along route `a` and `kind_b` along `b`
/// (as [`route_of`]) can't both hold: a no_ route that an only_ route runs
/// along (anyone following the only_ route also makes the forbidden moves),
/// or two only_ routes that run together and then part at a junction.
fn contradicts(kind_a: &str, a: &[Id], kind_b: &str, b: &[Id]) -> bool {
    // Routes line up only way to way (even places).
    let inside = |outer: &[Id], inner: &[Id]| {
        inner.len() <= outer.len() && (0..=outer.len() - inner.len()).step_by(2).any(|k| outer[k..k + inner.len()] == *inner)
    };
    // y starts somewhere along x, they agree on at least one move, then
    // leave the same junction by different ways.
    let parts = |x: &[Id], y: &[Id]| {
        (0..x.len()).step_by(2).any(|k| {
            let same = x[k..].iter().zip(y).take_while(|(p, q)| p == q).count();
            same >= 2 && same % 2 == 0 && same < x.len() - k && same < y.len()
        })
    };
    match (kind_a.starts_with("only_"), kind_b.starts_with("only_")) {
        (false, true) => inside(b, a),
        (true, false) => inside(a, b),
        (true, true) => parts(a, b) || parts(b, a),
        (false, false) => false,
    }
}

/// An existing restriction (other than those in `skip`) that a restriction
/// `kind` along `route` (as [`route_of`]) would contradict.
fn conflict(store: &Store, kind: &str, route: &[Id], skip: &[Id]) -> Option<Id> {
    let mut ids: Vec<Id> = store.cur.relations.keys().copied().filter(|id| !skip.contains(id)).collect();
    ids.sort_unstable();
    ids.into_iter().find(|id| {
        let r = &store.cur.relations[id];
        let (Some(k), Some(seq)) = (r.tags.get("restriction"), route_of(store, r)) else { return false };
        contradicts(kind, route, k, &seq)
    })
}

fn conflict_error(store: &Store, id: Id) -> String {
    let kind = store.cur.relations.get(&id).and_then(|r| r.tags.get("restriction")).map_or("restriction".into(), |k| kind_label(k));
    format!("This would contradict another turn restriction ({kind}, relation {id}). Change or remove that one first.")
}

/// Whether route `a` is the start of route `b` (or the same).
fn is_prefix(a: &[Id], b: &[Id]) -> bool {
    a.len() <= b.len() && b[..a.len()] == *a
}

/// Another via-way rule from the same approach (`from`) that rules out the
/// route `path` (via ways then the to-way): an only_ rule along a different
/// route (one route on along the other's is fine), or a no_ rule that
/// forbids the start of it. `skip` is the route's own rule.
fn approach_block(way_rules: &[WayRule], from: Id, path: &[Id], skip: Option<Id>) -> Option<Id> {
    way_rules.iter().filter(|r| r.from == from && Some(r.id) != skip).find_map(|r| {
        let rule_path: Vec<Id> = r.via.iter().copied().chain(std::iter::once(r.to)).collect();
        let blocks = if r.kind.starts_with("only_") {
            !is_prefix(&rule_path, path) && !is_prefix(path, &rule_path)
        } else {
            rule_path.len() < path.len() && is_prefix(&rule_path, path)
        };
        blocks.then_some(r.id)
    })
}

/// A rule that rules out part of the route: a via-node rule at any of its
/// junctions (onto the first via way, between via ways, or off the last),
/// or a via-way rule that starts at a junction inside it.
fn node_block(store: &Store, node: Id, from: &Leg, far: &FarLeg) -> Option<Id> {
    let blocked = |at: Id, f: Id, t: Id| {
        rules(store, at).into_iter().find(|r| r.from == f && ((r.to == t) != r.kind.starts_with("only_"))).map(|r| r.id)
    };
    let mut steps = vec![(node, from.way, far.via[0])];
    for i in 1..far.via.len() {
        steps.push((far.via_ends[i - 1], far.via[i - 1], far.via[i]));
    }
    steps.push((far.junction, *far.via.last().unwrap(), far.leg.way));
    if let Some(id) = steps.into_iter().find_map(|(at, f, t)| blocked(at, f, t)) {
        return Some(id);
    }
    // Arriving on via way i at its far end, the rest of the route is
    // via[i+1..] then the to-way.
    let path: Vec<Id> = far.via.iter().copied().chain(std::iter::once(far.leg.way)).collect();
    for i in 0..far.via.len() {
        let (at, arrive, rest) = (far.via_ends[i], far.via[i], &path[i + 1..]);
        for r in way_rules(store, at).into_iter().filter(|r| r.from == arrive) {
            let rule_path: Vec<Id> = r.via.iter().copied().chain(std::iter::once(r.to)).collect();
            let conflicts = if r.kind.starts_with("only_") {
                !is_prefix(&rule_path, rest) && !is_prefix(rest, &rule_path)
            } else {
                is_prefix(&rule_path, rest)
            };
            if conflicts {
                return Some(r.id);
            }
        }
    }
    None
}

/// Moves the turn from `from` through `far` on one step (allowed → no →
/// only → allowed) as one undo step, splitting the from and to ways at
/// their junctions if they run on through them. Returns a status line.
pub fn cycle_via(store: &mut Store, node: Id, from: &Leg, far: &FarLeg) -> Result<String, String> {
    let via_name = |store: &Store| {
        far.via.iter().filter_map(|v| store.cur.ways.get(v)).map(crate::validate::describe_way).collect::<Vec<_>>().join(", ")
    };
    match via_turn(store, node, from, far) {
        Turn::Implied(_) => Err("Already blocked by another restriction from this road. Change that one first.".into()),
        Turn::No(_) | Turn::Only(_) if from.through => Err(SPLIT_FIRST.into()),
        Turn::No(id) => {
            let only = infer_via(from, &far.leg).replacen("no_", "only_", 1);
            let mut rel = store.cur.relations[&id].clone();
            rel.tags.insert("restriction".into(), only.clone());
            // As at a junction: other rules from this road through the same
            // via ways are covered by the new only_ rule, so they go in the
            // same step when that is safe. If one can't go (timed, or a
            // different `except`), it would contradict the new rule, so
            // leave the choice to the user.
            let others: Vec<WayRule> = way_rules(store, node)
                .into_iter()
                .filter(|r| r.id != id && r.from == from.way && same_ways(&r.via, &far.via))
                .collect();
            // A via-node rule that rules out part of this route would
            // contradict an only turn along it.
            if let Some(b) = node_block(store, node, from, far) {
                let kind = store.cur.relations.get(&b).and_then(|r| r.tags.get("restriction")).map_or("restriction".into(), |k| kind_label(k));
                return Err(format!("A junction restriction ({kind}) already rules out part of this route. Change or remove that one first."));
            }
            // A shorter no_ rule from this approach that forbids the start of
            // this route, or an only_ rule along another route, would
            // contradict an only turn here.
            let path: Vec<Id> = far.via.iter().copied().chain(std::iter::once(far.leg.way)).collect();
            if let Some(b) = approach_block(&way_rules(store, node), from.way, &path, Some(id)) {
                let kind = store.cur.relations.get(&b).and_then(|r| r.tags.get("restriction")).map_or("restriction".into(), |k| kind_label(k));
                return Err(format!("Another restriction from this road ({kind}) already rules out part of this route. Change or remove that one first."));
            }
            // (An only_ rule along another route is caught by `conflict`
            // below; one along the start of this route is compatible.)
            if let Some(r) = others.iter().find(|r| !overridden(store, &rel.tags, r.id)) {
                return Err(format!(
                    "Another restriction from this road through the same roads ({}) would contradict an only turn here. Change or remove that one first.",
                    kind_label(&r.kind)
                ));
            }
            let gone: Vec<Id> = others.iter().map(|r| r.id).chain(std::iter::once(id)).collect();
            let ways: Vec<Id> = std::iter::once(from.way).chain(path.iter().copied()).collect();
            let junctions: Vec<Id> = std::iter::once(node).chain(far.via_ends.iter().copied()).collect();
            if let Some(c) = conflict(store, &only, &route(&ways, &junctions), &gone) {
                return Err(conflict_error(store, c));
            }
            let mut changes = vec![(ERef::relation(id), Some(Entity::Relation(rel)))];
            for r in &others {
                store.drop_relation_changes(r.id, &mut changes);
            }
            store.commit("Change turn restriction", changes);
            Ok(format!("{} from {} via {} to {}", kind_label(&only), from.name, via_name(store), far.leg.name))
        }
        Turn::Only(id) => {
            let mut changes = Vec::new();
            store.drop_relation_changes(id, &mut changes);
            store.commit("Remove turn restriction", changes);
            Ok(format!("Turn from {} via {} to {} allowed again", from.name, via_name(store), far.leg.name))
        }
        Turn::Allowed => {
            if from.closed_through || far.leg.closed_through {
                return Err("One of these roads is a closed loop that carries on through its junction. Split it there first.".into());
            }
            // A longer only_ route from this road that runs along this one
            // needs it: forbidding it would contradict that rule.
            let path: Vec<Id> = far.via.iter().copied().chain(std::iter::once(far.leg.way)).collect();
            if let Some(r) = way_rules(store, node).into_iter().find(|r| {
                let rule_path: Vec<Id> = r.via.iter().copied().chain(std::iter::once(r.to)).collect();
                r.from == from.way && r.kind.starts_with("only_") && path.len() < rule_path.len() && is_prefix(&path, &rule_path)
            }) {
                return Err(format!("A longer restriction along this route ({}) needs it. Change or remove that one first.", kind_label(&r.kind)));
            }
            let kind = infer_via(from, &far.leg);
            let ways: Vec<Id> = std::iter::once(from.way).chain(path.iter().copied()).collect();
            let junctions: Vec<Id> = std::iter::once(node).chain(far.via_ends.iter().copied()).collect();
            if let Some(c) = conflict(store, kind, &route(&ways, &junctions), &[]) {
                return Err(conflict_error(store, c));
            }
            let steps = store.undo.len();
            let redo = store.redo.clone();
            // As at a junction. From and to may be one way, split already.
            let mut parts = BTreeMap::new();
            for (l, at) in [(from, node), (&far.leg, far.junction)] {
                let ids = parts.entry(l.way).or_insert_with(|| vec![l.way]);
                if l.through {
                    split_through(store, at, ids);
                }
                cut_loop(store, at, l, ids);
            }
            let find = |store: &Store, l: &Leg, at: Id| same_leg(&legs(store, at, 1.0), l, &parts[&l.way], |n| !n.closed_through).map(|n| n.way);
            let (Some(f), Some(t)) = (find(store, from, node), find(store, &far.leg, far.junction)) else {
                while store.undo.len() > steps {
                    store.undo();
                }
                store.redo = redo;
                return Err("Could not find the roads after splitting".into());
            };
            let id = store.new_id();
            let mut members = vec![Member { kind: Kind::Way, id: f, role: "from".into() }];
            members.extend(far.via.iter().map(|v| Member { kind: Kind::Way, id: *v, role: "via".into() }));
            members.push(Member { kind: Kind::Way, id: t, role: "to".into() });
            let rel = Relation {
                id,
                version: 0,
                members,
                tags: [("type", "restriction"), ("restriction", kind)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            };
            store.commit("Add turn restriction", vec![(ERef::relation(id), Some(Entity::Relation(rel)))]);
            while store.undo.len() > steps + 1 {
                store.merge_last_two("Add turn restriction");
            }
            Ok(format!("{} from {} via {} to {}", kind_label(kind), from.name, via_name(store), far.leg.name))
        }
    }
}

/// A road of the intersection, for drawing in the diagram.
#[derive(Clone, Debug)]
pub struct ContextWay {
    pub way: Id,
    /// Every node of the way, in node order, in ground metres east/north of
    /// the junction.
    pub points: Vec<[f64; 2]>,
}

/// The roads around a junction, as iD's restriction editor draws them.
#[derive(Clone, Debug, Default)]
pub struct Intersection {
    pub ways: Vec<ContextWay>,
    /// The key vertices (the junction and the nearby nodes where roads
    /// meet), with their position in metres east/north of the junction.
    pub vertices: Vec<(Id, [f64; 2])>,
}

/// iD's default for how far from the junction key vertices are looked for.
pub const INTERSECTION_DIST: f64 = 30.0;

/// Distance between two places on the sphere, in metres.
fn sphere_dist(a: &Node, b: &Node) -> f64 {
    let (la, lb) = (a.lat.to_radians(), b.lat.to_radians());
    let h = ((lb - la) / 2.0).sin().powi(2) + la.cos() * lb.cos() * ((b.lon - a.lon).to_radians() / 2.0).sin().powi(2);
    2.0 * 6_378_137.0 * h.sqrt().asin()
}

/// iD's `isRoad`: the roads a junction's intersection is made of.
fn is_intersection_road(w: &Way) -> bool {
    routable(&w.tags) && w.tags.get("highway").is_some_and(|h| h != "bus_guideway") && {
        let mut n = w.nodes.clone();
        n.sort_unstable();
        n.dedup();
        n.len() >= 2
    }
}

/// The intersection around `node`, found as iD does: starting at the
/// junction, each road through a vertex is part of it, and every node of
/// those roads within `max_dist` metres of the junction that other roads
/// also pass through is a key vertex to search on from. The ways are whole.
pub fn intersection(store: &Store, node: Id, max_dist: f64) -> Intersection {
    use std::collections::HashSet;
    let mut out = Intersection::default();
    let Some(start) = store.cur.nodes.get(&node) else { return out };
    let origin = project(start.lon, start.lat);
    let gf = ground_factor(start.lat);
    let pos = |id: Id| {
        store.cur.nodes.get(&id).map(|m| {
            let p = project(m.lon, m.lat);
            [(p[0] - origin[0]) * gf, (p[1] - origin[1]) * gf]
        })
    };
    let road = |id: &Id| store.cur.ways.get(id).filter(|w| is_intersection_road(w));
    let mut ways: Vec<Id> = Vec::new();
    let mut seen_ways: HashSet<Id> = HashSet::new();
    let mut vertices: Vec<Id> = Vec::new();
    let mut queued: HashSet<Id> = HashSet::from([node]);
    let mut check = vec![node];
    while let Some(v) = check.pop() {
        let mut parents: Vec<Id> = store.parent_ways(v).to_vec();
        parents.sort_unstable();
        parents.dedup();
        let mut has_ways = false;
        for wid in parents {
            let Some(w) = road(&wid) else { continue };
            if seen_ways.insert(wid) {
                ways.push(wid);
            }
            has_ways = true;
            for &nid in &w.nodes {
                if nid == v || queued.contains(&nid) {
                    continue;
                }
                let Some(m) = store.cur.nodes.get(&nid) else { continue };
                if sphere_dist(m, start) > max_dist {
                    continue;
                }
                // A key vertex also has another road, not yet seen, through it.
                if store.parent_ways(nid).iter().any(|p| *p != wid && !seen_ways.contains(p) && road(p).is_some()) {
                    queued.insert(nid);
                    check.push(nid);
                }
            }
        }
        if has_ways && !vertices.contains(&v) {
            vertices.push(v);
        }
    }
    out.vertices = vertices.into_iter().filter_map(|v| Some((v, pos(v)?))).collect();
    out.ways = ways
        .into_iter()
        .map(|w| ContextWay { way: w, points: store.cur.ways[&w].nodes.iter().filter_map(|n| pos(*n)).collect() })
        .collect();
    out
}

/// The part of a line within `radius` of the origin, plus one point either
/// side, so a long way isn't drawn in full.
pub fn trim_near(points: &[[f64; 2]], radius: f64) -> &[[f64; 2]] {
    let near = |p: &[f64; 2]| p[0].hypot(p[1]) <= radius;
    match (points.iter().position(near), points.iter().rposition(near)) {
        (Some(lo), Some(hi)) => &points[lo.saturating_sub(1)..(hi + 2).min(points.len())],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A crossroads at node 1: way 10 runs west (2) → 1 → east (3);
    /// way 11 comes from the south (4) and ends at 1; way 12 goes north (5).
    fn crossroads(oneway_south: bool) -> Store {
        let d = 0.0005;
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 52.0), (2, -d, 52.0), (3, d, 52.0), (4, 0.0, 52.0 - d), (5, 0.0, 52.0 + d)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let road = |name: &str| tags(&[("highway", "residential"), ("name", name)]);
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![2, 1, 3], tags: road("East West Road") }));
        let mut south = road("South Road");
        if oneway_south {
            south.insert("oneway".into(), "yes".into());
        }
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![4, 1], tags: south }));
        g.put(Entity::Way(Way { id: 12, version: 1, nodes: vec![1, 5], tags: road("North Road") }));
        g.put(Entity::Way(Way { id: 13, version: 1, nodes: vec![4, 5], tags: tags(&[("highway", "footway")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn leg(legs: &[Leg], neighbour: Id) -> Leg {
        legs.iter().find(|l| l.neighbour == neighbour).unwrap().clone()
    }

    #[test]
    fn legs_carry_on_through_short_ways() {
        // Way 20 is 3 m long, from the junction (1) to node 6; the road
        // carries on as way 21 to node 7, then splits at 7 (ways 22, 23).
        let mut s = crossroads(false);
        let mut g = Graph::default();
        let m = 0.0000441; // ~3 m of latitude
        for (id, lat) in [(6, 52.0 - m), (7, 52.0 - 4.0 * m), (8, 52.0 - 20.0 * m)] {
            g.put(Entity::Node(Node { id, version: 1, lon: 0.0001, lat, tags: Tags::new() }));
        }
        g.put(Entity::Node(Node { id: 9, version: 1, lon: 0.0005, lat: 52.0 - 4.0 * m, tags: Tags::new() }));
        let road = tags(&[("highway", "residential")]);
        // One way, out of the junction; it carries on into a way drawn the
        // other way round.
        let out_only = tags(&[("highway", "residential"), ("oneway", "yes")]);
        g.put(Entity::Way(Way { id: 20, version: 1, nodes: vec![1, 6], tags: out_only }));
        g.put(Entity::Way(Way { id: 21, version: 1, nodes: vec![7, 6], tags: road.clone() }));
        g.put(Entity::Way(Way { id: 22, version: 1, nodes: vec![7, 8], tags: road.clone() }));
        g.put(Entity::Way(Way { id: 23, version: 1, nodes: vec![7, 9], tags: road }));
        s.merge_loaded(g);
        let l = legs(&s, 1, 30.0);
        let short = leg(&l, 6);
        assert_eq!(short.way, 20, "the leg is still way 20");
        // Drawn on through way 21 (reversed) to node 7, where it stops: 7
        // has two ways leaving it, so the road doesn't simply carry on.
        assert_eq!(short.points.len(), 3);
        let end = short.points[2];
        assert!((end[1] + 4.0 * m * 111_320.0).abs() < 1.0, "ends at node 7: {end:?}");
        assert!(short.can_exit && !short.can_enter, "still one way out of the junction");
    }

    #[test]
    fn a_road_through_two_ways_has_two_legs() {
        // Node 1 joins two ways end to end: no continuation from the
        // junction itself, so two legs, each on its own way.
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, -0.0005), (3, 0.0005)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 52.0, tags: Tags::new() }));
        }
        let road = tags(&[("highway", "residential")]);
        g.put(Entity::Way(Way { id: 30, version: 1, nodes: vec![2, 1], tags: road.clone() }));
        g.put(Entity::Way(Way { id: 31, version: 1, nodes: vec![1, 3], tags: road }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let l = legs(&s, 1, 30.0);
        assert_eq!(l.len(), 2);
        assert_eq!(leg(&l, 2).way, 30);
        assert_eq!(leg(&l, 3).way, 31);
    }

    #[test]
    fn legs_and_angles() {
        let s = crossroads(true);
        let l = legs(&s, 1, 30.0);
        assert_eq!(l.len(), 4, "footway is not a leg");
        // North first, then clockwise.
        assert_eq!(l.iter().map(|l| l.neighbour).collect::<Vec<_>>(), vec![5, 3, 4, 2]);
        let south = leg(&l, 4);
        assert!(south.can_enter && !south.can_exit, "oneway towards the junction");
        assert!(leg(&l, 2).through);
        assert_eq!(infer(&south, &leg(&l, 3)), "no_right_turn");
        assert_eq!(infer(&south, &leg(&l, 2)), "no_left_turn");
        assert_eq!(infer(&south, &leg(&l, 5)), "no_straight_on");
        assert_eq!(infer(&leg(&l, 5), &leg(&l, 5)), "no_u_turn");
        // Two one-ways 30° apart: a sharp left at one junction, a U-turn
        // only through via ways (iD: 23° at a node, 40° with a via way).
        let one = |deg: f64| {
            let (s, c) = deg.to_radians().sin_cos();
            Leg { oneway: true, points: vec![[0.0, 0.0], [c * 10.0, s * 10.0]], way: deg as Id, neighbour: deg as Id, ..leg(&l, 5) }
        };
        assert_eq!(infer(&one(90.0), &one(60.0)), "no_left_turn");
        assert_eq!(infer_via(&one(90.0), &one(60.0)), "no_u_turn");
        assert_eq!(infer(&one(90.0), &one(80.0)), "no_u_turn");
    }

    #[test]
    fn cycle_splits_and_round_trips() {
        let mut s = crossroads(false);
        let l = legs(&s, 1, 30.0);
        let (south, east) = (leg(&l, 4), leg(&l, 3));
        // Allowed → no right turn; the through way is split in the same step.
        cycle(&mut s, 1, &south, &east).unwrap();
        assert_eq!(s.undo.len(), 1);
        let r = rules(&s, 1);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].kind, "no_right_turn");
        assert_eq!(r[0].from, 11);
        let east_way = s.cur.ways[&r[0].to].clone();
        assert!(east_way.nodes.contains(&3) && east_way.nodes[0] == 1, "to = the east half");
        assert_eq!(s.cur.ways[&10].nodes, vec![2, 1]);
        // Legs found again after the split.
        let l = legs(&s, 1, 30.0);
        let (south, east) = (leg(&l, 4), leg(&l, 3));
        assert_eq!(turn(&rules(&s, 1), &south, &east), Turn::No(r[0].id));
        // No → only: the other turns from the south become implied.
        cycle(&mut s, 1, &south, &east).unwrap();
        assert_eq!(rules(&s, 1)[0].kind, "only_right_turn");
        assert!(matches!(turn(&rules(&s, 1), &south, &leg(&l, 5)), Turn::Implied(_)));
        assert!(cycle(&mut s, 1, &south, &leg(&l, 5)).is_err());
        // Only → allowed.
        cycle(&mut s, 1, &south, &east).unwrap();
        assert!(rules(&s, 1).is_empty());
        // Undo all three steps: back to the start, way 10 whole again.
        for _ in 0..3 {
            s.undo();
        }
        assert!(s.diff().is_empty());
        assert_eq!(s.cur.ways[&10].nodes, vec![2, 1, 3]);
    }

    #[test]
    fn no_to_only_uses_the_turn_shape_and_clears_other_rules() {
        let mut s = crossroads(false);
        let l = legs(&s, 1, 30.0);
        let (south, north) = (leg(&l, 4), leg(&l, 5));
        // Two rules from the south road: no right turn, then no straight on.
        cycle(&mut s, 1, &south, &leg(&l, 3)).unwrap();
        let l = legs(&s, 1, 30.0);
        cycle(&mut s, 1, &south, &leg(&l, 5)).unwrap();
        // Give the straight-on rule a kind with no only_ form.
        let r = rules(&s, 1).into_iter().find(|r| r.to == 12).unwrap();
        let mut rel = s.cur.relations[&r.id].clone();
        rel.tags.insert("restriction".into(), "no_entry".into());
        s.commit("test", vec![(ERef::relation(r.id), Some(Entity::Relation(rel)))]);
        let undo_before = s.undo.len();
        cycle(&mut s, 1, &south, &north).unwrap();
        let after = rules(&s, 1);
        assert_eq!(after.len(), 1, "the no_right_turn rule from the same road is gone");
        assert_eq!(after[0].kind, "only_straight_on", "not only_entry");
        assert_eq!(s.undo.len(), undo_before + 1, "one undo step");
        s.undo();
        assert_eq!(rules(&s, 1).len(), 2);
        // A bus exception on the rule being changed: buses may still not turn
        // right under the old no_right_turn, so it must stay.
        let mut rel = s.cur.relations[&r.id].clone();
        rel.tags.insert("except".into(), "bus".into());
        s.commit("test", vec![(ERef::relation(r.id), Some(Entity::Relation(rel)))]);
        cycle(&mut s, 1, &south, &north).unwrap();
        assert_eq!(rules(&s, 1).len(), 2, "no_right_turn still binds buses");
    }

    #[test]
    fn split_keeps_restriction_on_the_via_side() {
        let mut s = crossroads(false);
        let l = legs(&s, 1, 30.0);
        // A rule onto the through way splits it; splitting it again elsewhere
        // must keep the "to" member on the part touching the junction.
        cycle(&mut s, 1, &leg(&l, 4), &leg(&l, 2)).unwrap();
        let r = rules(&s, 1)[0].clone();
        assert_eq!(s.cur.ways[&r.to].nodes, vec![2, 1]);
        let mid = s.insert_node(r.to, 1, -0.00025, 52.0).unwrap();
        s.split_ways_at(mid, None);
        let after = rules(&s, 1);
        assert_eq!(after.len(), 1, "still one from/via/to rule");
        let to = &s.cur.ways[&after[0].to];
        assert!(to.nodes.contains(&1), "to-way still touches the via node");
    }
    /// Two parallel roads joined by a short link (way 20, node 1 → 2):
    /// way 21 comes from the west (3) and ends at 1, way 22 goes east to 4;
    /// to the north, way 23 runs west (5) → 2 → east (6) on through node 2.
    fn ladder() -> Store {
        let (d, gap) = (0.0005, 0.00018);
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 52.0), (2, 0.0, 52.0 + gap), (3, -d, 52.0), (4, d, 52.0), (5, -d, 52.0 + gap), (6, d, 52.0 + gap)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let road = |name: &str| tags(&[("highway", "residential"), ("name", name)]);
        g.put(Entity::Way(Way { id: 20, version: 1, nodes: vec![1, 2], tags: road("Link") }));
        g.put(Entity::Way(Way { id: 21, version: 1, nodes: vec![3, 1], tags: road("South West") }));
        g.put(Entity::Way(Way { id: 22, version: 1, nodes: vec![1, 4], tags: road("South East") }));
        g.put(Entity::Way(Way { id: 23, version: 1, nodes: vec![5, 2, 6], tags: road("North Road") }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    /// The ladder with North Road split at node 2: way 23 is 5 → 2 and
    /// way 24 is 2 → 6.
    fn split_north() -> Store {
        let mut s = ladder();
        let road = || tags(&[("highway", "residential")]);
        s.commit(
            "split",
            vec![
                (ERef::way(23), Some(Entity::Way(Way { id: 23, version: 1, nodes: vec![5, 2], tags: road() }))),
                (ERef::way(24), Some(Entity::Way(Way { id: 24, version: 0, nodes: vec![2, 6], tags: road() }))),
            ],
        );
        s
    }

    fn far(f: &[FarLeg], neighbour: Id) -> FarLeg {
        f.iter().find(|f| f.leg.neighbour == neighbour).unwrap().clone()
    }

    #[test]
    fn far_legs_go_through_short_ways() {
        let s = ladder();
        assert!(far_legs(&s, 1, 0, 30.0, &[]).is_empty());
        let f = far_legs(&s, 1, 1, 30.0, &[]);
        assert_eq!(f.len(), 2, "both ends of North Road at node 2: {f:?}");
        let east = far(&f, 6);
        assert_eq!(east.via, vec![20]);
        assert_eq!(east.junction, 2);
        assert!(east.leg.through);
        // Measured from node 1: the far leg starts about 20 m north.
        assert!((east.leg.points[0][1] - 20.0).abs() < 1.0 && east.leg.points[0][0].abs() < 0.1);
        // From the west, through the link and on east along North Road:
        // as in iD, the kind comes from the from and to ways' directions, so
        // this is straight on.
        let l = legs(&s, 1, 30.0);
        assert_eq!(infer(&leg(&l, 3), &east.leg), "no_straight_on");
        // A link longer than VIA_MAX_LEN is offered only if a rule uses it.
        let mut s = s;
        let mut n2 = s.cur.nodes[&2].clone();
        n2.lat = 52.001;
        s.commit("move", vec![(ERef::node(2), Some(Entity::Node(n2)))]);
        assert!(far_legs(&s, 1, 1, 30.0, &[]).is_empty());
        assert_eq!(far_legs(&s, 1, 1, 30.0, &[WayRule { id: -1, kind: "no_u_turn".into(), from: 21, via: vec![20], to: 23 }]).len(), 2);
    }

    #[test]
    fn via_way_rules_cycle_split_and_undo() {
        let mut s = ladder();
        let l = legs(&s, 1, 30.0);
        let from = leg(&l, 3);
        let f = far_legs(&s, 1, 1, 30.0, &[]);
        let (east, west) = (far(&f, 6), far(&f, 5));
        // Allowed → no: North Road is split at node 2 in the same step.
        cycle_via(&mut s, 1, &from, &east).unwrap();
        assert_eq!(s.undo.len(), 1);
        let r = way_rules(&s, 1);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].kind.as_str(), r[0].from, r[0].via.clone()), ("no_straight_on", 21, vec![20]));
        let to = &s.cur.ways[&r[0].to];
        assert!(to.nodes.contains(&6) && to.nodes.contains(&2) && !to.nodes.contains(&5), "to = the east half");
        assert!(rules(&s, 1).is_empty(), "not a via-node rule");
        // Found again after the split; no → only, and the west turn is implied.
        let f = far_legs(&s, 1, 1, 30.0, &[]);
        let (east, west2) = (far(&f, 6), far(&f, 5));
        assert_eq!(via_turn(&s, 1, &from, &east), Turn::No(r[0].id));
        cycle_via(&mut s, 1, &from, &east).unwrap();
        assert_eq!(way_rules(&s, 1)[0].kind, "only_straight_on");
        assert!(matches!(via_turn(&s, 1, &from, &west2), Turn::Implied(_)));
        assert!(cycle_via(&mut s, 1, &from, &west2).is_err());
        // Only → allowed.
        cycle_via(&mut s, 1, &from, &east).unwrap();
        assert!(way_rules(&s, 1).is_empty());
        for _ in 0..3 {
            s.undo();
        }
        assert!(s.diff().is_empty());
        assert_eq!(s.cur.ways[&23].nodes, vec![5, 2, 6]);
        let _ = west;
    }

    #[test]
    fn via_only_turn_removes_or_refuses_competing_rules() {
        let mut s = ladder();
        let l = legs(&s, 1, 30.0);
        let from = leg(&l, 3);
        // No turn to either end of North Road through the link.
        let t = far(&far_legs(&s, 1, 1, 30.0, &[]), 6);
        cycle_via(&mut s, 1, &from, &t).unwrap();
        let t = far(&far_legs(&s, 1, 1, 30.0, &[]), 5);
        cycle_via(&mut s, 1, &from, &t).unwrap();
        assert_eq!(way_rules(&s, 1).len(), 2);
        let steps = s.undo.len();
        // East becomes the only turn: the west rule goes in the same step.
        let f = far_legs(&s, 1, 1, 30.0, &way_rules(&s, 1));
        cycle_via(&mut s, 1, &from, &far(&f, 6)).unwrap();
        assert_eq!(s.undo.len(), steps + 1);
        let r = way_rules(&s, 1);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].kind, "only_straight_on");
        let f = far_legs(&s, 1, 1, 30.0, &r);
        assert!(matches!(via_turn(&s, 1, &from, &far(&f, 5)), Turn::Implied(_)));
        s.undo();
        // A timed west rule can't simply go, so the change is refused.
        let west = way_rules(&s, 1).into_iter().find(|r| s.cur.ways[&r.to].nodes.contains(&5)).unwrap();
        let mut rel = s.cur.relations[&west.id].clone();
        rel.tags.insert("hour_on".into(), "07:00".into());
        s.commit("timed", vec![(ERef::relation(west.id), Some(Entity::Relation(rel)))]);
        let f = far_legs(&s, 1, 1, 30.0, &way_rules(&s, 1));
        assert!(cycle_via(&mut s, 1, &from, &far(&f, 6)).is_err());
        assert_eq!(way_rules(&s, 1).iter().filter(|r| r.kind.starts_with("only_")).count(), 0);
    }

    #[test]
    fn existing_rules_through_three_via_ways_are_shown() {
        // From the west (3) to node 1, then north 1 → 2 → 7 → 8 by three
        // short links, then east (9) or west (10) at node 8.
        let (d, g) = (0.0005, 0.0001);
        let mut gr = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 52.0), (2, 0.0, 52.0 + g), (7, 0.0, 52.0 + 2.0 * g), (8, 0.0, 52.0 + 3.0 * g), (3, -d, 52.0), (9, d, 52.0 + 3.0 * g), (10, -d, 52.0 + 3.0 * g)] {
            gr.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let road = || tags(&[("highway", "residential")]);
        for (id, nodes) in [(30, vec![3, 1]), (31, vec![1, 2]), (32, vec![2, 7]), (33, vec![7, 8]), (34, vec![8, 9]), (35, vec![8, 10])] {
            gr.put(Entity::Way(Way { id, version: 1, nodes, tags: road() }));
        }
        let mut s = Store::new();
        s.merge_loaded(gr);
        let rule = WayRule { id: -1, kind: "no_right_turn".into(), from: 30, via: vec![31, 32, 33], to: 34 };
        let f = shown_far_legs(&s, 1, 1, 30.0, std::slice::from_ref(&rule), Some(30));
        assert!(f.iter().any(|f| f.leg.way == 34 && f.via == vec![31, 32, 33]), "the rule's route is shown: {f:?}");
        assert!(!f.iter().any(|f| f.leg.way == 35), "new routes stop at two via ways");
        assert!(f.iter().all(|f| f.via.len() <= 2 || f.leg.way == 34));
    }

    /// Two links from node 1 to node 2: way 31 straight, way 36 by node 11.
    /// Way 30 comes from the west (3) and way 37 from the east (12) to node
    /// 1; at node 2, way 34 goes east (9) and way 35 west (10).
    fn two_links() -> Store {
        let (d, g) = (0.0005, 0.00015);
        let mut gr = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 52.0), (2, 0.0, 52.0 + g), (11, 0.00008, 52.0 + g / 2.0), (3, -d, 52.0), (12, d, 52.0), (9, d, 52.0 + g), (10, -d, 52.0 + g)] {
            gr.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        for (id, nodes) in [(30, vec![3, 1]), (37, vec![12, 1]), (31, vec![1, 2]), (36, vec![1, 11, 2]), (34, vec![2, 9]), (35, vec![2, 10])] {
            gr.put(Entity::Way(Way { id, version: 1, nodes, tags: tags(&[("highway", "residential")]) }));
        }
        let mut s = Store::new();
        s.merge_loaded(gr);
        s
    }

    fn put_rule(s: &mut Store, id: Id, kind: &str, from: Id, via: &[Id], to: Id) {
        let mut members = vec![Member { kind: Kind::Way, id: from, role: "from".into() }];
        members.extend(via.iter().map(|v| Member { kind: Kind::Way, id: *v, role: "via".into() }));
        members.push(Member { kind: Kind::Way, id: to, role: "to".into() });
        let rel = Relation { id, version: 0, members, tags: tags(&[("type", "restriction"), ("restriction", kind)]) };
        s.commit("rule", vec![(ERef::relation(id), Some(Entity::Relation(rel)))]);
    }

    #[test]
    fn only_via_one_link_rules_out_the_other_link() {
        let mut s = two_links();
        put_rule(&mut s, -60, "only_right_turn", 30, &[31], 34);
        let l = legs(&s, 1, 30.0);
        let from = leg(&l, 3);
        let f = far_legs(&s, 1, 1, 30.0, &way_rules(&s, 1));
        for fl in f.iter().filter(|f| f.via == vec![36]) {
            assert_eq!(via_turn(&s, 1, &from, fl), Turn::Implied(-60), "via 36 to {}", fl.leg.way);
        }
        // A no_ rule via the other link can't become a second only_ rule.
        put_rule(&mut s, -61, "no_left_turn", 30, &[36], 35);
        let f = far_legs(&s, 1, 1, 30.0, &way_rules(&s, 1));
        let west = f.iter().find(|f| f.via == vec![36] && f.leg.way == 35).unwrap();
        assert!(cycle_via(&mut s, 1, &from, west).is_err());
    }

    #[test]
    fn via_way_and_via_node_only_rules_dont_contradict() {
        // A junction rule: from the west at node 1, only onto link 36.
        let only_onto_36 = |s: &mut Store| {
            let members = vec![
                Member { kind: Kind::Way, id: 30, role: "from".into() },
                Member { kind: Kind::Node, id: 1, role: "via".into() },
                Member { kind: Kind::Way, id: 36, role: "to".into() },
            ];
            let rel = Relation { id: -82, version: 0, members, tags: tags(&[("type", "restriction"), ("restriction", "only_straight_on")]) };
            s.commit("rule", vec![(ERef::relation(-82), Some(Entity::Relation(rel)))]);
        };
        // A no_ rule via link 31 can't become an only_ rule against it.
        let mut s = two_links();
        only_onto_36(&mut s);
        put_rule(&mut s, -80, "no_right_turn", 30, &[31], 34);
        let from = leg(&legs(&s, 1, 30.0), 3);
        let f = far_legs(&s, 1, 1, 30.0, &way_rules(&s, 1));
        let east = f.iter().find(|f| f.via == vec![31] && f.leg.way == 34).unwrap();
        assert_eq!(via_turn(&s, 1, &from, east), Turn::No(-80));
        assert!(cycle_via(&mut s, 1, &from, east).is_err());
        assert_eq!(way_rules(&s, 1)[0].kind, "no_right_turn");
        // The other way round: with only_ via link 31 and a junction no_
        // rule onto link 36 (made before it), that rule can't become only_.
        let mut s = two_links();
        let l = legs(&s, 1, 30.0);
        let (from, to36) = (leg(&l, 3), leg(&l, 11));
        cycle(&mut s, 1, &from, &to36).unwrap();
        put_rule(&mut s, -81, "only_right_turn", 30, &[31], 34);
        assert!(cycle(&mut s, 1, &from, &to36).is_err());
        assert!(rules(&s, 1)[0].kind.starts_with("no_"));
    }

    #[test]
    fn via_way_rules_inside_a_route_block_it() {
        // The ladder with North Road split at node 2, and two roads on from
        // node 6: a two-via route runs 21 → link 20 → way 24 (2 → 6) → way
        // 25 (6 → 7), and another ends on way 26 (6 → 8).
        let mut s = split_north();
        let mut g = Graph::default();
        g.put(Entity::Node(Node { id: 7, version: 1, lon: 0.0009, lat: 52.00018, tags: Tags::new() }));
        g.put(Entity::Node(Node { id: 8, version: 1, lon: 0.0005, lat: 52.0006, tags: Tags::new() }));
        let road = || tags(&[("highway", "residential")]);
        g.put(Entity::Way(Way { id: 25, version: 1, nodes: vec![6, 7], tags: road() }));
        g.put(Entity::Way(Way { id: 26, version: 1, nodes: vec![6, 8], tags: road() }));
        s.merge_loaded(g);
        let from = leg(&legs(&s, 1, 30.0), 3);
        let f = far_legs(&s, 1, 2, 30.0, &[]);
        let to25 = f.iter().find(|f| f.via == vec![20, 24] && f.leg.way == 25).unwrap().clone();
        assert_eq!(via_turn(&s, 1, &from, &to25), Turn::Allowed);
        // From the link, via way 24, only onto way 26: the route to 25 is out.
        put_rule(&mut s, -90, "only_left_turn", 20, &[24], 26);
        assert_eq!(via_turn(&s, 1, &from, &to25), Turn::Implied(-90));
        s.undo();
        // From the link, via way 24, no turn onto 25: out too; 26 is fine.
        put_rule(&mut s, -91, "no_right_turn", 20, &[24], 25);
        assert_eq!(via_turn(&s, 1, &from, &to25), Turn::Implied(-91));
        let to26 = f.iter().find(|f| f.via == vec![20, 24] && f.leg.way == 26).unwrap().clone();
        assert_eq!(via_turn(&s, 1, &from, &to26), Turn::Allowed);
        s.undo();
        // Only via 20 onto 24, and no via 20, 24 to 25: the longer rule can
        // become an only turn too (it refines the shorter one).
        put_rule(&mut s, -97, "only_straight_on", 21, &[20], 24);
        put_rule(&mut s, -98, "no_right_turn", 21, &[20, 24], 25);
        assert_eq!(via_turn(&s, 1, &from, &to25), Turn::No(-98));
        cycle_via(&mut s, 1, &from, &to25).unwrap();
        assert!(s.cur.relations[&-98].tags["restriction"].starts_with("only_"));
        s.undo();
        s.undo();
        s.undo();
        // No via 20, 24 to 25, then no via 20 to 24: the longer rule can't
        // become an only turn, as its start is forbidden.
        put_rule(&mut s, -92, "no_right_turn", 21, &[20, 24], 25);
        put_rule(&mut s, -93, "no_right_turn", 21, &[20], 24);
        assert_eq!(via_turn(&s, 1, &from, &to25), Turn::No(-92));
        assert!(cycle_via(&mut s, 1, &from, &to25).is_err());
        assert_eq!(s.cur.relations[&-92].tags["restriction"], "no_right_turn");
        s.undo();
        s.undo();
        // Only via 20, 24 to 25: the shorter route onto 24 can't be forbidden.
        put_rule(&mut s, -94, "only_right_turn", 21, &[20, 24], 25);
        let f = far_legs(&s, 1, 1, 30.0, &way_rules(&s, 1));
        let to24 = f.iter().find(|f| f.via == vec![20] && f.leg.way == 24).unwrap().clone();
        assert_eq!(via_turn(&s, 1, &from, &to24), Turn::Allowed);
        assert!(cycle_via(&mut s, 1, &from, &to24).is_err());
        assert_eq!(way_rules(&s, 1).len(), 1);
    }

    #[test]
    fn junction_turns_respect_via_way_only_rules() {
        let mut s = two_links();
        put_rule(&mut s, -95, "only_right_turn", 30, &[31], 34);
        let l = legs(&s, 1, 30.0);
        let (from, to31, to36) = (leg(&l, 3), leg(&l, 2), leg(&l, 11));
        let r = rules(&s, 1);
        // The other link is blocked; the rule's own first turn can't be forbidden.
        assert_eq!(junction_turn(&s, 1, &r, &from, &to36), Turn::Implied(-95));
        assert_eq!(junction_turn(&s, 1, &r, &from, &to31), Turn::Allowed);
        assert!(cycle(&mut s, 1, &from, &to31).is_err());
        assert!(cycle(&mut s, 1, &from, &to36).is_err());
        assert!(rules(&s, 1).is_empty());
    }

    #[test]
    fn contradictions_between_routes() {
        // Ways 1-9, junctions 101-109: [way, junction, way, …].
        // A no_ route inside an only_ route, anywhere along it.
        assert!(contradicts("no_left_turn", &[2, 102, 3], "only_straight_on", &[1, 101, 2, 102, 3, 103, 4]));
        assert!(contradicts("only_straight_on", &[1, 101, 2, 102, 3], "no_left_turn", &[1, 101, 2]));
        assert!(!contradicts("no_left_turn", &[2, 102, 5], "only_straight_on", &[1, 101, 2, 102, 3]));
        // The same ways at the other end of road 2 (traffic going the other way).
        assert!(!contradicts("no_left_turn", &[2, 109, 3], "only_straight_on", &[1, 101, 2, 102, 3]));
        // Two only_ routes that run together, then part at a junction.
        assert!(contradicts("only_straight_on", &[1, 101, 2, 102, 3], "only_left_turn", &[2, 102, 4]));
        assert!(contradicts("only_straight_on", &[1, 101, 2, 102, 3], "only_left_turn", &[1, 101, 2, 102, 5]));
        assert!(contradicts("only_straight_on", &[1, 101, 2], "only_left_turn", &[1, 101, 5]));
        assert!(!contradicts("only_straight_on", &[1, 101, 2, 102, 3], "only_left_turn", &[2, 102, 3, 103, 6]));
        assert!(!contradicts("only_straight_on", &[1, 101, 2], "only_left_turn", &[7, 101, 2]));
        // Only onto 2 at one end of road 1, only onto 3 at its other end.
        assert!(!contradicts("only_straight_on", &[1, 101, 2], "only_left_turn", &[1, 108, 3]));
        assert!(!contradicts("no_left_turn", &[1, 101, 2], "no_right_turn", &[1, 101, 2, 102, 3]));
    }

    #[test]
    fn via_ways_listed_backwards_are_read_in_driving_order() {
        // Only 21 → 20 → 24 → 25, with its via ways listed backwards.
        let mut s = split_north();
        let mut g = Graph::default();
        g.put(Entity::Node(Node { id: 7, version: 1, lon: 0.0009, lat: 52.00018, tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 25, version: 1, nodes: vec![6, 7], tags: tags(&[("highway", "residential")]) }));
        s.merge_loaded(g);
        put_rule(&mut s, -99, "only_right_turn", 21, &[24, 20], 25);
        let r = way_rules(&s, 1);
        assert_eq!(r[0].via, vec![20, 24]);
        assert_eq!(route_of(&s, &s.cur.relations[&-99]), Some(vec![21, 1, 20, 2, 24, 6, 25]));
        // The shorter route along it isn't blocked, and the turn onto the
        // link isn't either.
        let l = legs(&s, 1, 30.0);
        let from = leg(&l, 3);
        assert_eq!(junction_turn(&s, 1, &rules(&s, 1), &from, &leg(&l, 2)), Turn::Allowed);
        let f = far_legs(&s, 1, 1, 30.0, &r);
        let to24 = f.iter().find(|f| f.via == vec![20] && f.leg.way == 24).unwrap();
        assert_eq!(via_turn(&s, 1, &from, to24), Turn::Allowed);
    }

    #[test]
    fn rules_at_the_two_ends_of_a_road_stay_apart() {
        // Link 31 joins node 1 and node 2. Only onto way 30 at node 1, and
        // a no turn onto way 34 at node 2 can still become an only turn.
        let mut s = two_links();
        let at1 = legs(&s, 1, 30.0);
        let (link1, west) = (leg(&at1, 2), leg(&at1, 3));
        cycle(&mut s, 1, &link1, &west).unwrap();
        cycle(&mut s, 1, &link1, &west).unwrap();
        assert!(rules(&s, 1)[0].kind.starts_with("only_"));
        let at2 = legs(&s, 2, 30.0);
        let (link2, east) = (at2.iter().find(|l| l.way == 31).unwrap().clone(), leg(&at2, 9));
        cycle(&mut s, 2, &link2, &east).unwrap();
        cycle(&mut s, 2, &link2, &east).unwrap();
        assert!(rules(&s, 2).iter().any(|r| r.kind.starts_with("only_")));
    }

    #[test]
    fn junction_turn_after_an_only_route_cant_be_forbidden() {
        // Only from the west via link 20 onto way 24, then at node 2 the
        // turn from the link onto 24 is required: it can't be forbidden.
        let mut s = split_north();
        put_rule(&mut s, -96, "only_right_turn", 21, &[20], 24);
        let at2 = legs(&s, 2, 30.0);
        let (link, east) = (leg(&at2, 1), leg(&at2, 6));
        assert_eq!(east.way, 24);
        assert!(cycle(&mut s, 2, &link, &east).is_err());
        assert!(rules(&s, 2).is_empty());
        // Forbidding the turn onto the west half is fine (it was already).
        cycle(&mut s, 2, &link, &leg(&at2, 5)).unwrap();
    }

    #[test]
    fn each_approach_sees_its_own_route_to_a_shared_road() {
        let mut s = two_links();
        put_rule(&mut s, -70, "no_right_turn", 30, &[31], 34);
        put_rule(&mut s, -71, "no_straight_on", 37, &[36], 34);
        let r = way_rules(&s, 1);
        let l = legs(&s, 1, 30.0);
        for (from_nb, from_way, via, id) in [(3, 30, 31, -70), (12, 37, 36, -71)] {
            let f = shown_far_legs(&s, 1, 1, 30.0, &r, Some(from_way));
            let east: Vec<_> = f.iter().filter(|f| f.leg.way == 34).collect();
            assert_eq!(east.len(), 1, "one route to way 34 from way {from_way}");
            assert_eq!(east[0].via, vec![via]);
            assert_eq!(via_turn(&s, 1, &leg(&l, from_nb), east[0]), Turn::No(id));
        }
    }

    #[test]
    fn via_turns_blocked_by_via_node_rules() {
        let mut s = ladder();
        let l = legs(&s, 1, 30.0);
        let from = leg(&l, 3);
        // No turn from the west onto the link at node 1: every turn through
        // the link is blocked too.
        cycle(&mut s, 1, &from, &leg(&l, 2)).unwrap();
        let f = far_legs(&s, 1, 1, 30.0, &[]);
        assert!(matches!(via_turn(&s, 1, &from, &far(&f, 6)), Turn::Implied(_)));
        s.undo();
        // No left turn off the link at node 2 blocks only that way.
        let at2 = legs(&s, 2, 30.0);
        cycle(&mut s, 2, &leg(&at2, 1), &leg(&at2, 5)).unwrap();
        let f = far_legs(&s, 1, 1, 30.0, &[]);
        assert!(matches!(via_turn(&s, 1, &from, &far(&f, 5)), Turn::Implied(_)));
        assert_eq!(via_turn(&s, 1, &from, &far(&f, 6)), Turn::Allowed);
    }

    #[test]
    fn members_read_via_nodes_and_ways() {
        let rel = |members: Vec<Member>| Relation { id: 1, version: 1, members, tags: tags(&[("type", "restriction"), ("restriction", "no_u_turn")]) };
        let m = |kind, id, role: &str| Member { kind, id, role: role.into() };
        assert_eq!(members(&rel(vec![m(Kind::Way, 1, "from"), m(Kind::Node, 2, "via"), m(Kind::Way, 3, "to")])), Some((1, Via::Node(2), 3)));
        assert_eq!(
            members(&rel(vec![m(Kind::Way, 1, "from"), m(Kind::Way, 4, "via"), m(Kind::Way, 5, "via"), m(Kind::Way, 3, "to")])),
            Some((1, Via::Ways(vec![4, 5]), 3))
        );
        assert_eq!(members(&rel(vec![m(Kind::Way, 1, "from"), m(Kind::Node, 2, "via"), m(Kind::Way, 4, "via"), m(Kind::Way, 3, "to")])), None);
        assert_eq!(members(&rel(vec![m(Kind::Way, 1, "from"), m(Kind::Way, 3, "to")])), None);
        assert!(same_ways(&[4, 5], &[5, 4]) && !same_ways(&[4], &[4, 5]));
    }

    #[test]
    fn via_way_rules_block_by_path_prefix() {
        let mut s = ladder();
        let l = legs(&s, 1, 30.0);
        let from = leg(&l, 3);
        let f = far_legs(&s, 1, 1, 30.0, &[]);
        let (east, west) = (far(&f, 6), far(&f, 5));
        // A rule with a longer route that starts along this one doesn't block it.
        let put = |s: &mut Store, id: Id, kind: &str, via: Vec<Id>, to: Id| {
            let mut members = vec![Member { kind: Kind::Way, id: 21, role: "from".into() }];
            members.extend(via.into_iter().map(|v| Member { kind: Kind::Way, id: v, role: "via".into() }));
            members.push(Member { kind: Kind::Way, id: to, role: "to".into() });
            let rel = Relation { id, version: 0, members, tags: tags(&[("type", "restriction"), ("restriction", kind)]) };
            s.commit("rule", vec![(ERef::relation(id), Some(Entity::Relation(rel)))]);
        };
        // only_ from 21 via [20, 99] to 98: the 1-via turn onto 23 isn't its route.
        put(&mut s, -50, "only_straight_on", vec![20, 99], 98);
        assert!(matches!(via_turn(&s, 1, &from, &east), Turn::Implied(-50)));
        s.undo();
        // only_ via [20] to 23... is followed by [20, 23] routes: a far leg whose
        // path starts with the rule's path is fine (prefix), so test the reverse:
        // only_ via [20, 23] to 98 starts with this turn's path [20, 23].
        put(&mut s, -51, "only_straight_on", vec![20, 23], 98);
        assert_eq!(via_turn(&s, 1, &from, &east), Turn::Allowed);
        s.undo();
        // A rule whose "to" way runs on through the far junction (not split,
        // as in some imported data) matches both halves: shown, but not
        // changed from here.
        put(&mut s, -52, "no_straight_on", vec![20], 23);
        assert_eq!(via_turn(&s, 1, &from, &east), Turn::Implied(-52));
        assert_eq!(via_turn(&s, 1, &from, &west), Turn::Implied(-52));
    }

    #[test]
    fn intersection_follows_roads_to_nearby_junctions() {
        // Way 14 runs on east from node 3 to far-off node 9, then way 15 to 10.
        let mut s = crossroads(false);
        let mut g = Graph::default();
        for (id, lon) in [(9, 0.01), (10, 0.02)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 52.0, tags: Tags::new() }));
        }
        let road = tags(&[("highway", "residential")]);
        g.put(Entity::Way(Way { id: 14, version: 1, nodes: vec![3, 9], tags: road.clone() }));
        g.put(Entity::Way(Way { id: 15, version: 1, nodes: vec![9, 10], tags: road }));
        g.put(Entity::Way(Way { id: 16, version: 1, nodes: vec![2, 5], tags: tags(&[("building", "yes")]) }));
        s.merge_loaded(g);
        let x = intersection(&s, 1, INTERSECTION_DIST);
        let mut ids: Vec<Id> = x.ways.iter().map(|w| w.way).collect();
        ids.sort_unstable();
        // Roads only, not the footway or building; node 3 (34 m away) is
        // too far to be a key vertex, so way 14 is only the road through 1.
        assert_eq!(ids, vec![10, 11, 12]);
        assert_eq!(x.vertices.len(), 1);
        // A wider search reaches node 3, where way 14 joins: whole.
        let wide = intersection(&s, 1, 50.0);
        let mut ids: Vec<Id> = wide.ways.iter().map(|w| w.way).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![10, 11, 12, 14]);
        assert_eq!(wide.vertices.len(), 2);
        let far = wide.ways.iter().find(|w| w.way == 14).unwrap();
        assert_eq!(far.points.len(), 2);
        assert!(far.points[1][0] > 500.0);
        assert!(intersection(&s, 99, 50.0).ways.is_empty());
    }

    #[test]
    fn trim_keeps_the_part_near_the_origin() {
        let line = [[-500.0, 0.0], [-100.0, 0.0], [-5.0, 0.0], [5.0, 0.0], [100.0, 0.0], [500.0, 0.0]];
        assert_eq!(trim_near(&line, 10.0), &line[1..5]);
        assert!(trim_near(&line[..2], 10.0).is_empty());
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    /// Residential roads over nodes given as (id, east, north) in ~10 m.
    fn store(nodes: &[(Id, f64, f64)], ways: &[(Id, &[Id])]) -> Store {
        let mut g = Graph::default();
        for &(id, x, y) in nodes {
            g.put(Entity::Node(Node { id, version: 1, lon: x * 1e-4, lat: y * 1e-4, tags: Tags::new() }));
        }
        for &(id, n) in ways {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.put(Entity::Way(Way { id, version: 1, nodes: n.to_vec(), tags }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn leg(s: &Store, node: Id, neighbour: Id) -> Leg {
        legs(s, node, 40.0).into_iter().find(|l| l.neighbour == neighbour).unwrap()
    }

    #[test]
    fn a_rule_on_an_unsplit_road_is_not_changed_from_the_diagram() {
        // 20 runs west (2) to east (3) through 1; 12 comes from the south (4).
        let mut s = store(&[(1, 0.0, 0.0), (2, -10.0, 0.0), (3, 10.0, 0.0), (4, 0.0, -10.0)], &[(20, &[2, 1, 3]), (12, &[4, 1])]);
        for kind in ["no_left_turn", "only_left_turn"] {
            let members = [(Kind::Way, 12, "from"), (Kind::Node, 1, "via"), (Kind::Way, 20, "to")]
                .map(|(kind, id, role)| Member { kind, id, role: role.into() })
                .to_vec();
            let tags = [("type", "restriction"), ("restriction", kind)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let rel = Relation { id: 90, version: 1, members, tags };
            s.commit("test", vec![(ERef::relation(90), Some(Entity::Relation(rel.clone())))]);
            let (from, east) = (leg(&s, 1, 4), leg(&s, 1, 3));
            assert!(cycle(&mut s, 1, &from, &east).unwrap_err().starts_with("Split this road here first"), "{kind}");
            assert_eq!(s.cur.relations[&90], rel);
        }
    }

    #[test]
    fn a_road_that_also_passes_the_junction_is_split_before_a_new_rule() {
        // A cul-de-sac with a loop drawn as one way: 2 → N(1) → 3 → 4 → 5 → N,
        // and another road from 6 meeting it at N.
        let nodes = [(1, 0.0, 0.0), (2, -10.0, 0.0), (3, 5.0, 5.0), (4, 10.0, 0.0), (5, 5.0, -5.0), (6, 0.0, -10.0)];
        for arm in [5, 3, 2] {
            let mut s = store(&nodes, &[(20, &[2, 1, 3, 4, 5, 1]), (12, &[6, 1])]);
            let (from, to) = (leg(&s, 1, 6), leg(&s, 1, arm));
            assert!(to.through, "arm {arm}");
            cycle(&mut s, 1, &from, &to).unwrap();
            for w in s.cur.ways.values() {
                assert!(!w.nodes[1..w.nodes.len() - 1].contains(&1), "still through: {:?}", w.nodes);
            }
            // The loop's two arms are two roads now: the rule is on one.
            if arm != 2 {
                let (from, rest) = (leg(&s, 1, 6), leg(&s, 1, 8 - arm));
                assert_eq!(junction_turn(&s, 1, &rules(&s, 1), &from, &rest), Turn::Allowed, "arm {arm}");
            }
            let other = if arm == 2 { 3 } else { 2 };
            let (from, other) = (leg(&s, 1, 6), leg(&s, 1, other));
            assert_eq!(junction_turn(&s, 1, &rules(&s, 1), &from, &other), Turn::Allowed, "arm {arm}");
            s.undo();
            assert_eq!(s.cur.ways.len(), 2, "one undo step");
        }
    }
}

#[cfg(test)]
mod loop_rule_tests {
    use super::*;

    const NODES: [(Id, f64, f64); 7] = [(1, 0.0, 0.0), (2, -10.0, 0.0), (3, 5.0, 5.0), (4, 10.0, 0.0), (5, 5.0, -5.0), (6, 0.0, -2.0), (7, 0.0, -12.0)];

    fn store(ways: &[(Id, &[Id])], loop_tags: &[(&str, &str)]) -> Store {
        let mut g = Graph::default();
        for (id, x, y) in NODES {
            g.put(Entity::Node(Node { id, version: 1, lon: x * 1e-4, lat: y * 1e-4, tags: Tags::new() }));
        }
        for &(id, n) in ways {
            let mut tags: Tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            if id == 20 {
                tags.extend(loop_tags.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            }
            g.put(Entity::Way(Way { id, version: 1, nodes: n.to_vec(), tags }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn leg(s: &Store, node: Id, neighbour: Id) -> Leg {
        legs(s, node, 40.0).into_iter().find(|l| l.neighbour == neighbour).unwrap()
    }

    fn turn_to(s: &Store, arm: Id) -> Turn {
        junction_turn(s, 1, &rules(s, 1), &leg(s, 1, 6), &leg(s, 1, arm))
    }

    #[test]
    fn a_rule_on_one_arm_of_a_loop_leaves_the_other() {
        for way in [&[2, 1, 3, 4, 5, 1][..], &[1, 3, 4, 5, 1]] {
            for (arm, other) in [(5, 3), (3, 5)] {
                let mut s = store(&[(20, way), (12, &[6, 1])], &[]);
                let before = s.cur.ways.clone();
                let (from, to) = (leg(&s, 1, 6), leg(&s, 1, arm));
                cycle(&mut s, 1, &from, &to).unwrap();
                assert!(matches!(turn_to(&s, arm), Turn::No(_)), "{way:?} arm {arm}");
                assert_eq!(turn_to(&s, other), Turn::Allowed, "{way:?} arm {arm}");
                assert_eq!(s.undo.len(), 1);
                s.undo();
                assert_eq!(s.cur.ways, before);
            }
        }
    }

    #[test]
    fn a_one_way_loop_and_a_roundabout_arent_cut() {
        for tags in [&[("oneway", "yes")][..], &[("junction", "roundabout")]] {
            let mut s = store(&[(20, &[1, 3, 4, 5, 1]), (12, &[6, 1])], tags);
            let (from, to) = (leg(&s, 1, 6), leg(&s, 1, 3));
            cycle(&mut s, 1, &from, &to).unwrap();
            assert_eq!(s.cur.ways.len(), 2, "{tags:?}");
        }
    }

    #[test]
    fn a_rule_through_a_via_way_cuts_a_loop_too() {
        // 7 → 6, then the via way 6 → 1 to the loop at 1; and back again.
        for arm in [3, 5] {
            let mut s = store(&[(20, &[1, 3, 4, 5, 1]), (12, &[6, 1]), (13, &[7, 6])], &[]);
            let from = leg(&s, 6, 7);
            let far = far_legs(&s, 6, 1, 40.0, &[]).into_iter().find(|f| f.leg.neighbour == arm).unwrap();
            cycle_via(&mut s, 6, &from, &far).unwrap();
            assert_eq!(s.cur.ways.len(), 4, "arm {arm}");
            assert_eq!(s.undo.len(), 1);
            let to = s.cur.relations.values().next().unwrap().members.iter().find(|m| m.role == "to").unwrap().id;
            assert!(s.cur.ways[&to].nodes.contains(&arm), "arm {arm}");
        }
    }
}

#[cfg(test)]
mod turn_fix_tests {
    use super::*;

    fn store(nodes: &[(Id, f64, f64)], ways: &[(Id, &[Id], &[(&str, &str)])]) -> Store {
        let mut g = Graph::default();
        for &(id, lon, lat) in nodes {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        for &(id, n, t) in ways {
            let tags = t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            g.put(Entity::Way(Way { id, version: 1, nodes: n.to_vec(), tags }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn leg(s: &Store, node: Id, way: Id, neighbour: Id) -> Leg {
        legs(s, node, 30.0).into_iter().find(|l| l.way == way && l.neighbour == neighbour).unwrap()
    }

    #[test]
    fn the_rule_stays_on_its_own_road_where_two_share_a_segment() {
        let mut s = store(
            &[(1, -2.4496870, 52.6801063), (2, -2.4498482, 52.6803193), (3, -2.4499779, 52.6802176), (5, -2.4498323, 52.6803154)],
            &[(1, &[1, 3], &[("highway", "motorway")]), (2, &[5, 2, 3, 1], &[("highway", "service")])],
        );
        let n = s.insert_node(2, 2, -2.45, 52.6804744).unwrap();
        let l = leg(&s, n, 2, 1);
        assert!(l.through, "the road is split to add the rule");
        cycle(&mut s, n, &l, &l).unwrap();
        let rule = s.cur.relations.values().next().unwrap();
        for m in rule.members.iter().filter(|m| m.kind == Kind::Way) {
            assert_eq!(s.cur.ways[&m.id].tags["highway"], "service", "{}", m.role);
        }
    }

    #[test]
    fn a_turn_refused_after_splitting_keeps_redo() {
        // The road loops through node 1 twice, so no split gives it legs.
        let mut s = store(
            &[(1, 0.0, 0.0), (2, -0.001, 0.0), (3, 0.0, 0.001), (4, 0.001, 0.0)],
            &[(2, &[2, 1, 3, 1, 4, 1], &[("highway", "primary"), ("oneway", "yes")])],
        );
        s.add_node(1.0, 1.0, Tags::new());
        s.undo();
        let before = s.cur.ways.clone();
        let (from, to) = (leg(&s, 1, 2, 2), leg(&s, 1, 2, 3));
        assert_eq!(cycle(&mut s, 1, &from, &to), Err("Could not find the roads after splitting".into()));
        assert_eq!((s.undo.len(), s.redo.len()), (0, 1));
        assert_eq!(s.cur.ways, before);
    }

    /// Adds a relation with these relation members.
    fn holder(s: &mut Store, members: &[Id]) -> Id {
        let id = s.new_id();
        let members = members.iter().map(|&m| Member { kind: Kind::Relation, id: m, role: String::new() }).collect();
        s.commit("hold", vec![(ERef::relation(id), Some(Entity::Relation(Relation { id, version: 0, members, tags: Tags::new() })))]);
        id
    }

    fn cross() -> Store {
        let road: &[(&str, &str)] = &[("highway", "residential")];
        store(
            &[(1, 0.0, 0.0), (2, -0.001, 0.0), (3, 0.001, 0.0), (4, 0.0, -0.001)],
            &[(10, &[2, 1], road), (11, &[1, 3], road), (12, &[4, 1], road)],
        )
    }

    #[test]
    fn a_rule_turned_off_leaves_the_relations_that_held_it() {
        let mut s = cross();
        let (from, to) = (leg(&s, 1, 10, 2), leg(&s, 1, 11, 3));
        cycle(&mut s, 1, &from, &to).unwrap();
        let rule = *s.cur.relations.keys().next().unwrap();
        let other = holder(&mut s, &[rule, -100]);
        let only_rule = holder(&mut s, &[rule]);
        cycle(&mut s, 1, &from, &to).unwrap();
        cycle(&mut s, 1, &from, &to).unwrap();
        assert!(!s.cur.relations.contains_key(&rule));
        assert_eq!(s.cur.relations[&other].members.iter().map(|m| m.id).collect::<Vec<_>>(), [-100]);
        assert!(!s.cur.relations.contains_key(&only_rule), "left with no members");
        s.undo();
        assert_eq!(s.cur.relations[&other].members.len(), 2);
    }

    #[test]
    fn a_rule_an_only_rule_replaces_leaves_them_too() {
        let mut s = cross();
        let (from, a, b) = (leg(&s, 1, 10, 2), leg(&s, 1, 11, 3), leg(&s, 1, 12, 4));
        cycle(&mut s, 1, &from, &a).unwrap();
        cycle(&mut s, 1, &from, &b).unwrap();
        let replaced = s.cur.relations.values().find(|r| r.members.iter().any(|m| m.id == 12)).unwrap().id;
        let other = holder(&mut s, &[replaced, -100]);
        cycle(&mut s, 1, &from, &a).unwrap();
        assert!(!s.cur.relations.contains_key(&replaced));
        assert_eq!(s.cur.relations[&other].members.len(), 1);
    }

    #[test]
    fn a_via_way_rule_turned_off_leaves_them_too() {
        let road: &[(&str, &str)] = &[("highway", "residential")];
        let mut s = store(
            &[(1, 0.0, 0.0), (2, -0.001, 0.0), (6, 0.0001, 0.0), (7, 0.0001, 0.001)],
            &[(10, &[2, 1], road), (11, &[1, 6], road), (12, &[6, 7], road)],
        );
        let from = leg(&s, 1, 10, 2);
        let far = far_legs(&s, 1, 11, 40.0, &[]).remove(0);
        cycle_via(&mut s, 1, &from, &far).unwrap();
        let rule = *s.cur.relations.keys().next().unwrap();
        let other = holder(&mut s, &[rule, -100]);
        cycle_via(&mut s, 1, &from, &far).unwrap();
        cycle_via(&mut s, 1, &from, &far).unwrap();
        assert!(!s.cur.relations.contains_key(&rule));
        assert_eq!(s.cur.relations[&other].members.len(), 1);
    }
}
