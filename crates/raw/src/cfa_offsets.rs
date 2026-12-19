//! Same-colour neighbour offsets of a CFA position, shared by the two detectors that walk every photosite of a photo
//! ([`crate::defects::detect`] and the hot-pixel pass): the one neighbour finder ([`same_colour_offsets`], parameterised
//! by the radius each detector needs), the bound on how many neighbours a position keeps, the flat table, and the test
//! that a whole row of reads stays inside the buffer. Under it, the one windowed scan of "the photosites of colour `c`
//! around a position" ([`colour_offsets`]) that the demosaic tables of the non-Bayer and bilinear paths use as well.

use crate::Cfa;

/// The most same-colour neighbours a CFA position keeps (the nearest ones). Both neighbour finders truncate to this, and
/// [`FlatOffsets`] is sized by it, so raising it raises all of them together.
pub(crate) const MAX_NEIGHBOURS: usize = 8;

/// The fewest same-colour neighbours the fast loops accept for a position: they read the 4 nearest unconditionally.
pub(crate) const MIN_NEIGHBOURS: usize = 4;

/// The same-colour neighbours of CFA position `(px, py)` within `radius` photosites in both directions (a
/// `(2 · radius + 1)`-sided square, the position itself left out), nearest first — squared distance, then row, then
/// column — and at most [`MAX_NEIGHBOURS`] of them. The one finder of both detectors: `defects` looks 3 photosites out
/// (its margin), the hot-pixel pass 2. A radius too small for a layout leaves a position with fewer than
/// [`MIN_NEIGHBOURS`] (X-Trans reds and blues at radius 1, say); the callers refuse such a table, so the radius is
/// part of what a detector can serve (see `radius_two_serves_every_supported_layout`). `px` and `py` may be any
/// position of the pattern (the pattern repeats); the offsets are relative to it and read through
/// [`Cfa::color_at_signed`], so they can point left of or above the pattern's anchor.
pub(crate) fn same_colour_offsets(cfa: &Cfa, px: usize, py: usize, radius: usize) -> Vec<(isize, isize)> {
    let own = cfa.color_at_signed(px as isize, py as isize);
    let mut v = colour_offsets(cfa, px, py, own, radius, false);
    v.sort_by_key(|&(dx, dy)| (dx * dx + dy * dy, dy, dx));
    v.truncate(MAX_NEIGHBOURS);
    v
}

/// The offsets `(dx, dy)` of the photosites of `colour` in the `(2 · radius + 1)`-sided square around CFA position
/// `(px, py)`, in scan order (rows top to bottom, each left to right), with the position itself when it is of `colour`
/// and `with_origin`. The one windowed scan of the layout's colours: [`same_colour_offsets`] sorts it by distance and
/// caps it for the detectors; the demosaic tables (`demosaic::bilinear`, `demosaic::xtrans`) keep the scan order, because
/// their sums run in that order (so their interior pixels match their border pixels bit for bit), and take every
/// colour and no cap.
pub(crate) fn colour_offsets(cfa: &Cfa, px: usize, py: usize, colour: u8, radius: usize, with_origin: bool) -> Vec<(isize, isize)> {
    let r = isize::try_from(radius).unwrap_or(isize::MAX / 4);
    let (px, py) = (px as isize, py as isize);
    let mut v: Vec<(isize, isize)> = Vec::new();
    for dy in -r..=r {
        for dx in -r..=r {
            if (with_origin || (dx, dy) != (0, 0)) && cfa.color_at_signed(px + dx, py + dy) == colour {
                v.push((dx, dy));
            }
        }
    }
    v
}

/// A CFA position's same-colour neighbours as flat offsets into the mosaic (`dy * width + dx`), nearest first.
#[derive(Clone, Copy)]
pub(crate) struct FlatOffsets {
    /// How many of `off` are neighbours (at most [`MAX_NEIGHBOURS`]).
    pub(crate) n: usize,
    pub(crate) off: [isize; MAX_NEIGHBOURS],
}

impl FlatOffsets {
    /// The first [`MAX_NEIGHBOURS`] of `offsets` (as `(dx, dy)`) for a mosaic `w` photosites wide.
    pub(crate) fn new(offsets: &[(isize, isize)], w: usize) -> FlatOffsets {
        let mut off = [0isize; MAX_NEIGHBOURS];
        let mut n = 0;
        for (slot, &(dx, dy)) in off.iter_mut().zip(offsets) {
            *slot = dy.saturating_mul(w as isize).saturating_add(dx);
            n += 1;
        }
        FlatOffsets { n, off }
    }

