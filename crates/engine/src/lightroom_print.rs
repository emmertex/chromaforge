//! Lightroom Classic saved prints → Saved Prints.
//!
//! A saved print is a collection with `creationId = "com.adobe.ag.print"`; its layout is a Lua table
//! in `AgLibraryCollectionContent.content` (`owningModule = "com.adobe.ag.print"`):
//!
//! * `_engineIdentifier` names the layout style: `com.adobe.lightroom.print.engine.grid` (Single
//!   Image / Contact Sheet), `….package.quick` (Picture Package) or `….package.custom` (Custom
//!   Package);
//! * `_engineSettings[<style>]` holds that style's settings; a package's `pages` list their `cells`,
//!   each with `bounds = AgMutableRect( left, top, right, bottom )` in points from the page's top
//!   left corner, its 1-based `page` and, in a Custom Package, the `imageID` (`Adobe_images.id_local`)
//!   of the photo placed in it;
//! * `_pageDimensions_x/_y` are the page size in points, already turned to `_orientation`, and
//!   `_margin_*` its margins in points;
//! * `_globalSettings` is the Print Job panel: destination, resolution, sharpening, media, colour
//!   management, Print Adjustment and 16-bit output.
//!
//! Colours are `AgColor( r, g, b, a )` with components from 0 to 1. Cells are kept in the order the
//! catalog lists them, which this module takes as back to front.
//!
//! What has no equivalent (identity plate, watermark, a package's photo border, a printer profile
//! named by the printer driver, a contact sheet's fixed cell size) is reported as a note, as is a
//! value this module does not know or has to bring into range; the original stays in the source
//! catalog. Lightroom's full set of keys is not known here: a key that is neither read nor in the
//! lists of those deliberately left out ([`ROOT_KEYS`] and after) is logged ([`unread_keys`]).
//!
//! Sources: own design, read from the Lua literals of saved prints in a user's own catalog (rows
//! dumped with `sqlite3` and shared by that user); no Adobe code or data.

use lcc_catalog::PhotoId;
use lcc_layout::grid::Grid;
use lcc_layout::{Cell, CellKind, Color, Fit, Insets, MAX_CELLS, MAX_PAGE_PT, MAX_PAGES, Page, PageLayout, Rect, Size, Stroke};
use lcc_print::{CutGuides, Destination, LayoutStyle, PrintIntent, PrintMedia, PrintSettings, PrintSharpening};

use crate::preset_import::{Lua, parse_lua};

const GRID: &str = "com.adobe.lightroom.print.engine.grid";
const PICTURE_PACKAGE: &str = "com.adobe.lightroom.print.engine.package.quick";
const CUSTOM_PACKAGE: &str = "com.adobe.lightroom.print.engine.package.custom";

/// The root keys read, and those left out on purpose: `_contentFilter` (which photos the print takes: the collection's
/// own are imported), `_orientation` (the page sizes are already turned), `_paperID` (the paper's name: its size is the
/// page's) and `_printInfoBase64` (the printer driver's own settings).
const ROOT_KEYS: &[&str] = &[
    "_engineIdentifier",
    "_engineSettings",
    "_globalSettings",
    "_pageDimensions_x",
    "_pageDimensions_y",
    "_margin_top",
    "_margin_right",
    "_margin_bottom",
    "_margin_left",
    "_contentFilter",
    "_orientation",
    "_paperID",
    "_printInfoBase64",
];
/// A layout style's keys (all styles together).
const STYLE_KEYS: &[&str] = &[
    "autofillLetterboxing",
    "autorotate",
    "borderWidth",
    "cutLinesOn",
    "identityPlateActive",
    "imageBorderColor",
    "innerStrokeBorder",
    "innerStrokeColor",
    "innerStrokeWidth",
    "margin_e_top",
    "margin_e_right",
    "margin_e_bottom",
    "margin_e_left",
    "numLayoutPages",
    "oneImagePerPage",
    "pageBackgroundColor",
    "pageBackgroundColorActive",
    "pages",
    "photoBorder",
    "printCropMarks",
    "printImageBorder",
    "printPageInfo",
    "printPageNumbers",
    "template_cells_h",
    "template_cells_v",
    "template_size_h",
    "template_size_v",
    "template_spacing_h",
    "template_spacing_v",
    "watermarkingEnabled",
    "zoomToFillFrame",
];
/// A cell's keys. `cellScreenBounds`, `imageWidth` and `imageHeight` are left out: what Lightroom drew on its own screen.
const CELL_KEYS: &[&str] = &["bounds", "page", "imageID", "cellScreenBounds", "imageWidth", "imageHeight"];
/// The Print Job panel's keys (`_globalSettings`).
const JOB_KEYS: &[&str] = &[
    "draftModePrinting",
    "imageSharpening",
    "imageSharpeningOn",
    "jpegFileQuality",
    "mediaType",
    "outputAdjustmentsOn",
    "outputBrightness",
    "outputClarity",
    "printDestination",
    "printingFileProfile",
    "printingFileResolution",
    "printingProfile",
    "printingResolution",
    "renderingIntent",
    "sixteenBitPrinting",
    "usePrintingResolution",
];

/// A saved print as a Saved Print: the layout document (JSON, with its print settings) and notes
/// on what didn't carry over.
#[derive(Debug)]
pub(crate) struct SavedPrint {
    pub document: String,
    pub notes: Vec<String>,
}

