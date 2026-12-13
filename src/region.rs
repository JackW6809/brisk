//! A rough "which country is this" for the few things iD decides by
//! country: regional presets (a preset's locationSet) and whether speed
//! limits are in mph. iD uses country-coder's borders; Brisk only knows the
//! two mph countries it is likely to be used in, drawn coarsely (good to a
//! few km near borders and coasts). Everywhere else is "elsewhere".

/// Coarse outline of Great Britain with the Isle of Man (lon, lat). It runs
/// through the Irish Sea and the Channel, so Ireland and France stay out.
const GREAT_BRITAIN: &[(f64, f64)] = &[
    (-6.6, 49.8),
    (-2.0, 50.2),
    (0.5, 50.6),
    (1.45, 51.0),
    (2.0, 51.5),
    (1.9, 53.0),
    (0.5, 54.5),
    (-1.0, 56.0),
    (-1.5, 57.5),
    (-1.5, 59.0),
    (-0.5, 60.9),
    (-2.0, 61.0),
    (-6.0, 59.5),
    (-8.8, 58.0),
    (-7.8, 56.5),
    (-6.4, 55.9),
    (-6.2, 55.6),
    (-5.85, 55.3),
    (-5.3, 54.8),
    (-5.0, 54.4),
    (-5.2, 53.6),
    (-5.0, 53.2),
    (-5.5, 52.0),
    (-5.8, 51.6),
];

/// Coarse outline of Northern Ireland, along the border with Ireland.
const NORTHERN_IRELAND: &[(f64, f64)] = &[
    (-8.18, 54.47),
    (-7.6, 54.12),
    (-7.0, 54.2),
    (-6.6, 54.05),
    (-6.27, 54.1),
    (-5.43, 54.2),
    (-5.4, 54.7),
    (-5.9, 55.3),
    (-6.9, 55.3),
    (-7.25, 55.07),
    (-7.55, 54.75),
    (-8.1, 54.65),
];

/// Coarse outline of the contiguous United States.
const US_48: &[(f64, f64)] = &[
    (-123.0, 49.0),
    (-95.15, 49.0),
    (-89.6, 48.0),
    (-84.6, 46.5),
    (-82.4, 43.0),
    (-83.1, 42.0),
    (-79.0, 42.6),
    (-79.0, 43.4),
    (-76.3, 44.2),
    (-74.7, 45.0),
    (-71.5, 45.0),
    (-70.0, 46.7),
    (-69.2, 47.45),
    (-67.8, 47.1),
    (-67.8, 45.7),
    (-66.9, 44.8),
    (-66.0, 44.0),
    (-69.0, 41.0),
    (-75.0, 35.0),
    (-79.5, 30.0),
    (-79.8, 25.0),
    (-80.0, 24.3),
    (-82.0, 24.3),
    (-84.0, 29.0),
    (-90.0, 28.5),
    (-97.2, 25.9),
    (-99.5, 27.5),
    (-101.4, 29.8),
    (-104.5, 29.6),
    (-106.5, 31.8),
    (-108.2, 31.33),
    (-111.1, 31.33),
    (-114.8, 32.5),
    (-117.1, 32.53),
    (-118.5, 33.0),
    (-125.0, 40.0),
    (-124.8, 48.4),
    (-123.2, 48.25),
];

fn inside(poly: &[(f64, f64)], lon: f64, lat: f64) -> bool {
    let mut odd = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > lat) != (yj > lat) && lon < (xj - xi) * (lat - yi) / (yj - yi) + xi {
            odd = !odd;
        }
        j = i;
    }
    odd
}

/// The ISO 3166 code (lower case) of the country at this point, for the
/// countries Brisk knows; None elsewhere.
pub fn country_at(lon: f64, lat: f64) -> Option<&'static str> {
    if inside(GREAT_BRITAIN, lon, lat) || inside(NORTHERN_IRELAND, lon, lat) {
        return Some("gb");
    }
    let alaska = (-170.0..=-141.0).contains(&lon) && (51.0..=72.0).contains(&lat);
    let hawaii = (-161.0..=-154.0).contains(&lon) && (18.5..=22.5).contains(&lat);
    if inside(US_48, lon, lat) || alaska || hawaii {
        return Some("us");
    }
    None
}

/// The regions (country codes and Wikidata ids, lower case) a country is
/// part of, as used in iD's locationSets.
fn regions(country: &str) -> &'static [&'static str] {
    match country {
        // Europe, the UK and its countries.
        "gb" => &["gb", "q46", "gb-eng", "gb-sct", "gb-wls", "gb-nir"],
        // North America.
        "us" => &["us", "q49"],
        _ => &[],
    }
}

/// Whether a preset with this locationSet is offered in `country` (None:
/// a country Brisk doesn't know, where only worldwide presets are).
pub fn location_allows(include: &[String], exclude: &[String], country: Option<&str>) -> bool {
    let world = |c: &String| c == "planet" || c == "q2" || c == "001";
    let ours = |c: &String| country.is_some_and(|k| regions(k).contains(&c.as_str()));
    let included = include.is_empty() || include.iter().any(|c| world(c) || ours(c));
    let excluded = exclude.iter().any(|c| world(c) || ours(c));
    included && !excluded
}

/// Speed limits there are in mph (iD: countryCoder.roadSpeedUnit).
pub fn uses_mph(country: Option<&str>) -> bool {
    matches!(country, Some("gb" | "us"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countries() {
        assert_eq!(country_at(-0.1276, 51.5072), Some("gb")); // London
        assert_eq!(country_at(-0.12, 51.5), Some("gb")); // London
        assert_eq!(country_at(-3.19, 55.95), Some("gb")); // Edinburgh
        assert_eq!(country_at(-4.48, 54.15), Some("gb")); // Isle of Man
        assert_eq!(country_at(-5.93, 54.6), Some("gb")); // Belfast
        assert_eq!(country_at(-7.31, 54.99), Some("gb")); // Derry
        assert_eq!(country_at(-6.26, 53.35), None); // Dublin
        assert_eq!(country_at(-8.47, 51.9), None); // Cork
        assert_eq!(country_at(1.85, 50.95), None); // Calais
        assert_eq!(country_at(2.35, 48.85), None); // Paris
        assert_eq!(country_at(-74.0, 40.7), Some("us")); // New York
        assert_eq!(country_at(-79.38, 43.65), None); // Toronto
        assert_eq!(country_at(-99.13, 19.43), None); // Mexico City
    }

    #[test]
    fn location_sets() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // Worldwide except the US: fine in GB and elsewhere, not in the US.
        assert!(location_allows(&v(&["planet"]), &v(&["ca", "us"]), Some("gb")));
        assert!(location_allows(&v(&["planet"]), &v(&["ca", "us"]), None));
        assert!(!location_allows(&v(&["planet"]), &v(&["ca", "us"]), Some("us")));
        // Only some countries.
        assert!(!location_allows(&v(&["fr", "de"]), &[], Some("gb")));
        assert!(!location_allows(&v(&["fr", "de"]), &[], None));
        assert!(location_allows(&v(&["gb", "ie"]), &[], Some("gb")));
        assert!(location_allows(&v(&["q46"]), &[], Some("gb")));
        // iD's templates are nowhere.
        assert!(!location_allows(&v(&["planet"]), &v(&["planet"]), Some("gb")));
    }
}
