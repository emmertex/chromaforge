//! Where MCP tool calls end up: a control-channel method call.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use lcc_engine::{EngineError, control_auth};
use serde_json::{Value, json};

/// Reply payloads include base64-encoded previews and screenshots, unlike the small requests.
const MAX_REPLY: usize = 64 * 1024 * 1024;

/// [`BackendError::kind`] of a request [`Remote`] did not send, being longer than the app accepts
/// ([`control_auth::MAX_REQUEST_LINE`]). `data` holds `bytes` and `limit`.
pub const REQUEST_TOO_LARGE: &str = "requestTooLarge";

/// Something that answers control-channel methods (`engine.execute`, `engine.commands`,
/// `ui.render`, `ui.screenshot`, `ui.key`, …). See `docs/control-protocol.md`.
pub trait Backend {
    /// Call one method. `Ok` carries the `result`, `Err` the error message.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String>;
    /// [`Backend::call`], keeping a typed error's kind and figures for a reply to carry. The default has
    /// neither: a backend that can name them overrides this and has `call` delegate to it.
    fn call_typed(&mut self, method: &str, params: Value) -> Result<Value, BackendError> {
        self.call(method, params).map_err(BackendError::from)
    }
    /// Things that happened on the way that the user must be told (an AI model that was refused), for a shell to print.
    /// A backend with a window shows its own.
    fn take_warnings(&mut self) -> Vec<String> {
        Vec::new()
    }
    /// True when a real UI is attached (`ui.inspect`, `ui.clickWidget`, `ui.pointer` … work).
    /// (A backend with none is the in-process headless one, which applies the `export` tool's default size itself: the tool
    /// sends it only to a backend with a window, whose own `app.export` writes full size.)
    fn has_ui(&self) -> bool;
    /// Short human description ("headless", "remote 127.0.0.1:7980").
    fn describe(&self) -> String;
    /// Progress/cancellation for the next headless batch export. Other backends ignore it.
    fn set_progress(&mut self, _hook: Option<ProgressHook>) {}
}

/// Why a call failed.
#[derive(Clone, Debug, PartialEq)]
pub struct BackendError {
    pub message: String,
    /// The reply's `errorKind`, one of the engine's typed kinds ([`lcc_engine::ErrorKind::sent_name`]), or
    /// [`REQUEST_TOO_LARGE`], which [`Remote`] raises itself; `None` for an error that is only its message.
    pub kind: Option<String>,
    /// The reply's `errorData`.
    pub data: Option<Value>,
}

impl From<String> for BackendError {
    fn from(message: String) -> Self {
        Self { message, kind: None, data: None }
    }
}

impl From<&str> for BackendError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<EngineError> for BackendError {
    fn from(e: EngineError) -> Self {
        Self { kind: e.kind().sent_name().map(str::to_string), data: e.wire_data(), message: e.to_string() }
    }
}

impl From<BackendError> for String {
    fn from(e: BackendError) -> Self {
        e.message
    }
}

/// `(completed photos, total photos, next filename)`; false stops before the next photo.
pub type ProgressHook = Box<dyn FnMut(usize, usize, &str) -> bool + Send>;

/// A running desktop app, reached through its loopback control port.
pub struct Remote {
    addr: String,
    conn: Option<(BufReader<TcpStream>, TcpStream)>,
    next_id: u64,
    /// Sent first on every connection ([`control_auth`]). `None`: look it up at each connection
    /// ([`control_auth::client_token`]); `Some(None)`: send none.
    token: Option<Option<String>>,
}

/// The id of the `auth` request that opens each connection (requests count from 1).
const AUTH_ID: u64 = 0;

impl Remote {
    /// Connect to `addr` (e.g. `127.0.0.1:7980`), failing fast when nothing is listening or the
    /// app refuses the token. The token is `$<PREFIX>_CONTROL_TOKEN`, else the one the app wrote
    /// for that port ([`control_auth::client_token`]).
    pub fn connect(addr: &str) -> std::io::Result<Self> {
        let mut r = Self::lazy(addr);
        r.reconnect()?;
        Ok(r)
    }

