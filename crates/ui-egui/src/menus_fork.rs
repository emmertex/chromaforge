use serde_json::{Value, json};

use super::UiCommand;
use crate::LccApp;
use crate::pick::{PickRequest, Picked};
use crate::state::{Dialog, ViewMode};

pub(super) fn commands() -> impl Iterator<Item = &'static UiCommand> {
    crate::module::SHELL_COMMANDS
        .iter()
        .chain(EDIT_SECTIONS)
        .chain(SECTION_KEY_COMMANDS)
        .chain(crate::map::COMMANDS)
        .chain(crate::print_ui::COMMANDS)
        .chain(crate::creations_ui::COMMANDS)
        .chain(PLUGIN_COMMANDS)
        .chain(crate::timelapse_ui::COMMANDS)
        .chain(crate::run_presets_ui::COMMANDS)
        .chain(crate::email_photo::COMMANDS)
        .chain(crate::panels::filterbar::COMMANDS)
        .chain(crate::import_report::COMMANDS)
        .chain(crate::duplicates_ui::COMMANDS)
        .chain(crate::comments_ui::COMMANDS)
        .chain(crate::face_menu::COMMANDS)
        .chain(crate::modern::COMMANDS)
        .chain(crate::modern_library::COMMANDS)
        .chain(crate::modern_sheets::COMMANDS)
        .chain(crate::choose::COMMANDS)
        .chain(GRADING_COMMANDS)
        .chain(PUBLISH_COMMANDS)
        .chain(WINDOW_COMMANDS)
        .chain(crate::tool_profiles::COMMANDS)
        .chain(crate::overlay_commands::COMMANDS)
        .chain(crate::help_link::COMMANDS)
        .chain(crate::onboarding::COMMANDS)
        .chain(crate::video_ui::COMMANDS)
        .chain(crate::lrc_menus::SOON_COMMANDS.iter())
}

/// ⌘1–⌘9: the nth section of the right column on screen ([`crate::module::run_section_at`]). By position, not by name,
/// so the keys follow the panels' order.
const SECTION_KEY_COMMANDS: &[UiCommand] = &[
    ("view.section1", "Right Panel Section 1", Some("Cmd+1"), ""),
    ("view.section2", "Right Panel Section 2", Some("Cmd+2"), ""),
    ("view.section3", "Right Panel Section 3", Some("Cmd+3"), ""),
    ("view.section4", "Right Panel Section 4", Some("Cmd+4"), ""),
    ("view.section5", "Right Panel Section 5", Some("Cmd+5"), ""),
    ("view.section6", "Right Panel Section 6", Some("Cmd+6"), ""),
    ("view.section7", "Right Panel Section 7", Some("Cmd+7"), ""),
    ("view.section8", "Right Panel Section 8", Some("Cmd+8"), ""),
    ("view.section9", "Right Panel Section 9", Some("Cmd+9"), ""),
];

/// The Publish button of a published collection on screen (`panels::publish::now`).
const PUBLISH_COMMANDS: &[UiCommand] = &[("publish.now", "Publish", None, ""), ("dialog.publishService", "Publish Service Settings…", None, "")];

const GRADING_COMMANDS: &[UiCommand] = &[("view.gradingMode", "Grading Mode", Some("Cmd+Shift+G"), "Window>Grading Mode")];

const WINDOW_COMMANDS: &[UiCommand] = &[
    ("app.backgroundClicks", "Click Through", None, ""),
    ("view.masksDetached", "Detach Mask List", None, ""),
    ("app.externalControl", "External Control", None, ""),
];

const EDIT_SECTIONS: &[UiCommand] = &[
    ("section.levels", "Levels", None, ""),
    ("section.toneEq", "Tone Equalizer", None, ""),
    ("section.curve", "Tone Curve", None, ""),
    ("section.mixer", "Color Mixer", None, ""),
    ("section.grading", "Color Grading", None, ""),
    ("section.primaries", "Primaries", None, ""),
    ("section.hsl", "HSL Curves", None, ""),
    ("section.lensBlur", "Lens Blur", None, ""),
    ("section.geometry", "Transform", None, ""),
    ("section.pluginFilters", "Plug-in Filters", None, ""),
];

