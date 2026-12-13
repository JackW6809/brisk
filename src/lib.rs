//! Brisk: a native OpenStreetMap editor that draws the map on the GPU.

/// A settings file in ~/.config/brisk. Brisk used to be called mapedit, so
/// a file that only exists in ~/.config/mapedit is still used from there.
pub fn config_file(name: &str) -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let new = home.join(".config/brisk").join(name);
    let old = home.join(".config/mapedit").join(name);
    Some(if !new.exists() && old.exists() { old } else { new })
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
pub mod features;
pub mod fonts;
pub mod cookie_session;
pub mod custom_data;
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
pub mod presets;
pub mod region;
pub mod review;
mod run;
pub use run::run;
pub mod render;
pub mod secrets;
pub mod seed;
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
pub mod upgrade;
pub mod validate;
