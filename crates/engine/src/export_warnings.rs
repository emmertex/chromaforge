//! The `warnings` of an export's result: what a render left out without failing (a movie's size, a name cut to fit,
//! metadata a format could not hold). Every command that exports (the export itself, Edit In, Render to DNG, the web
//! gallery, a publish run) puts them in its result under one key, and every front end (the apps' notices, the command
//! line, MCP) reads them from it, through the two functions here, so none of them re-derives the shape.
//!
//! The shape: `warnings` is a list of texts, **present only when there is at least one** (a result with none has no
//! key). No consumer asks for an empty list: `docs/control-protocol.md` and the commands' own descriptions name the key
//! as optional (`warnings?`), and a reader treats a missing key and an empty list alike ([`warnings_of`]).

use serde_json::{Value, json};

/// The key an export result carries its warnings under.
pub const KEY: &str = "warnings";

/// Put `warnings` into `result`, under [`KEY`], when there are any (a result that is not an object is left as it is).
pub fn put_warnings(result: &mut Value, warnings: &[String]) {
    if let Some(o) = result.as_object_mut().filter(|_| !warnings.is_empty()) {
        o.insert(KEY.into(), json!(warnings));
    }
}

/// `result` with `warnings` put into it ([`put_warnings`]).
pub fn with_warnings(mut result: Value, warnings: &[String]) -> Value {
    put_warnings(&mut result, warnings);
    result
}

/// The warnings `result` carries, in order. A missing key, an empty list and a value that is not a list are no warnings;
/// an entry that is not text is kept as the JSON it is rather than dropped, so a producer that put one is seen.
pub fn warnings_of(result: &Value) -> Vec<String> {
    result.get(KEY).and_then(Value::as_array).into_iter().flatten().map(|w| w.as_str().map_or_else(|| w.to_string(), str::to_string)).collect()
}

/// The warnings of every result in `results` (the files of one export, the copies of one command), in order.
pub fn warnings_of_all<'a>(results: impl IntoIterator<Item = &'a Value>) -> Vec<String> {
    results.into_iter().flat_map(warnings_of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_are_put_in_and_read_out_with_no_key_when_there_are_none() {
        let some = vec!["a.jpg: left out".to_string(), "b.jpg: cut".to_string()];
        let r = with_warnings(json!({"path": "x"}), &some);
        assert_eq!(r["warnings"], json!(some));
        assert_eq!(warnings_of(&r), some);
        let none = with_warnings(json!({"path": "x"}), &[]);
        assert!(none.get(KEY).is_none(), "{none}");
        assert!(warnings_of(&none).is_empty());
        // an empty list a producer wrote is no warnings either
        assert!(warnings_of(&json!({"warnings": []})).is_empty());
        // not an object, not a list, not text
        let mut not_object = json!(null);
        put_warnings(&mut not_object, &some);
        assert_eq!(not_object, json!(null));
        assert!(warnings_of(&json!({"warnings": "one"})).is_empty());
        assert_eq!(warnings_of(&json!({"warnings": ["a", 3, {"code": "x"}]})), ["a", "3", r#"{"code":"x"}"#], "no entry is dropped");
        assert_eq!(warnings_of_all([&r, &none, &json!({"warnings": ["c"]})]), ["a.jpg: left out", "b.jpg: cut", "c"]);
    }
}
