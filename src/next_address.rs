//! "Next house number", as JOSM and Rapid have it: after you add an address,
//! the next point you place gets the same street, postcode and city, and the
//! next house number.
//!
//! The numbering is a pure function of the old number and the step.
//! - `12` steps to `14` (+2), `13` (+1), `10` (-2), `11` (-1). It never goes
//!   below 1: then there is no next number.
//! - A letter suffix is dropped and the number stepped: `12a` is `14` (+2).
//! - A range steps from its top (going up) or bottom (going down), so the
//!   new range sits next to the old one and has the same width: `2-4` is
//!   `6-8` (+2) and `10-12` is `6-8` (-2).
//! - A list like `2;4` is treated the same way, keeping the gaps between its
//!   numbers: `2;4` is `6;8` (+2).
//! - Anything else (`Flat A`, `12½`) has no next number.

use crate::osm::Tags;
use eframe::egui;

/// The step between one address and the next. Defaults to +2, the usual
/// one-side-of-the-street case.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AddrStep(pub i32);

impl Default for AddrStep {
    fn default() -> Self {
        AddrStep(2)
    }
}

impl AddrStep {
    pub const CHOICES: [i32; 4] = [1, 2, -1, -2];
}

/// A row of buttons to pick the step, shown beside the address fields.
pub fn step_picker(ui: &mut egui::Ui, step: &mut AddrStep) {
    ui.horizontal(|ui| {
        ui.label("Next number");
        for s in AddrStep::CHOICES {
            let text = if s > 0 { format!("+{s}") } else { format!("−{}", -s) };
            if ui.selectable_label(step.0 == s, text).on_hover_text("The next point you add gets this address, its house number stepped by this").clicked() {
                step.0 = s;
            }
        }
    });
}

/// One number of a house number: digits and maybe one letter (`12a`).
fn number(part: &str) -> Option<u64> {
    let p = part.trim();
    let digits = match p.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() && i > 0 => &p[..i],
        _ => p,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n < 1_000_000)
}

/// The house number after `value`, stepping by `step`; None when there is no
/// sensible next one.
pub fn next_number(value: &str, step: i32) -> Option<String> {
    if step == 0 {
        return None;
    }
    let value = value.trim();
    let (parts, sep): (Vec<&str>, &str) = if value.contains(';') {
        (value.split(';').collect(), ";")
    } else if let Some(sep) = ["-", "–"].into_iter().find(|s| value.contains(s)) {
        (value.split(sep).collect(), sep)
    } else {
        (vec![value], "")
    };
    if parts.len() > 1 && sep != ";" && parts.len() != 2 {
        return None;
    }
    let nums: Vec<i64> = parts.iter().map(|p| number(p).map(|n| n as i64)).collect::<Option<_>>()?;
    let (lo, hi) = (*nums.iter().min()?, *nums.iter().max()?);
    // Going up the new numbers start above the old top; going down they end
    // below the old bottom.
    let shift = if step > 0 { hi + i64::from(step) - lo } else { lo + i64::from(step) - hi };
    let new: Vec<i64> = nums.iter().map(|n| n + shift).collect();
    if new.iter().any(|n| *n < 1) {
        return None;
    }
    Some(new.iter().map(i64::to_string).collect::<Vec<_>>().join(sep))
}

/// OSM address parts that belong to one building or flat and are not copied.
const OWN: [&str; 11] = [
    "addr:housenumber",
    "addr:housename",
    "addr:unit",
    "addr:flats",
    "addr:door",
    "addr:floor",
    "addr:conscriptionnumber",
    "addr:streetnumber",
    "addr:provisionalnumber",
    "addr:full",
    "addr:suite",
];

fn osm_number(tags: &Tags) -> Option<&String> {
    tags.get("addr:housenumber").filter(|v| !v.trim().is_empty())
}

/// How a kind of data makes up house numbers, where it isn't OSM's.
pub trait Scheme: Send + Sync {
    /// Is this point an address the scheme can number from?
    fn is_address(&self, tags: &Tags) -> bool;

    /// The tags for the next address after `last`, None when it has no
    /// next number.
    fn next_tags(&self, last: &Tags, step: i32) -> Option<Tags>;
}

/// How the next house number is found for some data.
#[derive(Clone)]
pub enum Addresses {
    /// OSM's `addr:*` tags.
    Osm,
    /// Another way of writing addresses.
    Own(std::sync::Arc<dyn Scheme>),
    /// No next address at all.
    Off,
}

