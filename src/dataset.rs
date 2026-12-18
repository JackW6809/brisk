//! What a plugin tells the editor about the data of the servers it adds:
//! which presets and feature groups to use, how the inspector treats the
//! tags, which points draw as dots with a label and how addresses are
//! numbered. A plugin answers [`crate::plugin::Plugin::dataset`] for a
//! server; the app keeps the answer until the server changes. A server no
//! plugin answers for is plain OpenStreetMap data.

use crate::features::{Filter, Group};
use crate::next_address::Addresses;
use crate::osm::{ERef, Graph, Kind, Store, Tags, Way};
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

    /// True for a feature that is shown and can be selected, but is never
    /// edited: the inspector shows its fields and tags read-only, and it
    /// can't be deleted, moved, copied or reshaped, and nodes can't be
    /// added into its segments (by midpoints, double-click or snapping).
    /// Its points are not locked: a point shared with another feature can
    /// still be moved, and one in the middle of it deleted, but the first
    /// and last point of it can't be deleted. See [`read_only_why`] and
    /// [`read_only_end_why`].
    fn read_only(&self, _tags: &Tags) -> bool {
        false
    }

    /// How much a way is preferred when a click is within reach of several
    /// ways: the highest wins, then the nearest. Ways that draw on top of
    /// others return more (default 0 for all, so the nearest wins).
    fn pick_priority(&self, _tags: &Tags) -> i32 {
        0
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

/// Why `r` can't be edited, if the dataset says it is read-only
/// ([`Dataset::read_only`]): its own tags say so. A point shared with a
/// read-only way is not locked by it.
pub fn read_only_why(d: &dyn Dataset, store: &Store, r: ERef) -> Option<&'static str> {
    store.cur.get(r).is_some_and(|e| d.read_only(e.tags())).then_some("This feature is read-only")
}

