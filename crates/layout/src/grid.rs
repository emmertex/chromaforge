//! Grids: rows × columns of equal photo cells inside the page margins (contact sheets, single
//! image, book grids).

use serde::{Deserialize, Serialize};

use crate::{Cell, LayoutError, Page, PageLayout, Rect, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grid {
    pub rows: u32,
    pub cols: u32,
    /// Horizontal gap between columns (points).
    #[serde(default)]
    pub gutter_x: f32,
    /// Vertical gap between rows (points).
    #[serde(default)]
    pub gutter_y: f32,
    /// Square cells (the smaller side wins), the grid centred in the content area.
    #[serde(default)]
    pub keep_square: bool,
    /// Room below each cell for a caption (points); a text cell is placed there when
    /// [`Grid::caption`] is set.
    #[serde(default)]
    pub caption_height: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

impl Grid {
    pub fn new(rows: u32, cols: u32) -> Grid {
        Grid { rows, cols, gutter_x: 0.0, gutter_y: 0.0, keep_square: false, caption_height: 0.0, caption: None }
    }
    pub fn with_gutter(mut self, g: f32) -> Grid {
        self.gutter_x = g;
        self.gutter_y = g;
        self
    }

    /// The cell rectangles, row by row, inside `area`.
    pub fn rects(&self, area: Rect) -> Result<Vec<Rect>> {
        if self.rows == 0 || self.cols == 0 || self.rows > 100 || self.cols > 100 {
            return Err(LayoutError::Invalid("a grid has 1 to 100 rows and columns".into()));
        }
        if ![area.x, area.y, area.w, area.h].iter().all(|v| v.is_finite()) {
            // (`cw < 1.0` below is false for NaN, so this would otherwise answer with NaN cells)
            return Err(LayoutError::Invalid("the grid's area is not a finite size".into()));
        }
        let ok = |v: f32| v.is_finite() && v >= 0.0;
        if !ok(self.gutter_x) || !ok(self.gutter_y) || !ok(self.caption_height) {
            return Err(LayoutError::Invalid("grid gutters must be non-negative".into()));
        }
        let (rows, cols) = (self.rows as f32, self.cols as f32);
        let mut cw = (area.w - self.gutter_x * (cols - 1.0)) / cols;
        let mut ch = (area.h - self.gutter_y * (rows - 1.0)) / rows - self.caption_height;
        if cw < 1.0 || ch < 1.0 {
            return Err(LayoutError::Invalid("the grid's cells don't fit inside the margins".into()));
        }
        if self.keep_square {
            let s = cw.min(ch);
            cw = s;
            ch = s;
        }
        let total_w = cw * cols + self.gutter_x * (cols - 1.0);
        let total_h = (ch + self.caption_height) * rows + self.gutter_y * (rows - 1.0);
        let x0 = area.x + (area.w - total_w) / 2.0;
        let y0 = area.y + (area.h - total_h) / 2.0;
        let mut out = Vec::with_capacity((self.rows * self.cols) as usize);
        for r in 0..self.rows {
            for c in 0..self.cols {
                let x = x0 + c as f32 * (cw + self.gutter_x);
                let y = y0 + r as f32 * (ch + self.caption_height + self.gutter_y);
                out.push(Rect::new(x, y, cw, ch));
            }
        }
        Ok(out)
    }

    /// A page layout: one photo cell per grid position (and its caption cell).
    pub fn layout(&self, page: &Page, fill: crate::Fit) -> Result<PageLayout> {
        let mut cells = Vec::new();
        for r in self.rects(page.content())? {
            let mut cell = Cell::photo(r);
            if let Some(p) = cell.as_photo_mut() {
                p.fit = fill;
            }
            cells.push(cell);
            if let Some(text) = &self.caption
                && self.caption_height > 0.0
            {
                let style =
                    crate::TextStyle { size: (self.caption_height * 0.6).clamp(4.0, 24.0), align: crate::Align::Center, ..Default::default() };
                let mut t = Cell::text(Rect::new(r.x, r.bottom(), r.w, self.caption_height), text.clone(), style);
                if let crate::CellKind::Text(tc) = &mut t.kind {
                    tc.source = Some(cells.len() - 1);
                }
                cells.push(t);
            }
        }
        Ok(PageLayout { cells, guides: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Fit, Insets, Size};

    #[test]
    fn grid_fills_content_area() {
        let page = Page::new(Size::new(600.0, 800.0)).with_margins(Insets::all(50.0));
        let r = Grid::new(2, 3).with_gutter(10.0).rects(page.content()).unwrap();
        assert_eq!(r.len(), 6);
        assert_eq!(r[0].x, 50.0);
        assert!((r[2].right() - 550.0).abs() < 1e-3);
        assert!((r[5].bottom() - 750.0).abs() < 1e-3);
        assert!((r[1].x - r[0].right() - 10.0).abs() < 1e-3);
    }

    #[test]
    fn hostile_grids_are_errors() {
        let area = Rect::new(0.0, 0.0, 100.0, 100.0);
        assert!(Grid::new(0, 3).rects(area).is_err());
        assert!(Grid::new(1000, 3).rects(area).is_err());
        assert!(Grid::new(50, 50).with_gutter(10.0).rects(area).is_err());
        assert!(Grid::new(2, 2).with_gutter(f32::NAN).rects(area).is_err());
    }

    #[test]
    fn captions_follow_their_photo() {
        let page = Page::new(Size::new(600.0, 800.0));
        let g = Grid { caption_height: 20.0, caption: Some("{Filename}".into()), ..Grid::new(2, 2) };
        let l = g.layout(&page, Fit::Fill).unwrap();
        assert_eq!(l.cells.len(), 8);
        match &l.cells[3].kind {
            crate::CellKind::Text(t) => assert_eq!(t.source, Some(2)),
            k => panic!("{k:?}"),
        }
    }

    fn area(w: f32, h: f32) -> Rect {
        Rect::new(0.0, 0.0, w, h)
    }

    #[test]
    fn keep_square_takes_the_smaller_side_and_centres_the_grid() {
        let square = |rows, cols, a: Rect| Grid { keep_square: true, ..Grid::new(rows, cols) }.rects(a).unwrap();
        // narrower than tall: the width decides, centred down the page
        assert_eq!(square(2, 2, area(100.0, 400.0))[0], Rect::new(0.0, 150.0, 50.0, 50.0));
        // wider than tall: the height decides, centred across
        assert_eq!(square(2, 2, area(400.0, 100.0))[0], Rect::new(150.0, 0.0, 50.0, 50.0));
        assert_eq!(square(2, 2, area(100.0, 100.0))[3], Rect::new(50.0, 50.0, 50.0, 50.0));
        // with gutters and a caption strip, the centring uses the squared cells
        let g = Grid { keep_square: true, gutter_x: 10.0, gutter_y: 4.0, caption_height: 8.0, ..Grid::new(2, 2) };
        let r = g.rects(area(400.0, 120.0)).unwrap();
        assert_eq!(r[0], Rect::new(145.0, 0.0, 50.0, 50.0));
        assert_eq!(r[3], Rect::new(205.0, 62.0, 50.0, 50.0));
        let g = Grid { keep_square: true, gutter_x: 10.0, caption_height: 20.0, ..Grid::new(1, 2) };
        assert_eq!(g.rects(area(310.0, 200.0)).unwrap()[0], Rect::new(0.0, 15.0, 150.0, 150.0));
    }

    #[test]
    fn a_cell_needs_one_point_each_way() {
        let one = Grid::new(1, 1);
        assert!(one.rects(area(1.0, 1.0)).is_ok());
        assert!(one.rects(area(1.001, 1.001)).is_ok());
        assert!(one.rects(area(0.999, 1.0)).is_err());
        assert!(one.rects(area(1.0, 0.999)).is_err());
        let two = Grid::new(1, 2).with_gutter(10.0);
        assert!(two.rects(area(12.0, 5.0)).is_ok(), "exactly 1 pt left beside the gutter");
        assert!(two.rects(area(11.998, 5.0)).is_err());
        // the caption strip comes out of the cell's height
        let captioned = Grid { caption_height: 20.0, ..Grid::new(1, 1) };
        assert!(captioned.rects(area(100.0, 21.0)).is_ok());
        assert!(captioned.rects(area(100.0, 20.999)).is_err());
        // margins that take up the whole page leave a content area of nothing
        let used_up = Page::new(Size::new(100.0, 100.0)).with_margins(Insets::all(50.0));
        assert!(one.layout(&used_up, Fit::Fit).is_err());
    }

    #[test]
    fn rows_and_columns_are_one_to_a_hundred() {
        let big = area(1000.0, 1000.0);
        for (rows, cols, ok) in [(1, 1, true), (100, 1, true), (1, 100, true), (101, 1, false), (1, 101, false), (0, 1, false), (1, 0, false)] {
            assert_eq!(Grid::new(rows, cols).rects(big).is_ok(), ok, "{rows}x{cols}");
        }
    }

    /// A grid may have more cells than a page holds: the page's own check is what refuses it.
    #[test]
    fn the_cells_a_page_holds_are_the_pages_limit_not_the_grids() {
        let page = Page::new(Size::new(1000.0, 1000.0));
        let fits = Grid::new(40, 50).layout(&page, Fit::Fit).unwrap();
        assert_eq!(fits.cells.len(), crate::MAX_CELLS);
        assert!(fits.validate().is_ok());
        let over = Grid::new(100, 100).layout(&page, Fit::Fit).unwrap();
        assert_eq!(over.cells.len(), 10_000);
        assert!(over.validate().is_err());
    }

    #[test]
    fn gutters_and_caption_height_are_finite_and_not_negative() {
        let a = area(100.0, 100.0);
        for (value, ok) in [(0.0, true), (-0.0, true), (-0.001, false), (f32::NAN, false), (f32::INFINITY, false), (f32::NEG_INFINITY, false)] {
            for (name, g) in [
                ("gutter_x", Grid { gutter_x: value, ..Grid::new(2, 2) }),
                ("gutter_y", Grid { gutter_y: value, ..Grid::new(2, 2) }),
                ("caption_height", Grid { caption_height: value, ..Grid::new(2, 2) }),
            ] {
                assert_eq!(g.rects(a).is_ok(), ok, "{name} {value}");
            }
        }
    }

    #[test]
    fn an_area_that_is_not_a_finite_size_is_refused() {
        let g = Grid::new(2, 2);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for a in [
                Rect::new(bad, 0.0, 100.0, 100.0),
                Rect::new(0.0, bad, 100.0, 100.0),
                Rect::new(0.0, 0.0, bad, 100.0),
                Rect::new(0.0, 0.0, 100.0, bad),
            ] {
                assert!(g.rects(a).is_err(), "{a:?}");
            }
        }
        assert!(g.layout(&Page::new(Size::new(f32::INFINITY, 100.0)), Fit::Fit).is_err());
        assert!(g.layout(&Page::new(Size::new(f32::NAN, 100.0)), Fit::Fit).is_err());
    }

    /// Cells of awkward sizes: all the same size, inside the area, side by side without overlap, and touching where
    /// there is no gutter (to a thousandth of a point, the slack floating point needs).
    #[test]
    fn cells_are_equal_inside_the_area_and_do_not_overlap() {
        let a = Rect::new(13.37, 7.1, 595.28, 841.89);
        let mut checked = 0;
        for rows in [1u32, 2, 3, 7, 33, 99, 100] {
            for cols in [1u32, 2, 3, 7, 33, 99, 100] {
                for gutter in [0.0f32, 0.1, 1.0 / 3.0, 7.7] {
                    let Ok(r) = Grid::new(rows, cols).with_gutter(gutter).rects(a) else {
                        assert!(
                            (a.w - gutter * (cols - 1) as f32) / (cols as f32) < 1.0 || (a.h - gutter * (rows - 1) as f32) / (rows as f32) < 1.0,
                            "{rows}x{cols} gutter {gutter} refused though it fits"
                        );
                        continue;
                    };
                    checked += 1;
                    assert_eq!(r.len(), (rows * cols) as usize);
                    for (i, c) in r.iter().enumerate() {
                        assert_eq!((c.w, c.h), (r[0].w, r[0].h));
                        assert!(c.x >= a.x - 1e-3 && c.y >= a.y - 1e-3 && c.right() <= a.right() + 1e-3 && c.bottom() <= a.bottom() + 1e-3, "{c:?}");
                        if !(i as u32 + 1).is_multiple_of(cols) {
                            let gap = r[i + 1].x - c.right();
                            assert!((gap - gutter).abs() < 1e-3, "{rows}x{cols} gutter {gutter}: gap {gap}");
                        }
                        if let Some(below) = r.get(i + cols as usize) {
                            let gap = below.y - c.bottom();
                            assert!((gap - gutter).abs() < 1e-3, "{rows}x{cols} gutter {gutter}: gap {gap}");
                        }
                    }
                }
            }
        }
        assert!(checked > 100, "{checked}");
    }

    #[test]
    fn a_caption_sits_under_its_photo_with_a_font_that_fits_the_strip() {
        let page = Page::new(Size::new(600.0, 800.0));
        let captioned = |h: f32| Grid { caption_height: h, caption: Some("{Filename}".into()), ..Grid::new(1, 2) };
        let l = captioned(20.0).layout(&page, Fit::Fill).unwrap();
        let (photo, text) = (&l.cells[2], &l.cells[3]);
        assert_eq!(photo.as_photo().map(|p| p.fit), Some(Fit::Fill));
        assert_eq!(text.rect, Rect::new(photo.rect.x, photo.rect.bottom(), photo.rect.w, 20.0));
        for (height, size) in [(5.0, 4.0), (20.0, 12.0), (100.0, 24.0)] {
            match &captioned(height).layout(&page, Fit::Fit).unwrap().cells[1].kind {
                crate::CellKind::Text(t) => assert_eq!(t.style.size, size, "strip {height}"),
                k => panic!("{k:?}"),
            }
        }
        // no strip, no caption cell; a strip with no caption only reserves the room
        assert_eq!(captioned(0.0).layout(&page, Fit::Fit).unwrap().cells.len(), 2);
        let room = Grid { caption_height: 20.0, ..Grid::new(1, 2) }.layout(&page, Fit::Fit).unwrap();
        assert_eq!((room.cells.len(), room.cells[0].rect.h), (2, 780.0));
    }
}
