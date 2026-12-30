//! The ICC profile of the screen (Windows).
//!
//! The window surface isn't colour-managed by Windows (only apps that ask, through ICM/WCS, get
//! colour matching), so while no monitor profile is chosen in Settings ▸ Display the previews are
//! shown through the display's default profile (`Services::screen_profile`). Read without `unsafe`
//! in our code, through the registry (`winreg`'s safe API), where Windows Color System keeps the
//! profile associations of each display device (monitor class `{4d36e96e-…}`):
//!
//! 1. **Per user** (when the device's `UsePerUserProfiles` is 1): `HKCU\Software\Microsoft\Windows
//!    NT\CurrentVersion\ICM\ProfileAssociations\Display\{class}\NNNN`, value `ICMProfile`.
//! 2. **System wide**: `HKLM\SYSTEM\CurrentControlSet\Control\Class\{class}\NNNN`, value `ICMProfile`.
//!
//! `ICMProfile` is a `REG_MULTI_SZ` of file names in the system colour directory
//! (`%SystemRoot%\System32\spool\drivers\color`); the default profile is the last one.
//!
//! While that monitor is in HDR or has automatic colour management on, no profile is read and the display is
//! sRGB: Windows then takes the window's colours as sRGB (scRGB for an HDR surface) and converts them for the
//! monitor itself, so a profile applied here would be applied a second time.
//!
//! `NNNN` is the entry of the monitor showing the window (`lcc_winmonitor`, which holds the `unsafe`
//! calls). Only that entry is read: a monitor without a profile is sRGB, never another's profile.
//! A profile file is read again when its name, size or time changes.
//!
//! Sources: Microsoft's Windows Color System documentation (profile associations, per-user
//! profiles, the colour directory; "ICC profile behavior with Advanced Color"); own design.

#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::time::SystemTime;

#[cfg(windows)]
use crate::screen_icc::read_icc_file;

/// One display device's associations.
#[derive(Clone, Debug, Default, PartialEq)]
struct Device {
    /// Whether the user chose "use my settings for this device".
    per_user: bool,
    user_profiles: Vec<String>,
    system_profiles: Vec<String>,
}

/// What tells a profile file apart from the one read before: its path, size and time.
#[cfg(windows)]
type Stamp = (PathBuf, u64, Option<SystemTime>);

/// The reader, kept across calls so a profile file is read only when it changes.
#[cfg(windows)]
pub struct ScreenProfile {
    window: isize,
    read: Option<Stamp>,
    last: Option<Vec<u8>>,
}

#[cfg(windows)]
impl ScreenProfile {
    /// For the window with handle `window`.
    pub fn new(window: isize) -> Self {
        Self { window, read: None, last: None }
    }

    /// The default profile of the monitor showing the window, or `None` (then previews are sRGB): it has none, or
    /// Windows converts its colours. While Windows can't say which monitor that is, the answer before stands.
    pub fn icc(&mut self) -> Option<Vec<u8>> {
        let Some(monitor) = lcc_winmonitor::monitor_of_window(self.window) else {
            return self.last.clone();
        };
        let entry = || lcc_winmonitor::registry_entry(monitor);
        let Some(name) = profile_for(lcc_winmonitor::advanced_color(monitor), entry, registry::device) else {
            return self.last.clone();
        };
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let dir = std::path::Path::new(&root).join("System32").join("spool").join("drivers").join("color");
        let path = name.and_then(|name| profile_path(&dir, &name));
        let stamp = path.and_then(|p| {
            let meta = std::fs::metadata(&p).ok()?;
            Some((p, meta.len(), meta.modified().ok()))
        });
        if stamp != self.read || (stamp.is_some() && self.last.is_none()) {
            self.last = stamp.as_ref().and_then(|(p, ..)| read_icc_file(p));
            self.read = stamp;
        }
        self.last.clone()
    }
}

#[cfg(windows)]
mod registry {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    use super::Device;

    const CLASS: &str = "{4d36e96e-e325-11ce-bfc1-08002be10318}";

    /// The associations of the display with entry `key`: empty lists where there are none.
    pub(super) fn device(key: &str) -> Device {
        let system = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(format!("SYSTEM\\CurrentControlSet\\Control\\Class\\{CLASS}\\{key}")).ok();
        let user = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(format!("Software\\Microsoft\\Windows NT\\CurrentVersion\\ICM\\ProfileAssociations\\Display\\{CLASS}\\{key}"))
            .ok();
        Device {
            per_user: user.as_ref().and_then(|u| u.get_value::<u32, _>("UsePerUserProfiles").ok()) == Some(1),
            user_profiles: user.as_ref().and_then(|u| u.get_value::<Vec<String>, _>("ICMProfile").ok()).unwrap_or_default(),
            system_profiles: system.as_ref().and_then(|s| s.get_value::<Vec<String>, _>("ICMProfile").ok()).unwrap_or_default(),
        }
    }
}

/// The default profile of a device: the last entry of the list that applies to it.
fn default_profile(device: &Device) -> Option<&str> {
    let list = if device.per_user { &device.user_profiles } else { &device.system_profiles };
    list.iter().rev().map(|s| s.trim()).find(|s| !s.is_empty())
}

