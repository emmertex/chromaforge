//! The Advanced Search panel (issue #846): a dedicated dialog with granular structured field
//! filtering, organised in collapsible categories. It edits a draft ([`Search`]); Search runs
//! `library.advancedSearch`, whose results the grid shows as a filtered view. Categories the
//! catalog cannot support yet (audio/video codec and frame rate) show present but disabled, and
//! a refused query (a typo in a number, an unsupported condition) is an error toast, never a
//! crash and never a silently empty grid.

use crate::popup_typeahead::PopupItems;
use egui::RichText;

use crate::dialog_frame;
use crate::i18n::tr;
use crate::{LccApp, text_field};

/// One numeric range of the panel: its two ends as the user is typing them. Numbers stay text
/// until Search, so a half-typed value survives the frame; they are parsed and named at Search
/// time ([`draft_query`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NumEdits {
    pub width: [String; 2],
    pub height: [String; 2],
    pub megapixels: [String; 2],
    pub focal: [String; 2],
    pub iso: [String; 2],
    pub aperture: [String; 2],
    pub duration: [String; 2],
    /// Shutter speed in camera notation (`1/250`) or seconds — the query keeps it as text too.
    pub shutter: [String; 2],
    /// The face-count condition as typed (a count, `3+`, `<=4`, `1-5`, `none`, `any`).
    pub face_count: String,
    /// File size, MB.
    pub file_size: [String; 2],
    /// Exposure bias, EV (negative values allowed).
    pub exposure_bias: [String; 2],
    /// Date spans as typed (a year, a month or a day each end): taken, imported, last edited.
    pub captured: [String; 2],
    pub imported: [String; 2],
    pub edited: [String; 2],
}

/// The Advanced Search panel's draft: the structured query's text and choice fields, plus the
/// numeric ranges and comma lists as they are being typed. `query`, `num` and `album` are the first
/// search group (its match and how the groups combine live in `query`); `groups` the further ones
/// (issue #1135).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Search {
    pub query: Box<lcc_catalog::advanced_search::AdvancedSearch>,
    /// Boxed, so an open dialog's draft stays small beside the other dialogs.
    pub num: Box<NumEdits>,
    /// Which collection the File category names (`None` = any).
    pub album: Option<u64>,
    /// The search groups after the first.
    pub groups: Vec<GroupDraft>,
}

/// One further search group of the draft, as [`Search`] holds the first.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GroupDraft {
    pub query: Box<lcc_catalog::advanced_search::AdvancedSearch>,
    pub num: NumEdits,
    pub album: Option<u64>,
}

/// One numeric range end as typed (`""` = no bound), or an error naming the field.
fn range_end(field: &str, text: &str) -> Result<Option<f64>, String> {
    let s = text.trim();
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite()).map(Some).ok_or_else(|| format!("{}: {s:?} is not a number", tr(field)))
}

/// One numeric range, or an error naming the field; a reversed range is an error too.
fn num_range(field: &str, edits: &[String; 2]) -> Result<lcc_catalog::advanced_search::Range, String> {
    let (min, max) = (range_end(field, &edits[0])?, range_end(field, &edits[1])?);
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Err(format!("{}: the minimum is above the maximum", tr(field)));
    }
    Ok(lcc_catalog::advanced_search::Range { min, max })
}

/// Search clicked: the draft as the query `library.advancedSearch` runs, or the first problem
/// with it (a half-typed number, a reversed range) as an error naming the field.
pub fn draft_query(search: &Search) -> Result<lcc_catalog::advanced_search::AdvancedSearch, String> {
    let mut q = draft_group(&search.query, &search.num, search.album)?;
    q.groups = Vec::new();
    for (n, g) in search.groups.iter().enumerate() {
        let mut group = draft_group(&g.query, &g.num, g.album).map_err(|e| format!("{} {}: {e}", tr("Search group"), n + 2))?;
        group.groups = Vec::new();
        q.groups.push(group);
    }
    // validated here (not only in the command), so the panel stays open on the problem
    q.to_filter().map(|_| q)
}

