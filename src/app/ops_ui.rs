//! iD's Square (Q), Merge (C), Rotate (Shift+R) and Extract (E): their
//! menu items, keys and runs. The edits themselves are in `osm::ops`.
//!
//! Where they apply: all four on OSM. A server with no areas and
//! no such operations in its editor gets only Rotate (refused like Move,
//! and while a closed or construction area locks the geometry). A
//! view-only server gets none of them. Rotate follows the
//! mouse, so Lock Geometry stops it too.

use super::menu_ui::{Item, Op};
use super::*;

/// How far beside its old vertex an extracted point is put, in metres.
const EXTRACT_OFFSET_M: f64 = 4.0;

/// What a Merge of the selection would do.
enum MergePlan {
    /// Join these lines end to end.
    Join(Vec<Id>),
    /// Merge these points into this way.
    Points(Vec<Id>, Id),
    /// Connect these nodes into one, at the last one's place.
    Nodes(Vec<Id>),
}

impl App {
    /// A server that is only viewed has none of these operations.
    fn more_ops_here(&self) -> bool {
        self.server_info().supports(Feature::EditTools)
    }

    /// OSM only: Square, Merge and Extract.
    fn osm_ops_here(&self) -> bool {
        self.more_ops_here() && self.server_info().supports(Feature::OsmOps)
    }

    /// Square: a way with three or more distinct nodes, or a corner of one way.
    pub(super) fn square_item(&self, r: ERef, big: bool) -> Option<Item> {
        if !self.osm_ops_here() {
            return None;
        }
        let (wid, vertex) = match r.kind {
            Kind::Way => {
                let w = self.store.cur.ways.get(&r.id)?;
                let unique: std::collections::HashSet<_> = w.nodes.iter().collect();
                if unique.len() <= 2 {
                    return None;
                }
                (r.id, None)
            }
            Kind::Node => match self.store.parent_ways(r.id) {
                [one] => (*one, Some(r.id)),
                _ => return None,
            },
            Kind::Relation => return None,
        };
        let disabled = match self.store.square_blocked(wid, vertex) {
            Some(b) => Some(b.reason().to_string()),
            None if big => Some("This can't be made square because not enough of it is currently visible.".into()),
            None => None,
        };
        let tip = if vertex.is_some() { "Square this corner." } else { "Make the corners of this feature square." };
        Some(Item { op: Op::Square, disabled, tip })
    }

    /// Extract: a vertex with tags of its own.
    pub(super) fn extract_item(&self, r: ERef, big: bool) -> Option<Item> {
        if !self.osm_ops_here() || r.kind != Kind::Node || self.features.standalone(&self.store, r.id) {
            return None;
        }
        let tags = &self.store.cur.nodes.get(&r.id)?.tags;
        if !crate::osm::ops::has_interesting_tags(tags) {
            return None;
        }
        let disabled = self
            .store
            .extract_blocked(r.id)
            .or_else(|| big.then(|| "This can't be extracted because not enough of it is currently visible.".to_string()));
        Some(Item { op: Op::Extract, disabled, tip: "Extract this point from its parent lines/areas." })
    }

    /// Why the selection can't be rotated, if it can't.
    fn rotate_blocked(&self, refs: &[ERef]) -> Option<String> {
        if self.geometry_locked {
            return Some("Geometry is locked: unlock it to rotate.".into());
        }
        refs.iter().find_map(|r| self.move_blocked(*r)).map(str::to_string)
    }

    /// Rotate: a way, as in iD (a lone point has nothing to turn).
    pub(super) fn rotate_item(&self, r: ERef, big: bool) -> Option<Item> {
        if !self.more_ops_here() || r.kind != Kind::Way {
            return None;
        }
        let disabled = if big {
            Some("This can't be rotated because not enough of it is currently visible.".into())
        } else {
            self.rotate_blocked(&[r])
        };
        Some(Item { op: Op::Rotate, disabled, tip: "Rotate this feature around its center point." })
    }

