//! The window of [`ImportQuestion::Labels`]: a Lightroom catalog keeps a photo's colour label as the name it had there, and
//! some of its names mean nothing here. It lists them with the photos that have them, and asks for a colour for each (or none)
//! before anything is imported.
//!
//! The choices are held by the question's dialog ([`Dialog::LightroomQuestion`]) and become the label parameters of the command
//! that asked, which is run again with them: the engine settles what they mean.

use lcc_catalog::ColorLabel;
use lcc_engine::cmd::manage::builtin_label_sets;
use lcc_engine::import_question::{FoundLabel, ImportQuestion};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::popup_typeahead::PopupItems as _;
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::FollowFocus as _;

/// The tallest the list of names gets before it scrolls.
const LIST_H: f32 = 260.0;
/// The narrowest the columns get; a language with longer words has wider ones.
const PHOTOS_W: f32 = 64.0;
const COMBO_W: f32 = 140.0;
const DOT_W: f32 = 12.0;
/// Between the photos and the colour, which would read as one.
const GAP: f32 = 12.0;
const ROW_H: f32 = 24.0;

/// What has been chosen so far.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    /// By place in the question's `names`.
    colors: Vec<Option<ColorLabel>>,
    /// The name to keep for each colour that several stand for (by place in [`ColorLabel::ALL`]). `None`: the most used.
    picks: Vec<Option<String>>,
    save_set: bool,
    set_name: String,
    replace_set: bool,
    use_names: bool,
    /// The library the window was opened over.
    generation: u64,
}

impl Review {
    /// The choices a question about label names starts with. `None`: it asks something else.
    pub(crate) fn of(question: &ImportQuestion, generation: u64) -> Option<Box<Review>> {
        let ImportQuestion::Labels { names, use_names, set_name, .. } = question else { return None };
        Some(Box::new(Review {
            colors: names.iter().map(|n| n.color).collect(),
            picks: vec![None; ColorLabel::ALL.len()],
            save_set: false,
            set_name: set_name.clone(),
            replace_set: false,
            use_names: *use_names,
            generation,
        }))
    }

    /// The names are kept, as a set or as the library's own: then it matters which of several for a colour.
    fn keeps_names(&self) -> bool {
        self.save_set || self.use_names
    }

    #[cfg(test)]
    pub(crate) fn name_set(&mut self, name: &str) {
        self.set_name = name.into();
    }

    /// The names that stand for `label`, the most used first.
    fn names_for<'a>(&self, names: &'a [FoundLabel], label: ColorLabel) -> Vec<&'a str> {
        names.iter().zip(&self.colors).filter(|(_, color)| **color == Some(label)).map(|(n, _)| n.name.as_str()).collect()
    }

    /// The set the names would take the place of.
    fn in_the_way<'a>(&self, app: &'a LccApp) -> Option<&'a str> {
        let name = self.set_name.trim();
        app.session.label_sets.iter().map(|s| s.name.as_str()).find(|n| n.eq_ignore_ascii_case(name))
    }

    /// `params` of the command that asked, with the answers.
    fn answer(&self, app: &LccApp, names: &[FoundLabel], params: &Value) -> Value {
        let mut out = params.as_object().cloned().unwrap_or_default();
        let colors: Map<String, Value> = names.iter().zip(&self.colors).map(|(n, color)| (n.name.clone(), word(*color))).collect();
        out.insert("labelColors".into(), Value::Object(colors));
        out.insert("useLabelNames".into(), json!(self.use_names));
        for key in ["saveLabelSet", "replaceLabelSet", "labelNames"] {
            out.remove(key);
        }
        if self.save_set {
            out.insert("saveLabelSet".into(), json!(self.set_name.trim()));
            if self.replace_set && self.in_the_way(app).is_some() {
                out.insert("replaceLabelSet".into(), json!(true));
            }
        }
        if self.keeps_names() {
            let picked = ColorLabel::ALL.iter().zip(&self.picks).filter_map(|(label, pick)| {
                // (the name may have been given another colour since)
                let pick = pick.as_deref().filter(|p| self.names_for(names, *label).contains(p))?;
                Some((word(Some(*label)).as_str()?.to_string(), json!(pick)))
            });
            let picked: Map<String, Value> = picked.collect();
            if !picked.is_empty() {
                out.insert("labelNames".into(), Value::Object(picked));
            }
        }
        Value::Object(out)
    }
}

