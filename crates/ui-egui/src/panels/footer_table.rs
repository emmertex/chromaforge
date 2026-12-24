//! Which footer switch applies in which module and view: the one table both footers (Classic's `bottombar` and the new
//! look's `bottombar_dense`) are drawn from. A switch shows only where this says it applies; the footers keep only what
//! depends on the moment (the window's width, whether the Develop panel carries its own Auto Sync switch).
//!
//! The cells for the modules that draw no shared footer yet (Map, Book, Slideshow, Print, Web, Export) are filled in too,
//! so the footers added for them draw from the same table. A cell is empty until it has been checked in that module.

use crate::LccApp;
use crate::icons::Icon;
use crate::module::ModuleId;
use crate::state::ViewMode;

/// A switch of the footer that is a view option (the controls that are not, such as the view modes, stars and flags, are
/// not the table's business).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Switch {
    InfoOverlay,
    ShowChanges,
    EyeFocusStrip,
    Clipping,
    FocusPoint,
    FaceBoxes,
    Filmstrip,
    BeforeAfter,
    AutoAdvance,
    Zoom,
    FilmSize,
    ThumbSize,
    AutoSync,
}

/// The views of a module a switch applies in. Only Library and Develop have views (`ViewMode`); every other module's
/// cell is `Any`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Views {
    Any,
    Only(&'static [ViewMode]),
}

/// The layouts a switch is drawn in. Auto Sync is drawn by the new look's footer only (Classic has it in the Develop
/// panel); the footer content menu lifts this, so each person chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layouts {
    Both,
    NewLookOnly,
}

/// One switch: where it applies and what it is. The group is read by the footer content menu (until it exists only the
/// table's tests read it). The command is the menu item's; a footer button may run an equivalent one (Classic runs
/// `panel.bottom` for the Filmstrip, which `view.filmstrip` forwards to).
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Entry {
    pub switch: Switch,
    /// Switches that belong together share a group (one tick in the footer's content menu); entries of a group share
    /// their modules and views.
    pub group: &'static str,
    pub label: &'static str,
    /// The command a click runs (also the menu item's).
    pub command: &'static str,
    pub modules: &'static [ModuleId],
    pub views: Views,
    pub layouts: Layouts,
}

use ModuleId::{Book, Develop, Export, Library, Map, Print, Slideshow, Web};
use ViewMode::{Compare, Detail, People, PhotoGrid, Reference, SquareGrid, Survey};

const PHOTO: &[ModuleId] = &[Library, Develop];
/// Every module, in the order the module bar lists them (what the table's test walks).
const ALL_MODULES: &[ModuleId] = &[Library, Develop, Map, Book, Slideshow, Print, Web, Export];

const fn entry(switch: Switch, group: &'static str, label: &'static str, command: &'static str, modules: &'static [ModuleId], views: Views) -> Entry {
    Entry { switch, group, label, command, modules, views, layouts: Layouts::Both }
}

pub(crate) const TABLE: &[Entry] = &[
    // the icon switches, in the order the footers draw them (one run, left to right; the zoom control is left of it): the
    // overlays first, the single-photo view draws them
    // (`panels/detail.rs`), and Compare draws the focus point too (`panels/compare.rs`); Survey draws none
    entry(Switch::InfoOverlay, "info", "Info Overlay", "view.infoOverlay", PHOTO, Views::Only(&[Detail])),
    // the on-screen overlay that reports a key's change is drawn over every module
    entry(Switch::ShowChanges, "showChanges", "Show changes", "view.changeOverlay", ALL_MODULES, Views::Any),
    entry(Switch::EyeFocusStrip, "eyeFocus", "Eye Focus Strip", "view.eyeFocus", PHOTO, Views::Only(&[Detail])),
    entry(Switch::Clipping, "clipping", "Show Clipping", "view.clipping", PHOTO, Views::Only(&[Detail])),
    entry(Switch::FocusPoint, "focusPoint", "Show Focus Point", "view.focusPoint", PHOTO, Views::Only(&[Detail, Compare])),
    entry(Switch::FaceBoxes, "faceBoxes", "Face boxes", "view.faceBoxes", PHOTO, Views::Only(&[Detail])),
    entry(Switch::Filmstrip, "filmstrip", "Filmstrip", "view.filmstrip", PHOTO, Views::Only(&[Detail, Compare])),
    entry(Switch::BeforeAfter, "beforeAfter", "Before/After", "view.beforeAfter", PHOTO, Views::Only(&[Detail, Compare])),
    entry(Switch::AutoAdvance, "autoAdvance", "Auto Advance", "view.autoAdvance", PHOTO, Views::Only(&[Compare, Survey])),
    entry(Switch::Zoom, "zoom", "Zoom", "view.zoom", PHOTO, Views::Only(&[Detail, Compare])),
    entry(Switch::FilmSize, "sizes", "Filmstrip size", "view.filmSize", PHOTO, Views::Only(&[Survey])),
    entry(Switch::ThumbSize, "sizes", "Thumbnail size", "view.thumbSize", PHOTO, Views::Only(&[PhotoGrid, SquareGrid, Reference, People])),
    Entry {
        switch: Switch::AutoSync,
        group: "autoSync",
        label: "Auto Sync",
        command: "develop.autoSync",
        modules: PHOTO,
        views: Views::Any,
        layouts: Layouts::NewLookOnly,
    },
];

