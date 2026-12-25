//! Controls over the map: the zoom, pane and locate buttons, the search box
//! and its results, issue markers, the mode hint, the scale bar and the
//! status bar.

use super::panes::ACCENT;
use super::*;
use crate::geo::ground_factor;
use egui::{vec2, Align2, FontId};

/// A search result: a feature to select, or a place to go to.
enum Found {
    Feature(ERef),
    Place([f64; 2]),
    /// "Search worldwide…": ask Nominatim (OSM only).
    Worldwide,
    /// A row that does nothing (e.g. "Searching…").
    Nothing,
}

impl App {
    // ------------------------------------------------------------ map controls

    pub(super) fn map_controls(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        // Pane and zoom buttons down the right edge, like iD.
        let (x, mut y, size) = control_column(rect);
        let has_sel = self.selected.is_some();
        let issue_count = self.issues.len();
        let buttons: [(&str, String, u8); 4] = [
            ("iD-icon-plus", "Zoom in".into(), 0),
            ("iD-icon-minus", "Zoom out".into(), 1),
            ("iD-icon-framed-dot", if has_sel { "Zoom to selection".into() } else { "Zoom to selection (select something first)".into() }, 2),
            ("iD-icon-geolocate", if self.locator.is_some() { "Stop showing my location".into() } else { "Show my location".into() }, 8),
        ];
        for (icon, tip, action) in buttons {
            if action == 255 {
                y += 12.0;
                continue;
            }
            if action == 254 {
                continue;
            }
            if action == 9 {
                y += 12.0;
            }
            let r = Rect::from_min_size(pos2(x, y), vec2(size, size));
            y += size + 2.0;
            let id = ui.id().with(("map_ctl", action));
            let resp = ui.interact(r, id, Sense::click());
            let active = match action {
                3 => self.pane == Pane::Background,
                4 => self.pane == Pane::MapData,
                7 => self.pane == Pane::Features,
                5 => self.pane == Pane::Issues,
                6 => self.pane == Pane::Help,
                _ => false,
            } && self.selected.is_none()
                || (action == 8 && self.locator.is_some());
            let fill = if active {
                ACCENT
            } else if resp.hovered() {
                Color32::from_black_alpha(200)
            } else {
                Color32::from_black_alpha(150)
            };
            ui.painter().rect_filled(r, 5.0, fill);
            let enabled = action != 2 || has_sel;
            if let Some(tex) = self.ui_icon(&ctx, icon) {
                let tint = if enabled { Color32::WHITE } else { Color32::from_gray(120) };
                ui.painter().image(tex.id(), r.shrink(9.0), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
            }
            if action == 5 && issue_count > 0 {
                let c = r.right_top() + vec2(-4.0, 4.0);
                ui.painter().circle_filled(c, 7.0, Color32::from_rgb(230, 160, 40));
                ui.painter().text(c, Align2::CENTER_CENTER, issue_count.min(99).to_string(), FontId::proportional(9.0), Color32::BLACK);
            }
            if resp.on_hover_text(tip).clicked() {
                match action {
                    0 => self.cam.zoom_at(rect.center(), rect, 2.0),
                    1 => self.cam.zoom_at(rect.center(), rect, 0.5),
                    2 => {
                        if let Some(sel) = self.selected {
                            self.zoom_to(sel, rect);
                        }
                    }
                    3 => self.toggle_pane(Pane::Background),
                    4 => self.toggle_pane(Pane::MapData),
                    7 => self.toggle_pane(Pane::Features),
                    8 => self.toggle_location(),
                    5 => self.toggle_pane(Pane::Issues),
                    _ => self.toggle_pane(Pane::Help),
                }
            }
        }

        // Buttons a plugin adds under the others.
        self.with_plugins_timed("p-buttons", |p, app| p.control_buttons(app, ui, pos2(x, y), size));

        self.issue_markers(ui, rect);
        self.with_plugins_timed("p-banner", |p, app| p.banner(app, ui, rect));
        self.search_box(ui, rect);
        self.mode_hint(ui, rect);
        self.scale_bar(ui, rect);
        self.imagery_offset_badge(ui, rect);
    }

    /// How far plugins' banners push the map's controls down.
    pub(super) fn banner_height(&self) -> f32 {
        self.plugins.iter().map(|p| p.banner_height(self)).sum()
    }

    /// The map area below the banners, where the search box goes.
    pub(super) fn below_banner(&self, rect: Rect) -> Rect {
        Rect::from_min_max(rect.left_top() + vec2(0.0, self.banner_height()), rect.right_bottom())
    }

    /// Centres and zooms the map on a feature.
    pub(super) fn zoom_to(&mut self, r: ERef, rect: Rect) {
        let mut pts: Vec<[f64; 2]> = Vec::new();
        let add_way = |pts: &mut Vec<[f64; 2]>, id: Id| {
            if let Some(w) = self.store.cur.ways.get(&id) {
                pts.extend(w.nodes.iter().filter_map(|n| self.node_world(*n)));
            }
        };
        match r.kind {
            Kind::Node => pts.extend(self.node_world(r.id)),
            Kind::Way => add_way(&mut pts, r.id),
            Kind::Relation => {
                if let Some(rel) = self.store.cur.relations.get(&r.id) {
                    for m in &rel.members {
                        match m.kind {
                            Kind::Node => pts.extend(self.node_world(m.id)),
                            Kind::Way => add_way(&mut pts, m.id),
                            Kind::Relation => {}
                        }
                    }
                }
            }
        }
        if pts.is_empty() {
            return;
        }
        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in &pts {
            for k in 0..2 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        self.cam.center = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
        let span = (hi[0] - lo[0]).max(1.0) / (rect.width() as f64 * 0.7) * WORLD_POINTS;
        let span_y = (hi[1] - lo[1]).max(1.0) / (rect.height() as f64 * 0.7) * WORLD_POINTS;
        let fit = (crate::geo::WORLD / span.max(span_y)).log2();
        self.cam.zoom = fit.clamp(14.0, 20.0);
        if r.kind == Kind::Node {
            self.cam.zoom = self.cam.zoom.max(19.0).min(20.0);
        }
    }

    /// Screen areas the map controls cover (search box, the button column,
    /// the scale bar), which map labels keep out of so neither hides the other.
    pub(super) fn control_zones(&self, rect: Rect) -> Vec<Rect> {
        let (x, y, size) = control_column(rect);
        let buttons = 4.0 * (size + 2.0) + self.plugins.iter().map(|p| p.control_buttons_height(self, size)).sum::<f32>();
        let mut zones = vec![
            search_rect(self.below_banner(rect)).expand(4.0),
            Rect::from_min_size(pos2(x, y), vec2(size, buttons)).expand(4.0),
            self.scale_bar_rect(rect).expand(4.0),
        ];
        zones.extend(self.imagery_offset_rect(rect).map(|r| r.expand(4.0)));
        zones
    }

    fn search_box(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let box_rect = search_rect(self.below_banner(rect));
        let w = box_rect.width();
        ui.painter().rect_filled(box_rect, 5.0, Color32::from_white_alpha(235));
        let mut inner = None;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(box_rect.shrink2(vec2(6.0, 4.0))));
        child.horizontal_centered(|ui| {
            if let Some(img) = self.icon_image(ui, "iD-icon-search", 14.0, Color32::from_gray(90)) {
                ui.add(img);
            }
            let te = egui::TextEdit::singleline(&mut self.search)
                .hint_text(format!("Search features ({})", crate::keys("⌘F")))
                .frame(false)
                .text_color(Color32::from_gray(20))
                .desired_width(f32::INFINITY);
            inner = Some(ui.add(te));
        });
        let resp = inner.unwrap();
        if self.focus_search {
            resp.request_focus();
            self.focus_search = false;
        }
        let q = self.search.trim().to_string();
        if q.is_empty() {
            return;
        }
        let mut results = self.find(&q);
        // Places anywhere: a plugin's search for this server, else Nominatim on OSM servers (as iD searches).
        let plugin_search = self.plugins.iter().find_map(|p| p.place_search(self));
        let osm = self.server_info().supports(Feature::OsmServices);
        let worldwide = (osm || plugin_search.is_some()) && !results.iter().any(|r| matches!(r.2, Found::Place(_)) && r.1 == "Go to this location");
        if worldwide {
            let got = self.places.lock().unwrap().clone();
            match got {
                Some((asked, Ok(places))) if asked == q => {
                    for p in places.into_iter().take(8usize.saturating_sub(results.len()).max(3)) {
                        results.push((p.title, p.detail, Found::Place(project(p.lon, p.lat))));
                    }
                }
                Some((asked, Err(e))) if asked == q => results.push((format!("Place search failed: {e}"), "Try again".into(), Found::Worldwide)),
                Some((asked, _)) if asked == format!("…{q}") => results.push(("Searching worldwide…".into(), plugin_search.as_ref().map_or("OpenStreetMap Nominatim", |s| s.label.as_str()).into(), Found::Nothing)),
                _ => results.push(("Search worldwide…".into(), plugin_search.as_ref().map_or("Places and addresses anywhere (OpenStreetMap Nominatim)", |s| s.label.as_str()).into(), Found::Worldwide)),
            }
        }
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let mut chosen = (enter && !results.is_empty() && !matches!(results[0].2, Found::Nothing)).then_some(0);
        let row_h = 34.0;
        let list = Rect::from_min_size(box_rect.left_bottom() + vec2(0.0, 4.0), vec2(w, row_h * results.len().max(1) as f32 + 8.0));
        ui.painter().rect_filled(list, 5.0, Color32::from_white_alpha(245));
        if results.is_empty() {
            let g = one_line(ui, "No results in the loaded data", FontId::proportional(13.0), Color32::from_gray(90), list.width() - 18.0);
            ui.painter().galley(list.left_center() + vec2(10.0, -g.size().y / 2.0), g, Color32::from_gray(90));
        }
        for (i, (title, sub, _)) in results.iter().enumerate() {
            let r = Rect::from_min_size(list.left_top() + vec2(4.0, 4.0 + i as f32 * row_h), vec2(w - 8.0, row_h));
            let resp = ui.interact(r, ui.id().with(("search_hit", i)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, 4.0, Color32::from_rgb(220, 230, 255));
            }
            let text_w = r.width() - 16.0;
            let g = one_line(ui, title, FontId::proportional(13.5), Color32::from_gray(15), text_w);
            ui.painter().galley(r.left_top() + vec2(8.0, 3.0), g, Color32::from_gray(15));
            let g = one_line(ui, sub, FontId::proportional(11.0), Color32::from_gray(100), text_w);
            ui.painter().galley(r.left_bottom() + vec2(8.0, -3.0 - g.size().y), g, Color32::from_gray(100));
            if resp.clicked() {
                chosen = Some(i);
            }
        }
        if let Some(i) = chosen {
            match results[i].2 {
                Found::Feature(r) => {
                    self.zoom_to(r, rect);
                    self.select_listed(vec![r]);
                }
                Found::Place(p) => {
                    self.cam.center = p;
                    self.cam.zoom = self.cam.zoom.max(17.0);
                }
                Found::Worldwide => {
                    self.search_places(q.clone(), plugin_search, ui.ctx().clone());
                    return;
                }
                Found::Nothing => return,
            }
            self.search.clear();
        }
    }

    /// Asks the plugin's search (else Nominatim) for places matching `q`, in
    /// the background; the results show in the search list when they come.
    fn search_places(&mut self, q: String, plugin_search: Option<crate::plugin::PlaceSearch>, ctx: egui::Context) {
        let slot = self.places.clone();
        *slot.lock().unwrap() = Some((format!("…{q}"), Ok(Vec::new())));
        std::thread::spawn(move || {
            let res = match plugin_search {
                Some(s) => (s.search)(&q),
                None => nominatim(&q),
            };
            *slot.lock().unwrap() = Some((q, res));
            crate::pacing::wake(&ctx);
        });
    }

    /// iD-style feature search: coordinates, ids, then names in the loaded data
    /// (nearest first).
    fn find(&self, q: &str) -> Vec<(String, String, Found)> {
        let mut out = Vec::new();
        if let Some((lat, lon)) = lat_lon(q) {
            out.push((format!("{lat}, {lon}"), "Go to this location".into(), Found::Place(crate::geo::project(lon, lat))));
            return out;
        }
        // "w123", "way/123", "n-5"
        let lower = q.to_lowercase();
        let id_ref = lower
            .split_once('/')
            .and_then(|(k, id)| Some(ERef { kind: Kind::parse(k)?, id: id.trim().parse().ok()? }))
            .or_else(|| {
                // Byte 1 may be inside a letter ("école").
                let (k, id) = lower.split_at_checked(1)?;
                let kind = match k {
                    "n" => Kind::Node,
                    "w" => Kind::Way,
                    "r" => Kind::Relation,
                    _ => return None,
                };
                Some(ERef { kind, id: id.parse().ok()? })
            });
        if let Some(r) = id_ref {
            if self.store.cur.get(r).is_some() {
                out.push((format!("{} {}", r.kind.as_str(), r.id), "Select this feature".into(), Found::Feature(r)));
            }
            return out;
        }
        let mut hits: Vec<(f64, String, String, ERef)> = Vec::new();
        let centre = self.cam.center;
        // An id a plugin knows how to look up (a tag to find it in).
        let id_search = self.plugins.iter().find_map(|p| p.id_search(q));
        let mut consider = |r: ERef, tags: &Tags, at: Option<[f64; 2]>, geom: crate::presets::Geom| {
            let title = if let Some(found) = &id_search {
                let id = &found.value;
                if !tags.get(found.tag).is_some_and(|v| v.split(';').any(|x| x == id)) {
                    return;
                }
                search_title(tags).unwrap_or_else(|| id.clone())
            } else {
                let Some(t) = search_match(tags, &lower) else { return };
                t
            };
            let d = at.map_or(f64::MAX, |p| (p[0] - centre[0]).hypot(p[1] - centre[1]));
            let kind = self.presets.match_tags(tags, geom).map(|i| self.presets.get(i).name.clone()).unwrap_or_else(|| r.kind.as_str().to_string());
            hits.push((d, title, kind, r));
        };
        use crate::presets::Geom;
        for n in self.store.cur.nodes.values() {
            if !n.tags.is_empty() {
                consider(ERef::node(n.id), &n.tags, Some(project(n.lon, n.lat)), Geom::Point);
            }
        }
        for w in self.store.cur.ways.values() {
            if !w.tags.is_empty() {
                let at = w.nodes.get(w.nodes.len() / 2).and_then(|n| self.node_world(*n));
                let geom = if w.is_closed() && style::is_area(&w.tags) { Geom::Area } else { Geom::Line };
                consider(ERef::way(w.id), &w.tags, at, geom);
            }
        }
        for r in self.store.cur.relations.values() {
            consider(ERef { kind: Kind::Relation, id: r.id }, &r.tags, None, Geom::Relation);
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0));
        // One row per name and type: a street split into many ways shows once.
        let mut seen = std::collections::HashSet::new();
        for (d, name, kind, r) in hits {
            if !seen.insert((name.clone(), kind.clone())) {
                continue;
            }
            let dist = if d < f64::MAX {
                let m = d * ground_factor(unproject(centre).1);
                if m < 1000.0 { format!("  ·  {m:.0} m away") } else { format!("  ·  {:.1} km away", m / 1000.0) }
            } else {
                String::new()
            };
            out.push((name, format!("{kind}{dist}"), Found::Feature(r)));
            if out.len() >= 8 {
                break;
            }
        }
        out
    }

