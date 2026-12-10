use egui::{Pos2, Rect, vec2};

use crate::rating::Rating;

fn drive(click: Option<u8>, keys: &[egui::Key], build: impl Fn(&mut egui::Ui) -> Option<u8>) -> (Vec<u8>, Vec<(String, String)>) {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    ctx.enable_accesskit();
    let mut reported = Vec::new();
    let mut nodes = Vec::new();
    let mut rects: Vec<(String, Rect)> = Vec::new();
    for frame in 0..6 {
        let mut events = Vec::new();
        if frame == 1
            && let Some(n) = click
        {
            let want = format!("star:t:{n}");
            let at = rects.iter().find(|(id, _)| *id == want).map(|(_, r)| r.center()).unwrap_or(Pos2::ZERO);
            events.push(egui::Event::PointerMoved(at));
            events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
            events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        }

        if frame >= 2
            && let Some(k) = keys.get(frame - 2)
        {
            events.push(egui::Event::Key { key: *k, physical_key: Some(*k), pressed: true, repeat: false, modifiers: Default::default() });
        }
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            if let Some(v) = build(ui) {
                reported.push(v);
            }
        });
        out.textures_delta.clear();
        let seen = crate::widgets::take_registry(&ctx);
        if rects.is_empty() {
            rects = seen;
        }
        if let Some(update) = out.platform_output.accesskit_update.take() {
            nodes = update.nodes.iter().map(|(_, n)| (format!("{:?}", n.role()), n.label().unwrap_or_default().to_string())).collect();
        }
    }
    (reported, nodes)
}

fn row(rating: u8) -> Rating {
    Rating::new("t", rating)
}

#[test]
fn clicking_a_star_sets_that_rating() {
    let (got, _) = drive(Some(4), &[], |ui| row(2).show(ui));
    assert_eq!(got, vec![4]);
    let (got, _) = drive(Some(3), &[], |ui| row(3).show(ui));
    assert_eq!(got, vec![0], "clicking the current rating clears it");

    let (got, _) = drive(None, &[], |ui| row(2).show(ui));
    assert!(got.is_empty(), "hovering alone changes nothing");
}

fn filled_stars(rating: u8, hover: Option<u8>) -> usize {
    fn count(shape: &egui::Shape, colour: egui::Color32) -> usize {
        match shape {
            egui::Shape::Mesh(mesh) => usize::from(mesh.vertices.first().is_some_and(|v| v.color == colour)),
            egui::Shape::Vec(shapes) => shapes.iter().map(|shape| count(shape, colour)).sum(),
            _ => 0,
        }
    }
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let colour = crate::theme::Tokens::get(&ctx).star;
    let mut at = None;
    let mut filled = 0;
    for frame in 0..4 {
        let mut events = Vec::new();
        if frame >= 1
            && let Some(at) = at
        {
            events.push(egui::Event::PointerMoved(at));
        }
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = row(rating).show(ui);
        });
        out.textures_delta.clear();
        let seen = crate::widgets::take_registry(&ctx);
        if let (Some(n), true) = (hover, frame == 0) {
            let want = format!("star:t:{n}");
            at = seen.iter().find(|(id, _)| *id == want).map(|(_, r)| r.center());
            assert!(at.is_some(), "star {n} is registered");
        }
        filled = out.shapes.iter().map(|clipped| count(&clipped.shape, colour)).sum::<usize>();
    }
    filled
}

#[test]
fn hovering_a_star_paints_the_rating_a_click_would_set() {

    assert_eq!(filled_stars(2, None), 2);
    assert_eq!(filled_stars(2, Some(4)), 4);
    assert_eq!(filled_stars(2, Some(1)), 1, "hovering a lower star previews the lower rating");
}

#[test]
fn a_screen_reader_hears_every_star_with_its_state() {
    let (_, nodes) = drive(None, &[], |ui| row(2).show(ui));

    for n in 1..=5 {
        let name = format!("Rating {n}");
        assert!(nodes.iter().any(|(role, label)| role == "RadioButton" && *label == name), "{name}: {nodes:?}");
    }
}

