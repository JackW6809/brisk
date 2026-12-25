//! Stacked points on the map: one round marker with a count where tagged
//! points sit on the same spot (see [`crate::stacks`]), and a "Features in
//! stack" panel listing what is in it. Clicking a row selects that feature
//! in the normal editor. Nothing is moved: members keep their positions.

use super::*;
use crate::stacks::{AddressRow, Key, Kind as SKind, Mix, Stack};
use egui::RichText;

/// Marker size (diameter) in points.
const MARKER: f32 = 21.0;
const BLUE: Color32 = Color32::from_rgb(70, 130, 220);
const YELLOW: Color32 = Color32::from_rgb(255, 204, 0);
const GREEN: Color32 = Color32::from_rgb(153, 204, 153);
const GREY: Color32 = Color32::from_rgb(130, 130, 130);

/// The open stack panel.
#[derive(Default)]
pub struct StackUi {
    /// The stack shown in the panel.
    pub open: Option<Key>,
    /// The name filter above the tables.
    filter: String,
    /// The click that opened the panel unfolded it.
    opened_panel: bool,
    /// The stack and member a row was picked from, while that member stays
    /// selected: deleting it goes back to the stack.
    from: Option<(Key, Id)>,
    /// The stack's members left after such a delete, kept for when too few
    /// remain to be a stack (see [`crate::stacks::Stacks::build`]). Redone
    /// whenever the stacks are.
    rest: Option<Stack>,
}

fn colour(mix: Mix) -> Color32 {
    match mix {
        Mix::PoiOnly => BLUE,
        Mix::AddressOnly => YELLOW,
        Mix::Mixed => GREEN,
        Mix::CrossingOnly => GREY,
    }
}

/// A row of the panel's tables.
struct Row {
    id: Id,
    cells: Vec<String>,
}

/// A node as stacking sees it (id, lon, lat, kind), or None if it is left
/// out. Only shown nodes count. Points (and new untagged points) are
/// counted wherever they stand; a vertex of a way only if it is a crossing.
fn stack_item(store: &crate::osm::Store, features: &crate::features::Filter, n: &crate::osm::Node) -> Option<(Id, f64, f64, SKind)> {
    let parents = store.parent_ways(n.id);
    if n.tags.is_empty() && (n.id >= 0 || !parents.is_empty()) {
        return None;
    }
    let kind = if n.tags.is_empty() {
        SKind::Poi
    } else {
        match features.dataset() {
            Some(d) => d.stack_kind(&n.tags),
            None => crate::stacks::default_kind(&n.tags),
        }
    };
    let shown = if features.standalone(store, n.id) {
        n.id < 0 || features.point_shown(&n.tags)
    } else {
        kind == SKind::Crossing
            && (n.id < 0 || features.point_shown(&n.tags))
            && parents.iter().any(|w| store.cur.ways.get(w).is_none_or(|w| w.id < 0 || features.way_shown(w.id, &w.tags, w.is_closed())))
    };
    shown.then_some((n.id, n.lon, n.lat, kind))
}

/// The stacks of the data: a pure function of it and the feature filter,
/// so it runs on the map build's worker. Run when the map is rebuilt, so it
/// follows edits, deletes and the feature filter.
pub(super) fn stacks_of(store: &crate::osm::Store, features: &crate::features::Filter) -> crate::stacks::Stacks {
    crate::stacks::Stacks::build(store.cur.nodes.values().filter_map(|n| stack_item(store, features, n)))
}

impl App {
    /// The nodes at a spot as a group, even if too few to be a stack.
    fn stack_group(&self, key: Key) -> Option<Stack> {
        let items = self.store.cur.nodes.values().filter(|n| crate::stacks::key_of(n.lon, n.lat) == key).filter_map(|n| stack_item(&self.store, &self.features, n));
        crate::stacks::Stacks::group(key, items)
    }

    /// Puts in stacks found by [`stacks_of`] (here or on a worker).
    pub(super) fn set_stacks(&mut self, stacks: crate::stacks::Stacks) {
        self.stacks = stacks;
        // A panel kept open for too few members is redone from the current
        // nodes, so it follows moves and undo.
        if let Some(key) = self.stack_ui.rest.as_ref().map(|s| s.key) {
            self.stack_ui.rest = self.stack_group(key);
        }
        if self.shot_stack {
            if let Some(k) = self.stacks.iter().map(|s| s.key).next() {
                self.shot_stack = false;
                self.stack_ui.open = Some(k);
            }
        }
    }

    /// Is this stack drawn at the current zoom? Address points show from
    /// zoom 17, so a stack holding one does too.
    fn stack_drawn(&self, s: &Stack) -> bool {
        self.cam.zoom >= 16.0 && (self.cam.zoom >= APT_MIN_ZOOM || s.count(SKind::Address) == 0)
    }

