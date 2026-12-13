//! The Imagery Offset section of the Background pane, and the small map
//! indicator shown while the imagery in use is offset.

use super::*;
use crate::imagery_offset as io;
use eframe::egui::{vec2, Align2, FontId, RichText};

impl App {
    /// Arrow buttons, an "east, north" box in metres and a reset button.
    pub(super) fn imagery_offset_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Imagery Offset").strong());
        let cur = self.tiles.offset();
        let lat = unproject(self.cam.center).1;
        let big = ui.input(|i| i.modifiers.shift);
        let step = io::nudge_step(self.cam.zoom, lat, big);
        let mut new = None;
        ui.horizontal(|ui| {
            let tip = "Nudge the imagery half a screen point (Shift: five points)";
            for (arrow, d) in [("⬅", [-step, 0.0]), ("⬆", [0.0, step]), ("⬇", [0.0, -step]), ("➡", [step, 0.0])] {
                if ui.button(arrow).on_hover_text(tip).clicked() {
                    new = Some(io::nudged(cur, d));
                }
            }
            if ui
                .add_enabled(io::is_set(cur), egui::Button::new("Reset"))
                .on_hover_text("Put the imagery back where its source puts it")
                .clicked()
            {
                new = Some([0.0, 0.0]);
            }
        });
        // The box keeps what you type until you press Enter or leave it;
        // otherwise it follows the offset (the buttons, a change of imagery).
        let id = ui.id().with("imagery_offset_text");
        let mut text = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| io::format(cur));
        let resp = ui
            .add(egui::TextEdit::singleline(&mut text).desired_width(140.0))
            .on_hover_text("East, north in metres, e.g. 1.5, -0.5");
        if resp.lost_focus() {
            if let Some(m) = io::parse(&text) {
                new = Some(m);
            }
        }
        if let Some(m) = new {
            self.tiles.set_offset(m);
        }
        if resp.has_focus() {
            ui.data_mut(|d| d.insert_temp(id, text));
        } else {
            ui.data_mut(|d| d.remove::<String>(id));
        }
        ui.small("Metres east, north. Moves only the imagery, not the map data; kept for each imagery source.");
    }

    /// Where the offset indicator goes (above the scale bar), when shown.
    pub(super) fn imagery_offset_rect(&self, rect: Rect) -> Option<Rect> {
        let m = self.tiles.offset();
        if !io::is_set(m) || self.tiles.sources.get(self.tiles.source).is_none_or(|s| s.url.is_empty()) {
            return None;
        }
        // Text at 11 points is about 6 points a character.
        let w = io::label(m).chars().count() as f32 * 6.0 + 12.0;
        let bottom_left = self.scale_bar_rect(rect).left_top() + vec2(0.0, -6.0);
        Some(Rect::from_min_max(bottom_left + vec2(0.0, -20.0), bottom_left + vec2(w, 0.0)))
    }

    /// "Imagery offset 1.5 m E, 0.5 m S" while the imagery is offset.
    /// A click opens the Background pane.
    pub(super) fn imagery_offset_badge(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let Some(plate) = self.imagery_offset_rect(rect) else { return };
        let resp = ui.interact(plate, ui.id().with("imagery_offset_badge"), Sense::click());
        let p = ui.painter();
        p.rect_filled(plate, 5.0, Color32::from_rgba_unmultiplied(160, 90, 0, 210));
        p.text(plate.center(), Align2::CENTER_CENTER, io::label(self.tiles.offset()), FontId::proportional(11.0), Color32::WHITE);
        let tip = "The imagery is offset. Click to change it in the Background pane.";
        if resp.on_hover_text(tip).clicked() && !(self.rail_open && self.pane == Pane::Background) {
            self.toggle_pane(Pane::Background);
        }
    }
}
