//! Matching a lens by the full name a camera's maker note gives it ("AF-S Nikkor 400mm f/2.8D IF-ED II").
//!
//! [`LensDb::find_lens`] scores shared words, which suits the names cameras write in Exif. A maker note's table
//! names every version of a lens, and there a near score is another lens: the G of an f/2.8D, Sigma's Contemporary
//! for its Sports. So the name is read for what tells versions apart ([`Identity`]) and all of it must agree. A
//! lens the database has no profile for stays unmatched, to be picked by hand.
use std::collections::BTreeSet;

use crate::{Camera, LensDb, Profile};

/// Longest name read.
const MAX_NAME_CHARS: usize = 200;

/// What a lens name says about which lens it is. Words that don't tell versions apart (ED, IF, HSM, SP, …) are
/// not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    /// Focal lengths and apertures, sorted.
    numbers: Vec<String>,
    /// Series letters, generation, mount drive, stabiliser, format, product line.
    marks: BTreeSet<&'static str>,
    /// Glass grades a database name may state though the camera's table doesn't; not the other way round.
    grades: BTreeSet<&'static str>,
    /// A maker's model codes ("A011", "172E").
    codes: BTreeSet<String>,
    /// A database's "[A]": Sigma Art, which the camera's table states for some of those lenses only.
    art_noted: bool,
}

/// The maker a lens name names: its own brand word, or Nikon's lens name.
fn maker_of(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    ["sigma", "tamron", "tokina", "samyang", "rokinon", "zeiss", "voigtlander"]
        .into_iter()
        .find(|m| lower.contains(m))
        .or_else(|| (lower.contains("nikkor") || lower.contains("nikon")).then_some("nikon"))
}

/// A word that is a model code: letters then 2–4 digits ([`crate::is_designation`]), or three digits and a letter.
fn is_code(word: &str) -> bool {
    let w = word.trim_matches(|c: char| !c.is_alphanumeric());
    let digits_then_letter = w.len() == 4 && w.chars().take(3).all(|c| c.is_ascii_digit()) && w.chars().last().is_some_and(char::is_alphabetic);
    digits_then_letter || crate::is_designation(w)
}

fn mark_of(token: &str) -> Option<&'static str> {
    Some(match token {
        "d" => "d",
        "g" => "g",
        "e" => "e",
        "n" => "n",
        "h" => "h",
        "z" => "z",
        "ii" => "ii",
        "iii" => "iii",
        "iv" => "iv",
        "vr" | "os" | "vc" => "stabilised",
        "pf" => "pf",
        "fl" => "fl",
        "dx" => "dx",
        "dc" => "dc",
        "dg" => "dg",
        "dn" => "dn",
        "micro" | "macro" => "macro",
        "fisheye" => "fisheye",
        "osd" => "osd",
        "pzd" => "pzd",
        "opera" => "opera",
        "milvus" => "milvus",
        "otus" => "otus",
        "art" => "art",
        "sports" => "sports",
        "contemporary" => "contemporary",
        _ => return None,
    })
}

