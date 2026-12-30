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

/// What a person reads for command `id`'s error `message`: in a language other than English, "<what> failed: <message>",
/// so that an English reason says in their language what it is about. In English, and for a message that is already one
/// of the language's fixed translations, the message as it is. The engine's prefix naming the command is dropped from the
/// reason here, as a toast does for a message that stands alone. Replies to agents and scripts don't come through here.
pub(crate) fn with_lead_in(id: &str, message: String) -> String {
    let language = crate::i18n::language();
    if language == crate::i18n::Locale::En || crate::i18n::is_translation(language, &message) {
        return message;
    }
    let id = lcc_engine::canonical_id(id);
    let label = lcc_engine::command_specs()
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.label)
        .or_else(|| crate::menus::ui_commands().find(|c| c.0 == id).map(|c| c.1));
    let Some(label) = label else { return message };
    let what = crate::i18n::tr(label).trim_end_matches('…');
    crate::i18n::tr_format!("{what} failed: {e}", what = what, e = crate::state::plain_toast_text(message)).to_string()
}

/// `message` in the person's language, when the engine said it in a way that can be translated: a fixed message the
/// catalogs have, or one [`lcc_engine::said`] remembers the template and values of. `None` in English, for text that is
/// already a translation and for any other text. A refusal that names a command is looked up by its reason, and begins
/// with a capital as [`crate::state::plain_toast_text`] gives it.
pub(crate) fn translated(message: &str) -> Option<String> {
    let language = crate::i18n::language();
    if language == crate::i18n::Locale::En || crate::i18n::is_translation(language, message) {
        return None;
    }
    let refused = crate::state::refusal_reason(message);
    let reason = refused.unwrap_or(message);
    let translated = translated_said(reason, 0).or_else(|| crate::i18n::lookup(language, reason).map(str::to_string))?;
    // Georgian writes no capitals (its "uppercase" letters are a display style)
    if refused.is_none() || language == crate::i18n::Locale::Ka {
        return Some(translated);
    }
    let mut chars = translated.chars();
    Some(chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default())
}

/// [`translated`] where there is a translation, else `message` as it is: for an error put inside a longer text.
pub(crate) fn in_language(message: &str) -> String {
    translated(message).unwrap_or_else(|| message.to_string())
}

/// A remembered message with its template translated, and so any value that is itself such a message.
fn translated_said(text: &str, depth: u8) -> Option<String> {
    let said = lcc_engine::said::recall(text)?;
    let mut changed = false;
    let values: Vec<(&'static str, String)> = said
        .values
        .into_iter()
        .map(|(key, value)| {
            // a reason (`why`) may also be a fixed message; other values are names and numbers, never looked up
            let fixed = || crate::i18n::lookup(crate::i18n::language(), &value).filter(|_| key == "why").map(str::to_string);
            let inner = if depth < 2 { translated_said(&value, depth + 1).or_else(fixed) } else { None };
            changed |= inner.is_some();
            (key, inner.unwrap_or(value))
        })
        .collect();
    // (a template that only joins its values, "{name}: {why}", has no translation of its own)
    let template = crate::i18n::tr(said.template);
    changed |= template != lcc_brand::fill(said.template);
    changed.then(|| lcc_engine::activity::fill(template, &values))
}
