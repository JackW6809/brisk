//! Plugins: code compiled in alongside the editor that adds to it without
//! the editor knowing about it. A plugin gets `&mut App` in each hook, so
//! its own state lives in the plugin struct and the editor is reached
//! through `App`'s `pub` items.

use crate::app::{App, Options, SavedSession};
use crate::appearance::Appearance;
use crate::dataset::Dataset;
use crate::editor::FieldType;
use crate::osm::api::Server;
use crate::osm::backend::ServerBackend;
use crate::validate::{Issue, Scope};
use anyhow::{Context, Result};
use eframe::egui::{self, Color32, Pos2, Rect};
use std::sync::Arc;

/// A side pane a plugin adds, with a button on the rail down the left edge.
#[derive(Clone, Copy, Debug)]
pub struct PaneSpec {
    /// Names the pane in `pane_ui` and on the command line (`--pane <id>`).
    pub id: &'static str,
    /// The heading shown over the pane's body.
    pub title: &'static str,
    /// The rail button's icon.
    pub icon: &'static str,
}

/// How a plugin pane's rail button looks right now. A pane with no button
/// (see [`Plugin::pane_button`]) is left off the rail.
#[derive(Clone, Debug)]
pub struct PaneButton {
    /// The hover text.
    pub tip: String,
    /// A count drawn in a coloured dot on the button's corner (nothing at 0).
    pub badge: Option<(usize, Color32)>,
}

/// Where in the map's drawing order a plugin draws (see [`Plugin::draw`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawSlot {
    /// Just before the imagery is drawn (a plugin that swaps the imagery
    /// list for its own does it here).
    Imagery,
    /// Straight over the imagery, under the map data.
    OverImagery,
    /// Over the pins and labels, under custom data, notes and photo markers.
    OverPins,
    /// Over everything else the map draws, under the ruler and the windows.
    Top,
    /// The floating windows: over the map's buttons, under the custom data
    /// and photo windows and the right-click menu.
    OverControls,
    /// The floating windows over the right-click menu.
    OverMenu,
}

/// A question to ask before features are deleted (see
/// [`Plugin::delete_prompt`]).
#[derive(Clone, Debug, PartialEq)]
pub struct DeletePrompt {
    pub title: String,
    pub text: String,
    /// The choices: what is shown, and the note kept with the deletion.
    pub options: Vec<(String, String)>,
    /// The features the chosen note is kept for.
    pub applies_to: Vec<crate::osm::ERef>,
}

/// A part of the editor's own panes that a plugin can add to or take over
/// (see [`Plugin::pane_section`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneSection {
    /// The Background pane, under the opacity and offset controls. A plugin
    /// that takes it over replaces the note about adding imagery.
    Background,
    /// The sign-in controls in the Map data pane, under the server's
    /// address. A plugin that takes it over replaces the editor's own.
    SignIn,
    /// The end of the Map data pane's layers, before Demo mode.
    MapData,
}

/// What a plugin's lock on saving and on changing geometry says (see
/// [`Plugin::save_blocked`]). The same fact, worded for where it is told.
#[derive(Clone, Debug, PartialEq)]
pub struct EditLock {
    /// For the status line when Upload is tried.
    pub upload: String,
    /// For the status line when ⌘S is pressed.
    pub save_key: String,
    /// For the status line when a geometry operation is tried.
    pub geometry: String,
}

/// What an id typed in the search box looks for (see [`Plugin::id_search`]):
/// features whose tag `tag` lists `value` (among values joined with `;`).
#[derive(Clone, Debug)]
pub struct IdSearch {
    pub tag: &'static str,
    pub value: String,
}

/// A place search a plugin offers (see [`Plugin::place_search`]).
#[derive(Clone)]
pub struct PlaceSearch {
    /// What the search covers, for the row that starts it.
    pub label: String,
    /// Looks the text up; runs on a background thread.
    pub search: Arc<dyn Fn(&str) -> Result<Vec<Place>, String> + Send + Sync>,
}

/// One result of a place search.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub title: String,
    /// The row's second line.
    pub detail: String,
    pub lon: f64,
    pub lat: f64,
}

/// Which point in the map click's order a plugin is asked about it (see
/// [`Plugin::map_click`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickSlot {
    /// Before street-level photo dots and custom data take the click.
    Markers,
    /// After custom data, before the click selects a feature of the map.
    Layers,
}

/// A row a plugin adds to the Help pane's shortcut list (see
/// [`Plugin::shortcut_rows`]).
#[derive(Clone, Copy, Debug)]
pub struct ShortcutRow {
    /// The keys text of the editor's row this one goes after.
    pub after: &'static str,
    pub keys: &'static str,
    pub what: &'static str,
}

