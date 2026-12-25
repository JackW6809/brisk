//! Street-level photos, as in iD's Map Data pane: Panoramax (open, no key)
//! and Mapillary (with the user's own client token). Coverage comes from
//! each service's vector tiles; a photo's details and image from its API.
//! OSM servers only: data from other servers never goes to these services.

use crate::geo::{tile_bounds, WORLD};
use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    Panoramax,
    Mapillary,
}

const PANORAMAX_API: &str = "https://api.panoramax.xyz/api";
const MAPILLARY_TILES: &str = "https://tiles.mapillary.com/maps/vtp/mly1_public/2";
const MAPILLARY_GRAPH: &str = "https://graph.mapillary.com";

/// Below this map zoom no coverage is shown (iD: 10 for sequences).
pub const MIN_ZOOM: f64 = 10.0;
/// Photo dots show from this map zoom; below it only the sequence lines.
pub const DOTS_ZOOM: f64 = 16.0;

impl Service {
    pub const ALL: [Service; 2] = [Service::Panoramax, Service::Mapillary];

    pub fn name(self) -> &'static str {
        match self {
            Service::Panoramax => "Panoramax",
            Service::Mapillary => "Mapillary",
        }
    }

    /// The deepest zoom the service has tiles for (deeper views overzoom).
    pub fn max_tile_zoom(self) -> u32 {
        match self {
            Service::Panoramax => 15,
            Service::Mapillary => 14,
        }
    }

    /// The tile zoom to fetch for a map zoom.
    pub fn tile_zoom(self, cam_zoom: f64) -> u32 {
        let z = if cam_zoom.is_finite() { cam_zoom.floor().max(0.0) as u32 } else { 0 };
        z.min(self.max_tile_zoom())
    }

    /// The coverage tile's URL. Mapillary needs the user's token.
    pub fn tile_url(self, z: u32, x: u32, y: u32, token: Option<&str>) -> Option<String> {
        match self {
            Service::Panoramax => Some(format!("{PANORAMAX_API}/map/{z}/{x}/{y}.mvt")),
            Service::Mapillary => {
                let t = token?;
                Some(format!("{MAPILLARY_TILES}/{z}/{x}/{y}?access_token={}", url_encode(t)))
            }
        }
    }

    /// Where to see the photo on the service's own site.
    pub fn web_url(self, id: &str) -> String {
        match self {
            Service::Panoramax => format!("https://api.panoramax.xyz/#focus=pic&pic={}", url_encode(id)),
            Service::Mapillary => format!("https://www.mapillary.com/app/?pKey={}", url_encode(id)),
        }
    }

    /// The `imagery_used` name iD gives the layer.
    pub fn imagery_used(self) -> &'static str {
        match self {
            Service::Panoramax => "Panoramax Images",
            Service::Mapillary => "Mapillary Images",
        }
    }
}

fn url_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Panoramax: one photo's STAC item (its details, image and neighbours).
pub fn panoramax_item_url(collection: &str, id: &str) -> String {
    format!("{PANORAMAX_API}/collections/{}/items/{}", url_encode(collection), url_encode(id))
}

/// Mapillary: one image's details. The token goes in a header, not here.
pub fn mapillary_image_url(id: &str) -> String {
    format!(
        "{MAPILLARY_GRAPH}/{}?fields=id,thumb_1024_url,captured_at,compass_angle,computed_compass_angle,geometry,computed_geometry,sequence,is_pano,creator",
        url_encode(id)
    )
}

/// Mapillary: the image ids of a sequence, in order.
pub fn mapillary_sequence_url(sequence: &str) -> String {
    format!("{MAPILLARY_GRAPH}/image_ids?sequence_id={}", url_encode(sequence))
}

