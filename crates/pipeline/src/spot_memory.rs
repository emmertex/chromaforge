//! Whether a healing or fill spot's working buffers fit in this computer's memory. One that doesn't is left out of the
//! render, which goes on with every other edit, and the user is told ([`take_notice`], [`skipped_here`]): an
//! allocation that fails ends the app. A render that left a spot out is not the picture of the edit, so callers that
//! keep renders compare [`skipped_here`] before and after and keep nothing when it moved, and a render whose picture
//! is written out (the engine's export jobs) fails.
//!
//! Two checks, both renderers' ([`crate::spots::apply_skipping`] and the GPU's spot stage):
//!
//! - What the spot needs at least, at the size the photo's own resolution gives it, against [`limit`] (half of the
//!   computer's memory: the rest of the render, the app and the system need theirs), so that a preview, a 1:1 window and
//!   an export leave out the same spots. The size is that of the rectangle around the stroke, so a thin stroke from
//!   corner to corner counts as the whole photo.
//! - The bytes this render may take, asked of the allocator before the work starts. An export larger than the photo
//!   takes more than the preview does, and may fail on a spot the preview shows.
//!
//! Neither check holds the memory for the work: with memory the system promises but doesn't have (macOS, Linux), or
//! when something else takes it meanwhile, the app can still run out.
//!
//! Sources: own design. The bytes per pixel are peak allocations measured on each mode's CPU path, without a
//! Content-Aware model installed (`tests/spot_heap.rs` holds them to the code). With a model, its window adds up to 16
//! bytes for each pixel of a square no larger than the photo's short edge.

use std::cell::{Cell, RefCell};
use std::sync::{Mutex, PoisonError};

use lcc_develop::{Spot, SpotMode};

use crate::geometry::Frame;
use crate::spots::SpotLayout;

/// The least and the most `spot`'s working buffers take, at their peak, per pixel of the box it works in (the shape of
/// the stroke and the process version decide where between).
pub fn bytes_per_pixel(spot: &Spot) -> (u64, u64) {
    match spot.mode {
        SpotMode::Clone => (32, 33),
        SpotMode::Flat => (80, 84),
        SpotMode::Cable => (132, 136),
        // filled from its surroundings
        _ if crate::spots::synthesises(spot) => (76, 132),
        // copied from a source: Heal, and Remove with one
        _ => (76, 120),
    }
}

/// The most one spot may need: [`share`] of this computer's memory (a 32-bit build, as on the web, has 4 GiB of
/// addresses for everything, and takes half of those).
fn limit() -> u64 {
    if let Some(bytes) = LIMIT.get() {
        return bytes;
    }
    if usize::BITS < 64 {
        return 1 << 31;
    }
    static TOTAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| share(lcc_sysmem::total_memory()))
}

/// Half of `total` bytes. Unknown memory sets no limit here; the allocator is still asked.
fn share(total: Option<u64>) -> u64 {
    total.map_or(u64::MAX, |total| total / 2)
}

/// Whether `bytes` can be had now.
fn reservable(bytes: u64) -> bool {
    let Ok(bytes) = usize::try_from(bytes) else { return false };
    if NO_PROBE.get() {
        return true;
    }
    let mut probe: Vec<u8> = Vec::new();
    let got = probe.try_reserve_exact(bytes).is_ok();
    // (kept in view of the optimizer, which may drop an allocation nothing reads)
    std::hint::black_box(&probe);
    got
}

/// The bytes `spot` takes at the photo's own resolution, in a `w × h` render of `frame` (the whole output, or a window
/// of it) with `ppl` output pixels per long edge, at `detail_scale` output pixels per photo pixel.
fn full_size_bytes(spot: &Spot, frame: &Frame, w: usize, h: usize, ppl: f64, detail_scale: f32) -> u64 {
    let Some(e) = crate::spots::extent(spot, frame, w, h, ppl) else { return 0 };
    // the box as the whole output clips it, whichever window of it this render is
    let (left, top, right, bottom) = match &frame.view {
        Some(v) => (-v.x, -v.y, v.full_w - v.x, v.full_h - v.y),
        None => (0.0, 0.0, w as f64, h as f64),
    };
    let width = (f64::from(e.right).min(right) - f64::from(e.left).max(left)).max(0.0);
    let height = (f64::from(e.bottom).min(bottom) - f64::from(e.top).max(top)).max(0.0);
    let k = f64::from(detail_scale);
    let k = if k > 0.0 && k <= 1.0 { k } else { 1.0 };
    // (`as` saturates, and takes a NaN as 0)
    (width * height / (k * k) * bytes_per_pixel(spot).0 as f64) as u64
}

