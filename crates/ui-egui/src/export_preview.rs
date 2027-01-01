use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use egui::{Id, TextureHandle, TextureId};
use lcc_engine::activity::Cancel;
use lcc_engine::export::ExportOptions;

use crate::LccApp;
use crate::panels::dialogs::ExportForm;
use crate::theme::Tokens;

const CAPTION_H: f32 = 22.0;

pub(crate) const WIDGET: &str = "image:exportPreview";

pub(crate) const NOTE: &str = "label:exportPreviewNote";

pub(crate) const CAPTION: &str = "label:exportPreviewSize";

pub(crate) const KIND: &str = "exportPreview";

pub(crate) const WIDTH: f32 = 380.0;

pub(crate) const HDR_SLOT: u8 = 3;

const BASE: &str = "export-preview-base";
const SHOWN: &str = "export-preview-shown";
const FIT: &str = "export-preview-fit";
const FIT_ERROR: &str = "export-preview-fit-error";
const STATE: &str = "export-preview-state";
const RENDERS: &str = "export-preview-renders";
const SEEN: &str = "export-preview-seen";

const DEBOUNCE: f64 = 0.15;

const OFF_IN_FILE: &str = "HDR output is off: turn it on under File Settings to write HDR files.";
pub(crate) const FORMAT_IS_SDR: &str = "This format can't carry HDR: JPEG, AVIF, PNG, JPEG XL or 32-bit TIFF can.";
const PHOTO_IS_SDR: &str = "This photo has no HDR edit.";
const DISPLAY_OFF: &str = "HDR display is off: turn it on under Settings ▸ Display (it applies at the next launch).";
const PREVIEW_OFF: &str = "HDR Preview is off: turn it on under View ▸ Loupe Info ▸ HDR Preview.";
const SDR_OF_HDR: &str = "Showing the SDR rendition, as SDR displays show this file.";
pub(crate) const FILE_COPIED: &str = "The file is exported unchanged: the preview shows the photo as developed.";
pub(crate) const VIDEO: &str = "A video clip is exported as a movie: the preview shows a still of the frame.";
const TASK: &str = lcc_brand::msgid("Rendering export preview");

type Shared<T> = Arc<Mutex<T>>;

struct Frame {
    sdr: lcc_raster::Rgba8,
    hdr: Option<lcc_raster::Rgb32f>,
}

enum Stage {
    Running,
    Done(Result<Arc<Frame>, String>),
}

#[derive(Clone)]
enum Phase {
    Waiting,

    Running(Base),
}

#[derive(Clone)]
struct Base {
    state: Shared<Stage>,
    cancel: Arc<AtomicBool>,
}

pub(crate) struct Fitted {
    pub(crate) sdr: lcc_raster::Rgba8,
    hdr: Option<lcc_raster::Rgb32f>,
    pub(crate) of: [usize; 2],
}

type Fit = (u64, [usize; 2], Shared<Option<Result<Arc<Fitted>, String>>>);

