//! A denoise model's manifest: what the model takes and gives, how big its tiles are and who may use it, as
//! plain data.
//!
//! It comes from a `denoise-model.json` next to the `.onnx` file (an installed model keeps a copy of it in its own
//! folder). It is untrusted: [`validate`] must pass before a manifest is used, and [`parse`] applies it after reading
//! JSON of bounded size. A key that is not part of the manifest is an error, not something skipped: a misspelled
//! `sha256` or `licence` would otherwise quietly switch off the hash check or blank the terms. The licence, id and
//! address rules are the face models' (`crate::licence`).

use crate::licence::{Licence, valid_id};
use serde::{Deserialize, Serialize};

/// Largest `denoise-model.json` we read.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Largest model file we accept (bytes).
pub const MAX_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// What the model takes and what it gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Domain {
    /// The sensor's Bayer mosaic (black subtracted, white at 1, not white balanced) packed as four planes
    /// `[R, G1, G2, B]` of its 2 × 2 cells, forced to RGGB; gives camera RGB at the mosaic's resolution, so
    /// the picture is denoised and demosaiced in one step and must not be demosaiced again.
    BayerToRgb,
    /// A finished picture (a JPEG, PNG, TIFF …) as three planes `[R, G, B]` of gamma-encoded sRGB in 0 to 1; gives the
    /// same, at the same size. For photos that have no sensor data left to denoise.
    RgbToRgb,
    /// An upscaler for finished pictures: three planes of gamma-encoded sRGB in 0 to 1 in, the same at four times the
    /// size across out (Super Resolution). Never used to denoise.
    RgbToRgb4x,
}

impl Domain {
    /// Planes the model takes per tile.
    pub fn in_channels(self) -> usize {
        match self {
            Domain::BayerToRgb => 4,
            Domain::RgbToRgb | Domain::RgbToRgb4x => 3,
        }
    }

    /// Pixels the model gives across per cell it takes (the Bayer model demosaics: 2 × 2 pixels per cell).
    pub fn scale(self) -> usize {
        match self {
            Domain::BayerToRgb => 2,
            Domain::RgbToRgb => 1,
            Domain::RgbToRgb4x => 4,
        }
    }
}

/// How the model's output scale is brought back to the input's.
///
/// In JSON: `{"kind": "none"}` or `{"kind": "matchMean", "nominal": 1000000, "maxDeviation": 0.05}`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Gain {
    /// The output already has the input's scale.
    None,
    /// The output has a scale of its own, `nominal` times the input's (a million, for one model) and a little
    /// different from tile to tile. A raw (`bayerToRgb`) model's tiles are each scaled so that their channel means
    /// equal the input's; a tile too dark to measure, or whose measured scale is further than `maxDeviation` (a
    /// fraction, 0.05 = 5 %) from `nominal`, is scaled as if it were within that limit. A finished-picture model
    /// (`rgbToRgb`, `rgbToRgb4x`) has `nominal` taken out of its answer, and a denoiser's coarse colour is then
    /// brought back to the input's by at most `maxDeviation`.
    ///
    /// `maxDeviation` was written `max_deviation` by earlier versions; that spelling is still read.
    MatchMean {
        nominal: f32,
        #[serde(rename = "maxDeviation", alias = "max_deviation")]
        max_deviation: f32,
    },
}

/// A bad gain: the manifest field it is in and what is wrong with it.
pub(crate) type GainFault = (&'static str, &'static str);

