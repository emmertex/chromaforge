//! GPU adapter selection (`AdapterKey`: `backend:vendor:device:name#n`) for editing and helper cards.
//! Editing order: `<PREFIX>_GPU_ADAPTER` -> saved setting -> display adapter -> wgpu high-performance.

use std::fmt;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AdapterKey {
    pub backend: String,
    pub vendor: u32,
    pub device: u32,
    pub name: String,
    /// 1-based disambiguator for identical cards (`device_pci_bus_id` isn't unique on DX12).
    pub index: u32,
}

impl AdapterKey {
    pub fn parse(s: &str) -> Option<AdapterKey> {
        let s = s.trim();
        let (backend, rest) = s.split_once(':')?;
        let (vendor, rest) = rest.split_once(':')?;
        let (device, rest) = rest.split_once(':')?;
        let (name, index) = match rest.rsplit_once('#') {
            Some((n, i)) => (n, i.trim().parse::<u32>().ok().filter(|i| *i >= 1)?),
            None => (rest, 1),
        };
        let backend = backend.trim().to_ascii_lowercase();
        let name = name.trim();
        if backend.is_empty() || name.is_empty() || !backend.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        Some(AdapterKey {
            backend,
            vendor: u32::from_str_radix(vendor.trim(), 16).ok()?,
            device: u32::from_str_radix(device.trim(), 16).ok()?,
            name: name.to_string(),
            index,
        })
    }

    /// The key of the `index`-th card (1-based) of this model.
    pub fn of(info: &wgpu::AdapterInfo, index: u32) -> AdapterKey {
        AdapterKey {
            backend: backend_name(info.backend),
            vendor: info.vendor,
            device: info.device,
            name: info.name.trim().to_string(),
            index: index.max(1),
        }
    }

    /// What names a physical card model on any backend (PCI vendor, device, name): the one definition of "the same
    /// card" that [`AdapterKey::same_card`], [`AdapterKey::same_model`], [`ScreenCard::is`] and
    /// [`same_physical_builtin`] all compare by.
    fn card_id(&self) -> (u32, u32, &str) {
        (self.vendor, self.device, &self.name)
    }

    /// Same model as `other` (backend, ids and name), whichever of identical cards it is.
    pub fn same_model(&self, other: &AdapterKey) -> bool {
        self.backend == other.backend && self.same_card(other)
    }

    /// Same physical card model as `other` on any backend (PCI vendor/device and name): on Windows
    /// one card is listed through both DX12 and Vulkan, so a key saved on one backend still names
    /// the card when the other is in use.
    pub fn same_card(&self, other: &AdapterKey) -> bool {
        self.card_id() == other.card_id()
    }

    /// Same PCI vendor and device ids (not both zero: some backends report none).
    fn same_ids(&self, other: &AdapterKey) -> bool {
        self.vendor == other.vendor && self.device == other.device && (self.vendor != 0 || self.device != 0)
    }
}

/// Which of the `ok` entries a saved `key` names, whichever backend lists the card now: the exact
/// key, else the same model (another of identical cards), else the same card on another backend
/// (the same one of identical cards first), else the only card with the same PCI ids (drivers that
/// name the card differently per backend).
pub fn find_card(entries: &[AdapterEntry], key: &AdapterKey, ok: impl Fn(&AdapterEntry) -> bool) -> Option<usize> {
    let pos = |f: &dyn Fn(&AdapterEntry) -> bool| entries.iter().position(|e| ok(e) && f(e));
    pos(&|e| e.key == *key)
        .or_else(|| pos(&|e| e.key.same_model(key)))
        .or_else(|| pos(&|e| e.key.same_card(key) && e.key.index == key.index))
        .or_else(|| pos(&|e| e.key.same_card(key)))
        .or_else(|| {
            let mut ids = entries.iter().enumerate().filter(|(_, e)| ok(e) && e.key.same_ids(key));
            match (ids.next(), ids.next()) {
                (Some((i, _)), None) => Some(i),
                _ => None,
            }
        })
}

/// The settings' cards in one line for the log (`key (usable|why not)`).
fn listing(entries: &[AdapterEntry]) -> String {
    let all: Vec<String> = entries
        .iter()
        .map(|e| match &e.why_not {
            None => e.key.to_string(),
            Some(why) => format!("{} (not usable: {why})", e.key),
        })
        .collect();
    if all.is_empty() { "none".to_string() } else { all.join(", ") }
}

impl fmt::Display for AdapterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{:04x}:{:04x}:{}#{}", self.backend, self.vendor, self.device, self.name, self.index)
    }
}

/// wgpu's backend name in lower case (`dx12`, `vulkan`, `metal`, `gl`). Part of the saved key text, so each is spelled
/// out here rather than taken from wgpu's `Debug` output; a new wgpu backend is a compile error until it is named.
pub fn backend_name(b: wgpu::Backend) -> String {
    match b {
        wgpu::Backend::Noop => "noop",
        wgpu::Backend::Vulkan => "vulkan",
        wgpu::Backend::Metal => "metal",
        wgpu::Backend::Dx12 => "dx12",
        wgpu::Backend::Gl => "gl",
        wgpu::Backend::BrowserWebGpu => "browserwebgpu",
    }
    .to_string()
}

/// What kind of card it is, in the words the settings use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterKind {
    /// A graphics card of its own (with its own memory).
    Dedicated,
    /// Graphics built into the processor (shares the computer's memory).
    BuiltIn,
    /// A virtual machine's or a remote session's adapter.
    Virtual,
    /// A software renderer (WARP, llvmpipe): never used, the CPU pipeline is faster.
    Software,
    Other,
}

