//! Changes: the review list in the Save pane (what is added, changed and
//! deleted, with tag differences), the undo history list beside Undo and
//! Redo, and "Export edits" to a local .osc or GeoJSON file. The logic is
//! in `review` and `export`. None of it is offered on a view-only server;
//! exports only ever go to a file the user picks.

use super::*;
use crate::export;
use crate::review::{self, ReviewItem, ReviewKind};
use eframe::egui::{vec2, RichText};

/// Rows drawn in the review list; the rest are counted.
const MAX_ROWS: usize = 300;

impl App {
    /// The preset name for a row, from the entity itself.
    fn review_preset(&self, e: &Entity) -> Option<String> {
        use crate::presets::Geom;
        let geom = match e {
            Entity::Node(n) if !self.features.standalone(&self.store, n.id) => Geom::Vertex,
            Entity::Node(_) => Geom::Point,
            Entity::Way(w) if w.is_closed() && style::is_area(&w.tags) => Geom::Area,
            Entity::Way(_) => Geom::Line,
            Entity::Relation(_) => Geom::Relation,
        };
        let i = self.presets.match_tags(e.tags(), geom).or_else(|| (geom == Geom::Vertex).then(|| self.presets.match_tags(e.tags(), Geom::Point)).flatten())?;
        Some(self.presets.get(i).name.clone())
    }

    /// The review list and the export buttons, for the Save pane.
    pub(super) fn review_section(&mut self, ui: &mut egui::Ui) {
        if !self.server_info().supports(Feature::EditTools) {
            return;
        }
        let items = review::build(&self.store);
        if items.is_empty() {
            return;
        }
        let count = |k| items.iter().filter(|i| i.kind == k).count();
        let title = format!(
            "Review changes ({} added, {} changed, {} deleted)",
            count(ReviewKind::Added),
            count(ReviewKind::Changed),
            count(ReviewKind::Deleted)
        );
        let mut go: Option<ERef> = None;
        egui::CollapsingHeader::new(RichText::new(title).strong()).id_salt("review_changes").default_open(false).show(ui, |ui| {
            for item in items.iter().take(MAX_ROWS) {
                if let Some(r) = self.review_row(ui, item) {
                    go = Some(r);
                }
            }
            if items.len() > MAX_ROWS {
                ui.weak(format!("…and {} more", items.len() - MAX_ROWS));
            }
        });
        if let Some(r) = go {
            let view = self.view;
            self.zoom_to(r, view);
            // After the zoom: some points only show close in.
            self.select_listed(vec![r]);
        }
        self.export_buttons(ui);
    }

