use crate::dialog_window::HoldWidth as _;
use crate::widgets::FollowFocus as _;
use egui::{Align2, Color32, Id, Rect, Sense, Stroke, Vec2, pos2, vec2};

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::state::{Dialog, SettingsCategories};
use crate::theme::Tokens;
use crate::widgets::register;

pub const LAYER: &str = "settings-screen";
/// The name its size and place are saved under.
pub const KEPT: &str = "settings";

pub const ROOMY: f32 = 640.0;
const HEADER_H: f32 = 56.0;
const RAIL_WIDE: f32 = 220.0;
const RAIL_NARROW: f32 = 60.0;
const ITEM_H: f32 = 44.0;

const LIST_W: f32 = 190.0;

const LIST_ITEM_H: f32 = 28.0;

const WINDOW_PAD: f32 = 16.0;
/// The same in the new look, and the width it opens at.
const DENSE_WINDOW_W: f32 = 1040.0;
const CONTENT_MAX: f32 = 820.0;

struct Section {
    key: &'static str,
    label: &'static str,
    icon: Icon,
    tabs: &'static [&'static str],
}

const SECTIONS: &[Section] = &[
    Section { key: "general", label: "General", icon: Icon::Gear, tabs: &["general"] },
    Section { key: "external", label: "External Editing", icon: Icon::Pencil, tabs: &["external"] },
    Section { key: "import", label: "Import", icon: Icon::Plus, tabs: &["import"] },
    Section { key: "folders", label: "Folders", icon: Icon::Folder, tabs: &["folders"] },
    Section { key: "performance", label: "Performance", icon: Icon::Activity, tabs: &["performance"] },
    Section { key: "display", label: "Display", icon: Icon::Monitor, tabs: &["display"] },
    Section { key: "interface", label: "Interface", icon: Icon::Palette, tabs: &["interface"] },
    Section { key: "notifications", label: "Notifications", icon: Icon::Chat, tabs: &["notifications"] },
    Section { key: "faces", label: "Faces", icon: Icon::FaceBox, tabs: &["faces"] },
    Section { key: "profiles", label: "Profiles", icon: Icon::ProfileGrid, tabs: &["profiles"] },
    Section { key: "develop", label: "Develop", icon: Icon::Sliders, tabs: &["develop"] },
    Section { key: "denoise", label: "AI Denoise", icon: Icon::Sparkle, tabs: &["denoise"] },
    Section { key: "ai", label: "AI Models", icon: Icon::Brush, tabs: &["ai"] },
    Section { key: "genfill", label: "Generative Fill", icon: Icon::Object, tabs: &["genfill"] },
    Section { key: "shortcuts", label: "Shortcuts", icon: Icon::Help, tabs: &["shortcuts"] },
    Section { key: "controls", label: "Controls", icon: Icon::Sliders, tabs: &["controls"] },
    Section { key: "connections", label: "Connections", icon: Icon::Share, tabs: &["connections"] },
    Section { key: "sync", label: "Sync", icon: Icon::Cloud, tabs: &["sync"] },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    Sheet,

    WindowLeft,

    WindowTop,
}

pub fn categories(app: &LccApp) -> Option<SettingsCategories> {
    if crate::modern::on(app) {
        return None;
    }
    let s = &app.ui.settings;
    Some(if app.compact() {
        s.settings_categories_compact.unwrap_or(SettingsCategories::Top)
    } else {
        s.settings_categories_classic.unwrap_or(SettingsCategories::Left)
    })
}

pub fn set_categories(app: &mut LccApp, c: SettingsCategories) {
    if crate::modern::on(app) {
        return;
    }
    if app.compact() {
        app.ui.settings.settings_categories_compact = Some(c);
    } else {
        app.ui.settings.settings_categories_classic = Some(c);
    }
}

pub fn presentation(app: &LccApp, width: f32) -> Presentation {
    match categories(app) {
        Some(_) if width < ROOMY => Presentation::Sheet,
        Some(SettingsCategories::Left) => Presentation::WindowLeft,
        Some(SettingsCategories::Top) => Presentation::WindowTop,
        None => Presentation::Sheet,
    }
}

