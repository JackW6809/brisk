//! Imagery sources the user adds themselves: checking one, and reading and
//! writing them in imagery.json (a JSON list of {name, url, max_zoom},
//! plus optional "headers"). The Background pane edits this list; the file
//! can still be written by hand.

use crate::tiles::Source;
use std::path::Path;

/// The highest max zoom a source can be given.
pub const MAX_ZOOM: u32 = 24;

/// What a tile URL template may contain, besides plain text.
const PLACEHOLDERS: [&str; 9] = ["z", "zoom", "x", "y", "-y", "u", "width", "height", "bbox-epsg-3857"];

/// Checks a tile URL template: http(s), only known placeholders, and
/// enough of them to name a tile ({z} {x} and {y} or {-y}; or {u}, the
/// Bing quadkey, alone; or a WMS {bbox-epsg-3857}).
pub fn check_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Enter the tile URL.".into());
    }
    let lower = url.to_ascii_lowercase();
    let host = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    // A server name may itself start with {switch:a,b,c}.
    if host.is_none_or(|h| h.is_empty() || h.starts_with('/') || (h.starts_with('{') && !h.starts_with("{switch:"))) {
        return Err("The URL must start with http:// or https:// and a server name.".into());
    }
    if url.chars().any(char::is_whitespace) {
        return Err("The URL can't contain spaces.".into());
    }
    let mut found: Vec<&str> = Vec::new();
    let mut rest = url;
    while let Some(a) = rest.find(['{', '}']) {
        if rest.as_bytes()[a] == b'}' {
            return Err("A } has no { before it.".into());
        }
        let Some(len) = rest[a..].find('}') else { return Err("A { is never closed with }.".into()) };
        let inner = &rest[a + 1..a + len];
        if let Some(opts) = inner.strip_prefix("switch:") {
            if opts.split(',').any(str::is_empty) {
                return Err("{switch:a,b,c} needs a name between each comma.".into());
            }
        } else if PLACEHOLDERS.contains(&inner) {
            found.push(inner);
        } else {
            return Err(format!("{{{inner}}} isn't a placeholder Brisk knows. Use {{z}} {{x}} {{y}} {{-y}} {{u}} or {{switch:a,b,c}}."));
        }
        rest = &rest[a + len + 1..];
    }
    if rest.contains('}') {
        return Err("A } has no { before it.".into());
    }
    let has = |p: &str| found.contains(&p);
    let tile = has("bbox-epsg-3857") || has("u") || ((has("z") || has("zoom")) && has("x") && (has("y") || has("-y")));
    if !tile {
        return Err("The URL needs {z}, {x} and {y} (or {-y}), or {u} for a quadkey.".into());
    }
    Ok(())
}

/// Checks a name, URL and max zoom for a new or edited source. `taken` are
/// the other sources' names; a name is unique whatever its case. Returns
/// the source to keep (trimmed). Headers are the caller's to set.
pub fn check(name: &str, url: &str, max_zoom: u32, taken: &[&str]) -> Result<Source, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a name.".into());
    }
    if taken.iter().any(|t| t.trim().eq_ignore_ascii_case(name)) {
        return Err(format!("There is already imagery called \"{name}\"."));
    }
    check_url(url)?;
    if !(1..=MAX_ZOOM).contains(&max_zoom) {
        return Err(format!("The max zoom must be between 1 and {MAX_ZOOM}."));
    }
    Ok(Source { name: name.into(), url: url.trim().into(), max_zoom, headers: Vec::new(), auth: None })
}

