//! No English is left on screen: every window and screen in a language with a script of its own, so that whatever is
//! still in Latin letters is either a name, data, or a text nobody translated.

use std::collections::{BTreeMap, BTreeSet};

use lcc_engine::gpu::Unavailable;
use lcc_engine::gpu::cards::{AdapterEntry, AdapterKey, AdapterKind};
use serde_json::json;

use crate::example_machine::{Graphics, Machine};
use crate::i18n::Locale;
use crate::i18n::tr_format;
use crate::theme::UiFontSize;

/// Georgian shares no letter with English.
const LANGUAGE: Locale = Locale::Ka;

/// Latin text that stays as it is, each with why.
const ALLOWED: &[(&str, &str)] = &[
    ("ONNX Runtime", "a product, company or licence name"),
    ("NVIDIA CUDA", "a product, company or licence name"),
    ("NVIDIA", "a product, company or licence name"),
    ("CUDA", "a product, company or licence name"),
    ("TensorRT", "a product, company or licence name"),
    ("PhotoCraft", "a product, company or licence name"),
    ("Lightroom Classic", "a product, company or licence name"),
    ("Lightroom", "a product, company or licence name"),
    ("Capture One", "a product, company or licence name"),
    ("{app}", "a product, company or licence name"),
    ("DxO PhotoLab", "a product, company or licence name"),
    ("OpenStreetMap", "a product, company or licence name"),
    ("OpenAI", "a product, company or licence name"),
    ("GPT Image", "a product, company or licence name"),
    ("Content Credentials", "a product, company or licence name"),
    ("fal", "a product, company or licence name"),
    ("Black Forest Labs", "a product, company or licence name"),
    ("FLUX.2 klein", "a product, company or licence name"),
    ("FLUX Fill", "a product, company or licence name"),
    ("FLUX", "a product, company or licence name"),
    ("SAM License", "a product, company or licence name"),
    ("SAM 2.1", "a product, company or licence name"),
    ("SAM 3", "a product, company or licence name"),
    ("SAM", "a product, company or licence name"),
    ("OWLv2", "a product, company or licence name"),
    ("EoMT", "a product, company or licence name"),
    ("MI-GAN", "a product, company or licence name"),
    ("LaMa", "a product, company or licence name"),
    ("BiRefNet_lite", "a product, company or licence name"),
    ("Meta", "a product, company or licence name"),
    ("Immich", "a product, company or licence name"),
    ("MX Creative Keypad", "a product, company or licence name"),
    ("MX Creative Dialpad", "a product, company or licence name"),
    ("Loupedeck Live / CT", "a product, company or licence name"),
    ("Loupedeck+", "a product, company or licence name"),
    ("Lustre", "a product, company or licence name"),
    ("Witchcraft", "a product, company or licence name"),
    ("Eboda Colour", "a product, company or licence name"),
    ("Eboda", "a product, company or licence name"),
    ("Metal", "a product, company or licence name"),
    ("Vulkan", "a product, company or licence name"),
    ("DirectX 12", "a product, company or licence name"),
    ("Linux", "a product, company or licence name"),
    ("Windows", "a product, company or licence name"),
    ("macOS", "a product, company or licence name"),
    ("Finder", "a product, company or licence name"),
    ("Android", "a product, company or licence name"),
    ("Discord", "a product, company or licence name"),
    ("Rust", "a product, company or licence name"),
    ("Apache-2.0", "a product, company or licence name"),
    ("MIT", "a product, company or licence name"),
    ("OFL", "a product, company or licence name"),
    ("CC-BY-SA 3.0", "a product, company or licence name"),
    ("lensfun.github.io", "a product, company or licence name"),
    ("lensfun", "a product, company or licence name"),
    ("OpenCV Zoo", "a product, company or licence name"),
    ("Shippori Mincho", "a product, company or licence name"),
    ("BIZ UDPGothic", "a product, company or licence name"),
    ("BIZ UDMincho", "a product, company or licence name"),
    ("Inter", "a product, company or licence name"),
    ("NanumGothic", "a product, company or licence name"),
    ("Noto Sans CJK SC", "a product, company or licence name"),
    ("Noto Sans Symbols 2", "a product, company or licence name"),
    ("Noto Sans Symbols", "a product, company or licence name"),
    ("Noto Sans Arabic", "a product, company or licence name"),
    ("Noto Sans Thai", "a product, company or licence name"),
    ("Noto Sans Georgian", "a product, company or licence name"),
    ("Noto Sans Hebrew", "a product, company or licence name"),
    ("Noto Sans Devanagari", "a product, company or licence name"),
    ("Noto Sans Bengali", "a product, company or licence name"),
    ("Noto Sans Gurmukhi", "a product, company or licence name"),
    ("Noto Sans Gujarati", "a product, company or licence name"),
    ("Noto Sans Oriya", "a product, company or licence name"),
    ("Noto Sans Tamil", "a product, company or licence name"),
    ("Noto Sans Telugu", "a product, company or licence name"),
    ("Noto Sans Kannada", "a product, company or licence name"),
    ("Noto Sans Malayalam", "a product, company or licence name"),
    ("C2PA", "a product, company or licence name"),
    ("SynthID", "a product, company or licence name"),
    ("JPEG XL", "a file format, colour space or technical term"),
    ("JPEG", "a file format, colour space or technical term"),
    ("PNG", "a file format, colour space or technical term"),
    ("TIFF", "a file format, colour space or technical term"),
    ("HEIC", "a file format, colour space or technical term"),
    ("PSD", "a file format, colour space or technical term"),
    ("PDF", "a file format, colour space or technical term"),
    ("DNG", "a file format, colour space or technical term"),
    ("AVIF", "a file format, colour space or technical term"),
    ("WebP", "a file format, colour space or technical term"),
    ("OpenEXR", "a file format, colour space or technical term"),
    ("XMP", "a file format, colour space or technical term"),
    ("JSON", "a file format, colour space or technical term"),
    ("ProRes 422", "a file format, colour space or technical term"),
    ("H.264", "a file format, colour space or technical term"),
    ("MOV", "a file format, colour space or technical term"),
    ("MP4", "a file format, colour space or technical term"),
    ("Adobe RGB", "a file format, colour space or technical term"),
    ("ProPhoto RGB", "a file format, colour space or technical term"),
    ("ProPhoto", "a file format, colour space or technical term"),
    ("DisplayP3", "a file format, colour space or technical term"),
    ("sRGB", "a file format, colour space or technical term"),
    ("Rec.2020", "a file format, colour space or technical term"),
    ("RGB", "a file format, colour space or technical term"),
    ("ppi", "a file format, colour space or technical term"),
    ("dpi", "a file format, colour space or technical term"),
    ("ISO", "a file format, colour space or technical term"),
    ("RAW", "a file format, colour space or technical term"),
    ("raw", "a file format, colour space or technical term"),
    ("HDR", "a file format, colour space or technical term"),
    ("SDR", "a file format, colour space or technical term"),
    ("HSL", "a file format, colour space or technical term"),
    ("ICC", "a file format, colour space or technical term"),
    ("LUT", "a file format, colour space or technical term"),
    ("GPS", "a file format, colour space or technical term"),
    ("GPU", "a file format, colour space or technical term"),
    ("CPU", "a file format, colour space or technical term"),
    ("MIDI", "a file format, colour space or technical term"),
    ("URL", "a file format, colour space or technical term"),
    ("API", "a file format, colour space or technical term"),
    ("Exif", "a file format, colour space or technical term"),
    ("DCIM", "a file format, colour space or technical term"),
    ("wasm", "a file format, colour space or technical term"),
    ("Pixel Shift", "a file format, colour space or technical term"),
    ("Shift", "a key's name"),
    ("Ctrl", "a key's name"),
    ("Space", "a key's name"),
    ("Enter", "a key's name"),
    ("Esc", "a key's name"),
    ("Home", "a key's name"),
    ("End", "a key's name"),
    ("Tab", "a key's name"),
    ("model.safetensors", "a file, path or address the app or its documentation names"),
    ("vocab.json", "a file, path or address the app or its documentation names"),
    ("merges.txt", "a file, path or address the app or its documentation names"),
    ("facebook", "a file, path or address the app or its documentation names"),
    ("sam3-", "a file, path or address the app or its documentation names"),
    ("asset.read", "a file, path or address the app or its documentation names"),
    ("asset.view", "a file, path or address the app or its documentation names"),
    ("asset.download", "a file, path or address the app or its documentation names"),
    ("album.read", "a file, path or address the app or its documentation names"),
    ("person.read", "a file, path or address the app or its documentation names"),
    ("library.read", "a file, path or address the app or its documentation names"),
    ("https://photos.example.org", "a file, path or address the app or its documentation names"),
    ("{env}_CONFIG_DIR", "a file, path or address the app or its documentation names"),
    ("{date}-{text:Event}-{seq:3}", "a file, path or address the app or its documentation names"),
    ("{session}-{seq:4}", "a file, path or address the app or its documentation names"),
    ("{name}-Edit", "a file, path or address the app or its documentation names"),
    ("{name}", "a file, path or address the app or its documentation names"),
    ("{file}", "a file, path or address the app or its documentation names"),
    ("Anna Magdalena Wilhelmina Katharina of Weimar", "data of the test fixtures: names a user would have typed"),
    ("Anna and Robert, the long weekend by the lake", "data of the test fixtures: names a user would have typed"),
    ("Anna and Robert", "data of the test fixtures: names a user would have typed"),
    ("Anna B", "data of the test fixtures: names a user would have typed"),
    ("a very long name of a graphics card with its driver and its version", "data of the test fixtures: names a user would have typed"),
    ("Best of the lake", "data of the test fixtures: names a user would have typed"),
    ("Best", "data of the test fixtures: names a user would have typed"),
    ("Lantern 7", "data of the test fixtures: names a user would have typed"),
    ("Soft skin", "data of the test fixtures: names a user would have typed"),
    ("Warm", "data of the test fixtures: names a user would have typed"),
    ("Weddings", "data of the test fixtures: names a user would have typed"),
    ("Keeper", "data of the test fixtures: names a user would have typed"),
    ("Later", "data of the test fixtures: names a user would have typed"),
    ("The ones Anna asked for, to be printed and framed before the end of the year", "data of the test fixtures: names a user would have typed"),
    ("Main", "data of the test fixtures: names a user would have typed"),
    ("Portfolio", "data of the test fixtures: names a user would have typed"),
    ("Travel 2026", "data of the test fixtures: names a user would have typed"),
    ("Coastlines", "data of the test fixtures: names a user would have typed"),
    ("Deserts", "data of the test fixtures: names a user would have typed"),
    ("Night Sky", "data of the test fixtures: names a user would have typed"),
    ("Garden", "data of the test fixtures: names a user would have typed"),
    ("Mountains", "data of the test fixtures: names a user would have typed"),
    ("mountains", "data of the test fixtures: names a user would have typed"),
    ("sunrise", "data of the test fixtures: names a user would have typed"),
    ("canyon", "data of the test fixtures: names a user would have typed"),
    ("rock", "data of the test fixtures: names a user would have typed"),
    ("lake", "data of the test fixtures: names a user would have typed"),
    ("Lake", "data of the test fixtures: names a user would have typed"),
    ("Bride", "data of the test fixtures: names a user would have typed"),
    ("bride", "data of the test fixtures: names a user would have typed"),
    ("groom", "data of the test fixtures: names a user would have typed"),
    ("cake", "data of the test fixtures: names a user would have typed"),
    ("dance", "data of the test fixtures: names a user would have typed"),
    ("rings", "data of the test fixtures: names a user would have typed"),
    ("Places", "data of the test fixtures: names a user would have typed"),
    ("places", "data of the test fixtures: names a user would have typed"),
    ("Event", "data of the test fixtures: names a user would have typed"),
    ("Page 1", "data of the test fixtures: names a user would have typed"),
    ("Page 2", "data of the test fixtures: names a user would have typed"),
    ("Page 3", "data of the test fixtures: names a user would have typed"),
    ("Moving photos", "data of the test fixtures: names a user would have typed"),
    ("Signed by a different key.", "data of the test fixtures: names a user would have typed"),
    ("It is not a face recognition model {app} understands.", "data of the test fixtures: names a user would have typed"),
    ("The frame isn't evenly lit.", "data of the test fixtures: names a user would have typed"),
    ("The import stopped: the drive is full.", "data of the test fixtures: names a user would have typed"),
    ("Free some room on the drive, then continue.", "data of the test fixtures: names a user would have typed"),
    ("Checked 40 files: 1 is damaged.", "data of the test fixtures: names a user would have typed"),
    ("12 photos were not found", "data of the test fixtures: names a user would have typed"),
    ("12,000 of 680,000 photos are imported.", "data of the test fixtures: names a user would have typed"),
    ("3 smart collections use rules this app doesn't have", "data of the test fixtures: names a user would have typed"),
    ("Imported 1,204 photos and 38 collections.", "data of the test fixtures: names a user would have typed"),
    ("New Folder in “Weddings”", "data of the test fixtures: names a user would have typed"),
    ("The files already copied stay where they are.", "data of the test fixtures: names a user would have typed"),
    ("This lens has a calibration at 35 mm, f/2 already. Replace it?", "data of the test fixtures: names a user would have typed"),
    ("There is a location of that name already; give this one another.", "data of the test fixtures: names a user would have typed"),
    ("settings file unreadable", "data of the test fixtures: names a user would have typed"),
    ("changes not saved", "data of the test fixtures: names a user would have typed"),
    ("backup", "data of the test fixtures: names a user would have typed"),
    ("null", "data of the test fixtures: names a user would have typed"),
    ("track.flac", "data of the test fixtures: names a user would have typed"),
    ("User Presets", "a name stored in the library, shown as stored"),
    ("Default", "a name stored in the library, shown as stored"),
    ("Untitled Book", "a name stored in the library, shown as stored"),
    ("Mac", "a name stored in the library, shown as stored"),
    ("select a photo to enhance", "an error message: translated separately"),
    ("select at least 2 photos to merge", "an error message: translated separately"),
    ("Smart previews need a catalog on disk", "an error message: translated separately"),
    ("Dates", "data of the test fixtures: names a user would have typed"),
    ("{app} Exports", "data of the test fixtures: names a user would have typed"),
    ("{app} Demo", "data of the test fixtures: names a user would have typed"),
    ("Graphics", "data of the test fixtures: names a user would have typed"),
    ("Memory", "data of the test fixtures: names a user would have typed"),
    ("the lake", "data of the test fixtures: names a user would have typed"),
    ("„New“", "data of the test fixtures: names a user would have typed"),
    ("lrcat", "data of the test fixtures: names a user would have typed"),
    ("unreadable", "data of the test fixtures: names a user would have typed"),
    ("Remove what is in Mask 1?", "data of the test fixtures: names a user would have typed"),
    ("Radial Gradient", "a name stored in the library, shown as stored"),
    ("1 min", "the value of a field, typed back in this form"),
    ("© OpenStreetMap contributors", "a licence or attribution, quoted as it is written"),
    ("Depth Anything V2 Small", "a model's name"),
    ("MIT OR Apache-2.0", "a licence or attribution, quoted as it is written"),
    ("MIT AND Apache-2.0", "a licence or attribution, quoted as it is written"),
    ("Apache-2.0 (as labelled by OpenCV Zoo)", "a licence or attribution, quoted as it is written"),
    ("First use of widget ID", "egui's warning about a widget id used twice: a bug of its own"),
    ("Second use of widget ID", "egui's warning about a widget id used twice: a bug of its own"),
    ("backups", "the backup folder's name, a value of the setting"),
    ("Optics for new photos", "a name offered for a new preset, saved as it is shown"),
];

