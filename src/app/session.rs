//! Remembers where you left off: the server, the map view, the window,
//! the imagery, the overlays and feature toggles. Saved to
//! ~/.config/brisk/session.json while Brisk runs and when it closes, and
//! put back the next time it opens. Unsaved edits are not part of it
//! (saved_edits.rs keeps those).
//!
//! Screenshot and benchmark runs (--shot, --bench) and `--fresh` neither
//! read nor write it, so test runs never change your saved state.

use super::*;
use serde::{Deserialize, Serialize};

/// How often the state is checked for changes and saved.
const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedSession {
    /// Demo mode (OSM and the local test server only, nothing from plugins).
    pub demo: Option<bool>,
    /// The server, by its API URL (and name, for two servers on one URL).
    pub server_url: Option<String>,
    pub server_name: Option<String>,
    /// Map centre and zoom.
    pub view: Option<[f64; 3]>,
    /// Window size and position, in points.
    pub window_size: Option<[f32; 2]>,
    pub window_pos: Option<[f32; 2]>,
    /// Imagery picked for OSM servers, by name.
    pub imagery_osm: Option<String>,
    pub imagery_opacity: Option<f32>,
    /// Imagery offsets by source name, in metres east and north.
    pub imagery_offsets: Option<crate::imagery_offset::Offsets>,
    /// Map features hidden, for OSM (a plugin keeps its own).
    pub hidden_osm: Option<Vec<String>>,
    pub auto_load: Option<bool>,
    pub map_follows_panel: Option<bool>,
    pub check_all: Option<bool>,
    pub lock_geometry: Option<bool>,
    /// The side-panel pane that was open.
    pub pane: Option<String>,
    /// The side panel's width, once the user has dragged it.
    pub side_width: Option<f32>,
    /// Custom map data: the file path or URL, and whether it is shown.
    pub custom_data: Option<String>,
    pub custom_data_show: Option<bool>,
    /// The OpenStreetMap notes and Osmose issues layers.
    pub notes_layer: Option<bool>,
    pub osmose_layer: Option<bool>,
    /// Street-level photo layers: Panoramax, Mapillary.
    pub street_photos: Option<[bool; 2]>,
    /// Feature types chosen last (preset ids, newest first), for OSM (a
    /// plugin keeps its own). Older sessions don't have them.
    #[serde(default)]
    pub recent_presets_osm: Vec<String>,
    /// Saved changeset comments; `None` until the user changes the list.
    #[serde(default)]
    pub saved_comments: Option<Vec<String>>,
    /// Keep the comment and sources after an upload; `None` is off.
    #[serde(default)]
    pub keep_upload_settings: Option<bool>,
    /// What the plugins keep (`Plugin::save_session`), each under its own
    /// top-level key, and any key this build doesn't know.
    #[serde(flatten)]
    pub plugin_values: serde_json::Map<String, serde_json::Value>,
}

impl SavedSession {
    /// What the plugin that saved `key` kept, if the session has it.
    pub fn plugin_value(&self, key: &str) -> Option<&serde_json::Value> {
        self.plugin_values.get(key)
    }
}

fn path() -> Option<std::path::PathBuf> {
    crate::config_file("session.json")
}

impl SavedSession {
    /// The saved state, or an empty one if there is none (or it can't be read).
    pub fn load() -> SavedSession {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn store(&self) -> anyhow::Result<()> {
        let path = path().ok_or_else(|| anyhow::anyhow!("no home folder"))?;
        // Readable only by you: it names your servers and data sources.
        crate::cookie_session::write_private(&path, serde_json::to_string_pretty(self)?.as_bytes(), "json.tmp")
    }

    /// The index of the saved server in this list, if it is still there.
    pub fn server_index(&self, servers: &[Server]) -> Option<usize> {
        let url = self.server_url.as_deref()?;
        servers
            .iter()
            .position(|s| s.url == url && Some(s.name.as_str()) == self.server_name.as_deref())
            .or_else(|| servers.iter().position(|s| s.url == url))
    }
}

fn pane_name(p: Pane) -> &'static str {
    match p {
        Pane::Start => "start",
        Pane::Background => "background",
        Pane::MapData => "data",
        Pane::Features => "features",
        Pane::Issues => "issues",
        Pane::Save => "save",
        Pane::Help => "help",
        Pane::Plugin(id) => id,
    }
}

/// Panes worth reopening. Save starts from scratch each time, so it isn't;
/// nor are a plugin's, as one can start a sign-in (use --pane <id>).
fn pane_from(name: &str) -> Option<Pane> {
    Some(match name {
        "background" => Pane::Background,
        "data" => Pane::MapData,
        "features" => Pane::Features,
        "issues" => Pane::Issues,
        "help" => Pane::Help,
        _ => return None,
    })
}