    /// Is this node drawn as part of a stack marker, in place of its own pin?
    pub(super) fn stack_hides(&self, id: Id) -> bool {
        self.selected != Some(ERef::node(id)) && self.stacks.of(id).is_some_and(|s| self.stack_drawn(s))
    }

    fn stack_centre(&self, s: &Stack, rect: Rect) -> Pos2 {
        self.cam.to_screen(project(s.pos.0, s.pos.1), rect)
    }

    /// Is the selected node a stack member whose own pin or dot is under
    /// this point? Its handle then wins over the stack marker, so it can be
    /// dragged out of the stack.
    pub(super) fn selected_member_at(&self, w: [f64; 2], p: Pos2, rect: Rect) -> bool {
        let Some(id) = self.selected.filter(|r| r.kind == Kind::Node).map(|r| r.id) else { return false };
        if !self.stacks.contains(id) {
            return false;
        }
        self.pin_at(w) == Some(id) || self.node_world(id).is_some_and(|n| self.cam.to_screen(n, rect).distance(p) <= 8.0)
    }

    /// The stack marker at a screen point.
    pub(super) fn stack_at(&self, p: Pos2, rect: Rect) -> Option<Key> {
        if self.stacks.is_empty() {
            return None;
        }
        self.stacks
            .iter()
            .filter(|s| self.stack_drawn(s))
            .map(|s| (s.key, self.stack_centre(s, rect).distance(p)))
            .filter(|(_, d)| *d <= MARKER / 2.0 + 1.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(k, _)| k)
    }

    /// The markers, over the pins. Only those in view are drawn. The one
    /// under `over` (the pointer) is lighter, with a white ring.
    pub(super) fn draw_stacks(&self, painter: &egui::Painter, rect: Rect, over: Option<Pos2>) {
        let view = rect.expand(MARKER);
        let hovered = over.and_then(|p| self.stack_at(p, rect));
        for s in self.stacks.iter() {
            if !self.stack_drawn(s) {
                continue;
            }
            let c = self.stack_centre(s, rect);
            if !view.contains(c) {
                continue;
            }
            let open = self.stack_ui.open == Some(s.key);
            let hover = hovered == Some(s.key);
            let ring = if open || hover { Stroke::new(2.5_f32, Color32::WHITE) } else { Stroke::new(1.5_f32, Color32::from_gray(0x33)) };
            let fill = if hover { colour(s.mix()).lerp_to_gamma(Color32::WHITE, 0.3) } else { colour(s.mix()) };
            painter.circle(c, MARKER / 2.0, fill, ring);
            painter.text(c, egui::Align2::CENTER_CENTER, s.members.len().to_string(), egui::FontId::proportional(12.0), Color32::WHITE);
        }
        // A selected member keeps a handle above its marker, so it's clear
        // which point a drag will move.
        if let Some(id) = self.selected.filter(|r| r.kind == Kind::Node).map(|r| r.id).filter(|id| self.stacks.contains(*id)) {
            if let Some(w) = self.node_world(id) {
                let p = self.cam.to_screen(w, rect);
                if view.contains(p) {
                    painter.circle(p, 5.0, Color32::WHITE, Stroke::new(2.5_f32, Color32::from_rgb(0x1e, 0x88, 0xe5)));
                }
            }
        }
    }

    /// A map click on a stack marker opens its panel.
    pub(super) fn stack_click(&mut self, ctx: &egui::Context, p: Option<Pos2>, rect: Rect) -> bool {
        let Some(key) = p.and_then(|p| self.stack_at(p, rect)) else { return false };
        let was_open = self.rail_open && self.selected.is_none() && self.multi.is_empty();
        if self.stack_ui.open.is_none() {
            self.stack_ui.opened_panel = !was_open;
        }
        if self.stack_ui.open != Some(key) {
            self.stack_ui.filter.clear();
            self.stack_ui.rest = None;
        }
        self.stack_ui.open = Some(key);
        ctx.request_repaint();
        self.deselect();
        self.rail_open = true;
        // So the panel isn't folded for the selection just dropped.
        self.rail_prev = (self.rail_sel(), self.pane);
        true
    }

    /// Forgets the member a row was picked from once it is no longer the
    /// selection, so only deleting it goes back to the stack.
    pub(super) fn stack_from_check(&mut self) {
        if let Some((_, id)) = self.stack_ui.from {
            if self.selected != Some(ERef::node(id)) {
                self.stack_ui.from = None;
            }
        }
    }

