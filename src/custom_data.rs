//! Custom map data: a GPX, GeoJSON or KML file shown over the map, read-only,
//! as iD's "Custom Map Data" layer does. Coordinates are projected once to
//! Mercator metres for drawing. Every shape points back to the feature it
//! came from (a GeoJSON Feature, a GPX track/route/waypoint, a KML
//! Placemark), which keeps the properties a click shows.

use crate::geo::project;
use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde_json::Value;

/// One line (a track, route, LineString or polygon ring), in Mercator metres.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub pts: Vec<[f64; 2]>,
    /// Mercator bounds: min x, min y, max x, max y.
    pub bounds: [f64; 4],
    /// Index into `CustomData::features`.
    pub feature: usize,
}

/// A polygon: its outer ring first, then holes.
#[derive(Clone, Debug, Default)]
pub struct Polygon {
    pub rings: Vec<Line>,
    pub feature: usize,
}

#[derive(Clone, Debug)]
pub struct Point {
    pub at: [f64; 2],
    pub name: Option<String>,
    pub feature: usize,
}

/// What a click on a shape shows: its kind and its properties (in file
/// order for GPX and KML; A-Z for GeoJSON, as serde_json sorts keys).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Feature {
    /// "Track", "Route", "Waypoint", "Placemark", or a GeoJSON geometry type.
    pub kind: String,
    pub props: Vec<(String, String)>,
}

impl Feature {
    fn new(kind: &str) -> Self {
        Feature { kind: kind.into(), props: Vec::new() }
    }

    /// Its name, if it has one (from the usual name-like properties).
    pub fn name(&self) -> Option<&str> {
        ["name", "title", "label", "ref"]
            .iter()
            .find_map(|k| self.props.iter().find(|(pk, _)| pk.eq_ignore_ascii_case(k)))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    }
}

#[derive(Clone, Debug, Default)]
pub struct CustomData {
    /// The file or URL it came from, for the pane.
    pub name: String,
    pub lines: Vec<Line>,
    pub polygons: Vec<Polygon>,
    pub points: Vec<Point>,
    pub features: Vec<Feature>,
    /// Labels of the lines (track and route names), drawn at their middle.
    pub line_names: Vec<(usize, String)>,
    /// While parsing: the last feature's label, and the label bytes copied
    /// so far (every point and line keeps its own copy).
    last_name: Option<((usize, usize), Option<String>)>,
    label_bytes: usize,
}

/// The longest label kept for a point or line, in characters.
const MAX_LABEL_CHARS: usize = 200;
/// The most label text copied into points and lines of one file. A file
/// with millions of points under one long name would otherwise need many
/// GB; past this, further points and lines go unlabelled.
const MAX_LABEL_BYTES: usize = 64 * 1024 * 1024;
/// The deepest GPX or KML nesting read. Real files nest a dozen levels.
const MAX_DEPTH: usize = 256;

