//! Web gallery generator (L1): the Web module's static sites.
//!

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod settings;
pub mod site;
pub mod tokens;

#[cfg(all(feature = "sftp", not(target_arch = "wasm32")))]
pub mod sftp;
#[cfg(all(not(feature = "sftp"), not(target_arch = "wasm32")))]
#[path = "sftp_off.rs"]
pub mod sftp;
#[cfg(all(feature = "sftp", any(test, feature = "test-support"), not(target_arch = "wasm32")))]
pub mod sftp_testserver;

pub use settings::{Appearance, GallerySettings, ImageInfo, MetadataMode, Output, Palette, Server, SiteInfo, Template};
pub use site::{Filled, GalleryPhoto, ImageRequest, Site, SiteFile, generate};

/// HTML-escapes text for element content and attribute values.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes_markup() {
        assert_eq!(super::escape(r#"<a href="x">&'</a>"#), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;");
    }
}
