//! The window around the map: the toolbar, the side-panel panes, the map
//! controls (zoom, search, pane buttons, scale bar) and the status bar.
//! The layout follows iD's: modes and Save along the top, controls down the
//! right edge of the map, and one side panel that shows the feature editor
//! or the pane you opened.

use crate::plugin::PaneSection;
use super::*;
use egui::{vec2, RichText};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Start,
    Background,
    MapData,
    Features,
    Issues,
    Save,
    Help,
    /// A pane a plugin adds, by its id (see `Plugin::panes`).
    Plugin(&'static str),
}

impl Pane {
    fn title(self) -> &'static str {
        match self {
            Pane::Start => "",
            Pane::Background => "Background",
            Pane::MapData => "Map data",
            Pane::Features => "Map features",
            Pane::Issues => "Issues",
            Pane::Save => "Save changes",
            Pane::Help => "Help",
            Pane::Plugin(_) => "",
        }
    }
}

/// The blue of a selected button.
pub const ACCENT: Color32 = Color32::from_rgb(112, 146, 255);


impl App {
    /// Opens the pane, or folds the panel away if it is already showing.
    pub fn toggle_pane(&mut self, pane: Pane) {
        // An open note or Osmose issue covers the panes: choosing a pane
        // closes it, and shows that pane rather than folding it away.
        let qa_was_open = self.qa_dismiss() | self.stack_dismiss();
        if !qa_was_open && self.rail_open && self.pane == pane && self.selected.is_none() && self.multi.is_empty() {
            self.pane = Pane::Start;
            self.rail_open = false;
        } else {
            self.pane = pane;
            self.deselect();
            self.rail_open = true;
        }
        self.rail_prev = (self.rail_sel(), self.pane);
    }

    /// Folds the side panel away, as its « button does.
    pub fn fold_panel(&mut self) {
        self.pane = Pane::Start;
        self.rail_open = false;
        self.rail_prev = (self.rail_sel(), self.pane);
    }

    // ------------------------------------------------------------ side panel

    /// A button pressed from the keyboard may go with what it removed, egui
    /// would then drop its focus, and the next Backspace would delete the
    /// selected feature. An unseen widget of the panel takes the focus over.
    fn hold_focus(&self, ui: &mut egui::Ui) {
        let hold = egui::Id::new("side_panel_focus");
        let pass = ui.ctx().cumulative_pass_nr();
        let selected = self.selected.is_some() || self.multi.len() >= 2;
        let mut focus = ui.memory(|m| m.focused());
        // The control pressed, and the last pass it had the focus in.
        if let Some((id, seen)) = ui.data(|d| d.get_temp::<(egui::Id, u64)>(hold)) {
            if focus == Some(id) {
                ui.data_mut(|d| d.insert_temp(hold, (id, pass)));
            } else {
                // Only right after: the panel may have been folded since.
                // Still drawn means it gave the focus up itself (a text box).
                if focus.is_none() && selected && seen + 1 == pass && ui.ctx().read_response(id).is_none_or(|r| !r.sense.is_focusable()) {
                    ui.memory_mut(|m| m.request_focus(hold));
                    focus = Some(hold);
                }
                ui.data_mut(|d| d.remove::<(egui::Id, u64)>(hold));
            }
        }
        if focus == Some(hold) {
            // Not drawn with nothing selected, so egui lets go of it.
            if selected {
                ui.interact(Rect::from_min_size(ui.cursor().min, egui::Vec2::ZERO), hold, Sense::focusable_noninteractive());
            }
        } else if ui.input(|i| i.key_pressed(Key::Space) || i.key_pressed(Key::Enter)) {
            // Asked only now: reading a response can take the focus away.
            if let Some(r) = focus.and_then(|id| ui.ctx().read_response(id)) {
                // Floating windows may lie over the panel; its popups count.
                let in_panel = r.layer_id.order != egui::Order::Middle && ui.clip_rect().x_range().contains(r.rect.center().x) && r.rect.center().y >= ui.clip_rect().top();
                if in_panel {
                    ui.data_mut(|d| d.insert_temp(hold, (r.id, pass)));
                }
            }
        }
    }

