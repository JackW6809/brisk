//! The Measurement panel's maths, as in iD's: length, area, perimeter, node
//! count and centroid of the selection, on a sphere (the mean Earth radius),
//! plus metric and imperial text for them.
//!
//! Pure functions: the app turns the selection into [`Part`]s and shows the
//! [`Report`].

use std::collections::HashSet;

/// Mean Earth radius in metres (IUGG), for great-circle maths.
pub const EARTH_R: f64 = 6_371_008.8;

/// What one selected feature is, for measuring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A node nothing uses.
    Point,
    /// A node in a line or area.
    Vertex,
    Line,
    /// A closed way that is an area; its points repeat the first at the end.
    Area,
    /// A relation: its members' nodes and lines.
    Relation,
}

/// One selected feature: its shape and its (node id, lon, lat) points.
#[derive(Clone, Debug)]
pub struct Part {
    pub shape: Shape,
    pub points: Vec<(i64, f64, f64)>,
    /// Lines to add to the length when the shape is a relation: each
    /// member way's points.
    pub lines: Vec<Vec<(f64, f64)>>,
}

impl Part {
    pub fn new(shape: Shape, points: Vec<(i64, f64, f64)>) -> Self {
        Self { shape, points, lines: Vec::new() }
    }
}

/// What the panel shows. A `None` is a row left out.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub label: String,
    pub length_m: Option<f64>,
    pub area_m2: Option<f64>,
    pub perimeter_m: Option<f64>,
    /// Distinct nodes.
    pub nodes: usize,
    /// (lat, lon).
    pub centroid: Option<(f64, f64)>,
}

/// Great-circle distance in metres between (lon, lat) points in degrees.
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (p1, p2) = (a.1.to_radians(), b.1.to_radians());
    let dl = (b.0 - a.0).to_radians();
    let dp = p2 - p1;
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * EARTH_R * h.sqrt().min(1.0).asin()
}

/// Length of a line through (lon, lat) points, in metres.
pub fn length_m(pts: &[(f64, f64)]) -> f64 {
    pts.windows(2).map(|w| distance_m(w[0], w[1])).sum()
}

/// Area of a ring on the sphere, in square metres (either winding; the
/// closing point may repeat the first or be left out).
pub fn ring_area_m2(ring: &[(f64, f64)]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let n = ring.len();
    let mut sum = 0.0;
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        let mut dl = (b.0 - a.0).to_radians();
        // Take the short way round across the antimeridian.
        if dl > std::f64::consts::PI {
            dl -= 2.0 * std::f64::consts::PI;
        } else if dl < -std::f64::consts::PI {
            dl += 2.0 * std::f64::consts::PI;
        }
        sum += dl * (2.0 + a.1.to_radians().sin() + b.1.to_radians().sin());
    }
    (sum * EARTH_R * EARTH_R / 2.0).abs()
}

/// The mean of points on the sphere, as (lat, lon).
pub fn mean_point(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    if pts.is_empty() {
        return None;
    }
    let (mut x, mut y, mut z) = (0.0, 0.0, 0.0);
    for (lon, lat) in pts {
        let (lo, la) = (lon.to_radians(), lat.to_radians());
        x += la.cos() * lo.cos();
        y += la.cos() * lo.sin();
        z += la.sin();
    }
    let n = pts.len() as f64;
    let (x, y, z) = (x / n, y / n, z / n);
    if x.abs() + y.abs() + z.abs() < 1e-12 {
        return None;
    }
    Some((z.atan2((x * x + y * y).sqrt()).to_degrees(), y.atan2(x).to_degrees()))
}

/// The middle of a line: each segment's midpoint, weighted by its length.
pub fn line_centroid(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    let total = length_m(pts);
    if pts.len() < 2 || total <= 0.0 {
        return mean_point(pts);
    }
    let (mut x, mut y) = (0.0, 0.0);
    let lon0 = pts[0].0;
    for w in pts.windows(2) {
        let l = distance_m(w[0], w[1]);
        x += l * wrap(w[0].0 - lon0 + wrap(w[1].0 - w[0].0) / 2.0);
        y += l * (w[0].1 + w[1].1) / 2.0;
    }
    Some((y / total, lon0 + x / total))
}

