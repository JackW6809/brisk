//! Dates and times the way this computer shows them: day/month order, the
//! separator and the 12- or 24-hour clock come from the system's region
//! settings (macOS: the region, "24-hour time" and any custom short date
//! format; Windows: the region; elsewhere LC_TIME / LANG). Typed dates are read in that format,
//! and "YYYY-MM-DD HH:MM" is always understood too.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Dmy,
    Mdy,
    Ymd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub order: Order,
    pub sep: char,
    pub h12: bool,
    /// "AM"/"PM" rather than "am"/"pm".
    pub upper: bool,
}

impl Style {
    /// "YYYY-MM-DD HH:MM", 24-hour.
    pub const ISO: Style = Style { order: Order::Ymd, sep: '-', h12: false, upper: false };

    /// The style a locale name ("en_GB", "en-US", "de_DE.UTF-8") implies.
    pub fn for_locale(locale: &str) -> Style {
        let (name, extra) = locale.split_once('@').unwrap_or((locale, ""));
        let l = name.split('.').next().unwrap_or("").replace('-', "_");
        let mut parts = l.split('_');
        let lang = parts.next().unwrap_or("").to_ascii_lowercase();
        // macOS adds "@rg=gbzzzz" when the region isn't the language's own.
        let set_apart = extra.split(';').find_map(|k| k.strip_prefix("rg=")).and_then(|v| v.get(..2));
        let region = set_apart.or_else(|| parts.next_back()).unwrap_or("").to_ascii_uppercase();
        let order = if matches!(region.as_str(), "US" | "PH" | "FM" | "PW" | "MH") {
            Order::Mdy
        } else if matches!(lang.as_str(), "zh" | "ja" | "ko" | "hu" | "lt" | "mn") || (lang == "sv" && region == "SE") || region == "CA" {
            Order::Ymd
        } else {
            Order::Dmy
        };
        let sep = match (order, lang.as_str()) {
            (Order::Ymd, "zh" | "ja") => '/',
            (Order::Ymd, _) => '-',
            (_, "de" | "ru" | "pl" | "nb" | "nn" | "no" | "fi" | "cs" | "sk" | "tr" | "uk" | "ro" | "hr" | "sl" | "da" | "is" | "et" | "lv" | "be" | "bg" | "sr") => '.',
            (_, "nl") => '-',
            _ => '/',
        };
        let h12 = matches!(region.as_str(), "US" | "CA" | "AU" | "NZ" | "IN" | "PH" | "PK" | "EG" | "SA" | "MX" | "CO" | "KR" | "TW" | "MY")
            || lang == "ko";
        Style { order, sep, h12, upper: matches!(region.as_str(), "US" | "CA" | "PH") }
    }

