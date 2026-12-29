//! The book document.

use serde::{Deserialize, Serialize};

use crate::{BookError, MAX_CELLS, MAX_PAGES, Result};
use lcc_layout::{PT_PER_INCH, PT_PER_MM, Size};

pub const BOOK_VERSION: u32 = 1;

// The limits a saved book must keep (checked by `Book::validate`, clamped to by `layoutdoc`
// and the ops); one definition each, so a copy cannot drift.
/// A custom page side, inches.
pub const CUSTOM_SIDE_IN: (f32, f32) = (2.0, 40.0);
/// JPEG quality of exported pages.
pub const JPEG_QUALITY: (u8, u8) = (1, 100);
/// PPI of photos and JPEG pages.
pub const RESOLUTION_PPI: (u32, u32) = (72, 600);
/// Bleed around every page, points.
pub const BLEED_PT: (f32, f32) = (0.0, 36.0);
/// A cell rectangle's coordinates (normalized trim units; cells may reach into the bleed).
pub const RECT_RANGE: (f32, f32) = (-0.5, 1.5);
/// Padding and text offsets, points (offsets may be negative for photo captions).
pub const OFFSET_MAX_PT: f32 = 720.0;
/// Photo zoom.
pub const ZOOM_RANGE: (f32, f32) = (1.0, 10.0);
/// Photo pan, per axis (−1…1).
pub const PAN_MAX: f32 = 1.0;
/// Type size, points.
pub const FONT_SIZE_PT: (f32, f32) = (1.0, 500.0);
/// Manual kern amount, 1/1000 em.
pub const KERN_RANGE: (f32, f32) = (-1000.0, 1000.0);
/// Longest photo id or font family name, bytes.
pub const MAX_ID_LEN: usize = 256;
/// Longest photo caption, bytes.
pub const MAX_CAPTION_BYTES: usize = 4096;
/// Longest cell or page text, bytes.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Most favourite templates and most saved text presets.
pub const MAX_LIST: usize = 1000;

/// A photo zoom inside [`ZOOM_RANGE`]; a non-finite one is no magnification.
pub fn clamp_zoom(z: f32) -> f32 {
    if z.is_finite() { z.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1) } else { ZOOM_RANGE.0 }
}

/// A photo pan inside ±[`PAN_MAX`] per axis; a non-finite axis is centred.
pub fn clamp_pan(p: [f32; 2]) -> [f32; 2] {
    p.map(|v| if v.is_finite() { v.clamp(-PAN_MAX, PAN_MAX) } else { 0.0 })
}

/// Export format (print-service ordering is out of scope).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BookKind {
    #[default]
    Pdf,
    Jpeg,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "size")]
pub enum BookSize {
    /// 7 × 7 in.
    SmallSquare,
    /// 10 × 8 in.
    #[default]
    StandardLandscape,
    /// 8 × 10 in.
    StandardPortrait,
    /// 13 × 11 in.
    LargeLandscape,
    /// 8.5 × 11 in.
    Letter,
    /// 210 × 297 mm.
    A4,
    /// Any size, in inches ([`CUSTOM_SIDE_IN`] per side).
    Custom { w: f32, h: f32 },
}

impl BookSize {
    pub const PRESETS: [BookSize; 6] =
        [BookSize::SmallSquare, BookSize::StandardLandscape, BookSize::StandardPortrait, BookSize::LargeLandscape, BookSize::Letter, BookSize::A4];

    pub fn points(self) -> Size {
        match self {
            BookSize::SmallSquare => Size::inches(7.0, 7.0),
            BookSize::StandardLandscape => Size::inches(10.0, 8.0),
            BookSize::StandardPortrait => Size::inches(8.0, 10.0),
            BookSize::LargeLandscape => Size::inches(13.0, 11.0),
            BookSize::Letter => Size::inches(8.5, 11.0),
            BookSize::A4 => Size::mm(210.0, 297.0),
            BookSize::Custom { w, h } => Size::inches(w, h),
        }
    }

