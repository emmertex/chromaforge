//! Every window in its worst case: the smallest window the app allows, Large text and the language whose words are
//! widest in that window (`docs/dialog-windows.md`, "The worst case").

use std::time::Duration;

use egui::Rect;

use crate::dialog_window::drawn;
use crate::headless::Headless;
use crate::i18n::Locale;
use crate::state::Dialog;
use crate::tests_all_windows::app_on;
use crate::tests_all_windows::{FOOT_KEYS, KEEP, NO_FOOT, dialogs, more_windows, no_window};
use crate::theme::UiFontSize;

const T: Duration = Duration::from_secs(60);
const SMALLEST: [f32; 2] = crate::window_place::MIN_SIZE;
/// As narrow, and tall: what is below the fold in the smallest one (a list or a manager still scrolls at a height of its
/// own).
const TALL: [f32; 2] = [SMALLEST[0], 3000.0];

/// The keys at the foot of the windows [`FOOT_KEYS`] has none of.
const MORE_KEYS: [&str; 13] = [
    "button:tornNoticeDismiss",
    "button:pluginInstallCancel",
    "button:immichResaveUpload",
    "button:quitCancel",
    "button:noticeOk",
    "button:switchCancel",
    "button:pluginAskDeny",
    "button:pluginUpdateCancel",
    "button:marketplaceSignerCancel",
    "button:cameraRollNotNow",
    "button:editInCancel",
    "button:mapLocationCancel",
    "button:syncUndecidedLater",
];

/// A window under test: a `Dialog` by its kind, or one the surveys open.
#[derive(Clone)]
pub(crate) enum Opens {
    Dialog(Box<Dialog>),
    Step(fn(&mut Headless)),
}

fn windows(dense: bool) -> Vec<(String, Opens)> {
    surfaces().into_iter().filter(|(name, _)| !no_window(name, dense)).collect()
}

/// Every dialog, Settings tab and window, whether or not a layout draws it as one.
pub(crate) fn surfaces() -> Vec<(String, Opens)> {
    let dialogs = dialogs().into_iter().map(|(kind, d)| (kind, Opens::Dialog(Box::new(d))));
    // (the survey opens the first of its tabs)
    let tab = |key: &str| (format!("Settings {key}"), Opens::Dialog(Box::new(Dialog::Settings { tab: key.into() })));
    let tabs = crate::panels::settings::TABS.iter().skip(1).map(|(key, ..)| tab(key));
    let dialogs = dialogs.chain(tabs);
    let rest = crate::tests_dialogs::window_rows().into_iter().map(|(name, open, _)| (name, open)).chain(more_windows());
    dialogs.chain(rest.map(|(name, open)| (name.to_string(), Opens::Step(open)))).collect()
}

/// A text the last frame painted in a window, where, and what of it may show.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Painted {
    pub(crate) text: String,
    rect: Rect,
    clip: Rect,
    /// Its lines (one that starts beside a key is indented).
    rows: Vec<Rect>,
    elided: bool,
    font: egui::FontId,
    /// Which of the windows on screen it is in, the lowest first.
    window: usize,
}

impl Painted {
    /// A field of one line shows the end of a long text: scrolled, not cut off.
    fn scrolls(&self) -> bool {
        (self.clip.height() - self.rect.height() - 2.0).abs() < 0.5
    }
}

/// The frames of the windows on screen in the order they are painted, each with its place in that order.
fn frames(h: &Headless) -> Vec<(usize, Rect)> {
    fn holds(shape: &egui::Shape, window: Rect) -> bool {
        match shape {
            egui::Shape::Vec(all) => all.iter().any(|s| holds(s, window)),
            egui::Shape::Rect(r) => r.rect.min.distance(window.min) < 2.0 && r.rect.max.distance(window.max) < 2.0,
            _ => false,
        }
    }
    let at = |w: Rect| h.view.shapes.iter().position(|s| holds(&s.shape, w));
    let mut all: Vec<_> = drawn(&h.view.ctx).iter().filter_map(|w| Some((at(w.rect)?, w.rect))).collect();
    all.sort_by_key(|(at, _)| *at);
    all
}

