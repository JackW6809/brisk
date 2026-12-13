//! The Imagery list of the Background pane: the user's own sources with
//! edit and delete buttons, and the form that adds or changes one.

use super::*;
use crate::custom_imagery as ci;
use eframe::egui::RichText;

/// The add / edit form, shown under the list while it is open.
#[derive(Default)]
pub(crate) struct ImageryForm {
    open: bool,
    /// The index in `Tiles::sources` being edited; None for a new one.
    editing: Option<usize>,
    name: String,
    url: String,
    max_zoom: u32,
    error: Option<String>,
}

impl ImageryForm {
    fn open_new(&mut self) {
        *self = Self { open: true, max_zoom: 19, ..Default::default() };
    }

    fn open_edit(&mut self, i: usize, src: &crate::tiles::Source) {
        *self = Self { open: true, editing: Some(i), name: src.name.clone(), url: src.url.clone(), max_zoom: src.max_zoom, error: None };
    }
}

impl App {
    /// The radio list of imagery sources. The user's own ones get edit and
    /// delete buttons; the built-in ones and a plugin's don't.
    pub(super) fn imagery_list_ui(&mut self, ui: &mut egui::Ui) {
        let mut edit = None;
        let mut delete = None;
        for i in 0..self.tiles.sources.len() {
            let name = self.tiles.sources[i].name.clone();
            if !self.tiles.custom.contains(&i) {
                ui.radio_value(&mut self.tiles.source, i, name);
                continue;
            }
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.tiles.source, i, name);
                if ui.small_button("✏").on_hover_text("Change this imagery").clicked() {
                    edit = Some(i);
                }
                if ui.small_button("🗑").on_hover_text("Delete this imagery").clicked() {
                    delete = Some(i);
                }
            });
        }
        if let Some(i) = edit {
            let src = self.tiles.sources[i].clone();
            self.imagery_form.open_edit(i, &src);
        }
        if let Some(i) = delete {
            match self.tiles.remove_custom(i) {
                Ok(()) => {
                    self.imagery_form.error = None;
                    // The form may be pointing at it, or at one after it.
                    if let Some(e) = self.imagery_form.editing {
                        if e == i {
                            self.imagery_form.open = false;
                        } else if e > i {
                            self.imagery_form.editing = Some(e - 1);
                        }
                    }
                }
                Err(e) => self.imagery_form.error = Some(e),
            }
        }
    }

    /// "Add custom imagery…" and its form, with a note on where they are kept.
    pub(super) fn custom_imagery_ui(&mut self, ui: &mut egui::Ui) {
        if !self.tiles.can_add_custom() {
            return;
        }
        if !self.imagery_form.open {
            if ui.button("Add custom imagery…").on_hover_text("Imagery from a tile server of your own").clicked() {
                self.imagery_form.open_new();
            }
            if let Some(e) = &self.imagery_form.error {
                ui.colored_label(Color32::from_rgb(220, 80, 60), e);
            }
            ui.small(format!("Your imagery is kept in {}.", crate::config_file_text("imagery.json")));
            return;
        }
        let editing = self.imagery_form.editing;
        ui.add_space(4.0);
        ui.label(RichText::new(if editing.is_some() { "Change custom imagery" } else { "Add custom imagery" }).strong());
        let f = &mut self.imagery_form;
        ui.label("Name");
        ui.add(egui::TextEdit::singleline(&mut f.name).desired_width(ui.available_width()).hint_text("e.g. City aerial 2024"));
        ui.label("Tile URL");
        ui.add(
            egui::TextEdit::singleline(&mut f.url)
                .desired_width(ui.available_width())
                .hint_text("https://example.com/{z}/{x}/{y}.png"),
        );
        ui.horizontal(|ui| {
            ui.label("Max zoom");
            ui.add(egui::DragValue::new(&mut f.max_zoom).range(1..=ci::MAX_ZOOM));
        });
        ui.small("In the URL, {z} {x} {y} are the tile, {-y} counts rows from the south, {u} is a Bing quadkey, and {switch:a,b,c} picks one of several servers.");
        if let Some(e) = &f.error {
            ui.colored_label(Color32::from_rgb(220, 80, 60), e);
        }
        let mut save = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            save = ui.button(if editing.is_some() { "Save" } else { "Add" }).clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if cancel {
            self.imagery_form.open = false;
            self.imagery_form.error = None;
        } else if save {
            self.save_imagery_form();
        }
    }

    /// Checks the form and, if it is fine, saves it and closes it.
    fn save_imagery_form(&mut self) {
        let f = &self.imagery_form;
        let taken: Vec<&str> = (0..self.tiles.sources.len())
            .filter(|&i| Some(i) != f.editing)
            .map(|i| self.tiles.sources[i].name.as_str())
            .collect();
        let result = ci::check(&f.name, &f.url, f.max_zoom, &taken).and_then(|src| match f.editing {
            Some(i) => self.tiles.update_custom(i, src),
            None => self.tiles.add_custom(src),
        });
        match result {
            Ok(()) => self.imagery_form = ImageryForm::default(),
            Err(e) => self.imagery_form.error = Some(e),
        }
    }
}
