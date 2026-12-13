//! What the retired slideshow settings left in users' files (#2065). The slideshow is the
//! Slideshow module's now (`lcc-classic-slideshow`, settings in the app's UI state); the old
//! playback, layout, overlay and title settings that a library's `prefs.json` and the app store's
//! `shared.json` hold are kept here as read (each section a JSON object, the print dialog's templates
//! and folders a non-empty JSON list; a damaged value of another shape is dropped, and so is not
//! written back) and written back unchanged (an older build still finds them), and
//! `<config>/slideshow-templates` is only named, never written. The Slideshow module reads them
//! once and brings them over (`lcc_classic_slideshow::legacy`).

use serde_json::Value;

/// The folder under the settings folder the old template files are in.
pub const DIR_NAME: &str = "slideshow-templates";

/// The old settings as stored (each section a JSON object, or absent).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegacySlideshow {
    /// `slideshow` (playback: durations, fade colour, order, repeat, manual).
    pub playback: Option<Value>,
    /// `slideLayout` (margins, aspect, options, backdrop).
    pub layout: Option<Value>,
    /// `slideOverlays` (identity plate, rating stars, texts, watermark).
    pub overlays: Option<Value>,
    /// `slideTitles` (intro and ending screens).
    pub titles: Option<Value>,
    /// The old user templates' folder (`<config>/slideshow-templates`), set by hosts that have one.
    pub templates_dir: Option<std::path::PathBuf>,
}

/// A stored section worth keeping: a JSON object (anything else, a damaged file's, is dropped).
pub(crate) fn section(v: Option<Value>) -> Option<Value> {
    v.filter(Value::is_object)
}

/// A stored list worth keeping (the retired print dialog's templates and folders): a non-empty
/// JSON array, kept as read; anything else is dropped.
pub(crate) fn list(v: Option<Value>) -> Option<Value> {
    v.filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
}

/// The key of the app store's sections in [`Session::legacy_slideshow_sources`] (a library's is its folder).
pub const STORE_SOURCE_KEY: &str = "app store";

/// The six retired values a library's `prefs.json` and the app store's `shared.json` hold, as stored, by name: the one
/// shape every reader and writer of them uses ([`crate::app_store::Habits`] and the library's `PrefsFile` flatten it,
/// so the file keys are written once, here; [`Session::legacy_stored`] and [`Session::set_legacy_stored`] move it in
/// and out of the session). A swap of two of them does not compile.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LegacyStored {
    /// `slideshow` (playback).
    #[serde(rename = "slideshow", skip_serializing_if = "Option::is_none")]
    pub playback: Option<Value>,
    /// `slideLayout`.
    #[serde(rename = "slideLayout", skip_serializing_if = "Option::is_none")]
    pub layout: Option<Value>,
    /// `slideOverlays`.
    #[serde(rename = "slideOverlays", skip_serializing_if = "Option::is_none")]
    pub overlays: Option<Value>,
    /// `slideTitles`.
    #[serde(rename = "slideTitles", skip_serializing_if = "Option::is_none")]
    pub titles: Option<Value>,
    /// `printTemplates` (the retired print dialog's templates, a list).
    #[serde(rename = "printTemplates", skip_serializing_if = "Option::is_none")]
    pub print_templates: Option<Value>,
    /// `printTemplateFolders` (the retired print dialog's template folders, a list).
    #[serde(rename = "printTemplateFolders", skip_serializing_if = "Option::is_none")]
    pub print_template_folders: Option<Value>,
}

impl LegacyStored {
    /// The six values of a file's keys as read (`map` may hold others, which are left alone and not copied); a value
    /// that is not of the shape a key takes (any JSON is) is kept as is, [`Self::checked`] drops what is not worth
    /// keeping.
    pub(crate) fn from_keys(map: &serde_json::Map<String, Value>) -> Self {
        let get = |k: &str| map.get(k).cloned();
        LegacyStored {
            playback: get("slideshow"),
            layout: get("slideLayout"),
            overlays: get("slideOverlays"),
            titles: get("slideTitles"),
            print_templates: get("printTemplates"),
            print_template_folders: get("printTemplateFolders"),
        }
    }

