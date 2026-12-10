//! The photo menu acts on the photo right-clicked, and a right-click leaves the selection alone: on a selected photo
//! the menu acts on the selection; on any other photo, on that photo alone (a flag, rating or label: on its collapsed
//! stack's photos). Items whose dialog reads the selection select the photo first.

use std::time::Duration;

use lcc_catalog::{ColorLabel, Flag, Op, PhotoId, Stack, StackId};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(120);

const A: PhotoId = PhotoId(1);
const B: PhotoId = PhotoId(2);
const C: PhotoId = PhotoId(3);
/// The top of a collapsed stack of three (`STACKED` are its photos).
const TOP: PhotoId = PhotoId(5);
const STACKED: [PhotoId; 3] = [PhotoId(5), PhotoId(6), PhotoId(7)];
/// A photo of an expanded stack (with `PhotoId(9)`).
const MEMBER: PhotoId = PhotoId(8);

/// A grid of 12 photos: 5–7 a collapsed stack (5 on top), 8–9 an expanded one.
fn grid() -> Headless {
    let mut s = crate::tests_grid::library_of(12);
    s.sort.ascending = true;
    let collapsed = Stack { id: StackId(1), photos: STACKED.to_vec(), collapsed: true };
    s.catalog.apply(Op::AddStack { stack: collapsed }).unwrap();
    let expanded = Stack { id: StackId(2), photos: vec![MEMBER, PhotoId(9)], collapsed: false };
    s.catalog.apply(Op::AddStack { stack: expanded }).unwrap();
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.thumb_size = 160.0;
    h.settle(SETTLE);
    h
}

fn ok(h: &mut Headless, method: &str, params: Value) -> Value {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.settle(SETTLE);
    r
}

/// Select `ids`, the first active.
fn select(h: &mut Headless, ids: &[PhotoId]) {
    let ids: Vec<u64> = ids.iter().map(|i| i.0).collect();
    let active = ids.first().copied();
    ok(h, "engine.execute", json!({"command": "library.select", "params": {"ids": ids, "active": active}}));
}

fn right_click(h: &mut Headless, id: PhotoId) {
    ok(h, "ui.clickWidget", json!({"id": format!("thumb:{}", id.0), "button": "right"}));
}

/// Click the photo menu's item `path` (`contextMenu:<name>` widgets, submenus first).
fn choose(h: &mut Headless, path: &[&str]) {
    for name in path {
        let id = if name.starts_with("button:") || name.starts_with("photoLabel:") { name.to_string() } else { format!("contextMenu:{name}") };
        ok(h, "ui.clickWidget", json!({"id": id}));
    }
}

fn state(h: &Headless) -> (Vec<PhotoId>, Option<PhotoId>) {
    (h.app.session.selection.ids.clone(), h.app.session.selection.active)
}

fn flag(h: &Headless, id: PhotoId) -> Flag {
    h.app.session.catalog.photo(id).unwrap().flag
}

fn rating(h: &Headless, id: PhotoId) -> u8 {
    h.app.session.catalog.photo(id).unwrap().rating
}

fn label(h: &Headless, id: PhotoId) -> Option<ColorLabel> {
    h.app.session.catalog.photo(id).unwrap().label
}

#[test]
fn a_right_click_on_a_photo_not_selected_marks_that_photo_and_leaves_the_selection() {
    let mut h = grid();
    select(&mut h, &[A]);
    let (rating_a, rating_c) = (rating(&h, A), rating(&h, C));
    let before = state(&h);
    right_click(&mut h, C);
    assert_eq!(state(&h), before, "the right-click leaves the selection and the active photo as they were");
    choose(&mut h, &["setFlag", "flag:pick"]);
    assert_eq!(flag(&h, C), Flag::Pick, "the photo right-clicked is picked");
    assert_eq!(flag(&h, A), Flag::None, "the selected photo is not");
    assert_eq!(state(&h), before, "and the selection stays");

    let stars = if rating_c == 4 { 2 } else { 4 };
    right_click(&mut h, C);
    choose(&mut h, &["setRating", &format!("rating:{stars}")]);
    assert_eq!(rating(&h, C), stars, "the photo right-clicked is rated");
    assert_eq!(rating(&h, A), rating_a, "the selected photo keeps its rating");

    right_click(&mut h, C);
    choose(&mut h, &["setLabel", "photoLabel:red"]);
    assert_eq!(label(&h, C), Some(ColorLabel::Red), "the photo right-clicked is labelled");
    assert_eq!(label(&h, A), None, "the selected photo is not");
    assert_eq!(state(&h), before, "nothing in the menu moved the selection");
}

