//! The client: configuration, the request builder and the response.

use std::io::{BufReader, BufWriter, Read, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::conn::{self, ConnectOptions};
use crate::http::{self, BodyReader, Framing};
use crate::{Multipart, NetError, Trust, Url};

/// HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

/// Header names that carry credentials: never sent to another origin after a redirect.
const SENSITIVE: &[&str] = &["authorization", "proxy-authorization", "cookie", "x-api-key"];

/// Settings shared by every request of a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Per address tried.
    pub connect_timeout: Duration,
    /// Longest wait for any progress while sending or receiving.
    pub stall_timeout: Duration,
    /// Redirects followed per request (0: none, the 3xx response is returned).
    pub max_redirects: u8,
    /// `http://host:port` of an HTTP proxy (HTTPS goes through it with `CONNECT`).
    pub proxy: Option<String>,
    /// Which server certificates are trusted.
    pub trust: Trust,
    /// Cap for [`Response::bytes`], [`Response::text`] and [`Response::json`].
    pub max_body: u64,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            connect_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(30),
            max_redirects: 5,
            proxy: None,
            trust: Trust::new(),
            max_body: 64 * 1024 * 1024,
        }
    }
}

/// An HTTP(S) client. Blocking: run it off the UI thread. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    config: ClientConfig,
    proxy: Option<Url>,
    tls: Arc<rustls::ClientConfig>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("config", &self.config).finish()
    }
}

impl Client {
    pub fn new(config: ClientConfig) -> Result<Client, NetError> {
        let proxy = match &config.proxy {
            Some(p) => {
                let u = Url::parse(p)?;
                if u.tls {
                    return Err(NetError::BadUrl("only http:// proxies are supported".into()));
                }
                Some(u)
            }
            None => None,
        };
        let tls = config.trust.client_config()?;
        Ok(Client { config, proxy, tls })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub fn request(&self, method: Method, url: &str) -> Request<'_> {
        Request {
            client: self,
            method,
            url: Url::parse(url),
            headers: Vec::new(),
            secret_headers: Vec::new(),
            body: Body::Empty,
            cancel: None,
            abort_unsent: None,
            progress: None,
            error: None,
            accept_gzip: true,
        }
    }

    /// A `POST` to a local device's address ([`Url::parse_local`]): a printer's may name an IPv6 zone or use
    /// non-ASCII letters.
    pub fn post_local(&self, url: &str) -> Request<'_> {
        let mut request = self.request(Method::Post, url);
        request.url = Url::parse_local(url);
        request
    }

    pub fn get(&self, url: &str) -> Request<'_> {
        self.request(Method::Get, url)
    }
    pub fn head(&self, url: &str) -> Request<'_> {
        self.request(Method::Head, url)
    }
    pub fn post(&self, url: &str) -> Request<'_> {
        self.request(Method::Post, url)
    }
    pub fn put(&self, url: &str) -> Request<'_> {
        self.request(Method::Put, url)
    }
    pub fn patch(&self, url: &str) -> Request<'_> {
        self.request(Method::Patch, url)
    }
    pub fn delete(&self, url: &str) -> Request<'_> {
        self.request(Method::Delete, url)
    }
}

enum Body {
    Empty,
    Bytes {
        data: Vec<u8>,
        content_type: String,
    },
    Multipart(Multipart),
    /// Streamed from a reader that yields exactly `len` bytes (a file): sent once, never resent.
    Reader {
        reader: Box<dyn Read + Send>,
        len: u64,
        content_type: String,
    },
}

/// Progress callback: `(bytes sent, total)` while uploading.
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);

/// A request under construction; [`Request::send`] performs it.
pub struct Request<'a> {
    client: &'a Client,
    method: Method,
    url: Result<Url, NetError>,
    headers: Vec<(String, String)>,
    secret_headers: Vec<String>,
    body: Body,
    cancel: Option<Arc<AtomicBool>>,
    abort_unsent: Option<Arc<AtomicBool>>,
    progress: Option<Progress<'a>>,
    error: Option<NetError>,
    accept_gzip: bool,
}