    pub(super) fn side_panel(&mut self, ui: &mut egui::Ui, view: Rect) {
        self.hold_focus(ui);
        if self.multi.len() >= 2 {
            self.multi_ui(ui);
            return;
        }
        if self.selected.is_some() {
            self.selection_ui(ui);
            return;
        }
        if self.qa_panel(ui) {
            return;
        }
        if self.stack_panel(ui) {
            return;
        }
        // No Save pane where Save is hidden (a server switch or a restored
        // session could leave it open).
        if self.pane == Pane::Save && self.save_hidden() {
            self.pane = Pane::Start;
        }
        if self.pane != Pane::Start {
            ui.horizontal(|ui| {
                let title = match self.pane {
                    Pane::Plugin(id) => self
                        .plugins
                        .iter()
                        .find_map(|p| p.pane_title(id, self))
                        .or_else(|| self.plugins.iter().flat_map(|p| p.panes()).find(|s| s.id == id).map(|s| s.title))
                        .unwrap_or(""),
                    pane => pane.title(),
                };
                ui.heading(title);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("«").on_hover_text("Fold the panel away").clicked() {
                        self.pane = Pane::Start;
                        self.rail_open = false;
                        self.rail_prev = (self.rail_sel(), self.pane);
                    }
                });
            });
            ui.separator();
        }
        match self.pane {
            Pane::Start => self.pane_start(ui),
            Pane::Background => self.pane_background(ui),
            Pane::MapData => self.pane_map_data(ui, view),
            Pane::Features => self.pane_features(ui),
            Pane::Issues => self.issues_ui(ui),
            Pane::Save => self.pane_save(ui),
            Pane::Help => self.pane_help(ui),
            Pane::Plugin(id) => self.with_plugins(|p, app| {
                if p.panes().iter().any(|s| s.id == id) {
                    let t = std::time::Instant::now();
                    p.pane_ui(id, app, ui);
                    app.prof("p-pane", t.elapsed().as_secs_f32() * 1000.0);
                }
            }),
        }
    }

    /// Map features: show or hide groups of features, like iD's Map
    /// Features list (or a plugin's own groups for its data).
    fn pane_features(&mut self, ui: &mut egui::Ui) {
        let dataset = self.dataset().cloned();
        ui.small(match &dataset {
            Some(d) => format!("{} Hidden features aren't drawn and can't be selected.", d.features_help()),
            None => "iD's feature groups. Hidden features aren't drawn and can't be selected.".to_string(),
        });
        ui.add_space(6.0);
        let mut changed = false;
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            for g in self.features.groups() {
                let parent_on = g.parent.is_none_or(|p| self.features.on_with_parents(p));
                let mut on = self.features.is_on(g.key);
                let depth = self.features.depth(g.key);
                ui.horizontal(|ui| {
                    if depth > 0 {
                        ui.add_space(18.0 * depth as f32);
                    }
                    let r = ui.add_enabled(parent_on, egui::Checkbox::new(&mut on, g.label));
                    if r.changed() {
                        self.features.set(g.key, on);
                        changed = true;
                    }
                    // The colours the dataset draws this group's lines in, side by side.
                    let stripes = self.features.dataset().map(|d| d.group_swatch_stripes(g.key)).unwrap_or_default();
                    if !stripes.is_empty() {
                        let width = (3.0 * stripes.len() as f32).max(18.0);
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
                        let step = rect.width() / stripes.len() as f32;
                        for (i, c) in stripes.iter().enumerate() {
                            let [r, gr, b] = [(c >> 16) as u8, (c >> 8) as u8, *c as u8];
                            let y = rect.center().y;
                            let (x0, x1) = (rect.left() + step * i as f32, rect.left() + step * (i + 1) as f32);
                            ui.painter().line_segment([egui::pos2(x0, y), egui::pos2(x1, y)], egui::Stroke::new(2.5_f32, egui::Color32::from_rgb(r, gr, b)));
                        }
                    } else if let Some(c) = self.features.dataset().and_then(|d| d.group_swatch(g.key)) {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 10.0), egui::Sense::hover());
                        let [r, gr, b] = [(c >> 16) as u8, (c >> 8) as u8, c as u8];
                        ui.painter().line_segment([rect.left_center(), rect.right_center()], egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(r, gr, b)));
                    }
                });
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.link("Enable all").clicked() {
                self.features.set_all(true);
                changed = true;
            }
            if ui.link("Disable all").clicked() {
                self.features.set_all(false);
                changed = true;
            }
        });
        if let Some(note) = dataset.as_ref().and_then(|d| d.features_note()) {
            ui.add_space(6.0);
            ui.small(note);
        }
        if changed {
            if self.selected.is_some_and(|r| !self.ref_shown(r)) {
                self.deselect();
            }
            self.redraw_roads();
        }
    }

    fn pane_start(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.heading("Edit the map");
        ui.add_space(4.0);
        let hint = |ui: &mut egui::Ui, a: &str, b: &str| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(a).strong());
                ui.label(b);
            });
        };
        hint(ui, "Select:", "click a road, building or point to edit it here.");
        hint(ui, "Move:", "drag the map to pan; scroll to zoom.");
        hint(ui, "Reshape:", "select a line, then drag its nodes. Drag the small middle dots to add a node.");
        let add = if !self.server_info().supports(Feature::DrawAreas) {
            "choose Point or Line at the top, then click on the map."
        } else {
            "choose Point, Line or Area at the top, then click on the map."
        };
        hint(ui, "Add:", add);
        hint(ui, "Save:", "when you are done, press Save at the top right.");
        ui.add_space(10.0);
        if self.origin.is_none() {
            ui.colored_label(Color32::from_rgb(220, 150, 40), "No map data yet: zoom in to level 16 or more.");
        }
        let n = self.store.diff().len();
        if n > 0 {
            ui.label(format!("You have {n} unsaved changes."));
        }
        let issues = self.issues.len();
        if issues > 0 && ui.link(format!("{issues} issues in your edits")).clicked() {
            self.pane = Pane::Issues;
        }
        ui.add_space(10.0);
        ui.separator();
        ui.small("The icons on the left open each panel; click one again to fold the panel away.");
    }

    fn pane_background(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Imagery").strong());
        self.imagery_list_ui(ui);
        self.custom_imagery_ui(ui);
        ui.add_space(8.0);
        ui.label(RichText::new("Imagery opacity").strong());
        ui.add(egui::Slider::new(&mut self.tiles.opacity, 0.0..=1.0).show_value(false));
        ui.add_space(8.0);
        self.imagery_offset_ui(ui);
        ui.add_space(8.0);
        self.with_plugins(|p, app| {
            p.pane_section(PaneSection::Background, app, ui);
        });
    }

    /// Sign in / sign out for the current server.
    fn sign_in_ui(&mut self, ui: &mut egui::Ui) {
        let s = self.server_info().clone();
        let has_token = s.token.as_deref().is_some_and(|t| !t.is_empty());
        if let Some(cancel) = self.signing_in.clone() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Waiting for you to sign in in the browser…");
            });
            if ui.button("Cancel").clicked() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        }
        let mut took = false;
        self.with_plugins(|p, app| took = took || p.pane_section(PaneSection::SignIn, app, ui));
        if took {
            return;
        }
        if has_token {
            if self.whoami.is_none() {
                self.check_whoami(ui.ctx().clone());
            }
            if let Some(w) = &self.whoami {
                ui.label(w);
            }
            if s.token_from_brisk {
                let busy = self.uploading;
                if ui.add_enabled(!busy, egui::Button::new("Sign out")).clicked() {
                    self.sign_out();
                }
            } else {
                ui.small(format!("Using the token in {}.", crate::config_file_text("servers.json")));
            }
        } else if crate::osm::oauth::client_id(&s).is_some() {
            if let Some(w) = &self.whoami {
                ui.small(w);
            }
            if ui.button(format!("Sign in to {}", s.name)).clicked() {
                self.start_sign_in(ui.ctx().clone());
            }
            ui.small("Opens the server's sign-in page in your browser. Brisk never sees your password.");
        } else {
            ui.small("Sign-in isn't set up for this server yet (no OAuth 2 client ID). Browsing works without it.");
        }
    }

    fn pane_map_data(&mut self, ui: &mut egui::Ui, view: Rect) {
        ui.label(RichText::new("Server").strong());
        let has_changes = self.dirty();
        let mut server = self.server;
        ui.add_enabled_ui(!has_changes && !self.uploading, |ui| {
            egui::ComboBox::from_id_salt("server")
                .selected_text(self.servers[server].name.clone())
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for (i, s) in self.servers.iter().enumerate() {
                        ui.selectable_value(&mut server, i, &s.name);
                    }
                });
        });
        if has_changes {
            ui.small("Save or undo your edits before switching server.");
        }
        self.switch_server(server);
        let s = self.server_info().clone();
        ui.small(format!("{}{}", s.url, if s.live { "  (LIVE DATABASE)" } else { "" }));
        self.sign_in_ui(ui);
        ui.add_space(8.0);
        ui.label(RichText::new("Loading").strong());
        ui.checkbox(&mut self.auto_load, "Load data as I move the map (zoom 16+)");
        if ui.button("Load data in view").clicked() {
            let count = self.visible_load_tile_count(view);
            if count > 64 {
                self.status = format!("View too large ({count} tiles); zoom in");
            } else {
                for t in &self.visible_load_tiles(view) {
                    if matches!(self.loaded.get(t), Some(TileLoad::Failed(_))) {
                        self.loaded.remove(t);
                        self.tile_retry.remove(t);
                    }
                }
                self.auto_load = true;
            }
        }
        ui.add_space(8.0);
        self.custom_ui(ui);
        ui.add_space(8.0);
        self.qa_layers_ui(ui);
        self.photos_ui(ui);
        self.with_plugins(|p, app| {
            p.pane_section(PaneSection::MapData, app, ui);
        });
        ui.add_space(8.0);
        let mut demo = crate::demo::on();
        let blocked = self.demo_blocked();
        let r = ui
            .add_enabled(blocked.is_none(), egui::Checkbox::new(&mut demo, "Demo mode"))
            .on_hover_text("OpenStreetMap and the local test server only, for showing Brisk to others.");
        if let Some(why) = blocked {
            r.on_disabled_hover_text(why);
        }
        if demo != crate::demo::on() {
            self.set_demo(demo);
        }
        ui.add_space(8.0);
        ui.collapsing("Developer", |ui| {
            ui.checkbox(&mut self.map_follows_panel, "Move the map when the side panel opens");
            ui.checkbox(&mut self.show_perf, "Show frame times in the status bar");
            ui.small("The benchmark pans and zooms the map for 600 frames and reports frame times.");
            if ui.add_enabled(self.bench.is_none(), egui::Button::new("Run benchmark")).clicked() {
                self.start_bench();
            }
            if let Some(r) = &self.bench_result {
                ui.monospace(r);
            }
        });
    }

    /// The changeset `source` tag as chips, with iD's preset sources (plus
    /// any a plugin adds) and free text in an "Add…" list. Kept between uploads.
    /// The comment a save to a server with no source field sends: the
    /// chosen sources go at the end of the comment.
    pub(super) fn comment_with_sources(&self) -> String {
        let comment = self.comment.trim();
        let sources: Vec<String> = self.source_tag.split(';').map(str::trim).filter(|s| !s.is_empty()).map(|v| self.source_label(v)).collect();
        if sources.is_empty() {
            comment.to_string()
        } else {
            format!("{comment} (Sources: {})", sources.join(", "))
        }
    }

    /// The source values the list offers: iD's, then the plugins' (not in demo mode).
    fn source_presets(&self) -> Vec<(String, String)> {
        let own = SOURCE_PRESETS.iter().map(|(v, l)| (v.to_string(), l.to_string()));
        let theirs = self.plugins.iter().flat_map(|p| p.source_presets()).map(|(v, l)| (v.to_string(), l.to_string()));
        own.chain(theirs.filter(|_| !crate::demo::on())).collect()
    }

    /// The name shown for a source value ("aerial imagery" -> "Aerial Imagery").
    fn source_label(&self, v: &str) -> String {
        let all = SOURCE_PRESETS.iter().map(|(k, l)| (*k, *l)).chain(self.plugins.iter().flat_map(|p| p.source_presets()));
        all.into_iter().find(|(k, _)| *k == v).map_or(v.to_string(), |(_, l)| l.to_string())
    }

    /// A drop-down of saved comments: pick one to use it, drag to arrange, × to delete.
    fn saved_comments_ui(&mut self, ui: &mut egui::Ui) {
        use crate::saved_comments as sc;
        let mut list = sc::effective(&self.saved_comments);
        let mut changed = false;
        let mut pick: Option<String> = None;
        let mut remove = None;
        let mut mv: Option<(usize, usize)> = None;
        // The row being edited and its text; `commit` is set when the edit ends with Enter or a click away.
        let mut ed = self.editing_comment.take();
        let mut commit: Option<(usize, String)> = None;
        let n = list.len();
        let shown = egui::ComboBox::from_id_salt("saved_comments")
            .selected_text(RichText::new("Saved comments…").color(ui.visuals().weak_text_color()))
            .width(ui.available_width())
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                let row_h = ui.spacing().interact_size.y;
                let mut rects: Vec<egui::Rect> = Vec::with_capacity(n);
                let mut dragging: Option<usize> = None;
                let mut dropped = false;
                for (i, c) in list.iter().enumerate() {
                    if ed.as_ref().is_some_and(|(j, _)| *j == i) {
                        let (_, text) = ed.as_mut().expect("checked above");
                        // Esc cancels; taking it keeps the popup open.
                        let esc = ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
                        let r = ui.add_sized(
                            egui::vec2(ui.available_width(), row_h),
                            egui::TextEdit::singleline(text).margin(egui::Margin::symmetric(4, 2)),
                        );
                        rects.push(r.rect);
                        if esc {
                            ed = None;
                        } else if r.lost_focus() {
                            commit = ed.take();
                        } else if !r.has_focus() {
                            r.request_focus();
                        }
                        continue;
                    }
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), row_h),
                        egui::Sense::click_and_drag(),
                    );
                    rects.push(rect);
                    // Allocated after the row, so it wins where they overlap.
                    let x_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.right() - row_h, rect.top()),
                        egui::vec2(row_h, row_h),
                    );
                    let x_resp = ui.interact(x_rect, resp.id.with("delete"), egui::Sense::click());
                    let e_rect = x_rect.translate(egui::vec2(-row_h, 0.0));
                    let e_resp = ui.interact(e_rect, resp.id.with("edit"), egui::Sense::click());
                    if resp.dragged() {
                        dragging = Some(i);
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    } else if x_resp.hovered() || e_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    } else if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    }
                    if resp.drag_stopped() {
                        dragging = Some(i);
                        dropped = true;
                    }
                    let hot = resp.hovered() || x_resp.hovered() || e_resp.hovered() || resp.dragged();
                    let painter = ui.painter().with_clip_rect(rect);
                    if hot {
                        painter.rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                    }
                    let color = if hot { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
                    let text_rect = egui::Rect::from_min_max(rect.min, egui::pos2(e_rect.left(), rect.bottom()));
                    let drawn = painter.with_clip_rect(text_rect).text(
                        egui::pos2(rect.left() + 4.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        c,
                        egui::TextStyle::Button.resolve(ui.style()),
                        color,
                    );
                    // A comment cut off at the × (or past its first line) shows in full on hover.
                    let cut = drawn.right() > text_rect.right() || drawn.height() > rect.height();
                    let resp = if cut && !resp.dragged() { resp.on_hover_text(c) } else { resp };
                    if hot {
                        let xc = if x_resp.hovered() { ui.visuals().strong_text_color() } else { ui.visuals().weak_text_color() };
                        painter.text(
                            x_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "×",
                            egui::TextStyle::Button.resolve(ui.style()),
                            xc,
                        );
                    }
                    if hot {
                        let ec = if e_resp.hovered() { ui.visuals().strong_text_color() } else { ui.visuals().weak_text_color() };
                        painter.text(
                            e_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "✏",
                            egui::TextStyle::Button.resolve(ui.style()),
                            ec,
                        );
                    }
                    if e_resp.on_hover_text("Edit").clicked() {
                        ed = Some((i, c.clone()));
                    } else if x_resp.on_hover_text("Delete this saved comment").clicked() {
                        remove = Some(i);
                    } else if resp.clicked() {
                        pick = Some(c.clone());
                        // A ComboBox popup is no menu, so `close_menu` would do nothing here.
                        ui.memory_mut(|m| m.close_popup());
                    }
                }
                if let (Some(from), Some(first), Some(last)) = (dragging, rects.first(), rects.last()) {
                    let list_rect = egui::Rect::from_min_max(first.min, last.max);
                    let ptr = ui.input(|i| i.pointer.latest_pos());
                    // Only over the list: releasing elsewhere cancels.
                    let before = ptr
                        // Only the visible part: a scrolled list has rows outside the popup.
                        .filter(|p| list_rect.expand2(egui::vec2(0.0, row_h * 0.5)).intersect(ui.clip_rect()).contains(*p))
                        .map(|p| rects.iter().filter(|r| r.center().y < p.y).count());
                    if let Some(before) = before {
                        if dropped {
                            mv = Some((from, before));
                        } else if sc::drop_changes_order(from, before) {
                            let y = if before < rects.len() { rects[before].top() } else { list_rect.bottom() };
                            ui.painter().hline(
                                list_rect.x_range(),
                                y,
                                egui::Stroke::new(2.0_f32, ui.visuals().selection.bg_fill),
                            );
                        }
                    }
                }
                if list.is_empty() {
                    ui.weak("No saved comments");
                }
                ui.separator();
                let can = sc::can_add(&list, &self.comment);
                if ui.add_enabled(can, egui::Button::new("Save current comment")).clicked() {
                    sc::add(&mut list, &self.comment);
                    changed = true;
                }
                if !sc::is_default(&list) && ui.button("Restore defaults").clicked() {
                    list = sc::defaults();
                    changed = true;
                }
            });
        // Editing only lasts while the list is open. A click outside closes the
        // list before the text box reports losing focus, so that saves the edit
        // too (Esc has already dropped `ed`).
        if shown.inner.is_some() {
            self.editing_comment = ed;
        } else {
            self.editing_comment = None;
            commit = commit.or(ed);
        }
        let committed = commit.is_some_and(|(i, text)| sc::replace(&mut list, i, &text));
        if committed {
            changed = true;
            // Indices may have moved: let the next click start over.
            remove = None;
            mv = None;
            self.editing_comment = None;
        }
        if let Some(i) = remove {
            sc::remove(&mut list, i);
            changed = true;
        }
        if let Some((from, before)) = mv {
            sc::move_before(&mut list, from, before);
            changed = true;
        }
        if let Some(c) = pick {
            self.comment = c;
        }
        if changed {
            // Back to the built-in list: store nothing, so later defaults show.
            self.saved_comments = if sc::is_default(&list) { None } else { Some(list) };
        }
    }

    fn sources_ui(&mut self, ui: &mut egui::Ui) {
        let presets = self.source_presets();
        let label = |v: &str| presets.iter().find(|(k, _)| k == v).map_or(v.to_string(), |(_, l)| l.to_string());
        let mut vals: Vec<String> =
            self.source_tag.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            let mut remove = None;
            for (i, v) in vals.iter().enumerate() {
                if ui.button(format!("{} ×", label(v))).on_hover_text(format!("source={v} · click to remove")).clicked() {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                vals.remove(i);
                changed = true;
            }
        });
        let mut add: Option<String> = None;
        if self.inspector.open_combo.as_deref() == Some("sources") {
            self.inspector.open_combo = None;
            let id = ui.make_persistent_id(egui::Id::new("changeset_sources")).with("popup");
            ui.memory_mut(|m| m.open_popup(id));
        }
        let custom = &mut self.source_custom;
        egui::ComboBox::from_id_salt("changeset_sources")
            .selected_text(RichText::new("Add…").color(ui.visuals().weak_text_color()))
            .width(ui.available_width())
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                let r = ui.add(egui::TextEdit::singleline(custom).hint_text("Type to filter, or a new source"));
                if !r.has_focus() && custom.is_empty() {
                    r.request_focus();
                }
                let q = custom.trim().to_lowercase();
                let shown: Vec<(&str, &str)> = presets
                    .iter()
                    .map(|(v, l)| (v.as_str(), l.as_str()))
                    .filter(|(v, _)| !vals.iter().any(|x| x == v))
                    .filter(|(v, l)| q.is_empty() || v.to_lowercase().contains(&q) || l.to_lowercase().contains(&q))
                    .collect();
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !q.is_empty() {
                    // Enter takes the first match that starts with the text, else the text itself.
                    add = Some(
                        shown
                            .iter()
                            .find(|(v, l)| v.to_lowercase().starts_with(&q) || l.to_lowercase().starts_with(&q))
                            .map_or(custom.trim().to_string(), |(v, _)| v.to_string()),
                    );
                }
                for (v, l) in &shown {
                    if ui.selectable_label(false, *l).on_hover_text(format!("source={v}")).clicked() {
                        add = Some(v.to_string());
                    }
                }
                if !q.is_empty() && !shown.iter().any(|(v, l)| v.to_lowercase() == q || l.to_lowercase() == q)
                    && ui.selectable_label(false, format!("Add \"{}\"", custom.trim())).clicked() {
                        add = Some(custom.trim().to_string());
                    }
            });
        if let Some(v) = add {
            // Values are joined with ";", so a typed ";" would split into two.
            for part in v.split(';').map(str::trim).filter(|p| !p.is_empty()) {
                if !vals.iter().any(|x| x == part) {
                    vals.push(part.to_string());
                }
            }
            self.source_custom.clear();
            ui.memory_mut(|m| m.close_popup());
            changed = true;
        }
        if changed {
            self.source_tag = vals.join(";");
        }
    }

    fn pane_save(&mut self, ui: &mut egui::Ui) {
        let diff = self.store.diff();
        let count = |k| diff.iter().filter(|c| c.kind == k).count();
        if diff.is_empty() {
            ui.label("No changes to save.");
            return;
        }
        let n = self.store.feature_count();
        ui.label(RichText::new(if n == 1 { "1 feature changed".to_string() } else { format!("{n} features changed") }).strong());
        ui.small(format!(
            "Map objects: {} created, {} modified, {} deleted",
            count(ChangeKind::Create),
            count(ChangeKind::Modify),
            count(ChangeKind::Delete)
        ));
        self.review_section(ui);
        // An edit made by hand can settle one too.
        self.drop_settled_conflicts();
        if !self.conflicts.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(Color32::from_rgb(230, 90, 70), RichText::new("Conflicts with newer server changes").strong());
            ui.small("Someone changed these on the server since you loaded them. Choose which version to keep.");
            let mut act = None;
            for (i, c) in self.conflicts.iter().enumerate() {
                ui.group(|ui| {
                    if ui.link(format!("{} {}", c.r.kind.as_str(), c.r.id)).on_hover_text("Show on the map").clicked() {
                        act = Some((i, None));
                    }
                    for reason in &c.reasons {
                        ui.small(format!("• {reason}"));
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(c.can_keep(&self.store), egui::Button::new("Keep mine")).clicked() {
                            act = Some((i, Some(true)));
                        }
                        if ui.button("Use theirs").clicked() {
                            act = Some((i, Some(false)));
                        }
                    });
                });
            }
            match act {
                Some((i, Some(mine))) => self.resolve_conflict(i, mine),
                Some((i, None)) => {
                    let r = self.conflicts[i].r;
                    let view = self.view;
                    self.zoom_to(r, view);
                }
                None => {}
            }
        }
        // With "Everything loaded" checked, errors on features you haven't
        // touched are listed in Issues but don't stop you saving: Save checks
        // the edit's own issues (save_issues).
        // Up to date while this pane is open (the checks otherwise wait for
        // the map to be still).
        if self.issues_rev != self.store.revision && self.drag.is_none() && self.moving.is_none() {
            self.run_checks();
        }
        let blocking: Vec<String> = self.save_issues.iter().filter(|i| i.blocks_upload()).map(|i| i.message.clone()).collect();
        let warnings = self.save_issues.len() - blocking.len();
        if !blocking.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(Color32::from_rgb(230, 90, 70), "Fix these before saving:");
            for m in &blocking {
                ui.label(format!("• {m}"));
            }
        }
        if warnings > 0 && ui.link(format!("{warnings} warnings in your edits (you can still save)")).clicked() {
            self.pane = Pane::Issues;
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Changeset comment").strong());
        self.saved_comments_ui(ui);
        ui.add(
            egui::TextEdit::multiline(&mut self.comment)
                .hint_text("Briefly describe your changes")
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        let s = self.server_info().clone();
        // iD's counter: the OSM API takes 255 characters.
        let used = self.comment.trim().chars().count();
        let max = crate::validate::MAX_TAG_CHARS;
        if s.supports(Feature::CommentLimit) && used + 55 > max {
            if used > max {
                ui.colored_label(Color32::from_rgb(230, 90, 70), format!("{} characters too long: the comment will be cut at {max}", used - max));
            } else {
                ui.small(format!("{} characters left", max - used));
            }
        }
        ui.label(RichText::new("Sources").strong());
        self.sources_ui(ui);
        ui.checkbox(&mut self.keep_upload_settings, "Keep comment and sources for the next upload")
            .on_hover_text("After an upload, keep the comment and the sources filled in, so you can split a long editing session into several changesets. The live-database confirmation is still asked every time.");
        ui.add_space(6.0);
        if s.live {
            ui.checkbox(&mut self.confirm_live, "I confirm this uploads to the live OpenStreetMap database");
        }
        let backend = s.backend();
        let confirm = backend.and_then(|b| b.save_confirm(&s));
        if let Some(text) = &confirm {
            if !self.comment.trim().is_empty() && backend.is_some_and(|b| b.sources_in_comment(&s)) {
                ui.small(format!("Sent as: {}", self.comment_with_sources()));
            }
            ui.checkbox(&mut self.confirm_live, text);
        }
        let token_ok = if backend.is_some() { s.can_upload() } else { s.token.as_deref().is_some_and(|t| !t.is_empty()) };
        if let Some(note) = backend.and_then(|b| b.save_note(&s)) {
            ui.small(note);
        } else if !token_ok {
            ui.small("Sign in first: Map data pane, under Server.");
        }
        let ready = token_ok
            && !self.comment.trim().is_empty()
            && blocking.is_empty()
            && self.conflicts.is_empty()
            && (!(s.live || confirm.is_some()) || self.confirm_live)
            && !self.uploading
            && self.drag.is_none()
            && self.moving.is_none();
        let label = if self.uploading { "Uploading…".to_string() } else { format!("Upload to {}", s.name) };
        if ui.add_enabled(ready, egui::Button::new(RichText::new(label).strong()).min_size(vec2(ui.available_width(), 30.0))).clicked() {
            self.start_upload(ui.ctx().clone());
        }
        if self.comment.trim().is_empty() {
            ui.small("A changeset comment is needed.");
        }
    }

    fn pane_help(&mut self, ui: &mut egui::Ui) {
        let rows: &[(&str, &str)] = &[
            ("Click", "Select a feature"),
            ("Drag map", "Pan"),
            ("Shift-click", "Add to or take out of the selection"),
            ("Shift-drag", "Lasso: add the nodes inside to the selection"),
            ("Shift-⌥-drag", "Lasso: add the whole features inside"),
            ("Scroll", "Zoom"),
            ("Drag a node", "Move it (on the selected line)"),
            ("Double-click a line", "Add a node"),
            ("1 / 2 / 3", "Add a point / line / area"),
            ("Shift (drawing)", "Snap the next segment to a right angle"),
            ("Enter or Esc", "Finish drawing"),
            ("Esc", "Deselect"),
            ("Delete", "Delete the selected feature"),
            ("X", "Split the line at the selected node"),
            ("O", "Make the selected closed way circular"),
            ("Q", "Square the corners (or the selected corner)"),
            ("C", "Merge the selected lines, or points into a line or area"),
            ("Shift+R", "Rotate the selection (click to place)"),
            ("E", "Extract the selected vertex's tags to a point"),
            ("⌘Z / Shift-⌘Z", "Undo / redo"),
            ("⌘F", "Search features"),
            ("Shift+K", "Copy the coordinates under the mouse"),
            ("Shift+N / 4", "OpenStreetMap notes layer / add a note"),
            ("M", "Move the selected feature (click to place)"),
            ("⌘C / ⌘V", "Copy the selected road / paste it at the mouse"),
            ("R", "Ruler"),
            ("⌘⇧M", "Measurement panel: length, area, nodes, centroid"),
            ("⌘⇧H", "History panel (OpenStreetMap): last editor, version, changeset"),
            ("Z", "Zoom to the selection"),
            ("⌘← / ⌘→", "Previous / next map view"),
            ("Arrows (⌥: a screen)", "Pan the map"),
            ("⌘R / ⌘S", "Refresh data / Save"),
            ("D / V / S", "Disconnect / Reverse / Straighten"),
            ("B / F / I / H", "Background / Map data / Issues / Help"),
        ];
        // The plugins' rows go after the editor row they name (none in demo mode).
        let extra: Vec<crate::plugin::ShortcutRow> =
            if crate::demo::on() { Vec::new() } else { self.plugins.iter().flat_map(|p| p.shortcut_rows()).collect() };
        let mut all: Vec<(&str, &str)> = Vec::new();
        for (k, v) in rows {
            all.push((k, v));
            all.extend(extra.iter().filter(|r| r.after == *k).map(|r| (r.keys, r.what)));
        }
        all.extend(extra.iter().filter(|r| !rows.iter().any(|(k, _)| *k == r.after)).map(|r| (r.keys, r.what)));
        for (i, (k, v)) in all.into_iter().enumerate() {
            let r = ui.horizontal(|ui| {
                ui.add_sized([110.0, 18.0], egui::Label::new(RichText::new(crate::keys(k)).strong()).truncate());
                ui.add(egui::Label::new(v).wrap());
            });
            if i % 2 == 0 {
                ui.painter().rect_filled(r.response.rect.expand(2.0), 3.0, ui.visuals().faint_bg_color);
            }
        }
        ui.add_space(12.0);
        ui.strong("Updates");
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.updates.running(), egui::Button::new("Check for updates…")).clicked() {
                self.updates.check_now(ui.ctx());
            }
            ui.small(format!("Brisk {}", crate::update_check::CURRENT));
        });
        if let Some(m) = &self.updates.message {
            ui.label(m);
        }
        let mut auto = self.updates.enabled();
        if ui.checkbox(&mut auto, "Check for updates automatically").on_hover_text("Once a day, Brisk asks GitHub for the newest release.").changed() {
            self.updates.set_enabled(auto);
        }
    }



    pub(super) fn issues_ui(&mut self, ui: &mut egui::Ui) {
        use crate::validate::{Scope, Severity};
        ui.horizontal(|ui| {
            ui.label("Check:");
            let before = self.issue_scope;
            ui.selectable_value(&mut self.issue_scope, Scope::Edited, "My edits");
            ui.selectable_value(&mut self.issue_scope, Scope::Everything, "Everything loaded");
            if before != self.issue_scope {
                self.issues_rev = u64::MAX;
            }
        });
        ui.add_space(6.0);
        if self.issues.is_empty() {
            ui.label(RichText::new("✔ No issues").color(Color32::from_rgb(80, 170, 90)).strong());
            ui.small(if self.issue_scope == Scope::Edited {
                "Your edits look good. Issues found here are also shown before you save."
            } else {
                "Nothing to report in the loaded data."
            });
            return;
        }
        let mut go = None;
        let mut fix: Option<(ERef, Tags)> = None;
        let fixable = self.outdated.len();
        // Not while uploading (the reload after it would drop the edit) or
        // while the Original view stands in for your edits.
        let can_edit = self.can_edit();
        if fixable > 1 && ui.add_enabled(can_edit, egui::Button::new(format!("Upgrade all {fixable} outdated features"))).clicked() {
            let all: Vec<(ERef, Tags)> = self.outdated.iter().map(|(r, u)| (*r, u.tags.clone())).collect();
            let edits: Vec<(ERef, Option<Entity>)> = all
                .into_iter()
                .filter_map(|(r, t)| {
                    let mut e = self.store.cur.get(r)?;
                    *e.tags_mut() = t;
                    Some((r, Some(e)))
                })
                .collect();
            let n = edits.len();
            self.store.commit("Upgrade outdated tags", edits);
            self.status = format!("Upgraded the tags on {n} features");
            return;
        }
        for (i, issue) in self.issues.iter().enumerate().take(300) {
            let (icon, color) = match issue.severity {
                Severity::Error => ("iD-icon-error", Color32::from_rgb(230, 80, 70)),
                Severity::Warning => ("iD-icon-alert", Color32::from_rgb(230, 160, 40)),
            };
            let tex = self.icons.get(ui.ctx(), &self.presets, icon);
            let row = ui.horizontal(|ui| {
                if let Some(t) = tex {
                    ui.add(egui::Image::new((t.id(), vec2(16.0, 16.0))).tint(color));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new(issue.kind).strong());
                    ui.label(RichText::new(&issue.message).small());
                });
                ui.allocate_space(vec2(ui.available_width(), 0.0));
            });
            let resp = ui.interact(row.response.rect, ui.id().with(("issue", i)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(row.response.rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.4));
            }
            if resp.on_hover_text("Show on the map").clicked() {
                go = Some(i);
            }
            if let Some(u) = self.outdated.get(&issue.entity) {
                if issue.kind == "Outdated tags" || issue.kind == "Incomplete tags" {
                    ui.horizontal(|ui| {
                        ui.add_space(22.0);
                        if ui.add_enabled(can_edit, egui::Button::new("Upgrade the tags").small()).on_hover_text(crate::upgrade::describe(&self.store.cur.get(issue.entity).map(|e| e.tags().clone()).unwrap_or_default(), &u.tags).join("\n")).clicked() {
                            fix = Some((issue.entity, u.tags.clone()));
                        }
                    });
                }
            }
            ui.add_space(2.0);
        }
        if self.issues.len() > 300 {
            ui.small(format!("… and {} more", self.issues.len() - 300));
        }
        if let Some((r, t)) = fix {
            self.store.set_tags(r, t);
            self.status = format!("Upgraded the tags on {r}");
            return;
        }
        if let Some(i) = go {
            let issue = self.issues[i].clone();
            self.cam.center = issue.at;
            self.cam.zoom = self.cam.zoom.max(18.5);
            self.select_listed(vec![issue.entity]);
            self.focus_issue = Some(issue.at);
        }
    }

}