fn wrap(d: f64) -> f64 {
    (d + 180.0).rem_euclid(360.0) - 180.0
}

/// The middle of an area: the polygon's centre of mass in a local flat
/// frame (fine at the sizes of OSM features). A flat ring falls back to the
/// mean of its points.
pub fn ring_centroid(ring: &[(f64, f64)]) -> Option<(f64, f64)> {
    let mut r: Vec<(f64, f64)> = ring.to_vec();
    if r.len() > 1 && r.first() == r.last() {
        r.pop();
    }
    if r.len() < 3 {
        return mean_point(&r);
    }
    let (lon0, lat0) = r[0];
    let k = lat0.to_radians().cos().max(1e-6);
    let flat: Vec<(f64, f64)> = r.iter().map(|p| (wrap(p.0 - lon0) * k, p.1 - lat0)).collect();
    let (mut a2, mut cx, mut cy) = (0.0, 0.0, 0.0);
    for i in 0..flat.len() {
        let (p, q) = (flat[i], flat[(i + 1) % flat.len()]);
        let cross = p.0 * q.1 - q.0 * p.1;
        a2 += cross;
        cx += (p.0 + q.0) * cross;
        cy += (p.1 + q.1) * cross;
    }
    if a2.abs() < 1e-18 {
        return mean_point(&r);
    }
    Some((lat0 + cy / (3.0 * a2), lon0 + cx / (3.0 * a2) / k))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Measures the selection: a single feature, or totals over several.
pub fn measure(parts: &[Part]) -> Report {
    let mut ids = HashSet::new();
    let (mut length, mut area, mut perimeter) = (None::<f64>, None::<f64>, None::<f64>);
    let mut all: Vec<(f64, f64)> = Vec::new();
    for p in parts {
        let pts: Vec<(f64, f64)> = p.points.iter().map(|q| (q.1, q.2)).collect();
        for q in &p.points {
            if ids.insert(q.0) {
                all.push((q.1, q.2));
            }
        }
        match p.shape {
            Shape::Line => *length.get_or_insert(0.0) += length_m(&pts),
            Shape::Area => {
                *area.get_or_insert(0.0) += ring_area_m2(&pts);
                *perimeter.get_or_insert(0.0) += length_m(&closed(&pts));
            }
            Shape::Relation => {
                if !p.lines.is_empty() {
                    *length.get_or_insert(0.0) += p.lines.iter().map(|l| length_m(l)).sum::<f64>();
                }
            }
            Shape::Point | Shape::Vertex => {}
        }
    }
    let centroid = match parts {
        [one] => match one.shape {
            Shape::Area => ring_centroid(&one.points.iter().map(|q| (q.1, q.2)).collect::<Vec<_>>()),
            Shape::Line => line_centroid(&one.points.iter().map(|q| (q.1, q.2)).collect::<Vec<_>>()),
            _ => mean_point(&all),
        },
        _ => mean_point(&all),
    };
    Report { label: label(parts), length_m: length, area_m2: area, perimeter_m: perimeter, nodes: ids.len(), centroid }
}

fn closed(pts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut v = pts.to_vec();
    if v.len() > 1 && v.first() != v.last() {
        v.push(v[0]);
    }
    v
}

fn label(parts: &[Part]) -> String {
    if let [one] = parts {
        return match one.shape {
            Shape::Point => "Point",
            Shape::Vertex => "Vertex",
            Shape::Line => "Line",
            Shape::Area => "Area",
            Shape::Relation => "Relation",
        }
        .into();
    }
    let count = |s: Shape| parts.iter().filter(|p| p.shape == s).count();
    let mut bits = Vec::new();
    for (s, one, many) in [
        (Shape::Point, "point", "points"),
        (Shape::Vertex, "vertex", "vertices"),
        (Shape::Line, "line", "lines"),
        (Shape::Area, "area", "areas"),
        (Shape::Relation, "relation", "relations"),
    ] {
        let n = count(s);
        if n > 0 {
            bits.push(plural(n, one, many));
        }
    }
    format!("{} features: {}", parts.len(), bits.join(", "))
}

const FT: f64 = 0.3048;
const MI: f64 = 1609.344;
const SQFT: f64 = FT * FT;
const ACRE: f64 = 4_046.856_422_4;
const SQMI: f64 = MI * MI;

fn trim(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// "123.4 m" below a kilometre, else "1.235 km".
pub fn metric_length(m: f64) -> String {
    if m < 1000.0 {
        format!("{} m", trim(m, 1))
    } else {
        format!("{} km", trim(m / 1000.0, 3))
    }
}

/// Feet below a tenth of a mile, else miles.
pub fn imperial_length(m: f64) -> String {
    if m < 0.1 * MI {
        format!("{} ft", trim(m / FT, 1))
    } else {
        format!("{} mi", trim(m / MI, 3))
    }
}

/// "100 m²" below a square kilometre, else "1.5 km²".
pub fn metric_area(m2: f64) -> String {
    if m2 < 1.0e6 {
        format!("{} m²", trim(m2, 1))
    } else {
        format!("{} km²", trim(m2 / 1.0e6, 3))
    }
}

/// Square feet below an acre, acres below a square mile, else square miles.
pub fn imperial_area(m2: f64) -> String {
    if m2 < ACRE {
        format!("{} sq ft", trim(m2 / SQFT, 0))
    } else if m2 < SQMI {
        format!("{} acres", trim(m2 / ACRE, 2))
    } else {
        format!("{} sq mi", trim(m2 / SQMI, 3))
    }
}

pub fn length_text(m: f64) -> String {
    format!("{} ({})", metric_length(m), imperial_length(m))
}

pub fn area_text(m2: f64) -> String {
    format!("{} ({})", metric_area(m2), imperial_area(m2))
}

/// "lat, lon", as the status bar shows coordinates.
pub fn centroid_text(c: (f64, f64)) -> String {
    format!("{:.6}, {:.6}", c.0, c.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square about `side` metres across, south-west corner at (0, 51).
    fn square(side: f64) -> Vec<(i64, f64, f64)> {
        let lat0 = 51.0_f64;
        let dlat = (side / EARTH_R).to_degrees();
        let dlon = (side / (EARTH_R * lat0.to_radians().cos())).to_degrees();
        vec![(1, 0.0, lat0), (2, dlon, lat0), (3, dlon, lat0 + dlat), (4, 0.0, lat0 + dlat), (1, 0.0, lat0)]
    }

    #[test]
    fn a_degree_of_latitude_is_about_111_km() {
        let d = distance_m((0.0, 0.0), (0.0, 1.0));
        assert!((d - 111_195.0).abs() < 10.0, "{d}");
        assert_eq!(distance_m((3.0, 4.0), (3.0, 4.0)), 0.0);
    }

    #[test]
    fn line_length_adds_its_segments() {
        let l = length_m(&[(0.0, 0.0), (0.0, 1.0), (0.0, 2.0)]);
        assert!((l - 222_390.0).abs() < 20.0, "{l}");
    }

    #[test]
    fn a_100_m_square_has_the_right_area_and_perimeter() {
        let r = measure(&[Part::new(Shape::Area, square(100.0))]);
        let area = r.area_m2.unwrap();
        assert!((area - 10_000.0).abs() < 5.0, "{area}");
        let per = r.perimeter_m.unwrap();
        assert!((per - 400.0).abs() < 0.5, "{per}");
        assert_eq!(r.nodes, 4);
        assert_eq!(r.length_m, None);
        assert_eq!(r.label, "Area");
    }

    #[test]
    fn winding_does_not_change_the_area() {
        let mut s: Vec<_> = square(100.0).iter().map(|p| (p.1, p.2)).collect();
        let a = ring_area_m2(&s);
        s.reverse();
        assert!((ring_area_m2(&s) - a).abs() < 1e-6);
        // Without the closing point too.
        s.pop();
        assert!((ring_area_m2(&s) - a).abs() < 1.0);
    }

    #[test]
    fn a_square_centroid_is_its_middle() {
        let sq = square(100.0);
        let r = measure(&[Part::new(Shape::Area, sq.clone())]);
        let (lat, lon) = r.centroid.unwrap();
        let (mlat, mlon) = ((sq[0].2 + sq[2].2) / 2.0, (sq[0].1 + sq[2].1) / 2.0);
        assert!((lat - mlat).abs() < 1e-7 && (lon - mlon).abs() < 1e-7, "{lat} {lon}");
    }

    #[test]
    fn a_line_centroid_is_weighted_by_length() {
        // 1 degree east then 3 degrees east along the equator: the middle is at 2.
        let c = line_centroid(&[(0.0, 0.0), (1.0, 0.0), (4.0, 0.0)]).unwrap();
        assert!((c.1 - 2.0).abs() < 0.01 && c.0.abs() < 1e-9, "{c:?}");
    }

    #[test]
    fn a_line_has_a_length_and_no_area() {
        let r = measure(&[Part::new(Shape::Line, vec![(1, 0.0, 0.0), (2, 0.0, 0.001), (3, 0.0, 0.002)])]);
        assert!((r.length_m.unwrap() - 222.39).abs() < 0.1);
        assert_eq!((r.area_m2, r.perimeter_m, r.nodes), (None, None, 3));
    }

    #[test]
    fn a_point_is_its_own_centroid() {
        let r = measure(&[Part::new(Shape::Point, vec![(7, -1.5, 52.25)])]);
        let (lat, lon) = r.centroid.unwrap();
        assert!((lat - 52.25).abs() < 1e-9 && (lon + 1.5).abs() < 1e-9);
        assert_eq!((r.nodes, r.length_m, r.label.as_str()), (1, None, "Point"));
    }

    #[test]
    fn several_features_give_totals_and_count_shared_nodes_once() {
        let line = Part::new(Shape::Line, vec![(1, 0.0, 51.0), (9, 0.0, 51.001)]);
        let area = Part::new(Shape::Area, square(100.0));
        let r = measure(&[line, area]);
        // Node 1 is in both.
        assert_eq!(r.nodes, 5);
        assert!((r.length_m.unwrap() - 111.2).abs() < 0.2);
        assert!((r.area_m2.unwrap() - 10_000.0).abs() < 5.0);
        assert_eq!(r.label, "2 features: 1 line, 1 area");
        assert!(r.centroid.is_some());
    }

    #[test]
    fn a_relation_sums_its_member_lines() {
        let mut p = Part::new(Shape::Relation, vec![(1, 0.0, 0.0), (2, 0.0, 1.0)]);
        p.lines = vec![vec![(0.0, 0.0), (0.0, 1.0)]];
        let r = measure(&[p]);
        assert!((r.length_m.unwrap() - 111_195.0).abs() < 10.0);
        assert_eq!(r.label, "Relation");
    }

    #[test]
    fn nothing_selected_measures_nothing() {
        let r = measure(&[]);
        assert_eq!((r.nodes, r.centroid, r.length_m, r.area_m2), (0, None, None, None));
    }

    #[test]
    fn lengths_read_in_metres_or_km_and_feet_or_miles() {
        assert_eq!(metric_length(123.45), "123.5 m");
        assert_eq!(metric_length(100.0), "100 m");
        assert_eq!(metric_length(1234.6), "1.235 km");
        assert_eq!(imperial_length(100.0), "328.1 ft");
        assert_eq!(imperial_length(1609.344), "1 mi");
        assert_eq!(imperial_length(5000.0), "3.107 mi");
        assert_eq!(length_text(100.0), "100 m (328.1 ft)");
    }

    #[test]
    fn areas_read_in_square_feet_acres_or_square_miles() {
        assert_eq!(metric_area(10_000.0), "10000 m²");
        assert_eq!(metric_area(2_500_000.0), "2.5 km²");
        assert_eq!(imperial_area(100.0), "1076 sq ft");
        assert_eq!(imperial_area(10_000.0), "2.47 acres");
        assert_eq!(imperial_area(2_589_988.110_336), "1 sq mi");
        assert_eq!(area_text(10_000.0), "10000 m² (2.47 acres)");
    }

    #[test]
    fn the_centroid_reads_lat_then_lon() {
        assert_eq!(centroid_text((51.5, -0.12)), "51.500000, -0.120000");
    }
}