#[derive(Default)]
pub struct SettingsScreen {
    pub wide: bool,

    pub search: String,

    scrolled_to: (String, u8),
}

fn shown(_app: &LccApp, s: &Section) -> bool {
    !(cfg!(target_arch = "wasm32") && matches!(s.key, "sync" | "controls" | "connections"))
}

fn legacy(tab: &str) -> &str {
    match tab {
        "library" => "folders",
        "editing" => "denoise",
        other => other,
    }
}

pub fn section_of(tab: &str) -> &'static str {
    let asked = legacy(tab);
    SECTIONS.iter().find(|s| s.key == asked || s.tabs.contains(&asked)).map_or("general", |s| s.key)
}

pub fn known(tab: &str) -> bool {
    let asked = legacy(tab);
    SECTIONS.iter().any(|s| s.key == asked || s.tabs.contains(&asked))
}

fn step_section(app: &LccApp, open: &str, step: isize) -> Option<&'static str> {
    let keys: Vec<&'static str> = SECTIONS.iter().filter(|s| shown(app, s)).map(|s| s.key).collect();
    let n = keys.len() as isize;
    if n == 0 {
        return None;
    }
    let at = keys.iter().position(|k| *k == open).unwrap_or(0) as isize;
    keys.get((at + step).rem_euclid(n) as usize).copied()
}

fn ctrl_key(ctx: &egui::Context, key: egui::Key, shift: bool) -> bool {
    ctx.input_mut(|i| {
        let hit = |e: &egui::Event| matches!(e, egui::Event::Key { key: k, pressed: true, modifiers: m, .. } if *k == key && m.ctrl && m.shift == shift && !m.alt);
        let found = i.events.iter().any(hit);
        if found {
            i.events.retain(|e| !hit(e));
        }
        found
    })
}

pub(crate) fn back(app: &mut LccApp, ctx: &egui::Context) -> Option<&'static str> {
    if !matches!(app.ui.dialog, Some(Dialog::Settings { .. })) {
        return None;
    }
    // a page inside the Sync tab leads back to the tab's first page before anything else (not while the list of
    // sections stands in its place; a popup or a typed field takes Back first)
    #[cfg(not(target_arch = "wasm32"))]
    if (ctx.content_rect().width() >= ROOMY || !app.modern_sheets.settings.wide)
        && !egui::Popup::is_any_open(ctx)
        && crate::panels::peer_sync::back(app)
    {
        ctx.request_repaint();
        return Some("syncPage");
    }
    if ctx.content_rect().width() < ROOMY && !app.modern_sheets.settings.wide {
        app.modern_sheets.settings.wide = true;
        return Some("settingsList");
    }
    None
}

fn close(app: &mut LccApp) {
    app.ui.dialog = None;
    app.ui.settings_section = None;
    app.modern_sheets.settings = SettingsScreen::default();
}

