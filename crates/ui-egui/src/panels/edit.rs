use crate::dialog_window::HoldWidth as _;
use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use egui::epaint::{Mesh, Vertex};
use egui::{Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, pos2, vec2};
use lcc_catalog::PhotoId;
use lcc_develop::{ControlSpec, DevelopSettings, PLUGIN_FILTERS_SECTION, Section, ToneCurve, Track, WbMode, controls};
use lcc_geom::Point;
use lcc_pipeline::{PARAM_AMOUNTS, ParametricCurve};
use lcc_raster::{Clipped, Histogram, HistogramMode, HistogramScale};
use serde_json::{Value, json};

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::module::{DEVELOP_EDIT, PanelId};
use crate::render::Slot;
use crate::state::RightPanel;
use crate::theme::Tokens;
/// The Develop rows drawn with the new look (Compact - Dense).
#[path = "edit_look.rs"]
pub(crate) mod look_rows;
use crate::widgets::{BAND_COLORS, SliderOut, divider, flyout_row, hex, register, slider, text_button};

/// What a slider did (drag start, new value, drag end, reset), as commands. The one chokepoint for every slider of the
/// panels: a command that fails is told of (one error toast per interaction, see [`LccApp::report_once`]), and the
/// interaction is closed whether or not the value was set, so a failing slider never leaves one open.
///
/// The error toast needs the frame's context: `app.tasks.repaint` is the one the last frame kept. A caller that has the
/// context at hand uses [`apply_slider_out_in`].
pub fn apply_slider_out(app: &mut LccApp, spec: &ControlSpec, out: SliderOut, set: impl FnMut(&mut LccApp, f64) -> Result<Value, String>) {
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    apply_slider_out_in(app, &ctx, spec, out, set);
}

/// [`apply_slider_out`] with the context of the frame the slider is drawn in.
pub fn apply_slider_out_in(
    app: &mut LccApp,
    ctx: &egui::Context,
    spec: &ControlSpec,
    out: SliderOut,
    mut set: impl FnMut(&mut LccApp, f64) -> Result<Value, String>,
) {
    if out.drag_started || out.reset || out.value.is_some() {
        app.ui.put_away_picker();
    }
    if out.drag_started && !out.reset {
        app.end_midi_interaction();
        app.run_reported(ctx, "develop.beginInteraction", json!({"label": spec.label}));
        app.ui.dragging_control = Some(spec.id.to_string());
    }
    if let Some(v) = out.value {
        let result = set(app, v);
        app.report_once(ctx, result);
    }
    if out.drag_stopped || out.reset {
        app.run_reported(ctx, "develop.endInteraction", json!({}));
        app.ui.dragging_control = None;
    }
}

/// A setting the panels write as a partial settings document (`develop.merge`), not through a control: where it sits in the
/// settings JSON and the name of its History step. The one table of them ([`DEVELOP_PATHS`]), so a rename in the settings is
/// one edit here and a path that no longer exists fails a test instead of merging into nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MergePath {
    pub(crate) section: &'static str,
    pub(crate) field: &'static str,
    pub(crate) label: &'static str,
}

impl MergePath {
    /// The `develop.merge` params that set this path to `value`.
    pub(crate) fn params(&self, value: Value) -> Value {
        json!({"settings": {self.section: {self.field: value}}, "label": self.label})
    }
}

pub(crate) const VIGNETTE_STYLE: MergePath = MergePath { section: "vignette", field: "style", label: "Vignette Style" };
pub(crate) const GLOW_MODE: MergePath = MergePath { section: "glow", field: "mode", label: "Glow Composite" };
pub(crate) const REMOVE_HOT_PIXELS: MergePath = MergePath { section: "detail", field: "nr_outliers", label: "Remove Hot Pixels" };
pub(crate) const REMOVE_CA: MergePath = MergePath { section: "optics", field: "remove_ca", label: "Remove CA" };
pub(crate) const LENS_CORRECTIONS: MergePath = MergePath { section: "optics", field: "lens_profile", label: "Lens Corrections" };
pub(crate) const CAMERA_LOCAL_TONE: MergePath = MergePath { section: "profile", field: "camera_local_tone", label: "Camera Local Tone Mapping" };
pub(crate) const CAMERA_COLOUR: MergePath = MergePath { section: "profile", field: "camera_colour", label: "Calibrated Camera Colour" };
pub(crate) const BASE_CURVE: MergePath = MergePath { section: "profile", field: "base_curve", label: "Base Curve" };
pub(crate) const CONTRAST_MODE: MergePath = MergePath { section: "light", field: "contrast_mode", label: "Contrast Mode" };
/// The Crop panel writes this too (`right.rs`, `classic_crop.rs`: they still spell it out; the next one to touch them takes this).
#[allow(dead_code)]
pub(crate) const CONSTRAIN_CROP: MergePath = MergePath { section: "geometry", field: "constrain_crop", label: "Constrain Crop" };

/// Every path the panels merge, for the test that holds each to the settings' own JSON.
#[allow(dead_code)]
pub(crate) const DEVELOP_PATHS: [MergePath; 10] = [
    VIGNETTE_STYLE,
    GLOW_MODE,
    REMOVE_HOT_PIXELS,
    REMOVE_CA,
    LENS_CORRECTIONS,
    CAMERA_LOCAL_TONE,
    CAMERA_COLOUR,
    BASE_CURVE,
    CONTRAST_MODE,
    CONSTRAIN_CROP,
];

/// Sets `path` to `value` as one History step, telling of a failure (once per interaction).
pub(crate) fn merge_setting(app: &mut LccApp, ctx: &egui::Context, path: &MergePath, value: Value) {
    app.run_reported(ctx, "develop.merge", path.params(value));
}

pub(crate) fn control(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, enabled: bool) {
    control_as(app, ui, d, id, enabled, None);
}

/// [`control`] under the short name of [`short_name`] in both looks (a slider whose group's caption already says what it
/// is: Sharpening ▸ Amount); the full name for a control that has none.
pub(crate) fn control_short(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, enabled: bool) {
    control_as(app, ui, d, id, enabled, short_name(id));
}

pub(crate) fn control_as(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, enabled: bool, label: Option<&str>) {
    if !shown_here(app, ui, id) {
        return;
    }
    draw_control(app, ui, d, id, enabled, label);
}

pub(crate) fn shown_here(app: &LccApp, ui: &egui::Ui, item: &str) -> bool {
    !ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::new(TOOL_FILTER))).unwrap_or(false) || crate::tool_profiles::item_shown(app, item)
}

fn shown_here_group(app: &LccApp, ui: &egui::Ui, group: &str) -> bool {
    !ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::new(TOOL_FILTER))).unwrap_or(false) || crate::tool_profiles::group_shown(app, group)
}

const TOOL_FILTER: &str = "edit-tool-profile-filter";

fn draw_control(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, enabled: bool, label: Option<&str>) {
    let Some(spec) = controls::find(id) else { return };
    let v = controls::get(d, id).unwrap_or(spec.default);
    let label = label.or_else(|| if crate::theme::compact(ui.ctx()) { short_name(id) } else { None });
    let own = photo_default_spec(app, spec);
    let spec = own.as_ref().unwrap_or(spec);
    let out = slider(ui, spec, v, enabled && ui.is_enabled(), label);
    apply_slider_out_in(app, ui.ctx(), spec, out, |app, v| app.run("develop.set", json!({"control": id, "value": v})));
}

/// What a slider's double-click puts it back to on the active photo, when that differs from the control's own default
/// (a raw starts with its own sharpening, for one).
pub(crate) fn photo_default_spec(app: &LccApp, spec: &ControlSpec) -> Option<ControlSpec> {
    let id = app.session.active()?;
    let photo = app.session.catalog.photo(id)?;
    let default = controls::get(&camera_defaults_of(photo), spec.id)?;
    ((default - spec.default).abs() > 1e-9).then(|| ControlSpec { default: default.clamp(spec.min, spec.max), ..*spec })
}

/// The photo's camera defaults, worked out once while what they depend on stays the same. [`lcc_catalog::Photo::camera_defaults`]
/// builds a whole settings value and looks the camera up by name in the profile tables, and every slider of the panel asks for it every
/// frame; the last photo's answer is kept, keyed by everything the defaults are made from (the photo, its format and camera,
/// the camera profile and lens it resolves against, the as-shot white balance, the built-in lens correction, the process and
/// Constrain Crop). A camera profile added to the library while a photo is open shows from the next photo on.
fn camera_defaults_of(photo: &lcc_catalog::Photo) -> std::sync::Arc<DevelopSettings> {
    use std::hash::{Hash, Hasher};
    thread_local! {
        static LAST: std::cell::RefCell<Option<(u64, std::sync::Arc<DevelopSettings>)>> = const { std::cell::RefCell::new(None) };
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (photo.id, photo.relative_wb_key()).hash(&mut h);
    photo.as_shot_wb.map(|(t, tint)| (t.to_bits(), tint.to_bits())).hash(&mut h);
    (photo.lens_correction_built_in(), photo.develop.process, photo.develop.geometry.constrain_crop, photo.kind == lcc_catalog::MediaKind::Raw)
        .hash(&mut h);
    let key = h.finish();
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        match last.as_ref() {
            Some((k, defaults)) if *k == key => defaults.clone(),
            _ => {
                let defaults = std::sync::Arc::new(photo.camera_defaults());
                *last = Some((key, defaults.clone()));
                defaults
            }
        }
    })
}

/// A named group of rows: in the new look a sunken card with the name at the head of the control column,
/// followed by one step of space; elsewhere the group's `sub_title` (when `classic_title`) and the rows.
pub(crate) fn card_group(ui: &mut egui::Ui, name: &str, classic_title: bool, add: impl FnOnce(&mut egui::Ui)) {
    if let Some(s) = crate::look::dense(ui) {
        crate::look::rows::card(ui, Some(crate::i18n::tr(name)), add);
        ui.add_space(s.grid.step);
    } else {
        if classic_title {
            sub_title(ui, name);
        }
        add(ui);
    }
}

/// A card without a name, followed by one step of space (the new look); the rows alone elsewhere.
pub(crate) fn plain_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    if let Some(s) = crate::look::dense(ui) {
        crate::look::rows::card(ui, None, add);
        ui.add_space(s.grid.step);
    } else {
        add(ui);
    }
}

/// The space between two sets of sliders in one card.
pub(crate) fn set_break(ui: &mut egui::Ui) {
    if let Some(s) = crate::look::dense(ui) {
        ui.add_space(s.grid.divide);
    }
}

/// The space at the end of a section's body: after a card the next section's bar is one pad away.
pub(crate) fn end_pad(ui: &mut egui::Ui) {
    // (the new look: the last card's own step is the gap)
    if crate::look::dense(ui).is_none() {
        ui.add_space(8.0);
    }
}

/// The short name a slider shows in the Compact layout under its group's caption (Grain ▸ Amount,
/// Sharpening ▸ Amount, as Lightroom labels them), so a section's name column stays narrow and its
/// tracks long (LAYOUT-DENSE, ported from OneSlips). The control keeps its full name everywhere
/// else (Classic, commands, the console, menus).
pub(crate) fn short_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "vignette.amount" | "grain.amount" | "detail.sharpenAmount" | "enhance.denoise" | "optics.defringePurple" | "optics.defringeGreen" => {
            "Amount"
        }
        "detail.sharpenRadius" => "Radius",
        "detail.sharpenDetail" => "Detail",
        "detail.sharpenMasking" => "Masking",
        "vignette.midpoint" => "Midpoint",
        "vignette.feather" => "Feather",
        "vignette.roundness" => "Roundness",
        "vignette.highlights" => "Highlights",
        "glow.amount" => "Amount",
        "glow.threshold" => "Threshold",
        "glow.spread" => "Radius",
        "glow.gain" => "Gain",
        "glow.gamma" => "Gamma",
        "glow.ratio" => "H/V",
        "glow.recovery" => "Recovery",
        "grain.size" => "Size",
        "grain.sizeVariation" => lcc_brand::msgid("Variation"),
        "grain.roughness" => "Roughness",
        "detail.nrLuminance" => "Luminance",
        "detail.nrColor" => "Color",
        "optics.profileDistortion" => "Distortion",
        "optics.profileVignetting" => "Vignetting",
        "optics.vignettingCalibrationAmount" => "Amount",
        "optics.vignettingMidpoint" => "Midpoint",
        "optics.defringePurpleHueLo" | "optics.defringeGreenHueLo" => "Hue Low",
        "optics.defringePurpleHueHi" | "optics.defringeGreenHueHi" => "Hue High",
        "optics.caRed" => "Red/Cyan",
        "optics.caBlue" => "Blue/Yellow",
        "calibration.shadowsTint" => "Tint",
        "calibration.redHue" | "calibration.greenHue" | "calibration.blueHue" => "Hue",
        "calibration.redSat" | "calibration.greenSat" | "calibration.blueSat" => "Saturation",
        "hdr.sdrBrightness" => "Brightness",
        "hdr.sdrContrast" => "Contrast",
        "hdr.sdrHighlights" => "Highlights",
        "hdr.sdrShadows" => "Shadows",
        "hdr.sdrWhites" => "Whites",
        "hdr.sdrClarity" => "Clarity",
        _ => return None,
    })
}

pub(crate) static REL_TEMP: ControlSpec = ControlSpec {
    id: "wb.tempRel",
    label: "Temp",
    section: Section::Color,
    min: -100.0,
    max: 100.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: Track::Temp,
    shade: lcc_develop::Shade::Plain,
};
pub(crate) static REL_TINT: ControlSpec = ControlSpec {
    id: "wb.tintRel",
    label: "Tint",
    section: Section::Color,
    min: -100.0,
    max: 100.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: Track::Tint,
    shade: lcc_develop::Shade::Plain,
};

/// Kelvin → the relative scale of a rendered file's Temp slider (-100..100: a mired shift around 6500 K, 0.8 mired a step).
/// A temperature that is not one (zero, negative, not a number) reads as 0, the neutral middle.
pub(crate) fn k_to_rel(k: f64) -> f64 {
    if !(k.is_finite() && k > 0.0) {
        return 0.0;
    }
    ((1e6 / 6500.0 - 1e6 / k) / 0.8).clamp(-100.0, 100.0)
}

/// The relative scale → Kelvin: the engine's own conversion ([`lcc_engine::crs::rel_to_kelvin`], which a sidecar import
/// reads the scale with), so the slider and the import agree and nothing past ±100 reaches the formula's pole.
pub(crate) fn rel_to_k(r: f64) -> f64 {
    lcc_engine::crs::rel_to_kelvin(if r.is_nan() { 0.0 } else { r })
}

/// The white balance the panel shows for photo `id` (its Temp and Tint): a relative-WB raw still on As Shot reads 6500 / 0,
/// whatever its stored numbers; a raw edited in Kelvin the one that renders (`effective_wb`: the file's as-shot white
/// for As Shot, Auto and the presets); anything else its stored values. The one place the panel and the Modern dock
/// read it.
pub(crate) fn displayed_wb(app: &LccApp, id: PhotoId, d: &DevelopSettings) -> (f64, f64) {
    let Some(photo) = app.session.catalog.photo(id) else { return (d.wb.temp, d.wb.tint) };
    if d.wb.mode == WbMode::AsShot && photo.relative_wb() {
        return (6500.0, 0.0);
    }
    if photo.develops_raw() && !photo.relative_wb() {
        let info = app.session.source_info(id);
        return lcc_engine::pipeline::local::effective_wb(&info, d);
    }
    (d.wb.temp, d.wb.tint)
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    pinned_histogram(app, ui, id);
    show_controls(app, ui, id);
}

/// The histogram at the top of the right panel, folded with `view.histogram` and floated into a window of its own with
/// `view.histogram.float`. In the Classic layout it is under a header like the panels' ([`histogram_header`]). In the
/// Compact one it leaves a slim bar while folded or floating. Either way the panel keeps the way back to it (issue #2097).
pub fn pinned_histogram(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let compact = crate::look::dense(ui).is_some();
    if !compact {
        histogram_header(app, ui);
    }
    if app.ui.histogram && !app.ui.histogram_floating {
        histogram(app, ui, id);
        return;
    }
    if compact {
        histogram_bar(app, ui);
    }
    if app.ui.histogram && app.ui.histogram_floating {
        floating_histogram(app, ui.ctx(), id);
    }
}

/// The tooltip of a histogram command: its label, with the key that runs it when it has one.
fn histogram_tip(app: &LccApp, ui: &egui::Ui, label: &str, command: &str) -> String {
    crate::widgets::command_tooltip(ui, label, crate::shortcuts::shortcut_of(&app.ui.settings.keymap, command))
}

/// The histogram's header in the Classic layout: the side panels' one header, with the button that floats or docks the
/// histogram at the inner edge. A click folds or unfolds the histogram, or docks a floating one. It is no panel of the
/// column: it has no menu and doesn't drag, and Solo Mode, Expand All and Collapse All leave it alone.
fn histogram_header(app: &mut LccApp, ui: &mut egui::Ui) {
    use super::classic::{head, paint_header};
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), head::HEIGHT), Sense::click());
    register(ui.ctx(), "histogram:header", r);
    let floating = app.ui.histogram_floating;
    let open = app.ui.histogram && !floating;
    let name = crate::i18n::tr("Histogram");
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, name));
    let placed = paint_header(ui, r, crate::module::Edge::Right, name, open, resp.hovered(), 2.0 * head::BUTTON);
    let left = ui.clip_rect().left().max(r.left());
    let float_clicked = float_button(app, ui, Rect::from_center_size(pos2(left + head::BUTTON, r.center().y), vec2(20.0, 18.0)));
    let resp = if placed.elided { resp.on_hover_text(name) } else { resp };
    if resp.clicked() && !float_clicked {
        if floating && app.ui.histogram {
            app.run_reported(ui.ctx(), "view.histogram.float", json!({"on": false}));
        } else {
            app.run_reported(ui.ctx(), "view.histogram", json!({}));
        }
    }
}

/// The button that floats the histogram, or docks a floating one, in `rect`. Returns whether it was clicked.
fn float_button(app: &mut LccApp, ui: &egui::Ui, rect: Rect) -> bool {
    let floating = app.ui.histogram_floating;
    let (icon, label) = if floating { (Icon::SidebarRight, "Dock Histogram") } else { (Icon::PopOut, "Float Histogram") };
    let tip = histogram_tip(app, ui, label, "view.histogram.float");
    let clicked = histogram_icon(ui, rect, "histogram:float", icon, false, &tip).clicked();
    if clicked {
        app.run_reported(ui.ctx(), "view.histogram.float", json!({"on": !floating}));
    }
    clicked
}

/// The slim bar the histogram leaves in the panel while it is folded or floating (Compact): the bar unfolds a folded
/// histogram (or docks a floating one), and its icon at the right floats or docks it.
fn histogram_bar(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let floating = app.ui.histogram_floating;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), HISTOGRAM_BAR_H), Sense::click());
    register(ui.ctx(), "histogram:bar", r);
    let (bar_label, bar_command) =
        if floating && app.ui.histogram { ("Dock Histogram", "view.histogram.float") } else { ("Show Histogram", "view.histogram") };
    let bar_tip = histogram_tip(app, ui, bar_label, bar_command);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, bar_tip.as_str()));
    let p = ui.painter();
    p.rect_filled(r, 0.0, if resp.hovered() { t.hover } else { t.button });
    let col = if resp.hovered() { t.text } else { t.text_label };
    let chevron = if floating && app.ui.histogram { Icon::PopOut } else { Icon::ChevronRight };
    paint(p, Rect::from_center_size(pos2(r.left() + 14.0, r.center().y), vec2(12.0, 12.0)), chevron, col);
    p.text(pos2(r.left() + 26.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Histogram"), t.font(11.5), col);
    let icon_rect = Rect::from_center_size(pos2(r.right() - crate::widgets::PAD_R - 10.0, r.center().y), vec2(20.0, 18.0));
    let icon_clicked = float_button(app, ui, icon_rect);
    if !icon_clicked && resp.on_hover_text(bar_tip).clicked() {
        app.run_reported(ui.ctx(), bar_command, if bar_command == "view.histogram.float" { json!({"on": false}) } else { json!({}) });
    }
}

const HISTOGRAM_BAR_H: f32 = 24.0;

/// A small icon button painted over the histogram (its fold, float and second-histogram toggles).
fn histogram_icon(ui: &egui::Ui, rect: Rect, name: &str, icon: Icon, active: bool, tip: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let resp = ui.interact(rect, ui.id().with(name), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, tip));
    register(ui.ctx(), name, rect);
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, 3.0, t.hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let c = if active {
        t.pick
    } else if resp.hovered() {
        t.text
    } else {
        t.text_label
    };
    paint(p, Rect::from_center_size(rect.center(), vec2(13.0, 13.0)), icon, c);
    resp.on_hover_text(tip)
}

/// The histogram floated free (`view.histogram.float`): a window over the photo that moves and sizes
/// freely, holding the histogram and its second one. Closing it docks the histogram again.
fn floating_histogram(app: &mut LccApp, ctx: &egui::Context, id: PhotoId) {
    let usable = crate::dialog_frame::usable_rect(ctx);
    let screen = ctx.content_rect();
    // first shown at the photo's top right, beside the right panel
    let at = pos2(screen.right() - app.ui.right_width - 340.0, screen.top() + 90.0);
    let mut open = true;
    egui::Window::new(crate::i18n::tr("Histogram"))
        .open(&mut open)
        .collapsible(true)
        .resizable([true, false])
        .default_pos(at.max(usable.min))
        .default_width(320.0)
        .held(crate::dialog_window::Kind::Palette, egui::Id::new("histogramWindow"), None)
        .between(220.0..=(usable.width() - 40.0).max(220.0), None)
        .keeps(crate::window_memory::Keeps::AcrossRestarts, "histogram")
        .show(ctx, |ui| {
            register(ui.ctx(), "window:histogram", ui.max_rect());
            ui.spacing_mut().item_spacing.y = 0.0;
            histogram(app, ui, id);
        });
    if !open {
        app.run_reported(ctx, "view.histogram.float", json!({"on": false}));
    }
}

/// What the sections' bodies share, worked out once a frame: the photo and how the panel is drawn.
struct Cx {
    id: PhotoId,
    raw: bool,
    video: bool,
    preview_only: Option<String>,
    /// The active tool profile's own sliders, for the Custom section.
    custom: Vec<String>,
    /// Drawn in the Edit panel, under the section headers; false for one section alone on a card of the Modern
    /// layout's dock.
    full: bool,
    dense: bool,
}

/// The settings the sections show (a raw's white balance as it renders, a relative one from 6500 K), and what the
/// bodies share.
fn prepare(app: &mut LccApp, ui: &egui::Ui, id: PhotoId, full: bool) -> (Cx, std::sync::Arc<DevelopSettings>) {
    let raw = app.session.catalog.photo(id).is_some_and(|p| p.develops_raw() && !p.relative_wb());
    let mut d = app.session.develop_of(id).unwrap_or_default();
    let shown = displayed_wb(app, id, &d);
    if shown != (d.wb.temp, d.wb.tint) {
        let wb = &mut std::sync::Arc::make_mut(&mut d).wb;
        (wb.temp, wb.tint) = shown;
    }
    let cx = Cx {
        id,
        raw,
        video: crate::video_ui::photo_is_video(app, id),
        preview_only: app.session.catalog.photo(id).and_then(|p| p.preview_only.clone()),
        custom: app.ui.settings.tool_profiles.active().custom.clone(),
        full,
        dense: Tokens::get(ui.ctx()).dense && full,
    };
    (cx, d)
}

/// Whether a section's header has the eye that switches the section off.
#[derive(Clone, Copy)]
enum Eye {
    None,
    Own,
    /// Basic's: only while Basic, or the Color section it took in, is switched off.
    WhenBasicOff,
}

impl Eye {
    fn shown(self, d: &DevelopSettings) -> bool {
        match self {
            Eye::None => false,
            Eye::Own => true,
            Eye::WhenBasicOff => !eye_on(d, "light"),
        }
    }
}

type Body = fn(&mut LccApp, &mut egui::Ui, &Cx, &DevelopSettings);

/// One section of the Edit panel. `key` is its `section.<key>` command, the section its eye switches, and the tool
/// profile group that hides it.
struct EditSection {
    key: &'static str,
    title: &'static str,
    eye: Eye,
    badge: Option<&'static str>,
    /// Whether the section exists for this photo and mode at all.
    shown: fn(&LccApp, &DevelopSettings) -> bool,
    body: Body,
}

fn always(_: &LccApp, _: &DevelopSettings) -> bool {
    true
}

fn custom_shown(app: &LccApp, _: &DevelopSettings) -> bool {
    !app.ui.settings.tool_profiles.active().custom.is_empty()
}

fn witchcraft_shown(app: &LccApp, _: &DevelopSettings) -> bool {
    crate::tool_profiles::witchcraft_shown(app)
}

fn hsl_shown(app: &LccApp, d: &DevelopSettings) -> bool {
    crate::tool_profiles::witchcraft_shown(app) && !crate::is_bw(d)
}

/// The Edit panel's sections, top to bottom.
const SECTIONS: &[EditSection] = &[
    EditSection { key: crate::tool_profiles::CUSTOM, title: "Custom", eye: Eye::None, badge: None, shown: custom_shown, body: custom_body },
    EditSection { key: "light", title: "Basic", eye: Eye::WhenBasicOff, badge: None, shown: always, body: basic_body },
    EditSection { key: "primaries", title: "Primaries", eye: Eye::Own, badge: Some("Witchcraft"), shown: witchcraft_shown, body: primaries_body },
    EditSection { key: "hsl", title: "HSL Curves", eye: Eye::Own, badge: Some("Witchcraft"), shown: hsl_shown, body: hsl_body },
    EditSection { key: "levels", title: "Levels", eye: Eye::Own, badge: None, shown: always, body: levels_body },
    EditSection { key: "toneEq", title: "Tone Equalizer", eye: Eye::Own, badge: None, shown: always, body: tone_eq_body },
    EditSection { key: "curve", title: "Tone Curve", eye: Eye::Own, badge: None, shown: always, body: curve_body },
    EditSection { key: "mixer", title: "Color Mixer", eye: Eye::Own, badge: None, shown: always, body: mixer_body },
    EditSection { key: "grading", title: "Color Grading", eye: Eye::Own, badge: None, shown: always, body: grading_body },
    EditSection { key: "detail", title: "Detail", eye: Eye::Own, badge: None, shown: always, body: detail_body },
    EditSection { key: "retouch", title: "Retouch", eye: Eye::Own, badge: None, shown: always, body: retouch_body },
    EditSection { key: "optics", title: "Lens Corrections", eye: Eye::Own, badge: None, shown: always, body: optics_body },
    EditSection { key: "lensBlur", title: "Lens Blur", eye: Eye::Own, badge: None, shown: always, body: lens_blur_body },
    EditSection { key: "geometry", title: "Transform", eye: Eye::Own, badge: None, shown: always, body: geometry_body },
    EditSection { key: "effects", title: "Effects", eye: Eye::Own, badge: None, shown: always, body: effects_body },
    EditSection { key: "calibration", title: "Calibration", eye: Eye::Own, badge: None, shown: always, body: calibration_body },
    EditSection { key: PLUGIN_FILTERS_SECTION, title: "Plug-in Filters", eye: Eye::Own, badge: None, shown: always, body: plugin_filters_body },
];

/// The section a panel of the Edit stack draws.
fn section_of(p: PanelId) -> Option<&'static EditSection> {
    let key = p.key();
    SECTIONS.iter().find(|s| s.key == key)
}

/// Whether an Edit section's panel is offered for the photo on screen, the mode and the tool profile (Primaries and
/// HSL Curves only in Witchcraft, HSL Curves not for black and white, Custom only with a tool profile's custom
/// sliders, none of a group the profile hides).
pub(crate) fn section_applies(app: &LccApp, p: PanelId) -> bool {
    let Some(s) = section_of(p) else { return false };
    let d = app.session.active().and_then(|id| app.session.develop_of(id)).unwrap_or_default();
    (s.shown)(app, &d) && crate::tool_profiles::group_shown(app, s.key)
}

/// Whether an Edit section counts among the numbered ones ([`crate::module::numbered_sections`]): the ones drawn, and
/// HSL Curves where only the photo being black and white leaves it out.
pub(crate) fn section_numbered(app: &LccApp, p: PanelId) -> bool {
    section_applies(app, p) || p == PanelId::Hsl && crate::tool_profiles::witchcraft_shown(app) && crate::tool_profiles::group_shown(app, "hsl")
}

/// The title of an Edit section's panel.
pub(crate) fn section_title(p: PanelId) -> &'static str {
    section_of(p).map_or("", |s| s.title)
}

/// The sections of the panel as `(id, title)`, in the order of their bars (the title before translation).
pub(crate) fn sections() -> impl Iterator<Item = (&'static str, &'static str)> {
    SECTIONS.iter().map(|s| (s.key, s.title))
}

/// The sections one section's eye switches: Basic holds Color's white balance, presence and mixers as well (the `color`
/// section has no bar of its own), so its eye shows and switches both.
fn eye_sections(id: &str) -> &'static [&'static str] {
    match id {
        "light" => &["light", "color"],
        _ => &[],
    }
}

/// Whether the eye of section `id` reads as on: every section it switches is on.
fn eye_on(d: &DevelopSettings, id: &str) -> bool {
    let held = eye_sections(id);
    if held.is_empty() { d.section_enabled(id) } else { held.iter().all(|s| d.section_enabled(s)) }
}

