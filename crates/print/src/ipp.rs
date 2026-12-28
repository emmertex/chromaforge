//! Pure-Rust IPP/1.1 client over `lcc-net` (`ipp://` plain HTTP, `ipps://` TLS with TOFU/pinned certs).
//! All network-read lengths are bounded and checked.
//! Sources: RFC 8010, RFC 8011, RFC 7472, PWG 5100.7/5100.13/5101.1, CUPS-Get-Printers; own design.

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use lcc_layout::Size;

use crate::{PrintError, Result};

/// IPP operation ids.
pub const OP_PRINT_JOB: u16 = 0x0002;
pub const OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
pub const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
pub const OP_CUPS_GET_PRINTERS: u16 = 0x4002;

/// Delimiter tags.
pub(crate) const TAG_OPERATION: u8 = 0x01;
pub(crate) const TAG_JOB: u8 = 0x02;
pub(crate) const TAG_END: u8 = 0x03;
pub(crate) const TAG_PRINTER: u8 = 0x04;
pub(crate) const TAG_UNSUPPORTED: u8 = 0x05;

/// Value tags.
pub(crate) const V_INTEGER: u8 = 0x21;
pub(crate) const V_BOOLEAN: u8 = 0x22;
pub(crate) const V_ENUM: u8 = 0x23;
pub(crate) const V_RESOLUTION: u8 = 0x32;
pub(crate) const V_RANGE: u8 = 0x33;
pub(crate) const V_BEG_COLLECTION: u8 = 0x34;
pub(crate) const V_END_COLLECTION: u8 = 0x37;
pub(crate) const V_TEXT_WO_LANG: u8 = 0x41;
pub(crate) const V_NAME_WO_LANG: u8 = 0x42;
pub(crate) const V_KEYWORD: u8 = 0x44;
pub(crate) const V_URI: u8 = 0x45;
pub(crate) const V_CHARSET: u8 = 0x47;
pub(crate) const V_LANGUAGE: u8 = 0x48;
pub(crate) const V_MIME: u8 = 0x49;
pub(crate) const V_MEMBER_NAME: u8 = 0x4A;

/// Largest IPP response accepted (attributes only; printers answer in kilobytes).
#[cfg(not(target_arch = "wasm32"))]
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
/// Deepest collection nesting accepted.
const MAX_DEPTH: usize = 8;
/// Most groups, values and member names accepted in one message: each takes far more memory than its bytes.
const MAX_VALUES: usize = 200_000;
/// Network timeout (to connect, and between any two pieces of an exchange).
#[cfg(not(target_arch = "wasm32"))]
const TIMEOUT: Duration = Duration::from_secs(30);
/// The longest name value IPP carries (RFC 8011 `nameWithoutLanguage`, and keywords), in bytes.
pub const MAX_NAME: usize = 255;
/// The longest URI IPP carries, in bytes.
const MAX_URI: usize = 1023;
/// The most choices read of one printer option.
const MAX_CHOICES: usize = 256;

/// Why the printer refused `what`: the status, and its own words for it where it gave any.
fn refused(what: &str, resp: &Message) -> PrintError {
    let why = resp.attr(TAG_OPERATION, "status-message").and_then(|a| a.values.first()).and_then(Value::as_str).unwrap_or("");
    PrintError::Ipp(format!("{what} failed: status 0x{:04x} {}", resp.code, clip(why, MAX_NAME)).trim_end().to_string())
}

/// `s` cut to at most `max` bytes, at a character boundary.
pub fn clip(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    s.get(..end).unwrap_or_default()
}

/// Whether `k` can be sent as an IPP keyword.
pub fn is_keyword(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_NAME && k.chars().all(|c| c.is_ascii_graphic())
}

/// The print qualities IPP names: 3 draft, 4 normal, 5 high.
pub const QUALITIES: std::ops::RangeInclusive<i32> = 3..=5;

/// An attribute value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i32),
    Bool(bool),
    Text(String),
    Range(i32, i32),
    Resolution(i32, i32, u8),
    Collection(Vec<(String, Vec<Value>)>),
    /// Out-of-band or unknown tag, with its raw bytes.
    Other(u8, Vec<u8>),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i32> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    /// A member of a collection value.
    pub fn member(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Collection(m) => m.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.first()),
            _ => None,
        }
    }
}

/// One attribute: a name and one or more values, with their value tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub tag: u8,
    pub name: String,
    pub values: Vec<Value>,
}

/// An attribute group (operation, job, printer…).
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub tag: u8,
    pub attrs: Vec<Attribute>,
}

impl Group {
    pub fn get(&self, name: &str) -> Option<&Attribute> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

/// An IPP message (request or response).
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub version: (u8, u8),
    /// Operation id (request) or status code (response).
    pub code: u16,
    pub request_id: u32,
    pub groups: Vec<Group>,
}

impl Message {
    pub fn request(op: u16, request_id: u32, printer_uri: &str) -> Message {
        let ops = Group {
            tag: TAG_OPERATION,
            attrs: vec![
                Attribute { tag: V_CHARSET, name: "attributes-charset".into(), values: vec![Value::Text("utf-8".into())] },
                Attribute { tag: V_LANGUAGE, name: "attributes-natural-language".into(), values: vec![Value::Text("en".into())] },
                Attribute { tag: V_URI, name: "printer-uri".into(), values: vec![Value::Text(printer_uri.trim().into())] },
            ],
        };
        Message { version: (1, 1), code: op, request_id, groups: vec![ops] }
    }

    /// Adds an operation attribute.
    pub fn with(mut self, tag: u8, name: &str, values: Vec<Value>) -> Message {
        if let Some(g) = self.groups.iter_mut().find(|g| g.tag == TAG_OPERATION) {
            g.attrs.push(Attribute { tag, name: name.into(), values });
        }
        self
    }

    /// Status code of a response: `successful-ok…` is 0x0000–0x00FF.
    pub fn is_success(&self) -> bool {
        self.code < 0x0100
    }

    /// The first attribute `name` in a group with `tag`.
    pub fn attr(&self, tag: u8, name: &str) -> Option<&Attribute> {
        self.groups.iter().filter(|g| g.tag == tag).find_map(|g| g.get(name))
    }

    /// The message's bytes; an error when a name or value is longer than IPP's 16-bit length can say.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut b = vec![self.version.0, self.version.1];
        b.extend_from_slice(&self.code.to_be_bytes());
        b.extend_from_slice(&self.request_id.to_be_bytes());
        for g in &self.groups {
            b.push(g.tag);
            for a in &g.attrs {
                for (i, v) in a.values.iter().enumerate() {
                    let name = if i == 0 { a.name.as_str() } else { "" };
                    encode_value(&mut b, a.tag, name, v)?;
                }
            }
        }
        b.push(TAG_END);
        Ok(b)
    }

    /// Parses a message; trailing document data is ignored.
    pub fn decode(b: &[u8]) -> Result<Message> {
        Message::decode_prefix(b).map(|(m, _)| m)
    }

    /// Parses a message and returns where the document data after it starts.
    pub fn decode_prefix(b: &[u8]) -> Result<(Message, usize)> {
        let mut r = Reader { b, at: 0, left: MAX_VALUES };
        let version = (r.u8()?, r.u8()?);
        let code = r.u16()?;
        let request_id = r.u32()?;
        let mut groups: Vec<Group> = Vec::new();
        loop {
            let tag = r.u8()?;
            if tag == TAG_END {
                break;
            }
            if tag < 0x10 {
                r.count()?;
                groups.push(Group { tag, attrs: Vec::new() });
                continue;
            }
            let name = r.string()?;
            let value = r.value(tag, 0)?;
            let Some(g) = groups.last_mut() else { return Err(bad("attribute outside a group")) };
            if name.is_empty() {
                match g.attrs.last_mut() {
                    Some(a) => a.values.push(value),
                    None => return Err(bad("additional value without an attribute")),
                }
            } else {
                g.attrs.push(Attribute { tag, name, values: vec![value] });
            }
        }
        Ok((Message { version, code, request_id, groups }, r.at))
    }
}

fn bad(m: &str) -> PrintError {
    PrintError::Ipp(format!("malformed IPP message: {m}"))
}

/// A length-prefixed field. A longer one than the prefix can say is refused: cutting it would send something else.
fn put_str(b: &mut Vec<u8>, s: &[u8]) -> Result<()> {
    let n = u16::try_from(s.len()).map_err(|_| PrintError::Ipp(format!("a value of {} bytes is longer than IPP can carry", s.len())))?;
    b.extend_from_slice(&n.to_be_bytes());
    b.extend_from_slice(s);
    Ok(())
}

