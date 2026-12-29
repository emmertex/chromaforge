//! Text codes (`{title}`, `{date:%Y}`…): the one list of them ([`Code`]) and the one way text that people read is
//! filled from a photo ([`expand_in`]): printed pages and books, web gallery captions and slideshow overlays. File
//! names are filled by the engine's rename module, which looks its codes up here ([`Code::of`]) and writes their
//! values so that a file system takes them.
//!
//! Names are case-insensitive and may have spaces inside the braces (`{ Title }`); unknown codes stay as typed, a
//! missing value expands to nothing, and `{{` and `}}` write literal braces.
//!
//! Where file names differ, on purpose (the engine's `the_token_expanders_differ_only_where_written` test holds each):
//!
//! | | text people read | rename and export names |
//! |---|---|---|
//! | `{date}` | `2024-05-01`, only a capture time somebody stated | `20240501`, else the import time |
//! | `{filename}` | with extension | without |
//! | `{iso}` | `ISO 100` | `100` |
//! | `{shutter}` | `1/250 s` | `1/250` |
//! | `{aperture}` | `f/8` | `8` |
//! | `{focal}` | `24 mm` | `24mm` |
//! | `{rating}` | stars | digit |
//! | `{keywords}` | the ones an export would list, with commas | spaces |
//! | `{seq}` | three digits | the job's width |
//! | `{{`, `}}` | one brace | as typed |
//!
//! Some codes are one place's alone: `{num}`, `{n}`, `{custom}` and `{text:…}` are for file names, `{page}` and
//! `{pages}` for pages, `{sequence}` and `{total}` for slideshows, `{exposure}` and `{dimensions}` for text people
//! read. Text saved before these rules keeps what it said ([`TextCodes`]): a page or book under the earlier rules has
//! only the codes pages had then ([`Code::in_earlier_pages`]), without spaces in the braces and without month names.

use lcc_meta::MONTHS;
pub use lcc_meta::TextCodes;
use serde::{Deserialize, Serialize};

use crate::{PageLayout, TextCell};

/// Every text code, by what it means. Each place that fills codes matches on all of them, so a new one has to be given
/// its answer everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// The file name without its extension.
    Name,
    /// The file name (with its extension where people read it; a file name adds its own).
    Filename,
    /// The number at the end of the original file name.
    Number,
    Ext,
    /// The folder the original is in.
    Folder,
    /// The capture date and time.
    Date,
    Title,
    Caption,
    Headline,
    Creator,
    JobTitle,
    Copyright,
    Category,
    Keywords,
    Rating,
    /// Camera make and model.
    Camera,
    Lens,
    /// The camera body's serial number.
    Serial,
    Iso,
    Shutter,
    Aperture,
    Focal,
    /// Shutter and aperture together.
    Exposure,
    /// Pixel width and height.
    Dimensions,
    /// The IPTC sublocation; city, state and country have their own codes.
    Location,
    City,
    State,
    Country,
    AltText,
    ExtendedDescription,
    DescriptionWriter,
    /// The photo's number in the job, gallery or show.
    Seq,
    /// `{n}`: the file names' short spelling of `{seq}`.
    ShortSeq,
    Page,
    Pages,
    /// The slide's position in its show, unpadded.
    Sequence,
    /// Slides in the show.
    Total,
    /// The Export dialog's Custom text.
    Custom,
    /// `{text:Label}`: asked for when renaming or exporting.
    Text,
}

/// How each code is spelled.
const SPELLINGS: &[(&str, Code)] = &[
    ("name", Code::Name),
    ("filename", Code::Filename),
    ("num", Code::Number),
    ("ext", Code::Ext),
    ("folder", Code::Folder),
    ("date", Code::Date),
    ("title", Code::Title),
    ("caption", Code::Caption),
    ("headline", Code::Headline),
    ("creator", Code::Creator),
    ("job_title", Code::JobTitle),
    ("copyright", Code::Copyright),
    ("category", Code::Category),
    ("keywords", Code::Keywords),
    ("rating", Code::Rating),
    ("camera", Code::Camera),
    ("lens", Code::Lens),
    ("serial", Code::Serial),
    ("iso", Code::Iso),
    ("shutter", Code::Shutter),
    ("aperture", Code::Aperture),
    ("focal", Code::Focal),
    ("exposure", Code::Exposure),
    ("dimensions", Code::Dimensions),
    ("location", Code::Location),
    ("city", Code::City),
    ("state", Code::State),
    ("country", Code::Country),
    ("alt_text", Code::AltText),
    ("extended_description", Code::ExtendedDescription),
    ("description_writer", Code::DescriptionWriter),
    ("seq", Code::Seq),
    ("n", Code::ShortSeq),
    ("page", Code::Page),
    ("pages", Code::Pages),
    ("sequence", Code::Sequence),
    ("total", Code::Total),
    ("custom", Code::Custom),
    ("text", Code::Text),
];

impl Code {
    /// The code spelled `name` (any case, spaces around it ignored), `None` for no code.
    pub fn of(name: &str) -> Option<Code> {
        let name = name.trim();
        SPELLINGS.iter().find(|(spelling, _)| spelling.eq_ignore_ascii_case(name)).map(|(_, code)| *code)
    }

