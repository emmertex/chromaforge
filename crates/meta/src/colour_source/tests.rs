use super::*;

/// A v2 ICC profile with only a `desc` tag.
fn icc_v2(name: &str) -> Vec<u8> {
    let mut text = name.as_bytes().to_vec();
    text.push(0);
    let mut tag = b"desc\0\0\0\0".to_vec();
    tag.extend((text.len() as u32).to_be_bytes());
    tag.extend(&text);
    let mut p = vec![0u8; 128];
    p[36..40].copy_from_slice(b"acsp");
    p.extend(1u32.to_be_bytes());
    p.extend(b"desc");
    p.extend(144u32.to_be_bytes());
    p.extend((tag.len() as u32).to_be_bytes());
    p.extend(tag);
    p
}

/// A v4 ICC profile whose `desc` is a multi-localized string.
fn icc_v4(name: &str) -> Vec<u8> {
    let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut tag = b"mluc\0\0\0\0".to_vec();
    tag.extend(1u32.to_be_bytes());
    tag.extend(12u32.to_be_bytes());
    tag.extend(b"enUS");
    tag.extend((units.len() as u32).to_be_bytes());
    tag.extend(28u32.to_be_bytes());
    tag.extend(&units);
    let mut p = vec![0u8; 128];
    p[36..40].copy_from_slice(b"acsp");
    p.extend(1u32.to_be_bytes());
    p.extend(b"desc");
    p.extend(144u32.to_be_bytes());
    p.extend((tag.len() as u32).to_be_bytes());
    p.extend(tag);
    p
}

fn jpeg(precision: u8, comps: u8, icc: Option<&[u8]>) -> Vec<u8> {
    let mut f = vec![0xff, 0xd8];
    if let Some(icc) = icc {
        let mut seg = b"ICC_PROFILE\0\x01\x01".to_vec();
        seg.extend(icc);
        f.extend([0xff, 0xe2]);
        f.extend(((seg.len() + 2) as u16).to_be_bytes());
        f.extend(seg);
    }
    f.extend([0xff, 0xc0, 0, 8 + 3 * comps as u16 as u8, precision, 0, 8, 0, 8, comps]);
    f.extend(std::iter::repeat_n(1u8, 3 * comps as usize));
    f.extend([0xff, 0xda, 0, 2, 0xff, 0xd9]);
    f
}

fn png(depth: u8, colour: u8, middle: &[u8]) -> Vec<u8> {
    let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
    f.extend(13u32.to_be_bytes());
    f.extend(b"IHDR");
    f.extend(8u32.to_be_bytes());
    f.extend(8u32.to_be_bytes());
    f.extend([depth, colour, 0, 0, 0]);
    f.extend([0; 4]);
    f.extend(middle);
    f.extend(0u32.to_be_bytes());
    f.extend(b"IDAT");
    f.extend([0; 4]);
    f
}

fn tiff(bits: &[u16], photometric: u16, icc: Option<&[u8]>) -> Vec<u8> {
    // little-endian, one IFD at 8: width, length, bits per sample, photometric, optional ICC
    let n = 4 + usize::from(icc.is_some());
    let data_at = 8 + 2 + 12 * n + 4;
    let mut ifd = Vec::new();
    let mut entry = |tag: u16, ty: u16, count: u32, value: u32| {
        ifd.extend(tag.to_le_bytes());
        ifd.extend(ty.to_le_bytes());
        ifd.extend(count.to_le_bytes());
        ifd.extend(value.to_le_bytes());
    };
    entry(256, 4, 1, 8);
    entry(257, 4, 1, 8);
    let bits_len = bits.len() * 2;
    if bits.len() == 1 {
        entry(258, 3, 1, u32::from(bits[0]));
    } else {
        entry(258, 3, bits.len() as u32, data_at as u32);
    }
    entry(262, 3, 1, u32::from(photometric));
    if let Some(icc) = icc {
        entry(34675, 7, icc.len() as u32, (data_at + bits_len) as u32);
    }
    let mut f = b"II*\0".to_vec();
    f.extend(8u32.to_le_bytes());
    f.extend((n as u16).to_le_bytes());
    f.extend(ifd);
    f.extend(0u32.to_le_bytes());
    f.extend(bits.iter().flat_map(|b| b.to_le_bytes()).take(if bits.len() == 1 { 0 } else { usize::MAX }));
    if let Some(icc) = icc {
        f.extend(icc);
    }
    f
}