fn word(color: Option<ColorLabel>) -> Value {
    color.map_or(Value::Null, |c| json!(format!("{c:?}").to_lowercase()))
}

/// The dialog's Import button: the command that asked, with the answers. `None`: the dialog asks something else.
pub(crate) fn confirm(app: &mut LccApp, dialog: &Dialog) -> Option<Result<Value, String>> {
    let Dialog::LightroomQuestion { question, command, params, review: Some(review), .. } = dialog else { return None };
    let ImportQuestion::Labels { names, .. } = &**question else { return None };
    if review.generation != app.session.library_generation() {
        return Some(Err(tr("Another catalog was opened since this window appeared: nothing was imported").to_string()));
    }
    if review.save_set && review.set_name.trim().is_empty() {
        return Some(Err(tr("Give the label set a name").to_string()));
    }
    if review.save_set {
        let name = review.set_name.trim();
        if builtin_label_sets().iter().any(|s| s.name.eq_ignore_ascii_case(name)) {
            return Some(Err(tr_format!("“{name}” is a built-in label set. Choose another name.", name = name)));
        }
        if let Some(there) = review.in_the_way(app).filter(|_| !review.replace_set) {
            return Some(Err(tr_format!("There is already a label set “{name}”. Choose another name, or replace it.", name = there)));
        }
    }
    let params = review.answer(app, names, params);
    Some(app.run(command, params))
}

/// A refused answer (a label set with that name is there already) leaves the window up to be corrected, unless the library it
/// is for has gone.
pub(crate) fn keeps_open_on_error(app: &LccApp, dialog: &Dialog) -> bool {
    matches!(dialog, Dialog::LightroomQuestion { review: Some(review), .. } if review.generation == app.session.library_generation())
}

// ---- the window

pub(crate) fn body(app: &mut LccApp, ui: &mut egui::Ui, question: &ImportQuestion, review: &mut Review) {
    let ImportQuestion::Labels { names, more_names, more_photos, .. } = question else { return };
    let t = Tokens::get(ui.ctx());
    let note = |ui: &mut egui::Ui, text: &str| {
        ui.add(egui::Label::new(egui::RichText::new(text).color(t.text_dim)).wrap());
    };
    ui.label(egui::RichText::new(tr("Color labels")).strong());
    note(ui, tr("Lightroom assigns labels to colors. Choose how to use those labels in {app}."));
    ui.add_space(4.0);
    // (those that mean nothing here first: they are what is asked about)
    let of = |matched: bool| names.iter().enumerate().filter(move |(_, n)| n.color.is_some() == matched).map(|(i, _)| i);
    let rows: Vec<usize> = of(false).chain(of(true)).collect();
    let dim = |text: &str| egui::RichText::new(text).color(t.text_label);
    let columns = Columns::of(ui);
    let head = line(ui, columns, dim(tr("Label")), tr("Photos"), |ui| {
        ui.label(dim(tr("Color"))).on_hover_text(tr("Color to use in {app}"));
    });
    head.on_hover_text(tr("Label imported from your Lightroom catalog"));
    ui.separator();
    // (all as high, so that only those in view are drawn)
    egui::ScrollArea::vertical().id_salt("lightroom_labels").max_height(LIST_H).auto_shrink([false, true]).show_rows_following(
        ui,
        ROW_H,
        rows.len(),
        |ui, shown| {
            for i in rows.get(shown).into_iter().flatten() {
                let (Some(name), Some(color)) = (names.get(*i), review.colors.get_mut(*i)) else { continue };
                line(ui, columns, egui::RichText::new(&name.name), &name.photos.to_string(), |ui| color_combo(ui, columns.combo, *i, color));
            }
        },
    );
    if *more_names > 0 {
        note(
            ui,
            &tr_format!(
                "Not listed, and imported without a label unless this catalog knows them: {names} more names, on {photos} photos.",
                names = more_names,
                photos = more_photos
            ),
        );
    }
    ui.separator();
    keeping(app, ui, names, review);
}

