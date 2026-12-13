//! Review before Save: the unsaved changes as a list of added, changed and
//! deleted features, each with its tag differences. Pure logic over the
//! edit store; the Save pane draws it (app/review_ui.rs) and the export
//! writers (export.rs) reuse it.
//!
//! Features are counted as the Save button counts them: a bare vertex isn't
//! a feature of its own, so moving, adding or removing one shows as a
//! geometry change to each way it belongs to.

use crate::osm::{Entity, ERef, Kind, Store, Tags};
use crate::osm::ChangeKind;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReviewKind {
    Added,
    Changed,
    Deleted,
}

impl ReviewKind {
    pub fn word(self) -> &'static str {
        match self {
            ReviewKind::Added => "Added",
            ReviewKind::Changed => "Changed",
            ReviewKind::Deleted => "Deleted",
        }
    }
}

/// One tag that differs: `old` is None when the tag was added, `new` is
/// None when it was removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagChange {
    pub key: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ReviewItem {
    pub r: ERef,
    pub kind: ReviewKind,
    /// The feature as it is now; for a deleted one, as it was.
    pub entity: Entity,
    /// Tag differences. For an added feature every tag shows as added, for a
    /// deleted one as removed.
    pub tags: Vec<TagChange>,
    /// A changed feature's shape differs: a node moved, a way's nodes or
    /// their positions changed, a relation's members changed.
    pub shape_changed: bool,
}