/// The default profile of the display with entry `entry`, whose associations `device` reads. No other entry
/// is asked for.
fn profile_of(entry: &str, device: impl FnOnce(&str) -> Device) -> Option<String> {
    default_profile(&device(entry)).map(str::to_owned)
}

/// The profile to use for a monitor: `advanced` says whether Windows converts its colours (`None`: it can't
/// say, and the profile is used). The outer `None`: not known, the answer before stands. The inner one: sRGB.
fn profile_for(advanced: Option<bool>, entry: impl FnOnce() -> Option<String>, device: impl FnOnce(&str) -> Device) -> Option<Option<String>> {
    if advanced == Some(true) {
        return Some(None);
    }
    Some(profile_of(&entry()?, device))
}

/// `monitor` as `Services::screen_monitor` answers it: another value while Windows converts its colours, so a
/// switch of HDR or automatic colour management is followed like a move to another monitor.
pub fn screen_id(monitor: u64, advanced: Option<bool>) -> u64 {
    // a monitor handle is a sign-extended 32-bit value: flipping bit 62 gives one that no handle has
    if advanced == Some(true) { monitor ^ (1 << 62) } else { monitor }
}

/// Where a profile named in the registry lives: a bare file name in the colour directory, or an
/// absolute path as some calibration tools write. Names that would climb out of the directory are
/// refused.
fn profile_path(color_dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    let windows_absolute = name.get(1..3) == Some(":\\") || name.starts_with("\\\\");
    if windows_absolute || std::path::Path::new(name).is_absolute() {
        return Some(std::path::PathBuf::from(name));
    }
    if name.is_empty() || name.contains(['\\', '/']) || name == "." || name == ".." {
        return None;
    }
    Some(color_dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn dev(per_user: bool, user: &[&str], system: &[&str]) -> Device {
        Device {
            per_user,
            user_profiles: user.iter().map(|s| s.to_string()).collect(),
            system_profiles: system.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn default_is_the_last_of_the_list_that_applies() {
        // for the whole PC
        assert_eq!(default_profile(&dev(false, &["u.icm"], &["a.icm", "b.icc"])), Some("b.icc"));
        // per user ("Use my settings for this device")
        assert_eq!(default_profile(&dev(true, &["u1.icm", "u2.icm"], &["a.icm"])), Some("u2.icm"));
        assert_eq!(default_profile(&dev(true, &[], &["a.icm"])), None, "per-user with no profile is sRGB");
        assert_eq!(default_profile(&dev(false, &[], &["a.icm", " "])), Some("a.icm"));
    }

    /// Only the monitor's own entry is read: a leftover one with a profile, and a lower number, doesn't count.
    #[test]
    fn only_the_monitors_own_entry_is_read() {
        let entries = |key: &str| match key {
            "0000" => dev(true, &["leftover.icm"], &[]),
            "0003" => dev(true, &["own.icm"], &["pc.icm"]),
            "0004" => dev(false, &["user.icm"], &["pc.icm"]),
            _ => Device::default(),
        };
        for (entry, want) in [("0003", Some("own.icm")), ("0004", Some("pc.icm")), ("0005", None)] {
            let mut asked = Vec::new();
            let got = profile_of(entry, |key| {
                asked.push(key.to_owned());
                entries(key)
            });
            assert_eq!(got.as_deref(), want, "{entry}");
            assert_eq!(asked, [entry]);
        }
    }

    /// In HDR and with automatic colour management the display is sRGB, whatever profile it has.
    #[test]
    fn no_profile_while_windows_converts_the_colours() {
        let device = |_: &str| dev(true, &["own.icm"], &[]);
        let entry = || Some("0003".to_owned());
        assert_eq!(profile_for(Some(true), entry, device), Some(None));
        assert_eq!(profile_for(Some(false), entry, device), Some(Some("own.icm".to_owned())));
        assert_eq!(profile_for(None, entry, device), Some(Some("own.icm".to_owned())), "no answer: the profile");
        assert_eq!(profile_for(Some(true), || None, device), Some(None));
        assert_eq!(profile_for(Some(false), || None, device), None, "no entry: the answer before stands");
    }

    #[test]
    fn a_change_of_mode_counts_as_another_screen() {
        for monitor in [1, 0x0001_0001, 0xffff_ffff_8001_0001] {
            assert_eq!(screen_id(monitor, Some(false)), monitor);
            assert_eq!(screen_id(monitor, None), monitor);
            assert_ne!(screen_id(monitor, Some(true)), monitor);
        }
        assert_ne!(screen_id(1, Some(true)), screen_id(2, Some(true)));
    }

    #[test]
    fn profile_paths() {
        let dir = Path::new("color");
        assert_eq!(profile_path(dir, "display.icm"), Some(PathBuf::from("color").join("display.icm")));
        assert_eq!(profile_path(dir, "C:\\Profiles\\cal.icc"), Some(PathBuf::from("C:\\Profiles\\cal.icc")));
        assert_eq!(profile_path(dir, "..\\..\\x.icc"), None);
        assert_eq!(profile_path(dir, "../x.icc"), None);
        assert_eq!(profile_path(dir, ".."), None);
        assert_eq!(profile_path(dir, ""), None);
    }
}
