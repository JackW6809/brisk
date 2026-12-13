//! iD fields that are more than a text box: Name with its translations
//! (`localized`), Wikidata with the item's label (`wikidata`), heights in
//! metres or feet and inches (`roadheight`), a colour swatch (`colour`)
//! and a link to the record an id points at (`identifier`).

use super::{text_width, Inspector};
use crate::osm::Tags;
use crate::presets::Field;
use eframe::egui::{self, Color32, RichText};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

impl Inspector {
    /// iD's Name field: the name, then its translations (`name:fr`…).
    pub(super) fn localized(&mut self, ui: &mut egui::Ui, id: &str, key: &str, f: &Field, out: &mut Tags) -> bool {
        let mut changed = self.text(ui, key, f.placeholder.as_deref().unwrap_or(""), out);
        let prefix = format!("{key}:");
        let mut langs: Vec<String> = out.keys().filter(|k| k.strip_prefix(&prefix).is_some_and(is_language)).cloned().collect();
        langs.sort();
        if langs.is_empty() {
            return changed;
        }
        egui::CollapsingHeader::new(RichText::new(format!("Translations ({})", langs.len())).small())
            .id_salt(("translations", id))
            .default_open(false)
            .show(ui, |ui| {
                let labels: Vec<String> = langs.iter().map(|k| language_name(&k[prefix.len()..])).collect();
                let label_w = labels.iter().map(|l| text_width(ui, l)).fold(0.0, f32::max) + ui.spacing().item_spacing.x;
                for (k, l) in langs.iter().zip(&labels) {
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(egui::vec2(label_w, ui.spacing().interact_size.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_min_width(label_w);
                            ui.label(RichText::new(l).small()).on_hover_text(k.as_str());
                        });
                        changed |= self.text(ui, k, "", out);
                    });
                }
            });
        changed
    }

    /// A colour: the box, with a swatch of the colour beside it.
    pub(super) fn colour(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let mut changed = false;
        let colour = out.get(key).and_then(|v| parse_colour(v));
        ui.horizontal(|ui| {
            let (r, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
            match colour {
                Some(c) => {
                    ui.painter().rect_filled(r, 3.0, c);
                    ui.painter().rect_stroke(r, 3.0, egui::Stroke::new(1.0_f32, ui.visuals().weak_text_color()), egui::StrokeKind::Inside);
                }
                None => {
                    ui.painter().rect_stroke(r, 3.0, egui::Stroke::new(1.0_f32, ui.visuals().weak_text_color()), egui::StrokeKind::Inside);
                }
            }
            resp.on_hover_text("A colour name or #rrggbb");
            changed = self.text(ui, key, f.placeholder.as_deref().unwrap_or(""), out);
        });
        changed
    }

    /// A height: the box, and the same height in the other unit under it.
    pub(super) fn roadheight(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let changed = self.text(ui, key, f.placeholder.as_deref().unwrap_or("4.5 or 14'9\""), out);
        if let Some(other) = out.get(key).and_then(|v| other_unit(v)) {
            ui.small(RichText::new(other).weak());
        }
        changed
    }

    /// An id: the box, and a link to its record where iD has one.
    pub(super) fn identifier(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let mut changed = false;
        let url = out.get(key).and_then(|v| identifier_url(key, v));
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(url) = &url {
                    ui.hyperlink_to("↗", url).on_hover_text(url.as_str());
                }
                changed = self.text(ui, key, f.placeholder.as_deref().unwrap_or(""), out);
            });
        });
        changed
    }

    /// iD's Wikidata field: the Q id, and the item's label and description
    /// (looked up on Wikidata, on OSM only) with a link to it.
    pub(super) fn wikidata(&mut self, ui: &mut egui::Ui, key: &str, f: &Field, out: &mut Tags) -> bool {
        let changed = self.text(ui, key, f.placeholder.as_deref().unwrap_or("Q…"), out);
        let Some(q) = out.get(key).map(|v| v.trim().to_string()).filter(|v| is_qid(v)) else { return changed };
        let osm = !self.taginfo_off && self.hide_tags.is_none();
        ui.horizontal_wrapped(|ui| {
            if osm {
                match wikidata_label(&q, ui.ctx()) {
                    Lookup::Found(label, desc) => {
                        ui.label(RichText::new(label).strong());
                        if !desc.is_empty() {
                            ui.small(desc);
                        }
                    }
                    Lookup::Pending => {
                        ui.small(RichText::new("Looking up…").weak());
                    }
                    Lookup::Failed => {
                        ui.small(RichText::new("Not found on Wikidata").weak());
                    }
                }
            }
            ui.hyperlink_to(RichText::new("Wikidata ↗").small(), format!("https://www.wikidata.org/wiki/{q}"));
        });
        changed
    }
}