    /// Applies an ICU short date pattern ("dd/MM/y", "M/d/yy", "y-MM-dd").
    // Only macOS reads a custom pattern from the system (and the tests).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    fn with_pattern(mut self, pattern: &str) -> Style {
        let pos = |c: char| pattern.find(c);
        if let (Some(d), Some(m), Some(y)) = (pos('d'), pos('M'), pos('y')) {
            self.order = if y < m && m < d {
                Order::Ymd
            } else if m < d {
                Order::Mdy
            } else {
                Order::Dmy
            };
            if let Some(s) = pattern.chars().find(|c| !c.is_alphanumeric() && *c != '\'' && *c != ' ') {
                self.sep = s;
            }
        }
        self
    }

    pub fn format(&self, y: i64, m: i64, d: i64, h: i64, mi: i64) -> String {
        let s = self.sep;
        let date = match self.order {
            Order::Dmy => format!("{d:02}{s}{m:02}{s}{y:04}"),
            Order::Mdy => format!("{m:02}{s}{d:02}{s}{y:04}"),
            Order::Ymd => format!("{y:04}{s}{m:02}{s}{d:02}"),
        };
        if self.h12 {
            let (hh, pm) = (if h % 12 == 0 { 12 } else { h % 12 }, h >= 12);
            let ap = match (pm, self.upper) {
                (false, false) => "am",
                (true, false) => "pm",
                (false, true) => "AM",
                (true, true) => "PM",
            };
            format!("{date} {hh}:{mi:02} {ap}")
        } else {
            format!("{date} {h:02}:{mi:02}")
        }
    }

    /// What to type, for hints and messages: "DD/MM/YYYY h:mm am".
    pub fn pattern(&self) -> String {
        let s = self.sep;
        let date = match self.order {
            Order::Dmy => format!("DD{s}MM{s}YYYY"),
            Order::Mdy => format!("MM{s}DD{s}YYYY"),
            Order::Ymd => format!("YYYY{s}MM{s}DD"),
        };
        if self.h12 {
            format!("{date} h:mm {}", if self.upper { "AM" } else { "am" })
        } else {
            format!("{date} HH:MM")
        }
    }

    /// Reads a typed date and time: this style, or YYYY-MM-DD (a 4-digit
    /// first number). The time may be 24-hour or have am/pm; none is
    /// midnight. Returns (year, month, day, hour, minute). Anything that could
    /// be read two ways is None: a wrong time does more harm than a refusal.
    pub fn parse(&self, text: &str) -> Option<(i64, i64, i64, i64, i64)> {
        let t = text.trim().to_ascii_lowercase();
        let split = t.find(|c: char| c.is_whitespace() || c == ',' || c == 't').unwrap_or(t.len());
        let (date, rest) = t.split_at(split);
        let nums: Vec<&str> = date.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).collect();
        if nums.len() != 3 {
            return None;
        }
        let (yi, mi, di) = match self.order {
            _ if nums[0].len() == 4 => (0, 1, 2),
            Order::Mdy => (2, 0, 1),
            Order::Dmy => (2, 1, 0),
            Order::Ymd => (0, 1, 2),
        };
        if !matches!(nums[yi].len(), 2 | 4) || nums[mi].len() > 2 || nums[di].len() > 2 {
            return None;
        }
        let n = |i: usize| nums[i].parse::<i64>().ok();
        let y = n(yi)? + if nums[yi].len() == 2 { 2000 } else { 0 };
        let (m, d) = (n(mi)?, n(di)?);
        let time = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == 't').trim();
        // Only am or pm may follow the digits, so a time zone isn't dropped.
        let (digits, suffix) = time.split_at(time.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(time.len()));
        let half = match suffix.replace('.', "").as_str() {
            "" => None,
            "am" | "a" => Some(false),
            "pm" | "p" => Some(true),
            _ => return None,
        };
        let (h, mi) = if time.is_empty() { (0, 0) } else { clock(digits.trim())? };
        let h = match half {
            Some(pm) if (1..=12).contains(&h) => h % 12 + if pm { 12 } else { 0 },
            Some(_) => return None,
            None => h,
        };
        if !(0..24).contains(&h) || !(0..60).contains(&mi) {
            return None;
        }
        parse_date(&format!("{y:04}-{m:02}-{d:02}"))?;
        Some((y, m, d, h, mi))
    }
}

/// Hour and minute from "17:45", "17.45", "1745", "545" or "17".
fn clock(text: &str) -> Option<(i64, i64)> {
    // A dot stands for the colon only right between two digits.
    if text.contains(" .") || text.contains(". ") {
        return None;
    }
    let parts: Vec<&str> = text.split([':', '.']).map(str::trim).collect();
    if !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let (h, mi) = match parts[..] {
        [h] if h.len() <= 2 => (h, "0"),
        [hm] if hm.len() <= 4 => hm.split_at(hm.len() - 2),
        // Seconds only when they are zero and so change nothing.
        [h, mi] | [h, mi, "00"] if h.len() <= 2 && mi.len() == 2 => (h, mi),
        _ => return None,
    };
    Some((h.parse().ok()?, mi.parse().ok()?))
}

/// This computer's style (read once). Unit tests use ISO, so their
/// expected strings don't depend on the machine running them.
pub fn system() -> Style {
    if cfg!(any(test, feature = "test-support")) {
        return Style::ISO;
    }
    static STYLE: OnceLock<Style> = OnceLock::new();
    *STYLE.get_or_init(read_system)
}

fn read_system() -> Style {
    if let Ok(v) = std::env::var("BRISK_DATE_LOCALE") {
        return Style::for_locale(&v);
    }
    #[cfg(target_os = "macos")]
    {
        let read = |key: &str| {
            std::process::Command::new("defaults")
                .args(["read", "-g", key])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        if let Some(locale) = read("AppleLocale") {
            let mut st = Style::for_locale(&locale);
            // A custom short date format, if one was set in System Settings.
            if let Some(fmts) = read("AppleICUDateFormatStrings") {
                if let Some(p) = fmts.lines().find(|l| l.trim_start().starts_with("1 =")).and_then(|l| l.split('"').nth(1)) {
                    st = st.with_pattern(p);
                }
            }
            if read("AppleICUForce12HourTime").as_deref() == Some("1") {
                st.h12 = true;
            }
            if read("AppleICUForce24HourTime").as_deref() == Some("1") {
                st.h12 = false;
            }
            return st;
        }
    }
    #[cfg(windows)]
    {
        if let Some(locale) = windows_locale() {
            return Style::for_locale(&locale);
        }
    }
    for k in ["LC_ALL", "LC_TIME", "LANG"] {
        if let Ok(v) = std::env::var(k) {
            if !v.is_empty() && v != "C" && v != "POSIX" {
                return Style::for_locale(&v);
            }
        }
    }
    Style::ISO
}

/// The locale name of the Windows user ("en-GB", "de-DE").
#[cfg(windows)]
fn windows_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH.
    let mut buf = [0u16; 85];
    // SAFETY: the buffer is as long as the length passed with it.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    // The count includes the closing zero.
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
}

