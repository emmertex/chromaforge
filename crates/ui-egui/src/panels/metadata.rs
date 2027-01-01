use crate::popup_typeahead::PopupItems;
use std::sync::Arc;

use egui::{Sense, vec2};
use lcc_catalog::{Photo, PhotoId};
use serde_json::json;

use crate::LccApp;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{divider, register, text_button};

pub const PRESETS: [(&str, &str); 7] = [
    ("default", "Default"),
    ("exif", "EXIF"),
    ("iptc", "IPTC"),
    ("iptcExtension", "IPTC Extension"),
    ("location", "Location"),
    ("largeCaption", lcc_brand::msgid("Large Caption")),
    ("minimal", "Minimal"),
];

pub fn preset_ids() -> Vec<&'static str> {
    PRESETS.iter().map(|(k, _)| *k).collect()
}

/// The panel in the new look (Library's right column); see `metadata_dense.rs`.
#[path = "metadata_dense.rs"]
mod dense;

/// The Metadata panel of Library's right column in the new look.
pub(crate) fn show_dense(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    dense::show(app, ui, id);
}

/// What `<mixed>` reads as.
pub const MIXED: &str = lcc_brand::msgid("< mixed >");

/// [`MIXED`] as it is painted.
pub(crate) fn mixed_text() -> &'static str {
    crate::i18n::tr(MIXED)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Text(&'static str, &'static str, usize),
    Info(&'static str, &'static str),
    /// Like [`Row::Info`], left out when no selected photo has the value.
    Recorded(&'static str, &'static str),
    Section(&'static str),
    CopyrightStatus,
    FileName,
    Folder,
    Captured,
    Gps,
    Rating,
    Label,
    Focus,
    Extras,
}

pub fn rows(preset: &str) -> Vec<Row> {
    use Row::*;
    let place = [
        Text("location", "Sublocation", 1),
        Text("city", "City", 1),
        Text("state", "State / Province", 1),
        Text("country", "Country", 1),
        Text("countryCode", "Country Code", 1),
    ];
    let exif = [
        Info("dimensions", "Dimensions"),
        Info("cropped", "Cropped"),
        Captured,
        Info("exposure", "Exposure"),
        Info("focal", "Focal Length"),
        Info("iso", "ISO Speed Rating"),
        Info("camera", "Camera"),
        Info("lens", "Lens"),
        Recorded("imageNumber", "Image Number"),
        Recorded("mechanicalShutterCount", "Mechanical Shutter Count"),
        Focus,
        Recorded("pictureControl", "Picture Control"),
        Recorded("activeDLighting", "Active D-Lighting"),
        Recorded("shootingMode", "Shooting Mode"),
        Recorded("burstGroup", "Burst Group"),
        Recorded("focusDistance", "Focus Distance"),
        Recorded("afFineTune", "AF Fine-Tune"),
        Recorded("rollAngle", "Roll Angle"),
        Recorded("pitchAngle", "Pitch Angle"),
        Recorded("timeZone", "Time Zone"),
        Recorded("daylightSaving", "Daylight Saving"),
    ];
    let mut v = match preset {
        "exif" => {
            let mut v = vec![FileName, Folder, Info("format", "File Type"), Info("fileSize", "File Size")];
            v.extend(exif);
            v.push(Gps);
            v
        }
        "iptc" => vec![
            Section("Contact"),
            Text("creator", "Creator", 1),
            Text("creatorJobTitle", "Job Title", 1),
            Text("creatorAddress", "Address", 2),
            Text("creatorCity", "City", 1),
            Text("creatorState", "State / Province", 1),
            Text("creatorPostalCode", "Postal Code", 1),
            Text("creatorCountry", "Country", 1),
            Text("creatorPhone", "Phone", 1),
            Text("creatorEmail", "Email", 1),
            Text("creatorWebsite", "Website", 1),
            Section("Content"),
            Text("title", "Title", 1),
            Text("headline", "Headline", 1),
            Text("caption", "Caption", 3),
            Text("descriptionWriter", "Description Writer", 1),
            Text("category", "Category", 1),
            Text("supplementalCategories", "Other Categories", 1),
            Text("subjectCode", "IPTC Subject Code", 1),
            Text("keywords", "Keywords", 2),
            Section("Image"),
            Captured,
            Text("location", "Sublocation", 1),
            Text("city", "City", 1),
            Text("state", "State / Province", 1),
            Text("country", "Country", 1),
            Text("countryCode", "Country Code", 1),
            Section("Copyright"),
            Text("copyright", "Copyright", 1),
            CopyrightStatus,
            Text("usageTerms", "Rights Usage Terms", 2),
            Text("copyrightUrl", "Copyright Info URL", 1),
        ],
        "iptcExtension" => vec![
            Section("Description"),
            Text("altText", "Alt Text (Accessibility)", 2),
            Text("extendedDescription", "Extended Description (Accessibility)", 3),
            Section("Licensing"),
            Text("usageTerms", "Rights Usage Terms", 2),
            Text("copyrightUrl", "Web Statement of Rights", 1),
        ],
        "location" => {
            let mut v = vec![
                FileName,
                Text("title", "Title", 1),
                Text("headline", "Headline", 1),
                Text("caption", "Caption", 2),
                Text("keywords", "Keywords", 2),
                Captured,
            ];
            v.extend(place);
            v.push(Gps);
            v
        }
        "largeCaption" => vec![Text("caption", "Caption", 12), Text("copyright", "Copyright", 1)],
        "minimal" => vec![FileName, Rating, Label, Text("caption", "Caption", 2), Text("copyright", "Copyright", 1)],
        _ => {
            let mut v = vec![
                FileName,
                Folder,
                Captured,
                Rating,
                Label,
                Text("title", "Title", 1),
                Text("headline", "Headline", 1),
                Text("caption", "Caption", 2),
                Text("keywords", "Keywords", 2),
                Text("altText", "Alt Text", 2),
                Text("extendedDescription", "Extended Description", 3),
                Text("copyright", "Copyright", 1),
                CopyrightStatus,
                Text("usageTerms", "Rights Usage Terms", 2),
                Text("copyrightUrl", "Copyright Info URL", 1),
                Text("creator", "Creator", 1),
            ];
            v.extend(place);
            v.push(Gps);
            v.extend(exif.into_iter().filter(|r| *r != Captured));
            v.push(Extras);
            v
        }
    };
    v.dedup();
    v
}

/// One per-frame value of a Nikon body, in the camera's own words; `key` is its row's.
fn camera_note(n: &lcc_meta::CameraNotes, key: &str) -> Option<String> {
    match key {
        "pictureControl" => n.picture_control.clone(),
        "activeDLighting" => n.active_d_lighting_text(),
        "shootingMode" => n.shooting_mode_text(),
        "burstGroup" => n.burst_group.map(|g| g.to_string()),
        "focusDistance" => n.focus_distance_text(),
        "afFineTune" => n.af_fine_tune_text(),
        "rollAngle" => n.roll_text(),
        "pitchAngle" => n.pitch_text(),
        "timeZone" => n.time_zone_text(),
        "daylightSaving" => n.daylight_saving.map(|yes| crate::i18n::tr(if yes { "Yes" } else { "No" }).to_string()),
        _ => None,
    }
}

