//! The Masking panel: create masks, list them, edit components and local adjustments.

use crate::dialog_window::HoldWidth as _;
use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use egui::{Align2, Rect, Sense, Stroke, pos2, vec2};
use lcc_catalog::PhotoId;
use lcc_develop::{ControlSpec, LocalAdjustments, MaskShape, Section, Track};
use serde_json::json;

use super::edit::apply_slider_out;
use super::look_rows;
use crate::LccApp;
use crate::command_error::CommandError;
use crate::icons::{Icon, paint};
use crate::mask_thumbs::Slot;
use crate::state::BrushPreset;
use crate::theme::Tokens;
use crate::widgets::{divider, icon_button, one_line, register, slider, text_button};

const fn spec(id: &'static str, label: &'static str, min: f64, max: f64, step: f64, decimals: u8, track: Track) -> ControlSpec {
    ControlSpec { id, label, section: Section::Light, min, max, default: 0.0, step, decimals, track, shade: lcc_develop::Shade::Plain }
}

/// A plain 0..`max`-style slider of the panel: one step, no decimals, the plain track. The one constructor of the sliders the
/// panel draws that are not mask fields ([`LOCAL`]), so no two of them spell out the same record.
const fn slider_spec(id: &'static str, label: &'static str, min: f64, max: f64, default: f64) -> ControlSpec {
    ControlSpec {
        id,
        label,
        section: Section::Light,
        min,
        max,
        default,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
        shade: lcc_develop::Shade::Plain,
    }
}

/// `s` with its track drawn from the middle.
const fn centered(s: ControlSpec) -> ControlSpec {
    ControlSpec { track: Track::Centered, ..s }
}

/// The active mask's Amount.
const AMOUNT: ControlSpec = slider_spec("amount", "Amount", 0.0, 200.0, 100.0);
/// Refine Edges of a mask (its Feather slider is the same range, [`FEATHER`]): `lcc_develop`'s range check holds
/// `Mask::refine` and `Mask::feather` to it (`the_brush_and_refine_sliders_are_the_ranges_settings_keep`).
pub(crate) const REFINE_EDGES: ControlSpec = slider_spec("refine", "Refine Edges", 0.0, 100.0, 0.0);
pub(crate) const FEATHER: ControlSpec = ControlSpec { id: "maskFeather", label: "Feather", ..REFINE_EDGES };
/// A Luminance or Depth Range's Smoothness (both falloffs at once): a hundredth of the engine's falloff, which runs 0..1 (the
/// slider's 10 is the 0.1 a range starts with and `MaskShape::keep_in_range` falls back to).
const SMOOTHNESS: ControlSpec = slider_spec("smoothness", "Smoothness", 0.0, 100.0, SMOOTHNESS_DEFAULT);
const SMOOTHNESS_DEFAULT: f64 = 10.0;

/// The Smoothness slider's number for a falloff (0..1 as the engine holds it); a number that is not finite reads as the default.
pub(crate) fn smoothness_of(feather: f64) -> f64 {
    if feather.is_finite() { (feather * 100.0).clamp(0.0, 100.0) } else { SMOOTHNESS_DEFAULT }
}

/// The falloff (0..1) a Smoothness slider number stands for: [`smoothness_of`] back.
pub(crate) fn feather_of(smoothness: f64) -> f64 {
    if smoothness.is_finite() { (smoothness / 100.0).clamp(0.0, 1.0) } else { SMOOTHNESS_DEFAULT / 100.0 }
}

/// A Radial's Feather, the softness of its edge.
const RADIAL_FEATHER: ControlSpec = slider_spec("feather", "Feather", 0.0, 100.0, 50.0);
/// A Colour Range's Refine.
const COLOR_REFINE: ControlSpec = ControlSpec { section: Section::Color, ..slider_spec("refine", "Refine", 0.0, 100.0, 50.0) };
/// A Path's Feather, Grow and Density.
const PATH_SLIDERS: [ControlSpec; 3] = [
    slider_spec("feather", "Feather", 0.0, 100.0, 0.0),
    centered(slider_spec("grow", "Grow", -100.0, 100.0, 0.0)),
    slider_spec("density", "Density", 0.0, 100.0, 100.0),
];
/// The mask overlay's Opacity (an interface value: [`crate::surface::set_ui_value`], the `ui.setValue` command).
pub(crate) const OVERLAY_OPACITY: ControlSpec = slider_spec("ui.maskOverlayOpacity", "Opacity", 0.0, 100.0, 50.0);
/// The brush's Auto Mask range (an interface value too).
pub(crate) const AUTO_RANGE: ControlSpec =
    centered(slider_spec("ui.brushAutoRange", "Auto Mask range", -lcc_develop::AUTO_RANGE_MAX, lcc_develop::AUTO_RANGE_MAX, 0.0));

/// `s` with the grey ramp of its Edit twin (drawn only in the Compact layout).
const fn shaded(s: ControlSpec, shade: lcc_develop::Shade) -> ControlSpec {
    ControlSpec { shade, ..s }
}

/// Slider `s` as Settings ▸ Expanded sliders allows: off, the mask Hue keeps Lightroom's range
/// (about ±34°, [`lcc_develop::LOCAL_HUE_STANDARD`]); on, ±180°. Only the range shown changes; a
/// stored value past it is kept as it is.
pub fn local_spec(s: &ControlSpec, expanded: bool) -> ControlSpec {
    if s.id == "hue" && !expanded { ControlSpec { min: -lcc_develop::LOCAL_HUE_STANDARD, max: lcc_develop::LOCAL_HUE_STANDARD, ..*s } } else { *s }
}

/// Local adjustment sliders (key = `LocalAdjustments` field name).
pub const LOCAL: &[ControlSpec] = &[
    spec("temp", "Temp", -100.0, 100.0, 1.0, 0, Track::Temp),
    spec("tint", "Tint", -100.0, 100.0, 1.0, 0, Track::Tint),
    shaded(spec("exposure", "Exposure", -4.0, 4.0, 0.01, 2, Track::Centered), lcc_develop::Shade::Ramp),
    shaded(spec("contrast", "Contrast", -100.0, 100.0, 1.0, 0, Track::Centered), lcc_develop::Shade::ReverseRamp),
    shaded(spec("highlights", "Highlights", -100.0, 100.0, 1.0, 0, Track::Centered), lcc_develop::Shade::Ramp),
    shaded(spec("shadows", "Shadows", -100.0, 100.0, 1.0, 0, Track::Centered), lcc_develop::Shade::Ramp),
    shaded(spec("whites", "Whites", -100.0, 100.0, 1.0, 0, Track::Centered), lcc_develop::Shade::Ramp),
    shaded(spec("blacks", "Blacks", -100.0, 100.0, 1.0, 0, Track::Centered), lcc_develop::Shade::Ramp),
    spec("texture", "Texture", -100.0, 100.0, 1.0, 0, Track::Centered),
    shaded(spec("clarity", "Clarity", -100.0, 100.0, 1.0, 0, Track::Centered), lcc_develop::Shade::ReverseRamp),
    spec("dehaze", "Dehaze", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("hue", "Hue", -lcc_develop::LOCAL_HUE_MAX, lcc_develop::LOCAL_HUE_MAX, 1.0, 0, Track::Rainbow),
    spec("saturation", "Saturation", -100.0, 100.0, 1.0, 0, Track::Gradient { from: "#7a7a7a", to: "#e04a3a" }),
    spec("sharpness", "Sharpness", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("noise", "Noise", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("moire", lcc_brand::msgid("Moiré"), -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("defringe", "Defringe", -100.0, 100.0, 1.0, 0, Track::Centered),
];

/// The mask's Color tint (Lightroom's Color swatch under Saturation, issue #1145): the hue in
/// degrees round the wheel and how strongly the masked area takes it.
pub const TINT: [ControlSpec; 2] = [
    spec("color_hue", "Hue", 0.0, 360.0, 1.0, 0, Track::Rainbow),
    spec("color_sat", "Saturation", 0.0, 100.0, 1.0, 0, Track::Gradient { from: "#7a7a7a", to: "#e04a3a" }),
];

/// The swatch colour of a tint: `hue` in degrees, `sat` 0..100 (no tint: `None`).
pub(crate) fn tint_swatch(hue: f64, sat: f64) -> Option<egui::Color32> {
    if !(sat.is_finite() && hue.is_finite()) || sat <= 0.0 {
        return None;
    }
    let h = (hue.rem_euclid(360.0) / 360.0) as f32;
    let s = (sat.clamp(0.0, 100.0) / 100.0) as f32;
    Some(egui::Color32::from(egui::ecolor::Hsva::new(h, s, 1.0, 1.0)))
}

/// The mask's slider sections (issue #642), as Lightroom Classic groups them: (fold key, title,
/// the [`LOCAL`] sliders in it). Color Grading follows Color ([`grading_section`]).
pub const GROUPS: &[(&str, &str, &[&str])] = &[
    ("light", "Light", &["exposure", "contrast", "highlights", "shadows", "whites", "blacks"]),
    ("color", "Color", &["temp", "tint", "hue", "saturation", "color_sat"]),
    ("effects", "Effects", &["texture", "clarity", "dehaze"]),
    ("detail", "Detail", &["sharpness", "noise", "moire", "defringe"]),
];

/// A colour-grading zone of a mask: the `grade_<zone>_*` fields of [`LocalAdjustments`] its Hue, Saturation and Luminance
/// sliders are, and the zone's name on its button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GradeZone {
    Shadows,
    Midtones,
    Highlights,
    Global,
}

impl GradeZone {
    /// The zones, in the order of their buttons.
    pub const ALL: [GradeZone; 4] = [GradeZone::Shadows, GradeZone::Midtones, GradeZone::Highlights, GradeZone::Global];

    /// The zone's key (the middle of its field names; its button's id).
    pub const fn key(self) -> &'static str {
        match self {
            GradeZone::Shadows => "shadows",
            GradeZone::Midtones => "midtones",
            GradeZone::Highlights => "highlights",
            GradeZone::Global => "global",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            GradeZone::Shadows => "Shadows",
            GradeZone::Midtones => "Midtones",
            GradeZone::Highlights => "Highlights",
            GradeZone::Global => lcc_brand::msgid("Global"),
        }
    }

    /// The ids of its Hue, Saturation and Luminance (the `LocalAdjustments` field names).
    pub const fn ids(self) -> [&'static str; 3] {
        match self {
            GradeZone::Shadows => ["grade_shadows_hue", "grade_shadows_sat", "grade_shadows_lum"],
            GradeZone::Midtones => ["grade_midtones_hue", "grade_midtones_sat", "grade_midtones_lum"],
            GradeZone::Highlights => ["grade_highlights_hue", "grade_highlights_sat", "grade_highlights_lum"],
            GradeZone::Global => ["grade_global_hue", "grade_global_sat", "grade_global_lum"],
        }
    }
}

/// The sliders of one colour-grading zone (ids are the `LocalAdjustments` field names).
pub fn grade_specs(zone: GradeZone) -> [ControlSpec; 3] {
    let [h, s, l] = zone.ids();
    let c = |id, label, min, max, track| ControlSpec {
        id,
        label,
        section: Section::Grading,
        min,
        max,
        default: 0.0,
        step: 1.0,
        decimals: 0,
        track,
        shade: lcc_develop::Shade::Plain,
    };
    [c(h, "Hue", 0.0, 360.0, Track::Rainbow), c(s, "Saturation", 0.0, 100.0, Track::Plain), c(l, "Luminance", -100.0, 100.0, Track::Centered)]
}

/// Does any slider of a section differ from 0?
fn group_changed(a: &LocalAdjustments, ids: &[&str]) -> bool {
    ids.iter().any(|k| local_get(a, k).abs() > 1e-9)
}

/// The new look's raised bar of a mask section over `r`, named `title` (a chevron at the left, as the sections around it):
/// the one bar the section titles and the sub-tool rows (Curve, Color Mixer, Point Color) share. Returns where the title
/// sits.
fn fold_bar(ui: &egui::Ui, r: Rect, resp: &egui::Response, title: &str, open: bool) -> Rect {
    let state = if resp.has_focus() {
        crate::look::State::Focused
    } else if resp.hovered() {
        crate::look::State::Hover
    } else {
        crate::look::State::Normal
    };
    crate::look::Draw::of(ui).header(r, title, open, state).rect
}

/// A sub-tool of a mask's section (Curve, Color Mixer, Point Color): in the new look a section bar of its own with the
/// chevron at the left, as the sections around it; otherwise the usual flyout row. Addressable as `flyout:{id}`.
fn mask_flyout(ui: &mut egui::Ui, id: &str, title: &str, icon: Icon, open: bool) -> egui::Response {
    if look_rows::Lay::of(ui).is_none() {
        return crate::widgets::flyout_row(ui, id, title, icon, open);
    }
    let title = crate::i18n::tr(title);
    let h = crate::theme::COMPACT_SECTION_H;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let resp = ui.interact(r, ui.id().with(("flyout", id)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("flyout:{id}"), r);
    fold_bar(ui, r, &resp, title, open);
    resp
}

/// A mask slider section's title row: click folds it shut and open again (`section:mask:<key>`, kept in
/// [`crate::state::UiState::folded_sections`], so open unless folded). A dot after the title marks a section whose sliders
/// are not all at 0, so a folded one still shows it does something. An icon before the title sets the colour tools apart
/// (issue #1305). In Solo Mode (`mask.solo`), or on an Alt-click, opening one section folds the others; the header's
/// context menu turns Solo Mode on and off, in either look. Says whether the section is open.
fn section_header(app: &mut LccApp, ui: &mut egui::Ui, key: &str, title: &str, icon: Option<Icon>, changed: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let id = format!("mask:{key}");
    let open = !app.ui.section_folded(&id);
    let title = crate::i18n::tr(title);
    // (Compact: the Edit panel's banded section header, LAYOUT-DENSE)
    let dense = t.dense;
    let h = if dense { crate::theme::COMPACT_SECTION_H } else { 30.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("section:{id}"), r);
    // the section's sliders share one name column (Compact)
    crate::widgets::begin_slider_group(ui, &id);
    if let Some(lay) = look_rows::Lay::of(ui) {
        // the new look's raised bar, as the Develop panel's; a dot after the title marks a section that does something
        let placed = fold_bar(ui, r, &resp, title, open);
        if changed {
            let x = placed.right() + lay.s.grid.pad;
            ui.painter().circle_filled(pos2(x, r.center().y), 2.5, lay.s.accent);
        }
    } else {
        let p = ui.painter();
        if dense {
            crate::widgets::paint_section_band(p, r, &t, resp.hovered());
        } else if resp.hovered() {
            p.rect_filled(r, 0.0, t.chrome.gamma_multiply(1.06));
        }
        let (chev_x, title_x, colour) = if dense {
            (r.left() + crate::widgets::PAD_L + 5.0, r.left() + crate::widgets::PAD_L + 16.0, t.text)
        } else {
            (r.left() + 20.0, r.left() + 32.0, t.text_label)
        };
        let chevron = Rect::from_center_size(pos2(chev_x, r.center().y), vec2(12.0, 12.0));
        paint(p, chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, if dense { t.text } else { t.icon });
        let title_x = match icon {
            Some(icon) => {
                let at = Rect::from_center_size(pos2(title_x + 7.0, r.center().y), vec2(14.0, 14.0));
                paint(p, at, icon, if dense { t.text } else { t.icon });
                title_x + 20.0
            }
            None => title_x,
        };
        let g = p.layout_no_wrap(title.to_string(), t.semibold(13.0), colour);
        let at = pos2(title_x, r.center().y - g.size().y / 2.0);
        let end = at.x + g.size().x;
        p.galley(at, g, colour);
        if changed {
            p.circle_filled(pos2(end + 8.0, r.center().y), 2.5, t.accent);
        }
    }
    if resp.clicked() {
        let solo = !open && (app.ui.mask_solo || ui.input(|i| i.modifiers.alt));
        if !solo {
            app.ui.toggle_folded(&id);
        } else {
            app.run_reported(ui.ctx(), "mask.solo", json!({"section": key}));
        }
    }
    super::edit::section_solo_menu(app, &resp, app.ui.mask_solo, "maskSectionMenu:solo", "mask.solo");
    open
}

/// The Color Grading section inside a mask (issue #642): one zone at a time (Shadows, Midtones,
/// Highlights, Global, picked by the buttons), its Hue, Saturation and Luminance.
fn grading_section(app: &mut LccApp, ui: &mut egui::Ui, a: &LocalAdjustments) {
    let ids: Vec<&str> = GradeZone::ALL.iter().flat_map(|z| z.ids()).collect();
    if !section_header(app, ui, "grading", "Color Grading", Some(Icon::GradeAll), group_changed(a, &ids)) {
        return;
    }
    let zone_id = egui::Id::new("maskGradeZone");
    let zone = ui.ctx().data(|d| d.get_temp::<usize>(zone_id)).and_then(|i| GradeZone::ALL.get(i).copied()).unwrap_or(GradeZone::Shadows);
    egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 2, bottom: 6 }).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, z) in GradeZone::ALL.into_iter().enumerate() {
                if text_button(ui, &format!("maskGradeZone:{}", z.key()), z.label(), z == zone).clicked() {
                    ui.ctx().data_mut(|d| d.insert_temp(zone_id, i));
                }
            }
        });
    });
    for s in grade_specs(zone) {
        let v = local_get(a, s.id);
        let out = slider(ui, &s, v, true, None);
        apply_slider_out(app, &s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
    }
}

/// How a mask slider id reads its value out of a [`LocalAdjustments`]: one table, so a slider is drawn from the field it is
/// written to, and a new field is one row, not a serialization of the whole record per slider per frame.
const LOCAL_GETTERS: [(&str, fn(&LocalAdjustments) -> f64); 32] = [
    ("temp", |a| a.temp),
    ("tint", |a| a.tint),
    ("exposure", |a| a.exposure),
    ("contrast", |a| a.contrast),
    ("highlights", |a| a.highlights),
    ("shadows", |a| a.shadows),
    ("whites", |a| a.whites),
    ("blacks", |a| a.blacks),
    ("texture", |a| a.texture),
    ("clarity", |a| a.clarity),
    ("dehaze", |a| a.dehaze),
    ("hue", |a| a.hue),
    ("saturation", |a| a.saturation),
    ("sharpness", |a| a.sharpness),
    ("noise", |a| a.noise),
    ("moire", |a| a.moire),
    ("defringe", |a| a.defringe),
    ("color_hue", |a| a.color_hue),
    ("color_sat", |a| a.color_sat),
    ("grade_shadows_hue", |a| a.grade_shadows_hue),
    ("grade_shadows_sat", |a| a.grade_shadows_sat),
    ("grade_shadows_lum", |a| a.grade_shadows_lum),
    ("grade_midtones_hue", |a| a.grade_midtones_hue),
    ("grade_midtones_sat", |a| a.grade_midtones_sat),
    ("grade_midtones_lum", |a| a.grade_midtones_lum),
    ("grade_highlights_hue", |a| a.grade_highlights_hue),
    ("grade_highlights_sat", |a| a.grade_highlights_sat),
    ("grade_highlights_lum", |a| a.grade_highlights_lum),
    ("grade_global_hue", |a| a.grade_global_hue),
    ("grade_global_sat", |a| a.grade_global_sat),
    ("grade_global_lum", |a| a.grade_global_lum),
    ("amount", |a| a.amount),
];

/// The value of mask slider `key` (its [`LOCAL`], [`TINT`] or [`GradeZone`] id, or `amount`). An id the table does not know
/// reads 0; `every_mask_slider_id_reads_its_field` holds every id the panel draws to a row.
pub fn local_get(a: &LocalAdjustments, key: &str) -> f64 {
    LOCAL_GETTERS.iter().find(|(k, _)| *k == key).map_or(0.0, |(_, get)| get(a))
}

/// What a click on a Create New Mask tile of a kind does (also Tools ▸ Create New Mask ▸ …): see [`start_new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// Armed: the first click (or drag) on the photo makes the mask ([`arm_new`]).
    Arm,
    /// The Describe field opens under the tiles.
    Describe,
    /// A picker opens under the tiles (People, Remembered).
    Picker,
    /// The kind's own tool command (`tool.<kind>` with `{new: true}`).
    Tool,
    /// The mask is made at once (`mask.add`).
    Add,
}

/// One kind of mask: the single place that says what the Create New Mask tiles, the Add / Subtract / Intersect menus, the
/// mask list, the on-photo tools and the tool commands call it and draw for it. A kind's words and icon, and which tool its
/// component works with on the photo, are read from here by every one of them, so a kind cannot be a Tag in one place and
/// an Object in another.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MaskKind {
    /// The `mask.add` kind id.
    pub(crate) id: &'static str,
    /// The Create New Mask tile's label.
    pub(crate) tile: &'static str,
    /// The label in the Add / Subtract / Intersect menus (a trailing "…" where a picker or field opens first).
    pub(crate) menu: &'static str,
    /// The label of a component of this kind in the mask list.
    pub(crate) row: &'static str,
    pub(crate) icon: Icon,
    /// The tool a component of this kind works with on the photo (its handles, eyedropper or clicks), if it has one.
    pub(crate) tool: Option<&'static str>,
    /// What a tile's click does.
    pub(crate) start: Start,
    /// Whether adding a component of this kind arms its tool at once.
    pub(crate) arms: bool,
    /// Whether the tiles and the combine menus offer it (Landscape is made from Tools ▸ Create New Mask only).
    pub(crate) offered: bool,
    /// Whether it can be combined by Intersect (painting only adds or erases).
    pub(crate) intersects: bool,
}

/// The tool name of a Luminance Range picker (the eyedropper on the photo), and of an armed Luminance Range tool waiting
/// for the click that makes the mask. A mask's Pick button is lit by either ([`lum_picking`]).
pub(crate) const LUM_PICK: &str = "lumRange";
pub(crate) const LUM_ARM: &str = "luminanceRange";

const fn entry(
    id: &'static str,
    tile: &'static str,
    menu: &'static str,
    row: &'static str,
    icon: Icon,
    tool: Option<&'static str>,
    start: Start,
) -> MaskKind {
    MaskKind { id, tile, menu, row, icon, tool, start, arms: false, offered: true, intersects: true }
}

const fn arming(k: MaskKind) -> MaskKind {
    MaskKind { arms: true, ..k }
}

const OBJECT: MaskKind = entry("object", "Object", "Object", "Object", Icon::Object, Some("object"), Start::Arm);
const PROMPT: MaskKind = entry("prompt", "Describe", "Describe…", "Describe", Icon::Describe, Some("prompt"), Start::Describe);
const SUBJECT: MaskKind = entry("subject", "Subject", "Subject", "Subject", Icon::Subject, None, Start::Add);
const SKY: MaskKind = entry("sky", "Sky", "Sky", "Sky", Icon::Sky, None, Start::Add);
const BACKGROUND: MaskKind = entry("background", "Background", "Background", "Background", Icon::Background, None, Start::Add);
const PEOPLE: MaskKind = entry("people", "People", "People…", "People", Icon::People, None, Start::Picker);
const CONCEPT: MaskKind = entry("concept", "Remembered", "Remembered…", "Remembered", Icon::Tag, None, Start::Picker);
const BRUSH: MaskKind = MaskKind { intersects: false, ..entry("brush", "Brush", "Brush", "Brush", Icon::Brush, Some("brush"), Start::Tool) };
const LINEAR: MaskKind = arming(entry("linear", "Linear", "Linear Gradient", "Linear Gradient", Icon::Linear, Some("linear"), Start::Tool));
const RADIAL: MaskKind = arming(entry("radial", "Radial", "Radial Gradient", "Radial Gradient", Icon::Radial, Some("radial"), Start::Tool));
// an outline placed point by point, or traced freehand (#1613)
const PATH: MaskKind = arming(entry("path", "Path", "Path", "Path", Icon::PenPath, Some("path"), Start::Arm));
const LASSO: MaskKind = arming(entry("lasso", "Lasso", "Lasso", "Lasso", Icon::Lasso, Some("lasso"), Start::Arm));
const LUMINANCE: MaskKind =
    arming(entry("luminanceRange", "Luminance", "Luminance Range", "Luminance Range", Icon::Luminance, Some(LUM_PICK), Start::Arm));
const COLOR: MaskKind = arming(entry("colorRange", "Color", "Color Range", "Color Range", Icon::Picker, Some("colorRange"), Start::Arm));
// (Depth Anything V2 Small; without it the AI Models settings offer its download, issue #1144)
const DEPTH: MaskKind = arming(entry("depthRange", "Depth", "Depth Range", "Depth Range", Icon::Depth, Some("depthRange"), Start::Arm));
const LANDSCAPE: MaskKind =
    MaskKind { offered: false, ..entry("landscape", "Landscape", "Landscape", "Landscape", Icon::Landscape, None, Start::Add) };

/// Every kind of mask, the offered ones in Create New Mask's order (OneSlips 1138a5edd): the tiles and the Add / Subtract /
/// Intersect menus offer all of them, in this order, with these icons and words.
pub(crate) static KINDS: [MaskKind; 16] =
    [OBJECT, PROMPT, SUBJECT, SKY, BACKGROUND, PEOPLE, CONCEPT, BRUSH, LINEAR, RADIAL, PATH, LASSO, LUMINANCE, COLOR, DEPTH, LANDSCAPE];

/// The kinds Create New Mask and the combine menus offer, in their order.
pub(crate) fn offered() -> impl Iterator<Item = &'static MaskKind> {
    KINDS.iter().filter(|k| k.offered)
}

