//! Brisk: a native OpenStreetMap editor that draws the map on the GPU.

/// Brisk's settings folder: ~/.config/brisk (Windows: %APPDATA%\Brisk).
/// `None` when the system names no home folder.
pub fn config_dir() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        Some(std::path::PathBuf::from(std::env::var_os("APPDATA")?).join("Brisk"))
    }
    #[cfg(not(windows))]
    {
        Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config/brisk"))
    }
}

/// The settings folder as text for messages: "~/.config/brisk", or the
/// real folder on Windows.
pub fn config_dir_text() -> String {
    #[cfg(windows)]
    {
        config_dir().map_or_else(|| "%APPDATA%\\Brisk".into(), |d| d.display().to_string())
    }
    #[cfg(not(windows))]
    {
        "~/.config/brisk".into()
    }
}

/// A settings file in the settings folder. Brisk used to be called mapedit,
/// so (off Windows) a file that only exists in ~/.config/mapedit is still
/// used from there.
pub fn config_file(name: &str) -> Option<std::path::PathBuf> {
    let new = config_dir()?.join(name);
    #[cfg(windows)]
    {
        Some(new)
    }
    #[cfg(not(windows))]
    {
        let old = std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config/mapedit").join(name);
        Some(if !new.exists() && old.exists() { old } else { new })
    }
}

/// A settings file's path for messages: "~/.config/brisk/servers.json".
pub fn config_file_text(name: &str) -> String {
    #[cfg(windows)]
    {
        format!("{}\\{name}", config_dir_text())
    }
    #[cfg(not(windows))]
    {
        format!("{}/{name}", config_dir_text())
    }
}

/// Key names the way this computer writes them. Labels are written for
/// the Mac (⌘, ⇧ and ⌥); elsewhere ⌘ reads Ctrl, as it is the key that
/// egui's command shortcuts use.
pub fn keys(label: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(target_os = "macos") {
        return label.into();
    }
    label.replace("Shift-⌘", "Ctrl+Shift+").replace("⌘⇧", "Ctrl+Shift+").replace('⌘', "Ctrl+").replace("⇧", "Shift+").replace('⌥', "Alt").into()
}

/// Demo mode: only OpenStreetMap and the local test server, with nothing
/// a plugin adds anywhere (no plugin servers or content). Set at
/// start (--demo, or last time's session) and from the Map data pane.
pub mod demo {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ON: AtomicBool = AtomicBool::new(false);

    pub fn on() -> bool {
        ON.load(Ordering::Relaxed)
    }

    pub fn set(on: bool) {
        ON.store(on, Ordering::Relaxed);
    }
}

pub mod app;
pub mod appearance;
pub mod editor;
pub mod export;
pub mod filedialog;
pub mod features;
pub mod fonts;
pub mod cookie_session;
pub mod custom_data;
pub mod custom_imagery;
pub mod datefmt;
pub mod dataset;
pub mod geo;
pub mod http;
pub mod imagery_offset;
pub mod index;
pub mod location;
pub mod measure;
pub mod mvt;
pub mod next_address;
pub mod notes;
pub mod opening_hours;
pub mod pacing;
pub mod osm;
pub mod osmose;
pub mod recent_presets;
pub mod saved_comments;
pub mod presets;
pub mod region;
mod region_borders;
pub mod review;
mod run;
pub use run::run;
pub mod render;
pub mod secrets;
pub mod seed;
pub mod stacks;
pub mod selftest;
pub mod streetlevel;
pub mod style;
pub mod plugin;
pub mod taginfo;
/// Helpers for tests, here and in plugin crates (feature `test-support`).
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod turns;
pub mod tiles;
pub mod update_check;
pub mod upgrade;
pub mod validate;
