//! Street-level photo layers (Map data pane), as in iD: Panoramax and
//! Mapillary coverage drawn over the map, and a viewer window for a
//! clicked photo. OSM servers only: on other servers nothing is drawn or
//! fetched, so none of their data or positions goes to these services.
//!
//! Everything is fetched on worker threads; decoded images are kept in
//! memory, a few at a time.

use super::*;
use crate::streetlevel::{self as sl, Coverage, Photo, PhotoInfo, Service};
use egui::{vec2, ColorImage, RichText, TextureHandle, TextureOptions};
use std::io::Read as _;
use std::sync::Mutex;

type TileKey = (Service, u32, u32, u32);
type InfoKey = (Service, String);

/// Coverage tiles kept (a busy Panoramax z15 tile is ~2 MB to fetch).
const MAX_TILES: usize = 48;
/// Decoded photos kept as textures.
const MAX_IMAGES: usize = 10;
/// Photo details kept.
const MAX_INFOS: usize = 400;
/// The widest image kept (Panoramax's SD images are 2048 px wide).
const MAX_IMAGE_WIDTH: u32 = 1600;
/// The longest photo side Brisk decodes before shrinking it.
const MAX_DECODE_SIDE: u32 = 16384;
/// Downloads bigger than this are refused.
const MAX_BYTES: u64 = 24 * 1024 * 1024;
/// Most tiles asked for at once for one view.
const MAX_VIEW_TILES: usize = 64;
const RETRY: std::time::Duration = std::time::Duration::from_secs(30);

fn colour(s: Service) -> Color32 {
    match s {
        Service::Panoramax => Color32::from_rgb(0x2e, 0xa0, 0x43),
        // iD's Mapillary green.
        Service::Mapillary => Color32::from_rgb(0x05, 0xcb, 0x63),
    }
}
const CONE: Color32 = Color32::from_rgba_premultiplied(0x99, 0x66, 0x00, 0x88);
const CONE_EDGE: Color32 = Color32::from_rgb(0xff, 0xaa, 0x00);

enum Job {
    Tile(TileKey, String),
    Info(InfoKey, String, Option<String>),
    Image(String),
}

enum Reply {
    Tile(TileKey, Result<Arc<Coverage>, String>),
    /// Not fetched: no longer in view.
    Skipped(TileKey),
    Info(InfoKey, Result<PhotoInfo, String>),
    Image(String, Result<ColorImage, String>),
}

struct Worker {
    tx: Sender<Job>,
    rx: Receiver<Reply>,
    wanted: Arc<Mutex<HashSet<TileKey>>>,
}

enum TileSlot {
    Loading,
    Ready(Arc<Coverage>, u64),
    Failed(Instant),
}

enum Slot<T> {
    Loading,
    Ready(T, u64),
    Failed(String),
}

/// The photo shown in the viewer.
#[derive(Clone, PartialEq)]
struct Viewing {
    service: Service,
    sequence: String,
    id: String,
    /// Where it is and which way it looks, from the map dot, until its
    /// details arrive.
    at: Option<([f64; 2], Option<f32>)>,
    /// Pan the map to it when its details arrive (prev/next).
    follow: bool,
}

pub(crate) struct Photos {
    pub show: [bool; 2],
    token: Option<String>,
    token_checked: Option<Instant>,
    worker: Option<Worker>,
    tiles: HashMap<TileKey, TileSlot>,
    infos: HashMap<InfoKey, Slot<Arc<PhotoInfo>>>,
    images: HashMap<String, Slot<TextureHandle>>,
    viewing: Option<Viewing>,
    window_at: Pos2,
    frame: u64,
}

impl Default for Photos {
    fn default() -> Self {
        Self {
            show: [false; 2],
            token: None,
            token_checked: None,
            worker: None,
            tiles: HashMap::new(),
            infos: HashMap::new(),
            images: HashMap::new(),
            viewing: None,
            window_at: pos2(80.0, 80.0),
            frame: 0,
        }
    }
}

fn idx(s: Service) -> usize {
    match s {
        Service::Panoramax => 0,
        Service::Mapillary => 1,
    }
}