/// Turns the sections of `id`'s eye on or off: one command for one section, one undo step for the several of Basic.
pub(crate) fn set_eye(app: &mut LccApp, ctx: &egui::Context, id: &str, on: bool) {
    let held = eye_sections(id);
    if held.is_empty() {
        app.run_reported(ctx, "develop.sectionEnabled", json!({"section": id, "enabled": on}));
        return;
    }
    app.run_reported(ctx, "develop.beginInteraction", json!({"label": "Toggle Section"}));
    for section in held {
        app.run_reported(ctx, "develop.sectionEnabled", json!({"section": section, "enabled": on}));
    }
    app.run_reported(ctx, "develop.endInteraction", json!({}));
}

/// The Solo Mode check box in a section header's context menu: `on` is whether it is on now, `reg` its widget id and
/// `command` the command that turns it on or off (`{on: bool}`); a failure is told of.
pub(crate) fn section_solo_menu(app: &mut LccApp, resp: &egui::Response, on: bool, reg: &str, command: &str) {
    crate::widgets::context_menu(resp, |ui| {
        let mut solo = on;
        let item = ui.checkbox(&mut solo, crate::i18n::tr("Solo Mode"));
        register(ui.ctx(), reg.to_string(), item.rect);
        if item.clicked() {
            app.run_reported(ui.ctx(), command, json!({"on": solo}));
            ui.close();
        }
    });
}

/// A choice among a few named values (Vignette Style, Glow Composite): in the new look the kit's joined keys under the
/// row's name, elsewhere the segmented switch. The index of the one picked.
fn enum_chooser(ui: &mut egui::Ui, id: &str, items: &[(&str, &str)], active: Option<usize>, name: Option<&str>, per_row: usize) -> Option<usize> {
    if crate::look::active(ui.ctx()) {
        return look_rows::choice_row(ui, id, items, active, name, per_row);
    }
    let mut chosen = None;
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 4 }, 2, 3)).show(ui, |ui| {
        chosen = crate::widgets::segmented(ui, id, items, active, per_row);
    });
    chosen
}

/// A lens profile matched before the lens database changed is matched again before Lens Corrections draws.
fn refresh_lens_profiles(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, d: &DevelopSettings) {
    if d.optics.lens_profile && app.session.lens_profiles_stale(id) {
        // (the attempt is recorded in the session whether or not it works, so a failure is told of once, not every frame)
        let refreshed = app.session.refresh_lens_profiles(&[id]).map_err(|e| e.to_string());
        app.report_once(ctx, refreshed);
    }
}

fn blocked_for_video(app: &LccApp, key: &str) -> bool {
    !crate::video_ui::section_allowed(key) && app.session.active().is_some_and(|p| crate::video_ui::photo_is_video(app, p))
}

/// The Edit panel: soft proofing, the tool profile row, then each section under its header.
pub fn show_controls(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let (cx, d) = prepare(app, ui, id, true);
    if app.ui.soft_proof {
        soft_proofing(app, ui, id);
    }
    ui.ctx().data_mut(|m| m.insert_temp(egui::Id::new(TOOL_FILTER), true));
    // the profile rows head Basic; with Basic hidden (by the tool profile or its panel) they head the panel
    let basic = crate::tool_profiles::group_shown(app, "light") && !app.ui.hidden_panels.contains(&PanelId::Light);
    // (Classic: the first panel's header has the line that parts it from the row above)
    tool_profile_row(app, ui, !basic);
    if !basic {
        header_rows(app, ui, id, &d, cx.preview_only.as_deref(), false);
    }
    // each section is a panel of the Edit stack, in the user's order
    let applies = |app: &LccApp, p: PanelId| section_of(p).is_some_and(|s| (s.shown)(app, &d) && crate::tool_profiles::group_shown(app, s.key));
    for p in crate::panels::classic::ordered(app, DEVELOP_EDIT) {
        let Some(s) = section_of(p).filter(|_| applies(app, p)) else { continue };
        if s.key == "optics" {
            refresh_lens_profiles(app, ui.ctx(), id, &d);
        }
        let head = Head { key: s.key, panel: p, title: s.title, switch: s.eye.shown(&d), badge: s.badge };
        section_with(app, ui, &d, &head, |app, ui, d| (s.body)(app, ui, &cx, d));
    }
    ui.add_space(40.0);
    ui.ctx().data_mut(|m| m.remove::<bool>(egui::Id::new(TOOL_FILTER)));
}

/// One section's body with no header, as a card of the Modern layout's dock shows it; the tool profile hides none
/// of it. `profile` is the profile and treatment rows.
pub(crate) fn section_body(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, key: &str) {
    let (cx, d) = prepare(app, ui, id, false);
    ui.ctx().data_mut(|m| m.insert_temp(egui::Id::new(TOOL_FILTER), false));
    if key == "profile" {
        header_rows(app, ui, id, &d, cx.preview_only.as_deref(), true);
    }
    refresh_lens_profiles(app, ui.ctx(), id, &d);
    if let Some(s) = SECTIONS.iter().find(|s| s.key == key).filter(|s| (s.shown)(app, &d)) {
        let blocked = blocked_for_video(app, key);
        crate::video_ui::video_gate(ui, blocked, |ui| (s.body)(app, ui, &cx, &d));
    }
    ui.add_space(40.0);
    ui.ctx().data_mut(|m| m.remove::<bool>(egui::Id::new(TOOL_FILTER)));
}

fn custom_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let raw = cx.raw;
    ui.push_id("toolProfileCustom", |ui| {
        for c in &cx.custom {
            custom_control(app, ui, d, c, raw);
        }
    });
    ui.add_space(8.0);
}

fn basic_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let (id, raw, video, dense, full) = (cx.id, cx.raw, cx.video, cx.dense, cx.full);
    if full {
        if let Some(s) = crate::look::dense(ui) {
            ui.add_space(s.grid.pad - s.grid.step);
        }
        header_rows(app, ui, id, d, cx.preview_only.as_deref(), false);
    }
    wb_rows(app, ui, d, raw);
    card_group(ui, "Tone", true, |ui| {
        crate::video_ui::video_gate(ui, video, |ui| hdr_row(app, ui, d));
        for c in ["light.exposure", "light.contrast", "light.brightness"] {
            control(app, ui, d, c, true);
        }
        set_break(ui);
        for c in ["light.highlights", "light.shadows", "light.whites", "light.blacks"] {
            control(app, ui, d, c, true);
        }
        if shown_here(app, ui, "option:contrastMode") {
            contrast_mode_row(app, ui, d);
        }
    });
    if !dense {
        ui.add_space(6.0);
    }
    card_group(ui, "Presence", true, |ui| {
        // video takes no local-contrast effects
        crate::video_ui::video_gate(ui, video, |ui| {
            for c in ["effects.texture", "effects.clarity", "effects.dehaze"] {
                control(app, ui, d, c, true);
            }
        });
        set_break(ui);
        control(app, ui, d, "color.vibrance", true);
        control(app, ui, d, "color.saturation", true);
    });
    if !dense {
        ui.add_space(6.0);
    }
    if d.hdr.enabled {
        let open = app.ui.flyout_open("sdrRendition");
        if fold_row(ui, "sdrRendition", "SDR Rendition", Icon::Sliders, open).clicked() {
            app.ui.toggle_flyout("sdrRendition");
        }
        if open {
            let sdr_shown = app.hdr_headroom.is_none() || !app.ui.hdr_preview;
            if !sdr_shown {
                egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 4 }, 2, 3)).show(
                    ui,
                    |ui| {
                        let t = Tokens::get(ui.ctx());
                        let r = ui.label(egui::RichText::new(crate::i18n::tr(SDR_SLIDERS_NOTE)).font(t.font(12.0)).color(t.text_dim));
                        register(ui.ctx(), "note:sdrSlidersHidden", r.rect);
                    },
                );
            }
            crate::widgets::slider_group(ui, "sdrRendition", |ui| {
                for c in
                    ["hdr.sdrBrightness", "hdr.sdrContrast", "hdr.sdrHighlights", "hdr.sdrShadows", "hdr.sdrWhites", "hdr.sdrClarity", "hdr.sdrBlend"]
                {
                    control(app, ui, d, c, sdr_shown);
                }
            });
            ui.add_space(6.0);
        }
    }
    end_pad(ui);
}

fn primaries_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    super::witchcraft::primaries(app, ui, d);
    end_pad(ui);
}

fn hsl_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    super::witchcraft::hsl_curves(app, ui, d);
    end_pad(ui);
}

fn levels_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let id = cx.id;
    super::levels::levels(app, ui, id, d);
}

fn tone_eq_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    sub_title(ui, crate::i18n::tr("Exposure by Luminance"));
    for c in lcc_develop::controls::in_section(lcc_develop::Section::ToneEq).take(lcc_develop::tone_eq::BANDS) {
        control(app, ui, d, c.id, true);
    }
    ui.add_space(6.0);
    sub_title(ui, crate::i18n::tr("Mask"));
    for c in ["toneEq.detail", "toneEq.size", "toneEq.edges", "toneEq.smoothing"] {
        control(app, ui, d, c, true);
    }
    ui.add_space(8.0);
}

fn curve_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let id = cx.id;
    curve_editor(app, ui, id, d, CurveTarget::Photo);
    end_pad(ui);
}

fn mixer_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let video = cx.video;
    let point = !crate::is_bw(d) && app.ui.flyout_open("pointColor");
    // the new look: Mixer and Point Color are tabs on the card that holds them
    if let Some(s) = crate::look::dense(ui) {
        if crate::is_bw(d) {
            plain_card(ui, |ui| mixer(app, ui, d));
        } else {
            ui.add_space(s.grid.pad);
            let tabs = [("Mixer", "mixer"), ("Point Color", "pointColor")];
            let picked = look_rows::tabbed_card(ui, "colorMixerTab", &tabs, usize::from(point), |ui| {
                if point {
                    crate::video_ui::video_gate(ui, video, |ui| point_color(app, ui, d));
                } else {
                    mixer(app, ui, d);
                }
            });
            if picked.is_some_and(|i| (i == 1) != point) {
                app.ui.toggle_flyout("pointColor");
            }
            ui.add_space(s.grid.step);
        }
        end_pad(ui);
        return;
    }
    if !crate::is_bw(d) {
        let items = [("Mixer", "mixer"), ("Point Color", "pointColor")];
        let mut chosen = None;
        egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 6 }, 2, 3)).show(
            ui,
            |ui| {
                chosen = crate::widgets::segmented(ui, "colorMixerTab", &items, Some(usize::from(point)), 2);
            },
        );
        if chosen.is_some_and(|i| (i == 1) != point) {
            app.ui.toggle_flyout("pointColor");
        }
    }
    if point {
        crate::video_ui::video_gate(ui, video, |ui| point_color(app, ui, d));
    } else {
        mixer(app, ui, d);
    }
    end_pad(ui);
}

fn grading_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let id = cx.id;
    plain_card(ui, |ui| grading(app, ui, d, id));
    end_pad(ui);
}

fn detail_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let (id, dense) = (cx.id, cx.dense);
    // Compact: the sharpening sliders under their caption, with short names
    card_group(ui, "Sharpening", false, |ui| {
        for c in ["detail.sharpenAmount", "detail.sharpenRadius", "detail.sharpenDetail", "detail.sharpenMasking"] {
            control(app, ui, d, c, c == "detail.sharpenAmount" || d.detail.sharpen_amount > 0.0);
        }
    });
    // AI Denoise is its own tool, apart from the manual noise reduction sliders below it
    if shown_here(app, ui, "option:aiDenoise") {
        // AI Denoise: how much of the photo's cleaned picture to mix in (raw files only), and what that picture is doing
        let applicable = !matches!(app.session.denoise_photo_state(id), lcc_engine::denoise::PhotoState::NotApplicable);
        let on = d.enhance.denoise_enabled();
        // (the new look: the tick box is the card's name)
        card_group(ui, if dense { "" } else { "AI Denoise" }, true, |ui| {
            super::denoise::detail_toggle(app, ui, id, on, applicable);
            control(app, ui, d, "enhance.denoise", applicable && on);
            super::denoise::detail_status(app, ui, id, if on { d.enhance.denoise } else { 0.0 });
        });
    }
    // under "Noise Reduction", as in Lightroom Classic: Luminance, Detail, Contrast, Color, …
    card_group(ui, "Noise Reduction", true, |ui| {
        for c in ["detail.nrLuminance", "detail.nrDetail", "detail.nrContrast", "detail.nrColor", "detail.nrColorDetail", "detail.nrColorSmoothness"]
        {
            if c == "detail.nrColor" {
                set_break(ui);
            }
            control_short(app, ui, d, c, true);
        }
    });
    // single outlier photosites, replaced in the raw mosaic (#1345): raws only
    let raw_hot = app.session.catalog.photo(id).is_some_and(|p| p.develops_raw()) && shown_here(app, ui, "option:hotPixels");
    if raw_hot && dense {
        look_rows::pixel_row(app, ui, id, d);
    } else if raw_hot {
        egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 4, bottom: 0 }, 3, 0)).show(
            ui,
            |ui| {
                let mut on = d.detail.nr_outliers;
                if super::settings::check(ui, "detail.nrOutliers", &mut on, "Remove Hot Pixels") {
                    edit_pixels(app, ui.ctx(), PixelEdit::Outliers(on));
                }
                let mut fix = d.sensor.fixes_pixels();
                if super::settings::check(ui, "sensor.pixelFix", &mut fix, "Fix Hot and Dead Pixels") {
                    edit_pixels(app, ui.ctx(), PixelEdit::Fix(fix));
                }
                if let Some(text) = pixel_fix_note(app, id) {
                    ui.label(egui::RichText::new(text).size(11.0).color(Tokens::get(ui.ctx()).text_dim));
                } else if fix && !app.session.media.profile_facts(id).known {
                    ui.label(egui::RichText::new(" ").size(11.0));
                }
                let current = usize::from(d.sensor.highlight_mode());
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("Highlights"));
                    let r = crate::widgets::combo_box("sensor.highlightMode")
                        .selected_text(highlight_name(current))
                        .show_ui(ui, |ui| highlight_menu(ui, current));
                    crate::widgets::register(ui.ctx(), "combo:sensor.highlightMode", r.response.rect);
                    r.response.on_hover_text(crate::i18n::tr(HIGHLIGHT_TIP));
                    if let Some(i) = r.inner.flatten() {
                        edit_pixels(app, ui.ctx(), PixelEdit::Highlight(i));
                    }
                });
            },
        );
    }
    end_pad(ui);
}

fn retouch_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let id = cx.id;
    super::retouch::panel(app, ui, d, id);
}

fn optics_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, d: &DevelopSettings) {
    let (id, dense) = (cx.id, cx.dense);
    let has_lens = app.session.catalog.photo(id).is_some_and(|p| lcc_engine::media::render_lens(p).is_some());
    let default_row = shown_here(app, ui, "option:newPhotoDefault");
    if dense {
        // the new look: the ticks and the default line in one card, then a card for each group of sliders
        plain_card(ui, |ui| {
            lens_checks(app, ui, id, d, has_lens);
            if default_row {
                lens_default_row(app, ui, id);
            }
        });
        if d.optics.lens_profile {
            card_group(ui, "Profile", true, |ui| {
                for c in ["optics.profileDistortion", "optics.profileVignetting"] {
                    control(app, ui, d, c, has_lens);
                }
            });
        }
        vignetting_calibration_section(app, ui, id, d);
    } else {
        lens_checks(app, ui, id, d, has_lens);
        if d.optics.lens_profile {
            for c in ["optics.profileDistortion", "optics.profileVignetting"] {
                control(app, ui, d, c, has_lens);
            }
        }
        vignetting_calibration_section(app, ui, id, d);
        if default_row {
            lens_default_row(app, ui, id);
        }
    }
    card_group(ui, "Manual", true, |ui| {
        for c in ["optics.distortion", "optics.vignetting"] {
            control(app, ui, d, c, true);
        }
        control(app, ui, d, "optics.vignettingMidpoint", d.optics.vignetting != 0.0);
    });
    if !dense {
        ui.add_space(6.0);
    }
    let open = app.ui.flyout_open("defringe");
    if fold_row(ui, "defringe", crate::i18n::tr("Defringe"), Icon::Picker, open).clicked() {
        app.ui.toggle_flyout("defringe");
    }
    if open {
        crate::widgets::slider_group(ui, "defringe", |ui| {
            card_group(ui, "Purple", true, |ui| {
                control_short(app, ui, d, "optics.defringePurple", true);
                let on = d.optics.defringe_purple_amount > 0.0;
                control_short(app, ui, d, "optics.defringePurpleHueLo", on);
                control_short(app, ui, d, "optics.defringePurpleHueHi", on);
            });
            card_group(ui, "Green", true, |ui| {
                control_short(app, ui, d, "optics.defringeGreen", true);
                let on = d.optics.defringe_green_amount > 0.0;
                control_short(app, ui, d, "optics.defringeGreenHueLo", on);
                control_short(app, ui, d, "optics.defringeGreenHueHi", on);
            });
            card_group(ui, "Lateral Chromatic Aberration", true, |ui| {
                control_short(app, ui, d, "optics.caRed", true);
                control_short(app, ui, d, "optics.caBlue", true);
            });
        });
    }
    end_pad(ui);
}

fn geometry_body(app: &mut LccApp, ui: &mut egui::Ui, cx: &Cx, _: &DevelopSettings) {
    let id = cx.id;
    super::right::transform_body(app, ui, id);
}

fn effects_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    card_group(ui, "Vignette", true, |ui| {
        if shown_here(app, ui, "option:vignetteStyle") {
            use lcc_develop::VignetteStyle as V;
            let styles = [
                (V::HighlightPriority, "Highlight", "highlightPriority"),
                (V::ColorPriority, "Color", "colorPriority"),
                (V::PaintOverlay, "Paint", "paintOverlay"),
            ];
            let items: Vec<(&str, &str)> = styles.iter().map(|(_, l, k)| (*l, *k)).collect();
            let active = styles.iter().position(|(v, _, _)| *v == d.vignette.style);
            let chosen = enum_chooser(ui, "vignetteStyle", &items, active, Some("Style"), 3);
            if let Some((style, ..)) = chosen.and_then(|i| styles.get(i)) {
                merge_setting(app, ui.ctx(), &VIGNETTE_STYLE, serde_json::to_value(style).unwrap_or_default());
            }
        }
        for c in ["vignette.amount", "vignette.midpoint", "vignette.feather", "vignette.roundness", "vignette.highlights"] {
            let enabled = c == "vignette.amount" || d.vignette.amount != 0.0;
            control(app, ui, d, c, enabled);
        }
    });
    card_group(ui, "Glow", true, |ui| {
        if shown_here(app, ui, "option:glowComposite") {
            use lcc_develop::GlowComposite as G;
            let modes = [(G::Screen, "glow composite|Screen", "screen"), (G::Add, "glow composite|Add", "add")];
            let items: Vec<(&str, &str)> = modes.iter().map(|(_, l, k)| (*l, *k)).collect();
            let active = modes.iter().position(|(v, _, _)| *v == d.glow.mode);
            let chosen = enum_chooser(ui, "glowComposite", &items, active, Some("Mode"), 2);
            if let Some((mode, ..)) = chosen.and_then(|i| modes.get(i)) {
                merge_setting(app, ui.ctx(), &GLOW_MODE, serde_json::to_value(mode).unwrap_or_default());
            }
        }
        for c in ["glow.amount", "glow.threshold", "glow.spread", "glow.gain", "glow.gamma", "glow.ratio", "glow.recovery"] {
            let enabled = c == "glow.amount" || d.glow.amount != 0.0;
            control(app, ui, d, c, enabled);
        }
    });
    card_group(ui, "Grain", true, |ui| {
        // process V7's particle grain has its own controls (OneSlips); earlier processes render the
        // value-noise grain, which only reads Amount, Size and Roughness
        let particles = d.process.process() >= lcc_develop::Process::V7;
        let grain: &[&str] = if particles {
            &["grain.amount", "grain.size", "grain.sizeVariation", "grain.roughness", "grain.clumping", "grain.color", "grain.response", "grain.seed"]
        } else {
            &["grain.amount", "grain.size", "grain.roughness"]
        };
        for c in grain {
            control(app, ui, d, c, *c == "grain.amount" || d.grain.amount != 0.0);
        }
    });
    end_pad(ui);
}

fn calibration_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    card_group(ui, "Shadows", true, |ui| {
        control_short(app, ui, d, "calibration.shadowsTint", true);
    });
    for (title, k) in [("Red Primary", "red"), ("Green Primary", "green"), ("Blue Primary", "blue")] {
        card_group(ui, title, true, |ui| {
            control_short(app, ui, d, &format!("calibration.{k}Hue"), true);
            control_short(app, ui, d, &format!("calibration.{k}Sat"), true);
        });
    }
    end_pad(ui);
}

fn plugin_filters_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    super::plugin_filters::section_body(app, ui, d);
}

/// A tick box row: in the new look in the control column, elsewhere egui's checkbox. True when changed.
fn check_row(ui: &mut egui::Ui, reg: &str, text: &str, value: &mut bool) -> bool {
    if crate::look::active(ui.ctx()) {
        if let Some(on) = look_rows::tick_row(ui, reg, crate::i18n::tr(text), *value) {
            *value = on;
            return true;
        }
        return false;
    }
    ui.checkbox(value, crate::i18n::tr(text)).changed()
}

/// The words of the highlight reconstruction methods in the order of the `sensor.highlightMode` control's values (0 Rebuild,
/// 1 Inpaint Opposed, 2 Guided Laplacian), each with the method the renderer takes the value as. One list for the combo of
/// the Classic panel and the Compact row; a test holds it to the control's range and to the renderer's reading of each value.
pub(crate) const HIGHLIGHT_MODES: [(lcc_raw::highlight::Mode, &str); 3] = [
    (lcc_raw::highlight::Mode::Rebuild, "Rebuild"),
    (lcc_raw::highlight::Mode::Opposed, "Inpaint Opposed"),
    (lcc_raw::highlight::Mode::Laplacian, "Guided Laplacian"),
];

/// What the highlight combo says on hover.
pub(crate) const HIGHLIGHT_TIP: &str = "How clipped highlights are rebuilt: Rebuild uses the colour of reliable detail nearby; Inpaint Opposed and Guided Laplacian are darktable's methods";

/// The translated name of highlight method `i` (the first one for an index that is none).
pub(crate) fn highlight_name(i: usize) -> &'static str {
    crate::i18n::tr(HIGHLIGHT_MODES.get(i).map_or("Rebuild", |(_, name)| name))
}

/// The highlight methods as the items of a menu, the one in use ticked: the index of the one picked (not of the one in use).
/// Each item is registered `item:sensor.highlightMode-<index>`.
pub(crate) fn highlight_menu(ui: &mut egui::Ui, current: usize) -> Option<usize> {
    let mut chosen = None;
    for i in 0..HIGHLIGHT_MODES.len() {
        let r = ui.pick_label(i == current, highlight_name(i));
        register(ui.ctx(), format!("item:sensor.highlightMode-{i}"), r.rect);
        if r.clicked() && i != current {
            chosen = Some(i);
        }
    }
    chosen
}

/// A control value for a tick: 1 on, 0 off.
pub(crate) fn bool_value(on: bool) -> f64 {
    f64::from(u8::from(on))
}

/// What the Detail section's hot-pixel rows change.
pub(crate) enum PixelEdit {
    /// Remove Hot Pixels (single outlier photosites, replaced in the raw mosaic).
    Outliers(bool),
    /// Fix Hot and Dead Pixels (the camera's pixel map and the clear ones in the photo).
    Fix(bool),
    /// The highlight reconstruction method, by index into [`HIGHLIGHT_MODES`].
    Highlight(usize),
}

/// Makes one change of the hot-pixel rows, as the Classic block and the Compact rows both do.
pub(crate) fn edit_pixels(app: &mut LccApp, ctx: &egui::Context, edit: PixelEdit) {
    match edit {
        PixelEdit::Outliers(on) => {
            merge_setting(app, ctx, &REMOVE_HOT_PIXELS, json!(on));
        }
        PixelEdit::Fix(on) => {
            app.run_reported(ctx, "develop.set", json!({"control": "sensor.pixelFix", "value": bool_value(on)}));
        }
        PixelEdit::Highlight(i) => {
            app.run_reported(ctx, "develop.set", json!({"control": "sensor.highlightMode", "value": i as f64}));
        }
    }
}

/// The line under the pixel ticks, when the fix is on and found something to say: how many pixels were fixed in this photo
/// and how many of them the camera's map already knew.
pub(crate) fn pixel_fix_note(app: &LccApp, id: PhotoId) -> Option<String> {
    let px = app.session.source_info(id).pixels.filter(|p| p.on)?;
    let label = px.body.as_deref().map(lcc_engine::sensor_maps::body_label).unwrap_or_default();
    Some(if label.is_empty() {
        crate::i18n::tr_format!("{} fixed in this photo", px.found).to_string()
    } else {
        crate::i18n::tr_format!("{} fixed: {} known for camera {}, {} found in this photo", px.from_map + px.found, px.from_map, label, px.found)
            .to_string()
    })
}

/// Lens Corrections' two ticks, the lens note and the lens pickers.
fn lens_checks(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, has_lens: bool) {
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 4, bottom: 4 }, 3, 3)).show(ui, |ui| {
        let mut ca = d.optics.remove_ca;
        if check_row(ui, "optics.removeCa", "Remove Chromatic Aberration", &mut ca) {
            merge_setting(app, ui.ctx(), &REMOVE_CA, json!(ca));
        }
        let mut lp = d.optics.lens_profile;
        if check_row(ui, "optics.lensProfile", "Enable Lens Corrections", &mut lp) {
            merge_setting(app, ui.ctx(), &LENS_CORRECTIONS, json!(lp));
        }
        if lp {
            lens_note(app, ui, id, has_lens);
            lens_picker(app, ui, id, d);
        }
    });
}

/// The quiet line under the lens controls: what photos imported from now on start from, and Save as….
fn lens_default_row(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    // What photos imported from now on start from, and one action that makes these settings it
    // (issue #148: the two checkboxes above reset on every photo, so a batch wants a default).
    // One quiet line under the lens controls (issue #346: it used to split them from the sliders).
    egui::Frame::NONE
        .inner_margin(if crate::look::active(ui.ctx()) {
            egui::Margin::ZERO
        } else {
            crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 4 }, 2, 3)
        })
        .show(ui, |ui| {
            let photo_camera = app.session.catalog.photo(id).map(|p| p.meta.camera.trim().to_string()).unwrap_or_default();
            let current = {
                let defaults = &app.session.import_defaults;
                if defaults.per_camera && !photo_camera.is_empty() {
                    defaults.cameras.iter().find(|c| c.camera.eq_ignore_ascii_case(&photo_camera)).and_then(|c| c.preset.clone())
                } else {
                    defaults.raw_preset.clone()
                }
            };
            let (starts_from, suggested) = match current.as_deref().and_then(|pid| app.session.presets.iter().find(|p| p.id == pid)) {
                Some(p) => (crate::i18n::builtin_label(&p.name, p.builtin).to_string(), if p.builtin { String::new() } else { p.name.clone() }),
                None => (crate::i18n::tr("{app} Default").to_string(), String::new()),
            };
            let reach = crate::i18n::tr("Photos imported from now on; photos already in the catalog keep theirs.");
            if crate::look::active(ui.ctx()) {
                if look_rows::start_from_row(ui, &starts_from, reach) {
                    app.ui.dialog = Some(crate::state::Dialog::NewPhotoDefault { name: suggested });
                }
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(crate::i18n::tr("New photos start from")).small().weak()).on_hover_text(reach);
                ui.label(RichText::new(starts_from).small()).on_hover_text(reach);
                if text_button(ui, "opticsNewPhotoDefault", "Save as…", false).on_hover_text(reach).clicked() {
                    app.ui.dialog = Some(crate::state::Dialog::NewPhotoDefault { name: suggested });
                }
            });
        });
}

/// The tool profile drop-down's list: the profiles, then Edit Tool Profiles….
pub(super) fn tool_profile_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    ui.set_min_width(160.0);
    let active = app.ui.settings.tool_profiles.active().id.clone();
    let all: Vec<(String, String)> = app.ui.settings.tool_profiles.all().map(|p| (p.id.clone(), p.label())).collect();
    let mut pick = None;
    for (pid, label) in &all {
        let r = ui.pick_label(*pid == active, label);
        register(ui.ctx(), format!("toolProfileMenu:{pid}"), r.rect);
        if r.clicked() {
            pick = Some(pid.clone());
        }
    }
    ui.separator();
    let r = ui.button(crate::i18n::tr("Edit Tool Profiles…"));
    register(ui.ctx(), "toolProfileMenu:settings", r.rect);
    if r.clicked() {
        app.run_reported(ui.ctx(), "app.settings", json!({"tab": "develop"}));
    }
    if let Some(pid) = pick {
        app.run_reported(ui.ctx(), "view.toolProfile", json!({"id": pid}));
    }
}

