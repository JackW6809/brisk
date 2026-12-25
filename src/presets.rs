//! iD's presets (from the id-tagging-schema, via scripts/gen_presets.py):
//! matching a feature's tags to a preset, and the preset icons.

use crate::osm::Tags;
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Geom {
    Point,
    Vertex,
    Line,
    Area,
    Relation,
}

impl Geom {
    pub fn name(self) -> &'static str {
        match self {
            Geom::Point => "point",
            Geom::Vertex => "vertex",
            Geom::Line => "line",
            Geom::Area => "area",
            Geom::Relation => "relation",
        }
    }

    fn parse(s: &str) -> Option<Geom> {
        Some(match s {
            "point" => Geom::Point,
            "vertex" => Geom::Vertex,
            "line" => Geom::Line,
            "area" => Geom::Area,
            "relation" => Geom::Relation,
            _ => return None,
        })
    }
}

/// A form field from iD's tagging schema.
#[derive(Deserialize, Default)]
pub struct Field {
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub key: Option<String>,
    #[serde(default)]
    pub keys: Vec<String>,
    pub placeholder: Option<String>,
    /// (value, label) pairs.
    #[serde(default)]
    pub options: Vec<(String, String)>,
    #[serde(default)]
    pub geometry: Vec<String>,
    #[serde(rename = "prerequisiteTag")]
    pub prerequisite: Option<Prerequisite>,
    /// Number fields: the smallest and largest value, and the step of the
    /// +/- buttons (iD: minValue, maxValue, increment).
    #[serde(rename = "minValue")]
    pub min_value: Option<f64>,
    #[serde(rename = "maxValue")]
    pub max_value: Option<f64>,
    pub increment: Option<f64>,
    /// Combo fields: typed values get "_" for spaces (default true) and are
    /// lower-cased unless the field is case sensitive.
    pub snake_case: Option<bool>,
    #[serde(rename = "caseSensitive")]
    pub case_sensitive: Option<bool>,
    /// The value iD sets when the preset is chosen (e.g. building=yes).
    pub default: Option<String>,
    /// false: only the listed options may be chosen.
    #[serde(rename = "customValues")]
    pub custom_values: Option<bool>,
    /// Where iD offers the field (e.g. one "Crossing Markings" field for
    /// Bulgaria, one for Germany... and one for everywhere else).
    #[serde(rename = "locationSet", default)]
    pub(crate) location: LocationSet,
}

#[derive(Deserialize, Default)]
pub struct Prerequisite {
    key: Option<String>,
    value: Option<String>,
    #[serde(rename = "valueNot")]
    value_not: Option<String>,
    #[serde(rename = "keyNot")]
    key_not: Option<String>,
}

impl Field {
    /// iD hides a field until its prerequisite tag is there.
    pub fn shown_for(&self, tags: &Tags, geom: Geom) -> bool {
        if !self.geometry.is_empty() && !self.geometry.iter().any(|g| g == geom.name()) {
            return false;
        }
        let Some(p) = &self.prerequisite else { return true };
        if let Some(k) = &p.key_not {
            if tags.contains_key(k) {
                return false;
            }
        }
        if let Some(k) = &p.key {
            let Some(v) = tags.get(k) else { return false };
            if p.value.as_ref().is_some_and(|want| want != v) || p.value_not.as_ref().is_some_and(|no| no == v) {
                return false;
            }
        }
        true
    }

    /// The keys this field edits.
    pub fn all_keys(&self) -> Vec<&str> {
        let mut k: Vec<&str> = self.key.iter().map(|s| s.as_str()).collect();
        k.extend(self.keys.iter().map(|s| s.as_str()));
        k
    }

    pub fn has_value(&self, tags: &Tags) -> bool {
        // A multiCombo's key is a prefix ("diet:") no tag has by itself.
        if self.kind == "multiCombo" {
            if let Some(prefix) = &self.key {
                return tags.keys().any(|k| k.starts_with(prefix));
            }
        }
        self.all_keys().iter().any(|k| tags.contains_key(*k))
    }

    pub fn option_label(&self, v: &str) -> Option<&str> {
        self.options.iter().find(|(o, _)| o == v).map(|(_, l)| l.as_str())
    }
}

#[derive(Deserialize)]
struct RawPreset {
    id: String,
    name: String,
    #[serde(default)]
    terms: Vec<String>,
    #[serde(default, rename = "removeTags")]
    remove_tags: Option<HashMap<String, String>>,
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default, rename = "moreFields")]
    more_fields: Vec<String>,
    #[serde(default, deserialize_with = "in_order")]
    tags: Vec<(String, String)>,
    #[serde(default, rename = "addTags")]
    add_tags: HashMap<String, String>,
    geometry: Vec<String>,
    icon: Option<String>,
    score: Option<f32>,
    searchable: Option<bool>,
    /// Set on a deprecated preset: what replaces it.
    replacement: Option<serde::de::IgnoredAny>,
    #[serde(rename = "locationSet")]
    location_set: Option<LocationSet>,
}

#[derive(Deserialize, Default)]
pub(crate) struct LocationSet {
    #[serde(default)]
    pub(crate) include: Vec<String>,
    #[serde(default)]
    pub(crate) exclude: Vec<String>,
}

#[derive(Deserialize)]
struct Raw {
    presets: Vec<RawPreset>,
    fields: HashMap<String, Field>,
    defaults: HashMap<String, Vec<String>>,
    icons: HashMap<String, String>,
}