/// The kind with `mask.add` id `id`.
pub(crate) fn kind_of_id(id: &str) -> Option<&'static MaskKind> {
    KINDS.iter().find(|k| k.id == id)
}

/// Whether Create New Mask and the combine menus offer a kind of this id.
pub(crate) fn kind_offered(id: &str) -> bool {
    kind_of_id(id).is_some_and(|k| k.offered)
}

/// The kind of a component's shape (a Lasso outline is a Path).
pub(crate) fn kind_of_shape(s: &MaskShape) -> &'static MaskKind {
    match s {
        MaskShape::Brush { .. } => &BRUSH,
        MaskShape::Linear { .. } => &LINEAR,
        MaskShape::Radial { .. } => &RADIAL,
        MaskShape::Path { .. } => &PATH,
        MaskShape::ColorRange { .. } => &COLOR,
        MaskShape::LuminanceRange { .. } => &LUMINANCE,
        MaskShape::DepthRange { .. } => &DEPTH,
        MaskShape::Subject => &SUBJECT,
        MaskShape::Sky => &SKY,
        MaskShape::Background => &BACKGROUND,
        MaskShape::Object { .. } => &OBJECT,
        MaskShape::Prompt { .. } => &PROMPT,
        MaskShape::People { .. } => &PEOPLE,
        MaskShape::Landscape { .. } => &LANDSCAPE,
        MaskShape::Concept { .. } => &CONCEPT,
    }
}

/// The icon of a mask kind, by its `mask.add` kind id: the one table the Create New Mask tiles and
/// the mask list share.
pub(crate) fn kind_icon(kind: &str) -> Icon {
    kind_of_id(kind).map_or(Icon::Mask, |k| k.icon)
}

/// The label and icon of a component's kind in the mask list.
pub(crate) fn kind_label(s: &MaskShape) -> (&'static str, Icon) {
    let k = kind_of_shape(s);
    (k.row, k.icon)
}

/// Whether `tool` (`app.ui.tool`) is one of the Masking panel's tools: a kind's tool, the armed Luminance Range, the
/// Point Color picker and the Color Mixer's targeted tools.
pub(crate) fn is_mask_tool(tool: &str) -> bool {
    tool == LUM_ARM || KINDS.iter().any(|k| k.tool == Some(tool)) || tool == "maskPointColor" || tool.starts_with("maskMixer:")
}

/// Whether a press on another mask's pin puts `tool` away: a gradient, outline or range tool or picker (one masking mode at
/// a time). The Brush and Object tools keep their own rules there.
pub(crate) fn pin_press_puts_away(tool: &str) -> bool {
    tool == LUM_ARM || KINDS.iter().any(|k| k.tool == Some(tool) && !matches!(k.id, "brush" | "object"))
}

/// Whether the Luminance Range eyedropper is the tool at hand (either spelling of its tool name).
pub(crate) fn lum_picking(app: &LccApp) -> bool {
    app.ui.tool == LUM_PICK || app.ui.tool == LUM_ARM
}

/// A component's row in the mask tree, named after its source as the mask is: the name the
/// photographer gave it, else what it selects ("Groom - Clothes, Hair", "Wedding dress", "Water",
/// "“white car”"), the kind's words in the photographer's language.
pub(crate) fn component_label(c: &lcc_develop::MaskComponent) -> String {
    if let Some(n) = c.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    match &c.shape {
        // a person's role and parts, a taught object's or a prompt's own words: never translated
        MaskShape::People { .. } | MaskShape::Concept { .. } | MaskShape::Prompt { .. } => lcc_develop::recipe::shape_name(&c.shape),
        shape => crate::i18n::tr(&lcc_develop::recipe::shape_name(shape)).to_string(),
    }
}

/// The sign before a component's row in the mask tree: + Add, − Subtract, ∩ Intersect; none on the
/// first component, which starts the mask. Drawn as vector icons, so they never depend on a font
/// having the glyph (no bundled face has ∩).
pub(crate) fn component_op_sign(index: usize, op: lcc_develop::MaskOp) -> Option<Icon> {
    (index > 0).then(|| component_op(op).0)
}

/// The word of the same sign, for the new look's rows (untranslated): Add, Subtract, Intersect; none on the first component.
pub(crate) fn component_op_word(index: usize, op: lcc_develop::MaskOp) -> Option<&'static str> {
    (index > 0).then(|| component_op(op).1)
}

/// How a mask combines a component: its sign and its word, the one place each operation has them.
const fn component_op(op: lcc_develop::MaskOp) -> (Icon, &'static str) {
    match op {
        lcc_develop::MaskOp::Add => (Icon::Plus, "Add"),
        lcc_develop::MaskOp::Subtract => (Icon::Minus, "Subtract"),
        lcc_develop::MaskOp::Intersect => (Icon::Intersect, "Intersect"),
    }
}

const TILE_MAX: f32 = 68.0;
const TILE_GAP: f32 = 6.0;
/// Room left and right of a tile's label.
const TILE_PAD: f32 = 3.0;

/// Columns, tile width and label size of the Create New Mask grid in `width`, `label(size)` being
/// the widest label at a font size: four tiles (up to 68 pt when room allows, at least 48 pt),
/// else three, else two — the first that fits the labels at 10.5 pt, or at 9.5 pt before a column is dropped.
/// A tile grows past 68 pt for a long (translated) label. In a panel too narrow even for that, two tiles whose
/// labels are cut short.
fn tile_layout(width: f32, label: impl Fn(f32) -> f32) -> (usize, f32, f32) {
    let room = |n: usize| ((width - (n as f32 - 1.0) * TILE_GAP) / n as f32).floor();
    for n in [4, 3, 2] {
        let w = room(n);
        if n == 4 && w < 48.0 {
            continue;
        }
        for size in [10.5, 9.5] {
            let need = (label(size) + 2.0 * TILE_PAD).ceil();
            if need <= w {
                let max_tile = TILE_MAX.max(need);
                let target = w.min(max_tile);
                return (n, target, size);
            }
        }
    }
    (2, room(2).max(24.0), 9.5)
}

/// A mask's name as its row and pin show it: a mask from before automatic names ("Mask 1") shows what it selects.
pub(crate) fn mask_title(m: &lcc_develop::Mask) -> String {
    if lcc_develop::recipe::generic_name(&m.name) && !m.components.is_empty() { lcc_develop::recipe::content_name(m) } else { m.name.clone() }
}

/// Whether the Create New Mask tile of `kind` is the one at work (its tool armed, or its picker open).
pub(crate) fn kind_active(app: &LccApp, kind: &str) -> bool {
    app.ui.tool == kind
        || (kind == LUM_ARM && lum_picking(app))
        || (matches!(kind, "concept") && app.ui.concept_pick)
        || (matches!(kind, "people") && app.ui.people_pick.is_some())
        || app.ui.mask_new.as_ref().is_some_and(|(_, k)| k == kind)
}

/// A click on the tile of `kind`: a second click on the one at work puts it away; otherwise it starts a mask.
pub(crate) fn click_kind(app: &mut LccApp, ctx: &egui::Context, kind: &str, active: bool) {
    if active {
        disarm(app);
        app.ui.people_pick = None;
        app.ui.concept_pick = false;
        app.mask_pick_op = None;
    } else {
        start_new(app, ctx, kind);
    }
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let popup_open_at_start = egui::Popup::is_any_open(ui.ctx());
    let t = Tokens::get(ui.ctx());
    let d = app.session.develop_of(id).unwrap_or_default();
    let lay = look_rows::Lay::of(ui);
    let after_tiles = |app: &mut LccApp, ui: &mut egui::Ui| {
        ui.vertical_centered(|ui| super::mask_effects::style_brush_row(app, ui));
        super::mask_pickers::people_picker(app, ui, id);
        super::mask_pickers::concept_picker(app, ui);
        describe_field(app, ui, true);
        let seg = &app.session.segmenter;
        let status = if seg.analyzing() {
            Some("Analyzing the photo for AI masks…")
        } else if seg.busy() {
            Some("Selecting…")
        } else if seg.detail_busy() || app.ui.detail_due.is_some() {
            Some("Refining the mask's detail…")
        } else {
            None
        };
        // one line kept for the status whether or not there is one: the AI masks' background work must not move the
        // controls under it (one line, cut short when narrow, so it never grows either)
        // (the new look closes the strip up while there is nothing to say)
        let strip = lay.is_none() || status.is_some();
        if strip {
            ui.add_space(4.0);
        }
        let line = if strip { ui.text_style_height(&egui::TextStyle::Body) } else { 0.0 };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), line), egui::Sense::hover());
        if let Some(status) = status {
            let label = egui::Label::new(egui::RichText::new(crate::i18n::tr(status)).color(t.text_dim)).truncate();
            ui.put(rect, |ui: &mut egui::Ui| {
                ui.horizontal(|ui| {
                    crate::progress::spinner(ui, 14.0);
                    ui.add(label)
                })
                .response
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        // the model download, while its dialog is closed
        let download = seg.download_status();
        if download.running && app.ui.dialog.is_none() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // the bar takes what the Details button leaves
                let details = ui.spacing().interact_size.x + 30.0;
                sam_download_bar(ui, download.done, download.total, (ui.available_width() - details).max(96.0));
                if text_button(ui, "maskSamDetails", crate::i18n::tr("Details"), false).clicked() {
                    app.offer_sam_download(None);
                }
            });
        }
        // the AI mask models: downloads, and which one computes Object masks
        if lcc_engine::segment::Segmenter::AVAILABLE && !download.running {
            ui.add_space(2.0);
            if text_button(ui, "maskAiModels", crate::i18n::tr("AI Models…"), false).clicked() {
                app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "ai".into() });
            }
        }
        // the active mask's Amount, right under the tiles (as Camera Raw / Lightroom Classic place it)
        if lay.is_none()
            && let Some((index, m)) = d.masks.iter().enumerate().find(|(_, m)| app.session.active_mask == Some(m.id))
        {
            ui.add_space(6.0);
            amount_slider(app, ui, index, m);
        }
    };
    if let Some(lay) = lay {
        look_rows::card(ui, Some((crate::i18n::tr("Create New Mask"), lay.cols.margin)), |ui| {
            super::mask_look::kinds(app, ui, lay);
            egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 0 }).show(ui, |ui| after_tiles(app, ui));
        });
        look_rows::between(ui);
    } else {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 10 }).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Create New Mask")).font(t.semibold(13.0)).color(t.text_label));
            });
            ui.add_space(6.0);
            let tiles: Vec<&MaskKind> = offered().collect();
            // four 52 pt tiles a row when they and their labels fit, else fewer (wider for a long label)
            let widest = |size: f32| {
                let font = t.font(size);
                tiles
                    .iter()
                    .map(|k| ui.painter().layout_no_wrap(crate::i18n::tr(k.tile).to_string(), font.clone(), t.text_dim).size().x)
                    .fold(0.0, f32::max)
            };
            let (cols, tile, size) = tile_layout(ui.available_width(), widest);
            let compact = crate::theme::compact(ui.ctx());
            let grid_w = cols as f32 * tile + (cols as f32 - 1.0) * TILE_GAP;
            let pad = ((ui.available_width() + 4.0 - grid_w) / 2.0).clamp(0.0, (ui.available_width() - grid_w).max(0.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(pad);
                egui::Grid::new("mask-tiles").spacing(vec2(TILE_GAP, TILE_GAP)).show(ui, |ui| {
                    for (i, MaskKind { id: kind, tile: label, .. }) in tiles.iter().copied().enumerate() {
                        // Compact: shorter tiles with a smaller icon
                        let (tile_h, icon, icon_up, label_up) = if compact { (36.0, 14.0, 5.0, 7.0) } else { (52.0, 20.0, 7.0, 9.0) };
                        let (r, resp) = ui.allocate_exact_size(vec2(tile, tile_h), Sense::click());
                        crate::widgets::announce(&resp, crate::i18n::tr(label));
                        register(ui.ctx(), format!("maskNew:{kind}"), r);
                        let active = kind_active(app, kind);
                        ui.painter().rect_filled(
                            r,
                            4.0,
                            if active {
                                t.tool_active
                            } else if resp.hovered() {
                                t.hover
                            } else {
                                t.inset
                            },
                        );
                        paint(
                            ui.painter(),
                            Rect::from_center_size(r.center() - vec2(0.0, icon_up), vec2(icon, icon)),
                            kind_icon(kind),
                            if active { t.text } else { t.text_label },
                        );
                        // (cut short only in a panel too narrow for the label: the full name on hover)
                        let label = crate::i18n::tr(label);
                        let g = one_line(ui.painter(), label, t.font(size), if active { t.text } else { t.text_dim }, tile - 2.0 * TILE_PAD);
                        let elided = g.elided;
                        let at = pos2(r.center().x, r.bottom() - label_up) - g.size() / 2.0;
                        register(ui.ctx(), format!("maskNewLabel:{kind}"), Rect::from_min_size(at, g.size()));
                        ui.painter().galley(at, g, if active { t.text } else { t.text_dim });
                        let resp = if elided { resp.on_hover_text(label) } else { resp };
                        if resp.clicked() {
                            click_kind(app, ui.ctx(), kind, active);
                        }
                        if i % cols == cols - 1 {
                            ui.end_row();
                        }
                    }
                });
            });
            after_tiles(app, ui);
        });
        divider(ui);
    }
    let detached = app.ui.settings.masks_detached;
    let hovered_row = if let Some(lay) = lay {
        let g = lay.s.grid;
        let active = d.masks.iter().find(|m| app.session.active_mask == Some(m.id));
        let mut hovered = None;
        look_rows::card(ui, Some((crate::i18n::tr("Masks"), lay.cols.margin + g.tick + g.step)), |ui| {
            hovered = mask_rows(app, ui, id, &d, popup_open_at_start, false);
            super::mask_look::action_row(app, ui, lay, active);
        });
        look_rows::between(ui);
        if let Some(m) = active {
            super::mask_look::refine_card(app, ui, m);
        }
        hovered
    } else if detached && !d.masks.is_empty() {
        let rows = mask_list_window(app, ui.ctx(), id, &d, popup_open_at_start);
        selected_mask_settings(app, ui, id, &d);
        rows
    } else {
        egui::Frame::NONE
            .inner_margin(egui::Margin { left: 16, right: 16, top: 8, bottom: 8 })
            .show(ui, |ui| mask_rows(app, ui, id, &d, popup_open_at_start, false))
            .inner
    };
    app.ui.mask_hover = hovered_row;
    // (the new look has no lines between its cards)
    let Some(mid) = app.session.active_mask else {
        if !d.masks.is_empty() {
            if let Some(lay) = lay {
                super::mask_look::overlay_card(app, ui, lay, None);
            } else {
                divider(ui);
                egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 4 }).show(ui, |ui| {
                    show_overlay_row(app, ui);
                });
            }
        }
        // the brush or object tool armed for a new mask: its settings before the first stroke
        armed_tool_block(app, ui, lay.is_none());
        // (a brush with settings of its own does not take these)
        if own_mask(app).is_none() {
            next_mask_settings(app, ui, !d.masks.is_empty());
        }
        return;
    };
    let Some(m) = d.masks.iter().find(|m| m.id == mid).cloned() else { return };
    if let Some(lay) = lay {
        let index = d.masks.iter().position(|x| x.id == mid).unwrap_or(0);
        super::mask_look::overlay_card(app, ui, lay, Some((index, &m)));
    } else {
        divider(ui);
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 4 }).show(ui, |ui| {
            show_overlay_row(app, ui);
        });
    }
    armed_tool_block(app, ui, lay.is_none());
    if lay.is_none() {
        divider(ui);
        super::mask_effects::effect_row(app, ui, &m, true);
    }
    // Recolor: the target colour, Color to Replace, Amount and Range (crate mask_recolor)
    for (key, title, ids) in GROUPS {
        if *key == "effects" {
            // Color Grading is a section of its own, right under Color (as Camera Raw lays it out)
            grading_section(app, ui, &m.adjust);
        }
        if !section_header(app, ui, key, title, None, group_changed(&m.adjust, ids)) {
            continue;
        }
        let sliders = |app: &mut LccApp, ui: &mut egui::Ui| {
            for s in LOCAL.iter().filter(|s| ids.contains(&s.id)).map(|s| local_spec(s, app.ui.settings.expanded_sliders)).collect::<Vec<_>>() {
                let s = &s;
                let v = local_get(&m.adjust, s.id);
                let out = slider(ui, s, v, true, None);
                apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
            }
        };
        if lay.is_some() {
            look_rows::card(ui, None, |ui| sliders(app, ui));
            look_rows::between(ui);
        } else {
            sliders(app, ui);
        }
        if *key == "light" {
            // the mask's own point curves, after the tone sliders (the Tone Curve's editor)
            let open = app.ui.flyout_open("maskCurve");
            if mask_flyout(ui, "maskCurve", "Curve", Icon::Curve, open).clicked() {
                app.ui.toggle_flyout("maskCurve");
            }
            if open {
                crate::widgets::slider_group(ui, "maskCurve", |ui| {
                    super::edit::curve_editor(app, ui, id, &d, super::edit::CurveTarget::Mask(m.id));
                });
            }
        }
        if *key == "color" {
            // the tint swatch under Saturation; its row opens the hue and strength sliders
            let open = app.ui.flyout_open("maskTint");
            let row = mask_flyout(ui, "maskTint", "Color", Icon::Bucket, open);
            let sw = Rect::from_center_size(pos2(row.rect.right() - 36.0, row.rect.center().y), vec2(16.0, 16.0));
            register(ui.ctx(), "maskTint:swatch", sw);
            let t = Tokens::get(ui.ctx());
            match tint_swatch(m.adjust.color_hue, m.adjust.color_sat) {
                Some(c) => {
                    ui.painter().rect_filled(sw, 2.0, c);
                }
                // no tint: an empty box crossed through, as Lightroom shows it
                None => {
                    ui.painter().line_segment([sw.left_bottom(), sw.right_top()], Stroke::new(1.0, t.text_dim));
                }
            }
            ui.painter().rect_stroke(sw, 2.0, Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
            if row.clicked() {
                app.ui.toggle_flyout("maskTint");
            }
            if open {
                crate::widgets::slider_group(ui, "maskTint", |ui| {
                    for s in &TINT {
                        let v = local_get(&m.adjust, s.id);
                        let out = slider(ui, s, v, true, None);
                        apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
                    }
                });
            }
            // the mask's own Color Mixer and Point Color (a colour photo's tools, as globally)
            if !crate::is_bw(&d) {
                let open = app.ui.flyout_open("maskMixer");
                if mask_flyout(ui, "maskMixer", "Color Mixer", Icon::Palette, open).clicked() {
                    app.ui.toggle_flyout("maskMixer");
                }
                if open {
                    mask_mixer(app, ui, &m);
                }
                let open = app.ui.flyout_open("maskPointColor");
                if mask_flyout(ui, "maskPointColor", "Point Color", Icon::Picker, open).clicked() {
                    app.ui.toggle_flyout("maskPointColor");
                }
                if open {
                    mask_point_color(app, ui, &m);
                }
            }
        }
    }
    // (Lens Blur is a block of its own, under the sections: a fold and an eye of its own)
    divider(ui);
    super::lens_blur::mask_block(app, ui, &m);
    // Recolor after the mask's slider sections: its rows read the colour the sliders produced
    // (a flyout row here above the sections shifts their layout, which the drag gestures of the
    // controls on the photo don't follow)
    super::mask_recolor::section(app, ui, &m);
    if app.ui.roles_window {
        roles_window(app, ui.ctx());
    }
    ui.add_space(30.0);
}

/// The settings of the tool armed on the photo (the Brush's, the Object tool's), under a rule in Classic.
fn armed_tool_block(app: &mut LccApp, ui: &mut egui::Ui, rule: bool) {
    if app.ui.tool == "brush" {
        if rule {
            divider(ui);
        }
        brush_settings(app, ui);
    }
    if app.ui.tool == "object" {
        if rule {
            divider(ui);
        }
        object_settings(app, ui);
    }
}

/// A finished inline rename of mask `m` to `typed`: says whether the field is done. An empty name gives the mask back its
/// automatic one (what it selects), a name that did not change sends nothing, and one the engine refuses is told of and
/// leaves the field open.
pub(crate) fn commit_mask_rename(app: &mut LccApp, ctx: &egui::Context, m: &lcc_develop::Mask, typed: &str) -> bool {
    let name = typed.trim();
    if name == m.name || (name.is_empty() && m.components.is_empty()) {
        return true;
    }
    app.run_reported(ctx, "mask.rename", json!({"id": m.id, "name": name})).is_some()
}

/// What the rename field of a part starts with: the name it has, or nothing when it has none (its label is the field's hint). Seeding
/// it with the label would make Return, pressed with nothing typed, give the part that label as a name, which then no longer follows
/// what the part is.
pub(crate) fn rename_seed(c: &lcc_develop::MaskComponent) -> String {
    c.name.as_deref().map(str::trim).unwrap_or_default().to_string()
}

/// A finished inline rename of component `i` of `mask` to `typed`: says whether the field is done (as [`commit_mask_rename`]).
pub(crate) fn commit_component_rename(
    app: &mut LccApp,
    ctx: &egui::Context,
    mask: u32,
    i: usize,
    c: &lcc_develop::MaskComponent,
    typed: &str,
) -> bool {
    let name = typed.trim();
    if name == rename_seed(c) {
        return true;
    }
    app.run_reported(ctx, "mask.component", json!({"id": mask, "component": i, "action": "rename", "name": name})).is_some()
}

