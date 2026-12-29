use egui::{Response, Ui};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Return,

    Away,

    Escape,
}
/// Adds a field that is `width` wide even where the window has less room. (By itself a field takes no more than there
/// is, which hides from a window that is still being measured how wide it should be.)
pub fn at_width<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let around = crate::look::dense(ui).map_or(8.0, |s| 2.0 * s.grid.pad);
    let size = egui::vec2(width + around, ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), add).inner
}

/// The whole `hint` of an empty field under the pointer, when the field is too narrow for it.
pub fn whole_hint(ui: &egui::Ui, field: &egui::Response, hint: &str) {
    // (the text's margin at each side)
    let around = crate::look::dense(ui).map_or(8.0, |s| 2.0 * s.grid.pad + 2.0);
    whole_text(ui, field, hint, around);
}

/// The whole `text` of a widget that shortens it, under the pointer. `around`: how much of its width isn't the text's.
pub fn whole_text(ui: &egui::Ui, on: &egui::Response, text: &str, around: f32) {
    if !on.hovered() {
        return;
    }
    let font = egui::TextStyle::Body.resolve(ui.style());
    let wide = ui.painter().layout_no_wrap(text.to_string(), font, egui::Color32::WHITE).size().x;
    if wide > on.rect.width() - around {
        on.clone().on_hover_text(text);
    }
}

pub struct TextFieldResponse {
    pub response: Response,

    pub ending: Option<Ending>,

    pub editing: bool,
}

impl TextFieldResponse {
    pub fn committed(&self) -> bool {
        matches!(self.ending, Some(Ending::Return | Ending::Away))
    }

    pub fn cancelled(&self) -> bool {
        self.ending == Some(Ending::Escape)
    }
}

pub struct TextField<'a> {
    widget: &'a str,
    text: &'a mut String,
    multiline: bool,
    hint: Option<String>,
    label: Option<String>,
    width: Option<f32>,
    select_on_focus: bool,
    begin_edit: bool,
    frame: bool,
    font: Option<egui::FontId>,
    color: Option<egui::Color32>,
    align: Option<egui::Align>,
    margin: Option<egui::Margin>,
    rows: Option<usize>,
    password: bool,
}

pub fn id(widget: &str) -> egui::Id {
    egui::Id::new("lc-text-field").with(widget)
}

pub(crate) fn was_editing(ctx: &egui::Context, widget: &str) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<Memo>(id(widget).with("memo")).is_some_and(|memo| memo.before.is_some() && memo.pass.checked_add(1) == Some(pass)))
}

impl<'a> TextField<'a> {
    pub fn singleline(widget: &'a str, text: &'a mut String) -> Self {
        TextField {
            widget,
            text,
            multiline: false,
            hint: None,
            label: None,
            width: None,
            select_on_focus: false,
            begin_edit: false,
            frame: true,
            font: None,
            color: None,
            align: None,
            margin: None,
            rows: None,
            password: false,
        }
    }

