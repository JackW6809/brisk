//! The right-click menu, as in iD: the operations
//! that apply to what was clicked, greyed out with the reason when they
//! can't run. Some servers offer fewer of them (no Reverse or Continue, and
//! Disconnect only for a selected way), as their editors do.

use super::App;
use crate::osm::backend::Feature;
use crate::osm::model::*;
use eframe::egui::{self, vec2, Color32, Pos2, RichText};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Circularize,
    Square,
    Disconnect,
    Extract,
    Merge,
    Reverse,
    Split,
    Straighten,
    Move,
    Rotate,
    Copy,
    SelectSame,
    Delete,
}

impl Op {
    fn title(self) -> &'static str {
        match self {
            Op::Circularize => "Circularize",
            Op::Square => "Square",
            Op::Extract => "Extract",
            Op::Merge => "Merge",
            Op::Rotate => "Rotate",
            Op::Disconnect => "Disconnect",
            Op::Reverse => "Reverse",
            Op::Split => "Split",
            Op::Straighten => "Straighten",
            Op::Move => "Move",
            Op::Copy => "Copy",
            Op::SelectSame => "Select same tags",
            Op::Delete => "Delete",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Op::Circularize => "O",
            Op::Square => "Q",
            Op::Extract => "E",
            Op::Merge => "C",
            Op::Rotate => "⇧R",
            Op::Disconnect => "D",
            Op::Reverse => "V",
            Op::Split => "X",
            Op::Straighten => "S",
            Op::Move => "M",
            Op::Copy => "⌘C",
            Op::SelectSame => "",
            Op::Delete => "Delete",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Op::Circularize => "made circular",
            Op::Square => "made square",
            Op::Extract => "extracted",
            Op::Merge => "merged",
            Op::Rotate => "rotated",
            Op::Disconnect => "disconnected",
            Op::Reverse => "reversed",
            Op::Split => "split",
            Op::Straighten => "straightened",
            Op::Move => "moved",
            Op::Copy => "copied",
            Op::SelectSame => "selected",
            Op::Delete => "deleted",
        }
    }
}

pub(super) struct Item {
    pub op: Op,
    /// Why it can't run now, as iD words it.
    pub disabled: Option<String>,
    pub tip: &'static str,
}

/// An open menu: where it was opened, for what, and the view then (it
/// closes when the map moves, as iD's does).
pub(crate) struct Menu {
    pub at: Pos2,
    pub target: ERef,
    pub view: ([f64; 2], f64),
    /// Opened on a multi-selection (it acts on all of it).
    pub multi: bool,
    /// The right-click that opened it lands outside the menu on its first
    /// frame; that click mustn't close it.
    pub opened: Option<u64>,
}

impl App {
    /// Less than 80% of the feature on screen: iD won't run most operations.
    pub(super) fn too_large(&self, r: ERef) -> bool {
        let nodes: Vec<Id> = match r.kind {
            Kind::Node => vec![r.id],
            Kind::Way => self.store.cur.ways.get(&r.id).map(|w| w.nodes.clone()).unwrap_or_default(),
            Kind::Relation => return false,
        };
        if nodes.is_empty() || self.view == egui::Rect::NOTHING {
            return false;
        }
        let a = self.cam.to_world(self.view.left_top(), self.view);
        let b = self.cam.to_world(self.view.right_bottom(), self.view);
        let (x0, x1, y0, y1) = (a[0].min(b[0]), a[0].max(b[0]), a[1].min(b[1]), a[1].max(b[1]));
        let inside = nodes
            .iter()
            .filter_map(|n| self.node_world(*n))
            .filter(|p| p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1)
            .count();
        (inside as f64) < 0.8 * nodes.len() as f64
    }