/// The widths of the columns beside the names.
#[derive(Clone, Copy)]
struct Columns {
    photos: f32,
    /// The menu in the colour's column.
    combo: f32,
}

impl Columns {
    fn of(ui: &egui::Ui) -> Columns {
        let s = ui.spacing();
        let around = 2.0 * s.button_padding.x + s.icon_spacing + s.icon_width;
        Columns { photos: PHOTOS_W.max(text_w(ui, tr("Photos"))), combo: COMBO_W.max(widest_color(ui) + around) }
    }
}

fn text_w(ui: &egui::Ui, text: &str) -> f32 {
    egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button).size().x.ceil()
}

fn widest_color(ui: &egui::Ui) -> f32 {
    std::iter::once(None).chain(ColorLabel::ALL.into_iter().map(Some)).map(|c| text_w(ui, color_name(c))).fold(0.0, f32::max)
}

/// A name, its photos and its colour, in columns. Hovering a name that is cut short shows all of it. Returns the name.
fn line(ui: &mut egui::Ui, columns: Columns, name: egui::RichText, photos: &str, color: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    let gap = ui.spacing().item_spacing.x;
    let color_w = DOT_W + gap + columns.combo + ui.spacing().scroll.allocated_width();
    let name_w = (ui.available_width() - columns.photos - color_w - GAP - 3.0 * gap).max(80.0);
    let dim = Tokens::get(ui.ctx()).text_label;
    ui.horizontal(|ui| {
        ui.set_min_height(ROW_H);
        let cell = |ui: &mut egui::Ui, w: f32, layout: egui::Layout, text: egui::RichText| {
            ui.allocate_ui_with_layout(egui::vec2(w, ROW_H), layout, |ui| {
                ui.set_min_size(egui::vec2(w, ROW_H));
                ui.add(egui::Label::new(text).truncate())
            })
            .inner
        };
        let name = cell(ui, name_w, egui::Layout::left_to_right(egui::Align::Center), name);
        cell(ui, columns.photos, egui::Layout::right_to_left(egui::Align::Center), egui::RichText::new(photos).color(dim));
        ui.add_space(GAP);
        color(ui);
        name
    })
    .inner
}

fn color_name(color: Option<ColorLabel>) -> &'static str {
    // (the colour itself: this library's name for it may be the one in question)
    match color {
        Some(ColorLabel::Red) => tr("Red"),
        Some(ColorLabel::Yellow) => tr("Yellow"),
        Some(ColorLabel::Green) => tr("Green"),
        Some(ColorLabel::Blue) => tr("Blue"),
        Some(ColorLabel::Purple) => tr("Purple"),
        None => tr("No label"),
    }
}

fn dot(ui: &mut egui::Ui, color: Option<ColorLabel>) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(DOT_W, DOT_W), egui::Sense::hover());
    match color {
        Some(c) => ui.painter().circle_filled(r.center(), 5.0, crate::theme::label_color(c)),
        None => ui.painter().circle_stroke(r.center(), 4.5, egui::Stroke::new(1.0, Tokens::get(ui.ctx()).text_dim)),
    };
}