pub(crate) struct Shown {
    pub(crate) key: u64,
    fit: [usize; 2],
    sdr: TextureHandle,
    pub(crate) fitted: Arc<Fitted>,
    hdr: Option<TextureId>,
    headroom: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hdr {
    Shown,
    Not(&'static str),
}

fn lock<T>(m: &Shared<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn edited_in_hdr(app: &LccApp, id: lcc_catalog::PhotoId) -> bool {
    app.session.catalog.photo(id).is_some_and(|p| p.develop.hdr.enabled)
}

pub(crate) fn hdr_state(app: &LccApp, id: lcc_catalog::PhotoId, opts: &ExportOptions) -> Hdr {
    if !opts.hdr {
        return Hdr::Not(OFF_IN_FILE);
    }
    let carries = ExportOptions { format: opts.format, bit_depth: opts.bit_depth, hdr: true, ..Default::default() }.hdr_output();
    if !carries {
        return Hdr::Not(FORMAT_IS_SDR);
    }
    if !edited_in_hdr(app, id) {
        return Hdr::Not(PHOTO_IS_SDR);
    }

    if app.hdr_headroom.is_none() {
        return Hdr::Not(if app.ui.settings.hdr_display { crate::panels::edit::HDR_SDR_WINDOW_NOTE } else { DISPLAY_OFF });
    }
    if !app.ui.hdr_preview {
        return Hdr::Not(PREVIEW_OFF);
    }
    Hdr::Shown
}

pub(crate) fn picture_opts(o: &ExportOptions) -> ExportOptions {
    ExportOptions {
        format: o.format,
        resize: o.resize,
        sharpen: o.sharpen,
        sharpen_amount: o.sharpen_amount,
        watermark: o.watermark.clone(),
        color_space: o.color_space,
        bit_depth: o.bit_depth,
        hdr: o.hdr,
        hdr_mode: o.hdr_mode,
        jxl_lossless: o.jxl_lossless,
        webp_lossless: o.webp_lossless,
        ..Default::default()
    }
}

fn key_of(app: &LccApp, id: lcc_catalog::PhotoId, o: &ExportOptions, want_hdr: bool) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (id, app.session.catalog.revision, want_hdr, picture_opts(o).to_json().to_string()).hash(&mut h);
    h.finish()
}

fn request(app: &mut LccApp, ctx: &egui::Context, id: lcc_catalog::PhotoId, o: &ExportOptions, want_hdr: bool) -> Option<(u64, Phase)> {
    if app.session.activity.list().iter().any(|t| t.batch && t.kind == "export") {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        return None;
    }
    let key = key_of(app, id, o, want_hdr);
    let had = ctx.data(|d| d.get_temp::<(u64, Base)>(Id::new(BASE)));
    if let Some((_, base)) = had.as_ref().filter(|(k, _)| *k == key) {
        return Some((key, Phase::Running(base.clone())));
    }

    let now = ctx.input(|i| i.time);
    let since = ctx.data_mut(|d| {
        let seen = d.get_temp_mut_or_default::<(u64, f64)>(Id::new(SEEN));
        if seen.0 != key || seen.1 > now {
            *seen = (key, now);
        }
        seen.1
    });
    if now - since < DEBOUNCE {
        return Some((key, Phase::Waiting));
    }
    if let Some((_, old)) = &had {
        old.cancel.store(true, Ordering::Relaxed);
    }
    let base = Base { state: Arc::new(Mutex::new(Stage::Running)), cancel: Arc::new(AtomicBool::new(false)) };
    ctx.data_mut(|d| {
        let n = d.get_temp_mut_or_default::<u64>(Id::new(RENDERS));
        *n = n.saturating_add(1);
    });
    ctx.data_mut(|d| d.insert_temp(Id::new(BASE), (key, base.clone())));
    // (no ✕: a stopped render leaves no result, and the preview would wait for one that never comes)
    let guard = app.session.activity.start(KIND, TASK, Cancel::Drop("a preview render that writes nothing; a newer one replaces it"));
    let prepared = lcc_engine::export::prepare_preview(&mut app.session, id, o);
    let started = std::thread::Builder::new().name("lc-export-preview".into()).spawn({
        let (state, cancel, ctx) = (Arc::clone(&base.state), Arc::clone(&base.cancel), ctx.clone());
        move || {
            let _guard = guard;
            let stopped = || cancel.load(Ordering::Relaxed);
            let r = match prepared {
                Err(e) => Err(e),

                Ok(p) => p.keep_hdr(want_hdr).preview_until(&stopped).map(|p| {
                    let (sdr, hdr) = p.to_display();
                    Arc::new(Frame { sdr, hdr: hdr.map(|(w, h, data)| lcc_raster::Rgb32f { width: w, height: h, data }) })
                }),
            };

            if !stopped() {
                *lock(&state) = Stage::Done(r);
                ctx.request_repaint();
            }
        }
    });
    if let Err(e) = started {
        *lock(&base.state) = Stage::Done(Err(format!("the preview could not be started: {e}")));
    }
    Some((key, Phase::Running(base)))
}

fn fit_of(box_pts: egui::Vec2, ppp: f32) -> [usize; 2] {
    let side = |v: f32| if v.is_finite() { ((v.max(1.0) * ppp).floor() as usize).clamp(1, 8192) } else { 1 };
    [side(box_pts.x), side(box_pts.y)]
}

pub(crate) fn resize8(img: &lcc_raster::Rgba8, w: usize, h: usize) -> lcc_raster::Rgba8 {
    use lcc_raster::resample::{Filter, weights};
    let (w, h) = (w.max(1), h.max(1));

    let taps = |len: usize, out: usize| -> Vec<Vec<(usize, u64)>> {
        weights(len, out, Filter::Bilinear)
            .into_iter()
            .map(|(lo, ws)| ws.into_iter().enumerate().map(|(j, wt)| (lo.saturating_add(j), ((wt.max(0.0) * 65536.0) as u64).min(65535))).collect())
            .collect()
    };
    let (wx, wy) = (taps(img.width, w), taps(img.height, h));
    let row_len = img.width.max(1);

    let mut mid: Vec<[u16; 4]> = vec![[0; 4]; w.saturating_mul(img.height)];
    for (src, dst) in img.data.chunks(row_len).zip(mid.chunks_mut(w)) {
        for (x, taps) in wx.iter().enumerate() {
            let mut acc = [0u64; 4];
            for (at, wt) in taps {
                if let Some(p) = src.get(*at) {
                    for (c, v) in p.iter().take(4).enumerate() {
                        if let Some(a) = acc.get_mut(c) {
                            *a = a.saturating_add(u64::from(*v).saturating_mul(257).saturating_mul(*wt));
                        }
                    }
                }
            }

            if let Some(out) = dst.get_mut(x) {
                *out = acc.map(|v| u16::try_from(v >> 16).unwrap_or(u16::MAX));
            }
        }
    }

    let mut out = lcc_raster::Rgba8::new(w, h);
    for (dst, taps) in out.data.chunks_mut(w).zip(wy.iter()) {
        for (x, px) in dst.iter_mut().enumerate() {
            let mut acc = [0u64; 4];
            for (row, wt) in taps {
                if let Some(p) = mid.get(row.saturating_mul(w).saturating_add(x)) {
                    for (c, v) in p.iter().enumerate() {
                        if let Some(a) = acc.get_mut(c) {
                            *a = a.saturating_add(u64::from(*v).saturating_mul(*wt));
                        }
                    }
                }
            }
            let v = acc.map(|v| u8::try_from(v >> 24).unwrap_or(255));
            *px = v;
        }
    }
    out
}

fn fit_frame(frame: &Frame, fit: [usize; 2]) -> Result<Arc<Fitted>, String> {
    let (iw, ih) = (frame.sdr.width.max(1) as f64, frame.sdr.height.max(1) as f64);
    let k = (fit[0] as f64 / iw).min(fit[1] as f64 / ih).max(f64::MIN_POSITIVE);
    let (w, h) = (((iw * k).round() as usize).max(1).min(fit[0]), ((ih * k).round() as usize).max(1).min(fit[1]));
    let sdr = if (w, h) == (frame.sdr.width, frame.sdr.height) { frame.sdr.clone() } else { resize8(&frame.sdr, w, h) };
    let hdr = match &frame.hdr {
        Some(hh) if (w, h) != (hh.width, hh.height) => Some(lcc_raster::resample::resize(hh, w, h, lcc_raster::resample::Filter::Lanczos3)),
        Some(hh) => Some(hh.clone()),
        None => None,
    };
    Ok(Arc::new(Fitted { sdr, hdr, of: [frame.sdr.width, frame.sdr.height] }))
}

fn request_fit(app: &LccApp, ctx: &egui::Context, key: u64, fit: [usize; 2], frame: &Arc<Frame>) {
    if ctx.data(|d| d.get_temp::<Fit>(Id::new(FIT))).is_some_and(|(k, f, _)| k == key && f == fit) {
        return;
    }
    ctx.data_mut(|d| d.remove::<String>(Id::new(FIT_ERROR)));
    let out: Shared<Option<Result<Arc<Fitted>, String>>> = Arc::new(Mutex::new(None));
    ctx.data_mut(|d| d.insert_temp(Id::new(FIT), (key, fit, Arc::clone(&out))));
    let guard = app.session.activity.start(KIND, TASK, Cancel::Drop("a short resize that writes nothing"));
    let repaint = ctx.clone();
    let frame = Arc::clone(frame);
    let shared = Arc::clone(&out);
    let started = std::thread::Builder::new().name("lc-export-preview-fit".into()).spawn(move || {
        let _guard = guard;
        *lock(&shared) = Some(fit_frame(&frame, fit));
        repaint.request_repaint();
    });
    if let Err(e) = started {
        *lock(&out) = Some(Err(format!("the preview could not be fitted: {e}")));
    }
}

fn upload_hdr(app: &mut LccApp, fitted: &Fitted) -> Option<TextureId> {
    let h = fitted.hdr.as_ref()?;
    let out = app.services.hdr_output.as_mut()?;
    match out.upload(HDR_SLOT, h.width, h.height, h.data.as_flattened()) {
        Ok(tex) => Some(tex),
        Err(e) => {
            log::warn!("export preview HDR texture: {e}");
            None
        }
    }
}

fn show_fit(app: &mut LccApp, ctx: &egui::Context, key: u64, fit: [usize; 2], fitted: Arc<Fitted>, want_hdr: bool) {
    let mut img = fitted.sdr.clone();
    if let Some(d) = app.renderer.display()
        && let Err(e) = d.profile.from_srgb(&mut img)
    {
        log::warn!("display profile: {e}");
    }
    let color = Arc::new(egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes()));
    let old = ctx.data(|d| d.get_temp::<Arc<Shown>>(Id::new(SHOWN)));
    ctx.data_mut(|d| d.remove::<Arc<Shown>>(Id::new(SHOWN)));
    let sdr = match old {
        Some(h) => {
            let mut tex = h.sdr.clone();
            tex.set(color, egui::TextureOptions::LINEAR);
            tex
        }
        None => ctx.load_texture("export-preview", color, egui::TextureOptions::LINEAR),
    };
    let hdr = if want_hdr { upload_hdr(app, &fitted) } else { None };
    app.export_preview_hdr = hdr;
    if hdr.is_none()
        && let Some(o) = app.services.hdr_output.as_mut()
    {
        o.release(HDR_SLOT);
    }
    ctx.data_mut(|d| d.insert_temp(Id::new(SHOWN), Arc::new(Shown { key, fit, sdr, fitted, hdr, headroom: app.hdr_headroom })));
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Info {
    pub hdr: Hdr,

    pub line: Option<String>,

    pub running: bool,

    pub renders: u64,

    pub shown: Option<ShownInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShownInfo {
    pub photo: lcc_catalog::PhotoId,

    pub of: [usize; 2],

    pub at: [usize; 2],

    pub hdr: bool,

    pub current: bool,
}

pub(crate) fn busy(ctx: &egui::Context) -> bool {
    info(ctx).is_some_and(|i| i.running)
}

pub(crate) fn info(ctx: &egui::Context) -> Option<Info> {
    ctx.data(|d| d.get_temp::<Info>(Id::new(STATE)))
}

fn shown(app: &mut LccApp, ctx: &egui::Context, want_hdr: bool) -> Option<(egui::TextureId, [usize; 2], Option<TextureId>)> {
    let shown = ctx.data(|d| d.get_temp::<Arc<Shown>>(Id::new(SHOWN)))?;
    let mut hdr = shown.hdr.filter(|_| want_hdr);
    if want_hdr && shown.hdr.is_some() && shown.headroom.map(|h| h.to_bits()) != app.hdr_headroom.map(|h| h.to_bits()) {
        hdr = upload_hdr(app, &shown.fitted);
        app.export_preview_hdr = hdr;
    }
    Some((shown.sdr.id(), [shown.sdr.size_vec2().x as usize, shown.sdr.size_vec2().y as usize], hdr))
}

pub(crate) fn forget(app: &mut LccApp, ctx: &egui::Context) {
    let base = ctx.data(|d| d.get_temp::<(u64, Base)>(Id::new(BASE)));
    let shown = ctx.data(|d| d.get_temp::<Arc<Shown>>(Id::new(SHOWN)).is_some());
    if base.is_none() && app.export_preview_hdr.is_none() && !shown {
        return;
    }
    ctx.data_mut(|d| d.remove::<(u64, Base)>(Id::new(BASE)));
    if let Some((_, base)) = base {
        base.cancel.store(true, Ordering::Relaxed);
    }
    if app.export_preview_hdr.take().is_some()
        && let Some(o) = app.services.hdr_output.as_mut()
    {
        o.release(HDR_SLOT);
    }
    ctx.data_mut(|d| d.remove::<Arc<Shown>>(Id::new(SHOWN)));
    ctx.data_mut(|d| d.remove::<Fit>(Id::new(FIT)));
    ctx.data_mut(|d| d.remove::<String>(Id::new(FIT_ERROR)));
    ctx.data_mut(|d| d.remove::<Info>(Id::new(STATE)));
}

pub(crate) fn draw(app: &mut LccApp, ui: &mut egui::Ui, f: ExportForm<'_>, title: bool, max_h: Option<f32>) {
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    let ExportForm { opts, full_size, resize, .. } = f;
    let Some(&id) = app.session.selected().first() else { return };

    ui.horizontal(|ui| {
        if title {
            ui.label(egui::RichText::new(crate::i18n::tr("Preview")).font(t.semibold(12.5)).color(t.text));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(i) = crate::widgets::segments(ui, "exportPreviewMode", &["SDR", "HDR"], Some(usize::from(app.ui.export_preview_hdr))) {
                app.ui.export_preview_hdr = i == 1;
            }
        });
    });

    let mut o = ExportOptions { resize: (!*full_size).then_some(*resize), limit_kb: None, ..opts.clone() };
    let hdr = hdr_state(app, id, &o);
    let mut line: Option<String> = None;
    if !o.format.is_rendered() {
        let video = app.session.catalog.photo(id).is_some_and(|p| p.video.is_some());
        line = Some(crate::i18n::tr(if video { VIDEO } else { FILE_COPIED }).to_string());
        o.format = lcc_engine::export::ExportFormat::Jpeg;
        o.hdr = false;
    }

    let want_hdr = hdr == Hdr::Shown && app.ui.export_preview_hdr;
    let (key, running, frame) = match request(app, &ctx, id, &o, want_hdr) {
        Some((key, Phase::Waiting)) => (key, true, None),
        Some((key, Phase::Running(base))) => {
            let b = lock(&base.state);
            match &*b {
                Stage::Running => (key, true, None),
                Stage::Done(Ok(f)) => (key, false, Some(Arc::clone(f))),
                Stage::Done(Err(e)) => {
                    line = Some(e.clone());
                    (key, false, None)
                }
            }
        }
        None => (0, false, None),
    };

    let mut all = ui.available_rect_before_wrap();

    if let Some(h) = max_h.filter(|h| h.is_finite() && *h > 0.0) {
        all.max.y = all.top() + h;
    }

    let before = ctx.data(|d| d.get_temp::<Arc<Shown>>(Id::new(SHOWN)));
    let text = line.clone().unwrap_or_else(|| match hdr {
        Hdr::Not(why) if app.ui.export_preview_hdr => crate::i18n::tr(why).to_string(),

        Hdr::Shown if want_hdr && before.as_ref().is_none_or(|s| s.hdr.is_none()) => crate::i18n::tr(SDR_OF_HDR).to_string(),
        _ => String::new(),
    });
    let line = (!text.is_empty()).then_some(text);
    let with_line = match &line {
        Some(l) => {
            let mut job = egui::text::LayoutJob::simple_singleline(l.clone(), t.font(12.5), t.text_dim);
            job.wrap = egui::text::TextWrapping { max_width: all.width().max(60.0), max_rows: 8, break_anywhere: true, overflow_character: None };
            let h = ui.painter().layout_job(job).size().y + ui.spacing().item_spacing.y;
            egui::Rect::from_min_max(all.min, egui::pos2(all.right(), (all.bottom() - h).max(all.top())))
        }
        None => all,
    };

    let shown = shown(app, &ctx, want_hdr);

    let shape = shown.as_ref().map_or(0.67, |(_, size, _)| size[1] as f32 / size[0].max(1) as f32);

    let caption = if shown.is_some() { CAPTION_H } else { 0.0 };
    let tall = (with_line.width() * shape.clamp(0.05, 20.0) + ui.spacing().item_spacing.y).min((with_line.height() - caption).max(1.0));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(with_line.width(), tall.max(1.0)), egui::Sense::hover());
    let fit = fit_of(rect.size(), ctx.pixels_per_point());

    if let Some(frame) = &frame {
        request_fit(app, &ctx, key, fit, frame);
        let ready = ctx.data(|d| d.get_temp::<Fit>(Id::new(FIT))).filter(|(k, f, _)| *k == key && *f == fit);
        if let Some((_, _, out)) = ready {
            match &*lock(&out) {
                Some(Ok(fitted)) => {
                    if before.as_ref().is_none_or(|s| s.key != key || s.fit != fit) {
                        show_fit(app, &ctx, key, fit, Arc::clone(fitted), want_hdr);
                    }
                }

                Some(Err(e)) if ctx.data(|d| d.get_temp::<String>(Id::new(FIT_ERROR))).is_none() => {
                    ctx.data_mut(|d| d.insert_temp(Id::new(FIT_ERROR), e.clone()));
                    log::warn!("export preview: {e}");
                }
                Some(Err(_)) => {}
                None => {}
            }
        }
    }
    match &shown {
        Some((sdr, size, hdr_tex)) => {
            let ppp = ctx.pixels_per_point();
            let shown_size = egui::vec2(size[0] as f32 / ppp, size[1] as f32 / ppp);

            let k = (rect.width() / shown_size.x.max(1.0)).min(rect.height() / shown_size.y.max(1.0)).min(1.0);
            let at =
                egui::Rect::from_min_size(egui::pos2(rect.left() + ((rect.width() - shown_size.x * k) / 2.0).max(0.0), rect.top()), shown_size * k);
            let painter = ui.painter().with_clip_rect(rect);
            painter.image(hdr_tex.unwrap_or(*sdr), at, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
            crate::widgets::register(&ctx, WIDGET, at);

            if let Some(s) = before.as_ref() {
                let (row, _) = ui.allocate_exact_size(egui::vec2(with_line.width(), CAPTION_H), egui::Sense::hover());
                let mut caption = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_max(egui::pos2(at.left(), row.top()), egui::pos2(at.right(), row.bottom())))
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                );
                let r = caption.add(egui::Label::new(
                    egui::RichText::new(format!("{} × {} px", s.fitted.of[0], s.fitted.of[1])).font(t.font(12.0)).color(t.text_dim),
                ));
                crate::widgets::register(&ctx, CAPTION, r.rect);
            }
        }
        None if rect.height() >= 28.0 && line.is_none() => {
            let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
            row.spacing_mut().item_spacing.x = 8.0;
            row.vertical_centered(|ui| {
                ui.horizontal(|ui| {
                    crate::progress::spinner(ui, 14.0);
                    ui.label(egui::RichText::new(crate::i18n::tr("Loading preview…")).font(t.font(12.5)).color(t.text_dim));
                });
            });
        }
        None => {}
    }

