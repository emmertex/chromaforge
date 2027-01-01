use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Visuals};

pub const FONT_SEMIBOLD: &str = "semibold";
const WEB_CHINESE_FONT: &str = "web Noto Sans CJK SC";

pub fn label_color(label: lcc_catalog::ColorLabel) -> Color32 {
    use lcc_catalog::ColorLabel;
    match label {
        ColorLabel::Red => Color32::from_rgb(222, 72, 72),
        ColorLabel::Yellow => Color32::from_rgb(232, 196, 58),
        ColorLabel::Green => Color32::from_rgb(88, 176, 92),
        ColorLabel::Blue => Color32::from_rgb(72, 130, 222),
        ColorLabel::Purple => Color32::from_rgb(158, 100, 210),
    }
}

pub fn label_background(base: Color32, label: Option<lcc_catalog::ColorLabel>, selected: bool) -> Color32 {
    label.map_or(base, |l| base.lerp_to_gamma(label_color(l), if selected { 0.32 } else { 0.22 }))
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    pub chrome: Color32,

    pub canvas: Color32,

    pub grid_bg: Color32,
    pub cell: Color32,
    pub cell_selected: Color32,

    pub skeleton: Color32,

    pub ring_active: Color32,

    pub ring_inner: Color32,

    pub ring_selected: Color32,
    pub divider: Color32,
    /// The fill of a section header's band in the Compact layout (LAYOUT-DENSE, ported from
    pub section_band: Color32,
    pub inset: Color32,
    pub field: Color32,
    pub field_border: Color32,
    pub button: Color32,
    pub button_border: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub tool_active: Color32,
    pub text: Color32,
    pub text_label: Color32,
    pub text_dim: Color32,
    pub text_disabled: Color32,

    pub icon: Color32,
    pub track: Color32,
    pub thumb: Color32,
    pub thumb_hover: Color32,
    pub accent: Color32,

    pub find: Color32,
    pub find_edge: Color32,
    pub star: Color32,
    pub pick: Color32,
    pub reject: Color32,

    pub caution: Color32,
    pub mask_overlay: Color32,

    pub top_bar_h: f32,
    pub bottom_bar_h: f32,
    pub panel_w: f32,
    pub strip_w: f32,
    pub slider_row_h: f32,
    pub section_h: f32,
    pub film_h: f32,
    /// The Compact layout's dense look (LAYOUT-DENSE, ported from OneSlips): square-ish corners
    pub dense: bool,
}

/// The largest corner radius (points) anything has in the Compact layout.
pub const DENSE_RADIUS: f32 = 3.0;