impl Entry {
    fn at(&self, module: ModuleId, view: ViewMode) -> bool {
        self.modules.contains(&module)
            && match self.views {
                Views::Any => true,
                Views::Only(views) => views.contains(&view),
            }
    }
}

/// The switches that apply in `module`'s `view`, in table order, drawn in the layout (`new_look`: Compact; else
/// Classic and Modern).
pub(crate) fn switches_at(module: ModuleId, view: ViewMode, new_look: bool) -> impl Iterator<Item = &'static Entry> {
    TABLE.iter().filter(move |e| e.at(module, view) && (new_look || e.layouts == Layouts::Both))
}

/// Whether `switch` applies in what `app` shows now.
pub(crate) fn applies(app: &LccApp, switch: Switch) -> bool {
    let new_look = app.compact();
    switches_at(app.ui.module, app.ui.view, new_look).any(|e| e.switch == switch)
}

/// The icon switches the footers draw as one run, in this order (the table's): the overlays, then the photo-view switches.
/// The zoom control and the sliders are not in it; they have their own places.
const BAG: [Switch; 9] = [
    Switch::InfoOverlay,
    Switch::ShowChanges,
    Switch::EyeFocusStrip,
    Switch::Clipping,
    Switch::FocusPoint,
    Switch::FaceBoxes,
    Switch::Filmstrip,
    Switch::BeforeAfter,
    Switch::AutoAdvance,
];

/// One icon switch as the footer draws it now.
#[derive(Clone, Debug)]
pub(crate) struct Drawn {
    /// The widget id after `icon:`.
    pub id: &'static str,
    pub icon: Icon,
    pub label: &'static str,
    pub command: &'static str,
    pub on: bool,
    /// The state in words for the switches that have more than on and off (Info Overlay: Off, Info 1, Info 2).
    pub value: Option<&'static str>,
    /// A longer name for the tooltip, where the label is short.
    pub tip_name: Option<&'static str>,
}

/// The icon switches that apply in what `app` shows now, with their state, in the order they read left to right.
pub(crate) fn bag(app: &LccApp) -> Vec<Drawn> {
    use crate::state::InfoOverlay as I;
    BAG.into_iter()
        .filter(|s| applies(app, *s))
        .filter_map(|switch| {
            let e = TABLE.iter().find(|e| e.switch == switch)?;
            let (id, icon, on, value) = match switch {
                Switch::InfoOverlay => {
                    let (on, value) = match app.ui.info_overlay {
                        I::Off => (false, "Off"),
                        I::Basic => (true, "Info 1"),
                        I::Exposure => (true, "Info 2"),
                    };
                    ("infoOverlay", Icon::Info, on, Some(value))
                }
                Switch::ShowChanges => ("showChanges", Icon::Chat, crate::shortcuts::overlay_reports_changes(app), None),
                Switch::EyeFocusStrip => ("eyeFocus", Icon::Eye, app.eye_focus_on(), None),
                Switch::Clipping => ("clipping", Icon::Clipping, app.ui.show_clipping, None),
                Switch::FocusPoint => ("focusPoint", Icon::Target, app.ui.settings.focus_point, None),
                Switch::FaceBoxes => ("faceBoxes", Icon::FaceBox, app.ui.face_boxes, None),
                Switch::Filmstrip => ("filmstrip", Icon::Filmstrip, app.ui.filmstrip, None),
                Switch::BeforeAfter => ("beforeAfter", Icon::BeforeAfter, app.ui.before_after.is_layout(), None),
                Switch::AutoAdvance => ("autoAdvance", Icon::ChevronRight, app.ui.auto_advance, None),
                _ => return None,
            };
            // Classic's Filmstrip key has always been the bottom panel's command (F6); the new look's is the view's
            let command = if switch == Switch::Filmstrip && !app.compact() { "panel.bottom" } else { e.command };
            let tip_name = (switch == Switch::AutoAdvance).then_some("Auto Advance after rating or flagging");
            Some(Drawn { id, icon, label: e.label, command, on, value, tip_name })
        })
        .collect()
}