/// A compiled-in extension. Every hook has a do-nothing default.
pub trait Plugin {
    /// A short name, for logs.
    fn name(&self) -> &str;

    /// The server kinds the plugin adds (one backend per `kind` string in
    /// servers.json). Asked once, by [`install`], before anything else runs.
    fn server_backends(&self) -> Vec<Box<dyn ServerBackend>> {
        Vec::new()
    }

    /// How the editor treats the data of `server`: its presets, feature
    /// groups and inspector settings. `None` for data it has no say over
    /// (OSM's). Asked when the server changes.
    fn dataset(&self, _server: &Server) -> Option<Arc<dyn Dataset>> {
        None
    }

    /// How the plugin's data looks on the map. Asked once, by [`install`].
    fn appearance(&self) -> Option<Arc<dyn Appearance>> {
        None
    }

    /// The preset field types the plugin draws in the inspector. Asked
    /// once, by [`install`].
    fn field_types(&self) -> Vec<FieldType> {
        Vec::new()
    }

    /// The editor's own checks of the map data replaced by the plugin's
    /// own, for the server in use: the issues, or `None` to leave them to
    /// the editor (`extra_issues` adds to either).
    fn validate(&self, _app: &App, _scope: Scope) -> Option<Vec<Issue>> {
        None
    }

    /// Before the fields of the selected feature are drawn (`multi`: of a
    /// selection of several, `r` the first): loads what the plugin's field
    /// widgets need.
    fn inspector_prepare(&mut self, _app: &mut App, _ctx: &egui::Context, _r: crate::osm::ERef, _multi: bool) {}

    /// A command line subcommand (`brisk <name> ...`, `args` including the
    /// name). `None` if it isn't one of the plugin's.
    fn cli_command(&mut self, _name: &str, _args: &[String]) -> Option<Result<()>> {
        None
    }

    /// Reads the plugin's own command line flags when the app starts, and
    /// puts right whatever process-wide state they set. `session` is what
    /// was saved last time, if it is being used.
    fn parse_args(&mut self, _args: &[String], _session: Option<&SavedSession>) -> Result<()> {
        Ok(())
    }

    /// Puts what `parse_args` read into the app's start options.
    fn start_options(&mut self, _opts: &mut Options) {}

    /// Once per frame, before the editor draws anything: windows, polling
    /// and anything else that has to run on every frame.
    fn frame(&mut self, _app: &mut App, _ctx: &egui::Context) {}

    /// Once, when the app has been built and before a saved session is put
    /// back: sets the plugin's state up.
    fn start(&mut self, _app: &mut App) {}

    /// The side panes the plugin adds, in rail order (after the editor's own
    /// and before the ones the editor still adds itself).
    fn panes(&self) -> Vec<PaneSpec> {
        Vec::new()
    }

    /// The rail button of pane `id`, or `None` to leave it off the rail now.
    fn pane_button(&self, _id: &str, _app: &App) -> Option<PaneButton> {
        None
    }

    /// Draws the body of pane `id` in the side panel.
    fn pane_ui(&mut self, _id: &str, _app: &mut App, _ui: &mut egui::Ui) {}

