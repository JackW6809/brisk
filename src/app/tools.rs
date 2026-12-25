//! Map tools: Prev/Next map views,
//! the Ruler, Move (M), copy and paste of roads (⌘C / ⌘V), and copying
//! an id a plugin looks up in the background (⇧V).

use super::*;
use eframe::egui::{vec2, FontId};

/// Map views, browser-style: a view is recorded once the map stops moving.
#[derive(Default)]
pub(crate) struct ViewHistory {
    views: Vec<([f64; 2], f64)>,
    at: usize,
    last: Option<([f64; 2], f64)>,
    since: f64,
    /// A Prev/Next jump: don't record it as a new view.
    jumped: bool,
}

/// Ruler lines in Mercator metres; the last one is being drawn when `open`.
#[derive(Default)]
pub(crate) struct Ruler {
    pub lines: Vec<Vec<[f64; 2]>>,
    pub open: bool,
    pub unit: usize,
}

pub(super) const UNITS: [(&str, f64); 6] =
    [("metres", 1.0), ("km", 1000.0), ("inches", 0.0254), ("feet", 0.3048), ("yards", 0.9144), ("miles", 1609.344)];

/// A Move in progress: the nodes as they were and where the mouse started.
pub(crate) struct Moving {
    pub anchor: Option<[f64; 2]>,
    /// The offset last applied, so a still pointer changes nothing.
    pub last: Option<(f64, f64)>,
    pub before: Vec<Node>,
    pub label: &'static str,
    /// Rotate (Shift+R): turn round this point instead of sliding.
    pub pivot: Option<[f64; 2]>,
}

/// Copied roads: their points (source node id, lon, lat) and tags. The
/// ids keep repeated nodes (a closed road's ends) one node when pasted.
pub(super) type Copied = Vec<(Vec<(Id, f64, f64)>, Tags)>;

/// Ground length of a line in metres (haversine).
pub(super) fn length_m(pts: &[[f64; 2]]) -> f64 {
    pts.windows(2).map(|w| haversine(unproject(w[0]), unproject(w[1]))).sum()
}

fn haversine(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, la2) = (a.1.to_radians(), b.1.to_radians());
    let (dla, dlo) = (la2 - la1, (b.0 - a.0).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().asin()
}

impl App {
    // ------------------------------------------------------- view history

    pub(super) fn track_view(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let v = (self.cam.center, self.cam.zoom);
        let h = &mut self.view_hist;
        if h.last != Some(v) {
            h.last = Some(v);
            h.since = now;
            return;
        }
        // Still for half a second: that's a view.
        if now - h.since < 0.5 {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
            return;
        }
        let same = |a: &([f64; 2], f64)| (a.0[0] - v.0[0]).abs() < 0.5 && (a.0[1] - v.0[1]).abs() < 0.5 && (a.1 - v.1).abs() < 0.01;
        if std::mem::take(&mut h.jumped) || h.views.get(h.at).is_some_and(same) {
            return;
        }
        if !h.views.is_empty() {
            h.views.truncate(h.at + 1);
        }
        h.views.push(v);
        if h.views.len() > 100 {
            h.views.remove(0);
        }
        h.at = h.views.len() - 1;
    }

    pub(super) fn can_view_step(&self, back: bool) -> bool {
        let h = &self.view_hist;
        if back {
            h.at > 0
        } else {
            h.at + 1 < h.views.len()
        }
    }

    pub(super) fn view_step(&mut self, back: bool) {
        if !self.can_view_step(back) {
            return;
        }
        let h = &mut self.view_hist;
        h.at = if back { h.at - 1 } else { h.at + 1 };
        let (c, z) = h.views[h.at];
        h.jumped = true;
        h.last = Some((c, z));
        self.cam.center = c;
        self.cam.zoom = z;
    }

    // -------------------------------------------------------------- ruler