/// The Saved Print a saved print's `content` describes, or why it can't be read. `photo` maps a
/// catalog `imageID` to the photo the import made of it; `members` are the collection's photos in
/// collection order, which fill the cells of a grid or picture package as Lightroom does.
pub(crate) fn saved_print(content: &str, photo: &dyn Fn(i64) -> Option<PhotoId>, members: &[PhotoId]) -> Result<SavedPrint, String> {
    let root = parse_lua(content)?;
    if !matches!(root, Lua::Table(..)) {
        return Err("the print layout is not a table".into());
    }
    let mut notes = Vec::new();
    let mut s = PrintSettings::default();
    let size = Size::new(root.num("_pageDimensions_x").unwrap_or(0.0) as f32, root.num("_pageDimensions_y").unwrap_or(0.0) as f32);
    s.page = Page::new(size);
    if s.page.validate().is_err() {
        return Err("its page size is missing or out of range".into());
    }
    set_margins(&mut s.page, margins(&root, "_margin_"), &mut notes);
    let engine = root.get("_engineIdentifier").and_then(Lua::str).unwrap_or_default();
    let es = root.get("_engineSettings").and_then(|e| e.get(engine)).ok_or_else(|| format!("no settings for its layout style {engine:?}"))?;
    let mut photos: Vec<String> = members.iter().map(|p| p.0.to_string()).collect();
    match engine {
        CUSTOM_PACKAGE | PICTURE_PACKAGE => {
            let custom = engine == CUSTOM_PACKAGE;
            s.image.zoom_to_fill = es.flag("zoomToFillFrame");
            s.image.rotate_to_fit = es.flag("autorotate");
            if es.flag("innerStrokeBorder") {
                s.image.stroke =
                    Some(Stroke { width: width(es, "innerStrokeWidth", &mut notes), color: color(es, "innerStrokeColor", [0, 0, 0, 255]) });
            }
            if es.flag("photoBorder") {
                notes.push("its photo border has no equivalent and is left out".into());
            }
            // a package's cut lines are its Cut Guides (a package has no page crop marks)
            if es.flag("cutLinesOn") {
                s.options.cut_guides = CutGuides::Lines;
            }
            let fit = if s.image.zoom_to_fill { Fit::Fill } else { Fit::Fit };
            let pages = package_pages(es, fit, custom.then_some(photo), &mut notes)?;
            if custom {
                // a Custom Package names the photo of each cell; one Lightroom couldn't place stays empty
                photos.clear();
            } else {
                // a Picture Package repeats each photo in every cell, one package per photo
                s.image.repeat_one = true;
            }
            s.layout = LayoutStyle::CustomPackage { pages };
        }
        GRID => {
            s.image.zoom_to_fill = es.flag("autofillLetterboxing");
            s.image.rotate_to_fit = es.flag("autorotate");
            s.image.repeat_one = es.flag("oneImagePerPage");
            if es.flag("printImageBorder") {
                s.image.stroke = Some(Stroke { width: width(es, "borderWidth", &mut notes), color: color(es, "imageBorderColor", [0, 0, 0, 255]) });
            }
            // the grid's own margins, where the style has any; else the page's stand
            if es.keys().any(|k| k.starts_with("margin_e_")) {
                set_margins(&mut s.page, margins(es, "margin_e_"), &mut notes);
            }
            let count = |k: &str| es.num(k).filter(|n| (1.0..=100.0).contains(n)).map(|n| n.round() as u32);
            let (Some(cols), Some(rows)) = (count("template_cells_h"), count("template_cells_v")) else {
                return Err("its grid needs 1 to 100 rows and columns".into());
            };
            let mut gap = |k: &str| match es.get(k) {
                None => 0.0,
                Some(_) => es.num(k).filter(|n| (0.0..=f64::from(MAX_PAGE_PT)).contains(n)).map_or_else(
                    || {
                        notes.push(format!("its {k} is out of range; no gap is used"));
                        0.0
                    },
                    |n| n as f32,
                ),
            };
            let (gutter_x, gutter_y) = (gap("template_spacing_h"), gap("template_spacing_v"));
            let grid = Grid { gutter_x, gutter_y, ..Grid::new(rows, cols) };
            if let (Some(w), Some(h), Ok(cells)) = (es.num("template_size_h"), es.num("template_size_v"), grid.rects(s.page.content()))
                && let Some(first) = cells.first()
                && ((f64::from(first.w) - w).abs() > 1.0 || (f64::from(first.h) - h).abs() > 1.0)
            {
                notes.push(format!(
                    "its cells are {:.0} × {:.0} pt in Lightroom and fill the margins here ({:.0} × {:.0} pt)",
                    w, h, first.w, first.h
                ));
            }
            s.layout = LayoutStyle::SingleImage { grid };
            s.options.crop_marks = es.flag("printCropMarks");
        }
        other => return Err(format!("its layout style {other:?} is unknown")),
    }
    s.options.page_numbers = es.flag("printPageNumbers");
    s.options.page_info = es.flag("printPageInfo");
    if es.flag("pageBackgroundColorActive") {
        s.options.background = color(es, "pageBackgroundColor", lcc_layout::WHITE);
    }
    if es.flag("identityPlateActive") {
        notes.push("its identity plate is left out (set it again in the Page panel)".into());
    }
    if es.flag("watermarkingEnabled") {
        notes.push("its watermark is left out (prints have no watermark here)".into());
    }
    if let Some(g) = root.get("_globalSettings") {
        job(&mut s, g, &mut notes);
    }
    s.validate().map_err(|e| e.to_string())?;
    let mut doc = s.build(&photos).map_err(|e| e.to_string())?;
    doc.settings = Some(serde_json::to_value(&s).map_err(|e| e.to_string())?);
    let document = doc.to_json().map_err(|e| e.to_string())?;
    if document.len() > lcc_catalog::MAX_CREATION_BYTES {
        return Err("its layout is too large".into());
    }
    let unread = unread_keys(&root, es);
    if !unread.is_empty() {
        log::info!("Lightroom saved print: keys not read: {}", unread.join(", "));
    }
    Ok(SavedPrint { document, notes })
}

/// The keys of a layout that are neither read nor listed as left out ([`ROOT_KEYS`] and after), sorted, once each.
fn unread_keys(root: &Lua, es: &Lua) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    let mut note = |place: &str, t: &Lua, known: &[&str]| {
        out.extend(t.keys().filter(|k| !known.contains(k)).map(|k| format!("{place}.{k}")));
    };
    note("print", root, ROOT_KEYS);
    note("style", es, STYLE_KEYS);
    if let Some(g) = root.get("_globalSettings") {
        note("job", g, JOB_KEYS);
    }
    if let Some(Lua::Table(pages, _)) = es.get("pages") {
        for page in pages {
            note("page", page, &["cells"]);
            if let Some(Lua::Table(cells, _)) = page.get("cells") {
                for cell in cells {
                    note("cell", cell, CELL_KEYS);
                }
            }
        }
    }
    out.into_iter().collect()
}

