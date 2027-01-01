#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppState<'a> {
    pub dialog: Option<&'a str>,
    pub library: bool,
    pub panel: Option<&'a str>,
    pub section: Option<&'a str>,
    pub mask_selected: bool,
    pub tool: Option<&'a str>,
}

pub fn context_key(s: &AppState) -> String {
    if let Some(d) = s.dialog.filter(|d| !d.is_empty()) {
        return format!("dialog.{d}");
    }
    if s.library {
        return "library".into();
    }
    match s.panel {
        Some("crop") => "crop".into(),
        Some("remove") => "remove".into(),
        Some("redeye") => "redeye".into(),
        Some("masking") => if s.tool == Some("brush") { "masking.mask.brush" } else { "masking" }.into(),
        _ => match s.section.filter(|s| !s.is_empty()) {
            Some(sec) => format!("develop.{sec}"),
            None => "develop".into(),
        },
    }
}

pub fn fallbacks(key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut k = key.trim();
    while !k.is_empty() {
        out.push(k.to_string());
        match k.rfind('.') {
            Some(i) => k = k.get(..i).unwrap_or(""),
            None => break,
        }
    }
    if out.last().map(String::as_str) != Some("default") {
        out.push("default".into());
    }
    out
}

pub const KNOWN: &[(&str, &str)] = &[
    ("default", "Anywhere"),
    ("library", "Library (grid)"),
    ("develop", "Edit"),
    // one for each section of the Edit panel
    ("develop.custom", "Edit: Custom"),
    ("develop.light", "Edit: Basic"),
    ("develop.primaries", "Edit: Primaries"),
    ("develop.hsl", "Edit: HSL Curves"),
    ("develop.levels", "Edit: Levels"),
    ("develop.toneEq", "Edit: Tone Equalizer"),
    ("develop.curve", "Edit: Tone Curve"),
    ("develop.mixer", "Edit: Color Mixer"),
    ("develop.grading", "Edit: Color Grading"),
    ("develop.detail", "Edit: Detail"),
    ("develop.retouch", "Edit: Retouch"),
    ("develop.optics", "Edit: Lens Corrections"),
    ("develop.lensBlur", "Edit: Lens Blur"),
    ("develop.geometry", "Edit: Transform"),
    ("develop.effects", "Edit: Effects"),
    ("develop.calibration", "Edit: Calibration"),
    ("develop.pluginFilters", "Edit: Plug-in Filters"),
    ("crop", "Crop & Rotate"),
    ("remove", "Remove"),
    ("redeye", "Red Eye"),
    ("masking", "Masks panel"),
    ("masking.mask.brush", "Masks panel: painting with the Brush"),
    ("dialog", "Any dialog"),
    ("dialog.export", "Export dialog"),
    ("dialog.import", "Import dialog"),
    ("dialog.settings", "Settings"),
];

pub fn label(key: &str) -> &str {
    KNOWN.iter().find(|(k, _)| *k == key).map_or(key, |(_, l)| l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_app_state() {
        let s = AppState::default();
        assert_eq!(context_key(&s), "develop");
        assert_eq!(context_key(&AppState { library: true, ..s }), "library");
        assert_eq!(context_key(&AppState { dialog: Some("export"), library: true, ..s }), "dialog.export", "a dialog wins");
        assert_eq!(context_key(&AppState { panel: Some("edit"), section: Some("mixer"), ..s }), "develop.mixer");
        assert_eq!(context_key(&AppState { panel: Some("crop"), section: Some("mixer"), ..s }), "crop");
        assert_eq!(context_key(&AppState { panel: Some("masking"), ..s }), "masking");
        assert_eq!(context_key(&AppState { panel: Some("masking"), mask_selected: true, ..s }), "masking");
        assert_eq!(context_key(&AppState { panel: Some("masking"), mask_selected: true, tool: Some("brush"), ..s }), "masking.mask.brush");
        assert_eq!(context_key(&AppState { panel: Some("masking"), mask_selected: true, tool: Some("radial"), ..s }), "masking");
        assert_eq!(
            context_key(&AppState { panel: Some("masking"), tool: Some("brush"), ..s }),
            "masking.mask.brush",
            "the Brush armed: its page, before the first stroke too"
        );
    }

    #[test]
    fn fallback_chain() {
        assert_eq!(fallbacks("masking.mask.brush"), ["masking.mask.brush", "masking.mask", "masking", "default"]);
        assert_eq!(fallbacks("default"), ["default"]);
        assert_eq!(fallbacks(""), ["default"]);
        assert_eq!(fallbacks("a..b"), ["a..b", "a.", "a", "default"]);
        assert_eq!(label("crop"), "Crop & Rotate");
        assert_eq!(label("x.y"), "x.y");
    }
}