/// The masks and their components, as rows (the list in the panel, or in its own window when detached: then
/// the selected mask's settings — its description, a component's range and Feather, Refine Edges — stay in the
/// panel, [`selected_mask_settings`]). Returns the mask whose component row the pointer is over.
fn mask_rows(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    id: PhotoId,
    d: &lcc_develop::DevelopSettings,
    popup_open_at_start: bool,
    detached: bool,
) -> Option<u32> {
    let t = Tokens::get(ui.ctx());
    let lay = look_rows::Lay::of(ui);
    let mut hovered_row = None;
    if d.masks.is_empty() {
        match lay {
            // the new look: inside the card, on the label column; wraps when the panel is narrow
            Some(lay) => {
                let note = egui::RichText::new(crate::i18n::tr("Choose a mask type above to start.")).color(t.text_dim);
                ui.horizontal(|ui| {
                    ui.add_space(lay.cols.margin);
                    ui.add(egui::Label::new(note).wrap());
                });
            }
            None => {
                ui.label(egui::RichText::new(crate::i18n::tr("No masks yet. Choose a mask type above.")).color(t.text_dim));
            }
        }
    }
    let count = d.masks.len();
    for (index, m) in d.masks.iter().enumerate() {
        let sel = app.session.active_mask == Some(m.id);
        if let Some((rid, name)) = app.ui.renaming_mask.as_mut().filter(|(rid, _)| *rid == m.id) {
            // inline rename: Enter (or leaving the field) commits, Escape cancels
            let rid = *rid;
            let widget = format!("maskRename:{rid}");
            let begin = !crate::text_field::was_editing(ui.ctx(), &widget);
            let field =
                crate::text_field::TextField::singleline(&widget, name).hint(mask_title(m)).width(ui.available_width()).begin_edit(begin).show(ui);
            if field.cancelled() {
                app.ui.renaming_mask = None;
            } else if field.committed() {
                let name = name.clone();
                // (a rename the engine refuses keeps the field open, with what was typed, beside the message)
                if commit_mask_rename(app, ui.ctx(), m, &name) {
                    app.ui.renaming_mask = None;
                }
            }
            continue;
        }
        // only the selected mask's branch opens by itself; the chevron folds it, or opens another's
        let collapsed = !app.ui.mask_branch_open(m.id, sel);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), lay.map_or(40.0, |l| l.s.grid.list_row)), Sense::click());
        crate::widgets::announce_selected(&resp, m.name.clone(), Some(m.id) == app.session.active_mask);
        register(ui.ctx(), format!("mask:{}", m.id), r);
        let (chev_resp, badge_clicked, eye_clicked, bin_clicked, minus_clicked, plus_clicked) = if let Some(lay) = lay {
            dense_mask_row(app, ui, lay, id, d, m, r, &resp, sel, collapsed)
        } else {
            // the mask's own row (name, eye, menu) is where its effect is judged, so the pointer on
            // it shows no overlay; a component row under it shows the whole mask's
            if sel || resp.hovered() {
                ui.painter().rect_filled(r, 4.0, if sel { t.tool_active } else { t.hover.gamma_multiply(0.7) });
            }

            // Collapse / expand chevron on the left
            let chev_r = Rect::from_center_size(pos2(r.left() + 10.0, r.center().y), vec2(14.0, 14.0));
            register(ui.ctx(), format!("maskCollapse:{}", m.id), chev_r);
            register(ui.ctx(), format!("button:maskCollapse:{}", m.id), chev_r);
            let chev_resp = ui.interact(chev_r, egui::Id::new(("maskCollapse", m.id)), Sense::click());
            paint(
                ui.painter(),
                chev_r.shrink(2.0),
                if collapsed { Icon::ChevronRight } else { Icon::ChevronDown },
                if chev_resp.hovered() { t.text } else { t.text_dim },
            );
            if chev_resp.clicked() {
                app.ui.toggle_mask_branch(m.id, sel);
            }

            // the mask's thumbnail (white on black over the photo); its kind's icon until it is ready
            let thumb_r = Rect::from_min_size(pos2(r.left() + 21.0, r.center().y - 16.0), vec2(32.0, 32.0));
            match crate::mask_thumbs::thumb(app, ui.ctx(), id, d, m, Slot::Mask(m.id)) {
                Some(tex) => {
                    crate::mask_thumbs::paint(ui.painter(), thumb_r, Some(&tex), if sel { t.text } else { t.text_dim.gamma_multiply(0.5) });
                    register(ui.ctx(), format!("maskThumb:{}", m.id), thumb_r);
                }
                None => {
                    let icon = m.components.first().map(|c| kind_label(&c.shape).1).unwrap_or(Icon::Mask);
                    paint(ui.painter(), Rect::from_center_size(thumb_r.center(), vec2(20.0, 20.0)), icon, t.text_label);
                }
            }
            // a stale AI mask (copied, synced, a preset's): an amber badge on its icon; click to update
            let badge_clicked =
                stale_ai_badge(app, ui, m, Rect::from_center_size(pos2(thumb_r.right() - 4.0, thumb_r.top() + 4.0), vec2(10.0, 10.0)), 4.5, true);
            // a long name is cut short (with …) before the right buttons, the full name on hover
            let color = if m.visible { t.text } else { t.text_disabled };
            let right_room = if sel || ui.rect_contains_pointer(r) { 92.0 } else { 28.0 };
            // a mask from before automatic names ("Mask 1") shows what it selects
            let shown = if lcc_develop::recipe::generic_name(&m.name) && !m.components.is_empty() {
                lcc_develop::recipe::content_name(m)
            } else {
                m.name.clone()
            };
            let text_x = thumb_r.right() + 6.0;
            let g = one_line(ui.painter(), &shown, t.font(13.0), color, (r.right() - text_x - right_room).max(10.0));
            let elided = g.elided;
            let at = pos2(text_x, r.center().y - g.size().y / 2.0);
            register(ui.ctx(), format!("maskName:{}", m.id), Rect::from_min_size(at, g.size()));
            ui.painter().galley(at, g, color);
            if elided {
                let _ = resp.clone().on_hover_text(&shown);
            }

            let right = r.right();
            let cy = r.center().y;

            // the eye, always on the row: the mask's effect on / off, a quick before / after of
            // that mask; O is the overlay's
            let mut eye_clicked = false;
            {
                let er = Rect::from_center_size(pos2(right - 14.0, cy), vec2(22.0, 22.0));
                register(ui.ctx(), format!("maskVisible:{}", m.id), er);
                let eye = ui.interact(er, egui::Id::new(("maskVisible", m.id)), Sense::click());
                crate::widgets::announce_selected(&eye, crate::i18n::tr("Show mask"), m.visible);
                paint(
                    ui.painter(),
                    er.shrink(3.0),
                    if m.visible { Icon::Eye } else { Icon::EyeOff },
                    if eye.hovered() { t.text } else { t.text_dim },
                );
                let eye = eye.on_hover_text(crate::i18n::tr("The mask's effect on / off"));
                if eye.clicked() {
                    eye_clicked = true;
                    app.run_reported(ui.ctx(), "mask.visible", json!({"id": m.id}));
                }
            }

            // delete only on hover over the parent mask (issue #642, #694)
            let mut bin_clicked = false;
            if ui.rect_contains_pointer(r) {
                let br = Rect::from_center_size(pos2(right - 36.0, cy), vec2(22.0, 22.0));
                register(ui.ctx(), format!("maskDeleteRow:{}", m.id), br);
                register(ui.ctx(), "button:maskDelete", br);
                register(ui.ctx(), format!("button:maskDeleteRow:{}", m.id), br);
                let bin = ui.interact(br, egui::Id::new(("maskDeleteRow", m.id)), Sense::click());
                crate::widgets::announce(&bin, crate::i18n::tr("Delete Mask"));
                paint(ui.painter(), br.shrink(3.0), Icon::Trash, if bin.hovered() { t.text } else { t.text_dim });
                let bin = bin.on_hover_text(crate::i18n::tr("Delete Mask"));
                if bin.clicked() {
                    bin_clicked = true;
                    app.run_reported(ui.ctx(), "mask.delete", json!({"id": m.id}));
                }
            }

            // minus button inline with parent mask (issue #694)
            let mut minus_clicked = false;
            if sel || ui.rect_contains_pointer(r) {
                let mr = Rect::from_center_size(pos2(right - 58.0, cy), vec2(20.0, 20.0));
                register(ui.ctx(), format!("maskMinus:{}", m.id), mr);
                register(ui.ctx(), format!("button:maskMinus:{}", m.id), mr);
                register(ui.ctx(), format!("button:maskMinus{}", m.id), mr);
                let minus = ui.interact(mr, egui::Id::new(("maskMinus", m.id)), Sense::click());
                crate::widgets::announce(&minus, crate::i18n::tr("Subtract from this mask"));
                paint(ui.painter(), mr.shrink(3.0), Icon::Minus, if minus.hovered() { t.text } else { t.text_dim });
                let minus = minus.on_hover_text(crate::i18n::tr("Subtract from this mask"));
                if minus.clicked() {
                    minus_clicked = true;
                    if !sel {
                        app.run_reported(ui.ctx(), "mask.select", json!({"id": m.id}));
                    }
                    app.ui.collapsed_masks.remove(&m.id);
                }
                egui::Popup::menu(&minus).show(|ui| component_menu(app, ui, "subtract"));
            }

            // plus button inline with parent mask (issue #694)
            let mut plus_clicked = false;
            if sel || ui.rect_contains_pointer(r) {
                let pr = Rect::from_center_size(pos2(right - 78.0, cy), vec2(20.0, 20.0));
                register(ui.ctx(), format!("maskPlus:{}", m.id), pr);
                register(ui.ctx(), format!("button:maskPlus:{}", m.id), pr);
                register(ui.ctx(), format!("button:maskPlus{}", m.id), pr);
                let plus = ui.interact(pr, egui::Id::new(("maskPlus", m.id)), Sense::click());
                crate::widgets::announce(&plus, crate::i18n::tr("Add to this mask"));
                paint(ui.painter(), pr.shrink(3.0), Icon::Plus, if plus.hovered() { t.text } else { t.text_dim });
                let plus = plus.on_hover_text(crate::i18n::tr("Add to this mask"));
                if plus.clicked() {
                    plus_clicked = true;
                    if !sel {
                        app.run_reported(ui.ctx(), "mask.select", json!({"id": m.id}));
                    }
                    app.ui.collapsed_masks.remove(&m.id);
                }
                egui::Popup::menu(&plus).show(|ui| component_menu(app, ui, "add"));
            }
            (chev_resp, badge_clicked, eye_clicked, bin_clicked, minus_clicked, plus_clicked)
        };

        if resp.clicked()
            && !eye_clicked
            && !bin_clicked
            && !minus_clicked
            && !plus_clicked
            && !badge_clicked
            && !chev_resp.clicked()
            && !popup_open_at_start
        {
            // the mask row: any new-mask tool is put away and the mask's top component is the
            // one edited: a Brush arms the brush on it (paint adds strokes, ⌥ erases), a
            // gradient shows its handles
            disarm(app);
            let top =
                if m.components.is_empty() { None } else { app.run_reported(ui.ctx(), "mask.editComponent", json!({"id": m.id, "component": 0})) };
            if top.is_none() {
                app.run_reported(ui.ctx(), "mask.select", json!({"id": m.id}));
                if app.ui.active_mask_component.is_none() {
                    app.ui.active_mask_component = Some(0);
                }
            }
        }
        if resp.double_clicked() {
            app.ui.renaming_mask = Some((m.id, m.name.clone()));
        }
        crate::widgets::context_menu(&resp, |ui| mask_menu(app, ui, m.id, &m.name, m.visible, index, count));

        if sel && !detached {
            if lay.is_some() {
                egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 0 }).show(ui, |ui| describe_field(app, ui, false));
            } else {
                describe_field(app, ui, false);
            }
        }

        // Sub masks (components) directly under the parent mask (issue #694)
        if !collapsed {
            let cur_d = app.session.develop_of(id).unwrap_or_default();
            if let Some(cur_m) = cur_d.masks.iter().find(|x| x.id == m.id) {
                if sel {
                    if app.ui.active_mask_component.is_none() && !cur_m.components.is_empty() {
                        app.ui.active_mask_component = Some(0);
                    } else if let Some(ci) = app.ui.active_mask_component
                        && ci >= cur_m.components.len()
                    {
                        app.ui.active_mask_component = cur_m.components.len().checked_sub(1);
                    }
                }
                for (i, c) in cur_m.components.iter().enumerate() {
                    let (_, icon) = kind_label(&c.shape);
                    let label = component_label(c);
                    let comp_sel = sel && app.ui.active_mask_component == Some(i);
                    if let Some((_, _, name)) = app.ui.renaming_component.as_mut().filter(|(mid, k, _)| *mid == m.id && *k == i) {
                        // (the field is empty while the part has no name of its own: its label is the hint, and leaving it empty keeps it so)
                        let widget = format!("componentRename:{i}");
                        let begin = !crate::text_field::was_editing(ui.ctx(), &widget);
                        let field = crate::text_field::TextField::singleline(&widget, name)
                            .hint(&label)
                            .width((ui.available_width() - 30.0).max(10.0))
                            .begin_edit(begin)
                            .show(ui);
                        if field.cancelled() {
                            app.ui.renaming_component = None;
                        } else if field.committed() {
                            let name = name.clone();
                            if commit_component_rename(app, ui.ctx(), m.id, i, c, &name) {
                                app.ui.renaming_component = None;
                            }
                        }
                        continue;
                    }
                    let (resp, comp_bin, comp_inv, more) = if let Some(lay) = lay {
                        dense_component_row(app, ui, lay, id, &cur_d, cur_m, i, c, &label, comp_sel, &mut hovered_row)
                    } else {
                        ui.add_space(2.0);
                        let full_w = ui.available_width();
                        let indent = 20.0;
                        let (full_r, _) = ui.allocate_exact_size(vec2(full_w, 36.0), Sense::hover());
                        let r = Rect::from_min_size(pos2(full_r.min.x + indent, full_r.min.y), vec2(full_w - indent, 36.0));
                        let resp = ui.interact(r, egui::Id::new(("compRow", m.id, i)), Sense::click());
                        crate::widgets::announce_selected(&resp, label.clone(), comp_sel);
                        register(ui.ctx(), format!("component:{i}"), r);
                        if ui.rect_contains_pointer(r) {
                            hovered_row = Some(m.id);
                        }
                        if comp_sel || resp.hovered() {
                            ui.painter().rect_filled(r, 4.0, if comp_sel { t.tool_active } else { t.hover.gamma_multiply(0.7) });
                        }

                        // a branch of the tree: a line from the mask down to this row, then across to it
                        let x0 = full_r.left() + 10.0;
                        let branch = Stroke::new(1.0, t.button_border);
                        ui.painter().line_segment([pos2(x0, full_r.top() - 2.0), pos2(x0, r.center().y)], branch);
                        ui.painter().line_segment([pos2(x0, r.center().y), pos2(r.left(), r.center().y)], branch);
                        // how the component combines, in a column of its own (the first one starts the mask)
                        let opr = Rect::from_center_size(pos2(r.left() + 11.0, r.center().y), vec2(14.0, 14.0));
                        if let Some(op) = component_op_sign(i, c.op) {
                            register(ui.ctx(), format!("componentOp:{i}"), opr);
                            paint(ui.painter(), opr.shrink(1.0), op, t.text_label);
                        }
                        let icon_r = Rect::from_min_size(pos2(opr.right() + 4.0, r.center().y - 14.0), vec2(28.0, 28.0));
                        register(ui.ctx(), format!("componentIcon:{i}"), icon_r);
                        // the component's own thumbnail (made into a mask of its own)
                        let alone = component_alone(c, cur_m.on_photo);
                        match crate::mask_thumbs::thumb(app, ui.ctx(), id, &cur_d, &alone, Slot::Component(cur_m.id, i)) {
                            Some(tex) => {
                                crate::mask_thumbs::paint(
                                    ui.painter(),
                                    icon_r,
                                    Some(&tex),
                                    if comp_sel { t.text } else { t.text_dim.gamma_multiply(0.5) },
                                );
                                register(ui.ctx(), format!("componentThumb:{i}"), icon_r);
                            }
                            None => paint(
                                ui.painter(),
                                Rect::from_center_size(icon_r.center(), vec2(18.0, 18.0)),
                                icon,
                                if comp_sel { t.text } else { t.text_label },
                            ),
                        }

                        let text = format!("{label}{}", if c.invert { crate::i18n::tr(" (inverted)") } else { "" });
                        let text_x = icon_r.right() + 6.0;
                        let g = one_line(
                            ui.painter(),
                            &text,
                            t.font(12.5),
                            if comp_sel { t.text } else { t.text_dim },
                            (r.right() - 74.0 - text_x).max(10.0),
                        );
                        let elided = g.elided;
                        let at = pos2(text_x, r.center().y - g.size().y / 2.0);
                        ui.painter().galley(at, g, if comp_sel { t.text } else { t.text_dim });
                        if elided {
                            resp.clone().on_hover_text(&text);
                        }

                        // Invert this component alone, lit while it is inverted
                        let inv_r = Rect::from_center_size(pos2(r.right() - 58.0, r.center().y), vec2(20.0, 20.0));
                        register(ui.ctx(), format!("componentInvert:{i}"), inv_r);
                        register(ui.ctx(), format!("button:componentInvert:{i}"), inv_r);
                        let comp_inv = ui.interact(inv_r, egui::Id::new(("componentInvert", m.id, i)), Sense::click());
                        crate::widgets::announce_selected(&comp_inv, crate::i18n::tr("Invert"), c.invert);
                        if c.invert {
                            ui.painter().rect_filled(inv_r, 3.0, t.pressed);
                        }
                        paint(ui.painter(), inv_r.shrink(3.0), Icon::MaskInvert, if comp_inv.hovered() || c.invert { t.text } else { t.text_dim });
                        let comp_inv = comp_inv.on_hover_text(crate::i18n::tr("Invert"));
                        if comp_inv.clicked() {
                            app.run_reported(ui.ctx(), "mask.component", json!({"id": m.id, "component": i, "action": "invert"}));
                        }

                        // Bin icon next to the three dots
                        let bin_r = Rect::from_center_size(pos2(r.right() - 36.0, r.center().y), vec2(20.0, 20.0));
                        register(ui.ctx(), format!("componentDelete:{i}"), bin_r);
                        register(ui.ctx(), format!("button:componentDelete:{i}"), bin_r);
                        register(ui.ctx(), format!("button:componentDelete{i}"), bin_r);
                        let comp_bin = ui.interact(bin_r, egui::Id::new(("componentDelete", m.id, i)), Sense::click());
                        crate::widgets::announce(&comp_bin, crate::i18n::tr("Delete component"));
                        paint(ui.painter(), bin_r.shrink(2.5), Icon::Trash, if comp_bin.hovered() { t.text } else { t.text_dim });
                        let comp_bin = comp_bin.on_hover_text(crate::i18n::tr("Delete component"));
                        if comp_bin.clicked() {
                            delete_component(app, ui.ctx(), m.id, i);
                        }

                        // Options (three dots) button
                        let more_r = Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(20.0, 20.0));
                        register(ui.ctx(), format!("button:componentMenu{i}"), more_r);
                        register(ui.ctx(), format!("button:componentMenu:{i}"), more_r);
                        let more = ui.interact(more_r, egui::Id::new(("componentMenu", m.id, i)), Sense::click());
                        let more = more.on_hover_text(crate::i18n::tr("Component options"));
                        let g_dots = ui.painter().layout_no_wrap("…".to_string(), t.font(13.0), if more.hovered() { t.text } else { t.text_dim });
                        let at_dots = pos2(more_r.center().x - g_dots.size().x / 2.0, more_r.center().y - g_dots.size().y / 2.0);
                        ui.painter().galley(at_dots, g_dots, if more.hovered() { t.text } else { t.text_dim });
                        egui::Popup::menu(&more).show(|ui| component_row_menu(app, ui, m.id, i, &label, cur_m.components.len()));
                        (resp, comp_bin, comp_inv, more)
                    };

                    if resp.clicked() && !comp_bin.clicked() && !comp_inv.clicked() && !more.clicked() && !popup_open_at_start {
                        app.run_reported(ui.ctx(), "mask.editComponent", json!({"id": m.id, "component": i}));
                    }
                    if resp.double_clicked() {
                        app.ui.renaming_component = Some((m.id, i, rename_seed(c)));
                    }
                    crate::widgets::context_menu(&resp, |ui| component_row_menu(app, ui, m.id, i, &label, cur_m.components.len()));

                    if !detached {
                        let controls = |app: &mut LccApp, ui: &mut egui::Ui| component_controls(app, ui, id, m.id, i, comp_sel, &c.shape);
                        if lay.is_some() {
                            egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 0 }).show(ui, |ui| controls(app, ui));
                        } else {
                            controls(app, ui);
                        }
                    }
                }

                // Core combination action bar and refinement sliders for the active mask (the new look puts them
                // under the list)
                if sel && !detached && lay.is_none() {
                    combine_and_refine(app, ui, cur_m);
                }
            }
        }
        ui.add_space(4.0);
    }
    hovered_row
}

/// Settings ▸ Develop ▸ Detach the mask list (#1251, off by default): the masks and their components in a window of
/// their own over the photo, as Lightroom Classic floats them, so the panel keeps the mask's sliders without the list
/// above them to scroll past. It moves and sizes freely; its context menu, and the setting, dock it again.
fn mask_list_window(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, d: &lcc_develop::DevelopSettings, popup_open_at_start: bool) -> Option<u32> {
    let usable = crate::dialog_frame::usable_rect(ctx);
    let screen = ctx.content_rect();
    // first shown at the photo's top right, beside the right panel
    let at = pos2(screen.right() - app.ui.right_width - 300.0, screen.top() + 90.0);
    let mut hovered = None;
    let shown = egui::Window::new(crate::i18n::tr("Masks"))
        .collapsible(true)
        .resizable(true)
        .default_pos(at.max(usable.min))
        .default_width(280.0)
        .held(crate::dialog_window::Kind::Palette, egui::Id::new("maskListWindow"), None)
        .between(220.0..=usable.width().max(220.0), Some(64.0..=(usable.height() - 120.0).max(160.0)))
        .keeps(crate::window_memory::Keeps::AcrossRestarts, "masks")
        .show(ctx, |ui| {
            register(ui.ctx(), "window:maskList", ui.max_rect());
            egui::ScrollArea::vertical().id_salt("maskListScroll").auto_shrink([false, true]).show_following(ui, |ui| {
                hovered = mask_rows(app, ui, id, d, popup_open_at_start, true);
            });
        });
    if let Some(w) = shown {
        // a right click on the window's empty space: dock the list again
        let bg = w.response.interact(Sense::click());
        bg.context_menu(|ui| detach_item(app, ui));
    }
    hovered
}

/// The menu item that detaches the mask list into its own window, or docks it back in the panel.
fn detach_item(app: &mut LccApp, ui: &mut egui::Ui) {
    let detached = app.ui.settings.masks_detached;
    if ui.button(crate::i18n::tr(if detached { "Dock Mask List" } else { "Detach Mask List" })).clicked() {
        app.run_reported(ui.ctx(), "view.masksDetached", json!({"on": !detached}));
        ui.close();
    }
}

/// A component's own controls under its row: its range sliders (Feather of a radial, a range mask's range) and,
/// for a People component, who it selects.
fn component_controls(app: &mut LccApp, ui: &mut egui::Ui, photo: PhotoId, mask: u32, i: usize, comp_sel: bool, shape: &MaskShape) {
    // each component's sliders in a scope of its own: two radial components each have a
    // Feather slider, and without it both took the same egui id
    ui.push_id(("componentControls", mask, i), |ui| range_controls(app, ui, mask, i, shape));
    skipped_parts_note(app, ui, photo, shape);
    if comp_sel
        && (app.ui.show_people_who || app.ui.role_draft.is_some())
        && let MaskShape::People { .. } = shape
    {
        who_picker(app, ui, photo, mask, i, shape);
    }
}

/// A People mask on a photo with mattes of its own selects only the picked parts it has a matte for: name the others.
fn skipped_parts_note(app: &LccApp, ui: &mut egui::Ui, photo: PhotoId, shape: &MaskShape) {
    // (only such a shape reads the source's mattes, and reading the photo's facts is not free)
    if !matches!(shape, MaskShape::People { seg: None, .. }) {
        return;
    }
    let info = app.session.source_info(photo);
    let Some(text) = info.mattes.as_deref().and_then(|m| skipped_parts_text(m, shape)) else { return };
    let note = ui.add(egui::Label::new(egui::RichText::new(text).color(Tokens::get(ui.ctx()).text_dim)).wrap());
    register(ui.ctx(), "maskSkippedParts", note.rect);
}

/// The words of [`skipped_parts_note`]; `None` when `mattes` leave no picked part of `shape` out.
pub(crate) fn skipped_parts_text(mattes: &lcc_pipeline::masks::Mattes, shape: &MaskShape) -> Option<String> {
    let names: Vec<String> = mattes.skipped_parts(shape).into_iter().map(|p| crate::i18n::tr(p).to_string()).collect();
    (!names.is_empty()).then(|| crate::i18n::tr_format!("Not selected, the photo has no matte for: {parts}", parts = names.join(", ")))
}

/// The selected mask's Add / Subtract / Intersect / Invert bar, then Refine Edges and Feather.
fn combine_and_refine(app: &mut LccApp, ui: &mut egui::Ui, cur_m: &lcc_develop::Mask) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let total_w = 4.0 * 32.0 + 3.0 * 4.0;
        let pad = ((ui.available_width() - total_w) / 2.0).max(0.0);
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(pad);
        ui.spacing_mut().item_spacing.x = 4.0;
        let add = mask_icon(ui, "maskAddComp", Icon::MaskAdd, "Add", false);
        egui::Popup::menu(&add).show(|ui| component_menu(app, ui, "add"));
        let sub = mask_icon(ui, "maskSubComp", Icon::MaskSubtract, "Subtract", false);
        egui::Popup::menu(&sub).show(|ui| component_menu(app, ui, "subtract"));
        let int = mask_icon(ui, "maskIntComp", Icon::MaskIntersect, "Intersect", false);
        egui::Popup::menu(&int).show(|ui| component_menu(app, ui, "intersect"));
        if mask_icon(ui, "maskInvert", Icon::MaskInvert, "Invert", cur_m.invert).clicked() {
            app.run_reported(ui.ctx(), "mask.invert", json!({}));
        }
    });
    ui.add_space(6.0);
    let refine = REFINE_EDGES;
    let out = slider(ui, &refine, cur_m.refine, true, None);
    apply_slider_out(app, &refine, out, |app, v| app.run("mask.refine", json!({"value": v})));
    let feather = FEATHER;
    let out = slider(ui, &feather, cur_m.feather, true, None);
    apply_slider_out(app, &feather, out, |app, v| app.run("mask.feather", json!({"value": v})));
}

/// With the mask list detached: what the list's rows carry under the selected mask when docked, kept in the
/// panel (#1251): its description field, the selected component's controls, the combine bar, Refine Edges and
/// Feather.
fn selected_mask_settings(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &lcc_develop::DevelopSettings) {
    let Some(m) = app.session.active_mask.and_then(|mid| d.masks.iter().find(|m| m.id == mid)).cloned() else { return };
    egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 8, bottom: 8 }).show(ui, |ui| {
        describe_field(app, ui, false);
        if let Some(i) = app.ui.active_mask_component
            && let Some(c) = m.components.get(i)
        {
            component_controls(app, ui, id, m.id, i, true, &c.shape);
        }
        combine_and_refine(app, ui, &m);
    });
}

/// With no mask selected: the effect menu and sliders for the next new mask (set the look first,
/// then draw; `mask.adjust` / `mask.applyEffect` with no mask set them), and Reset Settings on New
/// Mask. With no masks on the photo at all (`enabled = false`, issue #1190: the sliders look like
/// the image's own and changing them does nothing to it) they are dimmed and inert; the
/// "No masks yet" hint above says to create one first.
fn next_mask_settings(app: &mut LccApp, ui: &mut egui::Ui, enabled: bool) {
    let t = Tokens::get(ui.ctx());
    // (id 0: no mask; the effect menu then sets the next mask's settings)
    let shown = lcc_develop::Mask { id: 0, adjust: app.session.mask_next, ..Default::default() };
    if let Some(lay) = look_rows::Lay::of(ui) {
        // the new look: one card on the panel's columns, its name on the margin
        look_rows::card(ui, Some((crate::i18n::tr("Settings for the next mask"), lay.cols.margin)), |ui| {
            let line = lay.line(ui);
            register(ui.ctx(), "maskNextSettings", line);
            let mut on = app.session.mask_reset_new;
            let r = lay.tick(ui, line, lay.control(line).left(), "maskResetNew", crate::i18n::tr("Reset settings on new mask"), &mut on);
            register(ui.ctx(), "maskResetNew", r.rect);
            if r.clicked() {
                app.run_reported(ui.ctx(), "mask.next", json!({"resetNew": on}));
            }
            super::mask_effects::effect_row(app, ui, &shown, enabled);
        });
        look_rows::between(ui);
    } else {
        divider(ui);
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 0 }).show(ui, |ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("Settings for the next mask")).color(t.text_dim)).wrap());
            register(ui.ctx(), "maskNextSettings", r.rect);
            let mut on = app.session.mask_reset_new;
            let r = ui.checkbox(&mut on, crate::i18n::tr("Reset settings on new mask"));
            register(ui.ctx(), "maskResetNew", r.rect);
            if r.changed() {
                app.run_reported(ui.ctx(), "mask.next", json!({"resetNew": on}));
            }
        });
        super::mask_effects::effect_row(app, ui, &shown, enabled);
    }
    for (key, title, ids) in GROUPS {
        if !section_header(app, ui, key, title, None, group_changed(&shown.adjust, ids)) {
            continue;
        }
        let sliders = |app: &mut LccApp, ui: &mut egui::Ui| {
            for s in LOCAL.iter().filter(|s| ids.contains(&s.id)).map(|s| local_spec(s, app.ui.settings.expanded_sliders)).collect::<Vec<_>>() {
                let s = &s;
                let v = local_get(&shown.adjust, s.id);
                let out = slider(ui, s, v, enabled, None);
                apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
            }
        };
        if look_rows::Lay::of(ui).is_some() {
            look_rows::card(ui, None, |ui| sliders(app, ui));
            look_rows::between(ui);
        } else {
            sliders(app, ui);
        }
    }
}