/// The user's own Mapillary client token: `BRISK_MAPILLARY_TOKEN`, else the
/// file ~/.config/brisk/mapillary_token. Brisk ships none.
pub fn mapillary_token() -> Option<String> {
    if let Some(t) = std::env::var("BRISK_MAPILLARY_TOKEN").ok().and_then(|t| token_from(&t)) {
        return Some(t);
    }
    let text = std::fs::read_to_string(crate::config_file("mapillary_token")?).ok()?;
    token_from(&text)
}

/// The token in a token file: its first non-blank line that isn't a
/// `#` comment, trimmed; `mapillary_token=` or `token:` before it is allowed.
pub fn token_from(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let v = match line.split_once(['=', ':']) {
        // "MLY|…" has no = or :, but a key=value line does.
        Some((k, v)) if k.trim().chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.trim().is_empty() => v,
        _ => line,
    };
    let v = v.trim().trim_matches('"').trim();
    (!v.is_empty() && !v.contains(char::is_whitespace)).then(|| v.to_string())
}

/// A photo on the coverage map.
#[derive(Clone, Debug, PartialEq)]
pub struct Photo {
    pub id: Box<str>,
    /// Panoramax: the collection; Mapillary: the sequence.
    pub sequence: Arc<str>,
    /// Web Mercator position.
    pub at: [f64; 2],
    /// Degrees clockwise from north.
    pub heading: Option<f32>,
    pub pano: bool,
}

/// A sequence line, in Web Mercator.
#[derive(Clone, Debug)]
pub struct SeqLine {
    pub pts: Vec<[f64; 2]>,
    /// min x, min y, max x, max y
    pub bounds: [f64; 4],
}

/// One coverage tile, decoded.
#[derive(Clone, Debug, Default)]
pub struct Coverage {
    pub lines: Vec<SeqLine>,
    pub photos: Vec<Photo>,
}

impl Coverage {
    /// Rough heap size, for the tile cache's budget.
    pub fn bytes(&self) -> usize {
        self.lines.iter().map(|l| l.pts.len() * 16 + 64).sum::<usize>() + self.photos.iter().map(|p| p.id.len() + 64).sum::<usize>()
    }
}

/// Text or a number as text (Mapillary ids come as either).
fn prop_text(p: Option<&crate::mvt::Prop>) -> Option<String> {
    match p? {
        crate::mvt::Prop::Text(s) if !s.is_empty() => Some(s.clone()),
        crate::mvt::Prop::Num(v) if v.fract() == 0.0 && *v >= 0.0 => Some(format!("{}", *v as u64)),
        crate::mvt::Prop::Int(v) if *v >= 0 => Some(v.to_string()),
        _ => None,
    }
}

/// Decodes a coverage tile of `service` at z/x/y into Web Mercator.
pub fn parse_tile(service: Service, z: u32, x: u32, y: u32, bytes: &[u8]) -> Result<Coverage> {
    let b = tile_bounds(z, x, y);
    let size = b[2] - b[0];
    let to_world = |p: [f64; 2], extent: u32| [b[0] + p[0] / extent as f64 * size, b[3] - p[1] / extent as f64 * size];
    let (line_layer, photo_layer) = match service {
        Service::Panoramax => ("sequences", "pictures"),
        Service::Mapillary => ("sequence", "image"),
    };
    let mut out = Coverage::default();
    for l in crate::mvt::lines(bytes)?.into_iter().filter(|l| l.layer == line_layer) {
        for part in l.parts {
            let pts: Vec<[f64; 2]> = part.into_iter().map(|p| to_world(p, l.extent)).collect();
            let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for p in &pts {
                bounds = [bounds[0].min(p[0]), bounds[1].min(p[1]), bounds[2].max(p[0]), bounds[3].max(p[1])];
            }
            out.lines.push(SeqLine { pts, bounds });
        }
    }
    // Photos of one sequence share its id.
    let mut seqs: std::collections::HashMap<String, Arc<str>> = std::collections::HashMap::new();
    for p in crate::mvt::points(bytes)?.into_iter().filter(|p| p.layer == photo_layer) {
        let (id, seq, heading, pano) = match service {
            Service::Panoramax => (
                prop_text(p.props.get("id")),
                prop_text(p.props.get("first_sequence")).or_else(|| {
                    // "sequences" is a JSON list as text.
                    let s = p.props.get("sequences")?.text()?;
                    serde_json::from_str::<Vec<String>>(s).ok()?.into_iter().next()
                }),
                p.props.get("heading").and_then(|h| h.num()),
                p.props.get("type").and_then(|t| t.text()) == Some("equirectangular"),
            ),
            Service::Mapillary => (
                prop_text(p.props.get("id")).or_else(|| p.id.map(|i| i.to_string())),
                prop_text(p.props.get("sequence_id")),
                p.props.get("compass_angle").and_then(|h| h.num()),
                p.props.get("is_pano").is_some_and(|v| v.truthy()),
            ),
        };
        let (Some(id), Some(seq)) = (id, seq) else { continue };
        let seq = seqs.entry(seq).or_insert_with_key(|s| Arc::from(s.as_str())).clone();
        out.photos.push(Photo { id: id.into(), sequence: seq, at: to_world(p.at, p.extent), heading: heading.map(|h| h as f32), pano });
    }
    Ok(out)
}

