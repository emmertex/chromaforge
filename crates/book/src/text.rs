//! Book text: Type-panel styles → `lcc-text` blocks, laid out in boxes with columns and vertical
//! alignment, drawn into rasters (preview, JPEG) or PDF pages (vector, embedded fonts). Also the
//! built-in text style presets.

use lcc_raster::Rgba8;
use lcc_text::{CharStyle, ParagraphRun, ParagraphStyle, TextAlign, TextBlock, TextEngine, TextLayout, TextRun, TextShape, Xform};

use crate::{FontStyle, HAlign, KernPair, Kerning, TextPreset, TypeStyle, VAlign};

pub fn builtin_presets() -> Vec<TextPreset> {
    let p = |name: &str, style: TypeStyle| TextPreset { name: name.into(), style };
    vec![
        p("Caption", TypeStyle { size: 9.0, color: [90, 90, 90], ..TypeStyle::default() }),
        p("Body", TypeStyle { size: 11.0, leading: Some(15.0), align: HAlign::Justify, ..TypeStyle::default() }),
        p("Title", TypeStyle { size: 30.0, style: FontStyle::Bold, align: HAlign::Center, valign: VAlign::Middle, ..TypeStyle::default() }),
        p("Headline", TypeStyle { size: 18.0, style: FontStyle::Bold, tracking: 20.0, ..TypeStyle::default() }),
        p("Quote", TypeStyle { size: 16.0, style: FontStyle::Italic, align: HAlign::Center, color: [70, 70, 70], ..TypeStyle::default() }),
        p("Spaced Caps", TypeStyle { size: 10.0, tracking: 200.0, align: HAlign::Center, ..TypeStyle::default() }),
    ]
}

pub fn find_preset(book: &crate::Book, name: &str) -> Option<TypeStyle> {
    book.text_presets.iter().cloned().chain(builtin_presets()).find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| p.style)
}

/// Manual kerning in laid-out text: (byte offset of the left char, 1/1000 em), sorted.
pub type Kerns = Vec<(usize, f32)>;

/// Expand `template` tokens like [`lcc_layout::tokens::expand`], mapping kern pairs (char indices
/// in `template`) to byte offsets in the expanded text.
pub fn expand_kerned(template: &str, info: &lcc_layout::tokens::PhotoInfo, pairs: &[KernPair]) -> (String, Kerns) {
    if pairs.is_empty() {
        return (lcc_layout::tokens::expand(template, info), Vec::new());
    }
    let kern = |i: usize| u32::try_from(i).ok().and_then(|i| pairs.iter().find(|k| k.at == i)).map(|k| k.amount);
    let chars: Vec<(usize, char)> = template.char_indices().collect();
    let mut out = String::with_capacity(template.len());
    let mut kerns = Vec::new();
    let mut i = 0;
    while let Some(&(b, c)) = chars.get(i) {
        let next = chars.get(i + 1).map(|x| x.1);
        // a `{…}` token (no nested `{`) or `{{`/`}}` escape spans several chars
        let span = if (c == '{' && next == Some('{')) || (c == '}' && next == Some('}')) {
            2
        } else if c == '{' {
            match chars.iter().skip(i + 1).position(|x| x.1 == '}' || x.1 == '{') {
                Some(n) if chars.get(i + 1 + n).is_some_and(|x| x.1 == '}') => n + 2,
                _ => 1,
            }
        } else {
            1
        };
        let end = chars.get(i + span).map_or(template.len(), |x| x.0);
        let piece = template.get(b..end).unwrap_or("");
        let start = out.len();
        if span == 1 {
            out.push(c);
        } else {
            out.push_str(&lcc_layout::tokens::expand(piece, info));
        }
        let amount = if span == 2 && piece.len() == 2 && piece != "{}" { kern(i).or_else(|| kern(i + 1)) } else { kern(i + span - 1) };
        if let Some(a) = amount
            && out.len() > start
        {
            let last = out.get(start..).and_then(|t| t.char_indices().last()).map_or(start, |(o, _)| start + o);
            kerns.push((last, a));
        }
        i += span;
    }
    (out, kerns)
}

/// The smallest and largest size (points) [`block`] sets text at, whatever the style says
/// ([`TypeStyle::validate`] is stricter: 1 to 500).
const BLOCK_SIZE_PT: (f32, f32) = (1.0, 1000.0);