impl App {
    /// Puts back what `snapshot` saved. The server, view, window and road
    /// colours are applied in main (before the window opens); command-line
    /// options are applied after this, so they win.
    pub(super) fn restore_session(&mut self, s: &SavedSession) {
        if let Some(name) = &s.imagery_osm {
            if let Some(i) = self.tiles.sources.iter().position(|src| &src.name == name) {
                self.tiles.source = i;
            }
        }
        if let Some(o) = s.imagery_opacity {
            self.tiles.opacity = o.clamp(0.0, 1.0);
        }
        if let Some(offsets) = &s.imagery_offsets {
            self.tiles.offsets = offsets
                .iter()
                .filter(|(_, m)| m.iter().all(|v| v.is_finite()))
                .map(|(k, m)| (k.clone(), crate::imagery_offset::nudged(*m, [0.0, 0.0])))
                .collect();
        }
        self.recent_presets.set(crate::recent_presets::OSM_NAME, &s.recent_presets_osm);
        self.saved_comments = s.saved_comments.as_deref().map(crate::saved_comments::clean);
        self.keep_upload_settings = s.keep_upload_settings.unwrap_or(false);
        if let Some(h) = &s.hidden_osm {
            self.features.set_hidden(crate::features::OSM_NAME, crate::features::OSM, h);
        }
        self.auto_load = s.auto_load.unwrap_or(self.auto_load);
        self.map_follows_panel = s.map_follows_panel.unwrap_or(self.map_follows_panel);
        self.qa.notes_on = s.notes_layer.unwrap_or(self.qa.notes_on);
        self.qa.osmose_on = s.osmose_layer.unwrap_or(self.qa.osmose_on);
        self.geometry_locked = s.lock_geometry.unwrap_or(self.geometry_locked);
        if s.check_all == Some(true) {
            self.issue_scope = crate::validate::Scope::Everything;
        }
        self.with_plugins(|p, app| p.load_session(app, s));
        self.side_width = s.side_width.filter(|w| w.is_finite() && *w >= 100.0 && *w <= 4000.0);
        if let Some(p) = s.pane.as_deref().and_then(pane_from) {
            self.pane = p;
            self.rail_open = true;
        }
        self.redraw_roads();
    }