pub fn value(p: &Photo, key: &str) -> String {
    let m = &p.meta;
    match key {
        "title" => m.title.clone(),
        "headline" => m.headline.clone(),
        "caption" => m.caption.clone(),
        "descriptionWriter" => m.description_writer.clone(),
        "category" => m.category.clone(),
        "supplementalCategories" => m.supplemental_categories.join(", "),
        "subjectCode" => m.subject_code.join(", "),
        "altText" => m.alt_text.clone(),
        "extendedDescription" => m.extended_description.clone(),
        "copyright" => m.copyright.clone(),
        "copyrightStatus" => m.copyright_status.id().to_string(),
        "usageTerms" => m.usage_terms.clone(),
        "copyrightUrl" => m.copyright_url.clone(),
        "creator" => m.creator.clone(),
        "location" => m.location.clone(),
        "city" => m.city.clone(),
        "state" => m.state.clone(),
        "country" => m.country.clone(),
        "countryCode" => m.country_code.clone(),
        "gps" => m.gps.map(|(la, lo)| format!("{la:.6}, {lo:.6}")).unwrap_or_default(),
        "fileName" => p.file_name.clone(),
        "folder" => match &p.source {
            lcc_catalog::Source::File { path } => std::path::Path::new(path).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
            lcc_catalog::Source::Demo { .. } => crate::i18n::tr("Generated demo photo").into(),
        },
        "captured" => p.captured.clone().unwrap_or_default(),
        "rating" => p.rating.to_string(),
        "label" => p.label.map(|l| format!("{l:?}").to_lowercase()).unwrap_or_default(),
        "dimensions" => format!("{} × {}", p.width, p.height),
        "cropped" => {
            if !crate::video_ui::is_video(p) {
                return pixels(lcc_engine::export::output_size(p, &Default::default()));
            }
            let c = p.develop.crop.geometry.rect;
            let (w, h) = ((p.width as f64 * c.width()).round() as u64, (p.height as f64 * c.height()).round() as u64);
            if p.develop.orientation.swaps_axes() { format!("{h} × {w}") } else { format!("{w} × {h}") }
        }
        "exposure" => {
            let shutter = (!m.shutter.is_empty()).then(|| if m.shutter.ends_with('″') { m.shutter.clone() } else { format!("{} sec", m.shutter) });
            let f = m.aperture.map(|a| format!("f / {a:.1}").replace(".0", ""));
            [shutter, f].into_iter().flatten().collect::<Vec<_>>().join(" at ")
        }
        "focal" => m.focal_mm.map(|f| format!("{f:.1} mm").replace(".0 mm", " mm")).unwrap_or_default(),
        "iso" => m.iso.map(|i| format!("ISO {i}")).unwrap_or_default(),
        "camera" => m.camera.clone(),
        "lens" => m.lens.clone(),
        "imageNumber" => m.image_number.map(|n| n.to_string()).unwrap_or_default(),
        "mechanicalShutterCount" => m.mechanical_shutter_count.map(|n| n.to_string()).unwrap_or_default(),
        "pictureControl" | "activeDLighting" | "shootingMode" | "burstGroup" | "focusDistance" | "afFineTune" | "rollAngle" | "pitchAngle"
        | "timeZone" | "daylightSaving" => m.camera_notes.as_deref().and_then(|n| camera_note(n, key)).unwrap_or_default(),
        "format" => p.format.to_uppercase(),
        "fileSize" => human_size(p.file_size),
        "videoDuration" | "frameRate" | "codec" | "resolution" | "audio" | "trim" => video_value(p, key),
        "keywords" => m.keywords.iter().map(|k| k.rsplit('|').next().unwrap_or(k)).collect::<Vec<_>>().join(", "),
        k => m.contact.get(k).cloned().unwrap_or_default(),
    }
}

pub const VIDEO_ROWS: [(&str, &str); 6] = [
    ("videoDuration", "Duration"),
    ("frameRate", "Frame Rate"),
    ("codec", "Codec"),
    ("resolution", "Resolution"),
    ("audio", "Audio"),
    ("trim", "Trim"),
];

fn video_value(p: &Photo, key: &str) -> String {
    if !crate::video_ui::is_video(p) {
        return String::new();
    }
    let v = p.video.as_ref();
    match key {
        "videoDuration" => v.map(|v| v.duration).or(p.duration).map(crate::video_ui::format_time).unwrap_or_default(),
        "frameRate" => v
            .filter(|v| v.fps_den > 0 && v.fps_num > 0)
            .map(|v| format!("{} fps", ((v.fps_num as f64 / v.fps_den as f64) * 100.0).round() / 100.0))
            .unwrap_or_default(),
        "codec" => v.map(|v| v.codec.to_uppercase()).unwrap_or_default(),
        "resolution" => {
            v.map(|v| (v.width, v.height)).filter(|d| d.0 > 0).or(Some((p.width, p.height))).map(|(w, h)| format!("{w} × {h}")).unwrap_or_default()
        }
        "audio" => v.map(|v| crate::i18n::tr(if v.has_audio { "Yes" } else { "No" }).to_string()).unwrap_or_default(),
        "trim" => v
            .filter(|v| v.trim_in > 0.0 || v.trim_out.is_some())
            .map(|v| format!("{} – {}", crate::video_ui::format_time(v.trim_in), crate::video_ui::format_time(v.trim_out.unwrap_or(v.duration))))
            .unwrap_or_else(|| if v.is_some() { crate::i18n::tr("None").to_string() } else { String::new() }),
        _ => String::new(),
    }
}

fn pixels((w, h): (usize, usize)) -> String {
    format!("{w} × {h}")
}

/// The longest the Cropped row works in one frame.
const CROPPED_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

/// [`common`] for the Cropped row, worked out over several frames for a large selection: `None` until it is known.
pub(crate) fn common_cropped(sizes: &mut crate::crop_size::FullSizes, photos: &[Arc<Photo>]) -> Option<Option<String>> {
    let start = web_time::Instant::now();
    sizes.common(photos, || start.elapsed() < CROPPED_BUDGET, |p| value(p, "cropped"))
}

/// The Cropped row: "…" until its value is known. Scrolled out of view it does no work.
fn cropped_row(app: &mut LccApp, ui: &mut egui::Ui, label: &str, photos: &[Arc<Photo>]) {
    let row = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 18.0));
    let shown = ui.is_rect_visible(row);
    let known = if shown { common_cropped(&mut app.full_sizes, photos) } else { None };
    if shown && known.is_none() {
        ui.ctx().request_repaint();
    }
    info_row(ui, label, known.unwrap_or(Some("…".into())).as_deref());
}

pub fn common(photos: &[Arc<Photo>], key: &str) -> Option<String> {
    let mut it = photos.iter().map(|p| value(p, key));
    let first = it.next().unwrap_or_default();
    it.all(|v| v == first).then_some(first)
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

fn padded(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 16, top: 6, bottom: 6 }).show(ui, add);
}

fn shown_ids(selected: Vec<PhotoId>, id: PhotoId, target_only: bool) -> Vec<PhotoId> {
    if target_only { vec![id] } else { selected }
}

/// The Info panel: a heading of its own, then the metadata.
pub fn show(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    super::right::header(ui, "Metadata");
    show_body(app, ui, id);
}