/// One search group of the draft as its query, its numbers and lists read.
fn draft_group(
    query: &lcc_catalog::advanced_search::AdvancedSearch,
    num: &NumEdits,
    album: Option<u64>,
) -> Result<lcc_catalog::advanced_search::AdvancedSearch, String> {
    let mut q = query.clone();
    if let Some(file) = q.file.as_mut() {
        file.album = album.map(lcc_catalog::AlbumId);
    }
    let props = q.properties.get_or_insert_with(Default::default);
    props.width = num_range("Width (pixels)", &num.width)?;
    props.height = num_range("Height (pixels)", &num.height)?;
    props.megapixels = num_range("Megapixels", &num.megapixels)?;
    props.file_size_mb = num_range("File size (MB)", &num.file_size)?;
    let photo = q.photograph.get_or_insert_with(Default::default);
    photo.exposure_bias = num_range("Exposure bias (EV)", &num.exposure_bias)?;
    photo.focal_mm = num_range("Focal length (mm)", &num.focal)?;
    photo.iso = num_range("ISO speed", &num.iso)?;
    photo.aperture = num_range("Aperture (f-number)", &num.aperture)?;
    let trim = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_string());
    photo.shutter = lcc_catalog::advanced_search::ShutterRange { min: trim(&num.shutter[0]), max: trim(&num.shutter[1]) };
    let span = |edits: &[String; 2]| lcc_catalog::advanced_search::DateSpan { from: trim(&edits[0]), to: trim(&edits[1]) };
    let dates = q.dates.get_or_insert_with(Default::default);
    dates.captured = span(&num.captured);
    dates.imported = span(&num.imported);
    dates.edited = span(&num.edited);
    let media = q.media.get_or_insert_with(Default::default);
    media.duration_s = num_range("Duration (seconds)", &num.duration)?;
    if let Some(faces) = q.faces.as_mut() {
        faces.count = (!num.face_count.trim().is_empty()).then(|| num.face_count.trim().to_string());
    }
    Ok(q)
}

/// Where a category's open/closed state lives: a global id, not one derived from the parent
/// `Ui`. The dialog body switches between a plain scope and a scroll area as its height crosses
/// the room left (`ModalLayout::body`), which changes every parent-derived id; egui's own
/// `CollapsingHeader` state was lost on each switch and fell back to "open because the category
/// exists", so an expanded section could not be collapsed again (#1134).
fn section_state_id(id: &str) -> egui::Id {
    egui::Id::new(("advanced-search-section", id))
}

/// Whether category `id` is expanded; `default` until the user toggles it.
fn section_open(ctx: &egui::Context, id: &str, default: bool) -> bool {
    ctx.data(|d| d.get_temp::<bool>(section_state_id(id))).unwrap_or(default)
}

fn set_section_open(ctx: &egui::Context, id: &str, open: bool) {
    ctx.data_mut(|d| d.insert_temp(section_state_id(id), open));
}

/// A collapsible rule category: a `CollapsingHeader` whose content creates the category on first
/// open (an empty category constrains nothing, so leaving one expanded is harmless). Its open
/// state is kept under [`section_state_id`] so it survives the body's layout switches.
fn section<T: Default>(ui: &mut egui::Ui, id: &str, title: &str, value: &mut Option<T>, add: impl FnOnce(&mut egui::Ui, &mut T)) {
    let open = section_open(ui.ctx(), id, value.is_some());
    let shown = egui::CollapsingHeader::new(RichText::new(tr(title)).strong()).id_salt(id).open(Some(open)).show(ui, |ui| {
        ui.add_space(2.0);
        add(ui, value.get_or_insert_with(T::default));
    });
    let open = if shown.header_response.clicked() { !open } else { open };
    set_section_open(ui.ctx(), id, open);
}