pub(crate) fn show(app: &mut LccApp, ctx: &egui::Context) {
    let Some(Dialog::Settings { tab }) = app.ui.dialog.clone() else { return };
    let screen = ctx.content_rect();

    match presentation(app, screen.width()) {
        Presentation::WindowLeft => return window(app, ctx, &tab, true),
        Presentation::WindowTop => return window(app, ctx, &tab, false),
        Presentation::Sheet => {}
    }
    let open = section_of(&tab).to_string();
    let roomy = screen.width() >= ROOMY;
    if roomy {
        app.modern_sheets.settings.wide = false;
    }
    let wide = roomy || app.modern_sheets.settings.wide;
    let mut go_back = false;

    if crate::dialog_frame::esc_closes_in(false, app.text_focus, ctx, Id::new(LAYER)) {
        go_back = true;
    }
    let t = Tokens::get(ctx);
    let mut picked: Option<&'static str> = None;

    let back_key = ctrl_key(ctx, egui::Key::Tab, true) || ctrl_key(ctx, egui::Key::PageUp, false);
    let next_key = !back_key && (ctrl_key(ctx, egui::Key::Tab, false) || ctrl_key(ctx, egui::Key::PageDown, false));
    if back_key || next_key {
        picked = step_section(app, &open, if back_key { -1 } else { 1 });
    }

    let layer = egui::LayerId::new(egui::Order::Middle, Id::new(LAYER));
    ctx.move_to_top(layer);
    ctx.memory_mut(|m| m.set_modal_layer(layer));
    let picked_by_key = picked;
    egui::Area::new(Id::new(LAYER)).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        let (bg, _) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(bg, 0.0, t.chrome);

        let header = Rect::from_min_size(bg.min, vec2(bg.width(), HEADER_H));

        let traffic = crate::panels::topbar::window_buttons_width(app);
        let b = Rect::from_min_size(pos2(header.left() + 10.0 + traffic, header.center().y - 18.0), Vec2::splat(36.0));
        let resp = ui.interact(b, ui.id().with("settings-back"), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, crate::i18n::tr("Back")));
        register(ui.ctx(), "settings:back", b);
        ui.painter().circle_filled(b.center(), 18.0, if resp.hovered() { t.pressed } else { t.button });
        paint(ui.painter(), Rect::from_center_size(b.center(), Vec2::splat(18.0)), Icon::ChevronLeft, t.text);
        if resp.clicked() {
            go_back = true;
        }
        let name = SECTIONS.iter().find(|s| s.key == open).map_or("General", |s| s.label);
        let title = if roomy {
            format!("{} · {}", crate::i18n::tr("Settings"), crate::i18n::tr(name))
        } else if wide {
            crate::i18n::tr("Settings").to_string()
        } else {
            crate::i18n::tr(name).to_string()
        };
        ui.painter().text(pos2(b.right() + 12.0, header.center().y), Align2::LEFT_CENTER, title, t.semibold(17.0), t.text);
        let hint = if wide { lcc_brand::msgid("Back closes Settings") } else { lcc_brand::msgid("Back shows all sections") };
        #[cfg(not(target_arch = "wasm32"))]
        let inside = crate::panels::peer_sync::can_go_back(app);
        #[cfg(target_arch = "wasm32")]
        let inside = false;
        if header.width() > 520.0 && !inside {
            ui.painter().text(pos2(header.right() - 16.0, header.center().y), Align2::RIGHT_CENTER, crate::i18n::tr(hint), t.font(12.0), t.text_dim);
        }
        ui.painter().hline(bg.x_range(), header.bottom(), Stroke::new(1.0, t.divider));
        let body = Rect::from_min_max(pos2(bg.left(), header.bottom() + 1.0), bg.max);

        let names = wide;
        let rail_w = if wide && !roomy {
            body.width()
        } else if names {
            RAIL_WIDE
        } else {
            RAIL_NARROW
        };
        let rail = Rect::from_min_size(body.min, vec2(rail_w, body.height()));
        picked = rail_ui(app, ui, rail, &open, names, false).or(picked_by_key);
        ui.painter().vline(rail.right(), body.y_range(), Stroke::new(1.0, t.divider));
        let content = Rect::from_min_max(pos2(rail.right() + 1.0, body.top()), body.max);
        if !(wide && !roomy) {
            rows(app, ui, content, &open, &tab);
        }
    });

    let picked_any = picked.is_some();
    let picked = picked.filter(|p| *p != open);

    if go_back || picked.is_some() {
        crate::panels::settings::save_pending_cache_size(app, ctx);
    }
    if go_back {
        if back(app, ctx).is_none() {
            close(app);
        }
        return;
    }
    if let Some(p) = picked {
        if let Some(Dialog::Settings { tab: now }) = &mut app.ui.dialog {
            *now = p.to_string();
        }
        app.ui.settings_section = None;
    }

    if let Some(Dialog::Settings { tab: now }) = &app.ui.dialog
        && app.ui.settings.settings_tab != *now
    {
        app.ui.settings.settings_tab = now.clone();
    }
    if picked.is_some() || app.modern_sheets.settings.wide && picked_any {
        app.modern_sheets.settings.wide = false;
    }
}

