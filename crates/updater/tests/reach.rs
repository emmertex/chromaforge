//! The app updater tells the shared reachability check how its requests end (its own process:
//! the check is global).

use lcc_net::reach::{Reach, status};
use lcc_updater::{Options, check, network_unreachable};
use std::io::{Read, Write};
use std::net::TcpListener;

fn options(port: u16) -> Options {
    Options {
        manifest_url: Some(format!("http://127.0.0.1:{port}/latest.json")),
        extra_origin: Some(format!("http://127.0.0.1:{port}")),
        ..Options::default()
    }
}

#[test]
fn a_check_that_cannot_connect_marks_the_network_unreachable_and_an_answer_marks_it_reachable() {
    assert_eq!(status(), Reach::Unknown, "nothing has been requested yet");
    // a port nothing listens on
    let closed = TcpListener::bind("127.0.0.1:0").expect("a port").local_addr().expect("its address").port();
    assert!(check(&options(closed), None, None).is_err());
    assert!(network_unreachable(), "a refused connection says the network can't be reached");
    // a host that answers, if only with something that isn't a release feed
    let server = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = server.local_addr().expect("its address").port();
    let answering = std::thread::spawn(move || {
        if let Ok((mut conn, _)) = server.accept() {
            let mut buf = [0u8; 1024];
            let _ = conn.read(&mut buf);
            let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    assert!(check(&options(port), None, None).is_err(), "{{}} is not a feed");
    answering.join().expect("the server thread");
    assert!(!network_unreachable(), "a host that answered means the network is reachable");
    assert_eq!(status(), Reach::Reachable);
}