/// A GET with Brisk's generic User-Agent. Errors never include the URL,
/// which can hold the Mapillary token.
fn get(agent: &ureq::Agent, url: &str, token: Option<&str>) -> Result<Vec<u8>, String> {
    let mut req = agent.get(url);
    if let Some(t) = token {
        if !crate::http::may_send_credentials(url) {
            return Err("this photo server isn't on https".into());
        }
        req = req.set("Authorization", &format!("OAuth {t}"));
    }
    let r = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("the server answered {code}")),
        Err(_) => return Err("could not connect".into()),
    };
    let mut bytes = Vec::new();
    r.into_reader().take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| "the download was cut short".to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("too large".into());
    }
    Ok(bytes)
}

fn json(bytes: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice(bytes).map_err(|_| "not a valid reply".to_string())
}

fn fetch_info(agent: &ureq::Agent, key: &InfoKey, sequence: &str, token: Option<&str>, seqs: &Mutex<HashMap<String, Vec<String>>>) -> Result<PhotoInfo, String> {
    match key.0 {
        Service::Panoramax => sl::parse_panoramax_item(&json(&get(agent, &sl::panoramax_item_url(sequence, &key.1), None)?)?).map_err(|e| e.to_string()),
        Service::Mapillary => {
            let token = token.ok_or("no Mapillary token")?;
            let v = json(&get(agent, &sl::mapillary_image_url(&key.1), Some(token))?)?;
            let seq = v.get("sequence").and_then(|s| s.as_str()).unwrap_or(sequence).to_string();
            let ids = sequence_ids(seqs, seq, |seq| {
                let v = json(&get(agent, &sl::mapillary_sequence_url(seq), Some(token)).ok()?).ok()?;
                v.get("data")?.is_array().then(|| sl::parse_mapillary_sequence(&v))
            });
            sl::parse_mapillary_image(&v, &ids).map_err(|e| e.to_string())
        }
    }
}

/// The photo ids of a sequence, asked once and then remembered. Without
/// them the photo still shows, just without prev/next; a failed `fetch`
/// isn't remembered, so the sequence's next photo asks again.
fn sequence_ids(seqs: &Mutex<HashMap<String, Vec<String>>>, seq: String, fetch: impl FnOnce(&str) -> Option<Vec<String>>) -> Vec<String> {
    if let Some(ids) = seqs.lock().unwrap().get(&seq) {
        return ids.clone();
    }
    if seq.is_empty() {
        return Vec::new();
    }
    let Some(ids) = fetch(&seq) else { return Vec::new() };
    let mut s = seqs.lock().unwrap();
    if s.len() > 200 {
        s.clear();
    }
    s.insert(seq, ids.clone());
    ids
}

