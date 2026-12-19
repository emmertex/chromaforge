//! The one place that picks the window backend for this OS.

#[cfg(target_os = "macos")]
pub type Backend = crate::mac::Mac;
#[cfg(target_os = "windows")]
pub type Backend = crate::windows::Windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub type Backend = crate::linux::Linux;
