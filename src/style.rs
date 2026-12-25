//! Map styling, following iD's CSS (css/25_areas.css, 30_highways.css,
//! 40_railways.css, 45_waterways.css, 50_misc.css, svg/vertices.js), and
//! building the GPU geometry from it.

use crate::geo::project;
use crate::osm::{Id, Store, Tags};
use crate::render::{AreaDraw, Band, Geometry, Seg, BUTT, KIND_ARROWS, KIND_LINE, KIND_VERTEX};

pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    u32::from_le_bytes([r, g, b, a])
}

/// An opaque colour from 0xRRGGBB.
pub const fn hex(c: u32) -> u32 {
    rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255)
}

/// One pass of a line: colour, width (normal / low zoom), dash.
#[derive(Clone, Copy, Debug)]
pub struct Pass {
    pub color: u32,
    pub w: f32,
    pub w_lo: f32,
    pub dash: Option<(f32, f32)>,
    /// A second on/off pair for iD's four-value dash arrays (fences
    /// 15,5,1,5; walls 16,3,9,3; boundaries 20,5,5,5).
    pub dash2: Option<(f32, f32)>,
}

impl Pass {
    /// Sets a plain two-value dash (or none), dropping any second pair.
    pub fn set_dash(&mut self, dash: Option<(f32, f32)>) {
        self.dash = dash;
        self.dash2 = None;
    }
}

/// A solid line pass.
pub const fn pass(color: u32, w: f32, w_lo: f32) -> Pass {
    Pass { color, w, w_lo, dash: None, dash2: None }
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub casing: Option<Pass>,
    pub stroke: Pass,
    /// Higher ranks draw on top (iD's highway_stack order).
    pub rank: i32,
}

/// iD's road width classes: (casing, stroke) at normal and low zoom.
#[derive(Clone, Copy)]
enum Width {
    Wide,
    Narrow,
    Path,
}

fn widths(w: Width) -> ((f32, f32), (f32, f32)) {
    match w {
        Width::Wide => ((10.0, 7.0), (8.0, 5.0)),
        Width::Narrow => ((7.0, 5.0), (5.0, 3.0)),
        Width::Path => ((5.0, 3.0), (3.0, 1.0)),
    }
}

fn road(stroke: u32, casing: u32, w: Width, rank: i32) -> Style {
    let ((cw, cl), (sw, sl)) = widths(w);
    Style { casing: Some(pass(hex(casing), cw, cl)), stroke: pass(hex(stroke), sw, sl), rank }
}

fn dashed(mut s: Style, on: f32, off: f32) -> Style {
    s.stroke.set_dash(Some((on, off)));
    s
}

fn plain(color: u32, w: f32, w_lo: f32, rank: i32) -> Style {
    Style { casing: None, stroke: pass(color, w, w_lo), rank }
}

/// iD's lifecycle prefixes and values (osmLifecyclePrefixes).
const LIFECYCLE: &[&str] = &[
    "proposed", "planned", "construction", "disused", "abandoned", "was", "dismantled", "razed", "demolished",
    "destroyed", "removed", "obliterated", "intermittent",
];

/// iD's line status (svgTagClasses): `highway=construction`,
/// `railway=abandoned`, `abandoned:railway=rail`, `railway=rail +
/// disused=yes` and so on. Returns the primary key and the status.
fn line_status(tags: &Tags) -> (Option<&'static str>, Option<&'static str>) {
    const PRIMARIES: &[&str] = &[
        "building", "highway", "railway", "waterway", "aeroway", "aerialway", "piste:type", "boundary", "power",
        "amenity", "natural", "landuse", "leisure", "military", "place", "man_made", "route", "attraction",
        "roller_coaster", "building:part", "indoor", "climbing",
    ];
    let get = |k: &str| tags.get(k).map(|s| s.as_str()).filter(|v| *v != "no");
    let mut primary = None;
    let mut status;
    if let Some(k) = PRIMARIES.iter().find(|k| get(k).is_some()) {
        primary = Some(*k);
        status = LIFECYCLE.iter().find(|s| get(k) == Some(**s)).copied();
    } else {
        status = LIFECYCLE.iter().find(|s| PRIMARIES.iter().any(|k| get(&format!("{s}:{k}")).is_some())).copied();
    }
    if status.is_none() {
        for s in LIFECYCLE {
            match get(s) {
                Some("yes") => status = Some(*s),
                Some(v) if primary == Some(v) => status = Some(*s),
                Some(v) if primary.is_none() => {
                    if let Some(k) = PRIMARIES.iter().find(|k| **k == v) {
                        status = Some(*s);
                        primary = Some(*k);
                    }
                }
                _ => {}
            }
            if status.is_some() {
                break;
            }
        }
    }
    (primary, status)
}

/// iD's road surface class for the casing: "unpaved" and "semipaved"
/// casings are dashed (svgTagClasses, 50_misc.css).
fn surface_class(tags: &Tags) -> &'static str {
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    let mut surface = if get("highway") == Some("track") { "unpaved" } else { "paved" };
    if let Some(v) = get("tracktype") {
        surface = if v == "grade1" { "paved" } else { "unpaved" };
    }
    if let Some(v) = get("surface") {
        surface = if matches!(v, "paved" | "asphalt" | "concrete" | "chipseal" | "concrete:lanes" | "concrete:plates") {
            "paved"
        } else {
            "unpaved"
        };
        if matches!(v, "cobblestone" | "cobblestone:flattened" | "unhewn_cobblestone" | "sett" | "paving_stones" | "metal" | "wood") {
            surface = "semipaved";
        }
    }
    surface
}

const PATH_HIGHWAYS: &[&str] = &["path", "footway", "cycleway", "bridleway", "pedestrian", "corridor", "steps", "ladder"];

/// iD's way layer (osmWay.layer): the layer tag, clamped, or the layer
/// implied by bridge, tunnel, waterway, power line and so on. Lines below
/// layer 0 draw under the area fills, as iD's "covered" group.
pub fn way_layer(tags: &Tags) -> i32 {
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    if let Some(l) = get("layer").and_then(|v| v.trim().parse::<f64>().ok()).filter(|l| l.is_finite()) {
        return l.clamp(-10.0, 10.0).trunc() as i32;
    }
    if get("covered") == Some("yes") {
        return -1;
    }
    match get("location") {
        Some("overground") => return 1,
        Some("underground") => return -1,
        Some("underwater") => return -10,
        _ => {}
    }
    if matches!(get("power"), Some("line" | "minor_line")) || tags.contains_key("aerialway") {
        return 10;
    }
    // As iD, but "no" doesn't count (iD treats any value as set, so a
    // tunnel=no road would sink under the area fills).
    let set = |k: &str| get(k).is_some_and(|v| v != "no");
    if set("bridge") {
        return 1;
    }
    if set("cutting") || set("tunnel") || tags.contains_key("waterway") {
        return -1;
    }
    if get("man_made") == Some("pipeline") || tags.contains_key("boundary") {
        return -10;
    }
    0
}

/// iD's one-way marker colour: grey on railways, white on runways and
/// construction bridges, #333 otherwise.
pub fn arrow_colour(tags: &Tags) -> u32 {
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    if (get("highway") == Some("construction") && tags.contains_key("bridge")) || get("aeroway") == Some("runway") {
        rgba(255, 255, 255, 255)
    } else if get("highway") == Some("pedestrian") || (tags.contains_key("railway") && !tags.contains_key("highway")) {
        rgba(0xee, 0xee, 0xee, 255)
    } else {
        ARROW
    }
}

fn set_alpha(c: u32, a: u8) -> u32 {
    let [r, g, b, _] = c.to_le_bytes();
    rgba(r, g, b, a)
}

fn with_alpha(c: u32, a: f32) -> u32 {
    let [r, g, b, a0] = c.to_le_bytes();
    rgba(r, g, b, (a0 as f32 * a).round() as u8)
}

pub fn way_style(tags: &Tags) -> Style {
    // A plugin's roads use its own colours.
    if let Some(s) = crate::appearance::way_style(tags) {
        return s;
    }
    let base = base_style(tags);
    let mut s = base;
    let get = |k: &str| tags.get(k).map(|s| s.as_str()).filter(|v| *v != "no");
    let (primary, status) = line_status(tags);
    let h = get("highway").filter(|_| primary == Some("highway"));
    let road_construction = h.is_some() && status == Some("construction");
    let bridge = get("bridge").is_some();
    // The modifiers below follow 50_misc.css in cascade order: later rules
    // (or more specific ones) win.
    // Bridges: a wide see-through black casing (`!important` colour).
    if bridge {
        const NARROW: &[&str] =
            &["living_street", "path", "corridor", "pedestrian", "service", "track", "steps", "ladder", "footway", "cycleway", "bridleway"];
        let narrow = primary == Some("railway") || h.is_some_and(|h| NARROW.contains(&h));
        let (w, w_lo) = if narrow { (10.0, 6.0) } else { (16.0, 10.0) };
        s.casing = Some(Pass { color: rgba(0, 0, 0, 153), w, w_lo, dash: None, dash2: None });
    }
    // Tunnels and underground lines are faded; their casing is solid.
    if get("tunnel").is_some() || matches!(get("location"), Some("underground" | "underwater")) {
        s.stroke.color = with_alpha(s.stroke.color, 0.3);
        if let Some(c) = &mut s.casing {
            c.color = set_alpha(c.color, 128);
            c.set_dash(None);
        }
    }
    // Embankments and cuttings: a wide dotted black casing.
    if get("embankment").is_some() || get("cutting").is_some() {
        s.casing = Some(Pass { color: rgba(0, 0, 0, 128), w: 22.0, w_lo: 10.0, dash: Some((2.0, 4.0)), dash2: None });
    }
    // Unpaved and semipaved road casings are dashed (unpaved ones light
    // grey, unless a bridge keeps them black).
    if (h.is_some_and(|h| !PATH_HIGHWAYS.contains(&h)) || primary == Some("aeroway")) && !road_construction {
        if let Some(c) = &mut s.casing {
            match surface_class(tags) {
                "unpaved" => {
                    if !bridge {
                        c.color = set_alpha(hex(0xcccccc), c.color.to_le_bytes()[3]);
                    }
                    c.set_dash(Some((4.0, 4.0)));
                }
                "semipaved" => c.set_dash(Some((6.0, 2.0))),
                _ => {}
            }
        }
    }
    // Lifecycle (proposed, abandoned, ...): dashed casing and stroke, except
    // disused.
    if status.is_some_and(|st| st != "disused") {
        s.stroke.set_dash(Some((7.0, 3.0)));
        if let Some(c) = &mut s.casing {
            c.set_dash(Some((7.0, 3.0)));
        }
    }
    // Roads under construction keep their own look over all of the above:
    // a solid white casing (black on a bridge) and the orange dashes.
    if road_construction {
        s.stroke = base.stroke;
        if let (Some(c), Some(b)) = (&mut s.casing, base.casing) {
            c.w = b.w;
            c.w_lo = b.w_lo;
            c.set_dash(None);
            if !bridge {
                c.color = set_alpha(b.color, c.color.to_le_bytes()[3]);
            }
        }
    }
    s
}