    /// The menu for a multi-selection: Circularize (ways), Merge, Rotate and Delete.
    pub(super) fn multi_menu_items(&self) -> Vec<Item> {
        let refs = self.multi.clone();
        let big = refs.iter().any(|r| self.too_large(*r));
        let mut out = Vec::new();
        if refs.iter().all(|r| r.kind == Kind::Way) {
            let wids = self.selected_ways();
            let disabled = if !self.store.ways_form_loop(&wids) {
                Some("These can't be made circular because they don't form a loop.".into())
            } else if big {
                Some("These can't be made circular because not enough of them are currently visible.".into())
            } else {
                None
            };
            out.push(Item { op: Op::Circularize, disabled, tip: "Make these round." });
        }
        if self.osm_ops_here() {
            let disabled = self.merge_plan(&refs).err();
            out.push(Item { op: Op::Merge, disabled, tip: "Merge these features." });
        }
        if self.more_ops_here() && refs.iter().all(|r| r.kind != Kind::Relation) {
            let disabled = if big {
                Some("These can't be rotated because not enough of them are currently visible.".into())
            } else {
                self.rotate_blocked(&refs)
            };
            out.push(Item { op: Op::Rotate, disabled, tip: "Rotate these features around their center point." });
        }
        if let Some(why) = refs.iter().find_map(|r| self.dataset().and_then(|d| crate::dataset::shape_locked_why(d.as_ref(), &self.store, *r))) {
            for it in out.iter_mut().filter(|i| matches!(i.op, Op::Circularize | Op::Merge)) {
                it.disabled = Some(why.to_string());
            }
        }
        let disabled = big.then(|| "These can't be deleted because not enough of them are currently visible.".to_string());
        out.push(Item { op: Op::Delete, disabled, tip: "Delete these permanently." });
        if let Some(why) = refs.iter().find_map(|r| self.delete_blocked_why(*r)) {
            for it in out.iter_mut().filter(|i| i.op == Op::Delete) {
                it.disabled.get_or_insert_with(|| why.to_string());
            }
        }
        if let Some(why) = refs.iter().find_map(|r| self.read_only_why(*r)) {
            for it in &mut out {
                it.disabled = Some(why.to_string());
            }
        }
        out
    }

    /// Runs a multi-selection's menu item (or key), refused for the same
    /// reasons the menu greys it out.
    pub(super) fn run_multi_op(&mut self, op: Op) {
        // A dragged node goes back first: the operation may remove it.
        self.cancel_drag();
        self.finish_move(false);
        if let Some(lock) = self.save_block() {
            self.status = lock.geometry;
            return;
        }
        match self.multi_menu_items().into_iter().find(|i| i.op == op) {
            Some(Item { disabled: Some(why), .. }) => {
                self.status = why;
                return;
            }
            Some(_) => {}
            None => {
                self.status = "That can't be done to what's selected.".into();
                return;
            }
        }
        match op {
            Op::Circularize => self.circularize_selected(),
            Op::Merge => self.merge_selection(),
            Op::Rotate => self.start_rotate(self.multi.clone()),
            Op::Delete => self.delete_multi(),
            _ => {}
        }
    }

    /// What Merge would do with `refs`, or why it can't (iD's wording):
    /// join lines if it can, else merge points into a line or area, else
    /// connect nodes.
    fn merge_plan(&self, refs: &[ERef]) -> Result<MergePlan, String> {
        let not_eligible = || "These features can't be merged.".to_string();
        if refs.len() < 2 {
            return Err("Select two or more lines, or points and a line or area, to merge them (Shift-click adds to the selection).".into());
        }
        let ways: Vec<Id> = refs.iter().filter(|r| r.kind == Kind::Way).map(|r| r.id).collect();
        let points: Vec<Id> =
            refs.iter().filter(|r| r.kind == Kind::Node && self.features.standalone(&self.store, r.id)).map(|r| r.id).collect();
        if ways.len() == refs.len() {
            return match self.store.join_blocked(&ways) {
                None => Ok(MergePlan::Join(ways)),
                Some(why) => Err(why),
            };
        }
        if refs.len() >= 2 && refs.iter().all(|r| r.kind == Kind::Node) {
            let nodes: Vec<Id> = refs.iter().map(|r| r.id).collect();
            return match self.store.connect_blocked(&nodes) {
                None => Ok(MergePlan::Nodes(nodes)),
                Some(why) => Err(why),
            };
        }
        if ways.len() == 1 && points.len() + 1 == refs.len() {
            return match self.store.merge_points_blocked(&points, ways[0]) {
                None => Ok(MergePlan::Points(points, ways[0])),
                Some(why) => Err(why),
            };
        }
        Err(not_eligible())
    }

