//! The figures a large print job is confirmed with, as data.

use lcc_layout::Size;
use serde::{Deserialize, Serialize};

use crate::job::Destination;

/// Why the job is asked about. The declaration order is the order of [`Review::triggers`], which callers see.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Trigger {
    Sheets,
    Photos,
    Pages,
    PaperArea,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub destination: Destination,
    /// Distinct photos in the job.
    pub photos: u64,
    pub pages: u64,
    /// Pages times copies for a printer, else the pages.
    pub sheets: u64,
    /// Printer destination only.
    pub paper_area_mm2: u64,
    /// Changes the wording only.
    pub whole_library: bool,
    /// Distinct photos that will print below the resolution asked for.
    pub reduced: u64,
    /// Sorted, each once.
    pub triggers: Vec<Trigger>,
}

/// A printer job over this many sheets is asked about.
pub const PRINTER_SHEETS: u64 = 50;
/// … or over this many distinct photos.
pub const PRINTER_PHOTOS: u64 = 100;
/// A PDF or JPEG job over this many pages is asked about.
pub const FILE_PAGES: u64 = 200;
/// … or over this many distinct photos.
pub const FILE_PHOTOS: u64 = 1_000;
/// The paper a printer job may use before it is asked about, unless the person set another: four 44 × 68 in prints,
/// about one 25 ft roll on a 44 in printer.
pub const CONFIRM_AREA_MM2: u64 = 7_723_144;

/// How a job's photos were chosen. Changes the wording only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionBasis {
    Selection,
    /// Nothing was selected, so everything shown.
    AllVisible,
    One,
}

/// What [`review`] looks at.
#[derive(Clone, Debug)]
pub struct ReviewInput {
    pub destination: Destination,
    pub copies: u32,
    pub page_size: Size,
    /// Distinct photos.
    pub photos: u64,
    pub pages: u64,
    pub library_size: u64,
    pub basis: SelectionBasis,
    /// Distinct photos that will print below the resolution asked for.
    pub reduced: u64,
    pub area_limit_mm2: u64,
}

/// The review a job is confirmed with, or `None` for a job small enough to run without asking.
pub fn review(input: &ReviewInput) -> Option<Review> {
    let printer = input.destination == Destination::Printer;
    let sheets = if printer { input.pages.saturating_mul(u64::from(input.copies)) } else { input.pages };
    // (each side in whole millimetres, so that "exactly at the limit" is a thing)
    let mm = |points: f32| (f64::from(points) * 25.4 / 72.0).round() as u64;
    let paper_area_mm2 = if printer { mm(input.page_size.w).saturating_mul(mm(input.page_size.h)).saturating_mul(sheets) } else { 0 };
    let mut triggers = Vec::new();
    if printer {
        if sheets > PRINTER_SHEETS {
            triggers.push(Trigger::Sheets);
        }
        if input.photos > PRINTER_PHOTOS {
            triggers.push(Trigger::Photos);
        }
        if paper_area_mm2 > input.area_limit_mm2 {
            triggers.push(Trigger::PaperArea);
        }
    } else {
        if input.photos > FILE_PHOTOS {
            triggers.push(Trigger::Photos);
        }
        if input.pages > FILE_PAGES {
            triggers.push(Trigger::Pages);
        }
    }
    triggers.sort();
    (!triggers.is_empty()).then(|| Review {
        destination: input.destination.clone(),
        photos: input.photos,
        pages: input.pages,
        sheets,
        paper_area_mm2,
        reduced: input.reduced,
        whole_library: input.basis == SelectionBasis::AllVisible || (input.photos > 0 && input.photos == input.library_size),
        triggers,
    })
}