fn tool_profile_row(app: &mut LccApp, ui: &mut egui::Ui, line: bool) {
    if crate::look::active(ui.ctx()) {
        look_rows::tool_row(app, ui);
        return;
    }
    let t = Tokens::get(ui.ctx());
    let m = crate::widgets::row_margin;
    let name = app.ui.settings.tool_profiles.active().label();
    egui::Frame::NONE.inner_margin(m(ui, egui::Margin { left: 12, right: 12, top: 4, bottom: 4 }, 2, 2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_height(crate::widgets::DENSE_ROW_H - 4.0);
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(egui::RichText::new(crate::i18n::tr("Tools:")).font(t.font(11.0)).color(t.text_dim));
            let gear = 20.0;
            let max = ui.available_width() - gear - ui.spacing().item_spacing.x;
            let r = crate::widgets::dropdown_within(ui, "toolProfile", &name, t.font(12.0), t.text_label, max)
                .on_hover_text(crate::i18n::tr("Tool profile: which groups and sliders the panel shows"));
            egui::Popup::menu(&r).show(|ui| tool_profile_menu(app, ui));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::widgets::icon_button(
                    ui,
                    "toolProfileSettings",
                    Icon::Gear,
                    vec2(gear, gear),
                    false,
                    true,
                    crate::i18n::tr("Edit Tool Profiles…"),
                )
                .clicked()
                {
                    app.run_reported(ui.ctx(), "app.settings", json!({"tab": "develop"}));
                }
            });
        });
    });
    if line {
        divider(ui);
    }
}

fn custom_control(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, raw: bool) {
    match id {
        "wb.temp" if !raw => {
            let out = slider(ui, &REL_TEMP, k_to_rel(d.wb.temp), true, None);
            apply_slider_out_in(app, ui.ctx(), &REL_TEMP, out, |app, v| app.run("develop.set", json!({"control": "wb.temp", "value": rel_to_k(v)})));
        }
        "wb.tint" if !raw => {
            let out = slider(ui, &REL_TINT, d.wb.tint.clamp(-100.0, 100.0), true, None);
            apply_slider_out_in(app, ui.ctx(), &REL_TINT, out, |app, v| app.run("develop.set", json!({"control": "wb.tint", "value": v})));
        }
        _ => draw_control(app, ui, d, id, true, None),
    }
}

fn header_rows(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, preview_only: Option<&str>, browse: bool) {
    if browse || shown_here(app, ui, "option:treatment") {
        treatment_row(app, ui, id, d, browse);
    }
    if crate::look::active(ui.ctx()) && shown_here(app, ui, "option:cameraProfile") {
        look_rows::camera_profile_row(app, ui, id, d);
    }
    header_notices(app, ui, id, d, preview_only);
}

fn treatment_row(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, browse: bool) {
    let t = Tokens::get(ui.ctx());
    let dense = t.dense;
    let m = crate::widgets::row_margin;
    // header: Edit (Reset sits in the bar under the panels, issue #116), then Lightroom Classic's Basic button row:
    // Auto, B&W | HDR (issue #124). Compact: no title (the tool row says which panel this is), the
    // buttons on one row of the panel's row height
    if crate::look::active(ui.ctx()) {
        look_rows::treatment_row(app, ui, id, d, browse);
    } else {
        egui::Frame::NONE.inner_margin(m(ui, egui::Margin { left: 12, right: 16, top: 6, bottom: 6 }, 3, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_height(crate::widgets::DENSE_ROW_H - 2.0);
                if browse {
                    let size = if dense { 20.0 } else { 24.0 };
                    if crate::widgets::icon_button(
                        ui,
                        "profileBrowser",
                        Icon::ProfileGrid,
                        vec2(size, size),
                        false,
                        true,
                        crate::i18n::tr("Browse Profiles"),
                    )
                    .clicked()
                    {
                        app.run_reported(ui.ctx(), "panel.profiles", json!({}));
                    }
                }
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = if dense { 4.0 } else { 8.0 };
                    if text_button(ui, "hdr", crate::i18n::tr("HDR"), d.hdr.enabled).on_hover_text(hdr_button_tip(app.hdr_display_sdr)).clicked() {
                        app.run_reported(ui.ctx(), "develop.hdr", json!({"enabled": !d.hdr.enabled}));
                    }
                    let (sep, _) = ui.allocate_exact_size(vec2(1.0, if dense { 14.0 } else { 18.0 }), Sense::hover());
                    ui.painter().vline(sep.center().x, sep.y_range(), egui::Stroke::new(1.0, t.button_border));
                    let bw = crate::is_bw(d);
                    if text_button(ui, "treatment-bw", crate::i18n::tr("B&W"), bw).on_hover_text(crate::i18n::tr("Black & White")).clicked() {
                        app.run_reported(ui.ctx(), "develop.treatment", json!({"bw": !bw}));
                    }
                    let applied = app.session.auto_is_current(id);
                    let r = ui.add_enabled_ui(!applied, |ui| text_button(ui, "auto", crate::i18n::tr("Auto"), false)).inner;
                    if r.clicked() {
                        app.run_reported(ui.ctx(), "develop.auto", json!({}));
                    }
                });
            });
        });
    }
}

fn header_notices(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, preview_only: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    let dense = t.dense;
    let m = crate::widgets::row_margin;
    if let Some(why) = &preview_only {
        let reload = egui::Frame::NONE
            .inner_margin(m(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 12 }, 0, 4))
            .show(ui, |ui| crate::widgets::preview_only_notice(ui, "edit", why))
            .inner;
        if reload {
            reload_preview_only(app, ui.ctx(), id);
        }
    }
    let n = app.session.selection.ids.len();
    if n > 1 && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid) {
        quick_develop(app, ui, n);
    }
    if app.session.auto_sync && n > 1 {
        egui::Frame::NONE.inner_margin(m(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 10 }, 0, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr_format!("Auto Sync: edits apply to {n} photos", n = n)).color(t.accent).size(12.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if text_button(ui, "autoSyncOff", crate::i18n::tr("Turn Off"), false).clicked() {
                        app.run_reported(ui.ctx(), "develop.autoSync", json!({"on": false}));
                    }
                });
            });
        });
    }
    if d.profile.id != lcc_develop::DEFAULT_LOOK {
        control(app, ui, d, "profile.amount", true);
        ui.add_space(if dense { 2.0 } else { 6.0 });
    }
    let facts = app.session.media.profile_facts(id);
    if facts.local_tone {
        egui::Frame::NONE.inner_margin(m(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 10 }, 0, 3)).show(ui, |ui| {
            let mut on = d.profile.camera_local_tone;
            let r = ui.checkbox(&mut on, crate::i18n::tr("Camera local tone mapping"));
            crate::widgets::register(ui.ctx(), "check:profile.cameraLocalTone", r.rect);
            if r.on_hover_text(crate::i18n::tr("Apply the local tone mapping stored in the raw (Apple ProRAW), as the camera renders it")).changed() {
                merge_setting(app, ui.ctx(), &CAMERA_LOCAL_TONE, json!(on));
            }
        });
    }
    let camera = app.session.catalog.photo(id).filter(|p| p.develops_raw()).map(|p| p.meta.camera.clone()).unwrap_or_default();
    // the colour comes from the camera profile while the photo has one, so there is nothing to choose
    let profiled = app.session.catalog.photo(id).is_some_and(|p| lcc_engine::camera_profiles::photo_profile(p).is_some());
    let seen_key = egui::Id::new("profile.colorimetricCameras");
    if facts.colorimetric && !camera.is_empty() {
        ui.ctx().data_mut(|data| data.get_temp_mut_or_default::<std::collections::BTreeSet<String>>(seen_key).insert(camera.clone()));
    }
    let pending = !facts.colorimetric
        && !facts.known
        && !camera.is_empty()
        && ui.ctx().data(|data| data.get_temp::<std::collections::BTreeSet<String>>(seen_key).is_some_and(|s| s.contains(&camera)));
    if !profiled && (facts.colorimetric || pending) {
        egui::Frame::NONE.inner_margin(m(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 10 }, 0, 3)).show(ui, |ui| {
            let mut on = d.profile.camera_colour == lcc_develop::CameraColour::Colorimetric;
            if pending {
                let r = ui.add_enabled(false, egui::Checkbox::new(&mut on, crate::i18n::tr("Calibrated camera colour")));
                crate::widgets::register(ui.ctx(), "check:profile.cameraColour.pending", r.rect);
                return;
            }
            let r = ui.checkbox(&mut on, crate::i18n::tr("Calibrated camera colour"));
            crate::widgets::register(ui.ctx(), "check:profile.cameraColour", r.rect);
            let tip = "Start from the colour measured for this camera model instead of the look fitted to the camera's JPEG";
            if r.on_hover_text(crate::i18n::tr(tip)).changed() {
                let colour = if on { lcc_develop::CameraColour::Colorimetric } else { lcc_develop::CameraColour::Auto };
                merge_setting(app, ui.ctx(), &CAMERA_COLOUR, json!(colour));
            }
        });
    }
    if app.session.catalog.photo(id).is_some_and(|p| p.develops_raw()) {
        base_curve_row(app, ui, id, d);
    }
}

const BASE_CURVES_SHOWN: usize = 200;

const BASE_CURVES_FILTER_FROM: usize = 8;

/// Whether the base curve list has a filter box: from the ninth curve on.
pub(crate) fn base_curve_filter_shown(listed: usize) -> bool {
    listed > BASE_CURVES_FILTER_FROM
}

/// The rows of the base curve list for `filter` (any case, matched in the file stem): the first [`BASE_CURVES_SHOWN`] of the
/// curves that match, and how many more match beyond them. The filter reaches the curves the cap hides.
pub(crate) fn base_curve_rows<'a>(curves: &'a [lcc_engine::base_curves::Listed], filter: &str) -> (Vec<&'a lcc_engine::base_curves::Listed>, usize) {
    let f = filter.to_lowercase();
    let mut matching: Vec<&lcc_engine::base_curves::Listed> = curves.iter().filter(|c| f.is_empty() || c.stem.to_lowercase().contains(&f)).collect();
    let hidden = matching.len().saturating_sub(BASE_CURVES_SHOWN);
    matching.truncate(BASE_CURVES_SHOWN);
    (matching, hidden)
}

/// What Refresh says of the curve files it could not use (`base_curves::refresh`'s reasons, one per file): the count and the first
/// few reasons; `None` when every file was read.
pub(crate) fn base_curve_refresh_notice(warnings: &[String]) -> Option<String> {
    const SHOWN: usize = 3;
    if warnings.is_empty() {
        return None;
    }
    let mut reasons = warnings.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join("; ");
    if warnings.len() > SHOWN {
        reasons.push('…');
    }
    Some(crate::i18n::tr_format!("Base curve files not used ({n}): {reasons}", n = warnings.len(), reasons = reasons).to_string())
}

pub(crate) const BASE_CURVE_OPTION: &str = "option:baseCurve";

pub(crate) fn base_curve_row_shown(profile_shows: bool, curve_set: bool, curves_listed: usize) -> bool {
    (profile_shows || curve_set) && (curve_set || curves_listed > 0)
}

/// The installed base curves for `camera` ([`lcc_engine::base_curves::list_for`]), made again only when the installed set changes
/// (a new folder scan, a changed file): listing them hashes every bundled curve's text once per installed curve, which the row
/// would otherwise do every frame.
fn base_curves_for(camera: &str) -> std::sync::Arc<Vec<lcc_engine::base_curves::Listed>> {
    use std::hash::{Hash, Hasher};
    thread_local! {
        static LAST: std::cell::RefCell<Option<(u64, std::sync::Arc<Vec<lcc_engine::base_curves::Listed>>)>> = const { std::cell::RefCell::new(None) };
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    camera.hash(&mut h);
    for e in lcc_develop::base_curve::library() {
        (e.id.as_str(), e.hash).hash(&mut h);
    }
    let key = h.finish();
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        match last.as_ref() {
            Some((k, listed)) if *k == key => listed.clone(),
            _ => {
                let listed = std::sync::Arc::new(lcc_engine::base_curves::list_for(camera));
                *last = Some((key, listed.clone()));
                listed
            }
        }
    })
}

fn base_curve_row(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings) {
    let camera = app.session.catalog.photo(id).map(|p| p.meta.camera.clone()).unwrap_or_default();
    let curves = base_curves_for(&camera);
    let current = d.profile.base_curve.clone();
    if !base_curve_row_shown(shown_here(app, ui, BASE_CURVE_OPTION), !current.is_empty(), curves.len()) {
        return;
    }
    let m = crate::widgets::row_margin;
    let mut picked: Option<String> = None;
    let mut refreshed: Option<Vec<String>> = None;
    egui::Frame::NONE.inner_margin(m(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 10 }, 0, 3)).show(ui, |ui| {
        let stem = current.strip_prefix(lcc_develop::base_curve::ID_PREFIX).unwrap_or(&current).to_string();
        let selected = if current.is_empty() {
            crate::i18n::tr("Default").to_string()
        } else if curves.iter().any(|c| c.id == current) {
            stem.clone()
        } else {
            format!("{stem} (missing)")
        };
        ui.horizontal(|ui| {
            ui.label(crate::i18n::tr("Base curve"));
            let r = crate::widgets::combo_box("profile.baseCurve").selected_text(selected).width(180.0).show_ui(ui, |ui| {
                let filter_id = egui::Id::new("profile.baseCurve.filter");
                let mut filter: String = ui.ctx().data(|data| data.get_temp(filter_id)).unwrap_or_default();
                if base_curve_filter_shown(curves.len()) {
                    ui.add(egui::TextEdit::singleline(&mut filter).hint_text(crate::i18n::tr("Filter")));
                    ui.ctx().data_mut(|data| data.insert_temp(filter_id, filter.clone()));
                } else {
                    filter.clear();
                }
                if ui.pick_label(current.is_empty(), crate::i18n::tr("Default")).clicked() {
                    picked = Some(String::new());
                }
                let (rows, hidden) = base_curve_rows(&curves, &filter);
                for c in rows {
                    let mut label = if c.unsupported.is_some() { format!("{} (not supported)", c.stem) } else { c.stem.clone() };
                    if c.bundled {
                        label = format!("{label} · {}", crate::i18n::tr("built in"));
                    }
                    if ui.pick_label(c.id == current, label).clicked() {
                        picked = Some(c.id.clone());
                    }
                }
                if hidden > 0 {
                    ui.weak(crate::i18n::tr_format!("{n} more…", n = hidden).to_string());
                }
                if let Some(folder) = lcc_engine::base_curves::dir() {
                    let hint = crate::i18n::tr_format!("Your own curve files go in {folder}", folder = folder.display().to_string());
                    ui.add(egui::Label::new(egui::RichText::new(hint.to_string()).size(11.0).weak()).wrap());
                }
                if ui.button(crate::i18n::tr("Refresh")).clicked() {
                    refreshed = Some(lcc_engine::base_curves::refresh());
                }
            });
            crate::widgets::register(ui.ctx(), "combo:profile.baseCurve", r.response.rect);
        });
        if let Some(why) = lcc_pipeline::finish::base_curve_problem(d, true) {
            ui.label(egui::RichText::new(why).color(ui.visuals().warn_fg_color).size(12.0));
        }
    });
    if let Some(notice) = refreshed.as_deref().and_then(base_curve_refresh_notice) {
        app.toast(ui.ctx(), notice);
    }
    if let Some(id) = picked {
        merge_setting(app, ui.ctx(), &BASE_CURVE, json!(id));
    }
}

pub(crate) fn profile_row_names(app: &LccApp, id: PhotoId, d: &DevelopSettings) -> (String, Option<String>) {
    let look = app.session.profile_info(&d.profile.id).map(|(name, _)| name).unwrap_or("Color");
    let look = crate::i18n::profile_label(&d.profile.id, look).to_string();
    let Some(photo) = app.session.catalog.photo(id) else { return (look, None) };
    let Some(camera) = lcc_engine::camera_profiles::photo_profile(photo) else { return (look, None) };
    let camera_name = if camera.name.trim().is_empty() { camera.model.clone() } else { camera.name.clone() };
    if d.keeps_camera_look() && camera.has_look() {
        return (camera_name, None);
    }
    (look, Some(crate::i18n::tr_format!("on {calibration}", calibration = camera_name).to_string()))
}

pub(crate) fn shown_camera_profile_options(hidden: &[String], camera: &str, current: &str) -> Vec<(String, String)> {
    let mut options = camera_profile_options(camera);
    options.retain(|(o, _)| o == current || !hidden.iter().any(|h| h == o));
    options
}

pub(crate) fn camera_profile_options(camera: &str) -> Vec<(String, String)> {
    let default_name = match lcc_raw::dcp::resolve_camera("", camera) {
        Some(p) => format!("{} ({})", crate::i18n::tr("Camera default"), p.name),
        None => crate::i18n::tr("Camera default (built-in)").to_string(),
    };
    let mut options: Vec<(String, String)> = vec![(String::new(), default_name), ("lc".into(), crate::i18n::tr("Built-in colour").to_string())];
    for (pid, p) in lcc_raw::dcp::library() {
        if lcc_raw::dcp::covers_model(&p.model, camera) {
            let name = if p.name.is_empty() { pid.trim_start_matches("dcp:").to_string() } else { p.name.clone() };
            options.push((pid, name));
        }
    }
    if let Some(cal) = lcc_raw::dcp::calibrated_for_camera(camera) {
        options.extend(cal.looks.iter().map(|(pid, p)| (pid.clone(), p.name.clone())));
    }
    options
}

pub fn sub_title(ui: &mut egui::Ui, title: &str) {
    let t = Tokens::get(ui.ctx());
    if t.dense {
        // Compact: a quiet caption (dim 11 pt) on the rows' left margin, a hairline after it to the
        // right margin, so a group reads as one without a loud label (LAYOUT-DENSE, ported from OneSlips)
        // the new look: the group's name at the head of the control column, no line after it
        let s = crate::look::style_of(ui);
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), s.grid.caption_first), Sense::hover());
        let cols = s.cols(r.width());
        crate::look::Draw::of(ui).caption(&cols, r.left(), r.top(), crate::i18n::tr(title));
        return;
    }
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 12.0, r.center().y + 2.0), Align2::LEFT_CENTER, crate::i18n::tr(title), t.semibold(11.75), t.text_label);
}

/// Why Lens Blur's Clear Focus and Bokeh are off while Apply is unticked: they would switch it on.
const LENS_BLUR_OFF_TIP: &str = "Tick Apply first: changing this would switch Lens Blur on";

fn lens_blur_body(app: &mut LccApp, ui: &mut egui::Ui, _: &Cx, d: &DevelopSettings) {
    let lb = &d.lens_blur;
    let dim = Tokens::get(ui.ctx()).text_dim;
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 4, bottom: 4 }, 3, 3)).show(ui, |ui| {
        let mut on = lb.enabled;
        if super::settings::check(ui, "lensBlur.enabled", &mut on, "Apply") {
            app.run_reported(ui.ctx(), "lensBlur.set", json!({"enabled": on}));
        }
        let note = if lcc_pipeline::depth_model::has_depth_model() {
            "Depth: estimated by the depth model."
        } else {
            "Depth: estimated from the subject. Download the depth model (AI Models) for a real depth map."
        };
        ui.label(egui::RichText::new(crate::i18n::tr(note)).size(11.0).color(dim));
        ui.add_space(4.0);
        let picking = app.ui.tool == "lensFocus";
        if crate::widgets::text_button(ui, "lensBlurFocus", "Focus Picker", picking)
            .on_hover_text(crate::i18n::tr("Click the photo to keep that distance sharp; drag to average an area"))
            .clicked()
        {
            app.ui.tool = if picking { String::new() } else { "lensFocus".into() };
        }
        if lb.focus.is_some() {
            ui.add_space(2.0);
            // (any change of Lens Blur's settings switches it on: while Apply is unticked these two would do that by the way)
            let clear = ui.add_enabled_ui(lb.enabled, |ui| crate::widgets::text_button(ui, "lensBlurClearFocus", "Clear Focus", false)).inner;
            if clear.on_disabled_hover_text(crate::i18n::tr(LENS_BLUR_OFF_TIP)).clicked() {
                app.run_reported(ui.ctx(), "lensBlur.set", json!({"focus": null}));
            }
        }
    });
    control(app, ui, d, "lensBlur.amount", lb.enabled);
    control(app, ui, d, "lensBlur.boost", lb.enabled);
    sub_title(ui, crate::i18n::tr("Bokeh"));
    let shapes = lcc_develop::BokehShape::ALL;
    let items: Vec<(&str, &str)> = shapes.iter().map(|b| (b.label(), b.name())).collect();
    let mut chosen = None;
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 4 }, 2, 3)).show(ui, |ui| {
        let out = ui.add_enabled_ui(lb.enabled, |ui| {
            crate::widgets::segmented(ui, "lensBlurBokeh", &items, shapes.iter().position(|b| *b == lb.bokeh), shapes.len())
        });
        if !lb.enabled {
            out.response.on_hover_text(crate::i18n::tr(LENS_BLUR_OFF_TIP));
        }
        chosen = out.inner;
    });
    if let Some(b) = chosen.and_then(|i| shapes.get(i)) {
        app.run_reported(ui.ctx(), "lensBlur.set", json!({"bokeh": b.name()}));
    }
    sub_title(ui, crate::i18n::tr("Focal Range"));
    control(app, ui, d, "lensBlur.focalDistance", lb.enabled && lb.focus.is_none());
    control(app, ui, d, "lensBlur.focalRange", lb.enabled);
    control(app, ui, d, "lensBlur.focusSize", lb.enabled && lb.focus.is_some());
    super::lens_blur::brush_refinement(app, ui, lb);
    ui.add_space(8.0);
}

/// A group of rows with its name: in the new look a sunken card with the name at the head of the control
/// column ([`crate::look::rows::card`]); otherwise the sub-title and then the rows.
pub fn group<R>(ui: &mut egui::Ui, title: Option<&str>, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if crate::look::dense(ui).is_some() {
        return crate::look::rows::card(ui, title.map(crate::i18n::tr), add).inner;
    }
    if let Some(title) = title {
        sub_title(ui, title);
    }
    add(ui)
}

/// An Edit section's header: its section, its panel, and what the header shows.
struct Head<'a> {
    key: &'a str,
    panel: PanelId,
    title: &'a str,
    /// The eye switch is on the header.
    switch: bool,
    badge: Option<&'a str>,
}

/// A section of the Edit stack: its header (fold, Alt-click solo, the eye, dragged to move the panel, the panels'
/// menu), then its body while it is open.
fn section_with(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    d: &DevelopSettings,
    head: &Head,
    body: impl FnOnce(&mut LccApp, &mut egui::Ui, &DevelopSettings),
) {
    let id = head.key;
    if !shown_here_group(app, ui, id) {
        return;
    }
    let open = app.ui.section_open(id);
    let (resp, toggled) = crate::widgets::section_header_draggable(ui, id, head.title, open, head.switch.then(|| eye_on(d, id)), head.badge);
    crate::panels::classic::drag_to_reorder(app, ui, head.panel, DEVELOP_EDIT, resp.rect, &resp);
    let blocked = blocked_for_video(app, id);
    let resp = if blocked { resp.on_hover_text(crate::i18n::tr(crate::video_ui::NOT_FOR_VIDEO)) } else { resp };
    if let Some(on) = toggled.filter(|_| !blocked) {
        set_eye(app, ui.ctx(), id, on);
    } else if resp.clicked() {
        let solo = ui.input(|i| i.modifiers.alt);
        // (`section.<id>` exists for every id of SECTIONS)
        app.run_reported(ui.ctx(), &format!("section.{id}"), json!({"solo": solo}));
    }
    crate::panels::classic::header_menu(app, &resp, crate::module::Edge::Right);
    if open {
        // the new look: one pad under the bar
        if let Some(s) = crate::look::dense(ui) {
            ui.add_space(s.grid.step);
        }
        crate::video_ui::video_gate(ui, blocked, |ui| body(app, ui, d));
    }
}

/// A fold-out row inside a section: the kit's bar with its chevron at the left in the new look,
/// the flyout row elsewhere.
fn fold_row(ui: &mut egui::Ui, id: &str, title: &str, icon: Icon, open: bool) -> egui::Response {
    if crate::look::active(ui.ctx()) { look_rows::fold_row(ui, id, title, open) } else { flyout_row(ui, id, title, icon, open) }
}

/// The triangle of a clipping indicator, pointing out of the plot: left for the shadows, right for the highlights.
fn paint_clip_triangle(p: &egui::Painter, rect: Rect, shadows: bool, color: Color32, lit: bool) {
    let c = rect.center();
    let (w, h) = (7.0, 8.0);
    let pts = if shadows {
        vec![pos2(c.x - w, c.y), pos2(c.x + w * 0.6, c.y - h), pos2(c.x + w * 0.6, c.y + h)]
    } else {
        vec![pos2(c.x + w, c.y), pos2(c.x - w * 0.6, c.y - h), pos2(c.x - w * 0.6, c.y + h)]
    };
    if lit {
        p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
    } else {
        p.add(egui::Shape::closed_line(pts, Stroke::new(1.2, color)));
    }
}

pub(crate) fn preview_histogram(app: &LccApp, id: PhotoId) -> Option<lcc_raster::Histogram> {
    app.renderer
        .textures
        .get(&Slot::Main)
        .filter(|t| t.photo == id)
        .and_then(|t| t.histogram.clone())
        .or_else(|| app.renderer.textures.get(&Slot::Thumb(id)).and_then(|t| t.histogram.clone()))
}

const PANEL_HISTOGRAM_EDGE: usize = 512;

pub(crate) fn panel_render_histogram(app: &mut LccApp, id: PhotoId, mode: lcc_raster::HistogramMode, hist: Option<Histogram>) -> Option<Histogram> {
    if hist.as_ref().is_some_and(|h| !mode.is_waveform() || h.has_waveform()) {
        return hist;
    }
    let edge = PANEL_HISTOGRAM_EDGE;
    let Some(job) = app.session.render_job(id, edge, edge, false, app.ui.right != RightPanel::Crop) else { return hist };
    let job = app.renderer.job_for(Slot::PanelHistogram, job);
    match &app.renderer.panel_histogram {
        Some((photo, key, h)) if *photo == id && *key == job.key => Some(h.clone()),
        kept => {
            let stale = kept.as_ref().filter(|(photo, _, _)| *photo == id).map(|(_, _, h)| h.clone());
            app.renderer.request(Slot::PanelHistogram, job, 40);
            stale.or(hist)
        }
    }
}

/// The most stops of HDR range the histogram draws a band and a divider for (the engine's own ranges are a handful).
const HDR_STOPS_DRAWN: usize = 64;

/// How many bands the HDR part of the histogram is drawn in: its stops, rounded, from 1 to [`HDR_STOPS_DRAWN`] (a count that is none,
/// or huge, from a damaged cache word must not make the panel draw for ever).
pub(crate) fn hdr_stop_count(b: lcc_raster::HdrBins) -> usize {
    (b.stops.round().max(1.0) as usize).min(HDR_STOPS_DRAWN)
}

/// Where the HDR range starts across the plot (the split is a bin from 2 to 255, as the bins read it).
fn hdr_split_x(plot: Rect, b: lcc_raster::HdrBins) -> f32 {
    plot.left() + plot.width() * b.from.clamp(2, 255) as f32 / 255.0
}

/// The last HDR histogram an HDR edit drew, with the photo it was of: one slot, so leaving a photo leaves nothing behind (and
/// coming back to it shows nothing until its own render has arrived, never the one it had before).
type SteadyHdr = (PhotoId, Histogram);

pub(crate) fn steady_hdr_histogram(ctx: &egui::Context, id: PhotoId, hdr_edit: bool, hist: Option<Histogram>) -> Option<Histogram> {
    let key = egui::Id::new("hdrHistogram");
    match hist {
        Some(h) if hdr_edit && h.hdr.is_some() => {
            ctx.data_mut(|d| d.insert_temp::<SteadyHdr>(key, (id, h.clone())));
            Some(h)
        }
        h if hdr_edit => ctx.data(|d| d.get_temp::<SteadyHdr>(key)).filter(|(photo, _)| *photo == id).map(|(_, held)| held).or(h),
        Some(h) if h.hdr.is_some() => Some(Histogram { hdr: None, ..h }),
        h => h,
    }
}

const HISTOGRAM_HOLD_S: f64 = 0.25;

/// The live HDR histogram a drag just ended on, kept for a moment (see [`HISTOGRAM_HOLD_S`]): the photo, the render it was of, the
/// histogram and when it was last live. One slot, as [`SteadyHdr`].
type HeldHdr = (PhotoId, Option<u64>, Histogram, f64);

fn current_histogram(app: &LccApp, ctx: &egui::Context, id: PhotoId, hdr_edit: bool) -> Option<Histogram> {
    let interacting = app.session.interaction.is_some();
    let loupe_live = interacting && !super::detail::adjust_drafts(app) && !super::detail::hdr_shown(app);
    let live = app.renderer.live_hdr_histogram.as_ref().filter(|l| interacting && hdr_edit && !loupe_live && l.0 == id).map(|l| l.2.clone());
    let hold = egui::Id::new("histogramHold");
    let now = ctx.input(|i| i.time);
    let main_key = app.renderer.textures.get(&Slot::Main).filter(|t| t.photo == id).map(|t| t.key);
    let live = match live {
        Some(h) => {
            ctx.data_mut(|d| d.insert_temp::<HeldHdr>(hold, (id, main_key, h.clone(), now)));
            Some(h)
        }
        None if !interacting && hdr_edit => {
            let held = ctx.data(|d| d.get_temp::<HeldHdr>(hold));
            let pending = app.renderer.is_pending(Slot::Main);
            match held.filter(|(photo, key, _, at)| *photo == id && *key == main_key && (pending || now - *at < HISTOGRAM_HOLD_S)) {
                Some((_, _, h, _)) => Some(h),
                None => {
                    ctx.data_mut(|d| d.remove::<HeldHdr>(hold));
                    None
                }
            }
        }
        None => None,
    };
    live.or_else(|| preview_histogram(app, id))
}