/// Whether `spot`, laid out as `layout`, may be rendered. `false` counts it as left out.
pub fn fits(spot: &Spot, layout: &SpotLayout, frame: &Frame, w: usize, h: usize, ppl: f64, detail_scale: f32) -> bool {
    let pixels = (layout.bw as u64).saturating_mul(layout.bh as u64);
    let (least, most) = bytes_per_pixel(spot);
    let limit = limit();
    let ok = full_size_bytes(spot, frame, w, h, ppl, detail_scale) <= limit
        && pixels.saturating_mul(least) <= limit
        && reservable(pixels.saturating_mul(most));
    if !ok {
        left_out(spot);
    }
    ok
}

struct Told {
    /// The spot shapes already told about, the newest last: dragging a slider renders the same spot many times, and a
    /// synced spot is on many photos.
    shapes: Vec<u64>,
    /// Whether there is something to tell, and of which photos ([`about`]): the first ones seen.
    pending: bool,
    photos: Vec<u64>,
}

/// The most spot shapes remembered as told, and left out on one thread ([`take_shapes_here`]).
const TOLD_LEN: usize = 1024;
/// The most photos one notice carries.
const NOTICE_PHOTOS: usize = 64;

/// What a spot is and where, the same on every photo that has it: a change of its size or feather is the same spot.
fn shape(spot: &Spot) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{:?}", spot.mode).hash(&mut hasher);
    for p in &spot.points {
        (p.x.to_bits(), p.y.to_bits()).hash(&mut hasher);
    }
    hasher.finish()
}

impl Told {
    const fn new() -> Told {
        Told { shapes: Vec::new(), pending: false, photos: Vec::new() }
    }

    /// Note that a spot of `shape` was left out of `photo`. A shape is told about once, whichever photos have it;
    /// while that is still waiting to be told, further photos are named with it.
    fn note(&mut self, shape: u64, photo: Option<u64>) {
        if !self.shapes.contains(&shape) {
            if self.shapes.len() >= TOLD_LEN {
                self.shapes.remove(0);
            }
            self.shapes.push(shape);
            self.pending = true;
        }
        if let Some(photo) = photo
            && self.pending
            && !self.photos.contains(&photo)
            && self.photos.len() < NOTICE_PHOTOS
        {
            self.photos.push(photo);
        }
    }

    /// What there is to tell: the photos, as far as they are known.
    fn take(&mut self) -> Option<Vec<u64>> {
        std::mem::take(&mut self.pending).then(|| std::mem::take(&mut self.photos))
    }
}

static TOLD: Mutex<Told> = Mutex::new(Told::new());

thread_local! {
    static HERE: Cell<usize> = const { Cell::new(0) };
    static SHAPES: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static PHOTO: Cell<Option<u64>> = const { Cell::new(None) };
    static LIMIT: Cell<Option<u64>> = const { Cell::new(None) };
    static NO_PROBE: Cell<bool> = const { Cell::new(false) };
    static HELD: RefCell<Option<Told>> = const { RefCell::new(None) };
}

/// Run `tell` on what there is to tell: this thread's own in a test that holds it, else the process's.
fn told<T>(tell: impl FnOnce(&mut Told) -> T) -> T {
    HELD.with_borrow_mut(|held| match held {
        Some(told) => tell(told),
        None => tell(&mut TOLD.lock().unwrap_or_else(PoisonError::into_inner)),
    })
}

fn left_out(spot: &Spot) {
    HERE.set(HERE.get().wrapping_add(1));
    let shape = shape(spot);
    SHAPES.with_borrow_mut(|shapes| {
        if !shapes.contains(&shape) && shapes.len() < TOLD_LEN {
            shapes.push(shape);
        }
    });
    let photo = PHOTO.get();
    told(|t| t.note(shape, photo));
}

/// The shapes of the spots left out on this thread since the last call: what a render in memory this code doesn't
/// share (a web worker) sends on to [`left_out_elsewhere`].
pub fn take_shapes_here() -> Vec<u64> {
    SHAPES.take()
}

