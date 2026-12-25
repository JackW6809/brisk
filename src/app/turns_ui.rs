//! The "Turn restrictions" section for a junction node: a small north-up
//! diagram of the roads that meet there. Click a road to pick where traffic
//! comes from, then click a turn marker to cycle it (allowed → not allowed
//! → only this turn → allowed).
//!
//! With "Via" set to one or two roads, the diagram also shows the roads
//! beyond short links (a dual carriageway's gap, a slip road...) and their
//! turns, which become restrictions with via ways.

use super::*;
use crate::turns::{self, FarLeg, Leg, Turn};
use egui::{vec2, RichText};

/// How far each road is drawn from the junction, in metres.
const REACH: f64 = 40.0;
/// How far roads beyond a via way are drawn, in metres.
const FAR_REACH: f64 = 25.0;
/// The diagram's height, as in iD's restriction editor.
const BOX_HEIGHT: f32 = 370.0;
/// How far from the road a turn marker sits, in points.
const MARK_AT: f32 = 60.0;

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const RED: Color32 = Color32::from_rgb(214, 54, 54);
const BLUE: Color32 = Color32::from_rgb(40, 110, 215);
const GREY: Color32 = Color32::from_rgb(150, 150, 150);

/// How wide the outline of a road in the preview is, in points (iD's).
const HALO_WIDTH: f32 = 25.0;

/// An outline colour for a turn's state, as iD's: see-through (0.7).
fn halo_colour(t: &Turn) -> Color32 {
    let (r, g, b) = match t {
        Turn::Allowed => (0x55, 0xbb, 0x33),
        Turn::No(_) => (0xdd, 0x55, 0x33),
        Turn::Only(_) => (0x66, 0x88, 0xff),
        Turn::Implied(_) => (0x77, 0x77, 0x77),
    };
    Color32::from_rgba_unmultiplied(r, g, b, 178)
}

/// The outline of the road the turns start from: iD's grey.
fn from_halo() -> Color32 {
    Color32::from_rgba_unmultiplied(0x77, 0x77, 0x77, 178)
}

/// The colour of a turn's state, for markers.
fn state_colour(t: &Turn) -> Color32 {
    match t {
        Turn::Allowed => GREEN,
        Turn::No(_) => RED,
        Turn::Only(_) => BLUE,
        Turn::Implied(_) => GREY,
    }
}

/// How a road is drawn: the map's colours, with iD's widths.
struct Look {
    casing: Color32,
    fill: Color32,
    casing_w: f32,
    fill_w: f32,
    rank: i32,
}

fn look(tags: &crate::osm::model::Tags) -> Look {
    let st = crate::style::way_style(tags);
    let rgb = |c: u32| Color32::from_rgba_unmultiplied(c as u8, (c >> 8) as u8, (c >> 16) as u8, (c >> 24) as u8);
    // iD's css/30_highways.css at normal zoom.
    let (casing_w, fill_w) = match tags.get("highway").map(String::as_str) {
        Some("service") if tags.get("service").is_some_and(|s| s == "driveway") => (6.25, 4.25),
        Some(
            "living_street" | "bus_guideway" | "service" | "track" | "road" | "motorway_link" | "trunk_link" | "primary_link" | "secondary_link"
            | "tertiary_link",
        ) => (7.0, 5.0),
        Some("path" | "footway" | "cycleway" | "bridleway" | "corridor" | "ladder" | "via_ferrata" | "steps") => (5.0, 3.0),
        _ => (10.0, 8.0),
    };
    Look {
        casing: st.casing.map_or(Color32::from_gray(150), |p| rgb(p.color)),
        fill: rgb(st.stroke.color),
        casing_w,
        fill_w,
        rank: st.rank,
    }
}

/// Where arrows go along a polyline: one every `spacing` points, the first
/// `first` along, each with the way the line heads there. Only those inside
/// `rect` are made, however long the line runs on beyond it.
fn arrow_spots(pts: &[Pos2], rect: Rect, first: f32, spacing: f32) -> Vec<(Pos2, egui::Vec2)> {
    let mut out = Vec::new();
    let mut walked = 0.0_f32;
    for w in pts.windows(2) {
        let delta = w[1] - w[0];
        let len = delta.length();
        if len <= 0.0 {
            continue;
        }
        // The part of this segment inside the rect (Liang-Barsky).
        let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
        for (p, q) in [
            (-delta.x, w[0].x - rect.min.x),
            (delta.x, rect.max.x - w[0].x),
            (-delta.y, w[0].y - rect.min.y),
            (delta.y, rect.max.y - w[0].y),
        ] {
            if p == 0.0 {
                if q < 0.0 {
                    t1 = -1.0;
                }
            } else {
                let t = q / p;
                if p < 0.0 { t0 = t0.max(t) } else { t1 = t1.min(t) }
            }
        }
        if t0 <= t1 {
            let from = walked + t0 * len;
            let mut at = first + ((from - first) / spacing).ceil().max(0.0) * spacing;
            while at <= walked + t1 * len {
                out.push((w[0] + delta * ((at - walked) / len), delta / len));
                at += spacing;
            }
        }
        walked += len;
    }
    out
}

/// Small arrows along a one-way road, `forward` along the points or back.
fn arrows(painter: &egui::Painter, pts: &[Pos2], forward: bool, road: Color32, rect: Rect) {
    let lum = 0.3 * road.r() as f32 + 0.59 * road.g() as f32 + 0.11 * road.b() as f32;
    let colour = if lum > 150.0 { Color32::from_gray(70) } else { Color32::from_gray(240) };
    for (p, d) in arrow_spots(pts, rect, 12.0, 25.0) {
        let d = if forward { d } else { -d };
        let n = vec2(-d.y, d.x);
        painter.add(egui::Shape::convex_polygon(vec![p + d * 2.5, p - d * 2.0 + n * 2.0, p - d * 2.0 - n * 2.0], colour, Stroke::NONE));
    }
}

