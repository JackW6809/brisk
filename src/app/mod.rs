//! The editor window: map view, input handling, side panel and status bar.

use crate::geo::{lonlat_to_tile, project, tile_lonlat_bbox, unproject, Camera};
use crate::index::{Hit, SpatialIndex};
use crate::osm::api::{load_servers, Api, Server, USER_AGENT};
use crate::osm::backend::Feature;
use crate::osm::{ChangeKind, ERef, Entity, Graph, Id, Kind, Node, Store, Tags, Way};
use crate::render::{Geometry, LineRenderer, MapCallback, Uniforms};
use crate::style;
use crate::tiles::Tiles;

mod account;
mod bench;
mod custom_imagery_ui;
mod custom_ui;
mod delete_ui;
mod draw;
mod held_input;
mod imagery_offset_ui;
mod info_ui;
mod labels;
mod lasso;
mod map_controls;
mod menu_ui;
mod multi_ui;
mod ops_ui;
mod panes;
mod qa_ui;
mod relations_ui;
mod review_ui;
mod photos_ui;
mod point_grid;
mod right_angle;
mod saved_edits;
mod select_similar;
mod sends;
mod session;
mod stacks_ui;
pub use session::SavedSession;
mod toolbar;
mod tools;
mod turns_ui;
use bench::{bench_area_tiles, bench_travel, Bench};
use draw::pin_outline;
use labels::{map_label, pin_glow, LabelCache};
pub use panes::{split_camel, Pane, ACCENT};
use crate::plugin::{ClickSlot, DrawSlot};
use eframe::egui::{self, pos2, Color32, Key, KeyboardShortcut, Modifiers, Pos2, Rect, Sense, Stroke};
use eframe::egui_wgpu;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

const LOAD_ZOOM: u32 = 16;

/// Whether the map at `center` should be drawn from a new origin. Vertices
/// are f32 metres from the origin, which zoomed in shows as pixels of error
/// some hundreds of kilometres out. Zoomed out it doesn't show, and panning
/// there would rebuild the map over and over.
fn needs_new_origin(origin: [f64; 2], center: [f64; 2], zoom: f64) -> bool {
    zoom >= f64::from(LOAD_ZOOM) && (center[0] - origin[0]).hypot(center[1] - origin[1]) > 100_000.0
}
const MAX_PARALLEL_LOADS: usize = 4;

pub(crate) enum Msg {
    Loaded { gen: u64, tile: (u32, u32), result: Result<Graph, String>, ms: u128 },
    Uploaded { gen: u64, result: Result<(i64, usize, Vec<ERef>), String> },
    /// A save through a plugin's server backend finished: the transaction
    /// id and its status.
    BackendSaved { gen: u64, result: Result<(String, String), String> },
    /// Some edited features changed on the server since they were loaded.
    Remote { gen: u64, remote: Vec<(ERef, Option<Entity>)>, nodes: Graph, gone: Vec<Id> },
    /// Browser sign-in finished: the token and the user's display name.
    SignedIn { server: usize, result: Result<(String, String), String> },
    /// A feature's OSM history came back (Info panel).
    History { key: info_ui::HistKey, result: Result<Vec<crate::osm::history::Entry>, String> },
    /// Answer to "who am I signed in as?" for a server.
    WhoAmI { server: usize, text: String },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TileLoad {
    Loading,
    Done,
    Failed(String),
}

/// How long to wait before asking for a tile again after it failed for the
/// `tries`th time, or `None` to give up: only server errors (5xx), rate
/// limits and dropped connections are worth another go, three times at
/// most, 2, 6 then 18 s apart. Reload or "Load data in view" still retries
/// any failed tile at once.
fn retry_delay(error: &str, tries: u32) -> Option<std::time::Duration> {
    const MAX_TRIES: u32 = 3;
    let status = ["answered ", "HTTP "].iter().find_map(|p| {
        let rest = &error[error.find(p)? + p.len()..];
        rest.get(..3)?.parse::<u16>().ok()
    });
    let passing = match status {
        Some(code) => code == 429 || (500..600).contains(&code),
        None => {
            let e = error.to_ascii_lowercase();
            ["timed out", "timeout", "connection", "network error", "reset by peer"].iter().any(|k| e.contains(k))
        }
    };
    (passing && tries <= MAX_TRIES).then(|| std::time::Duration::from_secs(2 * 3u64.pow(tries - 1)))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Browse,
    AddPoint,
    /// Drawing a line, or an area when `area` (closed on finish).
    DrawLine { way: Option<Id>, last: Option<Id>, area: bool },
    /// A tool a plugin provides, by its id: a click on the map goes to
    /// `Plugin::mode_click`.
    Plugin(&'static str),
    /// Measuring with the ruler: each click adds a point.
    Ruler,
    /// Moving the selection with the mouse (M, or after a paste).
    Move,
}

pub(crate) struct Drag {
    node: Id,
    before: Node,
    label: &'static str,
    /// The node was just inserted from a midpoint: insert + move undo together.
    inserted: bool,
}

/// Where a dragged node would land if let go now (iD's drag snapping).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DragTarget {
    /// Another node: they connect. `blocked` is why they can't, if so.
    Node { id: Id, blocked: Option<String> },
    /// A way's segment (between nodes `seg` and `seg + 1`), at the snapped point.
    Way { way: Id, seg: u32, at: [f64; 2] },
}

/// What a dragged node snaps to: a node over a way's segment, and nothing
/// at all while Alt (Option) is held, as in iD.
fn choose_snap(node: Option<Id>, segment: impl FnOnce() -> Option<(Id, u32, [f64; 2])>, alt: bool) -> Option<SnapPick> {
    if alt {
        return None;
    }
    match node {
        Some(id) => Some(SnapPick::Node(id)),
        None => segment().map(|(way, seg, at)| SnapPick::Way(way, seg, at)),
    }
}

enum SnapPick {
    Node(Id),
    Way(Id, u32, [f64; 2]),
}

/// Address points (dot points) show from zoom 17.
const APT_MIN_ZOOM: f64 = 17.0;

#[derive(Default)]
pub struct Options {
    pub start: (f64, f64, f64),
    pub server: usize,
    pub bench: bool,
    /// --vsync: the benchmark keeps vsync (and display-link pacing).
    pub vsync: bool,
    /// Save a PNG of the window once the start area has loaded, then exit.
    pub shot: Option<String>,
    /// Open this tag key's combo in the editor (for screenshots).
    pub combo: Option<String>,
    /// Scroll the side panel down this many points (for screenshots).
    pub scroll: Option<f32>,
    /// With --select node/N: show the turns from the road whose next node is this (for screenshots).
    pub turn_from: Option<Id>,
    /// Via ways the turn diagram follows (0 to 2).
    pub turn_via: usize,
    /// Select this feature ("way/123") once it has loaded (for screenshots).
    pub select: Option<String>,
    /// Open the feature-type picker with this search (for screenshots).
    pub search: Option<String>,
    /// Open this pane at start ("background", "data", "issues", "save", "help").
    pub pane: Option<String>,
    /// Check all loaded data in the Issues pane, not just edits.
    pub check_all: bool,
    /// Select whatever is at this lon,lat once loaded (for screenshots).
    pub pick: Option<[f64; 2]>,
    /// Feature toggles to set at start, e.g. ["address_points=on", "shop=off"].
    pub features: Vec<String>,
    /// --data FILE: custom map data (GPX, GeoJSON or KML) to show.
    pub custom_data: Option<String>,
    /// --photos: show the street-level photo layers.
    pub photos: bool,
    /// Compiled-in plugins, handed to the app at start.
    pub plugins: Vec<Box<dyn crate::plugin::Plugin>>,
    /// The state saved last time, to put back (None: start fresh and
    /// don't save, as for screenshot and benchmark runs).
    pub session: Option<SavedSession>,
}

/// A map build on a worker thread: the data revision and origin it's for,
/// and its geometry, labels and build time in ms.
pub(crate) struct BuildJob {
    rev: u64,
    origin: [f64; 2],
    handle: std::thread::JoinHandle<Built>,
}

/// A map build done on a worker: everything that looks at all the loaded
/// data, so the UI thread only swaps it in.
pub(crate) struct Built {
    geo: Geometry,
    labels: LabelCache,
    ms: f32,
    index: SpatialIndex,
    points: PointScan,
}

/// What the points pass finds in the data (see [`scan_points`]).
pub(crate) struct PointScan {
    stacks: crate::stacks::Stacks,
    /// Named areas: id, centroid, area; biggest first.
    area_labels: Vec<(Id, [f64; 2], f64)>,
    /// Shown tagged nodes: id, and true for a point (not on a way).
    tagged: Vec<(Id, bool)>,
}

/// The stacks, named areas and shown tagged nodes of the data: a pure
/// function of it and the feature filter, so it can run on a worker.
fn scan_points(store: &crate::osm::Store, features: &crate::features::Filter) -> PointScan {
    let mut area_labels = Vec::new();
    for w in store.cur.ways.values() {
        if !w.is_closed() || !w.tags.contains_key("name") || !style::is_area(&w.tags) || (w.id >= 0 && !features.way_shown(w.id, &w.tags, true)) {
            continue;
        }
        let pts: Vec<[f64; 2]> = w.nodes.iter().filter_map(|n| store.cur.nodes.get(n)).map(|n| project(n.lon, n.lat)).collect();
        if let Some((c, a)) = polygon_centroid(&pts) {
            area_labels.push((w.id, c, a));
        }
    }
    // Biggest first, so they win label space.
    area_labels.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut tagged = Vec::new();
    for n in store.cur.nodes.values() {
        if n.tags.is_empty() {
            continue;
        }
        let parents = store.parent_ways(n.id);
        if features.standalone(store, n.id) {
            if n.id < 0 || features.point_shown(&n.tags) {
                tagged.push((n.id, true));
            }
        } else if (n.id < 0 || features.point_shown(&n.tags))
            && parents.iter().any(|w| {
                // A road-node icon needs Points on and one of its ways shown
                // (iD keeps them with the road; Brisk lets Points hide them).
                store.cur.ways.get(w).is_none_or(|w| w.id < 0 || features.way_shown(w.id, &w.tags, w.is_closed()))
            })
        {
            tagged.push((n.id, false));
        }
    }
    PointScan { stacks: stacks_ui::stacks_of(store, features), area_labels, tagged }
}

/// The side panel's smallest width, in points.
const SIDE_MIN: f32 = 200.0;

/// The side panel's width before the user drags it: a third of the window,
/// from 240 to 400 points.
fn side_panel_default(window_width: f32) -> f32 {
    (window_width / 3.0).clamp(240.0, 400.0)
}

/// Milliseconds since `t`.
fn ms_since(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}

/// The address added last: its tags and the preset keys to copy.
pub(crate) struct LastAddr {
    server: usize,
    tags: Tags,
    keys: Vec<String>,
    /// The point it was read from, while that is still an unsaved edit:
    /// if undo or Clear takes it away, the memory goes too. None once the
    /// point is saved (the store is cleared then, but numbering goes on).
    source: Option<Id>,
}

pub struct App {
    /// Compiled-in plugins (see `crate::plugin`).
    pub(crate) plugins: Vec<Box<dyn crate::plugin::Plugin>>,
    /// Asks for frames on the display's refresh while something animates.
    pub(crate) pacer: crate::pacing::Pacer,
    /// The map view: centre, zoom and the projection to and from screen points.
    pub cam: Camera,
    /// The loaded map data and the edits made to it.
    pub store: Store,
    /// Where the loaded map data's coordinates start from (none until some has loaded).
    pub origin: Option<[f64; 2]>,
    /// The servers to choose from.
    pub servers: Vec<Server>,
    /// The index in `servers` of the one in use.
    pub server: usize,
    /// The server in use and its connection.
    pub api: Api,
    pub(crate) gen: u64,
    pub(crate) loaded: HashMap<(u32, u32), TileLoad>,
    /// Tiles that failed with a passing server error: how many times they
    /// have failed and when to ask again.
    pub(crate) tile_retry: HashMap<(u32, u32), (u32, Instant)>,
    pub(crate) auto_load: bool,
    pub(crate) tx: Sender<Msg>,
    pub(crate) rx: Receiver<Msg>,
    /// The imagery list and the imagery drawn.
    pub tiles: Tiles,
    pub(crate) geo: Arc<Geometry>,
    /// Bumped whenever `geo` is replaced, so the GPU re-uploads it.
    pub(crate) geo_gen: u64,
    pub(crate) last_build: Instant,
    /// While a node is dragged: its ways, drawn apart from the rest of the
    /// map and rebuilt every frame (`geo` then holds everything else).
    pub(crate) drag_scope: Option<style::Scope>,
    pub(crate) live_geo: Option<Arc<Geometry>>,
    /// Ways and points a plugin added with [`App::add_data_now`] that the
    /// full map doesn't have yet: drawn from `added_geo` until it does.
    pub(crate) added: style::Scope,
    /// What `added` draws, apart from `live_geo` (a drag's or move's copy), and its upload number.
    pub(crate) added_geo: Option<(u64, Arc<Geometry>)>,
    added_history: (usize, usize),
    /// Tagged lone nodes, drawn as pins in the overlay, with their preset.
    pub(crate) pois: Vec<(Id, Option<u32>)>,
    /// Named areas: way, label position (Mercator metres), size in m².
    pub(crate) area_labels: Vec<(Id, [f64; 2], f64)>,
    /// Tagged vertices whose preset has an icon (drawn at z17+).
    pub(crate) icon_vertices: Vec<(Id, u32)>,
    /// Points on the same spot, found when the map is rebuilt.
    pub(crate) stacks: crate::stacks::Stacks,
    pub(crate) stack_ui: stacks_ui::StackUi,
    /// The presets of the current server.
    pub presets: crate::presets::Presets,
    /// Which preset set `presets` is (`osm`, or a plugin's dataset by its
    /// name), and the others once loaded, kept for switching back.
    pub(crate) preset_kind: &'static str,
    pub(crate) other_presets: HashMap<&'static str, crate::presets::Presets>,
    /// Feature groups shown or hidden (Map features pane).
    pub features: crate::features::Filter,
    /// --pick: select what's at this lon,lat once loaded.
    pub(crate) pick: Option<[f64; 2]>,
    /// The standard imagery list, kept while a plugin shows its own.
    pub osm_tiles: Option<Tiles>,
    pub(crate) icons: crate::presets::IconCache,
    pub(crate) segs_rev: u64,
    pub(crate) build_ms: f32,
    pub(crate) index: SpatialIndex,
    /// The selected feature.
    pub selected: Option<ERef>,
    /// Two or more features picked with Shift-click (`selected` is then
    /// None): the side panel edits their shared tags together.
    pub(crate) multi: Vec<ERef>,
    /// The multi-selection side panel's text boxes.
    pub multi_edit: multi_ui::MultiEdit,
    /// The Shift-drag lasso being drawn.
    pub(crate) lasso: Option<lasso::Lasso>,
    pub(crate) hover: Option<Hit>,
    /// `--pane stack`: open the first stack's panel once there is one.
    shot_stack: bool,
    pub(crate) pointer_world: Option<[f64; 2]>,
    pub(crate) drag: Option<Drag>,
    /// What the node being dragged would connect to or join if dropped now.
    pub(crate) drag_target: Option<DragTarget>,
    /// Lock Geometry: dragging on the map never moves a
    /// point or line, it only pans.
    pub(crate) geometry_locked: bool,
    pub(crate) view_hist: tools::ViewHistory,
    pub(crate) ruler: tools::Ruler,
    /// The Measurement and History panels (⌘⇧M, ⌘⇧H).
    pub(crate) info: info_ui::InfoPanel,
    pub(crate) moving: Option<tools::Moving>,
    pub(crate) copied: Option<tools::Copied>,
    /// A background lookup's answer for the clipboard (see
    /// `take_pending_copy`): the text to copy and the status to show, or
    /// the status to show when it failed.
    pub pending_copy: Arc<std::sync::Mutex<Option<Result<(String, String), String>>>>,
    pub(crate) panning: bool,
    /// The tool in use.
    pub mode: Mode,
    /// Line drawing: the start node was made by this drawing's first click
    /// (not snapped to a node that was already there).
    pub(crate) draw_start_new: bool,
    /// The last point added with the Point tool: (server, id).
    pub(crate) last_added: Option<(usize, Id)>,
    /// The address added last, to number the next one from.
    pub(crate) last_addr: Option<LastAddr>,
    /// The feature editor's state.
    pub inspector: crate::editor::Inspector,
    /// The feature types chosen last, for the type picker.
    pub recent_presets: crate::recent_presets::RecentPresets,
    pub(crate) comment: String,
    /// The user's saved comments; `None` means the built-in ones.
    pub(crate) saved_comments: Option<Vec<String>>,
    /// A saved comment being edited in the list: its index and the text so far.
    pub(crate) editing_comment: Option<(usize, String)>,
    /// Keep the comment and sources after an upload (to split a long session into changesets).
    pub(crate) keep_upload_settings: bool,
    /// The value of the source tag added to edits.
    pub source_tag: String,
    /// Text typed into the Sources "Add…" box.
    pub(crate) source_custom: String,
    /// Turn restrictions: the junction node, the neighbour node of the chosen
    /// "from" road, and that road (None from --turn-from, which names none).
    pub(crate) turn_from: Option<(Id, Id, Option<Id>)>,
    /// The other roads along the chosen one's stretch when it was chosen.
    pub(crate) turn_beside: Vec<Id>,
    /// The ids the chosen road has gone by.
    pub(crate) turn_chosen: Vec<Id>,
    /// The diagram as fitted at the last click in it: junction, map revision
    /// after the click, centre and zoom.
    pub(crate) turn_view: Option<(Id, u64, [f64; 2], f64)>,
    /// How many via ways the turn diagram follows (0 to 2).
    pub(crate) turn_via: usize,
    pub(crate) confirm_live: bool,
    pub(crate) uploading: bool,
    /// Who the server says is signed in, or why not.
    pub whoami: Option<String>,
    /// Set while waiting for the browser sign-in; storing true cancels it.
    pub(crate) signing_in: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The status bar's text.
    pub status: String,
    /// A text box had the keys as the last frame ended (see `esc_pressed`).
    typing: bool,
    pub(crate) frame_dts: VecDeque<f32>,
    pub(crate) cpu_ms: VecDeque<f32>,
    /// This frame's CPU time per step, for the benchmark.
    pub(crate) frame_steps: Vec<(&'static str, f32)>,
    pub(crate) label_cache: std::cell::RefCell<Option<LabelCache>>,
    /// How long this frame's label cache rebuild took (0 if none), for profiling.
    pub(crate) label_build_ms: std::cell::Cell<f32>,
    /// Each way's Mercator box (min x, min y, max x, max y), for the store
    /// revision it was worked out at: lets the road signs look only at the
    /// ways in view instead of every loaded way each frame.
    pub(crate) way_boxes: std::cell::RefCell<(Option<u64>, Vec<(Id, [f64; 4])>)>,
    /// Grids over the pins, icon vertices and named areas (see `point_grid`),
    /// rebuilt when the store revision or `points_gen` changes.
    pub(crate) point_grids: std::cell::RefCell<point_grid::PointGrids>,
    /// Bumped whenever `set_points` replaces the point lists.
    pub(crate) points_gen: u64,
    /// This frame's time in each `labels::LABEL_STEPS` sub-step, for profiling.
    pub(crate) label_times: std::cell::Cell<[f32; labels::LABEL_STEPS.len()]>,
    /// The boxes this frame's labels took (and the pins and controls they
    /// kept off), for plugins drawing over them to keep clear.
    label_space: std::cell::RefCell<labels::Placed>,
    /// A map build running on a worker while data loads.
    pub(crate) build_job: Option<BuildJob>,
    /// Tiles that came in while a map build was reading the data: merging
    /// then would copy all of it, so they wait for the build to finish.
    held_tiles: Vec<((u32, u32), Graph, u128)>,
    /// The undo and redo lengths when the pointer index was last rebuilt
    /// here: a change means an edit, which rebuilds it at once.
    index_history: (usize, usize),
    /// The last worker build was already out of date: build the rest on a worker too.
    pub(crate) build_again: bool,
    /// Undo and redo depths at the last build on this thread.
    pub(crate) built_history: (usize, usize),
    pub(crate) last_frame: Instant,
    pub(crate) bench: Option<Bench>,
    pub(crate) bench_on_load: bool,
    pub(crate) bench_result: Option<String>,
    pub(crate) exit_after_bench: bool,
    pub(crate) view: Rect,
    pub(crate) bench_tiles: Vec<(u32, u32)>,
    pub(crate) shot: Option<String>,
    /// --scroll: the side panel's scroll offset, for screenshots.
    pub(crate) shot_scroll: Option<f32>,
    pub(crate) shot_requested: bool,
    pub(crate) idle_frames: u32,
    /// `--select way/1` (or `way/1,node/2` for a multi-selection), once loaded.
    pub(crate) pending_select: Option<(Vec<ERef>, Option<String>)>,
    /// What the side panel shows when nothing is selected.
    pub pane: Pane,
    pub(crate) search: String,
    /// Worldwide place search (Nominatim, or a plugin's search): the query and its
    /// results, filled by a background thread.
    pub(crate) places: Arc<std::sync::Mutex<Option<(String, Result<Vec<crate::plugin::Place>, String>)>>>,
    pub(crate) focus_search: bool,
    pub(crate) show_perf: bool,
    /// The look for a newer Brisk release (notice, Help pane).
    pub(crate) updates: crate::update_check::Checker,
    /// The map slides along when the side panel opens, closes or resizes.
    pub(crate) map_follows_panel: bool,
    /// "Show my location": the running location service, and whether the
    /// map has already been moved to the first fix.
    pub(crate) locator: Option<crate::location::Locator>,
    /// The map area on screen last frame.
    pub map_rect: Rect,
    /// --pane servers: open the server menu once (for screenshots).
    pub(crate) open_server_menu: bool,
    /// The left panel is unfolded (icon rail, option C).
    pub rail_open: bool,
    /// The side panel's width once the user has dragged it (saved with the
    /// session); until then it follows the window (see `side_panel_default`).
    pub side_width: Option<f32>,
    /// The default width last put on the panel while `side_width` is unset.
    side_asked: Option<f32>,
    /// Selection and pane last frame, to unfold or fold the panel on change.
    pub rail_prev: (Option<ERef>, Pane),
    /// The right-click menu, when open.
    pub(crate) menu: Option<menu_ui::Menu>,
    /// A delete waiting for the user's answer (see delete_ui).
    pub(crate) delete_ask: Option<delete_ui::DeleteAsk>,
    /// Set while a delete the user has answered runs, so it isn't asked again.
    pub(crate) delete_asked: bool,
    /// --pane menu: open the right-click menu on the --pick target (screenshots).
    pub(crate) menu_on_pick: bool,
    /// Screenshot runs: a real right-click (press and release) to send at
    /// this point on the next frame, to test the menu as a user opens it.
    pub(crate) fake_right_click: Option<([f64; 2], u8)>,
    /// Events waiting for the next frame (see held_input).
    held_input: Vec<egui::Event>,
    /// When the selection glow last restarted (after a move), egui seconds.
    pub(crate) glow_from: f64,
    /// Custom map data (GPX, GeoJSON or KML) from the Map data pane.
    pub(crate) custom: custom_ui::CustomLayer,
    /// The form that adds or changes the user's own imagery.
    pub(crate) imagery_form: custom_imagery_ui::ImageryForm,
    /// OpenStreetMap notes and Osmose issues (OSM only).
    pub(crate) qa: qa_ui::QaLayers,
    pub(crate) photos: photos_ui::Photos,
    /// "Original" view: the real edit store, set aside while the map shows
    /// the data as it was before the edits.
    pub(crate) original: Option<crate::osm::store::Store>,
    /// --pane original: show the original once there are edits (screenshots).
    pub(crate) original_on_load: bool,
    pub(crate) located: bool,
    pub(crate) locate_started: Instant,
    pub(crate) issues: Vec<crate::validate::Issue>,
    /// What Save checks: the issues of the edit itself (the "My edits"
    /// scope, which also covers neighbouring roads the edit affects), even
    /// while Issues lists everything loaded.
    pub(crate) save_issues: Vec<crate::validate::Issue>,
    /// The store revision the issues were last worked out for; set to
    /// `u64::MAX` to check again.
    pub issues_rev: u64,
    /// The camera (centre, zoom) last frame and when it last changed: the
    /// checks wait for the map to be still, so panning over new data stays
    /// smooth (they look at every loaded feature).
    view_moved: ([f64; 2], f64, Instant),
    /// Preset matches of unedited loaded nodes, by (id, version, as a
    /// point), for the presets' country and size they were made with:
    /// loaded data doesn't change, and matching every tagged node after
    /// each map build grew slow with lots loaded.
    point_matches: (Option<&'static str>, usize, HashMap<(Id, u32, usize, bool), Option<u32>>),
    pub(crate) issue_scope: crate::validate::Scope,
    /// The issue last clicked in the Issues pane, ringed on the map.
    pub(crate) focus_issue: Option<[f64; 2]>,
    /// Role boxes being typed in: (relation, member index) -> text.
    pub(crate) role_buf: HashMap<(Id, usize), String>,
    /// Edits that clash with newer server changes, waiting for a decision.
    pub(crate) conflicts: Vec<Conflict>,
    pub(crate) deprecated: crate::upgrade::Deprecated,
    /// Tag upgrades for features in the Issues list.
    pub(crate) outdated: HashMap<ERef, crate::upgrade::Upgrade>,
    /// Saving the session (see session.rs): on, what was last written,
    /// and when it was last checked.
    pub(crate) session_on: bool,
    pub(crate) session_saved: Option<SavedSession>,
    pub(crate) session_checked: Instant,
    /// Unsaved edits kept on disk across a crash or quit (saved_edits.rs).
    pub(crate) kept: saved_edits::KeptEdits,
    /// Notes and the like being sent, which a quit waits for.
    sends: sends::Sends,
    /// For `on_exit`, which is given none.
    ctx: egui::Context,
}

pub(crate) struct Conflict {
    r: ERef,
    reasons: Vec<String>,
    remote: Option<Entity>,
}

impl App {
    /// The session as last loaded or saved, if one is in use.
    pub fn saved_session(&self) -> Option<&SavedSession> {
        self.session_saved.as_ref()
    }

    /// Brisk is quitting: waits for the upload under way and for what else
    /// is being sent, all until the one `until`. Returns the names of the
    /// sends that didn't finish.
    fn finish_sending(&mut self, until: Instant) -> Vec<&'static str> {
        // An upload under way may still go through.
        if self.uploading {
            match saved_edits::wait_for_upload(&self.rx, self.gen, until) {
                Some(Ok(())) => {
                    self.uploading = false;
                    self.kept.uploaded();
                }
                Some(Err(e)) => {
                    // There is no window left to say it in.
                    eprintln!("The last upload failed: {e}");
                    self.uploading = false;
                    self.kept.upload_failed(&e, self.original.as_mut().unwrap_or(&mut self.store));
                    self.write_kept(true);
                }
                // The file says so already.
                None => eprintln!("{}", saved_edits::unanswered()),
            }
        }
        self.sends.finish(until)
    }

    /// Runs `f` on each plugin with `&mut App`. The plugins are taken out of
    /// the app for the duration, so a hook sees no plugins on `app` itself.
    /// Whether BRISK_PROF is set (read once). Plugins check this before
    /// timing their own steps.
    pub fn prof_on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("BRISK_PROF").is_some())
    }

