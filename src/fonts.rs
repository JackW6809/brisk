//! Fallback fonts for scripts egui's built-in fonts lack.
//!
//! egui ships Latin, Greek and Cyrillic only, so Arabic, Hebrew, Chinese,
//! Japanese and Korean names drew as empty boxes ("tofu"). The system's
//! own fonts are added behind egui's, so they are only used for
//! characters the built-in fonts don't have. Nothing is bundled.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

/// Font files tried in order; every one found is added (most cover a few
/// scripts, so later ones fill gaps the earlier ones leave).
const CANDIDATES: &[&str] = &[
    // macOS: one file with Arabic, Hebrew, CJK, Hangul, Thai, Devanagari…
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    // macOS per-script fonts, if Arial Unicode is missing.
    "/System/Library/Fonts/SFArabic.ttf",
    "/System/Library/Fonts/SFHebrew.ttf",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    // Linux (Noto / Droid fallbacks).
    "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    // Windows: arrows and symbols (the ⌘← labels), then Arabic and Hebrew,
    // Chinese, Japanese, Korean, Indic and Thai.
    "C:\\Windows\\Fonts\\seguisym.ttf",
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "C:\\Windows\\Fonts\\msyh.ttc",
    "C:\\Windows\\Fonts\\YuGothR.ttc",
    "C:\\Windows\\Fonts\\malgun.ttf",
    "C:\\Windows\\Fonts\\Nirmala.ttc",
    "C:\\Windows\\Fonts\\leelawui.ttf",
];

/// The fallback files that exist here, with the first one standing in
/// for the per-script fonts it already covers.
pub fn fallback_files() -> Vec<&'static str> {
    let found: Vec<&str> = CANDIDATES.iter().copied().filter(|p| std::path::Path::new(p).is_file()).collect();
    match found.first() {
        // Arial Unicode covers all the macOS per-script ones.
        Some(first) if first.ends_with("Arial Unicode.ttf") => vec![first],
        _ => found,
    }
}

/// Adds the system fallback fonts behind egui's built-in ones.
pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let mut added = 0;
    for path in fallback_files() {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let name = format!("fallback-{added}");
        defs.font_data.insert(name.clone(), FontData::from_owned(bytes).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            defs.families.entry(family).or_default().push(name.clone());
        }
        added += 1;
    }
    if added > 0 {
        ctx.set_fonts(defs);
    }
}

// ------------------------------------------------------------ right-to-left

/// egui lays glyphs out left to right and does no shaping, so Arabic and
/// Hebrew names came out backwards, and Arabic letters unjoined. Map
/// labels go through `visual`, which gives the string in display order:
/// Arabic letters in their joined (presentation) forms, and right-to-left
/// runs reversed. It is a small subset of the Unicode bidi algorithm,
/// enough for names: one paragraph, numbers and Latin kept left to right.
pub fn visual(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(is_rtl) {
        return std::borrow::Cow::Borrowed(s);
    }
    let shaped = shape_arabic(s);
    std::borrow::Cow::Owned(reorder(&shaped))
}