/// The texts of the windows on screen (not those of the app behind them or of a toast over them).
fn painted(h: &Headless) -> Vec<Painted> {
    fn texts(shape: &egui::Shape, clip: Rect, window: usize, out: &mut Vec<Painted>) {
        match shape {
            egui::Shape::Vec(all) => all.iter().for_each(|s| texts(s, clip, window, out)),
            egui::Shape::Text(t) if t.angle == 0.0 && !t.galley.job.text.trim().is_empty() => {
                let font = t.galley.job.sections.first().map(|s| s.format.font_id.clone()).unwrap_or_default();
                let (text, elided) = (t.galley.job.text.clone(), t.galley.elided);
                let row = |r: &egui::epaint::text::PlacedRow| {
                    let (from, to) = (r.glyphs.first()?.pos.x, r.glyphs.last()?.max_x());
                    let all = r.rect();
                    Some(Rect::from_x_y_ranges(r.pos.x + from..=r.pos.x + to, all.y_range()).translate(t.pos.to_vec2()))
                };
                let rows = t.galley.rows.iter().filter_map(row).collect();
                out.push(Painted { text, rows, rect: t.galley.rect.translate(t.pos.to_vec2()), clip, elided, font, window });
            }
            _ => {}
        }
    }
    let (frames, mut out) = (frames(h), Vec::new());
    for (i, s) in h.view.shapes.iter().enumerate() {
        let in_it = frames.iter().rposition(|(at, w)| {
            // (a window as tall as its content clips it far below its foot)
            let (w, clip) = (w.expand(4.0), s.clip_rect);
            *at <= i && w.x_range().contains(clip.left()) && w.x_range().contains(clip.right()) && w.y_range().contains(clip.top())
        });
        if let Some(window) = in_it {
            texts(&s.shape, s.clip_rect, window, &mut out);
        }
    }
    out
}

/// Opens `window` in an app of `size`, and the texts in it.
pub(crate) fn open(size: [f32; 2], font: UiFontSize, dense: bool, language: Locale, name: &str, window: &Opens) -> (Headless, Vec<Painted>) {
    open_on(None, size, font, dense, language, name, window)
}

/// [`open`] on a made-up computer, from the first frame.
pub(crate) fn open_on(
    machine: Option<Box<crate::example_machine::Machine>>,
    size: [f32; 2],
    font: UiFontSize,
    dense: bool,
    language: Locale,
    name: &str,
    window: &Opens,
) -> (Headless, Vec<Painted>) {
    crate::i18n::set_language(language);
    // (the key that opens the custom metadata window is scrolled out of the smallest window)
    let opens_at = if name == "the custom metadata window" { [size[0], size[1].max(1400.0)] } else { size };
    let mut h = app_on(machine, opens_at, font, dense);
    h.app.ui.language = language;
    // (as on macOS, which leaves a window the least room)
    h.app.integrated_titlebar = size[0] == SMALLEST[0];
    if size == TALL {
        // (Settings opens at a height of its own)
        h.app.ui.settings.settings_size = Some(TALL);
    }
    (0..4).for_each(|_| h.step());
    put_up(&mut h, window);
    h.size = size.into();
    (0..16).for_each(|_| h.step());
    let texts = painted(&h);
    (h, texts)
}

/// Puts `window` up in the app.
pub(crate) fn put_up(h: &mut Headless, window: &Opens) {
    match window {
        Opens::Dialog(d) => {
            let mut d = (**d).clone();
            if let Dialog::StopWaiting { id, .. } = &mut d {
                let task = h.app.session.activity.start("test", "Moving photos", lcc_engine::activity::Cancel::Drop("a test"));
                *id = task.id();
                // (it asks about a task for as long as that runs)
                std::mem::forget(task);
            }
            h.app.ui.dialog = Some(d);
        }
        Opens::Step(open) => open(h),
    }
}

/// The languages this build has the letters of: without craft-fonts (`CRAFT_FONTS_DIR`) Georgian and the CJK languages are
/// drawn as empty boxes, which are wider than any letter.
fn drawable() -> impl Iterator<Item = Locale> {
    let bundled = |l: Locale| matches!(l.script(), "Latn" | "Cyrl");
    let served = |l: Locale| lcc_engine::craft_fonts().iter().any(|font| font.serves(l.script()));
    Locale::available().filter(move |l| bundled(*l) || served(*l))
}

/// The language whose words are widest in a window: those of its texts that are whole messages, measured in the
/// fonts they are drawn in.
fn widest(dense: bool, name: &str, window: &Opens) -> (Locale, f32) {
    let (h, texts) = open([1400.0, 1000.0], UiFontSize::Large, dense, Locale::En, name, window);
    let width = |language: Locale| -> f32 {
        let one = |p: &Painted| {
            let text = language.tr(&p.text).to_string();
            h.view.ctx.fonts_mut(|f| f.layout_no_wrap(text, p.font.clone(), egui::Color32::WHITE)).rect.width()
        };
        texts.iter().map(one).sum()
    };
    let english = width(Locale::En).max(1.0);
    let all = drawable().map(|l| (l, width(l) / english));
    all.max_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((Locale::En, 1.0))
}