pub struct Preset {
    pub id: String,
    pub name: String,
    /// Lower-case name, aliases and search terms.
    pub terms: Vec<String>,
    pub remove_tags: Option<Vec<(String, String)>>,
    pub fields: Vec<String>,
    pub more_fields: Vec<String>,
    pub tags: Vec<(String, String)>,
    pub add_tags: Vec<(String, String)>,
    pub geometry: Vec<Geom>,
    pub icon: Option<String>,
    pub score: f32,
    pub searchable: bool,
    /// Where iD offers the preset (country codes); empty: everywhere.
    include: Vec<String>,
    exclude: Vec<String>,
}

pub struct Presets {
    pub list: Vec<Preset>,
    /// Presets by each key they test.
    by_key: HashMap<String, Vec<u32>>,
    svgs: HashMap<String, String>,
    pub fields: HashMap<String, Field>,
    defaults: HashMap<String, Vec<u32>>,
    by_id: HashMap<String, u32>,
    /// The country being edited (crate::region), for regional presets such
    /// as highway/path/bicycle_foot, which iD only offers in some countries.
    pub country: Option<&'static str>,
    /// The tags that can be a point, and those that can be a vertex (iD's
    /// pointTags and vertexTags): the values by key, "*" for any.
    point_tags: TagSet,
    vertex_tags: TagSet,
}

type TagSet = HashMap<String, HashSet<String>>;

/// Whether any one of `tags` is in `set` (iD's osmNodeGeometriesForTags).
fn any_in(set: &TagSet, tags: &Tags) -> bool {
    tags.iter().any(|(k, v)| set.get(k).is_some_and(|values| values.contains("*") || values.contains(v)))
}

/// A preset's tags in the order the file has them: iD counts a preset by
/// its first.
fn in_order<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<(String, String)>, D::Error> {
    struct InOrder;
    impl<'de> serde::de::Visitor<'de> for InOrder {
        type Value = Vec<(String, String)>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a map of tags")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(tag) = map.next_entry()? {
                out.push(tag);
            }
            Ok(out)
        }
    }
    d.deserialize_map(InOrder)
}

impl Presets {
    /// iD's OSM presets.
    pub fn load() -> Self {
        let mut p = Self::from_json(include_str!("../assets/presets.json"), HashMap::new());
        p.address_icons();
        p
    }

    /// iD's Address presets have no icon, so the inspector showed an empty
    /// circle for them: they get a house.
    fn address_icons(&mut self) {
        const HOUSE: &str = "maki-home";
        if !self.svgs.contains_key(HOUSE) {
            return;
        }
        for id in ["address", "addr/interpolation"] {
            if let Some(&i) = self.by_id.get(id) {
                let p = &mut self.list[i as usize];
                if p.icon.is_none() {
                    p.icon = Some(HOUSE.to_string());
                }
            }
        }
    }

    /// Adds a preset that is never offered in the type picker (and that
    /// any real preset on the same tags outranks): for tags iD has no
    /// preset for. It matches points and vertices with `key=value`.
    pub fn add_extra(&mut self, id: &str, name: &str, (key, value): (&str, &str), icon: &str) {
        let i = self.list.len() as u32;
        self.by_key.entry(key.to_string()).or_default().push(i);
        self.by_id.insert(id.to_string(), i);
        self.list.push(Preset {
            id: id.into(),
            name: name.into(),
            terms: vec![name.to_lowercase()],
            remove_tags: None,
            fields: Vec::new(),
            more_fields: Vec::new(),
            tags: vec![(key.into(), value.into())],
            add_tags: Vec::new(),
            geometry: vec![Geom::Point, Geom::Vertex],
            icon: self.svgs.contains_key(icon).then(|| icon.to_string()),
            score: 0.5,
            searchable: false,
            include: Vec::new(),
            exclude: Vec::new(),
        });
    }

    /// The images by icon name, to build another preset set that shares
    /// them.
    pub fn icon_set(&self) -> HashMap<String, String> {
        self.svgs.clone()
    }

    /// The position of the preset with this id.
    pub fn index_of(&self, id: &str) -> Option<u32> {
        self.by_id.get(id).copied()
    }