impl AdapterKind {
    pub fn of(t: wgpu::DeviceType) -> AdapterKind {
        match t {
            wgpu::DeviceType::DiscreteGpu => AdapterKind::Dedicated,
            wgpu::DeviceType::IntegratedGpu => AdapterKind::BuiltIn,
            wgpu::DeviceType::VirtualGpu => AdapterKind::Virtual,
            wgpu::DeviceType::Cpu => AdapterKind::Software,
            wgpu::DeviceType::Other => AdapterKind::Other,
        }
    }

    /// `dedicated`, `builtIn`, `virtual`, `software`, `other` (the `app.gpu` reply).
    pub fn id(self) -> &'static str {
        match self {
            AdapterKind::Dedicated => "dedicated",
            AdapterKind::BuiltIn => "builtIn",
            AdapterKind::Virtual => "virtual",
            AdapterKind::Software => "software",
            AdapterKind::Other => "other",
        }
    }
}

/// One graphics card as the settings list it ([`crate::adapters`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterEntry {
    pub key: AdapterKey,
    pub name: String,
    pub kind: AdapterKind,
    /// Its own memory (bytes), when the system says.
    pub memory: Option<u64>,
    /// wgpu's backend (`dx12` …).
    pub backend: String,
    /// The window is drawn on it (the card the screen is connected to).
    pub drives_screen: bool,
    /// The app can render on it; else why not ([`AdapterEntry::why_not`]).
    pub usable: bool,
    pub why_not: Option<String>,
}

/// Fewest storage buffers per shader stage the render kernels need.
pub const MIN_STORAGE_BUFFERS: u32 = 10;

/// Why a card with `storage` storage buffers per shader stage can't render (fewer than [`MIN_STORAGE_BUFFERS`]);
/// `None` when it has enough. The one place the limit is compared and worded, for the listing here and for opening
/// a device.
pub fn too_few_storage_buffers(storage: u32) -> Option<String> {
    (storage < MIN_STORAGE_BUFFERS).then(|| format!("too few storage buffers per shader stage ({storage} < {MIN_STORAGE_BUFFERS})"))
}

/// The window's card, as its adapter describes it (any backend: the window may draw with Vulkan
/// while compute uses DX12, so only the ids and the name are compared).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenCard {
    pub vendor: u32,
    pub device: u32,
    pub name: String,
}

impl ScreenCard {
    pub fn of(info: &wgpu::AdapterInfo) -> ScreenCard {
        ScreenCard { vendor: info.vendor, device: info.device, name: info.name.trim().to_string() }
    }

    fn is(&self, key: &AdapterKey) -> bool {
        (self.vendor, self.device, self.name.as_str()) == key.card_id()
    }
}

/// Whether `a` and `b` are enumerations of the same physical built-in (integrated) GPU.
/// Unlike identical discrete cards, a system has at most one physical integrated GPU of a given
/// vendor/device/name, so enumerating it twice (e.g. DX12 twice or DX12 + Vulkan) does not yield
/// a separate second card.
pub(crate) fn same_physical_builtin(a: &AdapterEntry, b: &AdapterEntry) -> bool {
    a.kind == AdapterKind::BuiltIn && b.kind == AdapterKind::BuiltIn && a.key.same_card(&b.key)
}

/// Which of `entries` the window draws on (`screen`: the card the app told, if it did). The one rule, for the
/// listing as it is made ([`entries_from`]) and as the screen's card becomes known later ([`State::set_screen`]):
/// the entries that are the screen's card (any backend, see [`ScreenCard`]) mark `drives_screen`: all of a built-in
/// GPU's enumerations (one physical GPU however often it is listed), but only the first of identical discrete cards.
fn mark_screen(entries: &mut [AdapterEntry], screen: Option<&ScreenCard>) {
    let mut discrete_taken = false;
    for e in entries.iter_mut() {
        let matches = screen.is_some_and(|s| s.is(&e.key));
        e.drives_screen = matches && (e.kind == AdapterKind::BuiltIn || !discrete_taken);
        if e.kind != AdapterKind::BuiltIn {
            discrete_taken |= e.drives_screen;
        }
    }
}

/// The settings' list from wgpu's adapters, in its order: (adapter info, its storage buffers per
/// shader stage, its memory). Identical discrete cards get `#1`, `#2` … and the screen's card is
/// the first of its model; duplicate enumerations of the same built-in GPU all mark
/// `drives_screen`.
pub fn entries_from(adapters: &[(wgpu::AdapterInfo, u32, Option<u64>)], screen: Option<&ScreenCard>) -> Vec<AdapterEntry> {
    let mut out: Vec<AdapterEntry> = Vec::with_capacity(adapters.len());
    for (info, storage, memory) in adapters {
        let n = out.iter().filter(|e| e.key.same_model(&AdapterKey::of(info, 1))).count();
        let key = AdapterKey::of(info, u32::try_from(n).unwrap_or(u32::MAX).saturating_add(1));
        let kind = AdapterKind::of(info.device_type);
        let why_not = if kind == AdapterKind::Software {
            Some("a software renderer: the processor is faster".to_string())
        } else {
            too_few_storage_buffers(*storage)
        };
        out.push(AdapterEntry {
            name: key.name.clone(),
            key,
            kind,
            memory: *memory,
            backend: backend_name(info.backend),
            drives_screen: false,
            usable: why_not.is_none(),
            why_not,
        });
    }
    mark_screen(&mut out, screen);
    out
}

/// How the editing card was chosen ([`resolve_card`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// `<PREFIX>_GPU_ADAPTER` names it.
    Variable,
    /// Chosen in the settings.
    Chosen,
    /// Automatic: the card that drives the screen.
    Screen,
    /// Automatic without a screen's card known (or usable): wgpu's high-performance pick.
    Default,
}