    pub(super) fn ruler_click(&mut self, w: [f64; 2]) {
        let r = &mut self.ruler;
        if !r.open {
            r.lines.push(Vec::new());
            r.open = true;
        }
        r.lines.last_mut().unwrap().push(w);
    }

    /// Ends the line being measured; true if there was one.
    pub fn ruler_finish(&mut self) -> bool {
        let r = &mut self.ruler;
        if !r.open {
            return false;
        }
        r.open = false;
        if r.lines.last().is_some_and(|l| l.len() < 2) {
            r.lines.pop();
        }
        true
    }

    pub(super) fn draw_ruler(&self, painter: &egui::Painter, rect: Rect) {
        let ruler_on = self.mode == Mode::Ruler;
        if self.ruler.lines.is_empty() && !ruler_on {
            return;
        }
        let ink = Color32::from_rgb(255, 210, 40);
        let (unit, per) = UNITS[self.ruler.unit];
        let fmt = |m: f64| format!("{:.2} {unit}", m / per);
        for (i, line) in self.ruler.lines.iter().enumerate() {
            let mut pts: Vec<[f64; 2]> = line.clone();
            let live = self.ruler.open && i + 1 == self.ruler.lines.len();
            if live && ruler_on {
                pts.extend(self.pointer_world);
            }
            let screen: Vec<Pos2> = pts.iter().map(|p| self.cam.to_screen(*p, rect)).collect();
            painter.add(egui::Shape::line(screen.clone(), Stroke::new(3.0_f32, Color32::from_black_alpha(160))));
            painter.add(egui::Shape::line(screen.clone(), Stroke::new(1.5_f32, ink)));
            for p in &screen {
                painter.circle(*p, 3.5, ink, Stroke::new(1.0_f32, Color32::BLACK));
            }
            if let (Some(last), true) = (screen.last(), pts.len() >= 2) {
                let seg = length_m(&pts[pts.len() - 2..]);
                let text = format!("{}  (total {})", fmt(seg), fmt(length_m(&pts)));
                let g = painter.layout_no_wrap(text, FontId::proportional(13.0), Color32::WHITE);
                let r = Rect::from_min_size(*last + vec2(10.0, -24.0), g.size() + vec2(10.0, 6.0));
                painter.rect_filled(r, 4.0, Color32::from_black_alpha(200));
                painter.galley(r.min + vec2(5.0, 3.0), g, Color32::WHITE);
            }
        }
    }

