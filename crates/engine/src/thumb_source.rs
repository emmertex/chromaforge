//! A grid thumbnail made from a picture already stored, instead of reading the raw again: the photo's 512 px
//! thumbnail, another larger one, or its large preview, scaled down each time. Nothing made here is stored.

use std::sync::{Arc, LazyLock};

use lcc_preview::{Hash128, PreviewCache};
use lcc_raster::resample::{Filter, fit_size, try_resize};
use lcc_raster::{Image, Rgba8};

/// What a [`stored_only`](crate::media::RenderJob::stored_only) render answers when nothing stored serves it.
pub const NOT_STORED: &str = "no stored picture";

/// The stored pictures a thumbnail of `bucket` px may be made from. Every key was made from the photo's current
/// settings: never a latest or kept picture, a camera picture or a draft.
#[derive(Clone, Debug)]
pub struct StoredSources {
    pub(crate) bucket: usize,
    /// The photo's 512 px thumbnail: it wins over a smaller one stored at this size.
    pub(crate) full: Vec<Hash128>,
    /// Tried after the job's own key: the other larger thumbnails, then the large preview.
    pub(crate) others: Vec<Hash128>,
    /// Answer [`NOT_STORED`] instead of reading the original when nothing stored serves the job
    /// ([`crate::media::RenderJob::stored_only`]).
    pub(crate) only: bool,
}

impl StoredSources {
    /// The thumbnail of `bucket` from the first of `keys` that holds a whole picture at least that large.
    /// The picture read for it is not put in the memory cache: only the small one stays, as the cell's texture.
    pub(crate) fn picture(&self, cache: &PreviewCache, generation: u64, keys: &[Hash128]) -> Option<Rgba8> {
        keys.iter().find_map(|&k| {
            if cache.generation() != generation || !self.large_enough(cache, k) {
                return None;
            }
            let big = cache.get_in_memory(k).or_else(|| cache.disk()?.get(k).map(Arc::new))?;
            scaled(&big, self.bucket)
        })
    }

    /// Never enlarged: the picture's long side, from memory or its file's header, reaches the bucket.
    fn large_enough(&self, cache: &PreviewCache, key: Hash128) -> bool {
        let size = cache.get_in_memory(key).map(|i| (i.width, i.height)).or_else(|| cache.disk()?.plain_dims(key));
        size.is_some_and(|(w, h)| w.max(h) >= self.bucket)
    }
}

static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| std::array::from_fn(|v| lcc_color::transfer::srgb_to_linear(v as f32 / 255.0)));

/// `big` scaled so its long side is `edge`: Mitchell in linear light. `big` itself when it is no larger, `None`
/// without the memory for it (a large preview can be very large).
pub(crate) fn scaled(big: &Rgba8, edge: usize) -> Option<Rgba8> {
    if big.width.max(big.height) <= edge {
        return Some(big.clone());
    }
    let (w, h) = fit_size(big.width, big.height, edge, edge);
    let lin = |v: u8| LINEAR.get(usize::from(v)).copied().unwrap_or(0.0);
    let mut data = Vec::new();
    data.try_reserve_exact(big.data.len()).ok()?;
    data.extend(big.data.iter().map(|p| [lin(p[0]), lin(p[1]), lin(p[2])]));
    let out = try_resize(&Image::<[f32; 3]> { width: big.width, height: big.height, data }, w, h, Filter::Mitchell).ok()?;
    let byte = |v: f32| (lcc_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
    let data = out.data.iter().map(|p| [byte(p[0]), byte(p[1]), byte(p[2]), 255]).collect();
    Some(Rgba8 { width: out.width, height: out.height, data })
}

#[cfg(test)]
mod tests;