fn color_combo(ui: &mut egui::Ui, width: f32, place: usize, color: &mut Option<ColorLabel>) {
    dot(ui, *color);
    let combo = crate::widgets::combo_box(("lightroomLabelColor", place)).selected_text(color_name(*color)).width(width).show_ui(ui, |ui| {
        for c in std::iter::once(None).chain(ColorLabel::ALL.into_iter().map(Some)) {
            ui.horizontal(|ui| {
                dot(ui, c);
                let r = ui.pick_value(color, c, color_name(c));
                crate::widgets::register(ui.ctx(), format!("pick:lightroomLabel-{}", word(c).as_str().unwrap_or("none")), r.rect);
            });
        }
    });
    crate::widgets::register(ui.ctx(), format!("combo:lightroomLabel-{place}"), combo.response.rect);
}

/// What becomes of the names: a label set, this catalog's names, and which of several for a colour.
fn keeping(app: &LccApp, ui: &mut egui::Ui, names: &[FoundLabel], review: &mut Review) {
    let r = ui
        .checkbox(&mut review.use_names, tr("Use these labels for new photos"))
        .on_hover_text(tr("After import, these labels will be the default when assigning a color to a photo."));
    crate::widgets::register(ui.ctx(), "check:lightroomUseNames", r.rect);
    let r = ui
        .checkbox(&mut review.save_set, tr("Save these labels as a label set"))
        .on_hover_text(tr("Create a new color label set. Save existing color labels in another set which you can use later."));
    crate::widgets::register(ui.ctx(), "check:lightroomSaveSet", r.rect);
    let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
    if review.save_set {
        let was = review.in_the_way(app).map(str::to_string);
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.label(egui::RichText::new(tr("Label set name")).color(Tokens::get(ui.ctx()).text_label));
            crate::text_field::TextField::singleline("field:lightroomLabelSet", &mut review.set_name)
                .label(tr("Label set name"))
                .width(ui.available_width().max(120.0))
                .show(ui);
        });
        let now = review.in_the_way(app);
        if now != was.as_deref() {
            // (the yes was to replacing another set)
            review.replace_set = false;
        }
        if let Some(there) = now {
            ui.horizontal_top(|ui| {
                ui.add_space(indent);
                let text = tr_format!("Replace the set “{name}” that is there already", name = there);
                // (in a column of its own a long name wraps)
                let r = ui.vertical(|ui| ui.checkbox(&mut review.replace_set, text)).inner;
                crate::widgets::register(ui.ctx(), "check:lightroomReplaceSet", r.rect);
            });
        }
    }
    if !review.keeps_names() {
        return;
    }
    let several: Vec<(usize, ColorLabel, Vec<&str>)> = ColorLabel::ALL
        .into_iter()
        .enumerate()
        .map(|(i, label)| (i, label, review.names_for(names, label)))
        .filter(|(.., of)| of.len() > 1)
        .collect();
    if several.is_empty() {
        return;
    }
    ui.add(egui::Label::new(tr("Preferred label for new photos:")).wrap())
        .on_hover_text(tr("You have selected multiple labels for one color. Choose one label to use in the future."));
    let color_w = widest_color(ui).max(70.0);
    for (i, label, of) in several {
        let Some(pick) = review.picks.get_mut(i) else { continue };
        let now = pick.as_deref().filter(|p| of.contains(p)).or(of.first().copied()).unwrap_or_default().to_string();
        ui.horizontal(|ui| {
            ui.add_space(indent);
            dot(ui, Some(label));
            ui.allocate_ui_with_layout(egui::vec2(color_w, ROW_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_width(color_w);
                ui.label(color_name(Some(label)));
            });
            let width = ui.available_width().clamp(80.0, 240.0);
            let combo = crate::widgets::combo_box(("lightroomLabelName", i)).selected_text(now.as_str()).width(width).truncate().show_ui(ui, |ui| {
                for name in &of {
                    if ui.pick_label(now == *name, *name).clicked() {
                        *pick = Some((*name).to_string());
                    }
                }
            });
            crate::widgets::register(
                ui.ctx(),
                format!("combo:lightroomLabelName-{}", word(Some(label)).as_str().unwrap_or_default()),
                combo.response.rect,
            );
        });
    }
}
