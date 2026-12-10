//! A library with no photos yet: what the grid and the Detail view show instead of a dead end,
//! with Import Photos… and Import Lightroom or Capture One Catalog… as buttons, and the view it opens on.

use egui::Rect;
use serde_json::json;

use super::EmptyAction;
use crate::LccApp;
use crate::shortcuts::Keymap;
use crate::state::ViewMode;

/// The library holds no photos: none, or only ones in Recently Deleted or browsed under Local.
pub fn is_empty(session: &lcc_engine::Session) -> bool {
    !session.catalog.photos().any(|p| p.in_library())
}

/// What is shown is the empty library: not a folder browsed under Local nor Recently Deleted,
/// whose photos aren't in the library but are on screen.
pub fn shown(session: &lcc_engine::Session) -> bool {
    use lcc_engine::LibrarySource;
    !matches!(session.source, LibrarySource::Folder | LibrarySource::RecentlyDeleted) && is_empty(session)
}

/// At launch, an empty library opens on a grid with the sidebar, where the way in is (Detail had
/// only "Choose a photo in the grid" to say). Square Grid stays as it is; a library with photos
/// opens as left. The desktop host calls this before it notes what its settings file holds, so
/// the switch isn't saved for its own sake.
pub fn open_on_empty_library(app: &mut LccApp) {
    if is_empty(&app.session) {
        if app.ui.view != ViewMode::SquareGrid {
            app.ui.view = ViewMode::PhotoGrid;
        }
        app.ui.left_panel = true;
    }
}

/// The command the Import Photos… button runs, and the one whose shortcut the hint shows: one
/// constant, so the hint never names the key of another command (File ▸ Import…, `dialog.import`,
/// is a different one: it opens the Import tab or dialog rather than asking for photos).
const IMPORT_PHOTOS_COMMAND: &str = "file.addPhotos";

/// The line under the buttons: dropping works anywhere in the window, and the shortcut is the
/// one the Import Photos… button's command is bound to now (none, unless the user gave it one),
/// written as menus write it.
pub fn hint(keymap: &Keymap, mac: bool) -> String {
    // the browser build reads dropped files, not folders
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

/// The empty library's message and buttons, centred in `rect`. A click runs the command as its
/// menu item does; a refusal shows as a toast.
pub fn show(app: &mut LccApp, ui: &mut egui::Ui, rect: Rect) {
    let touch = crate::modern::on(app);
    let actions: Vec<EmptyAction> = if touch {
        // fingers, not a keyboard or drag and drop: the ways in the touch Library's Import offers
        let mut a = vec![IMPORT_PHOTOS, IMPORT_FOLDER];
        if app.services.camera_roll.is_some() {
            a.push(CAMERA_ROLL);
        }
        a
    } else if cfg!(target_arch = "wasm32") {
        // the browser build can't read a Lightroom catalog from disk: only offer what works there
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