/// "SecondaryEntrance" -> "Secondary Entrance".
pub fn split_camel(s: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = s.chars().collect();
    for (i, c) in cs.iter().enumerate() {
        let boundary = i > 0
            && ((c.is_uppercase() && (cs[i - 1].is_lowercase() || cs.get(i + 1).is_some_and(|n| n.is_lowercase())))
                || (c.is_ascii_digit() && !cs[i - 1].is_ascii_digit()));
        if boundary && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(if *c == '_' { ' ' } else { *c });
    }
    out
}

const SOURCE_PRESETS: [(&str, &str); 6] = [
    ("survey", "Survey"),
    ("local knowledge", "Local Knowledge"),
    ("aerial imagery", "Aerial Imagery"),
    ("gps", "GPS"),
    ("streetlevel imagery", "Street-Level Photos"),
    ("osm notes", "OpenStreetMap Notes"),
];

#[cfg(test)]
mod side_focus_tests {
    use super::super::held_input::panel_harness::Window;
    use super::*;
    use eframe::egui::{Event, Modifiers};

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A selected node with these tags, in the real window.
    fn one(t: &[(&str, &str)]) -> (Window, Id) {
        let mut app = test_app();
        let id = app.store.add_node(-0.1, 51.5, tags(t));
        app.selected = Some(ERef::node(id));
        (Window::new(app), id)
    }