    /// Markers where issues are, while the Issues pane is open (and a ring
    /// on the one you clicked).
    fn issue_markers(&self, ui: &mut egui::Ui, rect: Rect) {
        use crate::validate::Severity;
        let show_all = self.pane == Pane::Issues && self.selected.is_none();
        for issue in &self.issues {
            let focused = self.focus_issue == Some(issue.at);
            if !show_all && !focused {
                continue;
            }
            let p = self.cam.to_screen(issue.at, rect);
            if !rect.contains(p) {
                continue;
            }
            let c = match issue.severity {
                Severity::Error => Color32::from_rgb(230, 80, 70),
                Severity::Warning => Color32::from_rgb(240, 170, 40),
            };
            ui.painter().circle(p, 7.0, c, Stroke::new(2.0_f32, Color32::from_gray(20)));
            if focused {
                ui.painter().circle_stroke(p, 16.0, Stroke::new(2.5_f32, c));
            }
        }
    }

    /// The "zoom in" message and where it goes, if the map is zoomed out too
    /// far to load data.
    pub(super) fn zoom_message(&self, painter: &egui::Painter, rect: Rect) -> Option<(Rect, Arc<egui::Galley>)> {
        if !(self.cam.zoom < LOAD_ZOOM as f64 && self.auto_load) {
            return None;
        }
        let galley = painter.layout_no_wrap("Zoom in to 16 or more to load map data".to_string(), FontId::proportional(15.0), Color32::WHITE);
        let r = top_message_rect(self.below_banner(rect), galley.size(), 20.0, None);
        Some((r, galley))
    }

