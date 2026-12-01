//! The `print.*` host calls (host feature `print`): ready-made PDF and JPEG files sent to IPP
//! printers (permission `print`).
//!
//! | method           | params                                              | answer                    |
//! |------------------|-----------------------------------------------------|---------------------------|
//! | `print.printers` | `{server?: "host[:port]"}` (a CUPS server; `localhost:631`) | `[{name, uri, info}]` |
//! | `print.info`     | `{printer}`                                         | `{name, state, stateCode, formats, media, mediaDefault, options}` |
//! | `print.send`     | `{printer, file, format?: pdf\|jpeg, copies?, name?, options?}` | `{job, format, copies, size, warnings}` |
//! | `print.status`   | `{printer, job}`                                    | `{job, state, stateCode, final, reasons, message}` |
//!
//! `printer` is an `ipp://`, `ipps://`, `http://` or `https://` address (the port is 631 unless it
//! says another). A printer is reached when it is on the local network (`localhost`, a `.local`,
//! `.home.arpa` or `.lan` name, a private, link-local or loopback address:
//! [`local_network_host`]) at the IPP port 631, or on a host the plug-in may reach (`network`, any
//! port); anything else would let a plug-in send its files anywhere, or to any other service on
//! the network. A printer known by a name without dots is reached by its address or its `.local`
//! name instead.
//! `file` is a file it may read (or one lent to the call), at most [`MAX_PRINT_BYTES`], that is
//! what `format` says (a PDF or a JPEG by its first bytes; left out, the file's extension says).
//! `options`: `{mediaType?, mediaSource?, printQuality?: 3-5 | draft | normal | high, sides?}`,
//! the printer's own keywords as `print.info` lists them; one it doesn't offer is left to its
//! default, with a warning.
//!
//! An `ipps://` printer's certificate is trusted when a public authority vouches for it, when the
//! app trusts it (the Print module's list, or its trust-on-first-use setting), or when the user
//! trusted it for this plug-in ([`Group::Certificate`], `"<host> <fingerprint>"`, asked about
//! like any permission when a command they started meets it). Any other certificate fails naming
//! its fingerprint; nothing is sent.
//!
//! In a job the time spent talking to the printer doesn't count against the call's budget.

use serde_json::{Value, json};

use crate::context::{CallContext, str_arg, u64_opt};
use crate::permissions::{Group, Permissions, Request, cert_key, local_network_host};

/// Largest file `print.send` sends, in bytes.
pub const MAX_PRINT_BYTES: u64 = 256 << 20;
/// Longest printer address, in characters.
pub const MAX_PRINTER_URI: usize = 1024;
/// Longest job name, in characters.
pub const MAX_JOB_NAME: usize = 256;
/// Most copies `print.send` asks for.
pub const MAX_COPIES: u64 = 999;
/// The CUPS server `print.printers` asks when the call names none.
pub const DEFAULT_SERVER: &str = "localhost:631";
/// The IPP port: the one a printer on the local network is reached on with `print` alone, and
/// the one an address that names none uses.
pub const IPP_PORT: u16 = 631;

/// The printer a call names, checked: where it is and the certificate fingerprints the user trusted
/// for this plug-in on its host (`AB:CD:…`; an `ipps://` printer is also trusted by the app's own
/// list).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintTarget {
    /// The address as given (trimmed).
    pub uri: String,
    /// Its host, lower-case, without brackets.
    pub host: String,
    pub pins: Vec<String>,
}

/// Why a printer call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrintFailure {
    /// An `ipps://` printer whose certificate nobody trusts (SHA-256 `fingerprint`, `AB:CD:…`);
    /// nothing was sent.
    Untrusted { fingerprint: String },
    /// Anything else (unreachable, refused, not part of this build).
    Failed(String),
}

/// The printer's own options a job asks for; `None` leaves each to the printer's default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrintOptions {
    pub media_type: Option<String>,
    pub media_source: Option<String>,
    /// 3 draft, 4 normal, 5 high.
    pub print_quality: Option<i32>,
    pub sides: Option<String>,
}

