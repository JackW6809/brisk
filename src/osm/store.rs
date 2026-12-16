//! The edit store: server state (`base`), current state (`cur`), undo/redo,
//! a node → parent-ways index, and the diff to upload.

use super::model::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// One undoable step: the before/after state of every entity it touched.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Edit {
    pub label: String,
    pub changes: Vec<(ERef, Option<Entity>, Option<Entity>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Create,
    Modify,
    Delete,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub kind: ChangeKind,
    pub entity: Entity,
}

#[derive(Default)]
pub struct Store {
    pub base: Graph,
    /// Shared, so a map rebuild on another thread can read it while new
    /// data comes in (`snapshot`); writes copy it only while one does.
    pub cur: Arc<Graph>,
    parents: Arc<HashMap<Id, Vec<Id>>>,
    next_id: Id,
    pub undo: Vec<Edit>,
    pub redo: Vec<Edit>,
    /// Bumped on every change to `cur`, so views know to rebuild.
    pub revision: u64,
    /// A relation member whose node wasn't in its tile may get an id from
    /// the node's own id in the server's data (see
    /// `backend::node_aliases`); this maps those ids to the loaded nodes.
    alias: HashMap<Id, Id>,
    /// A note kept with a deletion (why it was made), by entity. It only
    /// matters while that entity is deleted; deleting again replaces it.
    pub delete_notes: HashMap<ERef, String>,
}

/// An entity change as `commit` takes it.
type NodeChange = (ERef, Option<Entity>);
/// A chained loop: (way, walked backwards) in order, and its nodes.
type LoopChain = (Vec<(Id, bool)>, Vec<Id>);

impl Store {
    pub fn new() -> Self {
        Self { next_id: -1, ..Default::default() }
    }

    /// The note kept with the deletion of `r`, if any.
    pub fn delete_note(&self, r: ERef) -> Option<&str> {
        self.delete_notes.get(&r).map(|s| s.as_str())
    }

    pub fn new_id(&mut self) -> Id {
        let id = self.next_id;
        self.next_id -= 1;
        id
    }

    /// The current state and its parent index, sharing this store's data,
    /// for reading on another thread. No base, history or aliases.
    pub fn snapshot(&self) -> Store {
        Store { cur: self.cur.clone(), parents: self.parents.clone(), revision: self.revision, ..Store::new() }
    }

    /// Takes the current state out (for tests that build one store from another).
    pub fn into_cur(self) -> Graph {
        Arc::unwrap_or_clone(self.cur)
    }

