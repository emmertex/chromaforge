//! Screen modes and the Secondary Display rules, as plain data: no AppKit, no egui. The AppKit
//! adapter (`mac`) turns a [`Plan`] into window calls, so these rules are unit-tested in
//! milliseconds.

/// Window ▸ Screen Mode (a three-way toggle).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScreenMode {
    #[default]
    Normal,
    FullWithMenubar,
    Full,
}

impl ScreenMode {
    /// Cycle order: Normal → Full Screen with Menubar → Full Screen → Normal.
    pub fn next(self) -> Self {
        match self {
            Self::Normal => Self::FullWithMenubar,
            Self::FullWithMenubar => Self::Full,
            Self::Full => Self::Normal,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            Self::Normal => Self::Full,
            Self::FullWithMenubar => Self::Normal,
            Self::Full => Self::FullWithMenubar,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::FullWithMenubar => "fullWithMenubar",
            Self::Full => "full",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [Self::Normal, Self::FullWithMenubar, Self::Full].into_iter().find(|m| m.id() == id)
    }
}

/// What the window looks like, which is the mode unless Full Screen Preview is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Title bar, frame the user left it at, menu bar and Dock as they are.
    Normal,
    /// No title bar, covers the display below the menu bar; Dock hidden.
    FullWithMenubar,
    /// No title bar, covers the display below the camera cutout; menu bar and Dock hidden.
    Full,
    /// Like Full, plus no window chrome at all: one image's pixels, letterboxed in black (never saved).
    Preview,
    /// A Preview toggled on from Full Screen: it keeps what Full Screen hid (menu bar and Dock,
    /// wherever the window is) instead of giving it back.
    PreviewOverFull,
    /// The Secondary Display filling its display: no title bar, but the menu bar and Dock are
    /// the app's, shared with the Primary, and stay as they are.
    Display,
}

impl Plan {
    pub fn hides_menubar(self) -> bool {
        matches!(self, Self::Full | Self::Preview | Self::PreviewOverFull)
    }
    pub fn hides_dock(self) -> bool {
        !matches!(self, Self::Normal | Self::Display)
    }
    pub fn borderless(self) -> bool {
        self != Self::Normal
    }
}

/// The primary window's mode and the Full Screen Preview toggle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    pub mode: ScreenMode,
    pub preview: bool,
}

impl Screen {
    pub fn plan(self) -> Plan {
        if self.preview {
            return if self.mode == ScreenMode::Full { Plan::PreviewOverFull } else { Plan::Preview };
        }
        match self.mode {
            ScreenMode::Normal => Plan::Normal,
            ScreenMode::FullWithMenubar => Plan::FullWithMenubar,
            ScreenMode::Full => Plan::Full,
        }
    }

    pub fn cycle(&mut self) {
        // Cycling while a preview is on leaves the preview first (as Lightroom does).
        self.preview = false;
        self.mode = self.mode.next();
    }

    pub fn cycle_back(&mut self) {
        self.preview = false;
        self.mode = self.mode.previous();
    }

    pub fn set_mode(&mut self, mode: ScreenMode) {
        self.preview = false;
        self.mode = mode;
    }

    pub fn toggle_preview(&mut self) {
        self.preview = !self.preview;
    }

    /// What is saved with the window configuration: the mode, never the preview.
    pub fn saved(self) -> ScreenMode {
        self.mode
    }
}

/// Which display a window is on (index in the display list), when known.
pub type Display = Option<usize>;

/// What the Secondary Display window should do this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecondaryPlan {
    pub visible: bool,
    /// May cover its display: never when the Primary is on the same display.
    pub may_fill_display: bool,
}

/// The Secondary Display's rules: hidden whenever the Primary is not visible, and never full
/// screen over the Primary on the same display.
pub fn secondary_plan(requested: bool, primary_visible: bool, primary: Display, secondary: Display) -> SecondaryPlan {
    let same_display = match (primary, secondary) {
        (Some(a), Some(b)) => a == b,
        // unknown: assume the worst
        _ => true,
    };
    SecondaryPlan { visible: requested && primary_visible, may_fill_display: !same_display }
}

