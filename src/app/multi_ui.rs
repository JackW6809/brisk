//! Editing several features at once, as iD's multi-selection: Shift-click
//! adds features to the selection, and the side panel lists them with the
//! tags they carry. A tag all of them share with one value shows that
//! value; one they don't all share, or share with different values, shows
//! "Multiple values". A change applies to every selected feature, as one
//! undo step.

use super::*;
use egui::RichText;

/// The side panel's text boxes while a multi-selection is open.
#[derive(Default)]
pub struct MultiEdit {
    /// The selection and its tags these boxes belong to; a new selection,
    /// or any change to those tags (undo included), starts them afresh.
    of: (Vec<ERef>, Vec<Tags>),
    /// What is typed in each tag's value box.
    values: HashMap<String, String>,
    new_key: String,
    new_value: String,
    /// The feature editor's fields, drawn for the whole selection.
    pub inspector: crate::editor::Inspector,
}

/// The selection after Shift-clicking `hit`: added if it wasn't in,
/// taken out if it was.
pub(super) fn toggle(mut sel: Vec<ERef>, hit: ERef) -> Vec<ERef> {
    match sel.iter().position(|r| *r == hit) {
        Some(i) => {
            sel.remove(i);
        }
        None => sel.push(hit),
    }
    sel
}

/// What one tag key looks like across the selection.
#[derive(Debug, PartialEq)]
pub(super) enum Shared {
    /// Every feature has it, with this value.
    Same(String),
    /// Some features lack it, or the values differ.
    Mixed,
}