    /// Adds a named step (milliseconds) to this frame's BRISK_PROF line.
    pub fn prof(&mut self, name: &'static str, ms: f32) {
        self.frame_steps.push((name, ms));
    }

    /// `with_plugins`, timed as a step of this name.
    fn with_plugins_timed(&mut self, name: &'static str, f: impl FnMut(&mut dyn crate::plugin::Plugin, &mut App)) {
        let t = Instant::now();
        self.with_plugins(f);
        self.frame_steps.push((name, ms_since(t)));
    }

    pub fn with_plugins(&mut self, mut f: impl FnMut(&mut dyn crate::plugin::Plugin, &mut App)) {
        let mut plugins = std::mem::take(&mut self.plugins);
        for p in plugins.iter_mut() {
            f(p.as_mut(), self);
        }
        // Keep any plugin a hook added meanwhile.
        plugins.append(&mut self.plugins);
        self.plugins = plugins;
    }

    pub fn new(cc: &eframe::CreationContext<'_>, mut opts: Options) -> Self {
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            LineRenderer::install(rs);
        }
        // Solid scroll bars take their own space, so a bar never sits over
        // buttons at the right edge of a panel (egui's default floats it).
        cc.egui_ctx.all_styles_mut(|s| s.spacing.scroll = egui::style::ScrollStyle::solid());
        // Names in Arabic, Hebrew, CJK… need the system's fonts behind egui's.
        crate::fonts::install(&cc.egui_ctx);
        let servers = load_servers();
        let server = opts.server.min(servers.len() - 1);
        let api = Api::new(servers[server].clone());
        if let Some(b) = &api.backend {
            b.warm_up();
        }
        let (tx, rx) = channel();
        let (lon, lat, zoom) = opts.start;
        // `--pane` names one of the plugins' panes?
        let plugin_pane = opts.pane.as_deref().and_then(|n| opts.plugins.iter().flat_map(|p| p.panes()).find(|s| s.id == n)).map(|s| s.id);
        let mut app = Self {
            cam: Camera::new(lon, lat, zoom),
            store: Store::new(),
            origin: None,
            servers,
            server,
            api,
            gen: 0,
            loaded: HashMap::new(),
            tile_retry: HashMap::new(),
            auto_load: true,
            tx,
            rx,
            tiles: Tiles::new(&cc.egui_ctx),
            geo: Arc::new(Geometry::default()),
            geo_gen: 0,
            last_build: Instant::now(),
            drag_scope: None,
            live_geo: None,
            added: style::Scope { live: true, ..Default::default() },
            added_geo: None,
            added_history: (0, 0),
            pois: Vec::new(),
            area_labels: Vec::new(),
            icon_vertices: Vec::new(),
            stacks: Default::default(),
            stack_ui: Default::default(),
            presets: crate::presets::Presets::load(),
            icons: Default::default(),
            segs_rev: u64::MAX,
            build_ms: 0.0,
            index: SpatialIndex::default(),
            selected: None,
            multi: Vec::new(),
            multi_edit: Default::default(),
            lasso: None,
            hover: None,
            pointer_world: None,
            drag: None,
            drag_target: None,
            geometry_locked: false,
            view_hist: Default::default(),
            ruler: Default::default(),
            info: Default::default(),
            moving: None,
            copied: None,
            pending_copy: Default::default(),
            panning: false,
            mode: Mode::Browse,
            draw_start_new: false,
            last_added: None,
            last_addr: None,
            recent_presets: Default::default(),
            inspector: {
                let mut i = crate::editor::Inspector::default();
                i.open_combo = opts.combo.clone();
                i
            },
            pane: match opts.pane.as_deref() {
                Some("background") => Pane::Background,
                Some("data") => Pane::MapData,
                Some("features") => Pane::Features,
                Some("issues") => Pane::Issues,
                Some("save") => Pane::Save,
                Some("help") => Pane::Help,
                _ => plugin_pane.map_or(Pane::Start, Pane::Plugin),
            },
            open_server_menu: opts.pane.as_deref() == Some("servers"),
            shot_stack: opts.pane.as_deref() == Some("stack"),
            // A feature picked on the command line is shown in the panel.
            rail_open: opts.select.is_some() || opts.pane.as_deref().is_some_and(|p| !matches!(p, "servers" | "menu" | "original")),
            side_width: None,
            side_asked: None,
            rail_prev: (None, Pane::Start),
            search: String::new(),
            places: Default::default(),
            focus_search: false,
            show_perf: false,
            updates: crate::update_check::Checker::new(!opts.bench && opts.shot.is_none()),
            map_follows_panel: true,
            locator: None,
            map_rect: Rect::NOTHING,
            menu: None,
            delete_ask: None,
            delete_asked: false,
            original: None,
            original_on_load: opts.pane.as_deref() == Some("original"),
            menu_on_pick: opts.pane.as_deref() == Some("menu"),
            fake_right_click: None,
            held_input: Vec::new(),
            glow_from: 0.0,
            custom: custom_ui::CustomLayer::default(),
            imagery_form: Default::default(),
            qa: Default::default(),
            photos: photos_ui::Photos::default(),
            located: false,
            locate_started: Instant::now(),
            issues: Vec::new(),
            save_issues: Vec::new(),
            issues_rev: u64::MAX,
            view_moved: ([0.0; 2], 0.0, Instant::now()),
            point_matches: Default::default(),
            issue_scope: if opts.check_all { crate::validate::Scope::Everything } else { crate::validate::Scope::Edited },
            focus_issue: None,
            role_buf: HashMap::new(),
            conflicts: Vec::new(),
            deprecated: crate::upgrade::Deprecated::load(),
            outdated: HashMap::new(),
            shot_scroll: opts.scroll,
            pending_select: opts.select.as_deref().and_then(|s| {
                let refs: Option<Vec<ERef>> = s
                    .split(',')
                    .map(|one| {
                        let (k, id) = one.trim().split_once('/')?;
                        Some(ERef { kind: Kind::parse(k)?, id: id.parse().ok()? })
                    })
                    .collect();
                Some((refs?, opts.search.clone()))
            }),
            comment: String::new(),
            saved_comments: None,
            editing_comment: None,
            keep_upload_settings: false,
            source_tag: String::new(),
            source_custom: String::new(),
            turn_from: opts.turn_from.and_then(|nb| opts.select.as_deref()?.strip_prefix("node/")?.parse().ok().map(|n| (n, nb, None))),
            turn_beside: Vec::new(),
            turn_chosen: Vec::new(),
            turn_view: None,
            turn_via: opts.turn_via,
            confirm_live: false,
            uploading: false,
            whoami: None,
            signing_in: None,
            status: "Ready".into(),
            typing: false,
            frame_dts: VecDeque::new(),
            cpu_ms: VecDeque::new(),
            frame_steps: Vec::new(),
            label_cache: Default::default(),
            label_build_ms: Default::default(),
            way_boxes: Default::default(),
            point_grids: Default::default(),
            points_gen: 0,
            label_times: Default::default(),
            label_space: Default::default(),
            build_job: None,
            held_tiles: Vec::new(),
            index_history: (0, 0),
            build_again: false,
            built_history: (0, 0),
            last_frame: Instant::now(),
            // A --bench without --vsync measures how fast frames can be drawn,
            // so nothing paces it to the display.
            pacer: crate::pacing::Pacer::new(cc, !opts.bench || opts.vsync),
            bench: None,
            bench_on_load: opts.bench,
            bench_result: None,
            exit_after_bench: opts.bench,
            view: Rect::NOTHING,
            shot: opts.shot.clone(),
            shot_requested: false,
            idle_frames: 0,
            bench_tiles: if opts.bench && !bench_travel() { bench_area_tiles(lon, lat) } else { Vec::new() },
            preset_kind: crate::features::OSM_NAME,
            other_presets: HashMap::new(),
            features: crate::features::Filter::default(),
            pick: opts.pick,
            osm_tiles: None,
            session_on: opts.session.is_some(),
            session_saved: None,
            session_checked: Instant::now(),
            plugins: std::mem::take(&mut opts.plugins),
            kept: saved_edits::KeptEdits::new(!opts.bench && opts.shot.is_none()),
            sends: Default::default(),
            ctx: cc.egui_ctx.clone(),
        };
        app.with_plugins(|p, app| p.start(app));
        app.sync_mode();
        if let Some(saved) = &opts.session {
            let (cli_pane, cli_rail) = (app.pane, app.rail_open);
            app.restore_session(saved);
            app.session_saved = Some(saved.clone());
            // Options given on the command line win over the saved state.
            if opts.check_all {
                app.issue_scope = crate::validate::Scope::Everything;
            }
            if opts.pane.is_some() {
                (app.pane, app.rail_open) = (cli_pane, cli_rail);
            }
            if let Some(src) = saved.custom_data.clone().filter(|_| opts.custom_data.is_none()) {
                app.custom.show = saved.custom_data_show.unwrap_or(true);
                // Kept even if this load fails (e.g. offline), so the next
                // save doesn't forget it; only Remove clears it.
                app.custom.source = Some(src.clone());
                app.custom.load(&cc.egui_ctx, src, false);
            }
            app.photos.show = saved.street_photos.unwrap_or_default();
        }
        // Demo mode never opens on a plugin's pane, saved or asked for.
        app.demo_pane();
        if opts.photos {
            app.photos.show = [true; 2];
        }
        if let Some(src) = opts.custom_data.clone() {
            app.custom.load(&cc.egui_ctx, src, true);
        }
        for f in &opts.features {
            let (k, v) = f.split_once('=').unwrap_or((f.as_str(), "on"));
            if let Some(g) = app.features.groups().iter().find(|g| g.key == k) {
                app.features.set(g.key, v != "off");
            } else {
                eprintln!("unknown feature group {k}");
            }
        }
        app
    }

    /// Switches presets and feature toggles between OSM and a plugin's
    /// datasets to match the current server.
    pub(crate) fn sync_mode(&mut self) {
        self.with_plugins(|p, app| p.server_changed(app));
        let server = self.server_info();
        let dataset = self.plugins.iter().find_map(|p| p.dataset(server));
        let name = dataset.as_ref().map_or(crate::features::OSM_NAME, |d| d.name());
        let changed = name != self.features.name();
        if changed {
            self.features.set_dataset(dataset.clone());
            if self.selected.is_some_and(|r| !self.ref_shown(r)) {
                self.deselect();
            }
            self.redraw_roads();
        }
        if name != self.preset_kind {
            let next = self.other_presets.remove(name).unwrap_or_else(|| {
                // A plugin's presets borrow icons from the OSM set by tags:
                // give them that set, not whichever is current.
                let loaded;
                let osm = if self.preset_kind == crate::features::OSM_NAME {
                    &self.presets
                } else {
                    match self.other_presets.get(crate::features::OSM_NAME) {
                        Some(p) => p,
                        None => {
                            loaded = crate::presets::Presets::load();
                            &loaded
                        }
                    }
                };
                match &dataset {
                    Some(d) => d.presets(osm),
                    None => crate::presets::Presets::load(),
                }
            });
            let old = std::mem::replace(&mut self.presets, next);
            self.other_presets.insert(std::mem::replace(&mut self.preset_kind, name), old);
        }
        if !changed {
            return;
        }
        if !self.server_info().supports(Feature::DrawAreas) && matches!(self.mode, Mode::DrawLine { area: true, .. }) {
            self.mode = Mode::Browse;
        }
        self.redraw_roads();
    }

    /// The data of the server in use, if a plugin has a say over how it is
    /// edited (see [`crate::dataset::Dataset`]).
    pub fn dataset(&self) -> Option<&Arc<dyn crate::dataset::Dataset>> {
        self.features.dataset()
    }

    /// The server in use.
    pub fn server_info(&self) -> &Server {
        &self.servers[self.server]
    }

    // ------------------------------------------------------------ loading

    /// The first and last load tile in view, across and down.
    fn load_tile_range(&self, rect: Rect) -> ((u32, u32), (u32, u32)) {
        let (a, b, c, d) = self.cam.bbox(rect);
        let (x0, y1) = lonlat_to_tile(a, b, LOAD_ZOOM);
        let (x1, y0) = lonlat_to_tile(c, d, LOAD_ZOOM);
        ((x0, x1), (y0, y1))
    }

    /// How many tiles [`Self::visible_load_tiles`] would list. Zoomed out
    /// that is billions, so ask this first.
    fn visible_load_tile_count(&self, rect: Rect) -> u64 {
        let ((x0, x1), (y0, y1)) = self.load_tile_range(rect);
        let span = |a: u32, b: u32| (u64::from(b) + 1).saturating_sub(u64::from(a));
        span(x0, x1) * span(y0, y1)
    }

    fn visible_load_tiles(&self, rect: Rect) -> Vec<(u32, u32)> {
        let ((x0, x1), (y0, y1)) = self.load_tile_range(rect);
        let mut out = Vec::new();
        for x in x0..=x1 {
            for y in y0..=y1 {
                out.push((x, y));
            }
        }
        // Centre first.
        let (cx, cy) = ((x0 + x1) as f64 / 2.0, (y0 + y1) as f64 / 2.0);
        out.sort_by(|p, q| {
            let dp = (p.0 as f64 - cx).powi(2) + (p.1 as f64 - cy).powi(2);
            let dq = (q.0 as f64 - cx).powi(2) + (q.1 as f64 - cy).powi(2);
            dp.partial_cmp(&dq).unwrap()
        });
        out
    }

    fn request_loads(&mut self, ctx: &egui::Context, tiles: Vec<(u32, u32)>) {
        let mut in_flight = self.loaded.values().filter(|s| **s == TileLoad::Loading).count();
        for t in tiles {
            if in_flight >= MAX_PARALLEL_LOADS {
                break;
            }
            match self.loaded.get(&t) {
                None => {}
                Some(TileLoad::Failed(_)) if self.tile_retry.get(&t).is_some_and(|(_, at)| Instant::now() >= *at) => {}
                Some(_) => continue,
            }
            self.loaded.insert(t, TileLoad::Loading);
            in_flight += 1;
            let api = self.api.clone();
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            let gen = self.gen;
            std::thread::spawn(move || {
                let t0 = Instant::now();
                let result = api.map(tile_lonlat_bbox(LOAD_ZOOM, t.0, t.1)).map_err(|e| e.to_string());
                let _ = tx.send(Msg::Loaded { gen, tile: t, result, ms: t0.elapsed().as_millis() });
                crate::pacing::wake(&ctx);
            });
        }
    }

    /// Merges a loaded tile into the data.
    fn merge_tile(&mut self, tile: (u32, u32), g: Graph, ms: u128) {
        if self.origin.is_none() {
            self.origin = Some(self.cam.center);
        }
        if let Some(real) = self.original.as_mut() {
            real.merge_loaded(g.clone());
        }
        let n = self.store.merge_loaded(g);
        self.loaded.insert(tile, TileLoad::Done);
        self.tile_retry.remove(&tile);
        self.status = format!("Loaded tile {tile:?}: {n} new entities in {ms} ms");
    }

    /// Adds a small amount of data (what a plugin read for one feature) and
    /// shows it at once: it is drawn and can be picked in this frame's
    /// paint, not when the background map build and tile loads go quiet.
    /// What was there already is left as it is. Returns how many entities
    /// were new. Meant for a few features; tiles still go through the
    /// normal path.
    pub fn add_data_now(&mut self, g: Graph) -> usize {
        let (ways, nodes): (Vec<Id>, Vec<Id>) = (g.ways.keys().copied().collect(), g.nodes.keys().copied().collect());
        if let Some(real) = self.original.as_mut() {
            real.merge_loaded(g.clone());
        }
        let n = self.store.merge_loaded(g);
        if n == 0 || self.origin.is_none() {
            return n;
        }
        // Drawn: the new ways (and the points among them) apart from the main map.
        self.added.ways.extend(ways.into_iter().filter(|w| self.store.cur.ways.contains_key(w)));
        self.added.nodes.extend(nodes.into_iter().filter(|n| self.store.parent_ways(*n).is_empty()));
        self.refresh_added();
        // Picked: the index has them now, as after an edit.
        if self.drag.is_none() && self.moving.is_none() && self.index.revision != self.store.revision {
            self.index.rebuild(&self.store);
        }
        n
    }

    /// Draws what [`Self::add_data_now`] added, in a copy of its own next to
    /// the main map and a drag's copy. What a drag or Move is carrying is
    /// left out (its copy wins).
    fn refresh_added(&mut self) {
        let Some(origin) = self.origin else { return };
        self.added_history = (self.store.undo.len(), self.store.redo.len());
        let mut scope = self.added.clone();
        if let Some(d) = &self.drag_scope {
            scope.ways.retain(|w| !d.ways.contains(w));
            scope.nodes.retain(|n| !d.nodes.contains(n));
        }
        if scope.ways.is_empty() && scope.nodes.is_empty() {
            self.added_geo = None;
            return;
        }
        let gen = self.added_geo.as_ref().map_or(1, |(g, _)| g + 1);
        self.added_geo = Some((gen, Arc::new(style::build_scoped(&self.store, origin, &self.features, &scope))));
    }

    /// The added data is done: the full map has it.
    fn clear_added(&mut self) {
        self.added.ways.clear();
        self.added.nodes.clear();
        self.added_geo = None;
    }

    /// Clears what the next changeset starts from, unless the user ticked "keep".
    /// (The sources are never cleared by an upload, so only the comment goes.)
    fn after_upload_reset(&mut self) {
        if !self.keep_upload_settings {
            self.comment.clear();
        }
    }

    /// Takes the built map off the screen, for data with a new origin: the
    /// old one would be drawn from there until the new build lands.
    fn drop_drawn(&mut self) {
        self.geo_gen += 1;
        // Freed on another thread, as when a build is swapped in.
        let old = std::mem::take(&mut self.geo);
        std::thread::spawn(move || drop(old));
        self.live_geo = None;
        // The pins and names with it.
        self.set_points(PointScan { stacks: Default::default(), area_labels: Vec::new(), tagged: Vec::new() });
    }

    fn reset_data(&mut self) {
        // A move in progress is put back before the store is cleared or swapped.
        self.finish_move(false);
        // A delete still waiting for its answer was about the old data.
        self.delete_ask = None;
        // The safety tick was for saving to the server as it was.
        self.confirm_live = false;
        self.gen += 1;
        self.held_tiles.clear();
        // Conflicts are about the old data.
        self.conflicts.clear();
        // Keep the last address placed: its temporary node goes with the store.
        // An address whose point was undone is dropped first, then what's
        // left is no longer tied to a node.
        self.remember_last_address();
        if self.last_addr.as_ref().and_then(|l| l.source).is_some_and(|id| !self.store.cur.nodes.contains_key(&id)) {
            self.last_addr = None;
        }
        if let Some(l) = &mut self.last_addr {
            l.source = None;
        }
        self.store.clear();
        // A worker's build is of the old data.
        self.build_job = None;
        self.clear_added();
        self.index = SpatialIndex::default();
        self.loaded.clear();
        self.tile_retry.clear();
        self.deselect();
        self.hover = None;
        self.drag = None;
        self.mode = Mode::Browse;
        self.inspector.reset();
        // Stacks are of the old data too.
        self.stacks = Default::default();
        self.stack_ui = Default::default();
        // A reload may bring a node back changed under the same version
        // (some servers have none), so the matches are made again.
        self.point_matches = Default::default();
    }

    /// Reads the map data again with the server's current settings (a
    /// plugin may have changed what it asks for), keeping the view. Refused,
    /// returning false, while there are edits.
    pub fn reload_tiles(&mut self) -> bool {
        if self.dirty() {
            return false;
        }
        self.reset_data();
        true
    }

    /// Reloads the map data from the server, keeping the view. Refused
    /// while there are edits, so nothing unsaved is thrown away.
    pub(super) fn refresh_data(&mut self) {
        if self.dirty() {
            self.status = "Save or undo your edits before refreshing the data".into();
            return;
        }
        if let Some(b) = &self.api.backend {
            b.refresh();
        }
        self.with_plugins(|p, app| p.refreshed(app));
        self.reset_data();
        self.status = "Refreshing map data from the server…".into();
    }

    fn poll_messages(&mut self) {
        if self.build_job.is_none() {
            for (tile, g, ms) in std::mem::take(&mut self.held_tiles) {
                self.merge_tile(tile, g, ms);
            }
        }
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Loaded { gen, tile, result, ms } => {
                    if gen != self.gen {
                        continue;
                    }
                    match result {
                        // The build's snapshot shares the data, so a merge
                        // now would copy all of it: wait for the build.
                        Ok(g) if self.build_job.is_some() => self.held_tiles.push((tile, g, ms)),
                        Ok(g) => self.merge_tile(tile, g, ms),
                        Err(e) => {
                            let tries = self.tile_retry.get(&tile).map_or(0, |(n, _)| *n) + 1;
                            match retry_delay(&e, tries) {
                                Some(wait) => {
                                    self.status = format!("Load failed for tile {tile:?}, trying again in {} s: {e}", wait.as_secs());
                                    self.tile_retry.insert(tile, (tries, Instant::now() + wait));
                                }
                                None => {
                                    self.status = format!("Load failed for tile {tile:?}: {e}");
                                    self.tile_retry.remove(&tile);
                                }
                            }
                            self.loaded.insert(tile, TileLoad::Failed(e));
                        }
                    }
                }
                Msg::Remote { gen, remote, nodes, gone } => {
                    if gen != self.gen {
                        continue;
                    }
                    self.uploading = false;
                    self.merge_remote(remote, nodes, gone);
                }
                Msg::History { key, result } => self.history_arrived(key, result),
                Msg::WhoAmI { server, text } => {
                    if server == self.server {
                        self.whoami = Some(text);
                    }
                }
                Msg::SignedIn { server, result } => {
                    // Cancel pressed after the browser answered (during the
                    // token exchange or the who-am-I check): drop the result.
                    let cancelled = self.signing_in.take().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
                    let result = if cancelled { Err("sign-in cancelled".to_string()) } else { result };
                    match result {
                        Ok((token, name)) => {
                            let url = self.servers[server].url.clone();
                            let save_error = crate::osm::oauth::store_token(&url, Some(&token)).err();
                            let s = &mut self.servers[server];
                            s.token = Some(token);
                            s.token_from_brisk = true;
                            if server == self.server {
                                self.api = Api::new(self.servers[server].clone());
                                self.whoami = Some(format!("Signed in as {name}"));
                            }
                            let signed_in = format!("Signed in to {} as {name}", self.servers[server].name);
                            // Keep the save failure visible: the sign-in then
                            // only lasts until Brisk is closed.
                            self.status = match save_error {
                                Some(e) => format!("{signed_in}, but could not save the sign-in, so it will be lost when Brisk closes: {e}"),
                                None => signed_in,
                            };
                        }
                        Err(e) => {
                            self.whoami = Some(format!("Not signed in: {e}"));
                            self.status = format!("Sign-in failed: {e}");
                        }
                    }
                }
                Msg::Uploaded { gen, result } => {
                    if gen != self.gen {
                        continue;
                    }
                    self.uploading = false;
                    match result {
                        Ok((cs, n, skipped)) => {
                            self.status = format!(
                                "Uploaded changeset {cs} ({n} elements) to {}. Reloading from the server to read it back.",
                                self.server_info().name
                            );
                            // The server keeps a deleted feature that something
                            // else now uses; say so rather than report success.
                            if !skipped.is_empty() {
                                let list: Vec<String> = skipped.iter().take(5).map(|r| r.to_string()).collect();
                                self.status.push_str(&format!(
                                    " Not deleted, as the server says {} still in use: {}{}.",
                                    if skipped.len() == 1 { "it is" } else { "they are" },
                                    list.join(", "),
                                    if skipped.len() > 5 { format!(" and {} more", skipped.len() - 5) } else { String::new() }
                                ));
                            }
                            self.kept.uploaded();
                            self.after_upload_reset();
                            self.confirm_live = false;
                            self.reset_data();
                        }
                        Err(e) => {
                            self.kept.upload_failed(&e, self.original.as_mut().unwrap_or(&mut self.store));
                            self.status = format!("Upload failed (edits kept): {e}");
                        }
                    }
                }
                Msg::BackendSaved { gen, result } => {
                    if gen != self.gen {
                        continue;
                    }
                    self.uploading = false;
                    match result {
                        Ok((tx, status)) => {
                            let server = self.server_info().clone();
                            self.status = match server.backend() {
                                Some(b) => b.saved_message(&server, &tx, &status),
                                None => format!("Saved to {}: {tx} {status}", server.name),
                            };
                            self.kept.uploaded();
                            self.after_upload_reset();
                            self.confirm_live = false;
                            self.reset_data();
                            self.deselect();
                            self.with_plugins(|p, app| p.saved(app));
                        }
                        Err(e) => {
                            self.kept.upload_failed(&e, self.original.as_mut().unwrap_or(&mut self.store));
                            self.status = format!("Save failed (edits kept): {e}");
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ picking

    fn tol(&self) -> f64 {
        8.0 / self.cam.scale()
    }

    /// Everything selected: the one feature, or the multi-selection.
    fn selection(&self) -> Vec<ERef> {
        match self.selected {
            Some(r) => vec![r],
            None => self.multi.clone(),
        }
    }

    fn selected_way(&self) -> Option<Id> {
        match self.selected {
            Some(ERef { kind: Kind::Way, id }) => Some(id),
            _ => None,
        }
    }

    /// Is this way drawn (not in a hidden feature group)?
    fn way_shown(&self, id: Id) -> bool {
        // New features always show, so their group can't hide your own work.
        id < 0
            || (!self.geo.hidden_ways.contains(&id)
                && self.store.cur.ways.get(&id).is_none_or(|w| self.features.way_shown(w.id, &w.tags, w.is_closed())))
    }

    /// Has data loaded all around this point (Mercator metres)? Checks that
    /// follow the road network only trust what's well inside loaded tiles.
    /// Runs the checks over the loaded data: the issues list and the
    /// issues that block Save.
    pub(super) fn run_checks(&mut self) {
        // A plugin may check its own data in place of the editor's checks.
        let run = |app: &Self, scope| {
            app.plugins.iter().find_map(|p| p.validate(app, scope)).unwrap_or_else(|| crate::validate::validate(&app.store, scope))
        };
        let t = Instant::now();
        self.issues = run(self, self.issue_scope);
        self.frame_steps.push(("p-issues", ms_since(t)));
        if self.dataset().is_none_or(|d| d.outdated_tags()) {
            self.add_outdated_issues();
        }
        // What the plugins add (warnings on edited ways, so they reach
        // the Save list through the edited-feature pass).
        let t = Instant::now();
        let extra: Vec<crate::validate::Issue> = self.plugins.iter().flat_map(|p| p.extra_issues(self)).collect();
        self.frame_steps.push(("p-extra-issues", ms_since(t)));
        self.issues.extend(extra);
        self.save_issues = if self.issue_scope == crate::validate::Scope::Edited {
            self.issues.clone()
        } else {
            // Errors an edit causes on an untouched neighbour (e.g. a
            // graveyard on the approach road) must still block Save, so
            // use the edited-scope run, plus anything else listed on an
            // edited feature (outdated tags).
            let mut v = run(self, crate::validate::Scope::Edited);
            let edited: std::collections::HashSet<ERef> = self.store.diff().iter().map(|c| c.entity.eref()).collect();
            for i in &self.issues {
                if edited.contains(&i.entity) && !v.iter().any(|o| o.entity == i.entity && o.kind == i.kind) {
                    v.push(i.clone());
                }
            }
            v
        };
        self.issues_rev = self.store.revision;
    }

    /// The ways whose box meets the map view (`rect`, plus `margin` points),
    /// from boxes kept per store revision: for drawing that would otherwise
    /// look at every loaded way each frame.
    pub fn ways_in_view(&self, rect: Rect, margin: f32) -> Vec<Id> {
        let mut boxes = self.way_boxes.borrow_mut();
        if boxes.0 != Some(self.store.revision) {
            let list = self
                .store
                .cur
                .ways
                .values()
                .filter_map(|w| {
                    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
                    for p in w.nodes.iter().filter_map(|n| self.node_world(*n)) {
                        b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
                    }
                    (b[0] <= b[2]).then_some((w.id, b))
                })
                .collect();
            *boxes = (Some(self.store.revision), list);
        }
        let r = rect.expand(margin);
        let tl = self.cam.to_world(r.left_top(), rect);
        let br = self.cam.to_world(r.right_bottom(), rect);
        let (x0, x1, y0, y1) = (tl[0].min(br[0]), tl[0].max(br[0]), tl[1].min(br[1]), tl[1].max(br[1]));
        boxes.1.iter().filter(|(_, b)| b[0] <= x1 && b[2] >= x0 && b[1] <= y1 && b[3] >= y0).map(|(id, _)| *id).collect()
    }

    pub fn loaded_around(&self, p: [f64; 2]) -> bool {
        // About 80 m on the ground at UK latitudes.
        const M: f64 = 130.0;
        [[0.0, 0.0], [M, 0.0], [-M, 0.0], [0.0, M], [0.0, -M], [M, M], [M, -M], [-M, M], [-M, -M]].iter().all(|d| {
            let (lon, lat) = crate::geo::unproject([p[0] + d[0], p[1] + d[1]]);
            let t = crate::geo::lonlat_to_tile(lon, lat, LOAD_ZOOM);
            matches!(self.loaded.get(&t), Some(TileLoad::Done))
        })
    }

    /// Is this feature drawn?
    pub(crate) fn ref_shown(&self, r: ERef) -> bool {
        match r.kind {
            crate::osm::Kind::Node => self.node_shown(r.id),
            crate::osm::Kind::Way => self.way_shown(r.id),
            crate::osm::Kind::Relation => true,
        }
    }

    /// Is this node drawn: a shown point, or a vertex of a shown way?
    fn node_shown(&self, id: Id) -> bool {
        let pw = self.store.parent_ways(id);
        if self.features.standalone(&self.store, id) {
            // Address Points only show (and can only be picked) from z17.
            if self.cam.zoom < APT_MIN_ZOOM && self.store.cur.nodes.get(&id).is_some_and(|n| self.is_dot_point(&n.tags)) {
                return false;
            }
            return id < 0 || self.store.cur.nodes.get(&id).is_none_or(|n| self.features.point_shown(&n.tags));
        }
        pw.iter().any(|w| self.way_shown(*w))
    }

    /// A vertex that only shapes a road: one parent way, not that way's
    /// first or last node, and no tags. Everything else (junctions, way ends,
    /// tagged vertices, lone points) is a main node.
    fn shape_vertex(&self, id: Id) -> bool {
        let pw = self.store.parent_ways(id);
        let [w] = pw else { return false };
        if self.store.cur.nodes.get(&id).is_none_or(|n| !n.tags.is_empty()) {
            return false;
        }
        self.store.cur.ways.get(w).is_some_and(|way| way.nodes.first() != Some(&id) && way.nodes.last() != Some(&id))
    }

    /// Is a shape vertex open to the pointer: the node itself, its way, or
    /// another vertex of its way is selected? So after picking one vertex
    /// you can go straight on to its neighbours.
    fn shape_open(&self, id: Id) -> bool {
        if self.selected == Some(ERef::node(id)) {
            return true;
        }
        let sel_node = self.selected.filter(|r| r.kind == Kind::Node).map(|r| r.id);
        self.store.parent_ways(id).iter().any(|w| {
            Some(*w) == self.selected_way() || sel_node.is_some_and(|n| self.store.parent_ways(n).contains(w))
        })
    }

    /// Nodes the pointer can grab: main nodes (junctions, way ends, tagged
    /// vertices, points) and shape vertices once their road is open (see
    /// [`Self::shape_open`]). Until then a click on a road picks the road.
    fn grabbable(&self, id: Id) -> bool {
        !self.shape_vertex(id) || self.shape_open(id)
    }

    /// Nodes a press-and-drag moves. Anything else pans, so a pan that
    /// starts on a road when zoomed out never drags its vertices by
    /// accident: there only the selected node, the selected way's vertices
    /// and lone points move. From z18 any shown main node moves straight
    /// away, as in iD; a shape vertex only once its road is open (see
    /// [`Self::shape_open`]).
    /// Hidden features (Map features toggles) can never be grabbed.
    fn draggable(&self, id: Id) -> bool {
        if !self.node_shown(id) || self.read_only_why(ERef::node(id)).is_some() {
            return false;
        }
        if self.features.dataset().is_some_and(|d| d.drag_blocked(&self.store, id).is_some()) {
            return false;
        }
        if self.only_reference(id) {
            return false;
        }
        if self.shape_vertex(id) {
            return self.shape_open(id);
        }
        if self.cam.zoom >= 18.0 || self.selected == Some(ERef::node(id)) || self.features.standalone(&self.store, id) {
            return true;
        }
        self.selected_way().is_some_and(|w| self.store.parent_ways(id).contains(&w))
    }

    /// A way the dataset draws for reference only (see
    /// [`crate::dataset::Dataset::reference_only`]): it can't be selected,
    /// and its nodes can't be picked or moved.
    fn reference_way(&self, id: Id) -> bool {
        let Some(d) = self.features.dataset() else { return false };
        self.store.cur.ways.get(&id).is_some_and(|w| d.reference_only(&w.tags))
    }

    /// A node that is only a vertex of reference-only ways.
    fn only_reference(&self, id: Id) -> bool {
        if self.features.dataset().is_none() {
            return false;
        }
        let pw = self.store.parent_ways(id);
        !pw.is_empty() && pw.iter().all(|w| self.reference_way(*w))
    }

    /// A shown node that can be picked, selected or snapped to (not only a
    /// vertex of reference-only ways).
    pub(super) fn node_editable(&self, id: Id) -> bool {
        self.node_shown(id) && !self.only_reference(id)
    }

    /// A shown node that can be picked, selected or snapped to, and that a
    /// new or extended way may use: not a point on a fixed-shape line.
    pub(super) fn node_snappable(&self, id: Id) -> bool {
        self.node_editable(id) && !self.shape_locked(id)
    }

    /// A shown way that can be picked, selected or snapped to (not drawn
    /// for reference only).
    pub(super) fn way_editable(&self, id: Id) -> bool {
        self.way_shown(id) && !self.reference_way(id)
    }

    /// A way that can be picked and that a new or dragged node may join:
    /// not a read-only way, whose shape is never changed. (Selecting uses
    /// [`Self::way_editable`], so a read-only way can still be picked.)
    pub(super) fn way_snappable(&self, id: Id) -> bool {
        self.way_editable(id) && self.read_only_why(ERef::way(id)).is_none() && !self.shape_fixed(id)
    }

    /// Which ways may be given a node along with a way that shares their
    /// edge: not one the dataset keeps the shape of. (A way hidden by the
    /// feature filter still gets it.)
    fn takes_nodes(&self) -> impl Fn(&crate::osm::Way) -> bool {
        let d = self.features.dataset().cloned();
        move |w| d.as_ref().is_none_or(|d| !d.read_only(&w.tags) && !d.fixed_shape(&w.tags) && !d.reference_only(&w.tags))
    }

    /// A new node on segment `i` of `way`, and of the ways sharing it.
    fn insert_vertex(&mut self, way: Id, i: usize, lon: f64, lat: f64) -> Option<Id> {
        let takes = self.takes_nodes();
        self.store.insert_node_where(way, i, lon, lat, &takes)
    }

    /// The node is on a fixed-shape way, so it is never connected to others
    /// (see [`crate::dataset::shape_locked_why`]).
    fn shape_locked(&self, id: Id) -> bool {
        self.features.dataset().is_some_and(|d| crate::dataset::shape_locked_why(d.as_ref(), &self.store, ERef::node(id)).is_some())
    }

    /// The dataset says nothing is added into this way's shape (see
    /// [`crate::dataset::Dataset::fixed_shape`]).
    fn shape_fixed(&self, id: Id) -> bool {
        let Some(d) = self.features.dataset() else { return false };
        self.store.cur.ways.get(&id).is_some_and(|w| d.fixed_shape(&w.tags))
    }

    /// Why the point or feature `r` can't be deleted, if anything: the
    /// dataset says it is read-only or the end point of a read-only way, or
    /// it is a relation that isn't all loaded (iD's incompleteRelation).
    pub(super) fn delete_blocked_why(&self, r: ERef) -> Option<&'static str> {
        let dataset = self.features.dataset().and_then(|d| {
            crate::dataset::read_only_why(d.as_ref(), &self.store, r)
                .or_else(|| crate::dataset::read_only_end_why(d.as_ref(), &self.store, r))
                .or_else(|| d.delete_blocked(&self.store, r))
        });
        dataset.or_else(|| {
            let partial = r.kind == Kind::Relation && self.store.cur.relations.contains_key(&r.id) && !self.store.relation_complete(r.id);
            partial.then_some("This can't be deleted because it hasn't been fully downloaded.")
        })
    }

    /// The POI pin under the pointer: pins stand above their point, so the
    /// whole pin (17 x 24 points) counts, not just its tip. The pin whose
    /// head is nearest wins.
    fn pin_at(&self, w: [f64; 2]) -> Option<Id> {
        if self.cam.zoom < 16.0 {
            return None;
        }
        let s = self.cam.scale();
        // A pin reaches 25 points above its node, so 30 covers it.
        self.pois_near(w, 30.0)
            .into_iter()
            .filter_map(|i| {
                let id = &self.pois[i].0;
                let n = self.store.cur.nodes.get(id)?;
                if self.is_dot_point(&n.tags) || !self.node_shown(*id) || self.stack_hides(*id) {
                    return None;
                }
                let p = project(n.lon, n.lat);
                let dx = (w[0] - p[0]) * s;
                let up = (w[1] - p[1]) * s;
                // Drawn as an icon circle on the node (see `point_as_vertex`).
                if self.point_as_vertex(*id) {
                    let d2 = dx * dx + up * up;
                    return (d2 <= 9.0 * 9.0).then_some((*id, d2));
                }
                (dx.abs() <= 9.0 && (-2.0..=25.0).contains(&up)).then_some((*id, dx * dx + (up - 15.5) * (up - 15.5)))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    /// Drawn as a pin (a POI point, not an Address Point dot, nor one drawn
    /// as a vertex because it faces a direction)?
    pub(super) fn is_pin(&self, id: Id) -> bool {
        self.cam.zoom >= 16.0
            && self.pois.iter().any(|(p, _)| *p == id)
            && self.store.cur.nodes.get(&id).is_some_and(|n| !self.is_dot_point(&n.tags))
            && !self.point_as_vertex(id)
    }

    /// A point (not on a way) that faces a direction: from z18 iD draws it
    /// as a vertex, an icon circle on the node with its view cones, not a
    /// pin.
    pub(super) fn point_as_vertex(&self, id: Id) -> bool {
        if self.cam.zoom < draw::VIEW_CONE_MIN_ZOOM {
            return false;
        }
        let Some(n) = self.store.cur.nodes.get(&id) else { return false };
        // Only a standalone point: a node on a way is a vertex already.
        if !self.features.standalone(&self.store, id) || !crate::osm::direction::has_direction_tags(&n.tags) || self.is_dot_point(&n.tags) {
            return false;
        }
        !crate::osm::direction::directions(id, &n.tags, &[]).is_empty()
    }

    /// Points the data's plugin draws as a small dot with a label (address
    /// points), not as a pin.
    fn is_dot_point(&self, tags: &Tags) -> bool {
        self.dataset().is_some_and(|d| d.dot_point(tags))
    }

    fn pick(&self, w: [f64; 2]) -> Option<Hit> {
        // Nothing is picked below zoom 16, where Brisk stops loading and
        // editing map data (as iD). There the pick tolerance spans hundreds
        // of kilometres, and searching it on every mouse move made zoomed-out
        // maps sluggish.
        if self.cam.zoom < MIN_DRAG_ZOOM {
            return None;
        }
        if let Some(id) = self.pin_at(w) {
            return Some(Hit::Node(id));
        }
        let tol = self.tol();
        if let Some(n) = self.index.nearest_node(w, tol, |id| self.grabbable(id) && self.node_editable(id) && !self.stack_hides(id)) {
            return Some(Hit::Node(n));
        }
        let dataset = self.features.dataset();
        let priority = |id: Id| match (dataset, self.store.cur.ways.get(&id)) {
            (Some(d), Some(w)) => d.pick_priority(&w.tags),
            _ => 0,
        };
        self.index.nearest_segment_ranked(&self.store, w, tol, |id| self.way_editable(id), priority)
    }

    fn node_world(&self, id: Id) -> Option<[f64; 2]> {
        self.store.cur.nodes.get(&id).map(|n| project(n.lon, n.lat))
    }

    /// Midpoint handle of the selected way under the pointer: (way, segment index, midpoint).
    fn midpoint_hit(&self, p: Pos2, rect: Rect) -> Option<(Id, usize, [f64; 2])> {
        let wid = self.selected_way()?;
        if self.read_only_why(ERef::way(wid)).is_some() || self.shape_fixed(wid) {
            return None;
        }
        let w = self.store.cur.ways.get(&wid)?;
        for (i, pair) in w.nodes.windows(2).enumerate() {
            let (a, b) = (self.node_world(pair[0])?, self.node_world(pair[1])?);
            let m = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
            let (sa, sb) = (self.cam.to_screen(a, rect), self.cam.to_screen(b, rect));
            if sa.distance(sb) < 40.0 {
                continue;
            }
            if self.cam.to_screen(m, rect).distance(p) < 7.0 {
                return Some((wid, i, m));
            }
        }
        None
    }

    // ------------------------------------------------------------ input

    fn handle_map_input(&mut self, ctx: &egui::Context, resp: &egui::Response, rect: Rect) {
        // Another tool chosen (Point, Line, Area, Ruler…) while a note was
        // waiting for its place: that tool wins, and the note is dropped.
        if self.qa.placing && self.mode != Mode::Browse {
            self.qa.placing = false;
        }
        // So do the tools' keys (1 Point, 2 Line, 3 Area): drop the note
        // first, so the edit guard below lets them through.
        if self.qa.placing
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.modifiers.is_none() && [Key::Num1, Key::Num2, Key::Num3].iter().any(|k| i.key_pressed(*k)))
        {
            self.qa.placing = false;
        }
        let pointer = resp.hover_pos();
        self.pointer_world = pointer.map(|p| self.cam.to_world(p, rect));
        // Any way out of Move (a tool button or key) cancels the move.
        if self.moving.is_some() && self.mode != Mode::Move {
            self.finish_move(false);
        }
        if self.mode == Mode::Move {
            self.move_frame();
        }
        // While data loads, map builds run on a worker and bring their own
        // index, so loaded data waits for that; an edit (a new undo or redo
        // step) rebuilds it here at once, so nothing gone stays pickable.
        let history = (self.store.undo.len(), self.store.redo.len());
        let edited = history != self.index_history;
        if self.index.revision != self.store.revision
            && self.drag.is_none()
            && self.moving.is_none()
            && (edited || (self.build_job.is_none() && self.segs_rev == self.store.revision))
        {
            let t = Instant::now();
            self.index_history = history;
            self.index.rebuild(&self.store);
            self.frame_steps.push(("index", ms_since(t)));
        }
        // A feature hidden by the Map features toggles can't stay selected
        // (iD drops it too), so nothing can move, delete or edit it.
        // Something you have just drawn (a new, negative id) stays selected.
        if self.drag.is_none() && self.selected.is_some_and(|r| r.id > 0 && !self.ref_shown(r)) {
            self.deselect();
        }
        // The same for a multi-selection, and anything since deleted; a
        // single feature picked any other way ends it.
        if self.selected.is_some() {
            self.multi.clear();
        } else if !self.multi.is_empty() {
            let keep: Vec<ERef> =
                self.multi.iter().copied().filter(|r| self.store.cur.get(*r).is_some() && (r.id < 0 || self.ref_shown(*r))).collect();
            self.set_selection(keep);
        }
        if self.drag.is_none() && !self.panning {
            // A plugin's marker sits on top of the map, so it takes the hover.
            let on_plugin = matches!(self.mode, Mode::Browse)
                && pointer.is_some_and(|p| self.plugins.iter().any(|pl| pl.hover_hit(self, p, rect)));
            // So does a stack marker, which has its own hover look.
            let on_stack = matches!(self.mode, Mode::Browse) && pointer.is_some_and(|p| self.stack_at(p, rect).is_some());
            self.hover = if on_plugin || on_stack { None } else { self.pointer_world.and_then(|w| self.pick(w)) };
            if on_plugin || on_stack {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }

        // Zoom: wheel / two-finger scroll and pinch.
        if resp.hovered() {
            let (scroll, pinch) = ctx.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if let Some(p) = pointer {
                if pinch != 1.0 {
                    self.cam.zoom_at(p, rect, pinch as f64);
                } else if scroll.y != 0.0 {
                    self.cam.zoom_at(p, rect, (scroll.y as f64 / 120.0).exp2());
                }
            }
            if scroll.x != 0.0 && pinch == 1.0 {
                self.cam.pan_points(egui::vec2(scroll.x, 0.0));
            }
        }

        // Placing a plugin's route, or a new note, only picks points: no
        // drag, double-click, menu or key may change the roads under it.
        let history_allowed = self.can_edit() && !self.plugins.iter().any(|p| p.placing()) && !self.qa.placing;
        // Where a plugin locks the geometry (see `Plugin::save_blocked`),
        // only undo and redo work.
        let editing_allowed = history_allowed && !self.area_locked();

        if resp.drag_started_by(egui::PointerButton::Primary) {
            let start = ctx
                .input(|i| i.pointer.press_origin())
                .or(resp.interact_pointer_pos())
                .unwrap_or_default();
            let w = self.cam.to_world(start, rect);
            let mut grabbed = false;
            // A selected stack member under the press is grabbed itself, not
            // the stack or another member at the same spot.
            let member = self.selected_member_at(w, start, rect).then(|| self.selected.map(|r| r.id)).flatten();
            let on_note = self.plugins.iter().any(|p| p.marker_hit(self, start, rect)) || (self.stack_at(start, rect).is_some() && member.is_none());
            let lasso = self.lasso_begin(ctx, start, rect);
            // Like iD, nothing is dragged below zoom 16: there a drag always
            // pans, so panning a zoomed-out map can't move a node by accident.
            if editing_allowed && !self.geometry_locked && self.mode == Mode::Browse && !on_note && !lasso && self.cam.zoom >= MIN_DRAG_ZOOM {
                if let Some((wid, i, m)) = self.midpoint_hit(start, rect) {
                    let (lon, lat) = unproject(m);
                    let inserted = self.insert_vertex(wid, i, lon, lat).and_then(|id| Some((id, self.store.cur.nodes.get(&id)?.clone())));
                    if let Some((id, before)) = inserted {
                        self.drag = Some(Drag { node: id, before, label: "Add node to way", inserted: true });
                        self.start_drag_geometry(id);
                        grabbed = true;
                    }
                } else if let Some((id, before)) = member
                    .filter(|id| self.draggable(*id))
                    .or_else(|| self.pin_at(w).filter(|id| self.draggable(*id)))
                    .or_else(|| self.index.nearest_node(w, self.tol(), |id| self.draggable(id)))
                    .and_then(|id| Some((id, self.store.cur.nodes.get(&id)?.clone())))
                {
                    self.drag = Some(Drag { node: id, before, label: "Move node", inserted: false });
                    self.start_drag_geometry(id);
                    grabbed = true;
                }
            }
            // A point the dataset won't let move says why, instead of just
            // panning the map.
            if !grabbed && !lasso && editing_allowed && self.mode == Mode::Browse && self.cam.zoom >= MIN_DRAG_ZOOM {
                if let Some(d) = self.features.dataset() {
                    let why = self.index.nearest_node(w, self.tol(), |id| self.node_shown(id) && d.drag_blocked(&self.store, id).is_some());
                    if let Some(why) = why.and_then(|id| d.drag_blocked(&self.store, id)) {
                        self.status = why.into();
                    }
                }
            }
            self.panning = !grabbed && !lasso;
        }
        if resp.dragged_by(egui::PointerButton::Primary) {
            self.lasso_drag(ctx, resp.interact_pointer_pos(), rect);
            if let Some(node) = self.drag.as_ref().map(|d| d.node) {
                if let Some(p) = resp.interact_pointer_pos() {
                    let w = self.cam.to_world(p, rect);
                    self.update_drag_target(node, w, ctx.input(|i| i.modifiers.alt));
                    ctx.set_cursor_icon(match &self.drag_target {
                        Some(DragTarget::Node { blocked: Some(_), .. }) => egui::CursorIcon::NotAllowed,
                        _ => egui::CursorIcon::Grabbing,
                    });
                    // Over a target the node jumps onto it, as in iD.
                    let at = match &self.drag_target {
                        Some(DragTarget::Node { id, .. }) => self.node_world(*id).unwrap_or(w),
                        Some(DragTarget::Way { at, .. }) => *at,
                        None => w,
                    };
                    self.move_dragged(node, at);
                }
            } else if self.panning {
                self.cam.pan_points(resp.drag_delta());
            }
        }
        if resp.dragged_by(egui::PointerButton::Secondary) || resp.dragged_by(egui::PointerButton::Middle) {
            self.cam.pan_points(resp.drag_delta());
        }
        if resp.drag_stopped() {
            let release = resp.interact_pointer_pos().or_else(|| ctx.input(|i| i.pointer.latest_pos()));
            self.lasso_end(ctx, release, rect);
            self.end_scoped_geometry();
            if self.drag.is_some() {
                self.glow_from = ctx.input(|i| i.time);
            }
            if let Some(d) = self.drag.take() {
                let moved = self.store.commit_applied(d.label, vec![(ERef::node(d.node), Some(Entity::Node(d.before)))]);
                if moved && d.inserted {
                    self.store.merge_last_two(d.label);
                }
                // The selection stays as it was (usually the road): only a
                // click selects a point, not dragging it.
                self.status = if d.inserted { "Added node to way" } else { "Moved node" }.into();
                // As in iD, dropping the node on another node connects them,
                // and on a road's segment adds it to that road: what the
                // drag showed is what happens.
                let target = self.drag_target.take();
                if let Some(t) = target {
                    self.drop_node_on_target(d.node, t, moved || d.inserted);
                }
            }
            self.drag_target = None;
            self.panning = false;
        }

        if resp.double_clicked() && editing_allowed && self.mode == Mode::Browse {
            if let (Some(w), Some(wid)) = (self.pointer_world, self.selected_way().filter(|w| self.read_only_why(ERef::way(*w)).is_none() && !self.shape_fixed(*w))) {
                if let Some(Hit::Segment(hw, i, q)) = self.index.nearest_segment(&self.store, w, self.tol(), |x| x == wid) {
                    let (lon, lat) = unproject(q);
                    if let Some(id) = self.insert_vertex(hw, i as usize, lon, lat) {
                        self.selected = Some(ERef::node(id));
                        self.status = "Added a node to the way".into();
                    }
                }
            }
        } else if resp.secondary_clicked() && self.mode == Mode::Browse {
            match (resp.interact_pointer_pos(), self.pointer_world) {
                (Some(p), Some(w)) if editing_allowed => self.open_menu(p, w),
                _ => self.menu = None,
            }
        } else if resp.clicked() && self.mode == Mode::Browse && resp.interact_pointer_pos().is_some_and(|p| self.qa_click(ctx, p, rect)) {
            // A note or Osmose issue (or a new note's place) took the click.
            self.menu = None;
        } else if resp.clicked() {
            self.menu = None;
            // A click anywhere else closes the custom feature's properties.
            let custom = match (self.mode, resp.interact_pointer_pos()) {
                (Mode::Browse, Some(p)) => self.custom_at(p, rect).map(|f| (f, p)),
                _ => None,
            };
            self.custom.selected = None;
            let pos = resp.interact_pointer_pos();
            if self.plugin_map_click(ClickSlot::Markers, ctx, pos, rect) {
                // A plugin took the click (an item of its own, or picking a place).
            } else if self.mode == Mode::Browse && self.stack_click(ctx, resp.interact_pointer_pos(), rect) {
                // A stack marker: its features are listed in the side panel.
            } else if self.mode == Mode::Browse && self.photo_click(ctx, resp.interact_pointer_pos(), rect) {
                // A street-level photo dot: shown in the photo viewer.
            } else if let Some((f, p)) = custom {
                // Custom data is drawn over the map, so it takes the click first.
                self.custom_select(f, p);
            } else if self.plugin_map_click(ClickSlot::Layers, ctx, pos, rect) {
                // A plugin's layer covers the roads, and took the click.
            } else if let Some(w) = self.pointer_world {
                let shift = ctx.input(|i| i.modifiers.shift);
                self.on_click(w, editing_allowed, shift);
            }
        }

        self.handle_keys(ctx, editing_allowed, history_allowed);
    }

    /// Escape, offered to the plugins until one has something to close.
    fn plugin_escape(&mut self) -> bool {
        let mut closed = false;
        self.with_plugins(|p, app| closed = closed || p.on_escape(app));
        closed
    }

    /// Lets the plugins draw in one slot of the map's drawing order.
    fn draw_plugins(&mut self, slot: DrawSlot, ctx: &egui::Context, painter: &egui::Painter, rect: Rect, hover: Option<Pos2>) {
        let name = match slot {
            DrawSlot::Imagery => "p-imagery",
            DrawSlot::OverImagery => "p-over-imagery",
            DrawSlot::OverPins => "p-over-pins",
            DrawSlot::Top => "p-top",
            DrawSlot::OverControls => "p-over-controls",
            DrawSlot::OverMenu => "p-over-menu",
        };
        self.with_plugins_timed(name, |p, app| p.draw(slot, app, ctx, painter, rect, hover));
    }

    /// Offers a map click to the plugins, in order, until one takes it.
    fn plugin_map_click(&mut self, slot: ClickSlot, ctx: &egui::Context, pos: Option<Pos2>, rect: Rect) -> bool {
        let mut taken = false;
        self.with_plugins(|p, app| taken = taken || p.map_click(slot, app, ctx, pos, rect));
        taken
    }

    /// Nothing selected: neither one feature nor a multi-selection.
    pub fn deselect(&mut self) {
        self.selected = None;
        self.multi.clear();
    }

    /// Selects these features: one is a normal selection, two or more a
    /// multi-selection, none clears it.
    fn set_selection(&mut self, refs: Vec<ERef>) {
        match refs.len() {
            0 | 1 => {
                self.multi.clear();
                self.selected = refs.first().copied();
            }
            _ => {
                self.selected = None;
                self.multi = refs;
            }
        }
    }

    /// Selects what was picked from a list (search results, issues, the
    /// changes to review). A feature hidden by Map features can't stay
    /// selected, so the status line says which group to turn on instead.
    fn select_listed(&mut self, mut refs: Vec<ERef>) {
        let all = refs.len();
        let (mut off, mut far, mut group) = (false, false, None);
        refs.retain(|r| {
            let shown = r.id < 0 || self.ref_shown(*r);
            if !shown {
                if self.hidden_by_zoom_alone(*r) {
                    far = true;
                } else {
                    off = true;
                    group = group.or_else(|| self.hiding_group(*r));
                }
            }
            shown
        });
        if off {
            let what = if all == 1 { "This feature is hidden" } else { "Some of these are hidden" };
            self.status = format!("{what}: turn on {} in Map features", group.unwrap_or("its group"));
        } else if far {
            self.status = if all == 1 {
                "This feature isn't drawn this far out: zoom in to select it".into()
            } else {
                "Some of these aren't drawn this far out: zoom in to select them".into()
            };
        }
        self.set_selection(refs);
    }

    /// Is this a small point that only the zoom keeps off the map, with its
    /// group on?
    fn hidden_by_zoom_alone(&self, r: ERef) -> bool {
        r.kind == crate::osm::Kind::Node
            && self.cam.zoom < APT_MIN_ZOOM
            && self.features.standalone(&self.store, r.id)
            && self.store.cur.nodes.get(&r.id).is_some_and(|n| self.is_dot_point(&n.tags) && self.features.point_shown(&n.tags))
    }

    /// The name of the OSM group that hides this feature. None for a
    /// plugin's data, whose groups only the plugin can tell apart.
    fn hiding_group(&self, r: ERef) -> Option<&'static str> {
        if self.features.dataset().is_some() {
            return None;
        }
        let key = match r.kind {
            crate::osm::Kind::Node => {
                if self.features.standalone(&self.store, r.id) {
                    "points"
                } else {
                    let way = *self.store.parent_ways(r.id).first()?;
                    return self.hiding_group(ERef::way(way));
                }
            }
            crate::osm::Kind::Way => {
                let w = self.store.cur.ways.get(&r.id)?;
                // An untagged outline is hidden with its area, so it is in
                // the area's group.
                let area = self.geo.hidden_ways.contains(&r.id).then(|| {
                    self.store.cur.relations.values().find(|rel| {
                        rel.members.iter().any(|m| m.kind == crate::osm::Kind::Way && m.id == r.id) && !self.features.way_shown(rel.id, &rel.tags, true)
                    })
                });
                match area.flatten() {
                    Some(rel) => crate::features::osm_group(&rel.tags, true),
                    None => crate::features::osm_group(&w.tags, w.is_closed()),
                }
            }
            crate::osm::Kind::Relation => return None,
        };
        crate::features::OSM.iter().find(|g| g.key == key && !self.features.is_on(key)).map(|g| g.label)
    }

    /// A click on empty map closes what a map click opened, as iD
    /// does: a plugin's details (folding the panel if they opened it)
    /// and a suggestion's thread. The selection is dropped by the caller.
    fn close_clicked_details(&mut self) {
        self.with_plugins(|p, app| p.on_empty_click(app));
    }

    fn on_click(&mut self, w: [f64; 2], editing: bool, shift: bool) {
        // As iD, nothing is drawn below zoom 16: there data isn't loaded,
        // so a new line can't snap or join to the roads it meets.
        if editing && matches!(self.mode, Mode::AddPoint | Mode::DrawLine { .. }) && self.cam.zoom < MIN_DRAG_ZOOM {
            self.status = "Zoom in to edit".into();
            return;
        }
        match self.mode {
            Mode::Browse => {
                let hit = match self.pick(w) {
                    Some(Hit::Node(id)) => Some(ERef::node(id)),
                    Some(Hit::Segment(wid, _, _)) => Some(ERef::way(wid)),
                    None => None,
                };
                if shift {
                    // As iD: Shift-click adds a feature to the selection, or
                    // takes it out if it's already in; on empty map it keeps
                    // the selection.
                    if let Some(h) = hit {
                        let refs = multi_ui::toggle(self.selection(), h);
                        self.set_selection(refs);
                    }
                } else {
                    if hit.is_none() {
                        self.stack_close();
                        self.close_clicked_details();
                    }
                    self.set_selection(hit.into_iter().collect());
                }
            }
            Mode::Plugin(id) => self.with_plugins(|p, app| p.mode_click(id, app, w)),
            Mode::Ruler => self.ruler_click(w),
            Mode::Move => self.finish_move(true),
            Mode::AddPoint if editing => {
                let (lon, lat) = unproject(w);
                self.add_point_at(lon, lat);
            }
            Mode::DrawLine { way, last, area } if editing => {
                let steps = self.store.undo.len();
                let tol = self.tol();
                // Snap to an existing node, else join an existing way, else a new node.
                // Shift snaps a right angle to the previous segment (node and way snaps win).
                let w = self.right_angle_snap(w, shift).map_or(w, |(p, _)| p);
                let target = if let Some(id) = self.index.nearest_node(w, tol, |id| {
                    self.node_snappable(id) && line_may_use(&self.presets, &self.store, id)
                        || way.is_some_and(|wy| self.store.parent_ways(id).contains(&wy))
                }) {
                    id
                } else if let Some(Hit::Segment(hw, i, q)) =
                    self.index.nearest_segment(&self.store, w, tol, |x| Some(x) != way && self.way_snappable(x))
                {
                    let (lon, lat) = unproject(q);
                    match self.insert_vertex(hw, i as usize, lon, lat) {
                        Some(id) => id,
                        None => return,
                    }
                } else {
                    let (lon, lat) = unproject(w);
                    self.store.add_node(lon, lat, Tags::new())
                };
                if Some(target) == last {
                    self.finish_drawing();
                    return;
                }
                match (way, last) {
                    (None, None) => {
                        self.draw_start_new = self.store.undo.len() > steps;
                        self.mode = Mode::DrawLine { way: None, last: Some(target), area };
                    }
                    (None, Some(first)) => {
                        // The new start node joins this step, so undo takes the
                        // whole first segment away, not leave the node behind.
                        let start_step = steps.checked_sub(1).filter(|&i| {
                            first < 0 && self.draw_start_new && self.store.undo[i].changes.iter().any(|c| c.0 == ERef::node(first))
                        });
                        let id = self.store.start_way(first, target);
                        if let Some(i) = start_step {
                            while self.store.undo.len() > i + 1 {
                                let label = self.store.undo.last().map(|e| e.label.clone()).unwrap_or_default();
                                self.store.merge_last_two(label);
                            }
                        }
                        self.mode = Mode::DrawLine { way: Some(id), last: Some(target), area };
                    }
                    (Some(wid), _) => {
                        let first = self.store.cur.ways.get(&wid).and_then(|w| w.nodes.first().copied());
                        if area && Some(target) == first {
                            self.finish_drawing();
                            return;
                        }
                        self.store.append_to_way(wid, target);
                        self.mode = Mode::DrawLine { way: Some(wid), last: Some(target), area };
                    }
                }
                // One click is one undo step: a new node plus the way change.
                while self.store.undo.len() > steps + 1 {
                    let label = self.store.undo.last().map(|e| e.label.clone()).unwrap_or_default();
                    self.store.merge_last_two(label);
                }
                self.index.rebuild(&self.store);
            }
            _ => {}
        }
    }

    /// The tags for a point about to be placed: the next address after the
    /// one added last (JOSM's "next house number"), or none. The second part
    /// says why there is no next address, when the last point was one.
    fn next_address_tags(&mut self) -> (Tags, Option<&'static str>) {
        let addresses = self.dataset().map_or(crate::next_address::Addresses::Osm, |d| d.addresses());
        if matches!(addresses, crate::next_address::Addresses::Off) {
            self.last_added = None;
            self.last_addr = None;
            return (Tags::new(), None);
        }
        self.remember_last_address();
        // Undo or Clear took the point it came from away: forget it.
        if self.last_addr.as_ref().and_then(|l| l.source).is_some_and(|id| !self.store.cur.nodes.contains_key(&id)) {
            self.last_addr = None;
        }
        let Some(last) = self.last_addr.as_ref().filter(|l| l.server == self.server) else {
            self.last_addr = None;
            return (Tags::new(), None);
        };
        let step = self.inspector.addr_step.0;
        let next = match &addresses {
            crate::next_address::Addresses::Own(scheme) => scheme.next_tags(&last.tags, step),
            _ => crate::next_address::next_tags(&last.tags, step, &last.keys),
        };
        match next {
            Some(t) => (t, None),
            None => (Tags::new(), Some("there is no next house number")),
        }
    }

    /// Reads the point added last, as it is now (after its tags were
    /// edited), into the address memory. Also called before the store is
    /// cleared (after a save), so numbering goes on from the right address.
    fn remember_last_address(&mut self) {
        let addresses = self.dataset().map_or(crate::next_address::Addresses::Osm, |d| d.addresses());
        if let Some((srv, id)) = self.last_added.take() {
            if srv != self.server {
                self.last_addr = None;
            } else if let Some(n) = self.store.cur.nodes.get(&id) {
                let own = match &addresses {
                    crate::next_address::Addresses::Own(scheme) => Some(scheme),
                    _ => None,
                };
                let is_address = own.map_or_else(|| crate::next_address::is_address(&n.tags), |s| s.is_address(&n.tags));
                self.last_addr = is_address.then(|| LastAddr {
                    server: srv,
                    source: Some(id),
                    tags: n.tags.clone(),
                    keys: if own.is_some() {
                        Vec::new()
                    } else {
                        self.presets
                            .match_tags(&n.tags, crate::presets::Geom::Point)
                            .map(|i| self.presets.get(i).effective_add_tags().into_iter().map(|(k, _)| k).collect())
                            .unwrap_or_default()
                    },
                });
            }
        }
    }

    /// Edits may be made: not while uploading or showing the original.
    /// Editing (the side panel, tools, saving) waits while a move is
    /// under way, so nothing can change or send its preview.
    pub(super) fn can_edit(&self) -> bool {
        !self.uploading && self.original.is_none() && self.moving.is_none()
    }

    /// Why `r` is never edited, if the dataset says it is read-only (see
    /// [`crate::dataset::Dataset::read_only`]).
    pub(super) fn read_only_why(&self, r: ERef) -> Option<&'static str> {
        crate::dataset::read_only_why(self.features.dataset()?.as_ref(), &self.store, r)
    }

    /// A server that is only viewed, or signed in with an account that
    /// can't save: Save is hidden there, since edits can only be tried,
    /// never sent.
    pub(super) fn save_hidden(&self) -> bool {
        let s = self.server_info();
        (!s.supports(Feature::EditTools) && !s.can_upload()) || self.area_locked()
    }

    /// Why a plugin says saving can't go ahead and the geometry is locked
    /// (see `Plugin::save_blocked`), if it does. Not to be asked while a
    /// plugin hook runs, as the plugins are then out of the app.
    pub fn save_block(&self) -> Option<crate::plugin::EditLock> {
        self.plugins.iter().find_map(|p| p.save_blocked(self))
    }

    /// The geometry is locked and Save hidden: a plugin says so.
    pub(super) fn area_locked(&self) -> bool {
        self.save_block().is_some()
    }

    /// Geometry can be changed (split, delete, reverse, ...): editing is
    /// possible and no closed or construction area locks it.
    pub(super) fn geometry_editable(&self) -> bool {
        self.can_edit() && !self.area_locked()
    }

    /// A node is being dragged or the selection moved: the live preview
    /// isn't in the undo history yet.
    pub fn gesture_active(&self) -> bool {
        self.drag.is_some() || self.moving.is_some()
    }

    /// The map shows the data as it was before the edits.
    pub fn showing_original(&self) -> bool {
        self.original.is_some()
    }

    /// Unsaved edits, counting those set aside by the Original view.
    pub fn dirty(&self) -> bool {
        self.store.has_changes() || self.original.is_some()
    }

    /// Flips between the map with your edits and the map as it was before
    /// them, to compare. Editing is off while the original shows.
    pub(super) fn toggle_original(&mut self) {
        // A move or drag in progress is put back before the store is cleared or swapped.
        self.finish_move(false);
        self.cancel_drag();
        match self.original.take() {
            Some(real) => {
                self.swap_store(real);
                self.status = "Showing your edits".into();
            }
            None => {
                if !self.store.has_changes() {
                    self.status = "No edits to compare".into();
                    return;
                }
                let mut view = crate::osm::store::Store::new();
                view.merge_loaded(self.store.base.clone());
                self.original = Some(self.swap_store(view));
                self.mode = Mode::Browse;
                self.menu = None;
                self.status = "Showing the map before your edits: press ` or Original again to go back".into();
            }
        }
        self.drag = None;
        // A worker's build is of the other store.
        self.build_job = None;
        // So is the pointer index; and tiles held for the build go in now.
        self.index = SpatialIndex::default();
        for (tile, g, ms) in std::mem::take(&mut self.held_tiles) {
            self.merge_tile(tile, g, ms);
        }
        self.segs_rev = u64::MAX;
        if self.selected.is_some_and(|r| self.store.cur.get(r).is_none()) {
            self.deselect();
        }
        self.index.rebuild(&self.store);
    }

    /// Shows `store` in place of the one shown, which is returned. Its
    /// revision goes past both, so no cache takes one's data for the other's.
    fn swap_store(&mut self, mut store: Store) -> Store {
        store.revision = store.revision.max(self.store.revision) + 1;
        std::mem::replace(&mut self.store, store)
    }

    /// Keeps draw mode and the selection in step after undo or redo: the
    /// line being drawn continues from its new last node, or drawing stops
    /// if the line or start node is gone.
    pub fn after_history(&mut self) {
        self.redraw_from();
        if let Some(r) = self.selected {
            if self.store.cur.get(r).is_none() {
                self.deselect();
            }
        }
        self.drop_settled_conflicts();
        self.index.rebuild(&self.store);
    }

    /// Keeps draw mode in step with the map, after `after_history` or after a
    /// merge or a decision on a conflict.
    fn redraw_from(&mut self) {
        if let Mode::DrawLine { way, last, area } = self.mode {
            self.mode = match way {
                Some(wid) => match self.store.cur.ways.get(&wid) {
                    Some(w) if w.nodes.len() >= 2 => Mode::DrawLine { way: Some(wid), last: w.nodes.last().copied(), area },
                    _ => Mode::Browse,
                },
                None if last.is_some_and(|n| self.store.cur.nodes.contains_key(&n)) => self.mode,
                None => Mode::Browse,
            };
        }
    }

    /// The named areas, pins and vertex icons for the current data.
    fn refresh_points(&mut self) {
        let scan = scan_points(&self.store, &self.features);
        self.set_points(scan);
    }

    /// Puts in what [`scan_points`] found (here or on a worker), matching
    /// the tagged nodes to presets (cached for unedited loaded nodes).
    fn set_points(&mut self, scan: PointScan) {
        use crate::presets::Geom;
        self.set_stacks(scan.stacks);
        self.area_labels = scan.area_labels;
        self.points_gen += 1;
        self.pois.clear();
        self.icon_vertices.clear();
        let mut cache = std::mem::take(&mut self.point_matches);
        if (cache.0, cache.1) != (self.presets.country, self.presets.list.len()) {
            cache = (self.presets.country, self.presets.list.len(), HashMap::new());
        }
        let edited: HashSet<Id> = self.store.diff().iter().filter(|c| matches!(c.entity.eref().kind, crate::osm::Kind::Node)).map(|c| c.entity.eref().id).collect();
        let presets = &self.presets;
        let mut matched = |n: &crate::osm::Node, geom: Geom| {
            if n.id < 0 || edited.contains(&n.id) {
                presets.match_tags(&n.tags, geom)
            } else {
                // The number of tags too: a later load can add some without a
                // new version (it never changes or takes any).
                *cache.2.entry((n.id, n.version, n.tags.len(), geom == Geom::Point)).or_insert_with(|| presets.match_tags(&n.tags, geom))
            }
        };
        for (id, point) in scan.tagged {
            // Found on a worker: the node may have gone since.
            let Some(n) = self.store.cur.nodes.get(&id) else { continue };
            if point {
                self.pois.push((n.id, matched(n, Geom::Point)));
            } else if let Some(i) = matched(n, Geom::Vertex) {
                if self.presets.get(i).icon.is_some() {
                    self.icon_vertices.push((n.id, i));
                }
            }
        }
        self.point_matches = cache;
    }

    /// While areas are still loading, rebuild the map at most every 250 ms
    /// rather than once per tile, so the view (and the loading spinner)
    /// stay smooth. Edits made meanwhile wait at most that long.
    fn batch_loads(&self) -> bool {
        (self.bench.is_none() || bench_travel())
            && self.last_build.elapsed() < std::time::Duration::from_millis(250)
            && self.loaded.values().any(|s| *s == TileLoad::Loading)
    }

    /// Finds what the dragged `node` snaps to with the pointer at `w` and
    /// keeps it in `drag_target`. The index still has the places from before
    /// the drag, so the node itself and the ways it is on are left out. A
    /// blocked reason is worked out only when the target node changes.
    fn update_drag_target(&mut self, node: Id, w: [f64; 2], alt: bool) {
        let tol = self.tol();
        let parents = self.store.parent_ways(node).to_vec();
        // A point of its own may be dropped on anything; a vertex only on
        // what a line may use.
        let vertex = !parents.is_empty();
        let near = self.index.nearest_node(w, tol, |id| {
            id != node
                && self.node_editable(id)
                && self.read_only_why(ERef::node(id)).is_none()
                && !self.shape_locked(id)
                && (!vertex || line_may_use(&self.presets, &self.store, id))
        });
        let seg = || match self.index.nearest_segment(&self.store, w, tol, |x| self.way_snappable(x) && !parents.contains(&x)) {
            Some(Hit::Segment(way, i, q)) => Some((way, i, q)),
            _ => None,
        };
        let next = choose_snap(near, seg, alt).map(|p| match p {
            SnapPick::Node(id) => match &self.drag_target {
                Some(DragTarget::Node { id: old, blocked }) if *old == id => DragTarget::Node { id, blocked: blocked.clone() },
                _ => DragTarget::Node { id, blocked: self.store.connect_blocked(&[node, id]) },
            },
            SnapPick::Way(way, seg, at) => DragTarget::Way { way, seg, at },
        });
        if next != self.drag_target {
            if let Some(DragTarget::Node { blocked: Some(why), .. }) = &next {
                self.status = why.clone();
            }
            self.drag_target = next;
        }
    }

    /// A node was just dropped on `target`: connects it to that node, or
    /// adds it to that way's segment (iD's drag-node behaviour). The drag's
    /// move (`after_move`) is the last undo step and the result joins it as one
    /// step; with no move it is a step of its own. A
    /// target that can't connect leaves the node moved, with the reason.
    fn drop_node_on_target(&mut self, node: Id, target: DragTarget, after_move: bool) {
        // The dataset may deal with a drop on a way itself (see
        // `Dataset::dropped_on`): the node stays where it is, unconnected.
        let onto: Vec<Id> = match &target {
            DragTarget::Way { way, .. } => vec![*way],
            DragTarget::Node { id, .. } => self.store.parent_ways(*id).to_vec(),
        };
        if let Some(d) = self.features.dataset().cloned() {
            let steps = self.store.undo.len();
            if d.dropped_on(&mut self.store, node, &onto) {
                if after_move && self.store.undo.len() > steps {
                    self.store.merge_last_two("Move node");
                }
                return;
            }
        }
        // A point with a fixed-shape line on it is never joined to others.
        if self.shape_locked(node) {
            return;
        }
        match target {
            DragTarget::Node { id, blocked: None } => match self.store.connect(&[node, id]) {
                Ok(_) => {
                    if after_move {
                        self.store.merge_last_two("Connect");
                    }
                    self.status = "Connected the node".into();
                }
                Err(why) => self.status = why,
            },
            DragTarget::Node { blocked: Some(why), .. } => self.status = why,
            DragTarget::Way { way, seg, at } => {
                let (lon, lat) = unproject(at);
                let takes = self.takes_nodes();
                if self.store.add_node_to_way_where(way, seg as usize, node, lon, lat, &takes) {
                    if after_move {
                        self.store.merge_last_two("Add node to way");
                    }
                    self.status = "Added the node to the way".into();
                }
            }
        }
    }

    /// Splits the map for a drag: everything but `node` and its ways is
    /// built once now; the drag rebuilds only those each frame.
    fn start_drag_geometry(&mut self, node: Id) {
        self.start_scoped_geometry(&[node]);
    }

    /// Splits the map so only `nodes` and their ways are rebuilt each frame
    /// (a drag, or a Move).
    pub(super) fn start_scoped_geometry(&mut self, nodes: &[Id]) {
        let Some(origin) = self.origin else { return };
        self.build_job = None;
        let scope = style::Scope {
            ways: nodes.iter().flat_map(|n| self.store.parent_ways(*n).to_vec()).collect(),
            nodes: nodes.iter().copied().collect(),
            live: false,
        };
        self.geo = Arc::new(style::build_scoped(&self.store, origin, &self.features, &scope));
        self.geo_gen += 1;
        // The map was just built from all the data, so it has what was added.
        self.clear_added();
        self.live_geo = Some(Arc::new(style::build_scoped(&self.store, origin, &self.features, &style::Scope { live: true, ..scope.clone() })));
        self.drag_scope = Some(scope);
        self.segs_rev = self.store.revision;
    }

    /// Shows the dragged `node` at `at`, with no edit yet.
    fn move_dragged(&mut self, node: Id, at: [f64; 2]) {
        let Some(mut n) = self.store.cur.nodes.get(&node).cloned() else { return };
        (n.lon, n.lat) = unproject(at);
        self.store.set_live(Entity::Node(n));
    }

    /// Puts a node being dragged back where it was, with no edit.
    pub(super) fn cancel_drag(&mut self) {
        self.drag_target = None;
        if let Some(d) = self.drag.take() {
            self.store.set_live(Entity::Node(d.before));
            self.end_scoped_geometry();
        }
    }

    /// Back to one map after a drag or a Move: rebuilds it with the moved
    /// ways in place. The main map leaves those ways out, and a build on a
    /// worker can take a second, so until it lands they are drawn from the
    /// live copy, made again here from the data as it is now (where they
    /// were dropped, or back where they started after a cancel).
    pub(super) fn end_scoped_geometry(&mut self) {
        let Some(scope) = self.drag_scope.take() else { return };
        // The moved ways come from the live copy now, not the added one.
        self.added.ways.retain(|w| !scope.ways.contains(w));
        self.added.nodes.retain(|n| !scope.nodes.contains(n));
        self.refresh_added();
        self.live_geo = self.origin.map(|origin| Arc::new(style::build_scoped(&self.store, origin, &self.features, &style::Scope { live: true, ..scope })));
        self.segs_rev = u64::MAX;
    }

    /// Finishes the line or area being drawn.
    pub fn finish_drawing(&mut self) {
        if let Mode::DrawLine { way, last, area } = self.mode {
            match way {
                Some(wid) => {
                    let nodes = self.store.cur.ways.get(&wid).map(|w| w.nodes.clone()).unwrap_or_default();
                    let closed = area && nodes.len() >= 3 && nodes.first() != nodes.last();
                    if closed {
                        self.store.append_to_way(wid, nodes[0]);
                    }
                    self.selected = Some(ERef::way(wid));
                    self.inspector.reset();
                    self.pane = Pane::Start;
                    self.open_panel_for_new();
                    self.status = if closed { "Area finished: choose what it is" } else { "Line finished: choose what it is" }.into();
                }
                None => {
                    // A lone start node this drawing made, with nothing
                    // attached, is dropped. One it snapped to stays, and so
                    // does the edit before it.
                    if let Some(id) = last {
                        let made_last = self.store.undo.last().is_some_and(|e| e.changes.iter().any(|c| c.0 == ERef::node(id)));
                        if id < 0 && self.draw_start_new && made_last && self.store.parent_ways(id).is_empty() {
                            self.store.undo();
                        }
                    }
                }
            }
        }
        self.mode = Mode::Browse;
    }

    /// The ways a split at this node would cut: those with the node in
    /// their middle (or closed), leaving read-only ways alone.
    pub(super) fn split_ways(&self, id: Id) -> Vec<Id> {
        let mut ways = self.store.split_candidates(id, None);
        if let Some(d) = self.features.dataset() {
            ways.retain(|w| self.store.cur.ways.get(w).is_none_or(|w| !d.read_only(&w.tags) && !d.fixed_shape(&w.tags)));
        }
        ways
    }

    /// True when some parent way that can change has this node in its
    /// middle (or is closed).
    fn can_split(&self, id: Id) -> bool {
        !self.split_ways(id).is_empty()
    }

    fn split_selected(&mut self) {
        if let Some(ERef { kind: Kind::Node, id }) = self.selected {
            if let Some(why) = self.read_only_why(ERef::node(id)) {
                self.status = why.into();
                return;
            }
            let ways = self.split_ways(id);
            let new = if ways.is_empty() { Vec::new() } else { self.store.split_ways_at(id, Some(&ways)) };
            self.status = if new.is_empty() {
                "Split needs a node in the middle of an open way".into()
            } else {
                format!("Split into {} new way(s)", new.len())
            };
        }
    }

    fn circularize_selected(&mut self) {
        let wids = self.selected_ways();
        if !wids.is_empty() {
            let takes = self.takes_nodes();
            self.status = match self.store.circularize_ways_where(&wids, 20.0, &takes) {
                Ok(()) => "Made circular (junctions kept on the circle)".into(),
                Err(e) => format!("Circularize: {e}"),
            };
        }
    }

    /// The selection's ways, when it is only ways (else none).
    pub(super) fn selected_ways(&self) -> Vec<Id> {
        let sel = self.selection();
        if sel.iter().all(|r| r.kind == Kind::Way) {
            sel.iter().map(|r| r.id).collect()
        } else {
            Vec::new()
        }
    }

    /// "lat, lon" under the mouse, as the status bar shows it.
    pub(super) fn pointer_coords(&self) -> Option<String> {
        self.pointer_world.map(unproject).map(|(lon, lat)| format!("{lat:.6}, {lon:.6}"))
    }

    /// Esc, unless it only takes the keys out of a text box. egui drops the
    /// box's focus before the frame's code runs, so `wants_keyboard_input`
    /// alone is already false for that press.
    fn esc_pressed(&self, ctx: &egui::Context) -> bool {
        !self.typing && ctx.input(|i| i.key_pressed(Key::Escape))
    }

    /// Undo and redo. A text box keeps them for its own text; a button or a
    /// tick box with the focus doesn't, so a wrong × can still be undone.
    fn history_keys(&mut self, ctx: &egui::Context, history: bool) {
        if ctx.memory(|m| m.focused()).is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some()) {
            return;
        }
        let redo = ctx.input_mut(|i| {
            i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z))
                || i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Y))
        });
        let undo = ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Z)));
        if history && (redo || undo) {
            // A node drag in progress is put back first: its live position
            // has no history entry, so it would stay with nothing to undo it.
            self.cancel_drag();
        }
        if history && redo {
            // A move in progress ends first, so its preview can't replay over history.
            self.finish_move(false);
            if let Some(l) = self.store.redo() {
                self.status = format!("Redid: {l}");
            }
            self.after_history();
        } else if history && undo {
            // A move in progress ends first, so its preview can't replay over history.
            self.finish_move(false);
            if let Some(l) = self.store.undo() {
                self.status = format!("Undid: {l}");
            }
            self.after_history();
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context, editing: bool, history: bool) {
        // While moving, only Esc (cancel) and Enter (place) do anything, so
        // no other edit can act on the half-moved feature.
        if self.mode == Mode::Move {
            let (esc, enter) = (self.esc_pressed(ctx), ctx.input(|i| i.key_pressed(Key::Enter)));
            if esc || enter {
                self.finish_move(enter);
            }
            return;
        }
        // While a delete waits for its answer, its window has the keys.
        if self.delete_ask.is_some() {
            return;
        }
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F))) {
            self.focus_search = true;
        }
        self.history_keys(ctx, history);
        if ctx.wants_keyboard_input() {
            return;
        }
        let (kb, kf, ki, kh, k3) = ctx.input(|i| {
            let plain = i.modifiers.is_none();
            (
                plain && i.key_pressed(Key::B),
                plain && i.key_pressed(Key::F),
                plain && i.key_pressed(Key::I),
                plain && (i.key_pressed(Key::H) || i.key_pressed(Key::Questionmark)),
                plain && i.key_pressed(Key::Num3),
            )
        });
        let ku = ctx.input(|i| i.modifiers.is_none() && i.key_pressed(Key::U));
        self.with_plugins_timed("p-keys", |p, app| p.keys(app, ctx));
        for (pressed, pane) in [(kb, Pane::Background), (kf, Pane::MapData), (ku, Pane::Features), (ki, Pane::Issues), (kh, Pane::Help)] {
            if pressed {
                self.toggle_pane(pane);
            }
        }
        if k3 && editing && self.server_info().supports(Feature::DrawAreas) {
            self.mode = Mode::DrawLine { way: None, last: None, area: true };
        }
        // Shift+K: copy the coordinates under the mouse (as shown bottom right).
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::SHIFT, Key::K))) {
            self.status = match self.pointer_coords() {
                Some(text) => {
                    ctx.copy_text(text.clone());
                    format!("Copied {text}")
                }
                None => "Point at the map to copy its coordinates (Shift+K)".into(),
            };
        }
        self.map_keys(ctx, editing);
        self.info_keys(ctx);
        let plain = |k: Key| ctx.input(|i| i.modifiers.is_none() && i.key_pressed(k));
        if !ctx.wants_keyboard_input() && plain(Key::Backtick) && !self.uploading {
            self.toggle_original();
        }
        // Operation keys go through run_op, so each is refused for the same
        // reasons as its menu item (too large, not a loop, ...).
        if editing && !ctx.wants_keyboard_input() {
            if let Some(r) = self.selected {
                let ops = [
                    (Key::D, menu_ui::Op::Disconnect),
                    (Key::V, menu_ui::Op::Reverse),
                    (Key::S, menu_ui::Op::Straighten),
                    (Key::X, menu_ui::Op::Split),
                    (Key::O, menu_ui::Op::Circularize),
                    (Key::Q, menu_ui::Op::Square),
                    (Key::E, menu_ui::Op::Extract),
                ];
                for (k, op) in ops {
                    if plain(k) {
                        self.run_op(op, r);
                    }
                }
            } else if self.multi.len() >= 2 && plain(Key::O) {
                self.run_multi_op(menu_ui::Op::Circularize);
            }
            self.more_op_keys(ctx);
        }
        let esc = self.esc_pressed(ctx);
        let (del, enter, k1, k2) = ctx.input(|i| {
            (
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.key_pressed(Key::Enter),
                i.modifiers.is_none() && i.key_pressed(Key::Num1),
                i.modifiers.is_none() && i.key_pressed(Key::Num2),
            )
        });
        if del && editing {
            if let Some(r) = self.selected {
                self.run_op(menu_ui::Op::Delete, r);
            } else if self.multi.len() >= 2 {
                self.delete_multi();
            }
        }
        if self.mode == Mode::Move && (esc || enter) {
            self.finish_move(enter);
        } else if self.mode == Mode::Ruler && (esc || enter) {
            if !self.ruler_finish() && esc {
                self.mode = Mode::Browse;
            }
        } else if esc || enter {
            if matches!(self.mode, Mode::DrawLine { .. }) {
                self.finish_drawing();
            } else if esc && self.plugin_escape() {
                // A plugin closed what a map click opened.
            } else if esc {
                self.mode = Mode::Browse;
                self.deselect();
                self.multi.clear();
            }
        }
        if k1 && editing {
            self.mode = Mode::AddPoint;
        }
        if k2 && editing {
            self.mode = Mode::DrawLine { way: None, last: None, area: false };
        }
    }

    // ------------------------------------------------------------ drawing

    /// A way's points on screen, for the map in `rect`.
    pub fn way_screen(&self, wid: Id, rect: Rect) -> Vec<Pos2> {
        let Some(w) = self.store.cur.ways.get(&wid) else { return Vec::new() };
        w.nodes
            .iter()
            .filter_map(|n| self.node_world(*n))
            .map(|p| self.cam.to_screen(p, rect))
            .collect()
    }

    /// The loaded ways and nodes of a relation, going into child
    /// relations (each relation once, so cycles end).
    pub(super) fn relation_members_deep(&self, id: Id) -> (Vec<Id>, Vec<Id>) {
        let (mut ways, mut nodes) = (Vec::new(), Vec::new());
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![id];
        while let Some(rid) = todo.pop() {
            if !seen.insert(rid) || seen.len() > 200 {
                continue;
            }
            let Some(rel) = self.store.cur.relations.get(&rid) else { continue };
            for m in &rel.members {
                match m.kind {
                    Kind::Way if self.store.cur.ways.contains_key(&m.id) => ways.push(m.id),
                    Kind::Node if self.store.cur.nodes.contains_key(&m.id) => nodes.push(m.id),
                    Kind::Relation => todo.push(m.id),
                    _ => {}
                }
            }
        }
        (ways, nodes)
    }

    /// Turns "Show my location" on (or off again).
    pub(super) fn toggle_location(&mut self) {
        if self.locator.take().is_some() {
            self.status = "Stopped showing your location".into();
        } else {
            self.locator = Some(crate::location::Locator::start());
            self.located = false;
            self.locate_started = Instant::now();
            self.status = "Finding your location…".into();
        }
    }

    // ------------------------------------------------------------ panels

    /// iD's outdated/incomplete tags check, added to the issue list.
    fn add_outdated_issues(&mut self) {
        use crate::validate::{Issue, Scope, Severity};
        self.outdated.clear();
        let refs: Vec<ERef> = match self.issue_scope {
            Scope::Edited => self.store.diff().into_iter().filter(|c| c.kind != ChangeKind::Delete).map(|c| c.entity.eref()).collect(),
            Scope::Everything => {
                let g = &self.store.cur;
                g.nodes
                    .values()
                    .filter(|n| !n.tags.is_empty())
                    .map(|n| ERef::node(n.id))
                    .chain(g.ways.values().filter(|w| !w.tags.is_empty()).map(|w| ERef::way(w.id)))
                    .chain(g.relations.keys().map(|id| ERef::relation(*id)))
                    .collect()
            }
        };
        for r in refs {
            let Some(e) = self.store.cur.get(r) else { continue };
            let geom = self.geom_of(&e);
            let Some(u) = self.deprecated.upgrade(e.tags(), &self.presets, geom) else { continue };
            let at = match &e {
                Entity::Node(n) => project(n.lon, n.lat),
                Entity::Way(w) => w.nodes.get(w.nodes.len() / 2).and_then(|n| self.node_world(*n)).unwrap_or(self.cam.center),
                Entity::Relation(_) => self.cam.center,
            };
            let name = self
                .presets
                .match_tags(e.tags(), geom)
                .map(|i| self.presets.get(i).name.clone())
                .unwrap_or_else(|| r.kind.as_str().to_string());
            let name = match crate::appearance::display_name(e.tags()) {
                Some(n) => format!("{n} ({name})"),
                None => name,
            };
            let (kind, message) = if u.only_adds {
                ("Incomplete tags", format!("{name} is missing some tags"))
            } else {
                ("Outdated tags", format!("{name} has outdated tags"))
            };
            self.issues.push(Issue { severity: Severity::Warning, kind, message, entity: r, at });
            self.outdated.insert(r, u);
        }
        self.issues.sort_by(|a, b| a.severity.cmp(&b.severity).then(a.kind.cmp(b.kind)));
    }

    /// The geometry iD would give this feature, for preset matching.
    fn geom_of(&self, e: &Entity) -> crate::presets::Geom {
        use crate::presets::Geom;
        match e {
            Entity::Node(n) if self.features.standalone(&self.store, n.id) => Geom::Point,
            Entity::Node(_) => Geom::Vertex,
            Entity::Way(w) if w.is_closed() && (w.tags.is_empty() || style::is_area(&w.tags)) => Geom::Area,
            Entity::Way(_) => Geom::Line,
            Entity::Relation(r) if r.tags.get("type").is_some_and(|t| t == "multipolygon") => Geom::Area,
            Entity::Relation(_) => Geom::Relation,
        }
    }

    fn selection_ui(&mut self, ui: &mut egui::Ui) {
        let Some(r) = self.selected else { return };
        let Some(e) = self.store.cur.get(r) else {
            self.deselect();
            return;
        };
        let mut close = false;
        ui.horizontal(|ui| {
            ui.heading(if self.store.base.get(r).is_none() { "New feature" } else { "Edit feature" });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("×").on_hover_text("Close (Esc)").clicked();
            });
        });
        ui.separator();
        let ver = if r.id < 0 { "not saved yet".to_string() } else { format!("v{}", e.version()) };
        ui.small(format!("{} {}  ·  {ver}", r.kind.as_str(), r.id));
        match &e {
            Entity::Node(n) => {
                ui.small(format!("{:.7}, {:.7}  ({} ways)", n.lat, n.lon, self.store.parent_ways(n.id).len()));
            }
            Entity::Way(w) => {
                let mut len = 0.0;
                for p in w.nodes.windows(2) {
                    if let (Some(a), Some(b)) = (self.store.cur.nodes.get(&p[0]), self.store.cur.nodes.get(&p[1])) {
                        len += haversine(a.lat, a.lon, b.lat, b.lon);
                    }
                }
                // Closed ways also show their radius (perimeter / 2π), as other editors do.
                let closed = if w.is_closed() { format!(", closed, radius {:.1} m", len / std::f64::consts::TAU) } else { String::new() };
                ui.small(format!("{} nodes, {:.1} m{closed}", w.nodes.len(), len));
            }
            Entity::Relation(rel) => {
                ui.small(format!("{} members", rel.members.len()));
            }
        }
        let geom = self.geom_of(&e);
        let read_only = self.read_only_why(r).is_some();
        let can_edit = self.can_edit() && !read_only;
        let checks = self.dataset().is_none_or(|d| d.outdated_tags());
        // The banner comes and goes with what is typed: `steady` keeps that
        // from moving the ids of the inspector's boxes under it.
        if let Some(u) = offered_upgrade(&self.deprecated, &self.presets, e.tags(), geom, checks) {
            crate::editor::steady(ui, "upgrade", |ui| {
                let mut apply = false;
                egui::Frame::new()
                    .fill(Color32::from_rgb(255, 243, 214))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(230, 170, 60)))
                    .corner_radius(4.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let title = if u.only_adds { "Incomplete tags" } else { "Outdated tags" };
                        ui.label(egui::RichText::new(title).strong().color(Color32::from_rgb(120, 70, 0)));
                        for line in crate::upgrade::describe(e.tags(), &u.tags) {
                            ui.label(egui::RichText::new(line).monospace().small().color(Color32::from_gray(40)));
                        }
                        apply = ui.add_enabled(can_edit, egui::Button::new("Upgrade the tags")).clicked();
                    });
                if apply {
                    self.store.set_tags(r, u.tags.clone());
                    self.status = format!("Upgraded the tags on {r}");
                }
                ui.add_space(4.0);
            });
        }
        // As it is now: the fields must not start from the tags the upgrade
        // has just replaced.
        let Some(e) = self.store.cur.get(r) else { return };
        let geom = self.geom_of(&e);
        self.with_plugins(|p, app| p.inspector_prepare(app, ui.ctx(), r, false));
        self.inspector.outer_of = (r.kind == Kind::Way && !crate::style::has_interesting_tags(e.tags()))
            .then(|| {
                self.store.cur.relations.values().find(|rel| {
                    rel.tags.get("type").is_some_and(|t| t == "multipolygon")
                        && rel.members.iter().any(|m| m.kind == Kind::Way && m.id == r.id && m.role == "outer")
                })
            })
            .flatten()
            .map(|rel| rel.tags.clone());
        self.inspector.way_bearing = (r.kind == Kind::Way)
            .then(|| self.store.cur.ways.get(&r.id))
            .flatten()
            .and_then(|w| Some((self.node_world(*w.nodes.first()?)?, self.node_world(*w.nodes.last()?)?)))
            // A closed road (a roundabout drawn as one way) starts and ends
            // at one node, so it has no single heading: leave it unset.
            .filter(|(a, b)| (b[0] - a[0]).hypot(b[1] - a[1]) > 0.5)
            // World y points north; the screen's points south.
            .map(|(a, b)| (-(b[1] - a[1]) as f32).atan2((b[0] - a[0]) as f32));
        // A plugin's data may have attributes that aren't OSM tags: then
        // never ask taginfo.
        let (taginfo_off, hide_tags) = self.dataset().map_or((false, None), |d| (d.taginfo_off(), d.hide_tags()));
        let tag_limit = self.dataset().map_or(Some(crate::editor::MAX_LEN), |d| d.tag_len_limit());
        self.inspector.taginfo_off = taginfo_off;
        self.inspector.hide_tags = hide_tags;
        self.inspector.tag_limit = tag_limit;
        let presets_name = self.dataset().map_or(crate::recent_presets::OSM_NAME, |d| d.name());
        self.inspector.recent = self.recent_presets.list(presets_name).to_vec();
        self.inspector.same_block = self.select_blocked(r, &select_similar::SelectAsk::Same);
        self.inspector.select_block = self.same_block_zoom();
        if let Some(t) = self.inspector.ui(ui, r, e.tags(), geom, &self.presets, &mut self.icons, can_edit) {
            self.store.set_tags(r, t);
            self.status = format!("Tags changed on {r}");
        }
        if let Some(id) = self.inspector.picked_preset.take() {
            self.recent_presets.choose(presets_name, &id);
        }
        if let Some(ask) = self.inspector.select_ask.take() {
            self.select_similar(r, ask);
        }
        if std::mem::take(&mut self.inspector.reverse_requested) {
            self.run_op(menu_ui::Op::Reverse, r);
        }
        // Again as it is now: what follows must not save an old copy over
        // the change just made.
        let Some(e) = self.store.cur.get(r) else { return };
        if r.kind == Kind::Node && self.is_junction(r.id) {
            self.turns_ui(ui, r.id);
        }
        self.with_plugins_timed("p-inspector", |p, app| p.inspector_ui(app, ui, r, &e));
        self.relations_ui(ui, r, &e);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if r.kind == Kind::Node
                && self.can_split(r.id)
                && ui.add_enabled(self.geometry_editable() && !read_only, egui::Button::new("Split (X)")).clicked()
            {
                self.split_selected();
            }
            let closed = matches!(&e, Entity::Way(w) if w.is_closed());
            if closed && ui.add_enabled(self.geometry_editable() && !read_only, egui::Button::new("Circularize (O)")).clicked() {
                self.circularize_selected();
            }
            let why = self.delete_blocked_why(r);
            let mut delete = ui.add_enabled(self.geometry_editable() && why.is_none(), egui::Button::new("Delete"));
            if let Some(why) = why {
                delete = delete.on_disabled_hover_text(why);
            }
            if delete.clicked() && why.is_none() && !self.ask_delete(&[r], false) {
                self.store.delete(r);
                self.stack_after_delete(r);
                self.deselect();
                self.status = format!("Deleted {r}");
            }
        });
        // Only now: a box left by the click on × has to be applied first.
        if close {
            self.deselect();
        }
    }

    /// Moves the origin to the view if it is far from it, and says so: the
    /// map must then be built again before it is drawn. Not during a drag or
    /// Move, whose two maps share the old one.
    fn move_origin(&mut self) -> bool {
        let far = self.origin.is_some_and(|o| needs_new_origin(o, self.cam.center, self.cam.zoom));
        if !far || self.drag_scope.is_some() {
            return false;
        }
        self.origin = Some(self.cam.center);
        self.redraw_roads();
        true
    }

    /// Rebuilds the map geometry, e.g. after the road colouring changed.
    pub fn redraw_roads(&mut self) {
        self.segs_rev = u64::MAX;
        // A worker's build has the old settings: drop it.
        self.build_job = None;
    }

    // ------------------------------------------------------------ benchmark

}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Move, press, release on separate frames, as a mouse does.
        // Waits a few frames for the side panel to open, and aims at where
        // the point is now.
        if let Some((w, step)) = self.fake_right_click {
            let pos = self.cam.to_screen(w, self.map_rect);
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() };
            match step {
                0..=4 => raw.events.push(egui::Event::PointerMoved(pos)),
                5 => raw.events.push(button(true)),
                _ => raw.events.push(button(false)),
            }
            self.fake_right_click = (step < 6).then_some((w, step + 1));
            println!("FAKE right-click step {step}");
        }
        self.hold_taps(ctx, raw);
    }

    /// Brisk is closing: the window's button, or Quit (Cmd-Q), which runs
    /// no frame first, so whatever must be done on the way out is done here.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.write_kept(true);
        let ctx = self.ctx.clone();
        self.save_session(&ctx, true);
        self.finish_sending(Instant::now() + std::time::Duration::from_secs(20));
        // Last, as a plugin may wait for work in hand: the rest is safe by
        // now if Brisk is killed meanwhile.
        self.with_plugins(|p, app| p.quitting(app));
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let t0 = Instant::now();
        let media_start = crate::pacing::media_now();
        self.wake_for_held(ctx);
        // The refresh this frame is for, read now: the display link runs on
        // its own thread and may store the next tick's stamp before update
        // ends.
        let stamp = self.pacer.frame_stamp(ctx);
        // The whole previous frame (update, tessellation, paint), less the
        // wait for a drawable.
        let prev_frame_ms = frame.info().cpu_usage.unwrap_or(0.0) * 1000.0;
        self.frame_steps.clear();
        self.with_plugins_timed("p-frame", |p, app| p.frame(app, ctx));
        self.save_session(ctx, false);
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32() * 1000.0;
        self.last_frame = now;
        // Regional presets and speed units follow the country in view.
        let (lon, lat) = unproject(self.cam.center);
        self.presets.country = crate::region::country_at(lon, lat);
        self.frame_dts.push_back(dt);
        if self.frame_dts.len() > 60 {
            self.frame_dts.pop_front();
        }

        let t = Instant::now();
        self.poll_messages();
        if crate::render::take_cut_short() {
            self.status = "Too much is loaded to draw it all: some of the map is left out".into();
        }
        self.updates.tick(ctx);
        self.frame_steps.push(("poll", ms_since(t)));

        if self.drag.is_none() && self.moving.is_none() {
            self.end_scoped_geometry();
        }
        // A worker's map build (see below) that has finished.
        if self.build_job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            let job = self.build_job.take().unwrap();
            let Built { geo, mut labels, ms, index, points } = job.handle.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
            // Not if the map moved to other data or a drag split it meanwhile.
            if self.origin == Some(job.origin) && self.drag_scope.is_none() {
                let t = Instant::now();
                self.geo_gen += 1;
                // The old geometry is freed on another thread: with lots
                // loaded that takes a while.
                let old = std::mem::replace(&mut self.geo, Arc::new(geo));
                std::thread::spawn(move || drop(old));
                labels.key = self.geo_gen;
                let t1 = Instant::now();
                *self.label_cache.get_mut() = Some(labels);
                self.frame_steps.push(("lbl-swap", ms_since(t1)));
                let t1 = Instant::now();
                self.set_points(points);
                self.frame_steps.push(("points", ms_since(t1)));
                // Unless the index here is newer (an edit rebuilt it). A reset
                // or a swap of the store clears both the index and the build,
                // so revisions only grow between them.
                if index.revision >= self.index.revision {
                    let old = std::mem::replace(&mut self.index, index);
                    std::thread::spawn(move || drop(old));
                }
                self.segs_rev = job.rev;
                // The full map has the moved ways again: the live copy is done.
                self.live_geo = None;
                // What a build started before it was added doesn't have yet stays drawn.
                if job.rev == self.store.revision {
                    self.clear_added();
                } else {
                    self.refresh_added();
                }
                // Data that came in meanwhile (the last tiles) builds on a worker too.
                self.build_again = job.rev != self.store.revision;
                self.build_ms = ms;
                self.frame_steps.push(("apply", ms_since(t)));
            }
        }
        // An edit (or undo) moves what was added: draw it as it is now.
        if (!self.added.ways.is_empty() || !self.added.nodes.is_empty()) && self.added_history != (self.store.undo.len(), self.store.redo.len()) {
            self.refresh_added();
        }
        // A new origin makes what is built wrong, so it is built here and
        // now, not held back or left to a worker.
        let moved = self.move_origin();
        // Rebuild GPU geometry when the data changed.
        if let Some(origin) = self.origin {
            if self.segs_rev != self.store.revision && self.drag_scope.is_some() {
                let scope = style::Scope { live: true, ..self.drag_scope.clone().unwrap() };
                self.live_geo = Some(Arc::new(style::build_scoped(&self.store, origin, &self.features, &scope)));
                self.segs_rev = self.store.revision;
            } else if self.segs_rev != self.store.revision && !moved && self.batch_loads() {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            } else if self.segs_rev != self.store.revision && !moved && (self.batch_loads() || self.build_job.is_some()) {
                // A worker's build wakes the UI when it's done.
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            } else if self.segs_rev != self.store.revision
                && !moved
                && (self.bench.is_none() || bench_travel())
                && (self.build_again
                    || self.loaded.values().any(|s| *s == TileLoad::Loading)
                    || self.built_history == (self.store.undo.len(), self.store.redo.len()))
            {
                // (No new undo step means the change is loaded data, not an
                // edit; edits build at once below, so they show on this frame.)
                self.build_again = false;
                // Data still arriving: build the map on a worker from a
                // snapshot of the data, so the UI (and the loading spinner)
                // keeps going. The old map shows until it's done.
                self.last_build = Instant::now();
                let t = Instant::now();
                self.features.refresh_marks(&self.store.cur);
                self.frame_steps.push(("marks", ms_since(t)));
                let t = Instant::now();
                let store = self.store.snapshot();
                self.frame_steps.push(("snapshot", ms_since(t)));
                let features = self.features.clone();
                let ctx = ctx.clone();
                let rev = self.store.revision;
                let handle = std::thread::spawn(move || {
                    let t = Instant::now();
                    // Side by side: the job takes as long as the slowest.
                    let (geo, labels, index, points) = std::thread::scope(|s| {
                        let labels = s.spawn(|| LabelCache::build(&store, &features, 0));
                        let index = s.spawn(|| {
                            let mut ix = SpatialIndex::default();
                            ix.rebuild(&store);
                            ix
                        });
                        let points = s.spawn(|| scan_points(&store, &features));
                        let geo = style::build(&store, origin, &features);
                        (geo, labels.join().unwrap_or_else(|e| std::panic::resume_unwind(e)), index.join().unwrap_or_else(|e| std::panic::resume_unwind(e)), points.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                    });
                    crate::pacing::wake(&ctx);
                    Built { geo, labels, ms: ms_since(t), index, points }
                });
                self.build_job = Some(BuildJob { rev, origin, handle });
            } else if self.segs_rev != self.store.revision {
                let b0 = Instant::now();
                self.last_build = b0;
                // Ways a dataset's groups need marked (found from their
                // relations).
                self.features.refresh_marks(&self.store.cur);
                // The map's geometry and the label list each take tens of ms
                // on a big area, so they run on their own threads while this
                // one lists the pins; the frame waits only for the slowest.
                let (store, features) = (&self.store, &self.features);
                let (geo, mut labels) = std::thread::scope(|s| {
                    let labels = s.spawn(|| LabelCache::build(store, features, 0));
                    let geo = style::build(store, origin, features);
                    (geo, labels.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                });
                self.geo_gen += 1;
                // The old geometry is freed on another thread: with lots
                // loaded that takes a while.
                let old = std::mem::replace(&mut self.geo, Arc::new(geo));
                std::thread::spawn(move || drop(old));
                labels.key = self.geo_gen;
                *self.label_cache.get_mut() = Some(labels);
                self.refresh_points();
                self.built_history = (self.store.undo.len(), self.store.redo.len());
                // The full map has the moved ways again: the live copy is done.
                self.live_geo = None;
                self.clear_added();
                self.build_ms = ms_since(b0);
                self.frame_steps.push(("rebuild", self.build_ms));
                self.segs_rev = self.store.revision;
            }
        }

        // Issues wait for the drag to end (a moving node changes nothing
        // yet) and for the map to be still for a moment.
        if (self.cam.center, self.cam.zoom) != (self.view_moved.0, self.view_moved.1) {
            self.view_moved = (self.cam.center, self.cam.zoom, Instant::now());
        }
        let still = self.view_moved.2.elapsed() >= CHECKS_SETTLE;
        if self.issues_rev != self.store.revision && !still {
            ctx.request_repaint_after(CHECKS_SETTLE.saturating_sub(self.view_moved.2.elapsed()));
        }
        if self.issues_rev != self.store.revision && still && self.drag.is_none() && self.moving.is_none() {
            let v0 = Instant::now();
            self.run_checks();
            self.frame_steps.push(("validate", ms_since(v0)));
        }

        if let Some((refs, search)) = self.pending_select.clone() {
            if refs.iter().all(|r| self.store.cur.get(*r).is_some()) {
                self.select_listed(refs);
                if let Some(q) = search {
                    self.inspector.open_picker(&q);
                    self.open_panel_for_new();
                }
                self.pending_select = None;
            }
        }

        self.with_plugins_timed("p-after-load", |p, app| p.after_load(app, ctx));
        let t = Instant::now();
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| self.toolbar(ui));
        self.frame_steps.push(("toolbar", ms_since(t)));
        let t = Instant::now();
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| self.status_bar(ui, ctx));
        self.frame_steps.push(("status", ms_since(t)));
        // Panels go before the central map; "Load data in view" uses last frame's view.
        let last_view = self.view;
        self.stack_from_check();
        self.sync_rail();
        let dark = ctx.style().visuals.dark_mode;
        let t = Instant::now();
        egui::SidePanel::left("rail")
            .exact_width(48.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(if dark { Color32::from_gray(22) } else { Color32::from_gray(228) }).inner_margin(egui::Margin::symmetric(6, 8)))
            .show(ctx, |ui| self.rail(ui));
        self.frame_steps.push(("rail", ms_since(t)));
        if self.rail_open {
            let t = Instant::now();
            let default = side_panel_default(ctx.screen_rect().width());
            let mut panel = egui::SidePanel::left("panel").resizable(true).width_range(SIDE_MIN..=f32::INFINITY);
            panel = match self.side_width {
                Some(w) => panel.default_width(w),
                // egui keeps the panel's last width and ignores default_width
                // after the first frame, so a new default (the window was
                // resized) is put on the panel for one frame.
                None if self.side_asked != Some(default) => {
                    self.side_asked = Some(default);
                    panel.exact_width(default)
                }
                None => panel,
            };
            let panel = panel.show(ctx, |ui| {
                // Content never widens the panel: it is laid out in a child
                // the width of the panel and clipped to it.
                let rect = ui.available_rect_before_wrap();
                let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
                // A little wider than the content so outlines at its edge show whole.
                inner.set_clip_rect(rect.expand(4.0).intersect(ui.clip_rect()));
                let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if let Some(y) = self.shot_scroll {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(&mut inner, |ui| self.side_panel(ui, last_view));
                ui.allocate_rect(rect, Sense::hover());
            });
            // Dragging the edge makes the width the user's own: the panel is
            // no longer the default width it was given.
            let width = panel.response.rect.width();
            if self.side_width.is_some() || self.side_asked.is_some_and(|a| (width - a).abs() > 1.0) {
                self.side_width = Some(width);
            }
            self.frame_steps.push(("side", ms_since(t)));
        }

        let mut view = Rect::NOTHING;
        let central0 = Instant::now();
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(if dark { Color32::from_gray(28) } else { Color32::from_gray(225) }))
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                view = rect;
                // The side panel opening, closing or being resized moves the
                // map's left edge. Either slide the map with it, or keep it
                // still on screen instead of re-centring it in the space left.
                let old = self.map_rect;
                if old.is_positive() && rect.left() != old.left() && rect.right() == old.right() && rect.top() == old.top() {
                    self.cam.center = if self.map_follows_panel {
                        panel_push_center(&self.cam, old, rect.left() - old.left())
                    } else {
                        self.cam.to_world(rect.center(), old)
                    };
                    if let Some(m) = &mut self.menu {
                        m.view = (self.cam.center, self.cam.zoom);
                    }
                }
                if self.bench.is_none() {
                    let s0 = Instant::now();
                    self.handle_map_input(ctx, &resp, rect);
                    self.frame_steps.push(("map-input", ms_since(s0)));
                }
                let painter = ui.painter_at(rect);
                self.draw_plugins(DrawSlot::Imagery, ctx, &painter, rect, resp.hover_pos());
                let s0 = Instant::now();
                self.tiles.draw(ctx, &painter, &self.cam, rect);
                self.frame_steps.push(("imagery", ms_since(s0)));
                self.draw_plugins(DrawSlot::OverImagery, ctx, &painter, rect, resp.hover_pos());
                self.draw_shadows(ctx, &painter, rect, false);
                let mut plugin_map = false;
                self.with_plugins_timed("p-map", |p, app| plugin_map = plugin_map || p.draw_map(app, ctx, &painter, rect));
                if plugin_map {
                    // A plugin drew the map in place of the editor.
                } else if let Some(origin) = self.origin {
                    let uniforms = Uniforms {
                        center: [(self.cam.center[0] - origin[0]) as f32, (self.cam.center[1] - origin[1]) as f32],
                        viewport: [rect.width(), rect.height()],
                        scale: self.cam.scale() as f32,
                        ppp: ctx.pixels_per_point(),
                        zoom: self.cam.zoom as f32,
                        low_zoom: if self.cam.zoom <= crate::render::low_zoom_threshold(unproject(self.cam.center).1) { 1.0 } else { 0.0 },
                    };
                    painter.add(egui_wgpu::Callback::new_paint_callback(
                        rect,
                        MapCallback { uniforms, geometry: Some((self.geo_gen, self.geo.clone())), added: self.added_geo.clone(), live: self.live_geo.clone() },
                    ));
                }
                // Street-level photos go under the pins and labels, as in iD.
                self.photos_frame(ctx, rect);
                self.draw_photos(&painter, rect);
                // Points glow over the map, so roads don't cover a
                // selected pin's glow; the pins themselves go on top.
                self.draw_shadows(ctx, &painter, rect, true);
                self.draw_road_access(&painter, rect);
                let s0 = Instant::now();
                self.draw_labels(&painter, rect);
                self.frame_steps.push(("labels", ms_since(s0)));
                self.frame_steps.push(("lbl-cache", self.label_build_ms.take()));
                for (name, ms) in labels::LABEL_STEPS.iter().zip(self.label_times.take()) {
                    self.frame_steps.push((name, ms));
                }
                let s0 = Instant::now();
                self.draw_pins(ctx, &painter, rect);
                let over = if self.mode == Mode::Browse && self.drag.is_none() && !self.panning { resp.hover_pos() } else { None };
                self.draw_stacks(&painter, rect, over);
                self.frame_steps.push(("pins", ms_since(s0)));
                let s0 = Instant::now();
                self.draw_plugins(DrawSlot::OverPins, ctx, &painter, rect, resp.hover_pos());
                self.draw_overlay(&painter, rect);
                self.custom_frame(ctx);
                self.draw_custom(&painter, rect);
                self.qa_frame(ctx, &painter, rect);
                self.draw_photo_viewing(&painter, rect);
                self.frame_steps.push(("signs+trf", ms_since(s0)));
                self.map_rect = rect;
                self.draw_plugins(DrawSlot::Top, ctx, &painter, rect, resp.hover_pos());
                self.draw_ruler(&painter, rect);
                self.draw_lasso(&painter, rect);
                self.ruler_window(ctx, rect);
                self.info_window(ctx, rect);
                self.track_view(ctx);
                self.take_pending_copy(ctx);
                let dropped = ctx.input(|i| i.raw.dropped_files.clone());
                if !dropped.is_empty() {
                    self.with_plugins(|p, app| p.dropped_files(app, ctx, &dropped));
                }
                self.draw_location(ctx, &painter, rect);
                self.map_controls(ui, rect);
                self.draw_plugins(DrawSlot::OverControls, ctx, &painter, rect, resp.hover_pos());
                self.custom_window(ctx);
                self.photos_window(ctx);
                self.draw_menu(ctx);
                self.delete_window(ctx);
                self.draw_plugins(DrawSlot::OverMenu, ctx, &painter, rect, resp.hover_pos());
                if let Some((r, galley)) = self.zoom_message(&painter, rect) {
                    painter.galley(r.min, galley, Color32::WHITE);
                }
            });
        self.frame_steps.push(("central", ms_since(central0)));
        self.with_plugins_timed("p-windows", |p, app| p.windows(app, ctx));
        let t = Instant::now();
        self.keep_edits(ctx);
        self.frame_steps.push(("keep-edits", ms_since(t)));

        self.view = view;

        if self.auto_load && self.cam.zoom >= LOAD_ZOOM as f64 && view.is_positive() {
            let tiles = self.visible_load_tiles(view);
            if tiles.len() <= 64 {
                self.with_plugins(|p, app| p.view_tiles(app, ctx, &tiles));
                self.request_loads(ctx, tiles);
            }
        }
        // Wake up when the next failed tile is due another go, even if
        // nothing else moves. Only deadlines still ahead: a tile already due
        // but not asked for again is out of view (or loading is off), and
        // moving the map back to it repaints anyway, so waking for it now
        // would redraw every frame for nothing.
        let now = Instant::now();
        if let Some(due) = self.tile_retry.iter().filter(|(t, (_, at))| *at > now && matches!(self.loaded.get(*t), Some(TileLoad::Failed(_)))).map(|(_, (_, at))| *at).min() {
            ctx.request_repaint_after(due - now);
        }

        let loading = self.loaded.values().any(|s| *s == TileLoad::Loading);
        if self.bench_on_load {
            // Preload the whole benchmark area so no loading happens mid-run.
            self.request_loads(ctx, self.bench_tiles.clone());
        }
        let area_done = self.bench_tiles.iter().all(|t| self.loaded.get(t).is_some_and(|s| *s != TileLoad::Loading));
        if self.bench_on_load && area_done && !loading && self.segs_rev == self.store.revision {
            self.bench_on_load = false;
            self.start_bench();
        }

        let cpu = t0.elapsed().as_secs_f32() * 1000.0;
        self.frame_steps.push(("total", cpu));
        // BRISK_PROF=1: print the steps of every slow frame.
        if cpu > 16.0 && Self::prof_on() {
            let steps: Vec<String> = self.frame_steps.iter().map(|(n, v)| format!("{n} {v:.1}")).collect();
            eprintln!("SLOW {}", steps.join(", "));
            // Why egui painted this frame: who asked for a repaint.
            let causes: Vec<String> = ctx.repaint_causes().iter().map(|c| format!("{}:{} {}", c.file, c.line, c.reason)).collect();
            eprintln!("CAUSE {}", if causes.is_empty() { "(none)".to_string() } else { causes.join(" | ") });
        }
        self.cpu_ms.push_back(cpu);
        if self.cpu_ms.len() > 60 {
            self.cpu_ms.pop_front();
        }
        self.step_bench(ctx, stamp, cpu, media_start, prev_frame_ms);
        self.screenshot_step(ctx, loading);
        self.typing = ctx.wants_keyboard_input();
    }
}



