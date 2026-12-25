//! iD's two QA data layers in the Map data pane, on OSM servers only:
//!
//! - **OpenStreetMap notes** (Shift+N), from the server in use: speech
//!   bubbles, red when open and green when closed. Click one to read it in
//!   the side panel; signed in, you can comment, close, reopen, and add a
//!   new note (the toolbar's Note button, or 4, then click the map).
//! - **Osmose issues**, on live OSM only (Osmose checks live data): pins
//!   coloured by level. Click one for its explanation and elements, and
//!   mark it "Fixed" or "Not an issue".
//!
//! Both load in z12 tiles from zoom 12, on worker threads, once the map
//! has stopped moving for a moment. They are only shown on OSM servers, so
//! no other server's data or area goes to OSM or Osmose. Every write is a button
//! press; nothing is sent by itself.

use super::*;
use crate::notes::{self, Note, Status};
use crate::osmose::{self, Detail, Issue};
use egui::{vec2, RichText};
use std::time::Duration;

/// Notes show from this zoom (as in iD), and are asked for in tiles of it.
const MIN_ZOOM: f64 = 12.0;
const TILE_ZOOM: u32 = 12;
/// Osmose is asked for in smaller tiles (as iD does), so it shows from
/// zoom 14: a z12 tile in a town has more issues than one reply holds.
const OSMOSE_MIN_ZOOM: f64 = 14.0;
const OSMOSE_TILE_ZOOM: u32 = 14;
/// The map must be still this long before new areas are asked for.
const DEBOUNCE: Duration = Duration::from_millis(400);
/// A failed area is tried again after this long; a loaded one is read again
/// after `STALE`.
const RETRY: Duration = Duration::from_secs(60);
const STALE: Duration = Duration::from_secs(600);
/// Requests in flight per layer.
const MAX_PARALLEL: usize = 4;
/// More tiles in view than this (a huge window): none are asked for.
const MAX_TILES: usize = 48;

const NOTE_OPEN: Color32 = Color32::from_rgb(0xff, 0x33, 0x00);
const NOTE_CLOSED: Color32 = Color32::from_rgb(0x55, 0xdd, 0x00);
const NOTE_NEW: Color32 = Color32::from_rgb(0xff, 0xee, 0x00);
const GLOW: Color32 = Color32::from_rgba_premultiplied(0xc8, 0xb4, 0x46, 0xc8);
const ERROR: Color32 = Color32::from_rgb(220, 80, 60);

