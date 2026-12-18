//! Map overlay painting: pins, selection glows, road access, the location
//! marker, the compare layer and the hover overlay.

use super::*;

impl App {
    /// iD's point marker (a 17 x 24 pin with its tip on the node and a
    /// 12 px icon) and, from z17, icon circles on tagged vertices.
    pub(super) fn draw_pins(&mut self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect) {
        if self.cam.zoom < 16.0 {
            return;
        }
        let shown = rect.expand(30.0);
        let ink = Color32::from_gray(0x33);
        let full_uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        self.draw_view_cones(painter, rect, shown);
        if self.cam.zoom >= 17.0 {
            for i in self.icon_vertices_in_view(rect, 30.0) {
                let (id, p) = self.icon_vertices[i];
                let Some(w) = self.node_world(id) else { continue };
                let s = self.cam.to_screen(w, rect);
                if !shown.contains(s) {
                    continue;
                }
                let fill = if self.store.parent_ways(id).len() > 1 { Color32::from_gray(0xbb) } else { Color32::WHITE };
                painter.circle(s, 8.0, fill, Stroke::new(1.0_f32, Color32::from_gray(0x66)));
                let icon = self.presets.get(p).icon.clone().unwrap_or_default();
                if let Some(t) = self.icons.get(ctx, &self.presets, &icon) {
                    painter.image(t.id(), Rect::from_center_size(s, egui::vec2(12.0, 12.0)), full_uv, ink);
                }
            }
        }
        let pin = pin_outline();
        let dataset = self.dataset().cloned();
        let mut apt_labels: Vec<(Pos2, String)> = Vec::new();
        for i in self.pois_in_view(rect, 30.0) {
            let (id, p) = self.pois[i];
            let Some(w) = self.node_world(id) else { continue };
            let s = self.cam.to_screen(w, rect);
            if !shown.contains(s) || self.stack_hides(id) {
                continue;
            }
            // Address points: a small open dot with the house number beside
            // it (zoom 17+).
            if let Some(tags) = self.store.cur.nodes.get(&id).map(|n| &n.tags).filter(|t| self.is_dot_point(t)) {
                if self.cam.zoom < APT_MIN_ZOOM {
                    continue;
                }
                painter.circle(s, 3.5_f32, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(0x33)));
                let text = dataset.as_ref().and_then(|d| d.dot_label(tags, &self.features));
                if let Some(text) = text {
                    apt_labels.push((s + egui::vec2(6.0, -4.0), text));
                }
                continue;
            }
            // As in iD, a point that faces a direction is drawn from z18 as
            // a vertex: an icon circle on the node, with its view cones.
            let c = if self.point_as_vertex(id) {
                painter.circle(s, 8.0, Color32::WHITE, Stroke::new(1.0_f32, Color32::from_gray(0x66)));
                s
            } else {
                let pts: Vec<Pos2> = pin.iter().map(|q| s + *q).collect();
                painter.add(egui::Shape::convex_polygon(pts, Color32::WHITE, Stroke::new(1.0_f32, Color32::from_gray(0x44))));
                s + egui::vec2(0.5, -14.0)
            };
            let node_tags = self.store.cur.nodes.get(&id).map(|n| &n.tags);
            // A sign that shows a number (a speed sign) shows it, in place of
            // an icon.
            if let Some(speed) = node_tags.and_then(|t| dataset.as_ref()?.sign_text(t)) {
                painter.circle(c, 7.5, Color32::WHITE, Stroke::new(2.0_f32, Color32::from_rgb(0xd0, 0x20, 0x20)));
                let size = if speed.len() > 2 { 7.5 } else { 9.0 };
                painter.text(c + egui::vec2(0.0, 0.5), egui::Align2::CENTER_CENTER, speed, egui::FontId::proportional(size), Color32::BLACK);
                continue;
            }
            let preset_icon = p.and_then(|p| self.presets.get(p).icon.clone());
            let icon = match (self.store.cur.nodes.get(&id), &dataset) {
                (Some(n), Some(d)) => d.pin_icon(&self.presets, &n.tags, preset_icon),
                (Some(n), None) => preset_icon.or_else(|| self.presets.icon_for(&n.tags, crate::presets::Geom::Point)),
                (None, _) => preset_icon,
            };
            if let Some(t) = icon.and_then(|icon| self.icons.get(ctx, &self.presets, &icon)) {
                painter.image(t.id(), Rect::from_center_size(c, egui::vec2(12.0, 12.0)), full_uv, ink);
            }
        }
        // House numbers: white with a dark halo, up and to the right of the dot.
        let font = egui::FontId::proportional(12.0);
        for (p, text) in apt_labels {
            let halo = painter.layout_no_wrap(text.clone(), font.clone(), Color32::from_black_alpha(200));
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (1.0, -1.0)] {
                painter.galley(p + egui::vec2(dx, dy - halo.size().y), halo.clone(), Color32::BLACK);
            }
            let g = painter.layout_no_wrap(text, font.clone(), Color32::WHITE);
            let h = g.size().y;
            painter.galley(p - egui::vec2(0.0, h), g, Color32::WHITE);
        }
    }

    /// iD's view cones: a see-through wedge for each way a pin or icon
    /// vertex faces (`direction`, `*:direction`, `forward` / `backward`
    /// along its road), drawn under the markers from z18, as in iD. Points
    /// that face a direction are drawn as vertices there (see
    /// [`App::point_as_vertex`]), so every cone comes out from under an
    /// icon circle.
    fn draw_view_cones(&self, painter: &egui::Painter, rect: Rect, shown: Rect) {
        use crate::osm::direction::{directions, Look};
        if self.cam.zoom < VIEW_CONE_MIN_ZOOM {
            return;
        }
        let vertices = self.icon_vertices_in_view(rect, 30.0).into_iter().map(|i| self.icon_vertices[i].0);
        let points = self.pois_in_view(rect, 30.0).into_iter().map(|i| self.pois[i].0).filter(|id| !self.stack_hides(*id) && self.point_as_vertex(*id));
        let fill = Color32::from_rgba_unmultiplied(0x33, 0x33, 0x33, 191);
        let stroke = Stroke::new(0.75_f32, Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 191));
        let cone = view_cone();
        for id in vertices.chain(points) {
            let Some(n) = self.store.cur.nodes.get(&id) else { continue };
            if !crate::osm::direction::has_direction_tags(&n.tags) {
                continue;
            }
            let s = self.cam.to_screen(project(n.lon, n.lat), rect);
            if !shown.contains(s) {
                continue;
            }
            let parents: Vec<&crate::osm::Way> = self.store.parent_ways(id).iter().filter_map(|w| self.store.cur.ways.get(w)).collect();
            for look in directions(id, &n.tags, &parents) {
                let deg = match look {
                    Look::Bearing(d) => d as f32,
                    Look::Toward(other) => {
                        let Some(o) = self.node_world(other) else { continue };
                        let d = self.cam.to_screen(o, rect) - s;
                        if d.length() < 1e-3 {
                            continue;
                        }
                        d.y.atan2(d.x).to_degrees() + 90.0
                    }
                };
                let (sin, cos) = deg.to_radians().sin_cos();
                let pts: Vec<Pos2> = cone.iter().map(|q| s + egui::vec2(q.x * cos - q.y * sin, q.x * sin + q.y * cos)).collect();
                painter.add(egui::Shape::convex_polygon(pts, fill, stroke));
            }
        }
    }

    /// iD's hover and selection "shadow": a wide see-through glow under
    /// the feature (in yellow), 40% on hover and 70% when selected. The
    /// selection breathes like iD's: 0.6x to 1.25x opacity and 0.7x to
    /// full width, 800 ms each way, in four steps.
    ///
    /// Drawn in two passes: ways (`points` false) under the map, as in iD,
    /// and points and vertices (`points` true) over it, so the roads around
    /// a selected point don't hide its glow.
    pub(super) fn draw_shadows(&self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect, points: bool) {
        // Moving geometry: no glow at all until the move ends.
        if self.drag.is_some() {
            return;
        }
        const GLOW: (u8, u8, u8) = (255, 225, 0);
        let glow = |a: f32| Color32::from_rgba_unmultiplied(GLOW.0, GLOW.1, GLOW.2, (a.clamp(0.0, 1.0) * 255.0) as u8);
        let low = self.cam.zoom < 16.0;
        let width = |wid: Id| {
            let road = self.store.cur.ways.get(&wid).is_some_and(|w| w.tags.contains_key("highway") || w.tags.contains_key("FRC"));
            match (road, low) {
                // iD's shadow is 20 / 16, but Brisk's road casings are as
                // wide as iD's, so a little wider than iD reads as a glow.
                (true, false) => 24.0,
                (true, true) | (false, false) => 18.0,
                (false, true) => 14.0,
            }
        };
        // Breathing: a smooth in-and-out over 1.6 s (800 ms each way).
        // Starts again from its quietest point after a move.
        let t = (ctx.input(|i| i.time) - self.glow_from) as f32;
        let k = 0.5 - 0.5 * (t * std::f32::consts::PI / 0.8).cos();
        let breathe_a = 0.6 + (1.25 - 0.6) * k;
        let breathe_w = 0.85 + 0.15 * k;
        let mut selected = false;
        for r in self.selection() {
            match r.kind {
                Kind::Way => {
                    selected = true;
                    if points {
                        continue;
                    }
                    let w = width(r.id) * breathe_w;
                    glow_line(painter, &self.way_screen(r.id, rect), w, glow(0.7 * breathe_a));
                }
                Kind::Node => {
                    if let Some(p) = self.node_world(r.id) {
                        selected = true;
                        if !points {
                            continue;
                        }
                        let at = self.cam.to_screen(p, rect);
                        if self.is_pin(r.id) {
                            pin_glow(painter, at, 5.0 + 3.0 * k, glow(0.7 * breathe_a));
                        } else {
                            painter.circle_filled(at, 10.0 + 4.0 * k, glow(0.7 * breathe_a));
                        }
                    }
                }
                Kind::Relation => {
                    // As in iD: a selected relation glows all
                    // its loaded members, and child relations' members.
                    let (ways, nodes) = self.relation_members_deep(r.id);
                    for wid in ways {
                        selected = true;
                        let w = width(wid) * breathe_w;
                        glow_line(painter, &self.way_screen(wid, rect), w, glow(0.6 * breathe_a));
                    }
                    for nid in nodes {
                        if let Some(p) = self.node_world(nid) {
                            selected = true;
                            let at = self.cam.to_screen(p, rect);
                            if self.is_pin(nid) {
                                pin_glow(painter, at, 5.0 + 3.0 * k, glow(0.7 * breathe_a));
                            } else {
                                painter.circle_filled(at, 10.0 + 4.0 * k, glow(0.7 * breathe_a));
                            }
                        }
                    }
                }
            }
        }
        match self.hover {
            Some(Hit::Segment(w, _, _)) if !points && Some(w) != self.selected_way() => {
                glow_line(painter, &self.way_screen(w, rect), width(w), glow(0.4));
            }
            Some(Hit::Node(id)) if points && self.selected != Some(ERef { kind: Kind::Node, id }) => {
                if let Some(p) = self.node_world(id) {
                    let at = self.cam.to_screen(p, rect);
                    if self.is_pin(id) {
                        pin_glow(painter, at, 6.0, glow(0.5));
                    } else {
                        painter.circle_filled(at, 10.0, glow(0.5));
                    }
                }
            }
            _ => {}
        }
        if selected && points {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    /// A road access line (some data has them): with a routing point, its place
    /// or their `road_access` relation selected, a dashed red line joins the
    /// routing point (`access_via`) to the place it serves (`access_to`).
    pub(super) fn draw_road_access(&self, painter: &egui::Painter, rect: Rect) {
        let sel = self.selection();
        if sel.is_empty() || sel.len() > 1000 {
            return;
        }
        let picked: std::collections::HashSet<ERef> = sel.into_iter().collect();
        let g = &self.store.cur;
        let red = Color32::from_rgb(0xe5, 0x39, 0x35);
        for rel in g.relations.values() {
            if rel.tags.get("type").map(String::as_str) != Some("road_access") {
                continue;
            }
            let ours = picked.contains(&ERef { kind: Kind::Relation, id: rel.id })
                || rel.members.iter().any(|m| m.kind == Kind::Node && picked.contains(&ERef::node(m.id)));
            if !ours {
                continue;
            }
            let role = |r: &'static str| rel.members.iter().filter(move |m| m.kind == Kind::Node && m.role == r);
            for via in role("access_via") {
                let Some(a) = self.node_world(via.id) else { continue };
                for to in role("access_to") {
                    let Some(b) = self.node_world(to.id) else { continue };
                    let pts = [self.cam.to_screen(a, rect), self.cam.to_screen(b, rect)];
                    painter.extend(egui::Shape::dashed_line(&pts, Stroke::new(2.0_f32, red), 6.0, 5.0));
                }
            }
        }
    }

    /// The location dot and its accuracy circle. The first
    /// fix moves the map there, zoomed to fit the circle.
    pub(super) fn draw_location(&mut self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect) {
        use crate::location::Fix;
        let Some(loc) = &self.locator else { return };
        let fix = loc.fix();
        match fix {
            Fix::Waiting => ctx.request_repaint_after(std::time::Duration::from_millis(500)),
            Fix::Asking => {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
                if self.locate_started.elapsed() > std::time::Duration::from_secs(3) {
                    self.status = if crate::location::in_app_bundle() {
                        "Waiting for location permission: allow Brisk in the macOS prompt, or in System Settings › Privacy & Security › Location Services".into()
                    } else {
                        "No location prompt? Brisk was started from a terminal, which macOS asks on behalf of. Open Brisk.app (scripts/bundle_macos.sh) to allow location".into()
                    };
                }
            }
            Fix::Denied => {
                self.status = "Location access is off for Brisk: allow it in System Settings › Privacy & Security › Location Services".into();
                self.locator = None;
            }
            Fix::Unavailable => {
                self.status = "Location Services are off or not available on this computer".into();
                self.locator = None;
            }
            Fix::At { lon, lat, accuracy } => {
                let w = project(lon, lat);
                if !self.located {
                    // Move first and draw from the next frame: this frame's
                    // map was already drawn at the old view, so a dot drawn
                    // now would land on the wrong place and then jump.
                    self.located = true;
                    self.cam.center = w;
                    self.cam.zoom = crate::location::zoom_for(accuracy, lat, rect.width().min(rect.height()) as f64);
                    self.status = format!("Your location, to within {accuracy:.0} m");
                    ctx.request_repaint();
                    return;
                }
                let c = self.cam.to_screen(w, rect);
                let r = (accuracy / crate::geo::ground_factor(lat) * self.cam.scale()) as f32;
                let blue = Color32::from_rgb(0x1a, 0x73, 0xe8);
                painter.circle(c, r, Color32::from_rgba_unmultiplied(0x1a, 0x73, 0xe8, 50), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0x1a, 0x73, 0xe8, 120)));
                painter.circle(c, 7.0_f32, blue, Stroke::new(2.5_f32, Color32::WHITE));
                // Fixes keep coming while it is on.
                ctx.request_repaint_after(std::time::Duration::from_secs(1));
            }
        }
    }

    /// The snap target of a dragged node: the hover glow (yellow, as iD
    /// shows it) round a node that it would connect to or on a way it would
    /// join, with the vertex dot at the place it lands. A node it can't
    /// connect to is ringed in red.
    fn draw_drag_target(&self, painter: &egui::Painter, rect: Rect) {
        const GLOW: Color32 = Color32::from_rgba_premultiplied(130, 115, 0, 130);
        let dot = |at: Pos2| painter.circle(at, 5.0_f32, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(30)));
        match &self.drag_target {
            Some(DragTarget::Node { id, blocked }) => {
                let Some(p) = self.node_world(*id) else { return };
                let at = self.cam.to_screen(p, rect);
                match blocked {
                    None => {
                        painter.circle_filled(at, 13.0, GLOW);
                    }
                    Some(_) => {
                        painter.circle(at, 13.0, Color32::from_rgba_unmultiplied(255, 80, 80, 90), Stroke::new(2.0_f32, Color32::from_rgb(255, 80, 80)));
                    }
                }
                dot(at);
            }
            Some(DragTarget::Way { way, at, .. }) => {
                let road = self.store.cur.ways.get(way).is_some_and(|w| w.tags.contains_key("highway") || w.tags.contains_key("FRC"));
                glow_line(painter, &self.way_screen(*way, rect), if road { 24.0 } else { 18.0 }, GLOW);
                dot(self.cam.to_screen(*at, rect));
            }
            None => {}
        }
    }

    pub(super) fn draw_overlay(&self, painter: &egui::Painter, rect: Rect) {
        if let Some(Hit::Segment(w, _, _)) = self.hover {
            if Some(w) != self.selected_way()
                && self.cam.zoom >= 16.0 {
                    // Only its main nodes: shape vertices wait until the
                    // road is selected.
                    let ids = self.store.cur.ways.get(&w).map(|x| x.nodes.as_slice()).unwrap_or_default();
                    for p in ids.iter().filter(|id| !self.shape_vertex(**id)).filter_map(|id| self.node_world(*id)).map(|q| self.cam.to_screen(q, rect)) {
                        painter.circle(p, 3.0_f32, Color32::WHITE, Stroke::new(1.0_f32, Color32::from_gray(40)));
                    }
                }
        }
        if let Some(wid) = self.selected_way() {
            let pts = self.way_screen(wid, rect);
            for pair in pts.windows(2) {
                if pair[0].distance(pair[1]) >= 40.0 {
                    let m = pos2((pair[0].x + pair[1].x) / 2.0, (pair[0].y + pair[1].y) / 2.0);
                    painter.circle(m, 3.5_f32, Color32::from_gray(200), Stroke::new(1.0_f32, Color32::from_gray(40)));
                }
            }
            let r = (2.5 + (self.cam.zoom - 16.0) * 1.0).clamp(2.0, 4.5) as f32;
            for p in pts {
                painter.circle(p, r, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(30)));
            }
        }
        if let Some(ERef { kind: Kind::Node, id }) = self.selected.filter(|r| !self.is_pin(r.id) && !self.point_as_vertex(r.id)) {
            if let Some(p) = self.node_world(id) {
                let s = self.cam.to_screen(p, rect);
                painter.circle(s, 6.0_f32, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(30)));
            }
        }
        // A hovered vertex shows its point under the glow, as in iD (not a
        // point drawn as an icon circle, which would hide its icon).
        if let Some(Hit::Node(id)) = self.hover {
            if self.selected != Some(ERef::node(id)) && !self.is_pin(id) && !self.point_as_vertex(id) {
                if let Some(p) = self.node_world(id) {
                    let s = self.cam.to_screen(p, rect);
                    painter.circle(s, 5.0_f32, Color32::WHITE, Stroke::new(1.5_f32, Color32::from_gray(30)));
                }
            }
        }
        self.draw_drag_target(painter, rect);
        if let Mode::DrawLine { last: Some(last), way, area } = self.mode {
            let stroke = Stroke::new(2.0_f32, Color32::from_rgb(255, 80, 80));
            let shift = painter.ctx().input(|i| i.modifiers.shift);
            let pointer = self.pointer_world.map(|w| self.right_angle_snap(w, shift).map_or(w, |(p, _)| p));
            if let (Some(a), Some(b)) = (self.node_world(last), pointer) {
                self.draw_right_angle_guide(painter, rect);
                painter.line_segment([self.cam.to_screen(a, rect), self.cam.to_screen(b, rect)], stroke);
                let first = way.and_then(|w| self.store.cur.ways.get(&w)).and_then(|w| w.nodes.first().copied());
                if let (true, Some(f)) = (area, first.and_then(|f| self.node_world(f))) {
                    painter.line_segment([self.cam.to_screen(f, rect), self.cam.to_screen(b, rect)], Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(255, 80, 80, 140)));
                }
            }
        }
    }
}

