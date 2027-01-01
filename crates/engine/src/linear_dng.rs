//! Which DNGs hold linear camera RGB that renders through the camera's profile or keeps its baseline exposure under a
//! base curve, told from the file's header, for the pictures cached of them.
//!
//! The decoder reads the rules themselves from the tags ([`lcc_raw::color::data_scale_ev`],
//! [`crate::camera_preview::linear_dng_profile`]). The catalog does not keep a DNG's colour tags, and a cache key is made
//! before anything is decoded, so this asks the file: its header alone is read, by the same rules. In the app
//! ([`run_in_background`]) a worker thread reads it and the UI only asks for what is known ([`Availability`]); a photo not
//! read yet has the key it always had, and shows its cached picture until the answer is there. Everywhere else the header
//! is read at once.

use crate::availability::{Availability, Waker};
use lcc_catalog::{Photo, Source};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

/// Bump when these files alone render differently: only their cached pictures and smart previews are made again, where
/// `media::RENDER_CACHE_VERSION` would renew every photo's.
///
/// 1: data scaled down for the white-balanced white meet a base curve at the camera's scale. 2: the camera profile's
/// colour in place of the file's plain matrices.
pub const VERSION: u64 = 2;

/// Whether the file at `path` is one of them. Blocking: reads the file's header. A file that takes its look from its own
/// preview instead of the camera profile counts too: only a decode can tell (its pictures are then made again once, the same).
pub fn matches(path: &str) -> bool {
    let Some(info) = crate::vignetting_calibration_placement::header_info(path) else { return false };
    info.linear_dng_color().is_some_and(|color| {
        lcc_raw::color::data_scale_ev_of(color) > 0.0 || crate::camera_preview::linear_dng_profile(color, info.metadata.model.as_deref()).is_some()
    })
}

/// [`matches`], and for a file that cannot be opened now (its drive is away) what it last said: its cached pictures are then
/// still the ones made by the rules, where another key would bring back one from before them.
fn matches_or_last(path: &str) -> bool {
    static MATCHED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    // (a FIFO or a device there is not the photo's file, and is not waited on)
    let there = lcc_readcap::open_read(std::path::Path::new(path), lcc_readcap::Follow::Links).is_ok();
    let now = there && matches(path);
    let mut matched = MATCHED.lock().unwrap_or_else(PoisonError::into_inner);
    if !there {
        return matched.contains(path);
    }
    if now {
        matched.insert(path.to_string());
    } else {
        matched.remove(path);
    }
    now
}

/// What is known of each file asked about: "is it there" answered with [`matches_or_last`].
fn known() -> &'static RwLock<Availability> {
    static KNOWN: OnceLock<RwLock<Availability>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        let mut known = Availability::default();
        known.set_probe(Arc::new(matches_or_last));
        RwLock::new(known)
    })
}

/// Read headers on a worker thread from now on; `wake` runs when an answer changed (the app repaints).
pub fn run_in_background(wake: Waker) {
    known().write().unwrap_or_else(PoisonError::into_inner).run_in_background(wake);
}

/// What photo `p`'s cache keys carry for [`VERSION`]: 0, which leaves a key as it is without it, for every photo that is
/// not one of these files (mosaic DNGs, DNGs with a look of their own, the app's pixel-shift merges, all other formats) and
/// for one not read yet. A photo out of reach since the app started therefore shows what was cached before, and its own
/// pictures once its header can be read.
pub(crate) fn cache_term(p: &Photo) -> u64 {
    let Source::File { path } = &p.source else { return 0 };
    if !p.develops_raw() || !p.colour_format().eq_ignore_ascii_case("DNG") {
        return 0;
    }
    let one = known().read().unwrap_or_else(PoisonError::into_inner).exists(path) == Some(true);
    if one { VERSION.wrapping_mul(0x94d0_49bb_1331_11eb) } else { 0 }
}

#[cfg(all(test, unix))]
mod fifo_tests {
    use super::*;

    #[test]
    fn a_fifo_there_is_not_waited_on() {
        let dir = lcc_testkit::TempDir::new("lc-fifo-linear-dng");
        let fifo = dir.join("pipe.dng");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let path = fifo.to_string_lossy().into_owned();
        assert!(!lcc_testkit::within(20, move || matches_or_last(&path)).expect("a FIFO must not be opened"));
    }
}