fn check_header(name: &str, value: &str) -> Result<(), NetError> {
    let bad_name = name.is_empty() || name.chars().any(|c| !c.is_ascii_graphic() || c == ':');
    // RFC 9110 field-value: visible chars, SP, HTAB and obs-text; no other control chars
    if bad_name || value.chars().any(|c| c.is_control() && c != '\t') {
        // the value is never put in the message: it may be a secret
        return Err(NetError::BadHeader(format!("{:?}", name.chars().take(64).collect::<String>())));
    }
    Ok(())
}

impl<'a> Request<'a> {
    /// Add a header.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        match check_header(name, value) {
            Ok(()) => self.headers.push((name.to_string(), value.to_string())),
            Err(e) => self.error = self.error.or(Some(e)),
        }
        self
    }

    /// Add a header holding a credential: it is dropped when a redirect leaves the origin.
    pub fn secret_header(mut self, name: &str, value: &str) -> Self {
        self.secret_headers.push(name.to_ascii_lowercase());
        self.header(name, value)
    }

    /// `Authorization: Bearer …`.
    pub fn bearer(self, token: &str) -> Self {
        self.secret_header("Authorization", &format!("Bearer {token}"))
    }

    /// A raw body.
    pub fn body(mut self, content_type: &str, data: Vec<u8>) -> Self {
        if let Err(e) = check_header("Content-Type", content_type) {
            self.error = self.error.or(Some(e));
            return self;
        }
        self.body = Body::Bytes { data, content_type: content_type.to_string() };
        self
    }

    /// A JSON body.
    pub fn json<T: Serialize + ?Sized>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(data) => self.body = Body::Bytes { data, content_type: "application/json".into() },
            Err(e) => self.error = self.error.or(Some(NetError::Json(e.to_string()))),
        }
        self
    }

    /// A raw body streamed from `reader`, which must yield exactly `len` bytes (fewer or more
    /// fails the request: the `Content-Length` is promised). Read while sending, never loaded
    /// whole; like a [`Multipart`] body it can't be resent to a redirect target.
    pub fn body_reader(mut self, content_type: &str, reader: Box<dyn Read + Send>, len: u64) -> Self {
        if let Err(e) = check_header("Content-Type", content_type) {
            self.error = self.error.or(Some(e));
            return self;
        }
        self.body = Body::Reader { reader, len, content_type: content_type.to_string() };
        self
    }

    /// A streaming `multipart/form-data` body.
    pub fn multipart(mut self, form: Multipart) -> Self {
        self.body = Body::Multipart(form);
        self
    }

    /// Abort (with [`NetError::Cancelled`]) once this flag is raised, also while reading the
    /// response body.
    pub fn cancel(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancel = Some(flag);
        self
    }

    /// Until the whole request is written, `flag` (in place of [`Request::cancel`]'s) breaks it off with
    /// [`NetError::Cancelled`]; from then on it is not looked at, so the reply to a request that reached the server is
    /// still read.
    pub fn abort_unsent(mut self, flag: Arc<AtomicBool>) -> Self {
        self.abort_unsent = Some(flag);
        self
    }

    /// Report upload progress.
    pub fn progress(mut self, f: Progress<'a>) -> Self {
        self.progress = Some(f);
        self
    }

    /// Don't ask for a compressed response (downloads with `Range`).
    pub fn identity_encoding(mut self) -> Self {
        self.accept_gzip = false;
        self
    }

    /// Perform the request, following redirects. Any status is a successful `send`; see
    /// [`Response::error_for_status`].
    pub fn send(self) -> Result<Response, NetError> {
        self.send_staged().map_err(|(e, _)| e)
    }

    /// [`Request::send`], saying how far a failure got: a caller decides from it (with
    /// [`not_delivered`]) whether sending a request that must not run twice again is safe.
    pub fn send_staged(self) -> Result<Response, (NetError, Stage)> {
        let at = |stage: Stage| move |e: NetError| (e, stage);
        let Request { client, mut method, url, mut headers, secret_headers, mut body, cancel, abort_unsent, mut progress, error, accept_gzip } = self;
        if let Some(e) = error {
            return Err((e, Stage::Connect));
        }
        let mut url = url.map_err(at(Stage::Connect))?;
        let origin = url.origin();
        let mut redirects = 0u8;
        loop {
            let path_only = url.path.split('?').next().unwrap_or("/");
            log::debug!("net: {} {}{}", method.as_str(), url.origin(), path_only);
            let opts = ConnectOptions {
                connect_timeout: client.config.connect_timeout,
                stall: client.config.stall_timeout,
                cancel: abort_unsent.clone().or_else(|| cancel.clone()),
                proxy: client.proxy.as_ref(),
                tls: Some(client.tls.clone()),
            };
            let conn = conn::connect(&url, opts).map_err(at(Stage::Connect))?;
            let mut w = BufWriter::with_capacity(64 * 1024, conn);
            let target = if client.proxy.is_some() && !url.tls { url.to_string() } else { url.path.clone() };
            let mut head = format!(
                "{} {target} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nConnection: close\r\n",
                method.as_str(),
                url.host_header(),
                crate::user_agent()
            );
            let has = |n: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
            if !has("accept") {
                head.push_str("Accept: */*\r\n");
            }
            if !has("accept-encoding") {
                head.push_str(if accept_gzip { "Accept-Encoding: gzip\r\n" } else { "Accept-Encoding: identity\r\n" });
            }
            let total = match &body {
                Body::Empty => (method != Method::Get && method != Method::Head && method != Method::Delete).then_some(0),
                Body::Bytes { data, .. } => Some(data.len() as u64),
                Body::Multipart(m) => Some(m.len()),
                Body::Reader { len, .. } => Some(*len),
            };
            if let Some(n) = total {
                head.push_str(&format!("Content-Length: {n}\r\n"));
            }
            match &body {
                Body::Bytes { content_type, .. } | Body::Reader { content_type, .. } if !has("content-type") => {
                    head.push_str(&format!("Content-Type: {content_type}\r\n"))
                }
                Body::Multipart(m) => head.push_str(&format!("Content-Type: {}\r\n", m.content_type())),
                _ => {}
            }
            for (k, v) in &headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            let mut sending = || -> Result<Option<Body>, NetError> {
                w.write_all(head.as_bytes())?;
                let replay = match std::mem::replace(&mut body, Body::Empty) {
                    Body::Empty => Some(Body::Empty),
                    Body::Bytes { data, content_type } => {
                        for chunk in data.chunks(64 * 1024) {
                            w.write_all(chunk)?;
                        }
                        if let Some(p) = progress.as_mut() {
                            p(data.len() as u64, total);
                        }
                        Some(Body::Bytes { data, content_type })
                    }
                    Body::Multipart(m) => {
                        let mut report = |sent: u64| {
                            if let Some(p) = progress.as_mut() {
                                p(sent, total);
                            }
                        };
                        m.write_to(&mut w, &mut report)?;
                        None
                    }
                    Body::Reader { reader, len, .. } => {
                        let mut report = |sent: u64| {
                            if let Some(p) = progress.as_mut() {
                                p(sent, total);
                            }
                        };
                        let mut buf = vec![0u8; 64 * 1024];
                        crate::multipart::copy_exact(reader, len, &mut w, &mut buf, 0, &mut report)?;
                        None
                    }
                };
                w.flush()?;
                Ok(replay)
            };
            let replay = match sending() {
                Ok(r) => r,
                // a server whose TLS layer could not read what arrived says so with an alert before it closes
                Err(e) if e == NetError::Cancelled => return Err((e, Stage::Send)),
                Err(e) => return Err((w.get_mut().alert().unwrap_or(e), Stage::Send)),
            };
            let mut conn = w.into_inner().map_err(|e| (NetError::Io(e.to_string()), Stage::Send))?;
            if abort_unsent.is_some() {
                conn.set_cancel(cancel.clone());
            }
            let mut r = BufReader::with_capacity(64 * 1024, conn);
            let head = http::read_head(&mut r).map_err(at(Stage::Receive))?;

            let location = head.header("location").filter(|_| matches!(head.status, 301 | 302 | 303 | 307 | 308));
            if let Some(location) = location {
                if redirects >= client.config.max_redirects {
                    if client.config.max_redirects == 0 {
                        return Response::new(head, r, url, method, client.config.max_body).map_err(at(Stage::Receive));
                    }
                    return Err((NetError::Redirect(format!("more than {} redirects", client.config.max_redirects)), Stage::Receive));
                }
                redirects += 1;
                let next = url.join(location).map_err(at(Stage::Receive))?;
                if url.tls && !next.tls {
                    return Err((NetError::Redirect("refusing to follow a redirect from https to http".into()), Stage::Receive));
                }
                if head.status == 303 || ((head.status == 301 || head.status == 302) && method == Method::Post) {
                    method = if method == Method::Head { Method::Head } else { Method::Get };
                    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                    body = Body::Empty;
                } else {
                    body = replay
                        .ok_or_else(|| (NetError::Redirect("a streamed upload can't be resent to the redirect target".into()), Stage::Receive))?;
                }
                if next.origin() != origin {
                    headers.retain(|(k, _)| {
                        let k = k.to_ascii_lowercase();
                        !SENSITIVE.contains(&k.as_str()) && !secret_headers.contains(&k)
                    });
                }
                url = next;
                continue;
            }
            return Response::new(head, r, url, method, client.config.max_body).map_err(at(Stage::Receive));
        }
    }
}

