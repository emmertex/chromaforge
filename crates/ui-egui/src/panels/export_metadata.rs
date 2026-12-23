//! The Export dialog's custom metadata selection (shared by the Export dialog and screen, the Export module and the
//! Publish Service dialog): the "Custom…" choice beside the five others, the window that ticks the groups
//! ([`lcc_engine::export::MetadataGroup`]) and the panel's summary. Own design.
//!
//! - The window always opens from "Custom…". It starts from the active custom selection, else the one OK last
//!   remembered ([`REMEMBER`], read only here), else the groups the current choice and switches write. OK makes the
//!   selection the dialog's choice and remembers it; Cancel and Esc change nothing.
//! - Under Custom the two switches are hidden and sent as off ([`without_switches`]): a stored custom choice with a
//!   switch on (a hand-edited preset, the command line) is shown as the selection without those groups, so nothing
//!   hidden is in effect. All or No camera in the same dialog brings the switches back as they were.
//! - Original files are copied unchanged: "Custom…" is off for them, and a custom choice kept while Original is
//!   picked says why the export is refused (the engine refuses it, [`lcc_engine::export::ORIGINAL_CUSTOM`]).

use egui::{Align, Id, Layout, RichText};
use lcc_engine::export::{ExportFormat as F, ExportOptions, MetadataFields, MetadataGroup as G, MetadataPolicy as M};
use serde_json::json;

use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::theme::Tokens;

/// The `dialog.remember` id of the last selection OK took (`{"metadataFields": [...]}`): read only by this dialog.
pub(crate) const REMEMBER: &str = "exportMetadataFields";

/// Where the export settings are shown: each keeps its own window and switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Place {
    /// The Export dialog, or the Export screen.
    Dialog,
    /// The Export module's column.
    Module,
    /// The Publish Service dialog.
    Publish,
}

/// The window's rows: a heading, then its groups with their labels.
const ROWS: [(&str, &[(G, &str)]); 8] = [
    ("Rights", &[(G::Copyright, "Copyright (notice, status, usage terms, URL)")]),
    ("Creator", &[(G::Creator, "Creator name"), (G::CreatorContact, "Contact details & job title")]),
    ("Location", &[(G::Gps, "GPS position"), (G::PlaceNames, "Place names (sublocation, city, state, country)")]),
    (
        "Description",
        &[(G::TitleCaption, "Title & caption (with headline, alt text and caption writer)"), (G::Categories, "Categories & subject codes")],
    ),
    ("Keywords", &[(G::Keywords, "Keywords"), (G::PersonKeywords, "Person keywords")]),
    ("Capture", &[(G::CaptureTime, "Capture date & time"), (G::Camera, "Camera & lens"), (G::Exposure, "Exposure settings")]),
    ("Library", &[(G::Rating, "Rating (DNG: also color label and pick flag)"), (G::Software, "Software name ({app})")]),
    ("Edits", &[(G::DevelopSettings, "Develop settings (DNG only)")]),
];

/// Each group's short name, for the panel's summary.
const SHORT: [(G, &str); 15] = [
    (G::Copyright, "Copyright"),
    (G::Creator, "Creator name"),
    (G::CreatorContact, "Contact & job title"),
    (G::Gps, "GPS position"),
    (G::PlaceNames, "Place names"),
    (G::TitleCaption, "Title & caption"),
    (G::Categories, "Categories"),
    (G::Keywords, "Keywords"),
    (G::PersonKeywords, "Person keywords"),
    (G::CaptureTime, "Capture date"),
    (G::Camera, "Camera & lens"),
    (G::Exposure, "Exposure"),
    (G::Rating, "Rating"),
    (G::Software, "Software name"),
    (G::DevelopSettings, "Develop settings"),
];

const TITLE: &str = "Custom Metadata";
/// The disabled "Custom…" button's tooltip, with Original files chosen.
pub(crate) const ORIGINAL_TIP: &str = "Not available for Original files: they are copied unchanged, with all their metadata.";
/// The panel's note when a custom choice is kept while Original files are chosen.
pub(crate) const ORIGINAL_NOTE: &str = "Original files are copied unchanged, with all their metadata, so a custom selection can't apply. Choose another format to export your selection.";
const KEYWORD_PLACES: &str = "Keywords can contain place names.";
const EXR_CREATOR: &str = "OpenEXR holds the creator only for a photo with no copyright notice.";
const DNG_CAMERA: &str = "A DNG of the raw data always names the camera model: the DNG specification requires it.";
const DNG_NO_EDITS: &str = "Without Develop settings, other apps open the DNG without your edits.";
const DNG_EDITS: &str = "Develop settings (DNG only): your edits, so the DNG opens edited elsewhere. They can include mask names, a generative-fill prompt, profile and lens names, and for a flat-field correction the reference shot's camera, serial number and file name.";
const RENDERED_DNG_EDITS: &str = "A DNG of the rendered photo has the edits baked in: it carries no develop settings.";
const PRIVATE: &str = "Photos in a private location never carry their GPS position or place names.";
const ALWAYS_KEPT: &str = "Always kept: color profile, size and resolution, HDR gain map data, and what DNG requires.";

