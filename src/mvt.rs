//! A small Mapbox Vector Tile reader: line and point features and their
//! properties, enough for traffic flow tiles and street-level photo
//! coverage. Polygons are skipped.

use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
    Text(String),
    Num(f64),
    /// A whole number too big for `Num` to hold exactly (a long photo id).
    Int(i64),
    Bool(bool),
}

impl Prop {
    pub fn num(&self) -> Option<f64> {
        match self {
            Prop::Num(v) => Some(*v),
            Prop::Int(v) => Some(*v as f64),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Prop::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn truthy(&self) -> bool {
        match self {
            Prop::Bool(b) => *b,
            Prop::Num(v) => *v != 0.0,
            Prop::Int(v) => *v != 0,
            Prop::Text(s) => s == "true",
        }
    }
}

/// One line feature: its parts in tile units (0..extent, y down).
#[derive(Clone, Debug)]
pub struct Line {
    pub layer: String,
    pub extent: u32,
    pub props: HashMap<String, Prop>,
    pub parts: Vec<Vec<[f64; 2]>>,
}

/// One point feature (each point of a multi-point is its own), in tile
/// units (0..extent, y down).
#[derive(Clone, Debug)]
pub struct Point {
    pub layer: String,
    pub extent: u32,
    /// The feature's id field, when it has one.
    pub id: Option<u64>,
    pub props: HashMap<String, Prop>,
    pub at: [f64; 2],
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, i: 0 }
    }
    fn done(&self) -> bool {
        self.i >= self.b.len()
    }
    fn varint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let Some(&x) = self.b.get(self.i) else { bail!("vector tile cut short") };
            self.i += 1;
            v |= u64::from(x & 0x7f) << shift;
            if x < 0x80 {
                return Ok(v);
            }
        }
        bail!("bad varint in vector tile")
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let Some(s) = self.i.checked_add(n).and_then(|end| self.b.get(self.i..end)) else { bail!("vector tile cut short") };
        self.i += n;
        Ok(s)
    }
    /// The next field: number, wire type, and its value (varint, or the
    /// bytes of a length-delimited / fixed field).
    fn field(&mut self) -> Result<(u64, Field<'a>)> {
        let key = self.varint()?;
        let v = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 => Field::Bytes(self.bytes(8)?),
            2 => {
                let n = self.varint()? as usize;
                Field::Bytes(self.bytes(n)?)
            }
            5 => Field::Bytes(self.bytes(4)?),
            t => bail!("unknown wire type {t} in vector tile"),
        };
        Ok((key >> 3, v))
    }
}

enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn packed(b: &[u8]) -> Result<Vec<u32>> {
    let mut r = Reader::new(b);
    let mut out = Vec::new();
    while !r.done() {
        out.push(r.varint()? as u32);
    }
    Ok(out)
}

fn zigzag(v: u32) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// A whole number: a `Num` while an f64 holds it exactly.
fn whole(v: i64) -> Prop {
    if v.unsigned_abs() <= 1 << 53 {
        Prop::Num(v as f64)
    } else {
        Prop::Int(v)
    }
}

fn value(b: &[u8]) -> Result<Option<Prop>> {
    let mut r = Reader::new(b);
    let mut out = None;
    while !r.done() {
        out = match r.field()? {
            (1, Field::Bytes(s)) => Some(Prop::Text(String::from_utf8_lossy(s).into_owned())),
            (2, Field::Bytes(s)) if s.len() == 4 => Some(Prop::Num(f32::from_le_bytes(s.try_into().unwrap()) as f64)),
            (3, Field::Bytes(s)) if s.len() == 8 => Some(Prop::Num(f64::from_le_bytes(s.try_into().unwrap()))),
            (4 | 5, Field::Varint(v)) => Some(whole(v as i64)),
            // sint64: zigzag over all 64 bits.
            (6, Field::Varint(v)) => Some(whole((v >> 1) as i64 ^ -((v & 1) as i64))),
            (7, Field::Varint(v)) => Some(Prop::Bool(v != 0)),
            _ => out,
        };
    }
    Ok(out)
}

