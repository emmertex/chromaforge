//! The page model: sizes, pages, cells and documents.

use serde::{Deserialize, Serialize};

use crate::tokens::TextCodes;

use crate::{LayoutError, MAX_CELLS, MAX_PAGE_PT, MAX_PAGES, PT_PER_INCH, PT_PER_MM, Result};

/// A size in points.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub w: f32,
    pub h: f32,
}

impl Size {
    pub const fn new(w: f32, h: f32) -> Size {
        Size { w, h }
    }
    pub fn inches(w: f32, h: f32) -> Size {
        Size { w: w * PT_PER_INCH, h: h * PT_PER_INCH }
    }
    pub fn mm(w: f32, h: f32) -> Size {
        Size { w: w * PT_PER_MM, h: h * PT_PER_MM }
    }
    /// The same size turned 90°.
    pub fn landscape(self) -> Size {
        Size { w: self.w.max(self.h), h: self.w.min(self.h) }
    }
}

/// A rectangle in points (top-left origin, y down).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    /// Shrunk by `i` on each side (never negative).
    pub fn inset(&self, i: &Insets) -> Rect {
        Rect { x: self.x + i.left, y: self.y + i.top, w: (self.w - i.left - i.right).max(0.0), h: (self.h - i.top - i.bottom).max(0.0) }
    }
    fn is_valid(&self) -> bool {
        [self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite() && v.abs() <= MAX_PAGE_PT * 2.0) && self.w >= 0.0 && self.h >= 0.0
    }
}

/// Margins in points.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Insets {
    pub const fn all(v: f32) -> Insets {
        Insets { top: v, right: v, bottom: v, left: v }
    }
}

/// An sRGB colour with alpha.
pub type Color = [u8; 4];

pub const WHITE: Color = [255, 255, 255, 255];
pub const BLACK: Color = [0, 0, 0, 255];

/// Paper/page setup.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page {
    /// Trim size.
    pub size: Size,
    #[serde(default)]
    pub margins: Insets,
    /// Bleed beyond the trim on every side (books, full-bleed prints).
    #[serde(default)]
    pub bleed: f32,
    #[serde(default = "white")]
    pub background: Color,
}

fn white() -> Color {
    WHITE
}

impl Page {
    pub fn new(size: Size) -> Page {
        Page { size, margins: Insets::default(), bleed: 0.0, background: WHITE }
    }
    pub fn with_margins(mut self, m: Insets) -> Page {
        self.margins = m;
        self
    }
    /// The trim box.
    pub fn trim(&self) -> Rect {
        Rect::new(0.0, 0.0, self.size.w, self.size.h)
    }
    /// The area inside the margins.
    pub fn content(&self) -> Rect {
        self.trim().inset(&self.margins)
    }
    /// The trim box grown by the bleed.
    pub fn bleed_box(&self) -> Rect {
        Rect::new(-self.bleed, -self.bleed, self.size.w + 2.0 * self.bleed, self.size.h + 2.0 * self.bleed)
    }
    pub fn validate(&self) -> Result<()> {
        let s = self.size;
        if !(s.w.is_finite() && s.h.is_finite() && s.w >= 1.0 && s.h >= 1.0 && s.w <= MAX_PAGE_PT && s.h <= MAX_PAGE_PT) {
            return Err(LayoutError::Invalid(format!("page size {}×{} pt is out of range", s.w, s.h)));
        }
        let m = self.margins;
        let ok = |v: f32| v.is_finite() && v >= 0.0;
        if ![m.top, m.right, m.bottom, m.left].into_iter().all(ok) || m.left + m.right >= s.w || m.top + m.bottom >= s.h {
            return Err(LayoutError::Invalid("margins must be non-negative and leave room on the page".into()));
        }
        if !ok(self.bleed) || self.bleed > 144.0 {
            return Err(LayoutError::Invalid("bleed must be between 0 and 2 inches".into()));
        }
        Ok(())
    }
}

/// How a photo meets its cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// The whole photo, letterboxed.
    #[default]
    Fit,
    /// The cell filled, the photo cropped ("zoom to fill").
    Fill,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    /// Width in points.
    pub width: f32,
    pub color: Color,
}

