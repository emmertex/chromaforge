use egui::Rect;
use serde_json::json;

use super::EmptyAction;
use crate::LccApp;
use crate::shortcuts::Keymap;
use crate::state::ViewMode;

pub fn is_empty(session: &lcc_engine::Session) -> bool {
    !session.catalog.photos().any(|p| p.in_library())
}

pub fn shown(session: &lcc_engine::Session) -> bool {
    use lcc_engine::LibrarySource;
    !matches!(session.source, LibrarySource::Folder | LibrarySource::RecentlyDeleted) && is_empty(session)
}

pub fn open_on_empty_library(app: &mut LccApp) {
    if is_empty(&app.session) {
        if app.ui.view != ViewMode::SquareGrid {
            app.ui.view = ViewMode::PhotoGrid;
        }
        app.ui.left_panel = true;
    }
}

/// Command the Import Photos… button runs and whose shortcut the hint shows: one constant, so the hint never names
/// another command's key (File ▸ Import…, `dialog.import`, differs: it opens the Import tab/dialog, not a photo ask).
const IMPORT_PHOTOS_COMMAND: &str = "file.addPhotos";

/// Line under the buttons: dropping works anywhere in the window; the shortcut is the Import Photos… command's current
/// binding (none unless the user set one), written as menus write it.
pub fn hint(keymap: &Keymap, mac: bool) -> String {
    let drop = if cfg!(target_arch = "wasm32") {
        crate::i18n::tr("or drop photos into this window")
    } else {
        crate::i18n::tr("or drop photos and folders into this window")
    };
    match crate::shortcuts::shortcut_of(keymap, IMPORT_PHOTOS_COMMAND) {
        Some(sc) => format!("{drop} · {}", crate::menubar::shortcut_text(sc, mac)),
        None => drop.to_string(),
    }
}

const IMPORT_PHOTOS: EmptyAction = EmptyAction { command: IMPORT_PHOTOS_COMMAND, label: "Import Photos…", widget: "button:emptyImportPhotos" };
const IMPORT_LIGHTROOM: EmptyAction =
    EmptyAction { command: "file.importLightroom", label: "Import Lightroom or Capture One Catalog…", widget: "button:emptyImportLightroom" };

const IMPORT_FOLDER: EmptyAction = EmptyAction { command: "file.addFolder", label: "Import Folder…", widget: "button:emptyImportFolder" };
const CAMERA_ROLL: EmptyAction = EmptyAction { command: "file.addCameraRoll", label: "Camera Roll", widget: "button:emptyCameraRoll" };

pub fn show(app: &mut LccApp, ui: &mut egui::Ui, rect: Rect) {
    let touch = crate::modern::on(app);
    let actions: Vec<EmptyAction> = if touch {
        let mut a = vec![IMPORT_PHOTOS, IMPORT_FOLDER];
        if app.services.camera_roll.is_some() {
            a.push(CAMERA_ROLL);
        }
        a
    } else if cfg!(target_arch = "wasm32") {
        vec![IMPORT_PHOTOS]
    } else {
        vec![IMPORT_PHOTOS, IMPORT_LIGHTROOM]
    };
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let hint = (!touch).then(|| hint(&app.ui.settings.keymap, mac));
    let clicked = super::empty_state_sized(
        ui,
        rect,
        "Your catalog is empty",
        "Photos you import show up here. Nothing is copied or moved unless you choose to.",
        &actions,
        hint.as_deref(),
        touch,
    );
    if let Some(command) = clicked
        && let Err(e) = app.run(command, json!({}))
    {
        app.toast_error(ui.ctx(), e);
    }
}