/// What `print.send` asks the host to print ([`crate::HostApi::print_send`]), checked.
#[derive(Clone, PartialEq, Eq)]
pub struct PrintJob {
    /// The job's name, as the printer's queue shows it.
    pub name: String,
    /// `application/pdf` or `image/jpeg`.
    pub format: &'static str,
    /// 1-[`MAX_COPIES`].
    pub copies: u32,
    pub options: PrintOptions,
    /// The file's bytes, a PDF or a JPEG as `format` says.
    pub document: Vec<u8>,
}

impl std::fmt::Debug for PrintJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrintJob")
            .field("name", &self.name)
            .field("format", &self.format)
            .field("copies", &self.copies)
            .field("options", &self.options)
            .field("document", &format_args!("{} bytes", self.document.len()))
            .finish()
    }
}

/// `host[:port]` or `[v6][:port]` → (host, port), the host lower-case without brackets.
fn host_port(s: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        h.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (h, port)
    } else {
        match s.rsplit_once(':') {
            // an IPv6 address goes in brackets
            Some((h, _)) if h.contains(':') => return None,
            Some((h, p)) => (h, Some(p)),
            None => (s, None),
        }
    };
    let port = match port {
        Some(p) => Some(p.parse::<u16>().ok().filter(|p| *p != 0)?),
        None => None,
    };
    let host = host.to_ascii_lowercase();
    let ok = !host.is_empty()
        && host.len() <= 253
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b':')
        && (!host.contains(':') || host.parse::<std::net::Ipv6Addr>().is_ok());
    ok.then_some((host, port))
}

/// A printer address: `ipp://`, `ipps://`, `http://` or `https://` (any case), a host, an
/// optional port and path; no spaces or control characters. The host part runs to the first `/`
/// (as the printer client reads it) and holds only letters, digits, `-`, `.`, `:` and an IPv6
/// address's brackets, so the host checked is the host contacted. → (the address trimmed, its
/// scheme in lower case; its host; its port, [`IPP_PORT`] when it names none).
fn printer_uri(s: &str) -> Option<(String, String, u16)> {
    let s = s.trim();
    if s.is_empty() || s.chars().count() > MAX_PRINTER_URI || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let scheme = ["ipp://", "ipps://", "http://", "https://"].into_iter().find(|p| lower.starts_with(p))?;
    let rest = s.get(scheme.len()..)?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (rest.get(..i)?, rest.get(i..)?),
        None => (rest, ""),
    };
    if !hostport.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':' | b'[' | b']')) {
        return None;
    }
    let (host, port) = host_port(hostport)?;
    Some((format!("{scheme}{hostport}{path}"), host, port.unwrap_or(IPP_PORT)))
}

/// A printer keyword (`photographic-glossy`, `tray-2`): 1-255 printable ASCII characters.
fn keyword(o: &Value, key: &str) -> Result<Option<String>, String> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(k)) if !k.is_empty() && k.len() <= 255 && k.bytes().all(|b| b.is_ascii_graphic()) => Ok(Some(k.clone())),
        Some(_) => Err(format!("print.send: `options.{key}` must be a printer keyword (1-255 characters, no spaces) or null")),
    }
}

fn options(v: Option<&Value>) -> Result<PrintOptions, String> {
    let o = match v {
        None | Some(Value::Null) => return Ok(PrintOptions::default()),
        Some(o @ Value::Object(m)) => {
            if let Some(k) = m.keys().find(|k| !matches!(k.as_str(), "mediaType" | "mediaSource" | "printQuality" | "sides")) {
                return Err(format!("print.send: unknown option `{k}` (mediaType, mediaSource, printQuality, sides)"));
            }
            o
        }
        Some(_) => return Err("print.send: `options` must be {mediaType?, mediaSource?, printQuality?, sides?}".into()),
    };
    let print_quality = match o.get("printQuality") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .or_else(|| match v.as_str() {
                    Some("draft") => Some(3),
                    Some("normal") => Some(4),
                    Some("high") => Some(5),
                    _ => None,
                })
                .filter(|q| (3..=5).contains(q))
                .and_then(|q| i32::try_from(q).ok())
                .ok_or("print.send: `options.printQuality` must be 3 (draft), 4 (normal), 5 (high), their names, or null")?,
        ),
    };
    Ok(PrintOptions { media_type: keyword(o, "mediaType")?, media_source: keyword(o, "mediaSource")?, print_quality, sides: keyword(o, "sides")? })
}

