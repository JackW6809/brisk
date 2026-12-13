//! Three-way merge of an edited entity with a newer copy from the server,
//! in the spirit of iD's actionMergeRemoteChanges: changes on one side only
//! are taken; changes on both sides to the same thing are conflicts.

use super::model::{Entity, Tags};

/// What happened to one entity.
#[derive(Debug, Clone, PartialEq)]
pub enum Merge {
    /// Merged cleanly; this is the new local state (carrying the server's version).
    Clean(Option<Entity>),
    /// Both sides changed the same thing; these describe what clashed.
    Conflict(Vec<String>),
}

fn merge_tags(base: &Tags, local: &Tags, remote: &Tags, clashes: &mut Vec<String>) -> Tags {
    let mut out = Tags::new();
    let keys: std::collections::BTreeSet<&String> = base.keys().chain(local.keys()).chain(remote.keys()).collect();
    for k in keys {
        let (b, l, r) = (base.get(k), local.get(k), remote.get(k));
        let v = if l == b {
            r
        } else if r == b || l == r {
            l
        } else {
            clashes.push(format!(
                "tag {k}: yours {}, server {}",
                l.map_or("(removed)".into(), |v| format!("\"{v}\"")),
                r.map_or("(removed)".into(), |v| format!("\"{v}\""))
            ));
            l
        };
        if let Some(v) = v {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn pick<T: PartialEq + Clone>(base: &T, local: &T, remote: &T, what: &str, clashes: &mut Vec<String>) -> T {
    if local == base {
        remote.clone()
    } else if remote == base || local == remote {
        local.clone()
    } else {
        clashes.push(format!("{what} changed by you and on the server"));
        local.clone()
    }
}

/// Merges `local` (your edit of `base`) with `remote` (the server's newest
/// copy; `None` if it was deleted there).
pub fn merge(base: &Entity, local: Option<&Entity>, remote: Option<&Entity>) -> Merge {
    let mut clashes = Vec::new();
    match (local, remote) {
        (None, None) => Merge::Clean(None),
        (None, Some(r)) => {
            // You deleted it; the server changed it.
            if r.tags() == base.tags() && same_shape(base, r) {
                Merge::Clean(None)
            } else {
                Merge::Conflict(vec!["you deleted it, but it was changed on the server".into()])
            }
        }
        (Some(_), None) => Merge::Conflict(vec!["it was deleted on the server, but you changed it".into()]),
        (Some(l), Some(r)) => {
            let tags = merge_tags(base.tags(), l.tags(), r.tags(), &mut clashes);
            let merged = match (base, l, r) {
                (Entity::Node(b), Entity::Node(l), Entity::Node(r)) => {
                    let (lon, lat) = pick(&(b.lon, b.lat), &(l.lon, l.lat), &(r.lon, r.lat), "position", &mut clashes);
                    let mut n = l.clone();
                    n.lon = lon;
                    n.lat = lat;
                    n.tags = tags;
                    n.version = r.version;
                    Entity::Node(n)
                }
                (Entity::Way(b), Entity::Way(l), Entity::Way(r)) => {
                    let mut w = l.clone();
                    w.nodes = pick(&b.nodes, &l.nodes, &r.nodes, "shape (node list)", &mut clashes);
                    w.tags = tags;
                    w.version = r.version;
                    Entity::Way(w)
                }
                (Entity::Relation(b), Entity::Relation(l), Entity::Relation(r)) => {
                    let mut x = l.clone();
                    x.members = pick(&b.members, &l.members, &r.members, "members", &mut clashes);
                    x.tags = tags;
                    x.version = r.version;
                    Entity::Relation(x)
                }
                _ => return Merge::Conflict(vec!["entity types differ".into()]),
            };
            if clashes.is_empty() {
                Merge::Clean(Some(merged))
            } else {
                Merge::Conflict(clashes)
            }
        }
    }
}

fn same_shape(a: &Entity, b: &Entity) -> bool {
    match (a, b) {
        (Entity::Node(a), Entity::Node(b)) => a.lon == b.lon && a.lat == b.lat,
        (Entity::Way(a), Entity::Way(b)) => a.nodes == b.nodes,
        (Entity::Relation(a), Entity::Relation(b)) => a.members == b.members,
        _ => false,
    }
}

/// "Keep mine": your version, re-based on the server's version number.
pub fn keep_mine(local: Option<&Entity>, remote: Option<&Entity>) -> Option<Entity> {
    let mut e = local?.clone();
    if let Some(r) = remote {
        set_version(&mut e, r.version());
    }
    Some(e)
}

pub fn set_version(e: &mut Entity, v: u32) {
    match e {
        Entity::Node(n) => n.version = v,
        Entity::Way(w) => w.version = v,
        Entity::Relation(r) => r.version = v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm::model::Node;

    fn node(v: u32, lon: f64, tags: &[(&str, &str)]) -> Entity {
        Entity::Node(Node { id: 1, version: v, lon, lat: 0.0, tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() })
    }

    #[test]
    fn takes_changes_from_each_side() {
        let base = node(1, 0.0, &[("a", "1")]);
        let local = node(1, 5.0, &[("a", "1"), ("name", "Mine")]);
        let remote = node(2, 0.0, &[("a", "2")]);
        let Merge::Clean(Some(Entity::Node(m))) = merge(&base, Some(&local), Some(&remote)) else { panic!() };
        assert_eq!((m.version, m.lon), (2, 5.0));
        assert_eq!(m.tags.get("a").unwrap(), "2");
        assert_eq!(m.tags.get("name").unwrap(), "Mine");
    }

    #[test]
    fn same_tag_changed_both_sides_conflicts() {
        let base = node(1, 0.0, &[("a", "1")]);
        let local = node(1, 0.0, &[("a", "x")]);
        let remote = node(2, 0.0, &[("a", "y")]);
        assert!(matches!(merge(&base, Some(&local), Some(&remote)), Merge::Conflict(_)));
        assert!(matches!(merge(&base, Some(&local), None), Merge::Conflict(_)));
    }
}
