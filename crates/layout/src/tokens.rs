//! Token text for text cells, captions, page info and identity plates.
//!
//! The tokens are the export/rename naming tokens (`{name}`, `{date}`, `{date:%Y-%m-%d}`,
//! `{camera}`, `{lens}`, `{iso}`, `{rating}`, `{title}`, `{creator}`, `{ext}`, `{folder}`,
//! `{seq}`) plus layout ones: `{filename}` (with extension), `{caption}`, `{headline}`,
//! `{exposure}` (`1/250 s at f/8`), `{shutter}`, `{aperture}`, `{focal}`, `{copyright}`,
//! `{keywords}`, `{dimensions}`, `{page}`, `{pages}`. Names are case-insensitive (`{Title}` and
//! `{title}` are the same); unknown tokens stay as typed, a missing value expands to nothing.
//! `{{` and `}}` write literal braces.
//!
//! The engine fills a [`PhotoInfo`] from the catalog; this crate sits below the engine, so it has
//! its own expander rather than calling the rename module.

use serde::{Deserialize, Serialize};

use crate::{PageLayout, TextCell};

/// What tokens can say about a photo and its page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

/// `{date:%Y-%m-%d}` on an ISO date (`%Y %y %m %d %H %M %S`; missing parts are empty).
fn format_date(iso: &str, fmt: &str) -> String {
    let digits = |a: usize, b: usize| iso.get(a..b).filter(|s| s.bytes().all(|c| c.is_ascii_digit())).unwrap_or("");
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(digits(0, 4)),
            Some('y') => out.push_str(digits(2, 4)),
            Some('m') => out.push_str(digits(5, 7)),
            Some('d') => out.push_str(digits(8, 10)),
            Some('H') => out.push_str(digits(11, 13)),
            Some('M') => out.push_str(digits(14, 16)),
            Some('S') => out.push_str(digits(17, 19)),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

/// `2024-05-01`, or as much of it as the date says (`2024-05`, `2024`), or nothing for no date: a missing day is not
/// written as `2024-05-`, nor an unknown date as `--`.
fn stated_date(iso: &str) -> String {
    let digits = |a: usize, b: usize| iso.get(a..b).filter(|s| s.len() == b - a && s.bytes().all(|c| c.is_ascii_digit()));
    let year = digits(0, 4);
    let month = year.and_then(|_| digits(5, 7));
    let day = month.and_then(|_| digits(8, 10));
    [year, month, day].into_iter().flatten().collect::<Vec<_>>().join("-")
}

/// The value of one token (`None` = unknown token).
fn value(token: &str, p: &PhotoInfo) -> Option<String> {
    let (name, arg) = match token.split_once(':') {
        Some((n, a)) => (n, Some(a)),
        None => (token, None),
    };
    let (stem, ext) = stem_ext(&p.filename);
    let num = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
    Some(match name.to_ascii_lowercase().as_str() {
        "name" => stem.to_string(),
        "filename" => p.filename.clone(),
        "ext" => ext.to_string(),
        "folder" => p.folder.clone(),
        "date" => match arg {
            Some(f) => format_date(&p.date, f),
            None => stated_date(&p.date),
        },
        "title" => p.title.clone(),
        "caption" => p.caption.clone(),
        "headline" => p.headline.clone(),
        "creator" => p.creator.clone(),
        "copyright" => p.copyright.clone(),
        "camera" => p.camera.clone(),
        "lens" => p.lens.clone(),
        "iso" => p.iso.map(|v| format!("ISO {v}")).unwrap_or_default(),
        "shutter" => p.shutter.map(format_shutter).unwrap_or_default(),
        "aperture" => p.aperture.filter(|v| v.is_finite() && *v > 0.0).map(|v| format!("f/{}", format_f(v))).unwrap_or_default(),
        "focal" => p.focal.filter(|v| v.is_finite() && *v > 0.0).map(|v| format!("{} mm", format_f(v))).unwrap_or_default(),
        "exposure" => {
            let s = p.shutter.map(format_shutter).unwrap_or_default();
            let a = p.aperture.filter(|v| v.is_finite() && *v > 0.0).map(|v| format!("f/{}", format_f(v)));
            match (s.is_empty(), a) {
                (false, Some(a)) => format!("{s} at {a}"),
                (false, None) => s,
                (true, Some(a)) => a,
                (true, None) => String::new(),
            }
        }
        "rating" => p.rating.map(|r| "★".repeat(r.min(5) as usize)).unwrap_or_default(),
        "keywords" => p.keywords.join(", "),
        "dimensions" => p.dimensions.map(|(w, h)| format!("{w} × {h}")).unwrap_or_default(),
        "seq" => {
            let width = arg.and_then(|a| a.parse::<usize>().ok()).unwrap_or(3).min(12);
            format!("{:0width$}", p.seq)
        }
        "page" => num(u32::try_from(p.page).ok()),
        "pages" => num(u32::try_from(p.pages).ok()),
        _ => return None,
    })
}

/// Expands every token of `template` against `p`.
pub fn expand(template: &str, p: &PhotoInfo) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("{{") {
            out.push('{');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("}}") {
            out.push('}');
            rest = r;
        } else if let Some(r) = rest.strip_prefix('{')
            && let Some(end) = r.find('}')
            && let Some(tok) = r.get(..end)
            && !tok.contains('{')
        {
            match value(tok, p) {
                Some(v) => out.push_str(&v),
                None => {
                    out.push('{');
                    out.push_str(tok);
                    out.push('}');
                }
            }
            rest = r.get(end + 1..).unwrap_or("");
        } else {
            let mut it = rest.chars();
            if let Some(c) = it.next() {
                out.push(c);
            }
            rest = it.as_str();
        }
    }
    out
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

/// What a text cell's tokens are about: the cell its `source` names when that holds a photo, else the first photo cell of
/// the page, else nothing but the page numbers.
pub fn text_info(t: &TextCell, infos: &[Option<PhotoInfo>], page: usize, pages: usize) -> PhotoInfo {
    let src = t.source.and_then(|s| infos.get(s).cloned().flatten()).or_else(|| infos.iter().flatten().next().cloned());
    PhotoInfo { page, pages, ..src.unwrap_or_default() }
}

/// A text cell's text on a page: its tokens expanded ([`text_info`]).
pub fn text_of(t: &TextCell, infos: &[Option<PhotoInfo>], page: usize, pages: usize) -> String {
    expand(&t.text, &text_info(t, infos, page, pages))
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
    fn unknown_missing_and_literal() {
        let p = PhotoInfo::default();
        assert_eq!(expand("{Nope} {Title}{{x}} {", &p), "{Nope} {x} {");
        assert_eq!(expand("{date:%Y-%Q}", &PhotoInfo { date: "20".into(), ..p.clone() }), "-%Q");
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

    /// A text cell is about its `source` cell when that holds a photo, else the first photo of the page, else only the
    /// page numbers: at, past and off the cells; a source that is no photo cell or an empty slot; no photos at all.
    #[test]
    fn a_text_cell_is_about_its_source_else_the_first_photo_else_the_page() {
        let empty_slot = crate::Cell::photo(crate::Rect::new(0.0, 0.0, 10.0, 10.0));
        let not_a_photo = crate::Cell::text(crate::Rect::new(0.0, 0.0, 1.0, 1.0), "", Default::default());
        let l = layout(vec![not_a_photo, empty_slot, photo("a"), photo("b")]);
        let infos = page_infos(&l, &info_of, 2, 5);
        assert_eq!(infos.iter().map(Option::is_some).collect::<Vec<_>>(), [false, false, true, true]);
        let said = |source| text_of(&text(source), &infos, 2, 5);
        assert_eq!(said(Some(3)), "Tb p2/5", "the cell it names");
        assert_eq!(said(Some(2)), "Ta p2/5");
        assert_eq!(said(None), "Ta p2/5", "no source: the first photo");
        assert_eq!(said(Some(0)), "Ta p2/5", "a source that is no photo cell: the first photo");
        assert_eq!(said(Some(1)), "Ta p2/5", "an empty slot: the first photo");
        assert_eq!(said(Some(4)), "Ta p2/5", "one past the last cell: the first photo");
        assert_eq!(said(Some(usize::MAX)), "Ta p2/5");
        let none = page_infos(&layout(vec![crate::Cell::photo(crate::Rect::new(0.0, 0.0, 1.0, 1.0))]), &info_of, 1, 1);
        assert_eq!(text_of(&text(Some(0)), &none, 3, 7), " p3/7", "no photo on the page: only the page numbers");
        assert_eq!(text_of(&text(None), &[], 1, 1), " p1/1");
    }

    /// The page numbers a text cell shows are the ones asked for, whatever the infos were made with.
    #[test]
    fn the_page_numbers_of_a_text_cell_are_the_ones_asked_for() {
        let infos = page_infos(&layout(vec![photo("a")]), &info_of, 9, 9);
        assert_eq!(text_of(&text(None), &infos, 1, 2), "Ta p1/2");
    }
}