/// The metadata without a heading (Library's Metadata panel has its name in the panel's header).
pub fn show_body(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let targets = shown_ids(app.session.selected(), id, app.ui.settings.metadata_target_only);
    let photos: Vec<Arc<Photo>> = {
        let mut v: Vec<Arc<Photo>> = targets.iter().filter_map(|i| app.session.catalog.photo(*i).cloned()).collect();
        if v.is_empty()
            && let Some(p) = app.session.catalog.photo(id)
        {
            v.push(p.clone());
        }
        v
    };
    let Some(active) = photos.iter().find(|p| p.id == id).or(photos.first()).cloned() else { return };
    let ids: Vec<u64> = photos.iter().map(|p| p.id.0).collect();
    padded(ui, |ui| {
        toolbar(app, ui, &ids);
        if photos.len() > 1 {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(format!(
                    "{} {} · {} {}",
                    photos.len(),
                    crate::i18n::tr("selected photos"),
                    crate::i18n::tr("differing values show"),
                    mixed_text()
                ))
                .size(11.5)
                .color(t.text_dim),
            );
        }
    });
    if let Some(why) = &active.preview_only {
        padded(ui, |ui| {
            if crate::widgets::preview_only_notice(ui, "info", why) {
                crate::panels::edit::reload_preview_only(app, ui.ctx(), active.id);
            }
        });
    }
    divider(ui);
    let preset = app.ui.lib.metadata_preset.clone();
    padded(ui, |ui| {
        for row in rows(&preset) {
            match row {
                Row::Text(key, label, lines) => text_field(app, ui, &photos, &ids, label, key, lines),
                Row::Info("cropped", label) => cropped_row(app, ui, label, &photos),
                Row::Info(key, label) => info_row(ui, label, common(&photos, key).as_deref()),
                // a value most cameras don't record: no row unless a selected photo has it
                Row::Recorded(key, label) => {
                    let value = common(&photos, key);
                    if value.as_deref() != Some("") {
                        info_row(ui, label, value.as_deref());
                    }
                }
                Row::Section(title) => {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(crate::i18n::tr(title)).font(t.semibold(12.5)).color(t.text));
                    ui.add_space(4.0);
                }
                Row::CopyrightStatus => copyright_status(app, ui, &photos),
                Row::FileName => file_name(app, ui, &photos),
                Row::Folder => folder(app, ui, &photos),
                Row::Captured => captured(app, ui, &photos),
                Row::Gps => gps(app, ui, &photos, &ids),
                Row::Rating => rating(app, ui, &photos),
                Row::Label => label(app, ui, &photos),
                Row::Focus => focus(ui, &active),
                Row::Extras => extras(app, ui, &active),
            }
        }
        if crate::video_ui::is_video(&active) {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(crate::i18n::tr("Video")).font(t.semibold(12.5)).color(t.text));
            ui.add_space(4.0);
            for (key, label) in VIDEO_ROWS {
                info_row(ui, label, common(&photos, key).as_deref());
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        super::plugins::metadata_section(app, ui, active.id.0, &photos, &ids);
    });
}

fn toolbar(app: &mut LccApp, ui: &mut egui::Ui, ids: &[u64]) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("View")).size(11.5).color(t.text_dim));
        let current = PRESETS.iter().find(|(k, _)| *k == app.ui.lib.metadata_preset).map_or("Default", |(_, l)| *l);
        let r = egui::ComboBox::from_id_salt("metadata-panel-preset").selected_text(crate::i18n::tr(current)).show_ui(ui, |ui| {
            for (k, l) in PRESETS {
                if ui.pick_label(k == app.ui.lib.metadata_preset, crate::i18n::tr(l)).clicked() {
                    let _ = app.run("metadata.panelPreset", json!({"preset": k}));
                }
            }
        });
        register(ui.ctx(), "metadata:panelPreset", r.response.rect);
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Preset")).size(11.5).color(t.text_dim));
        let r = egui::ComboBox::from_id_salt("metadata-preset").selected_text(crate::i18n::tr("Apply…")).show_ui(ui, |ui| {
            preset_menu(app, ui, ids);
        });
        register(ui.ctx(), "metadata:preset", r.response.rect);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let can_paste = app.session.meta_clipboard.is_some();
            if text_button(ui, "metadataPaste", crate::i18n::tr("Paste"), false)
                .on_hover_text(crate::i18n::tr("Paste the copied metadata onto the selected photos"))
                .clicked()
                && can_paste
            {
                let _ = app.run("photo.pasteMetadata", json!({"ids": ids}));
            }
            if text_button(ui, "metadataCopy", crate::i18n::tr("Copy"), false)
                .on_hover_text(crate::i18n::tr("Copy the active photo's metadata"))
                .clicked()
            {
                let _ = app.run("photo.copyMetadata", json!({}));
            }
        });
    });
}

/// The metadata preset drop-down's list: apply, save as new, rename, delete, import, export.
fn preset_menu(app: &mut LccApp, ui: &mut egui::Ui, ids: &[u64]) {
    let names: Vec<String> = app.session.metadata_presets.iter().map(|m| m.name.clone()).collect();
    for n in &names {
        if ui.button(n).clicked()
            && let Err(e) = app.run("metadata.applyPreset", json!({"name": n, "ids": ids}))
        {
            app.toast_error(ui.ctx(), e);
        }
    }
    if !names.is_empty() {
        ui.separator();
    }
    if ui.button(crate::i18n::tr("Save Current Settings as New Preset…")).clicked() {
        app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
            title: "New Metadata Preset".into(),
            hint: "Preset name".into(),
            value: String::new(),
            command: "metadata.savePreset".into(),
            params: json!({"only": ["title", "headline", "caption", "descriptionWriter", "category", "supplementalCategories", "subjectCode", "copyright", "copyrightStatus", "usageTerms", "copyrightUrl", "creator", "creatorJobTitle", "creatorAddress", "creatorCity", "creatorState", "creatorPostalCode", "creatorCountry", "creatorPhone", "creatorEmail", "creatorWebsite", "location", "city", "state", "country", "countryCode", "keywords"]}),
            key: "name".into(),
        });
    }
    for n in &names {
        if ui.button(format!("{} “{n}”…", crate::i18n::tr("Rename"))).clicked() {
            app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
                title: "Rename Metadata Preset".into(),
                hint: "Preset name".into(),
                value: n.clone(),
                command: "metadata.renamePreset".into(),
                params: json!({"name": n}),
                key: "newName".into(),
            });
        }
    }
    for n in &names {
        if ui.button(format!("{} “{n}”", crate::i18n::tr("Delete"))).clicked() {
            let _ = app.run("metadata.deletePreset", json!({"name": n}));
        }
    }
    ui.separator();
    // Lightroom Classic metadata presets, XMP metadata templates, .lcmeta (and anything else
    // Import Profiles & Presets… takes)
    if ui.button(crate::i18n::tr("Import Presets…")).clicked() {
        let _ = app.run("file.importPresets", json!({}));
    }
    if !names.is_empty() && ui.button(crate::i18n::tr("Export Metadata Presets…")).clicked() {
        let _ = app.run("file.exportMetadataPresets", json!({}));
    }
}

fn small(ui: &mut egui::Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(crate::i18n::tr(text)).size(11.5).color(t.text_dim));
}

fn info_row(ui: &mut egui::Ui, label: &str, v: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(110.0, 18.0), Sense::hover());
        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, crate::i18n::tr(label), t.font(11.5), t.text_dim);
        let (text, color) = match v {
            None => (mixed_text().to_string(), t.text_dim),
            Some("") => (String::new(), t.text_dim),
            Some(v) => (v.to_string(), t.text_label),
        };
        // on as many lines as it needs: a lens name with a teleconverter ends in the part that tells it apart
        ui.vertical(|ui| {
            ui.add_space(2.0);
            ui.add(egui::Label::new(egui::RichText::new(text).size(12.0).color(color)).wrap());
        });
    });
    ui.add_space(2.0);
}

pub(crate) fn text_field(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>], ids: &[u64], label: &str, key: &str, lines: usize) {
    small(ui, label);
    let shared = common(photos, key);
    let shown = shared.clone().unwrap_or_default();
    let id = egui::Id::new(("info-field", key));
    let mut text: String = ui.data(|d| d.get_temp(id)).unwrap_or_else(|| shown.clone());
    let widget = format!("field:{key}");
    let field = if lines > 1 {
        crate::text_field::TextField::multiline(&widget, &mut text).rows(lines)
    } else {
        crate::text_field::TextField::singleline(&widget, &mut text)
    };
    let field = if shared.is_none() { field.hint(mixed_text()) } else { field };
    let r = field.width(f32::INFINITY).show(ui);
    crate::access::label(&r.response, label);
    let targets_id = id.with("targets");
    let targets: Vec<u64> = ui.data(|d| d.get_temp(targets_id)).unwrap_or_else(|| ids.to_vec());
    if r.editing {
        ui.data_mut(|d| {
            d.insert_temp(id, text.clone());
            d.insert_temp(targets_id, targets.clone());
        });
    } else {
        ui.data_mut(|d| {
            d.remove::<String>(id);
            d.remove::<Vec<u64>>(targets_id);
        });
    }
    if r.committed() && text != shown && !(shared.is_none() && text.is_empty()) {
        let _ = app.run("photo.setMeta", json!({"ids": targets, key: text}));
    }
    ui.add_space(6.0);
}

