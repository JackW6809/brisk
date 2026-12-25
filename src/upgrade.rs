//! iD's "outdated tags" check: deprecated tags from the tagging schema
//! (getDeprecatedTags + actionUpgradeTags), and tags the matched preset
//! adds that are missing ("incomplete tags").

use crate::osm::Tags;
use crate::presets::{Geom, Presets};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
struct Rule {
    old: HashMap<String, String>,
    #[serde(default)]
    replace: Option<HashMap<String, String>>,
}

pub struct Deprecated {
    rules: Vec<(Vec<(String, String)>, Vec<(String, String)>)>,
    /// Rules by each old key, to skip rules quickly.
    by_key: HashMap<String, Vec<usize>>,
}

/// What an upgrade would change.
#[derive(Clone, Debug, PartialEq)]
pub struct Upgrade {
    pub tags: Tags,
    /// Only adds tags (iD calls this "incomplete tags").
    pub only_adds: bool,
}

impl Deprecated {
    pub fn load() -> Self {
        let raw: Vec<Rule> = serde_json::from_str(include_str!("../assets/deprecated.json")).expect("bundled deprecated rules");
        let mut rules = Vec::new();
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for r in raw {
            let mut old: Vec<(String, String)> = r.old.into_iter().collect();
            old.sort();
            // Keep "$1" order: iD transfers wildcard values in old-key order,
            // which is the JSON order; rules use at most one wildcard.
            let replace: Vec<(String, String)> = r.replace.map(|m| m.into_iter().collect()).unwrap_or_default();
            for (k, _) in &old {
                by_key.entry(k.clone()).or_default().push(rules.len());
            }
            rules.push((old, replace));
        }
        Self { rules, by_key }
    }

    fn matches(old: &[(String, String)], tags: &Tags) -> bool {
        old.iter().all(|(k, want)| match tags.get(k) {
            None => false,
            Some(v) if v.is_empty() => false,
            Some(_) if want == "*" => true,
            Some(v) => v == want || (v.contains(';') && v.split(';').any(|x| x == want)),
        })
    }

    /// iD's check that an upgrade would not overwrite other data (#7843).
    fn would_overwrite(old: &[(String, String)], replace: &[(String, String)], tags: &Tags) -> bool {
        let transfer: Vec<&String> = old.iter().filter(|(_, v)| v == "*").map(|(k, _)| k).collect();
        replace.iter().any(|(rk, rv)| {
            let Some(cur) = tags.get(rk) else { return false };
            if old.iter().any(|(k, _)| k == rk) || rv == "*" {
                return false;
            }
            if let Some(n) = rv.strip_prefix('$') {
                let i: usize = n.parse().unwrap_or(1);
                if transfer.get(i - 1).and_then(|k| tags.get(*k)) == Some(cur) {
                    return false;
                }
            }
            rv != cur
        })
    }

    /// actionUpgradeTags for one rule.
    fn apply(old: &[(String, String)], replace: &[(String, String)], tags: &mut Tags) {
        let mut transfer = Vec::new();
        let mut semi_index = None;
        for (k, want) in old {
            let Some(v) = tags.get(k).cloned() else { continue };
            if want == "*" {
                transfer.push(v);
                // "k=* becomes k=*" keeps the tag (and its place in $n).
                if !replace.iter().any(|(rk, rv)| rk == k && rv == "*") {
                    tags.remove(k);
                }
            } else if *want == v {
                tags.remove(k);
            } else {
                let mut vals: Vec<&str> = v.split(';').filter(|s| !s.is_empty()).collect();
                match vals.iter().position(|x| x == want) {
                    Some(i) if vals.len() > 1 => {
                        if replace.iter().any(|(rk, _)| rk == k) {
                            semi_index = Some(i);
                        }
                        vals.remove(i);
                        tags.insert(k.clone(), vals.join(";"));
                    }
                    _ => {
                        tags.remove(k);
                    }
                }
            }
        }
        for (rk, rv) in replace {
            if rv == "*" {
                if old.iter().any(|(k, v)| k == rk && v == "*") {
                    continue;
                }
                if tags.get(rk).is_none_or(|v| v == "no") {
                    tags.insert(rk.clone(), "yes".into());
                }
            } else if let Some(n) = rv.strip_prefix('$') {
                let i: usize = n.parse().unwrap_or(1);
                if let Some(v) = transfer.get(i - 1) {
                    tags.insert(rk.clone(), v.clone());
                }
            } else if let (Some(cur), true, Some(i)) = (tags.get(rk).cloned(), old.iter().any(|(k, _)| k == rk), semi_index) {
                let mut vals: Vec<String> = cur.split(';').filter(|s| !s.is_empty()).map(String::from).collect();
                if !vals.contains(rv) {
                    vals.insert(i.min(vals.len()), rv.clone());
                    tags.insert(rk.clone(), vals.join(";"));
                }
            } else {
                tags.insert(rk.clone(), rv.clone());
            }
        }
    }

