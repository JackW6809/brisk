//! Map features that can be hidden, like iD's "Map Features" list.
//!
//! OSM uses iD's own groups (points, traffic roads, service roads, paths,
//! buildings, …). A plugin's data (see `crate::dataset`) brings groups of
//! its own. Hidden features aren't drawn and can't be clicked; they stay
//! loaded, so turning a group back on is instant.

use crate::dataset::Dataset;
use crate::osm::Tags;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// One toggle. `parent` makes it a sub-item.
pub struct Group {
    pub key: &'static str,
    pub label: &'static str,
    pub parent: Option<&'static str>,
    pub on_by_default: bool,
}

const fn g(key: &'static str, label: &'static str) -> Group {
    Group { key, label, parent: None, on_by_default: true }
}

/// iD's feature groups, in iD's order.
pub const OSM: &[Group] = &[
    g("points", "Points"),
    g("traffic_roads", "Traffic Roads"),
    g("service_roads", "Service Roads"),
    g("paths", "Paths"),
    g("buildings", "Buildings"),
    g("building_parts", "Building Parts"),
    g("indoor", "Indoor Features"),
    g("landuse", "Landuse Features"),
    g("boundaries", "Boundaries"),
    g("water", "Water Features"),
    g("rail", "Rail Features"),
    g("pistes", "Pistes"),
    g("aerialways", "Aerial Features"),
    g("power", "Power Features"),
    g("past_future", "Past/Future Features"),
    g("others", "Other Features"),
];
/// The name the groups of iD's list are kept under.
pub const OSM_NAME: &str = "osm";

/// Which groups are hidden, for OSM and for the data of each plugin.
#[derive(Clone)]
pub struct Filter {
    /// The plugin's data in use (None: OSM).
    dataset: Option<Arc<dyn Dataset>>,
    /// The hidden group keys, by dataset name.
    hidden: HashMap<&'static str, HashSet<&'static str>>,
    /// Ways the dataset marks when the data changes (see
    /// [`Dataset::way_marks`]), set by the app.
    pub marks: Arc<HashSet<i64>>,
}

/// The groups of `list` that start hidden.
pub fn off_by_default(list: &[Group]) -> HashSet<&'static str> {
    list.iter().filter(|g| !g.on_by_default).map(|g| g.key).collect()
}

impl Default for Filter {
    fn default() -> Self {
        Self { dataset: None, hidden: HashMap::from([(OSM_NAME, off_by_default(OSM))]), marks: Default::default() }
    }
}

impl Filter {
    /// Switches to the groups of a dataset (None: OSM's). What was hidden
    /// before is kept; a dataset's groups start as its defaults.
    pub fn set_dataset(&mut self, d: Option<Arc<dyn Dataset>>) {
        if let Some(d) = &d {
            self.hidden.entry(d.name()).or_insert_with(|| off_by_default(d.groups()));
        }
        self.dataset = d;
    }

    /// The dataset in use.
    pub fn dataset(&self) -> Option<&Arc<dyn Dataset>> {
        self.dataset.as_ref()
    }