#[test]
fn a_right_click_on_a_selected_photo_marks_the_whole_selection() {
    let mut h = grid();
    select(&mut h, &[A, B]);
    let before = state(&h);
    right_click(&mut h, B);
    assert_eq!(state(&h), before, "the right-click leaves the selection and the active photo as they were");
    choose(&mut h, &["setFlag", "flag:reject"]);
    assert_eq!((flag(&h, A), flag(&h, B)), (Flag::Reject, Flag::Reject), "every selected photo is rejected");
    assert_eq!(flag(&h, C), Flag::None, "a photo not selected is not");
    assert_eq!(state(&h), before);
}

#[test]
fn a_right_click_on_a_collapsed_stack_not_selected_marks_all_its_photos() {
    let mut h = grid();
    select(&mut h, &[A]);
    right_click(&mut h, TOP);
    choose(&mut h, &["setFlag", "flag:pick"]);
    for id in STACKED {
        assert_eq!(flag(&h, id), Flag::Pick, "photo {} of the collapsed stack is picked", id.0);
    }
    assert_eq!(flag(&h, A), Flag::None);
    assert_eq!(state(&h).0, vec![A], "the selection stays");
}

#[test]
fn with_nothing_selected_the_menu_still_acts_on_the_photo_right_clicked() {
    let mut h = grid();
    ok(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": []}}));
    let before = state(&h);
    right_click(&mut h, C);
    choose(&mut h, &["setFlag", "flag:pick"]);
    assert_eq!(flag(&h, C), Flag::Pick, "an empty selection doesn't hold the command back");
    assert_eq!(state(&h), before, "and still nothing is selected");
}

#[test]
fn a_mark_on_a_photo_not_selected_does_not_auto_advance() {
    let mut h = grid();
    h.app.ui.auto_advance = true;
    select(&mut h, &[A]);
    right_click(&mut h, C);
    choose(&mut h, &["setFlag", "flag:pick"]);
    assert_eq!(state(&h), (vec![A], Some(A)), "auto-advance leaves the active photo where it was");
    // on the selected photo it advances, as the Photo menu does
    right_click(&mut h, A);
    choose(&mut h, &["setFlag", "flag:pick"]);
    assert_eq!(flag(&h, A), Flag::Pick);
    assert_ne!(h.app.session.selection.active, Some(A), "a mark on the selection auto-advances as before");
}

/// The items that run a command name the photo right-clicked; each leaves the selection alone.
#[test]
fn every_command_item_acts_on_the_photo_right_clicked() {
    let mut h = grid();
    let album = h.app.session.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    h.app.session.keyword_shortcut = vec!["harbour".into()];
    h.settle(SETTLE);
    let s = |h: &Headless| h.app.session.catalog.photo(C).cloned().unwrap();
    let a = |h: &Headless| h.app.session.catalog.photo(A).cloned().unwrap();

    let album_item = format!("button:contextAlbum:{album}");
    let add_to_album = ["button:contextAddToAlbum", album_item.as_str()];
    type Check = Box<dyn Fn(&Headless) -> bool>;
    let cases: Vec<(&[&str], Check, Check)> = vec![
        (
            &["rotate", "rotateRight"],
            Box::new(move |h| s(h).develop.orientation != lcc_geom::Orientation::default()),
            Box::new(move |h| a(h).develop.orientation == lcc_geom::Orientation::default()),
        ),
        (&["copyAndVersion", "createVersion"], Box::new(move |h| s(h).versions.len() == 1), Box::new(move |h| a(h).versions.is_empty())),
        (&["copySettings"], Box::new(|h| h.app.session.clipboard_from == Some(C)), Box::new(|_| true)),
        (
            &["button:contextAddKeywordShortcut"],
            Box::new(move |h| s(h).meta.keywords.iter().any(|k| k == "harbour")),
            Box::new(move |h| !a(h).meta.keywords.iter().any(|k| k == "harbour")),
        ),
        (
            &add_to_album,
            Box::new(move |h| h.app.session.catalog.albums().any(|al| al.id.0 == album && al.photos.contains(&C))),
            Box::new(move |h| h.app.session.catalog.albums().all(|al| al.id.0 != album || !al.photos.contains(&A))),
        ),
        (
            &["button:contextQuickCollection"],
            Box::new(|h| {
                h.app.session.catalog.quick_collection().and_then(|q| h.app.session.catalog.album(q)).is_some_and(|q| q.photos.contains(&C))
            }),
            Box::new(|h| {
                h.app.session.catalog.quick_collection().and_then(|q| h.app.session.catalog.album(q)).is_none_or(|q| !q.photos.contains(&A))
            }),
        ),
    ];
    for (path, on_clicked, not_on_selection) in cases {
        select(&mut h, &[A]);
        right_click(&mut h, C);
        choose(&mut h, path);
        assert!(on_clicked(&h), "{path:?} acts on the photo right-clicked");
        assert!(not_on_selection(&h), "{path:?} leaves the selected photo alone");
        assert_eq!(state(&h), (vec![A], Some(A)), "{path:?} leaves the selection");
    }

    // a virtual copy becomes the selection, as the Photo menu's does: of the photo right-clicked
    select(&mut h, &[A]);
    right_click(&mut h, C);
    choose(&mut h, &["copyAndVersion", "virtualCopy"]);
    let copy = h.app.session.selection.active.expect("the copy is selected");
    assert_eq!(h.app.session.catalog.photo(copy).and_then(|p| p.copy_of), Some(C), "the copy is of the photo right-clicked");
}

#[test]
fn stack_items_act_on_the_photo_right_clicked_whatever_is_selected() {
    let mut h = grid();
    select(&mut h, &[A]);
    right_click(&mut h, MEMBER);
    choose(&mut h, &["stack", "stackRemove"]);
    assert!(h.app.session.catalog.stack_of(MEMBER).is_none(), "the photo right-clicked leaves its stack, though the selection isn't stacked");
    assert_eq!(state(&h), (vec![A], Some(A)));
}

#[test]
fn a_dialog_item_selects_the_photo_right_clicked_first() {
    let mut h = grid();
    select(&mut h, &[A]);
    right_click(&mut h, C);
    choose(&mut h, &["file", "rename"]);
    assert_eq!(state(&h), (vec![C], Some(C)), "Rename… is about the photo right-clicked: it is selected");
    assert!(h.app.ui.dialog.is_some(), "the dialog opens");
    h.app.ui.dialog = None;
    h.settle(SETTLE);

    // a selected photo: the selection stays, and the dialog is about it
    select(&mut h, &[A, B]);
    right_click(&mut h, B);
    choose(&mut h, &["file", "rename"]);
    assert_eq!(state(&h), (vec![A, B], Some(A)), "a selected photo leaves the selection as it was");
}

#[test]
fn open_in_detail_opens_the_photo_right_clicked() {
    let mut h = grid();
    select(&mut h, &[A]);
    right_click(&mut h, C);
    choose(&mut h, &["openInDetail"]);
    assert_eq!(state(&h), (vec![C], Some(C)), "it opens the photo right-clicked, as a double-click does");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);

    let mut h = grid();
    select(&mut h, &[A, B]);
    right_click(&mut h, B);
    choose(&mut h, &["openInDetail"]);
    assert_eq!(state(&h), (vec![A, B], Some(B)), "in a selection it becomes the active photo and the selection stays");
}