fn base_style(tags: &Tags) -> Style {
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    let (primary, status) = line_status(tags);
    if let Some(h) = get("highway") {
        let service = get("service");
        let foot_designated = get("foot") == Some("designated");
        let crossing = get("footway") == Some("crossing") || get("cycleway") == Some("crossing");
        let marked = matches!(get("crossing"), Some("marked" | "zebra" | "traffic_signals" | "uncontrolled"))
            || get("crossing:markings").is_some_and(|v| v != "no");
        // Lifecycle highways: construction is orange and white. A highway
        // whose value is itself a status (highway=proposed, =abandoned)
        // has no class of its own in iD, so it keeps the default grey,
        // path-sized when the planned road is a path; `highway=primary +
        // proposed=yes` keeps its primary colours (dashed in way_style).
        if primary == Some("highway") && (status == Some("construction") || LIFECYCLE.contains(&h)) {
            let small = |k: &str| get(k).is_some_and(|v| matches!(v, "path" | "footway" | "cycleway" | "bridleway" | "corridor" | "steps" | "ladder"));
            match status {
                Some("construction") => {
                    let s = if small("construction") {
                        Style { casing: Some(pass(hex(0xffffff), 5.0, 5.0)), stroke: pass(hex(0xfc6c14), 4.0, 4.0), rank: 87 }
                    } else {
                        road(0xfc6c14, 0xffffff, Width::Wide, 87)
                    };
                    return dashed(s, 10.0, 10.0);
                }
                Some(_) => {
                    let mut s = road(0xcccccc, 0x444444, Width::Wide, 85);
                    if small("proposed") {
                        s.casing = Some(pass(hex(0x444444), 4.5, 4.5));
                        s.stroke = pass(hex(0xcccccc), 3.0, 3.0);
                    }
                    return s;
                }
                None => {}
            }
        }
        // Rank follows iD's highway_stack (motorway 0 ... footway 12), inverted.
        let s = match h {
            "motorway" => road(0xcf2081, 0x70372f, Width::Wide, 100),
            "motorway_link" => road(0xcf2081, 0x70372f, Width::Narrow, 99),
            "trunk" => road(0xdd2f22, 0x70372f, Width::Wide, 98),
            "trunk_link" => road(0xdd2f22, 0x70372f, Width::Narrow, 97),
            "primary" => road(0xf99806, 0x70372f, Width::Wide, 96),
            "primary_link" => road(0xf99806, 0x70372f, Width::Narrow, 95),
            "secondary" => road(0xf3f312, 0x70372f, Width::Wide, 94),
            "secondary_link" => road(0xf3f312, 0x70372f, Width::Narrow, 94),
            "tertiary" => road(0xfff9b3, 0x70372f, Width::Wide, 93),
            "tertiary_link" => road(0xfff9b3, 0x70372f, Width::Narrow, 93),
            "unclassified" => road(0xddccaa, 0x444444, Width::Wide, 92),
            "residential" => road(0xffffff, 0x444444, Width::Wide, 91),
            "living_street" => road(0xcccccc, 0xffffff, Width::Narrow, 91),
            "pedestrian" => {
                let mut s = road(0xffffff, 0x998888, Width::Wide, 88);
                s.stroke.w = 3.5;
                s.stroke.w_lo = 2.0;
                dashed(s, 6.0, 6.0)
            }
            "service" => {
                let stroke = match service {
                    Some("parking_aisle") => 0xcccac7,
                    Some("driveway") => 0xfff6e4,
                    Some("emergency_access") => 0xddb2aa,
                    Some(_) => 0xddccaa,
                    None => 0xffffff,
                };
                let mut s = road(stroke, 0x666666, Width::Narrow, 90);
                if service == Some("driveway") {
                    s.casing = Some(pass(hex(0x666666), 6.25, 4.25));
                    s.stroke.w = 4.25;
                    s.stroke.w_lo = 2.25;
                }
                s
            }
            // busway has no style of its own in iD: the default grey road.
            "busway" => road(0xcccccc, 0x444444, Width::Wide, 89),
            "bus_guideway" => road(0xddccaa, 0x666666, Width::Narrow, 89),
            "track" => road(0xc5b59f, 0x746f6f, Width::Narrow, 87),
            "road" => road(0x9e9e9e, 0x666666, Width::Narrow, 87),
            "footway" | "cycleway" | "bridleway" | "path" => {
                let access_aisle = get("footway") == Some("access_aisle");
                let stroke = if access_aisle {
                    0x4c4444
                } else if crossing {
                    match (h, marked) {
                        ("cycleway", true) => 0x446077,
                        (_, true) => 0x4c4444,
                        _ => 0x776a6a,
                    }
                } else {
                    match h {
                        "cycleway" if foot_designated => 0xb458ed,
                        "path" if get("bicycle") == Some("designated") && foot_designated => 0xb458ed,
                        "cycleway" => 0x58a9ed,
                        "bridleway" => 0xe06d5f,
                        "footway" if get("footway") == Some("sidewalk") => 0xd4b4b4,
                        "path" if get("bridge") == Some("boardwalk") => 0xddccaa,
                        _ => 0x998888,
                    }
                };
                let platform = h == "footway" && (get("public_transport") == Some("platform") || get("man_made") == Some("pier"));
                let casing = if h == "path" || crossing || access_aisle || platform { 0xddccaa } else { 0xffffff };
                let s = road(stroke, casing, Width::Path, 86);
                if access_aisle {
                    dashed(s, 4.0, 2.0)
                } else if crossing {
                    if marked {
                        dashed(s, 6.0, 3.0)
                    } else {
                        dashed(s, 6.0, 4.0)
                    }
                } else {
                    dashed(s, 6.0, 6.0)
                }
            }
            "steps" | "ladder" => dashed(road(0x81d25c, 0xffffff, Width::Path, 86), 3.0, 3.0),
            "corridor" => dashed(road(0xffffff, 0x8cd05f, Width::Path, 86), 2.0, 8.0),
            _ => road(0xcccccc, 0x444444, Width::Wide, 85),
        };
        return s;
    }
    // Every other line sits level with motorways in iD's stack (score 0):
    // within a layer, railways, barriers and the like draw over roads.
    const TOP: i32 = 100;
    if let Some(r) = get("railway") {
        if r == "platform" || r == "platform_edge" {
            return plain(hex(0xddccaa), 2.0, 2.0, TOP);
        }
        let (casing, stroke) = if status == Some("disused") {
            (0x808080, 0xeeeeee)
        } else if status.is_some() {
            (0x999999, 0xeeeeee)
        } else if tags.contains_key("service") {
            (0x666666, 0xddccaa)
        } else if r == "subway" {
            (0x222222, 0xbbbbbb)
        } else {
            (0x555555, 0xeeeeee)
        };
        let s = Style { casing: Some(pass(hex(casing), 7.0, 5.0)), stroke: pass(hex(stroke), 2.0, 2.0), rank: TOP };
        return dashed(s, 10.0, 8.0);
    }
    if let Some(w) = get("waterway") {
        let wide = matches!(w, "river" | "flowline");
        let (cw, sw) = if wide { ((10.0, 7.0), (8.0, 5.0)) } else { ((7.0, 5.0), (5.0, 3.0)) };
        let stroke = match w {
            "ditch" => hex(0x3399aa),
            "flowline" => rgba(0x77, 0xdd, 0xdd, 128),
            _ => hex(0x77dddd),
        };
        let casing = (w != "flowline").then(|| pass(hex(0x444444), cw.0, cw.1));
        return Style { casing, stroke: pass(stroke, sw.0, sw.1), rank: TOP };
    }
    if let Some(a) = get("aeroway") {
        match a {
            "runway" => {
                let s = Style { casing: Some(pass(hex(0x000000), 10.0, 7.0)), stroke: pass(hex(0xffffff), 2.0, 2.0), rank: TOP };
                return dashed(s, 24.0, 48.0);
            }
            "taxiway" => return Style { casing: Some(pass(hex(0x666666), 7.0, 5.0)), stroke: pass(hex(0xffff00), 5.0, 3.0), rank: TOP },
            _ => {}
        }
    }
    if get("aerialway").is_some() {
        return Style { casing: Some(pass(hex(0x444444), 7.0, 5.0)), stroke: pass(hex(0xcc5555), 5.0, 3.0), rank: TOP };
    }
    if get("piste:type").is_some() {
        return Style { casing: Some(pass(hex(0x444444), 7.0, 5.0)), stroke: pass(hex(0xaa99dd), 5.0, 3.0), rank: TOP };
    }
    if get("route") == Some("ferry") {
        return Style { casing: None, stroke: Pass { color: hex(0x58a9ed), w: 3.0, w_lo: 2.0, dash: Some((12.0, 8.0)), dash2: None }, rank: TOP };
    }
    if let Some(b) = get("barrier").filter(|b| *b != "no") {
        let (dash, dash2) = if matches!(b, "wall" | "retaining_wall" | "city_wall") { ((16.0, 3.0), (9.0, 3.0)) } else { ((15.0, 5.0), (1.0, 5.0)) };
        // Hedges keep the green of 25_areas.css but share the barrier
        // width and dashes.
        let color = if b == "hedge" { rgba(140, 208, 95, 255) } else { hex(0xdddddd) };
        return Style { casing: None, stroke: Pass { color, w: 3.0, w_lo: 2.0, dash: Some(dash), dash2: Some(dash2) }, rank: TOP };
    }
    if matches!(get("man_made"), Some("groyne" | "breakwater")) {
        return Style { casing: None, stroke: Pass { color: hex(0xdddddd), w: 3.0, w_lo: 2.0, dash: Some((15.0, 5.0)), dash2: Some((1.0, 5.0)) }, rank: TOP };
    }
    if get("power").is_some() {
        return plain(hex(0x939393), 2.0, 2.0, TOP);
    }
    if get("man_made") == Some("pipeline") {
        let s = Style { casing: Some(pass(hex(0x666666), 7.0, 5.0)), stroke: pass(hex(0xcbd0d8), 5.0, 3.0), rank: TOP };
        return dashed(s, 80.0, 1.25);
    }
    if let Some(b) = get("boundary") {
        let casing = if matches!(b, "protected_area" | "national_park") { 0xb0e298 } else { 0x82b5fe };
        let mut s = dashed(Style { casing: Some(pass(hex(casing), 6.0, 6.0)), stroke: pass(hex(0xffffff), 2.0, 2.0), rank: TOP }, 20.0, 5.0);
        s.stroke.dash2 = Some((5.0, 5.0));
        return s;
    }
    if get("golf") == Some("cartpath") {
        return road(0xddccaa, 0x666666, Width::Narrow, TOP);
    }
    if get("natural") == Some("tree_row") {
        return plain(rgba(140, 208, 95, 255), 5.0, 3.0, TOP);
    }
    if let Some((stroke, _)) = area_colors(tags) {
        // An area-type tag on an unclosed way: iD draws a 2 px line in the
        // area's edge colour.
        return plain(stroke, 2.0, 2.0, TOP);
    }
    // Untagged or unknown lines.
    plain(hex(0xffffff), 2.0, 2.0, TOP)
}

