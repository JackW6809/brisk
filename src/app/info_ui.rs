//! The Measurement and History panels, as iD's ⌘⇧M and ⌘⇧H: a small window
//! over the map showing what is selected, how long or big it is, and (OSM
//! only) who edited it last. Both read only; they work in every mode.

use super::*;
use crate::measure::{self, Part, Shape};
use crate::osm::history::{self, Entry};
use egui::{vec2, Align2, RichText};

/// How long a failed history lookup stands before it is tried again.
const HISTORY_RETRY: std::time::Duration = std::time::Duration::from_secs(20);

/// What a history lookup has come to.
#[derive(Clone, Debug)]
pub(crate) enum Hist {
    Loading,
    /// The entry for the version loaded (if the server had one) and how many versions there are.
    Done(Option<Entry>, usize),
    /// Why, and when: it is asked again after `HISTORY_RETRY`.
    Failed(String, Instant),
}

/// A lookup: server, feature, and the version loaded (a save makes a new one).
pub(super) type HistKey = (usize, ERef, u32);

#[derive(Default)]
pub(crate) struct InfoPanel {
    pub measure: bool,
    pub history: bool,
    /// History per feature, fetched once.
    pub cache: HashMap<HistKey, Hist>,
}

impl App {
    /// Does this server have an OSM history to show? Not a plugin's.
    fn has_history(&self) -> bool {
        self.server_info().supports(Feature::OsmServices)
    }

