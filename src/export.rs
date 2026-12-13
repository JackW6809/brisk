//! Export the unsaved edits to a local file: osmChange XML (`.osc`) or
//! GeoJSON. Nothing is sent anywhere; both are built from the edit store and
//! written to a path the user picks, so this is safe for any server's data.
//!
//! The `.osc` is the document an upload would send: new features keep their
//! negative ids, the changeset id is 0 (there is no changeset yet), and
//! every moved vertex is in it, as an upload would send them. Ids on a server
//! with its own save request are Brisk's own, not the ones that request
//! maps them to.
//!
//! The GeoJSON is a FeatureCollection of the added and changed features
//! (as the review list counts them: a moved vertex shows as its way).
//! Each feature's properties are its tags, plus `@id` ("way/-1"), `@type`,
//! `@change` ("added" or "changed") and `@version` for a changed one.
//! Deleted features are NOT features in the collection; they are listed by
//! id in a top-level foreign member, `"deleted": ["node/123", ...]`.
//! A relation's geometry is a GeometryCollection of its loaded members.

use crate::osm::xml::write_osmchange;
use crate::osm::{ChangeKind, Entity, Kind, Store};
use crate::review::{self, ReviewKind};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The osmChange document for the unsaved edits.
pub fn osc(store: &Store) -> String {
    let (mut create, mut modify, mut delete) = (Vec::new(), Vec::new(), Vec::new());
    for c in store.diff() {
        match c.kind {
            ChangeKind::Create => create.push(c.entity),
            ChangeKind::Modify => modify.push(c.entity),
            ChangeKind::Delete => delete.push(c.entity),
        }
    }
    write_osmchange(0, &create, &modify, &delete)
}

fn coord(store: &Store, id: i64) -> Option<Value> {
    store.cur.nodes.get(&id).map(|n| json!([n.lon, n.lat]))
}

fn way_geometry(store: &Store, w: &crate::osm::Way) -> Option<Value> {
    let pts: Vec<Value> = w.nodes.iter().filter_map(|n| coord(store, *n)).collect();
    // A ring needs every node: with one missing it wouldn't close.
    if w.is_closed() && crate::style::is_area(&w.tags) && pts.len() >= 4 && pts.len() == w.nodes.len() {
        Some(json!({ "type": "Polygon", "coordinates": [pts] }))
    } else if pts.len() >= 2 {
        Some(json!({ "type": "LineString", "coordinates": pts }))
    } else {
        None
    }
}

fn geometry(store: &Store, e: &Entity) -> Value {
    match e {
        Entity::Node(n) => json!({ "type": "Point", "coordinates": [n.lon, n.lat] }),
        Entity::Way(w) => way_geometry(store, w).unwrap_or(Value::Null),
        Entity::Relation(r) => {
            let parts: Vec<Value> = r
                .members
                .iter()
                .filter_map(|m| match m.kind {
                    Kind::Node => coord(store, m.id).map(|c| json!({ "type": "Point", "coordinates": c })),
                    Kind::Way => store.cur.ways.get(&m.id).and_then(|w| way_geometry(store, w)),
                    Kind::Relation => None,
                })
                .collect();
            if parts.is_empty() {
                Value::Null
            } else {
                json!({ "type": "GeometryCollection", "geometries": parts })
            }
        }
    }
}

/// The GeoJSON FeatureCollection for the unsaved edits (see the module docs).
pub fn geojson(store: &Store) -> Value {
    let mut features = Vec::new();
    let mut deleted = Vec::new();
    for item in review::build(store) {
        let id = format!("{}/{}", item.r.kind.as_str(), item.r.id);
        let change = match item.kind {
            ReviewKind::Deleted => {
                deleted.push(Value::String(id));
                continue;
            }
            ReviewKind::Added => "added",
            ReviewKind::Changed => "changed",
        };
        let mut props = Map::new();
        for (k, v) in item.entity.tags() {
            props.insert(k.clone(), Value::String(v.clone()));
        }
        props.insert("@id".into(), Value::String(id));
        props.insert("@type".into(), Value::String(item.r.kind.as_str().into()));
        props.insert("@change".into(), Value::String(change.into()));
        if item.kind == ReviewKind::Changed {
            props.insert("@version".into(), json!(item.entity.version()));
        }
        features.push(json!({
            "type": "Feature",
            "geometry": geometry(store, &item.entity),
            "properties": props,
        }));
    }
    json!({ "type": "FeatureCollection", "features": features, "deleted": deleted })
}

/// The GeoJSON as pretty text.
pub fn geojson_text(store: &Store) -> String {
    serde_json::to_string_pretty(&geojson(store)).unwrap_or_default()
}

/// Asks for a file name with the macOS save dialog. None when cancelled
/// (or where there is no dialog). `default_name` and `prompt` are fixed
/// strings from the caller, never user data.
pub fn pick_save_path(prompt: &str, default_name: &str) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let script = format!("POSIX path of (choose file name with prompt \"{prompt}\" default name \"{default_name}\")");
    let out = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(script).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Writes `text` to `path`.
