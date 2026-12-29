//! How often a catalog is backed up. Apart from `library` so that the web build, which has no
//! catalog folders, can still read and keep the app setting that holds one.

use serde::{Deserialize, Serialize};

/// When to back up (checked on exit, as Lightroom does).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupSchedule {
    Never,
    EveryExit,
    Daily,
    #[default]
    Weekly,
    Monthly,
}

impl BackupSchedule {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn interval_secs(self) -> Option<i64> {
        match self {
            BackupSchedule::Never => None,
            BackupSchedule::EveryExit => Some(0),
            BackupSchedule::Daily => Some(86_400),
            BackupSchedule::Weekly => Some(7 * 86_400),
            BackupSchedule::Monthly => Some(30 * 86_400),
        }
    }
}
