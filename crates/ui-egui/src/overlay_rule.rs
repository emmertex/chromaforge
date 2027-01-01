//! The mask overlay, decided in one place.
//!
//! The overlay is the coloured view of what a mask selects. Whether it draws is worked out here, every frame and
//! after every command, from the user's choice and a short list of temporary reasons; nothing else writes
//! [`UiState::mask_overlay`](crate::state::UiState) or draws the overlay's colour.
//!
//! The user's choice ([`OverlayChoice`]), changed only by O, the eye / Show Overlay switch and the automatic rule:
//! - `On`: shown for the selected mask until the user turns it off;
//! - `Off`: never shown by the choice (a temporary reason below may still show it);
//! - `Auto`: shown while the selected mask (or the one about to be made) has no settings to judge by its effect.
//!
//! Temporary reasons, each ending by itself: the pointer on a mask's row or pin (while it rests there), the short
//! peek of a mask just picked (a moment, and only for that mask on that photo), Show All Overlays (until O or its
//! own toggle), and the luminance map (while a luminance range is the selected mask's range). Nothing shows while a
//! slider works, in a full-screen view, or outside the Masking panel. With the choice `Off` none of them shows:
//! the user said no overlay, and a pointer resting on a pin after a stroke does not bring it back.

use lcc_develop::{DevelopSettings, MaskShape};
use lcc_pipeline::{MaskView, Overlay};

use crate::LccApp;
use crate::panels::detail::{adjusting, ai_computing, mask_gesture, mask_has_settings};
use crate::state::{RightPanel, ViewMode};

/// What the user asked of the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayChoice {
    Auto,
    On,
    Off,
}

impl LccApp {
    /// The user's choice, from the pinned (O on), hidden (O off) and automatic flags.
    pub(crate) fn overlay_choice(&self) -> OverlayChoice {
        if self.ui.mask_overlay_pinned {
            OverlayChoice::On
        } else if self.ui.mask_overlay_hidden || !self.ui.mask_overlay_auto {
            OverlayChoice::Off
        } else {
            OverlayChoice::Auto
        }
    }

    /// The user chose to see the overlay (O, the eye) and keeps it until they turn it off.
    pub(crate) fn choose_overlay_on(&mut self) {
        self.ui.mask_overlay_pinned = true;
        self.ui.mask_overlay_hidden = false;
        self.ui.mask_peek_until = None;
    }

    /// The user chose to hide the overlay (O, the eye): All Mask Overlays goes with it, and the automatic rule respects it.
    pub(crate) fn choose_overlay_off(&mut self) {
        self.ui.mask_overlay_pinned = false;
        self.ui.mask_overlay_hidden = true;
        self.ui.mask_peek_until = None;
        self.ui.mask_overlay_all = false;
    }

    /// Whether the selected mask, or the one a tool is armed to make, is judged by its effect (it has settings).
    fn overlay_judged(&self) -> bool {
        if crate::panels::masking::own_mask(self).is_some() {
            return true;
        }
        match self.session.active_mask {
            Some(_) => self.active_mask_has_settings(),
            None => self.session.mask_next != lcc_develop::LocalAdjustments::default(),
        }
    }

    /// Whether the overlay of the selected mask is on by the user's choice (the Show Overlay switch's state): `On`,
    /// or `Auto` while the mask has nothing to judge yet.
    pub(crate) fn overlay_on(&self) -> bool {
        match self.overlay_choice() {
            OverlayChoice::On => true,
            OverlayChoice::Off => false,
            OverlayChoice::Auto => !self.overlay_judged(),
        }
    }

    /// Ends every temporary reason that has outlived its cause, then settles `ui.mask_overlay` on [`overlay_on`].
    /// Runs once a frame and after every command.
    pub(crate) fn sync_overlay(&mut self) {
        let masking = self.ui.right == RightPanel::Masking && self.ui.view == ViewMode::Detail;
        if !masking {
            // (the row list and the photo are not drawn: nothing keeps a pointer on a row or a pin)
            self.ui.mask_hover = None;
            self.ui.mask_pin_hover = None;
            self.ui.mask_peek_until = None;
        }
        // the peek belongs to the mask it was armed for, on its photo
        let here = self.session.active().map(|p| p.0).zip(self.session.active_mask);
        if self.ui.mask_peek_until.is_some() && self.ui.mask_peek_for.is_some_and(|f| Some(f) != here) {
            self.ui.mask_peek_until = None;
        }
        if self.ui.mask_peek_until.is_some_and(|t| web_time::Instant::now() >= t) {
            self.ui.mask_peek_until = None;
        }
        // the luminance map is of the selected mask's luminance range: without one it is over
        if self.ui.luminance_map_restore.is_some() && !self.active_mask_has_luminance_range() {
            self.end_luminance_map();
        }
        self.ui.mask_overlay = self.overlay_on();
    }