    /// The name of the groups in use.
    pub fn name(&self) -> &'static str {
        self.dataset.as_ref().map_or(OSM_NAME, |d| d.name())
    }

    pub fn groups(&self) -> &'static [Group] {
        self.dataset.as_ref().map_or(OSM, |d| d.groups())
    }

    /// Works out the dataset's marked ways from the data.
    pub fn refresh_marks(&mut self, g: &crate::osm::Graph) {
        self.marks = Arc::new(self.dataset.as_ref().map(|d| d.way_marks(g)).unwrap_or_default());
    }

    /// How deep a group sits (0 at the top).
    pub fn depth(&self, key: &str) -> usize {
        let mut d = 0;
        let mut k = key;
        while let Some(p) = self.groups().iter().find(|g| g.key == k).and_then(|g| g.parent) {
            d += 1;
            k = p;
        }
        d
    }

    fn hidden(&self) -> &HashSet<&'static str> {
        &self.hidden[self.name()]
    }

    pub fn is_on(&self, key: &str) -> bool {
        !self.hidden().contains(key)
    }

    /// On, and every group above it on too.
    pub fn on_with_parents(&self, key: &str) -> bool {
        let mut k = key;
        loop {
            if !self.is_on(k) {
                return false;
            }
            match self.groups().iter().find(|g| g.key == k).and_then(|g| g.parent) {
                Some(p) => k = p,
                None => return true,
            }
        }
    }

    pub fn set(&mut self, key: &'static str, on: bool) {
        let name = self.name();
        let h = self.hidden.entry(name).or_default();
        if on {
            h.remove(key);
        } else {
            h.insert(key);
        }
    }

    /// Turns every group on or off.
    pub fn set_all(&mut self, on: bool) {
        for g in self.groups() {
            self.set(g.key, on);
        }
    }

    /// The hidden group keys of the groups called `name`, whose groups are
    /// `groups` (before they were ever in use, the defaults).
    pub fn hidden_keys(&self, name: &str, groups: &[Group]) -> Vec<String> {
        let mut v: Vec<String> = match self.hidden.get(name) {
            Some(h) => h.iter().map(|k| k.to_string()).collect(),
            None => off_by_default(groups).iter().map(|k| k.to_string()).collect(),
        };
        v.sort();
        v
    }

    /// Hides exactly these groups of the ones called `name` (unknown keys
    /// are skipped).
    pub fn set_hidden(&mut self, name: &'static str, groups: &[Group], keys: &[String]) {
        let h: HashSet<&'static str> = groups.iter().filter(|g| keys.iter().any(|k| k == g.key)).map(|g| g.key).collect();
        self.hidden.insert(name, h);
    }

    /// How many features of the current kind are hidden.
    pub fn hidden_count(&self) -> usize {
        self.hidden().len()
    }

    /// Is this way (or a relation drawn as one) with these tags shown?
    pub fn way_shown(&self, id: i64, tags: &Tags, closed: bool) -> bool {
        if let Some(d) = &self.dataset {
            return d.way_shown(self, id, tags, closed);
        }
        self.is_on(osm_group(tags, closed))
    }

    /// Is the node a point in its own right? It is on no way, or it has tags
    /// and every way it is on has a fixed shape (see
    /// [`Dataset::fixed_shape`]): such a line only links the point to
    /// something, as a place's entry point line does.
    pub fn standalone(&self, store: &crate::osm::Store, id: crate::osm::Id) -> bool {
        let parents = store.parent_ways(id);
        if parents.is_empty() {
            return true;
        }
        let Some(d) = &self.dataset else { return false };
        store.cur.nodes.get(&id).is_some_and(|n| !n.tags.is_empty())
            && parents.iter().all(|w| store.cur.ways.get(w).is_some_and(|w| d.fixed_shape(&w.tags)))
    }

    /// Is a stand-alone point (not part of a way) with these tags shown?
    pub fn point_shown(&self, tags: &Tags) -> bool {
        if let Some(d) = &self.dataset {
            return d.point_shown(self, tags);
        }
        self.is_on("points")
    }
}

pub const TRAFFIC: &[&str] = &[
    "motorway", "motorway_link", "trunk", "trunk_link", "primary", "primary_link", "secondary", "secondary_link",
    "tertiary", "tertiary_link", "residential", "unclassified", "living_street", "busway",
];
pub const SERVICE: &[&str] = &["service", "road", "track"];
const PATHS: &[&str] = &["path", "footway", "cycleway", "bridleway", "steps", "pedestrian", "corridor"];
const LIFECYCLE: &[&str] = &["proposed", "planned", "construction", "disused", "abandoned", "dismantled", "razed", "demolished", "obliterated"];

