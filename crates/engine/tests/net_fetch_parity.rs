//! `lcc-net` and `lcc-fetch` (model downloads) each implement HTTP/1.1 and URLs; fixes landed in one and not the other.
//! These tests run both on the same inputs (here, as the engine uses both and sits above them), so a difference shows up here: URL parsing, resolving a redirect's `Location`,
//! the numbers a server sends, and the response-head limits. Where the two differ on purpose, the case says why.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use std::time::Duration;

use lcc_fetch::http as fetch;

use lcc_net::{Client, ClientConfig, NetError, Url};

/// The parts both URL types have, or `None` for an error.
fn net_url(s: &str) -> Option<(bool, String, u16, String)> {
    Url::parse(s).ok().map(|u| (u.tls, u.host, u.port, u.path))
}

fn fetch_url(s: &str) -> Option<(bool, String, u16, String)> {
    fetch::Url::parse(s).ok().map(|u| (u.tls, u.host, u.port, u.path))
}

#[test]
fn both_stacks_parse_urls_alike() {
    for s in [
        "https://Photos.Example:8443/api/x?y=1#frag",
        "http://h",
        "http://h?q",
        "http://h/a/./b/../c",
        "http://h/a/b/..",
        "http://h/../../x",
        "http://[::1]:2283/x",
        "http://h:80/",
        "http://h:65535/",
        // ports: only digits, 1 to 65535
        "http://h:+80/",
        "http://h:-80/",
        "http://h:0/",
        "http://h:65536/",
        "http://h:/",
        "http://h: 80/",
        "http://h:0x50/",
        "http://h:080/",
        // hostile ones
        "ftp://x",
        "http://",
        "http://u:p@h/",
        "http://[::1",
        "http://h\r\n/",
        "http://é/",
        "http://a b/",
    ] {
        assert_eq!(net_url(s), fetch_url(s), "{s}");
    }
}

#[test]
fn both_stacks_resolve_a_redirect_alike() {
    for base in ["https://h.example:8443/a/b/c?x=1", "http://h/", "http://[::1]:2283/dir/file"] {
        let (n, f) = (Url::parse(base).unwrap(), fetch::Url::parse(base).unwrap());
        for l in [
            "d",
            "./d",
            "../d",
            "../../../../d",
            "d/../e",
            "?y=2",
            "",
            "#frag",
            "/p/../q",
            "/p/./q/",
            "//other.example/z",
            "HTTPS://Up.Example/x",
            "https://other.example:9/a/../b",
            "ftp://x/y",
            "data:text/plain,hi",
            "mailto:a@b",
            "d:e",
        ] {
            let got_net = n.join(l).ok().map(|u| (u.tls, u.host, u.port, u.path));
            let got_fetch = f.join(l).ok().map(|u| (u.tls, u.host, u.port, u.path));
            assert_eq!(got_net, got_fetch, "{base} + {l:?}");
        }
        // an https → http redirect: `fetch` refuses it in `join`, `net` in the client (`refusing to follow a
        // redirect from https to http`), so only the resolved target is compared here
        if n.tls {
            assert!(f.join("http://down.example/x").is_err());
            assert_eq!(n.join("http://down.example/x").unwrap().to_string(), "http://down.example/x");
        }
    }
}

/// Serve each of `replies` to one connection, in order.
fn serve(replies: Vec<Vec<u8>>) -> (u16, JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        for reply in replies {
            let Ok((mut s, _)) = l.accept() else { return };
            // read the request head
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap_or(0) == 1 {
                head.push(b[0]);
            }
            let _ = s.write_all(&reply);
        }
    });
    (port, h)
}

/// What each stack makes of the reply: `Ok(body)` or an error.
fn both(reply: &[u8]) -> (Result<Vec<u8>, NetError>, Result<Vec<u8>, fetch::HttpError>) {
    let (port, h) = serve(vec![reply.to_vec(), reply.to_vec()]);
    let url = format!("http://127.0.0.1:{port}/x");
    let client = Client::new(ClientConfig { stall_timeout: Duration::from_secs(5), ..ClientConfig::default() }).unwrap();
    let got_net = client.get(&url).send().and_then(lcc_net::Response::bytes);
    let cancel = AtomicBool::new(false);
    let limits = fetch::Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel: &cancel };
    let got_fetch = fetch::get(&fetch::Url::parse(&url).unwrap(), &[], &limits).and_then(|mut r| r.read_to_end(1 << 20, &limits));
    h.join().unwrap();
    (got_net, got_fetch)
}

/// The numbers a server sends are `1*DIGIT` (chunk sizes `1*HEXDIG`): a sign, a `0x` or trailing text is refused by
/// both, never read as a number.
#[test]
fn both_stacks_read_the_numbers_a_server_sends_alike() {
    let ok: &[&[u8]] = &[
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhello\r\n0\r\n\r\n",
    ];
    for reply in ok {
        let (n, f) = both(reply);
        assert_eq!((n.as_deref().ok(), f.as_deref().ok()), (Some(&b"hello"[..]), Some(&b"hello"[..])), "{}", String::from_utf8_lossy(reply));
    }
    let refused: &[&[u8]] = &[
        b"HTTP/1.1 200 OK\r\nContent-Length: +5\r\n\r\nhello",
        b"HTTP/1.1 200 OK\r\nContent-Length: -5\r\n\r\nhello",
        b"HTTP/1.1 200 OK\r\nContent-Length: 0x5\r\n\r\nhello",
        b"HTTP/1.1 200 OK\r\nContent-Length: 5x\r\n\r\nhello",
        b"HTTP/1.1 200 OK\r\nContent-Length: \r\n\r\nhello",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+5\r\nhello\r\n0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0x5\r\nhello\r\n0\r\n\r\n",
        b"HTTP/1.1 +200 OK\r\nContent-Length: 5\r\n\r\nhello",
        b"HTTP/1.1 2x0 OK\r\nContent-Length: 5\r\n\r\nhello",
    ];
    for reply in refused {
        let (n, f) = both(reply);
        assert!(n.is_err() && f.is_err(), "{}: net {n:?}, fetch {f:?}", String::from_utf8_lossy(reply));
    }
}

/// Both refuse a response head with far too many headers or over 64 KiB, and accept a normal one. The header-count
/// limits themselves differ (`net` 256, `fetch` about 200): no real server is near either, so the cases stay clear
/// of both.
#[test]
fn both_stacks_bound_the_response_head_alike() {
    let head = |headers: usize, value: usize| {
        let mut r = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n".to_vec();
        for i in 0..headers {
            r.extend_from_slice(format!("X-H{i}: {}\r\n", "v".repeat(value)).as_bytes());
        }
        r.extend_from_slice(b"\r\nok");
        r
    };
    let (n, f) = both(&head(150, 10));
    assert!(n.is_ok() && f.is_ok(), "net {n:?}, fetch {f:?}");
    for (count, value) in [(300, 10), (10, 70 * 1024 / 10)] {
        let (n, f) = both(&head(count, value));
        assert!(n.is_err() && f.is_err(), "{count} headers of {value} bytes: net {n:?}, fetch {f:?}");
    }
}