impl Gain {
    /// Whether the numbers can be used: finite, and within the range a model's scale and drift can have. The one
    /// check both a manifest ([`validate`]) and a run ([`crate::run`]) make, so they cannot disagree.
    pub(crate) fn check(self) -> Result<(), GainFault> {
        if let Gain::MatchMean { nominal, max_deviation } = self {
            if !(nominal.is_finite() && (1e-6..=1e12).contains(&nominal)) {
                return Err(("gain.nominal", "must be between 0.000001 and 1000000000000"));
            }
            if !(max_deviation.is_finite() && (0.0..=0.5).contains(&max_deviation)) {
                return Err(("gain.maxDeviation", "must be between 0 and 0.5"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DenoiserManifest {
    /// Lowercase letters, digits, `.` `_` `-`.
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub licence: Licence,
    /// Where the weights come from (an `https://` page or file), for the user's information.
    #[serde(default)]
    pub source: Option<String>,
    /// Lowercase hex SHA-256 of the `.onnx` file, when known.
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// What the model was trained on, in plain words; says "undisclosed" when it is.
    #[serde(default)]
    pub provenance: String,
    pub domain: Domain,
    /// Side of the square the model runs on, in packed cells (the file's fixed input size).
    pub tile: u32,
    /// Cells neighbouring tiles share; the picture is blended across them.
    pub overlap: u32,
    pub gain: Gain,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ManifestError {
    #[error("`{0}` is not valid: {1}")]
    Field(&'static str, String),
    #[error("not a denoise-model manifest: {0}")]
    Parse(String),
    #[error("a manifest may be at most {MAX_MANIFEST_BYTES} bytes")]
    TooLarge,
}

fn bad<T>(field: &'static str, why: impl Into<String>) -> Result<T, ManifestError> {
    Err(ManifestError::Field(field, why.into()))
}

/// A character that changes how the text around it reads or hides itself: bidirectional overrides, zero-width and
/// invisible characters, line and paragraph separators and the tag block. The terms a user is shown before a model is
/// installed must read the way they are written. (The joiners U+200C and U+200D stay: some scripts need them.)
fn is_deceptive(c: char) -> bool {
    matches!(c,
        '\u{061C}' | '\u{180E}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}')
}

/// A display string of `min` to `max` characters; `\n` only where `multiline`.
fn text(field: &'static str, s: &str, min: usize, max: usize, multiline: bool) -> Result<(), ManifestError> {
    let n = s.chars().count();
    if n < min || n > max {
        return bad(field, format!("must be {min} to {max} characters"));
    }
    if s.chars().any(|c| c.is_control() && !(multiline && c == '\n')) {
        return bad(
            field,
            if multiline { "must not contain control characters other than line breaks" } else { "must be one line without control characters" },
        );
    }
    if s.chars().any(is_deceptive) {
        return bad(field, "must not contain invisible or text-direction characters");
    }
    Ok(())
}

fn url(field: &'static str, u: &Option<String>) -> Result<(), ManifestError> {
    match u {
        None => Ok(()),
        Some(u) if u.len() <= 500 && u.starts_with("https://") && !u.chars().any(|c| c.is_control() || c.is_whitespace()) => Ok(()),
        Some(_) => bad(field, "must be an https:// address of at most 500 characters"),
    }
}

/// Check a manifest from outside before trusting it.
pub fn validate(m: &DenoiserManifest) -> Result<(), ManifestError> {
    if !valid_id(&m.id) {
        return bad("id", "1 to 64 lowercase letters, digits, `.`, `_` or `-`, starting with a letter or digit");
    }
    text("name", &m.name, 1, 80, false)?;
    text("version", &m.version, 1, 40, false)?;
    text("provenance", &m.provenance, 0, 1000, true)?;
    text("licence.name", &m.licence.name, 0, 80, false)?;
    text("licence.notice", &m.licence.notice, 0, 2000, true)?;
    url("licence.url", &m.licence.url)?;
    url("source", &m.source)?;
    if let Some(h) = &m.sha256
        && !(h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    {
        return bad("sha256", "must be 64 lowercase hex digits");
    }
    if let Some(n) = m.size_bytes
        && (n == 0 || n > MAX_MODEL_BYTES)
    {
        return bad("sizeBytes", format!("must be between 1 and {MAX_MODEL_BYTES}"));
    }
    // a U-Net with four poolings wants a multiple of 16; nothing smaller than 64 or larger than 2048 is a tile
    if !(64..=crate::tiles::MAX_TILE as u32).contains(&m.tile) || !m.tile.is_multiple_of(16) {
        return bad("tile", "must be a multiple of 16 from 64 to 2048");
    }
    // tiles must overlap by less than half, or one tile's blend ramps would run into its other neighbour's
    if !m.overlap.is_multiple_of(2) || m.overlap < 16 || !crate::tiles::overlap_fits(m.tile as usize, m.overlap as usize) {
        return bad("overlap", "must be even, at least 16 and less than half the tile");
    }
    if let Err((field, why)) = m.gain.check() {
        return bad(field, why);
    }
    Ok(())
}

/// Read and validate a `denoise-model.json`.
pub fn parse(bytes: &[u8]) -> Result<DenoiserManifest, ManifestError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let m: DenoiserManifest = serde_json::from_slice(bytes).map_err(|e| ManifestError::Parse(e.to_string()))?;
    validate(&m)?;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> DenoiserManifest {
        DenoiserManifest {
            id: "nind-bayer".into(),
            name: "Bayer denoiser".into(),
            version: "1".into(),
            licence: Licence::default(),
            source: Some("https://example.org/model.onnx".into()),
            sha256: None,
            size_bytes: Some(31_000_000),
            provenance: "trained on real raw noise pairs".into(),
            domain: Domain::BayerToRgb,
            tile: 512,
            overlap: 64,
            gain: Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 },
        }
    }

    /// Which field `validate` blames, or `None` when the manifest is fine.
    fn blamed(edit: impl Fn(&mut DenoiserManifest)) -> Option<&'static str> {
        let mut m = sample();
        edit(&mut m);
        match validate(&m) {
            Ok(()) => None,
            Err(ManifestError::Field(f, _)) => Some(f),
            Err(other) => panic!("{other:?}"),
        }
    }

    #[test]
    fn bad_fields_are_named() {
        let cases: Vec<(&str, Box<dyn Fn(&mut DenoiserManifest)>)> = vec![
            ("id", Box::new(|m| m.id = "../evil".into())),
            ("id", Box::new(|m| m.id = String::new())),
            ("name", Box::new(|m| m.name = "x\u{7}".into())),
            ("source", Box::new(|m| m.source = Some("http://insecure".into()))),
            ("sha256", Box::new(|m| m.sha256 = Some("XYZ".into()))),
            ("sizeBytes", Box::new(|m| m.size_bytes = Some(0))),
            ("tile", Box::new(|m| m.tile = 500)),
            ("tile", Box::new(|m| m.tile = 4096)),
            ("overlap", Box::new(|m| m.overlap = 300)),
            ("overlap", Box::new(|m| m.overlap = 63)),
            ("gain.maxDeviation", Box::new(|m| m.gain = Gain::MatchMean { nominal: 1.0, max_deviation: f32::NAN })),
            ("gain.maxDeviation", Box::new(|m| m.gain = Gain::MatchMean { nominal: 1.0, max_deviation: 2.0 })),
            ("gain.nominal", Box::new(|m| m.gain = Gain::MatchMean { nominal: 0.0, max_deviation: 0.1 })),
            ("gain.nominal", Box::new(|m| m.gain = Gain::MatchMean { nominal: f32::INFINITY, max_deviation: 0.1 })),
        ];
        for (field, edit) in cases {
            assert_eq!(blamed(edit), Some(field), "{field}");
        }
        assert_eq!(blamed(|_| {}), None);
    }

    #[test]
    fn tile_and_overlap_are_pinned_at_each_edge() {
        // tile: 64 to 2048 in steps of 16, both ends in, one step outside each end out, and a non-multiple out
        for (tile, ok) in
            [(48, false), (63, false), (64, true), (65, false), (80, true), (2032, true), (2048, true), (2049, false), (2064, false), (0, false)]
        {
            let got = blamed(|m| {
                m.tile = tile;
                m.overlap = 16;
            });
            assert_eq!(got.is_none(), ok, "tile {tile}: {got:?}");
            assert!(ok || got == Some("tile"), "tile {tile}: {got:?}");
        }
        // overlap on a 512 tile: even, 16 or more, and strictly less than half (256 is half: out, 254 in)
        for (overlap, ok) in
            [(0, false), (14, false), (15, false), (16, true), (18, true), (254, true), (255, false), (256, false), (258, false), (u32::MAX, false)]
        {
            let got = blamed(|m| m.overlap = overlap);
            assert_eq!(got.is_none(), ok, "overlap {overlap}: {got:?}");
            assert!(ok || got == Some("overlap"), "overlap {overlap}: {got:?}");
        }
        // the smallest tile: 16 fits, 32 is half of 64
        assert_eq!(blamed(|m| (m.tile, m.overlap) = (64, 30)), None);
        assert_eq!(blamed(|m| (m.tile, m.overlap) = (64, 32)), Some("overlap"));
        assert_eq!(blamed(|m| (m.tile, m.overlap) = (64, 16)), None);
    }

    #[test]
    fn gain_size_hash_text_and_address_limits_are_pinned_at_each_edge() {
        let gain = |nominal: f32, max_deviation: f32| move |m: &mut DenoiserManifest| m.gain = Gain::MatchMean { nominal, max_deviation };
        for (nominal, ok) in
            [(1e-6f32, true), (0.9e-6, false), (1e12, true), (1.1e12, false), (-1.0, false), (f32::NAN, false), (f32::NEG_INFINITY, false)]
        {
            assert_eq!(blamed(gain(nominal, 0.1)).is_none(), ok, "nominal {nominal}");
        }
        for (dev, ok) in [(0.0f32, true), (0.5, true), (0.5001, false), (-0.0001, false), (f32::INFINITY, false)] {
            assert_eq!(blamed(gain(1.0, dev)).is_none(), ok, "maxDeviation {dev}");
        }
        assert_eq!(blamed(|m| m.gain = Gain::None), None);
        // sizeBytes: 1 to the largest model
        for (n, ok) in [(0u64, false), (1, true), (MAX_MODEL_BYTES, true), (MAX_MODEL_BYTES + 1, false)] {
            assert_eq!(blamed(|m| m.size_bytes = Some(n)).is_none(), ok, "sizeBytes {n}");
        }
        assert_eq!(blamed(|m| m.size_bytes = None), None);
        // sha256: exactly 64 lowercase hex digits
        for (h, ok) in [
            ("a".repeat(64), true),
            ("a".repeat(63), false),
            ("a".repeat(65), false),
            ("A".repeat(64), false),
            ("g".repeat(64), false),
            (String::new(), false),
        ] {
            assert_eq!(blamed(|m| m.sha256 = Some(h.clone())).is_none(), ok, "sha256 {h:?}");
        }
        // text lengths count characters, not bytes
        let text_cases: [(&str, usize, usize, fn(&mut DenoiserManifest, String)); 5] = [
            ("name", 1, 80, |m, s| m.name = s),
            ("version", 1, 40, |m, s| m.version = s),
            ("provenance", 0, 1000, |m, s| m.provenance = s),
            ("licence.name", 0, 80, |m, s| m.licence.name = s),
            ("licence.notice", 0, 2000, |m, s| m.licence.notice = s),
        ];
        for (field, min, max, set) in text_cases {
            for (n, ok) in [(min.saturating_sub(1), min == 0), (min, true), (max, true), (max + 1, false)] {
                if n == 0 && min > 0 {
                    assert_eq!(blamed(|m| set(m, String::new())), Some(field), "{field} empty");
                    continue;
                }
                let got = blamed(|m| set(m, "é".repeat(n)));
                assert_eq!(got.is_none(), ok, "{field} of {n} characters (2 bytes each): {got:?}");
            }
        }
        // addresses: https only (the scheme is lower case), at most 500 bytes, no spaces
        let url = |n: usize| format!("https://{}", "a".repeat(n - 8));
        for (u, ok) in [
            (url(500), true),
            (url(501), false),
            ("HTTPS://example.org".to_string(), false),
            ("https://a b".to_string(), false),
            ("ftp://x".to_string(), false),
        ] {
            assert_eq!(blamed(|m| m.source = Some(u.clone())).is_none(), ok, "source {u:?}");
            let got = blamed(|m| m.licence.url = Some(u.clone()));
            assert_eq!(got.is_none(), ok, "licence.url {u:?}");
            assert!(ok || got == Some("licence.url"));
        }
    }

    #[test]
    fn text_that_hides_itself_or_breaks_lines_where_one_line_is_shown_is_refused() {
        // a line break belongs in the notice and the provenance, not in what is shown as one line
        assert_eq!(blamed(|m| m.licence.notice = "line one\nline two".into()), None);
        assert_eq!(blamed(|m| m.provenance = "line one\nline two".into()), None);
        for edit in [
            (|m: &mut DenoiserManifest| m.name = "Bayer\ndenoiser".into()) as fn(&mut DenoiserManifest),
            |m| m.version = "1\n2".into(),
            |m| m.licence.name = "MIT\nNo".into(),
        ] {
            assert!(blamed(edit).is_some());
        }
        // tabs and carriage returns are control characters everywhere
        assert_eq!(blamed(|m| m.licence.notice = "a\tb".into()), Some("licence.notice"));
        assert_eq!(blamed(|m| m.licence.notice = "a\r\nb".into()), Some("licence.notice"));
        // text-direction overrides, zero-width and invisible characters, and line separators spoof or hide terms
        for c in [
            '\u{202E}',
            '\u{202A}',
            '\u{2066}',
            '\u{2069}',
            '\u{200B}',
            '\u{200E}',
            '\u{2060}',
            '\u{FEFF}',
            '\u{2028}',
            '\u{2029}',
            '\u{061C}',
            '\u{E0041}',
        ] {
            for (field, edit) in [
                ("name", (|m: &mut DenoiserManifest, s: String| m.name = s) as fn(&mut DenoiserManifest, String)),
                ("licence.notice", |m, s| m.licence.notice = s),
                ("provenance", |m, s| m.provenance = s),
            ] {
                let got = blamed(|m| edit(m, format!("free{c}to use")));
                assert_eq!(got, Some(field), "U+{:04X} in {field}", c as u32);
            }
        }
        // ordinary non-ASCII text, and the joiners some scripts need, are fine
        assert_eq!(blamed(|m| m.licence.notice = "商用可。 ZWJ\u{200D} ZWNJ\u{200C}".into()), None);
    }

    #[test]
    fn parse_is_bounded_and_tolerant() {
        assert_eq!(parse(&vec![b' '; MAX_MANIFEST_BYTES + 1]), Err(ManifestError::TooLarge));
        assert!(matches!(parse(b"{ nope"), Err(ManifestError::Parse(_))));
        assert!(matches!(parse(b""), Err(ManifestError::Parse(_))));
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend(serde_json::to_vec(&sample()).unwrap());
        assert!(parse(&with_bom).is_ok());
        // exactly the largest size is read: the bound is on the file, and white space counts
        let mut at_the_limit = serde_json::to_vec(&sample()).unwrap();
        at_the_limit.resize(MAX_MANIFEST_BYTES, b' ');
        assert_eq!(at_the_limit.len(), MAX_MANIFEST_BYTES);
        assert!(parse(&at_the_limit).is_ok());
        at_the_limit.push(b' ');
        assert_eq!(parse(&at_the_limit), Err(ManifestError::TooLarge));
    }

    /// A manifest written the way docs/denoise.md describes it, key by key: not produced by this code's own writer.
    const DOCUMENTED: &str = r#"{
        "id": "my-denoiser",
        "name": "My denoiser",
        "version": "2",
        "licence": {"name": "CC BY 4.0", "commercial": "yes", "url": "https://example.org/licence", "notice": "Credit the authors."},
        "source": "https://example.org/model.onnx",
        "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "sizeBytes": 31091398,
        "provenance": "trained on real raw noise pairs",
        "domain": "bayerToRgb",
        "tile": 512,
        "overlap": 64,
        "gain": {"kind": "matchMean", "nominal": 1000000.0, "maxDeviation": 0.05}
    }"#;

    #[test]
    fn a_manifest_written_by_hand_in_the_documented_form_is_read() {
        let m = parse(DOCUMENTED.as_bytes()).unwrap();
        assert_eq!(m.gain, Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 });
        assert_eq!((m.id.as_str(), m.domain, m.tile, m.overlap, m.size_bytes), ("my-denoiser", Domain::BayerToRgb, 512, 64, Some(31_091_398)));
        assert_eq!(m.licence.commercial, crate::licence::Commercial::Yes);
        assert_eq!(m.sha256.as_deref(), Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"));
        // the other domains and a gain of none, the minimum a manifest needs
        let min = r#"{"id":"x","name":"X","version":"1","domain":"rgbToRgb4x","tile":64,"overlap":16,"gain":{"kind":"none"}}"#;
        let m = parse(min.as_bytes()).unwrap();
        assert_eq!((m.domain, m.gain, m.licence.commercial), (Domain::RgbToRgb4x, Gain::None, crate::licence::Commercial::Unknown));
    }

    #[test]
    fn what_is_written_is_what_is_documented_and_the_old_spelling_is_still_read() {
        let written = serde_json::to_value(sample()).unwrap();
        assert_eq!(written["gain"]["maxDeviation"], 0.05f32 as f64);
        assert!(written["gain"].get("max_deviation").is_none(), "{written}");
        assert_eq!(parse(&serde_json::to_vec(&written).unwrap()).unwrap(), sample());
        // earlier versions wrote `max_deviation`: the installed copies they made still load
        let old = DOCUMENTED.replace("maxDeviation", "max_deviation");
        assert_eq!(parse(old.as_bytes()).unwrap().gain, Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 });
    }

    #[test]
    fn a_key_that_is_not_part_of_the_manifest_is_an_error_naming_it() {
        // each of these would have been dropped, and the default of the field it was meant for applied
        for (right, wrong) in [("sha256", "sha-256"), ("licence", "license"), ("sizeBytes", "size"), ("provenance", "provenence"), ("source", "url")]
        {
            let spoiled = DOCUMENTED.replace(&format!("\"{right}\""), &format!("\"{wrong}\""));
            assert_ne!(spoiled, DOCUMENTED);
            match parse(spoiled.as_bytes()) {
                Err(ManifestError::Parse(why)) => assert!(why.contains("unknown field") && why.contains(wrong), "{wrong}: {why}"),
                other => panic!("{wrong}: {other:?}"),
            }
        }
        let extra = DOCUMENTED.replace("\"tile\": 512,", "\"tile\": 512, \"tiles\": 512,");
        assert!(matches!(parse(extra.as_bytes()), Err(ManifestError::Parse(why)) if why.contains("`tiles`")));
        // inside the licence and the gain too
        let licence = DOCUMENTED.replace("\"commercial\"", "\"comercial\"");
        assert!(matches!(parse(licence.as_bytes()), Err(ManifestError::Parse(why)) if why.contains("comercial")));
        let gain = DOCUMENTED.replace("\"nominal\"", "\"nominall\"");
        assert!(matches!(parse(gain.as_bytes()), Err(ManifestError::Parse(why)) if why.contains("nominall")));
        let kind = DOCUMENTED.replace("matchMean", "match-mean");
        assert!(matches!(parse(kind.as_bytes()), Err(ManifestError::Parse(_))));
    }

    #[test]
    fn json_of_the_wrong_shape_is_an_error_not_a_panic() {
        for bad in [
            "[]",
            "null",
            "\"x\"",
            r#"{"id": 5}"#,
            r#"{"id":"x","name":"X","version":"1","domain":"rgbToRgb","tile":"512","overlap":16,"gain":{"kind":"none"}}"#,
            r#"{"id":"x","name":"X","version":"1","domain":"rgbToRgb","tile":-64,"overlap":16,"gain":{"kind":"none"}}"#,
            r#"{"id":"x","name":"X","version":"1","domain":"rgbToRgb","tile":64.5,"overlap":16,"gain":{"kind":"none"}}"#,
            r#"{"id":"x","name":"X","version":"1","domain":"rgbToRgb","tile":64,"overlap":16,"gain":{"kind":"matchMean","nominal":1}}"#,
        ] {
            assert!(matches!(parse(bad.as_bytes()), Err(ManifestError::Parse(_))), "{bad}");
        }
        // deep nesting stops at serde_json's recursion limit
        let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        assert!(matches!(parse(deep.as_bytes()), Err(ManifestError::Parse(_))));
    }
}