    pub fn multiline(widget: &'a str, text: &'a mut String) -> Self {
        TextField { multiline: true, ..Self::singleline(widget, text) }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn password(mut self, on: bool) -> Self {
        self.password = on;
        self
    }

    pub fn rows(mut self, rows: usize) -> Self {
        self.rows = Some(rows);
        self
    }

    pub fn frame(mut self, on: bool) -> Self {
        self.frame = on;
        self
    }

    pub fn font(mut self, font: egui::FontId) -> Self {
        self.font = Some(font);
        self
    }

    pub fn text_color(mut self, color: egui::Color32) -> Self {
        self.color = Some(color);
        self
    }

    pub fn horizontal_align(mut self, align: egui::Align) -> Self {
        self.align = Some(align);
        self
    }

    pub fn margin(mut self, margin: egui::Margin) -> Self {
        self.margin = Some(margin);
        self
    }

    pub fn select_on_focus(mut self, on: bool) -> Self {
        self.select_on_focus = on;
        self
    }

    pub(crate) fn begin_edit(mut self, on: bool) -> Self {
        self.begin_edit = on;
        self
    }

    pub fn show(self, ui: &mut Ui) -> TextFieldResponse {
        let id = id(self.widget);
        let mut memo: Memo = ui.data_mut(|d| d.get_temp(id.with("memo"))).unwrap_or_default();

        let pass = ui.ctx().cumulative_pass_nr();
        if memo.pass.checked_add(1) != Some(pass) {
            memo = Memo::default();
        }
        memo.pass = pass;
        if self.begin_edit {
            memo.before = Some(self.text.clone());
            memo.select_on_release = false;
            ui.memory_mut(|m| m.request_focus(id));
            select_all(ui.ctx(), id, self.text);
        }

        if let Some(action) = memo.action.take() {
            ui.memory_mut(|m| m.request_focus(id));
            match action {
                Action::Cut => ui.input_mut(|i| i.events.push(egui::Event::Cut)),
                Action::Copy => ui.input_mut(|i| i.events.push(egui::Event::Copy)),

                Action::Paste => ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste),
                Action::SelectAll => select_all(ui.ctx(), id, self.text),
                Action::Refocus => {}
            }
        }
        let name = self.label.clone().or_else(|| self.hint.clone());
        let hint = self.hint.clone().filter(|_| self.text.is_empty());
        let mut edit = if self.multiline { egui::TextEdit::multiline(self.text) } else { egui::TextEdit::singleline(self.text) };
        edit = edit.id(id);
        if let Some(hint) = self.hint {
            edit = edit.hint_text(hint);
        }
        if let Some(w) = self.width {
            edit = edit.desired_width(w);
        }
        if !self.frame {
            edit = edit.frame(egui::Frame::NONE);
        }
        if let Some(font) = self.font {
            edit = edit.font(font);
        }
        if let Some(color) = self.color {
            edit = edit.text_color(color);
        }
        if let Some(align) = self.align {
            edit = edit.horizontal_align(align);
        }
        if let Some(margin) = self.margin {
            edit = edit.margin(margin);
        } else if let Some(s) = crate::look::dense(ui).filter(|_| self.frame) {
            edit = edit.margin(egui::Margin::symmetric(s.grid.pad as i8, 2));
        }
        if let Some(rows) = self.rows {
            edit = edit.desired_rows(rows);
        }
        if self.password {
            edit = edit.password(true);
        }
        let (escape, enter) = ui.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));

        let right = ui.input(|i| i.pointer.button_down(egui::PointerButton::Secondary) || i.pointer.button_released(egui::PointerButton::Secondary));
        let selection = egui::text_edit::TextEditState::load(ui.ctx(), id).and_then(|s| s.cursor.char_range());
        // the new look: a field as high as the kit's, its words a pad in from the edge
        let mut response = if let Some(s) = crate::look::dense(ui).filter(|_| self.frame) {
            let g = s.grid;
            ui.scope(|ui| {
                ui.spacing_mut().interact_size.y = g.control_h;
                ui.add(edit)
            })
            .inner
        } else {
            ui.add(edit)
        };
        if let Some(hint) = hint {
            whole_hint(ui, &response, &hint);
        }
        // screen readers: the field by its caption, even once it holds text (egui names it by
        // nothing but its contents)
        if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
            ui.ctx().accesskit_node_builder(response.id, |node| node.set_label(name));
        }

        if right && response.contains_pointer() || memo.menu_open && !ui.memory(|m| m.has_focus(id)) {
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(selection);
            state.store(ui.ctx(), id);
        }
        crate::widgets::register(ui.ctx(), self.widget, response.rect);

        let focused = ui.memory(|m| m.has_focus(id));

        if self.begin_edit && focused && !response.changed() {
            select_all(ui.ctx(), id, self.text);
        }

        let in_menu = memo.away || memo.menu_open || memo.action.is_some();
        if !focused && !response.lost_focus() && !in_menu {
            memo.before = None;
        }

        let pressing = ui.input(|i| i.pointer.any_down());
        if focused && memo.before.is_none() {
            memo.before = Some(self.text.clone());
            if self.select_on_focus {
                if pressing {
                    memo.select_on_release = true;
                } else {
                    select_all(ui.ctx(), id, self.text);
                }
            }
        }
        if memo.select_on_release && !pressing {
            memo.select_on_release = false;

            if focused && !has_selection(ui.ctx(), id) {
                select_all(ui.ctx(), id, self.text);
            }
        }
        let menu_was_open = memo.menu_open;

        memo.menu_open = egui::Popup::context_menu(&response)
            .close_behavior(crate::widgets::context_menu_close(&response, egui::PopupCloseBehavior::CloseOnClickOutside))
            .show(|ui| menu(ui, self.widget, id, self.text, &mut memo.action))
            .is_some();

        let mut ending = None;
        let close_menu = |ui: &Ui| egui::Popup::close_id(ui.ctx(), egui::Popup::default_response_id(&response));

        if response.lost_focus() && memo.before.is_some() {
            if escape && menu_was_open {
                memo.action = Some(Action::Refocus);
            } else if escape {
                if let Some(before) = memo.before.take()
                    && *self.text != before
                {
                    *self.text = before;
                    response.mark_changed();
                }
                ending = Some(Ending::Escape);
            } else if enter && !self.multiline {
                ending = Some(Ending::Return);
                close_menu(ui);
            } else if menu_was_open || memo.menu_open || memo.action.is_some() {
                memo.away = true;
            } else {
                ending = Some(Ending::Away);
            }
        } else if memo.away && escape && memo.action.is_none() {
            memo.action = Some(Action::Refocus);
            memo.away = false;
        } else if memo.away && !memo.menu_open && memo.action.is_none() && !focused {
            ending = Some(Ending::Away);
        }
        if focused {
            memo.away = false;
        }
        if ending.is_some() {
            memo = Memo { pass, ..Memo::default() };
        }
        let editing = ending.is_none() && (focused || memo.away || memo.menu_open || memo.action.is_some());
        ui.data_mut(|d| d.insert_temp(id.with("memo"), memo));
        TextFieldResponse { response, ending, editing }
    }
}

