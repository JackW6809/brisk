//! Stacked points: tagged nodes that sit on the same spot are collapsed
//! into one marker with a count, and listed in a side panel. Nothing here
//! moves a node: members keep their own positions, and the marker goes at
//! the group's rounded position.
//!
//! A node's kind (point of interest, address point, grade-separated
//! crossing) comes from the data's dataset (see
//! [`crate::dataset::Dataset::stack_kind`]), or from [`default_kind`].

use crate::osm::{Id, Tags};
use std::collections::HashMap;

/// What a stack member is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Any other tagged node, or a new point with no tags yet.
    Poi,
    Address,
    /// A grade-separated crossing.
    Crossing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: Id,
    pub kind: Kind,
}

/// Where a stack is: its position rounded to 5 decimal places (about 1 m),
/// in units of 1e-5 degrees as (lon, lat).
pub type Key = (i64, i64);

#[derive(Clone, Debug)]
pub struct Stack {
    pub key: Key,
    /// The marker's place (lon, lat).
    pub pos: (f64, f64),
    /// Sorted by id.
    pub members: Vec<Member>,
}

/// What a stack holds, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mix {
    PoiOnly,
    AddressOnly,
    /// Crossings together with points of interest or address points, or
    /// points of interest with address points.
    Mixed,
    CrossingOnly,
}

impl Stack {
    pub fn count(&self, kind: Kind) -> usize {
        self.members.iter().filter(|m| m.kind == kind).count()
    }

    pub fn mix(&self) -> Mix {
        let (p, a, c) = (self.count(Kind::Poi), self.count(Kind::Address), self.count(Kind::Crossing));
        match (p > 0, a > 0, c > 0) {
            (true, false, false) => Mix::PoiOnly,
            (false, true, false) => Mix::AddressOnly,
            (false, false, true) => Mix::CrossingOnly,
            _ => Mix::Mixed,
        }
    }
}

/// The group a position falls in.
pub fn key_of(lon: f64, lat: f64) -> Key {
    ((lon * 1e5).round() as i64, (lat * 1e5).round() as i64)
}

/// Is a group with these counts a stack? Points of interest and address
/// points together must number more than one, or there must be more than
/// one crossing.
pub fn is_stack(poi_and_address: usize, crossings: usize) -> bool {
    poi_and_address > 1 || crossings > 1
}

/// The kind of a node when the data's dataset has no say: a node whose only
/// tags are `addr:*` is an address point, anything else a point of interest.
/// (An untagged node counts as a point of interest too.)
pub fn default_kind(tags: &Tags) -> Kind {
    if !tags.is_empty() && tags.keys().all(|k| k.starts_with("addr:")) {
        Kind::Address
    } else {
        Kind::Poi
    }
}

/// An address point's columns in the stack panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddressRow {
    pub kind: String,
    pub house: String,
    pub unit: String,
}

/// "MainEntrance" as "Main entrance": CamelCase split into words, all
/// but the first lowercase.
pub fn camel_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev: Option<char> = None;
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let after_lower = prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit());
            let acronym_end = prev.is_some_and(|p| p.is_uppercase()) && chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if after_lower || acronym_end {
                out.push(' ');
            }
            if out.is_empty() {
                out.push(c);
            } else {
                out.extend(c.to_lowercase());
            }
        } else {
            out.push(c);
        }
        prev = Some(c);
    }
    out
}

/// The columns of an address point when the data's dataset has no say.
pub fn default_address_row(tags: &Tags) -> AddressRow {
    let get = |k: &str| tags.get(k).cloned().unwrap_or_default();
    AddressRow {
        kind: tags.get("addr:housename").cloned().unwrap_or_else(|| "Address".into()),
        house: get("addr:housenumber"),
        unit: tags.get("addr:unit").or_else(|| tags.get("addr:flats")).cloned().unwrap_or_default(),
    }
}

/// The stacks of the current map, found when the map is rebuilt.
#[derive(Default)]
pub struct Stacks {
    list: Vec<Stack>,
    by_key: HashMap<Key, usize>,
    members: HashMap<Id, Key>,
}

impl Stacks {
    /// Groups the nodes (id, lon, lat, kind) and keeps the groups that are
    /// stacks. The caller leaves out nodes that are hidden.
    pub fn build(nodes: impl IntoIterator<Item = (Id, f64, f64, Kind)>) -> Stacks {
        let mut groups: HashMap<Key, Stack> = HashMap::new();
        for (id, lon, lat, kind) in nodes {
            let key = key_of(lon, lat);
            let pos = (key.0 as f64 / 1e5, key.1 as f64 / 1e5);
            groups.entry(key).or_insert_with(|| Stack { key, pos, members: Vec::new() }).members.push(Member { id, kind });
        }
        let mut list: Vec<Stack> = groups
            .into_values()
            .filter(|s| {
                let crossings = s.count(Kind::Crossing);
                is_stack(s.members.len() - crossings, crossings)
            })
            .collect();
        list.sort_by_key(|s| s.key);
        for s in &mut list {
            s.members.sort_by_key(|m| m.id);
        }
        let by_key = list.iter().enumerate().map(|(i, s)| (s.key, i)).collect();
        let members = list.iter().flat_map(|s| s.members.iter().map(|m| (m.id, s.key))).collect();
        Stacks { list, by_key, members }
    }