fn colour(f: &[u8]) -> (u8, ColourModel, String) {
    let c = read(f).expect("a known format");
    assert_eq!(c.version, READER_VERSION);
    (c.bits, c.model, c.profile)
}

#[test]
fn icc_names_come_from_both_description_forms() {
    assert_eq!(icc_description(&icc_v2("sRGB IEC61966-2.1")).as_deref(), Some("sRGB IEC61966-2.1"));
    assert_eq!(icc_description(&icc_v4("Display P3")).as_deref(), Some("Display P3"));
    assert_eq!(icc_description(b"not a profile"), None);
    assert_eq!(icc_description(&[]), None);
}

#[test]
fn a_jpeg_gives_its_precision_components_and_profile() {
    assert_eq!(colour(&jpeg(8, 3, None)), (8, ColourModel::Rgb, String::new()));
    assert_eq!(colour(&jpeg(8, 1, None)).1, ColourModel::Gray);
    assert_eq!(colour(&jpeg(8, 4, None)).1, ColourModel::Cmyk);
    assert_eq!(colour(&jpeg(12, 3, Some(&icc_v2("Adobe RGB (1998)")))), (12, ColourModel::Rgb, "Adobe RGB (1998)".into()));
}

#[test]
fn a_png_gives_its_depth_model_and_the_srgb_chunk() {
    assert_eq!(colour(&png(16, 2, &[])), (16, ColourModel::Rgb, String::new()));
    assert_eq!(colour(&png(8, 0, &[])).1, ColourModel::Gray);
    assert_eq!(colour(&png(2, 3, &[])).0, 8, "a palette's entries are 8-bit colours");
    let mut srgb = 1u32.to_be_bytes().to_vec();
    srgb.extend(b"sRGB\0\0\0\0\0");
    assert_eq!(colour(&png(8, 6, &srgb)).2, "sRGB IEC61966-2.1");
}

#[test]
fn a_tiff_gives_its_bits_photometric_and_profile() {
    assert_eq!(colour(&tiff(&[16], 2, None)), (16, ColourModel::Rgb, String::new()));
    assert_eq!(colour(&tiff(&[8, 8, 8], 2, Some(&icc_v2("Display P3")))), (8, ColourModel::Rgb, "Display P3".into()));
    assert_eq!(colour(&tiff(&[8], 1, None)).1, ColourModel::Gray);
    assert_eq!(colour(&tiff(&[8, 8, 8, 8], 5, None)).1, ColourModel::Cmyk);
    assert_eq!(colour(&tiff(&[16], 32803, None)).1, ColourModel::Raw);
}

#[test]
fn photometric_numbers_map_as_lightroom_stores_them() {
    for (n, m) in [
        (2, ColourModel::Rgb),
        (32803, ColourModel::Raw),
        (1, ColourModel::Gray),
        (5, ColourModel::Cmyk),
        (8, ColourModel::Lab),
        (99, ColourModel::Other),
    ] {
        assert_eq!(ColourModel::from_photometric(n), m, "{n}");
    }
}

/// An EXR header with one half-float channel per name (the layout `exr` reads: attributes, then an empty name).
fn exr_file(names: &[&str]) -> Vec<u8> {
    let mut exr = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
    let mut chans = Vec::new();
    for name in names {
        chans.extend(name.as_bytes());
        chans.push(0);
        chans.extend(1u32.to_le_bytes());
        chans.extend([0; 4]);
        chans.extend(1u32.to_le_bytes());
        chans.extend(1u32.to_le_bytes());
    }
    chans.push(0);
    exr.extend(b"channels\0chlist\0");
    exr.extend((chans.len() as u32).to_le_bytes());
    exr.extend(chans);
    exr.push(0);
    exr
}

#[test]
fn the_other_containers_are_read() {
    let mut psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
    psd.extend([0, 0, 0, 8, 0, 0, 0, 8, 0, 16, 0, 9]);
    psd.extend(0u32.to_be_bytes());
    let icc = icc_v2("ProPhoto RGB");
    let mut res = b"8BIM\x04\x0f\0\0".to_vec();
    res.extend((icc.len() as u32).to_be_bytes());
    res.extend(&icc);
    psd.extend((res.len() as u32).to_be_bytes());
    psd.extend(res);
    assert_eq!(colour(&psd), (16, ColourModel::Lab, "ProPhoto RGB".into()));
    assert_eq!(colour(b"GIF89a....").0, 8);
    assert_eq!(colour(b"BM......").1, ColourModel::Rgb);
    let exr = exr_file(&["B", "G", "R"]);
    assert_eq!(colour(&exr), (16, ColourModel::Rgb, String::new()));
}

fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut b = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend(kind);
    b.extend(payload);
    b
}

#[test]
fn a_heif_gives_pixi_and_a_colr_profile() {
    let mut pixi = vec![0, 0, 0, 0, 3, 10, 10, 10];
    let mut colr = b"prof".to_vec();
    colr.extend(icc_v4("Rec2020"));
    let mut ipco = boxed(b"pixi", &pixi);
    ipco.extend(boxed(b"colr", &colr));
    let iprp = boxed(b"iprp", &boxed(b"ipco", &ipco));
    let mut meta = vec![0; 4];
    meta.extend(iprp);
    let mut file = boxed(b"ftyp", b"heic\0\0\0\0heic");
    file.extend(boxed(b"meta", &meta));
    assert_eq!(colour(&file), (10, ColourModel::Rgb, "Rec2020".into()));
    pixi[4] = 1;
    let ipco = boxed(b"pixi", &pixi);
    let mut meta = vec![0; 4];
    meta.extend(boxed(b"iprp", &boxed(b"ipco", &ipco)));
    let mut file = boxed(b"ftyp", b"avif\0\0\0\0avif");
    file.extend(boxed(b"meta", &meta));
    assert_eq!(colour(&file).1, ColourModel::Gray);
}

/// `ipco` holds every item's properties; `ipma` says which are the primary item's.
#[test]
fn a_heif_is_described_by_its_primary_items_properties() {
    let pixi = |d: &[u8]| boxed(b"pixi", &[&[0, 0, 0, 0, d.len() as u8], d].concat());
    let colr = |name: &str| boxed(b"colr", &[b"prof".to_vec(), icc_v4(name)].concat());
    // properties 1 and 2 are a grey thumbnail's (item 1), 3 and 4 the photo's (item 2)
    let ipco = boxed(b"ipco", &[pixi(&[8]), colr("Thumbnail"), pixi(&[10, 10, 10]), colr("Photo")].concat());
    let ipma = boxed(b"ipma", &[0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 2, 1, 2, 0, 2, 2, 0x83, 4]);
    let file = |pitm: u8| {
        let mut meta = vec![0; 4];
        meta.extend(boxed(b"pitm", &[0, 0, 0, 0, 0, pitm]));
        meta.extend(boxed(b"iprp", &[ipco.clone(), ipma.clone()].concat()));
        [boxed(b"ftyp", b"heic\0\0\0\0heic"), boxed(b"meta", &meta)].concat()
    };
    assert_eq!(colour(&file(2)), (10, ColourModel::Rgb, "Photo".into()));
    assert_eq!(colour(&file(1)), (8, ColourModel::Gray, "Thumbnail".into()));
    // a primary item with nothing associated falls back to the file's first properties
    assert_eq!(colour(&file(9)), (8, ColourModel::Gray, "Thumbnail".into()));
    for end in 0..file(2).len() {
        let _ = read(&file(2)[..end]);
    }
}

