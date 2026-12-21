//! Photo books: the `Book` document and everything but the UI.
//!
//! - [`Book`]: settings (kind, size, cover, paper, JPEG quality, resolution, sharpening), pages,
//!   guides, numbers, backgrounds, favourite templates, text presets; JSON via
//!   [`Book::to_json`]/[`Book::from_json`].
//! - Pages hold [`BookCell`]s in **normalized** trim coordinates (0–1), so resizing refits every
//!   page; padding, text sizes and offsets are in points.
//! - [`templates`]: built-in page templates by photo count (1–4+, text, blank, cover), own designs.
//! - [`auto`]: Auto Layout presets and Clear Layout.
//! - [`ops`]: every edit as a JSON op (`book.addPage`, `book.cell`, …) shared by UI, control
//!   channel, MCP and CLI.
//! - [`layoutdoc`]: a book as a shared layout document (a saved creation) and back; the document
//!   carries the whole book, so a saved book reopens exactly, and [`layoutdoc::open_saved`] says
//!   when it could not use the book file.
//! - [`render`]: page → pixels via [`lcc_layout::render::PhotoSource`]; text via `lcc-text`.
//! - [`export`]: PDF (cover + pages, spreads as single pages, photos as sRGB JPEG, text as
//!   embedded subset fonts) or one JPEG per page.
//!
//! Every input is validated; nothing panics on hostile values.
//!
//! Sources: own design (after the observable behaviour of photo-book layout tools).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod auto;
pub mod export;
pub mod layoutdoc;
mod model;
pub mod ops;
pub mod render;
pub mod templates;
pub mod text;

pub use model::*;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BookError {
    #[error("invalid book: {0}")]
    Invalid(String),
    #[error("book JSON: {0}")]
    Json(String),
    #[error("{0}")]
    Bad(String),
    #[error("render: {0}")]
    Render(String),
    #[error("export: {0}")]
    Export(String),
}

pub type Result<T> = std::result::Result<T, BookError>;

impl From<lcc_layout::LayoutError> for BookError {
    fn from(e: lcc_layout::LayoutError) -> Self {
        BookError::Render(e.to_string())
    }
}

/// Most pages in a book (covers excluded).
pub const MAX_PAGES: usize = 500;
pub const MAX_CELLS: usize = 64;