impl Tokens {
    pub fn radius(&self, classic: f32) -> f32 {
        if self.dense { classic.min(DENSE_RADIUS) } else { classic }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeKind {
    #[default]
    Charcoal,
    Midnight,
    Silver,
    Paper,
}

impl ThemeKind {
    pub const ALL: [ThemeKind; 4] = [ThemeKind::Charcoal, ThemeKind::Midnight, ThemeKind::Silver, ThemeKind::Paper];

    pub fn is_dark(self) -> bool {
        matches!(self, ThemeKind::Charcoal | ThemeKind::Midnight)
    }

    pub fn id(self) -> &'static str {
        match self {
            ThemeKind::Charcoal => "charcoal",
            ThemeKind::Midnight => "midnight",
            ThemeKind::Silver => "silver",
            ThemeKind::Paper => "paper",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeKind::Charcoal => "Charcoal",
            ThemeKind::Midnight => "Midnight",
            ThemeKind::Silver => "Silver",
            ThemeKind::Paper => "Paper",
        }
    }
}

impl Default for Tokens {
    fn default() -> Self {
        Tokens {
            chrome: Color32::from_rgb(0x2d, 0x2d, 0x2d),
            canvas: Color32::from_rgb(0x1c, 0x1c, 0x1c),
            grid_bg: Color32::from_rgb(0x0f, 0x0f, 0x0f),
            cell: Color32::from_rgb(0x1c, 0x1c, 0x1c),
            cell_selected: Color32::from_rgb(0x2d, 0x2d, 0x2d),
            skeleton: Color32::from_rgb(0x25, 0x25, 0x25),
            ring_active: Color32::from_rgb(0xff, 0xff, 0xff),
            ring_inner: Color32::from_rgb(0x00, 0x00, 0x00),
            ring_selected: Color32::from_rgb(0xc0, 0xc0, 0xc0),
            divider: Color32::from_rgb(0x1c, 0x1c, 0x1c),
            section_band: Color32::from_rgb(0x3b, 0x3b, 0x3b),
            inset: Color32::from_rgb(0x23, 0x23, 0x23),
            field: Color32::from_rgb(0x22, 0x22, 0x22),
            field_border: Color32::from_rgb(0x3c, 0x3c, 0x3c),
            button: Color32::from_rgb(0x3d, 0x3d, 0x3d),
            button_border: Color32::from_rgb(0x56, 0x56, 0x56),
            hover: Color32::from_rgb(0x4a, 0x4a, 0x4a),
            pressed: Color32::from_rgb(0x5e, 0x5e, 0x5e),
            tool_active: Color32::from_rgb(0x3f, 0x3f, 0x3f),
            text: Color32::from_rgb(0xe2, 0xe2, 0xe2),
            text_label: Color32::from_rgb(0xbc, 0xbc, 0xbc),
            text_dim: Color32::from_rgb(0x8e, 0x8e, 0x8e),
            text_disabled: Color32::from_rgb(0x5c, 0x5c, 0x5c),
            icon: Color32::from_rgb(0x9a, 0x9a, 0x9a),
            track: Color32::from_rgb(0x5a, 0x5a, 0x5a),
            thumb: Color32::from_rgb(0xa0, 0xa0, 0xa0),
            thumb_hover: Color32::from_rgb(0xe0, 0xe0, 0xe0),
            accent: Color32::from_rgb(0x01, 0x65, 0xdd),
            find: Color32::from_rgba_unmultiplied(0xff, 0xb4, 0x00, 90),
            find_edge: Color32::from_rgb(0xff, 0xb4, 0x00),
            star: Color32::from_rgb(0xd8, 0xd8, 0xd8),
            pick: Color32::from_rgb(0xf0, 0xf0, 0xf0),
            reject: Color32::from_rgb(0xe0, 0x4a, 0x4a),
            caution: Color32::from_rgb(0xe3, 0xa8, 0x3c),
            mask_overlay: Color32::from_rgba_unmultiplied(0xe0, 0x20, 0x30, 110),
            top_bar_h: 42.0,
            bottom_bar_h: 48.0,
            panel_w: 270.0,
            strip_w: 48.0,
            slider_row_h: 24.0,
            section_h: 57.0,
            film_h: 142.0,
            dense: false,
        }
    }
}

impl Tokens {
    pub fn for_kind(kind: ThemeKind) -> Tokens {
        let rgb = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
        let base = Tokens::default();
        match kind {
            ThemeKind::Charcoal => base,
            ThemeKind::Midnight => Tokens {
                chrome: rgb(0x1e1e1e),
                canvas: rgb(0x121212),
                grid_bg: rgb(0x080808),
                cell: rgb(0x121212),
                cell_selected: rgb(0x262626),
                skeleton: rgb(0x1d1d1d),
                divider: rgb(0x0e0e0e),
                section_band: rgb(0x2c2c2c),
                inset: rgb(0x181818),
                field: rgb(0x161616),
                field_border: rgb(0x333333),
                button: rgb(0x2e2e2e),
                button_border: rgb(0x484848),
                hover: rgb(0x3a3a3a),
                pressed: rgb(0x4c4c4c),
                tool_active: rgb(0x343434),
                ..base
            },
            ThemeKind::Silver => Tokens {
                ring_active: rgb(0x141414),
                ring_inner: rgb(0xffffff),
                ring_selected: rgb(0x4a4a4a),
                chrome: rgb(0xe6e6e6),
                canvas: rgb(0xcfcfcf),
                grid_bg: rgb(0xd9d9d9),
                cell: rgb(0xcbcbcb),
                cell_selected: rgb(0xb4b4b4),
                skeleton: rgb(0xa6a6a6),
                divider: rgb(0xc4c4c4),
                section_band: rgb(0xd0d0d0),
                inset: rgb(0xdcdcdc),
                field: rgb(0xffffff),
                field_border: rgb(0xb8b8b8),
                button: rgb(0xf3f3f3),
                button_border: rgb(0xa0a0a0),
                hover: rgb(0xd2d2d2),
                pressed: rgb(0xc4c4c4),
                tool_active: rgb(0xcacaca),
                text: rgb(0x1c1c1c),
                text_label: rgb(0x383838),
                text_dim: rgb(0x6a6a6a),
                text_disabled: rgb(0xa2a2a2),
                icon: rgb(0x555555),
                track: rgb(0xa8a8a8),
                thumb: rgb(0x5e5e5e),
                thumb_hover: rgb(0x262626),
                accent: rgb(0x0a62d0),
                find: Color32::from_rgba_unmultiplied(0xff, 0xd0, 0x00, 150),
                find_edge: rgb(0xa86600),
                star: rgb(0x3a3a3a),
                pick: rgb(0x2a2a2a),
                reject: rgb(0xc83434),
                caution: rgb(0xb0761a),
                ..base
            },
            ThemeKind::Paper => Tokens {
                ring_active: rgb(0x141414),
                ring_inner: rgb(0xffffff),
                ring_selected: rgb(0x4a4a4a),
                chrome: rgb(0xfafafa),
                canvas: rgb(0xececec),
                grid_bg: rgb(0xf2f2f2),
                cell: rgb(0xe8e8e8),
                cell_selected: rgb(0xd2d2d2),
                skeleton: rgb(0xbcbcbc),
                divider: rgb(0xe0e0e0),
                section_band: rgb(0xe4e4e4),
                inset: rgb(0xf0f0f0),
                field: rgb(0xffffff),
                field_border: rgb(0xcccccc),
                button: rgb(0xeeeeee),
                button_border: rgb(0xb4b4b4),
                hover: rgb(0xe2e2e2),
                pressed: rgb(0xd4d4d4),
                tool_active: rgb(0xe2e2e2),
                text: rgb(0x161616),
                text_label: rgb(0x343434),
                text_dim: rgb(0x707070),
                text_disabled: rgb(0xababab),
                icon: rgb(0x585858),
                track: rgb(0xbdbdbd),
                thumb: rgb(0x606060),
                thumb_hover: rgb(0x202020),
                accent: rgb(0x0a62d0),
                find: Color32::from_rgba_unmultiplied(0xff, 0xd0, 0x00, 150),
                find_edge: rgb(0xa86600),
                star: rgb(0x3a3a3a),
                pick: rgb(0x2a2a2a),
                reject: rgb(0xc83434),
                caution: rgb(0xb0761a),
                ..base
            },
        }
    }