/// The editing card: which entry (`None`: let wgpu pick the high-performance one), how, and the
/// saved card when it isn't there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub index: Option<usize>,
    pub how: How,
    pub missing: Option<AdapterKey>,
}

/// Which of `entries` edits: `variable` (`<PREFIX>_GPU_ADAPTER`, part of a name, any case), else
/// the `saved` card ([`find_card`]: on any backend), else the screen's, else wgpu's pick. Only
/// usable cards are picked.
pub fn resolve_card(entries: &[AdapterEntry], variable: Option<&str>, saved: Option<&AdapterKey>) -> Resolution {
    let mut missing = None;
    if let Some(w) = variable.map(str::trim).filter(|w| !w.is_empty()) {
        if let Some(i) = entries.iter().position(|e| e.usable && crate::backend::adapter_name_matches(w, &e.name)) {
            return Resolution { index: Some(i), how: How::Variable, missing };
        }
        log::warn!(
            "gpu: {}={w} names none of the usable graphics cards ({}); using the default choice",
            lcc_brand::env_var("GPU_ADAPTER"),
            listing(entries)
        );
    }
    if let Some(k) = saved {
        if let Some(i) = find_card(entries, k, |e| e.usable) {
            if let Some(e) = entries.get(i) {
                log::info!("gpu: editing card {} (saved as {k})", e.key);
            }
            return Resolution { index: Some(i), how: How::Chosen, missing };
        }
        log::warn!("gpu: the saved editing card {k} isn't listed; cards: {}", listing(entries));
        missing = Some(k.clone());
    }
    match entries.iter().position(|e| e.usable && e.drives_screen) {
        Some(i) => Resolution { index: Some(i), how: How::Screen, missing },
        None => Resolution { index: None, how: How::Default, missing },
    }
}

/// What the settings say about the second graphics card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HelperChoice {
    /// Automatic: another usable card than the editing one, dedicated first (decision 1: used when
    /// found).
    #[default]
    Auto,
    /// Don't use one.
    Off,
    /// This card (not when it is the editing card).
    Card(AdapterKey),
    /// A second device on the editing card itself (``<PREFIX>_GPU_HELPER`=same`: tests of the two-
    /// device logic on a one-card machine, benchmarks).
    Same,
    /// The card whose name contains this (``<PREFIX>_GPU_HELPER`=4070`).
    Named(String),
}

/// The words the helper's setting and `<PREFIX>_GPU_HELPER` both take: the one table [`HelperChoice::parse_setting`]
/// and [`HelperChoice::parse_variable`] read, which differ only in what text that is no word means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperWord {
    Auto,
    Off,
    /// (never offered in Settings: tests and benchmarks of two devices on one card)
    Same,
}

impl HelperWord {
    fn of(text: &str) -> Option<HelperWord> {
        if crate::is_off_word(text) {
            return Some(HelperWord::Off);
        }
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "automatic" => Some(HelperWord::Auto),
            "same" => Some(HelperWord::Same),
            _ => None,
        }
    }

    fn choice(self) -> HelperChoice {
        match self {
            HelperWord::Auto => HelperChoice::Auto,
            HelperWord::Off => HelperChoice::Off,
            HelperWord::Same => HelperChoice::Same,
        }
    }
}

impl HelperChoice {
    /// The setting's text: `""` Automatic, `off`, or a card's key. Unknown text is Automatic.
    pub fn parse_setting(s: &str) -> HelperChoice {
        let t = s.trim();
        if t.is_empty() {
            return HelperChoice::Auto;
        }
        match HelperWord::of(t) {
            Some(word) => word.choice(),
            None => AdapterKey::parse(t).map_or_else(
                || {
                    log::warn!("gpu: the saved second-card setting {t:?} is not a card; using Automatic");
                    HelperChoice::Auto
                },
                HelperChoice::Card,
            ),
        }
    }

    /// `<PREFIX>_GPU_HELPER`: `off`, `same`, `auto`, a key, or part of a card's name.
    pub fn parse_variable(s: &str) -> Option<HelperChoice> {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        Some(match HelperWord::of(t) {
            Some(word) => word.choice(),
            None => AdapterKey::parse(t).map_or_else(|| HelperChoice::Named(t.to_string()), HelperChoice::Card),
        })
    }

    /// The setting's text for this choice (`Named` is the variable's only: Automatic).
    pub fn setting(&self) -> String {
        match self {
            HelperChoice::Off => "off".into(),
            HelperChoice::Card(k) => k.to_string(),
            HelperChoice::Same => "same".into(),
            _ => String::new(),
        }
    }
}