fn is_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Arabic-script letters (bidi class AL), including presentation forms;
/// Hebrew is R. Digits are classed before this is asked.
fn is_arabic_letter(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Arabic marks (harakat): drawn on the letter before, ignored for joining.
fn is_mark(c: char) -> bool {
    // Only true combining marks: Hebrew punctuation (maqaf U+05BE, paseq
    // U+05C0, sof pasuq U+05C3, nun hafukha U+05C6) and Arabic signs such
    // as the end-of-ayah U+06DD stand on their own.
    matches!(
        c as u32,
        0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
    )
}

/// Presentation forms of an Arabic letter: (isolated, final, initial,
/// medial); letters that join only to the right have no initial/medial.
fn forms(c: char) -> Option<(u32, u32, Option<(u32, u32)>)> {
    let u = c as u32;
    // Letters U+0621..=U+064A in order, with how many forms each has
    // (1: hamza, 2: joins right only, 4: joins both sides).
    const COUNTS: [u8; 42] = [
        1, 2, 2, 2, 2, 4, 2, 4, 2, 4, 4, 4, 4, 4, 2, 2, 2, 2, 4, 4, 4, 4, 4, 4, 4, 4, // 0621..063A
        0, 0, 0, 0, 0, // 063B..063F (unused here)
        0, // 0640 tatweel (handled apart)
        4, 4, 4, 4, 4, 4, 4, 2, 2, 4, // 0641..064A
    ];
    if (0x0621..=0x064A).contains(&u) {
        let i = (u - 0x0621) as usize;
        let n = COUNTS[i];
        if n == 0 {
            return None;
        }
        let start = 0xFE80 + COUNTS[..i].iter().map(|&k| k as u32).sum::<u32>();
        return Some(match n {
            1 => (start, start, None),
            2 => (start, start + 1, None),
            _ => (start, start + 1, Some((start + 2, start + 3))),
        });
    }
    // Persian/Urdu letters (Presentation Forms-A).
    let four = |b: u32| Some((b, b + 1, Some((b + 2, b + 3))));
    match u {
        0x067E => four(0xFB56), // peh
        0x0686 => four(0xFB7A), // tcheh
        0x0698 => Some((0xFB8A, 0xFB8B, None)), // jeh
        0x06A9 => four(0xFB8E), // keheh
        0x06AF => four(0xFB92), // gaf
        0x06CC => four(0xFBFC), // farsi yeh
        _ => None,
    }
}

fn joins_both(c: char) -> bool {
    c == '\u{0640}' || forms(c).is_some_and(|f| f.2.is_some())
}

fn joins(c: char) -> bool {
    c == '\u{0640}' || forms(c).is_some_and(|f| f.0 != f.1)
}

/// Replaces Arabic letters with their contextual forms, and lam + alef
/// with the lam-alef ligature.
fn shape_arabic(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    // The joining letter before / after index i, skipping marks.
    let prev = |i: usize| chars[..i].iter().rev().find(|c| !is_mark(**c)).copied();
    let next = |i: usize| chars[i + 1..].iter().find(|c| !is_mark(**c)).copied();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let Some((iso, fin, both)) = forms(c) else {
            out.push(c);
            i += 1;
            continue;
        };
        let from_right = joins(c) && prev(i).is_some_and(joins_both);
        // Lam then alef: one ligature, which joins only to the right.
        if c == '\u{0644}' {
            if let Some(j) = (i + 1..chars.len()).find(|&j| !is_mark(chars[j])) {
                let lig = match chars[j] {
                    '\u{0622}' => Some(0xFEF5),
                    '\u{0623}' => Some(0xFEF7),
                    '\u{0625}' => Some(0xFEF9),
                    '\u{0627}' => Some(0xFEFB),
                    _ => None,
                };
                if let Some(l) = lig {
                    out.push(char::from_u32(l + from_right as u32).unwrap_or(c));
                    out.extend(&chars[i + 1..j]);
                    i = j + 1;
                    continue;
                }
            }
        }
        let to_left = both.is_some() && next(i).is_some_and(joins);
        let u = match (from_right, to_left, both) {
            (true, true, Some((_, med))) => med,
            (false, true, Some((ini, _))) => ini,
            (true, _, _) => fin,
            _ => iso,
        };
        out.push(char::from_u32(u).unwrap_or(c));
        i += 1;
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Dir {
    /// Strong left to right (Latin and other letters).
    L,
    /// Strong right to left (Hebrew, Arabic).
    R,
    /// A European number (weak): Western and Persian digits.
    En,
    /// An Arabic number (weak): Arabic-Indic digits U+0660-U+0669 and the
    /// Arabic decimal and thousands separators. Unlike En, a Latin letter
    /// before it doesn't make it left to right (W7 skips it).
    An,
    /// Neutral: spaces and punctuation.
    N,
}

fn dir(c: char) -> Dir {
    // Digits first: Arabic-Indic (U+0660..) and Persian (U+06F0..) digits
    // sit in the Arabic block but are numbers.
    if matches!(c as u32, 0x0660..=0x0669 | 0x066B..=0x066C) {
        Dir::An
    } else if c.is_numeric() {
        Dir::En
    } else if is_rtl(c) {
        Dir::R
    } else if c.is_alphanumeric() {
        Dir::L
    } else {
        Dir::N
    }
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        _ => c,
    }
}

/// Combining marks of other scripts (Latin accents and the like, variation
/// selectors, joiners): they stay with the character before them when a
/// line is reordered.
fn is_combining(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C..=0x200D
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    )
}

