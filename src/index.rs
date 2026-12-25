//! Grid index for picking nodes and way segments under the pointer.

use crate::geo::project;
use crate::osm::{Id, Store};
use std::collections::HashMap;

const CELL: f64 = 40.0; // Mercator metres

#[derive(Default)]
pub struct SpatialIndex {
    nodes: HashMap<(i64, i64), Vec<Id>>,
    segs: HashMap<(i64, i64), Vec<(Id, u32)>>,
    pos: HashMap<Id, [f64; 2]>,
    pub revision: u64,
}

fn cell(p: [f64; 2]) -> (i64, i64) {
    ((p[0] / CELL).floor() as i64, (p[1] / CELL).floor() as i64)
}

/// What the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Node(Id),
    /// Way id, segment index (between nodes i and i+1), closest point.
    Segment(Id, u32, [f64; 2]),
}

impl SpatialIndex {
    pub fn rebuild(&mut self, store: &Store) {
        self.nodes.clear();
        self.segs.clear();
        self.pos.clear();
        for n in store.cur.nodes.values() {
            let p = project(n.lon, n.lat);
            // A node with no real position (NaN in the data) can't be
            // picked, and would put its segments in a cell far away.
            if !(p[0].is_finite() && p[1].is_finite()) {
                continue;
            }
            self.pos.insert(n.id, p);
            self.nodes.entry(cell(p)).or_default().push(n.id);
        }
        for w in store.cur.ways.values() {
            for (i, pair) in w.nodes.windows(2).enumerate() {
                let (Some(a), Some(b)) = (self.pos.get(&pair[0]), self.pos.get(&pair[1])) else { continue };
                for c in crate::geo::segment_cells(*a, *b, CELL) {
                    self.segs.entry(c).or_default().push((w.id, i as u32));
                }
            }
        }
        self.revision = store.revision;
    }

    pub fn node_pos(&self, id: Id) -> Option<[f64; 2]> {
        self.pos.get(&id).copied()
    }

    fn cells_around(p: [f64; 2], tol: f64) -> impl Iterator<Item = (i64, i64)> {
        let a = cell([p[0] - tol, p[1] - tol]);
        let b = cell([p[0] + tol, p[1] + tol]);
        (a.0..=b.0).flat_map(move |x| (a.1..=b.1).map(move |y| (x, y)))
    }

    /// Every node in the box from `min` to `max`, with its position.
    pub fn nodes_in_box(&self, min: [f64; 2], max: [f64; 2]) -> Vec<(Id, [f64; 2])> {
        let (a, b) = (cell(min), cell(max));
        let mut out = Vec::new();
        for x in a.0..=b.0 {
            for y in a.1..=b.1 {
                for &id in self.nodes.get(&(x, y)).into_iter().flatten() {
                    let q = self.pos[&id];
                    if q[0] >= min[0] && q[0] <= max[0] && q[1] >= min[1] && q[1] <= max[1] {
                        out.push((id, q));
                    }
                }
            }
        }
        out
    }

    /// Nearest node within `tol` metres, optionally filtered.
    pub fn nearest_node(&self, p: [f64; 2], tol: f64, filter: impl Fn(Id) -> bool) -> Option<Id> {
        let mut best: Option<(f64, Id)> = None;
        for c in Self::cells_around(p, tol) {
            for &id in self.nodes.get(&c).into_iter().flatten() {
                let q = self.pos[&id];
                let d = ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt();
                // The filter is asked last, of the few that could win: it
                // may be slow (matching presets), and this runs every frame.
                if d <= tol && best.is_none_or(|(bd, _)| d < bd) && filter(id) {
                    best = Some((d, id));
                }
            }
        }
        best.map(|b| b.1)
    }

    /// Nearest way segment within `tol` metres.
    pub fn nearest_segment(&self, store: &Store, p: [f64; 2], tol: f64, filter: impl Fn(Id) -> bool) -> Option<Hit> {
        self.nearest_segment_ranked(store, p, tol, filter, |_| 0)
    }