fn level_colour(level: u8) -> Color32 {
    match level {
        1 => Color32::from_rgb(0xf2, 0x3c, 0x3c),
        2 => Color32::from_rgb(0xff, 0x99, 0x00),
        _ => Color32::from_rgb(0xff, 0xdd, 0x33),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TileState {
    Loading,
    Done(Instant),
    Failed(Instant),
}

impl TileState {
    /// Ask for this tile (again)?
    fn due(self) -> bool {
        match self {
            TileState::Loading => false,
            TileState::Done(t) => t.elapsed() >= STALE,
            TileState::Failed(t) => t.elapsed() >= RETRY,
        }
    }
}

#[derive(Clone, PartialEq)]
enum Open {
    Note(i64),
    Osmose(String),
    /// A note being written, at (lon, lat).
    NewNote(f64, f64),
}

enum DetailState {
    Loading,
    Ready(Detail),
    Failed(String),
}

enum QaMsg {
    Notes { gen: u64, tile: (u32, u32), result: Result<Vec<Note>, String> },
    Osmose { gen: u64, tile: (u32, u32), result: Result<Vec<Issue>, String> },
    Detail { gen: u64, id: String, result: Result<Detail, String> },
    /// A note was written (`created`: a new one).
    /// A note written; `note` is the one acted on (None: a new note).
    Note { gen: u64, created: bool, note: Option<i64>, result: Result<Note, String> },
    Marked { gen: u64, id: String, done: bool, result: Result<(), String> },
}

pub(crate) struct QaLayers {
    tx: Sender<QaMsg>,
    rx: Receiver<QaMsg>,
    pub notes_on: bool,
    pub osmose_on: bool,
    /// Bumped on a server switch: replies for the old server are dropped.
    gen: u64,
    /// The server the data is for (its index and URL).
    server: Option<(usize, String)>,
    notes: HashMap<i64, Note>,
    note_tiles: HashMap<(u32, u32), TileState>,
    notes_error: Option<String>,
    issues: HashMap<String, Issue>,
    osmose_tiles: HashMap<(u32, u32), TileState>,
    osmose_error: Option<String>,
    details: HashMap<String, DetailState>,
    /// The view last frame, and since when it has been still.
    view: Option<([f64; 2], f64)>,
    still_since: Instant,
    open: Option<Open>,
    /// The panel was folded when a click opened an item: fold it on close.
    opened_panel: bool,
    /// "Add note": the next map click places a new note.
    pub placing: bool,
    /// The comment or new note's text.
    draft: String,
    /// A write is on its way; its error, if it failed.
    writing: bool,
    write_error: Option<String>,
}

impl Default for QaLayers {
    fn default() -> Self {
        let (tx, rx) = channel();
        QaLayers {
            tx,
            rx,
            notes_on: false,
            osmose_on: false,
            gen: 0,
            server: None,
            notes: HashMap::new(),
            note_tiles: HashMap::new(),
            notes_error: None,
            issues: HashMap::new(),
            osmose_tiles: HashMap::new(),
            osmose_error: None,
            details: HashMap::new(),
            view: None,
            still_since: Instant::now(),
            open: None,
            opened_panel: false,
            placing: false,
            draft: String::new(),
            writing: false,
            write_error: None,
        }
    }
}

impl QaLayers {
    /// Areas or a write on their way (for --shot to wait on).
    pub fn loading(&self) -> usize {
        let tiles = |m: &HashMap<(u32, u32), TileState>| m.values().filter(|t| **t == TileState::Loading).count();
        (if self.notes_on { tiles(&self.note_tiles) } else { 0 })
            + (if self.osmose_on { tiles(&self.osmose_tiles) } else { 0 })
            + usize::from(self.writing)
            + self.details.values().filter(|d| matches!(d, DetailState::Loading)).count()
    }

    /// Forgets everything loaded (another server, or a refresh).
    fn clear(&mut self) {
        self.gen += 1;
        self.notes.clear();
        self.note_tiles.clear();
        self.notes_error = None;
        self.issues.clear();
        self.osmose_tiles.clear();
        self.osmose_error = None;
        self.details.clear();
        self.open = None;
        self.placing = false;
        self.draft.clear();
        self.writing = false;
        self.write_error = None;
    }
}

/// The tiles of zoom `z` a bbox covers.
fn tiles_in(bbox: (f64, f64, f64, f64), z: u32) -> Vec<(u32, u32)> {
    let (x0, y1) = lonlat_to_tile(bbox.0, bbox.1, z);
    let (x1, y0) = lonlat_to_tile(bbox.2, bbox.3, z);
    (x0..=x1).flat_map(|x| (y0..=y1).map(move |y| (x, y))).collect()
}

/// The web addresses in a note's text, to show as links.
fn links(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"')
        .filter(|w| w.starts_with("https://") || w.starts_with("http://"))
        .map(trim_link)
        .filter(|w| w.len() > "https://".len())
        .collect()
}

/// A link without the punctuation of the sentence around it. A closing
/// bracket stays when the address itself opened it.
fn trim_link(mut w: &str) -> &str {
    loop {
        let extra_bracket = w.ends_with(')') && w.matches(')').count() > w.matches('(').count();
        if !(extra_bracket || w.ends_with(['.', ',', ';', ':', '!', '?'])) {
            return w;
        }
        w = &w[..w.len() - 1];
    }
}

/// An API date in this computer's format.
fn when(date: &str) -> String {
    match notes::date_parts(date) {
        Some((y, m, d, h, mi)) => format!("{} UTC", crate::datefmt::system().format(y, m, d, h, mi)),
        None => date.to_string(),
    }
}

/// Where a note's speech bubble is drawn, for a point on screen.
fn bubble(s: Pos2) -> Rect {
    Rect::from_min_max(s + vec2(-10.0, -25.0), s + vec2(10.0, -10.0))
}

fn draw_note(painter: &egui::Painter, s: Pos2, fill: Color32, selected: bool) {
    let body = bubble(s);
    if selected {
        painter.rect_filled(body.expand(4.0), 6.0, GLOW);
    }
    let stroke = Stroke::new(1.0_f32, Color32::from_gray(0x33));
    let tail = vec![s + vec2(-5.0, -10.5), s + vec2(3.0, -10.5), s + vec2(-3.0, -2.0)];
    painter.add(egui::Shape::convex_polygon(tail.clone(), fill, stroke));
    painter.rect(body, 3.0, fill, stroke, egui::StrokeKind::Middle);
    // Hide the tail's top edge inside the bubble.
    painter.add(egui::Shape::convex_polygon(vec![tail[0] + vec2(1.0, -1.5), tail[1] + vec2(-1.0, -1.5), tail[2] + vec2(0.0, -2.5)], fill, Stroke::NONE));
    // iD's three lines of "text".
    let ink = Stroke::new(1.5_f32, Color32::from_gray(0x33));
    for (i, w) in [12.0_f32, 12.0, 7.0].into_iter().enumerate() {
        let y = body.top() + 4.0 + i as f32 * 3.5;
        painter.line_segment([pos2(body.left() + 4.0, y), pos2(body.left() + 4.0 + w, y)], ink);
    }
}

fn draw_issue(painter: &egui::Painter, s: Pos2, level: u8, selected: bool) {
    if selected {
        pin_glow(painter, s, 5.0, GLOW);
    }
    let pts: Vec<Pos2> = pin_outline().iter().map(|q| s + *q * 0.85).collect();
    painter.add(egui::Shape::convex_polygon(pts, level_colour(level), Stroke::new(1.0_f32, Color32::from_gray(0x33))));
    painter.text(s + vec2(0.0, -13.5), egui::Align2::CENTER_CENTER, "!", egui::FontId::proportional(12.0), Color32::from_gray(0x22));
}

impl App {
    /// Notes can be shown: an OSM server (not a plugin's).
    fn notes_allowed(&self) -> bool {
        self.server_info().supports(Feature::OsmServices)
    }

    /// Osmose can be shown: live OpenStreetMap, whose data Osmose checks.
    fn osmose_allowed(&self) -> bool {
        let s = self.server_info();
        self.notes_allowed() && s.live && crate::osm::oauth::auth_base(s) == "https://www.openstreetmap.org"
    }

    fn signed_in(&self) -> bool {
        self.server_info().token.as_deref().is_some_and(|t| !t.is_empty())
    }

    /// Where the server's web pages are (notes, users).
    fn web_base(&self) -> String {
        crate::osm::oauth::auth_base(self.server_info())
    }

    /// Each frame: takes finished requests, asks for the areas in view once
    /// the map is still, handles Shift+N and 4, and draws the markers.
    pub(super) fn qa_frame(&mut self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect) {
        let key = (self.server, self.server_info().url.clone());
        if self.qa.server.as_ref() != Some(&key) {
            self.qa.clear();
            self.qa.server = Some(key);
        }
        self.qa_poll();
        let (notes_ok, osmose_ok) = (self.notes_allowed(), self.osmose_allowed());
        if !ctx.wants_keyboard_input() {
            if notes_ok && ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::SHIFT, Key::N))) {
                self.qa.notes_on = !self.qa.notes_on;
                self.status = format!("OpenStreetMap notes {}", if self.qa.notes_on { "shown" } else { "hidden" });
            }
            if notes_ok && self.mode == Mode::Browse && ctx.input(|i| i.modifiers.is_none() && i.key_pressed(Key::Num4)) {
                self.qa_start_note();
            }
            if self.qa.placing && self.esc_pressed(ctx) {
                self.qa.placing = false;
                self.status = "Cancelled the new note".into();
            }
        }
        if !notes_ok || !self.qa.notes_on {
            self.qa.placing = false;
            if matches!(self.qa.open, Some(Open::Note(_) | Open::NewNote(..))) {
                self.qa_close();
            }
        }
        if (!osmose_ok || !self.qa.osmose_on) && matches!(self.qa.open, Some(Open::Osmose(_))) {
            self.qa_close();
        }
        if self.qa.placing && ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p)) {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let notes_on = notes_ok && self.qa.notes_on;
        let osmose_on = osmose_ok && self.qa.osmose_on;
        if !(notes_on || osmose_on) || self.cam.zoom < MIN_ZOOM || !rect.is_positive() {
            return;
        }
        // Ask for new areas only once the map has been still for a moment.
        let view = (self.cam.center, self.cam.zoom);
        if self.qa.view != Some(view) {
            self.qa.view = Some(view);
            self.qa.still_since = Instant::now();
        }
        let still = self.qa.still_since.elapsed();
        if still < DEBOUNCE {
            ctx.request_repaint_after(DEBOUNCE - still);
        } else {
            let bbox = self.cam.bbox(rect);
            let tiles = tiles_in(bbox, TILE_ZOOM);
            if notes_on && tiles.len() <= MAX_TILES {
                self.qa_request_notes(ctx, &tiles);
            }
            let tiles = tiles_in(bbox, OSMOSE_TILE_ZOOM);
            if osmose_on && self.cam.zoom >= OSMOSE_MIN_ZOOM && tiles.len() <= MAX_TILES {
                self.qa_request_osmose(ctx, &tiles);
            }
        }
        self.qa_draw(painter, rect, notes_on, osmose_on);
    }

    fn qa_request_notes(&mut self, ctx: &egui::Context, tiles: &[(u32, u32)]) {
        let mut in_flight = self.qa.note_tiles.values().filter(|t| **t == TileState::Loading).count();
        for &t in tiles {
            if in_flight >= MAX_PARALLEL {
                break;
            }
            if !self.qa.note_tiles.get(&t).is_none_or(|s| s.due()) {
                continue;
            }
            self.qa.note_tiles.insert(t, TileState::Loading);
            in_flight += 1;
            let (tx, ctx, gen, server) = (self.qa.tx.clone(), ctx.clone(), self.qa.gen, self.server_info().clone());
            std::thread::spawn(move || {
                let result = notes::fetch(&server, tile_lonlat_bbox(TILE_ZOOM, t.0, t.1));
                let _ = tx.send(QaMsg::Notes { gen, tile: t, result });
                crate::pacing::wake(&ctx);
            });
        }
    }

    fn qa_request_osmose(&mut self, ctx: &egui::Context, tiles: &[(u32, u32)]) {
        let mut in_flight = self.qa.osmose_tiles.values().filter(|t| **t == TileState::Loading).count();
        for &t in tiles {
            if in_flight >= MAX_PARALLEL {
                break;
            }
            if !self.qa.osmose_tiles.get(&t).is_none_or(|s| s.due()) {
                continue;
            }
            self.qa.osmose_tiles.insert(t, TileState::Loading);
            in_flight += 1;
            let (tx, ctx, gen) = (self.qa.tx.clone(), ctx.clone(), self.qa.gen);
            std::thread::spawn(move || {
                let result = osmose::fetch(tile_lonlat_bbox(OSMOSE_TILE_ZOOM, t.0, t.1));
                let _ = tx.send(QaMsg::Osmose { gen, tile: t, result });
                crate::pacing::wake(&ctx);
            });
        }
    }

    fn qa_poll(&mut self) {
        while let Ok(m) = self.qa.rx.try_recv() {
            match m {
                QaMsg::Notes { gen, tile, result } if gen == self.qa.gen => match result {
                    Ok(list) => {
                        self.qa.note_tiles.insert(tile, TileState::Done(Instant::now()));
                        // Notes closed or hidden since are dropped on a re-read.
                        let b = tile_lonlat_bbox(TILE_ZOOM, tile.0, tile.1);
                        let inside = |n: &Note| n.lon >= b.0 && n.lon < b.2 && n.lat >= b.1 && n.lat < b.3;
                        self.qa.notes.retain(|_, n| !inside(n));
                        for n in list {
                            self.qa.notes.insert(n.id, n);
                        }
                        self.qa.notes_error = None;
                    }
                    Err(e) => {
                        self.qa.note_tiles.insert(tile, TileState::Failed(Instant::now()));
                        self.qa.notes_error = Some(format!("Notes: {e}"));
                    }
                },
                QaMsg::Osmose { gen, tile, result } if gen == self.qa.gen => match result {
                    Ok(list) => {
                        self.qa.osmose_tiles.insert(tile, TileState::Done(Instant::now()));
                        let b = tile_lonlat_bbox(OSMOSE_TILE_ZOOM, tile.0, tile.1);
                        let inside = |i: &Issue| i.lon >= b.0 && i.lon < b.2 && i.lat >= b.1 && i.lat < b.3;
                        self.qa.issues.retain(|_, i| !inside(i));
                        for mut i in list {
                            // Keep what opening it told us.
                            if let Some(DetailState::Ready(d)) = self.qa.details.get(&i.id) {
                                i.level = d.level.unwrap_or(i.level);
                                i.title = d.title.clone().or(i.title);
                            }
                            self.qa.issues.insert(i.id.clone(), i);
                        }
                        self.qa.osmose_error = None;
                    }
                    Err(e) => {
                        self.qa.osmose_tiles.insert(tile, TileState::Failed(Instant::now()));
                        self.qa.osmose_error = Some(e);
                    }
                },
                QaMsg::Detail { gen, id, result } if gen == self.qa.gen => {
                    // The issue's own level and title replace the item's.
                    if let (Ok(d), Some(i)) = (&result, self.qa.issues.get_mut(&id)) {
                        i.level = d.level.unwrap_or(i.level);
                        i.title = d.title.clone().or(i.title.take());
                    }
                    self.qa.details.insert(id, result.map_or_else(DetailState::Failed, DetailState::Ready));
                }
                QaMsg::Note { gen, created, note, result } if gen == self.qa.gen => {
                    self.qa.writing = false;
                    // Still on the form this was sent from? If the user has
                    // since gone to a pane or another marker, the note is
                    // updated but their panel is left as it is.
                    let here = match &self.qa.open {
                        Some(Open::NewNote(..)) => created,
                        Some(Open::Note(id)) => !created && note == Some(*id),
                        _ => false,
                    };
                    match result {
                        Ok(n) => {
                            self.status = format!("{} note #{}", if created { "Added" } else { "Updated" }, n.id);
                            if here {
                                self.qa.draft.clear();
                                self.qa.write_error = None;
                                self.qa.open = Some(Open::Note(n.id));
                            }
                            self.qa.notes.insert(n.id, n);
                        }
                        Err(e) if here => self.qa.write_error = Some(e),
                        Err(e) => self.status = format!("Couldn't send the note: {e}"),
                    }
                }
                QaMsg::Marked { gen, id, done, result } if gen == self.qa.gen => {
                    self.qa.writing = false;
                    match result {
                        Ok(()) => {
                            self.qa.issues.remove(&id);
                            self.qa.details.remove(&id);
                            self.qa.write_error = None;
                            self.status = format!("Told Osmose: {}", if done { "fixed" } else { "not an issue" });
                            if self.qa.open == Some(Open::Osmose(id)) {
                                self.qa_close();
                            }
                        }
                        Err(e) => self.qa.write_error = Some(e),
                    }
                }
                _ => {}
            }
        }
    }

    fn qa_draw(&self, painter: &egui::Painter, rect: Rect, notes_on: bool, osmose_on: bool) {
        let shown = rect.expand(30.0);
        let open = self.qa.open.as_ref();
        if osmose_on && self.cam.zoom >= OSMOSE_MIN_ZOOM {
            for i in self.qa.issues.values() {
                let s = self.cam.to_screen(project(i.lon, i.lat), rect);
                if shown.contains(s) {
                    draw_issue(painter, s, i.level, open == Some(&Open::Osmose(i.id.clone())));
                }
            }
        }
        if notes_on {
            // Closed notes under open ones.
            let mut list: Vec<&Note> = self.qa.notes.values().collect();
            list.sort_by_key(|n| (n.status == Status::Open, n.id));
            for n in list {
                let s = self.cam.to_screen(project(n.lon, n.lat), rect);
                if shown.contains(s) {
                    let fill = if n.status == Status::Open { NOTE_OPEN } else { NOTE_CLOSED };
                    draw_note(painter, s, fill, open == Some(&Open::Note(n.id)));
                }
            }
            if let Some(Open::NewNote(lon, lat)) = open {
                draw_note(painter, self.cam.to_screen(project(*lon, *lat), rect), NOTE_NEW, true);
            }
        }
    }

    /// The marker under a screen point: notes first, as they are drawn on top.
    fn qa_at(&self, p: Pos2, rect: Rect) -> Option<Open> {
        if self.cam.zoom < MIN_ZOOM {
            return None;
        }
        if self.notes_allowed() && self.qa.notes_on {
            let hit = self
                .qa
                .notes
                .values()
                .filter(|n| bubble(self.cam.to_screen(project(n.lon, n.lat), rect)).expand(2.0).contains(p))
                .max_by_key(|n| (n.status == Status::Open, n.id));
            if let Some(n) = hit {
                return Some(Open::Note(n.id));
            }
        }
        if self.osmose_allowed() && self.qa.osmose_on && self.cam.zoom >= OSMOSE_MIN_ZOOM {
            let d = |i: &Issue| (self.cam.to_screen(project(i.lon, i.lat), rect) + vec2(0.0, -14.0)).distance(p);
            let hit = self.qa.issues.values().filter(|i| d(i) <= 10.0).min_by(|a, b| d(a).total_cmp(&d(b)));
            if let Some(i) = hit {
                return Some(Open::Osmose(i.id.clone()));
            }
        }
        None
    }

    /// A map click: places a new note, or opens the marker under it. False
    /// lets the click go on to the map (closing an open note or issue).
    pub(super) fn qa_click(&mut self, ctx: &egui::Context, p: Pos2, rect: Rect) -> bool {
        if self.qa.placing {
            self.qa.placing = false;
            let (lon, lat) = unproject(self.cam.to_world(p, rect));
            self.qa_open(Open::NewNote(lon, lat), ctx);
            self.status = "Describe the problem, then press Add note".into();
            return true;
        }
        if let Some(o) = self.qa_at(p, rect) {
            self.qa_open(o, ctx);
            return true;
        }
        // A draft note stays until it's sent or cancelled.
        if !matches!(self.qa.open, Some(Open::NewNote(..)) | None) {
            self.qa_close();
        }
        false
    }

    /// "Add note": the next map click places it.
    pub(super) fn qa_start_note(&mut self) {
        if !self.signed_in() {
            self.status = "Sign in (Map data pane) to add a note".into();
            return;
        }
        self.qa.notes_on = true;
        self.qa.placing = true;
        // A new note starts blank: no comment left over from another note
        // (the text is kept only while this note is moved before sending).
        self.qa.draft.clear();
        self.qa.write_error = None;
        self.status = "Click the map where the note should go (Esc cancels)".into();
    }

    fn qa_open(&mut self, o: Open, ctx: &egui::Context) {
        let was_open = self.rail_open && self.selected.is_none() && self.multi.is_empty();
        if self.qa.open.is_none() {
            self.qa.opened_panel = !was_open;
        }
        if self.qa.open.as_ref() != Some(&o) {
            self.qa.write_error = None;
            if !matches!(o, Open::NewNote(..)) {
                self.qa.draft.clear();
            }
        }
        if let Open::Osmose(id) = &o {
            self.qa_load_detail(id.clone(), ctx);
        }
        self.qa.open = Some(o);
        ctx.request_repaint();
        self.deselect();
        self.rail_open = true;
        // So the panel isn't folded for the selection just dropped.
        self.rail_prev = (self.rail_sel(), self.pane);
    }

    /// Closes an open note or issue for a pane chosen on the rail or by
    /// key, leaving the panel open for that pane. True if one was open.
    pub(super) fn qa_dismiss(&mut self) -> bool {
        self.qa.write_error = None;
        self.qa.opened_panel = false;
        self.qa.open.take().is_some()
    }

    fn qa_close(&mut self) {
        self.qa.open = None;
        self.qa.write_error = None;
        if std::mem::take(&mut self.qa.opened_panel) && self.pane == Pane::Start && self.rail_sel().is_none() {
            self.rail_open = false;
            self.rail_prev = (None, self.pane);
        }
    }

    fn qa_load_detail(&mut self, id: String, ctx: &egui::Context) {
        if matches!(self.qa.details.get(&id), Some(DetailState::Loading | DetailState::Ready(_))) {
            return;
        }
        let Some(issue) = self.qa.issues.get(&id).cloned() else { return };
        self.qa.details.insert(id.clone(), DetailState::Loading);
        let (tx, ctx, gen) = (self.qa.tx.clone(), ctx.clone(), self.qa.gen);
        std::thread::spawn(move || {
            let result = osmose::fetch_detail(&issue);
            let _ = tx.send(QaMsg::Detail { gen, id, result });
            crate::pacing::wake(&ctx);
        });
    }

    /// Sends a comment, close or reopen (`Some(id)`), or a new note.
    fn qa_write(&mut self, ctx: &egui::Context, note: Option<i64>, action: notes::Action, at: (f64, f64)) {
        self.qa.writing = true;
        self.qa.write_error = None;
        let (tx, ctx, gen, server, text) = (self.qa.tx.clone(), ctx.clone(), self.qa.gen, self.server_info().clone(), self.qa.draft.clone());
        let what = match (note, action) {
            (None, _) => "a new note",
            (_, notes::Action::Comment) => "a comment on a note",
            (_, notes::Action::Close) => "the closing of a note",
            (_, notes::Action::Reopen) => "the reopening of a note",
        };
        self.sends.run(what, move || {
            let result = match note {
                Some(id) => notes::act(&server, id, action, &text),
                None => notes::create(&server, at.0, at.1, &text),
            };
            let _ = tx.send(QaMsg::Note { gen, created: note.is_none(), note, result });
            crate::pacing::wake(&ctx);
        });
    }

    fn qa_mark(&mut self, ctx: &egui::Context, id: String, done: bool) {
        self.qa.writing = true;
        self.qa.write_error = None;
        let (tx, ctx, gen) = (self.qa.tx.clone(), ctx.clone(), self.qa.gen);
        self.sends.run("an Osmose mark", move || {
            let result = osmose::mark(&id, done);
            let _ = tx.send(QaMsg::Marked { gen, id, done, result });
            crate::pacing::wake(&ctx);
        });
    }

    /// The toolbar's Note button (OSM, with the notes layer available).
    pub(super) fn qa_toolbar(&mut self, ui: &mut egui::Ui) {
        if !self.notes_allowed() {
            return;
        }
        let signed_in = self.signed_in();
        let tip = if signed_in { "Add a note (4)" } else { "Add a note (4): sign in first, in the Map data pane" };
        let b = egui::Button::new("Note").selected(self.qa.placing).min_size(vec2(0.0, 28.0));
        let r = ui.add_enabled(signed_in, b).on_hover_text(tip).on_disabled_hover_text(tip);
        if r.clicked() {
            if self.qa.placing {
                self.qa.placing = false;
            } else {
                self.finish_drawing();
                self.qa_start_note();
            }
        }
    }

    /// The "Data layers" section of the Map data pane.
    pub(super) fn qa_layers_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Data layers").strong());
        if !self.notes_allowed() {
            ui.small("OpenStreetMap notes and Osmose issues are only for OSM servers.");
            return;
        }
        ui.checkbox(&mut self.qa.notes_on, "OpenStreetMap notes (Shift+N)")
            .on_hover_text("Notes from this server: open in red, closed in the last 7 days in green.");
        if self.qa.notes_on {
            if let Some(e) = &self.qa.notes_error {
                ui.colored_label(ERROR, e);
            }
        }
        let osmose = self.osmose_allowed();
        ui.add_enabled(osmose, egui::Checkbox::new(&mut self.qa.osmose_on, "Osmose issues"))
            .on_hover_text("Quality checks from osmose.openstreetmap.fr. Only the map area is sent.")
            .on_disabled_hover_text("Osmose checks live OpenStreetMap, so it's only shown there.");
        if !osmose {
            ui.small("Osmose is only shown on live OpenStreetMap.");
        } else if self.qa.osmose_on {
            if let Some(e) = &self.qa.osmose_error {
                ui.colored_label(ERROR, e);
            }
        }
        if self.qa.notes_on && self.cam.zoom < MIN_ZOOM {
            ui.small("Zoom in to 12 or more to see notes.");
        }
        if osmose && self.qa.osmose_on && self.cam.zoom < OSMOSE_MIN_ZOOM {
            ui.small("Zoom in to 14 or more to see Osmose issues.");
        }
    }

    /// The open note or issue in the side panel. False if none is open.
    pub(super) fn qa_panel(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(open) = self.qa.open.clone() else { return false };
        let mut close = false;
        ui.horizontal(|ui| {
            let title = match &open {
                Open::Note(id) => format!("Note #{id}"),
                Open::NewNote(..) => "New note".into(),
                Open::Osmose(_) => "Osmose issue".into(),
            };
            ui.heading(title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("✕").on_hover_text("Close").clicked();
            });
        });
        ui.separator();
        match open {
            Open::Note(id) => match self.qa.notes.get(&id).cloned() {
                Some(n) => self.note_ui(ui, &n),
                None => close = true,
            },
            Open::NewNote(lon, lat) => {
                if self.new_note_ui(ui, lon, lat) {
                    close = true;
                }
            }
            Open::Osmose(id) => match self.qa.issues.get(&id).cloned() {
                Some(i) => self.osmose_ui(ui, &i),
                None => close = true,
            },
        }
        if close || self.esc_pressed(ui.ctx()) {
            self.qa_close();
        }
        true
    }

    fn write_status(&self, ui: &mut egui::Ui) {
        if self.qa.writing {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small("Sending…");
            });
        }
        if let Some(e) = &self.qa.write_error {
            ui.colored_label(ERROR, e);
        }
    }

    fn note_ui(&mut self, ui: &mut egui::Ui, n: &Note) {
        let base = self.web_base();
        ui.horizontal(|ui| {
            let (word, colour) = if n.status == Status::Open { ("Open", NOTE_OPEN) } else { ("Resolved", NOTE_CLOSED) };
            ui.label(RichText::new(word).strong().color(colour));
            ui.hyperlink_to("View on the website", format!("{base}/note/{}", n.id));
        });
        ui.add_space(4.0);
        for c in &n.comments {
            ui.horizontal_wrapped(|ui| {
                match &c.user {
                    Some(u) => {
                        let url = url::Url::parse(&base).ok().and_then(|mut l| {
                            l.path_segments_mut().ok()?.push("user").push(u);
                            Some(l.to_string())
                        });
                        match url {
                            Some(url) => ui.hyperlink_to(RichText::new(u).strong(), url),
                            None => ui.label(RichText::new(u).strong()),
                        };
                    }
                    None => {
                        ui.label(RichText::new("Anonymous").strong());
                    }
                }
                ui.label(RichText::new(format!("{} {}", c.verb(), when(&c.date))).weak());
            });
            if !c.text.is_empty() {
                ui.add(egui::Label::new(&c.text).wrap().selectable(true));
                for l in links(&c.text) {
                    ui.hyperlink(l);
                }
            }
            ui.add_space(6.0);
        }
        ui.separator();
        if !self.signed_in() {
            ui.small("Sign in (Map data pane) to comment on, resolve or reopen notes.");
            return;
        }
        let open = n.status == Status::Open;
        ui.add_enabled(
            !self.qa.writing,
            egui::TextEdit::multiline(&mut self.qa.draft).hint_text(if open { "Add a comment…" } else { "Why reopen it? (optional)" }).desired_rows(3).desired_width(f32::INFINITY),
        );
        let has_text = !self.qa.draft.trim().is_empty();
        let idle = !self.qa.writing;
        let mut act = None;
        ui.horizontal(|ui| {
            if open {
                let label = if has_text { "Resolve with comment" } else { "Resolve" };
                if ui.add_enabled(idle, egui::Button::new(label)).clicked() {
                    act = Some(notes::Action::Close);
                }
                if ui.add_enabled(idle && has_text, egui::Button::new("Comment")).clicked() {
                    act = Some(notes::Action::Comment);
                }
            } else if ui.add_enabled(idle, egui::Button::new("Reopen")).clicked() {
                act = Some(notes::Action::Reopen);
            }
        });
        ui.small(format!("Sent to {}, under your name.", self.server_info().name));
        self.write_status(ui);
        if let Some(a) = act {
            self.qa_write(ui.ctx(), Some(n.id), a, (0.0, 0.0));
        }
    }

    /// The new-note form. True when it's cancelled.
    fn new_note_ui(&mut self, ui: &mut egui::Ui, lon: f64, lat: f64) -> bool {
        ui.small(format!("At {lat:.6}, {lon:.6}"));
        ui.label("Describe what's wrong or missing here, so other mappers can fix it.");
        ui.add_enabled(!self.qa.writing, egui::TextEdit::multiline(&mut self.qa.draft).hint_text("What's the problem?").desired_rows(4).desired_width(f32::INFINITY));
        let mut cancel = false;
        let mut send = false;
        let can = self.signed_in() && !self.qa.writing && !self.qa.draft.trim().is_empty();
        ui.horizontal(|ui| {
            send = ui.add_enabled(can, egui::Button::new("Add note")).clicked();
            cancel = ui.add_enabled(!self.qa.writing, egui::Button::new("Cancel")).clicked();
        });
        let s = self.server_info();
        ui.small(format!("Notes are public. This one goes to {}{}, under your name.", s.name, if s.live { " (LIVE)" } else { "" }));
        if !self.signed_in() {
            ui.small("Sign in (Map data pane) to add notes.");
        }
        self.write_status(ui);
        if send {
            self.qa_write(ui.ctx(), None, notes::Action::Comment, (lon, lat));
        }
        if cancel {
            self.qa.draft.clear();
        }
        cancel
    }

    fn osmose_ui(&mut self, ui: &mut egui::Ui, i: &Issue) {
        ui.label(RichText::new(osmose::level_name(i.level)).strong().color(level_colour(i.level)));
        ui.label(RichText::new(i.title.as_deref().unwrap_or("Osmose issue")).strong().size(15.0));
        let detail = match self.qa.details.get(&i.id) {
            Some(DetailState::Ready(d)) => Some(d.clone()),
            _ => None,
        };
        if let Some(s) = detail.as_ref().and_then(|d| d.subtitle.clone()).or_else(|| i.subtitle.clone()) {
            ui.add(egui::Label::new(s).wrap().selectable(true));
        }
        match self.qa.details.get(&i.id) {
            Some(DetailState::Loading) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.small("Loading the details…");
                });
            }
            Some(DetailState::Failed(e)) => {
                ui.colored_label(ERROR, e);
                if ui.button("Retry").clicked() {
                    self.qa.details.remove(&i.id);
                    self.qa_load_detail(i.id.clone(), ui.ctx());
                }
            }
            _ => {}
        }
        if let Some(d) = &detail {
            for (head, text) in [("Details", &d.detail), ("How to fix it", &d.fix), ("Take care", &d.trap)] {
                if let Some(t) = text {
                    ui.add_space(4.0);
                    ui.label(RichText::new(head).strong());
                    ui.add(egui::Label::new(t).wrap().selectable(true));
                }
            }
        }
        // The elements, with a name where Osmose gave its tags.
        let elems: Vec<(ERef, Option<String>)> = match &detail {
            Some(d) if !d.elems.is_empty() => {
                d.elems.iter().map(|(r, tags)| (*r, tags.iter().find(|(k, _)| k == "name").map(|(_, v)| v.clone()))).collect()
            }
            _ => i.elems.iter().map(|r| (*r, None)).collect(),
        };
        if !elems.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new("Elements").strong());
            let mut pick = None;
            for (r, name) in &elems {
                let text = match name {
                    Some(n) => format!("{r} ({n})"),
                    None => r.to_string(),
                };
                if ui.link(text).on_hover_text("Select it").clicked() {
                    pick = Some(vec![*r]);
                }
            }
            if elems.len() > 1 && ui.small_button("Select all").clicked() {
                pick = Some(elems.iter().map(|(r, _)| *r).collect());
            }
            if let Some(refs) = pick {
                self.qa_select(refs, (i.lon, i.lat));
                return;
            }
        }
        ui.add_space(6.0);
        ui.hyperlink_to("View on Osmose", osmose::web_url(&i.id));
        ui.add_space(6.0);
        let idle = !self.qa.writing;
        let mut mark = None;
        ui.horizontal(|ui| {
            if ui.add_enabled(idle, egui::Button::new("Fixed")).on_hover_text("Tell Osmose you fixed it").clicked() {
                mark = Some(true);
            }
            if ui.add_enabled(idle, egui::Button::new("Not an issue")).on_hover_text("Tell Osmose it's a false positive").clicked() {
                mark = Some(false);
            }
        });
        ui.small("Sent to Osmose (only the issue's id).");
        self.write_status(ui);
        if let Some(done) = mark {
            self.qa_mark(ui.ctx(), i.id.clone(), done);
        }
    }

    /// Selects an issue's elements, zooming in so they load if needed.
    fn qa_select(&mut self, refs: Vec<ERef>, at: (f64, f64)) {
        self.qa_close();
        if refs.iter().all(|r| self.store.cur.get(*r).is_some()) {
            self.select_listed(refs);
            return;
        }
        self.cam.center = project(at.0, at.1);
        self.cam.zoom = self.cam.zoom.max(LOAD_ZOOM as f64 + 1.0);
        // As "Load here": the data must come even if loading as the map
        // moves was turned off, or the selection would wait for ever.
        self.auto_load = true;
        self.pending_select = Some((refs, None));
        self.status = "Loading the data there to select it…".into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_in_note_text() {
        assert_eq!(links("Is there a Lidl?\nhttps://www.lidl.co.uk/s/x/ (see it)."), vec!["https://www.lidl.co.uk/s/x/"]);
        assert_eq!(links("see http://a.example/b, and https://c.example."), vec!["http://a.example/b", "https://c.example"]);
        assert!(links("no links https:// here").is_empty());
    }

    #[test]
    fn tiles_cover_the_view() {
        let t = tiles_in((-2.47, 52.67, -2.40, 52.70), TILE_ZOOM);
        assert!(!t.is_empty() && t.len() <= 4);
        let (x, y) = lonlat_to_tile(-2.45, 52.68, TILE_ZOOM);
        assert!(t.contains(&(x, y)));
    }

    #[test]
    fn tiles_are_asked_for_again_only_when_due() {
        assert!(!TileState::Loading.due());
        assert!(!TileState::Done(Instant::now()).due());
        assert!(!TileState::Failed(Instant::now()).due());
        if let Some(old) = Instant::now().checked_sub(RETRY) {
            assert!(TileState::Failed(old).due());
        }
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;

    #[test]
    fn a_links_own_closing_bracket_is_kept() {
        let wiki = "https://en.wikipedia.org/wiki/Ironbridge_(town)";
        assert_eq!(links(wiki), vec![wiki]);
        assert_eq!(links(&format!("(see {wiki}).")), vec![wiki]);
        assert_eq!(links("(at https://a.example/b)"), vec!["https://a.example/b"]);
    }

    #[test]
    fn the_first_esc_only_leaves_the_note_text() {
        let mut app = super::super::test_app();
        app.qa.open = Some(Open::NewNote(-0.1, 51.5));
        app.qa.draft = "A gate here".into();
        let ctx = egui::Context::default();
        let frame = |app: &mut App, key: Option<Key>| {
            let events = key
                .map(|key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE })
                .into_iter()
                .collect();
            let _ = ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.qa_panel(ui);
                });
                app.typing = ctx.wants_keyboard_input();
            });
        };
        // Tab to the text box.
        for _ in 0..6 {
            if app.typing {
                break;
            }
            frame(&mut app, Some(Key::Tab));
            frame(&mut app, None);
        }
        assert!(app.typing, "the text box has the keys");
        frame(&mut app, Some(Key::Escape));
        assert!(app.qa.open.is_some() && app.qa.draft == "A gate here");
        frame(&mut app, None);
        frame(&mut app, Some(Key::Escape));
        assert!(app.qa.open.is_none());
    }
}