// ------------------------------------------------------------------ areas

/// iD's osmAreaKeysExceptions: tags that make a closed way an area even
/// though their key usually draws lines.
pub fn area_exception(k: &str, v: &str) -> bool {
    matches!(
        (k, v),
        ("highway", "elevator" | "rest_area" | "services")
            | ("public_transport", "platform")
            | ("railway", "platform" | "roundhouse" | "station" | "traverser" | "turntable" | "wash" | "ventilation_shaft")
            | ("waterway", "dam")
            | ("amenity", "bicycle_parking")
    )
}

/// True when a closed way with these tags is an area (iD's areaKeys,
/// simplified). As in iD, one tag that suggests an area is enough, whatever
/// else is there: a fenced school is still a school's grounds. `highway`,
/// `barrier` and `railway` only fail to suggest one.
pub fn is_area(tags: &Tags) -> bool {
    match tags.get("area").map(String::as_str) {
        Some("yes") => return true,
        Some("no") => return false,
        _ => {}
    }
    let line = ["highway", "barrier", "railway"].iter().any(|k| tags.contains_key(*k));
    tags.iter().any(|(k, v)| area_exception(k, v) || suggests_area(k, v) && !(line && along_the_line(k, v)))
}

/// Keys that make a closed way an area, unless the value is one for lines.
fn suggests_area(k: &str, v: &str) -> bool {
    match k {
        "natural" => !matches!(v, "coastline" | "cliff" | "tree_row" | "ridge" | "arete" | "valley" | "earth_bank"),
        "waterway" => matches!(v, "riverbank" | "dock" | "boatyard" | "dam" | "fuel"),
        "man_made" => !matches!(v, "pipeline" | "embankment" | "cutline" | "groyne" | "breakwater" | "pier"),
        "boundary" => v != "administrative",
        "building" | "building:part" | "landuse" | "leisure" | "amenity" | "shop" | "tourism" | "place" | "aeroway" | "historic"
        | "office" | "craft" | "healthcare" | "military" | "public_transport" | "playground" | "golf" | "power" | "emergency"
        | "club" | "indoor" | "water" | "parking" => true,
        _ => false,
    }
}

/// On a road, rail or fence, a tag that describes the line itself and not
/// something it surrounds: the values iD's line presets use under an area
/// key, and access values (`emergency=yes`).
fn along_the_line(k: &str, v: &str) -> bool {
    matches!(v, "no" | "designated")
        || matches!(
            (k, v),
            ("emergency", "yes")
                | ("aeroway", "jet_bridge" | "parking_position" | "runway" | "taxiway")
                | ("amenity", "bench" | "weighbridge")
                | ("golf", "cartpath" | "hole" | "path")
                | ("historic", "yes" | "ruins")
                | ("indoor", "yes" | "corridor" | "wall")
                | ("leisure", "slipway" | "track")
                | ("military", "trench")
                | ("power", "cable" | "line" | "minor_line" | "portal")
                | ("tourism", "artwork" | "attraction")
        )
}

/// iD's area colours: (1 px stroke, inner band fill).
pub fn area_colors(tags: &Tags) -> Option<(u32, u32)> {
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    let pair = |r: u8, g: u8, b: u8, a: f32| Some((rgba(r, g, b, 255), rgba(r, g, b, (a * 255.0) as u8)));
    let green = pair(140, 208, 95, 0.3);
    let yellow = Some((rgba(255, 255, 148, 191), rgba(255, 255, 148, 64)));
    let landuse = get("landuse");
    let natural = get("natural");
    let leisure = get("leisure");
    let amenity = get("amenity");
    let sport = get("sport");

    if get("building").is_some() || get("building:part").is_some() {
        return pair(224, 110, 95, 0.3);
    }
    if leisure == Some("pitch") && matches!(sport, Some("beachvolleyball" | "baseball" | "softball")) {
        return yellow;
    }
    if leisure == Some("pitch") && matches!(sport, Some("basketball" | "skateboard")) {
        return pair(170, 170, 170, 0.5);
    }
    if matches!(natural, Some("water" | "bay" | "strait"))
        || matches!(amenity, Some("fountain"))
        || matches!(leisure, Some("swimming_pool"))
        || matches!(landuse, Some("basin" | "reservoir"))
        || get("waterway") == Some("riverbank")
    {
        return pair(119, 211, 222, 0.3);
    }
    if leisure == Some("track")
        || matches!(natural, Some("beach" | "sand" | "scrub"))
        || matches!(amenity, Some("childcare" | "kindergarten" | "school" | "college" | "university" | "research_institute"))
    {
        return yellow;
    }
    if matches!(landuse, Some("cemetery" | "farmland" | "meadow" | "orchard" | "plant_nursery" | "vineyard")) {
        return pair(191, 232, 63, 0.3);
    }
    if matches!(landuse, Some("forest" | "grass" | "recreation_ground" | "village_green" | "flowerbed"))
        || matches!(leisure, Some("garden" | "golf_course" | "nature_reserve" | "park" | "pitch"))
        || get("barrier") == Some("hedge")
        || get("golf").is_some()
    {
        return green;
    }
    if natural == Some("wetland") {
        return pair(153, 225, 170, 0.3);
    }
    if matches!(natural, Some("bare_rock" | "cliff" | "rock" | "scree" | "stone" | "shingle"))
        || matches!(amenity, Some("parking"))
        || matches!(landuse, Some("railway" | "quarry"))
    {
        return Some((rgba(170, 170, 170, 255), rgba(140, 140, 140, 128)));
    }
    if natural.is_some() {
        return green;
    }
    // Gold: residential, and anything under construction (iD's
    // tag-status-construction: landuse=construction, construction=yes;
    // not `landuse=commercial + construction=commercial`).
    if matches!(landuse, Some("residential")) || line_status(tags).1 == Some("construction") {
        return pair(196, 189, 25, 0.3);
    }
    if matches!(landuse, Some("retail" | "commercial" | "landfill" | "military")) || get("military").is_some() {
        return pair(214, 136, 26, 0.3);
    }
    if matches!(landuse, Some("industrial")) || get("power") == Some("plant") {
        return pair(228, 164, 245, 0.3);
    }
    if matches!(landuse, Some("farmyard")) || leisure == Some("horse_riding") {
        return pair(245, 220, 186, 0.3);
    }
    // Pedestrian squares and other highway areas (area=yes or a
    // multipolygon), grey as in iD.
    if get("highway").is_some() {
        return pair(140, 140, 140, 0.3);
    }
    if get("playground").is_some() {
        return pair(170, 90, 220, 0.3);
    }
    if landuse.is_some() || leisure.is_some() || amenity.is_some() || is_area(tags) {
        // iD's default light grey area.
        return Some((rgba(170, 170, 170, 255), rgba(255, 255, 255, 77)));
    }
    None
}

// ------------------------------------------------------------------ build

