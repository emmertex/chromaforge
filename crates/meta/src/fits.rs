#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! FITS (Flexible Image Transport System, the FITS 4.0 standard of NASA / IAU) headers: the format of astrophotography
//! cameras and of the images astrophotography software exports (issue #1604). A FITS header is no Exif block, so the
//! cards that say when a picture was taken and with what are read here; `lcc-raw` (`vendor/fits.rs`) decodes the pixels
//! and finds the image's header through this module too.
//!
//! Sources: the FITS standard, read as a reference (the header cards, the order of the data, `BITPIX`, `PCOUNT`, `GCOUNT`). The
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
//! - The observing site (`OBSGEO-*`, `SITELAT` / `SITELONG` / `SITEELEV`, `LAT-OBS` / `LONG-OBS` / `ALT-OBS`) is the
//!   photographer's own position: it is read as the photo's GPS position, and a site card that gives none is reported
//!   ([`Site`]). Other cards (`TELESCOP`, `OBSERVER`, `GAIN`, `FILTER`, `IMAGETYP`, binning, `CCD-TEMP`) have no
//!   photo-metadata field to go in and are not read; a malformed `NAXIS`, `BITPIX`, `PCOUNT` or `GCOUNT` says so, but any other
//!   malformed value reads as absent. A string continued with `CONTINUE` is read as its first card.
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
    /// A `HIERARCH` card named a position ([`HIERARCH_SITE_WORDS`]).
    hierarch_site: bool,
}

