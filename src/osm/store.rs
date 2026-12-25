//! The edit store: server state (`base`), current state (`cur`), undo/redo,
//! a node → parent-ways index, and the diff to upload.

use super::model::*;
use super::ops::{has_interesting_tags, SUMMABLE_TAGS};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// One undoable step: the before/after state of every entity it touched.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Edit {
    pub label: String,
    pub changes: Vec<(ERef, Option<Entity>, Option<Entity>)>,
    /// The ways this step's joins swallowed, each with the way it became
    /// part of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<(Id, Id)>,
    /// What this step deleted and you then chose "Keep mine" for: it doesn't
    /// return along with something else (see `bring_back`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<ERef>,
    /// This step was in an upload nobody answered, so it may be on the
    /// server already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sent: bool,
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
    /// The relations each member is in, kept like `parents`: a delete asks
    /// for every node it takes, too often to look through every relation.
    member_of: Arc<HashMap<ERef, Vec<Id>>>,
    next_id: Id,
    pub undo: Vec<Edit>,
    pub redo: Vec<Edit>,
    /// Bumped on every change to `cur`, so views know to rebuild.
    pub revision: u64,
    /// The last answer of `square_blocked`, with what it was asked about.
    pub(super) square_seen: std::sync::Mutex<Option<super::ops::SquareAsked>>,
    /// Bumped by edits only (not by data loading in), never back to zero:
    /// what the file of unsaved edits watches.
    pub edits: u64,
    /// A relation member whose node wasn't in its tile may get an id from
    /// the node's own id in the server's data (see
    /// `backend::node_aliases`); this maps those ids to the loaded nodes.
    alias: HashMap<Id, Id>,
    /// A note kept with a deletion (why it was made), by entity. It only
    /// matters while that entity is deleted; deleting again replaces it.
    pub delete_notes: HashMap<ERef, String>,
    /// Nodes the server has deleted, each with the new node that stands in
    /// for it in your ways (see `settle`).
    pub gone: BTreeMap<Id, Node>,
    /// Such nodes that are on the server after all (see `back_on_server`),
    /// with the stand-in each had: it stays where it is in use.
    pub returned: BTreeMap<Id, Node>,
    /// New points of ways that have left the history, for `walk`.
    orphans: HashSet<Id>,
    /// Every loaded node a step has ever deleted: at least what
    /// `deleted_in_history` gives, without reading the history.
    ever_deleted: HashSet<Id>,
}

/// An entity change as `commit` takes it.
type NodeChange = (ERef, Option<Entity>);
/// Where a route can have got to: the nodes it can go on from, and the way
/// it has just run along. None is anywhere: at the start, and after a way
/// that isn't loaded.
type Place<'a> = Option<(Vec<Id>, &'a Way)>;

/// What a route costs: the joints that aren't end to end, of those the whole
/// gaps, which are worse than a road joining part way along, and the
/// neighbours, one a split half, that share no node. The last only settles a
/// tie: a way there and back needs one gap wherever it is put.
type Gaps = (usize, usize, usize);

/// A roundabout, which is entered and left at any of its nodes.
fn is_ring(w: &Way) -> bool {
    w.is_closed() && w.tags.get("junction").is_some_and(|j| j == "roundabout" || j == "circular")
}

/// The turn a restriction names, in `restriction`, a vehicle's key or a timed
/// one (`no_right_turn @ (...)`): the first that names one.
fn restriction_turn(tags: &Tags) -> Option<&str> {
    let turns = ["left_turn", "right_turn", "straight_on", "u_turn", "no_entry", "no_exit"];
    tags.iter()
        .filter(|(k, _)| *k == "restriction" || k.starts_with("restriction:"))
        .flat_map(|(_, v)| v.split(';'))
        .map(|v| v.split('@').next().unwrap_or(v).trim())
        .find(|v| turns.iter().any(|t| v.ends_with(t)))
}

/// How far a turn at `v`, coming from `before` and going on to `after`, bears
/// to the left, in radians.
fn bend(before: (f64, f64), v: (f64, f64), after: (f64, f64)) -> f64 {
    let (a, b) = ((v.0 - before.0, v.1 - before.1), (after.0 - v.0, after.1 - v.1));
    (a.0 * b.1 - a.1 * b.0).atan2(a.0 * b.0 + a.1 * b.1)
}

/// How well a turn of `bend` suits the name `kind`; more is better.
fn suits(kind: &str, bend: f64) -> Option<f64> {
    if kind.ends_with("left_turn") {
        Some(bend)
    } else if kind.ends_with("right_turn") {
        Some(-bend)
    } else if kind.ends_with("straight_on") {
        Some(-bend.abs())
    } else if kind.ends_with("u_turn") {
        Some(bend.abs())
    } else {
        None
    }
}

/// Whether a turn of `bend` is one `kind` names: clearly so (as iD reads
/// angles), or with `loose` roughly so. A turn nearly straight back is a
/// U-turn, not a left or right one.
fn makes(kind: &str, bend: f64, loose: bool) -> bool {
    let at_least = |strict: f64, or: f64| (if loose { or } else { strict }).to_radians();
    match suits(kind, bend) {
        None => false,
        Some(s) if kind.ends_with("straight_on") => -s <= at_least(22.0, 50.0),
        Some(s) if kind.ends_with("u_turn") => s >= at_least(157.0, 130.0),
        Some(s) => s > at_least(22.0, 5.0) && s < at_least(157.0, 175.0),
    }
}

/// The nodes next to `v` along `w` that traffic can drive on to from there
/// (`leaving`), or come from. All of them if its one-way direction allows none.
fn arms(w: &Way, v: Id, leaving: bool) -> Vec<Id> {
    let dir = crate::turns::oneway_dir(&w.tags);
    // Whether that is the node after the via in the way's order.
    let after = leaving == (dir == 1);
    let (mut all, mut driven) = (Vec::new(), Vec::new());
    for p in w.nodes.windows(2) {
        for (at, next, is_after) in [(p[0], p[1], true), (p[1], p[0], false)] {
            if at == v {
                all.push(next);
                if dir == 0 || is_after == after {
                    driven.push(next);
                }
            }
        }
    }
    let mut out = if driven.is_empty() { all } else { driven };
    out.sort_unstable();
    out.dedup();
    out
}

/// Which part of a split "from" or "to" way keeps the role.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    Kept,
    New,
    Both,
}

impl Takes {
    fn new_if(new: bool) -> Self {
        if new { Takes::New } else { Takes::Kept }
    }
}

/// Takes a route one way further, from `place` at `cost`: the places it can
/// then be at, each with its cost. Meeting end to end and joining part way
/// along can both be possible, and either may be cheaper in the end. `parts`
/// holds the halves of the ways just split.
fn route_step<'a>(way: Option<&'a Way>, place: &Place<'a>, cost: Gaps, parts: &[(Id, Id)]) -> Vec<(Gaps, Place<'a>)> {
    let Some(way) = way else { return vec![(cost, None)] };
    let (Some(&first), Some(&last)) = (way.nodes.first(), way.nodes.last()) else { return vec![(cost, None)] };
    let ends = if is_ring(way) { way.nodes.clone() } else { vec![first, last] };
    let Some((at, before)) = place else { return vec![(cost, Some((ends, way)))] };
    let part_way = |w: &Way, n: &Id| !is_ring(w) && w.nodes.len() > 2 && w.nodes[1..w.nodes.len() - 1].contains(n);
    let joins = at.iter().any(|n| part_way(way, n)) || ends.iter().any(|n| part_way(before, n));
    let mut steps = Vec::new();
    let meets = ends.iter().any(|n| at.contains(n));
    // Other neighbours are the same in every order, and needn't be searched.
    let halved = |w: &Way| parts.iter().any(|&(a, b)| w.id == a || w.id == b);
    let apart = !meets && !joins && (halved(way) || halved(before)) && !way.nodes.iter().any(|n| before.nodes.contains(n));
    let cost = (cost.0, cost.1, cost.2 + usize::from(apart));
    if meets {
        let on = if is_ring(way) { ends.clone() } else { [at.contains(&first).then_some(last), at.contains(&last).then_some(first)].into_iter().flatten().collect() };
        steps.push((cost, Some((on, way))));
    }
    if joins || !meets {
        steps.push(((cost.0 + 1, cost.1 + usize::from(!joins), cost.2), Some((ends, way))));
    }
    steps
}

