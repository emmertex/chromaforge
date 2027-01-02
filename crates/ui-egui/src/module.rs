use egui::{Align2, Color32, Rect, Sense, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::state::{RightPanel, ViewMode};
use crate::theme::Tokens;
use crate::widgets::register;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModuleId {
    #[default]
    Library,
    Develop,
    Map,
    Book,
    Slideshow,
    Print,
    Web,

    Export,
}

impl ModuleId {
    pub const ALL: [ModuleId; 8] =
        [ModuleId::Library, ModuleId::Develop, ModuleId::Map, ModuleId::Book, ModuleId::Slideshow, ModuleId::Print, ModuleId::Web, ModuleId::Export];

    pub fn key(self) -> &'static str {
        match self {
            ModuleId::Library => "library",
            ModuleId::Develop => "develop",
            ModuleId::Map => "map",
            ModuleId::Book => "book",
            ModuleId::Slideshow => "slideshow",
            ModuleId::Print => "print",
            ModuleId::Web => "web",
            ModuleId::Export => "export",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ModuleId::Library => "Library",
            ModuleId::Develop => "Develop",
            ModuleId::Map => "Map",
            ModuleId::Book => "Book",
            ModuleId::Slideshow => "Slideshow",
            ModuleId::Print => "Print",
            ModuleId::Web => "Web",
            ModuleId::Export => "Export",
        }
    }

    pub fn parse(s: &str) -> Option<ModuleId> {
        ModuleId::ALL.into_iter().find(|m| m.key().eq_ignore_ascii_case(s) || m.label().eq_ignore_ascii_case(s))
    }

    pub fn is_placeholder(self) -> bool {
        !matches!(self, ModuleId::Library | ModuleId::Develop)
    }

    pub fn command(self) -> &'static str {
        match self {
            ModuleId::Library => "module.library",
            ModuleId::Develop => "module.develop",
            ModuleId::Map => "module.map",
            ModuleId::Book => "module.book",
            ModuleId::Slideshow => "module.slideshow",
            ModuleId::Print => "module.print",
            ModuleId::Web => "module.web",
            ModuleId::Export => "module.export",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right];

    pub fn parse(s: &str) -> Option<Edge> {
        match s {
            "top" => Some(Edge::Top),
            "bottom" | "filmstrip" => Some(Edge::Bottom),
            "left" => Some(Edge::Left),
            "right" => Some(Edge::Right),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Edge::Top => "top",
            Edge::Bottom => "bottom",
            Edge::Left => "left",
            Edge::Right => "right",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EdgeFlags {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl EdgeFlags {
    pub fn get(&self, e: Edge) -> bool {
        match e {
            Edge::Top => self.top,
            Edge::Bottom => self.bottom,
            Edge::Left => self.left,
            Edge::Right => self.right,
        }
    }

    pub fn set(&mut self, e: Edge, on: bool) {
        match e {
            Edge::Top => self.top = on,
            Edge::Bottom => self.bottom = on,
            Edge::Left => self.left = on,
            Edge::Right => self.right = on,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PanelId {
    Presets,
    Edit,
    Crop,
    Remove,
    Masking,
    RedEye,

    Versions,

    History,
    Activity,
    Keywords,
    Info,

    Navigator,

    Catalog,

    /// By Date: the catalog's photos by year, month and day (Library's and Map's left column, after Catalog).
    Dates,

    Folders,

    Collections,

    Publish,

    Local,

    Histogram,

    QuickDevelop,

    Keywording,

    KeywordList,

    Metadata,

    Profiles,

    Reset,

    // Develop's Edit sections, each a panel of the Edit stack ([`DEVELOP_EDIT`]); the key is the section's id
    Custom,
    Light,
    Primaries,
    Hsl,
    Levels,
    ToneEq,
    Curve,
    Mixer,
    Grading,
    Detail,
    Retouch,
    Optics,
    LensBlur,
    Geometry,
    Effects,
    Calibration,
    PluginFilters,

    // The blocks of Web, Print, Slideshow, Book and Map's own columns. Each block has its own id (and so its own fold,
    // hidden and order state), even where two modules call a block the same: `Template Browser` is one panel in each.
    WebTemplates,
    WebSite,
    WebPalette,
    WebAppearance,
    WebImageInfo,
    WebOutput,
    WebUpload,
    WebShare,
    WebGalleries,

    PrintTemplates,
    PrintSaved,
    PrintGuides,
    PrintStyle,
    PrintImage,
    PrintLayout,
    PrintCells,
    PrintMargins,
    PrintPage,
    PrintJob,

    SlideTemplates,
    SlideSaved,
    SlideOptions,
    SlideLayout,
    SlideOverlays,
    SlideBackdrop,
    SlideTitles,
    SlidePlayback,
    SlideMusic,

    BookTemplates,
    BookSaved,
    BookSettings,
    BookAuto,
    BookPage,
    BookGuides,
    BookCell,
    BookText,
    BookType,
    BookBackground,

    MapStyle,
    MapMetadata,
    MapLocations,
    MapTrack,
    MapGeocode,
    MapResults,
}

impl PanelId {
    pub fn parse(s: &str) -> Option<PanelId> {
        serde_json::from_value(json!(s)).ok()
    }

    pub fn key(self) -> String {
        serde_json::to_value(self).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }

    pub fn right_panel(self) -> Option<RightPanel> {
        Some(match self {
            PanelId::Edit => RightPanel::Edit,
            PanelId::Crop => RightPanel::Crop,
            PanelId::Remove => RightPanel::Remove,
            PanelId::Masking => RightPanel::Masking,
            PanelId::RedEye => RightPanel::RedEye,
            PanelId::Versions => RightPanel::Versions,
            PanelId::Activity => RightPanel::Activity,
            PanelId::Keywords => RightPanel::Keywords,
            PanelId::Info => RightPanel::Info,
            PanelId::Presets
            | PanelId::History
            | PanelId::Navigator
            | PanelId::Catalog
            | PanelId::Dates
            | PanelId::Folders
            | PanelId::Local
            | PanelId::Collections
            | PanelId::Publish
            | PanelId::Histogram
            | PanelId::QuickDevelop
            | PanelId::Keywording
            | PanelId::KeywordList
            | PanelId::Metadata
            | PanelId::Profiles
            | PanelId::Reset
            | PanelId::Custom
            | PanelId::Light
            | PanelId::Primaries
            | PanelId::Hsl
            | PanelId::Levels
            | PanelId::ToneEq
            | PanelId::Curve
            | PanelId::Mixer
            | PanelId::Grading
            | PanelId::Detail
            | PanelId::Retouch
            | PanelId::Optics
            | PanelId::LensBlur
            | PanelId::Geometry
            | PanelId::Effects
            | PanelId::Calibration
            | PanelId::PluginFilters
            | PanelId::WebTemplates
            | PanelId::WebSite
            | PanelId::WebPalette
            | PanelId::WebAppearance
            | PanelId::WebImageInfo
            | PanelId::WebOutput
            | PanelId::WebUpload
            | PanelId::WebShare
            | PanelId::WebGalleries
            | PanelId::PrintTemplates
            | PanelId::PrintSaved
            | PanelId::PrintGuides
            | PanelId::PrintStyle
            | PanelId::PrintImage
            | PanelId::PrintLayout
            | PanelId::PrintCells
            | PanelId::PrintMargins
            | PanelId::PrintPage
            | PanelId::PrintJob
            | PanelId::SlideTemplates
            | PanelId::SlideSaved
            | PanelId::SlideOptions
            | PanelId::SlideLayout
            | PanelId::SlideOverlays
            | PanelId::SlideBackdrop
            | PanelId::SlideTitles
            | PanelId::SlidePlayback
            | PanelId::SlideMusic
            | PanelId::BookTemplates
            | PanelId::BookSaved
            | PanelId::BookSettings
            | PanelId::BookAuto
            | PanelId::BookPage
            | PanelId::BookGuides
            | PanelId::BookCell
            | PanelId::BookText
            | PanelId::BookType
            | PanelId::BookBackground
            | PanelId::MapStyle
            | PanelId::MapMetadata
            | PanelId::MapLocations
            | PanelId::MapTrack
            | PanelId::MapGeocode
            | PanelId::MapResults => return None,
        })
    }

    /// One of Develop's Edit sections, drawn in the Edit stack ([`DEVELOP_EDIT`]) rather than a side column.
    pub fn is_edit_section(self) -> bool {
        DEVELOP_EDIT.contains(&self)
    }
}

/// A saved list of panels, without the names this version has no panel for (an older or newer version's), so one such
/// name never makes the whole settings file unreadable.
pub(crate) fn lenient_panels<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<PanelId>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_array().into_iter().flatten().filter_map(|v| v.as_str().and_then(PanelId::parse)).collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModuleLayout {
    pub shown: EdgeFlags,

    pub auto_show: EdgeFlags,

    pub auto_hide: EdgeFlags,
    pub toolbar: bool,

    pub right: RightPanel,

    /// Solo Mode as older settings files held it, one switch a module: `UiState::adopt_panel_folds` moves it to
    /// `UiState::columns`, and it is always false after.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub solo: bool,

    #[serde(deserialize_with = "lenient_panels")]
    pub order: Vec<PanelId>,

    #[serde(deserialize_with = "lenient_panels")]
    pub hidden: Vec<PanelId>,

    pub view: Option<ViewMode>,
    /// F8 / the top bar's button folded the right column away (`right_collapsed`): per module, like `shown`
    pub collapsed: bool,
}

impl Default for ModuleLayout {
    fn default() -> Self {
        ModuleLayout {
            shown: EdgeFlags { top: true, bottom: true, left: false, right: true },
            auto_show: EdgeFlags::default(),
            auto_hide: EdgeFlags::default(),
            toolbar: true,
            right: RightPanel::None,
            solo: false,
            order: Vec::new(),
            hidden: Vec::new(),
            view: None,
            collapsed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenMode {
    #[default]
    Normal,

    FullScreenMenu,

    FullScreen,

    FullScreenHidePanels,
}

impl ScreenMode {
    pub fn parse(s: &str) -> Option<ScreenMode> {
        serde_json::from_value(json!(s)).ok()
    }

    pub fn next(self) -> ScreenMode {
        match self {
            ScreenMode::Normal => ScreenMode::FullScreenMenu,
            ScreenMode::FullScreenMenu => ScreenMode::FullScreen,
            ScreenMode::FullScreen | ScreenMode::FullScreenHidePanels => ScreenMode::Normal,
        }
    }

    pub fn previous(self) -> ScreenMode {
        match self {
            ScreenMode::Normal => ScreenMode::FullScreen,
            ScreenMode::FullScreenMenu => ScreenMode::Normal,
            ScreenMode::FullScreen | ScreenMode::FullScreenHidePanels => ScreenMode::FullScreenMenu,
        }
    }

    pub fn window_fullscreen(self) -> bool {
        self != ScreenMode::Normal
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LightsOut {
    #[default]
    Off,
    Dim,
    Black,
}

impl LightsOut {
    pub fn next(self) -> LightsOut {
        match self {
            LightsOut::Off => LightsOut::Dim,
            LightsOut::Dim => LightsOut::Black,
            LightsOut::Black => LightsOut::Off,
        }
    }

    pub fn alpha(self) -> f32 {
        match self {
            LightsOut::Off => 0.0,
            LightsOut::Dim => 0.8,
            LightsOut::Black => 1.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IdentityPlate {
    pub text: String,

    pub mark: bool,

    pub image: String,

    pub size: f32,

    pub color: Option<[u8; 3]>,
    pub bold: bool,

    pub text_plate: bool,

    pub show_status: bool,

    #[serde(skip)]
    pub setup: Option<crate::plate::Setup>,
}

impl Default for IdentityPlate {
    fn default() -> Self {
        IdentityPlate {
            text: String::new(),
            mark: true,
            image: String::new(),
            size: 17.0,
            color: None,
            bold: false,
            text_plate: false,
            show_status: true,
            setup: None,
        }
    }
}

impl IdentityPlate {
    pub fn graphic(&self) -> Option<&str> {
        (!self.text_plate && !self.image.is_empty()).then_some(self.image.as_str())
    }

    pub fn is_default(&self) -> bool {
        IdentityPlate { setup: None, ..self.clone() } == IdentityPlate::default()
    }
}

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let h = s.trim();
    let h = h.strip_prefix('#').unwrap_or(h);

    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let c = |i: usize| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok());
    Some([c(0)?, c(2)?, c(4)?])
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecondMode {
    Grid,

    #[default]
    Loupe,

    Live,

    Locked,
    Compare,
    Survey,
    Slideshow,
}

impl SecondMode {
    pub fn parse(s: &str) -> Option<SecondMode> {
        serde_json::from_value(json!(s)).ok()
    }
}

pub type ModuleKey = (&'static str, &'static str, &'static str);

pub trait Module: Sync {
    fn id(&self) -> ModuleId;
    fn left_panels(&self) -> &'static [PanelId];
    fn right_panels(&self) -> &'static [PanelId];
    fn toolbar(&self, ui: &mut egui::Ui, app: &mut LccApp);
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp);

    fn keymap(&self) -> &'static [ModuleKey];

    fn own_sides(&self) -> bool {
        false
    }

    /// The module has one side panel, not a left and a right one (Web, Export): the panel is the
    /// right edge, and the left-panel key and Window item act on it too, so no key is a no-op there.
    fn single_panel(&self) -> bool {
        false
    }

    fn command_prefixes(&self) -> &'static [&'static str] {
        &[]
    }
}

struct Library;
struct Develop;

/// How long the status line keeps a refused command's message (seconds).
pub const REFUSAL_STATUS_SECS: f64 = 5.0;

pub const LIBRARY_LEFT: &[PanelId] = &[
    PanelId::Navigator,
    PanelId::Catalog,
    PanelId::Dates,
    PanelId::Folders,
    PanelId::Collections,
    PanelId::Versions,
    PanelId::Publish,
    PanelId::Local,
];
/// Map's left column: the catalog's photo pickers, in Library's order (no Navigator yet).
pub const MAP_LEFT: &[PanelId] = &[PanelId::Catalog, PanelId::Dates, PanelId::Folders, PanelId::Collections];
pub const WEB_RIGHT: &[PanelId] = &[
    PanelId::WebTemplates,
    PanelId::WebSite,
    PanelId::WebPalette,
    PanelId::WebAppearance,
    PanelId::WebImageInfo,
    PanelId::WebOutput,
    PanelId::WebUpload,
    PanelId::WebShare,
    PanelId::WebGalleries,
];
pub const PRINT_LEFT: &[PanelId] = &[PanelId::PrintTemplates, PanelId::PrintSaved, PanelId::PrintGuides];
/// Print's right column. Layout (a grid of cells) and Cells (a package's) are one place in the layout style, so only one
/// of them applies to a print at a time: the one that doesn't is not drawn, as an Edit section that doesn't apply isn't.
pub const PRINT_RIGHT: &[PanelId] = &[
    PanelId::PrintStyle,
    PanelId::PrintImage,
    PanelId::PrintLayout,
    PanelId::PrintCells,
    PanelId::PrintMargins,
    PanelId::PrintPage,
    PanelId::PrintJob,
];
pub const SLIDESHOW_LEFT: &[PanelId] = &[PanelId::SlideTemplates, PanelId::SlideSaved];
pub const SLIDESHOW_RIGHT: &[PanelId] = &[
    PanelId::SlideOptions,
    PanelId::SlideLayout,
    PanelId::SlideOverlays,
    PanelId::SlideBackdrop,
    PanelId::SlideTitles,
    PanelId::SlidePlayback,
    PanelId::SlideMusic,
];
pub const BOOK_LEFT: &[PanelId] = &[PanelId::BookTemplates, PanelId::BookSaved];
pub const BOOK_RIGHT: &[PanelId] = &[
    PanelId::BookSettings,
    PanelId::BookAuto,
    PanelId::BookPage,
    PanelId::BookGuides,
    PanelId::BookCell,
    PanelId::BookText,
    PanelId::BookType,
    PanelId::BookBackground,
];
/// Map's right column: what it always held, now as panels. Search Results is drawn only after a search.
pub const MAP_RIGHT: &[PanelId] =
    &[PanelId::MapStyle, PanelId::MapMetadata, PanelId::MapLocations, PanelId::MapTrack, PanelId::MapGeocode, PanelId::MapResults];
pub const LIBRARY_RIGHT: &[PanelId] = &[PanelId::QuickDevelop, PanelId::Keywording, PanelId::KeywordList, PanelId::Metadata];

pub const DEVELOP_LEFT: &[PanelId] =
    &[PanelId::Navigator, PanelId::Catalog, PanelId::Folders, PanelId::Presets, PanelId::Versions, PanelId::History, PanelId::Collections];
pub const DEVELOP_RIGHT: &[PanelId] = &[PanelId::Edit, PanelId::Crop, PanelId::Remove, PanelId::RedEye, PanelId::Masking];
/// The panels of Develop's Edit stack, one per Edit section, in their default order (`panels::edit::SECTIONS`).
/// The user's order, hidden ones and folds live with the other panels' (`panel.order`, `panel.show`, `panel:<key>`).
pub const DEVELOP_EDIT: &[PanelId] = &[
    PanelId::Custom,
    PanelId::Light,
    PanelId::Primaries,
    PanelId::Hsl,
    PanelId::Levels,
    PanelId::ToneEq,
    PanelId::Curve,
    PanelId::Mixer,
    PanelId::Grading,
    PanelId::Detail,
    PanelId::Retouch,
    PanelId::Optics,
    PanelId::LensBlur,
    PanelId::Geometry,
    PanelId::Effects,
    PanelId::Calibration,
    PanelId::PluginFilters,
];

/// Whether a panel has anything to show now. Print's Layout (a grid's) and Cells (a package's) are one place in the layout
/// style, and Map's Search Results exist after a search: a panel that doesn't apply is not drawn (it keeps its place in
/// the order) and is left out of Window's panel menu. Every other panel always applies.
pub fn panel_applies(app: &LccApp, p: PanelId) -> bool {
    match p {
        PanelId::PrintLayout => matches!(app.print.settings.layout, lcc_print::LayoutStyle::SingleImage { .. }),
        PanelId::PrintCells => !matches!(app.print.settings.layout, lcc_print::LayoutStyle::SingleImage { .. }),
        PanelId::MapResults => !app.map.results.is_empty(),
        _ => true,
    }
}

/// One ordered group of panels: the blocks a column (or a stack, or the tool strip) arranges among themselves. The
/// order is saved per module and per group, and `panel.order` takes a group, so a move in one leaves the others.
pub struct PanelGroup {
    /// `<module>.<group>`, what `panel.order`'s `group` and the catalog's settings name it by.
    pub name: &'static str,
    pub module: ModuleId,
    pub members: &'static [PanelId],
}

/// Every group, by module. Develop's right column and its tool strip are one group (`develop.tools`): the same panels
/// drawn two ways, the strip's list being the longer one.
pub fn groups() -> [PanelGroup; 14] {
    [
        PanelGroup { name: "library.left", module: ModuleId::Library, members: LIBRARY_LEFT },
        PanelGroup { name: "library.right", module: ModuleId::Library, members: LIBRARY_RIGHT },
        PanelGroup { name: "develop.left", module: ModuleId::Develop, members: DEVELOP_LEFT },
        PanelGroup { name: "develop.tools", module: ModuleId::Develop, members: crate::panels::strip::strip_declared(ModuleId::Develop) },
        PanelGroup { name: "develop.edit", module: ModuleId::Develop, members: DEVELOP_EDIT },
        PanelGroup { name: "map.left", module: ModuleId::Map, members: MAP_LEFT },
        PanelGroup { name: "map.right", module: ModuleId::Map, members: MAP_RIGHT },
        PanelGroup { name: "book.left", module: ModuleId::Book, members: BOOK_LEFT },
        PanelGroup { name: "book.right", module: ModuleId::Book, members: BOOK_RIGHT },
        PanelGroup { name: "print.left", module: ModuleId::Print, members: PRINT_LEFT },
        PanelGroup { name: "print.right", module: ModuleId::Print, members: PRINT_RIGHT },
        PanelGroup { name: "slideshow.left", module: ModuleId::Slideshow, members: SLIDESHOW_LEFT },
        PanelGroup { name: "slideshow.right", module: ModuleId::Slideshow, members: SLIDESHOW_RIGHT },
        PanelGroup { name: "web.right", module: ModuleId::Web, members: WEB_RIGHT },
    ]
}

/// The name of the column Develop's Edit panels are in.
pub const DEVELOP_RIGHT_COLUMN: &str = "develop.right";

/// A side column of foldable panels: a module's left or right side.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    /// `<module>.<left|right>`, what the settings and the catalog name it by.
    pub name: &'static str,
    pub module: ModuleId,
    pub edge: Edge,
    pub panels: &'static [PanelId],
}

/// Every side column with foldable panels. Develop's right one is the Edit stack. The histogram is above the panels and
/// is not one of them: Solo Mode, Expand All and Collapse All leave it alone.
pub fn columns() -> impl Iterator<Item = Column> {
    groups().into_iter().filter(|g| g.name != "develop.tools").map(|g| {
        let name = if g.members == DEVELOP_EDIT { DEVELOP_RIGHT_COLUMN } else { g.name };
        let edge = if name.ends_with(".left") { Edge::Left } else { Edge::Right };
        Column { name, module: g.module, edge, panels: g.members }
    })
}

impl Column {
    /// Whether the histogram is pinned at the top of this column, above its panels.
    pub fn has_histogram(&self) -> bool {
        self.edge == Edge::Right && matches!(self.module, ModuleId::Library | ModuleId::Develop)
    }
}

/// `module`'s column that holds panel `p`.
pub fn column_of(module: ModuleId, p: PanelId) -> Option<Column> {
    columns().find(|c| c.module == module && c.panels.contains(&p))
}

/// The columns of foldable panels on screen's module, left first. The Import tab has none: Library's are behind it.
pub fn columns_here(app: &LccApp) -> Vec<Column> {
    if crate::import_tab::showing(app) {
        return Vec::new();
    }
    columns().filter(|c| c.module == app.ui.module).collect()
}

/// Whether `panel.solo` with no side is on: Solo Mode in every column of the module.
pub fn solo_here(app: &LccApp) -> bool {
    let here = columns_here(app);
    !here.is_empty() && here.iter().all(|c| app.ui.solo(c.name))
}

/// The columns a command's optional `side` names: that one, or every column of the module.
fn columns_param(app: &LccApp, p: &Value) -> Result<Vec<Column>, String> {
    let mut here = columns_here(app);
    if let Some(side) = p.get("side").filter(|v| !v.is_null()) {
        let edge = match side.as_str() {
            Some("left") => Edge::Left,
            Some("right") => Edge::Right,
            _ => return Err(format!("side: {side} is not left or right")),
        };
        here.retain(|c| c.edge == edge);
        if here.is_empty() {
            return Err(format!("no panels that fold on the {} side here", edge.key()));
        }
    } else if here.is_empty() {
        return Err("no panels that fold here".into());
    }
    Ok(here)
}

/// The group a declared list of panels (a column, the Edit stack or the tool strip) belongs to.
pub fn group_of(declared: &[PanelId]) -> Option<PanelGroup> {
    let declared = if declared == DEVELOP_RIGHT { crate::panels::strip::strip_declared(ModuleId::Develop) } else { declared };
    groups().into_iter().find(|g| g.members == declared)
}

/// A group's panels in the order `saved` (a module's flat list) holds them. A panel the list doesn't know is one added
/// since it was saved: it goes where it is declared, before the declared panel after it (the Library's Histogram above
/// Quick Develop). A shorter list (an agent's "this one first") keeps the rest after it, as declared.
pub fn arrange(saved: &[PanelId], members: &[PanelId]) -> Vec<PanelId> {
    let mut out: Vec<PanelId> = Vec::new();
    for p in saved {
        if members.contains(p) && !out.contains(p) {
            out.push(*p);
        }
    }
    let missing: Vec<(usize, PanelId)> = members.iter().copied().enumerate().filter(|(_, p)| !out.contains(p)).collect();
    if let [(i, p)] = missing[..] {
        let at = members.get(i + 1..).unwrap_or_default().iter().find_map(|q| out.iter().position(|o| o == q)).unwrap_or(out.len());
        out.insert(at, p);
    } else {
        out.extend(missing.into_iter().map(|(_, p)| p));
    }
    out
}

/// `flat` with one group's panels put in `wanted` order: the panels named come first, in that order, and the rest of
/// the group follows as it was (an agent's "this one first"). Panels of other groups are not touched.
pub fn place_group(flat: &[PanelId], members: &[PanelId], wanted: &[PanelId]) -> Vec<PanelId> {
    let mut group: Vec<PanelId> = Vec::new();
    for p in wanted {
        if members.contains(p) && !group.contains(p) {
            group.push(*p);
        }
    }
    let rest: Vec<PanelId> = arrange(flat, members).into_iter().filter(|p| !group.contains(p)).collect();
    group.extend(rest);
    let mut out: Vec<PanelId> = flat.iter().copied().filter(|p| !members.contains(p)).collect();
    out.extend(group);
    out
}

/// `group`, a group's whole order, with the panels of `named` (some of it) taking the places the named ones held: a
/// column that shows only part of a group (Develop's right column is five of the tool strip's seven) reorders its
/// own panels and leaves the others where they are.
pub fn fill_places(group: &[PanelId], named: &[PanelId]) -> Vec<PanelId> {
    let mut incoming = named.iter().copied().filter(|p| group.contains(p));
    group.iter().map(|p| if named.contains(p) { incoming.next().unwrap_or(*p) } else { *p }).collect()
}

pub const LIBRARY_KEYS: &[ModuleKey] = &[
    ("\\", "view.filterBar", "{}"),
    ("Home", "library.first", "{}"),
    ("End", "library.last", "{}"),
    ("Cmd+Shift+U", "develop.wb", r#"{"mode": "auto"}"#),
    ("O", "view.people", "{}"),
    ("Cmd+Left", "library.previous", "{}"),
    ("Cmd+Right", "library.next", "{}"),
    crate::help_overlay::KEY,
];

pub const DEVELOP_KEYS: &[ModuleKey] = &[
    ("Cmd+U", "develop.auto", "{}"),
    ("Cmd+Shift+U", "develop.wb", r#"{"mode": "auto"}"#),
    ("Alt+Shift+Q", "spot.cycleMode", "{}"),
    ("Home", "library.first", "{}"),
    ("End", "library.last", "{}"),
    ("Cmd+N", "version.create", "{}"),
    ("Cmd+Shift+N", "dialog.createPreset", "{}"),
    ("Cmd+Left", "library.previous", "{}"),
    ("Cmd+Right", "library.next", "{}"),
    ("Cmd+Shift+H", "view.toolOverlay", r#"{"mode": "always"}"#),
    crate::help_overlay::KEY,
];

impl Module for Library {
    fn id(&self) -> ModuleId {
        ModuleId::Library
    }
    fn left_panels(&self) -> &'static [PanelId] {
        LIBRARY_LEFT
    }
    fn right_panels(&self) -> &'static [PanelId] {
        LIBRARY_RIGHT
    }
    fn toolbar(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        crate::panels::bottombar::show(app, ui);
    }
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        views(ui, app);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        LIBRARY_KEYS
    }
}

impl Module for Develop {
    fn id(&self) -> ModuleId {
        ModuleId::Develop
    }
    fn left_panels(&self) -> &'static [PanelId] {
        DEVELOP_LEFT
    }
    fn right_panels(&self) -> &'static [PanelId] {
        DEVELOP_RIGHT
    }
    fn toolbar(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        crate::panels::bottombar::show(app, ui);
    }
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        views(ui, app);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        DEVELOP_KEYS
    }
}

static LIBRARY: Library = Library;
static DEVELOP: Develop = Develop;
static SLIDESHOW: SlideshowModule = SlideshowModule;

struct SlideshowModule;

const SLIDESHOW_KEYS: &[ModuleKey] = &[("Enter", "slideshow.play", "{}"), ("Alt+Enter", "slideshow.preview", "{}"), crate::help_overlay::KEY];

impl Module for SlideshowModule {
    fn id(&self) -> ModuleId {
        ModuleId::Slideshow
    }
    fn left_panels(&self) -> &'static [PanelId] {
        SLIDESHOW_LEFT
    }
    fn right_panels(&self) -> &'static [PanelId] {
        SLIDESHOW_RIGHT
    }
    fn toolbar(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        crate::slideshow_ui::toolbar(app, ui);
    }
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        crate::slideshow_ui::center(app, ui);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        SLIDESHOW_KEYS
    }
    fn command_prefixes(&self) -> &'static [&'static str] {
        &["slideshow."]
    }
    fn own_sides(&self) -> bool {
        true
    }
}
static PRINT: crate::print_ui::PrintModule = crate::print_ui::PrintModule;
use crate::web_module::WEB;

pub fn get(id: ModuleId) -> &'static dyn Module {
    match id {
        ModuleId::Library => &LIBRARY,
        ModuleId::Develop => &DEVELOP,
        ModuleId::Map => &crate::map::MAP,
        ModuleId::Book => &crate::book::BOOK,
        ModuleId::Slideshow => &SLIDESHOW,
        ModuleId::Print => &PRINT,
        ModuleId::Web => &WEB,
        ModuleId::Export => &crate::export_module::EXPORT,
    }
}

fn views(ui: &mut egui::Ui, app: &mut LccApp) {
    use crate::panels;

    panels::compare::prepare(app);
    panels::alternatives::show(app, ui);
    let rect = ui.available_rect_before_wrap();
    crate::view_state::around(app, ui, rect, |app, ui| match app.ui.view {
        ViewMode::PhotoGrid | ViewMode::SquareGrid => panels::grid::show(app, ui),
        ViewMode::Detail => panels::detail::show(app, ui),
        ViewMode::Compare => panels::compare::show_compare(app, ui),
        ViewMode::Survey => panels::compare::show_survey(app, ui),
        ViewMode::Reference => panels::compare::show_reference(app, ui),
        ViewMode::People => panels::people::show(app, ui),
    })
}

pub fn owner(p: RightPanel) -> Option<ModuleId> {
    match p {
        RightPanel::None => None,
        RightPanel::Versions | RightPanel::Activity | RightPanel::Keywords | RightPanel::Info => Some(ModuleId::Library),
        RightPanel::Edit | RightPanel::Crop | RightPanel::Remove | RightPanel::Masking | RightPanel::RedEye | RightPanel::Profiles => {
            Some(ModuleId::Develop)
        }
    }
}
pub fn can_show(module: ModuleId, p: RightPanel) -> bool {
    match (module, owner(p)) {
        (ModuleId::Library | ModuleId::Develop, Some(owner)) => owner == module,
        _ => true,
    }
}
fn panel_of_command(id: &str) -> Option<RightPanel> {
    Some(match id {
        "panel.edit" => RightPanel::Edit,
        "panel.profiles" => RightPanel::Profiles,
        "panel.crop" => RightPanel::Crop,
        "panel.remove" => RightPanel::Remove,
        "panel.masking" => RightPanel::Masking,
        "panel.redeye" => RightPanel::RedEye,
        "panel.keywords" | "panel.editKeywords" => RightPanel::Keywords,
        _ => return None,
    })
}
pub fn show_edit_for_section(app: &mut LccApp) -> bool {
    if !can_show(app.ui.module, RightPanel::Edit) {
        return false;
    }
    app.ui.right = RightPanel::Edit;
    app.ui.right_collapsed = false;
    app.ui.right_edge = true;
    app.ui.hidden_panels.retain(|h| h.right_panel() != Some(RightPanel::Edit));
    true
}
/// `section.<id>`: folds or unfolds an Edit section (⌥ / `solo`: opens it alone), from the Edit panel's header,
/// Window ▸ Right Panels and ⌘1–9. A section whose panel is hidden is shown again, open. In Library there is no Edit
/// panel to open a section of: nothing happens.
pub fn run_section(app: &mut LccApp, id: &str, solo: bool) {
    if !show_edit_for_section(app) {
        return;
    }
    // an id with no section panel (an older command's) has nothing to fold
    let Some(p) = PanelId::parse(id).filter(|p| p.is_edit_section()) else { return };
    let hidden = app.ui.hidden_panels.contains(&p);
    if solo {
        app.ui.hidden_panels.retain(|h| *h != p);
        app.ui.solo_section(id);
    } else if hidden {
        app.ui.show_section(id);
    } else {
        app.ui.toggle_section(id);
    }
}

/// The sections ⌘1–⌘9 count, top to bottom: the panels of the module's right column that are drawn now, in the user's
/// order (in Develop, the Edit stack's). HSL Curves keeps its place on a black-and-white photo, where it isn't drawn, so
/// that the keys after it stay put from one photo to the next.
pub fn numbered_sections(app: &LccApp) -> Vec<PanelId> {
    let develop = app.ui.module == ModuleId::Develop;
    let declared = if develop { DEVELOP_EDIT } else { get(app.ui.module).right_panels() };
    crate::panels::classic::ordered(app, declared)
        .into_iter()
        .filter(|p| if develop { crate::panels::edit::section_numbered(app, *p) } else { panel_applies(app, *p) })
        .collect()
}

/// `view.section<n>` (⌘1–⌘9): folds or unfolds the `n`th of [`numbered_sections`]. If it wasn't on screen (the column
/// hidden, or another tool or panel in it), it comes on screen open. A position with no section does nothing.
pub fn run_section_at(app: &mut LccApp, n: usize) {
    // the Import tab's columns have no numbered sections, and Library's are off screen
    if crate::import_tab::showing(app) {
        return;
    }
    let Some(p) = n.checked_sub(1).and_then(|i| numbered_sections(app).get(i).copied()) else { return };
    let column = edge_visible(app, Edge::Right);
    if app.ui.module == ModuleId::Develop {
        if app.session.active().is_none() {
            return;
        }
        if !crate::panels::edit::section_applies(app, p) {
            // said in the status line, as a refused command is: a key's own error would be dropped
            app.ui.status = crate::i18n::tr("HSL Curves isn’t available for a black-and-white photo").to_string();
            app.ui.status_refusal = (app.ui.status.clone(), app.ui.status_refusal.1.wrapping_add(1));
            return;
        }
        let on_screen = column && app.ui.right == RightPanel::Edit;
        if show_edit_for_section(app) {
            let key = p.key();
            let open = !on_screen || !app.ui.section_open(&key);
            app.ui.set_section_open(&key, open);
        }
        return;
    }
    // Library's column gives way to Keywords, Info, Versions and Activity
    let replaced = app.ui.module == ModuleId::Library && app.ui.right != RightPanel::None;
    if column && !replaced {
        crate::panels::classic::toggle(app, p);
    } else {
        set_edge(app, Edge::Right, true);
        if replaced {
            app.ui.right = RightPanel::None;
        }
        crate::panels::classic::set_open(app, p, true);
    }
}

fn implied(module: ModuleId, view: ViewMode, right: RightPanel) -> ModuleId {
    let editing = right.is_edit_tool() || (right == RightPanel::None && module == ModuleId::Develop);
    if view == ViewMode::Reference || (view == ViewMode::Detail && editing) { ModuleId::Develop } else { ModuleId::Library }
}

fn capture(app: &LccApp) -> ModuleLayout {
    let u = &app.ui;
    let right = match u.module {
        ModuleId::Library if u.right.is_edit_tool() => RightPanel::None,
        _ => u.right,
    };
    ModuleLayout {
        shown: EdgeFlags { top: u.module_bar, bottom: u.filmstrip, left: u.left_panel, right: u.right_edge },
        auto_show: u.auto_show,
        auto_hide: u.auto_hide,
        toolbar: u.toolbar,
        right,
        solo: false,
        order: u.panel_order.clone(),
        hidden: u.hidden_panels.clone(),
        view: (u.module == ModuleId::Library).then_some(u.view),
        collapsed: u.right_collapsed,
    }
}

fn apply(app: &mut LccApp, l: &ModuleLayout, full: bool) {
    let u = &mut app.ui;
    u.module_bar = l.shown.top;
    u.filmstrip = l.shown.bottom;
    u.left_panel = l.shown.left;
    u.right_edge = l.shown.right;
    u.right_collapsed = l.collapsed;
    u.auto_show = l.auto_show;
    u.auto_hide = l.auto_hide;
    u.toolbar = l.toolbar;
    u.panel_order = l.order.clone();
    u.hidden_panels = l.hidden.clone();
    if full {
        u.right = l.right;
    }
}

fn swap(app: &mut LccApp, to: ModuleId, full: bool) {
    let from = app.ui.module;
    if from == to {
        return;
    }
    let saved = capture(app);
    app.ui.layouts.insert(from, saved);
    app.ui.swap_histogram(to);
    app.ui.previous_module = Some(from);
    app.ui.module = to;

    app.session.module_switched(to.key());
    if let Some(l) = app.ui.layouts.get(&to).cloned() {
        apply(app, &l, full);
    } else {
        // its own panels, not those hidden in the module left; the columns stay as they are
        app.ui.hidden_panels = crate::UiState::default().hidden_panels;
        crate::panel_widths::first_visit(app, to);
    }

    if to == ModuleId::Library && app.ui.right.is_edit_tool() {
        app.ui.right = RightPanel::None;
    }
}

/// The Import tab opens over Library: the module it opens from keeps its own panels, and Library's are what is there
/// when the tab is left.
pub(crate) fn to_library_for_import(app: &mut LccApp) {
    if app.ui.module != ModuleId::Library {
        // Undo has no step for it: the tab is not one of the modules it goes back through
        app.without_view_steps(|app| swap(app, ModuleId::Library, true));
        app.ui.tool.clear();
        let _ = app.session.end_interaction();
    }
    // culling happens in Library's grid and loupe
    if !matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid | ViewMode::Detail) {
        app.ui.view = app.ui.grid_style;
    }
}

/// Go to the module an Undo or Redo brought back, from the Import tab too: left waiting there, the request would
/// take over whichever module is opened next.
pub(crate) fn follow_undo(app: &mut LccApp) {
    if let Some(key) = app.session.take_module_request()
        && let Some(to) = ModuleId::parse(&key)
        && to != app.ui.module
    {
        let _ = switch(app, to);
    }
}

pub fn sync(app: &mut LccApp) {
    follow_undo(app);
    app.session.follow_module(app.ui.module.key());
    let now = (app.ui.view, app.ui.right);
    if app.ui.module.is_placeholder() {
        match app.ui.placeholder_from {
            None => app.ui.placeholder_from = Some(now),
            Some(was) if was != now => {
                app.ui.placeholder_from = None;
                swap(app, implied(app.ui.module, now.0, now.1), false);
            }
            _ => {}
        }
        return;
    }
    let want = implied(app.ui.module, now.0, now.1);
    if want != app.ui.module {
        swap(app, want, false);
    } else if app.ui.module == ModuleId::Library && app.ui.right.is_edit_tool() {
        // a path that set an editing panel without the view that enters Develop: Library never
        // shows one
        app.ui.right = RightPanel::None;
    } else if app.ui.module == ModuleId::Develop && owner(app.ui.right) == Some(ModuleId::Library) {
        // the same the other way: Develop's Reference view holds the module, so a Library panel set
        // by a path that doesn't leave the view would show in Develop
        app.ui.right = RightPanel::None;
    } else if app.ui.module == ModuleId::Library && app.ui.view != ViewMode::Detail && app.ui.view != ViewMode::Reference {
        if let Some(l) = app.ui.layouts.get_mut(&ModuleId::Library) {
            l.view = Some(app.ui.view);
        } else {
            let mut captured = capture(app);
            captured.view = Some(app.ui.view);
            app.ui.layouts.insert(ModuleId::Library, captured);
        }
    }
}

pub fn switch(app: &mut LccApp, to: ModuleId) -> Result<Value, String> {
    app.leave_fullscreen_preview();
    // in the new look Export is a popup over the module showing
    if to == ModuleId::Export && app.compact() {
        app.run("dialog.export", json!({}))?;
        return Ok(json!({"module": app.ui.module}));
    }
    // the Import tab shares Library's id, so Library is a switch from there too
    let importing = crate::import_tab::showing(app);
    if app.ui.module == to {
        if importing {
            crate::import_tab::switch(app, crate::import_tab::Tab::Library)?;
        }
        return Ok(json!({"module": to}));
    }

    if importing {
        if crate::import_tab::acts_in_place(to) && app.session.source == lcc_engine::LibrarySource::Folder && app.session.active().is_some() {
            return crate::import_tab::open_without_import(app, to);
        }
        let _ = crate::import_tab::switch(app, crate::import_tab::Tab::Library);
    } else if app.ui.import_develop && to != ModuleId::Library && !crate::import_tab::acts_in_place(to) {
        crate::import_tab::end_without_import(app);
    }
    match to {
        ModuleId::Develop => {
            if app.session.active().is_none() {
                let first = app.session.visible().first().copied();
                let Some(first) = first else { return Err("Develop needs a photo: the catalog is empty".into()) };
                app.run("library.select", json!({"ids": [first.0]}))?;
            }
            swap(app, to, true);
            if app.ui.view != ViewMode::Reference {
                app.ui.view = ViewMode::Detail;
            }
            if !app.ui.right.is_edit_tool() {
                app.ui.right = RightPanel::Edit;
            }
        }
        ModuleId::Library => {
            swap(app, to, true);

            if let Some(v) = app.ui.layouts.get(&ModuleId::Library).and_then(|l| l.view) {
                app.ui.view = v;
            }
            if app.ui.view == ViewMode::Reference {
                app.ui.view = ViewMode::Detail;
            }
            if app.ui.right.is_edit_tool() {
                app.ui.right = RightPanel::None;
            }
            app.ui.tool.clear();
        }
        _ => {
            swap(app, to, true);
            app.ui.placeholder_from = Some((app.ui.view, app.ui.right));
        }
    }
    let _ = app.session.end_interaction();
    Ok(json!({"module": app.ui.module, "previous": app.ui.previous_module}))
}

fn bool_param(p: &Value, key: &str) -> Option<bool> {
    p.get(key).and_then(Value::as_bool)
}

/// Whether an edge is switched on. The Import tab shares Library's id but has side columns of its own,
/// so it has a state of its own for them.
pub(crate) fn edge_shown(app: &LccApp, e: Edge) -> bool {
    let importing = crate::import_tab::showing(app);
    match e {
        Edge::Top => app.ui.module_bar,
        Edge::Bottom => app.ui.filmstrip,
        Edge::Left if importing => app.ui.import_sources_shown,
        Edge::Right if importing => app.ui.import_settings_shown,
        Edge::Left => app.ui.left_panel,
        Edge::Right => app.ui.right_edge && !app.ui.right_collapsed,
    }
}

/// The width of a side column, the Import tab's own while that is on show.
fn side_width(app: &LccApp, left: bool) -> f32 {
    match (crate::import_tab::showing(app), left) {
        (true, true) => app.ui.import_sources_width,
        (true, false) => app.ui.import_settings_width,
        (false, true) => app.ui.left_width,
        (false, false) => app.ui.right_width,
    }
}

pub fn toggle_left(app: &mut LccApp) {
    let on = !edge_shown(app, Edge::Left);
    set_edge(app, Edge::Left, on);
}

pub fn toggle_right(app: &mut LccApp) -> bool {
    let on = !edge_shown(app, Edge::Right);
    if on || crate::import_tab::showing(app) {
        set_edge(app, Edge::Right, on);
    } else {
        app.ui.right_collapsed = true;
        app.ui.peek.set(Edge::Right, false);
    }
    on
}

fn set_edge(app: &mut LccApp, e: Edge, on: bool) {
    let importing = crate::import_tab::showing(app);
    match e {
        Edge::Top => app.ui.module_bar = on,
        Edge::Bottom => app.ui.filmstrip = on,
        Edge::Left if importing => app.ui.import_sources_shown = on,
        Edge::Right if importing => app.ui.import_settings_shown = on,
        Edge::Left => app.ui.left_panel = on,
        Edge::Right => {
            app.ui.right_edge = on;

            if on {
                app.ui.right_collapsed = false;
            }
        }
    }
    app.ui.peek.set(e, false);
}

fn edges_json(app: &LccApp) -> Value {
    json!({
        "module": app.ui.module,
        "top": app.ui.module_bar, "bottom": app.ui.filmstrip, "left": edge_shown(app, Edge::Left), "right": edge_shown(app, Edge::Right),
        "toolbar": app.ui.toolbar, "autoShow": app.ui.auto_show, "autoHide": app.ui.auto_hide, "solo": solo_here(app),
        "soloSides": columns_here(app).iter().map(|c| (c.edge.key().to_string(), json!(app.ui.solo(c.name)))).collect::<serde_json::Map<_, _>>(),
    })
}

pub const SHELL_COMMANDS: &[crate::menus::UiCommand] = &[
    ("module.switch", "Switch Module", None, ""),
    ("module.library", "Library", None, "Window>Modules"),
    ("module.develop", "Develop", None, "Window>Modules"),
    ("module.map", "Map", None, "Window>Modules"),
    ("module.book", "Book", None, "Window>Modules"),
    ("module.slideshow", "Slideshow", None, "Window>Modules"),
    ("module.print", "Print", None, "Window>Modules"),
    ("module.web", "Web", None, "Window>Modules"),
    ("module.export", "Export", None, "Window>Modules"),
    ("module.previous", "Go Back to Previous Module", None, "Window"),
    ("module.help", "Module Shortcuts", None, "Help"),
    ("module.setVisible", "Show Module in Picker", None, ""),
    ("panel.toggle", "Toggle Panel", None, ""),
    ("panel.top", "Show Module Picker", None, "Window>Panels"),
    ("panel.bottom", "Show Filmstrip", Some("F6"), "Window>Panels"),
    ("panel.left", "Show Left Module Panels", Some("Cmd+Shift+L"), "Window>Panels"),
    ("panel.right", "Show Right Module Panels", None, "Window>Panels"),
    ("panel.sides", "Toggle Side Panels", None, "Window>Panels"),
    ("panel.all", "Toggle All Panels", None, "Window>Panels"),
    ("panel.toolbar", "Show Toolbar", None, "Window>Panels"),
    ("panel.autoShow", "Auto Hide & Show", None, ""),
    ("panel.autoHide", "Auto Hide", None, ""),
    // {on?, side?}: Solo Mode in one side column (left | right), or in both
    ("panel.solo", "Solo Mode", None, "Window>Panels"),
    // {side?}: fold or unfold every panel of one side column, or of both
    ("panel.expandAll", "Expand All Panels", None, ""),
    ("panel.collapseAll", "Collapse All Panels", None, ""),
    ("panel.show", "Show Panel", None, ""),
    ("panel.order", "Panel Order", None, ""),
    ("panel.state", "Panel State", None, ""),
    ("view.loupe", "Loupe", None, "Window>Modules"),
    ("view.screenMode", "Next Screen Mode", None, "Window>Screen Mode"),
    ("view.screenModePrevious", "Previous Screen Mode", None, "Window>Screen Mode"),
    // (a key in every key set on macOS: Full Screen hides the menu bar)
    ("view.screenModeNormal", "Normal", if cfg!(target_os = "macos") { Some("Cmd+Alt+F") } else { None }, "Window>Screen Mode"),
    ("view.screenModeMenubar", "Full Screen with Menubar", None, "Window>Screen Mode"),
    ("view.screenModeFull", "Full Screen", None, "Window>Screen Mode"),
    ("view.lightsOut", "Next Lights Out Mode", None, "Window>Lights Out"),
    ("view.identityPlate", "Identity Plate", None, ""),
    ("view.activityList", "Show Running Tasks", None, ""),
    ("dialog.identityPlateImage", "Choose Identity Plate Image…", None, ""),
    ("dialog.identityPlateSetup", "Identity Plate Setup…", None, "Edit"),
    ("second.grid", "Secondary Grid", None, "Window>Secondary Display"),
    ("second.loupe", "Secondary Loupe", None, "Window>Secondary Display"),
    ("second.live", "Secondary Loupe – Live", None, "Window>Secondary Display"),
    ("second.locked", "Secondary Loupe – Locked", None, "Window>Secondary Display"),
    ("second.compare", "Secondary Compare", None, "Window>Secondary Display"),
    ("second.survey", "Secondary Survey", None, "Window>Secondary Display"),
    ("second.slideshow", "Secondary Slideshow", None, "Window>Secondary Display"),
    ("second.filmstrip", "Secondary Filmstrip", None, "Window>Secondary Display"),
    // (only macOS has it; a key in every key set, as Show Secondary Display's)
    ("second.fullScreen", "Secondary Full Screen", if cfg!(target_os = "macos") { Some("Cmd+Shift+F11") } else { None }, "Window>Secondary Display"),
    ("photo.flagToggle", "Toggle Flagged Status", None, "Photo>Set Flag"),
    ("slideshow.get", "Slideshow Settings", None, ""),
    ("slideshow.set", "Set Slideshow Settings", None, ""),
    ("slideshow.toggleGuides", "Show Guides", None, ""),
    ("slideshow.reset", "Reset Slideshow Settings", None, ""),
    ("slideshow.applyTemplate", "Apply Slideshow Template", None, ""),
    ("slideshow.saveTemplate", "Save Slideshow Template", None, "Slideshow"),
    ("slideshow.deleteTemplate", "Delete Slideshow Template", None, ""),
    ("slideshow.createTemplateFolder", "New Slideshow Template Folder", None, ""),
    ("slideshow.renameTemplateFolder", "Rename Slideshow Template Folder", None, ""),
    ("slideshow.deleteTemplateFolder", "Delete Slideshow Template Folder", None, ""),
    ("slideshow.moveTemplate", "Move Slideshow Template to Folder", None, ""),
    ("slideshow.saveSlideshow", "Create Saved Slideshow", None, "Slideshow"),
    ("slideshow.openSaved", "Open Saved Slideshow", None, ""),
    ("slideshow.closeSaved", "Close Saved Slideshow", None, ""),
    ("slideshow.deleteSaved", "Delete Saved Slideshow", None, ""),
    ("slideshow.play", "Run Slideshow", None, "Slideshow"),
    ("slideshow.preview", "Preview Slideshow", None, "Slideshow"),
    ("slideshow.stop", "End Slideshow", None, ""),
    ("slideshow.pause", "Pause Slideshow", None, ""),
    ("slideshow.next", "Next Slide", None, "Slideshow"),
    ("slideshow.previous", "Previous Slide", None, "Slideshow"),
    ("slideshow.addMusic", "Add Slideshow Music", None, ""),
    ("slideshow.clearMusic", "Clear Slideshow Music", None, ""),
    ("slideshow.exportJpeg", "Export JPEG Slideshow…", None, "Slideshow"),
    ("slideshow.exportPdf", "Export PDF Slideshow…", None, "Slideshow"),
    ("slideshow.exportVideo", "Export Video Slideshow…", None, "Slideshow"),
    ("slideshow.export", "Export Slideshow", None, ""),
    ("slideshow.exportStatus", "Slideshow Export Status", None, ""),
    ("slideshow.renderSlide", "Slideshow Slide Preview", None, ""),
    ("slideshow.importTemplate", "Import Slideshow Template", None, ""),
    ("slideshow.exportTemplate", "Export Slideshow Template", None, ""),
    ("slideshow.renameTemplate", "Rename Slideshow Template", None, ""),
    ("slideshow.addText", "Add Text Overlay…", None, ""),
    // the playback keys' ids from before #2065 (menus and scripts keep working)
    ("slideshow.togglePause", "Pause / Resume Slideshow", None, ""),
    ("slideshow.end", "End Slideshow", None, ""),
    ("webui.export", "Export Web Gallery…", None, ""),
    ("webui.upload", "Upload Web Gallery", None, ""),
    ("webui.shareImmich", "Share Web Gallery via Immich", None, ""),
    ("webui.reload", "Reload Preview", None, "Web"),
    ("webui.previewInBrowser", "Preview in Browser…", None, "Web"),
    ("webui.applyTemplate", "Apply Web Template", None, ""),
    ("webui.saveTemplate", "Save Web Template", None, "Web"),
    ("webui.deleteTemplate", "Delete Web Template", None, ""),
    ("webui.createTemplateFolder", "New Web Template Folder", None, ""),
    ("webui.renameTemplateFolder", "Rename Web Template Folder", None, ""),
    ("webui.deleteTemplateFolder", "Delete Web Template Folder", None, ""),
    ("webui.moveTemplate", "Move Web Template to Folder", None, ""),
    ("webui.templates", "Web Templates", None, ""),
    ("webui.guides", "Show Web Guides", None, "Web"),
    ("book.new", "New Book", None, ""),
    ("book.get", "Book Document", None, ""),
    ("book.preferences", "Book Preferences", None, ""),
    ("book.autoLayout", "Auto Layout", None, ""),
    ("book.clearLayout", "Clear Layout", None, ""),
    ("book.addPage", "Add Page", None, ""),
    ("book.removePage", "Remove Page", None, ""),
    ("book.movePage", "Move Page", None, ""),
    ("book.template", "Change Page Template", None, ""),
    ("book.place", "Place Photo", None, ""),
    ("book.swap", "Swap Photos", None, ""),
    ("book.text", "Set Cell Text", None, ""),
    ("book.pageText", "Page Text", None, ""),
    ("book.textPreset", "Text Style Preset", None, ""),
    ("book.guides", "Guides", None, ""),
    ("book.toggleGuides", "Show Guides", None, ""),
    ("book.refreshCaptions", "Update Metadata Based Captions", None, ""),
    ("book.favorite", "Favorite Template", None, ""),
    ("book.templates", "Page Templates", None, ""),
    ("book.presets", "Auto Layout Presets", None, ""),
    ("book.settings", "Book Settings", None, ""),
    ("book.cell", "Cell Settings", None, ""),
    ("book.photoText", "Photo Text", None, ""),
    ("book.type", "Type", None, ""),
    ("book.background", "Background", None, ""),
    ("book.pageNumbers", "Page Numbers", None, ""),
    ("book.undo", "Undo Book Edit", None, ""),
    ("book.redo", "Redo Book Edit", None, ""),
    ("book.view", "Book View", None, ""),
    ("book.go", "Go to Book Page", None, ""),
    ("book.headerBar", "Show Header Bar", None, ""),
    ("book.infoOverlay", "Show Info Overlay", None, ""),
    ("book.select", "Select Book Cell", None, ""),
    ("book.export", "Export Book…", None, ""),
    ("book.exportStatus", "Book Export Status", None, ""),
    ("book.save", "Save Book", None, ""),
    ("book.open", "Open Saved Book", None, ""),
    ("book.saved", "Saved Books", None, ""),
    ("book.deleteSaved", "Delete Saved Book", None, ""),
];

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    // a panel's menu item is off where the module doesn't show the panel (the key for a Develop
    // tool still enters Develop: that is the command, not the menu item)
    if let Some(p) = panel_of_command(id)
        && !can_show(app.ui.module, p)
    {
        return Some(false);
    }
    if let Some(e) = crate::print_ui::enabled(app, id).or_else(|| crate::creations_ui::enabled(app, id)) {
        return Some(e);
    }
    if !SHELL_COMMANDS.iter().any(|c| c.0 == id) {
        return None;
    }
    Some(match id {
        "module.develop" | "view.loupe" | "photo.flagToggle" => {
            app.session.active().is_some() || (id == "module.develop" && !app.session.catalog.is_empty())
        }
        "module.previous" => app.ui.previous_module.is_some(),
        "panel.solo" | "panel.expandAll" | "panel.collapseAll" => !columns_here(app).is_empty(),
        "second.fullScreen" => crate::panels::second_palette::on(app),
        _ => true,
    })
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if let Some(r) = crate::print_ui::run(app, id, p).or_else(|| crate::creations_ui::run(app, id, p)) {
        return Some(r);
    }
    if let Some(r) = crate::map::run(app, id, p) {
        return Some(r);
    }
    if !SHELL_COMMANDS.iter().any(|c| c.0 == id) {
        return None;
    }
    if crate::book::is_book_command(id) {
        return Some(crate::book::run(app, id, p));
    }
    Some(run_inner(app, id, p))
}

fn run_inner(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    if let Some(r) = crate::slideshow_ui::run(app, id, p) {
        return r;
    }
    if let Some(r) = crate::web_module::run(app, id, p) {
        return r;
    }
    if let Some(r) = crate::web_templates::run(app, id, p) {
        return r;
    }
    if id == crate::help_overlay::COMMAND {
        return crate::help_overlay::run(app, p);
    }
    if let Some(m) = id.strip_prefix("module.").and_then(ModuleId::parse) {
        return switch(app, m);
    }
    if let Some(e) = id.strip_prefix("panel.").and_then(Edge::parse) {
        let e = if e == Edge::Left && get(app.ui.module).single_panel() { Edge::Right } else { e };
        let on = bool_param(p, "show").unwrap_or(!edge_shown(app, e));
        set_edge(app, e, on);
        return Ok(edges_json(app));
    }
    if let Some(mode) = id.strip_prefix("second.").and_then(SecondMode::parse) {
        return second(app, mode, bool_param(p, "toggle").unwrap_or(true));
    }
    match id {
        "view.activityList" => {
            let open = bool_param(p, "open").unwrap_or(!app.activity_list);
            if open && app.activity_plate.is_none() {
                return Err("view.activityList: no tasks show in the identity plate (it needs the Classic or Compact layout, the module bar, \
                            Show Status and Activity, and a task running)"
                    .into());
            }
            app.activity_list = open;
            Ok(json!({"open": open}))
        }
        "second.fullScreen" => crate::panels::second_palette::full_screen(app, bool_param(p, "on")),
        "second.filmstrip" => {
            app.ui.second_filmstrip = bool_param(p, "show").unwrap_or(!app.ui.second_filmstrip);
            Ok(json!({"filmstrip": app.ui.second_filmstrip}))
        }
        "module.switch" => {
            let name = p.get("module").and_then(Value::as_str).ok_or("missing module (library|develop|map|book|slideshow|print|web)")?;
            let m = ModuleId::parse(name).ok_or_else(|| format!("unknown module: {name}"))?;
            switch(app, m)
        }
        "module.previous" => {
            let m = app.ui.previous_module.ok_or("no previous module")?;
            switch(app, m)
        }
        "module.setVisible" => {
            let name = p.get("module").and_then(Value::as_str).ok_or("missing module")?;
            let m = ModuleId::parse(name).ok_or_else(|| format!("unknown module: {name}"))?;
            let show = bool_param(p, "visible").unwrap_or(app.ui.hidden_modules.contains(&m));
            app.ui.hidden_modules.retain(|x| *x != m);
            if !show {
                if m == app.ui.module {
                    return Err("the module in use can't be hidden".into());
                }
                app.ui.hidden_modules.push(m);
            }
            Ok(json!({"module": m, "visible": show, "hidden": app.ui.hidden_modules}))
        }
        "panel.toggle" => {
            let name = p.get("edge").and_then(Value::as_str).ok_or("missing edge (top|bottom|left|right|toolbar)")?;
            if name == "toolbar" {
                app.ui.toolbar = bool_param(p, "show").unwrap_or(!app.ui.toolbar);
                return Ok(edges_json(app));
            }
            let e = Edge::parse(name).ok_or_else(|| format!("unknown edge: {name}"))?;
            let e = if e == Edge::Left && get(app.ui.module).single_panel() { Edge::Right } else { e };
            let on = bool_param(p, "show").unwrap_or(!edge_shown(app, e));
            set_edge(app, e, on);
            Ok(edges_json(app))
        }
        "panel.sides" => {
            // a module with one panel has no left side: the right edge alone says whether it shows
            let left = !get(app.ui.module).single_panel();
            let on = bool_param(p, "show").unwrap_or(!((left && edge_shown(app, Edge::Left)) || edge_shown(app, Edge::Right)));
            if left {
                set_edge(app, Edge::Left, on);
            }
            set_edge(app, Edge::Right, on);
            Ok(edges_json(app))
        }
        "panel.all" => {
            let on = bool_param(p, "show").unwrap_or(!Edge::ALL.iter().all(|e| edge_shown(app, *e)));
            for e in Edge::ALL {
                set_edge(app, e, on);
            }
            Ok(edges_json(app))
        }
        "panel.toolbar" => {
            app.ui.toolbar = bool_param(p, "show").unwrap_or(!app.ui.toolbar);
            Ok(edges_json(app))
        }
        "panel.autoShow" => {
            let name = p.get("edge").and_then(Value::as_str).ok_or("missing edge")?;
            let e = Edge::parse(name).ok_or_else(|| format!("unknown edge: {name}"))?;
            let on = bool_param(p, "on").unwrap_or(!app.ui.auto_show.get(e));
            app.ui.auto_show.set(e, on);
            if on {
                app.ui.auto_hide.set(e, false);
            }
            Ok(edges_json(app))
        }
        "panel.autoHide" => {
            let name = p.get("edge").and_then(Value::as_str).ok_or("missing edge")?;
            let e = Edge::parse(name).ok_or_else(|| format!("unknown edge: {name}"))?;
            let on = bool_param(p, "on").unwrap_or(!app.ui.auto_hide.get(e));
            app.ui.auto_hide.set(e, on);
            if on {
                app.ui.auto_show.set(e, false);
            }
            Ok(edges_json(app))
        }
        "panel.solo" => {
            let columns = columns_param(app, p)?;
            let on = bool_param(p, "on").unwrap_or(!columns.iter().all(|c| app.ui.solo(c.name)));
            for c in &columns {
                app.ui.set_solo(c.name, on);
            }
            Ok(edges_json(app))
        }
        "panel.expandAll" | "panel.collapseAll" => {
            let columns = columns_param(app, p)?;
            for c in &columns {
                app.ui.fold_column(c, id == "panel.expandAll");
            }
            let open = |c: &Column| c.panels.iter().filter(|q| app.ui.panel_open(c.module, **q)).map(|q| q.key()).collect::<Vec<_>>();
            Ok(columns.iter().map(|c| (c.edge.key().to_string(), json!({"open": open(c)}))).collect::<serde_json::Map<_, _>>().into())
        }
        "panel.show" => {
            let name = p.get("panel").and_then(Value::as_str).ok_or("missing panel")?;
            let panel = PanelId::parse(name).ok_or_else(|| format!("unknown panel: {name}"))?;
            let show = bool_param(p, "visible").unwrap_or(app.ui.hidden_panels.contains(&panel));
            // Edit is the way back from every tool, and keeps the tool row from emptying
            if !show && panel == PanelId::Edit {
                return Err("panel.show: the Edit panel can't be hidden".into());
            }
            app.ui.hidden_panels.retain(|x| *x != panel);
            if !show {
                app.ui.hidden_panels.push(panel);
                let in_use = match panel {
                    PanelId::Profiles => app.ui.right == RightPanel::Profiles,
                    _ => panel.right_panel() == Some(app.ui.right),
                };
                if in_use && app.ui.module == ModuleId::Develop && app.ui.right.is_edit_tool() {
                    // hiding the tool in use goes back to the Edit panels, as its button does; whether the column
                    // is on screen stays the user's choice
                    let shown = (app.ui.right_edge, app.ui.right_collapsed);
                    app.run("panel.edit", json!({}))?;
                    (app.ui.right_edge, app.ui.right_collapsed) = shown;
                } else if in_use {
                    app.ui.right = RightPanel::None;
                }
                // nor may closing the panel in front of it bring the hidden one back
                let hidden = if panel == PanelId::Profiles { Some(RightPanel::Profiles) } else { panel.right_panel() };
                if app.ui.toggle_return.is_some_and(|(_, before)| Some(before) == hidden) {
                    app.ui.toggle_return = None;
                }
                if app.ui.tool_return == hidden {
                    app.ui.tool_return = None;
                }
            }
            Ok(json!({"panel": panel, "visible": show, "hidden": app.ui.hidden_panels}))
        }
        "panel.order" => {
            let list = p.get("order").and_then(Value::as_array).ok_or("missing order (a list of panel ids)")?;
            let mut order = Vec::new();
            for v in list.iter().take(64) {
                let name = v.as_str().ok_or("order: panel ids are strings")?;
                let panel = PanelId::parse(name).ok_or_else(|| format!("unknown panel: {name}"))?;
                if !order.contains(&panel) {
                    order.push(panel);
                }
            }
            if let Some(name) = p.get("group") {
                // one group: its panels take the order, every other group keeps its own
                let name = name.as_str().ok_or("group is a string")?;
                let all = groups();
                let group = all
                    .iter()
                    .find(|g| g.name == name)
                    .ok_or_else(|| format!("unknown group: {name} (one of {})", all.iter().map(|g| g.name).collect::<Vec<_>>().join(", ")))?;
                if let Some(bad) = order.iter().find(|q| !group.members.contains(q)) {
                    return Err(format!("{} is not in group {name}", bad.key()));
                }
                // (a module not yet visited gets the layout it would be entered with: the columns on show, its own
                // panels, and what the catalog holds for it)
                if group.module != app.ui.module && !app.ui.layouts.contains_key(&group.module) {
                    let mut seed = capture(app);
                    // (the order it holds is the module on show's: this module's own starts empty)
                    seed.order.clear();
                    seed.hidden = crate::UiState::default().hidden_panels;
                    app.ui.layouts.insert(group.module, seed);
                    crate::panel_widths::first_visit(app, group.module);
                }
                let flat = if group.module == app.ui.module {
                    &mut app.ui.panel_order
                } else {
                    match app.ui.layouts.get_mut(&group.module) {
                        Some(l) => &mut l.order,
                        None => return Err("the module has no layout".into()),
                    }
                };
                *flat = place_group(flat, group.members, &order);
                return Ok(json!({"group": name, "order": arrange(flat, group.members).iter().map(|p| p.key()).collect::<Vec<_>>()}));
            }
            app.ui.panel_order = order;
            Ok(json!({"order": right_group(app).iter().map(|p| p.key()).collect::<Vec<_>>()}))
        }
        "panel.state" => Ok(json!({
            "edges": edges_json(app),
            "rightGroup": right_group(app).iter().map(|p| p.key()).collect::<Vec<_>>(),
            // Develop's Edit stack: its section panels in the user's order, hidden ones left out
            "editPanels": crate::panels::classic::ordered(app, DEVELOP_EDIT).iter().map(|p| p.key()).collect::<Vec<_>>(),
            "hidden": app.ui.hidden_panels,
            "layouts": app.ui.layouts,
            "screenMode": app.ui.screen_mode,
            "lightsOut": app.ui.lights_out,
            "hiddenModules": app.ui.hidden_modules,
        })),
        "view.loupe" => {
            app.leave_fullscreen_preview();
            if app.ui.module != ModuleId::Library {
                switch(app, ModuleId::Library)?;
            }
            if app.ui.right.is_edit_tool() {
                app.ui.right = RightPanel::None;
            }
            app.ui.view = ViewMode::Detail;
            Ok(json!({"module": app.ui.module}))
        }
        "view.screenMode" => {
            let mode = match p.get("mode").and_then(Value::as_str) {
                Some(m) => {
                    ScreenMode::parse(m).ok_or_else(|| format!("unknown screen mode: {m} (normal|fullScreenMenu|fullScreen|fullScreenHidePanels)"))?
                }
                None => app.ui.screen_mode.next(),
            };
            Ok(set_screen_mode(app, mode))
        }
        "view.screenModePrevious" => Ok(set_screen_mode(app, app.ui.screen_mode.previous())),
        "view.screenModeNormal" => Ok(set_screen_mode(app, ScreenMode::Normal)),
        "view.screenModeMenubar" => Ok(set_screen_mode(app, ScreenMode::FullScreenMenu)),
        "view.screenModeFull" => Ok(set_screen_mode(app, ScreenMode::FullScreen)),
        "view.lightsOut" => {
            app.ui.lights_out = match p.get("mode").and_then(Value::as_str) {
                Some(m) => serde_json::from_value(json!(m)).map_err(|_| format!("unknown lights-out mode: {m} (off|dim|black)"))?,
                None => app.ui.lights_out.next(),
            };
            Ok(json!({"lightsOut": app.ui.lights_out}))
        }
        "dialog.identityPlateImage" => {
            let req = crate::pick::PickRequest::file(crate::i18n::tr("Identity Plate"), crate::i18n::tr("Images"), &["svg", "png", "jpg", "jpeg"]);
            match crate::pick::ask(app, "view.identityPlate", p, "image", req, |_| None) {
                crate::pick::Picked::Now(v) => match v.into_iter().next() {
                    Some(path) => app.run("view.identityPlate", json!({"image": path})),
                    None => Ok(Value::Null),
                },
                crate::pick::Picked::Later => Ok(Value::Null),
                crate::pick::Picked::Unavailable => Err("no file dialog on this platform: run view.identityPlate {image: path}".into()),
            }
        }
        "dialog.identityPlateSetup" => crate::plate::setup_command(app, p),
        "view.identityPlate" => {
            if bool_param(p, "reset") == Some(true) {
                let setup = app.ui.identity_plate.setup.take();
                app.ui.identity_plate = IdentityPlate { setup, ..IdentityPlate::default() };
            }
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                app.ui.identity_plate.text = t.chars().take(80).collect();
            }
            if let Some(m) = bool_param(p, "mark") {
                app.ui.identity_plate.mark = m;
            }
            if let Some(v) = p.get("size") {
                let s = v.as_f64().filter(|s| s.is_finite()).ok_or("view.identityPlate: size must be a number")?;
                app.ui.identity_plate.size = (s as f32).clamp(9.0, 32.0);
            }
            match p.get("color") {
                None => {}
                Some(Value::Null) => app.ui.identity_plate.color = None,
                Some(Value::String(s)) if s.is_empty() => app.ui.identity_plate.color = None,
                Some(Value::String(s)) => {
                    app.ui.identity_plate.color = Some(parse_hex(s).ok_or_else(|| format!("view.identityPlate: color `{s}` is not #rrggbb"))?)
                }
                Some(_) => return Err("view.identityPlate: color is \"#rrggbb\" or null".into()),
            }
            if let Some(b) = bool_param(p, "bold") {
                app.ui.identity_plate.bold = b;
            }
            if let Some(b) = bool_param(p, "showStatus") {
                app.ui.identity_plate.show_status = b;
            }
            match p.get("kind").and_then(Value::as_str) {
                None => {}
                Some(k @ ("text" | "graphic")) => {
                    let ip = &mut app.ui.identity_plate;
                    ip.text_plate = k == "text";
                    if let Some(setup) = ip.setup.as_mut() {
                        setup.graphic = k == "graphic";
                    }
                }
                Some(k) => return Err(format!("view.identityPlate: kind `{k}` is \"text\" or \"graphic\"")),
            }
            if let Some(path) = p.get("image").and_then(Value::as_str) {
                if path.is_empty() {
                    app.ui.identity_plate.image.clear();
                } else {
                    crate::plate::load(path)?;
                    app.ui.identity_plate.image = path.to_string();
                    app.ui.identity_plate.text_plate = false;
                    if let Some(setup) = app.ui.identity_plate.setup.as_mut() {
                        setup.graphic = true;
                    }
                }
            }
            Ok(json!(app.ui.identity_plate))
        }
        "photo.flagToggle" => {
            let active = app.session.active().ok_or("no photo selected")?;
            let picked = app.session.catalog.photo(active).is_some_and(|ph| ph.flag == lcc_catalog::Flag::Pick);
            app.run(if picked { "photo.unflag" } else { "photo.pick" }, json!({}))
        }
        _ => Err(format!("unknown shell command: {id}")),
    }
}

fn set_screen_mode(app: &mut LccApp, mode: ScreenMode) -> Value {
    let was = app.ui.screen_mode;
    app.ui.screen_mode = mode;
    crate::screen_modes::chosen(app);
    if was.window_fullscreen() != mode.window_fullscreen() {
        app.ui.window_fullscreen = Some(mode.window_fullscreen());
    }
    json!({"screenMode": mode})
}

/// The Secondary Display's modes a second request for closes it, as Lightroom Classic's menu items do.
const fn toggles(mode: SecondMode) -> bool {
    matches!(mode, SecondMode::Grid | SecondMode::Loupe | SecondMode::Compare | SecondMode::Survey)
}

/// Show the Secondary Display in `mode`. With `toggle`, asking for the mode it already shows closes it.
fn second(app: &mut LccApp, mode: SecondMode, toggle: bool) -> Result<Value, String> {
    if toggle && toggles(mode) && app.ui.second_window && app.ui.second_mode == mode {
        app.ui.second_window = false;
        return Ok(json!({"mode": mode, "open": false}));
    }
    app.ui.second_mode = mode;
    app.ui.second_window = true;
    if mode == SecondMode::Locked {
        app.ui.second_locked = app.session.active().map(|p| p.0);
    }
    Ok(json!({"mode": mode, "locked": app.ui.second_locked}))
}

pub fn right_group(app: &LccApp) -> Vec<PanelId> {
    let declared = get(app.ui.module).right_panels();
    let mut out: Vec<PanelId> = app.ui.panel_order.iter().copied().filter(|p| declared.contains(p)).collect();
    for p in declared {
        if !out.contains(p) {
            out.push(*p);
        }
    }
    out.retain(|p| !app.ui.hidden_panels.contains(p));
    out
}

/// Whether an edge of the current module is on screen: the one test every module's columns, the
/// shell's and each module's own, ask (Tab, Shift+Tab, F5 to F8 and the Window ▸ Panels items all
/// move the state it reads). It says nothing about whether the module has panels there: the shell
/// checks that before it draws its own columns (`shell_column`).
pub fn edge_visible(app: &LccApp, e: Edge) -> bool {
    if app.ui.screen_mode == ScreenMode::FullScreenHidePanels {
        return app.ui.peek.get(e);
    }
    edge_shown(app, e) || app.ui.peek.get(e)
}

/// Whether the shell draws the module's `e` column itself: the module lists panels there and
/// doesn't draw its own sides.
pub fn shell_column(m: &dyn Module, e: Edge) -> bool {
    !m.own_sides()
        && match e {
            Edge::Left => !m.left_panels().is_empty(),
            Edge::Right => !m.right_panels().is_empty(),
            Edge::Top | Edge::Bottom => false,
        }
}

pub fn auto_show(app: &mut LccApp, ctx: &egui::Context) {
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let clicked = ctx.input(|i| i.pointer.primary_pressed());
    let r = ctx.content_rect();
    const AT: f32 = 4.0;
    for e in Edge::ALL {
        if edge_shown(app, e) && app.ui.screen_mode != ScreenMode::FullScreenHidePanels {
            app.ui.peek.set(e, false);
            continue;
        }
        let hover = app.ui.auto_show.get(e) || app.ui.screen_mode == ScreenMode::FullScreenHidePanels;
        let auto = hover || app.ui.auto_hide.get(e);
        if !auto {
            app.ui.peek.set(e, false);
            continue;
        }
        let (at_edge, inside) = match e {
            Edge::Left => (pos.x <= r.left() + AT, pos.x <= r.left() + side_width(app, true) + 24.0),
            Edge::Right => (pos.x >= r.right() - AT, pos.x >= r.right() - side_width(app, false) - 72.0),
            Edge::Top => (pos.y <= r.top() + AT, pos.y <= r.top() + 110.0),
            Edge::Bottom => (pos.y >= r.bottom() - AT, pos.y >= r.bottom() - 160.0),
        };
        let peek = app.ui.peek.get(e);

        if at_edge && !peek && (hover || clicked) {
            app.ui.peek.set(e, true);
        } else if peek && !inside {
            app.ui.peek.set(e, false);
        }
    }
}

fn plate_menu(app: &mut LccApp, ui: &mut egui::Ui, plate: Rect) {
    let resp = ui.interact(plate, egui::Id::new("identity-plate"), Sense::click());
    crate::access::button(&resp, "Identity Plate");
    resp.context_menu(|ui| {
        if ui.button(crate::i18n::tr("Choose Plate Image…")).clicked() {
            let _ = app.run("dialog.identityPlateImage", json!({}));
            ui.close();
        }
        if app.ui.identity_plate.graphic().is_some() && ui.button(crate::i18n::tr("Use Text Plate")).clicked() {
            let _ = app.run("view.identityPlate", json!({"kind": "text"}));
            ui.close();
        }
        let mut mark = app.ui.identity_plate.mark;
        if ui.checkbox(&mut mark, crate::i18n::tr("Show Brand Mark")).changed() {
            let _ = app.run("view.identityPlate", json!({"mark": mark}));
        }
        let mut bold = app.ui.identity_plate.bold;
        let r = ui.checkbox(&mut bold, crate::i18n::tr("Bold"));
        register(ui.ctx(), "plate:bold", r.rect);
        if r.changed() {
            let _ = app.run("view.identityPlate", json!({"bold": bold}));
        }
        ui.separator();
        if ui.button(crate::i18n::tr("Identity Plate Setup…")).clicked() {
            let _ = app.run("dialog.identityPlateSetup", json!({}));
            ui.close();
        }
    });
}

pub fn module_bar(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let dense = crate::look::dense(ui);
    egui::Panel::top("module_bar")
        .exact_size(if dense.is_some() { crate::look::film::MODULE_BAR } else { 44.0 })
        .frame(
            egui::Frame::NONE
                .fill(dense.map_or(t.chrome, |s| s.panel))
                .inner_margin(egui::Margin { left: 14, right: 14, top: 0, bottom: 0 })
                .stroke(egui::Stroke::new(1.0, t.divider)),
        )
        .show(ui, |ui| {
            let full = ui.max_rect();
            register(ui.ctx(), "region:moduleBar", full);

            let bg = ui.interact(full, egui::Id::new("module-bar-bg"), Sense::click());
            crate::access::button(&bg, "Module Picker");
            bg.context_menu(|ui| picker_menu(app, ui));

            let ip = app.ui.identity_plate.clone();
            let busy = ip.show_status && crate::panels::activity::in_plate(app);
            let plate = if busy {
                let w = (full.width() * 0.4).min(crate::panels::activity::WIDTH);
                let area = Rect::from_min_size(pos2(full.left(), full.top() + 4.0), vec2(w, full.height() - 8.0));
                crate::panels::activity::plate(app, ui, area);
                area
            } else {
                let plate = paint_plate(ui, &ip, pos2(full.left(), full.center().y), full.width() * 0.4);
                register(ui.ctx(), "region:identityPlate", plate);
                plate_menu(app, ui, plate);
                plate
            };

            let tab = crate::import_tab::enabled(app);
            let importing = crate::import_tab::showing(app);
            let shown: Vec<Option<ModuleId>> =
                tab.then_some(None).into_iter().chain(ModuleId::ALL.into_iter().filter(|m| !app.ui.hidden_modules.contains(m)).map(Some)).collect();
            let label_of = |m: &Option<ModuleId>| m.map_or("Import", |m| m.label());
            let sizes: Vec<(Option<ModuleId>, f32)> = shown
                .iter()
                .map(|m| (*m, ui.painter().layout_no_wrap(crate::i18n::tr(label_of(m)).to_string(), t.font(15.0), t.text).size().x))
                .collect();
            let sep = 22.0;
            let total: f32 = sizes.iter().map(|(_, w)| w).sum::<f32>() + sep * sizes.len().saturating_sub(1) as f32;
            let mut x = (full.right() - total).max(plate.right() + 40.0);
            // the new look's keys are one group of fixed-width keys
            let dense_w =
                dense.map(|_| (shown.len().max(1) as f32 * crate::look::film::MODULE_W).min((full.right() - plate.right() - 40.0).max(0.0)));

            // the status line beside the plate (imports, exports, builds report here), while no task runs; its time
            // starts when it is shown, not while a task covers it
            if busy && !app.ui.status.is_empty() {
                ui.data_mut(|d| d.remove_temp::<(String, u64, f64)>(egui::Id::new("status-first-seen")));
            }
            if ip.show_status && !busy && !app.ui.status.is_empty() {
                let w = (full.width() * 0.3).max(120.0);
                let status: String = crate::state::plain_toast_text(app.as_shown(app.ui.status.clone())).chars().take(120).collect();
                let g = ui.painter().layout(status, t.font(12.0), t.text_dim, w);
                let at = pos2(plate.right() + 28.0, full.center().y - g.size().y / 2.0);
                // a message goes away after 15 s, or when clicked; a refused command's after 5 s (a new identical
                // refusal starts its time again, it does not blink)
                const STATUS_SECS: f64 = 15.0;
                let refused = app.ui.status_refusal.0 == app.ui.status;
                let (secs, stamp) = if refused { (REFUSAL_STATUS_SECS, app.ui.status_refusal.1) } else { (STATUS_SECS, 0) };
                let now = ui.input(|i| i.time);
                let key = egui::Id::new("status-first-seen");
                let (seen_text, seen_stamp, since): (String, u64, f64) = ui.data(|d| d.get_temp(key)).unwrap_or_default();
                let since = if seen_text == app.ui.status && seen_stamp == stamp { since } else { now };
                ui.data_mut(|d| d.insert_temp(key, (app.ui.status.clone(), stamp, since)));
                let rect = Rect::from_min_size(at, g.size());
                register(ui.ctx(), "status:message", rect);
                let dismiss = ui.interact(rect, egui::Id::new("status-dismiss"), Sense::click());
                crate::access::button(&dismiss, "Dismiss Message");
                let dismiss = dismiss.on_hover_text(crate::i18n::tr("Click to dismiss")).clicked();
                ui.painter().galley(at, g, t.text_dim);
                if dismiss || now - since >= secs {
                    app.ui.status.clear();
                } else {
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((secs - (now - since)).max(0.05)));
                }
            }

            if let Some(s) = dense {
                // the new look: one group of keys, the open module lit
                let g = &s.grid;
                let big = crate::look::style::Style { text: crate::look::style::Type { body: s.text.window, ..s.text }, ..*s };
                let painter = ui.painter().clone();
                let d = crate::look::Draw::new(&painter, &big);
                let n = shown.len().max(1);
                let w = dense_w.unwrap_or(0.0);
                let row = Rect::from_min_size(pos2(full.right() - w, full.center().y - g.footer_key / 2.0), vec2(w, g.footer_key));
                let joints = d.joined(row, &[n]);
                let mut switch_to = None;
                let mut states = Vec::new();
                for (i, m) in shown.iter().enumerate() {
                    let Some(j) = joints.get(i) else { continue };
                    let id = format!("module:{}", m.map_or("import", |m| m.key()));
                    register(ui.ctx(), &id, j.content);
                    let resp = ui.interact(j.content, egui::Id::new(&id), Sense::click());
                    let on = match m {
                        None => importing,
                        Some(m) => *m == app.ui.module && !importing,
                    };
                    crate::access::choice(&resp, label_of(m), on);
                    if resp.clicked() && !on {
                        switch_to = Some(*m);
                    }
                    resp.context_menu(|ui| picker_menu(app, ui));
                    let st = crate::look::parts::state_of(&resp, crate::look::Is { selected: on, enabled: true });
                    states.push((i, on, st));
                }
                let chosen = states.iter().find(|(_, on, _)| *on).map(|(i, ..)| *i);
                for (i, on, st) in states.iter().filter(|(_, on, _)| !*on).chain(states.iter().filter(|(_, on, _)| *on)) {
                    let _ = on;
                    if let (Some(j), Some(m)) = (joints.get(*i), shown.get(*i)) {
                        d.joint(j, crate::look::Mark::Text(crate::i18n::tr(label_of(m))), *st);
                    }
                }
                let _ = chosen;
                if let Some(m) = switch_to {
                    let result = match m {
                        None => app.run("view.importTab", json!({})),
                        Some(m) => {
                            let back = if importing { app.run("view.libraryTab", json!({})) } else { Ok(json!({})) };
                            back.and_then(|_| app.run(m.command(), json!({})))
                        }
                    };
                    if let Err(e) = result {
                        app.ui.status = e;
                    }
                }
                return;
            }
            let mut switch_to = None;
            for (i, (m, w)) in sizes.iter().enumerate() {
                if i > 0 {
                    ui.painter().text(pos2(x - sep / 2.0, full.center().y), Align2::CENTER_CENTER, "|", t.font(13.0), t.text_dim.gamma_multiply(0.5));
                }
                let r = Rect::from_min_size(pos2(x, full.top() + 6.0), vec2(*w, full.height() - 12.0));
                let id = format!("module:{}", m.map_or("import", |m| m.key()));
                register(ui.ctx(), &id, r);
                let resp = ui.interact(r, egui::Id::new(&id), Sense::click());
                let on = match m {
                    None => importing,
                    Some(m) => *m == app.ui.module && !importing,
                };
                crate::access::choice(&resp, label_of(m), on);
                let color = if on {
                    t.text
                } else if resp.hovered() {
                    t.text.gamma_multiply(0.85)
                } else {
                    t.text_dim
                };
                ui.painter().text(pos2(x, full.center().y), Align2::LEFT_CENTER, crate::i18n::tr(label_of(m)), t.font(15.0), color);
                if resp.clicked() && !on {
                    switch_to = Some(*m);
                }
                resp.context_menu(|ui| picker_menu(app, ui));
                x += w + sep;
            }
            if let Some(m) = switch_to {
                let result = match m {
                    None => app.run("view.importTab", json!({})),

                    Some(ModuleId::Library) if importing => app.run("view.libraryTab", json!({})),

                    Some(m) => app.run(m.command(), json!({})),
                };
                if let Err(e) = result {
                    app.ui.status = e;
                }
            }
        });
}

