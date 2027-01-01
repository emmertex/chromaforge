//! People: the faces of the library in the three categories the view sorts them into (issue #1050), picked in the row
//! over it:
//!
//! - **Unknown**: the raw detected faces nobody has named and no name is suggested for, as cropped pictures, to be
//!   named a group at a time (`unnamed.rs`) or ignored.
//! - **Suggested**: the unnamed faces recognition has matched to a person, the faces waiting under that person's own
//!   heading, to be confirmed, rejected or ignored person by person (`suggested.rs`).
//! - **Confirmed**: the people the library knows, a card per person named on faces (read from XMP): a close-up of their
//!   face and how many photos they are in (a small number on the picture). A click opens that person's page
//!   (`person.rs`): only their cropped faces, and the faces that look like them.
//!
//! The thumbnail-size slider in the bottom bar sizes the faces here too (with its own smaller and larger limits), and
//! every face is cut from the same kind of box (the detector's, once the scan has looked at it), so faces are shown
//! equally close. Only the rows on screen ask for a face render (the engine caches them, memory and disk).

use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use std::ops::Range;
use std::sync::Arc;

use egui::{Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use lcc_catalog::Person;
use serde_json::json;

use crate::LccApp;
use crate::state::PeopleCategory;
use crate::theme::Tokens;
use crate::widgets::register;

use super::unnamed::{SuggestionGroup, Unnamed, UnnamedFace};

const GAP: f32 = 14.0;
pub(super) const PAD: f32 = 20.0;
const HEADER_H: f32 = 44.0;
/// The row of categories over the view.
const CATEGORY_H: f32 = 40.0;
/// The name under a card's picture.
const NAME_H: f32 = 26.0;
/// A category's heading: its title and count, the line under them, and the buttons beside them.
pub(super) const SECTION_H: f32 = 70.0;
/// The search box at the right of the header (points wide).
const SEARCH_W: f32 = 240.0;

/// `thumb` (the thumbnail slider, 90 to 480) as a position between `low` and `high`.
fn between(thumb: f32, low: f32, high: f32) -> f32 {
    let f = (thumb - 90.0) / (480.0 - 90.0);
    low + if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.4 } * (high - low)
}

/// A person card's face picture (points) for the thumbnail slider's value.
pub fn card_edge(thumb: f32) -> f32 {
    between(thumb, 84.0, 260.0)
}

/// A face tile's picture (points), for the faces no one is named, a person's page and the suggestions.
pub fn tile_edge(thumb: f32) -> f32 {
    between(thumb, 56.0, 180.0)
}

/// How many `edge`-wide cells (with the gap between them) fit across `width`.
pub(super) fn columns(width: f32, edge: f32) -> usize {
    (((width - PAD * 2.0 + GAP) / (edge + GAP)).floor() as usize).max(1)
}

pub(super) const TILE_GAP: f32 = GAP;

/// `text` shortened with "…" until it is no wider than `max_w` in `font` (measured, not guessed).
pub(super) fn fit(painter: &egui::Painter, text: &str, font: egui::FontId, max_w: f32) -> String {
    let width = |s: &str| painter.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    (1..chars.len())
        .rev()
        .map(|n| chars.get(..n).unwrap_or_default().iter().collect::<String>() + "…")
        .find(|s| width(s) <= max_w)
        .unwrap_or_else(|| "…".to_string())
}

/// The People view: its categories' picker, then whichever category is on screen (issue #1050).
pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    if let Some(name) = app.ui.person_page.clone() {
        return super::person::show(app, ui, &name);
    }
    category_header(app, ui);
    match app.ui.people_category {
        PeopleCategory::Unknown => unknown(app, ui),
        PeopleCategory::Suggested => super::suggested::show(app, ui),
        PeopleCategory::Confirmed => confirmed(app, ui),
    }
}

/// The categories' picker over the view: the three of them, how many faces each holds, and which is on screen. A click
/// shows that category (each a `button:peopleCategory-<id>`).
fn category_header(app: &mut LccApp, ui: &mut egui::Ui) {
    let people = app.caches.people(&app.session.catalog, &app.session.people_filter());
    let list = super::unnamed::faces(app, ui.input(|i| i.time));
    // the engine is still judging the library's faces for suggestions: keep asking, so they fill in while the view is
    // open rather than waiting for the next catalog change
    super::unnamed::keep_scanning(ui, &list);
    let counts = category_counts_of(&list, &app.ui.rejected_suggestions, &app.ui.confirmed_suggestions, people.len());
    let labels: Vec<(String, String)> =
        [(PeopleCategory::Unknown, counts[0]), (PeopleCategory::Suggested, counts[1]), (PeopleCategory::Confirmed, counts[2])]
            .into_iter()
            .map(|(category, count)| (format!("{} ({count})", crate::i18n::tr(category.title())), category.id().to_string()))
            .collect();
    let items: Vec<(&str, &str)> = labels.iter().map(|(label, key)| (label.as_str(), key.as_str())).collect();
    let active = Some(match app.ui.people_category {
        PeopleCategory::Unknown => 0,
        PeopleCategory::Suggested => 1,
        PeopleCategory::Confirmed => 2,
    });
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), CATEGORY_H), Sense::hover());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(row.shrink2(vec2(PAD, 6.0))));
    if let Some(i) = crate::widgets::segmented(&mut child, "peopleCategory", &items, active, 3) {
        if let Some(category) = [PeopleCategory::Unknown, PeopleCategory::Suggested, PeopleCategory::Confirmed].into_iter().nth(i.min(2)) {
            app.ui.people_category = category;
        }
        app.ui.person_page = None;
    }
}

/// The three categories' counts, for the picker: the unknown faces, the suggested faces (not the people they suggest),
/// and the people named (a person is one card in Confirmed, however many photos they are in).
pub fn category_counts(faces: &CategoryFaces, people: usize) -> [usize; 3] {
    [faces.unknown.len(), faces.suggested_faces().count(), people]
}

/// The unnamed faces of each category (issue #1050): one listing (`faces.unnamed {bySuggestion: true}`) split by what
/// the named faces suggest for each face, with the session's own decisions applied on top, so a confirmation or a
/// rejection shows at once rather than when the engine's next answer arrives. The Suggested faces are the listing's
/// `groups`, which hold every suggestion in the library (within the sidebar's filter), not only the listed page's
/// (issue #1365); Unknown is the listed page, since that is what it can show at a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CategoryFaces {
    /// Faces with no name and no suggestion.
    pub unknown: Vec<UnnamedFace>,
    /// The suggested faces under the person suggested, the most faces first.
    pub suggested: Vec<SuggestionGroup>,
    /// The listing itself (how many unnamed faces there are, and whether recognition is on).
    pub list: Arc<Unnamed>,
}

impl CategoryFaces {
    /// Every suggested face, groups in order.
    pub fn suggested_faces(&self) -> impl Iterator<Item = &UnnamedFace> {
        self.suggested.iter().flat_map(|g| g.faces.iter())
    }
}