#[cfg(not(target_arch = "wasm32"))]
const PLUGIN_COMMANDS: &[UiCommand] = &[
    ("plugins.manager", "Plug-in Manager…", Some("Cmd+Alt+Shift+,"), "File>Plug-ins"),
    ("plugins.marketplace", "Plug-in Marketplace…", None, "File>Plug-ins"),
    ("plugins.marketplaceLink", "Open Marketplace Link", None, ""),
    ("plugins.install", "Install Plug-in…", None, ""),
    ("plugins.runItem", "Run Plug-in Command", None, ""),
    ("plugins.page", "Plug-in Settings", None, ""),
    ("plugins.showFolder", "Show Plug-ins Folder", None, ""),
    ("plugins.openLink", "Open Plug-in Link", None, ""),
];
#[cfg(target_arch = "wasm32")]
const PLUGIN_COMMANDS: &[UiCommand] = &[];

pub(super) fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if let Some(c) = crate::lrc_menus::coming_soon(id) {
        return Some(Err(format!("{} is coming soon", c.label)));
    }
    if let Some(r) = crate::module::run(app, id, p) {
        return Some(r);
    }
    // `{service?}` (an id or name): Edit Settings… for that service; none: Set Up Publish Service…
    if id == "dialog.publishService" {
        #[cfg(not(target_arch = "wasm32"))]
        return Some(crate::panels::publish::open_dialog_for(app, p));
        #[cfg(target_arch = "wasm32")]
        return Some(Err("publishing needs the desktop app".into()));
    }
    if id == "publish.now" {
        #[cfg(not(target_arch = "wasm32"))]
        return Some(crate::panels::publish::now(app));
        #[cfg(target_arch = "wasm32")]
        return Some(Err("publishing needs the desktop app".into()));
    }
    if let Some(r) = crate::catalog_ui::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::tool_profiles::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::modern::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::modern_library::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::modern_sheets::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::choose::run(app, id, p) {
        return Some(r);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = crate::panels::plugins::run(app, id, p) {
        return Some(r);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = crate::panels::marketplace::run(app, id, p) {
        return Some(r);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = crate::panels::connections::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::timelapse_ui::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::run_presets_ui::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::email_photo::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::panels::filterbar::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::face_menu::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::import_report::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::duplicates_ui::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::comments_ui::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::libtools::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::overlay_commands::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::help_link::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::onboarding::run(app, id, p) {
        return Some(r);
    }
    if let Some(r) = crate::video_ui::run(app, id, p) {
        return Some(r);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = crate::panels::tether_bar::run(app, id, p) {
        return Some(r);
    }
    if let Some(n) = id.strip_prefix("view.section").and_then(|n| n.parse::<usize>().ok()) {
        crate::module::run_section_at(app, n);
        return Some(Ok(Value::Null));
    }
    Some(match id {
        "section.levels"
        | "section.toneEq"
        | "section.lensBlur"
        | "section.curve"
        | "section.mixer"
        | "section.grading"
        | "section.primaries"
        | "section.hsl"
        | "section.geometry"
        | "section.pluginFilters" => {
            let sec = &id["section.".len()..];
            crate::module::run_section(app, sec, p.get("solo").and_then(Value::as_bool) == Some(true));
            Ok(Value::Null)
        }
        "app.backgroundClicks" => {
            if !cfg!(target_os = "macos") {
                return Some(Err("app.backgroundClicks: the choice is only on macOS; other systems always pass the click on".into()));
            }
            match p.get("accept") {
                None | Some(Value::Null) => {}
                Some(Value::Bool(accept)) => app.ui.settings.accept_background_clicks = *accept,
                Some(v) => return Some(Err(format!("app.backgroundClicks: accept must be true or false, not {v}"))),
            }
            Ok(json!({"accept": app.ui.settings.accept_background_clicks}))
        }
        "app.externalControl" => crate::control_channel::command(app, p),
        "view.masksDetached" => {
            match p.get("on") {
                None | Some(Value::Null) => app.ui.settings.masks_detached = !app.ui.settings.masks_detached,
                Some(Value::Bool(on)) => app.ui.settings.masks_detached = *on,
                Some(v) => return Some(Err(format!("view.masksDetached: on must be true or false, not {v}"))),
            }
            Ok(json!({"on": app.ui.settings.masks_detached}))
        }
        "view.gradingMode" => {
            let mode = match p.get("mode") {
                None | Some(Value::Null) => app.ui.settings.grading_mode.next(),
                Some(v) => match v.as_str().and_then(crate::state::GradingMode::parse) {
                    Some(m) => m,
                    None => return Some(Err(format!("view.gradingMode: unknown mode {v} (eboda|witchcraft)"))),
                },
            };
            app.ui.settings.grading_mode = mode;
            Ok(json!({"mode": mode.id()}))
        }
        "view.colorReadout" | "view.colorReadoutRgb" | "view.colorReadoutHsl" | "view.colorReadoutLab" => {
            use crate::color_readout::ColorReadout;
            let format = match (id, p.get("format")) {
                ("view.colorReadoutRgb", _) => ColorReadout::Rgb,
                ("view.colorReadoutHsl", _) => ColorReadout::Hsl,
                ("view.colorReadoutLab", _) => ColorReadout::Lab,
                (_, None | Some(Value::Null)) => app.ui.settings.color_readout.next(),
                (_, Some(v)) => match v.as_str().and_then(ColorReadout::parse) {
                    Some(f) => f,
                    None => return Some(Err(format!("view.colorReadout: unknown format {v} (rgb|hsl|lab)"))),
                },
            };
            app.ui.settings.color_readout = format;
            Ok(json!({"format": format.id()}))
        }
        "view.zoomLevel" => {
            const LEVELS: &str = "fit, fill, 1:16, 1:8, 1:4, 1:3, 1:2, 2:3, 1:1, 2:1, 3:1, 4:1, 8:1 or 16:1";
            let Some(level) = p.get("level").and_then(Value::as_str) else {
                return Some(Err(format!("view.zoomLevel: level is required ({LEVELS})")));
            };
            // chosen as in the zoom control: Fit / Fill set its Fit/Fill choice, a level its percentage
            // choice (what a click on the photo then zooms to), 1:1 its 100 % button
            let Some(z) = app.ui.choose_zoom_level(level) else {
                return Some(Err(format!("view.zoomLevel: unknown level `{level}` ({LEVELS})")));
            };
            if z == crate::state::Zoom::Fit {
                app.crop_hold = None;
            }
            app.ui.zoom = z;
            app.ui.zoom_anim = true;
            Ok(json!({"zoom": z}))
        }
        "dialog.viewOptions" => {
            app.ui.dialog = Some(Dialog::ViewOptions);
            Ok(Value::Null)
        }
        "view.cellCompact" | "view.cellExpanded" => {
            let style = if id == "view.cellCompact" { "compact" } else { "expanded" };
            let r = app.run("view.gridCellStyle", json!({"style": style}));
            if r.is_ok() && !matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid) {
                app.ui.view = ViewMode::SquareGrid;
                app.ui.grid_style = ViewMode::SquareGrid;
            }
            r
        }
        "view.cellIndex" => {
            let on = !app.ui.lib.cell_index;
            app.run("view.gridCellStyle", json!({"index": on}))
        }
        "view.cellBadges" => {
            let on = !app.ui.lib.cell_badges;
            app.run("view.gridCellStyle", json!({"badges": on}))
        }
        "view.thumbLarger" | "view.thumbSmaller" => {
            let k = if id == "view.thumbLarger" { 1.15 } else { 1.0 / 1.15 };
            app.ui.thumb_size = (app.ui.thumb_size * k).clamp(crate::panels::grid::thumb_min(app), 480.0);
            Ok(json!({"thumbSize": app.ui.thumb_size}))
        }
        "library.first" | "library.last" => {
            let vis = app.session.visible_cloned();
            let pick = if id == "library.first" { vis.first() } else { vis.last() };
            match pick {
                Some(pid) => app.run("library.select", json!({"ids": [pid.0]})).map(|_| json!({"active": pid.0})),
                None => Ok(json!({"active": null})),
            }
        }
        "spot.cycleMode" => {
            let cur = app.session.active_spot.and_then(|i| {
                let d = app.session.active().and_then(|a| app.session.develop_of(a))?;
                d.spots.get(i).map(|s| (i, s.mode))
            });
            match cur {
                None => Err("select a spot first".to_string()),
                Some((i, mode)) => {
                    let next = match mode {
                        lcc_develop::SpotMode::Remove => "heal",
                        lcc_develop::SpotMode::Heal => "clone",
                        lcc_develop::SpotMode::Clone => "fill",
                        lcc_develop::SpotMode::Fill
                        | lcc_develop::SpotMode::Generate
                        | lcc_develop::SpotMode::Flat
                        | lcc_develop::SpotMode::Cable => "remove",
                    };
                    app.run("spot.update", json!({"index": i, "mode": next})).map(|_| json!({"mode": next}))
                }
            }
        }
        "app.keymapSet" => crate::shortcuts::choose_set(app, p),
        "app.keymapExport" => {
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => x.to_string(),
                None => {
                    let name = format!("{} Keymap.json", lcc_brand::DISPLAY_NAME);
                    let req = PickRequest::save(crate::i18n::tr("Export Keymap"), crate::i18n::tr("Keymap"), &["json"], name);
                    match crate::pick::ask(app, id, p, "path", req, |_| None) {
                        Picked::Now(v) => match v.into_iter().next() {
                            Some(x) => x,
                            None => return Some(Ok(Value::Null)),
                        },
                        Picked::Later => return Some(Ok(Value::Null)),
                        Picked::Unavailable => return Some(Err("no file dialog on this platform: pass {path}".into())),
                    }
                }
            };
            crate::shortcuts::export_file(app, &path)
        }
        "app.keymapImport" => {
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => x.to_string(),
                None => {
                    let req = PickRequest::file(crate::i18n::tr("Import Keymap"), crate::i18n::tr("Keymap"), &["json"]);
                    match crate::pick::ask(app, id, p, "path", req, |_| None) {
                        Picked::Now(v) => match v.into_iter().next() {
                            Some(x) => x,
                            None => return Some(Ok(Value::Null)),
                        },
                        Picked::Later => return Some(Ok(Value::Null)),
                        Picked::Unavailable => return Some(Err("no file dialog on this platform: pass {path}".into())),
                    }
                }
            };
            crate::shortcuts::import_file(app, &path)
        }
        _ => return None,
    })
}

