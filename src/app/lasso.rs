//! iD's lasso: hold Shift and drag on the map to draw a free shape. On
//! release the nodes inside it (points and vertices, as iD) join the
//! selection. With ⌥ (Alt) held as well, whole features wholly inside it
//! are added instead: points, and lines and areas with every node inside.
//! A lasso always adds to what is already selected, and the multi-selection
//! panel then edits them all. As with clicks, nothing is picked below zoom
//! 16, and hidden features are skipped.

use super::*;

/// The lasso being drawn, in Mercator metres.
#[derive(Default)]
pub(crate) struct Lasso {
    pts: Vec<[f64; 2]>,
}

/// Is `p` inside the polygon (even-odd rule; the ring needn't be closed)?
pub(super) fn point_in_polygon(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + n - 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
    }
    inside
}

/// The polygon's bounding box: (min, max).
pub(super) fn bbox(poly: &[[f64; 2]]) -> Option<([f64; 2], [f64; 2])> {
    let first = *poly.first()?;
    Some(poly.iter().fold((first, first), |(lo, hi), p| ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])))
}

/// The candidate nodes inside the polygon, by id.
pub(super) fn nodes_inside(poly: &[[f64; 2]], cands: &[(Id, [f64; 2])]) -> Vec<Id> {
    if poly.len() < 3 {
        return Vec::new();
    }
    let mut ids: Vec<Id> = cands.iter().filter(|(_, p)| point_in_polygon(*p, poly)).map(|(id, _)| *id).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Whole features inside: the inside nodes that belong to no way (points),
/// then the ways whose every node is inside. `parents` gives a node's ways,
/// `way_nodes` a way's nodes.
pub(super) fn features_inside<'a>(inside: &[Id], parents: impl Fn(Id) -> &'a [Id], way_nodes: impl Fn(Id) -> Option<&'a [Id]>) -> Vec<ERef> {
    let set: HashSet<Id> = inside.iter().copied().collect();
    let mut out: Vec<ERef> = inside.iter().filter(|id| parents(**id).is_empty()).map(|id| ERef::node(*id)).collect();
    let mut ways: Vec<Id> = inside.iter().flat_map(|id| parents(*id).iter().copied()).collect();
    ways.sort_unstable();
    ways.dedup();
    out.extend(
        ways.into_iter()
            .filter(|w| way_nodes(*w).is_some_and(|ns| !ns.is_empty() && ns.iter().all(|n| set.contains(n))))
            .map(ERef::way),
    );
    out
}

/// `sel` with `add` appended, leaving out what is already in it.
pub(super) fn merge(mut sel: Vec<ERef>, add: impl IntoIterator<Item = ERef>) -> Vec<ERef> {
    for r in add {
        if !sel.contains(&r) {
            sel.push(r);
        }
    }
    sel
}

/// Where row `y` crosses into and out of the polygon (even-odd, as
/// `point_in_polygon`), as pairs of x.
pub(super) fn fill_spans(poly: &[Pos2], y: f32) -> Vec<(f32, f32)> {
    let n = poly.len();
    let mut xs: Vec<f32> = (0..n)
        .filter_map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % n]);
            ((a.y > y) != (b.y > y)).then(|| a.x + (y - a.y) * (b.x - a.x) / (b.y - a.y))
        })
        .collect();
    xs.sort_by(f32::total_cmp);
    xs.as_chunks::<2>().0.iter().map(|[a, b]| (*a, *b)).collect()
}

impl App {
    /// Starts a lasso if Shift is held as a drag starts in Browse mode.
    pub(super) fn lasso_begin(&mut self, ctx: &egui::Context, start: Pos2, rect: Rect) -> bool {
        if !ctx.input(|i| i.modifiers.shift) || self.mode != Mode::Browse || self.plugins.iter().any(|p| p.placing()) {
            return false;
        }
        if self.cam.zoom < MIN_DRAG_ZOOM {
            self.status = "Zoom in to select with the lasso".into();
            return false;
        }
        self.lasso = Some(Lasso { pts: vec![self.cam.to_world(start, rect)] });
        true
    }

