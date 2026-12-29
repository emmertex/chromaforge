use lcc_develop::controls;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetKind {
    Develop,
    Mask,
    Ui,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TargetSpec {
    pub id: String,
    pub label: &'static str,
    pub group: &'static str,
    pub kind: TargetKind,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub step: f64,
    pub decimals: u8,
}

impl TargetSpec {
    pub fn clamp(&self, v: f64) -> f64 {
        if v.is_finite() { v.clamp(self.min, self.max) } else { self.default }
    }

    pub fn format(&self, v: f64) -> String {
        let v = if v.is_finite() { v } else { self.default };
        let s = format!("{:.*}", self.decimals as usize, v);
        let s = if s.starts_with('-') && s.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') {
            s.trim_start_matches('-').to_string()
        } else {
            s
        };
        if v > 0.0 && self.min < 0.0 && s.chars().any(|c| c.is_ascii_digit() && c != '0') { format!("+{s}") } else { s }
    }

    pub fn position(&self, v: f64) -> f64 {
        if let Some(spec) = controls::find(&self.id) {
            return spec.position(v);
        }
        let span = self.max - self.min;
        if !(span.is_finite() && span > 0.0) {
            return 0.0;
        }
        let p = (self.clamp(v) - self.min) / span;
        if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 }
    }

    pub fn value_at(&self, p: f64) -> f64 {
        let p = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
        // a develop value lands on its own steps, as a slider drag does (Temp's 50, the Tone Equalizer's 0.05)
        if let Some(spec) = controls::find(&self.id) {
            return spec.snap(spec.value_at(p));
        }
        let v = self.min + p * (self.max - self.min);
        let scale = 10f64.powi(i32::from(self.decimals.min(6)));
        self.clamp((v * scale).round() / scale)
    }
    pub fn max_delta(&self) -> f64 {
        let span = self.max - self.min;
        if span.is_finite() && span > 0.0 { span } else { 0.0 }
    }
}

struct Static {
    id: &'static str,
    label: &'static str,
    group: &'static str,
    min: f64,
    max: f64,
    default: f64,
    step: f64,
    decimals: u8,
}

const fn st(id: &'static str, label: &'static str, group: &'static str, min: f64, max: f64, default: f64, step: f64, decimals: u8) -> Static {
    Static { id, label, group, min, max, default, step, decimals }
}

