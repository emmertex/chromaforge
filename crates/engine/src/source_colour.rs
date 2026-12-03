//! What a photo's source file says about its colour: bits per channel, colour model and ICC profile name (smart-album
//! fields Bits Per Channel, Source Color Mode, Source Color Profile). New photos get it at import ([`of_bytes`], from
//! the bytes import already holds); photos from before get it from the background pass
//! ([`crate::source_colour_scan`]).
//!
//! The formats split three ways: a raw file is a colour filter array whose depth the raw reader knows
//! ([`lcc_raw::probe_info`]), JPEG XL needs its codestream parsed ([`lcc_codecs::jxl_source_colour`]), and the rest
//! are read from their headers ([`lcc_meta::colour_source::read`]). A file none of them recognises says nothing.

use lcc_meta::{ColourModel, READER_VERSION, SourceColour};

/// The source colour of a file's bytes. A video, or a file in no format this knows, says nothing
/// ([`SourceColour::nothing_found`]).
pub fn of_bytes(bytes: &[u8]) -> SourceColour {
    if lcc_raw::probe(bytes).is_some() {
        // a raw variant that can't be probed still is a colour filter array, of a depth not known
        let bits = lcc_raw::probe_info(bytes).map(|i| u8::try_from(i.bits).unwrap_or(0)).unwrap_or(0);
        return SourceColour { bits, model: ColourModel::Raw, profile: String::new(), version: READER_VERSION };
    }
    if lcc_codecs::sniff(bytes) == Some(lcc_codecs::Format::Jxl) {
        return match lcc_codecs::jxl_source_colour(bytes) {
            Some(f) => SourceColour {
                bits: f.bits,
                model: if f.gray { ColourModel::Gray } else { ColourModel::Rgb },
                profile: f.icc.as_deref().and_then(lcc_meta::icc_description).unwrap_or_default(),
                version: READER_VERSION,
            },
            None => SourceColour::nothing_found(),
        };
    }
    let mut found = lcc_meta::colour_source::read(bytes).unwrap_or_else(SourceColour::nothing_found);
    // a PNG's profile is deflated inside its `iCCP` chunk, which the PNG decoder reads (bounded)
    if bytes.starts_with(b"\x89PNG")
        && let Some(name) = lcc_codecs::png_icc_profile(bytes).as_deref().and_then(lcc_meta::icc_description)
    {
        found.profile = name;
    }
    found
}

#[cfg(test)]
mod tests;