    /// One row; returns the feature to zoom to when it is clicked.
    fn review_row(&self, ui: &mut egui::Ui, item: &ReviewItem) -> Option<ERef> {
        let (mark, color) = match item.kind {
            ReviewKind::Added => ("+", Color32::from_rgb(90, 190, 100)),
            ReviewKind::Changed => ("~", Color32::from_rgb(230, 170, 60)),
            ReviewKind::Deleted => ("−", Color32::from_rgb(230, 90, 70)),
        };
        let label = review::label(self.review_preset(&item.entity).as_deref(), &item.entity);
        let mut clicked = None;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(color, RichText::new(mark).strong().monospace());
            if item.kind == ReviewKind::Deleted {
                ui.label(RichText::new(label).strikethrough()).on_hover_text("Deleted: there is nothing left on the map to show");
            } else {
                let r = ui.add(egui::Label::new(label).sense(egui::Sense::click()));
                if r.on_hover_text(format!("{}: click to show on the map", item.kind.word())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    clicked = Some(item.r);
                }
            }
        });
        ui.indent(("review_tags", item.r), |ui| {
            for t in &item.tags {
                let text = match (&t.old, &t.new) {
                    (Some(o), Some(n)) => RichText::new(format!("{}: {o} → {n}", t.key)),
                    (None, Some(n)) => RichText::new(format!("+ {}={n}", t.key)).color(Color32::from_rgb(90, 190, 100)),
                    (Some(o), None) => RichText::new(format!("− {}={o}", t.key)).color(Color32::from_rgb(230, 90, 70)),
                    (None, None) => continue,
                };
                ui.add(egui::Label::new(text.small()).wrap());
            }
            if item.kind == ReviewKind::Changed && item.shape_changed {
                let note = if item.tags.is_empty() { review::shape_note(item.r.kind) } else { "The geometry changed too" };
                ui.small(RichText::new(note).italics());
            }
        });
        clicked
    }

    /// "Export edits…": the unsaved changes to a local file.
    fn export_buttons(&mut self, ui: &mut egui::Ui) {
        // A move, rotation or drag in progress has written its preview into
        // the store; export only what is placed, as Upload does.
        let ready = self.drag.is_none() && self.moving.is_none();
        ui.horizontal_wrapped(|ui| {
            ui.label("Export edits…");
            ui.add_enabled_ui(ready, |ui| self.export_buttons_row(ui));
        });
        if !ready {
            ui.small("Place or cancel the move first.");
        }
    }

    fn export_buttons_row(&mut self, ui: &mut egui::Ui) {
        if ui.button(".osc").on_hover_text("Save the changes as an osmChange file (the document an upload would send). Written to a file on this computer only.").clicked() {
            self.export_edits(false);
        }
        if ui.button("GeoJSON").on_hover_text("Save the added and changed features as GeoJSON. Deleted features are listed by id in a \"deleted\" list. Written to a file on this computer only.").clicked() {
            self.export_edits(true);
        }
    }

    fn export_edits(&mut self, geojson: bool) {
        if self.drag.is_some() || self.moving.is_some() {
            self.status = "Place or cancel the move before exporting".into();
            return;
        }
        let (prompt, name, ext) = if geojson { ("Export edits as GeoJSON", "brisk-edits.geojson", "GeoJSON") } else { ("Export edits as osmChange", "brisk-edits.osc", "osmChange") };
        let Some(path) = export::pick_save_path(prompt, name) else {
            self.status = "Export cancelled".into();
            return;
        };
        let text = if geojson { export::geojson_text(&self.store) } else { export::osc(&self.store) };
        self.status = match export::save_text(&path, &text) {
            Ok(()) => format!("Exported {ext} to {}", path.display()),
            Err(e) => e,
        };
    }

    /// A small button beside Redo: the undo history, newest first. Click a
    /// step to undo or redo to just after it.
    pub(super) fn undo_history_button(&mut self, ui: &mut egui::Ui, editing: bool) {
        if !self.server_info().supports(Feature::EditTools) {
            return;
        }
        let has = !self.store.undo.is_empty() || !self.store.redo.is_empty();
        let b = egui::Button::new(RichText::new("⏷").size(13.0)).min_size(vec2(18.0, 28.0));
        let r = ui.add_enabled(has && editing, b).on_hover_text("Undo history: go back or forward to any step").on_disabled_hover_text("No edit steps yet");
        let id = ui.make_persistent_id("undo_history");
        if r.clicked() {
            ui.memory_mut(|m| m.toggle_popup(id));
        }
        let rows = review::history_rows(&self.store.undo, &self.store.redo);
        let mut jump = None;
        egui::popup_below_widget(ui, id, &r, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
            ui.set_min_width(240.0);
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for row in &rows {
                    let mut text = RichText::new(format!("{}{}", if row.current { "▶ " } else { "   " }, row.label));
                    if !row.applied {
                        text = text.weak().italics();
                    }
                    if row.current {
                        text = text.strong();
                    }
                    let tip = if row.current {
                        "Where the history is now".to_string()
                    } else if row.applied {
                        format!("Undo back to just after: {}", row.label)
                    } else {
                        format!("Redo up to and including: {}", row.label)
                    };
                    if ui.selectable_label(row.current, text).on_hover_text(tip).clicked() && !row.current {
                        jump = Some(row.position);
                    }
                }
            });
        });
        if let Some(pos) = jump {
            // A move in progress ends first, so its preview can't replay over history.
            self.finish_move(false);
            self.cancel_drag();
            let steps = self.store.jump_to(pos);
            self.after_history();
            self.status = format!("Moved {steps} edit step{} in the history", if steps == 1 { "" } else { "s" });
            ui.memory_mut(|m| m.close_popup());
        }
    }
}
