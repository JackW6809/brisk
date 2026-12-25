//! A "which country is this" for the few things iD decides by country:
//! regional presets (a preset's locationSet) and whether speed limits are in
//! mph. The borders are country-coder's, the ones iD uses, but only for the
//! two mph countries Brisk is likely to be used in: the United States (the
//! contiguous states, Alaska and Hawaii) and the United Kingdom with the Isle
//! of Man. Anywhere outside them is "elsewhere".

use crate::region_borders::BORDERS;

/// One ring of a country's border, with the box around it.
pub(crate) struct Border {
    country: &'static str,
    /// West, south, east, north.
    bounds: [f64; 4],
    ring: &'static [(f64, f64)],
}

impl Border {
    pub(crate) const fn new(country: &'static str, ring: &'static [(f64, f64)]) -> Border {
        let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        let mut i = 0;
        while i < ring.len() {
            let (x, y) = ring[i];
            if x < bounds[0] {
                bounds[0] = x;
            }
            if y < bounds[1] {
                bounds[1] = y;
            }
            if x > bounds[2] {
                bounds[2] = x;
            }
            if y > bounds[3] {
                bounds[3] = y;
            }
            i += 1;
        }
        Border { country, bounds, ring }
    }

    fn holds(&self, lon: f64, lat: f64) -> bool {
        // The box first: this runs every frame, and most points are far away.
        let [west, south, east, north] = self.bounds;
        (west..=east).contains(&lon) && (south..=north).contains(&lat) && inside(self.ring, lon, lat)
    }
}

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
    BORDERS.iter().find(|b| b.holds(lon, lat)).map(|b| b.country)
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

#[cfg(test)]
mod outline_tests {
    use super::*;