/// Note the spots of `shapes` ([`take_shapes_here`]) left out of `photo` by a render whose memory this code doesn't
/// share: that render counted them there, this tells about them.
pub fn left_out_elsewhere(photo: u64, shapes: &[u64]) {
    told(|t| {
        for shape in shapes.iter().take(TOLD_LEN) {
            t.note(*shape, Some(photo));
        }
    });
}

/// Run `render`, renders of the photo `photo` on this thread: a spot they leave out is reported as that photo's.
pub fn about<T>(photo: u64, render: impl FnOnce() -> T) -> T {
    struct Back(Option<u64>);
    impl Drop for Back {
        fn drop(&mut self) {
            PHOTO.set(self.0);
        }
    }
    let _back = Back(PHOTO.replace(Some(photo)));
    render()
}

/// How often a spot was left out by renders on this thread (a caller compares before and after its render).
pub fn skipped_here() -> usize {
    HERE.get()
}

/// Whether a spot not told about yet was left out since the last call, on any thread: `Some` with the first photos it
/// was left out of, as far as they are known.
pub fn take_notice() -> Option<Vec<u64>> {
    told(Told::take)
}

/// Keep what this thread's renders leave out to this thread, so that tests running side by side don't take each
/// other's notices.
#[doc(hidden)]
pub fn hold_notices_for_test() {
    HELD.set(Some(Told::new()));
}

/// Leave the allocator probe out on this thread, so that a test measures what the work itself takes.
#[doc(hidden)]
pub fn no_probe_for_test(on: bool) {
    NO_PROBE.set(on);
}

/// Set this thread's [`limit`] (`None`: the computer's).
#[doc(hidden)]
pub fn limit_for_test(bytes: Option<u64>) {
    LIMIT.set(bytes);
}

#[cfg(test)]
mod tests {
    use lcc_develop::DevelopSettings;
    use lcc_geom::Point;
    use lcc_raster::Rgb32f;

    use super::*;
    use crate::{PixelWindow, RenderRequest, SourceInfo};

    /// The limit as a test set it, put back when it goes.
    struct Limit;

    impl Limit {
        fn of(bytes: u64) -> Limit {
            limit_for_test(Some(bytes));
            Limit
        }
    }

    impl Drop for Limit {
        fn drop(&mut self) {
            limit_for_test(None);
        }
    }

    fn frame(w: usize, h: usize) -> Frame {
        Frame::new(w, h, &DevelopSettings::default(), true)
    }

    fn photo(w: usize, h: usize) -> Rgb32f {
        let data = (0..w * h).map(|i| [0.1 + (i % 17) as f32 / 40.0, 0.2 + (i / w % 13) as f32 / 40.0, 0.3]).collect();
        Rgb32f { width: w, height: h, data }
    }

    fn spot(mode: SpotMode, at: (f64, f64), size: f64) -> Spot {
        Spot { mode, points: vec![Point::new(at.0, at.1)], size, source_offset: Some(Point::new(0.1, 0.1)), ..Default::default() }
    }

    fn apply(spots: &[Spot], detail_scale: f32) -> Vec<[f32; 3]> {
        let mut img = photo(200, 120);
        let f = frame(200, 120);
        crate::spots::apply_skipping(&mut img, spots, &f, f.px_per_long(200), detail_scale, &[], &[], lcc_develop::Process::LATEST);
        img.data
    }

    #[test]
    fn a_spot_exactly_at_the_limit_fits_and_one_byte_under_does_not() {
        let f = frame(200, 120);
        let ppl = f.px_per_long(200);
        for mode in [SpotMode::Clone, SpotMode::Flat, SpotMode::Heal, SpotMode::Fill, SpotMode::Cable, SpotMode::Remove] {
            let s = spot(mode, (0.5, 0.5), 0.05);
            let layout = crate::spots::layout(&s, &f, 200, 120, ppl).expect("laid out");
            let need = full_size_bytes(&s, &f, 200, 120, ppl, 1.0).max((layout.bw * layout.bh) as u64 * bytes_per_pixel(&s).0);
            assert!(need > 0);
            for (limit, expected) in [(need + 1, true), (need, true), (need - 1, false)] {
                let _limit = Limit::of(limit);
                let before = skipped_here();
                assert_eq!(fits(&s, &layout, &f, 200, 120, ppl, 1.0), expected, "{mode:?} at {limit} of {need}");
                assert_eq!(skipped_here() - before, usize::from(!expected));
            }
        }
    }

