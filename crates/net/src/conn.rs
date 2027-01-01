//! One connection: TCP (with connect and stall timeouts and a cancel flag), optionally through an
//! HTTP proxy, optionally wrapped in TLS.
//!
//! The name lookup and the connection attempts share one connect timeout, and Cancel works during
//! the lookup; the socket is non-blocking rather than read and written with socket timeouts. Both
//! translated from `crates/fetch` (`lookup`, `connect_any`, `Stream`), which made these changes
//! first (issue #1532 and the Windows timed-send note there).

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::{NetError, Url};

/// Longest pause between two looks at a socket that had nothing to read or no room to write (the
/// cancel flag is checked at each look).
const MAX_WAIT: Duration = Duration::from_millis(16);
/// How often a name lookup that hasn't answered looks at the cancel flag.
const LOOKUP_POLL: Duration = Duration::from_millis(250);

/// Pauses between looks at a non-blocking socket: 1 ms, doubling up to [`MAX_WAIT`].
struct Backoff(Duration);

impl Backoff {
    fn new() -> Backoff {
        Backoff(Duration::from_millis(1))
    }

    fn pause(&mut self) {
        std::thread::sleep(self.0);
        self.0 = (self.0 * 2).min(MAX_WAIT);
    }
}

/// Why a TLS stream closed without close_notify is refused.
const TRUNCATED: &str = "the connection closed without a TLS close_notify, so the response may be cut short; try again";

/// A non-blocking TCP stream whose reads and writes only return data or a real error: they wait
/// while the socket has nothing to read or no room to write, fail with [`NetError::Stalled`] after
/// `stall` without progress and with [`NetError::Cancelled`] once the flag is raised.
///
/// Non-blocking, not socket timeouts: on Windows a send that times out may already have sent part
/// of its data ("the socket state is indeterminate"), and sending it again would corrupt a TLS
/// stream. A non-blocking send that can't go out says `WouldBlock` having sent nothing, so waiting
/// and trying again is exact.
pub(crate) struct TimedTcp {
    tcp: TcpStream,
    stall: Duration,
    cancel: Option<Arc<AtomicBool>>,
}

impl TimedTcp {
    fn check_cancel(&self) -> std::io::Result<()> {
        match &self.cancel {
            Some(c) if c.load(Ordering::Relaxed) => Err(NetError::Cancelled.into()),
            _ => Ok(()),
        }
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

impl TimedTcp {
    /// Run `op` until it makes progress or fails for real, pausing while the socket is not ready.
    fn wait<T>(&mut self, mut op: impl FnMut(&mut TcpStream) -> std::io::Result<T>) -> std::io::Result<T> {
        let start = Instant::now();
        let mut backoff = Backoff::new();
        loop {
            self.check_cancel()?;
            match op(&mut self.tcp) {
                Err(e) if is_timeout(&e) => {
                    if start.elapsed() >= self.stall {
                        return Err(NetError::Stalled.into());
                    }
                    backoff.pause();
                }
                other => return other,
            }
        }
    }
}

impl Read for TimedTcp {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.wait(|tcp| tcp.read(buf))
    }
}

impl Write for TimedTcp {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.wait(|tcp| tcp.write(buf))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// A plain or TLS connection.
pub(crate) enum Conn {
    Plain(TimedTcp),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TimedTcp>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => match s.read(buf) {
                // closed without close_notify: anyone on the path can cut a TLS stream at will, so
                // this is never a clean end. A body with a Content-Length or chunked framing is
                // complete before any further read, so only a body that runs until the connection
                // closes (and a response cut before its end) reaches this; `fetch` does the same.
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => Err(NetError::Tls(TRUNCATED.into()).into()),
                Err(e) => Err(with_alert(e)),
                ok => ok,
            },
        }
    }
}

/// A fatal alert from the server (rustls wraps its own errors in `io::Error`) as
/// [`NetError::TlsAlert`]; any other error as it is.
fn with_alert(e: std::io::Error) -> std::io::Error {
    match e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        Some(t @ rustls::Error::AlertReceived(_)) => rustls_error(t).into(),
        _ => e,
    }
}

impl Conn {
    /// Look at another cancel flag from here on.
    pub(crate) fn set_cancel(&mut self, flag: Option<Arc<AtomicBool>>) {
        match self {
            Conn::Plain(s) => s.cancel = flag,
            Conn::Tls(s) => s.sock.cancel = flag,
        }
    }

    /// After a failed send: the fatal alert the server sent before it closed, if one is already
    /// waiting (it says why, and that the request was not acted on). Looks once, without waiting.
    pub(crate) fn alert(&mut self) -> Option<NetError> {
        let Conn::Tls(s) = self else { return None };
        for _ in 0..8 {
            match s.conn.read_tls(&mut s.sock.tcp) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {
                    if let Err(e) = s.conn.process_new_packets() {
                        return Some(rustls_error(&e)).filter(|e| matches!(e, NetError::TlsAlert(_)));
                    }
                }
            }
        }
        None
    }
}