fn encode_value(b: &mut Vec<u8>, tag: u8, name: &str, v: &Value) -> Result<()> {
    match v {
        Value::Collection(members) => {
            b.push(V_BEG_COLLECTION);
            put_str(b, name.as_bytes())?;
            put_str(b, &[])?;
            for (m, vals) in members {
                b.push(V_MEMBER_NAME);
                put_str(b, &[])?;
                put_str(b, m.as_bytes())?;
                for v in vals {
                    let t = match v {
                        Value::Int(_) => V_INTEGER,
                        Value::Bool(_) => V_BOOLEAN,
                        Value::Range(..) => V_RANGE,
                        Value::Resolution(..) => V_RESOLUTION,
                        Value::Collection(_) => V_BEG_COLLECTION,
                        Value::Other(t, _) => *t,
                        Value::Text(_) => V_KEYWORD,
                    };
                    encode_value(b, t, "", v)?;
                }
            }
            b.push(V_END_COLLECTION);
            put_str(b, &[])?;
            put_str(b, &[])?;
        }
        _ => {
            b.push(tag);
            put_str(b, name.as_bytes())?;
            match v {
                Value::Int(i) => put_str(b, &i.to_be_bytes())?,
                Value::Bool(x) => put_str(b, &[u8::from(*x)])?,
                Value::Text(s) => put_str(b, s.as_bytes())?,
                Value::Range(lo, hi) => {
                    let mut v = lo.to_be_bytes().to_vec();
                    v.extend_from_slice(&hi.to_be_bytes());
                    put_str(b, &v)?;
                }
                Value::Resolution(x, y, u) => {
                    let mut v = x.to_be_bytes().to_vec();
                    v.extend_from_slice(&y.to_be_bytes());
                    v.push(*u);
                    put_str(b, &v)?;
                }
                Value::Other(_, raw) => put_str(b, raw)?,
                Value::Collection(_) => {}
            }
        }
    }
    Ok(())
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
    /// Groups, values and member names still allowed.
    left: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let end = self.at.checked_add(n).ok_or_else(|| bad("length overflow"))?;
        let s = self.b.get(self.at..end).ok_or_else(|| bad("truncated"))?;
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?.first().copied().unwrap_or(0))
    }
    fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0)]))
    }
    fn u32(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        let mut a = [0u8; 4];
        a.copy_from_slice(s);
        Ok(u32::from_be_bytes(a))
    }
    fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = self.u16()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn string(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes()?).into_owned())
    }

    /// Counts one group, value or member name against [`MAX_VALUES`].
    fn count(&mut self) -> Result<()> {
        self.left = self.left.checked_sub(1).ok_or_else(|| bad("too many attributes"))?;
        Ok(())
    }

    /// The value of an attribute whose tag and name were read.
    fn value(&mut self, tag: u8, depth: usize) -> Result<Value> {
        self.count()?;
        let raw = self.bytes()?;
        let i32_at = |o: usize| raw.get(o..o + 4).map(|s| i32::from_be_bytes([s[0], s[1], s[2], s[3]]));
        Ok(match tag {
            V_INTEGER | V_ENUM => Value::Int(i32_at(0).ok_or_else(|| bad("short integer"))?),
            V_BOOLEAN => Value::Bool(raw.first().is_some_and(|v| *v != 0)),
            V_RANGE => Value::Range(i32_at(0).ok_or_else(|| bad("short range"))?, i32_at(4).ok_or_else(|| bad("short range"))?),
            V_RESOLUTION => Value::Resolution(
                i32_at(0).ok_or_else(|| bad("short resolution"))?,
                i32_at(4).ok_or_else(|| bad("short resolution"))?,
                raw.get(8).copied().unwrap_or(3),
            ),
            V_BEG_COLLECTION => {
                if depth >= MAX_DEPTH {
                    return Err(bad("collections nested too deeply"));
                }
                let mut members: Vec<(String, Vec<Value>)> = Vec::new();
                loop {
                    let t = self.u8()?;
                    let _name = self.string()?;
                    if t == V_END_COLLECTION {
                        let _ = self.bytes()?;
                        break;
                    }
                    if t == V_MEMBER_NAME {
                        self.count()?;
                        let m = self.string()?;
                        members.push((m, Vec::new()));
                        continue;
                    }
                    let v = self.value(t, depth + 1)?;
                    match members.last_mut() {
                        Some(m) => m.1.push(v),
                        None => return Err(bad("collection value without a member name")),
                    }
                }
                Value::Collection(members)
            }
            // textWithLanguage and nameWithLanguage: the language, then the text, each with its own length
            0x35 | 0x36 => Value::Text(String::from_utf8_lossy(with_language(&raw).ok_or_else(|| bad("short text"))?).into_owned()),
            0x30 | 0x41..=0x49 => Value::Text(String::from_utf8_lossy(&raw).into_owned()),
            t => Value::Other(t, raw),
        })
    }
}

/// The text of a `textWithLanguage` / `nameWithLanguage` value.
fn with_language(raw: &[u8]) -> Option<&[u8]> {
    let field = |b: &[u8]| -> Option<usize> { Some(usize::from(u16::from_be_bytes([*b.first()?, *b.get(1)?]))) };
    let rest = raw.get(2usize.checked_add(field(raw)?)?..)?;
    rest.get(2..2usize.checked_add(field(rest)?)?)
}

/// Why a spooler printer name (`\\server\printer`, `HP OfficeJet`) is refused.
pub const WINDOWS_SPOOLER_UNSUPPORTED: &str = "printing to a printer by its system name (the Windows print spooler) works on Windows only. Enter the printer's ipp:// address (most network printers and Windows print servers with IPP printing on answer at ipp://<host>/ipp/print or ipp://<host>/printers/<name>), or print to a PDF file and print that";

/// A parsed `ipp://host:port/path` (or `ipps://`) URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IppUri {
    pub host: String,
    pub port: u16,
    pub path: String,
    /// `ipps://` / `https://`: IPP over TLS.
    pub tls: bool,
}

impl IppUri {
    pub fn parse(uri: &str) -> Result<IppUri> {
        let uri = uri.trim();
        if uri.len() > MAX_URI {
            return Err(PrintError::Ipp(format!("the printer URI is longer than {MAX_URI} bytes")));
        }
        // schemes are case-insensitive
        let after = |scheme: &str| uri.get(..scheme.len()).filter(|s| s.eq_ignore_ascii_case(scheme)).and_then(|_| uri.get(scheme.len()..));
        let (rest, tls) = if let Some(r) = after("ipp://").or_else(|| after("http://")) {
            (r, false)
        } else if let Some(r) = after("ipps://").or_else(|| after("https://")) {
            (r, true)
        } else if uri.starts_with("\\\\") || !uri.contains("://") {
            return Err(PrintError::Ipp(format!("{uri:?}: {WINDOWS_SPOOLER_UNSUPPORTED}")));
        } else {
            return Err(PrintError::Ipp(format!("not an ipp:// URI: {uri}")));
        };
        let (hostport, path) = match rest.find('/') {
            Some(i) => (rest.get(..i).unwrap_or(""), rest.get(i..).unwrap_or("/")),
            None => (rest, "/"),
        };
        let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
            // [v6]:port
            let end = h.find(']').ok_or_else(|| PrintError::Ipp("bad IPv6 host".into()))?;
            let port = match h.get(end + 1..).unwrap_or("") {
                "" => 631,
                after => after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).ok_or_else(|| PrintError::Ipp("bad port".into()))?,
            };
            (h.get(..end).unwrap_or("").to_string(), port)
        } else {
            match hostport.rsplit_once(':') {
                // splitting a bare IPv6 address at its last colon would name another host
                Some((h, _)) if h.contains(':') => return Err(PrintError::Ipp(format!("put an IPv6 address in [brackets]: {uri}"))),
                Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| PrintError::Ipp("bad port".into()))?),
                None => (hostport.to_string(), 631),
            }
        };
        if port == 0 {
            return Err(PrintError::Ipp("bad port".into()));
        }
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(PrintError::Ipp(format!("bad printer URI: {uri}")));
        }
        // a certificate names neither
        if tls && (host.contains('%') || !host.is_ascii()) {
            return Err(PrintError::Ipp(format!(
                "{uri}: over ipps:// give the printer's punycode name or its address without a zone, or use ipp://"
            )));
        }
        Ok(IppUri { host, port, path: path.to_string(), tls })
    }

    /// `host:port` (`[v6]:port`): what a trusted certificate is remembered under.
    pub fn host_header(&self) -> String {
        if self.host.contains(':') { format!("[{}]:{}", self.host, self.port) } else { format!("{}:{}", self.host, self.port) }
    }
}

