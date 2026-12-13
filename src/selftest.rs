//! `brisk selftest`: the editor's own edit operations, uploaded to a local
//! test server and read back. It refuses to run against a live server.
//!
//! Edits made: move a vertex, change a way's tags, insert a vertex into a
//! way, draw a new tagged way that joins an existing node, delete a vertex.
//! Then a conflict round: another upload changes two ways on the server
//! while local edits are pending; the merge must take the server's
//! non-clashing change, flag the clashing one, and upload cleanly. A new
//! relation is created in the same upload.

use crate::geo::{lonlat_to_tile, tile_lonlat_bbox};
use crate::osm::api::{load_servers, Api};
use crate::osm::{ChangeKind, ERef, Entity, Id, Store, Tags};
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

pub fn run(args: &[String]) -> Result<()> {
    let (lon, lat) = match arg_value(args, "--at") {
        Some(s) => {
            let v: Vec<f64> = s.split(',').map(|x| x.trim().parse()).collect::<Result<_, _>>()?;
            (v[0], v[1])
        }
        None => bail!("selftest needs --at lon,lat: a place the test server has map data for"),
    };
    // A server of another kind isn't "live" OSM but is never a test target.
    let server = load_servers()
        .into_iter()
        .find(|s| !s.live && s.is_osm())
        .ok_or_else(|| anyhow!("no non-live OSM server configured"))?;
    if server.live || !server.is_osm() {
        bail!("selftest only runs against a test server");
    }
    let api = Api::new(server);
    println!("server: {} ({})", api.server.name, api.whoami()?);

    let (x, y) = lonlat_to_tile(lon, lat, 16);
    let bbox = tile_lonlat_bbox(16, x, y);
    let mut store = Store::new();
    store.merge_loaded(api.map(bbox)?);
    println!("loaded {} nodes, {} ways", store.cur.nodes.len(), store.cur.ways.len());

    // Candidate ways: tagged highways with ≥4 nodes, all nodes loaded,
    // whose inner vertices are untagged and used by this way only.
    let mut ways: Vec<_> = store
        .cur
        .ways
        .values()
        .filter(|w| w.tags.contains_key("highway") && w.nodes.len() >= 4 && !w.is_closed())
        .filter(|w| w.nodes.iter().all(|n| store.cur.nodes.contains_key(n)))
        .map(|w| w.id)
        .collect();
    ways.sort();
    let simple_inner = |s: &Store, wid: Id| -> Vec<Id> {
        let w = &s.cur.ways[&wid];
        w.nodes[1..w.nodes.len() - 1]
            .iter()
            .copied()
            .filter(|n| s.parent_ways(*n).len() == 1 && s.cur.nodes[n].tags.is_empty())
            .collect()
    };
    let ways: Vec<Id> = ways.into_iter().filter(|w| simple_inner(&store, *w).len() >= 2).collect();
    if ways.len() < 3 {
        bail!("not enough suitable ways in this tile (found {})", ways.len());
    }
    let (wa, wb, wc) = (ways[0], ways[1], ways[2]);

    // 1. Move a vertex of way A by ~3 m north-east.
    let moved = simple_inner(&store, wa)[0];
    let n = store.cur.nodes[&moved].clone();
    let (new_lon, new_lat) = (n.lon + 0.00003, n.lat + 0.00002);
    store.move_node(moved, new_lon, new_lat);

    // 2. Tag change on way B.
    let mut tags = store.cur.ways[&wb].tags.clone();
    tags.insert("note".into(), "brisk selftest".into());
    store.set_tags(ERef::way(wb), tags.clone());

    // 3. Insert a vertex into way B's first segment.
    let wbn = store.cur.ways[&wb].nodes.clone();
    let (a, b) = (&store.cur.nodes[&wbn[0]], &store.cur.nodes[&wbn[1]]);
    let mid = ((a.lon + b.lon) / 2.0, (a.lat + b.lat) / 2.0);
    let inserted = store.insert_node(wb, 0, mid.0, mid.1).unwrap();

    // 4. A new way from a new node to an existing end node of way C.
    let end = *store.cur.ways[&wc].nodes.last().unwrap();
    let e = store.cur.nodes[&end].clone();
    let start = store.add_node(e.lon + 0.0002, e.lat + 0.0001, Tags::new());
    let new_way = store.start_way(start, end);
    let mut t = Tags::new();
    t.insert("highway".into(), "service".into());
    t.insert("note".into(), "brisk selftest".into());
    store.set_tags(ERef::way(new_way), t.clone());

    // 5. Delete a vertex of way C.
    let deleted = *simple_inner(&store, wc).last().unwrap();
    store.delete(ERef::node(deleted));

    // Undo then redo the last step, to exercise history.
    store.undo();
    assert!(store.cur.nodes.contains_key(&deleted));
    store.redo();

    let diff = store.diff();
    let count = |k| diff.iter().filter(|c| c.kind == k).count();
    println!(
        "diff: {} create, {} modify, {} delete",
        count(ChangeKind::Create),
        count(ChangeKind::Modify),
        count(ChangeKind::Delete)
    );
    let (mut c, mut m, mut d) = (Vec::new(), Vec::new(), Vec::new());
    for ch in diff {
        match ch.kind {
            ChangeKind::Create => c.push(ch.entity),
            ChangeKind::Modify => m.push(ch.entity),
            ChangeKind::Delete => d.push(ch.entity),
        }
    }
    let mut cs_tags = Tags::new();
    cs_tags.insert("comment".into(), "brisk selftest".into());
    cs_tags.insert("created_by".into(), crate::osm::api::USER_AGENT.into());
    let (cs, rows) = api.upload_changes(&cs_tags, &c, &m, &d)?;
    println!("uploaded changeset {cs}: {} rows", rows.len());
    let new_ids: HashMap<(crate::osm::Kind, Id), Id> =
        rows.iter().filter_map(|r| Some(((r.kind, r.old_id), r.new_id?))).collect();

    // Read back from the server.
    let back = api.map(bbox)?;
    let mut fails = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} {what}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            fails += 1;
        }
    };
    let bn = back.nodes.get(&moved);
    check(
        bn.is_some_and(|n| (n.lon - new_lon).abs() < 2e-7 && (n.lat - new_lat).abs() < 2e-7),
        &format!("node {moved} moved"),
    );
    check(back.ways.get(&wb).is_some_and(|w| w.tags == tags), &format!("way {wb} tags changed"));
    let ins = new_ids.get(&(crate::osm::Kind::Node, inserted)).copied();
    check(
        ins.is_some_and(|id| back.ways.get(&wb).is_some_and(|w| w.nodes.get(1) == Some(&id))),
        &format!("vertex inserted into way {wb} (new id {ins:?})"),
    );
    let nw = new_ids.get(&(crate::osm::Kind::Way, new_way)).copied();
    check(
        nw.and_then(|id| api.element(crate::osm::Kind::Way, id).ok().and_then(|g| g.ways.get(&id).cloned()))
            .is_some_and(|w| w.tags == t && w.nodes.len() == 2 && w.nodes[1] == end),
        &format!("new way {nw:?} joins node {end}"),
    );
    check(
        !back.nodes.contains_key(&deleted) && back.ways.get(&wc).is_some_and(|w| !w.nodes.contains(&deleted)),
        &format!("node {deleted} deleted and removed from way {wc}"),
    );
    // Versions went up on modified entities.
    let v_ok = m.iter().all(|e| match e {
        Entity::Node(n) => back.nodes.get(&n.id).is_some_and(|b| b.version == n.version + 1),
        Entity::Way(w) => back.ways.get(&w.id).is_some_and(|b| b.version == w.version + 1),
        Entity::Relation(_) => true,
    });
    check(v_ok, "versions incremented on modified entities");
    if fails > 0 {
        bail!("{fails} check(s) failed");
    }

    // Second changeset: split a road and circularize a roundabout.
    let mut store = Store::new();
    store.merge_loaded(api.map(bbox)?);
    let split_way = ways.iter().copied().find(|w| *w != wb && *w != wc && store.cur.ways.contains_key(w));
    let split_node = split_way.and_then(|w| simple_inner(&store, w).first().copied());
    let new_part = split_node.map(|n| store.split_at(n)).unwrap_or_default();
    let mut rb: Vec<Id> = store
        .cur
        .ways
        .values()
        .filter(|w| w.is_closed() && w.tags.get("junction").map(|v| v == "roundabout").unwrap_or(false))
        .filter(|w| w.nodes.iter().all(|n| store.cur.nodes.contains_key(n)))
        .map(|w| w.id)
        .collect();
    rb.sort();
    let rb = rb.first().copied();
    if let Some(r) = rb {
        store.circularize(r, 20.0).map_err(|e| anyhow!(e))?;
    }
    let diff = store.diff();
    let (mut c, mut m, mut d) = (Vec::new(), Vec::new(), Vec::new());
    for ch in diff {
        match ch.kind {
            ChangeKind::Create => c.push(ch.entity),
            ChangeKind::Modify => m.push(ch.entity),
            ChangeKind::Delete => d.push(ch.entity),
        }
    }
    let (cs2, rows2) = api.upload_changes(&cs_tags, &c, &m, &d)?;
    println!("uploaded changeset {cs2}: {} rows", rows2.len());
    let back = api.map(bbox)?;
    let mut fails = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} {what}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            fails += 1;
        }
    };
    if let (Some(w), Some(n), false) = (split_way, split_node, new_part.is_empty()) {
        // Read the ways directly: a part may lie outside the test tile.
        let way_now = |id: Id| api.element(crate::osm::Kind::Way, id).ok().and_then(|g| g.ways.get(&id).cloned());
        // The original way keeps the longer part (as iD does), so it may
        // end or start at the node; the new part takes the other side. The
        // node may join more than one way, so any new part may be this way's.
        let ends = |id: Id| way_now(id).map(|x| (x.nodes.first().copied(), x.nodes.last().copied()));
        let kept = ends(w);
        let new_ok = |want_first: bool| {
            new_part.iter().any(|part| {
                rows2
                    .iter()
                    .find(|r| r.kind == crate::osm::Kind::Way && r.old_id == *part)
                    .and_then(|r| r.new_id)
                    .and_then(ends)
                    .is_some_and(|(f, l)| if want_first { f == Some(n) } else { l == Some(n) })
            })
        };
        let ok = match kept {
            Some((_, l)) if l == Some(n) => new_ok(true),
            Some((f, _)) if f == Some(n) => new_ok(false),
            _ => false,
        };
        check(ok, &format!("way {w} split at node {n}"));
    } else {
        println!("SKIP split (no suitable way)");
    }
    if let Some(r) = rb {
        let ok = back.ways.get(&r).is_some_and(|w| {
            let pts: Vec<[f64; 2]> = w.nodes[..w.nodes.len() - 1]
                .iter()
                .filter_map(|n| back.nodes.get(n))
                .map(|n| crate::geo::project(n.lon, n.lat))
                .collect();
            let c = fit_circle(&pts);
            let rs: Vec<f64> = pts.iter().map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt()).collect();
            let spread = rs.iter().cloned().fold(0.0, f64::max) - rs.iter().cloned().fold(f64::MAX, f64::min);
            println!("  roundabout {r}: {} nodes, radius spread {:.3} m (Mercator)", pts.len(), spread);
            w.is_closed() && pts.len() >= 18 && spread < 0.05
        });
        check(ok, &format!("roundabout way {r} circularized"));
    } else {
        println!("SKIP circularize (no roundabout in this tile)");
    }
    // ---- Conflict round.
    let mut store3 = Store::new();
    store3.merge_loaded(api.map(bbox)?);
    let mut hw: Vec<Id> = store3.cur.ways.values().filter(|w| w.tags.contains_key("highway")).map(|w| w.id).collect();
    hw.sort();
    let (wa, wb) = (hw[hw.len() / 3], hw[2 * hw.len() / 3]);
    let stamp = format!("{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs());
    let set = |s: &mut Store, w: Id, k: &str, v: &str| {
        let mut t = s.cur.ways[&w].tags.clone();
        t.insert(k.into(), v.into());
        s.set_tags(ERef::way(w), t);
    };
    // Local edits (not uploaded yet).
    set(&mut store3, wa, "brisk:local", &stamp);
    set(&mut store3, wb, "brisk:clash", &format!("mine-{stamp}"));
    // "Someone else" changes both ways on the server.
    let mut other = Vec::new();
    for (w, k, v) in [(wa, "brisk:server", stamp.clone()), (wb, "brisk:clash", format!("theirs-{stamp}"))] {
        let mut way = store3.base.ways[&w].clone();
        way.tags.insert(k.into(), v);
        other.push(Entity::Way(way));
    }
    api.upload_changes(&cs_tags, &[], &other, &[])?;
    // A new relation in the same upload as the merged edits.
    let rel_id = store3.new_id();
    let mut rtags = Tags::new();
    rtags.insert("type".into(), "route".into());
    rtags.insert("route".into(), "bus".into());
    rtags.insert("name".into(), format!("brisk test {stamp}"));
    store3.commit(
        "New relation",
        vec![(
            ERef::relation(rel_id),
            Some(Entity::Relation(crate::osm::Relation {
                id: rel_id,
                version: 0,
                members: vec![crate::osm::Member { kind: crate::osm::Kind::Way, id: wa, role: String::new() }],
                tags: rtags,
            })),
        )],
    );
    // The app's pre-upload check and merge.
    let (remote, nodes) = api.latest(&[ERef::way(wa), ERef::way(wb)])?;
    store3.merge_loaded(nodes);
    let mut clean = 0;
    let mut clashed = Vec::new();
    for (r, theirs) in remote {
        let base = store3.base.get(r).unwrap();
        let mine = store3.cur.get(r);
        match crate::osm::merge::merge(&base, mine.as_ref(), theirs.as_ref()) {
            crate::osm::merge::Merge::Clean(local) => {
                store3.rebase(r, theirs, local, "Merge server changes");
                clean += 1;
            }
            crate::osm::merge::Merge::Conflict(why) => {
                println!("  conflict on {r}: {}", why.join("; "));
                let keep = crate::osm::merge::keep_mine(mine.as_ref(), theirs.as_ref());
                store3.rebase(r, theirs, keep, "Keep my version");
                clashed.push(r);
            }
        }
    }
    check(clean == 1 && clashed == vec![ERef::way(wb)], "merge takes the server's own change and flags the clash");
    let diff = store3.diff();
    let (mut c, mut m, mut d) = (Vec::new(), Vec::new(), Vec::new());
    for ch in diff {
        match ch.kind {
            ChangeKind::Create => c.push(ch.entity),
            ChangeKind::Modify => m.push(ch.entity),
            ChangeKind::Delete => d.push(ch.entity),
        }
    }
    let up = api.upload_changes(&cs_tags, &c, &m, &d);
    check(up.is_ok(), &format!("upload after merge has no version conflict ({:?})", up.as_ref().err()));
    if let Ok((cs3, rows3)) = up {
        println!("uploaded changeset {cs3}: {} rows", rows3.len());
        let a = api.element(crate::osm::Kind::Way, wa)?;
        let b = api.element(crate::osm::Kind::Way, wb)?;
        let at = &a.ways[&wa].tags;
        check(
            at.get("brisk:local") == Some(&stamp) && at.get("brisk:server") == Some(&stamp),
            "both sides' tags kept on the merged way",
        );
        check(b.ways[&wb].tags.get("brisk:clash") == Some(&format!("mine-{stamp}")), "\"keep mine\" wins the clash");
        let new_rel = rows3.iter().find(|r| r.kind == crate::osm::Kind::Relation && r.old_id == rel_id).and_then(|r| r.new_id);
        let rel_ok = new_rel
            .and_then(|id| api.element(crate::osm::Kind::Relation, id).ok().map(|g| (id, g)))
            .is_some_and(|(id, g)| g.relations.get(&id).is_some_and(|r| r.members.iter().any(|m| m.id == wa)));
        check(rel_ok, "new relation uploaded with its member");
    }

    // ---- Turn restriction round: add (splitting a through road), upload,
    // then no → only → removed, each uploaded and read back.
    let upload_all = |store: &Store| -> Result<(i64, Vec<crate::osm::xml::DiffRow>)> {
        let (mut c, mut m, mut d) = (Vec::new(), Vec::new(), Vec::new());
        for ch in store.diff() {
            match ch.kind {
                ChangeKind::Create => c.push(ch.entity),
                ChangeKind::Modify => m.push(ch.entity),
                ChangeKind::Delete => d.push(ch.entity),
            }
        }
        api.upload_changes(&cs_tags, &c, &m, &d)
    };
    let mut store4 = Store::new();
    store4.merge_loaded(api.map(bbox)?);
    let mut junctions: Vec<Id> = store4.cur.nodes.keys().copied().collect();
    junctions.sort();
    let pick = junctions.iter().find_map(|&n| {
        if !crate::turns::rules(&store4, n).is_empty() {
            return None;
        }
        let legs = crate::turns::legs(&store4, n, 30.0);
        let ok = |l: &crate::turns::Leg| !l.closed_through;
        let from = legs.iter().find(|l| l.can_enter && !l.through && ok(l))?;
        let to = legs.iter().find(|l| l.can_exit && l.through && ok(l) && l.way != from.way)?;
        Some((n, from.clone(), to.clone()))
    });
    match pick {
        None => println!("SKIP turn restrictions (no suitable junction)"),
        Some((via, from, to)) => {
            println!("  junction {via}: from way {} to way {} (runs through, so it is split)", from.way, to.way);
            let msg = crate::turns::cycle(&mut store4, via, &from, &to).map_err(|e| anyhow!(e))?;
            println!("  {msg}");
            check(store4.undo.len() == 1, "split and new restriction are one undo step");
            let local_rel = crate::turns::rules(&store4, via)[0].clone();
            let (cs4, rows4) = upload_all(&store4)?;
            println!("uploaded changeset {cs4}: {} rows", rows4.len());
            let new_id = |kind: crate::osm::Kind, old: Id| {
                if old > 0 {
                    Some(old)
                } else {
                    rows4.iter().find(|r| r.kind == kind && r.old_id == old).and_then(|r| r.new_id)
                }
            };
            let rel_id = new_id(crate::osm::Kind::Relation, local_rel.id).unwrap_or(0);
            let to_id = new_id(crate::osm::Kind::Way, local_rel.to).unwrap_or(0);
            let rel = api.element(crate::osm::Kind::Relation, rel_id).ok().and_then(|g| g.relations.get(&rel_id).cloned());
            let roles: Vec<String> = rel.iter().flat_map(|r| r.members.iter().map(|m| m.role.clone())).collect();
            check(
                rel.as_ref().is_some_and(|r| r.tags.get("restriction").is_some_and(|k| k.starts_with("no_")))
                    && roles == ["from", "via", "to"],
                &format!("restriction {rel_id} on the server as from/via/to"),
            );
            let to_way = api.element(crate::osm::Kind::Way, to_id).ok().and_then(|g| g.ways.get(&to_id).cloned());
            check(
                to_way.is_some_and(|w| w.nodes.first() == Some(&via) || w.nodes.last() == Some(&via)),
                "its \"to\" way starts or ends at the junction",
            );
            // Next two clicks, each uploaded.
            for (want, label) in [("only_", "changed to an only-turn"), ("", "removed")] {
                let mut st = Store::new();
                st.merge_loaded(api.map(bbox)?);
                let legs = crate::turns::legs(&st, via, 30.0);
                let f = legs.iter().find(|l| l.neighbour == from.neighbour).cloned();
                let t = legs.iter().find(|l| l.neighbour == to.neighbour).cloned();
                let (Some(f), Some(t)) = (f, t) else {
                    check(false, &format!("restriction {label} (legs not found)"));
                    break;
                };
                println!("  {}", crate::turns::cycle(&mut st, via, &f, &t).map_err(|e| anyhow!(e))?);
                upload_all(&st)?;
                let now = api.element(crate::osm::Kind::Relation, rel_id).ok().and_then(|g| g.relations.get(&rel_id).cloned());
                let ok = if want.is_empty() {
                    now.is_none()
                } else {
                    now.is_some_and(|r| r.tags.get("restriction").is_some_and(|k| k.starts_with(want)))
                };
                check(ok, &format!("restriction {label} on the server"));
            }
        }
    }

    // ---- Via-way turn restriction round: a turn through a short link,
    // added (splitting the "to" road if it runs on), uploaded and read
    // back, then cycled to only and removed.
    let mut st5 = Store::new();
    st5.merge_loaded(api.map(bbox)?);
    let mut nodes: Vec<Id> = st5.cur.nodes.keys().copied().collect();
    nodes.sort();
    let pick = nodes.iter().find_map(|&n| {
        if !crate::turns::way_rules(&st5, n).is_empty() {
            return None;
        }
        let legs = crate::turns::legs(&st5, n, 30.0);
        let far = crate::turns::far_legs(&st5, n, 1, 25.0, &[]);
        legs.iter().filter(|l| l.can_enter && !l.closed_through).find_map(|f| {
            let fl = far.iter().filter(|fl| !fl.via.contains(&f.way) && !fl.leg.closed_through && fl.leg.way != f.way).max_by_key(|fl| fl.leg.through)?;
            (crate::turns::via_turn(&st5, n, f, fl) == crate::turns::Turn::Allowed).then(|| (n, f.clone(), fl.clone()))
        })
    });
    match pick {
        None => println!("SKIP via-way turn restrictions (no suitable junction)"),
        Some((node, from, far)) => {
            println!("  junction {node}: from way {} via {:?} to way {} at {}", from.way, far.via, far.leg.way, far.junction);
            println!("  {}", crate::turns::cycle_via(&mut st5, node, &from, &far).map_err(|e| anyhow!(e))?);
            check(st5.undo.len() == 1, "via-way restriction (and any split) is one undo step");
            let local = crate::turns::way_rules(&st5, node)[0].clone();
            let (cs5, rows5) = upload_all(&st5)?;
            println!("uploaded changeset {cs5}: {} rows", rows5.len());
            let new_id = |kind: crate::osm::Kind, old: Id| {
                if old > 0 {
                    Some(old)
                } else {
                    rows5.iter().find(|r| r.kind == kind && r.old_id == old).and_then(|r| r.new_id)
                }
            };
            let rel_id = new_id(crate::osm::Kind::Relation, local.id).unwrap_or(0);
            let to_id = new_id(crate::osm::Kind::Way, local.to).unwrap_or(0);
            let rel = api.element(crate::osm::Kind::Relation, rel_id).ok().and_then(|g| g.relations.get(&rel_id).cloned());
            let shape: Vec<(String, crate::osm::Kind)> = rel.iter().flat_map(|r| r.members.iter().map(|m| (m.role.clone(), m.kind))).collect();
            let want: Vec<(String, crate::osm::Kind)> = std::iter::once(("from".to_string(), crate::osm::Kind::Way))
                .chain(far.via.iter().map(|_| ("via".to_string(), crate::osm::Kind::Way)))
                .chain(std::iter::once(("to".to_string(), crate::osm::Kind::Way)))
                .collect();
            check(shape == want, &format!("restriction {rel_id} on the server as from/via way/to"));
            let to_way = api.element(crate::osm::Kind::Way, to_id).ok().and_then(|g| g.ways.get(&to_id).cloned());
            check(
                to_way.is_some_and(|w| w.nodes.first() == Some(&far.junction) || w.nodes.last() == Some(&far.junction)),
                "its \"to\" way starts or ends at the far junction",
            );
            for (want, label) in [("only_", "changed to an only-turn"), ("", "removed")] {
                let mut st = Store::new();
                st.merge_loaded(api.map(bbox)?);
                let f = crate::turns::legs(&st, node, 30.0).into_iter().find(|l| l.neighbour == from.neighbour);
                let fl = crate::turns::far_legs(&st, node, 1, 25.0, &crate::turns::way_rules(&st, node))
                    .into_iter()
                    .find(|x| x.junction == far.junction && x.leg.neighbour == far.leg.neighbour);
                let (Some(f), Some(fl)) = (f, fl) else {
                    check(false, &format!("via-way restriction {label} (legs not found)"));
                    break;
                };
                println!("  {}", crate::turns::cycle_via(&mut st, node, &f, &fl).map_err(|e| anyhow!(e))?);
                upload_all(&st)?;
                let now = api.element(crate::osm::Kind::Relation, rel_id).ok().and_then(|g| g.relations.get(&rel_id).cloned());
                let ok = if want.is_empty() {
                    now.is_none()
                } else {
                    now.is_some_and(|r| r.tags.get("restriction").is_some_and(|k| k.starts_with(want)))
                };
                check(ok, &format!("via-way restriction {label} on the server"));
            }
        }
    }

    // ---- Relations, tag removal and deletes round.
    // A new tagged node (names in several scripts) and a new relation that
    // lists it with two existing ways, in a set order, plus a tag removed
    // from a way, all in one upload; then the relation and node deleted.
    let mut st = Store::new();
    st.merge_loaded(api.map(bbox)?);
    let mut hw: Vec<Id> = st.cur.ways.values().filter(|w| w.tags.contains_key("highway")).map(|w| w.id).collect();
    hw.sort();
    let (w1, w2) = (hw[hw.len() / 4], hw[3 * hw.len() / 4]);
    let names = [
        ("name", "Caffi'r Ŵyn"),
        ("name:ar", "مقهى الخراف"),
        ("name:he", "בית קפה"),
        ("name:zh", "咖啡馆"),
        ("name:el", "Καφενείο"),
        ("note", "a & b < c > d \"quoted\" 'single'"),
    ];
    let mut ntags: Tags = names.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    ntags.insert("amenity".into(), "cafe".into());
    // Remove one tag from w1 (put one there first if it has nothing spare,
    // in its own upload, before the new node exists, so that setup upload
    // doesn't create a node the cleanup never deletes).
    let w1_tags = st.cur.ways[&w1].tags.clone();
    let removed_key = w1_tags.keys().find(|k| k.starts_with("brisk:") || *k == "note").cloned();
    let removed_key = match removed_key {
        Some(k) => k,
        None => {
            let mut t = w1_tags.clone();
            t.insert("brisk:remove".into(), stamp.clone());
            st.set_tags(ERef::way(w1), t);
            upload_all(&st)?;
            st = Store::new();
            st.merge_loaded(api.map(bbox)?);
            "brisk:remove".to_string()
        }
    };
    let poi = st.add_node(lon + 0.0001, lat + 0.0001, ntags.clone());
    let mut t = st.cur.ways[&w1].tags.clone();
    t.remove(&removed_key);
    st.set_tags(ERef::way(w1), t);
    let rel = st.new_id();
    let order = vec![
        crate::osm::Member { kind: crate::osm::Kind::Way, id: w2, role: "forward".into() },
        crate::osm::Member { kind: crate::osm::Kind::Node, id: poi, role: "stop".into() },
        crate::osm::Member { kind: crate::osm::Kind::Way, id: w1, role: "".into() },
        crate::osm::Member { kind: crate::osm::Kind::Way, id: w2, role: "backward".into() },
    ];
    let mut rt = Tags::new();
    rt.insert("type".into(), "route".into());
    rt.insert("route".into(), "bus".into());
    rt.insert("name".into(), format!("brisk order test {stamp}"));
    st.commit(
        "New relation",
        vec![(ERef::relation(rel), Some(Entity::Relation(crate::osm::Relation { id: rel, version: 0, members: order.clone(), tags: rt })))],
    );
    let (cs5, rows5) = upload_all(&st)?;
    println!("uploaded changeset {cs5}: {} rows", rows5.len());
    let id_of = |kind, old: Id| rows5.iter().find(|r| r.kind == kind && r.old_id == old).and_then(|r| r.new_id);
    let poi_id = id_of(crate::osm::Kind::Node, poi);
    let rel_id = id_of(crate::osm::Kind::Relation, rel);
    let poi_back = poi_id.and_then(|id| api.element(crate::osm::Kind::Node, id).ok()?.nodes.get(&id).cloned());
    check(poi_back.as_ref().is_some_and(|n| n.tags == ntags), "non-Latin names and XML characters round-trip");
    let rel_back = rel_id.and_then(|id| api.element(crate::osm::Kind::Relation, id).ok()?.relations.get(&id).cloned());
    let want: Vec<(crate::osm::Kind, Option<Id>, String)> = order
        .iter()
        .map(|m| (m.kind, if m.id < 0 { poi_id } else { Some(m.id) }, m.role.clone()))
        .collect();
    let got: Vec<(crate::osm::Kind, Option<Id>, String)> =
        rel_back.iter().flat_map(|r| r.members.iter().map(|m| (m.kind, Some(m.id), m.role.clone()))).collect();
    check(got == want, "new relation keeps member order and roles, with the new node's id");
    let w1_back = api.element(crate::osm::Kind::Way, w1)?;
    check(!w1_back.ways[&w1].tags.contains_key(&removed_key), &format!("tag {removed_key} removed from way {w1}"));

    // Delete the relation and then the node it listed, in one upload.
    if let (Some(rid), Some(pid)) = (rel_id, poi_id) {
        let mut st = Store::new();
        st.merge_loaded(api.map(bbox)?);
        st.merge_loaded(api.element(crate::osm::Kind::Relation, rid)?);
        // The cafe can lie just outside the box (near its north or east
        // edge), so fetch it on its own; an unloaded node can't be deleted.
        st.merge_loaded(api.element(crate::osm::Kind::Node, pid)?);
        st.delete(ERef::relation(rid));
        st.delete(ERef::node(pid));
        let (cs6, rows6) = upload_all(&st)?;
        println!("uploaded changeset {cs6}: {} rows", rows6.len());
        let gone = |kind, id| api.element(kind, id).is_err();
        check(
            gone(crate::osm::Kind::Relation, rid) && gone(crate::osm::Kind::Node, pid),
            "relation and its node member deleted",
        );
    }

    // A delete the server must skip: a lone node is deleted here while
    // someone else adds it to a new way. Its version doesn't change, so
    // the pre-upload check can't see it; the if-unused delete is skipped
    // and Brisk must notice.
    let mut st = Store::new();
    st.merge_loaded(api.map(bbox)?);
    let lone = st.add_node(lon - 0.0001, lat - 0.0001, Tags::new());
    let (_, rows7) = upload_all(&st)?;
    let lone_id = rows7.iter().find(|r| r.old_id == lone).and_then(|r| r.new_id).ok_or_else(|| anyhow!("lone node not created"))?;
    let mut st = Store::new();
    st.merge_loaded(api.map(bbox)?);
    st.merge_loaded(api.element(crate::osm::Kind::Node, lone_id)?);
    st.delete(ERef::node(lone_id));
    let other_end = crate::osm::Node { id: -1, version: 0, lon: lon - 0.0002, lat: lat - 0.0001, tags: Tags::new() };
    let mut ot = Tags::new();
    ot.insert("highway".into(), "service".into());
    ot.insert("note".into(), "brisk selftest".into());
    let other_way = crate::osm::Way { id: -2, version: 0, nodes: vec![lone_id, -1], tags: ot };
    let (_, orows) = api.upload_changes(&cs_tags, &[Entity::Node(other_end), Entity::Way(other_way)], &[], &[])?;
    let (remote, _) = api.latest(&[ERef::node(lone_id)])?;
    let unchanged = remote.first().and_then(|(_, e)| e.as_ref()).is_some_and(|e| e.version() == 1);
    let dels: Vec<Entity> = st.diff().into_iter().filter(|c| c.kind == ChangeKind::Delete).map(|c| c.entity).collect();
    let (_, rows8) = upload_all(&st)?;
    let skipped = crate::osm::xml::skipped_deletes(&dels, &rows8);
    check(
        unchanged && skipped == vec![ERef::node(lone_id)] && api.element(crate::osm::Kind::Node, lone_id).is_ok(),
        "a delete of a node now used elsewhere is skipped by the server and noticed",
    );
    // Tidy up: the other way and both its nodes.
    let ow = orows.iter().find(|r| r.kind == crate::osm::Kind::Way).and_then(|r| r.new_id);
    if let Some(ow) = ow {
        let g = api.latest(&[ERef::way(ow)])?;
        let mut del: Vec<Entity> = g.0.into_iter().filter_map(|(_, e)| e).collect();
        del.extend(g.1.nodes.into_values().map(Entity::Node));
        api.upload_changes(&cs_tags, &[], &[], &del)?;
    }

    if fails > 0 {
        bail!("{fails} check(s) failed");
    }
    println!("selftest passed");
    Ok(())
}

/// Least-squares (Kåsa) circle centre for points, relative to their mean
/// for numerical stability.
fn fit_circle(pts: &[[f64; 2]]) -> [f64; 2] {
    let n = pts.len() as f64;
    let m = [pts.iter().map(|p| p[0]).sum::<f64>() / n, pts.iter().map(|p| p[1]).sum::<f64>() / n];
    let (mut suu, mut svv, mut suv, mut suuu, mut svvv, mut suvv, mut svuu) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for p in pts {
        let (u, v) = (p[0] - m[0], p[1] - m[1]);
        suu += u * u;
        svv += v * v;
        suv += u * v;
        suuu += u * u * u;
        svvv += v * v * v;
        suvv += u * v * v;
        svuu += v * u * u;
    }
    let (b1, b2) = ((suuu + suvv) / 2.0, (svvv + svuu) / 2.0);
    let det = suu * svv - suv * suv;
    let uc = (b1 * svv - b2 * suv) / det;
    let vc = (suu * b2 - suv * b1) / det;
    [m[0] + uc, m[1] + vc]
}