    /// The operations for `r`, in iD's menu order.
    pub(super) fn menu_items(&self, r: ERef) -> Vec<Item> {
        let full = self.server_info().supports(Feature::FullMenu);
        let big = self.too_large(r);
        let not_visible = |op: Op| format!("This can't be {} because not enough of it is currently visible.", op.verb());
        let mut out = Vec::new();
        let way = (r.kind == Kind::Way).then(|| self.store.cur.ways.get(&r.id)).flatten();
        let vertex = r.kind == Kind::Node && !self.features.standalone(&self.store, r.id);
        let tags = self.store.cur.get(r).map(|e| e.tags().clone()).unwrap_or_default();

        if let Some(w) = way {
            let unique: std::collections::HashSet<_> = w.nodes.iter().collect();
            if unique.len() > 1 {
                let disabled = if !w.is_closed() {
                    Some("This can't be made circular because it's not a loop.".into())
                } else if big {
                    Some(not_visible(Op::Circularize))
                } else {
                    None
                };
                out.push(Item { op: Op::Circularize, disabled, tip: "Make this round." });
            }
        }
        out.extend(self.square_item(r, big));
        // Disconnect: some editors only offer it for a selected way.
        if (vertex && full) || way.is_some() {
            let enough = if vertex {
                self.store.parent_ways(r.id).len() >= 2
            } else {
                way.is_some_and(|w| w.nodes.iter().any(|n| self.store.parent_ways(*n).iter().any(|p| *p != r.id)))
            };
            let breaks = if vertex { self.store.disconnect_node_breaks(r.id) } else { self.store.disconnect_way_breaks(r.id) };
            let disabled = if !enough {
                Some("There aren't enough lines/areas here to disconnect.".into())
            } else if way.is_some_and(|w| w.nodes.iter().any(|n| !self.store.cur.nodes.contains_key(n))) {
                Some("This can't be disconnected because not all of it has loaded.".into())
            } else if breaks.is_some() {
                let restriction = breaks.and_then(|r| self.store.cur.relations.get(&r)).and_then(|r| r.tags.get("type")).is_some_and(|t| t.starts_with("restriction"));
                Some(if restriction {
                    "These features can't be disconnected because it would damage a turn restriction.".into()
                } else {
                    "These features can't be disconnected because they connect members of a relation.".into()
                })
            } else if big {
                Some(not_visible(Op::Disconnect))
            } else {
                None
            };
            let tip = if vertex { "Disconnect these lines/areas from each other." } else { "Disconnect this line from other features." };
            out.push(Item { op: Op::Disconnect, disabled, tip });
        }
        out.extend(self.extract_item(r, big));
        if full {
            let line = way.is_some_and(|w| !w.is_closed() || !crate::style::is_area(&w.tags));
            // iD: a point can be reversed when some tag of it would change.
            let directed = r.kind == Kind::Node && crate::osm::store::reverse_tags_with(&tags, true) != tags;
            if line || directed {
                out.push(Item { op: Op::Reverse, disabled: None, tip: "Make this go in the opposite direction." });
            }
        }
        if vertex {
            let disabled = if self.split_ways(r.id).is_empty() {
                Some("Lines can't be split at their beginning or end.".into())
            } else {
                None
            };
            out.push(Item { op: Op::Split, disabled, tip: "Split the lines here into two." });
        }
        if let Some(w) = way {
            if !w.is_closed() && w.nodes.len() >= 3 {
                let disabled = match self.store.bend_of(r.id) {
                    None if self.store.meets_itself(r.id) => Some("This can't be straightened because it meets itself.".into()),
                    Some(b) if b > 0.2 => Some("This can't be straightened because it bends too much.".into()),
                    Some(b) if b < 1e-6 => Some("This can't be made more straight than it already is.".into()),
                    _ if big => Some(not_visible(Op::Straighten)),
                    _ => None,
                };
                out.push(Item { op: Op::Straighten, disabled, tip: "Straighten this line." });
            }
        }
        // Move, as in iD.
        if r.kind != Kind::Relation {
            let disabled = if big { Some(not_visible(Op::Move)) } else { self.move_blocked(r).map(str::to_string) };
            out.push(Item { op: Op::Move, disabled, tip: "Move this to a different location." });
        }
        out.extend(self.rotate_item(r, big));
        // Copy: only roads can be copied.
        if way.is_some() {
            out.push(Item { op: Op::Copy, disabled: None, tip: "Copy this road; ⌘V pastes it at the mouse." });
        }
        // Select every feature in view with these tags (selecting only, so
        // no area-lock or visibility limits apply).
        out.push(Item {
            op: Op::SelectSame,
            disabled: self.select_blocked(r, &super::select_similar::SelectAsk::Same),
            tip: "Select every feature in view with the same tags as this one.",
        });
        let in_big_relation = self.store.parent_relations(r).iter().any(|rid| {
            self.store.cur.relations.get(rid).is_some_and(|rel| {
                let t = rel.tags.get("type").map(String::as_str).unwrap_or("");
                matches!(t, "route" | "boundary" | "multipolygon")
                    && rel.members.iter().any(|m| m.kind == r.kind && m.id == r.id && (t != "multipolygon" || m.role == "outer"))
            })
        });
        let disabled = if big {
            Some(not_visible(Op::Delete))
        } else if in_big_relation && r.kind != Kind::Node {
            Some("This can't be deleted because it's part of a larger relation. You must remove it from the relation first.".into())
        } else {
            None
        };
        out.push(Item { op: Op::Delete, disabled, tip: "Delete this permanently." });
        // A fixed shape (and a point on one) is never rewired.
        if let Some(why) = self.dataset().and_then(|d| crate::dataset::shape_locked_why(d.as_ref(), &self.store, r)) {
            for it in out.iter_mut().filter(|i| matches!(i.op, Op::Circularize | Op::Square | Op::Disconnect | Op::Extract | Op::Split | Op::Straighten | Op::Reverse | Op::Copy)) {
                it.disabled = Some(why.to_string());
            }
        }
        // The end point of a read-only way stays.
        if let Some(why) = self.delete_blocked_why(r) {
            for it in out.iter_mut().filter(|i| i.op == Op::Delete) {
                it.disabled = Some(why.to_string());
            }
        }
        // A read-only feature can only be looked at.
        if let Some(why) = self.read_only_why(r) {
            for it in out.iter_mut().filter(|i| i.op != Op::SelectSame) {
                it.disabled = Some(why.to_string());
            }
        }
        out
    }

