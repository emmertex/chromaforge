use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SidebarSection {
    Albums,
    Local,
    ByDate,
    Folders,
    Keywords,
}

impl SidebarSection {

    pub const ALL: [SidebarSection; 5] =
        [SidebarSection::Albums, SidebarSection::Local, SidebarSection::ByDate, SidebarSection::Folders, SidebarSection::Keywords];

    pub const fn id(self) -> &'static str {
        match self {
            SidebarSection::Albums => "albums",
            SidebarSection::Local => "local",
            SidebarSection::ByDate => "byDate",
            SidebarSection::Folders => "folders",
            SidebarSection::Keywords => "keywords",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            SidebarSection::Albums => "Collections",
            SidebarSection::Local => "Favorites",
            SidebarSection::ByDate => "By Date",
            SidebarSection::Folders => "Folders",
            SidebarSection::Keywords => "Keywords",
        }
    }

    pub const fn empty_hint(self) -> &'static str {
        match self {
            SidebarSection::Albums => "No collections yet",
            SidebarSection::Local => "No folders to browse",
            SidebarSection::ByDate => "No photos yet",
            SidebarSection::Folders => "No imported folders yet",
            SidebarSection::Keywords => "No keywords yet",
        }
    }

    pub fn from_id(id: &str) -> Option<SidebarSection> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }

    pub const fn available(self) -> bool {
        !(cfg!(target_arch = "wasm32") && matches!(self, SidebarSection::Local))
    }

    pub fn ids() -> String {
        Self::ALL.map(SidebarSection::id).join("|")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SectionState {
    pub id: SidebarSection,
    pub hidden: bool,
    pub collapsed: bool,
}

impl SectionState {
    const fn new(id: SidebarSection) -> Self {
        Self { id, hidden: false, collapsed: false }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "serde_json::Value", into = "Vec<SectionState>")]
pub struct SidebarLayout(Vec<SectionState>);

impl Default for SidebarLayout {
    fn default() -> Self {
        Self(SidebarSection::ALL.map(SectionState::new).to_vec())
    }
}

impl From<SidebarLayout> for Vec<SectionState> {
    fn from(layout: SidebarLayout) -> Self {
        layout.0
    }
}

impl From<serde_json::Value> for SidebarLayout {
    fn from(saved: serde_json::Value) -> Self {
        let entries = saved.as_array().map(Vec::as_slice).unwrap_or_default();
        let flag = |entry: &serde_json::Value, key: &str| entry.get(key).and_then(serde_json::Value::as_bool).unwrap_or(false);
        let read = entries.iter().filter_map(|entry| {

            let id = entry.as_str().or_else(|| entry.get("id").and_then(serde_json::Value::as_str))?;
            Some(SectionState { id: SidebarSection::from_id(id)?, hidden: flag(entry, "hidden"), collapsed: flag(entry, "collapsed") })
        });
        Self::from_states(read)
    }
}

impl SidebarLayout {

    pub fn parse(asked: &serde_json::Value) -> Result<Self, String> {
        let entries = asked.as_array().ok_or_else(|| format!("`sidebar` must be a list of sections ({}), not {asked}", SidebarSection::ids()))?;
        let mut states: Vec<SectionState> = Vec::new();
        for entry in entries {
            let name = entry
                .as_str()
                .or_else(|| entry.get("id").and_then(serde_json::Value::as_str))
                .ok_or_else(|| format!("`sidebar`: {entry} names no section (an id, or {{id, hidden, collapsed}})"))?;
            let id = SidebarSection::from_id(name).ok_or_else(|| format!("`sidebar`: unknown section `{name}` ({})", SidebarSection::ids()))?;
            if states.iter().any(|s| s.id == id) {
                return Err(format!("`sidebar`: `{name}` is listed twice"));
            }
            let flag = |key: &str| match entry.get(key) {
                None | Some(serde_json::Value::Null) => Ok(false),
                Some(serde_json::Value::Bool(b)) => Ok(*b),
                Some(other) => Err(format!("`sidebar`: `{key}` of `{name}` must be true or false, not {other}")),
            };
            states.push(SectionState { id, hidden: flag("hidden")?, collapsed: flag("collapsed")? });
        }
        Ok(Self::from_states(states))
    }

    fn from_states(states: impl IntoIterator<Item = SectionState>) -> Self {
        let mut all: Vec<SectionState> = Vec::with_capacity(SidebarSection::ALL.len());
        for state in states.into_iter().chain(SidebarSection::ALL.map(SectionState::new)) {
            if !all.iter().any(|s| s.id == state.id) {
                all.push(state);
            }
        }
        Self(all)
    }

    pub fn sections(&self) -> &[SectionState] {
        &self.0
    }

    pub fn shown(&self) -> impl Iterator<Item = SidebarSection> + '_ {
        self.0.iter().filter(|s| !s.hidden && s.id.available()).map(|s| s.id)
    }

    fn state(&self, section: SidebarSection) -> SectionState {
        self.0.iter().copied().find(|s| s.id == section).unwrap_or(SectionState::new(section))
    }

    fn state_mut(&mut self, section: SidebarSection) -> Option<&mut SectionState> {
        self.0.iter_mut().find(|s| s.id == section)
    }

    pub fn is_hidden(&self, section: SidebarSection) -> bool {
        self.state(section).hidden
    }

    pub fn is_collapsed(&self, section: SidebarSection) -> bool {
        self.state(section).collapsed
    }

    pub fn set_hidden(&mut self, section: SidebarSection, hidden: bool) {
        if let Some(s) = self.state_mut(section) {
            s.hidden = hidden;
        }
    }

    pub fn set_collapsed(&mut self, section: SidebarSection, collapsed: bool) {
        if let Some(s) = self.state_mut(section) {
            s.collapsed = collapsed;
        }
    }

    pub fn toggle_collapsed(&mut self, section: SidebarSection) {
        self.set_collapsed(section, !self.is_collapsed(section));
    }

    pub fn reveal(&mut self, section: SidebarSection) {
        self.set_hidden(section, false);
        self.set_collapsed(section, false);
    }

    pub fn move_before(&mut self, section: SidebarSection, before: Option<SidebarSection>) -> bool {
        if before == Some(section) {
            return false;
        }
        let was = self.clone();
        let moved = self.state(section);
        self.0.retain(|s| s.id != section);
        let at = before.and_then(|b| self.0.iter().position(|s| s.id == b)).unwrap_or(self.0.len());
        self.0.insert(at, moved);
        let seen = !moved.hidden && section.available();
        if seen && self.shown().eq(was.shown()) {
            *self = was;
            return false;
        }
        *self != was
    }

    pub fn move_by(&mut self, section: SidebarSection, up: bool) -> bool {
        let shown: Vec<SidebarSection> = self.shown().collect();
        let Some(at) = shown.iter().position(|s| *s == section) else { return false };
        if up {
            let Some(above) = at.checked_sub(1).and_then(|i| shown.get(i)) else { return false };
            self.move_before(section, Some(*above))
        } else {
            if at + 1 >= shown.len() {
                return false;
            }

            self.move_before(section, shown.get(at + 2).copied())
        }
    }

    pub fn can_move(&self, section: SidebarSection, up: bool) -> bool {
        let shown: Vec<SidebarSection> = self.shown().collect();
        match shown.iter().position(|s| *s == section) {
            Some(at) if up => at > 0,
            Some(at) => at + 1 < shown.len(),
            None => false,
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn adopt_collapsed(&mut self, ids: &[String]) {
        for section in ids.iter().filter_map(|id| SidebarSection::from_id(id)) {
            self.set_collapsed(section, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SidebarSection::{Albums, ByDate, Folders, Keywords, Local};
    use super::*;
    use serde_json::json;

    /// The folders to browse are called Favorites (ported from OneSlips, LR-SIDEBAR), in the section's

    #[test]
    fn the_browse_folders_section_is_called_favorites_everywhere() {
        assert_eq!(Local.title(), "Favorites");
        assert_eq!(crate::panels::classic::title(crate::module::PanelId::Local), "Favorites");
        for id in ["local.addRoot", "local.hide", "local.restoreHidden"] {
            let c = crate::menus::UI_COMMANDS.iter().find(|c| c.0 == id).expect("the command");
            assert!(c.1.contains("Favorites") && !c.1.contains("Local"), "{id}: {}", c.1);
            for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
                assert_ne!(l.tr(c.1), c.1, "{id} in {l:?}");
            }
        }
    }

    fn order(layout: &SidebarLayout) -> Vec<SidebarSection> {
        layout.sections().iter().map(|s| s.id).collect()
    }

    fn read(saved: serde_json::Value) -> SidebarLayout {
        serde_json::from_value(saved).unwrap()
    }

    #[test]
    fn a_new_sidebar_shows_every_section_open_in_the_usual_order() {
        let layout = SidebarLayout::default();
        assert_eq!(order(&layout), [Albums, Local, ByDate, Folders, Keywords]);
        assert!(layout.sections().iter().all(|s| !s.hidden && !s.collapsed));
        assert!(layout.is_default());
    }

    #[test]
    fn an_arrangement_survives_saving() {
        let mut layout = SidebarLayout::default();
        layout.move_before(Keywords, Some(Albums));
        layout.set_hidden(Local, true);
        layout.set_collapsed(ByDate, true);
        let saved = serde_json::to_value(&layout).unwrap();
        assert_eq!(saved[0], json!({"id": "keywords", "hidden": false, "collapsed": false}));
        assert_eq!(read(saved), layout);
    }

    #[test]
    fn a_damaged_arrangement_is_made_whole() {
        let layout = read(json!([
            {"id": "keywords", "collapsed": true},
            {"id": "map"},
            "folders",
            {"id": "keywords", "hidden": true},
            {"id": 7},
            null,
            {"id": "albums", "hidden": "yes", "collapsed": 1}
        ]));
        assert_eq!(order(&layout), [Keywords, Folders, Albums, Local, ByDate]);
        assert!(layout.is_collapsed(Keywords) && !layout.is_hidden(Keywords), "the first entry for a section counts");
        assert!(!layout.is_hidden(Albums) && !layout.is_collapsed(Albums), "a flag that isn't true or false is off");
    }

    #[test]
    fn an_unreadable_arrangement_is_the_usual_one() {
        for saved in [json!(null), json!("albums"), json!(3), json!({"albums": true}), json!([])] {
            assert!(read(saved.clone()).is_default(), "{saved}");
        }
    }

    #[test]
    fn a_hidden_section_comes_back_where_and_how_it_was() {
        let mut layout = SidebarLayout::default();
        layout.set_collapsed(ByDate, true);
        layout.set_hidden(ByDate, true);
        assert_eq!(layout.shown().collect::<Vec<_>>(), [Albums, Local, Folders, Keywords]);
        assert!(!layout.is_default());
        layout.set_hidden(ByDate, false);
        assert_eq!(layout.shown().collect::<Vec<_>>(), [Albums, Local, ByDate, Folders, Keywords]);
        assert!(layout.is_collapsed(ByDate));
    }

    #[test]
    fn revealing_a_section_shows_and_opens_it() {
        let mut layout = SidebarLayout::default();
        layout.set_collapsed(Albums, true);
        layout.set_hidden(Albums, true);
        layout.reveal(Albums);
        assert!(!layout.is_hidden(Albums) && !layout.is_collapsed(Albums));
    }

    #[test]
    fn a_section_moves_above_another_or_to_the_end() {
        let mut layout = SidebarLayout::default();
        assert!(layout.move_before(Keywords, Some(Local)));
        assert_eq!(order(&layout), [Albums, Keywords, Local, ByDate, Folders]);
        assert!(layout.move_before(Albums, None));
        assert_eq!(order(&layout), [Keywords, Local, ByDate, Folders, Albums]);

        assert!(!layout.move_before(Local, Some(Local)));
        assert!(!layout.move_before(Local, Some(ByDate)));
        assert!(!layout.move_before(Albums, None));
        assert_eq!(order(&layout), [Keywords, Local, ByDate, Folders, Albums]);
    }

    #[test]
    fn a_move_that_cannot_be_seen_is_no_move() {
        let mut layout = SidebarLayout::default();
        layout.set_hidden(Local, true);
        let was = layout.clone();
        assert!(!layout.move_before(Albums, Some(ByDate)), "Albums is already right above By Date, as far as anyone can see");
        assert_eq!(layout, was);

        assert!(layout.move_before(Local, None));
        assert_eq!(order(&layout), [Albums, ByDate, Folders, Keywords, Local]);
    }

    #[test]
    fn a_moved_section_stays_folded() {
        let mut layout = SidebarLayout::default();
        layout.set_collapsed(Folders, true);
        layout.move_before(Folders, Some(Albums));
        assert!(layout.is_collapsed(Folders));
    }

    #[test]
    fn a_section_moves_one_place_among_the_shown_ones() {
        let mut layout = SidebarLayout::default();
        layout.set_hidden(ByDate, true);

        assert!(layout.can_move(Local, false));
        assert!(layout.move_by(Local, false));
        assert_eq!(layout.shown().collect::<Vec<_>>(), [Albums, Folders, Local, Keywords]);
        assert!(layout.move_by(Local, false));
        assert_eq!(layout.shown().collect::<Vec<_>>(), [Albums, Folders, Keywords, Local]);
        assert!(!layout.can_move(Local, false) && !layout.move_by(Local, false), "the last can't go down");
        assert!(layout.move_by(Folders, true));
        assert_eq!(layout.shown().collect::<Vec<_>>(), [Folders, Albums, Keywords, Local]);
        assert!(!layout.can_move(Folders, true) && !layout.move_by(Folders, true), "the first can't go up");
        assert!(!layout.can_move(ByDate, true) && !layout.move_by(ByDate, true), "a hidden section doesn't move");
    }

    #[test]
    fn collapsed_sections_of_an_older_settings_file_stay_folded() {
        let mut layout = SidebarLayout::default();
        layout.adopt_collapsed(&["byDate".into(), "nonsense".into(), "keywords".into()]);
        assert!(layout.is_collapsed(ByDate) && layout.is_collapsed(Keywords) && !layout.is_collapsed(Albums));
    }

    #[test]
    fn an_arrangement_that_is_asked_for_is_read_strictly() {
        let layout = SidebarLayout::parse(&json!(["keywords", {"id": "albums", "hidden": true, "collapsed": null}])).unwrap();
        assert_eq!(order(&layout), [Keywords, Albums, Local, ByDate, Folders]);
        assert!(layout.is_hidden(Albums) && !layout.is_collapsed(Albums));
        assert!(SidebarLayout::parse(&json!([])).unwrap().is_default());
        for (asked, says) in [
            (json!(null), "must be a list"),
            (json!({"albums": 1}), "must be a list"),
            (json!([{"id": "keywrods", "hidden": true}]), "unknown section `keywrods`"),
            (json!([7]), "names no section"),
            (json!(["albums", {"id": "albums"}]), "`albums` is listed twice"),
            (json!([{"id": "albums", "hidden": "yes"}]), "`hidden` of `albums` must be true or false"),
            (json!([{"id": "albums", "collapsed": 1}]), "`collapsed` of `albums` must be true or false"),
        ] {
            let e = SidebarLayout::parse(&asked).unwrap_err();
            assert!(e.contains(says), "{asked}: {e}");
        }
    }
}
