use std::borrow::Cow;
use std::ops::Range;

use crate::style::TextBlock as TextLayer;
use crate::style::{Caps, CharStyle, Kerning, Orientation, TextAlign, TextDirection, TextShape};
use parley::{
    Alignment, AlignmentOptions, FontData, FontFamily, FontFeatures, FontStyle, FontVariations, FontWeight, IndentOptions, Layout, LayoutContext,
    PositionedLayoutItem, StyleProperty,
};
use skrifa::raw::types::Tag;

use crate::fonts::FontDb;

const SYNTHETIC_SMALL_CAPS_SCALE: f32 = 0.7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmallCapsMode {
    None,
    OpenType,
    Synthetic,
}

fn small_caps_mode(caps: Caps, face_has_smcp: bool) -> SmallCapsMode {
    match caps {
        Caps::SmallCaps if face_has_smcp => SmallCapsMode::OpenType,
        Caps::SmallCaps => SmallCapsMode::Synthetic,
        _ => SmallCapsMode::None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RunBrush(pub u32, pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VClass {
    Rotate = 0,
    Upright = 1,
    AlternateOrRotate = 2,
}

pub fn vertical_class(c: char) -> VClass {
    let u = c as u32;
    let alt = matches!(
        u,
        0x2014..=0x2016
            | 0x2025
            | 0x2026
            | 0x2329
            | 0x232A
            | 0x3008..=0x3011
            | 0x3014..=0x301F
            | 0x3030
            | 0x30A0
            | 0x30FC
            | 0xFE59..=0xFE5E
            | 0xFF08
            | 0xFF09
            | 0xFF0D
            | 0xFF1A..=0xFF1E
            | 0xFF3B
            | 0xFF3D
            | 0xFF3F
            | 0xFF5B..=0xFF60
            | 0xFFE3
    );
    if alt {
        return VClass::AlternateOrRotate;
    }
    if (0xFF61..=0xFFDC).contains(&u) {
        return VClass::Rotate;
    }
    let upright = crate::cjk::classify(c).is_some()
        || matches!(u, 0xA7 | 0xA9 | 0xAE | 0xB1 | 0xBC..=0xBE | 0xD7 | 0xF7 | 0x2E80..=0x2EFF | 0xFE10..=0xFE1F | 0xFE30..=0xFE4F | 0x1F000..=0x1FAFF);
    if upright { VClass::Upright } else { VClass::Rotate }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlyphOrient {
    #[default]
    Horizontal,
    Upright,
    Rotated,
}

#[derive(Clone, Debug)]
pub struct GlyphFace {
    pub font: FontData,
    pub coords: Vec<i16>,
    pub size_px: f32,
    pub embolden: bool,
    pub skew_deg: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedGlyph {
    pub face: u32,
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub style: u32,
    pub orient: GlyphOrient,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecorationRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub style: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineInfo {
    pub range: Range<usize>,
    pub baseline: f32,
    pub x0: f32,
    pub x1: f32,
    pub ascent: f32,
    pub descent: f32,
    pub paragraph: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClusterInfo {
    pub range: Range<usize>,
    pub x: f32,
    pub advance: f32,
    pub line: usize,
    pub rtl: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TextLayout {
    pub faces: Vec<GlyphFace>,
    pub glyphs: Vec<PlacedGlyph>,
    pub decorations: Vec<DecorationRect>,
    pub lines: Vec<LineInfo>,
    pub clusters: Vec<ClusterInfo>,
    pub styles: Vec<CharStyle>,
    pub px_per_pt: f32,
    pub vertical: bool,
}

impl TextLayout {
    /// How many placed glyphs are glyph id 0 (`.notdef`, drawn as an empty box):
    /// characters no installed font has. Whitespace, tabs and line breaks are laid
    /// out by the shaper with real glyphs (or none), so they are not counted; the
    /// tests pin that.
    pub fn notdef_glyphs(&self) -> usize {
        self.glyphs.iter().filter(|g| g.id == 0).count()
    }

    pub fn to_text(&self, x: f32, y: f32) -> (f32, f32) {
        if self.vertical { (-y, x) } else { (x, y) }
    }

    pub fn to_line(&self, x: f32, y: f32) -> (f32, f32) {
        if self.vertical { (y, -x) } else { (x, y) }
    }

    pub fn bounds(&self) -> Option<[f32; 4]> {
        let b = self.line_bounds()?;
        Some(if self.vertical { [-b[3], b[0], -b[1], b[2]] } else { b })
    }

    pub fn line_bounds(&self) -> Option<[f32; 4]> {
        self.lines.iter().fold(None, |acc, l| {
            let r = [l.x0, l.baseline - l.ascent, l.x1, l.baseline + l.descent];
            Some(match acc {
                None => r,
                Some(a) => [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])],
            })
        })
    }

    pub fn hit_test(&self, x: f32, y: f32) -> usize {
        let (x, y) = self.to_line(x, y);
        self.hit_test_line(x, y)
    }

    pub fn hit_test_line(&self, x: f32, y: f32) -> usize {
        let Some((li, line)) = self.lines.iter().enumerate().min_by(|a, b| {
            let d = |l: &LineInfo| {
                if y < l.baseline - l.ascent {
                    l.baseline - l.ascent - y
                } else if y > l.baseline + l.descent {
                    y - l.baseline - l.descent
                } else {
                    0.0
                }
            };
            d(a.1).total_cmp(&d(b.1))
        }) else {
            return 0;
        };
        let mut best = (f32::MAX, line.range.end);
        for c in self.clusters.iter().filter(|c| c.line == li) {
            let mid = c.x + c.advance / 2.0;
            let (before, after) = if c.rtl { (c.range.end, c.range.start) } else { (c.range.start, c.range.end) };
            let (dist, off) = if x < mid { ((x - c.x).abs(), before) } else { ((x - c.x - c.advance).abs(), after) };
            if dist < best.0 {
                best = (dist, off);
            }
        }
        best.1
    }

    pub fn caret_segment(&self, offset: usize) -> [(f32, f32); 2] {
        let (x, top, bottom) = self.caret(offset);
        [self.to_text(x, top), self.to_text(x, bottom)]
    }

    pub fn caret(&self, offset: usize) -> (f32, f32, f32) {
        for c in &self.clusters {
            if c.range.start == offset
                && let Some(l) = self.lines.get(c.line)
            {
                let x = if c.rtl { c.x + c.advance } else { c.x };
                return (x, l.baseline - l.ascent, l.baseline + l.descent);
            }
        }
        let li = self.lines.iter().position(|l| offset >= l.range.start && offset <= l.range.end).unwrap_or(self.lines.len().saturating_sub(1));
        match self.lines.get(li) {
            Some(l) => {
                let x = self
                    .clusters
                    .iter()
                    .filter(|c| c.line == li && c.range.end == offset)
                    .map(|c| if c.rtl { c.x } else { c.x + c.advance })
                    .next()
                    .unwrap_or(l.x1);
                (x, l.baseline - l.ascent, l.baseline + l.descent)
            }
            None => (0.0, 0.0, 0.0),
        }
    }
}

pub fn byte_index(text: &str, index: usize) -> usize {
    text.char_indices().nth(index).map_or(text.len(), |(b, _)| b)
}

pub fn char_index(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    text[..byte].chars().count()
}

pub fn line_index(layout: &TextLayout, byte: usize) -> usize {
    layout.lines.iter().position(|ln| byte >= ln.range.start && byte <= ln.range.end).unwrap_or_else(|| layout.lines.len().saturating_sub(1))
}

pub fn hit_char(layout: &TextLayout, text: &str, x: f32, y: f32) -> (usize, usize) {
    let byte = layout.hit_test(x, y);
    (char_index(text, byte), line_index(layout, byte))
}

pub fn text_point_inside(layout: &TextLayout, x: f32, y: f32, slop: f32) -> bool {
    let slop = if slop.is_finite() { slop.max(0.0) } else { 0.0 };
    layout.bounds().is_some_and(|b| x >= b[0] - slop && x <= b[2] + slop && y >= b[1] - slop && y <= b[3] + slop)
}

pub fn word_boundary(text: &str, idx: usize, forward: bool) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = idx.min(chars.len());
    if forward {
        while i < chars.len() && !chars[i].is_alphanumeric() {
            i += 1;
        }
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
    } else {
        while i > 0 && !chars[i - 1].is_alphanumeric() {
            i -= 1;
        }
        while i > 0 && chars[i - 1].is_alphanumeric() {
            i -= 1;
        }
    }
    i
}

pub fn line_step(layout: &TextLayout, text: &str, idx: usize, x: f32, dir: i32) -> usize {
    let n = text.chars().count();
    let idx = idx.min(n);
    let (_, top, bottom) = layout.caret(byte_index(text, idx));
    let h = (bottom - top).max(1.0);
    let y = if dir < 0 { top - h * 0.5 } else { bottom + h * 0.5 };
    let Some(bounds) = layout.line_bounds() else { return idx };
    if y < bounds[1] {
        return 0;
    }
    if y > bounds[3] {
        return n;
    }
    char_index(text, layout.hit_test_line(x, y))
}

pub fn line_edge(layout: &TextLayout, text: &str, idx: usize, end: bool) -> usize {
    let n = text.chars().count();
    let idx = idx.min(n);
    let byte = byte_index(text, idx);
    let line = layout.lines.iter().find(|ln| byte >= ln.range.start && byte <= ln.range.end).or(layout.lines.last());
    line.map_or(idx, |ln| char_index(text, if end { ln.range.end } else { ln.range.start }))
}

/// The index of the last entry of `starts` (cumulative run or paragraph starts, ascending) that is at or
/// before `off`; 0 when `off` precedes them all. A binary search: this runs per character and per cluster.
pub(crate) fn index_at(starts: &[usize], off: usize) -> usize {
    starts.partition_point(|&s| s <= off).saturating_sub(1)
}

/// Where the trailing run of blank slots starts (`len` when the last slot is not blank), in one pass from the end.
pub(crate) fn trailing_blank_start(blank: impl DoubleEndedIterator<Item = bool> + ExactSizeIterator) -> usize {
    let len = blank.len();
    len - blank.rev().take_while(|&b| b).count()
}

/// How far a line's descent may reach past the box before the line is dropped, in points (scaled to
/// pixels by the layout's `px_per_pt`), so the same box keeps the same lines at every output dpi.
pub(crate) const OVERFLOW_SLACK_PT: f32 = 0.5;

const LRM: &str = "\u{200E}";
const RLM: &str = "\u{200F}";
pub(crate) const FORCED_LINE_BREAK: char = '\u{3}';

pub(crate) struct Layouter {
    lcx: LayoutContext<RunBrush>,
    optical: crate::optical::Cache,
}

struct KernSlot {
    run: usize,
    start: usize,
    first: Option<u32>,
    last: Option<u32>,
    font: FontData,
    coords: Vec<i16>,
    size: f32,
    rtl: bool,
    blank: bool,
    growth: f32,
    upright: bool,
}

impl Layouter {
    pub fn new() -> Self {
        Self { lcx: LayoutContext::new(), optical: crate::optical::Cache::default() }
    }

    pub fn layout(&mut self, fonts: &mut FontDb, t: &TextLayer, dpi: f32) -> TextLayout {
        let k = if dpi > 0.0 { dpi / 72.0 } else { 1.0 };
        let runs = t.char_runs();
        let paras = t.paragraph_runs();
        let vertical = t.orientation == Orientation::Vertical;
        let mut out = TextLayout { px_per_pt: k, vertical, ..Default::default() };
        for r in &runs {
            let mut s = r.style.clone();
            if let Some(ps) = s.postscript_name.clone()
                && !fonts.faces(&s.font_family).iter().any(|f| f.postscript_name.as_deref() == Some(&ps))
            {
                let f = fonts.resolve_postscript(&ps);
                if f.exact || (!fonts.has_family(&s.font_family) && fonts.has_family(&f.family)) {
                    s.font_family = f.family;
                    s.weight = f.weight;
                    s.italic = f.italic;
                }
            }
            fonts.select_named_face(&mut s);
            out.styles.push(s);
        }
        let run_starts: Vec<usize> = runs
            .iter()
            .scan(0, |a, r| {
                let s = *a;
                *a += r.len;
                Some(s)
            })
            .collect();
        let style_at = |off: usize| index_at(&run_starts, off);
        let para_starts: Vec<usize> = paras
            .iter()
            .scan(0, |a, r| {
                let s = *a;
                *a += r.len;
                Some(s)
            })
            .collect();
        let para_style_at = |off: usize| &paras[index_at(&para_starts, off)].style;
        // Whether the face behind a run has OpenType small caps is a font parse: ask only for runs that
        // want small caps, once per layout (the styles do not change between paragraphs).
        let small_caps: Vec<SmallCapsMode> = out
            .styles
            .iter()
            .map(|style| {
                let has_smcp = style.caps == Caps::SmallCaps
                    && fonts.selected_face_has_feature(&style.font_family, style.weight, style.italic, Tag::new(b"smcp"));
                small_caps_mode(style.caps, has_smcp)
            })
            .collect();

        let text = &t.text;
        let (box_rect, is_box) = match t.shape {
            TextShape::Box { x, y, width, height } => ((x, y, width, height), true),
            TextShape::Point => ((0.0, 0.0, 0.0, 0.0), false),
        };
        let mut prev_baseline: Option<f32> = None;
        let mut pending_space = 0.0f32;
        let mut stop = false;
        for (pi, prange) in split_paragraphs(text).into_iter().enumerate() {
            if stop {
                break;
            }
            let ps = para_style_at(prange.start).clone();
            let content_end = strip_break(text, &prange);
            let content = &text[prange.start..content_end];
            let prefix = match ps.direction {
                TextDirection::Auto => "",
                TextDirection::Ltr => LRM,
                TextDirection::Rtl => RLM,
            };
            let mut ptext = String::with_capacity(prefix.len() + content.len());
            ptext.push_str(prefix);
            let mut synthetic_small_caps: Vec<(Range<usize>, f32)> = Vec::new();
            for (i, ch) in content.char_indices() {
                if ch == FORCED_LINE_BREAK {
                    ptext.push('\n');
                    continue;
                }
                if ch == '\t' {
                    ptext.push(' ');
                    continue;
                }
                let style = &out.styles[style_at(prange.start + i)];
                let caps = style.caps;
                if caps == Caps::AllCaps || small_caps[style_at(prange.start + i)] == SmallCapsMode::Synthetic {
                    let up: String = ch.to_uppercase().collect();
                    if up.len() == ch.len_utf8() {
                        ptext.push_str(&up);
                        if caps == Caps::SmallCaps && ch.is_lowercase() {
                            let end = ptext.len();
                            synthetic_small_caps.push((end - up.len()..end, style.size_pt * k * SYNTHETIC_SMALL_CAPS_SCALE));
                        }
                        continue;
                    }
                }
                ptext.push(ch);
            }
            let first_style = &out.styles[style_at(prange.start)];
            // the runs that can overlap this paragraph (the others only cost time on a book with thousands of runs)
            let runs_from = style_at(prange.start);
            let runs_end = run_starts.partition_point(|&s| s < content_end).max(runs_from + 1);
            let first_px = first_style.size_pt * k;
            let fallback: Vec<String> = fonts.fallback_stack().map(str::to_string).collect();
            let mut layout: Layout<RunBrush> = {
                let mut b = self.lcx.ranged_builder(&mut fonts.fcx, &ptext, 1.0, false);
                let si0 = style_at(prange.start);
                for p in style_props(&out.styles[si0], k, &fallback, si0 as u32, small_caps[si0]) {
                    b.push_default(p);
                }
                // does (PhotoCraft #6694): parley's default only breaks at UAX #14 opportunities
                if is_box {
                    b.push_default(StyleProperty::OverflowWrap(parley::style::OverflowWrap::BreakWord));
                }
                for (ri, st) in out.styles.iter().enumerate().take(runs_end).skip(runs_from) {
                    let rs = run_starts[ri];
                    let (a, z) = (rs.max(prange.start), (rs + runs[ri].len).min(content_end));
                    if a >= z {
                        continue;
                    }
                    let range = (a - prange.start + prefix.len())..(z - prange.start + prefix.len());
                    for p in style_props(st, k, &fallback, ri as u32, small_caps[ri]) {
                        b.push(p, range.clone());
                    }
                    if vertical {
                        let piece = ptext.get(range.clone()).unwrap_or("");
                        let mut seg: Option<(usize, VClass)> = None;
                        let flush = |b: &mut parley::RangedBuilder<'_, RunBrush>, from: usize, to: usize, cls: VClass| {
                            if cls == VClass::Rotate || from >= to {
                                return;
                            }
                            let mut feats = feature_list(st, small_caps[ri]);
                            feats.push("\"vert\" 1".into());
                            let r = (range.start + from)..(range.start + to);
                            b.push(StyleProperty::FontFeatures(FontFeatures::Source(Cow::Owned(feats.join(", ")))), r.clone());
                            b.push(StyleProperty::Brush(RunBrush(ri as u32, cls as u8)), r);
                        };
                        for (i, ch) in piece.char_indices() {
                            let cls = vertical_class(ch);
                            match seg {
                                Some((_, c)) if c == cls => {}
                                Some((from, c)) => {
                                    flush(&mut b, from, i, c);
                                    seg = Some((i, cls));
                                }
                                None => seg = Some((i, cls)),
                            }
                        }
                        if let Some((from, c)) = seg {
                            flush(&mut b, from, piece.len(), c);
                        }
                    }
                }
                for (range, size) in synthetic_small_caps {
                    b.push(StyleProperty::FontSize(size), range);
                }
                b.build(&ptext)
            };
            let indent_start = ps.start_indent_pt * k;
            let indent_end = ps.end_indent_pt * k;
            // width divided by it (PhotoCraft #5565). Mixed scales break at the largest, so no
            let break_scale = if is_box {
                let si0 = style_at(prange.start);
                (runs_from..runs_end)
                    .filter(|&ri| {
                        let rs = run_starts.get(ri).copied().unwrap_or(0);
                        let end = rs.saturating_add(runs.get(ri).map_or(0, |r| r.len));
                        ri == si0 || (rs.max(prange.start) < end.min(content_end))
                    })
                    .filter_map(|ri| out.styles.get(ri))
                    .map(effective_horizontal_scale)
                    .fold(0.0f32, f32::max)
            } else {
                1.0
            };
            let break_scale = if break_scale > 0.0 { break_scale } else { 1.0 };
            if ps.first_line_indent_pt != 0.0 {
                layout.set_text_indent(ps.first_line_indent_pt * k / break_scale, IndentOptions::default());
            }
            let (line_origin, line_len) = if vertical { (box_rect.1, box_rect.3) } else { (box_rect.0, box_rect.2) };
            let avail = if is_box { Some((line_len - indent_start - indent_end).max(1.0)) } else { None };
            layout.break_all_lines(avail.map(|a| a / break_scale));
            let alignment = if is_box {
                match ps.align {
                    TextAlign::Left => Alignment::Left,
                    TextAlign::Center => Alignment::Center,
                    TextAlign::Right => Alignment::Right,
                    _ => Alignment::Justify,
                }
            } else {
                Alignment::Left
            };
            layout.align(alignment, AlignmentOptions { align_when_overflowing: !is_box });

            if prev_baseline.is_some() {
                pending_space += ps.space_before_pt * k;
            }
            let nlines = layout.len();
            for (li, line) in layout.lines().enumerate() {
                let m = *line.metrics();
                let mut leading = 0.0f32;
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(gr) = item {
                        let st = &out.styles[gr.style().brush.0 as usize];
                        let px = gr.run().font_size();
                        leading = leading.max(st.leading_pt.map_or(ps.auto_leading * px, |l| l * k));
                    }
                }
                if leading == 0.0 {
                    let st = &out.styles[style_at(prange.start)];
                    leading = st.leading_pt.map_or(ps.auto_leading * st.size_pt * k, |l| l * k);
                }
                let col_half = line
                    .items()
                    .filter_map(|it| match it {
                        PositionedLayoutItem::GlyphRun(gr) => Some(gr.run().font_size() * 0.5),
                        _ => None,
                    })
                    .fold(0.0f32, f32::max);
                let col_half = if col_half > 0.0 { col_half } else { first_px * 0.5 };
                let (ascent, descent) = if vertical {
                    (col_half, col_half)
                } else if m.ascent > 0.0 || m.descent > 0.0 {
                    (m.ascent, m.descent)
                } else {
                    (first_px * 0.8, first_px * 0.2)
                };
                let baseline = match prev_baseline {
                    None if is_box && vertical => -(box_rect.0 + box_rect.2) + col_half,
                    None if is_box => box_rect.1 + first_ascent(&line).unwrap_or(ascent),
                    None => 0.0,
                    Some(b) => b + leading + pending_space,
                };
                pending_space = 0.0;
                let slack = OVERFLOW_SLACK_PT * k;
                let overflow = if vertical { baseline + descent > -box_rect.0 + slack } else { baseline + descent > box_rect.1 + box_rect.3 + slack };
                if is_box && overflow {
                    stop = true;
                    break;
                }
                prev_baseline = Some(baseline);
                let last_line = li + 1 == nlines;
                let adv = m.advance - m.trailing_whitespace;
                let map = |o: usize| (prange.start + o.saturating_sub(prefix.len())).min(content_end);

                let mut slots: Vec<KernSlot> = Vec::new();
                let mut line_runs: Vec<usize> = Vec::new();
                for item in line.items() {
                    let PositionedLayoutItem::GlyphRun(gr) = item else {
                        continue;
                    };
                    let run = gr.run();
                    if line_runs.contains(&run.index()) {
                        continue;
                    }
                    line_runs.push(run.index());
                    for c in run.visual_clusters() {
                        let mut gl = c.glyphs();
                        let first = gl.next().map(|g| g.id);
                        let last = gl.last().map(|g| g.id).or(first);
                        slots.push(KernSlot {
                            run: run.index(),
                            start: c.text_range().start,
                            first,
                            last,
                            font: run.font().clone(),
                            coords: run.normalized_coords().to_vec(),
                            size: run.font_size(),
                            rtl: c.is_rtl(),
                            blank: first.is_none() || c.is_space_or_nbsp() || c.text_range().end <= prefix.len(),
                            upright: vertical && c.first_style().brush.1 != VClass::Rotate as u8,
                            growth: c.advance() * (effective_horizontal_scale(&out.styles[c.first_style().brush.0 as usize]) - 1.0),
                        });
                    }
                }
                let mut kern_px: Vec<f32> = vec![0.0; slots.len()];
                let trailing_growth: f32 =
                    slots.get(trailing_blank_start(slots.iter().map(|s| s.blank))..).unwrap_or_default().iter().map(|s| s.growth).sum();
                for j in 0..slots.len().saturating_sub(1) {
                    let (a, b) = (&slots[j], &slots[j + 1]);
                    if a.start < prefix.len() {
                        continue;
                    }
                    let st = &out.styles[style_at(map(a.start))];
                    let next = &out.styles[style_at(map(b.start))];
                    let mut units = if st.kern.is_finite() { st.kern } else { 0.0 };
                    if st.kerning == Kerning::Optical
                        && next.kerning == Kerning::Optical
                        && st.kern == 0.0
                        && next.kern == 0.0
                        && !a.rtl
                        && !b.rtl
                        && !a.blank
                        && !b.blank
                        && !a.upright
                        && !b.upright
                        && a.font.data.id() == b.font.data.id()
                        && a.font.index == b.font.index
                        && a.coords == b.coords
                        && (a.size - b.size).abs() < 1e-3
                        && let (Some(l), Some(r)) = (a.last, b.first)
                    {
                        let coords: Vec<skrifa::instance::NormalizedCoord> =
                            a.coords.iter().map(|&c| skrifa::instance::NormalizedCoord::from_bits(c)).collect();
                        if let Some(k) = self.optical.pair(a.font.data.id(), a.font.data.as_ref(), a.font.index, &coords, l, r) {
                            units += k + crate::optical::size_adjust(st.size_pt);
                        }
                    }
                    kern_px[j] = units / 1000.0 * a.size;
                }
                let line_kern: f32 = kern_px.iter().sum();
                let mut cursors: Vec<(usize, Vec<usize>, usize, usize)> = Vec::new();
                for item in line.items() {
                    let PositionedLayoutItem::GlyphRun(gr) = item else {
                        continue;
                    };
                    let run = gr.run();
                    if cursors.iter().any(|c| c.0 == run.index()) {
                        continue;
                    }
                    let base = slots.iter().position(|s| s.run == run.index()).unwrap_or(0);
                    let mut g2s = Vec::new();
                    for (ci, c) in run.visual_clusters().enumerate() {
                        g2s.extend(c.glyphs().map(|_| base + ci));
                    }
                    cursors.push((run.index(), g2s, 0, base));
                }
                let kern_align = if is_box {
                    match ps.align {
                        TextAlign::Center => line_kern / 2.0,
                        TextAlign::Right => line_kern,
                        _ => 0.0,
                    }
                } else {
                    0.0
                };
                let dx = if is_box {
                    let base = line_origin + indent_start - kern_align;
                    let slack = avail.unwrap_or(0.0) - adv * break_scale - line_kern;
                    let scaled_offset = m.offset * (break_scale - 1.0);
                    base + if last_line {
                        match ps.align {
                            TextAlign::JustifyCenter => slack * 0.5 - m.offset,
                            TextAlign::JustifyRight => slack - m.offset,
                            _ => scaled_offset,
                        }
                    } else {
                        scaled_offset
                    }
                } else {
                    let target = match ps.align {
                        TextAlign::Center | TextAlign::JustifyCenter => -(adv + line_kern) / 2.0,
                        TextAlign::Right | TextAlign::JustifyRight => -(adv + line_kern),
                        _ => indent_start,
                    };
                    target - m.offset
                };
                let justify_all = is_box && last_line && ps.align == TextAlign::JustifyAll;
                let line_index = out.lines.len();
                let lr = line.text_range();
                let g0 = out.glyphs.len();
                let c0 = out.clusters.len();
                let mut vinfo: Vec<VGlyph> = Vec::new();
                let mut extra = 0.0f32;
                let mut seen_runs: Vec<usize> = Vec::new();
                for item in line.items() {
                    let PositionedLayoutItem::GlyphRun(gr) = item else {
                        continue;
                    };
                    let run = gr.run();
                    let si = gr.style().brush.0;
                    let st = &out.styles[si as usize];
                    let hs = if st.horizontal_scale > 0.0 { st.horizontal_scale } else { 1.0 };
                    let synth = run.synthesis();
                    let face = out.faces.len() as u32;
                    out.faces.push(GlyphFace {
                        font: run.font().clone(),
                        coords: run.normalized_coords().to_vec(),
                        size_px: run.font_size(),
                        embolden: synthetic_bold(synth.embolden(), st.weight, run.font_attrs().weight.value()),
                        skew_deg: synth.skew().unwrap_or(0.0),
                    });
                    let run_x0 = dx + gr.offset() + extra;
                    if !seen_runs.contains(&run.index()) {
                        seen_runs.push(run.index());
                        let mut cx = run_x0;
                        let base = slots.iter().position(|s| s.run == run.index()).unwrap_or(0);
                        for (ci, c) in run.visual_clusters().enumerate() {
                            let a = c.advance() * hs + kern_px.get(base + ci).copied().unwrap_or(0.0);
                            let r = c.text_range();
                            if r.end > prefix.len() || prefix.is_empty() {
                                out.clusters.push(ClusterInfo {
                                    range: map(r.start)..map(r.end),
                                    x: cx,
                                    advance: a,
                                    line: line_index,
                                    rtl: c.is_rtl(),
                                });
                            }
                            cx += a;
                        }
                    }
                    let rm = run.metrics();
                    let vm = if vertical { Some(VMetrics::new(run.font(), run.normalized_coords(), run.font_size())) } else { None };
                    let class = gr.style().brush.1;
                    let plain: Vec<u32> = match (&vm, class) {
                        (Some(v), 2) => ptext.get(run.text_range()).unwrap_or("").chars().filter_map(|c| v.cmap(c)).collect(),
                        _ => Vec::new(),
                    };
                    let mut pen = gr.offset();
                    let mut cursor = cursors.iter_mut().find(|c| c.0 == run.index());
                    for g in gr.glyphs() {
                        if let Some(c) = cursor.as_deref_mut() {
                            if let Some(&slot) = c.1.get(c.2) {
                                while c.3 < slot {
                                    extra += kern_px.get(c.3).copied().unwrap_or(0.0);
                                    c.3 += 1;
                                }
                            }
                            c.2 += 1;
                        }
                        out.glyphs.push(PlacedGlyph {
                            face,
                            id: g.id,
                            x: dx + pen + g.x + extra,
                            y: baseline + g.y,
                            style: si,
                            orient: GlyphOrient::Horizontal,
                        });
                        if let Some(v) = &vm {
                            let upright = class == 1 || (class == 2 && !plain.contains(&g.id));
                            vinfo.push(VGlyph {
                                upright,
                                advance: g.advance * hs,
                                origin: if upright { v.origin(g.id) } else { 0.0 },
                                centre: (rm.ascent - rm.descent) * 0.5,
                            });
                        }
                        extra += g.advance * (hs - 1.0);
                        pen += g.advance;
                    }
                    if let Some(c) = cursor
                        && c.2 >= c.1.len()
                    {
                        let end = slots.iter().rposition(|s| s.run == c.0).map_or(c.3, |p| p + 1);
                        while c.3 < end {
                            extra += kern_px.get(c.3).copied().unwrap_or(0.0);
                            c.3 += 1;
                        }
                    }
                    let run_x1 = dx + gr.offset() + gr.advance() + extra;
                    let shift = st.baseline_shift_pt * k;
                    if vertical {
                        let half = run.font_size() * 0.5;
                        let mut push =
                            |v0: f32, v1: f32| out.decorations.push(DecorationRect { x0: -v1, y0: run_x0, x1: -v0, y1: run_x1, style: si });
                        if gr.style().underline.is_some() {
                            let v1 = baseline - half;
                            push(v1 - rm.underline_size.max(1.0), v1);
                        }
                        if gr.style().strikethrough.is_some() {
                            let sz = rm.strikethrough_size.max(1.0);
                            push(baseline - sz * 0.5, baseline + sz * 0.5);
                        }
                    } else if gr.style().underline.is_some() {
                        let y0 = baseline - rm.underline_offset - shift;
                        out.decorations.push(DecorationRect { x0: run_x0, y0, x1: run_x1, y1: y0 + rm.underline_size.max(1.0), style: si });
                    }
                    if !vertical && gr.style().strikethrough.is_some() {
                        let y0 = baseline - rm.strikethrough_offset - shift;
                        out.decorations.push(DecorationRect { x0: run_x0, y0, x1: run_x1, y1: y0 + rm.strikethrough_size.max(1.0), style: si });
                    }
                }
                if vertical {
                    extra -= squeeze_punctuation(text, &mut out.clusters[c0..], &mut out.glyphs[g0..]);
                }
                if justify_all {
                    let slack = avail.unwrap_or(0.0) - (adv + extra);
                    let n = out.clusters.len() - c0;
                    if n > 1 && slack > 0.0 {
                        let step = slack / (n - 1) as f32;
                        let starts: Vec<f32> = out.clusters[c0..].iter().map(|c| c.x).collect();
                        for (i, c) in out.clusters[c0..].iter_mut().enumerate() {
                            c.x += step * i as f32;
                        }
                        for g in &mut out.glyphs[g0..] {
                            let i = starts.iter().rposition(|&s| s <= g.x + 1e-3).unwrap_or(0);
                            g.x += step * i as f32;
                        }
                        extra += slack;
                    }
                }
                if vertical {
                    for (g, v) in out.glyphs[g0..].iter_mut().zip(&vinfo) {
                        let (u, cross) = (g.x, g.y);
                        if v.upright {
                            g.x = -baseline - v.advance * 0.5;
                            g.y = u + v.origin;
                            g.orient = GlyphOrient::Upright;
                        } else {
                            g.x = -(cross + v.centre);
                            g.y = u;
                            g.orient = GlyphOrient::Rotated;
                        }
                    }
                }
                let x0 = dx + m.offset;
                out.lines.push(LineInfo {
                    range: map(lr.start)..map(lr.end).min(content_end),
                    baseline,
                    x0,
                    x1: x0 + adv + extra - trailing_growth,
                    ascent,
                    descent,
                    paragraph: pi,
                });
            }
            pending_space += ps.space_after_pt * k;
        }
        out
    }
}

pub fn split_paragraphs(text: &str) -> Vec<Range<usize>> {
    let b = text.as_bytes();
    let mut v = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' => {
                let end = if b.get(i + 1) == Some(&b'\n') { i + 2 } else { i + 1 };
                v.push(start..end);
                start = end;
                i = end;
            }
            b'\n' => {
                v.push(start..i + 1);
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    v.push(start..b.len());
    v
}

fn strip_break(text: &str, r: &Range<usize>) -> usize {
    let s = &text[r.clone()];
    r.start + s.trim_end_matches(['\r', '\n']).len()
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace(['\\', '"'], ""))
}

struct VGlyph {
    upright: bool,
    advance: f32,
    origin: f32,
    centre: f32,
}

struct VMetrics<'a> {
    font: Option<skrifa::FontRef<'a>>,
    coords: Vec<skrifa::instance::NormalizedCoord>,
    scale: f32,
    em_origin: f32,
}

impl<'a> VMetrics<'a> {
    fn new(fd: &'a FontData, coords: &[i16], size: f32) -> Self {
        use skrifa::MetadataProvider;
        let font = skrifa::FontRef::from_index(fd.data.as_ref(), fd.index).ok();
        let coords: Vec<skrifa::instance::NormalizedCoord> = coords.iter().map(|&c| skrifa::instance::NormalizedCoord::from_bits(c)).collect();
        let (scale, em_origin) = match &font {
            Some(f) => {
                let m = f.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::new(&coords));
                let upem = f32::from(m.units_per_em).max(1.0);
                let (asc, desc) = (m.ascent, -m.descent);
                let r = if asc + desc > 0.0 && asc.is_finite() && desc.is_finite() { (asc / (asc + desc)).clamp(0.0, 1.0) } else { 0.88 };
                (size / upem, size * r)
            }
            None => (0.0, size * 0.88),
        };
        Self { font, coords, scale, em_origin }
    }

    fn cmap(&self, c: char) -> Option<u32> {
        use skrifa::MetadataProvider;
        self.font.as_ref()?.charmap().map(c).map(|g| g.to_u32())
    }

    fn origin(&self, gid: u32) -> f32 {
        self.vertical_origin(gid).filter(|v| v.is_finite()).unwrap_or(self.em_origin)
    }

    fn vertical_origin(&self, gid: u32) -> Option<f32> {
        use skrifa::MetadataProvider;
        use skrifa::raw::TableProvider;
        let f = self.font.as_ref()?;
        let g = skrifa::GlyphId::new(gid);
        if let Ok(vorg) = f.vorg() {
            return Some(f32::from(vorg.vertical_origin_y(g)) * self.scale);
        }
        let tsb = f.vmtx().ok()?.side_bearing(g)?;
        let outline = f.outline_glyphs().get(g)?;
        let mut pen = YMax(None);
        let settings = skrifa::outline::DrawSettings::unhinted(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::new(&self.coords));
        outline.draw(settings, &mut pen).ok()?;
        Some((pen.0? + f32::from(tsb)) * self.scale)
    }
}