    /// A remote that connects on first use (the app may start after the MCP server). The token
    /// is looked up again at each connection, so an app started later is found with its own.
    pub fn lazy(addr: &str) -> Self {
        Self { addr: addr.to_string(), conn: None, next_id: 1, token: None }
    }

    /// Use this token instead of looking one up (`None`: send none).
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = Some(token);
        self.conn = None;
        self.next_id = 1;
        self
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    fn reconnect(&mut self) -> std::io::Result<()> {
        self.conn = None;
        let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, format!("cannot resolve {}", self.addr));
        for sa in self.addr.to_socket_addrs()? {
            match TcpStream::connect_timeout(&sa, Duration::from_millis(800)) {
                Ok(s) => {
                    s.set_nodelay(true).ok();
                    // The app answers within 60 s (its own timeout); leave headroom.
                    s.set_read_timeout(Some(Duration::from_secs(90))).ok();
                    let read = s.try_clone()?;
                    let mut conn = (BufReader::new(read), s);
                    self.authenticate(&mut conn)?;
                    self.conn = Some(conn);
                    return Ok(());
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Open a fresh connection with the `auth` request. A refused token, or a token source that
    /// can't be used (a malformed `<PREFIX>_CONTROL_TOKEN` or token file), is a `PermissionDenied`
    /// error carrying the reason; without a token nothing is sent (the first request then
    /// gets the app's "authentication required" reply).
    fn authenticate(&self, (reader, writer): &mut (BufReader<TcpStream>, TcpStream)) -> std::io::Result<()> {
        let looked_up;
        let token = match &self.token {
            Some(fixed) => fixed,
            None => {
                looked_up = control_auth::client_token(&self.addr).map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
                &looked_up
            }
        };
        let Some(token) = token else { return Ok(()) };
        writeln!(writer, "{}", control_auth::auth_request(json!(AUTH_ID), token))?;
        writer.flush()?;
        let reply = parse_reply(&read_reply(reader, MAX_REPLY)?, AUTH_ID)?;
        if reply.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        let why = reply.get("error").and_then(Value::as_str).unwrap_or("the app refused the control token");
        Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, why.to_string()))
    }

    /// Send one request line and read the reply line. On failure the flag says whether the request
    /// may have reached the app (written in full); only an unsent request is safe to resend.
    fn roundtrip(&mut self, line: &str) -> Result<String, (std::io::Error, bool)> {
        // A connection the app already closed (it restarted, or closed it after an error reply) is
        // replaced before anything is sent on it, so that case still reconnects without a resend.
        if self.conn.as_ref().is_some_and(|(reader, writer)| !reader.buffer().is_empty() || peer_closed(writer)) {
            self.conn = None;
        }
        if self.conn.is_none() {
            self.reconnect().map_err(|e| (e, false))?;
        }
        let Some((reader, writer)) = self.conn.as_mut() else {
            return Err((std::io::Error::new(std::io::ErrorKind::NotConnected, "not connected"), false));
        };
        let mut data = Vec::with_capacity(line.len() + 1);
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');
        writer.write_all(&data).map_err(|e| (e, false))?;
        writer.flush().map_err(|e| (e, true))?;
        read_reply(reader, MAX_REPLY).map_err(|e| (e, true))
    }

    fn unknown_outcome(&self, method: &str, e: &std::io::Error) -> String {
        let addr = &self.addr;
        format!("lost the app at {addr} after sending `{method}` ({e}); the outcome is unknown and it was not resent, check the app")
    }
}

fn read_reply(reader: &mut impl BufRead, max: usize) -> std::io::Result<String> {
    let mut reply = String::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(limit).read_line(&mut reply)?;
    if reply.ends_with('\n') {
        Ok(reply)
    } else if reply.len() > max {
        Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("control reply longer than {max} bytes")))
    } else {
        Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "control channel closed before a complete reply line"))
    }
}

