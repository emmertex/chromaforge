//! Library-wide keyword tree (`parent|child|grandchild`), case-insensitive rename/delete/merge
//! (emitted as one [`Op::Batch`] of [`Op::SetMeta`]s), and keyword list attributes ([`KeywordInfo`]).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::{Catalog, CatalogError, Meta, Op, Result};

pub const SEP: char = '|';

/// Normalize: trim levels, drop empties, cap at [`MAX_TREE_LEVELS`] (prevents stack overflow on deep input).
pub fn clean(k: &str) -> String {
    levels(k).collect::<Vec<_>>().join("|")
}

/// Trimmed non-empty levels, capped at [`MAX_TREE_LEVELS`].
pub fn levels(k: &str) -> impl Iterator<Item = &str> {
    k.split(SEP).map(str::trim).filter(|s| !s.is_empty()).take(MAX_TREE_LEVELS)
}

/// Convert typed `parent > child` or `child < parent` to `|`-separated; mixed `>`/`<` is kept literal.
pub fn typed_path(typed: &str) -> String {
    match (typed.contains('>'), typed.contains('<')) {
        (true, false) => typed.replace('>', "|"),
        (false, true) => typed.rsplit('<').collect::<Vec<_>>().join("|"),
        _ => typed.to_string(),
    }
}

/// Case-insensitive equality (full Unicode).
pub fn same(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// `k` is `parent` or a descendant (`parent|…`), case-insensitive.
pub fn is_under(k: &str, parent: &str) -> bool {
    // ASCII fast-path avoids allocation; non-ASCII uses Unicode case folding.
    if k.is_ascii() && parent.is_ascii() {
        let (k, p) = (k.as_bytes(), parent.as_bytes());
        return k.get(..p.len()).is_some_and(|head| head.eq_ignore_ascii_case(p)) && k.get(p.len()).is_none_or(|&c| char::from(c) == SEP);
    }
    let (k, p) = (k.to_lowercase(), parent.to_lowercase());
    k == p || k.strip_prefix(&p).is_some_and(|rest| rest.starts_with(SEP))
}

/// Sorted, lower-cased distinct keywords for O(log n) [`UsedKeywords::has_under`] queries.
pub(crate) struct UsedKeywords {
    sorted: Vec<String>,
    #[cfg(test)]
    probes: std::cell::Cell<usize>,
}

impl UsedKeywords {
    pub(crate) fn of<'a>(keywords: impl Iterator<Item = &'a str>) -> UsedKeywords {
        // (one entry per distinct spelling before lower-casing: a library repeats the same few keywords on every photo)
        let distinct: std::collections::HashSet<&str> = keywords.collect();
        let mut sorted: Vec<String> = distinct.into_iter().map(str::to_lowercase).collect();
        sorted.sort_unstable();
        sorted.dedup();
        UsedKeywords {
            sorted,
            #[cfg(test)]
            probes: std::cell::Cell::new(0),
        }
    }

    /// The first position whose keyword is not below `key` in byte order.
    fn lower_bound(&self, key: &str) -> usize {
        let (mut lo, mut hi) = (0, self.sorted.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            #[cfg(test)]
            self.probes.set(self.probes.get() + 1);
            if self.sorted.get(mid).is_some_and(|k| k.as_str() < key) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Whether some keyword is `parent` or under it: what `keywords.any(|k| is_under(k, parent))` says.
    pub(crate) fn has_under(&self, parent: &str) -> bool {
        let p = parent.to_lowercase();
        // `p` itself comes first among the keywords that start with it …
        if self.sorted.get(self.lower_bound(&p)).is_some_and(|k| *k == p) {
            return true;
        }
        // … and the ones below it (`p|…`) lie together from the first one not before `p|`
        let below = format!("{p}{SEP}");
        self.sorted.get(self.lower_bound(&below)).is_some_and(|k| k.starts_with(&below))
    }
}

/// Replace `from` prefix of `k` with `to` by level count (byte lengths can differ under case folding, e.g. ẞ/ß).
pub fn reparent(k: &str, from: &str, to: &str) -> String {
    let skip = from.split(SEP).filter(|s| !s.trim().is_empty()).count();
    let rest: Vec<&str> = k.split(SEP).filter(|s| !s.trim().is_empty()).skip(skip).collect();
    std::iter::once(to).filter(|t| !t.is_empty()).chain(rest).collect::<Vec<_>>().join("|")
}

/// Sidecar keyword lists ([`to_file`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileKeywords {
    /// For `dc:subject`: every level of every keyword, deduplicated.
    pub flat: Vec<String>,
    /// For `lr:hierarchicalSubject`: full paths when any keyword has levels, else empty.
    pub hierarchical: Vec<String>,
}

/// Format keywords for sidecar (`dc:subject` + `lr:hierarchicalSubject`), inverse of [`from_file`].
/// Applies no export options; includes flat keywords in `hierarchical` when any path has levels.
pub fn to_file(keywords: &[String]) -> FileKeywords {
    let mut paths: Vec<String> = keywords.iter().map(|k| clean(k)).collect();
    dedupe(&mut paths);
    let mut flat: Vec<String> = paths.iter().flat_map(|p| p.split(SEP).map(str::to_string)).collect();
    dedupe(&mut flat);
    let hierarchical = if paths.iter().any(|p| p.contains(SEP)) { paths } else { Vec::new() };
    FileKeywords { flat, hierarchical }
}

/// Parse sidecar `dc:subject` + `lr:hierarchicalSubject` into deduplicated cleaned keywords,
/// splitting multi-line entries and dropping flat names already present as hierarchical levels.
pub fn from_file(flat: &[String], hierarchical: &[String]) -> Vec<String> {
    let lines = |v: &[String]| -> Vec<String> { v.iter().flat_map(|k| split_lines(k)).collect() };
    let (flat, hierarchical) = (lines(flat), lines(hierarchical));
    let mut out: Vec<String> = hierarchical.iter().map(|k| clean(k)).filter(|k| !k.is_empty()).collect();
    // One lowered set of every hierarchical level, not a search of `hierarchical` for each flat
    // keyword: disjoint lists from sidecars made the old approach quadratic in both (CWE-407), and
    // `same` allocates two lower-cased strings per comparison.
    let levels: std::collections::HashSet<String> = hierarchical.iter().flat_map(|h| h.split(SEP).map(|l| l.trim().to_lowercase())).collect();
    out.extend(flat.iter().map(|k| clean(k)).filter(|k| !k.is_empty()).filter(|k| !levels.contains(&k.to_lowercase())));
    dedupe(&mut out);
    out
}

/// The keywords of one metadata entry: one a line (any of `\r`, `\n`, the Unicode line and
/// paragraph separators), blank lines dropped.
pub fn split_lines(k: &str) -> Vec<String> {
    k.split(['\r', '\n', '\u{2028}', '\u{2029}']).map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// `text` on one line: line breaks become spaces (a name drawn in a row must never spill over
/// the rows around it).
pub fn one_line(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
        std::borrow::Cow::Owned(split_lines(text).join(" "))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Max nesting in a keyword list file.
pub const MAX_LEVELS: usize = 64;

/// Cap on total path bytes in a keyword list file (CWE-400).
pub const MAX_LIST_PATH_BYTES: usize = 64 << 20; // 64 MiB

/// Max tree depth (recursive walks).
pub const MAX_TREE_LEVELS: usize = 128;

/// A keyword list as written by [`Catalog::keyword_list_text`]: the file's text, the keywords in
/// it (paths), and what the format can't hold and so is left out (a keyword, with those inside it,
/// as its path; a synonym as `path {synonym}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeywordListFile {
    pub text: String,
    pub written: Vec<String>,
    pub unwritable: Vec<String>,
}

/// Read a keyword list file (Lightroom Classic's format): a keyword a line, those inside it
/// indented one tab more, a synonym in braces on a line of its own under its keyword, a keyword
/// left out of export in square brackets. Gives each keyword's path and attributes, in the order of
/// the file; a keyword twice is one. A line it can't read is an error that says which.
pub fn parse_keyword_list(text: &str) -> Result<Vec<(String, KeywordInfo)>> {
    let bad = |n: usize, why: &str| CatalogError::Invalid(format!("line {n}: {why}"));
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Windows, Unix and classic Mac line ends alike
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<(String, KeywordInfo)> = Vec::new();
    // where each keyword is in `out`, by lower-case path (a search of `out` per line was quadratic)
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    // synonyms already accepted, by keyword (a search of each keyword's growing synonym list per
    // line was quadratic and re-allocated both spellings every comparison — CWE-407)
    let mut synonyms: std::collections::HashMap<usize, std::collections::HashSet<String>> = std::collections::HashMap::new();
    // the keyword at each level above the line: its path and where it is in `out`
    let mut above: Vec<(String, usize)> = Vec::new();
    // bytes of full paths spelled out so far, checked against `MAX_LIST_PATH_BYTES` before each
    let mut path_bytes = 0usize;
    for (i, line) in text.split('\n').enumerate() {
        let n = i + 1;
        if line.trim().is_empty() {
            continue;
        }
        let depth = line.chars().take_while(|c| *c == '\t').count();
        let rest = line.trim_start_matches('\t');
        // levels are tabs: spaces would flatten the hierarchy without a word
        if rest.starts_with(' ') {
            return Err(bad(n, "keywords are indented with tabs, one per level, not spaces"));
        }
        if rest.chars().any(char::is_control) {
            return Err(bad(n, "a control character in a keyword"));
        }
        let body = rest.trim();
        if let Some(synonym) = body.strip_prefix('{').and_then(|b| b.strip_suffix('}')) {
            let Some(at) = depth.checked_sub(1).and_then(|d| above.get(d)).map(|(_, at)| *at) else {
                return Err(bad(n, "a synonym (in braces) goes one tab under its keyword"));
            };
            let synonym = synonym.trim();
            if synonym.contains(SEP) {
                return Err(bad(n, "“|” separates a keyword's levels: a synonym can't hold one"));
            }
            if !synonym.is_empty()
                && synonyms.entry(at).or_default().insert(synonym.to_lowercase())
                && let Some((_, info)) = out.get_mut(at)
            {
                info.synonyms.push(synonym.to_string());
            }
            continue;
        }
        if depth > above.len() {
            return Err(bad(n, "indented more than one tab below the keyword above it"));
        }
        if depth >= MAX_LEVELS {
            return Err(bad(n, &format!("keywords nest {MAX_LEVELS} levels deep at most")));
        }
        let (name, left_out) = match body.strip_prefix('[').and_then(|b| b.strip_suffix(']')) {
            Some(name) => (name.trim(), true),
            None => (body, false),
        };
        if name.is_empty() {
            return Err(bad(n, "a keyword needs a name"));
        }
        if name.contains(SEP) {
            return Err(bad(n, "“|” separates a keyword's levels: a name can't hold one"));
        }
        above.truncate(depth);
        let parent_len = above.last().map_or(0, |(parent, _)| parent.len().saturating_add(1));
        path_bytes = path_bytes.saturating_add(parent_len.saturating_add(name.len()));
        if path_bytes > MAX_LIST_PATH_BYTES {
            return Err(bad(n, &format!("the keywords' full paths come to more than {} MiB", MAX_LIST_PATH_BYTES >> 20)));
        }
        let path = match above.last() {
            Some((parent, _)) => format!("{parent}{SEP}{name}"),
            None => name.to_string(),
        };
        let at = match index.get(&path.to_lowercase()) {
            Some(at) => *at,
            None => {
                out.push((path.clone(), KeywordInfo::default()));
                index.insert(path.to_lowercase(), out.len() - 1);
                out.len() - 1
            }
        };
        if left_out && let Some((_, info)) = out.get_mut(at) {
            info.include_on_export = false;
        }
        // as first spelled: the keywords inside a repeat take that spelling
        let spelled = out.get(at).map_or(path, |(p, _)| p.clone());
        above.push((spelled, at));
    }
    Ok(out)
}

/// The keyword of `from` that `k` is under, the closest one when several are (`a|b` before `a`).
pub fn closest<'a>(k: &str, from: &'a [String]) -> Option<&'a String> {
    from.iter().filter(|f| is_under(k, f)).max_by_key(|f| f.split(SEP).count())
}

/// Add each of `more` to `synonyms` that isn't there in any case, in order. One lowered set of
/// what is there, not a search of the growing list per synonym: an imported list can give a
/// keyword many synonyms, and the search was quadratic in them (CWE-407).
fn merge_synonyms(synonyms: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    let mut seen: std::collections::HashSet<String> = synonyms.iter().map(|s| s.to_lowercase()).collect();
    synonyms.extend(more.into_iter().filter(|s| seen.insert(s.to_lowercase())));
}

/// Keep the first of case-insensitively equal keywords.
fn dedupe(v: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|k| !k.is_empty() && seen.insert(k.to_lowercase()));
}

/// What the keyword list knows about a keyword besides the photos that carry it: Lightroom
/// Classic's keyword tag options. A keyword is listed when it was created on its own or given
/// attributes; one that only photos carry has the defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeywordInfo {
    /// Other words for it, exported with it (when `export_synonyms`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub synonyms: Vec<String>,
    /// Written into exported files at all.
    #[serde(default = "yes")]
    pub include_on_export: bool,
    /// The keywords containing it are exported with it (`travel|italy` also gives `travel`).
    #[serde(default = "yes")]
    pub export_containing: bool,
    #[serde(default = "yes")]
    pub export_synonyms: bool,
    /// The keyword names a person.
    #[serde(default)]
    pub person: bool,
    /// New keywords go inside this one (Put New Keywords Inside This Keyword): one keyword at
    /// most, see [`Catalog::default_keyword_parent`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_keywords_inside: bool,
}

fn yes() -> bool {
    true
}

impl Default for KeywordInfo {
    fn default() -> Self {
        KeywordInfo {
            synonyms: Vec::new(),
            include_on_export: true,
            export_containing: true,
            export_synonyms: true,
            person: false,
            new_keywords_inside: false,
        }
    }
}

/// A keyword in the library's keyword list: its path as written and its attributes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedKeyword {
    pub path: String,
    pub info: KeywordInfo,
}

/// A photo's keywords as an exported file carries them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportKeywords {
    /// Names, flat (`dc:subject`): each keyword's own, the keywords containing it and synonyms, as
    /// their options say.
    pub flat: Vec<String>,
    /// Full paths (`lr:hierarchicalSubject`).
    pub hierarchical: Vec<String>,
}

/// One node of the keyword tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeywordNode {
    /// This level's name (`italy`).
    pub name: String,
    /// The full keyword (`travel|italy`).
    pub path: String,
    /// Photos (not deleted) with this keyword or one below it.
    pub count: usize,
    pub children: Vec<KeywordNode>,
}

impl Catalog {
    /// The keyword tree: every keyword level with photo counts, sorted by name (case-insensitive).
    pub fn keyword_tree(&self) -> Vec<KeywordNode> {
        self.keyword_tree_shared().as_ref().clone()
    }

