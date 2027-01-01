use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ControlKind {
    Encoder,
    Button,
    Key,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageGroup {
    #[default]
    Keys,
    Dials,
}

impl PageGroup {
    pub const ALL: [PageGroup; 2] = [PageGroup::Keys, PageGroup::Dials];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlDef {
    pub id: &'static str,
    pub kind: ControlKind,
    pub label: &'static str,
    pub group: PageGroup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceDef {
    pub id: &'static str,
    pub name: &'static str,
    pub controls: &'static [ControlDef],
}

const fn key(id: &'static str, label: &'static str) -> ControlDef {
    ControlDef { id, kind: ControlKind::Key, label, group: PageGroup::Keys }
}
const fn pad(id: &'static str, label: &'static str) -> ControlDef {
    ControlDef { id, kind: ControlKind::Button, label, group: PageGroup::Dials }
}
const fn ring(id: &'static str, label: &'static str) -> ControlDef {
    ControlDef { id, kind: ControlKind::Button, label, group: PageGroup::Keys }
}
const fn enc(id: &'static str, label: &'static str) -> ControlDef {
    ControlDef { id, kind: ControlKind::Encoder, label, group: PageGroup::Dials }
}

pub static MX_CREATIVE_CONSOLE: DeviceDef = DeviceDef {
    id: "mx-creative-console",
    name: "Logitech MX Creative Console",
    controls: &[
        key("key.1", "Key 1"),
        key("key.2", "Key 2"),
        key("key.3", "Key 3"),
        key("key.4", "Key 4"),
        key("key.5", "Key 5"),
        key("key.6", "Key 6"),
        key("key.7", "Key 7"),
        key("key.8", "Key 8"),
        key("key.9", "Key 9"),
        enc("dial", "Dial"),
        enc("roller", "Roller"),
        pad("pad.1", "Dialpad button 1"),
        pad("pad.2", "Dialpad button 2"),
        pad("pad.3", "Dialpad button 3"),
        pad("pad.4", "Dialpad button 4"),
        ring("ring.1", "Ring slot 1"),
        ring("ring.2", "Ring slot 2"),
        ring("ring.3", "Ring slot 3"),
        ring("ring.4", "Ring slot 4"),
        ring("ring.5", "Ring slot 5"),
        ring("ring.6", "Ring slot 6"),
        ring("ring.7", "Ring slot 7"),
        ring("ring.8", "Ring slot 8"),
    ],
};

pub static LOUPEDECK_PLUS: DeviceDef = DeviceDef { id: "loupedeck-plus", name: "Loupedeck+", controls: crate::loupedeck::CONTROLS };

pub fn devices() -> &'static [&'static DeviceDef] {
    static ALL: [&DeviceDef; 2] = [&MX_CREATIVE_CONSOLE, &LOUPEDECK_PLUS];
    &ALL
}

pub fn find_device(id: &str) -> Option<&'static DeviceDef> {
    devices().iter().copied().find(|d| d.id == id)
}

pub fn find_control(id: &str) -> Option<&'static ControlDef> {
    devices().iter().flat_map(|d| d.controls.iter()).find(|c| c.id == id)
}

pub fn group_of(id: &str) -> PageGroup {
    match find_control(id) {
        Some(c) => c.group,
        // a MIDI controller's knobs and faders page with the dials, its notes with the keys
        None if matches!(crate::midi::parse_id(id), Some(("cc" | "pb" | "nrpn", _, _))) => PageGroup::Dials,
        None if id.starts_with("dial") || id.starts_with("roller") || id.starts_with("enc") || id.starts_with("knob") => PageGroup::Dials,
        None => PageGroup::Keys,
    }
}

pub fn is_encoder(id: &str) -> bool {
    match find_control(id) {
        Some(c) => c.kind == ControlKind::Encoder,
        // a MIDI control's binding says what it does (a CC may be a button)
        None => group_of(id) == PageGroup::Dials && !id.starts_with("pad") && !crate::midi::is_midi(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loupedeck_plus_knobs_turn_and_its_buttons_press() {
        let d = find_device("loupedeck-plus").unwrap();
        assert!(is_encoder("ld.r33") && is_encoder("ld.r48") && !is_encoder("ld.b95"));
        assert_eq!(group_of("ld.b95"), PageGroup::Dials);
        let mut ids: Vec<_> = d.controls.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), d.controls.len(), "control ids are unique");
    }

    #[test]
    fn groups_and_encoders() {
        assert_eq!(group_of("key.4"), PageGroup::Keys);
        assert_eq!(group_of("dial"), PageGroup::Dials);
        assert_eq!(group_of("pad.2"), PageGroup::Dials);
        assert_eq!(group_of("knob.7"), PageGroup::Dials);
        assert_eq!(group_of("midi.note.36"), PageGroup::Keys);
        assert_eq!(group_of("midi.cc.1.16"), PageGroup::Dials);
        assert_eq!(group_of("midi.pb.1"), PageGroup::Dials);
        assert!(!is_encoder("midi.cc.1.16"), "a CC's binding says whether it turns or presses");
        assert!(is_encoder("dial") && is_encoder("roller") && is_encoder("knob.3"));
        assert!(!is_encoder("key.1") && !is_encoder("pad.1"));
    }

    #[test]
    fn nrpn_knobs_page_with_the_dials() {
        assert_eq!(group_of("midi.nrpn.1.258"), PageGroup::Dials);
        assert!(!is_encoder("midi.nrpn.1.258"), "what it does is its binding's to say");
    }
}