    fn active_mask_has_luminance_range(&self) -> bool {
        let Some(id) = self.session.active_mask else { return false };
        self.session
            .active()
            .and_then(|p| self.session.develop_of(p))
            .is_some_and(|d| d.masks.iter().any(|m| m.id == id && m.components.iter().any(|c| matches!(c.shape, MaskShape::LuminanceRange { .. }))))
    }

    /// Show Luminance Map on: the photo in black and white with the range tinted. Remembers the choice and the look to
    /// go back to.
    pub(crate) fn start_luminance_map(&mut self) {
        if self.ui.luminance_map_restore.is_none() {
            self.ui.luminance_map_restore = Some((self.ui.mask_overlay_pinned, self.ui.mask_overlay_hidden, self.ui.mask_overlay_mode.clone()));
        }
        self.choose_overlay_on();
        self.ui.mask_overlay_mode = "colorOnBw".into();
        self.sync_overlay();
    }

    /// Show Luminance Map off (by the checkbox, or because the range is gone): the choice and look as they were.
    pub(crate) fn end_luminance_map(&mut self) {
        let (pinned, hidden, mode) = self.ui.luminance_map_restore.take().unwrap_or((false, false, "color".into()));
        self.ui.mask_overlay_pinned = pinned;
        self.ui.mask_overlay_hidden = hidden;
        self.ui.mask_overlay_mode = if mode == "colorOnBw" { "color".into() } else { mode };
        self.sync_overlay();
    }

    /// A mask was just picked (made, duplicated, selected, an AI click): one with settings peeks its overlay for a
    /// moment ([`crate::MASK_SELECT_PEEK_MS`], issue #1109) so the user sees which mask is on; with nothing to judge
    /// yet the automatic rule shows it anyway.
    pub(crate) fn mask_pick_overlay(&mut self) {
        let judged = self.active_mask_has_settings();
        let peek = self.overlay_choice() == OverlayChoice::Auto && judged;
        self.ui.mask_peek_until = peek.then(|| web_time::Instant::now() + std::time::Duration::from_millis(crate::MASK_SELECT_PEEK_MS));
        self.ui.mask_peek_for = peek.then(|| self.session.active().map(|p| p.0).zip(self.session.active_mask)).flatten();
        self.sync_overlay();
    }
}

/// The overlay the photo draws for the Masking panel this frame, or `None`. The only place that turns the user's choice
/// and the temporary reasons into the overlay's colour on the photo.
pub(crate) fn mask_overlay_draw(app: &LccApp, d: &DevelopSettings) -> Option<Overlay> {
    if app.ui.fullscreen || app.ui.right != RightPanel::Masking || adjusting(app) {
        return None;
    }
    let active = app.session.active_mask.and_then(|id| d.masks.iter().find(|m| m.id == id));
    let gesture = mask_gesture(app);
    // a gesture on a mask with settings is judged by its effect: nothing covers the photo, not even O or All
    if gesture && active.is_some_and(mask_has_settings) {
        return None;
    }
    let view = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
    let color = app.ui.mask_overlay_color;
    let opacity = app.ui.mask_overlay_opacity.clamp(0.0, 100.0).round() as u8;
    let one = |m: &lcc_develop::Mask| Overlay::Mask { id: m.id.min(u32::from(u16::MAX)) as u16, view, color, opacity };
    // Show All Overlays, ahead of the selected mask's own so the shortcut is not shadowed by it
    if app.ui.mask_overlay_all && d.masks.iter().any(lcc_pipeline::masks::live) {
        return Some(Overlay::AllMasks { view, color, opacity });
    }
    // the pointer on a mask's row or pin shows what that mask selects (never after the user switched the overlay off)
    if !gesture
        && app.overlay_choice() != OverlayChoice::Off
        && let Some(m) = app.ui.mask_hover.or(app.ui.mask_pin_hover).and_then(|id| d.masks.iter().find(|m| m.id == id))
        && !m.components.is_empty()
    {
        return Some(one(m));
    }
    // the selected mask: by the user's choice, or the short peek of a mask just picked
    let peeking = app.ui.mask_peek_until.is_some_and(|t| web_time::Instant::now() < t);
    if (app.ui.mask_overlay || peeking)
        && let Some(m) = active
        && !m.components.is_empty()
        && ai_computing(app, m).is_none()
    {
        return Some(one(m));
    }
    None
}