/// The mask Color Mixer's slider ids, per group (hue, sat, lum) and band (`MIXER_BANDS`' order).
/// The ids of the mask Color Mixer's sliders, `maskMixer.<band>.<group>`: a row for each of the three groups of the tabs
/// ([`super::edit::MIXER_GROUPS`], Hue | Saturation | Luminance), an id for each of the mixer's bands, in the engine's order
/// ([`lcc_develop::MIXER_BANDS`]). Made from those two lists, once (a slider's id lives as long as the program).
pub(crate) fn mask_mixer_ids() -> &'static [[&'static str; 8]; 3] {
    static IDS: std::sync::OnceLock<[[&'static str; 8]; 3]> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let mut ids = [[""; 8]; 3];
        for (row, (_, group)) in ids.iter_mut().zip(super::edit::MIXER_GROUPS) {
            for (id, band) in row.iter_mut().zip(lcc_develop::MIXER_BANDS) {
                *id = Box::leak(format!("maskMixer.{band}.{group}").into_boxed_str());
            }
        }
        ids
    })
}

/// What a mixer group (`hue`, `sat`, `lum`) holds for a band; none for a key that is no group.
pub(crate) fn mixer_value(hsl: &lcc_develop::Hsl, group: &str) -> Option<f64> {
    match group {
        "hue" => Some(hsl.hue),
        "sat" => Some(hsl.sat),
        "lum" => Some(hsl.lum),
        _ => None,
    }
}

/// The active mask's Color Mixer: Hue | Saturation | Luminance tabs, the group's targeted adjustment
/// (tool `maskMixer:<group>`: drag up / down on the photo), a slider per colour (the photo mixer's
/// specs) and Reset while anything is set.
fn mask_mixer(app: &mut LccApp, ui: &mut egui::Ui, m: &lcc_develop::Mask) {
    let groups = &super::edit::MIXER_GROUPS[..3];
    if !groups.iter().any(|(_, k)| *k == app.ui.mask_mixer_group) {
        app.ui.mask_mixer_group = "hue".into();
    }
    let key = app.ui.mask_mixer_group.clone();
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 6, bottom: 2 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let tool = format!("maskMixer:{key}");
            let active = app.ui.tool == tool;
            if icon_button(
                ui,
                "maskMixerTargeted",
                Icon::Target,
                vec2(22.0, 22.0),
                active,
                true,
                crate::i18n::tr("Targeted adjustment: drag up/down on the photo to adjust the colours there"),
            )
            .clicked()
            {
                app.ui.tool = if active { String::new() } else { tool };
            }
            for (label, k) in groups {
                if super::edit::group_tab(ui, &format!("maskMixerGroup-{k}"), crate::i18n::tr(label), key == *k).clicked() {
                    app.ui.mask_mixer_group = k.to_string();
                    if app.ui.tool.starts_with("maskMixer:") {
                        app.ui.tool.clear();
                    }
                }
            }
        });
    });
    let Some(ids) = groups.iter().position(|(_, k)| *k == key).and_then(|gi| mask_mixer_ids().get(gi)) else { return };
    let bands = m.mixer.bands();
    for (((band, name), wid), hsl) in lcc_develop::MIXER_BANDS.iter().zip(super::edit::BAND_NAMES).zip(ids).zip(&bands) {
        let (Some(base), Some(v)) = (lcc_develop::controls::find(&format!("mixer.{band}.{key}")), mixer_value(hsl, &key)) else { continue };
        let spec = ControlSpec { id: wid, ..*base };
        let out = slider(ui, &spec, v, true, Some(name));
        let field = format!("{band}.{key}");
        apply_slider_out(app, &spec, out, |app, v| app.run("mask.mixer", json!({"id": m.id, "values": {field.clone(): v}})));
    }
    if !m.mixer.is_neutral() {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 8 }).show(ui, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, "maskMixerReset", crate::i18n::tr("Reset"), false).clicked() {
                    app.run_reported(ui.ctx(), "mask.mixer", json!({"id": m.id, "reset": true}));
                }
            });
        });
    }
}

/// A local Point Color slider: its widget id, the photo's control of the same field (`pointColor.<n>.<field>`), the key
/// `mask.pointColorSet` takes, and what a sample holds for it.
pub(crate) struct PointField {
    pub id: &'static str,
    pub field: &'static str,
    pub key: &'static str,
    pub get: fn(&lcc_develop::PointColor) -> f64,
}

/// The local Point Color sliders, in the order they are drawn.
pub(crate) const MASK_POINT_FIELDS: [PointField; 11] = [
    PointField { id: "maskPointColor.hueShift", field: "hueShift", key: "hue_shift", get: |p| p.hue_shift },
    PointField { id: "maskPointColor.satShift", field: "satShift", key: "sat_shift", get: |p| p.sat_shift },
    PointField { id: "maskPointColor.lumShift", field: "lumShift", key: "lum_shift", get: |p| p.lum_shift },
    PointField { id: "maskPointColor.variance", field: "variance", key: "variance", get: |p| p.variance },
    PointField { id: "maskPointColor.hueUniformity", field: "hueUniformity", key: "hue_uniformity", get: |p| p.hue_uniformity },
    PointField { id: "maskPointColor.satUniformity", field: "satUniformity", key: "sat_uniformity", get: |p| p.sat_uniformity },
    PointField { id: "maskPointColor.lumUniformity", field: "lumUniformity", key: "lum_uniformity", get: |p| p.lum_uniformity },
    PointField { id: "maskPointColor.range", field: "range", key: "range", get: |p| p.range },
    PointField { id: "maskPointColor.hueRange", field: "hueRange", key: "hue_range", get: |p| p.hue_range },
    PointField { id: "maskPointColor.satRange", field: "satRange", key: "sat_range", get: |p| p.sat_range },
    PointField { id: "maskPointColor.lumRange", field: "lumRange", key: "lum_range", get: |p| p.lum_range },
];

/// The active mask's Point Color: its samples' swatches (+ the eyedropper, tool `maskPointColor`), the selected
/// sample's shifts and range, and Delete; the same sliders as the photo's Point Color.
fn mask_point_color(app: &mut LccApp, ui: &mut egui::Ui, m: &lcc_develop::Mask) {
    let t = Tokens::get(ui.ctx());
    let n = m.point_colors.len();
    if app.ui.mask_point_color >= n && n > 0 {
        app.ui.mask_point_color = n - 1;
    }
    let sel = app.ui.mask_point_color;
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 6, bottom: 4 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let active = app.ui.tool == "maskPointColor";
            let full = n >= lcc_develop::MAX_POINT_COLORS;
            if icon_button(ui, "maskPointColorPicker", Icon::Picker, vec2(26.0, 26.0), active, !full, crate::i18n::tr("Sample a colour on the photo"))
                .clicked()
            {
                app.ui.tool = if active { String::new() } else { "maskPointColor".into() };
            }
            for (i, p) in m.point_colors.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                crate::widgets::announce(&resp, format!("{} {}", crate::i18n::tr("Point Color"), i + 1));
                register(ui.ctx(), format!("maskPointColor:{i}"), r);
                ui.painter().rect_filled(r.shrink(2.0), 3.0, super::edit::oklch_color(p.lum, p.chroma, p.hue));
                if i == sel {
                    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.5, t.text), egui::StrokeKind::Inside);
                }
                if resp.clicked() {
                    app.ui.mask_point_color = i;
                }
            }
        });
    });
    let Some(pc) = m.point_colors.get(sel).copied() else {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 2, bottom: 8 }).show(ui, |ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Pick a colour on the photo with the eyedropper.")).size(12.0).color(t.text_dim));
        });
        return;
    };
    for row in &MASK_POINT_FIELDS {
        let Some(base) = lcc_develop::controls::find(&format!("pointColor.0.{}", row.field)) else { continue };
        let spec = ControlSpec { id: row.id, ..*base };
        let v = (row.get)(&pc);
        let out = slider(ui, &spec, v, true, None);
        apply_slider_out(app, &spec, out, |app, v| app.run("mask.pointColorSet", json!({"id": m.id, "index": sel, "values": {row.key: v}})));
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 8 }).show(ui, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if text_button(ui, "maskPointColorDelete", crate::i18n::tr("Delete"), false).clicked() {
                app.run_reported(ui.ctx(), "mask.pointColorDelete", json!({"id": m.id, "index": sel}));
            }
        });
    });
}

/// The line over a mask's Amount slider: the mask as the list names it ([`mask_title`]: a mask from before automatic names, "Mask 3",
/// shows what it selects), "Mask N" for one with no name and nothing selected.
pub(crate) fn amount_heading(m: &lcc_develop::Mask, index: usize) -> String {
    let title = mask_title(m);
    if title.trim().is_empty() { format!("{} {}", crate::i18n::tr("Mask"), index.saturating_add(1)) } else { title }
}

/// The active mask's Amount slider, under a line naming the mask ([`amount_heading`]).
pub(crate) fn amount_slider(app: &mut LccApp, ui: &mut egui::Ui, index: usize, m: &lcc_develop::Mask) {
    let t = Tokens::get(ui.ctx());
    let name = amount_heading(m, index);
    if look_rows::Lay::of(ui).is_none() {
        ui.vertical_centered(|ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(&name).font(t.semibold(13.0)).color(t.text_label)).truncate());
            register(ui.ctx(), "maskAmountName", r.rect);
            // (a name cut short shows whole on hover)
            r.on_hover_text(&name);
        });
    }
    let amt = AMOUNT;
    let out = slider(ui, &amt, m.adjust.amount, true, None);
    apply_slider_out(app, &amt, out, |app, v| app.run("mask.adjust", json!({"values": {"amount": v}})));
}

/// The photo's right-click menu in Masking: a pin right-clicked opens its mask's menu (→ `true`:
/// nothing else is shown); otherwise the selected AI mask can be updated from here too.
pub(crate) fn photo_mask_menu(app: &mut LccApp, ui: &mut egui::Ui) -> bool {
    let Some(d) = app.session.active().and_then(|p| app.session.develop_of(p)) else { return false };
    if let Some((index, m)) = app.ui.mask_menu_for.and_then(|id| d.masks.iter().enumerate().find(|(_, m)| m.id == id)) {
        mask_menu(app, ui, m.id, &m.name, m.visible, index, d.masks.len());
        return true;
    }
    if let Some(m) = d.masks.iter().find(|m| Some(m.id) == app.session.active_mask).filter(|m| m.uses_ai()) {
        let b = ui.button(crate::i18n::tr("Update AI Mask"));
        register(ui.ctx(), "photoMenu:updateAiMask", b.rect);
        if b.clicked() {
            if let Err(e) = app.run("mask.updateAi", json!({"id": m.id})) {
                app.ai_error(ui.ctx(), e, None);
            }
            ui.close();
        }
        ui.separator();
    }
    false
}

/// What an AI mask's row badge and panel say when its AI selection isn't there for this photo: an
/// Object without clicks here (copied or synced from another photo) is picked again, any other AI
/// part not computed for this photo needs updating. `None`: up to date.
pub(crate) fn mask_ai_status(m: &lcc_develop::Mask) -> Option<AiStatus> {
    if !m.uses_ai() || !m.needs_compute() {
        return None;
    }
    let unpicked =
        m.components.iter().any(|c| matches!(&c.shape, MaskShape::Object { hint, seg: None, detail, .. } if hint.is_empty() && detail.is_empty()));
    Some(if unpicked { AiStatus::PickObject } else { AiStatus::Stale })
}

/// Why an AI mask shows the amber badge (see [`mask_ai_status`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AiStatus {
    /// An Object mask with no click yet: the Object tool picks it.
    PickObject,
    /// Its selection was not computed for this photo (copied, synced, a preset's): an update computes it.
    Stale,
}

impl AiStatus {
    /// What the badge says (translated).
    pub(crate) fn words(self) -> &'static str {
        crate::i18n::tr(match self {
            AiStatus::PickObject => "Pick the object on this photo: click it with the Object tool.",
            AiStatus::Stale => "This mask's AI selection wasn't computed for this photo yet.",
        })
    }

    /// The badge's hover: what is wrong, and for a stale mask that a click updates it.
    pub(crate) fn tip(self) -> String {
        match self {
            AiStatus::PickObject => self.words().to_string(),
            AiStatus::Stale => format!("{}\n{}", self.words(), crate::i18n::tr("Click to update it.")),
        }
    }

    /// Whether a click on the badge computes the selection again (a mask with no click picked has nothing to compute).
    pub(crate) fn updates(self) -> bool {
        self == AiStatus::Stale
    }
}

/// The amber badge of a stale AI mask on its row, at `at`: a hover that says why, and a click that updates the mask (or, for an Object
/// mask with no click yet, only says so). Says whether it was clicked, so the row itself does not take that click too. One drawing for
/// the Classic and the Compact rows (`radius` and the "!" are what differ).
fn stale_ai_badge(app: &mut LccApp, ui: &mut egui::Ui, m: &lcc_develop::Mask, at: Rect, radius: f32, bang: bool) -> bool {
    let Some(why) = mask_ai_status(m).filter(|_| !app.session.segmenter.recomputing()) else { return false };
    let t = Tokens::get(ui.ctx());
    register(ui.ctx(), format!("maskStale:{}", m.id), at);
    let badge = ui.interact(at.expand(2.0), egui::Id::new(("maskStale", m.id)), Sense::click());
    crate::widgets::announce(&badge, why.words());
    ui.painter().circle_filled(at.center(), radius, egui::Color32::from_rgb(240, 170, 40));
    if bang {
        ui.painter().text(at.center(), Align2::CENTER_CENTER, "!", t.semibold(8.5), egui::Color32::BLACK);
    }
    let badge = badge.on_hover_text(why.tip());
    if !badge.clicked() {
        return false;
    }
    if why.updates()
        && let Err(e) = app.run("mask.updateAi", json!({"id": m.id}))
    {
        app.ai_error(ui.ctx(), e, None);
    }
    true
}

/// A component as a mask of its own (what its thumbnail shows): combined by Add whatever it does in its mask.
fn component_alone(c: &lcc_develop::MaskComponent, on_photo: bool) -> lcc_develop::Mask {
    lcc_develop::Mask { components: vec![lcc_develop::MaskComponent { op: lcc_develop::MaskOp::Add, ..c.clone() }], on_photo, ..Default::default() }
}

/// The right-click menu of a mask in the Masks list.
fn mask_menu(app: &mut LccApp, ui: &mut egui::Ui, id: u32, name: &str, visible: bool, index: usize, count: usize) {
    menu_command(app, ui, "Duplicate Mask", true, "mask.duplicate", json!({"id": id}));
    menu_command(app, ui, "Duplicate and Invert Mask", true, "mask.duplicate", json!({"id": id, "invert": true}));
    menu_command(app, ui, "Invert Mask", true, "mask.invert", json!({"id": id}));
    menu_command(app, ui, if visible { "Hide Mask" } else { "Show Mask" }, true, "mask.visible", json!({"id": id}));
    ui.separator();
    // compute the mask's AI selections again from this photo (one mask, or every AI mask on it)
    let photo = app.session.active();
    let d = photo.and_then(|p| app.session.develop_of(p));
    let ai = d.as_ref().and_then(|d| d.masks.iter().find(|m| m.id == id)).is_some_and(|m| m.uses_ai());
    let any_ai = d.as_ref().is_some_and(|d| d.masks.iter().any(|m| m.uses_ai()));
    let b = ui.add_enabled(ai, egui::Button::new(crate::i18n::tr("Update AI Mask")));
    register(ui.ctx(), format!("maskMenu:update:{id}"), b.rect);
    if b.clicked() {
        if let Err(e) = app.run("mask.updateAi", json!({"id": id})) {
            app.ai_error(ui.ctx(), e, None);
        }
        ui.close();
    }
    if ui.add_enabled(any_ai, egui::Button::new(crate::i18n::tr("Update All AI Masks"))).clicked() {
        if let Some(p) = photo {
            app.run_reported(ui.ctx(), "masks.updateAi", json!({"ids": [p.0]}));
        }
        ui.close();
    }
    ui.separator();
    super::mask_pickers::remember_item(app, ui, id);
    ui.separator();
    menu_command(app, ui, "Move Up", index > 0, "mask.move", json!({"id": id, "delta": -1}));
    menu_command(app, ui, "Move Down", index + 1 < count, "mask.move", json!({"id": id, "delta": 1}));
    ui.separator();
    detach_item(app, ui);
    ui.separator();
    if ui.button(crate::i18n::tr("Rename…")).clicked() {
        app.ui.renaming_mask = Some((id, name.to_string()));
        ui.close();
    }
    if ui.button(crate::i18n::tr("Delete Mask")).clicked() {
        app.run_reported(ui.ctx(), "mask.delete", json!({"id": id}));
        ui.close();
    }
}

/// A menu item `label` (fixed words, translated here; never a user's mask name) that runs `cmd` with `p` and tells of a
/// failure.
fn menu_command(app: &mut LccApp, ui: &mut egui::Ui, label: &str, enabled: bool, cmd: &str, p: serde_json::Value) {
    if ui.add_enabled(enabled, egui::Button::new(crate::i18n::tr(label))).clicked() {
        app.run_reported(ui.ctx(), cmd, p);
        ui.close();
    }
}

/// Overlay colours offered as swatches (the colour of the selected one is used for the tint).
pub const OVERLAY_COLORS: [[u8; 3]; 5] = [[230, 30, 40], [40, 200, 70], [40, 110, 240], [250, 210, 30], [255, 255, 255]];

/// Width of the Color Overlay Settings popup: the swatch row plus a short Opacity slider, so the
/// popup fits beside the right panel instead of reaching over the photo (#1146).
pub(crate) const COLOR_OVERLAY_POPUP_WIDTH: f32 = 220.0;

/// Color Overlay Settings popup: custom color selection swatches and opacity control.
pub(crate) fn color_overlay_popup(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    // the slider takes all the width it is offered, and a popup offers the whole window
    ui.set_width(COLOR_OVERLAY_POPUP_WIDTH);
    ui.label(egui::RichText::new(crate::i18n::tr("Color Overlay Settings")).font(t.semibold(12.0)).color(t.text_label));
    ui.add_space(4.0);

    ui.label(egui::RichText::new(crate::i18n::tr("Custom Colors:")).color(t.text_dim));
    ui.horizontal(|ui| {
        for c in OVERLAY_COLORS {
            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
            crate::widgets::announce(&resp, format!("{} #{:02x}{:02x}{:02x}", crate::i18n::tr("Overlay color"), c[0], c[1], c[2]));
            register(ui.ctx(), format!("maskOverlayColor:{:02x}{:02x}{:02x}", c[0], c[1], c[2]), r);
            ui.painter().rect_filled(r.shrink(2.0), 3.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
            if app.ui.mask_overlay_color == c {
                ui.painter().rect_stroke(r, 3.0, Stroke::new(1.5, t.text), egui::StrokeKind::Inside);
            }
            if resp.clicked() {
                app.run_reported(ui.ctx(), "view.maskOverlayColor", json!({"color": c}));
            }
        }
    });

    ui.add_space(6.0);
    let out = slider(ui, &OVERLAY_OPACITY, f64::from(app.ui.mask_overlay_opacity), true, None);
    set_interface_value(app, ui.ctx(), &OVERLAY_OPACITY, out);
}

/// The key `command` has in the keymap, written for the platform (`mac` or not): what a menu row of it shows at the right,
/// nothing when it has none. A key the user rebinds shows as rebound. `fixed` is a key the command also answers to that is
/// not in the keymap (Show Pins and Tools has V, whatever it is bound to).
pub(crate) fn menu_key(app: &LccApp, mac: bool, command: &str, fixed: Option<&str>) -> Option<String> {
    crate::shortcuts::shortcut_of(&app.ui.settings.keymap, command).or(fixed).map(|sc| crate::menubar::shortcut_text(sc, mac))
}

/// The tooltip of the Show All Overlays button: its name and the key it has now.
pub(crate) fn overlay_all_tip(app: &LccApp, mac: bool) -> String {
    crate::widgets::command_tooltip_for(mac, "Show all overlays", crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.maskOverlayAll"))
}

/// A menu row `label` of the mask overlay's options: a check mark in front when `on`, `key` at the right.
fn check_item(ui: &mut egui::Ui, label: &str, on: bool, key: Option<String>) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let mut b = egui::Button::new(format!("      {}", crate::i18n::tr(label)));
    if let Some(key) = key {
        b = b.shortcut_text(key);
    }
    let r = ui.add(b);
    if on {
        let c = egui::Rect::from_center_size(egui::pos2(r.rect.left() + 11.0, r.rect.center().y), egui::vec2(13.0, 13.0));
        crate::icons::paint(ui.painter(), c, Icon::Check, t.text);
    }
    r
}

/// A switch of the mask overlay's options menu: its name, the command that flips it and what that takes, the widget ids it
/// answers to, how to read it, and the key it has when that is not in the keymap.
struct OverlayToggle {
    label: &'static str,
    command: &'static str,
    ids: &'static [&'static str],
    on: fn(&LccApp) -> bool,
    params: fn(bool) -> serde_json::Value,
    fixed_key: Option<&'static str>,
}

const OVERLAY_TOGGLES: [OverlayToggle; 4] = [
    OverlayToggle {
        label: "Automatically Toggle Overlay",
        command: "view.maskOverlayAuto",
        ids: &["menuitem:maskOverlayAuto"],
        on: |a| a.ui.mask_overlay_auto,
        params: |on| json!({"auto": !on}),
        fixed_key: None,
    },
    OverlayToggle {
        label: "Show Unselected Mask Pins",
        command: "view.maskUnselectedPins",
        ids: &["menuitem:maskUnselectedPins"],
        on: |a| a.ui.mask_unselected_pins,
        params: |on| json!({"show": !on}),
        fixed_key: None,
    },
    OverlayToggle {
        label: "Show Pins and Tools",
        command: "view.maskPins",
        ids: &["menuitem:maskPins", "menuitem:view.maskPins"],
        on: |a| a.ui.mask_pins,
        params: |on| json!({"show": !on}),
        fixed_key: Some("V"),
    },
    OverlayToggle {
        label: "Show All Overlays",
        command: "view.maskOverlayAll",
        ids: &["menuitem:maskOverlayAll", "maskOverlayAll"],
        on: |a| a.ui.mask_overlay_all,
        params: |_| json!({}),
        fixed_key: None,
    },
];

/// Dedicated Mask Overlay display options menu under the "..." button.
pub(crate) fn overlay_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    use lcc_pipeline::MaskView;
    let current_mode = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;

    // 1. Overlay Modes
    for v in MaskView::ALL {
        let r = check_item(ui, v.label(), v == current_mode, None);
        register(ui.ctx(), format!("maskOverlayMode:{}", v.name()), r.rect);
        if r.clicked() {
            // choosing how it looks doesn't switch the overlay on for good (OneSlips 0c58de7ad; ⇧O and Show Overlay do)
            app.run_reported(ui.ctx(), "view.maskOverlayMode", json!({"mode": v.name(), "show": false}));
            ui.close();
        }
    }

    ui.separator();

    // 2. Quick toggles and pins, each with the key it has now
    for toggle in &OVERLAY_TOGGLES {
        let on = (toggle.on)(app);
        let r = check_item(ui, toggle.label, on, menu_key(app, mac, toggle.command, toggle.fixed_key));
        for id in toggle.ids {
            register(ui.ctx(), *id, r.rect);
        }
        if r.clicked() {
            app.run_reported(ui.ctx(), toggle.command, (toggle.params)(on));
            ui.close();
        }
    }

    ui.separator();

    // 3. Color Overlay Settings submenu
    crate::widgets::menu_button(ui, crate::i18n::tr("Color Overlay Settings…"), |ui| {
        color_overlay_popup(app, ui);
    });
}

