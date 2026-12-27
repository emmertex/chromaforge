use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::profile::Profile;

pub const FORMAT_VERSION: u32 = 4;
pub const DEFAULT_PORT: u16 = 7981;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Tuning {
    pub speed: f64,
    pub acceleration: f64,
    pub acceleration_min: f64,
    pub acceleration_max: f64,
    pub fast_ms: u32,
    pub slow_ms: u32,
    pub invert: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { speed: 1.0, acceleration: 1.0, acceleration_min: 1.0, acceleration_max: 10.0, fast_ms: 20, slow_ms: 200, invert: false }
    }
}

fn clamp(v: f64, lo: f64, hi: f64, default: f64) -> f64 {
    if v.is_finite() { v.clamp(lo, hi.max(lo)) } else { default }
}

impl Tuning {
    pub fn sanitized(&self) -> Tuning {
        let d = Tuning::default();
        let fast = self.fast_ms.clamp(5, 250);
        let min = clamp(self.acceleration_min, 0.1, 10.0, d.acceleration_min);
        Tuning {
            speed: clamp(self.speed, 0.01, 5.0, d.speed),
            acceleration: clamp(self.acceleration, 0.1, 4.0, d.acceleration),
            acceleration_min: min,
            acceleration_max: clamp(self.acceleration_max, min, 15.0, d.acceleration_max.max(min)),
            fast_ms: fast,
            slow_ms: self.slow_ms.clamp(fast + 10, 1200),
            invert: self.invert,
        }
    }
}

