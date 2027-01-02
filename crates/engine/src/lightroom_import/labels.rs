//! What the user says about the names of colour labels in a Lightroom catalog, before anything is imported: which colour each
//! stands for, and whether the names are kept, as a label set or as this library's own.
//!
//! A Lightroom catalog has a photo's label as a name only, which can be anything the user typed there. A name that means
//! nothing here ([`LabelNames::label`]) leaves the photo without a label, so the app asks first
//! ([`ImportQuestion::Labels`]). Nothing is asked of a call that does not say `reviewLabels`, and without an answer an import
//! does what it always did.
//!
//! **What was settled is stored with the import** ([`LabelColors`]), so that one that is continued gives the same name the same
//! colour, whatever the library's own names have become since.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use lcc_catalog::imports::{ImportId, ImportRecord, LabelColors, LabelMark};
use lcc_catalog::{Catalog, ColorLabel, LabelNames, label_key, names_to_adopt};
use serde_json::Value;

use super::{IMPORT, LabelChoices, Request};
use crate::cmd::manage::{LabelSet, builtin_label_sets};
use crate::cmd::{bad, save_prefs_or_restore};
use crate::import_question::{FoundLabel, ImportQuestion};
use crate::lightroom_catalog::{open_catalog, text};
use crate::{Result, Session};

/// How many names a question lists, the most used ones, and how many are settled for the whole import.
pub(crate) const NAMES_MAX: usize = 500;
/// The longest name listed, in characters. (A name is a word or two; what is longer is a mistake or damage, and means nothing.)
pub(crate) const NAME_CHARS_MAX: usize = 250;

/// A name of a colour label in the catalog, in the spelling most photos have, and how many have it in any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NameCount {
    pub name: String,
    pub photos: u64,
}

/// The names among `labels` (one for each photo), the most used first.
pub(crate) fn count<'a>(labels: impl Iterator<Item = &'a str>) -> Vec<NameCount> {
    let mut spelled: HashMap<&str, u64> = HashMap::new();
    for label in labels.map(str::trim).filter(|l| !l.is_empty()) {
        let n = spelled.entry(label).or_default();
        *n = n.saturating_add(1);
    }
    // (most used, then by name, so that the same catalog always reads the same)
    let mut spelled: Vec<(&str, u64)> = spelled.into_iter().collect();
    spelled.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<NameCount> = Vec::new();
    for (name, photos) in spelled {
        let place = *at.entry(label_key(name)).or_insert(out.len());
        match out.get_mut(place) {
            Some(known) => known.photos = known.photos.saturating_add(photos),
            None => out.push(NameCount { name: name.to_string(), photos }),
        }
    }
    out.sort_by(|a, b| b.photos.cmp(&a.photos).then(a.name.cmp(&b.name)));
    out
}

/// The names of colour labels in the Lightroom catalog at `path`, without reading the rest of it: before the library that it
/// is for is made.
pub(crate) fn count_in(path: &Path, cancel: &AtomicBool) -> std::result::Result<Vec<NameCount>, String> {
    let (reader, source) = open_catalog(path, cancel)?;
    let mut labels: Vec<String> = Vec::new();
    reader.each_row("Adobe_images", true, false, cancel, |row, _| {
        let label = text(&row, "colorLabels").trim();
        if !label.is_empty() {
            labels.push(label.to_string());
        }
        Ok(())
    })?;
    source.verify()?;
    Ok(count(labels.iter().map(String::as_str)))
}

/// What the library calls its labels when the import begins.
pub(crate) struct Library {
    names: LabelNames,
    /// It has no photo and no name of its own, so it takes on the catalog's unless the user says otherwise.
    takes_names: bool,
}

impl Library {
    /// A library that is still to be made.
    pub(crate) fn new() -> Library {
        Library { names: LabelNames::default(), takes_names: true }
    }

    /// The library as it is, or as it will be once the import `back` is taken back.
    pub(crate) fn of(cat: &Catalog, back: Option<ImportId>) -> Library {
        let back = back.and_then(|id| cat.import(id));
        let gone: HashSet<_> = back.iter().flat_map(|rec| added(rec)).collect();
        let put_back: BTreeMap<ColorLabel, Option<String>> = back.iter().flat_map(|rec| names_put_back(cat, rec)).collect();
        let names = ColorLabel::ALL.into_iter().filter_map(|l| {
            let now = || cat.custom_label_name(l).map(str::to_string);
            Some((l, put_back.get(&l).cloned().unwrap_or_else(now)?))
        });
        let names = LabelNames::new(names);
        let empty = cat.photos().all(|p| gone.contains(&p.id));
        let takes_names = empty && ColorLabel::ALL.into_iter().all(|l| names.custom(l).is_none());
        Library { names, takes_names }
    }
}

