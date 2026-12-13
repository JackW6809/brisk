//! A small mutation fuzzer for the parsers that read untrusted bytes (map
//! server replies, vector tiles, files you open). Each parser gets mutated
//! copies of a valid input and must return Ok or Err, never panic.
//!
//! Ignored by default; run with
//! `cargo test --test fuzz_parsers -- --ignored --nocapture`
//! (BRISK_FUZZ_ROUNDS sets the rounds per seed; the default is 20000).

use std::panic::{catch_unwind, AssertUnwindSafe};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

const TOKENS: &[&[u8]] = &[
    b"<", b">", b"/>", b"\"", b"&amp;", b"&#0;", b"&#xFFFFFFFF;", b"<![CDATA[", b"<!DOCTYPE x [<!ENTITY a \"b\">]>", b"&a;",
    b"NaN", b"inf", b"-1", b"0", b"99999999999999999999", b"-9223372036854775808", b"1e308", b"{", b"}", b"[", b"]", b",",
    b":", b"null", b"\xff", b"\xf0\x9f\x98", b"\x00", b"\x80\x80\x80\x80\x80\x80\x80\x80\x80\x80\x01", b"\x7f", b"\x08\x00",
    b"\x0a\xff\xff\xff\x0f", b"<nd ref=\"1\"/>", b"<member type=\"way\" ref=\"1\" role=\"via\"/>", b"Mo-Fr", b"24/7", b"; ",
    b"||", b"PH off", b"sunrise-sunset", b"(", b")", b"\"\"",
];

fn mutate(rng: &mut Rng, seed: &[u8]) -> Vec<u8> {
    let mut v = seed.to_vec();
    for _ in 0..=rng.below(4) {
        let len = v.len();
        match rng.below(6) {
            0 if len > 0 => {
                let i = rng.below(len);
                v[i] = rng.next() as u8;
            }
            1 => {
                let i = rng.below(len + 1);
                v.insert(i, rng.next() as u8);
            }
            2 if len > 0 => {
                let a = rng.below(len);
                let b = (a + 1 + rng.below(16)).min(len);
                v.drain(a..b);
            }
            3 if len > 0 => {
                let a = rng.below(len);
                let b = (a + 1 + rng.below(64)).min(len);
                let chunk = v[a..b].to_vec();
                let i = rng.below(v.len() + 1);
                v.splice(i..i, chunk);
            }
            _ => {
                let t = TOKENS[rng.below(TOKENS.len())];
                let i = rng.below(len + 1);
                v.splice(i..i, t.iter().copied());
            }
        }
    }
    v
}

fn rounds() -> usize {
    std::env::var("BRISK_FUZZ_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20_000)
}

/// Runs `f` on mutated copies of each seed; returns the inputs that panicked.
fn fuzz(name: &str, seeds: &[&[u8]], f: impl Fn(&[u8])) -> Vec<Vec<u8>> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ name.len() as u64);
    let mut bad = Vec::new();
    for seed in seeds {
        for _ in 0..rounds() {
            let input = mutate(&mut rng, seed);
            if catch_unwind(AssertUnwindSafe(|| f(&input))).is_err() && bad.len() < 5 {
                bad.push(input);
            }
        }
    }
    eprintln!("{name}: {} panicking inputs kept", bad.len());
    for b in &bad {
        eprintln!("  {name} panics on {:?}", String::from_utf8_lossy(&b[..b.len().min(300)]));
    }
    bad
}

const OSM: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<osm version="0.6">
 <node id="1" version="1" lat="52.1" lon="-2.1"><tag k="highway" v="traffic_signals"/></node>
 <node id="2" version="2" lat="52.2" lon="-2.2"/>
 <node id="3" version="1" lat="52.3" lon="-2.3"/>
 <way id="10" version="1"><nd ref="1"/><nd ref="2"/><tag k="highway" v="residential"/><tag k="name" v="A &amp; B"/></way>
 <way id="11" version="1"><nd ref="2"/><nd ref="3"/><tag k="highway" v="residential"/></way>
 <relation id="20" version="1"><member type="way" ref="10" role="from"/><member type="node" ref="2" role="via"/><member type="way" ref="11" role="to"/><tag k="type" v="restriction"/><tag k="restriction" v="no_left_turn"/></relation>
</osm>"#;

const DIFF: &[u8] = br#"<diffResult version="0.6"><node old_id="-1" new_id="5" new_version="1"/><way old_id="-2" new_id="6" new_version="1"/><node old_id="7"/></diffResult>"#;

const GPX: &[u8] = br#"<?xml version="1.0"?><gpx version="1.1"><wpt lat="52.1" lon="-2.1"><name>Start</name></wpt><trk><name>Walk</name><trkseg><trkpt lat="52.1" lon="-2.1"/><trkpt lat="52.2" lon="-2.2"/></trkseg></trk><rte><rtept lat="52.0" lon="-2.0"/><rtept lat="52.05" lon="-2.05"/></rte></gpx>"#;

const KML: &[u8] = br#"<?xml version="1.0"?><kml><Document><Placemark><name>P</name><Point><coordinates>-2.1,52.1</coordinates></Point></Placemark><Placemark><name>L</name><LineString><coordinates>-2.1,52.1 -2.2,52.2</coordinates></LineString></Placemark><Placemark><Polygon><outerBoundaryIs><LinearRing><coordinates>0,0 1,0 1,1 0,0</coordinates></LinearRing></outerBoundaryIs></Polygon><ExtendedData><Data name="a"><value>b</value></Data></ExtendedData></Placemark></Document></kml>"#;

