//! Background imagery: slippy tiles fetched on worker threads.

use crate::geo::{tile_bounds, Camera};
use eframe::egui::{self, pos2, Color32, ColorImage, Rect, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Source {
    pub name: String,
    /// iD-style template: {z} {x} {y}, {u} (Bing quadkey), {-y} (TMS) and
    /// {switch:a,b,c} (a pool of servers, picked per tile).
    pub url: String,
    #[serde(default = "default_max_zoom")]
    pub max_zoom: u32,
    /// Extra request headers, e.g. a session cookie for a login-only
    /// server. Set these yourself in imagery.json; they never leave it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Signs requests (set by a plugin for sources it supplies).
    #[serde(skip)]
    pub auth: Option<Arc<dyn ImageryAuth>>,
}

/// Signs tile requests for a source that needs a login. Called on the worker
/// thread, so it may block (getting a cookie may run a helper program).
pub trait ImageryAuth: Send + Sync + std::fmt::Debug {
    /// The headers to add to a request for `url`.
    fn headers(&self, url: &str) -> anyhow::Result<Vec<(String, String)>>;
}

fn default_max_zoom() -> u32 {
    19
}

/// Built-in imagery, then any extra sources from
/// ~/.config/brisk/imagery.json (a JSON list of {name, url, max_zoom}).
pub fn sources() -> Vec<Source> {
    sources_with_custom().0
}

/// The same list, and where the imagery.json sources sit in it.
fn sources_with_custom() -> (Vec<Source>, std::ops::Range<usize>) {
    let s = |name: &str, url: &str, max_zoom: u32| Source { name: name.into(), url: url.into(), max_zoom, headers: Vec::new(), auth: None };
    let mut v = vec![
        // The same fallback template iD uses for Bing (no key needed).
        s("Bing Maps Aerial", "https://ecn.t{switch:0,1,2,3}.tiles.virtualearth.net/tiles/a{u}.jpeg?g=1&pr=odbl&n=z", 20),
        s("Esri World Imagery", "https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{z}/{y}/{x}", 19),
        s("OpenStreetMap Carto", "https://tile.openstreetmap.org/{z}/{x}/{y}.png", 19),
    ];
    let start = v.len();
    if let Some(path) = crate::config_file("imagery.json") {
        match crate::custom_imagery::load(&path) {
            Ok(extra) => v.extend(extra),
            Err(e) => eprintln!("{e}"),
        }
    }
    let end = v.len();
    v.push(s("None", "", 0));
    (v, start..end)
}

/// Fills a tile URL template. WMS-style templates can use
/// {bbox-epsg-3857} (the tile's Web Mercator box), {width} and {height}.
pub fn tile_url(template: &str, z: u32, x: u32, y: u32) -> String {
    let mut url = template.to_string();
    if url.contains("{bbox-epsg-3857}") {
        let b = tile_bounds(z, x, y);
        url = url.replace("{bbox-epsg-3857}", &format!("{:.2},{:.2},{:.2},{:.2}", b[0], b[1], b[2], b[3]));
    }
    let mut url = url
        .replace("{width}", "512")
        .replace("{height}", "512")
        .replace("{z}", &z.to_string())
        .replace("{zoom}", &z.to_string())
        .replace("{x}", &x.to_string())
        .replace("{-y}", &((1u32 << z) - 1 - y).to_string())
        .replace("{y}", &y.to_string());
    if url.contains("{u}") {
        let mut q = String::with_capacity(z as usize);
        for i in (1..=z).rev() {
            let mask = 1 << (i - 1);
            q.push(char::from(b'0' + ((x & mask != 0) as u8) + 2 * ((y & mask != 0) as u8)));
        }
        url = url.replace("{u}", &q);
    }
    if let Some(a) = url.find("{switch:") {
        if let Some(len) = url[a..].find('}') {
            let opts: Vec<&str> = url[a + 8..a + len].split(',').collect();
            let pick = opts[((x + y) as usize) % opts.len()].to_string();
            url.replace_range(a..a + len + 1, &pick);
        }
    }
    url
}

/// The tile zoom for a camera zoom: never below 1 or past the source's
/// maximum, even for a source set up with `max_zoom` 0 (clamp would panic).
fn tile_zoom(cam_zoom: f64, max_zoom: u32) -> u32 {
    let z = if cam_zoom.is_finite() { cam_zoom.round().max(0.0) as u32 } else { 1 };
    z.min(max_zoom.min(24)).max(1)
}

type Key = (usize, u32, u32, u32); // source id, z, x, y

/// How many levels up a coarser tile may stand in for a missing one.
const FALLBACK_LEVELS: u32 = 4;

/// For a tile that failed with no parent to show: the nearest parent to ask
/// for, if none is already on its way and one is left that hasn't recently
/// failed itself.
fn parent_to_fetch(cache: &HashMap<Key, Slot>, source: usize, z: u32, x: u32, y: u32) -> Option<Key> {
    for up in 1..=FALLBACK_LEVELS.min(z) {
        let key = (source, z - up, x >> up, y >> up);
        match cache.get(&key) {
            Some(Slot::Loading) | Some(Slot::Ready(..)) => return None,
            Some(Slot::Failed(at)) if at.elapsed() < RETRY => continue,
            _ => return Some(key),
        }
    }
    None
}
type Job = (Key, String, Vec<(String, String)>, Option<Arc<dyn ImageryAuth>>);

enum Slot {
    Loading,
    Ready(TextureHandle, u64),
    /// Download failed at this time; retried after `RETRY`.
    Failed(std::time::Instant),
}

const RETRY: std::time::Duration = std::time::Duration::from_secs(8);

/// Worker reply: skipped (no longer in view), failed, or the image.
enum Reply {
    Skipped,
    Failed,
    Image(ColorImage),
}

/// How much of a failed tile's wait is left, having waited `elapsed`.
fn retry_left(elapsed: std::time::Duration) -> std::time::Duration {
    RETRY.saturating_sub(elapsed)
}

pub struct Tiles {
    pub sources: Vec<Source>,
    pub source: usize,
    /// A number for each source that stays with it when others are added or
    /// removed (the cache and the workers go by it, not by position).
    ids: Vec<usize>,
    next_id: usize,
    /// Where the sources from imagery.json sit in `sources`: the ones the
    /// user can edit and delete. Empty for a plugin's own list.
    pub custom: std::ops::Range<usize>,
    /// Where imagery.json is, when the user may add to it here.
    custom_path: Option<std::path::PathBuf>,
    cache: HashMap<Key, Slot>,
    req_tx: Sender<Job>,
    res_rx: Receiver<(Key, Reply)>,
    wanted: Arc<Mutex<HashSet<Key>>>,
    frame: u64,
    pub opacity: f32,
    /// Imagery offsets by source name, in metres east and north.
    pub offsets: crate::imagery_offset::Offsets,
}

impl Tiles {
    pub fn new(ctx: &egui::Context) -> Self {
        let (list, custom) = sources_with_custom();
        let mut t = Self::with_sources(ctx, list);
        t.custom = custom;
        t.custom_path = crate::config_file("imagery.json");
        t
    }

    /// Whether the user can add imagery of their own to this list.
    pub fn can_add_custom(&self) -> bool {
        self.custom_path.is_some()
    }

    /// A tile layer over these sources (also used for overlays).
    pub fn with_sources(ctx: &egui::Context, sources: Vec<Source>) -> Self {
        let (req_tx, req_rx) = channel::<Job>();
        let (res_tx, res_rx) = channel();
        let req_rx = Arc::new(Mutex::new(req_rx));
        let wanted: Arc<Mutex<HashSet<Key>>> = Arc::default();
        for _ in 0..6 {
            let rx = req_rx.clone();
            let tx = res_tx.clone();
            let ctx = ctx.clone();
            let wanted = wanted.clone();
            std::thread::spawn(move || {
                let agent = crate::http::agent(std::time::Duration::from_secs(20));
                loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok((key, url, headers, auth)) = job else { return };
                    if !wanted.lock().unwrap().contains(&key) {
                        let _ = tx.send((key, Reply::Skipped));
                        // Wake the UI, so a tile skipped by mistake is asked for again.
                        crate::pacing::wake(&ctx);
                        continue;
                    }
                    let mut req = agent.get(&url);
                    for (k, v) in &headers {
                        req = req.set(k, v);
                    }
                    if let Some(auth) = &auth {
                        if !crate::http::may_send_credentials(&url) {
                            let _ = tx.send((key, Reply::Failed));
                            crate::pacing::wake(&ctx);
                            continue;
                        }
                        match auth.headers(&url) {
                            Ok(hs) => {
                                for (k, v) in &hs {
                                    req = req.set(k, v);
                                }
                            }
                            Err(_) => {
                                let _ = tx.send((key, Reply::Failed));
                                crate::pacing::wake(&ctx);
                                continue;
                            }
                        }
                    }
                    let img = req.call().ok().and_then(|r| {
                        let bytes = crate::http::read_capped(r, crate::http::MAX_TILE_BYTES).ok()?;
                        let rgba = crate::http::decode_image(&bytes, crate::http::MAX_IMAGE_SIDE).ok()?.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
                    });
                    let _ = tx.send((key, img.map_or(Reply::Failed, Reply::Image)));
                    crate::pacing::wake(&ctx);
                }
            });
        }
        let ids = (0..sources.len()).collect();
        let next_id = sources.len();
        Self { sources, source: 0, ids, next_id, custom: 0..0, custom_path: None, cache: HashMap::new(), req_tx, res_rx, wanted, frame: 0, opacity: 1.0, offsets: Default::default() }
    }

    /// The user's own sources (the ones in imagery.json).
    pub fn custom_sources(&self) -> &[Source] {
        &self.sources[self.custom.clone()]
    }

    /// Writes `list` as the user's sources; the lists change only if that
    /// worked. Refused if imagery.json changed since it was read.
    fn save_custom(&self, list: &[Source]) -> Result<(), String> {
        match &self.custom_path {
            Some(p) => crate::custom_imagery::save(p, self.custom_sources(), list),
            None => Err("Imagery can't be added here.".into()),
        }
    }

    /// Adds a source of the user's own, saves it and switches to it.
    pub fn add_custom(&mut self, src: Source) -> Result<(), String> {
        let mut list = self.custom_sources().to_vec();
        list.push(src.clone());
        self.save_custom(&list)?;
        let at = self.custom.end;
        self.sources.insert(at, src);
        self.ids.insert(at, self.next_id);
        self.next_id += 1;
        self.custom.end += 1;
        self.source = at;
        Ok(())
    }

    /// Replaces the user's source at `i` (an index into `sources`), keeping
    /// its place and its headers. Its imagery offset follows a new name.
    pub fn update_custom(&mut self, i: usize, mut src: Source) -> Result<(), String> {
        if !self.custom.contains(&i) {
            return Err("That imagery can't be changed.".into());
        }
        src.headers = self.sources[i].headers.clone();
        let mut list = self.custom_sources().to_vec();
        list[i - self.custom.start] = src.clone();
        self.save_custom(&list)?;
        let old = std::mem::replace(&mut self.sources[i], src);
        let new = &self.sources[i];
        // Different tiles: a new number, so the old ones aren't shown.
        if old.url != new.url || old.headers != new.headers {
            self.ids[i] = self.next_id;
            self.next_id += 1;
        }
        if old.name != new.name {
            if let Some(m) = self.offsets.remove(&old.name) {
                self.offsets.entry(new.name.clone()).or_insert(m);
            }
        }
        Ok(())
    }

    /// Deletes the user's source at `i` and its imagery offset. If it was
    /// the one in use, the first source (the default) takes over.
    pub fn remove_custom(&mut self, i: usize) -> Result<(), String> {
        if !self.custom.contains(&i) {
            return Err("That imagery can't be removed.".into());
        }
        let mut list = self.custom_sources().to_vec();
        list.remove(i - self.custom.start);
        self.save_custom(&list)?;
        let gone = self.sources.remove(i);
        self.ids.remove(i);
        self.custom.end -= 1;
        self.offsets.remove(&gone.name);
        self.source = match self.source {
            s if s == i => 0,
            s if s > i => s - 1,
            s => s,
        };
        Ok(())
    }

    /// The id the cache and workers know the current source by.
    fn source_id(&self) -> usize {
        self.ids[self.source]
    }

    /// The current source's offset, in metres east and north.
    pub fn offset(&self) -> [f64; 2] {
        self.sources.get(self.source).and_then(|s| self.offsets.get(&s.name)).copied().unwrap_or([0.0, 0.0])
    }

    /// Sets the current source's offset (zero forgets it).
    pub fn set_offset(&mut self, m: [f64; 2]) {
        let Some(name) = self.sources.get(self.source).map(|s| s.name.clone()) else { return };
        if crate::imagery_offset::is_set(m) {
            self.offsets.insert(name, m);
        } else {
            self.offsets.remove(&name);
        }
    }

    /// Imagery tiles still being fetched.
    pub fn loading(&self) -> usize {
        self.cache.values().filter(|s| matches!(s, Slot::Loading)).count()
    }

    /// Draws imagery for the view (falls back to a parent tile while loading).
    pub fn draw(&mut self, ctx: &egui::Context, painter: &egui::Painter, cam: &Camera, rect: Rect) {
        self.frame += 1;
        while let Ok((key, img)) = self.res_rx.try_recv() {
            let slot = match img {
                Reply::Image(img) => Slot::Ready(
                    ctx.load_texture(format!("tile{key:?}"), img, TextureOptions::LINEAR),
                    self.frame,
                ),
                Reply::Failed => Slot::Failed(std::time::Instant::now()),
                // Skipped tiles are simply forgotten, so they are asked for again
                // if they come back into view.
                Reply::Skipped => {
                    self.cache.remove(&key);
                    continue;
                }
            };
            self.cache.insert(key, slot);
        }
        let src = &self.sources[self.source];
        if src.url.is_empty() {
            return;
        }
        // The imagery offset: draw the tiles as if the camera stood that far
        // the other way. Only the imagery moves; nothing is fetched again.
        let shifted;
        let cam = match self.offsets.get(&src.name) {
            Some(&m) => {
                let d = crate::imagery_offset::metres_to_mercator(m, crate::geo::unproject(cam.center).1);
                shifted = Camera { center: [cam.center[0] - d[0], cam.center[1] - d[1]], zoom: cam.zoom };
                &shifted
            }
            None => cam,
        };
        let z = tile_zoom(cam.zoom, src.max_zoom);
        let n = 1u32 << z;
        let tl = cam.to_world(rect.left_top(), rect);
        let br = cam.to_world(rect.right_bottom(), rect);
        let size = crate::geo::WORLD / n as f64;
        let x0 = (((tl[0] + crate::geo::WORLD / 2.0) / size).floor().max(0.0)) as u32;
        let x1 = (((br[0] + crate::geo::WORLD / 2.0) / size).floor().min(n as f64 - 1.0)) as u32;
        let y0 = (((crate::geo::WORLD / 2.0 - tl[1]) / size).floor().max(0.0)) as u32;
        let y1 = (((crate::geo::WORLD / 2.0 - br[1]) / size).floor().min(n as f64 - 1.0)) as u32;

        // The workers skip tiles no longer wanted, so the new view's set
        // must be in place before its first request goes out; set after
        // the loop, a worker could skip a tile of this very view.
        let source = self.source_id();
        // Their parents too, a few levels up: one asked for to stand in for
        // a tile that failed must not be skipped on the next frame.
        let wanted: HashSet<Key> = (0..=FALLBACK_LEVELS.min(z))
            .flat_map(|up| (x0 >> up..=x1 >> up).flat_map(move |x| (y0 >> up..=y1 >> up).map(move |y| (source, z - up, x, y))))
            .collect();
        *self.wanted.lock().unwrap() = wanted;
        let tint = Color32::from_white_alpha((self.opacity * 255.0) as u8);
        for x in x0..=x1 {
            for y in y0..=y1 {
                let key = (source, z, x, y);
                let mut failed = false;
                let b = tile_bounds(z, x, y);
                let screen = Rect::from_min_max(cam.to_screen([b[0], b[3]], rect), cam.to_screen([b[2], b[1]], rect));
                match self.cache.get_mut(&key) {
                    Some(Slot::Ready(tex, used)) => {
                        *used = self.frame;
                        painter.image(tex.id(), screen, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
                        continue;
                    }
                    Some(Slot::Loading) => {}
                    Some(Slot::Failed(at)) if at.elapsed() < RETRY => {
                        ctx.request_repaint_after(retry_left(at.elapsed()));
                        failed = true;
                    }
                    _ => {
                        let url = tile_url(&src.url, z, x, y);
                        self.cache.insert(key, Slot::Loading);
                        let _ = self.req_tx.send((key, url, src.headers.clone(), src.auth.clone()));
                    }
                }
                // Parent fallback while this tile loads.
                let mut shown = false;
                for up in 1..=FALLBACK_LEVELS {
                    if z < up {
                        break;
                    }
                    let (pz, px, py) = (z - up, x >> up, y >> up);
                    if let Some(Slot::Ready(tex, used)) = self.cache.get_mut(&(source, pz, px, py)) {
                        *used = self.frame;
                        let k = (1u32 << up) as f32;
                        let (fx, fy) = ((x - (px << up)) as f32, (y - (py << up)) as f32);
                        let uv = Rect::from_min_max(pos2(fx / k, fy / k), pos2((fx + 1.0) / k, (fy + 1.0) / k));
                        painter.image(tex.id(), screen, uv, tint);
                        shown = true;
                        break;
                    }
                }
                // A tile that failed with nothing to stand in for it (the
                // source has no tiles this deep here, say, and nothing
                // coarser was fetched yet, as after a restart): ask for the
                // nearest parent that hasn't failed too, so it can.
                if failed && !shown {
                    if let Some(parent) = parent_to_fetch(&self.cache, source, z, x, y) {
                        let (_, pz, px, py) = parent;
                        self.cache.insert(parent, Slot::Loading);
                        let _ = self.req_tx.send((parent, tile_url(&src.url, pz, px, py), src.headers.clone(), src.auth.clone()));
                    }
                }
            }
        }
        // Evict textures unused for a while once the cache is large.
        if self.cache.len() > 600 {
            let frame = self.frame;
            self.cache.retain(|_, s| match s {
                Slot::Ready(_, used) => frame - *used < 300,
                Slot::Loading => true,
                Slot::Failed(_) => false,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parent_to_fetch, sources_with_custom, tile_url, tile_zoom, Key, Slot, Source, Tiles, RETRY};
    use std::collections::HashMap;
    use crate::custom_imagery::check;

    /// A tile layer whose own sources are saved in a folder of its own.
    fn tiles(tag: &str) -> (Tiles, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("brisk-tiles-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (list, _) = sources_with_custom();
        let builtin: Vec<Source> = list.into_iter().filter(|s| !s.url.is_empty()).take(3).collect();
        let mut all = builtin.clone();
        all.push(Source { name: "None".into(), url: String::new(), max_zoom: 0, headers: Vec::new(), auth: None });
        let mut t = Tiles::with_sources(&eframe::egui::Context::default(), all);
        t.custom = 3..3;
        t.custom_path = Some(dir.join("imagery.json"));
        (t, dir)
    }

    fn src(name: &str, url: &str) -> Source {
        check(name, url, 18, &[]).unwrap()
    }

    #[test]
    fn custom_sources_are_added_changed_and_removed() {
        let (mut t, dir) = tiles("ops");
        let path = t.custom_path.clone().unwrap();
        t.add_custom(src("A", "https://a/{z}/{x}/{y}")).unwrap();
        t.add_custom(src("B", "https://b/{z}/{x}/{y}")).unwrap();
        // Added after the built-ins, before None, and switched to.
        let names: Vec<_> = t.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names[3..], ["A", "B", "None"]);
        assert_eq!((t.source, t.custom.clone()), (4, 3..5));
        assert_eq!(crate::custom_imagery::load(&path).unwrap().len(), 2);

        // Changing a source keeps its place; its offset follows the new name.
        t.source = 4;
        t.set_offset([2.0, 1.0]);
        let id = t.ids[4];
        t.update_custom(4, src("B2", "https://b/{z}/{x}/{y}")).unwrap();
        assert_eq!((t.sources[4].name.as_str(), t.offset(), t.ids[4]), ("B2", [2.0, 1.0], id));
        assert!(!t.offsets.contains_key("B"));
        t.update_custom(4, src("B2", "https://other/{z}/{x}/{y}")).unwrap();
        assert_ne!(t.ids[4], id);
        assert_eq!(crate::custom_imagery::load(&path).unwrap()[1].url, "https://other/{z}/{x}/{y}");
        assert!(t.update_custom(0, src("X", "https://x/{z}/{x}/{y}")).is_err());

        // Deleting the one in use goes back to the first source, and forgets its offset.
        t.remove_custom(4).unwrap();
        assert_eq!(t.source, 0);
        assert!(t.offsets.is_empty());
        // Deleting one before the one in use keeps the same imagery selected.
        t.add_custom(src("C", "https://c/{z}/{x}/{y}")).unwrap();
        assert_eq!(t.sources[t.source].name, "C");
        t.remove_custom(3).unwrap();
        assert_eq!(t.sources[t.source].name, "C");
        assert_eq!(t.custom, 3..4);
        assert!(t.remove_custom(0).is_err());
        assert!(t.remove_custom(t.sources.len() - 1).is_err());
        let saved = crate::custom_imagery::load(&path).unwrap();
        assert_eq!(saved.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["C"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let (mut t, dir) = tiles("fail");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("imagery.json"), "[ broken").unwrap();
        assert!(t.add_custom(src("A", "https://a/{z}/{x}/{y}")).is_err());
        assert_eq!((t.sources.len(), t.custom.clone()), (4, 3..3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_tile_asks_for_nearest_parent() {
        let mut cache: HashMap<Key, Slot> = HashMap::new();
        // Nothing cached (a fresh start): the direct parent.
        assert_eq!(parent_to_fetch(&cache, 0, 21, 100, 201), Some((0, 20, 50, 100)));
        // The parent failed just now too: the next one up.
        cache.insert((0, 20, 50, 100), Slot::Failed(std::time::Instant::now()));
        assert_eq!(parent_to_fetch(&cache, 0, 21, 100, 201), Some((0, 19, 25, 50)));
        // That one is on its way: nothing more to ask for.
        cache.insert((0, 19, 25, 50), Slot::Loading);
        assert_eq!(parent_to_fetch(&cache, 0, 21, 100, 201), None);
        // A failure long ago may be tried again.
        cache.insert((0, 20, 50, 100), Slot::Failed(std::time::Instant::now() - RETRY * 2));
        assert_eq!(parent_to_fetch(&cache, 0, 21, 100, 201), Some((0, 20, 50, 100)));
        // Never past zoom 0.
        assert_eq!(parent_to_fetch(&HashMap::new(), 0, 0, 0, 0), None);
    }

    #[test]
    fn zoom_is_kept_in_range() {
        assert_eq!(tile_zoom(17.4, 19), 17);
        assert_eq!(tile_zoom(21.0, 19), 19);
        assert_eq!(tile_zoom(0.2, 19), 1);
        // An imagery.json source with max_zoom 0 used to panic in clamp.
        assert_eq!(tile_zoom(17.0, 0), 1);
        assert_eq!(tile_zoom(f64::NAN, 19), 1);
    }

    #[test]
    fn templates() {
        // Bing quadkey for z3 x3 y5 is "213".
        assert_eq!(tile_url("a{u}", 3, 3, 5), "a213");
        assert_eq!(tile_url("https://s{switch:1,2,3}.t/{z}/{x}/{y}", 1, 1, 1), "https://s3.t/1/1/1");
        assert_eq!(tile_url("{z}/{x}/{-y}", 2, 1, 0), "2/1/3");
    }
}

#[cfg(test)]
mod retry_wait_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_wait_that_has_just_ended_is_zero() {
        assert_eq!(retry_left(Duration::ZERO), RETRY);
        assert_eq!(retry_left(RETRY), Duration::ZERO);
        assert_eq!(retry_left(RETRY + Duration::from_nanos(1)), Duration::ZERO);
    }
}
