//! Helpers for showing tags nicely: checking and colouring the Text view's
//! "key=value" lines, and reading a JSON value as a short summary or a
//! pretty-printed, coloured tree.

use eframe::egui::{self, text::LayoutJob, Color32, FontId, Stroke, TextFormat};
use serde_json::Value;
use std::borrow::Cow;

/// Why a "key=value" line is not a tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineError {
    NoEquals,
    Empty,
    TooLong,
}

impl LineError {
    pub fn reason(self, limit: Option<usize>) -> String {
        match (self, limit) {
            (LineError::NoEquals, _) => "no =".into(),
            (LineError::Empty, _) => "empty key or value".into(),
            (LineError::TooLong, Some(n)) => format!("key or value over {n} characters"),
            (LineError::TooLong, None) => "too long".into(),
        }
    }
}

/// A key or value as read: one written as a JSON string (quotes at both
/// ends) is decoded, anything else is taken as typed.
pub fn unquote(s: &str) -> Cow<'_, str> {
    match s.starts_with('"').then(|| serde_json::from_str::<String>(s).ok()).flatten() {
        Some(x) => Cow::Owned(x),
        None => Cow::Borrowed(s),
    }
}

/// Splits a line at its "=", passing over one inside a quoted key.
fn split_line(line: &str) -> Option<(&str, &str)> {
    if line.starts_with('"') {
        let mut strings = serde_json::Deserializer::from_str(line).into_iter::<String>();
        if matches!(strings.next(), Some(Ok(_))) {
            let (k, rest) = line.split_at(strings.byte_offset());
            if let Some(v) = rest.trim_start().strip_prefix('=') {
                return Some((k, v));
            }
        }
    }
    line.split_once('=')
}

/// Splits a line into its trimmed key and value as written (see
/// [`unquote`]), or says what is wrong.
/// `limit` is the longest key or value in characters (None: no limit).
pub fn check_line(line: &str, limit: Option<usize>) -> Result<(&str, &str), LineError> {
    let Some((k, v)) = split_line(line.trim()) else { return Err(LineError::NoEquals) };
    let (k, v) = (k.trim(), v.trim());
    let (key, value) = (unquote(k), unquote(v));
    if key.is_empty() || value.is_empty() {
        return Err(LineError::Empty);
    }
    if limit.is_some_and(|n| key.chars().count() > n || value.chars().count() > n) {
        return Err(LineError::TooLong);
    }
    Ok((k, v))
}

/// The message under the Text view for a bad line, short enough for the panel.
pub fn bad_line_message(line: &str, limit: Option<usize>) -> String {
    let err = check_line(line, limit).err().unwrap_or(LineError::NoEquals);
    let head: String = match line.trim().split_once('=') {
        Some((k, _)) => format!("{}=…", k.trim()),
        None => line.trim().to_string(),
    };
    let head: String = if head.chars().count() > 40 { head.chars().take(39).collect::<String>() + "…" } else { head };
    format!("bad line: {head} ({})", err.reason(limit))
}

/// A kind of piece of JSON text, for colouring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Plain,
    Str,
    Key,
    Num,
    Punct,
}

/// Splits JSON text (valid or not) into coloured pieces: (start, end, kind)
/// as byte offsets, covering the whole text.
pub fn json_spans(s: &str) -> Vec<(usize, usize, Tok)> {
    let mut out: Vec<(usize, usize, Tok)> = Vec::new();
    let mut push = |a: usize, b: usize, t: Tok| match out.last_mut() {
        Some(l) if l.2 == t && l.1 == a && t != Tok::Punct => l.1 = b,
        _ => out.push((a, b, t)),
    };
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (a, c) = chars[i];
        if c == '"' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].1 != '"' {
                j += if chars[j].1 == '\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(chars.len());
            let b = chars.get(end).map_or(s.len(), |x| x.0);
            let next = chars[end.min(chars.len())..].iter().map(|x| x.1).find(|c| !c.is_whitespace());
            push(a, b, if next == Some(':') { Tok::Key } else { Tok::Str });
            i = end;
        } else if matches!(c, '{' | '}' | '[' | ']' | ',' | ':') {
            push(a, a + c.len_utf8(), Tok::Punct);
            i += 1;
        } else if c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.') {
            let mut j = i;
            while j < chars.len() && (chars[j].1.is_ascii_alphanumeric() || matches!(chars[j].1, '-' | '+' | '.')) {
                j += 1;
            }
            let b = chars.get(j).map_or(s.len(), |x| x.0);
            push(a, b, Tok::Num);
            i = j;
        } else {
            push(a, a + c.len_utf8(), Tok::Plain);
            i += 1;
        }
    }
    out
}