/// The pages of a package: each cell where `bounds` puts it, on the page it names. `photo` (a
/// Custom Package) resolves the photo each cell names.
fn package_pages(es: &Lua, fit: Fit, photo: Option<&dyn Fn(i64) -> Option<PhotoId>>, notes: &mut Vec<String>) -> Result<Vec<PageLayout>, String> {
    let listed = match es.get("pages") {
        Some(Lua::Table(pages, _)) => pages.as_slice(),
        _ => &[],
    };
    let said = es.num("numLayoutPages").filter(|n| *n >= 1.0);
    if es.get("numLayoutPages").is_some() && said.is_none_or(|n| n > MAX_PAGES as f64) {
        notes.push(format!("its page count is not one of 1 to {MAX_PAGES}"));
    }
    let wanted = said.map_or(1.0, |n| n.min(MAX_PAGES as f64)) as usize;
    let mut pages: Vec<PageLayout> = vec![PageLayout::default(); wanted.max(listed.len()).clamp(1, MAX_PAGES)];
    let (mut bad, mut unplaced, mut dropped, mut misnumbered, mut beyond) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for (at, page) in listed.iter().enumerate() {
        let cells = match page.get("cells") {
            Some(Lua::Table(cells, _)) => cells.as_slice(),
            _ => &[],
        };
        for cell in cells {
            let Some(rect) = bounds(cell) else {
                bad += 1;
                continue;
            };
            // the cell's own 1-based page wins over the list it is in
            let own = cell.num("page").filter(|n| n.fract() == 0.0 && (1.0..=MAX_PAGES as f64).contains(n));
            if own.is_none() && cell.get("page").is_some() {
                misnumbered += 1;
            }
            let index = own.map_or(at, |n| n as usize - 1);
            if index >= MAX_PAGES {
                beyond += 1;
                continue;
            }
            if index >= pages.len() {
                pages.resize(index + 1, PageLayout::default());
            }
            let mut c = Cell::photo(rect);
            if let CellKind::Photo(p) = &mut c.kind {
                p.fit = fit;
                if let Some(resolve) = photo
                    && cell.get("imageID").is_some()
                {
                    p.photo = cell.num("imageID").filter(|id| id.fract() == 0.0).and_then(|id| resolve(id as i64)).map(|id| id.0.to_string());
                    unplaced += usize::from(p.photo.is_none());
                }
            }
            match pages.get_mut(index) {
                Some(p) if p.cells.len() < MAX_CELLS => p.cells.push(c),
                _ => dropped += 1,
            }
        }
    }
    if pages.iter().all(|p| p.cells.is_empty()) {
        return Err("it has no cells".into());
    }
    if bad > 0 {
        notes.push(format!("{bad} of its cells have no readable position and are left out"));
    }
    if misnumbered > 0 {
        notes.push(format!("{misnumbered} of its cells name no page from 1 to {MAX_PAGES} and are placed by the page they are listed on"));
    }
    if unplaced > 0 {
        notes.push(format!("{unplaced} of its cells hold a photo that wasn't imported and are left empty"));
    }
    if dropped > 0 {
        notes.push(format!("{dropped} of its cells are past {MAX_CELLS} on a page and are left out"));
    }
    if beyond > 0 {
        notes.push(format!("{beyond} of its cells are past page {MAX_PAGES} and are left out"));
    }
    Ok(pages)
}

/// `value` kept between `low` and `high`, with a note when that changes it.
fn in_range(value: f64, low: f64, high: f64, what: &str, notes: &mut Vec<String>) -> f64 {
    let kept = value.clamp(low, high);
    if kept != value {
        notes.push(format!("its {what} of {value} is out of range; {kept} is used"));
    }
    kept
}

/// Print Job: destination, resolution, sharpening, media, colour management and adjustment.
fn job(s: &mut PrintSettings, g: &Lua, notes: &mut Vec<String>) {
    // a value this module does not know is said, not quietly taken for the default
    let mut unknown = |what: &str, value: &str, used: &str| notes.push(format!("its {what} “{value}” is not known here; {used} is used"));
    s.destination = match g.get("printDestination").and_then(Lua::str) {
        Some("jpeg") => Destination::Jpeg,
        Some("printer") | None => Destination::Printer,
        Some(other) => {
            unknown("print destination", other, "the printer");
            Destination::Printer
        }
    };
    s.job.media = match g.get("mediaType").and_then(Lua::str) {
        Some("matte") => PrintMedia::Matte,
        Some("glossy") | None => PrintMedia::Glossy,
        Some(other) => {
            unknown("media type", other, "Glossy");
            PrintMedia::Glossy
        }
    };
    let c = &mut s.job.color;
    let intent = g.get("renderingIntent").and_then(Lua::str);
    c.intent = match intent.map(str::to_ascii_lowercase) {
        Some(i) if i.starts_with("relative") => PrintIntent::Relative,
        Some(i) if i == "perceptual" => PrintIntent::Perceptual,
        None => PrintIntent::Perceptual,
        Some(_) => {
            unknown("rendering intent", intent.unwrap_or_default(), "Perceptual");
            PrintIntent::Perceptual
        }
    };
    let dpi = if s.destination == Destination::Jpeg {
        g.num("printingFileResolution")
    } else {
        g.num("printingResolution").filter(|_| g.flag("usePrintingResolution"))
    };
    if let Some(dpi) = dpi {
        let (low, high) = (f64::from(lcc_print::job::MIN_DPI), f64::from(lcc_print::job::MAX_DPI));
        s.job.dpi = in_range(dpi, low, high, "print resolution", notes) as f32;
    }
    if let Some(q) = g.num("jpegFileQuality") {
        s.job.jpeg_quality = in_range(q, 1.0, 100.0, "JPEG quality", notes).round() as u8;
    }
    s.job.draft = g.flag("draftModePrinting");
    // the strength counts from 1: Low, Standard, High (a saved print showing Low stores 1)
    s.job.sharpening = match g.num("imageSharpening").map(f64::round) {
        _ if !g.flag("imageSharpeningOn") => PrintSharpening::Off,
        Some(n) if n <= 1.0 => PrintSharpening::Low,
        Some(n) if n >= 3.0 => PrintSharpening::High,
        _ => PrintSharpening::Standard,
    };
    let c = &mut s.job.color;
    c.adjust = g.flag("outputAdjustmentsOn");
    c.brightness = g.num("outputBrightness").map_or(0.0, |v| in_range(v, -100.0, 100.0, "print brightness", notes) as f32);
    c.contrast = g.num("outputClarity").map_or(0.0, |v| in_range(v, -100.0, 100.0, "print contrast", notes) as f32);
    c.bit16 = g.flag("sixteenBitPrinting");
    let profile = if s.destination == Destination::Jpeg { "printingFileProfile" } else { "printingProfile" };
    if let Some(p) = g.get(profile).and_then(Lua::str).map(str::trim).filter(|p| !p.is_empty() && *p != "(none)" && *p != "sRGB") {
        notes.push(format!("its colour profile “{p}” is not chosen here (choose it again in Print Job)"));
    }
}

fn width(t: &Lua, key: &str, notes: &mut Vec<String>) -> f32 {
    match t.num(key) {
        Some(w) if (0.0..=72.0).contains(&w) => w as f32,
        _ => {
            notes.push(format!("its {key} is out of range; 1 pt is used"));
            1.0
        }
    }
}