/// Centroid and size of a closed polygon (Mercator metres).
/// How long the map must be still before the checks run again.
const CHECKS_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Below this zoom a drag pans the map instead of moving nodes (iD's
/// minimum editable zoom).
const MIN_DRAG_ZOOM: f64 = 16.0;

fn polygon_centroid(pts: &[[f64; 2]]) -> Option<([f64; 2], f64)> {
    if pts.len() < 4 {
        return None;
    }
    let o = pts[0];
    let (mut a, mut cx, mut cy) = (0.0, 0.0, 0.0);
    for w in pts.windows(2) {
        let (x0, y0, x1, y1) = (w[0][0] - o[0], w[0][1] - o[1], w[1][0] - o[0], w[1][1] - o[1]);
        let cross = x0 * y1 - x1 * y0;
        a += cross;
        cx += (x0 + x1) * cross;
        cy += (y0 + y1) * cross;
    }
    if a.abs() < 1e-9 {
        return None;
    }
    Some(([o[0] + cx / (3.0 * a), o[1] + cy / (3.0 * a)], (a / 2.0).abs()))
}

fn haversine(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6_371_008.8;
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}



/// Map centre after the left edge moved by `d` points, with the map sliding
/// along: what was at the old left edge is now at the new one.
fn panel_push_center(cam: &crate::geo::Camera, old: egui::Rect, d: f32) -> [f64; 2] {
    cam.to_world(old.center() - egui::vec2(d / 2.0, 0.0), old)
}

/// The tag upgrade to offer on a feature; none where the data's rules say
/// the check doesn't apply.
fn offered_upgrade(
    deprecated: &crate::upgrade::Deprecated,
    presets: &crate::presets::Presets,
    tags: &crate::osm::Tags,
    geom: crate::presets::Geom,
    checks: bool,
) -> Option<crate::upgrade::Upgrade> {
    checks.then(|| deprecated.upgrade(tags, presets, geom)).flatten()
}

/// Whether a drawn line, or a dragged vertex, may use node `id` (iD's
/// allowsVertex): one already on a way, or a point that can be a vertex.
/// A cafe or a shop beside the road is left alone.
fn line_may_use(presets: &crate::presets::Presets, store: &Store, id: Id) -> bool {
    !store.parent_ways(id).is_empty() || store.cur.nodes.get(&id).is_some_and(|n| presets.allows_vertex(&n.tags))
}

#[cfg(test)]
mod panel_push_tests {
    use super::panel_push_center;
    use crate::geo::Camera;
    use super::egui::{pos2, Rect};

    #[test]
    fn old_left_edge_lands_on_new_left_edge() {
        let cam = Camera { center: [100.0, 50.0], zoom: 16.0 };
        let old = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 600.0));
        let d = 300.0;
        let new = Rect::from_min_max(pos2(d, 0.0), pos2(1000.0, 600.0));
        let before = cam.to_world(pos2(old.left(), 300.0), old);
        let moved = Camera { center: panel_push_center(&cam, old, d), ..cam };
        let after = moved.to_world(pos2(new.left(), 300.0), new);
        assert!((before[0] - after[0]).abs() < 1e-6 && (before[1] - after[1]).abs() < 1e-6);
    }

    #[test]
    fn no_move_is_a_no_op() {
        let cam = Camera { center: [100.0, 50.0], zoom: 16.0 };
        let old = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 600.0));
        assert_eq!(panel_push_center(&cam, old, 0.0), cam.center);
    }
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    #[test]
    fn a_node_wins_over_a_segment_and_alt_turns_snapping_off() {
        let seg = || Some((10, 0, [1.0, 2.0]));
        assert!(matches!(choose_snap(Some(5), seg, false), Some(SnapPick::Node(5))));
        assert!(matches!(choose_snap(None, seg, false), Some(SnapPick::Way(10, 0, _))));
        assert!(choose_snap(None, || None, false).is_none());
        assert!(choose_snap(Some(5), seg, true).is_none());
        assert!(choose_snap(None, seg, true).is_none());
    }
}

