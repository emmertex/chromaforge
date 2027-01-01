//! Print job settings and layout builder (`Single Image/Contact Sheet`, `Picture Package`, `Custom Package`).

use std::borrow::Cow;
use std::collections::HashSet;

use lcc_layout::grid::Grid;
use lcc_layout::render::{photo_placement, quarter_turns};
use lcc_layout::{
    Align, Cell, CellKind, Color, CreationKind, Document, Fit, Insets, Page, PageLayout, PhotoCell, Rect, Size, Stroke, TextCell, TextStyle,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{PrintError, Result};

/// Most photos in one job or saved print: a ceiling on what is listed and laid out, not a guess at what is
/// reasonable ([`crate::review`] asks about large jobs, and the memory budget refuses those the computer can't hold).
pub const MAX_PHOTOS: usize = 100_000;

/// A paper size preset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paper {
    pub key: &'static str,
    pub label: &'static str,
    pub size: Size,
}

const fn inch(w: f32, h: f32) -> Size {
    Size::new(w * 72.0, h * 72.0)
}
const fn mm(w: f32, h: f32) -> Size {
    Size::new(w * 72.0 / 25.4, h * 72.0 / 25.4)
}

/// Paper sizes offered by Page Setup (portrait; Page Setup turns them).
pub const PAPERS: &[Paper] = &[
    Paper { key: "letter", label: "US Letter (8.5 × 11 in)", size: inch(8.5, 11.0) },
    Paper { key: "legal", label: "US Legal (8.5 × 14 in)", size: inch(8.5, 14.0) },
    Paper { key: "tabloid", label: "Tabloid (11 × 17 in)", size: inch(11.0, 17.0) },
    Paper { key: "super-b", label: "Super B (13 × 19 in)", size: inch(13.0, 19.0) },
    Paper { key: "4x6", label: "4 × 6 in", size: inch(4.0, 6.0) },
    Paper { key: "5x7", label: "5 × 7 in", size: inch(5.0, 7.0) },
    Paper { key: "8x10", label: "8 × 10 in", size: inch(8.0, 10.0) },
    Paper { key: "a5", label: "A5 (148 × 210 mm)", size: mm(148.0, 210.0) },
    Paper { key: "a4", label: "A4 (210 × 297 mm)", size: mm(210.0, 297.0) },
    Paper { key: "a3", label: "A3 (297 × 420 mm)", size: mm(297.0, 420.0) },
    Paper { key: "a3+", label: "A3+ (329 × 483 mm)", size: mm(329.0, 483.0) },
    // Japanese photo and card sizes (JIS / Japan Post customary sizes)
    Paper { key: "l", label: "L判 (89 × 127 mm)", size: mm(89.0, 127.0) },
    Paper { key: "2l", label: "2L判 (127 × 178 mm)", size: mm(127.0, 178.0) },
    Paper { key: "kg", label: "KG判 (102 × 152 mm)", size: mm(102.0, 152.0) },
    Paper { key: "postcard", label: "はがき (100 × 148 mm)", size: mm(100.0, 148.0) },
    Paper { key: "double-postcard", label: "往復はがき (148 × 200 mm)", size: mm(148.0, 200.0) },
    Paper { key: "6cut", label: "六切 (203 × 254 mm)", size: mm(203.0, 254.0) },
    Paper { key: "4cut", label: "四切 (254 × 305 mm)", size: mm(254.0, 305.0) },
    Paper { key: "business-card", label: "名刺 (55 × 91 mm)", size: mm(55.0, 91.0) },
];

/// Most copies of each page one job asks for: what the spooler takes, and so what every route to a printer is held to.
pub const MAX_COPIES: u32 = lcc_winspool::MAX_COPIES;

/// How near, in points, each side of a page must be to a paper's to be that paper.
pub const PAPER_TOLERANCE: f32 = 0.5;

/// The paper a page of `size` is, either way up: the first of [`PAPERS`] whose sides are within [`PAPER_TOLERANCE`]
/// points of the page's. The one answer to "which paper is this" for the info line, the Page Setup list and the paper
/// shown to the person. A size that is not a number is no paper.
pub fn paper_for(size: Size) -> Option<&'static Paper> {
    let near = |a: f32, b: f32| (a - b).abs() < PAPER_TOLERANCE;
    PAPERS.iter().find(|p| (near(p.size.w, size.w) && near(p.size.h, size.h)) || (near(p.size.w, size.h) && near(p.size.h, size.w)))
}

/// Names a paper also answers to (the Japanese sizes by their customary names).
const PAPER_ALIASES: &[(&str, &str)] = &[
    ("l判", "l"),
    ("2l判", "2l"),
    ("kg判", "kg"),
    ("はがき", "postcard"),
    ("往復はがき", "double-postcard"),
    ("六切", "6cut"),
    ("四切", "4cut"),
    ("名刺", "business-card"),
];

/// The paper preset by key (any case) or by one of its customary names (`L判`, `はがき`…).
pub fn paper(key: &str) -> Option<Paper> {
    let key = key.trim();
    let lower = key.to_lowercase();
    let key = PAPER_ALIASES.iter().find(|(alias, _)| lower == *alias).map_or(key, |(_, k)| k);
    PAPERS.iter().copied().find(|p| p.key.eq_ignore_ascii_case(key))
}

/// Picture-package cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PackageSpec {
    /// Cell sizes in points.
    pub cells: Vec<Size>,
    /// Gap between cells (points).
    #[serde(default)]
    pub gap: f32,
}

/// The layout style.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "style", rename_all = "camelCase")]
pub enum LayoutStyle {
    /// Single Image / Contact Sheet.
    SingleImage {
        grid: Grid,
    },
    PicturePackage(PackageSpec),
    /// Custom Package: the pages' cells as placed.
    CustomPackage {
        pages: Vec<PageLayout>,
    },
}

impl LayoutStyle {
    pub fn label(&self) -> &'static str {
        match self {
            LayoutStyle::SingleImage { .. } => "Single Image / Contact Sheet",
            LayoutStyle::PicturePackage(_) => "Picture Package",
            LayoutStyle::CustomPackage { .. } => "Custom Package",
        }
    }
}

/// Image settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct ImageSettings {
    /// Fill each cell, cropping the photo.
    pub zoom_to_fill: bool,
    /// Turn photos a quarter when that matches the cell better.
    pub rotate_to_fit: bool,
    /// The same photo in every cell of a page (one page per photo).
    pub repeat_one: bool,
    /// Border around each photo.
    pub stroke: Option<Stroke>,
}

/// The identity plate: a line of text on the page or on every image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IdentityPlate {
    pub text: String,
    pub size: f32,
    pub color: Color,
    /// 0–1.
    pub opacity: f32,
    /// On every photo cell instead of once per page.
    pub every_image: bool,
}

impl Default for IdentityPlate {
    fn default() -> Self {
        IdentityPlate { text: String::new(), size: 18.0, color: [40, 40, 40, 255], opacity: 1.0, every_image: false }
    }
}

/// Page options.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PageOptions {
    pub background: Color,
    pub identity_plate: Option<IdentityPlate>,
    /// "Page 2 of 5" at the bottom right.
    pub page_numbers: bool,
    /// The job's settings (paper, resolution, profile) at the bottom left.
    pub page_info: bool,
    /// Crop (trim) marks around the page (PDF output). Only Single Image / Contact Sheet pages
    /// have them: a package's Cut Guides ([`CutGuides`]) take their place, so a package ignores
    /// this flag (see [`PrintSettings::page_crop_marks`]).
    pub crop_marks: bool,
    /// Where to cut the photos of a Picture Package or Custom Package apart (ignored by Single
    /// Image / Contact Sheet, whose page has Crop Marks instead).
    pub cut_guides: CutGuides,
    /// Token template drawn under each photo (`{Filename}`, `{Title}`…); `None` = off.
    pub photo_info: Option<String>,
    /// Font size of photo info, page numbers and page info (points).
    pub font_size: f32,
}

impl Default for PageOptions {
    fn default() -> Self {
        PageOptions {
            background: lcc_layout::WHITE,
            identity_plate: None,
            page_numbers: false,
            page_info: false,
            crop_marks: false,
            cut_guides: CutGuides::Off,
            photo_info: None,
            font_size: 8.0,
        }
    }
}

/// A package's Cut Guides: marks printed with the photos that show where to cut them apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CutGuides {
    #[default]
    Off,
    /// Hairlines along every photo edge, across the whole page; the photos cover them, so they
    /// show in the gaps and margins only.
    Lines,
    /// Short marks pointing out from each photo corner (hidden where another photo covers them).
    CropMarks,
}

/// The print resolutions (ppi) a job accepts; `to_pdf` clamps what it is given to them.
pub const MIN_DPI: f32 = 36.0;
pub const MAX_DPI: f32 = 1200.0;

/// Cut guide hairline width, crop mark length and the gap between a photo corner and its mark
/// (points). These are not the page's trim marks (`output::MARK_OFFSET`/`MARK_LENGTH`: 9 and
/// 18 pt, outside the paper's trim edge, drawn by the PDF output): a cut mark sits close to
/// its photo and is made of cells, so the preview, the PDF and the JPEG all draw it alike.
const CUT_LINE_PT: f32 = 0.5;
const CUT_MARK_PT: f32 = 9.0;
const CUT_MARK_GAP_PT: f32 = 2.0;

/// Where the Photo Info line of a photo cell goes: just under it. A grid reserves this much (`caption_height`);
/// a package doesn't, which [`PrintSettings::caption_warning`] says.
fn caption_rect(photo: Rect, font_size: f32) -> Rect {
    Rect::new(photo.x, photo.bottom() + font_size * 0.2, photo.w, font_size * 1.6)
}

/// What rounding may take off a length that fits exactly (points).
const FIT_SLACK_PT: f32 = 0.01;

/// Whether `a` and `b` share more than rounding.
fn overlap(a: Rect, b: Rect) -> bool {
    a.x + FIT_SLACK_PT < b.right() && b.x + FIT_SLACK_PT < a.right() && a.y + FIT_SLACK_PT < b.bottom() && b.y + FIT_SLACK_PT < a.bottom()
}

/// Puts `under` beneath every cell of `p`, as far as the page has room for cells (returns how many were left out).
/// Text cells' photo sources move along with the cells.
fn put_under(p: &mut PageLayout, mut under: Vec<Cell>) -> usize {
    let room = lcc_layout::MAX_CELLS.saturating_sub(p.cells.len());
    let left_out = under.len().saturating_sub(room);
    under.truncate(room);
    let n = under.len();
    for c in &mut p.cells {
        if let CellKind::Text(t) = &mut c.kind
            && let Some(s) = &mut t.source
        {
            *s = s.saturating_add(n);
        }
    }
    under.append(&mut p.cells);
    p.cells = under;
    left_out
}