    /// [`Catalog::keyword_tree`] without copying it: built from the keyword index on first use and
    /// kept until an op that can change a keyword drops it, so asking again is free.
    pub fn keyword_tree_shared(&self) -> std::sync::Arc<Vec<KeywordNode>> {
        self.cached_keyword_tree(|| std::sync::Arc::new(self.keyword_index().tree(self)))
    }

    /// `SetMeta` ops for every photo whose keywords `f` changes.
    fn keyword_ops(&self, f: impl Fn(&[String]) -> Vec<String>) -> Vec<Op> {
        self.photos()
            .filter_map(|p| {
                let mut kws = f(&p.meta.keywords);
                dedupe(&mut kws);
                (kws != p.meta.keywords).then(|| Op::SetMeta { id: p.id, meta: Box::new(Meta { keywords: kws, ..p.meta.clone() }) })
            })
            .collect()
    }

    /// `SetKeyword` ops turning the keyword list into what `f` makes of it (lower-case path →
    /// listing): what it no longer has is taken off first, then what is new or changed is set.
    fn list_ops(&self, f: impl FnOnce(&mut BTreeMap<String, ListedKeyword>)) -> Vec<Op> {
        let before = &self.keyword_list;
        let mut after = before.clone();
        f(&mut after);
        let gone = before.iter().filter(|(k, _)| !after.contains_key(*k)).map(|(_, l)| Op::SetKeyword { path: l.path.clone(), info: None });
        let set = after
            .iter()
            .filter(|(k, l)| before.get(*k) != Some(*l))
            .map(|(_, l)| Op::SetKeyword { path: l.path.clone(), info: Some(l.info.clone()) });
        gone.chain(set).collect()
    }

    /// The keyword list once the keywords under each of `from` move to `to`: a listing landing on
    /// one already there merges into it (that one's attributes stay, the synonyms gather).
    fn list_move_ops(&self, from: &[String], to: &str) -> Vec<Op> {
        self.list_ops(|list| {
            // every moving listing leaves first, then each lands: one landing where another is
            // about to leave isn't merged into it
            let moving: Vec<String> = list.iter().filter(|(_, l)| closest(&l.path, from).is_some()).map(|(k, _)| k.clone()).collect();
            let left: Vec<ListedKeyword> = moving.iter().filter_map(|key| list.remove(key)).collect();
            for l in left {
                let Some(f) = closest(&l.path, from) else { continue };
                let path = reparent(&l.path, f, to);
                match list.get_mut(&path.to_lowercase()) {
                    Some(there) => {
                        there.info.new_keywords_inside |= l.info.new_keywords_inside;
                        merge_synonyms(&mut there.info.synonyms, l.info.synonyms);
                    }
                    None => {
                        list.insert(path.to_lowercase(), ListedKeyword { path, info: l.info });
                    }
                }
            }
        })
    }

    /// Rename `from` (and the keywords below it) to `to` on every photo and in the keyword list —
    /// one batch. Renaming onto an existing keyword merges the two.
    pub fn rename_keyword_ops(&self, from: &str, to: &str) -> Result<Op> {
        let (from, to) = (clean(from), clean(to));
        if from.is_empty() || to.is_empty() {
            return Err(CatalogError::Invalid("keyword names can't be empty".into()));
        }
        if is_under(&to, &from) && !same(&to, &from) {
            return Err(CatalogError::Invalid("can't move a keyword below itself".into()));
        }
        let mut ops = self.keyword_ops(|kws| kws.iter().map(|k| if is_under(k, &from) { reparent(k, &from, &to) } else { k.clone() }).collect());
        ops.extend(self.list_move_ops(std::slice::from_ref(&from), &to));
        Ok(Op::Batch { ops })
    }

    /// Remove `keyword` and the keywords below it from every photo and from the keyword list.
    pub fn delete_keyword_ops(&self, keyword: &str) -> Result<Op> {
        let k = clean(keyword);
        if k.is_empty() {
            return Err(CatalogError::Invalid("empty keyword".into()));
        }
        let mut ops = self.keyword_ops(|kws| kws.iter().filter(|x| !is_under(x, &k)).cloned().collect());
        ops.extend(self.list_ops(|list| list.retain(|_, l| !is_under(&l.path, &k))));
        Ok(Op::Batch { ops })
    }

    /// Remove several keywords (each with the keywords below it) from every photo and from the keyword list as one
    /// batch (upstream #2757). Nothing is removed when one is empty or none is named.
    pub fn delete_keywords_ops(&self, keywords: &[String]) -> Result<Op> {
        let ks: Vec<String> = keywords.iter().map(|k| clean(k)).collect();
        if ks.is_empty() || ks.iter().any(String::is_empty) {
            return Err(CatalogError::Invalid("empty keyword".into()));
        }
        let under_any = |x: &str| ks.iter().any(|k| is_under(x, k));
        let mut ops = self.keyword_ops(|kws| kws.iter().filter(|x| !under_any(x)).cloned().collect());
        ops.extend(self.list_ops(|list| list.retain(|_, l| !under_any(&l.path))));
        Ok(Op::Batch { ops })
    }

    /// Merge several keywords (with their children) into `into`.
    pub fn merge_keywords_ops(&self, from: &[String], into: &str) -> Result<Op> {
        let into = clean(into);
        let from: Vec<String> = from.iter().map(|f| clean(f)).filter(|f| !f.is_empty() && !same(f, &into)).collect();
        if into.is_empty() || from.is_empty() {
            return Err(CatalogError::Invalid("merge needs keywords and a target".into()));
        }
        if from.iter().any(|f| is_under(&into, f)) {
            return Err(CatalogError::Invalid("can't merge a keyword into one below it".into()));
        }
        let mut ops =
            self.keyword_ops(|kws| kws.iter().map(|k| closest(k, &from).map(|f| reparent(k, f, &into)).unwrap_or_else(|| k.clone())).collect());
        ops.extend(self.list_move_ops(&from, &into));
        Ok(Op::Batch { ops })
    }

    /// What exported files carry for a photo with these keywords (Lightroom Classic's keyword tag
    /// options, [`KeywordInfo`]): a keyword left out of export goes nowhere, not even as a level of
    /// another keyword's path; otherwise its name and its path (the levels that are exported), the keywords containing it that are exported themselves (unless "export
    /// containing keywords" is off) and synonyms (unless "export synonyms" is off). Each name once,
    /// whatever its case.
    pub fn export_keywords(&self, keywords: &[String]) -> ExportKeywords {
        self.export_keywords_with(keywords, false)
    }

    /// [`Self::export_keywords`]; with `without_people`, a keyword marked as a person
    /// ([`KeywordInfo::person`]) goes nowhere either, nor the containing keywords and synonyms it
    /// would have brought (Lightroom Classic's Remove Person Info).
    pub fn export_keywords_with(&self, keywords: &[String], without_people: bool) -> ExportKeywords {
        self.export_keyword_kinds(keywords, true, !without_people)
    }

    /// [`Self::export_keywords`] of the keywords marked as a person ([`KeywordInfo::person`]) when `people`, and of
    /// the others when `others`: a keyword of a kind left out goes nowhere, nor the containing keywords and synonyms
    /// it would have brought, and is no level of another keyword's path (with people alone, `People|Anna` is written
    /// `Anna`, and `People` not at all).
    pub fn export_keyword_kinds(&self, keywords: &[String], others: bool, people: bool) -> ExportKeywords {
        let defaults = KeywordInfo::default();
        let info = |path: &str| self.keyword_info(path).unwrap_or(&defaults);
        let mut out = ExportKeywords::default();
        // what each list holds, lowered: a search of the list per name was quadratic in a keyword's
        // synonyms, which an imported list sets (CWE-407)
        let (mut flat_seen, mut paths_seen) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        let push = |v: &mut Vec<String>, seen: &mut std::collections::HashSet<String>, s: &str| {
            if !s.is_empty() && seen.insert(s.to_lowercase()) {
                v.push(s.to_string());
            }
        };
        for k in keywords {
            let path = clean(k);
            let me = info(&path);
            let left_out = |i: &KeywordInfo| !i.include_on_export || if i.person { !people } else { !others };
            if path.is_empty() || left_out(me) {
                continue;
            }
            let levels: Vec<&str> = path.split(SEP).collect();
            let mut names = |at: usize, i: &KeywordInfo| {
                if let Some(name) = levels.get(at) {
                    push(&mut out.flat, &mut flat_seen, name);
                }
                if i.export_synonyms {
                    for s in &i.synonyms {
                        push(&mut out.flat, &mut flat_seen, s.trim());
                    }
                }
            };
            names(levels.len().saturating_sub(1), me);
            // the containing keywords that go out: a keyword left out of export goes nowhere, also not as a level of
            // another keyword's hierarchical path (`Places|Lisbon` with `Places` left out is written `Lisbon`, #1783)
            let mut kept: Vec<&str> = Vec::with_capacity(levels.len());
            for at in 0..levels.len().saturating_sub(1) {
                let parent = levels.get(..=at).map(|l| l.join("|")).unwrap_or_default();
                if !left_out(info(&parent))
                    && let Some(name) = levels.get(at)
                {
                    kept.push(name);
                }
            }
            if me.export_containing {
                for at in (0..levels.len().saturating_sub(1)).rev() {
                    let parent = levels.get(..=at).map(|l| l.join("|")).unwrap_or_default();
                    let pi = info(&parent);
                    if !left_out(pi) {
                        names(at, pi);
                    }
                }
            }
            if let Some(leaf) = levels.last() {
                kept.push(leaf);
            }
            push(&mut out.hierarchical, &mut paths_seen, &kept.join("|"));
        }
        out
    }

    /// The keyword list as a file (Lightroom Classic's format, [`parse_keyword_list`]): every
    /// keyword of the tree, those inside one indented a tab more, synonyms in braces under their
    /// keyword, a keyword left out of export in square brackets; by name. What the format can't hold
    /// is left out and named, so the file always reads back.
    pub fn keyword_list_text(&self) -> KeywordListFile {
        self.keyword_list_text_within(MAX_LIST_PATH_BYTES)
    }

    /// [`keyword_list_text`](Self::keyword_list_text) with the full paths written held to
    /// `max_path_bytes` as [`parse_keyword_list`] holds them: a keyword past it is named
    /// unwritable, with its subtree, so the file reads back.
    fn keyword_list_text_within(&self, max_path_bytes: usize) -> KeywordListFile {
        // a name the list would read as something else, or not at all
        fn unwritable(name: &str) -> bool {
            name.trim().is_empty()
                || name != name.trim()
                || name.chars().any(char::is_control)
                // a byte-order mark: on the first line the reader takes it for the file's own
                || name.starts_with('\u{feff}')
                || (name.starts_with('[') && name.ends_with(']'))
                || (name.starts_with('{') && name.ends_with('}'))
        }
        fn write(
            c: &Catalog,
            nodes: &[KeywordNode],
            depth: usize,
            file: &mut KeywordListFile,
            path_bytes: &mut usize,
            max_path_bytes: usize,
            parent_len: usize,
        ) {
            let tabs = "\t".repeat(depth);
            for n in nodes {
                // the keywords inside go with it: under its parent they'd be other keywords
                // (a line's full path is what the reader counts against its path budget)
                // the path the reader rebuilds from the lines written: the parent as emitted, a
                // separator, the name (a child's `n.path` can spell its parent in another case)
                let emitted = if depth == 0 { n.name.len() } else { parent_len + SEP.len_utf8() + n.name.len() };
                if depth >= MAX_LEVELS || unwritable(&n.name) || path_bytes.saturating_add(emitted) > max_path_bytes {
                    file.unwritable.push(n.path.clone());
                    continue;
                }
                *path_bytes += emitted;
                let info = c.keyword_info(&n.path).cloned().unwrap_or_default();
                if info.include_on_export {
                    file.text.push_str(&format!("{tabs}{}\n", n.name));
                } else {
                    file.text.push_str(&format!("{tabs}[{}]\n", n.name));
                }
                file.written.push(n.path.clone());
                // the reader trims synonyms and takes one per spelling: an empty one, or another's
                // in a different case, is no loss; a line break or a “|” is
                // (one lowered set, not a search of those written so far per synonym: quadratic
                // in a keyword's synonyms, which an imported list sets — CWE-407)
                let mut synonyms: std::collections::HashSet<String> = std::collections::HashSet::new();
                for s in info.synonyms.iter().map(|s| s.trim()) {
                    if s.is_empty() || synonyms.contains(&s.to_lowercase()) {
                        continue;
                    }
                    if s.chars().any(char::is_control) || s.contains(SEP) {
                        file.unwritable.push(format!("{} {{{s}}}", n.path));
                    } else {
                        synonyms.insert(s.to_lowercase());
                        file.text.push_str(&format!("{tabs}\t{{{s}}}\n"));
                    }
                }
                write(c, &n.children, depth + 1, file, path_bytes, max_path_bytes, emitted);
            }
        }
        let mut file = KeywordListFile::default();
        write(self, &self.keyword_tree(), 0, &mut file, &mut 0, max_path_bytes, 0);
        file
    }

    /// Import a keyword list (read with [`parse_keyword_list`]) — one batch: the keywords the
    /// library doesn't have are added with the list's attributes, in the library's spelling of the
    /// levels it has; those it has keep their attributes and gain the list's synonyms. Also says how
    /// many keywords were added and how many gained synonyms.
    pub fn import_keywords_ops(&self, entries: &[(String, KeywordInfo)]) -> (Op, usize, usize) {
        // every keyword the library has, by lower-case path, as it spells it: learnt once from the
        // tree (looking each line up among all the photos' keywords took minutes for big lists)
        let mut known: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        fn learn(nodes: &[KeywordNode], known: &mut std::collections::HashMap<String, String>) {
            for n in nodes {
                known.insert(n.path.to_lowercase(), n.path.clone());
                learn(&n.children, known);
            }
        }
        learn(&self.keyword_tree(), &mut known);
        // a path in the library's spelling of each level it has
        let spell = |path: &str, known: &std::collections::HashMap<String, String>| -> String {
            let levels: Vec<&str> = path.split(SEP).collect();
            let mut out = String::new();
            for (i, level) in levels.iter().enumerate() {
                if !out.is_empty() {
                    out.push(SEP);
                }
                let prefix = levels.get(..=i).map(|l| l.join("|").to_lowercase()).unwrap_or_default();
                match known.get(&prefix).and_then(|p| p.rsplit(SEP).next()) {
                    Some(name) => out.push_str(name),
                    None => out.push_str(level),
                }
            }
            out
        };
        let (mut added, mut updated) = (0, 0);
        let ops = self.list_ops(|list| {
            for (path, info) in entries {
                let path = spell(&clean(path), &known);
                let key = path.to_lowercase();
                if path.is_empty() {
                    continue;
                }
                if !known.contains_key(&key) {
                    list.insert(key.clone(), ListedKeyword { path: path.clone(), info: KeywordInfo { new_keywords_inside: false, ..info.clone() } });
                    // it and its parents are the library's now: what follows spells them so
                    let levels: Vec<&str> = path.split(SEP).collect();
                    for i in 0..levels.len() {
                        let prefix = levels.get(..=i).map(|l| l.join("|")).unwrap_or_default();
                        known.entry(prefix.to_lowercase()).or_insert(prefix);
                    }
                    added += 1;
                    continue;
                }
                // one the library has: the list's synonyms join its own (listed only if it gains some)
                let mut info_now = list.get(&key).map(|l| l.info.clone()).unwrap_or_default();
                let before = info_now.synonyms.len();
                merge_synonyms(&mut info_now.synonyms, info.synonyms.iter().cloned());
                if info_now.synonyms.len() > before {
                    let path = list.get(&key).map_or(path, |l| l.path.clone());
                    list.insert(key, ListedKeyword { path, info: info_now });
                    updated += 1;
                }
            }
        });
        (Op::Batch { ops }, added, updated)
    }

