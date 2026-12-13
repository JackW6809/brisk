//! The feature types you chose last, offered first in the type picker.
//! Kept apart for OSM and for each plugin's data, which have different
//! preset sets, and saved in the session file. Presets are remembered by
//! id, as their position in the list changes between versions.

use std::collections::HashMap;

/// How many recent presets are kept.
pub const CAP: usize = 6;

/// The name the OSM list is kept under.
pub const OSM_NAME: &str = "osm";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecentPresets {
    lists: HashMap<String, Vec<String>>,
}

impl RecentPresets {
    /// The list for a preset set (`osm`, or a plugin's data by its name).
    pub fn list(&self, name: &str) -> &[String] {
        self.lists.get(name).map_or(&[], Vec::as_slice)
    }

    /// Notes that `id` was just chosen.
    pub fn choose(&mut self, name: &str, id: &str) {
        push(self.lists.entry(name.to_string()).or_default(), id);
    }

    /// Puts back a saved list (cut to `CAP`).
    pub fn set(&mut self, name: &str, list: &[String]) {
        self.lists.insert(name.to_string(), list.iter().take(CAP).cloned().collect());
    }
}

/// Puts `id` at the front of the list: no duplicates, at most `CAP` long.
pub fn push(list: &mut Vec<String>, id: &str) {
    list.retain(|x| x != id);
    list.insert(0, id.to_string());
    list.truncate(CAP);
}

/// The picker's list: `recent` first, then the rest of `list` without the
/// ones already shown.
pub fn merged(recent: &[u32], list: Vec<u32>) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for i in recent {
        if !out.contains(i) {
            out.push(*i);
        }
    }
    let top = out.clone();
    out.extend(list.into_iter().filter(|i| !top.contains(i)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn newest_first_without_duplicates() {
        let mut l = Vec::new();
        for id in ["a", "b", "c", "a"] {
            push(&mut l, id);
        }
        assert_eq!(l, s(&["a", "c", "b"]));
    }

    #[test]
    fn capped() {
        let mut l = Vec::new();
        for id in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            push(&mut l, id);
        }
        assert_eq!(l, s(&["h", "g", "f", "e", "d", "c"]));
        assert_eq!(l.len(), CAP);
    }

    #[test]
    fn kept_apart_per_source() {
        let mut r = RecentPresets::default();
        r.choose(OSM_NAME, "highway/residential");
        r.choose("other", "road");
        assert_eq!(r.list(OSM_NAME), s(&["highway/residential"]));
        assert_eq!(r.list("other"), s(&["road"]));
        assert!(r.list("never").is_empty());
    }

    #[test]
    fn picker_list_has_recent_on_top_once() {
        assert_eq!(merged(&[5, 2], vec![1, 2, 3, 5, 4]), vec![5, 2, 1, 3, 4]);
        assert_eq!(merged(&[], vec![1, 2]), vec![1, 2]);
        assert_eq!(merged(&[7, 7], vec![]), vec![7]);
    }
}