/// How far a failed request got ([`Request::send_staged`]; after redirects, the last request).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Before anything was sent (the URL, the name lookup, connecting, the TLS handshake).
    Connect,
    /// While the request was being sent.
    Send,
    /// After it was sent: the status line and headers, or a redirect that could not be followed.
    Receive,
}

/// Whether a request that failed with `e` at `stage` certainly did not reach the server's
/// application, so sending it again cannot do anything twice (a paid generation): it never left
/// this machine, it broke off while being sent (a server acts on a whole request only), or the
/// server's TLS layer refused it with an alert before any response.
pub fn not_delivered(e: &NetError, stage: Stage) -> bool {
    match e {
        NetError::Cancelled | NetError::BadUrl(_) | NetError::BadHeader(_) => false,
        NetError::TlsAlert(_) => true,
        _ => matches!(stage, Stage::Connect | Stage::Send),
    }
}

/// Whether `e` is a network failure worth one more try on a new connection (not a refusal, an
/// untrusted certificate or a cancel).
pub fn transient(e: &NetError) -> bool {
    matches!(e, NetError::Connect(_) | NetError::Stalled | NetError::Tls(_) | NetError::TlsAlert(_) | NetError::Io(_) | NetError::Protocol(_))
}

/// A response: status and headers, and the body as a stream ([`Read`]).
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    /// Where the response came from (after redirects).
    pub url: Url,
    body: Box<dyn Read + Send>,
    max_body: u64,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // headers can carry cookies: only their names
        let names: Vec<&str> = self.headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("Response").field("status", &self.status).field("url", &self.url.origin()).field("headers", &names).finish()
    }
}

