//! One order for the preset groups, shared by the Presets panel and the Presets Manager: a group
//! sits at the same place in both, and a reorder in the Manager shows in the panel too.
//!
//! Siblings (the groups at one level of the tree) sort by the place the user dragged them to
//! (`AppSettings::preset_group_order`, a list of group paths), then, with "List User Presets first"
//! on, the user's own groups before the built-in ones at the top level, then by name (A–Z, as
//! Lightroom Classic lists them). A group the user never placed follows the placed ones.

use std::collections::{BTreeMap, HashMap};

/// The group new presets are saved into by default (first among the user's own groups when they
/// come first).
pub const USER_PRESETS: &str = "User Presets";

/// The longest order kept (a list of group paths; more than any library holds).
const MAX_ORDER: usize = 20_000;
/// The deepest a group path is followed (paths nest by `/`).
const MAX_DEPTH: usize = 64;

/// The parent of group `path` (`None` at the top level).
pub fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(p, _)| p)
}

/// The last part of group `path`.
pub fn leaf(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, l)| l)
}

/// How deep group `path` sits (0 at the top level).
pub fn depth(path: &str) -> usize {
    path.matches('/').count()
}

/// Is group `path` the group `root` or one inside it? By whole path parts (`Studio2` is not inside `Studio`).
pub fn in_subtree(path: &str, root: &str) -> bool {
    path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The sort key of group `path` among its siblings. `user_rank`: the "user's own first" part of
/// the key (all `false` when that option is off or below the top level).
pub fn sibling_key(order: &[String], path: &str, user_rank: (bool, bool)) -> (usize, (bool, bool), String) {
    let placed = order.iter().position(|o| o == path).unwrap_or(usize::MAX);
    (placed, user_rank, leaf(path).to_lowercase())
}

/// The "user's own first" part of the key of a top-level group holding built-in presets
/// (`builtin`) and the user's own (`user`), its groups inside included.
pub fn user_rank(user_first: bool, top: bool, path: &str, builtin: bool, user: bool) -> (bool, bool) {
    if user_first && top { (builtin || !user, path != USER_PRESETS) } else { (false, false) }
}

/// Every group of `groups` (path → whether it holds built-in presets, and the user's own) and the
/// groups they sit inside, depth first (a group, then the groups inside it), siblings in the
/// shared order.
pub fn ordered(groups: &BTreeMap<String, (bool, bool)>, order: &[String], user_first: bool) -> Vec<String> {
    // every path with its parents, and what each holds with the groups inside it
    let mut flags: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    for (path, (b, u)) in groups {
        let mut cur = path.as_str();
        for _ in 0..MAX_DEPTH {
            let f = flags.entry(cur.to_string()).or_insert((false, false));
            f.0 |= *b;
            f.1 |= *u;
            match parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
    }
    let mut children: HashMap<Option<&str>, Vec<&str>> = HashMap::new();
    for path in flags.keys() {
        children.entry(parent(path)).or_default().push(path.as_str());
    }
    let mut out = Vec::with_capacity(flags.len());
    // (an explicit stack: no recursion however the paths nest)
    let sorted = |parent: Option<&str>| -> Vec<&str> {
        let mut v = children.get(&parent).cloned().unwrap_or_default();
        v.sort_by_cached_key(|p| {
            let (b, u) = flags.get(*p).copied().unwrap_or((false, false));
            sibling_key(order, p, user_rank(user_first, parent.is_none(), p, b, u))
        });
        v
    };
    let mut stack: Vec<&str> = sorted(None).into_iter().rev().collect();
    while let Some(p) = stack.pop() {
        out.push(p.to_string());
        if depth(p) < MAX_DEPTH {
            stack.extend(sorted(Some(p)).into_iter().rev());
        }
    }
    out
}

/// `order` after group `moved` is put just before `target` (or after it) among `siblings`, the
/// groups at `target`'s level in the order they show. `moved` joins that level if it wasn't in it.
pub fn place(order: &mut Vec<String>, siblings: &[String], moved: &str, target: &str, after: bool) {
    if moved == target {
        return;
    }
    let mut level: Vec<String> = siblings.iter().filter(|s| *s != moved).cloned().collect();
    let at = level.iter().position(|s| s == target).map_or(level.len(), |i| if after { i + 1 } else { i });
    level.insert(at.min(level.len()), moved.to_string());
    order.retain(|o| !level.contains(o));
    order.extend(level);
    if order.len() > MAX_ORDER {
        let extra = order.len() - MAX_ORDER;
        order.drain(..extra);
    }
}

/// `order` after group `old` became `new` (a rename or a move): the group and the groups inside it
/// keep their places.
pub fn renamed(order: &mut [String], old: &str, new: &str) {
    if old == new || old.is_empty() {
        return;
    }
    let prefix = format!("{old}/");
    for o in order.iter_mut() {
        if o == old {
            *o = new.to_string();
        } else if let Some(rest) = o.strip_prefix(&prefix) {
            *o = format!("{new}/{rest}");
        }
    }
}

/// Where a group dragged onto `target`'s header goes: next to `target`, or next to the group
/// above it at a level `moved` already sits in or under, so a drag reorders and can take a group
/// out of the group it sits in, never into another. `None`: the drop means nothing (onto itself or
/// a group inside it).
pub fn drop_place<'a>(moved: &str, target: &'a str) -> Option<&'a str> {
    let inside = |outer: Option<&str>, inner: Option<&str>| match (outer, inner) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(a), Some(b)) => in_subtree(b, a),
    };
    let mut t = target;
    for _ in 0..MAX_DEPTH {
        if inside(parent(t), parent(moved)) {
            break;
        }
        t = parent(t)?;
    }
    (!in_subtree(t, moved)).then_some(t)
}