/// The value as JSON, when it is an object or an array.
pub fn parse_json(v: &str) -> Option<Value> {
    let t = v.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    serde_json::from_str::<Value>(t).ok().filter(|v| v.is_object() || v.is_array())
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some("null".into()),
        _ => None,
    }
}

fn walk(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Array(a) => {
            let items: Vec<String> = a.iter().filter_map(scalar).collect();
            if items.len() == a.len() {
                if !items.is_empty() {
                    out.push(items.join(", "));
                }
            } else {
                a.iter().for_each(|x| walk(x, out));
            }
        }
        Value::Object(m) => {
            // {"name": X, "value": Y} reads as "X: Y".
            if let (Some(n), Some(val)) = (m.get("name").and_then(scalar), m.get("value").and_then(scalar)) {
                out.push(format!("{n}: {val}"));
                return;
            }
            for (k, x) in m {
                // "name" next to "properties" is only a wrapper's label.
                if k == "name" && m.contains_key("properties") {
                    continue;
                }
                match x {
                    Value::Array(a) if a.iter().all(|e| scalar(e).is_some()) && !a.is_empty() => {
                        out.push(format!("{k}: {}", a.iter().filter_map(scalar).collect::<Vec<_>>().join(", ")));
                    }
                    _ => match scalar(x) {
                        Some(s) => out.push(format!("{k}: {s}")),
                        None => walk(x, out),
                    },
                }
            }
        }
        _ => out.extend(scalar(v)),
    }
}

/// A one-line reading of a JSON value: its leaf pairs, joined with "; ".
pub fn summary(v: &Value) -> String {
    let mut parts = Vec::new();
    walk(v, &mut parts);
    parts.join("; ")
}

/// The JSON text indented, one leaf per line.
pub fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

struct Palette {
    key: Color32,
    eq: Color32,
    plain: Color32,
    string: Color32,
    json_key: Color32,
    num: Color32,
    punct: Color32,
    bad: Color32,
}

fn palette(ui: &egui::Ui) -> Palette {
    let v = ui.visuals();
    let dark = v.dark_mode;
    Palette {
        key: v.hyperlink_color,
        eq: v.weak_text_color(),
        plain: v.text_color(),
        string: v.warn_fg_color,
        json_key: v.hyperlink_color.lerp_to_gamma(v.text_color(), 0.5),
        num: if dark { Color32::from_rgb(130, 200, 130) } else { Color32::from_rgb(20, 120, 40) },
        punct: v.weak_text_color(),
        bad: v.error_fg_color,
    }
}

fn tok_colour(p: &Palette, t: Tok) -> Color32 {
    match t {
        Tok::Plain => p.plain,
        Tok::Str => p.string,
        Tok::Key => p.json_key,
        Tok::Num => p.num,
        Tok::Punct => p.punct,
    }
}

fn add_json(job: &mut LayoutJob, p: &Palette, font: &FontId, s: &str) {
    for (a, b, t) in json_spans(s) {
        job.append(&s[a..b], 0.0, TextFormat::simple(font.clone(), tok_colour(p, t)));
    }
}

