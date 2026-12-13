//! Select similar: from one feature, select every feature in the map view
//! with the same tag (`highway=residential`), or with the same tags as it.
//! The result becomes the selection, so the multi-selection panel edits
//! them all. As with the lasso, nothing is picked below zoom 16 and hidden
//! map features are skipped. Relations have no place on the map, so they
//! are never picked. Selecting is allowed on view-only servers.
//!
//! "Same tags" ignores metadata keys that differ between features that are
//! otherwise alike: `source`, `source:*`, `note`, `fixme`, `check_date`,
//! `check_date:*`, `survey:date` and `created_by`.

use super::*;

pub use crate::editor::SelectAsk;

/// Most features one selection takes; more would swamp the panel.
const MAX_PICKED: usize = 2000;

/// Is this key metadata that "same tags" ignores?
pub(super) fn ignored_key(k: &str) -> bool {
    matches!(k, "source" | "note" | "fixme" | "FIXME" | "check_date" | "survey:date" | "created_by")
        || k.starts_with("source:")
        || k.starts_with("check_date:")
}

/// The tags that count for "same tags".
fn counted(tags: &Tags) -> impl Iterator<Item = (&String, &String)> {
    tags.iter().filter(|(k, _)| !ignored_key(k))
}

/// Do two features have identical tags, leaving out the ignored keys?
pub(super) fn same_tags(a: &Tags, b: &Tags) -> bool {
    counted(a).eq(counted(b))
}

/// Does this ask match a feature with these tags?
pub(super) fn matches(ask: &SelectAsk, own: &Tags, tags: &Tags) -> bool {
    match ask {
        SelectAsk::Tag(k, v) => tags.get(k) == Some(v),
        SelectAsk::Same => counted(own).next().is_some() && same_tags(own, tags),
    }
}

/// Why the ask can't run now, if it can't.
pub(super) fn blocked(ask: &SelectAsk, own: &Tags, zoom: f64) -> Option<String> {
    if zoom < MIN_DRAG_ZOOM {
        return Some("Zoom in to select features (zoom 16 or closer).".into());
    }
    match ask {
        SelectAsk::Tag(k, v) if own.get(k) != Some(v) => Some("The feature no longer has this tag.".into()),
        SelectAsk::Same if counted(own).next().is_none() => Some("This has no tags to match (source, note and similar are ignored).".into()),
        _ => None,
    }
}

/// Every feature in `g` inside the box `lo..hi` (Mercator metres) that
/// matches and is `shown`: tagged nodes within it, and ways whose box meets
/// it. Sorted by kind then id, so the result is stable.
pub(super) fn find(
    g: &Graph,
    ask: &SelectAsk,
    own: &Tags,
    (lo, hi): ([f64; 2], [f64; 2]),
    pos: impl Fn(Id) -> Option<[f64; 2]>,
    shown: impl Fn(ERef) -> bool,
) -> Vec<ERef> {
    let mut out: Vec<ERef> = Vec::new();
    for n in g.nodes.values().filter(|n| !n.tags.is_empty() && matches(ask, own, &n.tags)) {
        let p = project(n.lon, n.lat);
        if p[0] >= lo[0] && p[0] <= hi[0] && p[1] >= lo[1] && p[1] <= hi[1] && shown(ERef::node(n.id)) {
            out.push(ERef::node(n.id));
        }
    }
    for w in g.ways.values().filter(|w| !w.tags.is_empty() && matches(ask, own, &w.tags)) {
        let pts: Vec<[f64; 2]> = w.nodes.iter().filter_map(|n| pos(*n)).collect();
        let Some((a, b)) = lasso::bbox(&pts) else { continue };
        let boxes_meet = a[0] <= hi[0] && b[0] >= lo[0] && a[1] <= hi[1] && b[1] >= lo[1];
        if boxes_meet && way_in_view(&pts, w.is_closed() && style::is_area(&w.tags), (lo, hi)) && shown(ERef::way(w.id)) {
            out.push(ERef::way(w.id));
        }
    }
    out.sort_unstable();
    out
}