    pub(super) fn info_keys(&mut self, ctx: &egui::Context) {
        let short = |k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, k)));
        if short(Key::M) {
            self.info.measure = !self.info.measure;
        }
        if short(Key::H) && self.has_history() {
            self.info.history = !self.info.history;
        }
    }

    /// The selection as measurable parts, and whether some nodes aren't loaded.
    fn measure_parts(&self) -> (Vec<Part>, bool) {
        let g = &self.store.cur;
        let mut missing = false;
        let mut parts = Vec::new();
        let way_pts = |id: Id, missing: &mut bool| -> Vec<(i64, f64, f64)> {
            let Some(w) = g.ways.get(&id) else {
                *missing = true;
                return Vec::new();
            };
            w.nodes
                .iter()
                .filter_map(|n| match g.nodes.get(n) {
                    Some(n) => Some((n.id, n.lon, n.lat)),
                    None => {
                        *missing = true;
                        None
                    }
                })
                .collect()
        };
        for r in self.selection() {
            match r.kind {
                Kind::Node => match g.nodes.get(&r.id) {
                    Some(n) => {
                        let shape = if self.features.standalone(&self.store, n.id) { Shape::Point } else { Shape::Vertex };
                        parts.push(Part::new(shape, vec![(n.id, n.lon, n.lat)]));
                    }
                    None => missing = true,
                },
                Kind::Way => {
                    let pts = way_pts(r.id, &mut missing);
                    let area = g.ways.get(&r.id).is_some_and(|w| w.is_closed() && style::is_area(&w.tags));
                    parts.push(Part::new(if area { Shape::Area } else { Shape::Line }, pts));
                }
                Kind::Relation => {
                    let mut part = Part::new(Shape::Relation, Vec::new());
                    let mut seen = HashSet::new();
                    let mut todo = vec![(r.id, 0)];
                    while let Some((rid, depth)) = todo.pop() {
                        if !seen.insert(rid) {
                            continue;
                        }
                        let Some(rel) = g.relations.get(&rid) else {
                            missing = true;
                            continue;
                        };
                        for m in &rel.members {
                            match m.kind {
                                Kind::Node => match g.nodes.get(&m.id) {
                                    Some(n) => part.points.push((n.id, n.lon, n.lat)),
                                    None => missing = true,
                                },
                                Kind::Way => {
                                    let pts = way_pts(m.id, &mut missing);
                                    part.lines.push(pts.iter().map(|p| (p.1, p.2)).collect());
                                    part.points.extend(pts);
                                }
                                Kind::Relation if depth < 3 => todo.push((m.id, depth + 1)),
                                Kind::Relation => {}
                            }
                        }
                    }
                    parts.push(part);
                }
            }
        }
        (parts, missing)
    }

    /// Starts the history lookup for the selected feature if it needs one.
    fn history_wanted(&mut self, ctx: &egui::Context) -> Option<(ERef, u32)> {
        let r = self.selected?;
        if r.id < 0 {
            return None;
        }
        let version = self.store.cur.get(r).map(|e| e.version()).unwrap_or(0);
        let key = (self.server, r, version);
        // A failed lookup is asked again after a while: the network may be back.
        let wanted = match self.info.cache.get(&key) {
            None => true,
            Some(Hist::Failed(_, at)) => at.elapsed() >= HISTORY_RETRY,
            Some(_) => false,
        };
        if wanted {
            self.info.cache.insert(key, Hist::Loading);
            let (api, tx, ctx) = (self.api.clone(), self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let result = api.history(r.kind, r.id).map_err(|e| e.to_string());
                let _ = tx.send(Msg::History { key, result });
                crate::pacing::wake(&ctx);
            });
        }
        Some((r, version))
    }

    /// A lookup came back.
    pub(super) fn history_arrived(&mut self, key: HistKey, result: Result<Vec<Entry>, String>) {
        let h = match result {
            Ok(list) => Hist::Done(history::pick(&list, key.2).cloned(), list.len()),
            Err(e) => Hist::Failed(e, Instant::now()),
        };
        self.info.cache.insert(key, h);
    }

    pub(super) fn info_window(&mut self, ctx: &egui::Context, rect: Rect) {
        let history = self.info.history && self.has_history();
        if !self.info.measure && !history {
            return;
        }
        let (parts, missing) = if self.info.measure { self.measure_parts() } else { (Vec::new(), false) };
        let mut hist = None;
        if history {
            hist = Some(self.history_wanted(ctx));
        }
        let live = self.server_info().live;
        let single = self.selected;
        let unsaved = single.is_some_and(|r| r.id < 0);
        let mut close = (false, false);
        egui::Window::new("Info")
            .collapsible(false)
            .resizable(false)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(rect.left_bottom() + vec2(12.0, -40.0))
            .show(ctx, |ui| {
                if self.info.measure {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Measurement").strong());
                        if ui.small_button("✕").on_hover_text(format!("Close ({})", crate::keys("⌘⇧M"))).clicked() {
                            close.0 = true;
                        }
                    });
                    if parts.is_empty() {
                        ui.label("Select a feature to measure it.");
                    } else {
                        let r = measure::measure(&parts);
                        egui::Grid::new("measure_grid").num_columns(2).show(ui, |ui| {
                            let mut row = |k: &str, v: String| {
                                ui.label(k);
                                ui.label(v);
                                ui.end_row();
                            };
                            row("Geometry", r.label.clone());
                            let multi = parts.len() > 1;
                            if let Some(l) = r.length_m {
                                row(if multi { "Total length" } else { "Length" }, measure::length_text(l));
                            }
                            if let Some(a) = r.area_m2 {
                                row(if multi { "Total area" } else { "Area" }, measure::area_text(a));
                            }
                            if let Some(p) = r.perimeter_m {
                                row(if multi { "Total perimeter" } else { "Perimeter" }, measure::length_text(p));
                            }
                            row("Nodes", r.nodes.to_string());
                            if let Some(c) = r.centroid {
                                row("Centroid", measure::centroid_text(c));
                            }
                        });
                        if missing {
                            ui.small("Some nodes aren't loaded, so this is only part of it.");
                        }
                    }
                }
                if let Some(h) = hist {
                    if self.info.measure {
                        ui.separator();
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("History").strong());
                        if ui.small_button("✕").on_hover_text(format!("Close ({})", crate::keys("⌘⇧H"))).clicked() {
                            close.1 = true;
                        }
                    });
                    self.history_section(ui, single, unsaved, h, live);
                }
            });
        if close.0 {
            self.info.measure = false;
        }
        if close.1 {
            self.info.history = false;
        }
    }

    fn history_section(&self, ui: &mut egui::Ui, single: Option<ERef>, unsaved: bool, wanted: Option<(ERef, u32)>, live: bool) {
        let Some(r) = single else {
            ui.label("Select one feature to see its history.");
            return;
        };
        if unsaved {
            ui.label("Not saved yet");
            return;
        }
        let Some((_, version)) = wanted else { return };
        let base = history::web_base(live);
        match self.info.cache.get(&(self.server, r, version)) {
            None | Some(Hist::Loading) => {
                ui.label("Loading…");
            }
            Some(Hist::Failed(e, _)) => {
                ui.label(format!("Couldn't get the history: {e}"));
            }
            Some(Hist::Done(None, _)) => {
                ui.label("The server has no history for this feature.");
            }
            Some(Hist::Done(Some(e), count)) => {
                egui::Grid::new("history_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Version");
                    ui.label(format!("{} of {count}", e.version));
                    ui.end_row();
                    ui.label("Last editor");
                    ui.label(e.user.clone().unwrap_or_else(|| "(anonymous)".into()));
                    ui.end_row();
                    if let Some(t) = &e.timestamp {
                        ui.label("Edited");
                        ui.label(history::timestamp_text(t));
                        ui.end_row();
                    }
                    if let Some(c) = e.changeset {
                        ui.label("Changeset");
                        match base {
                            Some(b) => ui.hyperlink_to(c.to_string(), history::changeset_url(b, c)),
                            None => ui.label(c.to_string()),
                        };
                        ui.end_row();
                    }
                });
                if let Some(b) = base {
                    ui.hyperlink_to("View history on openstreetmap.org", history::history_url(b, r.kind, r.id));
                }
            }
        }
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;

    #[test]
    fn a_failed_history_lookup_is_tried_again() {
        let mut app = super::super::test_app();
        // Nothing listens here: no server is contacted.
        app.api = crate::osm::api::Api::new(crate::osm::api::Server { url: "http://127.0.0.1:1".into(), ..Default::default() });
        app.selected = Some(ERef::node(5));
        let ctx = egui::Context::default();
        let key = (app.server, ERef::node(5), 0);
        app.history_arrived(key, Err("offline".into()));
        app.history_wanted(&ctx);
        assert!(matches!(app.info.cache[&key], Hist::Failed(..)), "not at once");
        let Some(old) = Instant::now().checked_sub(HISTORY_RETRY) else { return };
        app.info.cache.insert(key, Hist::Failed("offline".into(), old));
        app.history_wanted(&ctx);
        assert!(matches!(app.info.cache[&key], Hist::Loading));
    }
}