pub(crate) fn shown_histogram(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, mode: HistogramMode) -> Option<Histogram> {
    let hdr_edit = app.session.develop_of(id).is_some_and(|d| d.hdr.enabled);
    if app.session.interaction.is_some() && hdr_edit && (super::detail::adjust_drafts(app) || super::detail::hdr_shown(app)) {
        let edge = lcc_pipeline::HDR_HISTOGRAM_DRAG_EDGE;
        if let Some(job) = app.session.render_job(id, edge, edge, false, app.ui.right != RightPanel::Crop).map(|j| j.draft())
            && app.renderer.live_hdr_histogram.as_ref().is_none_or(|l| l.1 != job.key)
        {
            app.renderer.request(Slot::HdrHistogram, job, 95);
        }
    }
    let hist = current_histogram(app, ctx, id, hdr_edit);
    let hist = panel_render_histogram(app, id, mode, hist);
    steady_hdr_histogram(ctx, id, hdr_edit, hist)
}

pub(crate) fn histogram(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let hdr_edit = app.session.develop_of(id).is_some_and(|d| d.hdr.enabled);
    let mode = super::histogram::mode_of(app);
    let hist = shown_histogram(app, ui.ctx(), id, mode);
    let scale = super::histogram::scale_of(app);
    let hdr = hist.as_ref().and_then(|h| h.hdr).filter(|_| !mode.is_scope());
    let legend = if hdr.is_some() { 26.0 } else { 0.0 };
    let dense = t.dense;
    let look = crate::look::dense(ui);
    let (r, resp) = ui.allocate_exact_size(vec2(w, HistogramGeometry::height(ui, mode, legend)), Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr("Histogram"));
    register(ui.ctx(), "histogram", r);
    let HistogramGeometry { plot, well, menu: menu_rect, second: second_rect, float_fold, footer, original } =
        HistogramGeometry::new(ui, r, mode, legend);
    let p = ui.painter();
    register(ui.ctx(), "histogram:plot", plot);
    // the plot's near-black well, under the zone band and the distribution
    match (look, well) {
        (Some(s), Some(wl)) => {
            let d = crate::look::Draw::new(p, s);
            d.face(wl, d.round(), &s.well);
        }
        _ => {
            p.rect_filled(r, 0.0, t.button);
            p.rect_filled(plot, 0.0, super::histogram::SCOPE_BG);
        }
    }
    let below = well.map_or(plot.bottom(), |wl| wl.bottom());
    // Lightroom Classic's tonal zones (Blacks / Shadows / Exposure / Highlights / Whites across the
    // plot): a drag over one moves its control (the band and the readout show which and how far), a
    // double-click puts it back to its default, and Shift drags a tenth as far
    let zone = super::histogram::interact(app, ui, &resp, plot, id);
    if let Some(a) = &zone {
        super::histogram::paint_zone(p, plot, a, &t);
    }
    if let Some(b) = hdr {
        let x0 = hdr_split_x(plot, b);
        let bar = |a: f32, z: f32, c: Color32| p.rect_filled(Rect::from_min_max(pos2(a, below + 2.0), pos2(z, below + 7.0)), 0.0, c);
        let white = Color32::from_rgb(228, 228, 230);
        bar(plot.left(), x0 - 1.0, white);
        let stops = hdr_stop_count(b);
        let bands = lcc_pipeline::visualize::HDR_BANDS;
        let colours = app.ui.hdr_visualize;
        for k in 0..stops {
            let c = if colours { bands.get(k).or(bands.last()).copied().unwrap_or([255, 255, 255]) } else { [228, 228, 230] };
            let (a, z) = (x0 + (plot.right() - x0) * k as f32 / stops as f32, x0 + (plot.right() - x0) * (k + 1) as f32 / stops as f32);
            bar(a + 1.0, z - 1.0, Color32::from_rgb(c[0], c[1], c[2]));
        }
        let y = below + 18.0;
        p.text(pos2((plot.left() + x0) / 2.0, y), Align2::CENTER_CENTER, crate::i18n::tr("SDR"), t.font(12.5), t.text_label);
        p.text(pos2((x0 + plot.right()) / 2.0, y), Align2::CENTER_CENTER, crate::i18n::tr("HDR"), t.font(12.5), t.text_label);
        let info = Rect::from_center_size(pos2(plot.right() - 16.0, y), vec2(14.0, 14.0));
        paint(p, info, Icon::Info, t.text_label);
        ui.interact(info, egui::Id::new("hdrHistogramInfo"), Sense::hover()).on_hover_text(crate::i18n::tr(
            "Left: the standard (SDR) range up to SDR white. Right: the HDR range, one band per stop above SDR white (the orange line: the HDR headroom). With Visualize HDR range on, the bands take its colours.",
        ));
    }
    let clipping = hist.as_ref().map(|h| h.clipping_channels());
    if let Some(b) = hdr {
        let x0 = hdr_split_x(plot, b);
        let stops = hdr_stop_count(b);
        for k in 1..stops {
            let x = x0 + (plot.right() - x0) * k as f32 / stops as f32;
            let mut y = plot.top();
            while y < plot.bottom() {
                p.line_segment([pos2(x, y), pos2(x, (y + 5.0).min(plot.bottom()))], Stroke::new(1.0, Color32::from_gray(150)));
                y += 9.0;
            }
        }
        p.line_segment([pos2(x0, plot.top()), pos2(x0, plot.bottom())], Stroke::new(1.5, Color32::from_gray(160)));
        let limit = app.session.develop_of(id).map_or(b.stops, |d| d.hdr.max_ev as f32);
        if limit.is_finite() && limit >= 0.0 && limit < b.stops - 0.05 {
            let x = x0 + (plot.right() - x0) * (limit / b.stops).clamp(0.0, 1.0);
            p.rect_filled(Rect::from_min_max(pos2(x, plot.top()), plot.max), 0.0, Color32::from_black_alpha(70));
            p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, Color32::from_rgb(230, 150, 60)));
        }
    }
    if let Some(h) = &hist {
        if dense {
            super::histogram::paint_plot_compact(p, plot, h, mode, scale);
        } else {
            super::histogram::paint_plot(p, plot, h, mode, scale);
        }
    }
    let mut clicked = resp.clicked();
    let [shadow_rect, highlight_rect] = super::histogram::clipping_rects(ui, plot);
    let mut preview = false;
    let mut indicator_clicked = false;
    for (name, rect, shadows, label, clipped) in [
        ("shadows", shadow_rect, true, "Shadow clipping", clipping.map(|c| c.shadow_channels())),
        ("highlights", highlight_rect, false, "Highlight clipping", clipping.map(|c| c.highlight_channels())),
    ] {
        let response = ui.interact(rect, ui.id().with(("histogram-clipping", name)), Sense::click());
        register(ui.ctx(), format!("histogram:{name}"), rect);
        response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), app.ui.show_clipping, crate::i18n::tr(label)));
        clicked |= response.clicked();
        indicator_clicked |= response.clicked();
        preview |= response.hovered();
        let active = app.ui.show_clipping;
        let parts = clipped.unwrap_or(Clipped::NONE);
        let lit = parts.any() || active;
        // Keep the hit target comfortable, with a smaller box and clear space to the plot edges.
        if let Some(s) = look {
            // the kit's key with its arrow: the blend of the clipping channels when any clip
            let state = if active {
                crate::look::State::Selected
            } else if response.hovered() {
                crate::look::State::Hover
            } else {
                crate::look::State::Normal
            };
            crate::look::Draw::new(p, s).key(rect, crate::look::Mark::Text(""), state);
            let colour = if lit { super::histogram::blend_color(parts.parts()) } else { s.icon };
            crate::look::paint::clip_mark(p, rect.center(), s.grid.pad, shadows, colour);
        } else {
            let box_rect = rect.shrink2(vec2(2.0, 2.0));
            p.rect_filled(
                box_rect,
                3.0,
                if active {
                    t.pressed
                } else if response.hovered() {
                    t.hover
                } else {
                    Color32::from_gray(60)
                },
            );
            if active {
                p.rect_stroke(box_rect, 3.0, Stroke::new(1.0, t.text), egui::StrokeKind::Inside);
            }
            paint_clip_triangle(p, rect, shadows, if lit { super::histogram::blend_color(parts.parts()) } else { t.text_dim }, lit);
        }
        let status = match clipped {
            Some(c) if c.any() => "Clipping detected in this preview.",
            Some(_) => "No clipping detected in this preview.",
            None => "Histogram not yet available.",
        };
        response.on_hover_text(format!(
            "{}\n{}\n{}",
            crate::i18n::tr(label),
            crate::i18n::tr(if active {
                "Click to hide clipping warnings for shadows and highlights."
            } else {
                "Click to show clipping warnings for shadows and highlights."
            }),
            crate::i18n::tr(status)
        ));
    }
    // the plot's own controls, in the strip under it: which distribution it draws and how tall its
    // bins are, the same values `view.histogram.mode` / `view.histogram.scale` select
    let menu = if look.is_some() {
        crate::look::parts::dropdown(ui, menu_rect, "histogram-display", crate::i18n::tr(mode.short()), crate::look::PLAIN)
    } else {
        mode_button(ui, p, menu_rect, "histogram-display", mode)
    };
    menu.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, ui.is_enabled(), crate::i18n::tr("Histogram display")));
    register(ui.ctx(), "histogram:display", menu_rect);
    let menu_clicked = menu.clicked();
    menu.clone().on_hover_text(format!(
        "{}\n{}\n{}",
        crate::i18n::tr("Histogram display"),
        crate::i18n::tr(mode.label()),
        crate::i18n::tr(scale.label())
    ));
    egui::Popup::menu(&menu).show(|ui| histogram_display_menu(app, ui, mode, scale));
    // the panel's own toggles (issue #2097), beside the mode menu: the second histogram, and in the Compact layout
    // floating and folding, which Classic has on the header
    let second_on = !app.ui.histogram_second.is_empty();
    let second_tip =
        format!("{}\n{}", crate::i18n::tr("Second Histogram"), crate::i18n::tr("Click to show or hide it. Right-click to choose what it draws."));
    let second_resp = histogram_icon(ui, second_rect, "histogram:second", Icon::PanelBottom, second_on, &second_tip);
    let mut icon_clicked = second_resp.clicked();
    if second_resp.clicked() {
        app.run_reported(ui.ctx(), "view.histogram.second", json!({}));
    }
    crate::widgets::context_menu(&second_resp, |ui| second_histogram_menu(app, ui));
    if let Some([float_rect, fold_rect]) = float_fold {
        icon_clicked |= float_button(app, ui, float_rect);
        let fold_tip = histogram_tip(app, ui, "Hide Histogram", "view.histogram");
        if histogram_icon(ui, fold_rect, "histogram:fold", Icon::ChevronUp, false, &fold_tip).clicked() {
            icon_clicked = true;
            app.run_reported(ui.ctx(), "view.histogram", json!({}));
        }
    }
    if clicked && !menu_clicked && !icon_clicked {
        app.run_reported(ui.ctx(), "view.clipping", json!({}));
    }
    let (now, pass) = (ui.input(|i| i.time), ui.ctx().cumulative_pass_nr());
    app.clipping_hover = if preview {
        let held = app.clipping_hover.filter(|(_, seen)| seen.saturating_add(1) >= pass).map(|(since, _)| since);
        let since = if indicator_clicked { CLIPPING_PREVIEW_SPENT } else { held.unwrap_or(now) };
        Some((since, pass))
    } else {
        None
    };
    app.clipping_preview = app.clipping_hover.is_some_and(|(since, _)| clipping_preview_due(since, now));
    if let Some((since, _)) = app.clipping_hover.filter(|(since, _)| !app.clipping_preview && since.is_finite()) {
        let left = (since + CLIPPING_PREVIEW_REST_S - now).clamp(0.0, CLIPPING_PREVIEW_REST_S);
        ui.ctx().request_repaint_after(std::time::Duration::try_from_secs_f64(left).unwrap_or_default());
    }
    crate::widgets::context_menu(&resp, |ui| {
        histogram_display_menu(app, ui, mode, scale);
        ui.separator();
        for f in crate::color_readout::ColorReadout::ALL {
            let label = match f {
                crate::color_readout::ColorReadout::Rgb => crate::i18n::tr("Show RGB Color Values"),
                crate::color_readout::ColorReadout::Hsl => crate::i18n::tr("Show HSL Color Values"),
                crate::color_readout::ColorReadout::Lab => crate::i18n::tr("Show Lab Color Values"),
            };
            if ui.radio(app.ui.settings.color_readout == f, label).clicked() {
                app.run_reported(ui.ctx(), f.command(), json!({}));
                ui.close();
            }
        }
    });
    // the colour under the pointer in the loupe, and the tonal zone the pointer is on, replace the
    // EXIF strip while either is there (the histogram's own readout comes first: it is what the
    // pointer is on). All three are centred in the room the mode selector leaves, so the two never
    // run into each other in a narrow panel
    // (the new look: the reading row's middle, between the Original Photo box and the mode)
    let footer_x = footer.center().x;
    let footer_y = footer.bottom() - 13.0;

    let pass = ui.ctx().cumulative_pass_nr();
    let hover = app.ui.hover_color.filter(|(at, _)| pass.saturating_sub(*at) <= 1).map(|(_, c)| c);
    if let Some(text) = zone.as_ref().and_then(|a| a.readout()) {
        register(ui.ctx(), "histogramReadout", r);
        p.text(pos2(footer_x, footer_y), Align2::CENTER_CENTER, text, t.font(look.map_or(12.5, |s| s.text.body)), t.text_label);
    } else if let Some(rgb) = hover {
        let text = app.ui.settings.color_readout.format(rgb);
        register(ui.ctx(), "histogramReadout", r);
        p.text(pos2(footer_x, footer_y), Align2::CENTER_CENTER, text, t.font(look.map_or(12.5, |s| s.text.body)), t.text_label);
    } else if let Some(ph) = app.session.catalog.photo(id) {
        let m = &ph.meta;
        let parts: Vec<String> = [
            m.iso.map(|i| format!("ISO {i}")),
            m.focal_mm.map(|f| format!("{f:.0}mm")),
            m.aperture.map(|a| format!("f/{a:.1}")),
            if m.shutter.is_empty() { None } else { Some(m.shutter.clone()) },
        ]
        .into_iter()
        .flatten()
        .collect();

        // the largest size the line fits at, dropping its last parts (shutter, then aperture…) when it
        // fits at none: it never runs under the histogram's buttons beside it (the new look: one small size)
        let sizes: &[f32] = if look.is_some() { &[10.5] } else { &[12.5, 11.5, 10.5] };
        let fits = |text: &str, size: f32| p.layout_no_wrap(text.to_string(), t.font(size), t.text_label).size().x <= footer.width() - 6.0;
        let shown = (1..=parts.len()).rev().find_map(|n| {
            let text = parts.get(..n)?.join(" · ");
            let size = sizes.iter().copied().find(|s| fits(&text, *s))?;
            Some((text, size))
        });
        if let Some((text, size)) = shown {
            p.text(pos2(footer_x, footer_y), Align2::CENTER_CENTER, text, t.font(size), t.text_label);
        }
    }
    if let Some(row) = original {
        original_photo_box(app, ui, row);
    }
    if let Some(second) = HistogramMode::parse(&app.ui.histogram_second) {
        second_histogram(app, ui, id, second, scale, hdr_edit);
    }
}

fn original_photo_box(app: &mut LccApp, ui: &mut egui::Ui, row: Rect) {
    if !(row.width() > 1.0 && row.height() > 1.0) {
        return;
    }
    if crate::look::active(ui.ctx()) {
        let mut on = app.ui.before_after == crate::state::BeforeAfter::Original;
        let resp = crate::look::parts::tick(
            ui,
            row.left(),
            row.center().y,
            "originalPhoto",
            crate::i18n::tr("Original Photo"),
            false,
            &mut on,
            crate::look::PLAIN,
        );
        register(ui.ctx(), "check:originalPhoto", resp.rect);
        if resp.on_hover_text(crate::i18n::tr("Show the photo without its edit while ticked")).clicked() {
            app.run_reported(ui.ctx(), "view.showOriginal", json!({"on": on}));
        }
        return;
    }
    ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        let t = Tokens::get(ui.ctx());
        let mut on = app.ui.before_after == crate::state::BeforeAfter::Original;
        let r = ui.checkbox(&mut on, RichText::new(crate::i18n::tr("Original Photo")).font(t.font(11.5)).color(t.text_label));
        register(ui.ctx(), "check:originalPhoto", r.rect);
        if r.on_hover_text(crate::i18n::tr("Show the photo without its edit while ticked")).changed() {
            app.run_reported(ui.ctx(), "view.showOriginal", json!({"on": on}));
        }
    });
}

/// The plot of a histogram laid out the plain way (Classic, and the second histogram in every layout): from six points under the
/// top to the strip of the mode menu, the legend and the options row under it.
fn plain_plot(r: Rect, legend: f32, options: f32) -> Rect {
    Rect::from_min_max(r.min + vec2(0.0, 6.0), pos2(r.right(), r.bottom() - 26.0 - legend - options))
}

/// The mode menu of a plain histogram, at the left of the strip under the plot.
fn plain_menu(r: Rect) -> Rect {
    Rect::from_min_size(pos2(r.left() + 4.0, r.bottom() - 22.0), vec2(72.0, 18.0))
}

/// The button of a plain histogram's mode menu: the mode's short name and a chevron on `rect`.
fn mode_button(ui: &egui::Ui, p: &egui::Painter, rect: Rect, salt: &str, mode: HistogramMode) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let resp = ui.interact(rect, ui.id().with(salt), Sense::click());
    let col = if resp.hovered() { t.text } else { t.text_label };
    p.text(pos2(rect.left() + 3.0, rect.center().y), Align2::LEFT_CENTER, crate::i18n::tr(mode.short()), t.font(11.5), col);
    paint(p, Rect::from_center_size(pos2(rect.right() - 8.0, rect.center().y), vec2(12.0, 12.0)), Icon::ChevronDown, col);
    resp
}

/// Where the parts of the panel's histogram go in the rectangle it was given, for the layout in use: the plot (and, in the new look,
/// the well round it), the mode menu, the second histogram's toggle, those that float and fold it (Compact only) and the line that reads the pointer or the
/// EXIF, with the Original Photo box where the layout has one. Worked out once, before anything is drawn.
struct HistogramGeometry {
    plot: Rect,
    well: Option<Rect>,
    menu: Rect,
    second: Rect,
    float_fold: Option<[Rect; 2]>,
    footer: Rect,
    original: Option<Rect>,
}

impl HistogramGeometry {
    /// The height of the histogram (plot, `legend`, and the strip under it) in this layout. The new look: a sunken well with the
    /// plot in it, then one reading row (Original Photo, the reading or EXIF line, the mode).
    fn height(ui: &egui::Ui, mode: HistogramMode, legend: f32) -> f32 {
        match crate::look::dense(ui) {
            Some(s) => s.grid.pad + Self::well_height(s, mode) + legend + s.grid.reading_row,
            None => histogram_height(mode) + legend + Self::options(ui),
        }
    }

    /// The options row under the plot of the compact tokens' classic layout.
    fn options(ui: &egui::Ui) -> f32 {
        if Tokens::get(ui.ctx()).dense { crate::widgets::DENSE_ROW_H } else { 0.0 }
    }

    fn well_height(s: &crate::look::Style, mode: HistogramMode) -> f32 {
        if mode.is_waveform() || mode.is_scope() { histogram_height(mode) - 32.0 } else { s.grid.histogram_h }
    }

    /// The parts inside `r`, a rectangle [`Self::height`] high.
    fn new(ui: &egui::Ui, r: Rect, mode: HistogramMode, legend: f32) -> Self {
        let look = crate::look::dense(ui);
        let dense = Tokens::get(ui.ctx()).dense;
        let options = Self::options(ui);
        let well = look.map(|s| {
            let g = &s.grid;
            Rect::from_min_max(pos2(r.left() + g.margin, r.top() + g.pad), pos2(r.right() - g.margin, r.top() + g.pad + Self::well_height(s, mode)))
        });
        let plot = match (look, well) {
            (Some(s), Some(wl)) => wl.shrink(s.grid.line),
            _ => plain_plot(r, legend, options),
        };
        let menu = if let Some(s) = look {
            // the mode's drop-down at the right of the reading row, on the control column's last quarter
            let g = &s.grid;
            let cols = s.cols(r.width());
            let w = (cols.control_w / 4.0).max(64.0);
            let mid = r.bottom() - g.reading_row / 2.0;
            Rect::from_min_size(pos2(r.left() + cols.control_x + cols.control_w - w, mid - g.control_h / 2.0), vec2(w, g.control_h))
        } else if dense {
            Rect::from_min_size(pos2(r.right() - crate::widgets::PAD_R - 72.0, r.bottom() - options + 2.0), vec2(72.0, options - 4.0))
        } else {
            plain_menu(r)
        };
        let icon = vec2(20.0, 18.0);
        let y = menu.center().y;
        // (Compact: all three before the mode menu, the fold leftmost)
        let before = |k: f32| Rect::from_center_size(pos2(menu.left() - 2.0 - icon.x / 2.0 - k * (icon.x + 2.0), y), icon);
        let (second, float_fold) = if dense {
            (before(0.0), Some([before(1.0), before(2.0)]))
        } else {
            (Rect::from_center_size(pos2(menu.right() + 2.0 + icon.x / 2.0, y), icon), None)
        };
        let buttons_left = before(2.0).left();
        // the colour under the pointer in the loupe, and the tonal zone the pointer is on, replace the EXIF strip while either is
        // there (the histogram's own readout comes first: it is what the pointer is on); centred in the room the mode selector
        // leaves, so the two never run into each other in a narrow panel (the new look: the reading row's middle, between the
        // Original Photo box and the mode)
        let footer = if let Some(s) = look {
            let from = r.left()
                + s.grid.margin
                + s.grid.tick
                + s.grid.pad
                + crate::look::Draw::of(ui).wide(crate::i18n::tr("Original Photo"))
                + s.grid.gutter;
            let mid = r.bottom() - s.grid.reading_row / 2.0;
            Rect::from_min_max(pos2(from, mid - 13.0), pos2((buttons_left - s.grid.pad).max(from + 1.0), mid + 13.0))
        } else if dense {
            // the EXIF line across the whole width, over the options row
            Rect::from_min_max(pos2(r.left(), r.bottom() - options - 26.0), pos2(r.right(), r.bottom() - options))
        } else {
            Rect::from_min_max(pos2(second.right() + 4.0, r.bottom() - 26.0), pos2(r.right() - crate::widgets::PAD_R, r.bottom()))
        };
        let original = if let Some(s) = look {
            let mid = r.bottom() - s.grid.reading_row / 2.0;
            Some(Rect::from_min_max(
                pos2(r.left() + s.grid.margin, mid - s.grid.control_h / 2.0),
                pos2(buttons_left - 4.0, mid + s.grid.control_h / 2.0),
            ))
        } else if dense {
            Some(Rect::from_min_max(pos2(r.left() + crate::widgets::PAD_L, r.bottom() - options), pos2(buttons_left - 4.0, r.bottom())))
        } else {
            None
        };
        HistogramGeometry { plot, well, menu, second, float_fold, footer, original }
    }
}

fn histogram_height(mode: HistogramMode) -> f32 {
    if mode.is_waveform() {
        195.0
    } else if mode.is_scope() {
        240.0
    } else {
        154.0
    }
}

fn second_histogram(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, mode: HistogramMode, scale: HistogramScale, hdr_edit: bool) {
    let t = Tokens::get(ui.ctx());
    let hist = current_histogram(app, ui.ctx(), id, hdr_edit);
    let hist = panel_render_histogram(app, id, mode, hist);
    let hist = steady_hdr_histogram(ui.ctx(), id, hdr_edit, hist).map(|h| if mode.is_scope() { h } else { Histogram { hdr: None, ..h } });
    ui.add_space(2.0);
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, histogram_height(mode)), Sense::click());
    crate::widgets::announce(&resp, crate::i18n::tr("Second Histogram"));
    register(ui.ctx(), "histogram2", r);
    let p = ui.painter();
    p.rect_filled(r, 0.0, t.button);
    let (plot, menu_rect) = (plain_plot(r, 0.0, 0.0), plain_menu(r));
    p.rect_filled(plot, 0.0, super::histogram::SCOPE_BG);
    if let Some(h) = &hist {
        super::histogram::paint_plot(p, plot, h, mode, scale);
    }
    let menu = mode_button(ui, p, menu_rect, "histogram2-display", mode);
    register(ui.ctx(), "histogram2:display", menu_rect);
    egui::Popup::menu(&menu).show(|ui| second_histogram_menu(app, ui));
    crate::widgets::context_menu(&resp, |ui| second_histogram_menu(app, ui));
}

fn second_histogram_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let cur = HistogramMode::parse(&app.ui.histogram_second);
    ui.label(RichText::new(crate::i18n::tr("Second Histogram")).color(t.text_label));
    if ui.pick_label(cur.is_none(), crate::i18n::tr("None")).clicked() {
        app.run_reported(ui.ctx(), "view.histogram.second", json!({"mode": "off"}));
        ui.close();
    }
    for m in HistogramMode::ALL {
        if ui.pick_label(cur == Some(m), crate::i18n::tr(m.label())).clicked() {
            app.run_reported(ui.ctx(), "view.histogram.second", json!({"mode": m.name()}));
            ui.close();
        }
    }
}

fn histogram_display_menu(app: &mut LccApp, ui: &mut egui::Ui, mode: HistogramMode, scale: HistogramScale) {
    let t = Tokens::get(ui.ctx());
    ui.label(RichText::new(crate::i18n::tr("Histogram Mode")).color(t.text_label));
    for m in HistogramMode::ALL {
        if ui.pick_label(mode == m, crate::i18n::tr(m.label())).clicked() {
            app.run_reported(ui.ctx(), "view.histogram.mode", json!({"mode": m.name()}));
            ui.close();
        }
    }
    ui.separator();
    ui.label(RichText::new(crate::i18n::tr("Scale")).color(t.text_label));
    for s in HistogramScale::ALL {
        if ui.pick_label(scale == s, crate::i18n::tr(s.label())).clicked() {
            app.run_reported(ui.ctx(), "view.histogram.scale", json!({"scale": s.name()}));
            ui.close();
        }
    }
    ui.separator();
    ui.menu_button(crate::i18n::tr("Second Histogram"), |ui| second_histogram_menu(app, ui));
}

fn soft_proofing(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    use lcc_engine::pipeline::OutputSpace;
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 8, bottom: 6 }, 3, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Soft Proofing")).color(t.text).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut dest = app.ui.proof.dest_warning;
                let r = ui
                    .toggle_value(&mut dest, RichText::new("■").color(Color32::from_rgb(255, 40, 40)))
                    .on_hover_text(crate::i18n::tr("Show destination gamut warning"));
                register(ui.ctx(), "button:proofDestWarning", r.rect);
                let mut disp = app.ui.proof.display_warning;
                let r2 = ui
                    .toggle_value(&mut disp, RichText::new("■").color(Color32::from_rgb(40, 90, 255)))
                    .on_hover_text(crate::i18n::tr("Show display gamut warning"));
                register(ui.ctx(), "button:proofDisplayWarning", r2.rect);
                if dest != app.ui.proof.dest_warning || disp != app.ui.proof.display_warning {
                    app.run_reported(ui.ctx(), "view.softProof", json!({"destWarning": dest, "displayWarning": disp}));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Profile:")).color(t.text_label));
            let cur = app.ui.proof.space;
            let device = app.ui.proof_profile.as_ref().map(|(_, n)| n.clone());
            let shown = device.clone().unwrap_or_else(|| cur.label().to_string());
            let mut pick = false;
            crate::widgets::combo_box("proof-space").width(170.0).selected_text(shown).show_ui(ui, |ui| {
                for s in OutputSpace::ALL {
                    if ui.pick_label(device.is_none() && cur == s, s.label()).clicked() {
                        app.run_reported(ui.ctx(), "view.softProof", json!({"space": s}));
                    }
                }
                if let Some(n) = &device {
                    let _ = ui.pick_label(true, n);
                }
                if app.services.pick_display_profile.is_some() && ui.pick_label(false, crate::i18n::tr("Other…")).clicked() {
                    pick = true;
                }
            });
            if pick {
                crate::panels::settings::choose_display_profile(app, ui.ctx(), "view.softProof", json!({}), "profile");
            }
        });
        if app.ui.proof_profile.is_some() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(crate::i18n::tr("Intent:")).color(t.text_label));
                use lcc_engine::proof::ProofIntent;
                for (i, label) in [(ProofIntent::Perceptual, "Perceptual"), (ProofIntent::Relative, "Relative")] {
                    let r = ui.pick_label(app.ui.proof_intent == i, crate::i18n::tr(label));
                    register(ui.ctx(), format!("button:proofIntent-{}", i.name()), r.rect);
                    if r.clicked() && app.ui.proof_intent != i {
                        app.run_reported(ui.ctx(), "view.softProof", json!({"intent": i.name()}));
                    }
                }
            });
            let mut paper = app.ui.proof_paper_ink;
            let r = ui.checkbox(&mut paper, crate::i18n::tr("Simulate Paper & Ink"));
            register(ui.ctx(), "button:proofPaperInk", r.rect);
            if r.changed() {
                app.run_reported(ui.ctx(), "view.softProof", json!({"paperInk": paper}));
            }
        }
        let r = ui.button(crate::i18n::tr("Create Proof Copy"));
        register(ui.ctx(), "button:createProofCopy", r.rect);
        if r.clicked() {
            let target = app.ui.proof_profile.as_ref().map_or_else(|| app.ui.proof.space.label().to_string(), |(_, n)| n.clone());
            let name = crate::i18n::tr_format!("Proof Copy ({})", target);
            // (the overlay says "Create Virtual Copy")
            app.run_reported(ui.ctx(), "photo.virtualCopy", json!({"ids": [id.0], "name": name}));
        }
    });
    divider(ui);
}