impl Response {
    fn new(head: http::Head, r: BufReader<conn::Conn>, url: Url, method: Method, max_body: u64) -> Result<Response, NetError> {
        let framing = Framing::of(&head, method == Method::Head)?;
        let raw = BodyReader::new(r, framing);
        let gzip = framing != Framing::Empty && head.header("content-encoding").is_some_and(|e| e.trim().eq_ignore_ascii_case("gzip"));
        let body: Box<dyn Read + Send> = if gzip { Box::new(flate2::read::GzDecoder::new(raw)) } else { Box::new(raw) };
        Ok(Response { status: head.status, reason: head.reason, headers: head.headers, url, body, max_body })
    }

    /// First value of a header (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The body's length when the server announced it (`Content-Length`, not chunked).
    pub fn content_length(&self) -> Option<u64> {
        if self.header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
            return None;
        }
        http::decimal(self.header("content-length")?.trim())
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `Err(Status)` for a non-2xx response.
    pub fn error_for_status(self) -> Result<Response, NetError> {
        if self.is_success() { Ok(self) } else { Err(NetError::Status { code: self.status, reason: self.reason.clone() }) }
    }

    /// The whole body (at most the client's `max_body`).
    pub fn bytes(mut self) -> Result<Vec<u8>, NetError> {
        let cap = self.max_body;
        let mut out = Vec::new();
        (&mut self.body).take(cap.saturating_add(1)).read_to_end(&mut out)?;
        if out.len() as u64 > cap {
            return Err(NetError::TooLarge(cap));
        }
        Ok(out)
    }

    pub fn text(self) -> Result<String, NetError> {
        Ok(String::from_utf8_lossy(&self.bytes()?).into_owned())
    }

    pub fn json<T: DeserializeOwned>(self) -> Result<T, NetError> {
        serde_json::from_slice(&self.bytes()?).map_err(|e| NetError::Json(e.to_string()))
    }
}

impl Read for Response {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.body.read(buf)
    }
}
