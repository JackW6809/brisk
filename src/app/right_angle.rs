//! JOSM-style angle snapping while drawing: hold Shift and the next
//! segment snaps to the previous one's direction, a right turn either way,
//! or straight back. The geometry is in Mercator metres, as the map is.
//!
//! The first segment has no previous one, so Shift does nothing then (JOSM
//! doesn't snap to north/east there either). A node under the mouse wins
//! over the snap, and so does a way under the mouse (the line then joins
//! that way where the mouse is, as without Shift).

use super::*;

/// Snaps `mouse` so the segment `corner`→result makes a turn of 0°
/// (straight on), 90° (left or right) or 180° (straight back) from
/// `prev`→`corner`. The length follows the mouse projected on that
/// direction. Returns the point and the turn in degrees (0, 90, 180 or
/// 270 for a right turn); `None` when `prev` and `corner` coincide or the
/// mouse is on the corner.
pub(super) fn snap_right_angle(prev: [f64; 2], corner: [f64; 2], mouse: [f64; 2]) -> Option<([f64; 2], f64)> {
    let d = [corner[0] - prev[0], corner[1] - prev[1]];
    let len = d[0].hypot(d[1]);
    let m = [mouse[0] - corner[0], mouse[1] - corner[1]];
    if len < 1e-9 || m[0].hypot(m[1]) < 1e-9 {
        return None;
    }
    let u = [d[0] / len, d[1] / len];
    // Straight on, left (counter-clockwise), back, right; the nearest
    // direction is the one the mouse vector points furthest along.
    let dirs = [(u, 0.0), ([-u[1], u[0]], 90.0), ([-u[0], -u[1]], 180.0), ([u[1], -u[0]], 270.0)];
    let (dir, turn, t) = dirs
        .iter()
        .map(|&(v, a)| (v, a, m[0] * v[0] + m[1] * v[1]))
        .max_by(|a, b| a.2.total_cmp(&b.2))?;
    Some(([corner[0] + dir[0] * t, corner[1] + dir[1] * t], turn))
}