/// The Filmstrip's photo menu follows the same rule as the Grid's.
#[test]
fn the_filmstrips_menu_acts_on_the_photo_right_clicked_and_leaves_the_selection() {
    let mut h = grid();
    select(&mut h, &[A]);
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.settle(SETTLE);
    let before = state(&h);
    ok(&mut h, "ui.clickWidget", json!({"id": format!("film:{}", C.0), "button": "right"}));
    assert_eq!(state(&h), before, "the right-click leaves the selection and the active photo as they were");
    choose(&mut h, &["setFlag", "flag:pick"]);
    assert_eq!((flag(&h, C), flag(&h, A)), (Flag::Pick, Flag::None), "the photo right-clicked is picked, the selected one not");
    assert_eq!(state(&h), before);
}

/// What the menu shows follows the photo right-clicked: a deleted photo right-clicked while a live one is selected
/// offers Restore and Delete Permanently, not Delete Photo, and Restore brings back that photo.
#[test]
fn the_menu_shows_the_items_of_the_photo_right_clicked() {
    let mut h = grid();
    select(&mut h, &[C]);
    ok(&mut h, "engine.execute", json!({"command": "photo.delete", "params": {"ids": [C.0]}}));
    ok(&mut h, "engine.execute", json!({"command": "library.source", "params": {"kind": "recentlyDeleted"}}));
    // a live photo stays selected behind the deleted one shown
    h.app.session.selection = lcc_engine::Selection::single(A);
    h.settle(SETTLE);
    right_click(&mut h, C);
    let shown = |h: &Headless, w: &str| h.app.widgets.iter().any(|(id, _)| id == w);
    assert!(shown(&h, "contextMenu:restore"), "Restore is offered for the deleted photo right-clicked");
    assert!(!shown(&h, "button:contextDeletePhoto"), "Delete Photo is not: it isn't the selection's menu");
    choose(&mut h, &["restore"]);
    assert!(!h.app.session.catalog.photo(C).unwrap().deleted, "the photo right-clicked is restored");
    assert_eq!(state(&h), (vec![A], Some(A)), "the selection stays");
}

