use crate::popup_typeahead::PopupItems;
use lcc_catalog::PhotoId;
use serde_json::json;

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

pub(crate) const PEOPLE_PARTS: [&str; 10] =
    ["Entire Person", "Face Skin", "Body Skin", "Hair", "Clothes", "Eyebrows", "Eye Sclera", "Iris and Pupil", "Lips", "Teeth"];

fn name_at(app: &LccApp, photo: PhotoId, rect: [f64; 4]) -> Option<String> {
    let (cx, cy) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let p = app.session.catalog.photo(photo)?;
    p.meta
        .regions
        .iter()
        .filter(|r| r.kind == lcc_meta::RegionKind::Face)
        .find(|r| (r.rect.x0..=r.rect.x1).contains(&cx) && (r.rect.y0..=r.rect.y1).contains(&cy))
        .and_then(|r| r.name.clone())
        .filter(|n| !n.trim().is_empty())
}

/// How many masks Create separate masks makes for `people` (none: everyone) and `parts` (none: the entire person).
pub(crate) fn separate_count(people: &[u32], parts: &[String]) -> usize {
    people.len().max(1).saturating_mul(parts.len().max(1))
}

/// The People picker under Create New Mask: the people (Everyone, or any of those found) and parts picked make one
/// mask, or with Create separate masks a mask for each person and part (#1108).
pub fn people_picker(app: &mut LccApp, ui: &mut egui::Ui, photo: PhotoId) {
    let Some((mut people, mut parts)) = app.ui.people_pick.clone() else { return };
    // "Person 2" on the photo it was picked on is somebody else (or nobody) on another one
    if app.ui.people_pick_photo.is_some_and(|p| p != photo) {
        people.clear();
    }
    app.ui.people_pick_photo = Some(photo);
    let t = Tokens::get(ui.ctx());
    let tr = crate::i18n::tr;
    ui.add_space(6.0);
    ui.label(egui::RichText::new(tr("People")).font(t.semibold(12.5)).color(t.text_label));
    let asked = app.ui.people_asked.filter(|(p, _)| *p == photo).map(|(_, at)| at.elapsed());
    let faces = match app.session.known_appearance(photo) {
        Some(f) => Some(Ok(f)),
        None if asked.is_some_and(|a| a > std::time::Duration::from_secs(20)) => Some(Err(String::new())),
        None if asked.is_some() => None,
        None => {
            app.ui.people_asked = Some((photo, web_time::Instant::now()));
            match app.session.photo_appearance(photo, false) {
                Ok(Some(f)) => Some(Ok(f)),
                Ok(None) => None,
                Err(e) => Some(Err(e)),
            }
        }
    };
    let mut names: Vec<Option<String>> = Vec::new();
    ui.horizontal_wrapped(|ui| {
        let r = ui.pick_label(people.is_empty(), tr("Everyone"));
        register(ui.ctx(), "maskPeople:person:0", r.rect);
        if r.clicked() {
            people.clear();
        }
        let count = match &faces {
            Some(Ok(f)) => f.len(),
            Some(Err(_)) => 4,
            None => 0,
        };
        if let Some(Ok(f)) = &faces {
            names = f.iter().map(|f| name_at(app, photo, f.rect)).collect();
        }
        for n in 1..=count.min(64) {
            let k = u32::try_from(n).unwrap_or(u32::MAX);
            let label = match names.get(n - 1).cloned().flatten() {
                Some(name) => name,
                None => crate::i18n::tr_format!("Person {n}", n = n),
            };
            // each person is picked or left out on its own (several make one mask, or one each)
            let r = ui.pick_label(people.contains(&k), label);
            register(ui.ctx(), format!("maskPeople:person:{n}"), r.rect);
            if r.clicked() {
                if people.contains(&k) {
                    people.retain(|p| *p != k);
                } else {
                    people.push(k);
                    people.sort_unstable();
                }
            }
        }
    });
    match &faces {
        None => {
            ui.horizontal(|ui| {
                crate::progress::spinner(ui, 14.0);
                ui.label(egui::RichText::new(tr("Finding faces…")).color(t.text_dim));
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        Some(Ok(f)) if f.is_empty() => {
            ui.label(egui::RichText::new(tr("No faces were found on this photo.")).color(t.text_dim));
        }
        _ => {}
    }
    let combining = app.mask_pick_op.is_some() && app.session.active_mask.is_some();
    ui.scope(|ui| {
        ui.add_space(4.0);
        ui.spacing_mut().item_spacing.y = 3.0;
        let check_radius = egui::CornerRadius::same(t.radius(3.0) as u8);
        let w = &mut ui.style_mut().visuals.widgets;
        for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            state.corner_radius = check_radius;
        }
        for part in PEOPLE_PARTS {
            let whole = part == "Entire Person";
            let mut on = if whole { parts.is_empty() } else { parts.iter().any(|p| p == part) };
            let r = ui.checkbox(&mut on, tr(part));
            register(ui.ctx(), format!("maskPeople:part:{part}"), r.rect);
            if r.changed() {
                if whole {
                    parts.clear();
                } else if on {
                    parts.push(part.to_string());
                } else {
                    parts.retain(|p| p != part);
                }
            }
        }
        ui.add_space(4.0);
        // more than one person or part: one mask for all of them, or one each (not when adding to the selected mask)
        let n = separate_count(&people, &parts);
        if n > 1 && !combining {
            let mut sep = app.ui.people_separate;
            let r = ui.checkbox(&mut sep, crate::i18n::tr_format!("Create {n} separate masks", n = n));
            register(ui.ctx(), "maskPeople:separate", r.rect);
            app.ui.people_separate = sep;
            ui.add_space(4.0);
        }
    });
    let separate = app.ui.people_separate && !combining && separate_count(&people, &parts) > 1;
    ui.horizontal(|ui| {
        let label =
            if separate { crate::i18n::tr_format!("Create {n} Masks", n = separate_count(&people, &parts)) } else { tr("Create Mask").to_string() };
        let create = text_button(ui, "maskPeople:create", &label, false);
        let cancel = text_button(ui, "maskPeople:cancel", tr("Cancel"), false);
        if cancel.clicked() {
            app.ui.people_pick = None;
            app.mask_pick_op = None;
            return;
        }
        if create.clicked() {
            // a person the catalog names is found by name (it may stand elsewhere on a re-edit or a synced copy)
            let who: Vec<serde_json::Value> = people
                .iter()
                .map(|k| match k.checked_sub(1).and_then(|i| names.get(i as usize).cloned().flatten()) {
                    Some(name) => json!({"name": name}),
                    None => json!(k),
                })
                .collect();
            app.ui.people_pick = None;
            if let Err(e) = create_people(app, who, &parts, separate) {
                app.ai_error(ui.ctx(), e, None);
            }
            return;
        }
        app.ui.people_pick = Some((people, parts));
    });
}

/// Make the People mask(s) the picker asks for: added to the selected mask (a component per person, by the
/// picker's Add / Subtract / Intersect), or new masks (`mask.addPeople`: one, or one per person and part).
fn create_people(app: &mut LccApp, who: Vec<serde_json::Value>, parts: &[String], separate: bool) -> Result<serde_json::Value, String> {
    if app.mask_pick_op.is_some() && app.session.active_mask.is_some() {
        let one = |w: &serde_json::Value| match w {
            serde_json::Value::Number(_) => json!({"kind": "people", "person": w, "parts": parts}),
            _ => json!({"kind": "people", "person": 0, "who": w, "parts": parts}),
        };
        let mut picks: Vec<serde_json::Value> = who.iter().map(one).collect();
        if picks.is_empty() {
            picks.push(json!({"kind": "people", "person": 0, "parts": parts}));
        }
        let op = app.mask_pick_op.clone();
        let mut out = json!({});
        for p in picks {
            app.mask_pick_op.clone_from(&op);
            out = add_picked(app, p)?;
        }
        app.mask_pick_op = None;
        return Ok(out);
    }
    app.mask_pick_op = None;
    app.run("mask.addPeople", json!({"people": who, "parts": parts, "separate": separate}))
}

/// Remembered objects for the picker, or why there are none (unreadable concepts file is reported, not shown as empty
/// and then overwritten).
fn remembered_objects(session: &mut lcc_engine::Session) -> (Vec<String>, Option<String>) {
    match session.concept_store_checked() {
        Ok(s) => (s.concepts.iter().map(|c| c.name.clone()).collect(), None),
        Err(e) => (Vec::new(), Some(e)),
    }
}

/// Remembered picker: click an object to select it on this photo.
pub fn concept_picker(app: &mut LccApp, ui: &mut egui::Ui) {
    if !app.ui.concept_pick {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let tr = crate::i18n::tr;
    ui.add_space(6.0);
    ui.label(egui::RichText::new(tr("Remembered")).font(t.semibold(12.5)).color(t.text_label));
    let (names, problem) = remembered_objects(&mut app.session);
    if let Some(e) = problem {
        ui.add(egui::Label::new(egui::RichText::new(e).color(t.text_dim)).wrap());
    } else if names.is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(tr("Nothing remembered yet. Select a thing with any mask, then choose Remember as… in the mask's menu."))
                    .color(t.text_dim),
            )
            .wrap(),
        );
    }
    ui.horizontal_wrapped(|ui| {
        for (k, n) in names.iter().enumerate() {
            let b = ui.button(n);
            register(ui.ctx(), format!("maskConcept:{k}"), b.rect);
            if b.clicked() {
                app.ui.concept_pick = false;
                if let Err(e) = add_picked(app, json!({"kind": "concept", "name": n})) {
                    app.ai_error(ui.ctx(), e, None);
                }
            }
        }
    });
    if text_button(ui, "maskConcept:cancel", tr("Cancel"), false).clicked() {
        app.ui.concept_pick = false;
        app.mask_pick_op = None;
    }
}

