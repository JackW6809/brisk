//! Imagery offset, as in iD's Background pane: nudge the background
//! imagery a few metres so it lines up with GPS traces or known features.
//!
//! Offsets are ground metres (east, north), kept per imagery source by
//! name. They only move the imagery as it is drawn; the data, the GPS
//! overlays and everything else stay put, and no tile is fetched again.

use std::collections::BTreeMap;

/// The largest offset, either way, in metres. Imagery is never this far out;
/// it keeps a typo in the text box from throwing it off the map.
pub const MAX_M: f64 = 1000.0;

/// Offsets by imagery source name, in metres east and north.
pub type Offsets = BTreeMap<String, [f64; 2]>;

/// Web Mercator metres for a ground offset at a latitude. Mercator
/// stretches both axes by 1 / cos(latitude), so 1 m of ground is 1 m of
/// Mercator at the equator and 2 m at 60 degrees.
pub fn metres_to_mercator(m: [f64; 2], lat: f64) -> [f64; 2] {
    let k = crate::geo::ground_factor(lat).max(1e-6);
    [m[0] / k, m[1] / k]
}

/// Ground metres of one arrow-button nudge at a zoom and latitude: half a
/// screen point, as iD, or five points with Shift.
pub fn nudge_step(zoom: f64, lat: f64, big: bool) -> f64 {
    let points = if big { 5.0 } else { 0.5 };
    let mercator_per_point = crate::geo::WORLD / (256.0 * 2f64.powf(zoom));
    points * mercator_per_point * crate::geo::ground_factor(lat)
}

/// Adds a nudge to an offset, kept in range. It is kept at full
/// precision: zoomed right in, far north, one nudge is only millimetres,
/// so rounding here would undo it. Only the text shown is rounded.
pub fn nudged(cur: [f64; 2], d: [f64; 2]) -> [f64; 2] {
    let f = |v: f64| v.clamp(-MAX_M, MAX_M);
    [f(cur[0] + d[0]), f(cur[1] + d[1])]
}

/// The offset as the text box shows it: "east, north" in metres.
pub fn format(m: [f64; 2]) -> String {
    let f = |v: f64| {
        let s = format!("{v:.3}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        if s == "-0" { "0".to_string() } else { s.to_string() }
    };
    format!("{}, {}", f(m[0]), f(m[1]))
}

/// Reads "east, north" in metres (a comma, spaces or both between them).
/// Out-of-range values are clamped; anything else unreadable is None.
pub fn parse(text: &str) -> Option<[f64; 2]> {
    let parts: Vec<f64> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f64>().ok().filter(|v| v.is_finite()))
        .collect::<Option<_>>()?;
    match parts[..] {
        [e, n] => Some(nudged([e, n], [0.0, 0.0])),
        _ => None,
    }
}

/// A short label for the map indicator, e.g. "1.5 m E, 0.5 m S".
pub fn label(m: [f64; 2]) -> String {
    let part = |v: f64, pos: &str, neg: &str| {
        let s = format!("{:.3}", v.abs());
        let s = s.trim_end_matches('0').trim_end_matches('.');
        format!("{s} m {}", if v < 0.0 { neg } else { pos })
    };
    format!("Imagery offset {}, {}", part(m[0], "E", "W"), part(m[1], "N", "S"))
}