#[cfg(test)]
mod retry_tests {
    use super::retry_delay;
    use std::time::Duration;

    #[test]
    fn server_errors_are_tried_again_three_times() {
        let e = r#"The server answered 500: { "error": "There was a problem proxying the request" }"#;
        assert_eq!(retry_delay(e, 1), Some(Duration::from_secs(2)));
        assert_eq!(retry_delay(e, 2), Some(Duration::from_secs(6)));
        assert_eq!(retry_delay(e, 3), Some(Duration::from_secs(18)));
        assert_eq!(retry_delay(e, 4), None);
        assert!(retry_delay("Example answered 503: busy", 1).is_some());
        assert!(retry_delay("HTTP 429: slow down", 1).is_some());
        assert!(retry_delay("https://x/y: Network Error: timed out reading response", 1).is_some());
    }

    #[test]
    fn other_failures_are_not() {
        assert_eq!(retry_delay("The server answered 404: not found", 1), None);
        assert_eq!(retry_delay("HTTP 400: bad bbox", 1), None);
        assert_eq!(retry_delay("The server sent something that isn't JSON", 1), None);
        assert_eq!(retry_delay("No live server is set up in ~/.config/brisk/servers.json", 1), None);
    }
}

/// An app with no window, for tests of what the window does. It contacts no
/// server and keeps nothing (as for a screenshot run).
#[cfg(test)]
pub(super) fn test_app() -> App {
    let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
    App::new(&cc, Options { start: (-0.1, 51.5, 19.0), shot: Some("unused.png".into()), ..Default::default() })
}

