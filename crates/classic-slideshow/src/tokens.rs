//! Slide-overlay text tokens: `{Filename}`, `{Title}`, … (see [`TOKENS`]). Unknown tokens stay as
//! written so a typo is visible.

use lcc_catalog::Photo;

/// Per-photo values the tokens read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlideInfo {
    pub filename: String,
    pub title: String,
    pub caption: String,
    pub rating: u8,
    pub date: String,
    pub camera: String,
    pub lens: String,
    pub iso: String,
    pub exposure: String,
    pub aperture: String,
    pub focal: String,
    pub creator: String,
    pub copyright: String,
    pub location: String,
    /// 1-based position in the show.
    pub sequence: usize,
    pub total: usize,
}

impl SlideInfo {
    pub fn from_photo(p: &Photo, sequence: usize, total: usize) -> SlideInfo {
        let m = &p.meta;
        let location = [m.location.as_str(), m.city.as_str(), m.state.as_str(), m.country.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        SlideInfo {
            filename: p.file_name.clone(),
            title: m.title.clone(),
            caption: m.caption.clone(),
            rating: p.rating.min(5),
            date: p.captured.as_deref().map(|d| d.split('T').next().unwrap_or(d).to_string()).unwrap_or_default(),
            camera: m.camera.clone(),
            lens: m.lens.clone(),
            iso: m.iso.map(|i| i.to_string()).unwrap_or_default(),
            exposure: m.shutter.clone(),
            aperture: m.aperture.filter(|a| a.is_finite()).map(|a| format!("f/{a:.1}")).unwrap_or_default(),
            focal: m.focal_mm.filter(|f| f.is_finite()).map(|f| format!("{f:.0} mm")).unwrap_or_default(),
            creator: m.creator.clone(),
            copyright: m.copyright.clone(),
            location,
            sequence,
            total,
        }
    }

    /// The value of the token `token` (any case), `None` when the module has no such token.
    fn value(&self, token: &str) -> Option<String> {
        lookup(token).map(|t| (t.value)(self))
    }
}

/// One token: its name as the token menu shows it, and what it expands to for a photo.
struct Token {
    name: &'static str,
    value: fn(&SlideInfo) -> String,
}

/// Every token the module has: the one list [`TOKENS`] (the UI's menu), [`canonical_token`] (what the
/// retired settings' migration looks tokens up in) and [`expand`] all read, so a token added here is
/// in all of them and a name can't be in one and not expand.
const TABLE: &[Token] = &[
    Token { name: "Filename", value: |i| i.filename.clone() },
    Token { name: "Title", value: |i| i.title.clone() },
    Token { name: "Caption", value: |i| i.caption.clone() },
    Token { name: "Rating", value: |i| "★".repeat(usize::from(i.rating.min(5))) },
    Token { name: "Date", value: |i| i.date.clone() },
    Token { name: "Camera", value: |i| i.camera.clone() },
    Token { name: "Lens", value: |i| i.lens.clone() },
    Token { name: "ISO", value: |i| i.iso.clone() },
    Token { name: "Exposure", value: |i| i.exposure.clone() },
    Token { name: "Aperture", value: |i| i.aperture.clone() },
    Token { name: "Focal", value: |i| i.focal.clone() },
    Token { name: "Creator", value: |i| i.creator.clone() },
    Token { name: "Copyright", value: |i| i.copyright.clone() },
    Token { name: "Location", value: |i| i.location.clone() },
    Token { name: "Sequence", value: |i| i.sequence.to_string() },
    Token { name: "Total", value: |i| i.total.to_string() },
];

fn lookup(name: &str) -> Option<&'static Token> {
    TABLE.iter().find(|t| t.name.eq_ignore_ascii_case(name))
}

/// The module's spelling of the token `name` (any case, no braces: `iso` → `ISO`), `None` when the
/// module has no such token.
pub fn canonical_token(name: &str) -> Option<&'static str> {
    lookup(name).map(|t| t.name)
}

const fn names() -> [&'static str; TABLE.len()] {
    let mut out = [""; TABLE.len()];
    let mut i = 0;
    while i < TABLE.len() {
        out[i] = TABLE[i].name;
        i += 1;
    }
    out
}

/// Token names, for the UI's token menu (the names of the table [`expand`] reads).
pub const TOKENS: &[&str] = &names();

/// Fill the `{Token}`s of `template` from `info`; unknown tokens pass through, and text around
/// empty values is left as written.
pub fn expand(template: &str, info: &SlideInfo) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(rest.get(..open).unwrap_or_default());
        let after = rest.get(open + 1..).unwrap_or_default();
        match after.find('}') {
            Some(close) => {
                let name = after.get(..close).unwrap_or_default();
                match info.value(name) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = after.get(close + 1..).unwrap_or_default();
            }
            None => {
                out.push_str(rest.get(open..).unwrap_or_default());
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_known_tokens_and_keeps_unknown() {
        let info = SlideInfo { filename: "a.jpg".into(), rating: 3, sequence: 2, total: 9, ..Default::default() };
        assert_eq!(expand("{Filename} {rating} {Sequence}/{Total} {Nope}", &info), "a.jpg ★★★ 2/9 {Nope}");
        assert_eq!(expand("open { brace", &info), "open { brace");
        assert_eq!(expand("ünï{Filename}çødé", &info), "ünïa.jpgçødé");
        assert_eq!(expand("{", &info), "{");
    }

    /// The menu's list, the lookup and the expansion are one table: every name in [`TOKENS`] is
    /// found in any case and expands (never left as typed), and a name that isn't in it isn't found.
    #[test]
    fn the_token_menu_the_lookup_and_the_expansion_are_one_table() {
        let info = SlideInfo { rating: 1, sequence: 1, total: 1, filename: "f".into(), ..Default::default() };
        assert_eq!(TOKENS.len(), TABLE.len());
        assert_eq!(TOKENS.len(), 16);
        for name in TOKENS {
            for spelled in [name.to_string(), name.to_ascii_lowercase(), name.to_ascii_uppercase()] {
                assert_eq!(canonical_token(&spelled), Some(*name), "{spelled}");
                assert_ne!(expand(&format!("{{{spelled}}}"), &info), format!("{{{spelled}}}"), "{spelled} must expand, even when its value is empty");
            }
        }
        for not in ["", "Nope", "Filenames", "File", " Filename", "Filename "] {
            assert_eq!(canonical_token(not), None, "{not:?}");
            assert_eq!(expand(&format!("{{{not}}}"), &info), format!("{{{not}}}"), "{not:?}");
        }
    }
}
