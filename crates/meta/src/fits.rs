#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! FITS (Flexible Image Transport System, the FITS 4.0 standard of NASA / IAU) headers: the format of astrophotography
//! cameras and of the images astrophotography software exports (issue #1604). A FITS header is no Exif block, so the
//! cards that say when a picture was taken and with what are read here; `lcc-raw` (`vendor/fits.rs`) decodes the pixels
//! and finds the image's header through this module too.
//!
//! Sources: the FITS standard, read as a reference (the header cards, the order of the data, `BITPIX`, `PCOUNT`). The
//! `ROWORDER` card is not in the standard: it is a convention of astrophotography software (KStars reads it), read as
//! KStars' reader documents it. No decoder source was copied.
//!
//! - A header is 2880-byte blocks of 80-byte ASCII cards, ending with `END`. A file's first card is
//!   `SIMPLE  =                    T` (and it is a standard FITS file only when the value is `T`).
//! - A card is `KEYWORD = value / comment`: a logical (`T`, `F`), an integer, a real (a `D` exponent as the standard
//!   writes it) or a string in single quotes (`''` inside it is a quote; trailing blanks are not part of it).
//! - A file is header units one after another, each a header and its data: the primary unit first, then extensions
//!   (`XTENSION`: `IMAGE`, `BINTABLE`, …). An image's data is one cell for every point of its axes (`NAXIS1` is the
//!   fastest-varying axis: columns), `BITPIX` bits each, in whole blocks.
//! - `DATE-OBS` is the capture time (`YYYY-MM-DD`, `YYYY-MM-DDThh:mm:ss`, with a fraction of a second; UTC unless it
//!   states a zone; older files write a space where the standard has `T`), `EXPTIME` the exposure in seconds,
//!   `INSTRUME` the instrument (for a camera, its model), `OBJECT` the target (the picture's title), `FOCALLEN` the
//!   focal length in millimetres. `ROWORDER = 'BOTTOM-UP'` says the file keeps its bottom row first.
use crate::Metadata;
use lcc_geom::Orientation;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Bytes in a header or data block, and in a card.
pub const BLOCK: usize = 2880;
pub const CARD: usize = 80;
/// Header blocks read looking for `END` (a header whose `END` is in block `MAX_BLOCKS` is read; one that ends later is
/// [`Problem::TooLong`]).
pub const MAX_BLOCKS: usize = 4096;
/// Header units walked looking for an image.
pub const MAX_UNITS: usize = 256;

/// Whether a file is FITS: its first card is `SIMPLE  =` (the value is read with the header).
pub fn is_fits(bytes: &[u8]) -> bool {
    bytes.starts_with(b"SIMPLE  =")
}

/// A header unit's keyword cards: each keyword with the text of its value. A keyword that appears twice is a
/// malformed header; the first one is kept, as every reader keeps it. (Keyed, so that a header of any number of cards
/// costs a number of lookups in proportion to it: the cards are read from files that may be hostile.)
///
/// A card is ASCII by the standard, but capture software writes what it has (`OBJECT = 'Andromède'`, a degree sign in a
/// comment): a card that is UTF-8 is read as it is, one that is not (a Latin-1 or Windows-1252 file) byte for byte as
/// the characters of the same number, and only the keyword and the `= ` after it must be ASCII.
#[derive(Debug, Default)]
pub struct Cards<'a> {
    entries: BTreeMap<&'a str, Cow<'a, str>>,
}

impl<'a> Cards<'a> {
    fn push(&mut self, raw: &'a [u8]) {
        match std::str::from_utf8(raw) {
            Ok(card) => {
                if let Some((key, value)) = split_card(card) {
                    self.entries.entry(key).or_insert(Cow::Borrowed(value));
                }
            }
            Err(_) => {
                let latin1: String = raw.iter().map(|&b| char::from(b)).collect();
                if let Some((key, value)) = split_card(&latin1) {
                    // (the keyword is ASCII, so the bytes of the card's start are the keyword's own)
                    if let Some(key) = raw.get(..key.len()).and_then(|k| std::str::from_utf8(k).ok()) {
                        self.entries.entry(key).or_insert_with(|| Cow::Owned(value.to_string()));
                    }
                }
            }
        }
    }