const GEOJSON: &[u8] = br#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"x","n":1},"geometry":{"type":"Point","coordinates":[-2.1,52.1]}},{"type":"Feature","properties":{},"geometry":{"type":"MultiLineString","coordinates":[[[0,0],[1,1]],[[2,2],[3,3]]]}},{"type":"Feature","properties":null,"geometry":{"type":"GeometryCollection","geometries":[{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}]}}]}"#;

const HISTORY: &[u8] = br#"<osm><node id="1" version="1" changeset="5" user="a" uid="1" timestamp="2024-01-02T03:04:05Z" visible="true" lat="1" lon="2"><tag k="a" v="b"/></node><node id="1" version="2" changeset="6" timestamp="2024-02-02T03:04:05Z" visible="false"/></osm>"#;

const NOTES: &[u8] = br#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[-2.1,52.1]},"properties":{"id":5,"status":"open","date_created":"2024-01-02 03:04:05 UTC","comments":[{"date":"2024-01-02 03:04:05 UTC","user":"a","action":"opened","text":"hi https://example.com/x"}]}}]}"#;

const OSMOSE: &[u8] = br#"{"issues":[{"id":"0f1e2d3c-aaaa-bbbb-cccc-000000000000","lat":52.1,"lon":-2.1,"item":1070,"class":1,"level":2}]}"#;

const HOURS: &[&[u8]] = &[
    b"Mo-Fr 08:00-18:00; Sa 09:00-12:00; Su,PH off",
    b"24/7",
    b"Mo-Su 10:00-02:00 \"late\"; Dec 25 off",
    b"Tu,Th[1,-1] 09:00-12:00,13:00-17:30",
];

/// A vector tile with a line layer and a point layer (MVT v2 protobuf).
fn mvt_tile() -> Vec<u8> {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
        varint(out, field << 3 | 2);
        varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }
    fn packed(v: &[u32]) -> Vec<u8> {
        let mut o = Vec::new();
        for &x in v {
            varint(&mut o, x as u64);
        }
        o
    }
    let zz = |v: i32| ((v << 1) ^ (v >> 31)) as u32;
    let layer = |name: &str, kind: u64, geom: Vec<u32>| {
        let mut f = Vec::new();
        varint(&mut f, 1 << 3);
        varint(&mut f, 7);
        bytes(&mut f, 2, &packed(&[0, 0]));
        varint(&mut f, 3 << 3);
        varint(&mut f, kind);
        bytes(&mut f, 4, &packed(&geom));
        let mut value = Vec::new();
        bytes(&mut value, 1, b"seq-1");
        let mut l = Vec::new();
        varint(&mut l, 15 << 3);
        varint(&mut l, 2);
        bytes(&mut l, 1, name.as_bytes());
        bytes(&mut l, 2, &f);
        bytes(&mut l, 3, b"id");
        bytes(&mut l, 4, &value);
        varint(&mut l, 5 << 3);
        varint(&mut l, 4096);
        l
    };
    let line = layer("sequence", 2, vec![9, zz(10), zz(10), 2 << 3 | 2, zz(100), zz(0), zz(0), zz(100)]);
    let point = layer("image", 1, vec![2 << 3 | 1, zz(5), zz(5), zz(7), zz(7)]);
    let mut tile = Vec::new();
    bytes(&mut tile, 3, &line);
    bytes(&mut tile, 3, &point);
    tile
}

#[test]
#[ignore]
fn parsers_never_panic() {
    let tile = mvt_tile();
    assert!(!brisk::mvt::lines(&tile).unwrap().is_empty(), "the seed tile must decode");
    let mut bad = 0;
    bad += fuzz("osm xml", &[OSM], |b| {
        if let Ok(g) = brisk::osm::xml::parse_osm(b) {
            let mut s = brisk::osm::Store::new();
            s.merge_loaded(g);
            for n in [1, 2, 3] {
                s.split_ways_at(n, None);
            }
        }
    })
    .len();
    bad += fuzz("diff result", &[DIFF], |b| drop(brisk::osm::xml::parse_diff_result(b))).len();
    bad += fuzz("history", &[HISTORY], |b| drop(brisk::osm::history::parse_history(b))).len();
    bad += fuzz("gpx", &[GPX], |b| drop(brisk::custom_data::parse_gpx(b))).len();
    bad += fuzz("kml", &[KML], |b| drop(brisk::custom_data::parse_kml(b))).len();
    bad += fuzz("geojson", &[GEOJSON], |b| drop(brisk::custom_data::parse("x.geojson", b))).len();
    bad += fuzz("mvt", &[&tile], |b| {
        let _ = brisk::mvt::lines(b);
        let _ = brisk::mvt::points(b);
        let _ = brisk::streetlevel::parse_tile(brisk::streetlevel::Service::Mapillary, 14, 8000, 5000, b);
    })
    .len();
    bad += fuzz("notes", &[NOTES], |b| drop(brisk::notes::parse_collection(&String::from_utf8_lossy(b)))).len();
    bad += fuzz("osmose", &[OSMOSE], |b| drop(brisk::osmose::parse_issues(&String::from_utf8_lossy(b)))).len();
    bad += fuzz("opening_hours", HOURS, |b| drop(brisk::opening_hours::parse(&String::from_utf8_lossy(b)))).len();
    assert_eq!(bad, 0, "some parsers panicked; see the inputs above");
}