/// The profile manager's "Camera Profiles" in the test's language.
const CAMERA_PROFILES: &str = "კამერის პროფილები";

fn command_id(text: &str) -> bool {
    lcc_engine::command_specs().iter().any(|c| c.id == text) || crate::menus::ui_commands().any(|c| c.0 == text)
}

fn file_name(word: &str) -> bool {
    let word = word.trim_end_matches([':', '.', ',', ')']);
    let extension = std::path::Path::new(word).extension().and_then(|e| e.to_str()).unwrap_or_default();
    ["jpg", "jpeg", "nef", "cr3", "xmp", "lrcat", "lr"].iter().any(|k| extension.eq_ignore_ascii_case(k))
}

/// Whether no English word runs into or stands next to the `len` bytes at `at`, with only spaces between.
fn alone(text: &str, at: usize, len: usize) -> bool {
    let (Some(before), Some(after)) = (text.get(..at), text.get(at + len..)) else { return false };
    let glued = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphabetic());
    let word_before = before.trim_end().rsplit(' ').next().is_some_and(english_word);
    let word_after = after.trim_start().split(' ').next().is_some_and(english_word);
    !glued(before.chars().next_back()) && !glued(after.chars().next()) && !word_before && !word_after
}

/// Two letters or more and nothing else (a trailing colon or full stop aside).
fn english_word(word: &str) -> bool {
    let word = word.trim_end_matches([':', '.', ',']);
    word.len() >= 2 && word.bytes().all(|b| b.is_ascii_alphabetic())
}