    /// Like [`Self::nearest_segment`], but among the segments within `tol`
    /// the way with the highest `priority` wins, and the nearest of those.
    /// With every priority equal it is the nearest segment, as before.
    pub fn nearest_segment_ranked(&self, store: &Store, p: [f64; 2], tol: f64, filter: impl Fn(Id) -> bool, priority: impl Fn(Id) -> i32) -> Option<Hit> {
        let mut best: Option<(i32, f64, Hit)> = None;
        for c in Self::cells_around(p, tol) {
            for &(wid, i) in self.segs.get(&c).into_iter().flatten() {
                if !filter(wid) {
                    continue;
                }
                let Some(w) = store.cur.ways.get(&wid) else { continue };
                let (Some(&na), Some(&nb)) = (w.nodes.get(i as usize), w.nodes.get(i as usize + 1)) else { continue };
                let (Some(a), Some(b)) = (self.pos.get(&na), self.pos.get(&nb)) else { continue };
                let (q, d) = closest_on_segment(p, *a, *b);
                if d <= tol {
                    let pr = priority(wid);
                    if best.is_none_or(|(bp, bd, _)| pr > bp || (pr == bp && d < bd)) {
                        best = Some((pr, d, Hit::Segment(wid, i, q)));
                    }
                }
            }
        }
        best.map(|b| b.2)
    }
}

pub fn closest_on_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> ([f64; 2], f64) {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let l2 = ab[0] * ab[0] + ab[1] * ab[1];
    let t = if l2 > 0.0 { (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let q = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    (q, ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm::{Entity, Graph, Node, Tags, Way};

    fn store(pts: &[(Id, f64, f64)], nodes: &[Id]) -> Store {
        let mut g = Graph::default();
        for &(id, lon, lat) in pts {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 1, version: 1, nodes: nodes.to_vec(), tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    #[test]
    fn nodes_in_a_box() {
        let s = store(&[(1, -2.0, 52.0), (2, -2.001, 52.0), (3, -1.99, 52.0)], &[1, 2, 3]);
        let mut idx = SpatialIndex::default();
        idx.rebuild(&s);
        let (a, b) = (project(-2.0015, 51.9995), project(-1.9995, 52.0005));
        let mut ids: Vec<Id> = idx.nodes_in_box(a, b).into_iter().map(|(id, _)| id).collect();
        ids.sort();
        assert_eq!(ids, vec![1, 2]);
    }

    #[test]
    fn long_diagonal_segment_is_cheap_and_pickable() {
        // About 60 km on the diagonal: its bounding box is ~2 million cells.
        let s = store(&[(1, -2.8, 52.4), (2, -2.0, 52.9)], &[1, 2]);
        let mut idx = SpatialIndex::default();
        idx.rebuild(&s);
        assert!(idx.segs.len() < 20_000, "{} cells", idx.segs.len());
        let mid = [(project(-2.8, 52.4)[0] + project(-2.0, 52.9)[0]) / 2.0, (project(-2.8, 52.4)[1] + project(-2.0, 52.9)[1]) / 2.0];
        for off in [-30.0, -5.0, 0.0, 7.0, 25.0] {
            let p = [mid[0] + off, mid[1] - off];
            assert!(matches!(idx.nearest_segment(&s, p, 50.0, |_| true), Some(Hit::Segment(1, 0, _))), "offset {off}");
        }
    }

    #[test]
    fn a_higher_priority_way_wins_within_the_tolerance() {
        // Ways 1 and 2 run side by side, 2 a little further from the pointer.
        let mut g = Graph::default();
        for (id, lat) in [(1, 52.0), (2, 52.0), (3, 52.00002), (4, 52.00002)] {
            let lon = if id % 2 == 1 { -2.0 } else { -1.999 };
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 1, version: 1, nodes: vec![1, 2], tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 2, version: 1, nodes: vec![3, 4], tags: Tags::new() }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let mut idx = SpatialIndex::default();
        idx.rebuild(&s);
        let p = project(-1.9995, 52.0);
        let way = |h: Option<Hit>| match h {
            Some(Hit::Segment(w, ..)) => w,
            _ => 0,
        };
        assert_eq!(way(idx.nearest_segment(&s, p, 10.0, |_| true)), 1, "the nearest, with no priorities");
        assert_eq!(way(idx.nearest_segment_ranked(&s, p, 10.0, |_| true, |_| 0)), 1, "equal priorities change nothing");
        assert_eq!(way(idx.nearest_segment_ranked(&s, p, 10.0, |_| true, |w| if w == 2 { 10 } else { 0 })), 2, "the higher priority wins");
        // Out of tolerance it can't win.
        assert_eq!(way(idx.nearest_segment_ranked(&s, project(-1.9995, 52.0), 0.5, |_| true, |w| if w == 2 { 10 } else { 0 })), 1);
    }

    #[test]
    fn nan_node_is_skipped() {
        let s = store(&[(1, -2.45, 52.68), (2, f64::NAN, 52.68), (3, -2.44, f64::NAN), (4, -2.449, 52.681)], &[1, 2, 3, 4]);
        let mut idx = SpatialIndex::default();
        idx.rebuild(&s);
        assert!(idx.node_pos(2).is_none() && idx.node_pos(3).is_none());
        assert!(idx.segs.len() < 100);
    }
}