// ------------------------------------------------------------ day counts

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Today as a day count since 1970-01-01 (UTC).
pub fn today() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64 / 86_400).unwrap_or(0)
}

/// Now, in Unix seconds.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Now, in Unix ms.
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The civil date (year, month, day) of a day count since 1970-01-01.
pub fn civil_date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Reads YYYY-MM-DD back into a day count.
pub fn parse_date(text: &str) -> Option<i64> {
    let mut it = text.trim().splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (it.next()??, it.next()??, it.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(2000..=2100).contains(&y) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    (civil_date(days) == (y, m, d)).then_some(days)
}

/// A time (seconds, already in the wanted zone) in this computer's date
/// format (see `system`).
pub fn time_text(t: i64) -> String {
    let (y, m, d) = civil_date(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    system().format(y, m, d, s / 3600, s / 60 % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uk_us_and_iso() {
        let gb = Style { h12: true, ..Style::for_locale("en_GB") };
        assert_eq!(gb.format(2026, 12, 15, 23, 59), "15/12/2026 11:59 pm");
        assert_eq!(gb.format(2026, 12, 9, 0, 0), "09/12/2026 12:00 am");
        assert_eq!(Style::for_locale("en_GB").format(2026, 12, 9, 9, 5), "09/12/2026 09:05");
        assert_eq!(Style::for_locale("en_US").format(2026, 12, 9, 13, 5), "12/09/2026 1:05 PM");
        assert_eq!(Style::for_locale("de_DE.UTF-8").format(2026, 12, 9, 13, 5), "09.12.2026 13:05");
        assert_eq!(Style::ISO.format(2026, 12, 9, 13, 5), "2026-12-09 13:05");
        assert_eq!(gb.pattern(), "DD/MM/YYYY h:mm am");

        // Round trips, and the other ways people type.
        for st in [gb, Style::for_locale("en_US"), Style::for_locale("de_DE"), Style::ISO] {
            assert_eq!(st.parse(&st.format(2026, 3, 4, 0, 30)), Some((2026, 3, 4, 0, 30)), "{st:?}");
            assert_eq!(st.parse(&st.format(2026, 3, 4, 12, 0)), Some((2026, 3, 4, 12, 0)), "{st:?}");
            assert_eq!(st.parse("2026-03-04 17:45"), Some((2026, 3, 4, 17, 45)));
        }
        assert_eq!(gb.parse("4/3/2026 5:45pm"), Some((2026, 3, 4, 17, 45)));
        assert_eq!(gb.parse("04/03/2026 17:45"), Some((2026, 3, 4, 17, 45)));
        assert_eq!(gb.parse("04/03/26"), Some((2026, 3, 4, 0, 0)));
        assert_eq!(gb.parse("31/02/2026 10:00"), None);
        assert_eq!(gb.parse("04/03/2026 13:00 pm"), None);
        assert_eq!(gb.parse("nonsense"), None);
    }

    #[test]
    fn custom_short_pattern() {
        let st = Style::for_locale("en_GB").with_pattern("y-MM-dd");
        assert_eq!(st.format(2026, 12, 9, 8, 0), "2026-12-09 08:00");
        let st = Style::for_locale("en_GB").with_pattern("d.M.yy");
        assert_eq!(st.order, Order::Dmy);
        assert_eq!(st.sep, '.');
    }
}

#[cfg(test)]
mod dates_tests {
    use super::*;

    #[test]
    fn a_dot_between_digits_is_a_colon() {
        let gb = Style::for_locale("en_GB");
        for t in ["09/12/2026 00.15", "09/12/2026 0.15", "09/12/2026 0015", "09/12/2026 015", "09/12/2026 00:15"] {
            assert_eq!(gb.parse(t), Some((2026, 12, 9, 0, 15)), "{t}");
        }
        for t in ["09/12/2026 9.30 a.m.", "09/12/2026 9.30a.m.", "09/12/2026 930am"] {
            assert_eq!(gb.parse(t), Some((2026, 12, 9, 9, 30)), "{t}");
        }
        for t in ["09/12/2026 5.45 p.m.", "09/12/2026 545 PM", "09/12/2026, 17.45", "09/12/2026 1745", "09/12/2026 17:45:00"] {
            assert_eq!(gb.parse(t), Some((2026, 12, 9, 17, 45)), "{t}");
        }
        assert_eq!(gb.parse("09/12/2026 0001"), Some((2026, 12, 9, 0, 1)));
        assert_eq!(gb.parse("09/12/2026 7"), Some((2026, 12, 9, 7, 0)));
    }

    #[test]
    fn a_time_that_is_not_certain_is_refused() {
        let gb = Style::for_locale("en_GB");
        for t in [
            "1.5", "7:5", "17:455", "17455", "2460", "1299", "975", "0.10.1", "9 . 30", "9..30", ".930", "930.",
            "10:00+02:00", "17:45Z", "17:45 utc", "17:45 bst", "17:45:30", "17:45 to 18:45", "+5:00", "5:+5", "13.00 pm", "pm",
        ] {
            assert_eq!(gb.parse(&format!("24/07/2026 {t}")), None, "{t}");
        }
        assert_eq!(gb.parse("2026-07-24T17:45:00Z"), None);
        // Dates: a year is two or four digits, a month and a day one or two.
        for t in ["04/03/6", "04/03/126", "004/03/2026", "2026-003-04"] {
            assert_eq!(gb.parse(t), None, "{t}");
        }
    }

    #[test]
    fn a_two_digit_year_comes_first_in_year_first_styles() {
        for l in ["ja_JP", "sv_SE", "hu_HU", "en_CA", "zh_CN"] {
            let st = Style::for_locale(l);
            assert_eq!(st.parse("26/12/09 10:00"), Some((2026, 12, 9, 10, 0)), "{l}");
            // The year last, in a year-first style: day or month first is anyone's guess.
            assert_eq!(st.parse("03/04/2026"), None, "{l}");
        }
        assert_eq!(Style::ISO.parse("26-12-31 18:00"), Some((2026, 12, 31, 18, 0)));
        assert_eq!(Style::for_locale("en_GB").parse("26-12-31 18:00"), Some((2031, 12, 26, 18, 0)));
    }

    #[test]
    fn the_region_set_apart_from_the_language() {
        let gb = Style::for_locale("en_GB");
        let us = Style::for_locale("en_US");
        assert_eq!(Style::for_locale("en_US@rg=gbzzzz"), gb);
        assert_eq!(Style::for_locale("en_GB@rg=uszzzz"), us);
        assert_eq!(Style::for_locale("en_GB@calendar=gregorian;rg=uszzzz"), us);
        assert_eq!(Style::for_locale("en_US@rg=gbzzzz").parse("03/04/2026"), Some((2026, 4, 3, 0, 0)));
        assert_eq!(Style::for_locale("en_US@calendar=gregorian"), us);
    }

    /// Every style Brisk knows writes a time, which is typed back as written
    /// and in the other ways people write it.
    #[test]
    fn every_style_reads_back_what_it_writes() {
        let locales = [
            "en_US", "en_GB", "en_CA", "fr_CA", "en_AU", "en_IN", "en_PH", "de_DE.UTF-8", "fr_FR", "es_MX", "nl_NL",
            "sv_SE", "ja_JP", "zh_CN", "ko_KR", "hu_HU", "lt_LT", "en_US@rg=gbzzzz", "en_GB@rg=uszzzz",
        ];
        let mut styles: Vec<Style> = locales.iter().map(|l| Style::for_locale(l)).collect();
        for order in [Order::Dmy, Order::Mdy, Order::Ymd] {
            for sep in ['/', '.', '-'] {
                for (h12, upper) in [(false, false), (true, false), (true, true)] {
                    styles.push(Style { order, sep, h12, upper });
                }
            }
        }
        let dates = [(2026, 1, 1), (2026, 3, 4), (2026, 12, 9), (2026, 12, 31), (2028, 2, 29), (2031, 10, 11)];
        for st in styles {
            for (y, m, d) in dates {
                for h in 0..24 {
                    for mi in [0, 1, 5, 10, 15, 22, 30, 45, 59] {
                        let want = Some((y, m, d, h, mi));
                        let full = st.format(y, m, d, h, mi);
                        let (date, time) = full.split_once(' ').unwrap();
                        let short_date = date.replace(&y.to_string(), &(y % 100).to_string());
                        for date in [date, short_date.as_str()] {
                            for time in [time.to_string(), time.replace(':', "."), time.replace(':', "")] {
                                let text = format!("{date} {time}");
                                assert_eq!(st.parse(&text), want, "{st:?} {text:?}");
                            }
                        }
                    }
                }
            }
        }
    }
}
