use super::*;
use crate::style::CharStyle;

fn numeric_font(source: &[u8], style: &str, ps: &str) -> Vec<u8> {
    let mut bytes = source.to_vec();
    let count = u16::from_be_bytes(bytes[4..6].try_into().unwrap()) as usize;
    let mut name_record = 0;
    for i in 0..count {
        let r = 12 + i * 16;
        let offset = u32::from_be_bytes(bytes[r + 8..r + 12].try_into().unwrap()) as usize;
        match &bytes[r..r + 4] {
            b"name" => name_record = r,
            b"OS/2" => bytes[offset + 4..offset + 6].copy_from_slice(&400u16.to_be_bytes()),
            _ => {}
        }
    }
    let legacy = format!("Numeric Test {style}");
    let names = [(1u16, legacy.as_str()), (2, "Regular"), (6, ps), (16, "Numeric Test"), (17, style)];
    let mut table = Vec::new();
    let mut strings = Vec::new();
    for value in [0u16, names.len() as u16, (6 + names.len() * 12) as u16] {
        table.extend(value.to_be_bytes());
    }
    for (id, value) in names {
        let encoded: Vec<_> = value.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for n in [3, 1, 0x409, id, encoded.len() as u16, strings.len() as u16] {
            table.extend(n.to_be_bytes());
        }
        strings.extend(encoded);
    }
    table.extend(strings);
    let offset = bytes.len() as u32;
    bytes[name_record + 8..name_record + 12].copy_from_slice(&offset.to_be_bytes());
    bytes[name_record + 12..name_record + 16].copy_from_slice(&(table.len() as u32).to_be_bytes());
    bytes.extend(table);
    bytes
}

#[test]
fn numeric_subfamilies_with_identical_weights_select_distinct_faces() {
    let mut db = FontDb::new();
    db.register_font_data(numeric_font(INTER_REGULAR, "20", "UnrelatedPS20"));
    db.register_font_data(numeric_font(INTER_SEMIBOLD, "30", "UnrelatedPS30"));
    let faces = db.faces("Numeric Test");
    assert_eq!(faces.iter().map(|f| f.style.as_str()).collect::<Vec<_>>(), ["20", "30"]);
    assert!(faces.iter().all(|f| f.weight == 400.0));
    assert_eq!(db.resolve_postscript("UnrelatedPS30").family, "Numeric Test");
    assert!(db.resolve_postscript("UnrelatedPS30").exact);
    let mut a = CharStyle { font_family: "Numeric Test".into(), font_style: "20".into(), ..Default::default() };
    let mut b = CharStyle { font_style: "30".into(), ..a.clone() };
    db.select_named_face(&mut a);
    db.select_named_face(&mut b);
    assert_ne!(a.font_family, b.font_family);
    assert_eq!(db.faces(&a.font_family)[0].postscript_name.as_deref(), Some("UnrelatedPS20"));
    assert_eq!(db.faces(&b.font_family)[0].postscript_name.as_deref(), Some("UnrelatedPS30"));
    assert!(!db.families().iter().any(|f| f.starts_with(".lcc-face-")));
    let alias = b.font_family.clone();
    b.font_family = "Numeric Test".into();
    db.select_named_face(&mut b);
    assert_eq!(b.font_family, alias);
}

#[test]
fn explicit_weight_is_not_overridden_by_a_stale_style_name() {
    let mut db = FontDb::new();
    let mut style = CharStyle { font_family: "Inter".into(), font_style: "Regular".into(), weight: 600, ..Default::default() };
    db.select_named_face(&mut style);
    assert_eq!(style.font_family, "Inter");
    assert_eq!(style.weight, 600);
    assert!(db.named_face("Inter", "Medium").is_some());
    assert!(db.named_face("missing", "20").is_none());
    assert!(isolated_face(Blob::new(Arc::new(vec![0; 16])), 0).is_none());
}

/// A two-face collection (styles "20" and "30" of family "Numeric Test", PostScript names Collection20/30).
fn numeric_collection() -> Vec<u8> {
    let sources = [numeric_font(INTER_REGULAR, "20", "Collection20"), numeric_font(INTER_SEMIBOLD, "30", "Collection30")];
    let mut bytes = b"ttcf\0\x01\0\0\0\0\0\x02".to_vec();
    bytes.extend(20u32.to_be_bytes());
    bytes.extend((20 + sources[0].len() as u32).to_be_bytes());
    for source in sources {
        let start = bytes.len();
        bytes.extend(source);
        let count = u16::from_be_bytes(bytes[start + 4..start + 6].try_into().unwrap()) as usize;
        for i in 0..count {
            let r = start + 12 + i * 16 + 8;
            let offset = u32::from_be_bytes(bytes[r..r + 4].try_into().unwrap()) + start as u32;
            bytes[r..r + 4].copy_from_slice(&offset.to_be_bytes());
        }
    }
    bytes
}