/// What the window has around its content: the frame's margin, and the header bar of the new look.
fn around(ctx: &egui::Context) -> Vec2 {
    let look = crate::look::active(ctx).then(|| crate::look::style_ctx(ctx));
    let pad = look.map_or(WINDOW_PAD, |s| s.grid.gutter);
    Vec2::new(2.0 * pad, 2.0 * pad + look.map_or(0.0, |s| s.grid.header_h))
}

/// The window's size from the one an earlier version saved, which was its content's.
pub(crate) fn size_from_before(ctx: &egui::Context, saved: Option<[f32; 2]>) -> Option<Vec2> {
    crate::panels::settings::chosen_size(saved).map(|s| Vec2::from(s) + around(ctx))
}

fn window(app: &mut LccApp, ctx: &egui::Context, asked: &str, left: bool) {
    let t = Tokens::get(ctx);
    let screen = ctx.content_rect();
    let mut tab = crate::panels::settings::window_tab(asked).to_string();

    let mut closing = crate::dialog_frame::esc_closes_in(false, app.text_focus, ctx, Id::new(LAYER));
    // (Esc on a page inside the Sync tab goes back to the tab's first page; the Close button still closes)
    #[cfg(not(target_arch = "wasm32"))]
    if closing && crate::panels::peer_sync::back(app) {
        closing = false;
        ctx.request_repaint();
    }

    egui::Area::new(Id::new("settings-dim")).order(egui::Order::Middle).fixed_pos(screen.min).interactable(false).show(ctx, |ui| {
        ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(140));
    });
    // (the sizes are the content's, inside the frame's margin)
    // (at least as wide as the row of tabs, so none is under More until the user narrows it)
    let look = crate::look::active(ctx).then(|| crate::look::style_ctx(ctx));
    // (the new look opens wider: two columns of cards)
    let tabs_w = (if left { 0.0 } else { crate::panels::settings::tab_row_width(ctx) }).max(if look.is_some() { DENSE_WINDOW_W } else { 0.0 });
    let more = around(ctx);
    let opens = crate::panels::settings::opens_at(tabs_w) + more;
    let min = Vec2::from(crate::panels::settings::MIN_SIZE) + more;
    let frame = match look {
        Some(s) => crate::look::rows::window_frame(s),
        None => egui::Frame::window(&ctx.global_style())
            .inner_margin(egui::Margin::same(WINDOW_PAD as i8))
            .corner_radius(egui::CornerRadius::same(16))
            .stroke(Stroke::new(1.0, Color32::from_white_alpha(26)))
            .shadow(egui::epaint::Shadow { offset: [0, 10], blur: 32, spread: 0, color: Color32::from_black_alpha(110) }),
    };
    egui::Window::new(crate::i18n::tr("Settings"))
        .title_bar(false)
        .collapsible(false)
        .frame(frame)
        .held(crate::dialog_window::Kind::Form, Id::new(LAYER), opens.x)
        .sized(opens, min)
        .keeps(crate::window_memory::Keeps::AcrossRestarts, KEPT)
        .show(ctx, |ui| {
            if let Some(s) = look {
                // the shared shell: the header bar with the title and a close key, then the body inside one gutter
                let top = ui.cursor().top();
                let width = ui.available_width();
                if crate::dialog_look::title_bar(ui, crate::i18n::tr("Settings")) {
                    closing = true;
                }
                let side = s.grid.header_h - 2.0 * s.grid.step;
                let key = Rect::from_center_size(
                    pos2(ui.min_rect().left() + width - s.grid.gutter - side / 2.0 + s.grid.step, top + s.grid.header_h / 2.0),
                    Vec2::splat(side),
                );
                register(ui.ctx(), "button:settingsClose", key);
                crate::dialog_look::body_frame(ui, &mut |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let footer = 2.0 * ui.spacing().item_spacing.y + s.grid.footer_key + 2.0;
                    if left {
                        listed_body(app, ui, &mut tab, footer);
                    } else {
                        crate::panels::settings::body(app, ui, &mut tab, footer);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let close = crate::button::Button::new("Close")
                            .widget("settings:back")
                            .min_width(72.0)
                            .min_height(s.grid.footer_key)
                            .kind(crate::button::Kind::Primary);
                        if close.show(ui).clicked() {
                            closing = true;
                        }
                    });
                });
                return;
            }
            ui.spacing_mut().item_spacing.y = 8.0;

            ui.vertical_centered(|ui| {
                crate::dialog_frame::title_label(ui, egui::RichText::new(crate::i18n::tr("Settings")).font(t.semibold(16.0)).color(t.text));
            });

            let footer = 2.0 * ui.spacing().item_spacing.y + ui.spacing().interact_size.y + 6.0;
            if left {
                listed_body(app, ui, &mut tab, footer);
            } else {
                crate::panels::settings::body(app, ui, &mut tab, footer);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::button::Button::new("Close").widget("settings:back").min_width(72.0).show(ui).clicked() {
                    closing = true;
                }
            });
        });
    let layer = egui::LayerId::new(egui::Order::Middle, Id::new(LAYER));
    ctx.move_to_top(layer);
    ctx.memory_mut(|m| m.set_modal_layer(layer));
    if closing {
        crate::panels::settings::save_pending_cache_size(app, ctx);
        close(app);
        return;
    }

    if let Some(Dialog::Settings { tab: now }) = &mut app.ui.dialog
        && *now != tab
    {
        if crate::panels::settings::window_tab(now) != tab {
            app.ui.settings_section = None;
        }
        *now = tab.clone();
    }

    if matches!(app.ui.dialog, Some(Dialog::Settings { .. })) && app.ui.settings.settings_tab != tab {
        app.ui.settings.settings_tab = tab;
    }
}