/// The point `px` along a polyline (or its end), and the way it heads.
fn along(pts: &[Pos2], px: f32) -> (Pos2, egui::Vec2) {
    let mut want = px;
    for w in pts.windows(2) {
        let d = (w[1] - w[0]).length();
        if d > 0.0 && want <= d {
            return (w[0] + (w[1] - w[0]) * (want / d), (w[1] - w[0]) / d);
        }
        want -= d;
    }
    let n = pts.len();
    (pts[n - 1], (pts[n - 1] - pts[n - 2]).normalized())
}

fn dist_to_polyline(p: Pos2, pts: &[Pos2]) -> f32 {
    pts.windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let ab = b - a;
            let t = if ab.length_sq() > 0.0 { ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
            (p - (a + ab * t)).length()
        })
        .fold(f32::INFINITY, f32::min)
}

/// The other roads that run along the same stretch as `road`, from the
/// junction to `neighbour`.
fn roads_beside(legs: &[Leg], neighbour: Id, road: Id) -> Vec<Id> {
    legs.iter().filter(|l| l.neighbour == neighbour && l.way != road).map(|l| l.way).collect()
}

/// Turn markers on the same spot (roads sharing a stretch) are one to the
/// eye: keeps the one with the lowest `rank`, which is then the one drawn,
/// named and clicked.
fn one_per_spot<K: Ord>(markers: &mut Vec<(usize, Pos2, Turn)>, rank: impl Fn(&(usize, Pos2, Turn)) -> K) {
    let mut order: Vec<usize> = (0..markers.len()).collect();
    order.sort_by_key(|&i| rank(&markers[i]));
    let mut kept: Vec<usize> = Vec::new();
    for i in order {
        if !kept.iter().any(|&k| (markers[k].1 - markers[i].1).length() < 1.0) {
            kept.push(i);
        }
    }
    let mut i = 0;
    markers.retain(|_| {
        i += 1;
        kept.contains(&(i - 1))
    });
}

/// How old a road is, for choosing between two: loaded ones come before new
/// ones, then the earlier made.
fn age(way: Id) -> (bool, u64) {
    (way < 0, way.unsigned_abs())
}

/// What a turn is called, from the rule iD would infer for it (`via_way`:
/// through via ways, where a U-turn is judged more widely).
fn turn_name(from: &Leg, to: &Leg, via_way: bool) -> &'static str {
    let kind = if via_way { turns::infer_via(from, to) } else { turns::infer(from, to) };
    match kind {
        "no_u_turn" => "U-turn",
        "no_left_turn" => "Left turn",
        "no_right_turn" => "Right turn",
        _ => "Straight on",
    }
}

/// The leg the turns start from: the chosen road's, by the node next along
/// it. If that road no longer has it (undone, say), the only road left that
/// does, not counting those in `beside`, which ran along the same stretch
/// when the road was chosen and so weren't the choice. With no road chosen,
/// any.
fn from_leg(legs: &[Leg], neighbour: Id, road: Option<Id>, beside: &[Id]) -> Option<usize> {
    let here: Vec<usize> = (0..legs.len()).filter(|&i| legs[i].neighbour == neighbour).collect();
    let found = match road {
        Some(road) => here.iter().copied().find(|&i| legs[i].way == road).or_else(|| {
            let left: Vec<usize> = here.iter().copied().filter(|&i| !beside.contains(&legs[i].way)).collect();
            left.first().copied().filter(|_| left.len() == 1)
        }),
        None => here.iter().copied().find(|&i| legs[i].can_enter),
    };
    found.filter(|&i| legs[i].can_enter)
}

impl App {
    /// True when `node` joins two or more roads that turn rules apply to.
    pub(super) fn is_junction(&self, node: Id) -> bool {
        let mut ways: Vec<Id> = self
            .store
            .parent_ways(node)
            .iter()
            .copied()
            .filter(|w| self.store.cur.ways.get(w).is_some_and(|w| turns::routable(&w.tags)))
            .collect();
        ways.sort_unstable();
        ways.dedup();
        ways.len() >= 2
    }

