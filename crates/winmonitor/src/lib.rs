//! Which monitor a window is on, how Windows treats its colours, and where it keeps its colour profiles:
//! [`monitor_of_window`] (cheap: asked every frame), [`advanced_color`] and [`registry_entry`] (the `NNNN` of the monitor's
//! subkey under the display class, where the profile associations of this very monitor are). Entries left
//! over from monitors no longer connected are never looked for.
//! Sources: Win32 docs (MonitorFromWindow, GetMonitorInfoW, EnumDisplayDevicesW, QueryDisplayConfig,
//! DisplayConfigGetDeviceInfo).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

/// The monitor showing the largest part of the window with handle `window`, as a value to compare and to give
/// [`registry_entry`]. A minimised window counts where it was. `None` outside Windows.
pub fn monitor_of_window(window: isize) -> Option<u64> {
    #[cfg(windows)]
    {
        win::monitor_of_window(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// The registry entry (`0000`, `0001`, …) of the active display on `monitor`, or `None` when Windows can't say
/// (the monitor is gone, or this isn't Windows).
pub fn registry_entry(monitor: u64) -> Option<String> {
    #[cfg(windows)]
    {
        win::device_key(monitor).as_deref().and_then(entry_of_key)
    }
    #[cfg(not(windows))]
    {
        let _ = monitor;
        None
    }
}

/// Whether Windows converts the colours of what is shown on `monitor`, taking it as sRGB (or scRGB): the
/// monitor is in HDR or has automatic colour management on. `None` when Windows can't say, or this isn't
/// Windows. Takes a fraction of a millisecond or more: not for every frame.
///
/// Windows 11 24H2 and later name the mode in use. Before that only "advanced colour enabled" is read.
pub fn advanced_color(monitor: u64) -> Option<bool> {
    #[cfg(windows)]
    {
        win::color_mode(monitor).and_then(converts_in_mode)
    }
    #[cfg(not(windows))]
    {
        let _ = monitor;
        None
    }
}

/// Whether `monitor` is in HDR. `None` when Windows can't say, or this isn't Windows. Before Windows 11 24H2 this
/// is "advanced colour enabled", which automatic colour management sets too.
pub fn hdr(monitor: u64) -> Option<bool> {
    #[cfg(windows)]
    {
        win::color_mode(monitor).filter(|&mode| converts_in_mode(mode).is_some()).map(|mode| mode == HDR_MODE)
    }
    #[cfg(not(windows))]
    {
        let _ = monitor;
        None
    }
}

/// The device interface path of the monitor shown on `monitor` (`\\?\DISPLAY#…`), which names its registry entry
/// (where its EDID is). `None` when Windows can't say, or this isn't Windows.
pub fn device_path(monitor: u64) -> Option<String> {
    #[cfg(windows)]
    {
        win::device_path(monitor)
    }
    #[cfg(not(windows))]
    {
        let _ = monitor;
        None
    }
}

#[cfg(any(windows, test))]
const HDR_MODE: u32 = 2;

/// The `activeColorMode` of the 24H2 query: 0 SDR, 1 automatic colour management (wide colour), 2 HDR.
#[cfg(any(windows, test))]
fn converts_in_mode(mode: u32) -> Option<bool> {
    match mode {
        0 => Some(false),
        1 | 2 => Some(true),
        _ => None,
    }
}

/// The flags of the older query: only bit 1, "advanced colour enabled", counts. "Wide colour enforced" (bit 2)
/// can be set for a monitor in SDR.
#[cfg(any(windows, test))]
fn converts_by_flags(flags: u32) -> bool {
    flags & 0b10 != 0
}

/// The entry a display's device key names: its last part, four digits.
#[cfg(any(windows, test))]
fn entry_of_key(key: &str) -> Option<String> {
    let (_, entry) = key.rsplit_once('\\')?;
    (entry.len() == 4 && entry.bytes().all(|b| b.is_ascii_digit())).then(|| entry.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_is_the_last_part_of_the_device_key() {
        let key = r"\Registry\Machine\System\CurrentControlSet\Control\Class\{4d36e96e-e325-11ce-bfc1-08002be10318}\0004";
        assert_eq!(entry_of_key(key).as_deref(), Some("0004"));
        assert_eq!(entry_of_key(r"a\Properties"), None);
        assert_eq!(entry_of_key(r"a\00004"), None);
        assert_eq!(entry_of_key("0004"), None);
        assert_eq!(entry_of_key(""), None);
    }

    #[test]
    fn the_modes_of_the_24h2_query() {
        assert_eq!(converts_in_mode(0), Some(false), "SDR");
        assert_eq!(converts_in_mode(1), Some(true), "automatic colour management");
        assert_eq!(converts_in_mode(2), Some(true), "HDR");
        assert_eq!(converts_in_mode(3), None);
    }

    #[test]
    fn only_enabled_counts_in_the_older_query() {
        assert!(!converts_by_flags(0));
        assert!(!converts_by_flags(0b0001), "supported");
        assert!(!converts_by_flags(0b0101), "supported, wide colour enforced");
        assert!(converts_by_flags(0b0011), "supported, enabled");
    }

    #[cfg(not(windows))]
    #[test]
    fn nothing_is_answered_elsewhere() {
        assert_eq!(advanced_color(1), None);
        assert_eq!(hdr(1), None);
        assert_eq!(device_path(1), None);
        assert_eq!(monitor_of_window(1), None);
        assert_eq!(registry_entry(1), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_monitor_that_does_not_exist_has_no_entry() {
        assert_eq!(registry_entry(0), None);
        assert_eq!(advanced_color(0), None);
        assert_eq!(hdr(0), None);
        assert_eq!(device_path(0), None);
    }
}