    fn mode_hint(&self, ui: &mut egui::Ui, rect: Rect) {
        let text = match self.mode {
            Mode::Browse => return,
            Mode::AddPoint => "Click on the map to add a point.  Esc to cancel.".to_string(),
            Mode::Plugin(id) => match self.plugins.iter().find_map(|p| p.mode_hint(id, self)) {
                Some(text) => text,
                None => return,
            },
            Mode::Ruler => "Ruler: click to measure. Enter or Esc ends a line; Esc again stops.".to_string(),
            Mode::Move if self.moving.as_ref().is_some_and(|m| m.pivot.is_some()) => "Rotating: move the mouse to turn it, click to place it.  Esc to cancel.".to_string(),
            Mode::Move => "Moving: click to place it.  Esc to cancel.".to_string(),
            Mode::DrawLine { last: None, area, .. } => {
                format!("Click on the map to start the {}.  Esc to cancel.", if area { "area" } else { "line" })
            }
            Mode::DrawLine { area: false, .. } => "Click to add nodes. Hold Shift for a right angle. Click the last node or press Enter to finish the line.".into(),
            Mode::DrawLine { area: true, .. } => "Click to add corners. Hold Shift for a right angle. Click the first node or press Enter to finish the area.".into(),
        };
        let font = FontId::proportional(14.0);
        let galley = ui.painter().layout_no_wrap(text, font, Color32::WHITE);
        let size = galley.size() + vec2(24.0, 12.0);
        let taken = self.zoom_message(ui.painter(), rect).map(|(r, _)| r);
        let r = top_message_rect(self.below_banner(rect), size, 52.0 - size.y / 2.0, taken);
        ui.painter().rect_filled(r, 14.0, Color32::from_black_alpha(190));
        ui.painter().galley(r.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }

    /// The scale bar's length in points and its label.
    fn scale_bar_size(&self) -> (f32, String) {
        let lat = unproject(self.cam.center).1;
        let metres_per_pt = ground_factor(lat) / self.cam.scale();
        let max_m = 120.0 * metres_per_pt;
        let mag = 10f64.powf(max_m.log10().floor());
        let nice = [5.0, 2.0, 1.0].iter().map(|f| f * mag).find(|v| *v <= max_m).unwrap_or(mag);
        let len = (nice / metres_per_pt) as f32;
        let label = if nice >= 1000.0 { format!("{} km", nice / 1000.0) } else { format!("{nice} m") };
        (len, label)
    }

    /// The plate behind the scale bar and zoom level (bottom left).
    pub(super) fn scale_bar_rect(&self, rect: Rect) -> Rect {
        let (len, label) = self.scale_bar_size();
        let base = rect.left_bottom() + vec2(14.0, -14.0);
        // Label text is about 7 points a character at 12 points.
        let w = (len + 6.0 + label.chars().count() as f32 * 7.0).max(40.0);
        Rect::from_min_max(base + vec2(-6.0, -28.0), base + vec2(w + 6.0, 6.0))
    }

    fn scale_bar(&self, ui: &mut egui::Ui, rect: Rect) {
        let (len, label) = self.scale_bar_size();
        let base = rect.left_bottom() + vec2(14.0, -14.0);
        let p = ui.painter();
        // A dark plate under the bar and its text, so they read over pins,
        // labels and pale imagery alike.
        p.rect_filled(self.scale_bar_rect(rect), 5.0, Color32::from_black_alpha(130));
        let stroke = Stroke::new(2.0_f32, Color32::WHITE);
        let shadow = Stroke::new(4.0_f32, Color32::from_black_alpha(140));
        for s in [shadow, stroke] {
            p.line_segment([base, base + vec2(len, 0.0)], s);
            p.line_segment([base, base + vec2(0.0, -6.0)], s);
            p.line_segment([base + vec2(len, 0.0), base + vec2(len, -6.0)], s);
        }
        p.text(base + vec2(len + 6.0, 0.0), Align2::LEFT_BOTTOM, label, FontId::proportional(12.0), Color32::WHITE);
        let zoom = format!("z{:.1}", self.cam.zoom);
        p.text(base + vec2(0.0, -10.0), Align2::LEFT_BOTTOM, zoom, FontId::proportional(11.0), Color32::from_white_alpha(200));
    }

    /// "Brisk X is available" with Download, Skip this version and a close
    /// button, when a newer release is known.
    fn update_notice(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(r) = self.updates.available().cloned() else { return };
        ui.separator();
        ui.label(format!("Brisk {} is available", r.version()));
        if ui.small_button("Download").clicked() {
            ctx.open_url(egui::OpenUrl::new_tab(r.page()));
        }
        if ui.small_button("Skip this version").clicked() {
            self.updates.skip();
        }
        if ui.small_button("✕").on_hover_text("Hide until Brisk starts again").clicked() {
            self.updates.close();
        }
    }

    pub(super) fn status_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let pos = self.pointer_coords().unwrap_or_default();
        let loading = self.loaded.values().filter(|s| **s == TileLoad::Loading).count();
        ui.horizontal(|ui| {
            ui.label(&self.status);
            self.update_notice(ui, ctx);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.monospace(pos).on_hover_text("Shift+K copies the coordinates under the mouse");
                if loading > 0 {
                    ui.spinner();
                    ui.small(format!("Loading {loading} areas"));
                }
                if self.show_perf {
                    let avg = |v: &VecDeque<f32>| if v.is_empty() { 0.0 } else { v.iter().sum::<f32>() / v.len() as f32 };
                    let dt = avg(&self.frame_dts);
                    ui.monospace(format!(
                        "{:.0} fps · cpu {:.2} ms · {} segs · build {:.1} ms · {} nodes {} ways  |",
                        if dt > 0.0 { 1000.0 / dt } else { 0.0 },
                        avg(&self.cpu_ms),
                        self.geo.segs.len(),
                        self.build_ms,
                        self.store.cur.nodes.len(),
                        self.store.cur.ways.len()
                    ));
                }
            });
        });
    }
}

