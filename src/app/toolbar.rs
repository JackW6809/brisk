//! The top of the window: the left rail and its pane buttons, icon buttons,
//! the toolbar (modes, undo, Save, server picker), switching server and
//! demo mode, and the wording for the Clear button.

use super::panes::ACCENT;
use super::*;
use egui::{vec2, Align2, FontId, RichText, TextureHandle};

impl App {
    /// The selection as the rail tracks it: a multi-selection counts as
    /// its first feature, so Shift-clicking a second one keeps the panel
    /// open, and folding the panel away doesn't look like a new selection.
    pub fn rail_sel(&self) -> Option<ERef> {
        self.selected.or_else(|| self.multi.first().copied())
    }

    /// Keeps `rail_prev` current and opens the panel when a pane is chosen
    /// from anywhere. Selecting or deselecting never opens or folds it: the
    /// panel's state is the user's, and it shows the selected feature
    /// whenever it is open.
    pub(super) fn sync_rail(&mut self) {
        let now = (self.rail_sel(), self.pane);
        if now != self.rail_prev {
            self.rail_open = rail_open_after(self.rail_open, self.rail_prev.1, self.pane);
            self.rail_prev = now;
        }
    }

    /// Opens the panel on the selected feature, for one the user has just
    /// drawn: it needs its type chosen there.
    pub(super) fn open_panel_for_new(&mut self) {
        self.rail_open = true;
        self.rail_prev = (self.rail_sel(), self.pane);
    }