/// Printer certificates trusted by fingerprint: (`host:port`, `AB:CD:…`).
static TRUSTED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
/// Whether an `ipps://` printer's unknown certificate is trusted (and remembered) the first time.
static TOFU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn trusted() -> std::sync::MutexGuard<'static, Vec<(String, String)>> {
    TRUSTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Trust the certificate with SHA-256 `fingerprint` (`AB:CD:…`, colons optional) for the printer
/// at `uri` (or a bare `host:port`). Refused when the fingerprint is not 32 hex bytes.
pub fn trust_certificate(uri: &str, fingerprint: &str) -> Result<()> {
    let fp = parse_fingerprint(fingerprint)
        .ok_or_else(|| PrintError::Invalid(format!("{fingerprint:?} is not a SHA-256 fingerprint (64 hex digits, colons optional)")))?;
    let key = if uri.contains("://") { IppUri::parse(uri)?.host_header() } else { uri.trim().to_string() };
    let mut t = trusted();
    if !t.iter().any(|(k, f)| *k == key && *f == fp) {
        t.push((key, fp));
    }
    Ok(())
}

/// Whether `s` is a SHA-256 fingerprint (`AB:CD:…`, colons optional).
pub fn is_fingerprint(s: &str) -> bool {
    parse_fingerprint(s).is_some()
}

/// `s` normalised as an upper-case, colon-separated SHA-256 fingerprint, or `None`.
#[cfg(not(target_arch = "wasm32"))]
fn parse_fingerprint(s: &str) -> Option<String> {
    lcc_net::Fingerprint::parse(s.trim()).map(|f| f.to_string())
}

/// `s` normalised as an upper-case, colon-separated SHA-256 fingerprint, or `None` (wasm builds
/// have no TLS client; the check matches the native one).
#[cfg(target_arch = "wasm32")]
fn parse_fingerprint(s: &str) -> Option<String> {
    let hex: String = s.trim().chars().filter(|c| *c != ':').collect();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let up = hex.to_ascii_uppercase();
    let pairs: Vec<&str> = (0..32).filter_map(|i| up.get(i * 2..i * 2 + 2)).collect();
    Some(pairs.join(":"))
}

/// Forget every trusted printer certificate, then trust `list` (`host:port`, fingerprint): what the
/// app loads from its settings. Returns how many unusable entries were skipped, each logged: those
/// printers ask to be trusted again.
pub fn set_trusted_certificates(list: &[(String, String)]) -> usize {
    trusted().clear();
    let mut skipped = 0;
    for (k, f) in list {
        if let Err(e) = trust_certificate(k, f) {
            log::warn!("a saved trusted certificate for {k} was not used: {e}");
            skipped += 1;
        }
    }
    skipped
}

/// The trusted printer certificates, including those trusted on first use (to save them).
pub fn trusted_certificates() -> Vec<(String, String)> {
    trusted().clone()
}

/// Trust an `ipps://` printer's certificate the first time it is seen (like an SSH host key),
/// remembering its fingerprint; a different certificate later is still refused.
pub fn set_trust_on_first_use(on: bool) {
    TOFU.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// What an HTTP status other than 200 means for printing.
#[cfg(not(target_arch = "wasm32"))]
fn http_refusal(status: u16) -> PrintError {
    let hint = match status {
        401 => ": it asks for a user name and password, which printing does not support",
        426 => ": it only takes encrypted connections, so use an ipps:// address",
        300..=399 => ": it redirects elsewhere, so use the address it redirects to",
        404 => ": nothing is at that address, so check the path",
        _ => "",
    };
    PrintError::Ipp(format!("printer answered HTTP {status}{hint}"))
}

/// One POST through `lcc-net` (HTTPS for `ipps`): the request, then the document. `extra`: fingerprints
/// trusted for this request only, besides the app's list.
#[cfg(not(target_arch = "wasm32"))]
fn post(u: &IppUri, msg: &Message, document: Vec<u8>, extra: &[String]) -> Result<Message> {
    use std::io::{Cursor, Read};
    let key = u.host_header();
    let mut trust = lcc_net::Trust::new();
    let mut pins: Vec<String> = trusted().iter().filter(|(k, _)| *k == key).map(|(_, f)| f.clone()).collect();
    pins.extend(extra.iter().cloned());
    for f in &pins {
        if let Some(fp) = lcc_net::Fingerprint::parse(f) {
            trust = trust.with_pinned(fp);
        }
    }
    // first use: only for a printer with no trusted certificate yet (a changed one is refused)
    if pins.is_empty() && TOFU.load(std::sync::atomic::Ordering::SeqCst) {
        let k = key.clone();
        trust = trust.with_tofu(std::sync::Arc::new(move |info: &lcc_net::CertInfo| {
            let mut t = trusted();
            if !t.iter().any(|(h, _)| *h == k) {
                t.push((k.clone(), info.fingerprint.to_string()));
            }
            true
        }));
    }
    let config = lcc_net::ClientConfig {
        connect_timeout: TIMEOUT,
        stall_timeout: TIMEOUT,
        max_redirects: 0,
        trust,
        max_body: MAX_RESPONSE as u64,
        ..lcc_net::ClientConfig::default()
    };
    let failed = |e: lcc_net::NetError| match e {
        lcc_net::NetError::UntrustedCertificate { fingerprint, .. } => PrintError::UntrustedCertificate { printer: key.clone(), fingerprint },
        e => PrintError::Ipp(format!("{key}: {e}")),
    };
    let client = lcc_net::Client::new(config).map_err(failed)?;
    let head = msg.encode()?;
    let len = (head.len() as u64).saturating_add(document.len() as u64);
    let body = Box::new(Cursor::new(head).chain(Cursor::new(document)));
    let url = format!("{}://{key}{}", if u.tls { "https" } else { "http" }, u.path);
    let resp = client.post_local(&url).identity_encoding().body_reader("application/ipp", body, len).send().map_err(failed)?;
    if resp.status != 200 {
        return Err(http_refusal(resp.status));
    }
    let bytes = resp.bytes().map_err(failed)?;
    Message::decode(&bytes)
}

#[cfg(target_arch = "wasm32")]
fn post(_: &IppUri, _: &Message, _: Vec<u8>, _: &[String]) -> Result<Message> {
    Err(PrintError::Ipp("printing to a printer is not available in the web app".into()))
}

/// Sends `msg` followed by `document` to `uri` and returns the parsed response.
pub fn send(uri: &str, msg: &Message, document: &[u8]) -> Result<Message> {
    send_pinned(uri, msg, document, &[])
}

/// [`send`], an `ipps://` printer also trusted when its certificate's SHA-256 fingerprint is one
/// of `pins` (`AB:CD:…`; trusted for this request only, never added to the app's list): what a
/// plug-in's own trusted certificates add.
pub fn send_pinned(uri: &str, msg: &Message, document: &[u8], pins: &[String]) -> Result<Message> {
    post(&IppUri::parse(uri)?, msg, document.to_vec(), pins)
}

/// A printer on a CUPS server.
#[derive(Clone, Debug, PartialEq)]
pub struct PrinterEntry {
    pub name: String,
    pub uri: String,
    pub info: String,
}

/// The printers a CUPS server shares (`server` = `host[:port]`, e.g. `localhost:631`).
pub fn cups_printers(server: &str) -> Result<Vec<PrinterEntry>> {
    let uri = format!("ipp://{server}/");
    let msg = Message::request(OP_CUPS_GET_PRINTERS, 1, &uri).with(
        V_KEYWORD,
        "requested-attributes",
        vec![Value::Text("printer-name".into()), Value::Text("printer-uri-supported".into()), Value::Text("printer-info".into())],
    );
    let resp = send(&uri, &msg, &[])?;
    if !resp.is_success() {
        return Err(refused("CUPS-Get-Printers", &resp));
    }
    Ok(resp
        .groups
        .iter()
        .filter(|g| g.tag == TAG_PRINTER)
        .filter_map(|g| {
            let name = g.get("printer-name")?.values.first()?.as_str()?.to_string();
            let uri = g
                .get("printer-uri-supported")
                .and_then(|a| a.values.first())
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("ipp://{server}/printers/{name}"));
            let info = g.get("printer-info").and_then(|a| a.values.first()).and_then(Value::as_str).unwrap_or("").to_string();
            Some(PrinterEntry { name, uri, info })
        })
        .collect())
}

/// A paper size a printer offers.
#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    /// PWG name (`na_letter_8.5x11in`) or the size in hundredths of millimetres.
    pub name: String,
    pub size: Size,
    /// Unprintable margins (points): top, right, bottom, left.
    pub margins: [f32; 4],
}

/// What a printer reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrinterInfo {
    pub name: String,
    /// 3 idle, 4 processing, 5 stopped.
    pub state: i32,
    pub formats: Vec<String>,
    pub media: Vec<Media>,
    pub media_default: Option<String>,
    /// The printer's own options: what it offers and what it uses when the job doesn't say.
    pub options: PrinterOptions,
}

