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
        if self.turn_from.is_some_and(|(n, _)| n != node) {
            self.turn_from = None;
        }
        let from_idx =
            self.turn_from.and_then(|(_, nb)| legs.iter().position(|l| l.neighbour == nb && l.can_enter));
        let far: Vec<FarLeg> = turns::shown_far_legs(&self.store, node, self.turn_via, FAR_REACH, &way_rules, from_idx.map(|i| legs[i].way));
        let count = rules.len() + way_rules.len();
        let header = if count == 0 { "Turn restrictions".to_string() } else { format!("Turn restrictions ({count})") };
        let mut action: Option<(usize, usize)> = None;
        let mut far_action: Option<usize> = None;
        let mut via_pick = self.turn_via;
        let mut pick_from: Option<usize> = None;
        let mut select: Option<ERef> = None;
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
            let mid = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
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
            }
            // Turns through via ways: not back along the road we came from.
            let mut far_markers: Vec<(usize, Pos2, Turn)> = Vec::new();
            if let Some(f) = from_idx {
                // Existing restrictions first, so they always get a marker.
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
                todo.sort_by_key(|(_, _, ruled)| !ruled);
                for (i, state, ruled) in todo {
                    // Leave room around the other markers: slide along the
                    // road to a free spot. A restriction keeps its marker
                    // even where none is free; a plain turn is left out.
                    let free = |p: Pos2| !markers.iter().chain(&far_markers).any(|(_, q, _)| (*q - p).length() < 24.0);
                    let spot = [60.0, 80.0, 40.0, 100.0, 25.0, 120.0].into_iter().map(|t| pin(along(&far_screen[i], t).0)).find(|p| free(*p));
                    match spot.or(ruled.then(|| pin(along(&far_screen[i], MARK_AT).0))) {
                        Some(p) => far_markers.push((i, p, state)),
                        None => continue,
                    }
                }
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
        if let Some(i) = far_action.filter(|_| !self.uploading) {
            if let Some(f) = from_idx {
                self.status = match turns::cycle_via(&mut self.store, node, &legs[f], &far[i]) {
                    Ok(s) => s,
                    Err(e) => e,
                };
            }
        }
        if let Some(i) = pick_from {
            self.turn_from = Some((node, legs[i].neighbour));
        }
        if let Some((f, t)) = action {
            if self.uploading {
                return;
            }
            self.status = match turns::cycle(&mut self.store, node, &legs[f], &legs[t]) {
                Ok(s) => s,
                Err(e) => e,
            };
        }
        if let Some(r) = select {
            self.selected = Some(r);
        }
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