#[cfg(test)]
mod delete_during_drag_tests {
    use super::*;

    #[test]
    fn deleting_the_road_being_dragged_ends_the_drag_first() {
        for multi in [false, true] {
            let mut app = test_app();
            let a = app.store.add_node(-0.1, 51.5, Tags::new());
            let b = app.store.add_node(-0.0999, 51.5, Tags::new());
            let way = app.store.start_way(a, b);
            app.origin = Some(app.cam.center);
            let before = app.store.cur.nodes[&a].clone();
            app.drag = Some(Drag { node: a, before, label: "Move node", inserted: false });
            app.start_drag_geometry(a);
            app.move_dragged(a, app.cam.center);
            if multi {
                app.multi = vec![ERef::way(way)];
                app.delete_multi();
            } else {
                app.run_op(menu_ui::Op::Delete, ERef::way(way));
            }
            assert!(app.drag.is_none() && app.drag_scope.is_none());
            assert!(!app.store.cur.ways.contains_key(&way));
            // A node that has gone is left gone.
            app.move_dragged(a, app.cam.center);
            assert!(!app.store.cur.nodes.contains_key(&a));
        }
    }
}

#[cfg(test)]
mod live_confirm_tests {
    #[test]
    fn a_new_server_asks_again_before_saving_to_it() {
        let mut app = super::test_app();
        app.confirm_live = true;
        app.reset_data();
        assert!(!app.confirm_live);
    }
}