/// What the screens are given as the computer's, or the build's, and so is not the app's own text.
#[derive(Default)]
struct Surroundings {
    /// Taken out of a text wherever they stand.
    parts: Vec<String>,
}

impl Surroundings {
    fn of(machine: &Machine) -> Self {
        let mut parts = vec![machine.device_name.clone(), machine.graphics_card.clone(), machine.plugins_dir.clone(), machine.sam3_dir.clone()];
        parts.extend([&machine.platform, &machine.export_dir, &machine.config_dir].into_iter().flatten().cloned());
        if let Some(g) = &machine.graphics {
            parts.extend(g.cards.iter().flat_map(|c| [Some(c.name.clone()), c.why_not.clone()]).flatten());
            parts.extend(g.adapter_name.clone());
            parts.extend(g.second.1.clone());
            parts.extend(g.unavailable.as_ref().map(ToString::to_string));
        }
        if let Some((devices, _)) = &machine.ml {
            parts.extend(
                devices.as_array().into_iter().flatten().filter(|d| d["kind"] == "gpu").filter_map(|d| d["name"].as_str()).map(str::to_string),
            );
        }
        parts.extend([crate::theme::font_credits(false), crate::theme::font_credits(true)]);
        // the longest first: a card's name with its interface before the name alone, a folder before one it is in
        parts.retain(|p| p.len() > 1);
        parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
        Surroundings { parts }
    }
}