pub(crate) fn updates_disabled_by_env() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_engine::update::disabled_by_env()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

#[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
fn publish_now_enabled(app: &LccApp) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    return crate::panels::publish::now_enabled(app);
    #[cfg(target_arch = "wasm32")]
    false
}

pub(super) fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    if crate::lrc_menus::is_coming_soon(id) {
        return Some(false);
    }

    if id == "app.checkForUpdates" && updates_disabled_by_env() {
        return Some(false);
    }
    crate::module::enabled(app, id)
        .or_else(|| crate::catalog_ui::enabled(app, id))
        .or_else(|| crate::choose::enabled(app, id))
        .or_else(|| crate::timelapse_ui::enabled(app, id))
        .or_else(|| crate::run_presets_ui::enabled(app, id))
        .or_else(|| crate::email_photo::enabled(app, id))
        .or_else(|| crate::import_report::enabled(app, id))
        .or_else(|| crate::duplicates_ui::enabled(app, id))
        .or_else(|| crate::comments_ui::enabled(app, id))
        .or_else(|| crate::face_menu::enabled(app, id))
        .or_else(|| crate::video_ui::enabled(app, id))
        .or_else(|| (id == "publish.now").then(|| publish_now_enabled(app)))
        // the choice exists only on macOS
        .or_else(|| (id == "app.backgroundClicks").then_some(cfg!(target_os = "macos")))
        // only where the host can open a control port
        .or_else(|| (id == "app.externalControl").then(|| app.services.control_listener.is_some()))
}
