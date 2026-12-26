//! The Win32 calls, behind safe functions.

use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};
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

/// The monitor's GDI device name (`\\.\DISPLAY1`), with its terminating zero.
fn device_name(monitor: u64) -> Option<[u16; 32]> {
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
    info.szDevice.contains(&0).then_some(info.szDevice)
}

pub(crate) fn device_key(monitor: u64) -> Option<String> {
    let name = device_name(monitor)?;
    for index in 0..MAX_DISPLAYS {
        // SAFETY: DISPLAY_DEVICEW is plain integers and arrays, so all zeroes is a value of it.
        let mut display: DISPLAY_DEVICEW = unsafe { core::mem::zeroed() };
        display.cb = u32::try_from(size_of::<DISPLAY_DEVICEW>()).ok()?;
        // SAFETY: `name` holds a terminating zero (checked by `device_name`) and `display` is a DISPLAY_DEVICEW whose cb says
        // its size.
        if unsafe { EnumDisplayDevicesW(name.as_ptr(), index, &mut display, 0) } == 0 {
            return None;
        }
        if display.StateFlags & DISPLAY_DEVICE_ACTIVE != 0 {
            let end = display.DeviceKey.iter().position(|&c| c == 0).unwrap_or(display.DeviceKey.len());
            return display.DeviceKey.get(..end).map(String::from_utf16_lossy);
        }
    }
    None
}

/// `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO_2` (Windows 11 24H2), which windows-sys 0.61 lacks.
const GET_ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE = 15;

/// `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2` of wingdi.h (Windows SDK 10.0.26100).
#[repr(C)]
#[derive(Default)]
struct AdvancedColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    color_encoding: u32,
    bits_per_color_channel: u32,
    active_color_mode: u32,
}

/// The header of a `T`, about the adapter and source or target `id`.
fn header<T>(kind: DISPLAYCONFIG_DEVICE_INFO_TYPE, adapter: LUID, id: u32) -> Option<DISPLAYCONFIG_DEVICE_INFO_HEADER> {
    Some(DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: u32::try_from(size_of::<T>()).ok()?, adapterId: adapter, id })
}

/// The active paths from a source (a desktop area) to a target (a monitor).
fn active_paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    // the displays can change between the two calls: then ask again
    for _ in 0..3 {
        let (mut paths, mut modes) = (0u32, 0u32);
        // SAFETY: both arguments are valid places for one u32 each.
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) } != ERROR_SUCCESS {
            return None;
        }
        let mut path = vec![DISPLAYCONFIG_PATH_INFO::default(); usize::try_from(paths).ok()?];
        let mut mode = vec![DISPLAYCONFIG_MODE_INFO::default(); usize::try_from(modes).ok()?];
        // SAFETY: each array has as many elements as its count says, and no topology id is asked for.
        let result =
            unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut paths, path.as_mut_ptr(), &mut modes, mode.as_mut_ptr(), core::ptr::null_mut()) };
        if result == ERROR_SUCCESS {
            path.truncate(usize::try_from(paths).ok()?);
            return Some(path);
        }
        if result != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
    }
    None
}

/// Whether `path` starts at the desktop area with device name `name`.
fn is_source(path: &DISPLAYCONFIG_PATH_INFO, name: &[u16; 32]) -> bool {
    let source = &path.sourceInfo;
    let Some(header) = header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, source.adapterId, source.id) else {
        return false;
    };
    let mut request = DISPLAYCONFIG_SOURCE_DEVICE_NAME { header, ..Default::default() };
    // SAFETY: the header names the type and size of the struct it starts, which is all the call writes to.
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut request.header) } != 0 {
        return false;
    }
    let up_to_zero = |s: &[u16; 32]| s.iter().copied().take_while(|&c| c != 0).collect::<Vec<_>>();
    up_to_zero(&request.viewGdiDeviceName) == up_to_zero(name)
}

/// The 24H2 query's answer; `None` before 24H2.
fn mode_24h2(adapter: LUID, target: u32) -> Option<u32> {
    let mut info = AdvancedColorInfo2 { header: header::<AdvancedColorInfo2>(GET_ADVANCED_COLOR_INFO_2, adapter, target)?, ..Default::default() };
    // SAFETY: the header names the type and size of the struct it starts, which is all the call writes to.
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut info.header) } != 0 {
        return None;
    }
    Some(info.active_color_mode)
}

/// The older query's answer (Windows 10 1709 and later).
fn mode_before_24h2(adapter: LUID, target: u32) -> Option<u32> {
    let header = header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, adapter, target)?;
    let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO { header, ..Default::default() };
    // SAFETY: the header names the type and size of the struct it starts, which is all the call writes to.
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut info.header) } != 0 {
        return None;
    }
    // SAFETY: both members of the union are a u32 of flags.
    Some(if crate::converts_by_flags(unsafe { info.Anonymous.value }) { crate::HDR_MODE } else { 0 })
}

/// The adapter and target of the monitor shown on `monitor`.
fn target_of(monitor: u64) -> Option<(LUID, u32)> {
    let name = device_name(monitor)?;
    // of mirrored monitors the first answers for both
    let path = active_paths()?.into_iter().find(|p| is_source(p, &name))?;
    Some((path.targetInfo.adapterId, path.targetInfo.id))
}

pub(crate) fn device_path(monitor: u64) -> Option<String> {
    let (adapter, target) = target_of(monitor)?;
    let header = header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, adapter, target)?;
    let mut request = DISPLAYCONFIG_TARGET_DEVICE_NAME { header, ..Default::default() };
    // SAFETY: the header names the type and size of the struct it starts, which is all the call writes to.
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut request.header) } != 0 {
        return None;
    }
    let path = request.monitorDevicePath;
    let end = path.iter().position(|&c| c == 0)?;
    path.get(..end).map(String::from_utf16_lossy)
}

/// The `activeColorMode` of `monitor` (see [`crate::converts_in_mode`]).
pub(crate) fn color_mode(monitor: u64) -> Option<u32> {
    let (adapter, target) = target_of(monitor)?;
    mode_24h2(adapter, target).or_else(|| mode_before_24h2(adapter, target))
}