fn added(rec: &ImportRecord) -> impl Iterator<Item = lcc_catalog::PhotoId> + '_ {
    rec.chunks.values().flat_map(|c| &c.photos).filter(|row| row.added).filter_map(|row| row.photo)
}

/// The names that taking the import `rec` back puts back: those that are still as it set them.
pub(crate) fn names_put_back(cat: &Catalog, rec: &ImportRecord) -> Vec<(ColorLabel, Option<String>)> {
    let marks = rec.before.values().flat_map(|b| &b.labels);
    marks
        .filter_map(|m| match m {
            LabelMark::Name { label, before, set } if before != set && cat.custom_label_name(*label) == set.as_deref() => {
                Some((*label, before.clone()))
            }
            LabelMark::Name { .. } | LabelMark::Folder { .. } | LabelMark::Album { .. } => None,
        })
        .collect()
}

/// The names a question lists, or that are settled: the most used of a reasonable length.
fn listed(found: &[NameCount]) -> impl Iterator<Item = &NameCount> {
    found.iter().filter(|f| f.name.chars().nth(NAME_CHARS_MAX).is_none()).take(NAMES_MAX)
}

/// The question about the names `found` in the catalog at `source`. `None`: all that can be listed mean a colour here.
pub(crate) fn question(source: &str, found: &[NameCount], library: &Library) -> Option<ImportQuestion> {
    let names: Vec<FoundLabel> =
        listed(found).map(|f| FoundLabel { name: f.name.clone(), photos: f.photos, color: library.names.label(&f.name) }).collect();
    if names.iter().all(|n| n.color.is_some()) {
        return None;
    }
    let sum = |photos: &mut dyn Iterator<Item = u64>| photos.fold(0u64, u64::saturating_add);
    let (all, shown) = (sum(&mut found.iter().map(|f| f.photos)), sum(&mut names.iter().map(|n| n.photos)));
    let set_name = Path::new(source).file_stem().map(|s| s.to_string_lossy().trim().to_string()).unwrap_or_default();
    Some(ImportQuestion::Labels {
        source: source.to_string(),
        more_names: found.len().saturating_sub(names.len()) as u64,
        more_photos: all.saturating_sub(shown),
        names,
        use_names: library.takes_names,
        set_name,
    })
}

/// What an import does about the names, settled before it begins.
pub(crate) struct Settled {
    pub colors: LabelColors,
    /// The five names to give the library, `None` for a colour that has none of its own. `None`: its names stay.
    pub names: Option<[Option<String>; 5]>,
    pub set: Option<LabelSet>,
    /// What was said about names the catalog doesn't have, and names that could not be kept.
    pub warnings: Vec<String>,
}

/// Settle what was said (`said`) for the names `found`. `None`: nothing was said, and the import goes as it always did.
pub(crate) fn settle(said: &LabelChoices, found: &[NameCount], library: &Library) -> Option<Settled> {
    if !said.any() {
        return None;
    }
    let mut colors = LabelColors::default();
    let mut unknown: BTreeSet<&str> = said.colors.iter().flat_map(|c| c.keys()).map(String::as_str).collect();
    // (all that are listed, so that a name the library takes on, or is given later, does not change what the others mean)
    for f in listed(found) {
        colors.set(&f.name, library.names.label(&f.name));
    }
    for f in found {
        let key = label_key(&f.name);
        if let Some((key, color)) = said.colors.as_ref().and_then(|c| c.get_key_value(&key)) {
            colors.set(&f.name, *color);
            unknown.remove(key.as_str());
        }
    }
    let uses = said.use_names.unwrap_or(library.takes_names);
    let (names, passed) = (uses || said.save_set.is_some()).then(|| names_of(said, found, library, &colors)).unzip();
    let set = said.save_set.as_ref().zip(names.as_ref());
    let set = set.map(|(name, names)| LabelSet { name: name.clone(), names: names.each_ref().map(|n| n.clone().unwrap_or_default()) });
    let shown = |name: &str| name.chars().take(64).collect::<String>();
    // (an answer to the question says something about each name it listed, also about those of images that are left out)
    let unknown = unknown.into_iter().filter(|_| !said.review).take(NAMES_MAX);
    let unknown = unknown.map(|n| format!("`labelColors` has \u{201c}{}\u{201d}, which no imported photo has", shown(n)));
    let passed = passed.into_iter().flatten().map(|(label, name)| {
        format!(
            "\u{201c}{}\u{201d} is not kept as the name of the {} label: another label goes by it",
            shown(&name),
            format!("{label:?}").to_lowercase()
        )
    });
    Some(Settled { colors, names: names.filter(|_| uses), set, warnings: unknown.chain(passed).collect() })
}

