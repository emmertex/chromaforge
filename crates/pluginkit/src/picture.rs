//! The pictures a manifest may carry: an `icon`, and a `header` for dark and light themes. SVG
//! documents only; anything else is dropped, never an error.

use serde_json::Value;

/// The largest picture (`icon`, each `header` theme) kept: a logo drawn as paths is a few kilobytes.
pub const MAX_PICTURE_BYTES: usize = 24 * 1024;

/// A header picture: SVG documents for dark and light interface themes, at least one of them.
#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    pub dark: Option<String>,
    pub light: Option<String>,
}

/// `v` as an SVG document of at most [`MAX_PICTURE_BYTES`] (surrounding space aside), or `None`.
pub fn svg_document(v: Option<&Value>) -> Option<String> {
    let t = v?.as_str()?.trim();
    (t.len() <= MAX_PICTURE_BYTES && (t.starts_with("<svg") || t.starts_with("<?xml")) && t.contains("</svg>")).then(|| t.to_string())
}

impl Header {
    /// A manifest's `header`: one SVG document, or `{"dark": …, "light": …}`.
    pub fn parse(v: &Value) -> Option<Header> {
        let h = match v {
            Value::String(_) => Header { dark: svg_document(Some(v)), light: None },
            _ => Header { dark: svg_document(v.get("dark")), light: svg_document(v.get("light")) },
        };
        (h.dark.is_some() || h.light.is_some()).then_some(h)
    }

    /// The picture for a dark (`true`) or light theme, or the other one when only one is given.
    pub fn for_theme(&self, dark: bool) -> &str {
        let (want, other) = if dark { (&self.dark, &self.light) } else { (&self.light, &self.dark) };
        want.as_deref().or(other.as_deref()).unwrap_or_default()
    }
}

/// Names in `dropped` each picture of manifest `raw` (`icon`, `header`, or a header's `dark` /
/// `light`) that is there but isn't an SVG document of at most [`MAX_PICTURE_BYTES`].
pub fn dropped_pictures(raw: &Value, dropped: &mut Vec<String>) {
    let why = format!("not an SVG document of at most {} KiB", MAX_PICTURE_BYTES / 1024);
    if raw.get("icon").is_some_and(|v| !v.is_null() && svg_document(Some(v)).is_none()) {
        dropped.push(format!("icon: {why}"));
    }
    match raw.get("header") {
        None | Some(Value::Null) => {}
        Some(h @ Value::String(_)) => {
            if svg_document(Some(h)).is_none() {
                dropped.push(format!("header: {why}"));
            }
        }
        Some(h) => {
            let named = ["dark", "light"].into_iter().filter_map(|k| h.get(k).map(|v| (k, v))).collect::<Vec<_>>();
            if named.is_empty() {
                dropped.push("header: neither `dark` nor `light` given".to_string());
            }
            for (k, v) in named {
                if svg_document(Some(v)).is_none() {
                    dropped.push(format!("header.{k}: {why}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An SVG document `len` bytes long.
    fn svg(len: usize) -> String {
        format!("<svg>{}</svg>", "x".repeat(len - "<svg></svg>".len()))
    }

    #[test]
    fn a_picture_is_kept_up_to_its_limit() {
        let at = svg(MAX_PICTURE_BYTES);
        assert_eq!((MAX_PICTURE_BYTES, at.len()), (24 * 1024, 24 * 1024));
        assert_eq!(svg_document(Some(&json!(at))).as_deref(), Some(at.as_str()));
        assert_eq!(svg_document(Some(&json!(svg(MAX_PICTURE_BYTES + 1)))), None);
        let mut dropped = Vec::new();
        dropped_pictures(&json!({"icon": at, "header": {"dark": svg(MAX_PICTURE_BYTES + 1), "light": "<?xml ?><svg></svg>"}}), &mut dropped);
        assert_eq!(dropped, ["header.dark: not an SVG document of at most 24 KiB"]);
    }
}