/// The Compact Show Overlay switch (OneSlips 0c58de7ad): a button with the overlay's own icon (a frame with a tinted
/// area, not the Masking tool's) and its name, lit in the overlay's colour while the overlay is switched on to stay
/// (O); the tooltip says which state it is in. Same widget ids as Classic's checkbox (`check:maskOverlay`,
/// `maskOverlay`).
fn overlay_button(app: &mut LccApp, ui: &mut egui::Ui) {
    let on = app.ui.mask_overlay;
    let tip = if on { "Overlay always on: O turns it off" } else { "Show overlay (O)" };
    let b = icon_button(ui, "maskOverlayOn", Icon::MaskOverlay, vec2(20.0, 20.0), on, true, crate::i18n::tr(tip));
    let t = Tokens::get(ui.ctx());
    let label =
        ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("Show Overlay")).font(t.font(12.0)).color(t.text_label)).sense(Sense::click()));
    register(ui.ctx(), "check:maskOverlay", b.rect);
    register(ui.ctx(), "maskOverlay", b.rect);
    if on {
        // lit: the tinted area in the overlay's own colour, and a ring round the button
        let [r, g, bl] = app.ui.mask_overlay_color;
        let c = egui::Color32::from_rgb(r, g, bl);
        ui.painter().circle_filled(b.rect.center() + vec2(0.7, 0.35), 3.2, c.gamma_multiply(0.85));
        ui.painter().rect_stroke(b.rect.shrink(0.5), t.radius(3.0), Stroke::new(1.0, c), egui::StrokeKind::Inside);
    }
    if b.clicked() || label.clicked() {
        app.run_reported(ui.ctx(), "view.maskOverlay", json!({"show": !on}));
    }
}

/// The Show Overlay row with toggle checkbox, color swatch, and "..." menu.
fn show_overlay_row(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        if crate::theme::compact(ui.ctx()) {
            overlay_button(app, ui);
        } else {
            let mut show_overlay = app.ui.mask_overlay;
            let r = ui.checkbox(&mut show_overlay, crate::i18n::tr("Show Overlay"));
            register(ui.ctx(), "check:maskOverlay", r.rect);
            register(ui.ctx(), "maskOverlay", r.rect);
            if r.changed() {
                app.run_reported(ui.ctx(), "view.maskOverlay", json!({"show": show_overlay}));
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let more = ui.button("…").on_hover_text(crate::i18n::tr("Mask Overlay Options"));
            register(ui.ctx(), "button:maskOverlayMenu", more.rect);
            register(ui.ctx(), "maskOverlayMode", more.rect);
            egui::Popup::menu(&more).show(|ui| {
                overlay_menu(app, ui);
            });

            let all = app.ui.mask_overlay_all;
            let all_tip = overlay_all_tip(app, ui.ctx().os() == egui::os::OperatingSystem::Mac);
            if icon_button(ui, "maskOverlayAll", Icon::Stack, vec2(20.0, 20.0), all, true, &all_tip).clicked() {
                app.run_reported(ui.ctx(), "view.maskOverlayAll", json!({}));
            }

            let [cr, cg, cb] = app.ui.mask_overlay_color;
            let (swatch_rect, swatch_resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
            swatch_resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, false, crate::i18n::tr("Overlay Color")));
            register(ui.ctx(), "maskOverlayColor", swatch_rect);
            register(ui.ctx(), "button:maskOverlayColor", swatch_rect);
            ui.painter().rect_filled(swatch_rect.shrink(1.0), 3.0, egui::Color32::from_rgb(cr, cg, cb));
            ui.painter().rect_stroke(swatch_rect.shrink(1.0), 3.0, Stroke::new(1.0, t.divider), egui::StrokeKind::Inside);
            let swatch_resp = swatch_resp.on_hover_text(crate::i18n::tr("Overlay Color and Opacity"));
            egui::Popup::menu(&swatch_resp).show(|ui| {
                color_overlay_popup(app, ui);
            });
        });
    });
}

/// Controls for a range component: the selected range (two handles over a dark → light bar),
/// Smoothness, and Show Luminance Map; colour ranges get Refine.
/// Who a People component is about: everyone or the n-th person (as it was made), a person named
/// on this photo, or a role of the shoot (`people.setRole`). Choosing one stores it in the mask's
/// recipe and finds that person here (`masks.recompute`); on other photos presets, Paste and Sync
/// find them again.
fn who_picker(app: &mut LccApp, ui: &mut egui::Ui, photo: PhotoId, mask: u32, comp: usize, shape: &MaskShape) {
    let MaskShape::People { person, parts, who, .. } = shape else { return };
    let tr = crate::i18n::tr;
    let mut names: Vec<String> = app
        .session
        .catalog
        .photo(photo)
        .map(|p| {
            p.meta
                .regions
                .iter()
                .filter(|r| r.kind == lcc_meta::RegionKind::Face)
                .filter_map(|r| r.name.clone())
                .filter(|n| !n.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_cached_key(|n| lcc_catalog::names::name_key(n));
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let mut roles: Vec<String> = app.session.people_store().roles.iter().map(|b| b.role.clone()).collect();
    roles.sort_by_cached_key(|r| lcc_catalog::names::name_key(r));
    roles.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let current = match who {
        Some(lcc_develop::recipe::Who::Name(n)) => n.clone(),
        Some(lcc_develop::recipe::Who::Role(r)) => format!("{} ({})", r, tr("role")),
        None if *person > 0 => format!("{} {person}", tr("Person")),
        None => tr("Everyone").to_string(),
    };
    let mut chosen: Option<Option<lcc_develop::recipe::Who>> = None;
    // (wrapped: in a narrow panel, Compact's above all, Set Role… and Roles… go to a second line
    // instead of past the edge)
    ui.horizontal_wrapped(|ui| {
        ui.add_space(if crate::theme::compact(ui.ctx()) { 4.0 } else { 20.0 });
        ui.label(tr("Who"));
        let r = crate::widgets::combo_box(("maskWho", comp)).selected_text(current).show_ui(ui, |ui| {
            if ui.pick_label(who.is_none() && *person == 0, tr("Everyone")).clicked() {
                chosen = Some(None);
            }
            for n in &names {
                let on = matches!(who, Some(lcc_develop::recipe::Who::Name(x)) if x.eq_ignore_ascii_case(n));
                if ui.pick_label(on, n).clicked() {
                    chosen = Some(Some(lcc_develop::recipe::Who::Name(n.clone())));
                }
            }
            if !roles.is_empty() {
                ui.separator();
            }
            for r in &roles {
                let on = matches!(who, Some(lcc_develop::recipe::Who::Role(x)) if x.eq_ignore_ascii_case(r));
                if ui.pick_label(on, r).clicked() {
                    chosen = Some(Some(lcc_develop::recipe::Who::Role(r.clone())));
                }
            }
        });
        register(ui.ctx(), format!("maskWho:{comp}"), r.response.rect);
        let open = app.ui.role_draft.is_some();
        if text_button(ui, "maskSetRole", tr("Set Role…"), open).clicked() {
            app.ui.role_draft = if open { None } else { Some((String::new(), names.first().cloned().unwrap_or_default())) };
        }
        let shown = app.ui.roles_window;
        if text_button(ui, "maskRoles", tr("Roles…"), shown).clicked() {
            app.ui.roles_window = !shown;
        }
    });
    // who has a role in this shoot (the photo's folder): "Bride" is Sam here
    let mut set: Option<(String, String)> = None;
    if let Some((role, person)) = app.ui.role_draft.as_mut() {
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            crate::text_field::TextField::singleline("maskRoleName", role).hint(tr("Role")).width(110.0).show(ui);
            crate::text_field::TextField::singleline("maskRolePerson", person).hint(tr("Person")).width(110.0).show(ui);
        });
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            let ready = !role.trim().is_empty() && !person.trim().is_empty();
            if ui.add_enabled_ui(ready, |ui| text_button(ui, "maskRoleSet", tr("Set for This Folder"), false)).inner.clicked() {
                set = Some((role.trim().to_string(), person.trim().to_string()));
            }
        });
    }
    if let Some((role, person)) = set {
        // the photo's folder; a photo outside any folder (demo, a phone import) keeps it to itself
        let scope = if app.session.photo_context(photo).folder.is_some() { json!("folder") } else { json!({"ids": [photo.0]}) };
        if app.run_reported(ui.ctx(), "people.setRole", json!({"role": role, "person": person, "id": photo.0, "scope": scope})).is_some() {
            forget_roles(ui.ctx());
            app.ui.role_draft = None;
            set_who(app, ui.ctx(), photo, mask, comp, parts, Some(lcc_develop::recipe::Who::Role(role)));
        }
    }
    if let Some(w) = chosen {
        set_who(app, ui.ctx(), photo, mask, comp, parts, w);
    }
}

/// Point the People component `comp` of `mask` at `who` and find them again on `photo`: the update, then the recompute, the
/// second not run when the first fails (told of once). Says whether both ran.
pub(crate) fn set_who(
    app: &mut LccApp,
    ctx: &egui::Context,
    photo: PhotoId,
    mask: u32,
    comp: usize,
    parts: &[String],
    who: Option<lcc_develop::recipe::Who>,
) -> bool {
    let shape = MaskShape::People { person: 0, parts: parts.to_vec(), who, seg: None };
    let steps = vec![("mask.update", json!({"id": mask, "component": comp, "shape": shape})), ("masks.recompute", json!({"id": photo.0}))];
    app.run_sequence_reported(ctx, steps).is_some()
}

/// Where a role binding applies, as `people.roles` tells it (the engine's `Scope`, serialized: `{"folder": path}`,
/// `{"album": id}`, `{"dates": {"from", "to"}}`, `{"photos": [id, …]}`). A scope this window does not know is kept as it was
/// told (`Other`), shown as unknown and never cleared from here: it is never read as "everywhere".
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RoleScope {
    Folder(String),
    Album(u64),
    Dates { from: String, to: String },
    Photos(Vec<u64>),
    Other(String),
}

/// The longest scope text `Other` keeps (a hand-edited file could hold anything).
const OTHER_SCOPE_CHARS: usize = 120;

impl RoleScope {
    pub(crate) fn parse(v: &serde_json::Value) -> RoleScope {
        let known = v.as_object().filter(|o| o.len() == 1).and_then(|o| {
            let (key, x) = o.iter().next()?;
            Some(match key.as_str() {
                "folder" => RoleScope::Folder(x.as_str()?.to_string()),
                "album" => RoleScope::Album(x.as_u64()?),
                "dates" => RoleScope::Dates { from: x.get("from")?.as_str()?.to_string(), to: x.get("to")?.as_str()?.to_string() },
                "photos" => RoleScope::Photos(x.as_array()?.iter().map(serde_json::Value::as_u64).collect::<Option<Vec<u64>>>()?),
                _ => return None,
            })
        });
        known.unwrap_or_else(|| {
            let text = v.to_string();
            let cut: String = text.chars().take(OTHER_SCOPE_CHARS).collect();
            RoleScope::Other(if cut.len() < text.len() { format!("{cut}…") } else { cut })
        })
    }

    /// What the scope covers, in words.
    pub(crate) fn words(&self) -> String {
        let tr = crate::i18n::tr;
        match self {
            RoleScope::Folder(f) => {
                let name = std::path::Path::new(f).file_name().and_then(|n| n.to_str()).unwrap_or(f);
                format!("{} {name}", tr("Folder"))
            }
            RoleScope::Album(_) => tr("Album").to_string(),
            RoleScope::Dates { from, to } => format!("{from} – {to}"),
            RoleScope::Photos(ids) => crate::i18n::tr_format!("{n} photos", n = ids.len()),
            RoleScope::Other(_) => tr("Unknown scope").to_string(),
        }
    }

    /// The words' hover: the whole folder path, the album's name (`album_name` looks it up), a scope as it was told.
    pub(crate) fn hover(&self, album_name: impl Fn(u64) -> Option<String>) -> Option<String> {
        match self {
            RoleScope::Folder(f) => Some(f.clone()),
            RoleScope::Album(id) => album_name(*id),
            RoleScope::Other(told) => Some(told.clone()),
            RoleScope::Dates { .. } | RoleScope::Photos(_) => None,
        }
    }

    /// The `scope` of the `people.clearRole` that clears exactly this binding (it takes dates as `{from, to}` and photos as
    /// `{ids}`); none for a scope this window does not know, which a clear would have to guess at.
    pub(crate) fn clear_scope(&self) -> Option<serde_json::Value> {
        match self {
            RoleScope::Folder(f) => Some(json!({"folder": f})),
            RoleScope::Album(id) => Some(json!({"album": id})),
            RoleScope::Dates { from, to } => Some(json!({"from": from, "to": to})),
            RoleScope::Photos(ids) => Some(json!({"ids": ids})),
            RoleScope::Other(_) => None,
        }
    }
}

/// "In this scope, `role` is `person`."
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RoleBinding {
    pub role: String,
    pub person: String,
    pub scope: RoleScope,
}

/// What `people.roles` told: the bindings that cover the photo shown, every binding, and how many entries could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Roles {
    pub here: Vec<(String, String)>,
    pub all: Vec<RoleBinding>,
    pub unreadable: usize,
}

/// Read the reply of `people.roles` (`{here: [{role, person}], roles: [{role, person, scope}]}`). A reply without the list of
/// roles is an error, not an empty list; an entry that cannot be read is counted.
pub(crate) fn parse_roles(reply: &serde_json::Value) -> Result<Roles, String> {
    let text = |b: &serde_json::Value, key: &str| b.get(key).and_then(serde_json::Value::as_str).map(str::to_string);
    let list = reply.get("roles").and_then(serde_json::Value::as_array).ok_or("people.roles gave no list of roles")?;
    let mut roles = Roles::default();
    for b in list {
        match (text(b, "role"), text(b, "person"), b.get("scope")) {
            (Some(role), Some(person), Some(scope)) => roles.all.push(RoleBinding { role, person, scope: RoleScope::parse(scope) }),
            _ => roles.unreadable += 1,
        }
    }
    roles.here = reply
        .get("here")
        .and_then(serde_json::Value::as_array)
        .map(|v| v.iter().filter_map(|b| Some((text(b, "role")?, text(b, "person")?))).collect())
        .unwrap_or_default();
    Ok(roles)
}

/// Whether the binding is the one `people.roles` says covers the photo: the engine compares names without regard to case or
/// the spaces around them, and `here` spells a role as its first binding does.
pub(crate) fn role_applies(here: &[(String, String)], b: &RoleBinding) -> bool {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    here.iter().any(|(r, p)| same(r, &b.role) && same(p, &b.person))
}

/// The most bindings the Roles window lists (the rest are said to be there).
pub(crate) const ROLES_SHOWN: usize = 500;

/// How long the window keeps what it read (seconds): `people.roles` copies the people file's contents.
const ROLES_MAX_AGE: f64 = 2.0;

/// What the Roles window last read, kept with the window (egui's memory).
#[derive(Clone)]
struct RolesRead {
    photo: Option<u64>,
    at: f64,
    roles: std::sync::Arc<Result<Roles, String>>,
}

fn roles_cache_id() -> egui::Id {
    egui::Id::new("rolesRead")
}

/// Whether what was read at `at` for `read_for` must be read again for `photo` at `now`: another photo, a clock that went
/// back, or a read `ROLES_MAX_AGE` old.
pub(crate) fn roles_stale(read: Option<(Option<u64>, f64)>, photo: Option<u64>, now: f64) -> bool {
    read.is_none_or(|(read_for, at)| read_for != photo || !(now >= at && now - at < ROLES_MAX_AGE))
}

/// Keep what `people.roles` told (or why it could not) for the window, at `now`.
pub(crate) fn keep_roles(ctx: &egui::Context, photo: Option<u64>, now: f64, roles: Result<Roles, String>) -> std::sync::Arc<Result<Roles, String>> {
    let roles = std::sync::Arc::new(roles);
    ctx.data_mut(|d| d.insert_temp(roles_cache_id(), RolesRead { photo, at: now, roles: roles.clone() }));
    roles
}

/// The window's roles are read again at its next frame (a role was set or cleared).
pub(crate) fn forget_roles(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<RolesRead>(roles_cache_id()));
}

/// The roles for the window: what it read lately, or `people.roles` asked again.
fn read_roles(app: &mut LccApp, ctx: &egui::Context, photo: Option<u64>) -> std::sync::Arc<Result<Roles, String>> {
    let now = ctx.input(|i| i.time);
    let kept: Option<RolesRead> = ctx.data(|d| d.get_temp(roles_cache_id()));
    if let Some(k) = kept.filter(|k| !roles_stale(Some((k.photo, k.at)), photo, now)) {
        return k.roles;
    }
    let told = app.run_typed("people.roles", json!({})).map_err(|e| e.message).and_then(|reply| parse_roles(&reply));
    keep_roles(ctx, photo, now, told)
}

/// The Roles window: every role binding (who is the Bride, and where), the ones that apply to
/// this photo first, each with Clear. Roles are set from a People mask's Set Role….
fn roles_window(app: &mut LccApp, ctx: &egui::Context) {
    let tr = crate::i18n::tr;
    let roles = read_roles(app, ctx, app.session.active().map(|p| p.0));
    let album_name = |id: u64| app.session.catalog.album(lcc_catalog::AlbumId(id)).map(|a| a.name.clone());
    let mut open = true;
    let mut clear: Option<(String, serde_json::Value)> = None;
    // (its columns are as wide as the names in them, so another list is measured again)
    let listed = roles
        .as_ref()
        .as_ref()
        .map(|r| r.all.iter().take(ROLES_SHOWN).map(|b| (b.role.clone(), b.person.clone(), b.scope.words())).collect::<Vec<_>>())
        .map_err(String::clone);
    let window = egui::Window::new(tr("Roles")).open(&mut open).collapsible(false).resizable(false);
    let shown = window.held(crate::dialog_window::Kind::Palette, egui::Id::new("rolesWindow"), 320.0).page(listed).show(ctx, |ui| {
        let t = Tokens::get(ui.ctx());
        let roles = match &*roles {
            Ok(roles) => roles,
            Err(why) => {
                let r = ui.label(egui::RichText::new(format!("{} {why}", tr("The roles couldn't be read:"))).color(ui.visuals().error_fg_color));
                register(ui.ctx(), "roles:error", r.rect);
                return;
            }
        };
        if roles.all.is_empty() && roles.unreadable == 0 {
            let r = ui.label(egui::RichText::new(tr("No roles yet. Give one with Set Role… under a People mask.")).color(t.text_dim));
            register(ui.ctx(), "roles:empty", r.rect);
            return;
        }
        egui::Grid::new("rolesGrid").num_columns(4).spacing(vec2(12.0, 6.0)).show(ui, |ui| {
            for (i, b) in roles.all.iter().take(ROLES_SHOWN).enumerate() {
                let colour = if role_applies(&roles.here, b) { t.text } else { t.text_dim };
                ui.label(egui::RichText::new(&b.role).color(colour).strong());
                ui.label(egui::RichText::new(&b.person).color(colour));
                let words = ui.label(egui::RichText::new(b.scope.words()).color(t.text_dim).size(11.5));
                if let Some(hover) = b.scope.hover(album_name) {
                    words.on_hover_text(hover);
                }
                // (a scope this window does not know is not cleared: the engine would have to be guessed at)
                let scope = b.scope.clear_scope();
                let button = ui.add_enabled_ui(scope.is_some(), |ui| text_button(ui, &format!("roleClear:{i}"), tr("Clear"), false)).inner;
                let button = button.on_disabled_hover_text(tr("This window can't clear a scope like this one"));
                if button.clicked()
                    && let Some(scope) = scope
                {
                    clear = Some((b.role.clone(), scope));
                }
                ui.end_row();
            }
        });
        if roles.all.len() > ROLES_SHOWN {
            let r = ui.label(
                egui::RichText::new(crate::i18n::tr_format!(
                    "Showing the first {shown} of {total} roles; clear some to see the rest",
                    shown = ROLES_SHOWN,
                    total = roles.all.len()
                ))
                .color(t.text_dim),
            );
            register(ui.ctx(), "roles:more", r.rect);
        }
        if roles.unreadable > 0 {
            let r = ui.label(
                egui::RichText::new(crate::i18n::tr_format!("{n} roles could not be read", n = roles.unreadable)).color(ui.visuals().error_fg_color),
            );
            register(ui.ctx(), "roles:unreadable", r.rect);
        }
    });
    if let Some(w) = &shown {
        register(ctx, "window:roles", w.response.rect);
    }
    if !open {
        app.ui.roles_window = false;
    }
    if let Some((role, scope)) = clear {
        // (read again at the next frame whatever the engine says: a clear that did nothing shows as it is)
        forget_roles(ctx);
        app.run_reported(ctx, "people.clearRole", json!({"role": role, "scope": scope}));
    }
}

/// A Path's settings (#1613): Feather (the soft band centred on the outline), Grow (the edge moved out or in), Density
/// (how much of the effect it carries), and Straighten, Undo Point and Clear; the Path and Lasso tools to draw with.
fn path_controls(app: &mut LccApp, ui: &mut egui::Ui, mask: u32, comp: usize, points: usize, [feather, grow, density]: [f64; 3], shape: &MaskShape) {
    let t = Tokens::get(ui.ctx());
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        for (tool, label) in [("path", "Path"), ("lasso", "Lasso")] {
            let on = app.ui.tool == tool;
            if text_button(ui, &format!("pathTool:{comp}:{tool}"), crate::i18n::tr(label), on).clicked() {
                app.ui.tool = tool.into();
                app.ui.active_mask_component = Some(comp);
                if let Some(photo) = app.session.active() {
                    app.ui.tool_photo = Some(photo.0);
                }
            }
        }
    });
    if points < 3 {
        ui.label(egui::RichText::new(crate::i18n::tr("Click the photo to place points, or trace an outline with the Lasso")).color(t.text_dim));
    }
    for (spec, v) in PATH_SLIDERS.iter().zip([feather, grow, density]) {
        let out = slider(ui, spec, v, true, None);
        let base = shape.clone();
        apply_slider_out(app, spec, out, |app, v| {
            let mut s = base.clone();
            if let MaskShape::Path { feather, grow, density, .. } = &mut s {
                let v = v.clamp(spec.min, spec.max);
                match spec.id {
                    "feather" => *feather = v,
                    "grow" => *grow = v,
                    _ => *density = v,
                }
            }
            app.run("mask.update", json!({"id": mask, "component": comp, "shape": s}))
        });
    }
    ui.horizontal(|ui| {
        for (cmd, label, enabled) in [
            ("mask.pathStraighten", "Straighten", points > 0),
            ("mask.pathRemovePoint", "Undo Point", points > 0),
            ("mask.pathClear", "Clear", points > 0),
        ] {
            let b = ui.add_enabled(enabled, egui::Button::new(crate::i18n::tr(label)));
            register(ui.ctx(), format!("pathAction:{comp}:{cmd}"), b.rect);
            if b.clicked() {
                app.run_reported(ui.ctx(), cmd, json!({"id": mask, "component": comp}));
            }
        }
    });
}

/// How close the two ends of a range track may come: a range never closes to nothing.
pub(crate) const RANGE_GAP: f64 = 0.01;

/// The range after a drag took one end (`low`: the low one) to `v`: both ends held in 0..1 with [`RANGE_GAP`] between
/// them, the end not grabbed staying where it is unless the gap leaves it no room (a range already closed up to the edge
/// opens by the gap on its far side, so the pair never leaves 0..1 and is never empty). A pair given the wrong way round
/// is put right first; a number that is not finite counts as 0.
pub(crate) fn drag_range(lo: f64, hi: f64, low: bool, v: f64) -> (f64, f64) {
    let unit = |x: f64| if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 };
    let (v, lo, hi) = (unit(v), unit(lo), unit(hi));
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    if low {
        let lo = v.min(hi - RANGE_GAP).max(0.0);
        (lo, hi.max(lo + RANGE_GAP).min(1.0))
    } else {
        let hi = v.max(lo + RANGE_GAP).min(1.0);
        (lo.min(hi - RANGE_GAP).max(0.0), hi)
    }
}

/// The slider id a range drag is held under (`UiState::dragging_control`), so that a drag whose end the window never saw
/// is closed ([`LccApp::end_lost_drag`]) like a slider's. The track shapes the mask's own graphics, which stay on the photo.
pub(crate) const RANGE_DRAG: &str = "maskRange";

/// A Luminance or Depth Range's track: what it is called, the widget it registers (`<registered>:<component>`), the name of
/// the History step a drag makes and which way its gradient runs.
struct RangeTrack {
    registered: &'static str,
    name: &'static str,
    step: &'static str,
    /// Black on the left, white on the right (a luminance); the other way round for a depth, near to far.
    black_first: bool,
}

const LUMINANCE_TRACK: RangeTrack = RangeTrack { registered: "lumRange", name: "Select Luminance Range", step: "Luminance Range", black_first: true };
const DEPTH_TRACK: RangeTrack = RangeTrack { registered: "depthRange", name: "Depth Range", step: "Depth Range", black_first: false };