impl<'a> Cards<'a> {
    fn push(&mut self, raw: &'a [u8]) {
        if raw.starts_with(b"HIERARCH") {
            let name = raw.split(|&b| b == b'=').next().unwrap_or_default().to_ascii_uppercase();
            let name = String::from_utf8_lossy(&name);
            self.hierarch_site |= HIERARCH_SITE_WORDS.iter().any(|w| name.contains(w));
        }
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

/// A header unit's `PCOUNT` or `GCOUNT`: `absent` when the card is not there, an error when it is not a whole number
/// or is negative.
fn count(cards: &Cards<'_>, key: &str, absent: u64, malformed: &'static str, negative: &'static str) -> Result<u64, Problem> {
    match cards.get(key).map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(absent),
        Some(_) => u64::try_from(cards.int(key).ok_or(Problem::Card(malformed))?).map_err(|_| Problem::Card(negative)),
    }
}

/// The bytes a header unit's data takes, in whole blocks: `GCOUNT` groups of its data array (one cell for every point of
/// its axes) and its `PCOUNT` supplementary cells (a table's heap), `BITPIX` bits each.
fn unit_bytes(axes: &[usize], bitpix: i64, pcount: u64, gcount: u64) -> Result<usize, Problem> {
    let bits = match bitpix {
        8 | 16 | 32 | 64 | -32 | -64 => bitpix.unsigned_abs(),
        _ => return Err(Problem::Card("BITPIX is not 8, 16, 32, 64, -32 or -64")),
    };
    let mut array = 1u64;
    for &axis in axes {
        array = array.checked_mul(u64::try_from(axis).map_err(|_| Problem::TooLarge)?).ok_or(Problem::TooLarge)?;
    }
    // a header with no axes has no data array
    let array = if axes.is_empty() { 0 } else { array };
    let cells = array.checked_add(pcount).and_then(|n| n.checked_mul(gcount)).ok_or(Problem::TooLarge)?;
    let block = u64::try_from(BLOCK).map_err(|_| Problem::TooLarge)?;
    let bytes = cells.checked_mul(bits.div_ceil(8)).ok_or(Problem::TooLarge)?;
    let padded = bytes.checked_add(block.saturating_sub(1)).and_then(|n| n.checked_div(block)).and_then(|n| n.checked_mul(block));
    usize::try_from(padded.ok_or(Problem::TooLarge)?).map_err(|_| Problem::TooLarge)
}

/// A card that must be a whole number: missing, or there but not one, are different things to say.
fn required_int(cards: &Cards<'_>, key: &str, missing: &'static str, malformed: &'static str) -> Result<i64, Problem> {
    match cards.get(key) {
        None => Err(Problem::Card(missing)),
        Some(_) => cards.int(key).ok_or(Problem::Card(malformed)),
    }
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

/// A header unit's `BITPIX` and axis lengths.
fn shape(cards: &Cards<'_>) -> Result<(i64, Vec<usize>), Problem> {
    let naxis = required_int(cards, "NAXIS", "the header has no NAXIS", "NAXIS is not a whole number")?;
    let bitpix = required_int(cards, "BITPIX", "the header has no BITPIX", "BITPIX is not a whole number")?;
    if !(0..=999).contains(&naxis) {
        return Err(Problem::Card("NAXIS is not between 0 and 999"));
    }
    let mut axes: Vec<usize> = Vec::with_capacity(usize::try_from(naxis).unwrap_or(0));
    for i in 1..=naxis {
        let axis = required_int(cards, &format!("NAXIS{i}"), "an axis has no length", "an axis length is not a whole number")?;
        axes.push(usize::try_from(axis).map_err(|_| Problem::Card("an axis length is negative or too large"))?);
    }
    Ok((bitpix, axes))
}

/// Where the unit after the one with these cards starts, its data starting at byte `data`.
fn unit_end(cards: &Cards<'_>, axes: &[usize], bitpix: i64, data: usize) -> Result<usize, Problem> {
    let pcount = count(cards, "PCOUNT", 0, "PCOUNT is not a whole number", "PCOUNT is negative")?;
    let gcount = count(cards, "GCOUNT", 1, "GCOUNT is not a whole number", "GCOUNT is negative")?;
    data.checked_add(unit_bytes(axes, bitpix, pcount, gcount)?).ok_or(Problem::TooLarge)
}

/// The header unit of a file's image: the primary unit's, or when that has no data (`NAXIS` 0), the first `IMAGE`
/// extension's. A tile-compressed image (`ZIMAGE`) is found too, and said so.
pub fn image_header(bytes: &[u8]) -> Result<Image<'_>, Problem> {
    walk(bytes, |_| {})
}

/// [`image_header`], with `visit` given the cards of every header unit walked (the image's last).
fn walk<'a>(bytes: &'a [u8], mut visit: impl FnMut(&Cards<'a>)) -> Result<Image<'a>, Problem> {
    if !is_fits(bytes) {
        return Err(Problem::NotFits);
    }
    let mut at = 0usize;
    for index in 0..MAX_UNITS {
        let (cards, data) = unit_header(bytes, at)?;
        visit(&cards);
        if index == 0 && cards.flag("SIMPLE") != Some(true) {
            return Err(Problem::NotStandard);
        }
        let (bitpix, axes) = shape(&cards)?;
        let compressed = cards.flag("ZIMAGE") == Some(true);
        let image = index == 0 || cards.text("XTENSION").as_deref() == Some("IMAGE") || compressed;
        if image && !axes.is_empty() {
            return Ok(Image { cards, bitpix, axes, data, compressed });
        }
        at = unit_end(&cards, &axes, bitpix, data)?;
        // a well-formed file may end here (a primary header without data and no extensions)
        if at >= bytes.len() {
            break;
        }
    }
    Err(Problem::NoImage)
}

// ---- the observing site ----
//
// A FITS header has no GPS block, but capture software writes where the telescope stands: the standard's
// `OBSGEO-B` / `-L` / `-H` (geodetic latitude, longitude, height) and `OBSGEO-X` / `-Y` / `-Z` (geocentric, metres),
// and by convention `SITELAT` / `SITELONG` / `SITEELEV` (N.I.N.A., MaxIm DL), `LAT-OBS` / `LONG-OBS` / `ALT-OBS`
// (IRAF) and `LATITUDE` / `LONGITUD`. It is the photographer's own position, and read as one (issue: the check that a
// file copied byte for byte holds none inside a private place reads it; `crate::stated_positions`).

/// The cards that state a site's latitude and longitude, each pair in degrees (a decimal number, or a string of
/// degrees, minutes and seconds); east longitude positive.
const SITE_COORDINATES: &[(&str, &str)] = &[("OBSGEO-B", "OBSGEO-L"), ("SITELAT", "SITELONG"), ("LAT-OBS", "LONG-OBS"), ("LATITUDE", "LONGITUD")];
/// The cards that state a site's height above sea level, in metres. (A height is no place by itself: one with no
/// coordinates states no position.)
const SITE_HEIGHTS: &[&str] = &["OBSGEO-H", "SITEELEV", "ALT-OBS"];
/// The geocentric cartesian coordinates of the site (ITRS, metres).
const SITE_CARTESIAN: [&str; 3] = ["OBSGEO-X", "OBSGEO-Y", "OBSGEO-Z"];
/// A `HIERARCH` card's name that says where the site is (`HIERARCH ESO TEL GEOLAT`): its value is not read (the
/// card is not one of the 80-column keywords above), so the file's position is one this code can't give.
const HIERARCH_SITE_WORDS: &[&str] = &["GEOLAT", "GEOLON", "SITELAT", "SITELONG", "LATITUDE", "LONGITUDE"];

/// The positions a FITS file's headers state for where the picture was taken.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Site {
    /// Every position stated, in the order of the header units (the first is the one shown as the photo's).
    pub positions: Vec<crate::Gps>,
    /// A site card is there whose value gives no position (not a number, off the globe, a latitude with no longitude).
    pub unreadable: bool,
}

/// A card's number: its absence, its value, or a value that is not one. A blank value (an undefined one, as the
/// standard allows) and an empty or all-blank string are absence.
enum Stated {
    Absent,
    Value(f64),
    Unreadable,
}

impl Cards<'_> {
    /// `key` as a number: a decimal one, or when the value is a string, degrees (and minutes, seconds) as
    /// [`sexagesimal`] reads them.
    fn angle(&self, key: &str) -> Stated {
        let Some(raw) = self.get(key).map(str::trim).filter(|r| !r.is_empty()) else { return Stated::Absent };
        let value = match raw.strip_prefix('\'') {
            // a closed string of blanks (`'        '`) states nothing, as `''` does
            Some(inner) if string_end(inner).is_some() && self.text(key).is_some_and(|t| t.trim().is_empty()) => return Stated::Absent,
            Some(_) => self.text(key).as_deref().and_then(sexagesimal),
            None => self.real(key),
        };
        value.map_or(Stated::Unreadable, Stated::Value)
    }
}