    /// A preset set from a bundled JSON file; `icons` are the images it
    /// can use besides its own.
    pub fn from_json(json: &str, mut icons: HashMap<String, String>) -> Self {
        let raw: Raw = serde_json::from_str(json).expect("bundled presets");
        icons.extend(raw.icons);
        let mut list = Vec::with_capacity(raw.presets.len());
        let mut by_key: HashMap<String, Vec<u32>> = HashMap::new();
        let (mut point_tags, mut vertex_tags) = (TagSet::new(), TagSet::new());
        for p in raw.presets {
            let geometry: Vec<Geom> = p.geometry.iter().filter_map(|g| Geom::parse(g)).collect();
            let loc = p.location_set.unwrap_or_default();
            let i = list.len() as u32;
            for (k, _) in &p.tags {
                by_key.entry(k.clone()).or_default().push(i);
            }
            // As iD: not the unsearchable or deprecated ones (brand
            // presets aren't in the file).
            if let Some((k, v)) = p.tags.first().filter(|_| p.searchable.unwrap_or(true) && p.replacement.is_none()) {
                for (set, geom) in [(&mut point_tags, Geom::Point), (&mut vertex_tags, Geom::Vertex)] {
                    if geometry.contains(&geom) {
                        set.entry(k.clone()).or_default().insert(v.clone());
                    }
                }
            }
            let mut tags = p.tags;
            tags.sort();
            let mut terms = vec![p.name.to_lowercase()];
            terms.extend(p.terms);
            list.push(Preset {
                id: p.id,
                name: p.name,
                terms,
                remove_tags: p.remove_tags.map(|m| m.into_iter().collect()),
                fields: p.fields,
                more_fields: p.more_fields,
                tags,
                add_tags: p.add_tags.into_iter().collect(),
                geometry,
                icon: p.icon,
                score: p.score.unwrap_or(1.0),
                searchable: p.searchable.unwrap_or(true),
                include: loc.include,
                exclude: loc.exclude,
            });
        }
        let by_id: HashMap<String, u32> = list.iter().enumerate().map(|(i, p)| (p.id.clone(), i as u32)).collect();
        let defaults = raw
            .defaults
            .into_iter()
            .map(|(g, ids)| (g, ids.iter().filter_map(|id| by_id.get(id).copied()).collect()))
            .collect();
        Self { list, by_key, svgs: icons, fields: raw.fields, defaults, by_id, country: None, point_tags, vertex_tags }
    }

    /// Whether iD offers this field in the country being edited (iD's
    /// preset.fields(loc) drops the others).
    pub fn field_available(&self, f: &Field) -> bool {
        crate::region::location_allows(&f.location.include, &f.location.exclude, self.country)
    }

    /// Whether iD offers this preset in the country being edited.
    pub fn available(&self, i: u32) -> bool {
        let p = self.get(i);
        crate::region::location_allows(&p.include, &p.exclude, self.country)
    }

    pub fn by_id(&self, id: &str) -> Option<u32> {
        self.by_id.get(id).copied()
    }

    /// The fallback preset for untagged features ("point", "line", ...).
    pub fn fallback(&self, geom: Geom) -> Option<u32> {
        self.by_id(match geom {
            Geom::Vertex => "point",
            g => g.name(),
        })
    }