/// A channel of the Tone Curve editor. The panel stores it by name (`curve_channel`); this is what that name means, in one place:
/// its colour, what it is called, which histogram bins stand behind it. A name that is none is the master (RGB) curve, as every
/// reader of the name took it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CurveChannel {
    Parametric,
    Master,
    Red,
    Green,
    Blue,
}

impl CurveChannel {
    /// The channels in the order of the editor's buttons.
    pub(crate) const ALL: [CurveChannel; 5] =
        [CurveChannel::Parametric, CurveChannel::Master, CurveChannel::Red, CurveChannel::Green, CurveChannel::Blue];

    pub(crate) fn parse(name: &str) -> CurveChannel {
        match name {
            "parametric" => CurveChannel::Parametric,
            "red" => CurveChannel::Red,
            "green" => CurveChannel::Green,
            "blue" => CurveChannel::Blue,
            _ => CurveChannel::Master,
        }
    }

    /// The name the channel is stored, widget-addressed and sent to the commands by.
    pub(crate) fn name(self) -> &'static str {
        match self {
            CurveChannel::Parametric => "parametric",
            CurveChannel::Master => "master",
            CurveChannel::Red => "red",
            CurveChannel::Green => "green",
            CurveChannel::Blue => "blue",
        }
    }

    /// What the channel's button says on hover.
    fn hover_name(self) -> &'static str {
        match self {
            CurveChannel::Parametric => "Parametric curve",
            CurveChannel::Master => "Point curve",
            CurveChannel::Red => "Red channel",
            CurveChannel::Green => "Green channel",
            CurveChannel::Blue => "Blue channel",
        }
    }

    /// The channel's name in the reset menu ("Reset Red Channel"; the master curve is RGB).
    fn label(self) -> &'static str {
        match self {
            CurveChannel::Red => "Red",
            CurveChannel::Green => "Green",
            CurveChannel::Blue => "Blue",
            CurveChannel::Parametric | CurveChannel::Master => "RGB",
        }
    }

    /// The channel's colour, the `neutral` grey of the place asking for the ones that have none of their own.
    fn colour(self, neutral: Color32) -> Color32 {
        super::levels::channel_color(self.name(), neutral)
    }

    /// The bins of `h` that stand behind the channel's curve: its own, the luma for the master and parametric curves.
    fn bins(self, h: &lcc_raster::Histogram) -> &[u32] {
        match self {
            CurveChannel::Red => &h.r,
            CurveChannel::Green => &h.g,
            CurveChannel::Blue => &h.b,
            CurveChannel::Parametric | CurveChannel::Master => &h.luma,
        }
    }
}

fn curve_histogram_profile(h: &lcc_raster::Histogram, channel: &str) -> [f32; 256] {
    let source = CurveChannel::parse(channel).bins(h);
    let bins = h.hdr.map_or(256, |hdr| hdr.from.clamp(2, 256));
    let samples: [f32; 256] = std::array::from_fn(|i| {
        let j = i * (bins - 1) / 255;
        let start = j.saturating_sub(2);
        let end = (j + 3).min(bins);
        let sum: f32 = (start..end).map(|k| source.get(k).copied().unwrap_or(0) as f32).sum();
        sum / (end - start) as f32
    });
    let peak = samples.iter().copied().fold(1.0_f32, f32::max);
    samples.map(|v| (v / peak).sqrt())
}

pub(crate) fn draw_curve_histogram(p: &egui::Painter, r: Rect, h: &lcc_raster::Histogram, channel: &str) {
    let profile = curve_histogram_profile(h, channel);
    let color = CurveChannel::parse(channel).colour(Color32::from_gray(130)).gamma_multiply(0.27);
    let mut mesh = Mesh::default();
    for (i, height) in profile.into_iter().enumerate() {
        let x = r.left() + r.width() * i as f32 / 255.0;
        let top = pos2(x, r.bottom() - r.height() * height);
        mesh.vertices.push(Vertex { pos: top, uv: Pos2::ZERO, color });
        mesh.vertices.push(Vertex { pos: pos2(x, r.bottom()), uv: Pos2::ZERO, color });
        if i > 0 {
            let k = i as u32 * 2;
            mesh.indices.extend([k - 2, k - 1, k, k - 1, k + 1, k]);
        }
    }
    p.add(mesh);
}

pub(crate) const CURVE_SAMPLES: i32 = 96;

pub(crate) struct StackedCurve {
    pub(crate) param: ParametricCurve,
    /// The master point curve, `None` while it is the identity (the spline the render uses for `process`).
    master: Option<lcc_color::spline::PointSpline>,
}

impl StackedCurve {
    pub(crate) fn new(c: &ToneCurve, process: lcc_develop::Process) -> StackedCurve {
        let natural = lcc_pipeline::finish::curves_before_output(process);
        let master = (!ToneCurve::point_curve_is_identity(&c.master))
            .then(|| lcc_color::spline::PointSpline::new(&c.master.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>(), natural));
        StackedCurve { param: ParametricCurve::for_process(c, process), master }
    }

    pub(crate) fn master_at(&self, y: f64) -> f64 {
        match &self.master {
            Some(m) => m.eval(y.clamp(0.0, 1.0)).clamp(0.0, 1.0),
            None => y,
        }
    }

    pub(crate) fn at(&self, x: f64) -> f64 {
        self.master_at(self.param.at(x))
    }

    pub(crate) fn param_level(&self, level: f64) -> f64 {
        if self.master.is_none() {
            return level;
        }
        let rising = self.master_at(1.0) >= self.master_at(0.0);
        let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
        for _ in 0..40 {
            let mid = (lo + hi) / 2.0;
            if (self.master_at(mid) < level) == rising {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) / 2.0
    }
}

pub(crate) fn commit_interaction(app: &mut LccApp, ui: &egui::Ui, dragging: bool, stopped: bool) -> bool {
    let released = ui.input(|i| i.pointer.any_released()) || !ui.input(|i| i.pointer.primary_down());
    if !dragging || !(stopped || released) {
        return false;
    }
    app.run_reported(ui.ctx(), "develop.endInteraction", json!({}));
    true
}

const PARAM_GRAB: f32 = 14.0;

/// A drag of the parametric curve in progress: the region grabbed, where along the curve it was taken, the region's amount then and the
/// screen height the pointer started at.
#[derive(Clone, Copy)]
struct ParamDrag {
    region: usize,
    x: f64,
    amount: f64,
    start_y: f32,
}

fn param_drag(app: &mut LccApp, ui: &mut egui::Ui, r: Rect, resp: &egui::Response, d: &DevelopSettings) {
    if r.width() <= 1.0 || r.height() <= 1.0 {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let stacked = StackedCurve::new(&d.curve, d.process.process());
    let model = &stacked.param;
    let to_screen = |x: f64, y: f64| pos2(r.left() + x as f32 * r.width(), r.bottom() - y as f32 * r.height());
    let from_screen_x = |q: Pos2| ((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64;
    let near_curve = |q: Pos2| {
        let x = from_screen_x(q);
        to_screen(x, stacked.at(x)).distance(q)
    };
    let drag_id = egui::Id::new("curve-param-drag");
    let cursor_id = egui::Id::new("curve-param-cursor");
    let mut dragged: Option<ParamDrag> = ui.data(|dd| dd.get_temp::<Option<ParamDrag>>(drag_id)).flatten();
    let hovered = dragged.is_none() && resp.hover_pos().is_some_and(|q| near_curve(q) <= PARAM_GRAB);
    let mut set: Option<(&'static str, f64)> = None;
    let press = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
    if resp.drag_started()
        && let Some(q) = press
        && near_curve(q) <= PARAM_GRAB
    {
        let x = from_screen_x(q);
        app.run_reported(ui.ctx(), "develop.beginInteraction", json!({"label": "Parametric Curve"}));
        let region = model.region_at(x);
        let initial_amount = model.amounts.get(region).copied().unwrap_or(0.0);
        let start_pos = to_screen(x, stacked.at(x));
        dragged = Some(ParamDrag { region, x, amount: initial_amount, start_y: start_pos.y });
        ui.data_mut(|dd| dd.insert_temp(cursor_id, start_pos));
    }
    if let Some(ParamDrag { region, x, amount: initial_amount, start_y }) = dragged
        && resp.dragged()
    {
        let alt = ui.input(|i| i.modifiers.alt);
        let dd = ui.input(|i| i.pointer.delta());
        let step = if alt { vec2(dd.x * 0.1, dd.y * 0.1) } else { vec2(dd.x, dd.y) };
        let cursor = ui.data(|d| d.get_temp::<Pos2>(cursor_id)).unwrap_or(pos2(0.0, start_y)) + step;
        ui.data_mut(|d| d.insert_temp(cursor_id, cursor));
        let level_of = |y: f32| ((r.bottom() - y) / r.height()).clamp(0.0, 1.0) as f64;
        let delta_level = stacked.param_level(level_of(cursor.y)) - stacked.param_level(level_of(start_y));
        if let Some(&id) = PARAM_AMOUNTS.get(region)
            && let Some(spec) = controls::find(id)
        {
            // (the process's own drag model, held to the amount's own range and steps, as every other writer of the control is)
            let new_amount = spec.snap(model.amount_after_drag(region, initial_amount, delta_level, x));
            set = Some((id, new_amount));
        }
    }
    if let Some((id, v)) = set {
        app.run_reported(ui.ctx(), "develop.set", json!({"control": id, "value": v}));
    }
    let dropped = resp.drag_stopped();
    if commit_interaction(app, ui, dragged.is_some(), dropped) {
        dragged = None;
        ui.data_mut(|d| {
            d.remove::<Pos2>(cursor_id);
            d.remove::<Option<ParamDrag>>(drag_id);
        });
    }
    ui.data_mut(|dd| dd.insert_temp(drag_id, dragged));
    if dragged.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let shown = dragged.map(|drag| drag.region).or_else(|| hovered.then(|| resp.hover_pos()).flatten().map(|q| model.region_at(from_screen_x(q))));
    if let Some(region) = shown
        && let Some(&id) = PARAM_AMOUNTS.get(region)
        && let Some(v) = set.and_then(|(s_id, v)| (s_id == id).then_some(v)).or_else(|| controls::get(d, id))
    {
        let name = controls::find(id).map_or("", |s| s.label);
        ui.painter().text(r.left_top() + vec2(6.0, 4.0), Align2::LEFT_TOP, format!("{name} {v:.0}"), t.font(11.0), t.text_dim);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CurveTarget {
    Photo,
    Mask(u32),
}

impl CurveTarget {
    fn widget(self, suffix: &str) -> String {
        match self {
            CurveTarget::Photo => format!("curve{suffix}"),
            CurveTarget::Mask(_) => format!("maskCurve{suffix}"),
        }
    }
    fn params(self, mut p: Value) -> Value {
        if let (CurveTarget::Mask(m), Some(o)) = (self, p.as_object_mut()) {
            o.insert("mask".into(), json!(m));
        }
        p
    }
    fn points(self, d: &DevelopSettings) -> lcc_develop::PointCurves {
        match self {
            CurveTarget::Photo => d.curve.points(),
            CurveTarget::Mask(m) => d.masks.iter().find(|x| x.id == m).map(|x| x.curve.clone()).unwrap_or_default(),
        }
    }
    fn channel(self, app: &LccApp) -> String {
        match self {
            CurveTarget::Photo => app.ui.curve_channel.clone(),
            CurveTarget::Mask(_) => app.ui.mask_curve_channel.clone(),
        }
    }
    fn set_channel(self, app: &mut LccApp, ch: &str) {
        match self {
            CurveTarget::Photo => app.ui.curve_channel = ch.into(),
            CurveTarget::Mask(_) => app.ui.mask_curve_channel = ch.into(),
        }
    }
    fn label(self) -> &'static str {
        match self {
            CurveTarget::Photo => "Tone Curve",
            CurveTarget::Mask(_) => lcc_brand::msgid("Mask Curve"),
        }
    }
}

pub(crate) const POINT_GAP: f64 = 0.01;

/// How near the pointer must be to a point of the curve (screen points) to grab or hover it.
const CURVE_HIT_R: f32 = 10.0;

/// The id a curve editor keeps one piece of its state under (`kind`: the drag, the selected point, the menu's point, the plot):
/// per target (a mask's curve is its own, not the photo's or another mask's) and per channel.
fn state_id(kind: &str, target: CurveTarget, channel: &str) -> egui::Id {
    egui::Id::new((kind, target, channel))
}

/// The room the x of point `i` of `pts` (sorted by x) has: from one [`POINT_GAP`] past the point before it (the left end of the graph
/// for the first) to one gap short of the point after it (the right end for the last). `lo > hi` when the neighbours are closer than
/// two gaps.
pub(crate) fn point_x_range(pts: &[Point], i: usize) -> (f64, f64) {
    let lo = i.checked_sub(1).and_then(|h| pts.get(h)).map_or(0.0, |p| p.x + POINT_GAP);
    let hi = pts.get(i + 1).map_or(1.0, |p| p.x - POINT_GAP);
    (lo, hi)
}

/// `x` for point `i` held to its room ([`point_x_range`]): the one rule of the drag and the typed Input field, for the first and last
/// point as for the ones between. Where the neighbours leave no room, the point goes midway between them (the graph's end standing in
/// for a missing one), so it neither crosses a neighbour nor leaves the graph.
pub(crate) fn clamp_point_x(pts: &[Point], i: usize, x: f64) -> f64 {
    let (lo, hi) = point_x_range(pts, i);
    if lo <= hi {
        return x.clamp(lo, hi);
    }
    let before = i.checked_sub(1).and_then(|h| pts.get(h)).map_or(0.0, |p| p.x);
    let after = pts.get(i + 1).map_or(1.0, |p| p.x);
    ((before + after) / 2.0).clamp(0.0, 1.0)
}

pub(crate) fn with_point(pts: &[Point], x: f64, y: f64) -> Option<(usize, Vec<Point>)> {
    if pts.iter().any(|p| (p.x - x).abs() < POINT_GAP) {
        return None;
    }
    let i = pts.iter().position(|p| p.x > x).unwrap_or(pts.len());
    let mut v = pts.to_vec();
    v.insert(i, Point::new(x, y));
    Some((i, v))
}

pub(crate) fn curve_editor(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, target: CurveTarget) {
    // the new look: the whole editor is one card
    if crate::look::active(ui.ctx()) {
        plain_card(ui, |ui| curve_editor_body(app, ui, id, d, target));
    } else {
        curve_editor_body(app, ui, id, d, target);
    }
}

fn curve_editor_body(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, target: CurveTarget) {
    let t = Tokens::get(ui.ctx());
    let photo = target == CurveTarget::Photo;
    if !photo && !lcc_develop::PointCurves::CHANNELS.contains(&target.channel(app).as_str()) {
        target.set_channel(app, "master");
    }
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 6, bottom: 4 }, 3, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            for channel in CurveChannel::ALL {
                let ch = channel.name();
                let c = channel.colour(if channel == CurveChannel::Parametric { Color32::from_gray(200) } else { Color32::WHITE });
                if channel == CurveChannel::Parametric && !photo {
                    continue;
                }
                let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                crate::widgets::announce(&resp, format!("{} {ch}", crate::i18n::tr("Curve channel")));
                register(ui.ctx(), target.widget(&format!("Channel:{ch}")), r);
                let sel = target.channel(app) == ch;
                if channel == CurveChannel::Parametric {
                    paint(ui.painter(), r.shrink(4.0), Icon::Curve, if sel { t.text } else { t.icon });
                } else {
                    ui.painter().circle_stroke(r.center(), 7.0, Stroke::new(2.0, c));
                    if sel {
                        ui.painter().circle_filled(r.center(), 3.5, c);
                    }
                }
                if sel {
                    ui.painter().line_segment([r.left_bottom() + vec2(4.0, 1.0), r.right_bottom() + vec2(-4.0, 1.0)], Stroke::new(2.0, t.text));
                }
                let resp = resp.on_hover_text(crate::i18n::tr_format!("{name}: double-click to reset it", name = channel.hover_name()));
                if resp.double_clicked() {
                    target.set_channel(app, ch);
                    app.run_reported(ui.ctx(), "curve.reset", target.params(json!({"channel": ch})));
                } else if resp.clicked() {
                    target.set_channel(app, ch);
                }
            }
            if photo {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tat_button(app, ui, &tat_tool("curve"), "Targeted adjustment: drag up/down on the photo to adjust the curve there");
                });
            }
        });
    });
    // (a stored name that is none is the master curve; the commands and the widgets are given the channel's own name)
    let channel = CurveChannel::parse(&target.channel(app));
    let ch = channel.name().to_string();
    let w = ui.available_width();
    let inset = crate::look::dense(ui).map_or(24.0, |s| s.grid.margin);
    let side = (w - 2.0 * inset).max(80.0);
    let (outer, _) = ui.allocate_exact_size(vec2(w, side + 12.0), Sense::hover());
    let r = Rect::from_min_size(pos2(outer.left() + inset, outer.top() + 6.0), vec2(side, side));
    let resp = ui.interact(r, state_id("curve", target, &ch), Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr(target.label()));
    register(ui.ctx(), target.widget(""), r);
    let p = ui.painter();
    match crate::look::dense(ui) {
        Some(s) => {
            let d = crate::look::Draw::new(p, s);
            d.face(r, d.small(), &s.well);
        }
        None => {
            p.rect_filled(r, 2.0, t.canvas);
        }
    }
    if let Some(hist) = preview_histogram(app, id) {
        draw_curve_histogram(p, r, &hist, &ch);
    }
    for i in 1..4 {
        let f = i as f32 / 4.0;
        p.line_segment(
            [pos2(r.left() + r.width() * f, r.top()), pos2(r.left() + r.width() * f, r.bottom())],
            Stroke::new(1.0, Color32::from_gray(52)),
        );
        p.line_segment(
            [pos2(r.left(), r.top() + r.height() * f), pos2(r.right(), r.top() + r.height() * f)],
            Stroke::new(1.0, Color32::from_gray(52)),
        );
    }
    p.line_segment([r.left_bottom(), r.right_top()], Stroke::new(1.0, Color32::from_gray(70)));
    let to_screen = |x: f64, y: f64| pos2(r.left() + x as f32 * r.width(), r.bottom() - y as f32 * r.height());
    let from_screen = |q: Pos2| (((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64, ((r.bottom() - q.y) / r.height()).clamp(0.0, 1.0) as f64);
    if channel == CurveChannel::Parametric && photo {
        let c = &d.curve;
        let model = StackedCurve::new(c, d.process.process());
        let pts: Vec<Pos2> =
            (0..=CURVE_SAMPLES).map(|i| to_screen(i as f64 / CURVE_SAMPLES as f64, model.at(i as f64 / CURVE_SAMPLES as f64))).collect();
        p.add(egui::Shape::line(pts, Stroke::new(2.0, Color32::from_gray(220))));
        param_drag(app, ui, r, &resp, d);
        curve_footer(app, ui, d, target);
        // (the brightest region first, as Lightroom lists them: Highlights, Lights, Darks, Shadows)
        for c in PARAM_AMOUNTS.iter().rev() {
            control(app, ui, d, c, true);
        }
        control_as(app, ui, d, "curve.refineSaturation", true, Some("Refine"));
        return;
    }
    let curves = target.points(d);
    let pts_of = |c: &lcc_develop::PointCurves| -> Vec<Point> {
        let v = c.channel(&ch).map_or(&c.master, |v| v);
        let mut v: Vec<Point> = v.iter().copied().filter(|q| q.x.is_finite() && q.y.is_finite()).collect();
        v.sort_by(|a, b| a.x.total_cmp(&b.x));
        if v.len() < 2 { vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)] } else { v }
    };
    let pts = pts_of(&curves);
    // the spline the render applies: V17's Tone Curve is a natural spline, masks' Curves stay monotone
    let natural = matches!(target, CurveTarget::Photo) && lcc_pipeline::finish::curves_before_output(d.process.process());
    let curve = lcc_color::spline::PointSpline::new(&pts.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>(), natural);
    let color = channel.colour(Color32::from_gray(225));
    let line: Vec<Pos2> = (0..=CURVE_SAMPLES)
        .map(|i| {
            let x = i as f64 / CURVE_SAMPLES as f64;
            to_screen(x, curve.eval(x).clamp(0.0, 1.0))
        })
        .collect();
    p.add(egui::Shape::line(line, Stroke::new(2.0, color)));
    let drag_id = state_id("curve-drag", target, &ch);
    let mut dragging: Option<usize> = ui.data(|dd| dd.get_temp::<Option<usize>>(drag_id)).flatten();
    let sel_id = state_id("curve-selected", target, &ch);
    let mut selected: Option<usize> = ui.data(|dd| dd.get_temp::<Option<usize>>(sel_id)).flatten().filter(|i| *i < pts.len());
    let nearest = |q: Pos2| pts.iter().enumerate().map(|(i, p)| (i, to_screen(p.x, p.y).distance(q))).min_by(|a, b| a.1.total_cmp(&b.1));
    let hovered = resp.hover_pos().and_then(nearest).filter(|(_, dist)| *dist < CURVE_HIT_R).map(|(i, _)| i);
    let menu_point_id = state_id("curve-menu-point", target, &ch);
    if resp.secondary_clicked() {
        let hit = resp
            .interact_pointer_pos()
            .and_then(nearest)
            .filter(|(i, dist)| *dist < CURVE_HIT_R && *i != 0 && i.checked_add(1).is_some_and(|n| n < pts.len()))
            .map(|(i, _)| i);
        ui.data_mut(|dd| dd.insert_temp(menu_point_id, hit));
    }
    let menu_point: Option<usize> = ui.data(|dd| dd.get_temp::<Option<usize>>(menu_point_id)).flatten().filter(|i| *i < pts.len());
    crate::widgets::context_menu(&resp, |ui| {
        if let Some(i) = menu_point {
            let r = ui.button(crate::i18n::tr("Delete Control Point"));
            register(ui.ctx(), target.widget("Menu:deletePoint"), r.rect);
            if r.clicked() {
                let arr: Vec<[f64; 2]> = pts.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, p)| [p.x, p.y]).collect();
                app.run_reported(ui.ctx(), "develop.curve", target.params(json!({"channel": ch, "points": arr})));
                ui.close();
            }
            ui.separator();
        }
        curve_reset_menu(app, ui, &ch, target);
    });
    if dragging.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hovered.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    for (i, q) in pts.iter().enumerate() {
        let c = to_screen(q.x, q.y);
        if dragging == Some(i) || (dragging.is_none() && hovered == Some(i)) {
            p.circle_filled(c, 5.5, color);
            p.circle_stroke(c, 5.5, Stroke::new(1.0, t.canvas));
        } else {
            p.circle_filled(c, 4.0, color);
        }
    }
    if let Some(q) = dragging.and_then(|i| pts.get(i)) {
        p.text(
            r.left_top() + vec2(6.0, 4.0),
            egui::Align2::LEFT_TOP,
            format!("{} / {}", (q.x * 255.0).round(), (q.y * 255.0).round()),
            t.font(11.0),
            t.text_dim,
        );
    }
    let mut new_pts = None;
    if resp.double_clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some((i, dist)) = nearest(q)
        && dist < CURVE_HIT_R
        && i != 0
        && i != pts.len() - 1
    {
        let mut v = pts.clone();
        v.remove(i);
        new_pts = Some(v);
    } else if resp.drag_started()
        && let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        let (x, y) = from_screen(q);
        let grabbed = match nearest(q) {
            Some((i, dist)) if dist < CURVE_HIT_R => Some((i, None)),
            _ => with_point(&pts, x, y).map(|(i, v)| (i, Some(v))),
        };
        if let Some((i, added)) = grabbed {
            app.run_reported(ui.ctx(), "develop.beginInteraction", json!({"label": target.label()}));
            dragging = Some(i);
            selected = Some(i);
            new_pts = added;
        }
    } else if resp.dragged()
        && let (Some(i), Some(q)) = (dragging, resp.interact_pointer_pos())
    {
        let mut v = pts.clone();
        let fine = ui.input(|i| i.modifiers.alt);
        let (mut x, y) = match v.get(i) {
            Some(cur) if fine => {
                let dd = ui.input(|i| i.pointer.delta());
                ((cur.x + (dd.x / r.width()) as f64 * 0.1).clamp(0.0, 1.0), (cur.y - (dd.y / r.height()) as f64 * 0.1).clamp(0.0, 1.0))
            }
            _ => from_screen(q),
        };
        if i < v.len() {
            x = clamp_point_x(&v, i, x);
            if let Some(p) = v.get_mut(i) {
                *p = Point::new(x, y);
            }
            new_pts = Some(v);
        }
    } else if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && nearest(q).is_none_or(|(_, dist)| dist >= CURVE_HIT_R)
    {
        let (x, _) = from_screen(q);
        let y = curve.eval(x).clamp(0.0, 1.0);
        if let Some((i, v)) = with_point(&pts, x, y) {
            selected = Some(i);
            new_pts = Some(v);
        }
    } else if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some((i, _)) = nearest(q)
    {
        selected = Some(i);
    }
    if resp.double_clicked() && new_pts.is_some() {
        selected = None;
    }
    if new_pts.is_none()
        && let Some(i) = selected
        && let Some(q) = curve_point_fields(ui, target, i, &pts)
    {
        let mut v = pts.clone();
        if let Some(slot) = v.get_mut(i) {
            *slot = q;
            new_pts = Some(v);
        }
    }
    if let Some(v) = new_pts {
        let arr: Vec<[f64; 2]> = v.iter().map(|p| [p.x, p.y]).collect();
        app.run_reported(ui.ctx(), "develop.curve", target.params(json!({"channel": ch, "points": arr})));
    }
    if commit_interaction(app, ui, dragging.is_some(), resp.drag_stopped()) {
        dragging = None;
    }
    ui.data_mut(|dd| {
        dd.insert_temp(drag_id, dragging);
        dd.insert_temp(sel_id, selected);
    });
    curve_footer(app, ui, d, target);
    if photo {
        control_as(app, ui, d, "curve.refineSaturation", true, Some("Refine"));
    }
    let _ = id;
}

fn curve_point_fields(ui: &mut egui::Ui, target: CurveTarget, i: usize, pts: &[Point]) -> Option<Point> {
    use crate::text_field::TextField;
    let t = Tokens::get(ui.ctx());
    let cur = *pts.get(i)?;
    let mut out = None;
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 2 }, 0, 2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            for (axis, name) in [(0, "Input"), (1, "Output")] {
                let widget = target.widget(&format!("Point{name}"));
                let value = if axis == 0 { cur.x } else { cur.y };
                let shown = format!("{}", (value * 255.0).round());
                let buf_id = egui::Id::new(("curve-field", &widget));
                let focused = ui.memory(|m| m.has_focus(crate::text_field::id(&widget)));
                let mut text = if focused { ui.data(|d| d.get_temp::<String>(buf_id)).unwrap_or_else(|| shown.clone()) } else { shown.clone() };
                ui.label(RichText::new(crate::i18n::tr(name)).font(t.font(12.0)).color(t.text_label));
                let r = TextField::singleline(&widget, &mut text)
                    .width(36.0)
                    .font(t.font(12.0))
                    .select_on_focus(true)
                    .label(crate::i18n::tr(name))
                    .show(ui);
                if r.committed() {
                    if let Ok(n) = text.trim().parse::<f64>()
                        && n.is_finite()
                    {
                        let v = (n / 255.0).clamp(0.0, 1.0);
                        let mut q = cur;
                        if axis == 0 {
                            q.x = clamp_point_x(pts, i, v);
                        } else {
                            q.y = v;
                        }
                        out = Some(q);
                    }
                    ui.data_mut(|d| d.remove::<String>(buf_id));
                } else if r.cancelled() {
                    ui.data_mut(|d| d.remove::<String>(buf_id));
                } else if focused || r.response.has_focus() {
                    ui.data_mut(|d| d.insert_temp(buf_id, text));
                }
                ui.add_space(8.0);
            }
        });
    });
    out
}