    /// The neighbours' offsets.
    #[inline]
    pub(crate) fn offsets(&self) -> &[isize] {
        self.off.get(..self.n).unwrap_or(&[])
    }

    /// Does every neighbour read of the photosites `start, start + step, ..` of row `row` (up to column `x1`, exclusive)
    /// land inside a buffer of `len` samples? The lowest and highest offsets are seeded with 0, so the test holds
    /// whatever their signs: the photosite itself is read too. When it is true the loop may index without checking.
    #[inline]
    pub(crate) fn row_inside(&self, row: usize, start: usize, x1: usize, len: usize) -> bool {
        let (lo, hi) = self.offsets().iter().fold((0isize, 0isize), |(l, h), &o| (l.min(o), h.max(o)));
        (row + start) as isize + lo >= 0 && ((row + x1.max(1) - 1) as isize).saturating_add(hi) < len as isize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every layout the tree supports: the four Bayer orders and X-Trans.
    fn layouts() -> Vec<(&'static str, Cfa)> {
        let mut v: Vec<(&'static str, Cfa)> = ["RGGB", "BGGR", "GRBG", "GBRG"].into_iter().filter_map(|n| Cfa::bayer(n).map(|c| (n, c))).collect();
        v.push(("X-Trans", Cfa::xtrans()));
        v
    }

    /// `defects::same_colour_offsets` as it was before the finders were shared: a hand-padded coordinate (8 periods) cast
    /// to `usize`, radius 3, sorted by (squared distance, row, column).
    fn legacy_defects_finder(cfa: &Cfa, px: usize, py: usize) -> Vec<(isize, isize)> {
        let r = 3isize;
        let (bw, bh) = (cfa.width as isize * 8, cfa.height as isize * 8);
        let own = cfa.color_at(px, py);
        let mut v: Vec<(isize, isize)> = Vec::new();
        for dy in -r..=r {
            for dx in -r..=r {
                if (dx, dy) == (0, 0) {
                    continue;
                }
                let (x, y) = ((px as isize + dx + bw) as usize, (py as isize + dy + bh) as usize);
                if cfa.color_at(x, y) == own {
                    v.push((dx, dy));
                }
            }
        }
        v.sort_by_key(|&(dx, dy)| (dx * dx + dy * dy, dy, dx));
        v.truncate(MAX_NEIGHBOURS);
        v
    }

    /// The shared finder at radius 3 gives, for every phase of every layout, exactly what `defects` computed before
    /// (same offsets, same order). (At radius 2 it gave exactly what `hotpixel::phases` computed, until that call was
    /// replaced by this finder; the hot-pixel pass's own tests now pin what it does with them.)
    #[test]
    fn the_shared_finder_reproduces_the_legacy_defects_finder_bit_for_bit() {
        let mut compared = 0;
        for (name, cfa) in layouts() {
            for py in 0..cfa.height {
                for px in 0..cfa.width {
                    assert_eq!(same_colour_offsets(&cfa, px, py, 3), legacy_defects_finder(&cfa, px, py), "{name} ({px}, {py}) radius 3");
                    compared += 1;
                }
            }
        }
        // 4 Bayer phases x 4 layouts + 36 X-Trans phases
        assert_eq!(compared, 4 * 4 + 36);
    }

    /// The windowed scan: scan order, any colour, the origin only when asked for, no cap; the same-colour finder is its
    /// sorted and capped form.
    #[test]
    fn the_window_scan_is_in_scan_order_for_any_colour_and_the_finder_is_its_sorted_form() {
        let cfa = Cfa::bayer("RGGB").expect("RGGB");
        // position (0, 0) is red; in a 5 x 5 window the reds are every other photosite, the centre among them
        let reds = [(-2, -2), (0, -2), (2, -2), (-2, 0), (0, 0), (2, 0), (-2, 2), (0, 2), (2, 2)];
        assert_eq!(colour_offsets(&cfa, 0, 0, 0, 2, true), reds);
        assert_eq!(colour_offsets(&cfa, 0, 0, 0, 2, false), reds.iter().copied().filter(|&o| o != (0, 0)).collect::<Vec<_>>());
        // (and in a 3 x 3 window it is alone)
        assert_eq!(colour_offsets(&cfa, 0, 0, 0, 1, true), [(0, 0)]);
        // another colour than the position's own: the greens around a red, rows top to bottom, left to right
        assert_eq!(colour_offsets(&cfa, 0, 0, 1, 1, true), [(0, -1), (-1, 0), (1, 0), (0, 1)]);
        // radius 0 is the position alone, or nothing
        assert_eq!(colour_offsets(&cfa, 0, 0, 0, 0, true), [(0, 0)]);
        assert_eq!(colour_offsets(&cfa, 0, 0, 0, 0, false), []);
        assert_eq!(colour_offsets(&cfa, 0, 0, 2, 0, true), []);
        // a radius of 2 reads 25 photosites: every colour's offsets together are the whole window
        let all: usize = (0..3).map(|c| colour_offsets(&cfa, 1, 0, c, 2, true).len()).sum();
        assert_eq!(all, 25);
        // the finder is the same photosites, nearest first and capped, without the origin
        for (px, py) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let own = cfa.color_at(px, py);
            let mut scan = colour_offsets(&cfa, px, py, own, 3, false);
            scan.sort_by_key(|&(dx, dy)| (dx * dx + dy * dy, dy, dx));
            scan.truncate(MAX_NEIGHBOURS);
            assert_eq!(same_colour_offsets(&cfa, px, py, 3), scan);
        }
    }

    /// The finder is a function of the position in the pattern, not of how far into the pattern period the caller counts.
    #[test]
    fn a_position_is_taken_modulo_the_pattern() {
        for (name, cfa) in layouts() {
            for py in 0..cfa.height {
                for px in 0..cfa.width {
                    for r in [1usize, 2, 3] {
                        let here = same_colour_offsets(&cfa, px, py, r);
                        assert_eq!(same_colour_offsets(&cfa, px + 3 * cfa.width, py + 5 * cfa.height, r), here, "{name} ({px}, {py}) radius {r}");
                    }
                }
            }
        }
    }

    /// Order and bounds, on RGGB red (0, 0): the 4 nearest are the axis-aligned 2s (row first, then column), the next the
    /// 2,2 diagonals, and nothing is farther than the radius or beyond the cap.
    #[test]
    fn the_finder_orders_nearest_first_and_respects_radius_and_cap() {
        let rggb = Cfa::bayer("RGGB").expect("RGGB");
        let at3 = same_colour_offsets(&rggb, 0, 0, 3);
        assert_eq!(at3, vec![(0, -2), (-2, 0), (2, 0), (0, 2), (-2, -2), (2, -2), (-2, 2), (2, 2)]);
        // radius 1 has no same-colour photosite around a Bayer red; radius 2 has all 8
        assert!(same_colour_offsets(&rggb, 0, 0, 1).is_empty());
        assert_eq!(same_colour_offsets(&rggb, 0, 0, 2), at3);
        assert_eq!(same_colour_offsets(&rggb, 0, 0, 0), Vec::<(isize, isize)>::new());
        // a green has 12 within radius 2 and keeps 8: the 4 diagonal neighbours first, then the axis-aligned 2s
        let g = same_colour_offsets(&rggb, 1, 0, 2);
        assert_eq!(g.len(), MAX_NEIGHBOURS);
        assert_eq!(&g[..4], &[(-1, -1), (1, -1), (-1, 1), (1, 1)]);
        for &(dx, dy) in &at3 {
            assert!(dx.abs() <= 3 && dy.abs() <= 3 && (dx, dy) != (0, 0));
        }
    }

    /// The fewest neighbours any phase of `cfa` keeps at `radius`, and whether the hot-pixel pass (which refuses a whole
    /// photo when one phase has fewer than [`MIN_NEIGHBOURS`], `hotpixel::phases_usable`) can use that table. (The hot-pixel
    /// pass's own tests repair a planted hot pixel on every layout, end to end.)
    fn smallest_phase(cfa: &Cfa, radius: usize) -> (usize, bool) {
        let least = (0..cfa.height)
            .flat_map(|py| (0..cfa.width).map(move |px| (px, py)))
            .map(|(px, py)| same_colour_offsets(cfa, px, py, radius).len())
            .min()
            .unwrap_or(0);
        (least, least >= MIN_NEIGHBOURS)
    }

    /// The hot-pixel pass looks 2 photosites out; defects 3. A radius that leaves a phase short makes `phases_usable`
    /// refuse the whole photo without a word, so which layouts the radius serves is pinned here: Bayer (every order) and
    /// X-Trans are all served at 2 and at 3, but a radius of 1 serves none of them (a Bayer red or blue has no
    /// same-colour photosite in its 3 x 3 window). A layout that a future decoder adds must be added here with its answer.
    #[test]
    fn radius_two_serves_every_supported_layout() {
        for (name, cfa) in layouts() {
            let (least2, usable2) = smallest_phase(&cfa, 2);
            let (least3, usable3) = smallest_phase(&cfa, 3);
            let (least1, usable1) = smallest_phase(&cfa, 1);
            assert!(usable2, "{name}: radius 2 leaves a phase with {least2} neighbours");
            assert!(usable3, "{name}: radius 3 leaves a phase with {least3} neighbours");
            assert!(!usable1, "{name}: radius 1 would be enough ({least1} neighbours): update the documentation of the radii");
            // the per-layout numbers (the fewest neighbours any phase keeps)
            let (want2, want3) = if name == "X-Trans" { (XTRANS_LEAST_AT_2, XTRANS_LEAST_AT_3) } else { (MAX_NEIGHBOURS, MAX_NEIGHBOURS) };
            assert_eq!((least2, least3), (want2, want3), "{name}");
        }
    }

    /// X-Trans: the phase with the fewest same-colour neighbours (a red or blue; greens have plenty) keeps this many
    /// within 2 photosites and within 3. Both are at least [`MIN_NEIGHBOURS`], so the hot-pixel pass runs on X-Trans (with 5, not 8, neighbours for those phases).
    const XTRANS_LEAST_AT_2: usize = 5;
    const XTRANS_LEAST_AT_3: usize = 8;

    #[test]
    fn the_table_keeps_the_first_max_neighbours_and_saturates() {
        let offs: Vec<(isize, isize)> = (0..MAX_NEIGHBOURS as isize + 3).map(|i| (i, i - 2)).collect();
        let f = FlatOffsets::new(&offs, 100);
        assert_eq!(f.n, MAX_NEIGHBOURS);
        assert_eq!(f.offsets().len(), MAX_NEIGHBOURS);
        assert_eq!(f.off[0], -200);
        assert_eq!(f.off[2], 2);
        assert_eq!(FlatOffsets::new(&[], 100).offsets(), &[] as &[isize]);
        assert_eq!(FlatOffsets::new(&[(1, isize::MAX)], 100).off[0], isize::MAX);
    }

    /// At, below and above each edge of the buffer; offsets of one sign only (the 0 seed: the photosite itself is read).
    #[test]
    fn a_row_is_inside_only_while_every_read_is() {
        let f = FlatOffsets::new(&[(-2, 0), (2, 0), (0, -1), (0, 1)], 10); // offsets -2, 2, -10, 10
        // a row of 10 in a buffer of 30: row 10 (the middle one), columns 2..8
        assert!(f.row_inside(10, 2, 8, 30));
        assert!(!f.row_inside(0, 2, 8, 30), "reads 10 before the buffer");
        assert!(!f.row_inside(20, 2, 8, 30), "reads past the end");
        // the whole middle row: its first read is index 0 and its last is 29, the buffer's last sample
        assert!(f.row_inside(10, 0, 10, 30));
        assert!(!f.row_inside(10, 0, 10, 29), "one sample shorter");
        assert!(!f.row_inside(9, 0, 10, 30), "one row up reads index -1");
        let after = FlatOffsets::new(&[(1, 0), (2, 0), (3, 0), (4, 0)], 10);
        // positive offsets only: the lowest read is the photosite itself
        assert!(after.row_inside(0, 0, 5, 9));
        assert!(!after.row_inside(0, 0, 5, 8), "column 4 + 4 = 8 is the 9th sample");
        let before = FlatOffsets::new(&[(-1, 0), (-2, 0), (-3, 0), (-4, 0)], 10);
        assert!(before.row_inside(0, 4, 8, 8));
        assert!(!before.row_inside(0, 4, 8, 7), "negative offsets only: the photosite itself, column 7, is the highest read");
        assert!(!before.row_inside(0, 3, 8, 8), "column 3 - 4 is before the buffer");
        // no neighbours, an empty row, no buffer
        let none = FlatOffsets::new(&[], 10);
        assert!(none.row_inside(0, 0, 1, 1));
        assert!(!none.row_inside(0, 0, 1, 0));
        assert!(!f.row_inside(usize::MAX / 4, 0, 1, 10));
    }
}