/// `fr`, `zh-Hant`, `sr-Latn`: a language code, not `name:etymology` or
/// `name:pronunciation`.
fn is_language(s: &str) -> bool {
    let mut parts = s.split('-');
    let first = parts.next().unwrap_or("");
    (2..=3).contains(&first.len()) && first.chars().all(|c| c.is_ascii_lowercase()) && parts.all(|p| (2..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// A few common languages by name; others by their code.
fn language_name(code: &str) -> String {
    let name = match code.split('-').next().unwrap_or(code) {
        "en" => "English",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "nl" => "Dutch",
        "pl" => "Polish",
        "ru" => "Russian",
        "uk" => "Ukrainian",
        "ar" => "Arabic",
        "he" => "Hebrew",
        "zh" => "Chinese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "cy" => "Welsh",
        "ga" => "Irish",
        "gd" => "Scottish Gaelic",
        "hi" => "Hindi",
        "tr" => "Turkish",
        "el" => "Greek",
        "sv" => "Swedish",
        "da" => "Danish",
        "nb" | "no" => "Norwegian",
        "fi" => "Finnish",
        _ => return code.to_string(),
    };
    if code.contains('-') {
        format!("{name} ({code})")
    } else {
        name.to_string()
    }
}

/// `#rgb`, `#rrggbb` or a CSS colour name iD's colour field offers.
fn parse_colour(v: &str) -> Option<Color32> {
    let v = v.trim().to_lowercase();
    if let Some(hex) = v.strip_prefix('#') {
        // Hex digits only, so the slices below never split a character.
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let n = |s: &str| u8::from_str_radix(s, 16).ok();
        return match hex.len() {
            3 => {
                let d: Vec<u8> = hex.chars().map(|c| c.to_digit(16).map(|x| x as u8 * 17)).collect::<Option<_>>()?;
                Some(Color32::from_rgb(d[0], d[1], d[2]))
            }
            6 => Some(Color32::from_rgb(n(&hex[0..2])?, n(&hex[2..4])?, n(&hex[4..6])?)),
            _ => None,
        };
    }
    let rgb = match v.as_str() {
        "black" => 0x000000,
        "white" => 0xffffff,
        "grey" | "gray" => 0x808080,
        "silver" => 0xc0c0c0,
        "red" => 0xff0000,
        "maroon" => 0x800000,
        "orange" => 0xffa500,
        "yellow" => 0xffff00,
        "gold" => 0xffd700,
        "olive" => 0x808000,
        "lime" => 0x00ff00,
        "green" => 0x008000,
        "teal" => 0x008080,
        "cyan" | "aqua" => 0x00ffff,
        "blue" => 0x0000ff,
        "navy" => 0x000080,
        "purple" => 0x800080,
        "magenta" | "fuchsia" => 0xff00ff,
        "pink" => 0xffc0cb,
        "brown" => 0xa52a2a,
        "beige" => 0xf5f5dc,
        "tan" => 0xd2b48c,
        _ => return None,
    };
    Some(Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8))
}

/// "4.5" or "4.5 m" -> "= 14′ 9″"; "14'9\"" -> "= 4.50 m".
fn other_unit(v: &str) -> Option<String> {
    let v = v.trim();
    if let Some((ft, rest)) = v.split_once('\'') {
        let ft: f64 = ft.trim().parse().ok()?;
        let inch_text = rest.trim().trim_end_matches('"').trim();
        let inch: f64 = if inch_text.is_empty() { 0.0 } else { inch_text.parse().ok()? };
        return Some(format!("= {:.2} m", (ft * 12.0 + inch) * 0.0254));
    }
    let m: f64 = v.trim_end_matches('m').trim().parse().ok()?;
    let inches = (m / 0.0254).round() as i64;
    Some(format!("= {}′ {}″", inches / 12, inches % 12))
}

fn identifier_url(key: &str, v: &str) -> Option<String> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    if v.starts_with("https://") || v.starts_with("http://") {
        return Some(v.to_string());
    }
    let enc = |s: &str| s.replace(' ', "_");
    let url = match key {
        "mapillary" => format!("https://www.mapillary.com/app/?pKey={v}&focus=photo"),
        "panoramax" => format!("https://api.panoramax.xyz/#focus=pic&pic={v}"),
        "wikimedia_commons" => format!("https://commons.wikimedia.org/wiki/{}", enc(v)),
        "fhrs:id" => format!("https://ratings.food.gov.uk/business/{v}"),
        "ref:edubase" => format!("https://get-information-schools.service.gov.uk/Establishments/Establishment/Details/{v}"),
        "gnis:feature_id" => format!("https://edits.nationalmap.gov/apps/gaz-domestic/public/summary/{v}"),
        "contact:facebook" => format!("https://www.facebook.com/{v}"),
        "contact:instagram" => format!("https://www.instagram.com/{}", v.trim_start_matches('@')),
        _ => return None,
    };
    Some(url)
}

fn is_qid(v: &str) -> bool {
    v.len() > 1 && v.starts_with('Q') && v[1..].chars().all(|c| c.is_ascii_digit())
}

#[derive(Clone)]
enum Lookup {
    Pending,
    Found(String, String),
    Failed,
}

/// The English label and description of a Wikidata item, looked up once in
/// the background.
fn wikidata_label(q: &str, ctx: &egui::Context) -> Lookup {
    static CACHE: OnceLock<Mutex<HashMap<String, Lookup>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(l) = cache.lock().unwrap().get(q) {
        return l.clone();
    }
    cache.lock().unwrap().insert(q.to_string(), Lookup::Pending);
    let (q, ctx) = (q.to_string(), ctx.clone());
    std::thread::spawn(move || {
        let got = (|| -> Option<(String, String)> {
            let agent = crate::http::agent(std::time::Duration::from_secs(10));
            let resp = agent
                .get("https://www.wikidata.org/w/api.php")
                .query("action", "wbgetentities")
                .query("ids", &q)
                .query("props", "labels|descriptions")
                .query("languages", "en")
                .query("format", "json")
                .call()
                .ok()?;
            let v: serde_json::Value = crate::http::read_json(resp).ok()?;
            let e = v.get("entities")?.get(&q)?;
            let text = |k: &str| e.get(k).and_then(|x| x.get("en")).and_then(|x| x.get("value")).and_then(|x| x.as_str()).map(str::to_string);
            Some((text("labels")?, text("descriptions").unwrap_or_default()))
        })();
        let l = got.map_or(Lookup::Failed, |(a, b)| Lookup::Found(a, b));
        CACHE.get_or_init(Default::default).lock().unwrap().insert(q, l);
        crate::pacing::wake(&ctx);
    });
    Lookup::Pending
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translations_colours_heights_and_links() {
        assert!(is_language("fr") && is_language("zh-Hant") && is_language("sr-Latn"));
        assert!(!is_language("etymology") && !is_language("pronunciation"));
        assert_eq!(language_name("cy"), "Welsh");
        assert_eq!(parse_colour("#f00"), Some(Color32::from_rgb(255, 0, 0)));
        assert_eq!(parse_colour("Navy"), Some(Color32::from_rgb(0, 0, 0x80)));
        assert_eq!(parse_colour("tartan"), None);
        assert_eq!(parse_colour("#aéabc"), None, "not hex: no panic");
        assert_eq!(other_unit("4.5").as_deref(), Some("= 14′ 9″"));
        assert_eq!(other_unit("14'9\"").as_deref(), Some("= 4.50 m"));
        assert_eq!(other_unit("default"), None);
        assert_eq!(identifier_url("fhrs:id", "123").as_deref(), Some("https://ratings.food.gov.uk/business/123"));
        assert_eq!(identifier_url("ref:vatin", "GB1"), None);
        assert!(is_qid("Q42") && !is_qid("Q") && !is_qid("42"));
    }
}