/// The driver options a printer offers (keywords as the printer names them).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrinterOptions {
    /// `media-type-supported`: paper types (`stationery`, `photographic-glossy`, …).
    pub media_types: Vec<String>,
    pub media_type_default: Option<String>,
    /// `media-source-supported`: trays (`auto`, `main`, `manual`, `tray-2`, …).
    pub media_sources: Vec<String>,
    pub media_source_default: Option<String>,
    /// `print-quality-supported`: 3 draft, 4 normal, 5 high.
    pub qualities: Vec<i32>,
    pub quality_default: Option<i32>,
    /// `sides-supported`: `one-sided`, `two-sided-long-edge`, `two-sided-short-edge`.
    pub sides: Vec<String>,
    pub sides_default: Option<String>,
}

/// The printer options a job asks for; `None` leaves each to the printer's default.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DriverOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_source: Option<String>,
    /// 3 draft, 4 normal, 5 high.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub print_quality: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sides: Option<String>,
}

impl DriverOptions {
    pub fn is_empty(&self) -> bool {
        *self == DriverOptions::default()
    }

    /// These options with those `printer` doesn't offer removed, and one warning for each.
    /// A printer that lists nothing for an option is sent it anyway (it may still know it).
    pub fn supported_by(&self, printer: &PrinterOptions) -> (DriverOptions, Vec<String>) {
        let mut warnings = Vec::new();
        // a list that was cut short can't say what the printer does not offer
        let mut keep = |v: &Option<String>, list: &[String], what: &str| match v {
            Some(k) if !list.is_empty() && list.len() < MAX_CHOICES && !list.iter().any(|x| x == k) => {
                warnings.push(format!("the printer offers no {what} {k:?}; its default is used"));
                None
            }
            other => other.clone(),
        };
        let media_type = keep(&self.media_type, &printer.media_types, "paper type");
        let media_source = keep(&self.media_source, &printer.media_sources, "paper tray");
        let sides = keep(&self.sides, &printer.sides, "two-sided setting");
        let print_quality = match self.print_quality {
            Some(q) if !printer.qualities.is_empty() && !printer.qualities.contains(&q) => {
                warnings.push(format!("the printer offers no print quality {q}; its default is used"));
                None
            }
            q => q,
        };
        (DriverOptions { media_type, media_source, print_quality, sides }, warnings)
    }

    /// The job attributes for these options and the paper `media` (PWG 5100.7: media-col, print-quality,
    /// sides). Keywords with characters a keyword can't have are left out.
    fn job_attributes(&self, media: Option<[i32; 2]>) -> Vec<Attribute> {
        let ok = |k: &&String| is_keyword(k);
        let mut out = Vec::new();
        let mut col = Vec::new();
        if let Some([x, y]) = media {
            let size = vec![("x-dimension".to_string(), vec![Value::Int(x)]), ("y-dimension".to_string(), vec![Value::Int(y)])];
            col.push(("media-size".to_string(), vec![Value::Collection(size)]));
        }
        if let Some(t) = self.media_type.as_ref().filter(ok) {
            col.push(("media-type".to_string(), vec![Value::Text(t.clone())]));
        }
        if let Some(t) = self.media_source.as_ref().filter(ok) {
            col.push(("media-source".to_string(), vec![Value::Text(t.clone())]));
        }
        if !col.is_empty() {
            out.push(Attribute { tag: V_BEG_COLLECTION, name: "media-col".into(), values: vec![Value::Collection(col)] });
        }
        if let Some(q) = self.print_quality.filter(|q| QUALITIES.contains(q)) {
            out.push(Attribute { tag: V_ENUM, name: "print-quality".into(), values: vec![Value::Int(q)] });
        }
        if let Some(sd) = self.sides.as_ref().filter(ok) {
            out.push(Attribute { tag: V_KEYWORD, name: "sides".into(), values: vec![Value::Text(sd.clone())] });
        }
        out
    }
}

/// A print quality's name.
pub fn quality_label(q: i32) -> &'static str {
    match q {
        3 => "Draft",
        4 => "Normal",
        5 => "High",
        _ => "Unknown",
    }
}

impl PrinterInfo {
    /// Whether the printer takes `mime` directly.
    pub fn accepts(&self, mime: &str) -> bool {
        self.formats.iter().any(|f| f.eq_ignore_ascii_case(mime) || f.eq_ignore_ascii_case("application/octet-stream"))
    }
}

/// Size of a PWG 5101.1 self-describing media name (`iso_a4_210x297mm`, `na_letter_8.5x11in`).
pub fn pwg_media_size(name: &str) -> Option<Size> {
    let dims = name.rsplit('_').next()?;
    let (nums, unit) = if let Some(d) = dims.strip_suffix("mm") { (d, 72.0 / 25.4) } else { (dims.strip_suffix("in")?, 72.0) };
    let (w, h) = nums.split_once('x')?;
    let (w, h) = (w.parse::<f32>().ok()?, h.parse::<f32>().ok()?);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && w < 10_000.0 && h < 10_000.0).then(|| Size::new(w * unit, h * unit))
}

/// Get-Printer-Attributes: formats, media sizes and margins.
pub fn printer_info(uri: &str) -> Result<PrinterInfo> {
    printer_info_pinned(uri, &[])
}

/// [`printer_info`] with certificates trusted for this request only ([`send_pinned`]).
pub fn printer_info_pinned(uri: &str, pins: &[String]) -> Result<PrinterInfo> {
    let req = [
        "printer-name",
        "printer-state",
        "document-format-supported",
        "media-supported",
        "media-default",
        "media-col-database",
        "media-bottom-margin-supported",
        "media-left-margin-supported",
        "media-right-margin-supported",
        "media-top-margin-supported",
        "media-type-supported",
        "media-source-supported",
        "media-col-default",
        "print-quality-supported",
        "print-quality-default",
        "sides-supported",
        "sides-default",
    ];
    let msg = Message::request(OP_GET_PRINTER_ATTRIBUTES, 1, uri).with(
        V_KEYWORD,
        "requested-attributes",
        req.iter().map(|s| Value::Text((*s).into())).collect(),
    );
    let resp = send_pinned(uri, &msg, &[], pins)?;
    if !resp.is_success() {
        return Err(refused("Get-Printer-Attributes", &resp));
    }
    Ok(parse_printer_info(&resp))
}

