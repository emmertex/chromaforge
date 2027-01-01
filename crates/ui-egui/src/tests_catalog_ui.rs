use serde_json::json;

use crate::catalog_ui::CatalogDialog;
use crate::{LccApp, Services};

fn temp(tag: &str) -> lcc_testkit::TempDir {
    let d = lcc_testkit::TempDir::new(&format!("lc-ui-catalog-{tag}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn app_in(dir: &std::path::Path) -> LccApp {
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(dir, true).unwrap();
    LccApp::new(s, Services::default())
}

fn first_in_file_libraries(app: &LccApp) -> Option<String> {
    use crate::menubar::MenuNode;
    let bar = crate::menubar::menu_bar(app);
    let file = &bar.iter().find(|(t, _)| t == "File")?.1;
    let Some(MenuNode::Submenu { children, .. }) = file.iter().find(|n| matches!(n, MenuNode::Submenu { label, .. } if label == "Open Recent"))
    else {
        return None;
    };
    children.iter().find_map(|n| match n {
        MenuNode::Item { id, params, .. } if id == "app.openLibrary" => params["path"].as_str().map(str::to_string),
        _ => None,
    })
}

fn same(a: &str, b: &std::path::Path) -> bool {
    std::path::Path::new(a) == b
}

#[test]
fn new_open_and_open_recent_switch_libraries_and_keep_the_list() {
    let root = temp("switch");
    let first = root.join("First");
    let mut app = app_in(&first);
    let photos = app.session.catalog.len();
    assert!(photos > 0);

    app.run("catalog.new", json!({})).unwrap();
    assert!(matches!(app.catalog_ui.dialog, Some(CatalogDialog::NewCatalog { .. })));
    let r = app.run("catalog.new", json!({"parent": root.to_string_lossy(), "name": "Second"})).unwrap();
    assert!(r["entry"].as_str().unwrap().ends_with(&format!("Second.{}", lcc_brand::CATALOG_EXT)), "{r}");
    assert!(app.session.catalog.is_empty());
    assert!(app.catalog_ui.dialog.is_none());
    assert_eq!(app.session.catalog_dir(), Some(root.join("Second").as_path()));

    let recent = app.run("catalog.openRecent", json!({})).unwrap();
    let recent: Vec<&str> = recent["recent"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(recent.len(), 2, "{recent:?}");
    assert!(same(recent[0], &root.join("Second")) && same(recent[1], &first), "{recent:?}");
    app.run("catalog.openRecent", json!({"path": recent[1]})).unwrap();
    assert_eq!(app.session.catalog.len(), photos);
    assert!(same(&app.ui.settings.recent_libraries[0], &first), "{:?}", app.ui.settings.recent_libraries);

    let plain = root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("x.txt"), b"x").unwrap();
    assert!(app.run("catalog.open", json!({"path": plain.to_string_lossy()})).is_err());
    assert_eq!(app.session.catalog.len(), photos, "still the first library");
    app.run("catalog.open", json!({"path": root.join("Second").to_string_lossy()})).unwrap();
    assert!(app.session.catalog.is_empty());

    std::fs::remove_dir_all(&first).unwrap();
    assert!(app.run("catalog.openRecent", json!({"path": first.to_string_lossy()})).is_err());
    assert!(!app.ui.settings.recent_libraries.iter().any(|r| same(r, &first)), "{:?}", app.ui.settings.recent_libraries);
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #871 (AC-1): however a library is opened, it heads File ▸ Open Recent and `app.recentLibraries`.
#[test]
fn every_way_of_opening_a_library_puts_it_first_in_file_libraries() {
    let root = temp("one-list");
    let mut app = app_in(&root.join("A"));
    for name in ["B", "C"] {
        lcc_catalog::library::create(&root, name).unwrap();
    }
    let (a, b, c) = (root.join("A"), root.join("B"), root.join("C"));
    app.run("catalog.open", json!({"path": b.to_string_lossy()})).unwrap();
    assert!(first_in_file_libraries(&app).is_some_and(|p| same(&p, &b)), "catalog.open: {:?}", first_in_file_libraries(&app));
    app.run("app.openLibrary", json!({"path": c.to_string_lossy()})).unwrap();
    assert!(first_in_file_libraries(&app).is_some_and(|p| same(&p, &c)), "app.openLibrary");
    let recent = app.run("catalog.openRecent", json!({})).unwrap();
    assert!(recent["recent"][0].as_str().is_some_and(|p| same(p, &c)), "catalog.openRecent lists app.openLibrary's library first: {recent}");
    app.run("catalog.openRecent", json!({"path": a.to_string_lossy()})).unwrap();
    assert!(first_in_file_libraries(&app).is_some_and(|p| same(&p, &a)), "catalog.openRecent");
    let listed = app.run("app.recentLibraries", json!({})).unwrap();
    assert!(listed[0]["path"].as_str().is_some_and(|p| same(p, &a)), "{listed}");
    let r = app.run("catalog.new", json!({"parent": root.to_string_lossy(), "name": "D"})).unwrap();
    assert!(r["entry"].is_string(), "{r}");
    assert!(first_in_file_libraries(&app).is_some_and(|p| same(&p, &root.join("D"))), "catalog.new");
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_old_recent_catalogs_list_is_carried_over_once() {
    use crate::catalog_ui::{CarryOver, carry_over_recent_catalogs, set_aside_recent_catalogs};
    use crate::panels::library_problem::{Launch, launch_plan};
    use crate::state::{AppSettings, LaunchLibrary};
    let root = temp("carry");
    let kept = lcc_catalog::library::create(&root, "Kept").unwrap();
    let listed = lcc_catalog::library::create(&root, "Listed").unwrap();
    let listed_dir = listed.parent().unwrap().to_string_lossy().into_owned();
    let file = root.join("recent-catalogs.json");
    let old = json!({"paths": [kept, root.join("Gone").join("Gone.x"), listed], "prompt_at_startup": true});
    std::fs::write(&file, old.to_string()).unwrap();
    let mut settings = AppSettings { recent_libraries: vec![listed_dir.clone()], ..Default::default() };
    assert_eq!(settings.at_launch, LaunchLibrary::Last);

    assert_eq!(carry_over_recent_catalogs(&mut settings, &file), CarryOver::Carried { added: 1, ask: true });
    assert_eq!(settings.recent_libraries.len(), 2, "{:?}", settings.recent_libraries);
    assert_eq!(settings.recent_libraries[0], listed_dir, "the settings' own list stays first");
    assert!(same(&settings.recent_libraries[1], kept.parent().unwrap()), "added at the end: {:?}", settings.recent_libraries);
    assert_eq!(settings.at_launch, LaunchLibrary::Ask, "always show → Ask me");
    assert_eq!(launch_plan(false, None, None, Some(&settings), None), Launch::Ask, "the launch asks");
    assert!(file.exists(), "kept until the settings are saved");

    assert_eq!(carry_over_recent_catalogs(&mut settings, &file), CarryOver::Carried { added: 0, ask: true });
    assert_eq!(settings.recent_libraries.len(), 2, "{:?}", settings.recent_libraries);
    set_aside_recent_catalogs(&file);
    assert!(!file.exists(), "set aside");

    settings.recent_libraries.truncate(1);
    settings.at_launch = LaunchLibrary::Last;
    assert_eq!(carry_over_recent_catalogs(&mut settings, &file), CarryOver::Nothing);
    assert_eq!(settings.recent_libraries.len(), 1);
    assert_eq!(settings.at_launch, LaunchLibrary::Last);

    std::fs::write(&file, b"{not json").unwrap();
    let before = settings.clone();
    assert!(matches!(carry_over_recent_catalogs(&mut settings, &file), CarryOver::Skipped(_)));
    assert_eq!(settings, before);
    assert!(!file.exists());
    assert_eq!(carry_over_recent_catalogs(&mut settings, &file), CarryOver::Nothing);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn prompt_at_startup_sets_at_launch() {
    use crate::panels::library_problem::{Launch, launch_plan};
    use crate::state::LaunchLibrary;
    let root = temp("prompt");
    let mut app = app_in(&root.join("Lib"));
    let r = app.run("catalog.promptAtStartup", json!({"on": true})).unwrap();
    assert_eq!(r, json!({"promptAtStartup": true, "atLaunch": "ask"}));
    assert_eq!(app.ui.settings.at_launch, LaunchLibrary::Ask);
    assert_eq!(launch_plan(false, None, None, Some(&app.ui.settings), None), Launch::Ask);
    app.run("catalog.promptAtStartup", json!({"on": false})).unwrap();
    assert_eq!(app.ui.settings.at_launch, LaunchLibrary::Last);

    assert_eq!(app.run("catalog.promptAtStartup", json!({})).unwrap()["promptAtStartup"], true);
    assert_eq!(app.ui.settings.at_launch, LaunchLibrary::Ask);
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn choose_library_opens_the_launch_list() {
    let root = temp("chooser");
    let mut app = app_in(&root.join("Lib"));
    app.ui.settings.recent_libraries = vec![root.join("Lib").to_string_lossy().into_owned()];
    app.run("catalog.chooser", json!({})).unwrap();
    let c = app.library_problem.as_ref().and_then(|p| p.chooser.clone()).expect("the launch list");
    assert_eq!(c.over, Some(app.session.library_generation()), "over the open library");
    assert_eq!(c.libraries.len(), 1);
    assert!(app.catalog_ui.dialog.is_none(), "no second chooser");
    app.run("catalog.chooser", json!({})).expect("already up: nothing to do");
    assert!(app.library_problem.as_ref().is_some_and(|p| p.chooser.is_some()));

    use crate::panels::library_problem::LibraryProblem;
    app.library_problem = Some(LibraryProblem::new(root.join("Gone").to_string_lossy(), "not found"));
    assert!(app.run("catalog.chooser", json!({})).is_err(), "the failure window waits for its answer");
    assert!(app.library_problem.as_ref().is_some_and(|p| p.chooser.is_none() && !p.dismissed), "left as it was");
    app.library_problem.as_mut().unwrap().dismissed = true;
    assert!(app.run("catalog.chooser", json!({})).is_err(), "a temporary session stays one");
    assert!(app.library_problem.as_ref().is_some_and(LibraryProblem::saves_nothing), "still saves nothing");
    app.library_problem = None;
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// Command ids of File's catalog items (Open Recent's and Catalog's included).
fn file_libraries_ids(app: &LccApp) -> Vec<String> {
    use crate::menubar::MenuNode;
    let bar = crate::menubar::menu_bar(app);
    let file = &bar.iter().find(|(t, _)| t == "File").unwrap().1;
    // File's catalog group: its items, plus the Open Recent and Catalog submenus'
    let sub = |name: &str| {
        let children = file.iter().find_map(|n| match n {
            MenuNode::Submenu { label, children } if label == name => Some(children.clone()),
            _ => None,
        });
        let Some(children) = children else { panic!("no {name} submenu in {file:?}") };
        children
    };
    let (recent, catalog) = (sub("Open Recent"), sub("Catalog"));
    file.iter().chain(&recent).chain(&catalog).filter_map(|n| if let MenuNode::Item { id, .. } = n { Some(id.clone()) } else { None }).collect()
}

/// Issue #871 (AC-5): the desktop's File ▸ Catalog backs the library up (into its backup folder) and says where; a
/// host with its own backup (web build) shows only that one.
#[test]
fn file_libraries_backs_up_the_library_on_the_desktop() {
    let root = temp("backup");
    let mut app = app_in(&root.join("Lib"));
    let ids = file_libraries_ids(&app);
    assert!(ids.iter().any(|i| i == "catalog.backup"), "{ids:?}");
    assert!(!ids.iter().any(|i| i == "file.backupLibrary"), "{ids:?}");
    let r = app.run("catalog.backup", json!({})).unwrap();
    let backup = r["backup"].as_str().expect("where it went");
    assert!(std::path::Path::new(backup).is_dir(), "{r}");
    assert!(app.ui.toasts.iter().any(|t| t.text.contains(backup)), "a toast says where: {:?}", app.ui.toasts);
    app.services.backup_library = Some(Box::new(|_: &mut lcc_engine::Session| Ok(json!({}))));
    let ids = file_libraries_ids(&app);
    assert!(ids.iter().any(|i| i == "file.backupLibrary") && !ids.iter().any(|i| i == "catalog.backup"), "{ids:?}");
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn catalog_dialogs_open_and_settings_apply() {
    let root = temp("dialogs");
    let mut app = app_in(&root.join("Lib"));
    app.run("dialog.catalogSettings", json!({})).unwrap();
    let Some(CatalogDialog::Settings { settings }) = app.catalog_ui.dialog.clone() else { panic!("settings dialog") };
    assert_eq!(settings["backup"], "weekly", "{settings}");
    assert_eq!(settings["backupGenfill"], true, "generative fills are in backups until the user says otherwise: {settings}");
    app.run("catalog.settings", json!({"backup": "daily", "backupGenfill": false, "previews": {"discardFull": "week"}})).unwrap();
    let info = app.run("catalog.info", json!({})).unwrap();
    assert_eq!(info["settings"]["backup"], "daily");
    assert_eq!(info["settings"]["backupGenfill"], false);
    assert_eq!(info["settings"]["previews"]["discardFull"], "week");

    app.run("dialog.exportCatalog", json!({})).unwrap();
    assert!(matches!(app.catalog_ui.dialog, Some(CatalogDialog::ExportCatalog { .. })));
    let out = root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let r = app.run("catalog.export", json!({"parent": out.to_string_lossy(), "name": "Copy", "scope": "all"})).unwrap();
    app.run("dialog.importCatalog", json!({"path": r["entry"]})).unwrap();
    let Some(CatalogDialog::ImportCatalog { plan: Ok(plan), .. }) = app.catalog_ui.dialog.clone() else { panic!("import preview") };
    assert_eq!(plan["unchanged"].as_u64(), Some(0), "demo photos don't match by path: {plan}");
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_metadata_asks_before_overwriting_catalog_changes() {
    let root = temp("xmp");
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120, 150, 255]; 64] };
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(src.join("a.png"), png).unwrap();
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(root.join("Lib"), false).unwrap();
    let mut app = LccApp::new(s, Services::default());
    app.run("library.import", json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = app.session.catalog.photos().next().unwrap().id.0;
    app.run("photo.saveMetadataToFile", json!({"ids": [id]})).unwrap();

    app.run("photo.readMetadataFromFile", json!({"ids": [id]})).unwrap();
    assert!(app.catalog_ui.dialog.is_none());
    app.run("photo.rate", json!({"ids": [id], "rating": 5})).unwrap();
    let r = app.run("photo.readMetadataFromFile", json!({"ids": [id]})).unwrap();
    assert_eq!(r["confirm"], "dialog", "{r}");
    assert!(matches!(app.catalog_ui.dialog, Some(CatalogDialog::XmpConflict { affected: 1, .. })));
    assert_eq!(app.session.catalog.photos().next().unwrap().rating, 5, "nothing read yet");
    app.run("photo.readMetadataFromFile", json!({"ids": [id], "confirmed": true})).unwrap();
    assert_eq!(app.session.catalog.photos().next().unwrap().rating, 0);
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn welcome_creates_a_catalog_with_or_without_samples() {
    let root = temp("welcome");
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    app.run("catalog.welcome", json!({})).unwrap();
    assert!(matches!(&app.catalog_ui.dialog, Some(CatalogDialog::Welcome { demo: false, name, .. }) if name == lcc_brand::LIBRARY_DEFAULT));
    app.run("catalog.new", json!({"parent": root.to_string_lossy(), "name": "Plain", "demo": false})).unwrap();
    assert!(app.session.catalog.is_empty());
    assert!(app.catalog_ui.dialog.is_none());
    app.run("catalog.new", json!({"parent": root.to_string_lossy(), "name": "Samples", "demo": true})).unwrap();
    assert!(!app.session.catalog.is_empty(), "sample photos when asked for");
    assert_eq!(app.session.catalog_dir(), Some(root.join("Samples").as_path()));
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn library_problems_are_worded_by_their_cause() {
    use crate::panels::library_problem::{LibraryProblem, ProblemKind};
    let root = temp("problems");
    let here = root.to_string_lossy().to_string();

    let foreign = root.join("Upstream Library");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("catalog.snap"), "{\"format\":\"upstream-catalog\",\"version\":6,\"seq\":0,\"catalog\":{}}\n").unwrap();
    let mut s = lcc_engine::Session::new().with_fs();
    let e = s.open_library(&foreign, false).unwrap_err().to_string();
    let p = LibraryProblem::new(foreign.to_string_lossy(), e.clone());
    assert_eq!(p.kind(), ProblemKind::Foreign, "{e}");
    assert!(!e.to_lowercase().contains("corrupt"), "{e}");
    for kind in [ProblemKind::Foreign, ProblemKind::InUse, ProblemKind::Newer, ProblemKind::Missing, ProblemKind::Permission, ProblemKind::Other] {
        let words = format!("{} {}", kind.title(), kind.advice()).to_lowercase();
        assert!(!words.contains("corrupt") && !words.contains("damaged"), "{kind:?}: {words}");
    }
    assert!(ProblemKind::Damaged.title().contains("damaged"));
    assert_eq!(ProblemKind::of(&here, "corrupt catalog data: catalog.redb: DB corrupted"), ProblemKind::Damaged);
    assert_eq!(ProblemKind::of(&here, "This library is already open in app (pid 7). Close it there first."), ProblemKind::InUse);
    assert_eq!(ProblemKind::of(&here, "this library was written by a newer version of the app (v9)"), ProblemKind::Newer);
    assert_eq!(ProblemKind::of(&here, "catalog storage: Permission denied (os error 13)"), ProblemKind::Permission);
    assert_eq!(ProblemKind::of(&root.join("gone").to_string_lossy(), "catalog storage: something"), ProblemKind::Missing);
    assert_eq!(ProblemKind::of(&here, "something else"), ProblemKind::Other);
    assert_eq!(ProblemKind::of("", "no home"), ProblemKind::NoLocation);
    assert!(!ProblemKind::Foreign.retryable() && ProblemKind::InUse.retryable());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn refine_photos_asks_before_changing_flags() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services::default());
    let first = app.session.visible_cloned()[0];
    app.run("photo.flag", json!({"ids": [first.0], "flag": "pick"})).unwrap();
    let r = app.run("library.refine", json!({})).unwrap();
    assert_eq!(r["confirm"], "dialog", "{r}");
    assert!(matches!(app.catalog_ui.dialog, Some(CatalogDialog::Refine { .. })));
    assert_eq!(app.session.catalog.photo(first).unwrap().flag, lcc_catalog::Flag::Pick, "nothing changed yet");
    app.run("library.refine", json!({"confirmed": true})).unwrap();
    assert_eq!(app.session.catalog.photo(first).unwrap().flag, lcc_catalog::Flag::None);
}

/// File's catalog group in either layout: New and Open, Open Recent (only recent catalogs plus the list's own Remove /
/// Clear), then Catalog (everything acting on the open one).
#[test]
fn file_splits_recent_catalogs_from_the_actions_on_the_open_catalog() {
    use crate::menubar::MenuNode;
    let root = temp("file-split");
    let mut app = app_in(&root.join("First"));
    let mut groups = Vec::new();
    for modern in [false, true] {
        app.ui.modern.enabled = modern;
        let bar = crate::menubar::menu_bar(&app);
        let file = &bar.iter().find(|(t, _)| t == "File").expect("File menu").1;
        let heads: Vec<String> = file
            .iter()
            .filter(|n| !matches!(n, MenuNode::Separator))
            .take(4)
            .map(|n| match n {
                MenuNode::Item { id, .. } => id.clone(),
                MenuNode::Submenu { label, .. } => format!("{label} ▸"),
                MenuNode::Separator => String::new(),
            })
            .collect();
        assert_eq!(
            heads,
            ["app.newLibrary", "app.openLibrary", "Open Recent ▸", "Catalog ▸"],
            "File starts with the catalog group (modern: {modern})"
        );
        let ids = |label: &str| -> Vec<String> {
            let Some(MenuNode::Submenu { children, .. }) = file.iter().find(|n| matches!(n, MenuNode::Submenu { label: l, .. } if l == label)) else {
                panic!("no {label} submenu (modern: {modern})");
            };
            children
                .iter()
                .filter_map(|n| match n {
                    MenuNode::Item { id, .. } => Some(id.clone()),
                    MenuNode::Submenu { label, .. } => Some(format!("{label} ▸")),
                    MenuNode::Separator => None,
                })
                .collect()
        };
        let recent = ids("Open Recent");
        for id in &recent {
            assert!(
                ["app.openLibrary", "app.recentLibraries", "app.clearRecentLibraries", "Remove from List ▸"].contains(&id.as_str()),
                "Open Recent holds only recent catalogs and the list's own items, found {id} (modern: {modern})"
            );
        }
        let catalog = ids("Catalog");
        for id in ["dialog.exportCatalog", "catalog.backup", "catalog.checkIntegrity", "library.compact", "app.renameLibrary", "app.revealCatalog"] {
            assert!(catalog.iter().any(|c| c == id), "Catalog ▸ lists {id} (modern: {modern}): {catalog:?}");
        }
        let reveal = file.iter().find_map(|n| match n {
            MenuNode::Submenu { label, children, .. } if label == "Catalog" => children.iter().find_map(|c| match c {
                MenuNode::Item { id, label, .. } if id == "app.revealCatalog" => Some(label.clone()),
                _ => None,
            }),
            _ => None,
        });
        assert_eq!(
            reveal.as_deref(),
            Some(crate::i18n::tr(crate::menus::catalog_reveal_label())),
            "Catalog ▸ names the file manager (modern: {modern})"
        );
        assert_ne!(reveal.as_deref(), Some(crate::i18n::tr(crate::menus::reveal_label())), "worded apart from Photo ▸ Show in Finder");
        assert!(!file.iter().any(|n| matches!(n, MenuNode::Submenu { label, .. } if label == "Libraries")), "no Libraries submenu is left");
        groups.push((heads, recent, catalog));
    }
    assert_eq!(groups[0], groups[1], "the Modern and Classic layouts share one File catalog group");
}

/// A library whose restore did not finish gets its own window kind, read from the folder's journal (a fact of the folder,
/// not something found in the error's words), and Try Again is no help for it.
#[test]
fn a_library_whose_restore_did_not_finish_is_a_kind_of_its_own() {
    use crate::panels::library_problem::{LibraryProblem, ProblemKind};
    use lcc_catalog::restore_journal::{self as rj, Direction, FORMAT, RestoreJournal, Restored};
    let dir = lcc_testkit::TempDir::new("lc-problem-restore");
    let here = dir.path().to_string_lossy().into_owned();
    assert_eq!(LibraryProblem::new(here.clone(), "something else").kind(), ProblemKind::Other);
    let mut j = RestoreJournal {
        format: FORMAT,
        stamp: "2026-12-15 120000".to_string(),
        backup: "a backup".to_string(),
        direction: Direction::Forward,
        targets: Vec::new(),
        installing: false,
        restored: Some(Restored::default()),
    };
    rj::write(dir.path(), &j).unwrap();
    let p = LibraryProblem::new(here.clone(), "any words at all");
    assert_eq!(p.kind(), ProblemKind::RestoreUnfinished);
    assert!(!ProblemKind::RestoreUnfinished.retryable());
    assert_eq!(ProblemKind::RestoreUnfinished.id(), "restoreUnfinished");
    // a finished one is no problem of its own
    j.direction = Direction::Committed;
    rj::write(dir.path(), &j).unwrap();
    assert_eq!(LibraryProblem::new(here, "something else").kind(), ProblemKind::Other);
}

/// File ▸ Catalog ▸ Restore Catalog from Backup… on the desktop opens a window listing the library's backups, newest chosen, with
/// the plan of restoring it; its Restore button starts the restore beside the session, and the frame's hold waits for it, opens the
/// library again and drops what the interface held of the other one. A host with a restore of its own (the web build) has
/// that menu item instead.
#[test]
fn the_restore_window_lists_the_backups_and_restores_beside_the_session() {
    let root = temp("restore-window");
    let mut app = app_in(&root.join("Lib"));
    let ids = file_libraries_ids(&app);
    assert!(ids.iter().any(|i| i == "dialog.restoreCatalog") && !ids.iter().any(|i| i == "file.restoreLibrary"), "{ids:?}");
    let before = app.session.catalog.len();
    // no backup yet: the window says so and offers nothing to restore
    app.run("dialog.restoreCatalog", json!({})).unwrap();
    let Some(CatalogDialog::RestoreCatalog(c)) = app.catalog_ui.dialog.clone() else { panic!("the restore window") };
    assert!(c.backups.is_empty() && c.plan.is_none());
    let made = app.run("catalog.backup", json!({})).unwrap();
    let backup = made["backup"].as_str().unwrap().to_string();
    // a photo more than the backup has
    let extra = root.join("extra.png");
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[40, 90, 200, 255]; 64] };
    std::fs::write(&extra, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    app.run("library.import", json!({"paths": [extra.to_string_lossy()]})).unwrap();
    assert_eq!(app.session.catalog.len(), before + 1);

    app.run("dialog.restoreCatalog", json!({})).unwrap();
    let Some(CatalogDialog::RestoreCatalog(c)) = app.catalog_ui.dialog.clone() else { panic!("the restore window") };
    assert_eq!((c.backups.len(), c.selected), (1, 0));
    assert_eq!(c.backups[0]["path"].as_str(), Some(backup.as_str()));
    let plan = c.plan.expect("the plan of the newest backup").expect("a plan, not an error");
    assert_eq!((plan["confirm"].as_bool(), plan["relation"].as_str()), (Some(false), Some("consistent")));
    assert_eq!(app.session.catalog.len(), before + 1, "showing the plan changes nothing");

    // its Restore button
    // while an import is running a restore waits, as a switch of catalogs does: its batches would land in the restored one
    crate::import::start_paths(&mut app, vec![root.to_string_lossy().into_owned()]).unwrap();
    assert!(app.import.is_some() || app.scan.is_some(), "setup: an import is running");
    for (id, p) in [("catalog.restoreStart", json!({"backup": backup, "confirm": true})), ("catalog.restoreUndo", json!({}))] {
        let e = app.run(id, p).unwrap_err();
        assert!(e.contains("import"), "{id}: {e}");
    }
    assert!(!app.session.restore_running() && app.session.library.is_some());
    (app.import, app.scan) = (None, None);

    app.run("catalog.restoreStart", json!({"backup": backup, "keepCaches": true, "confirm": true})).unwrap();
    assert!(app.session.restore_running() && app.session.library.is_none(), "the library is closed while the task runs");
    // on macOS the close button leaves the app running, so during a restore it does nothing rather than quit
    #[cfg(target_os = "macos")]
    assert!(app.close_opens_catalogs() && !app.quit_after_restore);
    // a quit waits for the restore rather than put up a question nobody can see
    assert!(!crate::panels::notices::may_close(&mut app));
    assert!(app.quit_after_restore && app.quit_prompt.is_none());
    // nothing else opens in this session meanwhile
    let e = app.run("app.openLibrary", json!({"path": root.join("another").to_string_lossy()})).unwrap_err();
    assert!(e.contains("restore"), "{e}");
    assert!(app.session.library.is_none() && !root.join("another/catalog.redb").exists());
    let ctx = egui::Context::default();
    let mut waited = 0;
    while crate::restore_ui::hold(&mut app, &ctx) {
        waited += 1;
        assert!(waited < 6000, "the restore did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!app.session.restore_running() && app.session.library.is_some(), "the library is open again");
    assert_eq!(app.session.catalog.len(), before, "the catalog is the backup's");
    assert!(app.library_problem.is_none());
    assert!(app.ui.toasts.iter().any(|t| t.text.contains("restored")), "{:?}", app.ui.toasts);
    // and it is undone from Catalog Settings
    app.run("dialog.catalogSettings", json!({})).unwrap();
    let Some(CatalogDialog::Settings { settings }) = app.catalog_ui.dialog.clone() else { panic!("settings") };
    assert!(settings["lastRestore"].is_string(), "{settings}");
    app.run("catalog.restoreUndo", json!({})).unwrap();
    assert_eq!(app.session.catalog.len(), before + 1);

    // a host with a restore of its own shows that one instead
    app.services.restore_library = Some(Box::new(|_: &mut lcc_engine::Session| Ok(json!({}))));
    let ids = file_libraries_ids(&app);
    assert!(ids.iter().any(|i| i == "file.restoreLibrary") && !ids.iter().any(|i| i == "dialog.restoreCatalog"), "{ids:?}");
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// A restore that stopped half way, finished or rolled back from the problem window, opens the library again.
#[test]
fn the_problem_window_finishes_or_rolls_back_a_restore_that_stopped() {
    use lcc_catalog::restore_journal::{self as rj, Direction, FORMAT, Kind, RestoreJournal, Restored, Target};
    let root = temp("restore-problem");
    let lib = root.join("Lib");
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let photos = s.catalog.len();
    s.close_library().unwrap();
    drop(s);
    std::fs::write(lib.join("people.json"), b"1").unwrap();
    let journal = RestoreJournal {
        format: FORMAT,
        stamp: "2026-12-15 120000".to_string(),
        backup: "a backup".to_string(),
        direction: Direction::Forward,
        targets: vec![Target { path: "people.json".into(), kind: Kind::Replace, original: true, folder: false, bytes: 1, files: 1 }],
        installing: false,
        restored: Some(Restored::default()),
    };
    rj::write(&lib, &journal).unwrap();
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    app.library_problem = Some(crate::panels::library_problem::LibraryProblem::new(lib.to_string_lossy().into_owned(), "a restore did not finish"));
    assert!(app.library_problem.as_ref().is_some_and(|p| p.restore_unfinished));
    crate::panels::library_problem::choose_for_test(&mut app, "rollBackRestore");
    assert!(app.library_problem.is_none(), "{:?}", app.library_problem);
    assert_eq!(app.session.catalog.len(), photos, "the library opened again");
    assert!(!lcc_catalog::restore_journal::unfinished(&lib));
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// The restore command the window runs replaces the catalog, so it wants `confirm` and the plan that was shown.
#[test]
fn starting_a_restore_needs_confirm_and_the_plan_that_was_shown() {
    let root = temp("restore-confirm");
    let lib = root.join("lib");
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
    app.session.open_library(&lib, false).unwrap();
    let made = app.run("catalog.backup", json!({})).unwrap()["backup"].as_str().unwrap().to_string();
    let e = app.run("catalog.restoreStart", json!({"backup": made})).unwrap_err();
    assert!(e.contains("confirm"), "{e}");
    let e = app.run("catalog.restoreStart", json!({"backup": made, "confirm": true, "expect": "0000000000000000"})).unwrap_err();
    assert!(e.contains("not the one that was shown"), "{e}");
    assert!(!app.session.restore_running() && app.session.library.is_some());

    // a folder that looks for backups and finds none says where it looked
    app.run("catalog.settings", json!({"backupDir": root.join("nowhere").to_string_lossy()})).unwrap();
    app.run("dialog.restoreCatalog", json!({})).unwrap();
    let Some(CatalogDialog::RestoreCatalog(c)) = app.catalog_ui.dialog.clone() else { panic!("the restore window") };
    assert!(c.backups.is_empty() && c.folder.ends_with("nowhere"), "{c:?}");
    let _ = app.session.close_library();
    let _ = std::fs::remove_dir_all(&root);
}

/// The problem window of a catalog that won't open offers what its folder can do: undo a restore, restore a backup.
#[test]
fn the_problem_window_of_a_catalog_that_will_not_open_knows_it_has_backups() {
    let root = temp("restore-offers");
    let lib = root.join("lib");
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(&lib, false).unwrap();
    session.execute("catalog.backup", &json!({})).unwrap();
    session.close_library().unwrap();
    let problem = crate::panels::library_problem::LibraryProblem::new(lib.to_string_lossy().into_owned(), "it will not open");
    assert!(problem.has_backups && !problem.can_undo_restore && !problem.restore_unfinished, "{problem:?}");
    let other = crate::panels::library_problem::LibraryProblem::new(root.join("none").to_string_lossy().into_owned(), "gone");
    assert!(!other.has_backups && !other.can_undo_restore);
    let _ = std::fs::remove_dir_all(&root);
}

/// A restore that does not happen says why, leaves the catalog open as it was, and drops a quit asked for while it ran,
/// so the reason can be read.
#[test]
fn a_restore_that_fails_says_why_and_the_app_stays_open() {
    let root = temp("restore-failed");
    let mut app = app_in(&root.join("Lib"));
    let before = app.session.catalog.len();
    let not_a_backup = root.join("empty-backup");
    std::fs::create_dir_all(&not_a_backup).unwrap();
    app.run("catalog.restoreStart", json!({"backup": not_a_backup.to_string_lossy(), "confirm": true})).unwrap();
    assert!(app.session.restore_running());
    assert!(!crate::panels::notices::may_close(&mut app));
    let ctx = egui::Context::default();
    let mut waited = 0;
    while crate::restore_ui::hold(&mut app, &ctx) {
        waited += 1;
        assert!(waited < 6000, "the restore did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(app.session.library.is_some() && !app.session.restore_running(), "open again");
    assert_eq!(app.session.catalog.len(), before);
    assert!(app.library_problem.is_none(), "nothing moved: {:?}", app.library_problem);
    assert!(app.ui.toasts.iter().any(|t| t.kind == crate::ToastKind::Error), "{:?}", app.ui.toasts);
    assert!(!app.ui.quit && !app.quit_after_restore && app.quit_prompt.is_none(), "the quit is dropped");
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// An undo that is refused changes nothing; one that brings back a catalog that will not open leaves no catalog open, and
/// the window that says what was left comes up.
#[test]
fn an_undo_that_leaves_the_catalog_unopenable_puts_up_the_problem_window() {
    let root = temp("restore-undo-fails");
    let lib = root.join("Lib");
    let mut app = app_in(&lib);
    // there is no restore to undo yet
    assert!(app.run("catalog.restoreUndo", json!({})).is_err());
    assert!(app.session.library.is_some() && app.library_problem.is_none(), "{:?}", app.library_problem);
    let backup = app.run("catalog.backup", json!({})).unwrap()["backup"].as_str().unwrap().to_string();
    app.session.close_library().unwrap();
    // a session that holds no library, as after one that failed to open (closing only saves; this lets the library go)
    app.session = lcc_engine::Session::new().with_fs();
    // restored over a catalog that will not open, then undone: the damaged store comes back
    std::fs::write(lib.join("catalog.redb"), b"not a store").unwrap();
    let library = lib.to_string_lossy().to_string();
    app.session.execute("catalog.restore", &json!({"library": library, "backup": backup, "confirm": true})).unwrap();
    assert!(app.session.library.is_some() && app.library_problem.is_none(), "restored and open: {:?}", app.library_problem);
    let e = app.run("catalog.restoreUndo", json!({"library": library})).unwrap_err();
    assert!(e.contains("can't be opened"), "{e}");
    assert!(app.session.library.is_none());
    let problem = app.library_problem.as_ref().expect("the window of a catalog left closed");
    assert!(problem.path.ends_with("Lib") && problem.error.contains("can't be opened"), "{problem:?}");
    let _ = std::fs::remove_dir_all(&root);
}