pub fn save_text(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm::{ERef, Graph, Node, Tags, Way};

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn node(id: i64, lon: f64, t: &[(&str, &str)]) -> Node {
        Node { id, version: 3, lon, lat: 0.5, tags: tags(t) }
    }

    /// A small change set: one new point, one retagged road, one deleted shop.
    fn changed() -> Store {
        let mut g = Graph::default();
        for (id, lon) in [(1, 0.0), (2, 1.0)] {
            g.put(Entity::Node(node(id, lon, &[])));
        }
        g.put(Entity::Node(node(21, 6.0, &[("shop", "bakery")])));
        g.put(Entity::Way(Way { id: 10, version: 2, nodes: vec![1, 2], tags: tags(&[("highway", "residential")]) }));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.set_tags(ERef::way(10), tags(&[("highway", "service"), ("name", "A & B <1>")]));
        s.delete(ERef::node(21));
        s.add_node(7.0, 0.5, tags(&[("amenity", "bench")]));
        s
    }

    #[test]
    fn an_area_missing_its_first_node_is_not_an_open_polygon() {
        // Closed area 1-2-3-4-5-1 with node 1 not loaded: 4 points, not a ring.
        let mut g = Graph::default();
        for (id, lon) in [(2, 1.0), (3, 2.0), (4, 3.0), (5, 4.0)] {
            g.put(Entity::Node(node(id, lon, &[])));
        }
        let w = Way { id: 10, version: 1, nodes: vec![1, 2, 3, 4, 5, 1], tags: tags(&[("building", "yes")]) };
        let mut s = Store::new();
        s.merge_loaded(g);
        let geo = way_geometry(&s, &w).unwrap();
        if geo["type"] == "Polygon" {
            let ring = geo["coordinates"][0].as_array().unwrap();
            assert_eq!(ring.first(), ring.last(), "a Polygon ring must close");
        }
    }

    #[test]
    fn osc_is_well_formed_with_negative_ids_for_new_features() {
        let osc = osc(&changed());
        let mut r = quick_xml::Reader::from_str(&osc);
        let (mut create, mut modify, mut delete, mut depth_ok) = (0, 0, 0, true);
        let mut stack: Vec<String> = Vec::new();
        loop {
            use quick_xml::events::Event;
            match r.read_event().expect("well-formed XML") {
                Event::Start(e) => {
                    let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                    match name.as_str() {
                        "create" => create += 1,
                        "modify" => modify += 1,
                        "delete" => delete += 1,
                        _ => {}
                    }
                    stack.push(name);
                }
                Event::End(e) => {
                    depth_ok &= stack.pop().as_deref() == Some(String::from_utf8_lossy(e.name().as_ref()).as_ref());
                }
                Event::Eof => break,
                _ => {}
            }
        }
        assert!(depth_ok && stack.is_empty());
        assert_eq!((create, modify, delete), (1, 1, 1));
        assert!(osc.starts_with("<osmChange version=\"0.6\""));
        assert!(osc.contains("<node id=\"-1\""), "{osc}");
        assert!(osc.contains("<way id=\"10\"") && osc.contains("version=\"2\""));
        assert!(osc.contains("A &amp; B &lt;1&gt;"), "tag values are escaped");
        assert!(osc.contains("<node id=\"21\""));
    }

    #[test]
    fn geojson_has_added_and_changed_and_lists_deleted() {
        let v = geojson(&changed());
        assert_eq!(v["type"], "FeatureCollection");
        let features = v["features"].as_array().unwrap();
        assert_eq!(features.len(), 2, "added and changed only");
        for f in features {
            assert_eq!(f["type"], "Feature");
            assert!(f["properties"].is_object());
        }
        let new = features.iter().find(|f| f["properties"]["@change"] == "added").unwrap();
        assert_eq!(new["geometry"]["type"], "Point");
        assert_eq!(new["geometry"]["coordinates"], json!([7.0, 0.5]));
        assert_eq!(new["properties"]["amenity"], "bench");
        assert_eq!(new["properties"]["@id"], "node/-1");
        let road = features.iter().find(|f| f["properties"]["@change"] == "changed").unwrap();
        assert_eq!(road["geometry"]["type"], "LineString");
        assert_eq!(road["geometry"]["coordinates"].as_array().unwrap().len(), 2);
        assert_eq!(road["properties"]["highway"], "service");
        assert_eq!(road["properties"]["@id"], "way/10");
        assert_eq!(road["properties"]["@version"], 2);
        assert_eq!(v["deleted"], json!(["node/21"]));
        // It survives a round trip through text.
        let text = geojson_text(&changed());
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn no_edits_export_empty_documents() {
        let s = Store::new();
        assert!(!osc(&s).contains("<create>"));
        let v = geojson(&s);
        assert!(v["features"].as_array().unwrap().is_empty());
        assert!(v["deleted"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_closed_area_is_a_polygon() {
        let mut g = Graph::default();
        for (id, lon, lat) in [(1, 0.0, 0.0), (2, 1.0, 0.0), (3, 1.0, 1.0)] {
            g.put(Entity::Node(Node { id, version: 1, lon, lat, tags: Tags::new() }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        let w = Way { id: -5, version: 0, nodes: vec![1, 2, 3, 1], tags: tags(&[("building", "yes")]) };
        s.commit("Draw", vec![(ERef::way(-5), Some(Entity::Way(w)))]);
        let v = geojson(&s);
        let f = &v["features"][0];
        assert_eq!(f["geometry"]["type"], "Polygon");
        assert_eq!(f["geometry"]["coordinates"][0].as_array().unwrap().len(), 4);
    }
}
