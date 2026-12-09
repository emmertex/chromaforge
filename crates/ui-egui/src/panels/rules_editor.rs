//! The smart-album rule editor: match all / any / none of a list of rules (field, operator,
//! value), with nested groups. Field and operator lists come from `lcc_catalog::rules`.

use crate::popup_typeahead::PopupItems;
use egui::RichText;
use lcc_catalog::rules::{FIELD_GROUPS, Kind, Problem, TOP_LEVEL_FIELDS, bool_value, field_kind, field_label, ops_for, takes_value};
use lcc_catalog::{Match, Rule, RuleSet};
use serde_json::{Value, json};

use crate::album_picker::{AlbumEntry, AlbumPicker};
use crate::date_picker::{DatePicker, PickedDate};
use crate::theme::Tokens;
use crate::widgets::register;

/// A sensible starting value for `field` / `op`; `today` is the session's clock ([`Env::today`]),
/// which a new date rule starts at.
pub fn default_value(field: &str, op: &str, today: &str) -> Value {
    default_for_kind(field_kind(field), field, op, today)
}

/// [`default_value`] for a field already known to be of `kind` (a field just picked: its kind is
/// read once, for the operators and for the value alike).
fn default_for_kind(kind: Option<Kind>, field: &str, op: &str, today: &str) -> Value {
    match (kind, op) {
        (_, op) if !takes_value(op) => Value::Null,
        (Some(Kind::Date), "inLast" | "notInLast") => json!({"n": 30, "unit": "days"}),
        // this year (the session's clock): a date that means something, not an empty one that
        // matches nothing ("is") or every date ("between")
        (Some(Kind::Date), "between") => {
            let year = this_year(today);
            json!([format!("{year}-01"), format!("{year}-12")])
        }
        (Some(Kind::Date), _) => json!(this_year(today)),
        (Some(Kind::Number), "between") if field == SHUTTER_FIELD => json!(["1/1000", "1/125"]),
        (Some(Kind::Number), _) if field == SHUTTER_FIELD => json!("1/250"),
        (Some(Kind::Number), "between") => json!([0, 0]),
        (Some(Kind::Number), _) => json!(if field == "rating" { 3 } else { 0 }),
        (Some(Kind::Choice(c)), _) => json!(c.first().map_or("", |c| c.0)),
        (Some(Kind::Bool), _) => json!(true),
        // picked from the list
        (Some(Kind::Album), _) => Value::Null,
        _ => json!(""),
    }
}

/// The current year (`2026`) of the session's clock `today` (`YYYY-MM-DD…`); a clock that isn't
/// readable as one (the default [`Env`] has none) falls back to the catalog's, which is the computer's
/// unless a pass set it.
fn this_year(today: &str) -> String {
    let year = |s: &str| s.get(..4).filter(|y| y.bytes().all(|b| b.is_ascii_digit())).map(str::to_string);
    year(today).or_else(|| year(&lcc_catalog::rules::now())).unwrap_or_default()
}

/// A new rule (Rating ≥ 3).
pub fn new_rule() -> Rule {
    Rule::Field { field: "rating".into(), op: "gte".into(), value: json!(3) }
}

fn match_combo(ui: &mut egui::Ui, salt: &str, m: &mut Match) {
    let label = |m: Match| match m {
        Match::All => "all",
        Match::Any => "any",
        Match::None => "none",
    };
    crate::widgets::combo_box(format!("{salt}-match")).width(64.0).selected_text(crate::i18n::tr(label(*m))).show_ui(ui, |ui| {
        for x in [Match::All, Match::Any, Match::None] {
            ui.pick_value(m, x, crate::i18n::tr(label(x)));
        }
    });
}

fn text_value(ui: &mut egui::Ui, v: &mut Value, width: f32, hint: &str, salt: &str) {
    let mut s = match &*v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let widget = format!("field:{salt}");
    let r =
        crate::panels::dialogs::confirm_field(ui, crate::text_field::TextField::singleline(&widget, &mut s).hint(crate::i18n::tr(hint)).width(width))
            .response;
    if r.changed() {
        *v = json!(s);
    }
}

/// How a Number field is edited: the range the spinner drags in, its speed, and whether the value
/// is a whole number (written as an integer, shown with no decimals).
#[derive(Clone, Copy, Debug, PartialEq)]
struct NumberSpec {
    lo: f64,
    hi: f64,
    speed: f64,
    whole: bool,
}

const fn spec(lo: f64, hi: f64, speed: f64, whole: bool) -> NumberSpec {
    NumberSpec { lo, hi, speed, whole }
}

/// What the generic editor is for: the Number fields with no natural range or step of their own
/// (a duration, a size in MB, a focal length, megapixels) and the plug-in number fields.
const GENERIC_NUMBER: NumberSpec = spec(0.0, 100_000.0, 0.5, false);

/// The one Number field written in camera notation (1/250), not with a spinner.
const SHUTTER_FIELD: &str = "shutterSpeed";