    /// Presets for the picker: the defaults for this geometry when the
    /// search is empty, otherwise iD-like ranking (name prefix, then name
    /// contains, then a search term).
    pub fn search(&self, query: &str, geom: Geom, limit: usize) -> Vec<u32> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            let mut d = self.defaults.get(geom.name()).cloned().unwrap_or_default();
            d.retain(|&i| self.available(i));
            return d;
        }
        let mut hits: Vec<(u8, usize, u32)> = Vec::new();
        for (i, p) in self.list.iter().enumerate() {
            if !p.searchable || !p.geometry.contains(&geom) || !self.available(i as u32) {
                continue;
            }
            let name = &p.terms[0];
            let rank = if name.starts_with(&q) {
                0
            } else if name.contains(&q) {
                1
            } else if p.terms[1..].iter().any(|t| t.starts_with(&q)) {
                2
            } else if p.tags.iter().any(|(k, v)| format!("{k}={v}").contains(&q)) {
                3
            } else {
                continue;
            };
            hits.push((rank, name.len(), i as u32));
        }
        hits.sort();
        hits.into_iter().take(limit).map(|h| h.2).collect()
    }

    /// Switches a feature's tags from one preset to another, the way iD's
    /// actionChangePreset does (preset.unsetTags then preset.setTags):
    /// - the old preset's removeTags go, by key, except keys the new preset
    ///   sets or (unless it is a parent of the old one) has a field for;
    /// - old field defaults still at their default go, new ones are added
    ///   (Traffic Signals gets traffic_signals=signal...);
    /// - area=yes is kept only where the new tags don't make an area by
    ///   themselves (a hedge or station drawn as an area needs it).
    pub fn change_preset(&self, tags: &Tags, from: Option<u32>, to: u32, geom: Geom) -> Tags {
        let new = self.get(to);
        let add = new.effective_add_tags();
        let fields_of = |p: &Preset| -> Vec<&Field> {
            p.fields
                .iter()
                .chain(&p.more_fields)
                .filter_map(|id| self.fields.get(id))
                .filter(|f| (f.geometry.is_empty() || f.geometry.iter().any(|g| g == geom.name())) && self.field_available(f))
                .collect()
        };
        // Keys the new preset cares about are kept.
        let mut keep: Vec<String> = add.iter().map(|(k, _)| k.clone()).collect();
        if let Some(old) = from.map(|f| self.get(f)) {
            if !old.id.starts_with(&new.id) {
                keep.extend(fields_of(new).iter().filter_map(|f| f.key.clone()));
            }
        }
        let mut t = tags.clone();
        if let Some(old) = from.map(|f| self.get(f)) {
            let remove = old.remove_tags.clone().unwrap_or_else(|| old.effective_add_tags());
            for (k, _) in remove {
                if !keep.contains(&k) {
                    t.remove(&k);
                }
            }
            for f in fields_of(old) {
                if let (Some(k), Some(d)) = (&f.key, &f.default) {
                    if t.get(k) == Some(d) && !keep.contains(k) {
                        t.remove(k);
                    }
                }
            }
        }
        // iD's unsetTags always drops area; setTags puts it back if needed.
        t.remove("area");
        for (k, v) in &add {
            if v == "*" {
                // Any value will do: keep one that is there, unless the
                // preset is about this key (building=* sets building=yes).
                if new.tags.iter().any(|(pk, _)| pk == k) || !t.contains_key(k) {
                    t.insert(k.clone(), "yes".into());
                }
            } else {
                t.insert(k.clone(), v.clone());
            }
        }
        // A line kept as a line by area=no stays one if the new tags would
        // otherwise read as an area (a closed leisure=track).
        if geom == Geom::Line && tags.get("area").map(String::as_str) == Some("no") && !t.contains_key("area") && crate::style::is_area(&t) {
            t.insert("area".into(), "no".into());
        }
        if geom == Geom::Area && !add.iter().any(|(k, _)| k == "area") {
            let can_be_line = new.geometry.contains(&Geom::Line);
            let implies_area = add.iter().any(|(k, v)| {
                let one: Tags = [(k.clone(), if v == "*" { "yes".to_string() } else { v.clone() })].into_iter().collect();
                crate::style::is_area(&one) && (!can_be_line || crate::style::area_exception(k, v))
            });
            if !implies_area {
                t.insert("area".into(), "yes".into());
            }
        }
        for f in fields_of(new) {
            if let (Some(k), Some(d)) = (&f.key, &f.default) {
                if !t.contains_key(k) {
                    t.insert(k.clone(), d.clone());
                }
            }
        }
        t
    }

    /// The best preset for these tags and geometry (iD's presetIndex.match).
    pub fn match_tags(&self, tags: &Tags, geom: Geom) -> Option<u32> {
        let mut best: Option<(f32, u32)> = None;
        for k in tags.keys() {
            let Some(cands) = self.by_key.get(k) else { continue };
            for &i in cands {
                let p = &self.list[i as usize];
                if !p.geometry.contains(&geom) || !self.available(i) {
                    continue;
                }
                let s = score(p, tags);
                if s >= 0.0 && best.is_none_or(|(b, _)| s > b) {
                    best = Some((s, i));
                }
            }
        }
        // Like iD (#4353): a feature with only part of an address, or an
        // address and nothing that says what it is, is an Address.
        if best.is_none_or(|(_, i)| self.is_fallback(i)) && tags.keys().any(|k| k.starts_with("addr:")) {
            if let Some(a) = self.by_key.get("addr:*").and_then(|c| c.iter().find(|&&i| self.get(i).geometry.contains(&geom))) {
                return Some(*a);
            }
        }
        best.map(|(_, i)| i)
    }

    /// The best presets for a node with these tags, as a point and as a
    /// vertex: (score as a point, score as a vertex).
    fn node_scores(&self, tags: &Tags) -> (Option<f32>, Option<f32>) {
        let s = |g: Geom| self.match_tags(tags, g).map(|i| score(self.get(i), tags).max(0.0));
        (s(Geom::Point), s(Geom::Vertex))
    }

    /// Whether a line may use a node with these tags (iD's allowsVertex): not
    /// when what it matches best is only ever a point, such as a cafe or a
    /// shop. A node that matches nothing may be used.
    pub fn allows_vertex(&self, tags: &Tags) -> bool {
        let (point, vertex) = self.node_scores(tags);
        point.is_none_or(|p| vertex.is_some_and(|v| v >= p))
    }

    /// Whether these tags only make sense on a vertex of a line (a crossing,
    /// traffic signals): such a node has no place on its own.
    /// Decided tag by tag, as iD does when a way is deleted: one tag that
    /// can be a point is enough to keep the node.
    pub fn vertex_only(&self, tags: &Tags) -> bool {
        !any_in(&self.point_tags, tags) && any_in(&self.vertex_tags, tags)
    }

    /// The icon to draw for these tags. When only the plain fallback
    /// ("Point") matches, a lifecycle-prefixed tag such as
    /// abandoned:railway=station borrows the icon of what it used to be.
    pub fn icon_for(&self, tags: &Tags, geom: Geom) -> Option<String> {
        match self.match_tags(tags, geom) {
            Some(i) if !self.is_fallback(i) => self.get(i).icon.clone(),
            _ => self.lifecycle(tags, geom).and_then(|(_, i)| self.get(i).icon.clone()),
        }
    }

    /// The plain preset for a geometry (Point, Line, Area...), which has no
    /// tags of its own.
    pub fn is_fallback(&self, i: u32) -> bool {
        // The Area fallback carries area=yes, so compare with the fallbacks
        // themselves rather than looking for an empty tag list.
        self.get(i).tags.is_empty()
            || [Geom::Point, Geom::Vertex, Geom::Line, Geom::Area, Geom::Relation].iter().any(|g| self.fallback(*g) == Some(i))
    }

    /// For tags with a lifecycle prefix (abandoned:railway=station): a word
    /// for the state ("Abandoned") and the preset of what the feature was.
    /// Each prefix is matched on its own tags, so the word always belongs to
    /// the tags that found the preset.
    pub fn lifecycle(&self, tags: &Tags, geom: Geom) -> Option<(&'static str, u32)> {
        const LIFECYCLE: [(&str, &str); 7] = [
            ("abandoned:", "Abandoned"),
            ("disused:", "Disused"),
            ("was:", "Former"),
            ("demolished:", "Demolished"),
            ("removed:", "Removed"),
            ("razed:", "Razed"),
            ("construction:", "Under construction:"),
        ];
        LIFECYCLE.iter().find_map(|(prefix, word)| {
            let bare: Tags = tags
                .iter()
                .filter_map(|(k, v)| k.strip_prefix(prefix).map(|rest| (rest.to_string(), v.clone())))
                .collect();
            let i = self.match_tags(&bare, geom)?;
            (!self.is_fallback(i)).then_some((*word, i))
        })
    }

    pub fn get(&self, i: u32) -> &Preset {
        &self.list[i as usize]
    }

    /// A preset's icon, or iD's stand-in for its geometry when it has none
    /// (some bundled sets have none), so no preset shows a blank.
    pub fn icon_of(&self, i: u32) -> Option<&str> {
        let p = self.get(i);
        if let Some(icon) = p.icon.as_deref() {
            return Some(icon);
        }
        let has = |g: Geom| p.geometry.contains(&g);
        let stand_in = if has(Geom::Point) || has(Geom::Vertex) {
            "maki-marker-stroked"
        } else if has(Geom::Line) {
            "iD-other-line"
        } else if has(Geom::Area) {
            "maki-square-stroked"
        } else if has(Geom::Relation) {
            "iD-relation"
        } else {
            return None;
        };
        self.svgs.contains_key(stand_in).then_some(stand_in)
    }

    pub fn svg(&self, icon: &str) -> Option<&str> {
        self.svgs.get(icon).map(|s| s.as_str())
    }
}

