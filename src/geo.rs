//! Web Mercator projection and the map camera.
//!
//! World positions are Web Mercator metres (EPSG:3857) as f64. The GPU gets
//! f32 offsets from a fixed origin near the data, which keeps millimetre
//! precision at any zoom.

use eframe::egui::{pos2, Pos2, Rect, Vec2};

pub const R: f64 = 6_378_137.0;
pub const WORLD: f64 = 2.0 * std::f64::consts::PI * R;
pub const MAX_LAT: f64 = 85.051_128_78;

pub fn project(lon: f64, lat: f64) -> [f64; 2] {
    let lat = lat.clamp(-MAX_LAT, MAX_LAT);
    let x = R * lon.to_radians();
    let y = R * (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln();
    [x, y]
}

/// The grid cells (of `size` Mercator metres) a segment passes through.
/// A long segment (a ferry line, a way whose far nodes came with the
/// tile) is walked in half-cell steps: filling its whole bounding box
/// would take millions of cells for a diagonal of a few tens of
/// kilometres.
pub fn segment_cells(a: [f64; 2], b: [f64; 2], size: f64) -> Vec<(i64, i64)> {
    let cell = |p: [f64; 2]| ((p[0] / size).floor() as i64, (p[1] / size).floor() as i64);
    let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    let steps = (len / (size * 0.5)).ceil().max(1.0) as usize;
    let mut out = Vec::new();
    let mut prev = cell(a);
    for k in 1..=steps {
        let t = k as f64 / steps as f64;
        let c = cell([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
        // Two points under a cell apart: the piece between them lies in
        // the (at most 2x2) block of cells spanning theirs.
        for cx in prev.0.min(c.0)..=prev.0.max(c.0) {
            for cy in prev.1.min(c.1)..=prev.1.max(c.1) {
                out.push((cx, cy));
            }
        }
        prev = c;
    }
    out.sort_unstable();
    out.dedup();
    out
}

pub fn unproject(p: [f64; 2]) -> (f64, f64) {
    let lon = (p[0] / R).to_degrees();
    let lat = (2.0 * (p[1] / R).exp().atan() - std::f64::consts::FRAC_PI_2).to_degrees();
    (lon, lat)
}

/// Ground metres per Mercator metre at a latitude.
pub fn ground_factor(lat: f64) -> f64 {
    lat.to_radians().cos()
}

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// Mercator metres at the centre of the view.
    pub center: [f64; 2],
    /// Slippy-map zoom (fractional); a 256-point tile at this zoom.
    pub zoom: f64,
}

impl Camera {
    pub fn new(lon: f64, lat: f64, zoom: f64) -> Self {
        Self { center: project(lon, lat), zoom }
    }

    /// Screen points per Mercator metre.
    pub fn scale(&self) -> f64 {
        256.0 * 2f64.powf(self.zoom) / WORLD
    }

    pub fn to_screen(&self, p: [f64; 2], rect: Rect) -> Pos2 {
        let s = self.scale();
        let c = rect.center();
        pos2(
            c.x + ((p[0] - self.center[0]) * s) as f32,
            c.y - ((p[1] - self.center[1]) * s) as f32,
        )
    }

    pub fn to_world(&self, q: Pos2, rect: Rect) -> [f64; 2] {
        let s = self.scale();
        let c = rect.center();
        [
            self.center[0] + (q.x - c.x) as f64 / s,
            self.center[1] - (q.y - c.y) as f64 / s,
        ]
    }

    pub fn pan_points(&mut self, delta: Vec2) {
        let s = self.scale();
        self.center[0] -= delta.x as f64 / s;
        self.center[1] += delta.y as f64 / s;
    }

    /// Zoom by `factor`, keeping the world point under `anchor` fixed.
    pub fn zoom_at(&mut self, anchor: Pos2, rect: Rect, factor: f64) {
        let before = self.to_world(anchor, rect);
        self.zoom = (self.zoom + factor.log2()).clamp(2.0, 22.0);
        let after = self.to_world(anchor, rect);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }

    /// (min_lon, min_lat, max_lon, max_lat) of the view.
    pub fn bbox(&self, rect: Rect) -> (f64, f64, f64, f64) {
        let a = unproject(self.to_world(rect.left_bottom(), rect));
        let b = unproject(self.to_world(rect.right_top(), rect));
        (a.0, a.1, b.0, b.1)
    }
}

/// Slippy tile x/y containing lon/lat at integer zoom z.
pub fn lonlat_to_tile(lon: f64, lat: f64, z: u32) -> (u32, u32) {
    let n = 2f64.powi(z as i32);
    let p = project(lon, lat);
    let x = ((p[0] / WORLD + 0.5) * n).floor().clamp(0.0, n - 1.0);
    let y = ((0.5 - p[1] / WORLD) * n).floor().clamp(0.0, n - 1.0);
    (x as u32, y as u32)
}

/// Mercator bounds [min_x, min_y, max_x, max_y] of tile (z, x, y).
pub fn tile_bounds(z: u32, x: u32, y: u32) -> [f64; 4] {
    let n = 2f64.powi(z as i32);
    let size = WORLD / n;
    let min_x = -WORLD / 2.0 + x as f64 * size;
    let max_y = WORLD / 2.0 - y as f64 * size;
    [min_x, max_y - size, min_x + size, max_y]
}

/// lon/lat bbox (min_lon, min_lat, max_lon, max_lat) of tile (z, x, y).
pub fn tile_lonlat_bbox(z: u32, x: u32, y: u32) -> (f64, f64, f64, f64) {
    let b = tile_bounds(z, x, y);
    let a = unproject([b[0], b[1]]);
    let c = unproject([b[2], b[3]]);
    (a.0, a.1, c.0, c.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let p = project(-2.45, 52.68);
        let (lon, lat) = unproject(p);
        assert!((lon + 2.45).abs() < 1e-9 && (lat - 52.68).abs() < 1e-9);
    }

    #[test]
    fn tiles_cover_point() {
        let (x, y) = lonlat_to_tile(-2.45, 52.68, 16);
        let (a, b, c, d) = tile_lonlat_bbox(16, x, y);
        assert!(a <= -2.45 && c >= -2.45 && b <= 52.68 && d >= 52.68);
    }
}
