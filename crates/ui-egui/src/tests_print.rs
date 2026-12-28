use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(30);

fn demo(services: Services) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
}

/// Scrolls the column holding `id` until it is mid-window, then clicks it.
fn click_in_view(h: &mut Headless, id: &str) {
    let r = rect(h, id);
    let middle = 450.0;
    let moved = h.request("ui.move", json!({"x": r.center().x, "y": middle}), T);
    assert_eq!(moved["ok"], true, "{id}: {moved}");
    let scrolled = h.request("ui.scroll", json!({"dy": middle - r.center().y}), T);
    assert_eq!(scrolled["ok"], true, "{id}: {scrolled}");
    h.settle(T);
    click(h, id);
}

fn drag(h: &mut Headless, id: &str, dx: f32, dy: f32) {
    let r = h.request("ui.dragWidget", json!({"id": id, "dx": dx, "dy": dy, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
}

fn cmd(h: &mut Headless, id: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
    r["result"].clone()
}

fn media_box(pdf: &[u8]) -> (f64, f64) {
    let text = String::from_utf8_lossy(pdf);
    let at = text.find("/MediaBox [").expect("a MediaBox") + "/MediaBox [".len();
    let nums: Vec<f64> = text[at..].split(']').next().unwrap().split_whitespace().map(|v| v.parse().unwrap()).collect();
    (nums[2], nums[3])
}

/// Services whose save dialog answers `Print.pdf` (the requests kept) and whose writer keeps the bytes.
fn printing_services() -> (Services, Arc<Mutex<Vec<crate::pick::PickRequest>>>, Arc<Mutex<Vec<u8>>>) {
    let asked = Arc::new(Mutex::new(Vec::<crate::pick::PickRequest>::new()));
    let requests = asked.clone();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let written = bytes.clone();
    let services = Services {
        picker: Some(Box::new(move |req| {
            requests.lock().unwrap().push(req);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok(vec!["Print.pdf".into()])).unwrap();
            Ok(rx)
        })),
        write_shared: Some(Arc::new(move |path, data| {
            assert_eq!(path, "Print.pdf");
            *written.lock().unwrap() = data.to_vec();
            Ok(())
        })),
        ..Default::default()
    };
    (services, asked, bytes)
}

/// Steps until the print has written its file (the save dialog answers on a later frame).
fn wait_for_print(h: &mut Headless, bytes: &Arc<Mutex<Vec<u8>>>) {
    let done = |h: &Headless| !h.app.print.busy && !bytes.lock().unwrap().is_empty();
    assert!(h.step_until(Duration::from_secs(60), done), "the print did not finish: {:?}", h.app.print.last);
    let last = h.app.print.last.clone().unwrap_or_default();
    assert!(last.get("error").is_none(), "{last}");
}

/// #2065: File ▸ Print… (⌘P) and Print ▸ Print… are the Print module: from another module they
/// open it; in it they run its Print button. There is no Print dialog any more.
#[test]
fn file_print_opens_the_print_module_then_prints_from_it() {
    let (services, asked, bytes) = printing_services();
    let mut h = demo(services);
    assert_ne!(h.app.ui.module, ModuleId::Print);
    assert!(crate::menus::ui_enabled(&h.app, "dialog.print"));
    cmd(&mut h, "dialog.print", json!({}));
    assert_eq!(h.app.ui.module, ModuleId::Print, "⌘P opens the Print module");
    assert!(h.app.ui.dialog.is_none(), "no Print dialog");
    assert!(has(&h, "print:page"), "the module's page is on screen");
    assert!(asked.lock().unwrap().is_empty(), "opening the module prints nothing");

    cmd(&mut h, "printui.template", json!({"name": "2×2 Cells"}));
    cmd(&mut h, "printui.pageSetup", json!({"paper": "5x7", "landscape": true}));
    cmd(&mut h, "printui.set", json!({"settings": {"job": {"dpi": 72}}}));
    cmd(&mut h, "dialog.print", json!({}));
    wait_for_print(&mut h, &bytes);
    assert_eq!(asked.lock().unwrap()[0].file_name.as_deref(), Some("Print.pdf"));
    let b = bytes.lock().unwrap();
    assert!(b.starts_with(b"%PDF-"));
    let (pw, ph) = media_box(&b);
    assert!((pw - 504.0).abs() < 1.0 && (ph - 360.0).abs() < 1.0, "7 x 5 in, got {pw} x {ph} pt");
}

/// Print to PDF (`app.print`) is the module's PDF output, whatever its Print Job destination says.
#[test]
fn print_to_pdf_is_the_modules_pdf_output() {
    let (services, asked, bytes) = printing_services();
    let mut h = demo(services);
    cmd(&mut h, "printui.template", json!({"name": "4×5 Contact Sheet"}));
    cmd(&mut h, "printui.set", json!({"settings": {"destination": "printer", "job": {"dpi": 72}}}));
    assert!(crate::menus::ui_enabled(&h.app, "app.print"));
    cmd(&mut h, "app.print", json!({}));
    wait_for_print(&mut h, &bytes);
    assert_eq!(asked.lock().unwrap().len(), 1, "a save dialog, not a printer");
    assert!(bytes.lock().unwrap().starts_with(b"%PDF-"));
    assert_eq!(h.app.print.settings.destination, lcc_print::Destination::Printer, "the module's own destination is kept");
    // a print already running: refused, not queued
    h.app.print.busy = true;
    assert!(!crate::menus::ui_enabled(&h.app, "app.print"));
    let r = h.request("engine.execute", json!({"command": "app.print", "params": {"path": "Again.pdf"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    h.app.print.busy = false;
}

/// Picture and Custom Packages print Cut Guides (Off, Lines, Crop Marks) instead of the page's
/// Crop Marks, which Single Image / Contact Sheet keeps.
#[test]
fn packages_offer_cut_guides_and_single_image_crop_marks() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    click(&mut h, "print:style:0");
    assert!(has(&h, "print:cropMarks") && !has(&h, "print:cutGuides:Lines"));
    click(&mut h, "print:style:1");
    assert!(!has(&h, "print:cropMarks"), "a package has no page crop marks");
    // a Crop Marks setting saved with it (or left from Single Image) changes nothing the panel hides
    cmd(&mut h, "printui.set", json!({"settings": {"options": {"cropMarks": true}}}));
    assert!(!has(&h, "print:cropMarks") && h.app.print.settings.options.crop_marks && !h.app.print.settings.page_crop_marks());
    for (label, want) in [("Lines", lcc_print::CutGuides::Lines), ("Crop Marks", lcc_print::CutGuides::CropMarks), ("Off", lcc_print::CutGuides::Off)]
    {
        click_in_view(&mut h, &format!("print:cutGuides:{label}"));
        assert_eq!(h.app.print.settings.options.cut_guides, want, "{label}");
    }
    // the guides are in the pages the preview and the print draw
    cmd(&mut h, "printui.set", json!({"settings": {"options": {"cutGuides": "lines"}}}));
    let doc = h.app.print.settings.build(&["1".to_string()]).unwrap();
    assert!(doc.pages[0].cells.iter().any(|c| matches!(c.kind, lcc_layout::CellKind::Graphic(_))));
    let r = h.request("engine.execute", json!({"command": "printui.set", "params": {"settings": {"options": {"cutGuides": "dotted"}}}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

/// The Guides panel's Snap: Grid puts a dragged Custom Package cell on the grid.
#[test]
fn custom_package_cells_snap_to_the_grid() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    click(&mut h, "print:style:2");
    // the Guides panel is in the left column
    h.app.ui.left_panel = true;
    h.settle(T);
    click_in_view(&mut h, "print:snap:Grid");
    assert_eq!(h.app.print.snap, crate::print_ui::Snap::Grid);
    cmd(&mut h, "printui.guides", json!({"gridSize": 1, "unit": "in"}));
    let margin = h.app.print.settings.page.margins.left;
    // a cell well off the grid
    cmd(&mut h, "printui.cell", json!({"index": 0, "w": 2, "h": 2, "x": 1.3, "y": 1.3, "unit": "in"}));
    let cell = |h: &Headless| match &h.app.print.settings.layout {
        lcc_print::LayoutStyle::CustomPackage { pages } => pages[0].cells[0].rect,
        _ => panic!("not a custom package"),
    };
    let k = rect(&h, "print:page").width() / h.app.print.settings.page.size.w;
    let before = cell(&h);
    // about a fifth of an inch right: close to a grid line, which it lands on
    drag(&mut h, "print:cell:0", 0.2 * 72.0 * k, 0.0);
    let after = cell(&h);
    let off_grid = ((after.x - margin) / 72.0).fract();
    assert!(off_grid.abs() < 1e-3 || (1.0 - off_grid).abs() < 1e-3, "x {} is on the inch grid from the margin {margin}", after.x);
    assert!(after.x != before.x);
    // Snap: Off leaves it where the pointer puts it, between grid lines (egui keeps the first
    // few points of a drag as its start threshold, so the move falls a little short)
    click_in_view(&mut h, "print:snap:Off");
    let at = cell(&h);
    drag(&mut h, "print:cell:0", 0.3 * 72.0 * k, 0.0);
    let x = cell(&h).x;
    let from_grid = ((x - margin) / 72.0).fract();
    assert!(x > at.x + 5.0 && from_grid > 0.05 && from_grid < 0.95, "unsnapped: {} → {x}", at.x);
}

/// A dropped `.lcprint` (the old dialog's templates) is refused with what to do instead, and
/// nothing is imported.
#[test]
fn a_dropped_lcprint_template_is_refused_with_what_to_do() {
    let dir = lcc_testkit::TempDir::new("lcc-drop-lcprint");
    let file = dir.join("Proofs.lcprint");
    std::fs::write(&file, b"{\"format\": \"lcprint\"}").unwrap();
    let mut h = demo(Services::default());
    let photos = h.app.session.catalog.photos().count();
    let r = h.request("ui.dropFiles", json!({"paths": [file.to_string_lossy()]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(h.app.ui.toasts.iter().any(|t| t.text.contains(".lcprint") && t.text.contains("Print module")), "{:?}", h.app.ui.toasts);
    assert_eq!(h.app.session.catalog.photos().count(), photos, "nothing imported");
}

#[test]
fn print_module_cells_in_cm_typed_and_resized_with_the_pointer() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    click(&mut h, "print:style:2");
    cmd(&mut h, "printui.guides", json!({"units": "cm"}));
    let st = cmd(&mut h, "printui.state", json!({}));
    assert_eq!(st["guides"]["units"], "cm");
    let custom = |h: &Headless| match &h.app.print.settings.layout {
        lcc_print::LayoutStyle::CustomPackage { pages } => pages[0].cells.iter().map(|c| c.rect).collect::<Vec<_>>(),
        _ => panic!("not a custom package"),
    };

    let r = cmd(&mut h, "printui.cell", json!({"index": 0, "w": 10, "h": 15, "x": 2, "y": 2}));
    assert_eq!(r["index"], 0);
    let c = custom(&h)[0];
    assert!((c.w - 10.0 / 2.54 * 72.0).abs() < 0.1 && (c.h - 15.0 / 2.54 * 72.0).abs() < 0.1, "{c:?}");

    click(&mut h, "print:cell:0");
    assert_eq!(h.app.print.selected, Some(0));
    assert!(has(&h, "print:resize:0"));
    let before = custom(&h)[0];
    drag(&mut h, "print:resize:0", 40.0, 30.0);
    let after = custom(&h)[0];
    assert!(after.w > before.w + 5.0 && after.h > before.h + 5.0, "{before:?} → {after:?}");
    assert_eq!((after.x, after.y), (before.x, before.y), "resizing keeps the corner it grows from");

    cmd(&mut h, "printui.cell", json!({"w": 5, "h": 5, "unit": "in"}));
    assert_eq!(custom(&h).len(), 2);
    assert!((custom(&h)[1].w - 360.0).abs() < 0.1);
    cmd(&mut h, "printui.cell", json!({"index": 0, "remove": true}));
    assert_eq!(custom(&h).len(), 1);
}

#[test]
fn print_cell_rejects_hostile_arguments() {
    let mut h = demo(Services::default());
    cmd(&mut h, "printui.template", json!({"name": "2×2 Cells"}));
    // each refusal is for the named reason (a typo in an argument would also be refused)
    let bad = |h: &mut Headless, p: Value, why: &str| {
        let r = h.request("engine.execute", json!({"command": "printui.cell", "params": p}), T);
        assert_eq!(r["ok"], false, "{p}: {r}");
        assert!(r.to_string().contains(why), "{p}: wanted {why:?} in {r}");
    };
    bad(&mut h, json!({"w": 2, "h": 2}), "cells are sized in Picture Package");
    cmd(&mut h, "module.print", json!({}));
    click(&mut h, "print:style:1");
    assert!(matches!(h.app.print.settings.layout, lcc_print::LayoutStyle::PicturePackage(_)));
    cmd(&mut h, "printui.cell", json!({"index": 0, "remove": true}));
    for (p, why) in [
        (json!({"w": 2}), "a new cell needs w and h"),
        (json!({"w": -1, "h": 2}), "w must be between"),
        (json!({"w": 1e30, "h": 2}), "w must be between"),
        (json!({"w": "x", "h": 2}), "w must be a number"),
        (json!({"w": 2, "h": 2, "unit": "furlong"}), "unknown unit"),
        (json!({"w": 2, "h": 2, "x": 1}), "places its cells itself"),
        (json!({"index": 99, "w": 2}), "no cell 99"),
        (json!({"index": -1, "remove": true}), "index must be a cell number"),
        (json!({"index": 99, "remove": true}), "no cell 99"),
    ] {
        bad(&mut h, p, why);
    }

    cmd(&mut h, "printui.cell", json!({"w": 10, "h": 15, "unit": "cm"}));
    assert!(has(&h, "print:removeCell:0"), "the new cell has its row in the panel");
    cmd(&mut h, "printui.cell", json!({"index": 0, "remove": true}));
    // a package holds at most MAX_CELLS cells: that many are added, one more is refused
    for _ in 0..crate::print_ui::MAX_CELLS {
        cmd(&mut h, "printui.cell", json!({"w": 1, "h": 1, "unit": "in"}));
    }
    bad(&mut h, json!({"w": 1, "h": 1}), &format!("at most {} cells", crate::print_ui::MAX_CELLS));
}

#[test]
fn print_module_follows_the_filmstrip_selection() {
    let mut h = demo(Services::default());
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    cmd(&mut h, "library.select", json!({"ids": [ids[0]]}));
    cmd(&mut h, "module.print", json!({}));
    assert!(h.settle(T));
    assert_eq!(crate::print_ui::job_photos(&mut h.app, false).iter().map(|p| p.0).collect::<Vec<_>>(), vec![ids[0]]);

    cmd(&mut h, "library.select", json!({"ids": [ids[1]]}));
    assert!(h.settle(T));
    assert_eq!(crate::print_ui::job_photos(&mut h.app, false).iter().map(|p| p.0).collect::<Vec<_>>(), vec![ids[1]]);

    cmd(&mut h, "library.select", json!({"ids": [ids[0], ids[2]]}));
    assert_eq!(crate::print_ui::job_photos(&mut h.app, false).iter().map(|p| p.0).collect::<Vec<_>>(), vec![ids[0], ids[2]]);

    cmd(&mut h, "library.select", json!({"ids": []}));
    assert!(crate::print_ui::job_photos(&mut h.app, false).len() >= ids.len());
}

#[test]
fn contact_sheet_paper_box_shows_the_label() {
    let mut h = demo(Services::default());
    h.app.ui.language = crate::i18n::Locale::En;
    for (paper, label) in [("a4", "A4"), ("letter", "Letter")] {
        let options = lcc_engine::creations::ContactSheetOptions { paper: paper.into(), ..Default::default() };
        h.app.ui.dialog = Some(Dialog::ContactSheet { options });
        h.settle(T);
        let text = h.painted_text();
        assert!(text.iter().any(|t| t == label), "{paper} not shown as {label}");
        assert!(!text.iter().any(|t| t == paper), "{paper} shown raw");
    }
}

/// On page 2 of a two-page Custom Package the handles, `printui.cell` and Clear Layout act on page 2,
/// and a cell dragged past the edge stays on the sheet.
#[test]
fn custom_package_edits_go_to_the_page_shown() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    let page = |x: f32| json!({"cells": [{"rect": {"x": x, "y": 72.0, "w": 144.0, "h": 144.0}, "type": "photo"}]});
    let mut settings = serde_json::to_value(&h.app.print.settings).unwrap();
    settings["layout"] = json!({"style": "customPackage", "pages": [page(72.0), page(288.0)]});
    cmd(&mut h, "printui.set", json!({ "settings": settings }));
    cmd(&mut h, "printui.guides", json!({"snap": "off"}));
    let cells = |h: &Headless, i: usize| match &h.app.print.settings.layout {
        lcc_print::LayoutStyle::CustomPackage { pages } => pages[i].cells.iter().map(|c| c.rect).collect::<Vec<_>>(),
        _ => panic!("not a custom package"),
    };
    let ids: Vec<u64> = h.app.session.catalog.photos().take(4).map(|p| p.id.0).collect();
    cmd(&mut h, "library.select", json!({"ids": ids, "active": ids[0]}));
    let first = cells(&h, 0);
    assert_eq!(cmd(&mut h, "printui.page", json!({"page": 2}))["page"], 2);

    cmd(&mut h, "printui.cell", json!({"index": 0, "x": 4, "unit": "in"}));
    assert_eq!((cells(&h, 0), cells(&h, 1)[0].x), (first.clone(), 288.0));
    cmd(&mut h, "printui.cell", json!({"index": 0, "x": 3, "unit": "in"}));
    assert_eq!((cells(&h, 0), cells(&h, 1)[0].x), (first.clone(), 216.0));

    // the handle is where page 2 draws the cell, and moves that one
    let sheet = rect(&h, "print:page");
    let k = sheet.width() / h.app.print.settings.page.size.w;
    assert!((rect(&h, "print:cell:0").left() - sheet.left() - 216.0 * k).abs() < 1.0);
    let size = h.app.print.settings.page.size;
    drag(&mut h, "print:cell:0", 2000.0, 0.0);
    let moved = cells(&h, 1)[0];
    assert_eq!((cells(&h, 0), moved.x), (first.clone(), size.w - 144.0), "held to the sheet");
    drag(&mut h, "print:cell:0", -2000.0, -2000.0);
    assert_eq!((cells(&h, 1)[0].x, cells(&h, 1)[0].y), (0.0, 0.0));

    click_in_view(&mut h, "print:clearLayout");
    assert_eq!((cells(&h, 0), cells(&h, 1).len()), (first, 0));
}

/// A photo's border, an ellipse and a wrapped caption are drawn as they come out, at the preview's zoom.
#[test]
fn print_preview_scales_borders_draws_ellipses_and_wraps_text() {
    use egui::Color32;
    use egui::epaint::Shape;
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    let caption = "a caption far too long for one line of a narrow cell, so that it has to wrap";
    let settings = |h: &Headless, width: f32| {
        let mut s = serde_json::to_value(&h.app.print.settings).unwrap();
        s["image"]["stroke"] = json!({"width": width, "color": [1, 2, 3, 255]});
        s["layout"] = json!({"style": "customPackage", "pages": [{"cells": [
            {"rect": {"x": 36.0, "y": 36.0, "w": 288.0, "h": 216.0}, "type": "photo"},
            {"rect": {"x": 100.0, "y": 300.0, "w": 200.0, "h": 100.0}, "type": "graphic", "shape": "ellipse",
             "fill": [10, 20, 30, 255], "stroke": {"width": 6.0, "color": [40, 50, 60, 255]}},
            {"rect": {"x": 100.0, "y": 450.0, "w": 120.0, "h": 200.0}, "type": "text", "text": caption,
             "style": {"size": 14.0, "align": "center"}},
        ]}]});
        s
    };
    let s = settings(&h, 8.0);
    cmd(&mut h, "printui.set", json!({ "settings": s }));
    let k = rect(&h, "print:page").width() / h.app.print.settings.page.size.w;
    let border = |h: &Headless| {
        let shapes = h.view.painted_shapes();
        let found = shapes.iter().find_map(|s| match s {
            Shape::Rect(r) if r.stroke.color == Color32::from_rgb(1, 2, 3) => Some(r.stroke.width),
            _ => None,
        });
        found.expect("the photo's border")
    };
    assert!((border(&h) - 8.0 * k).abs() < 0.01, "{} at zoom {k}", border(&h));

    let shapes = h.view.painted_shapes();
    let ellipses: Vec<_> = shapes.iter().filter_map(|s| if let Shape::Ellipse(e) = s { Some(*e) } else { None }).collect();
    let fill = ellipses.iter().find(|e| e.fill == Color32::from_rgb(10, 20, 30)).expect("the filled ellipse");
    assert!((fill.radius.x - 100.0 * k).abs() < 0.01 && (fill.radius.y - 50.0 * k).abs() < 0.01, "{fill:?} at {k}");
    let edge = ellipses.iter().find(|e| e.stroke.color == Color32::from_rgb(40, 50, 60)).expect("its outline");
    assert!((edge.stroke.width - 6.0 * k).abs() < 0.01 && (edge.radius.x - 97.0 * k).abs() < 0.01, "{edge:?} at {k}");

    let text = shapes.iter().find_map(|s| match s {
        Shape::Text(t) if t.galley.job.text == caption => Some(t.clone()),
        _ => None,
    });
    let text = text.expect("the caption");
    assert!(text.galley.rows.len() > 2, "{} rows", text.galley.rows.len());
    assert!(text.galley.size().x <= 120.0 * k + 1.0);
    let middle = rect(&h, "print:page").left() + 160.0 * k;
    assert!((text.visual_bounding_rect().center().x - middle).abs() < 2.0, "centred in its cell: {:?} {middle}", text.visual_bounding_rect());
}

/// A saved PDF's crop marks are drawn clear of the rulers, the page shrinking to keep them in view, and
/// a ruler in points counts points.
#[test]
fn print_preview_keeps_crop_marks_in_view_and_labels_point_rulers() {
    use egui::epaint::Shape;
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    cmd(&mut h, "printui.set", json!({"settings": {"destination": "pdf"}}));
    if !h.app.print.rulers {
        cmd(&mut h, "printui.toggleRulers", json!({}));
    }
    let plain = rect(&h, "print:page");
    assert!(!h.painted_text().iter().any(|t| t == "144"), "inches are not points");
    cmd(&mut h, "printui.guides", json!({"units": "pt"}));
    for label in ["72", "144", "216"] {
        assert!(h.painted_text().iter().any(|t| t == label), "{label}: {:?}", h.painted_text());
    }

    cmd(&mut h, "printui.set", json!({"settings": {"options": {"cropMarks": true}}}));
    let sheet = rect(&h, "print:page");
    assert!(sheet.height() < plain.height(), "{sheet:?} {plain:?}");
    let k = sheet.width() / h.app.print.settings.page.size.w;
    let shapes = h.view.painted_shapes();
    let top = sheet.top() - 27.0 * k;
    let mark = shapes.iter().any(|s| {
        matches!(s, Shape::LineSegment { points: [a, b], .. }
            if (a.x - sheet.left()).abs() < 0.5 && (a.y - (sheet.top() - 9.0 * k)).abs() < 0.5 && (b.y - top).abs() < 0.5)
    });
    assert!(mark, "a mark above the top left corner, 9 to 27 pt out");
    // the top ruler's bar stands clear of the marks
    let bar = shapes.iter().any(|s| {
        matches!(s, Shape::Rect(r) if (r.rect.left() - sheet.left()).abs() < 0.5 && (r.rect.width() - sheet.width()).abs() < 0.5
            && r.rect.height() < 30.0 && r.rect.bottom() < top)
    });
    assert!(bar, "a ruler above the marks");
}

/// Showing the panels rewrites nothing: a value beyond a slider's range stays.
#[test]
fn print_panels_keep_values_outside_their_sliders() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    cmd(
        &mut h,
        "printui.set",
        json!({"settings": {
            "destination": "jpeg",
            "layout": {"style": "singleImage", "grid": {"rows": 20, "cols": 18, "gutter_x": 0.5, "gutter_y": 0.5}},
            "image": {"stroke": {"width": 100.0, "color": [0, 0, 0, 255]}},
            "page": {"margins": {"left": 250.0, "right": 30.0, "top": 260.0, "bottom": 30.0}},
            "options": {"fontSize": 60.0, "identityPlate": {"text": "x", "size": 200.0}},
            "job": {"dpi": 36.0, "jpegQuality": 5, "sharpening": "off"},
        }}),
    );
    let set = h.app.print.settings.clone();
    assert_eq!((set.job.dpi, set.options.font_size, set.page.margins.left), (36.0, 60.0, 250.0));
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(h.app.print.settings, set);
}

/// A length box that is focused and left keeps the exact length, not the rounded one it shows.
#[test]
fn a_length_box_left_untouched_changes_nothing() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    cmd(&mut h, "printui.template", json!({"name": "(2) 5×7"}));
    let width = |h: &Headless| match &h.app.print.settings.layout {
        lcc_print::LayoutStyle::PicturePackage(spec) => spec.cells[0].w,
        _ => panic!("not a picture package"),
    };
    let mut s = serde_json::to_value(&h.app.print.settings).unwrap();
    s["layout"]["cells"][0]["w"] = json!(100.123);
    cmd(&mut h, "printui.set", json!({ "settings": s }));
    let exact = width(&h);
    click_in_view(&mut h, "print:cellW:0");
    click(&mut h, "print:page");
    assert_eq!(width(&h), exact);
    click_in_view(&mut h, "print:cellW:0");
    for (request, params) in [("ui.text", json!({"text": "3"})), ("ui.key", json!({"key": "Enter"}))] {
        let r = h.request(request, params, T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
    }
    assert_eq!(width(&h), 216.0);
}

/// The module's text boxes are the app's: Esc puts the text back, and a typed printer address drops the
/// paper sizes read from the one before.
#[test]
fn print_text_boxes_restore_on_escape_and_save_what_is_typed() {
    let mut h = demo(Services::default());
    cmd(&mut h, "module.print", json!({}));
    let send = |h: &mut Headless, request: &str, params: Value| {
        let r = h.request(request, params, T);
        assert_eq!(r["ok"], true, "{request}: {r}");
        h.settle(T);
    };
    let plate = |h: &Headless| h.app.print.settings.options.identity_plate.as_ref().map(|p| p.text.clone()).expect("a plate");
    click_in_view(&mut h, "print:identityPlate");
    let before = plate(&h);
    click_in_view(&mut h, "print:identityText");
    send(&mut h, "ui.text", json!({"text": "zz"}));
    assert_ne!(plate(&h), before);
    send(&mut h, "ui.key", json!({"key": "Escape"}));
    assert_eq!(plate(&h), before);

    click_in_view(&mut h, "print:dest:Printer");
    h.app.print.media = vec![lcc_print::ipp::Media { name: "iso_a4_210x297mm".into(), size: lcc_layout::Size::new(595.0, 842.0), margins: [0.0; 4] }];
    click_in_view(&mut h, "print:printerUri");
    send(&mut h, "ui.text", json!({"text": "x"}));
    assert!(h.app.print.printer_uri.contains('x') && h.app.print.media.is_empty(), "{}", h.app.print.printer_uri);

    // the template and Saved Print boxes are in the left column
    send(&mut h, "ui.set", json!({"leftPanel": true}));
    click_in_view(&mut h, "print:templateName");
    send(&mut h, "ui.text", json!({"text": "Typed"}));
    click_in_view(&mut h, "print:saveTemplate");
    assert_eq!(h.app.print.user_templates.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Typed"]);

    click_in_view(&mut h, "print:savedName");
    send(&mut h, "ui.text", json!({"text": "Kept"}));
    click_in_view(&mut h, "print:saveCreation");
    let saved = lcc_engine::creations::creations_of(&h.app.session, Some(lcc_layout::CreationKind::Print));
    assert_eq!(saved.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Kept"]);
}
