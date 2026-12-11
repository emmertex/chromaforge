//! The app's type engine, ported from PhotoCraft's `text` crate (MIT; see
//! Synced with PhotoCraft 8d2e615 (2026-10-18): layout fixes only, see the crate's git history.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod cjk;
pub mod craft_fonts;
pub mod fonts;
pub mod layout;
pub mod optical;
pub mod raster;
pub mod render;
pub mod style;

pub use craft_fonts::{CraftFont, FontBytes};
pub use fonts::{FaceInfo, FontDb, ResolvedFont};
pub use layout::{
    ClusterInfo, GlyphFace, GlyphOrient, LineInfo, PlacedGlyph, TextLayout, byte_index, char_index, hit_char, line_edge, line_index, line_step,
    text_point_inside, word_boundary,
};
pub use parley::FontData;
pub use raster::Xform;
pub use render::{PathEl, Rendered};
pub use style::{
    AntiAlias, Caps, CharStyle, Color, FontFeature, FontVariation, Kerning, Orientation, ParagraphRun, ParagraphStyle, TextAlign, TextBlock,
    TextDirection, TextRun, TextShape,
};

pub struct TextEngine {
    pub fonts: FontDb,
    layouter: layout::Layouter,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    pub fn new() -> Self {
        Self { fonts: FontDb::new(), layouter: layout::Layouter::new() }
    }

    pub fn with_system_fonts() -> Self {
        Self { fonts: FontDb::with_system_fonts(), layouter: layout::Layouter::new() }
    }

    pub fn layout(&mut self, block: &TextBlock, dpi: f32) -> TextLayout {
        self.layouter.layout(&mut self.fonts, block, dpi)
    }

    pub fn render(&mut self, block: &TextBlock, dpi: f32, transform: &Xform) -> (TextLayout, Rendered) {
        let l = self.layout(block, dpi);
        let r = render::rasterize(&l, transform, block.antialias);
        (l, r)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod vertical_tests;