/// A photo cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhotoCell {
    /// The photo (catalog id as text); `None` = an empty slot of a template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
    #[serde(default)]
    pub fit: Fit,
    /// Extra magnification over `fit` (1 = none; clamped to 1..=20).
    #[serde(default = "one")]
    pub zoom: f32,
    /// Where the visible window sits when the photo overflows the cell: −1 (left/top) … 1
    /// (right/bottom), 0 = centred.
    #[serde(default)]
    pub pan: [f32; 2],
    /// Clockwise quarter turns of the photo in the cell (0..=3).
    #[serde(default)]
    pub rotate: u8,
    /// Turn the photo a quarter when that matches the cell's orientation better.
    #[serde(default)]
    pub rotate_to_fit: bool,
    /// Border drawn around the visible photo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<Stroke>,
}

fn one() -> f32 {
    1.0
}

/// The values a stored cell reads for the keys it leaves out: zoom is 1, not 0.
impl Default for PhotoCell {
    fn default() -> Self {
        PhotoCell { photo: None, fit: Fit::default(), zoom: one(), pan: [0.0; 2], rotate: 0, rotate_to_fit: false, stroke: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// How a text cell's text looks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// Font family name (resolved by the text renderer; `None` = the UI font).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Size in points.
    pub size: f32,
    #[serde(default = "black")]
    pub color: Color,
    #[serde(default)]
    pub align: Align,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
}

fn black() -> Color {
    BLACK
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle { family: None, size: 10.0, color: BLACK, align: Align::Left, bold: false, italic: false }
    }
}

/// A text cell: a token template expanded against the page's photo ([`crate::tokens`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct TextCell {
    pub text: String,
    #[serde(default)]
    pub style: TextStyle,
    /// The photo cell whose photo the tokens describe (index into the page's cells); `None` =
    /// the first photo cell on the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    #[default]
    Rect,
    Ellipse,
}

/// A graphic cell (backgrounds, rules, mats, identity-plate boxes).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct GraphicCell {
    #[serde(default)]
    pub shape: Shape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<Stroke>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CellKind {
    Photo(PhotoCell),
    Text(TextCell),
    Graphic(GraphicCell),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    /// Position on the page (trim coordinates; may reach into the bleed).
    pub rect: Rect,
    #[serde(flatten)]
    pub kind: CellKind,
}