fn add_picked(app: &mut LccApp, mut p: serde_json::Value) -> Result<serde_json::Value, String> {
    match app.mask_pick_op.take().filter(|_| app.session.active_mask.is_some()) {
        Some(op) => {
            crate::json_set(&mut p, "op", json!(op));
            app.run("mask.addComponent", p)
        }
        None => app.run("mask.add", p),
    }
}

pub fn remember_item(app: &mut LccApp, ui: &mut egui::Ui, mask: u32) {
    let b = ui.button(crate::i18n::tr("Remember as…"));
    register(ui.ctx(), format!("maskMenu:remember:{mask}"), b.rect);
    if b.clicked() {
        crate::panels::dialogs::prompt(app, "Remember as", "Name, e.g. Wedding dress", "", "concepts.teach", json!({"mask": mask}), "name");
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::remembered_objects;

    /// Unreadable concepts file: reason reported, file untouched; readable: lists objects; none is not a problem.
    #[test]
    fn the_remembered_picker_reports_an_unreadable_file_instead_of_an_empty_list() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-remembered-picker");
        let file = dir.join("concepts.json");
        std::fs::write(&file, b"{ nope").unwrap();
        let mut s = lcc_engine::Session::new();
        s.open_library(&dir, true).unwrap();
        let (names, problem) = remembered_objects(&mut s);
        assert!(names.is_empty());
        assert!(problem.is_some_and(|p| p.contains("damaged")), "the file is said to be damaged");
        assert_eq!(std::fs::read(&file).unwrap(), b"{ nope", "and it is not written over");

        let dir = lcc_testkit::TempDir::new("lcc-ui-remembered-picker-ok");
        let mut s = lcc_engine::Session::new();
        s.open_library(&dir, true).unwrap();
        assert_eq!(remembered_objects(&mut s), (Vec::new(), None), "nothing remembered is not a problem");
        s.with_concepts(|st| st.teach("Dress", 1, serde_json::Value::Null)).unwrap().unwrap();
        assert_eq!(remembered_objects(&mut s), (vec!["Dress".to_string()], None));
    }
}