    pub fn get(ctx: &egui::Context) -> Tokens {
        ctx.data(|d| d.get_temp::<Tokens>(egui::Id::NULL)).unwrap_or_default()
    }
    pub fn font(&self, size: f32) -> FontId {
        FontId::proportional(size)
    }
    pub fn semibold(&self, size: f32) -> FontId {
        FontId::new(size, FontFamily::Name(FONT_SEMIBOLD.into()))
    }
}

pub fn install_fonts(ctx: &egui::Context) {
    install_fonts_with_chinese(ctx, None);
}

pub fn install_fonts_with_chinese(ctx: &egui::Context, chinese: Option<&Arc<FontData>>) {
    let base = font_definitions_with_chinese(lcc_engine::craft_fonts(), chinese);
    let size = ui_font_size(ctx);
    ctx.set_fonts(scaled_fonts(&base, size));
    if ctx
        .with_plugin::<UiFontSizePlugin, _>(|plugin| {
            plugin.base_fonts = base.clone();
            plugin.applied = size;
        })
        .is_none()
    {
        ctx.add_plugin(UiFontSizePlugin { base_fonts: base, applied: size });
    }
}

pub fn font_definitions(craft: &'static [lcc_engine::CraftFont]) -> FontDefinitions {
    font_definitions_with_chinese(craft, None)
}

pub fn font_definitions_with_chinese(craft: &'static [lcc_engine::CraftFont], chinese: Option<&Arc<FontData>>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("Inter".into(), Arc::new(FontData::from_static(include_bytes!("../../../assets/fonts/Inter-Regular.ttf"))));
    fonts.font_data.insert("Inter-SemiBold".into(), Arc::new(FontData::from_static(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"))));

    let fallback = |style: &str| {
        lcc_engine::fonts::ui_fallback(craft, crate::i18n::language().script(), style).into_iter().map(craft_font_name).collect::<Vec<String>>()
    };
    let (mut regular, mut bold) = (fallback("Regular"), fallback("Bold"));
    for name in regular.iter().chain(bold.iter()) {
        if let Some(font) = craft.iter().find(|font| &craft_font_name(font) == name) {
            fonts.font_data.insert(name.clone(), Arc::new(FontData::from_static(font.bytes)));
        }
    }

    for name in &mut bold {
        let Some(font) = craft.iter().find(|font| &craft_font_name(font) == name) else { continue };
        let Some(heavier) = strong_weight(font.bytes) else { continue };
        *name = format!("{name} strong");
        fonts.font_data.insert(name.clone(), Arc::new(heavier));
    }
    let script = crate::i18n::language().script();
    let prefer_chinese = chinese.is_some() && matches!(script, "Hans" | "Hant");
    if let Some(font) = chinese {
        fonts.font_data.insert(WEB_CHINESE_FONT.into(), font.clone());
        if prefer_chinese {
            regular.insert(0, WEB_CHINESE_FONT.into());
            bold.insert(0, WEB_CHINESE_FONT.into());
        } else {
            regular.push(WEB_CHINESE_FONT.into());
            bold.push(WEB_CHINESE_FONT.into());
        }
    }
    let defaults: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut prop = vec!["Inter".to_string()];
    prop.extend(defaults.iter().cloned());
    prop.extend(regular);
    fonts.families.insert(FontFamily::Proportional, prop);
    let mut semi = vec!["Inter-SemiBold".to_string()];
    semi.extend(defaults);
    semi.extend(bold);
    fonts.families.insert(FontFamily::Name(FONT_SEMIBOLD.into()), semi);
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    let mut mono_fallback = fallback("Regular");
    if prefer_chinese {
        mono_fallback.insert(0, WEB_CHINESE_FONT.into());
    }
    if chinese.is_some() && !prefer_chinese {
        mono_fallback.push(WEB_CHINESE_FONT.into());
    }
    mono.extend(mono_fallback);
    add_system_fallbacks(&mut fonts);
    fonts
}

static SYSTEM_FALLBACKS: std::sync::OnceLock<Vec<(String, Arc<FontData>)>> = std::sync::OnceLock::new();

pub fn set_system_fallbacks(faces: Vec<(String, Arc<FontData>)>) {
    let _ = SYSTEM_FALLBACKS.set(faces);
}

fn add_system_fallbacks(fonts: &mut FontDefinitions) {
    let Some(faces) = SYSTEM_FALLBACKS.get() else { return };
    for (name, data) in faces {
        fonts.font_data.insert(name.clone(), data.clone());
        for family in fonts.families.values_mut() {
            if !family.contains(name) {
                family.push(name.clone());
            }
        }
    }
}

pub fn font_credits(chinese_loaded: bool) -> String {
    let mut families = vec!["Inter"];
    for f in lcc_engine::craft_fonts() {
        if !families.contains(&f.family) {
            families.push(f.family);
        }
    }
    if chinese_loaded && !families.contains(&"Noto Sans CJK SC") {
        families.push("Noto Sans CJK SC");
    }
    families.join(" / ")
}

const STRONG_WEIGHT: f32 = 600.0;

fn strong_weight(bytes: &'static [u8]) -> Option<FontData> {
    let face = FontData::from_static(bytes);
    let axis = face.variation_axes().into_iter().find(|axis| axis.tag.to_be_bytes() == *b"wght")?;
    let weight = STRONG_WEIGHT.min(axis.range.max);
    if weight.partial_cmp(&axis.default) != Some(std::cmp::Ordering::Greater) {
        return None;
    }
    let tweak = egui::FontTweak { coords: egui::epaint::text::VariationCoords::new([(axis.tag, weight)]), ..Default::default() };
    Some(face.tweak(tweak))
}

fn craft_font_name(f: &lcc_engine::CraftFont) -> String {
    format!("craft-fonts {} {}", f.family, f.style)
}

pub const WHEEL_LINE_POINTS: f32 = 100.0;

pub const WHEEL_STRIP_SHARE: f32 = 1.0 / 3.0;

pub const WHEEL_ZOOM_PER_POINT: f32 = 40.0 / 200.0 / WHEEL_LINE_POINTS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UiFontSize {
    Tiny,
    #[default]
    Small,
    Medium,
    Large,
}

impl UiFontSize {
    pub const ALL: [UiFontSize; 4] = [UiFontSize::Tiny, UiFontSize::Small, UiFontSize::Medium, UiFontSize::Large];

    pub fn id(self) -> &'static str {
        match self {
            UiFontSize::Tiny => "tiny",
            UiFontSize::Small => "small",
            UiFontSize::Medium => "medium",
            UiFontSize::Large => "large",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            UiFontSize::Tiny => "Tiny",
            UiFontSize::Small => "Small",
            UiFontSize::Medium => "Medium",
            UiFontSize::Large => "Large",
        }
    }

    pub fn scale(self) -> f32 {
        match self {
            UiFontSize::Tiny => 10.0 / 12.0,
            UiFontSize::Small => 1.0,
            UiFontSize::Medium => 14.0 / 12.0,
            UiFontSize::Large => 16.0 / 12.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SliderLayout {
    OneRow,

    TwoRows,

    Pill,
}

impl Default for SliderLayout {
    fn default() -> Self {
        if cfg!(target_os = "android") { SliderLayout::Pill } else { SliderLayout::OneRow }
    }
}

impl SliderLayout {
    pub const ALL: [SliderLayout; 3] = [SliderLayout::OneRow, SliderLayout::TwoRows, SliderLayout::Pill];

    pub fn label(self) -> &'static str {
        match self {
            SliderLayout::OneRow => "One Row",
            SliderLayout::TwoRows => "Two Rows",
            SliderLayout::Pill => "Pill",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SliderText {
    #[default]
    Compact,

    FullSize,
}

impl SliderText {
    pub const ALL: [SliderText; 2] = [SliderText::Compact, SliderText::FullSize];

    pub fn label(self) -> &'static str {
        match self {
            SliderText::Compact => "Compact",
            SliderText::FullSize => "Full Size",
        }
    }
}

fn slider_text_id() -> egui::Id {
    egui::Id::new("app-slider-text")
}

pub fn slider_text(ctx: &egui::Context) -> SliderText {
    ctx.data(|d| d.get_temp::<SliderText>(slider_text_id())).unwrap_or_default()
}

pub fn set_slider_text(ctx: &egui::Context, text: SliderText) {
    if slider_text(ctx) != text {
        ctx.data_mut(|d| d.insert_temp(slider_text_id(), text));
        ctx.request_repaint();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SliderControl {
    Absolute,

    AccelSlider,

    #[default]
    AccelNumber,

    Accel,
}

impl SliderControl {
    pub const ALL: [SliderControl; 4] = [SliderControl::Absolute, SliderControl::AccelSlider, SliderControl::AccelNumber, SliderControl::Accel];

    pub fn label(self) -> &'static str {
        match self {
            SliderControl::Absolute => lcc_brand::msgid("Absolute"),
            SliderControl::AccelSlider => lcc_brand::msgid("Acceleration on Slider"),
            SliderControl::AccelNumber => lcc_brand::msgid("Acceleration on Number"),
            SliderControl::Accel => "Acceleration",
        }
    }

    pub fn on_slider(self) -> bool {
        matches!(self, SliderControl::AccelSlider | SliderControl::Accel)
    }

    pub fn on_number(self) -> bool {
        matches!(self, SliderControl::AccelNumber | SliderControl::Accel)
    }
}

fn slider_control_id() -> egui::Id {
    egui::Id::new("app-slider-control")
}

pub fn slider_control(ctx: &egui::Context) -> SliderControl {
    ctx.data(|d| d.get_temp::<SliderControl>(slider_control_id())).unwrap_or_default()
}

pub fn set_slider_control(ctx: &egui::Context, control: SliderControl) {
    if slider_control(ctx) != control {
        ctx.data_mut(|d| d.insert_temp(slider_control_id(), control));
    }
}

fn compact_id() -> egui::Id {
    egui::Id::new("app-compact-layout")
}

pub fn compact(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(compact_id())).unwrap_or(false)
}

pub fn set_compact(ctx: &egui::Context, on: bool) {
    if compact(ctx) != on {
        ctx.data_mut(|d| d.insert_temp(compact_id(), on));
        apply_kind(ctx, current(ctx).unwrap_or_default());
        ctx.request_repaint();
    }
}

fn apply_compact(ctx: &egui::Context) {
    // egui's own checkboxes, selectable labels, combo boxes, menus and fields take the look's faces
    let look = crate::look::style_ctx(ctx);
    let [key, key_hover, key_pressed] = crate::look::rows::widget_fills(&look.key);
    let field = look.field.normal.top.lerp_to_gamma(look.field.normal.bottom, 0.5);
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |s| {
            let v = &mut s.visuals;
            v.window_corner_radius = CornerRadius::same(DENSE_RADIUS as u8);
            v.menu_corner_radius = CornerRadius::same(DENSE_RADIUS as u8);
            for state in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open]
            {
                state.corner_radius = CornerRadius::same(DENSE_RADIUS as u8);
            }
            v.panel_fill = look.panel;
            v.window_fill = look.window.bottom;
            v.window_stroke = Stroke::new(look.grid.line, look.window.edge);
            v.extreme_bg_color = field;
            v.override_text_color = Some(look.ink);
            v.selection.bg_fill = look.accent.gamma_multiply(0.6);
            v.selection.stroke = Stroke::new(look.grid.line, look.focus);
            for (state, fill, edge) in [
                (&mut v.widgets.inactive, key, look.key.normal.edge),
                (&mut v.widgets.hovered, key_hover, look.key.hover.edge),
                (&mut v.widgets.active, key_pressed, look.key.pressed.edge),
                (&mut v.widgets.open, key_hover, look.key.hover.edge),
            ] {
                state.bg_fill = fill;
                state.weak_bg_fill = fill;
                state.bg_stroke = Stroke::new(look.grid.line, edge);
                state.fg_stroke.color = look.ink;
            }
            v.widgets.noninteractive.bg_fill = look.panel;
            v.widgets.noninteractive.bg_stroke = Stroke::new(look.grid.line, look.rule);
            s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(look.text.body));
            s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(look.text.body));
            s.animation_time = 0.0;
            // every scroll area: a thin solid bar with a grey handle (the filmstrip's)
            let scroll = &mut s.spacing.scroll;
            // drawn over the content, taking no room of its own (rows keep their widths), always visible
            *scroll = egui::style::ScrollStyle::solid();
            scroll.floating = true;
            scroll.bar_width = 6.0;
            scroll.floating_width = 6.0;
            scroll.floating_allocated_width = 0.0;
            scroll.handle_min_length = 32.0;
            scroll.bar_inner_margin = 2.0;
            scroll.foreground_color = false;
            scroll.dormant_background_opacity = 1.0;
            scroll.active_background_opacity = 1.0;
            scroll.interact_background_opacity = 1.0;
            scroll.dormant_handle_opacity = 1.0;
            scroll.active_handle_opacity = 1.0;
            scroll.interact_handle_opacity = 1.0;
            s.spacing.item_spacing = egui::vec2(4.0, 2.0);
            s.spacing.button_padding = egui::vec2(6.0, 2.0);
            s.spacing.interact_size.y = 18.0;

            s.spacing.icon_width = 12.0;
            s.spacing.icon_width_inner = 7.0;
            s.spacing.icon_spacing = 4.0;
        });
    }
}

/// A panel slider row's height in the Compact layout.
pub const COMPACT_SLIDER_ROW_H: f32 = 21.0;
/// A panel section header's height in the Compact layout (Classic: 40).
pub const COMPACT_SECTION_H: f32 = 32.0;

fn slider_layout_id() -> egui::Id {
    egui::Id::new("app-slider-layout")
}

pub fn slider_layout(ctx: &egui::Context) -> SliderLayout {
    ctx.data(|d| d.get_temp::<SliderLayout>(slider_layout_id())).unwrap_or_default()
}

pub fn set_slider_layout(ctx: &egui::Context, layout: SliderLayout) {
    if slider_layout(ctx) != layout {
        ctx.data_mut(|d| d.insert_temp(slider_layout_id(), layout));
        ctx.request_repaint();
    }
}

#[cfg(test)]
fn ui_fonts_active(ctx: &egui::Context) -> bool {
    ctx.fonts(|f| f.definitions().families.contains_key(&FontFamily::Name(FONT_SEMIBOLD.into())))
}

fn ui_fonts_id() -> egui::Id {
    egui::Id::new("app-ui-fonts")
}

pub fn ui_font_size(ctx: &egui::Context) -> UiFontSize {
    ctx.data(|d| d.get_temp::<UiFontSize>(ui_fonts_id())).unwrap_or_default()
}

fn scaled_fonts(base: &FontDefinitions, size: UiFontSize) -> FontDefinitions {
    let mut fonts = base.clone();
    let scale = size.scale();
    for data in fonts.font_data.values_mut() {
        let base_scale = data.tweak.scale;
        Arc::make_mut(data).tweak.scale = base_scale * scale;
    }
    fonts
}

pub fn set_ui_font_size(ctx: &egui::Context, size: UiFontSize) {
    if ui_font_size(ctx) == size {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(ui_fonts_id(), size));
    ctx.request_repaint();
}

struct UiFontSizePlugin {
    base_fonts: FontDefinitions,
    applied: UiFontSize,
}

impl egui::Plugin for UiFontSizePlugin {
    fn debug_name(&self) -> &'static str {
        "app-ui-font-size"
    }

    fn output_hook(&mut self, ctx: &egui::Context, _output: &mut egui::FullOutput) {
        let size = ui_font_size(ctx);
        if size == self.applied {
            return;
        }
        ctx.set_fonts(scaled_fonts(&self.base_fonts, size));
        self.applied = size;
        ctx.request_repaint();
    }
}

fn theme_id() -> egui::Id {
    egui::Id::new("app-theme")
}

pub fn current(ctx: &egui::Context) -> Option<ThemeKind> {
    ctx.data(|d| d.get_temp::<ThemeKind>(theme_id()))
}

pub fn refresh_window_on_first_focus(ctx: &egui::Context) {
    let done = egui::Id::new("window-theme-refreshed");
    if !cfg!(target_os = "windows") || !ctx.input(|i| i.focused) || ctx.data(|d| d.get_temp::<bool>(done)).is_some() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(done, true));
    let theme = match ctx.theme() {
        egui::Theme::Dark => egui::SystemTheme::Dark,
        egui::Theme::Light => egui::SystemTheme::Light,
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(theme));
}

