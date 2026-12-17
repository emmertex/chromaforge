//! The figures a large print job is confirmed with, as data.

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
    /// Sorted, each once.
    pub triggers: Vec<Trigger>,
}