    /// What was read from a file: a section that isn't an object and a list that isn't a non-empty array are dropped
    /// ([`section`], [`list`]).
    pub(crate) fn checked(self) -> Self {
        LegacyStored {
            playback: section(self.playback),
            layout: section(self.layout),
            overlays: section(self.overlays),
            titles: section(self.titles),
            print_templates: list(self.print_templates),
            print_template_folders: list(self.print_template_folders),
        }
    }

    /// The four slideshow sections only (the print dialog's lists left out).
    pub(crate) fn slideshow(&self) -> LegacySlideshow {
        LegacySlideshow {
            playback: self.playback.clone(),
            layout: self.layout.clone(),
            overlays: self.overlays.clone(),
            titles: self.titles.clone(),
            templates_dir: None,
        }
    }
}

/// One place the retired slideshow settings were found, for the host to bring over ([`Session::legacy_slideshow_sources`]).
#[derive(Clone, Debug, PartialEq)]
pub struct LegacySource {
    /// What names this source for "brought over already": [`STORE_SOURCE_KEY`] for the app store's sections (shared by
    /// every library that uses it, so brought over once), else the library's folder (an unsaved session's is empty).
    /// A host keeps the keys it has handled; a key never means two different things.
    pub key: String,
    /// The sections found there (`templates_dir` unset).
    pub sections: LegacySlideshow,
}

impl crate::Session {
    /// The six stored values by name ([`LegacyStored`]).
    pub(crate) fn legacy_stored(&self) -> LegacyStored {
        let l = &self.legacy_slideshow;
        LegacyStored {
            playback: l.playback.clone(),
            layout: l.layout.clone(),
            overlays: l.overlays.clone(),
            titles: l.titles.clone(),
            print_templates: self.legacy_print[0].clone(),
            print_template_folders: self.legacy_print[1].clone(),
        }
    }

    /// Take the six stored values as read from a file: a section that isn't an object and a list that isn't a
    /// non-empty array are dropped ([`LegacyStored::checked`]).
    pub(crate) fn set_legacy_stored(&mut self, stored: LegacyStored) {
        let LegacyStored { playback, layout, overlays, titles, print_templates, print_template_folders } = stored.checked();
        self.legacy_slideshow.playback = playback;
        self.legacy_slideshow.layout = layout;
        self.legacy_slideshow.overlays = overlays;
        self.legacy_slideshow.titles = titles;
        self.legacy_print = [print_templates, print_template_folders];
    }

    /// Where the retired slideshow settings of the open library are, each place once, for the host to bring over once
    /// per [`LegacySource::key`] (nothing is read, written or marked here; a source with no section is left out):
    /// - a library that keeps its own settings (or no app store): its own sections, keyed by its folder;
    /// - a library on the app store: the store's sections ([`STORE_SOURCE_KEY`]: one set for every library, and a
    ///   library that merged first put its own there), then the sections of the library's own `prefs.json` that
    ///   differ from the store's, keyed by its folder. The store keeps the first library's section and leaves a later
    ///   library's differing one in that library's file ([`crate::app_store`]), so without this second source it
    ///   would never be offered;
    /// - no library open (a demo session): the session's sections, key empty.
    ///
    /// An unsaved session's library has no file, so no second source.
    pub fn legacy_slideshow_sources(&self) -> Vec<LegacySource> {
        let key_of = |l: &crate::library::Library| l.dir.display().to_string();
        let mut out = Vec::new();
        let mut push = |key: String, sections: LegacySlideshow| {
            if sections.playback.is_some() || sections.layout.is_some() || sections.overlays.is_some() || sections.titles.is_some() {
                out.push(LegacySource { key, sections });
            }
        };
        let session = self.legacy_stored().slideshow();
        match self.library.as_ref() {
            None => push(String::new(), session),
            Some(l) if !self.uses_app_store() => push(key_of(l), session),
            Some(l) => {
                let own = l.frozen_legacy().checked().slideshow();
                // (a section is a value: "differs" is a different value, an absent one differs from nothing)
                let differing = |mine: &Option<Value>, theirs: Option<Value>| theirs.filter(|t| mine.as_ref() != Some(t));
                let apart = LegacySlideshow {
                    playback: differing(&session.playback, own.playback),
                    layout: differing(&session.layout, own.layout),
                    overlays: differing(&session.overlays, own.overlays),
                    titles: differing(&session.titles, own.titles),
                    templates_dir: None,
                };
                push(STORE_SOURCE_KEY.to_string(), session);
                push(key_of(l), apart);
            }
        }
        out
    }

