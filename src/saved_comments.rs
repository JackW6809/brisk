//! Changeset comments the user keeps for reuse, offered in the Save pane.
//! `None` in the session means "never customised": the built-in list shows.

/// How many saved comments are kept.
pub const CAP: usize = 30;

/// The comments offered until the user changes the list.
pub const DEFAULTS: [&str; 5] = [
    "Added missing roads from imagery",
    "Fixed road geometry",
    "Updated speed limits",
    "Added buildings",
    "Fixed validation issues",
];

/// The list to show for a saved value (`None`: the defaults).
pub fn effective(saved: &Option<Vec<String>>) -> Vec<String> {
    saved.clone().unwrap_or_else(defaults)
}

pub fn defaults() -> Vec<String> {
    DEFAULTS.iter().map(|s| s.to_string()).collect()
}

/// Whether the list is the built-in one.
pub fn is_default(list: &[String]) -> bool {
    list.iter().map(String::as_str).eq(DEFAULTS)
}

/// Cleans a restored list: trimmed, no blanks or repeats, cut to `CAP`.
pub fn clean(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in list {
        let s = s.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out.truncate(CAP);
    out
}

/// Whether `comment` could be added: non-blank and not already there.
pub fn can_add(list: &[String], comment: &str) -> bool {
    let c = comment.trim();
    !c.is_empty() && !list.iter().any(|x| x == c)
}

/// Puts `comment` at the top of the list (no-op if blank or present).
pub fn add(list: &mut Vec<String>, comment: &str) {
    if can_add(list, comment) {
        list.insert(0, comment.trim().to_string());
        list.truncate(CAP);
    }
}

/// Removes the entry at `i`, if there is one.
pub fn remove(list: &mut Vec<String>, i: usize) {
    if i < list.len() {
        list.remove(i);
    }
}

/// Replaces the entry at `i` with `text` (trimmed). A blank text or an
/// out-of-range `i` changes nothing; if another entry already has the text,
/// that one is dropped and the edited one stays at its place. Returns whether
/// the list changed.
pub fn replace(list: &mut Vec<String>, i: usize, text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || i >= list.len() || list[i] == t {
        return false;
    }
    list[i] = t.to_string();
    let mut k = 0;
    list.retain(|x| {
        let keep = k == i || x != t;
        k += 1;
        keep
    });
    true
}

/// Moves the entry at `from` so it ends up at index `to`; no-op if either is out of range.
pub fn move_item(list: &mut Vec<String>, from: usize, to: usize) {
    if from < list.len() && to < list.len() && from != to {
        let item = list.remove(from);
        list.insert(to, item);
    }
}

/// Whether dropping row `from` before row `before` (0..=len) changes the order.
pub fn drop_changes_order(from: usize, before: usize) -> bool {
    before != from && before != from + 1
}

/// Moves the entry at `from` to sit just before the entry that is at `before` now
/// (`before == len` means the end), as a drag-and-drop does.
pub fn move_before(list: &mut Vec<String>, from: usize, before: usize) {
    if before <= list.len() && drop_changes_order(from, before) {
        let to = if before > from { before - 1 } else { before };
        move_item(list, from, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_trims_dedupes_and_caps() {
        let mut l = vec!["a".to_string()];
        add(&mut l, "  b  ");
        add(&mut l, "b");
        add(&mut l, "   ");
        assert_eq!(l, ["b", "a"]);
        for i in 0..40 {
            add(&mut l, &format!("c{i}"));
        }
        assert_eq!(l.len(), CAP);
        assert_eq!(l[0], "c39");
    }

    #[test]
    fn remove_and_defaults() {
        let mut l = defaults();
        assert!(is_default(&l));
        remove(&mut l, 99);
        remove(&mut l, 0);
        assert!(!is_default(&l) && l.len() == DEFAULTS.len() - 1);
        assert_eq!(effective(&None), defaults());
        assert!(effective(&Some(vec![])).is_empty());
    }

    #[test]
    fn replace_edits_in_place() {
        let l = || ["a", "b", "c"].map(String::from).to_vec();
        let mut v = l();
        assert!(replace(&mut v, 1, "  x y "));
        assert_eq!(v, ["a", "x y", "c"]);
        let mut v = l();
        assert!(!replace(&mut v, 1, "   "));
        assert!(!replace(&mut v, 1, "b"));
        assert!(!replace(&mut v, 3, "z"));
        assert_eq!(v, l());
    }

    #[test]
    fn replace_drops_the_duplicate_not_the_edited_one() {
        let l = || ["a", "b", "c"].map(String::from).to_vec();
        let mut v = l();
        assert!(replace(&mut v, 2, "a"));
        assert_eq!(v, ["b", "a"]);
        let mut v = l();
        assert!(replace(&mut v, 0, " c"));
        assert_eq!(v, ["c", "b"]);
    }

    #[test]
    fn clean_drops_blanks_and_repeats() {
        let l = ["  x ", "", "x", "y"].map(String::from);
        assert_eq!(clean(&l), ["x", "y"]);
    }

    #[test]
    fn move_item_reorders_and_ignores_bad_indices() {
        let l = || ["a", "b", "c"].map(String::from).to_vec();
        let mut v = l();
        move_item(&mut v, 1, 0);
        assert_eq!(v, ["b", "a", "c"]);
        let mut v = l();
        move_item(&mut v, 1, 2);
        assert_eq!(v, ["a", "c", "b"]);
        let mut v = l();
        move_item(&mut v, 0, 2);
        assert_eq!(v, ["b", "c", "a"]);
        move_item(&mut v, 2, 0);
        assert_eq!(v, ["a", "b", "c"]);
        let mut v = l();
        move_item(&mut v, 3, 0);
        move_item(&mut v, 0, 3);
        move_item(&mut v, 1, 1);
        assert_eq!(v, l());
    }

    #[test]
    fn move_before_accounts_for_removal_shift() {
        let l = || ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let order = |v: &Vec<String>| v.join("");
        let mut v = l();
        move_before(&mut v, 0, 3); // a before d
        assert_eq!(order(&v), "bcad");
        let mut v = l();
        move_before(&mut v, 0, 4); // a to the end
        assert_eq!(order(&v), "bcda");
        let mut v = l();
        move_before(&mut v, 3, 0);
        assert_eq!(order(&v), "dabc");
        let mut v = l();
        move_before(&mut v, 2, 1);
        assert_eq!(order(&v), "acbd");
        // Dropping onto its own slot, or just below itself, changes nothing.
        for before in [1, 2] {
            let mut v = l();
            move_before(&mut v, 1, before);
            assert_eq!(order(&v), "abcd");
        }
        let mut v = l();
        move_before(&mut v, 1, 9);
        move_before(&mut v, 9, 0);
        assert_eq!(order(&v), "abcd");
    }
}