impl Review {
    /// Whether `given` confirms this review: every figure the same. How the photos were chosen is left out, since
    /// running the job again names them.
    pub fn answered_by(&self, given: &Review) -> bool {
        Review { whole_library: self.whole_library, ..given.clone() } == *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(destination: Destination) -> ReviewInput {
        ReviewInput {
            destination,
            copies: 1,
            page_size: Size::new(612.0, 792.0),
            photos: 1,
            pages: 1,
            library_size: 1_000_000,
            basis: SelectionBasis::Selection,
            reduced: 0,
            area_limit_mm2: CONFIRM_AREA_MM2,
        }
    }

    fn triggers(i: ReviewInput) -> Vec<Trigger> {
        review(&i).map(|r| r.triggers).unwrap_or_default()
    }

    #[test]
    fn each_threshold_passes_at_it_and_asks_one_over() {
        use Trigger::{Pages, Photos, Sheets};
        let printer = || input(Destination::Printer);
        assert_eq!(triggers(ReviewInput { pages: 50, ..printer() }), []);
        assert_eq!(triggers(ReviewInput { pages: 51, ..printer() }), [Sheets]);
        assert_eq!(triggers(ReviewInput { pages: 17, copies: 3, ..printer() }), [Sheets], "copies are sheets");
        assert_eq!(triggers(ReviewInput { photos: 100, ..printer() }), []);
        assert_eq!(triggers(ReviewInput { photos: 101, pages: 51, ..printer() }), [Sheets, Photos], "in declaration order");
        for destination in [Destination::Pdf, Destination::Jpeg] {
            let file = || input(destination.clone());
            assert_eq!(triggers(ReviewInput { pages: 200, photos: 1_000, ..file() }), []);
            assert_eq!(triggers(ReviewInput { pages: 201, ..file() }), [Pages]);
            assert_eq!(triggers(ReviewInput { photos: 1_001, ..file() }), [Photos]);
            assert_eq!(triggers(ReviewInput { pages: 201, copies: 999, ..file() }), [Pages], "copies don't count for files");
        }
    }

    #[test]
    fn paper_area_asks_past_the_limit_in_whole_millimetres() {
        let large = |pages| ReviewInput { page_size: Size::new(44.0 * 72.0, 68.0 * 72.0), pages, ..input(Destination::Printer) };
        assert_eq!(triggers(large(4)), [], "exactly the limit");
        let five = review(&large(5)).unwrap();
        assert_eq!((five.triggers, five.paper_area_mm2, five.sheets), (vec![Trigger::PaperArea], 1118 * 1727 * 5, 5));
        assert_eq!(triggers(ReviewInput { area_limit_mm2: 1_000_000, ..large(1) }), [Trigger::PaperArea]);
        assert_eq!(triggers(ReviewInput { page_size: Size::new(f32::NAN, 0.0), pages: 40, ..input(Destination::Printer) }), []);
        assert_eq!(review(&ReviewInput { pages: 500, ..input(Destination::Pdf) }).unwrap().paper_area_mm2, 0, "files use no paper");
    }

    #[test]
    fn the_whole_library_changes_the_wording_only() {
        let big = |photos, library_size, basis| ReviewInput { photos, library_size, basis, ..input(Destination::Printer) };
        assert_eq!(review(&big(15, 15, SelectionBasis::Selection)), None, "no question for a small library");
        let whole = |i| review(&i).unwrap().whole_library;
        assert!(whole(big(101, 101, SelectionBasis::Selection)));
        assert!(!whole(big(101, 102, SelectionBasis::Selection)));
        assert!(whole(big(101, 5_000, SelectionBasis::AllVisible)));
    }

    #[test]
    fn a_confirmation_answers_only_the_review_it_echoes() {
        let shown = review(&ReviewInput { pages: 51, ..input(Destination::Printer) }).unwrap();
        assert!(shown.answered_by(&shown.clone()));
        assert!(shown.answered_by(&Review { whole_library: !shown.whole_library, ..shown.clone() }));
        for stale in [
            Review { pages: 52, ..shown.clone() },
            Review { sheets: 52, ..shown.clone() },
            Review { photos: 2, ..shown.clone() },
            Review { paper_area_mm2: 1, ..shown.clone() },
            Review { reduced: 1, ..shown.clone() },
            Review { destination: Destination::Pdf, ..shown.clone() },
            Review { triggers: vec![], ..shown.clone() },
        ] {
            assert!(!shown.answered_by(&stale), "{stale:?}");
        }
    }
}
