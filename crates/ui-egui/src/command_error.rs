use lcc_engine::{EngineError, ErrorKind};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandError {
    pub message: String,
    pub kind: ErrorKind,
    /// The engine's payload for the kind ([`EngineError::wire_data`]), for a reply to carry.
    pub data: Option<Value>,
}

impl CommandError {
    pub fn new(message: impl Into<String>, kind: ErrorKind) -> Self {
        Self { message: message.into(), kind, data: None }
    }

    /// The reply an agent or a script gets: the message, and for a typed kind its `errorKind` and `errorData`.
    pub fn reply(&self) -> Value {
        let mut reply = serde_json::json!({"ok": false, "error": self.message});
        lcc_engine::add_error_fields(&mut reply, self.kind.sent_name(), self.data.as_ref());
        reply
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for CommandError {
    fn from(message: String) -> Self {
        Self::new(message, ErrorKind::Other)
    }
}

impl From<&str> for CommandError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<EngineError> for CommandError {
    fn from(e: EngineError) -> Self {
        Self { kind: e.kind(), message: e.to_string(), data: e.wire_data() }
    }
}

impl From<CommandError> for String {
    fn from(e: CommandError) -> Self {
        e.message
    }
}
