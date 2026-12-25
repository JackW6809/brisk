//! Custom map data, as in iD's Map Data pane: a GPX, GeoJSON or KML file
//! (from disk, a URL, or dropped on the window) drawn over the map in
//! magenta, read-only. The file's path or URL is remembered between runs.

use super::*;
use crate::custom_data::{self, CustomData};
use egui::{vec2, RichText};
use std::io::Read as _;

/// Files bigger than this are refused (a long GPX track is a few MB).
const MAX_BYTES: u64 = 100 * 1024 * 1024;
const EXTENSIONS: [&str; 4] = ["gpx", "geojson", "json", "kml"];

const INK: Color32 = Color32::from_rgb(0xff, 0x26, 0xd4);
/// The glow round the clicked feature.
const SELECTED: Color32 = Color32::from_rgba_premultiplied(0xc8, 0xb4, 0x46, 0xc8);

pub(crate) struct CustomLayer {
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    pub data: Option<Arc<CustomData>>,
    pub show: bool,
    /// Where the shown data came from: a file path or a URL.
    pub source: Option<String>,
    loading: Option<String>,
    error: Option<String>,
    url: String,
    picking: bool,
    /// Bumped by every load, pick and Remove: a result tagged with an older
    /// number was replaced or removed meanwhile, and is dropped.
    gen: u64,
    /// The clicked feature (index into `CustomData::features`), whose
    /// properties show in a window, and where that window first opens.
    pub selected: Option<usize>,
    window_at: Pos2,
    /// Bounds to zoom to once the map has its size (a load can finish
    /// before the first layout, when the size isn't known yet).
    fit_to: Option<[f64; 4]>,
}

/// A load finished: its source, whether to zoom to it, and the result
/// (None: the file picker was cancelled).
struct Loaded {
    gen: u64,
    source: String,
    /// From the file picker (which reads the file itself), not `load`.
    picked: bool,
    fit: bool,
    result: Option<Result<CustomData, String>>,
}

impl Default for CustomLayer {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, data: None, show: true, source: None, loading: None, error: None, url: String::new(), picking: false, gen: 0, selected: None, window_at: Pos2::ZERO, fit_to: None }
    }
}

impl CustomLayer {
    /// Reads a file or URL off the UI thread; `fit` zooms to it once loaded.
    pub fn load(&mut self, ctx: &egui::Context, source: String, fit: bool) {
        self.gen += 1;
        self.loading = Some(source.clone());
        self.error = None;
        let (tx, ctx, gen) = (self.tx.clone(), ctx.clone(), self.gen);
        std::thread::spawn(move || {
            let result = read_source(&source).and_then(|b| custom_data::parse(&display_name(&source), &b).map_err(|e| format!("{e:#}")));
            let _ = tx.send(Loaded { gen, source, picked: false, fit, result: Some(result) });
            crate::pacing::wake(&ctx);
        });
    }

    /// 1 while a file or URL is loading (for --shot to wait on).
    pub fn loading(&self) -> usize {
        usize::from(self.loading.is_some() || self.picking || self.fit_to.is_some())
    }

    fn clear(&mut self) {
        // Loads still running must not bring the layer back.
        self.gen += 1;
        self.loading = None;
        self.selected = None;
        self.fit_to = None;
        self.data = None;
        self.source = None;
        self.error = None;
    }
}

fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// The file name of a path or URL, for the pane and the parser.
fn display_name(source: &str) -> String {
    // Only an address has a query or fragment; a file name may hold either.
    let s = if is_url(source) { source.split(['?', '#']).next().unwrap_or(source) } else { source };
    let s = s.trim_end_matches('/');
    s.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(source).to_string()
}

fn read_source(source: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    if is_url(source) {
        let agent = crate::http::agent(std::time::Duration::from_secs(30));
        let r = agent.get(source).call().map_err(|e| format!("Could not load {source}: {e}"))?;
        r.into_reader().take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("Could not load {source}: {e}"))?;
    } else {
        let f = std::fs::File::open(source).map_err(|e| format!("Could not open {}: {e}", display_name(source)))?;
        f.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("Could not read {}: {e}", display_name(source)))?;
    }
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("{} is over {} MB", display_name(source), MAX_BYTES / 1024 / 1024));
    }
    Ok(bytes)
}

