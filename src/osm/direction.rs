//! Which way a node faces, read from its tags as iD's `osmNode.directions`
//! does: `direction` or any `*:direction` key, as degrees, compass points or
//! `forward` / `backward` / `both` along the ways the node is on.

use super::{Id, Tags, Way};

/// Where a node looks: a compass bearing (degrees clockwise from north), or
/// toward a neighbouring node of one of its ways.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    Bearing(f64),
    Toward(Id),
}

fn cardinal(v: &str) -> Option<f64> {
    let d = match v {
        "n" | "north" => 0.0,
        "nne" | "northnortheast" => 22.0,
        "ne" | "northeast" => 45.0,
        "ene" | "eastnortheast" => 67.0,
        "e" | "east" => 90.0,
        "ese" | "eastsoutheast" => 112.0,
        "se" | "southeast" => 135.0,
        "sse" | "southsoutheast" => 157.0,
        "s" | "south" => 180.0,
        "ssw" | "southsouthwest" => 202.0,
        "sw" | "southwest" => 225.0,
        "wsw" | "westsouthwest" => 247.0,
        "w" | "west" => 270.0,
        "wnw" | "westnorthwest" => 292.0,
        "nw" | "northwest" => 315.0,
        "nnw" | "northnorthwest" => 337.0,
        _ => return None,
    };
    Some(d)
}

/// Has a tag [`directions`] reads? A quick test before working them out.
pub fn has_direction_tags(tags: &Tags) -> bool {
    tags.keys().any(|k| k == "direction" || k.to_ascii_lowercase().ends_with(":direction") || k == "stop" || k == "traffic_sign:forward" || k == "traffic_sign:backward")
}

/// The directions node `id` (tagged `tags`, on `parents`) faces. As in iD,
/// `forward` faces traffic coming along the way (toward the node before it)
/// and `backward` the other way; an all-way stop where highways meet faces
/// every way in.
pub fn directions(id: Id, tags: &Tags, parents: &[&Way]) -> Vec<Look> {
    let roads = parents.iter().filter(|w| w.tags.contains_key("highway") && !(w.is_closed() && w.tags.get("area").is_some_and(|a| a == "yes"))).count();
    let val = if roads > 1 && tags.get("stop").is_some_and(|s| s.eq_ignore_ascii_case("all")) {
        "all".to_string()
    } else {
        tags.iter()
            .find(|(k, _)| k.to_ascii_lowercase().ends_with(":direction"))
            .or_else(|| tags.get_key_value("direction"))
            .map(|(_, v)| v.to_ascii_lowercase())
            .unwrap_or_default()
    };
    let mut out: Vec<Look> = Vec::new();
    let mut push = |l: Look| {
        if !out.contains(&l) {
            out.push(l);
        }
    };
    let mut values: Vec<&str> = val.split(';').map(str::trim).filter(|v| !v.is_empty()).collect();
    // A sign tagged only `traffic_sign:forward` / `:backward` still faces
    // along its road.
    if values.is_empty() && (tags.contains_key("traffic_sign:forward") || tags.contains_key("traffic_sign:backward")) {
        values.push("");
    }
    for v in values {
        if let Some(d) = cardinal(v).or_else(|| v.parse::<f64>().ok().filter(|d| d.is_finite())) {
            push(Look::Bearing(d));
            continue;
        }
        let back = tags.contains_key("traffic_sign:backward") || matches!(v, "backward" | "both" | "all");
        let fwd = tags.contains_key("traffic_sign:forward") || matches!(v, "forward" | "both" | "all");
        if !back && !fwd {
            continue;
        }
        for w in parents {
            for (i, n) in w.nodes.iter().enumerate() {
                if *n != id {
                    continue;
                }
                if fwd && i > 0 {
                    push(Look::Toward(w.nodes[i - 1]));
                }
                if back && i + 1 < w.nodes.len() {
                    push(Look::Toward(w.nodes[i + 1]));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn way(id: Id, nodes: &[Id], kv: &[(&str, &str)]) -> Way {
        Way { id, version: 1, nodes: nodes.to_vec(), tags: tags(kv) }
    }

    #[test]
    fn numbers_and_compass_points() {
        let t = tags(&[("direction", "90;SW;nonsense; 10 ")]);
        assert_eq!(directions(1, &t, &[]), vec![Look::Bearing(90.0), Look::Bearing(225.0), Look::Bearing(10.0)]);
        assert!(directions(1, &tags(&[("amenity", "bench")]), &[]).is_empty());
    }

    #[test]
    fn suffix_key_wins_over_plain_direction() {
        let t = tags(&[("direction", "0"), ("camera:direction", "180")]);
        assert_eq!(directions(1, &t, &[]), vec![Look::Bearing(180.0)]);
    }

    #[test]
    fn forward_faces_the_node_before() {
        let w = way(9, &[1, 2, 3], &[("highway", "primary")]);
        let t = tags(&[("highway", "traffic_signals"), ("traffic_signals:direction", "forward")]);
        assert_eq!(directions(2, &t, &[&w]), vec![Look::Toward(1)]);
        let t = tags(&[("direction", "backward")]);
        assert_eq!(directions(2, &t, &[&w]), vec![Look::Toward(3)]);
        let t = tags(&[("direction", "both")]);
        assert_eq!(directions(2, &t, &[&w]), vec![Look::Toward(1), Look::Toward(3)]);
        let t = tags(&[("traffic_sign:backward", "DE:205")]);
        assert_eq!(directions(2, &t, &[&w]), vec![Look::Toward(3)]);
        // At the way's first node there is nothing before it.
        let t = tags(&[("direction", "forward")]);
        assert!(directions(1, &t, &[&w]).is_empty());
    }

    #[test]
    fn all_way_stop_at_a_junction_faces_every_way_in() {
        let a = way(8, &[1, 2, 3], &[("highway", "residential")]);
        let b = way(9, &[4, 2], &[("highway", "residential")]);
        let t = tags(&[("highway", "stop"), ("stop", "all")]);
        assert_eq!(directions(2, &t, &[&a, &b]), vec![Look::Toward(1), Look::Toward(3), Look::Toward(4)]);
        // Not at a junction: no direction.
        assert!(directions(2, &t, &[&a]).is_empty());
    }
}