/// Per-field range, speed and integrality, from what the catalog stores for the field (`Analysis`,
/// `CullReport`, `QualityScan` in `lcc_catalog::model`). Every Number field of
/// `lcc_catalog::rules::FIELDS` is here, each with a spec of its own or an explicit
/// [`GENERIC_NUMBER`], or is [`SHUTTER_FIELD`] (a test checks), so a new field is a decision, not a
/// silent default; only plug-in number fields fall back to the generic one. A cross-crate home for this (range and
/// integral on `Kind::Number` in `catalog/src/rules.rs`) is recorded as a deferred decision.
const NUMBER_SPECS: &[(&str, NumberSpec)] = &[
    ("rating", spec(0.0, 5.0, 0.05, true)),
    // no natural range or step
    ("duration", GENERIC_NUMBER),
    ("fileSize", GENERIC_NUMBER),
    ("focalLength", GENERIC_NUMBER),
    ("megapixels", GENERIC_NUMBER),
    ("megapixelsUncropped", GENERIC_NUMBER),
    ("iso", spec(0.0, 409_600.0, 10.0, true)),
    ("aperture", spec(0.0, 64.0, 0.05, false)),
    ("exposureBias", spec(-20.0, 20.0, 0.05, false)),
    ("keywordCount", spec(0.0, 1000.0, 0.05, true)),
    ("personCount", spec(0.0, 1000.0, 0.05, true)),
    ("faceCount", spec(0.0, 1000.0, 0.05, true)),
    ("longEdge", spec(0.0, 100_000.0, 10.0, true)),
    ("shortEdge", spec(0.0, 100_000.0, 10.0, true)),
    ("longEdgeUncropped", spec(0.0, 100_000.0, 10.0, true)),
    ("shortEdgeUncropped", spec(0.0, 100_000.0, 10.0, true)),
    ("width", spec(0.0, 100_000.0, 10.0, true)),
    ("height", spec(0.0, 100_000.0, 10.0, true)),
    ("widthUncropped", spec(0.0, 100_000.0, 10.0, true)),
    ("heightUncropped", spec(0.0, 100_000.0, 10.0, true)),
    ("bitsPerChannel", spec(0.0, 64.0, 1.0, true)),
    ("captureMonth", spec(1.0, 12.0, 0.1, true)),
    ("captureDay", spec(1.0, 31.0, 0.1, true)),
    ("processVersion", spec(0.0, 100.0, 0.1, true)),
    // assisted culling: focus 0..100, the clipped share and eyes-open 0..1, aesthetic 1..10,
    // the cull score 0..1, suggested stars 1..5
    ("sharpness", spec(0.0, 100.0, 0.5, false)),
    ("clipped", spec(0.0, 1.0, 0.01, false)),
    ("eyesOpen", spec(0.0, 1.0, 0.01, false)),
    ("aesthetic", spec(1.0, 10.0, 0.05, false)),
    ("cullScore", spec(0.0, 1.0, 0.01, false)),
    ("suggestedStars", spec(1.0, 5.0, 0.05, true)),
    // the cull report's scores and the quality scan's, all 0..100
    ("subjectFocus", spec(0.0, 100.0, 0.5, false)),
    ("eyeFocus", spec(0.0, 100.0, 0.5, false)),
    ("misfireScore", spec(0.0, 100.0, 0.5, false)),
    ("underexposedScore", spec(0.0, 100.0, 0.5, false)),
    ("overexposedScore", spec(0.0, 100.0, 0.5, false)),
    ("documentScore", spec(0.0, 100.0, 0.5, false)),
    ("qualityScore", spec(0.0, 100.0, 0.5, false)),
    ("qualitySharpness", spec(0.0, 100.0, 0.5, false)),
    ("qualityNoise", spec(0.0, 100.0, 0.5, false)),
    ("qualityExposure", spec(0.0, 100.0, 0.5, false)),
    ("qualityCompression", spec(0.0, 100.0, 0.5, false)),
];

fn number_spec(field: &str) -> NumberSpec {
    NUMBER_SPECS.iter().find(|(f, _)| *f == field).map_or(GENERIC_NUMBER, |(_, s)| *s)
}

/// The value a spinner's number is stored as: an integer for a whole-number field (never `4000.5`).
fn number_to_value(n: f64, whole: bool) -> Value {
    if whole { json!(n.round() as i64) } else { json!(n) }
}

fn number_value(ui: &mut egui::Ui, v: &mut Value, field: &str) {
    let mut n = v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0);
    let NumberSpec { lo, hi, speed, whole } = number_spec(field);
    // the range limits dragging; a stored value outside it (a rating of 9 from an agent) is shown
    // as it is, marked by the check, not quietly clamped to something that matches
    let dv = egui::DragValue::new(&mut n).range(lo..=hi).clamp_existing_to_range(false).speed(speed);
    let dv = if whole { dv.fixed_decimals(0) } else { dv.max_decimals(2) };
    if ui.add(dv).changed() {
        *v = number_to_value(n, whole);
    }
}

/// A rule date's calendar ([`DatePicker`]): opens on the date as written (or today), keeps its
/// precision, and writes what is picked as `2026`, `2026-08` or `2026-08-14`. It picks dates, not
/// times: picking a day for "2026-08-14T10:00" leaves "2026-08-14" (a time is typed).
fn date_picker(ui: &mut egui::Ui, v: &mut Value, salt: &str, min: Option<PickedDate>, max: Option<PickedDate>, env: &Env) {
    let mut date = v.as_str().and_then(PickedDate::parse);
    let today = PickedDate::parse(&env.today);
    if DatePicker::new(salt, &mut date).min(min).max(max).today(today).show(ui).changed()
        && let Some(date) = date
    {
        *v = json!(date.iso());
    }
}

/// What the editor shows besides the rules: the problems `RuleSet::check` found in them (each
/// row marks its own) and the albums an Album rule can test.
#[derive(Default)]
pub struct Env {
    pub problems: Vec<Problem>,
    /// Today (`YYYY-MM-DD…`, the session's clock): where a date picker opens when a rule has no date.
    pub today: String,
    /// The albums, smart albums and folders an Album rule picks from, in the sidebar's order
    /// ([`crate::album_picker::entries_from`]); the album being edited and those that would loop
    /// back to it are blocked, with the reason.
    pub albums: Vec<AlbumEntry>,
}

/// An Album rule's value: an album or a smart album, picked from the tree or by typing
/// ([`AlbumPicker`]). The id is read as the catalog reads it (`3`, `"3"`) and written as a number.
fn album_value(ui: &mut egui::Ui, v: &mut Value, salt: &str, env: &Env) {
    let mut chosen = lcc_catalog::rules::album_rule_id(v).map(|a| a.0);
    if AlbumPicker::new(salt, &mut chosen, &env.albums).width(200.0).show(ui).changed()
        && let Some(id) = chosen
    {
        *v = json!(id);
    }
}

