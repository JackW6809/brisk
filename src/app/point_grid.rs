//! A coarse grid over the loaded pins, icon vertices and named areas, so a
//! frame only looks at the points near the view, not every loaded one.

use super::*;
use std::collections::HashMap;

/// Cell size in Mercator metres.
const CELL: f64 = 400.0;

/// Indices into one of the point lists, by the cell their point is in.
#[derive(Default)]
pub(crate) struct Grid {
    cells: HashMap<(i32, i32), Vec<u32>>,
}

fn cell_of(p: [f64; 2]) -> (i32, i32) {
    ((p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32)
}

impl Grid {
    /// Grids the points (index, position); an index with no position is left out.
    pub(crate) fn build(points: impl Iterator<Item = (usize, Option<[f64; 2]>)>) -> Grid {
        let mut cells: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        for (i, p) in points {
            if let Some(p) = p {
                cells.entry(cell_of(p)).or_default().push(i as u32);
            }
        }
        Grid { cells }
    }

    /// The indices of the points in the cells that meet `b` (min x, min y,
    /// max x, max y), ascending. Some may lie just outside `b`: callers still
    /// test each point.
    pub(crate) fn query(&self, b: [f64; 4]) -> Vec<usize> {
        let (x0, y0) = cell_of([b[0], b[1]]);
        let (x1, y1) = cell_of([b[2], b[3]]);
        let mut out = Vec::new();
        // A view far wider than the data: walk the cells that exist.
        if (x1 as i64 - x0 as i64 + 1) * (y1 as i64 - y0 as i64 + 1) > self.cells.len() as i64 {
            for (&(x, y), v) in &self.cells {
                if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                    out.extend(v.iter().map(|i| *i as usize));
                }
            }
        } else {
            for x in x0..=x1 {
                for y in y0..=y1 {
                    if let Some(v) = self.cells.get(&(x, y)) {
                        out.extend(v.iter().map(|i| *i as usize));
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }
}

/// The grids, with what they were built for.
#[derive(Default)]
pub(crate) struct PointGrids {
    /// (store revision, `points_gen`) at the build.
    key: Option<(u64, u64)>,
    pois: Grid,
    vertices: Grid,
    areas: Grid,
}

impl App {
    /// Brings the grids up to date: they change with the point lists or when
    /// the store does (a dragged node moves every frame, and bumps the revision).
    fn point_grids(&self) -> std::cell::RefMut<'_, PointGrids> {
        let mut g = self.point_grids.borrow_mut();
        let key = (self.store.revision, self.points_gen);
        if g.key != Some(key) {
            let pos = |id: &Id| self.node_world(*id);
            g.pois = Grid::build(self.pois.iter().enumerate().map(|(i, (id, _))| (i, pos(id))));
            g.vertices = Grid::build(self.icon_vertices.iter().enumerate().map(|(i, (id, _))| (i, pos(id))));
            g.areas = Grid::build(self.area_labels.iter().enumerate().map(|(i, (_, c, _))| (i, Some(*c))));
            g.key = Some(key);
        }
        g
    }

    /// The view (`rect` plus `margin` points) in world metres.
    fn view_bounds(&self, rect: Rect, margin: f32) -> [f64; 4] {
        let r = rect.expand(margin);
        let (a, b) = (self.cam.to_world(r.left_top(), rect), self.cam.to_world(r.right_bottom(), rect));
        [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
    }

    /// Indices into `pois` of the pins near the view, ascending.
    pub(crate) fn pois_in_view(&self, rect: Rect, margin: f32) -> Vec<usize> {
        self.point_grids().pois.query(self.view_bounds(rect, margin))
    }

    /// Indices into `pois` of the pins near a world point (within `reach` pixels).
    pub(crate) fn pois_near(&self, w: [f64; 2], reach: f64) -> Vec<usize> {
        let m = reach / self.cam.scale();
        self.point_grids().pois.query([w[0] - m, w[1] - m, w[0] + m, w[1] + m])
    }

    /// Indices into `icon_vertices` of the vertices near the view, ascending.
    pub(crate) fn icon_vertices_in_view(&self, rect: Rect, margin: f32) -> Vec<usize> {
        self.point_grids().vertices.query(self.view_bounds(rect, margin))
    }

    /// Indices into `area_labels` of the named areas near the view, ascending.
    pub(crate) fn area_labels_in_view(&self, rect: Rect, margin: f32) -> Vec<usize> {
        self.point_grids().areas.query(self.view_bounds(rect, margin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(pts: &[Option<[f64; 2]>]) -> Grid {
        Grid::build(pts.iter().copied().enumerate())
    }

    #[test]
    fn query_is_sorted_and_includes_edges() {
        let g = grid(&[Some([5000.0, 5000.0]), Some([10.0, 10.0]), Some([399.0, 399.0]), Some([-10.0, -10.0]), Some([400.0, 0.0]), None]);
        // A box with a point exactly on its edge keeps it.
        assert_eq!(g.query([0.0, 0.0, 400.0, 400.0]), vec![1, 2, 4]);
        // Whole cells come back, so a point just outside the box can too.
        assert_eq!(g.query([-20.0, -20.0, 20.0, 20.0]), vec![1, 2, 3]);
        // Everything, in index order; the point with no position is never returned.
        assert_eq!(g.query([-1e6, -1e6, 1e6, 1e6]), vec![0, 1, 2, 3, 4]);
        assert!(g.query([100000.0, 100000.0, 100001.0, 100001.0]).is_empty());
    }

    #[test]
    fn rebuilt_grid_forgets_old_points() {
        let a = grid(&[Some([0.0, 0.0])]);
        assert_eq!(a.query([-1.0, -1.0, 1.0, 1.0]), vec![0]);
        let b = grid(&[Some([9000.0, 9000.0])]);
        assert!(b.query([-1.0, -1.0, 1.0, 1.0]).is_empty());
    }
}