/// A file cut short keeps what its header said, and luminance/chroma EXR is a colour picture.
#[test]
fn a_cut_short_psd_and_a_chroma_exr_are_still_described() {
    let psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03\0\0\0\x08\0\0\0\x08\0\x10\0\x04";
    assert_eq!(colour(psd), (16, ColourModel::Cmyk, String::new()));
    let mut exr = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
    let mut list = Vec::new();
    for name in ["BY", "RY", "Y"] {
        list.extend(name.bytes());
        list.extend([0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    }
    list.push(0);
    exr.extend(b"channels\0chlist\0");
    exr.extend((list.len() as u32).to_le_bytes());
    exr.extend(list);
    exr.push(0);
    assert_eq!(colour(&exr), (16, ColourModel::Rgb, String::new()));
}

#[test]
fn unknown_data_is_none_and_no_prefix_of_any_file_panics() {
    assert_eq!(read(b""), None);
    assert_eq!(read(b"hello, world"), None);
    let files = [
        jpeg(8, 3, Some(&icc_v2("x"))),
        png(8, 2, &[]),
        tiff(&[8, 8, 8], 2, Some(&icc_v4("y"))),
        b"8BPS\0\x01\0\0\0\0\0\0\0\x03\0\0\0\x08\0\0\0\x08\0\x08\0\x03\0\0\0\0\0\0\0\0".to_vec(),
        boxed(b"ftyp", b"heic\0\0\0\0heic"),
    ];
    for f in &files {
        for n in 0..=f.len() {
            let _ = read(f.get(..n).unwrap_or_default());
        }
        // and with every byte damaged in turn
        for i in 0..f.len() {
            let mut g = f.clone();
            if let Some(b) = g.get_mut(i) {
                *b = b.wrapping_add(0x7f);
            }
            let _ = read(&g);
        }
    }
    // sizes that overflow
    let mut hostile = boxed(b"ftyp", b"heic\0\0\0\0heic");
    hostile.extend([0xff, 0xff, 0xff, 0xff, b'm', b'e', b't', b'a']);
    let _ = read(&hostile);
    let mut p = icc_v2("z");
    p[128..132].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(icc_description(&p).as_deref(), Some("z"), "a huge tag count is cut to what the table holds");
    p[136..140].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(icc_description(&p), None, "a tag outside the profile");
}

/// Counts and sizes a file states that its bytes can't back: an EXR attribute or channel list longer than the file,
/// more channels than any header has, a TIFF whose bits-per-sample or ICC count is the largest a 32-bit field holds,
/// whose offsets point past the end, or whose IFD claims every entry a 16-bit count can. Each is cut short to what the
/// bytes hold (nothing read, or a smaller answer), never followed, and never panics.
#[test]
fn counts_and_sizes_larger_than_the_file_are_not_followed() {
    // EXR: every prefix and every damaged byte, then sizes written over the channel list's length
    let exr = exr_file(&["B", "G", "R"]);
    for n in 0..=exr.len() {
        let _ = read(exr.get(..n).unwrap_or_default());
    }
    for i in 0..exr.len() {
        for fill in [0x00, 0x7f, 0xff] {
            let mut g = exr.clone();
            if let Some(b) = g.get_mut(i) {
                *b = fill;
            }
            let _ = read(&g);
        }
    }
    let size_at = exr.windows(7).position(|w| w == b"chlist\0").map_or(0, |i| i + 7);
    for size in [u32::MAX, i32::MAX as u32, exr.len() as u32 + 1, 0] {
        let mut g = exr.clone();
        if let Some(dst) = g.get_mut(size_at..size_at + 4) {
            dst.copy_from_slice(&size.to_le_bytes());
        }
        let _ = read(&g);
    }
    assert_eq!(read(exr_file(&["R"]).get(..20).unwrap_or_default()), None, "a header cut inside its attributes says nothing");
    let many: Vec<&str> = std::iter::repeat_n("R", 5000).collect();
    let c = read(&exr_file(&many)).expect("a channel list longer than any header's is cut, not refused");
    assert_eq!((c.bits, c.model), (16, ColourModel::Rgb));

    // TIFF: the three-sample file with each count and offset made as large as its field allows
    let base = tiff(&[8, 8, 8], 2, Some(&icc_v2("p")));
    let entries = u16::from_le_bytes([base[8], base[9]]) as usize;
    for e in 0..entries {
        let at = 10 + 12 * e;
        for count in [u32::MAX, 0x0100_0000, 0] {
            let mut g = base.clone();
            g[at + 4..at + 8].copy_from_slice(&count.to_le_bytes());
            let _ = read(&g);
        }
        for offset in [u32::MAX, base.len() as u32, 0] {
            let mut g = base.clone();
            g[at + 8..at + 12].copy_from_slice(&offset.to_le_bytes());
            let _ = read(&g);
        }
    }
    let mut g = base.clone();
    g[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
    let _ = read(&g);
    let mut g = base.clone();
    g[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let _ = read(&g);
    // an ICC count past the end of the file gives no profile name, not the bytes that happen to follow
    let icc_entry = 10 + 12 * (entries - 1);
    let mut g = base.clone();
    g[icc_entry + 4..icc_entry + 8].copy_from_slice(&u32::MAX.to_le_bytes());
    if let Some(c) = read(&g) {
        assert_eq!(c.profile, "", "a profile that runs past the file is not read");
    }
}