/// Oneway direction: Some(false) forward, Some(true) backwards (iD's
/// isOneWay, osmOneWayForwardTags / osmOneWayBackwardTags).
pub fn oneway(tags: &Tags) -> Option<bool> {
    if let Some(v) = crate::appearance::osm_view(tags) {
        return oneway(&v);
    }
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    match get("oneway") {
        Some("no") => return None,
        Some("-1") => return Some(true),
        Some("yes" | "1" | "true" | "reversible" | "alternating") => return Some(false),
        _ => {}
    }
    match get("conveying") {
        Some("backward") => return Some(true),
        Some("forward" | "reversible") => return Some(false),
        _ => {}
    }
    let forward = matches!(get("junction"), Some("roundabout" | "circular"))
        || get("highway") == Some("motorway")
        || matches!(
            get("aerialway"),
            Some("chair_lift" | "drag_lift" | "j-bar" | "magic_carpet" | "mixed_lift" | "platter" | "rope_tow" | "t-bar" | "zip_line")
        )
        || matches!(get("man_made"), Some("goods_conveyor" | "piste:halfpipe"))
        || matches!(get("piste:type"), Some("downhill" | "sled" | "yes"))
        || matches!(
            get("seamark:type"),
            Some("two-way_route" | "recommended_traffic_lane" | "separation_lane" | "separation_roundabout")
        )
        || matches!(
            get("waterway"),
            Some("canal" | "ditch" | "drain" | "fish_pass" | "flowline" | "pressurised" | "river" | "spillway" | "stream" | "tidal_channel")
        );
    forward.then_some(false)
}

/// Ways iD marks with arrows both ways (osmOneWayBiDirectionalTags):
/// `oneway=alternating`, `oneway=reversible`, `conveying=reversible`.
pub fn oneway_both_ways(tags: &Tags) -> bool {
    if let Some(v) = crate::appearance::osm_view(tags) {
        return oneway_both_ways(&v);
    }
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    get("oneway") != Some("no")
        && (matches!(get("oneway"), Some("alternating" | "reversible")) || get("conveying") == Some("reversible"))
}

/// Points (lone nodes with tags) are drawn as pins in the overlay; lone
/// untagged nodes as a red dot so they stay visible.
const UNTAGGED_POINT: u32 = rgba(255, 120, 120, 255);
const POINT_RING: u32 = rgba(60, 60, 60, 255);
const ARROW: u32 = rgba(0x33, 0x33, 0x33, 255);

/// One area: its rings (outer counter-clockwise, inner clockwise).
struct Ring {
    rings: Vec<Vec<[f64; 2]>>,
    stroke: u32,
    fill: u32,
    area: f64,
    /// Atlas slot + 1 of iD's fill pattern, or 0.
    pattern: u32,
    /// The outline's dash: iD dashes lifecycle areas (landuse=construction,
    /// demolished:building=...) except disused ones.
    dash: Option<(f32, f32)>,
}

/// iD's pattern images, in atlas order (see `render::PATTERN_IMAGES`).
fn pattern_slot(image: &str) -> u32 {
    crate::render::PATTERN_IMAGES.iter().position(|p| *p == image).map_or(0, |i| i as u32 + 1)
}

/// iD's area pattern for these tags (svgTagPattern), as (atlas slot + 1,
/// pattern background colour).
pub fn pattern(tags: &Tags) -> Option<(u32, u32)> {
    let get = |k: &str| tags.get(k).map(|s| s.as_str());
    if get("building").is_some_and(|b| b != "no") {
        return None;
    }
    let leaf = || match get("leaf_type") {
        Some("broadleaved") => "forest_broadleaved",
        Some("needleleaved") => "forest_needleleaved",
        Some("leafless") => "forest_leafless",
        _ => "forest",
    };
    let cemetery = || match get("religion") {
        Some("christian") => "cemetery_christian",
        Some("buddhist") => "cemetery_buddhist",
        Some("muslim") => "cemetery_muslim",
        Some("jewish") => "cemetery_jewish",
        _ => "cemetery",
    };
    // (pattern name, image)
    let name: &str = match (get("amenity"), get("landuse"), get("leisure"), get("natural"), get("golf"), get("surface")) {
        (Some("grave_yard"), ..) => "cemetery",
        (Some("fountain"), ..) => "water_standing",
        (_, Some("cemetery"), ..) => cemetery(),
        (_, Some("construction"), ..) | (_, Some("military"), ..) => "construction",
        (_, Some("farmland"), ..) => "farmland",
        (_, Some("farmyard"), ..) => "farmyard",
        (_, Some("flowerbed"), ..) => "flowers",
        (_, Some("forest"), ..) => leaf(),
        (_, Some("grave_yard"), ..) => "cemetery",
        (_, Some("grass"), ..) => "grass",
        (_, Some("landfill"), ..) => "landfill",
        (_, Some("meadow"), ..) => "meadow",
        (_, Some("orchard"), ..) => "orchard",
        (_, Some("quarry"), ..) => "quarry",
        (_, Some("vineyard"), ..) => "vineyard",
        (_, _, Some("horse_riding"), ..) => "farmyard",
        (.., Some("beach"), _, _) | (.., Some("sand"), _, _) => "beach",
        (.., Some("grassland"), _, _) => "grass",
        (.., Some("scrub"), _, _) => "scrub",
        (.., Some("water"), _, _) => match get("water") {
            Some("pond") => "pond",
            Some("reservoir") => "water_standing",
            _ => "waves",
        },
        (.., Some("wetland"), _, _) => match get("wetland") {
            Some("marsh") => "wetland_marsh",
            Some("swamp") => "wetland_swamp",
            Some("bog") => "wetland_bog",
            Some("reedbed") => "wetland_reedbed",
            _ => "wetland",
        },
        (.., Some("wood"), _, _) => leaf(),
        (.., Some("green"), _) => "golf_green",
        (.., Some("tee"), _) | (.., Some("fairway"), _) => "grass",
        (.., Some("rough"), _) => "scrub",
        (.., Some("grass")) => "grass",
        (.., Some("sand")) => "beach",
        _ => return None,
    };
    let image = match name {
        "beach" => "dots",
        "golf_green" | "meadow" => "grass",
        "scrub" => "bushes",
        "water_standing" => "lines",
        n => n,
    };
    let (r, g, b, a) = match name {
        "flowers" | "grass" if name != "golf_green" => (140, 208, 95, 0.3),
        n if n.starts_with("forest") => (140, 208, 95, 0.3),
        "waves" | "water_standing" | "pond" => (119, 211, 222, 0.3),
        "beach" | "scrub" => (255, 255, 148, 0.2),
        "construction" => (196, 189, 25, 0.3),
        "landfill" => (214, 136, 26, 0.3),
        n if n.starts_with("wetland") => (153, 225, 170, 0.3),
        "farmyard" => (245, 220, 186, 0.3),
        "quarry" => (140, 140, 140, 0.5),
        _ => (191, 232, 63, 0.3), // cemetery, farmland, golf green, meadow, orchard, vineyard
    };
    let slot = pattern_slot(image);
    (slot > 0).then(|| (slot, rgba(r, g, b, (a * 255.0f32) as u8)))
}

/// Builds the GPU geometry for the current data, relative to `origin`.
/// Builds the map geometry, leaving out feature groups the filter hides.
/// Part of the data to build, so a drag can rebuild only what moves: the
/// rest of the map is built once without `ways`/`nodes` (`live: false`) and
/// each frame builds just them (`live: true`).
#[derive(Default, Clone)]
pub struct Scope {
    pub ways: std::collections::HashSet<Id>,
    pub nodes: std::collections::HashSet<Id>,
    pub live: bool,
}

impl Scope {
    fn way(&self, id: Id) -> bool {
        self.ways.contains(&id) == self.live
    }
    fn vertex(&self, parents: &[Id]) -> bool {
        parents.iter().any(|w| self.ways.contains(w)) == self.live
    }
    fn lone(&self, id: Id) -> bool {
        self.nodes.contains(&id) == self.live
    }
}

pub fn build(store: &Store, origin: [f64; 2], filter: &crate::features::Filter) -> Geometry {
    build_scoped(store, origin, filter, &Scope::default())
}