    /// The keyword is in the tree: listed or on a library photo (not one in Recently Deleted or
    /// only browsed), itself or one below it.
    pub fn has_keyword(&self, path: &str) -> bool {
        self.keyword_path(path).is_some()
    }

    /// Where a keyword typed for a photo goes: inside the default parent when it is a new name (Put
    /// New Keywords Inside This Keyword); a keyword the library has, or a path typed whole, as
    /// typed (cleaned).
    /// A path may be typed with `|`, `>` (`animal > dog`) or `<` (`dog < animal`) between levels.
    pub fn typed_keyword(&self, typed: &str) -> String {
        let k = clean(&typed_path(typed));
        match self.default_keyword_parent() {
            Some(parent) if !k.is_empty() && !k.contains(SEP) && !self.has_keyword(&k) => format!("{parent}{SEP}{k}"),
            _ => k,
        }
    }

    /// The full path of the one keyword (a level above another counts) whose own name is `name`,
    /// whatever its case; `None` when several or none are, or `name` is a path.
    pub fn keyword_named(&self, name: &str) -> Option<String> {
        let name = clean(&typed_path(name)).to_lowercase();
        if name.is_empty() || name.contains(SEP) {
            return None;
        }
        let ix = self.keyword_index();
        let mut named = ix.entries.iter().chain(&ix.levels).filter(|e| e.leaf() == name);
        let first = named.next()?;
        // (two spellings of one keyword are one keyword)
        named.all(|e| e.lower == first.lower).then(|| self.keyword_path(&first.path).unwrap_or_else(|| first.path.clone()))
    }

    /// What Return in the Add keyword box gives for `typed`: the one keyword of that name
    /// ([`Self::keyword_named`]), else [`Self::typed_keyword`].
    pub fn keyword_on_return(&self, typed: &str) -> String {
        self.keyword_named(typed).unwrap_or_else(|| self.typed_keyword(typed))
    }

    /// `path` with each level the library has spelled as the library spells it (`TRAVEL|Rome` next
    /// to `travel|italy` is `travel|Rome`).
    fn spelled(&self, path: &str) -> String {
        let levels: Vec<&str> = path.split(SEP).collect();
        let mut out = String::new();
        for (i, level) in levels.iter().enumerate() {
            let prefix = levels.get(..=i).map(|l| l.join("|")).unwrap_or_default();
            let name = self.keyword_path(&prefix).and_then(|p| p.rsplit(SEP).next().map(str::to_string)).unwrap_or_else(|| level.to_string());
            if !out.is_empty() {
                out.push(SEP);
            }
            out.push_str(&name);
        }
        out
    }

    /// The keyword new keywords go inside (Put New Keywords Inside This Keyword), if any.
    pub fn default_keyword_parent(&self) -> Option<String> {
        self.keyword_index().default_parent.clone()
    }

    /// Make `keyword` the one new keywords go inside (`None`: none) — one batch. It is listed if it
    /// wasn't, keeping the attributes it has.
    pub fn set_default_parent_ops(&self, keyword: Option<&str>) -> Result<Op> {
        let path = match keyword {
            Some(k) => Some(self.keyword_path(k).ok_or_else(|| CatalogError::Invalid(format!("no keyword “{}”", clean(k))))?),
            None => None,
        };
        Ok(Op::Batch {
            ops: self.list_ops(|list| {
                for l in list.values_mut() {
                    l.info.new_keywords_inside = false;
                }
                if let Some(path) = path {
                    let l = list.entry(path.to_lowercase()).or_insert_with(|| ListedKeyword { path, info: KeywordInfo::default() });
                    l.info.new_keywords_inside = true;
                }
            }),
        })
    }

    /// The keyword as written in the library (whatever the case of `path`): its listing, or the
    /// levels a photo's keyword spells it with. `None` when there is no such keyword.
    pub fn keyword_path(&self, path: &str) -> Option<String> {
        let k = clean(path);
        if k.is_empty() {
            return None;
        }
        if let Some(l) = self.keyword_list.get(&k.to_lowercase()) {
            return Some(l.path.clone());
        }
        // the levels of a listed keyword below it, or of a photo's
        let levels = k.split(SEP).count();
        let x = self.keyword_index().containing(&k.to_lowercase())?;
        Some(x.split(SEP).map(str::trim).filter(|s| !s.is_empty()).take(levels).collect::<Vec<_>>().join("|"))
    }

    /// Create a keyword with these attributes, and give it to `photos` — one batch. A keyword that
    /// exists already is refused.
    pub fn create_keyword_ops(&self, path: &str, info: KeywordInfo, photos: &[crate::PhotoId]) -> Result<Op> {
        let path = clean(path);
        if path.is_empty() {
            return Err(CatalogError::Invalid("keyword names can't be empty".into()));
        }
        if self.has_keyword(&path) {
            return Err(CatalogError::KeywordExists(path));
        }
        let path = self.spelled(&path);
        let mut ops = vec![Op::SetKeyword { path: path.clone(), info: Some(info) }];
        for id in photos {
            let p = self.photo(*id).ok_or(CatalogError::NoPhoto(*id))?;
            let mut meta = p.meta.clone();
            meta.keywords.push(path.clone());
            dedupe(&mut meta.keywords);
            ops.push(Op::SetMeta { id: *id, meta: Box::new(meta) });
        }
        Ok(Op::Batch { ops })
    }

    /// Move `keyword` (with the keywords below it) inside `parent`, or to the top level (`None`).
    /// It keeps its name. Onto a keyword that is there already the two merge, which only happens
    /// with `merge`; otherwise [`CatalogError::KeywordExists`].
    pub fn move_keyword_ops(&self, keyword: &str, parent: Option<&str>, merge: bool) -> Result<Op> {
        let Some(from) = self.keyword_path(keyword) else {
            return Err(CatalogError::Invalid(format!("no keyword “{}”", clean(keyword))));
        };
        let leaf = from.rsplit(SEP).next().unwrap_or(&from);
        let to = match parent.map(clean).filter(|p| !p.is_empty()) {
            Some(p) if is_under(&p, &from) => return Err(CatalogError::Invalid("can't move a keyword inside itself".into())),
            Some(p) => format!("{}{SEP}{leaf}", self.keyword_path(&p).unwrap_or(p)),
            None => leaf.to_string(),
        };
        if same(&to, &from) {
            return Ok(Op::Batch { ops: vec![] });
        }
        if !merge && self.has_keyword(&to) {
            return Err(CatalogError::KeywordExists(to));
        }
        self.rename_keyword_ops(&from, &to)
    }

    /// Rename `keyword`'s last level to `name` (it stays where it is) and set its attributes — one
    /// batch. A name that is taken is refused ([`CatalogError::KeywordExists`]): merging is its own
    /// action.
    pub fn edit_keyword_ops(&self, keyword: &str, name: &str, info: KeywordInfo) -> Result<Op> {
        let Some(from) = self.keyword_path(keyword) else {
            return Err(CatalogError::Invalid(format!("no keyword “{}”", clean(keyword))));
        };
        let name = name.trim();
        if name.is_empty() || name.contains(SEP) {
            return Err(CatalogError::Invalid("a keyword's name is one level, without “|”".into()));
        }
        let to = match from.rsplit_once(SEP) {
            Some((parent, _)) => format!("{parent}{SEP}{name}"),
            None => name.to_string(),
        };
        let mut ops = Vec::new();
        if to != from {
            if !same(&to, &from) && self.has_keyword(&to) {
                return Err(CatalogError::KeywordExists(to));
            }
            if let Op::Batch { ops: renamed } = self.rename_keyword_ops(&from, &to)? {
                ops = renamed;
            }
        }
        // set the attributes only when they change something: an unlisted keyword with the default
        // ones stays unlisted
        let now = self.keyword_info(&from).cloned();
        let changed = match &now {
            Some(now) => *now != info || to != from,
            None => info != KeywordInfo::default(),
        };
        if changed {
            ops.push(Op::SetKeyword { path: to, info: Some(info) });
        }
        Ok(Op::Batch { ops })
    }

    /// Take off the keyword list the keywords no library photo has, nor any keyword below them — one
    /// batch.
    pub fn purge_unused_keywords_ops(&self) -> Op {
        let used = UsedKeywords::of(self.photos().filter(|p| p.in_library()).flat_map(|p| p.meta.keywords.iter().map(String::as_str)));
        Op::Batch { ops: self.list_ops(|list| list.retain(|_, l| used.has_under(&l.path))) }
    }