/// Split a `faces.unnamed {bySuggestion: true}` answer into the categories: a face confirmed in this session is named
/// now and gone from it, and a face whose suggestion was rejected is unknown again.
pub fn category_faces(
    list: &Unnamed,
    rejected: &std::collections::HashSet<(u64, usize)>,
    confirmed: &std::collections::HashSet<(u64, usize)>,
) -> CategoryFaces {
    // the session's decisions over one of the engine's groups: what is left, and whether anything is
    let decided = |g: &SuggestionGroup| -> Vec<UnnamedFace> {
        g.faces.iter().filter(|f| !confirmed.contains(&(f.photo, f.index)) && !rejected.contains(&(f.photo, f.index))).cloned().collect()
    };
    let mut suggested: Vec<SuggestionGroup> = Vec::new();
    if list.groups.is_empty() {
        // a listing asked for without `bySuggestion` has no groups: its own faces are all it can offer
        for face in &list.faces {
            let key = (face.photo, face.index);
            if confirmed.contains(&key) {
                continue;
            }
            let name = face.suggestion.as_deref().map(str::trim).filter(|n| !n.is_empty()).filter(|_| !rejected.contains(&key));
            let Some(name) = name else { continue };
            match suggested.iter_mut().find(|g| g.name.eq_ignore_ascii_case(name)) {
                Some(group) => {
                    group.faces.push(face.clone());
                    group.total = group.faces.len();
                }
                None => suggested.push(SuggestionGroup { name: name.to_string(), total: 1, faces: vec![face.clone()] }),
            }
        }
    } else {
        // every suggestion the library has within the filter, not only the faces on the listed page (issue #1365)
        suggested = list
            .groups
            .iter()
            .filter_map(|g| {
                let faces = decided(g);
                (!faces.is_empty()).then(|| SuggestionGroup { name: g.name.clone(), total: faces.len(), faces })
            })
            .collect();
    }
    let unknown = unknown_faces(list, rejected, confirmed);
    // the most suggested faces first, then by name, as the engine orders the groups (a listing cached before a decision
    // must not move about)
    suggested.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| lcc_catalog::names::name_order(&a.name, &b.name)));
    CategoryFaces { unknown, suggested, list: Arc::new(list.clone()) }
}

/// The Unknown faces of a listing: the listed faces no person is suggested for, or whose suggestion was rejected, with
/// this session's decisions applied, so a face confirmed in the session is not one of them any more.
pub fn unknown_faces(
    list: &Unnamed,
    rejected: &std::collections::HashSet<(u64, usize)>,
    confirmed: &std::collections::HashSet<(u64, usize)>,
) -> Vec<UnnamedFace> {
    list.faces.iter().filter(|f| !confirmed.contains(&(f.photo, f.index)) && !is_suggested(f, rejected)).cloned().collect()
}

/// The counts the categories' picker shows, worked out from the listing alone: the picker shows them every frame, and
/// the Suggested category holds every suggestion the library has within the filter (issue #1365), so they are counted
/// rather than split into the faces themselves.
pub fn category_counts_of(
    list: &Unnamed,
    rejected: &std::collections::HashSet<(u64, usize)>,
    confirmed: &std::collections::HashSet<(u64, usize)>,
    people: usize,
) -> [usize; 3] {
    let named = |f: &&UnnamedFace| confirmed.contains(&(f.photo, f.index));
    let suggested = if list.groups.is_empty() {
        // a listing asked for without `bySuggestion`: its own faces, less those already named in the session
        list.faces.iter().filter(|f| !named(f) && is_suggested(f, rejected)).count()
    } else {
        // the engine's groups hold every suggestion, already without what the session decided about
        list.groups.iter().flat_map(|g| g.faces.iter()).filter(|f| !named(f) && !rejected.contains(&(f.photo, f.index))).count()
    };
    // a rejected face is not gone: it is back in Unknown, with no name suggested for it
    let unknown = list.faces.iter().filter(|f| !named(f) && !is_suggested(f, rejected)).count();
    [unknown, suggested, people]
}

/// Whether a listed face is under some person in Suggested: it carries a suggestion and the user has not rejected that
/// person for it.
fn is_suggested(face: &UnnamedFace, rejected: &std::collections::HashSet<(u64, usize)>) -> bool {
    let key = (face.photo, face.index);
    face.suggestion.as_deref().map(str::trim).is_some_and(|n| !n.is_empty()) && !rejected.contains(&key)
}

/// Consecutive look-alike groups in the listed order. Faces with no embedding/group remain their own singleton, and
/// filtering Suggested faces out of the list cannot pull separate clusters together.
pub fn unknown_clusters(faces: &[UnnamedFace]) -> Vec<Range<usize>> {
    let mut clusters = Vec::new();
    let mut start = 0;
    while start < faces.len() {
        let group = faces.get(start).and_then(|face| face.group);
        let mut end = start + 1;
        if let Some(group) = group {
            while faces.get(end).is_some_and(|face| face.group == Some(group)) {
                end += 1;
            }
        }
        clusters.push(start..end);
        start = end;
    }
    clusters
}

/// The view's categories now: the unnamed faces (asked for again only when they change) split up.
pub fn categories(app: &mut LccApp, now: f64) -> CategoryFaces {
    let list = super::unnamed::faces(app, now);
    category_faces(&list, &app.ui.rejected_suggestions, &app.ui.confirmed_suggestions)
}

/// A category's heading: its title and how many faces it holds, a line saying what it is for (or why it has none), and
/// a button at the right when it offers one.
pub(super) struct Heading<'a> {
    pub title: &'a str,
    pub count: usize,
    /// The line under the title.
    pub note: String,
    /// The button at the right of the heading: (label, widget id).
    pub action: Option<(String, String)>,
}

/// The width of a heading's button.
pub(super) const HEADING_BUTTON_W: f32 = 130.0;

/// Draws `h` at the top of a row `SECTION_H` tall: the title and, right of it, the button, on one line, with the count to
/// the button's left and the note under the title. `Some(id)` of the button when it was clicked.
pub(super) fn heading(ui: &mut egui::Ui, r: Rect, h: &Heading<'_>) -> Option<String> {
    let t = Tokens::get(ui.ctx());
    let at = pos2(r.left() + PAD, r.top() + 22.0);
    let right = r.right() - PAD;
    // the count stays clear of the button
    let count_x = if h.action.is_some() { right - HEADING_BUTTON_W - 12.0 } else { right };
    let p = ui.painter();
    p.text(at, Align2::LEFT_CENTER, crate::i18n::tr(h.title), t.semibold(15.0), t.text);
    p.text(pos2(count_x, at.y), Align2::RIGHT_CENTER, h.count.to_string(), t.font(13.0), t.text_dim);
    p.text(pos2(at.x, at.y + 24.0), Align2::LEFT_CENTER, &h.note, t.font(12.0), t.text_dim);
    let (label, id) = h.action.as_ref()?;
    let br = Rect::from_min_size(pos2(right - HEADING_BUTTON_W, at.y - 11.0), vec2(HEADING_BUTTON_W, 22.0));
    let b = ui.put(br, egui::Button::new(label.clone()));
    register(ui.ctx(), id.clone(), b.rect);
    b.clicked().then(|| id.clone())
}

/// The space a category's heading takes (`SECTION_H`).
pub(super) fn heading_row(ui: &mut egui::Ui) -> Rect {
    ui.allocate_exact_size(vec2(ui.available_width(), SECTION_H), Sense::hover()).0
}

/// A section contains one similarity group, or the faces without a displayed match. Indices refer to
/// the original Unknown list so tile selection and Shift-click continue to use the category's ordering.
#[derive(Debug, PartialEq, Eq)]
struct UnknownSection {
    grouped: bool,
    indices: Vec<usize>,
}