fn card(name: &str, vendor: u32, usable: bool, why_not: Option<&str>) -> AdapterEntry {
    let backend = "vulkan".to_string();
    AdapterEntry {
        key: AdapterKey { backend: backend.clone(), vendor, device: 1, name: name.into(), index: 1 },
        name: name.into(),
        kind: AdapterKind::Dedicated,
        memory: None,
        backend,
        drives_screen: usable,
        usable,
        why_not: why_not.map(str::to_string),
    }
}

/// A computer whose one card can't render.
fn without_a_card() -> Machine {
    let reason = "ドライバーが応答しません";
    Machine {
        device_name: "Quillfeather".into(),
        graphics_card: "Zorvex Pebble 3".into(),
        plugins_dir: "/srv/quill/plugins".into(),
        sam3_dir: "/srv/quill/models".into(),
        os: Some("linux"),
        platform: Some("plan9-sparc".into()),
        export_dir: Some("/srv/quill/outbox".into()),
        config_dir: Some("/srv/quill/config".into()),
        graphics: Some(Graphics {
            cards: vec![card("Zorvex Pebble 3", 0x1111, false, Some("zorvex: too few buffers"))],
            editing: None,
            second: ("off", None),
            unavailable: Some(Unavailable::NoAdapter(reason.into())),
            adapter_name: None,
        }),
        ml: Some((
            json!([{"id": "auto", "name": "Automatic", "kind": "auto"}, {"id": "cpu", "name": "CPU", "kind": "cpu"}]),
            json!({"state": "notLoaded", "compiledIn": true}),
        )),
        ..Machine::pictures()
    }
}