#[cfg(test)]
mod load_count_tests {
    use super::*;

    #[test]
    fn a_zoomed_out_view_is_counted_without_being_listed() {
        let mut app = test_app();
        let view = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 800.0));
        app.cam = Camera::new(0.0, 0.0, 2.0);
        assert!(app.visible_load_tile_count(view) > 1_000_000_000);
        app.cam = Camera::new(-0.1, 51.5, 17.0);
        assert_eq!(app.visible_load_tile_count(view), app.visible_load_tiles(view).len() as u64);
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;

    #[test]
    fn the_origin_follows_the_view_only_far_away_and_zoomed_in() {
        let london = project(-0.1, 51.5);
        let sydney = project(151.2, -33.9);
        assert!(needs_new_origin(london, sydney, 20.0));
        assert!(!needs_new_origin(london, [london[0] + 5_000.0, london[1]], 20.0));
        assert!(!needs_new_origin(london, sydney, 10.0));
    }

    #[test]
    fn a_far_jump_moves_the_origin_once_and_drops_the_built_map() {
        let mut app = test_app();
        app.origin = Some(app.cam.center);
        app.segs_rev = app.store.revision;
        app.cam = Camera::new(151.2, -33.9, 20.0);
        assert!(app.move_origin());
        assert_eq!(app.origin, Some(app.cam.center));
        assert_ne!(app.segs_rev, app.store.revision);
        assert!(!app.move_origin());
    }
}

