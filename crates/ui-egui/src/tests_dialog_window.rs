//! The sizes held by `dialog_window` (docs/dialog-windows.md).

use super::*;
use crate::window_memory::KeptWindows;

/// What the last of `n` runs of `each` gave.
fn after<T>(n: u32, mut each: impl FnMut() -> T) -> T {
    for _ in 1..n {
        each();
    }
    each()
}

const ID: &str = "dialog-window-test";
/// The name its size and place are saved under.
const NAME: &str = "test";

/// One frame of a window that asks for `width`, with `add` in it: its rect.
fn frame(ctx: &Context, screen: egui::Vec2, width: f32, page: u32, add: impl Fn(&mut Ui)) -> Rect {
    let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, screen)), ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| {
        let window = egui::Window::new("test").title_bar(false).held(Kind::Question, Id::new(ID), width).page(page);
        window.show(ui.ctx(), |ui| add(ui));
    });
    out.textures_delta.clear();
    ctx.memory(|m| m.area_rect(Id::new(ID))).expect("the window")
}

fn overshoots(ui: &mut Ui) {
    ui.allocate_space(vec2(ui.available_width() + 6.5, 20.0));
}

const SCREEN: egui::Vec2 = vec2(1200.0, 800.0);

#[test]
fn a_row_wider_than_its_room_does_not_widen_the_window_frame_by_frame() {
    // egui's own window, for comparison: this is what the held width prevents
    let ctx = Context::default();
    let plain = |ctx: &Context| {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, SCREEN)), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            egui::Window::new("plain").id(Id::new("plain")).title_bar(false).resizable(false).show(ui.ctx(), overshoots);
        });
        out.textures_delta.clear();
        ctx.memory(|m| m.area_rect(Id::new("plain"))).expect("the window").width()
    };
    let first = plain(&ctx);
    let last = after(30, || plain(&ctx));
    assert!(last > first + 100.0, "egui widens it ({first} to {last}): if it no longer does, this module may go");

    let ctx = Context::default();
    let settled = after(5, || frame(&ctx, SCREEN, 400.0, 0, overshoots));
    for _ in 0..60 {
        assert_eq!(frame(&ctx, SCREEN, 400.0, 0, overshoots), settled);
    }
    assert!((400.0..420.0).contains(&settled.width()), "{settled:?}");
}

#[test]
fn it_opens_as_wide_as_its_content_needs_then_later_content_leaves_it() {
    let ctx = Context::default();
    let row = |w: f32| {
        move |ui: &mut Ui| {
            ui.allocate_space(vec2(w, 20.0));
        }
    };
    let opened = after(5, || frame(&ctx, SCREEN, 300.0, 0, row(500.0)));
    assert!(opened.width() >= 500.0 && opened.width() < 560.0, "{opened:?}");
    for w in [900.0, 10.0] {
        let later = after(5, || frame(&ctx, SCREEN, 300.0, 0, row(w)));
        assert_eq!(later.width(), opened.width(), "a row {w} wide");
    }
    // another page is measured on its own, and so is the window when it opens again
    let page = after(5, || frame(&ctx, SCREEN, 300.0, 1, row(700.0)));
    assert!(page.width() >= 700.0, "{page:?}");
    let wide = after(5, || frame(&ctx, SCREEN, 300.0, 1, row(5000.0)));
    assert_eq!(wide.width(), page.width());
    for _ in 0..3 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    }
    let again = after(5, || frame(&ctx, SCREEN, 300.0, 1, row(5000.0)));
    assert_eq!(again.width(), SCREEN.x - 2.0 * SCREEN_MARGIN, "no wider than the screen less its margins");
}

#[test]
fn each_thing_the_layout_depends_on_measures_it_again_once() {
    let ctx = Context::default();
    let wants = std::cell::Cell::new(500.0);
    let go = |screen: egui::Vec2| {
        after(6, || {
            frame(&ctx, screen, 300.0, 0, |ui| {
                ui.allocate_space(vec2(wants.get(), 20.0));
            })
        })
        .width()
    };
    let mut before = go(SCREEN);
    let mut check = |what: &str, change: &dyn Fn(), screen: egui::Vec2| {
        wants.set(wants.get() + 50.0);
        assert_eq!(go(if what == "screen" { SCREEN } else { screen }), before, "{what}: held until it changes");
        change();
        let after = go(screen);
        assert!(after >= before + 49.0, "{what}: measured again: {before} to {after}");
        wants.set(wants.get() + 50.0);
        assert_eq!(go(screen), after, "{what}: once");
        before = after;
    };
    check("font size", &|| crate::theme::set_ui_font_size(&ctx, crate::theme::UiFontSize::Large), SCREEN);
    check("language", &|| crate::i18n::set_language(crate::i18n::Locale::De), SCREEN);
    check("screen", &|| {}, vec2(1201.0, 900.0));
    check("UI scale", &|| ctx.set_zoom_factor(1.25), vec2(1201.0, 900.0));
    crate::i18n::set_language(crate::i18n::Locale::En);
}