fn shot(h: &mut Headless, name: &str) {
    let Some(dir) = lcc_brand::env_os("TEST_SHOTS") else { return };
    if h.app.library_problem.as_ref().is_some_and(|p| p.opening || p.upgrading) {
        return;
    }
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let img = h.snapshot(T);
    let raw: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
    let [w, hh] = img.size;
    image::RgbaImage::from_raw(w as u32, hh as u32, raw).unwrap().save(std::path::Path::new(&dir).join(format!("worst-{name}.png"))).unwrap();
}

/// What doesn't fit in the windows on screen, whose texts are `texts`.
fn unfit(h: &mut Headless, name: &str, texts: &[Painted]) -> Vec<String> {
    let mut problems = Vec::new();
    let usable = crate::dialog_frame::usable_rect(&h.view.ctx);
    let (all, frames) = (drawn(&h.view.ctx), frames(h));
    if all.is_empty() || texts.is_empty() {
        return vec!["no window opened".into()];
    }
    if frames.len() != all.len() {
        problems.push(format!("{} windows are open, and the frames of {} were found", all.len(), frames.len()));
    }
    for w in &all {
        if !usable.expand(1.0).contains_rect(w.rect) {
            problems.push(format!("the window {:?} is off the screen {usable:?}", w.rect));
        }
        if w.over.is_some_and(|o| o > 1.0) {
            problems.push(format!("{:.0} points of its content are cut off at the right", w.over.unwrap_or_default()));
        }
    }
    for p in texts.iter().filter(|p| p.rect.intersects(p.clip)) {
        // (scrolled away up or down is fine, but the window itself doesn't scroll)
        let sideways = p.rect.right() > p.clip.right() + 1.0 || p.rect.left() < p.clip.left() - 1.0;
        let foot = frames.get(p.window).map_or(f32::INFINITY, |(_, r)| r.bottom());
        let below = p.rect.bottom() > foot + 1.0 && p.clip.bottom() > foot - 2.0;
        if (sideways && !p.scrolls()) || below {
            problems.push(format!("cut off: {:?} at {:?} in {:?}", p.text, p.rect, p.clip));
        }
    }
    // (a column a letter or two wide)
    let sliver = |p: &&Painted| p.rows.len() > 3 && p.text.chars().count() < 3 * p.rows.len();
    for p in texts.iter().filter(sliver) {
        problems.push(format!("wrapped into {} lines: {:?} at {:?}", p.rows.len(), p.text, p.rect));
    }
    let at = |id: &dyn Fn(&str) -> bool| h.app.widgets.iter().find(|(w, _)| id(w)).map(|(_, r)| *r);
    if let (Some(title), Some(close)) = (at(&|w| w == "dialog:title"), at(&|w| w.ends_with(":close")))
        && title.intersect(close).is_positive()
    {
        problems.push(format!("the title {title:?} is under the close key {close:?}"));
    }
    for (i, a) in texts.iter().enumerate() {
        for b in texts[i + 1..].iter().filter(|b| b.window == a.window && b.text != a.text) {
            let over = |a_row: &Rect, b_row: &Rect| {
                let both = a_row.intersect(a.clip).intersect(b_row.intersect(b.clip));
                both.width() > 2.0 && both.height() > a_row.height().min(b_row.height()) * 0.4
            };
            if a.rows.iter().any(|a| b.rows.iter().any(|b| over(a, b))) {
                problems.push(format!("{:?} {:?} is over {:?} {:?}", b.text, b.rect, a.text, a.rect));
            }
        }
    }
    // (the Export screen of the classic layout is no window, though another opens over it)
    let screen = |d: &Dialog| matches!(d, Dialog::Export { .. }) && !crate::look::active(&h.view.ctx);
    let (ours, top) = (h.app.ui.dialog.as_ref().is_some_and(|d| !screen(d)), frames.len().saturating_sub(1));
    let foot = |w: &str| MORE_KEYS.contains(&w) || FOOT_KEYS.contains(&w) && (ours || !FOOT_KEYS[..3].contains(&w));
    let keys: Vec<_> = h.app.widgets.iter().filter(|(w, _)| foot(w)).collect();
    // (palettes, and the two that only show progress)
    let none = ["Actions", "Histogram", "Masks", "Roles", "Opening your catalog", "Upgrading your catalog"];
    if keys.is_empty() && !NO_FOOT.iter().chain(&none).any(|n| name.starts_with(n)) {
        problems.push("no key at its foot".into());
    }
    for (key, r) in keys {
        if !frames.iter().any(|(_, w)| w.expand(1.0).contains_rect(*r)) || !usable.expand(1.0).contains_rect(*r) {
            problems.push(format!("the key {key} at {r:?} is out of the window"));
        }
    }
    for p in texts.iter().filter(|p| p.elided && p.window == top && p.clip.contains(p.rect.center())) {
        h.events.push(egui::Event::PointerMoved(p.rect.center()));
        (0..45).for_each(|_| h.step());
        let tip = whole_texts(h).iter().any(|t| t.contains(p.text.trim()));
        if !tip {
            problems.push(format!("shortened with no tooltip: {:?}", p.text));
        }
        h.events.push(egui::Event::PointerGone);
        (0..3).for_each(|_| h.step());
    }
    problems
}