#[cfg(test)]
mod inspector_fix_tests {
    use super::offered_upgrade;

    #[test]
    fn no_upgrade_is_offered_where_the_check_does_not_apply() {
        let tags: crate::osm::Tags = [("amenity".to_string(), "swimming_pool".to_string())].into_iter().collect();
        let (deprecated, presets) = (crate::upgrade::Deprecated::load(), crate::presets::Presets::load());
        let offer = |checks| offered_upgrade(&deprecated, &presets, &tags, crate::presets::Geom::Point, checks);
        assert!(offer(true).is_some());
        assert!(offer(false).is_none());
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;
    use crate::osm::{Graph, Node, Way};

    #[test]
    fn the_first_esc_from_a_text_box_keeps_the_selection() {
        let mut app = test_app();
        let node = app.store.add_node(-0.1, 51.5, Tags::new());
        app.selected = Some(ERef::node(node));
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut frame = |app: &mut App, focus: bool, esc: bool| {
            let events = esc
                .then_some(egui::Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE })
                .into_iter()
                .collect();
            let _ = ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let r = ui.text_edit_singleline(&mut text);
                    if focus {
                        r.request_focus();
                    }
                });
                app.handle_keys(ctx, true, true);
                app.typing = ctx.wants_keyboard_input();
            });
        };
        frame(&mut app, true, false);
        assert!(app.typing);
        frame(&mut app, false, true);
        assert_eq!(app.selected, Some(ERef::node(node)));
        frame(&mut app, false, false);
        frame(&mut app, false, true);
        assert_eq!(app.selected, None);
    }

    /// A data source whose points are all small ones, shown with its one group.
    struct Dots;

    impl crate::dataset::Dataset for Dots {
        fn name(&self) -> &'static str {
            "dots"
        }
        fn presets(&self, _osm: &crate::presets::Presets) -> crate::presets::Presets {
            unimplemented!()
        }
        fn groups(&self) -> &'static [crate::features::Group] {
            &[crate::features::Group { key: "dots", label: "Dots", parent: None, on_by_default: true }]
        }
        fn way_shown(&self, _f: &crate::features::Filter, _id: i64, _tags: &Tags, _closed: bool) -> bool {
            true
        }
        fn point_shown(&self, f: &crate::features::Filter, _tags: &Tags) -> bool {
            f.is_on("dots")
        }
        fn features_help(&self) -> &'static str {
            ""
        }
        fn dot_point(&self, _tags: &Tags) -> bool {
            true
        }
    }

    #[test]
    fn a_point_hidden_by_the_zoom_alone_names_no_group() {
        let mut app = test_app();
        app.features.set_dataset(Some(std::sync::Arc::new(Dots)));
        let mut g = Graph::default();
        g.put(Entity::Node(Node { id: 1, version: 1, lon: -0.1, lat: 51.5, tags: Tags::new() }));
        app.store.merge_loaded(g);
        app.cam.zoom = APT_MIN_ZOOM - 1.0;
        app.select_listed(vec![ERef::node(1)]);
        assert_eq!(app.selected, None);
        assert_eq!(app.status, "This feature isn't drawn this far out: zoom in to select it");
        // With the group off too, zooming in wouldn't be enough.
        app.features.set("dots", false);
        app.select_listed(vec![ERef::node(1)]);
        assert_eq!(app.status, "This feature is hidden: turn on its group in Map features");
    }

    #[test]
    fn picking_a_hidden_feature_from_a_list_says_why() {
        let mut app = test_app();
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, -0.1, 51.5), (2, -0.0999, 51.5), (3, -0.0999, 51.5001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let tags: Tags = [("building".to_string(), "yes".to_string())].into_iter().collect();
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3, 1], tags }));
        app.store.merge_loaded(g);
        app.select_listed(vec![ERef::way(10)]);
        assert_eq!(app.selected, Some(ERef::way(10)));
        app.features.set("buildings", false);
        for r in [ERef::way(10), ERef::node(1)] {
            app.status.clear();
            app.select_listed(vec![r]);
            assert_eq!(app.selected, None);
            assert_eq!(app.status, "This feature is hidden: turn on Buildings in Map features");
        }
        assert!(!app.features.is_on("buildings"), "the map's settings are left alone");
    }
}