    /// Whether printed pages and books filled this code under [`TextCodes::EARLIER`]; any other stayed as typed there.
    fn in_earlier_pages(self) -> bool {
        use Code::*;
        match self {
            Name | Filename | Ext | Folder | Date | Title | Caption | Headline | Creator | Copyright | Keywords | Rating | Camera | Lens | Iso
            | Shutter | Aperture | Focal | Exposure | Dimensions | Seq | Page | Pages => true,
            Number | JobTitle | Category | Serial | Location | City | State | Country | AltText | ExtendedDescription | DescriptionWriter
            | ShortSeq | Sequence | Total | Custom | Text => false,
        }
    }
}

/// Where text that people read is shown: which of the one-place codes it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Printed pages and books: `{page}`, `{pages}`. The rules are those of the saved print or book being filled.
    Page(TextCodes),
    /// Web gallery captions.
    Web,
    /// Slideshow overlays: `{sequence}`, `{total}`.
    Slide,
}

/// What tokens can say about a photo and its page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhotoInfo {
    /// File name with extension.
    pub filename: String,
    pub folder: String,
    /// Capture date-time, ISO 8601 (`2024-05-01T13:45:10`); may be just a date.
    pub date: String,
    pub title: String,
    pub caption: String,
    pub headline: String,
    pub creator: String,
    pub copyright: String,
    pub camera: String,
    pub lens: String,
    pub serial: String,
    pub job_title: String,
    pub category: String,
    /// The IPTC sublocation. With city, state and country, left empty for a photo inside a private place.
    pub location: String,
    pub city: String,
    pub state: String,
    pub country: String,
    pub alt_text: String,
    pub extended_description: String,
    pub description_writer: String,
    pub iso: Option<u32>,
    /// Exposure time in seconds.
    pub shutter: Option<f64>,
    pub aperture: Option<f64>,
    /// Focal length in mm.
    pub focal: Option<f64>,
    pub rating: Option<u8>,
    pub keywords: Vec<String>,
    /// Pixel dimensions.
    pub dimensions: Option<(u32, u32)>,
    /// Sequence number in the job (1-based).
    pub seq: usize,
    /// Page number (1-based) and page count.
    pub page: usize,
    pub pages: usize,
    /// Slides in a show.
    pub total: usize,
}

/// `1/250 s`, `0.4 s`, `2 s` ([`lcc_meta::format_exposure_time`]; third-stop times keep their
/// value instead of rounding to a whole denominator, upstream #1692); empty for no time.
pub fn format_shutter(t: f64) -> String {
    lcc_meta::format_exposure_time(t).map(|text| format!("{text} s")).unwrap_or_default()
}

fn format_f(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 { format!("{}", v.round()) } else { format!("{v:.1}") }
}

fn stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (name.get(..i).unwrap_or(name), name.get(i + 1..).unwrap_or("")),
        _ => (name, ""),
    }
}

/// The parts of an ISO date text (`2024-05-01T13:45:09`), each present only when it is written whole, in range and
/// after the parts before it: `2024-13-45` has a year and nothing else, `20240501` has nothing. The one reading of a
/// date's text; [`format_date`] and [`stated_date`] both use it, so they cannot disagree about what a date says.
#[derive(Default)]
struct DateParts<'a> {
    year: Option<&'a str>,
    month: Option<&'a str>,
    day: Option<&'a str>,
    hour: Option<&'a str>,
    minute: Option<&'a str>,
    second: Option<&'a str>,
}

impl<'a> DateParts<'a> {
    fn of(iso: &'a str) -> Self {
        // Two digits at `at`, at most `hi`, behind one of the separators `sep` (the byte at `at - 1`).
        let part = |at: usize, sep: &[u8], hi: u32| -> Option<&'a str> {
            let s = iso.get(at..at + 2).filter(|s| s.bytes().all(|c| c.is_ascii_digit()))?;
            let before = *iso.as_bytes().get(at.checked_sub(1)?)?;
            (sep.contains(&before) && s.parse::<u32>().is_ok_and(|v| v <= hi)).then_some(s)
        };
        let year = iso.get(0..4).filter(|s| s.bytes().all(|c| c.is_ascii_digit()));
        let month = year.and_then(|_| part(5, b"-", 12)).filter(|m| *m != "00");
        let day = month.and_then(|_| part(8, b"-", 31)).filter(|d| *d != "00");
        let hour = day.and_then(|_| part(11, b"T ", 23));
        let minute = hour.and_then(|_| part(14, b":", 59));
        let second = minute.and_then(|_| part(17, b":", 60));
        Self { year, month, day, hour, minute, second }
    }
}

/// `{date:%Y-%m-%d}` on an ISO date (`%Y %y %m %B %b %d %H %M %S`; the month names only with `names`, else they stay
/// as typed). A part the date does not state is left out together with
/// the separators dangling beside it (`2024` under `%Y-%m-%d` is `2024`, not `2024--`), and a date that states none of
/// what the format asks for is empty, the same as a bare `{Date}`.
fn format_date(iso: &str, fmt: &str, names: bool) -> String {
    let d = DateParts::of(iso);
    let mut out = String::new();
    let (mut missing, mut found) = (false, false);
    let mut put = |out: &mut String, v: Option<&str>| match v {
        Some(v) => {
            out.push_str(v);
            found = true;
        }
        None => missing = true,
    };
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => put(&mut out, d.year),
            Some('y') => put(&mut out, d.year.and_then(|y| y.get(2..4))),
            Some('m') => put(&mut out, d.month),
            Some('B') if names => put(&mut out, month_name(d.month)),
            Some('b') if names => put(&mut out, month_name(d.month).map(|m| m.get(..3).unwrap_or(m))),
            Some('d') => put(&mut out, d.day),
            Some('H') => put(&mut out, d.hour),
            Some('M') => put(&mut out, d.minute),
            Some('S') => put(&mut out, d.second),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    if !missing {
        return out;
    }
    if !found {
        return String::new();
    }
    out.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '/' | '.' | ':' | ',')).to_string()
}

