//! Small reusable egui widgets of the editor: the taginfo suggestion text
//! box, preset icons, a row of choice buttons and the direction arrow.

use super::set_value;
use crate::osm::model::Tags;
use crate::presets::{IconCache, Presets};
use eframe::egui::{self, Color32, RichText};

/// What a text box suggests from taginfo.
pub(super) enum Suggest<'a> {
    Keys,
    /// Values of this key.
    Values(&'a str),
}

/// Most suggestions listed under a text box.
pub(super) const MAX_SUGGESTIONS: usize = 8;

/// A one-line text box that lists taginfo suggestions under itself while
/// it has focus, as iD's raw tag editor does. Click one, or pick one with
/// ↓/↑ and Enter. Returns the box and whether to apply its text now: it
/// lost focus (other than to the list) or a suggestion was picked.
/// `force_open` shows the list without focus (for screenshots).
#[allow(clippy::too_many_arguments)]
pub(super) fn suggest_text(
    ui: &mut egui::Ui,
    taginfo: Option<&crate::taginfo::Taginfo>,
    what: Suggest,
    text: &mut String,
    size: Option<egui::Vec2>,
    hint: &str,
    force_open: bool,
    limit: usize,
) -> (egui::Response, bool) {
    let edit = egui::TextEdit::singleline(text).hint_text(hint).char_limit(limit);
    let resp = match size {
        Some(s) => ui.add_sized(s, edit),
        None => ui.add(edit.desired_width(f32::INFINITY)),
    };
    let id = resp.id.with("suggest");
    let sel_id = id.with("sel");
    let list_rect: Option<egui::Rect> = ui.data(|d| d.get_temp(id));
    let mut sel: Option<usize> = ui.data(|d| d.get_temp(sel_id));
    // The pointer on the list keeps it open after the box loses focus, so a
    // click on it lands (and doesn't apply the half-typed text first).
    let over_list = list_rect.is_some_and(|r| ui.ctx().pointer_hover_pos().is_some_and(|p| r.contains(p)));
    // Focus lost to the list without a pick (a click on its padding, a
    // drag off a row) is applied once the list closes, so the text isn't
    // lost. Enter or Tab with nothing chosen applies at once.
    let pend_id = id.with("pending");
    let ended = ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Tab));
    let mut apply = resp.lost_focus() && (!over_list || (ended && sel.is_none()));
    if resp.lost_focus() && !apply {
        ui.data_mut(|d| d.insert_temp(pend_id, true));
    }
    if resp.has_focus() {
        ui.data_mut(|d| d.remove::<bool>(pend_id));
    }
    let pending = !resp.lost_focus() && ui.data(|d| d.get_temp::<bool>(pend_id).unwrap_or(false));
    let clear = |ui: &egui::Ui| ui.data_mut(|d| {
        d.remove::<egui::Rect>(id);
        d.remove::<usize>(sel_id);
        d.remove::<bool>(pend_id);
    });
    // On the frame focus is lost (Enter) the list is still read, so a row
    // picked with the arrow keys is what Enter applies.
    let list = match taginfo.filter(|_| resp.has_focus() || resp.lost_focus() || over_list || force_open) {
        None => Vec::new(),
        Some(tag_info) => {
            let found = match what {
                Suggest::Keys => tag_info.keys_like(ui.ctx(), text),
                Suggest::Values(k) => tag_info.values_like(ui.ctx(), k, text),
            };
            match found {
                crate::taginfo::Values::Ready(v) => v.into_iter().take(MAX_SUGGESTIONS).collect(),
                _ => Vec::new(),
            }
        }
    };
    if list.is_empty() {
        clear(ui);
        return (resp, apply || pending);
    }
    if resp.has_focus() {
        let (down, up) = ui.input(|i| (i.key_pressed(egui::Key::ArrowDown), i.key_pressed(egui::Key::ArrowUp)));
        if down {
            sel = Some(sel.map_or(0, |s| (s + 1).min(list.len() - 1)));
        }
        if up {
            sel = sel.and_then(|s| s.checked_sub(1));
        }
    }
    sel = sel.filter(|s| *s < list.len());
    let mut picked = None;
    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        picked = sel;
    }
    let weak = ui.visuals().weak_text_color();
    // Under the box, or above it if the list would run off the window.
    let last_h = list_rect.map_or(list.len() as f32 * 24.0 + 30.0, |r| r.height());
    let below = resp.rect.bottom() + 2.0 + last_h <= ui.ctx().screen_rect().bottom();
    let (pos, pivot) = if below {
        (resp.rect.left_bottom() + egui::vec2(0.0, 2.0), egui::Align2::LEFT_TOP)
    } else {
        (resp.rect.left_top() - egui::vec2(0.0, 2.0), egui::Align2::LEFT_BOTTOM)
    };
    // The area too: by default it senses clicks in a way that takes focus.
    let area = egui::Area::new(id).order(egui::Order::Foreground).sense(egui::Sense::CLICK).pivot(pivot).fixed_pos(pos);
    let area = area.show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(resp.rect.width().max(180.0) - 12.0);
            ui.spacing_mut().item_spacing.y = 2.0;
            for (i, s) in list.iter().enumerate() {
                let row = ui.horizontal(|ui| {
                    let label = suggestion_row(ui, id.with(i), sel == Some(i), &s.value);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(crate::taginfo::count_text(s.count)).small().color(weak));
                    });
                    label
                });
                let tip = match &s.description {
                    Some(d) if !d.is_empty() => format!("Used {} times\n{d}", s.count),
                    _ => format!("Used {} times", s.count),
                };
                if row.inner.on_hover_text(tip).clicked() {
                    picked = Some(i);
                }
            }
            ui.label(RichText::new("Suggestions from taginfo").small().color(weak));
        });
    });
    if let Some(i) = picked {
        *text = list[i].value.clone();
        apply = true;
        clear(ui);
    } else if pending && !over_list {
        apply = true;
        clear(ui);
    } else {
        ui.data_mut(|d| {
            d.insert_temp(id, area.response.rect);
            match sel {
                Some(s) => d.insert_temp(sel_id, s),
                None => d.remove::<usize>(sel_id),
            }
        });
    }
    (resp, apply)
}