/// `AgColor( r, g, b, a )` → 8-bit sRGB with alpha; `default` when it isn't one.
fn color(t: &Lua, key: &str, default: Color) -> Color {
    let Some(Lua::Table(parts, _)) = t.get(key) else { return default };
    let mut out = default;
    for (slot, part) in out.iter_mut().zip(parts) {
        if let Lua::Num(v) = part
            && v.is_finite()
        {
            *slot = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

fn margins(t: &Lua, prefix: &str) -> Insets {
    let m = |side: &str| t.num(&format!("{prefix}{side}")).filter(|v| *v >= 0.0).unwrap_or(0.0) as f32;
    Insets { top: m("top"), right: m("right"), bottom: m("bottom"), left: m("left") }
}

fn set_margins(page: &mut Page, m: Insets, notes: &mut Vec<String>) {
    let before = page.margins;
    page.margins = m;
    if page.validate().is_err() {
        page.margins = before;
        notes.push("its margins leave no room on the page and are left out".into());
    }
}

/// `bounds = AgMutableRect( left, top, right, bottom )` → a rectangle on the page. Exactly four numbers: a list with
/// anything else in it is not read as the four that are left.
fn bounds(cell: &Lua) -> Option<Rect> {
    let Some(Lua::Table(parts, _)) = cell.get("bounds") else { return None };
    let [Lua::Num(x1), Lua::Num(y1), Lua::Num(x2), Lua::Num(y2)] = parts.as_slice() else { return None };
    let limit = f64::from(MAX_PAGE_PT) * 2.0;
    if ![x1, y1, x2, y2].iter().all(|v| v.is_finite() && v.abs() <= limit) {
        return None;
    }
    let (x, y) = (x1.min(*x2), y1.min(*y2));
    let (w, h) = ((x2 - x1).abs(), (y2 - y1).abs());
    (w >= 1.0 && h >= 1.0).then(|| Rect::new(x as f32, y as f32, w as f32, h as f32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_layout::Document;

    /// A saved print as the catalog stores it (shape of a real catalog's row; numbers made up).
    fn custom(cells: &str) -> String {
        format!(
            r#"s = {{
	_contentFilter = "selectedPhotos",
	_engineIdentifier = "com.adobe.lightroom.print.engine.package.custom",
	_engineSettings = {{
		["com.adobe.lightroom.print.engine.package.custom"] = {{
			autorotate = true,
			innerStrokeBorder = true,
			innerStrokeColor = AgColor( 0, 0, 0, 1 ),
			innerStrokeWidth = 0.2,
			numLayoutPages = 1,
			pageBackgroundColor = AgColor( 0, 0, 0, 1 ),
			pageBackgroundColorActive = false,
			pages = {{
				{{
					cells = {{
{cells}
					}},
				}},
			}},
			photoBorder = false,
			zoomToFillFrame = true,
		}},
	}},
	_globalSettings = {{
		imageSharpening = 1,
		imageSharpeningOn = true,
		jpegFileQuality = 100,
		mediaType = "matte",
		printDestination = "jpeg",
		printingFileProfile = "sRGB",
		printingFileResolution = 300,
		printingProfile = "(none)",
		renderingIntent = "Perceptual",
	}},
	_margin_bottom = 0,
	_margin_left = 0,
	_margin_right = 0,
	_margin_top = 0,
	_orientation = "portrait",
	_pageDimensions_x = 1984.251953125,
	_pageDimensions_y = 2976.3779296875,
	_paperID = "Canvas 70x105",
	_printInfoBase64 = "AAAA",
}}
"#
        )
    }

    fn cell(x1: f64, y1: f64, x2: f64, y2: f64, image: Option<i64>, page: u32) -> String {
        let image = image.map(|i| format!("imageID = {i},")).unwrap_or_default();
        format!(
            "{{ bounds = AgMutableRect( {x1}, {y1}, {x2}, {y2} ), cellScreenBounds = AgMutableRect( 0, 0, 1, 1 ), imageHeight = {}, {image} imageWidth = {}, page = {page}, }},",
            y2 - y1,
            x2 - x1
        )
    }

    fn photos(id: i64) -> Option<PhotoId> {
        (id >= 100).then(|| PhotoId(id as u64 - 99))
    }

    fn doc(p: &SavedPrint) -> Document {
        Document::from_json(&p.document).unwrap()
    }

    fn settings(d: &Document) -> PrintSettings {
        serde_json::from_value(d.settings.clone().unwrap()).unwrap()
    }

    #[test]
    fn a_custom_package_keeps_its_cells_photos_and_job() {
        let cells = [
            cell(653.6, 1396.1, 1984.25, 2279.9, Some(100), 1),
            cell(0.0, 0.0, 799.3, 419.0, Some(101), 1),
            cell(2.2737e-13, 333.2, 1364.2, 1239.3, Some(102), 1),
        ];
        let p = saved_print(&custom(&cells.concat()), &photos, &[PhotoId(7)]).unwrap();
        assert!(p.notes.is_empty(), "{:?}", p.notes);
        let d = doc(&p);
        assert_eq!(d.pages.len(), 1);
        assert!((d.page.size.w - 1984.25).abs() < 0.01 && (d.page.size.h - 2976.38).abs() < 0.01);
        let cells: Vec<_> = d.pages[0].cells.iter().filter_map(|c| Some((c.rect, c.as_photo()?.clone()))).collect();
        assert_eq!(cells.len(), 3);
        // in catalog order (back to front), where the catalog puts them, each with its photo
        let (r, first) = &cells[0];
        assert!((r.x - 653.6).abs() < 0.01 && (r.y - 1396.1).abs() < 0.01 && (r.w - 1330.65).abs() < 0.01 && (r.h - 883.8).abs() < 0.01);
        assert_eq!(first.photo.as_deref(), Some("1"));
        assert_eq!(cells[1].1.photo.as_deref(), Some("2"));
        assert_eq!(cells[2].1.photo.as_deref(), Some("3"));
        assert!(cells.iter().all(|(_, c)| c.fit == Fit::Fill && c.rotate_to_fit && c.stroke.is_some_and(|s| (s.width - 0.2).abs() < 1e-6)));
        // a collection member the layout doesn't place stays out of the cells
        assert!(!d.photos().contains(&"7"));
        let s = settings(&d);
        assert_eq!(s.destination, Destination::Jpeg);
        assert_eq!((s.job.dpi, s.job.jpeg_quality, s.job.sharpening, s.job.media), (300.0, 100, PrintSharpening::Low, PrintMedia::Matte));
        assert_eq!(s.options.background, lcc_layout::WHITE, "an inactive background colour stays white");
        assert!(matches!(s.layout, LayoutStyle::CustomPackage { .. }));
    }

    /// A package's cut lines are its Cut Guides: the package has no page crop marks (the Page
    /// panel offers none), so the flag must not be left behind where nothing can switch it off.
    #[test]
    fn a_packages_cut_lines_become_cut_guides() {
        let cells = cell(0.0, 0.0, 100.0, 100.0, Some(100), 1);
        let off = saved_print(&custom(&cells), &photos, &[]).unwrap();
        let s = settings(&doc(&off));
        assert_eq!((s.options.cut_guides, s.options.crop_marks), (CutGuides::Off, false));
        assert!(custom(&cells).contains("autorotate = true,"));
        let on = saved_print(&custom(&cells).replace("autorotate = true,", "autorotate = true,\n\t\t\tcutLinesOn = true,"), &photos, &[]).unwrap();
        let s = settings(&doc(&on));
        assert_eq!((s.options.cut_guides, s.options.crop_marks), (CutGuides::Lines, false));
        assert!(!s.page_crop_marks());
        // the Custom Package's guides reach its pages
        let built = s.build(&[]).unwrap();
        assert!(built.pages[0].cells.iter().any(|c| matches!(c.kind, CellKind::Graphic(_))));
        // an explicit `cutLinesOn = false` is the same as none at all
        let no = saved_print(&custom(&cells).replace("autorotate = true,", "autorotate = true,\n\t\t\tcutLinesOn = false,"), &photos, &[]).unwrap();
        assert_eq!(settings(&doc(&no)).options.cut_guides, CutGuides::Off);
        // a Picture Package shares the branch: its cut lines become Cut Guides too, and it repeats each photo
        let picture = |lines: bool| {
            let mut text = custom(&cells).replace(CUSTOM_PACKAGE, PICTURE_PACKAGE);
            if lines {
                text = text.replace("autorotate = true,", "autorotate = true,\n\t\t\tcutLinesOn = true,");
            }
            settings(&doc(&saved_print(&text, &photos, &[PhotoId(7)]).unwrap()))
        };
        let (with, without) = (picture(true), picture(false));
        assert_eq!((with.options.cut_guides, without.options.cut_guides), (CutGuides::Lines, CutGuides::Off));
        assert!(with.image.repeat_one && !with.page_crop_marks());
    }

    /// Print sharpening counts from 1 (Low) to 3 (High); off wins over the strength.
    #[test]
    fn print_sharpening_strength_counts_from_one() {
        let cells = cell(0.0, 0.0, 100.0, 100.0, Some(100), 1);
        for (text, want) in [
            ("imageSharpening = 1,\n\t\timageSharpeningOn = true", PrintSharpening::Low),
            ("imageSharpening = 2,\n\t\timageSharpeningOn = true", PrintSharpening::Standard),
            ("imageSharpening = 3,\n\t\timageSharpeningOn = true", PrintSharpening::High),
            ("imageSharpening = 3,\n\t\timageSharpeningOn = false", PrintSharpening::Off),
        ] {
            let content = custom(&cells).replace("imageSharpening = 1,\n\t\timageSharpeningOn = true", text);
            assert!(content.contains(text));
            let p = saved_print(&content, &photos, &[]).unwrap();
            assert_eq!(settings(&doc(&p)).job.sharpening, want, "{text}");
        }
    }

    #[test]
    fn cells_go_to_their_pages_and_unknown_photos_leave_them_empty() {
        let cells = [cell(0.0, 0.0, 100.0, 100.0, Some(100), 1), cell(10.0, 10.0, 200.0, 300.0, Some(5), 2), cell(0.0, 0.0, 50.0, 50.0, None, 2)];
        let p = saved_print(&custom(&cells.concat()), &photos, &[]).unwrap();
        let d = doc(&p);
        assert_eq!(d.pages.len(), 2);
        assert_eq!(d.pages[0].photo_cells().count(), 1);
        assert_eq!(d.pages[1].photo_cells().filter(|c| c.photo.is_none()).count(), 2);
        assert!(p.notes.iter().any(|n| n.contains("1 of its cells hold a photo that wasn't imported")), "{:?}", p.notes);
    }

    #[test]
    fn a_grid_reads_rows_columns_margins_and_border() {
        let text = r#"s = {
	_engineIdentifier = "com.adobe.lightroom.print.engine.grid",
	_engineSettings = { ["com.adobe.lightroom.print.engine.grid"] = {
		autofillLetterboxing = true, oneImagePerPage = false,
		margin_e_bottom = 41, margin_e_left = 18, margin_e_right = 18, margin_e_top = 18,
		printImageBorder = true, borderWidth = 2, imageBorderColor = AgColor( 1, 0, 0, 1 ),
		pageBackgroundColorActive = true, pageBackgroundColor = AgColor( 0.5, 0.5, 0.5, 1 ),
		template_cells_h = 3, template_cells_v = 2, template_spacing_h = 9, template_spacing_v = 12,
		identityPlateActive = true,
	} },
	_pageDimensions_x = 612, _pageDimensions_y = 792,
}"#;
        let p = saved_print(text, &photos, &[PhotoId(1), PhotoId(2)]).unwrap();
        let s = settings(&doc(&p));
        let LayoutStyle::SingleImage { grid } = &s.layout else { panic!("{:?}", s.layout) };
        assert_eq!((grid.rows, grid.cols, grid.gutter_x, grid.gutter_y), (2, 3, 9.0, 12.0));
        assert_eq!((s.page.margins.top, s.page.margins.bottom, s.page.margins.left), (18.0, 41.0, 18.0));
        assert!(s.image.zoom_to_fill);
        assert_eq!(s.image.stroke.map(|s| (s.width, s.color)), Some((2.0, [255, 0, 0, 255])));
        assert_eq!(s.options.background, [128, 128, 128, 255]);
        assert_eq!(doc(&p).photos(), vec!["1", "2"]);
        assert!(p.notes.iter().any(|n| n.contains("identity plate")), "{:?}", p.notes);
    }

    #[test]
    fn a_picture_package_repeats_each_photo() {
        let text = r#"s = {
	_engineIdentifier = "com.adobe.lightroom.print.engine.package.quick",
	_engineSettings = { ["com.adobe.lightroom.print.engine.package.quick"] = {
		pages = { { cells = {
			{ bounds = AgMutableRect( 0, 0, 360, 504 ), page = 1 },
			{ bounds = AgMutableRect( 360, 0, 540, 252 ), page = 1 },
		} } },
	} },
	_pageDimensions_x = 612, _pageDimensions_y = 792,
}"#;
        let p = saved_print(text, &photos, &[PhotoId(1), PhotoId(2)]).unwrap();
        let d = doc(&p);
        assert_eq!(d.pages.len(), 2, "one package per photo");
        assert!(d.pages[1].photo_cells().all(|c| c.photo.as_deref() == Some("2")));
    }

    /// Damaged, hostile or foreign layouts are refused with a reason (the collection then imports
    /// as a plain one), or lose only what can't be read; never a panic. Each case's outcome is pinned.
    #[test]
    fn hostile_layouts_never_panic() {
        let huge = format!("{}", f64::MAX);
        let one = || cell(0.0, 0.0, 10.0, 10.0, Some(100), 1);
        let deep = format!("s = {}{}", "{ a = ".repeat(80), "} ".repeat(80));
        let padded = |n: usize| format!("{}{}", custom(&one()), " ".repeat(n));
        // `Err`: the reason's words; `Ok`: the words of a note it must carry (empty: none needed)
        let cases: Vec<(String, std::result::Result<&str, &str>)> = vec![
            (String::new(), Err("")),
            ("s = 3".into(), Err("not a table")),
            ("s = {".into(), Err("")),
            ("s = { AgMutableRect( AgColor( AgColor( (((( ".into(), Err("")),
            (deep, Err("nesting")),
            (padded(17 << 20), Err("16 MiB")),
            ("s = { _pageDimensions_x = 612, _pageDimensions_y = 792 }".into(), Err("no settings for its layout style")),
            (custom(&one()).replace("1984.251953125", "-5"), Err("page size")),
            (custom(&one()).replace("1984.251953125", &huge), Err("page size")),
            (custom(&one()).replace("1984.251953125", "0/0"), Err("")),
            (custom(""), Err("no cells")),
            (custom("{ bounds = AgMutableRect( 1, 2 ), page = 1 },"), Err("no cells")),
            (custom("{ bounds = AgMutableRect( 0, 0, 1e308, 5 ), page = 1 },"), Err("no cells")),
            (custom(&cell(0.0, 0.0, 10.0, 10.0, Some(i64::MAX), 1)), Ok("")),
            (custom(&one()).replace("imageID = 100", "imageID = \"100\""), Ok("1 of its cells hold a photo that wasn't imported")),
            (custom(&one()).replace("imageID = 100", "imageID = 100.5"), Ok("1 of its cells hold a photo that wasn't imported")),
            (custom(&cell(0.0, 0.0, 10.0, 10.0, Some(-1), 99_999_999)), Ok("name no page")),
            (custom(&cell(0.0, 0.0, 10.0, 10.0, Some(100), 3)).replace("numLayoutPages = 1", "numLayoutPages = 1e300"), Ok("page count")),
            (custom(&one()).replace("innerStrokeWidth = 0.2", "innerStrokeWidth = -4"), Ok("innerStrokeWidth")),
            (custom(&one()).replace("AgColor( 0, 0, 0, 1 )", "AgColor( 7, -3 )"), Ok("")),
            (custom(&one()).replace("_margin_top = 0", "_margin_top = 5000"), Ok("margins leave no room")),
            (custom(&one()).replace("package.custom\",", "package.unknown\","), Err("no settings for its layout style")),
            (custom(&one()).replace("printingFileResolution = 300", "printingFileResolution = 1e9"), Ok("print resolution")),
            (
                "s = { _engineIdentifier = \"com.adobe.lightroom.print.engine.grid\", _engineSettings = { [\"com.adobe.lightroom.print.engine.grid\"] = { template_cells_h = 1e9, template_cells_v = 0 } }, _pageDimensions_x = 612, _pageDimensions_y = 792 }".into(),
                Err("1 to 100 rows and columns"),
            ),
        ];
        for (i, (text, want)) in cases.iter().enumerate() {
            match (saved_print(text, &photos, &[PhotoId(1)]), want) {
                (Ok(p), Ok(note)) => {
                    let d = doc(&p);
                    assert!(d.validate().is_ok(), "case {i}");
                    assert!(settings(&d).validate().is_ok(), "case {i}");
                    assert!(note.is_empty() || p.notes.iter().any(|n| n.contains(note)), "case {i}: {:?}", p.notes);
                }
                (Err(why), Err(words)) => assert!(!why.is_empty() && why.contains(words), "case {i}: {why}"),
                (got, want) => panic!("case {i}: {got:?} instead of {want:?}"),
            }
        }
        // many cells on one page: the ones past the limit are dropped with a note
        let many = cell(0.0, 0.0, 10.0, 10.0, None, 1).repeat(MAX_CELLS + 3);
        let p = saved_print(&custom(&many), &photos, &[]).unwrap();
        assert_eq!(doc(&p).pages[0].cells.len(), MAX_CELLS);
        assert!(p.notes.iter().any(|n| n.contains("3 of its cells are past")), "{:?}", p.notes);
    }

    /// One cell on one page, with `from` replaced by `to` in the layout.
    fn with(from: &str, to: &str) -> SavedPrint {
        let content = custom(&cell(0.0, 0.0, 100.0, 100.0, Some(100), 1));
        assert!(content.contains(from), "{from}");
        saved_print(&content.replace(from, to), &photos, &[]).unwrap()
    }

    fn said(p: &SavedPrint, words: &str) -> bool {
        p.notes.iter().any(|n| n.contains(words))
    }

    /// The resolution is kept within what a job renders, and a changed value is said; a printer's counts only when the
    /// layout says to use it.
    #[test]
    fn the_print_resolution_is_kept_in_the_jobs_range_and_a_change_is_said() {
        let (low, high) = (lcc_print::job::MIN_DPI, lcc_print::job::MAX_DPI);
        for (given, want) in [
            (f64::from(low) - 1.0, low),
            (f64::from(low), low),
            (f64::from(low) + 1.0, low + 1.0),
            (f64::from(high) - 1.0, high - 1.0),
            (f64::from(high), high),
            (f64::from(high) + 1.0, high),
        ] {
            let p = with("printingFileResolution = 300", &format!("printingFileResolution = {given}"));
            assert_eq!(settings(&doc(&p)).job.dpi, want, "{given}");
            assert_eq!(said(&p, "print resolution"), given != f64::from(want), "{given}: {:?}", p.notes);
        }
        let printer = |use_it: &str| {
            let p = with("printDestination = \"jpeg\",", &format!("printDestination = \"printer\",\n\t\t{use_it}\n\t\tprintingResolution = 600,"));
            let s = settings(&doc(&p));
            (s.destination, s.job.dpi)
        };
        assert_eq!(printer("usePrintingResolution = true,"), (Destination::Printer, 600.0));
        let unused = PrintSettings::default().job.dpi;
        assert_eq!(printer("usePrintingResolution = false,"), (Destination::Printer, unused));
        assert_eq!(printer(""), (Destination::Printer, unused));
    }

    #[test]
    fn job_values_out_of_range_are_clamped_and_said() {
        let quality = |q: &str| {
            let p = with("jpegFileQuality = 100", &format!("jpegFileQuality = {q}"));
            (settings(&doc(&p)).job.jpeg_quality, said(&p, "JPEG quality"))
        };
        assert_eq!([quality("0"), quality("1"), quality("100"), quality("101")], [(1, true), (1, false), (100, false), (100, true)]);
        let adjust = |key: &str, v: &str| {
            let p = with("jpegFileQuality = 100,", &format!("jpegFileQuality = 100,\n\t\toutputAdjustmentsOn = true,\n\t\t{key} = {v},"));
            let c = settings(&doc(&p)).job.color;
            assert!(c.adjust);
            (if key == "outputBrightness" { c.brightness } else { c.contrast }, !p.notes.is_empty())
        };
        for key in ["outputBrightness", "outputClarity"] {
            for (given, want) in [("-101", (-100.0, true)), ("-100", (-100.0, false)), ("100", (100.0, false)), ("101", (100.0, true))] {
                assert_eq!(adjust(key, given), want, "{key} {given}");
            }
        }
        for (strength, want) in
            [("0", PrintSharpening::Low), ("1.5", PrintSharpening::Standard), ("2.5", PrintSharpening::High), ("3.5", PrintSharpening::High)]
        {
            let p = with("imageSharpening = 1,", &format!("imageSharpening = {strength},"));
            assert_eq!(settings(&doc(&p)).job.sharpening, want, "{strength}");
        }
        assert_eq!(settings(&doc(&with("imageSharpening = 1,", ""))).job.sharpening, PrintSharpening::Standard, "on, strength missing");
    }

    #[test]
    fn words_this_module_does_not_know_are_said_not_taken_for_the_default() {
        let intent = |v: &str| {
            let p = with("renderingIntent = \"Perceptual\"", &format!("renderingIntent = \"{v}\""));
            (settings(&doc(&p)).job.color.intent, said(&p, "rendering intent"))
        };
        assert_eq!(intent("Relative"), (PrintIntent::Relative, false));
        assert_eq!(intent("relativeColorimetric"), (PrintIntent::Relative, false));
        assert_eq!(intent("Perceptual"), (PrintIntent::Perceptual, false));
        assert_eq!(intent("AbsoluteColorimetric"), (PrintIntent::Perceptual, true));
        assert_eq!(intent(""), (PrintIntent::Perceptual, true));
        let glossy = with("mediaType = \"matte\"", "mediaType = \"glossy\"");
        assert!(glossy.notes.is_empty() && settings(&doc(&glossy)).job.media == PrintMedia::Glossy, "{:?}", glossy.notes);
        let luster = with("mediaType = \"matte\"", "mediaType = \"luster\"");
        assert!(said(&luster, "media type “luster”") && settings(&doc(&luster)).job.media == PrintMedia::Glossy, "{:?}", luster.notes);
        let fax = with("printDestination = \"jpeg\"", "printDestination = \"fax\"");
        assert!(said(&fax, "print destination “fax”") && settings(&doc(&fax)).destination == Destination::Printer, "{:?}", fax.notes);
        // a colour keeps the default for the parts it lacks, and its parts are kept from 0 to 1
        let odd = with("innerStrokeColor = AgColor( 0, 0, 0, 1 )", "innerStrokeColor = AgColor( 7, -3 )");
        assert_eq!(settings(&doc(&odd)).image.stroke.map(|s| s.color), Some([255, 0, 0, 255]));
        // only `true` is yes
        for v in ["\"true\"", "1", "false"] {
            let p = with("autorotate = true", &format!("autorotate = {v}"));
            assert!(!settings(&doc(&p)).image.rotate_to_fit, "{v}");
        }
    }

    /// Every setting a custom package is read for, each at a value that is not the default.
    #[test]
    fn every_flag_and_field_reaches_its_setting() {
        let content = custom(&cell(0.0, 0.0, 100.0, 100.0, Some(100), 1))
            .replace("autorotate = true,", "autorotate = true,\n\t\t\tcutLinesOn = true,\n\t\t\tprintPageNumbers = true,\n\t\t\tprintPageInfo = true,\n\t\t\twatermarkingEnabled = true,\n\t\t\tidentityPlateActive = true,")
            .replace("photoBorder = false", "photoBorder = true")
            .replace("pageBackgroundColorActive = false", "pageBackgroundColorActive = true")
            .replace("pageBackgroundColor = AgColor( 0, 0, 0, 1 )", "pageBackgroundColor = AgColor( 1, 0.5, 0, 1 )")
            .replace("innerStrokeColor = AgColor( 0, 0, 0, 1 )", "innerStrokeColor = AgColor( 0, 1, 0, 0.5 )")
            .replace("printingFileProfile = \"sRGB\"", "printingFileProfile = \"Canvas.icc\",\n\t\tdraftModePrinting = true,\n\t\tsixteenBitPrinting = true");
        let p = saved_print(&content, &photos, &[]).unwrap();
        let s = settings(&doc(&p));
        assert!(s.options.page_numbers && s.options.page_info);
        assert_eq!(s.options.background, [255, 128, 0, 255]);
        assert_eq!(s.image.stroke.map(|s| s.color), Some([0, 255, 0, 128]));
        assert!(s.job.draft && s.job.color.bit16);
        for words in ["photo border", "identity plate", "watermark", "colour profile “Canvas.icc”"] {
            assert!(said(&p, words), "{words}: {:?}", p.notes);
        }
        assert_eq!(p.notes.len(), 4, "{:?}", p.notes);
    }

    /// A grid's page options, and the printer's profile, reach their settings.
    #[test]
    fn a_grids_page_options_and_a_printer_profile_are_read() {
        let text = format!(
            "s = {{ _engineIdentifier = \"{GRID}\", _engineSettings = {{ [\"{GRID}\"] = {{ template_cells_h = 1, template_cells_v = 1, printCropMarks = true, printPageNumbers = true }} }}, _globalSettings = {{ printDestination = \"printer\", printingProfile = \"Paper.icc\" }}, _pageDimensions_x = 612, _pageDimensions_y = 792 }}"
        );
        let p = saved_print(&text, &photos, &[PhotoId(1)]).unwrap();
        let s = settings(&doc(&p));
        assert!(s.options.crop_marks && s.options.page_numbers && !s.options.page_info);
        assert!(said(&p, "colour profile “Paper.icc”"), "{:?}", p.notes);
    }

    /// A cell with no readable position is left out and counted; one off the page is kept where Lightroom put it (it
    /// draws nothing on the paper).
    #[test]
    fn unreadable_cells_are_counted_and_cells_off_the_page_are_kept() {
        let cells = [
            cell(0.0, 0.0, 10.0, 10.0, None, 1),
            cell(5.0, 5.0, 5.0, 50.0, None, 1),
            "{ page = 1 },".to_string(),
            cell(5000.0, 5000.0, 5100.0, 5100.0, None, 1),
        ];
        let p = saved_print(&custom(&cells.concat()), &photos, &[]).unwrap();
        assert!(said(&p, "2 of its cells have no readable position"), "{:?}", p.notes);
        let d = doc(&p);
        let xs: Vec<f32> = d.pages[0].cells.iter().filter(|c| c.as_photo().is_some()).map(|c| c.rect.x).collect();
        assert_eq!(xs, [0.0, 5000.0]);
    }

    #[test]
    fn a_grids_margins_gaps_and_counts_are_checked() {
        let grid = |extra: &str, cols: &str, rows: &str| {
            format!(
                "s = {{ _engineIdentifier = \"{GRID}\", _engineSettings = {{ [\"{GRID}\"] = {{ template_cells_h = {cols}, template_cells_v = {rows}, {extra} }} }}, _margin_top = 30, _margin_left = 20, _pageDimensions_x = 612, _pageDimensions_y = 792 }}"
            )
        };
        let read = |extra: &str| {
            let p = saved_print(&grid(extra, "2", "2"), &photos, &[PhotoId(1)]).unwrap();
            let s = settings(&doc(&p));
            let LayoutStyle::SingleImage { grid } = s.layout else { panic!() };
            (s.page.margins.top, s.page.margins.left, grid.gutter_x, p.notes)
        };
        assert_eq!(read(""), (30.0, 20.0, 0.0, Vec::new()), "no cell margins: the page's stand");
        assert_eq!(read("margin_e_top = 5,"), (5.0, 0.0, 0.0, Vec::new()), "the style's own win");
        let (top, left, gap, notes) = read("margin_e_top = 5000, template_spacing_h = -1,");
        assert_eq!((top, left, gap), (30.0, 20.0, 0.0));
        assert!(notes.iter().any(|n| n.contains("margins leave no room")) && notes.iter().any(|n| n.contains("template_spacing_h")), "{notes:?}");
        for (count, ok) in [("0.5", false), ("1", true), ("100", true), ("100.4", false)] {
            let tiny = grid("", count, "1").replace("_margin_top = 30, _margin_left = 20, ", "");
            let got = saved_print(&tiny, &photos, &[PhotoId(1)]).map(|_| ());
            assert_eq!(got.is_ok(), ok, "{count}: {got:?}");
        }
    }

    #[test]
    fn cell_bounds_are_four_numbers_of_a_cell_at_least_a_point_a_side() {
        let read = |parts: &str| {
            let cell = parse_lua(&format!("s = {{ bounds = AgMutableRect( {parts} ) }}")).unwrap();
            bounds(&cell).map(|r| (r.x, r.y, r.w, r.h))
        };
        assert_eq!(read("10, 20, 0, 0"), Some((0.0, 0.0, 10.0, 20.0)), "either corner first");
        assert_eq!(read("0, 0, 1, 1"), Some((0.0, 0.0, 1.0, 1.0)));
        assert_eq!(read("0, 0, 0.99, 5"), None);
        assert_eq!(read("0, 0, 5, 0.99"), None);
        assert_eq!(read("0, 0, 0, 0"), None);
        assert_eq!(read("0, 0, 10"), None);
        assert_eq!(read("0, 0, 10, 10, 10"), None);
        assert_eq!(read("0, \"x\", 0, 10, 10"), None, "not the four that are left");
        assert_eq!(read("0, \"0\", 10, 10"), None);
        let limit = f64::from(MAX_PAGE_PT) * 2.0;
        assert!(read(&format!("0, 0, {limit}, 10")).is_some());
        assert_eq!(read(&format!("0, 0, {}, 10", limit + 1.0)), None);
    }

    #[test]
    fn page_sizes_at_the_limits() {
        for (w, ok) in [(0.99, false), (1.0, true), (f64::from(MAX_PAGE_PT), true), (f64::from(MAX_PAGE_PT) + 1.0, false)] {
            let content = custom(&cell(0.0, 0.0, 1.0, 1.0, None, 1)).replace("1984.251953125", &w.to_string());
            assert_eq!(saved_print(&content, &photos, &[]).is_ok(), ok, "{w}");
        }
        let content = custom(&cell(0.0, 0.0, 1.0, 1.0, None, 1)).replace("_pageDimensions_y = 2976.3779296875,", "");
        assert!(saved_print(&content, &photos, &[]).unwrap_err().contains("page size"));
    }

    #[test]
    fn page_numbers_outside_the_range_are_said_and_never_grow_past_it() {
        // (the cell's `page` replaces the list it is in; this one is listed on the first)
        let pages = |page: &str| {
            let p = with("page = 1,", page);
            (doc(&p).pages.len(), said(&p, "name no page"))
        };
        assert_eq!(pages("page = 1,"), (1, false));
        assert_eq!(pages("page = 2,"), (2, false));
        assert_eq!(pages(&format!("page = {MAX_PAGES},")), (MAX_PAGES, false));
        assert_eq!(pages(&format!("page = {},", MAX_PAGES + 1)), (1, true));
        assert_eq!(pages("page = 0,"), (1, true));
        assert_eq!(pages("page = 1.5,"), (1, true));
        assert_eq!(pages("page = -1,"), (1, true));
        assert_eq!(pages("page = \"2\","), (1, true));
        assert_eq!(pages(""), (1, false), "a cell without one is where it is listed");

        let count = |n: &str| {
            let p = with("numLayoutPages = 1", &format!("numLayoutPages = {n}"));
            (doc(&p).pages.len(), said(&p, "page count"))
        };
        assert_eq!(count("0"), (1, true));
        assert_eq!(count("1"), (1, false));
        assert_eq!(count("2"), (2, false));
        assert_eq!(count(&MAX_PAGES.to_string()), (MAX_PAGES, false));
        assert_eq!(count(&(MAX_PAGES + 1).to_string()), (MAX_PAGES, true));

        // more pages listed than a document holds: the rest are left out and counted
        let page = format!("{{ cells = {{ {} }} }},", cell(0.0, 0.0, 10.0, 10.0, None, 1).replace("page = 1,", ""));
        let content = custom("").replace("pages = {", &format!("pages = {{\n{}", page.repeat(MAX_PAGES + 2)));
        let p = saved_print(&content, &photos, &[]).unwrap();
        assert_eq!(doc(&p).pages.len(), MAX_PAGES);
        assert!(said(&p, "2 of its cells are past page"), "{:?}", p.notes);
    }

    #[test]
    fn a_layout_too_large_to_save_is_refused() {
        // a cell is far more bytes as layout JSON than as written here: enough of them pass the catalog's limit
        let cells = "{bounds=AgMutableRect(0,0,9,9)},".repeat(MAX_CELLS);
        let page = format!("{{cells={{{cells}}}}},");
        let content = custom("").replace("pages = {", &format!("pages = {{\n{}", page.repeat(100)));
        assert!(content.len() < 16 << 20, "{}", content.len());
        assert_eq!(saved_print(&content, &photos, &[]).unwrap_err(), "its layout is too large");
    }

    /// Keys that are not read are either named as left out on purpose or listed.
    #[test]
    fn keys_nothing_reads_are_listed() {
        let unread = |content: &str| {
            let root = parse_lua(content).unwrap();
            let engine = root.get("_engineIdentifier").and_then(Lua::str).unwrap();
            let es = root.get("_engineSettings").and_then(|e| e.get(engine)).unwrap();
            unread_keys(&root, es)
        };
        let content = custom(&cell(0.0, 0.0, 10.0, 10.0, Some(100), 1));
        assert!(unread(&content).is_empty(), "{:?}", unread(&content));
        let more = content
            .replace("_orientation", "_newRoot = 1,\n\t_orientation")
            .replace("autorotate = true,", "autorotate = true,\n\t\t\tnewStyle = 1,")
            .replace("jpegFileQuality", "newJob = 1,\n\t\tjpegFileQuality")
            .replace("page = 1,", "page = 1, rotation = 90,");
        assert_eq!(unread(&more), ["cell.rotation", "job.newJob", "print._newRoot", "style.newStyle"]);
    }
}