/// The line parts a geometry command list draws.
fn line_parts(cmds: &[u32]) -> Vec<Vec<[f64; 2]>> {
    let (mut x, mut y) = (0i64, 0i64);
    let mut parts: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut k = 0;
    while k < cmds.len() {
        let (id, count) = (cmds[k] & 7, (cmds[k] >> 3) as usize);
        k += 1;
        match id {
            1 | 2 => {
                for _ in 0..count {
                    let (Some(&dx), Some(&dy)) = (cmds.get(k), cmds.get(k + 1)) else { break };
                    k += 2;
                    x += zigzag(dx);
                    y += zigzag(dy);
                    if id == 1 {
                        parts.push(Vec::new());
                    }
                    if let Some(p) = parts.last_mut() {
                        p.push([x as f64, y as f64]);
                    }
                }
            }
            7 => {}
            _ => break,
        }
    }
    parts.retain(|p| p.len() >= 2);
    parts
}

/// The most property bytes one tile may copy into its features. Each
/// feature (and each point of a multi-point) gets its own copy of the
/// properties it names, so a small tile naming one big value from many
/// features could otherwise ask for terabytes.
const MAX_PROP_BYTES: usize = 64 * 1024 * 1024;

fn prop_size(k: &str, v: &Prop) -> usize {
    k.len() + 16 + if let Prop::Text(t) = v { t.len() } else { 0 }
}

/// Takes `n` bytes from `budget`, or errs once the tile has used it all.
fn spend(budget: &mut usize, n: usize) -> Result<()> {
    *budget = budget.checked_sub(n).ok_or_else(|| anyhow!("the vector tile's properties are too large"))?;
    Ok(())
}

/// One raw feature: its layer, extent, id, properties and geometry commands.
struct Raw<'t> {
    layer: &'t str,
    extent: u32,
    id: Option<u64>,
    props: HashMap<String, Prop>,
    geom: Vec<u32>,
}