    /// Keyword suggestions for a photo that has `current` keywords: with a typed `prefix`, the
    /// library's keywords containing it, and the levels above keywords whose own name contains it
    /// (an exact name first, then names starting with it, a keyword before those inside it);
    /// otherwise keywords that
    /// appear together with `current` on other photos, then the most used ones. Most frequent
    /// first, at most `n`, never one of `current`.
    pub fn keyword_suggestions(&self, current: &[String], prefix: &str, n: usize) -> Vec<String> {
        let ix = self.keyword_index();
        let current: std::collections::HashSet<String> = current.iter().map(|c| c.to_lowercase()).collect();
        let q = prefix.trim().to_lowercase();
        if !q.is_empty() {
            return ix.matching(&q, &current).into_iter().take(n).map(|e| e.path.clone()).collect();
        }
        let mut scored: Vec<(i64, &KeywordEntry)> = {
            // how many of the photos with one of `current` have each other keyword
            let mut co = vec![0i64; ix.entries.len()];
            let mut seen = std::collections::HashSet::new();
            for c in &current {
                for &p in ix.photos_with.get(c).into_iter().flatten() {
                    if !seen.insert(p) {
                        continue;
                    }
                    for &e in ix.photo_keywords.get(p).into_iter().flatten() {
                        if let (Some(n), Some(entry)) = (co.get_mut(e), ix.entries.get(e))
                            && !current.contains(&entry.lower)
                        {
                            *n += 1;
                        }
                    }
                }
            }
            ix.entries.iter().zip(co).filter(|(e, _)| !current.contains(&e.lower)).map(|(e, co)| (co * 1_000_000 + e.count as i64, e)).collect()
        };
        // (stable: of two spellings with the same score, the first listed)
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.lower.cmp(&b.1.lower)));
        scored.into_iter().take(n).map(|(_, e)| e.path.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synonym_merging_keeps_the_first_of_each_case_insensitive_name() {
        let mut have = vec!["Sea".to_string()];
        merge_synonyms(&mut have, ["sea", "Ocean", "OCEAN", "Surf"].map(String::from));
        assert_eq!(have, ["Sea", "Ocean", "Surf"]);
        let many: Vec<String> = (0..50_000).map(|i| format!("s{i}")).chain((0..50_000).map(|i| format!("S{i}"))).collect();
        merge_synonyms(&mut have, many);
        assert_eq!(have.len(), 3 + 50_000);
    }

    #[test]
    fn a_keyword_list_whose_paths_spell_out_too_much_is_refused() {
        // one 1 MB name, then children nesting under it: each line costs its whole path
        let long = "x".repeat(1 << 20);
        let mut text = format!("{long}\n");
        for i in 0..70 {
            text.push_str(&format!("\t{i}\n"));
        }
        // 70 lines of ~1 MiB path is 70 MiB, over the 64 MiB cap
        let e = parse_keyword_list(&text).unwrap_err().to_string();
        assert!(e.contains("full paths"), "{e}");
    }

    /// A camera preset's keyword list written as one `dc:subject` item, a keyword a line, is one
    /// keyword a line; names stay one line wherever they are drawn.
    #[test]
    fn a_list_in_one_entry_is_a_keyword_a_line() {
        let flat = vec!["Beautiful Bride\r\n Bride and Groom\r\n\r\n Happy Couple".to_string(), "Solo".to_string()];
        assert_eq!(from_file(&flat, &[]), vec!["Beautiful Bride", "Bride and Groom", "Happy Couple", "Solo"]);
        assert_eq!(from_file(&["a\nb".to_string()], &["x|a".to_string()]), vec!["x|a", "b"], "a level of a path isn't listed twice");
        assert_eq!(one_line("a\r\n b"), "a b");
        assert!(matches!(one_line("plain"), std::borrow::Cow::Borrowed(_)));
        assert!(split_lines("\r\n").is_empty());
    }
    use crate::{Filter, Photo, PhotoId, Source};

    fn lib(kws: &[&[&str]]) -> (Catalog, Vec<PhotoId>) {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for k in kws {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-01-01");
            p.meta.keywords = k.iter().map(|s| s.to_string()).collect();
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        (c, ids)
    }
    fn kws(c: &Catalog, id: PhotoId) -> Vec<String> {
        c.photo(id).unwrap().meta.keywords.clone()
    }

    /// Suggestions, offers and lookups answer from a keyword index: after any edit that changes a
    /// keyword (a photo's, the list's, a photo leaving the library) they answer for what is there
    /// now, and undoing it brings the old answers back.
    #[test]
    fn keyword_answers_follow_edits() {
        let (mut c, ids) = lib(&[&["travel|italy", "sea"], &["travel|italy"]]);
        let ask = |c: &Catalog| {
            (c.keyword_suggestions(&["sea".into()], "", 9), c.keyword_suggestions(&[], "ro", 9), c.keyword_path("TRAVEL"), c.default_keyword_parent())
        };
        let before = ask(&c);
        assert_eq!(before.0, ["travel|italy"]);
        assert!(before.1.is_empty() && before.2.as_deref() == Some("travel") && before.3.is_none());

        let mut meta = c.photo(ids[0]).unwrap().meta.clone();
        meta.keywords.push("Places|Rome".into());
        let undo_meta = c.apply(Op::SetMeta { id: ids[0], meta: Box::new(meta) }).unwrap();
        assert_eq!(c.keyword_suggestions(&["sea".into()], "", 9), ["travel|italy", "Places|Rome"]);
        assert_eq!(c.keyword_suggestions(&[], "ro", 9), ["Places|Rome"]);
        assert_eq!(c.keyword_path("places").as_deref(), Some("Places"));

        let info = KeywordInfo { new_keywords_inside: true, ..KeywordInfo::default() };
        let undo_list = c.apply(Op::SetKeyword { path: "Inbox|Rover".into(), info: Some(info) }).unwrap();
        assert_eq!(c.default_keyword_parent().as_deref(), Some("Inbox|Rover"));
        assert!(c.has_keyword("inbox"));
        assert_eq!(c.keyword_suggestions(&[], "ro", 9), ["Places|Rome", "Inbox|Rover"]);

        let undo_gone = c.apply(Op::SetDeleted { id: ids[0], deleted: true }).unwrap();
        assert!(!c.has_keyword("places"), "only a photo out of the library had it");
        assert!(c.keyword_suggestions(&["sea".into()], "", 9).iter().all(|k| k != "Places|Rome"));

        for undo in [undo_gone, undo_list, undo_meta] {
            c.apply(undo).unwrap();
        }
        assert_eq!(ask(&c), before);
    }

    fn depth(nodes: &[KeywordNode]) -> usize {
        let (mut d, mut at) = (0, nodes);
        while let Some(n) = at.first() {
            d += 1;
            at = &n.children;
        }
        d
    }

    #[test]
    fn a_keyword_thousands_of_levels_deep_does_not_overflow_the_tree() {
        // run on a 1 MiB stack, as Windows gives the main thread: once a level a frame, this overflowed
        let deep = vec!["a"; 100_000].join("|");
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                let (c, _) = lib(&[&[deep.as_str()]]);
                let t = c.keyword_tree();
                assert_eq!(depth(&t), MAX_TREE_LEVELS);
                let file = c.keyword_list_text();
                assert_eq!(parse_keyword_list(&file.text).unwrap().len(), MAX_LEVELS);
                let (_, added, _) = c.import_keywords_ops(&[(deep.clone(), KeywordInfo::default())]);
                // the same keyword, as deep as the tree keeps it: the library has it
                assert_eq!(added, 0);
                drop(t);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn a_files_keyword_keeps_its_first_levels_only() {
        let deep = (0..1000).map(|i| i.to_string()).collect::<Vec<_>>().join("|");
        let kept = from_file(&[], &[deep]);
        assert_eq!(kept[0].split(SEP).count(), MAX_TREE_LEVELS);
        assert!(kept[0].starts_with("0|1|2|"));
        assert_eq!(clean(" a | | b "), "a|b");
    }

    #[test]
    fn tree_counts_photos_per_level() {
        let (c, _) = lib(&[&["travel|Italy|Rome", "beach"], &["Travel|italy"], &["travel|France", "travel|italy|rome"], &["beach"]]);
        let t = c.keyword_tree();
        assert_eq!(t.iter().map(|n| (n.name.as_str(), n.count)).collect::<Vec<_>>(), vec![("beach", 2), ("travel", 3)]);
        let travel = &t[1];
        assert_eq!(travel.children.iter().map(|n| (n.path.as_str(), n.count)).collect::<Vec<_>>(), vec![("travel|France", 1), ("travel|Italy", 3)]);
        assert_eq!(travel.children[1].children[0].path, "travel|Italy|Rome");
        assert_eq!(travel.children[1].children[0].count, 2);
        // filtering by a parent finds its children
        let f = Filter { keyword: Some("travel|italy".into()), ..Default::default() };
        assert_eq!(c.query(&f, &Default::default()).len(), 3);
    }

    #[test]
    fn rename_delete_merge_are_single_undoable_batches() {
        let (mut c, ids) = lib(&[&["travel|italy|rome", "beach"], &["Travel|Italy"], &["italia", "travel|italy"], &["sea"]]);
        let before = c.to_snapshot();
        let op = c.rename_keyword_ops("travel|italy", "Europe|Italy").unwrap();
        let Op::Batch { ops } = &op else { panic!() };
        assert_eq!(ops.len(), 3, "only photos that change");
        let inv = c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["Europe|Italy|rome", "beach"]);
        assert_eq!(kws(&c, ids[1]), ["Europe|Italy"]);
        c.apply(inv).unwrap();
        assert_eq!(c.to_snapshot(), before);
        // merge `italia` into the existing hierarchical keyword: duplicates collapse
        let op = c.merge_keywords_ops(&["italia".into()], "travel|italy").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[2]), ["travel|italy"]);
        // delete removes the keyword and its children everywhere
        let op = c.delete_keyword_ops("TRAVEL").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["beach"]);
        assert!(kws(&c, ids[1]).is_empty());
        assert_eq!(c.keywords(), vec![("beach".to_string(), 1), ("sea".to_string(), 1)]);
        // invalid requests
        assert!(c.rename_keyword_ops("beach", " ").is_err());
        assert!(c.rename_keyword_ops("a", "a|b").is_err());
        assert!(c.merge_keywords_ops(&["a".into()], "a|b").is_err());
        assert_eq!(clean(" a | |b "), "a|b");
    }

    fn tree_paths(nodes: &[KeywordNode]) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        for n in nodes {
            out.push((n.path.clone(), n.count));
            out.extend(tree_paths(&n.children));
        }
        out
    }

    #[test]
    fn tree_counts_a_repeated_keyword_once_per_photo() {
        let (c, _) = lib(&[&["sea|Baltic", "sea|Baltic", "Sea|baltic"], &["sea|baltic"], &[]]);
        let t = c.keyword_tree();
        assert_eq!(tree_paths(&t), [("sea".to_string(), 2), ("sea|Baltic".to_string(), 2)]);
    }

    /// The tree as it was built before keywords' levels were worked out once per keyword: the
    /// reference the faster build must agree with.
    fn reference_tree(c: &Catalog) -> Vec<KeywordNode> {
        use std::collections::{HashMap, HashSet};
        struct Level {
            name: String,
            path: String,
            count: usize,
            parent: Option<String>,
        }
        let mut levels: HashMap<String, Level> = HashMap::new();
        let mut this_photo: HashSet<String> = HashSet::new();
        let listed: Vec<String> = c.listed_keywords().map(|k| k.path.clone()).collect();
        let photos = c.photos().filter(|p| p.in_library()).map(|p| (true, p.meta.keywords.as_slice()));
        for (counts, keywords) in std::iter::once((false, listed.as_slice())).chain(photos) {
            this_photo.clear();
            for k in keywords {
                let (mut path, mut lower, mut parent) = (String::new(), String::new(), None::<String>);
                for part in k.split(SEP).map(str::trim).filter(|s| !s.is_empty()).take(MAX_TREE_LEVELS) {
                    if !path.is_empty() {
                        path.push(SEP);
                        lower.push(SEP);
                    }
                    path.push_str(part);
                    lower.push_str(&part.to_lowercase());
                    let l = levels.entry(lower.clone()).or_insert_with(|| Level {
                        name: part.to_string(),
                        path: path.clone(),
                        count: 0,
                        parent: parent.clone(),
                    });
                    if counts && this_photo.insert(lower.clone()) {
                        l.count += 1;
                    }
                    parent = Some(lower.clone());
                }
            }
        }
        let mut kids: HashMap<Option<String>, Vec<String>> = HashMap::new();
        for (lower, l) in &levels {
            kids.entry(l.parent.clone()).or_default().push(lower.clone());
        }
        fn build(at: Option<String>, levels: &HashMap<String, Level>, kids: &mut HashMap<Option<String>, Vec<String>>) -> Vec<KeywordNode> {
            let Some(mut list) = kids.remove(&at) else { return Vec::new() };
            list.sort_by_cached_key(|l| crate::names::name_key(&levels[l].name));
            list.into_iter()
                .map(|l| {
                    let lv = &levels[&l];
                    let children = build(Some(l.clone()), levels, kids);
                    KeywordNode { name: lv.name.clone(), path: lv.path.clone(), count: lv.count, children }
                })
                .collect()
        }
        build(None, &levels, &mut kids)
    }

    /// Any library's keywords (nested, repeated, in other cases, with empty levels and spaces, some
    /// only in the keyword list, some on photos out of the library) give the tree the old build gave.
    #[test]
    fn the_tree_matches_the_reference_build() {
        use proptest::prelude::*;
        let keyword = "( ?(Sea|sea|SEA|Ä|ä|Baltic|baltic|travel|Italy|rome| )? ?\\|?){1,5}";
        let photo = (proptest::collection::vec(keyword, 0..5), any::<bool>());
        let mut runner = proptest::test_runner::TestRunner::default();
        runner
            .run(&(proptest::collection::vec(photo, 0..12), proptest::collection::vec(keyword, 0..4)), |(photos, listed)| {
                let mut c = Catalog::new();
                for (kws, deleted) in &photos {
                    let id = c.alloc_photo_id();
                    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-01-01");
                    p.meta.keywords = kws.clone();
                    p.deleted = *deleted;
                    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
                }
                for k in listed.iter().map(|k| clean(k)).filter(|k| !k.is_empty()) {
                    let _ = c.apply(Op::SetKeyword { path: k, info: Some(KeywordInfo::default()) });
                }
                prop_assert_eq!(c.keyword_tree(), reference_tree(&c));
                Ok(())
            })
            .unwrap();
    }

    /// Timings on a library the size of upstream's report (58,000 photos, 4,000 keyword levels: 2,000
    /// keywords with a child each):
    /// `<PREFIX>_PROBES=1 cargo test --release -p lcc-catalog --lib probe_keyword_tree_cost -- --nocapture`.
    #[test]
    fn probe_keyword_tree_cost() {
        if !lcc_testkit::probe("keyword tree timing probe") {
            return;
        }
        let mut c = Catalog::new();
        for i in 0..58_000u64 {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-01-01");
            p.meta.keywords = (0..6).map(|k| format!("Keyword {:05}|Child", (i * 6 + k) % 2000)).collect();
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let time = |f: &dyn Fn() -> Vec<KeywordNode>| {
            let _ = f();
            let t = std::time::Instant::now();
            for _ in 0..5 {
                std::hint::black_box(f());
            }
            t.elapsed() / 5
        };
        let new = time(&|| c.keyword_tree());
        let cold = time(&|| KeywordIndex::build(&c).tree(&c));
        let old = time(&|| reference_tree(&c));
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
        eprintln!("keyword tree 58k (kept): {:.3} ms wall", ms(new));
        eprintln!("keyword tree 58k (built with its index): {:.3} ms wall", ms(cold));
        eprintln!("keyword tree 58k (the old build): {:.3} ms wall, {:.1}x", ms(old), old.as_secs_f64() / new.as_secs_f64());
    }

    /// A keyword can be listed before any photo has it (Lightroom Classic's Create Keyword Tag):
    /// it is in the tree with no photos, its parents too, and undo takes it away.
    #[test]
    fn a_keyword_listed_with_no_photos_is_in_the_tree() {
        let (mut c, _) = lib(&[&["travel|France"]]);
        let undo = c.apply(Op::SetKeyword { path: " travel | Italy ".into(), info: Some(KeywordInfo::default()) }).unwrap();
        assert_eq!(tree_paths(&c.keyword_tree()), [("travel".to_string(), 1), ("travel|France".to_string(), 1), ("travel|Italy".to_string(), 0)]);
        assert_eq!(c.keyword_info("TRAVEL|italy"), Some(&KeywordInfo::default()), "found whatever the case");
        c.apply(undo).unwrap();
        assert_eq!(tree_paths(&c.keyword_tree()), [("travel".to_string(), 1), ("travel|France".to_string(), 1)]);
        assert_eq!(c.keyword_info("travel|Italy"), None);
    }

    /// A listed keyword needs a name, and its attributes start as Lightroom Classic's do: exported,
    /// with the keywords containing it and its synonyms; not a person.
    #[test]
    fn a_listed_keyword_needs_a_name_and_starts_exported() {
        let mut c = Catalog::new();
        assert!(c.apply(Op::SetKeyword { path: " | ".into(), info: Some(KeywordInfo::default()) }).is_err());
        let info = KeywordInfo::default();
        assert!(info.include_on_export && info.export_containing && info.export_synonyms && !info.person && info.synonyms.is_empty());
    }

    /// Changing a listed keyword's attributes is undone to the attributes it had, under the name as
    /// it was written.
    #[test]
    fn changing_a_listed_keyword_is_undone_to_what_it_was() {
        let mut c = Catalog::new();
        c.apply(Op::SetKeyword { path: "Weddings".into(), info: Some(KeywordInfo::default()) }).unwrap();
        let person = KeywordInfo { person: true, synonyms: vec!["Marriage".into()], ..KeywordInfo::default() };
        let undo = c.apply(Op::SetKeyword { path: "weddings".into(), info: Some(person.clone()) }).unwrap();
        assert_eq!(c.keyword_info("Weddings"), Some(&person));
        assert_eq!(undo, Op::SetKeyword { path: "Weddings".into(), info: Some(KeywordInfo::default()) });
        c.apply(undo).unwrap();
        assert_eq!(c.keyword_info("weddings"), Some(&KeywordInfo::default()));
    }

    fn listed(c: &Catalog) -> Vec<(String, KeywordInfo)> {
        let mut v: Vec<(String, KeywordInfo)> = c.listed_keywords().map(|k| (k.path.clone(), k.info.clone())).collect();
        v.sort_by_cached_key(|(p, _)| crate::names::name_key(p));
        v
    }

    fn with_synonyms(words: &[&str]) -> KeywordInfo {
        KeywordInfo { synonyms: words.iter().map(|w| w.to_string()).collect(), ..KeywordInfo::default() }
    }

    /// Renaming (or moving) a keyword takes its attributes and its listed children along, photos
    /// or not, in the same undo step.
    #[test]
    fn renaming_a_keyword_carries_its_listing_along() {
        let (mut c, ids) = lib(&[&["travel|italy"]]);
        c.apply(Op::SetKeyword { path: "travel".into(), info: Some(with_synonyms(&["trip"])) }).unwrap();
        c.apply(Op::SetKeyword { path: "travel|Spain".into(), info: Some(KeywordInfo::default()) }).unwrap();
        let before = c.to_snapshot();
        let op = c.rename_keyword_ops("Travel", "Places|Europe").unwrap();
        let undo = c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["Places|Europe|italy"]);
        assert_eq!(
            listed(&c),
            [("Places|Europe".to_string(), with_synonyms(&["trip"])), ("Places|Europe|Spain".to_string(), KeywordInfo::default())]
        );
        c.apply(undo).unwrap();
        assert_eq!(c.to_snapshot(), before);
    }

    /// A keyword only the list holds (no photos) can be renamed too.
    #[test]
    fn a_keyword_without_photos_can_be_renamed() {
        let mut c = Catalog::new();
        c.apply(Op::SetKeyword { path: "weddings".into(), info: Some(KeywordInfo::default()) }).unwrap();
        let op = c.rename_keyword_ops("weddings", "Events|Weddings").unwrap();
        c.apply(op).unwrap();
        assert_eq!(listed(&c), [("Events|Weddings".to_string(), KeywordInfo::default())]);
    }

    /// Merging keeps the target's attributes and adds the merged keyword's synonyms to them; a target
    /// not listed yet takes the merged keyword's attributes.
    #[test]
    fn merging_keeps_the_targets_attributes_and_gathers_synonyms() {
        let (mut c, _) = lib(&[&["holiday"], &["travel"]]);
        let person = KeywordInfo { person: true, ..with_synonyms(&["trip"]) };
        c.apply(Op::SetKeyword { path: "travel".into(), info: Some(person.clone()) }).unwrap();
        c.apply(Op::SetKeyword {
            path: "holiday".into(),
            info: Some(KeywordInfo { include_on_export: false, ..with_synonyms(&["vacation", "Trip"]) }),
        })
        .unwrap();
        let op = c.merge_keywords_ops(&["holiday".into()], "travel").unwrap();
        c.apply(op).unwrap();
        assert_eq!(listed(&c), [("travel".to_string(), KeywordInfo { person: true, ..with_synonyms(&["trip", "vacation"]) })]);
        // onto a keyword that isn't listed: it takes the merged one's attributes
        let mut c = Catalog::new();
        c.apply(Op::SetKeyword { path: "holiday".into(), info: Some(with_synonyms(&["vacation"])) }).unwrap();
        let op = c.merge_keywords_ops(&["holiday".into()], "Travel").unwrap();
        c.apply(op).unwrap();
        assert_eq!(listed(&c), [("Travel".to_string(), with_synonyms(&["vacation"]))]);
    }

    /// Deleting a keyword takes it, and the keywords below it, off the list as well as off photos.
    #[test]
    fn deleting_a_keyword_takes_it_off_the_list() {
        let (mut c, _) = lib(&[&["travel|italy"], &["beach"]]);
        for path in ["travel", "travel|spain", "beach"] {
            c.apply(Op::SetKeyword { path: path.into(), info: Some(KeywordInfo::default()) }).unwrap();
        }
        let before = c.to_snapshot();
        let op = c.delete_keyword_ops("travel").unwrap();
        let undo = c.apply(op).unwrap();
        assert_eq!(listed(&c), [("beach".to_string(), KeywordInfo::default())]);
        assert_eq!(tree_paths(&c.keyword_tree()), [("beach".to_string(), 1)]);
        c.apply(undo).unwrap();
        assert_eq!(c.to_snapshot(), before);
    }

    /// Creating a keyword lists it with its attributes, and can tag photos with it in the same undo
    /// step. A keyword that exists already (listed, or on a photo) isn't created again.
    #[test]
    fn creating_a_keyword_lists_it_and_can_tag_photos() {
        let (mut c, ids) = lib(&[&["beach"], &[]]);
        let before = c.to_snapshot();
        let op = c.create_keyword_ops("Events | Weddings", with_synonyms(&["marriage"]), &[ids[1]]).unwrap();
        let undo = c.apply(op).unwrap();
        assert_eq!(listed(&c), [("Events|Weddings".to_string(), with_synonyms(&["marriage"]))]);
        assert_eq!(kws(&c, ids[1]), ["Events|Weddings"]);
        c.apply(undo).unwrap();
        assert_eq!(c.to_snapshot(), before);
        for exists in ["BEACH", "events|weddings"] {
            if exists == "events|weddings" {
                let op = c.create_keyword_ops("Events|Weddings", KeywordInfo::default(), &[]).unwrap();
                c.apply(op).unwrap();
            }
            assert!(c.create_keyword_ops(exists, KeywordInfo::default(), &[]).is_err(), "{exists}");
        }
        assert!(c.create_keyword_ops(" | ", KeywordInfo::default(), &[]).is_err());
    }

    /// Moving a keyword nests it inside another (or takes it to the top level), with its children,
    /// on photos and in the list. It can't go inside itself or one of its children, and moving it
    /// where it already is changes nothing.
    #[test]
    fn moving_a_keyword_nests_it_inside_another() {
        let (mut c, ids) = lib(&[&["Italy|Rome"], &["Europe"]]);
        // typed in any case, the keywords keep the spelling the library has
        let op = c.move_keyword_ops("italy", Some("EUROPE"), false).unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["Europe|Italy|Rome"]);
        let op = c.move_keyword_ops("europe|italy", None, false).unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["Italy|Rome"], "back at the top level");
        assert!(c.move_keyword_ops("italy", Some("italy|rome"), false).is_err(), "inside its own child");
        assert!(c.move_keyword_ops("italy", Some("Italy"), false).is_err(), "inside itself");
        assert_eq!(c.move_keyword_ops("italy|rome", Some("italy"), false).unwrap(), Op::Batch { ops: vec![] }, "already there");
        assert!(c.move_keyword_ops("lisbon", Some("europe"), false).is_err(), "no such keyword");
    }

    /// Moving onto a name that is taken (Europe already has a Rome) merges the two, so the move
    /// asks first: refused unless merging is allowed.
    #[test]
    fn moving_onto_a_taken_name_merges_only_when_allowed() {
        let (mut c, ids) = lib(&[&["rome"], &["europe|rome"]]);
        let err = c.move_keyword_ops("rome", Some("europe"), false).unwrap_err();
        assert!(matches!(err, CatalogError::KeywordExists(ref k) if k == "europe|rome"), "{err:?}");
        let op = c.move_keyword_ops("rome", Some("europe"), true).unwrap();
        c.apply(op).unwrap();
        assert_eq!((kws(&c, ids[0]), kws(&c, ids[1])), (vec!["europe|rome".to_string()], vec!["europe|rome".to_string()]));
    }

    /// Editing a keyword renames it (its last level: it stays where it is) and sets its attributes,
    /// in one undo step. A name that is taken is refused: merging is its own action.
    #[test]
    fn editing_a_keyword_renames_it_and_sets_its_attributes() {
        let (mut c, ids) = lib(&[&["travel|italy"], &["travel|spain"]]);
        let before = c.to_snapshot();
        let person = KeywordInfo { person: true, ..KeywordInfo::default() };
        let op = c.edit_keyword_ops("travel|italy", "Italia", person.clone()).unwrap();
        let undo = c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["travel|Italia"]);
        assert_eq!(c.keyword_info("travel|italia"), Some(&person));
        c.apply(undo).unwrap();
        assert_eq!(c.to_snapshot(), before);
        // attributes alone
        let op = c.edit_keyword_ops("travel", "travel", with_synonyms(&["trip"])).unwrap();
        c.apply(op).unwrap();
        assert_eq!(listed(&c), [("travel".to_string(), with_synonyms(&["trip"]))]);
        assert!(matches!(c.edit_keyword_ops("travel|italy", "Spain", KeywordInfo::default()), Err(CatalogError::KeywordExists(_))));
        assert!(c.edit_keyword_ops("travel|italy", "a|b", KeywordInfo::default()).is_err(), "a name, not a path");
        assert!(c.edit_keyword_ops("travel|italy", "  ", KeywordInfo::default()).is_err());
    }

    /// Purging takes off the list the keywords no photo has (nor any keyword below them), in one
    /// undo step; keywords photos carry stay.
    #[test]
    fn purging_takes_unused_keywords_off_the_list() {
        let (mut c, _) = lib(&[&["travel|italy"]]);
        for path in ["travel", "travel|italy", "travel|spain", "weddings"] {
            c.apply(Op::SetKeyword { path: path.into(), info: Some(KeywordInfo::default()) }).unwrap();
        }
        let op = c.purge_unused_keywords_ops();
        c.apply(op).unwrap();
        assert_eq!(listed(&c).iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["travel", "travel|italy"]);
        assert_eq!(tree_paths(&c.keyword_tree()), [("travel".to_string(), 1), ("travel|italy".to_string(), 1)]);
    }

    /// What purging did before it was made fast: each listed keyword against every keyword on every library photo.
    fn purge_reference(c: &Catalog) -> Op {
        let used: Vec<&String> = c.photos().filter(|p| p.in_library()).flat_map(|p| p.meta.keywords.iter()).collect();
        Op::Batch { ops: c.list_ops(|list| list.retain(|_, l| used.iter().any(|k| is_under(k, &l.path)))) }
    }

    /// Purging gives exactly what the plain keyword-by-keyword test gives (same keywords taken off, same ops in the
    /// same order), over keywords that are hard for it: letters whose case changes their length, a lower-case form of
    /// more than one character, empty and padded levels, a leading or doubled separator, one keyword that is the start
    /// of another's name without being its parent (`ab` and `ab|c` against `abc`).
    #[test]
    fn purging_gives_what_the_plain_test_gives() {
        const CONTINUATIONS: [&str; 6] = ["é", "~", "}", "\u{7f}", "b", " "];
        const PIECES: [&str; 14] = ["a", "A", "ab", "AB", "abc", "ß", "ẞ", "SS", "İ", "i̇", " x ", "", "é", "É"];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let word = |next: &mut dyn FnMut(usize) -> usize| -> String {
            let levels = 1 + next(4);
            // (some levels continue with a character right after the name, no separator: `ab` listed, `abé` or `ab~`
            // used, which sort after `ab|…` and must not count as below it)
            (0..levels)
                .map(|_| {
                    let mut level = PIECES[next(PIECES.len())].to_string();
                    if next(4) == 0 {
                        level.push_str(CONTINUATIONS[next(CONTINUATIONS.len())]);
                    }
                    level
                })
                .collect::<Vec<_>>()
                .join("|")
        };
        let (mut taken_off, mut kept) = (0, 0);
        for round in 0..300 {
            let empty: Vec<&[&str]> = vec![&[]; 1 + next(5)];
            let (mut c, ids) = lib(&empty);
            for id in &ids {
                let mut meta = c.photo(*id).unwrap().meta.clone();
                meta.keywords = (0..next(5)).map(|_| word(&mut next)).collect();
                c.apply(Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
            }
            // a photo in Recently Deleted holds no keyword for the purge, whatever it carries
            if round % 7 == 0 {
                c.apply(Op::SetDeleted { id: ids[0], deleted: true }).unwrap();
            }
            for _ in 0..next(12) {
                let path = word(&mut next);
                // (a listed path is what the keyword list holds: a clean one, or any text a hand-edited list may carry)
                let _ = c.apply(Op::SetKeyword { path, info: Some(KeywordInfo::default()) });
            }
            let want = purge_reference(&c);
            assert_eq!(c.purge_unused_keywords_ops(), want, "round {round}: {:?}", c.keyword_list.keys().collect::<Vec<_>>());
            if let Op::Batch { ops } = &want {
                taken_off += ops.len();
                kept += c.keyword_list.len().saturating_sub(ops.len());
            }
        }
        assert!(taken_off > 100 && kept > 100, "the rounds exercise both outcomes ({taken_off} taken off, {kept} kept)");
    }

    /// A keyword that only starts with a listed keyword's letters is not below it: `café` does not keep `caf`, whatever
    /// sorts between them (`é` is above `|`, so `café` sorts after every `caf|…`).
    #[test]
    fn a_keyword_that_continues_a_listed_name_does_not_keep_it() {
        let (mut c, _) = lib(&[&["café"], &["ab~"], &["ab}c"], &["Ab"]]);
        for path in ["caf", "café", "ab", "ab~", "AB|c", "ab}c", "ab}"] {
            c.apply(Op::SetKeyword { path: path.into(), info: Some(KeywordInfo::default()) }).unwrap();
        }
        let op = c.purge_unused_keywords_ops();
        assert_eq!(op, purge_reference(&c));
        c.apply(op).unwrap();
        let kept: Vec<String> = listed(&c).iter().map(|(p, _)| p.clone()).collect();
        // `ab` is kept by `Ab`, the others listed and used themselves; `caf` (only `café` continues it), `AB|c` and `ab}` have nothing
        assert_eq!(kept, ["ab", "ab}c", "ab~", "café"]);
    }

    /// The cost of purging follows the keywords photos carry and the keywords listed, not their product: the work done
    /// is counted (comparisons), not timed. 20,000 photos with 6 keywords each (120,000 occurrences of 1,400 distinct
    /// ones) against 3,000 listed keywords took the plain test 3,000 x 120,000 steps.
    #[test]
    fn purging_work_follows_the_sum_not_the_product() {
        let mut keywords: Vec<String> = Vec::new();
        for i in 0..200 {
            for k in 0..6 {
                keywords.push(format!("Used{i}|child{k}"));
            }
            keywords.push(format!("Used{i}"));
        }
        let occurrences = 20_000 * 6;
        let used = UsedKeywords::of((0..occurrences).map(|n| keywords[n % keywords.len()].as_str()));
        assert_eq!(used.sorted.len(), keywords.len(), "one entry per distinct keyword, not per occurrence");
        let listed: Vec<String> = (0..3_000).map(|i| if i % 3 == 0 { format!("used{}", i % 200) } else { format!("neverused{i}") }).collect();
        let kept = listed.iter().filter(|p| used.has_under(p)).count();
        assert_eq!(kept, 1_000, "the used ones kept, the rest taken off");
        // two bisections of ~log2(1,400) = 11 steps per listed keyword
        let bound = listed.len() * 2 * (usize::BITS - used.sorted.len().leading_zeros()) as usize;
        assert!(used.probes.get() <= bound, "{} comparisons for {} listed keywords (bound {bound})", used.probes.get(), listed.len());
        assert!(used.probes.get() * 1_000 < listed.len() * occurrences, "far under listed x occurrences");
    }

    /// `is_under` is "the keyword, or one of its levels below": a keyword that merely starts with the parent's letters
    /// (`travelogue` for `travel`) is a sibling, whatever the case.
    #[test]
    fn a_keyword_that_only_starts_with_the_parents_letters_is_not_under_it() {
        for (k, parent, under) in [
            ("travel", "travel", true),
            ("travel|italy", "travel", true),
            ("travel|italy|rome", "travel", true),
            ("Travel|Italy", "travel", true),
            ("TRAVEL|ITALY", "tRaVeL", true),
            ("travel|italy|rome", "travel|italy", true),
            ("travelogue", "travel", false),
            ("travelogue|italy", "travel", false),
            ("travel2", "travel", false),
            ("travel-italy", "travel", false),
            ("Travelogue", "travel", false),
            ("travel|italy", "travel|ita", false),
            ("travel|italy", "travel|italy|rome", false),
            ("travel", "travel|italy", false),
            ("trave", "travel", false),
        ] {
            assert_eq!(is_under(k, parent), under, "{k:?} under {parent:?}");
        }
        let from = ["cat".to_string(), "dog|pup".to_string()];
        assert_eq!(closest("catalog", &from), None, "a sibling is not the closest parent");
        assert_eq!(closest("cat|tiger", &from).map(String::as_str), Some("cat"));
        assert_eq!(closest("dog|pupil", &from), None);
    }

    /// Every command that acts on "the keyword and what is below it" leaves a keyword that only starts with its letters
    /// alone: the keyword (and its levels, any case) is taken, `catalog` is not.
    #[test]
    fn keyword_commands_leave_a_sibling_that_starts_with_the_same_letters_alone() {
        let fresh = || lib(&[&["cat", "beach"], &["Cat|tiger"], &["catalog"], &["catalog|index", "cat|lion"], &["cats"]]);
        // delete
        let (mut c, ids) = fresh();
        let op = c.delete_keyword_ops("CAT").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["beach"]);
        assert!(kws(&c, ids[1]).is_empty());
        assert_eq!(kws(&c, ids[2]), ["catalog"], "delete: catalog stays");
        assert_eq!(kws(&c, ids[3]), ["catalog|index"], "delete: catalog|index stays, cat|lion goes");
        assert_eq!(kws(&c, ids[4]), ["cats"], "delete: cats stays");
        let (mut c, ids) = fresh();
        let op = c.delete_keywords_ops(&["cat".to_string()]).unwrap();
        c.apply(op).unwrap();
        assert_eq!((kws(&c, ids[2]), kws(&c, ids[3]), kws(&c, ids[4])), (vec!["catalog".into()], vec!["catalog|index".into()], vec!["cats".into()]));
        assert!(kws(&c, ids[1]).is_empty(), "delete several: the levels below go");
        // rename: only the keyword and its levels, and `cat` may become `catalog` (not "below itself")
        let (mut c, ids) = fresh();
        let op = c.rename_keyword_ops("cat", "dog").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["dog", "beach"]);
        assert_eq!(kws(&c, ids[1]), ["dog|tiger"]);
        assert_eq!(
            (kws(&c, ids[2]), kws(&c, ids[3]), kws(&c, ids[4])),
            (vec!["catalog".into()], vec!["catalog|index".into(), "dog|lion".into()], vec!["cats".into()])
        );
        let (mut c, ids) = fresh();
        let op = c.rename_keyword_ops("cat", "catalog").expect("a longer name that starts with the old one is not below it");
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[1]), ["catalog|tiger"]);
        assert_eq!(kws(&c, ids[4]), ["cats"]);
        // merge: into a keyword that starts with the same letters
        let (mut c, ids) = fresh();
        let op = c.merge_keywords_ops(&["cat".to_string()], "catalog").expect("catalog is not below cat");
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["catalog", "beach"]);
        assert_eq!(kws(&c, ids[1]), ["catalog|tiger"]);
        assert_eq!(kws(&c, ids[4]), ["cats"], "merge: cats is not cat's child");
        assert!(c.merge_keywords_ops(&["cat".to_string()], "cat|tiger").is_err(), "a real child is refused");
        // move: `cat` inside `catalog`, and `catalog` is not inside itself
        let (c, _) = fresh();
        assert!(c.move_keyword_ops("cat", Some("catalog"), false).is_ok(), "cat can go inside catalog");
        assert!(c.move_keyword_ops("cat", Some("cat|tiger"), false).is_err(), "not inside its own child");
        // purge: `cat` is used by cat|lion and Cat|tiger, `ca` by nothing (catalog is not below it)
        let (mut c, _) = lib(&[&["catalog|index"]]);
        for path in ["cat", "catalog", "catalog|index"] {
            c.apply(Op::SetKeyword { path: path.into(), info: Some(KeywordInfo::default()) }).unwrap();
        }
        let op = c.purge_unused_keywords_ops();
        c.apply(op).unwrap();
        assert_eq!(listed(&c).iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["catalog", "catalog|index"], "cat has no photo below it");
    }

    /// The filter bar's keyword (one, or a list) finds photos with the keyword or a level below it, and not a keyword
    /// that starts with the same letters.
    #[test]
    fn the_keyword_filter_does_not_take_a_keyword_that_starts_with_the_same_letters() {
        let (c, ids) = lib(&[&["cat"], &["Cat|tiger"], &["catalog"], &["cats", "dog"], &["catalog|index"]]);
        let sort = crate::Sort::default();
        let one = Filter { keyword: Some("cat".into()), ..Default::default() };
        assert_eq!(c.query(&one, &sort), vec![ids[0], ids[1]]);
        let list = Filter { keywords: vec!["cat".into()], ..Default::default() };
        assert_eq!(c.query(&list, &sort), vec![ids[0], ids[1]]);
        let either = Filter { keywords: vec!["cat".into(), "dog".into()], ..Default::default() };
        assert_eq!(c.query(&either, &sort), vec![ids[0], ids[1], ids[3]]);
        let both = Filter { keywords: vec!["cat".into(), "catalog".into()], keyword_op: crate::MatchOp::All, ..Default::default() };
        assert!(c.query(&both, &sort).is_empty(), "no photo has both");
        assert_eq!(c.count(&Filter { keyword: Some("catalog".into()), ..Default::default() }), 2);
    }

    /// Renaming matches names whatever their case, also where a letter's case changes its length
    /// (ẞ is three bytes, ß two): the levels below are kept whole, never cut mid-letter.
    #[test]
    fn renaming_keeps_the_levels_below_whatever_the_case() {
        let (mut c, ids) = lib(&[&["straße|nord"], &["ßa|ü"]]);
        let op = c.rename_keyword_ops("STRAẞE", "Road").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["Road|nord"]);
        let op = c.rename_keyword_ops("ẞA", "Weg").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[1]), ["Weg|ü"]);
    }

    fn exported(c: &Catalog, keywords: &[&str]) -> (Vec<String>, Vec<String>) {
        let e = c.export_keywords(&keywords.iter().map(|k| k.to_string()).collect::<Vec<_>>());
        (e.flat, e.hierarchical)
    }

    /// Keywords by kind (an export's custom metadata selection): people alone write the person keywords and their
    /// synonyms and no other keyword, also not as a level of a person's path; the others alone are Remove Person Info;
    /// both are the plain export, neither nothing.
    #[test]
    fn keywords_export_by_kind() {
        let mut c = Catalog::new();
        let anna = KeywordInfo { person: true, synonyms: vec!["Annie".into()], ..KeywordInfo::default() };
        c.apply(Op::SetKeyword { path: "People|Anna".into(), info: Some(anna) }).unwrap();
        let kw: Vec<String> = ["People|Anna", "Places|Rome", "beach"].map(String::from).to_vec();
        let pair = |e: ExportKeywords| (e.flat, e.hierarchical);
        let kinds = |others, people| pair(c.export_keyword_kinds(&kw, others, people));
        assert_eq!(kinds(true, true), pair(c.export_keywords(&kw)));
        assert_eq!(kinds(true, false), pair(c.export_keywords_with(&kw, true)));
        assert_eq!(kinds(true, false), (vec!["Rome".into(), "Places".into(), "beach".into()], vec!["Places|Rome".into(), "beach".into()]));
        assert_eq!(kinds(false, true), (vec!["Anna".into(), "Annie".into()], vec!["Anna".into()]));
        assert_eq!(kinds(false, false), (vec![], vec![]));
    }

    /// By default a keyword is exported as its name together with the keywords containing it (flat,
    /// `dc:subject`), and as its full path (`lr:hierarchicalSubject`); each name once.
    #[test]
    fn a_keyword_exports_its_name_its_parents_and_its_path() {
        let c = Catalog::new();
        let (flat, paths) = exported(&c, &["travel|Italy|Rome", "Travel|Spain", "beach"]);
        assert_eq!(flat, ["Rome", "Italy", "travel", "Spain", "beach"]);
        assert_eq!(paths, ["travel|Italy|Rome", "Travel|Spain", "beach"]);
    }

    /// A keyword not included on export is left out, path and all; a parent left out (a keyword that
    /// only organizes others) isn't exported as a containing keyword, nor as a level of its children's
    /// paths (#1783), but its children are.
    #[test]
    fn keywords_left_out_of_export_stay_out() {
        let mut c = Catalog::new();
        let out = KeywordInfo { include_on_export: false, ..KeywordInfo::default() };
        c.apply(Op::SetKeyword { path: "Places".into(), info: Some(out.clone()) }).unwrap();
        c.apply(Op::SetKeyword { path: "draft".into(), info: Some(out) }).unwrap();
        let (flat, paths) = exported(&c, &["Places|Lisbon", "draft"]);
        assert_eq!(flat, ["Lisbon"]);
        assert_eq!(paths, ["Lisbon"]);
        // a level in the middle leaves the path; the ones around it stay
        c.apply(Op::SetKeyword { path: "travel|Italy".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) })
            .unwrap();
        let (flat, paths) = exported(&c, &["travel|Italy|Rome"]);
        assert_eq!(flat, ["Rome", "travel"]);
        assert_eq!(paths, ["travel|Rome"]);
    }

    /// Without "export containing keywords" only the keyword's own name goes out flat; synonyms go
    /// out with it unless "export synonyms" is off.
    #[test]
    fn containing_keywords_and_synonyms_follow_their_options() {
        let mut c = Catalog::new();
        let alone = KeywordInfo { export_containing: false, ..with_synonyms(&["Lisboa"]) };
        c.apply(Op::SetKeyword { path: "Places|Lisbon".into(), info: Some(alone) }).unwrap();
        let quiet = KeywordInfo { export_synonyms: false, ..with_synonyms(&["marriage"]) };
        c.apply(Op::SetKeyword { path: "Events|Weddings".into(), info: Some(quiet) }).unwrap();
        let (flat, _) = exported(&c, &["Places|Lisbon", "Events|Weddings"]);
        assert_eq!(flat, ["Lisbon", "Lisboa", "Weddings", "Events"]);
    }

    /// Names match whatever the case of any letter, not only ASCII ones: changing only the case of
    /// "Ärzte" is a rename, not a clash with itself, and moving it where it is changes nothing.
    #[test]
    fn names_match_whatever_the_case_of_any_letter() {
        let (mut c, ids) = lib(&[&["Ärzte|Wien"]]);
        let op = c.edit_keyword_ops("ärzte", "ÄRZTE", KeywordInfo::default()).unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["ÄRZTE|Wien"]);
        assert_eq!(c.move_keyword_ops("ärzte|wien", Some("ärzte"), false).unwrap(), Op::Batch { ops: vec![] });
        let op = c.rename_keyword_ops("ärzte", "Ärzte").unwrap();
        c.apply(op).unwrap();
        assert_eq!(kws(&c, ids[0]), ["Ärzte|Wien"]);
        assert!(c.create_keyword_ops("ärzte", KeywordInfo::default(), &[]).is_err(), "exists");
    }

    /// A keyword that is only the parent of a listed one ("Events" of "Events|Weddings") is a
    /// keyword like any other: it is in the tree, so it can be found, moved and renamed.
    #[test]
    fn the_parent_of_a_listed_keyword_is_a_keyword() {
        let mut c = Catalog::new();
        c.apply(Op::SetKeyword { path: "Events|Weddings".into(), info: Some(KeywordInfo::default()) }).unwrap();
        assert!(c.has_keyword("events"));
        assert_eq!(c.keyword_path("EVENTS").as_deref(), Some("Events"));
        let op = c.edit_keyword_ops("events", "Occasions", KeywordInfo::default()).unwrap();
        c.apply(op).unwrap();
        assert_eq!(tree_paths(&c.keyword_tree()), [("Occasions".to_string(), 0), ("Occasions|Weddings".to_string(), 0)]);
    }

    /// Photos in Recently Deleted don't count: a keyword only they have isn't in the tree, so it
    /// can be created again and is purged as unused, and its spelling there isn't the library's.
    #[test]
    fn deleted_photos_dont_hold_keywords() {
        let (mut c, ids) = lib(&[&["Weddings"], &["travel"]]);
        c.apply(Op::SetDeleted { id: ids[0], deleted: true }).unwrap();
        assert!(!c.has_keyword("weddings"));
        assert!(c.create_keyword_ops("weddings", KeywordInfo::default(), &[]).is_ok());
        c.apply(Op::SetKeyword { path: "Weddings".into(), info: Some(KeywordInfo::default()) }).unwrap();
        let op = c.purge_unused_keywords_ops();
        c.apply(op).unwrap();
        assert!(listed(&c).is_empty(), "only a deleted photo has it: unused");
    }

    /// Merging several keywords moves each keyword under them by the closest one, whatever the
    /// order they are given in, and every listing lands where its keyword does: one landing where
    /// another is about to leave isn't merged into it.
    #[test]
    fn merging_overlapping_keywords_keeps_every_listing() {
        let (mut c, ids) = lib(&[&["a|b|c"], &["a|c"]]);
        let person = KeywordInfo { person: true, ..KeywordInfo::default() };
        c.apply(Op::SetKeyword { path: "a|b|c".into(), info: Some(person.clone()) }).unwrap();
        c.apply(Op::SetKeyword { path: "a|c".into(), info: Some(with_synonyms(&["sea"])) }).unwrap();
        let op = c.merge_keywords_ops(&["a|b".into(), "a|c".into()], "a").unwrap();
        c.apply(op).unwrap();
        assert_eq!((kws(&c, ids[0]), kws(&c, ids[1])), (vec!["a|c".to_string()], vec!["a".to_string()]));
        assert_eq!(listed(&c), [("a".to_string(), with_synonyms(&["sea"])), ("a|c".to_string(), person)]);
        // the order of the keywords merged doesn't matter
        let merged = |from: [&str; 2]| {
            let (mut c, ids) = lib(&[&["a|b|c", "a|d"]]);
            let op = c.merge_keywords_ops(&from.map(String::from), "x").unwrap();
            c.apply(op).unwrap();
            kws(&c, ids[0])
        };
        assert_eq!(merged(["a", "a|b"]), merged(["a|b", "a"]));
        assert_eq!(merged(["a", "a|b"]), ["x|c", "x|d"]);
    }

    /// One keyword at most is where new keywords go (Put New Keywords Inside This Keyword). Making
    /// another one so is one undo step; the mark moves with its keyword (also into a merge) and
    /// goes with it.
    #[test]
    fn one_keyword_is_where_new_keywords_go() {
        let (mut c, _) = lib(&[&["Events|Weddings"], &["Travel"]]);
        let op = c.set_default_parent_ops(Some("events")).unwrap();
        let undo = c.apply(op).unwrap();
        assert_eq!(c.default_keyword_parent().as_deref(), Some("Events"));
        let op = c.set_default_parent_ops(Some("travel")).unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.default_keyword_parent().as_deref(), Some("Travel"), "only one");
        assert!(c.set_default_parent_ops(Some("lisbon")).is_err());
        let op = c.rename_keyword_ops("travel", "Trips").unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.default_keyword_parent().as_deref(), Some("Trips"));
        let op = c.merge_keywords_ops(&["trips".into()], "Events").unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.default_keyword_parent().as_deref(), Some("Events"), "into the merge");
        let op = c.delete_keyword_ops("events").unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.default_keyword_parent(), None);
        let op = c.set_default_parent_ops(None).unwrap();
        assert_eq!(op, Op::Batch { ops: vec![] }, "none to clear");
        c.apply(undo).unwrap();
        assert_eq!(c.default_keyword_parent(), None, "undo of the first: none was");
    }

    /// A file's keywords as a photo carries them: the paths of `lr:hierarchicalSubject`, and the
    /// names of `dc:subject` that aren't levels of those paths (an exported `travel|Italy` comes
    /// back as one keyword, not three). Without paths, the names as they are.
    #[test]
    fn a_files_keywords_keep_their_hierarchy() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(from_file(&v(&["Rome", "Italy", "travel", "beach"]), &v(&["travel|Italy|Rome"])), ["travel|Italy|Rome", "beach"]);
        assert_eq!(from_file(&v(&["ROME"]), &v(&["travel|Rome", " travel | rome "])), ["travel|Rome"], "each once, cleaned");
        assert_eq!(from_file(&v(&["beach", " sea "]), &[]), ["beach", "sea"]);
        assert_eq!(from_file(&v(&["a|b"]), &[]), ["a|b"], "older sidecars wrote paths flat");
    }

    /// A sidecar's keywords: names in `dc:subject`, never paths, and the paths in
    /// `lr:hierarchicalSubject`; read back, the same keywords, however they were spelt or nested.
    #[test]
    fn a_sidecar_writes_names_flat_and_paths_hierarchical() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let f = to_file(&v(&["Places|Italy|Rome", "sunset"]));
        assert_eq!(f.flat, ["Places", "Italy", "Rome", "sunset"]);
        assert_eq!(f.hierarchical, ["Places|Italy|Rome", "sunset"]);
        assert!(f.flat.iter().all(|k| !k.contains(SEP)), "no path in dc:subject");

        let f = to_file(&v(&["beach", " sea ", "Beach"]));
        assert_eq!((f.flat, f.hierarchical), (v(&["beach", "sea"]), v(&[])), "no hierarchy: no lr:hierarchicalSubject");
        assert_eq!(to_file(&[]), FileKeywords::default());

        for keywords in [
            v(&["Places|Italy|Rome", "sunset"]),
            v(&["travel|Italy|Rome", "Rome"]),
            v(&["travel|Italy", "travel|France", "Italy"]),
            v(&["beach", "sea"]),
            v(&[" a | b ", "A|B|c"]),
        ] {
            let f = to_file(&keywords);
            let mut back = from_file(&f.flat, &f.hierarchical);
            let mut want: Vec<String> = keywords.iter().map(|k| clean(k)).collect();
            dedupe(&mut want);
            back.sort_by_key(|k| k.to_lowercase());
            want.sort_by_key(|k| k.to_lowercase());
            assert_eq!(back, want, "round trip of {keywords:?}");
        }
    }

    /// A new keyword inside one the library has takes the library's spelling of it: creating
    /// "TRAVEL|rome" next to "travel|italy" doesn't respell "travel".
    #[test]
    fn a_new_keyword_keeps_the_spelling_of_its_parents() {
        let (mut c, _) = lib(&[&["travel|italy"]]);
        let op = c.create_keyword_ops("TRAVEL|Rome", KeywordInfo::default(), &[]).unwrap();
        c.apply(op).unwrap();
        assert_eq!(listed(&c).iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["travel|Rome"]);
        assert_eq!(tree_paths(&c.keyword_tree())[0].0, "travel");
    }

    /// An edit that changes nothing is nothing: no listing, no undo step.
    #[test]
    fn an_edit_that_changes_nothing_is_nothing() {
        let (mut c, _) = lib(&[&["beach"]]);
        assert_eq!(c.edit_keyword_ops("beach", "beach", KeywordInfo::default()).unwrap(), Op::Batch { ops: vec![] });
        c.apply(Op::SetKeyword { path: "beach".into(), info: Some(with_synonyms(&["shore"])) }).unwrap();
        assert_eq!(c.edit_keyword_ops("BEACH", "beach", with_synonyms(&["shore"])).unwrap(), Op::Batch { ops: vec![] });
        // renamed with the default attributes: the photos change, nothing is listed
        let (mut c, _) = lib(&[&["beach"]]);
        let op = c.edit_keyword_ops("beach", "Shore", KeywordInfo::default()).unwrap();
        c.apply(op).unwrap();
        assert!(listed(&c).is_empty());
    }

    /// Typing suggests keywords no photo has yet too (created in the Keyword List).
    #[test]
    fn suggestions_include_keywords_without_photos() {
        let (mut c, _) = lib(&[&["beach"]]);
        c.apply(Op::SetKeyword { path: "Events|Weddings".into(), info: Some(KeywordInfo::default()) }).unwrap();
        assert_eq!(c.keyword_suggestions(&[], "wed", 5), ["Events|Weddings"]);
        assert!(!c.keyword_suggestions(&["events|weddings".into()], "wed", 5).contains(&"Events|Weddings".to_string()), "not one it has");
    }

    /// A new name typed for a photo goes inside the default parent; a keyword the library has, and
    /// a path typed whole, don't.
    #[test]
    fn typed_new_keywords_go_inside_the_default_parent() {
        let (mut c, _) = lib(&[&["beach"], &["Events"]]);
        assert_eq!(c.typed_keyword(" Weddings "), "Weddings", "no default parent");
        let op = c.set_default_parent_ops(Some("events")).unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.typed_keyword("Weddings"), "Events|Weddings");
        assert_eq!(c.typed_keyword("BEACH"), "BEACH", "the library has it");
        assert_eq!(c.typed_keyword("Places|Lisbon"), "Places|Lisbon");
        assert_eq!(c.typed_keyword("animal > dog"), "animal|dog", "issue #413");
        assert_eq!(c.typed_keyword("dog < animal"), "animal|dog");
        assert_eq!(c.typed_keyword("pet < dog < animal"), "animal|dog|pet");
        assert_eq!(c.typed_keyword("a > > b"), "a|b");
        for odd in [">", "<", "<>", "a > b < c", " > < "] {
            let _ = c.typed_keyword(odd);
        }
        assert_eq!(c.typed_keyword(">"), "");
    }

    /// The keyword list as a text file, as Lightroom Classic writes one: a keyword a line, the
    /// keywords inside it indented one tab more, a synonym in braces on a line of its own under its
    /// keyword, a keyword left out of export in square brackets; by name.
    #[test]
    fn the_keyword_list_is_written_as_tab_indented_text() {
        let (mut c, _) = lib(&[&["Places|Lisbon", "beach"]]);
        c.apply(Op::SetKeyword { path: "Places".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) }).unwrap();
        c.apply(Op::SetKeyword { path: "Places|Lisbon".into(), info: Some(with_synonyms(&["Lisboa"])) }).unwrap();
        c.apply(Op::SetKeyword { path: "Events|Weddings".into(), info: Some(KeywordInfo::default()) }).unwrap();
        assert_eq!(c.keyword_list_text().text, "beach\nEvents\n\tWeddings\n[Places]\n\tLisbon\n\t\t{Lisboa}\n");
    }

    /// Reading a list gives each keyword's path and attributes: what was written comes back, and a
    /// file from elsewhere (Windows line ends, a byte-order mark, blank lines) reads too.
    #[test]
    fn a_keyword_list_reads_back() {
        let read = parse_keyword_list("\u{feff}beach\r\n\r\nEvents\r\n\tWeddings\r\n\t\t{marriage}\r\n[Places]\r\n\tLisbon\r\n").unwrap();
        let out = KeywordInfo { include_on_export: false, ..KeywordInfo::default() };
        assert_eq!(
            read,
            [
                ("beach".to_string(), KeywordInfo::default()),
                ("Events".to_string(), KeywordInfo::default()),
                ("Events|Weddings".to_string(), with_synonyms(&["marriage"])),
                ("Places".to_string(), out),
                ("Places|Lisbon".to_string(), KeywordInfo::default()),
            ]
        );
    }

    /// Photo Supreme's Formatted Vocabulary File is the same format: plain text with Windows line
    /// ends and no byte-order mark, a top-level category in square brackets (an organizing keyword,
    /// left out of export), keywords a tab further in at each level.
    #[test]
    fn a_photo_supreme_vocabulary_file_reads() {
        let file = "[Places]\r\n\tPortugal\r\n\t\tLisbon\r\n\t\t\tAlfama\r\n\t\tPorto\r\n\tSpain\r\n\t\tSeville\r\n";
        let read = parse_keyword_list(file).unwrap();
        let paths: Vec<&str> = read.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            ["Places", "Portugal", "Portugal|Lisbon", "Portugal|Lisbon|Alfama", "Portugal|Porto", "Spain", "Spain|Seville"]
                .map(|p| if p == "Places" { p.to_string() } else { format!("Places|{p}") })
        );
        assert!(!read[0].1.include_on_export, "the category organizes: it isn't exported");
        assert!(read[1..].iter().all(|(_, i)| i.include_on_export));
    }

    /// A list that can't be read says which line and why, and nothing of it is taken.
    #[test]
    fn a_bad_keyword_list_says_which_line() {
        let err = |text: &str| parse_keyword_list(text).unwrap_err().to_string();
        assert!(err("Events\n\t\tWeddings\n").contains("line 2"), "two levels down at once");
        assert!(err("{marriage}\n").contains("line 1"), "a synonym of nothing");
        assert!(err("Events\nTravel|Lisbon\n").contains("line 2"), "“|” separates levels here");
        let deep: String = (0..70).map(|i| format!("{}k{i}\n", "\t".repeat(i))).collect();
        assert!(err(&deep).contains("line 65"), "a file is input: 64 levels at most");
        // files from elsewhere: classic Mac line ends (a lone carriage return) are lines; indenting with spaces, which
        // would flatten the hierarchy, is refused at its line; so are control characters in a name and "|" in a synonym
        let paths = |text: &str| parse_keyword_list(text).unwrap().into_iter().map(|(p, _)| p).collect::<Vec<_>>();
        assert_eq!(paths("Events\r\tWeddings\rPlaces\r"), ["Events", "Events|Weddings", "Places"]);
        assert!(err("Events\n    Weddings\n").contains("line 2"), "space indentation");
        assert!(err("Events\n\t Weddings\n").contains("line 2"), "a space after the tabs");
        assert!(err("Events\nx\u{0}y\n").contains("line 2"), "a control character");
        assert!(err("Events\n\t{sea|shore}\n").contains("line 2"), "“|” in a synonym");
    }

    /// A keyword repeated in another case is one keyword, and the keywords inside either take the
    /// first spelling.
    #[test]
    fn a_repeated_keyword_keeps_its_first_spelling() {
        let read = parse_keyword_list("Events\n\tWeddings\nevents\n\tBirthdays\n").unwrap();
        assert_eq!(read.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["Events", "Events|Weddings", "Events|Birthdays"]);
        // the same synonym, in any spelling, is kept once
        let read = parse_keyword_list("Travel\n\t{Trip}\n\t{journey}\n\t{TRIP}\n").unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].1.synonyms, ["Trip", "journey"]);
    }

    /// What the list can't hold is left out and named, so the file always reads back: a name the
    /// format would read as something else (in brackets or braces), one with a line break, a
    /// synonym with one, a keyword nested deeper than a list goes; and the keywords inside one left
    /// out go with it.
    #[test]
    fn an_exported_keyword_list_always_reads_back() {
        let deep = (0..=MAX_LEVELS).map(|i| format!("level {i}")).collect::<Vec<_>>().join("|");
        let (mut c, _) = lib(&[&["Travel|[draft]", "{todo}|Lisbon", "Weddings", "Line\nbreak", deep.as_str()]]);
        c.apply(Op::SetKeyword { path: "Weddings".into(), info: Some(with_synonyms(&["marriage", "two\nlines"])) }).unwrap();
        let KeywordListFile { text, unwritable, .. } = c.keyword_list_text();
        let read = parse_keyword_list(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert!(read.iter().any(|(p, _)| p == "Travel"));
        assert!(read.iter().all(|(p, _)| !p.contains("draft") && !p.contains("todo") && !p.contains("Line")), "{text}");
        let weddings = read.iter().find(|(p, _)| p == "Weddings").map(|(_, i)| i.synonyms.clone());
        assert_eq!(weddings, Some(vec!["marriage".to_string()]));
        let deepest = read.iter().map(|(p, _)| p.split(SEP).count()).max();
        assert_eq!(deepest, Some(MAX_LEVELS));
        assert!(unwritable.contains(&"Travel|[draft]".to_string()), "{unwritable:?}");
        assert!(unwritable.contains(&"{todo}".to_string()), "{unwritable:?}");
        assert!(unwritable.contains(&"Line\nbreak".to_string()), "{unwritable:?}");
        assert!(unwritable.contains(&"Weddings {two\nlines}".to_string()), "{unwritable:?}");
        assert!(unwritable.iter().any(|u| u.ends_with(&format!("level {MAX_LEVELS}"))), "{unwritable:?}");
    }

    /// The list leaves out only what it must, and names only what's lost: a name starting with a
    /// byte-order mark would lose it, but a synonym in braces reads back, and a synonym that's empty
    /// or another's in a different case is no loss. It also says which keywords it wrote.
    #[test]
    fn an_exported_keyword_list_names_only_what_it_loses() {
        let (mut c, _) = lib(&[&["\u{feff}Albums", "{draft", "Weddings"]]);
        c.apply(Op::SetKeyword { path: "Weddings".into(), info: Some(with_synonyms(&["Marriage", "marriage", " ", "{vows}"])) }).unwrap();
        let out = c.keyword_list_text();
        let read = parse_keyword_list(&out.text).unwrap_or_else(|e| panic!("{e}\n{}", out.text));
        assert_eq!(out.unwritable, ["\u{feff}Albums"]);
        assert_eq!(out.written, ["Weddings", "{draft"]);
        assert_eq!(read.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["Weddings", "{draft"]);
        let weddings = read.iter().find(|(p, _)| p == "Weddings").map(|(_, i)| i.synonyms.clone());
        assert_eq!(weddings, Some(vec!["Marriage".to_string(), "{vows}".to_string()]));
    }

    /// A big list reads and imports at once, against a big library too: 40,000 keywords used to take
    /// half a minute to read, and checking 5,000 new ones against 20,000 photos over a minute, with
    /// the app frozen (both quadratic: at half the size here they would still take many seconds).
    #[test]
    fn a_big_keyword_list_imports_quickly() {
        let mut text = String::new();
        for g in 0..200 {
            text.push_str(&format!("group {g}\n"));
            for k in 0..99 {
                text.push_str(&format!("\tkeyword {g}-{k}\n"));
            }
        }
        let t0 = std::time::Instant::now();
        let read = parse_keyword_list(&text).unwrap();
        assert_eq!(read.len(), 20_000);
        let mut c = Catalog::new();
        let mut ops = Vec::new();
        for i in 0..10_000u32 {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-01-01");
            p.meta.keywords = (0..5).map(|k| format!("library {}|tag {}", k, (i + k) % 3000)).collect();
            ops.push(Op::AddPhoto { photo: Box::new(p) });
        }
        c.apply(Op::Batch { ops }).unwrap();
        let (op, added, _) = c.import_keywords_ops(&read[..2_500]);
        c.apply(op).unwrap();
        assert_eq!(added, 2_500);
        let took = t0.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    /// Importing a list adds the keywords the library doesn't have, with their attributes, and gives
    /// those it has the list's synonyms (their own attributes stay), in one undo step.
    #[test]
    fn importing_a_keyword_list_adds_what_is_missing() {
        let (mut c, _) = lib(&[&["Events|Weddings"]]);
        c.apply(Op::SetKeyword { path: "Events|Weddings".into(), info: Some(KeywordInfo { person: true, ..with_synonyms(&["marriage"]) }) }).unwrap();
        let before = c.to_snapshot();
        let read = parse_keyword_list("events\n\tweddings\n\t\t{nuptials}\n\tBirthdays\n[Drafts]\n").unwrap();
        let (op, added, updated) = c.import_keywords_ops(&read);
        assert_eq!((added, updated), (2, 1));
        let undo = c.apply(op).unwrap();
        assert_eq!(c.keyword_info("Events|Weddings"), Some(&KeywordInfo { person: true, ..with_synonyms(&["marriage", "nuptials"]) }));
        assert!(c.has_keyword("Events|Birthdays"));
        assert_eq!(
            listed(&c).iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            ["Drafts", "Events|Birthdays", "Events|Weddings"],
            "in the library's spelling"
        );
        assert!(!c.keyword_info("Drafts").unwrap().include_on_export);
        c.apply(undo).unwrap();
        assert_eq!(c.to_snapshot(), before);
    }

    /// A level above keywords is offered by its own name, ahead of what it holds, and one name
    /// that only one keyword has is that keyword.
    #[test]
    fn a_level_above_keywords_is_offered_and_found_by_its_name() {
        let (c, _) = lib(&[&["Plants|Apocynaceae|Hoya"], &["Plants|Apocynaceae|Apocynum"], &["Plants|Apocynaceae|Apocynum"]]);
        let offered =
            |c: &Catalog, current: &[&str], typed: &str| c.keyword_suggestions(&current.iter().map(|s| s.to_string()).collect::<Vec<_>>(), typed, 8);
        let all = ["Plants|Apocynaceae", "Plants|Apocynaceae|Apocynum", "Plants|Apocynaceae|Hoya"];
        assert_eq!(offered(&c, &[], "Apoc"), all);
        assert_eq!(offered(&c, &[], "CYN"), all, "a part of the name, whatever its case");
        assert_eq!(offered(&c, &["plants|apocynaceae"], "apoc"), all[1..], "not what the photo has");
        assert_eq!(offered(&c, &[], "plants|apo"), all, "a path typed in part");
        assert_eq!(offered(&c, &[], "hoya"), ["Plants|Apocynaceae|Hoya"]);
        assert!(!offered(&c, &[], "").contains(&"Plants|Apocynaceae".to_string()), "only when something is typed");

        assert_eq!(c.keyword_named(" APOCYNACEAE ").as_deref(), Some("Plants|Apocynaceae"));
        assert_eq!(c.keyword_on_return("hoya"), "Plants|Apocynaceae|Hoya");
        assert_eq!(c.keyword_named("Apocyn"), None);
        assert_eq!(c.keyword_named("Plants|Apocynaceae"), None, "a path goes as typed");
        let (two, _) = lib(&[&["Plants|Iris"], &["Eyes|Iris"]]);
        assert_eq!(two.keyword_named("iris"), None);
        assert_eq!(two.keyword_on_return("iris"), "iris");
        // the keyword tree and what Purge takes off are the same as ever
        assert_eq!(c.keyword_list.len(), 0);
    }

    #[test]
    fn suggestions_rank_co_occurrence_and_prefixes() {
        let (c, _) = lib(&[&["dog", "park"], &["dog", "park", "ball"], &["dog", "beach"], &["cat"], &["cat"], &["cat"], &["parade"], &["eagle"]]);
        // co-occurring with `dog` first (park twice), then the most used
        let s = c.keyword_suggestions(&["dog".into()], "", 3);
        assert_eq!(s, ["park", "ball", "beach"]);
        let s = c.keyword_suggestions(&[], "", 2);
        assert_eq!(s, ["cat", "dog"]);
        let s = c.keyword_suggestions(&["park".into()], "pa", 5);
        assert_eq!(s, ["parade"]);
        let s = c.keyword_suggestions(&[], "E", 5);
        assert_eq!(s, ["eagle", "beach", "parade"], "prefix matches before substring matches");
    }

    /// A flat keyword already covered by a hierarchical level only in another spelling is not kept
    /// again, whatever the size of either list (the per-flat-keyword search of every level, twice
    /// lower-cased per comparison, was quadratic: CWE-407).
    #[test]
    fn from_file_matches_levels_in_any_case() {
        let flat = ["Rome".to_string(), "Seaside".to_string()];
        let hierarchical = ["travel|ITALY|rome".to_string()];
        assert_eq!(from_file(&flat, &hierarchical), ["travel|ITALY|rome", "Seaside"]);
    }
}

/// A keyword of the library as [`KeywordIndex`] keeps it.
#[derive(Debug)]
pub(crate) struct KeywordEntry {
    /// As written.
    path: String,
    lower: String,
    /// How many library photos have it (as written).
    count: usize,
}

impl KeywordEntry {
    /// Its own name, lower-case (the last level).
    fn leaf(&self) -> &str {
        self.lower.rsplit(SEP).next().unwrap_or(&self.lower)
    }
}

/// The library's keywords, worked out once for what the Keywording panel asks on every selection
/// change and keystroke (with a keyword list of thousands, scanning it each time lagged the UI).
/// Built on first use; any op that can change keywords drops it (see [`crate::index`]).
#[derive(Debug, Default)]
pub(crate) struct KeywordIndex {
    /// The keywords library photos have (each spelling once), then the listed ones no photo has.
    entries: Vec<KeywordEntry>,
    /// For each library photo, its keywords (indexes into `entries`).
    photo_keywords: Vec<Vec<usize>>,
    /// Lower-case keyword → the library photos having it (indexes into `photo_keywords`).
    photos_with: HashMap<String, Vec<usize>>,
    /// Lower-case keyword or level path above one → the first keyword (listed ones first, then
    /// the photos') that is it or is below it, as written.
    containing: HashMap<String, String>,
    /// The levels above keywords that are no keyword of their own (not listed, on no photo):
    /// offered when something typed names them.
    levels: Vec<KeywordEntry>,
    /// Lower-case keyword or level → how often photos have it or a keyword below it.
    under: HashMap<String, usize>,
    pub(crate) default_parent: Option<String>,
}

impl KeywordIndex {
    pub(crate) fn build(cat: &Catalog) -> KeywordIndex {
        let mut ix = KeywordIndex::default();
        let mut by_path: BTreeMap<&str, usize> = BTreeMap::new();
        let library: Vec<&Vec<String>> = cat.photos().filter(|p| p.in_library()).map(|p| &p.meta.keywords).collect();
        for kws in &library {
            for k in kws.iter() {
                *by_path.entry(k.as_str()).or_default() += 1;
            }
        }
        let mut id_of: HashMap<&str, usize> = HashMap::new();
        for (i, (k, count)) in by_path.into_iter().enumerate() {
            id_of.insert(k, i);
            ix.entries.push(KeywordEntry { path: k.to_string(), lower: k.to_lowercase(), count });
        }
        let used: std::collections::HashSet<String> = ix.entries.iter().map(|e| e.lower.clone()).collect();
        for l in cat.keyword_list.values() {
            let lower = l.path.to_lowercase();
            if !used.contains(&lower) {
                ix.entries.push(KeywordEntry { path: l.path.clone(), lower, count: 0 });
            }
        }
        let mut with: Vec<Vec<usize>> = vec![Vec::new(); ix.entries.len()];
        for (p, kws) in library.iter().enumerate() {
            let ids: Vec<usize> = kws.iter().filter_map(|k| id_of.get(k.as_str()).copied()).collect();
            for &e in &ids {
                if let Some(list) = with.get_mut(e)
                    && list.last() != Some(&p)
                {
                    list.push(p);
                }
            }
            ix.photo_keywords.push(ids);
        }
        for (e, photos) in ix.entries.iter().zip(with) {
            if !photos.is_empty() {
                let list = ix.photos_with.entry(e.lower.clone()).or_default();
                list.extend(photos);
                // (two spellings of one keyword on one photo: the photo once)
                list.sort_unstable();
                list.dedup();
            }
        }
        // (what `is_under` matches: the keyword itself, and each level path above it, down to the
        // levels the tree keeps; each spelling once, the first found winning. Every level of a keyword
        // thousands deep was a copy of most of it each: gigabytes for one keyword.)
        let listed = cat.keyword_list.values().map(|l| &l.path);
        let mut done = std::collections::HashSet::new();
        for x in listed.chain(library.iter().flat_map(|kws| kws.iter())).filter(|x| done.insert(x.as_str())) {
            let lower = x.to_lowercase();
            let ends = lower.match_indices(SEP).map(|(i, _)| i).take(MAX_TREE_LEVELS).chain(std::iter::once(lower.len()));
            for end in ends {
                if let Some(above) = lower.get(..end) {
                    ix.containing.entry(above.to_string()).or_insert_with(|| x.clone());
                }
            }
        }
        let entries: std::collections::HashSet<&str> = ix.entries.iter().map(|e| e.lower.as_str()).collect();
        for (lower, x) in ix.containing.iter().filter(|(lower, _)| !entries.contains(lower.as_str())) {
            let parts = lower.split(SEP).count();
            let path = x.split(SEP).map(str::trim).filter(|s| !s.is_empty()).take(parts).collect::<Vec<_>>().join("|");
            ix.levels.push(KeywordEntry { path, lower: lower.clone(), count: 0 });
        }
        for e in ix.entries.iter().filter(|e| e.count > 0) {
            let ends = e.lower.match_indices(SEP).map(|(i, _)| i).take(MAX_TREE_LEVELS).chain(std::iter::once(e.lower.len()));
            for above in ends.filter_map(|end| e.lower.get(..end)) {
                *ix.under.entry(above.to_string()).or_default() += e.count;
            }
        }
        ix.default_parent = cat.keyword_list.values().find(|l| l.info.new_keywords_inside).map(|l| l.path.clone());
        ix
    }

    /// The keywords matching the lower-case `q`, but none of `current`, best first: the one named
    /// `q`, names starting with it, names (or paths) containing it, then keywords that match only
    /// through a level above them. A keyword whose own name matches comes before those inside it.
    fn matching(&self, q: &str, current: &std::collections::HashSet<String>) -> Vec<&KeywordEntry> {
        // the match reaches into the keyword's own name (also for a typed path, `places|lis`)
        let own = |e: &KeywordEntry| e.lower.rfind(q).is_some_and(|at| at + q.len() > e.lower.len() - e.leaf().len());
        let rank = |e: &KeywordEntry| {
            if e.leaf() == q {
                4
            } else if e.leaf().starts_with(q) {
                3
            } else if e.lower.starts_with(q) || own(e) {
                2
            } else {
                1
            }
        };
        let listed = self.entries.iter().filter(|e| e.lower.contains(q));
        let above = self.levels.iter().filter(|e| e.lower.contains(q) && own(e));
        let mut found: Vec<(u8, &KeywordEntry)> = listed.chain(above).filter(|e| !current.contains(&e.lower)).map(|e| (rank(e), e)).collect();
        // the best rank inside each level, so a matching level is never listed after what it holds
        // (short of an exact name, which stays first)
        let mut inside: HashMap<&str, u8> = HashMap::new();
        for (r, e) in &found {
            for above in e.lower.match_indices(SEP).take(MAX_TREE_LEVELS).filter_map(|(i, _)| e.lower.get(..i)) {
                let best = inside.entry(above).or_default();
                *best = (*best).max((*r).min(3));
            }
        }
        for (r, e) in &mut found {
            if own(e) {
                *r = (*r).max(inside.get(e.lower.as_str()).copied().unwrap_or(0));
            }
        }
        // a level matching by its own name weighs what is inside it too (so it is not listed after that);
        // the others keep their own count
        let weight = |e: &KeywordEntry| if own(e) { self.under.get(&e.lower).copied().unwrap_or(0) } else { e.count };
        // (stable: of two spellings with the same score, the first listed)
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| weight(b.1).cmp(&weight(a.1))).then_with(|| a.1.lower.cmp(&b.1.lower)));
        found.into_iter().map(|(_, e)| e).collect()
    }

    /// The keyword tree, from the index: each distinct keyword's levels worked out once, then the
    /// photos counted through their keyword ids (each photo once per level). The keyword list goes
    /// first and then the photos in order, so a level's name and path are as first written.
    pub(crate) fn tree(&self, cat: &Catalog) -> Vec<KeywordNode> {
        // every keyword level (`travel`, `travel|italy`…), one per lower-case path; `seen` is the
        // last photo counted (photo numbers start at 1), `sort` the name's list order key (`names::sort_key`)
        struct Level {
            name: String,
            sort: String,
            path: String,
            count: usize,
            seen: usize,
        }
        #[derive(Default)]
        struct Tree {
            levels: Vec<Level>,
            by_lower: HashMap<String, usize>,
            kids: Vec<Vec<usize>>,
            roots: Vec<usize>,
        }
        let mut t = Tree::default();
        // a keyword's levels (its own and those above it), added to the tree when new
        fn chain_of(t: &mut Tree, k: &str) -> Vec<usize> {
            let Tree { levels, by_lower, kids, roots } = t;
            let mut chain: Vec<usize> = Vec::new();
            let mut path = String::new();
            let mut lower = String::new();
            for part in self::levels(k) {
                if !path.is_empty() {
                    path.push(SEP);
                    lower.push(SEP);
                }
                path.push_str(part);
                lower.push_str(&part.to_lowercase());
                let i = match by_lower.get(&lower) {
                    Some(&i) => i,
                    None => {
                        let i = levels.len();
                        match chain.last().and_then(|&p| kids.get_mut(p)) {
                            Some(k) => k.push(i),
                            None => roots.push(i),
                        }
                        levels.push(Level { name: part.to_string(), sort: crate::names::sort_key(part), path: path.clone(), count: 0, seen: 0 });
                        kids.push(Vec::new());
                        by_lower.insert(lower.clone(), i);
                        i
                    }
                };
                chain.push(i);
            }
            chain
        }
        // the keyword list first (no photos counted): a listed keyword is there without photos
        for l in cat.listed_keywords() {
            chain_of(&mut t, &l.path);
        }
        // each keyword entry's levels, worked out the first time a photo has it
        let mut chains: Vec<Option<Vec<usize>>> = vec![None; self.entries.len()];
        for (photo, ids) in self.photo_keywords.iter().enumerate() {
            for &e in ids {
                let Some(slot) = chains.get_mut(e) else { continue };
                if slot.is_none() {
                    let path = self.entries.get(e).map(|x| x.path.as_str()).unwrap_or_default();
                    *slot = Some(chain_of(&mut t, path));
                }
                for &i in slot.iter().flatten() {
                    let Some(l) = t.levels.get_mut(i) else { continue };
                    if l.seen != photo + 1 {
                        l.seen = photo + 1;
                        l.count += 1;
                    }
                }
            }
        }
        // (recursion as deep as MAX_TREE_LEVELS)
        fn build(mut list: Vec<usize>, levels: &[Level], kids: &mut [Vec<usize>]) -> Vec<KeywordNode> {
            list.sort_by(|&a, &b| levels.get(a).map(|l| (&l.sort, &l.name)).cmp(&levels.get(b).map(|l| (&l.sort, &l.name))));
            list.into_iter()
                .filter_map(|i| {
                    let lv = levels.get(i)?;
                    let below = kids.get_mut(i).map(std::mem::take).unwrap_or_default();
                    let children = build(below, levels, kids);
                    Some(KeywordNode { name: lv.name.clone(), path: lv.path.clone(), count: lv.count, children })
                })
                .collect()
        }
        build(t.roots, &t.levels, &mut t.kids)
    }

    /// The first keyword that is `lower` or is below it, as written.
    pub(crate) fn containing(&self, lower: &str) -> Option<&str> {
        self.containing.get(lower).map(String::as_str)
    }
}
