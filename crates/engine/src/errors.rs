//! What kind of error a command returned, for code that decides on it (#1046).
//!
//! A frontend that reacts to an error (offers a model download, says "cancelled" in its own words
//! instead of showing a failure) matches [`EngineError::kind`], never the message: messages are
//! for people, get reworded, and will be translated.

use serde_json::{Value, json};

use crate::EngineError;

/// A model a feature needs and the app downloads only when the person agrees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AiModel {
    /// The open MediaPipe face model, which finds faces and their landmarks (`faces.detect`, the face scan,
    /// Retouch; `ai.models.download {"id": "face"}`).
    FaceDetector,
    /// The open MediaPipe people model, which finds face and body skin (Retouch;
    /// `ai.models.download {"id": "people"}`).
    People,
    /// SAM 3, behind Object and Describe masks (`segment.model.download`).
    Sam3,
    /// SAM 2.1, behind Object masks when the user chose it (`ai.models.download {"id": "sam2"}`).
    Sam2,
    /// The open models behind Describe masks without SAM 3: the OWLv2 object finder and SAM 2.1
    /// (`ai.models.download {"id": "describe"}`, then `"sam2"`).
    Describe,
    /// The EoMT scene model, behind Landscape masks beyond sky, water and vegetation (mountains, architecture, ground)
    /// (`ai.models.download {"id": "scene"}`, then `ai.models.setSceneModel {"model": "eomt"}`).
    Scene,
    /// Depth Anything V2 Small, behind Depth Range masks (`ai.models.download {"id": "depth"}`).
    Depth,
    /// The CLIP image-text embedding model (`ml.models.download`, used by semantic search and AI Auto Orient).
    Clip,
    /// The 4-way orientation classifier head fitted on top of CLIP (`ml.orientation.fit`, used by AI Auto Orient).
    OrientationClassifier,
    /// Florence-2, which writes AI captions (`ml.captions.download`, used by `photo.aiCaption`).
    Captioner,
}

/// The kind of an [`EngineError`] (or of an error a frontend raised itself: [`ErrorKind::Other`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    UnknownCommand,
    Disabled,
    BadParams,
    Catalog,
    NotSaved,
    LibraryInUse,
    LightroomCatalog,
    /// The work was cancelled: not a failure.
    Cancelled,
    /// The feature needs this model, which is not installed (or still downloading).
    ModelMissing(AiModel),
    /// The job needs more than this computer can give it: see [`crate::refusal::Refusal`].
    ResourceLimit,
    /// The command asks before it goes on: nothing ran.
    NeedsConfirmation,
    /// An import began and did not come to its end; what it had done stays.
    ImportStopped,
    /// An import into Apple Photos failed; what Photos had added stays there.
    PhotosImportFailed,
    /// The catalog in memory was left half changed by an internal error and was not saved: see [`crate::torn`].
    LibraryTorn,
    Other,
}

impl AiModel {
    /// The model's name in an error reply (`errorData.model`). Part of the wire contract.
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::FaceDetector => "faceDetector",
            Self::People => "people",
            Self::Sam3 => "sam3",
            Self::Sam2 => "sam2",
            Self::Describe => "describe",
            Self::Scene => "scene",
            Self::Depth => "depth",
            Self::Clip => "clip",
            Self::OrientationClassifier => "orientationClassifier",
            Self::Captioner => "captioner",
        }
    }
}

impl ErrorKind {
    /// The kind's name on the wire (`errorKind`). Part of the wire contract.
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::UnknownCommand => "unknownCommand",
            Self::Disabled => "disabled",
            Self::BadParams => "badParams",
            Self::Catalog => "catalog",
            Self::NotSaved => "notSaved",
            Self::LibraryInUse => "libraryInUse",
            Self::LightroomCatalog => "lightroomCatalog",
            Self::Cancelled => "cancelled",
            Self::ModelMissing(_) => "modelMissing",
            Self::ResourceLimit => "resourceLimit",
            Self::NeedsConfirmation => "needsConfirmation",
            Self::ImportStopped => "importStopped",
            Self::PhotosImportFailed => "photosImportFailed",
            Self::LibraryTorn => "libraryTorn",
            Self::Other => "other",
        }
    }

    /// The `errorKind` a reply carries: only the kinds a caller acts on have one. Every other error reply is the
    /// message alone.
    pub fn sent_name(self) -> Option<&'static str> {
        matches!(
            self,
            Self::Cancelled
                | Self::ModelMissing(_)
                | Self::ResourceLimit
                | Self::NeedsConfirmation
                | Self::ImportStopped
                | Self::PhotosImportFailed
                | Self::LibraryTorn
        )
        .then(|| self.wire_name())
    }
}

/// Add a typed error's `errorKind` and `errorData` beside `error` in a JSON reply. The one place the two keys are
/// written: the control server, the MCP server and the command line all reply through it. A kind that isn't typed
/// ([`ErrorKind::sent_name`]) is `None` and leaves the reply as it was.
pub fn add_error_fields(reply: &mut Value, kind: Option<&str>, data: Option<&Value>) {
    let (Some(kind), Some(reply)) = (kind, reply.as_object_mut()) else { return };
    reply.insert("errorKind".into(), Value::from(kind));
    if let Some(data) = data {
        reply.insert("errorData".into(), data.clone());
    }
}