/// A range track of component `comp` of mask `mask`: the gradient with a handle at each end, dragged or clicked to move the
/// nearer end (the one grabbed stays the one for the whole drag). Each move is a `mask.update` of the component with
/// `shape_of(lo, hi)`, inside one History step; a drag whose end is missed (the widget gone, the release unseen) is closed.
fn range_track(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    mask: u32,
    comp: usize,
    track: &RangeTrack,
    (lo, hi): (f64, f64),
    shape_of: impl Fn(f64, f64) -> MaskShape,
) {
    let t = Tokens::get(ui.ctx());
    let total_w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 24.0), Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr(track.name));
    let track_rect = Rect::from_min_size(rect.min, vec2(total_w, 18.0));
    register(ui.ctx(), format!("{}:{comp}", track.registered), track_rect);
    let p = ui.painter();
    // a smooth horizontal gradient
    let (left, right) = if track.black_first { (egui::Color32::BLACK, egui::Color32::WHITE) } else { (egui::Color32::WHITE, egui::Color32::BLACK) };
    let mut mesh = egui::Mesh::default();
    for (pos, c) in
        [(track_rect.left_top(), left), (track_rect.left_bottom(), left), (track_rect.right_top(), right), (track_rect.right_bottom(), right)]
    {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv: egui::epaint::WHITE_UV, color: c });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 2, 1, 3]);
    p.add(egui::Shape::mesh(mesh));
    p.rect_stroke(track_rect, 0.0, Stroke::new(1.0, egui::Color32::from_gray(60)), egui::StrokeKind::Inside);
    let x = |v: f64| track_rect.left() + v.clamp(0.0, 1.0) as f32 * total_w;
    // high and low indicators: a vertical line across the track and a round handle at the bottom
    for v in [lo, hi] {
        let px = x(v);
        p.line_segment([pos2(px, track_rect.top()), pos2(px, track_rect.bottom())], Stroke::new(1.5, t.accent));
        p.circle_filled(pos2(px, track_rect.bottom()), 4.5, egui::Color32::WHITE);
        p.circle_stroke(pos2(px, track_rect.bottom()), 4.5, Stroke::new(1.5, t.accent));
    }
    // (a panel with no width has no track to take a position from)
    let usable = total_w.is_finite() && total_w > 0.0;
    // Choose at the press position, then keep that handle for the entire drag. Testing proximity on every frame can move
    // the opposite endpoint after a fast/crossing drag.
    let handle_id = resp.id.with("range-handle");
    let nearer_low = |px: f32| (px - x(lo)).abs() <= (px - x(hi)).abs();
    let ctx = ui.ctx().clone();
    if resp.drag_started() && usable {
        if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
            ui.data_mut(|d| d.insert_temp(handle_id, nearer_low(origin.x)));
        } else {
            ui.data_mut(|d| d.insert_temp(handle_id, nearer_low(track_rect.center().x)));
        }
        app.run_reported(&ctx, "develop.beginInteraction", json!({"label": track.step}));
        app.ui.dragging_control = Some(RANGE_DRAG.to_string());
    }
    if (resp.dragged() || resp.clicked())
        && usable
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let v = f64::from((pos.x - track_rect.left()) / total_w);
        let low = if resp.dragged() { ui.data(|d| d.get_temp::<bool>(handle_id)).unwrap_or_else(|| nearer_low(pos.x)) } else { nearer_low(pos.x) };
        let (nlo, nhi) = drag_range(lo, hi, low, v);
        app.run_reported(&ctx, "mask.update", json!({"id": mask, "component": comp, "shape": shape_of(nlo, nhi)}));
    }
    // the drag ends with the release, or when nothing saw it end (the widget went, the pointer let go elsewhere)
    let held = ui.data(|d| d.get_temp::<bool>(handle_id)).is_some();
    if held && app.session.interaction.is_none() {
        // (something closed the interaction already: there is nothing left to end)
        ui.data_mut(|d| d.remove::<bool>(handle_id));
        app.ui.dragging_control = None;
    } else if super::edit::commit_interaction(app, ui, held, resp.drag_stopped()) {
        ui.data_mut(|d| d.remove::<bool>(handle_id));
        app.ui.dragging_control = None;
    }
}

/// The controls of a component of kind `shape` under its row: Luminance and Depth tracks, Smoothness, a Radial's Feather, a
/// Colour Range's swatches and Refine, a Path's settings. Every command names mask `mask` (the one whose row it is, not
/// whichever is selected).
pub(crate) fn range_controls(app: &mut LccApp, ui: &mut egui::Ui, mask: u32, comp: usize, shape: &MaskShape) {
    let t = Tokens::get(ui.ctx());
    match shape {
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Select Luminance Range")).color(t.text_dim));
                let picking = lum_picking(app);
                if text_button(ui, &format!("lumPick{comp}"), crate::i18n::tr("Pick"), picking)
                    .on_hover_text(crate::i18n::tr("Click the photo to pick its tone, or drag over an area to pick its tones; ⇧ widens the range"))
                    .clicked()
                {
                    app.ui.tool = if picking { String::new() } else { LUM_PICK.into() };
                }
            });
            ui.add_space(4.0);
            let (lo, hi, lo_feather, hi_feather) = (*lo, *hi, *lo_feather, *hi_feather);
            range_track(app, ui, mask, comp, &LUMINANCE_TRACK, (lo, hi), |lo, hi| MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather });
            ui.add_space(4.0);
            // Smoothness: both falloffs at once
            let smooth = SMOOTHNESS;
            let out = slider(ui, &smooth, smoothness_of((lo_feather + hi_feather) / 2.0), true, None);
            apply_slider_out(app, &smooth, out, |app, v| {
                let f = feather_of(v);
                app.run(
                    "mask.update",
                    json!({"id": mask, "component": comp, "shape": MaskShape::LuminanceRange { lo, hi, lo_feather: f, hi_feather: f }}),
                )
            });
            let mut map = app.ui.mask_overlay && app.ui.mask_overlay_mode == "colorOnBw";
            let r = ui.checkbox(&mut map, crate::i18n::tr("Show Luminance Map"));
            register(ui.ctx(), format!("check:lumMap{comp}"), r.rect);
            if r.changed() {
                // the luminance map: the photo in black & white with the selected range tinted
                if map {
                    app.start_luminance_map();
                } else {
                    app.end_luminance_map();
                }
            }
        }
        MaskShape::DepthRange { lo, hi, feather } => {
            // near (white, left) to far (black, right), as Lightroom's depth track
            ui.add_space(4.0);
            let (lo, hi, feather) = (*lo, *hi, *feather);
            range_track(app, ui, mask, comp, &DEPTH_TRACK, (lo, hi), |lo, hi| MaskShape::DepthRange { lo, hi, feather });
            ui.add_space(4.0);
            let smooth = SMOOTHNESS;
            let out = slider(ui, &smooth, smoothness_of(feather), true, None);
            apply_slider_out(app, &smooth, out, |app, v| {
                app.run("mask.update", json!({"id": mask, "component": comp, "shape": MaskShape::DepthRange { lo, hi, feather: feather_of(v) }}))
            });
        }
        MaskShape::Path { nodes, feather, grow, density } => path_controls(app, ui, mask, comp, nodes.len(), [*feather, *grow, *density], shape),
        MaskShape::Radial { feather, .. } => {
            // the softness of the edge, as the inner ring on the photo shows it (both stay in step)
            let spec = RADIAL_FEATHER;
            let out = slider(ui, &spec, *feather, true, None);
            let base = shape.clone();
            apply_slider_out(app, &spec, out, |app, v| {
                let mut s = base.clone();
                if let MaskShape::Radial { feather, .. } = &mut s {
                    *feather = v.clamp(0.0, 100.0);
                }
                app.run("mask.update", json!({"id": mask, "component": comp, "shape": s}))
            });
        }
        MaskShape::ColorRange { samples, refine, areas } => {
            ui.horizontal(|ui| {
                // the picked colours, as swatches
                for (i, s) in samples.iter().enumerate() {
                    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                    ui.painter().rect_filled(r, 2.0, super::range_pick::oklab_color(*s));
                    ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
                    register(ui.ctx(), format!("colorSwatch:{comp}:{i}"), r);
                }
                if samples.is_empty() {
                    ui.label(egui::RichText::new(crate::i18n::tr("No colour picked")).color(t.text_dim));
                }
                let picking = app.ui.tool == "colorRange";
                if text_button(ui, &format!("colorPick{comp}"), crate::i18n::tr("Pick"), picking)
                    .on_hover_text(crate::i18n::tr(
                        "Click or drag over the photo to pick colours; ⇧ adds more (up to 5), ⌥-click removes one, drag a pin to move it",
                    ))
                    .clicked()
                {
                    app.ui.tool = if picking { String::new() } else { "colorRange".into() };
                }
            });
            let spec = COLOR_REFINE;
            let out = slider(ui, &spec, *refine, true, None);
            let samples = samples.clone();
            apply_slider_out(app, &spec, out, |app, v| {
                app.run(
                    "mask.update",
                    json!({"id": mask, "component": comp, "shape": MaskShape::ColorRange { samples: samples.clone(), refine: v, areas: areas.clone() }}),
                )
            });
        }
        _ => {}
    }
}

/// The right-click / "…" menu of one component of the selected mask.
fn component_row_menu(app: &mut LccApp, ui: &mut egui::Ui, mask: u32, k: usize, label: &str, count: usize) {
    let comp_data = app.session.active().and_then(|p| app.session.develop_of(p)).and_then(|d| {
        let m = d.masks.iter().find(|m| m.id == mask)?;
        let is_people = matches!(m.components.get(k).map(|c| &c.shape), Some(MaskShape::People { .. }));
        Some((m.uses_ai(), is_people))
    });
    if comp_data.is_some_and(|(_, is_people)| is_people) {
        let text = if app.ui.show_people_who {
            format!("✓ {}", crate::i18n::tr("Show Who & Roles"))
        } else {
            crate::i18n::tr("Show Who & Roles").to_string()
        };
        let b = ui.button(text);
        register(ui.ctx(), "maskMenu:toggleWho", b.rect);
        if b.clicked() {
            app.ui.show_people_who = !app.ui.show_people_who;
            ui.close();
        }
        ui.separator();
    }
    if comp_data.is_some_and(|(ai, _)| ai) {
        if ui.button(crate::i18n::tr("Update AI Mask")).clicked() {
            if let Err(e) = app.run("mask.updateAi", json!({"id": mask})) {
                app.ai_error(ui.ctx(), e, None);
            }
            ui.close();
        }
        ui.separator();
    }
    component_action(app, ui, mask, k, crate::i18n::tr("Invert"), json!({"action": "invert"}));
    component_action(app, ui, mask, k, &crate::i18n::tr_format!("Duplicate \"{label}\"", label = label), json!({"action": "duplicate"}));

    if k > 0 {
        crate::widgets::menu_button(ui, crate::i18n::tr("Mode"), |ui| {
            for (op, text) in [("add", "Add"), ("subtract", "Subtract"), ("intersect", "Intersect")] {
                component_action(app, ui, mask, k, crate::i18n::tr(text), json!({"action": "op", "op": op}));
            }
        });
    }
    crate::widgets::menu_button(ui, crate::i18n::tr("Intersect with"), |ui| component_menu(app, ui, "intersect"));
    crate::widgets::menu_button(ui, crate::i18n::tr("Subtract"), |ui| component_menu(app, ui, "subtract"));
    ui.separator();
    if ui.button(crate::i18n::tr("Rename…")).clicked() {
        let seed = app
            .session
            .active()
            .and_then(|id| app.session.develop_of(id))
            .and_then(|d| d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(k)).map(rename_seed));
        app.ui.renaming_component = Some((mask, k, seed.unwrap_or_default()));
        ui.close();
    }
    let del = if count == 1 {
        crate::i18n::tr_format!("Delete \"{label}\" (and the mask)", label = label)
    } else {
        crate::i18n::tr_format!("Delete \"{label}\"", label = label)
    };
    if ui.button(del).clicked() {
        delete_component(app, ui.ctx(), mask, k);
        ui.close();
    }
}

/// A menu item `text` of component `k` of `mask` that runs `mask.component` with `p` (its `action`, and `op`): the
/// component being edited follows a copy put in beside it ([`after_component_inserted`]).
fn component_action(app: &mut LccApp, ui: &mut egui::Ui, mask: u32, k: usize, text: &str, mut p: serde_json::Value) {
    if ui.button(text).clicked() {
        let duplicate = p.get("action").and_then(serde_json::Value::as_str) == Some("duplicate");
        crate::json_set(&mut p, "id", json!(mask));
        crate::json_set(&mut p, "component", json!(k));
        if app.run_reported(ui.ctx(), "mask.component", p).is_some() && duplicate {
            // (the copy sits right after the original)
            after_component_inserted(app, mask, k + 1);
        }
        ui.close();
    }
}

/// Where the component being edited is, once component `removed` of the same mask is gone: the one taken out hands it to
/// the one before it, a later one moves up a place, an earlier one is not touched.
pub(crate) fn index_after_removal(active: Option<usize>, removed: usize) -> Option<usize> {
    match active {
        Some(a) if a == removed => removed.checked_sub(1),
        Some(a) if a > removed => a.checked_sub(1),
        other => other,
    }
}

/// Where the component being edited is, once a component is put in at `at`: it moves down a place when the new one lands
/// at or before it.
pub(crate) fn index_after_insertion(active: Option<usize>, at: usize) -> Option<usize> {
    active.map(|a| if a >= at { a.saturating_add(1) } else { a })
}

/// What the Masks panel knows of the components of the mask being edited, from the last frame: (photo, mask, how many).
/// A change it did not make itself (an undo, a command from outside) is [`reconcile_component_index`]'s to put right.
fn note_components(app: &mut LccApp) {
    app.mask_landing.components = component_count(app);
}

fn component_count(app: &LccApp) -> Option<(u64, u32, usize)> {
    let photo = app.session.active()?;
    let mask = app.session.active_mask?;
    let d = app.session.develop_of(photo)?;
    let count = d.masks.iter().find(|m| m.id == mask)?.components.len();
    Some((photo.0, mask, count))
}

/// Component `i` of `mask` was taken out by this panel: the component being edited keeps pointing at the same one. (When it
/// was the last one the mask went with it: none is being edited.)
pub(crate) fn after_component_removed(app: &mut LccApp, mask: u32, i: usize) {
    if app.session.active_mask == Some(mask) {
        let gone = component_count(app).is_none_or(|(_, m, _)| m != mask);
        app.ui.active_mask_component = if gone { None } else { index_after_removal(app.ui.active_mask_component, i) };
    }
    note_components(app);
}

/// A component was put in at `at` of `mask` by this panel: the component being edited keeps pointing at the same one.
pub(crate) fn after_component_inserted(app: &mut LccApp, mask: u32, at: usize) {
    if app.session.active_mask == Some(mask) {
        app.ui.active_mask_component = index_after_insertion(app.ui.active_mask_component, at);
    }
    note_components(app);
}

/// Delete component `i` of `mask` (the mask with it, when it is the last one), and say so if the engine refuses. The
/// component being edited moves only when it went.
pub(crate) fn delete_component(app: &mut LccApp, ctx: &egui::Context, mask: u32, i: usize) {
    if app.run_reported(ctx, "mask.component", json!({"id": mask, "component": i, "action": "delete"})).is_some() {
        after_component_removed(app, mask, i);
    }
}

/// A change in the number of components of the mask being edited that this panel did not make (an undo or redo, a command
/// from a script or the control surface): a component gone clamps the index to the last one, a component added makes the
/// newest the one edited. Checked every frame, so the index never points past the end or at the wrong component.
pub(crate) fn reconcile_component_index(app: &mut LccApp) {
    let now = component_count(app);
    if let (Some((p, m, was)), Some((np, nm, count))) = (app.mask_landing.components, now)
        && (p, m) == (np, nm)
        && was != count
    {
        app.ui.active_mask_component = match (app.ui.active_mask_component, count) {
            (_, 0) => None,
            (_, c) if c > was => Some(c - 1),
            (Some(a), c) => Some(a.min(c - 1)),
            (None, _) => None,
        };
    }
    app.mask_landing.components = now;
}

/// Whether the model an AI mask needs is missing in a build that could use it (SAM 3, or the open
/// models chosen for Object or serving Describe): then the download is offered (with `then` to start afterwards) instead of starting an AI mask.
fn needs_model(app: &mut LccApp, kind: &str, op: &str) -> bool {
    let seg = &app.session.segmenter;
    if kind == "object" && seg.object_model_in_use() == "sam2" {
        // SAM 2.1 was chosen for Object masks: without it, the AI Models dialog offers it
        let missing = lcc_engine::segment::Segmenter::AVAILABLE && !seg.open_model_installed("sam2");
        if missing && app.ui.dialog.is_none() {
            app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "ai".into() });
        }
        return missing;
    }
    if kind == "prompt" && seg.models_root.is_some() && !seg.installed() && seg.remote_endpoint().is_none() {
        // without SAM 3, Describe runs on the open OWLv2 finder and SAM 2.1: the AI Models dialog
        // offers whichever is missing
        let missing = lcc_engine::segment::Segmenter::AVAILABLE && !seg.describe_needs().is_empty();
        if missing && app.ui.dialog.is_none() {
            app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "ai".into() });
        }
        return missing;
    }
    let missing = lcc_engine::segment::Segmenter::AVAILABLE && seg.remote_endpoint().is_none() && seg.dir.is_some() && !seg.installed();
    if missing {
        app.offer_sam_download(Some((kind, op)));
    }
    missing
}

/// A new mask (`op` `new`) or a component of the selected mask combined by `op` (add|subtract|intersect), of `kind`; `shape`
/// holds the shape's own parameters (a Describe mask's `text`). The one place the panel sends `mask.add` / `mask.addComponent`
/// for what the user is making, so the Object, Describe and plain kinds all start the same way.
pub(crate) fn add_component(app: &mut LccApp, kind: &str, op: &str, shape: serde_json::Value) -> Result<serde_json::Value, CommandError> {
    let mut p = serde_json::Map::new();
    p.insert("kind".into(), json!(kind));
    if op != "new" {
        p.insert("op".into(), json!(op));
    }
    if let serde_json::Value::Object(extra) = shape {
        p.extend(extra);
    }
    app.run_typed(if op == "new" { "mask.add" } else { "mask.addComponent" }, serde_json::Value::Object(p))
}

/// Make the last component of the selected mask (the one just added) the one edited on the photo.
pub(crate) fn select_last_component(app: &mut LccApp) {
    if let Some(d) = app.session.active().and_then(|id| app.session.develop_of(id))
        && let Some(m) = d.masks.iter().find(|m| Some(m.id) == app.session.active_mask)
    {
        app.ui.active_mask_component = Some(m.components.len().saturating_sub(1));
    }
}

/// Start an Object selection (SAM 3 clicks): a new mask, or a component of the selected one
/// combined by `op`; the photo is analyzed meanwhile (in the background).
pub(crate) fn start_object(app: &mut LccApp, ctx: &egui::Context, op: &str) {
    if needs_model(app, "object", op) {
        return;
    }
    if let Err(e) = begin_object(app, ctx, op, json!({})) {
        app.ai_error(ctx, e, Some(("object", op)));
    }
}

/// Start an Object mask once the model is there, for [`start_object`] and [`begin_ai`] (after the download): a new mask arms
/// the tool for the first click on the photo, as its tile does (no empty mask is made before it); a component is added to the
/// selected mask, becomes the one edited, and the tool waits for its clicks. `shape`: the component's own parameters (none from
/// the panel; a stored selection when a script gives one).
pub(crate) fn begin_object(app: &mut LccApp, ctx: &egui::Context, op: &str, shape: serde_json::Value) -> Result<serde_json::Value, CommandError> {
    let reply = if op == "new" {
        arm_new(app, "object")?
    } else {
        let reply = add_component(app, "object", op, shape)?;
        app.ui.tool = "object".into();
        select_last_component(app);
        reply
    };
    if let Some(hint) = arm_hint("object") {
        app.toast(ctx, hint);
    }
    Ok(reply)
}

/// Start an AI mask of `kind` (object|prompt) combined by `op` (new|add|subtract|intersect),
/// after the model was installed: the same start as the tile or menu that was clicked before the download.
pub(crate) fn begin_ai(app: &mut LccApp, kind: &str, op: &str) -> Result<serde_json::Value, String> {
    if !matches!(op, "new" | "add" | "subtract" | "intersect") {
        return Err(format!("begin_ai: `{op}` is not new|add|subtract|intersect"));
    }
    match kind {
        "object" => begin_object(app, &frame_ctx(app), op, json!({})).map_err(|e| e.message),
        "prompt" => {
            open_describe(app, op);
            Ok(serde_json::Value::Null)
        }
        other => Err(format!("begin_ai: `{other}` is not an AI mask kind (object|prompt)")),
    }
}

/// Open the Describe field (a new mask, or a component combined by `op`).
pub(crate) fn start_describe(app: &mut LccApp, op: &str) {
    if needs_model(app, "prompt", op) {
        return;
    }
    open_describe(app, op);
}

/// Open the Describe field for `op`, on the photo shown: it closes when another photo comes up ([`put_tools_away`]).
pub(crate) fn open_describe(app: &mut LccApp, op: &str) {
    app.ui.describe = Some((op.to_string(), String::new()));
    app.mask_landing.describe_for = app.session.active().map(|p| p.0);
}

/// The SAM model's download, `width` wide. The label is a percentage once the size is known and
/// just the model's name before, so the bar keeps its height and its accessible name.
pub(crate) fn sam_download_bar(ui: &mut egui::Ui, done: u64, total: u64, width: f32) -> egui::Response {
    let fraction = crate::progress::fraction_of(done, total);
    let label = match fraction {
        Some(f) => format!("SAM 3: {} %", crate::progress::percent(f)),
        None => "SAM 3".to_string(),
    };
    crate::progress::Progress::new(fraction).label(label).width(width).widget("maskSamProgress").show(ui)
}

/// Whether the segmenter has work (loading, analyzing, a request, a detail pass running or waiting
/// to start): nothing new starts then.
fn segmenter_working(analyzing: bool, busy: bool, detail_busy: bool, detail_due: bool) -> bool {
    analyzing || busy || detail_busy || detail_due
}

/// Enter in the Describe field is the Select button: it starts nothing while the segmenter works.
fn enter_submits(working: bool, lost_focus: bool, enter_pressed: bool) -> bool {
    !working && lost_focus && enter_pressed
}

/// The Describe field: type what to select ("sky", "the red car") and press Return.
fn describe_field(app: &mut LccApp, ui: &mut egui::Ui, new_mask: bool) {
    let Some((op, mut text)) = app.ui.describe.clone() else { return };
    // a new mask's field sits under the tiles; one that combines, under the selected mask
    if (op == "new") != new_mask {
        return;
    }
    ui.add_space(8.0);
    let prompt = match op.as_str() {
        "subtract" => "Describe what to leave out",
        "intersect" => "Describe what to keep",
        _ => "Describe what to select",
    };
    ui.label(crate::i18n::tr(prompt));
    let mut submit = false;
    // the (translated) Select button is placed first, at the right; the field takes what is left
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let seg = &app.session.segmenter;
        let working = segmenter_working(seg.analyzing(), seg.busy(), seg.detail_busy(), app.ui.detail_due.is_some());
        if crate::button::Button::new("Select").small().busy(working).widget("button:maskDescribeGo").show(ui).clicked() {
            submit = true;
        }
        let r = crate::text_field::TextField::singleline("maskDescribe", &mut text)
            .hint(crate::i18n::tr("e.g. sky · the red car · car, road"))
            .width(ui.available_width())
            .show(ui)
            .response;
        if !r.has_focus() && !r.lost_focus() && text.is_empty() {
            r.request_focus();
        }
        // Enter is the Select button: nothing starts while the segmenter is working
        if enter_submits(working, r.lost_focus(), ui.input(|i| i.key_pressed(egui::Key::Enter))) {
            submit = true;
        }
    });
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.describe = None;
        return;
    }
    app.ui.describe = Some((op.clone(), text.clone()));
    if submit && !text.trim().is_empty() {
        match add_component(app, "prompt", &op, json!({"text": text})) {
            // the mask appears when the model has found it (a detail pass follows)
            Ok(_) => app.ui.describe = None,
            Err(e) => app.ai_error(ui.ctx(), e, Some(("prompt", op.as_str()))),
        }
    }
}

/// Add / Subtract / Intersect with: every kind Create New Mask offers ([`offered`]), in its order, with its icon and its
/// menu words (OneSlips 1138a5edd; Background, People, Remembered and Color were missing). People and Remembered open
/// their picker, whose selection then combines with the selected mask; a Brush is not offered to Intersect.
pub(crate) fn component_menu(app: &mut LccApp, ui: &mut egui::Ui, op: &str) {
    let t = Tokens::get(ui.ctx());
    for k in offered() {
        // painting only adds or erases
        if !k.intersects && op == "intersect" {
            continue;
        }
        // the tile's icon before the name
        let b = ui.button(format!("      {}", crate::i18n::tr(k.menu)));
        paint(ui.painter(), Rect::from_center_size(pos2(b.rect.left() + 13.0, b.rect.center().y), vec2(14.0, 14.0)), k.icon, t.text_label);
        register(ui.ctx(), format!("maskComp:{op}:{}", k.id), b.rect);
        if b.clicked() {
            start_component(app, ui.ctx(), k.id, op);
        }
    }
}

/// A component of `kind` the selected mask combines by `op`: tools wait for the photo, pickers open, the rest is made
/// at once.
pub(crate) fn start_component(app: &mut LccApp, ctx: &egui::Context, kind: &str, op: &str) {
    let known = kind_of_id(kind);
    match known.map(|k| k.start) {
        _ if kind == "object" => return start_object(app, ctx, op),
        Some(Start::Describe) => return start_describe(app, op),
        Some(Start::Picker) => {
            // one picker at a time, its selection combined with the selected mask
            app.mask_pick_op = Some(op.to_string());
            app.ui.people_pick = (kind == "people").then(|| (Vec::new(), Vec::new()));
            app.ui.people_separate = false;
            app.ui.concept_pick = kind == "concept";
            return;
        }
        Some(Start::Tool) if kind == "brush" => {
            app.run_reported(ctx, "tool.brush", json!({"op": op}));
        }
        _ => {
            if let Err(e) = add_component(app, kind, op, json!({})) {
                return app.ai_error(ctx, e, None);
            }
            if let Some(k) = known.filter(|k| k.arms)
                && let Some(tool) = k.tool
            {
                app.ui.tool = tool.to_string();
            }
        }
    }
    select_last_component(app);
}

