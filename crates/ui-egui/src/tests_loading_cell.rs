use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_engine::Session;

use crate::headless::{Headless, RenderGate};
use crate::render::Slot;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const SETTLE: Duration = Duration::from_secs(60);

/// Twelve photos whose files are there but can't be read (a missing file would carry the missing-photo badge, which
/// is a "!" of its own), with every thumbnail render held until the returned gate opens, and then failed (as an
/// unreadable file's would): the cells are loading, then unreadable, at the test's say.
fn app_with_held_thumbnails(view: ViewMode) -> (Headless, Rc<Cell<bool>>) {
    // (the photos have no source colour, so a background reader starts on them and `settle` waits for it)
    lcc_engine::sched::dont_wait_for_other_screens();
    let mut s = Session::new();
    let dir = std::env::temp_dir().join(format!("lc-loading-cell-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..12u64 {
        let file = dir.join(format!("IMG_{i:03}.jpg"));
        std::fs::write(&file, b"not a picture").unwrap();
        let path = file.to_string_lossy().to_string();
        let p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:03}.jpg"), "JPEG", 6000, 4000, "2026-01-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut h = Headless::new(LccApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    h.app.ui.thumb_size = 160.0;
    h.app.ui.view = view;
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(RenderGate::failing(open.clone(), |s| matches!(s, Slot::Thumb(_) | Slot::ThumbQuick(_)))));
    (h, open)
}

fn ids(h: &Headless, prefix: &str) -> Vec<String> {
    h.app.widgets.iter().filter(|(w, _)| w.starts_with(prefix)).map(|(w, _)| w.clone()).collect()
}

fn first_grid_frame(h: &mut Headless) {
    for _ in 0..20 {
        h.step();
        if !ids(h, "thumb:").is_empty() {
            return;
        }
    }
    panic!("the grid was never drawn");
}

#[test]
fn a_cell_still_loading_differs_from_one_that_failed() {
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let (mut h, open) = app_with_held_thumbnails(view);
        first_grid_frame(&mut h);
        let loading = ids(&h, "badge:loading:");
        assert!(loading.len() >= 6, "{view:?}: the cells on screen are loading: {loading:?}");
        assert!(!h.painted_text().iter().any(|t| t == "!"), "{view:?}: none of them has failed yet");

        open.set(true);
        assert!(h.settle(SETTLE));
        assert!(ids(&h, "badge:loading:").is_empty(), "{view:?}: the cue goes once the failure is known: {:?}", ids(&h, "badge:loading:"));
        assert!(h.painted_text().iter().any(|t| t == "!"), "{view:?}: an unreadable cell says so");
    }
}

#[test]
fn the_filmstrip_tells_loading_from_unreadable_too() {
    let (mut h, open) = app_with_held_thumbnails(ViewMode::PhotoGrid);
    let r = h.request("ui.set", serde_json::json!({"view": "detail"}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(!ids(&h, "film:badge:loading:").is_empty(), "the tiles are loading: {:?}", ids(&h, "film:"));
    open.set(true);
    assert!(h.settle(SETTLE));
    assert!(ids(&h, "film:badge:loading:").is_empty(), "gone once the failure is known");
}

#[test]
fn a_filmstrip_tile_asks_for_its_thumbnail_before_it_reads_an_old_failure() {
    let (mut h, _open) = app_with_held_thumbnails(ViewMode::Detail);
    for i in 1..=12u64 {
        h.app.renderer.record_failure_for_test(Slot::ThumbQuick(PhotoId(i)), PhotoId(i));
    }

    let mut drawn = false;
    for _ in 0..20 {
        h.step();
        if !ids(&h, "film:").is_empty() {
            drawn = true;
            break;
        }
    }
    assert!(drawn, "the strip is drawn");
    assert!(!h.painted_text().iter().any(|t| t == "!"), "no tile says it can't be opened on an old failure");
}

#[test]
fn the_smallest_square_cells_still_show_the_loading_cue() {
    let (mut h, _open) = app_with_held_thumbnails(ViewMode::SquareGrid);
    h.app.ui.thumb_size = crate::state::THUMB_SIZE_MIN;
    first_grid_frame(&mut h);
    let cues = ids(&h, "badge:loading:");
    assert!(!cues.is_empty(), "the cells on screen are loading and say so: {:?}", ids(&h, "thumb:"));
    for id in cues {
        let photo = id.trim_start_matches("badge:loading:");
        let cue = h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| *r).unwrap();
        let cell = h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{photo}")).map(|(_, r)| *r).unwrap();
        assert!(cell.contains_rect(cue), "{cue:?} in {cell:?}");
    }
}