/// True when the imagery is offset at all (more than a hair's breadth,
/// so float dust left by nudging back and forth doesn't count).
pub fn is_set(m: [f64; 2]) -> bool {
    m[0].abs() >= 1e-6 || m[1].abs() >= 1e-6
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::{project, unproject};

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn metres_at_the_equator_are_mercator_metres() {
        let m = metres_to_mercator([3.0, -2.0], 0.0);
        assert!(close(m[0], 3.0) && close(m[1], -2.0));
    }

    #[test]
    fn metres_stretch_with_latitude() {
        // cos 60 = 0.5: a metre of ground is two Mercator metres.
        let m = metres_to_mercator([1.0, 1.0], 60.0);
        assert!(close(m[0], 2.0) && close(m[1], 2.0));
        let m = metres_to_mercator([1.0, 0.0], -45.0);
        assert!(close(m[0], std::f64::consts::SQRT_2));
        // Northern England, about 52.7 N.
        let m = metres_to_mercator([10.0, 0.0], 52.7);
        assert!((m[0] - 16.50).abs() < 0.01);
    }

    #[test]
    fn mercator_offset_is_that_many_ground_metres() {
        // Shift a point 100 m north and 100 m east by the offset, then measure
        // it on the ground: about 100 m each way at any latitude.
        for lat in [0.0, 30.0, 52.7, 70.0, -40.0] {
            let p = project(5.0, lat);
            let d = metres_to_mercator([100.0, 100.0], lat);
            let (lon2, lat2) = unproject([p[0] + d[0], p[1] + d[1]]);
            let north = (lat2 - lat).to_radians() * 6_371_008.8;
            let east = (lon2 - 5.0).to_radians() * 6_371_008.8 * lat.to_radians().cos();
            assert!((north - 100.0).abs() < 0.5, "north {north} at {lat}");
            assert!((east - 100.0).abs() < 0.5, "east {east} at {lat}");
        }
    }

    #[test]
    fn nudge_is_half_a_point() {
        // z18 at the equator: 0.597 m a point, so 0.30 m a nudge.
        assert!((nudge_step(18.0, 0.0, false) - 0.2986).abs() < 0.001);
        // Shift is ten times that; one zoom out doubles it; 60 N halves it.
        assert!((nudge_step(18.0, 0.0, true) - 2.986).abs() < 0.01);
        assert!((nudge_step(17.0, 0.0, false) - 0.597).abs() < 0.001);
        assert!((nudge_step(18.0, 60.0, false) - 0.1493).abs() < 0.001);
    }

    #[test]
    fn nudges_add_up_and_stay_in_range() {
        let m = nudged([0.1, 0.0], [0.2, -0.3]);
        assert!((m[0] - 0.3).abs() < 1e-12 && (m[1] + 0.3).abs() < 1e-12);
        // Zoom 22 at 75 degrees: a nudge of about 5 mm still adds up.
        let step = nudge_step(22.0, 75.0, false);
        assert!(step < 0.01);
        let mut m = [0.0, 0.0];
        for _ in 0..10 {
            m = nudged(m, [step, 0.0]);
        }
        assert!((m[0] - 10.0 * step).abs() < 1e-9 && is_set(m));
        assert_eq!(nudged([999.0, 0.0], [5.0, 0.0]), [MAX_M, 0.0]);
    }

    #[test]
    fn text_box() {
        assert_eq!(format([0.0, 0.0]), "0, 0");
        assert_eq!(format([1.5, -0.25]), "1.5, -0.25");
        assert_eq!(format([-0.0004, 2.0]), "0, 2");
        assert_eq!(format([0.005, 0.0]), "0.005, 0");
        assert_eq!(parse("1.5, -0.25"), Some([1.5, -0.25]));
        assert_eq!(parse("  3   4 "), Some([3.0, 4.0]));
        assert_eq!(parse("3,4"), Some([3.0, 4.0]));
        assert_eq!(parse("5000, 0"), Some([MAX_M, 0.0]));
        assert_eq!(parse("1"), None);
        assert_eq!(parse("1, 2, 3"), None);
        assert_eq!(parse("a, b"), None);
        assert_eq!(parse("NaN, 0"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn indicator() {
        assert!(!is_set([0.0, 1e-9]));
        assert!(is_set([0.0, 0.004]));
        assert!(is_set([0.0, -0.3]));
        assert_eq!(label([1.5, -0.5]), "Imagery offset 1.5 m E, 0.5 m S");
        assert_eq!(label([-2.0, 0.0]), "Imagery offset 2 m W, 0 m N");
    }
}