/// A photo's details, from the service's API.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoInfo {
    pub service: Service,
    pub id: String,
    pub sequence: String,
    pub at: [f64; 2],
    pub heading: Option<f32>,
    pub pano: bool,
    /// When it was taken, as shown ("2025-07-28 11:05", or with " UTC").
    pub date: String,
    pub author: String,
    pub image_url: String,
    pub prev: Option<String>,
    pub next: Option<String>,
}

impl PhotoInfo {
    pub fn web_url(&self) -> String {
        self.service.web_url(&self.id)
    }
}

/// "2025-07-28T11:05:40+02:00" as the capture's own wall-clock time.
fn wall_time(s: &str) -> Option<String> {
    let days = crate::datefmt::parse_date(s.get(..10)?)?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    Some(crate::datefmt::time_text(days * 86_400 + h * 3600 + mi * 60))
}

fn lonlat(v: &Value) -> Option<[f64; 2]> {
    let c = v.get("coordinates")?;
    let (lon, lat) = (c.get(0)?.as_f64()?, c.get(1)?.as_f64()?);
    (lon.is_finite() && lat.is_finite()).then(|| crate::geo::project(lon, lat))
}

/// A Panoramax STAC item (GET /api/collections/{c}/items/{id}).
pub fn parse_panoramax_item(v: &Value) -> Result<PhotoInfo> {
    let id = v.get("id").and_then(Value::as_str).ok_or_else(|| anyhow!("no photo id"))?.to_string();
    let sequence = v.get("collection").and_then(Value::as_str).unwrap_or_default().to_string();
    let at = v.get("geometry").and_then(lonlat).ok_or_else(|| anyhow!("no position"))?;
    let props = v.get("properties").cloned().unwrap_or(Value::Null);
    let asset = |k: &str| v.pointer(&format!("/assets/{k}/href")).and_then(Value::as_str);
    // SD is 2048 px wide: plenty for the window, a fraction of HD's size.
    let image_url = asset("sd")
        .or_else(|| asset("hd"))
        .or_else(|| props.get("geovisio:image").and_then(Value::as_str))
        .or_else(|| asset("thumb"))
        .ok_or_else(|| anyhow!("the photo has no image"))?
        .to_string();
    if !image_url.starts_with("https://") && !image_url.starts_with("http://") {
        bail!("the photo's image link is not a web address");
    }
    let link = |rel: &str| {
        v.get("links")?.as_array()?.iter().find(|l| l.get("rel").and_then(Value::as_str) == Some(rel))?.get("id")?.as_str().map(String::from)
    };
    let author = v
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|ps| ps.iter().find_map(|p| p.get("name").and_then(Value::as_str)))
        .or_else(|| props.get("geovisio:producer").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let date = ["datetimetz", "datetime"]
        .iter()
        .find_map(|k| props.get(*k).and_then(Value::as_str).and_then(wall_time))
        .unwrap_or_default();
    let pano = props.pointer("/pers:interior_orientation/field_of_view").and_then(Value::as_f64) == Some(360.0);
    let heading = props.get("view:azimuth").and_then(Value::as_f64).map(|h| h as f32);
    Ok(PhotoInfo { service: Service::Panoramax, id, sequence, at, heading, pano, date, author, image_url, prev: link("prev"), next: link("next") })
}