/// An angle as degrees: `-12.5`, `12 30 00`, `-12:30:00.5`, `12d30m`, `12°30'00"`, with a hemisphere letter before or
/// after it (`N`, `S`, `E`, `W`; not with a minus sign). `None` for anything else.
fn sexagesimal(text: &str) -> Option<f64> {
    let text = text.trim();
    let first = text.chars().next()?;
    let last = text.chars().next_back()?;
    // (capitals are hemispheres; the units of `12d30m10s` are lower case)
    let (body, hemisphere) = if matches!(last, 'N' | 'S' | 'E' | 'W') {
        (text.get(..text.len().checked_sub(last.len_utf8())?)?, Some(last))
    } else if matches!(first, 'N' | 'S' | 'E' | 'W') {
        (text.get(first.len_utf8()..)?, Some(first))
    } else {
        (text, None)
    };
    let body = body.trim();
    let negative = body.starts_with('-');
    if negative && hemisphere.is_some() {
        return None;
    }
    let separated: String =
        body.chars().map(|c| if matches!(c, ':' | '\u{b0}' | '\'' | '"' | '\u{2032}' | '\u{2033}' | 'd' | 'm' | 's') { ' ' } else { c }).collect();
    let parts = separated.split_whitespace().map(|p| p.parse::<f64>().ok().filter(|v| v.is_finite())).collect::<Option<Vec<f64>>>()?;
    let (degrees, minutes, seconds) = match parts.as_slice() {
        [d] => (*d, 0.0, 0.0),
        [d, m] => (*d, *m, 0.0),
        [d, m, s] => (*d, *m, *s),
        _ => return None,
    };
    // (only the degrees carry a sign: `-0 30 00` is -0.5)
    if minutes < 0.0 || seconds < 0.0 || (parts.len() > 1 && (minutes >= 60.0 || seconds >= 60.0)) {
        return None;
    }
    let magnitude = degrees.abs() + minutes / 60.0 + seconds / 3600.0;
    let south_or_west = matches!(hemisphere, Some('S' | 'W'));
    Some(if negative || south_or_west { -magnitude } else { magnitude })
}

/// A place from latitude and longitude in degrees: a longitude of 180 to 360 is east longitude written that way. `None`
/// for a latitude or a longitude that is no place on the globe.
fn place(latitude: f64, longitude: f64, altitude: Option<f64>) -> Option<crate::Gps> {
    let longitude = if longitude > 180.0 && longitude <= 360.0 { longitude - 360.0 } else { longitude };
    let gps = crate::Gps { latitude, longitude, altitude: altitude.filter(|a| a.is_finite()) };
    gps.on_globe().then_some(gps)
}

/// WGS 84 latitude, longitude (degrees) and height (metres) of a geocentric cartesian position (ITRS, metres): `None`
/// for one that is not near the Earth (a radius of under 1,000 km or over 10,000 km).
fn geodetic(x: f64, y: f64, z: f64) -> Option<crate::Gps> {
    const A: f64 = 6_378_137.0;
    const F: f64 = 1.0 / 298.257_223_563;
    let e2 = F * (2.0 - F);
    let p = x.hypot(y);
    if !(1.0e6..=1.0e7).contains(&p.hypot(z)) {
        return None;
    }
    let mut latitude = z.atan2(p * (1.0 - e2));
    // (a fixed number of rounds: it converges to a nanometre in four)
    for _ in 0..10 {
        let sin = latitude.sin();
        let n = A / (1.0 - e2 * sin * sin).sqrt();
        latitude = (z + e2 * n * sin).atan2(p);
    }
    let (sin, cos) = latitude.sin_cos();
    let height = p * cos + z * sin - A * (1.0 - e2 * sin * sin).sqrt();
    place(latitude.to_degrees(), y.atan2(x).to_degrees(), Some(height))
}

impl Site {
    /// Adds what one header unit's cards state.
    fn absorb(&mut self, cards: &Cards<'_>) {
        let altitude = SITE_HEIGHTS.iter().find_map(|key| match cards.angle(key) {
            Stated::Value(v) => Some(v),
            _ => None,
        });
        let push = |site: &mut Site, gps: Option<crate::Gps>| match gps {
            Some(gps) if !site.positions.contains(&gps) => site.positions.push(gps),
            Some(_) => {}
            None => site.unreadable = true,
        };
        if cards.hierarch_site {
            self.unreadable = true;
        }
        for (latitude, longitude) in SITE_COORDINATES {
            match (cards.angle(latitude), cards.angle(longitude)) {
                (Stated::Absent, Stated::Absent) => {}
                (Stated::Value(la), Stated::Value(lo)) => push(self, place(la, lo, altitude)),
                // a latitude with no longitude, or a card that is no number: a position that can't be given
                _ => self.unreadable = true,
            }
        }
        let [x, y, z] = SITE_CARTESIAN.map(|key| cards.angle(key));
        match (x, y, z) {
            (Stated::Absent, Stated::Absent, Stated::Absent) => {}
            (Stated::Value(x), Stated::Value(y), Stated::Value(z)) => push(self, geodetic(x, y, z)),
            _ => self.unreadable = true,
        }
    }
}

