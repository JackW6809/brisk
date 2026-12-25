//! The opening-hours editor (`schedule` fields): the text, what it says in
//! words, and a day-by-day grid.

use super::{set_value, text_width, Inspector};
use crate::osm::model::Tags;
use crate::presets::Field;
use eframe::egui::{self, RichText};

impl Inspector {
    /// Opening hours and other schedules: the text, what it says in words
    /// (or why it can't be read), and a day-by-day grid for the common
    /// cases. Text the grid can't show stays editable as text.
    pub(super) fn schedule(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        use crate::opening_hours::{self as oh, DayHours, Parsed};
        let mut changed = self.text(ui, key, f.placeholder.as_deref().unwrap_or(""), out);
        // Check what is typed, so a mistake shows before the box is left.
        let typed = self.buf.get(key).cloned().unwrap_or_default();
        let weak = ui.visuals().weak_text_color();
        match oh::parse(&typed) {
            Parsed::Invalid(why) => {
                ui.add(egui::Label::new(RichText::new(format!("⚠ Can't read these hours: {why}")).color(ui.visuals().warn_fg_color)).wrap());
            }
            Parsed::Simple(w) => {
                for line in oh::describe(&w) {
                    ui.label(RichText::new(line).small().color(weak));
                }
            }
            Parsed::Advanced => {
                ui.add(egui::Label::new(RichText::new("Uses rules the day grid can't show; edit them as text.").small().color(weak)).wrap());
            }
            Parsed::Empty => {}
        }
        let cur = out.get(key).cloned().unwrap_or_default();
        let mut week = match oh::parse(&cur) {
            Parsed::Simple(w) => w,
            Parsed::Empty => oh::Week::default(),
            _ => return changed,
        };
        let mut header = egui::CollapsingHeader::new("Edit by day").id_salt(("hours", key));
        if self.open_combo.as_deref() == Some(key) {
            self.open_combo = None;
            header = header.open(Some(true));
        }
        let before = week.clone();
        header.show(ui, |ui| {
            let label_w = oh::DAYS.iter().map(|d| text_width(ui, d)).fold(0.0, f32::max) + ui.spacing().item_spacing.x;
            for d in 0..oh::DAYS.len() {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(label_w, ui.spacing().interact_size.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_min_width(label_w);
                        ui.label(oh::DAYS[d]).on_hover_text(oh::DAY_NAMES[d]);
                    });
                    let state = match &week.0[d] {
                        DayHours::Unset => 0,
                        DayHours::Closed => 1,
                        DayHours::Open(_) => 2,
                    };
                    let unset = if d == oh::PH { "As usual" } else { "–" };
                    let names = [unset, "Closed", "Open"];
                    let mut pick = state;
                    egui::ComboBox::from_id_salt(("hours-day", key, d))
                        .width(72.0)
                        .selected_text(names[state])
                        .show_ui(ui, |ui| {
                            for (i, n) in names.iter().enumerate() {
                                ui.selectable_value(&mut pick, i, *n);
                            }
                        });
                    if pick != state {
                        week.0[d] = match pick {
                            0 => DayHours::Unset,
                            1 => DayHours::Closed,
                            // New open days start with the hours of the
                            // nearest open day before them.
                            _ => DayHours::Open(
                                (0..d)
                                    .rev()
                                    .find_map(|e| match &week.0[e] {
                                        DayHours::Open(s) => Some(s.clone()),
                                        _ => None,
                                    })
                                    .unwrap_or_else(|| vec![oh::Span { start: 9 * 60, end: 17 * 60 }]),
                            ),
                        };
                        return;
                    }
                    let DayHours::Open(spans) = &mut week.0[d] else { return };
                    // Each range on its own line, all in one column after the
                    // day's menu; + sits on the last line.
                    let mut remove = None;
                    let mut add = false;
                    let n = spans.len();
                    ui.vertical(|ui| {
                        for (i, s) in spans.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                let bk = format!("{key}#hours#{d}#{i}");
                                let buf = self.buf.entry(bk).or_insert_with(|| oh::fmt_span(*s));
                                let bad = oh::parse_span(buf).is_none();
                                let mut edit = egui::TextEdit::singleline(buf).desired_width(84.0).char_limit(11);
                                if bad {
                                    edit = edit.text_color(ui.visuals().warn_fg_color);
                                }
                                let resp = ui.add(edit).on_hover_text("From-to, e.g. 09:00-17:00");
                                if resp.lost_focus() {
                                    if let Some(n) = oh::parse_span(buf) {
                                        *s = n;
                                    }
                                }
                                if i > 0 && ui.small_button("×").on_hover_text("Remove these hours").clicked() {
                                    remove = Some(i);
                                }
                                if i + 1 == n
                                    && ui.small_button("+").on_hover_text("Add more hours on this day (e.g. after a lunch break)").clicked()
                                {
                                    add = true;
                                }
                            });
                        }
                    });
                    if let Some(i) = remove {
                        spans.remove(i);
                    }
                    if add {
                        let last = spans.last().map_or(9 * 60, |s| s.end.min(23 * 60));
                        spans.push(oh::Span { start: last, end: (last + 60).min(24 * 60) });
                    }
                });
            }
        });
        let warn_key = format!("{key}#hours-warn");
        if week != before {
            // The grid's boxes are numbered by position: start them afresh.
            self.buf.retain(|k, _| !k.starts_with(&format!("{key}#hours#")));
            match oh::write_checked(&week, self.char_limit()) {
                Ok(text) => {
                    self.buf.remove(&warn_key);
                    changed |= set_value(out, key, &text);
                }
                // Not applied: the grid would change what the hours mean.
                Err(why) => {
                    self.buf.insert(warn_key.clone(), why);
                }
            }
        }
        if let Some(why) = self.buf.get(&warn_key) {
            ui.add(egui::Label::new(RichText::new(format!("⚠ {why}")).color(ui.visuals().warn_fg_color)).wrap());
        }
        changed
    }
}