/// Reads the sources in imagery.json. A missing file is an empty list.
pub fn load(path: &Path) -> Result<Vec<Source>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes the sources to imagery.json, readable only by you. `expected`
/// is what Brisk last read there: if the file now holds something else
/// (edited by hand, or by another Brisk), it is left alone rather than
/// losing those changes. So is a file that can't be read.
pub fn save(path: &Path, expected: &[Source], sources: &[Source]) -> Result<(), String> {
    let now = load(path).map_err(|e| format!("Not saved, as the file can't be read ({e}). Fix or remove it first."))?;
    let as_json = |l: &[Source]| serde_json::to_value(l).map_err(|e| e.to_string());
    if as_json(&now)? != as_json(expected)? {
        return Err(format!("Not saved: {} was changed outside this window. Restart Brisk to load it, then try again.", path.display()));
    }
    let text = serde_json::to_string_pretty(sources).map_err(|e| e.to_string())? + "\n";
    // Readable only by you: sources may carry login headers.
    crate::cookie_session::write_private(path, text.as_bytes(), "json.tmp").map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("brisk-imagery-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn urls() {
        assert!(check_url("https://tile.example.com/{z}/{x}/{y}.png").is_ok());
        assert!(check_url("  http://a/{zoom}/{x}/{-y}  ").is_ok());
        assert!(check_url("https://ecn.t{switch:0,1,2,3}.example.com/a{u}.jpeg?g=1").is_ok());
        assert!(check_url("https://wms.example.com/?bbox={bbox-epsg-3857}&width={width}&height={height}").is_ok());
        assert!(check_url("").is_err());
        assert!(check_url("ftp://a/{z}/{x}/{y}").is_err());
        assert!(check_url("tile.example.com/{z}/{x}/{y}").is_err());
        assert!(check_url("https:///{z}/{x}/{y}").is_err());
        assert!(check_url("https://{switch:a,b,c}.tile.example.org/{z}/{x}/{y}.png").is_ok());
        assert!(check_url("https://{z}/{x}/{y}").is_err());
        assert!(check_url("https://a/{z}/{x}").is_err());
        assert!(check_url("https://a/{x}/{y}").is_err());
        assert!(check_url("https://a/{z}/{x}/{y}/{q}").is_err());
        assert!(check_url("https://a/{z}/{x}/{y").is_err());
        assert!(check_url("https://a/{z}/{x}/{y}}").is_err());
        assert!(check_url("https://a/{switch:a,,b}/{z}/{x}/{y}").is_err());
        assert!(check_url("https://a/{z}/{x} {y}").is_err());
    }

    #[test]
    fn names_and_zoom() {
        let ok = check("  Mine ", " https://a/{z}/{x}/{y} ", 18, &["Other"]).unwrap();
        assert_eq!((ok.name.as_str(), ok.url.as_str(), ok.max_zoom), ("Mine", "https://a/{z}/{x}/{y}", 18));
        assert!(check("", "https://a/{z}/{x}/{y}", 18, &[]).is_err());
        assert!(check("  ", "https://a/{z}/{x}/{y}", 18, &[]).is_err());
        assert!(check("bing maps aerial", "https://a/{z}/{x}/{y}", 18, &["Bing Maps Aerial"]).is_err());
        assert!(check("Mine", "https://a/{z}/{x}/{y}", 0, &[]).is_err());
        assert!(check("Mine", "https://a/{z}/{x}/{y}", MAX_ZOOM + 1, &[]).is_err());
    }

    #[test]
    fn saved_and_loaded_again() {
        let d = dir("roundtrip");
        let path = d.join("imagery.json");
        assert!(load(&path).unwrap().is_empty());
        let mut a = check("A", "https://a/{z}/{x}/{y}.png", 17, &[]).unwrap();
        a.headers = vec![("Cookie".into(), "k=v".into())];
        let b = check("B", "https://b/{z}/{x}/{-y}.jpg", 20, &[]).unwrap();
        save(&path, &[], &[a, b]).unwrap();
        let back = load(&path).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!((back[0].name.as_str(), back[0].max_zoom), ("A", 17));
        assert_eq!(back[0].headers, vec![("Cookie".to_string(), "k=v".to_string())]);
        assert_eq!((back[1].url.as_str(), back[1].max_zoom), ("https://b/{z}/{x}/{-y}.jpg", 20));
        // Hand-written files (no max_zoom, no headers) still load.
        std::fs::write(&path, r#"[{"name": "Hand", "url": "https://h/{z}/{x}/{y}"}]"#).unwrap();
        let hand = load(&path).unwrap();
        assert_eq!((hand[0].max_zoom, hand[0].headers.len()), (19, 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("private");
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("imagery.json");
        std::fs::write(&path, "[]").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        save(&path, &[], &[check("A", "https://a/{z}/{x}/{y}", 17, &[]).unwrap()]).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn changes_made_elsewhere_are_kept() {
        let d = dir("elsewhere");
        let path = d.join("imagery.json");
        let a = check("A", "https://a/{z}/{x}/{y}", 17, &[]).unwrap();
        let b = check("B", "https://b/{z}/{x}/{y}", 17, &[]).unwrap();
        // Another window added A after this one read an empty file.
        save(&path, &[], &[a.clone()]).unwrap();
        assert!(save(&path, &[], &[b.clone()]).is_err());
        assert_eq!(load(&path).unwrap()[0].name, "A");
        // Knowing about A, the save goes ahead.
        save(&path, &[a.clone()], &[a, b]).unwrap();
        assert_eq!(load(&path).unwrap().len(), 2);
        // A hand-written file (defaults left out) matches what was read from it.
        std::fs::write(&path, r#"[{"name": "Hand", "url": "https://h/{z}/{x}/{y}"}]"#).unwrap();
        let read = load(&path).unwrap();
        save(&path, &read, &[]).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unreadable_file_is_not_overwritten() {
        let d = dir("broken");
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("imagery.json");
        std::fs::write(&path, "[ not json").unwrap();
        let a = check("A", "https://a/{z}/{x}/{y}", 17, &[]).unwrap();
        assert!(save(&path, &[], &[a]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[ not json");
        let _ = std::fs::remove_dir_all(&d);
    }
}