/// Auto Mask range: how different a pixel may be from the one under the brush and still take the
/// paint, −100 (tight) … 0 (Lightroom's limits, a double-click goes back) … 100 (wide). Each stroke
/// keeps the range it was painted with.
pub(crate) fn auto_range_slider(app: &mut LccApp, ui: &mut egui::Ui) {
    let out = slider(ui, &AUTO_RANGE, f64::from(app.ui.brush_auto_range), true, None);
    set_interface_value(app, ui.ctx(), &AUTO_RANGE, out);
}

/// What a slider of an interface value (a brush, the overlay: not part of the photo's edit) changed, sent through the one
/// command that sets them (`ui.setValue`, the control surfaces' and scripts' way too): nothing is written to the interface
/// state from here. `spec.id` is the value's target id; the slider's own reset and typed values land the same way.
pub(crate) fn set_interface_value(app: &mut LccApp, ctx: &egui::Context, spec: &ControlSpec, out: crate::widgets::SliderOut) {
    if let Some(v) = out.value.filter(|v| v.is_finite()) {
        app.run_reported(ctx, "ui.setValue", json!({"id": spec.id, "value": v}));
    }
}

fn brush_settings(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    // the eraser keeps its own settings: shown and changed while erasing (Erase picked, or ⌥ / Alt
    // held to switch modes)
    let erasing = app.ui.brush_erase != ui.input(|i| i.modifiers.alt);
    if let Some(lay) = look_rows::Lay::of(ui) {
        super::mask_look::brush_pair(app, ui, lay, erasing);
        return;
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 6, bottom: 0 }).show(ui, |ui| {
        // wraps at narrow panel widths (and long translations) rather than widening the panel
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Brush")).font(t.semibold(13.0)));
            if text_button(ui, "brushAdd", crate::i18n::tr("Add"), !erasing).clicked() {
                app.ui.brush_erase = false;
            }
            if text_button(ui, "brushErase", crate::i18n::tr("Erase"), erasing).clicked() {
                app.ui.brush_erase = true;
            }
            ui.add_space(8.0);
            // Lightroom's brush A / B: two presets, each with its own size, feather, flow, density
            for (slot, id, label) in [(0u8, "brushA", "A"), (1, "brushB", "B")] {
                if text_button(ui, id, label, app.ui.brush_slot == slot).clicked() && app.ui.brush_slot != slot {
                    app.run_reported(ui.ctx(), "brush.preset", json!({"slot": label.to_ascii_lowercase()}));
                }
            }
            // (no extra space before Done: a space that ends the row widens the panel past its minimum)
            if text_button(ui, "brushDone", crate::i18n::tr("Done"), false).clicked() {
                disarm(app);
            }
        });
        // painting and erasing each keep their own
        let mut auto = app.ui.brush_set(erasing).auto_mask;
        let check =
            ui.checkbox(&mut auto, crate::i18n::tr("Auto Mask")).on_hover_text(crate::i18n::tr("Paint only areas like the one under the brush"));
        register(ui.ctx(), "check:brushAutoMask", check.rect);
        if check.changed() {
            let s = app.ui.brush_set(erasing);
            app.ui.set_brush_set(erasing, BrushPreset { auto_mask: auto, ..s });
        }
    });
    // under Auto Mask, lined up with the brush's other sliders
    if app.ui.brush_set(erasing).auto_mask {
        auto_range_slider(app, ui);
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 0, bottom: 0 }).show(ui, |ui| {
        let mut pressure = app.ui.brush_pressure;
        if ui
            .checkbox(&mut pressure, crate::i18n::tr("Pen Pressure"))
            .on_hover_text(crate::i18n::tr("A pen's pressure sets the size and flow of the brush"))
            .changed()
        {
            app.ui.brush_pressure = pressure;
        }
    });
    for row in &BRUSH_SLIDERS {
        brush_row(app, ui, row, row.id, erasing);
    }
}

/// Brush slider `row` of the painting (`erase` false) or the eraser's settings, drawn under widget id `id` (the row's own,
/// or the name the new look's pair gives the half that is not in use). Its default is the brush preset's, what a double
/// click goes back to. The brush being shown is an interface value and goes through `ui.setValue`; the other half of the pair is
/// not one `ui.setValue` can name, so it is stored directly.
pub(crate) fn brush_row(app: &mut LccApp, ui: &mut egui::Ui, row: &BrushSlider, id: &'static str, erase: bool) {
    let spec = ControlSpec { id, ..brush_spec(row) };
    let out = slider(ui, &spec, (row.get)(&app.ui.brush_set(erase)), true, None);
    if id == row.id && erase == app.ui.brush_erasing() {
        set_interface_value(app, ui.ctx(), &spec, out);
    } else if let Some(v) = out.value.filter(|v| v.is_finite()) {
        let mut s = app.ui.brush_set(erase);
        (row.set)(&mut s, v as f32);
        app.ui.set_brush_set(erase, s);
    }
}

/// The control of brush slider `row`: its range from the table, its default from [`BrushPreset::default`].
pub(crate) fn brush_spec(row: &BrushSlider) -> ControlSpec {
    slider_spec(row.id, row.label, row.min, row.max, (row.get)(&BrushPreset::default()))
}

/// One of the brush's sliders: its id, label and range, and how it reads and writes the brush settings it shows (no row's
/// place in the table is a contract).
pub(crate) struct BrushSlider {
    pub(crate) id: &'static str,
    label: &'static str,
    min: f64,
    max: f64,
    get: fn(&BrushPreset) -> f64,
    set: fn(&mut BrushPreset, f32),
}

/// The brush's sliders. Size is Lightroom's 1..100; the others are percentages. What a saved stroke is held to
/// (`BrushStroke::keep_in_range`: Feather, Flow and Density 0..100) is checked against these by
/// `the_brush_and_refine_sliders_are_the_ranges_settings_keep`: Flow's slider starts at 1 (a brush that paints nothing is
/// not offered), while a stroke may hold 0 (a Lightroom import, a script), which paints nothing, so settings keep it.
pub(crate) const BRUSH_SIZE: BrushSlider = BrushSlider {
    id: "ui.brushSize",
    label: "Size",
    min: crate::state::BRUSH_SIZE_MIN as f64,
    max: crate::state::BRUSH_SIZE_MAX as f64,
    get: |b| f64::from(b.size),
    set: |b, v| b.size = v,
};
pub(crate) const BRUSH_FEATHER: BrushSlider =
    BrushSlider { id: "ui.brushFeather", label: "Feather", min: 0.0, max: 100.0, get: |b| f64::from(b.feather), set: |b, v| b.feather = v };
pub(crate) const BRUSH_FLOW: BrushSlider =
    BrushSlider { id: "ui.brushFlow", label: "Flow", min: 1.0, max: 100.0, get: |b| f64::from(b.flow), set: |b, v| b.flow = v };
pub(crate) const BRUSH_DENSITY: BrushSlider =
    BrushSlider { id: "ui.brushDensity", label: "Density", min: 0.0, max: 100.0, get: |b| f64::from(b.density), set: |b, v| b.density = v };
pub(crate) const BRUSH_SLIDERS: [BrushSlider; 4] = [BRUSH_SIZE, BRUSH_FEATHER, BRUSH_FLOW, BRUSH_DENSITY];

/// The new look's row of a mask: the fold, its picture, its name and the tails, painted as the look's list row. Returns
/// the answers the row's click needs: (the fold, the stale badge, the eye, the bin, minus, plus) as clicked.
#[allow(clippy::too_many_arguments)]
fn dense_mask_row(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    lay: look_rows::Lay,
    photo: PhotoId,
    d: &lcc_develop::DevelopSettings,
    m: &lcc_develop::Mask,
    r: Rect,
    resp: &egui::Response,
    sel: bool,
    collapsed: bool,
) -> (egui::Response, bool, bool, bool, bool, bool) {
    use crate::look::{self, Draw, Is, parts};
    let (s, g) = (lay.s, lay.s.grid);
    let painter = ui.painter().clone();
    let dd = Draw::new(&painter, s);
    let hovered = ui.rect_contains_pointer(r);
    let state = parts::state_of(resp, Is { selected: sel, enabled: true });
    let tex = crate::mask_thumbs::thumb(app, ui.ctx(), photo, d, m, Slot::Mask(m.id));
    let icon = m.components.first().map(|c| kind_label(&c.shape).1).unwrap_or(Icon::Mask);
    let border = if sel { s.ink } else { s.ink_dim };
    let picture = |p: &egui::Painter, rect: Rect| match &tex {
        Some(t) => crate::mask_thumbs::paint(p, rect, Some(t), border),
        None => paint(p, Rect::from_center_size(rect.center(), vec2(g.icon, g.icon)), icon, s.icon),
    };
    let shown = mask_title(m);
    let tails = [
        look::Tail { icon: if m.visible { Icon::Eye } else { Icon::EyeOff }, name: "The mask's effect on / off", on_hover: false },
        look::Tail { icon: Icon::Trash, name: "Delete Mask", on_hover: true },
        look::Tail { icon: Icon::Minus, name: "Subtract from this mask", on_hover: true },
        look::Tail { icon: Icon::Plus, name: "Add to this mask", on_hover: true },
    ];
    let row = look::Row { fold: Some(!collapsed), picture: Some(&picture), name: &shown, tail: &tails, quiet: !m.visible, ..look::Row::default() };
    dd.row(r, &row, state);
    // what the row's own icons hold while the row is chosen and the pointer is not on it
    let over = matches!(state, look::State::Hover | look::State::Pressed);
    if !over {
        for (i, icon) in [(2, Icon::Minus), (3, Icon::Plus)] {
            if sel {
                dd.icon(dd.tail_hit(r, i).center(), g.tick, icon, s.ink);
            }
        }
    }
    let room = r.width() - (g.margin + g.tick + g.step + g.thumb_w + g.step) - (g.margin + 4.0 * g.list_row);
    if dd.wide(&shown) > room {
        let _ = resp.clone().on_hover_text(&shown);
    }

    // the fold
    let chev_r = Rect::from_center_size(pos2(r.left() + g.margin + g.tick / 2.0, r.center().y), vec2(g.list_row, g.list_row));
    register(ui.ctx(), format!("maskCollapse:{}", m.id), chev_r);
    register(ui.ctx(), format!("button:maskCollapse:{}", m.id), chev_r);
    let chev_resp = ui.interact(chev_r, egui::Id::new(("maskCollapse", m.id)), Sense::click());
    if chev_resp.clicked() {
        app.ui.toggle_mask_branch(m.id, sel);
    }
    register(
        ui.ctx(),
        format!("maskThumb:{}", m.id),
        Rect::from_min_size(pos2(chev_r.right() + g.step, r.center().y - g.number_h / 2.0), vec2(g.thumb_w, g.number_h)),
    );
    register(
        ui.ctx(),
        format!("maskName:{}", m.id),
        Rect::from_min_max(
            pos2(r.left() + g.margin + g.tick + g.step + g.thumb_w + g.step + 2.0 * g.line, r.top()),
            pos2(r.right() - g.margin - 4.0 * g.list_row, r.bottom()),
        ),
    );

    // a stale AI mask (copied, synced, a preset's): an amber badge on its picture; click to update
    let thumb_right = r.left() + g.margin + g.tick + g.step + g.thumb_w;
    let badge_clicked = stale_ai_badge(app, ui, m, Rect::from_center_size(pos2(thumb_right - 1.0, r.top() + 5.0), vec2(8.0, 8.0)), 4.0, false);

    // the tails, from the right: the eye, the bin, minus and plus
    let tail = |ui: &mut egui::Ui, i: usize, key: (&str, u32), ids: &[String]| -> egui::Response {
        let rect = dd.tail_hit(r, i);
        for id in ids {
            register(ui.ctx(), id.clone(), rect);
        }
        ui.interact(rect, egui::Id::new(key), Sense::click())
    };
    let mut eye_clicked = false;
    let eye = tail(ui, 0, ("maskVisible", m.id), &[format!("maskVisible:{}", m.id)]);
    crate::widgets::announce_selected(&eye, crate::i18n::tr("Show mask"), m.visible);
    let eye = eye.on_hover_text(crate::i18n::tr("The mask's effect on / off"));
    if eye.clicked() {
        eye_clicked = true;
        app.run_reported(ui.ctx(), "mask.visible", json!({"id": m.id}));
    }
    let mut bin_clicked = false;
    if hovered {
        let ids = [format!("maskDeleteRow:{}", m.id), "button:maskDelete".to_string(), format!("button:maskDeleteRow:{}", m.id)];
        let bin = tail(ui, 1, ("maskDeleteRow", m.id), &ids);
        crate::widgets::announce(&bin, crate::i18n::tr("Delete Mask"));
        let bin = bin.on_hover_text(crate::i18n::tr("Delete Mask"));
        if bin.clicked() {
            bin_clicked = true;
            app.run_reported(ui.ctx(), "mask.delete", json!({"id": m.id}));
        }
    }
    let mut minus_clicked = false;
    let mut plus_clicked = false;
    if sel || hovered {
        for (i, op, word, key, icon) in
            [(2, "subtract", "Subtract from this mask", "maskMinus", Icon::Minus), (3, "add", "Add to this mask", "maskPlus", Icon::Plus)]
        {
            let ids = [format!("{key}:{}", m.id), format!("button:{key}:{}", m.id), format!("button:{key}{}", m.id)];
            let part = tail(ui, i, (key, m.id), &ids);
            crate::widgets::announce(&part, crate::i18n::tr(word));
            let part = part.on_hover_text(crate::i18n::tr(word));
            if part.hovered() {
                dd.icon(dd.tail_hit(r, i).center(), g.tick, icon, s.ink);
            }
            if part.clicked() {
                if i == 2 {
                    minus_clicked = true;
                } else {
                    plus_clicked = true;
                }
                if !sel {
                    app.run_reported(ui.ctx(), "mask.select", json!({"id": m.id}));
                }
                app.ui.collapsed_masks.remove(&m.id);
            }
            egui::Popup::menu(&part).show(|ui| component_menu(app, ui, op));
        }
    }
    (chev_resp, badge_clicked, eye_clicked, bin_clicked, minus_clicked, plus_clicked)
}

/// The new look's row of a mask's part: the sign and kind in its name ("Add Brush"), its picture, and its tails.
#[allow(clippy::too_many_arguments)]
fn dense_component_row(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    lay: look_rows::Lay,
    photo: PhotoId,
    cur_d: &lcc_develop::DevelopSettings,
    cur_m: &lcc_develop::Mask,
    i: usize,
    c: &lcc_develop::MaskComponent,
    label: &str,
    comp_sel: bool,
    hovered_row: &mut Option<u32>,
) -> (egui::Response, egui::Response, egui::Response, egui::Response) {
    use crate::look::{self, Draw, Is, parts};
    let (s, g) = (lay.s, lay.s.grid);
    let painter = ui.painter().clone();
    let dd = Draw::new(&painter, s);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.list_row), Sense::hover());
    let resp = ui.interact(r, egui::Id::new(("compRow", cur_m.id, i)), Sense::click());
    crate::widgets::announce_selected(&resp, label.to_string(), comp_sel);
    register(ui.ctx(), format!("component:{i}"), r);
    if ui.rect_contains_pointer(r) {
        *hovered_row = Some(cur_m.id);
    }
    let state = parts::state_of(&resp, Is { selected: comp_sel, enabled: true });
    let (_, icon) = kind_label(&c.shape);
    let alone = component_alone(c, cur_m.on_photo);
    let tex = crate::mask_thumbs::thumb(app, ui.ctx(), photo, cur_d, &alone, Slot::Component(cur_m.id, i));
    let border = if comp_sel { s.ink } else { s.ink_dim };
    let picture = |p: &egui::Painter, rect: Rect| match &tex {
        Some(t) => crate::mask_thumbs::paint(p, rect, Some(t), border),
        None => paint(p, Rect::from_center_size(rect.center(), vec2(g.icon, g.icon)), icon, s.icon),
    };
    let sign = component_op_word(i, c.op).map_or(String::new(), |word| crate::i18n::tr(word).to_string() + " ");
    let text = format!("{sign}{label}{}", if c.invert { crate::i18n::tr(" (inverted)") } else { "" });
    let tails = [
        look::Tail { icon: Icon::More, name: "Component options", on_hover: true },
        look::Tail { icon: Icon::Trash, name: "Delete component", on_hover: true },
        look::Tail { icon: Icon::MaskInvert, name: "Invert", on_hover: true },
    ];
    let row = look::Row { depth: 1, picture: Some(&picture), name: &text, tail: &tails, ..look::Row::default() };
    dd.row(r, &row, state);
    let over = matches!(state, look::State::Hover | look::State::Pressed);
    for (k, icon) in [(0, Icon::More), (1, Icon::Trash), (2, Icon::MaskInvert)] {
        // chosen rows keep their tails; an inverted part keeps its mark
        if !over && (comp_sel || (k == 2 && c.invert)) {
            dd.icon(dd.tail_hit(r, k).center(), g.tick, icon, s.ink);
        }
    }
    let hit = |ui: &mut egui::Ui, k: usize, key: &str, ids: &[String], name: &str| -> egui::Response {
        let rect = dd.tail_hit(r, k);
        for id in ids {
            register(ui.ctx(), id.clone(), rect);
        }
        ui.interact(rect, egui::Id::new((key, cur_m.id, i)), Sense::click()).on_hover_text(crate::i18n::tr(name))
    };
    let comp_inv = hit(ui, 2, "componentInvert", &[format!("componentInvert:{i}"), format!("button:componentInvert:{i}")], "Invert");
    crate::widgets::announce_selected(&comp_inv, crate::i18n::tr("Invert"), c.invert);
    if comp_inv.clicked() {
        app.run_reported(ui.ctx(), "mask.component", json!({"id": cur_m.id, "component": i, "action": "invert"}));
    }
    let comp_bin = hit(
        ui,
        1,
        "componentDelete",
        &[format!("componentDelete:{i}"), format!("button:componentDelete:{i}"), format!("button:componentDelete{i}")],
        "Delete component",
    );
    crate::widgets::announce(&comp_bin, crate::i18n::tr("Delete component"));
    if comp_bin.clicked() {
        delete_component(app, ui.ctx(), cur_m.id, i);
    }
    let more = hit(ui, 0, "componentMenu", &[format!("button:componentMenu{i}"), format!("button:componentMenu:{i}")], "Component options");
    egui::Popup::menu(&more).show(|ui| component_row_menu(app, ui, cur_m.id, i, label, cur_m.components.len()));
    // tell the caller about the row's picture size for its own tests
    register(
        ui.ctx(),
        format!("componentThumb:{i}"),
        Rect::from_min_size(pos2(r.left() + g.margin + g.gutter + g.tick + g.step, r.center().y - g.number_h / 2.0), vec2(g.thumb_w, g.number_h)),
    );
    (resp, comp_bin, comp_inv, more)
}

/// A masks-panel icon button named `label` (translated; also its hover text), addressable as
/// `button:{id}` like the text button it replaced, and `icon:{id}`.
fn mask_icon(ui: &mut egui::Ui, id: &str, icon: Icon, label: &str, active: bool) -> egui::Response {
    let name = crate::i18n::tr(label);
    let r = crate::widgets::icon_button_named(ui, id, icon, vec2(32.0, 28.0), active, true, name, name);
    crate::widgets::register(ui.ctx(), format!("button:{id}"), r.rect);
    r
}

/// The on-photo tools that belong to Masking (armed from its panel or a shortcut). Colour Range's
/// eyedropper is not one: it also samples from Edit.
fn object_settings(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 6, bottom: 6 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Object Selection")).font(t.semibold(13.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, "objectDone", crate::i18n::tr("Done"), false).clicked() {
                    disarm(app);
                }
            });
        });
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(crate::i18n::tr("Click an object on the photo to select it · ⌥-click leaves a part out"))
                .font(t.font(11.5))
                .color(t.text_dim),
        );
    });
}

/// The hint a tile that arms its tool shows (the first click on the photo makes the mask).
pub(crate) fn arm_hint(kind: &str) -> Option<String> {
    Some(
        match kind {
            "colorRange" => crate::i18n::tr("Click the photo to pick a colour · ⇧-click adds more"),
            "object" => crate::i18n::tr("Click the object to select it · ⌥-click leaves a part out"),
            // armed: the first click (Path) or trace (Lasso) on the photo makes the mask
            "path" => crate::i18n::tr("Click to place points · drag to pull out a curve · ⌥-drag a handle to bend one side"),
            "lasso" => crate::i18n::tr("Drag round what to select; the outline closes when you let go"),
            // a Luminance Range picks the tones where the first click makes the mask
            "luminanceRange" => crate::i18n::tr("Click the photo to pick the tones · drag over an area for its range"),
            // (no depth model: the AI Models settings offer its download)
            "depthRange" => crate::i18n::tr("Click the photo to make a Depth Range mask"),
            _ => return None,
        }
        .to_string(),
    )
}

/// What a Create New Mask tile of `kind` does when clicked (also Tools ▸ Create New Mask ▸ Select People / Color Range /
/// Luminance Range), as the kind's [`Start`] says: arm the tool for the first click on the photo, open the picker or the field
/// under the tiles, run the kind's tool command, or make the mask.
pub(crate) fn start_new(app: &mut LccApp, ctx: &egui::Context, kind: &str) {
    // (a kind this table does not know is left to the engine, which refuses it)
    let start = kind_of_id(kind).map_or(Start::Add, |k| k.start);
    match start {
        Start::Arm => {
            if kind == "object" && needs_model(app, "object", "new") {
                return;
            }
            match arm_new(app, kind) {
                Ok(_) => {
                    if let Some(hint) = arm_hint(kind) {
                        app.toast(ctx, hint);
                    }
                }
                Err(e) => app.toast_error(ctx, e),
            }
        }
        Start::Describe => start_describe(app, "new"),
        // a picker under the tiles: who and which parts, or which object
        Start::Picker => {
            let people = kind == "people";
            app.ui.concept_pick = !people;
            app.mask_pick_op = None;
            app.ui.people_pick = people.then(|| (Vec::new(), Vec::new()));
            app.ui.people_separate = false;
        }
        Start::Tool => {
            app.run_reported(ctx, &format!("tool.{kind}"), json!({"new": true}));
        }
        Start::Add => {
            app.run_reported(ctx, "mask.add", json!({"kind": kind}));
        }
    }
}

/// Arm mask tool `kind` (every kind whose [`Start`] is [`Start::Arm`]) for a new mask: no mask is selected, and the
/// first stroke or drag on the photo makes the mask (one masking mode at a time: a selected mask
/// and a tool waiting for a new one are never at once).
pub(crate) fn arm_new(app: &mut LccApp, kind: &str) -> Result<serde_json::Value, String> {
    let photo = app.session.active().ok_or_else(|| format!("tool.{kind}: no photo"))?;
    app.mask_landing.own = None;
    cancel_mask_gestures(app);
    app.run("mask.select", json!({"id": null}))?;
    app.ui.active_mask_component = None;
    app.ui.mask_new = Some((photo.0, kind.into()));
    app.ui.mask_drawing = None;
    app.ui.tool = kind.into();
    app.ui.tool_photo = Some(photo.0);
    app.ui.right = crate::state::RightPanel::Masking;
    app.ui.view = crate::state::ViewMode::Detail;
    Ok(json!({"armed": kind}))
}

/// A brush armed to make a mask with a name and settings of its own (the Modern layout's Dodge and Burn). They go with
/// the stroke that makes it; `Session::mask_next` is left alone.
pub(crate) struct OwnMask {
    photo: u64,
    name: &'static str,
    values: serde_json::Value,
}

/// Arm the brush to paint a new mask called `name` with the settings `values`. Nothing is made until the first stroke.
pub(crate) fn arm_own_mask(app: &mut LccApp, name: &'static str, values: serde_json::Value) -> Result<(), String> {
    arm_new(app, "brush")?;
    app.ui.brush_erase = false;
    let photo = app.session.active().ok_or("tool.brush: no photo")?.0;
    app.mask_landing.own = Some(OwnMask { photo, name, values });
    Ok(())
}

/// The name and settings for the mask the next stroke makes; none when it paints into a mask there is. (After an undo of
/// the first stroke the selection names no mask, so the next stroke makes one with them again.)
pub(crate) fn own_mask(app: &LccApp) -> Option<(&'static str, &serde_json::Value)> {
    let makes = app.ui.mask_new.is_some() || app.session.selected_mask_adjust().is_none();
    app.mask_landing.own.as_ref().filter(|_| makes).map(|own| (own.name, &own.values))
}

/// Put away a brush from [`arm_own_mask`], and the tool with it when it has made nothing.
pub(crate) fn drop_own_mask(app: &mut LccApp) {
    if app.mask_landing.own.take().is_some() && app.ui.mask_new.is_some() {
        disarm(app);
    }
}

/// Each frame: such a brush lasts while its own card is open with the brush in hand.
fn settle_own_mask(app: &mut LccApp) {
    let Some(own) = &app.mask_landing.own else { return };
    let here = app.session.active().is_some_and(|p| p.0 == own.photo)
        && app.ui.right == crate::state::RightPanel::Masking
        && app.ui.view == crate::state::ViewMode::Detail
        && app.ui.tool == "brush"
        && app.ui.modern.group.is_some_and(|g| g.label() == own.name);
    if !here {
        app.mask_landing.own = None;
    }
}

