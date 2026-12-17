//! The new look: one style, the paint that draws it, and the parts screens are built from.
//!
//! - [`style`]: every size, gap and colour. Charcoal is the approved design; Midnight, Silver and Paper
//!   derive their faces from their own tokens with the same light-from-above rule.
//! - [`paint`]: lit surfaces, the slider track and the Bold wheel, on whole pixels, as cheap meshes.
//! - [`parts`] and [`rows`]: every part, painted in a given state ([`parts::Draw`]) or ready-made
//!   (allocate, read the state, paint, respond). `docs/new-look.md` lists them for screen builders.
//!
//! The look is on when the Compact layout is: [`active`]. Reading the style is one cheap call from any
//! `Ui`: [`style_of`].

pub mod forms;
pub mod paint;
pub mod parts;
pub mod rows;
pub mod style;

#[cfg(test)]
mod gallery;

pub use parts::{CHOSEN, Draw, Is, Mark, OFF, PLAIN};
pub use rows::{Item, Row, Tail, Thumb};
pub use style::{Cols, Face, Faces, State, Style};

use crate::theme::ThemeKind;

fn slot() -> egui::Id {
    egui::Id::new("look-style")
}

/// Makes `ctx` draw with the look's style for `kind`. The theme calls this whenever it restyles.
pub(crate) fn set_theme(ctx: &egui::Context, kind: ThemeKind) {
    let s = style::of(kind);
    ctx.data_mut(|d| d.insert_temp::<&'static Style>(slot(), s));
}

/// The style of the theme `ctx` is drawn with (Charcoal before the first theme is applied).
pub fn style_ctx(ctx: &egui::Context) -> &'static Style {
    ctx.data(|d| d.get_temp::<&'static Style>(slot())).unwrap_or_else(Style::charcoal)
}

/// The style of the theme `ui` is drawn with: one lookup.
pub fn style_of(ui: &egui::Ui) -> &'static Style {
    style_ctx(ui.ctx())
}

/// Whether the new look is drawn: it is the Compact - Dense layout.
pub fn active(ctx: &egui::Context) -> bool {
    crate::theme::compact(ctx)
}

/// The style when the new look is on, `None` for Classic and Modern.
pub fn dense(ui: &egui::Ui) -> Option<&'static Style> {
    active(ui.ctx()).then(|| style_of(ui))
}