    /// C: merges the selection.
    fn merge_selection(&mut self) {
        let refs = self.selection();
        if let Some(why) = refs.iter().find_map(|r| self.read_only_why(*r)) {
            self.status = why.into();
            return;
        }
        let plan = match self.merge_plan(&refs) {
            Ok(p) => p,
            Err(why) => {
                self.status = why;
                return;
            }
        };
        let done = match plan {
            MergePlan::Join(ways) => self.store.join(&ways).map(|w| {
                self.set_selection(vec![ERef::way(w)]);
                format!("Merged {} lines", ways.len())
            }),
            MergePlan::Points(points, way) => self.store.merge_points(&points, way).map(|()| {
                self.set_selection(vec![ERef::way(way)]);
                format!("Merged {} point(s) into way {way}", points.len())
            }),
            MergePlan::Nodes(nodes) => self.store.connect(&nodes).map(|n| {
                self.set_selection(vec![ERef::node(n)]);
                format!("Connected {} nodes", nodes.len())
            }),
        };
        self.status = done.unwrap_or_else(|e| e);
        self.after_history();
    }

    /// Q: squares the selected way, or the corner at the selected vertex.
    pub(super) fn square_op(&mut self, r: ERef) {
        let (wid, vertex) = match r.kind {
            Kind::Node => match self.store.parent_ways(r.id) {
                [one] => (*one, Some(r.id)),
                _ => return,
            },
            _ => (r.id, None),
        };
        self.status = match self.store.square(wid, vertex) {
            Ok(()) if vertex.is_some() => "Squared the corner".into(),
            Ok(()) => "Squared the corners".into(),
            Err(e) => e,
        };
    }

    /// E: pulls the selected vertex's tags out into a point beside it.
    pub(super) fn extract_op(&mut self, r: ERef) {
        if let Some(why) = self.read_only_why(r) {
            self.status = why.into();
            return;
        }
        match self.store.extract_vertex(r.id, EXTRACT_OFFSET_M) {
            Ok(id) => {
                self.selected = Some(ERef::node(id));
                self.status = "Extracted the point: the vertex stays, without its tags".into();
            }
            Err(e) => self.status = e,
        }
    }

    /// Shift+R: turns the selection round its centre with the mouse; a
    /// click places it, Esc puts it back. One undo step, like Move.
    pub(super) fn start_rotate(&mut self, refs: Vec<ERef>) {
        self.finish_move(false);
        if let Some(why) = self.rotate_blocked(&refs) {
            self.status = why;
            return;
        }
        let mut ids: Vec<Id> = refs
            .iter()
            .flat_map(|r| match r.kind {
                Kind::Node => vec![r.id],
                Kind::Way => self.store.cur.ways.get(&r.id).map(|w| w.nodes.clone()).unwrap_or_default(),
                Kind::Relation => Vec::new(),
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let before: Vec<Node> = ids.iter().filter_map(|id| self.store.cur.nodes.get(id).cloned()).collect();
        if before.len() < 2 {
            self.status = "Select a line or area to rotate it".into();
            return;
        }
        let pts: Vec<[f64; 2]> = before.iter().map(|n| project(n.lon, n.lat)).collect();
        let k = pts.len() as f64;
        let pivot = [pts.iter().map(|p| p[0]).sum::<f64>() / k, pts.iter().map(|p| p[1]).sum::<f64>() / k];
        self.finish_drawing();
        let ids: Vec<Id> = before.iter().map(|n| n.id).collect();
        self.start_scoped_geometry(&ids);
        self.moving = Some(tools::Moving { anchor: None, last: None, before, label: "Rotate", pivot: Some(pivot) });
        self.mode = Mode::Move;
        self.status = "Rotating: move the mouse to turn it, click to place, Esc to cancel".into();
    }

    /// The keys that act on a multi-selection too: C (Merge) and Shift+R
    /// (Rotate). R alone is the Ruler, so Rotate takes Shift+R.
    pub(super) fn more_op_keys(&mut self, ctx: &egui::Context) {
        let merge = ctx.input(|i| i.modifiers.is_none() && i.key_pressed(Key::C));
        let rotate = ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::SHIFT, Key::R)));
        if merge && self.osm_ops_here() {
            match self.selected {
                Some(_) => self.status = self.merge_plan(&self.selection()).err().unwrap_or_default(),
                None if !self.multi.is_empty() => self.run_multi_op(Op::Merge),
                None => {}
            }
        }
        if rotate {
            match self.selected {
                Some(r) => self.run_op(Op::Rotate, r),
                None if self.multi.len() >= 2 => self.run_multi_op(Op::Rotate),
                None => {}
            }
        }
    }
}
