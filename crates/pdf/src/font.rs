//! Font subsetting and CID Type 0 embedding (Identity-H; `CIDFontType2`+`FontFile2` or `CIDFontType0`+`FontFile3 /OpenType`) with `ToUnicode` CMap.
//! Unembeddable faces (variable instances, subsetter failures, restricted `fsType`) fall back to filled outlines.
//! Sources: ISO 32000-1 §9.7, §9.10.3; own design.

use std::collections::{BTreeMap, BTreeSet};

use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FaceKey {
    pub blob: u64,
    pub index: u32,
}

pub(crate) struct FaceUse {
    pub font: lcc_text::FontData,
    pub glyphs: BTreeSet<u16>,
    pub chars: BTreeSet<char>,
    /// What a glyph stands for where the layouts' clusters say (a ligature is its letters): glyph -> text.
    pub said: BTreeMap<u16, String>,
    pub outlines_only: bool,
}

pub(crate) struct Embedded {
    pub base_font: String,
    pub cff: bool,
    pub data: Vec<u8>,
    /// Old glyph id -> CID.
    pub remap: BTreeMap<u16, u16>,
    /// CID -> advance width (1/1000 em).
    pub widths: Vec<(u16, f32)>,
    /// CID -> the text it stands for (one or several characters).
    pub to_unicode: Vec<(u16, String)>,
    pub ascent: f32,
    pub descent: f32,
    pub cap_height: f32,
    pub bbox: [f32; 4],
    pub italic_angle: f32,
    pub serif: bool,
    pub fixed: bool,
}

/// OS/2 `fsType` restricted-licence embedding bit (0x0002).
fn embedding_forbidden(font: &FontRef<'_>) -> bool {
    font.os2().is_ok_and(|os2| os2.fs_type() & 0x000F == 0x0002)
}

fn sanitize(name: &str) -> String {
    let s: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(60).collect();
    if s.is_empty() { "Font".into() } else { s }
}

/// Six-letter subset prefix (ISO 32000-1 §9.6.4).
fn subset_tag(seed: u64) -> String {
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    (0..6)
        .map(|_| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            char::from(b'A' + ((x >> 33) % 26) as u8)
        })
        .collect()
}

impl FaceUse {
    pub fn embed(&self) -> Option<Embedded> {
        if self.outlines_only || self.glyphs.is_empty() {
            return None;
        }
        let data: &[u8] = self.font.data.as_ref();
        let font = FontRef::from_index(data, self.font.index).ok()?;
        if embedding_forbidden(&font) {
            return None;
        }
        // Glyph 0 (.notdef) is always kept as CID 0.
        let mut mapper = subsetter::GlyphRemapper::new();
        mapper.remap(0);
        for &g in &self.glyphs {
            mapper.remap(g);
        }
        let sub = subsetter::subset(data, self.font.index, &mapper).ok()?;
        let subset_font = FontRef::new(&sub).ok()?;
        let cff = subset_font.cff().is_ok();
        let remap: BTreeMap<u16, u16> = self.glyphs.iter().filter_map(|&g| Some((g, mapper.get(g)?))).collect();

        let upem = f32::from(font.head().ok()?.units_per_em()).max(1.0);
        let k = 1000.0 / upem;
        let metrics = font.glyph_metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        let mut widths: Vec<(u16, f32)> =
            remap.iter().map(|(&old, &new)| (new, metrics.advance_width(GlyphId::new(u32::from(old))).unwrap_or(0.0) * k)).collect();
        widths.sort_by_key(|w| w.0);

        let charmap = font.charmap();
        let glyph_of = |c: char| charmap.map(c).and_then(|g| u16::try_from(g.to_u32()).ok());
        let mut to_unicode: BTreeMap<u16, String> = BTreeMap::new();
        // from the clusters: what the layout said each glyph is (a ligature, a contextual form). A glyph said to be a
        // single character that the font's own map sends to another glyph was given to the wrong cluster; the map
        // below has it right.
        for (&g, said) in &self.said {
            let mut it = said.chars();
            if let (Some(c), None) = (it.next(), it.next())
                && glyph_of(c).is_some_and(|own| own != g)
            {
                continue;
            }
            if let Some(&new) = remap.get(&g) {
                to_unicode.entry(new).or_insert_with(|| said.clone());
            }
        }
        // from the font's map for every glyph the clusters did not name
        for &c in &self.chars {
            if let Some(g) = glyph_of(c)
                && let Some(&new) = remap.get(&g)
            {
                to_unicode.entry(new).or_insert_with(|| c.to_string());
            }
        }

        let ps = font
            .localized_strings(skrifa::string::StringId::POSTSCRIPT_NAME)
            .english_or_first()
            .map(|s| s.chars().collect::<String>())
            .unwrap_or_default();
        let seed = self.glyphs.iter().fold(sub.len() as u64, |a, &g| a.wrapping_mul(31).wrapping_add(u64::from(g)));
        let head = font.head().ok()?;
        let bbox = [f32::from(head.x_min()) * k, f32::from(head.y_min()) * k, f32::from(head.x_max()) * k, f32::from(head.y_max()) * k];
        let m = font.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        let post = font.post().ok();
        let os2 = font.os2().ok();
        Some(Embedded {
            base_font: format!("{}+{}", subset_tag(seed), sanitize(&ps)),
            cff,
            data: sub,
            remap,
            widths,
            to_unicode: to_unicode.into_iter().collect(),
            ascent: m.ascent * k,
            descent: m.descent * k,
            cap_height: m.cap_height.unwrap_or(m.ascent * 0.7) * k,
            bbox,
            italic_angle: post.as_ref().map(|p| p.italic_angle().to_f32()).unwrap_or(0.0),
            serif: os2.as_ref().is_some_and(|o| matches!(o.s_family_class() >> 8, 1..=5 | 7)),
            fixed: post.is_some_and(|p| p.is_fixed_pitch() != 0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_font_name_is_up_to_60_plain_characters() {
        for (name, said) in [("", "Font"), ("\u{65e5}\u{672c}", "Font"), ("Ab-c_1 (x)!\u{e9}", "Ab-c_1x")] {
            assert_eq!(sanitize(name), said, "{name:?}");
        }
        assert_eq!(sanitize(&"a".repeat(60)).len(), 60);
        assert_eq!(sanitize(&"a".repeat(61)).len(), 60);
    }

    #[test]
    fn a_subset_tag_is_six_capitals_and_follows_its_seed() {
        for seed in [0, 1, u64::MAX] {
            let tag = subset_tag(seed);
            assert!(tag.len() == 6 && tag.bytes().all(|c| c.is_ascii_uppercase()), "{tag}");
            assert_eq!(tag, subset_tag(seed));
        }
        assert_ne!(subset_tag(1), subset_tag(2));
    }
}
