//! Asking before a delete, when a plugin wants a reason with it
//! (`Plugin::delete_prompt`). The answer is kept in `Store::delete_notes`.

use super::{menu_ui, App};
use crate::osm::ERef;
use crate::plugin::DeletePrompt;
use eframe::egui::{self, Align2, RichText};

/// A delete waiting for the user's answer.
pub(crate) struct DeleteAsk {
    refs: Vec<ERef>,
    /// Whether it is the multi-selection's delete.
    multi: bool,
    prompt: DeletePrompt,
    /// The option picked, by index.
    choice: Option<usize>,
}

impl App {
    /// If a plugin wants to ask about deleting `refs`, opens the question
    /// and returns true: the caller must not delete. False when the delete
    /// should go ahead now (nobody asked, or it was just answered).
    pub(super) fn ask_delete(&mut self, refs: &[ERef], multi: bool) -> bool {
        if self.delete_asked {
            return false;
        }
        let Some(prompt) = self.plugins.iter().find_map(|p| p.delete_prompt(self, refs)) else { return false };
        self.delete_ask = Some(DeleteAsk { refs: refs.to_vec(), multi, prompt, choice: None });
        true
    }

    /// Draws the question, and runs the delete when it is answered.
    pub(super) fn delete_window(&mut self, ctx: &egui::Context) {
        let Some(ask) = &mut self.delete_ask else { return };
        let (mut ok, mut cancel) = (false, ctx.input(|i| i.key_pressed(egui::Key::Escape)));
        egui::Window::new(ask.prompt.title.clone())
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(&ask.prompt.text);
                ui.add_space(6.0);
                for (i, (label, _)) in ask.prompt.options.iter().enumerate() {
                    ui.radio_value(&mut ask.choice, Some(i), label);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ok = ui.add_enabled(ask.choice.is_some(), egui::Button::new(RichText::new("Confirm").strong())).clicked();
                    cancel |= ui.button("Cancel").clicked();
                });
            });
        // A save started meanwhile (or anything else that stops edits)
        // cancels it: the delete would miss the save and be lost.
        if ok && !self.can_edit() {
            self.delete_ask = None;
            self.status = "Delete cancelled: editing is paused".into();
        } else if cancel {
            self.delete_ask = None;
            self.status = "Delete cancelled".into();
        } else if ok {
            let Some(ask) = self.delete_ask.take() else { return };
            let note = ask.choice.and_then(|i| ask.prompt.options.get(i)).map(|o| o.1.clone());
            self.delete_asked = true;
            if ask.multi {
                self.multi = ask.refs.clone();
                self.delete_multi();
            } else {
                self.run_op(menu_ui::Op::Delete, ask.refs[0]);
            }
            self.delete_asked = false;
            // Only for what really went.
            if let Some(note) = note {
                for r in ask.prompt.applies_to {
                    if self.store.cur.get(r).is_none() {
                        self.store.delete_notes.insert(r, note.clone());
                    }
                }
            }
        }
    }
}