pub fn build_scoped(store: &Store, origin: [f64; 2], filter: &crate::features::Filter, scope: &Scope) -> Geometry {
    let g = &store.cur;
    let pos = |id: Id| -> Option<[f64; 2]> {
        let n = g.nodes.get(&id)?;
        let p = project(n.lon, n.lat);
        Some([p[0] - origin[0], p[1] - origin[1]])
    };

    // Areas: closed ways with area tags, and multipolygons (their member
    // ways joined into rings). Each area is drawn as one stencil, so a
    // multipolygon's inner rings cut holes (even-odd) and band inside the
    // area, as iD's clipped partial fill does.
    let mut areas: Vec<Ring> = Vec::new();
    let area_of = |rings: &[(Vec<Id>, bool)], tags: &Tags, areas: &mut Vec<Ring>| {
        let Some((stroke, mut fill)) = area_colors(tags) else { return };
        let pattern = match self::pattern(tags) {
            Some((slot, colour)) => {
                fill = colour;
                slot
            }
            None => 0,
        };
        let mut out = Vec::new();
        let mut total = 0.0;
        for (nodes, inner) in rings {
            let mut pts: Vec<[f64; 2]> = nodes.iter().filter_map(|&n| pos(n)).collect();
            pts.dedup();
            if pts.len() < 4 {
                continue;
            }
            let area = signed_area(&pts);
            // Make outer rings counter-clockwise (interior on the left) and
            // inner rings clockwise, so "left" is always inside the area.
            if (area < 0.0) != *inner {
                pts.reverse();
            }
            if !inner {
                total += area.abs();
            }
            out.push(pts);
        }
        if !out.is_empty() {
            let dash = line_status(tags).1.filter(|st| *st != "disused").map(|_| (7.0, 3.0));
            areas.push(Ring { rings: out, stroke, fill, area: total, pattern, dash });
        }
    };
    // Untagged member ways of shown multipolygons: their outline comes from
    // the area, so they draw no line of their own (unless their ring is
    // incomplete, when they draw as the area's edge).
    let mut mp_member: std::collections::HashMap<Id, Option<u32>> = std::collections::HashMap::new();
    // Untagged members of hidden multipolygons hide with them, as in iD
    // (they belong to the relation's feature group, not "other").
    let mut hidden_member: std::collections::HashSet<Id> = std::collections::HashSet::new();
    let mut shown_member: std::collections::HashSet<Id> = std::collections::HashSet::new();
    // Ways styled with tags from a parent boundary relation (iD's
    // svgRelationMemberTags): an untagged admin boundary way draws as one.
    let mut member_tags: std::collections::HashMap<Id, Tags> = std::collections::HashMap::new();
    for r in g.relations.values() {
        let ty = r.tags.get("type").map(|s| s.as_str());
        if ty == Some("boundary") {
            for m in r.members.iter().filter(|m| m.kind == crate::osm::Kind::Way) {
                if let Some(w) = g.ways.get(&m.id) {
                    let t = member_tags.entry(w.id).or_insert_with(|| w.tags.clone());
                    for (k, v) in &r.tags {
                        t.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
        }
        if ty != Some("multipolygon") {
            continue;
        }
        let rel_shown = r.id < 0 || filter.way_shown(i64::MIN, &r.tags, true);
        let mut members: Vec<(Id, bool)> = Vec::new();
        for m in &r.members {
            if m.kind != crate::osm::Kind::Way {
                continue;
            }
            if let Some(w) = g.ways.get(&m.id) {
                if w.id >= 0 && !has_interesting_tags(&w.tags) {
                    if rel_shown { shown_member.insert(w.id) } else { hidden_member.insert(w.id) };
                }
                members.push((w.id, m.role == "inner"));
            }
        }
        if !rel_shown {
            continue;
        }
        // A multipolygon is always an area: tags with no area colour of
        // their own get iD's default grey, so its outline never disappears.
        let mut tags = r.tags.clone();
        if area_colors(&tags).is_none() {
            tags.insert("area".into(), "yes".into());
        }
        let edge = area_colors(&tags).map(|c| c.0);
        let mut rings: Vec<(Vec<Id>, bool)> = Vec::new();
        let mut ring_ways: Vec<Id> = Vec::new();
        for inner in [false, true] {
            let ways: Vec<(Id, &[Id])> = members.iter().filter(|m| m.1 == inner).filter_map(|m| g.ways.get(&m.0)).map(|w| (w.id, w.nodes.as_slice())).collect();
            for (nodes, ids) in join_rings(&ways) {
                ring_ways.extend(ids);
                rings.push((nodes, inner));
            }
        }
        if ring_ways.iter().any(|w| scope.ways.contains(w)) == scope.live && !rings.is_empty() {
            area_of(&rings, &tags, &mut areas);
        }
        for (id, _) in &members {
            if !has_interesting_tags(&g.ways[id].tags) {
                let in_ring = ring_ways.contains(id);
                mp_member.entry(*id).and_modify(|e| *e = if in_ring { None } else { *e }).or_insert(if in_ring { None } else { edge });
            }
        }
    }
    hidden_member.retain(|w| !shown_member.contains(w));
    // (style, layer, way)
    let mut lines: Vec<(Style, i32, Id)> = Vec::new();
    let mut arrows: std::collections::HashMap<Id, u32> = std::collections::HashMap::new();
    // The relations each way is in, for a plugin that colours by them.
    let mut parents: std::collections::HashMap<Id, Vec<crate::appearance::Parent>> = std::collections::HashMap::new();
    if crate::appearance::wants_parents() {
        for r in g.relations.values() {
            for m in &r.members {
                if m.kind == crate::osm::Kind::Way {
                    parents.entry(m.id).or_default().push((&r.tags, m.role.as_str()));
                }
            }
        }
    }
    // Ways the feature filter shows, worked out once for the vertex pass.
    let mut shown: std::collections::HashSet<Id> = std::collections::HashSet::new();
    for w in g.ways.values() {
        // New ways (negative ids, still being drawn or just made) always
        // show, so hiding their group never hides your own work (as in iD).
        if (scope.live && !scope.ways.contains(&w.id))
            || (w.id >= 0 && (!filter.way_shown(w.id, &w.tags, w.is_closed()) || hidden_member.contains(&w.id)))
        {
            continue;
        }
        shown.insert(w.id);
        if !scope.way(w.id) {
            continue;
        }
        if w.is_closed() && is_area(&w.tags) {
            area_of(&[(w.nodes.clone(), false)], &w.tags, &mut areas);
            continue;
        }
        let tags = member_tags.get(&w.id).unwrap_or(&w.tags);
        match mp_member.get(&w.id) {
            Some(None) => {}
            // An incomplete ring's way: the area's edge, as iD draws it.
            Some(Some(edge)) => lines.push((plain(*edge, 1.0, 1.0, 0), 0, w.id)),
            None => {
                // The layer comes from the way's own tags (iD's osmWay.layer),
                // so a road that is also a boundary stays above the areas.
                let base = way_style(tags);
                let style = crate::appearance::relation_style(tags, parents.get(&w.id).map_or(&[][..], Vec::as_slice), base).unwrap_or(base);
                lines.push((style, way_layer(&w.tags), w.id));
                if !tags.is_empty() {
                    arrows.insert(w.id, arrow_colour(tags));
                }
            }
        }
    }
    // Big areas first, so small ones draw on top (iD sorts the same way).
    areas.sort_by(|a, b| b.area.partial_cmp(&a.area).unwrap_or(std::cmp::Ordering::Equal));
    // iD draws lines by layer (below 0 under the areas), and within a
    // layer by its highway stack.
    lines.sort_by_key(|(s, layer, id)| (*layer, s.rank, *id));

    let mut geo = Geometry { hidden_ways: hidden_member.clone(), ..Geometry::default() };
    if !scope.live {
        let seg_count: usize = g.ways.values().map(|w| w.nodes.len().saturating_sub(1)).sum();
        geo.segs.reserve(seg_count * 2 + 4096);
    }

    // Lines, one layer at a time: all casings, then all strokes, each by
    // rank, then the one-way arrows on top.
    let way_pts = |id: Id| -> Vec<[f64; 2]> { g.ways[&id].nodes.iter().filter_map(|&n| pos(n)).collect() };
    let draw_layer = |segs: &mut Vec<Seg>, layer: &[(Style, i32, Id)]| {
        for (s, _, id) in layer {
            if let Some(c) = s.casing {
                push_line(segs, &way_pts(*id), c, KIND_LINE);
            }
        }
        for (s, _, id) in layer {
            push_line(segs, &way_pts(*id), s.stroke, KIND_LINE);
        }
        for (_, _, id) in layer {
            let w = &g.ways[id];
            let Some(&colour) = arrows.get(id) else { continue };
            let tags = member_tags.get(id).unwrap_or(&w.tags);
            if let Some(back) = oneway(tags) {
                let arrow = Pass { color: colour, w: 6.0, w_lo: 6.0, dash: None, dash2: None };
                let mut pts = way_pts(*id);
                if back {
                    pts.reverse();
                }
                push_line(segs, &pts, arrow, KIND_ARROWS);
                if oneway_both_ways(tags) {
                    pts.reverse();
                    push_line(segs, &pts, arrow, KIND_ARROWS);
                }
            }
        }
    };
    let covered = lines.partition_point(|l| l.1 < 0);
    for chunk in lines[..covered].chunk_by(|a, b| a.1 == b.1) {
        draw_layer(&mut geo.segs, chunk);
    }
    geo.covered = geo.segs.len() as u32;

    // Area bands and 1 px outlines.
    for r in &areas {
        let b0 = geo.bands.len() as u32;
        let f0 = geo.fan.len() as u32;
        let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for pts in &r.rings {
            push_band(&mut geo.bands, pts, r);
            let o = [pts[0][0] as f32, pts[0][1] as f32];
            for (i, p) in pts.iter().enumerate() {
                let p = [p[0] as f32, p[1] as f32];
                bbox = [bbox[0].min(p[0]), bbox[1].min(p[1]), bbox[2].max(p[0]), bbox[3].max(p[1])];
                if i >= 1 && i + 1 < pts.len() {
                    let q = pts[i + 1];
                    geo.fan.extend_from_slice(&[o, p, [q[0] as f32, q[1] as f32]]);
                }
            }
        }
        geo.areas.push(AreaDraw { bbox, fan: (f0, geo.fan.len() as u32), band: (b0, geo.bands.len() as u32) });
        for pts in &r.rings {
            push_line(&mut geo.segs, pts, Pass { color: r.stroke, w: 1.0, w_lo: 1.0, dash: r.dash, dash2: None }, KIND_LINE);
        }
    }

    for chunk in lines[covered..].chunk_by(|a, b| a.1 == b.1) {
        draw_layer(&mut geo.segs, chunk);
    }

    // Vertices iD always shows (z16+): junctions, line ends and tagged vertices.
    let mut parents: Vec<Id> = Vec::new();
    let vertex_nodes: Box<dyn Iterator<Item = &crate::osm::Node>> = if scope.live {
        let mut ids: Vec<Id> = scope.ways.iter().filter_map(|w| g.ways.get(w)).flat_map(|w| w.nodes.iter().copied()).collect();
        ids.sort_unstable();
        ids.dedup();
        Box::new(ids.into_iter().filter_map(|id| g.nodes.get(&id)).collect::<Vec<_>>().into_iter())
    } else {
        Box::new(g.nodes.values())
    };
    for n in vertex_nodes {
        let all = store.parent_ways(n.id);
        // A point that only has link lines to it is drawn as a point, not a vertex.
        if all.is_empty() || !scope.vertex(all) || filter.standalone(store, n.id) {
            continue;
        }
        parents.clear();
        // A live build only looked at its own ways; other ways joined here
        // (they make the vertex a shared one) are checked one by one.
        parents.extend(all.iter().copied().filter(|w| {
            shown.contains(w)
                || (scope.live
                    && !hidden_member.contains(w)
                    && g.ways.get(w).is_some_and(|w| w.id < 0 || filter.way_shown(w.id, &w.tags, w.is_closed())))
        }));
        if parents.is_empty() {
            continue;
        }
        // No vertex on a way the dataset draws for reference only.
        if filter.dataset().is_some_and(|d| all.iter().any(|w| g.ways.get(w).is_some_and(|w| d.reference_only(&w.tags)))) {
            continue;
        }
        let shared = parents.len() > 1;
        let endpoint = parents.iter().any(|w| {
            g.ways.get(w).is_some_and(|w| !w.is_closed() && (w.nodes.first() == Some(&n.id) || w.nodes.last() == Some(&n.id)))
        });
        let tagged = n.tags.keys().any(|k| !matches!(k.as_str(), "created_by" | "source" | "note" | "fixme"));
        if !(shared || endpoint || tagged) {
            continue;
        }
        let Some(p) = pos(n.id) else { continue };
        let p = [p[0] as f32, p[1] as f32];
        // r = 3.5 (2.5 low zoom), stroke #666 1 px, fill white or #bbb when shared.
        let fill = if shared { rgba(0xbb, 0xbb, 0xbb, 255) } else { rgba(255, 255, 255, 255) };
        let dot = |color: u32, w: f32, lo: f32| Seg {
            p0: p,
            p1: p,
            color,
            width: w,
            dist0: 0.0,
            style: Seg::style(KIND_VERTEX, None, lo),
            dash2: 0,
        };
        geo.segs.push(dot(rgba(0x66, 0x66, 0x66, 255), 8.0, 6.0));
        geo.segs.push(dot(fill, 6.0, 4.0));
        if tagged {
            geo.segs.push(dot(rgba(0, 0, 0, 255), 3.0, 2.0));
        }
    }

    // Lone untagged nodes (tagged ones are pins in the overlay).
    let lone_nodes: Box<dyn Iterator<Item = &crate::osm::Node>> = if scope.live {
        Box::new(scope.nodes.iter().filter_map(|id| g.nodes.get(id)).collect::<Vec<_>>().into_iter())
    } else {
        Box::new(g.nodes.values())
    };
    for n in lone_nodes {
        if n.tags.is_empty() && store.parent_ways(n.id).is_empty() && scope.lone(n.id) {
            let Some(p) = pos(n.id) else { continue };
            let p = [p[0] as f32, p[1] as f32];
            let dot = |color: u32, w: f32| Seg { p0: p, p1: p, color, width: w, dist0: 0.0, style: Seg::style(KIND_LINE, None, 0.0), dash2: 0 };
            geo.segs.push(dot(POINT_RING, 8.0));
            geo.segs.push(dot(UNTAGGED_POINT, 5.0));
        }
    }
    geo
}

fn push_line(out: &mut Vec<Seg>, pts: &[[f64; 2]], p: Pass, kind: u32) {
    let style = Seg::style(kind | if p.dash.is_some() { BUTT } else { 0 }, p.dash, p.w_lo);
    let dash2 = Seg::dash2(p.dash.and(p.dash2));
    let mut dist = 0.0f64;
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        out.push(Seg {
            p0: [a[0] as f32, a[1] as f32],
            p1: [b[0] as f32, b[1] as f32],
            color: p.color,
            width: p.w,
            dist0: dist as f32,
            style,
            dash2,
        });
        dist += ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    }
}

fn signed_area(pts: &[[f64; 2]]) -> f64 {
    let mut s = 0.0;
    for pair in pts.windows(2) {
        s += pair[0][0] * pair[1][1] - pair[1][0] * pair[0][1];
    }
    s / 2.0
}

/// Inner band trapezoids for a ring whose interior is on the left.
fn push_band(out: &mut Vec<Band>, pts: &[[f64; 2]], r: &Ring) {
    // closed: first == last
    let n = pts.len() - 1;
    let normal = |i: usize| -> [f64; 2] {
        let (a, b) = (pts[i], pts[i + 1]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = (dx * dx + dy * dy).sqrt().max(1e-9);
        [-dy / l, dx / l]
    };
    let normals: Vec<[f64; 2]> = (0..n).map(normal).collect();
    let mitre = |i: usize| -> [f32; 2] {
        // Corner at pts[i], between edge i-1 and edge i.
        let a = normals[(i + n - 1) % n];
        let b = normals[i % n];
        let d = 1.0 + a[0] * b[0] + a[1] * b[1];
        let mut m = if d > 1e-3 { [(a[0] + b[0]) / d, (a[1] + b[1]) / d] } else { b };
        let len = (m[0] * m[0] + m[1] * m[1]).sqrt();
        if len > 3.0 {
            m = [m[0] * 3.0 / len, m[1] * 3.0 / len];
        }
        [m[0] as f32, m[1] as f32]
    };
    let perimeter: f64 = pts.windows(2).map(|p| ((p[1][0] - p[0][0]).powi(2) + (p[1][1] - p[0][1]).powi(2)).sqrt()).sum();
    let max_w = (2.0 * signed_area(pts).abs() / perimeter.max(1e-9)) as f32;
    let mitres: Vec<[f32; 2]> = (0..n).map(mitre).collect();
    for i in 0..n {
        out.push(Band {
            p0: [pts[i][0] as f32, pts[i][1] as f32],
            p1: [pts[i + 1][0] as f32, pts[i + 1][1] as f32],
            m0: mitres[i],
            m1: mitres[(i + 1) % n],
            color: r.fill,
            max_w,
            pattern: r.pattern,
        });
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;
    use crate::osm::{Entity, Graph, Node, Way};

    #[test]
    fn drag_split_draws_the_same_as_a_full_build() {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 0.001), (3, 0.002), (4, 0.003)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat: 0.0, tags: Tags::new() }));
        }
        g.put(Entity::Node(Node { id: 5, version: 1, lon: 0.001, lat: 0.001, tags: Tags::new() }));
        let road = |v: &str| [("highway".to_string(), v.to_string())].into_iter().collect::<Tags>();
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3], tags: road("residential") }));
        g.put(Entity::Way(Way { id: 11, version: 1, nodes: vec![3, 4], tags: road("service") }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let f = crate::features::Filter::default();
        let full = build(&s, [0.0, 0.0], &f);
        // Drag node 3 (shared by both roads) and the lone node 5.
        let scope = Scope { ways: [10, 11].into_iter().collect(), nodes: [3].into_iter().collect(), live: false };
        let rest = build_scoped(&s, [0.0, 0.0], &f, &scope);
        let live = build_scoped(&s, [0.0, 0.0], &f, &Scope { live: true, ..scope });
        assert_eq!(rest.segs.len() + live.segs.len(), full.segs.len());
        assert!(!live.segs.is_empty() && !rest.segs.is_empty(), "lone node 5 stays in the rest");
    }
}