impl CustomData {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.polygons.is_empty() && self.points.is_empty()
    }

    /// Mercator bounds of everything, if there is anything.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        self.bounds_where(|_| true)
    }

    /// Mercator bounds of one feature's shapes.
    pub fn feature_bounds(&self, f: usize) -> Option<[f64; 4]> {
        self.bounds_where(|x| x == f)
    }

    fn bounds_where(&self, keep: impl Fn(usize) -> bool) -> Option<[f64; 4]> {
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut grow = |o: [f64; 4]| {
            b[0] = b[0].min(o[0]);
            b[1] = b[1].min(o[1]);
            b[2] = b[2].max(o[2]);
            b[3] = b[3].max(o[3]);
        };
        self.lines.iter().filter(|l| keep(l.feature)).for_each(|l| grow(l.bounds));
        self.polygons.iter().filter(|p| keep(p.feature)).flat_map(|p| p.rings.first()).for_each(|r| grow(r.bounds));
        self.points.iter().filter(|p| keep(p.feature)).for_each(|p| grow([p.at[0], p.at[1], p.at[0], p.at[1]]));
        b[0].is_finite().then_some(b)
    }

    /// A one-line count for the pane, e.g. "2 lines, 14 points".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |n: usize, one: &str, many: &str| {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        };
        add(self.lines.len(), "line", "lines");
        add(self.polygons.len(), "area", "areas");
        add(self.points.len(), "point", "points");
        parts.join(", ")
    }

    fn feature(&mut self, f: Feature) -> usize {
        self.features.push(f);
        self.features.len() - 1
    }

    /// The label for a point or line of feature `f`, cut to
    /// [`MAX_LABEL_CHARS`]; none once [`MAX_LABEL_BYTES`] have been used.
    fn name_of(&mut self, f: usize) -> Option<String> {
        // Keyed by the feature's property count too: a KML name can come
        // after the geometry.
        let key = (f, self.features.get(f).map_or(0, |x| x.props.len()));
        let name = match &self.last_name {
            Some((k, n)) if *k == key => n.clone(),
            _ => {
                let n = self.features.get(f).and_then(Feature::name).map(|n| n.chars().take(MAX_LABEL_CHARS).collect::<String>());
                self.last_name = Some((key, n.clone()));
                n
            }
        }?;
        self.label_bytes += name.len();
        (self.label_bytes <= MAX_LABEL_BYTES).then_some(name)
    }

    fn line(&mut self, lonlat: &[[f64; 2]], feature: usize) {
        if lonlat.len() < 2 {
            if let Some(p) = lonlat.first() {
                self.point(*p, feature);
            }
            return;
        }
        if let Some(n) = self.name_of(feature) {
            self.line_names.push((self.lines.len(), n));
        }
        self.lines.push(make_line(lonlat, feature));
    }

    fn polygon(&mut self, rings: &[Vec<[f64; 2]>], feature: usize) {
        let rings: Vec<Line> = rings.iter().filter(|r| r.len() >= 3).map(|r| make_line(r, feature)).collect();
        if !rings.is_empty() {
            self.polygons.push(Polygon { rings, feature });
        }
    }

    fn point(&mut self, p: [f64; 2], feature: usize) {
        let name = self.name_of(feature);
        self.points.push(Point { at: project(p[0], p[1]), name, feature });
    }
}

fn make_line(lonlat: &[[f64; 2]], feature: usize) -> Line {
    let pts: Vec<[f64; 2]> = lonlat.iter().map(|p| project(p[0], p[1])).collect();
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for p in &pts {
        b[0] = b[0].min(p[0]);
        b[1] = b[1].min(p[1]);
        b[2] = b[2].max(p[0]);
        b[3] = b[3].max(p[1]);
    }
    Line { pts, bounds: b, feature }
}

fn valid(lon: f64, lat: f64) -> bool {
    lon.is_finite() && lat.is_finite() && (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat)
}

/// Reads a file by its extension (or, failing that, its content).
pub fn parse(name: &str, bytes: &[u8]) -> Result<CustomData> {
    let lower = name.to_lowercase();
    let lower = lower.split(['?', '#']).next().unwrap_or("");
    let text = String::from_utf8_lossy(bytes);
    let head = text.trim_start().trim_start_matches('\u{feff}');
    let mut data = if lower.ends_with(".gpx") {
        parse_gpx(bytes)?
    } else if lower.ends_with(".kml") {
        parse_kml(bytes)?
    } else if lower.ends_with(".geojson") || lower.ends_with(".json") || head.starts_with('{') {
        parse_geojson(head)?
    } else if head.starts_with('<') {
        if head.contains("<gpx") {
            parse_gpx(bytes)?
        } else if head.contains("<kml") {
            parse_kml(bytes)?
        } else {
            bail!("Not a GPX or KML file")
        }
    } else {
        bail!("Brisk reads GPX, GeoJSON and KML files")
    };
    if data.is_empty() {
        bail!("The file has no points, lines or areas");
    }
    data.name = name.to_string();
    Ok(data)
}

// ---------------------------------------------------------------- GeoJSON

pub fn parse_geojson(text: &str) -> Result<CustomData> {
    let v: Value = serde_json::from_str(text).context("reading GeoJSON")?;
    let mut d = CustomData::default();
    object(&mut d, &v, None)?;
    Ok(d)
}

