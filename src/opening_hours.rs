//! Reading and writing `opening_hours` (and the other schedule fields:
//! `collection_times`, `service_times`...) for the feature editor.
//!
//! Three things:
//! - [`check`] flags text that isn't opening_hours syntax (unknown words,
//!   times without minutes, unclosed quotes or brackets...). It knows the
//!   words of the full syntax, so months, `sunrise`, `week 1-53` and the
//!   like pass even though the grid can't show them.
//! - [`parse`] reads the common cases into a [`Week`]: rules of weekdays
//!   (and `PH`) with time ranges or `off`, and `24/7`. Anything else is
//!   [`Parsed::Advanced`] and stays text only.
//! - [`write`] turns a week back into text, e.g.
//!   `Mo-Fr 09:00-17:00; Sa 10:00-16:00; PH off`.

/// The grid's rows: the seven weekdays, then public holidays.
pub const DAYS: [&str; 8] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su", "PH"];
pub const DAY_NAMES: [&str; 8] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday", "Public holidays"];
pub const PH: usize = 7;
const DAY_MINUTES: u16 = 24 * 60;

/// A time range, in minutes after midnight. The end may be before the
/// start (open past midnight, e.g. 22:00-02:00) or after 24:00 (26:00).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u16,
    pub end: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum DayHours {
    /// Not mentioned. A weekday not mentioned is closed; public holidays
    /// not mentioned follow their weekday.
    #[default]
    Unset,
    Closed,
    Open(Vec<Span>),
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Week(pub [DayHours; 8]);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Empty,
    /// Fits the day grid.
    Simple(Week),
    /// Valid as far as we can tell, but uses rules the grid can't show.
    Advanced,
    /// Can't be read; the reason, for the user.
    Invalid(String),
}

pub fn parse(text: &str) -> Parsed {
    let text = text.trim();
    if text.is_empty() {
        return Parsed::Empty;
    }
    if let Err(e) = check(text) {
        return Parsed::Invalid(e);
    }
    match simple(text) {
        Some(w) => Parsed::Simple(w),
        None => Parsed::Advanced,
    }
}

// ---- the day grid ----

fn day_index(s: &str) -> Option<usize> {
    DAYS.iter().position(|d| *d == s)
}

/// Reads `Mo-Fr,Su,PH` into day indices (PH is 7). Ranges may wrap:
/// `Fr-Mo` is Friday to Monday.
fn day_selector(s: &str) -> Option<Vec<usize>> {
    let mut days = Vec::new();
    for item in s.split(',') {
        match item.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (day_index(a)?, day_index(b)?);
                if a == PH || b == PH {
                    return None;
                }
                let mut d = a;
                loop {
                    days.push(d);
                    if d == b {
                        break;
                    }
                    d = (d + 1) % 7;
                }
            }
            None => days.push(day_index(item)?),
        }
    }
    Some(days)
}

/// `09:00` (or `9:00`) to minutes. Hours up to 48 are allowed, as in
/// opening_hours (`26:00` is 2am the next day).
fn time(s: &str) -> Option<u16> {
    let (h, m) = s.split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (m < 60 && h * 60 + m <= 2 * DAY_MINUTES).then_some(h * 60 + m)
}

/// `09:00-17:00` to a span.
pub fn parse_span(s: &str) -> Option<Span> {
    let (a, b) = s.trim().split_once('-')?;
    let (start, end) = (time(a.trim())?, time(b.trim())?);
    (start < DAY_MINUTES && start != end).then_some(Span { start, end })
}