#[cfg(test)]
mod quit_sends_tests {
    use super::*;
    use eframe::App as _;
    use std::time::Duration;

    const NOTE: &str = r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[-0.1,51.5]},"properties":{"id":7,"status":"open","comments":[]}}"#;

    /// A signed-in app on a local server that takes `delay` to answer.
    fn app_with_slow_server(delay: Duration) -> App {
        let (url, _) = crate::test_support::fake_server(move |_| {
            std::thread::sleep(delay);
            ("200 OK", "application/json", NOTE)
        });
        let mut app = super::super::test_app();
        app.servers[app.server] = crate::osm::api::Server { name: "Test".into(), url, token: Some("test".into()), ..Default::default() };
        app.api = crate::osm::api::Api::new(app.servers[app.server].clone());
        app
    }

    fn comment(app: &mut App) {
        app.qa.draft = "Gate is locked".into();
        app.qa_write(&egui::Context::default(), Some(7), notes::Action::Comment, (0.0, 0.0));
    }

    #[test]
    fn a_quit_waits_for_a_note_whose_reply_comes_late() {
        let mut app = app_with_slow_server(Duration::from_millis(300));
        comment(&mut app);
        app.on_exit(None);
        assert!(matches!(app.qa.rx.try_recv(), Ok(QaMsg::Note { result: Ok(_), .. })));
    }

    #[test]
    fn a_quit_gives_up_at_the_deadline_and_names_the_send() {
        let mut app = app_with_slow_server(Duration::from_millis(1500));
        comment(&mut app);
        let t = Instant::now();
        assert_eq!(app.finish_sending(t + Duration::from_millis(100)), ["a comment on a note"]);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_quit_with_nothing_being_sent_does_not_wait() {
        let mut app = super::super::test_app();
        let t = Instant::now();
        assert!(app.finish_sending(t + Duration::from_secs(20)).is_empty());
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_quit_waits_for_a_note_whose_pane_was_reset() {
        let mut app = app_with_slow_server(Duration::from_millis(300));
        comment(&mut app);
        app.qa.clear();
        app.on_exit(None);
        assert!(matches!(app.qa.rx.try_recv(), Ok(QaMsg::Note { result: Ok(_), .. })));
    }
}