fn month_name(month: Option<&str>) -> Option<&'static str> {
    month.and_then(|m| m.parse::<usize>().ok()).and_then(|m| m.checked_sub(1)).and_then(|i| MONTHS.get(i)).copied()
}

/// `2024-05-01`, or as much of it as the date says (`2024-05`, `2024`), or nothing for no date: a missing day is not
/// written as `2024-05-`, nor an unknown date as `--`.
fn stated_date(iso: &str) -> String {
    let d = DateParts::of(iso);
    [d.year, d.month, d.day].into_iter().flatten().collect::<Vec<_>>().join("-")
}

/// The code `name` spells at `place`: under the earlier page rules, only one they had, with nothing around it.
fn code_at(name: &str, place: Place) -> Option<Code> {
    let code = Code::of(name)?;
    match place {
        Place::Page(rules) if !rules.is_current() => (code.in_earlier_pages() && name.trim() == name).then_some(code),
        Place::Page(_) | Place::Web | Place::Slide => Some(code),
    }
}

/// The value of one token in text shown at `place` (`None` = no such code there).
fn value(token: &str, p: &PhotoInfo, place: Place) -> Option<String> {
    let (name, arg) = match token.split_once(':') {
        Some((n, a)) => (n, Some(a)),
        None => (token, None),
    };
    let (stem, ext) = stem_ext(&p.filename);
    let num = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
    let positive = |v: Option<f64>| v.filter(|v| v.is_finite() && *v > 0.0);
    let aperture = || positive(p.aperture).map(|v| format!("f/{}", format_f(v)));
    let shutter = || p.shutter.map(format_shutter).unwrap_or_default();
    Some(match code_at(name, place)? {
        Code::Name => stem.to_string(),
        Code::Filename => p.filename.clone(),
        Code::Ext => ext.to_string(),
        Code::Folder => p.folder.clone(),
        Code::Date => match arg {
            Some(f) => format_date(&p.date, f, !matches!(place, Place::Page(rules) if !rules.is_current())),
            None => stated_date(&p.date),
        },
        Code::Title => p.title.clone(),
        Code::Caption => p.caption.clone(),
        Code::Headline => p.headline.clone(),
        Code::Creator => p.creator.clone(),
        Code::JobTitle => p.job_title.clone(),
        Code::Copyright => p.copyright.clone(),
        Code::Category => p.category.clone(),
        Code::Keywords => p.keywords.join(", "),
        Code::Rating => p.rating.map(|r| "★".repeat(r.min(5) as usize)).unwrap_or_default(),
        Code::Camera => p.camera.clone(),
        Code::Lens => p.lens.clone(),
        Code::Serial => p.serial.clone(),
        Code::Iso => p.iso.map(|v| format!("ISO {v}")).unwrap_or_default(),
        Code::Shutter => shutter(),
        Code::Aperture => aperture().unwrap_or_default(),
        Code::Focal => positive(p.focal).map(|v| format!("{} mm", format_f(v))).unwrap_or_default(),
        Code::Exposure => {
            let s = shutter();
            match (s.is_empty(), aperture()) {
                (false, Some(a)) => format!("{s} at {a}"),
                (false, None) => s,
                (true, a) => a.unwrap_or_default(),
            }
        }
        Code::Dimensions => p.dimensions.map(|(w, h)| format!("{w} × {h}")).unwrap_or_default(),
        Code::Location => p.location.clone(),
        Code::City => p.city.clone(),
        Code::State => p.state.clone(),
        Code::Country => p.country.clone(),
        Code::AltText => p.alt_text.clone(),
        Code::ExtendedDescription => p.extended_description.clone(),
        Code::DescriptionWriter => p.description_writer.clone(),
        Code::Seq => {
            let width = arg.and_then(|a| a.parse::<usize>().ok()).unwrap_or(3).min(12);
            format!("{:0width$}", p.seq)
        }
        Code::Page if matches!(place, Place::Page(_)) => num(u32::try_from(p.page).ok()),
        Code::Pages if matches!(place, Place::Page(_)) => num(u32::try_from(p.pages).ok()),
        Code::Sequence if place == Place::Slide => p.seq.to_string(),
        Code::Total if place == Place::Slide => p.total.to_string(),
        Code::Page | Code::Pages | Code::Sequence | Code::Total | Code::Number | Code::ShortSeq | Code::Custom | Code::Text => return None,
    })
}

/// One piece of a template: a character that stands for itself (`{{` and `}}` are `{` and `}`), or the text of a `{token}`.
enum Piece<'a> {
    Lit(char),
    Token(&'a str),
}

/// A template's pieces, in order: the one reading of the braces, for [`expand`], [`expand_pieces`] and [`uses_token`].
fn pieces(template: &str) -> Pieces<'_> {
    Pieces(template)
}

/// The iterator of [`pieces`]: what of the template is still to be read.
struct Pieces<'a>(&'a str);