/// A property value as text: strings as they are, anything else as JSON.
fn prop_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn object(d: &mut CustomData, v: &Value, feature: Option<usize>) -> Result<()> {
    match v.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => {
            for f in v.get("features").and_then(Value::as_array).into_iter().flatten() {
                object(d, f, None)?;
            }
        }
        Some("Feature") => {
            let kind = v.get("geometry").and_then(|g| g.get("type")).and_then(Value::as_str).unwrap_or("Feature");
            let mut f = Feature::new(kind);
            if let Some(id) = v.get("id").filter(|i| !i.is_null()) {
                f.props.push(("id".into(), prop_text(id)));
            }
            for (k, val) in v.get("properties").and_then(Value::as_object).into_iter().flatten() {
                if !val.is_null() {
                    f.props.push((k.clone(), prop_text(val)));
                }
            }
            let i = d.feature(f);
            if let Some(g) = v.get("geometry").filter(|g| !g.is_null()) {
                object(d, g, Some(i))?;
            }
        }
        Some("GeometryCollection") => {
            let i = feature.unwrap_or_else(|| d.feature(Feature::new("GeometryCollection")));
            for g in v.get("geometries").and_then(Value::as_array).into_iter().flatten() {
                object(d, g, Some(i))?;
            }
        }
        Some(t) => {
            let c = v.get("coordinates").ok_or_else(|| anyhow!("a {t} has no coordinates"))?;
            if !matches!(t, "Point" | "MultiPoint" | "LineString" | "MultiLineString" | "Polygon" | "MultiPolygon") {
                bail!("unknown GeoJSON type {t}");
            }
            let i = feature.unwrap_or_else(|| d.feature(Feature::new(t)));
            match t {
                "Point" => {
                    if let Some(p) = position(c) {
                        d.point(p, i);
                    }
                }
                "MultiPoint" => positions(c).into_iter().for_each(|p| d.point(p, i)),
                "LineString" => d.line(&positions(c), i),
                "MultiLineString" => {
                    for l in c.as_array().into_iter().flatten() {
                        d.line(&positions(l), i);
                    }
                }
                "Polygon" => d.polygon(&rings(c), i),
                _ => {
                    for p in c.as_array().into_iter().flatten() {
                        d.polygon(&rings(p), i);
                    }
                }
            }
        }
        None => bail!("Not GeoJSON: no \"type\""),
    }
    Ok(())
}

fn position(v: &Value) -> Option<[f64; 2]> {
    let a = v.as_array()?;
    let (lon, lat) = (a.first()?.as_f64()?, a.get(1)?.as_f64()?);
    valid(lon, lat).then_some([lon, lat])
}

fn positions(v: &Value) -> Vec<[f64; 2]> {
    v.as_array().into_iter().flatten().filter_map(position).collect()
}

fn rings(v: &Value) -> Vec<Vec<[f64; 2]>> {
    v.as_array().into_iter().flatten().map(positions).collect()
}

// ---------------------------------------------------------------- GPX

/// The lon/lat in a GPX point's attributes.
fn gpx_at(e: &BytesStart) -> Option<[f64; 2]> {
    let (mut lat, mut lon) = (None, None);
    for a in e.attributes().with_checks(false).flatten() {
        let v = a.unescape_value().ok()?.trim().parse::<f64>().ok();
        match local(a.key.as_ref()).as_slice() {
            b"lat" => lat = v,
            b"lon" => lon = v,
            _ => {}
        }
    }
    let (lon, lat) = (lon?, lat?);
    valid(lon, lat).then_some([lon, lat])
}