/// Calls `f` for every feature of `want` type (1 point, 2 line) in a tile.
/// `f` is given the tile's remaining property budget, for any copies it
/// makes of a feature's properties.
fn each_feature(tile: &[u8], want: u64, mut f: impl FnMut(Raw<'_>, &mut usize) -> Result<()>) -> Result<()> {
    let mut budget = MAX_PROP_BYTES;
    let mut r = Reader::new(tile);
    while !r.done() {
        let (3, Field::Bytes(layer)) = r.field()? else { continue };
        let mut lr = Reader::new(layer);
        let (mut name, mut extent) = (String::new(), 4096u32);
        let (mut keys, mut values, mut features) = (Vec::new(), Vec::new(), Vec::new());
        while !lr.done() {
            match lr.field()? {
                (1, Field::Bytes(s)) => name = String::from_utf8_lossy(s).into_owned(),
                (2, Field::Bytes(s)) => features.push(s),
                (3, Field::Bytes(s)) => keys.push(String::from_utf8_lossy(s).into_owned()),
                (4, Field::Bytes(s)) => values.push(value(s)?),
                // Coordinates are divided by the extent: never 0.
                (5, Field::Varint(v)) => extent = v.clamp(1, u32::MAX as u64) as u32,
                _ => {}
            }
        }
        for feat in features {
            let mut fr = Reader::new(feat);
            let (mut id, mut tags, mut kind, mut geom) = (None, Vec::new(), 0u64, Vec::new());
            while !fr.done() {
                match fr.field()? {
                    (1, Field::Varint(v)) => id = Some(v),
                    (2, Field::Bytes(s)) => tags = packed(s)?,
                    (3, Field::Varint(v)) => kind = v,
                    (4, Field::Bytes(s)) => geom = packed(s)?,
                    _ => {}
                }
            }
            if kind != want {
                continue;
            }
            // Each feature keeps its own copy of the layer name.
            spend(&mut budget, name.len())?;
            let mut props = HashMap::new();
            for kv in tags.as_chunks::<2>().0 {
                if let (Some(k), Some(Some(v))) = (keys.get(kv[0] as usize), values.get(kv[1] as usize)) {
                    spend(&mut budget, prop_size(k, v))?;
                    props.insert(k.clone(), v.clone());
                }
            }
            f(Raw { layer: &name, extent, id, props, geom }, &mut budget)?;
        }
    }
    Ok(())
}

/// Every line feature in a tile.
pub fn lines(tile: &[u8]) -> Result<Vec<Line>> {
    let mut out = Vec::new();
    each_feature(tile, 2, |f, _| {
        let parts = line_parts(&f.geom);
        if !parts.is_empty() {
            out.push(Line { layer: f.layer.to_string(), extent: f.extent, props: f.props, parts });
        }
        Ok(())
    })?;
    Ok(out)
}

/// Every point feature in a tile (a multi-point gives one per point).
pub fn points(tile: &[u8]) -> Result<Vec<Point>> {
    let mut out = Vec::new();
    each_feature(tile, 1, |f, budget| {
        let size: usize = f.props.iter().map(|(k, v)| prop_size(k, v)).sum::<usize>() + f.layer.len();
        for at in point_list(&f.geom) {
            spend(budget, size)?;
            out.push(Point { layer: f.layer.to_string(), extent: f.extent, id: f.id, props: f.props.clone(), at });
        }
        Ok(())
    })?;
    Ok(out)
}

/// The points of a point geometry (MoveTo commands).
fn point_list(cmds: &[u32]) -> Vec<[f64; 2]> {
    let (mut x, mut y) = (0i64, 0i64);
    let mut out = Vec::new();
    let mut k = 0;
    while k < cmds.len() {
        let (id, count) = (cmds[k] & 7, (cmds[k] >> 3) as usize);
        k += 1;
        if id != 1 {
            break;
        }
        for _ in 0..count {
            let (Some(&dx), Some(&dy)) = (cmds.get(k), cmds.get(k + 1)) else { return out };
            k += 2;
            x += zigzag(dx);
            y += zigzag(dy);
            out.push([x as f64, y as f64]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn bytes_field(n: u64, b: &[u8], out: &mut Vec<u8>) {
        varint(n << 3 | 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }
    fn zz(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }

    #[test]
    fn sint_values_keep_all_64_bits() {
        // A photo id past 2^32, as a zigzag sint64 (field 6).
        let mut b = Vec::new();
        varint(6 << 3, &mut b);
        varint(zz(5_000_000_123), &mut b);
        assert!(matches!(value(&b).unwrap(), Some(Prop::Num(n)) if n == 5_000_000_123.0));
        let mut b = Vec::new();
        varint(6 << 3, &mut b);
        varint(zz(-7), &mut b);
        assert!(matches!(value(&b).unwrap(), Some(Prop::Num(n)) if n == -7.0));
    }

    #[test]
    fn a_huge_field_length_is_an_error_not_a_panic() {
        let mut b = Vec::new();
        varint(1 << 3 | 2, &mut b);
        varint(u64::MAX - 4, &mut b);
        assert!(value(&b).is_err());
    }

    #[test]
    fn reads_a_line_with_its_props() {
        let mut val_text = Vec::new();
        bytes_field(1, b"Local road", &mut val_text);
        let mut val_num = Vec::new();
        varint(3 << 3 | 1, &mut val_num);
        val_num.extend_from_slice(&0.25f64.to_le_bytes());
        let mut val_bool = Vec::new();
        varint(7 << 3, &mut val_bool);
        varint(1, &mut val_bool);

        let mut tags = Vec::new();
        for t in [0, 0, 1, 1, 2, 2] {
            varint(t, &mut tags);
        }
        // MoveTo(10,20) LineTo(+5,0) (+0,-3)
        let mut geom = Vec::new();
        for c in [1 | 1 << 3, zz(10), zz(20), 2 | 2 << 3, zz(5), zz(0), zz(0), zz(-3)] {
            varint(c, &mut geom);
        }
        let mut feat = Vec::new();
        bytes_field(2, &tags, &mut feat);
        varint(3 << 3, &mut feat);
        varint(2, &mut feat);
        bytes_field(4, &geom, &mut feat);

        let mut layer = Vec::new();
        bytes_field(1, b"Traffic flow", &mut layer);
        bytes_field(2, &feat, &mut layer);
        for k in ["road_type", "traffic_level", "road_closure"] {
            bytes_field(3, k.as_bytes(), &mut layer);
        }
        for v in [&val_text, &val_num, &val_bool] {
            bytes_field(4, v, &mut layer);
        }
        varint(5 << 3, &mut layer);
        varint(4096, &mut layer);
        let mut tile = Vec::new();
        bytes_field(3, &layer, &mut tile);

        let ls = lines(&tile).unwrap();
        assert_eq!(ls.len(), 1);
        let l = &ls[0];
        assert_eq!(l.layer, "Traffic flow");
        assert_eq!(l.extent, 4096);
        assert_eq!(l.parts, vec![vec![[10.0, 20.0], [15.0, 20.0], [15.0, 17.0]]]);
        assert_eq!(l.props["road_type"].text(), Some("Local road"));
        assert_eq!(l.props["traffic_level"].num(), Some(0.25));
        assert!(l.props["road_closure"].truthy());
    }

    #[test]
    fn reads_points_with_their_id() {
        let mut val = Vec::new();
        varint(5 << 3, &mut val);
        varint(42, &mut val);
        let mut tags = Vec::new();
        for t in [0, 0] {
            varint(t, &mut tags);
        }
        // MoveTo(100,200) then a multi-point MoveTo of two: (+1,+1) (-2,+3)
        let mut one = Vec::new();
        for c in [1 | 1 << 3, zz(100), zz(200)] {
            varint(c, &mut one);
        }
        let mut two = Vec::new();
        for c in [1 | 2 << 3, zz(1), zz(1), zz(-2), zz(3)] {
            varint(c, &mut two);
        }
        let mut layer = Vec::new();
        bytes_field(1, b"pictures", &mut layer);
        for (id, g) in [(7u64, &one), (8, &two)] {
            let mut feat = Vec::new();
            varint(1 << 3, &mut feat);
            varint(id, &mut feat);
            bytes_field(2, &tags, &mut feat);
            varint(3 << 3, &mut feat);
            varint(1, &mut feat);
            bytes_field(4, g, &mut feat);
            bytes_field(2, &feat, &mut layer);
        }
        bytes_field(3, b"heading", &mut layer);
        bytes_field(4, &val, &mut layer);
        let mut tile = Vec::new();
        bytes_field(3, &layer, &mut tile);

        let ps = points(&tile).unwrap();
        assert_eq!(ps.iter().map(|p| (p.id, p.at)).collect::<Vec<_>>(), vec![(Some(7), [100.0, 200.0]), (Some(8), [1.0, 1.0]), (Some(8), [-1.0, 4.0])]);
        assert_eq!(ps[0].layer, "pictures");
        assert_eq!(ps[1].props["heading"].num(), Some(42.0));
        // Points are not lines, and lines not points.
        assert!(lines(&tile).unwrap().is_empty());
    }

    #[test]
    fn a_cut_tile_is_an_error_not_a_panic() {
        assert!(lines(&[0x1a, 0x40, 0x01]).is_err());
    }

    /// A layer of `n` point features that all name one `big`-byte value.
    fn amplifying_tile(n: usize, big: usize, extent: u64) -> Vec<u8> {
        let mut feat = Vec::new();
        bytes_field(2, &[0, 0], &mut feat);
        varint(3 << 3, &mut feat);
        varint(1, &mut feat);
        bytes_field(4, &[9, 2, 2], &mut feat);
        let mut value = Vec::new();
        bytes_field(1, &vec![b'x'; big], &mut value);
        let mut layer = Vec::new();
        bytes_field(1, b"pts", &mut layer);
        for _ in 0..n {
            bytes_field(2, &feat, &mut layer);
        }
        bytes_field(3, b"k", &mut layer);
        bytes_field(4, &value, &mut layer);
        varint(5 << 3, &mut layer);
        varint(extent, &mut layer);
        let mut tile = Vec::new();
        bytes_field(3, &layer, &mut tile);
        tile
    }

    #[test]
    fn copies_of_one_big_value_are_refused() {
        // 1 MB named by 200 000 features would be 200 GB of copies.
        let tile = amplifying_tile(200_000, 1 << 20, 4096);
        assert!(tile.len() < 4 << 20);
        let t = std::time::Instant::now();
        assert!(points(&tile).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        // A few features naming it are fine.
        assert_eq!(points(&amplifying_tile(3, 1 << 20, 4096)).unwrap().len(), 3);
    }

    #[test]
    fn extent_zero_reads_as_one() {
        let p = points(&amplifying_tile(1, 1, 0)).unwrap();
        assert_eq!(p[0].extent, 1);
    }
}
