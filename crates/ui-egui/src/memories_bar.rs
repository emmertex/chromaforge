//! On This Day's day controls, a strip under the grid's header in every layout (Classic and
//! Compact as well as Modern): the day before, the day as `MM-DD` (typed or stepped to), the day
//! after, and a slideshow of the memories. The engine validates a day before the view changes
//! (`library.memories`); the input is deliberately a plain calendar date, not a text search that
//! can accidentally include the current year.
//!
//! Own design.

use egui::{Id, vec2};
use lcc_engine::LibrarySource;
use serde_json::json;

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

pub const HEIGHT: f32 = 36.0;

/// The strip, when the Memories source is shown; laid out in flow like the filter chips below it,
/// so it covers neither the header above nor the photos.
pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    if app.session.source != LibrarySource::Memories {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), egui::Sense::hover());
    ui.painter().rect_filled(bar, 0.0, t.canvas);
    register(&ctx, "memories:bar", bar);

    // the field's text follows the view until the person edits it
    let current = app.session.memories_day().to_string();
    let (day_id, source_id) = (Id::new("memories-day-edit"), Id::new("memories-day-source"));
    let (mut day, shown_for) = ctx.data(|d| (d.get_temp::<String>(day_id), d.get_temp::<String>(source_id)));
    if shown_for.as_deref() != Some(current.as_str()) {
        day = Some(current.clone());
        ctx.data_mut(|d| d.insert_temp(source_id, current.clone()));
    }
    let mut day = day.unwrap_or(current.clone());

    let mut child =
        ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(12.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    child.spacing_mut().item_spacing.x = 6.0;
    let previous = child.button("‹").on_hover_text(crate::i18n::tr("Previous Day"));
    crate::access::label(&previous, crate::i18n::tr("Previous Day"));
    register(&ctx, "button:memoriesPrevious", previous.rect);
    if previous.clicked() {
        step(app, &ctx, false);
    }

    let field = crate::text_field::TextField::singleline("memoriesDay", &mut day).width(72.0).show(&mut child);
    register(&ctx, "memories:date", field.response.rect);
    if field.ending.is_some() {
        app.session.end_typing();
    }
    // Return, or leaving the field with another day in it: show that day. A day that was only
    // looked at, or one the engine refuses, leaves the view as it is.
    if field.committed() && day != current {
        let result = app.run("library.memories", json!({"day": day}));
        if result.is_err() {
            day = app.session.memories_day().to_string();
        }
        app.report(&ctx, result);
    } else if field.committed() {
        day = current;
    }

    let next = child.button("›").on_hover_text(crate::i18n::tr("Next Day"));
    crate::access::label(&next, crate::i18n::tr("Next Day"));
    register(&ctx, "button:memoriesNext", next.rect);
    if next.clicked() {
        step(app, &ctx, true);
    }

    child.add_space(6.0);
    let play = child.button(crate::i18n::tr("Slideshow"));
    register(&ctx, "button:memoriesSlideshow", play.rect);
    if play.clicked() {
        let result = app.run("view.slideshow", json!({}));
        app.report(&ctx, result);
    }
    ctx.data_mut(|d| d.insert_temp(day_id, day));
}

/// The calendar day before (`forward` off) or after the one shown, around the year's end (a
/// leap day counts only when it is the day shown).
fn step(app: &mut LccApp, ctx: &egui::Context, forward: bool) {
    let current = app.session.memories_day().to_string();
    let date = chrono::NaiveDate::parse_from_str(&format!("2000-{current}"), "%Y-%m-%d");
    let next = date.ok().and_then(|d| if forward { d.checked_add_days(chrono::Days::new(1)) } else { d.checked_sub_days(chrono::Days::new(1)) });
    if let Some(day) = next.map(|d| d.format("%m-%d").to_string()) {
        let result = app.run("library.memories", json!({"day": day}));
        app.report(ctx, result);
    }
}