/// A Mapillary graph API image, with its sequence's image ids (in order)
/// for prev/next.
pub fn parse_mapillary_image(v: &Value, sequence_ids: &[String]) -> Result<PhotoInfo> {
    let id = match v.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("no image id"),
    };
    let at = v.get("computed_geometry").and_then(lonlat).or_else(|| v.get("geometry").and_then(lonlat)).ok_or_else(|| anyhow!("no position"))?;
    let image_url = v.get("thumb_1024_url").and_then(Value::as_str).ok_or_else(|| anyhow!("the image has no thumbnail"))?.to_string();
    let sequence = v.get("sequence").and_then(Value::as_str).unwrap_or_default().to_string();
    let heading = v.get("computed_compass_angle").or_else(|| v.get("compass_angle")).and_then(Value::as_f64).map(|h| h as f32);
    let date = v.get("captured_at").and_then(Value::as_i64).map(|ms| format!("{} UTC", crate::datefmt::time_text(ms.div_euclid(1000)))).unwrap_or_default();
    let author = v.pointer("/creator/username").and_then(Value::as_str).unwrap_or("").to_string();
    let i = sequence_ids.iter().position(|s| *s == id);
    let prev = i.and_then(|i| i.checked_sub(1)).and_then(|i| sequence_ids.get(i)).cloned();
    let next = i.and_then(|i| sequence_ids.get(i + 1)).cloned();
    Ok(PhotoInfo { service: Service::Mapillary, id, sequence, at, heading, pano: v.get("is_pano").and_then(Value::as_bool).unwrap_or(false), date, author, image_url, prev, next })
}