/// A short hash of `order` (the lists built from it are rebuilt when it changes).
pub fn hash(order: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    order.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(paths: &[(&str, bool)]) -> BTreeMap<String, (bool, bool)> {
        paths.iter().map(|(p, builtin)| (p.to_string(), (*builtin, !*builtin))).collect()
    }

    #[test]
    fn groups_go_depth_first_by_name_until_the_user_places_them() {
        let g = groups(&[("Wedding", false), ("Color", true), ("Studio/Enhance AI", false), ("Studio", false), ("adobe", true)]);
        assert_eq!(ordered(&g, &[], false), ["adobe", "Color", "Studio", "Studio/Enhance AI", "Wedding"]);
        // the user's own first
        assert_eq!(ordered(&g, &[], true), ["Studio", "Studio/Enhance AI", "Wedding", "adobe", "Color"]);
        // placed by the user: Wedding first, the rest after it by name
        let mut order = Vec::new();
        let level = ordered(&g, &order, false).into_iter().filter(|p| parent(p).is_none()).collect::<Vec<_>>();
        place(&mut order, &level, "Wedding", "adobe", false);
        assert_eq!(ordered(&g, &order, false), ["Wedding", "adobe", "Color", "Studio", "Studio/Enhance AI"]);
        // and the option doesn't undo it
        assert_eq!(ordered(&g, &order, true), ["Wedding", "adobe", "Color", "Studio", "Studio/Enhance AI"]);
    }

    #[test]
    fn place_puts_a_group_before_or_after_another() {
        let level: Vec<String> = ["A", "B", "C", "D"].iter().map(|s| s.to_string()).collect();
        let mut order = Vec::new();
        place(&mut order, &level, "D", "B", false);
        assert_eq!(order, ["A", "D", "B", "C"]);
        place(&mut order, &["A", "D", "B", "C"].map(String::from), "A", "C", true);
        assert_eq!(order, ["D", "B", "C", "A"]);
        place(&mut order, &["D", "B", "C", "A"].map(String::from), "A", "A", true);
        assert_eq!(order, ["D", "B", "C", "A"], "onto itself: nothing");
    }

    #[test]
    fn a_drop_never_puts_a_group_inside_another() {
        // top level onto a nested group: next to the group it sits in
        assert_eq!(drop_place("Wedding", "Studio/Enhance AI"), Some("Studio"));
        // a nested group onto a top-level one: out to the top level
        assert_eq!(drop_place("Studio/Enhance AI", "Wedding"), Some("Wedding"));
        // siblings
        assert_eq!(drop_place("Studio/A", "Studio/B"), Some("Studio/B"));
        // another branch at the same depth: next to that branch's top group, never inside it
        assert_eq!(drop_place("Studio/A", "Other/B"), Some("Other"));
        // onto itself or a group inside it
        assert_eq!(drop_place("Studio", "Studio/Enhance AI"), None);
        assert_eq!(drop_place("Studio", "Studio"), None);
    }

    #[test]
    fn a_subtree_is_the_group_and_what_is_inside_it_by_whole_parts() {
        for (path, root) in [("Studio", "Studio"), ("Studio/A", "Studio"), ("Studio/A/B", "Studio/A"), ("", "")] {
            assert!(in_subtree(path, root), "{path:?} in {root:?}");
        }
        for (path, root) in [("Studio2", "Studio"), ("Studio", "Studio/A"), ("Other/Studio", "Studio"), ("Studio", ""), ("", "Studio")] {
            assert!(!in_subtree(path, root), "{path:?} not in {root:?}");
        }
    }

    #[test]
    fn a_rename_keeps_the_places() {
        let mut order: Vec<String> = ["A", "Studio", "Studio/Enhance AI", "StudioX"].iter().map(|s| s.to_string()).collect();
        renamed(&mut order, "Studio", "Sculpted");
        assert_eq!(order, ["A", "Sculpted", "Sculpted/Enhance AI", "StudioX"]);
    }
}