fn parse_reply(reply: &str, id: u64) -> std::io::Result<Value> {
    let invalid = |message| std::io::Error::new(std::io::ErrorKind::InvalidData, message);
    let v: Value = serde_json::from_str(reply).map_err(|e| invalid(format!("bad reply from app: {e}")))?;
    let ok = v.get("ok").and_then(Value::as_bool);
    match v.get("id") {
        Some(reply_id) if reply_id.as_u64() == Some(id) => {}
        // The server refuses connections or malformed input before dispatch without an id.
        None if ok == Some(false) => {}
        _ => return Err(invalid(format!("control reply id does not match request {id}"))),
    }
    match ok {
        Some(true) if v.get("result").is_some() => Ok(v),
        Some(false) if v.get("error").and_then(Value::as_str).is_some() => Ok(v),
        _ => Err(invalid("control reply must contain boolean `ok` and a result or string error".to_string())),
    }
}

/// True when the app has closed `stream` (or it is unusable), checked without blocking or consuming data.
fn peer_closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return true;
    }
    let mut byte = [0u8; 1];
    let open = matches!(stream.peek(&mut byte), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock);
    stream.set_nonblocking(false).is_err() || !open
}

/// The app's idle-close notice (`apps/app/src/control_server.rs`), matched when a reply lacks
/// the `closed` marker (an app from before it). Keep the two in step.
const IDLE_CLOSE_ERROR: &str = "control connection idle too long; closing the connection";

/// True for the app's idle-close notice: an id-less error the app writes when it closes a connection
/// on which it read nothing for its idle timeout. Read in reply to a request, it means the app closed
/// the connection without reading the request (the request crossed the notice), so nothing ran.
fn is_idle_close(reply: &Value) -> bool {
    reply.get("id").is_none()
        && reply.get("ok").and_then(Value::as_bool) == Some(false)
        && (reply.get("closed").and_then(Value::as_str) == Some("idle") || reply.get("error").and_then(Value::as_str) == Some(IDLE_CLOSE_ERROR))
}