    /// The text of a card's value, without its comment.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|v| &**v)
    }

    /// A logical value.
    pub fn flag(&self, key: &str) -> Option<bool> {
        match self.get(key)?.trim() {
            "T" => Some(true),
            "F" => Some(false),
            _ => None,
        }
    }

    /// An integer value.
    pub fn int(&self, key: &str) -> Option<i64> {
        self.get(key)?.trim().parse().ok()
    }

    /// A real value (a `D` exponent as the standard writes it), when finite.
    pub fn real(&self, key: &str) -> Option<f64> {
        let text = self.get(key)?.trim();
        (!text.is_empty()).then(|| text.replace(['D', 'd'], "E")).and_then(|t| t.parse().ok()).filter(|v: &f64| v.is_finite())
    }

    /// A string value without its quotes (`''` inside it is a quote), trailing blanks dropped.
    pub fn text(&self, key: &str) -> Option<String> {
        let inner = self.get(key)?.trim_start().strip_prefix('\'')?;
        let end = string_end(inner).unwrap_or(inner.len());
        Some(inner.get(..end)?.replace("''", "'").trim_end().to_string())
    }
}

/// Keyword and value text of a card (`KEYWORD = value / comment`). `None` for `END`, `COMMENT`, `HISTORY`, blank and
/// malformed cards.
fn split_card(card: &str) -> Option<(&str, &str)> {
    // (the keyword and the `= ` are ASCII; the rest of the card, the comment's degree sign say, may not be)
    if !card.as_bytes().get(..10)?.is_ascii() {
        return None;
    }
    let key = card.get(..8)?.trim_end();
    let value = card.get(8..)?.strip_prefix("= ")?;
    let named = !key.is_empty() && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    (named && key != "END").then_some((key, value_text(value)))
}

/// A card's value without its comment: a `/` ends it unless it is inside a string. (A free-format card may have blanks
/// before its value: a string is found after them, as [`Cards::text`] does.)
fn value_text(value: &str) -> &str {
    let value = value.trim_start();
    match value.strip_prefix('\'').and_then(string_end) {
        // the string's closing quote (one past the opening one) is part of the value
        Some(end) => value.get(..end.checked_add(2).unwrap_or(value.len())).unwrap_or(value),
        None => value.split('/').next().unwrap_or(value),
    }
}

/// Where a string that starts right after a `'` ends: the offset of the `'` that closes it (`''` inside it is a
/// quote). `None` when nothing closes it.
fn string_end(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    while let Some((at, c)) = chars.next() {
        if c == '\'' {
            match chars.clone().next() {
                // `''` is a quote inside the string: both are passed over
                Some((_, '\'')) => chars.next(),
                _ => return Some(at),
            };
        }
    }
    None
}

/// Why the header of a FITS file's image could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The file does not start with the `SIMPLE` card.
    NotFits,
    /// The file does not follow the standard (`SIMPLE = F`).
    NotStandard,
    /// A header ends before its `END` card.
    NoEnd,
    /// A header of more blocks than are read.
    TooLong,
    /// A data size that overflows, or is more than this build reads.
    TooLarge,
    /// A card is missing or malformed: what is wrong with it.
    Card(&'static str),
    /// No image among the header units walked.
    NoImage,
}