/// Every key any of the features has, in order, and whether they share it.
pub(super) fn shared_tags(all: &[&Tags]) -> Vec<(String, Shared)> {
    let mut keys: Vec<&String> = all.iter().flat_map(|t| t.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .map(|k| {
            let first = all.first().and_then(|t| t.get(k));
            let same = first.is_some() && all.iter().all(|t| t.get(k) == first);
            (k.clone(), if same { Shared::Same(first.unwrap().clone()) } else { Shared::Mixed })
        })
        .collect()
}

/// The box's grey hint for a tag the features don't share: the values
/// they have, as iD lists them, or "Multiple values" if there are many.
fn mixed_hint(all: &[Tags], k: &str) -> String {
    let mut vals: Vec<&str> = all.iter().filter_map(|t| t.get(k)).map(String::as_str).collect();
    vals.sort();
    vals.dedup();
    let text = vals.join(", ");
    if vals.len() <= 3 && text.chars().count() <= 28 {
        if all.iter().any(|t| !t.contains_key(k)) {
            format!("{text}, (none)")
        } else {
            text
        }
    } else {
        "Multiple values".into()
    }
}

/// The fields shown for every feature, in the first one's order.
pub(super) fn common_fields(lists: &[Vec<String>]) -> Vec<String> {
    let Some((first, rest)) = lists.split_first() else { return Vec::new() };
    first.iter().filter(|id| rest.iter().all(|l| l.contains(id))).cloned().collect()
}

/// The tags all the features share with one value, and the keys some of
/// them have that aren't shared that way.
pub(super) fn split_shared(all: &[Tags]) -> (Tags, HashSet<String>) {
    let mut common = Tags::new();
    let mut mixed = HashSet::new();
    for (k, s) in shared_tags(&all.iter().collect::<Vec<_>>()) {
        match s {
            Shared::Same(v) => {
                common.insert(k, v);
            }
            Shared::Mixed => {
                mixed.insert(k);
            }
        }
    }
    (common, mixed)
}

/// One feature's tags after the shared tags went from `before` to
/// `after`: changed or added keys are set, removed ones taken off, and
/// everything else (its own values for mixed keys) left as it was.
///
/// `touched` are the keys of the field that changed: they end up exactly
/// as in `after` on every feature, even keys the features didn't share
/// (picking Bridge clears each road's own tunnel=yes).
pub(super) fn apply_diff(tags: &Tags, before: &Tags, after: &Tags, touched: &[String]) -> Tags {
    let mut t = tags.clone();
    for k in touched {
        match after.get(k) {
            Some(v) => {
                t.insert(k.clone(), v.clone());
            }
            None => {
                t.remove(k);
            }
        }
    }
    for (k, v) in after {
        if before.get(k) != Some(v) {
            t.insert(k.clone(), v.clone());
        }
    }
    for k in before.keys() {
        if !after.contains_key(k) {
            t.remove(k);
        }
    }
    t
}

/// A structured value (name sets, addresses...): JSON, which is
/// edited one feature at a time rather than overwritten in bulk.
fn is_complex(v: &str) -> bool {
    matches!(v.trim_start().chars().next(), Some('[' | '{'))
}

impl App {
    pub(super) fn multi_ui(&mut self, ui: &mut egui::Ui) {
        let refs: Vec<ERef> = self.multi.iter().copied().filter(|r| self.store.cur.get(*r).is_some()).collect();
        let tags: Vec<Tags> = refs.iter().filter_map(|r| self.store.cur.get(*r)).map(|e| e.tags().clone()).collect();
        let of = (refs.clone(), tags.clone());
        if self.multi_edit.of != of {
            let (new_key, new_value) = (std::mem::take(&mut self.multi_edit.new_key), std::mem::take(&mut self.multi_edit.new_value));
            let same_sel = self.multi_edit.of.0 == refs;
            // The fields keep their state (a name being added) through an
            // edit to the same selection.
            let inspector = if same_sel { std::mem::take(&mut self.multi_edit.inspector) } else { Default::default() };
            self.multi_edit = MultiEdit { of, inspector, ..Default::default() };
            // An edit elsewhere keeps a half-typed new tag.
            if same_sel {
                self.multi_edit.new_key = new_key;
                self.multi_edit.new_value = new_value;
            }
        }
        let mut close = false;
        ui.horizontal(|ui| {
            ui.heading(format!("{} features", refs.len()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("×").on_hover_text("Close (Esc)").clicked();
            });
        });
        ui.separator();
        ui.small("Shift-click a feature on the map to add it or take it out, or Shift-drag a lasso round more. Changes here apply to all of them.");
        ui.add_space(4.0);

        // The features, each a link to select just that one.
        let mut only: Option<ERef> = None;
        egui::CollapsingHeader::new(RichText::new("Selected").strong()).default_open(true).show(ui, |ui| {
            for r in &refs {
                let Some(e) = self.store.cur.get(*r) else { continue };
                let geom = self.geom_of(&e);
                let kind = self
                    .presets
                    .match_tags(e.tags(), geom)
                    .map(|i| self.presets.get(i).name.clone())
                    .unwrap_or_else(|| r.kind.as_str().to_string());
                let text = match crate::appearance::display_name(e.tags()) {
                    Some(n) => format!("{n} ({kind})"),
                    None => kind,
                };
                if ui.link(text).on_hover_text(format!("{} {}: select only this", r.kind.as_str(), r.id)).clicked() {
                    only = Some(*r);
                }
            }
        });
        let editable = self.can_edit() && !refs.iter().any(|r| self.read_only_why(*r).is_some());
        self.multi_fields_ui(ui, &refs, &tags, editable);
        // The data's limit on what can be typed (none: no limit).
        let limit = self.dataset().map_or(Some(crate::editor::MAX_LEN), |d| d.tag_len_limit()).unwrap_or(usize::MAX);
        // Esc leaves a box without applying what was typed.
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let shared = shared_tags(&tags.iter().collect::<Vec<_>>());
        // (key, Some(value) to set on all / None to remove from all)
        // Every change this frame (leaving a box and clicking × on another
        // row come together): (key, Some(value) to set / None to remove).
        let mut changes: Vec<(String, Option<String>)> = Vec::new();
        // A × pressed from the keyboard goes with its row, egui would drop
        // its focus, and the next Backspace would delete the features.
        let mut removed_by_key = false;
        // The title counts the tags, so the id mustn't come from it: egui
        // would drop the focus (and Delete or Backspace would then delete
        // the features).
        egui::CollapsingHeader::new(RichText::new(format!("Tags ({})", shared.len()))).id_salt("multi_tags_header").default_open(true).show(ui, |ui| {
            egui::Grid::new("multi_tags").num_columns(3).striped(true).show(ui, |ui| {
                for (k, s) in &shared {
                    ui.label(k);
                    let complex = tags.iter().any(|t| t.get(k).is_some_and(|v| is_complex(v)));
                    if complex {
                        ui.label(RichText::new("Structured value: use the fields above").weak().italics());
                    } else {
                        let start = match s {
                            Shared::Same(v) => v.clone(),
                            Shared::Mixed => String::new(),
                        };
                        let buf = self.multi_edit.values.entry(k.clone()).or_insert_with(|| start.clone());
                        let mut edit = egui::TextEdit::singleline(buf).char_limit(limit);
                        if *s == Shared::Mixed {
                            edit = edit.hint_text(mixed_hint(&tags, k));
                        }
                        let r = ui.add_enabled_ui(editable, |ui| ui.add_sized([180.0, 20.0], edit)).inner;
                        if *s == Shared::Mixed {
                            let have = tags.iter().filter(|t| t.contains_key(k)).count();
                            r.clone().on_hover_text(format!("{have} of {} have this tag; type a value to give all of them the same one", tags.len()));
                        }
                        // Apply on Enter or leaving the box, if it changed; an
                        // emptied box doesn't delete (use ×).
                        if r.lost_focus() && esc {
                            *buf = start.clone();
                        } else if r.lost_focus() && *buf != start && !buf.trim().is_empty() {
                            changes.push((k.clone(), Some(buf.trim().to_string())));
                        }
                    }
                    let del = ui.add_enabled(editable, egui::Button::new("×").small()).on_hover_text("Remove this tag from all of them");
                    if del.clicked() {
                        changes.push((k.clone(), None));
                        removed_by_key |= del.has_focus();
                    }
                    ui.end_row();
                }
            });
            ui.horizontal(|ui| {
                let e = &mut self.multi_edit;
                let key_box = ui.add_enabled(editable, egui::TextEdit::singleline(&mut e.new_key).char_limit(limit).hint_text("key").desired_width(110.0));
                ui.add_enabled(editable, egui::TextEdit::singleline(&mut e.new_value).char_limit(limit).hint_text("value").desired_width(110.0));
                if removed_by_key {
                    key_box.request_focus();
                }
                let key = e.new_key.trim();
                // The same guard as the rows above: a structured value on any
                // of them isn't overwritten in bulk.
                let structured = tags.iter().any(|t| t.get(key).is_some_and(|v| is_complex(v)));
                let ok = editable && !key.is_empty() && !e.new_value.trim().is_empty() && !structured;
                let add = ui.add_enabled(ok, egui::Button::new("Add to all"));
                let add = if structured { add.on_disabled_hover_text(format!("{key} holds a structured value: edit one feature at a time")) } else { add };
                if add.clicked() {
                    changes.push((e.new_key.trim().to_string(), Some(e.new_value.trim().to_string())));
                    e.new_key.clear();
                    e.new_value.clear();
                    // Pressed from the keyboard: the emptied boxes disable
                    // the button, egui would drop its focus, and the next
                    // Backspace would delete the features. On to the next tag.
                    if add.has_focus() {
                        key_box.request_focus();
                    }
                }
            });
        });
        if !changes.is_empty() {
            // From the features as they are now: a field change in this
            // same frame has already been applied, and must stay.
            let edits: Vec<(ERef, Tags)> = refs
                .iter()
                .filter_map(|r| Some((*r, self.store.cur.get(*r)?.tags().clone())))
                .map(|(r, mut t)| {
                    for (k, v) in &changes {
                        match v {
                            Some(v) => {
                                t.insert(k.clone(), v.clone());
                            }
                            None => {
                                t.remove(k);
                            }
                        }
                    }
                    (r, t)
                })
                .collect();
            let label = match changes.as_slice() {
                [(k, Some(v))] => format!("Set {k}={v} on {} features", refs.len()),
                [(k, None)] => format!("Remove {k} from {} features", refs.len()),
                _ => format!("Change tags on {} features", refs.len()),
            };
            self.store.set_tags_many(&label, edits);
            self.status = label;
            for (k, _) in &changes {
                self.multi_edit.values.remove(k);
            }
        }

        ui.add_space(8.0);
        if ui.add_enabled(editable && !self.area_locked(), egui::Button::new(format!("Delete all {}", refs.len()))).clicked() {
            self.delete_multi();
        }

        // Only now: a box left by the click on × or a feature's link has
        // to be applied first.
        if close {
            self.multi.clear();
        } else if let Some(r) = only {
            self.set_selection(vec![r]);
        }
    }

    /// The feature editor's fields (name, speed limit...) that every
    /// selected feature's type shows, as iD's multi-selection editor.
    fn multi_fields_ui(&mut self, ui: &mut egui::Ui, refs: &[ERef], tags: &[Tags], editable: bool) {
        let ents: Vec<Entity> = refs.iter().filter_map(|r| self.store.cur.get(*r)).collect();
        let lists: Vec<Vec<String>> = ents.iter().map(|e| self.shown_fields(e)).collect();
        let ids = common_fields(&lists);
        if ids.is_empty() {
            return;
        }
        let (common, mixed) = split_shared(tags);
        // What a plugin's fields need loaded, from the first feature (as
        // the single editor does for its feature).
        if let Some(first) = refs.first() {
            self.with_plugins(|p, app| p.inspector_prepare(app, ui.ctx(), *first, true));
        }
        // The data source's rules, as for one feature: no taginfo for data
        // that isn't OSM's, and no outside lookups (taginfo, Wikidata) off
        // OSM.
        let (taginfo_off, hide_tags) = self.dataset().map_or((false, None), |d| (d.taginfo_off(), d.hide_tags()));
        let tag_limit = self.dataset().map_or(Some(crate::editor::MAX_LEN), |d| d.tag_len_limit());
        self.multi_edit.inspector.taginfo_off = taginfo_off;
        self.multi_edit.inspector.hide_tags = hide_tags;
        self.multi_edit.inspector.tag_limit = tag_limit;
        let mut edited = None;
        // The section comes and goes with what the features share: `steady`
        // keeps that from moving the ids of the tag list's boxes below.
        crate::editor::steady(ui, "multi_fields", |ui| {
            egui::CollapsingHeader::new(RichText::new("Fields").strong()).default_open(true).show(ui, |ui| {
                edited = self.multi_edit.inspector.multi_fields(ui, &ids, &common, &mixed, &self.presets, editable);
            });
        });
        // A one-way field's Reverse button: not for a whole selection.
        self.multi_edit.inspector.reverse_requested = false;
        let Some((out, touched, alt)) = edited else { return };
        let edits: Vec<(ERef, Tags)> = refs
            .iter()
            .zip(tags)
            .map(|(r, t)| {
                let mut t = apply_diff(t, &common, &out, &touched);
                // Website, Phone, Email: on the keys this feature has.
                for (key, keys, value) in &alt {
                    crate::editor::set_alt_keys(&mut t, key, keys, value);
                }
                (*r, t)
            })
            .collect();
        let label = format!("Change tags on {} features", refs.len());
        self.store.set_tags_many(&label, edits);
        self.status = label;
    }

    /// The fields the feature editor shows for this feature.
    fn shown_fields(&self, e: &Entity) -> Vec<String> {
        let geom = self.geom_of(e);
        let tags = e.tags();
        let Some(pi) = self.presets.match_tags(tags, geom).or_else(|| self.presets.fallback(geom)) else { return Vec::new() };
        let p = self.presets.get(pi);
        let ok = |id: &String| self.presets.fields.get(id).is_some_and(|f| f.shown_for(tags, geom) && self.presets.field_available(f));
        let mut out: Vec<String> = p.fields.iter().filter(|id| ok(id)).cloned().collect();
        for id in &p.more_fields {
            if ok(id) && self.presets.fields[id].has_value(tags) && !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    }

    /// Deletes every selected feature (each through the same checks as
    /// Delete on one), as one undo step.
    pub(super) fn delete_multi(&mut self) {
        // A dragged node goes back first: it may be among what goes.
        self.cancel_drag();
        if let Some(why) = self.multi.iter().find_map(|r| self.delete_blocked_why(*r)) {
            self.status = why.into();
            return;
        }
        if self.ask_delete(&self.multi.clone(), true) {
            return;
        }
        let refs = std::mem::take(&mut self.multi);
        self.delete_asked = true; // once for all of them
        let start = self.store.undo.len();
        let mut done = 0;
        for r in &refs {
            if self.store.cur.get(*r).is_none() {
                continue; // went with an earlier one (a way's vertex)
            }
            let before = self.store.undo.len();
            self.run_op(menu_ui::Op::Delete, *r);
            if self.store.undo.len() > before {
                done += 1;
                if self.store.undo.len() > start + 1 {
                    self.store.merge_last_two(format!("Delete {done} features"));
                }
            }
        }
        self.delete_asked = false;
        self.deselect();
        self.after_history();
        self.status = format!("Deleted {done} of {} features", refs.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn shift_click_adds_and_removes() {
        let (a, b) = (ERef::way(1), ERef::node(2));
        let sel = toggle(vec![a], b);
        assert_eq!(sel, vec![a, b]);
        assert_eq!(toggle(sel, a), vec![b]);
    }

    #[test]
    fn shared_tags_show_one_value_or_mixed() {
        let x = tags(&[("highway", "residential"), ("maxspeed", "30 mph"), ("name", "A Road")]);
        let y = tags(&[("highway", "residential"), ("maxspeed", "20 mph")]);
        let s = shared_tags(&[&x, &y]);
        assert_eq!(
            s,
            vec![
                ("highway".to_string(), Shared::Same("residential".into())),
                ("maxspeed".to_string(), Shared::Mixed),
                ("name".to_string(), Shared::Mixed),
            ]
        );
        assert_eq!(mixed_hint(&[x.clone(), y.clone()], "maxspeed"), "20 mph, 30 mph");
        assert_eq!(mixed_hint(&[x.clone(), y.clone()], "name"), "A Road, (none)");
        assert!(is_complex(r#"[{"nameTypes":["Standard"]}]"#));
        let (common, mixed) = split_shared(&[x.clone(), y.clone()]);
        assert_eq!(common, tags(&[("highway", "residential")]));
        assert!(mixed.contains("maxspeed") && mixed.contains("name"));
        // Setting the speed limit field on all: each keeps its own name.
        let mut after = common.clone();
        after.insert("maxspeed".into(), "20 mph".into());
        assert_eq!(apply_diff(&x, &common, &after, &[]).get("maxspeed").map(String::as_str), Some("20 mph"));
        assert_eq!(apply_diff(&x, &common, &after, &[]).get("name").map(String::as_str), Some("A Road"));
        assert_eq!(apply_diff(&y, &common, &after, &[]), tags(&[("highway", "residential"), ("maxspeed", "20 mph")]));
        // Clearing a shared tag takes it off all of them.
        assert_eq!(apply_diff(&x, &common, &Tags::new(), &[]), tags(&[("maxspeed", "30 mph"), ("name", "A Road")]));
        // Structure: Bridge picked on roads that differ (one a tunnel).
        let tun = tags(&[("highway", "residential"), ("tunnel", "yes")]);
        let plain = tags(&[("highway", "residential")]);
        let (common, _) = split_shared(&[tun.clone(), plain.clone()]);
        let mut after = common.clone();
        after.insert("bridge".into(), "yes".into());
        let keys: Vec<String> = ["bridge", "tunnel", "embankment"].map(String::from).to_vec();
        assert_eq!(apply_diff(&tun, &common, &after, &keys), tags(&[("bridge", "yes"), ("highway", "residential")]));
        assert_eq!(apply_diff(&plain, &common, &after, &keys), tags(&[("bridge", "yes"), ("highway", "residential")]));
        // Website on cafés that keep it under different keys: each one's
        // own key gets the new value, no second website tag.
        let keys = vec!["contact:website".to_string()];
        let mut a = tags(&[("contact:website", "https://a.example")]);
        let mut w = tags(&[("website", "https://w.example")]);
        crate::editor::set_alt_keys(&mut a, "website", &keys, "https://new.example");
        crate::editor::set_alt_keys(&mut w, "website", &keys, "https://new.example");
        assert_eq!(a, tags(&[("contact:website", "https://new.example")]));
        assert_eq!(w, tags(&[("website", "https://new.example")]));
        assert_eq!(common_fields(&[vec!["name".into(), "maxspeed".into()], vec!["maxspeed".into(), "name".into(), "lanes".into()]]), vec!["name".to_string(), "maxspeed".to_string()]);
        assert!(!is_complex("30 mph"));
    }

    #[test]
    fn set_tags_many_is_one_undo_step() {
        let mut s = crate::osm::Store::new();
        let a = s.add_node(0.0, 0.0, tags(&[("amenity", "cafe")]));
        let b = s.add_node(0.001, 0.0, tags(&[("amenity", "pub")]));
        let steps = s.undo.len();
        s.set_tags_many(
            "Set wheelchair=yes on 2 features",
            vec![(ERef::node(a), tags(&[("amenity", "cafe"), ("wheelchair", "yes")])), (ERef::node(b), tags(&[("amenity", "pub"), ("wheelchair", "yes")]))],
        );
        assert_eq!(s.undo.len(), steps + 1);
        assert!([a, b].iter().all(|id| s.cur.nodes[id].tags.get("wheelchair").is_some_and(|v| v == "yes")));
        s.undo();
        assert!([a, b].iter().all(|id| !s.cur.nodes[id].tags.contains_key("wheelchair")));
    }
}

#[cfg(test)]
mod focus_tests {
    use super::super::held_input::panel_harness::Window;
    use super::*;

    /// Two nodes with these tags, both selected, in the real window.
    fn two(a: &[(&str, &str)], b: &[(&str, &str)]) -> (Window, [Id; 2]) {
        let mut app = test_app();
        let tags = |t: &[(&str, &str)]| -> Tags { t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let ids = [app.store.add_node(-0.1, 51.5, tags(a)), app.store.add_node(-0.0999, 51.5, tags(b))];
        app.multi = ids.map(ERef::node).to_vec();
        (Window::new(app), ids)
    }

    #[test]
    fn tab_out_of_the_last_field_keeps_focus_and_deletes_nothing() {
        // A post box's last field is its reference, a box with no suggestions.
        let post = [("amenity", "post_box")];
        let (mut w, ids) = two(&post, &post);
        let p = w.at("Reference Code", 0) + egui::vec2(20.0, 18.0);
        w.click(p);
        w.typ("AB1");
        w.key(Key::Tab);
        assert!(w.focused(), "after Tab");
        w.key(Key::Backspace);
        for id in ids {
            assert_eq!(w.app.store.cur.nodes.get(&id).expect("still there").tags["ref"], "AB1");
        }
        assert!(w.focused(), "after Backspace");
    }

    #[test]
    fn add_to_all_from_the_keyboard_moves_on_to_the_key_box() {
        let post = [("amenity", "post_box")];
        let (mut w, ids) = two(&post, &post);
        let p = w.at("key", 0);
        w.click(p);
        w.typ("note");
        w.key(Key::Tab);
        w.typ("x");
        w.key(Key::Tab);
        w.frame(vec![Window::key_event(Key::Space), egui::Event::Text(" ".into())]);
        w.frame(vec![]);
        w.typ("oc");
        w.key(Key::Backspace);
        assert_eq!(w.app.multi_edit.new_key, "o");
        assert!(w.focused());
        assert_eq!(w.app.multi.len(), 2);
        for id in ids {
            let tags = &w.app.store.cur.nodes.get(&id).expect("still there").tags;
            assert_eq!(*tags, [("amenity", "post_box"), ("note", "x")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Tags>());
        }
    }

    #[test]
    fn fields_appearing_above_the_tag_list_leave_focus_in_it() {
        // A cafe and a bench share no field until both are cafes.
        let (mut w, ids) = two(&[("amenity", "bench")], &[("amenity", "cafe")]);
        assert!(!w.texts.iter().any(|t| t.0 == "Fields"));
        let p = w.at("bench, cafe", 0);
        w.click(p);
        w.typ("cafe");
        w.key(Key::Tab);
        w.frame(vec![]);
        for id in ids {
            assert_eq!(w.app.store.cur.nodes[&id].tags["amenity"], "cafe");
        }
        assert!(w.texts.iter().any(|t| t.0 == "Fields"), "the section appeared");
        assert!(w.focused(), "after adding");
        w.key(Key::Tab);
        assert!(w.focused(), "after Tab");
    }
}

#[cfg(test)]
mod remove_focus_tests {
    use super::super::held_input::panel_harness::Window;
    use super::*;

    /// Removes the last tag row of two selected nodes from the keyboard,
    /// then presses Backspace.
    fn remove_last(tags: &[(&str, &str)]) {
        let mut app = test_app();
        let tags: Tags = tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let ids = [app.store.add_node(-0.1, 51.5, tags.clone()), app.store.add_node(-0.0999, 51.5, tags.clone())];
        app.multi = ids.map(ERef::node).to_vec();
        let mut w = Window::new(app);
        let p = w.at("lastvalue", 0);
        w.click(p);
        w.key(Key::Tab);
        w.frame(vec![Window::key_event(Key::Space), egui::Event::Text(" ".into())]);
        w.frame(vec![]);
        w.key(Key::Backspace);
        let mut left = tags;
        left.remove("zz_last");
        for id in ids {
            assert_eq!(w.app.store.cur.nodes.get(&id).expect("still there").tags, left);
        }
        assert_eq!(w.app.multi.len(), 2);
        // What is typed next goes into the key box.
        w.typ("k");
        assert_eq!(w.app.multi_edit.new_key, "k");
    }

    #[test]
    fn removing_the_last_row_from_the_keyboard_moves_on_to_the_key_box() {
        remove_last(&[("amenity", "bench"), ("zz_last", "lastvalue")]);
    }

    #[test]
    fn removing_the_only_row_from_the_keyboard_moves_on_to_the_key_box() {
        remove_last(&[("zz_last", "lastvalue")]);
    }
}