fn copyright_status(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>]) {
    small(ui, "Copyright Status");
    let current = photos.first().map(|p| p.meta.copyright_status).unwrap_or_default();
    let mixed = common(photos, "copyrightStatus").is_none();
    let text = if mixed { mixed_text().to_string() } else { crate::i18n::tr(current.label()).to_string() };
    let r = egui::ComboBox::from_id_salt("info-copyright-status").selected_text(text).show_ui(ui, |ui| {
        for st in lcc_catalog::CopyrightStatus::ALL {
            if ui.pick_label(!mixed && st == current, crate::i18n::tr(st.label())).clicked() && (mixed || st != current) {
                let _ = app.run("photo.setMeta", json!({"copyrightStatus": st.id()}));
            }
        }
    });
    register(ui.ctx(), "field:copyrightStatus", r.response.rect);
    ui.add_space(6.0);
}

fn file_name(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>]) {
    let t = Tokens::get(ui.ctx());
    small(ui, "File Name");
    let name = common(photos, "fileName").unwrap_or_else(|| mixed_text().into());
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if crate::widgets::icon_button(ui, "infoRename", Icon::Pencil, vec2(20.0, 20.0), false, true, "Rename…").clicked() {
            let _ = app.run("dialog.rename", json!({}));
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(egui::RichText::new(name).color(t.text)).truncate());
        });
    });
    if let [p] = photos
        && let Some(n) = &p.copy_name
    {
        ui.label(egui::RichText::new(format!("{} {n}", crate::i18n::tr("Copy Name:"))).size(11.5).color(t.text_label));
    }
    if let [p] = photos
        && let Some(c) = &p.companion_jpeg
    {
        ui.horizontal(|ui| {
            let name = std::path::Path::new(c).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| c.clone());
            let r = ui
                .label(egui::RichText::new(format!("{} {name}", crate::i18n::tr("Companion JPEG:"))).size(11.5).color(t.text_label))
                .on_hover_text(crate::i18n::tr("The JPEG beside this raw's file, kept with it: not a photo of its own."));
            if app.services.reveal.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if crate::widgets::icon_button(ui, "infoCompanion", Icon::Folder, vec2(20.0, 20.0), false, true, crate::menus::reveal_label())
                        .clicked()
                        && let Some(reveal) = app.services.reveal.as_mut()
                    {
                        let _ = reveal(c);
                    }
                });
            }
            r
        });
    }
    ui.add_space(4.0);
}

fn folder(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>]) {
    let t = Tokens::get(ui.ctx());
    small(ui, "Folder");
    let path = common(photos, "folder").unwrap_or_else(|| mixed_text().into());
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(egui::RichText::new(path).size(12.0).color(t.text_label)).truncate());
        if crate::menus::ui_enabled(app, "app.showInFinder") {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::widgets::icon_button(ui, "infoReveal", Icon::Folder, vec2(20.0, 20.0), false, true, crate::menus::reveal_label()).clicked()
                {
                    let _ = app.run("app.showInFinder", json!({}));
                }
            });
        }
    });
    ui.add_space(4.0);
}

fn captured(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>]) {
    let t = Tokens::get(ui.ctx());
    small(ui, "Capture Time");
    let cap = match common(photos, "captured") {
        None => mixed_text().to_string(),
        Some(c) if c.is_empty() => String::new(),
        Some(c) => crate::i18n::display_time(&c),
    };
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if crate::widgets::icon_button(ui, "editCaptureTime", Icon::Pencil, vec2(20.0, 20.0), false, true, "Edit Capture Time…").clicked() {
            let _ = app.run("dialog.captureTime", json!({}));
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(egui::RichText::new(cap).size(12.5).color(t.text)).truncate());
        });
    });
    ui.add_space(6.0);
}

pub(crate) fn gps(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>], ids: &[u64]) {
    let t = Tokens::get(ui.ctx());
    let shared = common(photos, "gps");
    let gps = shared.clone().unwrap_or_default();
    let gid = egui::Id::new("info-gps");
    small(ui, "GPS");
    let mut text: String = ui.data(|d| d.get_temp(gid)).unwrap_or_else(|| gps.clone());
    let hint = if shared.is_none() { mixed_text() } else { crate::i18n::tr("latitude, longitude") };
    let r = ui.add(egui::TextEdit::singleline(&mut text).hint_text(hint).desired_width(f32::INFINITY));
    register(ui.ctx(), "field:gps", r.rect);
    crate::access::label(&r, "GPS");
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(gid, text.clone()));
    } else {
        ui.data_mut(|d| d.remove::<String>(gid));
    }
    if r.lost_focus()
        && text.trim() != gps
        && !(shared.is_none() && text.trim().is_empty())
        && let Err(e) = app.run("photo.setMeta", json!({"ids": ids, "gps": text.trim()}))
    {
        app.toast_error(ui.ctx(), e);
    }
    if let [p] = photos
        && let Some((la, lo)) = p.meta.gps
    {
        let pretty = format!("{:.5}° {}, {:.5}° {}", la.abs(), if la >= 0.0 { "N" } else { "S" }, lo.abs(), if lo >= 0.0 { "E" } else { "W" });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(pretty).size(11.0).color(t.text_dim));
            if text_button(ui, "showOnMap", crate::i18n::tr("Show on Map"), false)
                .on_hover_text(crate::i18n::tr("Open the place in OpenStreetMap"))
                .clicked()
            {
                let url = format!("https://www.openstreetmap.org/?mlat={la:.6}&mlon={lo:.6}#map=15/{la:.6}/{lo:.6}");
                if let Err(e) = crate::links::open(app, &url) {
                    app.toast_error(ui.ctx(), e);
                }
            }
        });
        if text_button(ui, "fillLocation", crate::i18n::tr("Fill Location"), false)
            .on_hover_text(format!(
                "{}\n{}",
                crate::i18n::tr("Fill empty City, State and Country from GPS (offline GeoNames place names)"),
                crate::i18n::tr("The place names list towns of 15,000 people or more: in a smaller one, City gets the nearest larger town.")
            ))
            .clicked()
            && let Err(e) = app.run("metadata.reverseGeocode", json!({}))
        {
            app.toast_error(ui.ctx(), e);
        }
    }
    ui.add_space(6.0);
}

pub(crate) fn rating(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>]) {
    let t = Tokens::get(ui.ctx());
    small(ui, "Rating");
    let shared = common(photos, "rating");
    let current = shared.as_deref().and_then(|r| r.parse::<u8>().ok()).unwrap_or(0);
    ui.horizontal(|ui| {
        if let Some(r) = crate::rating::Rating::new("info", current).show(ui) {
            let mut params = json!({"rating": r});
            crate::panels::compare::target_active(app, &mut params);
            let _ = app.run("photo.rate", params);
        }
        if shared.is_none() {
            ui.label(egui::RichText::new(mixed_text()).size(11.5).color(t.text_dim));
        }
    });
    ui.add_space(6.0);
}

pub(crate) fn label(app: &mut LccApp, ui: &mut egui::Ui, photos: &[Arc<Photo>]) {
    let t = Tokens::get(ui.ctx());
    small(ui, "Label");
    let shared = common(photos, "label");
    let current = shared.as_deref().and_then(lcc_catalog::ColorLabel::parse);
    ui.horizontal(|ui| {
        for l in lcc_catalog::ColorLabel::ALL {
            let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
            let key = format!("{l:?}").to_lowercase();
            register(ui.ctx(), format!("label:{key}"), r);
            let on = current == Some(l);
            ui.painter().circle_filled(r.center(), if on || resp.hovered() { 8.0 } else { 6.5 }, crate::panels::grid::label_color(l));
            if on {
                ui.painter().circle_stroke(r.center(), 10.0, egui::Stroke::new(1.5, t.text));
            }
            let name = crate::i18n::color_label(&app.session.catalog, l);
            crate::access::named(&resp, egui::WidgetType::RadioButton, &name);
            let resp = resp.on_hover_text(name);
            if resp.clicked() {
                let mut params = json!({"label": if on { "none".to_string() } else { key }});
                crate::panels::compare::target_active(app, &mut params);
                let _ = app.run("photo.label", params);
            }
        }
        match (current, shared) {
            (Some(l), _) => {
                ui.label(egui::RichText::new(app.session.catalog.label_name(l)).color(t.text_label));
            }
            (None, None) => {
                ui.label(egui::RichText::new(mixed_text()).size(11.5).color(t.text_dim));
            }
            _ => {}
        }
    });
    ui.add_space(6.0);
}