/// Outline of iD's pin marker ("M 17,8 C 17,13 11,21 8.5,23.5 C 6,21 0,13 0,8
/// C 0,4 4,-0.5 8.5,-0.5 C 13,-0.5 17,4 17,8 z", moved so the tip is at 0,0).
pub(super) fn pin_outline() -> Vec<egui::Vec2> {
    let curves: [[[f32; 2]; 4]; 4] = [
        [[17.0, 8.0], [17.0, 13.0], [11.0, 21.0], [8.5, 23.5]],
        [[8.5, 23.5], [6.0, 21.0], [0.0, 13.0], [0.0, 8.0]],
        [[0.0, 8.0], [0.0, 4.0], [4.0, -0.5], [8.5, -0.5]],
        [[8.5, -0.5], [13.0, -0.5], [17.0, 4.0], [17.0, 8.0]],
    ];
    let mut out = Vec::new();
    for c in curves {
        for i in 0..8 {
            let t = i as f32 / 8.0;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let x: f32 = (0..4).map(|k| w[k] * c[k][0]).sum();
            let y: f32 = (0..4).map(|k| w[k] * c[k][1]).sum();
            out.push(egui::vec2(x - 8.5, y - 23.5));
        }
    }
    out
}

/// iD shows view cones from z18.
pub(super) const VIEW_CONE_MIN_ZOOM: f64 = 18.0;