/// Which of `entries` helps (`None`: no helper), the editing card being entry `primary`.
/// `variable_pins` — `<PREFIX>_GPU_ADAPTER` is set: work stays on that one card, so Automatic
/// means no helper (agents test on one card and must leave the other alone); a helper named
/// outright still counts.
pub fn resolve_helper(entries: &[AdapterEntry], primary: Option<usize>, choice: &HelperChoice, variable_pins: bool) -> Option<usize> {
    let other = |i: &usize| {
        Some(*i) != primary && !primary.and_then(|p| entries.get(p)).zip(entries.get(*i)).is_some_and(|(p, e)| same_physical_builtin(p, e))
    };
    match choice {
        HelperChoice::Off => None,
        HelperChoice::Same => primary.filter(|i| entries.get(*i).is_some_and(|e| e.usable)),
        HelperChoice::Card(k) => {
            let found = find_card(entries, k, |e| e.usable);
            if found.is_none() {
                log::warn!("gpu: the saved second card {k} isn't listed; cards: {}", listing(entries));
            }
            found.filter(other)
        }
        HelperChoice::Named(n) => {
            if !entries.iter().any(|e| e.usable && crate::backend::adapter_name_matches(n, &e.name)) {
                log::warn!("gpu: the second card {n:?} names none of the usable graphics cards; cards: {}", listing(entries));
            }
            (0..entries.len()).filter(other).find(|i| entries.get(*i).is_some_and(|e| e.usable && crate::backend::adapter_name_matches(n, &e.name)))
        }
        HelperChoice::Auto if variable_pins => None,
        HelperChoice::Auto => {
            let candidates = || (0..entries.len()).filter(other).filter(|i| entries.get(*i).is_some_and(|e| e.usable));
            candidates()
                .find(|i| entries.get(*i).is_some_and(|e| e.kind == AdapterKind::Dedicated))
                .or_else(|| candidates().find(|i| entries.get(*i).is_some_and(|e| e.kind != AdapterKind::Virtual)))
        }
    }
}

// ----------------------------------------------------------------------------------- the state

/// The choices in force and what is known about the cards (process-wide).
struct State {
    /// Graphics card for editing (`None`: Automatic).
    card: Option<AdapterKey>,
    helper: HelperChoice,
    /// The card the window draws on, once the app told ([`set_screen_card`]).
    screen: Option<ScreenCard>,
    /// The last listing ([`crate::list_adapters`]).
    listed: Option<Vec<AdapterEntry>>,
    /// Saved cards already reported missing in this session (once each).
    told_missing: Vec<AdapterKey>,
}

impl State {
    /// The window's card became known: remember it and re-mark the cached listing the way [`entries_from`] marks
    /// a new one.
    fn set_screen(&mut self, card: ScreenCard) {
        if let Some(l) = self.listed.as_mut() {
            mark_screen(l, Some(&card));
        }
        self.screen = Some(card);
    }
}

static STATE: Mutex<State> = Mutex::new(State { card: None, helper: HelperChoice::Auto, screen: None, listed: None, told_missing: Vec::new() });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The saved editing card (`None`: Automatic).
pub(crate) fn card() -> Option<AdapterKey> {
    state().card.clone()
}

/// Set the editing card; `true` when it changed.
pub(crate) fn set_card(key: Option<AdapterKey>) -> bool {
    let mut s = state();
    let changed = s.card != key;
    s.card = key;
    changed
}

/// The helper as the settings say, before `<PREFIX>_GPU_HELPER`.
pub(crate) fn helper_setting() -> HelperChoice {
    state().helper.clone()
}

/// Set the helper's choice; `true` when it changed.
pub(crate) fn set_helper(choice: HelperChoice) -> bool {
    let mut s = state();
    let changed = s.helper != choice;
    s.helper = choice;
    changed
}

/// The helper in force: `<PREFIX>_GPU_HELPER` when set, else the settings'.
pub(crate) fn helper_choice() -> HelperChoice {
    helper_variable().unwrap_or_else(helper_setting)
}

/// `<PREFIX>_GPU_HELPER`, parsed.
pub(crate) fn helper_variable() -> Option<HelperChoice> {
    lcc_brand::env("GPU_HELPER").as_deref().and_then(HelperChoice::parse_variable)
}

pub(crate) fn screen() -> Option<ScreenCard> {
    state().screen.clone()
}

pub(crate) fn set_screen(card: ScreenCard) {
    state().set_screen(card);
}

pub(crate) fn listed() -> Option<Vec<AdapterEntry>> {
    state().listed.clone()
}

pub(crate) fn set_listed(entries: Vec<AdapterEntry>) {
    state().listed = Some(entries);
}