/// A computer with two cards, the second of which did not start.
fn with_two_cards() -> Machine {
    let cards = vec![card("Brimstone Vortex 77", 0x10de, true, None), card("Marrow Glint 12", 0x2222, true, None)];
    let editing = cards.first().map(|c| c.key.to_string());
    Machine {
        device_name: "Hollyhock".into(),
        graphics_card: "Brimstone Vortex 77 (Vulkan)".into(),
        plugins_dir: r"Q:\Holly\Plugins".into(),
        sam3_dir: r"Q:\Holly\Models".into(),
        os: Some("windows"),
        platform: Some("amiga-m68k".into()),
        export_dir: Some(r"Q:\Holly\Outbox".into()),
        config_dir: Some(r"Q:\Holly\Config".into()),
        graphics: Some(Graphics {
            cards,
            editing,
            second: ("failed", Some("marrow fault 51: queue stalled".into())),
            unavailable: None,
            adapter_name: Some("Brimstone Vortex 77 (Vulkan)".into()),
        }),
        ml: Some((
            json!([{"id": "auto", "name": "Automatic", "kind": "auto"}, {"id": "gpu:0", "name": "Brimstone Vortex 77", "kind": "gpu", "nvidia": true, "usable": true}]),
            json!({"state": "notLoaded", "compiledIn": true}),
        )),
        ..Machine::pictures()
    }
}