    /// Name the old slideshow templates folder (`<config>/slideshow-templates`) so the
    /// Slideshow module can bring its templates over once (desktop, Android and CLI hosts).
    pub fn with_legacy_slideshow_templates(mut self) -> Self {
        self.legacy_slideshow.templates_dir = crate::config::config_dir().map(|d| d.join(DIR_NAME));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn full() -> LegacyStored {
        LegacyStored {
            playback: Some(json!({"v": 1})),
            layout: Some(json!({"v": 2})),
            overlays: Some(json!({"v": 3})),
            titles: Some(json!({"v": 4})),
            print_templates: Some(json!([{"name": "T"}])),
            print_template_folders: Some(json!(["F"])),
        }
    }

    /// The file keys are the ones prefs.json and shared.json have always used, one per value, and a file's keys read
    /// back into the same fields (`from_keys` and serde agree: a key typed twice cannot drift).
    #[test]
    fn the_six_values_keep_their_file_keys() {
        let Value::Object(map) = serde_json::to_value(full()).unwrap() else { panic!("not an object") };
        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        let mut want = vec!["slideshow", "slideLayout", "slideOverlays", "slideTitles", "printTemplates", "printTemplateFolders"];
        want.sort_unstable();
        assert_eq!(keys.iter().copied().collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>(), want);
        assert_eq!(map["slideshow"], json!({"v": 1}));
        assert_eq!(map["slideLayout"], json!({"v": 2}));
        assert_eq!(map["slideOverlays"], json!({"v": 3}));
        assert_eq!(map["slideTitles"], json!({"v": 4}));
        assert_eq!(map["printTemplates"], json!([{"name": "T"}]));
        assert_eq!(map["printTemplateFolders"], json!(["F"]));
        assert_eq!(LegacyStored::from_keys(&map), full());
        assert_eq!(serde_json::from_value::<LegacyStored>(Value::Object(map)).unwrap(), full());
        // an absent value writes no key; other keys of the file are left alone
        let Value::Object(none) = serde_json::to_value(LegacyStored::default()).unwrap() else { panic!("not an object") };
        assert!(none.is_empty());
        let mut other = serde_json::Map::new();
        other.insert("exportPresets".into(), json!([1]));
        assert_eq!(LegacyStored::from_keys(&other), LegacyStored::default());
    }

    /// What is kept: a section is an object (an empty one too), a list non-empty; the rest is dropped.
    #[test]
    fn checked_keeps_objects_and_non_empty_lists_only() {
        let bad = LegacyStored {
            playback: Some(json!([1])),
            layout: Some(json!({})),
            overlays: Some(json!(null)),
            titles: Some(json!("x")),
            print_templates: Some(json!([])),
            print_template_folders: Some(json!({"a": 1})),
        };
        let got = bad.checked();
        assert_eq!(got, LegacyStored { layout: Some(json!({})), ..LegacyStored::default() });
        assert_eq!(full().checked(), full());
        // set/get through the session: each value lands in its own field
        let mut s = crate::Session::new();
        s.set_legacy_stored(full());
        assert_eq!(s.legacy_slideshow.playback, Some(json!({"v": 1})));
        assert_eq!(s.legacy_slideshow.titles, Some(json!({"v": 4})));
        assert_eq!(s.legacy_print, [Some(json!([{"name": "T"}])), Some(json!(["F"]))]);
        assert_eq!(s.legacy_stored(), full());
    }
}
