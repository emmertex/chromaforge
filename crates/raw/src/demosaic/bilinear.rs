//! Bilinear demosaicing for any CFA pattern: each missing colour is the mean of the same-colour samples in the
//! 3×3 neighbourhood (5×5 when the 3×3 has none, as happens in some non-Bayer layouts).

use super::Mosaic;
use crate::Rgb32f;
use lcc_raster::par_rows;

/// Offsets (dx, dy) of same-colour neighbours for each pattern position and colour.
pub(crate) fn neighbour_table(m: &Mosaic) -> Vec<[Vec<(isize, isize)>; 3]> {
    let cfa = m.cfa;
    let mut table = Vec::with_capacity(cfa.width * cfa.height);
    for py in 0..cfa.height {
        for px in 0..cfa.width {
            let mut per: [Vec<(isize, isize)>; 3] = Default::default();
            for (c, list) in per.iter_mut().enumerate() {
                // (the 3 × 3 window, or the 5 × 5 one when it has none; scan order, the position itself included when it is
                // of colour `c`: NOT `cfa_offsets::same_colour_offsets`, which takes the position's own colour only, leaves
                // it out and sorts by distance and caps the list: the sums here run in scan order, as the border path's do)
                for r in [1usize, 2] {
                    *list = crate::cfa_offsets::colour_offsets(cfa, px, py, c as u8, r, true);
                    if !list.is_empty() {
                        break;
                    }
                }
            }
            table.push(per);
        }
    }
    table
}

pub(crate) fn bilinear(m: &Mosaic) -> Rgb32f {
    let (w, h) = (m.w, m.h);
    let table = neighbour_table(m);
    let cfa = m.cfa;
    let mut out = Rgb32f::new(w, h);
    par_rows(&mut out.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let own = cfa.color_at(x, y) as usize;
            let interior = x >= 2 && y >= 2 && x + 2 < w && y + 2 < h;
            let entry = &table[(y % cfa.height) * cfa.width + (x % cfa.width)];
            for c in 0..3 {
                if c == own {
                    px[c] = m.data[y * w + x];
                    continue;
                }
                let (mut s, mut n) = (0.0f32, 0u32);
                if interior {
                    for &(dx, dy) in &entry[c] {
                        s += m.data[(y as isize + dy) as usize * w + (x as isize + dx) as usize];
                        n += 1;
                    }
                } else {
                    for r in [1isize, 2] {
                        for dy in -r..=r {
                            for dx in -r..=r {
                                let (nx, ny) = (x as isize + dx, y as isize + dy);
                                if m.color(nx, ny) as usize == c {
                                    s += m.get(nx, ny);
                                    n += 1;
                                }
                            }
                        }
                        if n > 0 {
                            break;
                        }
                    }
                }
                px[c] = if n > 0 { s / n as f32 } else { m.data[y * w + x] };
            }
        }
    });
    out
}