/// One place's state while its settings are shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct State {
    /// The pass it was last drawn in: a state not drawn in the pass before belongs to a dialog closed since.
    seen: u64,
    /// The switches as they were when Custom took over: All or No camera brings them back.
    held: Option<(bool, bool)>,
    /// The window, while it is open: the selection being ticked.
    window: Option<MetadataFields>,
    /// The window opened this pass (its first box takes the keyboard focus).
    opened: bool,
}

fn state_id(place: Place) -> Id {
    Id::new(("export-custom-metadata", place))
}

fn window_id(place: Place) -> Id {
    Id::new(("export-custom-metadata-window", place))
}

/// The pass the window was last drawn in.
fn up_id() -> Id {
    Id::new("export-custom-metadata-up")
}

/// `place`'s state this pass (a fresh one when its settings were not shown in the pass before).
pub(crate) fn state(ctx: &egui::Context, place: Place) -> State {
    let pass = ctx.cumulative_pass_nr();
    let st = ctx.data(|d| d.get_temp::<State>(state_id(place))).unwrap_or_default();
    if st.seen.saturating_add(1) < pass { State::default() } else { st }
}

pub(crate) fn keep(ctx: &egui::Context, place: Place, mut st: State) {
    st.seen = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(state_id(place), st));
}

/// The window was drawn this pass or the one before (Esc is its own; the keys don't reach the app behind it).
pub(crate) fn window_up(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<u64>(up_id())).is_some_and(|at| at.saturating_add(1) >= ctx.cumulative_pass_nr())
}

/// A custom choice with a switch on (stored by hand or from the command line) as the selection without the groups
/// the switch takes out, the switches off: what the dialog shows, sends and stores. Returns the switches it turned
/// off.
pub(crate) fn without_switches(o: &mut ExportOptions) -> Option<(bool, bool)> {
    if o.metadata != M::Custom || !(o.remove_location || o.remove_person_info) {
        return None;
    }
    let was = (o.remove_location, o.remove_person_info);
    if o.remove_location {
        o.metadata_fields.groups.remove(&G::Gps);
        o.metadata_fields.groups.remove(&G::PlaceNames);
    }
    if o.remove_person_info {
        o.metadata_fields.groups.remove(&G::PersonKeywords);
    }
    o.remove_location = false;
    o.remove_person_info = false;
    Some(was)
}

/// Before the panel is drawn: a stored custom choice's switches become its selection (and come back with All or No
/// camera).
pub(crate) fn settle(o: &mut ExportOptions, st: &mut State) {
    if let Some(was) = without_switches(o) {
        st.held.get_or_insert(was);
    }
}

/// One of the five choices clicked: All and No camera bring back the switches Custom hid (also after another choice
/// in between).
pub(crate) fn choose(o: &mut ExportOptions, m: M, st: &mut State) {
    if matches!(m, M::All | M::AllExceptCamera)
        && let Some((location, person)) = st.held.take()
    {
        o.remove_location = location;
        o.remove_person_info = person;
    }
    o.metadata = m;
}

/// The panel's summary of a custom selection, and the whole list for its tooltip ("" when the summary says it all).
pub(crate) fn summary(f: &MetadataFields) -> (String, String) {
    let names: Vec<&str> = SHORT.iter().filter(|(g, _)| f.has(*g)).map(|(_, l)| tr(l)).collect();
    if names.is_empty() {
        return (tr("Custom: no metadata").to_string(), String::new());
    }
    let all = tr_format!("Custom: {}", names.join(", "));
    if names.len() <= 3 {
        return (all, String::new());
    }
    let first = names.iter().take(2).copied().collect::<Vec<_>>().join(", ");
    (tr_format!("Custom: {} and {n} more", first, n = names.len() - 2), all)
}

/// The last selection OK took, when one was remembered.
fn remembered(app: &LccApp) -> Option<MetadataFields> {
    let v = app.session.dialogs.other.get(REMEMBER)?.get("metadataFields")?;
    v.is_array().then(|| MetadataFields::from_json(Some(v)))
}