/// The cards of the header unit that starts at byte `at`, and where its data starts.
fn unit_header(bytes: &[u8], at: usize) -> Result<(Cards<'_>, usize), Problem> {
    let mut cards = Cards::default();
    let mut pos = at;
    for _ in 0..MAX_BLOCKS {
        let block = bytes.get(pos..).and_then(|b| b.get(..BLOCK)).ok_or(Problem::NoEnd)?;
        for raw in block.as_chunks::<CARD>().0 {
            // (`END` is found on the bytes: a stray byte in the card's blank padding does not hide it)
            if raw.get(..8).is_some_and(|k| k.trim_ascii_end() == b"END") {
                return Ok((cards, pos.checked_add(BLOCK).ok_or(Problem::TooLarge)?));
            }
            cards.push(raw);
        }
        pos = pos.checked_add(BLOCK).ok_or(Problem::TooLarge)?;
    }
    Err(Problem::TooLong)
}

/// The bytes a header unit's data takes, in whole blocks: its data array (one cell for every point of its axes) and
/// its `PCOUNT` supplementary cells (a table's heap), `BITPIX` bits each.
fn unit_bytes(axes: &[usize], bitpix: i64, pcount: Option<i64>) -> Result<usize, Problem> {
    let bits = match bitpix {
        8 | 16 | 32 | 64 | -32 | -64 => bitpix.unsigned_abs(),
        _ => return Err(Problem::Card("BITPIX is not 8, 16, 32, 64, -32 or -64")),
    };
    let mut array = 1u64;
    for &axis in axes {
        array = array.checked_mul(axis as u64).ok_or(Problem::TooLarge)?;
    }
    // a header with no axes has no data array
    let array = if axes.is_empty() { 0 } else { array };
    let pcount = u64::try_from(pcount.unwrap_or(0)).map_err(|_| Problem::Card("PCOUNT is negative"))?;
    let cells = array.checked_add(pcount).ok_or(Problem::TooLarge)?;
    let block = u64::try_from(BLOCK).unwrap_or(2880);
    let bytes = cells.checked_mul(bits.div_ceil(8)).ok_or(Problem::TooLarge)?;
    let padded = bytes.checked_add(block.saturating_sub(1)).and_then(|n| n.checked_div(block)).and_then(|n| n.checked_mul(block));
    usize::try_from(padded.ok_or(Problem::TooLarge)?).map_err(|_| Problem::Card("the data is larger than this build reads"))
}

/// An image's header unit.
#[derive(Debug)]
pub struct Image<'a> {
    pub cards: Cards<'a>,
    /// `BITPIX`: bits to a sample (negative for IEEE floats).
    pub bitpix: i64,
    /// The lengths of `NAXIS1`, `NAXIS2`, … (`NAXIS1` is the width).
    pub axes: Vec<usize>,
    /// Offset of the data.
    pub data: usize,
    /// A tile-compressed image (`ZIMAGE = T`): its data is a table of compressed tiles, not samples.
    pub compressed: bool,
}

/// The header unit of a file's image: the primary unit's, or when that has no data (`NAXIS` 0), the first `IMAGE`
/// extension's. A tile-compressed image (`ZIMAGE`) is found too, and said so.
pub fn image_header(bytes: &[u8]) -> Result<Image<'_>, Problem> {
    if !is_fits(bytes) {
        return Err(Problem::NotFits);
    }
    let mut at = 0usize;
    for index in 0..MAX_UNITS {
        let (cards, data) = unit_header(bytes, at)?;
        if index == 0 && cards.flag("SIMPLE") != Some(true) {
            return Err(Problem::NotStandard);
        }
        let naxis = cards.int("NAXIS").ok_or(Problem::Card("the header has no NAXIS"))?;
        let bitpix = cards.int("BITPIX").ok_or(Problem::Card("the header has no BITPIX"))?;
        if !(0..=999).contains(&naxis) {
            return Err(Problem::Card("NAXIS is not between 0 and 999"));
        }
        let mut axes: Vec<usize> = Vec::with_capacity(usize::try_from(naxis).unwrap_or(0));
        for i in 1..=naxis {
            let axis = cards.int(&format!("NAXIS{i}")).ok_or(Problem::Card("an axis has no length"))?;
            axes.push(usize::try_from(axis).map_err(|_| Problem::Card("an axis length is negative or too large"))?);
        }
        let compressed = cards.flag("ZIMAGE") == Some(true);
        let image = index == 0 || cards.text("XTENSION").as_deref() == Some("IMAGE") || compressed;
        if image && !axes.is_empty() {
            return Ok(Image { cards, bitpix, axes, data, compressed });
        }
        at = data.checked_add(unit_bytes(&axes, bitpix, cards.int("PCOUNT"))?).ok_or(Problem::TooLarge)?;
        // a well-formed file may end here (a primary header without data and no extensions)
        if at >= bytes.len() {
            break;
        }
    }
    Err(Problem::NoImage)
}

