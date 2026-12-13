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
/// The most the diagram shows around the junction, in metres.
const MAX_EXTENT: f64 = 150.0;

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const RED: Color32 = Color32::from_rgb(214, 54, 54);
const BLUE: Color32 = Color32::from_rgb(40, 110, 215);
const GREY: Color32 = Color32::from_rgb(150, 150, 150);

/// A point `frac` of the way along a polyline.
fn along(pts: &[Pos2], frac: f32) -> (Pos2, egui::Vec2) {
    let total: f32 = pts.windows(2).map(|w| (w[1] - w[0]).length()).sum();
    let mut want = total * frac;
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
            let h = w.min(280.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            let painter = ui.painter_at(rect);
            let dark = ui.visuals().dark_mode;
            painter.rect_filled(rect, 6.0, Color32::from_gray(if dark { 52 } else { 236 }));
            // Fit everything drawn, centred on it (not on the junction, so
            // roads that all lie to one side use the whole box).
            let all_pts: Vec<[f64; 2]> =
                legs.iter().flat_map(|l| l.points.iter()).chain(far.iter().flat_map(|f| f.leg.points.iter().chain(&f.via_points))).copied().collect();
            let (lo, hi) = all_pts.iter().fold(([0.0f64, 0.0f64], [0.0f64, 0.0f64]), |(lo, hi), p| {
                ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])
            });
            let mut mid = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
            let full = (hi[0] - lo[0]).max(hi[1] - lo[1]) / 2.0;
            if full > MAX_EXTENT {
                // Too big to fit (a long via way): keep the junction in view.
                mid = [0.0, 0.0];
            }
            let half = full.clamp(REACH / 2.0, MAX_EXTENT);
            let scale = ((rect.width().min(rect.height()) / 2.0 - 18.0) as f64 / half) as f32;
            let to_screen = |pts: &[[f64; 2]]| -> Vec<Pos2> {
                pts.iter().map(|p| rect.center() + vec2((p[0] - mid[0]) as f32 * scale, -(p[1] - mid[1]) as f32 * scale)).collect()
            };
            let c = to_screen(&[[0.0, 0.0]])[0];
            let screen: Vec<Vec<Pos2>> = legs.iter().map(|l| to_screen(&l.points)).collect();
            let far_screen: Vec<Vec<Pos2>> = far.iter().map(|f| to_screen(&f.leg.points)).collect();
            let via_screen: Vec<Vec<Pos2>> = far.iter().map(|f| to_screen(&f.via_points)).collect();
            let hover = resp.hover_pos();
            let painter = painter.with_clip_rect(rect.shrink(2.0));

            // Roads beyond via ways, under the junction's own roads.
            for pts in far_screen.iter().chain(&via_screen) {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(16.0_f32, Color32::from_gray(150))));
            }
            for pts in far_screen.iter().chain(&via_screen) {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(12.0_f32, Color32::from_gray(if dark { 215 } else { 245 }))));
            }
            // Roads: casing, then fill; the chosen "from" road in yellow.
            for (i, pts) in screen.iter().enumerate() {
                let casing = if Some(i) == from_idx { Color32::from_rgb(230, 150, 20) } else { Color32::from_gray(150) };
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(16.0_f32, casing)));
            }
            for (i, pts) in screen.iter().enumerate() {
                let fill = if Some(i) == from_idx { Color32::from_rgb(255, 214, 90) } else { Color32::WHITE };
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(12.0_f32, fill)));
            }
            // One-way arrows a third of the way out.
            for (l, pts) in legs.iter().zip(&screen).chain(far.iter().map(|f| &f.leg).zip(&far_screen)) {
                if l.oneway {
                    let (p, d) = along(pts, 0.35);
                    let d = if l.can_enter { -d } else { d };
                    let n = vec2(-d.y, d.x);
                    painter.add(egui::Shape::convex_polygon(
                        vec![p + d * 5.0, p - d * 4.0 + n * 4.0, p - d * 4.0 - n * 4.0],
                        Color32::from_gray(90),
                        Stroke::NONE,
                    ));
                }
            }
            painter.circle(c, 5.0, Color32::WHITE, Stroke::new(2.0_f32, Color32::from_gray(60)));
            for pts in &far_screen {
                painter.circle(pts[0], 3.5, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(90)));
            }

            // Turn markers for the chosen road.
            let mut markers: Vec<(usize, Pos2, Turn)> = Vec::new();
            if let Some(f) = from_idx {
                for (t, l) in legs.iter().enumerate() {
                    if !l.can_exit {
                        continue;
                    }
                    // A U-turn marker sits beside the road it turns back onto.
                    let p = if t == f {
                        let (p, d) = along(&screen[t], 0.45);
                        p + vec2(-d.y, d.x) * 20.0
                    } else {
                        along(&screen[t], 0.7).0
                    };
                    markers.push((t, p, turns::junction_turn(&self.store, node, &rules, &legs[f], l)));
                }
            }
            // Turns through via ways: not back along the road we came from.
            let mut far_markers: Vec<(usize, Pos2, Turn)> = Vec::new();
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
                    let spot = [0.75, 0.9, 0.6, 1.0, 0.45, 0.3].into_iter().map(|t| pin(along(&far_screen[i], t).0)).find(|p| free(*p));
                    match spot.or(ruled.then(|| pin(along(&far_screen[i], 0.75).0))) {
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
            // Show the route of the hovered turn through its via ways.
            if let Some((i, _, _)) = hovered_far {
                let route = Stroke::new(4.0_f32, Color32::from_rgb(255, 170, 40));
                painter.add(egui::Shape::line(via_screen[i].clone(), route));
                painter.add(egui::Shape::line(far_screen[i].clone(), route));
            }
            let hovered_marker = near.filter(|_| !far_wins).map(|(m, _)| m);
            let all = markers.iter().map(|m| (false, *m)).chain(far_markers.iter().map(|m| (true, *m)));
            for (is_far, (t, p, state)) in all {
                let fill = match state {
                    Turn::Allowed => GREEN,
                    Turn::No(_) => RED,
                    Turn::Only(_) => BLUE,
                    Turn::Implied(_) => GREY,
                };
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
                        let (_, d) = if is_far { along(&far_screen[t], 0.75) } else { along(&screen[t], 0.7) };
                        let d = if !is_far && Some(t) == from_idx { -d } else { d };
                        let n = vec2(-d.y, d.x);
                        painter.line_segment([p - d * 5.0, p + d * 5.0], s);
                        painter.line_segment([p + d * 5.0, p + d * 1.0 + n * 4.0], s);
                        painter.line_segment([p + d * 5.0, p + d * 1.0 - n * 4.0], s);
                    }
                }
            }

            // Hover text and clicks.
            let near_leg = hover.and_then(|h| {
                (0..legs.len())
                    .map(|i| (i, dist_to_polyline(h, &screen[i])))
                    .filter(|(_, d)| *d < 12.0)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(i, _)| i)
            });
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