/// The right-hand button column: its left x, top y and button size.
fn control_column(rect: Rect) -> (f32, f32, f32) {
    let size = 34.0;
    (rect.right() - size - 10.0, rect.center().y - 2.0 * size, size)
}

/// Where the search box sits on the map.
fn search_rect(rect: Rect) -> Rect {
    let w = 280.0_f32.min(rect.width() - 80.0);
    Rect::from_min_size(rect.left_top() + vec2(10.0, 10.0), vec2(w, 28.0))
}

/// Where a message of `size` goes at the top of the map `area` (the map
/// below any banners), `top` points down from its top edge, without covering
/// the search box or `taken` (a message already placed there). It is centred
/// on the map when it fits there; otherwise it is centred in the space right
/// of the search box, or, if that is too narrow, put below the search box.
/// If that lands on `taken`, it moves below `taken` and is placed again.
pub(super) fn top_message_rect(area: Rect, size: egui::Vec2, top: f32, taken: Option<Rect>) -> Rect {
    let gap = 8.0;
    let search = search_rect(area);
    let place = |y: f32| {
        let centred = Rect::from_min_size(egui::pos2(area.center().x - size.x / 2.0, y), size);
        if !centred.intersects(search.expand(gap)) {
            return centred;
        }
        let (left, right) = (search.right() + gap, area.right() - gap);
        if right - left >= size.x {
            let x = ((left + right) / 2.0 - size.x / 2.0).clamp(left, right - size.x);
            return Rect::from_min_size(egui::pos2(x, y), size);
        }
        let x = (area.center().x - size.x / 2.0).max(area.left());
        Rect::from_min_size(egui::pos2(x, y.max(search.bottom() + gap)), size)
    };
    let r = place(area.top() + top);
    match taken {
        Some(t) if r.intersects(t.expand(gap)) => place(t.bottom() + gap),
        _ => r,
    }
}

