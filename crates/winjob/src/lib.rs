//! Win32 job objects: [`Job`] kills added children on drop/process exit (`KILL_ON_JOB_CLOSE`),
//! while allowing grandchildren to break away (`SILENT_BREAKAWAY_OK`).
//! Sources: Win32 docs (CreateJobObjectW, SetInformationJobObject, AssignProcessToJobObject).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::fmt;
use std::process::Child;

#[derive(Debug)]
pub enum Error {
    Unsupported,
    System(&'static str, std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => f.write_str("job objects are only on Windows"),
            Error::System(what, e) => write!(f, "{what} failed: {e}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Job {
    #[cfg(windows)]
    inner: win::Job,
}

impl Job {
    pub fn new() -> Result<Job> {
        #[cfg(windows)]
        {
            Ok(Job { inner: win::Job::new()? })
        }
        #[cfg(not(windows))]
        {
            Err(Error::Unsupported)
        }
    }

    pub fn add(&self, child: &Child) -> Result<()> {
        #[cfg(windows)]
        {
            self.inner.add(child)
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            Err(Error::Unsupported)
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

#[cfg(test)]
mod tests;