#[test]
fn a_screen_or_width_that_is_no_size_gives_a_window_that_can_be_used() {
    for screen in [vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(120.0, 90.0), vec2(-50.0, 10.0), vec2(1e9, 1e9)] {
        for width in [f32::NAN, f32::INFINITY, -10.0, 0.0, 1e12, 380.0] {
            let ctx = Context::default();
            let r = after(4, || frame(&ctx, screen, width, 0, overshoots));
            // (its frame's own margins are the least it can be)
            let most = room(screen.x).max(14.0) + 1.0;
            assert!(r.width() > 0.0 && r.width() <= most, "{screen:?} {width}: {r:?}");
            let w = within(width, room(screen.x));
            assert!(w.is_finite() && w >= 1.0 && w <= room(screen.x), "{screen:?} {width}: {w}");
        }
    }
    // (egui itself refuses a screen that isn't a number; the sums here don't)
    for screen in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let w = within(380.0, room(screen));
        assert!(w.is_finite() && w >= 1.0, "{screen}: {w}");
    }
}

#[test]
fn once_measured_it_takes_no_extra_pass() {
    let ctx = Context::default();
    let passes = |frames: u32| {
        let before = ctx.cumulative_pass_nr();
        after(frames, || frame(&ctx, SCREEN, 400.0, 0, overshoots));
        ctx.cumulative_pass_nr() - before
    };
    let opening = passes(3);
    assert!(opening <= 6, "{opening} passes to open");
    assert_eq!(passes(60), 60, "one a frame while it is open");
}

#[test]
fn its_height_follows_its_content_both_ways() {
    let ctx = Context::default();
    // a line of text and a row of keys, centred in the room the row is given
    let height = |line: f32| {
        after(5, || {
            frame(&ctx, SCREEN, 400.0, 0, |ui| {
                ui.allocate_space(vec2(50.0, line));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.allocate_space(vec2(80.0, 24.0)));
            })
        })
        .height()
    };
    let short = height(20.0);
    assert!(short < 100.0, "no taller than its content needs: {short}");
    assert_eq!(height(220.0), short + 200.0);
    assert_eq!(height(20.0), short, "and it shrinks again");
}

#[test]
fn while_the_app_window_is_resized_it_stays_as_wide_as_its_content_needs() {
    let ctx = Context::default();
    let row = |ui: &mut Ui| {
        ui.allocate_space(vec2(500.0, 20.0));
    };
    let open = after(5, || frame(&ctx, SCREEN, 300.0, 0, row)).width();
    assert!(open >= 500.0, "{open}");
    for w in [1190.0, 1180.0, 1210.0] {
        assert_eq!(frame(&ctx, vec2(w, 800.0), 300.0, 0, row).width(), open, "at once, on a screen {w} wide");
    }
    let narrow = after(3, || frame(&ctx, vec2(400.0, 800.0), 300.0, 0, row)).width();
    assert!(narrow <= 400.0, "within a narrow screen: {narrow}");
    assert_eq!(after(3, || frame(&ctx, SCREEN, 300.0, 0, row)).width(), open, "and wide again");
}

#[test]
fn resizing_the_app_window_neither_widens_it_step_by_step_nor_leaves_it_narrow() {
    let ctx = Context::default();
    let open = after(5, || frame(&ctx, SCREEN, 300.0, 0, overshoots)).width();
    for w in 0..60 {
        let width = frame(&ctx, vec2(1200.0 + 5.0 * w as f32, 800.0), 300.0, 0, overshoots).width();
        assert_eq!(width, open, "a row that always overshoots, step {w}");
    }
    let ctx = Context::default();
    let row = |ui: &mut Ui| {
        ui.allocate_space(vec2(400.0, 20.0));
    };
    let open = after(5, || frame(&ctx, SCREEN, 600.0, 0, row)).width();
    after(3, || frame(&ctx, vec2(400.0, 800.0), 600.0, 0, row));
    assert_eq!(after(3, || frame(&ctx, SCREEN, 600.0, 0, row)).width(), open, "as wide as it asks for again");
}

