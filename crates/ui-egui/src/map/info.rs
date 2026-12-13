use egui::{Color32, Painter, Rect, vec2};

use lcc_geo::LatLon;
use lcc_geo::geocode::GeoNames;

use super::MapUi;
use crate::i18n::tr;
use crate::overlay::{self, Corner, Row, Symbol};
use crate::theme::Tokens;

pub const PIN: Color32 = Color32::from_rgb(0x20, 0x20, 0x24);
pub const TRACK: Color32 = Color32::from_rgb(0xe0, 0x40, 0x30);
pub const SAVED: Color32 = Color32::from_rgb(0x30, 0x80, 0xe0);
pub const SAVED_PRIVATE: Color32 = Color32::from_rgb(0xd0, 0x40, 0x40);

pub fn place_text(names: &GeoNames, at: LatLon) -> Option<String> {
    let p = names.reverse(at)?;
    let parts: Vec<&str> = [p.city.as_str(), p.state.as_str(), p.country.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

impl MapUi {
    /// The place names for the info box: the settings folder's, through the same loader and staleness rule the
    /// engine's lookups use ([`GeoNamesCache`]), so a download made in this session shows at once and a folder that
    /// can't be read is asked about again only when it changes. `None` while there are none (or none can be read:
    /// the box then shows no place; the lookups say why).
    fn place_names(&mut self) -> Option<std::sync::Arc<GeoNames>> {
        match super::settings_dir() {
            Some(dir) => self.names.load(&dir.join("geonames")).ok(),
            // no settings folder (a test, the web app): only names put in the cache directly
            None => self.names.pinned_names(),
        }
    }

    /// Forget the place name worked out for the centre, so the next frame reads the names again. The name is cached
    /// until the centre moves, and a lookup that found none is cached too: after a place-names download that would
    /// keep the box empty until the user panned.
    pub(crate) fn forget_centre_name(&mut self) {
        self.centre_name = None;
    }

    fn centre_place(&mut self) -> Option<String> {
        let c = self.centre();
        if let Some((at, text)) = &self.centre_name
            && (at.lat - c.lat).abs() < 1e-4
            && (at.lon - c.lon).abs() < 1e-4
        {
            return text.clone();
        }
        let text = self.place_names().and_then(|g| place_text(&g, c));
        self.centre_name = Some((c, text.clone()));
        text
    }

    pub fn info_rows(&mut self) -> Vec<Row> {
        let c = self.centre();
        let mut rows = Vec::new();
        if let Some(place) = self.centre_place() {
            rows.push(Row::text(place));
        }
        rows.push(Row::text(format!("{:.4}, {:.4}", c.lat, c.lon)));
        rows.push(Row::text(format!("{}: {:.1}", tr("Zoom"), self.prefs.zoom)));
        rows.push(Row::text(format!("{}: {}", tr("Style"), self.server().name)));
        rows
    }
}

pub fn key_rows(accent: Color32) -> Vec<Row> {
    vec![
        Row::symbol(Symbol::Disc { fill: PIN, label: None }, tr("Photos at this place")),
        Row::symbol(Symbol::Disc { fill: PIN, label: Some("12") }, tr("Photos close together")),
        Row::symbol(Symbol::Disc { fill: accent, label: None }, tr("Selected photos")),
        Row::symbol(Symbol::Line { color: TRACK }, tr("Tracklog")),
        Row::symbol(Symbol::Ring { color: SAVED }, tr("Saved Locations")),
        Row::symbol(Symbol::Ring { color: SAVED_PRIVATE }, tr("Private")),
    ]
}

pub fn paint(m: &mut MapUi, painter: &Painter, t: &Tokens, r: Rect) -> (Option<Rect>, Option<Rect>) {
    let info = if m.prefs.show_info { overlay::paint(painter, t, r, Corner::TopRight, vec2(0.0, 0.0), &m.info_rows()) } else { None };
    let key = if m.prefs.show_key { overlay::paint(painter, t, r, Corner::BottomLeft, vec2(0.0, 22.0), &key_rows(t.accent)) } else { None };
    (info, key)
}