/// In Survey (a culling view) a right-click on a selected photo makes it the active one, as before: the selection
/// stays, and a flag from its menu marks that photo, as the keys mark the active one.
#[test]
fn in_survey_a_right_click_on_a_selected_photo_marks_that_photo() {
    let mut h = grid();
    select(&mut h, &[A, B, C]);
    h.app.ui.view = crate::state::ViewMode::Survey;
    h.settle(SETTLE);
    ok(&mut h, "ui.clickWidget", json!({"id": format!("cull:{}", B.0), "button": "right"}));
    assert_eq!(state(&h), (vec![A, B, C], Some(B)), "the selection stays, the photo right-clicked is active");
    choose(&mut h, &["setFlag", "flag:pick"]);
    assert_eq!((flag(&h, A), flag(&h, B), flag(&h, C)), (Flag::None, Flag::Pick, Flag::None), "only that photo is picked");
}

/// One-photo items (Set as Top of Stack) act on the photo right-clicked, also when it is selected but not the
/// active photo.
#[test]
fn a_one_photo_item_acts_on_the_photo_right_clicked_in_a_selection() {
    let mut h = grid();
    select(&mut h, &[A, PhotoId(9)]);
    right_click(&mut h, PhotoId(9));
    choose(&mut h, &["stack", "stackSetTop"]);
    let top = h.app.session.catalog.stack_of(PhotoId(9)).and_then(|st| st.photos.first().copied());
    assert_eq!(top, Some(PhotoId(9)), "the photo right-clicked is the stack's top, not the active photo's");
    assert_eq!(state(&h), (vec![A, PhotoId(9)], Some(A)));
}