/// The value editor for one rule.
fn value_editor(ui: &mut egui::Ui, field: &str, op: &str, v: &mut Value, salt: &str, env: &Env) {
    match (field_kind(field), op) {
        (_, op) if !takes_value(op) => {}
        (Some(Kind::Album), _) => album_value(ui, v, salt, env),
        (Some(Kind::Date), "inLast" | "notInLast") => {
            // shown as stored ({n, unit}, or a plain number of days) and only written when changed:
            // drawing never turns "0 days" into 1 or 20,000 into the spinner's 10,000
            let (stored_n, stored_unit) = match &*v {
                // n as the catalog reads it: a number, or one written as text ("7")
                Value::Object(o) => (
                    o.get("n").and_then(|n| n.as_f64().or_else(|| n.as_str().and_then(|t| t.trim().parse().ok()))),
                    o.get("unit").and_then(Value::as_str).unwrap_or("days").to_string(),
                ),
                Value::Number(n) => (n.as_f64(), "days".to_string()),
                _ => (None, "days".to_string()),
            };
            let mut n = stored_n.unwrap_or(30.0);
            let mut unit = stored_unit.to_lowercase();
            let mut changed =
                ui.add(egui::DragValue::new(&mut n).range(1.0..=10_000.0).clamp_existing_to_range(false).speed(0.2).fixed_decimals(0)).changed();
            crate::widgets::combo_box(format!("{salt}-unit")).width(70.0).selected_text(crate::i18n::tr(&unit)).show_ui(ui, |ui| {
                for u in ["hours", "days", "weeks", "months", "years"] {
                    if ui.pick_label(unit.trim_end_matches('s') == u.trim_end_matches('s'), crate::i18n::tr(u)).clicked() {
                        unit = u.to_string();
                        changed = true;
                    }
                }
            });
            if changed {
                *v = json!({"n": n.round(), "unit": unit});
            }
        }
        (Some(k), "between") => {
            // a value that isn't a pair is shown as the default pair but kept until one is edited,
            // so the check can mark it
            // (a field whose default isn't a pair, a Text one an agent wrote "between" for, gets two
            // empty text values, which the check marks)
            let mut pair = v.as_array().filter(|a| a.len() == 2).cloned().map_or_else(|| default_value(field, op, &env.today), Value::Array);
            if pair.as_array().is_none_or(|a| a.len() != 2) {
                pair = json!(["", ""]);
            }
            let before = pair.clone();
            let Some([lo, hi]) = pair.as_array_mut().map(Vec::as_mut_slice) else { return };
            if field == SHUTTER_FIELD {
                text_value(ui, lo, 60.0, "1/1000", &format!("{salt}-a"));
                ui.label(crate::i18n::tr("and"));
                text_value(ui, hi, 60.0, "1/125", &format!("{salt}-b"));
            } else if k == Kind::Number {
                number_value(ui, lo, field);
                ui.label(crate::i18n::tr("and"));
                number_value(ui, hi, field);
            } else if k == Kind::Date {
                // each date's picker stops at the other one, so the two stay in order
                let (lo_date, hi_date) = (lo.as_str().and_then(PickedDate::parse), hi.as_str().and_then(PickedDate::parse));
                text_value(ui, lo, 86.0, "2026-01-01", &format!("{salt}-a"));
                date_picker(ui, lo, &format!("{salt}-a"), None, hi_date, env);
                ui.label(crate::i18n::tr("and"));
                text_value(ui, hi, 86.0, "2026-12", &format!("{salt}-b"));
                date_picker(ui, hi, &format!("{salt}-b"), lo_date, None, env);
            } else {
                // a field without "between" (the check marks it): its two values, as text
                text_value(ui, lo, 86.0, "", &format!("{salt}-a"));
                ui.label(crate::i18n::tr("and"));
                text_value(ui, hi, 86.0, "", &format!("{salt}-b"));
            }
            if pair != before {
                *v = pair;
            }
        }
        // camera notation: 1/250, 0.5, 2"
        (Some(Kind::Number), _) if field == SHUTTER_FIELD => text_value(ui, v, 70.0, "1/250", salt),
        (Some(Kind::Number), _) => number_value(ui, v, field),
        (Some(Kind::Choice(c)), _) => {
            let cur = v.as_str().unwrap_or("").to_string();
            crate::widgets::combo_box(format!("{salt}-choice")).width(120.0).selected_text(crate::i18n::choice_text(field, &cur)).show_ui(ui, |ui| {
                for (id, _) in c.iter() {
                    if ui.pick_label(cur == *id, crate::i18n::choice_text(field, id)).clicked() {
                        *v = json!(id);
                    }
                }
            });
        }
        (Some(Kind::Bool), _) => {
            // the catalog's reading of the value ("false" is no); one that is neither yes nor no is
            // shown as written and kept until a choice replaces it, so the dialog reports it
            let cur = bool_value(v);
            let text = cur.map_or_else(|| v.to_string(), |b| crate::i18n::bool_text(b).to_string());
            crate::widgets::combo_box(format!("{salt}-bool")).width(60.0).selected_text(text).show_ui(ui, |ui| {
                for b in [true, false] {
                    if ui.pick_label(cur == Some(b), crate::i18n::bool_text(b)).clicked() {
                        *v = json!(b);
                    }
                }
            });
        }
        (Some(Kind::Date), _) => {
            text_value(ui, v, 120.0, "2026-04 or 2026-04-12", salt);
            date_picker(ui, v, salt, None, None, env);
        }
        _ => text_value(ui, v, 140.0, "", salt),
    }
}

