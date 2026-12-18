//! The feature editor in the side panel, in the spirit of iD's inspector:
//! the feature type (preset) with a searchable picker, the preset's fields,
//! and every tag as an editable key/value list.
//!
//! Text boxes keep their own copy while you type and change the feature
//! when they lose focus (or on Enter), so one edit is one undo step.

pub use crate::dataset::TagHider;
use crate::osm::model::{ERef, Tags};
use crate::presets::{Field, Geom, IconCache, Presets};
use eframe::egui::{self, Color32, PopupCloseBehavior, RichText};
use std::collections::HashMap;

#[path = "editor_fields.rs"]
mod fields;
#[path = "editor_schedule.rs"]
mod schedule;
#[path = "editor_tagtext.rs"]
mod tagtext;
#[path = "editor_values.rs"]
mod values;
#[path = "editor_widgets.rs"]
mod widgets;

pub(crate) use values::set_alt_keys;
pub use values::parse_tags;
use values::*;
use widgets::*;
// What a plugin's field widgets draw with.
pub use values::{compass, set_value};
pub use widgets::direction_arrow;

/// The longest value a tag can have.
pub const MAX_LEN: usize = 255;
const ICON: f32 = 22.0;

/// What a "select similar" button in the editor asks the app for.
#[derive(Clone, Debug, PartialEq)]
pub enum SelectAsk {
    /// Every feature in view with this tag.
    Tag(String, String),
    /// Every feature in view with the same tags as this one.
    Same,
}

/// How long a plugin widget's state in [`Inspector::state`] lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Life {
    /// Until another feature is selected, or (for several selected) their
    /// shared tags change.
    Edit = 0,
    /// Until another feature is selected.
    Feature = 1,
    /// For as long as the inspector lives.
    Session = 2,
}

/// A field type a plugin draws, by the `type` of the preset's field.
#[derive(Clone, Copy)]
pub struct FieldType {
    /// The preset field type this draws.
    pub kind: &'static str,
    /// False: when the features of a multi-selection differ in a value of
    /// the field, plain boxes are drawn instead.
    pub when_mixed: bool,
    /// Draws the field (`id` names it for egui) and returns true when it
    /// changed `out`.
    pub draw: fn(&mut Inspector, &mut egui::Ui, &str, &Field, &mut Tags) -> bool,
}

static FIELD_TYPES: std::sync::OnceLock<Vec<FieldType>> = std::sync::OnceLock::new();

/// Registers the plugins' field types for the whole process. Only the
/// first call counts.
pub fn register_field_types(list: Vec<FieldType>) {
    let _ = FIELD_TYPES.set(list);
}

fn field_type(kind: &str) -> Option<FieldType> {
    FIELD_TYPES.get()?.iter().find(|t| t.kind == kind).copied()
}

#[derive(Default)]
pub struct Inspector {
    /// Ids of the presets chosen last, newest first. The app sets it each frame.
    pub recent: Vec<String>,
    /// The id of the preset picked in the type picker; the app takes it.
    pub picked_preset: Option<String>,
    /// Why "select similar" can't run now (the app sets it each frame).
    pub select_block: Option<String>,
    /// Why "Select same" can't run now: the zoom, or no counted tags.
    pub same_block: Option<String>,
    /// A "select similar" button was pressed; the app takes it.
    pub select_ask: Option<SelectAsk>,
    /// The feature the editor is showing.
    pub for_ref: Option<ERef>,
    base: Tags,
    picking: bool,
    focus_search: bool,
    query: String,
    /// Typed text for field boxes, by tag key.
    pub buf: HashMap<String, String>,
    /// Fields the user added from "Add field".
    extra: Vec<String>,
    /// What is typed in the open combo's filter box.
    pub combo_filter: String,
    /// The tag list's rows: (key it had when shown, key, value).
    rows: Vec<(String, String, String)>,
    focus_new_row: bool,
    text_view: bool,
    tag_text: String,
    /// open_picker was called before the feature was first drawn.
    picked_once: bool,
    /// Popular values from taginfo, shown under a combo's own options.
    pub taginfo: crate::taginfo::Taginfo,
    /// Tags to hide from the tag list behind a toggle (the data's
    /// metadata, say). The app sets it each frame.
    pub hide_tags: Option<TagHider>,
    /// The user asked to see the hidden metadata tags too.
    show_meta: bool,
    /// Turn taginfo lookups off (e.g. offline use, or data whose
    /// attributes aren't OSM keys). The app sets it each frame.
    pub taginfo_off: bool,
    /// The longest key or value a tag can have (None: no limit). The app
    /// sets it each frame.
    pub tag_limit: Option<usize>,
    /// Keys whose JSON value is open in the list.
    json_open: std::collections::HashSet<String>,
    /// Values a semiCombo already holds, kept out of its add list.
    combo_hide: Vec<String>,
    /// Open this key's combo on the next draw (for screenshots).
    pub open_combo: Option<String>,
    /// For screenshots: the box (key:…, value:KEY=…, field:KEY=…) whose
    /// suggestions are shown without it having focus.
    shot_suggest: Option<String>,
    /// What a plugin's field widgets keep (see [`Inspector::state`]).
    states: [HashMap<std::any::TypeId, Box<dyn std::any::Any>>; 3],
    /// Tags of the multipolygon this untagged way is the outer ring of (set
    /// by the app each frame). Like iD, the header then shows the
    /// multipolygon's type, e.g. Pedestrian Area, not a bare Area.
    pub outer_of: Option<Tags>,
    /// The step to the next house number, kept for the session.
    pub addr_step: crate::next_address::AddrStep,
    /// The selected road's direction from its first node to its last, as a
    /// screen angle (radians, 0 = east, y down). Set by the app each frame;
    /// the speed field points its direction arrows with it.
    pub way_bearing: Option<f32>,
    /// The country being edited (from the presets), for speed units.
    country: Option<&'static str>,
    /// Speed units chosen for empty speed fields (true: mph), by key.
    speed_units: HashMap<String, bool>,
    /// The One Way field's Reverse button was pressed: the app reverses
    /// the way (and clears this).
    pub reverse_requested: bool,
    /// While drawing a multi-selection's fields: the keys the features
    /// don't share, and the ones the user just cleared on all of them
    /// (picking "None" where they differ changes no shared value).
    mixed: std::collections::HashSet<String>,
    cleared: Vec<String>,
}