/// The texts on screen that aren't shortened.
fn whole_texts(h: &Headless) -> Vec<String> {
    fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Vec(all) => all.iter().for_each(|s| texts(s, out)),
            egui::Shape::Text(t) if !t.galley.elided => out.push(t.galley.job.text.clone()),
            _ => {}
        }
    }
    let mut out = Vec::new();
    h.view.shapes.iter().for_each(|s| texts(&s.shape, &mut out));
    out
}

/// A window with a report of what is wrong with it.
pub(crate) type Check = fn(&str, &Opens, bool, &mut Vec<String>);

/// `check` for every window in both layouts, a few at a time and one test at a time: the tests beside these wait for
/// workers of their own.
pub(crate) fn every_window(check: Check) -> Vec<String> {
    use std::sync::{Mutex, PoisonError};
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = Vec::new();
    for dense in [false, true] {
        let (work, found) = (Mutex::new(windows(dense)), Mutex::new(Vec::new()));
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while let Some((name, window)) = { work.lock().unwrap().pop() } {
                        let layout = if dense { "compact" } else { "classic" };
                        // (each on a thread of its own: the language and more are a thread's)
                        let one = s.spawn({
                            let name = name.clone();
                            move || {
                                let mut out = Vec::new();
                                check(&name, &window, dense, &mut out);
                                drop(KEEP.take());
                                out
                            }
                        });
                        let out = one.join().unwrap_or_else(|_| vec!["it panicked".into()]);
                        found.lock().unwrap().extend(out.into_iter().map(|p| format!("{name}, {layout}: {p}")));
                    }
                });
            }
        });
        all.extend(found.into_inner().unwrap());
    }
    all.sort();
    all
}

fn in_language(name: &str, window: &Opens, dense: bool, language: Locale, picture: bool, out: &mut Vec<String>) {
    let (mut h, texts) = open(SMALLEST, UiFontSize::Large, dense, language, name, window);
    if picture {
        shot(&mut h, &format!("{name}-{}", if dense { "compact" } else { "classic" }));
    }
    out.extend(unfit(&mut h, name, &texts).into_iter().map(|p| format!("{} {p}", language.code())));
    drop((h, KEEP.take()));
    let (mut h, texts) = open(TALL, UiFontSize::Large, dense, language, name, window);
    out.extend(unfit(&mut h, name, &texts).into_iter().map(|p| format!("{} tall: {p}", language.code())));
}

#[test]
fn every_window_fits_the_smallest_app_window_at_large_text_in_its_longest_language() {
    let missing: Vec<&str> = Locale::available().filter(|l| !drawable().any(|d| d == *l)).map(Locale::code).collect();
    if !missing.is_empty() {
        lcc_testkit::skip!(Fonts, "{}: built without a craft-fonts face", missing.join(", "));
    }
    let problems = every_window(|name, window, dense, out| {
        let (language, times) = widest(dense, name, window);
        println!("LANG {name} {dense} {} x{times:.2}", language.code());
        in_language(name, window, dense, language, true, out);
    });
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
}

/// The same checks on windows as they usually are: a problem here is one of the check's own, or a window that never fits.
#[test]
fn every_window_fits_a_usual_app_window_in_english() {
    let problems = every_window(|name, window, dense, out| {
        let (mut h, texts) = open([1400.0, 1000.0], UiFontSize::Medium, dense, Locale::En, name, window);
        out.extend(unfit(&mut h, name, &texts));
    });
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
}

#[test]
#[ignore = "nine minutes: the longest language of each window is in the test above"]
fn every_window_fits_the_smallest_app_window_at_large_text_in_every_language() {
    let problems = every_window(|name, window, dense, out| {
        for language in drawable() {
            in_language(name, window, dense, language, false, out);
            drop(KEEP.take());
        }
    });
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
}
