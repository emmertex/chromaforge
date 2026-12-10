//! MSI component key-file lookup via `MsiEnumClientsW` + `MsiGetComponentPathW` (enumerates all
//! products rather than `MsiLocateComponentW`, since distinct MSIs can share a component GUID).
//! Sources: Win32 docs (MsiEnumClientsW, MsiGetComponentPathW, INSTALLSTATE).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::fmt;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Invalid(String),
    System(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => f.write_str("Windows Installer is only on Windows"),
            Error::Invalid(s) => write!(f, "Windows Installer: {s}"),
            Error::System(s) => write!(f, "Windows Installer: {s}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub const MAX_PRODUCTS: u32 = 64;

pub fn component_paths(component: &str) -> Result<Vec<PathBuf>> {
    check_guid(component)?;
    #[cfg(windows)]
    {
        win::component_paths(component)
    }
    #[cfg(not(windows))]
    {
        Err(Error::Unsupported)
    }
}

fn check_guid(guid: &str) -> Result<()> {
    let inner = guid.strip_prefix('{').and_then(|g| g.strip_suffix('}'));
    let groups: Vec<&str> = inner.map(|g| g.split('-').collect()).unwrap_or_default();
    let lengths: Vec<usize> = groups.iter().map(|g| g.len()).collect();
    if lengths == [8, 4, 4, 4, 12] && groups.iter().all(|g| g.bytes().all(|b| b.is_ascii_hexdigit())) {
        Ok(())
    } else {
        Err(Error::Invalid(format!("{guid:?} is not a braced GUID")))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_braced_guid_is_asked_about() {
        for bad in [
            "",
            "{}",
            "8A1D3A39-F7C1-47B1-97AE-40C80BF82F4A",
            "{8A1D3A39-F7C1-47B1-97AE-40C80BF82F4}",
            "{8A1D3A39-F7C1-47B1-97AE-40C80BF82F4G}",
            "{8A1D3A39F7C147B197AE40C80BF82F4A}",
            "{8A1D3A39-F7C1-47B1-97AE-40C80BF82F4A}\0",
        ] {
            assert!(matches!(component_paths(bad), Err(Error::Invalid(_))), "{bad:?}");
        }
        assert_eq!(check_guid("{8a1d3a39-f7c1-47b1-97ae-40c80bf82f4a}"), Ok(()));
    }

    #[test]
    fn a_component_nothing_installed_is_not_found() {
        let r = component_paths("{0E5C4D1B-7A0F-4B8E-9C31-5D2E7F6A9B10}");
        if cfg!(windows) {
            assert_eq!(r, Ok(Vec::new()));
        } else {
            assert_eq!(r, Err(Error::Unsupported));
        }
    }

    #[test]
    fn an_installed_component_names_absolute_paths() {
        for path in component_paths("{8A1D3A39-F7C1-47B1-97AE-40C80BF82F4A}").unwrap_or_default() {
            assert!(path.is_absolute(), "{}", path.display());
        }
    }
}