fn listed_body(app: &mut LccApp, ui: &mut egui::Ui, tab: &mut String, footer: f32) {
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    let full = ui.available_size();
    let rect = Rect::from_min_size(ui.cursor().min, vec2(full.x.max(1.0), (full.y - footer).max(80.0)));

    ui.advance_cursor_after_rect(rect);
    let before = tab.clone();
    let open = section_of(tab);
    let back_key = ctrl_key(&ctx, egui::Key::Tab, true) || ctrl_key(&ctx, egui::Key::PageUp, false);
    let next_key = !back_key && (ctrl_key(&ctx, egui::Key::Tab, false) || ctrl_key(&ctx, egui::Key::PageDown, false));
    let mut picked = if back_key || next_key { step_section(app, open, if back_key { -1 } else { 1 }) } else { None };

    let list_w = LIST_W.min(rect.width() * 0.4);
    let list = Rect::from_min_size(rect.min, vec2(list_w, rect.height()));
    picked = rail_ui(app, ui, list, open, true, true).or(picked);
    ui.painter().vline(list.right(), rect.y_range(), Stroke::new(1.0, t.divider));
    if let Some(p) = picked {
        *tab = p.to_string();
    }
    if before == "performance" && *tab != before {
        crate::panels::settings::save_pending_cache_size(app, &ctx);
    }
    let page = Rect::from_min_max(pos2(list.right() + 12.0, rect.top()), rect.max);
    let mut frame =
        ui.new_child(egui::UiBuilder::new().id_salt("settingsListedPage").max_rect(page).layout(egui::Layout::top_down(egui::Align::Min)));
    frame.set_clip_rect(page.intersect(ui.clip_rect()));

    register(&ctx, "settings:rows", page);

    frame.spacing_mut().scroll.dormant_handle_opacity = 0.6;
    let shown = section_of(tab);
    egui::ScrollArea::both().id_salt(("settingsTab", shown)).auto_shrink([false, false]).show_following(&mut frame, |ui| {
        ui.set_max_width((ui.available_width() - 12.0).max(120.0));
        crate::dialog_frame::plain_form(ui, crate::panels::settings::LABEL_W, |ui| {
            crate::dialog_frame::group_begin(ui, None);
            crate::panels::settings::tab_body(app, ui, &t, shown);
        });
        register(ui.ctx(), "settings:page", ui.min_rect());
        ui.add_space(8.0);
    });
}