const MASK: &[Static] = &[
    st("mask.temp", "Temp", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.tint", "Tint", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.exposure", "Exposure", "Mask", -4.0, 4.0, 0.0, 0.01, 2),
    st("mask.contrast", "Contrast", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.highlights", "Highlights", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.shadows", "Shadows", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.whites", "Whites", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.blacks", "Blacks", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.texture", "Texture", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.clarity", "Clarity", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.dehaze", "Dehaze", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    // degrees, as the panel and the stored mask have it (a stored 150 must not be clamped to 100 by the next turn of a knob)
    st("mask.hue", "Hue", "Mask", -lcc_develop::LOCAL_HUE_MAX, lcc_develop::LOCAL_HUE_MAX, 0.0, 1.0, 0),
    st("mask.saturation", "Saturation", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.sharpness", "Sharpness", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.noise", "Noise", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.moire", "Moiré", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.defringe", "Defringe", "Mask", -100.0, 100.0, 0.0, 1.0, 0),
    st("mask.amount", "Amount", "Mask", 0.0, 200.0, 100.0, 1.0, 0),
];

/// The interface values a control surface or `ui.setValue` can move, with the range and starting value each slider of the
/// panels has (the Masking brush's are the app's `BrushPreset::default()`: a double-click on a slider and a surface's
/// reset go to the same value, which the app's tests hold these to).
const UI: &[Static] = &[
    st("ui.brushSize", "Brush Size", "Brush", 1.0, 100.0, 15.0, 1.0, 0),
    st("ui.brushFeather", "Brush Feather", "Brush", 0.0, 100.0, 50.0, 1.0, 0),
    st("ui.brushFlow", "Brush Flow", "Brush", 1.0, 100.0, 60.0, 1.0, 0),
    st("ui.brushDensity", "Brush Density", "Brush", 0.0, 100.0, 100.0, 1.0, 0),
    st("ui.brushAutoRange", "Auto Mask Range", "Brush", -lcc_develop::AUTO_RANGE_MAX, lcc_develop::AUTO_RANGE_MAX, 0.0, 1.0, 0),
    st("ui.maskOverlayOpacity", "Mask Overlay Opacity", "Mask", 0.0, 100.0, 50.0, 1.0, 0),
    st("ui.spotsThreshold", "Spots Threshold", "Remove", 0.0, 100.0, 50.0, 1.0, 0),
    st("ui.removeSize", "Remove Size", "Remove", 1.0, 250.0, 20.0, 1.0, 0),
    st("ui.removeFeather", "Remove Feather", "Remove", 0.0, 100.0, 50.0, 1.0, 0),
    st("ui.removeOpacity", "Remove Opacity", "Remove", 0.0, 100.0, 100.0, 1.0, 0),
    st("ui.zoom", "Zoom", "View", 5.0, 1600.0, 100.0, 1.0, 0),
];

fn from_static(s: &Static, kind: TargetKind) -> TargetSpec {
    TargetSpec {
        id: s.id.to_string(),
        label: s.label,
        group: s.group,
        kind,
        min: s.min,
        max: s.max,
        default: s.default,
        step: s.step,
        decimals: s.decimals,
    }
}

pub fn target_spec(id: &str) -> Option<TargetSpec> {
    if let Some(s) = MASK.iter().find(|s| s.id == id) {
        return Some(from_static(s, TargetKind::Mask));
    }
    if let Some(s) = UI.iter().find(|s| s.id == id) {
        return Some(from_static(s, TargetKind::Ui));
    }
    let c = controls::find(id)?;
    Some(TargetSpec {
        id: id.to_string(),
        label: c.label,
        group: c.section.label(),
        kind: TargetKind::Develop,
        min: c.min,
        max: c.max,
        default: c.default,
        step: c.step,
        decimals: c.decimals,
    })
}

pub fn all_targets() -> Vec<TargetSpec> {
    let mut v: Vec<TargetSpec> = controls::CONTROLS.iter().filter_map(|c| target_spec(c.id)).collect();
    v.extend(MASK.iter().map(|s| from_static(s, TargetKind::Mask)));
    v.extend(UI.iter().map(|s| from_static(s, TargetKind::Ui)));
    v
}

pub fn mask_field(id: &str) -> Option<&str> {
    let f = id.strip_prefix("mask.")?;
    MASK.iter().any(|s| s.id == id).then_some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn develop_mask_and_ui_targets_resolve() {
        let e = target_spec("light.exposure").unwrap();
        assert_eq!((e.kind, e.min, e.max, e.step), (TargetKind::Develop, -5.0, 5.0, 0.01));
        assert_eq!(target_spec("mask.exposure").unwrap().kind, TargetKind::Mask);
        assert_eq!(target_spec("ui.brushSize").unwrap().kind, TargetKind::Ui);
        assert_eq!(target_spec("pointColor.2.hueShift").unwrap().kind, TargetKind::Develop);
        assert!(target_spec("nope").is_none());
        assert_eq!(mask_field("mask.amount"), Some("amount"));
        assert_eq!(mask_field("mask.nope"), None);
        let all = all_targets();
        let mut ids: Vec<_> = all.iter().map(|t| t.id.as_str()).collect();
        ids.sort_unstable();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "target ids are unique");
    }

    /// Review b64b #137: the Mask targets are the ranges `LocalAdjustments::clamped` keeps (the panel's sliders are held to the same
    /// by the app's tests): the Hue is in degrees as stored, so a knob turn never pulls a stored value in, and no row offers a
    /// value the mask would quietly cut.
    #[test]
    fn the_mask_targets_are_the_ranges_a_mask_keeps() {
        let kept = |field: &str, v: f64| {
            let mut j = serde_json::to_value(lcc_develop::LocalAdjustments::default()).unwrap();
            j[field] = serde_json::json!(v);
            let a: lcc_develop::LocalAdjustments = serde_json::from_value(j).unwrap();
            // (a zero is not written to the JSON, so it reads back as 0)
            serde_json::to_value(a.clamped()).unwrap()[field].as_f64().unwrap_or(0.0)
        };
        let masks: Vec<TargetSpec> = all_targets().into_iter().filter(|t| t.kind == TargetKind::Mask).collect();
        assert_eq!(masks.len(), MASK.len());
        for t in masks {
            let field = mask_field(&t.id).unwrap();
            assert_eq!(kept(field, t.min), t.min, "{}: the minimum is kept", t.id);
            assert_eq!(kept(field, t.max), t.max, "{}: the maximum is kept", t.id);
            assert_eq!(kept(field, t.min - 1.0), t.min, "{}: just below the minimum is held to it", t.id);
            assert_eq!(kept(field, t.max + 1.0), t.max, "{}: just above the maximum is held to it", t.id);
            assert!((t.min..=t.max).contains(&t.default), "{}: starts inside its range", t.id);
        }
        let hue = target_spec("mask.hue").unwrap();
        assert_eq!((hue.min, hue.max), (-lcc_develop::LOCAL_HUE_MAX, lcc_develop::LOCAL_HUE_MAX), "degrees, not the old -100..100");
        assert_eq!(hue.clamp(150.0), 150.0, "a stored 150 is not pulled in to 100");
        assert_eq!(target_spec("mask.moire").unwrap().label, "Moiré");
    }

    /// Every interface target is inside its own range at its starting value, and the ones the Masking panel's sliders also
    /// show use the panel's range (the app's `ui.setValue` test holds the brush ones to `BrushPreset::default()`).
    #[test]
    fn interface_targets_start_inside_their_range() {
        for t in all_targets().into_iter().filter(|t| t.kind == TargetKind::Ui) {
            assert!(t.min < t.max && (t.min..=t.max).contains(&t.default), "{}: {t:?}", t.id);
        }
        for id in ["ui.brushDensity", "ui.brushAutoRange", "ui.maskOverlayOpacity", "ui.spotsThreshold"] {
            assert_eq!(target_spec(id).map(|t| t.kind), Some(TargetKind::Ui), "{id}");
        }
        assert_eq!(target_spec("ui.brushSize").unwrap().default, 15.0, "the brush's standard size, not 16");
    }

    #[test]
    fn formatting_and_position_are_total() {
        let e = target_spec("light.exposure").unwrap();
        assert_eq!(e.format(0.5), "+0.50");
        assert_eq!(e.format(-0.001), "0.00");
        assert_eq!(e.format(f64::NAN), "0.00");
        assert_eq!(e.position(0.0), 0.5);
        let b = target_spec("ui.brushFlow").unwrap();
        assert_eq!(b.format(60.0), "60");
        assert_eq!(b.position(f64::INFINITY), (b.default - b.min) / (b.max - b.min));
        assert_eq!(b.max_delta(), 99.0);
    }

    #[test]
    fn a_position_lands_on_the_values_own_steps() {
        for t in all_targets().into_iter().filter(|t| t.kind == TargetKind::Develop) {
            let Some(spec) = controls::find(&t.id) else { continue };
            for i in 0..=200 {
                let v = t.value_at(f64::from(i) / 200.0);
                assert_eq!(v, spec.snap(v), "{} at {i}/200", t.id);
            }
        }
    }
}
