//! Picture packages: photo cells of fixed sizes (e.g. one 5×7 and four 2.5×3.5) laid out
//! automatically over as many pages as needed.
//!
//! Sources: "next-fit decreasing height" shelf packing (textbook strip-packing heuristic), own
//! design for the rotation and page-break rules.

use crate::{Cell, LayoutError, Page, PageLayout, Rect, Result, Size};

/// Lays `items` out on pages of `page`'s content area, `gap` points apart. Items are placed
/// tallest first on shelves; an item that doesn't fit as given is turned 90° when that fits.
/// Returns one rectangle list per page, each rectangle tagged with its item index.
pub fn auto_layout(page: &Page, items: &[Size], gap: f32) -> Result<Vec<Vec<(usize, Rect)>>> {
    if items.len() > crate::MAX_CELLS {
        return Err(LayoutError::Invalid(format!("more than {} package cells", crate::MAX_CELLS)));
    }
    if !(gap.is_finite() && gap >= 0.0) {
        return Err(LayoutError::Invalid("package gap must be non-negative".into()));
    }
    let area = page.content();
    let fits = |s: Size| s.w <= area.w + 1e-3 && s.h <= area.h + 1e-3;
    let mut sized = Vec::with_capacity(items.len());
    for (i, s) in items.iter().enumerate() {
        if !(s.w.is_finite() && s.h.is_finite() && s.w > 0.0 && s.h > 0.0) {
            return Err(LayoutError::Invalid(format!("package cell {i} has an invalid size")));
        }
        let s = if fits(*s) {
            *s
        } else if fits(Size::new(s.h, s.w)) {
            Size::new(s.h, s.w)
        } else {
            return Err(LayoutError::DoesNotFit(i));
        };
        sized.push((i, s));
    }
    // Tallest first; ties keep input order (stable sort).
    sized.sort_by(|a, b| b.1.h.total_cmp(&a.1.h));
    let mut pages: Vec<Vec<(usize, Rect)>> = vec![Vec::new()];
    let (mut x, mut y, mut shelf_h) = (area.x, area.y, 0.0f32);
    for (i, s) in sized {
        if x + s.w > area.right() + 1e-3 {
            // next shelf
            x = area.x;
            y += shelf_h + gap;
            shelf_h = 0.0;
        }
        if y + s.h > area.bottom() + 1e-3 {
            pages.push(Vec::new());
            x = area.x;
            y = area.y;
            shelf_h = 0.0;
        }
        if let Some(p) = pages.last_mut() {
            p.push((i, Rect::new(x, y, s.w, s.h)));
        }
        x += s.w + gap;
        shelf_h = shelf_h.max(s.h);
    }
    Ok(pages)
}

