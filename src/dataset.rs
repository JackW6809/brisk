//! What a plugin tells the editor about the data of the servers it adds:
//! which presets and feature groups to use, how the inspector treats the
//! tags, which points draw as dots with a label and how addresses are
//! numbered. A plugin answers [`crate::plugin::Plugin::dataset`] for a
//! server; the app keeps the answer until the server changes. A server no
//! plugin answers for is plain OpenStreetMap data.

use crate::features::{Filter, Group};
use crate::next_address::Addresses;
use crate::osm::{Graph, Store, Tags, Way};
use crate::presets::Presets;
use std::collections::HashSet;

/// Tags the inspector hides behind a "Show all" toggle.
#[derive(Clone, Copy)]
pub struct TagHider {
    /// True for a key to hide.
    pub is_hidden: fn(&str) -> bool,
    /// What the toggle's hover text says after the count ("12 ...").
    pub what: &'static str,
}

/// One kind of data and how the editor treats it.
pub trait Dataset: Send + Sync {
    /// Names the preset set, the feature groups and the recent presets (and
    /// the hidden groups the plugin keeps in the session).
    fn name(&self) -> &'static str;

    /// The preset set; `osm` is the standard one, for its icons.
    fn presets(&self, osm: &Presets) -> Presets;

    /// The feature groups of the Map features pane.
    fn groups(&self) -> &'static [Group];

    /// Is this way (or a relation drawn as one) shown? `f` says which
    /// groups are on.
    fn way_shown(&self, f: &Filter, id: i64, tags: &Tags, closed: bool) -> bool;

    /// Is a stand-alone point shown?
    fn point_shown(&self, f: &Filter, tags: &Tags) -> bool;

    /// Ways `way_shown` wants to know about, found when the data changes
    /// (see [`Filter::marks`]).
    fn way_marks(&self, _g: &Graph) -> HashSet<i64> {
        HashSet::new()
    }

    /// The line over the Map features pane.
    fn features_help(&self) -> &'static str;

    /// A note under the Map features pane.
    fn features_note(&self) -> Option<&'static str> {
        None
    }

    /// True if the tags aren't OpenStreetMap's, so taginfo is never asked.
    fn taginfo_off(&self) -> bool {
        false
    }

    /// The longest key or value, in characters, the data's server takes
    /// (None: no limit). OSM's is 255 characters, not bytes.
    fn tag_len_limit(&self) -> Option<usize> {
        Some(crate::editor::MAX_LEN)
    }

    /// Tags the inspector hides behind a toggle.
    fn hide_tags(&self) -> Option<TagHider> {
        None
    }

    /// True for a point drawn as a small dot with a label, not as a pin.
    fn dot_point(&self, _tags: &Tags) -> bool {
        false
    }

    /// The label beside a dot point (`f` says which of its parts are on).
    fn dot_label(&self, _tags: &Tags, _f: &Filter) -> Option<String> {
        None
    }

    /// The text of a point that is a sign showing a number, drawn as a
    /// round sign in place of an icon.
    fn sign_text(&self, _tags: &Tags) -> Option<String> {
        None
    }

    /// The icon of a pin: `preset_icon` is the one its preset has.
    fn pin_icon(&self, presets: &Presets, tags: &Tags, preset_icon: Option<String>) -> Option<String> {
        preset_icon.or_else(|| presets.icon_for(tags, crate::presets::Geom::Point))
    }

    /// How house numbers are made up.
    fn addresses(&self) -> Addresses {
        Addresses::Osm
    }

    /// Whether the Outdated tags check applies.
    fn outdated_tags(&self) -> bool {
        true
    }

    /// Tags that belong to one feature and aren't copied with it.
    fn not_copied(&self) -> &'static [&'static str] {
        &[]
    }

    /// True for a way drawn for reference only: it can't be selected or
    /// moved, and its vertices aren't drawn.
    fn reference_only(&self, _tags: &Tags) -> bool {
        false
    }

    /// What a tagged node is when points are stacked (see
    /// [`crate::stacks`]): an address point, a grade-separated crossing or
    /// a point of interest.
    fn stack_kind(&self, tags: &Tags) -> crate::stacks::Kind {
        crate::stacks::default_kind(tags)
    }

    /// An address point's columns in the stack panel.
    fn address_row(&self, tags: &Tags) -> crate::stacks::AddressRow {
        crate::stacks::default_address_row(tags)
    }

    /// The line colour (0xRRGGBB) shown beside a group in the Map features
    /// pane, for a group whose lines all draw in one colour.
    fn group_swatch(&self, _key: &str) -> Option<u32> {
        None
    }

    /// Why a way can't be moved, if it can't.
    fn move_blocked(&self, _store: &Store, _way: &Way) -> Option<&'static str> {
        None
    }
}