/// OSM's presets, for the edit store, which holds none of its own.
pub fn shared() -> &'static Presets {
    static PRESETS: std::sync::OnceLock<Presets> = std::sync::OnceLock::new();
    PRESETS.get_or_init(Presets::load)
}

impl Preset {
    /// iD's addTags, which default to the preset's own tags.
    pub fn effective_add_tags(&self) -> Vec<(String, String)> {
        if self.add_tags.is_empty() {
            self.tags.clone()
        } else {
            self.add_tags.clone()
        }
    }
}

/// iD's preset.matchScore.
fn score(p: &Preset, tags: &Tags) -> f32 {
    let mut s = 0.0;
    for (k, v) in &p.tags {
        match tags.get(k) {
            Some(t) if t == v => s += p.score,
            Some(_) if v == "*" => s += p.score / 2.0,
            _ => return -1.0,
        }
    }
    for (k, v) in &p.add_tags {
        if !p.tags.iter().any(|(pk, _)| pk == k) && tags.get(k) == Some(v) {
            s += p.score;
        }
    }
    if !p.searchable {
        s *= 0.999;
    }
    s
}

/// Rasterised icons, as white masks to tint when drawn.
#[derive(Default)]
pub struct IconCache {
    tex: HashMap<String, Option<TextureHandle>>,
}

impl IconCache {
    pub fn get(&mut self, ctx: &egui::Context, presets: &Presets, icon: &str) -> Option<TextureHandle> {
        if let Some(t) = self.tex.get(icon) {
            return t.clone();
        }
        let t = presets.svg(icon).and_then(|svg| rasterise(svg, 48)).map(|img| ctx.load_texture(format!("icon-{icon}"), img, TextureOptions::LINEAR));
        self.tex.insert(icon.to_string(), t.clone());
        t
    }
}

