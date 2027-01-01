//! Choosing several sources in the sidebar: Cmd-click adds or takes out a row, Shift-click shows the rows between the
//! last plain or Cmd click and this one within one section, a plain click shows one. The Library's Classic panels and
//! Develop's choose alike: both are driven by `ui.clickWidget` with the keys held.
use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_engine::LibrarySource;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// Photos in /pics/{a,b,c}/, collections Alpha (a's photo), Beta (b's) and Gamma (c's), listed in that order, in `ui`'s layout.
fn app(ui: Value) -> (Headless, Vec<PhotoId>, Vec<u64>) {
    let mut session = lcc_engine::Session::new();
    let mut photos = Vec::new();
    for dir in ["a", "b", "c"] {
        let id = session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/pics/{dir}/x.jpg") }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        photos.push(id);
    }
    let mut albums = Vec::new();
    for (name, p) in ["Alpha", "Beta", "Gamma"].into_iter().zip(&photos) {
        let id = session.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
        session.execute("album.addPhotos", &json!({"id": id, "ids": [p.0]})).unwrap();
        albums.push(id);
    }
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1400.0], 1.0);
    // (the rows' highlight is read as a screen reader reads it)
    h.view.ctx.enable_accesskit();
    crate::panels::classic::toggle(&mut h.app, crate::module::PanelId::Navigator);
    let r = h.request("ui.set", ui, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    (h, photos, albums)
}

fn library() -> (Headless, Vec<PhotoId>, Vec<u64>) {
    app(json!({"view": "photoGrid", "leftPanel": true, "moduleBar": false}))
}