fn rail_ui(app: &mut LccApp, ui: &mut egui::Ui, rail: Rect, open: &str, wide: bool, dense: bool) -> Option<&'static str> {
    let t = Tokens::get(ui.ctx());
    let mut picked = None;
    let (item_h, radius, icon, text) = if dense { (LIST_ITEM_H, 6.0, 16.0, 13.0) } else { (ITEM_H, 12.0, 20.0, 14.0) };
    let inset = if dense { vec2(0.0, 0.0) } else { vec2(8.0, 10.0) };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rail.shrink2(inset)));
    egui::ScrollArea::vertical().id_salt("settings-rail").auto_shrink([false, false]).show_following(&mut child, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let words = crate::settings_search::words(&app.modern_sheets.settings.search);
        if wide && !words.is_empty() {
            let keys: Vec<&'static str> = SECTIONS.iter().filter(|s| shown(app, s)).map(|s| s.key).collect();
            crate::settings_search::ensure(app, ui, open, &keys);
        }
        if wide {
            crate::text_field::TextField::singleline("settingsSearch", &mut app.modern_sheets.settings.search)
                .hint(crate::i18n::tr("Search settings"))
                .width(ui.available_width())
                .show(ui);
            ui.add_space(8.0);
        }
        for s in SECTIONS.iter().filter(|s| shown(app, s)) {
            let matches = words.is_empty() || crate::settings_search::matches(ui.ctx(), s.key, crate::i18n::tr(s.label), &words).unwrap_or(true);
            if wide && !matches {
                continue;
            }
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width() - if dense { 8.0 } else { 0.0 }, item_h), Sense::click());
            let name = crate::i18n::tr(s.label);
            let on = s.key == open;
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, name));
            register(ui.ctx(), format!("settings:section:{}", s.key), r);

            for tab in s.tabs {
                register(ui.ctx(), format!("button:settingsTab-{tab}"), r);
            }
            let resp = if wide { resp } else { resp.on_hover_text(name) };
            let p = ui.painter();
            if dense {
                if on {
                    p.rect_filled(r, radius, t.pressed);
                } else if resp.hovered() || resp.is_pointer_button_down_on() {
                    p.rect_filled(r, radius, t.hover);
                }
            } else if on {
                p.rect_filled(r, radius, Color32::from_white_alpha(30));
                p.rect_stroke(r, radius, Stroke::new(1.0, Color32::from_white_alpha(24)), egui::StrokeKind::Inside);
            } else if resp.hovered() || resp.is_pointer_button_down_on() {
                p.rect_filled(r, radius, Color32::from_white_alpha(14));
            }
            let c = if on { t.accent } else { t.text_label };
            let icon_x = if dense { 16.0 } else { 22.0 };
            let icon_at = if wide { pos2(r.left() + icon_x, r.center().y) } else { r.center() };
            paint(p, Rect::from_center_size(icon_at, Vec2::splat(icon)), s.icon, c);
            if wide {
                let x = r.left() + icon_x + icon / 2.0 + 10.0;
                let ink = if on { t.text } else { t.text_label };
                let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), t.font(text), ink);
                job.wrap = egui::text::TextWrapping::truncate_at_width((r.right() - x - 6.0).max(0.0));
                let galley = p.layout_job(job);
                let whole = !galley.elided;
                p.galley(pos2(x, r.center().y - galley.size().y / 2.0), galley, ink);
                if !whole {
                    resp.clone().on_hover_text(name);
                }
            }
            if resp.clicked() {
                picked = Some(s.key);
            }
        }
    });
    picked
}