impl<'a> Pieces<'a> {
    fn rest(&self) -> &'a str {
        self.0
    }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        let rest = self.0;
        if rest.is_empty() {
            return None;
        }
        if let Some(r) = rest.strip_prefix("{{") {
            self.0 = r;
            Some(Piece::Lit('{'))
        } else if let Some(r) = rest.strip_prefix("}}") {
            self.0 = r;
            Some(Piece::Lit('}'))
        } else if let Some(r) = rest.strip_prefix('{')
            // the next brace of either kind: looking past a second `{` for a `}` would make a long run of them
            // quadratic
            && let Some(end) = r.find(['{', '}'])
            && r.get(end..).is_some_and(|t| t.starts_with('}'))
            && let Some(tok) = r.get(..end)
        {
            self.0 = r.get(end + 1..).unwrap_or("");
            Some(Piece::Token(tok))
        } else {
            let mut it = rest.chars();
            let c = it.next()?;
            self.0 = it.as_str();
            Some(Piece::Lit(c))
        }
    }
}

/// Most bytes one expansion yields (far above any caption or page text). A code repeated many times with a long
/// metadata value would otherwise multiply into gigabytes; the result is cut here.
pub const MAX_EXPANDED_BYTES: usize = 1 << 20;

/// Expands every code of `template` against `p`, as printed pages and books read it under the current rules. A saved
/// print or book is filled with its own rules: [`expand_in`] with [`Place::Page`].
pub fn expand(template: &str, p: &PhotoInfo) -> String {
    expand_in(Place::Page(TextCodes::CURRENT), template, p)
}

/// [`expand`] for text shown at `place`.
pub fn expand_in(place: Place, template: &str, p: &PhotoInfo) -> String {
    let mut out = String::with_capacity(template.len());
    for piece in pieces(template) {
        push_piece(&mut out, &piece, p, place, MAX_EXPANDED_BYTES);
    }
    out
}

/// Appends what `piece` stands for: a literal character, a known token's value, or an unknown token as written.
/// `out` is not grown past `cap` bytes.
fn push_piece(out: &mut String, piece: &Piece<'_>, p: &PhotoInfo, place: Place, cap: usize) {
    let room = cap.saturating_sub(out.len());
    let mut push = |s: &str| {
        let mut n = s.len().min(room);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        out.push_str(s.get(..n).unwrap_or_default());
    };
    match *piece {
        Piece::Lit(c) => push(c.encode_utf8(&mut [0; 4])),
        Piece::Token(tok) => match value(tok, p, place) {
            Some(v) => push(&v),
            None => push(&format!("{{{tok}}}")),
        },
    }
}

/// [`expand`] under `rules`, piece by piece, for a caller that places something (manual kerning) by where it stands in the template:
/// for each character or `{token}`, how many characters of the template it takes and what it expands to. Joined in
/// order, the texts are [`expand_in`]'s for [`Place::Page`].
pub fn expand_pieces<'a>(template: &'a str, p: &'a PhotoInfo, rules: TextCodes) -> impl Iterator<Item = (usize, String)> + 'a {
    let mut rest = pieces(template);
    let mut room = MAX_EXPANDED_BYTES;
    std::iter::from_fn(move || {
        let before = rest.rest();
        let piece = rest.next()?;
        let taken = before.len() - rest.rest().len();
        let chars = before.get(..taken).map_or(0, |t| t.chars().count());
        let mut out = String::new();
        push_piece(&mut out, &piece, p, Place::Page(rules), room);
        room = room.saturating_sub(out.len());
        Some((chars, out))
    })
}

/// Whether `template` has the token `name` (`seq` for `{Seq}` and `{seq:2}`; not for the literal `{{seq}}`): how a
/// caller learns that it must supply what only it knows (the job's numbering) before it expands.
pub fn uses_token(template: &str, name: &str) -> bool {
    pieces(template).any(|p| matches!(p, Piece::Token(t) if t.split(':').next().is_some_and(|n| n.trim().eq_ignore_ascii_case(name))))
}

/// What each cell of `layout` offers the text cells: a photo cell holding a photo gives that photo's info (from
/// `info_of`, with the page numbers set), any other cell nothing. The one place that decides what a page's text is about:
/// the preview, the raster and the PDF all use it.
pub fn page_infos(layout: &PageLayout, info_of: &dyn Fn(&str) -> PhotoInfo, page: usize, pages: usize) -> Vec<Option<PhotoInfo>> {
    layout
        .cells
        .iter()
        .map(|c| {
            c.as_photo().and_then(|p| p.photo.as_deref()).map(|id| {
                let mut i = info_of(id);
                i.page = page;
                i.pages = pages;
                i
            })
        })
        .collect()
}

/// What a text cell's tokens are about: the cell its `source` names (an empty slot, or a cell that is no photo, is about
/// nothing but the page numbers: a caption under a blank slot of a part-filled contact sheet does not describe another
/// photo); with no source, or one past the last cell, the first photo cell of the page; no photo at all, only the page
/// numbers.
pub fn text_info(t: &TextCell, infos: &[Option<PhotoInfo>], page: usize, pages: usize) -> PhotoInfo {
    let src = match t.source.and_then(|s| infos.get(s)) {
        Some(named) => named.clone(),
        None => infos.iter().flatten().next().cloned(),
    };
    PhotoInfo { page, pages, ..src.unwrap_or_default() }
}

