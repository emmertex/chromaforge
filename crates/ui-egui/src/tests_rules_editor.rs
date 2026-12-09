//! The smart-album rule editor's layout: a rule's + and − never cover its value (#2353), so both
//! calendars of a "between" can be clicked (#2352), and hovering an item of the field menu doesn't
//! make it wrap (#2354).

use std::time::Duration;

use lcc_catalog::rules::{FIELD_GROUPS, TOP_LEVEL_FIELDS};
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The rule editor holding `rules`, opened after a narrower dialog: the dialogs share one window,
/// which keeps the width the last one left it at.
fn editor(rules: serde_json::Value) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "dialog.newSmartAlbum", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h.app.ui.dialog = None;
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "dialog.smartAlbum", "params": {"name": "Dates"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let Some(crate::state::Dialog::SmartRules { rules: r, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    *r = serde_json::from_value(json!({"rules": rules})).unwrap();
    h.settle(SETTLE);
    h
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn request(h: &mut Headless, method: &str, id: &str) {
    let r = h.request(method, json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{method} {id}: {r}");
    h.settle(SETTLE);
}

fn rule_count(h: &Headless) -> usize {
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    rules.rules.len()
}

/// A "between" on a date is the longest rule: its + and − follow its second date and calendar
/// instead of being drawn over them, the dialog widens to hold it, and every row's buttons stay
/// lined up at the right.
#[test]
fn add_and_remove_never_cover_a_between_dates_rule_and_its_end_calendar_opens() {
    let mut h = editor(json!([
        {"field": "captureDate", "op": "between", "value": ["2026-02-01", "2026-02-28"]},
        {"field": "rating", "op": "gte", "value": 3},
    ]));
    let dialog = rect(&h, "dialog:window");
    for b in ["button:ruleAdd-rules-0", "button:ruleRemove-rules-0"] {
        let b_rect = rect(&h, b);
        assert!(dialog.contains_rect(b_rect), "{b} {b_rect:?} is outside the dialog {dialog:?}");
        for v in ["field:rules-0-a", "datePicker:rules-0-a", "field:rules-0-b", "datePicker:rules-0-b"] {
            let v_rect = rect(&h, v);
            assert!(dialog.contains_rect(v_rect), "{v} {v_rect:?} is outside the dialog {dialog:?}");
            assert!(!b_rect.intersects(v_rect), "{b} {b_rect:?} covers {v} {v_rect:?}");
        }
    }
    let (long, short) = (rect(&h, "button:ruleAdd-rules-0"), rect(&h, "button:ruleAdd-rules-1"));
    assert!((long.right() - short.right()).abs() < 0.5, "the rows' + don't line up: {long:?} vs {short:?}");
    // the end date's calendar opens when clicked; the click doesn't land on the + that used to cover it (and add a rule)
    request(&mut h, "ui.clickWidget", "datePicker:rules-0-b");
    assert!(
        h.app.widgets.iter().any(|(w, _)| w.starts_with("datePickerCell:2026-02") && w.ends_with(":rules-0-b")),
        "the end date's calendar opened on its month"
    );
    assert_eq!(rule_count(&h), 2, "no rule was added");
}

/// Hovering any field in the field menu, top-level or in a group's submenu, keeps it the size it
/// was: a hovered item used to need 2 points more, so the longest name of a submenu sized to it
/// (Date ▸ Capture Date, Keywords & People ▸ Keyword Count) wrapped onto a second line and the
/// menu jumped.
#[test]
fn hovering_a_field_keeps_its_size() {
    let mut h = editor(json!([{"field": "rating", "op": "gte", "value": 3}]));
    request(&mut h, "ui.clickWidget", "ruleField:rules-0");
    let hover = |h: &mut Headless, id: &str| {
        let item = format!("ruleFieldItem:{id}:rules-0");
        let before = rect(h, &item);
        request(h, "ui.hoverWidget", &item);
        let after = rect(h, &item);
        assert_eq!(after.size(), before.size(), "{id} changed size when hovered: {before:?} → {after:?}");
    };
    for id in TOP_LEVEL_FIELDS {
        hover(&mut h, id);
    }
    for (group, ids) in FIELD_GROUPS {
        request(&mut h, "ui.hoverWidget", &format!("ruleFieldGroup:{group}:rules-0"));
        for id in *ids {
            hover(&mut h, id);
        }
    }
}

/// A rule's move handle takes the keyboard: ↓ moves the row down one place and the handle keeps the
/// focus, so the next ↓ moves it again; a refused move changes nothing.
#[test]
fn arrow_keys_reorder_rules_from_the_move_handle() {
    let mut h = editor(json!([
        {"field": "rating", "op": "gte", "value": 1},
        {"field": "rating", "op": "gte", "value": 2},
        {"field": "rating", "op": "gte", "value": 3},
    ]));
    let order = |h: &Headless| -> Vec<i64> {
        let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
        rules
            .rules
            .iter()
            .filter_map(|r| match r {
                lcc_catalog::Rule::Field { value, .. } => value.as_i64(),
                lcc_catalog::Rule::Group { .. } => None,
            })
            .collect()
    };
    request(&mut h, "ui.clickWidget", "button:ruleMove-rules-0");
    for _ in 0..2 {
        let r = h.request("ui.key", json!({"key": "down"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert_eq!(order(&h), vec![2, 3, 1], "two presses moved the first rule to the end");
    h.request("ui.key", json!({"key": "down"}), T);
    h.settle(SETTLE);
    assert_eq!(order(&h), vec![2, 3, 1], "the last rule has nowhere further down");
}

/// The keyboard in the field menu: ↓ walks its rows and the submenu rows among them without ever
/// leaving the menu, → opens the highlighted submenu with the highlight on its first row, ← closes
/// only that submenu, and Enter on a row of the submenu chooses it and closes the whole menu.
#[test]
fn the_arrows_walk_the_field_menu_and_its_submenus() {
    let mut h = editor(json!([{"field": "rating", "op": "gte", "value": 3}]));
    let key = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k}), T);
        assert_eq!(r["ok"], true, "{k}: {r}");
        h.step();
        h.step();
    };
    let shown = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    let (group, ids) = FIELD_GROUPS.last().expect("the field menu has submenus");
    let first = format!("ruleFieldItem:{}:rules-0", ids[0]);
    request(&mut h, "ui.clickWidget", "ruleField:rules-0");
    assert!(!shown(&h, &first), "the submenu starts closed");
    // far more presses than rows: ↓ stops on the last row, a submenu's, and leaves nothing behind
    for _ in 0..(TOP_LEVEL_FIELDS.len() + FIELD_GROUPS.len() + 8) {
        key(&mut h, "down");
    }
    assert!(shown(&h, &format!("ruleFieldGroup:{group}:rules-0")), "the menu is still open after ↓ past its last row");
    key(&mut h, "right");
    assert!(shown(&h, &first), "→ opens the highlighted submenu");
    key(&mut h, "left");
    assert!(!shown(&h, &first), "← closes the submenu");
    assert!(shown(&h, &format!("ruleFieldGroup:{group}:rules-0")), "and leaves the menu open");
    // Esc closes the submenu only, and Enter on its row opens it again
    key(&mut h, "right");
    assert!(shown(&h, &first), "→ opens it again");
    key(&mut h, "Escape");
    assert!(!shown(&h, &first), "Esc closes the submenu");
    assert!(shown(&h, &format!("ruleFieldGroup:{group}:rules-0")), "and not the menu");
    key(&mut h, "Enter");
    assert!(shown(&h, &first), "Enter on the submenu's row opens it");
    key(&mut h, "down");
    key(&mut h, "up");
    key(&mut h, "Enter");
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    let Some(lcc_catalog::rules::Rule::Field { field, .. }) = rules.rules.first() else { panic!("no field rule") };
    assert_eq!(field, ids[0], "Enter chose the submenu's first row");
    assert!(!shown(&h, &format!("ruleFieldGroup:{group}:rules-0")), "and closed the whole menu");
}

/// The date picker's calendar: ↑ ↓ move a week and ← → a day, and the highlight stays in the calendar.
#[test]
fn the_arrows_walk_the_calendar_by_weeks_and_days() {
    let mut h = editor(json!([{"field": "captureDate", "op": "between", "value": ["2026-02-03", "2026-02-10"]}]));
    request(&mut h, "ui.clickWidget", "datePicker:rules-0-b");
    let focus_rect = |h: &Headless| {
        let focused = h.view.ctx.memory(|m| m.focused()).expect("a day has the highlight");
        h.view.ctx.viewport(|v| v.prev_pass.widgets.get(focused).map(|w| w.rect)).expect("the focused widget was drawn")
    };
    let key = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k}), T);
        assert_eq!(r["ok"], true, "{k}: {r}");
        h.step();
        h.step();
    };
    let cell = rect(&h, "datePickerCell:2026-02-10:rules-0-b");
    // the calendar opens with the highlight on the chosen day (or the first day of its grid)
    let start = focus_rect(&h);
    assert_eq!(start, cell, "the highlight starts on the chosen day");
    key(&mut h, "down");
    let down = focus_rect(&h);
    assert!(
        (down.center().x - start.center().x).abs() < 1.0 && down.center().y > start.center().y + 10.0,
        "↓ is the same weekday a week later: {start:?} → {down:?}"
    );
    key(&mut h, "right");
    let right = focus_rect(&h);
    assert!((right.center().y - down.center().y).abs() < 1.0 && right.center().x > down.center().x + 10.0, "→ is the next day: {down:?} → {right:?}");
    key(&mut h, "up");
    key(&mut h, "left");
    let back = focus_rect(&h);
    assert!((back.center() - start.center()).length() < 1.0, "↑ then ← come back: {start:?} vs {back:?}");
    assert!(h.app.widgets.iter().any(|(w, _)| w.starts_with("datePickerCell:") && w.ends_with(":rules-0-b")), "the calendar is still open");
}