/// Mercator metres per screen point at zoom 0, times 256 (used to fit a box).
const WORLD_POINTS: f64 = 256.0;

/// The text a feature is found by, and the title to show, for a search
/// (lower case): its names (`name`, `ref`, `alt_name`, `old_name`, …, and
/// translations), then its address (`addr:*`, or a plugin's own kind).
fn search_match(tags: &Tags, lower: &str) -> Option<String> {
    let title = search_title(tags);
    let mut texts: Vec<String> = Vec::new();
    if let Some(n) = crate::appearance::display_name(tags) {
        texts.push(n);
    }
    for (k, v) in tags {
        let k = k.as_str();
        if k == "ref" || k.starts_with("name:") || ["alt_name", "old_name", "official_name", "short_name", "loc_name", "int_name", "reg_name", "brand"].contains(&k) {
            texts.extend(v.split(';').map(str::to_string));
        }
    }
    if let Some(name) = texts.iter().find(|t| t.to_lowercase().contains(lower)) {
        return Some(match &title {
            Some(t) if t != name => format!("{t} ({name})"),
            Some(t) => t.clone(),
            None => name.clone(),
        });
    }
    let addr = address_text(tags)?;
    let lower_addr = addr.to_lowercase();
    // Every word typed is in the address, in any order ("12 high st").
    let words: Vec<&str> = lower.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    (!words.is_empty() && words.iter().all(|w| lower_addr.contains(w))).then(|| match title {
        Some(t) => format!("{t}, {addr}"),
        None => addr,
    })
}