struct YMax(Option<f32>);

impl YMax {
    fn add(&mut self, y: f32) {
        self.0 = Some(self.0.map_or(y, |m| m.max(y)));
    }
}

impl skrifa::outline::OutlinePen for YMax {
    fn move_to(&mut self, _x: f32, y: f32) {
        self.add(y);
    }
    fn line_to(&mut self, _x: f32, y: f32) {
        self.add(y);
    }
    fn quad_to(&mut self, _cx0: f32, cy0: f32, _x: f32, y: f32) {
        self.add(cy0);
        self.add(y);
    }
    fn curve_to(&mut self, _cx0: f32, cy0: f32, _cx1: f32, cy1: f32, _x: f32, y: f32) {
        self.add(cy0);
        self.add(cy1);
        self.add(y);
    }
    fn close(&mut self) {}
}

fn feature_list(st: &CharStyle, small_caps: SmallCapsMode) -> Vec<String> {
    let mut feats: Vec<String> = Vec::new();
    if st.kerning != Kerning::Metrics || st.kern != 0.0 {
        feats.push("\"kern\" 0".into());
    }
    if !st.ligatures {
        feats.push("\"liga\" 0".into());
        feats.push("\"clig\" 0".into());
    }
    if st.discretionary_ligatures {
        feats.push("\"dlig\" 1".into());
    }
    if small_caps == SmallCapsMode::OpenType {
        feats.push("\"smcp\" 1".into());
    }
    for f in &st.features {
        if f.tag.len() == 4 && f.tag.is_ascii() {
            feats.push(format!("\"{}\" {}", f.tag, f.value));
        }
    }
    feats
}