/// The ids of a Mapillary `image_ids` reply.
pub fn parse_mapillary_sequence(v: &Value) -> Vec<String> {
    let Some(data) = v.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter()
        .filter_map(|d| match d.get("id")? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect()
}

/// The tiles (x, y) at zoom z that cover a Web Mercator box.
pub fn tiles_in(z: u32, lo: [f64; 2], hi: [f64; 2]) -> Vec<(u32, u32)> {
    let n = 1u32 << z;
    let size = WORLD / n as f64;
    let col = |x: f64| (((x + WORLD / 2.0) / size).floor().clamp(0.0, n as f64 - 1.0)) as u32;
    let row = |y: f64| (((WORLD / 2.0 - y) / size).floor().clamp(0.0, n as f64 - 1.0)) as u32;
    let (x0, x1) = (col(lo[0].min(hi[0])), col(lo[0].max(hi[0])));
    let (y0, y1) = (row(lo[1].max(hi[1])), row(lo[1].min(hi[1])));
    (x0..=x1).flat_map(|x| (y0..=y1).map(move |y| (x, y))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tile_urls() {
        assert_eq!(Service::Panoramax.tile_url(15, 16597, 11273, None).unwrap(), "https://api.panoramax.xyz/api/map/15/16597/11273.mvt");
        // No token, no Mapillary.
        assert_eq!(Service::Mapillary.tile_url(14, 1, 2, None), None);
        assert_eq!(
            Service::Mapillary.tile_url(14, 8080, 5361, Some("MLY|123|abc")).unwrap(),
            "https://tiles.mapillary.com/maps/vtp/mly1_public/2/14/8080/5361?access_token=MLY%7C123%7Cabc"
        );
        assert_eq!(
            panoramax_item_url("6e3ae92a-45f7", "14d7bb11-4abc"),
            "https://api.panoramax.xyz/api/collections/6e3ae92a-45f7/items/14d7bb11-4abc"
        );
        assert!(mapillary_image_url("123").starts_with("https://graph.mapillary.com/123?fields=id,thumb_1024_url,"));
        assert!(!mapillary_image_url("123").contains("access_token"));
        assert_eq!(mapillary_sequence_url("abc DEF"), "https://graph.mapillary.com/image_ids?sequence_id=abc+DEF");
        assert_eq!(Service::Mapillary.web_url("42"), "https://www.mapillary.com/app/?pKey=42");
        assert_eq!(Service::Panoramax.web_url("ab-1"), "https://api.panoramax.xyz/#focus=pic&pic=ab-1");
    }

    #[test]
    fn tile_zooms() {
        assert_eq!(Service::Panoramax.tile_zoom(18.7), 15);
        assert_eq!(Service::Mapillary.tile_zoom(18.7), 14);
        assert_eq!(Service::Panoramax.tile_zoom(12.9), 12);
        assert_eq!(Service::Panoramax.tile_zoom(f64::NAN), 0);
    }

    #[test]
    fn tokens() {
        assert_eq!(token_from("MLY|4100|abcdef\n").as_deref(), Some("MLY|4100|abcdef"));
        assert_eq!(token_from("# my token\n\n  mapillary_token = \"MLY|1|x\"\n").as_deref(), Some("MLY|1|x"));
        assert_eq!(token_from("token: MLY|2|y").as_deref(), Some("MLY|2|y"));
        assert_eq!(token_from("   \n# nothing\n"), None);
        assert_eq!(token_from("two words"), None);
    }

    #[test]
    fn tiles_cover_a_box() {
        let b = tile_bounds(15, 16597, 11273);
        let inner = [b[0] + 1.0, b[1] + 1.0];
        assert_eq!(tiles_in(15, inner, [b[2] - 1.0, b[3] - 1.0]), vec![(16597, 11273)]);
        let t = tiles_in(15, [b[0] - 1.0, b[1] - 1.0], [b[2] + 1.0, b[3] + 1.0]);
        assert_eq!(t.len(), 9);
        assert!(t.contains(&(16596, 11274)) && t.contains(&(16598, 11272)));
        // Off the world's edge is clamped.
        assert_eq!(tiles_in(1, [-WORLD, -WORLD], [WORLD, WORLD]).len(), 4);
    }

    // Builds a vector tile: (layer, [(geometry type, props, commands)]).
    type Feat<'a> = (u64, Vec<(&'a str, Value)>, Vec<u64>);
    fn tile(layers: &[(&str, Vec<Feat>)]) -> Vec<u8> {
        fn varint(mut v: u64, out: &mut Vec<u8>) {
            loop {
                let b = (v & 0x7f) as u8;
                v >>= 7;
                if v == 0 {
                    out.push(b);
                    return;
                }
                out.push(b | 0x80);
            }
        }
        fn field(n: u64, b: &[u8], out: &mut Vec<u8>) {
            varint(n << 3 | 2, out);
            varint(b.len() as u64, out);
            out.extend_from_slice(b);
        }
        let mut t = Vec::new();
        for (name, feats) in layers {
            let mut layer = Vec::new();
            field(1, name.as_bytes(), &mut layer);
            let (mut keys, mut vals): (Vec<String>, Vec<Vec<u8>>) = (Vec::new(), Vec::new());
            for (kind, props, cmds) in feats {
                let mut tags = Vec::new();
                for (k, v) in props {
                    keys.push(k.to_string());
                    let mut val = Vec::new();
                    match v {
                        Value::String(s) => field(1, s.as_bytes(), &mut val),
                        Value::Bool(b) => {
                            varint(7 << 3, &mut val);
                            varint(*b as u64, &mut val);
                        }
                        Value::Number(n) => {
                            varint(3 << 3 | 1, &mut val);
                            val.extend_from_slice(&n.as_f64().unwrap().to_le_bytes());
                        }
                        _ => unreachable!(),
                    }
                    vals.push(val);
                    varint(keys.len() as u64 - 1, &mut tags);
                    varint(vals.len() as u64 - 1, &mut tags);
                }
                let mut geom = Vec::new();
                for c in cmds {
                    varint(*c, &mut geom);
                }
                let mut f = Vec::new();
                field(2, &tags, &mut f);
                varint(3 << 3, &mut f);
                varint(*kind, &mut f);
                field(4, &geom, &mut f);
                field(2, &f, &mut layer);
            }
            for k in &keys {
                field(3, k.as_bytes(), &mut layer);
            }
            for v in &vals {
                field(4, v, &mut layer);
            }
            varint(5 << 3, &mut layer);
            varint(4096, &mut layer);
            field(3, &layer, &mut t);
        }
        t
    }
    fn zz(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }

    #[test]
    fn panoramax_tile() {
        let t = tile(&[
            ("sequences", vec![(2, vec![("id", json!("seq-1"))], vec![9, zz(0), zz(0), 10, zz(4096), zz(4096)])]),
            (
                "pictures",
                vec![
                    (
                        1,
                        vec![("id", json!("pic-1")), ("first_sequence", json!("seq-1")), ("heading", json!(90.0)), ("type", json!("equirectangular"))],
                        vec![9, zz(2048), zz(2048)],
                    ),
                    // No first_sequence: the "sequences" list is used.
                    (1, vec![("id", json!("pic-2")), ("sequences", json!("[\"seq-2\"]"))], vec![9, zz(0), zz(4096)]),
                    // No sequence at all: skipped.
                    (1, vec![("id", json!("pic-3"))], vec![9, zz(1), zz(1)]),
                ],
            ),
        ]);
        let c = parse_tile(Service::Panoramax, 1, 1, 0, &t).unwrap();
        let b = tile_bounds(1, 1, 0);
        assert_eq!(c.lines.len(), 1);
        assert_eq!(c.lines[0].pts, vec![[b[0], b[3]], [b[2], b[1]]]);
        assert_eq!(c.lines[0].bounds, b);
        assert_eq!(c.photos.len(), 2);
        let p = &c.photos[0];
        assert_eq!((&*p.id, &*p.sequence, p.heading, p.pano), ("pic-1", "seq-1", Some(90.0), true));
        assert_eq!(p.at, [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]);
        assert_eq!((&*c.photos[1].sequence, c.photos[1].at, c.photos[1].pano), ("seq-2", [b[0], b[1]], false));
        // Mapillary's layer names differ, so nothing here is Mapillary's.
        assert!(parse_tile(Service::Mapillary, 1, 1, 0, &t).unwrap().photos.is_empty());
    }

    #[test]
    fn mapillary_tile() {
        let t = tile(&[
            ("sequence", vec![(2, vec![("id", json!("s1"))], vec![9, zz(10), zz(10), 10, zz(5), zz(0)])]),
            ("image", vec![(1, vec![("id", json!(123456789.0)), ("sequence_id", json!("s1")), ("compass_angle", json!(12.5)), ("is_pano", json!(true))], vec![9, zz(10), zz(10)])]),
        ]);
        let c = parse_tile(Service::Mapillary, 14, 8080, 5361, &t).unwrap();
        assert_eq!(c.lines.len(), 1);
        let p = &c.photos[0];
        assert_eq!((&*p.id, &*p.sequence, p.heading, p.pano), ("123456789", "s1", Some(12.5), true));
    }

    #[test]
    fn panoramax_item() {
        let v = json!({
            "id": "pic-1", "collection": "seq-1",
            "geometry": {"type": "Point", "coordinates": [2.3485, 48.8526]},
            "providers": [{"name": "someone", "roles": ["producer"]}],
            "properties": {"datetime": "2025-07-28T09:05:40+00:00", "datetimetz": "2025-07-28T11:05:40+02:00", "view:azimuth": 221,
                           "pers:interior_orientation": {"field_of_view": 360}},
            "assets": {"hd": {"href": "https://x/hd.jpg"}, "sd": {"href": "https://x/sd.jpg"}},
            "links": [{"rel": "self", "href": "https://x"}, {"rel": "prev", "id": "pic-0"}, {"rel": "next", "id": "pic-2"}]
        });
        let i = parse_panoramax_item(&v).unwrap();
        assert_eq!((i.id.as_str(), i.sequence.as_str(), i.author.as_str()), ("pic-1", "seq-1", "someone"));
        assert_eq!(i.image_url, "https://x/sd.jpg");
        assert_eq!((i.prev.as_deref(), i.next.as_deref()), (Some("pic-0"), Some("pic-2")));
        assert_eq!(i.date, "2025-07-28 11:05");
        assert!(i.pano);
        assert_eq!(i.heading, Some(221.0));
        assert_eq!(i.at, crate::geo::project(2.3485, 48.8526));
        // The first photo of a sequence has no prev; no image is an error.
        let mut v2 = v.clone();
        v2["links"] = json!([{"rel": "next", "id": "pic-2"}]);
        assert_eq!(parse_panoramax_item(&v2).unwrap().prev, None);
        v2["assets"] = json!({});
        assert!(parse_panoramax_item(&v2).is_err());
        v2["assets"] = json!({"sd": {"href": "file:///etc/passwd"}});
        assert!(parse_panoramax_item(&v2).is_err());
    }

    #[test]
    fn mapillary_image() {
        let v = json!({
            "id": "22", "thumb_1024_url": "https://cdn/x.jpg", "captured_at": 1_600_000_000_000i64,
            "compass_angle": 10.0, "computed_compass_angle": 12.0,
            "geometry": {"type": "Point", "coordinates": [-2.4, 52.6]},
            "sequence": "s1", "is_pano": false, "creator": {"username": "mapper", "id": "9"}
        });
        let seq = parse_mapillary_sequence(&json!({"data": [{"id": "21"}, {"id": "22"}, {"id": 23}]}));
        assert_eq!(seq, ["21", "22", "23"]);
        let i = parse_mapillary_image(&v, &seq).unwrap();
        assert_eq!((i.prev.as_deref(), i.next.as_deref()), (Some("21"), Some("23")));
        assert_eq!((i.author.as_str(), i.heading, i.pano), ("mapper", Some(12.0), false));
        assert_eq!(i.date, "2020-09-13 12:26 UTC");
        assert_eq!(i.web_url(), "https://www.mapillary.com/app/?pKey=22");
        // Last of its sequence; or not in the list at all.
        assert_eq!(parse_mapillary_image(&v, &seq[..2]).unwrap().next, None);
        assert_eq!(parse_mapillary_image(&v, &[]).unwrap().prev, None);
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;

    /// A length-delimited protobuf field (short ones only).
    fn field(n: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![n << 3 | 2, body.len() as u8];
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn a_long_photo_id_is_not_rounded() {
        // An int64 and a uint64 value, both above 2^53.
        for wire_field in [4u8, 5] {
            let mut id = vec![wire_field << 3];
            let mut n = 28676088875339345u64;
            while n >= 0x80 {
                id.push(n as u8 | 0x80);
                n >>= 7;
            }
            id.push(n as u8);
            let mut feature = field(2, &[0, 0, 1, 1]);
            feature.extend([0x18, 1]);
            feature.extend(field(4, &[9, 0, 0]));
            let mut layer = field(1, b"image");
            layer.extend(field(2, &feature));
            layer.extend(field(3, b"id"));
            layer.extend(field(3, b"sequence_id"));
            layer.extend(field(4, &id));
            layer.extend(field(4, &field(1, b"seq")));
            let c = parse_tile(Service::Mapillary, 14, 0, 0, &field(3, &layer)).unwrap();
            assert_eq!(&*c.photos[0].id, "28676088875339345");
        }
    }
}