#[test]
fn collection_isolation_preserves_requested_face() {
    let blob = Blob::new(Arc::new(numeric_collection()));
    assert!(isolated_face(blob.clone(), 2).is_none());
    let mut db = FontDb::new();
    db.register_blob(blob.clone());
    let mut style = CharStyle { font_family: "Numeric Test".into(), font_style: "30".into(), ..Default::default() };
    db.select_named_face(&mut style);
    assert_eq!(db.faces(&style.font_family)[0].postscript_name.as_deref(), Some("Collection30"));
    let isolated = isolated_face(blob, 1).unwrap();
    let font = skrifa::FontRef::from_index(isolated.as_ref(), 0).unwrap();
    assert_eq!(font.localized_strings(StringId::POSTSCRIPT_NAME).english_or_first().unwrap().to_string(), "Collection30");
}

/// The copy limit per collection is inclusive: a collection of exactly `max_copy` bytes is isolated, one byte more is refused.
#[test]
fn collection_copy_limit_is_inclusive() {
    let bytes = numeric_collection();
    let len = bytes.len();
    let blob = Blob::new(Arc::new(bytes));
    assert!(isolated_face_limited(blob.clone(), 1, len).is_some());
    assert!(isolated_face_limited(blob.clone(), 1, len - 1).is_none());
    assert!(isolated_face_limited(blob.clone(), 1, 0).is_none());
    // a single font is shared, not copied, so the limit does not apply to it
    assert!(isolated_face_limited(Blob::new(Arc::new(INTER_REGULAR.to_vec())), 0, 0).is_some());
    assert_eq!(isolation_cost(blob.as_ref()), len as u64);
    assert_eq!(isolation_cost(INTER_REGULAR), 0);
    assert_eq!(isolation_cost(b"not a font"), 0);
}

/// All the faces of one database share a byte budget for isolating collection faces: a face over the
/// budget keeps its family (and is not copied), one at the budget is isolated.
#[test]
fn isolated_face_copies_are_bounded_in_total() {
    let bytes = numeric_collection();
    let len = bytes.len() as u64;
    let select = |db: &mut FontDb, style: &str| {
        let mut s = CharStyle { font_family: "Numeric Test".into(), font_style: style.into(), ..Default::default() };
        db.select_named_face(&mut s);
        s.font_family
    };
    let mut db = FontDb::new();
    db.register_font_data(bytes.clone());
    db.alias_budget = len;
    let first = select(&mut db, "20");
    assert!(first.starts_with(".lcc-face-"), "at the budget: isolated ({first})");
    assert_eq!(db.alias_budget, 0);
    assert_eq!(select(&mut db, "20"), first, "an alias already made costs nothing more");
    assert_eq!(select(&mut db, "30"), "Numeric Test", "past the budget: not isolated, no copy");
    assert_eq!(db.alias_budget, 0);
    let mut db = FontDb::new();
    db.register_font_data(bytes);
    db.alias_budget = len - 1;
    assert_eq!(select(&mut db, "20"), "Numeric Test", "one byte under: refused");
    assert_eq!(db.alias_budget, len - 1, "a refusal spends nothing");
    // single fonts are never copied
    let mut db = FontDb::new();
    db.alias_budget = 0;
    db.register_font_data(numeric_font(INTER_REGULAR, "20", "Single20"));
    assert!(select(&mut db, "20").starts_with(".lcc-face-"));
}

/// A PostScript name that no installed face has is looked up once: later misses do not walk every face again,
/// and a font installed afterwards is still found.
#[test]
fn postscript_misses_are_remembered_until_the_font_set_changes() {
    let mut db = FontDb::new();
    assert!(!db.ps_names_complete());
    let miss = db.resolve_postscript("NoSuchFace-Regular");
    assert!(!miss.exact);
    assert!(db.ps_names_complete(), "the miss walked every face once");
    assert!(!db.resolve_postscript("OtherMissing-Bold").exact);
    assert!(db.resolve_postscript("Inter-Regular").exact, "a name that exists is still found");
    db.register_font_data(numeric_font(INTER_REGULAR, "20", "LateArrival20"));
    assert!(!db.ps_names_complete(), "a new font invalidates the miss memory");
    let late = db.resolve_postscript("LateArrival20");
    assert!(late.exact && late.family == "Numeric Test", "{late:?}");
    // a name looked up after an early exit is still correct (the walk did not finish, so nothing is assumed complete)
    let mut db = FontDb::new();
    assert!(db.resolve_postscript("Inter-Regular").exact);
    assert!(!db.resolve_postscript("Absent-Italic").exact);
}

#[test]
fn damaged_and_empty_font_data_register_nothing_and_do_not_panic() {
    assert_eq!(face_count(&[]), 0);
    assert_eq!(face_count(b"ttcf"), 0);
    assert_eq!(face_count(&[0xFF; 64]), 0);
    assert_eq!(face_count(INTER_REGULAR), 1);
    assert_eq!(face_count(&numeric_collection()), 2);
    let mut db = FontDb::new();
    let before = db.families();
    for junk in [Vec::new(), vec![0u8; 3], b"ttcf\0\x01\0\0\xff\xff\xff\xff".to_vec(), INTER_REGULAR[..200].to_vec()] {
        assert!(db.register_font_data(junk).is_empty());
    }
    assert_eq!(db.families(), before);
}