/// One search group: how its conditions combine, its words field and one collapsible category per
/// rule group. `sfx` keeps its widget ids apart from the other groups' (empty for the first).
fn group_body(
    ui: &mut egui::Ui,
    q: &mut lcc_catalog::advanced_search::AdvancedSearch,
    num: &mut NumEdits,
    album: &mut Option<u64>,
    app: &LccApp,
    choices: &Choices,
    sfx: &str,
) {
    let k = |id: &str| format!("{id}{sfx}");
    match_row(ui, &k("field:asMatch"), &mut q.mode);
    ui.label(RichText::new(tr("Find items that have associated all these words:")));
    text_row(ui, &k("field:asWords"), "", &mut q.words, "a word per topic; every word must match");
    ui.add_space(4.0);

    section(ui, &k("asFile"), "File, Collection & Keywords", &mut q.file, |ui, f| {
        choice(
            ui,
            &k("field:asKind"),
            "File type",
            &mut f.kind,
            &[(None, "Any type"), (Some("image"), "Image"), (Some("raw"), "Raw"), (Some("video"), "Video")],
        );
        text_row(ui, &k("field:asName"), "File name contains", &mut f.name, "e.g. img_");
        text_row(ui, &k("field:asFolder"), "Folder path contains", &mut f.folder, "e.g. /photos/2026");
        pick_row(ui, &k("field:asFormats"), "File format is any of", &mut f.formats, &choices.formats);
        album_row(ui, album, app, sfx);
        op_row(ui, &k("asKeywordOp"), "Keywords", &mut f.keyword_op);
        pick_row(ui, &k("field:asKeywords"), "Pick keywords", &mut f.keywords, &choices.keywords);
        check_row(ui, &k("check:asUntagged"), "Without keywords", &mut f.untagged);
    });

    section(ui, &k("asProps"), "Item Properties", &mut q.properties, |ui, p| {
        range_row(ui, &k("asWidth"), "Width (pixels)", &mut num.width);
        range_row(ui, &k("asHeight"), "Height (pixels)", &mut num.height);
        range_row(ui, &k("asMegapixels"), "Megapixels", &mut num.megapixels);
        rating_row(ui, &k("asRating"), p);
        choice(
            ui,
            &k("field:asLabel"),
            "Color label",
            &mut p.label,
            &[
                (None, "Any label"),
                (Some("red"), "Red"),
                (Some("yellow"), "Yellow"),
                (Some("green"), "Green"),
                (Some("blue"), "Blue"),
                (Some("purple"), "Purple"),
                (Some("none"), "No Label"),
            ],
        );
        choice(
            ui,
            &k("field:asAspect"),
            "Aspect",
            &mut p.aspect,
            &[(None, "Any aspect"), (Some("landscape"), "Landscape (wide)"), (Some("portrait"), "Portrait (tall)"), (Some("square"), "Square")],
        );
        choice(
            ui,
            &k("field:asFlag"),
            "Pick flag",
            &mut p.flag,
            &[(None, "Any flag"), (Some("pick"), "Picked"), (Some("reject"), "Rejected"), (Some("none"), "Unflagged")],
        );
        range_row(ui, &k("asFileSize"), "File size (MB)", &mut num.file_size);
    });

    section(ui, &k("asDates"), "Date & Time", &mut q.dates, |ui, d| {
        range_row(ui, &k("asCaptured"), "Capture date", &mut num.captured);
        number_choice(ui, &k("field:asMonth"), "Capture month", &mut d.month, "Any month", &MONTH_NAMES.map(tr));
        let days: Vec<String> = (1..=31).map(|n| n.to_string()).collect();
        let days: Vec<&str> = days.iter().map(String::as_str).collect();
        number_choice(ui, &k("field:asDay"), "Day of the month", &mut d.day, "Any day", &days);
        range_row(ui, &k("asImported"), "Import date", &mut num.imported);
        range_row(ui, &k("asEdited"), "Edit date", &mut num.edited);
        dialog_frame::help(ui, tr("A date is a year (2026), a month (2026-05) or a day (2026-05-14); leave an end empty to leave it open."));
    });

    section(ui, &k("asDesc"), "Caption & Title", &mut q.description, |ui, d| {
        text_row(ui, &k("field:asTitle"), "Title contains", &mut d.title, "");
        text_row(ui, &k("field:asCaption"), "Caption contains", &mut d.caption, "");
    });

    section(ui, &k("asPhoto"), "Photograph Information", &mut q.photograph, |ui, p| {
        text_row(ui, &k("field:asCamera"), "Camera make/model contains", &mut p.camera, "e.g. canon");
        pick_row(ui, &k("field:asCameras"), "Camera is any of", &mut p.cameras, &choices.cameras);
        check_row(ui, &k("check:asNoCamera"), "Without a camera", &mut p.no_camera);
        text_row(ui, &k("field:asLens"), "Lens contains", &mut p.lens, "e.g. 85mm");
        pick_row(ui, &k("field:asLenses"), "Lens is any of", &mut p.lenses, &choices.lenses);
        check_row(ui, &k("check:asNoLens"), "Without a lens", &mut p.no_lens);
        range_row(ui, &k("asFocal"), "Focal length (mm)", &mut num.focal);
        range_row(ui, &k("asAperture"), "Aperture (f-number)", &mut num.aperture);
        range_row(ui, &k("asShutter"), "Shutter speed (e.g. 1/250)", &mut num.shutter);
        range_row(ui, &k("asIso"), "ISO speed", &mut num.iso);
        range_row(ui, &k("asBias"), "Exposure bias (EV)", &mut num.exposure_bias);
        flash_row(ui, &k("asFlash"), &mut p.flash);
        unsupported_row(ui, "Exposure program");
        unsupported_row(ui, "Metering mode");
        unsupported_row(ui, "White balance");
        unsupported_row(ui, "Subject distance");
        unsupported_row(ui, "Color depth");
        dialog_frame::help(
            ui,
            tr("Filtering by exposure program, metering mode, white balance, subject distance or color depth is not supported yet."),
        );
    });

    section(ui, &k("asLocation"), "Location", &mut q.location, |ui, l| {
        text_row(ui, &k("field:asLocation"), "Location contains", &mut l.location, "");
        text_row(ui, &k("field:asSublocation"), "Sublocation contains", &mut l.sublocation, "");
        text_row(ui, &k("field:asCity"), "City contains", &mut l.city, "");
        text_row(ui, &k("field:asState"), "State / Province contains", &mut l.state, "");
        text_row(ui, &k("field:asCountry"), "Country contains", &mut l.country, "");
        gps_row(ui, &k("asGps"), l);
    });

    section(ui, &k("asMedia"), "Audio/Video Properties", &mut q.media, |ui, _m| {
        range_row(ui, &k("asDuration"), "Duration (seconds)", &mut num.duration);
        unsupported_row(ui, "Codec");
        unsupported_row(ui, "Frame rate");
        dialog_frame::help(ui, tr("Filtering by codec or frame rate is not supported yet."));
    });

    section(ui, &k("asFaces"), "Faces", &mut q.faces, |ui, f| {
        text_row(ui, &k("field:asFaceCount"), "Face count", &mut num.face_count, "e.g. 2, 3+, <=4, 1-5, none, any");
        op_row(ui, &k("asPeopleOp"), "People", &mut f.people_op);
        pick_row(ui, &k("field:asPeople"), "Pick people", &mut f.people, &choices.people);
    });
}