#[cfg(test)]
mod ops_tests {
    use super::*;

    #[test]
    fn a_line_leaves_a_cafe_beside_it_alone() {
        let presets = crate::presets::shared();
        let tags = |k: &str, v: &str| -> Tags { [(k.to_string(), v.to_string())].into_iter().collect() };
        let mut s = Store::new();
        let cafe = s.add_node(0.0, 0.0, tags("amenity", "cafe"));
        let gate = s.add_node(0.001, 0.0, tags("barrier", "gate"));
        let bare = s.add_node(0.002, 0.0, Tags::new());
        assert!(!line_may_use(presets, &s, cafe));
        assert!(line_may_use(presets, &s, gate));
        assert!(line_may_use(presets, &s, bare));
        // Once on a way, it is a vertex whatever its tags say.
        s.start_way(bare, cafe);
        assert!(line_may_use(presets, &s, cafe));
    }
}

#[cfg(test)]
mod incomplete_delete_tests {
    use super::*;
    use crate::osm::{Graph, Member, Node, Relation, Way};

    const WHY: &str = "This can't be deleted because it hasn't been fully downloaded.";

    /// A multipolygon of ring 10 and, unless `whole`, one that isn't loaded.
    fn app(whole: bool) -> App {
        let mut g = Graph::default();
        for id in 1..=3 {
            g.put(Entity::Node(Node { id, version: 1, lon: -0.1 + id as f64 * 1e-5, lat: 51.5 + (id % 2) as f64 * 1e-5, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3, 1], tags: Tags::new() }));
        let mut members = vec![Member { kind: Kind::Way, id: 10, role: "outer".into() }];
        if !whole {
            members.push(Member { kind: Kind::Way, id: 11, role: "outer".into() });
        }
        let tags = [("type".to_string(), "multipolygon".to_string())].into_iter().collect();
        g.put(Entity::Relation(Relation { id: 90, version: 1, members, tags }));
        let mut app = test_app();
        app.store.merge_loaded(g);
        app
    }

    #[test]
    fn a_partly_loaded_relation_cant_be_deleted() {
        let r = ERef::relation(90);
        let mut app = app(false);
        // What the inspector's button asks.
        assert_eq!(app.delete_blocked_why(r), Some(WHY));
        let item = app.menu_items(r).into_iter().find(|i| i.op == menu_ui::Op::Delete).unwrap();
        assert_eq!(item.disabled.as_deref(), Some(WHY));
        app.run_op(menu_ui::Op::Delete, r);
        assert_eq!(app.status, WHY);
        app.status.clear();
        app.multi = vec![ERef::node(1), r];
        app.delete_multi();
        assert_eq!(app.status, WHY);
        assert!(!app.store.has_changes());
    }

    #[test]
    fn a_complete_relation_still_deletes_with_its_rings() {
        let r = ERef::relation(90);
        let mut app = app(true);
        assert_eq!(app.delete_blocked_why(r), None);
        app.run_op(menu_ui::Op::Delete, r);
        assert!(app.store.cur.relations.is_empty() && app.store.cur.ways.is_empty() && app.store.cur.nodes.is_empty(), "{}", app.status);
    }
}

#[cfg(test)]
mod stale_cache_tests {
    use super::*;

    fn road(lon: f64) -> Graph {
        let mut g = Graph::default();
        for (id, lon) in [(1, lon), (2, lon + 0.0002)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 51.5, tags: Tags::new() }));
        }
        let tags: Tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2], tags }));
        g
    }

    /// Real frames until the map is built for the data.
    fn settle(app: &mut App, ctx: &egui::Context) {
        let t = Instant::now();
        loop {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 800.0))), ..Default::default() };
            let _ = ctx.run(raw, |ctx| eframe::App::update(app, ctx, &mut eframe::Frame::_new_kittest()));
            if app.origin.is_none() || (app.build_job.is_none() && app.segs_rev == app.store.revision) {
                return;
            }
            assert!(t.elapsed().as_secs() < 30, "the map is never built");
            std::thread::yield_now();
        }
    }

    #[test]
    fn every_server_switch_builds_the_new_map_and_leaves_nothing_of_the_old() {
        let mut app = test_app();
        app.shot = None;
        app.auto_load = false;
        // No imagery: nothing is fetched.
        app.tiles.source = app.tiles.sources.iter().position(|s| s.url.is_empty()).unwrap();
        app.origin = None;
        let ctx = egui::Context::default();
        app.merge_tile((0, 0), road(-0.1), 0);
        settle(&mut app, &ctx);
        assert!(!app.geo.segs.is_empty());
        for server in [1, 0, 1] {
            app.enter_server(server);
            assert!(app.geo.segs.is_empty() && app.live_geo.is_none() && app.added_geo.is_none());
            assert!(app.pois.is_empty() && app.area_labels.is_empty() && app.icon_vertices.is_empty());
            settle(&mut app, &ctx);
            let gen = app.geo_gen;
            app.merge_tile((0, 0), road(-0.1001), 0);
            settle(&mut app, &ctx);
            assert!(app.geo_gen > gen && !app.geo.segs.is_empty(), "the map of server {server} isn't built");
        }
    }

    #[test]
    fn a_revision_never_repeats() {
        let mut app = test_app();
        let mut seen = vec![app.store.revision];
        let mut next = |app: &App, what: &str| {
            assert!(app.store.revision > *seen.iter().max().unwrap(), "{what}: {} after {seen:?}", app.store.revision);
            seen.push(app.store.revision);
        };
        app.merge_tile((0, 0), road(-0.1), 0);
        next(&app, "load");
        app.store.move_node(1, -0.1001, 51.5);
        next(&app, "edit");
        for _ in 0..2 {
            app.toggle_original();
            next(&app, "original on");
            app.toggle_original();
            next(&app, "original off");
        }
        app.reset_data();
        next(&app, "clear");
        app.merge_tile((0, 0), road(-0.1), 0);
        next(&app, "load again");
    }
}

#[cfg(test)]
mod preset_cache_tests {
    use super::*;

    fn place(tags: &[(&str, &str)]) -> Graph {
        let mut g = Graph::default();
        let tags = tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.put(Entity::Node(Node { id: 1, version: 1, lon: -0.1, lat: 51.5, tags }));
        g
    }

    /// The preset of the one pin, checked against a match made afresh.
    fn pin(app: &mut App) -> Option<u32> {
        app.refresh_points();
        let tags = &app.store.cur.nodes[&1].tags;
        let fresh = app.presets.match_tags(tags, crate::presets::Geom::Point);
        assert_eq!(app.pois, [(1, fresh)]);
        fresh
    }

    #[test]
    fn a_reload_without_versions_matches_the_new_type() {
        let mut app = test_app();
        app.store.merge_loaded(place(&[("shop", "bakery")]));
        let bakery = pin(&mut app);
        app.reset_data();
        app.store.merge_loaded(place(&[("shop", "chemist")]));
        assert_ne!(pin(&mut app), bakery);
    }

    #[test]
    fn a_tag_added_by_a_later_load_is_matched() {
        let mut app = test_app();
        app.store.merge_loaded(place(&[("name", "Corner")]));
        let plain = pin(&mut app);
        app.store.merge_loaded(place(&[("name", "Corner"), ("shop", "chemist")]));
        assert_ne!(pin(&mut app), plain);
    }
}