    /// The group at a key made of these nodes (id, lon, lat, kind), even if
    /// it is not a stack; None if no node is there. For a stack that has
    /// shrunk to one member.
    pub fn group(key: Key, nodes: impl IntoIterator<Item = (Id, f64, f64, Kind)>) -> Option<Stack> {
        let mut members: Vec<Member> = nodes.into_iter().filter(|(_, lon, lat, _)| key_of(*lon, *lat) == key).map(|(id, _, _, kind)| Member { id, kind }).collect();
        if members.is_empty() {
            return None;
        }
        members.sort_by_key(|m| m.id);
        Some(Stack { key, pos: (key.0 as f64 / 1e5, key.1 as f64 / 1e5), members })
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Stack> {
        self.list.iter()
    }

    pub fn get(&self, key: Key) -> Option<&Stack> {
        self.by_key.get(&key).map(|i| &self.list[*i])
    }

    /// Is this node in a stack?
    pub fn contains(&self, id: Id) -> bool {
        self.members.contains_key(&id)
    }

    /// The stack a node is in.
    pub fn of(&self, id: Id) -> Option<&Stack> {
        self.get(*self.members.get(&id)?)
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    const P: (f64, f64) = (-2.46589, 52.66171);

    fn stacks(items: &[(Id, Kind)]) -> Stacks {
        Stacks::build(items.iter().map(|(id, k)| (*id, P.0, P.1, *k)))
    }

    #[test]
    fn camel_case_becomes_words() {
        assert_eq!(camel_words("MainEntrance"), "Main entrance");
        assert_eq!(camel_words("Entrance"), "Entrance");
        assert_eq!(camel_words("MainEntranceGate"), "Main entrance gate");
        assert_eq!(camel_words(""), "");
        assert_eq!(camel_words("already words"), "already words");
    }

    #[test]
    fn two_address_points_stack() {
        let s = stacks(&[(1, Kind::Address), (2, Kind::Address)]);
        let st = s.get(key_of(P.0, P.1)).unwrap();
        assert_eq!(st.members.len(), 2);
        assert_eq!(st.mix(), Mix::AddressOnly);
    }

    #[test]
    fn a_poi_and_an_address_point_stack() {
        let s = stacks(&[(1, Kind::Poi), (2, Kind::Address)]);
        assert_eq!(s.iter().next().unwrap().mix(), Mix::Mixed);
        assert!(s.contains(1) && s.contains(2));
    }

    #[test]
    fn a_single_poi_does_not_stack() {
        assert!(stacks(&[(1, Kind::Poi)]).is_empty());
    }

    #[test]
    fn two_crossings_stack_but_a_crossing_and_a_poi_do_not() {
        let s = stacks(&[(1, Kind::Crossing), (2, Kind::Crossing)]);
        assert_eq!(s.iter().next().unwrap().mix(), Mix::CrossingOnly);
        assert!(stacks(&[(1, Kind::Crossing), (2, Kind::Poi)]).is_empty());
    }

    #[test]
    fn crossings_in_a_stack_of_points_are_listed_and_make_it_mixed() {
        let s = stacks(&[(1, Kind::Crossing), (2, Kind::Poi), (3, Kind::Address)]);
        let st = s.iter().next().unwrap();
        assert_eq!(st.members.len(), 3);
        assert_eq!(st.mix(), Mix::Mixed);
    }

    #[test]
    fn nodes_a_metre_or_more_apart_are_other_groups() {
        let s = Stacks::build([(1, -2.46589, 52.66171, Kind::Poi), (2, -2.46589, 52.66173, Kind::Poi), (3, -2.465894, 52.661712, Kind::Address)]);
        let st = s.iter().next().unwrap();
        assert_eq!(st.members.iter().map(|m| m.id).collect::<Vec<_>>(), vec![1, 3]);
        assert!(!s.contains(2));
    }

    // Hidden members are left out by the caller, and a stack is found again
    // from what is left: so a stack down to one member ends.
    #[test]
    fn leaving_members_out_shrinks_and_ends_the_stack() {
        let all = [(1, Kind::Poi), (2, Kind::Address), (3, Kind::Address)];
        assert_eq!(stacks(&all).iter().next().unwrap().members.len(), 3);
        let shown = &all[1..];
        assert_eq!(stacks(shown).iter().next().unwrap().members.len(), 2);
        assert!(stacks(&shown[..1]).is_empty());
    }

    #[test]
    fn a_group_is_found_even_when_it_is_not_a_stack() {
        let key = key_of(P.0, P.1);
        let g = Stacks::group(key, [(2, P.0, P.1, Kind::Poi), (3, P.0 + 0.001, P.1, Kind::Poi)]).unwrap();
        assert_eq!(g.members.len(), 1);
        assert_eq!(g.members[0].id, 2);
        assert!(Stacks::group(key, [(3, P.0 + 0.001, P.1, Kind::Poi)]).is_none());
    }

    #[test]
    fn default_kinds() {
        assert_eq!(default_kind(&tags(&[("addr:housenumber", "4"), ("addr:street", "High St")])), Kind::Address);
        assert_eq!(default_kind(&tags(&[("addr:housenumber", "4"), ("shop", "bakery")])), Kind::Poi);
        assert_eq!(default_kind(&tags(&[("amenity", "atm")])), Kind::Poi);
        assert_eq!(default_kind(&Tags::new()), Kind::Poi);
    }
}