/// The part of the ray `start + dir * t`, t in 0..=len, inside `r`, as a
/// t range (Liang-Barsky); None when none of it is.
pub(super) fn clip_ray(start: Pos2, dir: egui::Vec2, len: f32, r: Rect) -> Option<(f32, f32)> {
    let (mut t0, mut t1) = (0.0_f32, len);
    for (p, q) in [(-dir.x, start.x - r.min.x), (dir.x, r.max.x - start.x), (-dir.y, start.y - r.min.y), (dir.y, r.max.y - start.y)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

/// The dashes (5 px on, 4 off) of the ray `start + dir * t` between t =
/// `from` and `to`, on the pattern that starts at `start` so they don't crawl
/// as the view moves. In f64, so they still step when `start` is very far off
/// screen (an f32 `t` near 3e8 stops changing when 9 is added), and never
/// more than the clipped length needs.
pub(super) fn dashes(start: Pos2, dir: egui::Vec2, from: f32, to: f32) -> Vec<(Pos2, Pos2)> {
    let (sx, sy, dx, dy) = (start.x as f64, start.y as f64, dir.x as f64, dir.y as f64);
    let (from, to) = (from as f64, to as f64);
    let at = |t: f64| Pos2::new((sx + dx * t) as f32, (sy + dy * t) as f32);
    let first = (from / 9.0).floor();
    let count = (((to - first * 9.0) / 9.0).ceil().max(0.0) as usize).min(10_000);
    (0..count)
        .filter_map(|k| {
            let a = (first + k as f64) * 9.0;
            let b = (a + 5.0).min(to);
            (a < to && b > a).then(|| (at(a.max(from)), at(b)))
        })
        .collect()
}

impl App {
    /// While drawing with Shift held: the snapped point for the mouse at
    /// `w` and the turn used, or `None` when nothing snaps (not drawing,
    /// no previous segment, or a node or way is under the mouse).
    pub(super) fn right_angle_snap(&self, w: [f64; 2], shift: bool) -> Option<([f64; 2], f64)> {
        let Mode::DrawLine { way: Some(wid), last: Some(last), .. } = self.mode else { return None };
        // Below the editing zoom nothing is picked, and the tolerance box the
        // node and way lookups walk grows huge, so don't snap at all.
        if !shift || self.cam.zoom < MIN_DRAG_ZOOM {
            return None;
        }
        let nodes = &self.store.cur.ways.get(&wid)?.nodes;
        let prev = *nodes.iter().rev().nth(1)?;
        if nodes.last() != Some(&last) {
            return None;
        }
        let tol = self.tol();
        if self.index.nearest_node(w, tol, |id| self.node_snappable(id) && super::line_may_use(&self.presets, &self.store, id) || nodes.contains(&id)).is_some()
            || self.index.nearest_segment(&self.store, w, tol, |x| x != wid && self.way_snappable(x)).is_some()
        {
            return None;
        }
        snap_right_angle(self.node_world(prev)?, self.node_world(last)?, w)
    }

    /// The guide for the current snap: a dashed line along the direction
    /// and a small right-angle mark at the corner.
    pub(super) fn draw_right_angle_guide(&self, painter: &egui::Painter, rect: Rect) {
        let shift = painter.ctx().input(|i| i.modifiers.shift);
        let (Some(w), Mode::DrawLine { last: Some(last), .. }) = (self.pointer_world, self.mode) else { return };
        let Some((p, turn)) = self.right_angle_snap(w, shift) else { return };
        let Some(c) = self.node_world(last) else { return };
        let (cs, ps) = (self.cam.to_screen(c, rect), self.cam.to_screen(p, rect));
        let v = ps - cs;
        let len = v.length();
        if len < 1.0 {
            return;
        }
        let col = Color32::from_rgba_unmultiplied(255, 255, 255, 170);
        let stroke = Stroke::new(1.0_f32, col);
        // Dashed guide, extended a little past the mouse.
        let dir = v / len;
        let total = len + 24.0;
        // Only the part on screen: the corner can be far off it, and dashes
        // along the hidden part would cost a lot for nothing.
        let Some((from, to)) = clip_ray(cs, dir, total, rect.expand(4.0)) else { return };
        for (a, b) in dashes(cs, dir, from, to) {
            painter.line_segment([a, b], stroke);
        }
        if turn == 90.0 || turn == 270.0 {
            // The right-angle mark sits between the new segment and the old one.
            let Mode::DrawLine { way: Some(wid), .. } = self.mode else { return };
            let Some(prev) = self.store.cur.ways.get(&wid).and_then(|x| x.nodes.iter().rev().nth(1).copied()).and_then(|n| self.node_world(n)) else { return };
            let back = self.cam.to_screen(prev, rect) - cs;
            if back.length() < 1.0 {
                return;
            }
            let b = back / back.length();
            let s = 9.0_f32.min(len * 0.5).min(back.length() * 0.5);
            let (p1, p2, p3) = (cs + b * s, cs + b * s + dir * s, cs + dir * s);
            painter.add(egui::Shape::line(vec![p1, p2, p3], stroke));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f64; 2], b: [f64; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9
    }

    #[test]
    fn left_turn() {
        let (p, a) = snap_right_angle([0.0, 0.0], [10.0, 0.0], [11.0, 5.0]).unwrap();
        assert!(near(p, [10.0, 5.0]));
        assert_eq!(a, 90.0);
    }

    #[test]
    fn right_turn() {
        let (p, a) = snap_right_angle([0.0, 0.0], [10.0, 0.0], [12.0, -7.0]).unwrap();
        assert!(near(p, [10.0, -7.0]));
        assert_eq!(a, 270.0);
    }

    #[test]
    fn straight_on() {
        let (p, a) = snap_right_angle([0.0, 0.0], [10.0, 0.0], [20.0, 2.0]).unwrap();
        assert!(near(p, [20.0, 0.0]));
        assert_eq!(a, 0.0);
    }

    #[test]
    fn straight_back() {
        let (p, a) = snap_right_angle([0.0, 0.0], [10.0, 0.0], [4.0, 1.0]).unwrap();
        assert!(near(p, [4.0, 0.0]));
        assert_eq!(a, 180.0);
    }

    #[test]
    fn nearest_direction_wins() {
        // 40 degrees off straight on: still straight on; 50 degrees: a left turn.
        let r = 10.0_f64;
        let (_, a) = snap_right_angle([0.0, 0.0], [1.0, 0.0], [1.0 + r * 40f64.to_radians().cos(), r * 40f64.to_radians().sin()]).unwrap();
        assert_eq!(a, 0.0);
        let (_, a) = snap_right_angle([0.0, 0.0], [1.0, 0.0], [1.0 + r * 50f64.to_radians().cos(), r * 50f64.to_radians().sin()]).unwrap();
        assert_eq!(a, 90.0);
    }

    #[test]
    fn works_on_a_diagonal() {
        let (p, a) = snap_right_angle([0.0, 0.0], [5.0, 5.0], [3.0, 9.0]).unwrap();
        assert_eq!(a, 90.0);
        // Perpendicular to (1,1) from (5,5): along (-1,1).
        assert!(((p[0] - 5.0) + (p[1] - 5.0)).abs() < 1e-9);
        assert!(p[1] > 5.0);
    }

    #[test]
    fn the_guide_is_clipped_to_the_view() {
        let r = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(100.0, 100.0));
        let right = egui::vec2(1.0, 0.0);
        // Starting far off to the left: only the on-screen stretch is drawn.
        assert_eq!(clip_ray(Pos2::new(-1e6, 50.0), right, 2e6, r), Some((1e6, 1e6 + 100.0)));
        // Inside: from the start to the edge.
        assert_eq!(clip_ray(Pos2::new(10.0, 50.0), right, 50.0, r), Some((0.0, 50.0)));
        // Passing above the view, or ending before it: nothing.
        assert_eq!(clip_ray(Pos2::new(-50.0, -10.0), right, 500.0, r), None);
        assert_eq!(clip_ray(Pos2::new(-500.0, 50.0), right, 100.0, r), None);
    }

    #[test]
    fn dashes_step_even_far_from_the_corner() {
        let right = egui::vec2(1.0, 0.0);
        // Near: 0..20 gives dashes at 0-5, 9-14 and 18-20.
        let d = dashes(Pos2::new(0.0, 0.0), right, 0.0, 20.0);
        assert_eq!(d.len(), 3);
        assert_eq!(d[1], (Pos2::new(9.0, 0.0), Pos2::new(14.0, 0.0)));
        // Far: the clipped stretch starts 3.2e8 px from the corner, where an
        // f32 counter would stop moving. About 100 px gives about 11 dashes.
        let d = dashes(Pos2::new(-321_519_040.0, 50.0), right, 321_519_040.0, 321_519_140.0);
        assert!((10..=13).contains(&d.len()), "{}", d.len());
        assert!(d.iter().all(|(a, b)| a.x >= -1.0 && b.x <= 101.0));
    }

    #[test]
    fn degenerate_inputs_do_not_snap() {
        assert!(snap_right_angle([3.0, 3.0], [3.0, 3.0], [9.0, 9.0]).is_none());
        assert!(snap_right_angle([0.0, 0.0], [3.0, 3.0], [3.0, 3.0]).is_none());
    }
}