/// The context of the frame in the making, for the panel code that runs outside a `Ui` (the app keeps the last one): where a
/// failure's toast is shown from.
pub(crate) fn frame_ctx(app: &LccApp) -> egui::Context {
    app.tasks.repaint.clone().unwrap_or_default()
}

/// End what a mask tool has in hand: a brush stroke, a handle or pin drag, a gradient being drawn (its undo step
/// closed) and a range pick's area. A tool key, Esc, another panel or another photo leaves none of it behind.
pub(crate) fn cancel_mask_gestures(app: &mut LccApp) {
    use crate::panels::detail::Gesture;
    app.cancel_brush_gesture();
    let handle = matches!(app.gesture, Some(Gesture::MaskHandle { .. }));
    if handle || matches!(app.gesture, Some(Gesture::RangeArea { .. } | Gesture::ColorPin { .. })) {
        app.gesture = None;
    }
    let drawing = app.ui.mask_drawing.take().is_some();
    if (handle || drawing) && app.session.interaction.is_some() {
        app.run_reported(&frame_ctx(app), "develop.endInteraction", json!({}));
    }
}

/// Put every mask tool away: the tool on the photo and a tool waiting for a new mask.
pub(crate) fn disarm(app: &mut LccApp) {
    cancel_mask_gestures(app);
    if is_mask_tool(&app.ui.tool) {
        app.ui.tool.clear();
    }
    app.ui.mask_new = None;
    app.ui.mask_drawing = None;
}

/// `p.id` as a mask id, as the engine's commands read it: absent or null is none (the selected mask); anything but a whole,
/// non-negative number that fits a mask id (a string, `-1`, `2^32 + 3`, which a cast would have made mask 3) is an error.
pub(crate) fn mask_id_param(p: &serde_json::Value, c: &str) -> Result<Option<u32>, String> {
    match p.get("id") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("{c}: `id` must be a mask id (a non-negative integer), got {v}")),
    }
}

/// `mask.editComponent {id, component}`: make component `k` of mask `mid` the one edited on the
/// photo. The mask is selected and any tool waiting for a new mask put away; a Brush component
/// arms the brush on it (strokes add to it, erasing takes from it, by its own Add or Subtract),
/// any other kind puts the brush away so its handles take the drags.
pub(crate) fn edit_component(app: &mut LccApp, p: &serde_json::Value) -> Result<serde_json::Value, String> {
    let c = "mask.editComponent";
    let photo = app.session.active().ok_or_else(|| format!("{c}: no photo"))?;
    let mid = mask_id_param(p, c)?.or(app.session.active_mask);
    let mid = mid.ok_or_else(|| format!("{c}: no mask selected"))?;
    let k = p
        .get("component")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| format!("{c}: `component` must be a component index"))?;
    let d = app.session.develop_of(photo).unwrap_or_default();
    let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| format!("{c}: no mask {mid}"))?;
    let shape = &m.components.get(k).ok_or_else(|| format!("{c}: mask {mid} has no component {k}"))?.shape;
    let brush = matches!(shape, MaskShape::Brush { .. });
    app.cancel_brush_gesture();
    disarm(app);
    if app.session.active_mask != Some(mid) {
        app.run("mask.select", json!({"id": mid}))?;
    }
    app.ui.active_mask_component = Some(k);
    // the component's own tool on the photo (its handles, eyedropper or clicks)
    if let Some(tool) = kind_of_shape(shape).tool {
        app.ui.right = crate::state::RightPanel::Masking;
        app.ui.tool = tool.into();
        app.ui.tool_photo = Some(photo.0);
    }
    if brush {
        app.ui.brush_erase = false;
    }
    Ok(json!({"mask": mid, "component": k, "brush": brush}))
}

/// The Point Color sample being edited is the first of whichever mask is selected now: another mask (or photo) starts at its first
/// sample, as a mask with fewer samples would otherwise clamp to its last.
fn reset_point_color_sample(app: &mut LccApp, photo: Option<u64>) {
    let now = photo.zip(app.session.active_mask);
    if app.mask_landing.point_color_for != now {
        app.mask_landing.point_color_for = now;
        app.ui.mask_point_color = 0;
    }
}

/// Leaving Masking or the loupe puts its tools away, checked once a frame whatever path left it:
/// coming back never finds the brush armed (it hid the overlay elsewhere and made pin drags paint).
/// One masking mode at a time: another photo puts the tools away, and so does a mask selected
/// (its row, pin or a command) while a tool waits for a new mask.
pub(crate) fn put_tools_away(app: &mut LccApp) {
    sync_reset_new(app);
    reconcile_component_index(app);
    let photo = app.session.active().map(|p| p.0);
    reset_point_color_sample(app, photo);
    let left = app.ui.right != crate::state::RightPanel::Masking || app.ui.view != crate::state::ViewMode::Detail;
    let armed = is_mask_tool(&app.ui.tool) || app.ui.mask_new.is_some();
    let carried = carry_component(app, photo);
    let other_photo = app.ui.tool_photo.is_some() && app.ui.tool_photo != photo && !carried;
    let picked = app.ui.mask_new.is_some() && app.session.active_mask.is_some() && app.ui.mask_drawing.is_none();
    // a drag in hand does not outlive the Masking panel; nor does a half-typed Describe (its field keeps the keyboard).
    // The Lens Blur brush paints from the Edit panel, so its stroke stays.
    if left && !crate::menus::lens_blur_brush_in_hand(app) {
        cancel_mask_gestures(app);
    }
    // (a field opened another way, a script's, is taken to belong to the photo shown when it is first seen)
    match (app.ui.describe.is_some(), app.mask_landing.describe_for) {
        (false, _) => app.mask_landing.describe_for = None,
        (true, None) => app.mask_landing.describe_for = photo,
        (true, Some(opened_on)) if Some(opened_on) != photo => {
            app.ui.describe = None;
            app.mask_landing.describe_for = None;
        }
        (true, Some(_)) => {}
    }
    if left || other_photo {
        app.ui.describe = None;
    }
    if armed && (left || other_photo || picked) {
        app.cancel_brush_gesture();
        disarm(app);
    }
    if is_mask_tool(&app.ui.tool) {
        if app.ui.tool_photo.is_none() || carried {
            app.ui.tool_photo = photo;
        }
    } else {
        app.ui.tool_photo = None;
    }
    app.ui.mask_held = photo.zip(app.session.active_mask).map(|(p, m)| (p, m, app.ui.active_mask_component));
    // a detail pass waiting for a mask belongs to the photo it was asked on, whichever path changed the photo
    match (app.ui.detail_due.is_some(), app.ui.detail_due_photo) {
        (false, _) => app.ui.detail_due_photo = None,
        (true, None) => app.ui.detail_due_photo = photo,
        (true, Some(p)) if Some(p) != photo => {
            app.ui.detail_due = None;
            app.ui.detail_due_photo = None;
        }
        (true, Some(_)) => {}
    }
    keep_selection(app);
    settle_own_mask(app);
}

/// What Masks remembers of the masks picked in this visit (OneSlips 0d9d4fb7d, test notes 2026-10-25 notes 8 and 9;
/// entering Masks no longer lands on a mask: nothing is selected until the user picks one on the photo).
#[derive(Default)]
pub(crate) struct Landing {
    /// The mask selected last on each photo, this session.
    memory: std::collections::HashMap<u64, u32>,
    /// The photo on show and whether Masks was open, last frame: a change is "entering Masks".
    seen: Option<(Option<u64>, bool)>,
    /// The mask selected when a tool was armed for a new one (photo, mask).
    before_arm: Option<(u64, Option<u32>)>,
    /// The mask being edited and how many components it had at the last frame (photo, mask, count).
    components: Option<(u64, u32, usize)>,
    /// The mask (photo, mask) whose Point Color sample `UiState::mask_point_color` counts in.
    point_color_for: Option<(u64, u32)>,
    /// The photo the Describe field was opened on: another photo closes it.
    describe_for: Option<u64>,
    /// A brush armed for a mask with its own name and settings ([`arm_own_mask`]).
    own: Option<OwnMask>,
}

/// Which mask Masks has selected, worked out every frame:
///
/// - entering Masks, or another photo while in Masks, selects nothing: a mask the engine carried over from the photo
///   before is put away (the Brush painting on across photos keeps its mask). A mask the user picked on this photo
///   earlier in the same visit (until Masks is left) is selected again;
/// - a tool armed for a new mask deselects the selected one ([`arm_new`]); put away without making a mask (Esc, the
///   tile again) the one selected before is selected again.
pub(crate) fn keep_selection(app: &mut LccApp) {
    let photo = app.session.active().map(|p| p.0);
    let in_masks = app.ui.right == crate::state::RightPanel::Masking && app.ui.view == crate::state::ViewMode::Detail;
    let d = app.session.active().and_then(|id| app.session.develop_of(id)).unwrap_or_default();
    let has = |id: u32| d.masks.iter().any(|m| m.id == id);
    let armed = app.ui.mask_new.is_some();
    if armed {
        if app.mask_landing.before_arm.is_none_or(|(q, _)| Some(q) != photo) {
            let before = app.mask_landing.memory.get(&photo.unwrap_or_default()).copied();
            app.mask_landing.before_arm = photo.map(|p| (p, app.session.active_mask.or(before)));
        }
    } else if let Some((p, before)) = app.mask_landing.before_arm.take()
        && app.session.active_mask.is_none()
        && photo == Some(p)
        && let Some(id) = before.filter(|id| has(*id))
    {
        // put away without making a mask: the one selected before
        app.run_reported(&frame_ctx(app), "mask.select", json!({"id": id}));
    }
    let seen = (photo, in_masks);
    let entered = in_masks && app.mask_landing.seen != Some(seen);
    app.mask_landing.seen = Some(seen);
    // a visit to Masks ends when it is left: what was picked in it is forgotten
    if !in_masks {
        app.mask_landing.memory.clear();
    }
    let Some(p) = photo.filter(|_| in_masks) else { return };
    if entered && !armed {
        // Nothing is selected on entering Masks or on another photo, unless the user picked a mask on this photo in this
        // visit. A mask that came selected (the engine carries the linked copy of the one selected on the photo before;
        // a mask left selected) is put away, unless the Brush is painting on across photos.
        let picked = app.mask_landing.memory.get(&p).copied().filter(|id| has(*id));
        let brush_carried = app.ui.tool == "brush" && app.ui.mask_new.is_none();
        match (app.session.active_mask.filter(|id| has(*id)), picked) {
            // (the Brush painting on across photos keeps the linked copy it was carried to)
            (Some(_), _) if brush_carried => {}
            (current, Some(id)) => {
                if current != Some(id) {
                    app.run_reported(&frame_ctx(app), "mask.select", json!({"id": id}));
                }
            }
            (Some(_), None) => {
                app.run_reported(&frame_ctx(app), "mask.select", json!({"id": null}));
            }
            _ => {}
        }
    }
    if let Some(id) = app.session.active_mask.filter(|id| has(*id)) {
        app.mask_landing.memory.insert(p, id);
    }
}

/// Keep "Reset settings on new mask" in the saved UI settings. The engine's value (`Session::mask_reset_new`, which the panel reads
/// and `mask.next {resetNew}` sets, from any surface) is the one owner: the saved choice goes to it once, when the settings are
/// taken up (the first frame, or a new `UiState`, whose `mask_reset_seen` starts empty), and from then on the saved copy follows it.
fn sync_reset_new(app: &mut LccApp) {
    if app.ui.mask_reset_seen.is_none() {
        app.session.mask_reset_new = app.ui.mask_reset_new;
    }
    app.ui.mask_reset_new = app.session.mask_reset_new;
    app.ui.mask_reset_seen = Some(app.session.mask_reset_new);
}

/// Another photo with a mask selected: the engine selected its linked copy there (or none). The
/// component edited on the photo before stays the one edited when the copy has one of the same
/// kind at that place; otherwise none is. Returns whether a brush armed on it stays armed.
fn carry_component(app: &mut LccApp, photo: Option<u64>) -> bool {
    let Some((q, old_mid, comp)) = app.ui.mask_held else { return false };
    let Some(p) = photo.filter(|p| *p != q) else { return false };
    let Some(k) = comp else { return false };
    let kind_of = |pid: u64, mid: u32| {
        app.session
            .develop_of(PhotoId(pid))
            .and_then(|d| d.masks.iter().find(|m| m.id == mid).and_then(|m| m.components.get(k).map(|c| std::mem::discriminant(&c.shape))))
    };
    let before = kind_of(q, old_mid);
    let now = app.session.active_mask.and_then(|mid| kind_of(p, mid));
    if before.is_none() || before != now {
        app.ui.active_mask_component = None;
        return false;
    }
    app.ui.active_mask_component = Some(k);
    let brush = app.session.develop_of(PhotoId(p)).is_some_and(|d| {
        d.masks
            .iter()
            .any(|m| Some(m.id) == app.session.active_mask && m.components.get(k).is_some_and(|c| matches!(c.shape, MaskShape::Brush { .. })))
    });
    brush && app.ui.tool == "brush" && app.ui.mask_new.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    // issue #1145: Settings ▸ Expanded sliders off keeps the mask Hue to Lightroom's range
    #[test]
    fn expanded_sliders_widen_only_the_mask_hue() {
        let hue = LOCAL.iter().find(|s| s.id == "hue").unwrap();
        let off = local_spec(hue, false);
        assert!(off.max < 40.0 && off.min > -40.0 && off.max > 30.0, "{off:?}");
        let on = local_spec(hue, true);
        assert_eq!((on.min, on.max), (-180.0, 180.0));
        for s in LOCAL.iter().filter(|s| s.id != "hue") {
            let n = local_spec(s, false);
            assert_eq!((n.min, n.max), (s.min, s.max), "{}", s.id);
        }
    }

    /// The Mask panel's slider ranges and what `LocalAdjustments::clamped` keeps are one range: a value the slider can
    /// reach at either end is kept as it is, and one just past it is held to it (a slider that offered more than is
    /// kept would be a control that quietly stops short; one that offered less would be a limit nobody reaches).
    #[test]
    fn the_mask_sliders_ranges_are_the_ranges_clamped_keeps() {
        use crate::panels::{lens_blur::MASK_LENS_BLUR, mask_recolor::amount_range_specs};
        let mut specs: Vec<(ControlSpec, &str)> = LOCAL.iter().map(|s| (*s, s.id)).collect();
        specs.extend(TINT.iter().map(|s| (*s, s.id)));
        for zone in GradeZone::ALL {
            specs.extend(grade_specs(zone).into_iter().map(|s| (s, s.id)));
        }
        specs.extend(MASK_LENS_BLUR.iter().map(|s| (*s, s.id)));
        specs.extend(amount_range_specs());
        // every slider the panel draws is range-checked (no count to bump when one is added): each section's slider is in `specs`
        for id in GROUPS.iter().flat_map(|(_, _, ids)| ids.iter()) {
            assert!(specs.iter().any(|(s, _)| s.id == *id), "{id} is drawn in a section but its range is not checked");
        }
        let kept = |field: &str, v: f64| {
            let mut j = serde_json::to_value(LocalAdjustments::default()).unwrap();
            j[field] = serde_json::json!(v);
            let a: LocalAdjustments = serde_json::from_value(j).unwrap();
            serde_json::to_value(a.clamped()).unwrap()[field].as_f64().unwrap_or(0.0)
        };
        for (s, field) in specs {
            assert_eq!(kept(field, s.min), s.min, "{field}: the slider's minimum is kept");
            assert_eq!(kept(field, s.max), s.max, "{field}: the slider's maximum is kept");
            // (a zero minimum is held to itself and not written to the JSON, so it reads back as 0 either way)
            assert_eq!(kept(field, s.min - 1.0), s.min, "{field}: just below the minimum is held to it");
            assert_eq!(kept(field, s.max + 1.0), s.max, "{field}: just above the maximum is held to it");
        }
    }

    /// Each brush slider reads and writes its own field of the brush settings, whatever its place in the table: a value
    /// written through one row is read back by that row and by no other, and changes no other field.
    #[test]
    fn each_brush_slider_reads_and_writes_its_own_field() {
        let base = BrushPreset { size: 11.0, feather: 22.0, flow: 33.0, density: 44.0, auto_mask: false };
        let expected = [("ui.brushSize", 11.0), ("ui.brushFeather", 22.0), ("ui.brushFlow", 33.0), ("ui.brushDensity", 44.0)];
        assert_eq!(BRUSH_SLIDERS.len(), expected.len());
        for row in &BRUSH_SLIDERS {
            let want = expected.iter().find(|e| e.0 == row.id).unwrap_or_else(|| panic!("{}", row.id)).1;
            assert_eq!((row.get)(&base), want, "{}: reads its own field", row.id);
            let mut written = base;
            (row.set)(&mut written, 77.0);
            assert_eq!((row.get)(&written), 77.0, "{}: reads back what it wrote", row.id);
            for other in BRUSH_SLIDERS.iter().filter(|o| o.id != row.id) {
                assert_eq!((other.get)(&written), (other.get)(&base), "{} changed {}", row.id, other.id);
            }
        }
    }

    /// The brush sliders and the Refine Edges / Feather sliders are inside what a settings document is held to when it
    /// arrives as JSON, and reach its ends: a value the slider can reach is kept as it is, one past the slider's top is held to it
    /// (a slider widened without the range check would be a control that quietly stops short on the next load). The brush's
    /// Size is stored as the core's fraction of the photo's long edge: at Fit, Size 1..100 is `size_to_core`, far inside 0..2.
    #[test]
    fn the_brush_and_refine_sliders_are_the_ranges_settings_keep() {
        use lcc_develop::{BrushStroke, DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, brush_model::size_to_core};
        let kept_stroke = |f: &dyn Fn(&mut BrushStroke)| {
            let mut stroke = BrushStroke::default();
            f(&mut stroke);
            let mask = Mask {
                components: vec![MaskComponent {
                    anchor: None,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke] },
                }],
                ..Default::default()
            };
            let kept = DevelopSettings::default().merged(&DevelopSettings { masks: vec![mask], ..Default::default() }.to_json()).unwrap();
            match &kept.masks[0].components[0].shape {
                MaskShape::Brush { strokes } => strokes[0].clone(),
                other => panic!("{other:?}"),
            }
        };
        // (what a stroke is held to: 0..100 for each; a slider may cover less of it, never more)
        let held_range = (0.0, 100.0);
        let fields: [(&str, fn(&mut BrushStroke) -> &mut f64); 3] =
            [("ui.brushFeather", |s| &mut s.feather), ("ui.brushFlow", |s| &mut s.flow), ("ui.brushDensity", |s| &mut s.density)];
        for (id, field) in fields {
            let row = BRUSH_SLIDERS.iter().find(|s| s.id == id).unwrap();
            let (min, max) = (row.min, row.max);
            let held = |v: f64| *field(&mut kept_stroke(&|s| *field(s) = v));
            assert!(min >= held_range.0 && max <= held_range.1, "{id}: the slider {min}..{max} is inside what settings keep");
            assert_eq!(held(min), min, "{id}: the slider's minimum is kept");
            assert_eq!(held(max), max, "{id}: the slider's maximum is kept");
            assert_eq!(held(max + 1.0), max, "{id}: past the slider's maximum is held to it");
            // below the minimum: held to the ends of what settings keep (a slider whose own minimum is above it, Flow's 1,
            // leaves 0 to a stroke that holds it)
            assert_eq!(held(min - 1.0), (min - 1.0).max(held_range.0), "{id}: just below the slider's minimum");
            assert_eq!(held(held_range.0), held_range.0, "{id}: the lowest value settings keep");
            assert_eq!(held(held_range.0 - 1.0), held_range.0, "{id}: below it is held to it");
        }
        // Size: the stored fraction for the smallest and the largest Size is kept as it is
        let size = BRUSH_SLIDERS.iter().find(|s| s.id == "ui.brushSize").unwrap();
        let (size_min, size_max) = (size.min, size.max);
        for size in [size_min, size_max] {
            let fraction = size_to_core(size);
            assert!(fraction > 0.0 && fraction < 2.0, "Size {size} is {fraction} of the long edge");
            assert_eq!(kept_stroke(&|s| s.size = fraction).size, fraction, "Size {size}");
        }
        // Refine Edges and Feather of the mask
        let spec = REFINE_EDGES;
        for (value, want) in [(spec.min, spec.min), (spec.max, spec.max), (spec.max + 1.0, spec.max), (spec.min - 1.0, spec.min)] {
            let mask = Mask { refine: value, feather: value, ..Default::default() };
            let kept = DevelopSettings::default().merged(&DevelopSettings { masks: vec![mask], ..Default::default() }.to_json()).unwrap();
            assert_eq!((kept.masks[0].refine, kept.masks[0].feather), (want, want), "{value}");
        }
    }

    /// #203: where the Create New Mask grid changes its columns and its label size, at, just below and just above each limit
    /// (the grid is four tiles from 48 points up, a tile's text with its padding must fit it, and a tile grows for a long label).
    #[test]
    fn the_create_new_mask_grid_changes_columns_at_its_limits() {
        // a label whose width is `big` at 10.5 pt and `small` at 9.5 pt
        let label = |big: f32, small: f32| move |size: f32| if size > 10.0 { big } else { small };
        // four tiles need room(4) >= 48: width 210 is 48 each ((210 - 3 gaps of 6) / 4), a little less is 47 and drops to three
        assert_eq!(tile_layout(210.0, label(10.0, 10.0)), (4, 48.0, 10.5), "at the limit");
        assert_eq!(tile_layout(210.1, label(10.0, 10.0)), (4, 48.0, 10.5), "just above (still 48 after the floor)");
        assert_eq!(tile_layout(209.9, label(10.0, 10.0)), (3, 65.0, 10.5), "just below: three tiles of (209.9 - 12) / 3");
        // a tile never grows past 68 for a short label, and the grid's own width decides below that
        assert_eq!(tile_layout(400.0, label(10.0, 10.0)), (4, 68.0, 10.5));
        // the text must fit the tile with TILE_PAD each side (rounded up): 42 + 6 = 48 fits 48, a little more does not at 10.5
        assert_eq!(tile_layout(210.0, label(42.0, 30.0)), (4, 48.0, 10.5), "need == the tile");
        assert_eq!(tile_layout(210.0, label(41.99, 30.0)), (4, 48.0, 10.5), "just under");
        assert_eq!(tile_layout(210.0, label(42.01, 30.0)), (4, 48.0, 9.5), "just over at 10.5: the small size before a column is dropped");
        // neither size fits four: three, then two
        assert_eq!(tile_layout(210.0, label(60.0, 60.0)), (3, 66.0, 10.5), "need 66 == the tile of three");
        assert_eq!(tile_layout(210.0, label(60.01, 60.01)), (2, 68.0, 10.5), "need 67 > 66: two tiles, held to 68");
        // a tile grows past 68 for a long label
        assert_eq!(tile_layout(400.0, label(100.0, 100.0)), (3, 106.0, 10.5), "the label and its padding");
        // nothing fits: two tiles of what room there is, at the small size, and never narrower than 24
        assert_eq!(tile_layout(100.0, label(500.0, 500.0)), (2, 47.0, 9.5));
        assert_eq!(tile_layout(40.0, label(500.0, 500.0)), (2, 24.0, 9.5), "last resort floor");
        assert_eq!(tile_layout(0.0, label(500.0, 500.0)), (2, 24.0, 9.5));
        assert_eq!(tile_layout(-50.0, label(500.0, 500.0)), (2, 24.0, 9.5));
        // numbers that are no widths: no panic, a grid of two or the widest
        assert_eq!(tile_layout(f32::NAN, label(10.0, 10.0)), (2, 24.0, 9.5));
        assert_eq!(tile_layout(f32::INFINITY, label(10.0, 10.0)), (4, 68.0, 10.5));
        assert_eq!(tile_layout(210.0, label(f32::NAN, f32::NAN)), (2, 102.0, 9.5), "a label with no width fits nothing");
    }

    #[test]
    fn a_detail_pass_counts_as_the_segmenter_working() {
        assert!(segmenter_working(false, false, true, false));
        assert!(segmenter_working(true, false, false, false));
        assert!(segmenter_working(false, true, false, false));
        assert!(!segmenter_working(false, false, false, false));
    }

    #[test]
    fn a_pending_detail_pass_counts_as_the_segmenter_working() {
        // a new prompt finishing before it starts would replace its target, and that mask never refines
        assert!(segmenter_working(false, false, false, true));
    }

    #[test]
    fn enter_in_the_describe_field_starts_nothing_while_the_segmenter_works() {
        assert!(enter_submits(false, true, true));
        assert!(!enter_submits(true, true, true));
        assert!(!enter_submits(false, false, true));
        assert!(!enter_submits(false, true, false));
    }

    #[test]
    fn the_color_overlay_popup_stays_narrow_on_a_wide_window() {
        let app = LccApp::new(lcc_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        // the headless view's context has the app's fonts and theme installed
        let mut h = crate::headless::Headless::new(app, [3200.0, 1400.0], 1.0);
        h.settle(std::time::Duration::from_secs(30));
        let ctx = h.view.ctx.clone();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(3200.0, 1400.0))), ..Default::default() };
        let mut width = 0.0;
        let mut out = ctx.run_ui(input, |root| {
            egui::Area::new(egui::Id::new("overlayPopupTest")).show(root.ctx(), |ui| {
                color_overlay_popup(&mut h.app, ui);
                width = ui.min_rect().width();
            });
        });
        out.textures_delta.clear();
        assert!(width > 0.0 && width <= COLOR_OVERLAY_POPUP_WIDTH + 1.0, "popup is {width} points wide");
    }
}