/// The dialog's body (issue #1135): the first search group, then each further group with its own
/// match and a Remove button, how the groups combine, and Add Search Group, Clear All Groups and
/// Reset.
pub fn body(ui: &mut egui::Ui, search: &mut Search, app: &LccApp, choices: &Choices) {
    group_body(ui, &mut search.query, &mut search.num, &mut search.album, app, choices, "");
    let mut remove: Option<usize> = None;
    for (i, g) in search.groups.iter_mut().enumerate() {
        ui.add_space(6.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} {}", tr("Search group"), i + 2)).strong());
            let b = ui.button(tr("Remove Group"));
            crate::widgets::register(ui.ctx(), format!("button:asRemoveGroup:{i}"), b.rect);
            if b.clicked() {
                remove = Some(i);
            }
        });
        group_body(ui, &mut g.query, &mut g.num, &mut g.album, app, choices, &format!(":g{i}"));
    }
    if let Some(i) = remove.filter(|i| *i < search.groups.len()) {
        search.groups.remove(i);
    }
    ui.add_space(6.0);
    ui.separator();
    if !search.groups.is_empty() {
        dialog_frame::form_row(ui, tr("Search groups"), |ui| {
            ui.horizontal(|ui| {
                use lcc_catalog::advanced_search::GroupsMatch;
                let q = &mut search.query.groups_match;
                let all = ui.radio_value(q, GroupsMatch::All, tr("a photo matches every group"));
                crate::widgets::register(ui.ctx(), "field:asGroupsMatch:all", all.rect);
                let any = ui.radio_value(q, GroupsMatch::Any, tr("a photo matches any group"));
                crate::widgets::register(ui.ctx(), "field:asGroupsMatch:any", any.rect);
            });
        });
    }
    ui.horizontal(|ui| {
        let add = ui.add_enabled(search.groups.len() < lcc_catalog::advanced_search::MAX_GROUPS, egui::Button::new(tr("Add Search Group")));
        crate::widgets::register(ui.ctx(), "button:asAddGroup", add.rect);
        if add.clicked() {
            search.groups.push(GroupDraft::default());
        }
        let clear = ui.add_enabled(!search.groups.is_empty(), egui::Button::new(tr("Clear All Groups")));
        crate::widgets::register(ui.ctx(), "button:asClearGroups", clear.rect);
        if clear.clicked() {
            search.groups.clear();
            search.query.groups_match = Default::default();
        }
        let reset = ui.button(tr("Reset"));
        crate::widgets::register(ui.ctx(), "button:asReset", reset.rect);
        if reset.clicked() {
            *search = Search::default();
        }
    });
}

/// How a search group's conditions combine (issue #1135): all, any, none, or not all of them.
fn match_row(ui: &mut egui::Ui, id: &str, value: &mut lcc_catalog::advanced_search::SearchMatch) {
    use lcc_catalog::advanced_search::SearchMatch;
    let label = |m: SearchMatch| match m {
        SearchMatch::All => "Meet all of these conditions",
        SearchMatch::Any => "Meet any of these conditions",
        SearchMatch::None => "Meet none of these conditions",
        SearchMatch::NotAll => "Fail at least one of these conditions",
    };
    dialog_frame::form_row(ui, tr("Find items that"), |ui| {
        egui::ComboBox::from_id_salt(id).width(300.0).selected_text(tr(label(*value))).show_ui(ui, |ui| {
            for m in SearchMatch::ALL {
                let r = ui.pick_value(value, m, tr(label(m)));
                crate::widgets::register(ui.ctx(), format!("{id}:{m:?}"), r.rect);
            }
        });
    });
}

/// A text row: the label in a form's label column, the field in the control column.
fn text_row(ui: &mut egui::Ui, id: &str, label: &str, value: &mut String, hint: &str) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        text_field::TextField::singleline(id, value).hint(tr(hint)).width(f32::INFINITY).show(ui);
    });
}

/// A numeric range: two small fields, from and to, either left blank for "no bound".
fn range_row(ui: &mut egui::Ui, id: &str, label: &str, edits: &mut [String; 2]) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        ui.horizontal(|ui| {
            text_field::TextField::singleline(&format!("{id}Min"), &mut edits[0]).hint(tr("from")).width(90.0).show(ui);
            ui.label(tr("–"));
            text_field::TextField::singleline(&format!("{id}Max"), &mut edits[1]).hint(tr("to")).width(90.0).show(ui);
        });
    });
}