    #[test]
    fn a_spot_the_allocator_cannot_hold_is_left_out_whatever_the_limit() {
        let s = spot(SpotMode::Clone, (0.5, 0.5), 0.05);
        let f = frame(200, 120);
        let mut layout = crate::spots::layout(&s, &f, 200, 120, f.px_per_long(200)).expect("laid out");
        (layout.bw, layout.bh) = (1 << 30, 1 << 30);
        hold_notices_for_test();
        let _limit = Limit::of(u64::MAX);
        let before = skipped_here();
        assert!(!fits(&s, &layout, &f, 200, 120, f.px_per_long(200), 1.0));
        assert_eq!(skipped_here() - before, 1);
    }

    #[test]
    fn a_spot_that_does_not_fit_is_left_out_and_the_others_are_rendered() {
        let small = spot(SpotMode::Clone, (0.2, 0.3), 0.04);
        let large = spot(SpotMode::Fill, (0.7, 0.6), 0.2);
        let only_small = apply(std::slice::from_ref(&small), 1.0);
        let both = apply(&[large.clone(), small.clone()], 1.0);
        assert_ne!(both, only_small, "the large spot renders where there is room");
        let _limit = Limit::of(100_000);
        assert_eq!(apply(&[large.clone(), small.clone()], 1.0), only_small);
        assert_eq!(apply(&[large], 1.0), photo(200, 120).data, "nothing of it is drawn");
        assert_ne!(only_small, photo(200, 120).data);
    }

    /// A preview, a 1:1 window and the full-size render judge a spot by the same size.
    #[test]
    fn a_preview_and_a_window_measure_a_spot_as_the_full_size_render_does() {
        let s = spot(SpotMode::Heal, (0.62, 0.41), 0.15);
        let full = frame(4000, 2400);
        let bytes = full_size_bytes(&s, &full, 4000, 2400, full.px_per_long(4000), 1.0) as f64;
        let preview = frame(1000, 600);
        let seen = full_size_bytes(&s, &preview, 1000, 600, preview.px_per_long(1000), 0.25) as f64;
        assert!((seen / bytes - 1.0).abs() < 1e-3, "{seen} against {bytes}");
        for window in [PixelWindow { x: 2400, y: 900, w: 300, h: 200 }, PixelWindow { x: 0, y: 0, w: 64, h: 64 }] {
            let part = full.window(4000, 2400, window);
            let seen = full_size_bytes(&s, &part, window.w, window.h, full.px_per_long(4000), 1.0) as f64;
            assert!((seen / bytes - 1.0).abs() < 1e-3, "{window:?}: {seen} against {bytes}");
        }
    }

    /// The render takes the photo's own size from `native_long`: a spot whose full size can't be held is left out of a
    /// small preview too, and every other edit renders.
    #[test]
    fn a_preview_leaves_out_a_spot_too_large_at_the_photos_size() {
        let src = photo(200, 120);
        let mut settings = DevelopSettings { spots: vec![spot(SpotMode::Heal, (0.5, 0.5), 0.3)], ..Default::default() };
        settings.light.exposure = 0.5;
        let request = RenderRequest::fit(200, 120);
        let render = |native: usize, s: &DevelopSettings| {
            let info = SourceInfo { native_long: Some(native), ..Default::default() };
            crate::render(&src, &info, s, &request).image.data
        };
        let mut without = settings.clone();
        without.spots.clear();
        let before = skipped_here();
        assert_ne!(render(200, &settings), render(200, &without));
        assert_eq!(skipped_here(), before);
        // two hundred million pixels on the long edge: more than any computer holds
        assert_eq!(render(200_000_000, &settings), render(200_000_000, &without));
        assert!(skipped_here() > before);
    }

    /// A view's stages made without a spot are not served again: the next render with room draws it.
    #[test]
    fn stages_made_without_a_spot_are_not_kept() {
        let src = std::sync::Arc::new(photo(200, 120));
        let s = DevelopSettings { spots: vec![spot(SpotMode::Heal, (0.5, 0.5), 0.2)], ..Default::default() };
        let (info, request) = (SourceInfo::default(), RenderRequest::fit(200, 120));
        let stages = crate::StageCache::default();
        let cached = || crate::render_cached(&src, &info, &s, &request, &stages).image.data;
        let without = {
            let _limit = Limit::of(1);
            cached()
        };
        let with = cached();
        assert_ne!(with, without);
        assert_eq!(with, crate::render(&src, &info, &s, &request).image.data);
    }