fn style_props(st: &CharStyle, k: f32, fallback: &[String], idx: u32, small_caps: SmallCapsMode) -> Vec<StyleProperty<'static, RunBrush>> {
    let px = (st.size_pt * k).max(0.01);
    let mut fam: Vec<String> = Vec::new();
    if !st.font_family.is_empty() {
        fam.push(quote(&st.font_family));
    }
    if crate::craft_fonts::is_serif_family(&st.font_family) {
        fam.extend(crate::craft_fonts::mincho_first(fallback).iter().map(|f| quote(f)));
    } else {
        fam.extend(fallback.iter().map(|f| quote(f)));
    }
    fam.push("sans-serif".into());
    let feats = feature_list(st, small_caps);
    let vars: Vec<String> =
        st.variations.iter().filter(|v| v.axis.len() == 4 && v.axis.is_ascii()).map(|v| format!("\"{}\" {}", v.axis, v.value)).collect();
    vec![
        StyleProperty::FontFamily(FontFamily::Source(Cow::Owned(fam.join(", ")))),
        StyleProperty::FontSize(px),
        StyleProperty::FontWeight(FontWeight::new(st.weight.clamp(1, 1000) as f32)),
        StyleProperty::FontStyle(if st.italic { FontStyle::Italic } else { FontStyle::Normal }),
        StyleProperty::FontFeatures(FontFeatures::Source(Cow::Owned(feats.join(", ")))),
        StyleProperty::FontVariations(FontVariations::Source(Cow::Owned(vars.join(", ")))),
        StyleProperty::LetterSpacing(st.tracking / 1000.0 * px),
        StyleProperty::Underline(st.underline),
        StyleProperty::Strikethrough(st.strikethrough),
        StyleProperty::Brush(RunBrush(idx, 0)),
        StyleProperty::Locale(st.language.as_deref().and_then(|l| parley::fontique::Language::parse(l).ok())),
    ]
}