/// Whether traffic can drive from `from` along all of `via`, one after the
/// other in any order and each from end to end, and then onto `to`. A closed
/// via way can be entered and left at any of its nodes. With `ends_only`,
/// `from` and `to` must meet the via ways at an end of theirs.
fn leads(from: &Way, via: &[&Way], to: &Way, ends_only: bool) -> bool {
    // The nodes of `w` that traffic on it can get to (`arrive`), or can
    // drive on from.
    let usable = |w: &Way, arrive: bool| -> Vec<Id> {
        let dir = crate::turns::oneway_dir(&w.tags);
        let n = w.nodes.len();
        (0..n)
            .filter(|&i| w.is_closed() || dir == 0 || if (dir == 1) == arrive { i > 0 } else { i + 1 < n })
            .filter(|&i| w.is_closed() || !ends_only || i == 0 || i + 1 == n)
            .map(|i| w.nodes[i])
            .collect()
    };
    fn go(at: Id, left: &mut Vec<&Way>, goal: &[Id], seen: &mut HashSet<(Id, Vec<Id>)>) -> bool {
        if left.is_empty() {
            return goal.contains(&at);
        }
        // The same place with the same ways left has been tried.
        if !seen.insert((at, left.iter().map(|w| w.id).collect())) {
            return false;
        }
        for i in 0..left.len() {
            let w = left[i];
            let dir = crate::turns::oneway_dir(&w.tags);
            let n = w.nodes.len();
            // Where driving along `w` from here can end up.
            let ends: &[Id] = if w.is_closed() {
                if w.nodes.contains(&at) { &w.nodes } else { &[] }
            } else if w.nodes.first() == Some(&at) && dir >= 0 {
                &w.nodes[n - 1..]
            } else if w.nodes.last() == Some(&at) && dir <= 0 {
                &w.nodes[..1]
            } else {
                &[]
            };
            if ends.is_empty() {
                continue;
            }
            left.remove(i);
            let found = ends.iter().any(|&n| go(n, left, goal, seen));
            left.insert(i, w);
            if found {
                return true;
            }
        }
        false
    }
    let mut left = via.to_vec();
    let mut seen = HashSet::new();
    let goal = usable(to, false);
    usable(from, true).into_iter().any(|n| go(n, &mut left, &goal, &mut seen))
}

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
        Store { cur: self.cur.clone(), parents: self.parents.clone(), member_of: self.member_of.clone(), revision: self.revision, ..Store::new() }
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
        self.member_of.get(&r).cloned().unwrap_or_default()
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

    fn index_members(member_of: &mut Arc<HashMap<ERef, Vec<Id>>>, rel: &Relation, add: bool) {
        let mut seen = HashSet::new();
        let member_of = Arc::make_mut(member_of);
        for m in &rel.members {
            let r = ERef { kind: m.kind, id: m.id };
            if !seen.insert(r) {
                continue;
            }
            let v = member_of.entry(r).or_default();
            if add {
                v.push(rel.id);
            } else if let Some(i) = v.iter().position(|&x| x == rel.id) {
                v.swap_remove(i);
            }
        }
    }

    /// Sets the current state of one entity, keeping the parent indexes right.
    fn set(&mut self, r: ERef, e: Option<Entity>) {
        if r.kind == Kind::Way {
            if let Some(old) = self.cur.ways.get(&r.id).cloned() {
                self.index_way(&old, false);
            }
        }
        if r.kind == Kind::Relation {
            if let Some(old) = self.cur.relations.get(&r.id) {
                Self::index_members(&mut self.member_of, old, false);
            }
            if let Some(Entity::Relation(new)) = &e {
                Self::index_members(&mut self.member_of, new, true);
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
        // What the new ways and relations list.
        let mut listed: HashSet<Id> = HashSet::new();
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
                    let bare = Entity::Node(old.clone());
                    old.tags.extend(missing);
                    let tagged = Entity::Node(old.clone());
                    // Undone edits recorded the node without them too.
                    self.move_states(ERef::node(id), Some(&bare), &tagged);
                    enriched = true;
                }
            }
        }
        for (id, w) in g.ways {
            if let std::collections::hash_map::Entry::Vacant(e) = self.base.ways.entry(id) {
                e.insert(w.clone());
                listed.extend(&w.nodes);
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
                listed.extend(r.members.iter().filter(|m| m.kind == Kind::Node).map(|m| m.id));
                Self::index_members(&mut self.member_of, &r, true);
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
        // A node that arrives is on the server.
        self.back_on_server(incoming);
        // As iD: what now uses a node you deleted keeps it after all. The
        // history is read only for a load that brings such a user.
        if listed.iter().any(|id| self.ever_deleted.contains(id)) && self.deleted_in_history().any(|id| listed.contains(&id)) && self.stand_in() {
            self.edits += 1;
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
        let mut moved = Vec::new();
        for (id, base) in self.base.relations.iter_mut() {
            let Some(cur) = self.cur.relations.get(id) else { continue };
            if *cur != *base {
                continue;
            }
            let mut any = false;
            let old = base.clone();
            for m in &mut base.members {
                if m.kind == Kind::Node && !self.cur.nodes.contains_key(&m.id) {
                    if let Some(&to) = self.alias.get(&m.id) {
                        m.id = to;
                        any = true;
                    }
                }
            }
            if any {
                moved.push((old, base.clone()));
            }
        }
        let changed = !moved.is_empty();
        for (old, new) in moved {
            self.move_states(ERef::relation(new.id), Some(&Entity::Relation(old)), &Entity::Relation(new));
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
            self.note_deleted(&changes);
            self.undo.push(Edit { label: label.into(), changes, joined: Vec::new(), kept: Vec::new(), sent: false });
            self.redo.clear();
            self.edits += 1;
        }
    }

    fn note_deleted(&mut self, changes: &[(ERef, Option<Entity>, Option<Entity>)]) {
        let deleted = changes.iter().filter(|c| c.0.kind == Kind::Node && c.0.id > 0 && c.2.is_none());
        self.ever_deleted.extend(deleted.map(|c| c.0.id));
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
        self.note_deleted(&changes);
        self.undo.push(Edit { label: label.into(), changes, joined: Vec::new(), kept: Vec::new(), sent: false });
        self.redo.clear();
        self.edits += 1;
        true
    }

    /// Would redoing an undone edit change `r`? Data added later (what a
    /// read brought for it) isn't in those recorded changes, so a redo
    /// could leave it hanging.
    pub fn redo_changes(&self, r: ERef) -> bool {
        self.redo.iter().any(|e| e.changes.iter().any(|c| c.0 == r))
    }

    /// Joins the last two edits into one undo step.
    pub fn merge_last_two(&mut self, label: impl Into<String>) {
        if self.undo.len() < 2 {
            return;
        }
        let last = self.undo.pop().unwrap();
        let prev = self.undo.last_mut().unwrap();
        prev.changes.extend(last.changes);
        prev.joined.extend(last.joined);
        prev.kept.extend(last.kept);
        prev.sent |= last.sent;
        prev.label = label.into();
    }

    /// `keep`, then sets the local state to `local`, as one undo step.
    #[cfg(test)]
    pub fn rebase(&mut self, r: ERef, remote: Option<Entity>, local: Option<Entity>, label: &str) {
        self.keep(r, remote);
        self.commit(label, vec![(r, local)]);
    }

    /// Takes the server's newer copy of `r` as the new base (`None` if the
    /// server deleted it) and makes your changes on it, with no step of its
    /// own: what a clean merge and "Keep mine" do. Every recorded state of
    /// `r` was made from the old base, so each is moved onto the server's
    /// copy, yours winning where both changed the same thing, and undo and
    /// redo never drop a change made only there. A way or relation the
    /// server deleted leaves the history, so undo can't bring it back under
    /// its old id; a node it deleted is for `settle`.
    pub fn keep(&mut self, r: ERef, remote: Option<Entity>) {
        // The base changes even when the current state doesn't.
        self.edits += 1;
        match remote {
            Some(e) => {
                let old = self.base.get(r);
                self.base.put(e.clone());
                self.move_states(r, old.as_ref(), &e);
            }
            None if r.kind == Kind::Node => self.server_deleted([r.id]),
            None => {
                self.base.remove(r);
                self.forget(&HashSet::from([r]));
            }
        }
    }

    /// "Keep mine" on your deletion of `r`: the step that made it says so.
    pub fn keep_deletion(&mut self, r: ERef) {
        if let Some(&step) = self.deletions().0.get(&r) {
            self.undo[step].kept.push(r);
        }
    }

    /// The server has yet another version of `r`: you are asked again.
    pub fn ask_again(&mut self, r: ERef) {
        for edit in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            edit.kept.retain(|k| *k != r);
        }
    }

    /// Moves every state of `r` (undo, redo and current) that was made from
    /// `old` onto `new`, without recording a step. Redo goes, as after an
    /// edit, if a state there clashes with `new` in something the current
    /// one doesn't: redoing it would take the other mapper's change out
    /// without asking.
    fn move_states(&mut self, r: ERef, old: Option<&Entity>, new: &Entity) {
        let clashes = |state: &Entity| old.map_or_else(Vec::new, |old| super::merge::onto(old, state, new).1);
        let now = self.cur.get(r).map_or_else(Vec::new, |e| clashes(&e));
        let undone = self.redo.iter().flat_map(|e| &e.changes).filter(|c| c.0 == r).flat_map(|c| [&c.1, &c.2]).flatten();
        if undone.flat_map(&clashes).any(|c| !now.contains(&c)) {
            self.redo.clear();
        }
        let onto = |state: &mut Entity| match old {
            Some(old) => *state = super::merge::onto(old, state, new).0,
            None => super::merge::set_version(state, new.version()),
        };
        for edit in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            for (cr, before, after) in edit.changes.iter_mut() {
                if *cr == r {
                    [before, after].into_iter().flatten().for_each(onto);
                }
            }
        }
        // A deleted one stays deleted.
        match self.cur.get(r) {
            Some(mut e) => {
                onto(&mut e);
                self.set(r, Some(e));
            }
            None => self.revision += 1,
        }
    }

    /// Takes each of `gone` out of the current map and of every undo and
    /// redo step (a step left empty goes).
    fn forget(&mut self, gone: &HashSet<ERef>) {
        let way = |id: &Id| gone.contains(&ERef::way(*id));
        let changes = self.undo.iter().chain(&self.redo).flat_map(|e| &e.changes).filter(|c| gone.contains(&c.0));
        for state in changes.flat_map(|c| [&c.1, &c.2]) {
            if let Some(Entity::Way(w)) = state {
                self.orphans.extend(w.nodes.iter().filter(|n| **n < 0));
            }
        }
        for steps in [&mut self.undo, &mut self.redo] {
            for edit in steps.iter_mut() {
                edit.changes.retain(|c| !gone.contains(&c.0));
                edit.joined.retain(|(a, b)| !way(a) && !way(b));
                edit.kept.retain(|r| !gone.contains(r));
            }
            steps.retain(|e| !e.changes.is_empty());
        }
        for &r in gone {
            self.set(r, None);
        }
    }

    /// Notes nodes the server has deleted, for `settle`, with where you have
    /// each now: a stand-in not yet on the map or in a step goes there.
    pub fn server_deleted(&mut self, ids: impl IntoIterator<Item = Id>) {
        for id in ids {
            if let Some(n) = self.cur.nodes.get(&id).or_else(|| self.base.nodes.get(&id)).cloned() {
                let had = self.gone.get(&id).cloned().or_else(|| self.returned.remove(&id));
                let to = had.map(|n| n.id).unwrap_or_else(|| self.new_id());
                self.gone.insert(id, Node { id: to, version: 0, tags: Tags::new(), ..n });
            }
        }
    }

    /// Puts the history right after the server's copies have changed.
    ///
    /// A way of yours whose loaded copy doesn't list a node the server has
    /// deleted uses its stand-in instead, in every recorded state; one whose
    /// loaded copy lists it still waits for your decision. A node something
    /// on the map lists was never deleted (iD's rule for nodes the server
    /// added to a way; see `walk`). A deleted node is forgotten once no
    /// loaded way lists it and it is decided: it isn't in `open`, the
    /// conflicts still to be decided, and you have no edit on it (undo and
    /// redo can take its conflict off the list; the next save asks again).
    pub fn settle(&mut self, open: &HashSet<ERef>) {
        if self.stand_in() {
            self.edits += 1;
        }
        if self.gone.is_empty() {
            return;
        }
        let listed: HashSet<Id> = self.base.ways.values().flat_map(|w| &w.nodes).filter(|n| self.gone.contains_key(n)).copied().collect();
        let edited = |n: &Id| self.cur.nodes.get(n).is_some_and(|c| self.base.nodes.get(n) != Some(c));
        let done = self.gone.keys().filter(|n| self.base.nodes.contains_key(n) && !listed.contains(n) && !edited(n));
        let done: HashSet<ERef> = done.map(|&n| ERef::node(n)).filter(|r| !open.contains(r)).collect();
        if !done.is_empty() {
            for &r in &done {
                self.base.remove(r);
            }
            self.forget(&done);
            self.edits += 1;
        }
    }

    /// The server has these nodes: no more ways go over to their stand-ins.
    /// A way that has one keeps it, and the same one is used if the node is
    /// deleted again.
    pub fn back_on_server(&mut self, ids: impl IntoIterator<Item = Id>) {
        for id in ids {
            if let Some(to) = self.gone.remove(&id) {
                self.returned.insert(id, to);
            }
        }
    }

    /// The ways on the map that use a stand-in, each with it.
    pub fn stand_in_uses(&self) -> HashSet<(Id, Id)> {
        self.gone.values().flat_map(|to| self.parent_ways(to.id).iter().map(|&w| (w, to.id))).collect()
    }

    /// The loaded nodes some step, undone ones included, deletes.
    fn deleted_in_history(&self) -> impl Iterator<Item = Id> + '_ {
        let changes = self.undo.iter().chain(&self.redo).flat_map(|e| &e.changes);
        let deleted = changes.filter(|c| c.0.kind == Kind::Node && c.1.is_some() && c.2.is_none());
        deleted.map(|c| c.0.id).filter(|id| self.base.nodes.contains_key(id))
    }

    /// Brings the stand-ins (see `settle`) up to date and swaps them in, then
    /// looks after the history. True if the history changed.
    fn stand_in(&mut self) -> bool {
        // Where you have each node now, for a stand-in not yet in use.
        let ids: Vec<Id> = self.gone.keys().copied().collect();
        self.server_deleted(ids);
        let swapped = self.swap_stand_ins();
        self.walk() || swapped
    }

    /// Goes once through the history to look after the nodes it may have
    /// wrong: the stand-ins, and every loaded node some step deletes. At every
    /// position such a node is on the map if something on the map there lists
    /// it, or if the history has it there; for a stand-in, or a new point of a
    /// way that has left the history, the history counts only if what it has
    /// there says something, so an unused bare vertex goes. Each step records
    /// exactly the difference, so a deletion that a way contradicts moves to
    /// where the last use goes. A loaded node is there as loaded from the
    /// step that deleted it on. True if the history changed.
    fn walk(&mut self) -> bool {
        let mut changed = false;

        /// A node looked after, at the position the walk has reached.
        struct Track {
            node: Node,
            /// The history has it there.
            there: bool,
            stand_in: bool,
            /// How many ways and relations list it.
            uses: i64,
        }
        impl Track {
            fn on_map(&self) -> Option<Entity> {
                let kept = self.there && (!self.stand_in || !loose(&self.node));
                (self.uses > 0 || kept).then(|| Entity::Node(self.node.clone()))
            }
        }
        let start = |node: Node, stand_in: bool| Track { node, there: !stand_in, stand_in, uses: 0 };
        // A stand-in already in use is where the map or the history has it.
        let at = |n: &Node| start(self.cur.nodes.get(&n.id).unwrap_or(n).clone(), true);
        let mut nodes: HashMap<Id, Track> = self.gone.values().chain(self.returned.values()).map(|n| (n.id, at(n))).collect();
        let mut recorded_first = HashSet::new();
        let orphans = std::mem::take(&mut self.orphans);
        let deleted: HashSet<Id> = self.deleted_in_history().collect();
        // Which ways and relations a step touches: the others are the same
        // at every position.
        let mut touched = HashSet::new();
        let lists = |e: &Option<Entity>| -> Vec<Id> {
            match e {
                Some(Entity::Way(w)) => w.nodes.clone(),
                Some(Entity::Relation(x)) => x.members.iter().filter(|m| m.kind == Kind::Node).map(|m| m.id).collect(),
                _ => Vec::new(),
            }
        };
        let mut at_start = Vec::new();
        for edit in self.undo.iter().chain(self.redo.iter().rev()) {
            for (r, before, after) in &edit.changes {
                if r.kind != Kind::Node {
                    if touched.insert(*r) {
                        at_start.extend(lists(before));
                    }
                } else if r.id < 0 {
                    let Some(Entity::Node(n)) = before.as_ref().or(after.as_ref()) else { continue };
                    if orphans.contains(&r.id) {
                        nodes.entry(r.id).or_insert_with(|| start(n.clone(), true));
                    }
                    if let Some(t) = nodes.get_mut(&r.id) {
                        if recorded_first.insert(r.id) {
                            t.node = n.clone();
                        }
                    }
                } else if deleted.contains(&r.id) {
                    if let Some(Entity::Node(n)) = before.as_ref().or(after.as_ref()) {
                        nodes.entry(r.id).or_insert_with(|| start(n.clone(), false));
                    }
                }
            }
        }
        if nodes.is_empty() {
            return changed;
        }
        for n in at_start {
            if let Some(t) = nodes.get_mut(&n) {
                t.uses += 1;
            }
        }
        for (&id, t) in &mut nodes {
            let ways = self.parent_ways(id).iter().map(|&w| ERef::way(w));
            let relations = self.parent_relations(ERef::node(id)).into_iter().map(ERef::relation);
            t.uses += ways.chain(relations).filter(|r| !touched.contains(r)).count() as i64;
        }

        let applied = self.undo.len();
        let mut now = Vec::new();
        let steps = self.undo.iter_mut().chain(self.redo.iter_mut().rev());
        // One past the last step too: the position reached may be the end.
        for (i, edit) in steps.map(Some).chain([None]).enumerate() {
            if i == applied {
                now = nodes.iter().map(|(&id, t)| (id, t.on_map())).collect();
            }
            let Some(edit) = edit else { break };
            let mut here = BTreeSet::new();
            for (r, before, after) in &edit.changes {
                if r.kind == Kind::Node {
                    here.extend(Some(r.id).filter(|id| nodes.contains_key(id)));
                } else {
                    here.extend(lists(before).into_iter().chain(lists(after)).filter(|id| nodes.contains_key(id)));
                }
            }
            if here.is_empty() {
                continue;
            }
            let was: Vec<(Id, Option<Entity>)> = here.iter().map(|&id| (id, nodes[&id].on_map())).collect();
            // What the step records for them now, first before and last after.
            let mut recorded: HashMap<Id, (Option<Entity>, Option<Entity>)> = HashMap::new();
            for (r, before, after) in &edit.changes {
                if r.kind != Kind::Node {
                    for (state, by) in [(before, -1), (after, 1)] {
                        for n in lists(state) {
                            if let Some(t) = nodes.get_mut(&n) {
                                t.uses += by;
                            }
                        }
                    }
                } else if let Some(t) = nodes.get_mut(&r.id) {
                    recorded.entry(r.id).or_insert_with(|| (before.clone(), None)).1 = after.clone();
                    t.there = after.is_some();
                    if let Some(Entity::Node(n)) = after {
                        t.node = n.clone();
                    } else if !t.stand_in {
                        // Still on the map, it is there as it is loaded: no
                        // change of yours to a point others use goes up with
                        // your deletion of it.
                        if let Some(n) = self.base.nodes.get(&r.id) {
                            t.node = n.clone();
                        }
                    }
                }
            }
            let mut wrong = HashMap::new();
            for (id, was) in was {
                let is = nodes[&id].on_map();
                let right = match recorded.get(&id) {
                    Some((before, after)) => was != is && *before == was && *after == is,
                    None => was == is,
                };
                if !right {
                    wrong.insert(id, (was, is));
                }
            }
            if !wrong.is_empty() {
                changed = true;
                edit.changes.retain(|c| !(c.0.kind == Kind::Node && wrong.contains_key(&c.0.id)));
                let mut wrong: Vec<_> = wrong.into_iter().filter(|(_, (was, is))| was != is).collect();
                wrong.sort_by_key(|w| w.0);
                edit.changes.extend(wrong.into_iter().map(|(id, (was, is))| (ERef::node(id), was, is)));
            }
        }
        self.undo.retain(|e| !e.changes.is_empty());
        self.redo.retain(|e| !e.changes.is_empty());
        for (id, e) in now {
            if self.cur.get(ERef::node(id)) != e {
                self.set(ERef::node(id), e);
            }
        }
        changed
    }

    /// Puts each stand-in in place of its deleted node in the ways whose
    /// loaded copy doesn't list that node, in every recorded state and now.
    fn swap_stand_ins(&mut self) -> bool {
        if self.gone.is_empty() {
            return false;
        }
        let (base, gone) = (&self.base, &self.gone);
        let swap = |e: &mut Entity| {
            let Entity::Way(w) = e else { return false };
            let loaded = base.ways.get(&w.id);
            let mut any = false;
            for n in &mut w.nodes {
                if let Some(to) = gone.get(n).filter(|_| !loaded.is_some_and(|b| b.nodes.contains(n))) {
                    *n = to.id;
                    any = true;
                }
            }
            any
        };
        let mut changed = false;
        let mut ways = BTreeSet::new();
        for edit in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            for (r, before, after) in &mut edit.changes {
                if r.kind == Kind::Way {
                    ways.insert(*r);
                    [before, after].into_iter().flatten().for_each(|e| changed |= swap(e));
                }
            }
        }
        let mut swapped = Vec::new();
        for r in ways {
            if let Some(mut e) = self.cur.get(r) {
                if swap(&mut e) {
                    swapped.push((r, e));
                }
            }
        }
        for (r, e) in swapped {
            changed = true;
            self.set(r, Some(e));
        }
        changed
    }

    /// "Use theirs": takes the server's copy of `r`, with the nodes it needs,
    /// in one undo step, along with what returns if you had deleted it (see
    /// `bring_back`). The new points only your version of a way had go with
    /// it. `open` holds the server's copies of the other conflicts still to
    /// be decided: what returns is as the server has it now.
    ///
    /// If the server has deleted `r`, nothing else is touched: a way or
    /// relation goes, and a node goes unless a loaded way still lists it, in
    /// which case it stays as loaded, like that way. A way of yours has its
    /// stand-in, where you had the node. Relations that are new, or whose
    /// members you have changed, lose it; one left with no members is
    /// deleted, as anywhere else.
    ///
    /// Returns what else is still to be saved because of this, relations
    /// first; or, with nothing changed, why `r` is a relation that can't be
    /// as the server has it.
    pub fn use_theirs(&mut self, r: ERef, remote: Option<Entity>, label: &str, open: &HashMap<ERef, Option<Entity>>) -> Result<Vec<ERef>, String> {
        // Both of you deleted it: it is as the server has it already.
        if remote.is_none() && !self.cur.contains(r) {
            return Ok(Vec::new());
        }
        let with_r = |e: &&Edit| e.changes.iter().any(|c| c.0 == r);
        let mut others: BTreeSet<ERef> = self.undo.iter().filter(with_r).flat_map(|e| e.changes.iter().map(|c| c.0)).collect();
        // The road a swallowed way now lies on, however many joins later.
        if r.kind == Kind::Way {
            let swallowed = self.deletions().1;
            let onto = std::iter::successors(Some(r.id), |w| swallowed.get(w).copied()).take(swallowed.len() + 1).last();
            others.extend(onto.map(ERef::way));
        }
        let server = |x: ERef| open.get(&x).cloned().unwrap_or_else(|| self.base.get(x));
        let mut also = Vec::new();
        if let Some(Entity::Way(w)) = &remote {
            for id in &w.nodes {
                if !self.cur.nodes.contains_key(id) {
                    if let Some(n) = server(ERef::node(*id)) {
                        also.push((ERef::node(*id), Some(n)));
                    }
                }
            }
        }
        if r.kind == Kind::Way {
            let theirs: &[Id] = match &remote {
                Some(Entity::Way(w)) => &w.nodes,
                _ => &[],
            };
            for &n in self.cur.ways.get(&r.id).map(|w| &w.nodes[..]).unwrap_or_default() {
                let new = !self.base.nodes.contains_key(&n) && !theirs.contains(&n);
                if new && self.parent_ways(n) == [r.id] && self.is_loose(n) && self.parent_relations(ERef::node(n)).is_empty() {
                    also.push((ERef::node(n), None));
                }
            }
        }
        if remote.is_none() {
            // The server refuses a relation that names what it has deleted.
            let from = also.len();
            let mut emptied = HashSet::new();
            for id in self.parent_relations(r) {
                if self.base.relations.get(&id).is_none_or(|b| b.members != self.cur.relations[&id].members) {
                    if let Some(mut rel) = self.pending_relation(id, &also) {
                        rel.members.retain(|m| !(m.kind == r.kind && m.id == r.id));
                        self.put_or_delete_relation(rel, &mut also, &mut emptied);
                    }
                }
            }
            others.extend(also[from..].iter().map(|c| c.0));
        }
        let mut local = remote.clone();
        if remote.is_some() {
            self.bring_back(r, &mut local, &mut also, open)?;
        }
        // What returns with a conflict of its own is settled by returning.
        for (x, e) in &also {
            if let Some(Some(theirs)) = open.get(x).filter(|_| e.is_some() && !self.cur.contains(*x)) {
                self.keep(*x, Some(theirs.clone()));
            }
        }
        if r.kind == Kind::Node && remote.is_none() {
            // Your changes to it go. A loaded way that lists it is out of
            // date, and stays whole.
            also.push((r, self.base.get(r)));
            // The ways you reshaped go over to the stand-in in this step, where
            // you have the node now; one already on the map stays where it is.
            self.server_deleted([r.id]);
            if let Some(to) = self.gone.get(&r.id).cloned() {
                // Only those whose node list you changed: the others take
                // the server's when they are decided.
                let reshaped = |w: &&Way| self.base.ways.get(&w.id).is_none_or(|b| b.nodes != w.nodes);
                let yours: Vec<Way> = self.parent_ways(r.id).iter().map(|w| &self.cur.ways[w]).filter(reshaped).cloned().collect();
                if !yours.is_empty() && !self.cur.nodes.contains_key(&to.id) {
                    also.push((ERef::node(to.id), Some(Entity::Node(to.clone()))));
                }
                for mut w in yours {
                    w.nodes.iter_mut().filter(|n| **n == r.id).for_each(|n| *n = to.id);
                    others.insert(ERef::way(w.id));
                    also.push((ERef::way(w.id), Some(Entity::Way(w))));
                }
            }
            self.edits += 1;
        } else {
            self.keep(r, remote);
            also.push((r, local));
        }
        self.commit(label, also);
        self.settle(&open.keys().copied().collect());
        others.remove(&r);
        let mut left: Vec<ERef> = others.into_iter().filter(|o| self.base.get(*o) != self.cur.get(*o)).collect();
        left.sort_by_key(|o| std::cmp::Reverse(o.kind));
        Ok(left)
    }

    /// For `use_theirs`, where `local` is the server's copy of `r`: what comes
    /// back along with it goes into `also` as it was loaded, or not at all.
    ///
    /// What the step that deleted `r` took comes back downwards (the members
    /// of relations, the nodes of ways) and upwards (the relations that step
    /// deleted, if they had something returning just before it). Those still
    /// on the map then give everything returning its place back. One you
    /// deleted in a step of its own stays out.
    ///
    /// A way that a join swallowed shares the fate of the way it became part
    /// of: while that one is on the map, it doesn't return beside it. Its
    /// places are those it was loaded with, and a way has none it only took
    /// over that way. A relation stays deleted if it lists a swallowed way
    /// that can't return so, or a way on the map that no longer starts and
    /// ends where it did (you split, joined or cut it, so pieces would be
    /// missing), or a member relation that should return and can't. One still
    /// on the map may leave a swallowed way out only if it lists the way that
    /// took it in.
    ///
    /// A relation that came back without one of these, because it was still
    /// deleted then, takes it in again.
    ///
    /// What returns is the server's copy from `open` where it has a conflict
    /// of its own, and nothing returns that the server has deleted. A
    /// deletion you chose "Keep mine" for stays, unless `r` lists it itself.
    fn bring_back(&self, r: ERef, local: &mut Option<Entity>, also: &mut Vec<(ERef, Option<Entity>)>, open: &HashMap<ERef, Option<Entity>>) -> Result<(), String> {
        let unfit_r = || format!("{r} can't be brought back as the server has it, because you also changed or deleted its members. Undo that, or choose Keep mine.");
        let (deleted, swallowed) = self.deletions();
        let step = deleted.get(&r).copied().filter(|_| !self.cur.contains(r));
        // `m` and the ways it became part of by joins, one after another, and
        // the one of those where it is now.
        let became = |m: ERef| {
            let next = |w: &ERef| swallowed.get(&w.id).filter(|_| w.kind == Kind::Way).map(|&to| ERef::way(to));
            std::iter::successors(Some(m), next).take(swallowed.len() + 1)
        };
        let taken_by = |m: ERef| became(m).find(|&w| self.cur.contains(w)).or_else(|| became(m).last()).unwrap_or(m);
        let theirs = match local {
            Some(Entity::Relation(x)) => x.members.clone(),
            _ => Vec::new(),
        };
        let member = |m: &Member| ERef { kind: m.kind, id: m.id };
        let listed = |e: ERef| theirs.iter().any(|m| member(m) == e);
        // As the server has it now: `None` for what it has deleted.
        let server = |x: ERef| open.get(&x).cloned().unwrap_or_else(|| self.base.get(x));
        let deleted_there = |x: ERef| matches!(open.get(&x), Some(None));
        let yours: HashSet<ERef> = self.undo.iter().flat_map(|e| e.kept.iter().copied()).collect();
        let comes = |m: ERef| {
            let end = taken_by(m);
            let server_deleted = m.kind == Kind::Node && self.gone.contains_key(&m.id);
            let kept = (server_deleted || yours.contains(&m) || yours.contains(&end)) && !listed(m);
            !self.cur.contains(m) && self.base.contains(m) && !deleted_there(m) && !kept && !self.cur.contains(end) && step.is_some_and(|s| deleted.get(&end) == Some(&s))
        };
        let part = |m: ERef| !self.cur.contains(m) && self.cur.contains(taken_by(m));
        let list = |x: ERef| match open.get(&x) {
            _ if x == r => &theirs,
            Some(Some(Entity::Relation(rel))) => &rel.members,
            _ => &self.base.relations[&x.id].members,
        };
        let mut back: HashSet<ERef> = also.iter().map(|c| c.0).chain([r]).collect();
        // On the map afterwards, or never loaded (a new one, id below 0, was
        // never just not loaded). The server refuses to delete a member.
        let present = |m: ERef, back: &HashSet<ERef>| back.contains(&m) || self.cur.contains(m) || (m.id > 0 && !self.base.contains(m) && !deleted_there(m));

        // Which of the relations that might return stay deleted.
        let mut might: Vec<ERef> = deleted.keys().copied().filter(|&x| x.kind == Kind::Relation && x != r && comes(x)).collect();
        if r.kind == Kind::Relation && step.is_some() {
            might.push(r);
        }
        let ends = |w: &Way| (!w.is_closed()).then(|| (w.nodes.first().min(w.nodes.last()).copied(), w.nodes.first().max(w.nodes.last()).copied()));
        let cut = |m: ERef| m.kind == Kind::Way && matches!((self.base.ways.get(&m.id), self.cur.ways.get(&m.id)), (Some(a), Some(b)) if ends(a) != ends(b));
        let unfit = closure(&might, |x, unfit| list(x).iter().map(member).any(|m| m != r && (cut(m) || part(m) || unfit.contains(&m))));
        if unfit.contains(&r) {
            return Err(unfit_r());
        }
        // Those, and any that would be left without members.
        let stay = closure(&might, |x, stay| {
            let gone = |m: ERef| !present(m, &back) && (!comes(m) || stay.contains(&m));
            unfit.contains(&x) || (!list(x).is_empty() && list(x).iter().map(member).all(gone))
        });

        // Each relation the step changed, as it was just before.
        let mut before: BTreeMap<Id, &Relation> = BTreeMap::new();
        for c in step.map_or(&[][..], |s| &self.undo[s].changes) {
            if let Some(Entity::Relation(x)) = &c.1 {
                before.entry(x.id).or_insert(x);
            }
        }
        let has = |x: &Relation, e: ERef| x.members.iter().any(|m| member(m) == e);
        // Every join of yours, also of a way deleted or brought back since:
        // a way returns as loaded, without the ground it had taken in.
        let joins: HashMap<Id, Id> = self.undo.iter().flat_map(|e| e.joined.iter().copied()).collect();
        let joined_into = |m: ERef| {
            let next = |w: &ERef| joins.get(&w.id).filter(|_| w.kind == Kind::Way).map(|&to| ERef::way(to));
            std::iter::successors(Some(m), next).take(joins.len() + 1)
        };
        // Whether relation `id` had `e` just before the step.
        let had = |id: Id, e: ERef| {
            let Some(&was) = before.get(&id) else { return false };
            let loaded = self.base.relations.get(&id);
            if loaded.is_some_and(|x| has(x, e)) {
                return became(e).any(|w| has(was, w));
            }
            // Not one it lists only for a way of its own that `e` swallowed.
            let taken_over = |x: &Relation| x.members.iter().any(|m| joined_into(member(m)).skip(1).any(|w| w == e));
            has(was, e) && !loaded.is_some_and(taken_over)
        };

        // Everything that returns, until nothing more does.
        let mut returns: Vec<ERef> = also.iter().map(|c| c.0).chain([r]).collect();
        let mut i = 0;
        while i < returns.len() {
            let e = returns[i];
            i += 1;
            let down: Vec<ERef> = match e.kind {
                Kind::Relation => list(e).iter().map(member).filter(|&m| comes(m) && !stay.contains(&m)).collect(),
                // `r`'s own nodes are the server's, and in `also` already.
                Kind::Way if e != r => {
                    let way = match open.get(&e) {
                        Some(Some(Entity::Way(w))) => w,
                        _ => &self.base.ways[&e.id],
                    };
                    let nodes = way.nodes.iter().map(|&n| ERef::node(n));
                    nodes.filter(|&n| !self.cur.contains(n) && self.base.contains(n) && !deleted_there(n)).collect()
                }
                _ => Vec::new(),
            };
            let up = might.iter().copied().filter(|&x| x != r && !stay.contains(&x) && has(&self.base.relations[&x.id], e) && had(x.id, e));
            for x in down.into_iter().chain(up) {
                if back.insert(x) {
                    returns.push(x);
                }
            }
        }
        for &x in returns.iter().filter(|x| **x != r) {
            let mut was = server(x);
            if let Some(Entity::Relation(rel)) = &mut was {
                rel.members.retain(|m| present(member(m), &back));
            }
            also.push((x, was));
        }

        // A relation brought back while one of these was still deleted went
        // without it, and takes it in again.
        let mut without: HashSet<(Id, ERef)> = HashSet::new();
        for (i, edit) in self.undo.iter().enumerate() {
            for c in &edit.changes {
                let (None, Some(Entity::Relation(x))) = (&c.1, &c.2) else { continue };
                let listed_there = self.base.relations.get(&x.id).map(|b| &b.members[..]).unwrap_or_default();
                let now_back = listed_there.iter().map(member).filter(|e| back.contains(e) && deleted.get(e).is_some_and(|&d| d < i));
                without.extend(now_back.filter(|&e| !has(x, e)).map(|e| (x.id, e)));
            }
        }
        // Those still on the map give what returns its places back.
        let ids: BTreeSet<Id> = before.keys().copied().chain(without.iter().map(|w| w.0)).collect();
        for id in ids {
            let Some(now) = self.cur.relations.get(&id) else { continue };
            let mut rel = now.clone();
            // The server's places first, then any that only you had given.
            for from in self.base.relations.get(&id).into_iter().chain(before.get(&id).copied()) {
                let so_far = rel.clone();
                let is_lost = |m: &Member| back.contains(&member(m)) && (had(id, member(m)) || without.contains(&(id, member(m)))) && !has(&so_far, member(m));
                // Each goes after the one it followed.
                let mut at = 0;
                for m in &from.members {
                    if is_lost(m) {
                        rel.members.insert(at, m.clone());
                        at += 1;
                    } else if let Some(k) = rel.members[at..].iter().position(|o| o == m) {
                        at += k + 1;
                    }
                }
            }
            if rel != *now {
                also.push((ERef::relation(id), Some(Entity::Relation(rel))));
            }
        }
        if let Some(Entity::Relation(rel)) = local {
            rel.members.retain(|m| present(member(m), &back));
            let lacks = theirs.iter().map(member).any(|m| m != r && part(m) && !listed(taken_by(m)));
            if lacks || (rel.members.is_empty() && !theirs.is_empty()) {
                return Err(unfit_r());
            }
        }
        Ok(())
    }

    /// For each feature an applied step deleted, the last such step; and for
    /// each way a join swallowed, the way it became part of.
    fn deletions(&self) -> (HashMap<ERef, usize>, HashMap<Id, Id>) {
        let (mut deleted, mut swallowed) = (HashMap::new(), HashMap::new());
        for (i, step) in self.undo.iter().enumerate() {
            // A step made of several lists a feature more than once.
            let mut states = HashMap::new();
            for (r, before, after) in &step.changes {
                states.entry(*r).or_insert((before, after)).1 = after;
            }
            for (r, state) in states {
                if let (Some(_), None) = state {
                    deleted.insert(r, i);
                    if r.kind == Kind::Way {
                        swallowed.remove(&r.id);
                    }
                }
            }
            swallowed.extend(step.joined.iter().copied());
        }
        (deleted, swallowed)
    }

    /// After a merge with the server's copies: an applied step with nothing it
    /// changed differing from the server's copy is on the server, so no doubt
    /// about it is left. Those in redo may still have to be sent. Something new
    /// (an id below 0) that isn't on the map is in neither copy, and the server
    /// may hold it under another id: a step that changed one keeps its mark.
    pub fn found_on_server(&mut self) {
        for e in &mut self.undo {
            if e.changes.iter().all(|c| c.0.id >= 0 && self.base.get(c.0) == self.cur.get(c.0)) {
                e.sent = false;
            }
        }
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
        self.edits += 1;
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        let edit = self.redo.pop()?;
        for (r, _, after) in edit.changes.iter() {
            self.set(*r, after.clone());
        }
        let label = edit.label.clone();
        self.undo.push(edit);
        self.edits += 1;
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
        // of (that way is counted already), else a lone untagged point. The
        // toolbar asks each frame, so the changed ways' nodes are gathered
        // once rather than searching every way for each node.
        if !loose.is_empty() {
            let was_vertex: HashSet<Id> = diff
                .iter()
                .filter_map(|c| match &c.entity {
                    Entity::Way(w) => self.base.ways.get(&w.id),
                    _ => None,
                })
                .flat_map(|w| w.nodes.iter().copied())
                .collect();
            features.extend(loose.into_iter().filter(|id| !was_vertex.contains(id)).map(ERef::node));
        }
        features.len()
    }

    pub fn has_changes(&self) -> bool {
        !self.diff().is_empty()
    }

    /// Whether undoing every step would leave the map as it is now: true
    /// when the steps cancel out (draw a road, then delete it). Not the same
    /// as "no changes to save": an edit changes the map without it, and a
    /// drag back to the start saves nothing.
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
    /// left to save, and undoing every step leaves the map as it is.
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

    /// Inserts a new node into `way` after position `index`, and into every
    /// other way that has the same edge (iD's actionAddMidpoint), so ways
    /// that share it stay joined.
    pub fn insert_node(&mut self, way: Id, index: usize, lon: f64, lat: f64) -> Option<Id> {
        self.insert_node_where(way, index, lon, lat, &|_| true)
    }

    /// Like [`Self::insert_node`], but of the other ways on the edge only
    /// those `may` accepts get the node (a data source can have ways whose
    /// shape is never changed).
    pub fn insert_node_where(&mut self, way: Id, index: usize, lon: f64, lat: f64, may: &dyn Fn(&Way) -> bool) -> Option<Id> {
        let mut w = self.cur.ways.get(&way).cloned()?;
        // A stale index (the way changed under the pointer) adds nothing.
        if index + 1 > w.nodes.len() {
            return None;
        }
        let edge = w.nodes.get(index + 1).map(|&next| (w.nodes[index], next));
        let id = self.new_id();
        let n = Node { id, version: 0, lon, lat, tags: Tags::new() };
        w.nodes.insert(index + 1, id);
        let mut changes = vec![(ERef::node(id), Some(Entity::Node(n))), (ERef::way(way), Some(Entity::Way(w)))];
        if let Some((a, b)) = edge {
            changes.extend(self.other_ways_on_edge(a, b, id, way, may));
        }
        self.commit("Add node to way", changes);
        Some(id)
    }

    /// Adds the existing node `node` to `way` after position `index`, at
    /// (`lon`, `lat`) (iD's actionAddMidpoint with a node that already
    /// exists), and to the other ways with that edge. Refuses a way that
    /// already has the node or a stale index.
    pub fn add_node_to_way(&mut self, way: Id, index: usize, node: Id, lon: f64, lat: f64) -> bool {
        self.add_node_to_way_where(way, index, node, lon, lat, &|_| true)
    }

    /// Like [`Self::add_node_to_way`], with `may` as in
    /// [`Self::insert_node_where`].
    pub fn add_node_to_way_where(&mut self, way: Id, index: usize, node: Id, lon: f64, lat: f64, may: &dyn Fn(&Way) -> bool) -> bool {
        let Some(mut w) = self.cur.ways.get(&way).cloned() else { return false };
        let Some(mut n) = self.cur.nodes.get(&node).cloned() else { return false };
        if index + 1 > w.nodes.len() || w.nodes.contains(&node) {
            return false;
        }
        let edge = w.nodes.get(index + 1).map(|&next| (w.nodes[index], next));
        w.nodes.insert(index + 1, node);
        (n.lon, n.lat) = (lon, lat);
        let mut changes = vec![(ERef::node(node), Some(Entity::Node(n))), (ERef::way(way), Some(Entity::Way(w)))];
        if let Some((a, b)) = edge {
            changes.extend(self.other_ways_on_edge(a, b, node, way, may));
        }
        self.commit("Add node to way", changes);
        true
    }

    /// The changes that put `node` between `a` and `b` in every way but
    /// `not` that has them next to each other, and `may` accepts.
    fn other_ways_on_edge(&self, a: Id, b: Id, node: Id, not: Id, may: &dyn Fn(&Way) -> bool) -> Vec<(ERef, Option<Entity>)> {
        let mut out = Vec::new();
        for &wid in self.parent_ways(a) {
            let Some(w) = self.cur.ways.get(&wid) else { continue };
            if wid == not || a == b || w.nodes.contains(&node) || !may(w) {
                continue;
            }
            let mut w = w.clone();
            if insert_on_edge(&mut w.nodes, a, b, &[node]) {
                out.push((ERef::way(wid), Some(Entity::Way(w))));
            }
        }
        out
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
            // A way this same change deletes no longer counts as using it.
            let only_this = self.parent_ways(n).iter().all(|&p| p == w.id || gone.contains(&ERef::way(p)));
            if only_this && self.is_loose(n) && !self.used_by_relation(ERef::node(n), gone) {
                gone.insert(ERef::node(n));
                out.push((ERef::node(n), None));
            }
        }
    }

    /// As iD: a node goes with its way unless it says something, or what it
    /// says could be a point of its own.
    fn is_loose(&self, id: Id) -> bool {
        self.cur.nodes.get(&id).is_some_and(loose)
    }

    /// Whether a relation this change doesn't delete has `r` as a member.
    fn used_by_relation(&self, r: ERef, gone: &HashSet<ERef>) -> bool {
        self.parent_relations(r).iter().any(|&p| !gone.contains(&ERef::relation(p)))
    }

    /// Whether every member of relation `id` is loaded.
    pub fn relation_complete(&self, id: Id) -> bool {
        self.cur.relations.get(&id).is_some_and(|r| r.members.iter().all(|m| self.cur.contains(ERef { kind: m.kind, id: m.id })))
    }

    /// Deletes a relation, and with it (iD's actionDeleteRelation) each
    /// member that has no interesting tags and nothing else uses: the
    /// untagged rings of a multipolygon would mean nothing on their own.
    /// Only when it is all loaded: else some rings would go and the rest
    /// stay on the server without their relation.
    fn relation_delete_changes(&self, id: Id, out: &mut Vec<(ERef, Option<Entity>)>, gone: &mut HashSet<ERef>) {
        let rr = ERef::relation(id);
        if !gone.insert(rr) {
            return;
        }
        self.relation_member_removal(rr, out);
        out.push((rr, None));
        if !self.relation_complete(id) {
            return;
        }
        let Some(rel) = self.cur.relations.get(&id) else { return };
        for m in &rel.members {
            let e = ERef { kind: m.kind, id: m.id };
            if gone.contains(&e) || self.used_by_relation(e, gone) {
                continue;
            }
            let Some(tags) = self.cur.get(e).map(|x| x.tags().clone()) else { continue };
            if has_interesting_tags(&tags) {
                continue;
            }
            match e.kind {
                Kind::Way => {
                    if let Some(w) = self.cur.ways.get(&e.id) {
                        self.way_delete_changes(w, out, gone, None);
                    }
                }
                Kind::Node => {
                    if self.parent_ways(e.id).iter().all(|&p| gone.contains(&ERef::way(p))) {
                        gone.insert(e);
                        out.push((e, None));
                    }
                }
                Kind::Relation => self.relation_delete_changes(e.id, out, gone),
            }
        }
    }

    /// Adds to `out` the deletion of relation `id`, after taking it out of the
    /// relations that hold it. Its members stay.
    pub fn drop_relation_changes(&self, id: Id, out: &mut Vec<(ERef, Option<Entity>)>) {
        let r = ERef::relation(id);
        self.relation_member_removal(r, out);
        out.push((r, None));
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
            if let Some(mut rel) = self.pending_relation(rid, out) {
                rel.members.retain(|m| !(m.kind == r.kind && m.id == r.id));
                self.put_or_delete_relation(rel, out, emptied);
            }
        }
    }

    /// Relation `id` as the change in `out` already leaves it: a cascade can
    /// reach the same relation by several paths, and each removal must build
    /// on the last (`commit` keeps the last entry). `None` if it deletes it.
    fn pending_relation(&self, id: Id, out: &[(ERef, Option<Entity>)]) -> Option<Relation> {
        match out.iter().rev().find(|(e, _)| *e == ERef::relation(id)) {
            Some((_, Some(Entity::Relation(rel)))) => Some(rel.clone()),
            Some(_) => None,
            None => self.cur.relations.get(&id).cloned(),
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
            Kind::Relation => self.relation_delete_changes(r.id, &mut out, &mut gone),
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

    /// Like `split_at`, but only the ways in `only` (when given). In a
    /// relation with "from", "via" and "to" members (a turn restriction,
    /// lane connectivity...), a split "from" or "to" way keeps only the part
    /// that touches the "via", as iD does. Anywhere else both parts are
    /// members, side by side, at every place the way was. Summed tags (a step
    /// count) are shared out between the parts by length.
    pub fn split_ways_at(&mut self, node: Id, only: Option<&[Id]>) -> Vec<Id> {
        let mut out = Vec::new();
        let mut created = Vec::new();
        // Each split way's two ids in its own order, and the relations of any.
        let mut parts = Vec::new();
        let mut listed = BTreeSet::new();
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
            let mut second = Way { id: new_id, version: 0, nodes: give, tags: w.tags.clone() };
            let (kept_len, new_len) = (self.path_len(&first.nodes), self.path_len(&second.nodes));
            let share = if kept_len + new_len > 0.0 { kept_len / (kept_len + new_len) } else { 0.5 };
            for k in SUMMABLE_TAGS {
                // Only a positive whole number can be shared out.
                let Some(count) = w.tags.get(k).and_then(|v| v.parse::<u32>().ok()).filter(|&c| c > 0) else { continue };
                let kept = (f64::from(count) * share).round() as u32;
                first.tags.insert(k.into(), kept.to_string());
                second.tags.insert(k.into(), (count - kept).to_string());
            }
            out.push((ERef::way(wid), Some(Entity::Way(first))));
            out.push((ERef::way(new_id), Some(Entity::Way(second))));
            for rid in self.parent_relations(ERef::way(wid)) {
                let mut rel = match out.iter().rev().find(|(r, _)| *r == ERef::relation(rid)) {
                    Some((_, Some(Entity::Relation(r)))) => r.clone(),
                    _ => self.cur.relations[&rid].clone(),
                };
                self.split_member(&mut rel, &w, new_id, kept_second, &out);
                out.push((ERef::relation(rid), Some(Entity::Relation(rel))));
                listed.insert(rid);
            }
            parts.push(if kept_second { (new_id, wid) } else { (wid, new_id) });
            created.push(new_id);
        }
        // Only now that every way is split can the order along a relation be
        // chosen: it may run over more than one of them.
        for rid in listed {
            let Some(Some(Entity::Relation(mut rel))) = out.iter().rev().find(|(r, _)| *r == ERef::relation(rid)).map(|(_, x)| x.clone()) else { continue };
            self.order_parts(&mut rel, &parts, &out);
            out.push((ERef::relation(rid), Some(Entity::Relation(rel))));
        }
        if !out.is_empty() {
            self.commit("Split", out);
        }
        created
    }

    /// Way `id` as the pending changes `out` leave it.
    fn way_in<'a>(&'a self, out: &'a [(ERef, Option<Entity>)], id: Id) -> Option<&'a Way> {
        match out.iter().rev().find(|(r, _)| *r == ERef::way(id)) {
            Some((_, Some(Entity::Way(w)))) => Some(w),
            Some(_) => None,
            None => self.cur.ways.get(&id),
        }
    }

    /// Updates `rel` for the split of way `old` into itself and `new_id`
    /// (both already in `out`). `kept_second`: the original kept the part
    /// further along the way, so the new one comes first.
    fn split_member(&self, rel: &mut Relation, old: &Way, new_id: Id, kept_second: bool, out: &[(ERef, Option<Entity>)]) {
        let wid = old.id;
        let (Some(kept), Some(new)) = (self.way_in(out, wid), self.way_in(out, new_id)) else { return };
        let at: Vec<usize> = (0..rel.members.len()).filter(|&i| rel.members[i].kind == Kind::Way && rel.members[i].id == wid).collect();
        let sign = rel.tags.get("type").is_some_and(|t| t == "destination_sign");
        let is_via = |role: &str| role == "via" || (sign && role == "intersection");
        let has = |f: &dyn Fn(&str) -> bool| rel.members.iter().any(|m| f(&m.role));
        let from_via_to = has(&|r| r == "from") && has(&is_via) && has(&|r| r == "to");

        // From and to: exactly one part stays, the one at the via.
        let mut beside = Vec::new();
        let mut moved = Vec::new();
        let turning = |role: &str| from_via_to && (role == "from" || role == "to");
        let same_road = ["from", "to"].iter().all(|r| at.iter().any(|&i| rel.members[i].role == *r));
        let both_ways = if same_road && from_via_to { self.same_road_from_new(rel, old, kept, new, out) } else { None };
        for &i in &at {
            let role = rel.members[i].role.as_str();
            if turning(role) {
                let from = role == "from";
                let takes = match both_ways {
                    Some((first, second)) => Takes::new_if(if from { first } else { second }),
                    None => {
                        let other = if from { "to" } else { "from" };
                        let others: Vec<&Way> = rel
                            .members
                            .iter()
                            .filter(|m| m.role == other && m.kind == Kind::Way && m.id != wid && m.id != new_id)
                            .filter_map(|m| self.way_in(out, m.id))
                            .collect();
                        self.takes_role(rel, from, old, kept, new, &others, out)
                    }
                };
                match takes {
                    Takes::Kept => {}
                    Takes::New => moved.push(i),
                    Takes::Both => beside.push(i),
                }
            } else {
                beside.push(i);
            }
        }

        for i in moved {
            rel.members[i].id = new_id;
        }
        // Otherwise both parts are members, here in the way's own order:
        // `order_parts` turns them round where the relation runs the other
        // way. From the last, so the earlier places don't move.
        for &i in beside.iter().rev() {
            let role = rel.members[i].role.clone();
            rel.members.insert(if kept_second { i } else { i + 1 }, Member { kind: Kind::Way, id: new_id, role });
        }
    }

    /// Orders the parts of split ways so that the relation has the fewest
    /// gaps along it, which keeps a route in order. `parts` holds the two ids
    /// of each split way in its own order, the order they are listed in.
    fn order_parts(&self, rel: &mut Relation, parts: &[(Id, Id)], out: &[(ERef, Option<Entity>)]) {
        let ways: Vec<(usize, &Member)> = rel.members.iter().enumerate().filter(|(_, m)| m.kind == Kind::Way).collect();
        // Walk the whole list, keeping for each place the route can have got
        // to the cheapest walk there: its cost, the place, and which pairs
        // it runs backwards. On a tie the way's own direction wins.
        let mut walks = vec![((0, 0, 0), None, Vec::new())];
        let mut pairs = Vec::new();
        let mut k = 0;
        while k < ways.len() {
            let (i, m) = ways[k];
            let pair = ways.get(k + 1).filter(|&&(j, n)| j == i + 1 && n.role == m.role && parts.contains(&(m.id, n.id)));
            let orders = match pair {
                Some(&(_, n)) => vec![vec![m.id, n.id], vec![n.id, m.id]],
                None => vec![vec![m.id]],
            };
            k += orders[0].len();
            pairs.extend(pair.map(|_| i));
            let mut next: Vec<(Gaps, Place, Vec<bool>)> = Vec::new();
            for (cost, place, back) in &walks {
                for (turned, order) in orders.iter().enumerate() {
                    let mut back = back.clone();
                    if pair.is_some() {
                        back.push(turned == 1);
                    }
                    let mut reached = vec![(*cost, place.clone())];
                    for &id in order {
                        reached = reached.iter().flat_map(|(cost, at)| route_step(self.way_in(out, id), at, *cost, parts)).collect();
                    }
                    for (cost, place) in reached {
                        match next.iter_mut().find(|n| n.1 == place) {
                            Some(n) if (cost, &back) < (n.0, &n.2) => *n = (cost, place, back.clone()),
                            Some(_) => {}
                            None => next.push((cost, place, back.clone())),
                        }
                    }
                }
            }
            walks = next;
        }
        let backwards = walks.into_iter().map(|(cost, _, back)| (cost, back)).min().map(|w| w.1).unwrap_or_default();
        for (&i, _) in pairs.iter().zip(&backwards).filter(|(_, back)| **back) {
            rel.members.swap(i, i + 1);
        }
    }

    /// For a rule from a road onto itself that the split cuts: whether "from"
    /// and "to" go over to the new part. A U-turn at a node keeps one part
    /// for both, any other turn leads from one onto the other, as does any
    /// rule through via ways that reach both parts.
    fn same_road_from_new(&self, rel: &Relation, old: &Way, kept: &Way, new: &Way, out: &[(ERef, Option<Entity>)]) -> Option<(bool, bool)> {
        let kind = restriction_turn(&rel.tags);
        if kind.is_some_and(|k| k.ends_with("no_entry") || k.ends_with("no_exit")) {
            return None;
        }
        let via_ways: Vec<&Way> = rel.members.iter().filter(|m| m.role == "via" && m.kind == Kind::Way).filter_map(|m| self.way_in(out, m.id)).collect();
        if !via_ways.is_empty() {
            for ends_only in [true, false] {
                let fits = |from: &Way, to: &Way| leads(from, &via_ways, to, ends_only);
                // A part the via ways leave and come back to holds both.
                let (n, k) = (fits(new, new), fits(kept, kept));
                if n != k {
                    return Some((n, n));
                }
                if fits(kept, new) {
                    return Some((false, true));
                }
                if fits(new, kept) {
                    return Some((true, false));
                }
            }
            return None;
        }
        let via = self.via_nodes(rel);
        let &v = via.iter().next().filter(|_| via.len() == 1)?;
        let kind = kind?;
        let next = |w: &Way| if w.nodes.first() == Some(&v) { w.nodes.get(1).copied() } else if w.nodes.last() == Some(&v) { w.nodes.iter().rev().nth(1).copied() } else { None };
        let (n, k) = (next(new)?, next(kept)?);
        if kind.ends_with("u_turn") {
            return Some((true, true));
        }
        let dir = crate::turns::oneway_dir(&old.tags);
        let from_new = if dir != 0 {
            // One-way: the part that arrives is the "from".
            if dir == 1 { new.nodes.last() == Some(&v) } else { new.nodes.first() == Some(&v) }
        } else {
            let at = |id: Id| self.cur.nodes.get(&id).map(|n| xy(n.lon, n.lat));
            let score = |from: Id, to: Id| suits(kind, bend(at(from)?, at(v)?, at(to)?));
            score(n, k) >= score(k, n)
        };
        Some((from_new, !from_new))
    }

    /// Which part of a split way takes its "from" (or "to") member; `others`
    /// are the roads in the other of those two roles.
    fn takes_role(&self, rel: &Relation, from: bool, old: &Way, kept: &Way, new: &Way, others: &[&Way], out: &[(ERef, Option<Entity>)]) -> Takes {
        let via = self.via_nodes(rel);
        let kind = restriction_turn(&rel.tags);
        // no_entry may have several "from" roads and no_exit several "to":
        // every part that is at the via stays.
        let every = kind == Some(if from { "no_entry" } else { "no_exit" });
        let pick = |n: bool, k: bool| if every && n && k { Takes::Both } else { Takes::new_if(n) };
        // Through via ways: the rule is on the part they lead from (or to),
        // if that is only one of the two. Asked first of roads that end at
        // the via ways, as a restriction's should; if neither part does, of
        // roads that reach them part way along.
        let via_ways: Vec<&Way> = rel.members.iter().filter(|m| m.role == "via" && m.kind == Kind::Way).filter_map(|m| self.way_in(out, m.id)).collect();
        if !via_ways.is_empty() {
            for ends_only in [true, false] {
                let fits = |part: &Way| others.iter().any(|&o| if from { leads(part, &via_ways, o, ends_only) } else { leads(o, &via_ways, part, ends_only) });
                let (n, k) = (fits(new), fits(kept));
                if n != k || (every && n) {
                    return pick(n, k);
                }
                if n {
                    break;
                }
            }
        }
        let at_end = |w: &Way| [w.nodes.first(), w.nodes.last()].into_iter().flatten().any(|n| via.contains(n));
        let (mut n, mut k) = (at_end(new), at_end(kept));
        // A closed or through road may have the via part way along.
        if !n && !k {
            let has = |w: &Way| w.nodes.iter().any(|x| via.contains(x));
            (n, k) = (has(new), has(kept));
        }
        if n != k || !n || every {
            return pick(n, k);
        }
        // Both parts are at the via. Take the one that keeps the meaning,
        // else the new one, as iD does.
        let Some(&v) = via.iter().next().filter(|_| via.len() == 1) else { return Takes::New };
        // One-way: traffic arrives along the "from" part and leaves along the "to" part.
        let dir = crate::turns::oneway_dir(&old.tags);
        if dir != 0 {
            let fits = |w: &Way| if from == (dir == 1) { w.nodes.last() == Some(&v) } else { w.nodes.first() == Some(&v) };
            if fits(new) != fits(kept) {
                return Takes::new_if(fits(new));
            }
        }
        // Both ways: the part the turn's name points to.
        let beyond = |w: &Way| match w.nodes.as_slice() {
            [first, second, ..] if *first == v => Some(*second),
            [.., before, last] if *last == v => Some(*before),
            _ => None,
        };
        let Some(kind) = kind else { return Takes::New };
        // The arms of the other road that the turn can lead to (or from).
        let mut other: Vec<Id> = others.iter().flat_map(|w| arms(w, v, from)).collect();
        // A "from" road not split yet, with two arms: judge "to" by the arm
        // its "from" will be on, so the order of the splits doesn't matter.
        if let (false, [road], true) = (from, others, other.len() > 1) {
            if let Some((a, b)) = self.split_parts(road, v) {
                let (keep, give) = if self.path_len(&b) > self.path_len(&a) { (b, a) } else { (a, b) };
                let part = |nodes: Vec<Id>| Way { nodes, ..(*road).clone() };
                let (keep, give) = (part(keep), part(give));
                let chosen = if self.takes_role(rel, true, road, &keep, &give, &[old], out) == Takes::Kept { &keep } else { &give };
                if let Some(arm) = beyond(chosen) {
                    other = vec![arm];
                }
            }
        }
        let at = |id: Id| self.cur.nodes.get(&id).map(|n| xy(n.lon, n.lat));
        let bend_with = |w: &Way, other: Id| {
            let (mine, v, other) = (at(beyond(w)?)?, at(v)?, at(other)?);
            let (before, after) = if from { (mine, other) } else { (other, mine) };
            Some(bend(before, v, after))
        };
        // The part that makes the named turn with one of those arms; of two
        // that do, or two that don't, the one that comes nearer (else the new
        // one). The same measure for one arm as for two, so it doesn't matter
        // which road is split first.
        let rank = |w: &Way| {
            other
                .iter()
                .filter_map(|&o| {
                    let b = bend_with(w, o)?;
                    Some((makes(kind, b, false), makes(kind, b, true), suits(kind, b)?))
                })
                .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        };
        match (rank(new), rank(kept)) {
            (Some(n), Some(k)) => Takes::new_if(n >= k),
            _ => Takes::New,
        }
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

    /// Nodes of a relation's "via" members (a node, or a way's ends); a
    /// destination sign's "intersection" counts as one.
    fn via_nodes(&self, rel: &Relation) -> HashSet<Id> {
        let mut out = HashSet::new();
        let sign = rel.tags.get("type").is_some_and(|t| t == "destination_sign");
        for m in rel.members.iter().filter(|m| m.role == "via" || (sign && m.role == "intersection")) {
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
        self.circularize_one(wid, max_step_deg, &|_| true)
    }

    fn circularize_one(&mut self, wid: Id, max_step_deg: f64, may: &dyn Fn(&Way) -> bool) -> Result<(), String> {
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
        changes.extend(self.nodes_for_other_ways(&ring, &new_ring, &[wid], may));
        self.commit("Circularize", changes);
        Ok(())
    }

    /// Circularize for the selected ways: one closed way, or several open
    /// ways that join end to end into one closed loop (a roundabout split
    /// at its junctions). Each way keeps its direction and end nodes.
    pub fn circularize_ways(&mut self, wids: &[Id], max_step_deg: f64) -> Result<(), String> {
        self.circularize_ways_where(wids, max_step_deg, &|_| true)
    }

    /// Like [`Self::circularize_ways`], with `may` as in
    /// [`Self::insert_node_where`].
    pub fn circularize_ways_where(&mut self, wids: &[Id], max_step_deg: f64, may: &dyn Fn(&Way) -> bool) -> Result<(), String> {
        if let [wid] = wids {
            return self.circularize_one(*wid, max_step_deg, may);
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
        changes.extend(self.nodes_for_other_ways(&ring, &new_ring, wids, may));
        self.commit("Circularize", changes);
        Ok(())
    }

    /// Circularize adds nodes between two neighbours of the loop; the other
    /// ways with that edge get them too (as in iD), so they stay joined.
    fn nodes_for_other_ways(&self, ring: &[Id], new_ring: &[Id], round: &[Id], may: &dyn Fn(&Way) -> bool) -> Vec<(ERef, Option<Entity>)> {
        let mut others: BTreeMap<Id, Way> = BTreeMap::new();
        for (i, &a) in ring.iter().enumerate() {
            let b = ring[(i + 1) % ring.len()];
            let Some(at) = new_ring.iter().position(|&n| n == a) else { continue };
            let added: Vec<Id> =
                (1..new_ring.len()).map(|k| new_ring[(at + k) % new_ring.len()]).take_while(|n| !ring.contains(n)).collect();
            if added.is_empty() {
                continue;
            }
            for &wid in self.parent_ways(a) {
                let Some(w) = others.get(&wid).or_else(|| self.cur.ways.get(&wid)) else { continue };
                if round.contains(&wid) || !may(w) {
                    continue;
                }
                let mut w = w.clone();
                if insert_on_edge(&mut w.nodes, a, b, &added) {
                    others.insert(wid, w);
                }
            }
        }
        others.into_iter().map(|(id, w)| (ERef::way(id), Some(Entity::Way(w)))).collect()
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
        // How far round each key is from the next.
        let spans: Vec<f64> = (0..keys.len())
            .map(|ki| {
                let mut span = if keys.len() == 1 { tau } else { (ang(pts[keys[(ki + 1) % keys.len()]]) - ang(pts[keys[ki]])) * dir };
                while span <= 0.0 {
                    span += tau;
                }
                span
            })
            .collect();
        // Keys that lie behind each other (in a dent) would send the ring
        // round the circle twice. (The sum is a whole number of turns.)
        if spans.iter().sum::<f64>() > 1.5 * tau {
            return Err("This can't be made circular because its shared points fold back".into());
        }
        for (ki, &start) in keys.iter().enumerate() {
            let end = keys[(ki + 1) % keys.len()];
            let a0 = ang(pts[start]);
            let span = spans[ki];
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

    /// The relation a Disconnect would break: a turn restriction whose via
    /// node is cut off from one of its member `ways`, or any relation (but a
    /// few kinds that are only lists) with a node joining two of its member
    /// ways that the cut would part (iD disables Disconnect then).
    pub fn disconnect_breaks(&self, nodes: &[Id], ways: &[Id]) -> Option<Id> {
        let restriction = |rel: &Relation| {
            let t = rel.tags.get("type").map(String::as_str).unwrap_or("");
            t == "restriction" || t.starts_with("restriction:")
        };
        // Only a relation with one of the ways in it can be broken.
        let theirs = ways.iter().flat_map(|&w| self.parent_relations(ERef::way(w)));
        let broken = theirs.filter_map(|r| self.cur.relations.get(&r)).filter(|rel| {
            // These only list what belongs together; nothing has to touch.
            if rel.tags.get("type").is_some_and(|t| matches!(t.as_str(), "associatedStreet" | "enforcement" | "site")) {
                return false;
            }
            let member = |w: Id| rel.members.iter().any(|m| m.kind == Kind::Way && m.id == w);
            let via_hit = restriction(rel) && rel.members.iter().any(|m| m.role == "via" && m.kind == Kind::Node && nodes.contains(&m.id));
            // Two member ways join at a shared node (a route's pieces, a
            // ring's arcs, from and via): cutting one of them off it
            // breaks the chain.
            let junction_hit = nodes.iter().any(|n| {
                let parents = self.parent_ways(*n);
                parents.iter().any(|&a| ways.contains(&a) && member(a) && parents.iter().any(|&b| b != a && member(b)))
            });
            via_hit || junction_hit
        });
        // A turn restriction is named first: it has its own message.
        broken.min_by_key(|rel| (!restriction(rel), rel.id)).map(|rel| rel.id)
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

    /// The relation Disconnect at this vertex would break, if any.
    pub fn disconnect_node_breaks(&self, node: Id) -> Option<Id> {
        // The first parent way keeps the node; the others leave it.
        self.disconnect_breaks(&[node], &self.disconnect_node_scope(node))
    }

    /// The relation Disconnect of this way would break, if any.
    pub fn disconnect_way_breaks(&self, wid: Id) -> Option<Id> {
        // Only `wid` leaves its shared nodes; the other ways keep them.
        self.disconnect_breaks(&self.disconnect_way_scope(wid), &[wid])
    }

    /// Splits node `node` so each parent way but the first gets its own copy
    /// (iD's Disconnect at a vertex). Returns how many ways were let go.
    /// Does nothing when that would break a relation.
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
            // As iD: a gate or a crossing at the junction is on both.
            changes.push((ERef::node(id), Some(Entity::Node(Node { id, version: 0, lon: n.lon, lat: n.lat, tags: n.tags.clone() }))));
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
    /// Does nothing when that would break a relation.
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
            // As iD: a gate or a crossing at the junction is on both.
            changes.push((ERef::node(id), Some(Entity::Node(Node { id, version: 0, lon: n.lon, lat: n.lat, tags: n.tags.clone() }))));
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
        if self.meets_itself(wid) {
            return None;
        }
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

    /// Whether a way comes back to a node it has already been through.
    pub fn meets_itself(&self, wid: Id) -> bool {
        let Some(w) = self.cur.ways.get(&wid) else { return false };
        let mut nodes = w.nodes.clone();
        nodes.dedup();
        let mut seen = HashSet::new();
        !nodes.iter().all(|n| seen.insert(*n))
    }

    /// Straightens an open way between its ends (iD's Straighten): plain
    /// nodes used only by this way go, the rest move onto the line.
    pub fn straighten_way(&mut self, wid: Id) -> Result<(), String> {
        let Some(mut w) = self.cur.ways.get(&wid).cloned() else { return Err("Nothing to straighten".into()) };
        if w.nodes.iter().any(|n| !self.cur.nodes.contains_key(n)) {
            return Err("This can't be straightened because not all of it has loaded".into());
        }
        // A loop or a spur would be folded onto the line, leaving the same
        // node twice in a row.
        if !w.is_closed() && self.meets_itself(wid) {
            return Err("This can't be straightened because it meets itself".into());
        }
        w.nodes.dedup();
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
        // Carried on: caches compare revisions to see whether they are
        // current, so one must never repeat.
        let (revision, edits) = (self.revision + 1, self.edits + 1);
        *self = Store::new();
        self.revision = revision;
        self.edits = edits;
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
        for edit in undo.iter().chain(&redo) {
            self.note_deleted(&edit.changes);
        }
        for edit in undo {
            for (r, _, after) in &edit.changes {
                self.set(*r, after.clone());
            }
            self.undo.push(edit);
        }
        self.redo = redo;
        self.next_id = self.next_id.min(next_id);
        // The map may have loaded first. Nothing is swapped: the file is as
        // the session had it.
        self.walk();
        self.revision += 1;
        self.edits += 1;
    }
}

/// See `Store::is_loose`.
fn loose(n: &Node) -> bool {
    !has_interesting_tags(&n.tags) || crate::presets::shared().vertex_only(&n.tags)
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

fn flip_oneway(v: &str) -> Option<&'static str> {
    match v {
        "yes" | "1" | "true" => Some("-1"),
        "-1" => Some("yes"),
        _ => None,
    }
}

/// `yes @ (Mo-Fr); no @ (Su)`: the value before each ` @` turns, the
/// conditions stay as they are.
fn flip_conditional_oneway(v: &str) -> String {
    // Split at the `;`s between rules, not those inside a condition.
    let mut depth = 0i32;
    v.split_inclusive(|c| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        c == ';' && depth <= 0
    })
    .map(|rule| {
        let Some(at) = rule.find('@') else { return rule.to_string() };
        let head = &rule[..at];
        let value = head.trim();
        match flip_oneway(value) {
            Some(to) => format!("{}{}", head.replacen(value, to, 1), &rule[at..]),
            None => rule.to_string(),
        }
    })
    .collect()
}

/// Puts `new` between the first `a` and `b` found next to each other, turned
/// round if the way runs from `b` to `a`.
fn insert_on_edge(nodes: &mut Vec<Id>, a: Id, b: Id, new: &[Id]) -> bool {
    let Some(i) = nodes.windows(2).position(|p| (p[0] == a && p[1] == b) || (p[0] == b && p[1] == a)) else { return false };
    let mut new = new.to_vec();
    if nodes[i] != a {
        new.reverse();
    }
    nodes.splice(i + 1..i + 1, new);
    true
}

/// iD's reverse tag flips for a way (or a node on a reversed way): key
/// parts and values that depend on the way's direction.
pub fn reverse_tags(tags: &Tags) -> Tags {
    reverse_tags_with(tags, false)
}

/// iD's actionReverse tag rules. `absolute` is for a node reversed on its
/// own: then a compass or degree `direction` turns round too.
///
/// Unlike iD, one-way keys (`oneway`, `oneway:*`, `cycleway:left:oneway`)
/// flip as well (yes ↔ -1), so reversing a way keeps its traffic direction.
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
            || k == "railway:turnout_side"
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
        } else if k.split(':').any(|part| part == "oneway") {
            if k.ends_with(":conditional") {
                flip_conditional_oneway(v)
            } else {
                flip_oneway(v).map_or_else(|| v.clone(), str::to_string)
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

/// The ones of `of` that `joins` accepts, given those accepted before them,
/// until it takes no more.
fn closure(of: &[ERef], joins: impl Fn(ERef, &HashSet<ERef>) -> bool) -> HashSet<ERef> {
    let mut set = HashSet::new();
    loop {
        let more: Vec<ERef> = of.iter().copied().filter(|x| !set.contains(x) && joins(*x, &set)).collect();
        if more.is_empty() {
            return set;
        }
        set.extend(more);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redo_changes_says_what_an_undone_edit_would_touch() {
        let mut s = Store::new();
        let (a, b) = (s.add_node(0.0, 0.0, Tags::new()), s.add_node(0.0, 1.0, Tags::new()));
        s.delete(ERef::node(a));
        assert!(!s.redo_changes(ERef::node(a)), "nothing is undone yet");
        s.undo();
        assert!(s.redo_changes(ERef::node(a)));
        assert!(!s.redo_changes(ERef::node(b)));
        s.redo();
        assert!(!s.redo_changes(ERef::node(a)), "redone");
    }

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
        // "Use theirs" after a conflict: nothing to save, and undoing every
        // step ends at the server's version too.
        let mut theirs = s.cur.nodes[&1].clone();
        theirs.version = 2;
        theirs.tags.insert("name".into(), "Theirs".into());
        s.rebase(ERef::node(1), Some(Entity::Node(theirs.clone())), Some(Entity::Node(theirs)), "Use theirs");
        assert!(!s.has_changes());
        assert!(s.undo_all_keeps_map());
        assert!(s.clear_is_history_only());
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
        let edit = Edit { label: "Move node".into(), changes: vec![(ERef::node(1), Some(Entity::Node(old.clone())), Some(Entity::Node(moved.clone())))], joined: Vec::new(), kept: Vec::new(), sent: false };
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
    fn rebase_taking_the_servers_deletion_deletes_locally() {
        let mut s = sample();
        s.set_tags(ERef::node(3), tg(&[("a", "b")]));
        s.keep(ERef::node(3), None);
        s.settle(&HashSet::new());
        assert!(s.base.nodes.contains_key(&3), "while a loaded way lists it");
        let way = s.base.ways[&10].clone();
        s.keep(ERef::way(10), Some(Entity::Way(Way { version: 2, nodes: vec![1, 2], ..way })));
        s.settle(&HashSet::new());
        assert!(s.cur.nodes.contains_key(&3), "your edit on it isn't decided");
        s.undo();
        s.settle(&HashSet::new());
        assert!(!s.cur.nodes.contains_key(&3));
        assert!(!s.base.nodes.contains_key(&3));
        assert!(s.diff().is_empty(), "gone from both sides");
        // The node has left the history: undo can't bring it back.
        assert!(s.undo.is_empty());
        assert!(s.clear_is_history_only());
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
        // The step's "before" is the server's copy now, not the old one.
        assert_eq!(s.cur.nodes[&2], s.base.nodes[&2]);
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
        let rev = s.revision;
        s.clear();
        assert!(s.cur.nodes.is_empty() && s.base.nodes.is_empty());
        assert!(s.undo.is_empty() && s.redo.is_empty());
        assert_eq!(s.next_new_id(), -1);
        assert!(s.revision > rev, "a revision never repeats");
    }
}

#[cfg(test)]
mod merge_history_tests {
    use super::*;
    use crate::osm::merge::{merge, onto, Merge};

    fn tg(t: &[(&str, &str)]) -> Tags {
        t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn node(id: Id, version: u32, lon: f64) -> Entity {
        Entity::Node(Node { id, version, lon, lat: 0.0, tags: Tags::new() })
    }

    fn way(id: Id, version: u32, nodes: &[Id], t: &[(&str, &str)]) -> Entity {
        Entity::Way(Way { id, version, nodes: nodes.to_vec(), tags: tg(t) })
    }

    fn member(kind: Kind, id: Id) -> Member {
        Member { kind, id, role: String::new() }
    }

    /// Nodes 1 to 4, ways 10 (1 2 3) and 11 (3 4), route 100 (10, 11).
    fn graph() -> Graph {
        let mut g = Graph::default();
        for i in 1..=4 {
            g.put(node(i, 1, i as f64 * 0.001));
        }
        g.put(way(10, 4, &[1, 2, 3], &[("highway", "primary"), ("name", "Old")]));
        g.put(way(11, 1, &[3, 4], &[("highway", "primary")]));
        g.put(Entity::Relation(Relation { id: 100, version: 7, members: vec![member(Kind::Way, 10), member(Kind::Way, 11)], tags: tg(&[("type", "route")]) }));
        g
    }

    fn loaded() -> Store {
        let mut s = Store::new();
        s.merge_loaded(graph());
        s
    }

    fn server_way() -> Entity {
        way(10, 5, &[1, 2, 3], &[("highway", "primary"), ("name", "Old"), ("surface", "asphalt")])
    }

    #[test]
    fn undo_after_a_merge_keeps_the_servers_change() {
        let mut s = loaded();
        let w = ERef::way(10);
        s.set_tags(w, tg(&[("highway", "primary"), ("name", "New")]));
        let Merge::Clean(local) = merge(&s.base.get(w).unwrap(), s.cur.get(w).as_ref(), Some(&server_way())) else { panic!() };
        s.rebase(w, Some(server_way()), local, "Merge server changes");
        assert_eq!(s.undo.len(), 1, "a clean merge needs no step of its own");
        s.undo();
        assert_eq!(s.cur.get(w), Some(server_way()));
        assert!(s.diff().is_empty());
        let mut t = s.cur.ways[&10].tags.clone();
        t.insert("lit".into(), "yes".into());
        s.set_tags(w, t);
        assert_eq!(s.diff()[0].entity.tags()["surface"], "asphalt");
    }

    #[test]
    fn keep_mine_is_your_change_made_on_the_servers_copy() {
        let mut s = loaded();
        let w = ERef::way(10);
        s.set_tags(w, tg(&[("highway", "primary"), ("name", "Mine")]));
        let theirs = way(10, 5, &[1, 2, 3], &[("highway", "primary"), ("name", "Theirs"), ("surface", "asphalt")]);
        s.keep(w, Some(theirs.clone()));
        assert_eq!(s.undo.len(), 1, "no step of its own");
        assert_eq!(s.cur.ways[&10].tags, tg(&[("highway", "primary"), ("name", "Mine"), ("surface", "asphalt")]));
        s.undo();
        assert_eq!(s.cur.get(w), Some(theirs));
        assert!(s.diff().is_empty());
    }

    #[test]
    fn a_feature_deleted_on_the_server_cannot_be_undone_back() {
        let mut s = loaded();
        let w = ERef::way(10);
        s.set_tags(w, tg(&[("name", "Mine")]));
        s.move_node(1, 0.5, 0.0);
        s.rebase(w, None, None, "Use the server's version");
        assert_eq!(s.undo.len(), 1, "the emptied step goes");
        while s.undo().is_some() {}
        assert_eq!(s.cur.get(w), None);
        assert!(s.diff().is_empty());
        assert!(s.parent_ways(1).is_empty());
        while s.redo().is_some() {
            assert_eq!(s.cur.get(w), None);
        }
    }

    #[test]
    fn redo_keeps_a_tag_that_arrived_with_a_later_load() {
        let mut s = loaded();
        s.move_node(2, 0.5, 0.0);
        s.undo();
        let mut g = Graph::default();
        g.put(Entity::Node(Node { id: 2, version: 1, lon: 0.002, lat: 0.0, tags: tg(&[("name", "Theirs")]) }));
        s.merge_loaded(g);
        s.redo();
        assert_eq!(s.cur.nodes[&2].tags["name"], "Theirs");
        assert_eq!(s.cur.nodes[&2].lon, 0.5);
        s.undo();
        assert!(s.diff().is_empty());
        assert_eq!(s.cur.nodes[&2], s.base.nodes[&2]);
    }

    #[test]
    fn use_theirs_brings_back_a_deleted_roads_nodes_and_route_place() {
        let mut s = loaded();
        s.delete(ERef::way(10));
        let theirs = way(10, 5, &[1, 2, 3], &[("highway", "primary"), ("maxspeed", "40 mph")]);
        let left = s.use_theirs(ERef::way(10), Some(theirs), "Use the server's version", &HashMap::new()).unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert!(s.diff().is_empty());
        assert!(s.cur.nodes.contains_key(&1) && s.cur.nodes.contains_key(&2));
        assert_eq!(s.cur.relations[&100].members, [member(Kind::Way, 10), member(Kind::Way, 11)]);
        assert_eq!(s.undo.len(), 2, "one step for all of it");
    }

    #[test]
    fn use_theirs_brings_back_a_route_the_deletion_emptied_and_its_parent() {
        let mut g = graph();
        g.put(Entity::Relation(Relation { id: 100, version: 7, members: vec![member(Kind::Way, 10)], tags: tg(&[("type", "route")]) }));
        g.put(Entity::Relation(Relation { id: 101, version: 1, members: vec![member(Kind::Relation, 100), member(Kind::Way, 11)], tags: tg(&[("type", "route")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.delete(ERef::way(10));
        let theirs = way(10, 5, &[1, 2, 3], &[("highway", "primary")]);
        assert!(s.use_theirs(ERef::way(10), Some(theirs), "x", &HashMap::new()).unwrap().is_empty());
        assert!(s.diff().is_empty());
        assert_eq!(s.cur.relations[&100].members, [member(Kind::Way, 10)]);
    }

    #[test]
    fn use_theirs_after_a_split_names_the_new_half() {
        let mut s = loaded();
        let new = s.split_at(2)[0];
        let theirs = way(10, 5, &[1, 2, 3], &[("highway", "primary")]);
        let left = s.use_theirs(ERef::way(10), Some(theirs), "x", &HashMap::new()).unwrap();
        assert!(left.contains(&ERef::way(new)), "{left:?}");
    }

    #[test]
    fn keep_mine_replaces_a_node_deleted_on_the_server() {
        let mut s = loaded();
        let w = ERef::way(10);
        let added = s.insert_node(10, 0, 0.0015, 0.0).unwrap();
        let theirs = way(10, 5, &[1, 3], &[("highway", "primary")]);
        s.server_deleted([2]);
        let steps = s.undo.len();
        s.keep(w, Some(theirs));
        s.settle(&HashSet::new());
        let new = s.cur.ways[&10].nodes[2];
        assert!(new < 0 && new != added);
        assert_eq!(s.cur.ways[&10].nodes, [1, added, new, 3]);
        assert_eq!((s.cur.nodes[&new].lon, s.undo.len()), (0.002, steps));
        assert!(s.diff().iter().all(|c| !matches!(&c.entity, Entity::Way(w) if w.nodes.contains(&2))));
    }

    /// Deterministic pseudo-random numbers (xorshift).
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    const KEYS: [&str; 4] = ["name", "surface", "maxspeed", "lit"];

    fn random_tags(rng: &mut Rng, tags: &mut Tags) {
        let k = KEYS[rng.below(4) as usize];
        match rng.below(3) {
            0 => {
                tags.remove(k);
            }
            v => {
                tags.insert(k.into(), v.to_string());
            }
        }
    }

    fn random_edit(rng: &mut Rng, s: &mut Store) {
        let w = ERef::way(10);
        match rng.below(8) {
            0 | 1 => {
                if let Some(mut t) = s.cur.get(w).map(|e| e.tags().clone()) {
                    random_tags(rng, &mut t);
                    s.set_tags(w, t);
                }
            }
            2 => {
                let lon = rng.below(5) as f64 * 0.001;
                s.move_node(2, lon, 0.0);
            }
            3 => {
                let i = rng.below(3) as usize;
                s.insert_node(10, i, 0.0001, 0.0);
            }
            4 => s.delete(ERef::node(2)),
            5 if rng.below(4) == 0 => s.delete(w),
            6 => {
                s.undo();
            }
            _ => {
                s.redo();
            }
        }
    }

    /// The map's copy of `r` at every undo and redo position.
    fn positions(s: &mut Store, r: ERef) -> Vec<Option<Entity>> {
        let at = s.undo.len();
        let out = (0..=at + s.redo.len())
            .map(|i| {
                s.jump_to(i);
                s.cur.get(r)
            })
            .collect();
        s.jump_to(at);
        out
    }

    /// What must hold of one state after a merge: nothing only the server
    /// changed (from `old` to `new`) is missing from what `was` there.
    fn keeps_server_changes(old: &Entity, new: &Entity, was: &Entity, is: &Entity) {
        for k in KEYS {
            if was.tags().get(k) == old.tags().get(k) {
                assert_eq!(is.tags().get(k), new.tags().get(k), "tag {k}");
            }
        }
        match (old, new, was, is) {
            (Entity::Way(o), Entity::Way(n), Entity::Way(w), Entity::Way(i)) if o.nodes == w.nodes => assert_eq!(i.nodes, n.nodes),
            (Entity::Node(o), Entity::Node(n), Entity::Node(w), Entity::Node(i)) if o.lon == w.lon => assert_eq!(i.lon, n.lon),
            _ => {}
        }
    }

    #[test]
    fn random_edits_then_a_merge_keep_the_servers_changes_at_every_position() {
        let (mut clean, mut conflicts, mut deleted) = (0, 0, 0);
        for seed in 1..4000u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut s = loaded();
            for _ in 0..rng.below(9) + 1 {
                random_edit(&mut rng, &mut s);
            }
            let r = if rng.below(3) == 0 { ERef::node(2) } else { ERef::way(10) };
            // Only a feature being saved is checked against the server.
            if !s.diff().iter().any(|c| c.entity.eref() == r) {
                continue;
            }
            let old = s.base.get(r).unwrap();
            let mut new = old.clone();
            crate::osm::merge::set_version(&mut new, old.version() + 1);
            for _ in 0..rng.below(3) + 1 {
                random_tags(&mut rng, new.tags_mut());
            }
            if rng.below(3) == 0 {
                match &mut new {
                    Entity::Way(w) => w.nodes = vec![1, 3],
                    Entity::Node(n) => n.lon = 0.007,
                    Entity::Relation(_) => {}
                }
            }
            // A deleted node stays while a loaded way lists it (see `settle`).
            let theirs = (rng.below(8) != 0 || r.kind == Kind::Node).then_some(new.clone());
            let was = positions(&mut s, r);
            let applied = s.undo.len();
            let mine = s.cur.get(r);
            let mut kept = false;
            let local = match merge(&old, mine.as_ref(), theirs.as_ref()) {
                Merge::Clean(local) => {
                    clean += 1;
                    local
                }
                Merge::Conflict(_) => {
                    conflicts += 1;
                    if theirs.is_some() && rng.below(2) == 0 {
                        kept = true;
                        mine.as_ref().map(|m| onto(&old, m, theirs.as_ref().unwrap()).0)
                    } else {
                        theirs.clone()
                    }
                }
            };
            s.rebase(r, theirs.clone(), local.clone(), "Merge");
            let is = positions(&mut s, r);
            let Some(new) = theirs else {
                deleted += 1;
                assert!(is.iter().all(Option::is_none), "seed {seed}");
                continue;
            };
            // Everything undone is the server's copy, with nothing to save.
            let top = s.undo.len();
            s.jump_to(0);
            assert_eq!(s.cur.get(r), Some(new.clone()), "seed {seed}");
            assert!(s.diff().is_empty(), "seed {seed}");
            s.jump_to(top);
            assert_eq!(s.cur.get(r), local, "seed {seed}");
            // The same positions as before, plus at most the choice's step.
            // (Redo goes when something there clashes with the server.)
            let checked = if top > applied { applied + 1 } else { is.len() };
            for i in 0..checked {
                match (&was[i], &is[i]) {
                    (Some(was), Some(is)) => keeps_server_changes(&old, &new, was, is),
                    (was, is) => assert_eq!(was.is_some(), is.is_some(), "seed {seed}: a deleted state stays deleted"),
                }
            }
            // "Keep mine" is the user's own choice over the server's copy.
            if !kept && top > applied {
                if let (Some(was), Some(now)) = (&was[applied], &is[top]) {
                    assert!(now == &new || was == now, "seed {seed}");
                }
            }
        }
        assert!(clean > 100 && conflicts > 100 && deleted > 20, "{clean} {conflicts} {deleted}");
    }
}

#[cfg(test)]
mod rebase_edits_tests {
    use super::*;

    #[test]
    fn every_kind_of_rebase_raises_edits_even_with_nothing_to_change() {
        let node = |version| Entity::Node(Node { id: 1, version, lon: 0.0, lat: 0.0, tags: Tags::new() });
        let mut g = Graph::default();
        g.put(node(1));
        let mut s = Store::new();
        s.merge_loaded(g);
        let r = ERef::node(1);
        let steps: [(&str, fn(&mut Store, ERef, Entity)); 3] = [
            ("rebase", |s, r, e| s.rebase(r, Some(e.clone()), Some(e), "x")),
            ("keep", |s, r, e| s.keep(r, Some(e))),
            ("use_theirs", |s, r, e| assert!(s.use_theirs(r, Some(e), "x", &HashMap::new()).unwrap().is_empty())),
        ];
        for (version, (name, step)) in (2..).zip(steps) {
            let edits = s.edits;
            step(&mut s, r, node(version));
            assert!(s.edits > edits, "{name}");
            assert!(s.undo.is_empty() && s.diff().is_empty(), "{name}");
        }
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    type W<'a> = (Id, &'a [Id], &'a [(&'a str, &'a str)]);
    type R<'a> = (Id, &'a [(char, Id, &'a str)], &'a [(&'a str, &'a str)]);

    /// Nodes are (id, east, north) in units of about 10 m.
    fn store(nodes: &[(Id, f64, f64)], ways: &[W], rels: &[R]) -> Store {
        let mut g = Graph::default();
        for &(id, x, y) in nodes {
            g.put(Entity::Node(Node { id, version: 1, lon: x * 1e-4, lat: y * 1e-4, tags: Tags::new() }));
        }
        for &(id, n, t) in ways {
            g.put(Entity::Way(Way { id, version: 1, nodes: n.to_vec(), tags: tags(t) }));
        }
        for &(id, m, t) in rels {
            let members = m
                .iter()
                .map(|&(k, id, role)| Member { kind: if k == 'n' { Kind::Node } else { Kind::Way }, id, role: role.into() })
                .collect();
            g.put(Entity::Relation(Relation { id, version: 1, members, tags: tags(t) }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn ids(s: &Store, rel: Id) -> Vec<Id> {
        s.cur.relations[&rel].members.iter().filter(|m| m.kind == Kind::Way).map(|m| m.id).collect()
    }

    fn role(s: &Store, rel: Id, role: &str) -> Vec<Id> {
        s.cur.relations[&rel].members.iter().filter(|m| m.role == role).map(|m| m.id).collect()
    }

    const ROAD: &[(&str, &str)] = &[("highway", "residential")];
    const BUS: &[(&str, &str)] = &[("type", "route"), ("route", "bus")];

    #[test]
    fn a_u_turn_ban_moves_both_roles() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 2.0, 0.0), (3, 10.0, 0.0)],
            &[(10, &[1, 2, 3], ROAD)],
            &[(90, &[('w', 10, "from"), ('n', 1, "via"), ('w', 10, "to")], &[("type", "restriction"), ("restriction", "no_u_turn")])],
        );
        let new = s.split_at(2)[0];
        assert_eq!(s.cur.ways[&new].nodes, vec![1, 2], "the short part at the via is new");
        assert_eq!((role(&s, 90, "from"), role(&s, 90, "to")), (vec![new], vec![new]));
    }

    #[test]
    fn a_route_gets_the_new_part_at_every_use() {
        let mut s = store(&[(0, -5.0, 0.0), (1, 0.0, 0.0), (2, 2.0, 0.0), (3, 10.0, 0.0)], &[(9, &[0, 1], ROAD), (10, &[1, 2, 3], ROAD)], &[(
            90,
            &[('w', 9, ""), ('w', 10, ""), ('w', 10, ""), ('w', 9, "")],
            BUS,
        )]);
        let n = s.split_at(2)[0];
        assert_eq!(ids(&s, 90), vec![9, n, 10, 10, n, 9]);

        // Out and back with a loop at the far end, with and without roles.
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 12.0, 0.0), (4, 20.0, 0.0), (5, 25.0, 3.0), (6, 25.0, -3.0)],
            &[(10, &[1, 2], ROAD), (11, &[2, 3, 4], ROAD), (12, &[4, 5, 6, 4], ROAD)],
            &[(90, &[('w', 10, "forward"), ('w', 11, "forward"), ('w', 12, ""), ('w', 11, "backward"), ('w', 10, "backward")], BUS)],
        );
        let n = s.split_at(3)[0];
        assert_eq!(ids(&s, 90), vec![10, n, 11, 12, 11, n, 10]);
        assert_eq!(role(&s, 90, "forward"), vec![10, n, 11]);
        assert_eq!(role(&s, 90, "backward"), vec![11, n, 10]);
    }

    #[test]
    fn a_from_or_to_way_stays_one_member() {
        let nodes: &[(Id, f64, f64)] = &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0), (4, 30.0, 0.0), (5, 10.0, 10.0)];
        // Lane connectivity and a destination sign, split away from the via.
        for (kind, via) in [("connectivity", "via"), ("destination_sign", "intersection")] {
            let mut s = store(nodes, &[(10, &[1, 2, 3], ROAD), (11, &[3, 4], ROAD)], &[(
                90,
                &[('w', 10, "from"), ('n', 3, via), ('w', 11, "to")],
                &[("type", kind)],
            )]);
            let n = s.split_at(2)[0];
            let at_via = if s.cur.ways[&n].nodes.contains(&3) { n } else { 10 };
            assert_eq!((role(&s, 90, "from"), role(&s, 90, "to")), (vec![at_via], vec![11]), "{kind}");
        }
        // A "from" way whose via way isn't loaded stays as it is.
        let mut s = store(nodes, &[(10, &[1, 2, 3], ROAD)], &[(
            90,
            &[('w', 10, "from"), ('w', 77, "via"), ('w', 78, "to")],
            &[("type", "restriction"), ("restriction", "no_u_turn")],
        )]);
        s.split_at(2);
        assert_eq!(role(&s, 90, "from"), vec![10]);
    }

    #[test]
    fn a_to_road_through_the_via_keeps_the_side_the_rule_names() {
        // 11 comes north from 4 to the junction 2; 10 runs west to east.
        let nodes: &[(Id, f64, f64)] = &[(1, -10.0, 0.0), (2, 0.0, 0.0), (3, 10.0, 0.0), (4, 0.0, -10.0)];
        for (kind, end) in [("no_left_turn", 1), ("no_right_turn", 3), ("only_left_turn", 1)] {
            let mut s = store(nodes, &[(10, &[1, 2, 3], ROAD), (11, &[4, 2], ROAD)], &[(
                90,
                &[('w', 11, "from"), ('n', 2, "via"), ('w', 10, "to")],
                &[("type", "restriction"), ("restriction", kind)],
            )]);
            s.split_at(2);
            let to = role(&s, 90, "to");
            assert_eq!(to.len(), 1);
            assert!(s.cur.ways[&to[0]].nodes.contains(&end), "{kind}");
        }
    }

    #[test]
    fn a_roundabout_from_way_split_at_the_via_keeps_the_arriving_part() {
        let ring: &[(&str, &str)] = &[("highway", "primary"), ("junction", "roundabout")];
        let mut s = store(
            &[(1, 0.0, -5.0), (2, 5.0, 0.0), (3, 0.0, 5.0), (4, -5.0, 0.0), (5, 15.0, 0.0)],
            &[(30, &[1, 2, 3, 4, 1], ring), (21, &[2, 5], ROAD)],
            &[(90, &[('w', 30, "from"), ('n', 2, "via"), ('w', 21, "to")], &[("type", "restriction"), ("restriction", "no_right_turn")])],
        );
        s.split_at(2);
        let from = role(&s, 90, "from");
        assert_eq!(from.len(), 1);
        assert_eq!(s.cur.ways[&from[0]].nodes.last(), Some(&2));
    }

    #[test]
    fn a_split_via_way_gives_two_vias_in_order() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 12.0, 0.0), (4, 20.0, 0.0), (5, 30.0, 0.0)],
            &[(10, &[1, 2], ROAD), (11, &[4, 3, 2], ROAD), (12, &[4, 5], ROAD)],
            &[(90, &[('w', 10, "from"), ('w', 11, "via"), ('w', 12, "to")], &[("type", "restriction"), ("restriction", "no_straight_on")])],
        );
        let n = s.split_at(3)[0];
        assert_eq!(role(&s, 90, "via"), vec![n, 11], "from node 2 on");
    }

    #[test]
    fn a_route_between_two_roundabouts_stays_in_order() {
        let ring: &[(&str, &str)] = &[("highway", "primary"), ("junction", "roundabout")];
        let nodes: &[(Id, f64, f64)] = &[
            (1, 0.0, -1.0), (2, 1.0, 0.0), (3, 0.0, 1.0), (4, -1.0, 0.0), (5, 20.0, -1.0), (6, 21.0, 0.0),
            (7, 19.0, 0.0), (8, 20.0, 1.0), (9, 9.0, 0.0), (10, 30.0, 0.0), (11, -10.0, 0.0),
        ];
        let ways: &[W] = &[(30, &[1, 2, 3, 4, 1], ring), (31, &[5, 6, 8, 7, 5], ring), (20, &[2, 9, 7], ROAD), (41, &[6, 10], ROAD), (40, &[11, 4], ROAD)];
        let mut s = store(nodes, ways, &[(90, &[('w', 41, ""), ('w', 31, ""), ('w', 20, ""), ('w', 30, ""), ('w', 40, "")], BUS)]);
        let n = s.split_at(9)[0];
        // 20 keeps the longer part, 9 → 7, on the far roundabout's side.
        assert_eq!(ids(&s, 90), vec![41, 31, 20, n, 30, 40]);
    }

    #[test]
    fn a_split_ring_in_a_route_follows_its_neighbours() {
        // The route joins the ring at 4 and leaves it at 2; split at 1.
        let mut s = store(
            &[(1, 0.0, -5.0), (2, 5.0, 0.0), (3, 0.0, 5.0), (4, -5.0, 0.0), (5, 15.0, 0.0), (6, -15.0, 0.0)],
            &[(30, &[1, 2, 3, 4, 1], ROAD), (21, &[2, 5], ROAD), (22, &[6, 4], ROAD)],
            &[(90, &[('w', 22, ""), ('w', 30, ""), ('w', 21, "")], BUS)],
        );
        s.split_at(1);
        let members = ids(&s, 90);
        assert!(s.cur.ways[&members[1]].nodes.contains(&4), "{members:?}");
        assert!(s.cur.ways[&members[2]].nodes.contains(&2), "{members:?}");
    }

    #[test]
    fn summed_counts_are_shared_out_by_length() {
        let steps: &[(&str, &str)] = &[("highway", "steps"), ("step_count", "40"), ("parking:left:capacity", "5"), ("parking:both:capacity", "many")];
        let mut s = store(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (3, 20.0, 0.0)], &[(10, &[1, 2, 3], steps)], &[]);
        let n = s.split_at(2)[0];
        let tag = |s: &Store, w: Id, k: &str| s.cur.ways[&w].tags[k].clone();
        assert_eq!((tag(&s, 10, "step_count"), tag(&s, n, "step_count")), ("20".into(), "20".into()));
        let left: u32 = [10, n].iter().map(|&w| tag(&s, w, "parking:left:capacity").parse::<u32>().unwrap()).sum();
        assert_eq!(left, 5);
        assert_eq!(tag(&s, n, "parking:both:capacity"), "many");
        s.join(&[10, n]).unwrap();
        assert_eq!(tag(&s, 10, "step_count"), "40");
    }

    /// Whether `ways` can be driven one after the other from `at`; returns
    /// where that ends.
    fn drive(s: &Store, mut at: Id, ways: &[Id]) -> Option<Id> {
        for w in ways {
            let n = &s.cur.ways[w].nodes;
            let (a, b) = (n[0], n[n.len() - 1]);
            at = if at == a {
                b
            } else if at == b {
                a
            } else {
                return None;
            };
        }
        Some(at)
    }

    #[test]
    fn random_splits_keep_routes_and_restrictions_whole() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for round in 0..500 {
            // Junctions 1 → 2 → 3 → 4 along a road, a dead-end spur 3 → 5,
            // each way drawn either way round with points along it.
            let ends: [(Id, Id); 4] = [(1, 2), (2, 3), (3, 4), (3, 5)];
            let place = |j: Id| [(0.0, 0.0), (100.0, 0.0), (200.0, 0.0), (300.0, 0.0), (200.0, 100.0)][j as usize - 1];
            let mut nodes: Vec<(Id, f64, f64)> = (1..=5).map(|j| (j, place(j).0, place(j).1)).collect();
            let mut ways = Vec::new();
            for (w, &(a, b)) in ends.iter().enumerate() {
                let mut line = vec![a];
                let mut t = 0.0;
                for i in 0..5 {
                    t += (1 + rand(15)) as f64 / 100.0;
                    let id = 100 * (w as Id + 1) + i;
                    let (p, q) = (place(a), place(b));
                    nodes.push((id, p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t));
                    line.push(id);
                }
                line.push(b);
                if rand(2) == 1 {
                    line.reverse();
                }
                ways.push((10 + w as Id, line));
            }
            let ways: Vec<W> = ways.iter().map(|(id, n)| (*id, n.as_slice(), ROAD)).collect();
            // Out along the road, up the spur and back, to the end and back.
            let route = [10, 11, 13, 13, 12, 12, 11, 10].map(|w| ('w', w, ""));
            let ban: &[(&str, &str)] = &[("type", "restriction"), ("restriction", "no_left_turn")];
            let mut s = store(&nodes, &ways, &[
                (90, &route, BUS),
                (91, &[('w', 10, "from"), ('n', 2, "via"), ('w', 11, "to")], ban),
                (92, &[('w', 13, "from"), ('n', 5, "via"), ('w', 13, "to")], ban),
                (94, &[('w', 10, "from"), ('w', 11, "via"), ('w', 13, "to")], ban),
            ]);
            for _ in 0..1 + rand(10) {
                let id = 100 * (1 + rand(4) as Id) + rand(5) as Id;
                s.split_at(id);
                let members = ids(&s, 90);
                assert_eq!(drive(&s, 1, &members), Some(1), "round {round}: the route has a gap {members:?}");
                // The route runs every part of every way twice.
                let total = 2 * s.cur.ways.len();
                assert_eq!(members.len(), total, "round {round}: every part, both ways");
                for rel in [91, 92, 94] {
                    let (from, via, to) = (role(&s, rel, "from"), role(&s, rel, "via"), role(&s, rel, "to"));
                    assert_eq!((from.len(), to.len()), (1, 1), "round {round}, relation {rel}");
                    if rel == 94 {
                        // Some end of "from" drives through the via ways to "to".
                        let n = &s.cur.ways[&from[0]].nodes;
                        let ok = [n[0], n[n.len() - 1]].iter().any(|&a| drive(&s, a, &via).is_some_and(|b| drive(&s, b, &to).is_some()));
                        assert!(ok, "round {round}: {from:?} {via:?} {to:?}");
                    } else {
                        assert_eq!(via.len(), 1);
                        for w in [from[0], to[0]] {
                            assert!(drive(&s, via[0], &[w]).is_some(), "round {round}, relation {rel}: {w} left the via");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod ops_tests {
    use super::*;

    fn tg(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A store with these nodes (id, x, y in thousandths of a degree) and ways.
    fn store(nodes: &[(Id, f64, f64)], ways: &[(Id, &[Id])]) -> Store {
        let mut g = Graph::default();
        for &(id, x, y) in nodes {
            g.put(Entity::Node(Node { id, version: 1, lon: x / 1000.0, lat: y / 1000.0, tags: Tags::new() }));
        }
        for &(id, ns) in ways {
            g.put(Entity::Way(Way { id, version: 1, nodes: ns.to_vec(), tags: Tags::new() }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn relation(s: &mut Store, id: Id, t: &str, members: &[(Kind, Id, &str)]) {
        let mut g = Graph::default();
        let members = members.iter().map(|&(kind, id, role)| Member { kind, id, role: role.into() }).collect();
        g.put(Entity::Relation(Relation { id, version: 1, members, tags: tg(&[("type", t)]) }));
        s.merge_loaded(g);
    }

    fn tag(s: &mut Store, r: ERef, kv: &[(&str, &str)]) {
        s.set_tags(r, tg(kv));
    }

    fn nodes(s: &Store, w: Id) -> Vec<Id> {
        s.cur.ways[&w].nodes.clone()
    }

    fn triangles() -> Store {
        store(&[(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 0.0, 1.0), (4, -1.0, 0.0)], &[(10, &[1, 2, 3, 1]), (11, &[3, 4, 1, 3])])
    }

    #[test]
    fn a_vertex_on_a_shared_edge_goes_into_every_way_with_it() {
        let ways: [(Id, &[Id]); 3] = [(10, &[1, 2]), (11, &[5, 2, 1, 3, 5]), (12, &[1, 3])];
        let points = [(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 0.0, 1.0), (5, 1.0, 1.0)];
        let mut s = store(&points, &ways);
        let n = s.insert_node(10, 0, 0.0005, 0.0).unwrap();
        assert_eq!(nodes(&s, 10), [1, n, 2]);
        assert_eq!(nodes(&s, 11), [5, 2, n, 1, 3, 5]);
        assert_eq!(nodes(&s, 12), [1, 3]);
        s.undo();
        assert_eq!((nodes(&s, 10), nodes(&s, 11)), (vec![1, 2], vec![5, 2, 1, 3, 5]));
        // A way whose shape is kept is left alone.
        let n = s.insert_node_where(10, 0, 0.0005, 0.0, &|w| w.id != 11).unwrap();
        assert_eq!((nodes(&s, 10), nodes(&s, 11)), (vec![1, n, 2], vec![5, 2, 1, 3, 5]));
        s.undo();
        // An existing node dropped on the edge does the same.
        let p = s.add_node(0.0005, 0.0, Tags::new());
        assert!(s.add_node_to_way(11, 1, p, 0.0005, 0.0));
        assert_eq!((nodes(&s, 10), nodes(&s, 11)), (vec![1, p, 2], vec![5, 2, p, 1, 3, 5]));
    }

    #[test]
    fn circularize_adds_its_new_nodes_to_a_way_on_the_same_edge() {
        let points = [(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 1.0, 1.0), (4, 0.0, 1.0)];
        let ways: [(Id, &[Id]); 2] = [(10, &[1, 2, 3, 4, 1]), (11, &[2, 1])];
        let mut s = store(&points, &ways);
        s.circularize(10, 20.0).unwrap();
        let ring = nodes(&s, 10);
        let arc: Vec<Id> = ring[..=ring.iter().position(|&n| n == 2).unwrap()].to_vec();
        assert!(arc.len() > 2, "nodes were added between 1 and 2");
        assert_eq!(nodes(&s, 11), arc.iter().rev().copied().collect::<Vec<_>>());
        s.undo();
        s.circularize_ways_where(&[10], 20.0, &|w| w.id != 11).unwrap();
        assert_eq!(nodes(&s, 11), [2, 1]);
    }

    #[test]
    fn reverse_turns_every_one_way_key() {
        let t = tg(&[
            ("cycleway:left", "lane"),
            ("cycleway:left:oneway", "-1"),
            ("oneway", "yes"),
            ("oneway:conditional", "yes @ (07:00-19:00; Sa); no @ (Su)"),
        ]);
        let r = reverse_tags(&t);
        assert_eq!(
            r,
            tg(&[
                ("cycleway:right", "lane"),
                ("cycleway:right:oneway", "yes"),
                ("oneway", "-1"),
                ("oneway:conditional", "-1 @ (07:00-19:00; Sa); no @ (Su)"),
            ])
        );
        assert_eq!(reverse_tags(&r), t);
    }

    #[test]
    fn reverse_keeps_the_side_of_a_switch() {
        let t = tg(&[("railway", "switch"), ("railway:turnout_side", "left")]);
        assert_eq!(reverse_tags(&t), t);
    }

    #[test]
    fn deleting_a_multipolygon_takes_its_untagged_rings() {
        let mut s = store(
            &[(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 0.0, 1.0), (4, 2.0, 0.0), (5, 3.0, 0.0), (6, 2.0, 1.0), (7, 4.0, 0.0), (8, 5.0, 0.0), (9, 4.0, 1.0)],
            &[(10, &[1, 2, 3, 1]), (11, &[4, 5, 6, 4]), (12, &[7, 8, 9, 7])],
        );
        tag(&mut s, ERef::way(11), &[("landuse", "grass")]);
        relation(&mut s, 90, "multipolygon", &[(Kind::Way, 10, "outer"), (Kind::Way, 11, "inner"), (Kind::Way, 12, "outer")]);
        relation(&mut s, 91, "multipolygon", &[(Kind::Way, 12, "outer")]);
        s.delete(ERef::relation(90));
        assert!(!s.cur.relations.contains_key(&90));
        let mut left: Vec<Id> = s.cur.ways.keys().copied().collect();
        left.sort();
        assert_eq!(left, [11, 12]);
        assert!([1, 2, 3].iter().all(|n| !s.cur.nodes.contains_key(n)));
        assert_eq!(s.cur.relations[&91].members.len(), 1);
    }

    #[test]
    fn deleting_a_road_takes_the_vertices_that_mean_nothing_alone() {
        let mut s = store(&[(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 2.0, 0.0), (4, 3.0, 0.0), (5, 4.0, 0.0)], &[(10, &[1, 2, 3, 4, 5])]);
        tag(&mut s, ERef::node(1), &[("created_by", "JOSM")]);
        tag(&mut s, ERef::node(2), &[("source", "NPE")]);
        tag(&mut s, ERef::node(3), &[("highway", "crossing")]);
        tag(&mut s, ERef::node(4), &[("amenity", "bench")]);
        s.delete(ERef::way(10));
        assert_eq!(s.cur.nodes.keys().copied().collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn deleting_a_shared_corner_leaves_no_orphan() {
        let mut s = triangles();
        s.delete(ERef::node(1));
        assert!(s.cur.ways.is_empty());
        assert!(!s.cur.nodes.contains_key(&3), "{:?}", s.cur.nodes.keys());
        let mut s = store(&[(1, 0.0, 0.0), (2, 1.0, 0.0)], &[(10, &[1, 2]), (11, &[2, 1])]);
        s.delete(ERef::node(1));
        assert!(s.cur.nodes.is_empty());
    }

    #[test]
    fn disconnect_copies_the_tags_to_both_nodes() {
        let mut s = store(&[(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 2.0, 0.0), (4, 1.0, 1.0)], &[(10, &[1, 2, 3]), (11, &[2, 4])]);
        let gate = [("access", "private"), ("barrier", "gate")];
        tag(&mut s, ERef::node(2), &gate);
        for vertex in [false, true] {
            assert_eq!(if vertex { s.disconnect_node(2) } else { s.disconnect_way(11) }, 1);
            assert_eq!(s.cur.nodes[&2].tags, tg(&gate));
            assert_eq!(s.cur.nodes[&nodes(&s, 11)[0]].tags, tg(&gate));
            s.undo();
        }
    }

    #[test]
    fn disconnect_keeps_relation_members_together() {
        for t in ["multipolygon", "boundary", "connectivity", "route", "associatedStreet", "enforcement", "site"] {
            let mut s = store(&[(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 2.0, 0.0), (4, 1.0, 1.0)], &[(10, &[1, 2, 3]), (11, &[3, 4, 1])]);
            relation(&mut s, 90, t, &[(Kind::Way, 10, "outer"), (Kind::Way, 11, "outer")]);
            let list = matches!(t, "associatedStreet" | "enforcement" | "site");
            let want = (!list).then_some(90);
            assert_eq!(s.disconnect_node_breaks(3), want, "{t}");
            assert_eq!(s.disconnect_way_breaks(11), want, "{t}");
            assert_eq!(s.disconnect_node(3), usize::from(list), "{t}");
        }
        // A way outside the relation can still be let go.
        let mut s = store(&[(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 2.0, 0.0), (4, 1.0, 1.0)], &[(10, &[1, 2, 3]), (11, &[2, 4])]);
        relation(&mut s, 90, "route", &[(Kind::Way, 10, "")]);
        assert_eq!(s.disconnect_way(11), 1);
    }

    #[test]
    fn straighten_refuses_a_way_that_meets_itself() {
        // A turning loop at the end, and a spur out and back.
        for way in [&[1, 2, 3, 4, 5, 2][..], &[1, 4, 5, 4]] {
            let points = [(1, 0.0, 0.0), (2, 10.0, 0.5), (3, 10.5, 1.0), (4, 11.0, 0.5), (5, 10.5, 0.0)];
            let mut s = store(&points, &[(10, way)]);
            assert!(s.straighten_way(10).is_err(), "{way:?}");
            assert_eq!(nodes(&s, 10), way);
            assert_eq!(s.bend_of(10), None);
        }
    }

    #[test]
    fn circularize_refuses_shared_points_that_fold_back() {
        // An L-shaped building with every corner shared with a wall.
        let points = [(1, 0.0, 0.0), (2, 4.0, 0.0), (3, 4.0, 1.0), (4, 1.0, 1.0), (5, 1.0, 4.0), (6, 0.0, 4.0)];
        let ways: [(Id, &[Id]); 2] = [(10, &[1, 2, 3, 4, 5, 6, 1]), (11, &[1, 2, 3, 4, 5, 6])];
        let mut s = store(&points, &ways);
        assert!(s.circularize(10, 20.0).unwrap_err().contains("fold back"));
        assert!(!s.has_changes());
    }

    /// Run with: cargo test --release delete_speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn delete_speed_with_many_relations_loaded() {
        let build = || {
            let mut g = Graph::default();
            for r in 0..1000 {
                let members = (0..100).map(|m| Member { kind: Kind::Way, id: 1_000_000 + r * 100 + m, role: String::new() }).collect();
                g.put(Entity::Relation(Relation { id: 1000 + r, version: 1, members, tags: tg(&[("type", "route")]) }));
            }
            for ring in 0..20 {
                let ids: Vec<Id> = (0..250).map(|i| 1 + ring * 250 + i).collect();
                for (i, &id) in ids.iter().enumerate() {
                    g.put(Entity::Node(Node { id, version: 1, lon: i as f64 * 1e-5, lat: ring as f64 * 1e-3, tags: Tags::new() }));
                }
                let mut nodes = ids.clone();
                nodes.push(ids[0]);
                g.put(Entity::Way(Way { id: 1 + ring, version: 1, nodes, tags: Tags::new() }));
            }
            let members = (0..20).map(|i| Member { kind: Kind::Way, id: 1 + i, role: "outer".into() }).collect();
            g.put(Entity::Relation(Relation { id: 1, version: 1, members, tags: tg(&[("type", "multipolygon")]) }));
            let mut s = Store::new();
            s.merge_loaded(g);
            s
        };
        let mut s = build();
        let t = std::time::Instant::now();
        s.delete(ERef::relation(1));
        println!("delete the multipolygon: {:?}", t.elapsed());
        assert!(s.cur.ways.is_empty() && s.cur.nodes.is_empty());
        let mut s = build();
        let t = std::time::Instant::now();
        for way in 1..=20 {
            s.delete(ERef::way(way));
        }
        println!("delete its 20 ways one by one: {:?}", t.elapsed());
        assert!(s.cur.ways.is_empty());
    }

    // -------------------------------------------- every operation at once

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
        fn pick(&mut self, ids: &[Id]) -> Option<Id> {
            (!ids.is_empty()).then(|| ids[self.below(ids.len() as u64) as usize])
        }
    }

    fn sorted<'a>(ids: impl Iterator<Item = &'a Id>) -> Vec<Id> {
        let mut v: Vec<Id> = ids.copied().collect();
        v.sort();
        v
    }

    /// What no operation may leave behind.
    fn check(s: &Store, what: &str) {
        for w in s.cur.ways.values() {
            let distinct: HashSet<_> = w.nodes.iter().collect();
            assert!(distinct.len() >= 2, "{what}: way {} is {:?}", w.id, w.nodes);
            assert!(w.nodes.windows(2).all(|p| p[0] != p[1]), "{what}: way {} is {:?}", w.id, w.nodes);
            assert!(w.nodes.iter().all(|n| s.cur.nodes.contains_key(n)), "{what}: way {} lost a node", w.id);
        }
        for n in s.cur.nodes.values().filter(|n| n.tags.is_empty()) {
            let used = !s.parent_ways(n.id).is_empty() || !s.parent_relations(ERef::node(n.id)).is_empty();
            assert!(used, "{what}: node {} is loose", n.id);
        }
        // The member index says what the relations say.
        let mut want: HashSet<(ERef, Id)> = HashSet::new();
        for rel in s.cur.relations.values() {
            want.extend(rel.members.iter().map(|m| (ERef { kind: m.kind, id: m.id }, rel.id)));
        }
        let have: Vec<(ERef, Id)> = s.member_of.iter().flat_map(|(r, v)| v.iter().map(|id| (*r, *id))).collect();
        assert_eq!(have.len(), want.len(), "{what}: member index");
        assert!(have.iter().all(|x| want.contains(x)), "{what}: member index");
    }

    /// A small map of lines, loops, spurs and rings on a grid, sharing
    /// nodes, with a few tags and relations.
    fn random_map(rng: &mut Rng) -> Store {
        let points: Vec<(Id, f64, f64)> = (0..16).map(|i| (i + 1, (i % 4) as f64 + rng.below(20) as f64 / 100.0, (i / 4) as f64)).collect();
        let mut ways: Vec<(Id, Vec<Id>)> = Vec::new();
        for w in 0..2 + rng.below(4) as Id {
            let mut ns: Vec<Id> = Vec::new();
            for _ in 0..2 + rng.below(6) {
                let n = 1 + rng.below(16) as Id;
                if ns.last() != Some(&n) {
                    ns.push(n);
                }
            }
            if rng.below(2) == 0 && ns.len() > 2 && ns.first() != ns.last() {
                ns.push(ns[0]);
            }
            if ns.iter().collect::<HashSet<_>>().len() >= 2 {
                ways.push((100 + w, ns));
            }
        }
        let used: HashSet<Id> = ways.iter().flat_map(|w| w.1.clone()).collect();
        let points: Vec<_> = points.into_iter().filter(|p| used.contains(&p.0)).collect();
        let refs: Vec<(Id, &[Id])> = ways.iter().map(|(i, n)| (*i, n.as_slice())).collect();
        let mut s = store(&points, &refs);
        for &(id, ..) in &points {
            match rng.below(10) {
                0 => tag(&mut s, ERef::node(id), &[("highway", "crossing")]),
                1 => tag(&mut s, ERef::node(id), &[("source", "survey")]),
                _ => {}
            }
        }
        for &(id, _) in &ways {
            match rng.below(4) {
                0 => tag(&mut s, ERef::way(id), &[("building", "yes")]),
                1 => tag(&mut s, ERef::way(id), &[("highway", "residential")]),
                _ => {}
            }
        }
        for r in 0..rng.below(3) as Id {
            let members: Vec<(Kind, Id, &str)> = ways.iter().filter(|_| rng.below(2) == 0).map(|w| (Kind::Way, w.0, "outer")).collect();
            if !members.is_empty() {
                relation(&mut s, 900 + r, if rng.below(2) == 0 { "multipolygon" } else { "site" }, &members);
            }
        }
        s
    }

    fn random_op(rng: &mut Rng, s: &mut Store) -> String {
        let ns = sorted(s.cur.nodes.keys());
        let ws = sorted(s.cur.ways.keys());
        let rs = sorted(s.cur.relations.keys());
        let (Some(n), Some(m), Some(w), Some(v)) = (rng.pick(&ns), rng.pick(&ns), rng.pick(&ws), rng.pick(&ws)) else { return "nothing".into() };
        let way = s.cur.ways[&w].clone();
        let seg = rng.below(way.nodes.len() as u64 - 1) as usize;
        let at = |s: &Store, id: Id| (s.cur.nodes[&id].lon, s.cur.nodes[&id].lat);
        let (a, b) = (at(s, way.nodes[seg]), at(s, way.nodes[seg + 1]));
        let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let op = rng.below(15);
        match op {
            0 => {
                s.insert_node(w, seg, mid.0, mid.1);
            }
            1 => {
                // A point of its own, dropped on a segment.
                let p = s.add_node(mid.0, mid.1, Tags::new());
                assert!(s.add_node_to_way(w, seg, p, mid.0, mid.1));
                s.merge_last_two("Add");
            }
            2 => s.reverse_way(w),
            3 => s.delete(ERef::node(n)),
            4 => s.delete(ERef::way(w)),
            5 => {
                if let Some(r) = rng.pick(&rs) {
                    s.delete(ERef::relation(r));
                }
            }
            6 => {
                s.disconnect_node(n);
            }
            7 => {
                s.disconnect_way(w);
            }
            8 => {
                let _ = s.square(w, (rng.below(3) == 0).then_some(n));
            }
            9 => {
                let _ = s.straighten_way(w);
            }
            10 => {
                let _ = s.circularize_ways(&[w], 45.0);
            }
            11 => {
                let _ = s.connect(&[n, m]);
            }
            12 => {
                let _ = s.join(&[w, v]);
            }
            13 => {
                let p = s.add_node(mid.0, mid.1, tg(&[("amenity", "bench")]));
                let _ = s.merge_points(&[p], w);
                s.merge_last_two("Merge");
            }
            _ => {
                let _ = s.extract_vertex(n, 3.0);
            }
        }
        format!("op {op} on way {w} {:?}, nodes {n} {m}, way {v}", way.nodes)
    }

    #[test]
    fn no_operation_leaves_a_broken_way_or_a_loose_node() {
        for seed in 1..=3000u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15));
            let mut s = random_map(&mut rng);
            check(&s, "made");
            for step in 0..25 {
                let what = random_op(&mut rng, &mut s);
                check(&s, &format!("seed {seed} step {step}: {what}"));
                if rng.below(5) == 0 {
                    s.undo();
                    check(&s, &format!("seed {seed} step {step}, undone: {what}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod save_count_tests {
    use super::*;

    /// The rule as first written: search every way for each loose node.
    fn old_count(s: &Store) -> usize {
        let mut features: BTreeSet<ERef> = BTreeSet::new();
        let mut loose = Vec::new();
        for c in s.diff() {
            match &c.entity {
                Entity::Node(n) => {
                    let tagged = !n.tags.is_empty() || s.base.nodes.get(&n.id).is_some_and(|b| !b.tags.is_empty());
                    let parents = s.parent_ways(n.id);
                    if tagged {
                        features.insert(ERef::node(n.id));
                    } else if !parents.is_empty() {
                        features.extend(parents.iter().map(|w| ERef::way(*w)));
                    } else {
                        loose.push(n.id);
                    }
                }
                e => {
                    features.insert(e.eref());
                }
            }
        }
        for id in loose {
            if !s.base.ways.values().any(|w| w.nodes.contains(&id) && s.cur.ways.get(&w.id) != Some(w)) {
                features.insert(ERef::node(id));
            }
        }
        features.len()
    }

    #[test]
    fn the_count_is_what_searching_every_way_gave() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut below = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..300 {
            let mut g = Graph::default();
            for id in 1..=12 {
                g.put(Entity::Node(Node { id, version: 1, lon: id as f64, lat: 0.0, tags: Tags::new() }));
            }
            for w in 0..4 {
                let start = 1 + below(9) as Id;
                g.put(Entity::Way(Way { id: 100 + w, version: 1, nodes: (start..start + 2 + below(3) as Id).collect(), tags: Tags::new() }));
            }
            let mut s = Store::new();
            s.merge_loaded(g);
            for _ in 0..8 {
                let (node, way) = (1 + below(12) as Id, 100 + below(4) as Id);
                match below(5) {
                    0 => s.delete(ERef::node(node)),
                    1 => s.delete(ERef::way(way)),
                    2 => s.move_node(node, below(20) as f64, 1.0),
                    3 => {
                        if let Some(mut w) = s.cur.ways.get(&way).cloned() {
                            w.nodes.pop();
                            s.commit("shorten", vec![(ERef::way(way), Some(Entity::Way(w)))]);
                        }
                    }
                    _ => {
                        s.add_node(0.0, below(20) as f64, Tags::new());
                    }
                }
                assert_eq!(s.feature_count(), old_count(&s), "round {round}");
            }
        }
    }
}

#[cfg(test)]
mod incomplete_relation_tests {
    use super::*;

    #[test]
    fn a_partly_loaded_relation_goes_without_its_members() {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 1.0), (3, 2.0)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3, 1], tags: Tags::new() }));
        let member = |kind, id| Member { kind, id, role: "outer".into() };
        let tags: Tags = [("type".to_string(), "multipolygon".to_string())].into_iter().collect();
        // Way 11 isn't loaded; 91 has the incomplete 90 as a member.
        g.put(Entity::Relation(Relation { id: 90, version: 1, members: vec![member(Kind::Way, 10), member(Kind::Way, 11)], tags: tags.clone() }));
        g.put(Entity::Relation(Relation { id: 91, version: 1, members: vec![member(Kind::Relation, 90)], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        assert!(!s.relation_complete(90));
        assert!(s.relation_complete(91));
        s.delete(ERef::relation(90));
        assert!(!s.cur.relations.contains_key(&90));
        assert!(s.cur.ways.contains_key(&10) && s.cur.nodes.len() == 3);
        s.undo();
        s.delete(ERef::relation(91));
        assert!(s.cur.ways.contains_key(&10) && s.cur.nodes.len() == 3);
    }
}

#[cfg(test)]
mod use_theirs_members_tests {
    use super::*;

    const RINGS: [Id; 3] = [10, 11, 12];

    fn member(kind: Kind, id: Id) -> Member {
        Member { kind, id, role: "outer".into() }
    }

    fn relation(id: Id, members: Vec<Member>) -> Relation {
        Relation { id, version: 1, members, tags: [("type".to_string(), "multipolygon".to_string())].into_iter().collect() }
    }

    fn ring(id: Id) -> Way {
        let first = (id - 10) * 3 + 1;
        Way { id, version: 1, nodes: vec![first, first + 1, first + 2, first], tags: Tags::new() }
    }

    /// Multipolygon 90 of rings 10 and 11 and the member relation 91 of
    /// ring 12.
    fn loaded() -> Store {
        let mut g = Graph::default();
        for id in 1..=9 {
            g.put(Entity::Node(Node { id, version: 1, lon: id as f64, lat: (id % 3) as f64, tags: Tags::new() }));
        }
        for id in RINGS {
            g.put(Entity::Way(ring(id)));
        }
        g.put(Entity::Relation(relation(90, vec![member(Kind::Way, 10), member(Kind::Way, 11), member(Kind::Relation, 91)])));
        g.put(Entity::Relation(Relation { tags: Tags::new(), ..relation(91, vec![member(Kind::Way, 12)]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn whole(s: &Store) {
        for w in s.cur.ways.values() {
            assert!(w.nodes.iter().all(|n| s.cur.nodes.contains_key(n)), "way {} lost a node", w.id);
        }
    }

    #[test]
    fn use_theirs_brings_back_a_multipolygons_rings() {
        let theirs = [
            (ERef::relation(90), Entity::Relation(loaded().cur.relations[&90].clone())),
            (ERef::way(10), Entity::Way(ring(10))),
            (ERef::way(12), Entity::Way(ring(12))),
        ];
        for (r, theirs) in theirs {
            let mut s = loaded();
            s.delete(ERef::relation(90));
            assert!(s.cur.ways.is_empty() && s.cur.nodes.is_empty() && s.cur.relations.is_empty());
            let left = s.use_theirs(r, Some(theirs), "x", &HashMap::new()).unwrap();
            assert!(left.is_empty(), "{r}: {left:?}");
            assert!(s.diff().is_empty(), "{r}: {:?}", s.diff());
            assert_eq!((s.cur.nodes.len(), s.cur.ways.len(), s.cur.relations.len()), (9, 3, 2), "{r}");
            while s.undo().is_some() {
                whole(&s);
            }
            while s.redo().is_some() {
                whole(&s);
            }
            assert!(s.diff().is_empty());
            assert_eq!(s.cur.ways.len(), 3);
        }
    }

    #[test]
    fn a_ring_comes_back_as_loaded_without_your_new_point() {
        let mut s = loaded();
        let theirs = s.cur.relations[&90].clone();
        // Road 20 shares an edge with ring 10, so a point put there joins both.
        let mut g = Graph::default();
        g.put(Entity::Way(Way { id: 20, version: 1, nodes: vec![1, 2], tags: [("highway".to_string(), "residential".to_string())].into_iter().collect() }));
        s.merge_loaded(g);
        let new = s.insert_node(10, 0, 1.5, 1.5).unwrap();
        assert!(s.cur.ways[&20].nodes.contains(&new));
        s.delete(ERef::relation(90));
        assert!(s.cur.nodes.contains_key(&new), "the road still uses it");
        s.delete(ERef::way(20));
        assert!(!s.cur.nodes.contains_key(&new));
        s.use_theirs(ERef::relation(90), Some(Entity::Relation(theirs)), "x", &HashMap::new()).unwrap();
        // As loaded: without the point.
        assert_eq!(s.cur.ways[&10], ring(10));
        assert!(!s.cur.nodes.contains_key(&new) && !s.cur.ways.contains_key(&20));
        whole(&s);
        while s.undo().is_some() {
            whole(&s);
        }
        while s.redo().is_some() {
            whole(&s);
        }
        assert_eq!(s.cur.ways[&10], ring(10));
    }

    #[test]
    fn a_new_member_deleted_later_is_left_out() {
        let mut s = loaded();
        let theirs = s.cur.relations[&90].clone();
        let new = s.add_node(0.0, 0.0, [("name".to_string(), "Here".to_string())].into_iter().collect());
        let mut inner = s.cur.relations[&91].clone();
        inner.members.push(member(Kind::Node, new));
        s.commit("add member", vec![(ERef::relation(91), Some(Entity::Relation(inner)))]);
        s.delete(ERef::relation(90));
        s.delete(ERef::node(new));
        s.use_theirs(ERef::relation(90), Some(Entity::Relation(theirs)), "x", &HashMap::new()).unwrap();
        assert_eq!(s.cur.relations[&91].members, [member(Kind::Way, 12)]);
    }

    #[test]
    fn a_ring_deleted_in_its_own_step_stays_deleted() {
        let theirs = loaded().cur.relations[&90].clone();
        for r in [ERef::relation(90), ERef::way(10)] {
            let mut s = loaded();
            s.delete(ERef::way(11));
            s.delete(ERef::relation(90));
            let e = if r.kind == Kind::Way { Entity::Way(ring(10)) } else { Entity::Relation(theirs.clone()) };
            s.use_theirs(r, Some(e), "x", &HashMap::new()).unwrap();
            assert!(!s.cur.ways.contains_key(&11) && !s.cur.nodes.contains_key(&4), "{r}");
            assert!(s.cur.ways.contains_key(&10) && s.cur.ways.contains_key(&12), "{r}");
            assert_eq!(s.cur.relations[&90].members, [member(Kind::Way, 10), member(Kind::Relation, 91)], "{r}");
            whole(&s);
        }
    }
}

#[cfg(test)]
mod second_stand_in_tests {
    use super::*;

    /// Two roads sharing node 2, both reshaped, and node 2 deleted on the
    /// server. Returns the store and each road's server copy.
    fn shared() -> (Store, [(ERef, Entity); 2]) {
        let node = |id: Id, lon: f64| Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() };
        let way = |id: Id, version: u32, nodes: &[Id]| Way { id, version, nodes: nodes.to_vec(), tags: Tags::new() };
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001), (3, 0.002), (4, 0.003)] {
            g.nodes.insert(id, node(id, lon));
        }
        g.ways.insert(10, way(10, 1, &[1, 2, 3]));
        g.ways.insert(11, way(11, 1, &[2, 4]));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.insert_node(10, 0, 0.0005, 0.0).unwrap();
        s.insert_node(11, 0, 0.0025, 0.0).unwrap();
        let theirs = [(ERef::way(10), Entity::Way(way(10, 2, &[1, 3]))), (ERef::way(11), Entity::Way(way(11, 2, &[3, 4])))];
        s.server_deleted([2]);
        (s, theirs)
    }

    fn keep(s: &mut Store, (r, theirs): &(ERef, Entity), open: &[ERef]) {
        let open = open.iter().copied().collect();
        s.keep(*r, Some(theirs.clone()));
        s.settle(&open);
    }

    /// At every undo and redo position: every way has its nodes, and the
    /// stand-in is on the map exactly while a way uses it.
    fn whole(s: &mut Store, stand_in: Id) {
        let at = s.undo.len();
        for i in 0..=at + s.redo.len() {
            s.jump_to(i);
            assert!(s.cur.ways.values().all(|w| w.nodes.iter().all(|n| s.cur.nodes.contains_key(n))), "position {i}");
            let used = s.cur.ways.values().any(|w| w.nodes.contains(&stand_in));
            assert_eq!(s.cur.nodes.contains_key(&stand_in), used, "position {i}");
        }
        s.jump_to(at);
    }

    #[test]
    fn two_ways_share_one_stand_in_in_either_order() {
        for order in [[0, 1], [1, 0]] {
            let (mut s, theirs) = shared();
            let stand_in = s.gone[&2].id;
            let open = [theirs[0].0, theirs[1].0];
            s.settle(&open.into_iter().collect());
            assert!(s.cur.ways[&10].nodes.contains(&2), "waits for your decision");
            keep(&mut s, &theirs[order[0]], &[theirs[order[1]].0]);
            assert!(s.cur.ways[&theirs[order[0]].0.id].nodes.contains(&stand_in));
            keep(&mut s, &theirs[order[1]], &[]);
            assert!(s.cur.ways[&10].nodes.contains(&stand_in) && s.cur.ways[&11].nodes.contains(&stand_in));
            assert!(!s.base.nodes.contains_key(&2) && !s.cur.nodes.contains_key(&2));
            whole(&mut s, stand_in);
            while s.undo().is_some() {}
            assert!(s.diff().is_empty());
        }
    }

    #[test]
    fn the_second_leaves_the_stand_in_as_you_have_it() {
        let (mut s, theirs) = shared();
        let stand_in = s.gone[&2].id;
        keep(&mut s, &theirs[0], &[theirs[1].0]);
        s.move_node(stand_in, 0.001, 0.0007);
        s.set_tags(ERef::node(stand_in), [("highway".to_string(), "crossing".to_string())].into_iter().collect());
        let mine = s.cur.nodes[&stand_in].clone();
        keep(&mut s, &theirs[1], &[]);
        assert_eq!(s.cur.nodes[&stand_in], mine);
        whole(&mut s, stand_in);
    }

    #[test]
    fn the_second_decided_with_the_first_undone() {
        let (mut s, theirs) = shared();
        let stand_in = s.gone[&2].id;
        keep(&mut s, &theirs[0], &[theirs[1].0]);
        s.undo();
        s.undo();
        keep(&mut s, &theirs[1], &[]);
        // Redoing the second road's edit would take out their change.
        assert!(s.redo.is_empty());
        whole(&mut s, stand_in);
    }
}

#[cfg(test)]
mod use_theirs_deleted_node_tests {
    use super::*;

    /// A road (nodes 1-3) and a point (node 4) beside it.
    fn loaded() -> Store {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001), (3, 0.002), (4, 0.003)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() });
        }
        g.ways.insert(10, Way { id: 10, version: 1, nodes: vec![1, 2, 3], tags: Tags::new() });
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn your_lines_and_relations_let_go_of_it() {
        let mut s = loaded();
        s.add_node_to_way(10, 1, 4, 0.0015, 0.0);
        let drawn = s.start_way(1, 4);
        let id = s.new_id();
        let members = vec![Member { kind: Kind::Node, id: 4, role: String::new() }, Member { kind: Kind::Way, id: 10, role: String::new() }];
        s.commit("add relation", vec![(ERef::relation(id), Some(Entity::Relation(Relation { id, version: 0, members, tags: Tags::new() })))]);
        // Someone else deleted the point.
        s.use_theirs(ERef::node(4), None, "x", &HashMap::new()).unwrap();
        // The ways keep their shape on a new point.
        let new = s.cur.ways[&10].nodes[2];
        assert!(new < 0 && !s.cur.nodes.contains_key(&4));
        assert_eq!(s.cur.ways[&10].nodes, [1, 2, new, 3]);
        assert_eq!(s.cur.ways[&drawn].nodes, [1, new]);
        assert!(s.cur.nodes.contains_key(&1));
        assert_eq!(s.cur.relations[&id].members.len(), 1);
    }
}

#[cfg(test)]
mod use_theirs_as_loaded_tests {
    use super::*;
    use ChangeKind::{Delete, Modify};

    fn tg(t: &[(&str, &str)]) -> Tags {
        t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn member(kind: Kind, id: Id) -> Member {
        Member { kind, id, role: "outer".into() }
    }

    fn ways(ids: &[Id]) -> Vec<Member> {
        ids.iter().map(|&id| member(Kind::Way, id)).collect()
    }

    fn mp(id: Id, members: Vec<Member>) -> Relation {
        let t = if id == 90 { tg(&[("type", "multipolygon")]) } else { Tags::new() };
        Relation { id, version: 1, members, tags: t }
    }

    /// Way `id` over nodes numbered from `id * 10`, laid on a small square of
    /// its own: `ids` picks them in order.
    fn way(g: &mut Graph, id: Id, ids: &[Id], tags: &[(&str, &str)]) {
        for &k in ids {
            let n = id / 10 * 10 * 10 + k;
            let (x, y) = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)][(n % 4) as usize];
            g.put(Entity::Node(Node { id: n, version: 1, lon: (n / 4) as f64 * 10.0 + x, lat: y, tags: Tags::new() }));
        }
        let nodes = ids.iter().map(|&k| id / 10 * 10 * 10 + k).collect();
        g.put(Entity::Way(Way { id, version: 1, nodes, tags: tg(tags) }));
    }

    /// A closed untagged ring.
    fn ring(g: &mut Graph, id: Id) {
        let at = id % 10 * 4;
        way(g, id, &[at, at + 1, at + 2, at + 3, at], &[]);
    }

    fn store(g: Graph, relations: Vec<Relation>) -> Store {
        let mut g = g;
        for r in relations {
            g.put(Entity::Relation(r));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    /// Multipolygon 90 of the untagged rings 10, 11 and 12.
    fn three_rings() -> Store {
        let mut g = Graph::default();
        for id in [10, 11, 12] {
            ring(&mut g, id);
        }
        store(g, vec![mp(90, ways(&[10, 11, 12]))])
    }

    /// The server's copy, as loaded but for its version.
    fn theirs(s: &Store, r: ERef) -> Option<Entity> {
        let mut e = s.base.get(r).unwrap();
        crate::osm::merge::set_version(&mut e, 2);
        Some(e)
    }

    fn take(s: &mut Store, r: ERef) -> Result<Vec<ERef>, String> {
        let e = theirs(s, r);
        s.use_theirs(r, e, "x", &HashMap::new())
    }

    /// The diff without nodes.
    fn diff(s: &Store) -> Vec<(ChangeKind, ERef)> {
        let mut v: Vec<_> = s.diff().iter().map(|c| (c.kind, c.entity.eref())).filter(|c| c.1.kind != Kind::Node).collect();
        v.sort_by_key(|c| c.1);
        v
    }

    /// Undo to the start leaves nothing to save, and redo gives the same.
    fn round_trip(s: &mut Store) {
        let all = |s: &Store| (format!("{:?}", s.diff()), s.cur.nodes.len(), s.cur.ways.len(), s.cur.relations.len());
        let (now, steps) = (all(s), s.undo.len());
        while s.undo().is_some() {}
        assert!(s.diff().is_empty(), "{:?}", s.diff());
        s.jump_to(steps);
        assert_eq!(all(s), now);
    }

    fn as_loaded(s: &mut Store) {
        assert!(s.diff().is_empty(), "{:?}", s.diff());
        assert_eq!(s.cur.nodes, s.base.nodes);
        assert_eq!(s.cur.ways, s.base.ways);
        assert_eq!(s.cur.relations, s.base.relations);
        round_trip(s);
    }

    #[test]
    fn a_split_ring_comes_back_whole() {
        for r in [ERef::way(11), ERef::way(10), ERef::relation(90)] {
            let mut s = three_rings();
            assert_eq!(s.split_at(101).len(), 1);
            s.delete(ERef::relation(90));
            assert!(s.cur.ways.is_empty());
            assert_eq!(take(&mut s, r), Ok(vec![]), "{r}");
            as_loaded(&mut s);
        }
    }

    #[test]
    fn a_swallowed_way_comes_back_with_its_multipolygon() {
        let loaded = || {
            let mut g = Graph::default();
            way(&mut g, 20, &[0, 1, 2], &[]);
            way(&mut g, 21, &[2, 3, 0], &[]);
            ring(&mut g, 11);
            let mut s = store(g, vec![mp(90, ways(&[20, 21, 11]))]);
            assert_eq!(s.join(&[20, 21]), Ok(20));
            s.delete(ERef::relation(90));
            s
        };
        for r in [ERef::way(11), ERef::way(20), ERef::relation(90)] {
            let mut s = loaded();
            assert_eq!(take(&mut s, r), Ok(vec![]), "{r}");
            as_loaded(&mut s);
        }
        let mut s = loaded();
        let left = take(&mut s, ERef::way(21)).unwrap();
        assert_eq!(left[..2], [ERef::relation(90), ERef::way(20)], "{left:?}");
        assert_eq!(s.cur.ways.keys().collect::<Vec<_>>(), [&21]);
        assert!(s.cur.relations.is_empty());
        assert_eq!(diff(&s), [(Delete, ERef::way(11)), (Delete, ERef::way(20)), (Delete, ERef::relation(90))]);
        round_trip(&mut s);
    }

    #[test]
    fn a_ring_with_a_step_of_its_own_stays_deleted() {
        let loaded = || {
            let mut s = three_rings();
            s.delete(ERef::way(11));
            s.delete(ERef::relation(90));
            s
        };
        let mut s = loaded();
        assert_eq!(take(&mut s, ERef::way(11)), Ok(vec![ERef::relation(90)]));
        assert_eq!(s.cur.ways.keys().collect::<Vec<_>>(), [&11]);
        assert!(s.cur.relations.is_empty());
        assert_eq!(diff(&s), [(Delete, ERef::way(10)), (Delete, ERef::way(12)), (Delete, ERef::relation(90))]);
        round_trip(&mut s);
        let mut s = loaded();
        assert_eq!(take(&mut s, ERef::relation(90)), Ok(vec![ERef::way(11), ERef::node(104), ERef::node(105), ERef::node(106), ERef::node(107)]));
        assert_eq!(s.cur.relations[&90].members, ways(&[10, 12]));
        assert_eq!(diff(&s), [(Delete, ERef::way(11)), (Modify, ERef::relation(90))]);
        round_trip(&mut s);
    }

    #[test]
    fn a_route_comes_back_without_the_roads_you_deleted() {
        let loaded = |gone: &[Id]| {
            let mut g = Graph::default();
            way(&mut g, 30, &[0, 1], &[("highway", "primary")]);
            way(&mut g, 31, &[2, 3], &[("highway", "primary")]);
            let mut s = store(g, vec![Relation { tags: tg(&[("type", "route")]), ..mp(100, ways(&[30, 31])) }]);
            s.delete(ERef::relation(100));
            gone.iter().for_each(|&w| s.delete(ERef::way(w)));
            s
        };
        let mut s = loaded(&[30]);
        take(&mut s, ERef::relation(100)).unwrap();
        assert_eq!(s.cur.relations[&100].members, ways(&[31]));
        assert_eq!(diff(&s), [(Delete, ERef::way(30)), (Modify, ERef::relation(100))]);
        round_trip(&mut s);

        let mut s = loaded(&[30, 31]);
        let before = (format!("{:?}", s.diff()), s.undo.clone(), s.base.relations.clone(), s.edits);
        let why = take(&mut s, ERef::relation(100)).unwrap_err();
        assert!(why.starts_with("relation 100 can't be brought back"), "{why}");
        assert_eq!((format!("{:?}", s.diff()), s.undo.clone(), s.base.relations.clone(), s.edits), before);
        round_trip(&mut s);
    }

    #[test]
    fn a_split_way_that_stayed_keeps_its_multipolygon_deleted() {
        for split_first in [true, false] {
            let loaded = || {
                let mut g = Graph::default();
                way(&mut g, 40, &[0, 1, 2, 3, 0], &[("barrier", "fence")]);
                ring(&mut g, 11);
                let mut s = store(g, vec![mp(90, ways(&[40, 11]))]);
                if split_first {
                    s.split_at(401);
                }
                s.delete(ERef::relation(90));
                if !split_first {
                    s.split_at(401);
                }
                assert_eq!(s.cur.ways.len(), 2, "the halves stay");
                s
            };
            let mut s = loaded();
            let (before, steps) = (format!("{:?}", s.diff()), s.undo.len());
            assert!(take(&mut s, ERef::relation(90)).is_err(), "{split_first}");
            assert_eq!((format!("{:?}", s.diff()), s.undo.len()), (before, steps));
            assert!(take(&mut s, ERef::way(11)).unwrap().contains(&ERef::relation(90)));
            assert!(s.cur.relations.is_empty());
            assert_eq!(s.cur.ways[&11], s.base.ways[&11]);
            assert_eq!(s.cur.ways.len(), 3);
            round_trip(&mut s);
        }
    }

    #[test]
    fn a_split_inside_a_member_relation() {
        let loaded = |tags: &[(&str, &str)]| {
            let mut g = Graph::default();
            ring(&mut g, 10);
            way(&mut g, 40, &[0, 1, 2, 3, 0], tags);
            let inner = mp(91, ways(&[40]));
            let mut s = store(g, vec![mp(90, vec![member(Kind::Way, 10), member(Kind::Relation, 91)]), inner]);
            s.split_at(401);
            s.delete(ERef::relation(90));
            assert!(s.cur.relations.is_empty());
            s
        };
        // Untagged, both halves went with the multipolygon.
        for r in [ERef::way(10), ERef::way(40), ERef::relation(90)] {
            let mut s = loaded(&[]);
            take(&mut s, r).unwrap();
            as_loaded(&mut s);
        }
        // Tagged, they stayed: neither relation fits.
        let mut s = loaded(&[("barrier", "fence")]);
        assert!(take(&mut s, ERef::relation(90)).is_err());
        take(&mut s, ERef::way(10)).unwrap();
        assert!(s.cur.relations.is_empty());
        assert_eq!(s.cur.ways[&10], s.base.ways[&10]);
        round_trip(&mut s);
    }

    #[test]
    fn a_relation_on_the_map_leaves_out_what_you_deleted() {
        let loaded = || {
            let mut g = Graph::default();
            way(&mut g, 30, &[0, 1], &[("highway", "primary")]);
            way(&mut g, 31, &[2, 3], &[("highway", "primary")]);
            let mut s = store(g, vec![Relation { tags: tg(&[("type", "route")]), ..mp(100, ways(&[30, 31])) }]);
            s.delete(ERef::way(31));
            s
        };
        let server = |ids: &[Id]| Some(Entity::Relation(Relation { version: 2, tags: tg(&[("type", "route"), ("ref", "7")]), ..mp(100, ways(ids)) }));
        let mut s = loaded();
        assert_eq!(s.use_theirs(ERef::relation(100), server(&[30, 31]), "x", &HashMap::new()), Ok(vec![ERef::way(31), ERef::node(302), ERef::node(303)]));
        assert_eq!(s.cur.relations[&100].members, ways(&[30]));
        assert_eq!(diff(&s), [(Delete, ERef::way(31)), (Modify, ERef::relation(100))]);
        round_trip(&mut s);

        let mut s = loaded();
        assert!(s.use_theirs(ERef::relation(100), server(&[31]), "x", &HashMap::new()).is_err());
        assert_eq!(s.undo.len(), 1);
        assert_eq!(s.base.relations[&100].version, 1);
    }

    #[test]
    fn your_relations_let_go_of_what_the_server_deleted() {
        for r in [ERef::way(30), ERef::relation(91)] {
            let mut g = Graph::default();
            way(&mut g, 30, &[0, 1], &[("highway", "primary")]);
            ring(&mut g, 11);
            let outer = mp(90, vec![member(Kind::Way, 11)]);
            let mut s = store(g, vec![outer.clone(), mp(91, ways(&[11]))]);
            let mut mine = outer;
            mine.members.push(member(r.kind, r.id));
            s.commit("add member", vec![(ERef::relation(90), Some(Entity::Relation(mine)))]);
            s.set_tags(r, tg(&[("name", "Mine")]));
            s.use_theirs(r, None, "x", &HashMap::new()).unwrap();
            assert!(s.cur.get(r).is_none());
            assert_eq!(s.cur.relations[&90].members, ways(&[11]), "{r}");
            assert!(s.diff().is_empty(), "{r}: {:?}", s.diff());
            while s.undo().is_some() {
                assert!(s.cur.get(r).is_none());
            }
            while s.redo().is_some() {}
            assert_eq!(s.cur.relations[&90].members, ways(&[11]));
        }
    }

    /// Roads 10 (1 2), 11 (2 3) and 12 (3 4), and relation 90 of the given
    /// type over `members`.
    fn roads(kind: &str, members: Vec<Member>) -> Store {
        roads_with(vec![Relation { tags: tg(&[("type", kind)]), ..mp(90, members) }])
    }

    fn roads_with(relations: Vec<Relation>) -> Store {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.002, 0.0), (4, 0.002, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        for (id, nodes) in [(10, [1, 2]), (11, [2, 3]), (12, [3, 4])] {
            g.put(Entity::Way(Way { id, version: 1, nodes: nodes.to_vec(), tags: tg(&[("highway", "residential")]) }));
        }
        store(g, relations)
    }

    /// From road 11, via node 3, to road 12.
    fn turn() -> Vec<Member> {
        let m = |kind, id, role: &str| Member { kind, id, role: role.into() };
        vec![m(Kind::Way, 11, "from"), m(Kind::Node, 3, "via"), m(Kind::Way, 12, "to")]
    }

    fn refused(s: &mut Store, r: ERef) {
        let before = (format!("{:?}", s.diff()), s.undo.clone(), s.base.relations.clone(), s.edits);
        let why = take(s, r).unwrap_err();
        assert!(why.contains("can't be brought back"), "{why}");
        assert_eq!((format!("{:?}", s.diff()), s.undo.clone(), s.base.relations.clone(), s.edits), before);
    }

    #[test]
    fn a_swallowed_road_does_not_return_beside_the_road_it_is_part_of() {
        let mut s = roads("restriction", turn());
        assert_eq!(s.join(&[10, 11]), Ok(10));
        s.delete(ERef::relation(90));
        refused(&mut s, ERef::relation(90));
        round_trip(&mut s);
    }

    #[test]
    fn a_swallowed_road_stays_deleted_with_the_road_you_deleted() {
        let mut s = roads("restriction", turn());
        assert_eq!(s.join(&[10, 11]), Ok(10));
        s.delete(ERef::way(10));
        s.delete(ERef::relation(90));
        take(&mut s, ERef::relation(90)).unwrap();
        assert!(!s.cur.ways.contains_key(&10) && !s.cur.ways.contains_key(&11));
        assert_eq!(s.cur.relations[&90].members, turn()[1..]);
        round_trip(&mut s);
    }

    #[test]
    fn a_relation_on_the_map_needs_the_road_that_swallowed_its_member() {
        let mut s = roads("restriction", turn());
        assert_eq!(s.join(&[10, 11]), Ok(10));
        refused(&mut s, ERef::relation(90));

        let mut s = roads("route", ways(&[10, 11, 12]));
        assert_eq!(s.join(&[10, 11]), Ok(10));
        take(&mut s, ERef::relation(90)).unwrap();
        assert_eq!(s.cur.relations[&90].members, ways(&[10, 12]));
        round_trip(&mut s);
    }

    #[test]
    fn a_way_swallowed_twice_comes_back_with_its_multipolygon() {
        let mut g = Graph::default();
        way(&mut g, 20, &[0, 1], &[]);
        way(&mut g, 21, &[1, 2, 3], &[]);
        way(&mut g, 22, &[3, 0], &[]);
        let mut s = store(g, vec![mp(90, ways(&[20, 21, 22]))]);
        assert_eq!(s.join(&[21, 22]), Ok(21));
        assert_eq!(s.join(&[20, 21]), Ok(20));
        s.delete(ERef::relation(90));
        assert_eq!(take(&mut s, ERef::relation(90)), Ok(vec![]));
        as_loaded(&mut s);
    }

    /// Deletes `gone` as one step, as deleting several selected features does.
    fn delete_several(s: &mut Store, gone: &[ERef]) {
        for (i, &r) in gone.iter().enumerate() {
            s.delete(r);
            if i > 0 {
                s.merge_last_two("Delete features");
            }
        }
    }

    #[test]
    fn what_returns_along_gets_its_places_back_too() {
        for second in [vec![31, 32], vec![31]] {
            for r in [ERef::relation(100), ERef::way(31)] {
                let mut g = Graph::default();
                for (id, at) in [(30, 0), (31, 2), (32, 4)] {
                    way(&mut g, id, &[at, at + 1], &[("highway", "primary")]);
                }
                let route = |id, m: &[Id]| Relation { tags: tg(&[("type", "route")]), ..mp(id, ways(m)) };
                let mut s = store(g, vec![route(100, &[30, 31]), route(101, &second)]);
                delete_several(&mut s, &[ERef::relation(100), ERef::way(31)]);
                assert_eq!(s.undo.len(), 1);
                take(&mut s, r).unwrap();
                as_loaded(&mut s);
            }
        }
    }

    #[test]
    fn a_road_has_no_place_it_only_had_for_the_road_it_swallowed() {
        let mut s = roads("restriction", turn());
        assert_eq!(s.join(&[10, 11]), Ok(10));
        s.delete(ERef::way(10));
        let left = take(&mut s, ERef::way(10)).unwrap();
        assert!(left.contains(&ERef::relation(90)) && left.contains(&ERef::way(11)), "{left:?}");
        assert!(!s.cur.ways.contains_key(&11));
        assert_eq!(s.cur.relations[&90].members, turn()[1..]);
        round_trip(&mut s);
    }

    #[test]
    fn a_road_has_no_place_for_a_swallowed_road_that_is_back_already() {
        let mut s = roads("restriction", turn());
        assert_eq!(s.join(&[10, 11]), Ok(10));
        s.delete(ERef::way(10));
        take(&mut s, ERef::way(11)).unwrap();
        assert_eq!(s.cur.relations[&90].members, turn());
        take(&mut s, ERef::way(10)).unwrap();
        assert_eq!(s.cur.relations[&90].members, turn());
        round_trip(&mut s);
    }

    #[test]
    fn a_swallowed_road_gets_its_own_place_back() {
        let route = Relation { tags: tg(&[("type", "route")]), ..mp(91, ways(&[10, 11])) };
        let mut s = roads_with(vec![Relation { tags: tg(&[("type", "restriction")]), ..mp(90, turn()) }, route]);
        assert_eq!(s.join(&[10, 11]), Ok(10));
        delete_several(&mut s, &[ERef::relation(91), ERef::way(10)]);
        take(&mut s, ERef::relation(91)).unwrap();
        as_loaded(&mut s);
    }
}

#[cfg(test)]
mod split_order_tests {
    use super::*;

    fn store(nodes: &[(Id, f64)], ways: &[(Id, &[Id])], route: &[Id]) -> Store {
        let mut g = Graph::default();
        for &(id, x) in nodes {
            g.nodes.insert(id, Node { id, version: 1, lon: x, lat: 0.0, tags: Tags::new() });
        }
        for &(id, n) in ways {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes: n.to_vec(), tags });
        }
        let members = route.iter().map(|&id| Member { kind: Kind::Way, id, role: String::new() }).collect();
        let tags = [("type".to_string(), "route".to_string())].into_iter().collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn route(s: &Store) -> Vec<Id> {
        s.cur.relations[&201].members.iter().map(|m| m.id).collect()
    }

    #[test]
    fn a_crescent_back_to_the_road_before_it() {
        let nodes = [(3, 0.0), (4, 0.001), (1, 0.003), (2, 0.004)];
        let mut s = store(&nodes, &[(30, &[4, 2]), (60, &[3, 4, 1, 2])], &[30, 60]);
        let new = s.split_ways_at(1, Some(&[60]))[0];
        // 30 ends at 2, so the half that ends there follows it.
        assert_eq!(route(&s), [30, new, 60]);
    }

    #[test]
    fn a_side_road_joining_the_middle_of_a_half_still_says_which_comes_first() {
        let nodes = [(1, 0.0), (2, 0.001), (3, 0.002), (4, 0.003), (5, 0.004), (6, 0.005)];
        for at in [2, 4] {
            for side_first in [true, false] {
                let order: &[Id] = if side_first { &[30, 10] } else { &[10, 30] };
                let mut s = store(&nodes, &[(10, &[1, 2, 3, 4, 5]), (30, &[3, 6])], order);
                let new = s.split_ways_at(at, Some(&[10]))[0];
                // The half with node 3 goes next to the side road.
                let near = if s.cur.ways[&10].nodes.contains(&3) { 10 } else { new };
                let got = route(&s);
                let (side, near) = (got.iter().position(|&w| w == 30).unwrap(), got.iter().position(|&w| w == near).unwrap());
                assert_eq!(side.abs_diff(near), 1, "split at {at}, side first {side_first}: {got:?}");
            }
        }
    }
}

#[cfg(test)]
mod split_loop_order_tests {
    use super::*;

    /// Node i is at nodes[i - 1]. Splits way `split` at `at`; the route after it, as node lists.
    fn after_split(nodes: &[(f64, f64)], ways: &[(Id, &[Id])], members: &[Id], split: Id, at: Id) -> Vec<Vec<Id>> {
        let mut g = Graph::default();
        for (i, &(lon, lat)) in nodes.iter().enumerate() {
            g.nodes.insert(i as Id + 1, Node { id: i as Id + 1, version: 1, lon, lat, tags: Tags::new() });
        }
        for &(id, n) in ways {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes: n.to_vec(), tags });
        }
        let members = members.iter().map(|&id| Member { kind: Kind::Way, id, role: String::new() }).collect();
        let tags = [("type".to_string(), "route".to_string())].into_iter().collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        assert_eq!(s.split_ways_at(at, Some(&[split])).len(), 1);
        s.cur.relations[&201].members.iter().map(|m| s.cur.ways.get(&m.id).map_or(Vec::new(), |w| w.nodes.clone())).collect()
    }

    /// 10 ends at 2, where the loop 2-3-4-2 of way 11 closes; 11 goes on to 1. 99 isn't loaded.
    #[test]
    fn a_road_that_ends_in_its_own_loop() {
        let nodes = [(0.003, 0.0), (0.0, 0.0), (0.0, 0.001), (0.001, 0.001), (-0.001, 0.0)];
        for members in [&[10, 11][..], &[10, 11, 99]] {
            let got = after_split(&nodes, &[(10, &[5, 2]), (11, &[1, 2, 3, 4, 2])], members, 11, 4);
            assert_eq!(got[..3], [vec![5, 2], vec![4, 2], vec![1, 2, 3, 4]], "10 ends at 2, and only one half does");
        }
    }

    /// The same at the start of a route: the loop first, then on along 10.
    #[test]
    fn a_road_that_starts_with_its_own_loop() {
        let nodes = [(0.003, 0.0), (0.0, 0.0), (0.0, 0.001), (0.001, 0.001), (-0.001, 0.0)];
        let got = after_split(&nodes, &[(10, &[5, 2]), (11, &[2, 4, 3, 2, 1])], &[11, 10], 11, 4);
        assert_eq!(got, [vec![4, 3, 2, 1], vec![2, 4], vec![5, 2]]);
    }
}

#[cfg(test)]
mod split_terminus_loop_tests {
    use super::*;

    #[test]
    fn a_loop_of_two_roads_at_the_end_of_a_route() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, -0.002, 0.0), (2, 0.0, 0.0), (3, 0.001, 0.001), (4, 0.002, 0.0), (5, 0.001, -0.001)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
        }
        for (id, nodes) in [(20, vec![1, 2]), (30, vec![2, 3, 4]), (60, vec![2, 5, 4])] {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes, tags });
        }
        let members = [20, 30, 60].map(|id| Member { kind: Kind::Way, id, role: String::new() }).to_vec();
        let tags = [("type".to_string(), "route".to_string())].into_iter().collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s.split_ways_at(5, Some(&[60]));
        let got: Vec<Vec<Id>> = s.cur.relations[&201].members.iter().map(|m| s.cur.ways[&m.id].nodes.clone()).collect();
        assert_eq!(got, [vec![1, 2], vec![2, 3, 4], vec![5, 4], vec![2, 5]], "30 ends at 4, so the half at 4 comes next");
    }
}

#[cfg(test)]
mod split_via_way_rule_tests {
    use super::*;

    /// 10 runs 1-2-3. 11 leads back from 3 to 2, where 12 starts. The rule:
    /// from 10 (at 3) through 11 onto 12 (at 2). 10 is then split at 2.
    #[test]
    fn the_from_road_keeps_the_half_the_rule_starts_on() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, -0.001, 0.0), (2, 0.0, 0.0), (3, 0.002, 0.0), (4, 0.0, -0.001), (5, 0.001, 0.001)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
        }
        for (id, nodes) in [(10, vec![1, 2, 3]), (11, vec![3, 5, 2]), (12, vec![2, 4])] {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes, tags });
        }
        let members = [(10, "from"), (11, "via"), (12, "to")].map(|(id, role)| Member { kind: Kind::Way, id, role: role.into() }).to_vec();
        let tags = [("type", "restriction"), ("restriction", "no_left_turn")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s.split_ways_at(2, Some(&[10]));
        let from: Vec<_> = s.cur.relations[&201].members.iter().filter(|m| m.role == "from").map(|m| s.cur.ways[&m.id].nodes.clone()).collect();
        assert_eq!(from, [vec![2, 3]], "the way through 11 to 12 starts at 3");
    }

    /// Two via roads, 3-5 and 5-2, between a road 1-2-3-9 that runs on past
    /// both their ends and a road 2-4. Split at 2: only the half 2-3-9
    /// reaches the far end of the via, whichever side of the rule it is.
    #[test]
    fn a_road_that_runs_on_past_the_via_keeps_the_half_reaching_it() {
        for (role, other) in [("from", "to"), ("to", "from")] {
            let mut g = Graph::default();
            for id in [1, 2, 3, 4, 5, 9] {
                g.nodes.insert(id, Node { id, version: 1, lon: (id % 3) as f64 * 0.001, lat: (id / 3) as f64 * 0.001, tags: Tags::new() });
            }
            for (id, nodes) in [(10, vec![1, 2, 3, 9]), (11, vec![3, 5]), (12, vec![5, 2]), (13, vec![2, 4])] {
                let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
                g.ways.insert(id, Way { id, version: 1, nodes, tags });
            }
            let members = [(10, role), (11, "via"), (12, "via"), (13, other)].map(|(id, role)| Member { kind: Kind::Way, id, role: role.into() }).to_vec();
            let tags = [("type", "restriction"), ("restriction", "no_u_turn")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
            let mut s = Store::new();
            s.merge_loaded(g);
            s.split_ways_at(2, Some(&[10]));
            let got: Vec<_> = s.cur.relations[&201].members.iter().filter(|m| m.role == role).map(|m| s.cur.ways[&m.id].nodes.clone()).collect();
            assert_eq!(got, [vec![2, 3, 9]], "{role}");
        }
    }
}

#[cfg(test)]
mod dual_carriageway_order_tests {
    use super::*;

    /// Splits `split` at `at`; the route after it, as node lists. 99 isn't loaded.
    fn after(ways: &[(Id, &[Id])], members: &[(Id, &str)], split: Id, at: Id) -> Vec<Vec<Id>> {
        let mut g = Graph::default();
        for &(id, nodes) in ways {
            for &n in nodes {
                g.nodes.insert(n, Node { id: n, version: 1, lon: n as f64 * 0.001, lat: (n * 7 % 5) as f64 * 0.001, tags: Tags::new() });
            }
            let tags = [("highway".to_string(), "primary".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes: nodes.to_vec(), tags });
        }
        let members = members.iter().map(|&(id, role)| Member { kind: Kind::Way, id, role: role.into() }).collect();
        let tags = [("type".to_string(), "route".to_string())].into_iter().collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s.split_ways_at(at, Some(&[split]));
        s.cur.relations[&201].members.iter().filter_map(|m| s.cur.ways.get(&m.id)).map(|w| w.nodes.clone()).collect()
    }

    /// 10 leads to 3, where a dual carriageway (11 there, 12 back) starts; it ends at 5.
    #[test]
    fn the_road_before_a_dual_carriageway() {
        let ways: &[(Id, &[Id])] = &[(10, &[3, 2, 1]), (11, &[3, 4, 5]), (12, &[5, 6, 3]), (13, &[5, 7])];
        let got = after(ways, &[(99, ""), (10, ""), (11, "forward"), (12, "backward"), (13, "")], 10, 2);
        assert_eq!(got[..3], [vec![2, 1], vec![3, 2], vec![3, 4, 5]], "the half at 3 is next to the road from 3");
    }

    #[test]
    fn the_road_after_a_dual_carriageway() {
        let ways: &[(Id, &[Id])] = &[(10, &[1, 3]), (11, &[3, 4, 5]), (12, &[5, 6, 3]), (13, &[8, 7, 5])];
        let got = after(ways, &[(10, ""), (11, "forward"), (12, "backward"), (13, ""), (99, "")], 13, 7);
        assert_eq!(got[2..], [vec![5, 6, 3], vec![7, 5], vec![8, 7]], "the half at 5 is next to the road from 5");
    }

    #[test]
    fn the_road_before_a_spur() {
        let got = after(&[(10, &[3, 2, 1]), (11, &[3, 4]), (12, &[3, 5])], &[(10, ""), (11, ""), (12, "")], 10, 2);
        assert_eq!(got, [vec![2, 1], vec![3, 2], vec![3, 4], vec![3, 5]]);
    }
}

#[cfg(test)]
mod split_rule_name_tests {
    use super::*;

    /// 10 runs west-east (1-5-2), 11 is one-way north to south (4-5-3). No left
    /// turn onto 11 can only be meant for traffic from the east (2).
    #[test]
    fn the_turns_name_counts_when_both_roads_run_on() {
        for only in [None, Some(&[10][..])] {
            let mut g = Graph::default();
            for (id, lon, lat) in [(1, -0.001, 0.0), (2, 0.0012, 0.0), (3, 0.0, -0.001), (4, 0.0, 0.0012), (5, 0.0, 0.0)] {
                g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
            }
            for (id, nodes, oneway) in [(10, vec![1, 5, 2], "no"), (11, vec![4, 5, 3], "yes")] {
                let tags = [("highway", "residential"), ("oneway", oneway)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
                g.ways.insert(id, Way { id, version: 1, nodes, tags });
            }
            let members = [(Kind::Way, 10, "from"), (Kind::Node, 5, "via"), (Kind::Way, 11, "to")].map(|(kind, id, role)| Member { kind, id, role: role.into() }).to_vec();
            let tags = [("type", "restriction"), ("restriction", "no_left_turn")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
            let mut s = Store::new();
            s.merge_loaded(g);
            s.split_ways_at(5, only);
            s.split_ways_at(5, None);
            let road = |role: &str| -> Vec<Vec<Id>> { s.cur.relations[&201].members.iter().filter(|m| m.role == role).map(|m| s.cur.ways[&m.id].nodes.clone()).collect() };
            assert_eq!(road("to"), [vec![5, 3]]);
            assert_eq!(road("from"), [vec![5, 2]], "from 1 it is a right turn (split first: {only:?})");
        }
    }
}

#[cfg(test)]
mod split_via_joint_tests {
    use super::*;

    /// From 10 (at 1) through 20 (1-2) and 21 (2-3) onto 30. 10 also touches 2,
    /// where the two via roads meet, and is split at 13.
    #[test]
    fn a_road_that_also_touches_the_middle_of_the_via() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.002, 0.0), (13, 0.0008, 0.001), (14, 0.003, 0.0)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
        }
        for (id, nodes) in [(10, vec![2, 13, 1]), (20, vec![1, 2]), (21, vec![2, 3]), (30, vec![3, 14])] {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes, tags });
        }
        let members = [(10, "from"), (20, "via"), (21, "via"), (30, "to")].map(|(id, role)| Member { kind: Kind::Way, id, role: role.into() }).to_vec();
        let tags = [("type", "restriction"), ("restriction", "no_right_turn")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s.split_ways_at(13, Some(&[10]));
        let from: Vec<_> = s.cur.relations[&201].members.iter().filter(|m| m.role == "from").map(|m| s.cur.ways[&m.id].nodes.clone()).collect();
        assert_eq!(from, [vec![13, 1]], "20 and 21 lead to 30 only from 1");
    }
}

#[cfg(test)]
mod split_click_tests {
    use super::*;

    fn store(ways: &[(Id, &[Id])], members: &[(Id, &str)]) -> Store {
        let mut g = Graph::default();
        for &(id, nodes) in ways {
            for &n in nodes {
                g.nodes.insert(n, Node { id: n, version: 1, lon: (n * 7 % 11) as f64 * 1e-4, lat: (n * 5 % 13) as f64 * 1e-4, tags: Tags::new() });
            }
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes: nodes.to_vec(), tags });
        }
        let members = members.iter().map(|&(id, role)| Member { kind: Kind::Way, id, role: role.into() }).collect();
        let tags = [("type", "restriction"), ("restriction", "no_right_turn")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members, tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn click(s: &mut Store, node: Id, from: (Id, Id), to: (Id, Id)) {
        let legs = crate::turns::legs(s, node, 30.0);
        let leg = |(way, neighbour): (Id, Id)| legs.iter().find(|l| l.way == way && l.neighbour == neighbour).expect("a leg").clone();
        crate::turns::cycle(s, node, &leg(from), &leg(to)).expect("a new rule");
    }

    fn road(s: &Store, role: &str) -> Vec<Vec<Id>> {
        s.cur.relations[&201].members.iter().filter(|m| m.role == role).map(|m| s.cur.ways[&m.id].nodes.clone()).collect()
    }

    /// The click splits the via road first, so the other road's parts are
    /// chosen with a joint in the middle of the via.
    #[test]
    fn a_click_that_splits_the_via_road_keeps_the_rule_after_it() {
        let ways: &[(Id, &[Id])] = &[(10, &[8, 1, 9]), (11, &[7, 9]), (12, &[7, 1, 8])];
        let mut s = store(ways, &[(11, "from"), (10, "via"), (12, "to")]);
        click(&mut s, 1, (10, 8), (12, 8));
        assert_eq!(road(&s, "to"), [vec![1, 8]]);
    }

    #[test]
    fn a_click_keeps_an_earlier_rules_from_at_the_start_of_its_via() {
        // 10 is a loop from 6, split there first.
        let ways: &[(Id, &[Id])] = &[(10, &[6, 7]), (13, &[7, 2, 6]), (11, &[4, 2, 5, 6])];
        let mut s = store(ways, &[(11, "from"), (13, "via"), (10, "to")]);
        click(&mut s, 2, (13, 7), (11, 5));
        assert_eq!(road(&s, "from"), [vec![2, 5, 6]]);
    }

    /// Both halves of 12 touch the via ways, but only one ends where they
    /// lead: the other has the far end of them part way along the from road.
    #[test]
    fn a_half_that_ends_at_the_via_is_chosen_over_one_reached_part_way() {
        let ways: &[(Id, &[Id])] = &[(10, &[3, 1, 13, 14]), (20, &[2, 1]), (21, &[2, 3]), (12, &[3, 6, 2, 1])];
        let mut s = store(ways, &[(10, "from"), (20, "via"), (21, "via"), (12, "to")]);
        s.split_ways_at(6, None);
        assert_eq!(road(&s, "to"), [vec![6, 2, 1]]);
    }

    /// A road out to a node and back again is no loop to cut.
    #[test]
    fn a_u_turn_on_a_doubled_stretch_leaves_the_road_whole() {
        for nodes in [[1, 4, 1, 2], [1, 2, 1, 4], [2, 1, 4, 1]] {
            let mut s = store(&[(10, &nodes), (11, &[1, 3])], &[]);
            let out = if nodes == [1, 2, 1, 4] { 2 } else { 4 };
            click(&mut s, 1, (10, out), (10, out));
            assert_eq!(s.cur.ways[&10].nodes, nodes, "not split");
            let rule = s.cur.relations.values().find(|r| r.id != 201).expect("the rule");
            assert_eq!(rule.members.iter().map(|m| m.id).collect::<Vec<_>>(), [10, 1, 10]);
            // And the next click changes that rule.
            click(&mut s, 1, (10, out), (10, out));
            assert_eq!(s.cur.relations.len(), 2);
        }
    }
}

#[cfg(test)]
mod split_rule_meaning_tests {
    use super::*;

    /// 5 is the junction; 1 lies west, 2 east (nearer), 3 south, 4 north-west, 6 north-east.
    fn split(ways: &[(Id, &[Id])], from: Id, to: Id, tag: (&str, &str)) -> (Vec<Vec<Id>>, Vec<Vec<Id>>) {
        split_first(from, ways, from, to, tag)
    }

    /// `split`, with the road to be cut first.
    fn split_first(first: Id, ways: &[(Id, &[Id])], from: Id, to: Id, tag: (&str, &str)) -> (Vec<Vec<Id>>, Vec<Vec<Id>>) {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, -0.0012, 0.0), (2, 0.001, 0.0), (3, 0.0, -0.001), (4, -0.0008, 0.0008), (5, 0.0, 0.0), (6, 0.0008, 0.0008), (7, -0.0015, 0.0003)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
        }
        for &(id, n) in ways {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(id, Way { id, version: 1, nodes: n.to_vec(), tags });
        }
        let m = |kind, id, role: &str| Member { kind, id, role: role.into() };
        let tags = [("type", "restriction"), tag].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.relations.insert(201, Relation { id: 201, version: 1, members: vec![m(Kind::Way, from, "from"), m(Kind::Node, 5, "via"), m(Kind::Way, to, "to")], tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        // One after the other: both at once goes in the order they were loaded.
        s.split_ways_at(5, Some(&[first]));
        s.split_at(5);
        let role = |r: &str| {
            let mut v: Vec<Vec<Id>> = s.cur.relations[&201].members.iter().filter(|m| m.role == r).map(|m| s.cur.ways[&m.id].nodes.clone()).collect();
            v.sort();
            v
        };
        (role("from"), role("to"))
    }

    // Finding 1: no_entry and no_exit hold from (or to) both halves.
    #[test]
    fn no_entry_stays_for_both_directions() {
        let (from, _) = split(&[(10, &[1, 5, 2]), (11, &[5, 3])], 10, 11, ("restriction", "no_entry"));
        assert_eq!(from, [vec![1, 5], vec![5, 2]], "11 may be entered from neither side");
    }

    #[test]
    fn no_exit_stays_for_both_directions() {
        let (_, to) = split(&[(10, &[1, 5, 2]), (11, &[3, 5])], 11, 10, ("restriction", "no_exit"));
        assert_eq!(to, [vec![1, 5], vec![5, 2]], "11 may be left to neither side");
    }

    // Finding 2: the turn's name.
    #[test]
    fn a_right_turn_for_lorries_stays_a_right_turn() {
        let (from, _) = split(&[(10, &[2, 5, 1]), (11, &[5, 3])], 10, 11, ("restriction:hgv", "no_right_turn"));
        assert_eq!(from, [vec![5, 1]], "right onto 11 is from the west");
    }

    #[test]
    fn a_timed_right_turn_stays_a_right_turn() {
        let (from, _) = split(&[(10, &[2, 5, 1]), (11, &[5, 3])], 10, 11, ("restriction:conditional", "no_right_turn @ (Mo-Fr 07:00-09:00)"));
        assert_eq!(from, [vec![5, 1]], "right onto 11 is from the west");
    }

    /// 7 lies almost beside 1: from 1 to 7 is the U-turn, to 3 a right turn.
    #[test]
    fn a_u_turn_onto_another_road_stays_a_u_turn() {
        let (_, to) = split(&[(10, &[1, 5]), (11, &[7, 5, 3])], 10, 11, ("restriction", "no_u_turn"));
        assert_eq!(to, [vec![7, 5]], "the U-turn is to 7");
    }

    /// Both arms of the "to" road (4 and 6) are north of the "from" road.
    #[test]
    fn a_left_turn_between_two_through_roads_stays_a_left_turn() {
        for (from, to) in [(10, 11), (11, 10)] {
            let (half, _) = split(&[(from, &[1, 5, 2]), (to, &[4, 5, 6])], from, to, ("restriction", "no_left_turn"));
            assert_eq!(half, [vec![1, 5]], "only from the west is {to} to the left");
        }
    }

    // Finding 3: from and to are one road.
    #[test]
    fn straight_on_along_one_road_doesnt_become_a_u_turn() {
        for kind in ["no_straight_on", "only_straight_on"] {
            let (from, to) = split(&[(10, &[1, 5, 2]), (11, &[5, 3])], 10, 10, ("restriction", kind));
            assert_ne!(from, to, "{kind}: from a half back onto the same half is a U-turn");
        }
    }

    #[test]
    fn the_order_of_the_splits_doesnt_move_the_rule() {
        let ways: &[(Id, &[Id])] = &[(10, &[1, 5, 3]), (30, &[4, 5, 6])];
        let tag = ("restriction", "no_left_turn");
        assert_eq!(split_first(10, ways, 10, 30, tag), split_first(30, ways, 10, 30, tag));
    }
}

#[cfg(test)]
mod doubled_and_own_road_tests {
    use super::*;
    use crate::turns::{self, Turn};

    fn store(ways: &[(Id, Vec<Id>)]) -> Store {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.0, 0.001), (4, 0.001, -0.001), (5, -0.001, 0.0)] {
            g.nodes.insert(id, Node { id, version: 1, lon, lat, tags: Tags::new() });
        }
        for (id, nodes) in ways {
            let tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
            g.ways.insert(*id, Way { id: *id, version: 1, nodes: nodes.clone(), tags });
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn drawn(nodes: &[Id], back: bool) -> Vec<Id> {
        let mut n = nodes.to_vec();
        if back {
            n.reverse();
        }
        n
    }

    #[test]
    fn a_u_turn_on_a_stretch_run_out_and_back_mid_road_leaves_it_whole() {
        for nodes in [&[5, 1, 3, 1, 2][..], &[4, 1, 3, 1, 5, 1, 2]] {
            for back in [false, true] {
                let mut s = store(&[(10, drawn(nodes, back))]);
                let leg = turns::legs(&s, 1, 1.0).into_iter().find(|l| l.neighbour == 3).unwrap();
                let click = |s: &mut Store| turns::cycle(s, 1, &leg, &leg).unwrap();
                let state = |s: &Store| turns::junction_turn(s, 1, &turns::rules(s, 1), &leg, &leg);
                click(&mut s);
                assert_eq!(s.cur.ways.len(), 1);
                assert!(matches!(state(&s), Turn::No(_)));
                click(&mut s);
                assert!(matches!(state(&s), Turn::Only(_)));
                click(&mut s);
                assert!(s.cur.relations.is_empty() && s.cur.ways.len() == 1);
            }
        }
    }

    #[test]
    fn a_rule_from_a_road_onto_itself_through_a_link_stays_connected() {
        for (road_back, link_back, link_first) in [(false, false, false), (true, false, false), (false, true, true), (true, true, true)] {
            let mut s = store(&[(10, drawn(&[2, 4, 1, 3], road_back)), (20, drawn(&[2, 3], link_back))]);
            let m = |kind, id, role: &str| Member { kind, id, role: role.into() };
            let tags = [("type", "restriction"), ("restriction", "no_u_turn")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let members = vec![m(Kind::Way, 10, "from"), m(Kind::Way, 20, "via"), m(Kind::Way, 10, "to")];
            s.commit("Draw", vec![(ERef::relation(201), Some(Entity::Relation(Relation { id: 201, version: 0, members, tags })))]);
            if link_first {
                s.split_ways_at(3, Some(&[20]));
            }
            s.split_ways_at(1, Some(&[10]));
            let of = |role: &str| -> Vec<&Way> { s.cur.relations[&201].members.iter().filter(|m| m.role == role).map(|m| &s.cur.ways[&m.id]).collect() };
            let (from, via, to) = (of("from"), of("via"), of("to"));
            assert_eq!((from.len(), to.len()), (1, 1));
            assert_ne!(from[0].id, to[0].id);
            assert!(leads(from[0], &via, to[0], true), "{from:?} {to:?}");
        }
    }
}