/// `name` as an [`Identity`], `maker`'s way: Nikon's names carry the focus drive (AF, AF-S, AF-P, AF-I, AI, AI-S), and
/// Samyang's "AF" is another lens than its manual one.
fn identity(name: &str, maker: &str) -> Identity {
    let nikon = maker == "nikon";
    let mut numbers = Vec::new();
    let mut marks = BTreeSet::new();
    let mut grades = BTreeSet::new();
    let mut codes = BTreeSet::new();
    let mut art_noted = false;
    let name: String = name.chars().take(MAX_NAME_CHARS).collect::<String>().to_lowercase();
    let mut after_bar = false;
    for word in name.split_whitespace() {
        // Sigma's product line, as "| A", "| S", "| C"
        if let Some(rest) = word.strip_prefix('|') {
            after_bar = true;
            if rest.is_empty() {
                continue;
            }
        }
        let word = word.trim_start_matches('|');
        if maker == "sigma" && word == "[a]" {
            art_noted = true;
            continue;
        }
        if std::mem::take(&mut after_bar) {
            match word {
                "a" => marks.insert("art"),
                "s" => marks.insert("sports"),
                "c" => marks.insert("contemporary"),
                _ => false,
            };
            if matches!(word, "a" | "s" | "c") {
                continue;
            }
        }
        if nikon {
            let drive = match word {
                "af" => Some("af"),
                "af-s" => Some("af-s"),
                "af-p" => Some("af-p"),
                "af-i" => Some("af-i"),
                "ai" => Some("ai"),
                "ai-s" => Some("ai-s"),
                _ => None,
            };
            if let Some(d) = drive {
                marks.insert(d);
                continue;
            }
        }
        if word == "af" && matches!(maker, "samyang" | "rokinon") {
            marks.insert("af");
            continue;
        }
        // a teleconverter makes another optical system
        if word.starts_with("tc-") || word.starts_with("tele") && word.contains('+') || matches!(word, "+" | "converter" | "extender") {
            marks.insert("converter");
        }
        // a macro's reproduction ratio, and a year of issue ("Art 017")
        let bare = word.trim_matches(|c: char| !c.is_ascii_digit() && c != ':');
        if matches!(bare, "1:1" | "1:2") || word.len() == 3 && word.starts_with('0') && word.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if word.split('/').any(is_code) && !word.contains("mm") && !word.starts_with("f/") {
            codes.extend(word.split('/').filter(|w| is_code(w)).map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string()));
            continue;
        }
        for t in crate::tokens(word) {
            if crate::is_number(&t) {
                numbers.push(t);
            } else if let Some(m) = mark_of(&t) {
                marks.insert(m);
            } else if let Some(g) = ["apo", "ex"].into_iter().find(|g| *g == t) {
                grades.insert(g);
            }
        }
    }
    numbers.sort_unstable();
    Identity { numbers, marks, grades, codes, art_noted }
}

impl Identity {
    /// Whether the database's name `db` (whose profile states `codes` in any of its names) is this lens. Model codes
    /// settle nothing when only one side has them.
    fn is(&self, db: &Identity, codes: &BTreeSet<String>) -> bool {
        !self.numbers.is_empty()
            && self.numbers == db.numbers
            && self.marks.symmetric_difference(&db.marks).all(|m| *m == "art" && db.art_noted)
            && self.grades.is_subset(&db.grades)
            && (self.codes.is_empty() || codes.is_empty() || !self.codes.is_disjoint(codes))
    }
}

impl LensDb {
    /// The profile of exactly the lens `name` names (see the module). Of several calibrations of it: one whose frame
    /// is at least as large as the camera's (the largest such, or the largest frame when the camera is unknown),
    /// then the camera's mount, then the one stating the grades (APO, EX) the name does. `None` for a name without
    /// a maker.
    pub fn find_lens_strict(&self, name: &str, camera: Option<&Camera>) -> Option<&Profile> {
        let maker = maker_of(name)?;
        let want = identity(name, maker);
        let is_named = |p: &Profile| {
            let names: Vec<Identity> = p.models.iter().map(|m| identity(m, maker)).collect();
            let codes: BTreeSet<String> = names.iter().flat_map(|n| n.codes.iter().cloned()).collect();
            names.iter().any(|n| want.is(n, &codes))
        };
        // (a mount name is the database's own wording: "Nikon F" and "Nikon F AF" are one family, so the frame outranks it)
        let rank = |p: &Profile| {
            // a calibration on a smaller frame says nothing about the corners of a larger one
            let camera_crop = camera.and_then(|c| c.crop_factor);
            let covers = camera_crop.zip(p.crop_factor).is_none_or(|(c, lens)| lens <= c * 1.01);
            let mount = camera.is_none_or(|c| p.mounts.is_empty() || p.mounts.iter().any(|m| m.eq_ignore_ascii_case(&c.mount)));
            let exact_grades = p.models.iter().any(|m| identity(m, maker).grades == want.grades);
            // (a profile that states no frame is taken as a full frame's: it covers any)
            let frame = -p.crop_factor.unwrap_or(1.0);
            (covers, mount, exact_grades, frame)
        };
        self.lenses.iter().filter(|p| p.maker.to_lowercase().contains(maker) && is_named(p)).reduce(|best, p| {
            let (a, b) = (rank(best), rank(p));
            let order = (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2));
            // with a known camera, nearest to its frame from above; with none, the largest frame
            let frame = if camera.and_then(|c| c.crop_factor).is_some() { b.3.total_cmp(&a.3).reverse() } else { b.3.total_cmp(&a.3) };
            if order.then(frame).is_gt() { p } else { best }
        })
    }
}