fn rating_row(ui: &mut egui::Ui, id: &str, p: &mut lcc_catalog::advanced_search::PropertiesCategory) {
    dialog_frame::form_row(ui, tr("Rating"), |ui| {
        ui.push_id(id, |ui| {
            ui.horizontal(|ui| {
                let mut on = p.rating.is_some();
                if dialog_frame::checkbox(ui, &mut on, tr("Rated")).changed() {
                    p.rating = if on { Some(3) } else { None };
                }
                if p.rating.is_some() {
                    let mut r = p.rating.unwrap_or(3);
                    if ui.add(egui::Slider::new(&mut r, 0..=5)).changed() {
                        p.rating = Some(r);
                    }
                    ui.radio_value(&mut p.rating_op, lcc_catalog::RatingOp::AtLeast, tr("at least"));
                    ui.radio_value(&mut p.rating_op, lcc_catalog::RatingOp::Exactly, tr("exactly"));
                    ui.radio_value(&mut p.rating_op, lcc_catalog::RatingOp::AtMost, tr("at most"));
                }
            });
        });
    });
}

fn gps_row(ui: &mut egui::Ui, id: &str, l: &mut lcc_catalog::advanced_search::LocationCategory) {
    dialog_frame::form_row(ui, tr("GPS coordinates"), |ui| {
        ui.push_id(id, |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut l.has_gps, None, tr("Any"));
                ui.radio_value(&mut l.has_gps, Some(true), tr("Has GPS"));
                ui.radio_value(&mut l.has_gps, Some(false), tr("No GPS"));
            });
        });
    });
}

/// The month names the Capture month list shows, January first.
const MONTH_NAMES: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// A numbered choice (a month, a day of the month) as a combo box: `any` clears it, `names[n - 1]` names `n`.
fn number_choice(ui: &mut egui::Ui, id: &str, label: &str, value: &mut Option<u8>, any: &str, names: &[&str]) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        let name = |n: u8| usize::from(n).checked_sub(1).and_then(|i| names.get(i)).copied();
        let shown = value.and_then(name).unwrap_or_else(|| tr(any));
        egui::ComboBox::from_id_salt(id).width(180.0).selected_text(shown).show_ui(ui, |ui| {
            ui.pick_value(value, None, tr(any));
            for (n, l) in (1u8..).zip(names) {
                ui.pick_value(value, Some(n), *l);
            }
        });
    });
}

/// Whether the flash fired: any, fired or did not fire.
fn flash_row(ui: &mut egui::Ui, id: &str, value: &mut Option<bool>) {
    dialog_frame::form_row(ui, tr("Flash"), |ui| {
        ui.horizontal(|ui| {
            for (v, l, n) in [(None, "Any", "any"), (Some(true), "Fired", "fired"), (Some(false), "Did not fire", "notFired")] {
                let r = ui.radio_value(value, v, tr(l));
                crate::widgets::register(ui.ctx(), format!("field:{id}:{n}"), r.rect);
            }
        });
    });
}

/// A choice drawn as a combo box of `(stored value, shown label)` pairs; the `None` row clears
/// the choice.
fn choice(ui: &mut egui::Ui, id: &str, label: &str, value: &mut Option<String>, options: &[(Option<&'static str>, &'static str)]) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        let shown = value
            .as_deref()
            .and_then(|v| options.iter().find(|(k, _)| Some(v) == *k).map(|(_, l)| tr(l)))
            .unwrap_or_else(|| options.first().map(|(_, l)| tr(l)).unwrap_or(""));
        egui::ComboBox::from_id_salt(id).width(180.0).selected_text(shown).show_ui(ui, |ui| {
            for (k, l) in options {
                ui.pick_value(value, k.map(str::to_string), tr(l));
            }
        });
    });
}

fn album_row(ui: &mut egui::Ui, album: &mut Option<u64>, app: &LccApp, sfx: &str) {
    let mut albums: Vec<(String, u64)> = app.session.catalog.albums().filter(|a| !a.folder).map(|a| (a.name.clone(), a.id.0)).collect();
    albums.sort_by_key(|a| a.0.to_lowercase());
    dialog_frame::form_row(ui, tr("Collection"), |ui| {
        let shown =
            album.and_then(|id| albums.iter().find(|(_, a)| *a == id).map(|(n, _)| n.clone())).unwrap_or_else(|| tr("Any collection").to_string());
        egui::ComboBox::from_id_salt(format!("field:asAlbum{sfx}")).width(220.0).selected_text(shown).show_ui(ui, |ui| {
            ui.pick_value(album, None, tr("Any collection"));
            for (name, id) in &albums {
                ui.pick_value(album, Some(*id), name.clone());
            }
        });
    });
}

/// What the library holds, for the panel's lists (issue #1135): each list's values once (the first spelling of a
/// name kept), sorted. Read again only when the catalog changed ([`choices`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choices {
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
    pub formats: Vec<String>,
    pub keywords: Vec<String>,
    pub people: Vec<String>,
}

impl Choices {
    /// The values of the library's photos.
    pub fn of(catalog: &lcc_catalog::Catalog) -> Self {
        let fields = ["camera", "lens", "format", "keyword", "person"];
        let mut seen: [std::collections::BTreeMap<String, String>; 5] = Default::default();
        for p in catalog.photos().filter(|p| p.in_library()) {
            for (field, set) in fields.iter().zip(seen.iter_mut()) {
                for v in lcc_catalog::facets::values(p, catalog, field) {
                    set.entry(v.to_lowercase()).or_insert(v);
                }
            }
        }
        let [cameras, lenses, formats, keywords, people] = seen.map(|m| m.into_values().collect::<Vec<_>>());
        Choices { cameras, lenses, formats, keywords, people }
    }
}