    pub(super) fn turns_ui(&mut self, ui: &mut egui::Ui, node: Id) {
        let legs = turns::legs(&self.store, node, REACH);
        if legs.len() < 2 {
            return;
        }
        let rules = turns::rules(&self.store, node);
        let way_rules = turns::way_rules(&self.store, node);
        if self.turn_from.is_some_and(|(n, ..)| n != node) {
            self.turn_from = None;
        }
        let from_idx = self.turn_from.and_then(|(_, nb, road)| from_leg(&legs, nb, road, &self.turn_beside));
        let far: Vec<FarLeg> = turns::shown_far_legs(&self.store, node, self.turn_via, FAR_REACH, &way_rules, from_idx.map(|i| legs[i].way));
        let count = rules.len() + way_rules.len();
        let header = if count == 0 { "Turn restrictions".to_string() } else { format!("Turn restrictions ({count})") };
        let mut action: Option<(usize, usize)> = None;
        let mut far_action: Option<usize> = None;
        let mut via_pick = self.turn_via;
        let mut pick_from: Option<usize> = None;
        let mut select: Option<ERef> = None;
        let mut fitted = ([0.0; 2], 0.0);
        egui::CollapsingHeader::new(RichText::new(header).strong()).default_open(true).show(ui, |ui| {
            let w = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(vec2(w, BOX_HEIGHT), Sense::click());
            let painter = ui.painter_at(rect);
            let dark = ui.visuals().dark_mode;
            painter.rect_filled(rect, 6.0, Color32::from_gray(if dark { 52 } else { 236 }));
            // Zoom as iD does: map zoom 22, or out to fit the key vertices
            // (the junction and the nearby nodes where roads meet), centred on
            // them. There is no text over the box, so no room is kept at its top.
            let around = turns::intersection(&self.store, node, turns::INTERSECTION_DIST);
            let (lo, hi) = around.vertices.iter().fold(([f64::MAX; 2], [f64::MIN; 2]), |(lo, hi), (_, p)| {
                ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])
            });
            let (lo, hi) = if around.vertices.is_empty() { ([0.0; 2], [0.0; 2]) } else { (lo, hi) };
            let mut mid = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
            let lat = self.store.cur.nodes.get(&node).map_or(0.0, |n| n.lat);
            // Points per ground metre at zoom 22 (a 256-point tile at zoom 0).
            let at22 = 256.0 * 4_194_304.0 / (40_075_016.686 * crate::geo::ground_factor(lat));
            let mut zoom_out = 0.0f64;
            if around.vertices.len() > 1 {
                let h_pad = (w as f64 * 0.4).clamp(110.0, 160.0);
                let h_factor = (hi[0] - lo[0]) * at22 / (w as f64 - h_pad).max(1.0);
                let v_factor = (hi[1] - lo[1]) * at22 / (BOX_HEIGHT as f64 - 160.0);
                zoom_out = h_factor.log2().max(v_factor.log2()).max(0.0);
            }
            // A click here may add a junction nearby (a loop it cuts): the
            // picture stays as it was until something else changes the map.
            if let Some((_, _, m, z)) = self.turn_view.filter(|v| (v.0, v.1) == (node, self.store.revision)) {
                (mid, zoom_out) = (m, z);
            }
            fitted = (mid, zoom_out);
            let scale = (at22 / 2f64.powf(zoom_out)) as f32;
            let to_screen = |pts: &[[f64; 2]]| -> Vec<Pos2> {
                pts.iter().map(|p| rect.center() + vec2((p[0] - mid[0]) as f32 * scale, -(p[1] - mid[1]) as f32 * scale)).collect()
            };
            let c = to_screen(&[[0.0, 0.0]])[0];
            let screen: Vec<Vec<Pos2>> = legs.iter().map(|l| to_screen(&l.points)).collect();
            let far_screen: Vec<Vec<Pos2>> = far.iter().map(|f| to_screen(&f.leg.points)).collect();
            let via_screen: Vec<Vec<Pos2>> = far.iter().map(|f| to_screen(&f.via_points)).collect();
            let hover = resp.hover_pos();
            let painter = painter.with_clip_rect(rect.shrink(2.0));

            // A far marker beyond the box (a rule through a long via way)
            // is pinned to its edge, on the line from the junction.
            let inner = rect.shrink(14.0);
            let pin = |p: Pos2| -> Pos2 {
                if inner.contains(p) || !inner.contains(c) {
                    return p;
                }
                let d = p - c;
                let reach = |d: f32, lo: f32, hi: f32, from: f32| {
                    if d > 0.0 { (hi - from) / d } else if d < 0.0 { (lo - from) / d } else { f32::INFINITY }
                };
                let t = reach(d.x, inner.min.x, inner.max.x, c.x).min(reach(d.y, inner.min.y, inner.max.y, c.y)).min(1.0);
                c + d * t
            };
            // Turn markers for the chosen road.
            let mut markers: Vec<(usize, Pos2, Turn)> = Vec::new();
            if let Some(f) = from_idx {
                for (t, l) in legs.iter().enumerate() {
                    if !l.can_exit {
                        continue;
                    }
                    // A U-turn marker sits beside the road it turns back onto.
                    // Each marker stays on its road and inside the box: nearer
                    // the junction where the box is tight, else pinned.
                    let at = |px: f32| {
                        if t == f {
                            let (p, d) = along(&screen[t], px * 0.7);
                            p + vec2(-d.y, d.x) * 20.0
                        } else {
                            along(&screen[t], px).0
                        }
                    };
                    let p = [MARK_AT, 48.0, 36.0, 24.0, 14.0].into_iter().map(at).find(|p| inner.contains(*p)).unwrap_or_else(|| pin(at(14.0)));
                    markers.push((t, p, turns::junction_turn(&self.store, node, &rules, &legs[f], l)));
                }
                // On one spot, a turn with a rule of its own, else the
                // oldest road, so a split's new half doesn't take over.
                one_per_spot(&mut markers, |m| (!matches!(m.2, Turn::No(_) | Turn::Only(_)), age(legs[m.0].way)));
            }
            // Turns through via ways: not back along the road we came from.
            let mut far_markers: Vec<(usize, Pos2, Turn)> = Vec::new();
            if let Some(f) = from_idx {
                let mut todo: Vec<(usize, Turn, bool)> = far
                    .iter()
                    .enumerate()
                    .filter(|(_, fl)| !fl.via.contains(&legs[f].way))
                    .map(|(i, fl)| {
                        let state = turns::via_turn(&self.store, node, &legs[f], fl);
                        let ruled = way_rules.iter().any(|r| {
                            r.from == legs[f].way && r.to == fl.leg.way && turns::same_ways(&r.via, &fl.via)
                        });
                        (i, state, ruled)
                    })
                    .collect();
                // Spots are given out by where the roads run alone, so a click
                // (which may make a rule, or split a road and give it a new
                // id) moves no marker.
                let run = |i: usize| (&far[i].via_points, &far[i].leg.points);
                todo.sort_by(|a, b| run(a.0).partial_cmp(&run(b.0)).unwrap_or(std::cmp::Ordering::Equal));
                let mut taken: Vec<Pos2> = markers.iter().map(|m| m.1).collect();
                let mut given: Vec<(usize, Option<Pos2>)> = Vec::new();
                for (i, state, ruled) in todo {
                    // Leave room around the other markers: slide along the
                    // road to a free spot. Roads that run the same way share
                    // one. A restriction keeps its marker even where none is
                    // free; a plain turn is left out.
                    let spot = given.iter().find(|g| run(g.0) == run(i)).map(|g| g.1).unwrap_or_else(|| {
                        let free = |p: Pos2| !taken.iter().any(|q| (*q - p).length() < 24.0);
                        let spot = [60.0, 80.0, 40.0, 100.0, 25.0, 120.0].into_iter().map(|t| pin(along(&far_screen[i], t).0)).find(|p| free(*p));
                        taken.extend(spot);
                        given.push((i, spot));
                        spot
                    });
                    match spot.or_else(|| ruled.then(|| pin(along(&far_screen[i], MARK_AT).0))) {
                        Some(p) => far_markers.push((i, p, state)),
                        None => continue,
                    }
                }
                // Turns that share a spot, or fall back onto one: as above.
                one_per_spot(&mut far_markers, |m| (!matches!(m.2, Turn::No(_) | Turn::Only(_)), age(far[m.0].leg.way)));
            }
            // The nearest marker under the pointer, of either kind.
            let nearest = |list: &[(usize, Pos2, Turn)]| -> Option<((usize, Pos2, Turn), f32)> {
                hover.and_then(|h| list.iter().map(|m| (*m, (m.1 - h).length())).filter(|(_, d)| *d < 12.0).min_by(|a, b| a.1.total_cmp(&b.1)))
            };
            let (near, near_far) = (nearest(&markers), nearest(&far_markers));
            let far_wins = match (near, near_far) {
                (Some(a), Some(b)) => b.1 < a.1,
                (None, Some(_)) => true,
                _ => false,
            };
            let hovered_far = near_far.filter(|_| far_wins).map(|(m, _)| m);
            let hovered_marker = near.filter(|_| !far_wins).map(|(m, _)| m);
            let near_leg = hover.and_then(|h| {
                (0..legs.len())
                    .map(|i| (i, dist_to_polyline(h, &screen[i])))
                    .filter(|(_, d)| *d < 12.0)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(i, _)| i)
            });
            // Hovering a road we could start from (not over a marker) previews
            // its turns as coloured outlines on the roads it turns onto.
            let preview = near_leg.filter(|&i| legs[i].can_enter && Some(i) != from_idx && hovered_marker.is_none() && hovered_far.is_none());
            let mut halos: Vec<(Vec<Pos2>, Color32)> = Vec::new();
            if let Some(f) = from_idx {
                halos.push((screen[f].clone(), from_halo()));
            }
            if let Some(h) = preview {
                halos.push((screen[h].clone(), from_halo()));
                for (t, l) in legs.iter().enumerate().filter(|(t, l)| *t != h && l.can_exit) {
                    halos.push((screen[t].clone(), halo_colour(&turns::junction_turn(&self.store, node, &rules, &legs[h], l))));
                }
                let beyond = turns::shown_far_legs(&self.store, node, self.turn_via, FAR_REACH, &way_rules, Some(legs[h].way));
                for fl in beyond.iter().filter(|fl| !fl.via.contains(&legs[h].way)) {
                    let c = halo_colour(&turns::via_turn(&self.store, node, &legs[h], fl));
                    halos.push((to_screen(&fl.via_points), c));
                    halos.push((to_screen(&fl.leg.points), c));
                }
            }
            // The intersection's roads, whole (cut to what the box can show).
            let keep = (rect.size().length() as f64 / 2.0) / scale as f64 + mid[0].hypot(mid[1]);
            let mut ctx: Vec<(Look, Vec<Pos2>, i8)> = around
                .ways
                .iter()
                .filter_map(|cw| {
                    let tags = &self.store.cur.ways.get(&cw.way)?.tags;
                    Some((look(tags), to_screen(turns::trim_near(&cw.points, keep)), turns::oneway_dir(tags)))
                })
                .collect();
            ctx.sort_by_key(|c| c.0.rank);
            // Outlines under the roads: the chosen road, and the previewed turns.
            for (pts, colour) in &halos {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(HALO_WIDTH, *colour)));
            }
            let way_look = |way: Id| self.store.cur.ways.get(&way).map_or_else(|| look(&Default::default()), |w| look(&w.tags));
            // Any road the walk missed (a rule's via way, say) is drawn too.
            let has = |way: Id| around.ways.iter().any(|cw| cw.way == way);
            let mut extra: Vec<(Look, Vec<Pos2>)> = Vec::new();
            let mut extra_arrows: Vec<(usize, bool)> = Vec::new();
            for (l, pts) in legs.iter().zip(&screen).filter(|(l, _)| !has(l.way)) {
                if l.oneway {
                    extra_arrows.push((extra.len(), !l.can_enter));
                }
                extra.push((way_look(l.way), pts.clone()));
            }
            for (i, f) in far.iter().enumerate() {
                if !has(f.leg.way) {
                    if f.leg.oneway {
                        extra_arrows.push((extra.len(), !f.leg.can_enter));
                    }
                    extra.push((way_look(f.leg.way), far_screen[i].clone()));
                }
                if f.via.iter().any(|v| !has(*v)) {
                    extra.push((way_look(f.via[0]), via_screen[i].clone()));
                }
            }
            for (lk, pts, _) in &ctx {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(lk.casing_w, lk.casing)));
            }
            for (lk, pts) in &extra {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(lk.casing_w, lk.casing)));
            }
            for (lk, pts, _) in &ctx {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(lk.fill_w, lk.fill)));
            }
            for (lk, pts) in &extra {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(lk.fill_w, lk.fill)));
            }
            // One-way arrows along the roads.
            for (lk, pts, dir) in &ctx {
                if *dir != 0 {
                    arrows(&painter, pts, *dir > 0, lk.fill, rect);
                }
            }
            for (i, forward) in extra_arrows {
                arrows(&painter, &extra[i].1, forward, extra[i].0.fill, rect);
            }
            // The key vertices, like the map's grey vertices.
            for (id, p) in &around.vertices {
                if *id != node {
                    painter.circle(to_screen(&[*p])[0], 2.5, Color32::from_gray(225), Stroke::new(1.0_f32, Color32::from_gray(110)));
                }
            }
            painter.circle(c, 5.0, Color32::WHITE, Stroke::new(2.0_f32, Color32::from_gray(60)));
            for pts in &far_screen {
                painter.circle(pts[0], 3.5, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(90)));
            }

            // Show the route of the hovered turn through its via ways.
            if let Some((i, _, _)) = hovered_far {
                let route = Stroke::new(4.0_f32, Color32::from_rgb(255, 170, 40));
                painter.add(egui::Shape::line(via_screen[i].clone(), route));
                painter.add(egui::Shape::line(far_screen[i].clone(), route));
            }
            let all = markers.iter().map(|m| (false, *m)).chain(far_markers.iter().map(|m| (true, *m)));
            for (is_far, (t, p, state)) in all.filter(|_| preview.is_none()) {
                let fill = state_colour(&state);
                let hovered = if is_far { hovered_far.is_some_and(|m| m.0 == t) } else { hovered_marker.is_some_and(|m| m.0 == t) };
                let r = if hovered { 12.0 } else { 10.0 };
                painter.circle(p, r, fill, Stroke::new(2.0_f32, Color32::WHITE));
                let s = Stroke::new(2.5_f32, Color32::WHITE);
                match state {
                    // A tick.
                    Turn::Allowed => {
                        painter.line_segment([p + vec2(-5.0, 0.0), p + vec2(-1.5, 4.0)], s);
                        painter.line_segment([p + vec2(-1.5, 4.0), p + vec2(5.0, -4.0)], s);
                    }
                    // A bar, as on a no-entry sign.
                    Turn::No(_) | Turn::Implied(_) => {
                        painter.line_segment([p + vec2(-5.5, 0.0), p + vec2(5.5, 0.0)], s);
                    }
                    // An arrow pointing out along the road.
                    Turn::Only(_) => {
                        let (_, d) = if is_far { along(&far_screen[t], MARK_AT) } else { along(&screen[t], MARK_AT) };
                        let d = if !is_far && Some(t) == from_idx { -d } else { d };
                        let n = vec2(-d.y, d.x);
                        painter.line_segment([p - d * 5.0, p + d * 5.0], s);
                        painter.line_segment([p + d * 5.0, p + d * 1.0 + n * 4.0], s);
                        painter.line_segment([p + d * 5.0, p + d * 1.0 - n * 4.0], s);
                    }
                }
            }

            // Hover text and clicks.
            if let (Some((i, _, state)), Some(f)) = (hovered_far, from_idx) {
                let (from, fl) = (&legs[f], &far[i]);
                let via: Vec<String> = fl.via.iter().filter_map(|v| self.store.cur.ways.get(v)).map(crate::validate::describe_way).collect();
                let (now, next) = match state {
                    Turn::Allowed => ("allowed", "Click to forbid it."),
                    Turn::No(_) => ("not allowed", "Click to make it the only way on from the via road."),
                    Turn::Only(_) => ("the only way on from the via road", "Click to allow it again."),
                    Turn::Implied(_) => ("not allowed, because of another restriction", "Change that one to change this."),
                };
                resp.clone().on_hover_text(format!(
                    "{} from {} via {} onto {}: {now}.\n{next}",
                    turn_name(from, &fl.leg, true),
                    from.name,
                    via.join(", "),
                    fl.leg.name
                ));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    far_action = Some(i);
                }
            } else if let (Some((t, _, state)), Some(f)) = (hovered_marker, from_idx) {
                let (from, to) = (&legs[f], &legs[t]);
                let what = turn_name(from, to, false);
                let (now, next) = match state {
                    Turn::Allowed => ("allowed", "Click to forbid it."),
                    Turn::No(_) => ("not allowed", "Click to make it the only turn allowed."),
                    Turn::Only(_) => ("the only turn allowed", "Click to allow every turn again."),
                    Turn::Implied(_) => ("not allowed, because another turn is the only one allowed", "Click that turn to change it."),
                };
                resp.clone().on_hover_text(format!("{what} from {} onto {}: {now}.\n{next}", from.name, to.name));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    action = Some((f, t));
                }
            } else if let Some(i) = near_leg {
                let l = &legs[i];
                let tip = if l.can_enter {
                    format!("{}\nClick to show the turns from this road.", l.name)
                } else {
                    format!("{}\nOne-way away from the junction: no turns start here.", l.name)
                };
                resp.clone().on_hover_text(tip);
                if l.can_enter {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        pick_from = Some(i);
                    }
                }
            } else if resp.clicked() {
                self.turn_from = None;
            }

            // Legend and help.
            ui.horizontal_wrapped(|ui| {
                for (colour, label) in [(GREEN, "allowed"), (RED, "not allowed"), (BLUE, "only turn"), (GREY, "blocked by an only turn")] {
                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 6.0, colour);
                    ui.small(label);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.small("Via:");
                for (n, label, tip) in [
                    (0, "Junction", "Turns at this junction only"),
                    (1, "Up to 1 road", "Also turns through one short road beyond the junction (a via way), e.g. across a dual carriageway"),
                    (2, "Up to 2 roads", "Also turns through up to two short roads beyond the junction"),
                ] {
                    ui.selectable_value(&mut via_pick, n, RichText::new(label).small()).on_hover_text(tip);
                }
            });
            match from_idx {
                None => ui.small("Click a road to see the turns from it."),
                Some(f) => ui.small(format!("From {}. Click a turn to change it.", legs[f].name)),
            };
            if count > 0 {
                ui.add_space(4.0);
                let name = |id: Id| self.store.cur.ways.get(&id).map_or(format!("way {id}"), crate::validate::describe_way);
                let lines = rules
                    .iter()
                    .map(|r| (r.id, format!("{}: {} to {}", turns::kind_label(&r.kind), name(r.from), name(r.to))))
                    .chain(way_rules.iter().map(|r| {
                        let via: Vec<String> = r.via.iter().map(|v| name(*v)).collect();
                        (r.id, format!("{}: {} via {} to {}", turns::kind_label(&r.kind), name(r.from), via.join(", "), name(r.to)))
                    }));
                for (id, text) in lines {
                    if ui.link(text).on_hover_text("Select the restriction relation").clicked() {
                        select = Some(ERef::relation(id));
                    }
                }
            }
        });

        self.turn_via = via_pick;
        if let (Some(i), Some(f)) = (far_action, from_idx) {
            self.cycle_turn(|store| turns::cycle_via(store, node, &legs[f], &far[i]));
        }
        if let Some(i) = pick_from {
            self.turn_from = Some((node, legs[i].neighbour, Some(legs[i].way)));
            self.turn_beside = roads_beside(&legs, legs[i].neighbour, legs[i].way);
            self.turn_chosen = vec![legs[i].way];
        }
        if let Some((f, t)) = action {
            self.cycle_turn(|store| turns::cycle(store, node, &legs[f], &legs[t]));
        }
        if far_action.is_some() || action.is_some() {
            self.turn_view = Some((node, self.store.revision, fitted.0, fitted.1));
        }
        if let Some(r) = select {
            self.selected = Some(r);
        }
    }

    /// What a click on a turn in the diagram changes. The status line says
    /// what happened.
    fn cycle_turn(&mut self, cycle: impl FnOnce(&mut crate::osm::Store) -> Result<String, String>) {
        if !self.can_edit() {
            return;
        }
        self.status = match cycle(&mut self.store) {
            Ok(s) => {
                // A new rule may have split the "from" road: go on from the
                // part the rule is on.
                let road = self.store.undo.last().and_then(|e| {
                    e.changes.iter().find_map(|c| match c {
                        (_, None, Some(Entity::Relation(r))) => r.members.iter().find(|m| m.role == "from").map(|m| m.id),
                        _ => None,
                    })
                });
                if let (Some(from), Some(road)) = (&mut self.turn_from, road) {
                    // Added to, as an undo gives roads their old ids back;
                    // never a road that was itself the choice.
                    self.turn_chosen.extend(from.2.into_iter().chain([road]));
                    from.2 = Some(road);
                    self.turn_beside.extend(roads_beside(&turns::legs(&self.store, from.0, 1.0), from.1, road));
                    self.turn_beside.retain(|w| !self.turn_chosen.contains(w));
                }
                s
            }
            Err(e) => e,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_are_only_made_inside_the_box() {
        let rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 100.0));
        // A line 17,000 points long that crosses the box.
        let line = [pos2(-8000.0, 50.0), pos2(9000.0, 50.0)];
        let spots = arrow_spots(&line, rect, 12.0, 25.0);
        assert!(!spots.is_empty() && spots.len() <= 13, "{}", spots.len());
        assert!(spots.iter().all(|(p, d)| rect.contains(*p) && (*d - vec2(1.0, 0.0)).length() < 1e-4));
        // The spacing carries on from the line's start: 12 + 25k.
        assert!(spots.iter().all(|(p, _)| ((p.x + 8000.0 - 12.0) / 25.0).fract().abs() < 1e-2 || ((p.x + 8000.0 - 12.0) / 25.0).fract() > 0.99));
        // A line that misses the box has none.
        assert!(arrow_spots(&[pos2(-500.0, 500.0), pos2(500.0, 500.0)], rect, 12.0, 25.0).is_empty());
        // Phase carries across bends.
        let bent = [pos2(0.0, 10.0), pos2(30.0, 10.0), pos2(30.0, 90.0)];
        let xs: Vec<Pos2> = arrow_spots(&bent, rect, 12.0, 25.0).into_iter().map(|s| s.0).collect();
        assert_eq!(xs, vec![pos2(12.0, 10.0), pos2(30.0, 17.0), pos2(30.0, 42.0), pos2(30.0, 67.0)]);
    }
}

