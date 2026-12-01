//! A tiny JSON-lines control channel on loopback: `{"cmd": "<id>", "params": {…}}` per line, one
//! reply line each. The window work is checked by scripts through this, never by OS-level input.
//! Not the app's channel (that sits in heavy crates); no token, loopback only, demo only.

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::mpsc::{Receiver, Sender, channel};

pub struct Request {
    pub line: Value,
    pub reply: Sender<String>,
}

pub fn spawn(port: u16, wake: impl Fn() + Send + Clone + 'static) -> Result<Receiver<Request>, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|e| format!("control port {port}: {e}"))?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (tx, wake) = (tx.clone(), wake.clone());
            std::thread::spawn(move || serve(stream, tx, wake));
        }
    });
    Ok(rx)
}

fn serve(stream: std::net::TcpStream, tx: Sender<Request>, wake: impl Fn()) {
    let Ok(mut out) = stream.try_clone() else { return };
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(v) => {
                let (rtx, rrx) = channel();
                if tx.send(Request { line: v, reply: rtx }).is_err() {
                    return;
                }
                wake();
                rrx.recv_timeout(std::time::Duration::from_secs(10)).unwrap_or_else(|_| r#"{"ok":false,"error":"no answer from the window"}"#.into())
            }
            Err(e) => serde_json::json!({"ok": false, "error": format!("bad JSON: {e}")}).to_string(),
        };
        if writeln!(out, "{reply}").is_err() {
            return;
        }
    }
}