    /// The Ruler's small window: units and Clear.
    pub(super) fn ruler_window(&mut self, ctx: &egui::Context, rect: Rect) {
        if self.mode != Mode::Ruler {
            return;
        }
        let mut close = false;
        egui::Window::new("Ruler")
            .collapsible(false)
            .resizable(false)
            .fixed_pos(rect.left_top() + vec2(12.0, 60.0))
            .show(ctx, |ui| {
                let (unit, per) = UNITS[self.ruler.unit];
                let current: Vec<[f64; 2]> = match (self.ruler.open, self.ruler.lines.last()) {
                    (true, Some(l)) => l.iter().copied().chain(self.pointer_world).collect(),
                    (_, Some(l)) => l.clone(),
                    _ => Vec::new(),
                };
                let seg = if current.len() >= 2 { length_m(&current[current.len() - 2..]) } else { 0.0 };
                ui.label(format!("Segment length: {:.2} {unit}", seg / per));
                ui.label(format!("Cumulative length: {:.2} {unit}", length_m(&current) / per));
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("ruler_unit").selected_text(unit).show_ui(ui, |ui| {
                        for (i, (u, _)) in UNITS.iter().enumerate() {
                            ui.selectable_value(&mut self.ruler.unit, i, *u);
                        }
                    });
                    if ui.button("Clear").on_hover_text("Remove every ruler line and stop measuring").clicked() {
                        close = true;
                    }
                });
                ui.small("Click to measure. Enter or Esc ends a line.");
            });
        if close {
            self.ruler = Ruler { unit: self.ruler.unit, ..Default::default() };
            self.mode = Mode::Browse;
        }
    }

    // --------------------------------------------------------------- move

    /// Why the selection can't be moved.
    pub(super) fn move_blocked(&self, r: ERef) -> Option<&'static str> {
        if let Some(why) = self.read_only_why(r) {
            return Some(why);
        }
        if r.kind == Kind::Relation {
            return Some("Relations can't be moved");
        }
        // The same points the pointer can't drag, by Move, Rotate and the rest.
        if let Some(why) = self.dataset().and_then(|d| crate::dataset::drag_blocked_why(d.as_ref(), &self.store, r)) {
            return Some(why);
        }
        if r.kind == Kind::Way && self.store.cur.ways.get(&r.id).is_some_and(|w| w.nodes.iter().any(|n| !self.store.cur.nodes.contains_key(n))) {
            return Some("This road runs outside the loaded map: move the map so all of it loads, then move it");
        }
        if r.kind == Kind::Way {
            let w = self.store.cur.ways.get(&r.id)?;
            let d = self.dataset()?;
            return crate::dataset::fixed_points_why(d.as_ref(), &self.store, w).or_else(|| d.move_blocked(&self.store, w));
        }
        None
    }

    pub(super) fn start_move(&mut self, r: ERef) {
        // Starting again keeps nothing of a move already under way.
        self.finish_move(false);
        if let Some(why) = self.move_blocked(r) {
            self.status = why.into();
            return;
        }
        let ids: Vec<Id> = match r.kind {
            Kind::Node => vec![r.id],
            Kind::Way => {
                let mut v = self.store.cur.ways.get(&r.id).map(|w| w.nodes.clone()).unwrap_or_default();
                v.sort_unstable();
                v.dedup();
                v
            }
            Kind::Relation => Vec::new(),
        };
        let before: Vec<Node> = ids.iter().filter_map(|id| self.store.cur.nodes.get(id).cloned()).collect();
        if before.is_empty() {
            return;
        }
        self.finish_drawing();
        // Only the moved feature is rebuilt each frame, not the whole map.
        let ids: Vec<Id> = before.iter().map(|n| n.id).collect();
        self.start_scoped_geometry(&ids);
        self.moving = Some(Moving { anchor: None, last: None, before, label: if r.kind == Kind::Node { "Move point" } else { "Move road" }, pivot: None });
        self.mode = Mode::Move;
        self.status = "Moving: click to place, Esc to cancel".into();
    }

    /// Follows the mouse while moving.
    pub(super) fn move_frame(&mut self) {
        let (Some(m), Some(w)) = (self.moving.as_mut(), self.pointer_world) else { return };
        let a = *m.anchor.get_or_insert(w);
        let (dx, dy) = (w[0] - a[0], w[1] - a[1]);
        if m.last == Some((dx, dy)) {
            return;
        }
        m.last = Some((dx, dy));
        // Rotating: the angle the mouse has turned round the pivot.
        let turn = m.pivot.map(|c| {
            let a = (w[1] - c[1]).atan2(w[0] - c[0]) - (a[1] - c[1]).atan2(a[0] - c[0]);
            (c, a.sin(), a.cos())
        });
        for n in &m.before {
            let p = project(n.lon, n.lat);
            let q = match turn {
                Some((c, sin, cos)) => {
                    let (x, y) = (p[0] - c[0], p[1] - c[1]);
                    [c[0] + x * cos - y * sin, c[1] + x * sin + y * cos]
                }
                None => [p[0] + dx, p[1] + dy],
            };
            let (lon, lat) = unproject(q);
            let mut moved = n.clone();
            moved.lon = lon;
            moved.lat = lat;
            self.store.set_live(Entity::Node(moved));
        }
    }

    /// Ends moving the selection: `keep` it where it is, or put it back.
    pub fn finish_move(&mut self, keep: bool) {
        let Some(m) = self.moving.take() else { return };
        if keep {
            let before = m.before.into_iter().map(|n| (ERef::node(n.id), Some(Entity::Node(n)))).collect();
            if self.store.commit_applied(m.label, before) {
                self.status = format!("{}d", m.label.replace("Move", "Moved").trim_end_matches('d'));
            }
        } else {
            for n in m.before {
                self.store.set_live(Entity::Node(n));
            }
            self.status = if m.pivot.is_some() { "Rotate cancelled" } else { "Move cancelled" }.into();
        }
        if self.mode == Mode::Move {
            self.mode = Mode::Browse;
        }
    }

    // -------------------------------------------------------- copy, paste

    /// ⌘C: copies the selected road (only roads are copied).
    pub(super) fn copy_selected(&mut self) {
        let Some(wid) = self.selected_way() else {
            self.status = "Select a road to copy it".into();
            return;
        };
        if let Some(why) = self.read_only_why(ERef::way(wid)) {
            self.status = format!("{why}: it can't be copied");
            return;
        }
        if let Some(why) = self.dataset().and_then(|d| crate::dataset::shape_locked_why(d.as_ref(), &self.store, ERef::way(wid))) {
            self.status = format!("{why}: it can't be copied");
            return;
        }
        let Some(w) = self.store.cur.ways.get(&wid) else { return };
        if w.nodes.iter().any(|n| !self.store.cur.nodes.contains_key(n)) {
            self.status = "This road runs outside the loaded map: move the map so all of it loads, then copy it".into();
            return;
        }
        let pts: Vec<(Id, f64, f64)> = w.nodes.iter().filter_map(|n| self.store.cur.nodes.get(n)).map(|n| (n.id, n.lon, n.lat)).collect();
        let mut tags = w.tags.clone();
        for k in self.dataset().map_or(&[][..], |d| d.not_copied()) {
            tags.remove(*k);
        }
        self.copied = Some(vec![(pts, tags)]);
        self.status = format!("Copied the road: {} pastes it at the mouse", crate::keys("⌘V"));
    }

    /// ⌘V: pastes the copied roads at the mouse and starts moving them.
    pub(super) fn paste(&mut self) {
        self.finish_move(false);
        // End any drawing first, so its own clean-up (which may undo a lone
        // start node) can't undo the paste.
        self.finish_drawing();
        let (Some(copied), Some(at)) = (self.copied.clone(), self.pointer_world) else {
            if self.copied.is_none() {
                self.status = format!("Nothing copied yet ({} copies a selected road)", crate::keys("⌘C"));
            }
            return;
        };
        // Whatever was copied, never paste a read-only feature.
        if let Some(d) = self.dataset() {
            if copied.iter().any(|(_, tags)| d.fixed_shape(tags)) {
                self.status = "The shape of this feature is fixed: it can't be pasted".into();
                return;
            }
            if copied.iter().any(|(_, tags)| d.read_only(tags)) {
                self.status = "This feature is read-only: it can't be pasted".into();
                return;
            }
        }
        // Centre of what was copied, moved to the mouse.
        let all: Vec<[f64; 2]> = copied.iter().flat_map(|(p, _)| p.iter().map(|(_, lo, la)| project(*lo, *la))).collect();
        if all.is_empty() {
            return;
        }
        let c = [all.iter().map(|p| p[0]).sum::<f64>() / all.len() as f64, all.iter().map(|p| p[1]).sum::<f64>() / all.len() as f64];
        let mut new_way = None;
        let mut changes: Vec<(ERef, Option<Entity>)> = Vec::new();
        for (pts, tags) in copied {
            let mut ids = Vec::new();
            let mut made: HashMap<Id, Id> = HashMap::new();
            for (src, lo, la) in &pts {
                if let Some(id) = made.get(src) {
                    ids.push(*id);
                    continue;
                }
                let p = project(*lo, *la);
                let (lon, lat) = unproject([p[0] - c[0] + at[0], p[1] - c[1] + at[1]]);
                let id = self.store.new_id();
                changes.push((ERef::node(id), Some(Entity::Node(Node { id, version: 0, lon, lat, tags: Tags::new() }))));
                ids.push(id);
                made.insert(*src, id);
            }
            let id = self.store.new_id();
            changes.push((ERef::way(id), Some(Entity::Way(crate::osm::Way { id, version: 0, nodes: ids, tags }))));
            new_way = Some(id);
        }
        self.store.commit("Paste", changes);
        if let Some(w) = new_way {
            self.selected = Some(ERef::way(w));
            self.start_move(ERef::way(w));
            if let Some(m) = &mut self.moving {
                m.anchor = Some(at);
                m.label = "Paste";
            }
        }
    }

    /// Puts what a background copy (`App::pending_copy`) found on the
    /// clipboard, or says why it didn't.
    pub(super) fn take_pending_copy(&mut self, ctx: &egui::Context) {
        let got = self.pending_copy.lock().unwrap().take();
        match got {
            Some(Ok((text, status))) => {
                ctx.copy_text(text);
                self.status = status;
            }
            Some(Err(status)) => self.status = status,
            None => {}
        }
    }

    /// The map's other shortcuts.
    pub(super) fn map_keys(&mut self, ctx: &egui::Context, editing: bool) {
        let short = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));
        if short(Modifiers::COMMAND, Key::ArrowLeft) {
            self.view_step(true);
        }
        if short(Modifiers::COMMAND, Key::ArrowRight) {
            self.view_step(false);
        }
        if short(Modifiers::COMMAND, Key::R) && self.origin.is_some() && !self.uploading {
            if self.dirty() {
                self.status = "Refresh data: save or undo your edits first".into();
            } else {
                self.refresh_data();
            }
        }
        if short(Modifiers::COMMAND, Key::S) && self.store.has_changes() {
            if let Some(lock) = self.save_block() {
                self.status = lock.save_key;
            } else if self.save_hidden() {
                self.status = format!("{} is read-only: edits can't be saved.", self.server_info().name);
            } else {
                self.pane = Pane::Save;
                self.rail_open = true;
            }
        }
        if short(Modifiers::COMMAND, Key::C) {
            self.copy_selected();
        }
        if short(Modifiers::COMMAND, Key::V) && editing {
            self.paste();
        }
        let plain = |k: Key| ctx.input(|i| i.modifiers.is_none() && i.key_pressed(k));
        if plain(Key::M) && editing {
            if let Some(r) = self.selected {
                self.start_move(r);
            }
        }
        if plain(Key::R) && self.origin.is_some() {
            if self.mode == Mode::Ruler {
                self.ruler_finish();
                self.mode = Mode::Browse;
            } else {
                // A line being drawn is finished (or its lone start dropped) first.
                self.finish_drawing();
                self.mode = Mode::Ruler;
            }
        }
        if plain(Key::Z) {
            if let Some(r) = self.selected {
                let rect = self.map_rect;
                self.zoom_to(r, rect);
            }
        }
        // Arrows pan 80 points (Alt: a whole screen), as in the editor.
        if self.mode != Mode::Move {
            let far = ctx.input(|i| i.modifiers.alt && !i.modifiers.command && !i.modifiers.shift);
            let step = if far { self.map_rect.width().min(self.map_rect.height()) } else { 80.0 };
            for (k, d) in [(Key::ArrowLeft, vec2(step, 0.0)), (Key::ArrowRight, vec2(-step, 0.0)), (Key::ArrowUp, vec2(0.0, step)), (Key::ArrowDown, vec2(0.0, -step))] {
                let pressed = ctx.input(|i| i.key_pressed(k) && !i.modifiers.command && !i.modifiers.shift);
                if pressed {
                    self.cam.pan_points(d);
                }
            }
        }
    }
}