impl Drawn {
    /// The name in a menu: the label, with the state in words where there is one.
    pub(crate) fn menu_name(&self) -> String {
        match self.value {
            Some(v) => format!("{}: {}", crate::i18n::tr(self.label), crate::i18n::tr(v)),
            None => crate::i18n::tr(self.label).to_string(),
        }
    }

    /// The tooltip: the name (with the state in words where there is one) and the key the command has now.
    pub(crate) fn tooltip(&self, ui: &egui::Ui, app: &LccApp) -> String {
        let name = self.tip_name.map_or_else(|| self.menu_name(), |n| crate::i18n::tr(n).to_string());
        crate::widgets::command_tooltip(ui, &name, crate::shortcuts::shortcut_of(&app.ui.settings.keymap, self.command))
    }
}

/// How long a footer switch blinks, and how many times (the Eye Focus switch after the strip's ✕ hides the strip).
pub(crate) const FLASH_SECS: f64 = 1.6;
const FLASHES: f64 = 2.0;
/// A blink asked for while no footer can draw it (a window too narrow, no footer in the module) is dropped after this long, so
/// it does not fire much later.
const PENDING_SECS: f64 = 1.0;

/// The footer switch that is blinking, if one is: set by [`flash`], read by the footers when they draw.
#[derive(Debug, Default)]
pub(crate) struct Flash {
    /// Asked for at this time (the clock egui keeps); dropped if no footer starts it within [`PENDING_SECS`].
    pending: Option<(Switch, f64)>,
    active: Option<(Switch, f64)>,
    /// What [`Flash::level`] last returned for the eye switch.
    last_level: f32,
}

impl Flash {
    /// How lit `switch`'s blink is now (0 to 1; two blinks over [`FLASH_SECS`], dark at the end). A blink asked for since the
    /// last frame starts now; an ended one is dropped. Asks for another frame while any blink runs.
    pub(crate) fn level(&mut self, ctx: &egui::Context, switch: Switch) -> f32 {
        let level = self.level_at(ctx.input(|i| i.time), switch);
        if self.active.is_some() {
            ctx.request_repaint();
        }
        level
    }

    /// [`Flash::level`] at the time `now`.
    fn level_at(&mut self, now: f64, switch: Switch) -> f32 {
        if let Some((s, asked)) = self.pending.take()
            && now - asked < PENDING_SECS
        {
            self.active = Some((s, now));
        }
        if self.active.is_some_and(|(_, since)| now - since >= FLASH_SECS) {
            self.active = None;
        }
        let level = match self.active {
            Some((s, since)) if s == switch => pulse(now - since),
            _ => 0.0,
        };
        self.last_level = level;
        level
    }

    /// How lit the blink is now, whichever switch it is on (for the tests, which look at the clock the frames keep).
    #[cfg(test)]
    pub(crate) fn level_for_tests(&self) -> f32 {
        self.last_level
    }

    /// Whether a blink is on or about to start.
    #[cfg(test)]
    pub(crate) fn running(&self) -> bool {
        self.pending.is_some() || self.active.is_some()
    }
}

/// The brightness of a blink `elapsed` seconds in: two blinks, dark in between and at the end.
pub(crate) fn pulse(elapsed: f64) -> f32 {
    if !(0.0..FLASH_SECS).contains(&elapsed) {
        return 0.0;
    }
    (0.5 - 0.5 * (std::f64::consts::TAU * FLASHES * elapsed / FLASH_SECS).cos()) as f32
}

/// How lit the Eye Focus switch's blink is this frame (0 when it isn't blinking); the footers call it once per frame.
pub(crate) fn eye_blink(app: &mut LccApp, ctx: &egui::Context) -> f32 {
    app.footer_flash.level(ctx, Switch::EyeFocusStrip)
}

/// Whether the switch with widget id `id` (a [`Drawn::id`]) is the one that blinks.
pub(crate) fn blinks(id: &str) -> bool {
    id == "eyeFocus"
}