/// iD's view cone, facing north (up) from a node at 0,0: its viewfield
/// marker "M 6,14 C 8,13.4 8,13.4 10,14 L 16,3 C 12,0 4,0 0,3 z" (a 16 px
/// box with the node at 8,16), drawn 24 px across, so it starts 3 px out,
/// under the icon circle, and reaches 24 px. The short inner edge is
/// straight so the outline stays convex.
fn view_cone() -> Vec<egui::Vec2> {
    let at = |x: f32, y: f32| egui::vec2((x - 8.0) * 1.5, (y - 16.0) * 1.5);
    let mut out = vec![at(6.0, 14.0), at(10.0, 14.0), at(16.0, 3.0)];
    let c = [[16.0_f32, 3.0], [12.0, 0.0], [4.0, 0.0], [0.0, 3.0]];
    for i in 1..=8 {
        let t = i as f32 / 8.0;
        let u = 1.0 - t;
        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        out.push(at((0..4).map(|k| w[k] * c[k][0]).sum(), (0..4).map(|k| w[k] * c[k][1]).sum()));
    }
    out
}

/// A see-through band along a line with round ends and joins, like an SVG
/// stroke (one path, so the see-through parts never double up), plus
/// half-disc caps at the two ends.
pub(super) fn glow_line(painter: &egui::Painter, pts: &[Pos2], width: f32, colour: Color32) {
    let mut pts: Vec<Pos2> = pts.to_vec();
    pts.dedup_by(|a, b| a.distance(*b) < 0.5);
    let r = width / 2.0;
    if pts.len() < 2 {
        if let Some(p) = pts.first() {
            painter.circle_filled(*p, r, colour);
        }
        return;
    }
    painter.add(egui::Shape::Path(egui::epaint::PathShape {
        points: pts.clone(),
        closed: false,
        fill: Color32::TRANSPARENT,
        stroke: egui::epaint::PathStroke::new(width, colour),
    }));
    let n = pts.len();
    for (end, prev) in [(pts[0], pts[1]), (pts[n - 1], pts[n - 2])] {
        let d = (end - prev).normalized();
        let a0 = d.y.atan2(d.x) - std::f32::consts::FRAC_PI_2;
        let cap: Vec<Pos2> = (0..=12).map(|i| {
            let a = a0 + std::f32::consts::PI * i as f32 / 12.0;
            end + egui::vec2(a.cos(), a.sin()) * r
        }).collect();
        painter.add(egui::Shape::convex_polygon(cap, colour, Stroke::NONE));
    }
}