fn is_closing(c: char) -> bool {
    matches!(c, '、' | '。' | '，' | '．' | '」' | '』' | '）' | '〕' | '】' | '〉' | '》' | '〙' | '〗' | '］' | '｝')
}

fn is_opening(c: char) -> bool {
    matches!(c, '「' | '『' | '（' | '〔' | '【' | '〈' | '《' | '〘' | '〖' | '［' | '｛')
}

pub(crate) fn squeeze_punctuation(text: &str, clusters: &mut [ClusterInfo], glyphs: &mut [PlacedGlyph]) -> f32 {
    let first = |c: &ClusterInfo| text.get(c.range.clone()).and_then(|s| s.chars().next());
    let last = |c: &ClusterInfo| text.get(c.range.clone()).and_then(|s| s.chars().next_back());
    let mut shifts = vec![0.0f32; clusters.len()];
    let mut total = 0.0f32;
    for i in 1..clusters.len() {
        let (Some(prev), Some(cur)) = (clusters.get(i - 1), clusters.get(i)) else { continue };
        if prev.rtl || cur.rtl {
            continue;
        }
        let (Some(a), Some(b)) = (last(prev), first(cur)) else { continue };
        let cut = if is_closing(a) && (is_opening(b) || is_closing(b)) {
            prev.advance * 0.5
        } else if is_opening(a) && is_opening(b) {
            cur.advance * 0.5
        } else {
            0.0
        };
        if cut.is_finite() && cut > 0.0 {
            total += cut;
        }
        if let Some(s) = shifts.get_mut(i) {
            *s = total;
        }
    }
    if total <= 0.0 {
        return 0.0;
    }
    let starts: Vec<f32> = clusters.iter().map(|c| c.x).collect();
    for (c, s) in clusters.iter_mut().zip(&shifts) {
        c.x -= s;
    }
    for g in glyphs.iter_mut() {
        let i = starts.iter().rposition(|&s| s <= g.x + 1e-3).unwrap_or(0);
        g.x -= shifts.get(i).copied().unwrap_or(0.0);
    }
    total
}