/// A feature's name, or its ref, for a search list row.
fn search_title(tags: &Tags) -> Option<String> {
    crate::appearance::display_name(tags).or_else(|| tags.get("ref").cloned())
}

/// A one-line address: "82 Elm Drive, Ashford, AB1 2HX".
pub(super) fn address_text(tags: &Tags) -> Option<String> {
    let get = |k: &str| tags.get(k).or_else(|| tags.get(&format!("{k}:en-Latn"))).filter(|v| !v.is_empty()).cloned();
    let mut parts = Vec::new();
    let street = [get("addr:housenumber"), get("addr:housename"), get("addr:street").or_else(|| get("addr:place"))].into_iter().flatten().collect::<Vec<_>>().join(" ");
    if !street.is_empty() {
        parts.push(street);
    }
    parts.extend([get("addr:city"), get("addr:postcode")].into_iter().flatten());
    if parts.is_empty() {
        return crate::appearance::address_text(tags);
    }
    Some(parts.join(", "))
}

/// Places matching `q` from OpenStreetMap's Nominatim.
fn nominatim(q: &str) -> Result<Vec<crate::plugin::Place>, String> {
    let agent = crate::http::agent(std::time::Duration::from_secs(10));
    let resp = agent
        .get("https://nominatim.openstreetmap.org/search")
        .query("q", q)
        .query("format", "jsonv2")
        .query("limit", "8")
        .call()
        .map_err(|e| e.to_string())?;
    let v: serde_json::Value = crate::http::read_json(resp).map_err(|e| e.to_string())?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let num = |k: &str| p.get(k).and_then(|x| x.as_str()).and_then(|x| x.parse::<f64>().ok());
            let name = p.get("display_name")?.as_str()?.to_string();
            let kind = p.get("type").and_then(|x| x.as_str()).unwrap_or("place").replace('_', " ");
            Some(crate::plugin::Place { title: name, detail: format!("{kind}  ·  worldwide"), lon: num("lon")?, lat: num("lat")? })
        })
        .collect())
}