/// The Point Curve preset list: the presets, then saving, importing and exporting them.
fn curve_preset_menu(app: &mut LccApp, ui: &mut egui::Ui, target: CurveTarget, current: Option<String>) {
    use lcc_engine::cmd::curves::all_presets;
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(180.0);
    let presets = all_presets(&app.session);
    let mut user_seen = false;
    for p in &presets {
        if !p.builtin && !user_seen {
            user_seen = true;
            ui.separator();
        }
        let r = ui.pick_label(current.as_deref() == Some(p.name.as_str()), crate::i18n::builtin_label(&p.name, p.builtin));
        register(ui.ctx(), target.widget(&format!("Preset:{}", p.name)), r.rect);
        if r.clicked() {
            app.run_reported(ui.ctx(), "curve.applyPreset", target.params(json!({"name": p.name})));
            ui.close();
        }
        if !p.builtin {
            crate::widgets::context_menu(&r, |ui| {
                if ui.button(crate::i18n::tr("Delete Preset")).clicked() {
                    app.run_reported(ui.ctx(), "curve.deletePreset", json!({"name": p.name}));
                    ui.close();
                }
            });
        }
    }
    ui.separator();
    let shaped = current.as_deref() != Some("Linear");
    let r = ui.add_enabled(shaped, egui::Button::new(crate::i18n::tr("Save Point Curve…")));
    register(ui.ctx(), target.widget("PresetMenu:save"), r.rect);
    if r.clicked() {
        crate::panels::dialogs::prompt(app, "Save Point Curve Preset", "Preset name", "", "curve.savePreset", target.params(json!({})), "name");
        ui.close();
    }
    if ui.add_enabled(app.services.pick_curve_preset_files.is_some(), egui::Button::new(crate::i18n::tr("Import Presets…"))).clicked() {
        app.run_reported(ui.ctx(), "file.importCurvePresets", json!({}));
        ui.close();
    }
    let can_export = app.services.save_curve_preset_file.is_some() && !app.session.curve_presets.is_empty();
    if ui.add_enabled(can_export, egui::Button::new(crate::i18n::tr("Export Presets…"))).clicked() {
        app.run_reported(ui.ctx(), "file.exportCurvePresets", json!({}));
        ui.close();
    }
    if presets.iter().any(|p| !p.builtin) {
        ui.label(RichText::new(crate::i18n::tr("Right-click a preset to delete it")).font(t.font(11.0)).color(t.text_dim));
    }
}

/// What the Tone Curve's footer shows for `target`: the name of the preset its points match (`None`: none does) and the label of
/// the drop-down ("Custom" for none; a built-in preset's name translated). The Classic footer and the new look's row both read it.
pub(crate) fn curve_preset_state(app: &LccApp, d: &DevelopSettings, target: CurveTarget) -> (Option<String>, String) {
    use lcc_engine::cmd::curves::{all_presets, matching_points_preset};
    let current = matching_points_preset(&app.session, &target.points(d));
    let builtin = current.as_ref().is_none_or(|name| all_presets(&app.session).iter().any(|p| p.builtin && &p.name == name));
    let label = crate::i18n::builtin_label(current.as_deref().unwrap_or("Custom"), builtin).to_string();
    (current, label)
}

/// What the footer's Reset says on hover (before translation).
pub(crate) fn curve_reset_tip(target: CurveTarget) -> &'static str {
    match target {
        CurveTarget::Photo => "Reset all curves: point curves (all channels) and parametric (double-click a channel to reset only that one)",
        CurveTarget::Mask(_) => lcc_brand::msgid("Reset the mask's curve, all channels (double-click a channel to reset only that one)"),
    }
}

/// The footer's Reset: every channel of the target's curve.
pub(crate) fn reset_curves(app: &mut LccApp, ctx: &egui::Context, target: CurveTarget) {
    app.run_reported(ctx, "curve.reset", target.params(json!({"channel": "all"})));
}

fn curve_footer(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, target: CurveTarget) {
    if crate::look::active(ui.ctx()) {
        look_rows::curve_footer_row(app, ui, d, target);
        return;
    }
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 4 }, 2, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Point Curve")).font(t.font(12.0)).color(t.text_label));
            let (current, label) = curve_preset_state(app, d, target);
            let r = crate::widgets::dropdown(ui, &target.widget("Preset"), &label, t.font(12.0), t.text);
            egui::Popup::menu(&r).show(|ui| curve_preset_menu(app, ui, target, current.clone()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r =
                    text_button(ui, &target.widget("Reset"), crate::i18n::tr("Reset"), false).on_hover_text(crate::i18n::tr(curve_reset_tip(target)));
                if r.clicked() {
                    reset_curves(app, ui.ctx(), target);
                }
            });
        });
    });
}

fn curve_reset_menu(app: &mut LccApp, ui: &mut egui::Ui, ch: &str, target: CurveTarget) {
    let channel = CurveChannel::parse(ch);
    let label = if channel == CurveChannel::Parametric {
        crate::i18n::tr("Reset Parametric Curve").to_string()
    } else {
        crate::i18n::tr_format!("Reset {} Channel", crate::i18n::tr(channel.label()))
    };
    let r = ui.button(label);
    register(ui.ctx(), target.widget("Menu:resetChannel"), r.rect);
    if r.clicked() {
        app.run_reported(ui.ctx(), "curve.reset", target.params(json!({"channel": ch})));
        ui.close();
    }
    let r = ui.button(crate::i18n::tr("Reset All Curves"));
    register(ui.ctx(), target.widget("Menu:resetAll"), r.rect);
    if r.clicked() {
        app.run_reported(ui.ctx(), "curve.reset", target.params(json!({"channel": "all"})));
        ui.close();
    }
}

/// The tool name of a targeted adjustment (`tat:curve`, `tat:hue`, `tat:sat`, `tat:lum`): the target after the prefix.
pub(crate) fn tat_tool(target: &str) -> String {
    format!("{TAT_PREFIX}{target}")
}

const TAT_PREFIX: &str = "tat:";

/// The target of a targeted-adjustment tool name; `None` for any other tool.
pub(crate) fn parse_tat(tool: &str) -> Option<&str> {
    tool.strip_prefix(TAT_PREFIX)
}

/// Whether `target` is one of the Color Mixer's attributes (a group of [`MIXER_GROUPS`] that is one attribute, not "All").
fn is_mixer_attribute(target: &str) -> bool {
    MIXER_GROUPS.iter().any(|(_, key)| *key == target && *key != "all")
}

fn tat_button(app: &mut LccApp, ui: &mut egui::Ui, tool: &str, tip: &str) {
    let active = app.ui.tool == tool;
    let id = tool.replace(':', "-");
    // the new look: the kit's photo-target key (it picks on the photo)
    if let Some(s) = crate::look::dense(ui) {
        let (r, _) = ui.allocate_exact_size(vec2(s.grid.control_h, s.grid.control_h), Sense::hover());
        register(ui.ctx(), format!("icon:{id}"), r);
        let tip = crate::i18n::tr(tip);
        let is = crate::look::Is { selected: active, enabled: true };
        if crate::look::parts::key(ui, r, id, crate::look::Mark::Icon(Icon::PhotoTarget, tip), is).clicked() {
            set_tat(app, ui.ctx(), tool, active);
        }
        return;
    }
    if crate::widgets::icon_button(ui, &id, Icon::Target, vec2(26.0, 26.0), active, true, tip).clicked() {
        set_tat(app, ui.ctx(), tool, active);
    }
}

fn set_tat(app: &mut LccApp, ctx: &egui::Context, tool: &str, active: bool) {
    if active {
        app.ui.tool.clear();
    } else {
        app.ui.tool = tool.to_string();
        app.toast(ctx, crate::i18n::tr("Targeted adjustment on: drag up or down on the photo · Esc to stop"));
    }
}

pub(crate) fn start_tat(app: &mut LccApp, target: &str) -> Result<(), String> {
    let Some(id) = app.session.active() else { return Err("tool.tat: no photo is open".into()) };
    let bw = app.session.develop_of(id).is_some_and(|d| crate::is_bw(&d));
    let section = match target {
        "curve" => "curve",
        "hue" | "sat" | "lum" => {
            if bw && target != "lum" {
                return Err(format!("tool.tat: a B&W photo has the B&W Mix (`lum`) only, not `{target}`"));
            }
            "mixer"
        }
        other => return Err(format!("tool.tat: unknown target `{other}` (curve|hue|sat|lum)")),
    };
    app.ui.right = RightPanel::Edit;
    app.ui.view = crate::state::ViewMode::Detail;
    app.ui.show_section(section);
    if section == "mixer" {
        if app.ui.flyout_open("pointColor") {
            app.ui.toggle_flyout("pointColor");
        }
        if app.ui.mixer_adjust != "color" && app.ui.mixer_group != "all" {
            app.ui.mixer_group = target.to_string();
        }
    }
    app.ui.tool = tat_tool(target);
    Ok(())
}

pub(crate) const MIXER_ADJUST: [(&str, &str); 2] = [("HSL", "hsl"), ("Color", "color")];
pub(crate) const MIXER_GROUPS: [(&str, &str); 4] = [("Hue", "hue"), ("Saturation", "sat"), ("Luminance", "lum"), ("All", "all")];
pub(crate) const BAND_NAMES: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];

pub(crate) fn drop_hidden_mixer_tool(app: &mut LccApp) {
    let Some(key) = parse_tat(&app.ui.tool) else { return };
    if !is_mixer_attribute(key) {
        return;
    }
    let bw = app.session.active().and_then(|id| app.session.develop_of(id)).is_some_and(|d| crate::is_bw(&d));
    let shown = if bw {
        key == "lum"
    } else {
        !app.ui.flyout_open("pointColor") && (app.ui.mixer_adjust == "color" || app.ui.mixer_group == "all" || app.ui.mixer_group == key)
    };
    if !shown {
        app.ui.tool.clear();
    }
}

fn mixer(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    if crate::look::active(ui.ctx()) {
        if crate::is_bw(d) {
            look_rows::mixer_by_color(app, ui, d);
        } else {
            look_rows::mixer(app, ui, d);
        }
        return;
    }
    if crate::is_bw(d) {
        mixer_by_color(app, ui, d);
        return;
    }
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 4, bottom: 2 }, 3, 2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Adjust")).color(t.text_dim).size(11.5));
            let at = MIXER_ADJUST.iter().position(|(_, k)| *k == app.ui.mixer_adjust).unwrap_or(0);
            if let Some((_, k)) = crate::widgets::segmented(ui, "mixerAdjust", &MIXER_ADJUST, Some(at), 2).and_then(|i| MIXER_ADJUST.get(i)) {
                app.ui.mixer_adjust = k.to_string();
            }
        });
    });
    drop_hidden_mixer_tool(app);
    if app.ui.mixer_adjust == "color" {
        mixer_by_color(app, ui, d);
        return;
    }
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 6, bottom: 2 }, 3, 2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            for (label, key) in MIXER_GROUPS {
                if group_tab(ui, &format!("mixerGroup-{key}"), crate::i18n::tr(label), app.ui.mixer_group == key).clicked() {
                    app.ui.mixer_group = key.to_string();
                    drop_hidden_mixer_tool(app);
                }
            }
        });
    });
    let groups: &[(&str, &str)] = match app.ui.mixer_group.as_str() {
        "sat" => &MIXER_GROUPS[1..2],
        "lum" => &MIXER_GROUPS[2..3],
        "all" => &MIXER_GROUPS[..3],
        _ => &MIXER_GROUPS[..1],
    };
    let all = groups.len() > 1;
    for (label, key) in groups {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: if all { 8 } else { 2 }, bottom: 0 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let tool = tat_tool(key);
                let active = app.ui.tool == tool;
                if crate::widgets::icon_button(
                    ui,
                    &format!("tatMixer-{key}"),
                    Icon::Target,
                    vec2(22.0, 22.0),
                    active,
                    true,
                    "Targeted adjustment: drag up/down on the photo to adjust the colours there",
                )
                .clicked()
                {
                    set_tat(app, ui.ctx(), &tool, active);
                }
                if all {
                    let r = ui.label(egui::RichText::new(crate::i18n::tr(label)).color(t.text).strong().size(12.0));
                    register(ui.ctx(), format!("mixerHeading:{key}"), r.rect);
                }
            });
        });
        for (band, name) in lcc_develop::MIXER_BANDS.iter().zip(BAND_NAMES) {
            control_as(app, ui, d, &format!("mixer.{band}.{key}"), true, Some(name));
        }
    }
}

pub(crate) fn group_tab(ui: &mut egui::Ui, id: &str, label: &str, active: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let font = t.semibold(11.5);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font.clone(), t.text);
    let (r, resp) = ui.allocate_exact_size(vec2(galley.size().x, 20.0), Sense::click());
    crate::widgets::announce_selected(&resp, label.to_string(), active);
    register(ui.ctx(), format!("button:{id}"), r);
    let colour = if active || resp.hovered() { t.text } else { t.text_dim };
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, label, font, colour);
    if active {
        ui.painter().line_segment([pos2(r.left(), r.bottom() - 1.0), pos2(r.right(), r.bottom() - 1.0)], Stroke::new(1.5, t.text));
    }
    resp
}

fn mixer_by_color(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let bands = lcc_develop::MIXER_BANDS;
    let sel = bands.iter().position(|b| *b == app.ui.mixer_mode).unwrap_or(0);
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 8, bottom: 4 }, 3, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            for (i, (b, colour)) in bands.iter().zip(BAND_COLORS.iter()).enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                crate::widgets::announce(&resp, crate::i18n::tr(b));
                register(ui.ctx(), format!("mixerBand:{b}"), r);
                ui.painter().circle_filled(r.center(), 9.0, hex(colour));
                if i == sel {
                    ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(1.5, t.text));
                    ui.painter().circle_filled(r.center(), 2.0, Color32::WHITE);
                }
                if resp.clicked() {
                    app.ui.mixer_mode = b.to_string();
                }
            }
        });
    });
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 2 }, 2, 2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
            paint(ui.painter(), r, Icon::Target, t.icon);
            let items: &[(&str, &str)] =
                if crate::is_bw(d) { &[("lum", "B&W Mix")] } else { &[("hue", "Hue"), ("sat", "Saturation"), ("lum", "Luminance")] };
            for (k, label) in items {
                let tool = tat_tool(k);
                let active = app.ui.tool == tool;
                if text_button(ui, &format!("tatMixer-{k}"), crate::i18n::tr(label), active)
                    .on_hover_text(crate::i18n::tr("Targeted adjustment: drag up/down on the photo to adjust the colours there"))
                    .clicked()
                {
                    set_tat(app, ui.ctx(), &tool, active);
                }
            }
        });
    });
    let Some(&b) = bands.get(sel) else { return };
    if crate::is_bw(d) {
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            if crate::widgets::text_button(ui, "bwAuto", crate::i18n::tr("Auto"), false)
                .on_hover_text(crate::i18n::tr("Set the mix from the photo's colours"))
                .clicked()
            {
                app.run_reported(ui.ctx(), "develop.autoBwMix", json!({}));
            }
        });
        control(app, ui, d, &format!("bw.{b}"), true);
    } else {
        for (k, label) in [("hue", "Hue"), ("sat", "Saturation"), ("lum", "Luminance")] {
            control_as(app, ui, d, &format!("mixer.{b}.{k}"), true, Some(label));
        }
    }
}

pub(crate) fn oklch_color(l: f64, c: f64, h_deg: f64) -> Color32 {
    use lcc_color::perceptual::{lch_to_lab, oklab_to_2020};
    let lin = oklab_to_2020(lch_to_lab([l as f32, c as f32, (h_deg as f32).to_radians()]));
    let s = lcc_color::REC2020.to_space(&lcc_color::SRGB).apply_f32(lin);
    let e = s.map(|v| (lcc_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8);
    Color32::from_rgb(e[0], e[1], e[2])
}

/// The sliders of one Point Color swatch (`pointColor.<n>.<key>`), in groups: the group's heading (the first has none) and the keys of
/// its sliders. The one list of the Classic panel and the new look.
pub(crate) const POINT_COLOR_ROWS: [(Option<&str>, &[&str]); 3] = [
    (None, &["hueShift", "satShift", "lumShift", "variance"]),
    (Some("Uniformity"), &["hueUniformity", "satUniformity", "lumUniformity"]),
    (Some("Range"), &["range", "hueRange", "satRange", "lumRange"]),
];

/// The sliders of swatch `sel`: each group under its heading in Classic, one group after the other set apart by a space in the new look.
pub(crate) fn point_color_sliders(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, sel: usize) {
    for (i, (heading, keys)) in POINT_COLOR_ROWS.iter().enumerate() {
        match heading {
            Some(_) if crate::look::active(ui.ctx()) => set_break(ui),
            Some(heading) => sub_title(ui, crate::i18n::tr(heading)),
            None if i > 0 => set_break(ui),
            None => {}
        }
        for k in keys.iter() {
            control(app, ui, d, &format!("pointColor.{sel}.{k}"), true);
        }
    }
}

fn point_color(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let n = d.point_colors.len();
    if app.ui.point_color >= n && n > 0 {
        app.ui.point_color = n - 1;
    }
    let sel = app.ui.point_color;
    if crate::look::active(ui.ctx()) {
        return look_rows::point_color(app, ui, d);
    }
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 8, bottom: 4 }, 3, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let active = app.ui.tool == "pointColor";
            let full = n >= lcc_develop::MAX_POINT_COLORS;
            if crate::widgets::icon_button(
                ui,
                "pointColorPicker",
                Icon::Picker,
                vec2(26.0, 26.0),
                active,
                !full,
                crate::i18n::tr("Sample a colour on the photo"),
            )
            .clicked()
            {
                app.ui.tool = if active { String::new() } else { "pointColor".into() };
            }
            for (i, p) in d.point_colors.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                crate::widgets::announce(&resp, format!("{} {}", crate::i18n::tr("Point Color"), i + 1));
                register(ui.ctx(), format!("pointColor:{i}"), r);
                let swatch = oklch_color(p.lum, p.chroma, p.hue);
                ui.painter().rect_filled(r.shrink(2.0), 3.0, swatch);
                let resp = crate::color_readout::on_picker(resp, [swatch.r(), swatch.g(), swatch.b()]);
                if i == sel {
                    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.5, t.text), egui::StrokeKind::Inside);
                }
                if resp.clicked() {
                    app.ui.point_color = i;
                }
            }
        });
    });
    if n == 0 {
        egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 8 }, 2, 3)).show(
            ui,
            |ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Pick a colour on the photo with the eyedropper.")).size(12.0).color(t.text_dim));
            },
        );
        return;
    }
    point_color_sliders(app, ui, d, sel);
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 4, bottom: 8 }, 3, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            let mut v = app.ui.point_color_visualize;
            if ui.checkbox(&mut v, crate::i18n::tr("Visualize range")).changed() {
                app.ui.point_color_visualize = v;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, "pointColorDelete", crate::i18n::tr("Delete"), false).clicked() {
                    app.run_reported(ui.ctx(), "pointColor.delete", json!({"index": sel}));
                }
            });
        });
    });
}

fn wb_rows(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, raw: bool) {
    // the new look: the selector row and the two sliders in one card
    if crate::look::active(ui.ctx()) {
        plain_card(ui, |ui| {
            look_rows::wb_row(app, ui, d);
            wb_sliders(app, ui, d, raw);
        });
        return;
    }
    let t = Tokens::get(ui.ctx());
    if shown_here(app, ui, "option:wbSelector") {
        egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 2 }, 2, 2)).show(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    let active = app.ui.tool == "wbPicker";
                    let dense = t.dense;
                    let icon = if dense { 20.0 } else { 28.0 };
                    if crate::widgets::icon_button(ui, "wbPicker", Icon::Picker, vec2(icon, icon), active, true, "White Balance Selector (W)")
                        .clicked()
                    {
                        if active {
                            app.ui.tool.clear();
                        } else {
                            app.run_reported(ui.ctx(), "tool.wbPicker", json!({}));
                        }
                    }
                    if active {
                        let n = app.ui.wb_sample;
                        let r = crate::widgets::dropdown(ui, "wbSample", &format!("{n}×{n}"), t.font(13.0), t.text_label)
                            .on_hover_text(crate::i18n::tr("Sample size: the square of pixels the selector averages"));
                        egui::Popup::menu(&r).show(|ui| {
                            for s in crate::panels::detail::WB_SAMPLES {
                                if ui.pick_label(n == s, format!("{s}×{s}")).clicked() {
                                    app.ui.wb_sample = s;
                                }
                            }
                        });
                    }
                    ui.label(egui::RichText::new(crate::i18n::tr("WB:")).font(t.font(if dense { 11.0 } else { 13.0 })).color(t.text_dim));
                    let r = crate::widgets::dropdown(
                        ui,
                        "wbMode",
                        crate::i18n::tr(d.wb.mode.label()),
                        t.font(if dense { 12.5 } else { 14.0 }),
                        t.text_label,
                    );
                    egui::Popup::menu(&r).show(|ui| {
                        for m in WbMode::ALL {
                            if m == WbMode::Custom {
                                continue;
                            }
                            if ui.pick_label(d.wb.mode == m, crate::i18n::tr(m.label())).clicked() {
                                let mode = serde_json::to_value(m).unwrap_or_default();
                                app.run_reported(ui.ctx(), "develop.wb", json!({"mode": mode}));
                            }
                        }
                    });
                });
            },
        );
    }
    wb_sliders(app, ui, d, raw);
}

/// The Temp and Tint sliders (the relative scale for a rendered file), as far as the tool profile shows them.
fn wb_sliders(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, raw: bool) {
    for c in ["wb.temp", "wb.tint"] {
        if shown_here(app, ui, c) {
            custom_control(app, ui, d, c, raw);
        }
    }
}

fn hdr_button_tip(sdr_window: bool) -> String {
    let tip = crate::i18n::tr("Edit in HDR: highlights above SDR white, for HDR exports and displays");
    if sdr_window { format!("{tip}\n\n{}", crate::i18n::tr(HDR_SDR_WINDOW_NOTE)) } else { tip.to_string() }
}

pub(crate) const HDR_SDR_WINDOW_NOTE: &str = "This display isn't showing HDR (it is SDR, or HDR is off in the system settings), so the window shows the SDR rendition. HDR exports keep the full range.";

const SDR_SLIDERS_NOTE: &str = "These set how the photo looks on SDR displays and in SDR exports. Turn on Preview for SDR Display to see them.";

fn hdr_row(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    if !d.hdr.enabled {
        return;
    }
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 4, bottom: 4 }, 3, 3)).show(ui, |ui| {
        let mut v = app.ui.hdr_visualize;
        let r = ui.checkbox(&mut v, crate::i18n::tr("Visualize HDR"));
        register(ui.ctx(), "check:hdrVisualize", r.rect);
        if r.on_hover_text(crate::i18n::tr("Grey below SDR white; yellow, orange, red, magenta up to 1, 2, 3 and over 3 stops above it")).changed() {
            app.ui.hdr_visualize = v;
        }
        let hdr_window = app.hdr_headroom.is_some();
        let mut sdr = !hdr_window || !app.ui.hdr_preview;
        let r = ui.add_enabled(hdr_window, egui::Checkbox::new(&mut sdr, crate::i18n::tr("Preview for SDR Display")));
        register(ui.ctx(), "check:hdrSdrPreview", r.rect);
        let r = r
            .on_hover_text(crate::i18n::tr("Show the photo as SDR displays and SDR exports show it, to adjust its SDR Rendition"))
            .on_disabled_hover_text(crate::i18n::tr(HDR_SDR_WINDOW_NOTE));
        if r.changed()
            && let Err(e) = app.run("view.hdrPreview", json!({"on": !sdr}))
        {
            app.ui.status = e;
        }
    });
    control(app, ui, d, "hdr.maxEv", true);
}

const CONTRAST_MODES: [(lcc_develop::ContrastMode, &str, &str); 2] =
    [(lcc_develop::ContrastMode::Luminance, "Luminance", "luminance"), (lcc_develop::ContrastMode::Rgb, "RGB", "rgb")];

fn contrast_mode_row(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let items: [(&str, &str); 2] = CONTRAST_MODES.map(|(_, l, k)| (l, k));
    let active = CONTRAST_MODES.iter().position(|(m, _, _)| *m == d.light.contrast_mode);
    let mut chosen = None;
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 4, bottom: 2 }).show(ui, |ui| {
        // The label column is as wide as the label at the current UI font size and language, so the
        // switch never covers it (#2041); when both don't fit side by side the switch goes underneath.
        let full_w = ui.available_width();
        let galley = ui.painter().layout_no_wrap(crate::i18n::tr("Contrast Mode").to_string(), t.font(11.5), t.text_dim);
        let gap = 8.0;
        let label_w = galley.size().x.max(90.0f32.min(full_w * 0.4));
        let side_by_side = label_w + gap + contrast_mode_switch_min_width(ui, &items) <= full_w;
        let label_h = if side_by_side { 24.0f32.max(galley.size().y) } else { galley.size().y + 4.0 };
        let label_rect_w = if side_by_side { label_w } else { full_w };
        let (label_rect, resp) = ui.allocate_exact_size(egui::vec2(label_rect_w, label_h), egui::Sense::hover());
        register(ui.ctx(), "label:contrastMode", egui::Rect::from_min_size(label_rect.min, egui::vec2(galley.size().x.min(label_rect.width()), label_rect.height())));
        resp.on_hover_text(crate::i18n::tr(
            "Luminance adjusts tonal brightness while keeping linear channel ratios; RGB applies Contrast and Blacks across the Red, Green and Blue channels like an RGB tone curve",
        ));
        ui.painter().galley(egui::pos2(label_rect.left(), label_rect.center().y - galley.size().y / 2.0), galley, t.text_dim);
        let seg_rect = if side_by_side {
            egui::Rect::from_min_max(egui::pos2(label_rect.right() + gap, label_rect.top()), egui::pos2(label_rect.left() + full_w, label_rect.bottom()))
        } else {
            ui.available_rect_before_wrap()
        };
        let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(seg_rect).layout(egui::Layout::top_down(egui::Align::Min)));
        chosen = crate::widgets::segmented(&mut child_ui, "contrastMode", &items, active, 2);
        // The switch may be taller than the label row (touch sizes): claim the space it used.
        let used = child_ui.min_rect().union(label_rect);
        ui.advance_cursor_after_rect(used);
    });
    if let Some((mode, _, _)) = chosen.and_then(|i| CONTRAST_MODES.get(i)).copied()
        && mode != d.light.contrast_mode
    {
        merge_setting(app, ui.ctx(), &CONTRAST_MODE, json!(mode));
    }
}

/// The narrowest the Contrast Mode switch can be with each choice still readable beside its label.
fn contrast_mode_switch_min_width(ui: &egui::Ui, items: &[(&str, &str)]) -> f32 {
    let t = Tokens::get(ui.ctx());
    let widest = items
        .iter()
        .map(|(l, _)| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), t.semibold(11.5), t.text).size().x)
        .fold(0.0_f32, f32::max);
    (widest + 16.0) * items.len() as f32 + 4.0
}

/// One tab of Color Grading: the key `UiState::grading_mode` stores, the label of the tab and, for a single-wheel tab, the wheel it shows.
pub(crate) struct GradingTab {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    icon: Icon,
    pub(crate) wheel: Option<GradingWheel>,
}

/// A grading wheel: its place in `UiState::grading_hidden_for`, the word under it and where the develop settings keep it.
pub(crate) struct GradingWheel {
    pub(crate) index: usize,
    pub(crate) get: fn(&lcc_develop::ColorGrading) -> lcc_develop::Wheel,
}

/// The tabs of Color Grading, in the order they are drawn: the 3-way view and then one tab per wheel. The only table of the wheels
/// (their order, keys and labels): the 3-way view, the single-wheel tabs and the wheel itself all read it.
pub(crate) static GRADING_TABS: [GradingTab; 4] = [
    GradingTab { key: "3way", label: "3-Way", icon: Icon::GradeAll, wheel: None },
    GradingTab { key: "shadows", label: "Shadows", icon: Icon::GradeShadows, wheel: Some(GradingWheel { index: 0, get: |g| g.shadows }) },
    GradingTab { key: "midtones", label: "Midtones", icon: Icon::GradeMidtones, wheel: Some(GradingWheel { index: 1, get: |g| g.midtones }) },
    GradingTab { key: "highlights", label: "Highlights", icon: Icon::GradeHighlights, wheel: Some(GradingWheel { index: 2, get: |g| g.highlights }) },
];

/// The tab a stored mode names; an unknown (or a stale) mode reads as the 3-way view.
pub(crate) fn grading_tab(mode: &str) -> &'static GradingTab {
    GRADING_TABS.iter().find(|t| t.key == mode).unwrap_or(&GRADING_TABS[0])
}

/// The wheels in drawing order with the tab that shows each one alone.
pub(crate) fn grading_wheels() -> impl Iterator<Item = (&'static GradingTab, &'static GradingWheel)> {
    GRADING_TABS.iter().filter_map(|t| t.wheel.as_ref().map(|w| (t, w)))
}