/// Display order for one line, following the Unicode bidi algorithm's
/// main rules for a single paragraph: the base direction is that of the
/// first strong letter (P2); a number after a left-to-right letter is left
/// to right (W7); neutrals between two runs of one direction take it,
/// numbers counting as right to left here (N1), others the base direction
/// (N2); levels as in I1/I2, then runs are reversed from the highest level
/// down (L2), with brackets mirrored at right-to-left levels (L4).
fn reorder(s: &str) -> String {
    // Clusters: a letter with the marks after it, kept together.
    let mut clusters: Vec<String> = Vec::new();
    for c in s.chars() {
        match clusters.last_mut() {
            Some(last) if is_mark(c) || is_combining(c) => last.push(c),
            _ => clusters.push(c.to_string()),
        }
    }
    let mut d: Vec<Dir> = clusters.iter().map(|c| dir(c.chars().next().unwrap_or(' '))).collect();
    let base = d.iter().copied().find(|x| matches!(x, Dir::L | Dir::R)).unwrap_or(Dir::L);
    let first = |i: usize| clusters[i].chars().next().unwrap_or(' ');
    // W2: a European number whose nearest strong letter before it is an
    // Arabic letter (AL, not Hebrew R) is an Arabic number.
    let mut after_arabic = false;
    for i in 0..d.len() {
        match d[i] {
            Dir::L => after_arabic = false,
            Dir::R => after_arabic = is_arabic_letter(first(i)),
            Dir::En if after_arabic => d[i] = Dir::An,
            _ => {}
        }
    }
    // W4: one separator between two digits is part of the number
    // ("12.5", "1,234"); W5: a %, ° or currency sign next to a number is
    // too. Then the remaining separators are neutral (W6).
    for i in 1..d.len().saturating_sub(1) {
        if matches!(first(i), '.' | ',' | ':' | '/' | '+' | '-') && d[i - 1] == Dir::En && d[i + 1] == Dir::En {
            d[i] = Dir::En;
        } else if matches!(first(i), '.' | ',' | ':' | '/') && d[i - 1] == Dir::An && d[i + 1] == Dir::An {
            d[i] = Dir::An;
        }
    }
    let terminator = |c: char| matches!(c, '%' | '‰' | '°' | '#' | '$' | '£' | '€' | '¥' | '¢' | '₪' | '\u{060B}' | '\u{066A}');
    for _ in 0..2 {
        for i in 0..d.len() {
            if d[i] == Dir::N && terminator(first(i)) && ((i > 0 && d[i - 1] == Dir::En) || (i + 1 < d.len() && d[i + 1] == Dir::En)) {
                d[i] = Dir::En;
            }
        }
    }
    // W7: a number whose nearest strong letter before it is L becomes L.
    let mut last_strong = base;
    for x in d.iter_mut() {
        match *x {
            Dir::L | Dir::R => last_strong = *x,
            Dir::En if last_strong == Dir::L => *x = Dir::L,
            _ => {}
        }
    }
    // N0: a bracket pair takes the base direction if a strong letter of
    // that direction is inside; else the other direction if one of those
    // is inside and the text before the pair runs that way too.
    let as_strong = |x: Dir| match x {
        Dir::En | Dir::An => Some(Dir::R),
        Dir::N => None,
        other => Some(other),
    };
    let mut stack: Vec<(usize, char)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (i, c) in clusters.iter().enumerate() {
        match c.chars().next() {
            Some(o @ ('(' | '[' | '{')) => stack.push((i, o)),
            Some(cl @ (')' | ']' | '}')) => {
                let want = match cl {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if let Some(k) = stack.iter().rposition(|(_, o)| *o == want) {
                    pairs.push((stack[k].0, i));
                    stack.truncate(k);
                }
            }
            _ => {}
        }
    }
    pairs.sort();
    for (o, c) in pairs {
        let inside: Vec<Dir> = d[o + 1..c].iter().filter_map(|x| as_strong(*x)).collect();
        let other = if base == Dir::L { Dir::R } else { Dir::L };
        let set = if inside.contains(&base) {
            Some(base)
        } else if inside.contains(&other) {
            let before = d[..o].iter().rev().find_map(|x| as_strong(*x)).unwrap_or(base);
            Some(if before == other { other } else { base })
        } else {
            None
        };
        if let Some(x) = set {
            d[o] = x;
            d[c] = x;
        }
    }
    // N1/N2: neutrals; numbers count as R next to them.
    let strong = |x: Dir| match x {
        Dir::En | Dir::An => Some(Dir::R),
        Dir::N => None,
        other => Some(other),
    };
    let resolved: Vec<Dir> = (0..d.len())
        .map(|i| {
            if d[i] != Dir::N {
                return d[i];
            }
            let before = d[..i].iter().rev().find_map(|x| strong(*x)).unwrap_or(base);
            let after = d[i + 1..].iter().find_map(|x| strong(*x)).unwrap_or(base);
            if before == after { before } else { base }
        })
        .collect();
    // I1/I2: levels.
    let levels: Vec<u8> = resolved
        .iter()
        .map(|x| match (base, x) {
            (Dir::R, Dir::R) => 1,
            (Dir::R, _) => 2,
            (_, Dir::R) => 1,
            (_, Dir::En | Dir::An) => 2,
            _ => 0,
        })
        .collect();
    // L2: from the highest level down to the lowest odd level, reverse
    // every run at that level or higher.
    let mut order: Vec<usize> = (0..clusters.len()).collect();
    let max = levels.iter().copied().max().unwrap_or(0);
    // Down to level 1 even when no odd level is present (levels 0 and 2
    // only: a number in a left-to-right line is reversed twice).
    let mut level = max;
    while level >= 1 {
        let mut i = 0;
        while i < order.len() {
            if levels[order[i]] >= level {
                let start = i;
                while i < order.len() && levels[order[i]] >= level {
                    i += 1;
                }
                order[start..i].reverse();
            } else {
                i += 1;
            }
        }
        level -= 1;
    }
    let mut out = String::with_capacity(s.len());
    for i in order {
        if levels[i] % 2 == 1 {
            out.extend(clusters[i].chars().map(mirror));
        } else {
            out.push_str(&clusters[i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_latin_in_a_right_to_left_label() {
        // As FriBidi orders them.
        assert_eq!(visual("רחוב 12 Main"), "Main 12 בוחר");
        assert_eq!(visual("Main 12 רחוב"), "Main 12 בוחר");
        assert_eq!(visual("רחוב 12"), "12 בוחר");
        assert_eq!(visual("(שלום)"), "(םולש)");
        // Separators and % stay inside their number.
        assert_eq!(visual("רחוב 12.5"), "12.5 בוחר");
        assert_eq!(visual("רחוב 1,234"), "1,234 בוחר");
        assert_eq!(visual("הנחה 50%"), "50% החנה");
        // Western digits after Arabic letters are Arabic numbers (W2):
        // no sign or suffix is joined to them.
        assert_eq!(visual("شارع 1-2"), format!("2-1 {}", visual("شارع")));
        assert_eq!(visual("شارع 50%"), format!("%50 {}", visual("شارع")));
        // After Hebrew they stay European numbers.
        assert_eq!(visual("רחוב 1-2"), "1-2 בוחר");
        // A decomposed accent stays on its letter.
        assert_eq!(visual("רחוב Cafe\u{0301}"), "Cafe\u{0301} בוחר");
        // Arabic-Indic digits stay right to left after Latin (W7 skips AN).
        assert_eq!(visual("Main ١٢ רחוב"), "Main בוחר ١٢");
    }

    #[test]
    fn hebrew_maqaf_is_not_a_mark() {
        assert_eq!(visual("תל־אביב"), "ביבא־לת");
    }

    #[test]
    fn arabic_indic_and_persian_digits_keep_their_order() {
        assert_eq!(visual("١٢"), "١٢");
        assert_eq!(visual("۱۲"), "۱۲");
        // A number after a word: the word is right to left, the number not.
        let v = visual("شارع ١٢");
        assert!(v.contains("١٢") && !v.contains("٢١"), "{v}");
    }

    #[test]
    fn latin_is_untouched() {
        assert!(matches!(visual("Hall Court"), std::borrow::Cow::Borrowed(_)));
        assert_eq!(visual("Caffi'r Ŵyn 道玄坂 Οδός"), "Caffi'r Ŵyn 道玄坂 Οδός");
    }

    #[test]
    fn hebrew_is_reversed() {
        assert_eq!(visual("בית קפה"), "הפק תיב");
        // A number inside keeps its own order.
        assert_eq!(visual("רחוב 12"), "12 בוחר");
        // In a left-to-right line only the Hebrew run turns round.
        // The bracket pair follows the Hebrew before it (rule N0), as FriBidi.
        assert_eq!(visual("Cafe בית קפה (2)"), "Cafe (2) הפק תיב");
        assert_eq!(visual("Cafe (בית)"), "Cafe (תיב)");
    }

    #[test]
    fn arabic_is_joined_then_reversed() {
        // قهوة: qaf initial, heh medial, waw final, teh marbuta isolated
        // (waw doesn't join to the left), then reversed for display.
        assert_eq!(visual("قهوة"), "\u{FE93}\u{FEEE}\u{FEEC}\u{FED7}");
        // لا is the lam-alef ligature.
        assert_eq!(visual("لا"), "\u{FEFB}");
        // سلام: alef doesn't join to the left, so meem stands alone.
        assert_eq!(visual("سلام"), "\u{FEE1}\u{FEFC}\u{FEB3}");
        // The ends of the table: yeh and beh.
        assert_eq!(visual("ي"), "\u{FEF1}");
        assert_eq!(visual("بي"), "\u{FEF2}\u{FE91}");
        // A mark stays with its letter.
        assert_eq!(visual("بَ"), "\u{FE8F}\u{064E}");
    }
}
