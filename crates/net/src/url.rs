//! `http://` and `https://` URLs: just enough parsing to connect, send a request line and follow
//! redirects. Hostile input never panics; anything odd is a [`NetError::BadUrl`].
//!
//! Dot segments in the path are removed and a redirect's `Location` is resolved as RFC 3986 says
//! (a query-only or empty reference, `..`, another scheme), translated from `crates/fetch`'s `Url`,
//! which did this first; a test runs both on the same inputs.

use crate::NetError;

/// Longest URL accepted.
const MAX_URL: usize = 16 * 1024;

/// A parsed `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `https://`.
    pub tls: bool,
    /// Host name or IP address (an IPv6 address without brackets).
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl Url {
    pub fn parse(s: &str) -> Result<Url, NetError> {
        Url::parse_as(s, false)
    }

    /// [`Url::parse`] for the address of a device on the local network that the person typed or picked, such as a
    /// printer: the host may also be a name with non-ASCII letters, or an IPv6 address with its zone
    /// (`[fe80::1%en0]`, or `%25en0` as RFC 6874 writes it). Both are resolved by the system; the zone is left out of
    /// the `Host` header. Only for a printer's address, never for a redirect or another service's link.
    pub fn parse_local(s: &str) -> Result<Url, NetError> {
        Url::parse_as(s, true)
    }

    fn parse_as(s: &str, local: bool) -> Result<Url, NetError> {
        let bad = |why: &str| NetError::BadUrl(why.to_string());
        if s.len() > MAX_URL {
            return Err(bad("longer than 16 KiB"));
        }
        let s = s.trim();
        if s.chars().any(|c| c.is_control() || c == ' ') {
            return Err(bad("contains spaces or control characters"));
        }
        let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
        let (tls, rest) = if lower.starts_with("https://") {
            (true, s.get(8..).unwrap_or_default())
        } else if lower.starts_with("http://") {
            (false, s.get(7..).unwrap_or_default())
        } else {
            return Err(bad("only http:// and https:// are supported"));
        };
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) => (rest.get(..i).unwrap_or_default(), rest.get(i..).unwrap_or_default()),
            None => (rest, ""),
        };
        if authority.contains('@') {
            return Err(bad("credentials in URLs are not supported"));
        }
        let default_port = if tls { 443 } else { 80 };
        let mut zone = None;
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let end = v6.find(']').ok_or_else(|| bad("unterminated IPv6 address"))?;
            let host = v6.get(..end).unwrap_or_default();
            let after = v6.get(end + 1..).unwrap_or_default();
            let port = match after.strip_prefix(':') {
                Some(p) => parse_port(p)?,
                None if after.is_empty() => default_port,
                None => return Err(bad("text after the IPv6 address")),
            };
            let (host, z) = match host.split_once('%') {
                Some((h, z)) if local => (h, Some(z.strip_prefix("25").filter(|rest| !rest.is_empty()).unwrap_or(z))),
                _ => (host, None),
            };
            if z.is_some_and(|z| z.is_empty() || !z.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))) {
                return Err(bad("bad IPv6 zone"));
            }
            zone = z;
            (host.to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), parse_port(p)?),
                None => (authority.to_string(), default_port),
            }
        };
        if host.is_empty() {
            return Err(bad("no host"));
        }
        // (beyond ASCII, a local name may hold anything that shows: an accent can be a mark of its own)
        let unseen = |c: char| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        };
        let letter = |c: char| c.is_ascii_alphanumeric() || (local && !c.is_ascii() && !unseen(c));
        if !host.chars().all(|c| letter(c) || matches!(c, '.' | '-' | '_' | ':')) {
            return Err(bad("host has unsupported characters (use the punycode form)"));
        }
        let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
        let path = remove_dot_segments(&path);
        // (the zone names a network interface: its case is kept)
        let host = host.to_ascii_lowercase();
        let host = match zone {
            Some(z) => format!("{host}%{z}"),
            None => host,
        };
        Ok(Url { tls, host, port, path })
    }

    /// The `Host` header value (port only when not the default; never an IPv6 zone).
    pub fn host_header(&self) -> String {
        let bare = self.host.split('%').next().unwrap_or(&self.host);
        let host = if bare.contains(':') { format!("[{bare}]") } else { bare.to_string() };
        if self.port == self.default_port() { host } else { format!("{host}:{}", self.port) }
    }

    fn default_port(&self) -> u16 {
        if self.tls { 443 } else { 80 }
    }

    /// `scheme://host[:port]`, to compare origins (credentials never cross origins).
    pub fn origin(&self) -> String {
        format!("{}://{}", if self.tls { "https" } else { "http" }, self.host_header())
    }

    /// The URL for messages and logs: without the query string, which may hold a key.
    pub fn display(&self) -> String {
        format!("{}{}", self.origin(), self.path.split('?').next().unwrap_or("/"))
    }

    /// Resolve a `Location` header against this URL (RFC 3986 section 5.2). Another scheme
    /// (`ftp:`, `file:`, `data:`, …) is an error; whether an `https` → `http` redirect is followed is
    /// the client's call.
    pub fn join(&self, location: &str) -> Result<Url, NetError> {
        let l = location.trim();
        let lower = l.get(..8).unwrap_or(l).to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Url::parse(l);
        }
        if let Some((scheme, _)) = l.split_once(':')
            && !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return Err(NetError::BadUrl(format!("redirect to an unsupported location `{scheme}:`")));
        }
        if let Some(rest) = l.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", if self.tls { "https" } else { "http" }));
        }
        if l.starts_with('/') {
            return Url::parse(&format!("{}{l}", self.origin()));
        }
        // empty or fragment-only: the same document
        if l.is_empty() || l.starts_with('#') {
            return Ok(self.clone());
        }
        let base = self.path.split('?').next().unwrap_or("/");
        // a query-only reference keeps the whole path, file name included (RFC 3986 section 5.2.2)
        if l.starts_with('?') {
            return Url::parse(&format!("{}{base}{l}", self.origin()));
        }
        let dir = base.rsplit_once('/').map_or("", |(d, _)| d);
        Url::parse(&format!("{}{dir}/{l}", self.origin()))
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.origin(), self.path)
    }
}