    /// The upgraded tags, if anything is outdated or incomplete.
    pub fn upgrade(&self, tags: &Tags, presets: &Presets, geom: Geom) -> Option<Upgrade> {
        if tags.is_empty() {
            return None;
        }
        let mut out = tags.clone();
        let mut seen = std::collections::HashSet::new();
        let candidates: Vec<usize> = tags.keys().filter_map(|k| self.by_key.get(k)).flatten().copied().filter(|i| seen.insert(*i)).collect();
        for i in candidates {
            let (old, replace) = &self.rules[i];
            if Self::matches(old, tags) && !Self::would_overwrite(old, replace, tags) {
                Self::apply(old, replace, &mut out);
            }
        }
        // Missing tags the matched preset adds (e.g. building=yes).
        if let Some(p) = presets.match_tags(&out, geom) {
            let p = presets.get(p);
            if !p.add_tags.is_empty() {
                for (k, v) in &p.add_tags {
                    if !out.contains_key(k) {
                        out.insert(k.clone(), if v == "*" { "yes".into() } else { v.clone() });
                    }
                }
            }
        }
        if &out == tags {
            return None;
        }
        let only_adds = tags.iter().all(|(k, v)| out.get(k) == Some(v));
        Some(Upgrade { tags: out, only_adds })
    }
}

/// A short "- old / + new" description of a tag change.
pub fn describe(before: &Tags, after: &Tags) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in before {
        if after.get(k) != Some(v) {
            out.push(format!("− {k}={v}"));
        }
    }
    for (k, v) in after {
        if before.get(k) != Some(v) {
            out.push(format!("+ {k}={v}"));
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

    #[test]
    fn upgrades_deprecated_and_transfers_values() {
        let d = Deprecated::load();
        let p = Presets::load();
        let u = d.upgrade(&tags(&[("access", "customer"), ("highway", "service")]), &p, Geom::Line).unwrap();
        assert_eq!(u.tags.get("access").map(|s| s.as_str()), Some("customers"));
        assert!(!u.only_adds);
        let u = d.upgrade(&tags(&[("tourism", "artwork"), ("artwork", "statue")]), &p, Geom::Point).unwrap();
        assert_eq!(u.tags.get("artwork_type").map(|s| s.as_str()), Some("statue"));
        assert!(!u.tags.contains_key("artwork"));
        assert!(d.upgrade(&tags(&[("highway", "residential"), ("name", "A")]), &p, Geom::Line).is_none());
    }
}

#[cfg(test)]
mod inspector_fix_tests {
    use super::*;

    #[test]
    fn renaming_a_tag_keeps_the_kind_of_car_park() {
        let tags = |kv: &[(&str, &str)]| -> Tags { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let d = Deprecated::load();
        let p = Presets::load();
        for (kind, key, old, new) in [("multi-storey", "parking:orientation", "perpendicular", "perpendicular"), ("street_side", "orientation", "orthogonal", "perpendicular")] {
            let u = d.upgrade(&tags(&[("amenity", "parking"), ("parking", kind), (key, old)]), &p, Geom::Area).unwrap();
            assert_eq!(u.tags, tags(&[("amenity", "parking"), ("parking", kind), ("orientation", new)]));
        }
    }
}