/// What this computer would show: none of it may be on a screen that was given another's.
fn real_values_in(text: &str) -> Option<String> {
    let mut parts: Vec<String> = lcc_engine::gpu::adapters().into_iter().map(|card| card.name).collect();
    parts.extend(lcc_engine::gpu::adapter_name());
    parts.push(crate::control::default_export_dir());
    parts.extend(lcc_engine::config::config_dir().map(|d| d.display().to_string()));
    parts.extend(["HOME", "USERPROFILE"].iter().filter_map(std::env::var_os).filter_map(|h| h.into_string().ok()));
    let whole = [lcc_engine::device_sync::default_device_name(), lcc_engine::update::platform_text()];
    parts.into_iter().filter(|p| p.len() > 3).find(|p| text.contains(p.as_str())).or_else(|| whole.into_iter().find(|w| w == text))
}

/// The words of three letters or more (shorter ones, "On" or "OK", are not checked) that are left of `text` once everything allowed is taken out.
fn english(text: &str, around: &Surroundings) -> bool {
    // a translation that is the English on purpose, a shortcut or a command's id (the shortcut reference)
    if crate::i18n::translations(LANGUAGE).contains(text) || crate::shortcuts::parse(text).is_some() || command_id(text) {
        return false;
    }
    // the longest first, so that a short name takes nothing out of a longer one
    let mut allowed: Vec<String> = ALLOWED.iter().map(|(t, _)| lcc_brand::fill(t).replace("{env}", lcc_brand::ENV_PREFIX)).collect();
    allowed.sort_by_key(|t| std::cmp::Reverse(t.len()));
    let mut left = text.to_string();
    for part in &around.parts {
        left = left.replace(part.as_str(), "|");
    }
    // a name is taken out only where it stands as a whole: not out of a word, and not out of an English phrase ("Best" leaves
    // "Best at:" as it is). Again until nothing changes, so that two names side by side both go.
    loop {
        let before = left.len();
        for name in &allowed {
            while let Some(at) = left.match_indices(name.as_str()).map(|(at, _)| at).find(|&at| alone(&left, at, name.len())) {
                left.replace_range(at..at + name.len(), "|");
            }
        }
        if left.len() >= before {
            break;
        }
    }
    // (a file of the fixtures or the demo library, and a path)
    // (a camera's name, after its heading: which cameras have profiles depends on what else has run)
    if let Some((heading, _camera)) = left.split_once(" · ")
        && heading == CAMERA_PROFILES
    {
        left = heading.to_string();
    }
    let left = left.split(' ').filter(|word| !word.starts_with('/') && !word.starts_with("Users/") && !file_name(word)).collect::<Vec<_>>().join(" ");
    left.as_bytes().windows(3).any(|w| w.iter().all(u8::is_ascii_alphabetic))
}

fn note(painted: &mut BTreeMap<String, BTreeSet<String>>, text: &str, at: &str) {
    painted.entry(text.trim().replace('\n', " ")).or_default().insert(at.to_string());
}

#[test]
fn what_the_computer_gives_is_not_english_and_the_words_beside_it_still_are() {
    let around = Surroundings::of(&with_two_cards());
    for text in ["ვიდეობარათი: Marrow Glint 12", r"Q:\Holly\Outbox  (ნაგულისხმევი)", "Hollyhock", "ვერა: marrow fault 51: queue stalled"]
    {
        assert!(!english(text, &around), "{text}");
    }
    for text in ["Graphics card: Marrow Glint 12", "Rename Hollyhock", r"Exports go to Q:\Holly\Outbox", "Not used: marrow fault 51: queue stalled"] {
        assert!(english(text, &around), "{text}");
    }
}

