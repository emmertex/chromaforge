//! Plug-in publish-service boundary ([`PublishProvider`]).
//!
//! Hook protocol:
//! - `publish.upload`: `{service, item: {path, photo, title, caption, keywords, remoteId?}}` -> `{remoteId, url?}` (`item.path` lent for reading)
//! - `publish.delete`: `{service, remoteId}` -> any
//! - `publish.comments` (`comments: true`): `{service, remoteId}` -> `{comments: [{author, text, date?}]}`
//! - `publish.begin` (`batch: true`): `{service, counts: {new, update, remove}}` -> `{context?}` (passed to subsequent `upload`/`delete`/`end`)
//! - `publish.end` (`batch: true`): `{service, results: [{photo, remoteId?, removed?, error?}], cancelled, truncated?}` -> `{url?}`
//!
//! With [`PublishTarget`] set, requests also include `account: {id, name, settings}` and
//! `collection: {album, name, folder}`. Untrusted replies are bounded by `MAX_*` constants.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context::HostApi;
use crate::manager::Manager;
use crate::{Error, Result};

pub const MAX_COMMENTS: usize = 1000;
/// Max bytes per comment text/author (truncated at char boundary).
pub const MAX_COMMENT_BYTES: usize = 8 * 1024;
pub const MAX_REMOTE_ID_BYTES: usize = 1024;
pub const MAX_CONTEXT_BYTES: usize = 64 * 1024;
pub const MAX_URL_BYTES: usize = 2048;
/// Max photo results in `publish.end` (`truncated: true` past this).
pub const MAX_RUN_RESULTS: usize = 10_000;
const MAX_RESULT_ERROR_BYTES: usize = 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishItem {
    pub path: String,
    pub photo: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedRef {
    pub remote_id: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishTarget {
    pub account: Value,
    pub collection: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCounts {
    pub new: usize,
    pub update: usize,
    pub remove: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub photo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteComment {
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub text: String,
    /// ISO 8601.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
}

pub trait PublishProvider {
    fn service_id(&self) -> &str;
    fn label(&self) -> &str;
    fn upload(&mut self, host: &mut dyn HostApi, item: &PublishItem) -> Result<PublishedRef>;
    fn delete(&mut self, host: &mut dyn HostApi, remote_id: &str) -> Result<()>;
    fn has_comments(&self) -> bool {
        false
    }
    fn comments(&mut self, _host: &mut dyn HostApi, _remote_id: &str) -> Result<Vec<RemoteComment>> {
        Ok(Vec::new())
    }
    fn has_batch(&self) -> bool {
        false
    }
    /// A run begins; its answer is the run's context (`None`: none, or not a batch service).
    fn begin(&mut self, _host: &mut dyn HostApi, _counts: &RunCounts) -> Result<Option<Value>> {
        Ok(None)
    }
    /// A run ended; the answer is where the collection can be seen.
    fn end(&mut self, _host: &mut dyn HostApi, _results: &[RunResult], _cancelled: bool) -> Result<Option<String>> {
        Ok(None)
    }
}

/// `s` cut to at most `max` bytes at a character boundary, control characters but newlines dropped.
fn clean(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().filter(|c| !c.is_control() || *c == '\n') {
        if out.len().saturating_add(c.len_utf8()) > max {
            break;
        }
        out.push(c);
    }
    out
}

/// A `publish.comments` reply, checked: `{comments: [...]}` (or the bare array), capped.
pub fn parse_comments(v: &Value) -> Result<Vec<RemoteComment>> {
    let list = v.get("comments").unwrap_or(v);
    let list = list.as_array().ok_or_else(|| Error::Failed("publish.comments reply: expected {comments: [{author, text, date?}]}".into()))?;
    Ok(list
        .iter()
        .take(MAX_COMMENTS)
        .filter_map(|c| {
            let text = clean(c.get("text").and_then(Value::as_str)?, MAX_COMMENT_BYTES);
            let author = clean(c.get("author").and_then(Value::as_str).unwrap_or_default(), MAX_COMMENT_BYTES);
            let date = c.get("date").and_then(Value::as_str).map(|d| clean(d, 64)).filter(|d| !d.is_empty());
            (!text.trim().is_empty()).then_some(RemoteComment { author, text, date })
        })
        .collect())
}

/// A `publish.begin` reply, checked: `{context?}` (or null, nothing).
pub fn parse_begin(v: &Value) -> Result<Option<Value>> {
    let context = match v {
        Value::Null => return Ok(None),
        Value::Object(o) => o.get("context").cloned().filter(|c| !c.is_null()),
        _ => return Err(Error::Failed("publish.begin reply: expected {context?}".into())),
    };
    if let Some(c) = &context
        && serde_json::to_vec(c).map_or(usize::MAX, |b| b.len()) > MAX_CONTEXT_BYTES
    {
        return Err(Error::Failed(format!("publish.begin reply: `context` is over {} KiB", MAX_CONTEXT_BYTES / 1024)));
    }
    Ok(context)
}

/// A `publish.end` reply, checked: `{url?}` (or null, nothing).
pub fn parse_end(v: &Value) -> Result<Option<String>> {
    let url = match v {
        Value::Null => return Ok(None),
        Value::Object(o) => o.get("url"),
        _ => return Err(Error::Failed("publish.end reply: expected {url?}".into())),
    };
    match url {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(u)) if !u.trim().is_empty() && u.len() <= MAX_URL_BYTES && !u.chars().any(char::is_control) => Ok(Some(u.clone())),
        Some(_) => Err(Error::Failed(format!("publish.end reply: `url` must be 1-{MAX_URL_BYTES} bytes of text without control characters"))),
    }
}

/// A `publish.end` request's `results`, capped ([`MAX_RUN_RESULTS`]; true when some were left out).
fn capped_results(results: &[RunResult]) -> (Vec<RunResult>, bool) {
    let list = results
        .iter()
        .take(MAX_RUN_RESULTS)
        .map(|r| RunResult { error: r.error.as_deref().map(|e| clean(e, MAX_RESULT_ERROR_BYTES)), ..r.clone() })
        .collect();
    (list, results.len() > MAX_RUN_RESULTS)
}

/// A `publish.upload` reply, checked.
fn parse_published(v: Value) -> Result<PublishedRef> {
    let r: PublishedRef = serde_json::from_value(v).map_err(|e| Error::Failed(format!("publish.upload reply: {e}")))?;
    if r.remote_id.is_empty() || r.remote_id.len() > MAX_REMOTE_ID_BYTES || r.remote_id.chars().any(char::is_control) {
        return Err(Error::Failed(format!("publish.upload reply: `remoteId` must be 1-{MAX_REMOTE_ID_BYTES} bytes without control characters")));
    }
    Ok(r)
}

/// A plug-in's publish service.
pub struct PluginPublisher<'m> {
    manager: &'m mut Manager,
    plugin: String,
    service: crate::PublishDecl,
    target: Option<PublishTarget>,
    /// The run's context, from `publish.begin`.
    context: Option<Value>,
}

impl<'m> PluginPublisher<'m> {
    /// The service of plug-in `plugin`, if it is installed, enabled and provides one.
    pub fn new(manager: &'m mut Manager, plugin: &str) -> Result<PluginPublisher<'m>> {
        let p = manager.get(plugin).ok_or_else(|| Error::NotFound(plugin.into()))?;
        if !p.enabled {
            return Err(Error::Disabled(plugin.into()));
        }
        let service = p.plugin.manifest().publish.clone().ok_or_else(|| Error::Params(format!("plug-in {plugin} provides no publish service")))?;
        Ok(PluginPublisher { manager, plugin: plugin.into(), service, target: None, context: None })
    }

    /// Every request also names the user's service and the collection ([`PublishTarget`]).
    pub fn with_target(mut self, target: PublishTarget) -> Self {
        self.target = Some(target);
        self
    }

    /// Every upload, delete and end of the run carries `context` (what `publish.begin` answered;
    /// a run that opens a publisher per call hands it on with this).
    pub fn with_context(mut self, context: Option<Value>) -> Self {
        self.context = context;
        self
    }

    /// The run's context: what `publish.begin` answered.
    pub fn context(&self) -> Option<&Value> {
        self.context.as_ref()
    }

    fn request(&self, hook: &str) -> Value {
        let mut req = json!({"hook": hook, "service": self.service.id});
        if let Some(t) = &self.target {
            req["account"] = t.account.clone();
            req["collection"] = t.collection.clone();
        }
        if let Some(c) = &self.context
            && matches!(hook, "publish.upload" | "publish.delete" | "publish.end")
        {
            req["context"] = c.clone();
        }
        req
    }
}

impl PublishProvider for PluginPublisher<'_> {
    fn service_id(&self) -> &str {
        &self.service.id
    }
    fn label(&self) -> &str {
        &self.service.name
    }
    fn upload(&mut self, host: &mut dyn HostApi, item: &PublishItem) -> Result<PublishedRef> {
        let mut req = self.request("publish.upload");
        req["item"] = json!(item);
        let v = self.manager.invoke(&self.plugin, &req, host, &[PathBuf::from(&item.path)])?;
        parse_published(v)
    }
    fn delete(&mut self, host: &mut dyn HostApi, remote_id: &str) -> Result<()> {
        let mut req = self.request("publish.delete");
        req["remoteId"] = json!(remote_id);
        self.manager.invoke(&self.plugin, &req, host, &[]).map(|_: Value| ())
    }
    fn has_comments(&self) -> bool {
        self.service.comments
    }
    fn comments(&mut self, host: &mut dyn HostApi, remote_id: &str) -> Result<Vec<RemoteComment>> {
        if !self.service.comments {
            return Ok(Vec::new());
        }
        let mut req = self.request("publish.comments");
        req["remoteId"] = json!(remote_id);
        let v = self.manager.invoke(&self.plugin, &req, host, &[])?;
        parse_comments(&v)
    }
    fn has_batch(&self) -> bool {
        self.service.batch
    }
    fn begin(&mut self, host: &mut dyn HostApi, counts: &RunCounts) -> Result<Option<Value>> {
        self.context = None;
        if !self.service.batch {
            return Ok(None);
        }
        let mut req = self.request("publish.begin");
        req["counts"] = json!(counts);
        let v = self.manager.invoke(&self.plugin, &req, host, &[])?;
        self.context = parse_begin(&v)?;
        Ok(self.context.clone())
    }
    fn end(&mut self, host: &mut dyn HostApi, results: &[RunResult], cancelled: bool) -> Result<Option<String>> {
        if !self.service.batch {
            return Ok(None);
        }
        let mut req = self.request("publish.end");
        let (list, truncated) = capped_results(results);
        req["results"] = json!(list);
        req["cancelled"] = json!(cancelled);
        if truncated {
            req["truncated"] = json!(true);
        }
        let v = self.manager.invoke(&self.plugin, &req, host, &[])?;
        parse_end(&v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_comment_replies_are_checked_and_capped() {
        assert!(parse_comments(&json!("no")).is_err());
        assert!(parse_comments(&json!({"comments": 5})).is_err());
        let many: Vec<Value> = (0..MAX_COMMENTS + 50).map(|i| json!({"author": "a", "text": format!("c{i}")})).collect();
        assert_eq!(parse_comments(&json!({"comments": many})).unwrap().len(), MAX_COMMENTS);
        let long = "é".repeat(MAX_COMMENT_BYTES);
        let c =
            parse_comments(&json!([{"author": long, "text": format!("x\u{0}y{long}"), "date": 7}, {"text": "  "}, {"author": "no text"}])).unwrap();
        assert_eq!(c.len(), 1, "empty and missing texts are dropped");
        assert!(c[0].text.len() <= MAX_COMMENT_BYTES && c[0].author.len() <= MAX_COMMENT_BYTES);
        assert!(c[0].text.starts_with("xy"), "control characters dropped");
        assert_eq!(c[0].date, None, "a date that isn't text is dropped");
    }

    #[test]
    fn hostile_run_replies_are_checked() {
        assert_eq!(parse_begin(&Value::Null).unwrap(), None);
        assert_eq!(parse_begin(&json!({})).unwrap(), None);
        assert_eq!(parse_begin(&json!({"context": null})).unwrap(), None);
        assert_eq!(parse_begin(&json!({"context": {"album": 3}})).unwrap(), Some(json!({"album": 3})));
        assert!(parse_begin(&json!("ctx")).is_err());
        assert!(parse_begin(&json!([1])).is_err());
        assert!(parse_begin(&json!({"context": "x".repeat(MAX_CONTEXT_BYTES + 1)})).is_err(), "an oversized context is refused");

        assert_eq!(parse_end(&Value::Null).unwrap(), None);
        assert_eq!(parse_end(&json!({"url": "https://example.org/a"})).unwrap().as_deref(), Some("https://example.org/a"));
        assert_eq!(parse_end(&json!({"url": null})).unwrap(), None);
        for bad in [json!(7), json!({"url": 7}), json!({"url": ""}), json!({"url": "a\u{0}b"}), json!({"url": "u".repeat(MAX_URL_BYTES + 1)})] {
            assert!(parse_end(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn run_results_are_capped() {
        let r = RunResult { photo: "1".into(), error: Some(format!("é{}", "x".repeat(4 * MAX_RESULT_ERROR_BYTES))), ..RunResult::default() };
        let many = vec![r; MAX_RUN_RESULTS + 3];
        let (list, truncated) = capped_results(&many);
        assert!(truncated);
        assert_eq!(list.len(), MAX_RUN_RESULTS);
        assert!(list.iter().all(|r| r.error.as_ref().is_some_and(|e| e.len() <= MAX_RESULT_ERROR_BYTES)));
        let (few, truncated) = capped_results(&many[..2]);
        assert!(!truncated && few.len() == 2);
    }

    #[test]
    fn hostile_remote_ids_are_refused() {
        assert!(parse_published(json!({"remoteId": "r1"})).is_ok());
        for bad in [
            json!({"remoteId": ""}),
            json!({"remoteId": "a\u{0}b"}),
            json!({"remoteId": "x".repeat(MAX_REMOTE_ID_BYTES + 1)}),
            json!({"remoteId": 3}),
            json!(null),
        ] {
            assert!(parse_published(bad.clone()).is_err(), "{bad}");
        }
    }
}