/// Whether `bytes` start as a `format` file says: a PDF's `%PDF-` (within its first KiB, as
/// readers allow), a JPEG's start-of-image marker.
fn looks_like(format: &str, bytes: &[u8]) -> bool {
    match format {
        "application/pdf" => bytes.get(..bytes.len().min(1024)).is_some_and(|head| head.windows(5).any(|w| w == b"%PDF-")),
        _ => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
    }
}

impl CallContext<'_> {
    /// A `print.*` call: the permission, the printer and (for `print.send`) the file checked, and
    /// the file read, before anything is sent.
    pub(crate) fn print_call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        if !(p.is_object() || (method == "print.printers" && p.is_null())) {
            return Err(format!("{method}: params must be an object"));
        }
        if !self.perms.print {
            return Err(format!("{method}: {}", self.refuse(Request::group(Group::Print))));
        }
        match method {
            "print.printers" => {
                let server = match p.get("server") {
                    None | Some(Value::Null) => DEFAULT_SERVER.to_string(),
                    Some(Value::String(s)) if s.chars().count() <= MAX_PRINTER_URI => s.trim().to_string(),
                    Some(_) => return Err(format!("{method}: `server` must be a CUPS server's host[:port]")),
                };
                let (host, port) =
                    host_port(&server).ok_or_else(|| format!("{method}: `server` must be a CUPS server's host[:port], not {server:?}"))?;
                self.print_reachable(method, &host, port.unwrap_or(IPP_PORT))?;
                let started = std::time::Instant::now();
                let r = self.host.print_printers(&server);
                self.print_pause(started);
                r.map_err(|e| format!("{method} {server}: {e}"))
            }
            "print.info" => {
                let t = self.print_target(method, p)?;
                let started = std::time::Instant::now();
                let r = self.host.print_info(&t);
                self.print_pause(started);
                r.map_err(|e| self.print_failure(method, &t, e))
            }
            "print.send" => {
                let t = self.print_target(method, p)?;
                let job = self.print_job(method, p)?;
                let (format, copies, size) = (job.format, job.copies, job.document.len());
                let started = std::time::Instant::now();
                let r = self.host.print_send(&t, &job);
                self.print_pause(started);
                let mut out = r.map_err(|e| self.print_failure(method, &t, e))?;
                self.note(format!("printed {:?} on {} ({copies} cop{})", job.name, t.uri, if copies == 1 { "y" } else { "ies" }));
                if let Some(o) = out.as_object_mut() {
                    o.insert("format".into(), json!(if format == "application/pdf" { "pdf" } else { "jpeg" }));
                    o.insert("copies".into(), json!(copies));
                    o.insert("size".into(), json!(size));
                }
                Ok(out)
            }
            "print.status" => {
                let t = self.print_target(method, p)?;
                let job = u64_opt(p, method, "job")?
                    .and_then(|j| i32::try_from(j).ok())
                    .filter(|j| *j > 0)
                    .ok_or_else(|| format!("{method}: `job` must be the job number print.send gave"))?;
                let started = std::time::Instant::now();
                let r = self.host.print_status(&t, job);
                self.print_pause(started);
                r.map_err(|e| self.print_failure(method, &t, e))
            }
            _ => Err(format!("unknown host method {method:?}")),
        }
    }

    /// Time spent with a printer in a job doesn't count against the call's budget.
    fn print_pause(&mut self, started: std::time::Instant) {
        if self.job.is_some() {
            self.paused = self.paused.saturating_add(started.elapsed());
        }
    }

    /// Whether the plug-in may reach a printer on `host`:`port`: one on the local network at the
    /// IPP port, or a host in its `network` permission.
    fn print_reachable(&mut self, method: &str, host: &str, port: u16) -> Result<(), String> {
        if self.perms.allows_host(host) || (local_network_host(host) && port == IPP_PORT) {
            return Ok(());
        }
        let asked = self.askable.network.iter().find(|h| Permissions { network: vec![(*h).clone()], ..Default::default() }.allows_host(host));
        Err(match asked.cloned() {
            Some(h) => format!("{method}: {host}: {}", self.refuse(Request::value(Group::Network, h))),
            None if local_network_host(host) => format!(
                "{method}: {host}:{port}: with `print` alone a printer on the local network is reached on the IPP port {IPP_PORT} only; another port needs its host in `network`"
            ),
            None => format!(
                "{method}: {host} is not on the local network (localhost, a .local, .home.arpa or .lan name, or a private address), nor one of the `network` hosts this plug-in asks for"
            ),
        })
    }

    /// `p.printer`, checked: an address on a host the plug-in may reach, with the certificates the
    /// user trusted for it.
    fn print_target(&mut self, method: &str, p: &Value) -> Result<PrintTarget, String> {
        let given = p.get("printer").and_then(Value::as_str).ok_or_else(|| format!("{method}: missing `printer` (an ipp:// or ipps:// address)"))?;
        let (uri, host, port) = printer_uri(given).ok_or_else(|| {
            format!("{method}: `printer` must be an ipp://, ipps://, http:// or https:// address of at most {MAX_PRINTER_URI} characters")
        })?;
        self.print_reachable(method, &host, port)?;
        let pins = self.perms.certificates_for(&host);
        Ok(PrintTarget { uri, host, pins })
    }

    /// `print.send`'s file, format, copies, name and options, checked; the file read.
    fn print_job(&mut self, method: &str, p: &Value) -> Result<PrintJob, String> {
        let path = self.path(str_arg(p, "file").map_err(|e| format!("{method}: {e}"))?, false, true)?;
        let format = match p.get("format") {
            None | Some(Value::Null) => {
                let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
                match ext.as_str() {
                    "pdf" => "application/pdf",
                    "jpg" | "jpeg" => "image/jpeg",
                    _ => return Err(format!("{method}: say `format` (pdf or jpeg): {} has no .pdf or .jpg extension", path.display())),
                }
            }
            Some(Value::String(f)) if f.eq_ignore_ascii_case("pdf") => "application/pdf",
            Some(Value::String(f)) if f.eq_ignore_ascii_case("jpeg") || f.eq_ignore_ascii_case("jpg") => "image/jpeg",
            Some(_) => return Err(format!("{method}: `format` must be pdf or jpeg")),
        };
        let copies = match u64_opt(p, method, "copies")? {
            None => 1,
            Some(n) if (1..=MAX_COPIES).contains(&n) => n,
            Some(_) => return Err(format!("{method}: `copies` must be 1-{MAX_COPIES}")),
        };
        let name = match p.get("name") {
            None | Some(Value::Null) => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            Some(Value::String(n)) if !n.trim().is_empty() && n.chars().count() <= MAX_JOB_NAME && !n.chars().any(char::is_control) => {
                n.trim().to_string()
            }
            Some(_) => return Err(format!("{method}: `name` must be text of 1-{MAX_JOB_NAME} characters")),
        };
        let options = options(p.get("options"))?;
        let document = crate::safe_io::read_checked(&path, MAX_PRINT_BYTES).map_err(|e| format!("{method}: {}: {e}", path.display()))?;
        if !looks_like(format, &document) {
            let what = if format == "application/pdf" { "a PDF" } else { "a JPEG" };
            return Err(format!("{method}: {} is not {what}", path.display()));
        }
        Ok(PrintJob { name, format, copies: u32::try_from(copies).unwrap_or(1), options, document })
    }

    /// The error for a failed printer call: a certificate nobody trusts names its fingerprint and,
    /// with the user there to ask, is noted for the prompt.
    fn print_failure(&mut self, method: &str, t: &PrintTarget, e: PrintFailure) -> String {
        let fp = match e {
            PrintFailure::Failed(e) => return format!("{method} {}: {e}", t.uri),
            PrintFailure::Untrusted { fingerprint } => fingerprint,
        };
        let shown = format!(
            "{method}: the printer {} has a certificate no one trusts yet (printers usually make their own); its SHA-256 fingerprint is {fp}, which should match the one on the printer's status page. Nothing was sent",
            t.host
        );
        match cert_key(&t.host, &fp) {
            Some(key) if self.asking || self.denied.contains(&Request::value(Group::Certificate, key.clone())) => {
                format!("{shown}: {}", self.refuse(Request::value(Group::Certificate, key)))
            }
            Some(_) => format!(
                "{shown}; the user is asked to trust it for this plug-in when a command they start from its menu meets it, or trusts it for the whole app in the Print module (Trust Certificate)"
            ),
            None => format!("{shown}; the user can trust it for the whole app in the Print module (Trust Certificate)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printer_addresses_are_checked() {
        assert_eq!(
            printer_uri(" ipp://Printer.local:631/ipp/print "),
            Some(("ipp://Printer.local:631/ipp/print".into(), "printer.local".into(), 631))
        );
        // the scheme in lower case, as the printer client reads it
        assert_eq!(printer_uri("IPPS://[fe80::1]/x"), Some(("ipps://[fe80::1]/x".into(), "fe80::1".into(), 631)));
        assert_eq!(printer_uri("http://192.168.1.5"), Some(("http://192.168.1.5".into(), "192.168.1.5".into(), 631)));
        assert_eq!(printer_uri("ipp://p.local:8631/a?b#c").map(|u| u.2), Some(8631));
        for uri in ["ipp://p.local/x", "IPPS://[::1]:631/x", "http://192.168.1.5"] {
            let (checked, host, port) = printer_uri(uri).unwrap();
            let sent = lcc_print_uri(&checked);
            assert_eq!(sent, Some((host, port)), "{uri}: the host checked is the host contacted");
        }
        for bad in [
            "",
            "printer",
            "lpd://x/",
            "ipp://",
            "ipp:///x",
            "ipp://a b/",
            "ipp://x:0/",
            "ipp://x:99999/",
            "ipp://u@x/",
            "ipp://[zz]/",
            "ipp://x/\na",
            // the host part ends only at `/`: these would be checked as `printer` and reached as more
            "ipp://printer?.evil.example/",
            "ipp://printer#.evil.example/",
            "ipp://printer%2e.evil.example/",
            "ipp://printer\\.evil/",
        ] {
            assert_eq!(printer_uri(bad), None, "{bad:?}");
        }
        assert_eq!(printer_uri(&format!("ipp://x/{}", "a".repeat(2000))), None);
        assert_eq!(host_port("localhost:631"), Some(("localhost".into(), Some(631))));
        assert_eq!(host_port("[::1]:631"), Some(("::1".into(), Some(631))));
        assert_eq!(host_port("::1"), None, "a bare IPv6 address needs brackets with a port");
    }

    /// How the printer client (`lcc_print::ipp::IppUri::parse`) splits an address: the host up to
    /// the first `/` (brackets taken off), the port after its last `:`, 631 when none; only the
    /// lower-case schemes. Kept here so the test above shows the two agree.
    fn lcc_print_uri(uri: &str) -> Option<(String, u16)> {
        let rest = ["ipp://", "http://", "ipps://", "https://"].iter().find_map(|p| uri.strip_prefix(p))?;
        let hostport = rest.split('/').next()?;
        if let Some(h) = hostport.strip_prefix('[') {
            let (host, after) = h.split_once(']')?;
            let port = after.strip_prefix(':').map(str::parse::<u16>).transpose().ok()?.unwrap_or(631);
            return Some((host.to_ascii_lowercase(), port));
        }
        match hostport.rsplit_once(':') {
            Some((h, p)) => Some((h.to_ascii_lowercase(), p.parse().ok()?)),
            None => Some((hostport.to_ascii_lowercase(), 631)),
        }
    }

    #[test]
    fn files_must_be_what_they_say() {
        assert!(looks_like("application/pdf", b"%PDF-1.7\n"));
        assert!(looks_like("application/pdf", b"\xEF\xBB\xBF%PDF-1.4"));
        assert!(!looks_like("application/pdf", b"\xFF\xD8\xFF"));
        assert!(looks_like("image/jpeg", b"\xFF\xD8\xFF\xE0"));
        assert!(!looks_like("image/jpeg", b"%PDF-"));
        assert!(!looks_like("image/jpeg", b""));
    }

    #[test]
    fn options_are_printer_keywords() {
        let o = options(Some(&json!({"mediaType": "photographic-glossy", "printQuality": "high", "sides": null}))).unwrap();
        assert_eq!(o, PrintOptions { media_type: Some("photographic-glossy".into()), print_quality: Some(5), ..Default::default() });
        for bad in [json!(5), json!({"mediaType": "a b"}), json!({"printQuality": 9}), json!({"printQuality": 4.5}), json!({"colour": "x"})] {
            assert!(options(Some(&bad)).is_err(), "{bad}");
        }
    }
}
