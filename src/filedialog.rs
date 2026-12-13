//! The system's open and save dialogs (macOS, Windows, and Linux through the
//! desktop's file chooser portal). Both block until the person answers, so
//! call them where waiting is fine.

use std::path::PathBuf;

/// Kinds of file to offer: a name for the list and the extensions it
/// covers, without dots (`("GPX", &["gpx"])`).
pub type Filter<'a> = (&'a str, &'a [&'a str]);

fn dialog(title: &str, filters: &[Filter]) -> rfd::FileDialog {
    let mut d = rfd::FileDialog::new().set_title(title);
    for (name, exts) in filters {
        d = d.add_filter(*name, exts);
    }
    d
}

/// Asks which file to open. `None` when cancelled (or when the system has
/// no dialog to show).
pub fn open_file(title: &str, filters: &[Filter]) -> Option<PathBuf> {
    dialog(title, filters).pick_file()
}

/// Asks what to call a new file. `None` when cancelled (or when the system
/// has no dialog to show).
pub fn save_file(title: &str, default_name: &str, filters: &[Filter]) -> Option<PathBuf> {
    dialog(title, filters).set_file_name(default_name).save_file()
}
