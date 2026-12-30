use super::*;

fn job(printer: &str, pages: usize) -> Job {
    Job { printer: printer.into(), title: "test".into(), copies: 1, pages, paper_mm: [210.0, 297.0], output: None }
}

fn blank(w: usize, h: usize) -> PageImage {
    PageImage { rgba: vec![255; w * h * 4], width: w, height: h }
}

#[test]
fn hostile_jobs_are_errors_not_panics() {
    let cases = vec![
        job("", 1),
        job("p\0", 1),
        job(&"x".repeat(300), 1),
        job("p", 0),
        Job { paper_mm: [f32::NAN, 297.0], ..job("p", 1) },
        Job { paper_mm: [0.0, 297.0], ..job("p", 1) },
        Job { paper_mm: [f32::INFINITY, 1e9], ..job("p", 1) },
        Job { output: Some("a\0b".into()), ..job("p", 1) },
    ];
    for j in &cases {
        assert!(matches!(validate(j), Err(Error::Invalid(_))), "{j:?}");
        assert!(matches!(print(j, &mut |_| Ok(blank(2, 2)), &mut |_, _| true), Err(Error::Invalid(_))), "{j:?}");
    }
    let bad_pages = [
        PageImage { rgba: vec![0; 16], width: 0, height: 4 },
        PageImage { rgba: vec![0; 16], width: 5, height: 4 },
        PageImage { rgba: vec![], width: usize::MAX, height: usize::MAX },
        PageImage { rgba: vec![0; 3], width: 1, height: 1 },
    ];
    for p in &bad_pages {
        assert!(matches!(p.validate(), Err(Error::Invalid(_))), "{p:?}");
    }
    assert!(blank(3, 2).validate().is_ok());
}

#[test]
fn placement_fits_centres_and_rejects_empty_pages() {
    let p = placement([2480, 3508], [4960, 7016], [100, 120]).unwrap();
    assert_eq!(p, [-100, -120, 4960, 7016]);
    let [x, y, w, h] = placement([3000, 2000], [3000, 4000], [0, 0]).unwrap();
    assert_eq!((x, w), (0, 3000));
    assert!(y > 0 && y + h <= 4000 && (y - (4000 - y - h)).abs() <= 1);
    assert!(placement([0, 10], [10, 10], [0, 0]).is_none());
    assert!(placement([10, 10], [0, 10], [0, 0]).is_none());
    assert!(placement([10, 10], [-5, 10], [0, 0]).is_none());
}

#[test]
fn bands_are_bgr_padded_and_short_rasters_stay_white() {
    let px = [1u8, 2, 3, 255, 4, 5, 6, 255];
    let b = bgr_band(&px, 2, 0, 1);
    assert_eq!(b, vec![3, 2, 1, 6, 5, 4, 0xff, 0xff]);
    let b = bgr_band(&px, 2, 0, 3);
    assert_eq!(b.len(), 24);
    assert!(b.get(8..).unwrap().iter().all(|&v| v == 255));
    assert!(bgr_band(&[], 3, 5, 2).is_empty());
}

#[test]
fn printers_list_or_report_unsupported() {
    match printers() {
        Ok(list) => {
            assert!(list.iter().all(|p| !p.name.is_empty()));
            assert!(list.iter().skip(1).all(|p| !p.default));
        }
        Err(e) => assert!(!AVAILABLE && e == Error::Unsupported, "{e}"),
    }
}