/// Grid or Loupe in the Secondary Display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SecondaryView {
    #[default]
    Grid,
    Loupe,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_cycles_through_all_three_and_back() {
        let mut s = Screen::default();
        let seen: Vec<_> = (0..4)
            .map(|_| {
                s.cycle();
                s.mode
            })
            .collect();
        assert_eq!(seen, [ScreenMode::FullWithMenubar, ScreenMode::Full, ScreenMode::Normal, ScreenMode::FullWithMenubar]);
    }

    #[test]
    fn previous_undoes_next_from_every_mode() {
        for m in [ScreenMode::Normal, ScreenMode::FullWithMenubar, ScreenMode::Full] {
            assert_eq!(m.next().previous(), m);
        }
    }

    #[test]
    fn a_preview_over_full_screen_is_its_own_plan_so_it_keeps_what_full_screen_hid() {
        let s = Screen { mode: ScreenMode::Full, preview: true };
        assert_eq!(s.plan(), Plan::PreviewOverFull);
        assert_eq!(Screen { mode: ScreenMode::Normal, preview: true }.plan(), Plan::Preview);
    }

    #[test]
    fn preview_overrides_the_mode_and_is_never_saved() {
        let mut s = Screen::default();
        s.set_mode(ScreenMode::FullWithMenubar);
        s.toggle_preview();
        assert_eq!(s.plan(), Plan::Preview);
        assert_eq!(s.saved(), ScreenMode::FullWithMenubar, "the mode under a preview is what is saved");
        s.toggle_preview();
        assert_eq!(s.plan(), Plan::FullWithMenubar, "leaving the preview returns to the mode");
    }

    #[test]
    fn cycling_leaves_a_preview() {
        let mut s = Screen { mode: ScreenMode::Normal, preview: true };
        s.cycle();
        assert!(!s.preview);
        assert_eq!(s.plan(), Plan::FullWithMenubar);
    }

    #[test]
    fn only_full_screen_and_preview_hide_the_menu_bar_and_none_hides_it_without_the_dock() {
        for p in [Plan::Normal, Plan::FullWithMenubar, Plan::Full, Plan::Preview, Plan::PreviewOverFull, Plan::Display] {
            assert!(!p.hides_menubar() || p.hides_dock(), "AppKit rejects a hidden menu bar with a shown Dock");
        }
        assert!(!Plan::FullWithMenubar.hides_menubar());
        assert!(Plan::Preview.hides_menubar() && Plan::Full.hides_menubar());
        assert!(Plan::FullWithMenubar.hides_dock());
        assert!(!Plan::Normal.borderless());
        assert!(Plan::Display.borderless(), "the Secondary fills its display without a title bar");
        assert!(!Plan::Display.hides_dock() && !Plan::Display.hides_menubar(), "the Secondary never touches the app-wide menu bar");
    }

    #[test]
    fn mode_ids_round_trip() {
        for m in [ScreenMode::Normal, ScreenMode::FullWithMenubar, ScreenMode::Full] {
            assert_eq!(ScreenMode::from_id(m.id()), Some(m));
        }
        assert_eq!(ScreenMode::from_id("nope"), None);
    }

    #[test]
    fn the_secondary_hides_with_the_primary() {
        assert!(!secondary_plan(true, false, Some(0), Some(1)).visible);
        assert!(secondary_plan(true, true, Some(0), Some(1)).visible);
        assert!(!secondary_plan(false, true, Some(0), Some(1)).visible);
    }

    #[test]
    fn the_secondary_never_fills_the_primarys_display() {
        assert!(!secondary_plan(true, true, Some(0), Some(0)).may_fill_display);
        assert!(secondary_plan(true, true, Some(0), Some(1)).may_fill_display);
        assert!(!secondary_plan(true, true, None, Some(1)).may_fill_display, "unknown display: assume the same");
    }
}