    pub fn label(self) -> String {
        match self {
            BookSize::SmallSquare => "Small Square (7 × 7 in)".into(),
            BookSize::StandardLandscape => "Standard Landscape (10 × 8 in)".into(),
            BookSize::StandardPortrait => "Standard Portrait (8 × 10 in)".into(),
            BookSize::LargeLandscape => "Large Landscape (13 × 11 in)".into(),
            BookSize::Letter => "Letter (8.5 × 11 in)".into(),
            BookSize::A4 => "A4 (210 × 297 mm)".into(),
            BookSize::Custom { w, h } => format!("Custom ({w} × {h} in)"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            BookSize::SmallSquare => "smallSquare",
            BookSize::StandardLandscape => "standardLandscape",
            BookSize::StandardPortrait => "standardPortrait",
            BookSize::LargeLandscape => "largeLandscape",
            BookSize::Letter => "letter",
            BookSize::A4 => "a4",
            BookSize::Custom { .. } => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<BookSize> {
        BookSize::PRESETS.into_iter().find(|b| b.key().eq_ignore_ascii_case(s))
    }

    fn validate(self) -> Result<()> {
        if let BookSize::Custom { w, h } = self
            && !(w.is_finite()
                && h.is_finite()
                && (CUSTOM_SIDE_IN.0..=CUSTOM_SIDE_IN.1).contains(&w)
                && (CUSTOM_SIDE_IN.0..=CUSTOM_SIDE_IN.1).contains(&h))
        {
            return Err(BookError::Invalid(format!("a custom size must be {}–{} inches per side", CUSTOM_SIDE_IN.0, CUSTOM_SIDE_IN.1)));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CoverType {
    #[default]
    Hardcover,
    Softcover,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Sharpening {
    Off,
    Low,
    #[default]
    Standard,
    High,
}

/// Export settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BookSettings {
    pub kind: BookKind,
    pub size: BookSize,
    pub cover: CoverType,
    /// Paper note for the printer.
    pub paper: String,
    /// 1–100.
    pub jpeg_quality: u8,
    /// Colour profile (only sRGB is written for now).
    pub color_profile: String,
    /// PPI of photos and JPEG pages (72–600).
    pub resolution: u32,
    pub sharpening: Sharpening,
    /// Bleed around every page, points (0–36).
    pub bleed: f32,
}

impl Default for BookSettings {
    fn default() -> Self {
        BookSettings {
            kind: BookKind::Pdf,
            size: BookSize::StandardLandscape,
            cover: CoverType::Hardcover,
            paper: String::new(),
            jpeg_quality: 90,
            color_profile: "sRGB".into(),
            resolution: 240,
            sharpening: Sharpening::Standard,
            bleed: 9.0,
        }
    }
}

/// Rect in normalized trim coordinates (0–1, top-left origin).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct NRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NRect {
    pub const FULL: NRect = NRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> NRect {
        NRect { x, y, w, h }
    }
    pub fn to_points(self, size: Size) -> lcc_layout::Rect {
        lcc_layout::Rect::new(self.x * size.w, self.y * size.h, self.w * size.w, self.h * size.h)
    }
    fn is_valid(&self) -> bool {
        [self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite() && (RECT_RANGE.0..=RECT_RANGE.1).contains(v)) && self.w > 0.0 && self.h > 0.0
    }
    /// The same rectangle forced into the valid range (a non-finite value is 0; a degenerate
    /// width or height becomes a hairline), for rectangles read from a foreign document.
    pub fn clamped(self) -> NRect {
        let c = |v: f32| if v.is_finite() { v.clamp(RECT_RANGE.0, RECT_RANGE.1) } else { 0.0 };
        let size = |v: f32| if v.is_finite() { v.clamp(1e-4, RECT_RANGE.1) } else { 1e-4 };
        NRect { x: c(self.x), y: c(self.y), w: size(self.w), h: size(self.h) }
    }
}

/// Padding in points; `linked` = `top` mirrored to all sides (UI link toggle).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Padding {
    pub linked: bool,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Padding {
    pub fn all(v: f32) -> Padding {
        Padding { linked: true, top: v, right: v, bottom: v, left: v }
    }
    pub fn insets(&self) -> lcc_layout::Insets {
        lcc_layout::Insets { top: self.top, right: self.right, bottom: self.bottom, left: self.left }
    }
    fn is_valid(&self) -> bool {
        [self.top, self.right, self.bottom, self.left].iter().all(|v| v.is_finite() && (0.0..=OFFSET_MAX_PT).contains(v))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FontStyle {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

impl FontStyle {
    pub const ALL: [FontStyle; 4] = [FontStyle::Regular, FontStyle::Bold, FontStyle::Italic, FontStyle::BoldItalic];
    pub fn bold(self) -> bool {
        matches!(self, FontStyle::Bold | FontStyle::BoldItalic)
    }
    pub fn italic(self) -> bool {
        matches!(self, FontStyle::Italic | FontStyle::BoldItalic)
    }
    /// The style that is bold and/or italic as given (the inverse of [`FontStyle::bold`] and [`FontStyle::italic`]).
    pub fn from_flags(bold: bool, italic: bool) -> FontStyle {
        match (bold, italic) {
            (true, true) => FontStyle::BoldItalic,
            (true, false) => FontStyle::Bold,
            (false, true) => FontStyle::Italic,
            (false, false) => FontStyle::Regular,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            FontStyle::Regular => "Regular",
            FontStyle::Bold => "Bold",
            FontStyle::Italic => "Italic",
            FontStyle::BoldItalic => "Bold Italic",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

impl HAlign {
    /// The layout document's alignment: it has no justified text, which is set flush left there.
    pub fn to_layout(self) -> lcc_layout::Align {
        match self {
            HAlign::Left | HAlign::Justify => lcc_layout::Align::Left,
            HAlign::Center => lcc_layout::Align::Center,
            HAlign::Right => lcc_layout::Align::Right,
        }
    }
    /// The alignment of a layout document's text.
    pub fn from_layout(a: lcc_layout::Align) -> HAlign {
        match a {
            lcc_layout::Align::Left => HAlign::Left,
            lcc_layout::Align::Center => HAlign::Center,
            lcc_layout::Align::Right => HAlign::Right,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VAlign {
    #[default]
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kerning {
    #[default]
    Metrics,
    Optical,
    Off,
}

/// Manual kerning of one character pair.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernPair {
    /// Char index (text as typed) of the pair's left character; on a `{Title}`-style token only
    /// the `}` kerns, after the token's last character.
    pub at: u32,
    /// Extra space after the character, 1/1000 em (−1000…1000; negative tightens).
    pub amount: f32,
}

pub const MAX_KERN_PAIRS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TypeStyle {
    /// Font family (empty = UI font, Inter).
    pub font: String,
    pub style: FontStyle,
    /// Points (1–500).
    pub size: f32,
    /// 0–1.
    pub opacity: f32,
    /// sRGB.
    pub color: [u8; 3],
    /// Letter spacing, 1/1000 em (−500…2000).
    pub tracking: f32,
    /// Baseline shift, points (+ raises).
    pub baseline: f32,
    /// Leading, points (`None` = auto = 1.2 × size).
    pub leading: Option<f32>,
    pub kerning: Kerning,
    /// Manual kern pairs on top of `kerning`; not part of text presets.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kerns: Vec<KernPair>,
    /// Text columns (1–6).
    pub columns: u8,
    /// Gutter between columns, points.
    pub gutter: f32,
    pub align: HAlign,
    pub valign: VAlign,
}

impl Default for TypeStyle {
    fn default() -> Self {
        TypeStyle {
            font: String::new(),
            style: FontStyle::Regular,
            size: 11.0,
            opacity: 1.0,
            color: [40, 40, 40],
            tracking: 0.0,
            baseline: 0.0,
            leading: None,
            kerning: Kerning::Metrics,
            kerns: Vec::new(),
            columns: 1,
            gutter: 12.0,
            align: HAlign::Left,
            valign: VAlign::Top,
        }
    }
}

impl TypeStyle {
    pub fn sized(size: f32) -> TypeStyle {
        TypeStyle { size, ..TypeStyle::default() }
    }
    /// Manual kern at char `at` (0 if none).
    pub fn kern_at(&self, at: u32) -> f32 {
        self.kerns.iter().find(|k| k.at == at).map_or(0.0, |k| k.amount)
    }

    /// Set the kern at char `at` (0 removes).
    pub fn set_kern(&mut self, at: u32, amount: f32) -> Result<()> {
        if !(amount.is_finite() && (KERN_RANGE.0..=KERN_RANGE.1).contains(&amount)) {
            return Err(BookError::Invalid(format!("kerning out of range ({} … {})", KERN_RANGE.0, KERN_RANGE.1)));
        }
        self.kerns.retain(|k| k.at != at);
        if amount != 0.0 {
            if self.kerns.len() >= MAX_KERN_PAIRS {
                return Err(BookError::Invalid("too many kerning pairs".into()));
            }
            self.kerns.push(KernPair { at, amount });
            self.kerns.sort_by_key(|k| k.at);
        }
        Ok(())
    }

    /// Keep the manual kerns on the characters they were set on after the text changed from
    /// `old` to `new`: the text before the first difference and after the last one keeps its
    /// pairs (the later ones shifted by the length change); pairs inside the changed span are
    /// dropped, as the characters they belonged to are gone. [`TypeStyle::kerns`] index
    /// characters, so a text edit that does not go through here leaves them on the wrong letters.
    pub fn remap_kerns(&mut self, old: &str, new: &str) {
        if self.kerns.is_empty() || old == new {
            return;
        }
        let (o, n): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
        let prefix = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
        let room = o.len().min(n.len()).saturating_sub(prefix);
        let suffix = o.iter().rev().zip(n.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        let tail_from = o.len().saturating_sub(suffix);
        self.kerns = self
            .kerns
            .iter()
            .filter_map(|k| {
                let at = usize::try_from(k.at).ok().filter(|at| *at < o.len())?;
                let moved = if at < prefix {
                    at
                } else if at >= tail_from {
                    (at - tail_from) + n.len().saturating_sub(suffix)
                } else {
                    return None;
                };
                Some(KernPair { at: u32::try_from(moved).ok()?, amount: k.amount })
            })
            .collect();
    }

    pub fn validate(&self) -> Result<()> {
        let fin = |v: f32| v.is_finite();
        let ok = fin(self.size)
            && (FONT_SIZE_PT.0..=FONT_SIZE_PT.1).contains(&self.size)
            && fin(self.opacity)
            && (0.0..=1.0).contains(&self.opacity)
            && fin(self.tracking)
            && (-500.0..=2000.0).contains(&self.tracking)
            && fin(self.baseline)
            && self.baseline.abs() <= 500.0
            && self.leading.is_none_or(|l| fin(l) && (0.5..=1000.0).contains(&l))
            && (1..=6).contains(&self.columns)
            && fin(self.gutter)
            && (0.0..=200.0).contains(&self.gutter)
            && self.font.len() <= MAX_ID_LEN
            && self.kerns.len() <= MAX_KERN_PAIRS
            && self.kerns.iter().all(|k| fin(k.amount) && (KERN_RANGE.0..=KERN_RANGE.1).contains(&k.amount));
        if ok { Ok(()) } else { Err(BookError::Invalid("type style out of range".into())) }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PhotoTextPos {
    Above,
    #[default]
    Below,
    /// Over the photo, at its bottom.
    Over,
}

/// Photo caption: token text (`{Title}`, `{Caption}`, `{Filename}`…) or literal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PhotoText {
    pub text: String,
    pub position: PhotoTextPos,
    /// Offset from the photo, points.
    pub offset: f32,
    pub style: TypeStyle,
}

impl Default for PhotoText {
    fn default() -> Self {
        PhotoText { text: "{Title}".into(), position: PhotoTextPos::Below, offset: 6.0, style: TypeStyle::sized(9.0) }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageTextPos {
    Top,
    #[default]
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PageText {
    pub text: String,
    pub position: PageTextPos,
    /// Offset from the page edge, points.
    pub offset: f32,
    pub style: TypeStyle,
}

impl Default for PageText {
    fn default() -> Self {
        PageText {
            text: String::new(),
            position: PageTextPos::Bottom,
            offset: 36.0,
            style: TypeStyle { align: HAlign::Center, ..TypeStyle::sized(12.0) },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CellContent {
    #[serde(rename_all = "camelCase")]
    Photo {
        /// Catalog id; `None` = empty slot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        photo: Option<String>,
        /// `true` fill the cell, `false` fit the whole photo.
        #[serde(default = "yes")]
        fill: bool,
        /// Extra magnification (1–10).
        #[serde(default = "one")]
        zoom: f32,
        /// −1…1 per axis, 0 = centred.
        #[serde(default)]
        pan: [f32; 2],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<PhotoText>,
    },
    #[serde(rename_all = "camelCase")]
    Text {
        #[serde(default)]
        text: String,
        #[serde(default)]
        style: TypeStyle,
    },
}

fn yes() -> bool {
    true
}
fn one() -> f32 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCell {
    pub rect: NRect,
    #[serde(default)]
    pub padding: Padding,
    #[serde(flatten)]
    pub content: CellContent,
}

impl BookCell {
    pub fn photo(rect: NRect) -> BookCell {
        BookCell {
            rect,
            padding: Padding::default(),
            content: CellContent::Photo { photo: None, fill: true, zoom: 1.0, pan: [0.0, 0.0], text: None },
        }
    }
    pub fn text(rect: NRect, style: TypeStyle) -> BookCell {
        BookCell { rect, padding: Padding::default(), content: CellContent::Text { text: String::new(), style } }
    }
    pub fn is_photo(&self) -> bool {
        matches!(self.content, CellContent::Photo { .. })
    }
    /// Where the cell's content goes on a `trim`-sized page: its rectangle less its padding, in points. The one rule
    /// for the page renderer, its text and the layout copy.
    pub fn content_rect(&self, trim: lcc_layout::Size) -> lcc_layout::Rect {
        self.rect.to_points(trim).inset(&self.padding.insets())
    }
    pub fn photo_id(&self) -> Option<&str> {
        match &self.content {
            CellContent::Photo { photo, .. } => photo.as_deref(),
            CellContent::Text { .. } => None,
        }
    }
    fn validate(&self, i: usize) -> Result<()> {
        if !self.rect.is_valid() || !self.padding.is_valid() {
            return Err(BookError::Invalid(format!("cell {i}: rectangle or padding out of range")));
        }
        match &self.content {
            CellContent::Photo { zoom, pan, text, photo, .. } => {
                if !(zoom.is_finite() && (ZOOM_RANGE.0..=ZOOM_RANGE.1).contains(zoom) && pan.iter().all(|v| v.is_finite() && v.abs() <= PAN_MAX)) {
                    return Err(BookError::Invalid(format!("cell {i}: zoom or pan out of range")));
                }
                if photo.as_ref().is_some_and(|p| p.len() > MAX_ID_LEN) {
                    return Err(BookError::Invalid(format!("cell {i}: photo id too long")));
                }
                if let Some(t) = text {
                    t.style.validate()?;
                    if !(t.offset.is_finite() && t.offset.abs() <= OFFSET_MAX_PT) || t.text.len() > MAX_CAPTION_BYTES {
                        return Err(BookError::Invalid(format!("cell {i}: photo text out of range")));
                    }
                }
            }
            CellContent::Text { text, style } => {
                style.validate()?;
                if text.len() > MAX_TEXT_BYTES {
                    return Err(BookError::Invalid(format!("cell {i}: text too long")));
                }
            }
        }
        Ok(())
    }
}

/// Decorative vector graphic drawn behind page content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Graphic {
    #[default]
    None,
    /// A thin frame inset from the trim.
    Frame,
    /// L-shaped corner marks.
    Corners,
    /// A band across the bottom third.
    Band,
    /// Fine horizontal lines.
    Lines,
}

impl Graphic {
    pub const ALL: [Graphic; 5] = [Graphic::None, Graphic::Frame, Graphic::Corners, Graphic::Band, Graphic::Lines];
    pub fn label(self) -> &'static str {
        match self {
            Graphic::None => "None",
            Graphic::Frame => "Frame",
            Graphic::Corners => "Corners",
            Graphic::Band => "Band",
            Graphic::Lines => "Lines",
        }
    }
}

/// Page background: colour, then photo, then graphic.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Background {
    pub color: [u8; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
    /// 0–1.
    pub photo_opacity: f32,
    pub graphic: Graphic,
    pub graphic_color: [u8; 3],
    /// 0–1.
    pub graphic_opacity: f32,
}

impl Default for Background {
    fn default() -> Self {
        Background {
            color: [255, 255, 255],
            photo: None,
            photo_opacity: 0.3,
            graphic: Graphic::None,
            graphic_color: [120, 120, 120],
            graphic_opacity: 0.5,
        }
    }
}

impl Background {
    fn validate(&self) -> Result<()> {
        let unit = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
        if unit(self.photo_opacity) && unit(self.graphic_opacity) && self.photo.as_ref().is_none_or(|p| p.len() <= MAX_ID_LEN) {
            Ok(())
        } else {
            Err(BookError::Invalid("background opacity out of range".into()))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NumberPos {
    TopCorner,
    TopCenter,
    #[default]
    BottomCorner,
    BottomCenter,
    /// On the outer edge, vertically centred.
    Side,
}

impl NumberPos {
    pub const ALL: [NumberPos; 5] = [NumberPos::TopCorner, NumberPos::TopCenter, NumberPos::BottomCorner, NumberPos::BottomCenter, NumberPos::Side];
    pub fn label(self) -> &'static str {
        match self {
            NumberPos::TopCorner => "Top Corner",
            NumberPos::TopCenter => "Top Center",
            NumberPos::BottomCorner => "Bottom Corner",
            NumberPos::BottomCenter => "Bottom Center",
            NumberPos::Side => "Side",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PageNumbers {
    pub show: bool,
    pub position: NumberPos,
    /// Offset from the trim edge, points.
    pub offset: f32,
    pub style: TypeStyle,
}

impl Default for PageNumbers {
    fn default() -> Self {
        PageNumbers { show: false, position: NumberPos::BottomCorner, offset: 24.0, style: TypeStyle::sized(9.0) }
    }
}

/// Editor guides; never exported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Guides {
    pub show: bool,
    pub bleed: bool,
    pub text_safe: bool,
    pub photo_cells: bool,
    /// Filler text in empty text cells.
    pub filler_text: bool,
}

impl Default for Guides {
    fn default() -> Self {
        Guides { show: true, bleed: true, text_safe: true, photo_cells: true, filler_text: true }
    }
}

/// Text-safe inset from the trim, points (¼ inch).
pub const TEXT_SAFE: f32 = 18.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct BookPage {
    pub template: String,
    pub cells: Vec<BookCell>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<PageText>,
    /// Overrides the book background.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<Background>,
    pub hide_number: bool,
}

impl BookPage {
    pub fn photo_slots(&self) -> usize {
        self.cells.iter().filter(|c| c.is_photo()).count()
    }
    pub fn photos(&self) -> impl Iterator<Item = &str> {
        self.cells.iter().filter_map(BookCell::photo_id)
    }
    fn validate(&self) -> Result<()> {
        if self.cells.len() > MAX_CELLS {
            return Err(BookError::Invalid(format!("more than {MAX_CELLS} cells on a page")));
        }
        for (i, c) in self.cells.iter().enumerate() {
            c.validate(i)?;
        }
        if let Some(t) = &self.text {
            t.style.validate()?;
            if !(t.offset.is_finite() && (0.0..=OFFSET_MAX_PT).contains(&t.offset)) || t.text.len() > MAX_TEXT_BYTES {
                return Err(BookError::Invalid("page text out of range".into()));
            }
        }
        if let Some(b) = &self.background {
            b.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextPreset {
    pub name: String,
    pub style: TypeStyle,
}

/// Front cover, back cover or a numbered page (0-based).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageRef {
    Front,
    Back,
    Page(usize),
}

impl PageRef {
    /// `"front"`, `"back"` or a 1-based page number.
    pub fn parse(v: &serde_json::Value) -> Option<PageRef> {
        match v {
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("front") || s.eq_ignore_ascii_case("cover") => Some(PageRef::Front),
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("back") => Some(PageRef::Back),
            serde_json::Value::String(s) => s.parse::<usize>().ok().filter(|n| *n >= 1).map(|n| PageRef::Page(n - 1)),
            v => v.as_u64().filter(|n| *n >= 1).and_then(|n| usize::try_from(n - 1).ok()).map(PageRef::Page),
        }
    }
    pub fn label(self) -> String {
        match self {
            PageRef::Front => "Front Cover".into(),
            PageRef::Back => "Back Cover".into(),
            PageRef::Page(i) => format!("Page {}", i + 1),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Book {
    pub version: u32,
    pub name: String,
    pub settings: BookSettings,
    pub front: BookPage,
    pub back: BookPage,
    pub pages: Vec<BookPage>,
    pub background: Background,
    pub numbers: PageNumbers,
    pub guides: Guides,
    pub favorites: Vec<String>,
    /// User text presets (built-ins: [`crate::text::builtin_presets`]).
    pub text_presets: Vec<TextPreset>,
    /// The rules the book's text codes follow; a book saved without it keeps the earlier ones.
    #[serde(default = "lcc_layout::tokens::TextCodes::earlier")]
    pub text_codes: lcc_layout::tokens::TextCodes,
}

impl Default for Book {
    fn default() -> Self {
        Book {
            version: BOOK_VERSION,
            name: "Untitled Book".into(),
            settings: BookSettings::default(),
            front: crate::templates::page("cover-photo-title").unwrap_or_default(),
            back: crate::templates::page("blank").unwrap_or_default(),
            pages: Vec::new(),
            background: Background::default(),
            numbers: PageNumbers::default(),
            guides: Guides::default(),
            favorites: Vec::new(),
            text_presets: Vec::new(),
            text_codes: Default::default(),
        }
    }
}

impl Book {
    pub fn trim(&self) -> Size {
        self.settings.size.points()
    }

    pub fn has_cover(&self) -> bool {
        self.settings.cover != CoverType::None
    }

    pub fn page(&self, r: PageRef) -> Option<&BookPage> {
        match r {
            PageRef::Front => self.has_cover().then_some(&self.front),
            PageRef::Back => self.has_cover().then_some(&self.back),
            PageRef::Page(i) => self.pages.get(i),
        }
    }

    pub fn page_mut(&mut self, r: PageRef) -> Option<&mut BookPage> {
        match r {
            PageRef::Front => self.has_cover().then_some(&mut self.front),
            PageRef::Back => self.has_cover().then_some(&mut self.back),
            PageRef::Page(i) => self.pages.get_mut(i),
        }
    }

    /// All pages in book order: front cover, pages, back cover.
    pub fn all_pages(&self) -> Vec<PageRef> {
        let mut v = Vec::with_capacity(self.pages.len() + 2);
        if self.has_cover() {
            v.push(PageRef::Front);
        }
        v.extend((0..self.pages.len()).map(PageRef::Page));
        if self.has_cover() {
            v.push(PageRef::Back);
        }
        v
    }

    /// Every placed photo in book order (backgrounds excluded).
    pub fn photos(&self) -> Vec<&str> {
        self.all_pages().into_iter().filter_map(|r| self.page(r)).flat_map(BookPage::photos).collect()
    }

    pub fn background_of(&self, r: PageRef) -> &Background {
        self.page(r).and_then(|p| p.background.as_ref()).unwrap_or(&self.background)
    }

    /// Spread pairs as shown in the spread view: page 1 alone right, then 2–3, 4–5…
    /// (`None` = empty side).
    pub fn spreads(&self) -> Vec<[Option<usize>; 2]> {
        let n = self.pages.len();
        let mut out = Vec::new();
        if n == 0 {
            return out;
        }
        out.push([None, Some(0)]);
        let mut i = 1;
        while i < n {
            out.push([Some(i), (i + 1 < n).then_some(i + 1)]);
            i += 2;
        }
        out
    }

    pub fn validate(&self) -> Result<()> {
        if self.version > BOOK_VERSION {
            return Err(BookError::Invalid(format!("book format {} is newer than this build reads ({BOOK_VERSION})", self.version)));
        }
        self.settings.size.validate()?;
        let s = &self.settings;
        if !((JPEG_QUALITY.0..=JPEG_QUALITY.1).contains(&s.jpeg_quality)
            && (RESOLUTION_PPI.0..=RESOLUTION_PPI.1).contains(&s.resolution)
            && s.bleed.is_finite()
            && (BLEED_PT.0..=BLEED_PT.1).contains(&s.bleed))
        {
            return Err(BookError::Invalid(format!(
                "JPEG quality {}–{}, resolution {}–{} ppi and bleed {}–{} pt",
                JPEG_QUALITY.0, JPEG_QUALITY.1, RESOLUTION_PPI.0, RESOLUTION_PPI.1, BLEED_PT.0, BLEED_PT.1
            )));
        }
        if s.paper.len() > 1024 || self.name.len() > 1024 || s.color_profile.len() > MAX_ID_LEN {
            return Err(BookError::Invalid("name, paper or profile too long".into()));
        }
        if self.pages.len() > MAX_PAGES {
            return Err(BookError::Invalid(format!("more than {MAX_PAGES} pages")));
        }
        self.front.validate()?;
        self.back.validate()?;
        self.pages.iter().try_for_each(BookPage::validate)?;
        self.background.validate()?;
        self.numbers.style.validate()?;
        if !(self.numbers.offset.is_finite() && (0.0..=OFFSET_MAX_PT).contains(&self.numbers.offset)) {
            return Err(BookError::Invalid("page number offset out of range".into()));
        }
        if self.favorites.len() > MAX_LIST || self.text_presets.len() > MAX_LIST {
            return Err(BookError::Invalid("too many favourites or presets".into()));
        }
        self.text_presets.iter().try_for_each(|p| p.style.validate())
    }

    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| BookError::Json(e.to_string()))
    }

    /// Parse and validate.
    pub fn from_json(s: &str) -> Result<Book> {
        let b: Book = serde_json::from_str(s).map_err(|e| BookError::Json(e.to_string()))?;
        b.validate()?;
        Ok(b)
    }
}

/// Points per inch/mm (re-exported for UI unit fields).
pub const PT_IN: f32 = PT_PER_INCH;
pub const PT_MM: f32 = PT_PER_MM;

#[cfg(test)]
mod tests {
    use super::*;

    /// The one mapping between the book's font styles and alignments and the layout document's.
    #[test]
    fn font_style_and_alignment_map_to_the_layout_both_ways() {
        for s in FontStyle::ALL {
            assert_eq!(FontStyle::from_flags(s.bold(), s.italic()), s);
        }
        for a in [lcc_layout::Align::Left, lcc_layout::Align::Center, lcc_layout::Align::Right] {
            assert_eq!(HAlign::to_layout(HAlign::from_layout(a)), a);
        }
        // justified text has no layout equivalent: it is set flush left
        assert_eq!(HAlign::Justify.to_layout(), lcc_layout::Align::Left);
    }

    fn valid(f: impl FnOnce(&mut Book)) -> bool {
        let mut b = Book::default();
        f(&mut b);
        b.validate().is_ok()
    }

    /// `set` builds a book with the value; the inner pair is accepted, the outer pair is not.
    /// Pins which side of each bound is inside (`..=`): the bound itself is valid.
    fn pin(what: &str, set: impl Fn(&mut Book, f32), below: f32, lo: f32, hi: f32, above: f32) {
        assert!(valid(|b| set(b, lo)), "{what}: the lower bound {lo} must be valid");
        assert!(valid(|b| set(b, hi)), "{what}: the upper bound {hi} must be valid");
        assert!(!valid(|b| set(b, below)), "{what}: {below} (below the range) must be refused");
        assert!(!valid(|b| set(b, above)), "{what}: {above} (above the range) must be refused");
        assert!(!valid(|b| set(b, f32::NAN)), "{what}: NaN must be refused");
        assert!(!valid(|b| set(b, f32::INFINITY)), "{what}: infinity must be refused");
    }

    /// [`pin`] for a count or length; `below` is `None` where zero is valid.
    fn pin_int(what: &str, set: impl Fn(&mut Book, usize), below: Option<usize>, lo: usize, hi: usize, above: usize) {
        assert!(valid(|b| set(b, lo)) && valid(|b| set(b, hi)), "{what}: the bounds {lo} and {hi} must be valid");
        assert!(!valid(|b| set(b, above)), "{what}: {above} must be refused");
        if let Some(below) = below {
            assert!(!valid(|b| set(b, below)), "{what}: {below} must be refused");
        }
    }

    fn text_style(b: &mut Book) -> &mut TypeStyle {
        &mut b.numbers.style
    }

    #[test]
    fn export_settings_limits_are_pinned_at_their_edges() {
        pin("custom width", |b, v| b.settings.size = BookSize::Custom { w: v, h: 5.0 }, 1.99, 2.0, 40.0, 40.01);
        pin("custom height", |b, v| b.settings.size = BookSize::Custom { w: 5.0, h: v }, 1.99, 2.0, 40.0, 40.01);
        pin("bleed", |b, v| b.settings.bleed = v, -0.01, 0.0, 36.0, 36.01);
        pin_int("jpeg quality", |b, v| b.settings.jpeg_quality = v as u8, Some(0), 1, 100, 101);
        pin_int("resolution", |b, v| b.settings.resolution = v as u32, Some(71), 72, 600, 601);
        pin_int("name length", |b, v| b.name = "n".repeat(v), None, 0, 1024, 1025);
        pin_int("paper length", |b, v| b.settings.paper = "p".repeat(v), None, 0, 1024, 1025);
        pin_int("profile length", |b, v| b.settings.color_profile = "c".repeat(v), None, 0, MAX_ID_LEN, MAX_ID_LEN + 1);
        pin_int("page count", |b, v| b.pages = vec![BookPage::default(); v], None, 0, MAX_PAGES, MAX_PAGES + 1);
        pin_int("favourites", |b, v| b.favorites = vec!["t".into(); v], None, 0, MAX_LIST, MAX_LIST + 1);
        pin_int(
            "text presets",
            |b, v| b.text_presets = vec![TextPreset { name: "p".into(), style: TypeStyle::default() }; v],
            None,
            0,
            MAX_LIST,
            MAX_LIST + 1,
        );
    }

    #[test]
    fn foreign_zoom_and_pan_clamp_into_the_valid_range() {
        assert_eq!((clamp_zoom(f32::NAN), clamp_zoom(0.0), clamp_zoom(99.0), clamp_zoom(2.5)), (1.0, 1.0, 10.0, 2.5));
        assert_eq!(clamp_zoom(f32::INFINITY), 1.0);
        assert_eq!(clamp_pan([f32::NAN, 5.0]), [0.0, 1.0]);
        assert_eq!(clamp_pan([-5.0, f32::NEG_INFINITY]), [-1.0, 0.0]);
        for r in [NRect::new(f32::NAN, 9.0, 0.0, -3.0), NRect::new(-9.0, f32::INFINITY, 99.0, f32::NAN), NRect::default()] {
            assert!(r.clamped().is_valid(), "{r:?} -> {:?}", r.clamped());
        }
        assert_eq!(NRect::new(0.1, 0.2, 0.3, 0.4).clamped(), NRect::new(0.1, 0.2, 0.3, 0.4));
    }

    fn set_zoom(b: &mut Book, v: f32) {
        if let CellContent::Photo { zoom, .. } = &mut b.front.cells[0].content {
            *zoom = v;
        }
    }

    #[test]
    fn cell_limits_are_pinned_at_their_edges() {
        let rect = |b: &mut Book, f: &dyn Fn(&mut NRect)| f(&mut b.front.cells[0].rect);
        pin("rect x", |b, v| rect(b, &|r| r.x = v), -0.51, -0.5, 1.5, 1.51);
        pin("rect y", |b, v| rect(b, &|r| r.y = v), -0.51, -0.5, 1.5, 1.51);
        pin("rect w", |b, v| rect(b, &|r| r.w = v), 0.0, 0.0001, 1.5, 1.51);
        pin("rect h", |b, v| rect(b, &|r| r.h = v), -0.1, 0.0001, 1.5, 1.51);
        // a zero or negative extent is no cell
        assert!(!valid(|b| b.front.cells[0].rect.w = 0.0) && !valid(|b| b.front.cells[0].rect.h = -1.0));
        pin("padding top", |b, v| b.front.cells[0].padding.top = v, -0.01, 0.0, OFFSET_MAX_PT, 720.01);
        pin("padding left", |b, v| b.front.cells[0].padding.left = v, -0.01, 0.0, OFFSET_MAX_PT, 720.01);
        pin("zoom", set_zoom, 0.99, 1.0, 10.0, 10.01);
        for axis in 0..2 {
            let set = |b: &mut Book, v: f32| {
                if let CellContent::Photo { pan, .. } = &mut b.front.cells[0].content {
                    pan[axis] = v;
                }
            };
            pin("pan", set, -1.01, -1.0, 1.0, 1.01);
        }
        pin_int(
            "photo id length",
            |b, v| {
                if let CellContent::Photo { photo, .. } = &mut b.front.cells[0].content {
                    *photo = Some("1".repeat(v));
                }
            },
            None,
            0,
            MAX_ID_LEN,
            MAX_ID_LEN + 1,
        );
        let caption = |b: &mut Book, f: &dyn Fn(&mut PhotoText)| {
            if let CellContent::Photo { text, .. } = &mut b.front.cells[0].content {
                f(text.get_or_insert_with(PhotoText::default));
            }
        };
        pin_int("caption bytes", |b, v| caption(b, &|t| t.text = "c".repeat(v)), None, 0, MAX_CAPTION_BYTES, MAX_CAPTION_BYTES + 1);
        pin("caption offset", |b, v| caption(b, &|t| t.offset = v), -720.01, -720.0, 720.0, 720.01);
        pin_int(
            "cell text bytes",
            |b, v| {
                if let CellContent::Text { text, .. } = &mut b.front.cells[1].content {
                    *text = "t".repeat(v);
                }
            },
            None,
            0,
            MAX_TEXT_BYTES,
            MAX_TEXT_BYTES + 1,
        );
        pin_int(
            "page text bytes",
            |b, v| b.front.text = Some(PageText { text: "t".repeat(v), ..PageText::default() }),
            None,
            0,
            MAX_TEXT_BYTES,
            MAX_TEXT_BYTES + 1,
        );
        pin("page text offset", |b, v| b.front.text = Some(PageText { offset: v, ..PageText::default() }), -0.01, 0.0, 720.0, 720.01);
        pin("page number offset", |b, v| b.numbers.offset = v, -0.01, 0.0, 720.0, 720.01);
        pin_int("cells on a page", |b, v| b.front.cells = vec![BookCell::photo(NRect::FULL); v], None, 0, MAX_CELLS, MAX_CELLS + 1);
    }

    #[test]
    fn type_style_limits_are_pinned_at_their_edges() {
        pin("size", |b, v| text_style(b).size = v, 0.99, 1.0, 500.0, 500.01);
        pin("opacity", |b, v| text_style(b).opacity = v, -0.01, 0.0, 1.0, 1.01);
        pin("tracking", |b, v| text_style(b).tracking = v, -500.01, -500.0, 2000.0, 2000.01);
        pin("baseline", |b, v| text_style(b).baseline = v, -500.01, -500.0, 500.0, 500.01);
        pin("leading", |b, v| text_style(b).leading = Some(v), 0.49, 0.5, 1000.0, 1000.01);
        assert!(valid(|b| text_style(b).leading = None));
        pin("gutter", |b, v| text_style(b).gutter = v, -0.01, 0.0, 200.0, 200.01);
        pin_int("columns", |b, v| text_style(b).columns = v as u8, Some(0), 1, 6, 7);
        pin_int("font length", |b, v| text_style(b).font = "f".repeat(v), None, 0, MAX_ID_LEN, MAX_ID_LEN + 1);
        pin("kern amount", |b, v| text_style(b).kerns = vec![KernPair { at: 0, amount: v }], -1000.01, -1000.0, 1000.0, 1000.01);
        pin_int(
            "kern pairs",
            |b, v| text_style(b).kerns = (0..v as u32).map(|at| KernPair { at, amount: 1.0 }).collect(),
            None,
            0,
            MAX_KERN_PAIRS,
            MAX_KERN_PAIRS + 1,
        );
        // set_kern holds the same two limits, one at a time
        let mut s = TypeStyle::default();
        assert!(s.set_kern(0, 1000.0).is_ok() && s.set_kern(1, -1000.0).is_ok());
        assert!(s.set_kern(2, 1000.01).is_err() && s.set_kern(2, f32::NAN).is_err());
        let mut full = TypeStyle { kerns: (0..MAX_KERN_PAIRS as u32).map(|at| KernPair { at, amount: 1.0 }).collect(), ..TypeStyle::default() };
        assert!(full.set_kern(MAX_KERN_PAIRS as u32, 5.0).is_err(), "one more pair than the cap");
        assert!(full.set_kern(0, 5.0).is_ok(), "changing an existing pair at the cap is fine");
        assert!(full.set_kern(1, 0.0).is_ok() && full.kerns.len() == MAX_KERN_PAIRS - 1, "zero removes");
    }

    #[test]
    fn background_limits_are_pinned_at_their_edges() {
        pin("photo opacity", |b, v| b.background.photo_opacity = v, -0.01, 0.0, 1.0, 1.01);
        pin("graphic opacity", |b, v| b.background.graphic_opacity = v, -0.01, 0.0, 1.0, 1.01);
        pin("page photo opacity", |b, v| b.front.background = Some(Background { photo_opacity: v, ..Background::default() }), -0.01, 0.0, 1.0, 1.01);
        pin_int("background photo id", |b, v| b.background.photo = Some("1".repeat(v)), None, 0, MAX_ID_LEN, MAX_ID_LEN + 1);
    }

    #[test]
    fn a_newer_book_is_refused_and_unknown_keys_of_this_version_are_dropped() {
        let mut b = Book::default();
        for v in [0, BOOK_VERSION] {
            b.version = v;
            assert!(b.validate().is_ok(), "version {v} is readable");
        }
        b.version = BOOK_VERSION + 1;
        let e = b.validate().unwrap_err().to_string();
        assert!(e.contains("newer than this build reads"), "{e}");
        // the same check through the JSON door
        let text = serde_json::to_string(&b).unwrap();
        assert!(Book::from_json(&text).is_err());
        // a key this build does not know is dropped (and is gone after the next save)
        let ok = Book::from_json(r#"{"version": 1, "futureThing": {"a": 1}, "settings": {"paperr": "x"}}"#).unwrap();
        assert!(!ok.to_json().unwrap().contains("futureThing"));
        assert_eq!(ok.settings.paper, "");
        // not JSON, not an object, not a book
        for bad in ["", "null", "5", "{", r#"{"pages": 5}"#, r#"{"settings": {"resolution": -1}}"#] {
            assert!(Book::from_json(bad).is_err(), "{bad:?}");
        }
        // the empty book reads as the default one, but it was saved before text codes were numbered
        assert_eq!(Book::from_json("{}").unwrap(), Book { text_codes: lcc_layout::tokens::TextCodes::EARLIER, ..Book::default() });
    }

    #[test]
    fn kerns_follow_their_characters_through_an_edit() {
        let kerned = |at: &[u32]| TypeStyle { kerns: at.iter().map(|&at| KernPair { at, amount: -5.0 }).collect(), ..TypeStyle::default() };
        let at = |s: &TypeStyle| s.kerns.iter().map(|k| k.at).collect::<Vec<_>>();
        let cases: [(&str, &str, &[u32], &[u32]); 12] = [
            ("Hello", "Hello", &[1, 3], &[1, 3]),                    // unchanged
            ("Hello", "Hello!", &[0, 4], &[0, 4]),                   // appended: nothing moves
            ("Hello", "Oh Hello", &[0, 4], &[3, 7]),                 // prepended: all shift
            ("Hello World", "Hello, World", &[4, 6, 8], &[4, 7, 9]), // inserted in the middle
            ("Hello, World", "Hello World", &[4, 7, 9], &[4, 6, 8]), // deleted from the middle
            ("Hello", "Hexlo", &[0, 1, 2, 3], &[0, 1, 3]),           // one letter replaced: its kern goes
            ("Hello", "Bye", &[0, 1, 4], &[]),                       // rewritten: all go
            ("Hello", "", &[0, 4], &[]),                             // emptied
            ("", "Hello", &[0], &[]),                                // typed into an empty text
            ("aaa", "aaaa", &[0, 1, 2], &[0, 1, 2]),                 // an ambiguous repeat reads as an append
            ("Aé😀B", "Aé😀xB", &[0, 1, 2, 3], &[0, 1, 2, 4]),       // indices count characters, not bytes
            ("Aé😀B", "AB", &[0, 1, 2, 3], &[0, 1]),                 // multi-byte characters deleted
        ];
        for (old, new, kerns, want) in cases {
            let mut s = kerned(kerns);
            s.remap_kerns(old, new);
            assert_eq!(at(&s), want, "{old:?} -> {new:?}");
            assert!(s.kerns.iter().all(|k| k.amount == -5.0), "amounts are kept");
            assert!(s.validate().is_ok());
        }
        // a style with no kerns is untouched, whatever the text does
        let mut plain = TypeStyle::default();
        plain.remap_kerns("a", "b");
        assert_eq!(plain, TypeStyle::default());
    }
}
