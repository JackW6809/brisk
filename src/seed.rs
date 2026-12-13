//! Copies a real area into a local test server, so editing and uploading can
//! be tried on realistic data without touching live OpenStreetMap.
//!
//! Reading from the source is GET-only. Every entity is re-created on the
//! target with new ids; relations are copied when all their members were.

use crate::geo::{lonlat_to_tile, tile_lonlat_bbox};
use crate::osm::api::Api;
use crate::osm::{Entity, Graph, Kind, Tags};
use anyhow::{bail, Result};
use std::collections::HashMap;

const CHUNK: usize = 8000;

pub fn fetch_area(src: &Api, bbox: (f64, f64, f64, f64), log: &mut dyn FnMut(String)) -> Result<Graph> {
    // Fetch in zoom-15 tiles so no single request is too big.
    let (x0, y1) = lonlat_to_tile(bbox.0, bbox.1, 15);
    let (x1, y0) = lonlat_to_tile(bbox.2, bbox.3, 15);
    let total = (x1 - x0 + 1) * (y1 - y0 + 1);
    if total > 64 {
        bail!("area too large ({total} z15 tiles; limit 64)");
    }
    let mut g = Graph::default();
    let mut i = 0;
    for x in x0..=x1 {
        for y in y0..=y1 {
            i += 1;
            let part = src.map(tile_lonlat_bbox(15, x, y))?;
            log(format!("fetched tile {i}/{total}: {} entities", part.len()));
            g.absorb(part);
        }
    }
    Ok(g)
}

pub fn seed(src: &Api, dst: &Api, bbox: (f64, f64, f64, f64), log: &mut dyn FnMut(String)) -> Result<()> {
    if dst.server.live {
        bail!("refusing to seed into a live server ({})", dst.server.name);
    }
    log(format!("target user: {}", dst.whoami()?));
    let g = fetch_area(src, bbox, log)?;
    log(format!(
        "source: {} nodes, {} ways, {} relations",
        g.nodes.len(),
        g.ways.len(),
        g.relations.len()
    ));

    let mut tags = Tags::new();
    tags.insert("comment".into(), format!("Seed test data for bbox {:?}", bbox));
    tags.insert("created_by".into(), crate::osm::api::USER_AGENT.into());
    tags.insert("source".into(), "copy of OpenStreetMap data for local testing".into());

    // Nodes.
    let mut node_map: HashMap<i64, i64> = HashMap::new();
    let mut nodes: Vec<_> = g.nodes.values().cloned().collect();
    nodes.sort_by_key(|n| n.id);
    for chunk in nodes.chunks(CHUNK) {
        let create: Vec<Entity> = chunk
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut n = n.clone();
                n.id = -(i as i64) - 1;
                Entity::Node(n)
            })
            .collect();
        let (cs, rows) = dst.upload_changes(&tags, &create, &[], &[])?;
        let by_old: HashMap<i64, i64> = rows.iter().filter_map(|r| Some((r.old_id, r.new_id?))).collect();
        for (i, orig) in chunk.iter().enumerate() {
            if let Some(&new) = by_old.get(&(-(i as i64) - 1)) {
                node_map.insert(orig.id, new);
            }
        }
        log(format!("changeset {cs}: {} nodes", rows.len()));
    }

    // Ways.
    let mut way_map: HashMap<i64, i64> = HashMap::new();
    let mut ways: Vec<_> = g.ways.values().cloned().collect();
    ways.sort_by_key(|w| w.id);
    for chunk in ways.chunks(CHUNK / 4) {
        let mut create = Vec::new();
        let mut origs = Vec::new();
        for w in chunk {
            let Some(nodes) = w.nodes.iter().map(|n| node_map.get(n).copied()).collect::<Option<Vec<_>>>() else {
                continue;
            };
            let mut w2 = w.clone();
            w2.id = -(create.len() as i64) - 1;
            w2.nodes = nodes;
            create.push(Entity::Way(w2));
            origs.push(w.id);
        }
        if create.is_empty() {
            continue;
        }
        let (cs, rows) = dst.upload_changes(&tags, &create, &[], &[])?;
        // diffResult rows come back in document order (ascending by our
        // ordering = descending negative id), so map by old_id instead.
        let by_old: HashMap<i64, i64> = rows.iter().filter_map(|r| Some((r.old_id, r.new_id?))).collect();
        for (i, orig) in origs.iter().enumerate() {
            if let Some(&new) = by_old.get(&(-(i as i64) - 1)) {
                way_map.insert(*orig, new);
            }
        }
        log(format!("changeset {cs}: {} ways", rows.len()));
    }

    // Relations whose members are all copied nodes/ways.
    let mut create = Vec::new();
    for r in g.relations.values() {
        let mut r2 = r.clone();
        let ok = r2.members.iter_mut().all(|m| {
            let mapped = match m.kind {
                Kind::Node => node_map.get(&m.id),
                Kind::Way => way_map.get(&m.id),
                Kind::Relation => None,
            };
            match mapped {
                Some(&id) => {
                    m.id = id;
                    true
                }
                None => false,
            }
        });
        if ok && !r2.members.is_empty() {
            r2.id = -(create.len() as i64) - 1;
            create.push(Entity::Relation(r2));
        }
    }
    if !create.is_empty() {
        let (cs, rows) = dst.upload_changes(&tags, &create, &[], &[])?;
        log(format!("changeset {cs}: {} relations", rows.len()));
    }
    log("seed complete".into());
    Ok(())
}
