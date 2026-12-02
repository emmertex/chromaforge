use super::read::{black_grid, pattern};
use super::*;

#[test]
fn hostile_bytes_are_errors_not_panics() {
    let mut tiff_le = b"II*\0\x08\0\0\0".to_vec();
    tiff_le.extend([0xff; 64]);
    let mut many_entries = b"MM\0*\0\0\0\x08\xff\xff".to_vec();
    many_entries.extend([0x01; 200]);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("one byte", vec![0]),
        ("text", b"not a raw file at all".to_vec()),
        ("tiff header, garbage IFD", tiff_le),
        ("tiff, huge entry count", many_entries),
        ("cr3-ish box", b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec()),
        ("fuji-ish", b"FUJIFILMCCD-RAW 0201FF383501".iter().copied().chain([0xff; 256]).collect()),
        ("noise", (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()),
    ];
    for (what, bytes) in cases {
        assert!(decode(&bytes).is_err(), "{what}: decoded");
    }
}

#[test]
fn black_grid_moves_to_the_image_area() {
    let r = |n| rawler::formats::tiff::Rational::new(n, 1);
    let b = rawler::rawimage::BlackLevel { levels: vec![r(10), r(20), r(30), r(40)], cpp: 1, width: 2, height: 2 };
    assert_eq!(black_grid(&b, 0, 0).unwrap().values, vec![10.0, 20.0, 30.0, 40.0]);
    // an image area starting one column and one row in starts at the data's (1, 1) sample
    assert_eq!(black_grid(&b, 1, 1).unwrap().values, vec![40.0, 30.0, 20.0, 10.0]);
    assert_eq!(black_grid(&b, 3, 0).unwrap().values, vec![20.0, 10.0, 40.0, 30.0]);
    let one = rawler::rawimage::BlackLevel { levels: vec![r(512)], cpp: 1, width: 1, height: 1 };
    assert_eq!(black_grid(&one, 7, 3).unwrap(), BlackGrid { rows: 1, cols: 1, values: vec![512.0] });
}

#[test]
fn hostile_black_levels_are_refused() {
    let r = |n, d| rawler::formats::tiff::Rational { n, d };
    let zero_den = rawler::rawimage::BlackLevel { levels: vec![r(1, 0)], cpp: 1, width: 1, height: 1 };
    assert!(black_grid(&zero_den, 0, 0).is_err());
    let wrong_count = rawler::rawimage::BlackLevel { levels: vec![r(1, 1); 3], cpp: 1, width: 2, height: 2 };
    assert!(black_grid(&wrong_count, 0, 0).is_err());
    let zero_dim = rawler::rawimage::BlackLevel { levels: vec![r(1, 1); 4], cpp: 1, width: 0, height: 4 };
    assert!(black_grid(&zero_dim, 0, 0).is_err());
    let rgb = rawler::rawimage::BlackLevel { levels: vec![r(1, 1); 12], cpp: 3, width: 2, height: 2 };
    assert!(black_grid(&rgb, 0, 0).is_err());
}

#[test]
fn patterns_are_rgb_only() {
    let p = pattern(&rawler::CFA::new("RGGB")).unwrap();
    assert_eq!(p, Pattern { width: 2, height: 2, colors: vec![0, 1, 1, 2] });
    let x = pattern(&rawler::CFA::new(&"RGBGBR".repeat(6))).unwrap();
    assert_eq!((x.width, x.height, x.colors.len()), (6, 6, 36));
    assert!(pattern(&rawler::CFA::new("RGBE")).is_err(), "four colours");
    assert!(pattern(&rawler::CFA::new("")).is_err(), "no pattern");
}

#[test]
fn multipliers_and_matrices_are_checked() {
    assert_eq!(as_shot([2.0, 1.0, 1.5, f32::NAN]), Some([2.0, 1.0, 1.5]));
    assert_eq!(as_shot([4.0, 2.0, 3.0, 2.0]), Some([2.0, 1.0, 1.5]));
    assert_eq!(as_shot([f32::NAN; 4]), None);
    assert_eq!(as_shot([1.0, 0.0, 1.0, 0.0]), None);
    assert!(matrix3(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]).is_some());
    assert!(matrix3(&[0.0; 9]).is_none());
    assert!(matrix3(&[1.0; 12]).is_none());
    assert!(matrix3(&[f32::INFINITY; 9]).is_none());
    assert_eq!(bits_for(4095.0), 12);
    assert_eq!(bits_for(16383.0), 14);
    assert_eq!(bits_for(65535.0), 16);
}