fn unknown_sections(faces: &[UnnamedFace]) -> Vec<UnknownSection> {
    let mut sections: Vec<UnknownSection> = Vec::new();
    for range in unknown_clusters(faces) {
        if faces.get(range.start).is_some_and(|face| face.group.is_some()) {
            sections.push(UnknownSection { grouped: true, indices: range.collect() });
        } else if let Some(last) = sections.last_mut().filter(|section| !section.grouped) {
            last.indices.extend(range);
        } else {
            sections.push(UnknownSection { grouped: false, indices: range.collect() });
        }
    }
    sections
}

/// Draw each similarity group as its own section, like the Suggested category. Only tiles in the
/// viewport request previews; unmatched and not-yet-embedded faces appear in a separate section.
pub(super) fn clustered_face_grid(app: &mut LccApp, ui: &mut egui::Ui, visible: &[UnnamedFace], viewport: egui::Rect, ppp: f32) {
    let sections = unknown_sections(visible);
    let tile = tile_edge(app.ui.thumb_size);
    let width = ui.available_width();
    let cols = columns(width, tile);
    let step = tile + GAP;
    let mut tops = Vec::with_capacity(sections.len());
    let mut height = 0.0;
    for section in &sections {
        tops.push(height);
        height += SECTION_H + section.indices.len().div_ceil(cols) as f32 * step + PAD;
    }
    let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let mut shown = 0usize;
    let mut group_number = 0usize;
    for (number, section) in sections.iter().enumerate() {
        if section.grouped {
            group_number += 1;
        }
        let top = tops.get(number).copied().unwrap_or_default();
        let rows = section.indices.len().div_ceil(cols);
        if top + SECTION_H + rows as f32 * step + PAD < viewport.top() || top > viewport.bottom() {
            continue;
        }
        let keys = if section.grouped {
            section.indices.first().and_then(|i| visible.get(*i)).map(|face| super::unnamed::group_keys(app, visible, face)).unwrap_or_default()
        } else {
            section.indices.iter().filter_map(|i| visible.get(*i)).map(|face| (face.photo, face.index)).collect()
        };
        let selected = !keys.is_empty() && keys.iter().all(|key| app.ui.unnamed_selected.contains(key));
        let title = if section.grouped {
            crate::i18n::tr_format!("Unknown group {group_number}", group_number = group_number).to_string()
        } else {
            crate::i18n::tr("Other unknown faces").to_string()
        };
        let label = crate::i18n::tr(if selected { "Deselect group" } else { "Select group" }).to_string();
        let note = if section.grouped {
            crate::i18n::tr("Review these similar faces before naming or ignoring them.").to_string()
        } else {
            crate::i18n::tr("Faces without a displayed look-alike group.").to_string()
        };
        let rect = Rect::from_min_size(pos2(area.left(), area.top() + top), vec2(width, SECTION_H));
        let action = Some((label, format!("unnamed:selectGroup:{number}")));
        if heading(ui, rect, &Heading { title: &title, count: keys.len(), note, action }).is_some() {
            for key in keys {
                if selected {
                    app.ui.unnamed_selected.remove(&key);
                } else {
                    app.ui.unnamed_selected.insert(key);
                }
            }
            app.ui.unnamed_anchor = None;
            app.ui.unnamed_focus = !selected;
        }
        let grid_top = top + SECTION_H;
        let first = ((viewport.top() - grid_top) / step).floor().max(0.0) as usize;
        let last = ((viewport.bottom() - grid_top) / step).ceil().max(0.0) as usize;
        for row in first.min(rows)..last.min(rows) {
            for col in 0..cols {
                let Some(index) = row.checked_mul(cols).and_then(|n| n.checked_add(col)).and_then(|n| section.indices.get(n)) else { break };
                let min = pos2(area.left() + PAD + col as f32 * step, area.top() + grid_top + row as f32 * step);
                super::unnamed::tile_at(app, ui, visible, *index, Rect::from_min_size(min, vec2(tile, tile)), ppp);
                shown = shown.saturating_add(1);
            }
        }
    }
    app.renderer.want_variants(shown);
}