fn fmt_time(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

pub fn fmt_span(s: Span) -> String {
    format!("{}-{}", fmt_time(s.start), fmt_time(s.end))
}

fn fmt_spans(spans: &[Span]) -> String {
    spans.iter().map(|s| fmt_span(*s)).collect::<Vec<_>>().join(",")
}

const ALL_DAY: Span = Span { start: 0, end: DAY_MINUTES };

/// The grid reading of `text`, or None if it needs more than the grid.
fn simple(text: &str) -> Option<Week> {
    let mut week = Week::default();
    let mut ph_seen = false;
    for rule in text.split(';').map(str::trim).filter(|r| !r.is_empty()) {
        if rule == "24/7" {
            if ph_seen {
                return None;
            }
            for d in 0..7 {
                week.0[d] = DayHours::Open(vec![ALL_DAY]);
            }
            continue;
        }
        let (first, rest) = match rule.split_once(char::is_whitespace) {
            Some((a, b)) => (a, b.trim()),
            None => (rule, ""),
        };
        let (days, value) = match day_selector(first) {
            Some(days) => (days, rest),
            None => ((0..7).collect(), rule),
        };
        let weekdays = days.iter().any(|d| *d < 7);
        // A weekday rule after a PH rule overrides it on holidays that fall
        // on those days, which the grid can't show.
        if ph_seen && weekdays {
            return None;
        }
        let hours = match value {
            "off" | "closed" => DayHours::Closed,
            // Days with no time: open all day.
            "" => DayHours::Open(vec![ALL_DAY]),
            v => {
                let spans: Option<Vec<Span>> = v.split(',').map(parse_span).collect();
                DayHours::Open(spans?)
            }
        };
        for d in days {
            ph_seen |= d == PH;
            week.0[d] = hours.clone();
        }
    }
    // Hours past midnight spill into the next day, and a later rule for
    // that day replaces the spill-over (as opening_hours.js reads it). The
    // grid writes rules in weekday order, which could change that, so with
    // more than one rule such hours stay text only.
    let past_midnight = week.0.iter().any(|h| matches!(h, DayHours::Open(s) if s.iter().any(|s| s.end <= s.start || s.end > DAY_MINUTES)));
    if past_midnight && text.split(';').filter(|r| !r.trim().is_empty()).count() > 1 {
        return None;
    }
    Some(week)
}

/// The grid's week as text, if that text reads back as the same week and
/// fits in a tag value; else why not.
pub fn write_checked(week: &Week, max_len: usize) -> Result<String, String> {
    let text = write(week);
    if text.chars().count() > max_len {
        return Err(format!("These hours need more than {max_len} characters; edit them as text."));
    }
    match parse(&text) {
        Parsed::Simple(w) if w == *week => Ok(text),
        Parsed::Empty if *week == Week::default() => Ok(text),
        _ => Err("The grid can't write these hours safely (hours past midnight with other rules); edit them as text.".into()),
    }
}

/// `[0,1,2,4]` to `Mo-We,Fr`. Two days in a row are written `Mo,Tu`.
fn days_text(days: &[usize]) -> String {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < days.len() {
        let mut j = i;
        while j + 1 < days.len() && days[j + 1] == days[j] + 1 {
            j += 1;
        }
        match j - i {
            0 => parts.push(DAYS[days[i]].to_string()),
            1 => parts.push(format!("{},{}", DAYS[days[i]], DAYS[days[j]])),
            _ => parts.push(format!("{}-{}", DAYS[days[i]], DAYS[days[j]])),
        }
        i = j + 1;
    }
    parts.join(",")
}

fn hours_text(h: &DayHours) -> String {
    match h {
        DayHours::Closed => "off".into(),
        DayHours::Open(spans) => fmt_spans(spans),
        DayHours::Unset => String::new(),
    }
}

/// The week as opening_hours text. Days with the same hours share a rule;
/// public holidays come last, so they override the weekday rules.
pub fn write(week: &Week) -> String {
    let mut rules = Vec::new();
    if (0..7).all(|d| week.0[d] == DayHours::Open(vec![ALL_DAY])) {
        rules.push("24/7".to_string());
    } else {
        let mut groups: Vec<(&DayHours, Vec<usize>)> = Vec::new();
        for (d, h) in week.0[..7].iter().enumerate() {
            if *h == DayHours::Unset {
                continue;
            }
            match groups.iter_mut().find(|(g, _)| *g == h) {
                Some((_, days)) => days.push(d),
                None => groups.push((h, vec![d])),
            }
        }
        for (h, days) in groups {
            rules.push(format!("{} {}", days_text(&days), hours_text(h)));
        }
    }
    if week.0[PH] != DayHours::Unset {
        rules.push(format!("PH {}", hours_text(&week.0[PH])));
    }
    rules.join("; ")
}

/// The week in words, one line per group of days, e.g.
/// "Monday–Friday: 09:00–17:00".
pub fn describe(week: &Week) -> Vec<String> {
    let mut lines = Vec::new();
    let mut groups: Vec<(&DayHours, Vec<usize>)> = Vec::new();
    for (d, h) in week.0.iter().enumerate() {
        if *h == DayHours::Unset {
            continue;
        }
        match groups.iter_mut().find(|(g, days)| *g == h && d != PH && !days.contains(&PH)) {
            Some((_, days)) => days.push(d),
            None => groups.push((h, vec![d])),
        }
    }
    for (h, days) in groups {
        let names = days_text(&days)
            .split(',')
            .map(|part| {
                part.split('-').map(|d| DAY_NAMES[day_index(d).unwrap_or(0)]).collect::<Vec<_>>().join("–")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let hours = match h {
            DayHours::Closed => "closed".to_string(),
            DayHours::Open(s) if s.as_slice() == [ALL_DAY] => "open all day".to_string(),
            DayHours::Open(s) => s.iter().map(|s| format!("{}–{}", fmt_time(s.start), fmt_time(s.end))).collect::<Vec<_>>().join(", "),
            DayHours::Unset => continue,
        };
        lines.push(format!("{names}: {hours}"));
    }
    let open_days = (0..7).filter(|d| week.0[*d] != DayHours::Unset).count();
    if open_days > 0 && open_days < 7 {
        // A span past midnight (22:00-02:00, or 18:00-26:00) keeps the
        // next day open for a while, so don't call that day simply closed.
        let spills_into_unset = (0..7).any(|d| {
            week.0[d] == DayHours::Unset
                && matches!(&week.0[(d + 6) % 7], DayHours::Open(s) if s.iter().any(|s| s.end > DAY_MINUTES || s.end < s.start))
        });
        lines.push(if spills_into_unset {
            "Other days: closed, apart from hours running on past midnight".into()
        } else {
            "Other days: closed".into()
        });
    }
    lines
}

// ---- syntax check ----

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Num,
    Time,
    /// A number of four or more digits: a year.
    Year,
    Comment,
    Punct(char),
}

const WEEKDAYS: [&str; 9] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su", "PH", "SH"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const KEYWORDS: [&str; 12] = ["off", "closed", "open", "unknown", "sunrise", "sunset", "dawn", "dusk", "week", "easter", "day", "days"];
const LONG_DAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

fn known_word(w: &str) -> bool {
    WEEKDAYS.contains(&w) || MONTHS.contains(&w) || KEYWORDS.contains(&w)
}

/// Flags text that isn't opening_hours syntax, with a reason the user can
/// act on. Passing doesn't promise the text is right, only readable.
pub fn check(text: &str) -> Result<(), String> {
    let toks = tokens(text)?;
    let mut depth_sq = 0i32;
    let mut depth_round = 0i32;
    for (i, t) in toks.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| &toks[p]);
        let next = toks.get(i + 1);
        match t {
            Tok::Punct('[') => depth_sq += 1,
            Tok::Punct(']') => depth_sq -= 1,
            Tok::Punct('(') => depth_round += 1,
            Tok::Punct(')') => depth_round -= 1,
            _ => {}
        }
        if depth_sq < 0 || depth_round < 0 {
            return Err("A closing bracket has no opening one".into());
        }
        // "Mo-Fr 9-17" or "9-17": hours without minutes.
        if *t == Tok::Num && depth_sq == 0 {
            let after_day = matches!(prev, Some(Tok::Word(w)) if WEEKDAYS.contains(&w.as_str()));
            let rule_start = matches!(prev, None | Some(Tok::Punct(';')));
            let range = next == Some(&Tok::Punct('-')) && toks.get(i + 2) == Some(&Tok::Num);
            let then_month = matches!(toks.get(i + 3), Some(Tok::Word(w)) if MONTHS.contains(&w.as_str()));
            if (after_day || rule_start) && range && !then_month {
                return Err("Times need hours and minutes, e.g. 09:00-17:00".into());
            }
        }
        if *t == Tok::Time && next == Some(&Tok::Punct('-')) && matches!(toks.get(i + 2), None | Some(Tok::Punct(';' | ','))) {
            return Err("A time range has no end time".into());
        }
    }
    if depth_sq != 0 || depth_round != 0 {
        return Err("A bracket isn't closed".into());
    }
    if let Some(Tok::Punct(c @ ('-' | ',' | ':' | '|'))) = toks.last() {
        return Err(format!("Something is missing after the last “{c}”"));
    }
    Ok(())
}