#[test]
fn a_new_width_is_drawn_without_waiting_for_input() {
    let ctx = Context::default();
    let mut wants = 200.0;
    for page in 0..2 {
        after(5, || {
            frame(&ctx, SCREEN, 300.0, page, |ui| {
                ui.allocate_space(vec2(wants, 20.0));
            })
        });
        wants = 500.0;
        // (the window's fade-in, which repaints too, is over)
        let one = frame(&ctx, SCREEN, 300.0, page + 1, |ui| {
            ui.allocate_space(vec2(wants, 20.0));
        });
        assert!(one.width() >= 500.0 || ctx.has_requested_repaint(), "{one:?}");
    }
}

/// A window that can be resized, in an app of `screen`, and what it was last given.
struct Sized {
    ctx: Context,
    screen: egui::Vec2,
    kind: Kind,
    title_bar: bool,
    /// The height of its content when it isn't filled.
    content: f32,
    opens: Option<egui::Vec2>,
    /// The behaviour it names, and what the settings hold of the windows.
    keeps: Option<Keeps>,
    settings: KeptWindows,
    page: u32,
    /// What the system takes of the screen's left and right.
    insets: f32,
    /// Where its footer ended, and how tall its body was.
    footer: std::cell::Cell<f32>,
    body: std::cell::Cell<f32>,
}

impl Sized {
    fn new(kind: Kind) -> Self {
        let (footer, body) = Default::default();
        Self {
            ctx: Context::default(),
            screen: SCREEN,
            kind,
            title_bar: false,
            content: 200.0,
            opens: None,
            keeps: None,
            settings: KeptWindows::default(),
            page: 0,
            insets: 0.0,
            footer,
            body,
        }
    }

    fn step(&mut self, events: Vec<egui::Event>) -> Rect {
        let id = Id::new(ID);
        let safe_area_insets = Some(egui::SafeAreaInsets(egui::epaint::MarginF32::symmetric(self.insets, 0.0)));
        let screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, self.screen));
        let input = egui::RawInput { screen_rect, safe_area_insets, events, ..Default::default() };
        let settings = &mut self.settings;
        let mut out = self.ctx.run_ui(input, |ui| {
            crate::window_memory::sync(ui.ctx(), settings);
            let mut window = egui::Window::new("test").title_bar(self.title_bar).held(self.kind, id, 400.0).page(self.page);
            if let Some(opens) = self.opens {
                window = window.sized(opens, vec2(300.0, 200.0));
            }
            if let Some(keeps) = self.keeps {
                window = window.keeps(keeps, NAME);
            }
            let shown = window.show(ui.ctx(), |ui| {
                let mut layout = crate::dialog_frame::ModalLayout::begin(ui, id);
                layout.body(ui, |ui| {
                    self.body.set(ui.clip_rect().height());
                    ui.allocate_space(vec2(ui.available_width(), self.content));
                });
                layout.footer(ui, |ui| {
                    ui.allocate_space(vec2(80.0, 24.0));
                    self.footer.set(ui.min_rect().bottom());
                });
            });
            crate::dialog_frame::ModalLayout::finish(ui.ctx(), id, shown.map(|w| w.response.rect));
        });
        out.textures_delta.clear();
        self.ctx.memory(|m| m.area_rect(id)).expect("the window")
    }

    /// The app is started again with the settings it left.
    fn restart(&mut self) {
        let file = serde_json::to_string(&self.settings).expect("the settings");
        self.settings = serde_json::from_str(&file).expect("what they were");
        self.ctx = Context::default();
    }

    /// It isn't drawn for a few frames.
    fn close(&mut self) {
        after(3, || {
            let screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, self.screen));
            let mut out = self.ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |_| {});
            out.textures_delta.clear();
        });
    }

    fn settle(&mut self) -> Rect {
        after(8, || self.step(vec![]))
    }

    /// Drags the window from `from` by `by`.
    fn drag(&mut self, from: egui::Pos2, by: egui::Vec2) -> Rect {
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        self.step(vec![egui::Event::PointerMoved(from)]);
        self.step(vec![egui::Event::PointerMoved(from)]);
        self.step(vec![button(from, true)]);
        for i in 1..=5 {
            self.step(vec![egui::Event::PointerMoved(from + by * (i as f32 / 5.0))]);
        }
        self.step(vec![button(from + by, false)]);
        self.settle()
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.5
}