/// Remove `.` and `..` segments from the path part of `path` (RFC 3986 section 5.2.4); the query is
/// kept as is.
fn remove_dot_segments(path: &str) -> String {
    let (p, query) = match path.find('?') {
        Some(i) => (path.get(..i).unwrap_or_default(), path.get(i..).unwrap_or_default()),
        None => (path, ""),
    };
    let mut out: Vec<&str> = Vec::new();
    let mut segments = p.split('/').skip(1).peekable();
    let mut trailing_slash = false;
    while let Some(seg) = segments.next() {
        let last = segments.peek().is_none();
        match seg {
            "." => trailing_slash = last,
            ".." => {
                out.pop();
                trailing_slash = last;
            }
            _ => {
                out.push(seg);
                trailing_slash = false;
            }
        }
    }
    let mut result = format!("/{}", out.join("/"));
    if trailing_slash && !result.ends_with('/') {
        result.push('/');
    }
    result.push_str(query);
    result
}

fn parse_port(p: &str) -> Result<u16, NetError> {
    match crate::http::decimal::<u16>(p) {
        Some(n) if n > 0 => Ok(n),
        _ => Err(NetError::BadUrl(format!("bad port {p:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_parse_join_and_hostile_ones_are_errors() {
        // parses and joins
        {
            let u = Url::parse("HTTPS://Photos.Example:8443/api/x?y=1#frag").unwrap();
            assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (true, "photos.example", 8443, "/api/x?y=1"));
            assert_eq!(u.host_header(), "photos.example:8443");
            assert_eq!(u.join("/b").unwrap().to_string(), "https://photos.example:8443/b");
            assert_eq!(u.join("c?d").unwrap().path, "/api/c?d");
            assert_eq!(u.join("//other/z").unwrap().to_string(), "https://other/z");
            let v6 = Url::parse("http://[::1]:2283").unwrap();
            assert_eq!((v6.host.as_str(), v6.port, v6.path.as_str()), ("::1", 2283, "/"));
            assert_eq!(v6.host_header(), "[::1]:2283");
            assert_eq!(Url::parse("http://h?q").unwrap().path, "/?q");
        }
        // a local device's address: a zone and non-ASCII names, only through `parse_local`
        {
            let z = Url::parse_local("http://[FE80::1%En0]:631/ipp").unwrap();
            assert_eq!((z.host.as_str(), z.port), ("fe80::1%En0", 631));
            assert_eq!(z.host_header(), "[fe80::1]:631");
            assert_eq!(Url::parse_local("http://büro-drucker.local:631/").unwrap().host, "büro-drucker.local");
            assert_eq!(Url::parse_local("http://プリンタ.local/").unwrap().host, "プリンタ.local");
            assert_eq!(Url::parse_local("http://bu\u{308}ro.local/").unwrap().host, "bu\u{308}ro.local");
            assert_eq!(Url::parse_local("http://[fe80::1%25en0]/").unwrap().host, "fe80::1%en0");
            assert_eq!(Url::parse_local("http://[fe80::1%25]/").unwrap().host, "fe80::1%25", "a zone that is the number 25");
            for s in ["http://[fe80::1%en0]/", "http://büro-drucker.local/"] {
                assert!(Url::parse(s).is_err(), "{s}");
            }
            for s in [
                "http://[fe80::1%]/",
                "http://[fe80::1%a b]/",
                "http://[fe80::1%a/b]/",
                "http://[fe80::1%a%b]/",
                "http://a%b/",
                "http://é@h/",
                "http://h\r\n/",
                "http://a\u{202e}b/",
            ] {
                assert!(Url::parse_local(s).is_err(), "{s}");
            }
        }
        // hostile urls are errors
        {
            for s in
                ["ftp://x", "http://", "http://a b", "http://u:p@h/", "http://h:0", "http://h:99999", "http://[::1", "http://h\r\n/", "http://é/"]
            {
                assert!(Url::parse(s).is_err(), "{s}");
            }
            assert!(Url::parse(&"h".repeat(20_000)).is_err());
        }
    }
}
