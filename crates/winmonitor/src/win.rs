//! The three Win32 calls, behind safe functions.

use windows_sys::Win32::Graphics::Gdi::{
    DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
    MonitorFromWindow,
};

/// At most this many displays of one adapter output are looked at (mirrored monitors).
const MAX_DISPLAYS: u32 = 16;

pub(crate) fn monitor_of_window(window: isize) -> Option<u64> {
    // SAFETY: MonitorFromWindow takes the handle as a value and dereferences nothing; an invalid handle gets the
    // nearest monitor or null.
    let monitor = unsafe { MonitorFromWindow(window as *mut core::ffi::c_void, MONITOR_DEFAULTTONEAREST) };
    (!monitor.is_null()).then_some(monitor as usize as u64)
}

pub(crate) fn device_key(monitor: u64) -> Option<String> {
    let monitor = monitor as usize as HMONITOR;
    // SAFETY: MONITORINFOEXW is plain integers and arrays, so all zeroes is a value of it.
    let mut info: MONITORINFOEXW = unsafe { core::mem::zeroed() };
    info.monitorInfo.cbSize = u32::try_from(size_of::<MONITORINFOEXW>()).ok()?;
    // SAFETY: `info` is a MONITORINFOEXW whose cbSize says so, which is what lets the call fill the device name
    // behind the MONITORINFO; a monitor handle that is gone or null makes it return zero.
    if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) } == 0 {
        return None;
    }
    // the name is used as a C string below
    if !info.szDevice.contains(&0) {
        return None;
    }
    for index in 0..MAX_DISPLAYS {
        // SAFETY: DISPLAY_DEVICEW is plain integers and arrays, so all zeroes is a value of it.
        let mut display: DISPLAY_DEVICEW = unsafe { core::mem::zeroed() };
        display.cb = u32::try_from(size_of::<DISPLAY_DEVICEW>()).ok()?;
        // SAFETY: `szDevice` holds a terminating zero (checked above) and `display` is a DISPLAY_DEVICEW whose cb says
        // its size.
        if unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), index, &mut display, 0) } == 0 {
            return None;
        }
        if display.StateFlags & DISPLAY_DEVICE_ACTIVE != 0 {
            let end = display.DeviceKey.iter().position(|&c| c == 0).unwrap_or(display.DeviceKey.len());
            return display.DeviceKey.get(..end).map(String::from_utf16_lossy);
        }
    }
    None
}