fn block(text: &str, s: &TypeStyle, kerns: &[(usize, f32)], width_px: f32, height_px: f32) -> TextBlock {
    // The block is safe to build from a style nobody validated: a non-finite or absurd size, opacity or
    // box becomes a bounded one (the same clamps as the Print module's text block).
    let size = if s.size.is_finite() { s.size.clamp(BLOCK_SIZE_PT.0, BLOCK_SIZE_PT.1) } else { 10.0 };
    let opacity = if s.opacity.is_finite() { s.opacity.clamp(0.0, 1.0) } else { 1.0 };
    let fin = |v: f32| if v.is_finite() { v.max(1.0) } else { 1.0 };
    let bounded = |v: f32, lim: f32| if v.is_finite() { v.clamp(-lim, lim) } else { 0.0 };
    let color =
        lcc_text::Color { r: f32::from(s.color[0]) / 255.0, g: f32::from(s.color[1]) / 255.0, b: f32::from(s.color[2]) / 255.0, alpha: opacity };
    let style = CharStyle {
        font_family: s.font.clone(),
        weight: if s.style.bold() { 700 } else { 400 },
        italic: s.style.italic(),
        size_pt: size,
        color,
        tracking: bounded(s.tracking, 2000.0),
        leading_pt: s.leading.filter(|l| l.is_finite()).map(|l| l.clamp(0.5, 1000.0)),
        baseline_shift_pt: bounded(s.baseline, 1000.0),
        kerning: match s.kerning {
            Kerning::Metrics => lcc_text::Kerning::Metrics,
            Kerning::Optical => lcc_text::Kerning::Optical,
            Kerning::Off => lcc_text::Kerning::Off,
        },
        ..CharStyle::default()
    };
    let align = match s.align {
        HAlign::Left => TextAlign::Left,
        HAlign::Center => TextAlign::Center,
        HAlign::Right => TextAlign::Right,
        HAlign::Justify => TextAlign::JustifyLeft,
    };
    // one run per kerned char, the rest in plain-style runs
    let mut runs = Vec::new();
    let mut at = 0;
    for &(o, k) in kerns {
        let Some(len) = text.get(o..).and_then(|t| t.chars().next()).map(char::len_utf8) else { continue };
        if o < at {
            continue;
        }
        if o > at {
            runs.push(TextRun { len: o - at, style: style.clone() });
        }
        runs.push(TextRun { len, style: CharStyle { kern: bounded(k, 1000.0), ..style.clone() } });
        at = o + len;
    }
    if at < text.len() || runs.is_empty() {
        runs.push(TextRun { len: text.len() - at, style });
    }
    TextBlock {
        text: text.to_string(),
        font_family: s.font.clone(),
        size_pt: size,
        color,
        runs,
        paragraphs: vec![ParagraphRun { len: text.len(), style: ParagraphStyle { align, ..ParagraphStyle::default() } }],
        shape: TextShape::Box { x: 0.0, y: 0.0, width: fin(width_px), height: fin(height_px) },
        ..TextBlock::default()
    }
}

/// Laid-out text for one column of a box.
pub struct Placed {
    pub layout: TextLayout,
    pub text: String,
    /// Column origin offset from the box's top-left, pixels at layout dpi.
    pub origin: (f32, f32),
}

/// Lay `text` in a `w`×`h` pt box at `dpi`: split over `style.columns` columns (lines not fitting
/// the last are dropped); single columns aligned vertically.
pub fn layout_box(engine: &mut TextEngine, text: &str, style: &TypeStyle, w: f32, h: f32, dpi: f32) -> Vec<Placed> {
    layout_box_kerned(engine, text, style, &[], w, h, dpi)
}