    /// The state to save now.
    fn snapshot(&self, ctx: &egui::Context) -> SavedSession {
        let server = &self.servers[self.server];
        let (lon, lat) = unproject(self.cam.center);
        let source_name = |t: &Tiles| t.sources.get(t.source).map(|s| s.name.clone());
        // While a plugin shows its own imagery list, the standard one is set aside.
        let osm = match &self.osm_tiles {
            None => source_name(&self.tiles),
            Some(t) => source_name(t),
        };
        let (size, pos) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect.map(|r| [r.width(), r.height()]), v.outer_rect.map(|r| [r.left(), r.top()]))
        });
        let previous = self.session_saved.clone().unwrap_or_default();
        let demo = crate::demo::on();
        // What the plugins keep; in demo mode, what was kept before it.
        // Keys no plugin in this build owns are kept as they were, so a
        // build without a plugin doesn't wipe that plugin's settings.
        let mut plugin_values = previous.plugin_values.clone();
        for (key, value) in self.plugins.iter().flat_map(|p| p.save_session(self)) {
            let kept = if demo { previous.plugin_value(key).cloned() } else { Some(value) };
            plugin_values.extend(kept.map(|v| (key.to_string(), v)));
        }
        SavedSession {
            demo: Some(demo),
            server_url: Some(server.url.clone()),
            server_name: Some(server.name.clone()),
            view: Some([lon, lat, self.cam.zoom]),
            // Minimised or not reported: keep what was saved before.
            window_size: size.filter(|s| s[0] > 100.0 && s[1] > 100.0).or(previous.window_size),
            window_pos: pos.or(previous.window_pos),
            imagery_osm: osm.or(previous.imagery_osm),
            imagery_opacity: Some(self.tiles.opacity),
            imagery_offsets: Some(self.tiles.offsets.clone()),
            hidden_osm: Some(self.features.hidden_keys(crate::features::OSM_NAME, crate::features::OSM)),
            auto_load: Some(self.auto_load),
            map_follows_panel: Some(self.map_follows_panel),
            check_all: Some(self.issue_scope == crate::validate::Scope::Everything),
            lock_geometry: Some(self.geometry_locked),
            pane: if demo && matches!(self.pane, Pane::Plugin(_)) { previous.pane.clone() } else { Some(pane_name(self.pane).to_string()) },
            side_width: self.side_width.map(|w| w.round()),
            custom_data: self.custom.source.clone(),
            custom_data_show: Some(self.custom.show),
            notes_layer: Some(self.qa.notes_on),
            osmose_layer: Some(self.qa.osmose_on),
            street_photos: Some(self.photos.show),
            recent_presets_osm: self.recent_presets.list(crate::recent_presets::OSM_NAME).to_vec(),
            saved_comments: self.saved_comments.clone(),
            keep_upload_settings: Some(self.keep_upload_settings),
            plugin_values,
        }
    }

    /// Saves the state if it changed (checked about once a second), or
    /// now with `force` (when Brisk closes).
    pub(super) fn save_session(&mut self, ctx: &egui::Context, force: bool) {
        if !self.session_on || (!force && self.session_checked.elapsed() < SAVE_EVERY) {
            return;
        }
        self.session_checked = Instant::now();
        let now = self.snapshot(ctx);
        if self.session_saved.as_ref() == Some(&now) {
            return;
        }
        match now.store() {
            Ok(()) => self.session_saved = Some(now),
            Err(e) => {
                eprintln!("couldn't save session: {e}");
                // Don't retry every second.
                self.session_saved = Some(now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_presets_round_trip_and_old_files_load() {
        let mut s = SavedSession { recent_presets_osm: vec!["a".into(), "b".into()], ..Default::default() };
        s.plugin_values.insert("recent_presets_other".into(), serde_json::json!(["g"]));
        let back: SavedSession = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        let old: SavedSession = serde_json::from_str(r#"{"view":[-2.4,52.6,17.0]}"#).unwrap();
        assert!(old.recent_presets_osm.is_empty() && old.plugin_values.is_empty());
    }

    #[test]
    fn saved_comments_round_trip_and_old_files_load() {
        for v in [None, Some(vec![]), Some(vec!["a".to_string()])] {
            let s = SavedSession { saved_comments: v, ..Default::default() };
            let back: SavedSession = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(back, s);
        }
        let old: SavedSession = serde_json::from_str(r#"{"view":[-2.4,52.6,17.0]}"#).unwrap();
        assert_eq!(old.saved_comments, None);
    }

    #[test]
    fn keep_upload_settings_round_trip_and_old_files_load() {
        for v in [None, Some(false), Some(true)] {
            let s = SavedSession { keep_upload_settings: v, ..Default::default() };
            let back: SavedSession = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(back, s);
        }
        let old: SavedSession = serde_json::from_str(r#"{"view":[-2.4,52.6,17.0]}"#).unwrap();
        assert_eq!(old.keep_upload_settings, None);
    }

    #[test]
    fn side_width_defaults_follow_the_window() {
        assert_eq!(side_panel_default(600.0), 240.0);
        assert_eq!(side_panel_default(1020.0), 340.0);
        assert_eq!(side_panel_default(3000.0), 400.0);
    }

    #[test]
    fn side_width_round_trips_and_old_files_load() {
        let s = SavedSession { side_width: Some(333.0), ..Default::default() };
        let back: SavedSession = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.side_width, Some(333.0));
        let old: SavedSession = serde_json::from_str(r#"{"view":[-2.4,52.6,17.0]}"#).unwrap();
        assert_eq!(old.side_width, None);
    }

    #[test]
    fn server_found_by_url_then_name() {
        let s = |name: &str, url: &str| Server { name: name.into(), url: url.into(), ..Default::default() };
        let servers = vec![s("OSM", "https://a"), s("First", "https://g"), s("Second", "https://g")];
        let mut saved = SavedSession { server_url: Some("https://g".into()), server_name: Some("Second".into()), ..Default::default() };
        assert_eq!(saved.server_index(&servers), Some(2));
        saved.server_name = Some("Renamed".into());
        assert_eq!(saved.server_index(&servers), Some(1));
        saved.server_url = Some("https://gone".into());
        assert_eq!(saved.server_index(&servers), None);
    }

    #[test]
    fn old_or_partial_files_still_load() {
        let s: SavedSession = serde_json::from_str(r#"{"view":[-2.4,52.6,17.0],"unknown":1}"#).unwrap();
        assert_eq!(s.view, Some([-2.4, 52.6, 17.0]));
        assert_eq!(s.server_url, None);
        assert_eq!(s.plugin_value("unknown"), Some(&serde_json::json!(1)));
    }

    #[test]
    fn imagery_offsets_round_trip() {
        let offsets: crate::imagery_offset::Offsets = [("Bing Maps Aerial".to_string(), [1.5, -0.5])].into_iter().collect();
        let s = SavedSession { imagery_offsets: Some(offsets.clone()), ..Default::default() };
        let back: SavedSession = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.imagery_offsets, Some(offsets));
    }

    #[test]
    fn plugin_values_keep_their_top_level_keys() {
        let s: SavedSession = serde_json::from_str(r#"{"view":[1.0,2.0,3.0],"layer":{"on":true}}"#).unwrap();
        assert_eq!(s.plugin_value("layer"), Some(&serde_json::json!({"on": true})));
        let text = serde_json::to_string(&s).unwrap();
        let back: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["layer"]["on"], true);
        assert_eq!(back["view"][0], 1.0);
        assert_eq!(serde_json::from_str::<SavedSession>(&text).unwrap(), s);
    }
}
