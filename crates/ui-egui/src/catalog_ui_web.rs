use serde_json::Value;

use crate::LccApp;

#[derive(Clone, Debug, PartialEq)]
pub enum CatalogDialog {}

#[derive(Default)]
pub struct CatalogUi {
    pub dialog: Option<CatalogDialog>,
}

pub fn run(_: &mut LccApp, _: &str, _: &Value) -> Option<Result<Value, String>> {
    None
}

pub fn enabled(_: &LccApp, id: &str) -> Option<bool> {
    (id.starts_with("catalog.")
        || matches!(
            id,
            "dialog.catalogSettings" | "dialog.restoreCatalog" | "dialog.exportCatalog" | "dialog.importCatalog" | crate::legacy::IMPORT_LIBRARY_ID
        ))
    .then_some(false)
}

pub fn show(_: &mut LccApp, _: &egui::Context) {}

/// The browser keeps one catalog, with no backup schedule to give it.
pub(crate) fn is_new_catalog(_: &std::path::Path) -> bool {
    false
}

pub(crate) fn apply_new_catalog_defaults(_: &mut LccApp, _: &std::path::Path) {}