impl EngineError {
    /// The payload a reply carries as `errorData`; `None` for a kind without one.
    pub fn wire_data(&self) -> Option<Value> {
        match self {
            Self::ModelMissing { model, .. } => Some(json!({"model": model.wire_name()})),
            Self::ResourceLimit { refusal, .. } => serde_json::to_value(refusal).ok(),
            Self::NeedsConfirmation { question, .. } => question.wire(),
            Self::ImportStopped { report, .. } => Some((**report).clone()),
            Self::PhotosImportFailed { job, .. } => Some((**job).clone()),
            Self::LibraryTorn { state, .. } => Some(json!({"state": state.wire_name()})),
            _ => None,
        }
    }

    /// What kind of error this is: decide on this, not on the message.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::UnknownCommand(_) => ErrorKind::UnknownCommand,
            Self::Disabled(..) => ErrorKind::Disabled,
            Self::BadParams { .. } => ErrorKind::BadParams,
            Self::Catalog(_) => ErrorKind::Catalog,
            Self::NotSaved(_) => ErrorKind::NotSaved,
            Self::LibraryInUse(_) => ErrorKind::LibraryInUse,
            Self::LightroomCatalog { .. } => ErrorKind::LightroomCatalog,
            Self::Cancelled(_) => ErrorKind::Cancelled,
            Self::ModelMissing { model, .. } => ErrorKind::ModelMissing(*model),
            Self::ResourceLimit { .. } => ErrorKind::ResourceLimit,
            Self::NeedsConfirmation { .. } => ErrorKind::NeedsConfirmation,
            Self::ImportStopped { .. } => ErrorKind::ImportStopped,
            Self::PhotosImportFailed { .. } => ErrorKind::PhotosImportFailed,
            Self::LibraryTorn { .. } => ErrorKind::LibraryTorn,
            // (a full drive is a failed save, whatever it says: the kind of reply is the same)
            Self::DiskFull(_) => ErrorKind::NotSaved,
            Self::Other(_) => ErrorKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_does_not_depend_on_the_message() {
        let cancelled = EngineError::Cancelled("Lightroom-Import abgebrochen".into());
        assert_eq!(cancelled.kind(), ErrorKind::Cancelled);
        assert_eq!(cancelled.to_string(), "Lightroom-Import abgebrochen", "the message is shown as is");
        let missing = EngineError::ModelMissing { model: AiModel::Sam3, msg: "any wording".into() };
        assert_eq!(missing.kind(), ErrorKind::ModelMissing(AiModel::Sam3));
        assert_eq!(missing.to_string(), "any wording");
        // an `Other` whose text reads like a cancellation or a missing model is still `Other`
        assert_eq!(EngineError::Other("The SAM 3 model is not installed; cancelled".into()).kind(), ErrorKind::Other);
    }

    const MODELS: [AiModel; 10] = [
        AiModel::FaceDetector,
        AiModel::People,
        AiModel::Sam3,
        AiModel::Sam2,
        AiModel::Describe,
        AiModel::Scene,
        AiModel::Depth,
        AiModel::Clip,
        AiModel::OrientationClassifier,
        AiModel::Captioner,
    ];

    #[test]
    fn every_kind_and_model_has_its_own_wire_name_and_only_seven_kinds_are_sent() {
        let kinds = [
            ErrorKind::UnknownCommand,
            ErrorKind::Disabled,
            ErrorKind::BadParams,
            ErrorKind::Catalog,
            ErrorKind::NotSaved,
            ErrorKind::LibraryInUse,
            ErrorKind::LightroomCatalog,
            ErrorKind::Cancelled,
            ErrorKind::ModelMissing(AiModel::Sam3),
            ErrorKind::ResourceLimit,
            ErrorKind::NeedsConfirmation,
            ErrorKind::ImportStopped,
            ErrorKind::PhotosImportFailed,
            ErrorKind::LibraryTorn,
            ErrorKind::Other,
        ];
        let names: std::collections::BTreeSet<&str> = kinds.iter().map(|k| k.wire_name()).collect();
        assert_eq!(names.len(), kinds.len());
        let typed: Vec<&str> = kinds.iter().filter_map(|k| k.sent_name()).collect();
        assert_eq!(typed, ["cancelled", "modelMissing", "resourceLimit", "needsConfirmation", "importStopped", "photosImportFailed", "libraryTorn"]);
        let models: std::collections::BTreeSet<&str> = MODELS.iter().map(|m| m.wire_name()).collect();
        assert_eq!(models.len(), MODELS.len());
    }

    #[test]
    fn error_fields_are_added_beside_the_message_only_for_a_typed_kind() {
        let mut reply = json!({"ok": false, "error": "no"});
        add_error_fields(&mut reply, None, Some(&json!({"a": 1})));
        assert_eq!(reply, json!({"ok": false, "error": "no"}), "data without a kind is not sent");
        add_error_fields(&mut reply, Some("cancelled"), None);
        assert_eq!(reply, json!({"ok": false, "error": "no", "errorKind": "cancelled"}));
        add_error_fields(&mut reply, Some("modelMissing"), Some(&json!({"model": "sam3"})));
        assert_eq!(reply["errorData"], json!({"model": "sam3"}));
        let mut not_an_object = json!("text");
        add_error_fields(&mut not_an_object, Some("cancelled"), None);
        assert_eq!(not_an_object, json!("text"));
    }
}