#[cfg(test)]
mod new_feature_tests {
    use super::*;
    use crate::osm::Tags;

    #[test]
    fn new_ways_show_when_their_group_is_hidden() {
        let mut s = Store::new();
        let a = s.add_node(0.0, 0.0, Tags::new());
        let b = s.add_node(0.001, 0.0, Tags::new());
        s.start_way(a, b);
        let mut f = crate::features::Filter::default();
        for g in f.groups().iter().map(|g| g.key).collect::<Vec<_>>() {
            f.set(g, false);
        }
        assert!(!build(&s, [0.0, 0.0], &f).segs.is_empty(), "a line being drawn stays visible");
    }
}

/// Joins ways into closed rings by their shared end nodes (iD's
/// osmJoinWays, for drawing): returns each closed ring's nodes and the ways
/// in it. Ways that don't close into a ring are left out.
pub fn join_rings(ways: &[(Id, &[Id])]) -> Vec<(Vec<Id>, Vec<Id>)> {
    let mut used = vec![false; ways.len()];
    let mut out = Vec::new();
    for i in 0..ways.len() {
        if used[i] || ways[i].1.len() < 2 {
            continue;
        }
        used[i] = true;
        let mut nodes = ways[i].1.to_vec();
        let mut ids = vec![ways[i].0];
        while nodes.first() != nodes.last() {
            let end = *nodes.last().unwrap();
            // A closed member is a ring of its own: never pull it into an
            // open chain (with part of the relation not loaded, that chain
            // may never close, and the ring would be lost with it).
            let closed = |j: usize| ways[j].1.len() > 2 && ways[j].1.first() == ways[j].1.last();
            let next = (0..ways.len())
                .find(|&j| !used[j] && !closed(j) && ways[j].1.len() >= 2 && (ways[j].1[0] == end || *ways[j].1.last().unwrap() == end));
            let Some(j) = next else { break };
            used[j] = true;
            ids.push(ways[j].0);
            if ways[j].1[0] == end {
                nodes.extend_from_slice(&ways[j].1[1..]);
            } else {
                nodes.extend(ways[j].1.iter().rev().skip(1));
            }
        }
        if nodes.len() > 3 && nodes.first() == nodes.last() {
            out.push((nodes, ids));
        }
    }
    out
}

/// Tags that say what a feature is (iD's "interesting" tags): anything but
/// bookkeeping like source, created_by, note or fixme.
pub fn has_interesting_tags(tags: &Tags) -> bool {
    tags.keys().any(|k| {
        !matches!(k.as_str(), "source" | "created_by" | "note" | "fixme" | "FIXME" | "comment" | "odbl" | "attribution" | "area")
            && !k.starts_with("source:")
            && !k.starts_with("tiger:")
            && !k.starts_with("odbl:")
    })
}

#[cfg(test)]
mod multipolygon_member_tests {
    use super::*;
    use crate::osm::{Entity, Graph, Member, Node, Relation, Way};