    /// Deleting the member picked from a stack panel goes back to that
    /// stack's panel, even if one member is left. Run just after the delete,
    /// before the selection is dropped. If nothing is left there, nothing
    /// reopens.
    pub(super) fn stack_after_delete(&mut self, r: ERef) {
        let Some((key, id)) = self.stack_ui.from.take() else { return };
        if r.kind != Kind::Node || r.id != id {
            return;
        }
        let Some(rest) = self.stack_group(key) else { return };
        self.stack_ui.rest = Some(rest);
        self.stack_ui.open = Some(key);
        self.stack_ui.opened_panel = false;
        self.rail_open = true;
        // So the panel isn't folded for the selection dropped next.
        self.rail_prev = (None, self.pane);
    }

    /// Closes the panel, folding the side panel if the stack opened it.
    pub(super) fn stack_close(&mut self) {
        self.stack_ui.rest = None;
        if self.stack_ui.open.take().is_some() && std::mem::take(&mut self.stack_ui.opened_panel) && self.pane == Pane::Start && self.rail_sel().is_none() {
            self.rail_open = false;
            self.rail_prev = (None, self.pane);
        }
    }

    /// Closes the panel for a pane chosen on the rail. True if it was open.
    pub(super) fn stack_dismiss(&mut self) -> bool {
        self.stack_ui.opened_panel = false;
        self.stack_ui.rest = None;
        self.stack_ui.open.take().is_some()
    }

    /// Adds a point as the Point tool does (with the next address, where the
    /// data has one) and selects it.
    pub(super) fn add_point_at(&mut self, lon: f64, lat: f64) {
        let (tags, note) = self.next_address_tags();
        let has_address = !tags.is_empty();
        let id = self.store.add_node(lon, lat, tags);
        self.last_added = Some((self.server, id));
        self.selected = Some(ERef::node(id));
        self.mode = Mode::Browse;
        self.open_panel_for_new();
        self.status = match (has_address, note) {
            (true, _) => "Point added with the next address: check it in the side panel".into(),
            (false, Some(why)) => format!("Point added: {why}"),
            (false, None) => "Point added: give it tags in the side panel".into(),
        };
    }