/// The Text view's lines coloured: keys, a dimmed "=", JSON values by
/// part, and bad lines underlined in red.
pub fn highlight(ui: &egui::Ui, text: &str, limit: Option<usize>, wrap_width: f32) -> LayoutJob {
    let p = palette(ui);
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap_width;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let tail = &line[body.len()..];
        if body.trim().is_empty() {
            job.append(line, 0.0, TextFormat::simple(font.clone(), p.plain));
            continue;
        }
        if check_line(body, limit).is_err() {
            let f = TextFormat { underline: Stroke::new(1.0_f32, p.bad), ..TextFormat::simple(font.clone(), p.bad) };
            job.append(body, 0.0, f);
        } else {
            let eq = body.find('=').unwrap_or(0);
            job.append(&body[..eq], 0.0, TextFormat::simple(font.clone(), p.key));
            job.append("=", 0.0, TextFormat::simple(font.clone(), p.eq));
            let v = &body[eq + 1..];
            if parse_json(v).is_some() {
                add_json(&mut job, &p, &font, v);
            } else {
                job.append(v, 0.0, TextFormat::simple(font.clone(), p.plain));
            }
        }
        job.append(tail, 0.0, TextFormat::simple(font.clone(), p.plain));
    }
    job
}

/// Pretty-printed, coloured JSON for the List view's expanded row.
pub fn json_tree(ui: &egui::Ui, v: &Value) -> LayoutJob {
    let p = palette(ui);
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.wrap.max_width = ui.available_width();
    add_json(&mut job, &p, &font, &pretty(v));
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    const NESTED: &str = r#"{"name":"Sign","properties":[{"name":"Sign:1","properties":[{"name":"Class","value":2},{"name":"Shape","value":7}],"text":{"en":[{"Label":{"Lang":"en","Text":"B12"}}]}}]}"#;

    #[test]
    fn lines_are_classified() {
        assert_eq!(check_line(" a = b ", Some(255)), Ok(("a", "b")));
        assert_eq!(check_line("a=b=c", None), Ok(("a", "b=c")));
        assert_eq!(check_line("abc", None), Err(LineError::NoEquals));
        assert_eq!(check_line("=b", None), Err(LineError::Empty));
        assert_eq!(check_line("a=", None), Err(LineError::Empty));
        let long = "x".repeat(300);
        assert_eq!(check_line(&format!("a={long}"), Some(255)), Err(LineError::TooLong));
        assert!(check_line(&format!("a={long}"), None).is_ok());
    }

    #[test]
    fn bad_line_message_is_short() {
        let long = "x".repeat(300);
        let m = bad_line_message(&format!("signs={long}"), Some(255));
        assert_eq!(m, "bad line: signs=… (key or value over 255 characters)");
        assert_eq!(bad_line_message("oops", None), "bad line: oops (no =)");
    }

    #[test]
    fn json_is_found_only_for_objects_and_arrays() {
        assert!(parse_json(NESTED).is_some());
        assert!(parse_json(r#"[{"a":1}]"#).is_some());
        assert!(parse_json("SecondaryRoad").is_none());
        assert!(parse_json("12").is_none());
        assert!(parse_json("{broken").is_none());
    }

    #[test]
    fn summary_flattens_pairs() {
        let v = parse_json(NESTED).unwrap();
        assert_eq!(summary(&v), "Class: 2; Shape: 7; Lang: en; Text: B12");
        let v = parse_json(r#"[{"side":"left","vehicles":["car","taxi"]}]"#).unwrap();
        // Keys come out sorted (no preserve_order).
        assert_eq!(summary(&v), "side: left; vehicles: car, taxi");
        assert_eq!(summary(&parse_json(r#"["a","b"]"#).unwrap()), "a, b");
    }

    #[test]
    fn spans_cover_the_text() {
        let s = r#"{"a": "x", "n": 12, "t": true}"#;
        let spans = json_spans(s);
        assert_eq!(spans.first().map(|x| x.0), Some(0));
        assert_eq!(spans.last().map(|x| x.1), Some(s.len()));
        assert!(spans.windows(2).all(|w| w[0].1 == w[1].0));
        let kind = |t: &str| spans.iter().find(|x| &s[x.0..x.1] == t).map(|x| x.2);
        assert_eq!(kind("\"a\""), Some(Tok::Key));
        assert_eq!(kind("\"x\""), Some(Tok::Str));
        assert_eq!(kind("12"), Some(Tok::Num));
        assert_eq!(kind("true"), Some(Tok::Num));
        assert_eq!(kind("{"), Some(Tok::Punct));
    }
}
