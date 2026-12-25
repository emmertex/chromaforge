//! The width held by `dialog_window` (docs/dialog-windows.md).

use super::*;

/// What the last of `n` runs of `each` gave.
fn after<T>(n: u32, mut each: impl FnMut() -> T) -> T {
    for _ in 1..n {
        each();
    }
    each()
}

const ID: &str = "dialog-window-test";

/// One frame of a window that asks for `width`, with `add` in it: its rect.
fn frame(ctx: &Context, screen: egui::Vec2, width: f32, page: u32, add: impl Fn(&mut Ui)) -> Rect {
    let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, screen)), ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| {
        let window = egui::Window::new("test").title_bar(false).resizable(false).held(Id::new(ID), width).page(page);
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
