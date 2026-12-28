//! What a job that was refused for its size tells the caller, as data.
//!
//! [`crate::EngineError::ResourceLimit`] carries a [`Refusal`]; a frontend shows its figures, and an agent or script
//! reads them from `errorData` without parsing the message. Every list here is closed: a new reason is a new variant.

use serde::{Deserialize, Serialize};

/// Why the job was given `granted` bytes and no more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Basis {
    PoolShare,
    PoolReducedByPressure,
    CgroupHeadroom,
    FreeMemoryVeto,
    MinimumGrant,
    AssumedTotal,
    Override,
    /// A job stopped part way: `needed` is what it held.
    PressureStop,
}

/// What holds the memory the job didn't get.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Holder {
    Render { bytes: u64 },
    CacheBudget { bytes: u64 },
    Pressure,
}

/// What the person or agent can do about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Advice {
    FewerPhotos,
    SmallerOutput,
    UseDisk {
        scratch_bytes: u64,
        free_bytes: u64,
    },
    /// The disk was asked for and would do, with this much free (the scratch files and the spare).
    FreeDiskSpace {
        needed_bytes: u64,
        free_bytes: u64,
    },
    RaiseOverride,
    /// The caches are set to keep so much that little is left for a job.
    SmallerCache,
    /// Only when pressure or running short of free memory is the reason.
    CloseOtherApps,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    /// Bytes.
    pub needed: u64,
    /// Bytes.
    pub granted: u64,
    pub basis: Basis,
    /// `None`: nothing in particular holds it.
    pub holder: Option<Holder>,
    pub advice: Vec<Advice>,
}

impl Refusal {
    /// The scratch space the job needs, where the refusal offers to keep its renders on disk instead.
    pub fn disk_offer(&self) -> Option<u64> {
        self.advice.iter().find_map(|a| match a {
            Advice::UseDisk { scratch_bytes, .. } => Some(*scratch_bytes),
            _ => None,
        })
    }
}

/// A command that only fails, with the kind asked for, so each frontend's tests can follow a typed error from the
/// engine to its reply. Not in the command list, and not in a build without tests.
#[cfg(any(test, feature = "test-support"))]
pub const TEST_COMMAND: &str = "test.typedError";

/// The error [`TEST_COMMAND`] returns for `{"kind": …}`.
#[cfg(any(test, feature = "test-support"))]
pub fn test_error(params: &serde_json::Value) -> crate::EngineError {
    use crate::EngineError;
    let msg = |m: &str| m.to_string();
    match params.get("kind").and_then(serde_json::Value::as_str) {
        Some("resourceLimit") => EngineError::ResourceLimit {
            refusal: Refusal {
                needed: 3_000,
                granted: 2_000,
                basis: Basis::PoolShare,
                holder: Some(Holder::Render { bytes: 500 }),
                advice: vec![Advice::FewerPhotos, Advice::UseDisk { scratch_bytes: 10, free_bytes: 20 }],
            },
            msg: msg("too large for this computer"),
        },
        Some("needsConfirmation") => EngineError::NeedsConfirmation {
            question: crate::import_question::Question::Print(lcc_print::review::Review {
                destination: lcc_print::job::Destination::Printer,
                photos: 120,
                pages: 120,
                sheets: 120,
                paper_area_mm2: 7_484_400,
                whole_library: false,
                reduced: 0,
                triggers: vec![lcc_print::review::Trigger::Sheets, lcc_print::review::Trigger::Photos],
            }),
            msg: msg("confirm this print"),
        },
        Some("modelMissing") => EngineError::ModelMissing { model: crate::AiModel::Sam3, msg: msg("no model") },
        Some("cancelled") => EngineError::Cancelled(msg("stopped")),
        _ => EngineError::BadParams { cmd: TEST_COMMAND.into(), msg: msg("unknown kind") },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineError, ErrorKind, Session};
    use serde_json::json;

    fn refused(kind: &str) -> EngineError {
        Session::new().execute(TEST_COMMAND, &json!({"kind": kind})).unwrap_err()
    }

    #[test]
    fn a_refusal_is_sent_as_these_fields() {
        let e = refused("resourceLimit");
        assert_eq!(e.kind(), ErrorKind::ResourceLimit);
        assert_eq!(e.to_string(), "too large for this computer");
        let data = e.wire_data().unwrap();
        assert_eq!(
            data,
            json!({"needed": 3000, "granted": 2000, "basis": "poolShare", "holder": {"kind": "render", "bytes": 500},
                "advice": [{"kind": "fewerPhotos"}, {"kind": "useDisk", "scratchBytes": 10, "freeBytes": 20}]})
        );
        let back: Refusal = serde_json::from_value(data).unwrap();
        assert_eq!(back.holder, Some(Holder::Render { bytes: 500 }));
    }

    #[test]
    fn a_review_is_sent_as_these_fields_and_counts_as_not_run() {
        let e = refused("needsConfirmation");
        assert_eq!(e.kind(), ErrorKind::NeedsConfirmation);
        assert_eq!(
            e.wire_data().unwrap(),
            json!({"destination": "printer", "photos": 120, "pages": 120, "sheets": 120, "paperAreaMm2": 7_484_400,
                "wholeLibrary": false, "reduced": 0, "triggers": ["sheets", "photos"]})
        );
        assert_eq!(crate::diag_outcome(&e), lcc_diag::Outcome::Cancelled);
        assert_eq!(crate::diag_outcome(&refused("resourceLimit")), lcc_diag::Outcome::Failed);
    }

    #[test]
    fn a_missing_model_is_named_and_the_others_carry_nothing() {
        assert_eq!(refused("modelMissing").wire_data(), Some(json!({"model": "sam3"})));
        assert_eq!(refused("cancelled").wire_data(), None);
        assert_eq!(refused("nonsense").kind(), ErrorKind::BadParams);
        assert_eq!(refused("nonsense").wire_data(), None);
    }

    #[test]
    fn the_test_command_is_not_listed() {
        assert!(!Session::new().commands().iter().any(|c| c.id == TEST_COMMAND));
    }
}