/// An accent ring round `rect`, as bright as `level` (0 to 1) says.
pub(crate) fn paint_blink(painter: &egui::Painter, rect: egui::Rect, level: f32, colour: egui::Color32) {
    if level > 0.0 {
        painter.rect_stroke(rect.expand(1.0), 4.0, egui::Stroke::new(2.0, colour.gamma_multiply(level.clamp(0.0, 1.0))), egui::StrokeKind::Outside);
    }
}

/// Make `switch` on the footer blink (at the next frame), and ask for one.
pub(crate) fn flash(app: &mut LccApp, switch: Switch) {
    let now = app.tasks.repaint.as_ref().map_or(0.0, |ctx| ctx.input(|i| i.time));
    app.footer_flash.pending = Some((switch, now));
    if let Some(ctx) = app.tasks.repaint.as_ref() {
        ctx.request_repaint();
    }
}

/// The contents of the menu that holds the icon switches the footer has no room for: a check item for each; the
/// command of the one chosen, which the caller runs.
pub(crate) fn more_menu(ui: &mut egui::Ui, rest: &[Drawn]) -> Option<&'static str> {
    use crate::popup_typeahead::PopupItems;
    let mut run = None;
    for d in rest {
        if ui.pick_label(d.on, d.menu_name()).clicked() {
            run = Some(d.command);
            ui.close();
        }
    }
    run
}

/// How many of the `bag`'s keys are drawn (see [`keys_that_fit`]). Where the footer always drew some of them (Face Boxes,
/// Filmstrip, Before/After, Auto Advance), the menu is drawn even with no room left (`Some(0)`), so they stay reachable; where
/// the bag holds only overlay switches (the grids' Show changes), no room means none drawn, as the middle of the footer
/// keeps what it has.
pub(crate) fn keys_shown(bag: &[Drawn], room: f32, reserve: f32, key: f32, gap: f32) -> Option<usize> {
    let always = bag.iter().any(|d| matches!(d.id, "faceBoxes" | "filmstrip" | "beforeAfter" | "autoAdvance"));
    keys_that_fit(room, reserve, key, gap, bag.len()).or(always.then_some(0))
}