fn develop() -> (Headless, Vec<PhotoId>, Vec<u64>) {
    let (mut h, p, a) = app(json!({"view": "detail", "right": "edit", "leftPanel": true, "moduleBar": false}));
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
    crate::tests_panels::sources_only(&mut h);
    (h, p, a)
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn click(h: &mut Headless, id: &str, cmd: bool, shift: bool) {
    let r = h.request("ui.clickWidget", json!({"id": id, "cmd": cmd, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn shown(h: &mut Headless) -> Vec<PhotoId> {
    let mut v = h.app.session.visible_cloned();
    v.sort();
    v
}

/// Which of the collection rows `names` are drawn selected (highlighted), as the screen reader is told (egui says a
/// selected row is toggled on).
pub(crate) fn highlighted(h: &mut Headless, names: &[&str]) -> Vec<String> {
    h.step();
    let Some(tree) = h.view.access.as_ref() else { panic!("no AccessKit tree") };
    names
        .iter()
        .filter(|name| {
            tree.nodes.iter().any(|(_, n)| {
                n.label().is_some_and(|l| l == **name || l.starts_with(&format!("{name},"))) && n.toggled() == Some(egui::accesskit::Toggled::True)
            })
        })
        .map(|n| n.to_string())
        .collect()
}

fn open_folders(h: &mut Headless) {
    if !has(h, "source:libfolder:/pics/a") {
        click(h, "libraryFolderToggle:/pics", false, false);
    }
    assert!(has(h, "source:libfolder:/pics/a"), "the folders are on screen");
}

fn clicks_choose_alike(mut h: Headless, p: Vec<PhotoId>, a: Vec<u64>) {
    let rows: Vec<String> = a.iter().map(|id| format!("source:album:{id}")).collect();
    let names = ["Alpha", "Beta", "Gamma"];
    for r in &rows {
        assert!(has(&h, r), "{r} on screen");
    }
    // a plain click: one
    click(&mut h, &rows[0], false, false);
    assert_eq!((shown(&mut h), h.app.session.union().is_none()), (vec![p[0]], true));
    // Cmd-click adds one, and takes it out again
    click(&mut h, &rows[2], true, false);
    assert_eq!(shown(&mut h), vec![p[0], p[2]]);
    assert_eq!(highlighted(&mut h, &names), vec!["Alpha", "Gamma"], "both rows highlighted");
    click(&mut h, &rows[2], true, false);
    assert_eq!(shown(&mut h), vec![p[0]]);
    // Shift-click: the rows from the last click to this one, in the order shown
    click(&mut h, &rows[0], false, false);
    click(&mut h, &rows[2], false, true);
    assert_eq!(shown(&mut h), p, "Alpha to Gamma takes in Beta");
    assert_eq!(highlighted(&mut h, &names), names);
    let title = crate::i18n::source_title(&h.app.session);
    assert_eq!(title, "3 collections", "the grid is titled for the union");
    // a plain click: back to one
    click(&mut h, &rows[1], false, false);
    assert_eq!(shown(&mut h), vec![p[1]]);
    assert_eq!(highlighted(&mut h, &names), vec!["Beta"]);
    // folders: Cmd-click joins a folder to the collection; Shift stays in Folders
    open_folders(&mut h);
    click(&mut h, "source:libfolder:/pics/a", true, false);
    assert_eq!(shown(&mut h), vec![p[0], p[1]]);
    click(&mut h, "source:libfolder:/pics/a", false, false);
    click(&mut h, "source:libfolder:/pics/c", false, true);
    assert_eq!(shown(&mut h), p, "a to c in Folders");
    assert_eq!(highlighted(&mut h, &["a", "b", "c"]), ["a", "b", "c"], "the folder rows are highlighted");
    assert_eq!(crate::i18n::source_title(&h.app.session), "3 folders");
    // Shift-click in another section adds that row, as Cmd does
    click(&mut h, &rows[1], false, true);
    assert_eq!(h.app.session.union().map(<[_]>::len), Some(4));
    assert_eq!(crate::i18n::source_title(&h.app.session), "4 sources");
    // Catalog: Picks joins; On This Day can't, and replaces the union, saying so
    assert!(has(&h, "source:picks") && has(&h, "source:memories"), "the Catalog rows are on screen");
    click(&mut h, "source:picks", true, false);
    assert!(h.app.session.union().is_some_and(|m| m.iter().any(|m| m.source == LibrarySource::Picks)));
    assert!(highlighted(&mut h, &["Picks"]).len() == 1, "the Picks row is highlighted with the rest");
    click(&mut h, "source:memories", true, false);
    assert_eq!((h.app.session.source, h.app.session.union().is_none()), (LibrarySource::Memories, true));
    let told = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(told.contains("can't be shown with other sources"), "the person is told why: {told:?}");
}

#[test]
fn cmd_and_shift_clicks_choose_several_sources_in_the_librarys_panels() {
    let (h, p, a) = library();
    clicks_choose_alike(h, p, a);
}

#[test]
fn cmd_and_shift_clicks_choose_several_sources_in_develops_sidebar() {
    let (h, p, a) = develop();
    clicks_choose_alike(h, p, a);
}

/// With several collections shown, the filter bar counts all of them (not the first one's photos, remembered from
/// before the second was added), and the Delete key takes the photos out of each of them; with a Catalog source among
/// them it takes nothing out and says why (the source rules: `tests_source_rules_ui`).
#[test]
fn the_filter_bar_counts_the_union_and_delete_takes_nothing_out_with_a_catalog_source_among_them() {
    let (mut h, p, a) = library();
    let total = |h: &Headless| crate::panels::filterbar::tally(&h.app, &h.view.ctx).total;
    click(&mut h, &format!("source:album:{}", a[0]), false, false);
    assert_eq!(total(&h), 1, "Alpha alone");
    click(&mut h, &format!("source:album:{}", a[2]), true, false);
    assert_eq!(total(&h), 2, "Alpha and Gamma");

    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [p[0].0, p[2].0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let holds = |h: &Headless, album: u64, photo: PhotoId| {
        h.app.session.catalog.album(lcc_catalog::AlbumId(album)).is_some_and(|al| al.photos.contains(&photo))
    };
    assert!(!holds(&h, a[0], p[0]) && !holds(&h, a[2], p[2]), "out of both collections");
    assert!(!h.app.session.catalog.photo(p[0]).unwrap().deleted, "nothing is deleted from the library");
    let r = h.request("engine.execute", json!({"command": "edit.undo", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    // the same when the collection isn't the first source: Picks, then Alpha
    click(&mut h, "source:picks", false, false);
    click(&mut h, &format!("source:album:{}", a[0]), true, false);
    assert_eq!(h.app.session.union().map(<[_]>::len), Some(2));
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [p[0].0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, None, "no delete confirmation");
    assert!(holds(&h, a[0], p[0]) && !h.app.session.catalog.photo(p[0]).unwrap().deleted, "nothing removed or deleted");
    let told = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(told.contains("“Picks”"), "the person is told which source refuses: {told:?}");
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command} {params}: {r}");
    h.settle(SETTLE);
    r["result"].clone()
}

/// The modern title's source list chooses alike, and stays open while Cmd or Shift is held for the next row.
#[test]
fn the_modern_source_list_chooses_several_and_stays_open_while_a_key_is_held() {
    let (mut h, p, a) = library();
    h.app.ui.modern.enabled = true;
    h.settle(SETTLE);
    if has(&h, "modern:mode:library") {
        click(&mut h, "modern:mode:library", false, false);
    }
    let row = |i: usize| format!("button:modernSource-album{}", a[i]);
    click(&mut h, "button:modernSources", false, false);
    assert!(has(&h, "panel:modernSources"), "the list opens");
    click(&mut h, &row(0), false, false);
    assert!(!has(&h, "panel:modernSources"), "a plain click chooses one and closes the list");
    assert_eq!(shown(&mut h), vec![p[0]]);
    click(&mut h, "button:modernSources", false, false);
    click(&mut h, &row(2), true, false);
    assert_eq!(shown(&mut h), vec![p[0], p[2]], "Cmd adds one");
    assert!(has(&h, "panel:modernSources"), "and the list stays open");
    click(&mut h, &row(1), false, true);
    assert_eq!(shown(&mut h), vec![p[1], p[2]], "Shift takes Beta to Gamma, from the last Cmd click");
}

/// Browsing a folder in the Import tab and going back to the Library tab shows all the sources shown before.
#[test]
fn the_library_tab_brings_back_several_sources_after_browsing() {
    let (mut h, p, a) = library();
    h.app.ui.settings.import_as_tab = true;
    click(&mut h, &format!("source:album:{}", a[0]), false, false);
    click(&mut h, &format!("source:album:{}", a[2]), true, false);
    exec(&mut h, "dialog.import", json!({}));
    assert_eq!(h.app.ui.tab, crate::import_tab::Tab::Import);
    let dir = lcc_testkit::TempDir::new("lc-ui-source-union-browse");
    std::fs::create_dir_all(&dir).unwrap();
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    let img = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 40, 255]);
    std::fs::write(dir.join("p.png"), lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    exec(&mut h, "library.browse", json!({"path": dir.to_string_lossy()}));
    assert_eq!(h.app.session.source, LibrarySource::Folder);
    exec(&mut h, "view.libraryTab", json!({}));
    assert_eq!(h.app.session.union().map(<[_]>::len), Some(2), "both collections again");
    assert_eq!(shown(&mut h), vec![p[0], p[2]]);
}

/// Shift-click takes the folders from the last one clicked even when that one has been scrolled out of the sidebar
/// (its row is then not drawn), in both directions.
#[test]
fn shift_click_takes_the_folders_from_one_scrolled_out_of_view() {
    let mut session = lcc_engine::Session::new();
    for n in 0..60 {
        let id = session.catalog.alloc_photo_id();
        let path = format!("/pics/f{n:02}/x.jpg");
        let p = Photo::new(id, Source::File { path }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    crate::tests_panels::sources_only(&mut h);
    if !has(&h, "source:libfolder:/pics/f00") {
        click(&mut h, "libraryFolderToggle:/pics", false, false);
    }
    let (first, last) = ("source:libfolder:/pics/f00", "source:libfolder:/pics/f59");
    let on_screen = |h: &Headless, id: &str| {
        let r = h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
        r.is_some_and(|r| r.top() >= 0.0 && r.bottom() <= 600.0)
    };
    for (from, to, scroll) in [(first, last, -600.0 * 40.0), (last, first, 600.0 * 40.0)] {
        // bring the start into view, click it, then scroll it away
        crate::tests_panels::scroll_sidebar(&mut h, -scroll);
        assert!(on_screen(&h, from), "{from} is on screen to be clicked");
        click(&mut h, from, false, false);
        crate::tests_panels::scroll_sidebar(&mut h, scroll);
        assert!(!on_screen(&h, from) && on_screen(&h, to), "{from} is scrolled away and {to} is on screen");
        click(&mut h, to, false, true);
        assert_eq!(h.app.session.union().map(<[_]>::len), Some(60), "every folder from {from} to {to}");
        assert_eq!(shown(&mut h).len(), 60);
    }
}
