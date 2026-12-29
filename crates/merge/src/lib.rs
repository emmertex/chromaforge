//! Photo Merge: HDR merge, panorama stitching and focus stacking (layer L3, no UI dependencies).
//!
//! - [`frame`]: inputs — scene-linear frames from raw files (camera RGB) or standard images.
//! - [`hdr`]: exposure brackets → one scene-linear radiance image (auto-align, exposure
//!   normalisation, saturation-aware weighting, deghosting with an overlay).
//! - [`pano`]: overlapping photos → one panorama (features, matching, RANSAC, rotation bundle
//!   adjustment, spherical/cylindrical/perspective projection, exposure compensation, seams,
//!   multi-band blending, boundary warp, auto crop, fill edges).
//! - [`focus`]: photos focused at different distances → one photo sharp throughout (chained
//!   alignment, sharpness-weighted multi-band fusion, one frame in memory at a time).
//! - [`output`]: results as linear DNGs (16-bit float for HDR) with the source's colour tags.
//!
//! Every algorithm here is our own implementation, from published papers (cited by the modules that follow one);
//! no code from GPL projects was consulted.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod align;
pub mod features;
pub mod flow;
pub mod focus;
pub mod frame;
pub mod half;
pub mod hdr;
pub mod linalg;
pub mod metrics;
pub mod output;
pub mod pano;
pub mod pixelshift;
pub mod pixelshift_registered;
pub mod ransac;
pub mod refine;
pub mod response;
pub mod superres;
pub mod synth;

pub use focus::{FocusOptions, FocusResult, stack_focus};
pub use frame::{
    Frame, FrameColor, RawColour, RawDecode, RawPrepare, load_frame, load_frame_full, load_frame_full_prepared, load_frame_prepared, load_frame_with,
};
pub use hdr::{AlignedFrame, Deghost, HdrFrame, HdrOptions, HdrResult, merge_hdr, merge_hdr_frames, merge_hdr_frames_aligned};
pub use output::{DngSamples, write_linear_dng, write_photo_merge_dng};
pub use pano::{PanoOptions, PanoResult, Projection, stitch};
pub use superres::super_resolve;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum MergeError {
    #[error("{0} photo(s) selected; at least {1} are needed")]
    TooFew(usize, usize),
    #[error("{0} photo(s) selected; a stitch of more than {1} is refused: matching every pair would take far too long")]
    TooMany(usize, usize),
    #[error("{0}")]
    Mismatch(String),
    #[error("could not read a photo: {0}")]
    Decode(String),
    #[error("{0}")]
    NoOverlap(String),
    #[error("cancelled")]
    Cancelled,
    #[error("could not write the result: {0}")]
    Output(String),
    /// The reference photo's opcode lists were damaged or too long to be read whole (the count is how many opcodes could not
    /// be read): the result would silently lack them, so it is not written ([`lcc_raw::RawError::OpcodesUnread`]).
    #[error("{}", lcc_raw::opcodes::unread_message(*.0))]
    OpcodesUnread(usize),
}

impl MergeError {
    /// The error of a DNG that could not be written: the typed refusal for opcodes that were not read
    /// ([`lcc_raw::RawError::OpcodesUnread`]), else [`MergeError::Output`] with the writer's message. The one mapping every
    /// merge output goes through.
    pub(crate) fn from_dng_write(e: lcc_raw::RawError) -> MergeError {
        match e {
            lcc_raw::RawError::OpcodesUnread { unread } => MergeError::OpcodesUnread(unread),
            e => MergeError::Output(e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, MergeError>;

/// Progress callback: `(fraction 0..1, stage)`; return `false` to cancel.
pub type Progress<'a> = dyn Fn(f32, &str) -> bool + Sync + 'a;

/// A progress callback that ignores progress and never cancels.
pub fn no_progress(_: f32, _: &str) -> bool {
    true
}

pub(crate) fn check(p: &Progress, f: f32, stage: &str) -> Result<()> {
    if p(f.clamp(0.0, 1.0), stage) { Ok(()) } else { Err(MergeError::Cancelled) }
}