/// [`layout_box`] with manual kerning (byte offsets into `text`, see [`expand_kerned`]).
pub fn layout_box_kerned(engine: &mut TextEngine, text: &str, style: &TypeStyle, kerns: &[(usize, f32)], w: f32, h: f32, dpi: f32) -> Vec<Placed> {
    let px = dpi / 72.0;
    if text.trim().is_empty() || !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && px.is_finite() && px > 0.0) || style.validate().is_err() {
        return Vec::new();
    }
    let n = usize::from(style.columns.clamp(1, 6));
    let col_w = ((w - style.gutter * (n as f32 - 1.0)) / n as f32).max(1.0);
    let (cw, hp) = (col_w * px, h * px);
    let full = engine.layout(&block(text, style, kerns, cw, hp * n as f32), dpi);
    if n == 1 {
        let (top, bottom) = full.line_bounds().map_or((0.0, 0.0), |b| (b[1], b[3]));
        let free = (hp - (bottom - top)).max(0.0);
        let dy = match style.valign {
            VAlign::Top => 0.0,
            VAlign::Middle => free / 2.0,
            VAlign::Bottom => free,
        } - top.min(0.0);
        return vec![Placed { layout: full, text: text.to_string(), origin: (0.0, dy) }];
    }
    // distribute whole lines over columns
    let mut cols: Vec<(usize, usize)> = Vec::new();
    let mut col_top = None::<f32>;
    for line in &full.lines {
        let (top, bottom) = (line.baseline - line.ascent, line.baseline + line.descent);
        let start = *col_top.get_or_insert(top);
        if bottom - start > hp && cols.last().is_some_and(|c| c.1 > c.0) {
            if cols.len() >= n {
                break;
            }
            col_top = Some(top);
            cols.push((line.range.start, line.range.end));
        } else if let Some(c) = cols.last_mut() {
            c.1 = line.range.end;
        } else {
            cols.push((line.range.start, line.range.end));
        }
    }
    cols.truncate(n);
    cols.into_iter()
        .enumerate()
        .filter_map(|(i, (a, b))| {
            let raw = text.get(a..b)?;
            let part = raw.trim_start_matches(['\n', '\r']).to_string();
            let from = a + (raw.len() - part.len());
            let local: Kerns = kerns.iter().filter(|k| k.0 >= from && k.0 < b).map(|&(o, k)| (o - from, k)).collect();
            let layout = engine.layout(&block(&part, style, &local, cw, hp), dpi);
            Some(Placed { layout, text: part, origin: ((i as f32) * (col_w + style.gutter) * px, 0.0) })
        })
        .collect()
}