    /// The icon rail down the left edge: one button per panel; a second
    /// click folds the panel away.
    pub(super) fn rail(&mut self, ui: &mut egui::Ui) {
        let issues = self.issues.len();
        let hidden = self.features.hidden_count();
        let editing = self.selected.is_some() || !self.multi.is_empty() || self.pane == Pane::Start;
        let mut items: Vec<(&str, String, Option<Pane>, Option<(usize, Color32)>)> = vec![
            ("fas-pen-to-square", if self.rail_sel().is_some() { "Feature editor".into() } else { "Edit the map".into() }, None, None),
            ("iD-icon-layers", "Background (B)".into(), Some(Pane::Background), None),
            ("iD-icon-data", "Map data (F)".into(), Some(Pane::MapData), None),
            (
                "iD-multipolygon",
                format!("Map features (U){}", if hidden > 0 { format!(": {hidden} hidden") } else { String::new() }),
                Some(Pane::Features),
                None,
            ),
            ("iD-icon-alert", format!("Issues (I){}", if issues > 0 { format!(": {issues}") } else { String::new() }), Some(Pane::Issues), None),
        ];
        for plugin in &self.plugins {
            for spec in plugin.panes() {
                if let Some(b) = plugin.pane_button(spec.id, self) {
                    items.push((spec.icon, b.tip, Some(Pane::Plugin(spec.id)), b.badge));
                }
            }
        }
        let mut click: Option<Option<Pane>> = None;
        let mut draw = |app: &mut App, ui: &mut egui::Ui, icon: &str, tip: &str, pane: Option<Pane>, badge: Option<(usize, Color32)>| {
            let active = app.rail_open
                && match pane {
                    None => editing,
                    Some(p) => app.selected.is_none() && app.pane == p,
                };
            let (r, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
            // Follows the light or dark theme, like the rest of the window.
            let dark = ui.visuals().dark_mode;
            let fill = if active {
                ACCENT
            } else if resp.hovered() {
                if dark { Color32::from_gray(60) } else { Color32::from_gray(200) }
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(r, 6.0, fill);
            let tint = if active {
                Color32::WHITE
            } else if dark {
                if resp.hovered() { Color32::WHITE } else { Color32::from_gray(185) }
            } else if resp.hovered() {
                Color32::from_gray(20)
            } else {
                Color32::from_gray(70)
            };
            if let Some(tex) = app.ui_icon(ui.ctx(), icon) {
                ui.painter().image(tex.id(), r.shrink(9.0), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
            }
            if pane == Some(Pane::Issues) && issues > 0 {
                let c = r.right_top() + vec2(-5.0, 5.0);
                ui.painter().circle_filled(c, 7.0, Color32::from_rgb(230, 160, 40));
                ui.painter().text(c, Align2::CENTER_CENTER, issues.min(99).to_string(), FontId::proportional(9.0), Color32::BLACK);
            }
            if let Some((n, colour)) = badge.filter(|(n, _)| *n > 0) {
                let c = r.right_top() + vec2(-5.0, 5.0);
                ui.painter().circle_filled(c, 7.0, colour);
                ui.painter().text(c, Align2::CENTER_CENTER, n.min(99).to_string(), FontId::proportional(9.0), Color32::BLACK);
            }
            if resp.on_hover_text(tip).clicked() {
                click = Some(pane);
            }
            ui.add_space(4.0);
        };
        ui.vertical_centered(|ui| {
            for (icon, tip, pane, badge) in &items {
                draw(self, ui, icon, tip, *pane, *badge);
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                draw(self, ui, "iD-icon-help", "Help (H)", Some(Pane::Help), None);
            });
        });
        match click {
            Some(None) => {
                if self.rail_open && editing {
                    self.rail_open = false;
                } else {
                    self.pane = Pane::Start;
                    self.rail_open = true;
                }
                self.rail_prev = (self.rail_sel(), self.pane);
            }
            Some(Some(p)) => self.toggle_pane(p),
            None => {}
        }
    }

    pub(super) fn ui_icon(&mut self, ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
        self.icons.get(ctx, &self.presets, name)
    }

    pub(super) fn icon_image(&mut self, ui: &egui::Ui, name: &str, size: f32, tint: Color32) -> Option<egui::Image<'static>> {
        let tex = self.ui_icon(ui.ctx(), name)?;
        Some(egui::Image::new((tex.id(), vec2(size, size))).tint(tint))
    }

    /// A toolbar-style button with an icon and a label.
    pub fn icon_button(&mut self, ui: &mut egui::Ui, icon: &str, text: &str, selected: bool, enabled: bool) -> egui::Response {
        let tint = if enabled { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
        let b = match self.icon_image(ui, icon, 16.0, tint) {
            Some(img) => egui::Button::image_and_text(img, text),
            None => egui::Button::new(text),
        };
        ui.add_enabled(enabled, b.selected(selected).min_size(vec2(0.0, 28.0)))
    }

    // ------------------------------------------------------------ toolbar

    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        let editing = self.origin.is_some() && self.can_edit();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // Prev / Next map view.
            for (back, glyph, tip) in [(true, "◀", format!("Previous map view ({})", crate::keys("⌘←"))), (false, "▶", format!("Next map view ({})", crate::keys("⌘→")))] {
                let can = self.can_view_step(back);
                let r = ui.add_enabled(can, egui::Button::new(RichText::new(glyph).size(13.0)).min_size(vec2(28.0, 28.0)));
                if r.on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                    self.view_step(back);
                }
            }
            ui.separator();
            let mut modes = vec![
                ("iD-icon-point", "Point", "1", Mode::AddPoint),
                ("iD-icon-line", "Line", "2", Mode::DrawLine { way: None, last: None, area: false }),
                ("iD-icon-area", "Area", "3", Mode::DrawLine { way: None, last: None, area: true }),
            ];
            // Some servers have no areas.
            if !self.server_info().supports(Feature::DrawAreas) {
                modes.pop();
            }
            for (icon, name, key, mode) in modes {
                let on = match (self.mode, mode) {
                    (Mode::DrawLine { area: a, .. }, Mode::DrawLine { area: b, .. }) => a == b,
                    (m, n) => m == n,
                };
                let r = self.icon_button(ui, icon, name, on, editing && !self.area_locked()).on_hover_text(format!("Add a {} ({key})", name.to_lowercase()));
                if r.clicked() {
                    if on {
                        self.finish_drawing();
                    } else {
                        self.finish_drawing();
                        self.deselect();
                        self.mode = mode;
                    }
                }
            }
            self.qa_toolbar(ui);
            ui.separator();
            let ul = self.store.undo.last().map(|e| e.label.clone());
            let r = self.icon_button(ui, "iD-icon-undo", "", false, ul.is_some() && editing);
            if r.on_hover_text(ul.map_or("Nothing to undo".into(), |l| format!("Undo: {l} ({})", crate::keys("⌘Z")))).clicked() {
                // A move in progress ends first, so its preview can't replay over history.
                self.finish_move(false);
                if let Some(l) = self.store.undo() {
                    self.status = format!("Undid: {l}");
                }
                self.after_history();
            }
            let rl = self.store.redo.last().map(|e| e.label.clone());
            let r = self.icon_button(ui, "iD-icon-redo", "", false, rl.is_some() && editing);
            if r.on_hover_text(rl.map_or("Nothing to redo".into(), |l| format!("Redo: {l} ({})", crate::keys("Shift-⌘Z")))).clicked() {
                // A move in progress ends first, so its preview can't replay over history.
                self.finish_move(false);
                if let Some(l) = self.store.redo() {
                    self.status = format!("Redid: {l}");
                }
                self.after_history();
            }
            self.undo_history_button(ui, editing);
            // Clear edits: undoes every edit at once, after asking. They stay
            // on the redo stack, so Redo brings them back one at a time.
            let n_undo = self.store.undo.len();
            let text = clear_text(n_undo, !self.store.clear_is_history_only());
            let r = ui.add_enabled(n_undo > 0 && editing, egui::Button::new(RichText::new("✖ Clear").size(13.0)).min_size(vec2(28.0, 28.0)));
            let r = r.on_hover_text(&text.tip).on_disabled_hover_text(&text.tip);
            let id = ui.make_persistent_id("clear_edits");
            if r.clicked() {
                ui.memory_mut(|m| m.toggle_popup(id));
            }
            let mut clear = false;
            egui::popup_below_widget(ui, id, &r, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                ui.set_min_width(240.0);
                ui.label(RichText::new(&text.title).strong());
                ui.small(&text.detail);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(text.button).color(Color32::from_rgb(240, 120, 100))).clicked() {
                        clear = true;
                        ui.memory_mut(|m| m.close_popup());
                    }
                    if ui.button("Cancel").clicked() {
                        ui.memory_mut(|m| m.close_popup());
                    }
                });
            });
            if clear {
                let mut steps = 0;
                // A move in progress ends first, so its preview can't replay over history.
                self.finish_move(false);
                while self.store.undo().is_some() {
                    steps += 1;
                }
                self.deselect();
                self.after_history();
                self.status = if text.changed {
                    format!("Cleared {steps} edit steps. Redo brings them back.")
                } else {
                    format!("Cleared {steps} undo steps; the map was already unchanged.")
                };
            }
            ui.separator();
            self.with_plugins_timed("p-toolbar", |p, app| p.toolbar(app, ui));
            // Lock Geometry: while on, a drag on the map only
            // pans, so points and lines can't be moved by accident.
            let on = self.geometry_locked;
            let b = egui::Button::new(RichText::new(if on { "🔒 Unlock Geometry" } else { "🔓 Lock Geometry" }).size(13.0)).selected(on).min_size(vec2(28.0, 28.0));
            let tip = if on { "Geometry is locked: dragging only pans the map. Click to enable dragging of map elements" } else { "Lock Geometry: stop map elements being dragged" };
            if ui.add(b).on_hover_text(tip).clicked() {
                self.geometry_locked = !on;
                self.status = if on { "Geometry unlocked: points and lines can be dragged" } else { "Geometry locked: dragging only pans the map" }.into();
            }
            // Ruler: measure distances on the map.
            let on = self.mode == Mode::Ruler;
            let r = ui.add_enabled(self.origin.is_some(), egui::Button::new(RichText::new("📏 Ruler").size(13.0)).selected(on).min_size(vec2(28.0, 28.0)));
            if r.on_hover_text("Ruler: measure distances (R)").clicked() {
                if on {
                    self.ruler_finish();
                    self.mode = Mode::Browse;
                } else {
                    self.finish_drawing();
                    self.mode = Mode::Ruler;
                }
            }
            ui.separator();
            // Refresh data: drop what is loaded and pull the
            // latest from the server. Only with no edits, so none are lost.
            let dirty = self.dirty();
            let can = self.origin.is_some() && !self.uploading && !dirty;
            let r = ui.add_enabled(can, egui::Button::new(RichText::new("⟳").size(16.0)).min_size(vec2(28.0, 28.0)));
            let tip = if dirty { "Refresh data: save or undo your edits first" } else { "Refresh data: load the latest map data from the server" };
            if r.on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                self.refresh_data();
            }
            // Before / after: flip between your edits and the original.
            let on = self.original.is_some();
            let has = on || self.store.has_changes();
            let b = egui::Button::new(RichText::new(if on { "◐ Original" } else { "◑ Original" }).size(13.0)).selected(on).min_size(vec2(28.0, 28.0));
            let tip = if on {
                "Showing the map before your edits. Click (or press `) to show your edits again"
            } else if has {
                "Show the map as it was before your edits, to compare (`)"
            } else {
                "No edits to compare yet"
            };
            if ui.add_enabled(has && !self.uploading, b).on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                self.toggle_original();
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.save_hidden() {
                    let n = self.store.feature_count();
                    let text = if n == 0 { "Save".to_string() } else { format!("Save  {n}") };
                    let r = self.icon_button(ui, "iD-icon-save", &text, self.pane == Pane::Save && self.selected.is_none(), n > 0);
                    let hover = match n {
                        0 => "No changes to save".to_string(),
                        1 => "Save your change to 1 feature".to_string(),
                        _ => format!("Save your changes to {n} features"),
                    };
                    if r.on_hover_text(hover).clicked() {
                        self.toggle_pane(Pane::Save);
                    }
                }
                let s = self.server_info();
                let (fg, bg) = if s.live {
                    (Color32::WHITE, Color32::from_rgb(190, 40, 40))
                } else {
                    (Color32::from_gray(30), Color32::from_rgb(200, 225, 200))
                };
                let label = if s.live { format!("LIVE: {}", s.name) } else { s.name.clone() };
                // The server badge: click it to switch server, as a menu.
                let locked = self.dirty() || self.uploading;
                let badge = egui::Button::new(RichText::new(format!("{label}  ⏷")).color(fg).small()).fill(bg).corner_radius(4.0);
                let r = ui.add(badge);
                let r = if locked {
                    r.on_hover_text("The server you are working on. Save or undo your edits to switch server.")
                } else {
                    r.on_hover_text("The server you are working on. Click to switch server.")
                };
                let id = ui.make_persistent_id("server_menu");
                if r.clicked() || std::mem::take(&mut self.open_server_menu) {
                    ui.memory_mut(|m| m.toggle_popup(id));
                }
                let mut pick = None;
                egui::popup_below_widget(ui, id, &r, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                    ui.set_min_width(220.0);
                    if locked {
                        ui.weak("Save or undo your edits first.");
                        ui.separator();
                    }
                    for (i, sv) in self.servers.iter().enumerate() {
                        let text = if sv.live && !sv.name.to_lowercase().contains("live") { format!("{}  (live)", sv.name) } else { sv.name.clone() };
                        if ui.add_enabled(!locked, egui::SelectableLabel::new(i == self.server, text)).clicked() {
                            pick = Some(i);
                        }
                    }
                });
                if let Some(i) = pick {
                    self.switch_server(i);
                }
            });
        });
        ui.add_space(2.0);
    }

    /// Moves to another server (no-op for the current one), dropping the
    /// loaded data. Callers make sure there are no unsaved edits.
    pub(super) fn switch_server(&mut self, server: usize) {
        if server == self.server || server >= self.servers.len() || self.dirty() {
            return;
        }
        self.enter_server(server);
    }

    /// Why demo mode can't be turned on or off now, if it can't.
    pub(super) fn demo_blocked(&self) -> Option<&'static str> {
        if self.dirty() || self.uploading {
            Some("Save or undo your edits first.")
        } else if self.signing_in.is_some() {
            // The sign-in answers with a server's place in the list, which
            // demo mode changes.
            Some("Finish or cancel signing in first.")
        } else {
            self.plugins.iter().find_map(|p| p.demo_blocked(self))
        }
    }

    /// Turns demo mode on or off: the server list is read again (OSM
    /// servers only in demo mode) and the plugins start afresh (adding
    /// nothing in demo mode). Off a plugin's server, demo mode moves to the
    /// local test server.
    pub(super) fn set_demo(&mut self, on: bool) {
        if on == crate::demo::on() || self.demo_blocked().is_some() {
            return;
        }
        crate::demo::set(on);
        let cur = self.servers[self.server].clone();
        self.servers = load_servers();
        self.with_plugins(|p, app| p.demo_changed(app, on));
        self.demo_pane();
        let same = |s: &Server| s.url == cur.url && s.name == cur.name;
        match self.servers.iter().position(same) {
            Some(i) => self.server = i,
            None => {
                let i = self.servers.iter().position(|s| !s.live).unwrap_or(0);
                self.enter_server(i);
            }
        }
        self.status = if on { "Demo mode: OpenStreetMap and the local test server only".into() } else { "Demo mode off".into() };
    }

    /// In demo mode, a plugin's pane gives way to Map data.
    pub(super) fn demo_pane(&mut self) {
        if crate::demo::on() && matches!(self.pane, Pane::Plugin(_)) {
            self.pane = Pane::MapData;
        }
    }

    /// Moves to `self.servers[server]`, dropping the loaded data.
    pub(super) fn enter_server(&mut self, server: usize) {
        self.server = server;
        self.last_added = None;
        self.last_addr = None;
        self.api = Api::new(self.servers[server].clone());
        if let Some(b) = &self.api.backend {
            b.warm_up();
        }
        self.whoami = None;
        self.origin = None;
        self.reset_data();
        self.drop_drawn();
        self.sync_mode();
        self.status = format!("Switched to {}", self.servers[server].name);
    }
}

