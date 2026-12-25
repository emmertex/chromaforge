//! Which monitor a window is on, and where Windows keeps that monitor's colour profiles:
//! [`monitor_of_window`] (cheap: asked every frame) and [`registry_entry`] (the `NNNN` of the monitor's
//! subkey under the display class, where the profile associations of this very monitor are). Entries left
//! over from monitors no longer connected are never looked for.
//! Sources: Win32 docs (MonitorFromWindow, GetMonitorInfoW, EnumDisplayDevicesW).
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

    #[cfg(not(windows))]
    #[test]
    fn nothing_is_answered_elsewhere() {
        assert_eq!(monitor_of_window(1), None);
        assert_eq!(registry_entry(1), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_monitor_that_does_not_exist_has_no_entry() {
        assert_eq!(registry_entry(0), None);
    }
}