    /// The heading of pane `id` right now, where it differs from the
    /// [`PaneSpec`]'s.
    fn pane_title(&self, _id: &str, _app: &App) -> Option<&'static str> {
        None
    }

    /// Adds to a part of the editor's own panes. True if the plugin took
    /// the part over (so the editor leaves its own out).
    fn pane_section(&mut self, _section: PaneSection, _app: &mut App, _ui: &mut egui::Ui) -> bool {
        false
    }

    /// Buttons for the toolbar, between the undo and clear buttons and
    /// Lock Geometry. If it adds any it ends with a separator.
    fn toolbar(&mut self, _app: &mut App, _ui: &mut egui::Ui) {}

    /// Buttons under the map's button column. `at` is the column's left and
    /// the first free y, `size` a button's width and height.
    fn control_buttons(&mut self, _app: &mut App, _ui: &mut egui::Ui, _at: Pos2, _size: f32) {}

    /// How far the buttons [`Plugin::control_buttons`] adds extend the
    /// column down (labels keep clear of it).
    fn control_buttons_height(&self, _app: &App, _size: f32) -> f32 {
        0.0
    }

    /// A banner across the top of the map; `rect` is the map's rectangle.
    fn banner(&mut self, _app: &mut App, _ui: &mut egui::Ui, _rect: Rect) {}

    /// How far the banner pushes the map's controls and search box down.
    fn banner_height(&self, _app: &App) -> f32 {
        0.0
    }

    /// Floating windows, once per frame after the map panel (so over every
    /// window drawn in it).
    fn windows(&mut self, _app: &mut App, _ctx: &egui::Context) {}

    /// Once per frame after this frame's map data has been checked, before
    /// the toolbar and panels are drawn: whatever depends on the data and
    /// the view as they are now.
    fn after_load(&mut self, _app: &mut App, _ctx: &egui::Context) {}

    /// Draws the map's data in place of the editor, when the plugin shows
    /// the map some other way. True if it did (the editor then doesn't).
    fn draw_map(&mut self, _app: &mut App, _ctx: &egui::Context, _painter: &egui::Painter, _rect: Rect) -> bool {
        false
    }

    /// The map tiles in view that the editor is loading data for (when it
    /// loads as the map moves).
    fn view_tiles(&mut self, _app: &mut App, _ctx: &egui::Context, _tiles: &[(u32, u32)]) {}

    /// The map data is being read again from the server.
    fn refreshed(&mut self, _app: &mut App) {}

    /// The server in use changed (or the app started on one): `app.api` is
    /// the new one.
    fn server_changed(&mut self, _app: &mut App) {}

    /// A save to the server went through, and the map is being read again.
    fn saved(&mut self, _app: &mut App) {}

    /// Brisk is closing (the window's button or Quit), and the unsaved edits
    /// and the session are written already. No more frames are run, and the
    /// process ends when every plugin has returned: finish here whatever
    /// mustn't be left half done. It can't be refused, so bound any wait.
    fn quitting(&mut self, _app: &mut App) {}

    /// Why saving can't go ahead now, and the geometry is locked, if it
    /// can't: asked often, so keep it cheap. (The Save button is hidden.)
    fn save_blocked(&self, _app: &App) -> Option<EditLock> {
        None
    }

    /// A question to ask before `refs` are deleted: the user picks one of the
    /// options (or cancels, and nothing is deleted), and the note is kept
    /// with each of `applies_to` (`Store::delete_note`).
    fn delete_prompt(&self, _app: &App, _refs: &[crate::osm::ERef]) -> Option<DeletePrompt> {
        None
    }

    /// A click on the map in the tool `id` (`Mode::Plugin(id)`), at `at`
    /// (Mercator metres).
    fn mode_click(&mut self, _id: &'static str, _app: &mut App, _at: [f64; 2]) {}

    /// What to tell the user to do in the tool `id`.
    fn mode_hint(&self, _id: &'static str, _app: &App) -> Option<String> {
        None
    }

    /// Files dropped on the window this frame.
    fn dropped_files(&mut self, _app: &mut App, _ctx: &egui::Context, _files: &[egui::DroppedFile]) {}

    /// An id typed in the search box that means a lookup by tag.
    fn id_search(&self, _query: &str) -> Option<IdSearch> {
        None
    }

    /// A search for places anywhere on the current server, beyond the loaded data.
    fn place_search(&self, _app: &App) -> Option<PlaceSearch> {
        None
    }

    /// True while road signs of the plugin's are shown on the roads.
    fn road_signs_on(&self, _app: &App) -> bool {
        false
    }

    /// The text of the sign for a road's two directions (with and against
    /// its drawing direction), if it has one.
    fn road_signs(&self, _tags: &crate::osm::Tags) -> Option<(Option<String>, Option<String>)> {
        None
    }

    /// Draws on the map, once per frame for each slot, in the editor's own
    /// drawing order. `rect` is the map's rectangle, `hover` the pointer's
    /// place over it. Anything per frame that needs the rectangle (polling
    /// a layer, starting a read of the view) goes here too.
    fn draw(&mut self, _slot: DrawSlot, _app: &mut App, _ctx: &egui::Context, _painter: &egui::Painter, _rect: Rect, _hover: Option<Pos2>) {}

    /// Keyboard shortcuts, asked where the editor handles its own (only when
    /// no text field has the keyboard).
    fn keys(&mut self, _app: &mut App, _ctx: &egui::Context) {}

    /// Rows the plugin adds to the Help pane's shortcut list. Each says
    /// which of the editor's own rows (by its keys text) it goes after;
    /// rows after one that isn't there go at the end. Demo mode hides them.
    fn shortcut_rows(&self) -> Vec<ShortcutRow> {
        Vec::new()
    }

    /// Values the plugin adds to the changeset `source` list, as (value,
    /// label). Demo mode leaves them out of the list to pick from.
    fn source_presets(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    /// True when the pointer at `p` (screen point, in Browse mode) is over
    /// something of the plugin's that takes clicks: nothing under it is
    /// hovered, and the cursor becomes a pointing hand.
    fn hover_hit(&self, _app: &App, _p: Pos2, _rect: Rect) -> bool {
        false
    }

    /// True when a marker of the plugin that sits over the map is at `p`: a
    /// drag that starts there doesn't move features.
    fn marker_hit(&self, _app: &App, _p: Pos2, _rect: Rect) -> bool {
        false
    }

    /// True while the plugin is taking map clicks to place something. The
    /// map then only picks points: no lasso, drag, double-click, menu or
    /// key may change the features under it.
    fn placing(&self) -> bool {
        false
    }

    /// A click on the map (`pos` is where, if known), asked at the point of
    /// the click order `slot` names. True when the plugin took it.
    fn map_click(&mut self, _slot: ClickSlot, _app: &mut App, _ctx: &egui::Context, _pos: Option<Pos2>, _rect: Rect) -> bool {
        false
    }

    /// Escape was pressed with nothing else to cancel: closes what a map
    /// click opened. True if something closed.
    fn on_escape(&mut self, _app: &mut App) -> bool {
        false
    }

    /// A click on empty map: closes what a map click opened (and folds the
    /// panel again if the click was what opened it).
    fn on_empty_click(&mut self, _app: &mut App) {}

    /// Sections under a selected feature's tags and turn restrictions in
    /// the side panel (`e` is the feature `r`).
    fn inspector_ui(&mut self, _app: &mut App, _ui: &mut egui::Ui, _r: crate::osm::ERef, _e: &crate::osm::Entity) {}

    /// More issues for the Issues pane and the Save check, on top of the
    /// editor's own.
    fn extra_issues(&self, _app: &App) -> Vec<Issue> {
        Vec::new()
    }

    /// Background reads in flight. Screenshot and benchmark runs wait until
    /// none are.
    fn loading(&self) -> usize {
        0
    }

    /// Why demo mode can't be switched now, if it can't.
    fn demo_blocked(&self, _app: &App) -> Option<&'static str> {
        None
    }

    /// Demo mode was switched (`on`): starts the plugin's state afresh, and
    /// gets back what the session kept for it when it goes off.
    fn demo_changed(&mut self, _app: &mut App, _on: bool) {}

    /// What to keep in session.json for the plugin: top-level keys and
    /// their values. Asked once a second; nothing is written until it
    /// changes. In demo mode the values saved before it are kept instead.
    fn save_session(&self, _app: &App) -> Vec<(&'static str, serde_json::Value)> {
        Vec::new()
    }

    /// Puts back what `save_session` kept (the session is only given when
    /// one is in use), then lets the command line flags win again.
    fn load_session(&mut self, _app: &mut App, _saved: &SavedSession) {}

    /// Screenshot runs, once everything has loaded: does what the command
    /// line asked for at the start. True if it did something (the run then
    /// waits for the map to settle again).
    fn bench_start(&mut self, _app: &mut App, _ctx: &egui::Context) -> bool {
        false
    }

    /// Screenshot runs (`--pick`): like [`Plugin::bench_pick`], but for a
    /// marker that takes the click before anything else of the map does.
    /// `tip` is just above the point.
    fn bench_marker(&mut self, _app: &mut App, _ctx: &egui::Context, _tip: Pos2, _rect: Rect) -> Option<String> {
        None
    }

    /// Screenshot runs (`--pick`): picks what the plugin has at `at` (a
    /// screen point) in place of selecting a feature, and says what it was
    /// for the log (`PICK <text>`).
    fn bench_pick(&mut self, _app: &mut App, _ctx: &egui::Context, _at: Pos2, _rect: Rect) -> Option<String> {
        None
    }
}

/// Registers what the plugins add to the process as a whole (the server
/// backends, how their data looks, their inspector field types). Call it
/// first thing in `main`, before servers.json is read.
pub fn install(plugins: &[Box<dyn Plugin>]) {
    crate::osm::backend::register(plugins.iter().flat_map(|p| p.server_backends()).collect());
    crate::appearance::register(plugins.iter().filter_map(|p| p.appearance()).collect());
    crate::editor::register_field_types(plugins.iter().flat_map(|p| p.field_types()).collect());
}

/// The value after a command line flag, if the flag is there.
pub fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// `n` comma-separated numbers.
pub fn floats(s: &str, n: usize) -> Result<Vec<f64>> {
    let v: Vec<f64> = s.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().context("bad number")?;
    if v.len() != n {
        anyhow::bail!("expected {n} comma-separated numbers");
    }
    Ok(v)
}