/// [`PrinterInfo`] from a Get-Printer-Attributes response.
pub fn parse_printer_info(resp: &Message) -> PrinterInfo {
    // hundredths of mm → points
    let hmm = |v: i32| v as f32 / 100.0 * 72.0 / 25.4;
    let strs = |n: &str| -> Vec<String> {
        resp.attr(TAG_PRINTER, n).map(|a| a.values.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    };
    let first_int = |n: &str| resp.attr(TAG_PRINTER, n).and_then(|a| a.values.iter().filter_map(Value::as_int).min());
    // The supported values are the margins a job may ask for, 0 (borderless) among them. No job here asks to be
    // borderless, so the paper's unprintable edge is the smallest real one.
    let margin = |n: &str| {
        let values = resp.attr(TAG_PRINTER, n).map(|a| a.values.iter().filter_map(Value::as_int));
        values.and_then(|v| v.filter(|&v| v > 0).min()).map_or(0.0, hmm)
    };
    let default_margins = [
        margin("media-top-margin-supported"),
        margin("media-right-margin-supported"),
        margin("media-bottom-margin-supported"),
        margin("media-left-margin-supported"),
    ];
    let mut media: Vec<Media> = Vec::new();
    if let Some(db) = resp.attr(TAG_PRINTER, "media-col-database") {
        for col in &db.values {
            let Some(size) = col.member("media-size") else { continue };
            let (Some(x), Some(y)) = (size.member("x-dimension").and_then(Value::as_int), size.member("y-dimension").and_then(Value::as_int)) else {
                continue;
            };
            if x <= 0 || y <= 0 {
                continue;
            }
            let m = |n: &str| col.member(n).and_then(Value::as_int).map(hmm);
            let margins = [
                m("media-top-margin").unwrap_or(default_margins[0]),
                m("media-right-margin").unwrap_or(default_margins[1]),
                m("media-bottom-margin").unwrap_or(default_margins[2]),
                m("media-left-margin").unwrap_or(default_margins[3]),
            ];
            let name = col
                .member("media-key")
                .or_else(|| col.member("media-size-name"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{x}x{y}"));
            let entry = Media { name, size: Size::new(hmm(x), hmm(y)), margins };
            // a printer lists a paper once per way of printing on it: the bordered one is the one a job gets
            match media.iter_mut().find(|m| m.name == entry.name && m.size == entry.size) {
                Some(m) if m.margins.iter().sum::<f32>() < margins.iter().sum::<f32>() => *m = entry,
                Some(_) => {}
                None => media.push(entry),
            }
        }
    }
    for name in strs("media-supported") {
        // `custom_min_…` and `custom_max_…` are the limits of custom paper, not paper
        if name.starts_with("custom_min_") || name.starts_with("custom_max_") || media.iter().any(|m| m.name == name) {
            continue;
        }
        if let Some(size) = pwg_media_size(&name) {
            media.push(Media { name, size, margins: default_margins });
        }
    }
    PrinterInfo {
        name: strs("printer-name").into_iter().next().unwrap_or_default(),
        state: first_int("printer-state").unwrap_or(0),
        formats: strs("document-format-supported"),
        media,
        media_default: strs("media-default").into_iter().next(),
        options: parse_printer_options(resp),
    }
}

/// [`PrinterOptions`] from a Get-Printer-Attributes response.
pub fn parse_printer_options(resp: &Message) -> PrinterOptions {
    let strs = |n: &str| -> Vec<String> {
        resp.attr(TAG_PRINTER, n).map(|a| a.values.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    };
    let ints = |n: &str| -> Vec<i32> { resp.attr(TAG_PRINTER, n).map(|a| a.values.iter().filter_map(Value::as_int).collect()).unwrap_or_default() };
    let col_default = |member: &str| {
        resp.attr(TAG_PRINTER, "media-col-default")
            .and_then(|a| a.values.first())
            .and_then(|c| c.member(member))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let cap = |mut v: Vec<String>| {
        v.truncate(MAX_CHOICES);
        v
    };
    let mut qualities: Vec<i32> = Vec::new();
    for q in ints("print-quality-supported") {
        if QUALITIES.contains(&q) && !qualities.contains(&q) {
            qualities.push(q);
        }
    }
    PrinterOptions {
        media_types: cap(strs("media-type-supported")),
        media_type_default: col_default("media-type"),
        media_sources: cap(strs("media-source-supported")),
        media_source_default: col_default("media-source"),
        qualities,
        quality_default: ints("print-quality-default").into_iter().next(),
        sides: cap(strs("sides-supported")),
        sides_default: strs("sides-default").into_iter().next(),
    }
}

/// Print-Job: sends `document` (`format` = `application/pdf` or `image/jpeg`); returns the job id (0 when the
/// printer gave none).
pub fn print_job(uri: &str, user: &str, job_name: &str, format: &str, copies: u32, document: &[u8]) -> Result<i32> {
    let driver = DriverOptions::default();
    let ticket = JobTicket { user, name: job_name, format, copies, driver: &driver, media: None };
    Ok(print_job_pinned(uri, &ticket, document.to_vec(), &[])?.job)
}

/// Who sends a Print-Job, what it is called, its format (`application/pdf`, `image/jpeg`), copies
/// (1-999), the printer's own options and the paper to print on.
#[derive(Clone, Copy, Debug)]
pub struct JobTicket<'a> {
    pub user: &'a str,
    pub name: &'a str,
    pub format: &'a str,
    pub copies: u32,
    pub driver: &'a DriverOptions,
    /// The paper's width and length in hundredths of a millimetre; `None` leaves the printer's default.
    pub media: Option<[i32; 2]>,
}

/// A Print-Job the printer took.
#[derive(Clone, Debug, PartialEq)]
pub struct Accepted {
    /// The printer's job id (0 when it gave none).
    pub job: i32,
    /// What was not sent or not honoured as asked.
    pub warnings: Vec<String>,
}

/// Print-Job, with certificates trusted for this request only ([`send_pinned`]). Names longer than IPP carries are
/// cut, with a warning.
pub fn print_job_pinned(uri: &str, t: &JobTicket<'_>, document: Vec<u8>, pins: &[String]) -> Result<Accepted> {
    let JobTicket { user, name: job_name, format, copies, driver, media } = *t;
    if format.len() > MAX_NAME {
        return Err(PrintError::Invalid("the document format's name is too long".into()));
    }
    let mut warnings = Vec::new();
    let mut fit = |s: &str, what: &str| {
        let cut = clip(s, MAX_NAME);
        if cut.len() < s.len() {
            warnings.push(format!("the {what} was cut to {MAX_NAME} bytes"));
        }
        Value::Text(cut.into())
    };
    let user = fit(user, "user name");
    let job_name = fit(job_name, "job name");
    let mut msg = Message::request(OP_PRINT_JOB, 1, uri)
        .with(V_NAME_WO_LANG, "requesting-user-name", vec![user])
        .with(V_NAME_WO_LANG, "job-name", vec![job_name])
        .with(V_MIME, "document-format", vec![Value::Text(format.into())]);
    let mut job = driver.job_attributes(media);
    let copies = lcc_winspool::clamp_copies(copies);
    if copies > 1 {
        job.insert(0, Attribute { tag: V_INTEGER, name: "copies".into(), values: vec![Value::Int(i32::try_from(copies).unwrap_or(1))] });
    }
    if !job.is_empty() {
        msg.groups.push(Group { tag: TAG_JOB, attrs: job });
    }
    let resp = post(&IppUri::parse(uri)?, &msg, document, pins)?;
    if !resp.is_success() {
        return Err(refused("Print-Job", &resp));
    }
    warnings.extend(ignored_settings(&resp));
    let job = resp.attr(TAG_JOB, "job-id").and_then(|a| a.values.first()).and_then(Value::as_int).unwrap_or(0);
    Ok(Accepted { job, warnings })
}

/// What a successful response says the printer did not do as asked: the unsupported-attributes group, and the
/// statuses 0x0001 (ignored or substituted attributes) and 0x0002 (conflicting attributes).
fn ignored_settings(resp: &Message) -> Option<String> {
    let names: Vec<&str> = resp.groups.iter().filter(|g| g.tag == TAG_UNSUPPORTED).flat_map(|g| &g.attrs).map(|a| a.name.as_str()).collect();
    if names.is_empty() && !matches!(resp.code, 0x0001 | 0x0002) {
        return None;
    }
    let what = if names.is_empty() { String::new() } else { format!(": {}", clip(&names.join(", "), MAX_NAME)) };
    Some(format!("the printer ignored or changed some of the job's settings{what}"))
}

/// What a printer says about a job (Get-Job-Attributes).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobState {
    /// RFC 8011 job-state: 3 pending, 4 held, 5 processing, 6 stopped, 7 canceled, 8 aborted, 9 completed.
    pub state: i32,
    pub reasons: Vec<String>,
    pub message: String,
}

impl JobState {
    pub const PENDING: i32 = 3;
    pub const CANCELED: i32 = 7;
    pub const ABORTED: i32 = 8;
    pub const COMPLETED: i32 = 9;

    /// Canceled, aborted or completed: the job will not change any more.
    pub fn is_final(&self) -> bool {
        self.state >= JobState::CANCELED
    }

    /// A short word for the state.
    pub fn label(&self) -> &'static str {
        match self.state {
            3 => "pending",
            4 => "held",
            5 => "processing",
            6 => "stopped",
            7 => "canceled",
            8 => "aborted",
            9 => "completed",
            _ => "unknown",
        }
    }
}

/// Get-Job-Attributes: the state of job `job_id` on the printer at `uri`.
pub fn job_state(uri: &str, user: &str, job_id: i32) -> Result<JobState> {
    job_state_pinned(uri, user, job_id, &[])
}

/// [`job_state`] with certificates trusted for this request only ([`send_pinned`]).
pub fn job_state_pinned(uri: &str, user: &str, job_id: i32, pins: &[String]) -> Result<JobState> {
    let msg = Message::request(OP_GET_JOB_ATTRIBUTES, 1, uri)
        .with(V_INTEGER, "job-id", vec![Value::Int(job_id)])
        .with(V_NAME_WO_LANG, "requesting-user-name", vec![Value::Text(user.into())])
        .with(
            V_KEYWORD,
            "requested-attributes",
            vec![Value::Text("job-state".into()), Value::Text("job-state-reasons".into()), Value::Text("job-state-message".into())],
        );
    let resp = send_pinned(uri, &msg, &[], pins)?;
    if !resp.is_success() {
        return Err(refused("Get-Job-Attributes", &resp));
    }
    Ok(parse_job_state(&resp))
}

/// [`JobState`] from a Get-Job-Attributes response.
pub fn parse_job_state(resp: &Message) -> JobState {
    let strs = |n: &str| -> Vec<String> {
        resp.attr(TAG_JOB, n).map(|a| a.values.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    };
    JobState {
        state: resp.attr(TAG_JOB, "job-state").and_then(|a| a.values.first()).and_then(Value::as_int).unwrap_or(0),
        reasons: strs("job-state-reasons"),
        message: strs("job-state-message").into_iter().next().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn printer_response() -> Message {
        let size = Value::Collection(vec![("x-dimension".into(), vec![Value::Int(21000)]), ("y-dimension".into(), vec![Value::Int(29700)])]);
        let col = Value::Collection(vec![
            ("media-key".into(), vec![Value::Text("iso_a4_210x297mm".into())]),
            ("media-size".into(), vec![size]),
            ("media-top-margin".into(), vec![Value::Int(500)]),
        ]);
        let printer = Group {
            tag: TAG_PRINTER,
            attrs: vec![
                Attribute { tag: V_NAME_WO_LANG, name: "printer-name".into(), values: vec![Value::Text("PDF".into())] },
                Attribute { tag: V_ENUM, name: "printer-state".into(), values: vec![Value::Int(3)] },
                Attribute {
                    tag: V_MIME,
                    name: "document-format-supported".into(),
                    values: vec![Value::Text("application/pdf".into()), Value::Text("image/jpeg".into())],
                },
                Attribute {
                    tag: V_KEYWORD,
                    name: "media-supported".into(),
                    values: vec![Value::Text("na_letter_8.5x11in".into()), Value::Text("iso_a4_210x297mm".into())],
                },
                Attribute { tag: V_INTEGER, name: "media-left-margin-supported".into(), values: vec![Value::Int(635), Value::Int(0)] },
                Attribute { tag: V_BEG_COLLECTION, name: "media-col-database".into(), values: vec![col] },
            ],
        };
        let mut m = Message::request(0, 1, "ipp://x/");
        m.code = 0;
        m.groups.push(printer);
        m
    }

    #[test]
    fn encode_decode_round_trip_with_collections() {
        let m = printer_response();
        let back = Message::decode(&m.encode().unwrap()).unwrap();
        assert_eq!(back.groups.len(), 2);
        let info = parse_printer_info(&back);
        assert_eq!(info.name, "PDF");
        assert!(info.accepts("image/jpeg"));
        assert_eq!(info.media.len(), 2);
        let a4 = info.media.iter().find(|m| m.name.starts_with("iso_a4")).unwrap();
        assert!((a4.size.w - 595.3).abs() < 0.5);
        assert!((a4.margins[0] - 14.17).abs() < 0.1);
        // borderless is one of the supported margins, but the job does not ask for it: the smallest real one
        assert!((a4.margins[3] - 18.0).abs() < 0.01, "{:?}", a4.margins);
        let letter = info.media.iter().find(|m| m.name.starts_with("na_letter")).unwrap();
        assert_eq!(letter.size, Size::new(612.0, 792.0));
    }

    #[test]
    fn hostile_messages_are_errors() {
        let good = printer_response().encode().unwrap();
        for cut in [0, 3, 9, 20, good.len() / 2, good.len() - 1] {
            assert!(Message::decode(&good[..cut]).is_err(), "cut {cut}");
        }
        // a value claiming 65535 bytes
        let mut m = good[..8].to_vec();
        m.extend_from_slice(&[TAG_PRINTER, V_INTEGER, 0, 1, b'a', 0xff, 0xff, 1]);
        assert!(Message::decode(&m).is_err());
        assert!(pwg_media_size("custom_x_1e30x5in").is_none());
        assert!(pwg_media_size("garbage").is_none());
    }

    #[test]
    fn uris() {
        assert_eq!(
            IppUri::parse("ipp://localhost/printers/PDF").unwrap(),
            IppUri { host: "localhost".into(), port: 631, path: "/printers/PDF".into(), tls: false }
        );
        assert_eq!(IppUri::parse("ipp://[::1]:8631/ipp/print").unwrap().port, 8631);
        let u = IppUri::parse("ipps://h/p").unwrap();
        assert!(u.tls && u.port == 631);
        assert!(!IppUri::parse("ipp://h/p").unwrap().tls);
        assert!(IppUri::parse("ipp://h:99999/p").is_err());
        for bare in ["ipp://::1/p", "ipp://fe80::2:631/p"] {
            assert!(IppUri::parse(bare).is_err(), "{bare}");
        }
        assert_eq!(IppUri::parse("ipp://[::1]/p").map(|u| (u.host, u.port)), Ok(("::1".to_string(), 631)));
        assert!(IppUri::parse("ftp://h").is_err());
        assert!(IppUri::parse("ipp://h/a b").is_err());
    }

    /// A fake printer: answers one request with `reply`, returns what it received.
    fn fake_printer(reply: Message) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 65536];
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&got[..end]).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")))
                        .map(|(_, v)| v.trim().parse().unwrap())
                        .unwrap();
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let body = reply.encode().unwrap();
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
            let _ = s.write_all(&body);
            got
        });
        (format!("ipp://127.0.0.1:{port}/printers/Test"), h)
    }

    #[test]
    fn print_job_reaches_a_printer() {
        let mut reply = Message::request(0, 1, "ipp://x/");
        reply.code = 0;
        reply.groups.push(Group { tag: TAG_JOB, attrs: vec![Attribute { tag: V_INTEGER, name: "job-id".into(), values: vec![Value::Int(42)] }] });
        let (uri, h) = fake_printer(reply);
        let id = print_job(&uri, "me", "Print", "application/pdf", 2, b"%PDF-1.7 test").unwrap();
        assert_eq!(id, 42);
        let got = h.join().unwrap();
        let end = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        assert!(got.starts_with(b"POST /printers/Test HTTP/1.1"));
        let req = Message::decode(&got[end + 4..]).unwrap();
        assert_eq!(req.code, OP_PRINT_JOB);
        assert_eq!(req.attr(TAG_OPERATION, "document-format").unwrap().values[0], Value::Text("application/pdf".into()));
        assert_eq!(req.attr(TAG_JOB, "copies").unwrap().values[0], Value::Int(2));
        assert!(got.ends_with(b"%PDF-1.7 test"));
    }

    #[test]
    fn printer_attributes_and_refusals() {
        let (uri, h) = fake_printer(printer_response());
        let info = printer_info(&uri).unwrap();
        assert_eq!(info.state, 3);
        h.join().unwrap();
        let mut refuse = Message::request(0, 1, "ipp://x/");
        refuse.code = 0x040A; // client-error-document-format-not-supported
        let (uri, h) = fake_printer(refuse);
        assert!(print_job(&uri, "me", "x", "image/jpeg", 1, b"x").is_err());
        h.join().unwrap();
        // nobody listening
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        assert!(printer_info(&format!("ipp://127.0.0.1:{port}/p")).is_err());
    }

    fn job_reply(code: u16, groups: Vec<Group>) -> Message {
        let mut m = Message::request(0, 1, "ipp://x/");
        m.code = code;
        m.groups.extend(groups);
        m
    }

    fn job_group(id: i32) -> Group {
        Group { tag: TAG_JOB, attrs: vec![Attribute { tag: V_INTEGER, name: "job-id".into(), values: vec![Value::Int(id)] }] }
    }

    /// The request a fake printer received, with the document after it.
    fn request_of(got: &[u8]) -> (Message, Vec<u8>) {
        let end = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let (m, at) = Message::decode_prefix(&got[end..]).unwrap();
        (m, got[end + at..].to_vec())
    }

    /// Sends one Print-Job to a printer answering `reply`: what it took and what was sent.
    fn print_with(reply: Message, ticket: JobTicket<'_>) -> (Result<Accepted>, Message, Vec<u8>) {
        let (uri, h) = fake_printer(reply);
        let r = print_job_pinned(&uri, &ticket, b"%PDF doc".to_vec(), &[]);
        let (m, doc) = request_of(&h.join().unwrap());
        (r, m, doc)
    }

    fn ticket<'a>(driver: &'a DriverOptions) -> JobTicket<'a> {
        JobTicket { user: "me", name: "Print", format: "application/pdf", copies: 1, driver, media: None }
    }

    /// Each attribute goes with the value tag IPP gives it: a real printer refuses an integer where it wants an
    /// enum, or a name where it wants a keyword.
    #[test]
    fn a_print_job_is_tagged_as_ipp_requires() {
        let driver = DriverOptions {
            media_type: Some("stationery".into()),
            media_source: Some("main".into()),
            print_quality: Some(5),
            sides: Some("one-sided".into()),
        };
        let t = JobTicket { copies: 3, media: Some([21000, 29700]), ..ticket(&driver) };
        let (r, m, doc) = print_with(job_reply(0, vec![job_group(42)]), t);
        assert_eq!(r.unwrap(), Accepted { job: 42, warnings: vec![] });
        assert_eq!(doc, b"%PDF doc");
        assert_eq!((m.version, m.code), ((1, 1), OP_PRINT_JOB));
        let tags: Vec<(u8, &str, u8)> = m.groups.iter().flat_map(|g| g.attrs.iter().map(|a| (g.tag, a.name.as_str(), a.tag))).collect();
        assert_eq!(
            tags,
            [
                (TAG_OPERATION, "attributes-charset", 0x47),
                (TAG_OPERATION, "attributes-natural-language", 0x48),
                (TAG_OPERATION, "printer-uri", 0x45),
                (TAG_OPERATION, "requesting-user-name", 0x42),
                (TAG_OPERATION, "job-name", 0x42),
                (TAG_OPERATION, "document-format", 0x49),
                (TAG_JOB, "copies", 0x21),
                (TAG_JOB, "media-col", 0x34),
                (TAG_JOB, "print-quality", 0x23),
                (TAG_JOB, "sides", 0x44),
            ]
        );
        let col = &m.attr(TAG_JOB, "media-col").unwrap().values[0];
        let size = col.member("media-size").unwrap();
        assert_eq!((size.member("x-dimension"), size.member("y-dimension")), (Some(&Value::Int(21000)), Some(&Value::Int(29700))));
        assert_eq!(col.member("media-type"), Some(&Value::Text("stationery".into())));
        assert_eq!(col.member("media-source"), Some(&Value::Text("main".into())));
    }

    #[test]
    fn a_refusal_carries_the_printers_own_words() {
        let mut resp = Message { code: 0x0507, ..Message::request(OP_GET_JOB_ATTRIBUTES, 1, "ipp://h") };
        resp.groups.clear();
        assert_eq!(refused("Print-Job", &resp), PrintError::Ipp("Print-Job failed: status 0x0507".into()));
        let why = Attribute { tag: V_TEXT_WO_LANG, name: "status-message".into(), values: vec![Value::Text("too busy".repeat(100))] };
        resp.groups.push(Group { tag: TAG_OPERATION, attrs: vec![why] });
        let said = refused("Get-Job-Attributes", &resp).to_string();
        assert!(said.starts_with("printer: Get-Job-Attributes failed: status 0x0507 too busy"), "{said}");
        assert!(said.len() < 350, "{}", said.len());
    }

    #[test]
    fn copies_are_sent_only_above_one_and_stop_at_999() {
        let none = DriverOptions::default();
        for (asked, sent) in [(0, None), (1, None), (2, Some(2)), (999, Some(999)), (1000, Some(999)), (u32::MAX, Some(999))] {
            let (r, m, _) = print_with(job_reply(0, vec![job_group(1)]), JobTicket { copies: asked, ..ticket(&none) });
            r.unwrap();
            assert_eq!(m.attr(TAG_JOB, "copies").and_then(|a| a.values[0].as_int()), sent, "{asked} copies");
            assert_eq!(m.groups.iter().any(|g| g.tag == TAG_JOB), sent.is_some(), "no empty job group");
        }
    }

    #[test]
    fn names_longer_than_ipp_carries_are_cut_at_a_character_and_said() {
        let none = DriverOptions::default();
        // a two-byte character straddles byte 255 in the last of these
        for (name, kept, cut) in
            [("n".repeat(254), 254, false), ("n".repeat(255), 255, false), ("n".repeat(256), 255, true), (format!("{}é", "n".repeat(254)), 254, true)]
        {
            let t = JobTicket { name: &name, user: &name, ..ticket(&none) };
            let (r, m, _) = print_with(job_reply(0, vec![job_group(1)]), t);
            for n in ["job-name", "requesting-user-name"] {
                let got = m.attr(TAG_OPERATION, n).unwrap().values[0].as_str().unwrap().to_string();
                assert_eq!(got.len(), kept, "{n} of {} bytes", name.len());
                assert!(name.starts_with(&got));
            }
            assert_eq!(r.unwrap().warnings.len(), if cut { 2 } else { 0 });
        }
        assert_eq!(clip("é", 1), "");
        assert_eq!(clip("abc", 9), "abc");
        let long = "f".repeat(256);
        assert!(print_job("ipp://127.0.0.1:9/p", "u", "n", &long, 1, b"x").is_err_and(|e| e.to_string().contains("format")));
    }

    #[test]
    fn a_field_too_long_for_ipp_is_an_error_not_a_cut() {
        let with = |n: usize| Message::request(0, 1, "ipp://x/").with(V_KEYWORD, "k", vec![Value::Text("v".repeat(n))]).encode();
        assert!(with(65_535).is_ok());
        assert!(with(65_536).is_err());
    }

    #[test]
    fn settings_a_printer_ignores_are_said() {
        let none = DriverOptions::default();
        for code in [0, 0x0003, 0x00FF] {
            let (r, ..) = print_with(job_reply(code, vec![job_group(1)]), ticket(&none));
            assert_eq!(r.unwrap().warnings, Vec::<String>::new(), "status {code:#06x}");
        }
        for code in [0x0001, 0x0002] {
            let (r, ..) = print_with(job_reply(code, vec![job_group(1)]), ticket(&none));
            assert_eq!(r.unwrap().warnings.len(), 1, "status {code:#06x}");
        }
        let unsupported = Group {
            tag: TAG_UNSUPPORTED,
            attrs: ["copies", "sides"].map(|n| Attribute { tag: 0x10, name: n.into(), values: vec![Value::Other(0x10, vec![])] }).to_vec(),
        };
        let (r, ..) = print_with(job_reply(0, vec![unsupported, job_group(7)]), ticket(&none));
        let a = r.unwrap();
        assert_eq!(a.job, 7);
        assert!(a.warnings.len() == 1 && a.warnings[0].ends_with(": copies, sides"), "{:?}", a.warnings);
        // no job id: taken, with nothing to follow
        let (r, ..) = print_with(job_reply(0, vec![]), ticket(&none));
        assert_eq!(r.unwrap().job, 0);
        for code in [0x0100, 0x0400, 0x0507] {
            let (r, ..) = print_with(job_reply(code, vec![job_group(1)]), ticket(&none));
            assert!(r.is_err_and(|e| e.to_string().contains(&format!("0x{code:04x}"))), "status {code:#06x}");
        }
    }

    #[test]
    fn a_job_stops_changing_from_state_7() {
        let is_final = |state| JobState { state, ..JobState::default() }.is_final();
        assert!(!is_final(0) && !is_final(6));
        assert!(is_final(7) && is_final(8) && is_final(9));
    }

    /// Collections nest to [`MAX_DEPTH`] and no deeper; the message is well formed either way, so it is the depth
    /// that is refused.
    #[test]
    fn collections_nest_only_so_deep() {
        let nested = |depth: usize| {
            let mut v = Value::Int(1);
            for _ in 0..depth {
                v = Value::Collection(vec![("m".into(), vec![v])]);
            }
            let m =
                job_reply(0, vec![Group { tag: TAG_PRINTER, attrs: vec![Attribute { tag: V_BEG_COLLECTION, name: "c".into(), values: vec![v] }] }]);
            Message::decode(&m.encode().unwrap())
        };
        assert!(nested(MAX_DEPTH).is_ok());
        let e = nested(MAX_DEPTH + 1).unwrap_err().to_string();
        assert!(e.contains("nested too deeply"), "{e}");
    }

    /// The count of things in a message is bounded, not only its bytes.
    #[test]
    fn a_message_of_too_many_values_is_refused() {
        // header, one group, one attribute, then `more` additional empty values of five bytes each
        let message = |more: usize| {
            let mut b = vec![1, 1, 0, 0, 0, 0, 0, 1, TAG_PRINTER, V_KEYWORD, 0, 1, b'k', 0, 0];
            b.extend([V_KEYWORD, 0, 0, 0, 0].repeat(more));
            b.push(TAG_END);
            b
        };
        // the three operation-free items: the group, the attribute's first value, and the rest
        assert!(Message::decode(&message(MAX_VALUES - 2)).is_ok());
        let e = Message::decode(&message(MAX_VALUES - 1)).unwrap_err().to_string();
        assert!(e.contains("too many"), "{e}");
        let mut groups = vec![1, 1, 0, 0, 0, 0, 0, 1];
        groups.extend([TAG_PRINTER].repeat(MAX_VALUES + 1));
        groups.push(TAG_END);
        assert!(Message::decode(&groups).is_err());
    }

    #[test]
    fn odd_messages_are_read_or_refused_as_pinned() {
        let body = |rest: &[u8]| {
            let mut b = vec![1, 1, 0, 0, 0, 0, 0, 1];
            b.extend_from_slice(rest);
            b.push(TAG_END);
            Message::decode(&b)
        };
        assert!(body(&[V_INTEGER, 0, 1, b'a', 0, 4, 0, 0, 0, 1]).is_err(), "an attribute before any group");
        assert!(body(&[TAG_PRINTER, V_INTEGER, 0, 0, 0, 4, 0, 0, 0, 1]).is_err(), "another value of no attribute");
        assert!(body(&[TAG_PRINTER, V_INTEGER, 0, 1, b'a', 0, 3, 0, 0, 1]).is_err(), "a three-byte integer");
        // textWithLanguage: the language "en", then the text "Paper"
        let m = body(&[TAG_PRINTER, 0x36, 0, 1, b'n', 0, 11, 0, 2, b'e', b'n', 0, 5, b'P', b'a', b'p', b'e', b'r']).unwrap();
        assert_eq!(m.attr(TAG_PRINTER, "n").unwrap().values[0], Value::Text("Paper".into()));
        assert!(body(&[TAG_PRINTER, 0x35, 0, 1, b'n', 0, 4, 0, 2, b'e', b'n']).is_err(), "no text after the language");
    }

    #[test]
    fn uris_at_their_edges() {
        let port = |u: &str| IppUri::parse(u).map(|u| u.port).ok();
        // no port is IPP's, whatever the scheme (saved printer addresses depend on it)
        for u in ["ipp://h/p", "IPP://h/p", "http://h/p", "https://h/p", "ipps://[::1]/p"] {
            assert_eq!(port(u), Some(631), "{u}");
        }
        assert_eq!(port("ipp://h:65535/p"), Some(65_535));
        assert_eq!(port("ipp://h:1/p"), Some(1));
        for bad in
            ["ipp://h:0/p", "ipp://h:65536/p", "ipp://h:/p", "ipp://:631/p", "ipp://[::1]x/p", "ipp://[::1/p", "ipp:/h", "HP://x", r"  \\server\p "]
        {
            assert!(IppUri::parse(bad).is_err(), "{bad:?}");
        }
        assert!(IppUri::parse("HTTPS://h/p").unwrap().tls);
        let long = |n: usize| format!("ipp://h/{}", "p".repeat(n - "ipp://h/".len()));
        assert!(IppUri::parse(&long(1023)).is_ok());
        assert!(IppUri::parse(&long(1024)).is_err());
        // the printer's address goes out without the blanks around it
        let m = Message::request(0, 1, "  ipp://h/p \n");
        assert_eq!(m.attr(TAG_OPERATION, "printer-uri").unwrap().values[0], Value::Text("ipp://h/p".into()));
    }

    #[test]
    fn paper_names_give_their_size() {
        let size = |n: &str| pwg_media_size(n).map(|s| (s.w, s.h));
        let a4 = size("iso_a4_210x297mm").unwrap();
        assert!((a4.0 - 595.276).abs() < 0.01 && (a4.1 - 841.89).abs() < 0.01, "{a4:?}");
        assert_eq!(size("na_letter_8.5x11in"), Some((612.0, 792.0)));
        assert!(size("x_9999x1in").is_some() && size("x_1x9999mm").is_some());
        for bad in ["x_10000x1in", "x_1x10000mm", "x_0x1in", "x_1x0mm", "x_-5x5in", "x_infx5in", "x_nanx1mm", "x_5x5cm", "x_5in"] {
            assert_eq!(size(bad), None, "{bad}");
        }
    }

    #[test]
    fn options_a_printer_lacks_are_dropped_with_a_warning() {
        let asked = DriverOptions {
            media_type: Some("canvas".into()),
            media_source: Some("tray-9".into()),
            print_quality: Some(3),
            sides: Some("two-sided-long-edge".into()),
        };
        // a printer that lists nothing is sent everything
        assert_eq!(asked.supported_by(&PrinterOptions::default()), (asked.clone(), vec![]));
        let offers = PrinterOptions {
            media_types: vec!["stationery".into()],
            media_sources: vec!["main".into()],
            qualities: vec![4, 5],
            sides: vec!["one-sided".into()],
            ..PrinterOptions::default()
        };
        let (kept, warnings) = asked.supported_by(&offers);
        assert!(kept.is_empty(), "{kept:?}");
        for (w, what) in warnings.iter().zip(["paper type \"canvas\"", "paper tray \"tray-9\"", "two-sided setting", "print quality 3"]) {
            assert!(w.contains(what), "{w}");
        }
        assert_eq!(warnings.len(), 4);
        // a list cut short at the cap can't say a choice is missing
        let many = |n: usize| PrinterOptions { media_types: (0..n).map(|i| format!("t{i}")).collect(), ..PrinterOptions::default() };
        let canvas = DriverOptions { media_type: Some("canvas".into()), ..DriverOptions::default() };
        assert_eq!(canvas.supported_by(&many(MAX_CHOICES - 1)).1.len(), 1);
        assert_eq!(canvas.supported_by(&many(MAX_CHOICES)), (canvas.clone(), vec![]));
    }

    #[test]
    fn options_no_keyword_or_quality_can_be_are_not_sent() {
        let sent = |d: DriverOptions| d.job_attributes(None).iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        let quality = |q| sent(DriverOptions { print_quality: Some(q), ..DriverOptions::default() });
        assert!(quality(2).is_empty() && quality(6).is_empty());
        assert_eq!((quality(3), quality(5)), (vec!["print-quality".to_string()], vec!["print-quality".to_string()]));
        for (k, ok) in [("", false), ("a b", false), ("é", false), ("a\r\n", false)] {
            let d = DriverOptions { media_type: Some(k.into()), media_source: Some(k.into()), sides: Some(k.into()), print_quality: None };
            assert_eq!(!sent(d).is_empty(), ok, "{k:?}");
        }
        assert!(is_keyword(&"k".repeat(255)) && !is_keyword(&"k".repeat(256)));
    }

    #[test]
    fn a_printers_paper_list_is_read_as_paper() {
        let int = |n: &str, v: i32| (n.to_string(), vec![Value::Int(v)]);
        let entry = |key: Option<&str>, x: i32, y: i32, margin: Option<i32>| {
            let mut m = vec![("media-size".to_string(), vec![Value::Collection(vec![int("x-dimension", x), int("y-dimension", y)])])];
            if let Some(k) = key {
                m.push(("media-key".to_string(), vec![Value::Text(k.into())]));
            }
            if let Some(v) = margin {
                m.extend(["media-top-margin", "media-right-margin", "media-bottom-margin", "media-left-margin"].map(|n| int(n, v)));
            }
            Value::Collection(m)
        };
        let attr = |tag, name: &str, values| Attribute { tag, name: name.into(), values };
        let text = |v: &[&str]| v.iter().map(|s| Value::Text((*s).into())).collect::<Vec<_>>();
        let ints = |v: &[i32]| v.iter().map(|i| Value::Int(*i)).collect::<Vec<_>>();
        let attrs = vec![
            attr(
                V_BEG_COLLECTION,
                "media-col-database",
                vec![
                    // the borderless way of printing on a paper, then the bordered one, then borderless again
                    entry(Some("a4"), 21000, 29700, Some(0)),
                    entry(Some("a4"), 21000, 29700, Some(300)),
                    entry(Some("a4"), 21000, 29700, Some(0)),
                    entry(None, 10000, 15000, None),
                    entry(Some("flat"), 0, 100, None),
                    entry(Some("negative"), 100, -1, None),
                ],
            ),
            attr(V_KEYWORD, "media-supported", text(&["custom_min_1x1in", "custom_max_44x200in", "iso_a5_148x210mm"])),
            attr(V_INTEGER, "media-top-margin-supported", ints(&[0, 635, 423])),
            attr(V_ENUM, "print-quality-supported", ints(&[4, 3, 4, 9, 2])),
        ];
        let info = parse_printer_info(&job_reply(0, vec![Group { tag: TAG_PRINTER, attrs }]));
        let names: Vec<&str> = info.media.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["a4", "10000x15000", "iso_a5_148x210mm"]);
        let mm = |v: f32| v * 72.0 / 25.4;
        assert!((info.media[0].margins[0] - mm(3.0)).abs() < 0.01, "{:?}", info.media[0].margins);
        // its own margins missing: the printer's smallest real one, and nothing where the printer gives none
        assert!((info.media[1].margins[0] - mm(4.23)).abs() < 0.01 && info.media[1].margins[1] == 0.0, "{:?}", info.media[1].margins);
        assert_eq!(info.options.qualities, [4, 3]);
    }

    #[test]
    fn fingerprints_are_32_bytes_of_hex() {
        let fp = "AB".repeat(32);
        assert!(is_fingerprint(&fp.to_ascii_lowercase()));
        assert!(!is_fingerprint(&"AB".repeat(31)) && !is_fingerprint(&format!("{fp}A")) && !is_fingerprint(&"AB".repeat(33)));
    }
}