fn picker_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    let compact = app.compact();
    for m in ModuleId::ALL.into_iter().filter(|m| !(compact && *m == ModuleId::Export)) {
        let mut on = !app.ui.hidden_modules.contains(&m);
        if ui.add_enabled(m != app.ui.module, egui::Checkbox::new(&mut on, crate::i18n::tr(m.label()))).changed() {
            let _ = app.run("module.setVisible", json!({"module": m.key(), "visible": on}));
        }
    }
    ui.separator();
    if ui.button(crate::i18n::tr("Show All")).clicked() {
        app.ui.hidden_modules.clear();
        ui.close();
    }
}

pub(crate) fn paint_plate(ui: &egui::Ui, ip: &IdentityPlate, left: egui::Pos2, max_width: f32) -> Rect {
    let t = Tokens::get(ui.ctx());
    if let Some(tex) = ip.graphic().and_then(|path| crate::plate::texture(ui.ctx(), path)) {
        let [w, h] = tex.size();
        let height = 32.0;
        let width = (w as f32 * height / h.max(1) as f32).min(max_width.max(1.0));
        let r = Rect::from_min_size(pos2(left.x, left.y - height / 2.0), vec2(width, height));
        ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        return r;
    }
    let mut x = left.x;
    if ip.mark {
        let r = Rect::from_center_size(pos2(x + 13.0, left.y), vec2(24.0, 24.0));
        paint_mark(ui.painter(), r);
        x += 32.0;
    }
    let text = if ip.text.trim().is_empty() { lcc_brand::DISPLAY_NAME.to_string() } else { ip.text.clone() };
    let color = ip.color.map_or(t.text, |[r, g, b]| Color32::from_rgb(r, g, b));
    let size = if ip.size.is_finite() { ip.size.clamp(9.0, 32.0) } else { 17.0 };
    let font = if ip.bold { t.semibold(size) } else { t.font(size) };
    let g = ui.painter().layout_no_wrap(text, font, color);
    let plate = Rect::from_min_size(pos2(left.x, left.y - 12.0), vec2(x - left.x + g.size().x, 24.0));
    ui.painter().galley(pos2(x, left.y - g.size().y / 2.0), g, color);
    plate
}