fn focus(ui: &mut egui::Ui, p: &Photo) {
    let Some(text) = focus_text(p.meta.focus.as_ref()) else { return };
    let t = Tokens::get(ui.ctx());
    let r = ui.horizontal_wrapped(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(110.0, 18.0), Sense::hover());
        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, crate::i18n::tr("Focus"), t.font(11.5), t.text_dim);
        ui.label(egui::RichText::new(text).size(12.0).color(t.text_label));
    });
    register(ui.ctx(), "info:focus", r.response.rect);
    ui.add_space(2.0);
}

pub(crate) fn focus_text(f: Option<&lcc_meta::FocusPoint>) -> Option<String> {
    let f = f?;
    let words: Vec<&str> =
        f.words().into_iter().map(|w| if w == "Tracking" { crate::i18n::tr("focus|Tracking") } else { crate::i18n::tr(w) }).collect();
    Some(if words.is_empty() { crate::i18n::tr("Focus point").to_string() } else { words.join(" · ") })
}

fn extras(app: &mut LccApp, ui: &mut egui::Ui, p: &Photo) {
    let t = Tokens::get(ui.ctx());
    recipe_card(app, ui, p.id);
    if let Some(name) = p.virtual_copy_name() {
        let of = p
            .copy_of
            .and_then(|m| app.session.catalog.photo(m))
            .map(|m| m.file_name.clone())
            .unwrap_or_else(|| crate::i18n::tr("a removed photo").into());
        ui.label(egui::RichText::new(crate::i18n::tr_format!("Virtual copy “{name}” of {of}", name = name, of = of)).color(t.text_label));
    }
    if let Some(report) = p.cull_report.as_deref() {
        cull_card(app, ui, p.id, report, p.analysis.as_ref());
    } else if let Some(a) = p.analysis.filter(has_cull_measures) {
        let mut line = crate::i18n::tr_format!("Focus {:.0}", a.sharpness);
        if a.clipped > 0.02 {
            line.push_str(&crate::i18n::tr_format!(" · {:.0}% clipped", a.clipped * 100.0));
        }
        if a.group.is_some() {
            line.push_str(crate::i18n::tr(if a.best { " · best of its burst" } else { " · in a burst" }));
        }
        if let Some(eyes) = a.eyes_open {
            line.push_str(&crate::i18n::tr_format!(" · eyes {:.0}%", eyes * 100.0));
        }
        ui.add_space(4.0);
        ui.label(egui::RichText::new(line).color(t.text_dim));
        ui.add_space(2.0);
        suggestion_rows(ui, &t, &a);
    }
    if let Some(q) = p.analysis.and_then(|a| a.quality) {
        quality_card(ui, &q);
    }
    if has_scan_results(p) {
        let clear = text_button(ui, "clearAnalysis", crate::i18n::tr("Clear Analysis Results"), false);
        register(ui.ctx(), "button:clearAnalysis", clear.rect);
        if clear.clicked() {
            let _ = app.run("photo.clearAnalysis", json!({"ids": [p.id.0]}));
        }
    }
    // the AI aesthetic score (#488) stands on its own: it comes from the index, not a culling run
    if let Some(score) = p.analysis.and_then(|a| a.ai_aesthetic) {
        ui.label(egui::RichText::new(crate::i18n::tr_format!("AI aesthetic {:.1} / 10", score)).color(t.text_dim));
    }
    if let lcc_catalog::Source::File { path } = &p.source {
        let avail = &app.session.media.availability;
        let online = !avail.is_offline(path);
        let smart = app.session.media.smart_dir.as_ref().is_some_and(|d| {
            let shard = lcc_engine::smart::sharded_file_path(d, p);
            let legacy = d.join(lcc_engine::smart::file_name(p));
            avail.exists(&shard.to_string_lossy()) == Some(true) || avail.exists(&legacy.to_string_lossy()) == Some(true)
        });
        if !online || smart {
            let text = match (online, smart) {
                (false, true) => "Original offline · editing the smart preview",
                (false, false) => "Original offline · no smart preview",
                _ => "Smart preview available",
            };
            ui.add_space(6.0);
            ui.label(egui::RichText::new(crate::i18n::tr(text)).color(if online { t.text_dim } else { t.accent }));
        }
    }
    ui.add_space(10.0);
    #[cfg(not(target_arch = "wasm32"))]
    super::connections::metadata_rows(app, ui, p.id);
    // where the photo is published: open each copy (an Immich page, a Hard Drive file)
    #[cfg(not(target_arch = "wasm32"))]
    for (i, d) in super::cells::destinations(app, ui.ctx(), p.id).iter().enumerate().filter(|(_, d)| d.url.is_some() || d.file.is_some()) {
        if text_button(ui, &format!("openPublished-{i}"), &super::cells::destination_label(d), false).clicked() {
            super::cells::open_destination(app, d);
        }
    }
    if text_button(ui, "allMetadata", crate::i18n::tr("All Metadata…"), false)
        .on_hover_text(crate::i18n::tr("Every EXIF, GPS and XMP field in the file"))
        .clicked()
    {
        let _ = app.run("dialog.allMetadata", json!({}));
    }
}

#[derive(Clone)]
struct RecipeCache {
    id: u64,
    text: String,
    lines: Vec<(String, String)>,
}

fn load_recipe(app: &mut LccApp, id: PhotoId) -> RecipeCache {
    let empty = RecipeCache { id: id.0, text: String::new(), lines: Vec::new() };
    let Ok(v) = app.run("photo.fujiRecipe", json!({"id": id.0})) else { return empty };
    if v.get("present").and_then(|p| p.as_bool()) != Some(true) {
        return empty;
    }
    let lines = v
        .get("lines")
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let label = row.get("label")?.as_str()?.to_string();
                    let value = row.get("value")?.as_str()?.to_string();
                    Some((label, value))
                })
                .collect()
        })
        .unwrap_or_default();
    let text = v.get("text").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
    RecipeCache { id: id.0, text, lines }
}

fn recipe_card(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let key = egui::Id::new("info-fuji-recipe");
    let cached: Option<RecipeCache> = ui.data(|d| d.get_temp(key));
    let cache = if let Some(c) = cached.filter(|c| c.id == id.0) {
        c
    } else {
        let loaded = load_recipe(app, id);
        ui.data_mut(|d| d.insert_temp(key, loaded.clone()));
        loaded
    };
    if cache.lines.is_empty() {
        return;
    }
    ui.add_space(6.0);
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.fill(t.canvas).corner_radius(6.0).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(egui::RichText::new(crate::i18n::tr("Film recipe")).size(12.0).color(t.text_label));
        ui.add_space(4.0);
        let dim = |s: &str| egui::RichText::new(s.to_string()).size(12.0).color(t.text_label);
        egui::Grid::new("info-fuji-recipe").num_columns(2).spacing([24.0, 3.0]).show(ui, |ui| {
            for (label, value) in &cache.lines {
                ui.label(dim(crate::i18n::tr(label)));
                ui.label(dim(crate::i18n::tr(value)));
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        if text_button(ui, "copyRecipe", crate::i18n::tr("Copy recipe"), false).clicked() {
            ui.ctx().copy_text(cache.text.clone());
        }
    });
    ui.add_space(6.0);
}

/// Display label for an Assisted Culling badge (`Select`, `Review`, `Reject`).
pub(crate) fn cull_badge_label(badge: lcc_catalog::CullBadge) -> &'static str {
    match badge {
        lcc_catalog::CullBadge::Select => "Select",
        lcc_catalog::CullBadge::Review => "Review",
        lcc_catalog::CullBadge::Reject => "Reject",
    }
}