fn supported(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

impl App {
    /// Takes finished loads, and a supported file dropped on the window.
    pub(super) fn custom_frame(&mut self, ctx: &egui::Context) {
        while let Ok(l) = self.custom.rx.try_recv() {
            if l.picked {
                self.custom.picking = false;
            }
            // A newer load or Remove came after this one (or the picker was cancelled).
            let Some(result) = l.result.filter(|_| l.gen == self.custom.gen) else { continue };
            if l.picked {
                // The picked file replaces any load still running.
                self.custom.gen += 1;
            }
            self.custom.loading = None;
            match result {
                Ok(d) => {
                    self.status = format!("Custom map data: {} ({})", d.name, d.summary());
                    let d = Arc::new(d);
                    self.custom.data = Some(d.clone());
                    self.custom.selected = None;
                    self.custom.source = Some(l.source);
                    if l.fit {
                        self.custom.show = true;
                    }
                    self.custom.error = None;
                    self.custom.fit_to = d.bounds().filter(|_| l.fit);
                }
                Err(e) => {
                    self.status = e.clone();
                    self.custom.error = Some(e);
                }
            }
        }
        if self.map_rect.is_positive() {
            if let Some(b) = self.custom.fit_to.take() {
                self.custom_zoom_to(b);
            }
        } else if self.custom.fit_to.is_some() {
            ctx.request_repaint();
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).find(|p| supported(p)));
        if let Some(p) = dropped {
            self.custom.load(ctx, p.to_string_lossy().into_owned(), true);
        }
    }

    /// Fits the view to the data.
    fn custom_zoom_to(&mut self, b: [f64; 4]) {
        let rect = if self.map_rect.is_positive() { self.map_rect } else { Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0)) };
        let (w, h) = ((b[2] - b[0]).max(1.0), (b[3] - b[1]).max(1.0));
        let scale = ((rect.width() as f64 - 80.0).max(100.0) / w).min((rect.height() as f64 - 80.0).max(100.0) / h);
        self.cam.center = [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0];
        self.cam.zoom = (scale * crate::geo::WORLD / 256.0).log2().clamp(2.0, 19.0);
    }

    /// The "Custom map data" section of the Map data pane.
    pub(super) fn custom_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Custom map data").strong());
        let has = self.custom.data.is_some();
        ui.horizontal(|ui| {
            ui.add_enabled(has, egui::Checkbox::new(&mut self.custom.show, ""));
            match &self.custom.data {
                Some(d) => {
                    ui.add(egui::Label::new(&d.name).truncate()).on_hover_text(self.custom.source.clone().unwrap_or_default());
                }
                None => {
                    let text = match &self.custom.source {
                        Some(s) => format!("{} (not loaded)", display_name(s)),
                        None => "No file loaded".into(),
                    };
                    ui.add(egui::Label::new(RichText::new(text).weak()).truncate());
                }
            }
        });
        if self.custom.data.is_none() && self.custom.source.is_some() {
            ui.horizontal(|ui| {
                if let Some(s) = self.custom.source.clone().filter(|_| self.custom.loading.is_none()) {
                    if ui.button("Retry").clicked() {
                        self.custom.load(ui.ctx(), s, false);
                    }
                }
                if ui.button("Remove").clicked() {
                    self.custom.clear();
                }
            });
        }
        if let Some(d) = self.custom.data.clone() {
            ui.small(d.summary());
            ui.horizontal(|ui| {
                if ui.button("Zoom to data").clicked() {
                    if let Some(b) = d.bounds() {
                        self.custom_zoom_to(b);
                    }
                }
                if ui.button("Remove").clicked() {
                    self.custom.clear();
                }
            });
        }
        ui.horizontal(|ui| {
            let picking = self.custom.picking;
            if ui.add_enabled(!picking, egui::Button::new("Open file…")).on_hover_text("GPX, GeoJSON or KML").clicked() {
                self.pick_custom_file(ui.ctx());
            }
            if let Some(s) = &self.custom.loading {
                ui.spinner();
                ui.small(format!("Loading {}…", display_name(s)));
            }
        });
        // Right to left, so the box takes only what the button leaves: sizing
        // it from the full width made the side panel grow every frame.
        let row = vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let url = self.custom.url.trim().to_string();
            let load = ui.add_enabled(is_url(&url), egui::Button::new("Load")).clicked();
            let r = ui.add(egui::TextEdit::singleline(&mut self.custom.url).hint_text("…or a URL").desired_width(ui.available_width()));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let url = self.custom.url.trim().to_string();
            if (load || enter) && is_url(&url) {
                self.custom.load(ui.ctx(), url, true);
            }
        });
        if let Some(e) = &self.custom.error {
            ui.colored_label(Color32::from_rgb(220, 80, 60), e);
        }
        ui.small("You can also drop a .gpx, .geojson or .kml file on the map. It is shown only, never uploaded.");
    }

    /// The system's file picker, off the UI thread.
    fn pick_custom_file(&mut self, ctx: &egui::Context) {
        self.custom.picking = true;
        // Tagged with the number now: a load or Remove after this wins.
        let (tx, ctx, gen) = (self.custom.tx.clone(), ctx.clone(), self.custom.gen);
        std::thread::spawn(move || {
            let picked = crate::filedialog::open_file(
                "Open custom map data (GPX, GeoJSON or KML)",
                &[("Map data", &["gpx", "geojson", "json", "kml"])],
            );
            let (source, result) = match picked {
                Some(p) => {
                    let path = p.to_string_lossy().to_string();
                    let result = read_source(&path).and_then(|b| custom_data::parse(&display_name(&path), &b).map_err(|e| format!("{e:#}")));
                    (path, Some(result))
                }
                None => (String::new(), None),
            };
            let _ = tx.send(Loaded { gen, source, picked: true, fit: true, result });
            crate::pacing::wake(&ctx);
        });
    }

    pub(super) fn draw_custom(&self, painter: &egui::Painter, rect: Rect) {
        let Some(d) = self.custom.data.as_ref().filter(|_| self.custom.show) else { return };
        let (lo, hi) = (self.cam.to_world(rect.left_bottom(), rect), self.cam.to_world(rect.right_top(), rect));
        let pad = 20.0 / self.cam.scale();
        let visible = |b: &[f64; 4]| b[2] >= lo[0] - pad && b[0] <= hi[0] + pad && b[3] >= lo[1] - pad && b[1] <= hi[1] + pad;
        // Screen points, skipping those under half a point from the last.
        let screen = |pts: &[[f64; 2]]| -> Vec<Pos2> {
            let mut out: Vec<Pos2> = Vec::with_capacity(pts.len().min(4096));
            for p in pts {
                let q = self.cam.to_screen(*p, rect);
                if out.last().is_none_or(|l| l.distance_sq(q) > 0.25) {
                    out.push(q);
                }
            }
            if let (Some(l), Some(p)) = (out.last().copied(), pts.last()) {
                let q = self.cam.to_screen(*p, rect);
                if l != q {
                    out.push(q);
                }
            }
            out
        };
        let halo = Stroke::new(5.0_f32, Color32::from_black_alpha(70));
        let ink = Stroke::new(2.5_f32, INK);
        let sel = self.custom.selected;
        let glow = Stroke::new(10.0_f32, SELECTED);
        for poly in &d.polygons {
            for ring in poly.rings.iter().filter(|r| visible(&r.bounds)) {
                let pts = screen(&ring.pts);
                if sel == Some(poly.feature) {
                    painter.add(egui::Shape::closed_line(pts.clone(), glow));
                }
                // iD's "partial fill": a wide faint band inside the outline.
                painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(10.0_f32, INK.gamma_multiply(0.25))));
                painter.add(egui::Shape::closed_line(pts, ink));
            }
        }
        for line in d.lines.iter().filter(|l| visible(&l.bounds)) {
            let pts = screen(&line.pts);
            painter.add(egui::Shape::line(pts.clone(), if sel == Some(line.feature) { glow } else { halo }));
            painter.add(egui::Shape::line(pts, ink));
        }
        let font = egui::FontId::proportional(12.0);
        if self.cam.zoom >= 12.0 {
            for (i, name) in &d.line_names {
                let Some(line) = d.lines.get(*i).filter(|l| visible(&l.bounds)) else { continue };
                let mid = line.pts[line.pts.len() / 2];
                let q = self.cam.to_screen(mid, rect);
                if rect.contains(q) {
                    map_label(painter, q + vec2(6.0, -14.0), name, &font, 0.0);
                }
            }
        }
        let many = d.points.len() > 2000 && self.cam.zoom < 14.0;
        for p in &d.points {
            let q = self.cam.to_screen(p.at, rect);
            if !rect.expand(10.0).contains(q) {
                continue;
            }
            if sel == Some(p.feature) {
                painter.circle_filled(q, 10.0, SELECTED);
            }
            if many {
                painter.circle_filled(q, 2.5, INK);
                continue;
            }
            painter.circle(q, 5.0, INK, Stroke::new(1.5_f32, Color32::WHITE));
            if let Some(n) = p.name.as_ref().filter(|_| self.cam.zoom >= 12.0) {
                map_label(painter, q + vec2(8.0, -8.0), n, &font, 0.0);
            }
        }
    }

    /// The custom feature under a screen point, if any: points within 8
    /// points first, then the nearest line or area outline within 6.
    pub(super) fn custom_at(&self, p: Pos2, rect: Rect) -> Option<usize> {
        let d = self.custom.data.as_ref().filter(|_| self.custom.show)?;
        let s = self.cam.scale();
        let w = self.cam.to_world(p, rect);
        let point_tol = 8.0 / s;
        let near_point = d
            .points
            .iter()
            .map(|q| (q.feature, ((q.at[0] - w[0]).powi(2) + (q.at[1] - w[1]).powi(2)).sqrt()))
            .filter(|(_, dist)| *dist <= point_tol)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((f, _)) = near_point {
            return Some(f);
        }
        let tol = 6.0 / s;
        let near = |b: &[f64; 4]| w[0] >= b[0] - tol && w[0] <= b[2] + tol && w[1] >= b[1] - tol && w[1] <= b[3] + tol;
        let mut best: Option<(usize, f64)> = None;
        let mut consider = |pts: &[[f64; 2]], closed: bool, f: usize| {
            let close = if closed { pts.first().zip(pts.last()).map(|(a, b)| [*b, *a]) } else { None };
            for seg in pts.windows(2).map(|s| [s[0], s[1]]).chain(close) {
                let dist = seg_dist(w, seg[0], seg[1]);
                if dist <= tol && best.is_none_or(|(_, b)| dist < b) {
                    best = Some((f, dist));
                }
            }
        };
        for l in d.lines.iter().filter(|l| near(&l.bounds)) {
            consider(&l.pts, false, l.feature);
        }
        for poly in &d.polygons {
            for r in poly.rings.iter().filter(|r| near(&r.bounds)) {
                consider(&r.pts, true, poly.feature);
            }
        }
        best.map(|(f, _)| f)
    }

    /// Selects a custom feature (and nothing else), as a click does.
    pub(super) fn custom_select(&mut self, f: usize, at: Pos2) {
        self.deselect();
        self.custom.selected = Some(f);
        self.custom.window_at = at + vec2(16.0, 16.0);
    }

    /// The clicked custom feature's properties, as iD shows them.
    pub(super) fn custom_window(&mut self, ctx: &egui::Context) {
        let (Some(f), Some(d)) = (self.custom.selected, self.custom.data.clone()) else { return };
        let Some(feat) = d.features.get(f) else {
            self.custom.selected = None;
            return;
        };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.custom.selected = None;
            return;
        }
        let mut open = true;
        let mut zoom = false;
        egui::Window::new("Custom data")
            .id(egui::Id::new("custom_data_feature"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(self.custom.window_at)
            .default_width(300.0)
            .show(ctx, |ui| {
                ui.label(RichText::new(feat.name().unwrap_or(&feat.kind)).strong().size(15.0));
                ui.small(format!("{} · {}", feat.kind, d.name));
                ui.add_space(4.0);
                if feat.props.is_empty() {
                    ui.label(RichText::new("No properties").weak());
                } else {
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        egui::Grid::new("custom_props").num_columns(2).striped(true).spacing(vec2(12.0, 4.0)).show(ui, |ui| {
                            for (k, v) in &feat.props {
                                ui.label(RichText::new(k).weak());
                                ui.add(egui::Label::new(v).wrap().selectable(true));
                                ui.end_row();
                            }
                        });
                    });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    zoom = ui.button("Zoom to").clicked();
                    ui.small("Read-only: custom data is never uploaded.");
                });
            });
        if zoom {
            if let Some(b) = d.feature_bounds(f) {
                self.custom_zoom_to(b);
            }
        }
        if !open {
            self.custom.selected = None;
        }
    }
}