/// Does the segment a-b meet the box `lo..hi`? (Liang-Barsky clipping.)
fn segment_meets_box(a: [f64; 2], b: [f64; 2], (lo, hi): ([f64; 2], [f64; 2])) -> bool {
    let d = [b[0] - a[0], b[1] - a[1]];
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for axis in 0..2 {
        for (p, q) in [(-d[axis], a[axis] - lo[axis]), (d[axis], hi[axis] - a[axis])] {
            if p == 0.0 {
                if q < 0.0 {
                    return false;
                }
            } else {
                let t = q / p;
                if p < 0.0 {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
                if t0 > t1 {
                    return false;
                }
            }
        }
    }
    true
}

/// Is some part of a way (points `pts`, in order) on screen: a segment
/// meets the view, or a filled area (`filled`: closed and drawn as an
/// area) surrounds it. A closed line such as a roundabout shows nothing
/// inside its ring, so it must cross the view.
pub(super) fn way_in_view(pts: &[[f64; 2]], filled: bool, view: ([f64; 2], [f64; 2])) -> bool {
    let (lo, hi) = view;
    let inside = |p: &[f64; 2]| p[0] >= lo[0] && p[0] <= hi[0] && p[1] >= lo[1] && p[1] <= hi[1];
    if pts.iter().any(inside) || pts.windows(2).any(|s| segment_meets_box(s[0], s[1], view)) {
        return true;
    }
    filled && pts.len() >= 4 && lasso::point_in_polygon([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0], pts)
}

/// The selection for these matches: `origin` first, then the others.
pub(super) fn arrange(origin: ERef, mut found: Vec<ERef>) -> Vec<ERef> {
    found.retain(|r| *r != origin);
    found.insert(0, origin);
    found
}

impl App {
    /// The zoom reason alone, for the tag-row buttons.
    pub(super) fn same_block_zoom(&self) -> Option<String> {
        (self.cam.zoom < MIN_DRAG_ZOOM).then(|| "Zoom in to select features (zoom 16 or closer).".to_string())
    }

    /// Why select-similar can't run on `r`, if it can't.
    pub(super) fn select_blocked(&self, r: ERef, ask: &SelectAsk) -> Option<String> {
        let tags = self.store.cur.get(r).map(|e| e.tags().clone()).unwrap_or_default();
        blocked(ask, &tags, self.cam.zoom)
    }

    /// Selects what matches `ask` in the view, with `r` the feature asked from.
    pub(super) fn select_similar(&mut self, r: ERef, ask: SelectAsk) {
        if let Some(why) = self.select_blocked(r, &ask) {
            self.status = why;
            return;
        }
        let Some(own) = self.store.cur.get(r).map(|e| e.tags().clone()) else { return };
        if self.view == Rect::NOTHING {
            return;
        }
        let a = self.cam.to_world(self.view.left_top(), self.view);
        let b = self.cam.to_world(self.view.right_bottom(), self.view);
        let bounds = ([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])]);
        let found = find(&self.store.cur, &ask, &own, bounds, |n| self.node_world(n), |x| self.ref_shown(x));
        let mut sel = arrange(r, found);
        let what = match &ask {
            SelectAsk::Tag(k, v) => format!("{k}={v}"),
            SelectAsk::Same => "the same tags".to_string(),
        };
        let capped = sel.len() > MAX_PICKED;
        sel.truncate(MAX_PICKED);
        self.status = match (sel.len(), capped) {
            (1, _) => format!("Nothing else in view has {what}"),
            (n, true) => format!("Selected the first {n} features with {what} in view"),
            (n, false) => format!("Selected {n} features with {what} in view"),
        };
        self.menu = None;
        self.set_selection(sel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn node(id: Id, p: [f64; 2], kv: &[(&str, &str)]) -> Node {
        let (lon, lat) = crate::geo::unproject(p);
        Node { id, version: 1, lon, lat, tags: tags(kv) }
    }

    /// Nodes 1-3 (1 and 2 inside the box, 3 far outside) and 4 inside,
    /// ways 10 (1-2, inside), 11 (crosses the box with no node in it),
    /// 12 (3 and 5, outside).
    fn world() -> (Graph, HashMap<Id, [f64; 2]>) {
        let pts: HashMap<Id, [f64; 2]> =
            [(1, [10.0, 10.0]), (2, [20.0, 20.0]), (3, [5000.0, 5000.0]), (4, [30.0, 30.0]), (5, [6000.0, 5000.0]), (6, [-500.0, 50.0]), (7, [500.0, 50.0])].into();
        let mut g = Graph::default();
        for (id, kv) in [
            (1, vec![]),
            (2, vec![]),
            (3, vec![("amenity", "cafe")]),
            (4, vec![("amenity", "cafe"), ("name", "A"), ("source", "survey")]),
            (5, vec![]),
            (6, vec![]),
            (7, vec![]),
        ] {
            g.nodes.insert(id, node(id, pts[&id], &kv));
        }
        g.nodes.insert(8, node(8, [40.0, 40.0], &[("amenity", "cafe"), ("name", "A")]));
        g.nodes.insert(9, node(9, [41.0, 41.0], &[("amenity", "cafe"), ("name", "B")]));
        for (id, ns, kv) in [
            (10, vec![1, 2], vec![("highway", "residential"), ("note", "x")]),
            (11, vec![6, 7], vec![("highway", "residential")]),
            (12, vec![3, 5], vec![("highway", "residential")]),
            (13, vec![1, 2], vec![("highway", "service")]),
        ] {
            g.ways.insert(id, Way { id, version: 1, nodes: ns, tags: tags(&kv) });
        }
        (g, pts)
    }

    const VIEW: ([f64; 2], [f64; 2]) = ([0.0, 0.0], [100.0, 100.0]);

    fn run(ask: &SelectAsk, own: &Tags, shown: impl Fn(ERef) -> bool) -> Vec<ERef> {
        let (g, pts) = world();
        find(&g, ask, own, VIEW, |n| pts.get(&n).copied(), shown)
    }

    #[test]
    fn tag_match_in_view() {
        let ask = SelectAsk::Tag("highway".into(), "residential".into());
        // Way 12 is out of view; way 11 crosses the view without a node in it.
        assert_eq!(run(&ask, &tags(&[("highway", "residential")]), |_| true), vec![ERef::way(10), ERef::way(11)]);
        let cafe = SelectAsk::Tag("amenity".into(), "cafe".into());
        assert_eq!(run(&cafe, &tags(&[("amenity", "cafe")]), |_| true), vec![ERef::node(4), ERef::node(8), ERef::node(9)]);
    }

    #[test]
    fn same_tags_ignore_metadata() {
        assert!(same_tags(&tags(&[("a", "1"), ("source", "x")]), &tags(&[("a", "1"), ("fixme", "y"), ("check_date:foo", "z")])));
        assert!(!same_tags(&tags(&[("a", "1")]), &tags(&[("a", "1"), ("b", "2")])));
        assert!(!same_tags(&tags(&[("a", "1")]), &tags(&[("a", "2")])));
        // Way 10 has a note; it still equals a plain residential road.
        assert_eq!(run(&SelectAsk::Same, &tags(&[("highway", "residential")]), |_| true), vec![ERef::way(10), ERef::way(11)]);
        // Node 4 has a source and 8 doesn't; 9 has another name.
        assert_eq!(run(&SelectAsk::Same, &tags(&[("amenity", "cafe"), ("name", "A")]), |_| true), vec![ERef::node(4), ERef::node(8)]);
    }

    #[test]
    fn hidden_features_are_skipped() {
        let ask = SelectAsk::Tag("amenity".into(), "cafe".into());
        let got = run(&ask, &tags(&[("amenity", "cafe")]), |r| r != ERef::node(8));
        assert_eq!(got, vec![ERef::node(4), ERef::node(9)]);
    }

    #[test]
    fn tagless_same_matches_nothing() {
        assert!(!matches(&SelectAsk::Same, &tags(&[("source", "x")]), &tags(&[("source", "x")])));
        assert!(run(&SelectAsk::Same, &tags(&[("note", "x")]), |_| true).is_empty());
    }

    #[test]
    fn blocked_reasons() {
        let own = tags(&[("a", "1")]);
        assert!(blocked(&SelectAsk::Same, &own, 15.0).unwrap().contains("Zoom in"));
        assert!(blocked(&SelectAsk::Same, &own, 16.0).is_none());
        assert!(blocked(&SelectAsk::Same, &tags(&[("source", "x")]), 17.0).is_some());
        assert!(blocked(&SelectAsk::Tag("a".into(), "1".into()), &own, 17.0).is_none());
        assert!(blocked(&SelectAsk::Tag("a".into(), "2".into()), &own, 17.0).is_some());
    }

    #[test]
    fn ways_must_meet_the_view_not_just_its_box() {
        // A diagonal whose box covers the view's corner but passes outside it.
        assert!(!way_in_view(&[[90.0, 200.0], [200.0, 90.0]], false, VIEW));
        assert!(way_in_view(&[[50.0, 150.0], [150.0, 50.0]], false, VIEW));
        assert!(way_in_view(&[[-50.0, 50.0], [150.0, 50.0]], false, VIEW));
        // A filled area round the whole view counts; a closed line such as a
        // roundabout, or an open one, doesn't.
        let ring = [[-10.0, -10.0], [110.0, -10.0], [110.0, 110.0], [-10.0, 110.0], [-10.0, -10.0]];
        assert!(way_in_view(&ring, true, VIEW));
        assert!(!way_in_view(&ring, false, VIEW));
        assert!(!way_in_view(&ring[..4], false, VIEW));
    }

    #[test]
    fn origin_leads_the_selection() {
        let got = arrange(ERef::node(9), vec![ERef::node(4), ERef::node(9), ERef::node(8)]);
        assert_eq!(got, vec![ERef::node(9), ERef::node(4), ERef::node(8)]);
        assert_eq!(arrange(ERef::node(1), vec![]), vec![ERef::node(1)]);
    }
}