/// Why the point `r` can't be deleted: it is the first or last point of a
/// read-only way (deleting it would shorten the way), or one of too few
/// points to leave the way a line (or a ring) once it is gone. A point in
/// the middle of one can be deleted.
pub fn read_only_end_why(d: &dyn Dataset, store: &Store, r: ERef) -> Option<&'static str> {
    if r.kind != Kind::Node {
        return None;
    }
    let mut why = None;
    for w in store.parent_ways(r.id).iter().filter_map(|w| store.cur.ways.get(w)).filter(|w| d.read_only(&w.tags)) {
        if w.nodes.first() == Some(&r.id) || w.nodes.last() == Some(&r.id) {
            return Some("A point at the end of a read-only feature can't be deleted");
        }
        let left: std::collections::HashSet<_> = w.nodes.iter().filter(|n| **n != r.id).collect();
        if left.len() < if w.is_closed() { 3 } else { 2 } {
            why = Some("Deleting this point would delete a read-only feature");
        }
    }
    why
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm::Id;

    /// Ways tagged `locked=yes` are read-only.
    struct Locked;

    impl Dataset for Locked {
        fn name(&self) -> &'static str {
            "locked"
        }
        fn presets(&self, _osm: &Presets) -> Presets {
            unreachable!("not asked")
        }
        fn groups(&self) -> &'static [Group] {
            &[]
        }
        fn way_shown(&self, _: &Filter, _: i64, _: &Tags, _: bool) -> bool {
            true
        }
        fn point_shown(&self, _: &Filter, _: &Tags) -> bool {
            true
        }
        fn features_help(&self) -> &'static str {
            ""
        }
        fn read_only(&self, tags: &Tags) -> bool {
            tags.contains_key("locked")
        }
    }

    #[test]
    fn a_read_only_feature_is_refused_but_its_shared_points_are_not() {
        let t = |kv: &[(&str, &str)]| -> Tags { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let mut store = Store::new();
        let n: Vec<Id> = (0..5).map(|i| store.add_node(0.0, i as f64 * 0.001, Tags::new())).collect();
        let locked = store.start_way(n[0], n[1]);
        store.append_to_way(locked, n[2]);
        let road = store.start_way(n[3], n[4]);
        store.set_tags(ERef::way(locked), t(&[("locked", "yes")]));
        store.set_tags(ERef::way(road), t(&[("highway", "residential")]));
        let d = Locked;
        assert_eq!(read_only_why(&d, &store, ERef::way(locked)), Some("This feature is read-only"));
        assert!(read_only_why(&d, &store, ERef::way(road)).is_none());
        // Its points are not locked by it, so a road through them can be edited.
        assert!(read_only_why(&d, &store, ERef::node(n[0])).is_none());
        assert!(read_only_why(&d, &store, ERef::node(n[1])).is_none());
    }

    #[test]
    fn split_leaves_read_only_ways_alone() {
        let t = |kv: &[(&str, &str)]| -> Tags { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let mut store = Store::new();
        // A road and a read-only way both run through the middle node m.
        let n: Vec<Id> = (0..5).map(|i| store.add_node(0.0, i as f64 * 0.001, Tags::new())).collect();
        let m = n[2];
        let road = store.start_way(n[0], m);
        store.append_to_way(road, n[4]);
        let locked = store.start_way(n[1], m);
        store.append_to_way(locked, n[3]);
        store.set_tags(ERef::way(locked), t(&[("locked", "yes")]));
        store.set_tags(ERef::way(road), t(&[("highway", "residential")]));
        let d = Locked;
        let mut only: Vec<Id> = store.split_candidates(m, None);
        only.retain(|w| !d.read_only(&store.cur.ways[w].tags));
        assert_eq!(only, vec![road], "the read-only way is not a candidate");
        let before = store.cur.ways[&locked].clone();
        let new = store.split_ways_at(m, Some(&only));
        assert_eq!(new.len(), 1, "only the road is split");
        assert_eq!(store.cur.ways[&locked], before, "the read-only way is untouched");
        assert_eq!(store.cur.ways.len(), 3);
    }

    #[test]
    fn the_end_points_of_a_read_only_way_cannot_be_deleted() {
        let t = |kv: &[(&str, &str)]| -> Tags { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let mut store = Store::new();
        let n: Vec<Id> = (0..4).map(|i| store.add_node(0.0, i as f64 * 0.001, Tags::new())).collect();
        let locked = store.start_way(n[0], n[1]);
        store.append_to_way(locked, n[2]);
        let road = store.start_way(n[2], n[3]);
        store.set_tags(ERef::way(locked), t(&[("locked", "yes")]));
        let d = Locked;
        let why = Some("A point at the end of a read-only feature can't be deleted");
        assert_eq!(read_only_end_why(&d, &store, ERef::node(n[0])), why, "first point");
        assert_eq!(read_only_end_why(&d, &store, ERef::node(n[2])), why, "last point, shared with a road");
        assert_eq!(read_only_end_why(&d, &store, ERef::node(n[1])), None, "a middle point may go");
        assert_eq!(read_only_end_why(&d, &store, ERef::node(n[3])), None);
        assert_eq!(read_only_end_why(&d, &store, ERef::way(road)), None, "only points");
        // A ring of three points would stop being one.
        let (a, b2, c) = (store.add_node(1.0, 0.0, Tags::new()), store.add_node(1.0, 0.001, Tags::new()), store.add_node(1.001, 0.0, Tags::new()));
        let ring = store.start_way(a, b2);
        store.append_to_way(ring, c);
        store.append_to_way(ring, a);
        store.set_tags(ERef::way(ring), t(&[("locked", "yes")]));
        assert_eq!(read_only_end_why(&d, &store, ERef::node(b2)), Some("Deleting this point would delete a read-only feature"));
        // Nothing is read-only by default.
        struct Plain;
        impl Dataset for Plain {
            fn name(&self) -> &'static str { "plain" }
            fn presets(&self, _osm: &Presets) -> Presets { unreachable!() }
            fn groups(&self) -> &'static [Group] { &[] }
            fn way_shown(&self, _: &Filter, _: i64, _: &Tags, _: bool) -> bool { true }
            fn point_shown(&self, _: &Filter, _: &Tags) -> bool { true }
            fn features_help(&self) -> &'static str { "" }
        }
        assert_eq!(read_only_end_why(&Plain, &store, ERef::node(n[0])), None);
        assert_eq!(read_only_why(&Plain, &store, ERef::way(locked)), None);
    }
}