/// Every text of every window and screen, on the computer `machine` makes, with where it was first seen.
fn screens_on(machine: fn() -> Machine, in_windows: Vec<String>) -> BTreeMap<String, BTreeSet<String>> {
    let mut painted = BTreeMap::new();
    // the release notes are English in every language but the few they are written in
    for line in in_windows {
        if let Some((at, text)) = line.split_once(": ")
            && !at.starts_with("whatsNew")
        {
            note(&mut painted, text, at);
        }
    }
    crate::i18n::set_language(LANGUAGE);
    let mut h = crate::tests_i18n_sweep::demo_on(Some(Box::new(machine())));
    crate::i18n::set_language(LANGUAGE);
    h.app.ui.language = LANGUAGE;
    crate::tests_i18n_sweep::walk(&mut h, |screen, h| {
        if screen != "whatsNew" {
            h.painted_text().iter().for_each(|text| note(&mut painted, text, screen));
        }
    });
    crate::i18n::set_language(Locale::En);
    painted
}

fn window_on(machine: fn() -> Machine, name: &str, window: &crate::tests_worst_case::Opens, dense: bool, out: &mut Vec<String>) {
    let size = [1400.0, 3000.0];
    let (_h, texts) = crate::tests_worst_case::open_on(Some(Box::new(machine())), size, UiFontSize::Medium, dense, LANGUAGE, name, window);
    out.extend(texts.into_iter().map(|p| p.text.replace('\n', " ")));
}

#[test]
fn no_window_or_screen_shows_english_in_another_script() {
    if !LANGUAGE.in_build() {
        lcc_testkit::skip!(Fonts, "built without a craft-fonts face for Georgian");
        return;
    }
    // no other test installs a plug-in meanwhile: the plug-in manager would list it by its name
    let _plugins = crate::tests_plugin_guard::Installed::claim("test.none");
    let none = crate::tests_worst_case::every_window(|name, window, dense, out| window_on(without_a_card, name, window, dense, out));
    let two = crate::tests_worst_case::every_window(|name, window, dense, out| window_on(with_two_cards, name, window, dense, out));
    let computers = [
        ("no usable card", without_a_card as fn() -> Machine, screens_on(without_a_card, none)),
        ("two cards", with_two_cards, screens_on(with_two_cards, two)),
    ];
    let mut lines = Vec::new();
    for (computer, machine, painted) in &computers {
        let around = Surroundings::of(&machine());
        for (text, at) in painted {
            let at = at.iter().next().map_or("", String::as_str);
            if let Some(real) = real_values_in(text) {
                lines.push(format!("{computer}: {text:?} on {at} shows this computer's {real:?}"));
            }
            if english(text, &around) {
                lines.push(format!("{computer}: {text:?} on {at}"));
            }
        }
    }
    assert!(lines.is_empty(), "{} text(s) in English or of this computer:\n{}", lines.len(), lines.join("\n"));

    // the rows that only some computers have were drawn, so they were checked
    let [(_, _, none), (_, _, two)] = &computers;
    crate::i18n::set_language(LANGUAGE);
    let tr = crate::i18n::tr;
    let (linux, windows) = (tr("Linux"), tr("Windows"));
    let rows = [
        (none, tr("Graphics card for editing").to_string(), true),
        (none, tr("Second graphics card").to_string(), false),
        (none, tr("Graphics cards for exports").to_string(), false),
        (none, tr_format!("Rendering on the CPU: {why}", why = "ドライバーが応答しません"), true),
        (none, tr_format!("No NVIDIA adapter detected · {platform}", platform = linux), true),
        (two, tr("Graphics card for editing").to_string(), true),
        (two, tr("Second graphics card").to_string(), true),
        (two, tr("Graphics cards for exports").to_string(), true),
        (two, tr_format!("Second graphics card not used: {why}", why = "marrow fault 51: queue stalled"), true),
        (two, tr_format!("Detected NVIDIA adapter: {name} · {platform}", name = "Brimstone Vortex 77", platform = windows), true),
    ];
    crate::i18n::set_language(Locale::En);
    for (painted, text, drawn) in rows {
        assert_eq!(painted.contains_key(&text), drawn, "{text}");
    }
}