    #[test]
    fn pedestrian_multipolygon_draws_its_outline() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.001, 0.001), (4, 0.0, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3, 4, 1], tags: Tags::new() }));
        let rel: Tags = [("type", "multipolygon"), ("highway", "pedestrian")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.put(Entity::Relation(Relation {
            id: 20,
            version: 1,
            members: vec![Member { kind: crate::osm::Kind::Way, id: 10, role: "outer".into() }],
            tags: rel,
        }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = build(&s, [0.0, 0.0], &crate::features::Filter::default());
        assert!(!geo.segs.is_empty(), "the pedestrian square's outline is drawn");
    }

    #[test]
    fn untagged_members_hide_with_their_multipolygon() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 0.001, 0.0), (3, 0.001, 0.001), (4, 0.0, 0.001)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let src: Tags = [("source".to_string(), "survey".to_string())].into_iter().collect();
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2, 3, 4, 1], tags: src }));
        let rel: Tags = [("type", "multipolygon"), ("landuse", "forest")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        g.put(Entity::Relation(Relation {
            id: 20,
            version: 1,
            members: vec![Member { kind: crate::osm::Kind::Way, id: 10, role: "outer".into() }],
            tags: rel,
        }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let mut f = crate::features::Filter::default();
        assert!(build(&s, [0.0, 0.0], &f).hidden_ways.is_empty());
        f.set("landuse", false);
        let geo = build(&s, [0.0, 0.0], &f);
        assert!(geo.hidden_ways.contains(&10));
        assert!(geo.segs.is_empty(), "nothing drawn for the hidden forest: {} segs", geo.segs.len());
    }
}

#[cfg(test)]
mod id_style_tests {
    use super::*;
    use crate::osm::{Entity, Graph, Member, Node, Relation, Way};

    fn t(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn bridges_get_a_black_casing_and_tunnels_fade() {
        let road = way_style(&t(&[("highway", "residential")]));
        let bridge = way_style(&t(&[("highway", "residential"), ("bridge", "yes")]));
        let c = bridge.casing.unwrap();
        assert_eq!((c.w, c.w_lo), (16.0, 10.0));
        assert_eq!(c.color, rgba(0, 0, 0, 153));
        assert_eq!(way_style(&t(&[("highway", "footway"), ("bridge", "yes")])).casing.unwrap().w, 10.0);
        let tunnel = way_style(&t(&[("highway", "residential"), ("tunnel", "yes")]));
        assert!(tunnel.stroke.color.to_le_bytes()[3] < road.stroke.color.to_le_bytes()[3]);
        assert_eq!(way_layer(&t(&[("highway", "residential"), ("bridge", "yes")])), 1);
        assert_eq!(way_layer(&t(&[("highway", "residential"), ("tunnel", "yes")])), -1);
        assert_eq!(way_layer(&t(&[("waterway", "stream")])), -1);
        assert_eq!(way_layer(&t(&[("highway", "primary"), ("layer", "-2"), ("bridge", "yes")])), -2);
        assert_eq!(way_layer(&t(&[("power", "line")])), 10);
        assert_eq!(way_layer(&t(&[("highway", "residential"), ("tunnel", "no")])), 0, "tunnel=no stays on the surface");
        assert_eq!(way_layer(&t(&[("highway", "residential"), ("bridge", "no"), ("cutting", "no")])), 0);
    }

    #[test]
    fn lifecycle_and_surface_follow_id() {
        // Tracks are unpaved by default: a dashed light casing.
        let track = way_style(&t(&[("highway", "track")]));
        assert_eq!(track.casing.unwrap().dash, Some((4.0, 4.0)));
        assert_eq!(way_style(&t(&[("highway", "track"), ("tracktype", "grade1")])).casing.unwrap().dash, None);
        assert_eq!(way_style(&t(&[("highway", "residential"), ("surface", "sett")])).casing.unwrap().dash, Some((6.0, 2.0)));
        // Construction: orange on white, as wide as a main road.
        let c = way_style(&t(&[("highway", "construction"), ("construction", "primary")]));
        assert_eq!(c.stroke.color, hex(0xfc6c14));
        assert_eq!(c.casing.unwrap().w, 10.0);
        assert_eq!(way_style(&t(&[("highway", "residential"), ("construction", "yes")])).stroke.color, hex(0xfc6c14));
        // Proposed: grey, dashed 7,3 on both passes.
        let p = way_style(&t(&[("highway", "proposed")]));
        assert_eq!(p.stroke.dash, Some((7.0, 3.0)));
        assert_eq!(p.casing.unwrap().dash, Some((7.0, 3.0)));
        // Railways: abandoned and disused casings, subway colours.
        assert_eq!(way_style(&t(&[("railway", "abandoned")])).casing.unwrap().color, hex(0x999999));
        assert_eq!(way_style(&t(&[("railway", "disused")])).casing.unwrap().color, hex(0x808080));
        assert_eq!(way_style(&t(&[("railway", "subway")])).stroke.color, hex(0xbbbbbb));
    }

    #[test]
    fn other_lines_have_ids_look() {
        assert_eq!(way_style(&t(&[("boundary", "administrative")])).casing.unwrap().color, hex(0x82b5fe));
        assert_eq!(way_style(&t(&[("aerialway", "chair_lift")])).stroke.color, hex(0xcc5555));
        assert_eq!(way_style(&t(&[("waterway", "ditch")])).stroke.color, hex(0x3399aa));
        assert!(way_style(&t(&[("waterway", "flowline")])).casing.is_none());
        assert_eq!(way_style(&t(&[("aeroway", "taxiway")])).stroke.color, hex(0xffff00));
        assert_eq!(way_style(&t(&[("highway", "busway")])).stroke.color, hex(0xcccccc));
        assert_eq!(arrow_colour(&t(&[("railway", "rail"), ("oneway", "yes")])), rgba(0xee, 0xee, 0xee, 255));
        let hedge = way_style(&t(&[("barrier", "hedge")])).stroke;
        assert_eq!((hedge.color, hedge.w, hedge.dash), (rgba(140, 208, 95, 255), 3.0, Some((15.0, 5.0))));
        // Four-value dash arrays: fences 15,5,1,5, walls 16,3,9,3,
        // boundaries 20,5,5,5.
        assert_eq!(way_style(&t(&[("barrier", "fence")])).stroke.dash2, Some((1.0, 5.0)));
        assert_eq!(way_style(&t(&[("barrier", "wall")])).stroke.dash2, Some((9.0, 3.0)));
        assert_eq!(way_style(&t(&[("boundary", "administrative")])).stroke.dash2, Some((5.0, 5.0)));
        // A status dash replaces the whole pattern.
        assert_eq!(way_style(&t(&[("barrier", "fence"), ("abandoned", "yes")])).stroke.dash2, None);
        let mut segs = Vec::new();
        push_line(&mut segs, &[[0.0, 0.0], [1.0, 0.0]], way_style(&t(&[("barrier", "fence")])).stroke, KIND_LINE);
        assert_eq!(segs[0].dash2, 2 | 10 << 8);
    }

    #[test]
    fn lifecycle_keeps_the_road_class_unless_the_value_is_the_status() {
        // `highway=primary + proposed=yes` stays a primary road, dashed.
        let p = way_style(&t(&[("highway", "primary"), ("proposed", "yes")]));
        assert_eq!(p.stroke.color, way_style(&t(&[("highway", "primary")])).stroke.color);
        assert_eq!(p.stroke.dash, Some((7.0, 3.0)));
        // Disused roads keep their look and are not dashed.
        let d = way_style(&t(&[("highway", "primary"), ("disused", "yes")]));
        assert_eq!(d.stroke.dash, None);
        // A proposed footpath is path-sized at every zoom.
        let f = way_style(&t(&[("highway", "proposed"), ("proposed", "footway")]));
        assert_eq!((f.casing.unwrap().w, f.casing.unwrap().w_lo, f.stroke.w, f.stroke.w_lo), (4.5, 4.5, 3.0, 3.0));
        assert_eq!(f.stroke.color, hex(0xcccccc));
    }

    #[test]
    fn modifiers_follow_the_css_cascade() {
        // Status dashes win over the unpaved dash (more specific rule).
        let c = way_style(&t(&[("highway", "track"), ("abandoned", "yes")])).casing.unwrap();
        assert_eq!(c.dash, Some((7.0, 3.0)));
        // A bridge keeps an unpaved casing black, but dashed.
        let c = way_style(&t(&[("highway", "track"), ("bridge", "yes")])).casing.unwrap();
        assert_eq!((c.color, c.dash, c.w), (rgba(0, 0, 0, 153), Some((4.0, 4.0)), 10.0));
        // A construction bridge: black, solid, construction-wide casing and
        // the orange dashes (not the 7,3 status dash).
        let s = way_style(&t(&[("highway", "construction"), ("bridge", "yes")]));
        let c = s.casing.unwrap();
        assert_eq!((c.color, c.dash, c.w, c.w_lo), (rgba(0, 0, 0, 153), None, 10.0, 7.0));
        assert_eq!(s.stroke.dash, Some((10.0, 10.0)));
        // Construction off a bridge: solid white casing.
        let c = way_style(&t(&[("highway", "construction"), ("surface", "dirt")])).casing.unwrap();
        assert_eq!((c.color, c.dash), (hex(0xffffff), None));
        // Tunnels: faded stroke, half-opaque solid casing.
        let s = way_style(&t(&[("highway", "residential"), ("tunnel", "yes")]));
        assert_eq!(s.stroke.color.to_le_bytes()[3], 77);
        assert_eq!((s.casing.unwrap().color.to_le_bytes()[3], s.casing.unwrap().dash), (128, None));
        // Paths keep their own casing whatever the surface.
        let f = way_style(&t(&[("highway", "footway"), ("surface", "dirt")])).casing.unwrap();
        assert_eq!((f.color, f.dash), (hex(0xffffff), None));
    }

    #[test]
    fn join_rings_handles_reversed_and_open_ways() {
        let a: &[Id] = &[1, 2, 3];
        let b: &[Id] = &[1, 4, 3]; // runs the other way round
        let rings = join_rings(&[(10, a), (11, b)]);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].0.first(), rings[0].0.last());
        assert_eq!(rings[0].1, vec![10, 11]);
        // An open chain is no ring.
        assert!(join_rings(&[(10, a), (12, &[3, 5][..])]).is_empty());
        // An open member ending on a closed ring doesn't swallow the ring.
        let rings = join_rings(&[(20, &[7, 1][..]), (21, &[1, 2, 3, 1][..])]);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].1, vec![21]);
    }

    #[test]
    fn lines_below_layer_zero_draw_under_the_areas() {
        let mut g = Graph::default();
        let [a, b, c, d] = square(&mut g, 1, 0.0, 0.0, 0.01);
        g.put(Entity::Way(Way { id: 100, version: 1, nodes: vec![a, b, c, d, a], tags: t(&[("landuse", "grass")]) }));
        g.put(Entity::Way(Way { id: 101, version: 1, nodes: vec![a, c], tags: t(&[("highway", "residential"), ("tunnel", "yes")]) }));
        g.put(Entity::Way(Way { id: 102, version: 1, nodes: vec![b, d], tags: t(&[("highway", "residential")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = build(&s, [0.0, 0.0], &crate::features::Filter::default());
        let faded = |s: &Seg| s.style & 15 == KIND_LINE && s.color.to_le_bytes()[3] == 77;
        let first_faded = geo.segs.iter().position(faded).unwrap();
        assert!((first_faded as u32) < geo.covered, "the tunnel is in the covered group");
        let road = way_style(&t(&[("highway", "residential")])).stroke.color;
        let first_road = geo.segs.iter().position(|s| s.color == road).unwrap();
        assert!(first_road as u32 >= geo.covered, "the surface road draws over the areas");
    }

    #[test]
    fn oneway_markers_follow_ids_tag_tables() {
        assert_eq!(oneway(&t(&[("aerialway", "chair_lift")])), Some(false));
        assert_eq!(oneway(&t(&[("aerialway", "gondola")])), None);
        assert_eq!(oneway(&t(&[("man_made", "goods_conveyor")])), Some(false));
        assert_eq!(oneway(&t(&[("highway", "steps"), ("conveying", "backward")])), Some(true));
        assert_eq!(oneway(&t(&[("waterway", "stream"), ("oneway", "no")])), None);
        assert_eq!(oneway(&t(&[("junction", "roundabout"), ("oneway", "-1")])), Some(true));
        assert!(oneway_both_ways(&t(&[("highway", "service"), ("oneway", "alternating")])));
        assert!(!oneway_both_ways(&t(&[("highway", "service"), ("oneway", "yes")])));
    }

    #[test]
    fn alternating_ways_get_arrows_both_ways() {
        let mut g = Graph::default();
        let [a, b, ..] = square(&mut g, 1, 0.0, 0.0, 0.01);
        g.put(Entity::Way(Way { id: 100, version: 1, nodes: vec![a, b], tags: t(&[("highway", "service"), ("oneway", "alternating")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = build(&s, [0.0, 0.0], &crate::features::Filter::default());
        let arrows: Vec<&Seg> = geo.segs.iter().filter(|s| s.style & 15 == KIND_ARROWS).collect();
        assert_eq!(arrows.len(), 2);
        assert_eq!(arrows[0].p0, arrows[1].p1, "the second run goes the other way");
    }

    #[test]
    fn construction_areas_are_gold_with_a_dashed_outline() {
        let gold = area_colors(&t(&[("landuse", "construction")])).unwrap();
        assert_eq!(gold.0, rgba(196, 189, 25, 255));
        assert_eq!(area_colors(&t(&[("landuse", "retail"), ("construction", "retail")])).unwrap().0, rgba(214, 136, 26, 255));
        let mut g = Graph::default();
        let [a, b, c, d] = square(&mut g, 1, 0.0, 0.0, 0.01);
        g.put(Entity::Way(Way { id: 100, version: 1, nodes: vec![a, b, c, d, a], tags: t(&[("landuse", "construction")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = build(&s, [0.0, 0.0], &crate::features::Filter::default());
        let outline: Vec<&Seg> = geo.segs.iter().filter(|s| s.color == gold.0).collect();
        assert_eq!(outline.len(), 4);
        assert!(outline.iter().all(|s| s.style & BUTT != 0), "dashed outline");
    }

    fn square(g: &mut Graph, base: Id, x: f64, y: f64, s: f64) -> [Id; 4] {
        let ids = [base, base + 1, base + 2, base + 3];
        for (i, (dx, dy)) in [(0.0, 0.0), (s, 0.0), (s, s), (0.0, s)].into_iter().enumerate() {
            g.put(Entity::Node(Node { id: ids[i], version: 1, lon: x + dx, lat: y + dy, tags: Tags::new() }));
        }
        ids
    }

    #[test]
    fn multipolygon_rings_join_open_ways_and_keep_holes() {
        let mut g = Graph::default();
        let [a, b, c, d] = square(&mut g, 1, 0.0, 0.0, 0.01);
        let [e, f, h, i] = square(&mut g, 11, 0.003, 0.003, 0.002);
        // The outer ring in two open halves; the inner ring closed.
        g.put(Entity::Way(Way { id: 100, version: 1, nodes: vec![a, b, c], tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 101, version: 1, nodes: vec![a, d, c], tags: Tags::new() }));
        g.put(Entity::Way(Way { id: 102, version: 1, nodes: vec![e, f, h, i, e], tags: Tags::new() }));
        let m = |id, role: &str| Member { kind: crate::osm::Kind::Way, id, role: role.into() };
        g.put(Entity::Relation(Relation {
            id: 200,
            version: 1,
            members: vec![m(100, "outer"), m(101, "outer"), m(102, "inner")],
            tags: t(&[("type", "multipolygon"), ("landuse", "grass")]),
        }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = build(&s, [0.0, 0.0], &crate::features::Filter::default());
        // One area with both rings (4 + 4 band edges), drawn as one stencil.
        assert_eq!(geo.areas.len(), 1);
        assert_eq!(geo.bands.len(), 8);
        // Only the two 1 px ring outlines: the open member ways draw no
        // white "untagged line" of their own.
        assert_eq!(geo.segs.iter().filter(|s| s.style & 15 == KIND_LINE).count(), 8);
    }

    #[test]
    fn untagged_boundary_ways_take_the_relation_style() {
        let mut g = Graph::default();
        let [a, b, ..] = square(&mut g, 1, 0.0, 0.0, 0.01);
        g.put(Entity::Way(Way { id: 100, version: 1, nodes: vec![a, b], tags: Tags::new() }));
        g.put(Entity::Relation(Relation {
            id: 200,
            version: 1,
            members: vec![Member { kind: crate::osm::Kind::Way, id: 100, role: "outer".into() }],
            tags: t(&[("type", "boundary"), ("boundary", "administrative")]),
        }));
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = build(&s, [0.0, 0.0], &crate::features::Filter::default());
        assert!(geo.segs.iter().any(|s| s.color == hex(0x82b5fe)), "blue boundary casing");
    }
}

#[cfg(test)]
mod added_data_tests {
    use super::*;

    /// Data added on its own (a plugin's read of one feature) is drawn from
    /// a copy of just those ways, which is cheap and leaves the rest out.
    #[test]
    fn a_scope_of_the_added_ways_draws_only_them() {
        let road: Tags = [("highway".to_string(), "residential".to_string())].into_iter().collect();
        let mut store = Store::new();
        let n: Vec<Id> = (0..4).map(|i| store.add_node(0.0, i as f64 * 0.001, Tags::new())).collect();
        let old = store.start_way(n[0], n[1]);
        let new = store.start_way(n[2], n[3]);
        store.set_tags(crate::osm::ERef::way(old), road.clone());
        store.set_tags(crate::osm::ERef::way(new), road);
        let filter = crate::features::Filter::default();
        let all = build(&store, [0.0, 0.0], &filter).segs.len();
        let scope = Scope { ways: [new].into_iter().collect(), live: true, ..Default::default() };
        let added = build_scoped(&store, [0.0, 0.0], &filter, &scope).segs.len();
        assert!(added > 0 && added < all, "{added} of {all}");
    }
}

#[cfg(test)]
mod ops_tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn one_area_tag_is_enough_whatever_else_is_there() {
        for t in [
            &[("amenity", "school"), ("barrier", "fence")][..],
            &[("leisure", "playground"), ("barrier", "fence")],
            &[("landuse", "grass"), ("barrier", "hedge")],
            &[("building", "yes"), ("railway", "signal_box")],
            &[("leisure", "nature_reserve"), ("boundary", "protected_area")],
            &[("boundary", "protected_area")],
        ] {
            assert!(is_area(&tags(t)), "{t:?}");
        }
        for t in [
            &[("barrier", "fence")][..],
            &[("highway", "residential")],
            &[("railway", "rail")],
            &[("boundary", "administrative")],
            &[("highway", "footway"), ("indoor", "yes")],
            &[("highway", "service"), ("emergency", "yes")],
            &[("highway", "service"), ("golf", "cartpath")],
            &[("highway", "raceway"), ("leisure", "track")],
            &[("building", "yes"), ("area", "no")],
        ] {
            assert!(!is_area(&tags(t)), "{t:?}");
        }
    }

    #[test]
    fn a_fenced_school_is_not_split() {
        let mut s = crate::osm::Store::new();
        let n: Vec<Id> = [(0.0, 0.0), (0.001, 0.0), (0.001, 0.001), (0.0, 0.001)].iter().map(|&(x, y)| s.add_node(x, y, Tags::new())).collect();
        let w = s.start_way(n[0], n[1]);
        for id in [n[2], n[3], n[0]] {
            s.append_to_way(w, id);
        }
        s.set_tags(crate::osm::ERef::way(w), tags(&[("amenity", "school"), ("barrier", "fence")]));
        assert!(s.split_candidates(n[0], None).is_empty());
    }
}
