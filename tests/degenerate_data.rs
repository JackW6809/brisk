//! Odd but real-world data must never panic the editor: empty and
//! one-node ways, closed ways of two nodes, zero-length segments,
//! relations whose members aren't loaded, NaN coordinates, empty tag
//! values, very long and non-Latin names.

use brisk::osm::{ERef, Entity, Graph, Kind, Member, Node, Relation, Store, Tags, Way};

fn tags(kv: &[(&str, &str)]) -> Tags {
    kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn node(id: i64, lon: f64, lat: f64) -> Node {
    Node { id, version: 1, lon, lat, tags: Tags::new() }
}

fn way(id: i64, nodes: &[i64], t: &[(&str, &str)]) -> Way {
    Way { id, version: 1, nodes: nodes.to_vec(), tags: tags(t) }
}

fn graph() -> Graph {
    let mut g = Graph::default();
    let pts = [
        (1, -2.45, 52.68),
        (2, -2.449, 52.68),
        (3, -2.448, 52.681),
        (4, -2.448, 52.681), // same place as 3: zero-length segment
        (5, -2.447, 52.682),
        (6, -2.446, 52.683),
        (7, -2.445, 52.684),
        (8, f64::NAN, 52.68),
        (9, -2.444, f64::NAN),
    ];
    for (id, lon, lat) in pts {
        g.put(Entity::Node(node(id, lon, lat)));
    }
    let long = "Ffordd ".repeat(400);
    let mut named = node(10, -2.4465, 52.6825);
    named.tags = tags(&[("amenity", "cafe"), ("name", "مقهى"), ("name:he", "בית קפה"), ("name:zh", "咖啡馆"), ("name:el", "Καφενείο")]);
    g.put(Entity::Node(named));
    let ways = [
        way(100, &[], &[("highway", "residential")]),
        way(101, &[1], &[("highway", "residential")]),
        way(102, &[1, 2, 1], &[("highway", "residential"), ("junction", "roundabout")]),
        way(103, &[2, 3, 4, 5], &[("highway", "primary"), ("name", &long), ("oneway", "")]),
        way(104, &[5, 6, 7, 5], &[("highway", "tertiary"), ("junction", "roundabout")]),
        way(105, &[6, 8, 9, 99], &[("highway", "service"), ("name", "")]),
        way(106, &[3, 3, 3], &[("building", "yes")]),
        way(107, &[1, 1], &[("highway", "footway")]),
        way(108, &[2, 3, 2], &[("area", "yes"), ("landuse", "grass")]),
    ];
    for w in ways {
        g.put(Entity::Way(w));
    }
    let rels = [
        Relation {
            id: 200,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 103, role: "from".into() },
                Member { kind: Kind::Node, id: 5, role: "via".into() },
                Member { kind: Kind::Way, id: 999, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_left_turn")]),
        },
        Relation {
            id: 201,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 108, role: "outer".into() },
                Member { kind: Kind::Way, id: 998, role: "inner".into() },
                Member { kind: Kind::Way, id: 100, role: "outer".into() },
            ],
            tags: tags(&[("type", "multipolygon"), ("landuse", "grass")]),
        },
        Relation {
            id: 202,
            version: 1,
            members: vec![Member { kind: Kind::Way, id: 100, role: "via".into() }, Member { kind: Kind::Relation, id: 202, role: "".into() }],
            tags: tags(&[("type", "restriction"), ("restriction", "no_u_turn")]),
        },
        Relation { id: 203, version: 1, members: vec![], tags: tags(&[("type", "route"), ("route", "bus")]) },
        // A restriction whose via is the empty way: splitting its from
        // way looks at the via way's ends.
        Relation {
            id: 204,
            version: 1,
            members: vec![
                Member { kind: Kind::Way, id: 103, role: "from".into() },
                Member { kind: Kind::Way, id: 100, role: "via".into() },
                Member { kind: Kind::Way, id: 104, role: "to".into() },
            ],
            tags: tags(&[("type", "restriction"), ("restriction", "no_right_turn")]),
        },
    ];
    for r in rels {
        g.put(Entity::Relation(r));
    }
    g
}

fn store() -> Store {
    let mut s = Store::new();
    s.merge_loaded(graph());
    s
}

fn views(s: &Store) {
    let origin = brisk::geo::project(-2.447, 52.682);
    let _ = brisk::style::build(s, origin, &brisk::features::Filter::default());
    let mut idx = brisk::index::SpatialIndex::default();
    idx.rebuild(s);
    let _ = idx.nearest_node(origin, 50.0, |_| true);
    let _ = idx.nearest_segment(s, origin, 50.0, |_| true);
    let _ = brisk::validate::validate(s, brisk::validate::Scope::Everything);
    let _ = brisk::validate::validate(s, brisk::validate::Scope::Edited);
    for &n in s.cur.nodes.keys() {
        let _ = brisk::turns::legs(s, n, 30.0);
        let _ = brisk::turns::rules(s, n);
    }
    let _ = s.feature_count();
    let _ = s.diff();
}

#[test]
fn views_survive_odd_data() {
    views(&store());
}

#[test]
fn every_edit_survives_odd_data() {
    let s0 = store();
    let ways: Vec<i64> = s0.cur.ways.keys().copied().collect();
    let nodes: Vec<i64> = s0.cur.nodes.keys().copied().chain([99]).collect();
    for &n in &nodes {
        let mut s = store();
        s.split_at(n);
        views(&s);
        let mut s = store();
        s.delete(ERef::node(n));
        views(&s);
        s.undo();
        let mut s = store();
        let _ = s.disconnect_node_breaks(n);
        s.disconnect_node(n);
        views(&s);
        let mut s = store();
        s.move_node(n, -2.4, 52.7);
        views(&s);
    }
    for &w in &ways {
        let mut s = store();
        let _ = s.circularize(w, 20.0);
        views(&s);
        let mut s = store();
        let _ = s.straighten_way(w);
        views(&s);
        let mut s = store();
        s.reverse_way(w);
        views(&s);
        let mut s = store();
        let _ = s.disconnect_way_breaks(w);
        s.disconnect_way(w);
        views(&s);
        let mut s = store();
        s.delete(ERef::way(w));
        views(&s);
        let mut s = store();
        let _ = s.insert_node(w, 0, -2.4, 52.7);
        views(&s);
        let mut s = store();
        s.append_to_way(w, 7);
        views(&s);
    }
    for r in [200, 201, 202, 203, 204] {
        let mut s = store();
        s.delete(ERef::relation(r));
        views(&s);
        let _ = brisk::osm::xml::write_osmchange(1, &[], &[], &s.diff().into_iter().map(|c| c.entity).collect::<Vec<_>>());
    }
}