/// The names for the five colours, no two the same: of each, the one that was picked, else the most used one that stands for it,
/// else the one the library has, else the colour's English name (`None`). Also those that were passed over, with the colour they
/// stand for, because another colour goes by its English name, which they are.
fn names_of(said: &LabelChoices, found: &[NameCount], library: &Library, colors: &LabelColors) -> ([Option<String>; 5], Vec<(ColorLabel, String)>) {
    // (a name that was given another colour says nothing about the catalog's language)
    let as_known = found.iter().filter(|f| colors.of(&f.name).is_none_or(|c| c == library.names.label(&f.name)));
    let adopted = if library.takes_names { names_to_adopt(as_known.map(|f| (f.name.as_str(), f.photos))) } else { Vec::new() };
    let own = ColorLabel::ALL.map(|label| library.names.custom(label).or_else(|| adopted.iter().find(|(l, _)| *l == label).map(|(_, n)| *n)));
    let english = ColorLabel::ALL.map(|label| format!("{label:?}"));
    let mut passed: Vec<(ColorLabel, String)> = Vec::new();
    // (each turn but the last passes over one more name: there are at most as many as were found, picked and had)
    loop {
        let mut names: [Option<String>; 5] = Default::default();
        let mut taken: HashMap<String, ColorLabel> = HashMap::new();
        let mut give = |place: usize, label: ColorLabel, name: &str| {
            let key = label_key(name);
            if taken.contains_key(&key) || passed.iter().any(|(l, n)| *l == label && label_key(n) == key) {
                return false;
            }
            taken.insert(key, label);
            if let Some(slot) = names.get_mut(place) {
                *slot = Some(name.to_string());
            }
            true
        };
        let mut open: Vec<(usize, ColorLabel)> = ColorLabel::ALL.into_iter().enumerate().collect();
        open.retain(|(at, label)| !said.names.get(label).is_some_and(|picked| give(*at, *label, picked)));
        open.retain(|(at, label)| {
            let own = own.get(*at).copied().flatten();
            !listed(found).filter(|f| colors.of(&f.name) == Some(Some(*label))).any(|f| {
                // (another spelling of the name it has is no other name)
                give(*at, *label, own.filter(|own| label_key(own) == label_key(&f.name)).unwrap_or(&f.name))
            })
        });
        open.retain(|(at, label)| !own.get(*at).copied().flatten().is_some_and(|own| give(*at, *label, own)));
        let clash = open.iter().find_map(|(at, _)| {
            let key = label_key(english.get(*at)?);
            Some((*taken.get(&key)?, english.get(*at)?.clone()))
        });
        match clash {
            Some(clash) => passed.push(clash),
            None => {
                let named = names.into_iter().zip(&english).map(|(name, english)| name.filter(|n| !n.eq_ignore_ascii_case(english)));
                let mut out: [Option<String>; 5] = Default::default();
                out.iter_mut().zip(named).for_each(|(to, name)| *to = name);
                return (out, passed);
            }
        }
    }
}

/// `Err`: the label set that `said` names can't be saved as it says.
pub(crate) fn check_set(s: &Session, said: &LabelChoices) -> Result<()> {
    let Some(name) = &said.save_set else { return Ok(()) };
    let is = |set: &LabelSet| set.name.eq_ignore_ascii_case(name);
    if builtin_label_sets().iter().any(is) {
        return Err(bad(IMPORT, format!("`saveLabelSet`: `{name}` is a built-in set; choose another name")));
    }
    if !said.replace_set && s.label_sets.iter().any(is) {
        return Err(bad(IMPORT, format!("`saveLabelSet`: there is a label set `{name}`; choose another name, or give `replaceLabelSet`: true")));
    }
    Ok(())
}

/// Save `set`, in the place of one with its name ([`check_set`] has allowed it).
pub(crate) fn save_set(s: &mut Session, set: LabelSet) -> Result<()> {
    let before = s.label_sets.clone();
    match s.label_sets.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&set.name)) {
        Some(known) => *known = set,
        None => s.label_sets.push(set),
    }
    save_prefs_or_restore(s, |s| &mut s.label_sets, before)
}

/// The names in a catalog, read before the library it is for is made: a detached step, for a thread.
pub struct LabelReview {
    path: std::path::PathBuf,
}

impl LabelReview {
    /// Check what `params` (of [`IMPORT`]) says about labels, before the library they are for is made.
    pub fn of(s: &Session, params: &Value) -> Result<LabelReview> {
        let request = Request::parse(params)?;
        check_set(s, &request.labels)?;
        Ok(LabelReview { path: request.path })
    }

    /// The Lightroom catalog.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The question to ask first. `None`: every name is known.
    pub fn run(&self, cancel: &AtomicBool) -> Result<Option<ImportQuestion>> {
        let found = count_in(&self.path, cancel)
            .map_err(|e| if cancel.load(std::sync::atomic::Ordering::Relaxed) { super::run::cancelled() } else { bad(IMPORT, e) })?;
        Ok(question(&self.path.to_string_lossy(), &found, &Library::new()))
    }
}