/// A rustls error; a fatal alert from the server is [`NetError::TlsAlert`].
fn rustls_error(e: &rustls::Error) -> NetError {
    match e {
        rustls::Error::AlertReceived(a) => NetError::TlsAlert(format!("{a:?}")),
        e => NetError::Tls(e.to_string()),
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf).map_err(with_alert),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

pub(crate) struct ConnectOptions<'a> {
    pub connect_timeout: Duration,
    pub stall: Duration,
    pub cancel: Option<Arc<AtomicBool>>,
    pub proxy: Option<&'a Url>,
    pub tls: Option<Arc<rustls::ClientConfig>>,
}

fn cancelled(cancel: &Option<Arc<AtomicBool>>) -> bool {
    cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
}

/// Resolve `host` within `deadline`, looking at the cancel flag while it runs. The system resolver
/// blocks with no timeout of its own, so it runs on a helper thread (which ends when the resolver
/// returns); a lookup that takes too long is given up on, and Cancel works during it.
fn lookup(
    host: &str,
    resolve: impl FnOnce() -> std::io::Result<Vec<SocketAddr>> + Send + 'static,
    deadline: Instant,
    cancel: &Option<Arc<AtomicBool>>,
) -> Result<Vec<SocketAddr>, NetError> {
    if cancelled(cancel) {
        return Err(NetError::Cancelled);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lcc-net-lookup".into())
        .spawn(move || {
            let _ = tx.send(resolve());
        })
        .map_err(|e| NetError::Connect(format!("{host}: {e}")))?;
    loop {
        if cancelled(cancel) {
            return Err(NetError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(NetError::Connect(format!("{host}: the name lookup timed out")));
        }
        match rx.recv_timeout(left.min(LOOKUP_POLL)) {
            Ok(r) => return r.map_err(|e| NetError::Connect(format!("{host}: {e}"))),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(NetError::Connect(format!("{host}: the name lookup failed"))),
        }
    }
}

/// Connect to the first of `addrs` that answers, all of them together within `deadline` (not each
/// with the whole connect timeout of its own).
fn connect_any(host: &str, addrs: &[SocketAddr], deadline: Instant, cancel: &Option<Arc<AtomicBool>>) -> Result<TcpStream, NetError> {
    let mut last = format!("{host}: no address");
    for addr in addrs {
        if cancelled(cancel) {
            return Err(NetError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(NetError::Connect(format!("{host}: connecting timed out")));
        }
        match TcpStream::connect_timeout(addr, left) {
            Ok(s) => return Ok(s),
            Err(e) => last = format!("{host} ({addr}): {e}"),
        }
    }
    Err(NetError::Connect(last))
}

/// The lookup and the connection attempts share one `timeout`.
fn tcp_connect(host: &str, port: u16, timeout: Duration, cancel: &Option<Arc<AtomicBool>>) -> Result<TcpStream, NetError> {
    // (a timeout too large to add is as good as none)
    let now = Instant::now();
    let deadline = now.checked_add(timeout).or_else(|| now.checked_add(Duration::from_secs(365 * 24 * 3600))).unwrap_or(now);
    let name = host.to_string();
    let addrs = lookup(host, move || (name.as_str(), port).to_socket_addrs().map(Iterator::collect), deadline, cancel)?;
    connect_any(host, &addrs, deadline, cancel)
}

/// Open a connection to `url`'s origin. Through a proxy, `http://` targets talk to the proxy
/// directly (the request line then carries the absolute URL) and `https://` targets are tunnelled
/// with `CONNECT`.
pub(crate) fn connect(url: &Url, opts: ConnectOptions<'_>) -> Result<Conn, NetError> {
    let (host, port) = match opts.proxy {
        Some(p) => (p.host.as_str(), p.port),
        None => (url.host.as_str(), url.port),
    };
    let tcp = tcp_connect(host, port, opts.connect_timeout, &opts.cancel)?;
    let _ = tcp.set_nodelay(true);
    tcp.set_nonblocking(true).map_err(|e| NetError::Io(e.to_string()))?;
    let mut timed = TimedTcp { tcp, stall: opts.stall, cancel: opts.cancel };
    if opts.proxy.is_some() && url.tls {
        tunnel(&mut timed, url)?;
    }
    let Some(config) = opts.tls.filter(|_| url.tls) else {
        return Ok(Conn::Plain(timed));
    };
    let name = rustls::pki_types::ServerName::try_from(url.host.clone()).map_err(|e| NetError::Tls(format!("{}: {e}", url.host)))?;
    let mut conn = rustls::ClientConnection::new(config, name).map_err(|e| NetError::Tls(e.to_string()))?;
    // finish the handshake now so certificate errors surface as such
    while conn.is_handshaking() {
        conn.complete_io(&mut timed).map_err(tls_error)?;
    }
    Ok(Conn::Tls(Box::new(rustls::StreamOwned::new(conn, timed))))
}

/// Map a handshake I/O error, unwrapping our own errors (untrusted certificate, stall, cancel).
fn tls_error(e: std::io::Error) -> NetError {
    if let Some(inner) = e.get_ref() {
        if let Some(n) = inner.downcast_ref::<NetError>() {
            return n.clone();
        }
        if let Some(rustls::Error::InvalidCertificate(rustls::CertificateError::Other(o))) = inner.downcast_ref::<rustls::Error>()
            && let Some(n) = o.0.downcast_ref::<NetError>()
        {
            return n.clone();
        }
        if let Some(rustls::Error::Other(o)) = inner.downcast_ref::<rustls::Error>()
            && let Some(n) = o.0.downcast_ref::<NetError>()
        {
            return n.clone();
        }
        if let Some(t @ rustls::Error::AlertReceived(_)) = inner.downcast_ref::<rustls::Error>() {
            return rustls_error(t);
        }
    }
    NetError::Tls(e.to_string())
}

/// `CONNECT host:port` through the proxy; any 2xx opens the tunnel.
fn tunnel(s: &mut TimedTcp, url: &Url) -> Result<(), NetError> {
    let target = if url.host.contains(':') { format!("[{}]:{}", url.host, url.port) } else { format!("{}:{}", url.host, url.port) };
    let req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nUser-Agent: {}\r\n\r\n", crate::user_agent());
    s.write_all(req.as_bytes())?;
    let head = crate::http::read_head(s)?;
    if !(200..300).contains(&head.status) {
        return Err(NetError::Connect(format!("proxy refused the tunnel: {} {}", head.status, head.reason)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name lookup that hangs is given up on at the connect timeout, and Cancel stops it at once; a lookup that
    /// answers is used (as `fetch` does since issue #1532).
    #[test]
    fn a_hung_name_lookup_times_out_and_can_be_cancelled() {
        let slow = || {
            std::thread::sleep(Duration::from_secs(10));
            Ok(Vec::new())
        };
        let none = None;
        let t = Instant::now();
        let r = lookup("slow.example", slow, Instant::now() + Duration::from_millis(300), &none);
        assert!(matches!(&r, Err(NetError::Connect(m)) if m.contains("timed out")), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // Cancel while the lookup is waiting on the resolver, not before it starts
        let cancel = Some(Arc::new(AtomicBool::new(false)));
        let t = Instant::now();
        let r = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                if let Some(c) = &cancel {
                    c.store(true, Ordering::Relaxed);
                }
            });
            lookup("slow.example", slow, Instant::now() + Duration::from_secs(30), &cancel)
        });
        assert!(matches!(r, Err(NetError::Cancelled)), "{r:?}");
        assert!(t.elapsed() >= Duration::from_millis(100) && t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        // a lookup asked for after Cancel doesn't start
        assert!(matches!(lookup("slow.example", slow, Instant::now() + Duration::from_secs(30), &cancel), Err(NetError::Cancelled)));
        // a lookup that answers is used
        let local: SocketAddr = "127.0.0.1:9".parse().unwrap();
        assert_eq!(lookup("local", move || Ok(vec![local]), Instant::now() + Duration::from_secs(5), &none).unwrap(), [local]);
    }

    /// The connect timeout covers the lookup too, and connecting stops at the deadline whatever the address list.
    #[test]
    fn connecting_stops_at_one_deadline() {
        let none = None;
        // no addresses left in time: refused at once, not after a timeout per address
        let closed: Vec<SocketAddr> = (0..3).map(|_| TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()).collect();
        let t = Instant::now();
        assert!(connect_any("closed", &closed, Instant::now() + Duration::from_secs(5), &none).is_err());
        // Windows answers a connect to a closed local port only after its SYN retries (about 2 s each), so there
        // the three addresses run into the one deadline instead: still never a timeout per address.
        let refused_within = if cfg!(windows) { Duration::from_secs(6) } else { Duration::from_secs(2) };
        assert!(t.elapsed() < refused_within, "{:?}", t.elapsed());
        let r = connect_any("late", &closed, Instant::now(), &none);
        assert!(matches!(&r, Err(NetError::Connect(m)) if m.contains("timed out")), "{r:?}");
        // a listening address connects
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(connect_any("open", &[l.local_addr().unwrap()], Instant::now() + Duration::from_secs(5), &none).is_ok());
        // a timeout too large to add to now is no panic
        assert!(tcp_connect("127.0.0.1", l.local_addr().unwrap().port(), Duration::MAX, &none).is_ok());
    }

    use std::net::TcpListener;
}