fn grading(app: &mut LccApp, ui: &mut egui::Ui, d: &DevelopSettings, photo: PhotoId) {
    let tab = grading_tab(&app.ui.grading_mode);
    let mode = tab.key;
    if crate::look::active(ui.ctx()) {
        let items: Vec<(&str, Icon, &str)> = GRADING_TABS.iter().map(|t| (t.key, t.icon, t.label)).collect();
        if let Some(key) = look_rows::icon_keys(ui, "grading", &items, mode) {
            app.ui.grading_mode = key.to_string();
        }
    } else {
        egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 6, bottom: 2 }, 3, 2)).show(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for t in &GRADING_TABS {
                        let id = format!("grading-{}", t.key);
                        if crate::widgets::icon_button(ui, &id, t.icon, vec2(28.0, 28.0), t.key == mode, true, crate::i18n::tr(t.label)).clicked() {
                            app.ui.grading_mode = t.key.to_string();
                        }
                    }
                });
            },
        );
    }
    let w = ui.available_width();
    if let Some(wheel) = tab.wheel.as_ref() {
        let rad = (w * 0.3).clamp(40.0, 80.0);
        let (area, _) = ui.allocate_exact_size(vec2(w, rad * 2.0 + 40.0), Sense::hover());
        grading_wheel(app, ui, d, photo, tab, wheel, pos2(area.center().x, area.top() + rad + 10.0), rad, false);
        for (part, label) in [("hue", "Hue"), ("sat", "Saturation"), ("lum", "Luminance")] {
            control_as(app, ui, d, &format!("grading.{mode}.{part}"), true, Some(label));
        }
    } else {
        let rad = 40.0;
        let (area, _) = ui.allocate_exact_size(vec2(w, 276.0), Sense::hover());
        let at = [
            pos2(area.left() + w * 0.28, area.top() + 196.0),
            pos2(area.center().x, area.top() + 70.0),
            pos2(area.left() + w * 0.72, area.top() + 196.0),
        ];
        for (c, (t, wheel)) in at.into_iter().zip(grading_wheels()) {
            grading_wheel(app, ui, d, photo, t, wheel, c, rad, true);
        }
        for (t, _) in grading_wheels() {
            control_as(app, ui, d, &format!("grading.{}.lum", t.key), true, Some(t.label));
        }
    }
    set_break(ui);
    for c in ["grading.blending", "grading.balance"] {
        control(app, ui, d, c, true);
    }
}

#[allow(clippy::too_many_arguments)]
fn grading_wheel(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    d: &DevelopSettings,
    photo: PhotoId,
    tab: &GradingTab,
    wheel: &GradingWheel,
    c: Pos2,
    rad: f32,
    readout: bool,
) {
    let t = Tokens::get(ui.ctx());
    let (key, label, i) = (tab.key, tab.label, wheel.index);
    let wh = (wheel.get)(&d.grading);
    let hidden = app.ui.grading_hidden_for(photo).get(i).copied().unwrap_or(false);
    let r = Rect::from_center_size(c, vec2(rad * 2.0, rad * 2.0));
    let zone = r.expand(10.0);
    let hovering = ui.rect_contains_pointer(zone);
    let resp = ui.interact(r, egui::Id::new(("wheel", key)), Sense::click_and_drag());
    crate::widgets::announce(&resp, format!("{} {key}", crate::i18n::tr("Color wheel")));
    let resp = resp.on_hover_text(crate::i18n::tr(
        "Drag to set hue and saturation. Hold Shift to keep the hue, Cmd/Ctrl to keep the saturation, Alt/Option to fine-adjust. Double-click to reset.",
    ));
    register(ui.ctx(), format!("wheel:{key}"), r);
    paint_wheel(ui.painter(), c, rad);
    if hidden {
        ui.painter().circle_filled(c, rad, Color32::from_black_alpha(150));
    }
    if !readout {
        for f in [0.25f32, 0.5, 0.75] {
            let ring_rad = rad * f;
            let n = (ring_rad * std::f32::consts::TAU / 2.0).max(8.0) as usize;
            let ring: Vec<Pos2> = (0..=n).map(|k| c + egui::Vec2::angled(k as f32 / n as f32 * std::f32::consts::TAU) * ring_rad).collect();
            ui.painter().extend(egui::Shape::dashed_line(&ring, Stroke::new(0.8, Color32::from_white_alpha(45)), 4.0, 3.5));
        }
    }
    let a = (wh.hue as f32).to_radians();
    let dot = c + vec2(a.cos(), -a.sin()) * rad * (wh.sat as f32 / 100.0);
    let grab_id = egui::Id::new(("wheelGrab", key));
    let mods = ui.input(|i| WheelMods::from_modifiers(i.modifiers));
    let pointer = wheel_pointer(ui, &resp);
    let grab = match pointer {
        Some(q) if resp.dragged() || resp.clicked() => {
            let held = ui.data(|m| m.get_temp::<WheelGrab>(grab_id)).filter(|g| g.mods == mods && !resp.drag_started());
            Some(held.unwrap_or_else(|| {
                let origin = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).unwrap_or(q) } else { q };
                let g = WheelGrab::new(mods, wh.hue as f32, wh.sat as f32, origin - c, rad);
                ui.data_mut(|m| m.insert_temp(grab_id, g));
                g
            }))
        }
        _ => {
            ui.data_mut(|m| m.remove::<WheelGrab>(grab_id));
            None
        }
    };
    let guide = Stroke::new(1.5, Color32::from_white_alpha(170));
    match grab.and_then(|g| g.lock()) {
        Some(WheelLock::Hue(h)) => {
            let a = h.to_radians();
            ui.painter().line_segment([c, c + vec2(a.cos(), -a.sin()) * rad], guide);
        }
        Some(WheelLock::Sat(s)) => {
            ui.painter().circle_stroke(c, rad * s / 100.0, guide);
        }
        None => {}
    }
    ui.painter().circle_filled(c, 2.0, Color32::WHITE);
    ui.painter().circle_filled(dot, 5.0, if hidden { Color32::from_gray(150) } else { Color32::WHITE });
    ui.painter().circle_stroke(dot, 5.0, Stroke::new(1.0, Color32::BLACK));
    ui.painter().text(pos2(c.x, c.y + rad + 12.0), Align2::CENTER_CENTER, crate::i18n::tr(label), t.font(12.0), t.text_label);
    if resp.drag_started() {
        app.run_reported(ui.ctx(), "develop.beginInteraction", json!({"label": crate::i18n::tr_format!("{label} Grading", label = label)}));
    }
    if (resp.dragged() || resp.clicked())
        && let Some(q) = pointer
    {
        let (hue, sat) = grab.map_or_else(|| wheel_pick(q - c, rad, None), |g| g.pick(q - c, rad));
        app.run_reported(
            ui.ctx(),
            "develop.set",
            json!({"values": {format!("grading.{key}.hue"): hue.round(), format!("grading.{key}.sat"): sat.round()}}),
        );
    }
    if resp.drag_stopped() || resp.clicked() {
        app.run_reported(ui.ctx(), "develop.endInteraction", json!({}));
    }
    if resp.drag_stopped()
        && let Some(held) = ui.ctx().data_mut(|m| m.remove_temp::<WheelCapture>(egui::Id::new(WHEEL_CAPTURE)))
        && !held.dropped
    {
        give_pointer_back(ui.ctx(), held.origin);
    }
    if resp.double_clicked() {
        app.run_reported(ui.ctx(), "develop.set", json!({"values": {format!("grading.{key}.hue"): 0, format!("grading.{key}.sat"): 0}}));
    }
    if readout && (hovering || resp.dragged()) {
        ui.painter().text(
            pos2(c.x, r.top() - 13.0),
            Align2::CENTER_CENTER,
            format!("H {}°  S {}", wh.hue.round() as i64, wh.sat.round() as i64),
            t.font(11.0),
            t.text_label,
        );
    }
    if hovering || hidden {
        let eye = Rect::from_center_size(r.left_bottom() + vec2(2.0, -2.0), vec2(16.0, 16.0));
        let er = ui.interact(eye, egui::Id::new(("wheelEye", key)), Sense::click());
        crate::widgets::announce(&er, crate::i18n::tr("Show / hide"));
        register(ui.ctx(), format!("wheelEye:{key}"), eye);
        paint(ui.painter(), eye, if hidden { Icon::EyeOff } else { Icon::Eye }, if hidden { t.text_disabled } else { t.icon });
        let er = er.on_hover_text(crate::i18n::tr(if hidden { "Show this wheel's effect" } else { "Hide this wheel's effect" }));
        if er.clicked() {
            app.ui.set_grading_hidden(photo, i, !hidden);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WheelMods {
    pub keep_hue: bool,
    pub keep_sat: bool,
    pub fine: bool,
}

impl WheelMods {
    pub(crate) fn from_modifiers(m: egui::Modifiers) -> Self {
        Self { keep_hue: m.shift, keep_sat: m.command && !m.shift, fine: m.alt }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WheelLock {
    Hue(f32),
    Sat(f32),
}

const WHEEL_FINE: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelGrab {
    pub mods: WheelMods,
    hue: f32,
    sat: f32,
    origin: egui::Vec2,
}

impl WheelGrab {
    pub(crate) fn new(mods: WheelMods, hue: f32, sat: f32, origin: egui::Vec2, rad: f32) -> Self {
        let sat = if sat.is_finite() { sat.clamp(0.0, 100.0) } else { 0.0 };
        let hue = if hue.is_finite() && sat >= 1.0 { hue.rem_euclid(360.0) } else { wheel_pick(origin, rad, None).0 };
        Self { mods, hue, sat, origin }
    }

    pub(crate) fn lock(&self) -> Option<WheelLock> {
        if self.mods.keep_hue {
            Some(WheelLock::Hue(self.hue))
        } else if self.mods.keep_sat {
            Some(WheelLock::Sat(self.sat))
        } else {
            None
        }
    }

    pub(crate) fn pick(&self, v: egui::Vec2, rad: f32) -> (f32, f32) {
        let v = if self.mods.fine {
            let a = self.hue.to_radians();
            let puck = vec2(a.cos(), -a.sin()) * rad.max(1.0) * (self.sat / 100.0);
            puck + (v - self.origin) * WHEEL_FINE
        } else {
            v
        };
        wheel_pick(v, rad, self.lock())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct WheelCapture {
    pub(crate) origin: Pos2,
    pos: Pos2,
    pub(crate) dropped: bool,
    pass: u64,
}

pub(crate) const WHEEL_CAPTURE: &str = "wheelCapture";

fn wheel_travel(delta: egui::Vec2, motion: Option<egui::Vec2>) -> egui::Vec2 {
    if delta != egui::Vec2::ZERO {
        return delta;
    }
    motion.filter(|m| m.x.is_finite() && m.y.is_finite()).unwrap_or(egui::Vec2::ZERO)
}

pub(crate) fn wheel_pointer(ui: &egui::Ui, resp: &egui::Response) -> Option<Pos2> {
    let q = resp.interact_pointer_pos()?;
    if !resp.dragged() {
        return Some(q);
    }
    let ctx = ui.ctx();
    let id = egui::Id::new(WHEEL_CAPTURE);
    let held = ctx.data(|m| m.get_temp::<WheelCapture>(id)).filter(|_| !resp.drag_started());
    let mut cap = held.unwrap_or_else(|| {
        if cfg!(target_os = "macos") {
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::Locked));
        }
        WheelCapture { origin: ui.input(|i| i.pointer.press_origin()).unwrap_or(q), pos: q, ..Default::default() }
    });
    cap.pass = ctx.cumulative_pass_nr();
    if !cap.dropped {
        let (travel, unfocused) = ui.input(|i| {
            let unfocused = i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)));
            (wheel_travel(i.pointer.delta(), i.pointer.motion()), unfocused)
        });
        if !resp.drag_started() {
            cap.pos += travel;
        }
        if unfocused {
            give_pointer_back(ctx, cap.origin);
            cap.dropped = true;
        } else {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
    }
    ctx.data_mut(|m| m.insert_temp(id, cap));
    (!cap.dropped).then_some(cap.pos)
}

pub(crate) fn give_pointer_back(ctx: &egui::Context, origin: Pos2) {
    if cfg!(target_os = "macos") {
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
    }
    if cfg!(not(target_arch = "wasm32")) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorPosition(origin));
    }
}

pub(crate) fn wheel_pointer_frame_end(ctx: &egui::Context) {
    let id = egui::Id::new(WHEEL_CAPTURE);
    let Some(cap) = ctx.data(|m| m.get_temp::<WheelCapture>(id)) else { return };
    if cap.pass != ctx.cumulative_pass_nr() {
        ctx.data_mut(|m| m.remove::<WheelCapture>(id));
        if !cap.dropped {
            give_pointer_back(ctx, cap.origin);
        }
    } else if !cap.dropped {
        ctx.set_cursor_icon(egui::CursorIcon::None);
    }
}

pub(crate) fn wheel_pick(v: egui::Vec2, rad: f32, lock: Option<WheelLock>) -> (f32, f32) {
    let rad = rad.max(1.0);
    let v = if v.x.is_finite() && v.y.is_finite() { v } else { egui::Vec2::ZERO };
    let angle = || ((-v.y).atan2(v.x).to_degrees() + 360.0) % 360.0;
    match lock {
        Some(WheelLock::Hue(h)) => {
            let h = if h.is_finite() { h } else { 0.0 };
            let a = h.to_radians();
            let along = v.x * a.cos() - v.y * a.sin();
            (h, (along / rad * 100.0).clamp(0.0, 100.0))
        }
        Some(WheelLock::Sat(s)) => (angle(), if s.is_finite() { s.clamp(0.0, 100.0) } else { 0.0 }),
        None => (angle(), (v.length() / rad * 100.0).min(100.0)),
    }
}

pub(crate) fn paint_wheel(p: &egui::Painter, c: Pos2, rad: f32) {
    p.add(wheel_mesh(c, rad));
    p.circle_stroke(c, rad, Stroke::new(1.0, Color32::from_gray(40)));
}

pub(crate) fn wheel_mesh(c: Pos2, rad: f32) -> Mesh {
    const SEGMENTS: u32 = 72;
    const RINGS: u32 = 12;
    const CENTRE_V: f32 = 0.6;
    let colour = |hue_deg: f32, t: f32| {
        let rgb = lcc_color::perceptual::hsv_to_rgb(hue_deg, t, CENTRE_V + (1.0 - CENTRE_V) * t);
        let u = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        Color32::from_rgb(u(rgb[0]), u(rgb[1]), u(rgb[2]))
    };
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex { pos: c, uv: Pos2::ZERO, color: colour(0.0, 0.0) });
    let row = SEGMENTS + 1;
    for k in 1..=RINGS {
        let t = k as f32 / RINGS as f32;
        for i in 0..=SEGMENTS {
            let a = i as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
            mesh.vertices.push(Vertex { pos: c + vec2(a.cos(), -a.sin()) * rad * t, uv: Pos2::ZERO, color: colour(a.to_degrees(), t) });
        }
    }
    for i in 0..SEGMENTS {
        mesh.indices.extend([0, 1 + i, 2 + i]);
    }
    for k in 1..RINGS {
        let inner = 1 + (k - 1) * row;
        let outer = inner + row;
        for i in 0..SEGMENTS {
            mesh.indices.extend([inner + i, outer + i, outer + i + 1, inner + i, outer + i + 1, inner + i + 1]);
        }
    }
    mesh
}

fn quick_develop(app: &mut LccApp, ui: &mut egui::Ui, n: usize) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 0, bottom: 10 }, 0, 3)).show(ui, |ui| {
        ui.label(egui::RichText::new(crate::i18n::tr_format!("Quick Develop · {n} photos", n = n)).color(t.text_label).size(12.5));
        ui.add_space(4.0);
        egui::Grid::new("quick-develop").num_columns(5).spacing([4.0, 3.0]).show(ui, |ui| {
            for &(label, ctl, small, big) in crate::panels::quick_develop::step_rows() {
                ui.label(egui::RichText::new(crate::i18n::tr(label)).size(11.5).color(t.text_dim));
                for (txt, icon, d) in [
                    ("◀◀", Icon::ChevronDoubleLeft, -big),
                    ("◀", Icon::ChevronLeft, -small),
                    ("▶", Icon::ChevronRight, small),
                    ("▶▶", Icon::ChevronDoubleRight, big),
                ] {
                    let r = crate::widgets::arrow_button(ui, "", icon, false);
                    let tip = crate::panels::quick_develop::step_tip(label, d);
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &tip));
                    crate::widgets::register(ui.ctx(), format!("button:quick-{ctl}-{txt}"), r.rect);
                    if r.on_hover_text(tip).clicked() {
                        app.run_reported(ui.ctx(), "develop.quickAdjust", json!({"control": ctl, "delta": d}));
                    }
                }
                ui.end_row();
            }
        });
    });
}

fn lens_note(app: &mut LccApp, ui: &mut egui::Ui, id: lcc_catalog::PhotoId, has_lens: bool) {
    use crate::i18n::tr;
    use lcc_engine::lens_profiles::Match;
    let t = Tokens::get(ui.ctx());
    let Some(photo) = app.session.catalog.photo(id) else { return };
    let applied = match app.session.lens_match(photo) {
        None if has_lens => Some(tr("Correction from the file").to_string()),
        Some(Match::Found(name)) => Some(tr("Profile: {name}").replace("{name}", &name)),
        Some(Match::Chosen(name)) => Some(tr("Profile: {name} (chosen)").replace("{name}", &name)),
        _ => None,
    };
    if let Some(text) = applied {
        let r = ui.label(egui::RichText::new(text).size(11.0).color(t.text_dim));
        crate::widgets::register(ui.ctx(), "label:lensStatus", r.rect);
        return;
    }
    if has_lens {
        return;
    }
    let Some(state) = app.session.catalog.photo(id).and_then(|p| app.session.lens_match(p)) else { return };
    let text = match state {
        Match::NoDatabase => {
            let link = egui::RichText::new(tr("No lens database. Set one up or download it…")).size(11.0).color(t.accent).underline();
            let r = ui.add(egui::Label::new(link).sense(egui::Sense::click()));
            crate::widgets::register(ui.ctx(), "link:lensDbSetup", r.rect);
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                app.run_reported(ui.ctx(), "app.settings", serde_json::json!({"section": "lensProfiles"}));
            }
            return;
        }
        Match::NotRaw => tr("Lens profiles apply to raw photos only.").to_string(),
        Match::NoLensName => tr("No lens named in this photo's metadata.").to_string(),
        Match::NotFound(lens) => tr("No profile for {lens} in the lens database.").replace("{lens}", &lens),
        Match::NoFocal(lens) => tr("No focal length for {lens}: the photo has none and none was given.").replace("{lens}", &lens),
        Match::Found(_) | Match::Chosen(_) => return,
    };
    let r = ui.label(egui::RichText::new(text).size(11.0).color(t.text_dim));
    crate::widgets::register(ui.ctx(), "label:lensNote", r.rect);
}

/// What decides that the vignetting calibration shown for a photo may have changed: the settings, the placements read so far
/// and every map's state. One hash of these, so the panel asks the engine again only when one of them moved.
#[derive(Hash)]
struct CalibrationKey<'a> {
    develop: u64,
    placements: u64,
    maps: Vec<(&'a str, bool)>,
}

fn vignetting_calibration_key(app: &LccApp, d: &DevelopSettings) -> u64 {
    use std::hash::{Hash, Hasher};
    let key = CalibrationKey {
        develop: d.hash64(),
        placements: app.session.vignetting_calibration_placements.generation(),
        maps: app.session.catalog.vignetting_maps().map(|(id, r)| (id.as_str(), r.withdrawn)).collect(),
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// The words of an aperture and of a focal length wherever a calibration's source is told (the panel's line, the Replace question):
/// `f/4` and `f/1.8` as cameras show them, and a focal length in whole millimetres.
pub(crate) fn aperture_label(a: f64) -> String {
    format!("f/{}", lcc_engine::cmd::vignetting_calibration::aperture_text(a))
}

pub(crate) fn focal_label(f: f64) -> String {
    format!("{} mm", f.round())
}

/// A capture date as the panel shows it: the day, `2021-03-27` of `2021-03-27T10:00:00` (by characters, so a date with a
/// multi-byte character in it can't be cut inside one).
pub(crate) fn capture_day(captured: &str) -> String {
    captured.chars().take(10).collect()
}

/// Why a calibration can't serve a photo: `match.refused` of `vignettingCalibration.photo`
/// (`lcc_engine::vignetting_calibration_library::Refusal`, in its camelCase wording).
#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationRefusal {
    NotRaw,
    AnotherCamera,
    ImageArea,
    AnotherLens,
    FocalLength,
    Aperture,
    ApertureUnknown,
    /// A code this build doesn't know (an engine newer than the panel): kept, logged and shown in general words.
    Other(String),
}

impl CalibrationRefusal {
    pub(crate) fn parse(code: &str) -> Self {
        match code {
            "notRaw" => Self::NotRaw,
            "anotherCamera" => Self::AnotherCamera,
            "imageArea" => Self::ImageArea,
            "anotherLens" => Self::AnotherLens,
            "focalLength" => Self::FocalLength,
            "aperture" => Self::Aperture,
            "apertureUnknown" => Self::ApertureUnknown,
            other => {
                log::warn!("vignetting calibration: a refusal this panel doesn't know: {other}");
                Self::Other(other.to_string())
            }
        }
    }
}

/// What differs between a calibration's reference shot and a photo (`match.warnings`); the calibration still applies.
#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationWarning {
    LensUnknown,
    /// By how many millimetres (photo − reference); `None` when the engine gave no figure: the clause is then left out.
    FocalLength(Option<f64>),
    ApertureUnknown,
    Uneven,
    Other(String),
}

impl CalibrationWarning {
    pub(crate) fn parse(w: &Value) -> Option<Self> {
        let Some(kind) = w["kind"].as_str() else {
            log::warn!("vignetting calibration: a warning with no kind: {w}");
            return None;
        };
        Some(match kind {
            "lensUnknown" => Self::LensUnknown,
            "focalLength" => Self::FocalLength(w["diff"].as_f64().filter(|d| d.is_finite())),
            "apertureUnknown" => Self::ApertureUnknown,
            "uneven" => Self::Uneven,
            other => {
                log::warn!("vignetting calibration: a warning this panel doesn't know: {other}");
                Self::Other(other.to_string())
            }
        })
    }
}

/// How a reference was exposed (`Exposure::verdict`): the advice that goes with a reading.
#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationVerdict {
    Under,
    NearClip,
    Ok,
    Other(String),
}

impl CalibrationVerdict {
    pub(crate) fn parse(code: &str) -> Self {
        match code {
            "under" => Self::Under,
            "nearClip" => Self::NearClip,
            "ok" => Self::Ok,
            other => {
                log::warn!("vignetting calibration: an exposure verdict this panel doesn't know: {other}");
                Self::Other(other.to_string())
            }
        }
    }
}

/// How a calibration fits one photo (`match` of `vignettingCalibration.photo`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CalibrationMatch {
    pub(crate) refused: Option<CalibrationRefusal>,
    pub(crate) warnings: Vec<CalibrationWarning>,
}

impl CalibrationMatch {
    pub(crate) fn parse(m: &Value) -> Self {
        Self {
            refused: m["refused"].as_str().map(CalibrationRefusal::parse),
            warnings: m["warnings"].as_array().into_iter().flatten().filter_map(CalibrationWarning::parse).collect(),
        }
    }
}

/// The setup a calibration was made with (`map_json` of the engine): what the panel names it by.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibrationSource {
    pub(crate) lens: Option<String>,
    pub(crate) focal: Option<f64>,
    pub(crate) aperture: Option<f64>,
    pub(crate) model: Option<String>,
    pub(crate) file_name: Option<String>,
    pub(crate) captured: Option<String>,
}

impl CalibrationSource {
    pub(crate) fn parse(m: &Value) -> Self {
        let text = |k: &str| m[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        Self {
            lens: text("lens"),
            focal: m["focal"].as_f64().filter(|f| f.is_finite()),
            aperture: m["aperture"].as_f64().filter(|a| a.is_finite()),
            model: text("model"),
            file_name: text("fileName"),
            captured: text("captured"),
        }
    }

    /// "NIKKOR Z 85mm f/1.8 S, 85 mm, f/1.8, Nikon Z 8": what is known of it, the parts it has.
    pub(crate) fn line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.extend(self.lens.clone());
        parts.extend(self.focal.map(focal_label));
        parts.extend(self.aperture.map(aperture_label));
        parts.extend(self.model.clone());
        parts.join(", ")
    }

    /// "From REF_0001.NEF, 2021-03-27", or the one of the two there is; `None` when it has neither.
    pub(crate) fn origin_line(&self) -> Option<String> {
        use crate::i18n::tr;
        let day = self.captured.as_deref().map(capture_day);
        match (self.file_name.as_deref(), day.as_deref()) {
            (Some(file), Some(day)) => Some(tr("From {file}, {date}").replace("{file}", file).replace("{date}", day)),
            (Some(file), None) => Some(tr("From {file}").replace("{file}", file)),
            (None, Some(day)) => Some(tr("From {file}").replace("{file}", day)),
            (None, None) => None,
        }
    }
}

/// A calibration of the catalog or of the library, as the panel lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CalibrationMap {
    pub(crate) id: String,
    pub(crate) source: CalibrationSource,
    pub(crate) withdrawn: bool,
}

impl CalibrationMap {
    pub(crate) fn parse(m: &Value) -> Self {
        Self {
            id: m["id"].as_str().unwrap_or_default().to_string(),
            source: CalibrationSource::parse(m),
            withdrawn: m["withdrawn"].as_bool() == Some(true),
        }
    }
}

/// Why Apply has no reference to pick for a photo (`auto.none`).
#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationNone {
    NoReference,
    NoReferenceAtAperture,
    NotRaw,
    Other(String),
}

impl CalibrationNone {
    pub(crate) fn parse(code: &str) -> Self {
        match code {
            "noReference" => Self::NoReference,
            "noReferenceAtAperture" => Self::NoReferenceAtAperture,
            "notRaw" => Self::NotRaw,
            other => {
                log::warn!("vignetting calibration: a reason for no reference this panel doesn't know: {other}");
                Self::Other(other.to_string())
            }
        }
    }
}

/// What Apply would use for the photo now (`auto`).
#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationAuto {
    Pick(CalibrationSource),
    None { why: CalibrationNone, aperture: Option<f64> },
}

/// The reply of `vignettingCalibration.photo`, read once: the panel's three note writers and its layout use this and never
/// the JSON, so a code or a key the panel doesn't know shows up here (as `Other`, an absent value) and not in a string match.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationInfo {
    pub(crate) raw: bool,
    pub(crate) missing: bool,
    /// The calibration the photo uses (`None`: it uses none).
    pub(crate) map: Option<CalibrationMap>,
    pub(crate) matched: CalibrationMatch,
    /// Whether the reference photo is in this catalog.
    pub(crate) reference_in_catalog: bool,
    pub(crate) profile_vignetting_replaced: bool,
    pub(crate) auto: CalibrationAuto,
    /// The calibrations this photo is the reference of.
    pub(crate) reference_of: Vec<CalibrationMap>,
}

impl CalibrationInfo {
    pub(crate) fn parse(v: &Value) -> Self {
        let auto = &v["auto"];
        let auto = match auto["none"].as_str() {
            Some(why) => CalibrationAuto::None { why: CalibrationNone::parse(why), aperture: auto["aperture"].as_f64().filter(|a| a.is_finite()) },
            None if auto["id"].is_string() => CalibrationAuto::Pick(CalibrationSource::parse(auto)),
            // neither a reference nor a reason: the reply is not the one this panel knows
            None => {
                log::warn!("vignetting calibration: an `auto` with neither a reference nor a reason: {auto}");
                CalibrationAuto::None { why: CalibrationNone::NoReference, aperture: None }
            }
        };
        Self {
            raw: v["raw"].as_bool().unwrap_or(false),
            missing: v["missing"].as_bool() == Some(true),
            map: v["map"].is_object().then(|| CalibrationMap::parse(&v["map"])),
            matched: CalibrationMatch::parse(&v["match"]),
            reference_in_catalog: v.field("reference").field("inCatalog").as_bool() == Some(true),
            profile_vignetting_replaced: v["profileVignettingReplaced"].as_bool() == Some(true),
            auto,
            reference_of: v["referenceOf"].as_array().into_iter().flatten().map(CalibrationMap::parse).collect(),
        }
    }

    /// Whether Apply has a reference for this photo.
    fn auto_pick(&self) -> Option<&CalibrationSource> {
        match &self.auto {
            CalibrationAuto::Pick(s) => Some(s),
            CalibrationAuto::None { .. } => None,
        }
    }
}

/// What Create said about its reference (`vignettingCalibration.create`'s result), the part the panel shows.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationReport {
    pub(crate) map_id: String,
    /// The reference's green level in the middle and in the darkest corner, as shares of white; `None` when the engine gave none.
    pub(crate) centre: Option<f64>,
    pub(crate) darkest: Option<f64>,
    pub(crate) verdict: Option<CalibrationVerdict>,
    pub(crate) kept_for_other_areas: bool,
    pub(crate) vr: bool,
}

impl CalibrationReport {
    pub(crate) fn parse(r: &Value) -> Self {
        let e = r.field("exposure");
        Self {
            map_id: r.field("map").field("id").as_str().unwrap_or_default().to_string(),
            centre: e.field("centre").get(1).and_then(Value::as_f64).filter(|c| c.is_finite()),
            darkest: e["darkest"].as_f64().filter(|c| c.is_finite()),
            verdict: e["verdict"].as_str().map(CalibrationVerdict::parse),
            kept_for_other_areas: r["keptForOtherAreas"].as_array().is_some_and(|a| !a.is_empty()),
            vr: r["vr"].as_bool() == Some(true),
        }
    }
}

/// `vignettingCalibration.photo` for photo `id`, asked again only when `vignetting_calibration_key` moved. A reply that is an
/// error is told once (a toast) and kept as "not read" until the key moves: it is not shown as a photo with no calibration.
pub(crate) fn vignetting_calibration_info(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, d: &DevelopSettings) -> Option<CalibrationInfo> {
    let hash = vignetting_calibration_key(app, d);
    if let Some((pid, h, v)) = &app.ui.vignetting_calibration_info
        && (*pid, *h) == (id, hash)
    {
        return v.clone();
    }
    let reply = app.run("vignettingCalibration.photo", json!({"id": id.0}));
    let info = app.report_once(ctx, reply).map(|v| CalibrationInfo::parse(&v));
    app.ui.vignetting_calibration_info = Some((id, hash, info.clone()));
    info
}