/// "lat, lon" (or "lat lon"): exactly two numbers and nothing else, so an
/// address with two numbers in it ("Unit 4, 22 Main Street") isn't one.
fn lat_lon(q: &str) -> Option<(f64, f64)> {
    let parts: Vec<&str> = q.split([',', ' ']).filter(|s| !s.is_empty()).collect();
    let [lat, lon] = parts[..] else { return None };
    let (lat, lon): (f64, f64) = (lat.parse().ok()?, lon.parse().ok()?);
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn only_two_bare_numbers_are_a_location() {
        assert_eq!(lat_lon("52.67, -2.44"), Some((52.67, -2.44)));
        assert_eq!(lat_lon("52.67 -2.44"), Some((52.67, -2.44)));
        assert_eq!(lat_lon("Unit 4, 22 Main Street"), None);
        assert_eq!(lat_lon("12 High Street 3"), None);
        assert_eq!(lat_lon("95, 10"), None);
    }

    #[test]
    fn addresses_and_other_names_are_found() {
        let shop = tags(&[("name", "The Works"), ("addr:street", "Mill Lane"), ("addr:postcode", "AB1 4DE"), ("addr:city", "Ashford")]);
        assert_eq!(search_match(&shop, "works").as_deref(), Some("The Works"));
        assert_eq!(search_match(&shop, "ab1 4de").as_deref(), Some("The Works, Mill Lane, Ashford, AB1 4DE"));
        let house = tags(&[("addr:housenumber:en-Latn", "12"), ("addr:street:en-Latn", "High Street"), ("address_point", "yes")]);
        assert_eq!(search_match(&house, "12 high").as_deref(), Some("12 High Street"));
        assert_eq!(search_match(&house, "13 high"), None);
        let pub_ = tags(&[("name", "The Crown"), ("alt_name", "Crown Inn")]);
        assert_eq!(search_match(&pub_, "inn").as_deref(), Some("The Crown (Crown Inn)"));
    }
}