fn tokens(text: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '"' {
            match chars[i + 1..].iter().position(|c| *c == '"') {
                Some(n) => {
                    toks.push(Tok::Comment);
                    i += n + 2;
                }
                None => return Err("A comment has no closing quote (\")".into()),
            }
        } else if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if chars.get(i) == Some(&':') && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                let t: String = chars[start..i].iter().collect();
                if time(&t).is_none() {
                    return Err(format!("“{t}” isn't a time (use 00:00 to 24:00, or up to 48:00 past midnight)"));
                }
                toks.push(Tok::Time);
            } else if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                return Err("Times need a colon, e.g. 09:00".into());
            } else {
                toks.push(if i - start >= 4 { Tok::Year } else { Tok::Num });
            }
        } else if c.is_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_alphabetic() {
                i += 1;
            }
            let w: String = chars[start..i].iter().collect();
            if !known_word(&w) {
                let lower = w.to_lowercase();
                if LONG_DAYS.contains(&lower.as_str()) {
                    return Err(format!("Write days as two letters, e.g. {} not {w}", DAYS[LONG_DAYS.iter().position(|d| *d == lower).unwrap_or(0)]));
                }
                if let Some(k) = WEEKDAYS.iter().chain(MONTHS.iter()).chain(KEYWORDS.iter()).find(|k| k.to_lowercase() == lower) {
                    return Err(format!("Write “{k}”, not “{w}”"));
                }
                return Err(format!("“{w}” isn't a word opening_hours knows"));
            }
            toks.push(Tok::Word(w));
        } else if c == '|' {
            if chars.get(i + 1) != Some(&'|') {
                return Err("Use “||” for a fallback rule".into());
            }
            toks.push(Tok::Punct('|'));
            i += 2;
        } else if "-,;:/+[]()".contains(c) {
            toks.push(Tok::Punct(c));
            i += 1;
        } else if c == '–' || c == '—' {
            return Err("Use a plain hyphen (-) in ranges".into());
        } else {
            return Err(format!("“{c}” can't be used here"));
        }
    }
    Ok(toks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(a: &str, b: &str) -> Span {
        Span { start: time(a).unwrap(), end: time(b).unwrap() }
    }

    #[test]
    fn common_hours_fill_the_grid() {
        let Parsed::Simple(w) = parse("Mo-Fr 09:00-17:00; Sa 10:00-16:00; PH off") else { panic!() };
        for d in 0..5 {
            assert_eq!(w.0[d], DayHours::Open(vec![span("09:00", "17:00")]));
        }
        assert_eq!(w.0[5], DayHours::Open(vec![span("10:00", "16:00")]));
        assert_eq!(w.0[6], DayHours::Unset);
        assert_eq!(w.0[PH], DayHours::Closed);
    }

    #[test]
    fn grid_hours_are_written_back_the_same() {
        for text in [
            "Mo-Fr 09:00-17:00; Sa 10:00-16:00; PH off",
            "Mo-Fr 08:30-12:00,13:00-17:30; Sa,Su off",
            "24/7",
            "24/7; PH off",
            "Mo,We,Fr 22:00-02:00",
            "Mo-We,Fr 09:00-17:00; Th 09:00-20:00; Su off; PH 10:00-14:00",
        ] {
            let Parsed::Simple(w) = parse(text) else { panic!("{text} should fit the grid") };
            assert_eq!(write(&w), text);
        }
    }

    #[test]
    fn later_rules_override_earlier_days() {
        let Parsed::Simple(w) = parse("Mo-Fr 09:00-17:00; We 09:00-12:00") else { panic!() };
        assert_eq!(w.0[2], DayHours::Open(vec![span("09:00", "12:00")]));
        assert_eq!(write(&w), "Mo,Tu,Th,Fr 09:00-17:00; We 09:00-12:00");
    }

    #[test]
    fn rules_without_days_apply_every_day_and_ranges_wrap() {
        let Parsed::Simple(w) = parse("10:00-18:00") else { panic!() };
        assert!((0..7).all(|d| w.0[d] == DayHours::Open(vec![span("10:00", "18:00")])));
        assert_eq!(w.0[PH], DayHours::Unset);
        let Parsed::Simple(w) = parse("Fr-Mo 12:00-14:00") else { panic!() };
        assert_eq!(days_text(&(0..7).filter(|d| w.0[*d] != DayHours::Unset).collect::<Vec<_>>()), "Mo,Fr-Su");
        let Parsed::Simple(w) = parse("Sa,Su,PH closed") else { panic!() };
        assert_eq!(write(&w), "Sa,Su off; PH off");
    }

    #[test]
    fn other_valid_rules_stay_as_text() {
        for text in [
            "Mo-Fr 09:00-17:00; Dec 25 off",
            "Mo-Fr sunrise-sunset",
            "week 1-53/2 Mo 09:00-12:00",
            "Mo-Fr 09:00-17:00 \"by appointment\"",
            "Mo[1] 10:00-12:00",
            "PH off; Mo-Fr 09:00-17:00",
            "Mo-Fr 09:00-17:00 || \"call us\"",
            "Mo-Fr 09:00+",
            "Jan-Mar Sa 10:00-12:00",
        ] {
            assert_eq!(parse(text), Parsed::Advanced, "{text}");
        }
    }

    #[test]
    fn unreadable_text_is_flagged() {
        for (text, want) in [
            ("Mo-Fr 9-17", "hours and minutes"),
            ("9-17", "hours and minutes"),
            ("Monday 09:00-17:00", "two letters"),
            ("mo-fr 09:00-17:00", "Write “Mo”"),
            ("Mo-Fr 9.00-17.00", "colon"),
            ("Mo-Fr 09:00–17:00", "plain hyphen"),
            ("Mo-Fr 25:61-17:00", "isn't a time"),
            ("Mo-Fr 09:00-", "no end time"),
            ("Mo-Fr,", "missing after"),
            ("Mo-Fr 09:00-; Sa off", "no end time"),
            ("Mo-Fr 09:00-17:00 \"note", "closing quote"),
            ("Mo[1 10:00-12:00", "bracket"),
            ("Mo-Fr 09:00-17:00 lunch", "isn't a word"),
        ] {
            match parse(text) {
                Parsed::Invalid(e) => assert!(e.contains(want), "{text}: {e}"),
                p => panic!("{text} should be flagged, got {p:?}"),
            }
        }
        assert_eq!(parse("  "), Parsed::Empty);
        // Year ranges can come before weekdays, holidays, weeks and easter.
        for text in ["2020-2030 Mo-Fr 09:00-17:00", "2026-2027 PH off", "2020-2030/2 Jan off", "2026-2027 week 1-10 Mo 10:00-12:00", "2026-2027 easter off"] {
            assert_eq!(parse(text), Parsed::Advanced, "{text}");
        }
        // Years and day numbers are still numbers.
        assert!(check("2026 Dec 24-26 off").is_ok());
    }

    #[test]
    fn hours_past_midnight_with_other_rules_stay_text() {
        // The Monday rule comes last, so Tuesday 00:00-02:00 is open; written
        // in weekday order it wouldn't be.
        assert_eq!(parse("Tu 09:00-17:00; Mo 22:00-02:00"), Parsed::Advanced);
        assert_eq!(parse("Su off; Sa 22:00-03:00"), Parsed::Advanced);
        // One rule is fine.
        let Parsed::Simple(w) = parse("Mo,We,Fr 22:00-02:00") else { panic!() };
        assert_eq!(write_checked(&w, 255).as_deref(), Ok("Mo,We,Fr 22:00-02:00"));
        // A grid edit that would need two rules is refused.
        let mut w2 = w.clone();
        w2.0[1] = DayHours::Open(vec![span("09:00", "17:00")]);
        assert!(write_checked(&w2, 255).is_err());
    }

    #[test]
    fn grid_text_over_the_tag_limit_is_refused() {
        let mut w = Week::default();
        for d in 0..8 {
            let s = (0..4).map(|i| Span { start: (d as u16) * 10 + i * 120, end: (d as u16) * 10 + i * 120 + 60 }).collect();
            w.0[d] = DayHours::Open(s);
        }
        assert!(write(&w).len() > 255);
        assert!(write_checked(&w, 255).unwrap_err().contains("255"));
        assert_eq!(write_checked(&Week::default(), 255).as_deref(), Ok(""));
    }

    #[test]
    fn spans_are_read_from_the_grid_boxes() {
        assert_eq!(parse_span(" 9:00 - 17:30 "), Some(span("09:00", "17:30")));
        assert_eq!(parse_span("22:00-02:00"), Some(span("22:00", "02:00")));
        assert_eq!(parse_span("10:00-26:00"), Some(Span { start: 600, end: 26 * 60 }));
        assert_eq!(parse_span("09:00"), None);
        assert_eq!(parse_span("09:00-09:00"), None);
        assert_eq!(parse_span("9-17"), None);
        assert_eq!(fmt_span(span("00:00", "24:00")), "00:00-24:00");
    }

    #[test]
    fn weeks_are_described_in_words() {
        let Parsed::Simple(w) = parse("Mo-Fr 09:00-17:00; Sa 10:00-16:00; PH off") else { panic!() };
        assert_eq!(
            describe(&w),
            ["Monday–Friday: 09:00–17:00", "Saturday: 10:00–16:00", "Public holidays: closed", "Other days: closed"]
        );
        let Parsed::Simple(w) = parse("24/7") else { panic!() };
        assert_eq!(describe(&w), ["Monday–Sunday: open all day"]);
        // Monday's late hours run into Tuesday, so Tuesday isn't just closed.
        for text in ["Mo 22:00-02:00", "Mo 18:00-26:00"] {
            let Parsed::Simple(w) = parse(text) else { panic!("{text}") };
            assert_eq!(describe(&w).last().unwrap(), "Other days: closed, apart from hours running on past midnight", "{text}");
        }
    }
}