    /// Runs an operation on `r`; the status line says what happened.
    pub(super) fn run_op(&mut self, op: Op, r: ERef) {
        if op == Op::SelectSame {
            return self.select_similar(r, super::select_similar::SelectAsk::Same);
        }
        // A dragged node goes back first: the operation may remove it.
        self.cancel_drag();
        self.finish_move(false);
        if let Some(lock) = self.save_block() {
            self.status = lock.geometry;
            return;
        }
        if let Some(item) = self.menu_items(r).into_iter().find(|i| i.op == op) {
            if let Some(why) = item.disabled {
                self.status = why;
                return;
            }
        } else {
            self.status = format!("Can't do \u{201c}{}\u{201d} on what's selected.", op.title());
            return;
        }
        // Whatever the menu said, a read-only feature is never changed.
        if let Some(why) = self.read_only_why(r) {
            self.status = why.into();
            return;
        }
        match op {
            Op::Circularize => self.circularize_selected(),
            Op::Square => self.square_op(r),
            Op::Extract => self.extract_op(r),
            Op::Rotate => return self.start_rotate(vec![r]),
            Op::Merge => return,
            Op::Split => {
                self.selected = Some(r);
                self.split_selected();
            }
            Op::Disconnect => {
                let n = if r.kind == Kind::Node { self.store.disconnect_node(r.id) } else { self.store.disconnect_way(r.id) };
                self.status = format!("Disconnected ({n})");
            }
            Op::Reverse => {
                match r.kind {
                    Kind::Way => self.store.reverse_way(r.id),
                    _ => {
                        if let Some(e) = self.store.cur.get(r) {
                            let mut e = e.clone();
                            *e.tags_mut() = crate::osm::store::reverse_tags_with(e.tags(), true);
                            self.store.commit("Reverse", vec![(r, Some(e))]);
                        }
                    }
                }
                self.status = "Reversed".into();
            }
            Op::Straighten => {
                self.status = match self.store.straighten_way(r.id) {
                    Ok(()) => "Straightened".into(),
                    Err(e) => e,
                };
            }
            Op::Move => {
                self.selected = Some(r);
                return self.start_move(r);
            }
            Op::Copy => {
                self.selected = Some(r);
                return self.copy_selected();
            }
            Op::SelectSame => return,
            Op::Delete => {
                if self.ask_delete(&[r], false) {
                    return;
                }
                self.store.delete(r);
                self.stack_after_delete(r);
                self.deselect();
                self.status = format!("Deleted {r}");
            }
        }
        self.after_history();
    }

    /// Opens the menu for what's under `p` (selecting it), or closes it.
    pub(super) fn open_menu(&mut self, p: Pos2, w: [f64; 2]) {
        let target = match self.pick(w) {
            Some(super::Hit::Node(id)) => Some(ERef::node(id)),
            Some(super::Hit::Segment(wid, _, _)) => Some(ERef::way(wid)),
            None => None,
        };
        if std::env::var_os("BRISK_DEBUG_MENU").is_some() {
            println!("MENU open on {target:?} at screen {p:?} world {w:?} back-to-screen {:?}", self.cam.to_screen(w, self.map_rect));
        }
        // On a multi-selection, the menu is for all of it.
        let multi = target.is_some_and(|t| self.multi.len() >= 2 && self.multi.contains(&t));
        self.menu = target.map(|t| Menu { at: p, target: t, view: (self.cam.center, self.cam.zoom), multi, opened: None });
        if !multi {
            self.selected = target;
        }
    }