/// The field menu of one rule: the top-level fields, then one submenu per field group. Picking a
/// field keeps the operator when the new field has it, else takes the field's first operator.
fn field_menu(ui: &mut egui::Ui, salt: &str, field: &mut String, op: &mut String, value: &mut Value, today: &str) {
    // G19: plug-in metadata fields (`plugin:<id>/<key>`), by their plug-in's and field's names
    #[cfg(not(target_arch = "wasm32"))]
    let plugin_fields = lcc_engine::cmd::plugins::rule_fields();
    #[cfg(target_arch = "wasm32")]
    let plugin_fields: Vec<(String, String)> = Vec::new();
    let label = match plugin_fields.iter().find(|(id, _)| id == field) {
        Some((_, name)) => name.clone(),
        None => field_label(field).unwrap_or(field.as_str()).to_string(),
    };
    let current = field.clone();
    let mut plugin_pick: Option<String> = None;
    let r = crate::widgets::combo_box(format!("{salt}-field")).width(150.0).height(400.0).selected_text(crate::i18n::tr(&label)).show_ui(ui, |ui| {
        let mut pick = None;
        let mut item = |ui: &mut egui::Ui, id: &'static str| {
            let r = ui.pick_label(current == id, crate::i18n::tr(field_label(id).unwrap_or(id)));
            register(ui.ctx(), format!("ruleFieldItem:{id}:{salt}"), r.rect);
            if r.clicked() {
                pick = Some(id);
                ui.close();
            }
        };
        for id in TOP_LEVEL_FIELDS {
            item(ui, id);
        }
        ui.separator();
        // submenu rows look like the items above them; the one holding the current field stands out
        // (a transparent frame, not none: a frameless button drops its padding and hover fill; the
        // list's style already drops the resting border)
        ui.visuals_mut().widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
        for (group, ids) in FIELD_GROUPS {
            let text = RichText::new(crate::i18n::tr(group));
            let text = if ids.contains(&current.as_str()) { text.strong() } else { text };
            let r = crate::widgets::menu_button(ui, text, |ui| {
                for id in *ids {
                    item(ui, id);
                }
            });
            register(ui.ctx(), format!("ruleFieldGroup:{group}:{salt}"), r.response.rect);
        }
        if !plugin_fields.is_empty() {
            let text = RichText::new(crate::i18n::tr("Plug-in Fields"));
            let text = if lcc_catalog::rules::plugin_field(&current).is_some() { text.strong() } else { text };
            let r = crate::widgets::menu_button(ui, text, |ui| {
                for (id, name) in &plugin_fields {
                    let r = ui.pick_label(current == *id, name);
                    register(ui.ctx(), format!("ruleFieldItem:{id}:{salt}"), r.rect);
                    if r.clicked() {
                        plugin_pick = Some(id.clone());
                        ui.close();
                    }
                }
            });
            register(ui.ctx(), format!("ruleFieldGroup:Plug-in Fields:{salt}"), r.response.rect);
        }
        pick
    });
    register(ui.ctx(), format!("ruleField:{salt}"), r.response.rect);
    // one path for a core field and a plug-in's: the kind is `field_kind`'s either way (a plug-in's
    // number field is a Number, its others Text)
    let picked = match (plugin_pick, r.inner) {
        (Some(id), _) => id,
        (None, Some(Some(id))) => id.to_string(),
        _ => return,
    };
    retarget(field, op, value, &picked, field_kind(&picked).unwrap_or(Kind::Text), today);
}

/// A rule's field becomes `id` (of kind `kind`): the operator stays when the new field has it, else
/// it is the field's first operator, and the value starts at the new default. The same field again
/// changes nothing.
fn retarget(field: &mut String, op: &mut String, value: &mut Value, id: &str, kind: Kind, today: &str) {
    if field == id {
        return;
    }
    *field = id.to_string();
    let ops = ops_for(kind);
    if !ops.iter().any(|o| o.0 == op.as_str()) {
        *op = ops.first().map_or("is", |o| o.0).to_string();
    }
    *value = default_for_kind(Some(kind), field, op, today);
}

/// How wide `ui.small_button(text)` is: its text and the button's padding.
fn small_button_width(ui: &egui::Ui, text: &str) -> f32 {
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button);
    galley.size().x + 2.0 * ui.spacing().button_padding.x
}

/// A rule's problem, shown under it in the caution colour (`ruleProblem:<salt>` for tests and
/// agents).
fn problem_note(ui: &mut egui::Ui, problem: Option<&Problem>, salt: &str) {
    let Some(p) = problem else { return };
    let t = Tokens::get(ui.ctx());
    let r = ui.label(RichText::new(format!("⚠ {}", crate::i18n::problem_text(p))).color(t.caution).small());
    register(ui.ctx(), format!("ruleProblem:{salt}"), r.rect);
}

/// Where the moved row landed: its handle takes the keyboard focus on the next frame.
const MOVE_FOCUS: &str = "rule-move-focus";

/// A row's move handle: focus it (Tab or a click) and ↑ ↓ move the row, ← takes it out of its group,
/// → into the group next to it (`super::rules_move`). Records the key in `pending` for [`finish_frame`].
fn move_handle(ui: &mut egui::Ui, salt: &str, here: &[usize], pending: &mut Pending) {
    use super::rules_move::Dir;
    let ctx = ui.ctx().clone();
    let handle = ui.small_button("↕").on_hover_text(crate::i18n::tr("Move this row: ↑ ↓ reorder, ← out of the group, → into the group next to it"));
    register(&ctx, format!("button:ruleMove-{salt}"), handle.rect);
    if ctx.data(|d| d.get_temp::<Vec<usize>>(egui::Id::new(MOVE_FOCUS))).is_some_and(|p| p == here) {
        ctx.data_mut(|d| d.remove::<Vec<usize>>(egui::Id::new(MOVE_FOCUS)));
        handle.request_focus();
    }
    if handle.clicked() {
        handle.request_focus();
    }
    if handle.has_focus() {
        // the arrows are this handle's while it has the focus, not focus navigation's
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(handle.id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() })
        });
        let dir = ui.input_mut(|i| {
            [(egui::Key::ArrowUp, Dir::Up), (egui::Key::ArrowDown, Dir::Down), (egui::Key::ArrowLeft, Dir::Out), (egui::Key::ArrowRight, Dir::In)]
                .into_iter()
                .find(|(k, _)| i.consume_key(egui::Modifiers::NONE, *k))
                .map(|(_, d)| d)
        });
        if let Some(dir) = dir {
            pending.moved = Some((here.to_vec(), dir));
        }
    }
}

/// Apply the move recorded this frame to the whole rule set; a refused or pointless one changes nothing.
/// Returns where the row landed.
pub fn apply_move(rs: &mut RuleSet, from: &[usize], dir: super::rules_move::Dir) -> Option<Vec<usize>> {
    use super::rules_move::{key_dest, move_node};
    let dest = key_dest(rs, from, dir)?;
    // (`move_node` judges the move itself: a refused or pointless one is `None`)
    move_node(rs, from, &dest)
}

/// What one frame of the editor asks of the whole rule set, besides the edits each list applies to
/// itself as it is drawn.
#[derive(Default)]
struct Pending {
    /// The arrow key pressed on a row's move handle, and that row's path.
    moved: Option<(Vec<usize>, super::rules_move::Dir)>,
    /// A list was reshaped this frame (a row removed or added): every path and index recorded
    /// earlier in the frame names rows as they were before, so none is applied any more.
    reshaped: bool,
}