/// Is this point an address Brisk can number from?
pub fn is_address(tags: &Tags) -> bool {
    osm_number(tags).is_some()
}

/// The tags for the next address after `last`. `preset_keys` are the keys of
/// the last point's preset (building, entrance...), copied along with the
/// `addr:*` parts. None when this is no address or has no next number.
pub fn next_tags(last: &Tags, step: i32, preset_keys: &[String]) -> Option<Tags> {
    let mut out = Tags::new();
    let next = next_number(osm_number(last)?, step)?;
    for (k, v) in last {
        if (k.starts_with("addr:") && !OWN.contains(&k.as_str())) || preset_keys.contains(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert("addr:housenumber".into(), next);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(v: &str, s: i32) -> Option<String> {
        next_number(v, s)
    }

    #[test]
    fn plain_numbers() {
        assert_eq!(n("12", 2).as_deref(), Some("14"));
        assert_eq!(n("12", 1).as_deref(), Some("13"));
        assert_eq!(n("12", -2).as_deref(), Some("10"));
        assert_eq!(n("12", -1).as_deref(), Some("11"));
        assert_eq!(n(" 7 ", 2).as_deref(), Some("9"));
    }

    #[test]
    fn never_below_one() {
        assert_eq!(n("2", -2), None);
        assert_eq!(n("1", -1), None);
        assert_eq!(n("3", -2).as_deref(), Some("1"));
        assert_eq!(n("2", -1).as_deref(), Some("1"));
        assert_eq!(n("12", 0), None);
    }

    #[test]
    fn letter_suffix_is_dropped() {
        assert_eq!(n("12a", 2).as_deref(), Some("14"));
        assert_eq!(n("12A", 1).as_deref(), Some("13"));
        assert_eq!(n("12b", -2).as_deref(), Some("10"));
    }

    #[test]
    fn ranges_keep_their_width() {
        assert_eq!(n("2-4", 2).as_deref(), Some("6-8"));
        assert_eq!(n("2-4", 1).as_deref(), Some("5-7"));
        assert_eq!(n("10-12", -2).as_deref(), Some("6-8"));
        assert_eq!(n("2–4", 2).as_deref(), Some("6–8"));
        assert_eq!(n("2-4", -2), None);
        assert_eq!(n("1-1", 2).as_deref(), Some("3-3"));
    }

    #[test]
    fn lists_keep_their_gaps() {
        assert_eq!(n("2;4", 2).as_deref(), Some("6;8"));
        assert_eq!(n("1;5", 2).as_deref(), Some("7;11"));
        assert_eq!(n("10;12", -2).as_deref(), Some("6;8"));
        assert_eq!(n("2; 4", 2).as_deref(), Some("6;8"));
        assert_eq!(n("2;4", -2), None);
    }

    #[test]
    fn other_values_have_no_next() {
        for v in ["", "Flat A", "A", "12 Flat 3", "12½", "1-2-3", "2;x", "-4", "12ab", "99999999999999999999"] {
            assert_eq!(n(v, 2), None, "{v:?}");
        }
    }

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn osm_copies_the_address_but_not_the_building_parts() {
        let last = tags(&[
            ("addr:housenumber", "12"),
            ("addr:street", "High Street"),
            ("addr:postcode", "AB1 2HX"),
            ("addr:city", "Ashford"),
            ("addr:unit", "3"),
            ("addr:housename", "Rose Cottage"),
            ("name", "Rose"),
            ("building", "house"),
        ]);
        let t = next_tags(&last, 2, &["building".to_string()]).unwrap();
        assert_eq!(t, tags(&[("addr:housenumber", "14"), ("addr:street", "High Street"), ("addr:postcode", "AB1 2HX"), ("addr:city", "Ashford"), ("building", "house")]));
        assert_eq!(next_tags(&tags(&[("addr:housenumber", "Flat A")]), 2, &[]), None);
        assert_eq!(next_tags(&tags(&[("shop", "yes")]), 2, &[]), None);
    }
}

#[cfg(test)]
mod inspector_fix_tests {
    use super::*;

    #[test]
    fn numbers_of_one_house_are_not_copied() {
        let mut last: Tags = [("addr:housenumber", "123"), ("addr:place", "Lhota")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        for k in ["addr:conscriptionnumber", "addr:streetnumber", "addr:provisionalnumber", "addr:full", "addr:suite"] {
            last.insert(k.into(), "123".into());
        }
        let next = next_tags(&last, 1, &[]).unwrap();
        assert_eq!(next.keys().collect::<Vec<_>>(), ["addr:housenumber", "addr:place"]);
    }
}
