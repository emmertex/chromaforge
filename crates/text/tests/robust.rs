use lcc_text::fonts::guess_from_postscript;
use lcc_text::{Orientation, TextBlock, TextEngine, Xform};

const INTER: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");

/// Use a (possibly damaged) font every way the app does: faces, named-face selection, PostScript lookup, layout and raster.
/// `true` when the database took the font, `false` when it refused it (no family registered).
fn exercise(bytes: &[u8]) -> bool {
    let mut e = TextEngine::new();
    let before = e.fonts.families();
    let names = e.fonts.register_font_data(bytes.to_vec());
    let Some(family) = names.first().cloned() else {
        assert_eq!(e.fonts.families(), before, "a refused font leaves the database as it was");
        return false;
    };
    for face in e.fonts.faces(&family) {
        if let Some(ps) = &face.postscript_name {
            let _ = e.fonts.resolve_postscript(ps);
        }
        let _ = e.fonts.named_face(&family, &face.style);
    }
    for orientation in [Orientation::Horizontal, Orientation::Vertical] {
        let mut block = TextBlock::plain("Wavy ﬁ fl Ŧ 123 縦書き", &family, 18.0);
        block.orientation = orientation;
        let _ = e.render(&block, 72.0, &Xform::IDENTITY);
    }
    true
}

#[test]
fn damaged_fonts_render_or_are_refused() {
    let (mut taken, mut refused) = (0usize, 0usize);
    lcc_fuzzkit::run("text.font", &[INTER], 100, |b| {
        if exercise(b) {
            taken += 1;
        } else {
            refused += 1;
        }
    });
    eprintln!("damaged fonts: {taken} taken, {refused} refused");
    assert!(taken > 0, "the intact-ish mutations are taken, so the checks above ran on real fonts");
}

/// Random mutation of 300 KB rarely lands in the table directory or the small tables; damage each of those on purpose.
#[test]
fn damaged_table_directory_and_small_tables_are_refused_or_survive() {
    let table_count = usize::from(u16::from_be_bytes([INTER[4], INTER[5]]));
    let (mut taken, mut refused) = (0usize, 0usize);
    let mut taken_where: Vec<String> = Vec::new();
    let mut spots: Vec<(String, usize)> = vec![("sfnt version".into(), 0), ("numTables".into(), 5)];
    for i in 0..table_count {
        let r = 12 + i * 16;
        let tag = String::from_utf8_lossy(&INTER[r..r + 4]).into_owned();
        let off = u32::from_be_bytes([INTER[r + 8], INTER[r + 9], INTER[r + 10], INTER[r + 11]]) as usize;
        let len = u32::from_be_bytes([INTER[r + 12], INTER[r + 13], INTER[r + 14], INTER[r + 15]]) as usize;
        spots.push((format!("{tag} directory offset"), r + 8));
        spots.push((format!("{tag} directory length"), r + 12));
        if matches!(tag.as_str(), "head" | "hhea" | "maxp" | "name" | "cmap" | "OS/2" | "GSUB" | "GPOS" | "fvar" | "post" | "hmtx" | "glyf" | "loca")
        {
            for k in [0, 1, 4, 8, len / 2, len.saturating_sub(1)] {
                spots.push((format!("{tag}+{k}"), off + k));
            }
        }
    }
    for (what, pos) in spots {
        for value in [0x00u8, 0xFF, 0x7F] {
            let mut b = INTER.to_vec();
            let Some(byte) = b.get_mut(pos) else { continue };
            *byte = value;
            if exercise(&b) {
                taken += 1;
                taken_where.push(format!("{what}={value:#x}"));
            } else {
                refused += 1;
            }
        }
    }
    eprintln!("damaged tables: {taken} taken, {refused} refused");
    assert!(refused > 0, "damage to the directory is refused somewhere, so the refusal path ran");
    assert!(taken >= 10, "damage to table contents is survived often enough that the render path ran on damaged fonts: {} taken", taken_where.len());
}

#[test]
fn hostile_strings_and_sizes_never_panic() {
    let mut e = TextEngine::new();
    let sizes = [0.0, -12.0, f32::NAN, f32::INFINITY, 1e-30, 1e30, 300.0];
    let xforms = [Xform::IDENTITY, Xform([0.0; 6]), Xform([f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]), Xform([1e12, 0.0, 0.0, 1e12, -1e300, 0.0])];
    let mut rng = lcc_fuzzkit::Rng::new(3);
    lcc_fuzzkit::run_str(
        "text.string",
        &["Hello\nworld\t\u{200d}\u{301}", "\u{202e}abc\u{202c} 👩\u{200d}👩\u{200d}👧 \u{feff}", "日本語の縦書き。"],
        300,
        |s| {
            let mut block = TextBlock::plain(s, ["Inter", "", "No Such Font", "serif"][rng.below(4)], sizes[rng.below(sizes.len())]);
            if rng.chance(2) {
                block.orientation = Orientation::Vertical;
            }
            let dpi = [72.0, 0.0, f32::NAN, 600.0][rng.below(4)];
            let (_, r) = e.render(&block, dpi, &xforms[rng.below(xforms.len())]);
            let bytes = (r.width as u64).saturating_mul(r.height as u64).saturating_mul(lcc_text::render::BYTES_PER_PIXEL);
            assert!(bytes <= lcc_text::render::MAX_RASTER_BYTES, "{}x{}", r.width, r.height);
            assert!(r.rgba.len() == r.width * r.height * 4 && (r.refused.is_none() || r.rgba.is_empty()), "refusal leaves nothing drawn");
        },
    );
}

#[test]
fn postscript_names_never_panic() {
    lcc_fuzzkit::run_str("text.psname", &["Inter-SemiBoldItalic", "TimesNewRomanPS-BoldMT", "-", "ÄÖ-Ü"], 5000, |s| {
        let _ = guess_from_postscript(s);
    });
}