/// Draw laid-out text into `img`; box top-left at `(bx, by)` px, clipped to `(bx, by, bw, bh)` (and to the image).
/// Only the part of the ink inside the clip is rasterized, so a box far larger than the page costs no more than the
/// page. Returns why some text was not drawn when the rasterizer refused it (the clipped ink still needs more memory
/// than it may take), `None` when everything was drawn.
pub fn draw(img: &mut Rgba8, placed: &[Placed], bx: f32, by: f32, bw: f32, bh: f32) -> Option<lcc_text::render::Refusal> {
    let mut refused = None;
    for p in placed {
        let xf = Xform([1.0, 0.0, 0.0, 1.0, f64::from(bx + p.origin.0), f64::from(by + p.origin.1)]);
        let (cx0, cy0, cx1, cy1) = (bx.floor() as i64, by.floor() as i64, (bx + bw).ceil() as i64, (by + bh).ceil() as i64);
        let (x0, y0) = (cx0.max(0), cy0.max(0));
        let (x1, y1) = (cx1.min(img.width as i64), cy1.min(img.height as i64));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let clip = [x0, y0, x1, y1].map(|v| i32::try_from(v).unwrap_or(i32::MAX));
        let r = lcc_text::render::rasterize_clipped(&p.layout, &xf, lcc_text::AntiAlias::Smooth, Some(clip));
        refused = refused.or(r.refused);
        for row in 0..r.height {
            let y = i64::from(r.y0) + row as i64;
            if y < y0 || y >= y1 {
                continue;
            }
            for col in 0..r.width {
                let x = i64::from(r.x0) + col as i64;
                if x < x0 || x >= x1 {
                    continue;
                }
                let i = (row * r.width + col) * 4;
                let Some(s) = r.rgba.get(i..i + 4) else { continue };
                let a = s[3].clamp(0.0, 1.0);
                if a <= 0.0 {
                    continue;
                }
                let Some(d) = img.data.get_mut(y as usize * img.width + x as usize) else { continue };
                for (k, dv) in d.iter_mut().take(3).enumerate() {
                    let sv = s[k].clamp(0.0, 1.0) * 255.0;
                    *dv = (sv * a + f32::from(*dv) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                }
                d[3] = d[3].max((a * 255.0) as u8);
            }
        }
    }
    refused
}

/// Draw text laid out at 72 dpi onto a PDF page; box at `rect` (points), clipped.
pub fn draw_pdf(page: &mut lcc_pdf::Page, placed: &[Placed], rect: lcc_pdf::Rect) {
    page.save();
    page.clip(lcc_pdf::Path::rect(rect));
    for p in placed {
        page.text(&p.layout, &p.text, (rect.x + f64::from(p.origin.0), rect.y + f64::from(p.origin.1)), 1.0);
    }
    page.restore();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(img: &Rgba8, x0: usize, x1: usize) -> usize {
        (0..img.height).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] < 128).count()
    }

    #[test]
    fn text_draws_and_flows_into_columns() {
        let mut e = TextEngine::new();
        let style = TypeStyle { size: 12.0, color: [0, 0, 0], ..TypeStyle::default() };
        let words = "lorem ipsum dolor sit amet ".repeat(30);
        let one = layout_box(&mut e, &words, &style, 200.0, 60.0, 72.0);
        assert_eq!(one.len(), 1);
        let two = layout_box(&mut e, &words, &TypeStyle { columns: 2, gutter: 10.0, ..style.clone() }, 200.0, 60.0, 72.0);
        assert_eq!(two.len(), 2);
        assert!(two[1].origin.0 > 100.0);
        let mut img = Rgba8::filled(200, 60, [255; 4]);
        draw(&mut img, &two, 0.0, 0.0, 200.0, 60.0);
        assert!(ink(&img, 0, 95) > 50 && ink(&img, 105, 200) > 50);
        // hostile input
        assert!(layout_box(&mut e, "x", &TypeStyle { size: f32::NAN, ..style.clone() }, 10.0, 10.0, 72.0).is_empty());
        assert!(layout_box(&mut e, "x", &style, -1.0, 10.0, 72.0).is_empty());
        assert!(layout_box(&mut e, "   ", &style, 10.0, 10.0, 72.0).is_empty());
        draw(&mut img, &one, -500.0, 1e9, 10.0, 10.0);
    }

    /// A text box far larger than the page it is drawn on is drawn where it shows, at the cost of what shows: the
    /// rasterizer is asked for the clip, not for all the ink (which it would refuse to draw at all).
    #[test]
    fn a_box_far_beyond_the_image_draws_its_visible_part() {
        let mut e = TextEngine::new();
        let style = TypeStyle { size: 500.0, color: [0, 0, 0], ..TypeStyle::default() };
        // thirty lines of twelve capitals: about 5,000 × 18,000 pixels of ink at 72 dpi, over what is rasterized whole
        let text = "WWWWWWWWWWWW\n".repeat(30);
        let placed = layout_box(&mut e, &text, &style, 6000.0, 20000.0, 72.0);
        assert_eq!(placed.len(), 1);
        let whole = lcc_text::render::rasterize(&placed[0].layout, &Xform::IDENTITY, lcc_text::AntiAlias::Smooth);
        assert!(whole.refused.is_some(), "the premise: all of this ink is refused");
        let mut img = Rgba8::filled(300, 300, [255; 4]);
        assert_eq!(draw(&mut img, &placed, 0.0, 0.0, 300.0, 300.0), None);
        assert!(ink(&img, 0, 300) > 1000, "the visible part is drawn");
    }

    #[test]
    fn manual_kerning_maps_through_tokens_and_moves_glyphs() {
        let info = lcc_layout::tokens::PhotoInfo { title: "Été".into(), ..Default::default() };
        let k = |at, amount| KernPair { at, amount };
        // "A{Title}B": 0 'A', 1..=7 token, 8 'B'; kerns after A/token count, inside the token ignored
        let (t, kerns) = expand_kerned("A{Title}B", &info, &[k(0, 50.0), k(7, -20.0), k(3, 99.0)]);
        assert_eq!(t, "AÉtéB");
        assert_eq!(kerns, vec![(0, 50.0), ("AÉt".len(), -20.0)]);
        // escapes, a trailing pair, an index past the end, hostile templates
        assert_eq!(expand_kerned("{{x}}", &info, &[k(1, 10.0), k(4, 5.0), k(99, 1.0)]), ("{x}".into(), vec![(0, 10.0), (2, 5.0)]));
        assert_eq!(expand_kerned("{", &info, &[k(0, 1.0)]).0, "{");
        assert_eq!(expand_kerned("a{b{c}", &info, &[k(1, 1.0)]).0, lcc_layout::tokens::expand("a{b{c}", &info));

        let mut e = TextEngine::new();
        let style = TypeStyle { size: 100.0, ..TypeStyle::default() };
        let plain = layout_box(&mut e, "HOH", &style, 1000.0, 200.0, 72.0);
        let kerned = layout_box_kerned(&mut e, "HOH", &style, &[(0, 100.0)], 1000.0, 200.0, 72.0);
        let x = |p: &[Placed], i: usize| p[0].layout.glyphs[i].x;
        assert_eq!(x(&kerned, 0), x(&plain, 0));
        assert!((x(&kerned, 1) - x(&plain, 1) - 10.0).abs() < 1e-3, "{} vs {}", x(&kerned, 1), x(&plain, 1));
        // offsets that aren't char starts are skipped, not a panic
        let bad = layout_box_kerned(&mut e, "É", &style, &[(1, 100.0), (50, 1.0)], 1000.0, 200.0, 72.0);
        assert_eq!(bad.len(), 1);
    }

    #[test]
    fn set_kern_adds_replaces_removes_and_validates() {
        let mut s = TypeStyle::default();
        s.set_kern(3, 40.0).unwrap();
        s.set_kern(1, -10.0).unwrap();
        s.set_kern(3, 60.0).unwrap();
        assert_eq!(s.kerns, vec![KernPair { at: 1, amount: -10.0 }, KernPair { at: 3, amount: 60.0 }]);
        assert_eq!(s.kern_at(3), 60.0);
        s.set_kern(1, 0.0).unwrap();
        assert_eq!(s.kerns.len(), 1);
        assert!(s.set_kern(0, f32::NAN).is_err() && s.set_kern(0, 5000.0).is_err());
        s.validate().unwrap();
        s.kerns.push(KernPair { at: 0, amount: f32::INFINITY });
        assert!(s.validate().is_err());
    }

    #[test]
    fn presets_are_valid() {
        for p in builtin_presets() {
            p.style.validate().unwrap();
        }
    }

    /// Every template over a small alphabet of the grammar's atoms, kerned at every character: the
    /// expanded text is always `lcc_layout::tokens::expand`'s, and kern offsets land on characters of it.
    /// (`expand_kerned` scans the template itself to place kerns, so this fails if `{{`, `}}` or `{token}`
    /// handling in `lcc-layout` changes without it.)
    #[test]
    fn expand_kerned_text_always_equals_the_token_expansion() {
        let info = lcc_layout::tokens::PhotoInfo { title: "Été".into(), ..Default::default() };
        let atoms = ["a", "é", "{", "}", "{{", "}}", "Title", "{Title}", "{}", "{Nope}"];
        let mut checked = 0;
        let mut stack = vec![String::new()];
        while let Some(t) = stack.pop() {
            let pairs: Vec<KernPair> = (0..=t.chars().count() as u32).map(|at| KernPair { at, amount: 1.0 + at as f32 }).collect();
            let (text, kerns) = expand_kerned(&t, &info, &pairs);
            assert_eq!(text, lcc_layout::tokens::expand(&t, &info), "template {t:?}");
            assert!(kerns.len() <= t.chars().count(), "{t:?}: a kern per input character at most");
            let mut last = None;
            for &(o, amount) in &kerns {
                assert!(text.get(o..).is_some_and(|r| !r.is_empty()), "{t:?}: offset {o} is a character start of {text:?}");
                assert!(last.is_none_or(|l| o > l), "{t:?}: offsets ascend: {kerns:?}");
                assert!(amount >= 1.0, "{t:?}");
                last = Some(o);
            }
            // the same template without kern pairs is the plain expansion
            assert_eq!(expand_kerned(&t, &info, &[]), (text, Vec::new()), "template {t:?}");
            checked += 1;
            if t.chars().count() < 5 {
                stack.extend(atoms.iter().map(|a| format!("{t}{a}")));
            }
        }
        assert!(checked > 5_000, "{checked}");
    }

    #[test]
    fn a_kern_after_a_token_or_an_escape_lands_on_its_last_character() {
        let info = lcc_layout::tokens::PhotoInfo { title: "Été".into(), ..Default::default() };
        let k = |at, amount| KernPair { at, amount };
        // "{{": the escape is one output char `{`; the pair may sit on either of its two input chars
        assert_eq!(expand_kerned("{{a", &info, &[k(0, 7.0)]).1, vec![(0, 7.0)]);
        assert_eq!(expand_kerned("{{a", &info, &[k(1, 7.0)]).1, vec![(0, 7.0)]);
        // an unclosed `{` is a literal character
        assert_eq!(expand_kerned("{a", &info, &[k(0, 3.0)]), ("{a".into(), vec![(0, 3.0)]));
        // a token that expands to nothing carries no kern
        assert_eq!(expand_kerned("a{Nope}b", &info, &[k(1, 3.0), k(6, 4.0)]).0, lcc_layout::tokens::expand("a{Nope}b", &info));
    }

    #[test]
    fn a_style_nobody_validated_still_makes_a_bounded_block() {
        let hostile = TypeStyle {
            size: f32::NAN,
            opacity: f32::INFINITY,
            tracking: f32::NEG_INFINITY,
            baseline: f32::NAN,
            leading: Some(f32::NAN),
            ..TypeStyle::default()
        };
        let b = block("ab", &hostile, &[(0, f32::NAN), (1, 1e30)], f32::NAN, f32::INFINITY);
        let TextShape::Box { width, height, .. } = b.shape else { panic!("a box") };
        assert!(width.is_finite() && width >= 1.0 && height.is_finite() && height >= 1.0, "{width} {height}");
        assert!(b.size_pt.is_finite() && b.color.alpha.is_finite() && (0.0..=1.0).contains(&b.color.alpha));
        assert_eq!(b.runs.iter().map(|r| r.len).sum::<usize>(), 2);
        for r in &b.runs {
            let s = &r.style;
            assert!((1.0..=1000.0).contains(&s.size_pt), "{}", s.size_pt);
            assert!(s.tracking.is_finite() && s.baseline_shift_pt.is_finite() && s.kern.is_finite() && s.kern.abs() <= 1000.0);
            assert!(s.leading_pt.is_none_or(f32::is_finite));
        }
        // a huge size is capped, at and just past the cap
        for (size, want) in [(999.0, 999.0), (1000.0, 1000.0), (1001.0, 1000.0), (1e9, 1000.0), (0.0, 1.0)] {
            let b = block("a", &TypeStyle { size, ..TypeStyle::default() }, &[], 10.0, 10.0);
            assert_eq!(b.runs[0].style.size_pt, want, "size {size}");
        }
        // and it lays out without a panic
        let mut e = TextEngine::new();
        let _ = e.layout(&block("ab", &hostile, &[], 50.0, 50.0), 72.0);
    }

    /// Line breaks are the same at every resolution, so the PDF's text (laid out at 72 dpi) wraps where
    /// the JPEG's (laid out at the book's ppi) and the editor preview's (at the screen's) do.
    #[test]
    fn line_breaks_do_not_depend_on_the_layout_resolution() {
        let mut e = TextEngine::new();
        let story = "The quick brown fox jumps over the lazy dog and keeps running through the long meadow until evening falls. ".repeat(3);
        let styles = [
            TypeStyle { size: 11.0, align: HAlign::Justify, ..TypeStyle::default() },
            TypeStyle { size: 9.5, tracking: 40.0, style: FontStyle::Italic, ..TypeStyle::default() },
            TypeStyle { size: 14.0, style: FontStyle::Bold, kerning: Kerning::Optical, ..TypeStyle::default() },
        ];
        let mut lines = 0;
        for style in &styles {
            for w in [120.0f32, 173.3, 251.7, 333.0] {
                let mut breaks = |dpi| -> Vec<usize> {
                    let p = layout_box(&mut e, &story, style, w, 400.0, dpi);
                    assert_eq!(p.len(), 1);
                    p[0].layout.lines.iter().map(|l| l.range.end).collect()
                };
                let at72 = breaks(72.0);
                assert!(at72.len() >= 3, "a paragraph, not a word: {at72:?}");
                lines += at72.len();
                for dpi in [96.0, 144.0, 240.0, 300.0, 600.0] {
                    assert_eq!(breaks(dpi), at72, "{} pt at {w} pt wide, {dpi} dpi", style.size);
                }
            }
        }
        assert!(lines > 30);
    }

    #[test]
    fn drawn_text_stays_inside_its_clip_box() {
        let mut e = TextEngine::new();
        let style = TypeStyle { size: 20.0, color: [0, 0, 0], ..TypeStyle::default() };
        let placed = layout_box(&mut e, "WWWWWWWWWW WWWWWWWWWW WWWWWWWWWW", &style, 400.0, 100.0, 72.0);
        let mut img = Rgba8::filled(200, 80, [255; 4]);
        draw(&mut img, &placed, 10.0, 10.0, 60.0, 25.0);
        let dark = |x: usize, y: usize| img.get(x, y)[0] < 200;
        let inside = (10..70).flat_map(|x| (10..35).map(move |y| (x, y))).filter(|&(x, y)| dark(x, y)).count();
        assert!(inside > 50, "the box has text in it: {inside}");
        let outside = (0..200)
            .flat_map(|x| (0..80).map(move |y| (x, y)))
            .filter(|&(x, y)| !((10..70).contains(&x) && (10..35).contains(&y)))
            .filter(|&(x, y)| dark(x, y))
            .count();
        assert_eq!(outside, 0, "no ink outside the clip box");
        // alpha: text over a transparent page leaves its coverage in the alpha channel
        let mut clear = Rgba8::new(40, 40);
        draw(&mut clear, &placed, 0.0, 0.0, 40.0, 40.0);
        assert!(clear.data.iter().any(|p| p[3] > 128));
    }

    #[test]
    fn pdf_text_is_clipped_to_its_box_and_placed_at_the_box_origin() {
        let mut e = TextEngine::new();
        let placed = layout_box(&mut e, "Hi there", &TypeStyle { size: 12.0, ..TypeStyle::default() }, 100.0, 50.0, 72.0);
        let mut doc = lcc_pdf::Document::new();
        let mut page = lcc_pdf::Page::new(200.0, 100.0);
        draw_pdf(&mut page, &placed, lcc_pdf::Rect::new(20.0, 10.0, 100.0, 50.0));
        doc.push_page(page).unwrap();
        let bytes = doc.to_bytes().unwrap();
        let d = lopdf::Document::load_mem(&bytes).unwrap();
        let (_, id) = d.get_pages().into_iter().next().unwrap();
        let ops = lopdf::content::Content::decode(&d.get_page_content(id)).unwrap().operations;
        let names: Vec<&str> = ops.iter().map(|o| o.operator.as_str()).collect();
        assert_eq!(names.first(), Some(&"q"), "{names:?}");
        assert_eq!(names.last(), Some(&"Q"), "{names:?}");
        let (w, n) = (names.iter().position(|n| *n == "W"), names.iter().position(|n| *n == "n"));
        let first_text = names.iter().position(|n| *n == "BT").unwrap();
        assert!(matches!((w, n), (Some(a), Some(b)) if a + 1 == b && b < first_text), "clip precedes every glyph: {names:?}");
        // the clip path is the box: x 20..120, y flipped to 100 - 60 = 40 .. 100 - 10 = 90
        let pts: Vec<(f64, f64)> = ops[..w.unwrap()]
            .iter()
            .filter(|o| o.operator == "m" || o.operator == "l")
            .map(|o| {
                let f = |i: usize| o.operands[i].as_float().map(f64::from).or_else(|_| o.operands[i].as_i64().map(|v| v as f64)).unwrap();
                (f(0), f(1))
            })
            .collect();
        let (xs, ys): (Vec<f64>, Vec<f64>) = pts.iter().copied().unzip();
        assert_eq!((xs.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max)), (20.0, 120.0), "{pts:?}");
        assert_eq!((ys.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MIN, f64::max)), (40.0, 90.0), "{pts:?}");
        // glyphs start at the box's left edge (the first Tm x is the box x plus the text's own offset)
        let tm = ops.iter().find(|o| o.operator == "Tm").unwrap();
        let x = tm.operands[4].as_float().map(f64::from).unwrap();
        assert!((20.0..40.0).contains(&x), "first glyph at x {x}");
    }
}