impl Cell {
    pub fn photo(rect: Rect) -> Cell {
        Cell { rect, kind: CellKind::Photo(PhotoCell::default()) }
    }
    pub fn text(rect: Rect, text: impl Into<String>, style: TextStyle) -> Cell {
        Cell { rect, kind: CellKind::Text(TextCell { text: text.into(), style, source: None }) }
    }
    pub fn graphic(rect: Rect, g: GraphicCell) -> Cell {
        Cell { rect, kind: CellKind::Graphic(g) }
    }
    pub fn as_photo(&self) -> Option<&PhotoCell> {
        match &self.kind {
            CellKind::Photo(p) => Some(p),
            _ => None,
        }
    }
    pub fn as_photo_mut(&mut self) -> Option<&mut PhotoCell> {
        match &mut self.kind {
            CellKind::Photo(p) => Some(p),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "axis", content = "at", rename_all = "snake_case")]
pub enum Guide {
    Vertical(f32),
    Horizontal(f32),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct PageLayout {
    #[serde(default)]
    pub cells: Vec<Cell>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guides: Vec<Guide>,
}

impl PageLayout {
    pub fn photo_cells(&self) -> impl Iterator<Item = &PhotoCell> {
        self.cells.iter().filter_map(Cell::as_photo)
    }
    pub fn validate(&self) -> Result<()> {
        if self.cells.len() > MAX_CELLS {
            return Err(LayoutError::Invalid(format!("more than {MAX_CELLS} cells on a page")));
        }
        for (i, c) in self.cells.iter().enumerate() {
            if !c.rect.is_valid() {
                return Err(LayoutError::Invalid(format!("cell {i} has an invalid rectangle")));
            }
            match &c.kind {
                CellKind::Photo(p) => {
                    if !(p.zoom.is_finite() && p.pan.iter().all(|v| v.is_finite())) || p.rotate > 3 {
                        return Err(LayoutError::Invalid(format!("cell {i}: zoom, pan or rotate out of range")));
                    }
                    check_stroke(p.stroke, i)?;
                }
                CellKind::Text(t) => {
                    if !(t.style.size.is_finite() && t.style.size > 0.0 && t.style.size <= 1000.0) {
                        return Err(LayoutError::Invalid(format!("cell {i}: text size out of range")));
                    }
                    if t.text.len() > 64 * 1024 {
                        return Err(LayoutError::Invalid(format!("cell {i}: text too long")));
                    }
                }
                CellKind::Graphic(g) => check_stroke(g.stroke, i)?,
            }
        }
        if self.guides.len() > MAX_CELLS || self.guides.iter().any(|g| !matches!(g, Guide::Vertical(v) | Guide::Horizontal(v) if v.is_finite())) {
            return Err(LayoutError::Invalid("invalid guides".into()));
        }
        Ok(())
    }
}

fn check_stroke(s: Option<Stroke>, i: usize) -> Result<()> {
    match s {
        Some(s) if !(s.width.is_finite() && (0.0..=144.0).contains(&s.width)) => {
            Err(LayoutError::Invalid(format!("cell {i}: stroke width out of range")))
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreationKind {
    Print,
    Book,
    Slideshow,
    Web,
}

impl CreationKind {
    pub fn label(self) -> &'static str {
        match self {
            CreationKind::Print => "Print",
            CreationKind::Book => "Book",
            CreationKind::Slideshow => "Slideshow",
            CreationKind::Web => "Web Gallery",
        }
    }
}

pub const DOCUMENT_VERSION: u32 = 1;

/// A layout document: page setup + pages (print, book, slideshow, web gallery); saved creations
/// store this as JSON.
///
/// An unknown key is refused: read as if it weren't there, a misspelled `pages` would be a document
/// of no pages, and saving that over a creation would empty it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    #[serde(default = "doc_version")]
    pub version: u32,
    pub kind: CreationKind,
    pub page: Page,
    #[serde(default)]
    pub pages: Vec<PageLayout>,
    /// The module's own settings for a creation that isn't a page layout (a saved slideshow's or
    /// web gallery's settings); its photos are the collection's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
    /// The rules the photo values behind this layout's text codes are gathered by. Never stored here: what builds a
    /// layout from saved settings (a print's, a book's) sets theirs, and a layout read back as stored pages keeps the
    /// earlier rules.
    #[serde(skip, default = "TextCodes::earlier")]
    pub text_codes: TextCodes,
}

fn doc_version() -> u32 {
    DOCUMENT_VERSION
}

fn newer_format(version: u64) -> LayoutError {
    LayoutError::Invalid(format!("layout format {version} is newer than this build reads ({DOCUMENT_VERSION})"))
}

impl Document {
    pub fn new(kind: CreationKind, page: Page) -> Document {
        Document { version: DOCUMENT_VERSION, kind, page, pages: Vec::new(), settings: None, text_codes: TextCodes::EARLIER }
    }
    pub fn validate(&self) -> Result<()> {
        if self.version > DOCUMENT_VERSION {
            return Err(newer_format(u64::from(self.version)));
        }
        self.page.validate()?;
        if self.pages.len() > MAX_PAGES {
            return Err(LayoutError::Invalid(format!("more than {MAX_PAGES} pages")));
        }
        self.pages.iter().try_for_each(PageLayout::validate)
    }
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| LayoutError::Json(e.to_string()))
    }
    /// Parses and validates.
    pub fn from_json(s: &str) -> Result<Document> {
        let d: Document = serde_json::from_str(s).map_err(|e| {
            // a later format may well have keys this build doesn't know: say that it is newer, not which key
            let version = serde_json::from_str::<serde_json::Value>(s).ok().and_then(|v| v.get("version")?.as_u64());
            match version {
                Some(v) if v > u64::from(DOCUMENT_VERSION) => newer_format(v),
                _ => LayoutError::Json(e.to_string()),
            }
        })?;
        d.validate()?;
        Ok(d)
    }
    /// Every photo placed in the document, in page and cell order.
    pub fn photos(&self) -> Vec<&str> {
        self.pages.iter().flat_map(|p| p.photo_cells()).filter_map(|c| c.photo.as_deref()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(w: f32, h: f32) -> Page {
        Page::new(Size::new(w, h))
    }

    fn layout_of(cell: Cell) -> PageLayout {
        PageLayout { cells: vec![cell], guides: Vec::new() }
    }

    #[test]
    fn a_page_side_is_1_to_14400_points() {
        for (side, ok) in [(0.999, false), (1.0, true), (14_400.0, true), (14_400.01, false), (f32::NAN, false), (f32::INFINITY, false)] {
            assert_eq!(page(side, 100.0).validate().is_ok(), ok, "width {side}");
            assert_eq!(page(100.0, side).validate().is_ok(), ok, "height {side}");
        }
    }

    /// Margins must leave a content area wider and taller than nothing.
    #[test]
    fn margins_are_not_negative_and_leave_room() {
        let with = |m: Insets| page(100.0, 100.0).with_margins(m).validate().is_ok();
        let zero = Insets::default();
        assert!(with(zero));
        for (sum, ok) in [(99.99, true), (100.0, false), (100.01, false)] {
            assert_eq!(with(Insets { left: 50.0, right: sum - 50.0, ..zero }), ok, "left + right {sum}");
            assert_eq!(with(Insets { top: 50.0, bottom: sum - 50.0, ..zero }), ok, "top + bottom {sum}");
        }
        for bad in [-0.001, f32::NAN, f32::INFINITY] {
            for m in [Insets { top: bad, ..zero }, Insets { right: bad, ..zero }, Insets { bottom: bad, ..zero }, Insets { left: bad, ..zero }] {
                assert!(!with(m), "{m:?}");
            }
        }
    }

    #[test]
    fn bleed_is_0_to_2_inches() {
        for (bleed, ok) in [(0.0, true), (144.0, true), (144.01, false), (-0.001, false), (f32::NAN, false)] {
            assert_eq!(Page { bleed, ..page(100.0, 100.0) }.validate().is_ok(), ok, "{bleed}");
        }
    }

    #[test]
    fn a_cell_rectangle_may_be_empty_but_not_backwards_or_out_of_reach() {
        let ok = |r: Rect| layout_of(Cell::photo(r)).validate().is_ok();
        let far = MAX_PAGE_PT * 2.0;
        assert!(ok(Rect::new(0.0, 0.0, 0.0, 0.0)), "an empty cell draws nothing");
        assert!(!ok(Rect::new(0.0, 0.0, -0.001, 1.0)));
        assert!(!ok(Rect::new(0.0, 0.0, 1.0, -0.001)));
        assert!(ok(Rect::new(-far, far, far, far)));
        for r in [
            Rect::new(far + 0.01, 0.0, 1.0, 1.0),
            Rect::new(0.0, -far - 0.01, 1.0, 1.0),
            Rect::new(0.0, 0.0, far + 0.01, 1.0),
            Rect::new(0.0, 0.0, 1.0, far + 0.01),
            Rect::new(f32::NAN, 0.0, 1.0, 1.0),
            Rect::new(0.0, 0.0, 1.0, f32::INFINITY),
        ] {
            assert!(!ok(r), "{r:?}");
        }
    }

    #[test]
    fn counts_on_a_page_and_in_a_document_are_limited() {
        let r = Rect::new(0.0, 0.0, 1.0, 1.0);
        let cells = |n| PageLayout { cells: vec![Cell::photo(r); n], guides: Vec::new() };
        assert!(cells(MAX_CELLS).validate().is_ok());
        assert!(cells(MAX_CELLS + 1).validate().is_err());
        let guides = |n| PageLayout { cells: Vec::new(), guides: vec![Guide::Vertical(1.0); n] };
        assert!(guides(MAX_CELLS).validate().is_ok());
        assert!(guides(MAX_CELLS + 1).validate().is_err());
        for bad in [Guide::Vertical(f32::NAN), Guide::Horizontal(f32::INFINITY)] {
            assert!(PageLayout { cells: Vec::new(), guides: vec![bad] }.validate().is_err(), "{bad:?}");
        }
        let mut d = Document::new(CreationKind::Book, page(100.0, 100.0));
        d.pages = vec![PageLayout::default(); MAX_PAGES];
        assert!(d.validate().is_ok());
        d.pages.push(PageLayout::default());
        assert!(d.validate().is_err());
    }

    #[test]
    fn text_length_and_size_are_limited() {
        let text = |len: usize, size: f32| {
            let style = TextStyle { size, ..TextStyle::default() };
            layout_of(Cell::text(Rect::new(0.0, 0.0, 1.0, 1.0), "a".repeat(len), style)).validate().is_ok()
        };
        assert!(text(64 * 1024, 10.0));
        assert!(!text(64 * 1024 + 1, 10.0));
        for (size, ok) in [(0.0, false), (0.001, true), (1000.0, true), (1000.01, false), (f32::NAN, false)] {
            assert_eq!(text(1, size), ok, "{size}");
        }
    }

    #[test]
    fn strokes_turns_zoom_and_pan_are_checked() {
        let r = Rect::new(0.0, 0.0, 1.0, 1.0);
        for (width, ok) in [(0.0, true), (144.0, true), (144.01, false), (-0.001, false), (f32::NAN, false)] {
            let stroke = Some(Stroke { width, color: BLACK });
            let graphic = Cell::graphic(r, GraphicCell { stroke, ..GraphicCell::default() });
            assert_eq!(layout_of(graphic).validate().is_ok(), ok, "graphic stroke {width}");
            let photo = Cell { rect: r, kind: CellKind::Photo(PhotoCell { stroke, ..PhotoCell::default() }) };
            assert_eq!(layout_of(photo).validate().is_ok(), ok, "photo stroke {width}");
        }
        let photo = |p: PhotoCell| layout_of(Cell { rect: r, kind: CellKind::Photo(p) }).validate().is_ok();
        assert!(photo(PhotoCell { rotate: 3, ..PhotoCell::default() }));
        assert!(!photo(PhotoCell { rotate: 4, ..PhotoCell::default() }));
        for bad in [f32::NAN, f32::INFINITY] {
            assert!(!photo(PhotoCell { zoom: bad, ..PhotoCell::default() }));
            assert!(!photo(PhotoCell { pan: [bad, 0.0], ..PhotoCell::default() }));
            assert!(!photo(PhotoCell { pan: [0.0, bad], ..PhotoCell::default() }));
        }
    }

    #[test]
    fn a_misspelled_key_is_an_error_not_an_empty_document() {
        let good = r#"{"kind":"print","page":{"size":{"w":100,"h":100}},"pages":[{}]}"#;
        assert_eq!(Document::from_json(good).unwrap().pages.len(), 1);
        let e = Document::from_json(&good.replace("\"pages\"", "\"pagse\"")).unwrap_err();
        assert!(matches!(&e, LayoutError::Json(m) if m.contains("pagse")), "{e}");
        // every key this build writes is read back
        let mut d = Document::new(CreationKind::Slideshow, page(100.0, 100.0));
        d.settings = Some(serde_json::json!({"anything": {"nested": 1}}));
        assert_eq!(Document::from_json(&d.to_json().unwrap()).unwrap(), d);
    }

    /// A later format's document is refused as newer, whether or not it has keys this build doesn't know.
    #[test]
    fn a_newer_format_is_refused_as_newer() {
        let at = |version: u32, extra: &str| {
            Document::from_json(&format!(r#"{{"version":{version},"kind":"print","page":{{"size":{{"w":100,"h":100}}}}{extra}}}"#))
        };
        assert!(at(DOCUMENT_VERSION, "").is_ok());
        for extra in ["", r#","later":true"#] {
            let e = at(DOCUMENT_VERSION + 1, extra).unwrap_err();
            assert!(e.to_string().contains("newer"), "{e}");
        }
    }

    #[test]
    fn a_default_photo_cell_is_at_zoom_1_like_a_stored_one() {
        let stored: PhotoCell = serde_json::from_str("{}").unwrap();
        assert_eq!(stored, PhotoCell::default());
        assert_eq!(PhotoCell::default().zoom, 1.0);
    }
}