    #[test]
    fn the_user_is_told_once_per_spot_whatever_its_size_and_photo() {
        let at = |x: f64| spot(SpotMode::Heal, (x, 0.222), 0.1);
        let s = at(0.111);
        assert_eq!(shape(&s), shape(&Spot { size: 0.2, ..s.clone() }), "another size is the same spot");
        assert_ne!(shape(&s), shape(&at(0.333)), "another place is another spot");
        assert_ne!(shape(&s), shape(&spot(SpotMode::Clone, (0.111, 0.222), 0.1)), "another mode is another spot");

        let mut told = Told::new();
        // the same spot on several photos before anyone is told: one notice, naming each once
        for photo in [7, 9, 7] {
            told.note(shape(&s), Some(photo));
        }
        assert_eq!(told.take(), Some(vec![7, 9]));
        // once told, a synced spot on further photos is not announced again
        for photo in [7, 11, 13] {
            told.note(shape(&s), Some(photo));
        }
        assert_eq!(told.take(), None);
        // another spot is, and only its photo is named
        told.note(shape(&at(0.333)), Some(11));
        assert_eq!(told.take(), Some(vec![11]));
        // a photo that isn't known is still told about
        told.note(shape(&at(0.444)), None);
        assert_eq!(told.take(), Some(vec![]));
    }

    #[test]
    fn the_spots_told_about_and_the_photos_of_a_notice_are_bounded() {
        let mut told = Told::new();
        for i in 0..TOLD_LEN as u64 {
            told.note(i, Some(i));
        }
        assert_eq!((told.shapes.len(), told.photos.len()), (TOLD_LEN, NOTICE_PHOTOS));
        assert!(told.take().is_some());
        told.note(0, None);
        assert_eq!(told.take(), None, "as many as are kept are all remembered");
        told.note(TOLD_LEN as u64, None);
        assert_eq!(told.shapes.len(), TOLD_LEN);
        assert!(told.take().is_some());
        told.note(0, None);
        assert!(told.take().is_some(), "one more than are kept forgets the oldest");
    }

    /// A render that leaves one out has something to tell, of the photo it was about.
    #[test]
    fn a_render_that_leaves_a_spot_out_says_of_which_photo() {
        hold_notices_for_test();
        let _limit = Limit::of(1);
        let _ = take_shapes_here();
        let first = spot(SpotMode::Heal, (0.444, 0.555), 0.1);
        let _ = about(3, || apply(std::slice::from_ref(&first), 1.0));
        assert_eq!(take_notice(), Some(vec![3]));
        assert_eq!(take_shapes_here(), vec![shape(&first)]);
        assert_eq!(take_shapes_here(), Vec::<u64>::new(), "taken once");
        let _ = apply(&[spot(SpotMode::Heal, (0.444, 0.655), 0.1)], 1.0);
        assert_eq!(take_notice(), Some(vec![]), "the photo is forgotten after its renders");
        assert_eq!(take_notice(), None);
        // what another memory left out is told about as this one's: once a spot, on whichever photos
        left_out_elsewhere(5, &[41]);
        assert_eq!(take_notice(), Some(vec![5]));
        left_out_elsewhere(5, &[41]);
        left_out_elsewhere(6, &[41, shape(&first)]);
        assert_eq!(take_notice(), None);
        left_out_elsewhere(6, &[]);
        assert_eq!(take_notice(), None);
    }

    #[test]
    fn the_limit_is_half_the_memory_this_computer_has() {
        limit_for_test(None);
        if usize::BITS < 64 {
            assert_eq!(limit(), 1 << 31);
        } else {
            assert_eq!(limit(), share(lcc_sysmem::total_memory()));
        }
        assert_eq!(share(Some(8 << 30)), 4 << 30);
        assert_eq!(share(Some(7)), 3);
        assert_eq!(share(Some(0)), 0);
        assert_eq!(share(None), u64::MAX);
    }

    #[test]
    fn memory_the_allocator_cannot_give_is_not_reservable() {
        assert!(reservable(0));
        assert!(reservable(1 << 20));
        assert!(!reservable(u64::MAX));
        assert!(!reservable(isize::MAX as u64));
    }
}