fn rasterise(svg: &str, px: u32) -> Option<ColorImage> {
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = px as f32 / size.width().max(size.height());
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px)?;
    let dx = (px as f32 - size.width() * scale) / 2.0;
    let dy = (px as f32 - size.height() * scale) / 2.0;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut pixmap.as_mut());
    // Keep only coverage: white with the icon's alpha.
    let rgba: Vec<u8> = pixmap.data().chunks(4).flat_map(|c| [255, 255, 255, c[3]]).collect();
    Some(ColorImage::from_rgba_unmultiplied([px as usize, px as usize], &rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn address_preset_has_an_icon() {
        let p = Presets::load();
        let t = tags(&[("addr:housenumber", "21"), ("address_point", "building")]);
        let i = p.match_tags(&t, Geom::Point).unwrap();
        assert_eq!(p.get(i).id, "address");
        assert_eq!(p.get(i).icon.as_deref(), Some("maki-home"));
    }

    /// Real tag sets and the preset iD picks for them in Great Britain
    /// (worked out with iD's presetIndex.matchTags on the same schema).
    #[test]
    fn matches_like_id_in_great_britain() {
        let mut p = Presets::load();
        p.country = Some("gb");
        #[rustfmt::skip]
        let cases: &[(Geom, &[(&str, &str)], &str)] = &[
            (Geom::Line, &[("highway", "motorway"), ("ref", "M54")], "highway/motorway"),
            (Geom::Line, &[("highway", "trunk"), ("ref", "A442")], "highway/trunk"),
            (Geom::Line, &[("highway", "primary")], "highway/primary"),
            (Geom::Line, &[("highway", "secondary")], "highway/secondary"),
            (Geom::Line, &[("highway", "tertiary")], "highway/tertiary"),
            (Geom::Line, &[("highway", "unclassified")], "highway/unclassified"),
            (Geom::Line, &[("highway", "residential"), ("name", "Gower Street")], "highway/residential"),
            (Geom::Line, &[("highway", "service")], "highway/service"),
            (Geom::Line, &[("highway", "service"), ("service", "parking_aisle")], "highway/service/parking_aisle"),
            (Geom::Line, &[("highway", "service"), ("service", "driveway")], "highway/service/driveway"),
            (Geom::Line, &[("highway", "living_street")], "highway/living_street"),
            (Geom::Line, &[("highway", "motorway_link")], "highway/motorway_link"),
            (Geom::Line, &[("highway", "trunk_link")], "highway/trunk_link"),
            (Geom::Line, &[("highway", "primary_link")], "highway/primary_link"),
            (Geom::Line, &[("highway", "primary"), ("junction", "roundabout"), ("oneway", "yes")], "highway/primary"),
            (Geom::Line, &[("highway", "footway")], "highway/footway"),
            (Geom::Line, &[("highway", "footway"), ("footway", "sidewalk")], "highway/footway/sidewalk"),
            (Geom::Line, &[("highway", "footway"), ("footway", "crossing"), ("crossing", "traffic_signals")], "highway/footway/crossing/traffic_signals"),
            (Geom::Line, &[("highway", "footway"), ("footway", "crossing"), ("crossing", "uncontrolled"), ("crossing:markings", "zebra")], "highway/footway/crossing/uncontrolled"),
            (Geom::Line, &[("highway", "path"), ("foot", "designated"), ("bicycle", "designated")], "highway/path"),
            (Geom::Line, &[("highway", "cycleway"), ("foot", "designated")], "highway/cycleway/bicycle_foot"),
            (Geom::Line, &[("highway", "cycleway")], "highway/cycleway"),
            (Geom::Vertex, &[("highway", "crossing"), ("crossing", "traffic_signals")], "highway/crossing/traffic_signals"),
            (Geom::Vertex, &[("highway", "traffic_signals")], "highway/traffic_signals"),
            (Geom::Vertex, &[("highway", "give_way")], "highway/give_way"),
            (Geom::Vertex, &[("highway", "mini_roundabout")], "highway/mini_roundabout"),
            (Geom::Area, &[("amenity", "parking")], "amenity/parking"),
            (Geom::Area, &[("amenity", "parking"), ("parking", "multi-storey")], "amenity/parking/multi-storey"),
            (Geom::Point, &[("amenity", "parking_entrance")], "amenity"),
            (Geom::Area, &[("building", "yes")], "building"),
            (Geom::Area, &[("building", "house")], "building/house"),
            (Geom::Area, &[("building", "retail"), ("shop", "supermarket"), ("name", "Tesco")], "shop/supermarket"),
            (Geom::Point, &[("shop", "convenience")], "shop/convenience"),
            (Geom::Point, &[("amenity", "cafe")], "amenity/cafe"),
            (Geom::Point, &[("amenity", "pub")], "amenity/pub"),
            (Geom::Area, &[("landuse", "residential")], "landuse/residential"),
            (Geom::Area, &[("landuse", "grass")], "landuse/grass"),
            (Geom::Area, &[("natural", "water"), ("water", "pond")], "natural/water/pond"),
            (Geom::Area, &[("natural", "wood")], "natural/wood"),
            (Geom::Line, &[("railway", "rail")], "railway/rail"),
            (Geom::Line, &[("railway", "rail"), ("service", "siding")], "railway/rail"),
            (Geom::Line, &[("waterway", "stream")], "waterway/stream"),
            (Geom::Line, &[("barrier", "fence")], "barrier/fence"),
            (Geom::Vertex, &[("barrier", "gate")], "barrier/gate"),
            (Geom::Point, &[("addr:housenumber", "12"), ("addr:street", "High Street")], "address"),
            (Geom::Vertex, &[("addr:housenumber", "12")], "address"),
            (Geom::Area, &[("addr:housenumber", "12"), ("area", "yes")], "address"),
            (Geom::Area, &[("type", "multipolygon"), ("landuse", "forest")], "landuse/forest"),
            (Geom::Relation, &[("type", "multipolygon")], "type/multipolygon"),
            (Geom::Relation, &[("type", "route"), ("route", "bus")], "type/route/bus"),
            (Geom::Relation, &[("type", "restriction"), ("restriction", "no_right_turn")], "type/restriction/no_right_turn"),
            (Geom::Point, &[("abandoned:railway", "station")], "point"),
            (Geom::Line, &[("disused:railway", "rail")], "disused/railway"),
            (Geom::Line, &[("highway", "construction"), ("construction", "residential")], "highway/construction"),
            (Geom::Point, &[("historic", "memorial"), ("memorial", "blue_plaque")], "historic/memorial/blue_plaque-GB-IE"),
            (Geom::Point, &[("name", "Something")], "point"),
            (Geom::Line, &[("area", "yes")], "line"),
            (Geom::Area, &[("area", "yes")], "area"),
            (Geom::Point, &[("traffic_sign", "maxspeed")], "traffic_sign/maxspeed"),
        ];
        let mut wrong = Vec::new();
        for (geom, kv, want) in cases {
            let got = p.match_tags(&tags(kv), *geom).or_else(|| p.fallback(*geom)).map(|i| p.get(i).id.as_str()).unwrap_or("none");
            if got != *want {
                wrong.push(format!("{kv:?} as {}: {got}, iD: {want}", geom.name()));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn regional_presets_follow_the_country() {
        let mut p = Presets::load();
        let path = tags(&[("highway", "path"), ("foot", "designated"), ("bicycle", "designated")]);
        let link = tags(&[("highway", "motorway_link")]);
        p.country = Some("gb");
        assert_eq!(p.get(p.match_tags(&path, Geom::Line).unwrap()).id, "highway/path");
        assert_eq!(p.get(p.match_tags(&link, Geom::Line).unwrap()).id, "highway/motorway_link");
        // The picker lists one Motorway Link, not the US variant as well.
        let hits = p.search("motorway link", Geom::Line, 50);
        assert_eq!(hits.iter().filter(|&&i| p.get(i).name == "Motorway Link").count(), 1);
        p.country = Some("us");
        assert_eq!(p.get(p.match_tags(&link, Geom::Line).unwrap()).id, "highway/motorway_link-US-CA");
    }

    #[test]
    fn regional_fields_show_once() {
        // iD offers one Crossing Markings field per place; Brisk showed all
        // four (Bulgaria, Germany..., Poland and the rest) on a UK crossing.
        for country in [Some("gb"), None] {
            let mut p = Presets::load();
            p.country = country;
            for id in ["highway/footway/crossing/uncontrolled", "highway/crossing/uncontrolled", "highway/footway/crossing"] {
                let pre = p.get(p.by_id(id).unwrap());
                let markings: Vec<&String> = pre
                    .fields
                    .iter()
                    .filter(|f| p.fields[*f].key.as_deref() == Some("crossing:markings") && p.field_available(&p.fields[*f]))
                    .collect();
                assert_eq!(markings.len(), 1, "{id} in {country:?}: {markings:?}");
            }
        }
        let mut p = Presets::load();
        p.country = Some("gb");
        assert!(p.field_available(&p.fields["post_box/type-GB"]));
        assert!(!p.field_available(&p.fields["post_box/type"]));
        assert!(!p.field_available(&p.fields["drive_through-US"]));
    }

    #[test]
    fn the_area_fallback_counts_as_a_fallback() {
        let p = Presets::load();
        let area = p.fallback(Geom::Area).expect("area fallback");
        assert!(p.is_fallback(area));
        let mp = tags(&[("highway", "pedestrian"), ("type", "multipolygon")]);
        let i = p.match_tags(&mp, Geom::Area).expect("pedestrian area");
        assert!(!p.is_fallback(i));
        assert_eq!(p.get(i).name, "Pedestrian Area");
    }

    #[test]
    fn lifecycle_tags_borrow_the_old_icon() {
        let p = Presets::load();
        let station = p.icon_for(&tags(&[("railway", "station")]), Geom::Point);
        assert!(station.is_some());
        assert_eq!(p.icon_for(&tags(&[("abandoned:railway", "station"), ("name", "Millbrook and Oakley")]), Geom::Point), station);
        assert_eq!(p.icon_for(&tags(&[("name", "Nothing else")]), Geom::Point), None);
        let (word, i) = p.lifecycle(&tags(&[("abandoned:railway", "station")]), Geom::Point).expect("lifecycle");
        assert_eq!(word, "Abandoned");
        assert_eq!(p.get(i).tags, vec![("railway".to_string(), "station".to_string())]);
        // The word comes from the prefix that found the feature.
        let (word, _) = p.lifecycle(&tags(&[("abandoned:name", "Old Name"), ("removed:railway", "station")]), Geom::Point).expect("lifecycle");
        assert_eq!(word, "Removed");
    }

    #[test]
    fn search_ranks_name_prefix_first() {
        let p = Presets::load();
        let hits = p.search("resid", Geom::Line, 5);
        assert_eq!(p.get(hits[0]).id, "highway/residential");
        // Empty search gives the iD defaults for the geometry.
        assert!(!p.search("", Geom::Point, 50).is_empty());
        // Search terms count too: "street" finds roads.
        assert!(p.search("street", Geom::Line, 50).iter().any(|&i| p.get(i).id == "highway/residential"));
    }

    #[test]
    fn change_preset_swaps_type_tags_and_keeps_the_rest() {
        let p = Presets::load();
        let t = tags(&[("highway", "residential"), ("name", "Gower Street"), ("surface", "asphalt")]);
        let from = p.match_tags(&t, Geom::Line);
        let to = p.by_id("highway/service").unwrap();
        let new = p.change_preset(&t, from, to, Geom::Line);
        assert_eq!(new, tags(&[("highway", "service"), ("name", "Gower Street"), ("surface", "asphalt")]));
        // A "*" tag becomes "yes" (building=*).
        let b = p.change_preset(&Tags::new(), None, p.by_id("building").unwrap(), Geom::Area);
        assert_eq!(b.get("building").map(|s| s.as_str()), Some("yes"));
    }

    /// What iD's actionChangePreset gives for the same change.
    #[test]
    fn change_preset_matches_id() {
        let mut p = Presets::load();
        p.country = Some("gb");
        let change = |t: &[(&str, &str)], geom: Geom, to: &str| {
            let t = tags(t);
            let from = p.match_tags(&t, geom).or_else(|| p.fallback(geom));
            p.change_preset(&t, from, p.by_id(to).unwrap(), geom)
        };
        // A new area made a hedge or a station keeps area=yes (else it
        // turns into a line); made a car park it doesn't need it.
        assert_eq!(change(&[("area", "yes")], Geom::Area, "barrier/hedge"), tags(&[("barrier", "hedge"), ("area", "yes")]));
        assert_eq!(change(&[("area", "yes")], Geom::Area, "railway/station"), tags(&[("railway", "station")]));
        // ...because a closed railway=station way is an area (iD's
        // osmAreaKeysExceptions), as are motorway services.
        assert!(crate::style::is_area(&tags(&[("railway", "station"), ("name", "Ashford Central")])));
        assert!(crate::style::is_area(&tags(&[("highway", "services")])));
        assert!(!crate::style::is_area(&tags(&[("highway", "service")])));
        assert_eq!(change(&[("area", "yes")], Geom::Area, "amenity/parking"), tags(&[("amenity", "parking")]));
        // A closed track kept as a line by area=no stays a line.
        let cycling = change(&[("leisure", "track"), ("area", "no")], Geom::Line, "leisure/track/cycling");
        assert_eq!(cycling.get("area").map(String::as_str), Some("no"));
        assert_eq!(cycling.get("sport").map(String::as_str), Some("cycling"));
        // A hedge area made grass loses area=yes.
        assert_eq!(change(&[("barrier", "hedge"), ("area", "yes")], Geom::Area, "landuse/grass"), tags(&[("landuse", "grass")]));
        // Field defaults: a new traffic signal says what kind it is.
        assert_eq!(
            change(&[], Geom::Vertex, "highway/traffic_signals"),
            tags(&[("highway", "traffic_signals"), ("traffic_signals", "signal")])
        );
        // ...and they go again when the type changes.
        assert_eq!(change(&[("highway", "traffic_signals"), ("traffic_signals", "signal")], Geom::Vertex, "highway/give_way"), tags(&[("highway", "give_way")]));
        // A marked crossing gets crossing:markings=yes, as in iD.
        assert_eq!(
            change(&[("highway", "footway")], Geom::Line, "highway/footway/crossing/uncontrolled"),
            tags(&[("highway", "footway"), ("footway", "crossing"), ("crossing", "uncontrolled"), ("crossing:markings", "yes")])
        );
        // A parking aisle made a plain service road loses service=parking_aisle
        // (the new preset is its parent)...
        assert_eq!(change(&[("highway", "service"), ("service", "parking_aisle")], Geom::Line, "highway/service"), tags(&[("highway", "service")]));
        // ...but a multi-storey car park made a Park & Ride keeps
        // parking=multi-storey, which Park & Ride has a field for (iD #9372).
        let pr = change(&[("amenity", "parking"), ("parking", "multi-storey")], Geom::Area, "amenity/parking/park_ride");
        assert_eq!(pr.get("parking").map(String::as_str), Some("multi-storey"));
        assert_eq!(pr.get("park_ride").map(String::as_str), Some("yes"));
        // A building's type: building=house made a plain Building is yes.
        assert_eq!(change(&[("building", "house")], Geom::Area, "building"), tags(&[("building", "yes")]));
    }

    #[test]
    fn fields_resolve_and_prerequisites_hide() {
        let p = Presets::load();
        let res = p.get(p.by_id("highway/residential").unwrap());
        assert!(res.fields.iter().any(|f| f == "surface"));
        let tunnel_name = &p.fields["tunnel/name"];
        assert!(!tunnel_name.shown_for(&tags(&[("highway", "residential")]), Geom::Line));
        assert!(tunnel_name.shown_for(&tags(&[("highway", "residential"), ("tunnel", "yes")]), Geom::Line));
    }
}

#[cfg(test)]
mod inspector_fix_tests {
    use super::*;

    #[test]
    fn a_prefix_field_has_a_value_when_a_key_starts_with_it() {
        let presets = Presets::load();
        let diet = presets.fields.get("diet_multi").unwrap();
        let tags = |k: &str| -> Tags { [(k.to_string(), "yes".to_string())].into_iter().collect() };
        assert!(diet.has_value(&tags("diet:vegan")));
        assert!(!diet.has_value(&tags("diet")));
    }
}

#[cfg(test)]
mod ops_tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn only_some_points_can_be_vertices() {
        let p = shared();
        for t in [&[][..], &[("barrier", "gate")], &[("amenity", "bench")], &[("highway", "crossing")], &[("made_up", "thing")]] {
            assert!(p.allows_vertex(&tags(t)), "{t:?}");
        }
        for t in [&[("amenity", "cafe")][..], &[("shop", "bakery")], &[("amenity", "cafe"), ("addr:street", "High Street")], &[("shop", "made_up")]] {
            assert!(!p.allows_vertex(&tags(t)), "{t:?}");
        }
        for t in [&[("highway", "crossing")][..], &[("highway", "traffic_signals")], &[("highway", "stop")], &[("highway", "give_way")], &[("highway", "turning_circle")]] {
            assert!(p.vertex_only(&tags(t)), "{t:?}");
        }
        for t in [&[][..], &[("amenity", "bench")], &[("amenity", "cafe")], &[("highway", "bus_stop")], &[("made_up", "thing")]] {
            assert!(!p.vertex_only(&tags(t)), "{t:?}");
        }
    }
}

#[cfg(test)]
mod road_delete_tests {
    use super::*;

    #[test]
    fn one_tag_that_can_be_a_point_keeps_the_node() {
        let tags = |kv: &[(&str, &str)]| -> Tags { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let p = shared();
        for t in [
            &[("highway", "crossing"), ("crossing", "marked"), ("amenity", "bench")][..],
            &[("highway", "crossing"), ("crossing", "zebra"), ("tourism", "information")],
            &[("highway", "crossing"), ("crossing", "traffic_signals"), ("emergency", "defibrillator")],
        ] {
            assert!(!p.vertex_only(&tags(t)), "{t:?}");
        }
        assert!(p.vertex_only(&tags(&[("highway", "crossing"), ("crossing", "marked")])));
    }
}
