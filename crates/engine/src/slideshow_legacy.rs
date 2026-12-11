//! What the retired slideshow settings left in users' files (#2065). The slideshow is the
//! Slideshow module's now (`lcc-classic-slideshow`, settings in the app's UI state); the old
//! playback, layout, overlay and title settings that a library's `prefs.json` and the app store's
//! `shared.json` hold are kept here exactly as read and written back unchanged (an older build
//! still finds them), and `<config>/slideshow-templates` is only named, never written. The
//! Slideshow module reads them once and brings them over (`lcc_classic_slideshow::legacy`).

use serde_json::Value;

/// The folder under the settings folder the old template files are in.
pub const DIR_NAME: &str = "slideshow-templates";

/// The old settings as stored (each section a JSON object, or absent).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegacySlideshow {
    /// `slideshow` (playback: durations, fade colour, order, repeat, manual).
    pub playback: Option<Value>,
    /// `slideLayout` (margins, aspect, options, backdrop).
    pub layout: Option<Value>,
    /// `slideOverlays` (identity plate, rating stars, texts, watermark).
    pub overlays: Option<Value>,
    /// `slideTitles` (intro and ending screens).
    pub titles: Option<Value>,
    /// The old user templates' folder (`<config>/slideshow-templates`), set by hosts that have one.
    pub templates_dir: Option<std::path::PathBuf>,
}

/// A stored section worth keeping: a JSON object (anything else, a damaged file's, is dropped).
pub(crate) fn section(v: Option<Value>) -> Option<Value> {
    v.filter(Value::is_object)
}

/// A stored list worth keeping (the retired print dialog's templates and folders): a non-empty
/// JSON array, kept as read; anything else is dropped.
pub(crate) fn list(v: Option<Value>) -> Option<Value> {
    v.filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
}

impl crate::Session {
    /// Name the old slideshow templates folder (`<config>/slideshow-templates`) so the
    /// Slideshow module can bring its templates over once (desktop, Android and CLI hosts).
    pub fn with_legacy_slideshow_templates(mut self) -> Self {
        self.legacy_slideshow.templates_dir = crate::config::config_dir().map(|d| d.join(DIR_NAME));
        self
    }
}