#[test]
fn weight_names_and_faux_style_names_follow_the_table_edges() {
    // every boundary of the weight -> name table, at / one below / one above, upright and italic
    let edges = [
        (150.0, "Thin"),
        (151.0, "ExtraLight"),
        (250.0, "ExtraLight"),
        (251.0, "Light"),
        (350.0, "Light"),
        (351.0, "Regular"),
        (450.0, "Regular"),
        (451.0, "Medium"),
        (550.0, "Medium"),
        (551.0, "SemiBold"),
        (650.0, "SemiBold"),
        (651.0, "Bold"),
        (750.0, "Bold"),
        (751.0, "ExtraBold"),
        (850.0, "ExtraBold"),
        (851.0, "Black"),
        (1.0, "Thin"),
        (1000.0, "Black"),
    ];
    for (w, name) in edges {
        assert_eq!(fallback_style(w, false), name, "weight {w}");
        let italic = if name == "Regular" { "Italic".to_string() } else { format!("{name} Italic") };
        assert_eq!(fallback_style(w, true), italic, "weight {w} italic");
    }
    assert_eq!(fallback_style(150.4, false), "Thin", "rounds before comparing");
    assert_eq!(fallback_style(150.6, false), "ExtraLight");
}

/// Branch order in the PostScript style guess: the longer word wins over the word it contains.
#[test]
fn postscript_style_words_are_classified_longest_first() {
    let weight = |ps: &str| guess_from_postscript(ps).weight;
    let cases = [
        ("Foo-Thin", 100),
        ("Foo-Hairline", 100),
        ("Foo-ExtraLight", 200),
        ("Foo-UltraLight", 200),
        ("Foo-Light", 300),
        ("Foo-Regular", 400),
        ("Foo", 400),
        ("Foo-Medium", 500),
        ("Foo-SemiBold", 600),
        ("Foo-DemiBold", 600),
        ("Foo-Demi", 600),
        ("Foo-Bold", 700),
        ("Foo-ExtraBold", 800),
        ("Foo-UltraBold", 800),
        ("Foo-Heavy", 800),
        ("Foo-Black", 900),
        ("Foo-BoldItalic", 700),
        ("Foo-SemiBoldItalic", 600),
        ("Foo-LightItalic", 300),
    ];
    for (ps, w) in cases {
        assert_eq!(weight(ps), w, "{ps}");
    }
    let italic = |ps: &str| guess_from_postscript(ps).italic;
    for yes in ["Foo-Italic", "Foo-BoldIt", "Foo-Oblique", "Foo-It"] {
        assert!(italic(yes), "{yes}");
    }
    for no in ["Foo-Regular", "Foo", "Foo-Bold", "Foo-SemiBold"] {
        assert!(!italic(no), "{no}");
    }
    // pins today's behaviour: any style word that merely ends in "it" reads as italic
    assert!(italic("Foo-Bit"), "a style ending in 'it' is taken as italic");
}

/// The recursive font-directory walk stops at depth 8 and does not follow a directory loop forever.
#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn font_directory_walk_is_depth_limited_and_survives_a_symlink_loop() {
    let root = lcc_testkit::TempDir::new("lcc-text-fontwalk");
    let mut dir = root.to_path_buf();
    for depth in 0..=10u32 {
        std::fs::write(dir.join(format!("d{depth}.ttf")), b"x").unwrap();
        dir = dir.join(format!("n{depth}"));
        std::fs::create_dir_all(&dir).unwrap();
    }
    std::os::unix::fs::symlink(root.path(), root.join("n0/loop")).unwrap();
    let mut files = Vec::new();
    collect_font_files(root.path(), 0, &mut files);
    let names: std::collections::BTreeSet<String> = files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.contains("d8.ttf"), "depth 8 is walked: {names:?}");
    assert!(!names.contains("d9.ttf") && !names.contains("d10.ttf"), "depth 9 is not: {names:?}");
    assert!(files.len() < 200, "the loop is cut off by the depth limit, got {}", files.len());
}

#[test]
#[ignore = "requires locally installed Yoon 500 fonts; no font files are distributed"]
fn installed_yoon_numeric_faces() {
    let mut db = FontDb::with_system_fonts();
    for family in ["Yoon YoonGothic500", "Yoon YoonMyungjo500"] {
        let faces = db.faces(family);
        for name in ["20", "30", "40", "50"] {
            let face = faces.iter().find(|f| f.style == name).expect("installed numeric face");
            let mut style = CharStyle {
                font_family: family.into(),
                font_style: name.into(),
                postscript_name: face.postscript_name.clone(),
                ..Default::default()
            };
            db.select_named_face(&mut style);
            assert_eq!(db.faces(&style.font_family)[0].postscript_name, face.postscript_name);
        }
    }
}