/// Where a FITS file's headers say it was taken: every header unit's, those after the image included (a file copied
/// byte for byte carries them too). `None` for a file that is no FITS file, or whose header up to the image can't be
/// read (the same as [`metadata`]: a file with no image, but a readable header, still has a site). A later extension
/// that can't be read, or more units than [`MAX_UNITS`], makes the site `unreadable`; bytes after the last unit that
/// don't open an extension are not looked at.
pub fn observing_site(bytes: &[u8]) -> Option<Site> {
    match walk(bytes, |_| {}) {
        Ok(_) | Err(Problem::NoImage) => {}
        Err(_) => return None,
    }
    let extension_at = |at: usize| bytes.get(at..).is_some_and(|rest| rest.starts_with(b"XTENSION"));
    let mut site = Site::default();
    let mut at = 0usize;
    for index in 0..MAX_UNITS {
        if index > 0 && !extension_at(at) {
            return Some(site);
        }
        let Ok((cards, data)) = unit_header(bytes, at) else {
            site.unreadable = true;
            return Some(site);
        };
        site.absorb(&cards);
        match shape(&cards).and_then(|(bitpix, axes)| unit_end(&cards, &axes, bitpix, data)) {
            Ok(next) => at = next,
            Err(_) => {
                site.unreadable = true;
                return Some(site);
            }
        }
    }
    site.unreadable |= extension_at(at);
    Some(site)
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
/// (`EXPTIME`), camera model (`INSTRUME`), title (`OBJECT`), focal length (`FOCALLEN`), the position of the site
/// ([`observing_site`]'s first) and, for a file that keeps its bottom row first (`ROWORDER`), the turn that makes it
/// upright. `None` for any other file and for a FITS file whose
/// image header cannot be read.
pub fn metadata(bytes: &[u8]) -> Option<Metadata> {
    let mut site = Site::default();
    let image = walk(bytes, |cards| site.absorb(cards)).ok()?;
    let cards = &image.cards;
    // (a compressed image's axes count table rows and the bytes in them, not pixels)
    // (a length of nothing, or one that is not a pixel size, is not stated)
    let size = |axis: usize| u32::try_from(axis).ok().filter(|n| *n > 0);
    let (width, height) = match (image.compressed, image.axes.as_slice()) {
        (false, [w, h, ..]) => (size(*w), size(*h)),
        _ => (None, None),
    };
    Some(Metadata {
        width,
        height,
        // (`DATE-BEG`, the start of the exposure, when `DATE-OBS` is missing or is not a date)
        capture_time: ["DATE-OBS", "DATE-BEG"].iter().find_map(|key| cards.text(key).as_deref().and_then(capture_time)),
        // (an exposure of 0 s, a bias frame's, states none: a time of nothing is not shown as one)
        exposure_time: cards.real("EXPTIME").filter(|e| e.is_finite() && *e > 0.0),
        model: cards.text("INSTRUME").filter(|s| !s.is_empty()),
        title: cards.text("OBJECT").filter(|s| !s.is_empty()),
        focal_length: cards.real("FOCALLEN").filter(|f| f.is_finite() && *f > 0.0),
        gps: site.positions.first().copied(),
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

    fn gps(latitude: f64, longitude: f64, altitude: Option<f64>) -> crate::Gps {
        crate::Gps { latitude, longitude, altitude }
    }

    fn site_of(extra: &[String]) -> Site {
        observing_site(&fits(extra)).unwrap()
    }

    /// D039, I013, M5-IB07: the observing site the header states is a position of the file.
    #[test]
    fn the_site_cards_state_the_position() {
        let near = |got: crate::Gps, want: crate::Gps| {
            assert!((got.latitude - want.latitude).abs() < 1e-9 && (got.longitude - want.longitude).abs() < 1e-9, "{got:?} != {want:?}");
            assert_eq!(got.altitude.map(|a| (a * 1e3).round()), want.altitude.map(|a| (a * 1e3).round()), "{got:?} != {want:?}");
        };
        let one = |extra: &[String]| {
            let site = site_of(extra);
            assert!(!site.unreadable, "{extra:?}");
            let [only] = site.positions[..] else { panic!("{:?}", site.positions) };
            near(only, metadata(&fits(extra)).unwrap().gps.unwrap());
            only
        };
        // numbers (N.I.N.A. writes them so), with the height
        near(one(&[kw("SITELAT", 47.5), kw("SITELONG", -122.3), kw("SITEELEV", 55.5)]), gps(47.5, -122.3, Some(55.5)));
        near(one(&[kw("OBSGEO-B", 47.5), kw("OBSGEO-L", -122.3), kw("OBSGEO-H", 10)]), gps(47.5, -122.3, Some(10.0)));
        near(one(&[kw("LAT-OBS", -33.25), kw("LONG-OBS", 151.5), kw("ALT-OBS", 3)]), gps(-33.25, 151.5, Some(3.0)));
        near(one(&[kw("LATITUDE", 1), kw("LONGITUD", 2)]), gps(1.0, 2.0, None));
        // strings of degrees, minutes and seconds, in the forms astrophotography software writes
        for (latitude, longitude) in [
            ("+47 30 00", "-122 18 00"),
            ("47:30:00.0", "-122:18:00"),
            ("47 30 00 N", "122 18 00 W"),
            ("N 47 30", "W 122 18"),
            ("47d30m00s", "-122d18m00s"),
            ("47\u{b0}30'00\"", "-122\u{b0}18'00\""),
            ("47.5", "-122.3"),
        ] {
            near(one(&[text("SITELAT", latitude), text("SITELONG", longitude)]), gps(47.5, -122.3, None));
        }
        // east longitude counted to 360
        near(one(&[kw("SITELAT", 10), kw("SITELONG", 237.7)]), gps(10.0, -122.3, None));
        // a card of a larger comment, a blank one, a height alone: none, and nothing unreadable
        assert_eq!(site_of(&[]), Site::default());
        assert_eq!(site_of(&[kw("SITEELEV", 100), kw("OBSGEO-H", 1)]), Site::default(), "a height is no place");
        assert_eq!(site_of(&[card("SITELAT =                      / not known"), card("SITELONG= ''")]), Site::default());
        // geocentric coordinates, as the standard's `OBSGEO-X` / `-Y` / `-Z`: the forward formula of the ellipsoid, then back
        for (lat, lon, height) in [(47.5f64, -122.3f64, 120.0f64), (-33.9, 18.4, 2000.0), (0.0, 0.0, 0.0), (89.99, 45.0, 10.0), (-89.9, -170.0, 0.0)]
        {
            let (a, f) = (6_378_137.0f64, 1.0 / 298.257_223_563);
            let e2 = f * (2.0 - f);
            let (sin, cos) = lat.to_radians().sin_cos();
            let n = a / (1.0 - e2 * sin * sin).sqrt();
            let (x, y, z) =
                ((n + height) * cos * lon.to_radians().cos(), (n + height) * cos * lon.to_radians().sin(), (n * (1.0 - e2) + height) * sin);
            near(one(&[kw("OBSGEO-X", x), kw("OBSGEO-Y", y), kw("OBSGEO-Z", z)]), gps(lat, lon, Some(height)));
        }
        // the site in the primary header of a file whose picture is an extension
        let mut f = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("SITELAT", 10), kw("SITELONG", 20)], &[]);
        let mut picture = image(6, 5);
        picture.insert(0, text("XTENSION", "IMAGE"));
        f.extend(unit(&picture, &[0; 60]));
        assert_eq!(observing_site(&f).unwrap().positions, vec![gps(10.0, 20.0, None)]);
        assert_eq!(metadata(&f).unwrap().gps, Some(gps(10.0, 20.0, None)));
        // ... and a file with no picture (a table alone) has a site too
        let mut g = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("SITELAT", 10), kw("SITELONG", 20)], &[]);
        g.extend(unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 2), kw("NAXIS1", 8), kw("NAXIS2", 3)], &[0; 24]));
        assert!(metadata(&g).is_none());
        assert_eq!(observing_site(&g).unwrap().positions, vec![gps(10.0, 20.0, None)]);
        // two headers that state different places state both
        let mut h = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("SITELAT", 10), kw("SITELONG", 20)], &[]);
        picture.push(kw("SITELAT", 30));
        picture.push(kw("SITELONG", 40));
        h.extend(unit(&picture, &[0; 60]));
        assert_eq!(observing_site(&h).unwrap().positions, vec![gps(10.0, 20.0, None), gps(30.0, 40.0, None)]);
        // not FITS, and a header that can't be read: no answer
        assert_eq!(observing_site(b"II*\0\0\x08\0\0"), None);
        assert_eq!(observing_site(&fits(&[])[..100]), None);
    }

    /// A site card that gives no position is said so, not passed over.
    #[test]
    fn a_site_card_that_gives_no_position_is_unreadable() {
        let hierarch = card("HIERARCH ESO TEL GEOLAT = -24.6253 / telescope latitude");
        for (what, cards) in [
            ("a latitude alone", vec![kw("SITELAT", 10)]),
            ("a longitude alone", vec![kw("OBSGEO-L", 10)]),
            ("a latitude that is no number", vec![text("SITELAT", "far north"), kw("SITELONG", 10)]),
            ("a latitude off the globe", vec![kw("SITELAT", 90.5), kw("SITELONG", 10)]),
            ("a longitude off the globe", vec![kw("SITELAT", 10), kw("SITELONG", 360.5)]),
            ("a number that is not finite", vec![kw("SITELAT", "NaN"), kw("SITELONG", 10)]),
            ("minutes of 60", vec![text("SITELAT", "10 60 00"), kw("SITELONG", 10)]),
            ("a hemisphere and a minus sign", vec![text("SITELAT", "-10 30 S"), kw("SITELONG", 10)]),
            ("one of the three coordinates", vec![kw("OBSGEO-X", 4_000_000), kw("OBSGEO-Y", 3_000_000)]),
            ("coordinates not on the Earth", vec![kw("OBSGEO-X", 0), kw("OBSGEO-Y", 0), kw("OBSGEO-Z", 0)]),
            ("coordinates out in space", vec![kw("OBSGEO-X", 1.0e9), kw("OBSGEO-Y", 0), kw("OBSGEO-Z", 0)]),
            ("a card in a name the standard has no value for", vec![hierarch]),
        ] {
            let site = site_of(&cards);
            assert!(site.unreadable && site.positions.is_empty(), "{what}: {site:?}");
            assert_eq!(metadata(&fits(&cards)).unwrap().gps, None, "{what}");
        }
        // one that reads beside one that does not: the position is kept, the file still can't be vouched for
        let site = site_of(&[kw("SITELAT", 10), kw("SITELONG", 20), kw("LAT-OBS", "x"), kw("LONG-OBS", 1)]);
        assert!(site.unreadable);
        assert_eq!(site.positions, vec![gps(10.0, 20.0, None)]);
    }

    /// A string of blanks states nothing, as an empty one does; an unclosed one is still no number.
    #[test]
    fn a_blank_quoted_site_card_is_no_site() {
        for blank in ["'        '", "''", "'        ' / not set"] {
            let cards = [card(&format!("SITELAT = {blank}")), card(&format!("SITELONG= {blank}"))];
            assert_eq!(site_of(&cards), Site::default(), "{blank}");
        }
        let half = [card("SITELAT = '        '"), kw("SITELONG", 20)];
        assert!(site_of(&half).unreadable, "a longitude alone is still a position that can't be given");
        assert!(site_of(&[card("SITELAT = '12 30"), card("SITELONG= '        '")]).unreadable);
    }

    /// Every header's site is read, those after the image too (a byte-for-byte copy carries them);
    /// one that can't be read is said so, and bytes that open no extension are not looked at.
    #[test]
    fn a_site_in_an_extension_after_the_image_is_read() {
        let later = |cards: &[String]| {
            let mut head = vec![text("XTENSION", "IMAGE"), kw("BITPIX", 8), kw("NAXIS", 1), kw("NAXIS1", 4)];
            head.extend_from_slice(cards);
            unit(&head, &[0; 4])
        };
        let sited = [kw("SITELAT", 30), kw("SITELONG", 40)];
        for between in [0, 2] {
            let mut f = fits(&[]);
            for _ in 0..between {
                f.extend(later(&[]));
            }
            f.extend(later(&sited));
            let site = observing_site(&f).unwrap();
            assert_eq!((site.positions, site.unreadable), (vec![gps(30.0, 40.0, None)], false), "{between}");
        }
        // cut off inside the later header: the card is there for another reader
        let mut cut = fits(&[]);
        cut.extend(later(&sited).into_iter().take(400));
        assert!(observing_site(&cut).unwrap().unreadable);
        // a later header whose data size can't be worked out hides whatever follows it
        let mut bad = fits(&[]);
        bad.extend(unit(&[text("XTENSION", "IMAGE"), kw("BITPIX", 7), kw("NAXIS", 1), kw("NAXIS1", 4)], &[0; 4]));
        assert!(observing_site(&bad).unwrap().unreadable);
        // padding or junk after the last unit is no header
        let mut padded = fits(&[]);
        padded.extend([0u8; 5000]);
        assert_eq!(observing_site(&padded), Some(Site::default()));
    }

    /// Headers past `MAX_UNITS` are not read, and said so: at, one below and one above.
    #[test]
    fn a_file_of_more_header_units_than_are_read_is_unreadable() {
        let empty = unit(&[text("XTENSION", "IMAGE"), kw("BITPIX", 8), kw("NAXIS", 0)], &[]);
        for (units, unreadable) in [(MAX_UNITS - 1, false), (MAX_UNITS, false), (MAX_UNITS + 1, true)] {
            let mut f = fits(&[]);
            for _ in 1..units {
                f.extend_from_slice(&empty);
            }
            assert_eq!(observing_site(&f).unwrap().unreadable, unreadable, "{units} units");
        }
    }

    /// `HIERARCH` names are matched in any case.
    #[test]
    fn a_hierarch_site_name_is_matched_whatever_its_case() {
        for name in ["ESO TEL GEOLAT", "Obs Latitude", "obs sitelong"] {
            let site = site_of(&[card(&format!("HIERARCH {name} = -24.6253"))]);
            assert!(site.unreadable, "{name}");
        }
    }

    /// Geocentric coordinates are a place only within 1,000 to 10,000 km of the Earth's centre.
    #[test]
    fn geocentric_radius_limits_are_pinned() {
        for (x, on_earth) in [(999_999.0, false), (1.0e6, true), (1.000_001e6, true), (9_999_999.0, true), (1.0e7, true), (10_000_001.0, false)] {
            let site = site_of(&[kw("OBSGEO-X", x), kw("OBSGEO-Y", 0), kw("OBSGEO-Z", 0)]);
            assert_eq!((!site.positions.is_empty(), site.unreadable), (on_earth, !on_earth), "{x}");
        }
    }

    /// The edges of the angle reader: where a minute or a second stops being one, and the signs.
    #[test]
    fn angles_are_read_at_their_edges() {
        assert_eq!(sexagesimal("10 59 59"), Some(10.0 + 59.0 / 60.0 + 59.0 / 3600.0));
        assert_eq!(sexagesimal("10 60 00"), None);
        assert_eq!(sexagesimal("10 00 60"), None);
        assert_eq!(sexagesimal("10 -5 00"), None);
        assert_eq!(sexagesimal("-0 30 00"), Some(-0.5), "the sign of a zero degree counts");
        assert_eq!(sexagesimal("0 30 00 S"), Some(-0.5));
        assert_eq!(sexagesimal("S 0 30"), Some(-0.5));
        assert_eq!(sexagesimal("E 10"), Some(10.0));
        assert_eq!(sexagesimal("-10 N"), None);
        assert_eq!(sexagesimal("10 20 30 40"), None);
        assert_eq!(sexagesimal(""), None);
        assert_eq!(sexagesimal("N"), None);
        assert_eq!(sexagesimal("inf"), None);
        assert_eq!(sexagesimal("1e400"), None);
        // 10.0 is within the globe, 90 and 180 are too, and just past is not
        assert!(place(90.0, 180.0, None).is_some() && place(-90.0, -180.0, None).is_some());
        assert!(place(90.000_1, 0.0, None).is_none() && place(0.0, 360.000_1, None).is_none());
        assert_eq!(place(0.0, 180.0, None).map(|g| g.longitude), Some(180.0), "180 is the date line, not 360 back");
        assert_eq!(place(0.0, 180.5, None).map(|g| g.longitude), Some(-179.5));
        assert_eq!(place(0.0, 360.0, None).map(|g| g.longitude), Some(0.0));
    }

    /// A primary header with no data, then `rest`.
    fn after_empty_primary(rest: &[&[u8]]) -> Vec<u8> {
        let mut f = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")], &[]);
        for unit in rest {
            f.extend_from_slice(unit);
        }
        f
    }

    fn picture_extension() -> Vec<u8> {
        let mut picture = image(6, 5);
        picture.insert(0, text("XTENSION", "IMAGE"));
        unit(&picture, &[0; 60])
    }

    /// D034, M5-IB12, M5-IB13: a unit that is passed over is measured as the standard says (`GCOUNT` groups of the
    /// array and the heap), so the next one is found; a count that is no number says so, not "0".
    #[test]
    fn a_unit_with_more_than_one_group_is_measured_whole() {
        let table = |gcount: i64| {
            unit(
                &[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 1), kw("NAXIS1", BLOCK), kw("PCOUNT", 0), kw("GCOUNT", gcount)],
                &vec![0x5a; BLOCK * gcount as usize],
            )
        };
        let f = after_empty_primary(&[&table(2), &picture_extension()]);
        // primary, the table's header and its two groups, then the picture's header
        assert_eq!(image_header(&f).unwrap().data, 5 * BLOCK);
        // the same with a group of one (and no GCOUNT card at all)
        assert_eq!(image_header(&after_empty_primary(&[&table(1), &picture_extension()])).unwrap().data, 4 * BLOCK);
        let heap = |extra: &[String]| {
            let mut cards = vec![text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 1), kw("NAXIS1", 4)];
            cards.extend_from_slice(extra);
            after_empty_primary(&[&unit(&cards, &[0; 4]), &picture_extension()])
        };
        assert_eq!(image_header(&heap(&[])).unwrap().data, 4 * BLOCK);
        let problem = |extra: &[String]| image_header(&heap(extra)).err();
        assert_eq!(problem(&[kw("PCOUNT", "2.5")]), Some(Problem::Card("PCOUNT is not a whole number")));
        assert_eq!(problem(&[text("PCOUNT", "two")]), Some(Problem::Card("PCOUNT is not a whole number")));
        assert_eq!(problem(&[kw("GCOUNT", "1.0")]), Some(Problem::Card("GCOUNT is not a whole number")));
        assert_eq!(problem(&[kw("GCOUNT", -1)]), Some(Problem::Card("GCOUNT is negative")));
        // a blank count is no count (an undefined value); a count of 0 is a unit with no data
        assert_eq!(problem(&[card("PCOUNT  =")]), None);
        assert_eq!(unit_bytes(&[4], 8, 0, 0), Ok(0));
        // the sizes multiply without wrapping
        assert_eq!(problem(&[kw("PCOUNT", i64::MAX), kw("GCOUNT", i64::MAX)]), Some(Problem::TooLarge));
    }

    /// M5-IB10: a number that is not a whole number is not "missing".
    #[test]
    fn a_count_that_is_not_a_whole_number_is_not_called_missing() {
        let card_problem = |cards: &[String]| match image_header(&unit(cards, &[0; 8])) {
            Err(Problem::Card(what)) => what,
            other => panic!("{other:?}"),
        };
        let simple = card("SIMPLE  =                    T");
        assert_eq!(card_problem(&[simple.clone(), kw("BITPIX", "16.0"), kw("NAXIS", 0)]), "BITPIX is not a whole number");
        assert_eq!(card_problem(&[simple.clone(), kw("BITPIX", 16)]), "the header has no NAXIS");
        assert_eq!(card_problem(&[simple.clone(), kw("BITPIX", 16), kw("NAXIS", 1), text("NAXIS1", "wide")]), "an axis length is not a whole number");
    }

    /// D036, T29: NAXIS 999 is read and 1000 is not; the 256th unit is searched for an image and the 257th is not.
    #[test]
    fn the_limits_on_axes_and_units_sit_where_they_are_said_to() {
        let many_axes = |naxis: i64| {
            let mut cards = vec![card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", naxis)];
            cards.extend((1..=naxis).map(|i| kw(&format!("NAXIS{i}"), 1)));
            unit(&cards, &[0; 8])
        };
        assert_eq!(image_header(&many_axes(999)).unwrap().axes.len(), 999);
        assert_eq!(image_header(&many_axes(1000)).err(), Some(Problem::Card("NAXIS is not between 0 and 999")));
        assert_eq!(image_header(&many_axes(-1)).err(), Some(Problem::Card("NAXIS is not between 0 and 999")));
        // (the first unit is the primary: the image is the extension after `n` empty ones, at unit `n + 1`)
        let table = unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 0)], &[]);
        let image_at_unit = |index: usize| {
            let mut rest: Vec<&[u8]> = vec![&table; index - 1];
            let picture = picture_extension();
            rest.push(&picture);
            after_empty_primary(&rest)
        };
        assert_eq!(image_header(&image_at_unit(MAX_UNITS - 1)).unwrap().axes, vec![6, 5], "the last unit walked");
        assert_eq!(image_header(&image_at_unit(MAX_UNITS)).err(), Some(Problem::NoImage), "one past it");
    }

    /// D037, D042, M5-IB14, T29: a size that is no size is not stated.
    #[test]
    fn a_length_that_is_no_pixel_size_is_not_stated() {
        let size = |naxis: &[(&str, i64)]| {
            let mut cards = vec![card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", naxis.len())];
            cards.extend(naxis.iter().map(|(k, v)| kw(k, v)));
            let m = metadata(&unit(&cards, &[0; 8])).unwrap();
            (m.width, m.height)
        };
        assert_eq!(size(&[("NAXIS1", 7), ("NAXIS2", 5)]), (Some(7), Some(5)));
        assert_eq!(size(&[("NAXIS1", 7), ("NAXIS2", 5), ("NAXIS3", 3)]), (Some(7), Some(5)));
        assert_eq!(size(&[("NAXIS1", 0), ("NAXIS2", 5)]), (None, Some(5)), "a random-groups record, an empty axis");
        assert_eq!(size(&[("NAXIS1", 7), ("NAXIS2", 0)]), (Some(7), None));
        assert_eq!(size(&[("NAXIS1", 4_294_967_295), ("NAXIS2", 1)]), (Some(u32::MAX), Some(1)), "the largest that fits");
        assert_eq!(size(&[("NAXIS1", 4_294_967_296), ("NAXIS2", 1)]), (None, Some(1)), "one more does not");
        assert_eq!(size(&[("NAXIS1", 7)]), (None, None), "a row of values is no picture");
    }

    /// M5-IB15, T29: the exposure and the start of it.
    #[test]
    fn the_exposure_and_its_start_are_read_at_their_edges() {
        let exposure = |v: &str| metadata(&fits(&[kw("EXPTIME", v)])).unwrap().exposure_time;
        assert_eq!(exposure("0.0"), None, "a bias frame states no exposure");
        assert_eq!(exposure("0.000001"), Some(0.000_001));
        assert_eq!(exposure("-0.5"), None);
        let time = |cards: &[String]| metadata(&fits(cards)).unwrap().capture_time.map(|t| (t.day, t.hour));
        assert_eq!(time(&[text("DATE-BEG", "2026-11-28T01:00:00")]), Some((28, 1)));
        assert_eq!(time(&[text("DATE-OBS", "2026-11-27T02:00:00"), text("DATE-BEG", "2026-11-28T01:00:00")]), Some((27, 2)), "DATE-OBS first");
        assert_eq!(time(&[text("DATE-OBS", "yesterday"), text("DATE-BEG", "2026-11-28T01:00:00")]), Some((28, 1)));
        assert_eq!(time(&[text("DATE-OBS", "yesterday"), text("DATE-BEG", "last night")]), None);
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
        assert_eq!(card_problem(&bad), "NAXIS is not a whole number");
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
        // no truncation of a good file panics; a cut inside the header's block is an error (the block is read whole), a
        // cut at or after its end still places the image (its data is the decoder's to find short)
        let good = fits(&[]);
        for cut in 0..good.len() {
            let image = image_header(&good[..cut]);
            assert_eq!(image.is_ok(), cut >= BLOCK, "cut at {cut}");
            assert_eq!(metadata(&good[..cut]).is_some(), cut >= BLOCK, "cut at {cut}");
        }
    }
}
