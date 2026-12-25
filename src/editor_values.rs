//! Pure value helpers for the editor: typing and stepping values, the
//! left/right/both-sides tag keys, alternative keys, "key=value" text and
//! speed units. Nothing here draws anything.

use crate::osm::model::Tags;
use crate::presets::Field;

/// iD's combo tagValue for a typed value that isn't one of the options:
/// spaces become "_" (unless the field says snake_case: false) and it is
/// lower-cased (unless the field is case sensitive).
pub(super) fn typed_value(text: &str, f: &Field) -> String {
    // Spaces round ";" and "," go first, so "italian, pizza" stays two
    // values and doesn't become "italian,_pizza".
    let mut v: String = text.split(';').map(|p| p.split(',').map(str::trim).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join(";");
    if f.snake_case != Some(false) {
        v = v.split_whitespace().collect::<Vec<_>>().join("_");
    }
    if f.case_sensitive != Some(true) && !(f.key.as_deref() == Some("type") && v == "associatedStreet") {
        v = v.to_lowercase();
    }
    v
}

/// The +/- buttons of a number field (iD's input.js): each ";" value
/// moves by `d`, kept between the field's min and max; a direction wraps
/// round 0..360. Words are left alone; an empty field counts from 0.
pub(super) fn step_number(v: &str, d: f64, f: &Field, key: &str) -> String {
    let v = if v.trim().is_empty() { "0" } else { v };
    let direction = key.split(':').any(|p| p == "direction");
    v.split(';')
        .map(|part| {
            let part = part.trim();
            let Ok(n) = part.parse::<f64>() else { return part.to_string() };
            let mut n = n + d;
            if direction {
                n = n.rem_euclid(360.0);
            }
            if let Some(min) = f.min_value {
                n = n.max(min);
            }
            if let Some(max) = f.max_value {
                n = n.min(max);
            }
            let decimals = part.split_once('.').map(|(_, frac)| frac.len()).unwrap_or(0);
            format!("{n:.decimals$}")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// A typed number field value kept between the field's minValue and
/// maxValue (iD's input change: each ";" part, decimals kept, words
/// left alone).
pub(super) fn clamp_numbers(v: &str, f: &Field) -> String {
    v.split(';')
        .map(|part| {
            let part = part.trim();
            let Ok(n) = part.parse::<f64>() else { return part.to_string() };
            let c = n.max(f.min_value.unwrap_or(f64::MIN)).min(f.max_value.unwrap_or(f64::MAX));
            if c == n {
                return part.to_string();
            }
            let decimals = part.split_once('.').map(|(_, frac)| frac.len()).unwrap_or(0);
            format!("{c:.decimals$}")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// The value of one side of a directional field: the side's own key, else
/// the common key (with or without ":both").
pub(super) fn side_value(tags: &Tags, common: &str, side: &str) -> Option<String> {
    let bare = common.strip_suffix(":both").unwrap_or(common);
    if let Some(v) = tags.get(side) {
        return Some(v.clone());
    }
    [bare.to_string(), format!("{bare}:both")].iter().find_map(|k| tags.get(k)).map(|v| for_side(v, side))
}

/// A common key's value as seen from one side: the old single-key forms
/// (sidewalk=left/right/both/none) name the sides, so they become yes or
/// no for each side; anything else applies to both sides as it is.
pub(super) fn for_side(v: &str, side: &str) -> String {
    let is_left = side.ends_with(":left");
    match v {
        "both" => "yes".into(),
        "none" => "no".into(),
        "left" => if is_left { "yes" } else { "no" }.into(),
        "right" => if is_left { "no" } else { "yes" }.into(),
        _ => v.to_string(),
    }
}

/// iD's directionalCombo change: sets one side, keeping the other side's
/// value, and uses the common key when both sides agree.
pub(super) fn set_side(tags: &mut Tags, common: &str, keys: &[String], side: &str, new: Option<String>) {
    let other_common = match common.strip_suffix(":both") {
        Some(bare) => bare.to_string(),
        None => format!("{common}:both"),
    };
    let other = if side == keys[0] { &keys[1] } else { &keys[0] };
    let other_value = tags.get(other).cloned().or_else(|| tags.get(common).or_else(|| tags.get(&other_common)).map(|v| for_side(v, other)));
    tags.remove(&other_common);
    if new == other_value {
        tags.remove(side);
        tags.remove(other);
        match new {
            Some(v) => tags.insert(common.to_string(), v),
            None => tags.remove(common),
        };
    } else {
        tags.remove(common);
        for (k, v) in [(side, new), (other.as_str(), other_value)] {
            match v {
                Some(v) => tags.insert(k.to_string(), v),
                None => tags.remove(k),
            };
        }
    }
}

/// Whether a way is one way without an oneway tag (iD's osmOneWayTags:
/// roundabouts, motorways, rivers...).
pub(super) fn implied_oneway(tags: &Tags) -> bool {
    let mut t = tags.clone();
    t.remove("oneway");
    crate::style::oneway(&t).is_some()
}

/// Whether a speed value is in mph (Some(true)), km/h (Some(false)), or
/// empty (None).
pub(super) fn speed_in_mph(v: &str) -> Option<bool> {
    let v = v.trim();
    (!v.is_empty()).then(|| v.contains("mph"))
}

/// The number of a speed value ("30 mph" -> "30"); other values unchanged.
pub(super) fn speed_number(v: &str) -> String {
    let v = v.trim();
    let n = v.strip_suffix("mph").map(str::trim).unwrap_or(v);
    if n.parse::<f64>().is_ok() { n.to_string() } else { v.to_string() }
}

/// The tag value for typed speed text, as iD's roadspeed field writes it.
pub(super) fn speed_value(text: &str, mph: bool) -> String {
    let t = text.trim();
    match t.parse::<f64>() {
        Ok(_) if mph => format!("{t} mph"),
        _ => t.to_string(),
    }
}

/// The tags of the tag list's rows. A row renamed to a key another row
/// already has gets its old key back (iD resets the key and moves to the
/// other row), rather than one of the two tags being lost. Rows with no
/// key or no value are left out.
pub(super) fn rows_to_tags(rows: &mut [(String, String, String)]) -> Tags {
    let clash: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            let k = rows[i].1.trim();
            !k.is_empty() && k != rows[i].0 && rows.iter().enumerate().any(|(j, r)| j != i && r.1.trim() == k)
        })
        .collect();
    for i in clash {
        rows[i].1 = rows[i].0.clone();
    }
    let mut t = Tags::new();
    for (_, k, v) in rows.iter() {
        let (k, v) = (k.trim(), v.trim());
        if !k.is_empty() && !v.is_empty() {
            t.insert(k.to_string(), v.to_string());
        }
    }
    t
}

/// The rows of an address field with this key prefix ("addr:"): the usual
/// parts, then any other part the feature has.
pub(super) fn address_keys(prefix: &str, tags: &Tags) -> Vec<String> {
    let mut keys: Vec<String> = ["housenumber", "housename", "street", "postcode", "city"].iter().map(|s| format!("{prefix}{s}")).collect();
    for k in tags.keys() {
        // Only direct parts: addr:street, not addr:street:name.
        if k.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && !rest.contains(':')) && !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    keys
}

/// The value of a field with alternative keys (website or contact:website):
/// the first of them that is set (iD's input field getVals).
pub(super) fn alt_key_value(tags: &Tags, key: &str, keys: &[String]) -> String {
    std::iter::once(key).chain(keys.iter().map(String::as_str)).find_map(|k| tags.get(k)).cloned().unwrap_or_default()
}

/// iD's change for a field with alternative keys: the keys already set get
/// the new value; if none is set, the field's own key does.
pub(crate) fn set_alt_keys(out: &mut Tags, key: &str, keys: &[String], value: &str) -> bool {
    let set: Vec<String> = keys.iter().filter(|k| out.contains_key(*k)).cloned().collect();
    if set.is_empty() {
        return set_value(out, key, value);
    }
    let mut changed = false;
    for k in set {
        changed |= set_value(out, &k, value);
    }
    changed
}

/// Sets or (for an empty value) removes a tag. Returns true if it changed.
/// Nothing is cut here: how long a value may be depends on the data, so the
/// inspector cuts what it changed.
pub fn set_value(out: &mut Tags, key: &str, value: &str) -> bool {
    let cur = out.get(key).map(|s| s.as_str()).unwrap_or("");
    // A box left as it was, spaces and all, changes nothing.
    let v = value.trim();
    if cur == value || cur == v {
        return false;
    }
    if v.is_empty() {
        out.remove(key);
    } else {
        out.insert(key.to_string(), v.to_string());
    }
    true
}

/// What Enter in a combo's filter box takes from the listed values: the one
/// typed in full (its value, else its label), else the first that starts
/// with the text.
#[derive(Default)]
pub(super) struct EnterPick {
    value: Option<String>,
    label: Option<String>,
    first: Option<String>,
}

impl EnterPick {
    /// One listed value; `q` is the typed text in lower case.
    pub(super) fn note(&mut self, v: &str, l: &str, q: &str) {
        let (lv, ll) = (v.to_lowercase(), l.to_lowercase());
        if lv == q {
            self.value.get_or_insert_with(|| v.to_string());
        }
        if ll == q {
            self.label.get_or_insert_with(|| v.to_string());
        }
        if lv.starts_with(q) || ll.starts_with(q) {
            self.first.get_or_insert_with(|| v.to_string());
        }
    }

    pub(super) fn take(&mut self) -> Option<String> {
        self.value.take().or_else(|| self.label.take()).or_else(|| self.first.take())
    }
}

/// The Text view's "key=value" lines. As in iD, a key or value with a line
/// break, a quote mark or a backslash is written as a JSON string. A JSON
/// value on one line stays as it is, to be read and edited there.
pub(super) fn tags_text(tags: &Tags) -> String {
    let quote = |s: &str, key: bool| {
        let breaks = s.contains(['\n', '\r']);
        let special = breaks || s.contains(['"', '\\']) || (key && s.contains('='));
        if special && (breaks || key || super::tagtext::parse_json(s).is_none()) {
            serde_json::Value::from(s).to_string()
        } else {
            s.to_string()
        }
    };
    tags.iter().map(|(k, v)| format!("{}={}", quote(k, true), quote(v, false))).collect::<Vec<_>>().join("\n")
}

pub(super) fn field_like(f: &Field) -> Field {
    Field {
        kind: f.kind.clone(),
        label: f.label.clone(),
        key: f.key.clone(),
        keys: Vec::new(),
        placeholder: Some("Add a value…".into()),
        snake_case: f.snake_case,
        case_sensitive: f.case_sensitive,
        custom_values: f.custom_values,
        ..Default::default()
    }
}

pub(super) fn title_case(k: &str) -> String {
    let s = k.replace(['_', ':'], " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => s,
    }
}

/// Parses "key=value" lines. Returns the bad line on error. `limit` is the
/// longest key or value in characters (None: no limit).
pub fn parse_tags(text: &str, limit: Option<usize>) -> Result<Tags, String> {
    let mut t = Tags::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok((k, v)) = super::tagtext::check_line(line, limit) else { return Err(line.to_string()) };
        t.insert(super::tagtext::unquote(k).into_owned(), super::tagtext::unquote(v).into_owned());
    }
    Ok(t)
}

/// "north-east" etc. for a screen angle (radians, 0 = east, y down).
pub fn compass(angle: f32) -> &'static str {
    const NAMES: [&str; 8] = ["east", "south-east", "south", "south-west", "west", "north-west", "north", "north-east"];
    let i = (angle.rem_euclid(std::f32::consts::TAU) / (std::f32::consts::TAU / 8.0)).round() as usize % 8;
    NAMES[i]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_values_carry_the_unit_like_id() {
        assert_eq!(speed_value("30", true), "30 mph");
        assert_eq!(speed_value(" 50 ", false), "50");
        assert_eq!(speed_value("30 mph", false), "30 mph");
        assert_eq!(speed_value("GB:nsl_single", true), "GB:nsl_single");
        assert_eq!(speed_value("", true), "");
        assert_eq!(speed_number("30 mph"), "30");
        assert_eq!(speed_number("30mph"), "30");
        assert_eq!(speed_number("50"), "50");
        assert_eq!(speed_number("none"), "none");
        assert_eq!(speed_in_mph("20 mph"), Some(true));
        assert_eq!(speed_in_mph("50"), Some(false));
        assert_eq!(speed_in_mph(""), None);
        // Switching an mph value to km/h keeps the number.
        assert_eq!(speed_value(&speed_number("30 mph"), false), "30");
    }

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn field(json: &str) -> Field {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn typed_combo_values_are_snake_case_and_lower_case() {
        let surface = field(r#"{"type":"combo","label":"Surface","key":"surface"}"#);
        assert_eq!(typed_value("Fine  Gravel", &surface), "fine_gravel");
        assert_eq!(typed_value("a ; b", &surface), "a;b");
        let dest = field(r#"{"type":"combo","label":"Destinations","key":"destination","snake_case":false,"caseSensitive":true}"#);
        assert_eq!(typed_value("Riverside Centre", &dest), "Riverside Centre");
        let ty = field(r#"{"type":"combo","label":"Type","key":"type"}"#);
        assert_eq!(typed_value("associatedStreet", &ty), "associatedStreet");
    }

    #[test]
    fn number_buttons_step_and_clamp_like_id() {
        let layer = field(r#"{"type":"integer","label":"Layer","key":"layer"}"#);
        // Layers go below zero (tunnels), and an empty field counts from 0.
        assert_eq!(step_number("0", -1.0, &layer, "layer"), "-1");
        assert_eq!(step_number("", -1.0, &layer, "layer"), "-1");
        assert_eq!(step_number("1", -1.0, &layer, "layer"), "0");
        let lanes = field(r#"{"type":"integer","label":"Lanes","key":"lanes","minValue":1}"#);
        assert_eq!(step_number("1", -1.0, &lanes, "lanes"), "1");
        assert_eq!(step_number("2", 1.0, &lanes, "lanes"), "3");
        let width = field(r#"{"type":"number","label":"Width","key":"width","minValue":0}"#);
        assert_eq!(step_number("3.5", 1.0, &width, "width"), "4.5");
        assert_eq!(step_number("2;3", 1.0, &width, "width"), "3;4");
        assert_eq!(step_number("narrow", 1.0, &width, "width"), "narrow");
        let dir = field(r#"{"type":"number","label":"Direction","key":"direction","increment":5}"#);
        assert_eq!(step_number("355", 5.0, &dir, "direction"), "0");
        assert_eq!(step_number("0", -5.0, &dir, "direction"), "355");
    }

    #[test]
    fn typed_numbers_are_kept_within_limits() {
        let lanes = field(r#"{"type":"integer","label":"Lanes","key":"lanes","minValue":1}"#);
        assert_eq!(clamp_numbers("0", &lanes), "1");
        assert_eq!(clamp_numbers("2;0", &lanes), "2;1");
        assert_eq!(clamp_numbers("3", &lanes), "3");
        assert_eq!(clamp_numbers("4.50", &lanes), "4.50");
        assert_eq!(clamp_numbers("lots", &lanes), "lots");
        let incline = field(r#"{"type":"number","label":"X","key":"x","minValue":-1.5,"maxValue":2}"#);
        assert_eq!(clamp_numbers("-3", &incline), "-2");
        assert_eq!(clamp_numbers("2.25", &incline), "2.00");
    }

    #[test]
    fn typed_lists_keep_each_value() {
        let f = Field { key: Some("cuisine".into()), ..Default::default() };
        assert_eq!(typed_value("Italian, Pizza", &f), "italian,pizza");
        assert_eq!(typed_value("fish and chips ; kebab", &f), "fish_and_chips;kebab");
    }

    #[test]
    fn directional_fields_use_the_common_key_when_sides_agree() {
        let keys = vec!["sidewalk:left".to_string(), "sidewalk:right".to_string()];
        // sidewalk=both shows on both sides.
        let mut t = tags(&[("highway", "residential"), ("sidewalk", "both")]);
        assert_eq!(side_value(&t, "sidewalk:both", "sidewalk:left").as_deref(), Some("yes"));
        // Editing one side of sidewalk=both keeps the other side's sidewalk.
        set_side(&mut t, "sidewalk:both", &keys, "sidewalk:right", Some("no".into()));
        assert_eq!(t, tags(&[("highway", "residential"), ("sidewalk:left", "yes"), ("sidewalk:right", "no")]));
        // sidewalk=left: the left side has one, the right doesn't.
        let mut t = tags(&[("sidewalk", "left")]);
        assert_eq!(side_value(&t, "sidewalk:both", "sidewalk:left").as_deref(), Some("yes"));
        assert_eq!(side_value(&t, "sidewalk:both", "sidewalk:right").as_deref(), Some("no"));
        set_side(&mut t, "sidewalk:both", &keys, "sidewalk:left", Some("no".into()));
        assert_eq!(t, tags(&[("sidewalk:both", "no")]));
        // Setting one side splits the common tag into left and right.
        t = tags(&[("sidewalk:both", "yes")]);
        set_side(&mut t, "sidewalk:both", &keys, "sidewalk:left", Some("no".into()));
        assert_eq!(t, tags(&[("sidewalk:left", "no"), ("sidewalk:right", "yes")]));
        // Making them agree again joins them.
        set_side(&mut t, "sidewalk:both", &keys, "sidewalk:left", Some("yes".into()));
        assert_eq!(t, tags(&[("sidewalk:both", "yes")]));
        // Removing one side keeps the other.
        set_side(&mut t, "sidewalk:both", &keys, "sidewalk:right", None);
        assert_eq!(t, tags(&[("sidewalk:left", "yes")]));
        set_side(&mut t, "sidewalk:both", &keys, "sidewalk:left", None);
        assert!(t.is_empty());
        // Bike lanes: the common key is plain "cycleway".
        let keys = vec!["cycleway:left".to_string(), "cycleway:right".to_string()];
        let mut t = tags(&[("cycleway:left", "lane")]);
        set_side(&mut t, "cycleway", &keys, "cycleway:right", Some("lane".into()));
        assert_eq!(t, tags(&[("cycleway", "lane")]));
    }

    #[test]
    fn contact_keys_are_read_and_written_like_id() {
        let keys = vec!["website".to_string(), "contact:website".to_string()];
        let mut t = tags(&[("amenity", "bank"), ("contact:website", "https://a.example")]);
        // The Website field shows contact:website...
        assert_eq!(alt_key_value(&t, "website", &keys), "https://a.example");
        // ...and editing it changes that tag, not a new website tag.
        assert!(set_alt_keys(&mut t, "website", &keys, "https://b.example"));
        assert_eq!(t, tags(&[("amenity", "bank"), ("contact:website", "https://b.example")]));
        assert!(set_alt_keys(&mut t, "website", &keys, ""));
        assert_eq!(t, tags(&[("amenity", "bank")]));
        // With neither set, the field's own key is used.
        assert!(set_alt_keys(&mut t, "website", &keys, "https://c.example"));
        assert_eq!(t, tags(&[("amenity", "bank"), ("website", "https://c.example")]));
        assert_eq!(alt_key_value(&t, "website", &keys), "https://c.example");
    }

    #[test]
    fn address_fields_use_their_own_prefix() {
        let t = tags(&[("historic", "memorial"), ("addr:street", "High Street"), ("memorial:addr:place", "Millbrook")]);
        // The memorial's own address edits memorial:addr:*, not the address of
        // where it stands.
        let m = address_keys("memorial:addr:", &t);
        assert_eq!(m[0], "memorial:addr:housenumber");
        assert!(m.contains(&"memorial:addr:place".to_string()));
        assert!(!m.iter().any(|k| k.starts_with("addr:")));
        let a = address_keys("addr:", &t);
        assert_eq!(a.len(), 5);
        assert!(a.iter().all(|k| k.starts_with("addr:")));
    }

    #[test]
    fn renaming_a_tag_to_a_used_key_keeps_both() {
        let row = |o: &str, k: &str, v: &str| (o.to_string(), k.to_string(), v.to_string());
        // name renamed to highway: the road type isn't overwritten by the name.
        let mut rows = vec![row("highway", "highway", "residential"), row("name", "highway", "Gower Street")];
        assert_eq!(rows_to_tags(&mut rows), tags(&[("highway", "residential"), ("name", "Gower Street")]));
        assert_eq!(rows[1].1, "name");
        // A new row given a used key is left without one.
        let mut rows = vec![row("highway", "highway", "residential"), row("", " highway ", "service")];
        assert_eq!(rows_to_tags(&mut rows), tags(&[("highway", "residential")]));
        assert_eq!(rows[1].1, "");
        // Swapping keys through a free one, and plain renames, still work.
        let mut rows = vec![row("highway", "highway", "residential"), row("nam", "name", "X")];
        assert_eq!(rows_to_tags(&mut rows), tags(&[("highway", "residential"), ("name", "X")]));
        // Rows with no value or no key are not tags.
        let mut rows = vec![row("", "ref", ""), row("", "", "x")];
        assert!(rows_to_tags(&mut rows).is_empty());
    }

    const LIM: Option<usize> = Some(255);

    #[test]
    fn tag_text_parses_like_id() {
        let t = parse_tags("highway = residential\n\nname=A=B Road\n  note=x;y  \n", LIM).unwrap();
        assert_eq!(t, tags(&[("highway", "residential"), ("name", "A=B Road"), ("note", "x;y")]));
        // A later line for the same key wins, as in iD.
        assert_eq!(parse_tags("ref=A1\nref=A2", LIM).unwrap(), tags(&[("ref", "A2")]));
        assert_eq!(parse_tags("no equals sign", LIM), Err("no equals sign".into()));
        assert!(parse_tags("=value", LIM).is_err());
        assert!(parse_tags("key=", LIM).is_err());
        // 255 characters is fine even when they take more bytes.
        let long = "é".repeat(255);
        assert!(parse_tags(&format!("name:fr={long}"), LIM).is_ok());
        assert!(parse_tags(&format!("{long}=x"), LIM).is_ok());
        assert!(parse_tags(&format!("name={long}é"), LIM).is_err());
        // A long JSON value passes with no limit and not with 255.
        let json = format!("signs={{\"name\":\"{}\"}}", "x".repeat(330));
        assert!(json.len() > 330);
        assert!(parse_tags(&json, None).is_ok());
        assert!(parse_tags(&json, LIM).is_err());
    }

    #[test]
    fn roundabouts_are_assumed_one_way() {
        assert!(implied_oneway(&tags(&[("highway", "primary"), ("junction", "roundabout")])));
        assert!(implied_oneway(&tags(&[("highway", "motorway"), ("oneway", "no")])));
        assert!(!implied_oneway(&tags(&[("highway", "primary"), ("oneway", "yes")])));
    }
}
