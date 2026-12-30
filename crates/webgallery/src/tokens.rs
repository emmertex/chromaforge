//! Caption templates: `{field}` tokens replaced from a photo's metadata. Fields are whatever the
//! caller's map holds (the engine fills `title`, `caption`, `filename`, `date`, `camera`, `lens`,
//! `copyright`, `creator`, `keywords`, `rating`, `iso`, `aperture`, `shutter`, `focal`). An unknown
//! token expands to nothing, names are case-insensitive, `{{`/`}}` are literal braces, and whitespace-only output is empty.

use std::collections::BTreeMap;

/// The tokens offered in the Image Info panel's menu.
pub const KNOWN: &[&str] =
    &["title", "caption", "filename", "date", "camera", "lens", "copyright", "creator", "keywords", "rating", "iso", "aperture", "shutter", "focal"];

pub fn expand(template: &str, fields: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut name = String::new();
                let mut closed = false;
                for n in chars.by_ref() {
                    if n == '}' {
                        closed = true;
                        break;
                    }
                    name.push(n);
                }
                if closed {
                    // (a token's name in any case, as page text has it: `{Title}` is `{title}`)
                    if let Some(v) = fields.get(name.trim().to_ascii_lowercase().as_str()) {
                        out.push_str(v);
                    }
                } else {
                    out.push('{');
                    out.push_str(&name);
                }
            }
            _ => out.push(c),
        }
    }
    if out.trim().is_empty() { String::new() } else { out.trim().to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_tokens() {
        let mut f = BTreeMap::new();
        f.insert("title".to_string(), "Dunes".to_string());
        f.insert("camera".to_string(), "X100".to_string());
        assert_eq!(expand("{title} — {camera}", &f), "Dunes — X100");
        assert_eq!(expand("{Title} / {CAMERA} / { Title }", &f), "Dunes / X100 / Dunes");
        assert_eq!(expand("{nope}", &f), "");
        assert_eq!(expand("{{literal}} {title", &f), "{literal} {title");
        assert_eq!(expand("  {missing}  ", &f), "");
    }
}