/// Display label for an eye-openness state.
pub(crate) fn cull_eyes_label(eyes: lcc_catalog::EyesState) -> &'static str {
    match eyes {
        lcc_catalog::EyesState::Open => "Open",
        lcc_catalog::EyesState::Closed => "Closed",
        lcc_catalog::EyesState::Uncertain => "Can't Tell",
        lcc_catalog::EyesState::None => "No Faces",
    }
}

/// Translated list of active Assisted Culling criteria/reasons for `r`.
pub(crate) fn cull_reason_labels(r: &lcc_catalog::CullReasons) -> Vec<&'static str> {
    let mut out = Vec::new();
    if r.soft_subject {
        out.push(crate::i18n::tr("Soft subject"));
    }
    if r.soft_eyes {
        out.push(crate::i18n::tr("Soft eyes"));
    }
    if r.closed_eyes {
        out.push(crate::i18n::tr("Closed eyes"));
    }
    if r.eyes_uncertain {
        out.push(crate::i18n::tr("Eyes uncertain"));
    }
    if r.misfire {
        out.push(crate::i18n::tr("Misfire"));
    }
    if r.underexposed {
        out.push(crate::i18n::tr("Underexposed"));
    }
    if r.overexposed {
        out.push(crate::i18n::tr("Overexposed"));
    }
    if r.document {
        out.push(crate::i18n::tr("Document / receipt"));
    }
    if r.burst_duplicate {
        out.push(crate::i18n::tr("Burst duplicate"));
    }
    out
}

/// Hover tooltip summarizing a photo's Assisted Culling report for grid cells and Loupe badges.
pub(crate) fn cull_tooltip(r: &lcc_catalog::CullReport) -> String {
    let badge_text = match r.effective_badge() {
        Some(b) => crate::i18n::tr(cull_badge_label(b)),
        None => crate::i18n::tr("Cleared"),
    };
    let mut tip = if r.is_measured() {
        format!("{}: {} ({:.0}/100)", crate::i18n::tr("Assisted Culling"), badge_text, r.overall)
    } else {
        format!("{}: {}", crate::i18n::tr("Assisted Culling"), badge_text)
    };
    let reasons = cull_reason_labels(&r.reasons);
    if !reasons.is_empty() {
        tip.push_str(" · ");
        tip.push_str(&reasons.join(", "));
    }
    if r.burst_group.is_some() && r.burst_best {
        tip.push_str(" · ");
        tip.push_str(crate::i18n::tr("Top candidate in burst"));
    }
    if r.manual.is_some() {
        tip.push_str(" · ");
        tip.push_str(crate::i18n::tr("Manual override"));
    }
    tip
}

fn cull_bar_row(ui: &mut egui::Ui, t: &Tokens, label: &str, value_text: &str, frac: f32, color: egui::Color32, warn: bool) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(11.5).color(if warn { color } else { t.text_label }));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(value_text).size(11.5).color(if warn { color } else { t.text }));
        });
    });
    let w = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, egui::Color32::from_white_alpha(20));
    let fill_w = (w * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { 2.0 } else { 0.0 });
    let fill_rect = egui::Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
    ui.painter().rect_filled(fill_rect, 2.0, color);
    ui.add_space(4.0);
}

/// Whether an analysis holds Assisted Culling's measures (not only an Image Quality Scanner result, whose sharpness the
/// quality card already shows).
fn has_cull_measures(a: &lcc_catalog::Analysis) -> bool {
    a.cull_score.is_some()
        || a.suggested.is_some()
        || a.aesthetic.is_some()
        || a.group.is_some()
        || a.eyes_open.is_some()
        || (a.quality.is_none() && (a.sharpness > 0.0 || a.clipped > 0.0))
}

/// Whether a photo holds results Clear Analysis Results removes (not only the AI aesthetic score, which it keeps).
fn has_scan_results(p: &Photo) -> bool {
    p.cull_report.is_some() || p.analysis.is_some_and(|a| a.quality.is_some() || has_cull_measures(&a))
}

/// The stars a culling run suggested as text, ★ filled and ☆ empty.
pub(crate) fn stars_text(stars: u8) -> String {
    let n = usize::from(stars.min(5));
    format!("{}{}", "★".repeat(n), "☆".repeat(5 - n))
}

/// The Pick Flag a suggested star rating stands for (the cull ladder's cuts: five is a pick, one a reject).
fn suggested_flag_label(stars: u8) -> &'static str {
    match stars {
        5 => "Pick",
        1 => "Reject",
        _ => "Unflagged",
    }
}

/// Assisted Culling's combined score, suggested stars and flag, and aesthetic (1..10) as Info rows (issue #1769).
fn suggestion_rows(ui: &mut egui::Ui, t: &Tokens, a: &lcc_catalog::Analysis) {
    if let Some(cs) = a.cull_score.filter(|v| v.is_finite()) {
        let pct = (cs * 100.0).clamp(0.0, 100.0);
        cull_bar_row(ui, t, crate::i18n::tr("Cull Score"), &format!("{pct:.0}/100"), pct / 100.0, t.accent, false);
    }
    if let Some(stars) = a.suggested {
        let flag = crate::i18n::tr(suggested_flag_label(stars));
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Suggested")).size(11.5).color(t.text_label));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("{} · {flag}", stars_text(stars))).size(11.5).color(t.text));
            });
        });
        ui.add_space(4.0);
    }
    if let Some(aes) = a.aesthetic.filter(|v| v.is_finite()) {
        let aes = aes.clamp(0.0, 10.0);
        cull_bar_row(ui, t, crate::i18n::tr("Aesthetic"), &format!("{aes:.1}/10"), aes / 10.0, t.text_dim, false);
    }
}

/// The Image Quality Scanner's result in the Info panel (issue #1769): the score out of 100, its verdict, and the four
/// factors it was made of (compression is not measured on a raw).
fn quality_card(ui: &mut egui::Ui, q: &lcc_catalog::QualityScan) {
    let t = Tokens::get(ui.ctx());
    let (verdict, color) = match q.verdict {
        lcc_catalog::QualityVerdict::Accepted => ("Accepted", t.pick),
        lcc_catalog::QualityVerdict::Rejected => ("Rejected", t.reject),
        lcc_catalog::QualityVerdict::Pending => ("Pending", t.caution),
    };
    ui.add_space(6.0);
    let card = egui::Frame::NONE
        .fill(t.canvas)
        .corner_radius(6.0)
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.35)))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Image Quality")).font(t.semibold(12.0)).color(t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let score = if q.has_score() && q.score.is_finite() { format!("{:.1}/100", q.score.clamp(0.0, 100.0)) } else { "–".into() };
                    ui.label(egui::RichText::new(score).font(t.semibold(11.5)).color(t.text));
                    egui::Frame::NONE.fill(color.gamma_multiply(0.22)).corner_radius(8.0).inner_margin(egui::Margin::symmetric(7, 1)).show(
                        ui,
                        |ui| {
                            ui.label(egui::RichText::new(crate::i18n::tr(verdict)).font(t.semibold(10.5)).color(color));
                        },
                    );
                });
            });
            ui.add_space(6.0);
            let factors =
                [("Sharpness", Some(q.sharpness)), ("Noise", Some(q.noise)), ("Exposure", Some(q.exposure)), ("Compression", q.compression)];
            for (label, value) in factors {
                match value.filter(|v| v.is_finite()) {
                    Some(v) => {
                        let v = v.clamp(0.0, 100.0);
                        cull_bar_row(ui, &t, crate::i18n::tr(label), &format!("{v:.0}"), v / 100.0, t.text_dim, false);
                    }
                    None => cull_bar_row(ui, &t, crate::i18n::tr(label), "–", 0.0, t.text_dim, false),
                }
            }
        });
    register(ui.ctx(), "panel:qualityScan", card.response.rect);
    ui.add_space(6.0);
}