#[test]
fn a_question_has_no_sides_to_drag_and_forms_and_lists_have_both() {
    for (kind, resizes) in [(Kind::Question, false), (Kind::Form, true), (Kind::Content, true)] {
        assert_eq!(kind.usual(), if resizes { Keeps::UntilQuit } else { Keeps::Fixed });
        let mut w = Sized::new(kind);
        let open = w.settle();
        assert!(near(open.width(), 400.0) && open.height() < 300.0, "{kind:?} opens as large as its content: {open:?}");
        assert_eq!(w.settle(), open, "{kind:?}");
        let dragged = w.drag(open.right_bottom() - vec2(1.0, 1.0), vec2(120.0, 150.0)).size() - open.size();
        let want = if resizes { vec2(120.0, 150.0) } else { vec2(0.0, 0.0) };
        assert!(near(dragged.x, want.x) && near(dragged.y, want.y), "{kind:?}: {dragged:?}");
    }
}

#[test]
fn a_size_the_user_gave_is_not_changed_by_the_content() {
    let mut w = Sized::new(Kind::Form);
    let open = w.settle();
    let taller = w.drag(egui::pos2(open.center().x, open.bottom() - 1.0), vec2(0.0, 200.0));
    assert!(near(taller.height(), open.height() + 200.0), "{open:?} to {taller:?}");
    let foot = taller.bottom() - w.footer.get();
    assert!(foot < 20.0, "the footer is at the bottom: {foot} above it");
    let body = w.body.get();
    assert!(body > 380.0, "and the body has the room: {body}");
    for content in [20.0, 900.0, 5000.0] {
        w.content = content;
        assert_eq!(w.settle(), taller, "content {content} tall");
        assert!(near(taller.bottom() - w.footer.get(), foot), "the footer stays");
    }
    let shorter = w.drag(egui::pos2(taller.center().x, taller.bottom() - 1.0), vec2(0.0, -1000.0));
    assert!(shorter.height() < open.height(), "as short as it goes: {shorter:?}");
    assert!(w.footer.get() <= shorter.bottom() && w.body.get() >= 40.0, "its keys and some of its body are in it");
}

#[test]
fn a_press_on_a_side_gives_no_size() {
    let mut w = Sized::new(Kind::Form);
    let open = w.settle();
    assert_eq!(w.drag(egui::pos2(open.right() - 1.0, open.center().y), vec2(0.0, 0.0)), open);
    w.content += 100.0;
    assert!(near(w.settle().height(), open.height() + 100.0), "its height still follows its content");
}

#[test]
fn a_screen_cuts_the_users_size_only_while_it_is_too_small() {
    let mut w = Sized::new(Kind::Content);
    let open = w.settle();
    let given = w.drag(open.right_bottom() - vec2(1.0, 1.0), vec2(300.0, 250.0)).size();
    w.screen = vec2(500.0, 360.0);
    let cut = w.settle();
    assert!(near(cut.width(), 500.0 - 2.0 * SCREEN_MARGIN) && near(cut.height(), 360.0 - 2.0 * SCREEN_MARGIN), "{cut:?}");
    // (a side dragged there leaves the other as it was)
    let shorter = w.drag(egui::pos2(cut.center().x, cut.bottom() - 1.0), vec2(0.0, -60.0)).height();
    w.screen = SCREEN;
    let back = w.settle().size();
    assert!(near(back.x, given.x) && near(back.y, shorter), "{given:?}, then {back:?}");
}

#[test]
fn the_text_size_and_the_language_leave_the_users_size() {
    let mut w = Sized::new(Kind::Form);
    let open = w.settle();
    let given = w.drag(open.right_bottom() - vec2(1.0, 1.0), vec2(100.0, 100.0));
    crate::theme::set_ui_font_size(&w.ctx, crate::theme::UiFontSize::Large);
    crate::i18n::set_language(crate::i18n::Locale::De);
    let after = w.settle();
    crate::i18n::set_language(crate::i18n::Locale::En);
    assert_eq!(after, given);
}