/// [`auto_layout`] as page layouts of photo cells (fill, as packages crop to their cell).
pub fn package_pages(page: &Page, items: &[Size], gap: f32) -> Result<Vec<PageLayout>> {
    Ok(auto_layout(page, items, gap)?
        .into_iter()
        .map(|rects| PageLayout {
            cells: rects
                .into_iter()
                .map(|(_, r)| {
                    let mut c = Cell::photo(r);
                    if let Some(p) = c.as_photo_mut() {
                        p.fit = crate::Fit::Fill;
                    }
                    c
                })
                .collect(),
            guides: Vec::new(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Insets;

    fn letter() -> Page {
        Page::new(Size::inches(8.5, 11.0)).with_margins(Insets::all(18.0))
    }

    #[test]
    fn package_fits_on_one_page_without_overlap() {
        let items = [Size::inches(5.0, 7.0), Size::inches(2.5, 3.5), Size::inches(2.5, 3.5), Size::inches(2.5, 3.5), Size::inches(2.5, 3.5)];
        // with no gap a 5×7 and four wallets fill the height of a letter page inside quarter-inch margins
        let pages = auto_layout(&letter(), &items, 0.0).unwrap();
        assert_eq!(pages.len(), 1);
        let mut placed: Vec<usize> = pages[0].iter().map(|r| r.0).collect();
        placed.sort_unstable();
        assert_eq!(placed, [0, 1, 2, 3, 4], "every item once");
        let rects: Vec<Rect> = pages[0].iter().map(|r| r.1).collect();
        let content = letter().content();
        for (a, ra) in rects.iter().enumerate() {
            assert!(content.x <= ra.x && ra.right() <= content.right() + 1e-3);
            assert!(content.y <= ra.y && ra.bottom() <= content.bottom() + 1e-3);
            for rb in rects.iter().skip(a + 1) {
                assert!(!ra.intersects(rb), "{ra:?} {rb:?}");
            }
        }
    }

    #[test]
    fn overflow_starts_a_new_page() {
        let items = vec![Size::inches(5.0, 7.0); 3];
        assert_eq!(auto_layout(&letter(), &items, 9.0).unwrap().len(), 3);
    }

    #[test]
    fn oversized_items_rotate_or_fail() {
        let wide = [Size::inches(10.0, 7.0)];
        let p = auto_layout(&letter(), &wide, 0.0).unwrap();
        assert!(p[0][0].1.h > p[0][0].1.w);
        assert_eq!(auto_layout(&letter(), &[Size::inches(20.0, 20.0)], 0.0), Err(LayoutError::DoesNotFit(0)));
        assert!(auto_layout(&letter(), &[Size::new(f32::NAN, 1.0)], 0.0).is_err());
        assert!(auto_layout(&letter(), &[Size::new(10.0, 10.0)], -1.0).is_err());
    }

    fn square_page() -> Page {
        Page::new(Size::new(100.0, 100.0))
    }

    /// The thousandth of a point of slack, for an item against the area, at the end of a shelf and at the foot of a page.
    #[test]
    fn a_thousandth_of_a_point_over_still_fits() {
        let page = square_page();
        for (side, ok) in [(100.0, true), (100.0005, true), (100.01, false)] {
            assert_eq!(auto_layout(&page, &[Size::new(side, 10.0)], 0.0).is_ok_and(|p| p[0][0].1.w == side), ok, "width {side}");
            assert_eq!(auto_layout(&page, &[Size::new(10.0, side)], 0.0).is_ok_and(|p| p[0][0].1.h == side), ok, "height {side}");
        }
        // two side by side: on one shelf up to the slack, the second on the next beyond it
        for (second, shelf_y) in [(50.0, 0.0), (50.0005, 0.0), (50.01, 10.0)] {
            let p = auto_layout(&page, &[Size::new(50.0, 10.0), Size::new(second, 10.0)], 0.0).unwrap();
            assert_eq!(p[0][1].1.y, shelf_y, "second {second}");
        }
        // ending exactly on the slack is still on the shelf (with a gap, a wrap would move it down)
        let edge = 100.0f32 + 1e-3;
        assert_eq!(auto_layout(&page, &[Size::new(edge, 10.0)], 5.0).map(|p| p[0][0].1.y), Ok(0.0));
        // two one under the other: one page up to the slack, two beyond it
        for (second, pages) in [(50.0, 1), (50.0005, 1), (50.01, 2)] {
            let p = auto_layout(&page, &[Size::new(100.0, 50.0), Size::new(100.0, second)], 0.0).unwrap();
            assert_eq!(p.len(), pages, "second {second}");
        }
        // four 52.5 mm cells across 210 mm: sizes that are not exact in binary still make one row
        let a4 = Page::new(Size::mm(210.0, 297.0));
        let p = auto_layout(&a4, &[Size::mm(52.5, 74.25); 16], 0.0).unwrap();
        assert_eq!(p.len(), 1, "4 × 4 on A4");
        assert_eq!(p[0].iter().filter(|r| r.1.y == 0.0).count(), 4);
    }

    #[test]
    fn a_shelf_is_the_tallest_items_height_and_a_gap_below_the_last() {
        let items = [Size::new(60.0, 20.0), Size::new(60.0, 30.0), Size::new(30.0, 10.0)];
        let p = auto_layout(&square_page(), &items, 5.0).unwrap();
        // tallest first, each tagged with its place in the input
        assert_eq!(p[0], [(1, Rect::new(0.0, 0.0, 60.0, 30.0)), (0, Rect::new(0.0, 35.0, 60.0, 20.0)), (2, Rect::new(65.0, 35.0, 30.0, 10.0))]);
        // equal heights keep the input's order
        let p = auto_layout(&square_page(), &[Size::new(10.0, 10.0), Size::new(20.0, 10.0), Size::new(30.0, 10.0)], 0.0).unwrap();
        assert_eq!(p[0].iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1, 2]);
    }

    #[test]
    fn an_item_is_turned_only_when_it_does_not_fit_as_given() {
        let page = Page::new(Size::new(100.0, 200.0));
        let size = |s: Size| auto_layout(&page, &[s], 0.0).map(|p| (p[0][0].1.w, p[0][0].1.h));
        assert_eq!(size(Size::new(90.0, 80.0)), Ok((90.0, 80.0)), "fits either way: as given");
        assert_eq!(size(Size::new(100.0, 200.0)), Ok((100.0, 200.0)), "exactly the area");
        assert_eq!(size(Size::new(150.0, 80.0)), Ok((80.0, 150.0)));
        let items = [Size::new(10.0, 10.0), Size::new(101.0, 201.0)];
        assert_eq!(auto_layout(&page, &items, 0.0), Err(LayoutError::DoesNotFit(1)), "the item that doesn't");
    }

    #[test]
    fn sizes_gaps_and_counts_are_limited() {
        let page = square_page();
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(auto_layout(&page, &[Size::new(bad, 10.0)], 0.0).is_err(), "width {bad}");
            assert!(auto_layout(&page, &[Size::new(10.0, bad)], 0.0).is_err(), "height {bad}");
        }
        for bad in [-0.001, f32::NAN, f32::INFINITY] {
            assert!(auto_layout(&page, &[Size::new(10.0, 10.0)], bad).is_err(), "gap {bad}");
        }
        let one = Size::new(100.0, 100.0);
        assert_eq!(auto_layout(&page, &vec![one; crate::MAX_CELLS], 0.0).map(|p| p.len()), Ok(crate::MAX_CELLS));
        assert!(auto_layout(&page, &vec![one; crate::MAX_CELLS + 1], 0.0).is_err());
    }

    #[test]
    fn package_pages_are_cropping_photo_cells_and_no_items_is_one_blank_page() {
        let pages = package_pages(&square_page(), &[Size::new(100.0, 60.0), Size::new(100.0, 60.0)], 0.0).unwrap();
        assert_eq!(pages.len(), 2);
        for p in &pages {
            assert_eq!(p.cells.len(), 1);
            assert_eq!(p.cells[0].rect, Rect::new(0.0, 0.0, 100.0, 60.0));
            let cell = p.cells[0].as_photo().unwrap();
            assert_eq!((cell.fit, cell.zoom, cell.photo.as_deref()), (crate::Fit::Fill, 1.0, None));
        }
        assert_eq!(package_pages(&square_page(), &[], 0.0).unwrap(), vec![PageLayout::default()]);
    }
}