/// The tags that differ between `old` and `new`, by key.
pub fn tag_diff(old: &Tags, new: &Tags) -> Vec<TagChange> {
    let mut out = Vec::new();
    for (k, v) in old {
        match new.get(k) {
            Some(n) if n == v => {}
            n => out.push(TagChange { key: k.clone(), old: Some(v.clone()), new: n.cloned() }),
        }
    }
    for (k, v) in new {
        if !old.contains_key(k) {
            out.push(TagChange { key: k.clone(), old: None, new: Some(v.clone()) });
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// Whether the shape of `new` differs from `old`, reading node positions
/// from the store's server state and current state.
fn shape_differs(store: &Store, old: &Entity, new: &Entity) -> bool {
    match (old, new) {
        (Entity::Node(a), Entity::Node(b)) => a.lon != b.lon || a.lat != b.lat,
        (Entity::Way(a), Entity::Way(b)) => {
            a.nodes != b.nodes
                || b.nodes.iter().any(|id| {
                    let was = store.base.nodes.get(id).map(|n| (n.lon, n.lat));
                    let now = store.cur.nodes.get(id).map(|n| (n.lon, n.lat));
                    was != now
                })
        }
        (Entity::Relation(a), Entity::Relation(b)) => a.members != b.members,
        _ => false,
    }
}

fn is_bare(store: &Store, id: i64) -> bool {
    let tagged = |g: &crate::osm::Graph| g.nodes.get(&id).is_some_and(|n| !n.tags.is_empty());
    !tagged(&store.base) && !tagged(&store.cur)
}

/// Every unsaved change as a reviewable feature, added first, then changed,
/// then deleted; nodes before ways before relations; by id within those.
pub fn build(store: &Store) -> Vec<ReviewItem> {
    let mut items: BTreeMap<ERef, ReviewItem> = BTreeMap::new();
    let mut bare: Vec<(ChangeKind, Entity)> = Vec::new();
    for c in store.diff() {
        let r = c.entity.eref();
        if let Entity::Node(n) = &c.entity {
            if is_bare(store, n.id) {
                bare.push((c.kind, c.entity));
                continue;
            }
        }
        items.insert(r, item_for(store, c.kind, c.entity));
    }
    if !bare.is_empty() {
        // Ways a bare vertex belongs to now or belonged to on the server.
        let ids: HashSet<i64> = bare.iter().map(|(_, e)| e.eref().id).collect();
        let mut owners: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for w in store.base.ways.values() {
            for n in w.nodes.iter().filter(|n| ids.contains(n)) {
                owners.entry(*n).or_default().push(w.id);
            }
        }
        for (kind, e) in bare {
            let id = e.eref().id;
            let mut ways: Vec<i64> = store.parent_ways(id).to_vec();
            ways.extend(owners.get(&id).into_iter().flatten().copied());
            ways.sort_unstable();
            ways.dedup();
            if ways.is_empty() {
                items.insert(e.eref(), item_for(store, kind, e));
                continue;
            }
            for w in ways {
                let r = ERef::way(w);
                if items.contains_key(&r) {
                    continue;
                }
                if let (Some(old), Some(now)) = (store.base.get(r), store.cur.get(r)) {
                    if shape_differs(store, &old, &now) {
                        items.insert(r, ReviewItem { r, kind: ReviewKind::Changed, entity: now, tags: Vec::new(), shape_changed: true });
                    }
                }
            }
        }
    }
    let mut out: Vec<ReviewItem> = items.into_values().collect();
    out.sort_by_key(|i| (i.kind, i.r.kind as u8, i.r.id));
    out
}

fn item_for(store: &Store, kind: ChangeKind, entity: Entity) -> ReviewItem {
    let r = entity.eref();
    match kind {
        ChangeKind::Create => {
            let tags = tag_diff(&Tags::new(), entity.tags());
            ReviewItem { r, kind: ReviewKind::Added, entity, tags, shape_changed: false }
        }
        ChangeKind::Delete => {
            let tags = tag_diff(entity.tags(), &Tags::new());
            ReviewItem { r, kind: ReviewKind::Deleted, entity, tags, shape_changed: false }
        }
        ChangeKind::Modify => {
            let old = store.base.get(r);
            let tags = old.as_ref().map(|o| tag_diff(o.tags(), entity.tags())).unwrap_or_default();
            let shape_changed = old.as_ref().is_some_and(|o| shape_differs(store, o, &entity));
            ReviewItem { r, kind: ReviewKind::Changed, entity, tags, shape_changed }
        }
    }
}

/// A readable name for a row: the preset (or a plain word when none
/// matches), then the feature's name or ref, else its id ("new" before
/// the server numbers it).
pub fn label(preset: Option<&str>, e: &Entity) -> String {
    let kind = preset.filter(|p| !p.is_empty()).map(str::to_string).unwrap_or_else(|| {
        match e.eref().kind {
            Kind::Node => "Point",
            Kind::Way => "Line",
            Kind::Relation => "Relation",
        }
        .to_string()
    });
    let tags = e.tags();
    let name = ["name", "ref"].iter().filter_map(|k| tags.get(*k)).find(|v| !v.is_empty());
    match name {
        Some(n) => format!("{kind} {n}"),
        None => {
            let r = e.eref();
            if r.id < 0 {
                format!("{kind} (new)")
            } else {
                format!("{kind} ({}/{})", r.kind.as_str(), r.id)
            }
        }
    }
}

/// The note under a changed row when no tag differs.
pub fn shape_note(kind: Kind) -> &'static str {
    match kind {
        Kind::Node => "Only the position changed",
        Kind::Way => "Only the geometry changed",
        Kind::Relation => "Only the members changed",
    }
}

/// One line of the undo history list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    /// How many steps are in effect just after this one (0 = the start).
    pub position: usize,
    pub label: String,
    /// In effect now (false for an undone step, which Redo would bring back).
    pub applied: bool,
    /// The newest step in effect: where the history stands.
    pub current: bool,
}

/// The undo history, newest first: undone steps (furthest ahead first),
/// then the steps in effect, then the start. Names are the ones the Undo
/// tooltip uses.
pub fn history_rows(undo: &[crate::osm::Edit], redo: &[crate::osm::Edit]) -> Vec<HistoryRow> {
    let n = undo.len();
    let mut rows = Vec::with_capacity(n + redo.len() + 1);
    for (j, e) in redo.iter().enumerate() {
        rows.push(HistoryRow { position: n + redo.len() - j, label: e.label.clone(), applied: false, current: false });
    }
    for (i, e) in undo.iter().enumerate().rev() {
        rows.push(HistoryRow { position: i + 1, label: e.label.clone(), applied: true, current: i + 1 == n });
    }
    rows.push(HistoryRow { position: 0, label: "Start (before your edits)".into(), applied: true, current: n == 0 });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm::{Graph, Node, Way};

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn node(id: i64, lon: f64, t: &[(&str, &str)]) -> Node {
        Node { id, version: 1, lon, lat: 0.0, tags: tags(t) }
    }

    /// Bare vertices 1, 2, 3 on road 10, a tagged point 20 and a shop 21.
    fn sample() -> Store {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 1.0), (3, 2.0)] {
            g.put(Entity::Node(node(id, lon, &[])));
        }
        g.put(Entity::Node(node(20, 5.0, &[("amenity", "cafe"), ("name", "Old")])));
        g.put(Entity::Node(node(21, 6.0, &[("shop", "bakery")])));
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3], tags: tags(&[("highway", "residential"), ("name", "Gower Street")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn tag_diff_has_changed_added_and_removed() {
        let d = tag_diff(&tags(&[("a", "1"), ("b", "2"), ("c", "3")]), &tags(&[("a", "1"), ("b", "9"), ("d", "4")]));
        assert_eq!(
            d,
            vec![
                TagChange { key: "b".into(), old: Some("2".into()), new: Some("9".into()) },
                TagChange { key: "c".into(), old: Some("3".into()), new: None },
                TagChange { key: "d".into(), old: None, new: Some("4".into()) },
            ]
        );
        assert!(tag_diff(&tags(&[("a", "1")]), &tags(&[("a", "1")])).is_empty());
    }

    #[test]
    fn history_rows_mark_the_position_and_the_undone_steps() {
        let mut s = sample();
        for lon in [5.5, 6.5, 7.5] {
            s.move_node(20, lon, 0.0);
        }
        s.undo();
        let rows = history_rows(&s.undo, &s.redo);
        let got: Vec<_> = rows.iter().map(|r| (r.position, r.applied, r.current)).collect();
        assert_eq!(got, vec![(3, false, false), (2, true, true), (1, true, false), (0, true, false)]);
        assert_eq!(rows[0].label, "Move node");
        // Clicking a row jumps to its position.
        s.jump_to(rows[0].position);
        assert_eq!(s.undo.len(), 3);
        s.jump_to(rows[2].position);
        assert_eq!((s.undo.len(), s.redo.len()), (1, 2));
        let rows = history_rows(&s.undo, &s.redo);
        assert_eq!(rows.iter().filter(|r| r.current).count(), 1);
        s.jump_to(0);
        assert!(history_rows(&s.undo, &s.redo).last().unwrap().current);
    }

    #[test]
    fn no_edits_no_review() {
        assert!(build(&sample()).is_empty());
    }

    #[test]
    fn added_changed_and_deleted() {
        let mut s = sample();
        // Changed: rename the cafe and drop nothing else.
        let mut cafe = s.cur.get(ERef::node(20)).unwrap();
        cafe.tags_mut().insert("name".into(), "New".into());
        cafe.tags_mut().insert("wheelchair".into(), "yes".into());
        s.commit("Change tags", vec![(ERef::node(20), Some(cafe))]);
        // Deleted: the bakery.
        s.delete(ERef::node(21));
        // Added: a new point.
        let id = s.add_node(7.0, 0.0, tags(&[("amenity", "bench")]));
        let items = build(&s);
        let kinds: Vec<_> = items.iter().map(|i| (i.kind, i.r.id)).collect();
        assert_eq!(kinds, vec![(ReviewKind::Added, id), (ReviewKind::Changed, 20), (ReviewKind::Deleted, 21)]);
        let added = &items[0];
        assert_eq!(added.tags, vec![TagChange { key: "amenity".into(), old: None, new: Some("bench".into()) }]);
        let changed = &items[1];
        assert_eq!(changed.tags.len(), 2);
        assert_eq!(changed.tags[0], TagChange { key: "name".into(), old: Some("Old".into()), new: Some("New".into()) });
        assert_eq!(changed.tags[1], TagChange { key: "wheelchair".into(), old: None, new: Some("yes".into()) });
        assert!(!changed.shape_changed);
        let deleted = &items[2];
        assert_eq!(deleted.tags, vec![TagChange { key: "shop".into(), old: Some("bakery".into()), new: None }]);
        assert_eq!(deleted.entity.tags()["shop"], "bakery", "a deleted row shows the old feature");
    }

    #[test]
    fn moving_a_vertex_is_a_geometry_change_to_its_way() {
        let mut s = sample();
        s.move_node(2, 1.5, 0.1);
        let items = build(&s);
        assert_eq!(items.len(), 1, "the vertex isn't a row of its own");
        let i = &items[0];
        assert_eq!((i.kind, i.r), (ReviewKind::Changed, ERef::way(10)));
        assert!(i.tags.is_empty());
        assert!(i.shape_changed);
        assert_eq!(items.len(), s.feature_count());
    }

    #[test]
    fn moving_a_point_with_tags_changes_only_its_position() {
        let mut s = sample();
        s.move_node(20, 5.5, 0.0);
        let items = build(&s);
        assert_eq!(items.len(), 1);
        assert!(items[0].tags.is_empty() && items[0].shape_changed);
        assert_eq!(shape_note(Kind::Node), "Only the position changed");
    }

    #[test]
    fn a_tag_edit_alone_is_not_a_shape_change() {
        let mut s = sample();
        s.set_tags(ERef::way(10), tags(&[("highway", "service"), ("name", "Gower Street")]));
        let items = build(&s);
        assert_eq!(items.len(), 1);
        assert!(!items[0].shape_changed);
        assert_eq!(items[0].tags.len(), 1);
    }

    #[test]
    fn deleting_a_road_lists_the_road_not_its_vertices() {
        let mut s = sample();
        s.delete(ERef::way(10));
        let items = build(&s);
        assert!(items.iter().any(|i| i.r == ERef::way(10) && i.kind == ReviewKind::Deleted));
        assert!(items.iter().all(|i| i.r.kind != Kind::Node || i.r.id > 3), "vertices 1-3 are the road's");
    }

    #[test]
    fn labels_use_the_preset_name_ref_or_id() {
        let s = sample();
        assert_eq!(label(Some("Residential Road"), &s.cur.get(ERef::way(10)).unwrap()), "Residential Road Gower Street");
        assert_eq!(label(None, &s.cur.get(ERef::node(21)).unwrap()), "Point (node/21)");
        let new = Entity::Node(node(-3, 0.0, &[("ref", "A1")]));
        assert_eq!(label(Some("Bench"), &new), "Bench A1");
        let new = Entity::Node(node(-3, 0.0, &[]));
        assert_eq!(label(Some(""), &new), "Point (new)");
    }
}