/// Wording for the Clear button and its popup. Clear counts undo steps,
/// but steps can cancel out (draw a road, then delete it): then undoing
/// them all leaves the map as it is, nothing would be saved, and the popup
/// says so rather than offering to clear "edits" that aren't there.
struct ClearText {
    changed: bool,
    tip: String,
    title: String,
    detail: String,
    button: &'static str,
}

fn clear_text(n_undo: usize, changed: bool) -> ClearText {
    let steps = if n_undo == 1 { "1 step".to_string() } else { format!("{n_undo} steps") };
    if n_undo == 0 {
        ClearText { changed, tip: "No edits to clear".into(), title: String::new(), detail: String::new(), button: "Clear edits" }
    } else if changed {
        ClearText {
            changed,
            tip: format!("Clear all edits ({steps})"),
            title: if n_undo == 1 { "Clear 1 edit step?".into() } else { format!("Clear all {n_undo} edit steps?") },
            detail: "Redo brings them back, until you make a new edit.".into(),
            button: "Clear edits",
        }
    } else {
        ClearText {
            changed,
            tip: format!("No changes to save: your {steps} cancel out. Click to clear the undo history."),
            title: format!("Your {steps} cancel out: nothing to save."),
            detail: "Clearing only empties the undo history; the map stays as it is. Redo brings the steps back, until you make a new edit.".into(),
            button: "Clear history",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_says_when_steps_cancel_out() {
        let t = clear_text(10, true);
        assert_eq!(t.title, "Clear all 10 edit steps?");
        assert_eq!(t.button, "Clear edits");
        // Draw a road and delete it: 10 steps, nothing to save.
        let t = clear_text(10, false);
        assert!(t.title.contains("cancel out") && t.title.contains("nothing to save"), "{}", t.title);
        assert_eq!(t.button, "Clear history");
        assert!(t.tip.starts_with("No changes to save"));
        assert_eq!(clear_text(1, true).title, "Clear 1 edit step?");
        assert_eq!(clear_text(0, false).tip, "No edits to clear");
    }
}

/// Whether the panel is open after the pane changed from `was` to `now`: a
/// pane picked from anywhere opens it, and nothing else does.
fn rail_open_after(open: bool, was: Pane, now: Pane) -> bool {
    open || (now != was && now != Pane::Start)
}

#[cfg(test)]
mod rail_tests {
    use super::*;

    #[test]
    fn a_pane_choice_opens_the_panel() {
        assert!(rail_open_after(false, Pane::Start, Pane::Issues));
        assert!(rail_open_after(false, Pane::Issues, Pane::Save));
    }

    #[test]
    fn selecting_or_deselecting_leaves_the_panel_as_it_was() {
        // Neither changes the pane, so a closed panel stays closed and an
        // open one stays open.
        assert!(!rail_open_after(false, Pane::Start, Pane::Start));
        assert!(rail_open_after(true, Pane::Start, Pane::Start));
        assert!(!rail_open_after(false, Pane::Issues, Pane::Issues));
    }

    #[test]
    fn going_back_to_the_start_pane_does_not_open_it() {
        assert!(!rail_open_after(false, Pane::Issues, Pane::Start));
    }
}