fn paint_mark(p: &egui::Painter, r: Rect) {
    let c = r.center();
    let rad = r.width().min(r.height()) / 2.0;
    p.circle_filled(c, rad, Color32::from_rgb(0x12, 0x34, 0x47));
    let blades = [Color32::from_rgb(0x2b, 0x6f, 0x8f), Color32::from_rgb(0x34, 0x8a, 0xa8), Color32::from_rgb(0x3f, 0xa3, 0xbf)];
    for i in 0..6 {
        let a0 = std::f32::consts::TAU * i as f32 / 6.0 - std::f32::consts::FRAC_PI_2;
        let a1 = a0 + std::f32::consts::TAU / 6.0;
        let inner = c + vec2((a0 + 1.2).cos(), (a0 + 1.2).sin()) * rad * 0.35;
        let pts: Vec<egui::Pos2> = std::iter::once(inner)
            .chain((0..=6).map(|k| {
                let a = a0 + (a1 - a0) * k as f32 / 6.0;
                c + vec2(a.cos(), a.sin()) * rad * 0.92
            }))
            .collect();
        p.add(egui::Shape::convex_polygon(pts, blades.get(i % 3).copied().unwrap_or(Color32::GRAY), egui::Stroke::NONE));
    }
    p.circle_stroke(c, rad, egui::Stroke::new(1.0, Color32::from_rgb(0x1d, 0x2b, 0x34)));
}

pub fn lights_out(app: &LccApp, ctx: &egui::Context) {
    let a = app.ui.lights_out.alpha();
    if a <= 0.0 {
        return;
    }
    let screen = ctx.content_rect();
    let keep = app.image_rect.filter(|_| matches!(app.ui.view, ViewMode::Detail | ViewMode::Reference)).or(app.canvas_rect).unwrap_or(Rect::NOTHING);
    let veil = Color32::from_black_alpha((a * 255.0).round() as u8);
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("lights-out")));

    let k = keep.intersect(screen);
    if !k.is_positive() {
        p.rect_filled(screen, 0.0, veil);
        return;
    }
    p.rect_filled(Rect::from_min_max(screen.min, pos2(screen.right(), k.top())), 0.0, veil);
    p.rect_filled(Rect::from_min_max(pos2(screen.left(), k.bottom()), screen.max), 0.0, veil);
    p.rect_filled(Rect::from_min_max(pos2(screen.left(), k.top()), pos2(k.left(), k.bottom())), 0.0, veil);
    p.rect_filled(Rect::from_min_max(pos2(k.right(), k.top()), pos2(screen.right(), k.bottom())), 0.0, veil);
}