fn rows(app: &mut LccApp, ui: &mut egui::Ui, area: Rect, open: &str, asked: &str) {
    let t = Tokens::get(ui.ctx());
    let Some(section) = SECTIONS.iter().find(|s| s.key == open) else { return };
    let stacked = area.width() < 520.0;

    let max = CONTENT_MAX;
    let w = area.width().min(max + 32.0);
    let column = Rect::from_min_size(pos2(area.left() + ((area.width() - w) / 2.0).max(0.0), area.top()), vec2(w, area.height()));
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(column.shrink2(vec2(16.0, 0.0))));

    register(ui.ctx(), "settings:rows", column);
    let was = crate::dialog_frame::set_finger_sized(ui.ctx(), true);
    egui::ScrollArea::vertical().id_salt(("settings-rows", open)).auto_shrink([false, false]).show_following(&mut inner, |ui| {
        let s = ui.spacing_mut();
        s.item_spacing = vec2(10.0, 10.0);
        s.interact_size = vec2(44.0, 36.0);
        s.button_padding = vec2(12.0, 6.0);
        s.icon_width = 22.0;
        s.icon_width_inner = 13.0;
        s.icon_spacing = 10.0;
        s.combo_height = 480.0;
        for (style, size) in [(egui::TextStyle::Body, 14.5), (egui::TextStyle::Button, 14.5)] {
            if let Some(f) = ui.style_mut().text_styles.get_mut(&style) {
                f.size = size;
            }
        }
        ui.add_space(14.0);
        ui.set_width((ui.available_width() - 12.0).max(120.0));
        for tab in section.tabs {
            if *tab == asked {
                let s = &mut app.modern_sheets.settings.scrolled_to;
                if s.0 != asked {
                    *s = (asked.to_string(), 0);
                }
                if s.1 < 3 {
                    s.1 += 1;
                    if section.tabs.first() != Some(tab) {
                        ui.scroll_to_cursor(Some(egui::Align::TOP));
                    }
                }
            }
            let body = |ui: &mut egui::Ui| {
                crate::dialog_frame::group_begin(ui, None);
                if stacked && *tab == "shortcuts" {
                    ui.label(egui::RichText::new(crate::i18n::tr("Keyboard shortcuts are edited on a wider screen.")).color(t.text_label));
                    return;
                }
                crate::panels::settings::tab_body(app, ui, &t, tab);
            };
            if stacked {
                crate::dialog_frame::stacked_form(ui, 120.0, body);
            } else {
                crate::dialog_frame::form(ui, 190.0, body);
            }
            ui.add_space(6.0);
        }
        ui.add_space(48.0);
    });
    crate::dialog_frame::set_finger_sized(ui.ctx(), was);
}

#[cfg(test)]
pub(crate) fn reveal(h: &mut crate::headless::Headless, id: &str) {
    use std::time::Duration;
    let t = Duration::from_secs(10);
    let find = |h: &crate::headless::Headless, w: &str| h.app.widgets.iter().rev().find(|(i, _)| i == w).map(|(_, r)| *r);
    for _ in 0..40 {
        h.step();
        let Some(rows) = find(h, "settings:rows") else { panic!("Settings' rows are not on screen") };
        let dy = match find(h, id) {
            Some(w) if w.top() >= rows.top() + 4.0 && w.bottom() <= rows.bottom() - 4.0 => {
                let mut last = w;
                for _ in 0..30 {
                    for _ in 0..3 {
                        h.step();
                    }
                    let Some(now) = find(h, id) else { break };
                    let still = (now.top() - last.top()).abs() <= 2.0;
                    last = now;
                    if still {
                        if now.top() >= rows.top() + 4.0 && now.bottom() <= rows.bottom() - 4.0 {
                            return;
                        }
                        break;
                    }
                }
                continue;
            }
            Some(w) => (rows.top() + 120.0 - w.center().y).clamp(-500.0, 500.0),
            None => -300.0,
        };
        let r = h.request("ui.hoverWidget", serde_json::json!({"id": "settings:rows", "fx": 0.9, "fy": 0.5}), t);
        assert_eq!(r["ok"], true, "{r}");
        let r = h.request("ui.scroll", serde_json::json!({"dy": dy}), t);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..8 {
            h.step();
        }
    }
    panic!("{id} never came into view in Settings");
}

#[cfg(test)]
mod tests {

    #[test]
    fn sections_match_the_settings_window_s_tabs() {
        let tabs = crate::panels::settings::TABS;
        assert_eq!(super::SECTIONS.len(), tabs.len(), "one section per tab");
        for (s, (id, label)) in super::SECTIONS.iter().zip(tabs) {
            assert_eq!((s.key, s.label), (*id, *label), "same key and name, in the tab row's order");
            assert_eq!(s.tabs, &[*id], "the section shows exactly its tab's rows");
        }
    }
}