pub fn tuning_presets() -> Vec<(&'static str, &'static str, Tuning)> {
    let t = |speed, acceleration, acceleration_max, fast_ms, slow_ms| Tuning {
        speed,
        acceleration,
        acceleration_min: 1.0,
        acceleration_max,
        fast_ms,
        slow_ms,
        invert: false,
    };
    vec![
        ("Wedding", "Soft, smooth and precise: gentle acceleration for delicate, controlled colour work.", t(0.7, 0.8, 4.0, 40, 280)),
        ("Real Estate", "Balanced: a standard dial feel with responsive mid-range acceleration.", t(1.0, 1.0, 10.0, 20, 180)),
        ("Fashion", "Bold and expressive: faster response with strong acceleration for dynamic edits.", t(1.3, 1.2, 14.0, 16, 150)),
        ("Landscape", "Wide range: slow base speed with a very high peak for sweeping adjustments.", t(0.6, 1.5, 15.0, 12, 200)),
    ]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MotionSettings {
    pub speed: f64,
    pub acceleration: f64,
    pub invert: bool,
    pub fine: f64,
    pub coarse: f64,
}

impl Default for MotionSettings {
    fn default() -> Self {
        MotionSettings { speed: 0.3, acceleration: 0.2, invert: false, fine: 0.25, coarse: 4.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TransportSettings {
    pub flush_ms: u32,
    pub echo_suppression: bool,
    pub echo_suppression_ms: u32,
    pub gesture_end_ms: u32,
}

impl Default for TransportSettings {
    fn default() -> Self {
        TransportSettings { flush_ms: 16, echo_suppression: true, echo_suppression_ms: 100, gesture_end_ms: 800 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OsdPosition {
    #[default]
    Bottom,
    BottomEdge,
    Top,
    TopEdge,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OsdMode {
    Off,
    Surface,
    #[default]
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsdArea {
    Develop,
    Elsewhere,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "OsdFile")]
pub struct OsdSettings {
    pub mode: OsdMode,
    pub in_develop: bool,
    pub elsewhere: bool,
    pub size: f64,
    pub opacity: f64,
    pub background: String,
    pub display_ms: u32,
    pub position: OsdPosition,
    pub show_commands: bool,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct OsdFile {
    enabled: Option<bool>,
    mode: OsdMode,
    in_develop: bool,
    elsewhere: bool,
    size: f64,
    opacity: f64,
    background: String,
    display_ms: u32,
    position: OsdPosition,
    show_commands: bool,
}

impl Default for OsdFile {
    fn default() -> Self {
        let d = OsdSettings::default();
        OsdFile {
            enabled: None,
            mode: d.mode,
            in_develop: d.in_develop,
            elsewhere: d.elsewhere,
            size: d.size,
            opacity: d.opacity,
            background: d.background,
            display_ms: d.display_ms,
            position: d.position,
            show_commands: d.show_commands,
        }
    }
}

impl From<OsdFile> for OsdSettings {
    fn from(f: OsdFile) -> Self {
        let mut s = OsdSettings {
            mode: if f.enabled == Some(false) { OsdMode::Off } else { f.mode },
            in_develop: true,
            elsewhere: true,
            size: f.size,
            opacity: f.opacity,
            background: f.background,
            display_ms: f.display_ms,
            position: f.position,
            show_commands: f.show_commands,
        };
        s.set_areas(f.in_develop, f.elsewhere);
        s
    }
}

impl Default for OsdSettings {
    fn default() -> Self {
        OsdSettings {
            mode: OsdMode::Always,
            in_develop: true,
            elsewhere: true,
            size: 1.0,
            opacity: 0.9,
            background: "#202020".into(),
            display_ms: 1800,
            position: OsdPosition::Bottom,
            show_commands: true,
        }
    }
}

impl OsdSettings {
    pub fn set_mode(&mut self, mode: OsdMode) {
        self.mode = mode;
    }

    pub fn set_areas(&mut self, in_develop: bool, elsewhere: bool) {
        let both_off = !in_develop && !elsewhere;
        self.in_develop = in_develop || both_off;
        self.elsewhere = elsewhere || both_off;
    }

    pub fn allows(&self, area: OsdArea, from_surface: bool) -> bool {
        let area_on = match area {
            OsdArea::Develop => self.in_develop,
            OsdArea::Elsewhere => self.elsewhere,
        };
        let mode_on = match self.mode {
            OsdMode::Off => false,
            OsdMode::Surface => from_surface,
            OsdMode::Always => true,
        };
        mode_on && area_on
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeviceLook {
    pub background: String,
    pub foreground: String,
    pub show_values: bool,
    pub haptics: bool,
}

impl Default for DeviceLook {
    fn default() -> Self {
        DeviceLook { background: "#000000".into(), foreground: "#FFFFFF".into(), show_values: true, haptics: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PairedClient {
    pub client: String,
    pub name: String,
    pub token_sha256: String,
    pub approved_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SurfaceSettings {
    pub version: u32,
    pub enabled: bool,
    pub off_by_user: bool,
    pub dialog_pages: bool,
    pub port: u16,
    pub profile: String,
    pub follow_context: bool,
    pub apply_to_selected: bool,
    pub motion: MotionSettings,
    pub tuning: BTreeMap<String, Tuning>,
    pub transport: TransportSettings,
    pub osd: OsdSettings,
    pub look: DeviceLook,
    pub profiles: Vec<Profile>,
    pub paired: Vec<PairedClient>,
    pub midi: crate::midi::MidiSettings,
    #[serde(skip)]
    pub merged_mask_pages: Vec<crate::defaults::MaskPagesMerged>,
}

pub fn default_tuning() -> BTreeMap<String, Tuning> {
    BTreeMap::from([("wb.temp".to_string(), Tuning { speed: 0.1, acceleration_max: 2.0, ..Tuning::default() })])
}

impl Default for SurfaceSettings {
    fn default() -> Self {
        SurfaceSettings {
            version: FORMAT_VERSION,
            enabled: false,
            off_by_user: false,
            dialog_pages: false,
            port: DEFAULT_PORT,
            profile: "Default".into(),
            follow_context: true,
            apply_to_selected: false,
            motion: MotionSettings::default(),
            tuning: default_tuning(),
            transport: TransportSettings::default(),
            osd: OsdSettings::default(),
            look: DeviceLook::default(),
            profiles: crate::defaults::profiles(),
            paired: Vec::new(),
            midi: crate::midi::MidiSettings::default(),
            merged_mask_pages: Vec::new(),
        }
    }
}

/// Bring `profiles` written in format `from` up to [`FORMAT_VERSION`]; the mask pages that were merged.
fn migrate(profiles: &mut [Profile], from: u32) -> Vec<crate::defaults::MaskPagesMerged> {
    if from < 2 {
        for p in profiles.iter_mut() {
            swap_encoders(&mut p.base);
            for pg in &mut p.pages {
                swap_encoders(&mut pg.bindings);
            }
        }
    }
    if from < 3 {
        let erase = crate::binding::Binding::command_with("tool.brush", serde_json::json!({"op": "subtract"}));
        for p in profiles.iter_mut() {
            for b in p.base.values_mut().chain(p.pages.iter_mut().flat_map(|pg| pg.bindings.values_mut())) {
                if *b == erase {
                    *b = crate::binding::Binding::command("brush.erase");
                }
            }
        }
    }
    if from < 4 { profiles.iter_mut().filter_map(crate::defaults::merge_mask_pages).collect() } else { Vec::new() }
}

/// Why a layout file (`.lcsurface`) can't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// Not a layout: what is wrong with it.
    NotALayout(String),
    /// Written in a later format than this one reads.
    Newer(u64),
}

#[derive(Serialize)]
struct Layout<'a> {
    version: u32,
    #[serde(flatten)]
    profile: &'a Profile,
}

/// One profile as a layout file, with the format it is written in.
pub fn layout_to_json(profile: &Profile) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&Layout { version: FORMAT_VERSION, profile })
}

/// The profile in a layout file, brought up to this format. A file that says no format (written before layout files
/// did) is taken as it is.
pub fn layout_from_json(text: &str) -> Result<Profile, LayoutError> {
    let bad = |why: &str| LayoutError::NotALayout(why.to_string());
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| bad(&e.to_string()))?;
    if v.get("base").is_none() && v.get("pages").is_none() {
        return Err(bad("no `base` or `pages`"));
    }
    let version = match v.get("version") {
        None => u64::from(FORMAT_VERSION),
        Some(n) => n.as_u64().ok_or_else(|| bad("`version` is not a number"))?,
    };
    if version > u64::from(FORMAT_VERSION) {
        return Err(LayoutError::Newer(version));
    }
    let mut profile: Profile = serde_json::from_value(v).map_err(|e| bad(&e.to_string()))?;
    migrate(std::slice::from_mut(&mut profile), u32::try_from(version).unwrap_or(FORMAT_VERSION));
    Ok(profile)
}

pub fn hex_color(s: &str, fallback: &str) -> String {
    let t = s.trim().trim_start_matches('#');
    if t.len() == 6 && t.chars().all(|c| c.is_ascii_hexdigit()) { format!("#{}", t.to_ascii_uppercase()) } else { fallback.to_string() }
}

pub fn rgb(s: &str) -> Option<(u8, u8, u8)> {
    let t = s.trim().trim_start_matches('#');
    // (digits only: `from_str_radix` also takes a sign)
    if t.len() != 6 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let p = |i: usize| t.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
    Some((p(0)?, p(2)?, p(4)?))
}

impl SurfaceSettings {
    pub fn from_json(text: &str) -> Result<SurfaceSettings, String> {
        if !text.trim_start().starts_with('{') {
            return Err("control-surfaces.json can't be read: it is not a settings object".into());
        }
        let unreadable = |e: serde_json::Error| format!("control-surfaces.json can't be read: {e}");
        // the format first: a newer file may not read as this one's settings at all
        let v: serde_json::Value = serde_json::from_str(text).map_err(unreadable)?;
        if let Some(version) = v.get("version").and_then(serde_json::Value::as_u64)
            && version > u64::from(FORMAT_VERSION)
        {
            return Err(format!("control-surfaces.json is from a newer version of the app (format {version}, this one reads {FORMAT_VERSION})"));
        }
        let mut s: SurfaceSettings = serde_json::from_str(text).map_err(unreadable)?;
        s.merged_mask_pages = migrate(&mut s.profiles, s.version);
        // a file from before the Actions Ring gets its slots; a later one with none has had them cleared
        if s.version < 4 && !s.profiles.iter().any(|p| p.base.keys().any(|c| c.starts_with("ring."))) {
            for p in &mut s.profiles {
                for (c, b) in crate::defaults::ring() {
                    p.base.entry(c).or_insert(b);
                }
            }
        }
        s.sanitize();
        Ok(s)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    pub fn sanitize(&mut self) {
        let d = MotionSettings::default();
        self.version = FORMAT_VERSION;
        if self.port < 1024 {
            self.port = DEFAULT_PORT;
        }
        self.motion.speed = clamp(self.motion.speed, 0.01, 5.0, d.speed);
        self.motion.acceleration = clamp(self.motion.acceleration, 0.1, 4.0, d.acceleration);
        self.motion.fine = clamp(self.motion.fine, 0.01, 1.0, d.fine);
        self.motion.coarse = clamp(self.motion.coarse, 1.0, 20.0, d.coarse);
        for t in self.tuning.values_mut() {
            *t = t.sanitized();
        }
        self.midi.sanitize();
        let tr = &mut self.transport;
        tr.flush_ms = tr.flush_ms.clamp(8, 100);
        tr.echo_suppression_ms = tr.echo_suppression_ms.min(1000);
        tr.gesture_end_ms = tr.gesture_end_ms.clamp(200, 10_000);
        let osd = &mut self.osd;
        osd.opacity = clamp(osd.opacity, 0.1, 1.0, 0.9);
        osd.display_ms = osd.display_ms.clamp(500, 10_000);
        osd.size = clamp(osd.size, 0.5, 2.0, 1.0);
        osd.background = hex_color(&osd.background, "#202020");
        self.look.background = hex_color(&self.look.background, "#000000");
        self.look.foreground = hex_color(&self.look.foreground, "#FFFFFF");
        if self.profiles.is_empty() {
            self.profiles = crate::defaults::profiles();
        }
        let mut names = crate::profile::UniqueNames::default();
        for (i, p) in self.profiles.iter_mut().enumerate() {
            if p.name.trim().is_empty() {
                p.name = format!("Profile {}", i + 1);
            }
            p.name = names.claim(&p.name);
            p.sanitize();
        }
        if !self.profiles.iter().any(|p| p.name == self.profile) {
            self.profile = self.profiles.first().map(|p| p.name.clone()).unwrap_or_default();
        }
        self.paired.retain(|c| c.token_sha256.len() == 64 && c.token_sha256.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// Call profile `old` `new`, also in the keys of every profile that switch to it.
    pub fn rename_profile(&mut self, old: &str, new: &str) {
        if let Some(p) = self.profiles.iter_mut().find(|p| p.name == old) {
            p.name = new.to_string();
        }
        if self.profile == old {
            self.profile = new.to_string();
        }
        for p in &mut self.profiles {
            for b in p.base.values_mut().chain(p.pages.iter_mut().flat_map(|p| p.bindings.values_mut())) {
                if let crate::Binding::Profile { profile } = b
                    && profile == old
                {
                    *profile = new.to_string();
                }
            }
        }
    }

    pub fn active_profile(&self) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == self.profile).or(self.profiles.first())
    }

    pub fn tuning_of(&self, target: &str) -> Tuning {
        self.tuning.get(target).map(Tuning::sanitized).unwrap_or_default()
    }
}

fn swap_encoders(map: &mut BTreeMap<String, crate::binding::Binding>) {
    for (a, b) in [("dial", "roller"), ("dial.press", "roller.press")] {
        let x = map.remove(a);
        let y = map.remove(b);
        if let Some(v) = x {
            map.insert(b.to_string(), v);
        }
        if let Some(v) = y {
            map.insert(a.to_string(), v);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_overlay_reads_older_files_and_never_has_both_areas_off() {
        use super::{OsdArea, OsdMode, OsdSettings};
        let read = |j: &str| serde_json::from_str::<OsdSettings>(j).unwrap();
        assert_eq!(read(r#"{"enabled": false}"#).mode, OsdMode::Off);
        assert_eq!(read(r#"{"enabled": true}"#).mode, OsdMode::Always);
        assert_eq!(read(r#"{"enabled": false, "mode": "always"}"#).mode, OsdMode::Off, "as the older app read it");
        assert_eq!(read(r#"{"mode": "surface"}"#).mode, OsdMode::Surface);
        let o = read("{}");
        assert!(o.in_develop && o.elsewhere);
        let o = read(r#"{"inDevelop": false, "elsewhere": false}"#);
        assert!(o.in_develop && o.elsewhere);
        let o = read(r#"{"inDevelop": false}"#);
        assert!(!o.in_develop && o.elsewhere);
        assert!(!serde_json::to_string(&o).unwrap().contains("enabled"));
        let mut o = OsdSettings::default();
        o.set_areas(false, true);
        assert!(!o.allows(OsdArea::Develop, false) && o.allows(OsdArea::Elsewhere, false));
        o.set_areas(true, false);
        assert!(o.allows(OsdArea::Develop, false) && !o.allows(OsdArea::Elsewhere, true));
        o.set_areas(false, false);
        assert!(o.in_develop && o.elsewhere, "both off is both on");
        o.set_mode(OsdMode::Surface);
        assert!(!o.allows(OsdArea::Develop, false) && o.allows(OsdArea::Develop, true), "the surface's own readout only");
        o.set_mode(OsdMode::Off);
        assert!(!o.allows(OsdArea::Develop, true) && !o.allows(OsdArea::Elsewhere, true));
    }

    #[test]
    fn older_formats_migrate() {
        {
            let mut s = SurfaceSettings::default();
            let mut wedding = crate::defaults::tests::format_3("Wedding");
            wedding.pages.iter_mut().find(|pg| pg.name == "Masking").unwrap().bindings.insert("dial".into(), crate::Binding::value("mask.temp"));
            s.profiles = vec![wedding, crate::defaults::tests::format_3("Default")];
            let mut v = serde_json::to_value(&s).unwrap();
            v["version"] = serde_json::json!(3);
            let s = SurfaceSettings::from_json(&v.to_string()).unwrap();
            assert_eq!(s.merged_mask_pages.len(), 2);
            assert_eq!(s.merged_mask_pages[0].kept, ["dial"]);
            let w = &s.profiles[0];
            assert_eq!(w.page("Masks").unwrap().bindings["dial"], crate::Binding::value("mask.temp"));
            assert!(w.page("Mask").is_none() && !w.contexts.contains_key("masking.mask"));
            let again = SurfaceSettings::from_json(&s.to_json()).unwrap();
            assert!(again.merged_mask_pages.is_empty(), "format 4: nothing to merge");
            assert_eq!(again.profiles, s.profiles);
        }
        {
            let mut v = serde_json::to_value(SurfaceSettings::default()).unwrap();
            v["version"] = serde_json::json!(2);
            v["profiles"][0]["base"]["key.2"] = serde_json::json!({"kind": "command", "command": "tool.brush", "params": {"op": "subtract"}});
            let s = SurfaceSettings::from_json(&v.to_string()).unwrap();
            assert_eq!(s.profiles[0].base["key.2"], crate::Binding::command("brush.erase"));
        }
        {
            let mut v = serde_json::to_value(SurfaceSettings::default()).unwrap();
            v["version"] = serde_json::json!(1);
            let p = v["profiles"][0]["pages"].as_array_mut().unwrap().iter_mut().find(|p| p["name"] == "Dial Page").unwrap();
            p["bindings"] =
                serde_json::json!({"dial": {"kind": "value", "target": "light.exposure"}, "roller": {"kind": "value", "target": "wb.temp"}});
            let s = SurfaceSettings::from_json(&v.to_string()).unwrap();
            let pg = s.profiles[0].page("Dial Page").unwrap();
            assert_eq!(pg.bindings["roller"], crate::Binding::value("light.exposure"), "what encoder 0 did, it still does");
            assert_eq!(pg.bindings["dial"], crate::Binding::value("wb.temp"));
            assert_eq!(s.version, FORMAT_VERSION);
            let again = SurfaceSettings::from_json(&s.to_json()).unwrap();
            assert_eq!(again.profiles[0].page("Dial Page").unwrap().bindings["roller"], crate::Binding::value("light.exposure"));
        }
    }

    use super::*;

    #[test]
    fn hostile_values_are_clamped() {
        let text = r##"{"motion": {"speed": 1e300, "acceleration": -4, "fine": 0, "coarse": 1000},
            "tuning": {"light.exposure": {"speed": "NaN", "fastMs": 1, "slowMs": 0, "accelerationMin": 50, "accelerationMax": 0}},
            "transport": {"flushMs": 0, "gestureEndMs": 4294967295},
            "osd": {"opacity": 7, "background": "zzz", "displayMs": 1, "size": 40},
            "look": {"foreground": "#12345g"},
            "profile": "missing",
            "profiles": [{"name": ""}, {"name": ""}],
            "paired": [{"client": "x", "tokenSha256": "short"}]}"##;
        assert!(SurfaceSettings::from_json(text).is_err());
        let text = text.replace("\"NaN\"", "1e9");
        let s = SurfaceSettings::from_json(&text).unwrap();
        assert_eq!((s.motion.speed, s.motion.acceleration, s.motion.fine, s.motion.coarse), (5.0, 0.1, 0.01, 20.0));
        let t = &s.tuning["light.exposure"];
        assert_eq!((t.speed, t.fast_ms, t.slow_ms, t.acceleration_min, t.acceleration_max), (5.0, 5, 15, 10.0, 10.0));
        assert_eq!((s.transport.flush_ms, s.transport.gesture_end_ms), (8, 10_000));
        assert_eq!((s.osd.opacity, s.osd.background.as_str(), s.osd.display_ms, s.osd.size), (1.0, "#202020", 500, 2.0));
        assert_eq!(s.look.foreground, "#FFFFFF");
        assert_eq!(s.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Profile 1", "Profile 2"]);
        assert_eq!(s.profile, "Profile 1");
        assert!(s.paired.is_empty());
    }

    #[test]
    fn newer_or_damaged_files_are_errors() {
        assert!(SurfaceSettings::from_json("{\"version\": 99}").unwrap_err().contains("newer"));
        assert!(SurfaceSettings::from_json("{").is_err());
        assert!(SurfaceSettings::from_json("[]").is_err());
        assert_eq!(SurfaceSettings::from_json("{}").unwrap().profiles.len(), crate::defaults::profiles().len());
    }

    #[test]
    fn colours() {
        assert_eq!(hex_color("ff7800", "#000000"), "#FF7800");
        assert_eq!(hex_color("#ff78", "#000000"), "#000000");
        assert_eq!(rgb("#FF7800"), Some((255, 120, 0)));
        assert_eq!(rgb("#ÿÿÿ"), None);
        assert_eq!(rgb(""), None);
    }

    #[test]
    fn presets_are_in_range() {
        for (_, _, t) in tuning_presets() {
            assert_eq!(t.sanitized(), t);
        }
    }

    #[test]
    fn a_colour_with_signs_is_no_colour() {
        for bad in ["+1+2+3", "#+f0000", "-1-2-3", "12345g"] {
            assert_eq!(rgb(bad), None, "{bad}");
        }
        assert_eq!(rgb("#0aFF10"), Some((10, 255, 16)));
    }

    #[test]
    fn a_newer_file_says_it_is_newer_even_when_its_shape_changed() {
        let e = SurfaceSettings::from_json(r#"{"version": 99, "port": "another kind of value"}"#).unwrap_err();
        assert!(e.contains("newer version"), "{e}");
    }

    #[test]
    fn a_cleared_actions_ring_stays_cleared() {
        let mut s = SurfaceSettings::default();
        for p in &mut s.profiles {
            p.base.retain(|c, _| !c.starts_with("ring."));
        }
        let back = SurfaceSettings::from_json(&s.to_json()).unwrap();
        assert!(back.profiles.iter().all(|p| !p.base.keys().any(|c| c.starts_with("ring."))));
        let mut edited = back.clone();
        edited.sanitize();
        assert_eq!(edited, back);
        // a file from before the ring gets it
        let mut old = s.clone();
        old.version = 3;
        let old = SurfaceSettings::from_json(&serde_json::to_string(&old).unwrap()).unwrap();
        assert!(old.profiles.iter().all(|p| p.base.contains_key("ring.1")));
    }
}