/// iD's feature group for an OSM way, checked in iD's order.
pub fn osm_group(tags: &Tags, closed: bool) -> &'static str {
    let get = |k: &str| tags.get(k).map(String::as_str);
    let has = |k: &str| get(k).is_some_and(|v| v != "no");
    // A road or path in use stays in its own group, whatever else is on it
    // (a cycle path along an old railway), as in iD.
    let in_use = get("highway").is_some_and(|h| TRAFFIC.contains(&h) || SERVICE.contains(&h) || PATHS.contains(&h));
    let lifecycle = !in_use && LIFECYCLE.iter().any(|p| {
        tags.keys().any(|k| k.starts_with(&format!("{p}:")))
            || tags.values().any(|v| v == p) && (has("highway") || has("railway") || has("building") || has("landuse"))
    });
    if lifecycle {
        return "past_future";
    }
    if let Some(h) = get("highway") {
        if TRAFFIC.contains(&h) {
            return "traffic_roads";
        }
        if SERVICE.contains(&h) {
            return "service_roads";
        }
        if PATHS.contains(&h) {
            return "paths";
        }
    }
    if has("building:part") {
        return "building_parts";
    }
    if has("building") || get("parking") == Some("multi-storey") || get("amenity") == Some("shelter") {
        return "buildings";
    }
    if has("indoor") {
        return "indoor";
    }
    if has("piste:type") {
        return "pistes";
    }
    if has("aerialway") {
        return "aerialways";
    }
    if has("power") {
        return "power";
    }
    if has("railway") || get("landuse") == Some("railway") {
        return "rail";
    }
    if has("waterway")
        || matches!(get("natural"), Some("water" | "coastline" | "bay" | "spring"))
        || matches!(get("landuse"), Some("reservoir" | "basin" | "pond"))
    {
        return "water";
    }
    if has("boundary") && !closed || get("boundary") == Some("administrative") {
        return "boundaries";
    }
    if closed && crate::style::is_area(tags) {
        return "landuse";
    }
    "others"
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn osm_groups_follow_id() {
        assert_eq!(osm_group(&tags(&[("highway", "residential")]), false), "traffic_roads");
        assert_eq!(osm_group(&tags(&[("highway", "service")]), false), "service_roads");
        assert_eq!(osm_group(&tags(&[("highway", "footway")]), false), "paths");
        assert_eq!(osm_group(&tags(&[("building", "yes")]), true), "buildings");
        assert_eq!(osm_group(&tags(&[("landuse", "grass")]), true), "landuse");
        assert_eq!(osm_group(&tags(&[("waterway", "stream")]), false), "water");
        assert_eq!(osm_group(&tags(&[("railway", "rail")]), false), "rail");
        assert_eq!(osm_group(&tags(&[("highway", "construction"), ("construction", "primary")]), false), "past_future");
        assert_eq!(osm_group(&tags(&[("barrier", "fence")]), false), "others");
    }

    #[test]
    fn hidden_groups_are_kept_per_name() {
        let mut f = Filter::default();
        f.set("points", false);
        assert!(!f.point_shown(&tags(&[("amenity", "bench")])));
        assert_eq!(f.hidden_keys(OSM_NAME, OSM), ["points"]);
        // Groups never in use start as their defaults.
        const MINE: &[Group] = &[Group { key: "a", label: "A", parent: None, on_by_default: false }, Group { key: "b", label: "B", parent: None, on_by_default: true }];
        assert_eq!(f.hidden_keys("mine", MINE), ["a"]);
        f.set_hidden("mine", MINE, &["b".to_string(), "unknown".to_string()]);
        assert_eq!(f.hidden_keys("mine", MINE), ["b"]);
        assert_eq!(f.hidden_keys(OSM_NAME, OSM), ["points"]);
    }
}

#[cfg(test)]
mod layers_tests {
    use super::*;

    fn group(kv: &[(&str, &str)]) -> &'static str {
        osm_group(&kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), false)
    }

    #[test]
    fn a_current_road_or_path_is_not_past_or_future() {
        assert_eq!(group(&[("highway", "cycleway"), ("railway", "abandoned")]), "paths");
        assert_eq!(group(&[("highway", "residential"), ("disused:railway", "tram")]), "traffic_roads");
        assert_eq!(group(&[("highway", "track"), ("railway", "dismantled")]), "service_roads");
        assert_eq!(group(&[("highway", "construction"), ("construction", "primary")]), "past_future");
        assert_eq!(group(&[("railway", "abandoned")]), "past_future");
    }
}