/// A window that opens at a size and is kept across restarts.
fn kept_across() -> Sized {
    Sized { opens: Some(vec2(600.0, 500.0)), keeps: Some(Keeps::AcrossRestarts), ..Sized::new(Kind::Content) }
}

#[test]
fn a_window_kept_across_restarts_opens_as_large_and_where_it_was_left() {
    let mut w = kept_across();
    let open = w.settle();
    assert!(near(open.width(), 600.0) && near(open.height(), 500.0), "{open:?}");
    assert!(w.settings.is_empty(), "the size and the place it opens at are nobody's choice");
    let given = w.drag(open.right_bottom() - vec2(1.0, 1.0), vec2(-1000.0, 40.0)).size();
    assert!(near(given.x, 300.0) && near(given.y, 540.0), "no narrower than its least: {given:?}");
    let now = w.settle();
    let left = w.drag(header(now), vec2(-120.0, -30.0));
    assert!((left.min - now.min - vec2(-120.0, -30.0)).length() < 1.5, "{now:?} to {left:?}");
    w.restart();
    let again = w.settle();
    assert!((again.size() - given).length() < 1.5 && (again.min - left.min).length() < 1.5, "{left:?}, then {again:?}");
}

#[test]
fn each_behaviour_keeps_a_form_as_long_as_it_says() {
    for (keeps, reopened, restarted) in [(Keeps::Fixed, false, false), (Keeps::UntilQuit, true, false), (Keeps::AcrossRestarts, true, true)] {
        let mut w = Sized { keeps: Some(keeps), ..Sized::new(Kind::Form) };
        let open = w.settle();
        let larger = w.drag(open.right_bottom() - vec2(1.0, 1.0), vec2(90.0, 80.0));
        assert_eq!((larger.size() - open.size()).length() > 100.0, keeps != Keeps::Fixed, "{keeps:?}: its sides: {open:?} to {larger:?}");
        let left = w.drag(header(larger), vec2(-130.0, 60.0));
        assert!((left.min - larger.min - vec2(-130.0, 60.0)).length() < 1.5, "{keeps:?}: it can be moved: {larger:?} to {left:?}");
        let close = |a: Rect, b: Rect| (a.min - b.min).length() < 1.5 && (a.size() - b.size()).length() < 1.5;
        w.close();
        let again = w.settle();
        assert!(close(again, if reopened { left } else { open }), "{keeps:?}: opened again: {again:?}");
        w.restart();
        let next = w.settle();
        assert!(close(next, if restarted { left } else { open }), "{keeps:?}: after a restart: {next:?}");
        assert_eq!(w.settings.is_empty(), !restarted, "{keeps:?}");
    }
}

#[test]
fn a_question_is_fixed_whatever_it_names() {
    let mut w = Sized { keeps: Some(Keeps::AcrossRestarts), ..Sized::new(Kind::Question) };
    let open = w.settle();
    w.drag(header(open), vec2(130.0, -70.0));
    w.close();
    assert_eq!(w.settle(), open);
    assert!(w.settings.is_empty());
}

#[test]
fn a_screen_too_small_for_what_is_saved_doesnt_change_it() {
    let mut w = kept_across();
    let open = w.settle();
    w.drag(open.right_bottom() - vec2(1.0, 1.0), vec2(200.0, 60.0));
    let now = w.settle();
    let left = w.drag(header(now), vec2(190.0, 40.0));
    let saved = w.settings.clone();
    for screen in [vec2(500.0, 360.0), vec2(200.0, 100.0), vec2(1.0, 1.0)] {
        w.restart();
        w.screen = screen;
        let r = w.settle();
        let on = Rect::from_min_size(egui::Pos2::ZERO, screen);
        assert!(screen.x < 100.0 || (on.contains_rect(r) && r.width() >= 1.0), "{screen:?}: {r:?}");
        assert_eq!(w.settings, saved, "{screen:?}");
    }
    w.screen = SCREEN;
    let back = w.settle();
    assert!((back.min - left.min).length() < 1.5 && (back.size() - left.size()).length() < 1.5, "{left:?}, then {back:?}");
}