/// How many of `count` keys of `key` width (with `gap` between) fit in `room` once the rest of the footer has its `reserve`
/// (what the view modes and the middle's marks need). When they don't all fit, one place is the "more" menu that holds the
/// rest, so the count is one less than what fits. `None` when not even one place is left.
pub(crate) fn keys_that_fit(room: f32, reserve: f32, key: f32, gap: f32, count: usize) -> Option<usize> {
    let fit = ((room - reserve + gap) / (key + gap)).floor().max(0.0) as usize;
    if count == 0 || fit == 0 {
        None
    } else if count <= fit {
        Some(count)
    } else {
        Some(fit - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWS: [ViewMode; 7] = [PhotoGrid, SquareGrid, Detail, Compare, Survey, Reference, People];

    #[test]
    fn a_blink_no_footer_could_draw_is_dropped_not_kept_for_later() {
        let mut f = Flash { pending: Some((Switch::EyeFocusStrip, 10.0)), ..Flash::default() };
        // the footer draws the switch again only 30 s later (the window was too narrow until then)
        assert_eq!(f.level_at(40.0, Switch::EyeFocusStrip), 0.0);
        assert!(f.active.is_none() && f.pending.is_none());
        // asked for and drawn at once: it starts
        f.pending = Some((Switch::EyeFocusStrip, 50.0));
        assert_eq!(f.level_at(50.1, Switch::EyeFocusStrip), pulse(0.0));
        assert!(f.level_at(50.1 + FLASH_SECS / 4.0, Switch::EyeFocusStrip) > 0.99);
        assert_eq!(f.level_at(52.0, Switch::EyeFocusStrip), 0.0);
    }

    #[test]
    fn a_blink_goes_twice_and_ends_dark() {
        assert_eq!(pulse(0.0), 0.0);
        assert!(pulse(FLASH_SECS / 4.0) > 0.99, "the first blink peaks");
        assert!(pulse(FLASH_SECS / 2.0) < 0.01, "dark between the blinks");
        assert!(pulse(FLASH_SECS * 0.75) > 0.99, "the second blink peaks");
        assert_eq!(pulse(FLASH_SECS), 0.0);
        assert_eq!(pulse(-1.0), 0.0);
        assert_eq!(pulse(f64::NAN), 0.0);
    }

    #[test]
    fn keys_that_fit_leave_the_rest_of_the_footer_its_room_and_hold_one_place_for_the_menu() {
        assert_eq!(keys_that_fit(400.0 + 5.0 * 30.0, 400.0, 30.0, 0.0, 5), Some(5), "all five fit");
        assert_eq!(keys_that_fit(400.0 + 4.0 * 30.0, 400.0, 30.0, 0.0, 5), Some(3), "four places: three keys and the menu");
        assert_eq!(keys_that_fit(400.0 + 30.0, 400.0, 30.0, 0.0, 5), Some(0), "one place: the menu alone");
        assert_eq!(keys_that_fit(400.0, 400.0, 30.0, 0.0, 5), None, "no place at all");
        assert_eq!(keys_that_fit(40.0, 400.0, 30.0, 0.0, 5), None, "no room at all");
        assert_eq!(keys_that_fit(1400.0, 400.0, 30.0, 6.0, 0), None, "nothing to show");
    }

    #[test]
    fn every_switch_has_one_entry_and_every_entry_a_group_and_a_command() {
        for (i, e) in TABLE.iter().enumerate() {
            assert!(!e.group.is_empty() && !e.label.is_empty() && !e.command.is_empty(), "{:?} is missing its group, label or command", e.switch);
            assert!(TABLE.iter().skip(i + 1).all(|o| o.switch != e.switch), "{:?} has two entries", e.switch);
        }
    }

    /// The cells of the overlay switches, written out (the footer tests compare the footer to the table, so a wrong cell
    /// would pass them): where each overlay is drawn in the photo views (`panels/detail.rs`, `panels/compare.rs`).
    #[test]
    fn the_overlay_cells_are_where_the_views_draw_them() {
        let at = |m: ModuleId, v: ViewMode| -> Vec<Switch> {
            switches_at(m, v, false)
                .map(|e| e.switch)
                .filter(|s| matches!(s, Switch::InfoOverlay | Switch::ShowChanges | Switch::EyeFocusStrip | Switch::Clipping | Switch::FocusPoint))
                .collect()
        };
        use Switch::*;
        for module in [Library, Develop] {
            assert_eq!(at(module, Detail), [InfoOverlay, ShowChanges, EyeFocusStrip, Clipping, FocusPoint]);
            assert_eq!(at(module, Compare), [ShowChanges, FocusPoint]);
            for view in [Survey, PhotoGrid, SquareGrid, Reference, People] {
                assert_eq!(at(module, view), [ShowChanges], "{module:?} {view:?}");
            }
        }
        for module in [Map, Book, Slideshow, Print, Web, Export] {
            assert_eq!(at(module, Detail), [ShowChanges], "{module:?}");
        }
    }

    #[test]
    fn entries_of_a_group_apply_in_the_same_modules_and_layouts() {
        for e in TABLE {
            for o in TABLE.iter().filter(|o| o.group == e.group) {
                assert_eq!(e.modules, o.modules, "group {}: {:?} and {:?} apply in different modules", e.group, e.switch, o.switch);
                assert_eq!(e.layouts, o.layouts, "group {}: {:?} and {:?} are drawn in different layouts", e.group, e.switch, o.switch);
            }
        }
    }

    /// Only Library and Develop have views: a module with no views gives an entry no view to name.
    #[test]
    fn only_library_and_develop_cells_name_views() {
        for e in TABLE {
            if e.modules.iter().any(|m| !PHOTO.contains(m)) {
                assert!(matches!(e.views, Views::Any), "{:?} names views for a module that has none", e.switch);
            }
        }
    }

    #[test]
    fn the_table_names_all_eight_modules_and_no_cell_is_in_a_module_that_is_not_listed() {
        for e in TABLE {
            assert!(e.modules.iter().all(|m| ALL_MODULES.contains(m)), "{:?}", e.switch);
        }
        assert!(TABLE.iter().any(|e| e.modules.len() == ALL_MODULES.len()), "a switch applies in every module");
    }

    #[test]
    fn a_view_the_table_leaves_empty_lists_no_switch_of_the_single_photo_views() {
        for module in ALL_MODULES.iter().copied() {
            for view in VIEWS {
                let applies: Vec<Switch> = switches_at(module, view, true).map(|e| e.switch).collect();
                if view != Detail {
                    assert!(!applies.contains(&Switch::InfoOverlay), "{module:?} {view:?}: the info overlay is drawn in Detail only");
                }
                if !PHOTO.contains(&module) {
                    assert_eq!(
                        applies,
                        vec![Switch::ShowChanges],
                        "{module:?} {view:?}: so far only Show changes applies outside Library and Develop"
                    );
                }
            }
        }
    }
}
