use std::time::Duration;

use serde_json::json;

use crate::LccApp;
use crate::headless::Headless;
use crate::state::ViewMode;

const T: Duration = Duration::from_secs(60);

static DRIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn import_from_lists_the_drives_as_folder_trees() {
    let _drive = DRIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = LccApp::new(lcc_engine::Session::new(), crate::Services { png: None, ..Default::default() });
    app.ui.view = ViewMode::PhotoGrid;
    app.ui.settings.import_as_tab = true;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    let r = h.request("engine.execute", json!({"command": "dialog.import", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let root = crate::import_tab::test_drive();
    std::fs::create_dir_all(root.join("DCIM")).unwrap();
    let drive = root.to_string_lossy().to_string();
    let row = format!("source:local:{drive}");

    h.step_until(Duration::from_secs(10), |h| h.app.widgets.iter().any(|(w, _)| *w == row));
    assert!(h.app.widgets.iter().any(|(w, _)| *w == row), "the drive's row in Import from");
    assert!(h.app.widgets.iter().any(|(w, _)| *w == format!("folderToggle:{drive}")), "it opens as a tree");

    assert_eq!(h.request("ui.clickWidget", json!({"id": row}), T)["ok"], true);
    h.settle(T);
    let browsed = h.app.session.browse.as_ref().map(|b| std::path::PathBuf::from(&b.path));
    assert_eq!(browsed.as_deref(), Some(root.as_path()));
    let _ = std::fs::remove_dir_all(&root);
}

fn press_release_at(h: &mut Headless, at: egui::Pos2) {
    let primary = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    h.events.push(primary(true));
    h.step();
    h.events.push(primary(false));
    h.settle(T);
}

#[test]
fn import_folder_arrow_only_expands_and_the_name_loads() {
    let _drive = DRIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = LccApp::new(lcc_engine::Session::new(), crate::Services { png: None, ..Default::default() });
    app.ui.view = ViewMode::PhotoGrid;
    app.ui.settings.import_as_tab = true;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    let r = h.request("engine.execute", json!({"command": "dialog.import", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let root = crate::import_tab::test_drive();
    let card = crate::import_tab::test_card();
    std::fs::create_dir_all(card.join("DCIM")).unwrap();
    let (drive, card) = (root.to_string_lossy().to_string(), card.to_string_lossy().to_string());
    let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let browsed = |h: &Headless| h.app.session.browse.as_ref().map(|b| b.path.clone());
    let (drive_arrow, card_row, card_arrow) = (format!("folderToggle:{drive}"), format!("source:local:{card}"), format!("folderToggle:{card}"));
    h.step_until(Duration::from_secs(10), |h| rect(h, &drive_arrow).is_some());

    let Some(arrow) = rect(&h, &drive_arrow) else { panic!("the disk's arrow") };
    press_release_at(&mut h, arrow.center());
    h.step_until(Duration::from_secs(10), |h| h.app.widgets.iter().filter(|(w, _)| *w == card_arrow).count() == 2);
    assert_eq!(browsed(&h), None, "the arrow must not load the folder");

    let Some(name) = rect(&h, &card_row) else { panic!("the card's row") };
    press_release_at(&mut h, name.center());
    h.step_until(Duration::from_secs(10), |h| h.app.session.browse.is_some());
    let loaded = browsed(&h);
    assert_eq!(loaded.as_deref().map(std::path::Path::new), Some(root.join("Card").as_path()), "the name browses the folder");

    for copy in 0..2 {
        for _ in 0..2 {
            let arrows: Vec<egui::Rect> = h.app.widgets.iter().filter(|(w, _)| *w == card_arrow).map(|(_, r)| *r).collect();
            assert!(arrows.len() >= 2, "the card is listed inside the disk and as a drive");
            press_release_at(&mut h, arrows[copy].center());
            assert_eq!(browsed(&h), loaded, "the arrow of copy {copy} must not load the folder");
        }
    }

    let Some(name) = rect(&h, &format!("source:local:{drive}")) else { panic!("the disk's row") };
    press_release_at(&mut h, name.center());
    h.step_until(Duration::from_secs(10), |h| browsed(h).as_deref().map(std::path::Path::new) == Some(root.as_path()));
    assert_eq!(browsed(&h).as_deref().map(std::path::Path::new), Some(root.as_path()), "the disk's name browses it");
    let _ = std::fs::remove_dir_all(&root);
}

/// The Import tab's rows end at their own column's edge, also after it is widened: a narrow Library
/// sidebar used to leave its edge behind, and long folder names stayed cut. The sidebar is as it was
/// afterwards. Classic and the new look.
#[test]
fn import_rows_follow_their_own_column_not_the_sidebar_left_behind() {
    let _drive = DRIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let root = crate::import_tab::test_drive();
    let name = "Alpine meadow excursion with family";
    let folder = root.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    for compact in [false, true] {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        app.ui.view = ViewMode::PhotoGrid;
        app.ui.settings.import_as_tab = true;
        app.ui.settings.compact_layout = compact;
        app.ui.modern.enabled = false;
        app.ui.left_width = crate::state::LEFT_WIDTH.min;
        let mut h = Headless::new(app, [1600.0, 900.0], 1.0);
        h.settle(T);
        let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
        let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        let narrow = rect(&h, "source:all").expect("the sidebar's All Photos").width();

        let r = h.request("engine.execute", json!({"command": "dialog.import", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.app.ui.import_sources_width = crate::state::LEFT_WIDTH.min;
        let arrow = format!("folderToggle:{}", root.to_string_lossy());
        h.step_until(Duration::from_secs(10), |h| rect(h, &arrow).is_some());
        let at = rect(&h, &arrow).expect("the drive's arrow").center();
        press_release_at(&mut h, at);
        let row = format!("local:{}", folder.to_string_lossy());
        h.step_until(Duration::from_secs(10), |h| rect(h, &format!("label:{row}")).is_some());
        let cut = rect(&h, &format!("label:{row}")).expect("the folder's name").width();

        h.app.ui.import_sources_width = crate::state::LEFT_WIDTH.max;
        h.settle(T);
        h.step();
        let (column, shown) = (rect(&h, "panel:importSources").expect("the column"), rect(&h, &format!("label:{row}")).expect("the name"));
        assert!(column.width() > narrow + 100.0, "compact {compact}: {column:?}");
        assert!(shown.width() > cut + 20.0 && shown.right() <= column.right(), "compact {compact}: {shown:?} (was {cut}) in {column:?}");
        assert!(h.painted_text().iter().any(|t| t == name), "compact {compact}: the whole name");

        let r = h.request("engine.execute", json!({"command": "view.libraryTab", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        h.step();
        let back = rect(&h, "source:all").expect("All Photos again").width();
        let edge = rect(&h, "highlight:all").expect("All Photos is selected").right();
        assert!(
            (back - narrow).abs() < 1.0 && edge <= narrow + rect(&h, "source:all").expect("row").left(),
            "compact {compact}: {back} {narrow} {edge}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