    /// Ways that use node `id` (current state).
    pub fn parent_ways(&self, id: Id) -> &[Id] {
        self.parents.get(&id).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Relations (current state) that have `r` as a member.
    pub fn parent_relations(&self, r: ERef) -> Vec<Id> {
        self.cur
            .relations
            .values()
            .filter(|rel| rel.members.iter().any(|m| m.kind == r.kind && m.id == r.id))
            .map(|rel| rel.id)
            .collect()
    }

    fn index_way(&mut self, w: &Way, add: bool) {
        let mut seen = HashSet::new();
        let parents = Arc::make_mut(&mut self.parents);
        for &n in &w.nodes {
            if !seen.insert(n) {
                continue;
            }
            let v = parents.entry(n).or_default();
            if add {
                v.push(w.id);
            } else if let Some(i) = v.iter().position(|&x| x == w.id) {
                v.swap_remove(i);
            }
        }
    }

    /// Sets the current state of one entity, keeping the parent index right.
    fn set(&mut self, r: ERef, e: Option<Entity>) {
        if r.kind == Kind::Way {
            if let Some(old) = self.cur.ways.get(&r.id).cloned() {
                self.index_way(&old, false);
            }
        }
        match e {
            Some(e) => {
                if let Entity::Way(w) = &e {
                    let w = w.clone();
                    self.index_way(&w, true);
                }
                Arc::make_mut(&mut self.cur).put(e);
            }
            None => {
                Arc::make_mut(&mut self.cur).remove(r);
            }
        }
        self.revision += 1;
    }

    /// Adds data loaded from the server. Entities already known (loaded
    /// before, or edited locally) are left alone, so edits are never lost.
    ///
    /// One exception: a loaded node you haven't edited gets any tag keys a
    /// later load has for it and it lacks. Some servers number nodes by
    /// position, so a way reaching past its tile brings bare copies of nodes
    /// that the next tile sends with their tags. A node edited here keeps
    /// exactly what it has. (OSM sends a node with the same tags each time,
    /// so there this never changes anything.)
    pub fn merge_loaded(&mut self, g: Graph) -> usize {
        let mut added = 0;
        let mut enriched = false;
        let mut new_ways = Vec::new();
        let incoming: Vec<Id> = g.nodes.keys().copied().collect();
        for (id, n) in g.nodes {
            match self.base.nodes.get_mut(&id) {
                None => {
                    self.base.nodes.insert(id, n.clone());
                    Arc::make_mut(&mut self.cur).nodes.insert(id, n);
                    added += 1;
                }
                Some(old) => {
                    let missing: Vec<(String, String)> =
                        n.tags.iter().filter(|(k, _)| !old.tags.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
                    if missing.is_empty() || self.cur.nodes.get(&id) != Some(&*old) {
                        continue;
                    }
                    old.tags.extend(missing);
                    Arc::make_mut(&mut self.cur).nodes.insert(id, old.clone());
                    enriched = true;
                }
            }
        }
        for (id, w) in g.ways {
            if let std::collections::hash_map::Entry::Vacant(e) = self.base.ways.entry(id) {
                e.insert(w.clone());
                new_ways.push(w.clone());
                Arc::make_mut(&mut self.cur).ways.insert(id, w);
                added += 1;
            }
        }
        for n in incoming.iter().filter_map(|id| self.cur.nodes.get(id)) {
            for alias in super::backend::node_aliases(&n.tags) {
                self.alias.entry(alias).or_insert(n.id);
            }
        }
        for (id, r) in g.relations {
            if let std::collections::hash_map::Entry::Vacant(e) = self.base.relations.entry(id) {
                e.insert(r.clone());
                Arc::make_mut(&mut self.cur).relations.insert(id, r);
                added += 1;
            }
        }
        if self.resolve_members() {
            enriched = true;
        }
        for w in &new_ways {
            self.index_way(w, true);
        }
        if added > 0 || enriched {
            self.revision += 1;
        }
        added
    }

    /// Points unedited relations' unloaded node members at the loaded node
    /// they stand for, whichever arrived first. True if any changed.
    fn resolve_members(&mut self) -> bool {
        if self.alias.is_empty() {
            return false;
        }
        let mut changed = false;
        let graph = Arc::make_mut(&mut self.cur);
        for (id, base) in self.base.relations.iter_mut() {
            let Some(cur) = graph.relations.get_mut(id) else { continue };
            if *cur != *base {
                continue;
            }
            let mut any = false;
            for m in &mut base.members {
                if m.kind == Kind::Node && !graph.nodes.contains_key(&m.id) {
                    if let Some(&to) = self.alias.get(&m.id) {
                        m.id = to;
                        any = true;
                    }
                }
            }
            if any {
                *cur = base.clone();
                changed = true;
            }
        }
        changed
    }

    /// Applies a list of (ref, new state) as one undoable edit.
    pub fn commit(&mut self, label: impl Into<String>, after: Vec<(ERef, Option<Entity>)>) {
        let mut changes: Vec<(ERef, Option<Entity>, Option<Entity>)> = Vec::with_capacity(after.len());
        let mut seen: HashMap<ERef, usize> = HashMap::new();
        for (r, a) in after {
            if let Some(&i) = seen.get(&r) {
                changes[i] = (r, changes[i].1.clone(), a.clone());
            } else {
                seen.insert(r, changes.len());
                changes.push((r, self.cur.get(r), a.clone()));
            }
            self.set(r, a);
        }
        changes.retain(|(_, b, a)| b != a);
        if !changes.is_empty() {
            self.undo.push(Edit { label: label.into(), changes });
            self.redo.clear();
        }
    }

    /// Records an edit whose new states are already applied to `cur`
    /// (used by live drags). `before` is the state at the start.
    pub fn commit_applied(&mut self, label: impl Into<String>, before: Vec<(ERef, Option<Entity>)>) -> bool {
        let changes: Vec<_> = before
            .into_iter()
            .map(|(r, b)| (r, b, self.cur.get(r)))
            .filter(|(_, b, a)| b != a)
            .collect();
        if changes.is_empty() {
            return false;
        }
        self.undo.push(Edit { label: label.into(), changes });
        self.redo.clear();
        true
    }

    /// Joins the last two edits into one undo step.
    pub fn merge_last_two(&mut self, label: impl Into<String>) {
        if self.undo.len() < 2 {
            return;
        }
        let last = self.undo.pop().unwrap();
        let prev = self.undo.last_mut().unwrap();
        prev.changes.extend(last.changes);
        prev.label = label.into();
    }

    /// Takes the server's newer copy of `r` as the new base (`None` if the
    /// server deleted it) and sets the local state to `local`, as one undo
    /// step. Older history for `r` gets the server's version number, so a
    /// later upload is based on what the server has now.
    pub fn rebase(&mut self, r: ERef, remote: Option<Entity>, local: Option<Entity>, label: &str) {
        match &remote {
            Some(e) => self.base.put(e.clone()),
            None => {
                self.base.remove(r);
            }
        }
        if let Some(v) = remote.as_ref().map(|e| e.version()) {
            for edit in self.undo.iter_mut().chain(self.redo.iter_mut()) {
                for (cr, before, after) in edit.changes.iter_mut() {
                    if *cr == r {
                        for e in [before, after].into_iter().flatten() {
                            super::merge::set_version(e, v);
                        }
                    }
                }
            }
            if let Some(mut e) = self.cur.get(r) {
                super::merge::set_version(&mut e, v);
                Arc::make_mut(&mut self.cur).put(e);
            }
        }
        self.commit(label, vec![(r, local)]);
    }

    /// Changes `cur` without recording history (live drag previews).
    pub fn set_live(&mut self, e: Entity) {
        let r = e.eref();
        self.set(r, Some(e));
    }

    pub fn undo(&mut self) -> Option<String> {
        let edit = self.undo.pop()?;
        for (r, before, _) in edit.changes.iter().rev() {
            self.set(*r, before.clone());
        }
        let label = edit.label.clone();
        self.redo.push(edit);
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        let edit = self.redo.pop()?;
        for (r, _, after) in edit.changes.iter() {
            self.set(*r, after.clone());
        }
        let label = edit.label.clone();
        self.undo.push(edit);
        Some(label)
    }

    /// Undoes or redoes steps until exactly `applied` steps are in effect
    /// (0 = everything undone, `undo.len() + redo.len()` = everything
    /// redone), going through `undo` and `redo` one step at a time. Returns
    /// how many steps it moved; a position past the end stops at the end.
    pub fn jump_to(&mut self, applied: usize) -> usize {
        let mut moved = 0;
        while self.undo.len() > applied && self.undo().is_some() {
            moved += 1;
        }
        while self.undo.len() < applied && self.redo().is_some() {
            moved += 1;
        }
        moved
    }

    /// Every entity touched by an applied edit.
    fn touched(&self) -> BTreeSet<ERef> {
        self.undo.iter().flat_map(|e| e.changes.iter().map(|c| c.0)).collect()
    }

    /// What would be uploaded: current state compared with the server state.
    pub fn diff(&self) -> Vec<Change> {
        let mut out = Vec::new();
        for r in self.touched() {
            match (self.base.get(r), self.cur.get(r)) {
                (None, Some(e)) => out.push(Change { kind: ChangeKind::Create, entity: e }),
                (Some(b), None) => out.push(Change { kind: ChangeKind::Delete, entity: b }),
                (Some(b), Some(e)) if b != e => out.push(Change { kind: ChangeKind::Modify, entity: e }),
                _ => {}
            }
        }
        out
    }

    /// Changed features, the number the Save button shows: each changed
    /// road or other way, each point (POI, address point) and relation
    /// counts once. A bare vertex isn't a feature of its own: moving one
    /// counts as a change to every way it belongs to, so moving the node
    /// where two roads meet is 2 changes, as is joining one road to another.
    pub fn feature_count(&self) -> usize {
        let diff = self.diff();
        let mut features: BTreeSet<ERef> = BTreeSet::new();
        let mut loose: Vec<Id> = Vec::new();
        for c in &diff {
            match &c.entity {
                Entity::Node(n) => {
                    let id = n.id;
                    let tagged = !n.tags.is_empty() || self.base.nodes.get(&id).is_some_and(|b| !b.tags.is_empty());
                    let parents = self.parent_ways(id);
                    if tagged {
                        features.insert(ERef::node(id));
                    } else if !parents.is_empty() {
                        features.extend(parents.iter().map(|w| ERef::way(*w)));
                    } else {
                        loose.push(id);
                    }
                }
                Entity::Way(w) => {
                    features.insert(ERef::way(w.id));
                }
                Entity::Relation(r) => {
                    features.insert(ERef::relation(r.id));
                }
            }
        }
        // An untagged node in no way now: a vertex of a way it was taken out
        // of (that way is counted already), else a lone untagged point.
        for id in loose {
            let was_vertex = self.base.ways.values().any(|w| w.nodes.contains(&id) && self.cur.ways.get(&w.id) != Some(w));
            if !was_vertex {
                features.insert(ERef::node(id));
            }
        }
        features.len()
    }

    pub fn has_changes(&self) -> bool {
        !self.diff().is_empty()
    }

    /// Whether undoing every step would leave the map as it is now: true
    /// when the steps cancel out (draw a road, then delete it). Not the same
    /// as "no changes to save": after a conflict resolved with the server's
    /// version the base matches, but the older steps still hold the old
    /// contents, so undoing them would change the map.
    pub fn undo_all_keeps_map(&self) -> bool {
        let mut first: HashMap<ERef, &Option<Entity>> = HashMap::new();
        for edit in &self.undo {
            for (r, before, _) in &edit.changes {
                first.entry(*r).or_insert(before);
            }
        }
        first.iter().all(|(r, before)| **before == self.cur.get(*r))
    }

    /// Whether clearing the undo history is all Clear would do: nothing is
    /// left to save, and undoing every step leaves the map as it is. Both
    /// are needed: after "Use theirs" the base is the server's version, so
    /// either can hold without the other.
    pub fn clear_is_history_only(&self) -> bool {
        !self.has_changes() && self.undo_all_keeps_map()
    }

    // ---------- editing operations (each is one undoable edit) ----------

    pub fn move_node(&mut self, id: Id, lon: f64, lat: f64) {
        if let Some(mut n) = self.cur.nodes.get(&id).cloned() {
            n.lon = lon;
            n.lat = lat;
            self.commit("Move node", vec![(ERef::node(id), Some(Entity::Node(n)))]);
        }
    }

    pub fn set_tags(&mut self, r: ERef, tags: Tags) {
        if let Some(mut e) = self.cur.get(r) {
            *e.tags_mut() = tags;
            self.commit("Change tags", vec![(r, Some(e))]);
        }
    }

    /// New tags for several features, as one undo step.
    pub fn set_tags_many(&mut self, label: &str, edits: Vec<(ERef, Tags)>) {
        let changes: Vec<_> = edits
            .into_iter()
            .filter_map(|(r, tags)| {
                let mut e = self.cur.get(r)?;
                if *e.tags() == tags {
                    return None;
                }
                *e.tags_mut() = tags;
                Some((r, Some(e)))
            })
            .collect();
        if !changes.is_empty() {
            self.commit(label, changes);
        }
    }

    /// Inserts a new node into `way` after position `index`.
    pub fn insert_node(&mut self, way: Id, index: usize, lon: f64, lat: f64) -> Option<Id> {
        let mut w = self.cur.ways.get(&way).cloned()?;
        // A stale index (the way changed under the pointer) adds nothing.
        if index + 1 > w.nodes.len() {
            return None;
        }
        let id = self.new_id();
        let n = Node { id, version: 0, lon, lat, tags: Tags::new() };
        w.nodes.insert(index + 1, id);
        self.commit(
            "Add node to way",
            vec![(ERef::node(id), Some(Entity::Node(n))), (ERef::way(way), Some(Entity::Way(w)))],
        );
        Some(id)
    }

    /// Adds the existing node `node` to `way` after position `index`, at
    /// (`lon`, `lat`) (iD's actionAddMidpoint with a node that already
    /// exists). Refuses a way that already has the node or a stale index.
    pub fn add_node_to_way(&mut self, way: Id, index: usize, node: Id, lon: f64, lat: f64) -> bool {
        let Some(mut w) = self.cur.ways.get(&way).cloned() else { return false };
        let Some(mut n) = self.cur.nodes.get(&node).cloned() else { return false };
        if index + 1 > w.nodes.len() || w.nodes.contains(&node) {
            return false;
        }
        w.nodes.insert(index + 1, node);
        (n.lon, n.lat) = (lon, lat);
        self.commit("Add node to way", vec![(ERef::node(node), Some(Entity::Node(n))), (ERef::way(way), Some(Entity::Way(w)))]);
        true
    }

    /// Removes `id` from `ways` and returns the changes (ways left with
    /// fewer than two nodes are deleted, plus their orphaned nodes).
    fn detach_node_changes(&self, id: Id, out: &mut Vec<(ERef, Option<Entity>)>, gone: &mut HashSet<ERef>) {
        for &wid in self.parent_ways(id) {
            let Some(mut w) = self.cur.ways.get(&wid).cloned() else { continue };
            let closed = w.is_closed();
            w.nodes.retain(|&n| n != id);
            if closed && w.nodes.first() != w.nodes.last() {
                if let Some(&f) = w.nodes.first() {
                    w.nodes.push(f);
                }
            }
            w.nodes.dedup();
            let distinct: HashSet<_> = w.nodes.iter().collect();
            if distinct.len() < 2 || (closed && distinct.len() < 3) {
                self.way_delete_changes(&w, out, gone, Some(id));
            } else {
                out.push((ERef::way(wid), Some(Entity::Way(w))));
            }
        }
    }

    fn way_delete_changes(
        &self,
        w: &Way,
        out: &mut Vec<(ERef, Option<Entity>)>,
        gone: &mut HashSet<ERef>,
        skip_node: Option<Id>,
    ) {
        let wr = ERef::way(w.id);
        if !gone.insert(wr) {
            return;
        }
        self.relation_member_removal(wr, out);
        out.push((wr, None));
        let orig = self.cur.ways.get(&w.id).map(|w| w.nodes.clone()).unwrap_or_default();
        for n in orig {
            if Some(n) == skip_node || gone.contains(&ERef::node(n)) {
                continue;
            }
            let only_this = self.parent_ways(n).iter().all(|&p| p == w.id);
            let untagged = self.cur.nodes.get(&n).map(|n| n.tags.is_empty()).unwrap_or(false);
            if only_this && untagged && self.parent_relations(ERef::node(n)).is_empty() {
                gone.insert(ERef::node(n));
                out.push((ERef::node(n), None));
            }
        }
    }

    fn relation_member_removal(&self, r: ERef, out: &mut Vec<(ERef, Option<Entity>)>) {
        let mut emptied = HashSet::new();
        self.member_removal(r, out, &mut emptied);
    }

    /// Takes `r` out of its relations. Like iD, a relation left with no
    /// members is deleted too (and taken out of its own relations).
    fn member_removal(&self, r: ERef, out: &mut Vec<(ERef, Option<Entity>)>, emptied: &mut HashSet<Id>) {
        for rid in self.parent_relations(r) {
            if emptied.contains(&rid) {
                continue;
            }
            // Start from the relation as this change already leaves it: a
            // cascade can reach the same relation by several paths, and each
            // removal must build on the last (`commit` keeps the last entry).
            let pending = out.iter().rev().find(|(e, _)| *e == ERef::relation(rid)).map(|(_, x)| x.clone());
            let rel = match pending {
                Some(Some(Entity::Relation(rel))) => Some(rel),
                Some(_) => None, // already deleted
                None => self.cur.relations.get(&rid).cloned(),
            };
            if let Some(mut rel) = rel {
                rel.members.retain(|m| !(m.kind == r.kind && m.id == r.id));
                self.put_or_delete_relation(rel, out, emptied);
            }
        }
    }

    fn put_or_delete_relation(&self, rel: Relation, out: &mut Vec<(ERef, Option<Entity>)>, emptied: &mut HashSet<Id>) {
        let rr = ERef::relation(rel.id);
        if rel.members.is_empty() {
            emptied.insert(rel.id);
            self.member_removal(rr, out, emptied);
            out.push((rr, None));
        } else {
            out.push((rr, Some(Entity::Relation(rel))));
        }
    }

    /// Removes member `index` from a relation, as one undo step; the
    /// relation is deleted if that was its last member (iD's
    /// actionDeleteMember).
    pub fn remove_member(&mut self, rel: Id, index: usize) {
        let Some(mut r) = self.cur.relations.get(&rel).cloned() else { return };
        if index >= r.members.len() {
            return;
        }
        r.members.remove(index);
        let label = if r.members.is_empty() { "Delete relation" } else { "Change relation members" };
        let mut out = Vec::new();
        self.put_or_delete_relation(r, &mut out, &mut HashSet::new());
        self.commit(label, out);
    }

    pub fn delete(&mut self, r: ERef) {
        let mut out = Vec::new();
        let mut gone = HashSet::new();
        match r.kind {
            Kind::Node => {
                if !self.cur.nodes.contains_key(&r.id) {
                    return;
                }
                self.detach_node_changes(r.id, &mut out, &mut gone);
                self.relation_member_removal(r, &mut out);
                out.push((r, None));
            }
            Kind::Way => {
                let Some(w) = self.cur.ways.get(&r.id).cloned() else { return };
                self.way_delete_changes(&w, &mut out, &mut gone, None);
            }
            Kind::Relation => {
                self.relation_member_removal(r, &mut out);
                out.push((r, None));
            }
        }
        self.commit(format!("Delete {}", r.kind.as_str()), out);
    }

    /// Starts a new way from `first` to `second` (both existing node ids).
    pub fn start_way(&mut self, first: Id, second: Id) -> Id {
        let id = self.new_id();
        let w = Way { id, version: 0, nodes: vec![first, second], tags: Tags::new() };
        self.commit("Draw line", vec![(ERef::way(id), Some(Entity::Way(w)))]);
        id
    }

    pub fn append_to_way(&mut self, way: Id, node: Id) {
        if let Some(mut w) = self.cur.ways.get(&way).cloned() {
            w.nodes.push(node);
            self.commit("Continue line", vec![(ERef::way(way), Some(Entity::Way(w)))]);
        }
    }

    pub fn add_node(&mut self, lon: f64, lat: f64, tags: Tags) -> Id {
        let id = self.new_id();
        let n = Node { id, version: 0, lon, lat, tags };
        self.commit("Add point", vec![(ERef::node(id), Some(Entity::Node(n)))]);
        id
    }

    /// Splits every open parent way of `node` at that node (iD's Split).
    /// The original way keeps the first part; each new way copies the tags
    /// and joins the same relations with the same role. Returns new way ids.
    pub fn split_at(&mut self, node: Id) -> Vec<Id> {
        self.split_ways_at(node, None)
    }

    /// Like `split_at`, but only the ways in `only` (when given). In a turn
    /// restriction, a split "from" or "to" way keeps only the part that
    /// touches the "via", as iD does.
    pub fn split_ways_at(&mut self, node: Id, only: Option<&[Id]>) -> Vec<Id> {
        let mut out = Vec::new();
        let mut created = Vec::new();
        let parents = self.split_candidates(node, only);
        for wid in parents {
            let Some(w) = self.cur.ways.get(&wid).cloned() else { continue };
            let Some((a, b)) = self.split_parts(&w, node) else { continue };
            // As in iD, the original way keeps the longer part
            // (so its id and history stay with most of the road).
            let kept_second = self.path_len(&b) > self.path_len(&a);
            let (keep, give) = if kept_second { (b, a) } else { (a, b) };
            let new_id = self.new_id();
            let mut first = w.clone();
            first.nodes = keep;
            let second = Way { id: new_id, version: 0, nodes: give, tags: w.tags.clone() };
            let ends = |v: &[Id]| [v[0], *v.last().unwrap()];
            let (first_ends, second_ends) = (ends(&first.nodes), ends(&second.nodes));
            out.push((ERef::way(wid), Some(Entity::Way(first))));
            out.push((ERef::way(new_id), Some(Entity::Way(second))));
            for rid in self.parent_relations(ERef::way(wid)) {
                let mut rel = match out.iter().rev().find(|(r, _)| *r == ERef::relation(rid)) {
                    Some((_, Some(Entity::Relation(r)))) => r.clone(),
                    _ => self.cur.relations[&rid].clone(),
                };
                if let Some(pos) = rel.members.iter().position(|m| m.kind == Kind::Way && m.id == wid) {
                    let role = rel.members[pos].role.clone();
                    let restriction = rel.tags.get("type").is_some_and(|t| t.starts_with("restriction"));
                    let via = if restriction && (role == "from" || role == "to") { self.via_nodes(&rel) } else { HashSet::new() };
                    let touches = |ends: &[Id; 2]| ends.iter().any(|n| via.contains(n));
                    let (a, b) = (touches(&first_ends), touches(&second_ends));
                    if !via.is_empty() && a != b {
                        // Keep only the part at the via; the other part leaves the relation.
                        if b {
                            rel.members[pos].id = new_id;
                        }
                    } else {
                        // The new part goes on the side of the old one it
                        // follows along the relation, so a route stays in
                        // order. The route may run the way backwards: its
                        // neighbours in the member list tell.
                        let (first_node, last_node) = (w.nodes[0], *w.nodes.last().unwrap());
                        let touches_member = |i: usize, n: Id| {
                            rel.members.get(i).is_some_and(|m| m.kind == Kind::Way && self.cur.ways.get(&m.id).is_some_and(|x| x.nodes.first() == Some(&n) || x.nodes.last() == Some(&n)))
                        };
                        let backwards = (pos > 0 && touches_member(pos - 1, last_node) && !touches_member(pos - 1, first_node))
                            || (touches_member(pos + 1, first_node) && !touches_member(pos + 1, last_node));
                        // Along the way the parts run a then b; the new one is a when the old kept b.
                        let new_first = kept_second != backwards;
                        let at = if new_first { pos } else { pos + 1 };
                        rel.members.insert(at, Member { kind: Kind::Way, id: new_id, role });
                    }
                }
                out.push((ERef::relation(rid), Some(Entity::Relation(rel))));
            }
            created.push(new_id);
        }
        if !out.is_empty() {
            self.commit("Split", out);
        }
        created
    }

    /// The ways a split at `node` cuts, as iD's `waysForNode`: closed ways,
    /// and open ways where the node is not an end. When any of them is a
    /// line, areas are left alone.
    pub fn split_candidates(&self, node: Id, only: Option<&[Id]>) -> Vec<Id> {
        let ways: Vec<Id> = self
            .parent_ways(node)
            .iter()
            .copied()
            .filter(|w| only.is_none_or(|o| o.contains(w)))
            .filter(|w| {
                self.cur.ways.get(w).is_some_and(|w| {
                    w.is_closed() || w.nodes.get(1..w.nodes.len().saturating_sub(1)).is_some_and(|inner| inner.contains(&node))
                })
            })
            // A standalone area isn't split: its two halves would be open
            // outlines carrying area tags, and the area would vanish.
            .filter(|w| self.cur.ways.get(w).is_some_and(|w| !(w.is_closed() && crate::style::is_area(&w.tags))))
            .collect();
        let is_line = |w: &Id| self.cur.ways.get(w).is_some_and(|w| !w.is_closed() || !crate::style::is_area(&w.tags));
        if only.is_none() && ways.iter().any(is_line) {
            ways.into_iter().filter(is_line).collect()
        } else {
            ways
        }
    }

    /// The two node lists a split of `w` at `node` makes. A closed way is
    /// cut at the node and at the node farthest from it relative to the
    /// straight distance (iD's rule), so both parts are sensible.
    fn split_parts(&self, w: &Way, node: Id) -> Option<(Vec<Id>, Vec<Id>)> {
        if w.is_closed() {
            let ring = &w.nodes[..w.nodes.len() - 1];
            let n = ring.len();
            if n < 3 {
                return None;
            }
            let at = ring.iter().position(|&x| x == node)?;
            let d = |a: Id, b: Id| self.dist(a, b);
            // Shortest distance along the ring from `at` to each node.
            let mut along = vec![f64::INFINITY; n];
            let mut acc = 0.0;
            let mut i = (at + 1) % n;
            while i != at {
                acc += d(ring[i], ring[(i + n - 1) % n]);
                along[i] = acc;
                i = (i + 1) % n;
            }
            acc = 0.0;
            i = (at + n - 1) % n;
            while i != at {
                acc += d(ring[i], ring[(i + 1) % n]);
                along[i] = along[i].min(acc);
                i = (i + n - 1) % n;
            }
            let mut best = None;
            let mut score = 0.0;
            for (k, a) in along.iter().enumerate() {
                if k == at {
                    continue;
                }
                let r = a / d(ring[at], ring[k]).max(1e-6);
                if r > score {
                    score = r;
                    best = Some(k);
                }
            }
            let h = best?;
            let (mut p, mut q) = (Vec::new(), Vec::new());
            let mut k = at;
            loop {
                p.push(ring[k]);
                if k == h {
                    break;
                }
                k = (k + 1) % n;
            }
            k = h;
            loop {
                q.push(ring[k]);
                if k == at {
                    break;
                }
                k = (k + 1) % n;
            }
            return Some((p, q));
        }
        let i = w.nodes.iter().skip(1).position(|&x| x == node)? + 1;
        if i + 1 >= w.nodes.len() {
            return None;
        }
        Some((w.nodes[..=i].to_vec(), w.nodes[i..].to_vec()))
    }

    fn dist(&self, a: Id, b: Id) -> f64 {
        match (self.cur.nodes.get(&a), self.cur.nodes.get(&b)) {
            (Some(a), Some(b)) => {
                let (ax, ay) = xy(a.lon, a.lat);
                let (bx, by) = xy(b.lon, b.lat);
                ((ax - bx).powi(2) + (ay - by).powi(2)).sqrt()
            }
            _ => 1e-6,
        }
    }

    fn path_len(&self, nodes: &[Id]) -> f64 {
        nodes.windows(2).map(|p| self.dist(p[0], p[1])).sum()
    }

    /// Nodes of a restriction's "via" members (a node, or a way's nodes).
    fn via_nodes(&self, rel: &Relation) -> HashSet<Id> {
        let mut out = HashSet::new();
        for m in rel.members.iter().filter(|m| m.role == "via") {
            match m.kind {
                Kind::Node => {
                    out.insert(m.id);
                }
                Kind::Way => {
                    // A way with no nodes (bad server data) has no ends.
                    if let Some(w) = self.cur.ways.get(&m.id) {
                        out.extend(w.nodes.first().into_iter().chain(w.nodes.last()).copied());
                    }
                }
                Kind::Relation => {}
            }
        }
        out
    }

    /// Makes a closed way a circle (iD's Circularize), in Mercator metres
    /// (conformal, so circles stay round). Junction or tagged nodes keep
    /// their angle and land on the circle; the others are spaced evenly
    /// between them, and nodes are added so no step exceeds `max_step_deg`.
    pub fn circularize(&mut self, wid: Id, max_step_deg: f64) -> Result<(), String> {
        let w = self.cur.ways.get(&wid).cloned().ok_or("no such way")?;
        if !w.is_closed() {
            return Err("only closed ways can be made circular".into());
        }
        let ring: Vec<Id> = w.nodes[..w.nodes.len() - 1].to_vec();
        let (mut changes, new_ring) = self.circle_ring(&ring, max_step_deg)?;
        let mut w2 = w.clone();
        w2.nodes = new_ring.clone();
        w2.nodes.push(new_ring[0]);
        changes.push((ERef::way(wid), Some(Entity::Way(w2))));
        self.commit("Circularize", changes);
        Ok(())
    }

    /// Circularize for the selected ways: one closed way, or several open
    /// ways that join end to end into one closed loop (a roundabout split
    /// at its junctions). Each way keeps its direction and end nodes.
    pub fn circularize_ways(&mut self, wids: &[Id], max_step_deg: f64) -> Result<(), String> {
        if let [wid] = wids {
            return self.circularize(*wid, max_step_deg);
        }
        let (walk, ring) = self.chain_loop(wids)?;
        let (mut changes, new_ring) = self.circle_ring(&ring, max_step_deg)?;
        // The new ring starts at ring[0], the first node of the first way.
        let pos = |n: Id| new_ring.iter().position(|&x| x == n).unwrap_or(0);
        for (i, &(wid, rev)) in walk.iter().enumerate() {
            let w = &self.cur.ways[&wid];
            let (first, last) = if rev { (w.nodes[w.nodes.len() - 1], w.nodes[0]) } else { (w.nodes[0], w.nodes[w.nodes.len() - 1]) };
            let (p0, p1) = (pos(first), if i + 1 == walk.len() { new_ring.len() } else { pos(last) });
            let mut nodes: Vec<Id> = new_ring[p0..p1].to_vec();
            nodes.push(last);
            if rev {
                nodes.reverse();
            }
            let mut w2 = w.clone();
            w2.nodes = nodes;
            changes.push((ERef::way(wid), Some(Entity::Way(w2))));
        }
        self.commit("Circularize", changes);
        Ok(())
    }

    /// Can these ways be circularized as one loop? (A single closed way, or
    /// several open ways joined end to end into a loop.)
    pub fn ways_form_loop(&self, wids: &[Id]) -> bool {
        match wids {
            [wid] => self.cur.ways.get(wid).is_some_and(|w| w.is_closed()),
            _ => self.chain_loop(wids).is_ok(),
        }
    }

    /// Chains open ways end to end into one simple loop: the ways in walking
    /// order (each flagged when walked against its own direction) and the
    /// loop's nodes, without the repeated closing node.
    fn chain_loop(&self, wids: &[Id]) -> Result<LoopChain, String> {
        let bad = || "these ways don't join up into one loop".to_string();
        let mut ways = Vec::new();
        for id in wids {
            if ways.iter().any(|w: &&Way| w.id == *id) {
                return Err(bad());
            }
            let w = self.cur.ways.get(id).ok_or("a way is not loaded")?;
            if w.is_closed() {
                return Err("a closed way can't be combined with others".into());
            }
            if w.nodes.len() < 2 {
                return Err(bad());
            }
            ways.push(w);
        }
        if ways.len() < 2 {
            return Err(bad());
        }
        // Every node is in one way's middle, or is the end of exactly two.
        let mut count: HashMap<Id, usize> = HashMap::new();
        for w in &ways {
            for n in &w.nodes {
                *count.entry(*n).or_default() += 1;
            }
        }
        for w in &ways {
            let (a, b) = (w.nodes[0], w.nodes[w.nodes.len() - 1]);
            if count[&a] != 2 || count[&b] != 2 {
                return Err(bad());
            }
            if w.nodes[1..w.nodes.len() - 1].iter().any(|n| count[n] != 1) {
                return Err(bad());
            }
        }
        let mut walk = vec![(ways[0].id, false)];
        let mut ring: Vec<Id> = ways[0].nodes[..ways[0].nodes.len() - 1].to_vec();
        let start = ways[0].nodes[0];
        let mut at = ways[0].nodes[ways[0].nodes.len() - 1];
        while at != start {
            let next = ways.iter().find(|w| !walk.iter().any(|(id, _)| *id == w.id) && (w.nodes[0] == at || w.nodes[w.nodes.len() - 1] == at));
            let Some(w) = next else { return Err(bad()) };
            let rev = w.nodes[0] != at;
            let mut nodes = w.nodes.clone();
            if rev {
                nodes.reverse();
            }
            at = nodes[nodes.len() - 1];
            nodes.pop();
            ring.extend(nodes);
            walk.push((w.id, rev));
        }
        if walk.len() != ways.len() {
            return Err(bad());
        }
        Ok((walk, ring))
    }

    /// Fits `ring` (a loop's nodes, no repeated closing node) to a circle:
    /// the node changes, and the new ring starting at the old first node.
    fn circle_ring(&mut self, ring: &[Id], max_step_deg: f64) -> Result<(Vec<NodeChange>, Vec<Id>), String> {
        use crate::geo::{project, unproject};
        if ring.len() < 3 {
            return Err("way too short".into());
        }
        let pts: Vec<[f64; 2]> = ring
            .iter()
            .map(|n| self.cur.nodes.get(n).map(|n| project(n.lon, n.lat)).ok_or("node not loaded"))
            .collect::<Result<_, _>>()?;
        let k = pts.len() as f64;
        let c = [pts.iter().map(|p| p[0]).sum::<f64>() / k, pts.iter().map(|p| p[1]).sum::<f64>() / k];
        let r = pts.iter().map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt()).sum::<f64>() / k;
        let ang = |p: [f64; 2]| (p[1] - c[1]).atan2(p[0] - c[0]);
        // Winding: positive signed area = anticlockwise.
        let area: f64 = (0..pts.len()).map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            a[0] * b[1] - b[0] * a[1]
        }).sum();
        let dir = if area >= 0.0 { 1.0 } else { -1.0 };
        let is_key = |s: &Self, n: Id| s.parent_ways(n).len() > 1 || !s.cur.nodes[&n].tags.is_empty();
        let mut keys: Vec<usize> = (0..ring.len()).filter(|&i| is_key(self, ring[i])).collect();
        if keys.is_empty() {
            keys.push(0);
        }
        let step_max = max_step_deg.to_radians();
        let tau = std::f64::consts::TAU;
        let mut new_ring: Vec<Id> = Vec::new();
        let mut changes: Vec<(ERef, Option<Entity>)> = Vec::new();
        let place = |s: &mut Self, changes: &mut Vec<(ERef, Option<Entity>)>, id: Option<Id>, a: f64| -> Id {
            let (lon, lat) = unproject([c[0] + r * a.cos(), c[1] + r * a.sin()]);
            match id {
                Some(id) => {
                    let mut n = s.cur.nodes[&id].clone();
                    n.lon = lon;
                    n.lat = lat;
                    changes.push((ERef::node(id), Some(Entity::Node(n))));
                    id
                }
                None => {
                    let id = s.new_id();
                    changes.push((ERef::node(id), Some(Entity::Node(Node { id, version: 0, lon, lat, tags: Tags::new() }))));
                    id
                }
            }
        };
        for (ki, &start) in keys.iter().enumerate() {
            let end = keys[(ki + 1) % keys.len()];
            let a0 = ang(pts[start]);
            let mut span = if keys.len() == 1 { tau } else { (ang(pts[end]) - a0) * dir };
            while span <= 0.0 {
                span += tau;
            }
            new_ring.push(place(self, &mut changes, Some(ring[start]), a0));
            let inner: Vec<Id> = if keys.len() == 1 {
                (1..ring.len()).map(|j| ring[(start + j) % ring.len()]).collect()
            } else {
                let mut v = Vec::new();
                let mut j = (start + 1) % ring.len();
                while j != end {
                    v.push(ring[j]);
                    j = (j + 1) % ring.len();
                }
                v
            };
            let needed = ((span / step_max).ceil() as usize).saturating_sub(1).max(inner.len());
            for m in 0..needed {
                let a = a0 + dir * span * (m + 1) as f64 / (needed + 1) as f64;
                new_ring.push(place(self, &mut changes, inner.get(m).copied(), a));
            }
        }
        // Rotate so the ring still starts at its original first node.
        let first = ring[0];
        let p = new_ring.iter().position(|&n| n == first).unwrap_or(0);
        new_ring.rotate_left(p);
        Ok((changes, new_ring))
    }

    /// Reverses a way's direction, flipping direction-dependent tags as
    /// iD does (oneway=-1, *:forward/*:backward, *:left/*:right, direction).
    pub fn reverse_way(&mut self, wid: Id) {
        let Some(mut w) = self.cur.ways.get(&wid).cloned() else { return };
        w.nodes.reverse();
        // A road that is one-way without a oneway tag (a motorway or a
        // roundabout) keeps its traffic direction: it gets oneway=-1.
        let implicit = !w.tags.contains_key("oneway")
            && (w.tags.get("highway").is_some_and(|h| h == "motorway")
                || w.tags.get("junction").is_some_and(|j| j == "roundabout" || j == "circular"));
        w.tags = reverse_tags(&w.tags);
        if implicit {
            w.tags.insert("oneway".into(), "-1".into());
        }
        // As iD: tags on its nodes that depend on the way's direction (a
        // stop sign's direction=forward, traffic_signals:direction) flip too.
        let mut seen = HashSet::new();
        let mut changes = Vec::new();
        for id in w.nodes.iter().copied().filter(|n| seen.insert(*n)) {
            let Some(n) = self.cur.nodes.get(&id) else { continue };
            if n.tags.is_empty() {
                continue;
            }
            let t = reverse_tags(&n.tags);
            if t != n.tags {
                let mut n = n.clone();
                n.tags = t;
                changes.push((ERef::node(id), Some(Entity::Node(n))));
            }
        }
        changes.insert(0, (ERef::way(wid), Some(Entity::Way(w))));
        // As iD: a route's forward/backward role for this way flips too.
        for rid in self.parent_relations(ERef::way(wid)) {
            let Some(mut rel) = self.cur.relations.get(&rid).cloned() else { continue };
            let mut changed = false;
            for m in rel.members.iter_mut().filter(|m| m.kind == Kind::Way && m.id == wid) {
                let flipped = match m.role.as_str() {
                    "forward" | "forwards" => "backward",
                    "backward" | "backwards" => "forward",
                    _ => continue,
                };
                m.role = flipped.to_string();
                changed = true;
            }
            if changed {
                changes.push((ERef::relation(rid), Some(Entity::Relation(rel))));
            }
        }
        self.commit("Reverse", changes);
    }

    /// The turn restriction a Disconnect would break: one whose via node, or
    /// a node joining two of its member ways, is cut off from one of its
    /// member `ways` (iD disables Disconnect then).
    pub fn disconnect_breaks(&self, nodes: &[Id], ways: &[Id]) -> Option<Id> {
        self.cur.relations.values().find_map(|rel| {
            let t = rel.tags.get("type").map(String::as_str).unwrap_or("");
            if t != "restriction" && !t.starts_with("restriction:") {
                return None;
            }
            let via_hit = rel.members.iter().any(|m| m.role == "via" && m.kind == Kind::Node && nodes.contains(&m.id));
            let way_hit = rel.members.iter().any(|m| m.kind == Kind::Way && ways.contains(&m.id));
            // Way members (from, via ways, to) join each other at shared
            // nodes; cutting one of them off such a node breaks the chain.
            let member_ways: Vec<Id> = rel.members.iter().filter(|m| m.kind == Kind::Way).map(|m| m.id).collect();
            let has = |w: Id, n: Id| self.cur.ways.get(&w).is_some_and(|x| x.nodes.contains(&n));
            let junction_hit = nodes.iter().any(|n| {
                member_ways.iter().any(|w| ways.contains(w) && has(*w, *n) && member_ways.iter().any(|o| o != w && has(*o, *n)))
            });
            ((via_hit && way_hit) || junction_hit).then_some(rel.id)
        })
    }

    /// What disconnect_node would cut: (the node, the ways given a copy).
    fn disconnect_node_scope(&self, node: Id) -> Vec<Id> {
        self.parent_ways(node).iter().skip(1).copied().collect()
    }

    /// What disconnect_way would cut: the nodes `wid` shares.
    pub fn disconnect_way_scope(&self, wid: Id) -> Vec<Id> {
        let Some(w) = self.cur.ways.get(&wid) else { return Vec::new() };
        let mut seen = std::collections::HashSet::new();
        w.nodes.iter().copied().filter(|n| seen.insert(*n) && self.parent_ways(*n).iter().any(|p| *p != wid)).collect()
    }

    /// The restriction Disconnect at this vertex would break, if any.
    pub fn disconnect_node_breaks(&self, node: Id) -> Option<Id> {
        // The first parent way keeps the node; the others leave it.
        self.disconnect_breaks(&[node], &self.disconnect_node_scope(node))
    }

    /// The restriction Disconnect of this way would break, if any.
    pub fn disconnect_way_breaks(&self, wid: Id) -> Option<Id> {
        // Only `wid` leaves its shared nodes; the other ways keep them.
        self.disconnect_breaks(&self.disconnect_way_scope(wid), &[wid])
    }

    /// Splits node `node` so each parent way but the first gets its own copy
    /// (iD's Disconnect at a vertex). Returns how many ways were let go.
    /// Does nothing when that would break a turn restriction.
    pub fn disconnect_node(&mut self, node: Id) -> usize {
        let Some(n) = self.cur.nodes.get(&node).cloned() else { return 0 };
        let ways: Vec<Id> = self.parent_ways(node).to_vec();
        if ways.len() < 2 || self.disconnect_node_breaks(node).is_some() {
            return 0;
        }
        let mut changes = Vec::new();
        for wid in ways.iter().skip(1) {
            let Some(mut w) = self.cur.ways.get(wid).cloned() else { continue };
            let id = self.new_id();
            changes.push((ERef::node(id), Some(Entity::Node(Node { id, version: 0, lon: n.lon, lat: n.lat, tags: Tags::new() }))));
            for x in w.nodes.iter_mut() {
                if *x == node {
                    *x = id;
                }
            }
            changes.push((ERef::way(*wid), Some(Entity::Way(w))));
        }
        let k = ways.len() - 1;
        self.commit("Disconnect", changes);
        k
    }

    /// Gives way `wid` its own copy of every node it shares with another
    /// way (iD's Disconnect with a way selected). Returns how many nodes.
    /// Does nothing when that would break a turn restriction.
    pub fn disconnect_way(&mut self, wid: Id) -> usize {
        let Some(mut w) = self.cur.ways.get(&wid).cloned() else { return 0 };
        let shared = self.disconnect_way_scope(wid);
        // A shared node outside the loaded data can't be copied: do nothing.
        if shared.is_empty() || shared.iter().any(|n| !self.cur.nodes.contains_key(n)) || self.disconnect_way_breaks(wid).is_some() {
            return 0;
        }
        let mut changes = Vec::new();
        for old in &shared {
            let n = self.cur.nodes[old].clone();
            let id = self.new_id();
            changes.push((ERef::node(id), Some(Entity::Node(Node { id, version: 0, lon: n.lon, lat: n.lat, tags: Tags::new() }))));
            for x in w.nodes.iter_mut() {
                if x == old {
                    *x = id;
                }
            }
        }
        changes.push((ERef::way(wid), Some(Entity::Way(w))));
        let k = shared.len();
        self.commit("Disconnect", changes);
        k
    }

    /// How far (as a share of the end-to-end length) the most out-of-line
    /// node of an open way sits from the straight line between its ends.
    pub fn bend_of(&self, wid: Id) -> Option<f64> {
        let w = self.cur.ways.get(&wid)?;
        let pts: Vec<(f64, f64)> = w.nodes.iter().filter_map(|n| self.cur.nodes.get(n)).map(|n| xy(n.lon, n.lat)).collect();
        if pts.len() < 3 || w.is_closed() {
            return None;
        }
        let (a, b) = (pts[0], *pts.last().unwrap());
        let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        if len == 0.0 {
            return None;
        }
        let worst = pts[1..pts.len() - 1].iter().map(|p| ((b.0 - a.0) * (a.1 - p.1) - (a.0 - p.0) * (b.1 - a.1)).abs() / len).fold(0.0, f64::max);
        Some(worst / len)
    }

    /// Straightens an open way between its ends (iD's Straighten): plain
    /// nodes used only by this way go, the rest move onto the line.
    pub fn straighten_way(&mut self, wid: Id) -> Result<(), String> {
        let Some(mut w) = self.cur.ways.get(&wid).cloned() else { return Err("Nothing to straighten".into()) };
        if w.nodes.iter().any(|n| !self.cur.nodes.contains_key(n)) {
            return Err("This can't be straightened because not all of it has loaded".into());
        }
        match self.bend_of(wid) {
            None => return Err("This can't be straightened: it needs an open line with 3 or more nodes".into()),
            Some(b) if b > 0.2 => return Err("This can't be straightened because it bends a lot".into()),
            Some(b) if b < 1e-6 => return Err("This is already straight".into()),
            _ => {}
        }
        let a = self.cur.nodes[&w.nodes[0]].clone();
        let z = self.cur.nodes[w.nodes.last().unwrap()].clone();
        let (ax, ay) = xy(a.lon, a.lat);
        let (zx, zy) = xy(z.lon, z.lat);
        let (dx, dy) = (zx - ax, zy - ay);
        let l2 = dx * dx + dy * dy;
        let mut changes = Vec::new();
        let mut keep = vec![w.nodes[0]];
        let last = w.nodes.len() - 1;
        for &id in &w.nodes[1..last] {
            let n = self.cur.nodes[&id].clone();
            let plain = n.tags.is_empty()
                && self.parent_ways(id).len() == 1
                && self.parent_relations(ERef::node(id)).is_empty()
                && w.nodes.iter().filter(|x| **x == id).count() == 1;
            if plain {
                changes.push((ERef::node(id), None));
                continue;
            }
            let (px, py) = xy(n.lon, n.lat);
            let t = (((px - ax) * dx + (py - ay) * dy) / l2).clamp(0.0, 1.0);
            let (lon, lat) = unxy(ax + t * dx, ay + t * dy);
            let mut m = n.clone();
            m.lon = lon;
            m.lat = lat;
            changes.push((ERef::node(id), Some(Entity::Node(m))));
            keep.push(id);
        }
        keep.push(w.nodes[last]);
        w.nodes = keep;
        // The way first, so deleted nodes are no longer in it.
        changes.insert(0, (ERef::way(wid), Some(Entity::Way(w))));
        self.commit("Straighten", changes);
        Ok(())
    }

    /// Throws away all local data and history (after an upload or a server switch).
    pub fn clear(&mut self) {
        *self = Store::new();
        self.revision = 1;
    }

    /// The id the next new entity will get (new ids count down from -1).
    pub fn next_new_id(&self) -> Id {
        self.next_id
    }

    /// Puts back edits kept from an earlier run (app/saved_edits.rs).
    /// `base` is the server state they were made on: it replaces any copy
    /// loaded since, so Save's check sees what changed on the server and
    /// merges it. The steps are then applied again, so undo and redo work
    /// over them. Only for a store with no history of its own.
    pub fn restore_edits(&mut self, base: Vec<Entity>, undo: Vec<Edit>, redo: Vec<Edit>, next_id: Id) {
        for e in base {
            let r = e.eref();
            self.base.put(e.clone());
            self.set(r, Some(e));
        }
        for edit in undo {
            for (r, _, after) in &edit.changes {
                self.set(*r, after.clone());
            }
            self.undo.push(edit);
        }
        self.redo = redo;
        self.next_id = self.next_id.min(next_id);
        self.revision += 1;
    }
}