/// A text cell's text on a page: its tokens expanded ([`text_info`]) under the document's `rules`.
pub fn text_of(t: &TextCell, infos: &[Option<PhotoInfo>], page: usize, pages: usize, rules: TextCodes) -> String {
    expand_in(Place::Page(rules), &t.text, &text_info(t, infos, page, pages))
}

/// The token names a UI offers, as `{Name}`.
pub const TOKENS: &[&str] = &[
    "{Title}",
    "{Caption}",
    "{Headline}",
    "{Filename}",
    "{Name}",
    "{Ext}",
    "{Folder}",
    "{Date}",
    "{Exposure}",
    "{Shutter}",
    "{Aperture}",
    "{Focal}",
    "{ISO}",
    "{Camera}",
    "{Lens}",
    "{Creator}",
    "{Copyright}",
    "{Location}",
    "{City}",
    "{State}",
    "{Country}",
    "{Rating}",
    "{Keywords}",
    "{Dimensions}",
    "{Seq}",
    "{Page}",
    "{Pages}",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_found_by_any_case_and_with_spaces_and_only_by_its_whole_name() {
        for (code, spellings) in [(Code::Title, ["title", "TITLE", " Title "]), (Code::ShortSeq, ["n", "N", " n"])] {
            for s in spellings {
                assert_eq!(Code::of(s), Some(code), "{s:?}");
            }
        }
        for not in ["", " ", "titles", "titl", "ti tle", "title:", "se", "seqs"] {
            assert_eq!(Code::of(not), None, "{not:?}");
        }
        // every spelling finds its own code, and no spelling is listed twice
        for (spelling, code) in SPELLINGS {
            assert_eq!(Code::of(spelling), Some(*code), "{spelling}");
            assert_eq!(SPELLINGS.iter().filter(|(s, _)| s == spelling).count(), 1, "{spelling}");
        }
    }

    #[test]
    fn month_names_follow_the_month_and_drop_with_it() {
        for (date, want) in [("2024-01-09", "9 January Jan"), ("2024-12-31", "31 December Dec"), ("2024-05-01", "1 May May")] {
            let got = format_date(date, "%d %B %b", true).trim_start_matches('0').to_string();
            assert_eq!(got, want, "{date}");
        }
        assert_eq!(format_date("2024", "%B %Y", true), "2024", "a year alone has no month");
        assert_eq!(format_date("2024-13-01", "%Y %B", true), "2024", "no thirteenth month");
        assert_eq!(format_date("", "%B", true), "");
    }

    /// Under the earlier rules a page fills the codes pages had then and leaves every other as it was written: the
    /// newer codes, spaces inside the braces and the month names. The expected texts are what that build drew.
    #[test]
    fn the_earlier_page_rules_leave_newer_codes_as_typed() {
        let p = PhotoInfo {
            title: "T".into(),
            city: "Paris".into(),
            serial: "42".into(),
            location: "Attic".into(),
            date: "2024-05-01".into(),
            seq: 7,
            page: 1,
            pages: 2,
            ..PhotoInfo::default()
        };
        let earlier = |t: &str| expand_in(Place::Page(TextCodes::EARLIER), t, &p);
        for typed in ["{city}", "{City}", "{serial}", "{location}", "{job_title}", "{alt_text}", "{ title }", "{title }", "{ date}", "{seq :2}"] {
            assert_eq!(earlier(typed), typed);
            assert_ne!(expand(typed, &p), typed, "the current rules fill it");
        }
        assert_eq!(earlier("{date:%B}|{date:%d %b %Y}|{date}"), "%B|01 %b 2024|2024-05-01");
        assert_eq!(earlier("{Title} {seq:2} {page}/{pages} {{x}}"), "T 07 1/2 {x}");
        // the codes it fills are the ones it offered then, `{Location}` to `{Country}` not being among them
        for (spelling, code) in SPELLINGS {
            let typed = format!("{{{spelling}}}");
            assert_eq!(earlier(&typed) != typed, code.in_earlier_pages(), "{spelling}");
        }
        // a book's text piece by piece follows the same rules
        let pieces: String = expand_pieces("{city}{ title }{Title}", &p, TextCodes::EARLIER).map(|(_, t)| t).collect();
        assert_eq!(pieces, "{city}{ title }T");
        // a number from a newer build counts as the current rules
        assert_eq!(expand_in(Place::Page(TextCodes(u32::MAX)), "{city}", &p), "Paris");
        assert_eq!(expand_in(Place::Page(TextCodes(0)), "{city}", &p), "{city}");
    }

    #[test]
    fn a_code_repeated_over_a_long_value_stops_at_the_cap() {
        let p = PhotoInfo { title: "é".repeat(100_000), ..PhotoInfo::default() };
        let out = expand(&"{title}".repeat(100), &p);
        assert!(out.len() <= MAX_EXPANDED_BYTES && out.len() > MAX_EXPANDED_BYTES - 4, "{}", out.len());
        // piece by piece the same cap holds for the whole
        let many = "{title}".repeat(100);
        assert_eq!(expand_pieces(&many, &p, TextCodes::CURRENT).map(|(_, s)| s).collect::<String>(), expand(&many, &p));
        // under the cap nothing is cut
        assert_eq!(expand("{title}{title}", &p).chars().count(), 200_000);
    }

    #[test]
    fn unknown_missing_and_literal() {
        let p = PhotoInfo::default();
        assert_eq!(expand("{Nope} {Title}{{x}} {", &p), "{Nope} {x} {");
        assert_eq!(expand("{date:%Y-%Q}", &PhotoInfo { date: "2024-05-01".into(), ..p.clone() }), "2024-%Q", "an unknown directive stays as written");
        assert_eq!(
            expand("{date:%Y-%Q}", &PhotoInfo { date: "20".into(), ..p.clone() }),
            "",
            "a date that says nothing the format asks for is nothing"
        );
        assert_eq!(expand("é{Title}ü{", &p), "éü{");
        assert_eq!(format_shutter(2.0), "2 s");
        assert_eq!(format_shutter(0.4), "0.4 s");
        assert_eq!(format_shutter(1.0 / 3.0), "1/3 s");
        assert_eq!(format_shutter(f64::NAN), "");
        assert_eq!(expand("{seq:99999999999999999999}", &p), "000");
    }

    /// Every token a UI offers expands to something for a photo that has everything, and none is left as typed.
    #[test]
    fn every_offered_token_expands() {
        let full = PhotoInfo {
            filename: "a.NEF".into(),
            folder: "Trip".into(),
            date: "2024-05-01T13:45:10".into(),
            title: "t".into(),
            caption: "c".into(),
            headline: "h".into(),
            creator: "cr".into(),
            copyright: "co".into(),
            camera: "cam".into(),
            lens: "lens".into(),
            iso: Some(100),
            shutter: Some(0.004),
            aperture: Some(8.0),
            focal: Some(50.0),
            rating: Some(3),
            keywords: vec!["k".into()],
            dimensions: Some((3, 2)),
            seq: 7,
            page: 1,
            pages: 2,
            location: "loc".into(),
            city: "city".into(),
            state: "st".into(),
            country: "co".into(),
            ..PhotoInfo::default()
        };
        for token in TOKENS {
            let said = expand(token, &full);
            assert!(!said.is_empty() && said != *token, "{token} says {said:?}");
        }
        assert_eq!(expand("{Ext}", &full), "NEF");
        assert_eq!(expand("{Folder}|{Headline}|{Seq}", &full), "Trip|h|007");
    }

    /// A date says as much as it is known: a whole date, a month, a year, or nothing (never `--` or `2024-05-`).
    #[test]
    fn a_date_is_written_as_far_as_it_is_known() {
        let say = |date: &str| expand("{Date}", &PhotoInfo { date: date.into(), ..PhotoInfo::default() });
        assert_eq!(say("2024-05-01T13:45:10"), "2024-05-01");
        assert_eq!(say("2024-05-01"), "2024-05-01");
        assert_eq!(say("2024-05"), "2024-05");
        assert_eq!(say("2024"), "2024");
        assert_eq!(say(""), "");
        assert_eq!(say("20"), "", "a year cut short is no year");
        assert_eq!(say("2024-0"), "2024", "nor a month");
        assert_eq!(say("abcd-ef-gh"), "");
        assert_eq!(expand("{Exposure} · {Date}", &PhotoInfo::default()), " · ");
        assert_eq!(
            expand("{date:%Y}", &PhotoInfo { date: "2024-05-01".into(), ..PhotoInfo::default() }),
            "2024",
            "a format the person wrote is kept"
        );
    }

    /// `uses_token` reads the braces as `expand` does: a token with an argument counts, an escaped one or a longer name does not.
    #[test]
    fn a_template_says_which_tokens_it_uses() {
        assert!(uses_token("{Seq}", "seq") && uses_token("a {SEQ:2} b", "seq") && uses_token("{Title} {seq}", "seq"));
        assert!(!uses_token("{{seq}}", "seq"), "an escaped brace is a letter");
        assert!(!uses_token("{seqfoo}", "seq") && !uses_token("seq", "seq") && !uses_token("{seq", "seq") && !uses_token("", "seq"));
    }

    /// The format a person writes gets the same reading of the date: what the date does not state is left out with the
    /// separators beside it, and no date at all is nothing (the release note and the manual say so).
    #[test]
    fn a_written_format_leaves_out_what_the_date_does_not_say() {
        let say = |date: &str, f: &str| expand(f, &PhotoInfo { date: date.into(), ..PhotoInfo::default() });
        let ymd = "{date:%Y-%m-%d}";
        assert_eq!(say("2024-05-01T13:45:10", ymd), "2024-05-01");
        assert_eq!(say("2024-05", ymd), "2024-05");
        assert_eq!(say("2024", ymd), "2024");
        assert_eq!(say("", ymd), "", "no date is not `--`");
        assert_eq!(say("", "taken {date:%Y}"), "taken ", "no date: the token is nothing, the text around it stays");
        assert_eq!(say("2024-05", "{date:%d/%m/%Y}"), "05/2024", "a dangling separator in front goes too");
        assert_eq!(say("2024-05-01", "{date:%Y-%m-%d %H:%M}"), "2024-05-01", "a date without a time");
        assert_eq!(say("2024-05-01T13:45:10", "{date:%H:%M:%S}"), "13:45:10");
        assert_eq!(say("2024-05-01T13:45:10", "{date:%y}"), "24");
    }

    /// Text that is not an ISO date says nothing it was not given: parts are read only whole, in range, behind their
    /// separators (a compact `20240501` is not year 2024, month 50).
    #[test]
    fn a_date_text_is_read_only_where_it_is_well_formed() {
        let say = |date: &str| expand("{Date}", &PhotoInfo { date: date.into(), ..PhotoInfo::default() });
        let ymd = |date: &str| expand("{date:%Y-%m-%d}", &PhotoInfo { date: date.into(), ..PhotoInfo::default() });
        assert_eq!(say("20240501"), "2024", "a compact date has no month");
        assert_eq!(say("2024x05x01"), "2024", "nor a month behind another separator");
        assert_eq!(say("2024-13-45"), "2024", "month 13 is no month");
        assert_eq!(say("2024-00-10"), "2024");
        assert_eq!(say("2024-05-32"), "2024-05", "day 32 is no day");
        assert_eq!(say("2024-xx-01"), "2024", "a day behind no month is not read");
        assert_eq!(say("2024-12-31"), "2024-12-31", "the last month and day");
        assert_eq!(say("2024-01-01"), "2024-01-01", "the first");
        assert_eq!(ymd("2024-05-01T25:00:00"), "2024-05-01", "hour 25 is no hour");
        assert_eq!(ymd("20240501"), "2024");
    }

    fn photo(id: &str) -> crate::Cell {
        let mut c = crate::Cell::photo(crate::Rect::new(0.0, 0.0, 10.0, 10.0));
        if let Some(p) = c.as_photo_mut() {
            p.photo = Some(id.to_string());
        }
        c
    }

    fn text(source: Option<usize>) -> TextCell {
        TextCell { text: "{Title} p{Page}/{Pages}".into(), source, style: Default::default() }
    }

    fn layout(cells: Vec<crate::Cell>) -> PageLayout {
        PageLayout { cells, ..PageLayout::default() }
    }

    fn info_of(id: &str) -> PhotoInfo {
        PhotoInfo { title: format!("T{id}"), ..PhotoInfo::default() }
    }

    /// A text cell is about its `source` cell (nothing but the page numbers when that is an empty slot or no photo
    /// cell); with no source, or one off the cells, the first photo of the page; no photos at all, only the page numbers.
    #[test]
    fn a_text_cell_is_about_its_source_else_the_first_photo_else_the_page() {
        let empty_slot = crate::Cell::photo(crate::Rect::new(0.0, 0.0, 10.0, 10.0));
        let not_a_photo = crate::Cell::text(crate::Rect::new(0.0, 0.0, 1.0, 1.0), "", Default::default());
        let l = layout(vec![not_a_photo, empty_slot, photo("a"), photo("b")]);
        let infos = page_infos(&l, &info_of, 2, 5);
        assert_eq!(infos.iter().map(Option::is_some).collect::<Vec<_>>(), [false, false, true, true]);
        let said = |source| text_of(&text(source), &infos, 2, 5, TextCodes::CURRENT);
        assert_eq!(said(Some(3)), "Tb p2/5", "the cell it names");
        assert_eq!(said(Some(2)), "Ta p2/5");
        assert_eq!(said(None), "Ta p2/5", "no source: the first photo");
        assert_eq!(said(Some(0)), " p2/5", "a source that is no photo cell: about nothing");
        assert_eq!(said(Some(1)), " p2/5", "an empty slot: about nothing, not another photo");
        assert_eq!(said(Some(4)), "Ta p2/5", "one past the last cell: the first photo");
        assert_eq!(said(Some(usize::MAX)), "Ta p2/5");
        let none = page_infos(&layout(vec![crate::Cell::photo(crate::Rect::new(0.0, 0.0, 1.0, 1.0))]), &info_of, 1, 1);
        assert_eq!(text_of(&text(Some(0)), &none, 3, 7, TextCodes::CURRENT), " p3/7", "no photo on the page: only the page numbers");
        assert_eq!(text_of(&text(None), &[], 1, 1, TextCodes::CURRENT), " p1/1");
    }

    /// The page numbers a text cell shows are the ones asked for, whatever the infos were made with.
    #[test]
    fn the_page_numbers_of_a_text_cell_are_the_ones_asked_for() {
        let infos = page_infos(&layout(vec![photo("a")]), &info_of, 9, 9);
        assert_eq!(text_of(&text(None), &infos, 1, 2, TextCodes::CURRENT), "Ta p1/2");
    }

    fn exposed() -> PhotoInfo {
        PhotoInfo {
            shutter: Some(0.004),
            aperture: Some(5.6),
            focal: Some(24.0),
            iso: Some(100),
            keywords: vec!["a".into(), "b c".into()],
            dimensions: Some((6000, 4000)),
            ..PhotoInfo::default()
        }
    }

    #[test]
    fn exposure_and_the_other_measures_are_written_exactly() {
        let p = exposed();
        let of = |p: &PhotoInfo, t: &str| expand(t, p);
        assert_eq!(of(&p, "{Exposure}"), "1/250 s at f/5.6");
        assert_eq!(of(&PhotoInfo { aperture: None, ..p.clone() }, "{Exposure}"), "1/250 s");
        assert_eq!(of(&PhotoInfo { shutter: None, ..p.clone() }, "{Exposure}"), "f/5.6");
        assert_eq!(of(&PhotoInfo { shutter: None, aperture: None, ..p.clone() }, "{Exposure}"), "");
        assert_eq!(of(&p, "{Shutter}|{Aperture}|{Focal}|{ISO}"), "1/250 s|f/5.6|24 mm|ISO 100");
        assert_eq!(of(&p, "{Keywords}"), "a, b c");
        assert_eq!(of(&p, "{Dimensions}"), "6000 \u{d7} 4000");
        // whole numbers without a decimal, the rest with one
        for (v, said) in [(8.0, "8"), (8.000_000_1, "8"), (8.01, "8.0"), (24.5, "24.5"), (1.25, "1.2")] {
            assert_eq!(format_f(v), said, "{v}");
        }
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let p = PhotoInfo { shutter: None, aperture: Some(bad), focal: Some(bad), ..PhotoInfo::default() };
            assert_eq!(of(&p, "{Aperture}{Focal}{Exposure}"), "", "{bad}");
        }
    }

    #[test]
    fn braces_are_read_the_same_way_wherever_they_fall() {
        let p = PhotoInfo { title: "T".into(), ..PhotoInfo::default() };
        for (template, said) in [
            ("", ""),
            ("{{{Title}}}", "{T}"),
            ("}", "}"),
            ("}}}", "}}"),
            ("{}", "{}"),
            ("{ Title }", "T"),
            ("{Title }", "T"),
            ("{ Nope }", "{ Nope }"),
            ("{a{Title}", "{aT"),
            ("{a{b}", "{a{b}"),
            ("{Title", "{Title"),
            ("e\u{301}{Title}\u{301}", "e\u{301}T\u{301}"),
            ("{title} {TITLE} {tItLe}", "T T T"),
            ("{Title:x}", "T"),
        ] {
            assert_eq!(expand(template, &p), said, "{template:?}");
        }
    }

    #[test]
    fn a_long_run_of_open_braces_is_read_once() {
        let p = PhotoInfo::default();
        let open = "{a".repeat(512 * 1024);
        let t = std::time::Instant::now();
        assert_eq!(expand(&open, &p).len(), open.len());
        // one pass takes milliseconds; looking to the end from every brace takes minutes
        assert!(t.elapsed() < std::time::Duration::from_secs(20), "{:?}", t.elapsed());
    }

    #[test]
    fn a_percent_in_a_date_format_is_written() {
        let p = PhotoInfo { date: "2024-05-01".into(), ..PhotoInfo::default() };
        assert_eq!(expand("{date:%Y %%m}", &p), "2024 %m");
        assert_eq!(expand("{date:%Y%}", &p), "2024%");
        assert_eq!(expand("{date:}", &p), "", "an empty format asks for nothing");
        assert_eq!(expand("{date:%H:%M}", &p), "", "a time the date does not have");
    }

    #[test]
    fn ratings_sequence_numbers_and_page_numbers_at_their_limits() {
        let of = |p: PhotoInfo, t: &str| expand(t, &p);
        for (rating, stars) in [(0, 0), (4, 4), (5, 5), (6, 5), (255, 5)] {
            assert_eq!(of(PhotoInfo { rating: Some(rating), ..PhotoInfo::default() }, "{Rating}"), "★".repeat(stars), "{rating}");
        }
        let seven = || PhotoInfo { seq: 7, ..PhotoInfo::default() };
        for (template, digits) in
            [("{seq}", 3), ("{seq:}", 3), ("{seq:abc}", 3), ("{seq:-1}", 3), ("{seq:0}", 1), ("{seq:1}", 1), ("{seq:11}", 11), ("{seq:12}", 12)]
        {
            assert_eq!(of(seven(), template), format!("{:0digits$}", 7), "{template}");
        }
        assert_eq!(of(seven(), "{seq:13}").len(), 12, "no wider than 12");
        assert_eq!(of(PhotoInfo::default(), "{Page}/{Pages}"), "0/0");
    }

    #[test]
    fn a_name_and_its_extension_split_at_the_last_dot() {
        for (file, name, ext) in [
            ("a.NEF", "a", "NEF"),
            ("a.b.c", "a.b", "c"),
            (".hidden", ".hidden", ""),
            (".hidden.jpg", ".hidden", "jpg"),
            ("file.", "file", ""),
            ("noext", "noext", ""),
            ("", "", ""),
        ] {
            let p = PhotoInfo { filename: file.into(), ..PhotoInfo::default() };
            assert_eq!(expand("{Name}|{Ext}|{Filename}", &p), format!("{name}|{ext}|{file}"), "{file:?}");
        }
    }

    /// The pieces joined are the expansion, and between them take every character of the template.
    #[test]
    fn the_pieces_of_a_template_are_its_expansion_and_cover_it() {
        let p = PhotoInfo { title: "Tïtle".into(), ..PhotoInfo::default() };
        for template in ["", "a{Title}b", "{{Title}}", "{Nope}é{", "}{}", "{Title", "{{{Title}}}", "ü{Title}{Title}"] {
            let pieces: Vec<(usize, String)> = expand_pieces(template, &p, TextCodes::CURRENT).collect();
            assert_eq!(pieces.iter().map(|(_, t)| t.as_str()).collect::<String>(), expand(template, &p), "{template:?}");
            assert_eq!(pieces.iter().map(|(n, _)| n).sum::<usize>(), template.chars().count(), "{template:?}");
        }
        let pieces: Vec<(usize, String)> = expand_pieces("é{{{Title}", &p, TextCodes::CURRENT).collect();
        assert_eq!(pieces, [(1, "é".to_string()), (2, "{".to_string()), (7, "Tïtle".to_string())]);
    }
}