/// Distance from `p` to the segment `a`–`b`.
fn seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    ((p[0] - a[0] - t * dx).powi(2) + (p[1] - a[1] - t * dy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_distance() {
        assert_eq!(seg_dist([0.0, 1.0], [-1.0, 0.0], [1.0, 0.0]), 1.0);
        assert_eq!(seg_dist([3.0, 4.0], [0.0, 0.0], [0.0, 0.0]), 5.0);
        assert_eq!(seg_dist([5.0, 0.0], [0.0, 0.0], [2.0, 0.0]), 3.0);
    }

    #[test]
    fn names() {
        assert_eq!(display_name("/Users/me/rides/a.gpx"), "a.gpx");
        assert_eq!(display_name("https://example.com/x/data.geojson?v=2"), "data.geojson");
        assert!(supported(std::path::Path::new("/a/B.GPX")));
        assert!(!supported(std::path::Path::new("/a/b.png")));
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;

    #[test]
    fn a_file_name_keeps_hash_and_question_marks() {
        assert_eq!(display_name("/x/Ride #3.gpx"), "Ride #3.gpx");
        assert_eq!(display_name("C:\\x\\why?.kml"), "why?.kml");
        assert_eq!(display_name("https://a.example/t/ride.gpx?k=1#top"), "ride.gpx");
    }
}