    /// Extends the lasso to the pointer; Esc drops it.
    pub(super) fn lasso_drag(&mut self, ctx: &egui::Context, p: Option<Pos2>, rect: Rect) {
        if self.lasso.is_none() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.lasso = None;
            return;
        }
        let (Some(p), Some(l)) = (p, self.lasso.as_mut()) else { return };
        // A point every few screen points is plenty, and keeps the fill cheap.
        if l.pts.last().is_none_or(|q| self.cam.to_screen(*q, rect).distance(p) >= 3.0) {
            l.pts.push(self.cam.to_world(p, rect));
        }
    }

    /// Ends the lasso: adds what is inside it to the selection.
    /// Finish the lasso at `release`, where the pointer was let go: the
    /// pointer may have moved since the last drag frame, so that corner is
    /// added before the lasso is read.
    pub(super) fn lasso_end(&mut self, ctx: &egui::Context, release: Option<Pos2>, rect: Rect) {
        let Some(mut l) = self.lasso.take() else { return };
        if let Some(p) = release {
            if l.pts.last().is_none_or(|q| self.cam.to_screen(*q, rect) != p) {
                l.pts.push(self.cam.to_world(p, rect));
            }
        }
        let Some((lo, hi)) = bbox(&l.pts).filter(|_| l.pts.len() >= 3) else { return };
        if self.cam.zoom < MIN_DRAG_ZOOM {
            return;
        }
        let whole = ctx.input(|i| i.modifiers.alt);
        let cands: Vec<(Id, [f64; 2])> = self.index.nodes_in_box(lo, hi).into_iter().filter(|(id, _)| self.node_editable(*id)).collect();
        let inside = nodes_inside(&l.pts, &cands);
        let found: Vec<ERef> = if whole {
            let store = &self.store;
            features_inside(&inside, |id| store.parent_ways(id), |w| store.cur.ways.get(&w).map(|w| w.nodes.as_slice()))
                .into_iter()
                .filter(|r| r.kind != Kind::Way || self.way_editable(r.id))
                .collect()
        } else {
            inside.into_iter().map(ERef::node).collect()
        };
        if found.is_empty() {
            self.status = if whole { "No whole feature inside the lasso" } else { "No nodes inside the lasso" }.into();
            return;
        }
        let before = self.selection().len();
        let sel = merge(self.selection(), found);
        let added = sel.len() - before;
        self.status = format!("Lasso added {added} to the selection ({} selected)", sel.len());
        self.set_selection(sel);
    }

    /// The lasso as iD draws it: a light fill with a dashed white outline.
    pub(super) fn draw_lasso(&self, painter: &egui::Painter, rect: Rect) {
        let Some(l) = &self.lasso else { return };
        let pts: Vec<Pos2> = l.pts.iter().map(|p| self.cam.to_screen(*p, rect)).chain(self.pointer_world.map(|w| self.cam.to_screen(w, rect))).collect();
        if pts.len() < 2 {
            return;
        }
        // egui only fills convex shapes, so the fill is drawn row by row.
        let (top, bottom) = pts.iter().fold((f32::MAX, f32::MIN), |(t, b), p| (t.min(p.y), b.max(p.y)));
        let mut mesh = egui::Mesh::default();
        let fill = Color32::from_black_alpha(50);
        let mut y = top.max(rect.top()).floor();
        while y < bottom.min(rect.bottom()) {
            for (a, b) in fill_spans(&pts, y + 0.5) {
                mesh.add_colored_rect(Rect::from_min_max(pos2(a, y), pos2(b, y + 1.0)), fill);
            }
            y += 1.0;
        }
        painter.add(mesh);
        let mut ring = pts.clone();
        ring.push(pts[0]);
        painter.add(egui::Shape::line(ring.clone(), Stroke::new(1.0_f32, Color32::from_black_alpha(90))));
        painter.extend(egui::Shape::dashed_line(&ring, Stroke::new(1.0_f32, Color32::WHITE), 5.0, 5.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: [[f64; 2]; 4] = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];

    #[test]
    fn point_in_square() {
        assert!(point_in_polygon([5.0, 5.0], &SQUARE));
        assert!(point_in_polygon([0.5, 9.5], &SQUARE));
        assert!(!point_in_polygon([-1.0, 5.0], &SQUARE));
        assert!(!point_in_polygon([5.0, 11.0], &SQUARE));
        assert!(!point_in_polygon([15.0, 5.0], &SQUARE));
    }

    #[test]
    fn point_in_concave_shape() {
        // A U: the notch between its arms is outside.
        let u = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [7.0, 10.0], [7.0, 3.0], [3.0, 3.0], [3.0, 10.0], [0.0, 10.0]];
        assert!(point_in_polygon([1.5, 8.0], &u));
        assert!(point_in_polygon([8.5, 8.0], &u));
        assert!(point_in_polygon([5.0, 1.0], &u));
        assert!(!point_in_polygon([5.0, 8.0], &u));
    }

    #[test]
    fn self_crossing_lasso_uses_even_odd() {
        // A figure of eight: both loops are inside, beyond them is not.
        let eight = [[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]];
        assert!(point_in_polygon([2.0, 5.0], &eight));
        assert!(point_in_polygon([8.0, 5.0], &eight));
        assert!(!point_in_polygon([5.0, 1.0], &eight));
    }

    #[test]
    fn box_of_polygon() {
        assert_eq!(bbox(&SQUARE), Some(([0.0, 0.0], [10.0, 10.0])));
        assert_eq!(bbox(&[]), None);
    }

    #[test]
    fn nodes_inside_the_lasso() {
        let cands = [(3, [5.0, 5.0]), (1, [1.0, 1.0]), (2, [20.0, 5.0]), (1, [1.0, 1.0])];
        assert_eq!(nodes_inside(&SQUARE, &cands), vec![1, 3]);
        // A click-sized lasso (fewer than three points) has no inside.
        assert!(nodes_inside(&SQUARE[..2], &cands).is_empty());
    }

    #[test]
    fn whole_features_need_every_node_inside() {
        // Way 10 is nodes 1-2 (both inside), way 11 is nodes 2-3 (3 outside),
        // node 4 is a point inside, node 5 a vertex of way 11 inside.
        let parents: HashMap<Id, Vec<Id>> = [(1, vec![10]), (2, vec![10, 11]), (3, vec![11]), (4, vec![]), (5, vec![11])].into();
        let ways: HashMap<Id, Vec<Id>> = [(10, vec![1, 2]), (11, vec![2, 5, 3])].into();
        let inside = [1, 2, 4, 5];
        let got = features_inside(&inside, |id| parents.get(&id).map_or(&[][..], |v| v.as_slice()), |w| ways.get(&w).map(|v| v.as_slice()));
        assert_eq!(got, vec![ERef::node(4), ERef::way(10)]);
    }

    #[test]
    fn closed_way_inside() {
        let parents: HashMap<Id, Vec<Id>> = [(1, vec![7]), (2, vec![7]), (3, vec![7])].into();
        let ways: HashMap<Id, Vec<Id>> = [(7, vec![1, 2, 3, 1])].into();
        let got = features_inside(&[1, 2, 3], |id| parents.get(&id).map_or(&[][..], |v| v.as_slice()), |w| ways.get(&w).map(|v| v.as_slice()));
        assert_eq!(got, vec![ERef::way(7)]);
    }

    #[test]
    fn lasso_adds_to_the_selection() {
        let sel = vec![ERef::way(1), ERef::node(2)];
        assert_eq!(merge(sel, [ERef::node(2), ERef::node(3)]), vec![ERef::way(1), ERef::node(2), ERef::node(3)]);
        assert_eq!(merge(Vec::new(), [ERef::node(3)]), vec![ERef::node(3)]);
    }

    #[test]
    fn fill_rows_match_the_inside_test() {
        let u = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [7.0, 10.0], [7.0, 3.0], [3.0, 3.0], [3.0, 10.0], [0.0, 10.0]];
        let screen: Vec<Pos2> = u.iter().map(|p| pos2(p[0] as f32, p[1] as f32)).collect();
        assert_eq!(fill_spans(&screen, 8.0), vec![(0.0, 3.0), (7.0, 10.0)]);
        assert_eq!(fill_spans(&screen, 1.0), vec![(0.0, 10.0)]);
        assert!(fill_spans(&screen, 12.0).is_empty());
    }
}