#[test]
fn printing_to_microsoft_print_to_pdf_writes_a_pdf() {
    const NAME: &str = "Microsoft Print to PDF";
    let has = printers().map(|l| l.iter().any(|p| p.name == NAME)).unwrap_or(false);
    if !has {
        lcc_testkit::skip!(System, "no {NAME} printer");
        return;
    }
    let dir = std::env::temp_dir().join(format!("winspool-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.pdf");
    let _ = std::fs::remove_file(&path);
    let (w, h) = (620, 877); // A4 at 75 dpi
    let mut j = job(NAME, 2);
    j.output = Some(path.clone());
    let mut asked = Vec::new();
    let mut seen = Vec::new();
    let r = print(
        &j,
        &mut |i| {
            asked.push(i);
            let mut p = blank(w, h);
            for (k, px) in p.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if (k % w) < w / 2 && i == 0 {
                    *px = [200, 30, 30, 255];
                }
            }
            Ok(p)
        },
        &mut |i, n| {
            seen.push((i, n));
            true
        },
    )
    .unwrap();
    assert_eq!(r.pages, 2);
    assert_eq!(asked, vec![0, 1]);
    assert_eq!(seen, vec![(0, 2), (1, 2)]);
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"%PDF"), "not a PDF");
    assert_eq!(print(&j, &mut |_| Ok(blank(w, h)), &mut |_, _| false), Err(Error::Cancelled));
    assert!(matches!(print(&j, &mut |_| Err("no photo".into()), &mut |_, _| true), Err(Error::Render(_))));
    let bad = PageImage { rgba: vec![0; 8], width: w, height: h };
    assert!(matches!(print(&j, &mut |_| Ok(bad.clone()), &mut |_, _| true), Err(Error::Invalid(_))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_printer_is_a_system_error() {
    let r = print(&job("no such printer 7f3a", 1), &mut |_| Ok(blank(2, 2)), &mut |_, _| true);
    if AVAILABLE {
        assert!(matches!(r, Err(Error::System(_))), "{r:?}");
    } else {
        assert_eq!(r, Err(Error::Unsupported));
    }
}

/// Every band of a page shows its own rows: the second band of a tall page is not the first one again, and each
/// width pads its rows to four bytes.
#[test]
fn a_later_band_holds_its_own_rows_and_every_width_is_padded() {
    for (width, stride) in [(1usize, 4usize), (2, 8), (3, 12), (4, 12), (5, 16)] {
        // row r is all (r, r + 1, r + 2)
        let rgba: Vec<u8> = (0..6u8).flat_map(|r| (0..width).flat_map(move |_| [r * 10, r * 10 + 1, r * 10 + 2, 255])).collect();
        let b = bgr_band(&rgba, width, 2, 5);
        assert_eq!(b.len(), stride * 3, "width {width}");
        for (row, line) in b.chunks(stride).enumerate() {
            let r = (row as u8 + 2) * 10;
            let (pixels, padding) = line.split_at(width * 3);
            assert!(pixels.chunks(3).all(|p| p == [r + 2, r + 1, r]), "width {width} row {row}: {line:?}");
            assert!(padding.iter().all(|&v| v == 255), "width {width}: {line:?}");
        }
    }
    // a raster that ends part way through a row gives that row nothing, not a shifted one
    let b = bgr_band(&[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255], 2, 0, 2);
    assert_eq!(b, [3, 2, 1, 6, 5, 4, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255]);
}

#[test]
fn job_limits_are_pinned_at_their_edges() {
    let paper = |w: f32, h: f32| validate(&Job { paper_mm: [w, h], ..job("p", 1) }).is_ok();
    assert!(!paper(9.99, 100.0) && paper(10.0, 100.0) && paper(10.01, 100.0));
    assert!(!paper(100.0, 9.99) && paper(100.0, 10.0));
    assert!(paper(2999.99, 100.0) && paper(3000.0, 100.0) && !paper(3000.01, 100.0));
    assert!(!paper(100.0, 3000.01) && paper(100.0, 3000.0));
    // a printer name is at most 255 UTF-16 units; an emoji is two of them
    assert!(validate(&job(&"x".repeat(255), 1)).is_ok());
    assert!(validate(&job(&"x".repeat(256), 1)).is_err());
    assert!(validate(&job(&format!("{}\u{1F5A8}", "x".repeat(253)), 1)).is_ok());
    assert!(validate(&job(&format!("{}\u{1F5A8}", "x".repeat(254)), 1)).is_err());
    assert!(validate(&job("  ", 1)).is_err(), "a name of spaces names no printer");
    assert!(validate(&Job { title: "a\0b".into(), ..job("p", 1) }).is_err(), "a NUL in the title");
    // copies are not refused here: they are held to the limit where the driver is asked
    assert!(validate(&Job { copies: 0, ..job("p", 1) }).is_ok() && validate(&Job { copies: u32::MAX, ..job("p", 1) }).is_ok());
}

#[test]
fn page_images_are_capped_on_each_side() {
    let page = |width: usize, height: usize| PageImage { rgba: vec![0; width * height * 4], width, height }.validate().is_ok();
    assert!(page(MAX_SIDE - 1, 1) && page(MAX_SIDE, 1) && !page(MAX_SIDE + 1, 1));
    assert!(page(1, MAX_SIDE) && !page(1, MAX_SIDE + 1));
    let short = PageImage { rgba: vec![0; MAX_SIDE * 4 - 1], width: MAX_SIDE, height: 1 };
    assert!(short.validate().is_err(), "a byte short at the largest width");
}

#[test]
fn placement_rounding_offsets_and_overflow() {
    // a page that rounds to nothing on one side is not placed
    assert_eq!(placement([200, 1], [100, 100], [0, 0]).map(|p| p[3]), Some(1), "half a pixel rounds up");
    assert_eq!(placement([201, 1], [100, 100], [0, 0]), None);
    assert_eq!(placement([1, 201], [100, 100], [0, 0]), None);
    // an odd margin rounds away from the left edge
    assert_eq!(placement([100, 100], [101, 100], [0, 0]), Some([1, 0, 100, 100]));
    assert_eq!(placement([100, 100], [100, 100], [-5, -7]), Some([5, 7, 100, 100]));
    // numbers GDI's arithmetic can't hold are refused
    let big = i32::MAX / 2;
    assert!(placement([1, 1], [big - 1, big - 1], [0, 0]).is_some());
    assert_eq!(placement([1, 1], [i32::MAX, i32::MAX], [0, 0]), None);
    assert_eq!(placement([1, 1], [100, 100], [i32::MIN, 0]), None);
}

#[test]
fn the_paper_asked_of_a_driver() {
    let a4 = PaperRequest { landscape: false, width: 2100, length: 2970 };
    assert_eq!(paper_request([210.0, 297.0]), a4);
    assert_eq!(paper_request([297.0, 210.0]), PaperRequest { landscape: true, ..a4 }, "the sheet is fed the same way");
    assert!(!paper_request([100.0, 100.0]).landscape, "a square page is portrait");
    assert!(paper_request([100.1, 100.0]).landscape);
    // tenths of a millimetre in 16 bits
    assert_eq!(paper_request([3000.0, 3276.7]).length, i16::MAX);
    assert_eq!(paper_request([10.0, 4000.0]), PaperRequest { landscape: false, width: 100, length: i16::MAX });
    assert_eq!(paper_request([f32::NAN, 0.0]).width, 1);
}

#[test]
fn what_the_driver_changed_is_said() {
    let holds = |copies, landscape| DriverHolds { copies, landscape };
    assert_eq!(driver_answer(3, false, holds(Some(3), Some(false))), (3, vec![]));
    assert_eq!(driver_answer(1, false, holds(None, None)), (1, vec![]), "one copy needs no answer");
    for (got, made) in [(Some(1), 1), (None, 1), (Some(0), 1), (Some(2), 2), (Some(4), 4)] {
        let (copies, said) = driver_answer(3, false, holds(got, Some(false)));
        assert_eq!((copies, said.len()), (made, 1), "{got:?}");
        assert!(said[0].contains(&format!("{made} of the 3 copies")), "{said:?}");
    }
    // the copies asked are the held-to-the-limit ones
    assert_eq!(driver_answer(5000, false, holds(Some(999), None)), (999, vec![]));
    let (_, said) = driver_answer(1, true, holds(None, Some(false)));
    assert!(said.len() == 1 && said[0].contains("landscape"), "{said:?}");
    let (_, said) = driver_answer(1, false, holds(None, Some(true)));
    assert!(said.len() == 1 && said[0].contains("portrait"), "{said:?}");
}

#[test]
fn a_paper_other_than_the_layouts_is_said() {
    let a4 = [210.0, 297.0];
    // 600 ppi: 210 mm is 4961 px, 297 mm is 7016 px; 3 mm is about 71 px
    let at = |w: i32, h: i32| paper_warning(a4, [1984, 2806], [w, h], [600, 600]);
    assert_eq!(at(4961, 7016), None);
    assert_eq!(at(4961 + 70, 7016), None, "within the tolerance");
    assert!(at(4961 + 73, 7016).is_some() && at(4961 - 73, 7016).is_some());
    assert!(at(4961, 7016 + 73).is_some() && at(4961, 7016 - 73).is_some());
    // Letter for A4 is the same shape to within 10 percent but is another paper
    let letter = at(5100, 6600).unwrap();
    assert!(letter.contains("216 x 279 mm") && letter.contains("210 x 297 mm"), "{letter}");
    // no resolution reported: the shapes are compared
    let shapes = |w: i32| paper_warning(a4, [1000, 1000], [w, 1000], [0, 600]);
    assert!(shapes(1000).is_none() && shapes(1019).is_none());
    assert!(shapes(1021).is_some() && shapes(979).is_some());
    assert_eq!(paper_warning(a4, [10, 10], [0, 100], [600, 600]), None, "no page size to compare");
}

#[test]
fn bands_cover_a_page_without_gaps() {
    let rows = |h: usize| bands(h).collect::<Vec<_>>();
    assert_eq!(rows(0), []);
    assert_eq!(rows(1), [(0, 1)]);
    assert_eq!(rows(BAND_ROWS), [(0, BAND_ROWS)]);
    assert_eq!(rows(BAND_ROWS + 1), [(0, BAND_ROWS), (BAND_ROWS, BAND_ROWS + 1)]);
    assert_eq!(rows(2 * BAND_ROWS), [(0, BAND_ROWS), (BAND_ROWS, 2 * BAND_ROWS)]);
    // destinations meet, at a scale that does not come out in whole pixels
    let dests: Vec<(i32, i32)> = bands(1000).map(|(a, b)| band_dest(-7, a, b, 1.3)).collect();
    assert_eq!(dests.first().map(|d| d.0), Some(-7));
    assert!(dests.windows(2).all(|d| d[0].0 + d[0].1 == d[1].0), "{dests:?}");
    assert_eq!(dests.last().map(|d| d.0 + d.1), Some(-7 + 1300));
    assert_eq!(band_dest(5, 0, 1, 0.001), (5, 1), "never less than a pixel");
}

#[test]
fn a_band_the_driver_did_not_draw_is_a_failure() {
    assert!(blit_failed(0) && blit_failed(-1));
    assert!(!blit_failed(1) && !blit_failed(256) && !blit_failed(-256));
}

/// A spooler that can't be asked is an error, not an empty list of printers.
#[test]
fn a_failed_printer_listing_is_not_an_empty_one() {
    assert_eq!(enum_size(false, Some(122), 640), Ok(Some(640)), "too small a buffer is how the size is asked");
    assert_eq!(enum_size(true, None, 0), Ok(None), "no printers");
    for error in [Some(5), Some(1722), Some(0), None] {
        assert!(matches!(enum_size(false, error, 0), Err(Error::System(_))), "{error:?}");
    }
    let max = MAX_PRINTER_LIST_BYTES;
    assert!(enum_size(false, Some(122), max).is_ok());
    assert!(enum_size(false, Some(122), max + 1).is_err());
}