/// `true` the first time `key` is reported missing in this session.
pub(crate) fn first_report_of_missing(key: &AdapterKey) -> bool {
    let mut s = state();
    if s.told_missing.contains(key) {
        return false;
    }
    s.told_missing.push(key.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every word that switches one GPU setting off switches all of them off, in any case and with spaces round it:
    /// the helper's setting and variable, the backend list (which also takes `cpu`) and the process-wide `GPU` switch.
    #[test]
    fn one_vocabulary_of_switched_off_words() {
        use crate::backend::{BackendChoice, parse_backends};
        for word in crate::OFF_WORDS {
            for text in [word.to_string(), word.to_uppercase(), format!("  {word}\t")] {
                assert!(crate::is_off_word(&text), "{text:?}");
                assert_eq!(HelperChoice::parse_setting(&text), HelperChoice::Off, "setting {text:?}");
                assert_eq!(HelperChoice::parse_variable(&text), Some(HelperChoice::Off), "variable {text:?}");
                assert_eq!(parse_backends(&text), Some(BackendChoice::Off), "backends {text:?}");
            }
        }
        // `cpu` is a backend name (compute on the CPU), not a switch word of the other settings
        assert_eq!(parse_backends("CPU"), Some(BackendChoice::Off));
        assert!(!crate::is_off_word("cpu"));
        assert_eq!(HelperChoice::parse_variable("cpu"), Some(HelperChoice::Named("cpu".into())));
        // near misses stay what they were: an unknown backend list, not an off word
        for text in ["", "offf", "of", "00", "nope", "falsey"] {
            assert!(!crate::is_off_word(text), "{text:?}");
            assert_ne!(parse_backends(text), Some(BackendChoice::Off), "backends {text:?}");
        }
    }

    fn info(name: &str, vendor: u32, device: u32, t: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo { name: name.into(), vendor, device, ..wgpu::AdapterInfo::new(t, wgpu::Backend::Dx12) }
    }

    /// The user's machine: the screen's card first in wgpu's order, the helper, Windows' software
    /// renderer.
    fn two_cards() -> Vec<(wgpu::AdapterInfo, u32, Option<u64>)> {
        use wgpu::DeviceType::{Cpu, DiscreteGpu};
        vec![
            (info("NVIDIA GeForce RTX 5070", 0x10de, 0x2f04, DiscreteGpu), 64, Some(12 << 30)),
            (info("NVIDIA GeForce RTX 4070 SUPER", 0x10de, 0x2783, DiscreteGpu), 64, Some(12 << 30)),
            (info("Microsoft Basic Render Driver", 0x1414, 0x8c, Cpu), 64, None),
        ]
    }

    fn screen_5070() -> ScreenCard {
        ScreenCard { vendor: 0x10de, device: 0x2f04, name: "NVIDIA GeForce RTX 5070".into() }
    }

    fn on(backend: wgpu::Backend, name: &str, vendor: u32, device: u32, t: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo { backend, ..info(name, vendor, device, t) }
    }

    /// The reported machine (#1711) listed through Vulkan: the 4060 laptop card and Intel Arc.
    fn laptop_vulkan() -> Vec<AdapterEntry> {
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu};
        let v = wgpu::Backend::Vulkan;
        entries_from(
            &[
                (on(v, "NVIDIA GeForce RTX 4060 Laptop GPU", 0x10de, 0x28e0, DiscreteGpu), 64, None),
                (on(v, "Intel(R) Arc(TM) Graphics", 0x8086, 0x7d55, IntegratedGpu), 64, None),
            ],
            None,
        )
    }

    #[test]
    fn a_card_saved_on_dx12_is_found_on_vulkan() {
        let e = laptop_vulkan();
        let saved = AdapterKey::parse("dx12:10de:28e0:NVIDIA GeForce RTX 4060 Laptop GPU#1").unwrap();
        let r = resolve_card(&e, None, Some(&saved));
        assert_eq!(r.index, Some(0));
        assert_eq!(r.how, How::Chosen);
        assert_eq!(r.missing, None);
        // the second card too, and back again from Vulkan to DX12
        let arc = AdapterKey::parse("dx12:8086:7d55:Intel(R) Arc(TM) Graphics#1").unwrap();
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Card(arc), false), Some(1));
        let dx = entries_from(&[(info("NVIDIA GeForce RTX 4060 Laptop GPU", 0x10de, 0x28e0, wgpu::DeviceType::DiscreteGpu), 64, None)], None);
        let vk = AdapterKey::parse("vulkan:10de:28e0:NVIDIA GeForce RTX 4060 Laptop GPU#1").unwrap();
        assert_eq!(find_card(&dx, &vk, |e| e.usable), Some(0));
    }

    #[test]
    fn find_card_prefers_the_exact_key_then_the_same_one_of_identical_cards() {
        use wgpu::DeviceType::DiscreteGpu;
        let (d, v) = (wgpu::Backend::Dx12, wgpu::Backend::Vulkan);
        let e = entries_from(
            &[
                (on(d, "RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
                (on(d, "RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
                (on(v, "RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
                (on(v, "RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
            ],
            None,
        );
        let k = |s: &str| AdapterKey::parse(s).unwrap();
        assert_eq!(find_card(&e, &k("vulkan:10de:2684:RTX 4090#2"), |_| true), Some(3));
        assert_eq!(find_card(&e, &k("dx12:10de:2684:RTX 4090#3"), |_| true), Some(0));
        assert_eq!(find_card(&e[2..], &k("dx12:10de:2684:RTX 4090#2"), |_| true), Some(1));
        assert_eq!(find_card(&e[2..], &k("dx12:10de:2684:RTX 4090#2"), |e| e.key.index == 1), Some(0));
    }

    #[test]
    fn find_card_falls_back_to_the_only_card_with_the_same_ids() {
        let e = laptop_vulkan();
        let k = |s: &str| AdapterKey::parse(s).unwrap();
        // a driver that names the card differently per backend
        assert_eq!(find_card(&e, &k("dx12:10de:28e0:NVIDIA RTX 4060 Laptop#1"), |_| true), Some(0));
        // not a card that isn't there, nor ids no backend reports
        assert_eq!(find_card(&e, &k("dx12:10de:2684:NVIDIA GeForce RTX 4090#1"), |_| true), None);
        let gl = entries_from(&[(on(wgpu::Backend::Gl, "llvm", 0, 0, wgpu::DeviceType::IntegratedGpu), 64, None)], None);
        assert_eq!(find_card(&gl, &k("vulkan:0:0:other#1"), |_| true), None);
        assert_eq!(find_card(&[], &k("vulkan:0:0:other#1"), |_| true), None);
        // two cards with the same ids and other names: ambiguous, so none
        let two = entries_from(
            &[
                (on(wgpu::Backend::Vulkan, "A", 0x10de, 1, wgpu::DeviceType::DiscreteGpu), 64, None),
                (on(wgpu::Backend::Vulkan, "B", 0x10de, 1, wgpu::DeviceType::DiscreteGpu), 64, None),
            ],
            None,
        );
        assert_eq!(find_card(&two, &k("dx12:10de:1:C#1"), |_| true), None);
    }

    #[test]
    fn keys_round_trip_and_parse_leniently() {
        let k = AdapterKey { backend: "dx12".into(), vendor: 0x10de, device: 0x2f04, name: "NVIDIA GeForce RTX 5070".into(), index: 1 };
        assert_eq!(k.to_string(), "dx12:10de:2f04:NVIDIA GeForce RTX 5070#1");
        assert_eq!(AdapterKey::parse(&k.to_string()), Some(k.clone()));
        // without the index: the first card of the model; spaces and case of the backend don't matter
        assert_eq!(AdapterKey::parse(" DX12:10DE:2F04:NVIDIA GeForce RTX 5070 "), Some(k.clone()));
        // a name with colons and a hash in it
        let odd = AdapterKey { backend: "vulkan".into(), vendor: 0x1002, device: 0x73bf, name: "AMD Radeon: RX #6800".into(), index: 2 };
        assert_eq!(AdapterKey::parse(&odd.to_string()), Some(odd));
        for bad in [
            "",
            "auto",
            "NVIDIA GeForce RTX 5070",
            "dx12:zz:2f04:x#1",
            "dx12:10de:2f04:#1",
            "dx12:10de:2f04:x#0",
            "dx12:10de:2f04:x#-1",
            "d x:1:2:x",
            ":1:2:x",
        ] {
            assert_eq!(AdapterKey::parse(bad), None, "{bad:?}");
        }
        // ids past 16 bits (some drivers) and absurd ones
        assert!(AdapterKey::parse("metal:0:0:Apple M4 Pro#1").is_some());
        assert_eq!(AdapterKey::parse("dx12:fffffffff:0:x#1"), None, "out of range");
    }

    #[test]
    fn identical_cards_are_numbered_and_the_screen_is_marked() {
        use wgpu::DeviceType::DiscreteGpu;
        let twins = [
            (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
            (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
        ];
        let screen = ScreenCard { vendor: 0x10de, device: 0x2684, name: "NVIDIA GeForce RTX 4090".into() };
        let e = entries_from(&twins, Some(&screen));
        assert_eq!(e[0].key.index, 1);
        assert_eq!(e[1].key.index, 2);
        assert!(e[0].drives_screen && !e[1].drives_screen, "the first of identical cards drives the screen");
        assert_ne!(e[0].key, e[1].key);
        assert!(e[0].key.same_model(&e[1].key));

        let e = entries_from(&two_cards(), Some(&screen_5070()));
        assert_eq!(e.len(), 3);
        assert!(e[0].drives_screen && !e[1].drives_screen && !e[2].drives_screen);
        assert!(e[0].usable && e[1].usable);
        assert!(!e[2].usable && e[2].kind == AdapterKind::Software && e[2].why_not.is_some());
        // a card with too few storage buffers is listed but not usable
        let weak = [(info("Old Card", 1, 2, DiscreteGpu), 8, None)];
        let e = entries_from(&weak, None);
        assert!(!e[0].usable && e[0].why_not.as_deref().is_some_and(|w| w.contains("storage buffers")));
    }

    /// The backend text is part of every saved key: these spellings are what earlier versions wrote.
    #[test]
    fn the_backend_names_in_saved_keys_are_stable() {
        use wgpu::Backend::{BrowserWebGpu, Dx12, Gl, Metal, Noop, Vulkan};
        for (backend, text) in [(Noop, "noop"), (Vulkan, "vulkan"), (Metal, "metal"), (Dx12, "dx12"), (Gl, "gl"), (BrowserWebGpu, "browserwebgpu")] {
            assert_eq!(backend_name(backend), text);
            let key = AdapterKey::of(&on(backend, "Card", 0x10de, 0x1, wgpu::DeviceType::DiscreteGpu), 1);
            assert_eq!(key.to_string(), format!("{text}:10de:0001:Card#1"));
            assert_eq!(AdapterKey::parse(&key.to_string()), Some(key));
        }
    }

    #[test]
    fn the_editing_card_follows_the_variable_then_the_setting_then_the_screen() {
        let e = entries_from(&two_cards(), Some(&screen_5070()));
        let k4070 = e[1].key.clone();
        // nothing chosen: the screen's card
        assert_eq!(resolve_card(&e, None, None), Resolution { index: Some(0), how: How::Screen, missing: None });
        // chosen in the settings
        assert_eq!(resolve_card(&e, None, Some(&k4070)), Resolution { index: Some(1), how: How::Chosen, missing: None });
        // the same model under another index (a card moved to another slot) still counts
        let moved = AdapterKey { index: 2, ..k4070.clone() };
        assert_eq!(resolve_card(&e, None, Some(&moved)).index, Some(1));
        // the variable wins over the setting
        assert_eq!(resolve_card(&e, Some("5070"), Some(&k4070)), Resolution { index: Some(0), how: How::Variable, missing: None });
        // a variable naming no card is ignored
        assert_eq!(resolve_card(&e, Some("radeon"), Some(&k4070)).index, Some(1));
        // the software renderer is never picked, by name or by key
        assert_eq!(resolve_card(&e, Some("basic render"), None).how, How::Screen);
        assert_eq!(resolve_card(&e, None, Some(&e[2].key)).missing, Some(e[2].key.clone()));
    }

    /// Decision 4: a chosen card that isn't there falls back to Automatic and the choice is kept.
    #[test]
    fn a_missing_card_falls_back_to_automatic() {
        let e = entries_from(&two_cards(), Some(&screen_5070()));
        let gone = AdapterKey::parse("dx12:10de:2b85:NVIDIA GeForce RTX 5090#1").unwrap();
        let r = resolve_card(&e, None, Some(&gone));
        assert_eq!(r, Resolution { index: Some(0), how: How::Screen, missing: Some(gone.clone()) });
        // without the screen known (headless): wgpu's pick
        let e = entries_from(&two_cards(), None);
        assert_eq!(resolve_card(&e, None, Some(&gone)), Resolution { index: None, how: How::Default, missing: Some(gone) });
        assert_eq!(resolve_card(&[], None, None), Resolution { index: None, how: How::Default, missing: None });
    }

    #[test]
    fn the_helper_is_another_card() {
        use wgpu::DeviceType::IntegratedGpu;
        let e = entries_from(&two_cards(), Some(&screen_5070()));
        // Automatic: the other dedicated card, never the software renderer
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Auto, false), Some(1));
        assert_eq!(resolve_helper(&e, Some(1), &HelperChoice::Auto, false), Some(0), "editing on the 4070: the 5070 helps");
        // the variable pins the work to one card: no automatic helper
        assert_eq!(resolve_helper(&e, Some(1), &HelperChoice::Auto, true), None);
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Off, false), None);
        // a named card, but never the editing card itself
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Card(e[1].key.clone()), false), Some(1));
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Card(e[0].key.clone()), false), None);
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Card(e[2].key.clone()), false), None, "not usable");
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Named("4070".into()), true), Some(1));
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Named("5070".into()), false), None);
        // a second device on the editing card (tests on one card)
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Same, false), Some(0));
        assert_eq!(resolve_helper(&e, None, &HelperChoice::Same, false), None);
        // one card only: no helper
        let one = entries_from(&two_cards()[..1], Some(&screen_5070()));
        assert_eq!(resolve_helper(&one, Some(0), &HelperChoice::Auto, false), None);
        // a built-in GPU helps when there is no other dedicated card
        let mixed = entries_from(
            &[two_cards()[0].clone(), (info("Intel(R) UHD Graphics 770", 0x8086, 0x4680, IntegratedGpu), 32, None)],
            Some(&screen_5070()),
        );
        assert_eq!(resolve_helper(&mixed, Some(0), &HelperChoice::Auto, false), Some(1));
    }

    /// The setting and the variable share one vocabulary; they differ only for no text and for text that is no word.
    #[test]
    fn the_setting_and_the_variable_share_their_words() {
        for word in ["auto", "Automatic", "off", "none", "NO", "0", "False", "same", " SAME "] {
            assert_eq!(HelperChoice::parse_variable(word), Some(HelperChoice::parse_setting(word)), "{word:?}");
        }
        assert_eq!(HelperChoice::parse_setting("none"), HelperChoice::Off);
        assert_eq!(HelperChoice::parse_setting("same"), HelperChoice::Same);
        // what differs: nothing at all, and text that is no word
        assert_eq!(HelperChoice::parse_setting(""), HelperChoice::Auto);
        assert_eq!(HelperChoice::parse_variable(""), None);
        assert_eq!(HelperChoice::parse_setting("4070"), HelperChoice::Auto);
        assert_eq!(HelperChoice::parse_variable("4070"), Some(HelperChoice::Named("4070".into())));
        // a card key means the same card in both
        let k = "vulkan:10de:2783:NVIDIA GeForce RTX 4070 SUPER#2";
        assert_eq!(HelperChoice::parse_variable(k), Some(HelperChoice::parse_setting(k)));
    }

    /// 10 storage buffers per shader stage is the line: 10 renders, 9 does not (the kernels bind that many, and
    /// opening a device compares the same figure).
    #[test]
    fn a_card_needs_ten_storage_buffers() {
        use wgpu::DeviceType::DiscreteGpu;
        for (storage, usable) in [(0, false), (8, false), (9, false), (10, true), (11, true), (u32::MAX, true)] {
            let e = entries_from(&[(info("Card", 1, 2, DiscreteGpu), storage, None)], None);
            assert_eq!(e[0].usable, usable, "{storage} storage buffers");
            assert_eq!(e[0].why_not.is_none(), usable, "{storage}");
            assert_eq!(too_few_storage_buffers(storage).is_none(), usable, "{storage}");
        }
        assert_eq!(MIN_STORAGE_BUFFERS, 10);
        assert_eq!(too_few_storage_buffers(9).as_deref(), Some("too few storage buffers per shader stage (9 < 10)"));
    }

    /// Automatic takes a dedicated card first, then any other that is not a virtual machine's adapter.
    #[test]
    fn automatic_never_helps_with_a_virtual_adapter() {
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu, VirtualGpu};
        let primary = (info("NVIDIA GeForce RTX 5070", 0x10de, 0x2f04, DiscreteGpu), 64, None);
        let vm = (info("Virtual Display", 0x1af4, 0x1050, VirtualGpu), 64, None);
        let igpu = (info("Intel(R) UHD Graphics 770", 0x8086, 0x4680, IntegratedGpu), 64, None);
        let only_virtual = entries_from(&[primary.clone(), vm.clone()], None);
        assert!(only_virtual[1].usable, "listed and usable, yet not a helper");
        assert_eq!(resolve_helper(&only_virtual, Some(0), &HelperChoice::Auto, false), None);
        // named outright, a virtual adapter still counts
        assert_eq!(resolve_helper(&only_virtual, Some(0), &HelperChoice::Named("virtual".into()), false), Some(1));
        let both = entries_from(&[primary, vm, igpu], None);
        assert_eq!(resolve_helper(&both, Some(0), &HelperChoice::Auto, false), Some(2), "the built-in GPU, not the virtual one");
    }

    #[test]
    fn helper_settings_and_variable_parse() {
        assert_eq!(HelperChoice::parse_setting(""), HelperChoice::Auto);
        assert_eq!(HelperChoice::parse_setting("off"), HelperChoice::Off);
        assert_eq!(HelperChoice::parse_setting("garbage"), HelperChoice::Auto, "unknown text is Automatic");
        let k = "dx12:10de:2783:NVIDIA GeForce RTX 4070 SUPER#1";
        assert_eq!(HelperChoice::parse_setting(k), HelperChoice::Card(AdapterKey::parse(k).unwrap()));
        assert_eq!(HelperChoice::parse_setting(k).setting(), k);
        assert_eq!(HelperChoice::Off.setting(), "off");
        assert_eq!(HelperChoice::Auto.setting(), "");
        assert_eq!(HelperChoice::parse_variable(" "), None);
        assert_eq!(HelperChoice::parse_variable("same"), Some(HelperChoice::Same));
        assert_eq!(HelperChoice::parse_variable("4070"), Some(HelperChoice::Named("4070".into())));
        assert_eq!(HelperChoice::parse_variable("OFF"), Some(HelperChoice::Off));
    }

    /// A listing made before the window's card was known, and re-marked by `State::set_screen`, is the listing
    /// `entries_from` makes with the card known: one rule, two paths, the same inputs.
    #[test]
    fn the_screen_is_marked_the_same_when_it_becomes_known_later() {
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu};
        let machines: Vec<Vec<(wgpu::AdapterInfo, u32, Option<u64>)>> = vec![
            two_cards(),
            vec![
                (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
                (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
                (info("AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu), 64, None),
                (on(wgpu::Backend::Vulkan, "AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu), 64, None),
            ],
        ];
        let screens = [
            screen_5070(),
            ScreenCard { vendor: 0x10de, device: 0x2684, name: "NVIDIA GeForce RTX 4090".into() },
            ScreenCard { vendor: 0x1002, device: 0x15e7, name: "AMD Radeon(TM) Graphics".into() },
            ScreenCard { vendor: 1, device: 2, name: "a card that is not listed".into() },
        ];
        for adapters in &machines {
            for screen in &screens {
                let mut state = State {
                    card: None,
                    helper: HelperChoice::Auto,
                    screen: None,
                    listed: Some(entries_from(adapters, None)),
                    told_missing: Vec::new(),
                };
                assert!(state.listed.iter().flatten().all(|e| !e.drives_screen), "no screen known: none marked");
                state.set_screen(screen.clone());
                assert_eq!(state.listed, Some(entries_from(adapters, Some(screen))), "{screen:?}");
                assert_eq!(state.screen.as_ref(), Some(screen));
            }
        }
    }

    /// The screen's card changing (a window moved to the other display) moves the mark; a built-in GPU's duplicate
    /// enumerations all carry it, identical discrete cards only the first.
    #[test]
    fn a_later_screen_card_moves_the_mark() {
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu};
        let adapters = [
            (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
            (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
            (info("AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu), 64, None),
            (on(wgpu::Backend::Vulkan, "AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu), 64, None),
        ];
        let marks = |s: &State| s.listed.iter().flatten().map(|e| e.drives_screen).collect::<Vec<_>>();
        let mut state =
            State { card: None, helper: HelperChoice::Auto, screen: None, listed: Some(entries_from(&adapters, None)), told_missing: Vec::new() };
        state.set_screen(ScreenCard { vendor: 0x10de, device: 0x2684, name: "NVIDIA GeForce RTX 4090".into() });
        assert_eq!(marks(&state), [true, false, false, false]);
        state.set_screen(ScreenCard { vendor: 0x1002, device: 0x15e7, name: "AMD Radeon(TM) Graphics".into() });
        assert_eq!(marks(&state), [false, false, true, true]);
        // without a listing yet only the card is kept, for the listing that comes
        let mut early = State { card: None, helper: HelperChoice::Auto, screen: None, listed: None, told_missing: Vec::new() };
        early.set_screen(screen_5070());
        assert!(early.listed.is_none() && early.screen == Some(screen_5070()));
    }

    /// Issue #1735: DX12 (or multiple backends) enumerating the same physical integrated GPU twice
    /// must not treat the second enumeration as a separate second card.
    #[test]
    fn duplicate_integrated_gpu_is_not_treated_as_a_second_card() {
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu};
        let mut vulkan = info("AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu);
        vulkan.backend = wgpu::Backend::Vulkan;
        let dup_igpu = [
            (info("AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu), 64, None),
            (info("AMD Radeon(TM) Graphics", 0x1002, 0x15e7, IntegratedGpu), 64, None),
            (vulkan, 64, None),
            (info("Microsoft Basic Render Driver", 0x1414, 0x8c, wgpu::DeviceType::Cpu), 64, None),
        ];
        let screen = ScreenCard { vendor: 0x1002, device: 0x15e7, name: "AMD Radeon(TM) Graphics".into() };
        let e = entries_from(&dup_igpu, Some(&screen));
        assert!(e[0].drives_screen && e[1].drives_screen && e[2].drives_screen, "all enumerations of the built-in screen GPU mark drives_screen");
        assert!(same_physical_builtin(&e[0], &e[1]) && same_physical_builtin(&e[0], &e[2]));
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Auto, false), None);
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Card(e[1].key.clone()), false), None);
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Named("Radeon".into()), false), None);
        assert_eq!(resolve_helper(&e, Some(0), &HelperChoice::Same, false), Some(0));

        // Identical discrete GPUs remain distinct cards.
        let dual_dgpu = [
            (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
            (info("NVIDIA GeForce RTX 4090", 0x10de, 0x2684, DiscreteGpu), 64, None),
        ];
        let d_screen = ScreenCard { vendor: 0x10de, device: 0x2684, name: "NVIDIA GeForce RTX 4090".into() };
        let de = entries_from(&dual_dgpu, Some(&d_screen));
        assert!(de[0].drives_screen && !de[1].drives_screen);
        assert!(!same_physical_builtin(&de[0], &de[1]));
        assert_eq!(resolve_helper(&de, Some(0), &HelperChoice::Auto, false), Some(1));
    }
}