    if let Some(text) = &line {
        let r = ui.add(egui::Label::new(egui::RichText::new(text.clone()).font(t.font(12.5)).color(t.text_dim)).wrap());
        crate::widgets::register(&ctx, NOTE, r.rect);
    }
    ctx.data_mut(|d| {
        d.insert_temp(
            Id::new(STATE),
            Info {
                hdr,
                line,
                running,
                renders: d.get_temp::<u64>(Id::new(RENDERS)).unwrap_or(0),
                shown: shown.as_ref().map(|(_, size, hdr_tex)| ShownInfo {
                    photo: id,
                    of: before.as_ref().map_or(*size, |s| s.fitted.of),
                    at: *size,
                    hdr: hdr_tex.is_some(),
                    current: before.as_ref().is_some_and(|s| s.key == key && s.fit == fit),
                }),
            },
        );
    });
    if running {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::{picture_opts, resize8};
    use lcc_engine::export::{ExportFormat, ExportOptions, HdrMode};

    /// Switching between "Gain map" and "HDR image" is a different file, so the preview renders again.
    #[test]
    fn the_hdr_mode_is_part_of_what_the_preview_shows() {
        for format in [ExportFormat::Avif, ExportFormat::Jxl] {
            let of = |hdr_mode| picture_opts(&ExportOptions { format, hdr: true, hdr_mode, ..Default::default() });
            assert_eq!(of(HdrMode::GainMap).hdr_mode, HdrMode::GainMap);
            assert_ne!(of(HdrMode::GainMap).to_json(), of(HdrMode::SingleLayer).to_json(), "{format:?}");
        }
    }

    #[test]
    fn a_resize_keeps_each_pixel_in_its_place() {
        let mut img = lcc_raster::Rgba8::new(64, 8);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = if i % 64 < 32 { [200, 20, 20, 255] } else { [20, 20, 200, 255] };
        }
        for (w, h) in [(16, 4), (8, 24), (70, 9)] {
            let out = resize8(&img, w, h);
            assert_eq!((out.width, out.height), (w, h), "its size");
            for y in 0..h {
                for x in 0..w {
                    let p = out.data[y * w + x];
                    let red = p[0] > 170 && p[2] < 60;
                    let blue = p[2] > 170 && p[0] < 60;
                    assert!(red || blue, "{w}×{h} at {x},{y}: {p:?}");
                    assert_eq!(x * 2 < w, red, "{w}×{h} at {x},{y}: {p:?} is on the wrong side");
                }
            }
        }
        let mut solid = lcc_raster::Rgba8::new(9, 9);
        for p in solid.data.iter_mut() {
            *p = [37, 99, 201, 255];
        }
        for (w, h) in [(3, 3), (40, 40)] {
            let out = resize8(&solid, w, h);
            assert!(out.data.iter().all(|p| p[0] == 37 && p[1] == 99 && p[2] == 201 && p[3] == 255), "{w}×{h}");
        }
    }
}