pub fn apply(ctx: &egui::Context) {
    apply_kind(ctx, ThemeKind::default());
}

pub fn apply_kind(ctx: &egui::Context, kind: ThemeKind) {
    ctx.options_mut(|o| o.zoom_with_keyboard = false);

    ctx.options_mut(|o| {
        o.input_options.line_scroll_speed = WHEEL_LINE_POINTS;
        o.input_options.scroll_zoom_speed = WHEEL_ZOOM_PER_POINT;
    });
    let mut t = Tokens { dense: compact(ctx), ..Tokens::for_kind(kind) };
    crate::look::set_theme(ctx, kind);
    if t.dense && kind == ThemeKind::Charcoal {
        // the new look's panel grey: Charcoal takes the design's own value
        t.chrome = crate::look::style::of(kind).panel;
    }
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::NULL, t);
        d.insert_temp(theme_id(), kind);
    });
    let dark = kind.is_dark();
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = t.chrome;
    v.window_fill = t.chrome;
    v.extreme_bg_color = t.field;
    v.faint_bg_color = t.inset;
    v.window_stroke = Stroke::new(1.0, t.button_border);

    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.selection.bg_fill = t.accent.gamma_multiply(0.6);
    v.selection.stroke = Stroke::new(1.0, t.accent);
    v.override_text_color = Some(t.text_label);
    let (popup, window) = if dark { (140, 160) } else { (50, 60) };
    v.popup_shadow = egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(popup) };
    v.window_shadow = egui::epaint::Shadow { offset: [0, 8], blur: 30, spread: 0, color: Color32::from_black_alpha(window) };
    let w = &mut v.widgets;
    craft_ui::theme::WidgetPalette { noninteractive: t.chrome, inactive: t.button, hovered: t.hover, active: t.pressed, open: t.hover }.apply_to(
        w,
        CornerRadius::same(4),
        Stroke::new(1.0, t.text_label),
    );
    w.noninteractive.bg_stroke = Stroke::new(1.0, t.divider);
    w.inactive.bg_stroke = Stroke::new(1.0, t.button_border);

    for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = CornerRadius::same(7);
    }
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.spacing.interact_size.y = 22.0;
        s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(13.0));
        s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(13.0));
        s.text_styles.insert(egui::TextStyle::Small, FontId::proportional(11.0));
        s.text_styles.insert(egui::TextStyle::Heading, FontId::new(16.0, FontFamily::Name(FONT_SEMIBOLD.into())));
        s.animation_time = 0.08;
    });
    if compact(ctx) {
        apply_compact(ctx);
    } else {
        let d = egui::style::Spacing::default();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            ctx.style_mut_of(theme, |s| {
                s.spacing.icon_width = d.icon_width;
                s.spacing.icon_width_inner = d.icon_width_inner;
                s.spacing.icon_spacing = d.icon_spacing;
                s.spacing.scroll = d.scroll;
            });
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CanvasShade {
    #[default]
    Theme,
    Black,
    DarkGray,
    MediumGray,
    LightGray,
    White,
}

impl CanvasShade {
    pub const ALL: [CanvasShade; 6] =
        [CanvasShade::Theme, CanvasShade::Black, CanvasShade::DarkGray, CanvasShade::MediumGray, CanvasShade::LightGray, CanvasShade::White];

    pub fn id(self) -> &'static str {
        match self {
            CanvasShade::Theme => "theme",
            CanvasShade::Black => "black",
            CanvasShade::DarkGray => "darkGray",
            CanvasShade::MediumGray => "mediumGray",
            CanvasShade::LightGray => "lightGray",
            CanvasShade::White => "white",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CanvasShade::Theme => "Theme Default",
            CanvasShade::Black => "Black",
            CanvasShade::DarkGray => "Dark Gray",
            CanvasShade::MediumGray => "Medium Gray",
            CanvasShade::LightGray => "Light Gray",
            CanvasShade::White => "White",
        }
    }

    pub fn from_id(id: &str) -> Option<CanvasShade> {
        CanvasShade::ALL.into_iter().find(|s| s.id() == id)
    }

    pub fn next(self) -> CanvasShade {
        let i = CanvasShade::ALL.iter().position(|s| *s == self).unwrap_or(0);
        CanvasShade::ALL.get(i + 1).copied().unwrap_or(CanvasShade::Theme)
    }

    pub fn color(self, theme: Color32) -> Color32 {
        match self {
            CanvasShade::Theme => theme,
            CanvasShade::Black => Color32::BLACK,
            CanvasShade::DarkGray => Color32::from_gray(64),
            CanvasShade::MediumGray => Color32::from_gray(128),
            CanvasShade::LightGray => Color32::from_gray(192),
            CanvasShade::White => Color32::WHITE,
        }
    }
}