/// Web Mercator metres, for flat geometry over short distances.
fn xy(lon: f64, lat: f64) -> (f64, f64) {
    let r = 6_378_137.0;
    (lon.to_radians() * r, (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln() * r)
}

fn unxy(x: f64, y: f64) -> (f64, f64) {
    let r = 6_378_137.0;
    ((x / r).to_degrees(), (2.0 * (y / r).exp().atan() - std::f64::consts::FRAC_PI_2).to_degrees())
}

/// iD's reverse tag flips for a way (or a node on a reversed way): key
/// parts and values that depend on the way's direction.
pub fn reverse_tags(tags: &Tags) -> Tags {
    reverse_tags_with(tags, false)
}

/// iD's actionReverse tag rules. `absolute` is for a node reversed on its
/// own: then a compass or degree `direction` turns round too.
///
/// Unlike iD, `oneway` and `oneway:*` flip as well (yes ↔ -1), so
/// reversing a way keeps its traffic direction.
pub fn reverse_tags_with(tags: &Tags, absolute: bool) -> Tags {
    let swap_key = |k: &str| -> String {
        let red_turn = k.starts_with("red_turn:right") || k.starts_with("red_turn:left");
        if red_turn {
            return k.to_string();
        }
        for (a, b) in [(":right", ":left"), (":left", ":right"), (":forward", ":backward"), (":backward", ":forward")] {
            if let Some(stem) = k.strip_suffix(a) {
                return format!("{stem}{b}");
            }
        }
        for (a, b) in [(":right:", ":left:"), (":left:", ":right:"), (":forward:", ":backward:"), (":backward:", ":forward:")] {
            if let Some(i) = k.find(a) {
                return format!("{}{}{}", &k[..i], b, &k[i + a.len()..]);
            }
        }
        k.to_string()
    };
    let flip = |v: &str| -> Option<&'static str> {
        Some(match v {
            "left" => "right",
            "right" => "left",
            "up" => "down",
            "down" => "up",
            "forward" | "forwards" => "backward",
            "backward" | "backwards" => "forward",
            _ => return None,
        })
    };
    const COMPASS: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
    let keep_value = |k: &str| {
        ["description", "name", "note", "website", "ref", "source", "comment", "watch", "attribution"].iter().any(|w| k.contains(w))
            || k.starts_with("turn:lanes")
            || (k == "side" && tags.get("highway").is_some_and(|h| h == "cyclist_waiting_aid"))
    };
    let mut out = Tags::new();
    for (k, v) in tags {
        let v2 = if keep_value(k) {
            v.clone()
        } else if k == "incline" && (v.starts_with(|c: char| c.is_ascii_digit() || c == '.') || ((v.starts_with('-') || v.starts_with('+')) && v[1..].starts_with(|c: char| c.is_ascii_digit() || c == '.'))) {
            // A number turns its sign: 5% ↔ -5%, +5% → -5%.
            match v.as_bytes()[0] {
                b'-' => v[1..].to_string(),
                b'+' => format!("-{}", &v[1..]),
                _ => format!("-{v}"),
            }
        } else if k == "oneway" || k.starts_with("oneway:") {
            match v.as_str() {
                "yes" | "1" | "true" => "-1".to_string(),
                "-1" => "yes".to_string(),
                _ => v.clone(),
            }
        } else if absolute && k.ends_with("direction") {
            v.split(';')
                .map(|part| {
                    if let Some(i) = COMPASS.iter().position(|c| *c == part) {
                        COMPASS[(i + 8) % 16].to_string()
                    } else if let Some(d) = part.parse::<f64>().ok().filter(|d| d.is_finite()) {
                        let d = if d < 180.0 { d + 180.0 } else { d - 180.0 };
                        format!("{d}")
                    } else {
                        flip(part).map_or_else(|| part.to_string(), str::to_string)
                    }
                })
                .collect::<Vec<_>>()
                .join(";")
        } else {
            flip(v).map_or_else(|| v.clone(), str::to_string)
        };
        out.insert(swap_key(k), v2);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Store {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 1.0), (3, 2.0)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        let mut t = Tags::new();
        t.insert("highway".into(), "residential".into());
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3], tags: t }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn later_load_adds_tags_to_a_bare_node() {
        let mut s = sample();
        let tagged = |k: &str| {
            let mut g = Graph::default();
            let mut t = Tags::new();
            t.insert(k.into(), "yes".into());
            g.put(Entity::Node(Node { id: 2, version: 1, lon: 1.0, lat: 0.0, tags: t }));
            g
        };
        let rev = s.revision;
        assert_eq!(s.merge_loaded(tagged("connector")), 0);
        assert!(s.revision > rev, "the map redraws");
        assert_eq!(s.cur.nodes[&2].tags["connector"], "yes");
        assert_eq!(s.cur.nodes[&2], s.base.nodes[&2], "not an edit");
        assert!(!s.has_changes());
        // A node edited here keeps exactly what it has.
        let mut n = s.cur.nodes[&2].clone();
        n.lon = 1.5;
        s.commit("move", vec![(ERef::node(2), Some(Entity::Node(n.clone())))]);
        s.merge_loaded(tagged("routing_node"));
        assert_eq!(s.cur.nodes[&2], n);
        assert!(!s.base.nodes[&2].tags.contains_key("routing_node"));
    }

    #[test]
    fn jump_to_undoes_and_redoes_to_a_position() {
        let mut s = sample();
        for (i, lon) in [(0, 5.0), (1, 6.0), (2, 7.0)] {
            let mut n = s.cur.nodes[&2].clone();
            n.lon = lon;
            s.commit(format!("step {i}"), vec![(ERef::node(2), Some(Entity::Node(n)))]);
        }
        assert_eq!(s.undo.len(), 3);
        // Back to just after the first step: two undone in one go.
        assert_eq!(s.jump_to(1), 2);
        assert_eq!((s.undo.len(), s.redo.len()), (1, 2));
        assert_eq!(s.cur.nodes[&2].lon, 5.0);
        // Forward again to the end, and past the end stops there.
        assert_eq!(s.jump_to(99), 2);
        assert_eq!((s.undo.len(), s.redo.len()), (3, 0));
        assert_eq!(s.cur.nodes[&2].lon, 7.0);
        // Everything undone.
        assert_eq!(s.jump_to(0), 3);
        assert_eq!(s.cur.nodes[&2].lon, 1.0);
        assert_eq!(s.jump_to(0), 0);
    }

    #[test]
    fn one_node_way_does_not_panic_split() {
        // Rare but real in OSM data: a way with a single node.
        let mut s = sample();
        let mut g = Graph::default();
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![2], tags: Tags::new() }));
        s.merge_loaded(g);
        assert_eq!(s.split_candidates(2, None), vec![10]);
        assert_eq!(s.split_at(2).len(), 1);
    }

    #[test]
    fn one_node_ways_do_not_panic_join() {
        let mut s = sample();
        let mut g = Graph::default();
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![2], tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 12, version: 1, nodes: vec![2], tags: Tags::new() }));
        s.merge_loaded(g);
        assert!(s.join_blocked(&[11, 12]).is_some());
        assert!(s.join(&[11, 12]).is_err());
    }

    #[test]
    fn undo_all_keeps_map_only_when_the_steps_cancel_out() {
        // Draw a road, then delete it: nothing changes either way.
        let mut s = sample();
        let a = s.add_node(5.0, 0.0, Tags::new());
        let b = s.add_node(6.0, 0.0, Tags::new());
        let w = s.start_way(a, b);
        s.delete(ERef::way(w));
        s.delete(ERef::node(a));
        s.delete(ERef::node(b));
        assert!(!s.has_changes());
        assert!(s.undo_all_keeps_map());
        assert!(s.clear_is_history_only());
        // A real change: undoing it changes the map.
        let mut s = sample();
        let mut t = Tags::new();
        t.insert("name".into(), "Mine".into());
        s.set_tags(ERef::node(1), t);
        assert!(!s.undo_all_keeps_map());
        // "Use theirs" after a conflict: nothing to save, but undoing the
        // older step would bring back the pre-conflict tags.
        let mut theirs = s.cur.nodes[&1].clone();
        theirs.version = 2;
        theirs.tags.insert("name".into(), "Theirs".into());
        s.rebase(ERef::node(1), Some(Entity::Node(theirs.clone())), Some(Entity::Node(theirs)), "Use theirs");
        assert!(!s.has_changes());
        assert!(!s.undo_all_keeps_map());
        assert!(!s.clear_is_history_only());
        // Then edit it back to "Mine": undoing would keep the map, but the
        // server has "Theirs", so there is a change to save.
        let mut t = s.cur.nodes[&1].tags.clone();
        t.insert("name".into(), "Mine".into());
        s.set_tags(ERef::node(1), t);
        assert!(s.has_changes());
        assert!(!s.clear_is_history_only());
    }

    #[test]
    fn removing_the_last_member_deletes_the_relation() {
        let mut s = sample();
        let mut t = Tags::new();
        t.insert("type".into(), "route".into());
        let route = Relation { id: 50, version: 1, members: vec![Member { kind: Kind::Way, id: 10, role: String::new() }], tags: t.clone() };
        let outer = Relation { id: 51, version: 1, members: vec![Member { kind: Kind::Relation, id: 50, role: String::new() }], tags: t };
        s.commit("setup", vec![(ERef::relation(50), Some(Entity::Relation(route))), (ERef::relation(51), Some(Entity::Relation(outer)))]);
        s.remove_member(50, 0);
        // The empty route goes, and so does the super-relation it emptied.
        assert!(!s.cur.relations.contains_key(&50));
        assert!(!s.cur.relations.contains_key(&51));
        assert!(s.cur.ways.contains_key(&10));
        // One undo brings both back.
        s.undo();
        assert_eq!(s.cur.relations[&50].members.len(), 1);
        assert!(s.cur.relations.contains_key(&51));
        // Deleting the way empties the route the same way.
        s.delete(ERef::way(10));
        assert!(!s.cur.relations.contains_key(&50));
    }

    #[test]
    fn cascading_removals_build_on_each_other() {
        let rel = |id: Id, members: &[(Kind, Id)]| Relation {
            id,
            version: 1,
            members: members.iter().map(|&(kind, id)| Member { kind, id, role: String::new() }).collect(),
            tags: [("type".to_string(), "route".to_string())].into_iter().collect(),
        };
        // A holds only way 10; B holds A and way 10. Deleting the way empties both.
        let mut s = sample();
        s.commit("setup", vec![
            (ERef::relation(60), Some(Entity::Relation(rel(60, &[(Kind::Way, 10)])))),
            (ERef::relation(61), Some(Entity::Relation(rel(61, &[(Kind::Relation, 60), (Kind::Way, 10)])))),
        ]);
        s.delete(ERef::way(10));
        assert!(!s.cur.relations.contains_key(&60));
        assert!(!s.cur.relations.contains_key(&61), "B lost both its members");
        // A holds way 10; B holds only A; C holds A and B: all three go.
        let mut s = sample();
        s.commit("setup", vec![
            (ERef::relation(70), Some(Entity::Relation(rel(70, &[(Kind::Way, 10)])))),
            (ERef::relation(71), Some(Entity::Relation(rel(71, &[(Kind::Relation, 70)])))),
            (ERef::relation(72), Some(Entity::Relation(rel(72, &[(Kind::Relation, 70), (Kind::Relation, 71)])))),
        ]);
        s.remove_member(70, 0);
        assert!(s.cur.relations.keys().all(|id| ![70, 71, 72].contains(id)), "C emptied by both paths");
    }

    #[test]
    fn undoing_a_drawn_segment_leaves_no_nodes() {
        // Drawing commits each node apart; the app merges a click's steps.
        let mut s = Store::new();
        let a = s.add_node(0.0, 0.0, Tags::new());
        let b = s.add_node(0.001, 0.0, Tags::new());
        let w = s.start_way(a, b);
        s.merge_last_two("Start line");
        s.merge_last_two("Start line");
        let c = s.add_node(0.002, 0.0, Tags::new());
        s.append_to_way(w, c);
        s.merge_last_two("Continue line");
        s.undo();
        assert!(!s.cur.nodes.contains_key(&c), "undo leaves the drawn node");
        s.undo();
        assert!(s.cur.nodes.is_empty() && s.cur.ways.is_empty());
    }

    #[test]
    fn feature_count_counts_roads_not_vertices() {
        let mut s = sample();
        let mut t = Tags::new();
        t.insert("highway".into(), "service".into());
        let mut g = Graph::default();
        g.put(Entity::Node(Node { id: 4, version: 1, lon: 1.0, lat: 1.0, tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![2, 4], tags: t }));
        s.merge_loaded(g);
        // Moving two vertices of one road: one change.
        s.move_node(1, 0.0, 0.1);
        s.move_node(3, 2.0, 0.1);
        assert_eq!(s.diff().len(), 2);
        assert_eq!(s.feature_count(), 1);
        // Moving the junction of two roads: both roads changed.
        s.move_node(2, 1.0, 0.2);
        assert_eq!(s.feature_count(), 2);
        // A new POI is one more.
        let mut poi = Tags::new();
        poi.insert("amenity".into(), "cafe".into());
        s.add_node(5.0, 5.0, poi);
        assert_eq!(s.feature_count(), 3);
        // Deleting a middle vertex changes only its road.
        let mut s = sample();
        s.delete(ERef::node(2));
        assert_eq!(s.feature_count(), 1);
    }

    #[test]
    fn move_undo_redo() {
        let mut s = sample();
        s.move_node(2, 1.5, 0.5);
        assert_eq!(s.diff().len(), 1);
        s.undo();
        assert!(s.diff().is_empty());
        s.redo();
        assert_eq!(s.cur.nodes[&2].lon, 1.5);
    }

    #[test]
    fn delete_middle_node_keeps_way() {
        let mut s = sample();
        s.delete(ERef::node(2));
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 3]);
        let kinds: Vec<_> = s.diff().iter().map(|c| c.kind).collect();
        assert!(kinds.contains(&ChangeKind::Delete) && kinds.contains(&ChangeKind::Modify));
    }

    #[test]
    fn delete_way_removes_orphans() {
        let mut s = sample();
        s.delete(ERef::way(10));
        assert!(s.cur.ways.is_empty() && s.cur.nodes.is_empty());
        assert_eq!(s.diff().len(), 4);
        s.undo();
        assert_eq!(s.cur.len(), 4);
        assert_eq!(s.parent_ways(2), &[10]);
    }

    #[test]
    fn insert_node_creates() {
        let mut s = sample();
        let id = s.insert_node(10, 0, 0.5, 0.0).unwrap();
        assert!(id < 0);
        assert_eq!(s.cur.ways[&10].nodes, vec![1, id, 2, 3]);
        assert_eq!(s.parent_ways(id), &[10]);
    }

    #[test]
    fn merge_keeps_local_edits() {
        let mut s = sample();
        s.move_node(1, 9.0, 9.0);
        let mut g = Graph::default();
        g.put(Entity::Node(Node { id: 1, version: 1, lon: 0.0, lat: 0.0, tags: Tags::new() }));
        s.merge_loaded(g);
        assert_eq!(s.cur.nodes[&1].lon, 9.0);
    }

    #[test]
    fn split_middle() {
        let mut s = sample();
        let new = s.split_at(2);
        assert_eq!(new.len(), 1);
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 2]);
        assert_eq!(s.cur.ways[&new[0]].nodes, vec![2, 3]);
        assert_eq!(s.cur.ways[&new[0]].tags["highway"], "residential");
        let mut p = s.parent_ways(2).to_vec();
        p.sort();
        assert_eq!(p.len(), 2);
        s.undo();
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 2, 3]);
    }

    #[test]
    fn circularize_square() {
        let mut g = Graph::default();
        let d = 0.0002;
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, d, 0.0), (3, d, d), (4, 0.0, d)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 20, version: 1, nodes: vec![1, 2, 3, 4, 1], tags: Tags::new() }));
        // A road joining at node 3 makes it a key node.
        g.put(Entity::Node(Node { id: 9, version: 1, lon: 2.0 * d, lat: 2.0 * d, tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 21, version: 1, nodes: vec![3, 9], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let before3 = s.cur.nodes[&3].clone();
        s.circularize(20, 20.0).unwrap();
        let w = &s.cur.ways[&20];
        assert!(w.is_closed());
        assert_eq!(w.nodes[0], 1);
        assert!(w.nodes.len() > 18, "needs ≥18 nodes for 20° steps, got {}", w.nodes.len() - 1);
        // All nodes equidistant from the centre.
        let pts: Vec<[f64; 2]> = w.nodes[..w.nodes.len() - 1]
            .iter()
            .map(|n| crate::geo::project(s.cur.nodes[n].lon, s.cur.nodes[n].lat))
            .collect();
        let c = [pts.iter().map(|p| p[0]).sum::<f64>() / pts.len() as f64, pts.iter().map(|p| p[1]).sum::<f64>() / pts.len() as f64];
        let rs: Vec<f64> = pts.iter().map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt()).collect();
        let (mn, mx) = rs.iter().fold((f64::MAX, 0.0f64), |a, &r| (a.0.min(r), a.1.max(r)));
        assert!(mx - mn < 0.05, "radius spread {}", mx - mn);
        // Junction node keeps its direction from the centre (moves only radially).
        let a = crate::geo::project(before3.lon, before3.lat);
        let b = crate::geo::project(s.cur.nodes[&3].lon, s.cur.nodes[&3].lat);
        let (aa, ab) = ((a[1] - c[1]).atan2(a[0] - c[0]), (b[1] - c[1]).atan2(b[0] - c[0]));
        assert!((aa - ab).abs() < 0.02);
        s.undo();
        assert_eq!(s.cur.ways[&20].nodes, vec![1, 2, 3, 4, 1]);
    }

    /// An irregular octagon (nodes 1..=8) as open ways, plus a side road at
    /// node 3. `ways` are (id, nodes) pairs.
    fn loop_store(ways: &[(Id, Vec<Id>)]) -> Store {
        let mut g = Graph::default();
        let d = 0.0002;
        for i in 0..8u32 {
            let a = f64::from(i) * std::f64::consts::TAU / 8.0;
            let r = if i % 2 == 0 { d } else { 0.7 * d };
            g.put(Entity::Node(Node { id: i as Id + 1, version: 1, lon: r * a.cos(), lat: r * a.sin(), tags: Tags::new() }));
        }
        g.put(Entity::Node(Node { id: 90, version: 1, lon: 3.0 * d, lat: 3.0 * d, tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 99, version: 1, nodes: vec![3, 90], tags: Tags::new() }));
        for (id, nodes) in ways {
            g.put(Entity::Way(Way { id: *id, version: 1, nodes: nodes.clone(), tags: Tags::new() }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn check_split_loop(mut s: Store, ways: &[(Id, Vec<Id>)]) {
        let ids: Vec<Id> = ways.iter().map(|w| w.0).collect();
        assert!(s.ways_form_loop(&ids));
        // The circle is centred on the mean of the old nodes.
        let old: Vec<[f64; 2]> = (1..=8).map(|n| crate::geo::project(s.cur.nodes[&n].lon, s.cur.nodes[&n].lat)).collect();
        let c = [old.iter().map(|p| p[0]).sum::<f64>() / 8.0, old.iter().map(|p| p[1]).sum::<f64>() / 8.0];
        s.circularize_ways(&ids, 20.0).unwrap();
        let mut ring = Vec::new();
        for (id, old) in ways {
            let w = &s.cur.ways[id];
            assert_eq!((w.nodes[0], w.nodes[w.nodes.len() - 1]), (old[0], old[old.len() - 1]), "ends of way {id}");
            assert!(w.nodes.len() >= old.len());
            ring.extend(w.nodes.iter().copied());
        }
        // Every node of the loop sits on one circle.
        ring.sort();
        ring.dedup();
        assert!(ring.len() > 18);
        let pts: Vec<[f64; 2]> = ring.iter().map(|n| crate::geo::project(s.cur.nodes[n].lon, s.cur.nodes[n].lat)).collect();
        let rs: Vec<f64> = pts.iter().map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt()).collect();
        let (mn, mx) = rs.iter().fold((f64::MAX, 0.0f64), |a, &r| (a.0.min(r), a.1.max(r)));
        assert!(mx - mn < 0.05, "radius spread {}", mx - mn);
        // The ways still join, and the side road still meets node 3.
        assert!(s.ways_form_loop(&ids));
        assert_eq!(s.cur.ways[&99].nodes, vec![3, 90]);
        assert!(s.parent_ways(3).contains(&99));
        s.undo();
        for (id, old) in ways {
            assert_eq!(&s.cur.ways[id].nodes, old);
        }
        assert!(s.undo.is_empty());
    }

    #[test]
    fn circularize_split_loop() {
        // Two ways, the second reversed.
        let two = [(20, vec![1, 2, 3, 4, 5]), (21, vec![1, 8, 7, 6, 5])];
        check_split_loop(loop_store(&two), &two);
        // Four ways at each junction, some reversed and out of order.
        let four = [(30, vec![1, 2, 3]), (31, vec![5, 4, 3]), (32, vec![5, 6, 7]), (33, vec![1, 8, 7])];
        check_split_loop(loop_store(&four), &four);
        let shuffled = [(33, vec![1, 8, 7]), (31, vec![5, 4, 3]), (30, vec![1, 2, 3]), (32, vec![5, 6, 7])];
        check_split_loop(loop_store(&shuffled), &shuffled);
    }

    #[test]
    fn circularize_ways_refuses_bad_selections() {
        let ways = [(20, vec![1, 2, 3, 4, 5]), (21, vec![5, 6, 7]), (22, vec![1, 2, 3, 4, 5, 6, 7, 8, 1])];
        let mut s = loop_store(&ways);
        // Doesn't close.
        assert!(!s.ways_form_loop(&[20, 21]));
        assert!(s.circularize_ways(&[20, 21], 20.0).is_err());
        // A closed way can't join others.
        assert!(s.circularize_ways(&[20, 22], 20.0).is_err());
        assert!(s.circularize_ways(&[22, 22], 20.0).is_err());
        assert!(s.circularize_ways(&[20, 404], 20.0).is_err());
        assert!(s.undo.is_empty());
    }

    #[test]
    fn reverse_disconnect_and_straighten() {
        let mut t = Tags::new();
        t.insert("oneway".into(), "yes".into());
        t.insert("maxspeed:forward".into(), "30".into());
        let r = reverse_tags(&t);
        assert_eq!(r.get("oneway").map(String::as_str), Some("-1"));
        assert_eq!(r.get("maxspeed:backward").map(String::as_str), Some("30"));

        let mut s = Store::new();
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0001), (3, 0.002, 0.0), (4, 0.001, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3], tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![2, 4], tags: Tags::new() }));
        s.merge_loaded(g);
        // Node 2 is shared, so it is moved onto the line, not removed.
        assert!(s.straighten_way(10).is_ok());
        assert_eq!(s.cur.ways[&10].nodes, vec![1, 2, 3]);
        assert!(s.cur.nodes[&2].lat.abs() < 1e-9);
        assert_eq!(s.disconnect_node(2), 1);
        assert!((s.cur.ways[&11].nodes[0] == 2) != (s.cur.ways[&10].nodes[1] == 2), "one way keeps node 2");
        s.undo();
        assert_eq!(s.disconnect_way(11), 1);
        assert_eq!(s.cur.ways[&10].nodes[1], 2);
        s.reverse_way(10);
        assert_eq!(s.cur.ways[&10].nodes, vec![3, 2, 1]);
    }

    #[test]
    fn split_keeps_the_longer_part_and_cuts_rings() {
        let mut s = Store::new();
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.005, 0.0), (4, 0.0, 0.001), (5, 0.001, 0.001), (6, 0.001, 0.002), (7, 0.0, 0.002)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3], tags: Tags::new() }));
        let mut ring = Tags::new();
        ring.insert("junction".into(), "roundabout".into());
        ring.insert("highway".into(), "primary".into());
        g.put(Entity::Way(Way { id: 20, version: 1, nodes: vec![4, 5, 6, 7, 4], tags: ring }));
        s.merge_loaded(g);
        let new = s.split_at(2);
        assert_eq!(new.len(), 1);
        assert_eq!(s.cur.ways[&10].nodes, vec![2, 3], "the original keeps the longer part");
        assert_eq!(s.cur.ways[&new[0]].nodes, vec![1, 2]);
        let new = s.split_at(4);
        assert_eq!(new.len(), 1);
        let (a, b) = (&s.cur.ways[&20].nodes, &s.cur.ways[&new[0]].nodes);
        assert!(!s.cur.ways[&20].is_closed() && a.len() >= 2 && b.len() >= 2);
        assert_eq!(a.len() + b.len(), 6, "the ring's 4 nodes, two of them shared");
    }

    #[test]
    fn split_leaves_a_standalone_area_whole() {
        let mut s = Store::new();
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.001, 0.001), (4, 0.0, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let mut b = Tags::new();
        b.insert("building".into(), "yes".into());
        g.put(Entity::Way(Way { id: 30, version: 1, nodes: vec![1, 2, 3, 4, 1], tags: b }));
        s.merge_loaded(g);
        assert!(s.split_candidates(2, None).is_empty());
        assert!(s.split_at(2).is_empty());
        assert!(s.cur.ways[&30].is_closed());
    }

    #[test]
    fn split_keeps_route_order() {
        // A route over ways 40 (1-2-3, short then long) and 41 (3-9).
        let route = |forward: bool| {
            let mut g = Graph::default();
            for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.009, 0.0), (9, 0.01, 0.0)] {
                g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
            }
            let nodes = if forward { vec![1, 2, 3] } else { vec![3, 2, 1] };
            g.put(Entity::Way(Way { id: 40, version: 1, nodes, tags: Tags::new() }));
            g.put(Entity::Way(Way { id: 41, version: 1, nodes: vec![3, 9], tags: Tags::new() }));
            let mut t = Tags::new();
            t.insert("type".into(), "route".into());
            let m = |id| Member { kind: Kind::Way, id, role: String::new() };
            g.put(Entity::Relation(Relation { id: 50, version: 1, members: vec![m(40), m(41)], tags: t }));
            let mut s = Store::new();
            s.merge_loaded(g);
            s
        };
        for forward in [true, false] {
            let mut s = route(forward);
            let new = s.split_at(2)[0];
            // Way 40 keeps the long part 2-3 (next to 41); the new short part
            // 1-2 must come first in the route.
            let ids: Vec<Id> = s.cur.relations[&50].members.iter().map(|m| m.id).collect();
            assert_eq!(ids, vec![new, 40, 41], "forward={forward}");
        }
    }

    #[test]
    fn disconnect_keeps_turn_restrictions() {
        // Ways 60 (1-2) and 61 (2-3) meet at 2, the via of a restriction;
        // way 62 (2-4) also meets there.
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001), (3, 0.002), (4, 0.003)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        for (id, nodes) in [(60, vec![1, 2]), (61, vec![2, 3]), (62, vec![2, 4])] {
            g.put(Entity::Way(Way { id, version: 1, nodes, tags: Tags::new() }));
        }
        let mut t = Tags::new();
        t.insert("type".into(), "restriction".into());
        let m = |kind, id, role: &str| Member { kind, id, role: role.into() };
        g.put(Entity::Relation(Relation { id: 70, version: 1, members: vec![m(Kind::Way, 60, "from"), m(Kind::Node, 2, "via"), m(Kind::Way, 61, "to")], tags: t }));
        let mut s = Store::new();
        s.merge_loaded(g);
        assert_eq!(s.disconnect_way_breaks(60), Some(70));
        assert_eq!(s.disconnect_way(60), 0, "nothing changed");
        assert_eq!(s.disconnect_node_breaks(2), Some(70));
        assert_eq!(s.disconnect_node(2), 0);
        assert!(s.undo.is_empty());
        // Way 62 isn't in the restriction: 60 and 61 keep the via.
        assert_eq!(s.disconnect_way_breaks(62), None);
        assert_eq!(s.disconnect_way(62), 1);
    }

    #[test]
    fn reverse_flips_route_roles() {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 80, version: 1, nodes: vec![1, 2], tags: Tags::new() }));
        let mut t = Tags::new();
        t.insert("type".into(), "route".into());
        g.put(Entity::Relation(Relation { id: 90, version: 1, members: vec![Member { kind: Kind::Way, id: 80, role: "forward".into() }], tags: t }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.reverse_way(80);
        assert_eq!(s.cur.relations[&90].members[0].role, "backward");
        assert_eq!(s.cur.ways[&80].nodes, vec![2, 1]);
        s.undo();
        assert_eq!(s.cur.relations[&90].members[0].role, "forward", "one undo step");
    }

    #[test]
    fn reverse_keeps_implicit_oneway_and_straighten_needs_all_nodes() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0001), (3, 0.002, 0.0)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let mut t = Tags::new();
        t.insert("highway".into(), "motorway".into());
        g.put(Entity::Way(Way { id: 85, version: 1, nodes: vec![1, 2, 3], tags: t }));
        // Way 86's last node (99) isn't loaded.
        g.put(Entity::Way(Way { id: 86, version: 1, nodes: vec![1, 2, 3, 99], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.reverse_way(85);
        assert_eq!(s.cur.ways[&85].tags.get("oneway").map(String::as_str), Some("-1"));
        assert!(s.straighten_way(86).is_err());
    }

    #[test]
    fn disconnect_keeps_via_way_restrictions() {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001), (3, 0.002), (4, 0.003)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        for (id, nodes) in [(60, vec![1, 2]), (61, vec![2, 3]), (62, vec![3, 4])] {
            g.put(Entity::Way(Way { id, version: 1, nodes, tags: Tags::new() }));
        }
        let mut t = Tags::new();
        t.insert("type".into(), "restriction".into());
        let m = |id, role: &str| Member { kind: Kind::Way, id, role: role.into() };
        g.put(Entity::Relation(Relation { id: 71, version: 1, members: vec![m(60, "from"), m(61, "via"), m(62, "to")], tags: t }));
        let mut s = Store::new();
        s.merge_loaded(g);
        assert_eq!(s.disconnect_way_breaks(60), Some(71));
        assert_eq!(s.disconnect_way(60), 0);
        assert_eq!(s.disconnect_node_breaks(3), Some(71));
    }

    #[test]
    fn disconnect_skips_unloaded_shared_nodes() {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        // Node 99 isn't loaded but both ways use it.
        g.put(Entity::Way(Way { id: 63, version: 1, nodes: vec![1, 2, 99], tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 64, version: 1, nodes: vec![99, 2], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        assert_eq!(s.disconnect_way(63), 0);
        assert!(s.undo.is_empty());
    }

    #[test]
    fn reverse_flips_vehicle_oneways() {
        let mut t = Tags::new();
        t.insert("oneway:bicycle".into(), "yes".into());
        t.insert("oneway:bus".into(), "-1".into());
        t.insert("oneway:conditional".into(), "no @ (Mo-Fr)".into());
        let r = reverse_tags(&t);
        assert_eq!(r["oneway:bicycle"], "-1");
        assert_eq!(r["oneway:bus"], "yes");
        assert_eq!(r["oneway:conditional"], "no @ (Mo-Fr)");
    }

    #[test]
    fn reverse_follows_id_tag_rules() {
        let t = |kv: &[(&str, &str)]| -> Tags { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let r = reverse_tags(&t(&[
            ("sidewalk", "left"),
            ("cycleway:left:lane", "advisory"),
            ("parking:right", "lane"),
            ("incline", "+5%"),
            ("turn:lanes:forward", "left|through"),
            ("name", "Left Lane"),
            ("red_turn:right", "no"),
            ("direction", "NE"),
        ]));
        assert_eq!(r["sidewalk"], "right");
        assert_eq!(r["cycleway:right:lane"], "advisory");
        assert_eq!(r["parking:left"], "lane");
        assert_eq!(r["incline"], "-5%");
        assert_eq!(r["turn:lanes:backward"], "left|through", "turn lanes keep their values");
        assert_eq!(r["name"], "Left Lane");
        assert_eq!(r["red_turn:right"], "no");
        assert_eq!(r["direction"], "NE", "a compass direction on a way's node stays");
        let p = reverse_tags_with(&t(&[("direction", "NE;90"), ("camera:direction", "forward")]), true);
        assert_eq!(p["direction"], "SW;270");
        assert_eq!(p["camera:direction"], "backward");
    }

    #[test]
    fn reverse_flips_node_tags_on_the_way() {
        let mut g = Graph::default();
        let mut stop = Tags::new();
        stop.insert("highway".into(), "stop".into());
        stop.insert("direction".into(), "forward".into());
        for (id, lon, tags) in [(1, 0.0, Tags::new()), (2, 0.001, stop), (3, 0.002, Tags::new())] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags }));
        }
        g.put(Entity::Way(Way { id: 80, version: 1, nodes: vec![1, 2, 3], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let before = s.cur.clone();
        s.reverse_way(80);
        assert_eq!(s.cur.nodes[&2].tags["direction"], "backward");
        assert_eq!(s.cur.ways[&80].nodes, vec![3, 2, 1]);
        assert_eq!(s.undo.len(), 1);
        s.undo();
        assert!(s.cur.nodes == before.nodes && s.cur.ways == before.ways, "undo restores way and node");
        s.redo();
        assert_eq!(s.cur.nodes[&2].tags["direction"], "backward");
    }

    // ---- characterisation: restore_edits / set_tags_many / commit_applied / rebase ----

    fn tg(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn node_at(s: &Store, id: Id) -> Node {
        s.cur.nodes[&id].clone()
    }

    #[test]
    fn set_tags_many_skips_unchanged_and_missing_features() {
        let mut s = sample();
        let way_tags = s.cur.ways[&10].tags.clone();
        let steps = s.undo.len();
        // Same tags on the way, a node that does not exist: nothing to record.
        s.set_tags_many("noop", vec![(ERef::way(10), way_tags), (ERef::node(99), tg(&[("a", "b")]))]);
        assert_eq!(s.undo.len(), steps);
        assert!(!s.has_changes());
        // Only the really changed feature is in the step.
        s.set_tags_many("mix", vec![(ERef::way(10), tg(&[("highway", "residential")])), (ERef::node(1), tg(&[("barrier", "gate")]))]);
        assert_eq!(s.undo.len(), steps + 1);
        let edit = s.undo.last().unwrap();
        assert_eq!(edit.label, "mix");
        assert_eq!(edit.changes.len(), 1);
        assert_eq!(edit.changes[0].0, ERef::node(1));
        assert_eq!(s.cur.nodes[&1].tags, tg(&[("barrier", "gate")]));
    }

    #[test]
    fn set_tags_many_with_empty_list_records_nothing_and_keeps_redo() {
        let mut s = sample();
        s.move_node(1, 5.0, 5.0);
        s.undo();
        s.set_tags_many("none", vec![]);
        assert_eq!(s.redo.len(), 1, "a no-op leaves redo alone");
        s.set_tags_many("tag", vec![(ERef::node(2), tg(&[("a", "b")]))]);
        assert!(s.redo.is_empty(), "a real edit clears redo");
    }

    #[test]
    fn set_tags_many_undo_redo_and_diff() {
        let mut s = sample();
        s.set_tags_many("two", vec![(ERef::node(1), tg(&[("a", "1")])), (ERef::way(10), tg(&[("highway", "service")]))]);
        let kinds: Vec<_> = s.diff().iter().map(|c| (c.kind, c.entity.eref())).collect();
        assert_eq!(kinds, vec![(ChangeKind::Modify, ERef::node(1)), (ChangeKind::Modify, ERef::way(10))]);
        assert_eq!(s.undo(), Some("two".to_string()));
        assert!(!s.has_changes());
        assert_eq!(s.cur.ways[&10].tags["highway"], "residential");
        assert_eq!(s.redo(), Some("two".to_string()));
        assert_eq!(s.cur.ways[&10].tags["highway"], "service");
        assert_eq!(s.diff().len(), 2);
    }

    #[test]
    fn commit_applied_records_a_live_drag_as_one_step() {
        let mut s = sample();
        let before = node_at(&s, 2);
        let mut moved = before.clone();
        moved.lon = 1.5;
        s.set_live(Entity::Node(moved.clone()));
        assert!(s.undo.is_empty(), "set_live records nothing");
        assert!(s.commit_applied("Drag", vec![(ERef::node(2), Some(Entity::Node(before.clone())))]));
        assert_eq!(s.undo.len(), 1);
        assert_eq!(s.undo[0].changes, vec![(ERef::node(2), Some(Entity::Node(before.clone())), Some(Entity::Node(moved.clone())))]);
        s.undo();
        assert_eq!(node_at(&s, 2), before);
        s.redo();
        assert_eq!(node_at(&s, 2), moved);
    }

    #[test]
    fn commit_applied_with_no_net_change_returns_false_and_keeps_redo() {
        let mut s = sample();
        s.move_node(1, 5.0, 5.0);
        s.undo();
        let n = node_at(&s, 1);
        s.set_live(Entity::Node(Node { lon: 3.0, ..n.clone() }));
        s.set_live(Entity::Node(n.clone()));
        assert!(!s.commit_applied("Drag", vec![(ERef::node(1), Some(Entity::Node(n)))]));
        assert!(s.undo.is_empty());
        assert_eq!(s.redo.len(), 1);
    }

    #[test]
    fn commit_applied_success_clears_redo_and_keeps_only_changed_refs() {
        let mut s = sample();
        s.move_node(1, 5.0, 5.0);
        s.undo();
        let (n1, n2) = (node_at(&s, 1), node_at(&s, 2));
        s.set_live(Entity::Node(Node { lat: 0.25, ..n1.clone() }));
        let ok = s.commit_applied("Drag", vec![(ERef::node(1), Some(Entity::Node(n1))), (ERef::node(2), Some(Entity::Node(n2)))]);
        assert!(ok);
        assert!(s.redo.is_empty());
        assert_eq!(s.undo[0].changes.len(), 1);
        assert_eq!(s.undo[0].changes[0].0, ERef::node(1));
    }

    #[test]
    fn commit_applied_can_record_a_created_entity_from_none() {
        let mut s = sample();
        let n = Node { id: -7, version: 0, lon: 4.0, lat: 4.0, tags: Tags::new() };
        s.set_live(Entity::Node(n.clone()));
        assert!(s.commit_applied("Add", vec![(ERef::node(-7), None)]));
        assert_eq!(s.diff().len(), 1);
        assert_eq!(s.diff()[0].kind, ChangeKind::Create);
        s.undo();
        assert!(!s.cur.nodes.contains_key(&-7));
        assert!(!s.has_changes());
    }

    fn edited_store() -> (Store, Vec<Entity>) {
        let mut s = sample();
        let base: Vec<Entity> = [1, 2, 3].iter().map(|i| Entity::Node(node_at(&s, *i))).chain([Entity::Way(s.cur.ways[&10].clone())]).collect();
        s.move_node(1, 7.0, 7.0);
        s.set_tags(ERef::way(10), tg(&[("highway", "service")]));
        s.add_node(9.0, 9.0, tg(&[("amenity", "cafe")]));
        (s, base)
    }

    #[test]
    fn restore_edits_reproduces_state_diff_and_history() {
        let (orig, base) = edited_store();
        let mut s = Store::new();
        s.restore_edits(base, orig.undo.clone(), orig.redo.clone(), orig.next_new_id());
        assert_eq!(s.cur.nodes, orig.cur.nodes);
        assert_eq!(s.cur.ways, orig.cur.ways);
        assert_eq!(s.undo, orig.undo);
        assert_eq!(s.undo.len(), 3);
        assert_eq!(s.next_new_id(), orig.next_new_id());
        let d = |s: &Store| s.diff().iter().map(|c| (c.kind, c.entity.eref())).collect::<Vec<_>>();
        assert_eq!(d(&s), d(&orig));
        assert_eq!(s.base.nodes.len(), 3, "the new node is not in base");
        assert_eq!(s.parent_ways(2), &[10]);
    }

    #[test]
    fn restore_edits_then_undo_everything_returns_to_base() {
        let (orig, base) = edited_store();
        let mut s = Store::new();
        s.restore_edits(base, orig.undo.clone(), vec![], orig.next_new_id());
        assert_eq!(s.jump_to(0), 3);
        assert!(!s.has_changes());
        assert_eq!(s.cur.nodes, s.base.nodes);
        assert_eq!(s.cur.ways, s.base.ways);
        assert_eq!(s.redo.len(), 3);
        assert_eq!(s.jump_to(3), 3);
        assert_eq!(s.cur.nodes[&1].lon, 7.0);
    }

    #[test]
    fn restore_edits_keeps_the_given_redo_stack() {
        let (mut orig, base) = edited_store();
        orig.undo();
        let mut s = Store::new();
        s.restore_edits(base, orig.undo.clone(), orig.redo.clone(), orig.next_new_id());
        assert_eq!(s.undo.len(), 2);
        assert_eq!(s.redo.len(), 1);
        assert_eq!(s.redo(), Some("Add point".to_string()));
        assert_eq!(s.undo.len(), 3);
    }

    #[test]
    fn restore_edits_replaces_a_newer_loaded_copy_with_the_saved_base() {
        let mut s = sample();
        // The server's version of node 1 changed since the edits were saved.
        let mut newer = Graph::default();
        newer.put(Entity::Node(Node { id: 1, version: 5, lon: 0.1, lat: 0.0, tags: Tags::new() }));
        s.merge_loaded(newer);
        assert_eq!(s.cur.nodes[&1].version, 1, "merge_loaded does not replace known nodes");
        let old = Node { id: 1, version: 1, lon: 0.0, lat: 0.0, tags: Tags::new() };
        let mut moved = old.clone();
        moved.lon = 2.0;
        let edit = Edit { label: "Move node".into(), changes: vec![(ERef::node(1), Some(Entity::Node(old.clone())), Some(Entity::Node(moved.clone())))] };
        s.restore_edits(vec![Entity::Node(old.clone())], vec![edit], vec![], -3);
        assert_eq!(s.base.nodes[&1], old);
        assert_eq!(s.cur.nodes[&1], moved);
        assert_eq!(s.diff().len(), 1);
    }

    #[test]
    fn restore_edits_next_id_only_ever_lowers_the_counter() {
        let mut s = Store::new();
        assert_eq!(s.next_new_id(), -1);
        s.restore_edits(vec![], vec![], vec![], -5);
        assert_eq!(s.next_new_id(), -5);
        s.restore_edits(vec![], vec![], vec![], -2);
        assert_eq!(s.next_new_id(), -5, "a higher saved counter does not raise it");
        assert_eq!(s.new_id(), -5);
        assert_eq!(s.new_id(), -6);
    }

    #[test]
    fn restore_edits_bumps_revision() {
        let mut s = Store::new();
        let rev = s.revision;
        s.restore_edits(vec![], vec![], vec![], -1);
        assert!(s.revision > rev);
    }

    fn server_node(id: Id, version: u32, lon: f64) -> Entity {
        Entity::Node(Node { id, version, lon, lat: 0.0, tags: Tags::new() })
    }

    #[test]
    fn rebase_takes_remote_as_base_and_local_as_current() {
        let mut s = sample();
        s.move_node(2, 1.5, 0.0);
        let remote = server_node(2, 4, 1.25);
        let mut local = node_at(&s, 2);
        local.version = 4;
        local.lon = 1.3;
        s.rebase(ERef::node(2), Some(remote.clone()), Some(Entity::Node(local.clone())), "Merge server changes");
        assert_eq!(s.base.nodes[&2], match remote { Entity::Node(n) => n, _ => unreachable!() });
        assert_eq!(s.cur.nodes[&2], local);
        assert_eq!(s.undo.len(), 2);
        assert_eq!(s.undo[1].label, "Merge server changes");
        let d = s.diff();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].kind, ChangeKind::Modify);
    }

    #[test]
    fn rebase_renumbers_earlier_history_to_the_remote_version() {
        let mut s = sample();
        s.move_node(2, 1.5, 0.0);
        s.rebase(ERef::node(2), Some(server_node(2, 6, 1.0)), Some(server_node(2, 6, 1.7)), "Keep my version");
        // Every stored copy of node 2, before and after, now says version 6.
        for edit in &s.undo {
            for (_, b, a) in &edit.changes {
                for e in [b, a].into_iter().flatten() {
                    assert_eq!(e.version(), 6);
                }
            }
        }
        // Other entities are untouched.
        assert_eq!(s.cur.nodes[&1].version, 1);
        // Undoing the rebase leaves the renumbered earlier edit in effect.
        assert_eq!(s.undo.len(), 2);
        s.undo();
        assert_eq!(s.cur.nodes[&2].version, 6);
        assert_eq!(s.cur.nodes[&2].lon, 1.5);
    }

    #[test]
    fn rebase_renumbers_redo_history_too() {
        let mut s = sample();
        s.move_node(2, 1.5, 0.0);
        s.undo();
        s.rebase(ERef::node(2), Some(server_node(2, 3, 1.0)), Some(server_node(2, 3, 1.0)), "x");
        // The rebase's own state is unchanged, so it records no step and redo
        // survives: the pending redo edit carries version 3.
        let versions: Vec<u32> = s.redo.iter().flat_map(|e| e.changes.iter().flat_map(|c| [&c.1, &c.2])).flatten().map(|e| e.version()).collect();
        assert!(versions.iter().all(|v| *v == 3), "{versions:?}");
        assert_eq!(s.redo.len(), 1);
    }

    #[test]
    fn rebase_to_a_server_deletion_removes_the_base_and_can_keep_local() {
        let mut s = sample();
        s.set_tags(ERef::node(3), tg(&[("a", "b")]));
        let keep = node_at(&s, 3);
        s.rebase(ERef::node(3), None, Some(Entity::Node(keep.clone())), "Keep my version");
        assert!(!s.base.nodes.contains_key(&3));
        assert_eq!(s.cur.nodes[&3], keep);
        // Base lacks it, so uploading it is a create.
        let d = s.diff();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].kind, ChangeKind::Create);
        // History versions are left as they were (no remote version).
        assert_eq!(s.undo[0].changes[0].2.as_ref().unwrap().version(), 1);
    }

    #[test]
    fn rebase_taking_the_servers_deletion_deletes_locally() {
        let mut s = sample();
        s.set_tags(ERef::node(3), tg(&[("a", "b")]));
        s.rebase(ERef::node(3), None, None, "Use theirs");
        assert!(!s.cur.nodes.contains_key(&3));
        assert!(!s.base.nodes.contains_key(&3));
        assert!(s.diff().is_empty(), "gone from both sides");
        // The old step still holds the old contents: undoing it brings the node back.
        assert!(!s.undo_all_keeps_map());
        assert!(!s.clear_is_history_only());
    }

    #[test]
    fn rebase_use_theirs_leaves_nothing_to_upload_but_history_remains() {
        let mut s = sample();
        s.move_node(2, 1.5, 0.0);
        let theirs = server_node(2, 2, 1.5);
        s.rebase(ERef::node(2), Some(theirs.clone()), Some(theirs), "Use theirs");
        assert!(!s.has_changes());
        assert_eq!(s.undo.len(), 1, "an identical state adds no step");
        s.undo();
        assert_eq!(s.cur.nodes[&2].lon, 1.0);
        // Quirk: the diff only looks at nodes touched by applied steps, so
        // after undoing the only step the map differs from base yet shows
        // no change to upload.
        assert!(s.cur.nodes[&2] != s.base.nodes[&2]);
        assert!(!s.has_changes());
    }

    #[test]
    fn rebase_of_a_way_keeps_the_parent_index() {
        let mut s = sample();
        let mut w = s.cur.ways[&10].clone();
        w.version = 2;
        w.nodes = vec![1, 3];
        s.rebase(ERef::way(10), Some(Entity::Way(w.clone())), Some(Entity::Way(w)), "Use theirs");
        assert_eq!(s.parent_ways(2), &[] as &[Id]);
        assert_eq!(s.parent_ways(3), &[10]);
    }

    #[test]
    fn undo_and_redo_on_empty_history_do_nothing() {
        let mut s = sample();
        let rev = s.revision;
        assert_eq!(s.undo(), None);
        assert_eq!(s.redo(), None);
        assert_eq!(s.revision, rev);
    }

    #[test]
    fn merge_last_two_joins_steps_and_undoes_together() {
        let mut s = sample();
        s.move_node(1, 5.0, 0.0);
        s.move_node(2, 6.0, 0.0);
        s.merge_last_two("Both");
        assert_eq!(s.undo.len(), 1);
        assert_eq!(s.undo[0].label, "Both");
        assert_eq!(s.undo[0].changes.len(), 2);
        s.undo();
        assert_eq!((s.cur.nodes[&1].lon, s.cur.nodes[&2].lon), (0.0, 1.0));
        // With fewer than two steps it does nothing.
        s.merge_last_two("x");
        assert!(s.undo.is_empty());
    }

    #[test]
    fn commit_dedupes_a_ref_listed_twice_and_drops_net_noops() {
        let mut s = sample();
        let n = node_at(&s, 1);
        let moved = Node { lon: 4.0, ..n.clone() };
        s.commit("twice", vec![(ERef::node(1), Some(Entity::Node(moved))), (ERef::node(1), Some(Entity::Node(n.clone())))]);
        assert!(s.undo.is_empty(), "moved away and back is no edit");
        s.commit("twice", vec![(ERef::node(1), Some(Entity::Node(Node { lon: 4.0, ..n.clone() }))), (ERef::node(1), Some(Entity::Node(Node { lon: 6.0, ..n.clone() })))]);
        assert_eq!(s.undo[0].changes.len(), 1);
        assert_eq!(s.undo[0].changes[0].1, Some(Entity::Node(n)));
        assert_eq!(s.cur.nodes[&1].lon, 6.0);
    }

    #[test]
    fn a_delete_note_stays_through_undo_and_redo_and_clear_drops_it() {
        let mut s = sample();
        let r = ERef::node(1);
        s.delete(r);
        s.delete_notes.insert(r, "closed".into());
        assert_eq!(s.delete_note(r), Some("closed"));
        s.undo();
        s.redo();
        assert!(s.cur.get(r).is_none());
        assert_eq!(s.delete_note(r), Some("closed"));
        assert_eq!(s.delete_note(ERef::node(2)), None);
        s.clear();
        assert_eq!(s.delete_note(r), None);
    }

    #[test]
    fn new_ids_count_down_and_clear_resets_everything() {
        let mut s = sample();
        let a = s.add_node(1.0, 1.0, Tags::new());
        let b = s.add_node(2.0, 2.0, Tags::new());
        assert_eq!((a, b), (-1, -2));
        s.clear();
        assert!(s.cur.nodes.is_empty() && s.base.nodes.is_empty());
        assert!(s.undo.is_empty() && s.redo.is_empty());
        assert_eq!(s.next_new_id(), -1);
        assert_eq!(s.revision, 1);
    }
}