/// A selectable label that can't take the keyboard focus. Tab gives the
/// focus to the next widget drawn, and a row of a list that is about to
/// close would drop it, leaving the next keys to the map's shortcuts.
fn suggestion_row(ui: &mut egui::Ui, id: egui::Id, selected: bool, text: &str) -> egui::Response {
    let pad = ui.spacing().button_padding;
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button);
    let size = egui::vec2(galley.size().x + 2.0 * pad.x, (galley.size().y + 2.0 * pad.y).max(ui.spacing().interact_size.y));
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    // CLICK alone: Sense::click() is also focusable.
    let resp = ui.interact(rect, id, egui::Sense::CLICK);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, text));
    let visuals = ui.style().interact_selectable(&resp, selected);
    if selected || resp.hovered() {
        let back = rect.expand(visuals.expansion);
        ui.painter().rect(back, visuals.corner_radius, visuals.weak_bg_fill, visuals.bg_stroke, egui::StrokeKind::Inside);
    }
    ui.painter().galley(rect.left_center() + egui::vec2(pad.x, -galley.size().y / 2.0), galley, visuals.text_color());
    resp
}

/// Draws `add` under an id of its own, so that what comes or goes above it
/// doesn't change its boxes' ids (egui would then drop the focus).
pub(crate) fn steady<R>(ui: &mut egui::Ui, salt: impl std::hash::Hash, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let inner = ui.push_id(salt, add).inner;
    // egui 0.31 also seeds a child's ids with its place in the parent, which
    // push_id counts up by one: take that back (the count wraps).
    ui.skip_ahead_auto_ids(usize::MAX);
    inner
}

pub(super) fn preset_icon(ui: &mut egui::Ui, presets: &Presets, icons: &mut IconCache, i: u32, size: f32) {
    let tex = presets.icon_of(i).and_then(|name| icons.get(ui.ctx(), presets, name));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), size / 2.0, Color32::from_gray(70));
    if let Some(tex) = tex {
        let r = rect.shrink(size * 0.2);
        ui.painter().image(tex.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
}

/// A row of buttons for a small set of values, plus one for "not set".
/// `mixed`: a multi-selection that doesn't share this key, so no choice
/// is shown as picked, and picking the unset one clears it on all.
pub(super) fn choice_row(ui: &mut egui::Ui, key: &str, opts: &[(String, String)], unset: &str, mixed: bool, out: &mut Tags) -> bool {
    let cur = out.get(key).cloned();
    let mut pick: Option<Option<String>> = None;
    ui.horizontal_wrapped(|ui| {
        if ui.selectable_label(cur.is_none() && !mixed, unset).clicked() {
            pick = Some(None);
        }
        for (v, l) in opts {
            if ui.selectable_label(cur.as_ref() == Some(v), l).clicked() {
                pick = Some(Some(v.clone()));
            }
        }
        if let Some(c) = &cur {
            if !opts.iter().any(|(v, _)| v == c) {
                let _ = ui.selectable_label(true, c);
            }
        }
    });
    match pick {
        Some(None) if mixed => {
            out.remove(key);
            true
        }
        Some(p) if p != cur => set_value(out, key, &p.unwrap_or_default()),
        _ => false,
    }
}

/// The width of a line of body text.
pub(super) fn text_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.fonts(|f| f.layout_no_wrap(text.to_string(), font, Color32::WHITE).size().x)
}

/// A drawn direction arrow for the speed field (one head, or two for both
/// directions), pointing at `angle` (screen radians, 0 = east). `show` false
/// keeps the space empty, for the second speed of the same direction.
pub fn direction_arrow(ui: &mut egui::Ui, angle: f32, both: bool, show: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
    if !show {
        return resp;
    }
    let c = rect.center();
    let d = egui::vec2(angle.cos(), angle.sin());
    let tip = c + d * 7.0;
    let tail = c - d * 7.0;
    let ink = ui.visuals().strong_text_color();
    ui.painter().line_segment([tail, tip], egui::Stroke::new(2.0_f32, ink));
    let head = |p: egui::Pos2, dir: egui::Vec2| {
        let side = dir.rot90() * 4.0;
        ui.painter().add(egui::Shape::convex_polygon(vec![p + dir * 2.0, p - dir * 4.0 + side, p - dir * 4.0 - side], ink, egui::Stroke::NONE));
    };
    head(tip, d);
    if both {
        head(tail, -d);
    }
    resp
}