/// What the window starts from: the active custom selection, else the remembered one, else the groups the current
/// choice and switches write.
pub(crate) fn initial(app: &LccApp, o: &ExportOptions) -> MetadataFields {
    if o.metadata == M::Custom {
        return o.metadata_fields.clone();
    }
    remembered(app).unwrap_or_else(|| MetadataFields {
        groups: G::of_choice(o.metadata, o.format, o.remove_location, o.remove_person_info),
        unknown: Vec::new(),
    })
}

/// "Custom…" clicked: the window opens (also when Custom is already the choice).
pub(crate) fn open(app: &LccApp, o: &ExportOptions, st: &mut State) {
    st.window = Some(initial(app, o));
    st.opened = true;
}

/// OK: the selection becomes the choice, the switches off (kept for All and No camera), and it is remembered.
fn apply(app: &mut LccApp, ctx: &egui::Context, o: &mut ExportOptions, st: &mut State, f: MetadataFields) {
    if o.metadata != M::Custom && st.held.is_none() {
        st.held = Some((o.remove_location, o.remove_person_info));
    }
    let remember = json!({"dialog": REMEMBER, "choices": {"metadataFields": f.to_json()}});
    o.metadata = M::Custom;
    o.metadata_fields = f;
    o.remove_location = false;
    o.remove_person_info = false;
    if let Err(e) = app.run("dialog.remember", remember) {
        app.toast_error(ctx, e);
    }
}

/// The format's name in the window's notes.
fn format_name(format: F) -> &'static str {
    match format {
        F::Avif => "AVIF",
        F::Exr => "OpenEXR",
        _ => "",
    }
}

/// The note naming the ticked groups (of `f`) a file of `format` can't hold, if any.
fn cant_hold(format: F, f: &MetadataFields) -> Option<String> {
    let not_held: Vec<&str> = SHORT.iter().filter(|(g, _)| *g != G::DevelopSettings && f.has(*g) && !g.held_by(format)).map(|(_, l)| tr(l)).collect();
    (!not_held.is_empty() && !format_name(format).is_empty()).then(|| tr_format!("{} can't hold: {}.", format_name(format), not_held.join(", ")))
}

/// The note on groups from a newer version, if `f` has any.
fn unknown_note(f: &MetadataFields) -> Option<String> {
    let n = f.unknown.len();
    (n > 0).then(|| tr_format!("{n} item{} from a newer version: kept, but not exported.", if n == 1 { "" } else { "s" }, n = n))
}

/// The window's notes for a file of `format` with `f` ticked, in order.
pub(crate) fn notes(format: F, f: &MetadataFields) -> Vec<String> {
    let mut out: Vec<String> = cant_hold(format, f).into_iter().collect();
    // OpenEXR's one `owner` attribute: the creator is in it only when no copyright notice is
    if format == F::Exr && f.has(G::Creator) && f.has(G::Copyright) {
        out.push(tr(EXR_CREATOR).to_string());
    }
    if f.has(G::Keywords) && !f.has(G::PlaceNames) {
        out.push(tr(KEYWORD_PLACES).to_string());
    }
    if format == F::Dng {
        if !f.has(G::Camera) {
            out.push(tr(DNG_CAMERA).to_string());
        }
        out.push(tr(if f.has(G::DevelopSettings) { DNG_EDITS } else { DNG_NO_EDITS }).to_string());
    }
    if format == F::RenderedDng && f.has(G::DevelopSettings) {
        out.push(tr(RENDERED_DNG_EDITS).to_string());
    }
    if f.has(G::Gps) || f.has(G::PlaceNames) {
        out.push(tr(PRIVATE).to_string());
    }
    out.push(tr(ALWAYS_KEPT).to_string());
    out.extend(unknown_note(f));
    out
}

/// Every note `format` can show (whatever is ticked), each at its longest: the room the notes keep, so ticking a box
/// never resizes the window.
fn widest_notes(format: F, f: &MetadataFields) -> Vec<String> {
    let every = MetadataFields { groups: G::ALL.iter().map(|(g, _)| *g).collect(), unknown: Vec::new() };
    let mut out: Vec<String> = cant_hold(format, &every).into_iter().collect();
    if format == F::Exr {
        out.push(tr(EXR_CREATOR).to_string());
    }
    out.push(tr(KEYWORD_PLACES).to_string());
    if format == F::Dng {
        out.push(tr(DNG_CAMERA).to_string());
        out.push([tr(DNG_EDITS), tr(DNG_NO_EDITS)].into_iter().max_by_key(|t| t.len()).unwrap_or_default().to_string());
    }
    if format == F::RenderedDng {
        out.push(tr(RENDERED_DNG_EDITS).to_string());
    }
    out.push(tr(PRIVATE).to_string());
    out.push(tr(ALWAYS_KEPT).to_string());
    out.extend(unknown_note(f));
    out
}