/// The Confirmed category: a card per named person (their face, the number of photos they are in, their name), with the
/// search box at the right of the header narrowing them by name. A click opens that person's page.
fn confirmed(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let thumb = app.ui.thumb_size;
    // what the view shows: its source (folder, collection, Missing Photos…) and the filter bar (issue #1131)
    let scope = app.session.people_filter();
    let people = app.caches.people(&app.session.catalog, &scope);
    // the search box, at the right of the header: the cards below keep only the names that hold what is typed
    // (case aside); emptied, every person is back
    let query = app.ui.people_search.trim().to_lowercase();
    let mut listed: Vec<&Person> = people.iter().filter(|p| query.is_empty() || p.name.to_lowercase().contains(&query)).collect();
    // in the order the bar's sort picker asks for (issue #1691)
    let sort = app.ui.people_sort;
    listed.sort_by(|a, b| sort.order(a, b));
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::hover());
    let search = Rect::from_min_size(pos2(head.right() - PAD - SEARCH_W, head.center().y - 13.0), vec2(SEARCH_W, 26.0));
    let title_x = head.left() + PAD;
    let title = ui.painter().text(pos2(title_x, head.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Named People"), t.semibold(15.0), t.text);
    // the person page last left (a face opened from it, or its back button): one click returns to it, as long as it
    // stays on the header's side of the search box
    if let Some(last) = app.ui.last_person.clone().filter(|n| people.iter().any(|p| &p.name == n)) {
        // its label plus the button's arrow and margins stay clear of the search box
        let room = (search.left() - 66.0 - (title.right() + 14.0)).clamp(48.0, 224.0);
        let label = fit(ui.painter(), &last, t.font(13.0), room);
        let width = ui.painter().layout_no_wrap(label.clone(), t.font(13.0), Color32::WHITE).size().x + 44.0;
        let r = Rect::from_min_size(pos2(title.right() + 14.0, head.center().y - 12.0), vec2(width, 24.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r));
        let b = crate::widgets::arrow_button(&mut child, RichText::new(label).font(t.font(13.0)), crate::icons::Icon::ChevronRight, false);
        register(ui.ctx(), "people:last", b.rect);
        if b.on_hover_text(crate::i18n::tr("Back to this person")).clicked() {
            let _ = app.run("view.person", json!({"name": last}));
        }
    }
    // how many cards the search lets through (of all of them, while it narrows them)
    let count_text = if query.is_empty() { people.len().to_string() } else { format!("{} / {}", listed.len(), people.len()) };
    let count = ui.painter().text(pos2(search.left() - 16.0, head.center().y), Align2::RIGHT_CENTER, count_text, t.font(13.0), t.text_dim);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(search));
    crate::text_field::TextField::singleline("field:peopleSearch", &mut app.ui.people_search)
        .hint(crate::i18n::tr("Search People"))
        .label(crate::i18n::tr("Search People"))
        .width(SEARCH_W - 12.0)
        .font(t.font(13.0))
        .margin(egui::Margin::symmetric(8, 4))
        .show(&mut child);
    // faces the user ignored: one click brings them all back (one undo step)
    let ignored = app.caches.ignored_faces(&app.session.catalog);
    if !ignored.is_empty() {
        let label = if ignored.len() == 1 {
            crate::i18n::tr_format!("Restore {} ignored face", ignored.len()).to_string()
        } else {
            crate::i18n::tr_format!("Restore {} ignored faces", ignored.len()).to_string()
        };
        let w = ui.painter().layout_no_wrap(label.clone(), t.font(12.5), Color32::WHITE).size().x + 20.0;
        let r = Rect::from_min_size(pos2(count.left() - 16.0 - w, head.center().y - 12.0), vec2(w, 24.0));
        let b = ui.put(r, egui::Button::new(RichText::new(label).font(t.font(12.5))));
        register(ui.ctx(), "people:restoreIgnored", b.rect);
        if b.clicked() {
            let list: Vec<serde_json::Value> = ignored.iter().map(|(photo, index)| json!({"photo": photo, "index": index})).collect();
            let _ = app.run("faces.ignore", json!({"faces": list, "ignored": false}));
        }
    }
    // until face recognition is set up: what it takes, and a button that does the next step
    super::faces::setup_banner(app, ui);
    // the filters narrowing the list (a date, a keyword…), removable here
    let chips = lcc_engine::filter_chips(&app.session.filter, &app.session.catalog);
    super::chips::show(app, ui, &chips);
    if people.is_empty() {
        // nothing to show: why, said in the UI's language
        if chips.is_empty() {
            super::empty_message(
                ui,
                ui.available_rect_before_wrap(),
                "No people yet",
                "Face names written to XMP by Lightroom and other apps show up here, and faces found in your photos can be named.",
            );
        } else {
            super::empty_message(
                ui,
                ui.available_rect_before_wrap(),
                "No named people in these photos",
                "Remove a filter above, or choose Clear all",
            );
        }
        return;
    }
    let ppp = ui.ctx().pixels_per_point();
    let active = app.session.filter.person.clone();
    let known_keys: std::collections::HashSet<String> = people.iter().map(|p| p.name.trim().to_lowercase()).collect();
    app.ui.people_confirmed_selected.retain(|k| known_keys.contains(k));
    if app.ui.people_confirmed_selected.is_empty() {
        app.ui.people_confirmed_anchor = None;
    }
    confirmed_people_bar(app, ui, &people, &listed, !chips.is_empty());
    let selecting_people = !app.ui.people_confirmed_selected.is_empty();
    let edge = card_edge(thumb);
    let mut card_hit: Option<(CardHit, usize)> = None;
    egui::ScrollArea::vertical().auto_shrink(false).show_viewport_following(ui, |ui, viewport| {
        let width = ui.available_width();
        let cols = columns(width, edge);
        let row_h = edge + NAME_H + GAP;
        let rows = listed.len().div_ceil(cols);
        let (area, _) = ui.allocate_exact_size(vec2(width, PAD + rows as f32 * row_h + PAD), Sense::hover());
        let first = ((viewport.top() - PAD) / row_h).floor().max(0.0) as usize;
        let last = ((((viewport.bottom() - PAD) / row_h).ceil().max(0.0) as usize).min(rows)).max(first.min(rows));
        let mut shown = 0;
        for row in first..last {
            for col in 0..cols {
                let i = row * cols + col;
                let Some(&person) = listed.get(i) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + GAP), PAD + row as f32 * row_h);
                let picked = app.ui.people_confirmed_selected.contains(&person.name.trim().to_lowercase());
                let selected = picked || active.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&person.name));
                let h = card(app, ui, person, Rect::from_min_size(min, vec2(edge, edge + NAME_H)), edge, ppp, selected, picked, selecting_people);
                if h != CardHit::Nothing {
                    card_hit = Some((h, i));
                }
            }
        }
        if listed.is_empty() {
            // the search box holds a name no one has
            ui.painter().text(
                pos2(area.left() + PAD, area.top() + 24.0),
                Align2::LEFT_CENTER,
                crate::i18n::tr("No people match. Clear the search box to see everyone again.").to_string(),
                t.font(13.0),
                t.text_dim,
            );
        }
        // the picture cache keeps all of them (a fixed budget would evict and re-request the same few every frame)
        app.renderer.want_variants(shown);
    });
    if let Some((hit, i)) = card_hit
        && let Some(&person) = listed.get(i)
    {
        match hit {
            CardHit::Open => {
                super::person::clear_confirmed_selection(app);
                let _ = app.run("view.person", json!({"name": person.name}));
            }
            CardHit::Select(range) => select_confirmed_person(app, &listed, i, range),
            CardHit::TrainOne => {
                super::person::run_prototype_training(
                    app,
                    ui.ctx(),
                    json!({"mode": "trainPrototypes", "people": [person.name], "recognizeAfter": true}),
                );
            }
            CardHit::MaintainOne => {
                let _ =
                    app.run("dialog.faceMaintenance", json!({"mode": "trainPrototypes", "people": [person.name], "confirmedCount": person.count}));
            }
            CardHit::Nothing => {}
        }
    }
}

#[derive(PartialEq)]
enum CardHit {
    Nothing,
    Open,
    Select(bool),
    TrainOne,
    MaintainOne,
}

/// Toggle confirmed person `i` in `listed`, or with `range` select every person from the anchor
/// through `i` (Shift-click).
pub(crate) fn select_confirmed_person(app: &mut LccApp, listed: &[&Person], i: usize, range: bool) {
    let Some(person) = listed.get(i) else { return };
    match app.ui.people_confirmed_anchor.filter(|_| range) {
        Some(a) => {
            for p in listed.get(a.min(i)..=a.max(i)).unwrap_or_default() {
                app.ui.people_confirmed_selected.insert(p.name.trim().to_lowercase());
            }
        }
        None => {
            let key = person.name.trim().to_lowercase();
            if !app.ui.people_confirmed_selected.remove(&key) {
                app.ui.people_confirmed_selected.insert(key);
            }
            app.ui.people_confirmed_anchor = Some(i);
        }
    }
}

/// Select the top `count` highest-count confirmed people (by confirmed face count, descending).
pub(crate) fn select_top_people(app: &mut LccApp, listed: &[&Person], count: usize) {
    let mut ranked: Vec<(usize, String)> = listed.iter().map(|p| (p.count, p.name.trim().to_lowercase())).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    app.ui.people_confirmed_selected.clear();
    for (_, key) in ranked.into_iter().take(count) {
        app.ui.people_confirmed_selected.insert(key);
    }
    app.ui.people_confirmed_anchor = None;
}

/// Selected people's canonical names and their combined confirmed face count.
pub(crate) fn selected_people_summary(people: &[Person], selected: &std::collections::HashSet<String>) -> (Vec<String>, usize) {
    let mut names = Vec::new();
    let mut faces = 0usize;
    for person in people {
        if selected.contains(&person.name.trim().to_lowercase()) {
            names.push(person.name.clone());
            faces = faces.saturating_add(person.count);
        }
    }
    (names, faces)
}