/// Assisted Culling score & per-face breakdown card inside the Info / Metadata panel (issue #1996).
fn cull_card(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, r: &lcc_catalog::CullReport, analysis: Option<&lcc_catalog::Analysis>) {
    let t = Tokens::get(ui.ctx());
    let (badge_label, badge_color) = match r.effective_badge() {
        Some(lcc_catalog::CullBadge::Select) => (crate::i18n::tr("Select"), t.pick),
        Some(lcc_catalog::CullBadge::Review) => (crate::i18n::tr("Review"), t.caution),
        Some(lcc_catalog::CullBadge::Reject) => (crate::i18n::tr("Reject"), t.reject),
        None => (crate::i18n::tr("Cleared"), t.text_dim),
    };
    ui.add_space(6.0);
    let card = egui::Frame::NONE
        .fill(t.canvas)
        .corner_radius(6.0)
        .stroke(egui::Stroke::new(1.0, badge_color.gamma_multiply(0.35)))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Assisted Culling")).font(t.semibold(12.0)).color(t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if r.is_measured() {
                        ui.label(egui::RichText::new(format!("{:.0}/100", r.overall)).font(t.semibold(11.5)).color(t.text));
                    }
                    egui::Frame::NONE.fill(badge_color.gamma_multiply(0.22)).corner_radius(8.0).inner_margin(egui::Margin::symmetric(7, 1)).show(
                        ui,
                        |ui| {
                            ui.label(egui::RichText::new(badge_label).font(t.semibold(10.5)).color(badge_color));
                        },
                    );
                    if r.manual.is_some() {
                        ui.label(egui::RichText::new(crate::i18n::tr("Manual")).size(10.5).color(t.text_dim));
                    }
                });
            });
            ui.add_space(6.0);

            if !r.is_measured() {
                ui.label(egui::RichText::new(crate::i18n::tr("Manual badge (not yet scored)")).size(11.5).color(t.text_dim));
            } else {
                let subj_label = if r.face_aware {
                    format!("{} ({})", crate::i18n::tr("Subject Focus"), crate::i18n::tr("face"))
                } else {
                    crate::i18n::tr("Subject Focus").to_string()
                };
                let subj_color = if r.reasons.soft_subject { t.reject } else { t.pick };
                cull_bar_row(ui, &t, &subj_label, &format!("{:.0}", r.subject_focus), r.subject_focus / 100.0, subj_color, r.reasons.soft_subject);

                if r.face_aware {
                    cull_bar_row(ui, &t, crate::i18n::tr("Frame Focus"), &format!("{:.0}", r.frame_focus), r.frame_focus / 100.0, t.text_dim, false);
                }
                if let Some(ef) = r.eye_focus {
                    let ef_color = if r.reasons.soft_eyes { t.reject } else { t.pick };
                    cull_bar_row(ui, &t, crate::i18n::tr("Eye Focus"), &format!("{ef:.0}"), ef / 100.0, ef_color, r.reasons.soft_eyes);
                }

                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(crate::i18n::tr("Eyes")).size(11.5).color(t.text_label));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let eyes_color = match r.eyes {
                            lcc_catalog::EyesState::Open => t.pick,
                            lcc_catalog::EyesState::Closed => t.reject,
                            lcc_catalog::EyesState::Uncertain => t.caution,
                            lcc_catalog::EyesState::None => t.text_dim,
                        };
                        ui.label(egui::RichText::new(crate::i18n::tr(cull_eyes_label(r.eyes))).size(11.5).color(eyes_color));
                    });
                });
                ui.add_space(4.0);

                let mis_color = if r.reasons.misfire { t.reject } else { t.text_dim };
                cull_bar_row(ui, &t, crate::i18n::tr("Misfire"), &format!("{:.0}", r.misfire), r.misfire / 100.0, mis_color, r.reasons.misfire);

                let exp_warn = r.reasons.underexposed || r.reasons.overexposed;
                let exp_worst = r.underexposed.max(r.overexposed);
                let exp_color = if exp_warn { t.reject } else { t.text_dim };
                let exp_val = format!("{:.0} / {:.0}", r.underexposed, r.overexposed);
                let exp_lbl = format!("{} ({}/{})", crate::i18n::tr("Exposure"), crate::i18n::tr("Underexposed"), crate::i18n::tr("Overexposed"));
                cull_bar_row(ui, &t, &exp_lbl, &exp_val, exp_worst / 100.0, exp_color, exp_warn);

                let doc_color = if r.reasons.document { t.caution } else { t.text_dim };
                cull_bar_row(
                    ui,
                    &t,
                    crate::i18n::tr("Document / receipt"),
                    &format!("{:.0}", r.document),
                    r.document / 100.0,
                    doc_color,
                    r.reasons.document,
                );

                let reasons = cull_reason_labels(&r.reasons);
                if !reasons.is_empty() {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(format!("{}: {}", crate::i18n::tr("Criteria"), reasons.join(" · ")))
                            .size(11.0)
                            .color(if r.reasons.has_hard_reject() { t.reject } else { t.caution }),
                    );
                }

                if let Some(a) = analysis {
                    ui.add_space(4.0);
                    suggestion_rows(ui, &t, a);
                }

                if let Some(gid) = r.burst_group {
                    ui.add_space(4.0);
                    let status = if r.burst_best { crate::i18n::tr("Top candidate in burst") } else { crate::i18n::tr("Candidate") };
                    ui.label(egui::RichText::new(format!("{} #{gid} · {status}", crate::i18n::tr("Burst"))).size(11.0).color(t.text_label));
                    if let Some(stack_ids) = app.session.catalog.stack_of(id).map(|st| st.photos.iter().map(|pid| pid.0).collect::<Vec<_>>())
                        && stack_ids.len() >= 2
                    {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            let cmp = text_button(ui, "cullCompareBurst", crate::i18n::tr("Compare"), false);
                            register(ui.ctx(), "button:cullCompareBurst", cmp.rect);
                            if cmp.clicked() {
                                let _ = app.run("library.select", json!({"ids": stack_ids}));
                                let _ = app.run("view.compare", json!({}));
                            }
                            let surv = text_button(ui, "cullSurveyBurst", crate::i18n::tr("Survey"), false);
                            register(ui.ctx(), "button:cullSurveyBurst", surv.rect);
                            if surv.clicked() {
                                let _ = app.run("library.select", json!({"ids": stack_ids}));
                                let _ = app.run("view.survey", json!({}));
                            }
                        });
                    }
                }

                if !r.faces.is_empty() {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{} ({})", crate::i18n::tr("Faces"), r.faces.len()))
                                .font(t.semibold(11.0))
                                .color(t.text_label),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let strip = text_button(ui, "cullEyeStrip", crate::i18n::tr("Eye Focus Strip"), app.eye_focus_on());
                            register(ui.ctx(), "button:cullEyeStrip", strip.rect);
                            if strip.clicked() {
                                let _ = app.run("view.eyeFocus", json!({}));
                            }
                        });
                    });
                    for (idx, face) in r.faces.iter().enumerate() {
                        let who = face
                            .person
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("{} {}", crate::i18n::tr("Face"), idx + 1));
                        let main_tag = if face.main_subject { format!(" [{}]", crate::i18n::tr("Main")) } else { String::new() };
                        let eye_part = match face.eye_sharpness {
                            Some(es) => {
                                format!("{} {:.0} · {} {:.0}", crate::i18n::tr("face"), face.face_sharpness, crate::i18n::tr("Eye Focus"), es)
                            }
                            None => format!("{} {:.0}", crate::i18n::tr("face"), face.face_sharpness),
                        };
                        let state_text = if face.sunglasses {
                            format!("{} ({})", crate::i18n::tr(cull_eyes_label(face.eyes)), crate::i18n::tr("Sunglasses"))
                        } else {
                            crate::i18n::tr(cull_eyes_label(face.eyes)).to_string()
                        };
                        let row_color = match face.eyes {
                            lcc_catalog::EyesState::Open => t.pick,
                            lcc_catalog::EyesState::Closed => t.reject,
                            lcc_catalog::EyesState::Uncertain => t.caution,
                            lcc_catalog::EyesState::None => t.text_dim,
                        };
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!("{who}{main_tag}")).size(11.0).color(t.text));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(egui::RichText::new(state_text).size(11.0).color(row_color));
                                ui.label(egui::RichText::new(eye_part).size(10.5).color(t.text_dim));
                            });
                        });
                    }
                }
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let is_sel = r.manual == Some(lcc_catalog::CullOverride::Select);
                let is_rej = r.manual == Some(lcc_catalog::CullOverride::Reject);
                let is_clr = r.manual == Some(lcc_catalog::CullOverride::Cleared);
                let b_sel = text_button(ui, "cullOverrideSelect", crate::i18n::tr("Select"), is_sel);
                register(ui.ctx(), "button:cullOverrideSelect", b_sel.rect);
                if b_sel.clicked() {
                    let _ = app.run("cull.setBadge", json!({"ids": [id.0], "badge": "select"}));
                }
                let b_rej = text_button(ui, "cullOverrideReject", crate::i18n::tr("Reject"), is_rej);
                register(ui.ctx(), "button:cullOverrideReject", b_rej.rect);
                if b_rej.clicked() {
                    let _ = app.run("cull.setBadge", json!({"ids": [id.0], "badge": "reject"}));
                }
                let b_clr = text_button(ui, "cullOverrideClear", crate::i18n::tr("Clear"), is_clr);
                register(ui.ctx(), "button:cullOverrideClear", b_clr.rect);
                if b_clr.clicked() {
                    let _ = app.run("cull.setBadge", json!({"ids": [id.0], "badge": "clear"}));
                }
                if r.manual.is_some() {
                    let b_auto = text_button(ui, "cullOverrideAuto", crate::i18n::tr("Auto"), false);
                    register(ui.ctx(), "button:cullOverrideAuto", b_auto.rect);
                    if b_auto.clicked() {
                        let _ = app.run("cull.setBadge", json!({"ids": [id.0], "badge": "auto"}));
                    }
                }
                let b_dlg = text_button(ui, "cullOpenDialog", crate::i18n::tr("Assisted Culling…"), false);
                register(ui.ctx(), "button:cullOpenDialog", b_dlg.rect);
                if b_dlg.clicked() {
                    let _ = app.run("dialog.cull", json!({}));
                }
            });
        });
    register(ui.ctx(), "panel:cullReport", card.response.rect);
    ui.add_space(6.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_catalog::Source;

    fn photo(id: u64) -> Arc<Photo> {
        let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 300, 200, "2026-01-01T00:00:00");
        p.meta.title = "Dawn".into();
        p.meta.city = format!("City {}", id % 2);
        Arc::new(p)
    }

    #[test]
    fn every_preset_has_rows_and_no_duplicates_next_to_each_other() {
        for (k, _) in PRESETS {
            let r = rows(k);
            assert!(!r.is_empty(), "{k}");
            assert!(r.windows(2).all(|w| w[0] != w[1]), "{k}");
        }
        assert_eq!(rows("nope"), rows("default"));
        assert!(rows("largeCaption").contains(&Row::Text("caption", "Caption", 12)));
        assert!(rows("location").contains(&Row::Gps));
        assert!(rows("iptc").contains(&Row::Text("countryCode", "Country Code", 1)));
        assert!(rows("exif").contains(&Row::Info("lens", "Lens")));
    }

    /// The camera counters: a row for one is left out when no selected photo has it (an empty common value), says
    /// mixed when they differ, and shows the recorded number when they agree.
    #[test]
    fn camera_counters_show_only_when_recorded() {
        for key in ["imageNumber", "mechanicalShutterCount"] {
            assert!(rows("exif").iter().any(|r| matches!(r, Row::Recorded(k, _) if *k == key)), "{key}");
        }
        let with = |id: u64, image: Option<u32>, mechanical: Option<u32>| {
            let mut p = (*photo(id)).clone();
            (p.meta.image_number, p.meta.mechanical_shutter_count) = (image, mechanical);
            Arc::new(p)
        };
        let none = [with(1, None, None), with(2, None, None)];
        assert_eq!(common(&none, "imageNumber").as_deref(), Some(""));
        let some = [with(1, Some(0), Some(7)), with(2, Some(0), None)];
        assert_eq!(common(&some, "imageNumber").as_deref(), Some("0"));
        assert_eq!(common(&some, "mechanicalShutterCount"), None, "mixed");
    }

    /// The per-frame rows: each shows its recorded value in the camera's words, and none shows for a photo without it.
    #[test]
    fn nikon_frame_values_show_only_when_recorded() {
        let keys = [
            "pictureControl",
            "activeDLighting",
            "shootingMode",
            "burstGroup",
            "focusDistance",
            "afFineTune",
            "rollAngle",
            "pitchAngle",
            "timeZone",
            "daylightSaving",
        ];
        let plain = [Arc::new((*photo(1)).clone())];
        for key in keys {
            assert!(rows("exif").iter().any(|r| matches!(r, Row::Recorded(k, _) if *k == key)), "{key}");
            assert_eq!(common(&plain, key).as_deref(), Some(""), "{key}");
        }
        let mut p = (*photo(2)).clone();
        p.meta.camera_notes = Some(Box::new(lcc_meta::CameraNotes {
            picture_control: Some("STANDARD".into()),
            active_d_lighting: Some(0),
            shooting_mode: Some(1),
            burst_group: Some(1234),
            focus_distance_m: Some(2.5),
            af_fine_tune: Some(2),
            af_fine_tune_adjust: Some(0),
            roll_degrees: Some(-3.5),
            pitch_degrees: Some(12.0),
            time_zone_minutes: Some(-300),
            daylight_saving: Some(true),
        }));
        let with = [Arc::new(p)];
        let shown: Vec<String> = keys.iter().map(|k| common(&with, k).unwrap_or_default()).collect();
        assert_eq!(shown, ["STANDARD", "Off", "Continuous", "1234", "2.50 m", "On (2), 0", "-3.5°", "12.0°", "-05:00", "Yes"]);
    }

    /// A value too long for the panel takes more lines instead of being cut off.
    #[test]
    fn a_long_value_wraps_instead_of_being_cut_off() {
        let size = |value: &str| {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            crate::theme::apply(&ctx);
            let screen = egui::Rect::from_min_size(Default::default(), egui::vec2(280.0, 400.0));
            let mut size = egui::Vec2::ZERO;
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| size = ui.scope(|ui| info_row(ui, "Lens", Some(value))).response.rect.size());
            out.textures_delta.clear();
            size
        };
        let short = size("50mm f/1.8");
        let long = size("NIKKOR Z 400mm f/2.8 TC VR S Z TC-2.0x");
        assert!(long.y > short.y + 10.0, "{long:?} against {short:?}");
        assert!(long.x <= 280.0, "{long:?}");
    }

    #[test]
    fn target_only_shows_the_active_photo_not_the_selection() {
        let sel = vec![PhotoId(1), PhotoId(2), PhotoId(3)];
        assert_eq!(shown_ids(sel.clone(), PhotoId(2), false), sel);
        assert_eq!(shown_ids(sel, PhotoId(2), true), vec![PhotoId(2)]);
    }

    #[test]
    fn mixed_values_across_photos() {
        let ps = vec![photo(1), photo(2), photo(3)];
        assert_eq!(common(&ps, "title").as_deref(), Some("Dawn"));
        assert_eq!(common(&ps, "city"), None, "mixed");
        assert_eq!(common(&ps[..1], "city").as_deref(), Some("City 1"));
        assert_eq!(common(&[], "title").as_deref(), Some(""));
        assert_eq!(value(&ps[0], "dimensions"), "300 × 200");
        assert_eq!(value(&ps[0], "unknown"), "");
    }
}