#[test]
fn the_arrow_keys_step_the_rating_of_a_focused_star() {

    let (got, _) = drive(None, &[egui::Key::Tab, egui::Key::ArrowRight], |ui| row(3).show(ui));
    assert_eq!(got, vec![4], "{got:?}");
    let (got, _) = drive(None, &[egui::Key::Tab, egui::Key::ArrowLeft], |ui| row(3).show(ui));
    assert_eq!(got, vec![2], "{got:?}");
    let (got, _) = drive(None, &[egui::Key::ArrowRight], |ui| row(3).show(ui));
    assert!(got.is_empty(), "no star focused: the arrows do nothing: {got:?}");
}

fn step_with_neighbours(start: u8, keys: &[egui::Key]) -> Vec<u8> {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let rating = std::cell::Cell::new(start);
    let mut seen = Vec::new();

    for frame in 0..keys.len() + 3 {
        let mut events = Vec::new();
        if let Some(k) = frame.checked_sub(1).and_then(|f| keys.get(f)) {
            events.push(egui::Event::Key { key: *k, physical_key: Some(*k), pressed: true, repeat: false, modifiers: Default::default() });
        }
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            ui.horizontal(|ui| {
                let _ = ui.button("left neighbour");
                if let Some(r) = row(rating.get()).show(ui) {
                    rating.set(r);
                }
                let _ = ui.button("right neighbour");
            });
        });
        out.textures_delta.clear();
        seen.push(rating.get());
    }
    seen
}

#[test]
fn arrows_keep_stepping_between_other_focusable_widgets() {
    use egui::Key::*;

    let seen = step_with_neighbours(5, &[Tab, Tab, ArrowLeft, ArrowLeft, ArrowLeft, ArrowLeft, ArrowLeft]);
    assert_eq!(seen.last(), Some(&0), "{seen:?}");
    let seen = step_with_neighbours(0, &[Tab, Tab, ArrowRight, ArrowRight, ArrowRight, ArrowRight, ArrowRight, ArrowLeft]);
    assert_eq!(seen.last(), Some(&4), "{seen:?}");
}

#[test]
fn a_rating_row_is_one_tab_stop() {
    use egui::Key::Tab;

    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let mut focused = Vec::new();
    for frame in 0..5 {
        let events = if frame >= 1 {
            vec![egui::Event::Key { key: Tab, physical_key: Some(Tab), pressed: true, repeat: false, modifiers: Default::default() }]
        } else {
            Vec::new()
        };
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))), events, ..Default::default() };
        let mut right = None;
        let mut out = ctx.run_ui(raw, |ui| {
            ui.horizontal(|ui| {
                let _ = ui.button("left neighbour");
                let _ = row(3).show(ui);
                right = Some(ui.button("right neighbour").id);
            });
        });
        out.textures_delta.clear();
        focused.push(right.is_some_and(|id| ctx.memory(|m| m.has_focus(id))));
    }

    assert_eq!(focused, vec![false, false, false, true, false], "{focused:?}");
}

#[test]
fn a_rating_changed_from_outside_moves_the_focus_to_the_tab_stop() {
    use egui::Key::Tab;
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let rating = std::cell::Cell::new(2u8);
    let mut stars_focused = Vec::new();
    for frame in 0..5 {

        if frame == 2 {
            rating.set(5);
        }
        let events = if frame == 1 {
            vec![egui::Event::Key { key: Tab, physical_key: Some(Tab), pressed: true, repeat: false, modifiers: Default::default() }]
        } else {
            Vec::new()
        };
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = row(rating.get()).show(ui);
            stars_focused = (0..5).map(|i| ctx.memory(|m| m.has_focus(ui.id().with(("rating-star", "t", i as u8))))).collect();
        });
        out.textures_delta.clear();
    }
    assert_eq!(stars_focused, vec![false, false, false, false, true], "{stars_focused:?}");
}