/// The library's [`Choices`], kept until the catalog changes.
pub fn choices(app: &mut LccApp) -> std::sync::Arc<Choices> {
    let revision = app.session.catalog.revision;
    if let Some((r, c)) = &app.caches.search_choices
        && *r == revision
    {
        return c.clone();
    }
    let c = std::sync::Arc::new(Choices::of(&app.session.catalog));
    app.caches.search_choices = Some((revision, c.clone()));
    c
}

/// A value as a list shows it: a keyword's levels apart.
fn shown_value(v: &str) -> String {
    v.replace('|', " › ")
}

/// A list picked from the library's values (issue #1135): "Any" until something is ticked; the popup narrows as
/// you type. A ticked value the library no longer has stays listed, so it can be unticked.
fn pick_row(ui: &mut egui::Ui, id: &str, label: &str, chosen: &mut Vec<String>, values: &[String]) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        let shown = match chosen.as_slice() {
            [] => tr("Any").to_string(),
            [one] => shown_value(one),
            many => crate::i18n::tr_format!("{} chosen", many.len()).to_string(),
        };
        let r = egui::ComboBox::from_id_salt(id)
            .width(220.0)
            .selected_text(shown)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                crate::popup_typeahead::stays_open(ui);
                let key = egui::Id::new((id, "narrow"));
                let mut narrow: String = ui.data(|d| d.get_temp(key)).unwrap_or_default();
                ui.horizontal(|ui| {
                    text_field::TextField::singleline(&format!("{id}:narrow"), &mut narrow).hint(tr("Type to narrow the list")).width(180.0).show(ui);
                    let clear = ui.add_enabled(!chosen.is_empty(), egui::Button::new(tr("Clear")));
                    crate::widgets::register(ui.ctx(), format!("{id}:clear"), clear.rect);
                    if clear.clicked() {
                        chosen.clear();
                    }
                });
                ui.data_mut(|d| d.insert_temp(key, narrow.clone()));
                let narrow = narrow.trim().to_lowercase();
                let mut listed: Vec<String> = chosen.iter().filter(|c| !values.iter().any(|v| v.eq_ignore_ascii_case(c))).cloned().collect();
                listed.extend(values.iter().cloned());
                listed.retain(|v| narrow.is_empty() || shown_value(v).to_lowercase().contains(&narrow));
                if listed.is_empty() {
                    ui.label(RichText::new(tr("Nothing in the library matches")).weak());
                }
                let row = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().max_height(280.0).show_rows(ui, row, listed.len(), |ui, rows| {
                    for v in listed.get(rows).unwrap_or_default() {
                        let mut on = chosen.iter().any(|c| c.eq_ignore_ascii_case(v));
                        let r = ui.checkbox(&mut on, shown_value(v));
                        crate::widgets::register(ui.ctx(), format!("{id}:{v}"), r.rect);
                        if r.changed() {
                            if on {
                                chosen.push(v.clone());
                            } else {
                                chosen.retain(|c| !c.eq_ignore_ascii_case(v));
                            }
                        }
                    }
                });
            });
        crate::widgets::register(ui.ctx(), id, r.response.rect);
    });
}

/// A yes/no condition on its own row.
fn check_row(ui: &mut egui::Ui, id: &str, label: &str, value: &mut bool) {
    dialog_frame::form_row(ui, "", |ui| {
        let r = ui.checkbox(value, tr(label));
        crate::widgets::register(ui.ctx(), id, r.rect);
    });
}

/// How a category's list condition combines: `any` (at least one) or `all` (every one).
fn op_row(ui: &mut egui::Ui, id: &str, label: &str, value: &mut lcc_catalog::MatchOp) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        ui.push_id(id, |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(value, lcc_catalog::MatchOp::Any, tr("any of"));
                ui.radio_value(value, lcc_catalog::MatchOp::All, tr("all of"));
            });
        });
    });
}

/// A condition the catalog cannot support yet: present, with its input greyed out.
fn unsupported_row(ui: &mut egui::Ui, label: &str) {
    dialog_frame::form_row(ui, tr(label), |ui| {
        ui.label(RichText::new(tr("not supported yet")).weak());
    });
}

#[cfg(test)]
mod section_tests {
    use super::*;