    /// Towns on both sides of the borders, and on the coasts the outlines follow.
    #[test]
    fn towns_are_in_their_own_country() {
        let towns: &[(&str, f64, f64, Option<&str>)] = &[
            ("McAllen", -98.230, 26.203, Some("us")),
            ("Reynosa", -98.280, 26.075, None),
            ("Edinburg", -98.163, 26.302, Some("us")),
            ("Harlingen", -97.696, 26.191, Some("us")),
            ("Brownsville", -97.497, 25.902, Some("us")),
            ("Matamoros", -97.504, 25.869, None),
            ("Rio Grande City", -98.820, 26.380, Some("us")),
            ("Camargo", -98.834, 26.316, None),
            ("Laredo", -99.507, 27.506, Some("us")),
            ("Nuevo Laredo", -99.507, 27.476, None),
            ("Eagle Pass", -100.499, 28.709, Some("us")),
            ("Piedras Negras", -100.523, 28.700, None),
            ("Del Rio", -100.896, 29.363, Some("us")),
            ("Ciudad Acuna", -100.932, 29.317, None),
            ("Presidio", -104.372, 29.561, Some("us")),
            ("Ojinaga", -104.416, 29.545, None),
            ("El Paso", -106.487, 31.759, Some("us")),
            ("Ciudad Juarez", -106.487, 31.739, None),
            ("Columbus NM", -107.638, 31.828, Some("us")),
            ("Puerto Palomas", -107.636, 31.779, None),
            ("Douglas", -109.545, 31.345, Some("us")),
            ("Agua Prieta", -109.549, 31.325, None),
            ("Nogales AZ", -110.934, 31.340, Some("us")),
            ("Nogales Sonora", -110.942, 31.310, None),
            ("Yuma", -114.624, 32.693, Some("us")),
            ("San Luis Rio Colorado", -114.772, 32.456, None),
            ("Calexico", -115.499, 32.679, Some("us")),
            ("Mexicali", -115.468, 32.624, None),
            ("Tecate", -116.626, 32.567, None),
            ("San Ysidro", -117.043, 32.555, Some("us")),
            ("Tijuana", -117.038, 32.533, None),
            ("Santa Maria", -120.436, 34.953, Some("us")),
            ("Lompoc", -120.458, 34.639, Some("us")),
            ("San Luis Obispo", -120.660, 35.283, Some("us")),
            ("Morro Bay", -120.850, 35.366, Some("us")),
            ("Pismo Beach", -120.641, 35.143, Some("us")),
            ("Monterey", -121.895, 36.600, Some("us")),
            ("Los Angeles", -118.244, 34.052, Some("us")),
            ("Neah Bay", -124.625, 48.368, Some("us")),
            ("Port Angeles", -123.431, 48.118, Some("us")),
            ("Friday Harbor", -123.017, 48.535, Some("us")),
            ("Victoria", -123.366, 48.428, None),
            ("Sidney BC", -123.399, 48.650, None),
            ("International Falls", -93.411, 48.595, Some("us")),
            ("Fort Frances", -93.400, 48.615, None),
            ("Baudette", -94.600, 48.710, Some("us")),
            ("Rainy River", -94.567, 48.722, None),
            ("Grand Marais", -90.334, 47.750, Some("us")),
            ("Thunder Bay", -89.247, 48.382, None),
            ("Sault Ste. Marie MI", -84.345, 46.495, Some("us")),
            ("Sault Ste. Marie ON", -84.333, 46.520, None),
            ("Alpena", -83.433, 45.062, Some("us")),
            ("Harbor Beach", -82.651, 43.845, Some("us")),
            ("Port Huron", -82.430, 42.975, Some("us")),
            ("Sarnia", -82.404, 42.975, None),
            ("Wallaceburg", -82.388, 42.593, None),
            ("Detroit", -83.046, 42.332, Some("us")),
            ("Windsor", -83.036, 42.317, None),
            ("Amherstburg", -83.108, 42.101, None),
            ("Trenton MI", -83.178, 42.140, Some("us")),
            ("Leamington", -82.600, 42.053, None),
            ("Put-in-Bay", -82.820, 41.654, Some("us")),
            ("Buffalo", -78.878, 42.886, Some("us")),
            ("Fort Erie", -78.933, 42.906, None),
            ("Niagara Falls NY", -79.040, 43.094, Some("us")),
            ("Niagara Falls ON", -79.085, 43.090, None),
            ("Toronto", -79.383, 43.653, None),
            ("Kingston", -76.486, 44.231, None),
            ("Clayton NY", -76.086, 44.240, Some("us")),
            ("Gananoque", -76.163, 44.330, None),
            ("Ogdensburg", -75.486, 44.694, Some("us")),
            ("Prescott", -75.518, 44.713, None),
            ("Massena", -74.892, 44.928, Some("us")),
            ("Cornwall", -74.730, 45.022, None),
            ("Sherbrooke", -71.892, 45.400, None),
            ("Lac-Megantic", -70.884, 45.578, None),
            ("Jackman", -70.254, 45.624, Some("us")),
            ("Fort Kent", -68.589, 47.252, Some("us")),
            ("Clair", -68.600, 47.263, None),
            ("Madawaska", -68.332, 47.356, Some("us")),
            ("Edmundston", -68.325, 47.373, None),
            ("Grand Falls", -67.740, 47.047, None),
            ("Houlton", -67.840, 46.126, Some("us")),
            ("Calais", -67.278, 45.184, Some("us")),
            ("St. Stephen", -67.277, 45.200, None),
            ("Eastport", -66.990, 44.906, Some("us")),
            ("Grand Manan", -66.800, 44.700, None),
            ("Moncton", -64.778, 46.088, None),
            ("Skagway", -135.314, 59.458, Some("us")),
            ("Haines", -135.445, 59.236, Some("us")),
            ("Juneau", -134.420, 58.302, Some("us")),
            ("Sitka", -135.330, 57.053, Some("us")),
            ("Ketchikan", -131.646, 55.342, Some("us")),
            ("Yakutat", -139.727, 59.547, Some("us")),
            ("Hyder", -130.025, 55.917, Some("us")),
            ("Stewart", -129.990, 55.937, None),
            ("Prince Rupert", -130.320, 54.315, None),
            ("Atlin", -133.690, 59.578, None),
            ("Kilkeel", -5.997, 54.060, Some("gb")),
            ("Annalong", -5.897, 54.108, Some("gb")),
            ("Warrenpoint", -6.249, 54.099, Some("gb")),
            ("Omeath", -6.260, 54.088, None),
            ("Carlingford", -6.187, 54.042, None),
            ("Newry", -6.340, 54.176, Some("gb")),
            ("Dundalk", -6.402, 54.004, None),
            ("Crossmaglen", -6.608, 54.077, Some("gb")),
            ("Castleblayney", -6.737, 54.120, None),
            ("Keady", -6.702, 54.251, Some("gb")),
            ("Monaghan", -6.968, 54.249, None),
            ("Emyvale", -6.959, 54.339, None),
            ("Aughnacloy", -6.977, 54.415, Some("gb")),
            ("Rosslea", -7.175, 54.242, Some("gb")),
            ("Clones", -7.232, 54.180, None),
            ("Newtownbutler", -7.360, 54.190, Some("gb")),
            ("Belturbet", -7.447, 54.102, None),
            ("Belcoo", -7.869, 54.298, Some("gb")),
            ("Blacklion", -7.877, 54.290, None),
            ("Belleek", -8.090, 54.478, Some("gb")),
            ("Ballyshannon", -8.190, 54.501, None),
            ("Castlederg", -7.595, 54.708, Some("gb")),
            ("Strabane", -7.465, 54.827, Some("gb")),
            ("Lifford", -7.482, 54.834, None),
            ("Derry", -7.310, 54.997, Some("gb")),
            ("Muff", -7.270, 55.070, None),
            ("Greencastle", -6.983, 55.204, None),
            ("Port Charlotte", -6.378, 55.740, Some("gb")),
            ("Portnahaven", -6.507, 55.680, Some("gb")),
            ("Port Ellen", -6.190, 55.630, Some("gb")),
            ("Bristol", -2.588, 51.455, Some("gb")),
            ("Shrewsbury", -2.754, 52.708, Some("gb")),
            ("Penzance", -5.537, 50.119, Some("gb")),
            ("Lerwick", -1.145, 60.155, Some("gb")),
        ];
        let wrong: Vec<_> = towns.iter().filter(|t| country_at(t.1, t.2) != t.3).map(|t| t.0).collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