#[cfg(test)]
mod top_message_tests {
    use super::*;

    #[test]
    fn top_message_never_covers_the_search_box() {
        for banner in [0.0_f32, 30.0] {
            for width in [300.0_f32, 500.0, 800.0, 1600.0] {
                let rect = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(width, 700.0));
                let area = Rect::from_min_max(rect.left_top() + vec2(0.0, banner), rect.right_bottom());
                for (size, top) in [(vec2(290.0, 20.0), 20.0), (vec2(420.0, 26.0), 39.0)] {
                    let r = top_message_rect(area, size, top, None);
                    assert!(!r.intersects(search_rect(area)), "width {width} banner {banner} size {size:?}");
                    if width >= size.x + 16.0 {
                        assert!(r.left() >= area.left() && r.right() <= area.right(), "width {width} size {size:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn hint_and_zoom_message_do_not_overlap() {
        for banner in [0.0_f32, 30.0] {
            for width in [300.0_f32, 500.0, 800.0, 1600.0] {
                let rect = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(width, 700.0));
                let area = Rect::from_min_max(rect.left_top() + vec2(0.0, banner), rect.right_bottom());
                let zoom = top_message_rect(area, vec2(290.0, 19.0), 20.0, None);
                for w in [420.0, 250.0] {
                    let hint = top_message_rect(area, vec2(w, 26.0), 39.0, Some(zoom));
                    assert!(!hint.intersects(zoom), "width {width} banner {banner} hint {w}");
                    assert!(!hint.intersects(search_rect(area)), "width {width} banner {banner} hint {w}");
                }
                assert!(!zoom.intersects(search_rect(area)));
            }
        }
    }

    #[test]
    fn top_message_is_centred_on_a_wide_map() {
        let area = Rect::from_min_size(egui::pos2(300.0, 30.0), vec2(1600.0, 700.0));
        let r = top_message_rect(area, vec2(290.0, 20.0), 20.0, None);
        assert_eq!(r.center().x, area.center().x);
        assert_eq!(r.top(), area.top() + 20.0);
    }
}

/// Lays text out as a single line, cut off with "…" if it is wider than `max_width`.
fn one_line(ui: &egui::Ui, text: &str, font_id: FontId, color: Color32, max_width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font_id, color);
    job.wrap.max_width = max_width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

#[cfg(test)]
mod non_ascii_search_tests {
    use super::*;

    #[test]
    fn a_search_starting_with_a_non_ascii_letter_does_not_crash() {
        let mut app = crate::app::test_app();
        for q in ["\u{c9}cole", "\u{d6}denplan", "\u{6771}\u{4eac}"] {
            assert!(app.find(q).is_empty());
        }
        let a = app.store.add_node(0.0, 0.0, Tags::new());
        let b = app.store.add_node(0.001, 0.0, Tags::new());
        let way = app.store.start_way(a, b);
        assert_eq!(app.find(&format!("w{way}")).len(), 1);
    }
}