    /// Draws one category, either directly or inside a scroll area (the two layouts the dialog
    /// body switches between), and reports whether its content was shown.
    fn frame(ctx: &egui::Context, scrolled: bool, value: &mut Option<u8>) -> bool {
        let mut shown = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut draw = |ui: &mut egui::Ui| section(ui, "asTest", "Test", value, |_, _| shown = true);
            if scrolled {
                egui::ScrollArea::vertical().id_salt("body").show(ui, |ui| draw(ui));
            } else {
                ui.scope(|ui| draw(ui));
            }
        });
        out.textures_delta.clear();
        shown
    }

    #[test]
    fn collapsed_section_stays_collapsed_across_layout_switches() {
        let ctx = egui::Context::default();
        let mut value = None;
        assert!(!frame(&ctx, false, &mut value), "a missing category starts collapsed");
        set_section_open(&ctx, "asTest", true);
        assert!(frame(&ctx, false, &mut value), "expanding shows the category");
        assert!(value.is_some(), "the category exists once expanded");
        // the user collapses it; the body then flips between a scope and a scroll area
        set_section_open(&ctx, "asTest", false);
        for scrolled in [true, false, true, false] {
            assert!(!frame(&ctx, scrolled, &mut value), "a collapsed category reopened after a layout switch");
        }
        set_section_open(&ctx, "asTest", true);
        assert!(frame(&ctx, true, &mut value), "re-expanding still works");
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    use crate::headless::Headless;
    use crate::{LccApp, Services};
    use lcc_catalog::advanced_search::{GroupsMatch, SearchMatch};
    use serde_json::json;
    use std::time::Duration;

    /// Issue #1135: each further group of the draft is read like the first (its typed numbers and lists), and a
    /// problem in one names its group.
    #[test]
    fn the_draft_reads_every_search_group() {
        let mut search = Search::default();
        search.query.mode = SearchMatch::Any;
        search.query.groups_match = GroupsMatch::Any;
        search.num.iso = ["100".into(), "800".into()];
        let mut g = GroupDraft::default();
        g.query.mode = SearchMatch::NotAll;
        g.query.faces = Some(Default::default());
        g.query.faces.as_mut().unwrap().people = vec!["Ann".into(), "Bo".into()];
        search.groups.push(g);
        let q = draft_query(&search).unwrap();
        assert_eq!((q.mode, q.groups_match, q.groups.len()), (SearchMatch::Any, GroupsMatch::Any, 1));
        assert_eq!(q.photograph.as_ref().unwrap().iso.max, Some(800.0));
        assert_eq!(q.groups[0].mode, SearchMatch::NotAll);
        assert_eq!(q.groups[0].faces.as_ref().unwrap().people, ["Ann", "Bo"]);
        search.groups[0].num.width = ["9".into(), "x".into()];
        let e = draft_query(&search).unwrap_err();
        assert!(e.contains('2'), "the group is named: {e}");
    }

    /// Dates, file size and exposure bias are typed as text and read at Search: a negative bias is fine, a date the
    /// rules can't read is an error naming the field.
    #[test]
    fn the_draft_reads_dates_file_size_and_exposure_bias() {
        let mut search = Search::default();
        search.num.captured = ["2026-05".into(), String::new()];
        search.num.edited = [String::new(), " 2026 ".into()];
        search.num.file_size = ["10".into(), "50".into()];
        search.num.exposure_bias = ["-1".into(), "-0.3".into()];
        search.query.dates = Some(lcc_catalog::advanced_search::DatesCategory { month: Some(5), ..Default::default() });
        let q = draft_query(&search).unwrap();
        let dates = q.dates.as_ref().unwrap();
        assert_eq!((dates.captured.from.as_deref(), dates.captured.to.as_deref()), (Some("2026-05"), None));
        assert_eq!(dates.edited.to.as_deref(), Some("2026"));
        assert_eq!(dates.month, Some(5));
        assert_eq!(q.properties.as_ref().unwrap().file_size_mb.max, Some(50.0));
        assert_eq!(q.photograph.as_ref().unwrap().exposure_bias.min, Some(-1.0));
        search.num.imported = ["last spring".into(), String::new()];
        let e = draft_query(&search).unwrap_err();
        assert!(e.contains("last spring"), "{e}");
    }

    /// The panel adds a group, takes a second group's match, removes the group and resets, by its buttons; Search
    /// runs the query with its groups.
    #[test]
    fn the_panel_adds_and_removes_search_groups() {
        const T: Duration = Duration::from_secs(20);
        let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
        h.settle(Duration::from_secs(60));
        let ok = |h: &mut Headless, method: &str, params: serde_json::Value| {
            let r = h.request(method, params, T);
            assert_eq!(r["ok"], true, "{method}: {r}");
            h.settle(Duration::from_secs(60));
        };
        // a widget below the fold is scrolled to first, clear of the panel's button row (the pointer rests on the
        // panel after a click)
        let click = |h: &mut Headless, id: &str| {
            let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
            for _ in 0..20 {
                let clear = match (rect(h, id), rect(h, "button:dialogOk")) {
                    (Some(r), Some(ok)) => r.min.y > 0.0 && r.max.y + 8.0 < ok.min.y,
                    _ => false,
                };
                if clear {
                    let r = h.request("ui.clickWidget", json!({"id": id}), T);
                    assert_eq!(r["ok"], true, "{id}: {r}");
                    h.settle(Duration::from_secs(60));
                    return;
                }
                h.request("ui.scroll", json!({"dy": -200.0}), T);
                h.settle(Duration::from_secs(60));
            }
            panic!("{id} never scrolled into view");
        };
        let draft = |h: &Headless| match &h.app.ui.dialog {
            Some(crate::state::Dialog::AdvancedSearch { search }) => search.clone(),
            other => panic!("the Advanced Search panel should be open, not {other:?}"),
        };
        ok(&mut h, "engine.execute", json!({"command": "dialog.advancedSearch"}));
        ok(&mut h, "ui.clickWidget", json!({"id": "button:asAddGroup"}));
        ok(&mut h, "ui.clickWidget", json!({"id": "button:asAddGroup"}));
        assert_eq!(draft(&h).groups.len(), 2);
        assert!(h.app.widgets.iter().any(|(w, _)| w == "field:asGroupsMatch:any"), "how the groups combine is offered");
        click(&mut h, "field:asGroupsMatch:any");
        assert_eq!(draft(&h).query.groups_match, GroupsMatch::Any);
        click(&mut h, "button:asRemoveGroup:0");
        assert_eq!(draft(&h).groups.len(), 1);
        // a second group asking for videos, any group: Search shows the matches
        if let Some(crate::state::Dialog::AdvancedSearch { search }) = &mut h.app.ui.dialog {
            search.query.photograph =
                Some(lcc_catalog::advanced_search::PhotographCategory { camera: "no such camera".into(), ..Default::default() });
            search.groups[0].query.mode = SearchMatch::None;
            search.groups[0].query.file = Some(lcc_catalog::advanced_search::FileCategory { name: "no such file".into(), ..Default::default() });
        }
        let all = h.app.session.visible().len();
        assert!(all > 0);
        ok(&mut h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
        assert!(h.app.ui.dialog.is_none(), "Search closes the panel");
        assert_eq!(h.app.session.visible().len(), all, "every photo has no such file name, so the second group matches it");
        ok(&mut h, "engine.execute", json!({"command": "dialog.advancedSearch"}));
        ok(&mut h, "ui.clickWidget", json!({"id": "button:asAddGroup"}));
        ok(&mut h, "ui.clickWidget", json!({"id": "button:asReset"}));
        assert_eq!(draft(&h), Search::default());
    }

    /// Issue #1135 phase 2: the lists hold what the library has, once each; picking a camera from its list and
    /// Search shows that camera's photos; "Without a camera" adds the photos with none.
    #[test]
    fn a_camera_picked_from_the_librarys_list_narrows_the_grid() {
        const T: Duration = Duration::from_secs(20);
        let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
        h.settle(Duration::from_secs(60));
        let choices = Choices::of(&h.app.session.catalog);
        let camera = choices.cameras.first().cloned().expect("the demo library records cameras");
        let lower: Vec<String> = choices.cameras.iter().map(|c| c.to_lowercase()).collect();
        assert!(lower.windows(2).all(|w| w[0] < w[1]), "each camera once, sorted: {:?}", choices.cameras);
        let cat = &h.app.session.catalog;
        let with = cat.photos().filter(|p| p.in_library() && p.meta.camera.trim().eq_ignore_ascii_case(&camera)).count();
        let without = cat.photos().filter(|p| p.in_library() && p.meta.camera.trim().is_empty()).count();
        let ok = |h: &mut Headless, method: &str, params: serde_json::Value| {
            let r = h.request(method, params, T);
            assert_eq!(r["ok"], true, "{method}: {r}");
            h.settle(Duration::from_secs(60));
        };
        ok(&mut h, "engine.execute", json!({"command": "dialog.advancedSearch"}));
        if let Some(crate::state::Dialog::AdvancedSearch { search }) = &mut h.app.ui.dialog {
            search.query.photograph = Some(Default::default());
        }
        set_section_open(&h.view.ctx, "asPhoto", true);
        h.settle(Duration::from_secs(60));
        ok(&mut h, "ui.clickWidget", json!({"id": "field:asCameras"}));
        ok(&mut h, "ui.clickWidget", json!({"id": format!("field:asCameras:{camera}")}));
        let picked = match &h.app.ui.dialog {
            Some(crate::state::Dialog::AdvancedSearch { search }) => search.query.photograph.as_ref().map(|p| p.cameras.clone()),
            _ => None,
        };
        assert_eq!(picked, Some(vec![camera.clone()]), "the tick picks it, and the list stays open for more");
        let q = match &h.app.ui.dialog {
            Some(crate::state::Dialog::AdvancedSearch { search }) => draft_query(search).unwrap(),
            _ => panic!("the panel closed"),
        };
        ok(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "all"}}));
        let r = h.request("engine.execute", json!({"command": "library.advancedSearch", "params": {"query": q}}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.session.visible().len(), with, "{r}");
        let mut q = q;
        q.photograph.as_mut().unwrap().no_camera = true;
        let r = h.request("engine.execute", json!({"command": "library.advancedSearch", "params": {"query": q}}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.session.visible().len(), with + without, "{r}");
    }
}