#[derive(Clone, Default)]
struct Memo {
    before: Option<String>,

    menu_open: bool,

    action: Option<Action>,

    away: bool,

    select_on_release: bool,

    pass: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Cut,
    Copy,
    Paste,
    SelectAll,

    Refocus,
}

fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
    state.store(ctx, id);
}

fn has_selection(ctx: &egui::Context, id: egui::Id) -> bool {
    egui::text_edit::TextEditState::load(ctx, id).and_then(|s| s.cursor.char_range()).is_some_and(|r| !r.is_empty())
}

fn menu(ui: &mut Ui, widget: &str, id: egui::Id, text: &str, action: &mut Option<Action>) {
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let selected = has_selection(ui.ctx(), id);
    let items = [
        (Action::Cut, "cut", "Cut", "Cmd+X", selected),
        (Action::Copy, "copy", "Copy", "Cmd+C", selected),
        (Action::Paste, "paste", "Paste", "Cmd+V", !cfg!(target_arch = "wasm32")),
        (Action::SelectAll, "selectAll", "Select All", "Cmd+A", !text.is_empty()),
    ];
    for (a, key, label, shortcut, enabled) in items {
        if a == Action::Paste && cfg!(target_arch = "wasm32") {
            continue;
        }
        if a == Action::SelectAll {
            ui.separator();
        }
        let button = egui::Button::new(crate::i18n::tr(label)).shortcut_text(crate::menubar::shortcut_text(shortcut, mac));
        let r = ui.add_enabled(enabled, button);
        crate::widgets::register(ui.ctx(), format!("{widget}:{key}"), r.rect);
        if r.clicked() {
            *action = Some(a);
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect};

    use super::*;
    use crate::headless::HeadlessView;

    const FIELD: &str = "cityField";

    struct Rig {
        view: HeadlessView,
        text: String,
        select_on_focus: bool,

        shown: bool,

        window_focused: bool,

        editing: bool,
        endings: Vec<Ending>,
        widgets: Vec<(String, Rect)>,
        time: f64,
    }

    impl Rig {
        fn new(text: &str) -> Self {
            let mut rig = Rig {
                view: HeadlessView::new(),
                text: text.to_string(),
                select_on_focus: false,
                shown: true,
                window_focused: true,
                editing: false,
                endings: vec![],
                widgets: vec![],
                time: 0.0,
            };
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let mut raw = HeadlessView::raw_input(egui::vec2(400.0, 300.0), 1.0, self.time, events);
            raw.focused = self.window_focused;
            let (text, select, shown, endings, editing) = (&mut self.text, self.select_on_focus, self.shown, &mut self.endings, &mut self.editing);
            self.view.run(raw, |ui| {
                ui.add_space(20.0);
                if !shown {
                    return;
                }
                let r = TextField::singleline(FIELD, text).width(200.0).select_on_focus(select).show(ui);
                endings.extend(r.ending);
                *editing = r.editing;
            });
            self.widgets = crate::widgets::take_registry(&self.view.ctx);
        }

        fn settle(&mut self) {
            for _ in 0..4 {
                self.frame(vec![]);
            }
        }

        fn rect(&self, id: &str) -> Option<Rect> {
            self.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
        }

        fn click_at(&mut self, at: Pos2, button: PointerButton) {
            self.time += 1.0;
            let press = |pressed| Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(at), press(true)]);
            self.frame(vec![press(false)]);
            self.settle();
        }

        fn click(&mut self, id: &str, button: PointerButton) {
            let r = self.rect(id).unwrap_or_else(|| panic!("no {id} on screen: {:?}", self.widgets));
            self.click_at(r.center(), button);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            let ev = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(vec![ev(true), ev(false)]);
            self.settle();
        }

        fn type_text(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.to_string())]);
            self.settle();
        }

        fn focused(&self) -> bool {
            self.view.ctx.memory(|m| m.focused()).is_some()
        }

        fn select_all_by_keys(&mut self) {
            self.click(FIELD, PointerButton::Primary);
            self.key(Key::A, Modifiers::COMMAND);
        }

        fn menu(&mut self, item: &str) {
            self.click(FIELD, PointerButton::Secondary);
            self.click(&format!("{FIELD}:{item}"), PointerButton::Primary);
        }
    }

    #[test]
    fn right_click_offers_cut_copy_paste_and_select_all() {
        let mut rig = Rig::new("Lisbon");
        rig.click(FIELD, PointerButton::Secondary);
        for item in ["cut", "copy", "paste", "selectAll"] {
            assert!(rig.rect(&format!("{FIELD}:{item}")).is_some(), "{item}: {:?}", rig.widgets);
        }
    }

    #[test]
    fn copy_in_the_menu_copies_the_selection() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.menu("copy");
        assert_eq!(rig.view.clipboard, "Lisbon");
        assert_eq!(rig.text, "Lisbon");
        assert!(rig.focused(), "still editing");
        assert_eq!(rig.endings, vec![], "using the menu is not leaving the field");
    }

    #[test]
    fn cut_in_the_menu_moves_the_selection_to_the_clipboard() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.menu("cut");
        assert_eq!(rig.view.clipboard, "Lisbon");
        assert_eq!(rig.text, "");
    }

    #[test]
    fn paste_in_the_menu_replaces_the_selection() {
        let mut rig = Rig::new("Lisbon");
        rig.view.clipboard = "Porto".into();
        rig.select_all_by_keys();
        rig.menu("paste");
        assert_eq!(rig.text, "Porto");
    }

    #[test]
    fn select_all_in_the_menu_selects_the_whole_text() {
        let mut rig = Rig::new("Lisbon");
        rig.click(FIELD, PointerButton::Primary);
        rig.menu("selectAll");
        rig.type_text("Kyoto");
        assert_eq!(rig.text, "Kyoto");
    }

    #[test]
    fn right_clicking_again_moves_the_menu() {
        let mut rig = Rig::new("Lisbon");
        rig.click(FIELD, PointerButton::Secondary);
        let before = rig.rect(&format!("{FIELD}:cut")).expect("the menu");
        let rect = rig.rect(FIELD).unwrap();
        let at = egui::pos2(rect.left() + 10.0, rect.center().y);
        rig.click_at(at, PointerButton::Secondary);
        let after = rig.rect(&format!("{FIELD}:cut")).unwrap_or_else(|| panic!("the menu is still open: {:?}", rig.widgets));
        assert!(after.left() < before.left(), "the menu moved to the pointer: {after:?} (was {before:?})");
        assert!(rig.endings.is_empty(), "the edit goes on");
    }

    #[test]
    fn clicking_back_into_field_dismisses_its_menu_and_places_a_new_caret() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.click(FIELD, PointerButton::Secondary);
        let rect = rig.rect(FIELD).unwrap();
        rig.click_at(egui::pos2(rect.left() + 2.0, rect.center().y), PointerButton::Primary);
        let range = egui::text_edit::TextEditState::load(&rig.view.ctx, id(FIELD)).unwrap().cursor.char_range().unwrap();
        assert!(range.is_empty(), "a click back in the field places a caret: {range:?}");
        rig.type_text("X");
        assert_eq!(rig.text, "XLisbon");
        assert!(rig.endings.is_empty(), "dismissing into the field keeps the edit open");
    }

    #[test]
    fn greyed_out_items_do_nothing() {
        let mut rig = Rig::new("Lisbon");
        rig.click(FIELD, PointerButton::Primary);
        rig.click(FIELD, PointerButton::Secondary);
        for item in ["cut", "copy"] {
            rig.click(&format!("{FIELD}:{item}"), PointerButton::Primary);
            assert!(rig.rect(&format!("{FIELD}:{item}")).is_some(), "{item}: the menu is still open");
        }
        assert_eq!((rig.text.as_str(), rig.view.clipboard.as_str()), ("Lisbon", ""));
        assert_eq!(rig.endings, vec![], "still editing");
        rig.menu("selectAll");
        rig.type_text("Kyoto");
        assert_eq!(rig.text, "Kyoto", "and the edit goes on");
    }

    #[test]
    fn escape_gives_back_the_text_from_before_the_edit() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        assert_eq!(rig.text, "Rome");
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!(rig.text, "Lisbon");
        assert_eq!(rig.endings, vec![Ending::Escape]);
    }

    #[test]
    fn return_ends_the_edit() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.key(Key::Enter, Modifiers::NONE);
        assert_eq!(rig.text, "Rome");
        assert_eq!(rig.endings, vec![Ending::Return]);
    }

    #[test]
    fn return_with_the_menu_open_ends_the_edit() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.click(FIELD, PointerButton::Secondary);
        rig.key(Key::Enter, Modifiers::NONE);
        assert_eq!(rig.endings, vec![Ending::Return]);
        assert_eq!(rig.text, "Rome");
        assert!(rig.rect(&format!("{FIELD}:cut")).is_none(), "the menu closed");
    }

    #[test]
    fn escape_with_the_menu_open_closes_only_the_menu() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.click(FIELD, PointerButton::Secondary);
        rig.key(Key::Escape, Modifiers::NONE);
        assert!(rig.rect(&format!("{FIELD}:cut")).is_none(), "the menu closed");
        assert_eq!((rig.text.as_str(), rig.endings.clone()), ("Rome", vec![]), "the edit goes on");
        assert!(rig.focused());
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!((rig.text.as_str(), rig.endings.clone()), ("Lisbon", vec![Ending::Escape]));
    }

    #[test]
    fn escape_from_inside_the_menu_closes_only_the_menu() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.click(FIELD, PointerButton::Secondary);
        rig.key(Key::Tab, Modifiers::NONE);
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!((rig.text.as_str(), rig.endings.clone()), ("Rome", vec![]), "the edit goes on");
        assert!(rig.focused());
    }

    #[test]
    fn clicking_away_ends_the_edit() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.click_at(egui::pos2(300.0, 250.0), PointerButton::Primary);
        assert_eq!(rig.text, "Rome");
        assert_eq!(rig.endings, vec![Ending::Away]);
    }

    #[test]
    fn dismissing_the_menu_leaves_the_field() {
        let mut rig = Rig::new("Lisbon");
        rig.click(FIELD, PointerButton::Primary);
        rig.click(FIELD, PointerButton::Secondary);
        rig.click_at(egui::pos2(300.0, 250.0), PointerButton::Primary);
        assert!(!rig.focused());
        assert_eq!(rig.endings, vec![Ending::Away]);
    }

    #[test]
    fn a_field_that_selects_on_focus_is_retyped_whole() {
        let mut rig = Rig::new("Lisbon");
        rig.select_on_focus = true;
        rig.click(FIELD, PointerButton::Primary);
        rig.type_text("Kyoto");
        assert_eq!(rig.text, "Kyoto");
    }

    #[test]
    fn escape_after_the_menu_gives_back_the_original_text() {
        let mut rig = Rig::new("Lisbon");
        rig.view.clipboard = "Porto".into();
        rig.select_all_by_keys();
        rig.menu("paste");
        assert_eq!(rig.text, "Porto");
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!(rig.text, "Lisbon");
    }

    #[test]
    fn an_edit_cut_short_is_forgotten() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.shown = false;
        rig.settle();
        rig.text = "Porto".into();
        rig.shown = true;
        rig.settle();
        rig.select_all_by_keys();
        rig.type_text("Kyoto");
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!(rig.text, "Porto");
    }

    #[test]
    fn switching_apps_carries_on_with_the_edit() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.window_focused = false;
        rig.settle();
        assert!(rig.editing, "still being edited while the app is in the background");
        assert_eq!(rig.endings, vec![]);
        rig.window_focused = true;
        rig.settle();
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!((rig.text.as_str(), rig.endings.clone()), ("Lisbon", vec![Ending::Escape]));
    }

    #[test]
    fn a_field_gone_with_its_menu_open_starts_afresh() {
        let mut rig = Rig::new("Lisbon");
        rig.select_all_by_keys();
        rig.type_text("Rome");
        rig.click(FIELD, PointerButton::Secondary);

        rig.click(&format!("{FIELD}:cut"), PointerButton::Primary);
        rig.shown = false;
        rig.settle();
        rig.text = "Porto".into();
        rig.shown = true;
        rig.settle();
        assert!(!rig.editing, "no edit under way");
        assert_eq!(rig.endings, vec![], "and none ended: it was cut short");
        rig.select_all_by_keys();
        rig.type_text("Kyoto");
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!(rig.text, "Porto");
    }

    #[test]
    fn a_drag_into_a_field_that_selects_on_focus_selects_what_it_covers() {
        let mut rig = Rig::new("Lisbon Portugal Europe Atlantic Ocean");
        rig.select_on_focus = true;
        let r = rig.rect(FIELD).expect("the field");
        let (from, to) = (r.center(), egui::pos2(r.right() + 40.0, r.center().y));
        let press = |at, pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        rig.frame(vec![Event::PointerMoved(from), press(from, true)]);
        for i in 1..=5 {
            rig.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 5.0))]);
        }
        rig.frame(vec![press(to, false)]);
        rig.settle();
        rig.type_text("X");
        assert!(rig.text.starts_with("Lisbon") && rig.text.ends_with('X') && rig.text != "X", "{:?}", rig.text);
    }
}