impl Backend for Remote {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_typed(method, params).map_err(String::from)
    }

    fn call_typed(&mut self, method: &str, params: Value) -> Result<Value, BackendError> {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        let (bytes, limit) = (line.len(), control_auth::MAX_REQUEST_LINE);
        if bytes > limit {
            let message = format!(
                "`{method}` was not sent: the request is {bytes} bytes and {} accepts at most {limit} (4 MiB); send less at once \
                 (for an import, name folders rather than each file)",
                lcc_brand::DISPLAY_NAME
            );
            return Err(BackendError { message, kind: Some(REQUEST_TOO_LARGE.into()), data: Some(json!({"bytes": bytes, "limit": limit})) });
        }
        // Send again once, on a fresh connection, but only when the request never reached the app: it
        // could not be written (the app restarted), or the app's idle-close notice crossed it (the app
        // stopped reading before it arrived). After a full write anything else may mean the command
        // ran, so resending it could apply a mutation twice (toggle, undo, ...): report the unknown
        // outcome instead. One resend at most, whatever the reason, so this can't loop.
        let mut resent = false;
        let v = loop {
            let reply = match self.roundtrip(&line) {
                Ok(r) => r,
                Err((e, sent)) => {
                    self.conn = None;
                    if sent {
                        return Err(self.unknown_outcome(method, &e).into());
                    }
                    if resent && e.kind() == std::io::ErrorKind::PermissionDenied {
                        return Err(format!("{} app at {} refused the connection: {e}", lcc_brand::DISPLAY_NAME, self.addr).into());
                    }
                    if resent {
                        return Err(format!(
                            "{} at {} is not reachable: {e} (start it with `{} --control PORT`)",
                            lcc_brand::DISPLAY_NAME,
                            self.addr,
                            lcc_brand::BINARY
                        )
                        .into());
                    }
                    resent = true;
                    continue;
                }
            };
            let v = parse_reply(&reply, id).map_err(|e| {
                self.conn = None;
                self.unknown_outcome(method, &e)
            })?;
            if v.get("id").is_none() {
                self.conn = None;
                if !resent && is_idle_close(&v) {
                    resent = true;
                    continue;
                }
            }
            break v;
        };
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            let message = v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string();
            let kind = v.get("errorKind").and_then(Value::as_str).map(str::to_string);
            let data = kind.as_ref().and_then(|_| v.get("errorData").cloned());
            Err(BackendError { message, kind, data })
        }
    }

    fn has_ui(&self) -> bool {
        true
    }

    fn describe(&self) -> String {
        format!("remote {}", self.addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn with_reply(reply: &[u8], check: impl FnOnce(&mut Remote, Result<Value, String>)) {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let reply = reply.to_vec();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let request: Value = serde_json::from_str(&request).unwrap();
            assert_eq!(request["id"], 1);
            writer.write_all(&reply).unwrap();
            writer.shutdown(std::net::Shutdown::Write).unwrap();
            let mut extra = String::new();
            // the client hanging up: an orderly end, or on Windows a reset when it closes with the reply
            // unread (WSAECONNRESET); either way nothing more came (issue #2140)
            match reader.read_line(&mut extra) {
                Ok(n) => assert_eq!(n, 0, "request was resent on the same connection"),
                Err(e) => {
                    assert!(matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted), "{e}")
                }
            }
            listener
        });
        let mut remote = Remote::lazy(&addr);
        let result = remote.call("engine.execute", json!({"command": "edit.undo"}));
        check(&mut remote, result);
        drop(remote);
        let listener = worker.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "request was resent on a new connection");
    }

    /// A fake app that requires `token`: answers `auth`, then echoes each method it runs.
    fn app_with_token(token: &'static str) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut ran = Vec::new();
            let mut authenticated = false;
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                if !authenticated {
                    let (mut reply, ok) = control_auth::check_auth_request(&method, &req["params"], token);
                    reply["id"] = req["id"].clone();
                    writeln!(writer, "{reply}").unwrap();
                    if !ok {
                        break;
                    }
                    authenticated = true;
                    continue;
                }
                writeln!(writer, "{}", json!({"id": req["id"], "ok": true, "result": method})).unwrap();
                ran.push(method);
            }
            ran
        });
        (addr, worker)
    }

    const TOKEN: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd";

    #[test]
    fn the_token_is_sent_before_the_first_request() {
        let (addr, app) = app_with_token(TOKEN);
        let mut remote = Remote::lazy(&addr).with_token(Some(TOKEN.into()));
        assert_eq!(remote.call("ui.inspect", json!({})), Ok(json!("ui.inspect")));
        assert_eq!(remote.call("engine.commands", json!({})), Ok(json!("engine.commands")));
        drop(remote);
        assert_eq!(app.join().unwrap(), ["ui.inspect", "engine.commands"]);
    }

    #[test]
    fn a_refused_token_is_reported_and_nothing_runs() {
        let (addr, app) = app_with_token(TOKEN);
        let err = match Remote::lazy(&addr).with_token(Some("0".repeat(64))).reconnect() {
            Ok(()) => panic!("a wrong token must be refused"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("wrong control token"), "{err}");
        assert!(app.join().unwrap().is_empty());
    }

    #[test]
    fn without_a_token_the_apps_refusal_is_the_error() {
        let (addr, app) = app_with_token(TOKEN);
        let mut remote = Remote::lazy(&addr).with_token(None);
        let err = remote.call("app.quit", json!({})).unwrap_err();
        assert!(err.contains("authentication required"), "{err}");
        drop(remote);
        assert!(app.join().unwrap().is_empty());
    }

    #[test]
    fn mismatched_reply_id_is_rejected_without_resending() {
        with_reply(b"{\"id\":999,\"ok\":true,\"result\":\"unrelated\"}\n", |remote, result| {
            let err = result.unwrap_err();
            assert!(err.contains("outcome is unknown"), "{err}");
            assert!(remote.conn.is_none(), "discard the untrustworthy connection");
        });
    }

    #[test]
    fn unterminated_reply_is_rejected_without_resending() {
        with_reply(b"{\"id\":1,\"ok\":true,\"result\":7}", |remote, result| {
            let err = result.unwrap_err();
            assert!(err.contains("outcome is unknown"), "{err}");
            assert!(remote.conn.is_none(), "discard the incomplete response");
        });
    }

    #[test]
    fn malformed_replies_are_rejected_without_resending() {
        for reply in [
            "not JSON\n",
            "[]\n",
            "{\"id\":1,\"ok\":\"true\",\"result\":7}\n",
            "{\"id\":1,\"result\":7}\n",
            "{\"id\":1,\"ok\":true}\n",
            "{\"ok\":true,\"result\":7}\n",
            "{\"id\":null,\"ok\":true,\"result\":7}\n",
            "{\"id\":\"1\",\"ok\":true,\"result\":7}\n",
            "{\"id\":1.0,\"ok\":true,\"result\":7}\n",
            "{\"id\":999,\"ok\":false,\"error\":\"unrelated\"}\n",
            "{\"id\":1,\"ok\":false}\n",
            "{\"id\":1,\"ok\":false,\"error\":7}\n",
            "{\"ok\":false}\n",
        ] {
            with_reply(reply.as_bytes(), |remote, result| {
                let err = result.unwrap_err();
                assert!(err.contains("outcome is unknown"), "{reply}: {err}");
                assert!(remote.conn.is_none());
            });
        }
        with_reply(b"\xff\n", |remote, result| {
            assert!(result.unwrap_err().contains("outcome is unknown"));
            assert!(remote.conn.is_none());
        });
    }

    /// What `call_typed` makes of one reply line.
    fn typed_reply(reply: &str) -> BackendError {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let reply = reply.to_string();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut request = String::new();
            BufReader::new(stream).read_line(&mut request).unwrap();
            writeln!(writer, "{reply}").unwrap();
        });
        let error = Remote::lazy(&addr).with_token(None).call_typed("engine.execute", json!({})).unwrap_err();
        worker.join().unwrap();
        error
    }

    #[test]
    fn a_typed_reply_keeps_its_kind_and_figures() {
        let e = typed_reply(r#"{"id":1,"ok":false,"error":"no","errorKind":"resourceLimit","errorData":{"needed":3}}"#);
        assert_eq!(e, BackendError { message: "no".into(), kind: Some("resourceLimit".into()), data: Some(json!({"needed": 3})) });
        assert_eq!(typed_reply(r#"{"id":1,"ok":false,"error":"no"}"#), BackendError::from("no"));
        // a kind that isn't a name, or figures with no kind, are not taken up
        assert_eq!(typed_reply(r#"{"id":1,"ok":false,"error":"no","errorKind":7,"errorData":{}}"#), BackendError::from("no"));
        assert_eq!(typed_reply(r#"{"id":1,"ok":false,"error":"no","errorData":{}}"#), BackendError::from("no"));
    }

    #[test]
    fn valid_replies_and_errors_are_preserved() {
        for (reply, expected) in [
            ("{\"id\":1,\"ok\":true,\"result\":7}\n", Ok(json!(7))),
            ("{\"id\":1,\"ok\":true,\"result\":null}\r\n", Ok(Value::Null)),
            ("{\"id\":1,\"ok\":false,\"error\":\"unknown command\"}\n", Err("unknown command".to_string())),
            ("{\"ok\":false,\"error\":\"too many control connections\"}\n", Err("too many control connections".to_string())),
            // The idle-close text in reply to the request (it has the id) is the command's own error.
            ("{\"id\":1,\"ok\":false,\"error\":\"control connection idle too long; closing the connection\"}\n", Err(IDLE_CLOSE_ERROR.to_string())),
        ] {
            with_reply(reply.as_bytes(), |remote, result| {
                assert_eq!(result, expected);
                assert_eq!(remote.conn.is_none(), !reply.contains("\"id\""));
            });
        }
    }

    #[test]
    fn reply_line_is_bounded_and_requires_a_newline() {
        let reply = b"{\"id\":1,\"ok\":true,\"result\":7}\n";
        let payload_len = reply.len() - 1;
        assert_eq!(read_reply(&mut reply.as_slice(), payload_len).unwrap().as_bytes(), reply);
        assert_eq!(read_reply(&mut reply.as_slice(), payload_len - 1).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(read_reply(&mut &reply[..payload_len], payload_len).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(read_reply(&mut &b""[..], payload_len).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        let mut oversized = std::io::Cursor::new(vec![b'x'; 100]);
        assert_eq!(read_reply(&mut oversized, 10).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(oversized.position(), 11, "read only the bound plus one byte");
    }

    #[test]
    fn consecutive_replies_match_their_requests_on_one_connection() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            for id in 1..=2 {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["id"], id);
                writeln!(writer, "{}", json!({"id": id, "ok": true, "result": id})).unwrap();
            }
        });
        let mut remote = Remote::lazy(&addr);
        for id in 1..=2 {
            assert_eq!(remote.call("engine.commands", json!({})).unwrap(), json!(id));
        }
        worker.join().unwrap();
    }

    #[test]
    fn lost_reply_is_not_resent() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            while let Ok((s, _)) = listener.accept() {
                let mut line = String::new();
                if BufReader::new(s).read_line(&mut line).unwrap_or(0) > 0 {
                    seen2.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        let mut remote = Remote::lazy(&addr);
        let err = remote.call("engine.execute", json!({})).unwrap_err();
        assert!(err.contains("outcome is unknown"), "{err}");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn connection_closed_by_app_reconnects_before_sending() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            while let Ok((s, _)) = listener.accept() {
                let mut writer = s.try_clone().unwrap();
                let mut line = String::new();
                if BufReader::new(s).read_line(&mut line).unwrap_or(0) > 0 {
                    seen2.fetch_add(1, Ordering::SeqCst);
                    let request: Value = serde_json::from_str(&line).unwrap();
                    writeln!(writer, "{}", json!({"id": request["id"], "ok": true, "result": 7})).unwrap();
                }
            }
        });
        let mut remote = Remote::lazy(&addr);
        assert_eq!(remote.call("engine.commands", json!({})).unwrap(), json!(7));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(remote.call("engine.commands", json!({})).unwrap(), json!(7));
        assert_eq!(seen.load(Ordering::SeqCst), 2);
    }

    /// Accept the next connection within 5 s, as a blocking stream with a 3 s read timeout.
    fn accept(listener: &TcpListener) -> (BufReader<TcpStream>, TcpStream) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        // BSD kernels (macOS, FreeBSD) let an accepted socket inherit the listener's non-blocking flag.
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        (BufReader::new(stream.try_clone().unwrap()), stream)
    }

    fn read_request(reader: &mut BufReader<TcpStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// The app's idle-close notice, as `apps/app/src/control_server.rs` writes it.
    fn idle_notice() -> Value {
        json!({"ok": false, "error": IDLE_CLOSE_ERROR, "closed": "idle"})
    }

    /// Issue #3069. The app closes an idle connection with an id-less notice. Either the notice
    /// arrives before the next request (the client sees the close and reconnects before sending),
    /// or the request crosses it (sent just as the app stopped reading): the notice then comes
    /// back as the request's reply although the app never ran it, so the client sends it once more
    /// on a new connection. Both orders are forced here, so the test does not depend on timing.
    #[test]
    fn idle_close_reconnects_without_replaying_a_command() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (closed, expired) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut ran = Vec::new();
            let mut run = |request: &Value, writer: &mut TcpStream| {
                ran.push(request["id"].as_u64().unwrap());
                writeln!(writer, "{}", json!({"id": request["id"], "ok": true, "result": ran.len()})).unwrap();
            };

            // 1. Idle with nothing sent: the notice (in an older app's form, without `closed`) and
            //    the close reach the client before its next request.
            let (mut reader, mut writer) = accept(&listener);
            run(&read_request(&mut reader), &mut writer);
            writer.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            let mut line = String::new();
            let error = reader.read_line(&mut line).unwrap_err();
            assert!(matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut));
            assert!(line.is_empty(), "no command is resent while idle");
            writeln!(writer, "{}", json!({"ok": false, "error": IDLE_CLOSE_ERROR})).unwrap();
            drop((reader, writer));
            closed.send(()).unwrap();

            // 2. The client reconnected before sending. Its next request crosses the notice: the
            //    app's read timed out just before the request arrived, so it is not run. (Reading
            //    it here only shows that it was sent on this connection and keeps the close clean.)
            let (mut reader, mut writer) = accept(&listener);
            run(&read_request(&mut reader), &mut writer);
            let crossed = read_request(&mut reader);
            writeln!(writer, "{}", idle_notice()).unwrap();
            drop((reader, writer));

            // 3. The crossed request, sent once more on a new connection, and nothing after it.
            let (mut reader, mut writer) = accept(&listener);
            let resent = read_request(&mut reader);
            assert_eq!(resent, crossed, "the same request is sent again");
            run(&resent, &mut writer);
            line.clear();
            assert_eq!(reader.read_line(&mut line).unwrap(), 0, "nothing else arrives: {line}");
            ran
        });
        let mut remote = Remote::lazy(&addr);
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})).unwrap(), json!(1));
        expired.recv_timeout(Duration::from_secs(5)).unwrap();
        // The server's goodbye line and close reach the client's socket asynchronously; the client only reconnects once it can see them, so wait for that instead of racing it.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !remote.conn.as_ref().is_some_and(|(_, writer)| peer_closed(writer)) {
            assert!(std::time::Instant::now() < deadline, "the idle close never reached the client");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})).unwrap(), json!(2));
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})).unwrap(), json!(3));
        drop(remote);
        assert_eq!(server.join().unwrap(), [1, 2, 3], "each command ran once");
    }

    /// The resend after an idle close happens once: a second notice is the call's error.
    #[test]
    fn idle_close_is_resent_only_once() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut reader, mut writer) = accept(&listener);
                assert_eq!(read_request(&mut reader)["id"], 1);
                writeln!(writer, "{}", idle_notice()).unwrap();
            }
            listener
        });
        let mut remote = Remote::lazy(&addr);
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})), Err(IDLE_CLOSE_ERROR.to_string()));
        assert!(remote.conn.is_none(), "the closed connection is not reused");
        drop(remote);
        let listener = server.join().unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "a third connection was opened");
    }

    #[test]
    fn only_the_idle_close_notice_counts_as_undelivered() {
        let idle = [
            json!({"ok": false, "error": IDLE_CLOSE_ERROR, "closed": "idle"}),
            // an app from before the `closed` marker
            json!({"ok": false, "error": IDLE_CLOSE_ERROR}),
            // the marker decides when present, whatever the wording
            json!({"ok": false, "error": "idle, closing", "closed": "idle"}),
        ];
        for reply in idle {
            assert!(is_idle_close(&reply), "{reply}");
        }
        let delivered = [
            // a reply to the request itself
            json!({"id": 1, "ok": false, "error": IDLE_CLOSE_ERROR}),
            json!({"id": 1, "ok": false, "error": IDLE_CLOSE_ERROR, "closed": "idle"}),
            // other refusals and closes
            json!({"ok": false, "error": "too many control connections"}),
            json!({"ok": false, "error": "bad JSON; closing the connection"}),
            json!({"ok": false, "error": "bad JSON; closing the connection", "closed": "junk"}),
            json!({"ok": false, "error": format!("{IDLE_CLOSE_ERROR}.")}),
            json!({"ok": true, "result": IDLE_CLOSE_ERROR, "closed": "idle"}),
        ];
        for reply in delivered {
            assert!(!is_idle_close(&reply), "{reply}");
        }
    }

    #[test]
    fn unreachable_app_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let err = Remote::lazy(&addr).call("engine.commands", json!({})).unwrap_err();
        assert!(err.contains("not reachable"), "{err}");
    }
}