    fn press(w: &mut Window, key: Key) {
        let text = (key == Key::Space).then(|| Event::Text(" ".into()));
        w.frame(std::iter::once(Window::key_event(key)).chain(text).collect());
        w.frame(vec![]);
        w.frame(vec![]);
    }

    /// Removes the last row of the tag table from the keyboard.
    fn removed_last_tag() -> (Window, Id) {
        let (mut w, id) = one(&[("amenity", "bench"), ("zz_last", "lastvalue")]);
        let p = w.at("lastvalue", 0);
        w.click(p);
        // Past the button that selects every feature with the tag.
        w.key(Key::Tab);
        w.key(Key::Tab);
        press(&mut w, Key::Space);
        assert_eq!(w.app.store.cur.nodes[&id].tags, tags(&[("amenity", "bench")]));
        (w, id)
    }

    #[test]
    fn removing_a_tag_from_the_keyboard_keeps_keys_off_the_map() {
        let (mut w, id) = removed_last_tag();
        w.key(Key::Backspace);
        assert!(w.app.store.cur.nodes.contains_key(&id));
        assert!(w.focused());
    }

    #[test]
    fn leaving_a_relation_from_the_keyboard_keeps_keys_off_the_map() {
        let mut app = test_app();
        let id = app.store.add_node(-0.1, 51.5, tags(&[("amenity", "bench")]));
        let member = crate::osm::Member { kind: crate::osm::Kind::Node, id, role: "zz_role".into() };
        let rel = app.store.new_id();
        let new = crate::osm::Relation { id: rel, version: 0, members: vec![member], tags: tags(&[("type", "site")]) };
        app.store.commit("New relation", vec![(ERef::relation(rel), Some(crate::osm::Entity::Relation(new)))]);
        app.selected = Some(ERef::node(id));
        let mut w = Window::new(app);
        // The × comes just before the role box.
        let p = w.at("zz_role", 0);
        w.click(p);
        w.frame(vec![Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::SHIFT }]);
        w.frame(vec![]);
        w.frame(vec![]);
        press(&mut w, Key::Space);
        assert!(!w.app.store.cur.relations.get(&rel).is_some_and(|r| r.members.iter().any(|m| m.id == id)));
        w.key(Key::Backspace);
        assert!(w.app.store.cur.nodes.contains_key(&id));
    }

    fn command_z(w: &mut Window, modifiers: Modifiers) {
        w.frame(vec![Event::Key { key: Key::Z, physical_key: None, pressed: true, repeat: false, modifiers }]);
        w.frame(vec![]);
    }

    #[test]
    fn undo_and_redo_work_after_a_removal() {
        let (mut w, id) = removed_last_tag();
        command_z(&mut w, Modifiers::COMMAND);
        assert_eq!(w.app.store.cur.nodes[&id].tags, tags(&[("amenity", "bench"), ("zz_last", "lastvalue")]));
        assert_eq!(w.app.selected, Some(ERef::node(id)));
        command_z(&mut w, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(w.app.store.cur.nodes[&id].tags, tags(&[("amenity", "bench")]));
    }

    #[test]
    fn undo_in_a_text_box_leaves_the_map_alone() {
        let (mut w, id) = removed_last_tag();
        let p = w.at("bench", 0);
        w.click(p);
        w.typ("x");
        command_z(&mut w, Modifiers::COMMAND);
        assert!(w.focused());
        assert_eq!(w.app.store.cur.nodes[&id].tags, tags(&[("amenity", "bench")]));
    }

    #[test]
    fn folding_the_panel_forgets_the_press() {
        let (mut w, id) = one(&[("amenity", "bench"), ("zz_last", "lastvalue")]);
        let p = w.at("lastvalue", 0);
        w.click(p);
        w.key(Key::Tab);
        w.key(Key::Tab);
        w.frame(vec![Window::key_event(Key::Space), Event::Text(" ".into())]);
        assert_eq!(w.app.store.cur.nodes[&id].tags, tags(&[("amenity", "bench")]));
        w.app.rail_open = false;
        for _ in 0..3 {
            w.frame(vec![]);
        }
        w.app.rail_open = true;
        for _ in 0..3 {
            w.frame(vec![]);
        }
        assert!(!w.focused());
    }

    #[test]
    fn a_click_on_the_map_gives_the_keys_back() {
        let (mut w, _) = removed_last_tag();
        let p = w.map.center() + egui::vec2(200.0, 200.0);
        w.click(p);
        w.key(Key::B);
        assert!(w.app.pane == Pane::Background);
    }

    #[test]
    fn esc_gives_the_keys_back() {
        let (mut w, id) = removed_last_tag();
        w.key(Key::Escape);
        assert!(!w.focused());
        assert_eq!(w.app.selected, Some(ERef::node(id)));
        w.key(Key::Backspace);
        assert!(!w.app.store.cur.nodes.contains_key(&id));
    }

    #[test]
    fn tab_goes_on_to_a_control_in_the_panel() {
        let (mut w, _) = removed_last_tag();
        w.key(Key::Tab);
        let id = w.ctx.memory(|m| m.focused()).expect("focus");
        let r = w.ctx.read_response(id).expect("drawn");
        let panel = egui::containers::panel::PanelState::load(&w.ctx, egui::Id::new("panel")).expect("open").rect;
        assert!(panel.contains(r.rect.center()) && r.rect.width() > 0.0, "{:?} outside {panel:?}", r.rect);
    }

    #[test]
    fn enter_in_a_box_leaves_the_map_keys_working() {
        let (mut w, id) = one(&[("amenity", "bench"), ("zz_last", "lastvalue")]);
        let p = w.at("lastvalue", 0);
        w.click(p);
        press(&mut w, Key::Enter);
        assert!(!w.focused());
        w.key(Key::Backspace);
        assert!(!w.app.store.cur.nodes.contains_key(&id));
    }
}