pub(crate) fn synthetic_bold(matcher_says: bool, requested: u16, face_weight: f32) -> bool {
    matcher_says && requested >= 600 && face_weight <= 500.0
}

fn first_ascent(line: &parley::Line<'_, RunBrush>) -> Option<f32> {
    use skrifa::MetadataProvider;
    let mut best: Option<f32> = None;
    for run in line.runs() {
        let fd = run.font();
        let Ok(font) = skrifa::FontRef::from_index(fd.data.as_ref(), fd.index) else {
            continue;
        };
        let coords: Vec<skrifa::instance::NormalizedCoord> =
            run.normalized_coords().iter().map(|&c| skrifa::instance::NormalizedCoord::from_bits(c)).collect();
        let loc = skrifa::instance::LocationRef::new(&coords);
        let size = skrifa::instance::Size::new(run.font_size());
        let h = font.charmap().map('d').and_then(|g| font.glyph_metrics(size, loc).bounds(g)).map(|b| b.y_max).or_else(|| {
            let m = font.metrics(size, loc);
            m.cap_height.or(Some(m.ascent * 0.75))
        });
        if let Some(h) = h {
            best = Some(best.map_or(h, |b: f32| b.max(h)));
        }
    }
    best
}

fn effective_horizontal_scale(st: &CharStyle) -> f32 {
    if st.horizontal_scale > 0.0 && st.horizontal_scale.is_finite() { st.horizontal_scale } else { 1.0 }
}