impl Inspector {
    /// The tag text boxes' character limit.
    fn char_limit(&self) -> usize {
        self.tag_limit.unwrap_or(usize::MAX)
    }

    /// What a plugin's field widgets keep: one value of type `T` for each
    /// life, made when first asked for.
    pub fn state<T: Default + 'static>(&mut self, life: Life) -> &mut T {
        self.states[life as usize]
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Box::new(T::default()))
            .downcast_mut()
            .expect("state of its own type")
    }

    /// Whether a multi-selection's features differ in the value of `key`.
    pub fn is_mixed(&self, key: &str) -> bool {
        self.mixed.contains(key)
    }

    /// Forgets the feature being edited, keeping the taginfo cache.
    pub fn reset(&mut self) {
        let keep = Inspector {
            taginfo: self.taginfo.clone(),
            taginfo_off: self.taginfo_off,
            tag_limit: self.tag_limit,
            hide_tags: self.hide_tags,
            show_meta: self.show_meta,
            open_combo: self.open_combo.take(),
            shot_suggest: self.shot_suggest.take(),
            addr_step: self.addr_step,
            ..Default::default()
        };
        let session = std::mem::take(&mut self.states[Life::Session as usize]);
        *self = keep;
        self.states[Life::Session as usize] = session;
    }

    /// Opens the feature-type picker with a search already typed.
    pub fn open_picker(&mut self, query: &str) {
        self.picking = true;
        self.query = query.to_string();
        self.picked_once = true;
    }

    /// Draws the editor for one feature. Returns the new tags when the user
    /// changed something.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        r: ERef,
        tags: &Tags,
        geom: Geom,
        presets: &Presets,
        icons: &mut IconCache,
        enabled: bool,
    ) -> Option<Tags> {
        if self.for_ref != Some(r) {
            self.for_ref = Some(r);
            let preset_query = std::mem::take(&mut self.picked_once);
            // Like iD: only a new untagged feature opens the type picker by itself.
            self.picking = (tags.is_empty() && r.id < 0) || preset_query;
            self.focus_search = self.picking;
            if !preset_query {
                self.query.clear();
            }
            self.extra.clear();
            self.speed_units.clear();
            // Unfinished things a plugin's fields were adding belong to the
            // feature they were started on.
            self.states[Life::Edit as usize].clear();
            self.states[Life::Feature as usize].clear();
            self.base = Tags::new();
            // An untagged feature has the same (empty) tags as the reset
            // base, so refresh on every new selection, or the last
            // feature's tag rows would stay on screen.
            self.rows.clear();
            self.tag_text.clear();
            self.buf.clear();
        }
        if &self.base != tags {
            self.base = tags.clone();
            self.buf.clear();
            self.rows = tags.iter().map(|(k, v)| (k.clone(), k.clone(), v.clone())).collect();
            self.tag_text = tags.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n");
        }

        self.country = presets.country;
        let matched = presets.match_tags(tags, geom);
        let current = matched.or_else(|| presets.fallback(geom));
        let mut out = None;

        // Header: icon, preset name, Change button.
        ui.horizontal(|ui| {
            // A lifecycle-tagged feature with no preset of its own (e.g.
            // abandoned:railway=station) shows what it was: "Abandoned Train
            // Station" with that icon.
            let was = current.filter(|i| presets.is_fallback(*i)).and_then(|_| presets.lifecycle(tags, geom));
            let outer = current
                .filter(|i| presets.is_fallback(*i))
                .and(self.outer_of.as_ref())
                .and_then(|t| {
                    // A multipolygon is an area without saying area=yes, which
                    // presets such as Pedestrian Area look for.
                    let mut t = t.clone();
                    t.entry("area".into()).or_insert_with(|| "yes".into());
                    presets.match_tags(&t, Geom::Area)
                })
                .filter(|i| !presets.is_fallback(*i));
            if let Some(j) = outer {
                preset_icon(ui, presets, icons, j, ICON + 6.0);
                ui.label(RichText::new(&presets.get(j).name).heading().strong())
                    .on_hover_text("The type of the multipolygon this way is the outer ring of");
            } else if let Some((word, j)) = was {
                preset_icon(ui, presets, icons, j, ICON + 6.0);
                ui.label(RichText::new(format!("{word} {}", presets.get(j).name)).heading().strong());
            } else if let Some(i) = current {
                preset_icon(ui, presets, icons, i, ICON + 6.0);
                ui.label(RichText::new(&presets.get(i).name).heading().strong());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.picking { "Done" } else { "Change" };
                if ui.add_enabled(enabled, egui::Button::new(label)).on_hover_text("Choose the feature type").clicked() {
                    self.picking = !self.picking;
                    self.focus_search = self.picking;
                    self.query.clear();
                }
            });
        });

        ui.add_enabled_ui(enabled, |ui| {
            if self.picking {
                if let Some(to) = self.picker(ui, geom, presets, icons) {
                    self.picking = false;
                    self.picked_preset = Some(presets.get(to).id.clone());
                    let new = presets.change_preset(tags, matched.or_else(|| presets.fallback(geom)), to, geom);
                    if &new != tags {
                        out = Some(new);
                    }
                }
                return;
            }
            if let Some(i) = current {
                if let Some(t) = self.fields(ui, i, tags, geom, presets) {
                    out = Some(t);
                }
            }
            ui.add_space(6.0);
            if let Some(t) = self.tag_list(ui, tags) {
                out = Some(t);
            }
        });
        out
    }

    /// The fields for a multi-selection: `ids` are the fields every
    /// selected feature's type shows, `tags` the tags they all share with
    /// one value, and `mixed` the keys they don't. A field over a mixed key
    /// is shown empty, labelled "Multiple values"; filling it in sets the
    /// value on all of them. Returns the shared tags as edited, the keys
    /// of the field that changed, and any Website/Phone/Email change as
    /// (key, alternative keys, value), which each feature takes on the
    /// keys it has itself (`set_alt_keys`).
    pub fn multi_fields(
        &mut self,
        ui: &mut egui::Ui,
        ids: &[String],
        tags: &Tags,
        mixed: &std::collections::HashSet<String>,
        presets: &Presets,
        enabled: bool,
    ) -> Option<(Tags, Vec<String>, Vec<(String, Vec<String>, String)>)> {
        if &self.base != tags {
            self.base = tags.clone();
            self.buf.clear();
            self.states[Life::Edit as usize].clear();
        }
        self.country = presets.country;
        self.mixed = mixed.clone();
        self.cleared.clear();
        let mut out = tags.clone();
        let mut touched: Vec<String> = Vec::new();
        let mut alt: Vec<(String, Vec<String>, String)> = Vec::new();
        ui.add_enabled_ui(enabled, |ui| {
            for id in ids {
                let Some(f) = presets.fields.get(id) else { continue };
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&f.label).small().strong().color(ui.visuals().weak_text_color()));
                    if f.all_keys().iter().any(|k| mixed.contains(*k)) {
                        ui.label(RichText::new("Multiple values").small().italics().color(ui.visuals().weak_text_color()))
                            .on_hover_text("The selected features differ here; a value you set goes on all of them");
                    }
                });
                let before = out.clone();
                let alt_field = matches!(f.kind.as_str(), "url" | "tel" | "email") && f.key.is_some() && !f.keys.is_empty();
                let changed = self.field(ui, id, f, &mut out);
                if changed && alt_field {
                    // Each feature may keep it under its own key
                    // (contact:website): applied per feature, not as a diff.
                    let key = f.key.clone().unwrap_or_default();
                    let value = self.buf.get(&key).cloned().unwrap_or_default();
                    for k in f.all_keys() {
                        match before.get(k) {
                            Some(v) => out.insert(k.to_string(), v.clone()),
                            None => out.remove(k),
                        };
                    }
                    alt.push((key, f.keys.clone(), value));
                } else if changed {
                    // Only the keys this change set or cleared, so a field
                    // of separate parts (Allowed Access) leaves the parts
                    // not touched alone. Structure's choices exclude each
                    // other, so picking one clears the rest on every feature.
                    for k in f.all_keys() {
                        if f.kind == "structureRadio" || before.get(k) != out.get(k) {
                            touched.push(k.to_string());
                        }
                    }
                    touched.append(&mut self.cleared);
                }
            }
        });
        // The single-feature editor has no mixed keys.
        self.mixed.clear();
        (out != *tags || !touched.is_empty() || !alt.is_empty()).then_some((out, touched, alt))
    }

    fn picker(&mut self, ui: &mut egui::Ui, geom: Geom, presets: &Presets, icons: &mut IconCache) -> Option<u32> {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Search feature types")
                .desired_width(f32::INFINITY),
        );
        if self.focus_search {
            resp.request_focus();
            self.focus_search = false;
        }
        let mut list = presets.search(&self.query, geom, 60);
        let mut recent = 0;
        if self.query.trim().is_empty() {
            let mine: Vec<u32> = self
                .recent
                .iter()
                .filter_map(|id| presets.by_id(id))
                .filter(|&i| presets.get(i).geometry.contains(&geom) && presets.available(i))
                .collect();
            list = crate::recent_presets::merged(&mine, list);
            recent = mine.len();
            if recent > 0 {
                ui.small("Recent types first, then common ones — type to search all");
            } else {
                ui.small(format!("Common {} types — type to search all", geom.name()));
            }
        } else if list.is_empty() {
            ui.small("No matching feature types");
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            if let Some(&first) = list.first() {
                return Some(first);
            }
        }
        let mut chosen = None;
        egui::ScrollArea::vertical().id_salt("preset_list").max_height(420.0).show(ui, |ui| {
            for (n, &i) in list.iter().enumerate() {
                if n == recent && recent > 0 {
                    ui.separator();
                }
                let p = presets.get(i);
                let row = ui.horizontal(|ui| {
                    preset_icon(ui, presets, icons, i, ICON);
                    ui.label(&p.name);
                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                });
                let tags = p.tags.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
                let resp = ui.interact(row.response.rect, ui.id().with(("preset_row", i)), egui::Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(row.response.rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.5));
                }
                if resp.on_hover_text(tags).clicked() {
                    chosen = Some(i);
                }
            }
        });
        chosen
    }

    fn fields(&mut self, ui: &mut egui::Ui, pi: u32, tags: &Tags, geom: Geom, presets: &Presets) -> Option<Tags> {
        let p = presets.get(pi);
        let mut shown: Vec<&str> = Vec::new();
        for id in &p.fields {
            if presets.fields.get(id).is_some_and(|f| f.shown_for(tags, geom) && presets.field_available(f)) {
                shown.push(id);
            }
        }
        for id in &p.more_fields {
            let Some(f) = presets.fields.get(id).filter(|f| presets.field_available(f)) else { continue };
            if (f.has_value(tags) || self.extra.contains(id)) && f.shown_for(tags, geom) && !shown.contains(&id.as_str()) {
                shown.push(id);
            }
        }
        let mut out = tags.clone();
        let mut changed = false;
        egui::CollapsingHeader::new(RichText::new("Fields").strong()).default_open(true).show(ui, |ui| {
            for id in &shown {
                let f = &presets.fields[*id];
                ui.add_space(4.0);
                ui.label(RichText::new(&f.label).small().strong().color(ui.visuals().weak_text_color()));
                changed |= self.field(ui, id, f, &mut out);
            }
            let more: Vec<&String> = p
                .more_fields
                .iter()
                .filter(|id| !shown.contains(&id.as_str()))
                .filter(|id| presets.fields.get(*id).is_some_and(|f| f.shown_for(tags, geom) && presets.field_available(f)))
                .collect();
            if !more.is_empty() {
                ui.add_space(6.0);
                egui::ComboBox::from_id_salt("add_field")
                    .selected_text("Add field…")
                    .width(ui.available_width())
                    .height(320.0)
                    .show_ui(ui, |ui| {
                        for id in more {
                            if ui.selectable_label(false, &presets.fields[id].label).clicked() {
                                self.extra.push(id.clone());
                            }
                        }
                    });
            }
        });
        changed.then_some(out)
    }

    /// One field's widget. Returns true when it changed `out`.
    fn field(&mut self, ui: &mut egui::Ui, id: &str, f: &Field, out: &mut Tags) -> bool {
        let key = f.key.clone().unwrap_or_default();
        if let Some(t) = field_type(&f.kind) {
            if t.when_mixed || !f.all_keys().iter().any(|k| self.mixed.contains(*k)) {
                return (t.draw)(self, ui, id, f, out);
            }
        }
        match f.kind.as_str() {
            "check" | "defaultCheck" | "onewayCheck" | "radio" if !key.is_empty() => {
                let mut opts: Vec<(String, String)> = f.options.iter().filter(|(v, _)| v != "undefined").cloned().collect();
                if opts.is_empty() {
                    // iD: a defaultCheck is either unset or yes.
                    opts = vec![("yes".into(), "Yes".into())];
                    if f.kind != "defaultCheck" {
                        opts.push(("no".into(), "No".into()));
                    }
                }
                let mut unset = f.option_label("undefined").unwrap_or("–").to_string();
                let implied = f.kind == "onewayCheck" && key == "oneway" && implied_oneway(out);
                if implied {
                    // iD: a roundabout or motorway is one way without the tag.
                    unset = "Assumed to be Yes".into();
                }
                let mixed = self.mixed.contains(&key);
                let changed = choice_row(ui, &key, &opts, &unset, mixed, out);
                if changed && mixed && !out.contains_key(&key) {
                    self.cleared.push(key.clone());
                }
                // iD's reverser: a one-way way can be turned round from here.
                let one_way = match out.get(&key).map(String::as_str) {
                    Some(v) => v == "yes",
                    None => implied,
                };
                if f.kind == "onewayCheck" && one_way && !changed
                    && ui.small_button("Reverse").on_hover_text("Reverse the direction of this way (V)").clicked() {
                        self.reverse_requested = true;
                    }
                changed
            }
            "structureRadio" => {
                let cur = f.keys.iter().find(|k| out.get(*k).is_some_and(|v| v != "no")).cloned();
                // A multi-selection whose structures differ: nothing is
                // picked, and None clears them all.
                let mixed = cur.is_none() && f.keys.iter().any(|k| self.mixed.contains(k));
                let mut pick: Option<Option<String>> = None;
                ui.horizontal_wrapped(|ui| {
                    if ui.selectable_label(cur.is_none() && !mixed, f.placeholder.as_deref().unwrap_or("None")).clicked() {
                        pick = Some(None);
                    }
                    for k in &f.keys {
                        let label = f.option_label(k).unwrap_or(k);
                        if ui.selectable_label(cur.as_ref() == Some(k), label).clicked() {
                            pick = Some(Some(k.clone()));
                        }
                    }
                });
                match pick {
                    Some(p) if p != cur || mixed => {
                        for k in &f.keys {
                            out.remove(k);
                        }
                        if let Some(k) = p {
                            out.insert(k, "yes".into());
                        }
                        true
                    }
                    _ => false,
                }
            }
            "combo" | "typeCombo" | "networkCombo" if !key.is_empty() => self.combo(ui, &key, f, out),
            "semiCombo" if !key.is_empty() => self.semi_combo(ui, &key, f, out),
            "multiCombo" | "manyCombo" => {
                let keys: Vec<(String, String)> = if f.kind == "manyCombo" {
                    f.keys.iter().map(|k| (k.clone(), f.option_label(k).unwrap_or(k).to_string())).collect()
                } else {
                    let mut k: Vec<(String, String)> = f.options.iter().map(|(v, l)| (format!("{key}{v}"), l.clone())).collect();
                    for t in out.keys() {
                        if t.starts_with(&key) && !k.iter().any(|(x, _)| x == t) {
                            k.push((t.clone(), t[key.len()..].to_string()));
                        }
                    }
                    k
                };
                self.yes_keys(ui, id, &keys, out)
            }
            "access" => {
                let mut changed = false;
                egui::Grid::new(("access", id)).num_columns(2).show(ui, |ui| {
                    for k in &f.keys {
                        let label = if k == "access" { "All".to_string() } else { title_case(k) };
                        ui.label(label);
                        changed |= self.combo(ui, k, f, out);
                        ui.end_row();
                    }
                });
                changed
            }
            "address" => {
                // The field's key is the prefix: addr, or post, memorial:addr...
                let prefix = format!("{}:", f.key.as_deref().unwrap_or("addr"));
                let keys = address_keys(&prefix, out);
                let mut changed = false;
                let labels: Vec<String> = keys.iter().map(|k| title_case(&k[prefix.len()..])).collect();
                // Rows of a fixed-width label and a box. (In an egui Grid the
                // boxes came out a few points too wide, widening the panel.)
                let label_w = labels.iter().map(|l| text_width(ui, l)).fold(0.0, f32::max) + ui.spacing().item_spacing.x;
                for (k, l) in keys.iter().zip(&labels) {
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(egui::vec2(label_w, ui.spacing().interact_size.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_min_width(label_w);
                            ui.label(l);
                        });
                        changed |= self.text(ui, k, "", out);
                    });
                }
                if prefix == "addr:" {
                    crate::next_address::step_picker(ui, &mut self.addr_step);
                }
                changed
            }
            "integer" | "number" if !key.is_empty() => {
                let mut changed = false;
                // Right to left, so the box gets whatever the buttons leave.
                ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let step = f.increment.unwrap_or(1.0);
                    for (label, d, tip) in [("+", step, "Increase"), ("−", -step, "Decrease")] {
                        if ui.small_button(label).on_hover_text(tip).clicked() {
                            let cur = out.get(&key).cloned().unwrap_or_default();
                            changed |= set_value(out, &key, &step_number(&cur, d, f, &key));
                        }
                    }
                    if self.text(ui, &key, f.placeholder.as_deref().unwrap_or(""), out) {
                        // iD keeps typed numbers within the field's limits.
                        if let Some(v) = out.get(&key).map(|v| clamp_numbers(v, f)) {
                            set_value(out, &key, &v);
                        }
                        changed = true;
                    }
                }));
                changed
            }
            // Each side falls back to the shared value, so one side set on
            // roads whose sides differ would overwrite the other side too.
            "directionalCombo" if f.all_keys().iter().any(|k| self.mixed.contains(*k)) => {
                ui.label(RichText::new("The sides differ: select fewer features to edit this").weak().italics());
                false
            }
            "directionalCombo" if !key.is_empty() && f.keys.len() == 2 => self.directional_combo(ui, &key, f, out),
            "textarea" if !key.is_empty() => self.text_multi(ui, &key, f, out),
            "schedule" if !key.is_empty() => self.schedule(ui, &key, f, out),
            "roadspeed" if !key.is_empty() => self.road_speed(ui, &key, f, out),
            // Website, Phone, Email...: also contact:website etc.
            "url" | "tel" | "email" if !key.is_empty() && !f.keys.is_empty() => {
                let buf = self.buf.entry(key.clone()).or_insert_with(|| alt_key_value(out, &key, &f.keys));
                let resp = ui.add(
                    egui::TextEdit::singleline(buf)
                        .hint_text(f.placeholder.as_deref().unwrap_or(""))
                        .char_limit(MAX_LEN)
                        .desired_width(f32::INFINITY),
                );
                resp.lost_focus() && set_alt_keys(out, &key, &f.keys, buf)
            }
            // iD's richer fields (one key each, so a mixed selection keeps
            // the plain box).
            "localized" if !key.is_empty() && !self.mixed.contains(&key) => self.localized(ui, id, &key, f, out),
            "colour" if !key.is_empty() && !self.mixed.contains(&key) => self.colour(ui, &key, f, out),
            "roadheight" if !key.is_empty() && !self.mixed.contains(&key) => self.roadheight(ui, &key, f, out),
            "identifier" if !key.is_empty() && !self.mixed.contains(&key) => self.identifier(ui, &key, f, out),
            "wikidata" if !key.is_empty() && !self.mixed.contains(&key) => self.wikidata(ui, &key, f, out),
            "text" if !key.is_empty() => self.text_suggest(ui, &key, f.placeholder.as_deref().unwrap_or(""), out),
            _ if !key.is_empty() => self.text(ui, &key, f.placeholder.as_deref().unwrap_or(""), out),
            _ => {
                let mut changed = false;
                for k in &f.keys {
                    changed |= self.text(ui, k, k, out);
                }
                changed
            }
        }
    }

    /// iD's speed limit field: a number and its unit. A number typed in
    /// mph is saved as "30 mph"; km/h is OSM's default, so no unit. Words
    /// (none, signals, GB:nsl_single...) are saved as typed.
    fn road_speed(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let cur = out.get(key).cloned().unwrap_or_default();
        let mph = speed_in_mph(&cur).unwrap_or_else(|| {
            self.speed_units.get(key).copied().unwrap_or_else(|| crate::region::uses_mph(self.country))
        });
        let mut changed = false;
        // Right to left: the unit buttons take what they need and the box
        // the rest. (A guessed width for the buttons was too small, and the
        // row pushed the side panel wider on every frame.)
        ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut pick = mph;
            ui.selectable_value(&mut pick, true, "mph");
            ui.selectable_value(&mut pick, false, "km/h");
            let buf = self.buf.entry(key.to_string()).or_insert_with(|| speed_number(&cur));
            let resp = ui.add(
                egui::TextEdit::singleline(buf)
                    .hint_text(f.placeholder.as_deref().unwrap_or(""))
                    .char_limit(MAX_LEN)
                    .desired_width(ui.available_width().max(40.0)),
            );
            if resp.lost_focus() {
                changed |= set_value(out, key, &speed_value(buf, mph));
            }
            if pick != mph {
                self.speed_units.insert(key.to_string(), pick);
                if let Some(v) = out.get(key).cloned() {
                    changed |= set_value(out, key, &speed_value(&speed_number(&v), pick));
                }
            }
        }));
        changed
    }

    /// iD's directionalCombo (sidewalks, bike lanes): a combo for each side.
    /// Both sides the same are saved as the common key (sidewalk:both,
    /// cycleway); different sides as the left and right keys.
    fn directional_combo(&mut self, ui: &mut egui::Ui, id: &str, f: &Field, out: &mut Tags) -> bool {
        let common = f.key.clone().unwrap_or_default();
        let mut changed = false;
        egui::Grid::new(("directional", id)).num_columns(2).show(ui, |ui| {
            for side in &f.keys {
                let label = if side.ends_with(":left") { "Left" } else if side.ends_with(":right") { "Right" } else { side.as_str() };
                ui.label(label);
                let mut one = Tags::new();
                if let Some(v) = side_value(out, &common, side) {
                    one.insert(side.clone(), v);
                }
                if self.combo(ui, side, f, &mut one) {
                    set_side(out, &common, &f.keys, side, one.get(side).cloned());
                    changed = true;
                }
                ui.end_row();
            }
        });
        changed
    }

    fn text(&mut self, ui: &mut egui::Ui, key: &str, hint: &str, out: &mut Tags) -> bool {
        let buf = self.buf.entry(key.to_string()).or_insert_with(|| out.get(key).cloned().unwrap_or_default());
        let resp = ui.add(egui::TextEdit::singleline(buf).hint_text(hint).char_limit(MAX_LEN).desired_width(f32::INFINITY));
        resp.lost_focus() && set_value(out, key, buf)
    }

    /// A plain text field with popular values from taginfo under it.
    fn text_suggest(&mut self, ui: &mut egui::Ui, key: &str, hint: &str, out: &mut Tags) -> bool {
        let tag_info = (!self.taginfo_off).then_some(&self.taginfo);
        // set_value keeps MAX_LEN, so a preset field does too; longer
        // values are edited in the tag list.
        let limit = MAX_LEN;
        let buf = self.buf.entry(key.to_string()).or_insert_with(|| out.get(key).cloned().unwrap_or_default());
        // For screenshots (--combo field:KEY=TEXT): focused, with text typed.
        let typed = self.open_combo.as_deref().and_then(|c| c.strip_prefix("field:")?.strip_prefix(key)?.strip_prefix('=')).map(str::to_string);
        if let Some(t) = &typed {
            *buf = t.clone();
            self.shot_suggest = self.open_combo.take();
        }
        let force = self.shot_suggest.as_deref().is_some_and(|c| c.strip_prefix("field:").and_then(|c| c.strip_prefix(key)).is_some_and(|c| c.starts_with('=')));
        let (_, apply) = suggest_text(ui, tag_info, Suggest::Values(key), buf, None, hint, force, limit);
        apply && set_value(out, key, buf)
    }

    fn text_multi(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let buf = self.buf.entry(key.to_string()).or_insert_with(|| out.get(key).cloned().unwrap_or_default());
        let resp = ui.add(
            egui::TextEdit::multiline(buf)
                .hint_text(f.placeholder.as_deref().unwrap_or(""))
                .char_limit(MAX_LEN)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        resp.lost_focus() && set_value(out, key, buf)
    }

    /// A drop-down of the field's options with a box to type any value.
    fn combo(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let cur = out.get(key).cloned();
        let text = match &cur {
            Some(v) => RichText::new(f.option_label(v).unwrap_or(v)),
            None => RichText::new(f.placeholder.as_deref().unwrap_or("–")).color(ui.visuals().weak_text_color()),
        };
        let mut pick: Option<Option<String>> = None;
        if self.open_combo.as_deref() == Some(key) {
            self.open_combo = None;
            let id = ui.make_persistent_id(egui::Id::new(("combo", key))).with("popup");
            ui.memory_mut(|m| m.open_popup(id));
        }
        let filter = &mut self.combo_filter;
        let (taginfo, taginfo_off, hide) = (&self.taginfo, self.taginfo_off, &self.combo_hide);
        egui::ComboBox::from_id_salt(("combo", key))
            .selected_text(text)
            .width(ui.available_width())
            .height(320.0)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                let r = ui.add(egui::TextEdit::singleline(filter).hint_text("Type to filter, or a new value").char_limit(MAX_LEN));
                if !r.has_focus() && filter.is_empty() {
                    r.request_focus();
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !filter.trim().is_empty();
                let typed = filter.trim().to_string();
                // Enter takes the first listed value that starts with the text.
                let mut first: Option<String> = None;
                let mut note = |v: &str, l: &str, q: &str| {
                    if first.is_none() && (v.to_lowercase().starts_with(q) || l.to_lowercase().starts_with(q)) {
                        first = Some(v.to_string());
                    }
                };
                if cur.is_some() && ui.selectable_label(false, RichText::new("Remove value").italics()).clicked() {
                    pick = Some(None);
                }
                let q = typed.to_lowercase();
                for (v, l) in &f.options {
                    if !q.is_empty() && !v.to_lowercase().contains(&q) && !l.to_lowercase().contains(&q) {
                        continue;
                    }
                    note(v, l, &q);
                    if ui.selectable_label(cur.as_ref() == Some(v), l).on_hover_text(v).clicked() {
                        pick = Some(Some(v.clone()));
                    }
                }
                // Popular values from taginfo that the field does not list.
                let tag_key = key.split('\0').next().unwrap_or(key);
                let values = if taginfo_off { crate::taginfo::Values::Failed } else { taginfo.values(ui.ctx(), tag_key) };
                match values {
                    crate::taginfo::Values::Loading => {
                        ui.separator();
                        ui.label(RichText::new("Loading suggestions…").weak().italics());
                    }
                    crate::taginfo::Values::Ready(list) => {
                        let extra: Vec<_> = list
                            .iter()
                            .filter(|s| !f.options.iter().any(|(v, _)| v == &s.value) && !hide.contains(&s.value))
                            .filter(|s| q.is_empty() || s.value.to_lowercase().contains(&q))
                            .collect();
                        if !extra.is_empty() {
                            ui.separator();
                            ui.label(RichText::new("Popular values (taginfo)").weak().small());
                            for s in extra {
                                note(&s.value, &crate::taginfo::display(&s.value), &q);
                                let tip = format!("{}={} · used {} times", tag_key, s.value, s.count);
                                let tip = match &s.description {
                                    Some(d) if !d.is_empty() => format!("{tip}\n{d}"),
                                    _ => tip,
                                };
                                let label = crate::taginfo::display(&s.value);
                                if ui.selectable_label(cur.as_ref() == Some(&s.value), label).on_hover_text(tip).clicked() {
                                    pick = Some(Some(s.value.clone()));
                                }
                            }
                        }
                    }
                    crate::taginfo::Values::Failed => {}
                }
                if enter && pick.is_none() {
                    // A value not in the lists is written the way iD writes
                    // it (snake_case, lower case), if the field allows one.
                    pick = first.take().or_else(|| (f.custom_values != Some(false)).then(|| typed_value(&typed, f))).map(Some);
                }
            });
        let Some(p) = pick else { return false };
        self.combo_filter.clear();
        ui.memory_mut(|m| m.close_popup());
        set_value(out, key, &p.unwrap_or_default())
    }

    /// Values separated by ";" shown as removable chips, plus a combo to add one.
    fn semi_combo(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let mut vals: Vec<String> =
            out.get(key).map(|v| v.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
        let mut changed = false;
        if !vals.is_empty() {
            ui.horizontal_wrapped(|ui| {
                let mut remove = None;
                for (i, v) in vals.iter().enumerate() {
                    if ui.button(format!("{} ×", f.option_label(v).unwrap_or(v))).on_hover_text("Remove").clicked() {
                        remove = Some(i);
                    }
                }
                if let Some(i) = remove {
                    vals.remove(i);
                    changed = true;
                }
            });
        }
        let mut add = Tags::new();
        let opts = Field { options: f.options.iter().filter(|(v, _)| !vals.contains(v)).cloned().collect(), ..field_like(f) };
        self.combo_hide = vals.clone();
        let picked = self.combo(ui, &format!("{key}\u{0}add"), &opts, &mut add);
        self.combo_hide.clear();
        if picked {
            if let Some(v) = add.into_values().next() {
                // iD: "a, b" or "a;b" adds two values; no duplicates.
                for part in v.split([';', ',']).map(str::trim).filter(|p| !p.is_empty()) {
                    if !vals.iter().any(|x| x == part) {
                        vals.push(part.to_string());
                        changed = true;
                    }
                }
            }
        }
        changed && set_value(out, key, &vals.join(";"))
    }

    /// Keys that are either "yes" or absent, as chips plus an add combo.
    fn yes_keys(&mut self, ui: &mut egui::Ui, id: &str, keys: &[(String, String)], out: &mut Tags) -> bool {
        let mut changed = false;
        // Chips for the keys that are set (no empty row when none is).
        if keys.iter().any(|(k, _)| out.get(k).is_some_and(|v| v != "no")) {
            ui.horizontal_wrapped(|ui| {
                for (k, l) in keys {
                    if out.get(k).is_some_and(|v| v != "no") && ui.button(format!("{l} ×")).on_hover_text(k).clicked() {
                        out.remove(k);
                        changed = true;
                    }
                }
            });
        }
        let rest: Vec<&(String, String)> = keys.iter().filter(|(k, _)| !out.contains_key(k)).collect();
        if !rest.is_empty() {
            egui::ComboBox::from_id_salt(("yes_keys", id)).selected_text("Add…").width(ui.available_width()).height(320.0).show_ui(ui, |ui| {
                for (k, l) in rest {
                    if ui.selectable_label(false, l).on_hover_text(k).clicked() {
                        out.insert(k.clone(), "yes".into());
                        changed = true;
                    }
                }
            });
        }
        changed
    }

    fn tag_list(&mut self, ui: &mut egui::Ui, tags: &Tags) -> Option<Tags> {
        let mut out = None;
        let hiding = self.hide_tags.is_some() && !self.show_meta && !self.text_view;
        let hidden = self.hide_tags.map_or(0, |h| tags.keys().filter(|k| (h.is_hidden)(k)).count());
        let title = if hiding && hidden > 0 { format!("Tags ({} of {})", tags.len() - hidden, tags.len()) } else { format!("Tags ({})", tags.len()) };
        egui::CollapsingHeader::new(RichText::new(title).strong()).id_salt("tags").default_open(true).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.text_view, false, "List");
                ui.selectable_value(&mut self.text_view, true, "Text");
                let same = ui.add_enabled(self.same_block.is_none(), egui::Button::new("Select same").small());
                let same = match &self.same_block {
                    Some(why) => same.on_disabled_hover_text(why),
                    None => same.on_hover_text("Select every feature in view with the same tags as this one (source, note and similar are ignored)"),
                };
                if same.clicked() {
                    self.select_ask = Some(SelectAsk::Same);
                }
                if self.hide_tags.is_some() && hidden > 0 && !self.text_view {
                    let label = if self.show_meta { "Hide metadata" } else { "Show all" };
                    if ui
                        .selectable_label(self.show_meta, label)
                        .on_hover_text(format!("{hidden} {}", self.hide_tags.map_or("", |h| h.what)))
                        .clicked()
                    {
                        self.show_meta = !self.show_meta;
                    }
                }
            });
            if self.text_view {
                let limit = self.tag_limit;
                let rows = (self.tag_text.lines().count() + 1).clamp(6, 24);
                let mut layouter = |ui: &egui::Ui, text: &str, wrap: f32| {
                    let job = tagtext::highlight(ui, text, limit, wrap);
                    ui.fonts(|f| f.layout_job(job))
                };
                ui.add(
                    egui::TextEdit::multiline(&mut self.tag_text)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(rows)
                        .desired_width(f32::INFINITY)
                        .layouter(&mut layouter),
                );
                let parsed = parse_tags(&self.tag_text, limit);
                ui.horizontal(|ui| {
                    let changed = parsed.as_ref().is_ok_and(|t| t != tags);
                    if ui.add_enabled(changed, egui::Button::new("Apply tags")).clicked() {
                        out = parsed.clone().ok();
                    }
                    if let Err(line) = &parsed {
                        let msg = tagtext::bad_line_message(line, limit);
                        ui.add(egui::Label::new(RichText::new(msg).color(Color32::LIGHT_RED)).truncate());
                    }
                });
                return;
            }
            let mut commit = false;
            let mut remove = None;
            // For screenshots (--combo key:TEXT or value:KEY=TEXT): a box
            // focused with text typed in, to show its suggestions.
            if let Some(spec) = self.open_combo.clone() {
                if let Some(t) = spec.strip_prefix("key:") {
                    self.rows.push((String::new(), t.to_string(), String::new()));
                    self.shot_suggest = self.open_combo.take();
                } else if let Some((k, t)) = spec.strip_prefix("value:").and_then(|x| x.split_once('=')) {
                    if let Some(i) = self.rows.iter().position(|r| r.1 == k) {
                        self.rows[i].2 = t.to_string();
                    }
                    self.shot_suggest = self.open_combo.take();
                }
            }
            let shot = self.shot_suggest.clone().unwrap_or_default();
            let force_key = |k: &str| shot.strip_prefix("key:") == Some(k);
            let force_value = |k: &str| shot.strip_prefix("value:").and_then(|x| x.split_once('=')).is_some_and(|(sk, _)| sk == k);
            let last = self.rows.len().saturating_sub(1);
            let tag_info = (!self.taginfo_off).then_some(&self.taginfo);
            let limit = self.char_limit();
            let w = ui.available_width() - 52.0;
            // The key column fits the longest key, within 30-50% of the width.
            let font = egui::TextStyle::Body.resolve(ui.style());
            let widest = self
                .rows
                .iter()
                .map(|r| ui.fonts(|f| f.layout_no_wrap(r.1.clone(), font.clone(), Color32::WHITE).size().x))
                .fold(0.0f32, f32::max);
            let key_w = (widest + 20.0).clamp(w * 0.30, w * 0.50);
            let pick_block = self.select_block.clone();
            let mut ask = None;
            for (i, (was, k, v)) in self.rows.iter_mut().enumerate() {
                // A tag that was there and is metadata: hidden, but kept.
                if hiding && !was.is_empty() && was == k && self.hide_tags.is_some_and(|h| (h.is_hidden)(k)) {
                    continue;
                }
                let shown = ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let fk = force_key(k);
                    let (kr, k_apply) = suggest_text(ui, tag_info, Suggest::Keys, k, Some(egui::vec2(key_w, 20.0)), "key", fk, limit);
                    if self.focus_new_row && i == last {
                        kr.request_focus();
                        self.focus_new_row = false;
                    }
                    let key_now = k.trim().to_string();
                    let fv = force_value(&key_now);
                    if !key_now.is_empty() {
                        kr.on_hover_text(&key_now);
                    }
                    // Only a saved value shows as JSON: one being typed
                    // keeps its box until it is applied.
                    let unsaved = was.is_empty() || was != k || tags.get(was.as_str()) != Some(&*v);
                    let json = if unsaved { None } else { tagtext::parse_json(v) };
                    let mut v_apply = false;
                    if let Some(j) = &json {
                        let open = self.json_open.contains(&key_now);
                        if ui.small_button(if open { "▾" } else { "▸" }).on_hover_text("Show the JSON").clicked() {
                            if open {
                                self.json_open.remove(&key_now);
                            } else {
                                self.json_open.insert(key_now.clone());
                            }
                        }
                        let text = tagtext::summary(j);
                        ui.add_sized(egui::vec2(w - key_w - 28.0, 20.0), egui::Label::new(text).truncate())
                            .on_hover_text("A JSON value: edit it in the Text view");
                    } else {
                        let size = Some(egui::vec2(w - key_w - 4.0, 20.0));
                        v_apply = suggest_text(ui, tag_info, Suggest::Values(&key_now), v, size, "value", fv, limit).1;
                    }
                    commit |= k_apply || v_apply;
                    // Only for a tag as it is saved, not one being typed.
                    let saved = (!was.is_empty() && was == k).then(|| tags.get(was.as_str())).flatten();
                    let b = ui.add_enabled(saved.is_some() && pick_block.is_none(), egui::Button::new("⌖").small());
                    let b = match &pick_block {
                        Some(why) => b.on_disabled_hover_text(why.clone()),
                        None => b.on_hover_text("Select every feature in view with this tag"),
                    };
                    if let (true, Some(val)) = (b.clicked(), saved) {
                        ask = Some(SelectAsk::Tag(was.clone(), val.clone()));
                    }
                    if ui.small_button("×").on_hover_text("Remove tag").clicked() {
                        remove = Some(i);
                    }
                    json
                });
                if let Some(j) = shown.inner.filter(|_| self.json_open.contains(k.trim())) {
                    egui::Frame::new().fill(ui.visuals().faint_bg_color).inner_margin(4.0).show(ui, |ui| {
                        let job = tagtext::json_tree(ui, &j);
                        ui.add(egui::Label::new(job).wrap());
                    });
                }
            }
            if ask.is_some() {
                self.select_ask = ask;
            }
            if let Some(i) = remove {
                self.rows.remove(i);
                commit = true;
            }
            if ui.button("+ Add tag").clicked() {
                self.rows.push((String::new(), String::new(), String::new()));
                self.focus_new_row = true;
            }
            if commit {
                let t = rows_to_tags(&mut self.rows);
                if &t != tags {
                    out = Some(t);
                }
            }
        });
        out
    }
}