/// Tracks (each segment a line), routes and waypoints. Their simple child
/// elements (name, desc, time, ele, type…) become the properties.
pub fn parse_gpx(bytes: &[u8]) -> Result<CustomData> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut d = CustomData::default();
    // The open track/route: its feature and points.
    let mut parent: Option<usize> = None;
    let mut pts: Vec<[f64; 2]> = Vec::new();
    // The open waypoint: where it is and its feature.
    let mut wpt: Option<(Option<[f64; 2]>, usize)> = None;
    let mut stack: Vec<Vec<u8>> = Vec::new();
    loop {
        let ev = reader.read_event_into(&mut buf).context("reading GPX")?;
        let text = match &ev {
            Event::Text(t) => Some(t.unescape().map(|s| s.into_owned()).unwrap_or_default()),
            Event::CData(t) => Some(String::from_utf8_lossy(t).into_owned()),
            _ => None,
        };
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let tag = local(e.name().as_ref());
                match tag.as_slice() {
                    b"trk" => parent = Some(d.feature(Feature::new("Track"))),
                    b"rte" => {
                        parent = Some(d.feature(Feature::new("Route")));
                        pts.clear();
                    }
                    b"trkseg" => pts.clear(),
                    b"trkpt" | b"rtept" => pts.extend(gpx_at(e)),
                    b"wpt" => wpt = Some((gpx_at(e), d.feature(Feature::new("Waypoint")))),
                    _ => {}
                }
                if matches!(ev, Event::Start(_)) {
                    if stack.len() >= MAX_DEPTH {
                        bail!("the GPX file is nested too deeply");
                    }
                    stack.push(tag);
                } else if tag == b"wpt" {
                    if let Some((Some(p), f)) = wpt.take() {
                        d.point(p, f);
                    }
                }
            }
            Event::End(e) => {
                let tag = local(e.name().as_ref());
                stack.pop();
                match tag.as_slice() {
                    b"trkseg" | b"rte" => {
                        if let Some(f) = parent {
                            d.line(&std::mem::take(&mut pts), f);
                        }
                    }
                    b"trk" => parent = None,
                    b"wpt" => {
                        if let Some((Some(p), f)) = wpt.take() {
                            d.point(p, f);
                        }
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        // A simple child of a track, route or waypoint: one property.
        if let (Some(text), [.., owner, key]) = (text, stack.as_slice()) {
            let f = match owner.as_slice() {
                b"wpt" => wpt.as_ref().map(|w| w.1),
                b"trk" | b"rte" => parent,
                _ => None,
            };
            if let Some(f) = f.filter(|_| !text.trim().is_empty()) {
                d.features[f].props.push((String::from_utf8_lossy(key).into_owned(), text.trim().to_string()));
            }
        }
        buf.clear();
    }
    Ok(d)
}

/// The tag name without its namespace prefix.
fn local(name: &[u8]) -> Vec<u8> {
    name.rsplit(|b| *b == b':').next().unwrap_or(name).to_ascii_lowercase()
}

// ---------------------------------------------------------------- KML

/// Placemarks' Points, LineStrings and Polygons (also inside MultiGeometry),
/// with their name, description and ExtendedData as properties.
pub fn parse_kml(bytes: &[u8]) -> Result<CustomData> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut d = CustomData::default();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut placemark: Option<usize> = None;
    // The ExtendedData item being read: its name.
    let mut data_name: Option<String> = None;
    // The open polygon's rings.
    let mut rings: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut coords = String::new();
    loop {
        let ev = reader.read_event_into(&mut buf).context("reading KML")?;
        let text = match &ev {
            Event::Text(t) => Some(t.unescape().map(|s| s.into_owned()).unwrap_or_default()),
            Event::CData(t) => Some(String::from_utf8_lossy(t).into_owned()),
            _ => None,
        };
        match &ev {
            Event::Start(e) => {
                let tag = local(e.name().as_ref());
                match tag.as_slice() {
                    b"placemark" => placemark = Some(d.feature(Feature::new("Placemark"))),
                    b"polygon" => rings.clear(),
                    b"coordinates" => coords.clear(),
                    b"data" | b"simpledata" => {
                        data_name = e
                            .attributes()
                            .with_checks(false)
                            .flatten()
                            .find(|a| local(a.key.as_ref()) == b"name")
                            .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()));
                    }
                    _ => {}
                }
                if stack.len() >= MAX_DEPTH {
                    bail!("the KML file is nested too deeply");
                }
                stack.push(tag);
            }
            Event::End(e) => {
                let tag = local(e.name().as_ref());
                stack.pop();
                let parent = stack.last().map(Vec::as_slice);
                // Geometry outside a Placemark still gets a feature to show.
                let mut feature = || *placemark.get_or_insert_with(|| d.feature(Feature::new("Placemark")));
                match tag.as_slice() {
                    b"coordinates" => {
                        let pts = kml_coords(&coords);
                        match parent {
                            Some(b"point") => {
                                if let Some(p) = pts.first() {
                                    let f = feature();
                                    d.point(*p, f);
                                }
                            }
                            Some(b"linestring") | Some(b"linearring") if !stack.iter().any(|t| t == b"polygon") => {
                                let f = feature();
                                d.line(&pts, f);
                            }
                            Some(b"linearring") => rings.push(pts),
                            _ => {}
                        }
                    }
                    b"polygon" => {
                        let f = feature();
                        d.polygon(&std::mem::take(&mut rings), f);
                    }
                    b"placemark" => placemark = None,
                    b"data" | b"simpledata" => data_name = None,
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        if let Some(text) = text {
            let tag = stack.last().map(Vec::as_slice);
            let owner = stack.iter().rev().nth(1).map(Vec::as_slice);
            match (tag, owner, placemark) {
                (Some(b"coordinates"), _, _) => {
                    coords.push(' ');
                    coords.push_str(&text);
                }
                (Some(b"name" | b"description"), Some(b"placemark"), Some(f)) if !text.trim().is_empty() => {
                    let key = String::from_utf8_lossy(tag.unwrap_or_default()).into_owned();
                    d.features[f].props.push((key, text.trim().to_string()));
                }
                (Some(b"value"), Some(b"data"), Some(f)) | (Some(b"simpledata"), _, Some(f)) => {
                    if let Some(k) = data_name.clone() {
                        d.features[f].props.push((k, text.trim().to_string()));
                    }
                }
                _ => {}
            }
        }
        buf.clear();
    }
    Ok(d)
}

/// "lon,lat[,alt] lon,lat[,alt] …"
fn kml_coords(s: &str) -> Vec<[f64; 2]> {
    s.split_whitespace()
        .filter_map(|t| {
            let mut it = t.split(',').map(|n| n.trim().parse::<f64>());
            let (lon, lat) = (it.next()?.ok()?, it.next()?.ok()?);
            valid(lon, lat).then_some([lon, lat])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(d: &CustomData, f: usize) -> Vec<(&str, &str)> {
        d.features[f].props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    #[test]
    fn gpx_tracks_routes_waypoints() {
        let gpx = br#"<?xml version="1.0"?>
<gpx version="1.1" xmlns="http://www.topografix.com/GPX/1/1">
  <metadata><name>File name</name></metadata>
  <wpt lat="51.5" lon="-0.1"><ele>12.5</ele><name>Start</name><desc><![CDATA[By the gate]]></desc></wpt>
  <wpt lat="51.6" lon="-0.2"/>
  <trk><name>Morning ride</name><type>cycling</type>
    <trkseg><trkpt lat="51.5" lon="-0.1"><ele>10</ele></trkpt><trkpt lat="51.51" lon="-0.11"/></trkseg>
    <trkseg><trkpt lat="51.52" lon="-0.12"/><trkpt lat="51.53" lon="-0.13"/><trkpt lat="51.54" lon="-0.14"/></trkseg>
  </trk>
  <rte><name>Plan</name><rtept lat="51.0" lon="0.0"/><rtept lat="51.1" lon="0.1"/></rte>
</gpx>"#;
        let d = parse("ride.gpx", gpx).unwrap();
        assert_eq!(d.points.len(), 2);
        assert_eq!(d.points[0].name.as_deref(), Some("Start"));
        assert_eq!(d.points[1].name, None);
        assert_eq!(d.lines.len(), 3);
        assert_eq!(d.lines[1].pts.len(), 3);
        assert_eq!(d.line_names, vec![(0, "Morning ride".into()), (1, "Morning ride".into()), (2, "Plan".into())]);
        assert_eq!(d.summary(), "3 lines, 2 points");
        // Properties: the waypoint's children (not a trackpoint's ele), the
        // track's two segments share one feature.
        let wp = d.points[0].feature;
        assert_eq!(d.features[wp].kind, "Waypoint");
        assert_eq!(props(&d, wp), vec![("ele", "12.5"), ("name", "Start"), ("desc", "By the gate")]);
        assert_eq!(d.lines[0].feature, d.lines[1].feature);
        assert_eq!(props(&d, d.lines[0].feature), vec![("name", "Morning ride"), ("type", "cycling")]);
        assert_eq!(d.features[d.lines[2].feature].kind, "Route");
        assert!(d.feature_bounds(d.lines[2].feature).is_some());
    }

    #[test]
    fn geojson_all_geometries() {
        let j = r#"{"type":"FeatureCollection","features":[
          {"type":"Feature","id":7,"properties":{"name":"A","height":12,"tags":{"x":1},"gone":null},"geometry":{"type":"Point","coordinates":[1,2]}},
          {"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[0,0],[1,1],[2,2]]}},
          {"type":"Feature","properties":null,"geometry":{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]],[[0.2,0.2],[0.4,0.2],[0.4,0.4],[0.2,0.2]]]]}},
          {"type":"Feature","properties":{},"geometry":null},
          {"type":"Feature","properties":{},"geometry":{"type":"GeometryCollection","geometries":[{"type":"MultiPoint","coordinates":[[3,3],[4,4]]}]}}
        ]}"#;
        let d = parse("x.geojson", j.as_bytes()).unwrap();
        assert_eq!(d.points.len(), 3);
        assert_eq!(d.points[0].name.as_deref(), Some("A"));
        // serde_json keeps object keys sorted, so properties come out A-Z.
        assert_eq!(props(&d, d.points[0].feature), vec![("id", "7"), ("height", "12"), ("name", "A"), ("tags", r#"{"x":1}"#)]);
        assert_eq!(d.features[d.points[0].feature].kind, "Point");
        assert_eq!(d.points[1].feature, d.points[2].feature);
        assert_eq!(d.lines.len(), 1);
        assert_eq!(d.polygons.len(), 1);
        assert_eq!(d.polygons[0].rings.len(), 2);
        assert_eq!(d.features[d.polygons[0].feature].kind, "MultiPolygon");
        // A bare geometry works too, and is found by content.
        let d = parse("data.txt", br#"{"type":"LineString","coordinates":[[0,0],[1,1]]}"#).unwrap();
        assert_eq!(d.lines.len(), 1);
        assert_eq!(d.features[d.lines[0].feature].kind, "LineString");
    }

    #[test]
    fn kml_placemarks() {
        let k = br#"<?xml version="1.0"?><kml xmlns="http://www.opengis.net/kml/2.2"><Document><name>Doc</name>
<Placemark><name>Pin</name><description>A pin</description>
  <ExtendedData><Data name="colour"><value>red</value></Data><SchemaData><SimpleData name="id">42</SimpleData></SchemaData></ExtendedData>
  <Point><coordinates>-0.1,51.5,0</coordinates></Point></Placemark>
<Placemark><name>Path</name><LineString><coordinates>
  -0.1,51.5 -0.2,51.6
  -0.3,51.7</coordinates></LineString></Placemark>
<Placemark><MultiGeometry><Polygon><outerBoundaryIs><LinearRing><coordinates>0,0 1,0 1,1 0,0</coordinates></LinearRing></outerBoundaryIs></Polygon></MultiGeometry></Placemark>
</Document></kml>"#;
        let d = parse("a.kml", k).unwrap();
        assert_eq!(d.points.len(), 1);
        assert_eq!(d.points[0].name.as_deref(), Some("Pin"));
        assert_eq!(props(&d, d.points[0].feature), vec![("name", "Pin"), ("description", "A pin"), ("colour", "red"), ("id", "42")]);
        assert_eq!(d.lines.len(), 1);
        assert_eq!(d.lines[0].pts.len(), 3);
        assert_eq!(d.line_names, vec![(0, "Path".into())]);
        assert_eq!(d.polygons.len(), 1);
        assert!(props(&d, d.polygons[0].feature).is_empty());
    }

    #[test]
    fn rejects_junk() {
        assert!(parse("a.gpx", b"<gpx></gpx>").is_err());
        assert!(parse("a.csv", b"a,b,c").is_err());
        assert!(parse("a.geojson", b"{not json").is_err());
        assert!(parse("a.geojson", br#"{"type":"Point","coordinates":[500,2]}"#).is_err());
    }
    #[test]
    fn deep_nesting_is_refused() {
        let deep = format!("<gpx>{}</gpx>", "<a>".repeat(10_000));
        assert!(parse_gpx(deep.as_bytes()).is_err());
        let deep = format!("<kml>{}</kml>", "<a>".repeat(10_000));
        assert!(parse_kml(deep.as_bytes()).is_err());
    }

    #[test]
    fn labels_are_cut_and_capped() {
        let name = "n".repeat(1 << 20);
        let pts: Vec<String> = (0..100).map(|i| format!("[{i},0]")).collect();
        let json = format!(r#"{{"type":"Feature","properties":{{"name":"{name}"}},"geometry":{{"type":"MultiPoint","coordinates":[{}]}}}}"#, pts.join(","));
        let d = parse_geojson(&json).unwrap();
        assert_eq!(d.points.len(), 100);
        assert!(d.points.iter().all(|p| p.name.as_ref().is_some_and(|n| n.chars().count() == MAX_LABEL_CHARS)));
    }
}