    /// Draws the open menu; closes it when the map moves or after a pick.
    pub(super) fn draw_menu(&mut self, ctx: &egui::Context) {
        let Some(m) = &self.menu else { return };
        let still_selected = if m.multi { self.selected.is_none() && self.multi.contains(&m.target) } else { self.selected == Some(m.target) };
        // Points on the move change the map in every frame, and each change
        // has the items worked out again, which is slow for a long way.
        let moving = self.drag.is_some() || self.panning || self.moving.is_some();
        if moving || m.view != (self.cam.center, self.cam.zoom) || !still_selected || self.store.cur.get(m.target).is_none() {
            if std::env::var_os("BRISK_DEBUG_MENU").is_some() {
                println!("MENU closed: dragging {moving} / view moved {} / selection changed {}", m.view != (self.cam.center, self.cam.zoom), self.selected != Some(m.target));
            }
            self.menu = None;
            return;
        }
        let (at, target, multi) = (m.at, m.target, m.multi);
        let pass = ctx.cumulative_pass_nr();
        let first = *self.menu.as_mut().unwrap().opened.get_or_insert(pass) == pass;
        let items = if multi { self.multi_menu_items() } else { self.menu_items(target) };
        let mut run = None;
        let area = egui::Area::new(egui::Id::new("context_menu")).fixed_pos(at + vec2(4.0, 4.0)).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(170.0);
                for it in &items {
                    let text = RichText::new(it.op.title());
                    let b = egui::Button::new(text).shortcut_text(crate::keys(it.op.key())).frame(false).min_size(vec2(170.0, 24.0));
                    let r = ui.add_enabled(it.disabled.is_none(), b);
                    let r = match &it.disabled {
                        Some(why) => r.on_disabled_hover_text(why),
                        None => r.on_hover_text(crate::keys(it.tip)),
                    };
                    if r.clicked() {
                        run = Some(it.op);
                    }
                }
                if items.is_empty() {
                    ui.colored_label(Color32::GRAY, "Nothing to do here");
                }
            });
        });
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if let Some(op) = run {
            self.menu = None;
            if multi {
                self.run_multi_op(op);
            } else {
                self.run_op(op, target);
            }
        } else if esc || (!first && area.response.clicked_elsewhere()) {
            if std::env::var_os("BRISK_DEBUG_MENU").is_some() {
                println!("MENU closed: esc {esc} / clicked elsewhere");
            }
            self.menu = None;
        }
    }
}

#[cfg(test)]
mod menu_drag_tests {
    use crate::app::held_input::panel_harness::Window;
    use crate::app::*;
    use eframe::egui::{Event, PointerButton, Pos2};

    /// A selected building with its right-click menu open on its first
    /// corner, and where that corner is on screen.
    fn menu_open() -> (Window, Id, Pos2) {
        let mut app = test_app();
        let ids: Vec<Id> = [(-0.1, 51.5), (-0.0999, 51.5), (-0.0999, 51.50006), (-0.1, 51.50006)].iter().map(|&(x, y)| app.store.add_node(x, y, Tags::new())).collect();
        let way = app.store.start_way(ids[0], ids[1]);
        for &id in &[ids[2], ids[3], ids[0]] {
            app.store.append_to_way(way, id);
        }
        let mut w = Window::new(app);
        let n = &w.app.store.cur.nodes[&ids[0]];
        let p = w.app.cam.to_screen(crate::geo::project(n.lon, n.lat), w.map);
        let right = |pressed| Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Default::default() };
        w.frame(vec![Event::PointerMoved(p)]);
        w.frame(vec![right(true)]);
        w.frame(vec![right(false)]);
        w.frame(vec![]);
        assert!(w.app.menu.is_some(), "no menu");
        (w, ids[0], p)
    }

    fn drag(w: &mut Window, from: Pos2) {
        w.frame(vec![Event::PointerMoved(from)]);
        w.frame(vec![Window::button(from, true)]);
        for step in 1..4 {
            w.frame(vec![Event::PointerMoved(from - egui::vec2(20.0 * step as f32, 0.0))]);
        }
    }

    #[test]
    fn dragging_a_point_closes_the_menu() {
        let (mut w, node, p) = menu_open();
        // The menu opens below and right of the click, so the point is free.
        drag(&mut w, p);
        assert!(w.app.drag.as_ref().is_some_and(|d| d.node == node), "the point wasn't dragged");
        assert!(w.app.menu.is_none());
    }

    #[test]
    fn panning_by_dragging_closes_the_menu() {
        let (mut w, _, p) = menu_open();
        drag(&mut w, p - egui::vec2(150.0, 150.0));
        assert!(w.app.panning, "the map wasn't panned");
        assert!(w.app.menu.is_none());
    }

    #[test]
    fn moving_by_key_closes_the_menu() {
        let (mut w, node, _) = menu_open();
        w.app.start_move(ERef::node(node));
        w.frame(vec![]);
        assert!(w.app.moving.is_some());
        assert!(w.app.menu.is_none());
    }
}
