use egui::{Align2, Color32, Context, Order, Rect, Stroke, StrokeKind, vec2};

use crate::LccApp;
use crate::theme::Tokens;

#[derive(Default, Debug, PartialEq)]
pub struct Sorted {
    /// Face models (`.onnx`): the first opens the licence dialog.
    pub models: Vec<String>,

    pub presets: Vec<String>,

    /// Catalog entry files (`<name>.<catalog_ext>`): the first opens as the library, never imported as a photo.
    pub catalogs: Vec<String>,

    pub photos: Vec<String>,
}

pub fn classify(paths: Vec<String>) -> Sorted {
    let (models, rest): (Vec<String>, Vec<String>) = paths.into_iter().partition(|p| crate::is_model_file(p));
    let (catalogs, rest): (Vec<String>, Vec<String>) = rest.into_iter().partition(|p| lcc_engine::import::is_catalog_entry(p));
    let (presets, photos) = crate::split_presets(rest);
    Sorted { models, presets, catalogs, photos }
}

fn lines(app: &LccApp, ctx: &Context, paths: Vec<String>, unknown: bool) -> Vec<String> {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::panels::plugins::would_take_drop(ctx, &paths) {
        return vec![crate::i18n::tr("Drop to install the plug-in").to_string()];
    }
    #[cfg(target_arch = "wasm32")]
    let _ = ctx;
    // the web build's own drop path still refuses while a dialog is open
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(app.ui.dialog, Some(crate::state::Dialog::Import { .. })) {
        let drop = classify(paths.clone());
        if !drop.photos.is_empty() && drop.models.is_empty() && drop.presets.is_empty() {
            return vec![
                if app.lightroom.is_some() {
                    crate::i18n::tr("Finish the catalog import before adding photos")
                } else if crate::import::running(app) {
                    crate::i18n::tr("An import is running. Drop photos when it has finished")
                } else {
                    crate::i18n::tr("Drop to replace the import source")
                }
                .to_string(),
            ];
        }
    }
    if app.ui.dialog.is_some() {
        return vec![crate::i18n::tr("Close the open dialog to drop files here").to_string()];
    }
    let drop = classify(paths);
    if !drop.catalogs.is_empty() {
        let busy = crate::catalog_ui::enabled(app, "catalog.open") == Some(false);
        return vec![crate::i18n::tr(if busy { "Finish the catalog import before adding photos" } else { "Open Catalog…" }).to_string()];
    }
    let mut out = Vec::new();
    if !drop.models.is_empty() {
        out.push(crate::i18n::tr("Drop to open the face model").to_string());
    }
    let plural = |n: usize| if n == 1 { "" } else { "s" };

    let waiting = crate::panels::library_problem::holds_drops(app) && !cfg!(target_arch = "wasm32");
    if !drop.presets.is_empty() && waiting {
        out.push(crate::i18n::tr("Open a catalog first, then drop the presets again").to_string());
    } else if !drop.presets.is_empty() {
        let n = drop.presets.len();
        out.push(crate::i18n::tr_format!("Drop to import {n} preset{}", plural(n), n = n));
    }
    if !drop.photos.is_empty() && waiting {
        out.push(crate::i18n::tr("The photos are imported once a catalog is open").to_string());
    } else if !drop.photos.is_empty() && app.lightroom.is_some() && !cfg!(target_arch = "wasm32") {
        out.push(crate::i18n::tr("Finish the catalog import before adding photos").to_string());
    } else if !drop.photos.is_empty() && crate::import::running(app) && !cfg!(target_arch = "wasm32") {
        out.push(crate::i18n::tr("An import is running. Drop photos when it has finished").to_string());
    } else if !drop.photos.is_empty() {
        let n = drop.photos.len();

        if app.ui.settings.import_dropped_directly || cfg!(target_arch = "wasm32") {
            out.push(crate::i18n::tr_format!("Drop to import {n} item{}", plural(n), n = n));
        } else {
            out.push(crate::i18n::tr_format!("Drop to review {n} item{} for import", plural(n), n = n));
        }
    }
    if out.is_empty() || unknown {
        out.push(crate::i18n::tr("Drop to import").to_string());
    }
    out
}

pub fn show(app: &LccApp, ctx: &Context) {
    let count = ctx.input(|i| i.raw.hovered_files.len());
    // a file dialog is open: the window behind it takes no drop, so it doesn't offer one
    if count == 0 || crate::pick::any_open(app) {
        return;
    }
    let known: Vec<String> = ctx.input(|i| {
        i.raw.hovered_files.iter().filter_map(|f| f.path.as_ref()).map(|p| p.to_string_lossy().to_string()).filter(|p| !p.is_empty()).collect()
    });
    let lines = lines(app, ctx, known.clone(), known.len() < count);
    let t = Tokens::get(ctx);
    let screen = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(Order::Tooltip, egui::Id::new("drop-overlay")));
    painter.rect_filled(screen, 0.0, Color32::from_black_alpha(150));
    painter.rect_stroke(screen.shrink(10.0), 12.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    let galleys: Vec<_> = lines.into_iter().map(|l| painter.layout(l, t.semibold(18.0), t.text, (screen.width() - 120.0).max(200.0))).collect();
    let (w, h) = galleys.iter().fold((0.0f32, 0.0f32), |(w, h), g| (w.max(g.size().x), h + g.size().y + 8.0));
    let card = Rect::from_center_size(screen.center(), vec2(w + 64.0, h + 40.0));
    painter.rect_filled(card, 10.0, t.chrome);
    painter.rect_stroke(card, 10.0, Stroke::new(1.0, t.accent), StrokeKind::Inside);
    let mut y = card.top() + 24.0;
    for g in galleys {
        let at = egui::pos2(card.center().x, y);
        let height = g.size().y;
        painter.galley(Align2::CENTER_TOP.anchor_size(at, g.size()).min, g, t.text);
        y += height + 8.0;
    }
    crate::widgets::register(ctx, "dropOverlay", card);
    ctx.request_repaint();
}