#[cfg(test)]
mod read_only_diagram_tests {
    use crate::osm::Tags;

    #[test]
    fn a_turn_clicked_while_the_original_shows_changes_nothing() {
        let mut app = crate::app::test_app();
        app.store.add_node(0.0, 0.0, Tags::new());
        app.toggle_original();
        assert!(app.showing_original());
        app.cycle_turn(|store| {
            store.add_node(0.001, 0.0, Tags::new());
            Ok("Restriction added".into())
        });
        assert!(app.store.cur.nodes.is_empty());
    }
}

#[cfg(test)]
mod shared_segment_tests {
    use super::*;
    use crate::osm::{Graph, Node, Store, Tags, Way};

    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn walk(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        shapes.iter().for_each(|s| walk(&s.shape, &mut out));
        out
    }

    struct Screen {
        app: App,
        ctx: egui::Context,
        time: f64,
        at: Pos2,
    }

    impl Screen {
        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<String> {
            // Moves come quickly, as real ones do; then the pointer rests.
            self.time += if matches!(events.first(), Some(egui::Event::PointerMoved(_))) { 0.02 } else { 0.6 };
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 700.0))), time: Some(self.time), events, ..Default::default() };
            let app = &mut self.app;
            let out = self.ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.turns_ui(ui, 1));
            });
            texts(&out.shapes)
        }

        /// Clicks the first spot in the box whose tooltip says all of `what`.
        fn click(&mut self, what: &[&str]) -> Vec<String> {
            for (x, y) in (20..400).step_by(6).flat_map(|y| (10..490).step_by(6).map(move |x| (x, y))) {
                let p = pos2(x as f32, y as f32);
                for back in [2.0, 1.0, 0.0] {
                    self.frame(vec![egui::Event::PointerMoved(p - vec2(back, 0.0))]);
                }
                if self.frame(vec![]).iter().any(|t| what.iter().all(|w| t.contains(w))) {
                    self.at = p;
                    for pressed in [true, false] {
                        self.frame(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
                    }
                    return self.frame(vec![]);
                }
            }
            panic!("nowhere says {what:?}");
        }
    }

    fn screen(ways: &[(Id, &[Id], &str)]) -> Screen {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.00004, 0.0), (3, 0.0002, 0.00012), (4, 0.0002, -0.00012), (5, -0.0002, 0.0), (6, 0.0, 0.0003)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
        }
        for &(id, nodes, name) in ways {
            let tags = [("highway".to_string(), "residential".to_string()), ("name".to_string(), name.to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes: nodes.to_vec(), tags });
        }
        let mut app = crate::app::test_app();
        app.store = Store::new();
        app.store.merge_loaded(g);
        Screen { app, ctx: egui::Context::default(), time: 0.0, at: Pos2::ZERO }
    }

    /// Alpha and Beta share the segment 1-2, then part. Gamma ends at 1.
    #[test]
    fn a_turn_from_the_second_of_two_roads_on_one_segment() {
        let mut s = screen(&[(10, &[1, 2, 3], "Alpha"), (11, &[1, 2, 4], "Beta"), (12, &[5, 1], "Gamma")]);
        s.click(&["Beta", "Click to show the turns from this road"]);
        s.click(&["onto", "Gamma", "Click to forbid it"]);
        let rule = s.app.store.cur.relations.values().next().expect("a rule").clone();
        assert_eq!(rule.members[0].id, 11, "the rule starts on Beta, the road clicked");
    }

    /// As above, but Beta runs on through 1 to 6: a turn from Alpha onto it splits it.
    #[test]
    fn a_second_click_changes_the_same_rule() {
        let mut s = screen(&[(10, &[1, 2, 3], "Alpha"), (11, &[6, 1, 2, 4], "Beta")]);
        s.click(&["Alpha", "Click to show the turns from this road"]);
        s.click(&["from Alpha", "onto Beta", "Click to forbid it"]);
        assert_eq!(s.app.store.cur.relations.len(), 1);
        // Once more, without moving the pointer.
        for pressed in [true, false] {
            s.frame(vec![egui::Event::PointerButton { pos: s.at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        let now = &s.app.store.cur.relations;
        assert_eq!(now.len(), 1, "the same rule is changed, no other is added");
        assert!(now.values().all(|r| r.tags["restriction"].starts_with("only_")));
    }

    /// From Beta's arm to 6 onto Alpha: the click splits Beta, whose other half lies on Alpha's segment.
    #[test]
    fn a_second_click_changes_the_same_rule_onto_a_shared_segment() {
        let mut s = screen(&[(10, &[1, 2, 3], "Alpha"), (11, &[6, 1, 2, 4], "Beta")]);
        s.app.turn_from = Some((1, 6, Some(11)));
        s.click(&["from Beta", "onto Alpha", "Click to forbid it"]);
        let first: Vec<Id> = s.app.store.cur.relations.keys().copied().collect();
        assert_eq!(first.len(), 1);
        for pressed in [true, false] {
            s.frame(vec![egui::Event::PointerButton { pos: s.at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        let now: Vec<Id> = s.app.store.cur.relations.keys().copied().collect();
        assert_eq!(now, first, "the same rule is changed, no other is added");
        assert!(s.app.store.cur.relations[&first[0]].tags["restriction"].starts_with("only_"));
    }

    /// Beta is drawn over Alpha's segment, chosen in the diagram, and undone.
    #[test]
    fn a_chosen_road_that_is_undone_leaves_no_other_chosen() {
        let mut s = screen(&[(10, &[1, 2, 3], "Alpha"), (12, &[5, 1], "Gamma")]);
        let id = s.app.store.new_id();
        let tags = [("highway".to_string(), "residential".to_string()), ("name".to_string(), "Beta".to_string())].into_iter().collect();
        let beta = Way { id, version: 0, nodes: vec![1, 2, 4], tags };
        s.app.store.commit("Draw", vec![(crate::osm::ERef::way(id), Some(crate::osm::Entity::Way(beta)))]);
        let shown = s.click(&["Beta", "Click to show the turns from this road"]);
        assert!(shown.iter().any(|t| t.starts_with("From Beta")));
        s.app.store.undo();
        let shown = s.frame(vec![]);
        assert!(!shown.iter().any(|t| t.starts_with("From Alpha")), "nobody chose Alpha");
    }

    /// Four clicks on one spot, onto the road on a stretch the click splits:
    /// no, only, allowed, no, between the same two roads.
    #[test]
    fn four_clicks_on_a_shared_spot_go_round_one_rule() {
        let mut s = screen(&[(10, &[1, 2, 3], "Alpha"), (11, &[6, 1, 2, 4], "Beta")]);
        s.app.turn_from = Some((1, 6, Some(11)));
        s.click(&["from Beta", "onto Alpha", "Click to forbid it"]);
        let rules = |s: &Screen| -> Vec<(String, Vec<Id>)> { s.app.store.cur.relations.values().map(|r| (r.tags["restriction"][..2].to_string(), r.members.iter().map(|m| m.id).collect())).collect() };
        let first = rules(&s);
        let again = |s: &mut Screen| {
            s.frame(vec![]);
            for pressed in [true, false] {
                s.frame(vec![egui::Event::PointerButton { pos: s.at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
        };
        again(&mut s);
        assert_eq!(rules(&s), [("on".to_string(), first[0].1.clone())]);
        again(&mut s);
        assert_eq!(rules(&s), []);
        again(&mut s);
        assert_eq!(rules(&s), first);
    }

    impl Screen {
        fn press_again(&mut self) {
            self.frame(vec![]);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton { pos: self.at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
        }
        fn rules(&self) -> Vec<(Id, String, Vec<Vec<Id>>)> {
            let mut v: Vec<_> = self.app.store.cur.relations.values().map(|r| (r.id, r.tags["restriction"].clone(), r.members.iter().filter_map(|m| self.app.store.cur.ways.get(&m.id)).map(|w| w.nodes.clone()).collect())).collect();
            v.sort();
            v
        }
    }

    /// Alpha and Beta share the stretch 2-3 beyond a short link road (1-2).
    #[test]
    fn a_second_click_changes_the_same_rule_through_a_via_road() {
        let mut s = screen(&[(10, &[2, 3, 6], "Alpha"), (11, &[2, 3, 4], "Beta"), (12, &[5, 1], "Gamma"), (13, &[1, 2], "Link")]);
        s.app.turn_via = 1;
        s.click(&["Gamma", "Click to show the turns from this road"]);
        s.click(&["from Gamma", "via Link", "onto Beta", "Click to forbid it"]);
        let first = s.rules();
        assert_eq!(first.len(), 1);
        s.press_again();
        let now = s.rules();
        assert_eq!(now.len(), 1, "a second rule: {now:?}, status {}", s.app.status);
        assert!(now[0].0 == first[0].0 && now[0].1.starts_with("only_"), "{now:?}");
    }

    /// Alpha is a loop back to 1. The first click cuts it.
    #[test]
    fn a_second_click_changes_the_same_rule_on_a_loop() {
        let mut s = screen(&[(10, &[1, 3, 4, 1], "Alpha"), (12, &[5, 1], "Gamma")]);
        s.click(&["Gamma", "Click to show the turns from this road"]);
        s.click(&["from Gamma", "onto Alpha", "Click to forbid it"]);
        assert_eq!(s.rules().len(), 1);
        s.press_again();
        let now = s.rules();
        assert!(now.len() == 1 && now[0].1.starts_with("only_"), "{now:?}, chosen road {:?}", s.app.turn_from);
    }

    /// Alpha comes from 5 through 1, runs out to 2 and back.
    #[test]
    fn a_rule_on_an_out_and_back_arm_leaves_the_other_arm() {
        let mut s = screen(&[(10, &[5, 1, 2, 1], "Alpha"), (11, &[6, 1], "Beta")]);
        s.click(&["Beta", "Click to show the turns from this road"]);
        s.click(&["Left turn from Beta", "onto Alpha", "Click to forbid it"]);
        let r = s.rules();
        assert!(!r[0].2[1].contains(&5), "only the turn towards 2 was clicked: {r:?}");
    }

    /// Beta is drawn over Alpha's stretch 1-2 and chosen; a click onto Alpha's
    /// other arm splits Alpha. Then both steps are undone.
    #[test]
    fn a_chosen_road_undone_after_a_click_leaves_no_other_chosen() {
        let mut s = screen(&[(10, &[5, 1, 2], "Alpha"), (12, &[6, 1], "Gamma")]);
        let id = s.app.store.new_id();
        let tags = [("highway".to_string(), "residential".to_string()), ("name".to_string(), "Beta".to_string())].into_iter().collect();
        let beta = Way { id, version: 0, nodes: vec![1, 2, 4], tags };
        s.app.store.commit("Draw", vec![(crate::osm::ERef::way(id), Some(crate::osm::Entity::Way(beta)))]);
        s.click(&["Beta", "Click to show the turns from this road"]);
        s.click(&["Straight on from Beta", "onto Alpha", "Click to forbid it"]);
        s.app.store.undo();
        s.app.store.undo();
        assert_eq!(s.app.store.cur.ways.len(), 2);
        let shown = s.frame(vec![]);
        assert!(!shown.iter().any(|t| t.starts_with("From Alpha")), "nobody chose Alpha");
    }
}

#[cfg(test)]
mod from_leg_tests {
    use super::*;

    fn leg(way: Id, neighbour: Id) -> Leg {
        Leg { way, neighbour, points: Vec::new(), can_enter: true, can_exit: true, oneway: false, through: false, closed_through: false, name: String::new() }
    }

    #[test]
    fn a_road_that_is_gone_is_found_again_only_if_it_is_the_only_one() {
        let shared = [leg(10, 2), leg(11, 2), leg(12, 5)];
        assert_eq!(from_leg(&shared, 2, Some(11), &[]), Some(1));
        assert_eq!(from_leg(&shared, 2, Some(-1), &[]), None, "two roads have the neighbour");
        assert_eq!(from_leg(&shared, 5, Some(-1), &[]), Some(2));
        assert_eq!(from_leg(&shared, 2, Some(-1), &[10]), Some(1), "the only one that wasn't beside it");
        assert_eq!(from_leg(&shared, 2, Some(-1), &[10, 11]), None, "neither was chosen");
        assert_eq!(from_leg(&shared, 2, None, &[]), Some(0), "--turn-from names no road");
    }
}