#[test]
fn a_saved_value_that_is_no_size_or_place_is_the_usual_one() {
    let open = kept_across().settle();
    for value in [
        r#"{"size": [-5, 400], "at": [-3, 10]}"#,
        r#"{"size": [0, 0], "at": [1e30, 4]}"#,
        r#"{"size": [1e30, 400], "at": "left"}"#,
        r#"{"size": [null, 400], "at": [1]}"#,
        r#"{"size": "large"}"#,
        "7",
        "null",
        "[]",
    ] {
        let mut w = kept_across();
        w.settings = serde_json::from_str(&format!(r#"{{"{NAME}": {value}}}"#)).expect("damage is no error");
        assert_eq!(w.settle(), open, "{value}");
    }
    // (each part on its own)
    let mut w = kept_across();
    w.settings = serde_json::from_str(&format!(r#"{{"{NAME}": {{"size": "large", "at": [20, 30]}}}}"#)).expect("read");
    assert_eq!(w.settle(), Rect::from_min_size(egui::pos2(20.0, 30.0), open.size()));
    for size in [[30000.0, 30000.0], [1.0, 1.0]] {
        let mut w = kept_across();
        w.settings = serde_json::from_str(&format!(r#"{{"{NAME}": {{"size": {size:?}}}}}"#)).expect("read");
        let r = w.settle();
        assert!(Rect::from_min_size(egui::Pos2::ZERO, SCREEN).contains_rect(r) && r.width() >= 300.0, "{size:?}: {r:?}");
    }
}

/// A place in a window's header that nothing else is at.
fn header(r: Rect) -> egui::Pos2 {
    egui::pos2(r.center().x, r.top() + 9.0)
}

#[test]
fn a_window_opens_in_the_middle_and_stays_there_as_its_content_changes() {
    for kind in [Kind::Question, Kind::Form, Kind::Content] {
        let mut w = Sized::new(kind);
        for content in [200.0, 40.0, 400.0] {
            w.content = content;
            let r = w.settle();
            assert!((r.center() - (SCREEN / 2.0).to_pos2()).length() < 1.5, "{kind:?}, content {content}: {r:?}");
        }
        w.screen = vec2(1000.0, 700.0);
        assert!((w.settle().center() - egui::pos2(500.0, 350.0)).length() < 1.5, "{kind:?}: another screen");
    }
}

#[test]
fn a_moved_window_reopens_where_it_was_left_and_a_question_in_the_middle() {
    for (kind, back) in [(Kind::Question, false), (Kind::Form, true), (Kind::Content, true)] {
        let mut w = Sized::new(kind);
        let open = w.settle();
        let moved = w.drag(header(open), vec2(130.0, -70.0));
        assert!((moved.min - open.min - vec2(130.0, -70.0)).length() < 1.5, "{kind:?} can be moved: {open:?} to {moved:?}");
        w.content = 260.0;
        assert_eq!(w.settle().min, moved.min, "{kind:?}: it stays there while it is open");
        w.content = 200.0;
        w.close();
        let again = w.settle();
        assert_eq!(again.min, if back { moved.min } else { open.min }, "{kind:?}: opened again");
        let mut w = Sized { title_bar: true, ..Sized::new(kind) };
        let open = w.settle();
        assert!((open.center() - (SCREEN / 2.0).to_pos2()).length() < 1.5, "{kind:?} with a title bar opens in the middle: {open:?}");
        let moved = w.drag(header(open), vec2(130.0, -70.0));
        assert!((moved.min - open.min - vec2(130.0, -70.0)).length() < 1.5, "{kind:?} with a title bar: {open:?} to {moved:?}");
        // a press that moves nothing doesn't count as a place
        let mut w = Sized::new(kind);
        let open = w.settle();
        w.drag(header(open), vec2(0.0, 0.0));
        w.content = 400.0;
        assert!((w.settle().center() - open.center()).length() < 1.5, "{kind:?}: still in the middle");
    }
}

#[test]
fn resizing_a_window_moves_only_the_side_that_is_dragged() {
    for opens in [None, Some(vec2(600.0, 500.0))] {
        let mut w = Sized { opens, ..Sized::new(Kind::Form) };
        let open = w.settle();
        let wider = w.drag(egui::pos2(open.right() - 1.0, open.center().y), vec2(90.0, 0.0));
        assert!(near(wider.left(), open.left()) && near(wider.right(), open.right() + 90.0), "{open:?} to {wider:?}");
        let left = w.drag(egui::pos2(wider.left() + 1.0, wider.center().y), vec2(-50.0, 0.0));
        assert!(near(left.left(), wider.left() - 50.0) && near(left.right(), wider.right()), "{wider:?} to {left:?}");
        w.close();
        assert_eq!(w.settle(), left, "and it opens there again");
    }
}

#[test]
fn a_place_off_the_screen_is_brought_back_and_returns_with_the_screen() {
    let mut w = Sized::new(Kind::Form);
    let open = w.settle();
    let moved = w.drag(header(open), vec2(380.0, 250.0));
    for screen in [vec2(600.0, 400.0), vec2(300.0, 200.0), vec2(1.0, 1.0)] {
        w.screen = screen;
        w.close();
        let r = w.settle();
        assert!(r.min.x >= 0.0 && r.min.y >= 0.0, "{screen:?}: {r:?}");
        assert!(screen.x < 100.0 || Rect::from_min_size(egui::Pos2::ZERO, screen).contains_rect(r), "{screen:?}: {r:?}");
    }
    w.screen = SCREEN;
    w.close();
    assert_eq!(w.settle().min, moved.min, "a small screen doesn't change where it was left");
    // dragged past the edge it stays inside
    let out = w.drag(header(moved), vec2(-3000.0, -3000.0));
    assert_eq!(out.min, egui::Pos2::ZERO);
}

#[test]
fn a_place_that_is_no_place_gives_the_middle() {
    let mut w = Sized::new(Kind::Form);
    let open = w.settle();
    for at in [egui::pos2(f32::NAN, 10.0), egui::pos2(f32::INFINITY, f32::NEG_INFINITY)] {
        give(&w.ctx, &Kept::Run(Id::new(ID)), |g| g.at = Some(at));
        assert_eq!(w.settle(), open, "{at:?}");
    }
    give(&w.ctx, &Kept::Run(Id::new(ID)), |g| g.at = Some(egui::pos2(1e30, -1e30)));
    w.ctx.data_mut(|d| d.insert_temp(Id::new(ID).with(PLACE), Place { moving: true, page: 1, last: u64::MAX }));
    let r = w.settle();
    assert!(Rect::from_min_size(egui::Pos2::ZERO, SCREEN).contains_rect(r), "{r:?}");
}

#[test]
fn dialogs_that_share_a_window_have_a_place_each() {
    let ctx = Context::default();
    let frame = |which: &str, events: Vec<egui::Event>| {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, SCREEN)), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            let window = egui::Window::new("test").title_bar(false).held(Kind::Form, Id::new(ID), 300.0).size_of(which.to_string());
            window.show(ui.ctx(), |ui| ui.allocate_space(vec2(200.0, 100.0)));
        });
        out.textures_delta.clear();
        ctx.memory(|m| m.area_rect(Id::new(ID))).expect("the window")
    };
    let open = after(5, || frame("a", vec![]));
    let at = header(open);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for events in [vec![egui::Event::PointerMoved(at)], vec![button(at, true)], vec![egui::Event::PointerMoved(at + vec2(80.0, 60.0))]] {
        frame("a", events);
    }
    frame("a", vec![button(at + vec2(80.0, 60.0), false)]);
    let moved = after(3, || frame("a", vec![]));
    assert_eq!(moved.min, open.min + vec2(80.0, 60.0));
    assert_eq!(after(3, || frame("b", vec![])).min, open.min, "the other opens in the middle");
    assert_eq!(after(3, || frame("a", vec![])).min, moved.min, "and this one where it was left");
}

#[test]
fn a_moved_window_survives_a_screen_with_no_room_and_a_title_bar() {
    let mut w = Sized::new(Kind::Form);
    let open = w.settle();
    let top = w.drag(header(open), vec2(0.0, -1000.0));
    assert_eq!(top.top(), 0.0);
    // (insets that leave less than nothing)
    w.insets = 400.0;
    w.screen = vec2(500.0, 300.0);
    w.settle();
    (w.insets, w.screen) = (0.0, SCREEN);
    assert_eq!(w.settle().min, top.min, "and is where it was left");
    // left at the top with no title bar there, then opened below one
    w.close();
    crate::dialog_frame::note_title_bar(&w.ctx, 40.0);
    assert_eq!(w.settle().min, egui::pos2(top.left(), 40.0));
}

#[test]
fn the_next_question_a_window_asks_is_in_the_middle() {
    for (kind, stays) in [(Kind::Question, false), (Kind::Form, true)] {
        let mut w = Sized::new(kind);
        let open = w.settle();
        let moved = w.drag(header(open), vec2(150.0, 60.0));
        w.page = 1;
        assert_eq!(w.settle().min, if stays { moved.min } else { open.min }, "{kind:?}");
    }
}