/// `DATE-OBS` as the capture time: `YYYY-MM-DD`, `YYYY-MM-DDThh:mm:ss`, with a fraction of a second. With no time
/// zone of its own it is UTC (the standard's). Older files write a space where the standard has `T`.
fn capture_time(card: &str) -> Option<crate::DateTime> {
    let iso = match card.as_bytes().get(10) {
        Some(&b' ') => format!("{}T{}", card.get(..10)?, card.get(11..)?),
        _ => card.to_string(),
    };
    let mut at = crate::DateTime::parse_iso(&iso)?;
    if at.offset_minutes.is_none() {
        at.offset_minutes = Some(0);
    }
    Some(at)
}

/// What a FITS file's image header states as photo metadata: pixel size, capture time (`DATE-OBS`), exposure
/// (`EXPTIME`), camera model (`INSTRUME`), title (`OBJECT`), focal length (`FOCALLEN`) and, for a file that keeps its
/// bottom row first (`ROWORDER`), the turn that makes it upright. `None` for any other file and for a FITS file whose
/// image header cannot be read.
pub fn metadata(bytes: &[u8]) -> Option<Metadata> {
    if !is_fits(bytes) {
        return None;
    }
    let image = image_header(bytes).ok()?;
    let cards = &image.cards;
    // (a compressed image's axes count table rows and the bytes in them, not pixels)
    let (width, height) = match (image.compressed, image.axes.as_slice()) {
        (false, [w, h, ..]) => (Some(u32::try_from(*w).unwrap_or(u32::MAX)), Some(u32::try_from(*h).unwrap_or(u32::MAX))),
        _ => (None, None),
    };
    Some(Metadata {
        width,
        height,
        capture_time: cards.text("DATE-OBS").as_deref().and_then(capture_time),
        exposure_time: cards.real("EXPTIME").filter(|e| e.is_finite() && *e > 0.0),
        model: cards.text("INSTRUME").filter(|s| !s.is_empty()),
        title: cards.text("OBJECT").filter(|s| !s.is_empty()),
        focal_length: cards.real("FOCALLEN").filter(|f| f.is_finite() && *f > 0.0),
        orientation: cards.text("ROWORDER").filter(|o| o.eq_ignore_ascii_case("BOTTOM-UP")).map(|_| Orientation::FlipV),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::arithmetic_side_effects)]

    use super::*;

    fn card(text: &str) -> String {
        // (80 bytes, not 80 characters: a card may hold a degree sign)
        let mut card = text.to_string();
        while card.len() < CARD {
            card.push(' ');
        }
        card
    }

    fn kw(name: &str, value: impl std::fmt::Display) -> String {
        card(&format!("{name:<8}= {value:>20}"))
    }

    fn text(name: &str, value: &str) -> String {
        card(&format!("{name:<8}= '{value:<8}'"))
    }

    /// A header unit and its data, in whole blocks.
    fn unit(cards: &[String], data: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = cards.iter().flat_map(|c| c.as_bytes().iter().copied()).collect();
        out.extend_from_slice(b"END");
        out.resize(out.len().div_ceil(BLOCK) * BLOCK, b' ');
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        out
    }

    fn image(w: u32, h: u32) -> Vec<String> {
        vec![card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", 2), kw("NAXIS1", w), kw("NAXIS2", h)]
    }

    fn fits(extra: &[String]) -> Vec<u8> {
        let mut cards = image(4, 2);
        cards.extend_from_slice(extra);
        unit(&cards, &[0; 16])
    }

    #[test]
    fn the_cards_fill_the_metadata() {
        assert!(!is_fits(b"II*\0\0\x08\0\0"));
        assert!(metadata(b"not a FITS file").is_none());
        let at = |h: u8, m: u8, s: u8, millis: u16| crate::DateTime {
            year: 2026,
            month: 11,
            day: 28,
            hour: h,
            minute: m,
            second: s,
            millis,
            offset_minutes: Some(0),
            ..Default::default()
        };
        let m = metadata(&fits(&[
            text("DATE-OBS", "2026-11-28T12:34:56.789"),
            kw("EXPTIME", "120.5"),
            text("INSTRUME", "ZWO ASI2600MC"),
            text("OBJECT", "M 31 / Andromeda"),
            kw("FOCALLEN", 530),
            text("TELESCOP", "Askol 130/730"),
            text("OBSERVER", "Jane Doe"),
            kw("GAIN", 120),
            card("COMMENT   a stretched stack"),
            card("HISTORY   Siril 1.4"),
        ]))
        .unwrap();
        assert_eq!((m.width, m.height), (Some(4), Some(2)));
        assert_eq!(m.capture_time, Some(at(12, 34, 56, 789)));
        assert_eq!(m.exposure_time, Some(120.5));
        assert_eq!(m.model.as_deref(), Some("ZWO ASI2600MC"));
        assert_eq!(m.title.as_deref(), Some("M 31 / Andromeda"));
        assert_eq!(m.focal_length, Some(530.0));
        assert_eq!(m.orientation, None);
        // cards that have no counterpart state nothing
        assert!((m.make.is_none() && m.iso.is_none() && m.lens_model.is_none() && m.artist.is_none()));

        // the bare header states the size and nothing else
        let m = metadata(&fits(&[])).unwrap();
        assert_eq!((m.width, m.height), (Some(4), Some(2)));
        assert!(m.capture_time.is_none() && m.exposure_time.is_none() && m.model.is_none() && m.title.is_none() && m.focal_length.is_none());

        // the capture time: the standard's forms, an older file's space, the date alone, a zone of its own
        let time = |value: &str| metadata(&fits(&[text("DATE-OBS", value)])).unwrap().capture_time;
        assert_eq!(time("2026-11-28T12:34:56"), Some(at(12, 34, 56, 0)));
        assert_eq!(time("2026-11-28 12:34:56"), Some(at(12, 34, 56, 0)));
        assert_eq!(time("2026-11-28"), Some(at(0, 0, 0, 0)));
        let t = time("2026-11-28T12:34:56+02:00").unwrap();
        assert_eq!((t.hour, t.offset_minutes), (12, Some(120)));
        for bad in ["yesterday", "2026-13-28", "2026-02-30", "2026-11-28T25:00:00", "20261128", "1666-02-30"] {
            assert_eq!(time(bad), None, "{bad}");
        }

        // values that are not numbers, or not positive, are ignored
        let m =
            metadata(&fits(&[kw("EXPTIME", "NaN"), kw("FOCALLEN", -5), kw("EXPTIME", "2.5D1"), text("INSTRUME", "        "), text("OBJECT", "")]))
                .unwrap();
        // (the first `EXPTIME` is the one read: a NaN is not stated)
        assert!(m.exposure_time.is_none() && m.focal_length.is_none() && m.model.is_none() && m.title.is_none());
        assert_eq!(metadata(&fits(&[kw("EXPTIME", "2.5D1")])).unwrap().exposure_time, Some(25.0));
        assert_eq!(metadata(&fits(&[kw("EXPTIME", "INFINITY")])).unwrap().exposure_time, None);

        // strings: a quote written twice, lower case kept, a comment after, blanks dropped
        let m = metadata(&fits(&[text("OBJECT", "O''M 1  "), card("INSTRUME= 'ZWO Camera'          / who took it")])).unwrap();
        assert_eq!(m.title.as_deref(), Some("O'M 1"));
        assert_eq!(m.model.as_deref(), Some("ZWO Camera"));

        // row order
        for (order, upright) in
            [("BOTTOM-UP", Some(Orientation::FlipV)), ("bottom-up", Some(Orientation::FlipV)), ("TOP-DOWN", None), ("SIDEWAYS", None)]
        {
            assert_eq!(metadata(&fits(&[text("ROWORDER", order)])).unwrap().orientation, upright, "{order}");
        }
    }

    /// A header of `blocks` blocks holding `SIMPLE` and then cards with distinct keywords (`K0000000`, ...), `END` the
    /// last card of the last block.
    fn crowded_header(blocks: usize) -> Vec<u8> {
        let slots = blocks * (BLOCK / CARD);
        let mut out = Vec::with_capacity(blocks * BLOCK);
        out.extend_from_slice(card("SIMPLE  =                    T").as_bytes());
        for n in 1..slots - 1 {
            out.extend_from_slice(kw(&format!("K{n:07}"), n).as_bytes());
        }
        out.extend_from_slice(card("END").as_bytes());
        out
    }

    /// D032: a header is read in time in proportion to its cards. Without a keyed index the longest header there is
    /// (147 456 distinct keywords) took ~10^10 string comparisons, tens of seconds, for every read of the file.
    #[test]
    fn a_header_of_the_most_distinct_keywords_is_read_in_a_blink() {
        let header = crowded_header(MAX_BLOCKS);
        assert_eq!(header.len(), MAX_BLOCKS * BLOCK);
        let started = std::time::Instant::now();
        let (cards, data) = unit_header(&header, 0).unwrap();
        let took = started.elapsed();
        assert_eq!(data, MAX_BLOCKS * BLOCK, "END in the last block allowed is found");
        assert_eq!(cards.int("K0000001"), Some(1));
        assert_eq!(cards.int(&format!("K{:07}", MAX_BLOCKS * BLOCK / CARD - 2)), Some((MAX_BLOCKS * BLOCK / CARD - 2) as i64));
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        // one block more than are read: a limit, however the cards go
        assert_eq!(unit_header(&crowded_header(MAX_BLOCKS + 1), 0).err(), Some(Problem::TooLong));
    }

    /// IB08, IB09, D033: what is not ASCII in a card does not cost the card; `END` is found whatever its padding holds.
    #[test]
    fn a_card_with_a_byte_beyond_ascii_keeps_its_value_and_a_stray_byte_does_not_hide_end() {
        let plain = |m: &Metadata| (m.title.clone(), m.model.clone(), m.exposure_time, m.focal_length);
        // UTF-8: a name with an accent, a degree sign in the comments
        let m = metadata(&fits(&[
            text("OBJECT", "Andromède"),
            card("INSTRUME= 'ASI 2600 \u{b0}'   / sensor \u{b0}C"),
            card("EXPTIME =                 30.5 / seconds \u{b1}1"),
            card("FOCALLEN=                  530 / mm \u{3bc}"),
        ]))
        .unwrap();
        assert_eq!(plain(&m), (Some("Andromède".into()), Some("ASI 2600 \u{b0}".into()), Some(30.5), Some(530.0)));
        // Latin-1 (not UTF-8): the byte stands for the character of its number
        let mut file = fits(&[text("OBJECT", "Androm#de"), card("EXPTIME =                 30.5 / seconds #"), kw("FOCALLEN", 530)]);
        for byte in &mut file {
            if *byte == b'#' {
                *byte = 0xe8;
            }
        }
        assert!(std::str::from_utf8(&file).is_err());
        assert_eq!(plain(&metadata(&file).unwrap()), (Some("Androm\u{e8}de".into()), None, Some(30.5), Some(530.0)));
        // a keyword that is not ASCII is no keyword
        let m = metadata(&fits(&[card("OBJ\u{c9}CT  = 'x'")])).unwrap();
        assert!(m.title.is_none());
        // a stray byte in the padding of the `END` card does not hide it: the header ends there, not at the data
        let mut file = fits(&[kw("EXPTIME", 2)]);
        let end = file.windows(4).position(|w| w == b"END ").unwrap();
        file[end + 40] = 0xff;
        let image = image_header(&file).unwrap();
        assert_eq!((image.data, image.axes.clone()), (BLOCK, vec![4, 2]));
        // blanks before a string in a free-format card: the `/` inside it is no comment
        let m = metadata(&fits(&[card("OBJECT  =    'M 31 / Andromeda'  / the galaxy")])).unwrap();
        assert_eq!(m.title.as_deref(), Some("M 31 / Andromeda"));
    }

    #[test]
    fn a_keyword_stated_twice_keeps_its_first_value() {
        let m = metadata(&fits(&[text("OBJECT", "first"), text("OBJECT", "second"), kw("EXPTIME", 1), kw("EXPTIME", 2)])).unwrap();
        assert_eq!((m.title.as_deref(), m.exposure_time), (Some("first"), Some(1.0)));
    }

    #[test]
    fn the_image_is_the_primary_or_the_first_image_extension() {
        let long = unit(&image(4, 2), &[0; 16]);
        let i = image_header(&long).unwrap();
        assert_eq!((i.axes.clone(), i.bitpix, i.data, i.compressed), (vec![4, 2], 16, BLOCK, false));
        // a header of two blocks
        let mut two = image(4, 2);
        two.extend((0..40).map(|n| card(&format!("COMMENT filler number {n}"))));
        assert_eq!(image_header(&unit(&two, &[0; 16])).unwrap().data, 2 * BLOCK);

        // an empty primary, a table with its heap, then the image
        let empty = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")], &[]);
        let mut f = empty.clone();
        f.extend(unit(
            &[
                text("XTENSION", "BINTABLE"),
                kw("BITPIX", 8),
                kw("NAXIS", 2),
                kw("NAXIS1", 8),
                kw("NAXIS2", 3),
                kw("PCOUNT", 16),
                kw("GCOUNT", 1),
                kw("TFIELDS", 0),
            ],
            &[0x5a; 24 + 16],
        ));
        let mut picture = image(6, 5);
        picture.insert(0, text("XTENSION", "IMAGE"));
        picture.push(text("OBJECT", "M 31"));
        f.extend(unit(&picture, &[0; 60]));
        let i = image_header(&f).unwrap();
        assert_eq!((i.axes.clone(), i.data), (vec![6, 5], 4 * BLOCK));
        assert_eq!(metadata(&f).unwrap().title.as_deref(), Some("M 31"));
        // the image straight after the primary header
        let mut g = empty.clone();
        g.extend(unit(&picture, &[0; 60]));
        assert_eq!(image_header(&g).unwrap().axes, vec![6, 5]);
        // a table alone, or nothing after the primary: no image (a well-formed file either way)
        let mut g = empty.clone();
        g.extend(unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 2), kw("NAXIS1", 8), kw("NAXIS2", 3)], &[0; 24]));
        assert_eq!(image_header(&g).err(), Some(Problem::NoImage));
        assert!(metadata(&g).is_none());
        assert_eq!(image_header(&empty).err(), Some(Problem::NoImage));
        // a tile-compressed image is found and said so: its axes are not pixels
        let mut g = empty;
        g.extend(unit(
            &[
                text("XTENSION", "BINTABLE"),
                kw("BITPIX", 8),
                kw("NAXIS", 2),
                kw("NAXIS1", 8),
                kw("NAXIS2", 10),
                kw("ZIMAGE", "T"),
                text("ZCMPTYPE", "RICE_1"),
                text("OBJECT", "M 31"),
            ],
            &[0; 80],
        ));
        let i = image_header(&g).unwrap();
        assert!(i.compressed);
        let m = metadata(&g).unwrap();
        assert_eq!((m.width, m.height, m.title.as_deref()), (None, None, Some("M 31")));
        // more units without an image than are walked
        let mut g = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")], &[]);
        let table = unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 0)], &[]);
        for _ in 0..MAX_UNITS {
            g.extend_from_slice(&table);
        }
        assert_eq!(image_header(&g).err(), Some(Problem::NoImage));
    }

    #[test]
    fn headers_that_cannot_be_read_say_why() {
        assert_eq!(image_header(b"SIMPLE  =                    T").err(), Some(Problem::NoEnd));
        assert_eq!(
            image_header(&unit(&[card("SIMPLE  =                    F"), kw("BITPIX", 8), kw("NAXIS", 0)], &[])).err(),
            Some(Problem::NotStandard)
        );
        assert_eq!(image_header(b"Not a FITS file at all").err(), Some(Problem::NotFits));
        let base = image(2, 2);
        let card_problem = |cards: &[String]| match image_header(&unit(cards, &[0; 8])) {
            Err(Problem::Card(what)) => what,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            card_problem(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS1", 2), kw("NAXIS2", 2)]),
            "the header has no NAXIS"
        );
        assert_eq!(
            card_problem(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", 3), kw("NAXIS1", 2), kw("NAXIS2", 2)]),
            "an axis has no length"
        );
        let mut bad = base.clone();
        bad[2] = card("NAXIS   =                    2.0");
        assert_eq!(card_problem(&bad), "the header has no NAXIS");
        let mut bad = base.clone();
        bad[4] = kw("NAXIS2", -2);
        assert_eq!(card_problem(&bad), "an axis length is negative or too large");
        // the data of a unit that is passed over must be measured to find the next one
        let skipped = |cards: &[String]| match image_header(&unit(cards, &[])) {
            Err(Problem::Card(what)) => what,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            skipped(&[card("SIMPLE  =                    T"), kw("BITPIX", 12), kw("NAXIS", 0), kw("EXTEND", "T")]),
            "BITPIX is not 8, 16, 32, 64, -32 or -64"
        );
        let mut heap = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")], &[]);
        heap.extend(unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 1), kw("NAXIS1", 2), kw("PCOUNT", -1)], &[]));
        assert_eq!(image_header(&heap).err(), Some(Problem::Card("PCOUNT is negative")));
        // huge sizes are a limit, never a wrap
        let mut heap = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")], &[]);
        heap.extend(unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 32), kw("NAXIS", 2), kw("NAXIS1", u32::MAX), kw("NAXIS2", u32::MAX)], &[]));
        assert_eq!(image_header(&heap).err(), Some(Problem::TooLarge));
        // a header that never ends, short and long
        let comments = card("COMMENT no end in sight");
        let endless = [card("SIMPLE  =                    T"), comments.clone(), comments.clone()].concat();
        assert_eq!(image_header(endless.as_bytes()).err(), Some(Problem::NoEnd));
        let endless = [card("SIMPLE  =                    T"), comments.repeat(BLOCK / CARD * MAX_BLOCKS)].concat();
        assert_eq!(image_header(endless.as_bytes()).err(), Some(Problem::TooLong));
        // every truncation of a good file is an error, never a panic; the bytes before `END` are not enough
        let good = fits(&[]);
        for cut in 0..good.len() {
            let _ = image_header(&good[..cut]);
            let _ = metadata(&good[..cut]);
        }
        assert!(image_header(&good[..BLOCK - CARD]).is_err());
        assert!(image_header(&good[..BLOCK]).is_ok(), "the header alone places the data");
    }
}