/// Action bar above the Confirmed people grid: multi-select helpers (Select All, Top-N highest-count),
/// live selected people & confirmed-face count indicator, one-click Train Prototypes, and Face Maintenance.
fn confirmed_people_bar(app: &mut LccApp, ui: &mut egui::Ui, people: &[Person], listed: &[&Person], has_filter: bool) {
    if listed.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let (selected_names, selected_faces) = selected_people_summary(people, &app.ui.people_confirmed_selected);
    let total_confirmed_faces: usize = listed.iter().map(|p| p.count).sum();
    ui.horizontal_wrapped(|ui| {
        ui.add_space(PAD - 4.0);
        // the cards' order (issue #1691): most photos first, by name, or the most recently photographed first
        let combo =
            crate::widgets::combo_box("people:sort").selected_text(crate::i18n::tr(app.ui.people_sort.title())).width(120.0).show_ui(ui, |ui| {
                for s in crate::state::PeopleSort::ALL {
                    let r = ui.pick_value(&mut app.ui.people_sort, s, crate::i18n::tr(s.title()));
                    register(ui.ctx(), format!("people:sort:{}", s.id()), r.rect);
                }
            });
        register(ui.ctx(), "combo:peopleSort", combo.response.rect);
        if selected_names.is_empty() {
            let text = crate::i18n::tr_format!("{count} confirmed faces ready for prototype training", count = total_confirmed_faces);
            ui.label(RichText::new(text).color(t.text_dim));
        } else {
            let text =
                crate::i18n::tr_format!("{people} people selected ({faces} confirmed faces)", people = selected_names.len(), faces = selected_faces);
            ui.label(RichText::new(text).font(t.semibold(12.5)).color(t.text));
        }
        let all_picked = listed.iter().all(|p| app.ui.people_confirmed_selected.contains(&p.name.trim().to_lowercase()));
        let all_btn = ui.add_enabled(!all_picked, egui::Button::new(crate::i18n::tr("Select All")));
        register(ui.ctx(), "people:selectAllConfirmed", all_btn.rect);
        if all_btn.clicked() {
            app.ui.people_confirmed_selected = listed.iter().map(|p| p.name.trim().to_lowercase()).collect();
            app.ui.people_confirmed_anchor = None;
        }
        let top_tip = crate::i18n::tr("Select the people with the most confirmed faces");
        for cap in [10usize, 25] {
            if listed.len() > cap {
                let top_btn = ui.button(crate::i18n::tr_format!("Top {count}", count = cap)).on_hover_text(top_tip);
                register(ui.ctx(), format!("people:selectTopConfirmed:{cap}"), top_btn.rect);
                if top_btn.clicked() {
                    select_top_people(app, listed, cap);
                }
            }
        }
        if selected_names.is_empty() {
            let all_tip = crate::i18n::tr("Train recognition prototypes from all confirmed faces in this view");
            let train_btn = ui.button(crate::i18n::tr("Train Prototypes")).on_hover_text(all_tip);
            register(ui.ctx(), "people:trainAllConfirmed", train_btn.rect);
            if train_btn.clicked() {
                let scope = if has_filter { "filter" } else { "all" };
                super::person::run_prototype_training(app, ui.ctx(), json!({"mode": "trainPrototypes", "scope": scope}));
            }
            let maint_tip = crate::i18n::tr("Open Face Maintenance to train prototypes or rebuild named faces");
            let maint_btn = ui.button(crate::i18n::tr("Face Maintenance…")).on_hover_text(maint_tip);
            register(ui.ctx(), "people:maintenanceAllConfirmed", maint_btn.rect);
            if maint_btn.clicked() {
                let _ = app.run("dialog.faceMaintenance", json!({"mode": "trainPrototypes"}));
            }
            return;
        }
        let train_tip = crate::i18n::tr("Train recognition prototypes from the selected people's confirmed faces");
        let train_btn = ui.button(crate::i18n::tr("Train Prototypes")).on_hover_text(train_tip);
        register(ui.ctx(), "people:trainSelectedConfirmed", train_btn.rect);
        let names = json!(selected_names);
        if train_btn.clicked() {
            let params = json!({"mode": "trainPrototypes", "people": names.clone(), "recognizeAfter": true});
            super::person::run_prototype_training(app, ui.ctx(), params);
        }
        let maint_tip = crate::i18n::tr("Open Face Maintenance scoped to the selected people");
        let maint_btn = ui.button(crate::i18n::tr("Face Maintenance…")).on_hover_text(maint_tip);
        register(ui.ctx(), "people:maintenanceSelectedConfirmed", maint_btn.rect);
        if maint_btn.clicked() {
            let params = json!({"mode": "trainPrototypes", "people": names, "confirmedCount": selected_faces});
            let _ = app.run("dialog.faceMaintenance", params);
        }
        let clear_btn = ui.button(crate::i18n::tr("Clear"));
        register(ui.ctx(), "people:clearConfirmedSelection", clear_btn.rect);
        if clear_btn.clicked() {
            app.ui.people_confirmed_selected.clear();
            app.ui.people_confirmed_anchor = None;
        }
    });
}

/// The Unknown category: the faces nobody has named, which no name is suggested for, as cropped pictures, to be named a
/// group at a time (`unnamed::naming_bar`) or ignored. Once recognition matches a face to someone it moves to Suggested.
fn unknown(app: &mut LccApp, ui: &mut egui::Ui) {
    let now = ui.input(|i| i.time);
    let ppp = ui.ctx().pixels_per_point();
    // until face recognition is set up: what it takes, and a button that does the next step
    super::faces::setup_banner(app, ui);
    // the filters narrowing the list (a date, a keyword…), removable here
    let chips = lcc_engine::filter_chips(&app.session.filter, &app.session.catalog);
    super::chips::show(app, ui, &chips);
    ui.horizontal(|ui| {
        ui.add_space(PAD - 4.0);
        ui.label(crate::i18n::tr("Grouping"));
        for (value, label) in [(-10, "Loose"), (0, "Balanced"), (10, "Strict")] {
            let response = ui.selectable_value(&mut app.ui.unnamed_cluster_offset, value, crate::i18n::tr(label));
            register(ui.ctx(), format!("unnamed:grouping:{value}"), response.rect);
            if response.changed() {
                super::unnamed::invalidate(app);
                app.ui.unnamed_anchor = None;
            }
        }
    });
    // what is selected below, and the box to name it with
    super::unnamed::naming_bar(app, ui);
    let list = super::unnamed::faces(app, now);
    let faces = unknown_faces(&list, &app.ui.rejected_suggestions, &app.ui.confirmed_suggestions);
    if list.total > super::unnamed::PEOPLE_FACE_LIMIT || list.offset > 0 {
        ui.horizontal_wrapped(|ui| {
            let first = if list.faces.is_empty() { 0 } else { list.offset.saturating_add(1) };
            let last = list.offset.saturating_add(list.faces.len()).min(list.total);
            ui.label(crate::i18n::tr_format!("Faces {first}–{last} of {total}", first = first, last = last, total = list.total));
            let previous = ui.add_enabled(list.offset > 0, egui::Button::new(crate::i18n::tr("Previous")));
            register(ui.ctx(), "unnamed:previousPage", previous.rect);
            let next = ui.add_enabled(last < list.total, egui::Button::new(crate::i18n::tr("Next")));
            register(ui.ctx(), "unnamed:nextPage", next.rect);
            let target = if previous.clicked() {
                Some(list.offset.saturating_sub(super::unnamed::PEOPLE_FACE_LIMIT))
            } else if next.clicked() {
                Some(list.offset.saturating_add(super::unnamed::PEOPLE_FACE_LIMIT))
            } else {
                None
            };
            if let Some(offset) = target {
                app.ui.unnamed_page_offset = offset;
                app.ui.unnamed_anchor = None;
                super::unnamed::invalidate(app);
                ui.ctx().request_repaint();
            }
        });
        ui.label(crate::i18n::tr("Groups use faces across the current library filter; selecting a group includes its faces on other pages."));
    }
    // what this category is (and why it is empty), in the UI's language
    let tr = crate::i18n::tr;
    let note = if list.clustering {
        tr("Grouping faces across the library in the background…").to_string()
    } else if !list.ready && list.faces.is_empty() {
        tr("Turn on face recognition in Settings ▸ Faces to find the faces in your photos.").to_string()
    } else if faces.is_empty() && list.total > 0 {
        tr("No face here is unknown: the rest are named or suggested as someone (see Suggested).").to_string()
    } else if faces.is_empty() {
        tr("No unknown faces. Faces found in your photos appear here until you name them.").to_string()
    } else if list.ordered {
        tr("Similar unknown faces are grouped below. Select a group, review its faces, then name or ignore them.").to_string()
    } else {
        tr("No name and no suggestion. Click faces to select them, Shift-click for a range, then type a name.").to_string()
    };
    let row = heading_row(ui);
    if faces.is_empty() {
        heading(ui, row, &Heading { title: "Unknown faces", count: 0, note, action: None });
        super::empty_message(
            ui,
            ui.available_rect_before_wrap(),
            "No unknown faces",
            "The faces recognition matches to someone wait under Suggested, and the faces of the people you have named under Confirmed.",
        );
        return;
    }
    // Select all / Select none, for the faces this category lists
    let all = faces.iter().all(|f| app.ui.unnamed_selected.contains(&(f.photo, f.index)));
    let select = crate::i18n::tr(if all { "Select none" } else { "Select all" }).to_string();
    let clicked =
        heading(ui, row, &Heading { title: "Unknown faces", count: faces.len(), note, action: Some((select, "unnamed:selectAll".to_string())) });
    if clicked.is_some() {
        let keys: Vec<(u64, usize)> = faces.iter().map(|f| (f.photo, f.index)).collect();
        if all {
            for key in &keys {
                app.ui.unnamed_selected.remove(key);
            }
        } else {
            app.ui.unnamed_selected.extend(keys);
            app.ui.unnamed_focus = true;
        }
    }
    egui::ScrollArea::vertical().auto_shrink(false).show_viewport_following(ui, |ui, viewport| {
        clustered_face_grid(app, ui, &faces, viewport, ppp);
    });
}