fn shade_id(filmstrip: bool) -> egui::Id {
    egui::Id::new(("app-canvas-shade", filmstrip))
}

pub fn loupe_shade(ctx: &egui::Context) -> CanvasShade {
    ctx.data(|d| d.get_temp::<CanvasShade>(shade_id(false))).unwrap_or_default()
}

pub fn filmstrip_shade(ctx: &egui::Context) -> CanvasShade {
    ctx.data(|d| d.get_temp::<CanvasShade>(shade_id(true))).unwrap_or_default()
}

pub fn set_canvas_shades(ctx: &egui::Context, loupe: CanvasShade, filmstrip: CanvasShade) {
    if loupe_shade(ctx) != loupe || filmstrip_shade(ctx) != filmstrip {
        ctx.data_mut(|d| {
            d.insert_temp(shade_id(false), loupe);
            d.insert_temp(shade_id(true), filmstrip);
        });
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::contrast;
    use crate::i18n::{Locale, set_language};

    #[test]
    fn compact_corner_radius_tokens() {
        let ctx = egui::Context::default();
        apply_kind(&ctx, ThemeKind::Charcoal);
        let classic = Tokens::get(&ctx);
        assert!(!classic.dense);
        assert_eq!(classic.radius(12.0), 12.0, "Classic keeps its card radius");
        assert_eq!(ctx.style_of(egui::Theme::Dark).visuals.window_corner_radius, CornerRadius::same(14));
        set_compact(&ctx, true);
        let dense = Tokens::get(&ctx);
        assert!(dense.dense);
        for classic_r in [3.0, 7.0, 12.0, 16.0, 40.0] {
            assert!(dense.radius(classic_r) <= DENSE_RADIUS, "{classic_r}");
        }
        assert_eq!(dense.radius(1.0), 1.0, "a smaller radius stays");
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let v = ctx.style_of(theme).visuals.clone();
            let max = DENSE_RADIUS as u8;
            assert!(v.window_corner_radius.nw <= max && v.menu_corner_radius.nw <= max);
            for w in [v.widgets.noninteractive, v.widgets.inactive, v.widgets.hovered, v.widgets.active, v.widgets.open] {
                assert!(w.corner_radius.nw <= max);
            }
        }
        set_compact(&ctx, false);
        assert!(!Tokens::get(&ctx).dense);
        assert_eq!(ctx.style_of(egui::Theme::Dark).visuals.window_corner_radius, CornerRadius::same(14));
    }

    #[test]
    fn selection_rings_stand_out_from_the_grid_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (what, surface) in [("grid", t.grid_bg), ("cell", t.cell), ("selected cell", t.cell_selected)] {
                assert!(contrast(t.ring_active, surface) >= 3.0, "{kind:?}: active ring on the {what}: {:.2}", contrast(t.ring_active, surface));
            }

            let mut selected_cells = vec![("grid", t.grid_bg), ("selected cell", t.cell_selected)];
            for label in lcc_catalog::ColorLabel::ALL {
                selected_cells.push(("labelled selected cell", label_background(t.cell_selected, Some(label), true)));
            }
            for (what, surface) in selected_cells {
                assert!(
                    contrast(t.ring_selected, surface) >= 3.0,
                    "{kind:?}: selected ring on the {what}: {:.2}",
                    contrast(t.ring_selected, surface)
                );
            }

            assert!(contrast(t.ring_inner, t.ring_active) >= 3.0, "{kind:?}: inner line against the active ring");
        }
    }

    #[test]
    fn a_search_match_is_easy_to_see_in_every_theme() {
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (what, surface) in [("panel", t.chrome), ("field", t.field), ("inset", t.inset)] {
                assert!(contrast(t.find_edge, surface) >= 3.0, "{kind:?}: outline on the {what}: {:.2}", contrast(t.find_edge, surface));

                let moved =
                    |a: Color32, b: Color32| u32::from(a.r().abs_diff(b.r())) + u32::from(a.g().abs_diff(b.g())) + u32::from(a.b().abs_diff(b.b()));
                assert!(moved(surface.blend(t.find), surface) >= 60, "{kind:?}: fill on the {what}: {}", moved(surface.blend(t.find), surface));

                assert!(
                    contrast(t.text, surface.blend(t.find)) >= 4.5,
                    "{kind:?}: text through the fill on the {what}: {:.2}",
                    contrast(t.text, surface.blend(t.find))
                );
            }
        }
    }

    #[test]
    fn buttons_are_raised_and_distinct_from_fields() {
        let luma = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            if kind.is_dark() {
                assert!(luma(t.button) > luma(t.chrome), "{kind:?}: button lighter than chrome");
            }
            assert_ne!(t.button, t.chrome, "{kind:?}: button and chrome fills differ");
            assert!(luma(t.button).abs_diff(luma(t.field)) >= 30, "{kind:?}: button and field fills differ");
            assert_ne!(t.hover, t.button, "{kind:?}: hover changes the fill");
            assert_ne!(t.pressed, t.hover, "{kind:?}: press changes the fill");
        }
    }

    #[test]
    fn thai_and_hebrew_folder_names_have_glyphs_in_every_ui_family() {
        folder_name_has_glyphs_in_every_ui_family("Thai", "Studio34 ถ่ายภาพงานแต่งงาน");
        folder_name_has_glyphs_in_every_ui_family("Hebr", "תמונות טנזניה 2024 ךםןףץ ־ ׳ ״ שָׁלוֹם");
    }

    fn folder_name_has_glyphs_in_every_ui_family(script: &str, name: &str) {
        if lcc_engine::craft_fonts().is_empty() {
            lcc_testkit::skip!(Fonts, "built without CRAFT_FONTS_DIR: no craft-fonts to check");
            return;
        }
        let Some(face) = lcc_engine::craft_fonts().iter().find(|f| f.covers(script)) else {
            assert!(lcc_engine::fonts::BUILD_LANGUAGE.is_some(), "font input includes {script}");
            lcc_testkit::skip!(Fonts, "this single-language build embeds no {script} face");
            return;
        };
        set_language(Locale::En);
        let definitions = font_definitions(lcc_engine::craft_fonts());
        let face_name = craft_font_name(face);
        assert!(definitions.font_data.contains_key(&face_name));

        let strong = format!("{face_name} strong");
        for family in [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert!(names.contains(&face_name) || (family == semibold_family() && names.contains(&strong)), "{family:?} falls back on {face_name}");
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(definitions);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
        frame.textures_delta.clear();
        ctx.fonts_mut(|fonts| {
            for family in [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace] {
                let id = FontId::new(13.0, family);

                for ch in name.chars().filter(|ch| !ch.is_ascii()) {
                    assert!(fonts.has_glyph(&id, ch), "{id:?} has {ch} (U+{:04X})", ch as u32);
                }
            }
        });
    }

    #[test]
    fn native_chinese_face_falls_back_after_default_faces() {
        static FACES: &[lcc_engine::CraftFont] = &[
            lcc_engine::CraftFont {
                family: "BIZ UDPGothic",
                style: "Regular",
                scripts: &["Jpan", "Latn"],
                bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
            },
            lcc_engine::CraftFont {
                family: "Noto Sans CJK SC",
                style: "Regular",
                scripts: &["Hans", "Latn"],
                bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
            },
        ];
        set_language(Locale::ZhHans);
        let definitions = font_definitions(FACES);
        let defaults = FontDefinitions::default();
        let default_prop = defaults.families.get(&FontFamily::Proportional).expect("default proportional fonts");
        let chinese = "craft-fonts Noto Sans CJK SC Regular";
        for (family, primary) in [(FontFamily::Proportional, "Inter"), (FontFamily::Name(FONT_SEMIBOLD.into()), "Inter-SemiBold")] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert_eq!(names.first().map(String::as_str), Some(primary));
            assert_eq!(names.get(1), default_prop.first());
            assert!(names.iter().position(|name| name == chinese).is_some_and(|position| position > default_prop.len()));
        }
        let mono = definitions.families.get(&FontFamily::Monospace).expect("monospace font family");
        let default_mono = defaults.families.get(&FontFamily::Monospace).expect("default monospace fonts");
        assert_eq!(mono.first(), default_mono.first());
        assert!(mono.iter().position(|name| name == chinese).is_some_and(|position| position >= default_mono.len()));
        set_language(Locale::En);
    }

    #[test]
    fn separate_web_chinese_face_is_available_in_every_ui_family() {
        if !crate::i18n::Locale::ZhHans.in_build() || !crate::i18n::Locale::Ja.in_build() {
            lcc_testkit::skip!(Fonts, "a single-language build cannot switch between Chinese and Japanese");
            return;
        }

        static JAPANESE: &[lcc_engine::CraftFont] = &[lcc_engine::CraftFont {
            family: "BIZ UDPGothic",
            style: "Regular",
            scripts: &["Jpan", "Latn"],
            bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        }];
        let embedded = lcc_engine::craft_fonts().iter().find(|font| font.family == "Noto Sans CJK SC" && font.style == "Regular");
        let fallback: &'static [u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let source = embedded.map_or(fallback, |font| font.bytes);
        let chinese = Arc::new(FontData::from_static(source));
        set_language(Locale::ZhHans);
        let definitions = font_definitions_with_chinese(JAPANESE, Some(&chinese));
        let default_count = FontDefinitions::default().families.get(&FontFamily::Proportional).map_or(0, Vec::len);
        for (family, primary) in [(FontFamily::Proportional, "Inter"), (FontFamily::Name(FONT_SEMIBOLD.into()), "Inter-SemiBold")] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert_eq!(names.first().map(String::as_str), Some(primary));
            assert_eq!(names.get(1 + default_count).map(String::as_str), Some(WEB_CHINESE_FONT));
        }
        assert!(definitions.families.get(&FontFamily::Monospace).is_some_and(|names| names.contains(&WEB_CHINESE_FONT.to_string())));

        if embedded.is_some() {
            let ctx = egui::Context::default();
            ctx.set_fonts(definitions);
            let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
            frame.textures_delta.clear();
            ctx.fonts_mut(|fonts| {
                for family in [FontFamily::Proportional, FontFamily::Name(FONT_SEMIBOLD.into()), FontFamily::Monospace] {
                    let id = FontId::new(13.0, family);
                    assert!("简体中文字".chars().all(|ch| fonts.has_glyph(&id, ch)), "{id:?}");
                }
            });
        }

        set_language(Locale::Ja);
        let japanese = font_definitions_with_chinese(JAPANESE, Some(&chinese));
        let names = japanese.families.get(&FontFamily::Proportional).expect("proportional fonts");
        assert_eq!(names.get(1 + default_count).map(String::as_str), Some("craft-fonts BIZ UDPGothic Regular"));
        assert_eq!(names.get(2 + default_count).map(String::as_str), Some(WEB_CHINESE_FONT));
        set_language(Locale::En);
    }

    const ARABIC_WORD: &str = "الصور";

    fn semibold_family() -> FontFamily {
        FontFamily::Name(FONT_SEMIBOLD.into())
    }

    fn width_and_ink(definitions: FontDefinitions, text: &str, family: FontFamily) -> (f32, u64) {
        let ctx = egui::Context::default();
        ctx.set_fonts(definitions);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {});
        frame.textures_delta.clear();
        ctx.fonts_mut(|fonts| {
            let galley = fonts.layout_no_wrap(text.into(), FontId::new(13.0, family), Color32::WHITE);
            let atlas = fonts.image();
            let mut ink = 0_u64;
            for glyph in galley.rows.iter().flat_map(|row| row.glyphs.iter()) {
                let (min, max) = (glyph.uv_rect.min, glyph.uv_rect.max);
                for y in min[1]..max[1] {
                    for x in min[0]..max[0] {
                        ink += u64::from(atlas[(usize::from(x), usize::from(y))].a());
                    }
                }
            }
            (galley.size().x, ink)
        })
    }

    fn variable_arabic_face() -> Option<&'static lcc_engine::CraftFont> {
        let face = lcc_engine::craft_fonts().iter().find(|font| font.covers("Arab"))?;
        FontData::from_static(face.bytes).variation_axes().iter().any(|axis| axis.tag.to_be_bytes() == *b"wght").then_some(face)
    }

    #[test]
    fn strong_arabic_text_is_heavier_than_regular_with_a_variable_face() {
        if variable_arabic_face().is_none() {
            eprintln!("skipped: built without a variable-weight craft-fonts face for Arabic");
            return;
        }
        set_language(Locale::En);

        let (regular_width, regular_ink) = width_and_ink(font_definitions(lcc_engine::craft_fonts()), ARABIC_WORD, FontFamily::Proportional);
        let (strong_width, strong_ink) = width_and_ink(font_definitions(lcc_engine::craft_fonts()), ARABIC_WORD, semibold_family());
        eprintln!("{ARABIC_WORD}: regular {regular_width} px, ink {regular_ink}; strong {strong_width} px, ink {strong_ink}");

        assert!(strong_width > regular_width, "strong Arabic is wider than regular: strong {strong_width} px, regular {regular_width} px");
        assert!(strong_ink as f64 > regular_ink as f64 * 1.05, "strong Arabic has more ink than regular: strong {strong_ink}, regular {regular_ink}");
    }

    #[test]
    fn regular_text_and_latin_are_unchanged_by_the_strong_variable_face() {
        let Some(arabic) = variable_arabic_face() else {
            eprintln!("skipped: built without a variable-weight craft-fonts face for Arabic");
            return;
        };
        set_language(Locale::En);

        let definitions = font_definitions(lcc_engine::craft_fonts());

        let name = craft_font_name(arabic);
        assert_eq!(definitions.font_data.get(&name).map(|data| &data.tweak), Some(&egui::FontTweak::default()));
        let plain_weight = egui::epaint::text::VariationCoords::default();
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let names = definitions.families.get(&family).expect("UI font family");
            assert!(names.contains(&name), "{family:?} falls back on {name}");
            for other in names.iter().filter(|other| **other != name) {
                let coords = definitions.font_data.get(other).map(|data| data.tweak.coords.clone()).unwrap_or_default();
                assert_eq!(coords, plain_weight, "{family:?}: {other} is drawn at the weight its file has");
            }
        }

        let mut plain = FontDefinitions::default();
        plain.font_data.insert("Inter".into(), Arc::new(FontData::from_static(include_bytes!("../../../assets/fonts/Inter-Regular.ttf"))));
        plain.font_data.insert("Arabic".into(), Arc::new(FontData::from_static(arabic.bytes)));
        plain.families.insert(FontFamily::Proportional, vec!["Inter".into(), "Arabic".into()]);
        let (width, ink) = width_and_ink(definitions.clone(), ARABIC_WORD, FontFamily::Proportional);
        assert_eq!((width, ink), width_and_ink(plain, ARABIC_WORD, FontFamily::Proportional));

        for family in [FontFamily::Proportional, semibold_family()] {
            assert_eq!(
                width_and_ink(definitions.clone(), "Library", family.clone()),
                width_and_ink(font_definitions(&[]), "Library", family.clone()),
                "{family:?}"
            );
        }
        let (regular, _) = width_and_ink(definitions.clone(), "Library", FontFamily::Proportional);
        let (strong, _) = width_and_ink(definitions, "Library", semibold_family());
        assert!(strong > regular, "strong Latin stays wider than regular: {strong} px, {regular} px");
    }

    #[test]
    fn text_in_a_script_without_a_face_paints_boxes_and_never_panics() {
        for text in ["日本語の文字", "简体中文字", "繁體中文字"] {
            let (width, ink) = width_and_ink(font_definitions(&[]), text, FontFamily::Proportional);
            assert!(width > 0.0 && ink > 0, "{text:?} draws boxes without a face: {width} px, ink {ink}");
        }
    }

    #[test]
    fn a_static_face_has_no_strong_twin() {
        static FACES: &[lcc_engine::CraftFont] = &[lcc_engine::CraftFont {
            family: "Static Sans",
            style: "Regular",
            scripts: &["Thai"],
            bytes: include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        }];
        set_language(Locale::En);
        for craft in [FACES, &[]] {
            let definitions = font_definitions(craft);

            assert!(definitions.font_data.values().all(|data| data.tweak.coords == egui::epaint::text::VariationCoords::default()));
            let regular = definitions.families.get(&FontFamily::Proportional).expect("regular family");
            let strong = definitions.families.get(&semibold_family()).expect("strong family");
            assert_eq!(regular.get(1..), strong.get(1..));
            assert_eq!(definitions.font_data.len(), FontDefinitions::default().font_data.len() + 2 + craft.len());
        }
    }

    #[test]
    fn ui_font_sizes_scale_shaping_and_row_height_without_accumulating() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply(&ctx);

        let measure = |ctx: &egui::Context, size: UiFontSize| -> (f32, f32) {
            set_ui_font_size(ctx, size);
            let mut measured = (0.0, 0.0);
            for _ in 0..2 {
                let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    let t = Tokens::get(ctx);
                    let font = t.font(12.0);
                    let row = ctx.fonts_mut(|f| f.row_height(&font));
                    let width = ctx.fonts_mut(|f| f.layout_no_wrap("Appearance".into(), font, Color32::WHITE).size().x);
                    measured = (row, width);
                });
                frame.textures_delta.clear();
            }
            measured
        };

        let (tiny_row, tiny_w) = measure(&ctx, UiFontSize::Tiny);
        let (small_row, small_w) = measure(&ctx, UiFontSize::Small);
        let (medium_row, medium_w) = measure(&ctx, UiFontSize::Medium);
        let (large_row, large_w) = measure(&ctx, UiFontSize::Large);

        assert!(tiny_row < small_row && small_row < medium_row && medium_row < large_row);
        assert!(tiny_w < small_w && small_w < medium_w && medium_w < large_w);

        let (small_again_row, small_again_w) = measure(&ctx, UiFontSize::Small);
        assert!((small_again_row - small_row).abs() < 1e-4);
        assert!((small_again_w - small_w).abs() < 1e-4);
    }

    #[test]
    fn saved_ui_font_size_survives_first_frame_install() {
        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            install_fonts(ctx);
            apply(ctx);
            set_ui_font_size(ctx, UiFontSize::Large);
        });
        frame.textures_delta.clear();
        let mut active_semibold = false;
        let mut large_scale = 0.0;
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            active_semibold = ui_fonts_active(ctx);
            large_scale = ctx.fonts(|f| f.definitions().font_data.get("Inter").expect("Inter font installed").tweak.scale);
        });
        frame.textures_delta.clear();
        assert!(active_semibold, "custom UI fonts should remain active after first-frame size change");
        assert!((large_scale - UiFontSize::Large.scale()).abs() < 1e-4);
    }
}