/// Whether a list at `depth` (the top list is 0) may hold a group: the mover's limit
/// ([`MAX_GROUP_DEPTH`](super::rules_move::MAX_GROUP_DEPTH)), which is what refuses a deeper one.
fn group_allowed(depth: usize) -> bool {
    depth < super::rules_move::MAX_GROUP_DEPTH
}

/// A new rule for the "+" of a row in a list at `depth`: a group when `alt` is held and a group may
/// go there, else a rule.
fn new_row(depth: usize, alt: bool) -> Rule {
    if alt && group_allowed(depth) { Rule::Group { group: RuleSet { mode: Match::Any, rules: vec![new_rule()] } } } else { new_rule() }
}

/// Apply the row removal or insertion a list recorded while it was drawn; at most one, the removal
/// first, and an index that no longer names a row (a removal past the end) changes nothing. Whether
/// the list was reshaped.
fn apply_list_edits(rs: &mut RuleSet, remove: Option<usize>, insert: Option<(usize, Rule)>) -> bool {
    if let Some(i) = remove
        && i < rs.rules.len()
    {
        rs.rules.remove(i);
        return true;
    }
    if let Some((i, r)) = insert {
        rs.rules.insert(i.min(rs.rules.len()), r);
        return true;
    }
    false
}

/// The end of a frame at the top list: the arrow-key move recorded in it applies unless the frame
/// also reshaped a list (a click on a row's "−" or "+" in the same frame), whose indices the move's
/// path would then read wrongly; it is dropped, and the key pressed again. Returns where the row landed.
fn finish_frame(rs: &mut RuleSet, pending: Pending) -> Option<Vec<usize>> {
    let (from, dir) = pending.moved?;
    if pending.reshaped {
        return None;
    }
    apply_move(rs, &from, dir)
}

/// Edit `rs` in place; `salt` keeps widget ids apart between groups, `path` is where `rs` sits
/// (empty at the top) so each row finds its own problem in `env`.
pub fn edit(ui: &mut egui::Ui, rs: &mut RuleSet, salt: &str, depth: usize, path: &[usize], env: &Env) {
    let mut pending = Pending::default();
    edit_list(ui, rs, salt, depth, path, env, &mut pending);
    if depth == 0
        && let Some(at) = finish_frame(rs, pending)
    {
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new(MOVE_FOCUS), at));
        ui.ctx().request_repaint();
    }
}