/// The part of photo cell `cell` the picture covers: all of it, unless a fitted picture leaves a band. `size` is
/// the picture as the source gave it; `None` (it can't be read) takes the cell.
fn picture_rect(cell: Rect, p: &PhotoCell, size: Option<(usize, usize)>) -> Rect {
    let Some((w, h)) = size.filter(|&(w, h)| w > 0 && h > 0 && p.fit == Fit::Fit) else { return cell };
    let (w, h) = if quarter_turns(p, w, h, f64::from(cell.w), f64::from(cell.h)) % 2 == 1 { (h, w) } else { (w, h) };
    let (s, x, y) = photo_placement(cell, w as f32, h as f32, p);
    if !(s.is_finite() && s > 0.0) {
        return cell;
    }
    let (x0, y0) = (x.max(cell.x), y.max(cell.y));
    let (x1, y1) = ((x + w as f32 * s).min(cell.right()), (y + h as f32 * s).min(cell.bottom()));
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// The graphic cells of `guides` for the photo cells `photos` on `page`: hairlines across the
/// page (deduplicated) or marks at the corners, clipped to the page. They go under the photos.
fn cut_guide_cells(guides: CutGuides, page: &Page, photos: &[Rect], ink: Color) -> Vec<Cell> {
    let line = |r: Rect| Cell::graphic(r, lcc_layout::GraphicCell { shape: lcc_layout::Shape::Rect, fill: Some(ink), stroke: None });
    let (w, h) = (page.size.w, page.size.h);
    let half = CUT_LINE_PT / 2.0;
    let mut out = Vec::new();
    match guides {
        CutGuides::Off => {}
        CutGuides::Lines => {
            let mut xs: Vec<f32> = photos.iter().flat_map(|r| [r.x, r.right()]).filter(|v| v.is_finite()).collect();
            let mut ys: Vec<f32> = photos.iter().flat_map(|r| [r.y, r.bottom()]).filter(|v| v.is_finite()).collect();
            for v in [&mut xs, &mut ys] {
                v.sort_by(f32::total_cmp);
                v.dedup_by(|a, b| (*a - *b).abs() < 0.01);
            }
            // a line on the page edge keeps the half of its width that is on the page
            let across = xs.into_iter().filter(|x| (0.0..=w).contains(x)).filter_map(|x| clip(Rect::new(x - half, 0.0, CUT_LINE_PT, h), w, h));
            out.extend(across.map(line));
            let down = ys.into_iter().filter(|y| (0.0..=h).contains(y)).filter_map(|y| clip(Rect::new(0.0, y - half, w, CUT_LINE_PT), w, h));
            out.extend(down.map(line));
        }
        CutGuides::CropMarks => {
            for r in photos {
                for (x, dx) in [(r.x, -1.0f32), (r.right(), 1.0)] {
                    for (y, dy) in [(r.y, -1.0f32), (r.bottom(), 1.0)] {
                        // horizontal mark beside the corner, vertical one above or below it
                        let hx = if dx < 0.0 { x - CUT_MARK_GAP_PT - CUT_MARK_PT } else { x + CUT_MARK_GAP_PT };
                        let vy = if dy < 0.0 { y - CUT_MARK_GAP_PT - CUT_MARK_PT } else { y + CUT_MARK_GAP_PT };
                        for m in [Rect::new(hx, y - half, CUT_MARK_PT, CUT_LINE_PT), Rect::new(x - half, vy, CUT_LINE_PT, CUT_MARK_PT)] {
                            if let Some(m) = clip(m, w, h) {
                                out.push(line(m));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// `r` cut to the page `0..w` × `0..h`; `None` when nothing (or nothing finite) is left.
fn clip(r: Rect, w: f32, h: f32) -> Option<Rect> {
    let (x0, y0) = (r.x.max(0.0), r.y.max(0.0));
    let (x1, y1) = (r.right().min(w), r.bottom().min(h));
    (x0.is_finite() && y0.is_finite() && x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// Where the job goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Destination {
    #[default]
    Pdf,
    Jpeg,
    Printer,
}

/// Print sharpening strength (Print Job ▸ Print Sharpening).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrintSharpening {
    #[default]
    Off,
    Low,
    Standard,
    High,
}

/// The paper surface print sharpening is tuned for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrintMedia {
    #[default]
    Glossy,
    Matte,
}

/// Rendering intent of the conversion into the printer profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrintIntent {
    #[default]
    Perceptual,
    Relative,
}

/// Print Job ▸ Color Management (printer profile, intent, black point compensation), Print
/// Adjustment (brightness and contrast of the print only) and 16-bit output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PrintColor {
    /// Path of the printer/paper ICC profile; `None` = Managed by Printer (sRGB is sent).
    pub profile: Option<String>,
    pub intent: PrintIntent,
    /// Black point compensation (relative colorimetric only).
    pub black_point_compensation: bool,
    /// Print Adjustment on.
    pub adjust: bool,
    /// −100..100.
    pub brightness: f32,
    /// −100..100.
    pub contrast: f32,
    /// 16 bits per channel photos in PDF output (and printer jobs sent as PDF).
    pub bit16: bool,
}

impl Default for PrintColor {
    fn default() -> Self {
        PrintColor {
            profile: None,
            intent: PrintIntent::Perceptual,
            black_point_compensation: true,
            adjust: false,
            brightness: 0.0,
            contrast: 0.0,
            bit16: false,
        }
    }
}

/// The print job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JobOptions {
    /// Pixels per inch of photos (PDF) and pages (JPEG).
    pub dpi: f32,
    /// Draft mode: previews instead of full renders (the caller's photo source decides).
    pub draft: bool,
    /// JPEG quality 1–100.
    pub jpeg_quality: u8,
    /// Copies the printer makes of each page (1–999).
    pub copies: u32,
    /// Output sharpening of the photos at their printed size.
    pub sharpening: PrintSharpening,
    pub media: PrintMedia,
    /// Color Management and Print Adjustment.
    pub color: PrintColor,
    /// The printer's own options (paper type, tray, quality, two-sided), sent with an IPP job.
    #[serde(skip_serializing_if = "crate::ipp::DriverOptions::is_empty")]
    pub driver: crate::ipp::DriverOptions,
}

impl Default for JobOptions {
    fn default() -> Self {
        JobOptions {
            dpi: 240.0,
            draft: false,
            jpeg_quality: 92,
            copies: 1,
            sharpening: PrintSharpening::Off,
            media: PrintMedia::Glossy,
            color: PrintColor::default(),
            driver: crate::ipp::DriverOptions::default(),
        }
    }
}

/// Everything a print needs except the photos.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PrintSettings {
    pub page: Page,
    pub layout: LayoutStyle,
    pub image: ImageSettings,
    pub options: PageOptions,
    pub job: JobOptions,
    pub destination: Destination,
    /// The rules the page text's codes follow; settings saved without it keep the earlier ones.
    #[serde(default = "lcc_layout::tokens::TextCodes::earlier")]
    pub text_codes: lcc_layout::tokens::TextCodes,
}

impl Default for PrintSettings {
    fn default() -> Self {
        PrintSettings {
            page: Page::new(inch(8.5, 11.0)).with_margins(Insets::all(36.0)),
            layout: LayoutStyle::SingleImage { grid: Grid::new(1, 1) },
            image: ImageSettings::default(),
            options: PageOptions::default(),
            job: JobOptions::default(),
            destination: Destination::Pdf,
            text_codes: Default::default(),
        }
    }
}

impl PrintSettings {
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| PrintError::Invalid(e.to_string()))
    }

    pub fn from_json(s: &str) -> Result<PrintSettings> {
        let p: PrintSettings = serde_json::from_str(s).map_err(|e| PrintError::Invalid(e.to_string()))?;
        p.validate()?;
        Ok(p)
    }

    /// The first key of `saved`, which these settings were read from, that they don't hold: one a later version
    /// wrote, which writing them back would drop.
    pub fn dropped_key(&self, saved: &Value) -> Option<String> {
        unknown_key(saved, &serde_json::to_value(self).ok()?, "")
    }

    /// These settings with `patch` (part of a settings object) merged in, validated: what a command that sets
    /// some of them does. Unlike [`Self::from_json`], which reads saved files leniently, a key the settings don't
    /// have is an error, and so is a change that would have no effect.
    pub fn patched(&self, patch: &Value) -> Result<PrintSettings> {
        let invalid = |e: serde_json::Error| PrintError::Invalid(e.to_string());
        let mut merged = serde_json::to_value(self).map_err(invalid)?;
        merge(&mut merged, patch);
        let next = PrintSettings::from_json(&merged.to_string())?;
        if let Some(key) = unknown_key(patch, &serde_json::to_value(&next).map_err(invalid)?, "") {
            return Err(PrintError::Invalid(format!("there is no print setting {key}")));
        }
        // the page's own colour is replaced by the option's when the pages are built
        if next.page.background != self.page.background && next.page.background != next.options.background {
            return Err(PrintError::Invalid("the page colour is set with options.background, not page.background".into()));
        }
        let quality = next.job.jpeg_quality;
        if quality != self.job.jpeg_quality && !(1..=100).contains(&quality) {
            return Err(PrintError::Invalid("JPEG quality must be 1–100".into()));
        }
        Ok(next)
    }

    pub fn validate(&self) -> Result<()> {
        self.page.validate()?;
        let j = &self.job;
        if !(j.dpi.is_finite() && (MIN_DPI..=MAX_DPI).contains(&j.dpi)) {
            return Err(PrintError::Invalid("print resolution must be 36–1200 ppi".into()));
        }
        if !(1..=MAX_COPIES).contains(&j.copies) {
            return Err(PrintError::Invalid(format!("copies must be 1–{MAX_COPIES}")));
        }
        let c = &j.color;
        if !(c.brightness.is_finite() && c.contrast.is_finite() && (-100.0..=100.0).contains(&c.brightness) && (-100.0..=100.0).contains(&c.contrast))
        {
            return Err(PrintError::Invalid("print adjustment brightness and contrast must be −100–100".into()));
        }
        let fs = self.options.font_size;
        if !(fs.is_finite() && (2.0..=72.0).contains(&fs)) {
            return Err(PrintError::Invalid("font size must be 2–72 pt".into()));
        }
        if let Some(p) = &self.options.identity_plate
            && !(p.size.is_finite() && (2.0..=400.0).contains(&p.size) && p.opacity.is_finite())
        {
            return Err(PrintError::Invalid("identity plate size must be 2–400 pt".into()));
        }
        if let LayoutStyle::CustomPackage { pages } = &self.layout {
            // bounded here, before any page is copied for the photos
            if pages.len() > lcc_layout::MAX_PAGES {
                return Err(PrintError::Invalid(format!("a custom package has at most {} pages", lcc_layout::MAX_PAGES)));
            }
            for p in pages {
                p.validate()?;
            }
        }
        Ok(())
    }

    /// Whether the page gets crop (trim) marks: `options.crop_marks` on a Single Image / Contact
    /// Sheet. A Picture Package or Custom Package has Cut Guides instead (the Page panel offers
    /// no Crop Marks for it), so a `crop_marks` left over from another layout or saved before
    /// Cut Guides is not drawn and does not enlarge the PDF page.
    pub fn page_crop_marks(&self) -> bool {
        self.options.crop_marks && matches!(self.layout, LayoutStyle::SingleImage { .. })
    }

    /// Page Setup: `paper` turned to `landscape` or portrait, margins kept.
    pub fn set_paper(&mut self, paper: Size, landscape: bool) {
        let (a, b) = (paper.w.min(paper.h), paper.w.max(paper.h));
        self.page.size = if landscape { Size::new(b, a) } else { Size::new(a, b) };
    }

    /// Keeps the page margins clear of what the printer can't print: each margin becomes at
    /// least the printer's (`[top, right, bottom, left]` in points, for the paper fed portrait;
    /// a landscape page turns them a quarter turn).
    pub fn fit_printer_margins(&mut self, printer: [f32; 4]) {
        let ok = |v: f32| if v.is_finite() && v > 0.0 { v.min(self.page.size.w.min(self.page.size.h) / 4.0) } else { 0.0 };
        let [t, r, b, l] = printer.map(ok);
        let (t, r, b, l) = if self.page.size.w > self.page.size.h { (r, b, l, t) } else { (t, r, b, l) };
        let m = &mut self.page.margins;
        m.top = m.top.max(t);
        m.right = m.right.max(r);
        m.bottom = m.bottom.max(b);
        m.left = m.left.max(l);
    }

    /// The one-line summary used by Page Info.
    pub fn info_line(&self) -> String {
        let s = self.page.size;
        let paper = paper_for(s).map(|p| p.label.to_string()).unwrap_or_else(|| format!("{:.2} × {:.2} in", s.w / 72.0, s.h / 72.0));
        format!("{} · {} · {} ppi{}", paper, self.layout.label(), self.job.dpi.round(), if self.job.draft { " · draft" } else { "" })
    }

    /// The page layouts photos are put into, in the order they are used.
    fn templates(&self) -> Result<Vec<PageLayout>> {
        let fit = if self.image.zoom_to_fill { Fit::Fill } else { Fit::Fit };
        Ok(match &self.layout {
            LayoutStyle::SingleImage { grid } => {
                let mut grid = grid.clone();
                if self.options.photo_info.is_some() {
                    grid.caption_height = grid.caption_height.max(self.options.font_size * 1.8);
                    grid.caption = None;
                }
                let base = grid.layout(&self.page, fit)?;
                // a grid is up to 100 × 100 cells: bounded before `fill` copies it once per photo
                if base.cells.len() > lcc_layout::MAX_CELLS {
                    return Err(PrintError::Invalid(format!(
                        "a grid of {} cells is more than the {} a page holds",
                        base.cells.len(),
                        lcc_layout::MAX_CELLS
                    )));
                }
                vec![base]
            }
            LayoutStyle::PicturePackage(spec) => lcc_layout::package::package_pages(&self.page, &spec.cells, spec.gap)?,
            LayoutStyle::CustomPackage { pages: custom } => {
                if custom.is_empty() {
                    return Err(PrintError::Invalid("a custom package needs a page".into()));
                }
                custom.clone()
            }
        })
    }

    /// How [`Self::build`] spreads `count` photos over pages of `templates`.
    fn paging(&self, templates: &[PageLayout], count: usize) -> Paging {
        let slots: Vec<usize> =
            templates.iter().map(|p| p.cells.iter().filter(|c| c.as_photo().is_some_and(|p| p.photo.is_none())).count()).collect();
        let total: usize = slots.iter().fold(0, |sum, n| sum.saturating_add(*n));
        let package = matches!(self.layout, LayoutStyle::PicturePackage(_));
        if count == 0 || (!package && total == 0) {
            Paging::Templates
        } else if package || self.image.repeat_one {
            Paging::PerPhoto
        } else {
            Paging::Filled { slots, total }
        }
    }

    /// The pages [`Self::build`] makes for `count` photos, without making them; an error past the page limit.
    pub fn page_count(&self, count: usize) -> Result<usize> {
        self.validate()?;
        if count > MAX_PHOTOS {
            return Err(PrintError::Invalid(format!("at most {MAX_PHOTOS} photos per print job")));
        }
        let templates = self.templates()?;
        let per = templates.len();
        let pages = match self.paging(&templates, count) {
            Paging::Templates => per,
            Paging::PerPhoto => count.saturating_mul(per),
            Paging::Filled { slots, total } => {
                // whole rounds of the templates, then as many of the next as the rest needs; a round's trailing
                // pages without a photo are only made while photos remain
                let (mut rounds, mut rest) = (count / total.max(1), count % total.max(1));
                if rest == 0 {
                    rounds = rounds.saturating_sub(1);
                    rest = total;
                }
                let mut held = 0;
                let last = slots.iter().position(|n| {
                    held += n;
                    held >= rest
                });
                rounds.saturating_mul(per).saturating_add(last.map_or(per, |i| i + 1)).max(placed_through(&templates))
            }
        };
        if pages > lcc_layout::MAX_PAGES {
            return Err(PrintError::Invalid(format!(
                "this job would need {pages} pages and the most is {}: select fewer photos or use a layout with more photos per page",
                lcc_layout::MAX_PAGES
            )));
        }
        Ok(pages)
    }

    /// Page `page` (from 0) of what [`Self::build`] makes for `count` photos, as a document of that one page; only
    /// the photos on it are asked for, so a preview of a large job stays cheap. `ids(range)` gives the photos at
    /// those positions of the job. A page past the last is the last.
    pub fn build_page(&self, count: usize, page: usize, ids: impl FnOnce(std::ops::Range<usize>) -> Vec<String>) -> Result<Document> {
        let pages = self.page_count(count)?;
        let page = page.min(pages.saturating_sub(1));
        let templates = self.templates()?;
        let per = templates.len().max(1);
        let (range, at) = match self.paging(&templates, count) {
            Paging::Templates => (0..0, page),
            Paging::PerPhoto => (page / per..page / per + 1, page % per),
            Paging::Filled { total, .. } => {
                let start = (page / per).saturating_mul(total);
                // one photo more than the round holds, so that its pages without a photo are made as in the whole job
                (start..count.min(start.saturating_add(total).saturating_add(1)), page % per)
            }
        };
        let mut doc = self.build(&ids(range))?;
        let wanted = doc.pages.get(at).cloned().ok_or_else(|| PrintError::Invalid("no such page".into()))?;
        doc.pages = vec![wanted];
        Ok(doc)
    }

    /// The photos a Custom Package already has in a cell: a job doesn't deal them into its empty cells as well, so
    /// rendering a print with its own photos gives the pages as placed. Empty for other layouts, and with Repeat One
    /// Photo per Page, where every photo gets pages of its own.
    pub fn placed_photos(&self) -> HashSet<&str> {
        match &self.layout {
            LayoutStyle::CustomPackage { pages } if !self.image.repeat_one => {
                pages.iter().flat_map(|p| p.photo_cells()).filter_map(|c| c.photo.as_deref()).collect()
            }
            _ => HashSet::new(),
        }
    }

    /// The pages for `photos` (catalog ids as text).
    pub fn build(&self, photos: &[String]) -> Result<Document> {
        let placed = self.placed_photos();
        let dealt: Cow<'_, [String]> =
            if placed.is_empty() { photos.into() } else { photos.iter().filter(|p| !placed.contains(p.as_str())).cloned().collect() };
        let photos: &[String] = &dealt;
        self.page_count(photos.len())?;
        let fit = if self.image.zoom_to_fill { Fit::Fill } else { Fit::Fit };
        let templates = self.templates()?;
        // a picture package is pages of one photo each
        let repeat_one = self.image.repeat_one || matches!(self.layout, LayoutStyle::PicturePackage(_));
        let mut pages = fill(&templates, photos, repeat_one)?;
        // the photos to deal can run out before a page that has a photo placed on it: that page is still made
        if let Some(rest) = templates.get(pages.len()..placed_through(&templates)) {
            pages.extend_from_slice(rest);
        }
        for p in &mut pages {
            for c in p.cells.iter_mut().filter_map(Cell::as_photo_mut) {
                if !matches!(self.layout, LayoutStyle::CustomPackage { .. }) {
                    c.fit = fit;
                }
                c.rotate_to_fit |= self.image.rotate_to_fit;
                if self.image.stroke.is_some() {
                    c.stroke = self.image.stroke;
                }
            }
            self.decorate(p);
            self.add_cut_guides(p);
        }
        let mut page = self.page.clone();
        page.background = self.options.background;
        let doc = Document { pages, text_codes: self.text_codes, ..Document::new(CreationKind::Print, page) };
        doc.validate()?;
        Ok(doc)
    }

    /// A package's Cut Guides, put under every other cell of the page (black, or white on a
    /// dark page background). Text cells' photo sources move along with the cells.
    fn add_cut_guides(&self, p: &mut PageLayout) {
        if matches!(self.layout, LayoutStyle::SingleImage { .. }) || self.options.cut_guides == CutGuides::Off {
            return;
        }
        let photos: Vec<Rect> = p.cells.iter().filter(|c| c.as_photo().is_some()).map(|c| c.rect).collect();
        let guides = cut_guide_cells(self.options.cut_guides, &self.page, &photos, self.guide_ink());
        put_under(p, guides);
    }

    /// Black, or white on a dark page background.
    fn guide_ink(&self) -> Color {
        let [r, g, b, _] = self.options.background;
        let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
        if luma < 128.0 { lcc_layout::WHITE } else { lcc_layout::BLACK }
    }

    /// What a printer is sent: a page the size of the paper. A larger one would be shrunk to fit, so crop marks are
    /// drawn on the page at each picture's corners and the bleed is left off. A PDF file keeps both outside the page
    /// ([`crate::output::to_pdf`]). Returns the settings and pages to output, and what to warn about.
    ///
    /// `size_of` gives a photo's width and height, or `None` when it can't be read.
    pub fn for_paper(&self, doc: &Document, size_of: &mut dyn FnMut(&str) -> Option<(usize, usize)>) -> (PrintSettings, Document, Vec<String>) {
        let (mut settings, mut doc, mut warnings) = (self.clone(), doc.clone(), Vec::new());
        let marks = self.page_crop_marks();
        settings.options.crop_marks = false;
        settings.page.bleed = 0.0;
        doc.page.bleed = 0.0;
        if !marks {
            return (settings, doc, warnings);
        }
        let need = CUT_MARK_GAP_PT + CUT_MARK_PT - FIT_SLACK_PT;
        let (w, h) = (doc.page.size.w, doc.page.size.h);
        let (mut cut_off, mut left_out) = (false, 0);
        let mut sizes: std::collections::HashMap<String, Option<(usize, usize)>> = std::collections::HashMap::new();
        for page in &mut doc.pages {
            let mut pictures = Vec::new();
            for c in &page.cells {
                let Some(p) = c.as_photo() else { continue };
                let Some(id) = p.photo.as_deref() else { continue };
                // only a fitted picture can stop short of its cell
                let size = (p.fit == Fit::Fit).then(|| *sizes.entry(id.to_string()).or_insert_with(|| size_of(id))).flatten();
                let r = picture_rect(c.rect, p, size);
                cut_off |= r.x < need || r.y < need || w - r.right() < need || h - r.bottom() < need;
                pictures.push(r);
            }
            let cells = cut_guide_cells(CutGuides::CropMarks, &doc.page, &pictures, self.guide_ink());
            left_out += put_under(page, cells);
        }
        if cut_off {
            let mm = (CUT_MARK_GAP_PT + CUT_MARK_PT) * 25.4 / 72.0;
            warnings.push(format!(
                "crop marks need {} pt ({mm:.0} mm) of paper around each picture: some are cut off at the edge of the paper",
                CUT_MARK_GAP_PT + CUT_MARK_PT
            ));
        }
        if left_out > 0 {
            warnings.push("some crop marks are left out: the page has too many cells".into());
        }
        (settings, doc, warnings)
    }

    /// A warning when a Photo Info line has no room: it runs into another photo, into the page's footer or off the
    /// paper. Nothing is moved (the Gap and margins are the person's to set). Names the first such page.
    pub fn caption_warning(&self, doc: &Document) -> Option<String> {
        let page = doc.pages.iter().position(|p| self.captions_crowded(p, doc.page.size))?;
        Some(format!(
            "page {}: Photo Info has no room under some photos, so it runs into a photo, the footer or off the paper; \
             allow more space (Gap or margins) or use a smaller Font Size",
            page + 1
        ))
    }

    /// Whether some Photo Info line of `page`, on paper of size `paper`, has no room ([`Self::caption_warning`]).
    pub fn captions_crowded(&self, page: &PageLayout, paper: Size) -> bool {
        if self.options.photo_info.as_deref().is_none_or(|t| t.trim().is_empty()) {
            return false;
        }
        // where the footer has text: a page number alone takes only the right end of its line
        let footer = (self.options.page_info || self.options.page_numbers).then(|| {
            let content = self.page.content();
            let w = if self.options.page_info { content.w } else { self.number_width() };
            Rect::new(content.right() - w, self.footer_y(), w, self.options.font_size * 1.6)
        });
        let photos: Vec<Rect> = page.cells.iter().filter(|c| c.as_photo().is_some()).map(|c| c.rect).collect();
        photos.iter().enumerate().any(|(i, r)| {
            let line = caption_rect(*r, self.options.font_size);
            line.bottom() > paper.h + FIT_SLACK_PT
                || footer.is_some_and(|f| overlap(line, f))
                || photos.iter().enumerate().any(|(j, other)| i != j && overlap(line, *other))
        })
    }

    /// How much of the right end of the footer the page number's text takes.
    fn number_width(&self) -> f32 {
        (self.options.font_size * 12.0).min(self.page.content().w / 2.0)
    }

    /// The top of the footer line: centred in the bottom margin when there is room, else just inside the content.
    fn footer_y(&self) -> f32 {
        let line = self.options.font_size * 1.6;
        let m = self.page.margins;
        if m.bottom >= line { self.page.size.h - m.bottom + (m.bottom - line) / 2.0 } else { self.page.content().bottom() - line }
    }

    /// Page options as text cells.
    fn decorate(&self, p: &mut PageLayout) {
        let o = &self.options;
        let style = TextStyle { size: o.font_size, color: [60, 60, 60, 255], ..TextStyle::default() };
        let line = o.font_size * 1.6;
        let photo_cells: Vec<(usize, Rect)> =
            p.cells.iter().enumerate().filter(|(_, c)| matches!(c.kind, CellKind::Photo(_))).map(|(i, c)| (i, c.rect)).collect();
        if let Some(t) = o.photo_info.as_deref().filter(|t| !t.trim().is_empty()) {
            for (i, r) in &photo_cells {
                p.cells.push(Cell {
                    rect: caption_rect(*r, o.font_size),
                    kind: CellKind::Text(TextCell { text: t.into(), style: TextStyle { align: Align::Center, ..style.clone() }, source: Some(*i) }),
                });
            }
        }
        let content = self.page.content();
        let m = self.page.margins;
        let fy = self.footer_y();
        // page numbers have the right end of the footer to themselves when the page info shares it
        let numbers = if o.page_info && o.page_numbers { self.number_width() } else { content.w };
        if o.page_info {
            let info = format!("{} · page {{Page}}", self.info_line());
            let w = if o.page_numbers { content.w - numbers } else { content.w };
            p.cells.push(Cell::text(Rect::new(content.x, fy, w, line), info, style.clone()));
        }
        if o.page_numbers {
            p.cells.push(Cell::text(
                Rect::new(content.x + content.w - numbers, fy, numbers, line),
                "Page {Page} of {Pages}",
                TextStyle { align: Align::Right, ..style.clone() },
            ));
        }
        if let Some(plate) = o.identity_plate.as_ref().filter(|p| !p.text.trim().is_empty()) {
            let a = (f32::from(plate.color[3]) * plate.opacity.clamp(0.0, 1.0)).round() as u8;
            let ps = TextStyle {
                size: plate.size,
                color: [plate.color[0], plate.color[1], plate.color[2], a],
                align: Align::Center,
                ..TextStyle::default()
            };
            let h = plate.size * 1.5;
            if plate.every_image {
                // each plate is about the photo cell it sits on, as the Photo Info text is: without the source a plate's
                // {Title}, {Seq} or {Folder} would describe the page's first photo on every cell
                for (i, r) in &photo_cells {
                    p.cells.push(Cell {
                        rect: Rect::new(r.x, r.bottom() - h - r.h * 0.04, r.w, h),
                        kind: CellKind::Text(TextCell { text: plate.text.clone(), style: ps.clone(), source: Some(*i) }),
                    });
                }
            } else {
                let y = if m.top >= h { (m.top - h) / 2.0 } else { content.y };
                p.cells.push(Cell::text(Rect::new(content.x, y, content.w, h), plate.text.clone(), ps));
            }
        }
    }
}

/// How photos are spread over a job's pages.
enum Paging {
    /// No photo to place: the templates as they are.
    Templates,
    /// Each photo takes every template.
    PerPhoto,
    /// Photos fill the templates' empty cells in turn; `slots` per template, `total` per round.
    Filled { slots: Vec<usize>, total: usize },
}

/// The pages of `templates` a job makes at least: through the last one with a photo already in a cell.
fn placed_through(templates: &[PageLayout]) -> usize {
    templates.iter().rposition(|p| p.photo_cells().any(|c| c.photo.is_some())).map_or(0, |i| i + 1)
}

/// `templates` filled with `photos` by [`lcc_layout::fill_slots`], the rule layout templates use.
fn fill(templates: &[PageLayout], photos: &[String], repeat_one: bool) -> Result<Vec<PageLayout>> {
    // (too many pages is all it refuses)
    lcc_layout::fill_slots(templates, photos, repeat_one).map_err(|_| PrintError::Invalid("too many pages".into()))
}

/// Built-in print templates (own designs): (name, settings).
pub fn builtin_templates() -> Vec<(String, PrintSettings)> {
    let letter = PrintSettings::default();
    let with = |name: &str, f: &dyn Fn(&mut PrintSettings)| {
        let mut s = letter.clone();
        f(&mut s);
        (name.to_string(), s)
    };
    let grid = |rows, cols, gutter| LayoutStyle::SingleImage { grid: Grid::new(rows, cols).with_gutter(gutter) };
    vec![
        with("1 Large with Stroke", &|s| {
            s.image.stroke = Some(Stroke { width: 1.0, color: lcc_layout::BLACK });
        }),
        with("Fine Art Mat", &|s| {
            s.page.margins = Insets { top: 90.0, right: 90.0, bottom: 150.0, left: 90.0 };
            s.options.photo_info = Some("{Title}".into());
            s.options.font_size = 11.0;
        }),
        with("Maximize Size", &|s| {
            s.page.margins = Insets::all(18.0);
            s.image.rotate_to_fit = true;
        }),
        with("2×2 Cells", &|s| {
            s.layout = grid(2, 2, 18.0);
            s.image.zoom_to_fill = true;
        }),
        with("4 Wide", &|s| {
            s.set_paper(inch(8.5, 11.0), true);
            s.layout = grid(1, 4, 9.0);
            s.image.zoom_to_fill = true;
        }),
        with("4×5 Contact Sheet", &|s| {
            s.layout = grid(5, 4, 9.0);
            s.options.photo_info = Some("{Filename}".into());
            s.options.page_numbers = true;
        }),
        with("5×8 Contact Sheet", &|s| {
            s.layout = grid(8, 5, 6.0);
            s.options.photo_info = Some("{Filename}".into());
            s.options.font_size = 6.0;
            s.options.page_numbers = true;
        }),
        with("Triptych", &|s| {
            s.set_paper(inch(8.5, 11.0), true);
            s.layout = grid(1, 3, 12.0);
            s.image.zoom_to_fill = true;
        }),
        with("(1) 4×6, (6) 2×3", &|s| {
            s.layout = LayoutStyle::PicturePackage(PackageSpec {
                cells: package_cells(&[(4.0, 6.0), (2.0, 3.0), (2.0, 3.0), (2.0, 3.0), (2.0, 3.0), (2.0, 3.0), (2.0, 3.0)]),
                gap: 9.0,
            });
            s.image.zoom_to_fill = true;
            s.options.cut_guides = CutGuides::CropMarks;
        }),
        with("(2) 5×7", &|s| {
            s.layout = LayoutStyle::PicturePackage(PackageSpec { cells: package_cells(&[(7.0, 5.0), (7.0, 5.0)]), gap: 9.0 });
            s.image.zoom_to_fill = true;
        }),
        with("Custom Centered", &|s| {
            let c = s.page.content();
            let big = Rect::new(c.x + c.w * 0.1, c.y + c.h * 0.05, c.w * 0.8, c.h * 0.55);
            let small = |i: f32| Rect::new(c.x + c.w * (0.1 + 0.275 * i), c.y + c.h * 0.65, c.w * 0.25, c.h * 0.25);
            s.layout = LayoutStyle::CustomPackage {
                pages: vec![PageLayout {
                    cells: vec![Cell::photo(big), Cell::photo(small(0.0)), Cell::photo(small(1.0)), Cell::photo(small(2.0))],
                    guides: Vec::new(),
                }],
            };
        }),
    ]
}

fn package_cells(inches: &[(f32, f32)]) -> Vec<Size> {
    inches.iter().map(|&(w, h)| inch(w, h)).collect()
}

/// `b` over `a`: objects key by key, anything else replaced.
fn merge(a: &mut Value, b: &Value) {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(x) if x.is_object() && v.is_object() => merge(x, v),
                    _ => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (a, b) => *a = b.clone(),
    }
}

/// The first key of `patch` that the settings read from it (`kept`) don't have.
fn unknown_key(patch: &Value, kept: &Value, at: &str) -> Option<String> {
    match (patch, kept) {
        (Value::Object(p), Value::Object(k)) => p.iter().find_map(|(key, v)| {
            let path = if at.is_empty() { key.clone() } else { format!("{at}.{key}") };
            match k.get(key) {
                Some(kv) => unknown_key(v, kv, &path),
                None => (!(LEFT_OUT_WHEN_EMPTY.contains(&key.as_str()) && says_nothing(v))).then_some(path),
            }
        }),
        (Value::Array(p), Value::Array(k)) => p.iter().zip(k).enumerate().find_map(|(i, (v, kv))| unknown_key(v, kv, &format!("{at}[{i}]"))),
        _ => None,
    }
}

/// The settings that writing leaves out when they hold nothing: given empty, they are no unknown ones.
const LEFT_OUT_WHEN_EMPTY: [&str; 11] =
    ["driver", "mediaType", "mediaSource", "printQuality", "sides", "photo", "stroke", "family", "source", "fill", "guides"];

/// A value that a setting left out stands for.
fn says_nothing(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.values().all(says_nothing),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    /// Print settings saved without the text-code rules number keep the earlier rules, through loading, patching and
    /// the layout built from them; new ones have the current rules.
    #[test]
    fn saved_print_settings_keep_their_text_code_rules() {
        use lcc_layout::tokens::TextCodes;
        let new = super::PrintSettings::default();
        assert_eq!(new.text_codes, TextCodes::CURRENT);
        let old = super::PrintSettings::from_json("{}").unwrap();
        assert_eq!(old.text_codes, TextCodes::EARLIER);
        assert_eq!(old.build(&["1".to_string()]).unwrap().text_codes, TextCodes::EARLIER);
        assert_eq!(new.build(&["1".to_string()]).unwrap().text_codes, TextCodes::CURRENT);
        let patched = old.patched(&serde_json::json!({"options": {"pageNumbers": true}})).unwrap();
        assert_eq!(patched.text_codes, TextCodes::EARLIER);
        assert_eq!(old.patched(&serde_json::json!({"textCodes": 2})).unwrap().text_codes, TextCodes::CURRENT);
        let again: super::PrintSettings = super::PrintSettings::from_json(&serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(again.text_codes, TextCodes::EARLIER);
    }

    /// Which paper a page is: each paper is itself either way up and none is another; a side within the tolerance
    /// still is, one at it or past it is not; a size that is no number is no paper.
    #[test]
    fn a_page_is_the_paper_whose_sides_it_matches_either_way_up() {
        use super::{PAPER_TOLERANCE, PAPERS, paper_for};
        use lcc_layout::Size;
        for p in PAPERS {
            for (w, h) in [(p.size.w, p.size.h), (p.size.h, p.size.w)] {
                assert_eq!(paper_for(Size { w, h }).map(|q| q.key), Some(p.key), "{} {w}x{h}", p.key);
            }
        }
        for (i, a) in PAPERS.iter().enumerate() {
            for b in &PAPERS[i + 1..] {
                let apart = |x: f32, y: f32| (x - y).abs() >= PAPER_TOLERANCE;
                let same = !(apart(a.size.w, b.size.w) || apart(a.size.h, b.size.h)) || !(apart(a.size.w, b.size.h) || apart(a.size.h, b.size.w));
                assert!(!same, "{} and {} are one paper", a.key, b.key);
            }
        }
        let letter = PAPERS[0].size;
        assert_eq!(PAPERS[0].key, "letter");
        let off = |d: f32| paper_for(Size { w: letter.w + d, h: letter.h }).map(|p| p.key);
        assert_eq!(off(PAPER_TOLERANCE - 0.01), Some("letter"), "just inside");
        assert_eq!(off(-(PAPER_TOLERANCE - 0.01)), Some("letter"));
        assert_eq!(off(PAPER_TOLERANCE), None, "at the tolerance is not within it");
        assert_eq!(off(PAPER_TOLERANCE + 0.01), None);
        // the same edges on the height, and with the page turned the other way up
        let on_height = |d: f32| paper_for(Size { w: letter.w, h: letter.h + d }).map(|p| p.key);
        let turned = |d: f32| paper_for(Size { w: letter.h + d, h: letter.w }).map(|p| p.key);
        let turned_height = |d: f32| paper_for(Size { w: letter.h, h: letter.w + d }).map(|p| p.key);
        for (inside, at) in [(on_height(0.49), on_height(0.5)), (turned(-0.49), turned(0.5)), (turned_height(0.49), turned_height(-0.5))] {
            assert_eq!((inside, at), (Some("letter"), None));
        }
        for bad in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
            assert!(paper_for(Size { w: bad, h: letter.h }).is_none(), "{bad}");
        }
    }

    use super::*;

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("p{i}")).collect()
    }

    /// [`PrintSettings::page_count`] and [`PrintSettings::build_page`] say what [`PrintSettings::build`] makes.
    #[test]
    fn page_counts_and_single_pages_match_the_whole_job() {
        let custom = |slots: &[usize]| LayoutStyle::CustomPackage {
            pages: slots
                .iter()
                .map(|n| PageLayout {
                    cells: (0..*n).map(|i| Cell::photo(Rect::new(10.0 + i as f32 * 40.0, 10.0, 30.0, 30.0))).collect(),
                    ..PageLayout::default()
                })
                .collect(),
        };
        let mut layouts: Vec<PrintSettings> = crate::job::builtin_templates().into_iter().map(|(_, s)| s).collect();
        for slots in [&[2, 0][..], &[0, 3], &[1, 2, 1], &[0]] {
            layouts.push(PrintSettings { layout: custom(slots), ..PrintSettings::default() });
        }
        for mut settings in layouts {
            settings.options.page_numbers = true;
            for repeat in [false, true] {
                settings.image.repeat_one = repeat;
                for n in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 23] {
                    let whole = settings.build(&ids(n)).unwrap();
                    assert_eq!(settings.page_count(n).unwrap(), whole.pages.len(), "{n} photos, repeat {repeat}: {:?}", settings.layout);
                    for (i, page) in whole.pages.iter().enumerate() {
                        let one = settings.build_page(n, i, |r| ids(n)[r].to_vec()).unwrap();
                        assert_eq!(one.pages, std::slice::from_ref(page), "page {i} of {n}, repeat {repeat}: {:?}", settings.layout);
                    }
                }
            }
        }
    }

    #[test]
    fn a_job_over_the_page_limit_says_how_many_pages_and_what_to_do() {
        let one_up = PrintSettings::default();
        assert_eq!(one_up.page_count(lcc_layout::MAX_PAGES).unwrap(), lcc_layout::MAX_PAGES);
        let e = one_up.page_count(lcc_layout::MAX_PAGES + 1).unwrap_err().to_string();
        assert!(e.contains("2001 pages") && e.contains("fewer photos"), "{e}");
        assert!(one_up.page_count(MAX_PHOTOS + 1).is_err());
    }

    #[test]
    fn contact_sheet_paginates_and_adds_info() {
        let (_, s) = builtin_templates().into_iter().find(|(n, _)| n == "4×5 Contact Sheet").unwrap();
        let doc = s.build(&ids(45)).unwrap();
        assert_eq!(doc.pages.len(), 3);
        assert_eq!(doc.photos().len(), 45);
        // 20 photos + 20 captions + page numbers
        assert_eq!(doc.pages[0].cells.len(), 41);
        assert_eq!(doc.pages[2].photo_cells().filter(|c| c.photo.is_some()).count(), 5);
    }

    /// An identity plate on every image is about the photo it sits on, not the page's first photo (a plate that says
    /// `{Title}` or `{Seq}` is how a person meets those tokens).
    #[test]
    fn a_plate_on_every_image_is_about_its_own_photo() {
        let (_, mut s) = builtin_templates().into_iter().find(|(n, _)| n == "4×5 Contact Sheet").unwrap();
        s.options.photo_info = None;
        s.options.identity_plate = Some(IdentityPlate { text: "{Title}".into(), every_image: true, ..IdentityPlate::default() });
        let doc = s.build(&ids(6)).unwrap();
        let page = &doc.pages[0];
        let info_of = |id: &str| lcc_layout::tokens::PhotoInfo { title: id.to_string(), ..Default::default() };
        let infos = lcc_layout::tokens::page_infos(page, &info_of, 1, 1);
        let said: Vec<String> = page
            .cells
            .iter()
            .filter_map(|c| match &c.kind {
                CellKind::Text(t) if t.text == "{Title}" => Some(lcc_layout::tokens::text_of(t, &infos, 1, 1, Default::default())),
                _ => None,
            })
            .collect();
        let named: Vec<&str> = said.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
        assert_eq!(named, ["p0", "p1", "p2", "p3", "p4", "p5"], "each cell's plate names its own photo");
        assert_eq!(said.len(), 20, "a plate on every cell of the sheet");
        assert!(said[6..].iter().all(String::is_empty), "none on the slots with no photo: {said:?}");
    }

    #[test]
    fn package_repeats_one_photo_per_package() {
        let (_, s) = builtin_templates().into_iter().find(|(n, _)| n.starts_with("(1) 4×6")).unwrap();
        let doc = s.build(&ids(2)).unwrap();
        assert!(doc.pages.len() >= 2);
        assert!(doc.pages[0].photo_cells().all(|c| c.photo.as_deref() == Some("p0")));
        assert_eq!(
            doc.pages[0].photo_cells().count()
                + doc.pages.get(1).filter(|p| p.photo_cells().all(|c| c.photo.as_deref() == Some("p0"))).map_or(0, |p| p.photo_cells().count()),
            7
        );
    }

    #[test]
    fn custom_package_keeps_assigned_photos() {
        let (_, mut s) = builtin_templates().into_iter().find(|(n, _)| n == "Custom Centered").unwrap();
        if let LayoutStyle::CustomPackage { pages } = &mut s.layout {
            pages[0].cells[0].as_photo_mut().unwrap().photo = Some("fixed".into());
        }
        let doc = s.build(&ids(4)).unwrap();
        assert_eq!(doc.pages.len(), 2); // 3 free cells per page
        assert!(doc.pages.iter().all(|p| p.cells[0].as_photo().unwrap().photo.as_deref() == Some("fixed")));
    }

    /// A saved print rendered with its own photos: a placed photo isn't dealt into an empty cell as well.
    #[test]
    fn a_placed_photo_is_not_dealt_into_an_empty_cell() {
        let (_, mut s) = builtin_templates().into_iter().find(|(n, _)| n == "Custom Centered").unwrap();
        let LayoutStyle::CustomPackage { pages } = &mut s.layout else { panic!("Custom Centered is a custom package") };
        let free = pages[0].cells.len() - 1;
        pages[0].cells[0].as_photo_mut().unwrap().photo = Some("1".into());
        let only_placed = s.build(&["1".to_string()]).unwrap();
        assert_eq!(only_placed.pages.len(), 1);
        assert_eq!(only_placed.pages[0].photo_cells().filter(|c| c.photo.is_none()).count(), free, "empty cells stay empty");
        // a photo that isn't placed is still dealt, and so is every photo with Repeat One Photo per Page
        let other = s.build(&["1".to_string(), "2".to_string()]).unwrap();
        assert_eq!(other.pages.len(), 1);
        assert_eq!(other.pages[0].photo_cells().filter(|c| c.photo.as_deref() == Some("2")).count(), 1);
        s.image.repeat_one = true;
        assert!(s.placed_photos().is_empty());
        assert_eq!(s.build(&["1".to_string()]).unwrap().pages[0].photo_cells().filter(|c| c.photo.as_deref() == Some("1")).count(), free + 1);
    }

    /// A photo placed on a later page stays in the job when the photos to deal run out before that page.
    #[test]
    fn a_page_with_a_placed_photo_is_made_however_few_photos_are_dealt() {
        let cell = |photo: Option<&str>| {
            let mut c = Cell::photo(Rect::new(36.0, 36.0, 100.0, 100.0));
            c.as_photo_mut().unwrap().photo = photo.map(str::to_string);
            PageLayout { cells: vec![c], guides: Vec::new() }
        };
        let s =
            PrintSettings { layout: LayoutStyle::CustomPackage { pages: vec![cell(None), cell(Some("9")), cell(None)] }, ..PrintSettings::default() };
        let held = |d: &Document| d.pages.iter().map(|p| p.photo_cells().next().and_then(|c| c.photo.clone())).collect::<Vec<_>>();
        let some = |ids: &[&str]| ids.iter().map(|i| i.to_string()).collect::<Vec<_>>();
        for (given, dealt, want) in [
            (&["9"][..], &[][..], &[None, Some("9"), None][..]),
            (&["1", "9"], &["1"], &[Some("1"), Some("9")]),
            (&["1"], &["1"], &[Some("1"), Some("9")]),
            (&["1", "2"], &["1", "2"], &[Some("1"), Some("9"), Some("2")]),
            // a later round stops at its last photo, as before
            (&["1", "2", "3"], &["1", "2", "3"], &[Some("1"), Some("9"), Some("2"), Some("3")]),
        ] {
            let want: Vec<Option<String>> = want.iter().map(|p| p.map(str::to_string)).collect();
            let doc = s.build(&some(given)).unwrap();
            assert_eq!(held(&doc), want, "{given:?}");
            let dealt = some(dealt);
            assert_eq!(s.page_count(dealt.len()).unwrap(), want.len(), "{given:?}");
            for (at, photo) in want.iter().enumerate() {
                let one = s.build_page(dealt.len(), at, |range| dealt[range].to_vec()).unwrap();
                assert_eq!(held(&one), std::slice::from_ref(photo), "{given:?} page {at}");
            }
        }
    }

    #[test]
    fn settings_round_trip_and_reject_hostile_values() {
        for (_, s) in builtin_templates() {
            let back = PrintSettings::from_json(&s.to_json().unwrap()).unwrap();
            assert_eq!(back, s);
            s.build(&[]).unwrap();
        }
        let mut s = PrintSettings::default();
        s.job.dpi = f32::NAN;
        assert!(s.build(&ids(1)).is_err());
        assert!(PrintSettings::from_json(r#"{"job":{"dpi":1e9}}"#).is_err());
        assert!(PrintSettings::from_json("{").is_err());
        let mut s = PrintSettings { layout: LayoutStyle::SingleImage { grid: Grid::new(0, 3) }, ..PrintSettings::default() };
        assert!(s.build(&ids(1)).is_err());
        s.layout = LayoutStyle::PicturePackage(PackageSpec { cells: vec![Size::new(1e6, 10.0)], gap: 0.0 });
        assert!(s.build(&ids(1)).is_err());
        assert!(PrintSettings::default().build(&ids(MAX_PHOTOS + 1)).is_err());
    }

    /// Page crop marks belong to Single Image / Contact Sheet; a package has Cut Guides instead.
    #[test]
    fn page_crop_marks_are_for_single_image_pages_only() {
        let mut s = PrintSettings::default();
        assert!(!s.page_crop_marks());
        s.options.crop_marks = true;
        assert!(s.page_crop_marks());
        s.layout = LayoutStyle::PicturePackage(PackageSpec { cells: vec![Size::new(100.0, 100.0)], gap: 0.0 });
        assert!(!s.page_crop_marks(), "a stale flag on a picture package");
        s.layout = LayoutStyle::CustomPackage { pages: vec![PageLayout::default()] };
        assert!(!s.page_crop_marks(), "a stale flag on a custom package");
    }
    fn graphics(p: &PageLayout) -> Vec<Rect> {
        p.cells.iter().filter(|c| matches!(c.kind, CellKind::Graphic(_))).map(|c| c.rect).collect()
    }

    #[test]
    fn package_cut_guides_go_under_the_photos() {
        let (_, mut s) = builtin_templates().into_iter().find(|(n, _)| n == "(2) 5×7").unwrap();
        s.options.photo_info = Some("{Filename}".into());
        assert!(graphics(&s.build(&ids(1)).unwrap().pages[0]).is_empty(), "off by default");

        s.options.cut_guides = CutGuides::Lines;
        let doc = s.build(&ids(1)).unwrap();
        let page = &doc.pages[0];
        let lines = graphics(page);
        // one full-height line per distinct photo x edge, one full-width line per y edge
        let distinct = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v.dedup();
            v.len()
        };
        let photos: Vec<Rect> = page.cells.iter().filter(|c| c.as_photo().is_some()).map(|c| c.rect).collect();
        let vertical = lines.iter().filter(|r| r.h == s.page.size.h).count();
        let horizontal = lines.iter().filter(|r| r.w == s.page.size.w).count();
        assert_eq!(vertical, distinct(photos.iter().flat_map(|r| [r.x, r.right()]).collect()), "{lines:?}");
        assert_eq!(horizontal, distinct(photos.iter().flat_map(|r| [r.y, r.bottom()]).collect()), "{lines:?}");
        assert_eq!(lines.len(), vertical + horizontal);
        assert!(lines.iter().all(|r| r.w.min(r.h) == CUT_LINE_PT));
        // every guide comes before (under) the photos, and captions still name their photo
        let first_photo = page.cells.iter().position(|c| c.as_photo().is_some()).unwrap();
        assert_eq!(first_photo, lines.len());
        for c in &page.cells {
            if let CellKind::Text(t) = &c.kind
                && let Some(src) = t.source
            {
                assert!(page.cells[src].as_photo().is_some(), "caption source {src} is a photo");
            }
        }

        s.options.cut_guides = CutGuides::CropMarks;
        let marks = graphics(&s.build(&ids(1)).unwrap().pages[0]);
        assert_eq!(marks.len(), photos.len() * 4 * 2, "two marks at each corner of every photo");
        assert!(marks.iter().all(|r| r.w <= CUT_MARK_PT && r.h <= CUT_MARK_PT && r.x >= 0.0 && r.y >= 0.0));
        // a dark page gets white guides
        s.options.background = [10, 10, 10, 255];
        let doc = s.build(&ids(1)).unwrap();
        let ink = doc.pages[0].cells.iter().find_map(|c| match &c.kind {
            CellKind::Graphic(g) => g.fill,
            _ => None,
        });
        assert_eq!(ink, Some(lcc_layout::WHITE));
        // single image pages have Crop Marks, not Cut Guides
        let mut single = PrintSettings::default();
        single.options.cut_guides = CutGuides::Lines;
        assert!(graphics(&single.build(&ids(1)).unwrap().pages[0]).is_empty());
    }

    #[test]
    fn cut_guides_stay_on_the_page_for_hostile_cells() {
        let page = Page::new(inch(8.5, 11.0));
        let cells = [
            Rect::new(-50.0, -50.0, 100.0, 100.0),
            Rect::new(600.0, 780.0, 500.0, 500.0),
            Rect::new(f32::NAN, 0.0, 10.0, 10.0),
            Rect::new(0.0, 0.0, 0.0, 0.0),
        ];
        for g in [CutGuides::Lines, CutGuides::CropMarks] {
            for c in cut_guide_cells(g, &page, &cells, lcc_layout::BLACK) {
                let r = c.rect;
                assert!(r.x.is_finite() && r.y.is_finite() && r.w > 0.0 && r.h > 0.0, "{g:?} {r:?}");
                assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= 612.0 + 1e-3 && r.bottom() <= 792.0 + 1e-3, "{g:?} {r:?}");
            }
        }
        // a custom package full to the cell limit still builds
        let full = PageLayout {
            cells: (0..lcc_layout::MAX_CELLS).map(|i| Cell::photo(Rect::new((i % 40) as f32 * 15.0, (i / 40) as f32 * 15.0, 10.0, 10.0))).collect(),
            guides: Vec::new(),
        };
        let mut s = PrintSettings { layout: LayoutStyle::CustomPackage { pages: vec![full] }, ..PrintSettings::default() };
        s.options.cut_guides = CutGuides::CropMarks;
        let doc = s.build(&[]).unwrap();
        assert!(doc.pages[0].cells.len() <= lcc_layout::MAX_CELLS);
    }

    /// Edges closer than 0.01 pt merge into the line already kept, so a chain of edges each under
    /// 0.01 pt from the next still splits where it has drifted 0.01 pt or more from the kept one.
    /// (The `<` against exactly 0.01 is not testable: no f32 sum is exactly 0.01 pt apart.)
    #[test]
    fn cut_guide_edges_merge_against_the_line_kept_not_the_neighbour() {
        let page = Page::new(inch(8.5, 11.0));
        let photos: Vec<Rect> = [0.0f32, 0.006, 0.012].iter().map(|d| Rect::new(100.0 + d, 100.0, 50.0, 50.0)).collect();
        let lines = cut_guide_cells(CutGuides::Lines, &page, &photos, lcc_layout::BLACK);
        let vertical = lines.iter().filter(|c| c.rect.h > c.rect.w).count();
        assert_eq!(vertical, 4, "100.000 and 100.006 merge, 100.012 is a line of its own; likewise at 150");
    }

    /// Cut guide ink follows the page colour's brightness as Rec. 601 luma (a mid-dark green is
    /// dark by it, light by Rec. 709) and ignores the page colour's alpha.
    #[test]
    fn cut_guide_ink_uses_rec_601_luma_and_ignores_alpha() {
        let ink = |bg: Color| {
            let mut s = PrintSettings {
                layout: LayoutStyle::PicturePackage(PackageSpec { cells: vec![Size::new(200.0, 150.0)], gap: 9.0 }),
                ..PrintSettings::default()
            };
            s.options.cut_guides = CutGuides::Lines;
            s.options.background = bg;
            s.build(&ids(1)).unwrap().pages[0].cells.iter().find_map(|c| match &c.kind {
                CellKind::Graphic(g) => g.fill,
                _ => None,
            })
        };
        // 0.299·0 + 0.587·200 + 0.114·0 = 117.4 (Rec. 709: 143.0)
        assert_eq!(ink([0, 200, 0, 255]), Some(lcc_layout::WHITE));
        // 0.299·200 + 0.587·200 + 0.114·0 = 177.2 (Rec. 709: 185.6): light on both
        assert_eq!(ink([200, 200, 0, 255]), Some(lcc_layout::BLACK));
        // the alpha channel is not part of the brightness: a dark transparent page still gets white guides
        assert_eq!(ink([10, 10, 10, 0]), Some(lcc_layout::WHITE));
        assert_eq!(ink([250, 250, 250, 0]), Some(lcc_layout::BLACK));
    }

    /// Where Cut Guides crop marks go: each corner's two marks point out from the photo, along
    /// its edges extended, 2 pt away and 9 pt long, and sit outside the photo.
    #[test]
    fn crop_mark_cut_guides_point_away_from_the_photo() {
        let page = Page::new(inch(8.5, 11.0));
        let photo = Rect::new(100.0, 200.0, 150.0, 100.0);
        let marks: Vec<Rect> = cut_guide_cells(CutGuides::CropMarks, &page, &[photo], lcc_layout::BLACK).into_iter().map(|c| c.rect).collect();
        assert_eq!(marks.len(), 8);
        let (gap, len, half) = (CUT_MARK_GAP_PT, CUT_MARK_PT, CUT_LINE_PT / 2.0);
        let near = |a: &Rect, b: Rect| (a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3 && (a.w - b.w).abs() < 1e-3 && (a.h - b.h).abs() < 1e-3;
        // (corner x, corner y, direction out of the photo)
        for (x, y, dx, dy) in [(100.0f32, 200.0f32, -1.0f32, -1.0f32), (250.0, 200.0, 1.0, -1.0), (100.0, 300.0, -1.0, 1.0), (250.0, 300.0, 1.0, 1.0)]
        {
            let hx = if dx < 0.0 { x - gap - len } else { x + gap };
            let vy = if dy < 0.0 { y - gap - len } else { y + gap };
            let horizontal = Rect::new(hx, y - half, len, CUT_LINE_PT);
            let vertical = Rect::new(x - half, vy, CUT_LINE_PT, len);
            assert!(marks.iter().any(|m| near(m, horizontal)), "horizontal mark at ({x}, {y}): {marks:?}");
            assert!(marks.iter().any(|m| near(m, vertical)), "vertical mark at ({x}, {y}): {marks:?}");
        }
        // a photo flush with the page edge: marks that would lie off the page are cut to it or dropped
        let flush = Rect::new(0.0, 0.0, 612.0, 100.0);
        let edge: Vec<Rect> = cut_guide_cells(CutGuides::CropMarks, &page, &[flush], lcc_layout::BLACK).into_iter().map(|c| c.rect).collect();
        assert!(!edge.is_empty() && edge.len() < 8, "{edge:?}");
        for m in &edge {
            assert!(m.x >= 0.0 && m.y >= 0.0 && m.right() <= 612.0 && m.bottom() <= 792.0 && m.w > 0.0 && m.h > 0.0, "{m:?} is off the page");
        }
        // no mark enters the photo or touches its corner
        for m in &marks {
            let inside = m.x < photo.right() && m.right() > photo.x && m.y < photo.bottom() && m.bottom() > photo.y;
            assert!(!inside, "{m:?} overlaps the photo");
        }
        // lines: a hairline on each photo edge, full page across
        let lines: Vec<Rect> = cut_guide_cells(CutGuides::Lines, &page, &[photo], lcc_layout::BLACK).into_iter().map(|c| c.rect).collect();
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().any(|r| near(r, Rect::new(100.0 - half, 0.0, CUT_LINE_PT, 792.0))));
        assert!(lines.iter().any(|r| near(r, Rect::new(0.0, 300.0 - half, 612.0, CUT_LINE_PT))));
    }

    /// Lines at and just past the page edge, and edges that are the same line within 0.01 pt.
    #[test]
    fn cut_guide_lines_deduplicate_and_stay_on_the_page() {
        let page = Page::new(inch(8.5, 11.0));
        let lines = |photos: &[Rect]| -> Vec<Rect> {
            cut_guide_cells(CutGuides::Lines, &page, photos, lcc_layout::BLACK).into_iter().map(|c| c.rect).collect()
        };
        let vertical = |v: &[Rect]| v.iter().filter(|r| r.h > r.w).count();
        // two photos side by side: the shared edge is one line unless the edges differ by 0.01 pt or more
        let pair = |gap: f32| [Rect::new(100.0, 100.0, 100.0, 50.0), Rect::new(200.0 + gap, 100.0, 100.0, 50.0)];
        assert_eq!(vertical(&lines(&pair(0.0))), 3);
        assert_eq!(vertical(&lines(&pair(0.005))), 3, "0.005 pt apart is the same line");
        assert_eq!(vertical(&lines(&pair(0.02))), 4, "0.02 pt apart are two lines");
        // an edge exactly on the page edge is drawn, half of it on the page; just past it is not
        let flush = lines(&[Rect::new(0.0, 0.0, 612.0, 792.0)]);
        assert_eq!(flush.len(), 4, "{flush:?}");
        for r in &flush {
            assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= 612.0 && r.bottom() <= 792.0, "{r:?} is off the page");
            assert!(r.w.min(r.h) > 0.0);
        }
        assert!(lines(&[Rect::new(612.1, 792.1, 10.0, 10.0)]).iter().all(|r| r.x < 612.0 && r.y < 792.0));
        assert_eq!(lines(&[Rect::new(612.1, 792.1, 10.0, 10.0)]).len(), 0);
    }

    /// Black ink on a light page, white on a dark one; 127/128 is the boundary.
    #[test]
    fn cut_guide_ink_follows_the_page_brightness() {
        let ink = |bg: Color| {
            let mut s = PrintSettings {
                layout: LayoutStyle::PicturePackage(PackageSpec { cells: vec![Size::new(200.0, 150.0)], gap: 9.0 }),
                ..PrintSettings::default()
            };
            s.options.cut_guides = CutGuides::Lines;
            s.options.background = bg;
            let doc = s.build(&ids(1)).unwrap();
            doc.pages[0].cells.iter().find_map(|c| match &c.kind {
                CellKind::Graphic(g) => g.fill,
                _ => None,
            })
        };
        assert_eq!(ink(lcc_layout::WHITE), Some(lcc_layout::BLACK), "the default page");
        assert_eq!(ink(PageOptions::default().background), Some(lcc_layout::BLACK));
        assert_eq!(ink([127, 127, 127, 255]), Some(lcc_layout::WHITE), "just below mid-grey");
        assert_eq!(ink([129, 129, 129, 255]), Some(lcc_layout::BLACK), "just above");
        assert_eq!(ink([128, 128, 128, 255]), Some(lcc_layout::BLACK), "mid-grey takes black: the threshold is `< 128`");
        assert_eq!(ink([0, 0, 0, 255]), Some(lcc_layout::WHITE));
        assert_eq!(ink([255, 0, 0, 255]), Some(lcc_layout::WHITE), "red is dark (luma 76)");
        assert_eq!(ink([0, 255, 0, 255]), Some(lcc_layout::BLACK), "green is light (luma 150)");
    }
    #[test]
    fn japanese_papers_answer_to_their_customary_names() {
        assert_eq!(paper("L判").map(|p| p.key), Some("l"));
        assert_eq!(paper("l判").map(|p| p.key), Some("l"), "any case");
        assert_eq!(paper(" はがき ").map(|p| p.key), Some("postcard"));
        assert_eq!(paper("2L").map(|p| p.key), Some("2l"));
        let card = paper("名刺").unwrap().size;
        assert!((card.w - 55.0 * 72.0 / 25.4).abs() < 0.01 && card.h > card.w);
        assert!(paper("nope").is_none());
        assert!(paper("").is_none() && paper("  ").is_none());
        // every customary name resolves to a paper that exists, and every paper answers to its key
        for (alias, key) in PAPER_ALIASES {
            assert_eq!(paper(alias).map(|p| p.key), Some(*key), "alias {alias}");
        }
        for p in PAPERS {
            assert_eq!(paper(p.key), Some(*p), "{}", p.key);
            assert_eq!(paper(&p.key.to_uppercase()), Some(*p), "{} in capitals", p.key);
        }
        let keys: Vec<&str> = PAPERS.iter().map(|p| p.key).collect();
        assert!(keys.iter().enumerate().all(|(i, k)| !keys[..i].contains(k)), "paper keys are unique");
    }

    /// The Japanese photo and card sizes, in millimetres, by their customary names.
    #[test]
    fn japanese_paper_sizes_are_the_customary_ones() {
        for (name, w, h) in [
            ("L判", 89.0, 127.0),
            ("2L判", 127.0, 178.0),
            ("KG判", 102.0, 152.0),
            ("はがき", 100.0, 148.0),
            ("往復はがき", 148.0, 200.0),
            ("六切", 203.0, 254.0),
            ("四切", 254.0, 305.0),
            ("名刺", 55.0, 91.0),
        ] {
            let p = paper(name).unwrap_or_else(|| panic!("{name}"));
            let mm = |pt: f32| pt * 25.4 / 72.0;
            assert!((mm(p.size.w) - w).abs() < 0.01 && (mm(p.size.h) - h).abs() < 0.01, "{name}: {:?}", p.size);
            assert!(p.label.contains(&format!("{w:.0} × {h:.0} mm")), "{name}: label {}", p.label);
        }
    }

    /// What any route asks a printer for is 1 to the one limit: at, below and above each end.
    #[test]
    fn copies_are_held_to_the_one_limit_wherever_they_are_sent() {
        let held = [0, 1, 2, MAX_COPIES - 1, MAX_COPIES, MAX_COPIES + 1, u32::MAX].map(lcc_winspool::clamp_copies);
        assert_eq!(held, [1, 1, 2, 998, 999, 999, 999]);
        assert_eq!(MAX_COPIES, 999, "the limit the manual states");
    }

    /// The numeric limits of the settings: at, just below and just above each.
    #[test]
    fn settings_limits_are_pinned_at_their_edges() {
        let ok = |f: &dyn Fn(&mut PrintSettings)| {
            let mut s = PrintSettings::default();
            f(&mut s);
            s.validate().is_ok()
        };
        // resolution 36–1200 ppi
        assert!(!ok(&|s| s.job.dpi = 35.99) && ok(&|s| s.job.dpi = 36.0) && ok(&|s| s.job.dpi = 36.01));
        assert!(ok(&|s| s.job.dpi = 1199.99) && ok(&|s| s.job.dpi = 1200.0) && !ok(&|s| s.job.dpi = 1200.01));
        assert!(!ok(&|s| s.job.dpi = f32::INFINITY) && !ok(&|s| s.job.dpi = f32::NEG_INFINITY) && !ok(&|s| s.job.dpi = 0.0));
        // copies 1–999
        assert!(!ok(&|s| s.job.copies = 0) && ok(&|s| s.job.copies = 1) && ok(&|s| s.job.copies = 2));
        assert!(ok(&|s| s.job.copies = 998) && ok(&|s| s.job.copies = 999) && !ok(&|s| s.job.copies = 1000));
        assert!(!ok(&|s| s.job.copies = u32::MAX));
        // print adjustment −100–100 and font size 2–72 pt
        assert!(ok(&|s| s.job.color.brightness = 100.0) && !ok(&|s| s.job.color.brightness = 100.01));
        assert!(ok(&|s| s.job.color.brightness = -100.0) && !ok(&|s| s.job.color.brightness = -100.01) && ok(&|s| s.job.color.brightness = 99.99));
        assert!(ok(&|s| s.job.color.contrast = -100.0) && !ok(&|s| s.job.color.contrast = -100.01));
        assert!(ok(&|s| s.job.color.contrast = 100.0) && !ok(&|s| s.job.color.contrast = 100.01) && ok(&|s| s.job.color.contrast = -99.99));
        assert!(!ok(&|s| s.job.color.brightness = f32::NAN) && !ok(&|s| s.job.color.brightness = f32::INFINITY));
        assert!(!ok(&|s| s.options.font_size = 1.99) && ok(&|s| s.options.font_size = 2.0));
        assert!(ok(&|s| s.options.font_size = 72.0) && !ok(&|s| s.options.font_size = 72.01));
        // identity plate size 2–400 pt, opacity a finite number
        let plate = |size: f32, opacity: f32| IdentityPlate { text: "x".into(), size, opacity, ..Default::default() };
        assert!(!ok(&|s| s.options.identity_plate = Some(plate(1.99, 1.0))) && ok(&|s| s.options.identity_plate = Some(plate(2.0, 1.0))));
        assert!(ok(&|s| s.options.identity_plate = Some(plate(400.0, 1.0))) && !ok(&|s| s.options.identity_plate = Some(plate(400.01, 1.0))));
        assert!(!ok(&|s| s.options.identity_plate = Some(plate(10.0, f32::NAN))) && !ok(&|s| s.options.identity_plate = Some(plate(f32::NAN, 1.0))));
        assert!(ok(&|s| s.options.identity_plate = Some(plate(10.0, 5.0))), "an opacity past 1 is clamped, not refused");
        // a custom package: at most MAX_PAGES pages, each within the cell limit
        let pages = |n: usize| LayoutStyle::CustomPackage { pages: vec![PageLayout::default(); n] };
        assert!(ok(&|s| s.layout = pages(lcc_layout::MAX_PAGES)) && !ok(&|s| s.layout = pages(lcc_layout::MAX_PAGES + 1)));
        let cells = |n: usize| LayoutStyle::CustomPackage {
            pages: vec![PageLayout { cells: vec![Cell::photo(Rect::new(0.0, 0.0, 10.0, 10.0)); n], guides: Vec::new() }],
        };
        assert!(ok(&|s| s.layout = cells(lcc_layout::MAX_CELLS)) && !ok(&|s| s.layout = cells(lcc_layout::MAX_CELLS + 1)));
        let json = serde_json::to_string(&PrintSettings { layout: pages(lcc_layout::MAX_PAGES + 1), ..PrintSettings::default() }).unwrap();
        assert!(PrintSettings::from_json(&json).is_err(), "hostile settings are refused when read");
    }

    /// Photos × pages is bounded before any page is copied: a hostile package and a long photo
    /// list can't ask for millions of page copies, and the page limit itself is the boundary.
    #[test]
    fn page_count_is_capped_before_pages_are_copied() {
        let one = vec![PageLayout { cells: vec![Cell::photo(Rect::new(0.0, 0.0, 10.0, 10.0))], guides: Vec::new() }];
        let many = vec![one[0].clone(); 2_000];
        // repeat one: photos × templates over the limit is refused outright (10 million pages)
        assert!(fill(&many, &ids(5_000), true).is_err());
        assert!(fill(&many, &ids(1), true).is_ok_and(|p| p.len() == 2_000));
        assert!(fill(&many, &ids(2), true).is_err());
        assert!(fill(&one, &ids(lcc_layout::MAX_PAGES), true).is_ok_and(|p| p.len() == lcc_layout::MAX_PAGES));
        assert!(fill(&one, &ids(lcc_layout::MAX_PAGES + 1), true).is_err());
        // one photo per cell: the same boundary
        assert!(fill(&one, &ids(lcc_layout::MAX_PAGES), false).is_ok_and(|p| p.len() == lcc_layout::MAX_PAGES));
        assert!(fill(&one, &ids(lcc_layout::MAX_PAGES + 1), false).is_err());
        // through build: a grid of one cell, 2000 photos and 2001
        let s = PrintSettings::default();
        assert_eq!(s.build(&ids(lcc_layout::MAX_PAGES)).unwrap().pages.len(), lcc_layout::MAX_PAGES);
        assert!(s.build(&ids(lcc_layout::MAX_PAGES + 1)).is_err());
        // several templates alternate past the limit in the second pass too
        let two = vec![one[0].clone(), one[0].clone()];
        assert!(fill(&two, &ids(lcc_layout::MAX_PAGES), false).is_ok_and(|p| p.len() == lcc_layout::MAX_PAGES));
        assert!(fill(&two, &ids(lcc_layout::MAX_PAGES + 1), false).is_err());
        assert!(fill(&two, &ids(lcc_layout::MAX_PAGES / 2), true).is_ok_and(|p| p.len() == lcc_layout::MAX_PAGES));
        assert!(fill(&two, &ids(lcc_layout::MAX_PAGES / 2 + 1), true).is_err());
        let mut rep = PrintSettings { layout: LayoutStyle::CustomPackage { pages: one }, ..PrintSettings::default() };
        rep.image.repeat_one = true;
        assert!(rep.build(&ids(lcc_layout::MAX_PAGES)).is_ok() && rep.build(&ids(lcc_layout::MAX_PAGES + 1)).is_err());
    }

    /// A Single Image grid holds at most MAX_CELLS cells a page: refused before the page is copied
    /// once per photo (a 100 × 100 grid, repeated for 2000 photos, would be 20 million cells).
    #[test]
    fn a_grid_past_the_cell_limit_is_refused_before_it_is_copied() {
        let grid = |rows: u32, cols: u32, repeat: bool| {
            let mut s = PrintSettings { layout: LayoutStyle::SingleImage { grid: Grid::new(rows, cols) }, ..PrintSettings::default() };
            s.image.repeat_one = repeat;
            s
        };
        // 100 × 20 = 2000 cells is the limit, 100 × 21 is one row over (one photo cell past it)
        assert_eq!(grid(100, 20, false).build(&ids(1)).unwrap().pages[0].cells.len(), lcc_layout::MAX_CELLS);
        let e = grid(100, 21, false).build(&ids(1)).unwrap_err().to_string();
        assert!(e.contains("2100") && e.contains("2000"), "{e}");
        assert!(grid(100, 21, false).build(&[]).is_err(), "even with no photos to place");
        // the hostile case: the largest grid, a photo per page, the most photos
        let start = std::time::Instant::now();
        for repeat in [true, false] {
            assert!(grid(100, 100, repeat).build(&ids(MAX_PHOTOS)).is_err(), "repeat {repeat}");
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "refused up front: {:?}", start.elapsed());
        // 40 × 50 is the limit too: a page of them still repeats a photo per page
        assert_eq!(grid(40, 50, true).build(&ids(3)).unwrap().pages.len(), 3);
    }

    /// A command that sets print settings says what it can't set; a saved file with the same keys still loads.
    /// A page number alone is a warning only where it is: at the right end of the footer.
    #[test]
    fn only_the_text_of_the_footer_can_be_run_into() {
        let mut s = PrintSettings::default();
        s.options.photo_info = Some("{Filename}".into());
        s.options.page_numbers = true;
        let paper = s.page.size;
        let under = s.footer_y() - s.options.font_size * 0.2;
        let at = |x: f32| PageLayout { cells: vec![Cell::photo(Rect::new(x, under - 40.0, 60.0, 40.0))], guides: Vec::new() };
        let right = s.page.content().right() - 60.0;
        assert!(!s.captions_crowded(&at(s.page.margins.left), paper), "nothing is at the left");
        assert!(s.captions_crowded(&at(right), paper), "the page number is");
        s.options.page_info = true;
        assert!(s.captions_crowded(&at(s.page.margins.left), paper), "the page info is");
    }

    #[test]
    fn a_patch_with_a_setting_that_does_not_exist_is_refused() {
        use serde_json::json;
        let base = PrintSettings::default();
        let dpi = base.patched(&json!({"job": {"dpi": 300}, "page": {"size": {"w": 500}}})).unwrap();
        assert_eq!((dpi.job.dpi, dpi.page.size.w, dpi.page.size.h), (300.0, 500.0, base.page.size.h), "merged key by key");
        for (patch, key) in [
            (json!({"job": {"ppi": 300}}), "job.ppi"),
            (json!({"copys": 2}), "copys"),
            (json!({"options": {"cropMark": false}}), "options.cropMark"),
            (json!({"options": {"photoInfoo": null}}), "options.photoInfoo"),
            (json!({"job": {"color": {"sixteenBit": true}}}), "job.color.sixteenBit"),
            (json!({"layout": {"singleImage": {"grid": {"rows": 2, "cols": 1}}}}), "layout.singleImage"),
        ] {
            let e = base.patched(&patch).unwrap_err().to_string();
            assert!(e.contains(key), "{patch}: {e}");
        }
        // a whole settings object, and a value that stands for "left out", are fine
        let whole = serde_json::to_value(&dpi).unwrap();
        assert_eq!(base.patched(&whole).unwrap(), dpi);
        assert!(base.patched(&json!({"job": {"driver": {"mediaType": null}}})).is_ok());
        let grid = base.patched(&json!({"layout": {"style": "singleImage", "grid": {"rows": 2, "cols": 3}}})).unwrap();
        assert!(matches!(grid.layout, LayoutStyle::SingleImage { ref grid } if grid.cols == 3));
        assert!(PrintSettings::from_json(r#"{"job":{"ppi":300},"copys":2}"#).is_ok(), "saved files load as before");
    }

    #[test]
    fn a_patch_that_would_do_nothing_is_refused() {
        use serde_json::json;
        let base = PrintSettings::default();
        let e = base.patched(&json!({"page": {"background": [0, 0, 0, 255]}})).unwrap_err().to_string();
        assert!(e.contains("options.background"), "{e}");
        assert!(base.patched(&json!({"page": {"background": [0, 0, 0, 255]}, "options": {"background": [0, 0, 0, 255]}})).is_ok());
        // settings that already hold two colours (an import) can be given back as they are
        let mut imported = base.clone();
        imported.options.background = [10, 10, 10, 255];
        assert_eq!(imported.patched(&serde_json::to_value(&imported).unwrap()).unwrap(), imported);
        for (quality, ok) in [(0, false), (1, true), (100, true), (101, false), (255, false)] {
            assert_eq!(base.patched(&json!({"job": {"jpegQuality": quality}})).is_ok(), ok, "{quality}");
        }
    }

    /// The printer's margins are for paper fed portrait, so a landscape page turns them.
    #[test]
    fn printer_margins_turn_with_the_page_and_never_shrink_a_margin() {
        let fitted = |size: Size, printer: [f32; 4]| {
            let mut s = PrintSettings::default();
            s.page.size = size;
            s.page.margins = Insets::all(0.0);
            s.fit_printer_margins(printer);
            let m = s.page.margins;
            [m.top, m.right, m.bottom, m.left]
        };
        let printer = [10.0, 20.0, 30.0, 40.0];
        assert_eq!(fitted(Size::new(400.0, 600.0), printer), [10.0, 20.0, 30.0, 40.0]);
        assert_eq!(fitted(Size::new(600.0, 400.0), printer), [20.0, 30.0, 40.0, 10.0]);
        assert_eq!(fitted(Size::new(500.0, 500.0), printer), printer, "a square page is portrait");
        // at most a quarter of the short side; nothing that isn't a positive number
        assert_eq!(fitted(Size::new(100.0, 600.0), [24.9, 25.0, 25.1, 900.0]), [24.9, 25.0, 25.0, 25.0]);
        assert_eq!(fitted(Size::new(400.0, 600.0), [-5.0, f32::NAN, f32::INFINITY, 0.0]), [0.0; 4]);
        let mut s = PrintSettings::default();
        s.fit_printer_margins([10.0, 50.0, 36.0, 0.0]);
        let m = s.page.margins;
        assert_eq!([m.top, m.right, m.bottom, m.left], [36.0, 50.0, 36.0, 36.0]);
    }

    #[test]
    fn a_long_page_info_keeps_off_the_page_number() {
        let footer = |info: bool, numbers: bool| {
            let mut s = PrintSettings::default();
            s.options.page_info = info;
            s.options.page_numbers = numbers;
            let doc = s.build(&["a".to_string()]).unwrap();
            let content = s.page.content();
            let rects: Vec<Rect> = doc.pages[0].cells.iter().filter(|c| matches!(c.kind, CellKind::Text(_))).map(|c| c.rect).collect();
            (content, rects)
        };
        let (content, both) = footer(true, true);
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].x, content.x);
        assert!((both[0].x + both[0].w - both[1].x).abs() < 0.01 && both[1].w > 0.0 && both[0].w > 0.0, "{both:?}");
        assert!((both[1].x + both[1].w - content.right()).abs() < 0.01);
        for (content, alone) in [footer(true, false), footer(false, true)] {
            assert_eq!((alone.len(), alone[0].x, alone[0].w), (1, content.x, content.w));
        }
    }

    /// Two 400 × 300 pt pictures, one under the other with `gap` between them, each with its Photo Info line.
    fn stacked_package(gap: f32) -> PrintSettings {
        let mut s = PrintSettings {
            layout: LayoutStyle::PicturePackage(PackageSpec { cells: vec![Size::new(400.0, 300.0); 2], gap }),
            ..PrintSettings::default()
        };
        s.options.photo_info = Some("{Filename}".into());
        s
    }

    fn crowded(s: &PrintSettings) -> bool {
        s.caption_warning(&s.build(&["1".to_string()]).unwrap()).is_some()
    }

    #[test]
    fn a_caption_that_reaches_the_next_picture_is_warned_about() {
        // the line starts 0.2 of the font size under its picture and is 1.6 of it high
        let need = 8.0 * 1.8;
        assert!(crowded(&stacked_package(9.0)), "the default gap and font");
        assert!(crowded(&stacked_package(need - 0.1)));
        assert!(!crowded(&stacked_package(need)));
        assert!(!crowded(&stacked_package(need + 0.1)));
        let mut off = stacked_package(9.0);
        off.options.photo_info = None;
        assert!(!crowded(&off), "no Photo Info, nothing to warn about");
        off.options.photo_info = Some("  ".into());
        assert!(!crowded(&off));
    }

    #[test]
    fn a_caption_under_the_last_picture_is_warned_about_only_when_it_hits_the_footer_or_leaves_the_paper() {
        let custom = |bottom: f32| {
            let mut s = PrintSettings::default();
            // as wide as the content, so the footer's right end is under it
            let cell = Rect::new(36.0, 100.0, 540.0, bottom - 100.0);
            s.layout = LayoutStyle::CustomPackage { pages: vec![PageLayout { cells: vec![Cell::photo(cell)], guides: Vec::new() }] };
            s.options.photo_info = Some("{Filename}".into());
            s
        };
        let end = 792.0 - 8.0 * 1.8;
        assert!(!crowded(&custom(end)), "the line ends at the paper's edge");
        assert!(crowded(&custom(end + 0.1)));
        // with page numbers, the footer sits in the bottom margin, under a picture that fills the content
        let mut s = custom(756.0);
        assert!(!crowded(&s));
        s.options.page_numbers = true;
        assert!(crowded(&s), "the line and the page numbers share the margin");
    }

    #[test]
    fn a_grid_reserves_room_for_its_captions() {
        let mut s = PrintSettings { layout: LayoutStyle::SingleImage { grid: Grid::new(2, 3) }, ..PrintSettings::default() };
        s.options.photo_info = Some("{Filename}".into());
        let photos: Vec<String> = (0..6).map(|i| i.to_string()).collect();
        assert_eq!(s.caption_warning(&s.build(&photos).unwrap()), None);
    }

    /// The crop mark cells of the first page: thin black graphics.
    fn marks(doc: &Document) -> Vec<Rect> {
        doc.pages[0].cells.iter().filter(|c| matches!(c.kind, CellKind::Graphic(_))).map(|c| c.rect).collect()
    }

    fn with_marks(margin: f32, fill: bool) -> PrintSettings {
        let mut s = PrintSettings::default();
        s.page = s.page.with_margins(Insets::all(margin));
        s.options.crop_marks = true;
        s.image.zoom_to_fill = fill;
        s.image.rotate_to_fit = false;
        s
    }

    #[test]
    fn a_printer_page_stays_the_paper_size_with_marks_at_the_picture_corners() {
        let mut s = with_marks(36.0, false);
        s.page.bleed = 9.0;
        let doc = s.build(&["1".to_string()]).unwrap();
        let (settings, sent, warnings) = s.for_paper(&doc, &mut |_| Some((30, 20)));
        assert_eq!(sent.page.size, s.page.size);
        assert_eq!((sent.page.bleed, settings.page.bleed, settings.page_crop_marks()), (0.0, 0.0, false));
        assert_eq!(warnings, Vec::<String>::new());
        let m = marks(&sent);
        assert_eq!(m.len(), 8, "two at each corner");
        // a 3:2 picture fitted in 540 × 720 is 540 × 360, in the middle: 180 pt below the cell's top
        let top = 36.0 + 180.0;
        assert!(m.iter().any(|r| *r == Rect::new(36.0 - 11.0, top - 0.25, 9.0, 0.5)), "{m:?}");
        assert!(m.iter().any(|r| *r == Rect::new(36.0 - 0.25, top - 11.0, 0.5, 9.0)), "{m:?}");
        // filled, the picture is the cell
        let s = with_marks(36.0, true);
        let (_, sent, _) = s.for_paper(&s.build(&["1".to_string()]).unwrap(), &mut |_| Some((30, 20)));
        assert!(marks(&sent).contains(&Rect::new(25.0, 35.75, 9.0, 0.5)), "{:?}", marks(&sent));
    }

    #[test]
    fn marks_that_do_not_fit_on_the_paper_are_warned_about() {
        let said = |margin: f32| {
            let s = with_marks(margin, true);
            let (_, sent, warnings) = s.for_paper(&s.build(&["1".to_string()]).unwrap(), &mut |_| Some((30, 20)));
            (marks(&sent).len(), warnings.iter().any(|w| w.contains("cut off")))
        };
        assert_eq!(said(11.0), (8, false));
        assert_eq!(said(10.9), (8, true), "shortened at the edge");
        assert_eq!(said(11.1), (8, false));
        assert_eq!(said(0.0), (0, true), "a borderless page has no room for any");
    }

    #[test]
    fn a_page_without_crop_marks_is_sent_as_it_is() {
        let s = PrintSettings::default();
        let doc = s.build(&["1".to_string()]).unwrap();
        let (settings, sent, warnings) = s.for_paper(&doc, &mut |_| Some((30, 20)));
        assert_eq!((settings, sent, warnings), (s, doc, Vec::new()));
    }
}
