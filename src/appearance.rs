//! How a plugin's data looks on the map: its own road colours, the names
//! it labels features with, and how its addresses read. Rendering
//! has no `App` to ask, so a plugin's [`Appearance`] is registered once at
//! start (see `crate::plugin::install`) and asked from anywhere; it keeps
//! whatever settings it has in statics.

use crate::osm::Tags;
use crate::style::Style;
use std::sync::{Arc, OnceLock};

/// A relation a way is in: its tags and the way's role in it.
pub type Parent<'a> = (&'a Tags, &'a str);

pub trait Appearance: Send + Sync {
    /// The colours of a road of the plugin's data, in place of the usual.
    fn way_style(&self, _tags: &Tags) -> Option<Style> {
        None
    }

    /// Whether `relation_style` wants to know the relations a way is in.
    fn wants_parents(&self) -> bool {
        false
    }

    /// A road recoloured by what relations it is in; `base` is its usual
    /// style.
    fn relation_style(&self, _tags: &Tags, _parents: &[Parent], _base: Style) -> Option<Style> {
        None
    }

    /// OSM-like tags to draw and label a feature of the plugin's data with
    /// (highway, name, oneway, junction). None for ordinary OSM tags.
    fn osm_view(&self, _tags: &Tags) -> Option<Tags> {
        None
    }

    /// The name of a feature, where OSM's `name` isn't it.
    fn display_name(&self, _tags: &Tags) -> Option<String> {
        None
    }

    /// The label of a way: `Some(None)` for no label, `None` to label it as
    /// OSM data is labelled.
    fn way_label(&self, _tags: &Tags) -> Option<Option<String>> {
        None
    }

    /// A one-line address for a feature of the plugin's data, where it
    /// doesn't have `addr:*` tags.
    fn address_text(&self, _tags: &Tags) -> Option<String> {
        None
    }
}

static HOOKS: OnceLock<Vec<Arc<dyn Appearance>>> = OnceLock::new();

/// Registers the plugins' appearances for the whole process. Only the
/// first call counts.
pub fn register(list: Vec<Arc<dyn Appearance>>) {
    let _ = HOOKS.set(list);
}

fn all() -> &'static [Arc<dyn Appearance>] {
    HOOKS.get().map_or(&[], Vec::as_slice)
}

/// The plugin style of a road, if one has it.
pub fn way_style(tags: &Tags) -> Option<Style> {
    all().iter().find_map(|a| a.way_style(tags))
}

/// Whether any plugin wants the relations a way is in.
pub fn wants_parents() -> bool {
    all().iter().any(|a| a.wants_parents())
}

/// A road recoloured by its relations, if a plugin does it.
pub fn relation_style(tags: &Tags, parents: &[Parent], base: Style) -> Option<Style> {
    all().iter().find_map(|a| a.relation_style(tags, parents, base))
}

/// The tags a plugin's feature is drawn from, if it is one.
pub fn osm_view(tags: &Tags) -> Option<Tags> {
    all().iter().find_map(|a| a.osm_view(tags))
}

/// A feature's name for labels and search: OSM `name`, or a plugin's.
pub fn display_name(tags: &Tags) -> Option<String> {
    if let Some(n) = tags.get("name") {
        return Some(n.clone());
    }
    all().iter().find_map(|a| a.display_name(tags))
}

/// The name to label a way with: a plugin's, or as iD labels OSM data:
/// highway, railway, waterway and aeroway lines with their name, or the ref
/// when there is no name (utilDisplayName).
pub fn way_label(tags: &Tags) -> Option<String> {
    if let Some(l) = all().iter().find_map(|a| a.way_label(tags)) {
        return l;
    }
    ["highway", "railway", "waterway", "aeroway"]
        .iter()
        .any(|k| tags.contains_key(*k))
        .then(|| tags.get("name").or_else(|| tags.get("ref")).cloned())
        .flatten()
}

/// A one-line address of a plugin's kind, if the feature has one.
pub fn address_text(tags: &Tags) -> Option<String> {
    all().iter().find_map(|a| a.address_text(tags))
}