fn decode_image(bytes: &[u8]) -> Result<ColorImage, String> {
    // Photos (panoramas too) may be bigger than a texture; they are
    // shrunk to fit MAX_IMAGE_WIDTH wide and a texture's side tall.
    let mut img = crate::http::decode_image(bytes, MAX_DECODE_SIDE).map_err(|_| "not an image Brisk can read".to_string())?;
    if img.width() > MAX_IMAGE_WIDTH || img.height() > crate::http::MAX_IMAGE_SIDE {
        img = img.thumbnail(MAX_IMAGE_WIDTH, crate::http::MAX_IMAGE_SIDE);
    }
    let rgba = img.to_rgba8();
    Ok(ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

impl Worker {
    fn start(ctx: &egui::Context) -> Self {
        let (tx, job_rx) = channel::<Job>();
        let (reply_tx, rx) = channel();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let wanted: Arc<Mutex<HashSet<TileKey>>> = Arc::default();
        let seqs: Arc<Mutex<HashMap<String, Vec<String>>>> = Arc::default();
        for _ in 0..4 {
            let (job_rx, reply_tx, ctx, wanted, seqs) = (job_rx.clone(), reply_tx.clone(), ctx.clone(), wanted.clone(), seqs.clone());
            std::thread::spawn(move || {
                let agent = crate::http::agent(std::time::Duration::from_secs(30));
                loop {
                    let job = job_rx.lock().unwrap().recv();
                    let reply = match job {
                        Err(_) => return,
                        Ok(Job::Tile(key, _)) if !wanted.lock().unwrap().contains(&key) => Reply::Skipped(key),
                        Ok(Job::Tile(key, url)) => {
                            let (s, z, x, y) = key;
                            Reply::Tile(key, get(&agent, &url, None).and_then(|b| sl::parse_tile(s, z, x, y, &b).map(Arc::new).map_err(|e| e.to_string())))
                        }
                        Ok(Job::Info(key, sequence, token)) => {
                            let r = fetch_info(&agent, &key, &sequence, token.as_deref(), &seqs);
                            Reply::Info(key, r)
                        }
                        Ok(Job::Image(url)) => {
                            let r = get(&agent, &url, None).and_then(|b| decode_image(&b));
                            Reply::Image(url, r)
                        }
                    };
                    if reply_tx.send(reply).is_err() {
                        return;
                    }
                    crate::pacing::wake(&ctx);
                }
            });
        }
        Self { tx, rx, wanted }
    }
}

impl Photos {
    /// Requests still running (for --shot to wait on).
    pub fn loading(&self) -> usize {
        self.tiles.values().filter(|s| matches!(s, TileSlot::Loading)).count()
            + self.infos.values().filter(|s| matches!(s, Slot::Loading)).count()
            + self.images.values().filter(|s| matches!(s, Slot::Loading)).count()
    }

    fn shown(&self, s: Service) -> bool {
        self.show[idx(s)] && (s != Service::Mapillary || self.token.is_some())
    }

    /// Reads the Mapillary token, at most every few seconds while missing.
    fn check_token(&mut self) {
        if self.token.is_none() && self.token_checked.is_none_or(|t| t.elapsed().as_secs() >= 5) {
            self.token = sl::mapillary_token();
            self.token_checked = Some(Instant::now());
        }
    }

    fn worker(&mut self, ctx: &egui::Context) -> &Worker {
        self.worker.get_or_insert_with(|| Worker::start(ctx))
    }

    fn request_info(&mut self, ctx: &egui::Context, key: InfoKey, sequence: String) {
        if matches!(self.infos.get(&key), Some(Slot::Loading | Slot::Ready(..))) {
            return;
        }
        self.infos.insert(key.clone(), Slot::Loading);
        let token = if key.0 == Service::Mapillary { self.token.clone() } else { None };
        let _ = self.worker(ctx).tx.send(Job::Info(key, sequence, token));
    }

    fn info(&self, v: &Viewing) -> Option<&Arc<PhotoInfo>> {
        match self.infos.get(&(v.service, v.id.clone())) {
            Some(Slot::Ready(i, _)) => Some(i),
            _ => None,
        }
    }

    fn open(&mut self, ctx: &egui::Context, v: Viewing) {
        self.request_info(ctx, (v.service, v.id.clone()), v.sequence.clone());
        self.viewing = Some(v);
    }

    /// The ready coverage for a tile, or else for one of its parents.
    fn coverage(&self, key: TileKey) -> Option<(TileKey, &Arc<Coverage>)> {
        let (s, z, x, y) = key;
        (0..=3u32).filter(|up| *up <= z).find_map(|up| {
            let k = (s, z - up, x >> up, y >> up);
            match self.tiles.get(&k) {
                Some(TileSlot::Ready(c, _)) => Some((k, c)),
                _ => None,
            }
        })
    }

    /// Drops the least recently used tiles, images and details over the caps.
    fn evict(&mut self, wanted: &HashSet<TileKey>) {
        if self.tiles.len() > MAX_TILES {
            let mut old: Vec<(u64, TileKey)> = self
                .tiles
                .iter()
                .filter(|(k, _)| !wanted.contains(k))
                .filter_map(|(k, s)| match s {
                    TileSlot::Ready(_, used) => Some((*used, *k)),
                    TileSlot::Failed(_) => Some((0, *k)),
                    TileSlot::Loading => None,
                })
                .collect();
            old.sort_unstable_by_key(|(used, _)| *used);
            let extra = self.tiles.len() - MAX_TILES;
            for (_, k) in old.into_iter().take(extra) {
                self.tiles.remove(&k);
            }
        }
        let current = self.viewing.as_ref().and_then(|v| self.info(v)).map(|i| i.image_url.clone());
        evict_slots(&mut self.images, MAX_IMAGES, current.as_ref());
        let current = self.viewing.as_ref().map(|v| (v.service, v.id.clone()));
        evict_slots(&mut self.infos, MAX_INFOS, current.as_ref());
    }
}

/// Removes the least recently used ready (and failed) entries over `cap`.
fn evict_slots<K: Clone + Eq + std::hash::Hash, T>(map: &mut HashMap<K, Slot<T>>, cap: usize, keep: Option<&K>) {
    if map.len() <= cap {
        return;
    }
    let mut old: Vec<(u64, K)> = map
        .iter()
        .filter(|(k, _)| Some(*k) != keep)
        .filter_map(|(k, s)| match s {
            Slot::Ready(_, used) => Some((*used, k.clone())),
            Slot::Failed(_) => Some((0, k.clone())),
            Slot::Loading => None,
        })
        .collect();
    old.sort_unstable_by_key(|(used, _)| *used);
    let extra = map.len() - cap;
    for (_, k) in old.into_iter().take(extra) {
        map.remove(&k);
    }
}

/// A filled view cone: `half` degrees either side of `heading`.
fn cone(at: Pos2, heading: f32, half: f32, r: f32) -> Vec<Pos2> {
    let mut pts = vec![at];
    let steps = 8;
    for i in 0..=steps {
        let a = (heading - half + 2.0 * half * i as f32 / steps as f32).to_radians();
        pts.push(at + vec2(a.sin(), -a.cos()) * r);
    }
    pts
}

impl App {
    /// Photos only for OSM servers: never with a plugin's server.
    fn photos_allowed(&self) -> bool {
        self.server_info().supports(Feature::OsmServices)
    }

    /// The photo layers shown, for the changeset's `imagery_used`.
    pub(super) fn photos_imagery_used(&self) -> Vec<&'static str> {
        if !self.photos_allowed() {
            return Vec::new();
        }
        Service::ALL.into_iter().filter(|s| self.photos.shown(*s)).map(Service::imagery_used).collect()
    }

    /// The coverage tiles the view needs, per shown service.
    fn photo_view_tiles(&self, rect: Rect) -> Vec<TileKey> {
        if self.cam.zoom < sl::MIN_ZOOM || !self.photos_allowed() {
            return Vec::new();
        }
        let (lo, hi) = (self.cam.to_world(rect.left_bottom(), rect), self.cam.to_world(rect.right_top(), rect));
        let mut out = Vec::new();
        for s in Service::ALL.into_iter().filter(|s| self.photos.shown(*s)) {
            let z = s.tile_zoom(self.cam.zoom);
            out.extend(sl::tiles_in(z, lo, hi).into_iter().take(MAX_VIEW_TILES).map(|(x, y)| (s, z, x, y)));
        }
        out
    }

    /// Takes finished downloads and asks for the tiles in view.
    pub(super) fn photos_frame(&mut self, ctx: &egui::Context, rect: Rect) {
        if !self.photos_allowed() {
            // Switched to a non-OSM server: forget the photo shown, fetch nothing.
            self.photos.viewing = None;
            if let Some(w) = &self.photos.worker {
                w.wanted.lock().unwrap().clear();
            }
            return;
        }
        self.photos.frame += 1;
        let frame = self.photos.frame;
        let mut arrived = Vec::new();
        if let Some(w) = &self.photos.worker {
            arrived.extend(w.rx.try_iter());
        }
        for r in arrived {
            match r {
                Reply::Skipped(k) => {
                    self.photos.tiles.remove(&k);
                }
                Reply::Tile(k, Ok(c)) => {
                    self.photos.tiles.insert(k, TileSlot::Ready(c, frame));
                }
                Reply::Tile(k, Err(_)) => {
                    self.photos.tiles.insert(k, TileSlot::Failed(Instant::now()));
                }
                Reply::Info(k, Ok(info)) => {
                    self.photos.infos.insert(k, Slot::Ready(Arc::new(info), frame));
                }
                Reply::Info(k, Err(e)) => {
                    self.photos.infos.insert(k, Slot::Failed(e));
                }
                Reply::Image(url, Ok(img)) => {
                    let tex = ctx.load_texture(format!("photo {url}"), img, TextureOptions::LINEAR);
                    self.photos.images.insert(url, Slot::Ready(tex, frame));
                }
                Reply::Image(url, Err(e)) => {
                    self.photos.images.insert(url, Slot::Failed(e));
                }
            }
        }
        // Keep the photo shown on screen once its details are here, whether
        // they just arrived or were already cached (Previous back along a
        // sequence).
        let at = self.photos.viewing.as_ref().filter(|v| v.follow).and_then(|v| self.photos.info(v)).map(|i| i.at);
        if let (Some(at), Some(v)) = (at, self.photos.viewing.as_mut()) {
            v.follow = false;
            if !rect.shrink(60.0).contains(self.cam.to_screen(at, rect)) {
                self.cam.center = at;
            }
        }
        if self.photos.show[1] {
            self.photos.check_token();
        }
        let view = self.photo_view_tiles(rect);
        let wanted: HashSet<TileKey> = view.iter().copied().collect();
        if !wanted.is_empty() || self.photos.worker.is_some() {
            // Set before sending, so a worker never skips a tile of this view.
            *self.photos.worker(ctx).wanted.lock().unwrap() = wanted.clone();
        }
        let token = self.photos.token.clone();
        for key in view {
            let (s, z, x, y) = key;
            match self.photos.tiles.get_mut(&key) {
                Some(TileSlot::Ready(_, used)) => *used = frame,
                Some(TileSlot::Loading) => {}
                Some(TileSlot::Failed(at)) if at.elapsed() < RETRY => {
                    // Wake for the retry even if nothing else moves.
                    ctx.request_repaint_after(RETRY.saturating_sub(at.elapsed()));
                }
                _ => {
                    let Some(url) = s.tile_url(z, x, y, token.as_deref()) else { continue };
                    self.photos.tiles.insert(key, TileSlot::Loading);
                    let _ = self.photos.worker(ctx).tx.send(Job::Tile(key, url));
                }
            }
        }
        // The shown photo's image.
        let url = self.photos.viewing.as_ref().and_then(|v| self.photos.info(v)).map(|i| i.image_url.clone());
        if let Some(url) = url {
            match self.photos.images.get_mut(&url) {
                Some(Slot::Ready(_, used)) => *used = frame,
                Some(_) => {}
                None => {
                    self.photos.images.insert(url.clone(), Slot::Loading);
                    let _ = self.photos.worker(ctx).tx.send(Job::Image(url));
                }
            }
        }
        if let Some(v) = &self.photos.viewing {
            if let Some(Slot::Ready(_, used)) = self.photos.infos.get_mut(&(v.service, v.id.clone())) {
                *used = frame;
            }
        }
        self.photos.evict(&wanted);
    }

    /// Sequence lines from zoom 10, photo dots from 16.
    pub(super) fn draw_photos(&self, painter: &egui::Painter, rect: Rect) {
        if !self.photos_allowed() {
            return;
        }
        let (lo, hi) = (self.cam.to_world(rect.left_bottom(), rect), self.cam.to_world(rect.right_top(), rect));
        let pad = 10.0 / self.cam.scale();
        let in_view = |p: [f64; 2]| p[0] >= lo[0] - pad && p[0] <= hi[0] + pad && p[1] >= lo[1] - pad && p[1] <= hi[1] + pad;
        let dots = self.cam.zoom >= sl::DOTS_ZOOM;
        let mut drawn = HashSet::new();
        for key in self.photo_view_tiles(rect) {
            let Some((k, c)) = self.photos.coverage(key) else { continue };
            if !drawn.insert(k) {
                continue;
            }
            let col = colour(k.0);
            let line = Stroke::new(if dots { 3.0_f32 } else { 2.0_f32 }, col.gamma_multiply(0.6));
            for l in &c.lines {
                let b = l.bounds;
                if b[2] < lo[0] - pad || b[0] > hi[0] + pad || b[3] < lo[1] - pad || b[1] > hi[1] + pad {
                    continue;
                }
                let mut pts: Vec<Pos2> = Vec::with_capacity(l.pts.len());
                for p in &l.pts {
                    let q = self.cam.to_screen(*p, rect);
                    if pts.last().is_none_or(|l: &Pos2| l.distance_sq(q) > 1.0) {
                        pts.push(q);
                    }
                }
                if pts.len() >= 2 {
                    painter.add(egui::Shape::line(pts, line));
                }
            }
            if !dots {
                continue;
            }
            let ring = Stroke::new(1.0_f32, Color32::from_black_alpha(160));
            let wedge = col.gamma_multiply(0.45);
            for p in c.photos.iter().filter(|p| in_view(p.at)) {
                let q = self.cam.to_screen(p.at, rect);
                if self.cam.zoom >= 18.0 {
                    if p.pano {
                        painter.circle_stroke(q, 9.0, Stroke::new(1.5_f32, wedge));
                    } else if let Some(h) = p.heading {
                        painter.add(egui::Shape::convex_polygon(cone(q, h, 30.0, 14.0), wedge, Stroke::NONE));
                    }
                }
                painter.circle(q, 4.0, col, ring);
            }
        }
    }

    /// The shown photo, over the pins: a view cone (a ring as well for a
    /// 360° photo).
    pub(super) fn draw_photo_viewing(&self, painter: &egui::Painter, rect: Rect) {
        if !self.photos_allowed() {
            return;
        }
        let Some(v) = &self.photos.viewing else { return };
        let (at, heading, pano) = match self.photos.info(v) {
            Some(i) => (i.at, i.heading, i.pano),
            None => match v.at {
                Some((at, h)) => (at, h, false),
                None => return,
            },
        };
        let q = self.cam.to_screen(at, rect);
        if pano {
            painter.circle(q, 30.0, CONE.gamma_multiply(0.4), Stroke::new(1.0_f32, CONE_EDGE));
        }
        if let Some(h) = heading {
            painter.add(egui::Shape::convex_polygon(cone(q, h, 35.0, 50.0), CONE, Stroke::new(1.5_f32, CONE_EDGE)));
        }
        painter.circle(q, 6.0, colour(v.service), Stroke::new(2.0_f32, Color32::WHITE));
    }

    /// The photo dot under `p`, if dots are shown.
    fn photo_at(&self, p: Pos2, rect: Rect) -> Option<(Service, Photo)> {
        if self.cam.zoom < sl::DOTS_ZOOM {
            return None;
        }
        let w = self.cam.to_world(p, rect);
        let tol = 8.0 / self.cam.scale();
        let mut best: Option<(f64, Service, &Photo)> = None;
        for key in self.photo_view_tiles(rect) {
            let Some((k, c)) = self.photos.coverage(key) else { continue };
            for ph in &c.photos {
                let d = (ph.at[0] - w[0]).hypot(ph.at[1] - w[1]);
                if d <= tol && best.is_none_or(|b| d < b.0) {
                    best = Some((d, k.0, ph));
                }
            }
        }
        best.map(|(_, s, ph)| (s, ph.clone()))
    }

    /// A map click on a photo dot opens it in the viewer.
    pub(super) fn photo_click(&mut self, ctx: &egui::Context, p: Option<Pos2>, rect: Rect) -> bool {
        let Some((s, ph)) = p.and_then(|p| self.photo_at(p, rect)) else { return false };
        if self.photos.viewing.is_none() {
            self.photos.window_at = p.unwrap_or(self.photos.window_at) + vec2(80.0, -140.0);
        }
        self.photos.open(ctx, Viewing { service: s, sequence: ph.sequence.to_string(), id: ph.id.to_string(), at: Some((ph.at, ph.heading)), follow: false });
        true
    }

    /// The photo viewer window.
    pub(super) fn photos_window(&mut self, ctx: &egui::Context) {
        let Some(v) = self.photos.viewing.clone() else { return };
        let info = self.photos.info(&v).cloned();
        let mut open = true;
        let mut go: Option<String> = None;
        let mut retry = false;
        let mut retry_image = false;
        egui::Window::new(format!("{} photo", v.service.name()))
            .id(egui::Id::new("street_level_photo"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_pos(self.photos.window_at)
            .default_width(440.0)
            .show(ctx, |ui| {
                let width = ui.available_width().max(240.0);
                match self.photos.infos.get(&(v.service, v.id.clone())) {
                    Some(Slot::Failed(e)) => {
                        ui.colored_label(Color32::from_rgb(220, 80, 60), format!("Could not load this photo: {e}"));
                        retry = ui.button("Retry").clicked();
                    }
                    Some(Slot::Ready(..)) => {}
                    _ => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Loading…");
                        });
                    }
                }
                let Some(info) = &info else { return };
                match self.photos.images.get(&info.image_url) {
                    Some(Slot::Ready(tex, _)) => {
                        let [w, h] = tex.size();
                        let size = vec2(width, width * h as f32 / w.max(1) as f32);
                        ui.add(egui::Image::new((tex.id(), size)));
                    }
                    Some(Slot::Failed(e)) => {
                        ui.colored_label(Color32::from_rgb(220, 80, 60), format!("Could not load the image: {e}"));
                        retry_image = ui.button("Retry").clicked();
                    }
                    _ => {
                        let (r, _) = ui.allocate_exact_size(vec2(width, width * 0.5), Sense::hover());
                        ui.painter().rect_filled(r, 4.0, Color32::from_gray(40));
                        ui.put(r, egui::Spinner::new());
                    }
                }
                if info.pano {
                    ui.small("360° panorama, shown flat (equirectangular).");
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(info.prev.is_some(), egui::Button::new("◀ Previous")).clicked() {
                        go.clone_from(&info.prev);
                    }
                    if ui.add_enabled(info.next.is_some(), egui::Button::new("Next ▶")).clicked() {
                        go.clone_from(&info.next);
                    }
                });
                let mut line = info.date.clone();
                if !info.author.is_empty() {
                    if !line.is_empty() {
                        line.push_str(" · ");
                    }
                    line.push_str(&info.author);
                }
                if !line.is_empty() {
                    ui.label(line);
                }
                ui.hyperlink_to(format!("Open on {} ↗", v.service.name()), info.web_url());
            });
        if let Some(i) = info.as_ref().filter(|_| retry_image) {
            self.photos.images.remove(&i.image_url);
        }
        if retry {
            self.photos.infos.remove(&(v.service, v.id.clone()));
            self.photos.open(ctx, v.clone());
        }
        if let Some(id) = go {
            let sequence = info.map_or(v.sequence.clone(), |i| if i.sequence.is_empty() { v.sequence.clone() } else { i.sequence.clone() });
            self.photos.open(ctx, Viewing { service: v.service, sequence, id, at: None, follow: true });
        }
        if !open {
            self.photos.viewing = None;
        }
    }

    /// The "Street-level photos" section of the Map data pane.
    pub(super) fn photos_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Street-level photos").strong());
        if !self.photos_allowed() {
            ui.small("Only with OpenStreetMap servers. Other servers' data is never sent to these services.");
            return;
        }
        self.photos.check_token();
        ui.checkbox(&mut self.photos.show[0], "Panoramax").on_hover_text("Open street-level photos from panoramax.xyz");
        let has_token = self.photos.token.is_some();
        // Without a token the box shows unticked, whatever was saved.
        let mut off = false;
        let mly = if has_token { &mut self.photos.show[1] } else { &mut off };
        ui.add_enabled(has_token, egui::Checkbox::new(mly, "Mapillary"))
            .on_hover_text("Street-level photos from mapillary.com")
            .on_disabled_hover_text("Needs your own Mapillary client token");
        if !has_token {
            ui.small(format!("For Mapillary, put your own client token in {}.", crate::config_file_text("mapillary_token")));
        }
        if Service::ALL.into_iter().any(|s| self.photos.shown(s)) {
            if self.cam.zoom < sl::MIN_ZOOM {
                ui.small("Zoom in to 10 or more to see where there are photos.");
            } else if self.cam.zoom < sl::DOTS_ZOOM {
                ui.small("Zoom in to 16 or more to see the photos, then click one.");
            }
            let failed = self.photos.tiles.values().any(|t| matches!(t, TileSlot::Failed(_)));
            if failed {
                ui.small(RichText::new("Some coverage could not be loaded.").color(Color32::from_rgb(220, 80, 60)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cone_points_the_right_way() {
        let c = cone(pos2(0.0, 0.0), 90.0, 30.0, 10.0);
        assert_eq!(c[0], pos2(0.0, 0.0));
        // Due east: the middle of the arc is to the right.
        let mid = c[5];
        assert!((mid.x - 10.0).abs() < 0.01 && mid.y.abs() < 0.01, "{mid:?}");
    }

    #[test]
    fn eviction_keeps_the_newest_and_the_current() {
        let mut m: HashMap<u32, Slot<()>> = HashMap::new();
        for i in 0..6 {
            m.insert(i, Slot::Ready((), i as u64 + 10));
        }
        m.insert(99, Slot::Loading);
        evict_slots(&mut m, 4, Some(&0));
        // 0 is kept as current, 99 as still loading; the oldest others go.
        let mut keys: Vec<_> = m.keys().copied().collect();
        keys.sort();
        assert_eq!(keys, vec![0, 4, 5, 99]);
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;

    #[test]
    fn a_failed_sequence_list_is_asked_for_again() {
        let seqs = Mutex::default();
        assert!(sequence_ids(&seqs, "s".into(), |_| None).is_empty());
        let ids = vec!["1".to_string(), "2".to_string()];
        assert_eq!(sequence_ids(&seqs, "s".into(), |_| Some(ids.clone())), ids);
        assert_eq!(sequence_ids(&seqs, "s".into(), |_| panic!("remembered")), ids);
    }
}