/// A person's number of photos as the card shows it on their picture: in full (a library from Lightroom passes 1 000
/// quickly), so no line under the name has to repeat it.
fn badge(count: usize) -> String {
    count.to_string()
}

/// A face card: a picture, the count on it, the name under it, and the context menu and click that go with it.
#[allow(clippy::too_many_arguments)]
fn face_card(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    r: Rect,
    edge: f32,
    ppp: f32,
    photo: u64,
    face_rect: lcc_geom::Rect,
    name: &str,
    count: usize,
    tooltip: String,
    id: (&'static str, egui::Id),
    selected: bool,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let mut face = Rect::from_min_size(r.min, vec2(edge, edge));
    let resp = ui.interact(r, id.1, Sense::click());
    crate::widgets::announce(&resp, name.to_string());
    register(ui.ctx(), format!("{}:{}", id.0, name), r);
    let view = app.session.face_view(lcc_catalog::PhotoId(photo), face_rect);
    // the new look: the grey of a grid cell round the face, the name under it, a white border on the open person
    let framed = super::grid_look::face_frame(app, ui, r, 4.0, selected, resp.hovered());
    if let Some(inner) = framed {
        face = inner.with_max_y(inner.top() + inner.width());
    }
    let p = ui.painter();
    if framed.is_none() {
        p.rect_filled(face, 3.0, t.canvas);
    }
    if let Some(job) = app.session.face_job(lcc_catalog::PhotoId(photo), view, (edge * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), face, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    // how many photos they are in, on the picture
    if framed.is_some() {
        let d = crate::look::Draw::of(ui);
        let y = face.bottom() - d.s.grid.step - d.s.grid.badge_h / 2.0;
        d.badge(face.right() - d.s.grid.step, y, &badge(count));
        if selected {
            super::grid_look::face_border(ui, face);
        }
    } else {
        let g = p.layout_no_wrap(badge(count), t.font(11.5), Color32::WHITE);
        let pill = Rect::from_min_size(pos2(face.right() - g.size().x - 14.0, face.bottom() - g.size().y - 11.0), g.size() + vec2(10.0, 6.0));
        p.rect_filled(pill, 4.0, Color32::from_black_alpha(175));
        p.galley(pill.min + vec2(5.0, 3.0), g, Color32::WHITE);
        if selected {
            super::grid::selection_ring(p, &t, face, lcc_engine::SelectionState::Active);
        } else if resp.hovered() {
            p.rect_stroke(face, 3.0, Stroke::new(1.0, t.text_dim), StrokeKind::Outside);
        }
    }
    // a long name must not run past the card
    let p = ui.painter();
    let shown = fit(p, name, t.semibold(13.0), edge);
    p.text(pos2(r.left() + if framed.is_some() { 6.0 } else { 2.0 }, face.bottom() + 14.0), Align2::LEFT_CENTER, shown, t.semibold(13.0), t.text);
    resp.on_hover_text(tooltip)
}

/// A person's card in the Confirmed category: their face, the number of photos they are in, their name.
/// A click opens their page (or toggles selection while multi-selecting); Ctrl/⌘-click, Shift-click, or
/// the corner tick selects people for bulk prototype training and Face Maintenance; the context menu
/// selects, trains, opens Face Maintenance, or renames them.
#[allow(clippy::too_many_arguments)]
fn card(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    person: &Person,
    r: Rect,
    edge: f32,
    ppp: f32,
    selected: bool,
    picked: bool,
    selecting: bool,
) -> CardHit {
    let t = Tokens::get(ui.ctx());
    let tooltip = crate::i18n::tr_format!("{}: show their photos", person.name);
    let resp = face_card(
        app,
        ui,
        r,
        edge,
        ppp,
        person.photo.0,
        person.face,
        &person.name,
        person.count,
        tooltip,
        ("person", egui::Id::new(("person-card", &person.name))),
        selected,
    );
    let face = Rect::from_min_size(r.min, vec2(edge, edge));
    let tick_rect = Rect::from_min_size(pos2(face.left() + 4.0, face.bottom() - 26.0), vec2(22.0, 22.0));
    let tick_resp = ui.interact(tick_rect, egui::Id::new(("person-card-tick", &person.name)), Sense::click());
    register(ui.ctx(), format!("person-card-tick:{}", person.name), tick_rect);
    let hovered = resp.hovered() || tick_resp.hovered();
    if hovered || picked || selecting {
        let p = ui.painter();
        let c = tick_rect.center();
        let fill = if picked { t.accent } else { Color32::from_rgba_unmultiplied(30, 30, 30, 200) };
        p.circle_filled(c, 10.0, fill);
        p.circle_stroke(c, 10.0, Stroke::new(1.2, Color32::WHITE));
        if picked {
            p.line_segment([pos2(c.x - 4.5, c.y), pos2(c.x - 1.0, c.y + 3.5)], Stroke::new(1.8, Color32::WHITE));
            p.line_segment([pos2(c.x - 1.0, c.y + 3.5), pos2(c.x + 4.5, c.y - 3.5)], Stroke::new(1.8, Color32::WHITE));
        }
    }
    let full = person.name.clone();
    let mut hit = CardHit::Nothing;
    crate::widgets::context_menu(&resp, |ui| {
        let pick_label = if picked { crate::i18n::tr("Deselect Person") } else { crate::i18n::tr("Select Person") };
        if ui.button(pick_label).clicked() {
            hit = CardHit::Select(false);
        }
        if ui.button(crate::i18n::tr("Train Prototype")).clicked() {
            hit = CardHit::TrainOne;
        }
        if ui.button(crate::i18n::tr("Face Maintenance…")).clicked() {
            hit = CardHit::MaintainOne;
        }
        ui.separator();
        let r = ui.button(crate::i18n::tr("Rename Person…"));
        register(ui.ctx(), "personMenu:rename", r.rect);
        if r.clicked() {
            open_rename(app, &full);
        }
    });
    let modifiers = ui.input(|i| i.modifiers);
    if hit != CardHit::Nothing {
        // chosen from context menu
    } else if tick_resp.clicked() || (resp.clicked() && (modifiers.command || modifiers.shift)) {
        hit = CardHit::Select(modifiers.shift);
    } else if resp.clicked() {
        hit = if selecting { CardHit::Select(false) } else { CardHit::Open };
    }
    hit
}

/// The Rename Person dialog, prefilled with the name the card shows.
pub(crate) fn open_rename(app: &mut LccApp, name: &str) {
    app.ui.dialog = Some(crate::state::Dialog::RenamePerson { from: name.to_string(), to: name.to_string(), merge: false });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(photo: u64, index: usize, suggestion: Option<&str>) -> UnnamedFace {
        UnnamedFace {
            photo,
            index,
            rect: lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 },
            view: lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 },
            suggestion: suggestion.map(str::to_string),
            similarity: None,
            suggestion_similarity: None,
            group: None,
            split: false,
        }
    }

    fn listing(faces: Vec<UnnamedFace>) -> Unnamed {
        Unnamed {
            total: faces.len(),
            offset: 0,
            clustering: false,
            cluster_members: Vec::new(),
            faces,
            ordered: true,
            ready: true,
            groups: Vec::new(),
            rejected: 0,
            scan: None,
        }
    }

    #[test]
    fn unknown_faces_are_partitioned_by_adjacent_similarity_group() {
        let mut faces = vec![face(1, 0, None), face(2, 0, None), face(3, 0, None), face(4, 0, None), face(5, 0, None)];
        faces[0].group = Some(0);
        faces[1].group = Some(0);
        faces[2].group = Some(1);
        // A face without an embedding is kept on its own; same-id entries separated in the order stay separate.
        faces[4].group = Some(0);
        assert_eq!(unknown_clusters(&faces), vec![0..2, 2..3, 3..4, 4..5]);
        assert!(unknown_clusters(&[]).is_empty());
    }

    #[test]
    fn unknown_sections_put_each_cluster_under_a_heading_and_keep_unmatched_faces() {
        let mut faces: Vec<_> = (1..=8).map(|id| face(id, 0, None)).collect();
        faces[0].group = Some(4);
        faces[1].group = Some(4);
        faces[4].group = Some(7);
        faces[5].group = Some(7);
        faces[6].group = Some(7);
        assert_eq!(
            unknown_sections(&faces),
            vec![
                UnknownSection { grouped: true, indices: vec![0, 1] },
                UnknownSection { grouped: false, indices: vec![2, 3] },
                UnknownSection { grouped: true, indices: vec![4, 5, 6] },
                UnknownSection { grouped: false, indices: vec![7] },
            ]
        );
        assert!(unknown_sections(&[]).is_empty());
    }

    #[test]
    fn faces_follow_the_thumbnail_slider_within_their_own_limits() {
        assert_eq!((card_edge(90.0), card_edge(480.0)), (84.0, 260.0));
        assert_eq!((tile_edge(90.0), tile_edge(480.0)), (56.0, 180.0));
        // between, growing with the slider; beyond its ends, held at the limits; nonsense, a middle size
        assert!(card_edge(220.0) > card_edge(150.0) && tile_edge(300.0) > tile_edge(220.0));
        assert_eq!((card_edge(-5.0), card_edge(10_000.0)), (84.0, 260.0));
        assert!(card_edge(f32::NAN) > 84.0 && card_edge(f32::NAN) < 260.0);
        // there is always at least one column, whatever the width
        assert_eq!((columns(0.0, 260.0), columns(-50.0, 260.0), columns(f32::NAN, 100.0)), (1, 1, 1));
        assert!(columns(1400.0, 84.0) > columns(1400.0, 260.0));
    }

    /// #3251: the number on a card's picture is the person's full count, past 999 too ("999+" said less than the line
    /// under the name, now gone).
    #[test]
    fn a_cards_badge_shows_the_full_count() {
        assert_eq!(
            (badge(1), badge(999), badge(1000), badge(6110), badge(123_456)),
            ("1".into(), "999".into(), "1000".into(), "6110".into(), "123456".into())
        );
    }

    /// Issue #1050: the unnamed faces split into the categories the named faces suggest, the most suggested faces
    /// first; a face with no suggestion is unknown, and what was decided this session is applied at once.
    #[test]
    fn unnamed_faces_split_into_unknown_and_the_people_suggested_for_them() {
        let mut l = listing(vec![
            face(1, 0, None),
            face(1, 1, Some("Jane Doe")),
            face(2, 0, Some("Jane Doe")),
            face(3, 0, Some("john roe")),
            face(4, 0, Some("  ")),
        ]);
        l.total = 9;
        let cats = category_faces(&l, &Default::default(), &Default::default());
        assert_eq!((cats.unknown.len(), cats.suggested.len(), cats.list.total), (2, 2, 9), "a blank suggestion is no suggestion");
        assert_eq!(cats.suggested[0].name, "Jane Doe");
        assert_eq!((cats.suggested[0].total, cats.suggested[0].faces.len()), (2, 2), "a group says how many faces it holds");
        assert_eq!(cats.suggested[1].name, "john roe");
        assert_eq!(cats.suggested_faces().count(), 3);
        // a confirmation this session leaves the list at once, whichever group it was in
        let confirmed: std::collections::HashSet<(u64, usize)> = [(2, 0)].into_iter().collect();
        let cats = category_faces(&l, &Default::default(), &confirmed);
        assert_eq!((cats.unknown.len(), cats.suggested.len(), cats.suggested_faces().count()), (2, 2, 2));
        assert!(cats.suggested.iter().all(|g| !g.faces.iter().any(|f| (f.photo, f.index) == (2, 0))));
        // a rejection this session takes the face out of the suggestion straight away (the engine's next answer says so
        // too, once `people.json` has it)
        let rejected: std::collections::HashSet<(u64, usize)> = [(3, 0)].into_iter().collect();
        let cats = category_faces(&l, &rejected, &Default::default());
        assert_eq!((cats.unknown.len(), cats.suggested.len(), cats.suggested_faces().count()), (3, 1, 2), "{cats:?}");
        assert!(cats.unknown.iter().any(|f| (f.photo, f.index) == (3, 0)));
        // every face gone: nothing left to show
        let all: std::collections::HashSet<(u64, usize)> = l.faces.iter().map(|f| (f.photo, f.index)).collect();
        let cats = category_faces(&l, &Default::default(), &all);
        assert!(cats.unknown.is_empty() && cats.suggested.is_empty());
        // counts are the categories' faces and the people named (a person is a card, not a face)
        assert_eq!(category_counts(&cats, 12), [0, 0, 12]);
    }

    /// Issue #1365: the Suggested category is the engine's `groups`, which hold every suggestion in the library within
    /// the filter, so a person's face that is not on the listed page is still counted and shown under Suggested.
    #[test]
    fn the_suggested_category_holds_faces_beyond_the_listed_page() {
        // the page lists one Unknown face; the Suggested faces are the engine's groups
        let mut l = listing(vec![face(1, 0, None)]);
        l.total = 5000;
        let mut beyond = face(900, 2, Some("Jane Doe"));
        beyond.suggestion_similarity = Some(0.61);
        l.groups = vec![SuggestionGroup { name: "Jane Doe".into(), total: 1, faces: vec![beyond] }];
        let cats = category_faces(&l, &Default::default(), &Default::default());
        assert_eq!((cats.unknown.len(), cats.suggested.len(), cats.list.total), (1, 1, 5000));
        assert_eq!(category_counts(&cats, 3), [1, 1, 3]);
        assert_eq!((cats.suggested[0].faces[0].photo, cats.suggested[0].faces[0].index), (900, 2));
        // confirming it this session takes it out, and the page's Unknown face is untouched
        let confirmed: std::collections::HashSet<(u64, usize)> = [(900, 2)].into_iter().collect();
        let cats = category_faces(&l, &Default::default(), &confirmed);
        assert!(cats.suggested.is_empty() && cats.unknown.len() == 1, "{cats:?}");
        assert_eq!(category_counts(&cats, 3), [1, 0, 3], "the confirmed face is named by now");
    }

    /// Issue #1365: the picker's counts come from the listing alone (the header shows them every frame, while Suggested
    /// can hold a library's worth of faces), and they are the numbers the split categories give.
    #[test]
    fn the_pickers_counts_are_the_categories_counts_without_splitting_the_faces() {
        let mut l = listing(vec![face(1, 0, None), face(1, 1, Some("Jane Doe")), face(2, 0, Some("John Roe")), face(2, 1, Some("  "))]);
        l.total = 5000;
        let none: std::collections::HashSet<(u64, usize)> = Default::default();
        let rejected: std::collections::HashSet<(u64, usize)> = [(2, 0)].into_iter().collect();
        let confirmed: std::collections::HashSet<(u64, usize)> = [(1, 1)].into_iter().collect();
        // the listing's own faces, as a listing asked for without `bySuggestion` has
        for (r, c) in [(&none, &none), (&rejected, &none), (&none, &confirmed), (&rejected, &confirmed)] {
            let cats = category_faces(&l, r, c);
            assert_eq!(category_counts_of(&l, r, c, 4), category_counts(&cats, 4), "{r:?} {c:?}");
        }
        // the engine's groups, which hold the faces the listed page does not
        let mut beyond = face(900, 2, Some("Jane Doe"));
        beyond.suggestion_similarity = Some(0.61);
        l.groups = vec![SuggestionGroup { name: "Jane Doe".into(), total: 1, faces: vec![beyond] }];
        for (r, c) in [(&none, &none), (&none, &confirmed), (&rejected, &confirmed)] {
            let cats = category_faces(&l, r, c);
            assert_eq!(category_counts_of(&l, r, c, 4), category_counts(&cats, 4), "{r:?} {c:?}");
        }
    }

    /// Issue #1050: the category row names the three categories, in the UI's language, with their counts; the ids the
    /// control channel and the widget names use are the ones `PeopleCategory` parses.
    #[test]
    fn every_category_has_a_name_a_count_and_an_id_a_script_can_ask_for() {
        let names = [PeopleCategory::Unknown, PeopleCategory::Suggested, PeopleCategory::Confirmed];
        for category in names {
            assert_eq!(PeopleCategory::parse(category.id()), Some(category), "{}", category.id());
            assert!(!crate::i18n::tr(category.title()).is_empty(), "{}", category.id());
            for language in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
                assert_ne!(language.tr(category.title()), category.title(), "{} in {}", category.id(), language.code());
            }
        }
        // a name a script makes up is no category (it would show nothing and leave the view where it was)
        assert_eq!(PeopleCategory::parse(""), None);
        assert_eq!(PeopleCategory::parse("Unknown"), None, "the ids, not the titles");
        assert_eq!(PeopleCategory::parse("nobody"), None);
        // the counts are one number per category, whatever the listing holds
        let l = listing(vec![face(1, 0, None), face(1, 1, Some("Jane Doe"))]);
        assert_eq!(category_counts(&category_faces(&l, &Default::default(), &Default::default()), 7), [1, 1, 7]);
        let confirmed: std::collections::HashSet<(u64, usize)> = [(1, 0)].into_iter().collect();
        assert_eq!(category_counts(&category_faces(&l, &Default::default(), &confirmed), 0), [0, 1, 0], "the confirmed face is named by now");
    }

    /// Issue #1050: a grid puts every face in its own cell, whatever the width or the count, and never runs outside it.
    #[test]
    fn a_grid_puts_every_face_in_its_own_cell() {
        for width in [0.0, 300.0, 1400.0, f32::NAN] {
            let cols = columns(width, 100.0);
            assert!(cols >= 1);
            for n in [0usize, 1, 7, 50] {
                let rows = n.div_ceil(cols);
                assert!(rows * cols >= n, "every face has a cell: {n} faces, {cols} x {rows}");
            }
        }
    }

    /// The Confirmed cards' sorts (issue #1691): most photos first, by name (case aside), or the most recently
    /// photographed first with the undated last; ties always fall back to the name.
    #[test]
    fn people_sorts_order_the_cards() {
        use crate::state::PeopleSort;
        let make = |name: &str, count: usize, latest: Option<&str>| Person {
            name: name.to_string(),
            count,
            photo: lcc_catalog::PhotoId(1),
            face: lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.5, y1: 0.5 },
            latest: latest.map(str::to_string),
        };
        let people = [
            make("carol", 5, None),
            make("Bob", 140, Some("2020-01-01T00:00:00")),
            make("Dave", 5, Some("2024-03-01T12:00:00")),
            make("alice", 12, Some("2024-03-01T12:00:00")),
        ];
        let order = |sort: PeopleSort| {
            let mut v: Vec<&Person> = people.iter().collect();
            v.sort_by(|a, b| sort.order(a, b));
            v.into_iter().map(|p| p.name.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(order(PeopleSort::Count), vec!["Bob", "alice", "carol", "Dave"]);
        assert_eq!(order(PeopleSort::Name), vec!["alice", "Bob", "carol", "Dave"]);
        assert_eq!(order(PeopleSort::Recent), vec!["alice", "Dave", "Bob", "carol"], "same day: more photos first; undated last");
        for s in PeopleSort::ALL {
            assert_eq!(PeopleSort::parse(s.id()), Some(s));
        }
        assert_eq!(PeopleSort::parse("sharpness"), None);
    }

    #[test]
    fn confirmed_people_multi_select_supports_range_top_n_and_face_count_summary() {
        let mut app = LccApp::new(lcc_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let make = |name: &str, count: usize, photo: u64| Person {
            name: name.to_string(),
            count,
            photo: lcc_catalog::PhotoId(photo),
            face: lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.5, y1: 0.5 },
            latest: None,
        };
        let people = [make("Alice", 12, 1), make("Bob", 140, 2), make("Carol", 5, 3), make("Dave", 85, 4)];
        let listed: Vec<&Person> = people.iter().collect();
        select_confirmed_person(&mut app, &listed, 0, false);
        select_confirmed_person(&mut app, &listed, 2, true);
        let (names, total) = selected_people_summary(&people, &app.ui.people_confirmed_selected);
        assert_eq!(names, vec!["Alice", "Bob", "Carol"]);
        assert_eq!(total, 157);
        // Top-N selects highest-count confirmed people first.
        select_top_people(&mut app, &listed, 2);
        let (top_names, top_total) = selected_people_summary(&people, &app.ui.people_confirmed_selected);
        assert_eq!(top_names, vec!["Bob", "Dave"]);
        assert_eq!(top_total, 225);
    }
}