pub(crate) fn vignetting_calibration_refusal(m: &CalibrationMatch) -> Option<String> {
    use crate::i18n::tr;
    Some(
        match m.refused.as_ref()? {
            CalibrationRefusal::ImageArea => tr("This calibration doesn't fit this photo's image area"),
            CalibrationRefusal::AnotherCamera => tr("Made with another camera"),
            CalibrationRefusal::AnotherLens => tr("Made with another lens"),
            CalibrationRefusal::FocalLength => tr("Made at another focal length"),
            CalibrationRefusal::Aperture => tr("Made at another aperture"),
            CalibrationRefusal::ApertureUnknown => tr("Only one of the photo and the reference records its aperture"),
            CalibrationRefusal::NotRaw => tr("Vignetting calibrations are made from raw photos"),
            CalibrationRefusal::Other(_) => tr("This calibration can't be used for this photo"),
        }
        .to_string(),
    )
}

pub(crate) fn vignetting_calibration_note(m: &CalibrationMatch) -> Option<String> {
    use crate::i18n::tr;
    let parts: Vec<String> = m
        .warnings
        .iter()
        .filter_map(|w| {
            Some(match w {
                // (no figure from the engine: no clause, not "+0 mm")
                CalibrationWarning::FocalLength(diff) => format!("{:+} mm", (*diff)?),
                CalibrationWarning::LensUnknown => tr("lens not recorded, can't be checked").to_string(),
                CalibrationWarning::ApertureUnknown => tr("aperture not recorded, can't be checked").to_string(),
                CalibrationWarning::Uneven => tr("unevenly lit reference").to_string(),
                CalibrationWarning::Other(_) => tr("differs from the reference").to_string(),
            })
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub(crate) fn vignetting_calibration_exposure_lines(report: &CalibrationReport) -> Vec<String> {
    use crate::i18n::tr;
    let pct = |v: f64| format!("{:.0}", v * 100.0);
    let mut out = Vec::new();
    // (a level the engine didn't give is not "0 %": no line)
    if let (Some(centre), Some(darkest)) = (report.centre, report.darkest) {
        out.push(
            tr("Reference: centre at {centre} % of white, darkest corner at {corner} %")
                .replace("{centre}", &pct(centre))
                .replace("{corner}", &pct(darkest)),
        );
    }
    match report.verdict {
        Some(CalibrationVerdict::Under) => out.push(tr("Underexposed: aim the histogram peak at 2/3 to 3/4 of its width").to_string()),
        Some(CalibrationVerdict::NearClip) => out.push(tr("Close to clipping: expose a little less").to_string()),
        Some(CalibrationVerdict::Ok | CalibrationVerdict::Other(_)) | None => {}
    }
    if report.kept_for_other_areas {
        out.push(tr("References for other image areas with this lens and aperture stay in use for those shots").to_string());
    }
    if report.vr {
        out.push(tr("VR was on: turn it off for references for the most precise result").to_string());
    }
    out
}

fn start_vignetting_calibration_create(app: &mut LccApp, ctx: &egui::Context, id: PhotoId) {
    use crate::i18n::tr;
    let (path, file_name, captured) = match lcc_engine::cmd::vignetting_calibration::reference_file(&app.session, id) {
        Ok(f) => f,
        Err(e) => return app.toast_error(ctx, e.to_string()),
    };
    use lcc_engine::cmd::vignetting_calibration::{MeasureError, Measured};
    app.ui.vignetting_calibration_creating = Some(id);
    app.ui.vignetting_calibration_pending = None;
    let work = move || lcc_engine::cmd::vignetting_calibration::measure(&path, &file_name, captured);
    let done = move |app: &mut LccApp, ctx: &egui::Context, measured: Result<Measured, MeasureError>| {
        app.ui.vignetting_calibration_creating = None;
        app.ui.vignetting_calibration_info = None;
        match measured {
            Err(MeasureError::Implausible(p)) => {
                app.toast_error(ctx, format!("{}. {}", tr("This photo doesn't look like a flat-field reference"), plausibility_reasons(&p.reasons)));
            }
            Err(MeasureError::Other(e)) => app.toast_error(ctx, e),
            Ok(m) => {
                if let Err(e) = continue_vignetting_calibration(app, id, m, false) {
                    app.toast_error(ctx, e);
                }
            }
        }
    };
    if let Err(e) = crate::tasks::spawn_died(
        app,
        tr("Measuring the vignetting reference"),
        crate::tasks::Row::Show("vignettingCalibration", lcc_engine::activity::Cancel::Drop("measures; the UI thread keeps the map")),
        work,
        done,
        // a worker that died never reaches `done`, the step that ends "creating": say why instead
        |app, ctx, why| {
            app.ui.vignetting_calibration_creating = None;
            app.toast_error(ctx, why);
        },
    ) {
        app.ui.vignetting_calibration_creating = None;
        app.toast_error(ctx, e);
    }
}

pub(crate) fn continue_vignetting_calibration(
    app: &mut LccApp,
    id: PhotoId,
    m: lcc_engine::cmd::vignetting_calibration::Measured,
    anyway: bool,
) -> Result<Value, String> {
    use lcc_engine::cmd::vignetting_calibration as vc;
    if m.plausibility.verdict == lcc_raw::vignetting_plausibility::Verdict::Borderline && !anyway {
        let reasons = plausibility_reasons(&m.plausibility.reasons);
        app.ui.vignetting_calibration_pending = Some((id, Box::new(m)));
        app.ui.dialog = Some(crate::state::Dialog::VignettingCreateAnyway { photo: id.0, reasons });
        return Ok(Value::Null);
    }
    let conflicts = vc::conflicts(&app.session, &m);
    if !conflicts.is_empty() {
        let olds: Vec<&lcc_develop::EmbeddedVignettingMap> = conflicts.iter().map(|e| &e.map).collect();
        let mut question = replace_question(&olds);
        let lib = &lcc_engine::vignetting_calibration_library::coverage;
        if olds.iter().any(|old| lib(old) != lib(&m.map)) {
            question = format!("{question} {}", crate::i18n::tr("The new reference covers its image area too."));
        }
        app.ui.vignetting_calibration_pending = Some((id, Box::new(m)));
        app.ui.dialog = Some(crate::state::Dialog::VignettingReplace { photo: id.0, question });
        return Ok(Value::Null);
    }
    commit_vignetting_calibration(app, id, m, false)
}

/// The Replace question for the references in use that a new one would replace (`conflicts`, at least one): the setup they share in
/// words and where each came from. With several, all of them are named: the commit withdraws every one of them.
pub(crate) fn replace_question(olds: &[&lcc_develop::EmbeddedVignettingMap]) -> String {
    use crate::i18n::tr;
    let Some(first) = olds.first() else { return String::new() };
    let s = &first.source;
    let mut lens = s.lens.clone().filter(|l| !l.trim().is_empty()).unwrap_or_else(|| tr("this lens").to_string());
    if let (true, Some(f)) = (s.lens.as_deref().is_some_and(lcc_engine::vignetting_calibration_library::is_zoom), s.focal_length) {
        lens = format!("{lens} ({})", focal_label(f));
    }
    let aperture = s.aperture.map_or_else(|| "?".to_string(), aperture_label);
    let origin = |m: &lcc_develop::EmbeddedVignettingMap| {
        let file = m.source.file_name.as_deref().unwrap_or("");
        format!("{file}, {}", m.source.captured.as_deref().map(capture_day).unwrap_or_default())
    };
    if let [only] = olds {
        return tr("There's already a reference for {lens} at {aperture} on {camera} (from {file}, {date}). Replace it?")
            .replace("{lens}", &lens)
            .replace("{aperture}", &aperture)
            .replace("{camera}", s.model.as_deref().unwrap_or(""))
            .replace("{file}", only.source.file_name.as_deref().unwrap_or(""))
            .replace("{date}", &only.source.captured.as_deref().map(capture_day).unwrap_or_default());
    }
    let from: Vec<String> = olds.iter().map(|m| origin(m)).collect();
    tr("There are already {n} references for {lens} at {aperture} on {camera} (from {sources}). Replace them?")
        .replace("{n}", &olds.len().to_string())
        .replace("{lens}", &lens)
        .replace("{aperture}", &aperture)
        .replace("{camera}", s.model.as_deref().unwrap_or(""))
        .replace("{sources}", &from.join("; "))
}

fn commit_vignetting_calibration(
    app: &mut LccApp,
    id: PhotoId,
    m: lcc_engine::cmd::vignetting_calibration::Measured,
    replace: bool,
) -> Result<Value, String> {
    let report = lcc_engine::cmd::vignetting_calibration::commit_measured(&mut app.session, id, m, true, replace).map_err(|e| e.to_string())?;
    app.ui.vignetting_calibration_info = None;
    app.ui.vignetting_calibration_report = Some((id, CalibrationReport::parse(&report)));
    if let Some(ctx) = app.tasks.repaint.clone() {
        app.toast(&ctx, crate::i18n::tr("Vignetting calibration created"));
    }
    Ok(report)
}

fn take_pending(app: &mut LccApp, photo: u64) -> Result<(PhotoId, lcc_engine::cmd::vignetting_calibration::Measured), String> {
    app.ui
        .vignetting_calibration_pending
        .take()
        .filter(|(id, _)| id.0 == photo)
        .map(|(id, m)| (id, *m))
        .ok_or_else(|| crate::i18n::tr("The measured reference is gone; Create again").to_string())
}

pub(crate) fn create_vignetting_calibration_anyway(app: &mut LccApp, photo: u64) -> Result<Value, String> {
    let (id, m) = take_pending(app, photo)?;
    continue_vignetting_calibration(app, id, m, true)
}

pub(crate) fn replace_vignetting_calibration(app: &mut LccApp, photo: u64) -> Result<Value, String> {
    let (id, m) = take_pending(app, photo)?;
    commit_vignetting_calibration(app, id, m, true)
}

fn plausibility_reasons(reasons: &[lcc_raw::vignetting_plausibility::Reason]) -> String {
    use crate::i18n::tr;
    use lcc_raw::vignetting_plausibility::Reason;
    let text: Vec<&str> = reasons
        .iter()
        .map(|r| match r {
            Reason::Detail => tr("It has detail in it: a flat-field reference shows only an even surface"),
            Reason::Colour => tr("Its colours aren't even"),
            Reason::Shape => tr("It doesn't get darker evenly from the middle toward the edges"),
            Reason::NoFalloff => tr("It doesn't get darker toward the edges"),
            Reason::Dark => tr("It is too dark"),
            Reason::Clipped => tr("Parts of it are clipped"),
        })
        .collect();
    format!("{}.", text.join(". "))
}

/// The Apply button's tooltip while there is nothing to apply: the reason the engine gave for it.
pub(crate) fn calibration_apply_unavailable(why: &CalibrationNone, aperture: Option<f64>) -> String {
    use crate::i18n::tr;
    match (why, aperture) {
        (CalibrationNone::NoReferenceAtAperture, Some(a)) => {
            tr("No reference at {aperture} for this lens yet").replace("{aperture}", &aperture_label(a))
        }
        (CalibrationNone::NotRaw, _) => tr("Vignetting calibrations are made from raw photos").to_string(),
        // (and a reason this build doesn't know says the general thing)
        _ => tr("No reference for this camera and lens yet").to_string(),
    }
}

fn vignetting_calibration_section(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings) {
    use crate::i18n::tr;
    let t = Tokens::get(ui.ctx());
    sub_title(ui, tr("Vignetting Calibration"));
    // (a reply that could not be read was told once: there is nothing to show of it)
    let Some(info) = vignetting_calibration_info(app, ui.ctx(), id, d) else { return };
    let note = |ui: &mut egui::Ui, text: &str, key: &str| {
        let r = ui.label(egui::RichText::new(text).size(11.0).color(t.text_dim));
        register(ui.ctx(), key, r.rect);
    };
    let mut run: Option<(&str, Value)> = None;
    let map = info.map.as_ref();
    let has_map = map.is_some();
    let missing = info.missing;
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 2, bottom: 4 }, 2, 3)).show(ui, |ui| {
        let raw = info.raw;
        let measuring = app.ui.vignetting_calibration_creating.is_some();
        let selected = app.session.selection.ids.len();
        let can_apply = selected > 1 || info.auto_pick().is_some();
        ui.horizontal_wrapped(|ui| {
            let r = ui.add_enabled_ui(raw && !measuring, |ui| text_button(ui, "vignettingCalibrationCreate", "Create", false)).inner;
            register(ui.ctx(), "button:vignettingCalibrationCreate", r.rect);
            let r = if raw {
                r.on_hover_text(tr("Measure this photo as a reference: an even screen or a diffuser, shot with the lens and aperture of the photos"))
            } else {
                r.on_disabled_hover_text(tr("Vignetting calibrations are made from raw photos"))
            };
            if r.clicked() {
                start_vignetting_calibration_create(app, ui.ctx(), id);
            }
            let r = ui.add_enabled_ui(can_apply, |ui| text_button(ui, "vignettingCalibrationApply", "Apply", false)).inner;
            register(ui.ctx(), "button:vignettingCalibrationApply", r.rect);
            let r = if let CalibrationAuto::None { why, aperture } = &info.auto
                && !can_apply
            {
                r.on_disabled_hover_text(calibration_apply_unavailable(why, *aperture))
            } else if selected > 1 {
                r.on_hover_text(tr("Each of the {n} selected photos gets the reference that fits it").replace("{n}", &selected.to_string()))
            } else {
                r.on_hover_text(tr("Apply the reference that fits this photo"))
            };
            if r.clicked() {
                let ids: Vec<u64> = if selected > 1 { app.session.selection.ids.iter().map(|p| p.0).collect() } else { vec![id.0] };
                run = Some(("vignettingCalibration.apply", json!({"ids": ids})));
            }
            if has_map {
                let r = text_button(ui, "vignettingCalibrationRemove", "Remove", false);
                register(ui.ctx(), "button:vignettingCalibrationRemove", r.rect);
                if r.clicked() {
                    run = Some(("vignettingCalibration.remove", json!({"ids": [id.0]})));
                }
            }
        });
        if app.ui.vignetting_calibration_creating == Some(id) {
            note(ui, tr("Measuring the vignetting reference…"), "label:vignettingCalibrationMeasuring");
        }
        for (k, m) in info.reference_of.iter().filter(|m| !m.withdrawn).enumerate() {
            let line = tr("This photo is a vignetting reference ({reference})").replace("{reference}", &m.source.line());
            note(ui, &line, &format!("label:vignettingCalibrationIsReference{k}"));
            let r = text_button(ui, &format!("vignettingCalibrationWithdraw{k}"), "Stop Using as Reference", false)
                .on_hover_text(tr("Apply no longer picks this reference; photos that use it keep it"));
            register(ui.ctx(), format!("button:vignettingCalibrationWithdraw{k}"), r.rect);
            if r.clicked() {
                run = Some(("vignettingCalibration.withdraw", json!({"map": m.id})));
            }
        }
        let Some(map) = map else {
            if let Some(auto) = info.auto_pick() {
                note(ui, &tr("Apply uses {reference}").replace("{reference}", &auto.line()), "label:vignettingCalibrationAuto");
            }
            return;
        };
        if missing {
            note(ui, tr("This photo's vignetting map is missing"), "label:vignettingCalibrationMissing");
            return;
        }
        let r = ui.label(egui::RichText::new(map.source.line()).size(11.5));
        register(ui.ctx(), "label:vignettingCalibrationSource", r.rect);
        let origin = map.source.origin_line();
        if info.reference_in_catalog {
            ui.horizontal_wrapped(|ui| {
                if let Some(origin) = &origin {
                    note(ui, origin, "label:vignettingCalibrationReference");
                }
                let link = egui::RichText::new(tr("Show Reference")).size(11.0).color(t.accent).underline();
                let r = ui.add(egui::Label::new(link).sense(egui::Sense::click()));
                register(ui.ctx(), "link:vignettingCalibrationShowReference", r.rect);
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    run = Some(("vignettingCalibration.showReference", json!({"id": id.0})));
                }
            });
        } else {
            if let Some(origin) = &origin {
                note(ui, origin, "label:vignettingCalibrationReference");
            }
            note(
                ui,
                tr("The reference photo is no longer in this catalog; the correction still applies"),
                "label:vignettingCalibrationReferenceGone",
            );
        }
        if let Some(n) = vignetting_calibration_refusal(&info.matched) {
            note(ui, &n, "label:vignettingCalibrationRefused");
        }
        if let Some(n) = vignetting_calibration_note(&info.matched) {
            note(ui, &n, "label:vignettingCalibrationNote");
        }
        if let Some((_, report)) = app.ui.vignetting_calibration_report.as_ref().filter(|(p, r)| *p == id && r.map_id == map.id) {
            for (k, line) in vignetting_calibration_exposure_lines(report).iter().enumerate() {
                note(ui, line, &format!("label:vignettingCalibrationExposure{k}"));
            }
        }
        if info.profile_vignetting_replaced {
            note(ui, tr("Profile vignetting is replaced by the vignetting calibration"), "label:vignettingCalibrationReplacesProfile");
        }
    });
    if has_map {
        control_short(app, ui, d, "optics.vignettingCalibrationAmount", !missing);
    }
    if let Some((c, p)) = run {
        app.ui.vignetting_calibration_info = None;
        let result = app.run(c, p);
        app.report(ui.ctx(), result);
    }
}

/// The focal length of a picked lens as the box shows it: the stored one, the one being set (before it is stored), or none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FocalLength {
    Stored(f64),
    Pending(f64),
    Unknown,
}

impl FocalLength {
    pub(crate) fn of(stored: Option<f64>, pending: Option<f64>) -> Self {
        match (stored.filter(|f| f.is_finite()), pending.filter(|f| f.is_finite())) {
            (Some(f), _) => Self::Stored(f),
            (None, Some(f)) => Self::Pending(f),
            (None, None) => Self::Unknown,
        }
    }

    /// Where a drag starts from; an unknown focal length starts at a normal lens, which is shown only once it is moved.
    pub(crate) fn value(self) -> f64 {
        match self {
            Self::Stored(f) | Self::Pending(f) => f,
            Self::Unknown => 50.0,
        }
    }

    /// The text of the box for the value `v` it holds: a dash while no focal length is known, not an invented 50 mm.
    pub(crate) fn text(self, v: f64) -> String {
        match self {
            Self::Unknown => "–".to_string(),
            Self::Stored(_) | Self::Pending(_) => format!("{} mm", v.round()),
        }
    }
}

/// Whether the focal length box commits (`lens.choose`) this frame: a typed value (changed, not dragged) and the end of a drag, not
/// every frame of a drag.
pub(crate) fn focal_commits(changed: bool, dragged: bool, drag_stopped: bool) -> bool {
    (changed && !dragged) || drag_stopped
}

fn lens_picker(app: &mut LccApp, ui: &mut egui::Ui, id: lcc_catalog::PhotoId, d: &lcc_develop::DevelopSettings) {
    use crate::i18n::tr;
    let Some(photo) = app.session.catalog.photo(id) else { return };
    if !photo.develops_raw() {
        return;
    }
    let photo_focal = photo.meta.focal_mm.is_some_and(|f| f.is_finite() && f > 0.0);
    let Some(db) = lcc_engine::lens_profiles::database() else { return };
    let picked = d.optics.lens.clone();
    let t = Tokens::get(ui.ctx());
    let make = picked.as_ref().and_then(|l| l.make.clone()).or_else(|| app.ui.lens_pick_make.clone());
    let auto = tr("Auto").to_string();
    let mut action: Option<serde_json::Value> = None;
    egui::Grid::new("lens-picker").num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
        ui.label(egui::RichText::new(tr("Make")).size(11.5).color(t.text_dim));
        let r = crate::widgets::combo_box("lens-make").width(150.0).selected_text(make.clone().unwrap_or_else(|| auto.clone())).show_ui(ui, |ui| {
            if ui.pick_label(picked.is_none() && make.is_none(), &auto).clicked() {
                app.ui.lens_pick_make = None;
                action = Some(serde_json::Value::Null);
            }
            let mut makers: Vec<&str> = db.lenses.iter().map(|l| l.maker.trim()).filter(|m| !m.is_empty()).collect();
            makers.sort_by_cached_key(|m| lcc_catalog::names::name_key(m));
            // (one makers' key for the order and for what counts as the same maker)
            makers.dedup_by(|a, b| lcc_catalog::names::sort_key(a) == lcc_catalog::names::sort_key(b));
            for m in makers {
                if ui.pick_label(make.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(m)), m).clicked() {
                    app.ui.lens_pick_make = Some(m.to_string());
                }
            }
        });
        crate::widgets::register(ui.ctx(), "combo:lensMake", r.response.rect);
        ui.end_row();
        ui.label(egui::RichText::new(tr("Model")).size(11.5).color(t.text_dim));
        let model_text = picked.as_ref().map(|l| l.model.clone()).unwrap_or_else(|| auto.clone());
        let r = ui
            .add_enabled_ui(make.is_some(), |ui| {
                crate::widgets::combo_box("lens-model").width(150.0).selected_text(model_text).show_ui(ui, |ui| {
                    let Some(mk) = make.as_deref() else { return };
                    let mut models: Vec<&str> = db
                        .lenses
                        .iter()
                        .filter(|l| l.maker.trim().eq_ignore_ascii_case(mk))
                        .filter_map(|l| l.models.first().map(|m| m.trim()))
                        .collect();
                    models.sort_by_cached_key(|m| lcc_catalog::names::name_key(m));
                    models.dedup();
                    for m in models {
                        let on = picked.as_ref().is_some_and(|l| l.model.eq_ignore_ascii_case(m));
                        if ui.pick_label(on, m).clicked() {
                            let focal = picked.as_ref().and_then(|l| l.focal);
                            action = Some(json!({"maker": mk, "model": m, "focal": focal}));
                        }
                    }
                })
            })
            .inner;
        crate::widgets::register(ui.ctx(), "combo:lensModel", r.response.rect);
        ui.end_row();
        if let Some(l) = picked.as_ref().filter(|_| !photo_focal) {
            ui.label(egui::RichText::new(tr("Focal length")).size(11.5).color(t.text_dim));
            // while none is stored the drag keeps its own value: the box shows a dash until the user gives one
            let pending_id = egui::Id::new(("lens-focal-pending", l.model.as_str()));
            let pending: Option<f64> = ui.ctx().data(|d| d.get_temp(pending_id));
            let known = FocalLength::of(l.focal, pending);
            let mut f = known.value();
            let drag = egui::DragValue::new(&mut f)
                .range(1.0..=2000.0)
                .speed(1.0)
                .custom_formatter(|v, _| known.text(v))
                .custom_parser(|text| text.trim().trim_end_matches("mm").trim().parse::<f64>().ok());
            let r = ui.add(drag);
            crate::widgets::register(ui.ctx(), "drag:lensFocal", r.rect);
            if r.changed() && l.focal.is_none() {
                ui.ctx().data_mut(|d| d.insert_temp(pending_id, f));
            }
            if focal_commits(r.changed(), r.dragged(), r.drag_stopped()) {
                ui.ctx().data_mut(|d| d.remove_temp::<f64>(pending_id));
                action = Some(json!({"maker": l.make, "model": l.model, "focal": f}));
            }
            ui.end_row();
        }
    });
    if let Some(lens) = action
        && let Err(e) = app.run("lens.choose", json!({ "lens": lens }))
    {
        app.toast_error(ui.ctx(), e);
    }
}

pub(crate) fn reload_preview_only(app: &mut LccApp, ctx: &egui::Context, id: PhotoId) {
    match app.run("photo.reload", json!({"ids": [id.0]})) {
        Err(e) => app.toast_error(ctx, e),
        Ok(r) if r.field("background") == true => {}
        Ok(_) if app.session.catalog.photo(id).is_some_and(|p| p.preview_only.is_none()) => {
            app.toast(ctx, crate::i18n::tr("This raw is now developed from its raw data"))
        }
        Ok(_) => app.toast(ctx, crate::i18n::tr("This raw variant still can't be decoded")),
    }
}

pub(crate) fn reset_tip(keymap: &crate::shortcuts::Keymap, mac: bool) -> String {
    crate::widgets::command_tooltip_for(mac, "Reset all edits", crate::shortcuts::shortcut_of(keymap, "develop.reset"))
}

pub(crate) const CLIPPING_PREVIEW_REST_S: f64 = 0.3;

pub(crate) const CLIPPING_PREVIEW_SPENT: f64 = f64::INFINITY;

pub(crate) fn clipping_preview_due(since: f64, now: f64) -> bool {
    let rested = now - since;
    rested.is_finite() && rested >= CLIPPING_PREVIEW_REST_S
}

#[cfg(test)]
mod curve_histogram_tests {
    use super::*;

    #[test]
    fn curve_backdrop_tracks_luma_and_selected_channel() {
        let img = lcc_raster::Rgba8::from_fn(64, 32, |x, _| if x < 32 { [32, 100, 32, 255] } else { [224, 100, 224, 255] });
        let h = lcc_raster::Histogram::of_srgb8(&img);
        let red = curve_histogram_profile(&h, "red");
        let green = curve_histogram_profile(&h, "green");
        let luma = curve_histogram_profile(&h, "master");
        assert!(red[32] > red[150] && red[224] > red[150]);
        assert!(green[100] > green[32] && green[100] > green[224]);
        assert!(luma.iter().any(|v| *v > 0.0));
    }

    #[test]
    fn hdr_backdrop_uses_only_the_sdr_bins_and_never_overflows() {
        let h = lcc_raster::Histogram::of_hdr(&[[0.1, 0.1, 0.1], [1.0, 1.0, 1.0], [8.0, 8.0, 8.0]], 4.0);
        let values = curve_histogram_profile(&h, "parametric");
        assert!(values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        assert!(values.iter().any(|v| *v > 0.0));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_point_is_not_added_on_top_of_another() {
        use super::{POINT_GAP, with_point};
        use lcc_geom::Point;
        let pts = [Point::new(0.0, 0.0), Point::new(0.5, 0.5), Point::new(1.0, 1.0)];
        assert!(with_point(&pts, 0.5 + POINT_GAP / 2.0, 0.2).is_none());
        assert!(with_point(&pts, 0.0, 0.2).is_none());
        let (i, v) = with_point(&pts, 0.6, 0.2).expect("clear of the others");
        assert_eq!((i, v.len()), (2, 4));
        assert!(v.windows(2).all(|w| w[1].x - w[0].x >= POINT_GAP));
    }

    use super::*;

    #[test]
    fn the_camera_profiles_submenu_leaves_out_hidden_profiles() {
        let ids = |v: Vec<(String, String)>| v.into_iter().map(|(o, _)| o).collect::<Vec<_>>();
        let all = ids(camera_profile_options("Sony ILCE-9"));
        assert!(all.iter().any(|o| o == "lc"), "built-in colour is offered: {all:?}");
        let hidden = vec!["lc".to_string()];
        let shown = ids(shown_camera_profile_options(&hidden, "Sony ILCE-9", ""));
        assert!(!shown.iter().any(|o| o == "lc"), "a hidden profile is left out: {shown:?}");
        assert!(shown.iter().any(|o| o.is_empty()), "the camera default stays: {shown:?}");
        let own = ids(shown_camera_profile_options(&hidden, "Sony ILCE-9", "lc"));
        assert!(own.iter().any(|o| o == "lc"), "the photo's own stays: {own:?}");
    }

    #[test]
    fn an_hdr_edit_keeps_its_hdr_histogram_through_8_bit_renders() {
        let ctx = egui::Context::default();
        let id = PhotoId(7);
        let sdr = Histogram::of_hdr(&[], 5.0);
        let sdr = Histogram { hdr: None, ..sdr };
        let hdr = |v: f32| Histogram::of_hdr(&[[v, v, v]], 5.0);
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(sdr.clone())), Some(sdr.clone()));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(hdr(2.0))), Some(hdr(2.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(sdr.clone())), Some(hdr(2.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, None), Some(hdr(2.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(hdr(4.0))), Some(hdr(4.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(sdr.clone())), Some(hdr(4.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, false, Some(sdr.clone())), Some(sdr.clone()));
        assert_eq!(steady_hdr_histogram(&ctx, PhotoId(8), true, Some(sdr.clone())), Some(sdr));
    }

    #[test]
    fn an_sdr_edit_never_shows_an_hdr_histogram() {
        let ctx = egui::Context::default();
        let id = PhotoId(7);
        let stale = Histogram::of_hdr(&[[3.0, 3.0, 3.0]], 5.0);
        assert!(steady_hdr_histogram(&ctx, id, false, Some(stale)).is_some_and(|h| h.hdr.is_none()));
    }

    #[test]
    fn reset_tooltip_names_the_shortcut_of_this_platform() {
        let keymap = crate::shortcuts::Keymap::new();
        assert_eq!(reset_tip(&keymap, false), "Reset all edits (Ctrl+Shift+R)");
        assert_eq!(reset_tip(&keymap, true), "Reset all edits (⌘⇧R)");
        let rebound: crate::shortcuts::Keymap = [("develop.reset".to_string(), "Cmd+Alt+R".to_string())].into();
        assert_eq!(reset_tip(&rebound, false), "Reset all edits (Ctrl+Alt+R)");
        let unbound: crate::shortcuts::Keymap = [("develop.reset".to_string(), String::new())].into();
        assert_eq!(reset_tip(&unbound, false), "Reset all edits");
    }
}