/// The window, while it is open: OK takes the selection, Cancel and Esc close it and change nothing.
pub(crate) fn window(app: &mut LccApp, ctx: &egui::Context, o: &mut ExportOptions, st: &mut State, place: Place) {
    let Some(mut sel) = st.window.clone() else { return };
    let t = Tokens::get(ctx);
    let id = window_id(place);
    let (mut ok, mut cancel) = (false, false);
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        crate::widgets::take_escape(ctx);
        cancel = true;
    }
    let screen = ctx.content_rect();
    let width = (screen.width() - 2.0 * crate::dialog_frame::SCREEN_MARGIN).clamp(240.0, 620.0);
    let opened = std::mem::take(&mut st.opened);
    let format = o.format;
    let shown = egui::Window::new(tr(TITLE))
        .id(id)
        .title_bar(false)
        .frame(crate::dialog_frame::card_frame(ctx))
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .min_width(width - 36.0)
        .max_width(width - 36.0)
        .show(ctx, |ui| {
            ui.set_width(width - 36.0);
            crate::dialog_frame::card_header(ui, tr(TITLE), None);
            let mut layout = crate::dialog_frame::ModalLayout::begin(ui, id);
            layout.body(ui, |ui| {
                let mut first = true;
                // (the app's form rows: headings right-aligned beside their boxes, above them in a narrow window)
                crate::dialog_frame::form(ui, 96.0, |ui| {
                    for (heading, groups) in ROWS {
                        crate::dialog_frame::form_row(ui, heading, |ui| {
                            for (g, label) in groups.iter() {
                                let mut on = sel.has(*g);
                                let r = ui.checkbox(&mut on, tr(label));
                                crate::widgets::register(ui.ctx(), format!("check:exportCustom-{}", g.key()), r.rect);
                                if opened && first {
                                    r.request_focus();
                                }
                                first = false;
                                if r.changed() {
                                    if on {
                                        sel.groups.insert(*g);
                                    } else {
                                        sel.groups.remove(g);
                                    }
                                }
                            }
                        });
                    }
                });
                ui.separator();
                // the notes keep the room of the most they can say for this format, so the window doesn't jump
                let wrap = ui.available_width();
                let font = egui::FontId::proportional(12.0);
                let gap = ui.spacing().item_spacing.y;
                let room: f32 =
                    widest_notes(format, &sel).into_iter().map(|n| ui.painter().layout(n, font.clone(), t.text_dim, wrap).size().y + gap).sum();
                let top = ui.cursor().top();
                ui.vertical(|ui| {
                    for (i, n) in notes(format, &sel).into_iter().enumerate() {
                        let r = ui.add(egui::Label::new(RichText::new(n).font(font.clone()).color(t.text_dim)).wrap());
                        crate::widgets::register(ui.ctx(), format!("label:exportCustomNote-{i}"), r.rect);
                    }
                });
                let used = ui.cursor().top() - top;
                if room > used {
                    ui.add_space(room - used);
                }
            });
            layout.footer(ui, |ui| {
                ui.separator();
                ui.horizontal(|ui| {
                    use crate::button::Button;
                    if Button::new("All").small().widget("button:exportCustomAll").show(ui).clicked() {
                        sel.groups = G::ALL.iter().map(|(g, _)| *g).filter(|g| *g != G::DevelopSettings || format == F::Dng).collect();
                    }
                    if Button::new("None").small().widget("button:exportCustomNone").show(ui).clicked() {
                        sel.groups.clear();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if Button::new("OK").primary().widget("button:exportCustomOk").show(ui).clicked() {
                            ok = true;
                        }
                        if Button::new("Cancel").widget("button:exportCustomCancel").show(ui).clicked() {
                            cancel = true;
                        }
                    });
                });
            });
        });
    crate::dialog_frame::ModalLayout::finish(ctx, id, shown.as_ref().map(|w| w.response.rect));
    if let Some(w) = &shown {
        // a modal over the dialog: nothing behind it takes the pointer or the keyboard
        ctx.memory_mut(|m| m.set_modal_layer(w.response.layer_id));
        ctx.move_to_top(w.response.layer_id);
        crate::widgets::register(ctx, "dialog:exportCustomMetadata", w.response.rect);
    }
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(up_id(), pass));
    if ok {
        apply(app, ctx, o, st, sel);
        st.window = None;
    } else if cancel {
        st.window = None;
    } else {
        st.window = Some(sel);
    }
}

/// The selection the window at `place` is ticking (tests).
#[cfg(test)]
pub(crate) fn window_selection(ctx: &egui::Context, place: Place) -> Option<MetadataFields> {
    ctx.data(|d| d.get_temp::<State>(state_id(place))).and_then(|s| s.window)
}