fn edit_list(ui: &mut egui::Ui, rs: &mut RuleSet, salt: &str, depth: usize, path: &[usize], env: &Env, pending: &mut Pending) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::i18n::tr("Match")).color(t.text_label));
        match_combo(ui, salt, &mut rs.mode);
        ui.label(RichText::new(crate::i18n::tr("of the following rules:")).color(t.text_label));
    });
    let mut remove = None;
    let mut insert: Option<(usize, Rule)> = None;
    for (i, rule) in rs.rules.iter_mut().enumerate() {
        let rsalt = format!("{salt}-{i}");
        let here: Vec<usize> = path.iter().copied().chain([i]).collect();
        let problem = env.problems.iter().find(|p| p.path == here);
        match rule {
            Rule::Group { group } => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        move_handle(ui, &rsalt, &here, pending);
                        if ui.small_button("−").on_hover_text(crate::i18n::tr("Remove this group")).clicked() {
                            remove = Some(i);
                        }
                        ui.vertical(|ui| edit_list(ui, group, &rsalt, depth + 1, &here, env, pending));
                    });
                    problem_note(ui, problem, &rsalt);
                });
            }
            Rule::Field { field, op, value } => {
                ui.horizontal(|ui| {
                    move_handle(ui, &rsalt, &here, pending);
                    field_menu(ui, &rsalt, field, op, value, &env.today);
                    let kind = field_kind(field).unwrap_or(Kind::Text);
                    let op_label = ops_for(kind).iter().find(|o| o.0 == op.as_str()).map_or(op.as_str(), |o| o.1).to_string();
                    crate::widgets::combo_box(format!("{rsalt}-op")).width(110.0).selected_text(crate::i18n::tr(&op_label)).show_ui(ui, |ui| {
                        for (id, l) in ops_for(kind) {
                            if ui.pick_label(op == id, crate::i18n::tr(l)).clicked() && op != id {
                                let was_special = matches!(op.as_str(), "between" | "inLast" | "notInLast") || !takes_value(op);
                                *op = id.to_string();
                                if was_special || matches!(*id, "between" | "inLast" | "notInLast") || !takes_value(id) {
                                    *value = default_value(field, op, &env.today);
                                }
                            }
                        }
                    });
                    value_editor(ui, field, op, value, &rsalt, env);
                    // − and + at the end of the row, after the value however long it is: a
                    // right-to-left layout put them over the value when the row had no room left
                    // (#2353), and the dialog widens to the row instead
                    let buttons = small_button_width(ui, "−") + ui.spacing().item_spacing.x + small_button_width(ui, "+");
                    ui.add_space((ui.available_width() - buttons).max(0.0));
                    let del = ui.small_button("−").on_hover_text(crate::i18n::tr("Remove this rule"));
                    register(ui.ctx(), format!("button:ruleRemove-{rsalt}"), del.rect);
                    if del.clicked() {
                        remove = Some(i);
                    }
                    let add = ui.small_button("+").on_hover_text(crate::i18n::tr("Add a rule (⌥-click: a group)"));
                    register(ui.ctx(), format!("button:ruleAdd-{rsalt}"), add.rect);
                    if add.clicked() {
                        insert = Some((i + 1, new_row(depth, ui.input(|i| i.modifiers.alt))));
                    }
                });
                problem_note(ui, problem, &rsalt);
            }
        }
    }
    pending.reshaped |= apply_list_edits(rs, remove, insert);
    if rs.rules.is_empty() || depth == 0 {
        ui.horizontal(|ui| {
            let add = ui.small_button(crate::i18n::tr("+ Rule"));
            register(ui.ctx(), format!("button:ruleAddEnd-{salt}"), add.rect);
            if add.clicked() {
                rs.rules.push(new_rule());
                pending.reshaped = true;
            }
            if group_allowed(depth) {
                let add = ui.small_button(crate::i18n::tr("+ Group"));
                register(ui.ctx(), format!("button:ruleAddGroupEnd-{salt}"), add.rect);
                if add.clicked() {
                    rs.rules.push(new_row(depth, true));
                    pending.reshaped = true;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::rules_move::{Dir, MAX_GROUP_DEPTH};
    use super::*;
    use lcc_catalog::rules::FIELDS;
    use lcc_catalog::{Catalog, Photo, PhotoId, Source};

    const TODAY: &str = "2026-10-09T12:00:00";

    /// Every field × operator starts with a known operator and a value of the right shape: none for
    /// the empty tests, a pair for "between", one of the choices, a number for number fields (a
    /// real time in camera notation for shutter speed); and evaluating it never panics.
    #[test]
    fn default_values_make_valid_rules() {
        let cat = Catalog::new();
        let p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-10-01T00:00:00");
        for (field, _, kind) in FIELDS {
            for (op, _) in ops_for(*kind) {
                let rs = RuleSet {
                    mode: Match::All,
                    rules: vec![Rule::Field { field: field.to_string(), op: op.to_string(), value: default_value(field, op, TODAY) }],
                };
                // only a text rule (nothing to look for yet) and Album (no album picked yet) wait for
                // input; every other default is a rule that means something
                let problems = rs.check(&cat);
                let waits = matches!(kind, Kind::Text | Kind::Keywords) || *field == "album";
                assert!(problems.is_empty() || waits && takes_value(op), "{field} {op}: {problems:?}");
                let _ = rs.matches(&p, &cat);
                let v = default_value(field, op, TODAY);
                let one = |v: &Value| match kind {
                    Kind::Choice(c) => v.as_str().is_some_and(|s| c.iter().any(|c| c.0 == s)),
                    Kind::Number if *field == "shutterSpeed" => v.as_str().and_then(lcc_catalog::parse_shutter_seconds).is_some(),
                    Kind::Number => v.is_number(),
                    Kind::Bool => v.is_boolean(),
                    Kind::Album => v.is_null(),
                    Kind::Text | Kind::Keywords | Kind::Date => v.is_string(),
                };
                match *op {
                    op if !takes_value(op) => assert!(v.is_null(), "{field} {op}: {v}"),
                    "between" => assert!(v.as_array().is_some_and(|a| a.len() == 2 && a.iter().all(one)), "{field} {op}: {v}"),
                    "inLast" | "notInLast" => assert!(v["n"].is_number(), "{field} {op}: {v}"),
                    _ => assert!(one(&v), "{field} {op}: {v}"),
                }
            }
        }
        // a new date rule starts at this year, not at "" (and a between doesn't match every date)
        assert_eq!(default_value("captureDate", "is", TODAY), json!("2026"));
        assert_eq!(default_value("captureDate", "between", TODAY), json!(["2026-01", "2026-12"]));
        assert_eq!(default_value("shutterSpeed", "gte", TODAY), json!("1/250"));
        assert_eq!(default_value("shutterSpeed", "between", TODAY), json!(["1/1000", "1/125"]));
        // the values a new rule starts at, not just their shape
        assert_eq!(default_value("rating", "gte", TODAY), json!(3));
        assert_eq!(default_value("rating", "between", TODAY), json!([0, 0]));
        assert_eq!(default_value("iso", "gte", TODAY), json!(0));
    }

    /// A new date rule starts at the year of the session clock the editor was given (`Env::today`),
    /// not the computer's and not a hard-coded one; with no session clock it is the catalog's.
    #[test]
    fn the_year_a_new_date_rule_starts_at_is_the_session_clocks() {
        lcc_catalog::rules::set_now(Some("2031-03-04T00:00:00".into()));
        assert_eq!(default_value("captureDate", "is", "2044-01-01T00:00:00"), json!("2044"), "the session's clock wins over the catalog's");
        assert_eq!(default_value("captureDate", "is", ""), json!("2031"), "no session clock: the catalog's");
        assert_eq!(default_value("captureDate", "is", "20"), json!("2031"), "too short to hold a year");
        assert_eq!(default_value("captureDate", "is", "abcd-01"), json!("2031"), "not a year");
        assert_eq!(default_value("captureDate", "between", "2044-05-05"), json!(["2044-01", "2044-12"]));
        lcc_catalog::rules::set_now(None);
    }

    /// Every Number field of the catalog has an editor decision: a spec in [`NUMBER_SPECS`] (an
    /// explicit [`GENERIC_NUMBER`] where no range is intended) or camera notation. A field added to
    /// `FIELDS` without one fails here instead of silently getting 0..100000 with decimals; an entry
    /// for a field that is gone, or that is not a Number, fails too.
    #[test]
    fn every_number_field_has_an_editor_spec() {
        let numbers: Vec<&str> = FIELDS.iter().filter(|f| f.2 == Kind::Number).map(|f| f.0).collect();
        // (every spec below is one of these fields, so the enumeration found at least as many as the table holds)
        assert!(!numbers.is_empty() && numbers.len() >= NUMBER_SPECS.len(), "the enumeration found only {} Number fields", numbers.len());
        for f in &numbers {
            let listed = NUMBER_SPECS.iter().filter(|(n, _)| n == f).count();
            if *f == SHUTTER_FIELD {
                assert_eq!(listed, 0, "{f} is written in camera notation, not with a spinner");
            } else {
                assert_eq!(listed, 1, "Number field {f} needs exactly one entry in NUMBER_SPECS (GENERIC_NUMBER if no range is intended)");
            }
        }
        for (name, s) in NUMBER_SPECS {
            assert!(numbers.contains(name), "NUMBER_SPECS lists {name}, which is not a Number field of the catalog");
            assert!(s.lo < s.hi && s.speed > 0.0, "{name}: {s:?}");
        }
        // a plug-in number field (not in the table) edits as the generic one
        assert_eq!(number_spec("plugin:com.ex/rank"), GENERIC_NUMBER);
    }

    /// The fields #94 found wrong: whole-number fields are whole (written as integers, never 4000.5)
    /// and the scores' ranges are their own, not 0..100000.
    #[test]
    fn whole_number_fields_are_whole_and_scores_have_their_own_range() {
        for f in
            ["width", "height", "widthUncropped", "heightUncropped", "faceCount", "captureMonth", "captureDay", "processVersion", "rating", "iso"]
        {
            assert!(number_spec(f).whole, "{f} holds whole numbers");
        }
        for f in ["aperture", "exposureBias", "duration", "fileSize", "focalLength", "sharpness", "clipped", "cullScore"] {
            assert!(!number_spec(f).whole, "{f} is fractional");
        }
        // (properties of the ranges, not the table's own numbers: none of these is the generic 0..100000 any more, a whole
        // field has whole bounds, and a calendar or star field offers no value its calendar or stars can't have)
        for f in ["rating", "iso", "aperture", "exposureBias", "captureMonth", "captureDay", "cullScore"] {
            assert_ne!(number_spec(f), GENERIC_NUMBER, "{f} has a range of its own");
        }
        for f in ["width", "height", "faceCount", "captureMonth", "captureDay", "processVersion", "rating", "iso"] {
            let s = number_spec(f);
            assert!(s.lo.fract() == 0.0 && s.hi.fract() == 0.0, "{f}: a whole field's bounds are whole: {s:?}");
        }
        let (rating, month, day, score, bias) =
            (number_spec("rating"), number_spec("captureMonth"), number_spec("captureDay"), number_spec("cullScore"), number_spec("exposureBias"));
        assert!(rating.lo >= 0.0 && rating.hi <= 5.0, "stars run 0..5 at most: {rating:?}");
        assert!(month.lo >= 1.0 && month.hi <= 12.0 && day.lo >= 1.0 && day.hi <= 31.0, "{month:?} {day:?}");
        assert!(score.lo >= 0.0 && score.hi <= 1.0, "a score is a fraction: {score:?}");
        assert!(bias.lo < 0.0 && bias.hi > 0.0, "an exposure bias goes both ways: {bias:?}");
        assert!(number_spec("cullScore").speed < 0.5, "a 0..1 score doesn't drag in steps of 0.5");
        assert_eq!(number_to_value(4000.4, true), json!(4000));
        assert!(number_to_value(4000.4, true).is_i64(), "a whole field is stored as an integer");
        assert_eq!(number_to_value(0.25, false), json!(0.25));
    }

    /// One frame of `f` in a bare egui context; the automation ids it registered.
    fn frame(mut f: impl FnMut(&mut egui::Ui)) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| f(ui));
        out.textures_delta.clear();
        ctx.data(|d| d.get_temp::<crate::widgets::Registry>(egui::Id::new("lc-registry")))
            .map(|r| r.0.into_iter().map(|(id, _)| id).collect())
            .unwrap_or_default()
    }

    /// A value stored outside the field's range (a rating of 9 from an agent), a "0 days", and an
    /// "in the last" of 20,000 are drawn as they are: drawing alone writes nothing back.
    #[test]
    fn drawing_never_rewrites_a_stored_value() {
        let mut rating = json!(9);
        let mut iso = json!(1_000_000);
        let mut width = json!(4000.5);
        let mut last = json!({"n": 0, "unit": "days"});
        let mut big = json!({"n": 20_000, "unit": "Weeks"});
        let env = Env::default();
        frame(|ui| {
            number_value(ui, &mut rating, "rating");
            number_value(ui, &mut iso, "iso");
            number_value(ui, &mut width, "width");
            value_editor(ui, "captureDate", "inLast", &mut last, "a", &env);
            value_editor(ui, "captureDate", "inLast", &mut big, "b", &env);
        });
        assert_eq!(rating, json!(9));
        assert_eq!(iso, json!(1_000_000));
        assert_eq!(width, json!(4000.5));
        assert_eq!(last, json!({"n": 0, "unit": "days"}), "0 days is not turned into 1");
        assert_eq!(big, json!({"n": 20_000, "unit": "Weeks"}), "20,000 is not turned into the spinner's 10,000");
    }

    /// "between" on a field whose default isn't a pair (an agent wrote it for a Text field, or a
    /// stored value isn't a pair) still shows two value editors, and drawing keeps what was stored.
    #[test]
    fn between_on_a_field_without_a_pair_default_shows_two_values() {
        let env = Env::default();
        for (field, stored) in [("title", json!("x")), ("title", json!(["only one"])), ("flag", json!(null)), ("virtualCopy", json!(true))] {
            let mut v = stored.clone();
            let ids = frame(|ui| value_editor(ui, field, "between", &mut v, "t", &env));
            assert!(ids.iter().any(|i| i == "field:t-a") && ids.iter().any(|i| i == "field:t-b"), "{field} {stored}: shows {ids:?}");
            assert_eq!(v, stored, "{field}: drawing keeps the stored value until it is edited");
        }
    }

    /// Picking a field that is a Number (a plug-in's numeric field, which `field_kind` reports as
    /// one) from a text rule takes the Number operators: "contains" is not one, so the operator
    /// becomes the first Number one and the value a number, not a text operator on a number field.
    #[test]
    fn picking_a_number_field_from_a_text_rule_takes_number_operators() {
        let (mut field, mut op, mut value) = ("title".to_string(), "contains".to_string(), json!("abc"));
        retarget(&mut field, &mut op, &mut value, "plugin:com.ex.num/rank", Kind::Number, TODAY);
        assert_eq!(field, "plugin:com.ex.num/rank");
        assert!(ops_for(Kind::Number).iter().any(|o| o.0 == op), "{op} is a Number operator");
        assert_eq!(op, "is");
        assert!(value.is_number(), "{value}");
        // an operator both kinds have is kept
        let (mut field, mut op, mut value) = ("title".to_string(), "is".to_string(), json!("abc"));
        retarget(&mut field, &mut op, &mut value, "iso", Kind::Number, TODAY);
        assert_eq!((op.as_str(), field.as_str()), ("is", "iso"));
        // the same field again changes nothing
        let mut op = "gte".to_string();
        let mut value = json!(7);
        let mut field = "iso".to_string();
        retarget(&mut field, &mut op, &mut value, "iso", Kind::Number, TODAY);
        assert_eq!((op.as_str(), value), ("gte", json!(7)));
        // and a plug-in field that is not a Number stays a Text one
        let (mut field, mut op, mut value) = ("iso".to_string(), "gte".to_string(), json!(100));
        retarget(&mut field, &mut op, &mut value, "plugin:com.ex.txt/note", Kind::Text, TODAY);
        assert_eq!(op, "contains");
        assert_eq!(value, json!(""));
    }

    fn rules(n: usize) -> RuleSet {
        RuleSet {
            mode: Match::All,
            rules: (0..n as i64).map(|v| Rule::Field { field: "rating".into(), op: "gte".into(), value: json!(v) }).collect(),
        }
    }

    fn values(rs: &RuleSet) -> Vec<i64> {
        rs.rules
            .iter()
            .map(|r| match r {
                Rule::Field { value, .. } => value.as_i64().unwrap_or(-1),
                Rule::Group { .. } => -9,
            })
            .collect()
    }

    /// A removal or insertion index that no longer names a row (the list shrank since it was
    /// recorded) never panics and never removes another row; one structural edit per list.
    #[test]
    fn a_stale_remove_or_insert_index_changes_nothing_and_never_panics() {
        for len in 0..3 {
            for i in [len, len + 1, 7, usize::MAX] {
                let mut rs = rules(len);
                let before = rs.clone();
                assert!(!apply_list_edits(&mut rs, Some(i), None), "len {len}, remove {i}");
                assert_eq!(rs, before, "len {len}, remove {i}");
            }
        }
        // the last valid index is removed, the first one past it is not
        let mut rs = rules(3);
        assert!(apply_list_edits(&mut rs, Some(2), None));
        assert_eq!(values(&rs), vec![0, 1]);
        // an insert past the end lands at the end
        let mut rs = rules(2);
        assert!(apply_list_edits(&mut rs, None, Some((usize::MAX, new_rule()))));
        assert_eq!(rs.rules.len(), 3);
        // a removal and an insertion in one frame: only the removal applies
        let mut rs = rules(3);
        assert!(apply_list_edits(&mut rs, Some(0), Some((1, new_rule()))));
        assert_eq!(values(&rs), vec![1, 2]);
        // an out-of-range removal does not stop the insertion beside it
        let mut rs = rules(1);
        assert!(apply_list_edits(&mut rs, Some(5), Some((1, new_rule()))));
        assert_eq!(rs.rules.len(), 2);
    }

    /// The arrow-key move and a removal in one frame: the move is dropped (its path was read before
    /// the list changed), whatever the path, and nothing panics.
    #[test]
    fn a_move_in_a_frame_that_reshaped_a_list_is_dropped() {
        let mut rs = rules(3);
        let moved = finish_frame(&mut rs, Pending { moved: Some((vec![0], Dir::Down)), reshaped: false });
        assert_eq!(moved, Some(vec![1]), "the row is now second");
        assert_eq!(values(&rs), vec![1, 0, 2]);
        let mut rs = rules(3);
        assert_eq!(finish_frame(&mut rs, Pending { moved: Some((vec![0], Dir::Down)), reshaped: true }), None);
        assert_eq!(values(&rs), vec![0, 1, 2]);
        assert_eq!(finish_frame(&mut rs, Pending { moved: None, reshaped: false }), None);
        // hostile paths: no panic, no change
        for from in [vec![], vec![9], vec![0, 0], vec![usize::MAX], vec![0, usize::MAX, 3]] {
            for dir in [Dir::Up, Dir::Down, Dir::In, Dir::Out] {
                let mut rs = rules(3);
                let before = rs.clone();
                assert_eq!(finish_frame(&mut rs, Pending { moved: Some((from.clone(), dir)), reshaped: false }), None, "{from:?} {dir:?}");
                assert_eq!(rs, before);
            }
        }
    }

    /// A group is offered where the mover accepts one: in a list at depth `MAX_GROUP_DEPTH - 1`, the
    /// "+ Group" button and an ⌥-click on "+" make one; at `MAX_GROUP_DEPTH` neither does (the editor
    /// and the mover share the one constant).
    #[test]
    fn a_group_is_offered_only_below_the_depth_the_mover_allows() {
        for depth in 0..=MAX_GROUP_DEPTH + 1 {
            let offered = depth < MAX_GROUP_DEPTH;
            assert_eq!(group_allowed(depth), offered, "depth {depth}");
            assert!(matches!(new_row(depth, true), Rule::Group { .. }) == offered, "⌥-click at depth {depth}");
            assert!(matches!(new_row(depth, false), Rule::Field { .. }), "a plain click at depth {depth}");
            // drawn: an empty list at that depth has "+ Rule" always and "+ Group" only when offered
            let env = Env::default();
            let ids = frame(|ui| {
                let mut rs = RuleSet::default();
                edit(ui, &mut rs, "g", depth, &[], &env);
            });
            assert!(ids.iter().any(|i| i == "button:ruleAddEnd-g"), "depth {depth}: {ids:?}");
            assert_eq!(ids.iter().any(|i| i == "button:ruleAddGroupEnd-g"), offered, "depth {depth}: {ids:?}");
        }
        // and the mover agrees list by list: a group (one list tall) dropped at the end of a list at
        // `depth` is accepted exactly where the editor offers one
        use super::super::rules_move::{Refusal, Verdict, judge};
        fn nest(levels: usize) -> Rule {
            if levels == 0 { new_rule() } else { Rule::Group { group: RuleSet { mode: Match::Any, rules: vec![nest(levels - 1)] } } }
        }
        for depth in 0..=MAX_GROUP_DEPTH + 1 {
            // [group to move, chain of `depth` groups whose innermost list (at `depth`) holds one rule]
            let rs = RuleSet { mode: Match::All, rules: vec![nest(1), nest(depth)] };
            let dest: Vec<usize> = if depth == 0 { vec![2] } else { [1].into_iter().chain(std::iter::repeat_n(0, depth - 1)).chain([1]).collect() };
            let verdict = judge(&rs, &[0], &dest);
            if group_allowed(depth) {
                assert_eq!(verdict, Verdict::Moves, "depth {depth}");
            } else {
                assert_eq!(verdict, Verdict::Refused(Refusal::TooDeep), "depth {depth}");
            }
        }
    }
}