    /// The "Features in stack" panel. False if none is open.
    pub(super) fn stack_panel(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(key) = self.stack_ui.open else { return false };
        // Edits and the filter are followed: a stack that is no longer one
        // closes the panel.
        // One reopened by a delete may be down to a single member.
        let Some(mut stack) = self.stacks.get(key).cloned().or_else(|| self.stack_ui.rest.clone().filter(|s| s.key == key)) else {
            self.stack_close();
            return false;
        };
        // Members deleted since the stacks were found are left out.
        stack.members.retain(|m| self.store.cur.nodes.contains_key(&m.id));
        if stack.members.is_empty() {
            self.stack_close();
            return false;
        }
        let mut close = false;
        ui.horizontal(|ui| {
            ui.heading("Features in stack");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("✕").on_hover_text("Close").clicked();
            });
        });
        ui.separator();
        let mut add = false;
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.stack_ui.filter).hint_text("Filter by name").desired_width(ui.available_width() - 34.0));
            let can = self.can_edit() && !self.area_locked();
            add = ui.add_enabled(can, egui::Button::new("+")).on_hover_text("Add a new point at the stack's position").clicked();
        });
        let needle = self.stack_ui.filter.trim().to_lowercase();
        let (pois, addresses, crossings) = self.stack_rows(&stack, &needle);
        let mut pick: Option<Id> = None;
        let mut table = |ui: &mut egui::Ui, title: &str, head: &[&str], rows: &[Row]| {
            if rows.is_empty() {
                return;
            }
            ui.add_space(6.0);
            ui.label(RichText::new(format!("{title} ({})", rows.len())).strong());
            // Columns: the first takes the space left, the rest are as wide
            // as their widest cell (up to a limit).
            let ncol = head.len();
            let fixed: Vec<f32> = (1..ncol)
                .map(|i| {
                    let w = |t: &str| ui.painter().layout_no_wrap(t.to_string(), egui::TextStyle::Body.resolve(ui.style()), Color32::WHITE).size().x;
                    rows.iter().map(|r| w(&r.cells[i])).chain([w(head[i])]).fold(0.0_f32, f32::max).min(110.0)
                })
                .collect();
            let gap = ui.spacing().item_spacing.x;
            let pad = 4.0;
            let total = ui.available_width();
            // In a narrow panel the fixed columns shrink in proportion, so
            // every column fits the row (the first keeps at least 60).
            let room = (total - gap * ncol as f32 - pad * 2.0).max(0.0);
            let want: f32 = fixed.iter().sum();
            let first_min = 60.0_f32.min(room);
            let scale = if want > room - first_min && want > 0.0 { ((room - first_min) / want).max(0.0) } else { 1.0 };
            let fixed: Vec<f32> = fixed.iter().map(|w| w * scale).collect();
            let first = room - fixed.iter().sum::<f32>();
            let widths: Vec<f32> = std::iter::once(first).chain(fixed).collect();
            let row_h = ui.spacing().interact_size.y;
            let mut line = |ui: &mut egui::Ui, cells: Vec<&str>, id: Option<Id>, i: usize| {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(total, row_h), if id.is_some() { Sense::click() } else { Sense::hover() });
                if id.is_some() && resp.hovered() {
                    ui.painter().rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                } else if i % 2 == 1 {
                    ui.painter().rect_filled(rect, 2.0, ui.visuals().faint_bg_color);
                }
                let mut x = rect.left() + pad;
                for (c, w) in cells.iter().zip(&widths) {
                    let text = if c.is_empty() && id.is_some() && x == rect.left() + pad { "(none)" } else { c };
                    let colour = if id.is_none() { ui.visuals().weak_text_color() } else { ui.visuals().text_color() };
                    let clip = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(*w, row_h));
                    let galley = ui.painter().layout_no_wrap(text.to_string(), egui::TextStyle::Body.resolve(ui.style()), colour);
                    let cut = galley.size().x > *w;
                    let galley = if cut {
                        let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), egui::TextStyle::Body.resolve(ui.style()), colour);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(*w);
                        ui.painter().layout_job(job)
                    } else {
                        galley
                    };
                    ui.painter().with_clip_rect(clip).galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, colour);
                    if cut && resp.hovered() && ui.rect_contains_pointer(clip) {
                        egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), egui::Id::new(("stack_tip", text)), |ui| {
                            ui.label(*c);
                        });
                    }
                    x += w + gap;
                }
                if id.is_some() {
                    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then(|| pick = id);
                }
            };
            line(ui, head.to_vec(), None, 0);
            for (i, r) in rows.iter().enumerate() {
                line(ui, r.cells.iter().map(String::as_str).collect(), Some(r.id), i);
            }
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            table(ui, "Points of interest", &["Name", "Type"], &pois);
            table(ui, "Address points", &["Type", "House no.", "Unit"], &addresses);
            table(ui, "Crossings", &["Id"], &crossings);
        });
        if pois.is_empty() && addresses.is_empty() && crossings.is_empty() {
            ui.label("Nothing matches the filter.");
        }
        if let Some(id) = pick {
            self.stack_ui.open = None;
            self.stack_ui.opened_panel = false;
            self.stack_ui.rest = None;
            self.set_selection(vec![ERef::node(id)]);
            self.stack_ui.from = Some((key, id));
            self.rail_prev = (self.rail_sel(), self.pane);
        } else if add {
            self.stack_ui.open = None;
            self.stack_ui.opened_panel = false;
            self.stack_ui.rest = None;
            self.add_point_at(stack.pos.0, stack.pos.1);
            self.rail_prev = (self.rail_sel(), self.pane);
        } else if close {
            self.stack_close();
        }
        true
    }

    /// The rows for each table, those matching the filter.
    fn stack_rows(&self, s: &Stack, needle: &str) -> (Vec<Row>, Vec<Row>, Vec<Row>) {
        let (mut pois, mut addresses, mut crossings) = (Vec::new(), Vec::new(), Vec::new());
        let keep = |cells: &[&str]| needle.is_empty() || cells.iter().any(|c| c.to_lowercase().contains(needle));
        for m in &s.members {
            let Some(n) = self.store.cur.nodes.get(&m.id) else { continue };
            match m.kind {
                SKind::Poi => {
                    let name = crate::appearance::display_name(&n.tags).unwrap_or_default();
                    let kind = self
                        .presets
                        .match_tags(&n.tags, crate::presets::Geom::Point)
                        .map(|i| self.presets.get(i).name.clone())
                        .unwrap_or_else(|| if n.tags.is_empty() { "New point".into() } else { "Point".into() });
                    if keep(&[&name]) {
                        pois.push(Row { id: m.id, cells: vec![name, kind] });
                    }
                }
                SKind::Address => {
                    let a: AddressRow = match self.dataset() {
                        Some(d) => d.address_row(&n.tags),
                        None => crate::stacks::default_address_row(&n.tags),
                    };
                    if keep(&[&a.kind, &a.house, &a.unit]) {
                        addresses.push(Row { id: m.id, cells: vec![a.kind, a.house, a.unit] });
                    }
                }
                SKind::Crossing => {
                    let id = m.id.to_string();
                    if keep(&[&id]) {
                        crossings.push(Row { id: m.id, cells: vec![id] });
                    }
                }
            }
        }
        (pois, addresses, crossings)
    }
}
