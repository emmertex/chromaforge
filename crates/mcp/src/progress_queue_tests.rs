//! What stdin may send, and what waits while a call runs: bad lines, overlong lines, floods and
//! cancellations, all through [`Server::serve`].

use super::*;
use crate::Backend;
use std::io::{BufReader, Cursor, Read};
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, Sender, channel};

/// The contract's figures (see `progress.rs`).
const LINE_CAP: usize = 16 * 1024 * 1024;
const QUEUE_CAP: usize = 1024;
const QUEUE_BYTES: usize = 32 * 1024 * 1024;

/// Far longer than any step takes; only a regression waits this long.
const PATIENCE: Duration = Duration::from_secs(30);

/// Stdin in stages: each chunk is delivered once its gate opens, so a test decides what has arrived
/// by the time the backend is where it wants it.
struct Staged {
    chunks: VecDeque<(Option<Receiver<()>>, Cursor<Vec<u8>>)>,
    pulled: Arc<AtomicUsize>,
    ended: Option<Sender<()>>,
}

impl Read for Staged {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while let Some((gate, chunk)) = self.chunks.front_mut() {
            if let Some(gate) = gate.take() {
                gate.recv_timeout(PATIENCE).map_err(std::io::Error::other)?;
            }
            let n = chunk.read(buf)?;
            if n > 0 {
                self.pulled.fetch_add(n, Ordering::SeqCst);
                return Ok(n);
            }
            self.chunks.pop_front();
        }
        if let Some(ended) = self.ended.take() {
            let _ = ended.send(());
        }
        Ok(0)
    }
}

/// Replies as they are written; `pinged` is set once the reply to the ping `"sentinel"` is out.
#[derive(Clone, Default)]
struct Watched {
    bytes: Arc<Mutex<Vec<u8>>>,
    pinged: Arc<AtomicBool>,
}

impl Write for Watched {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.windows(10).any(|w| w == b"\"sentinel\"") {
            self.pinged.store(true, Ordering::SeqCst);
        }
        lock(&self.bytes).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Watched {
    fn replies(&self) -> Vec<Value> {
        String::from_utf8(lock(&self.bytes).clone()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

/// What the backend's first call does before it returns.
enum FirstCall {
    Returns,
    /// Wait until all of stdin has been handed to the server.
    UntilInputEnds(Receiver<()>),
    /// Wait until stdin has not been read for a while, and note how much was.
    UntilReadingStops(Arc<AtomicUsize>, Arc<AtomicUsize>),
}

/// Records the commands run. `app.export` runs at its photo boundaries until the ping
/// `"sentinel"` is answered (everything sent before that ping has then been read), or cancelled.
struct Script {
    ran: Arc<Mutex<Vec<String>>>,
    started: Sender<()>,
    pinged: Arc<AtomicBool>,
    hook: Option<ProgressHook>,
    first: FirstCall,
}

impl Backend for Script {
    fn call(&mut self, _: &str, params: Value) -> Result<Value, String> {
        let command = params["command"].as_str().unwrap_or_default().to_string();
        lock(&self.ran).push(command.clone());
        let _ = self.started.send(());
        match std::mem::replace(&mut self.first, FirstCall::Returns) {
            FirstCall::Returns => {}
            FirstCall::UntilInputEnds(ended) => ended.recv_timeout(PATIENCE).map_err(|e| e.to_string())?,
            FirstCall::UntilReadingStops(pulled, seen) => {
                let began = Instant::now();
                let (mut last, mut since) = (0, Instant::now());
                while since.elapsed() < Duration::from_millis(500) && began.elapsed() < PATIENCE {
                    let now = pulled.load(Ordering::SeqCst);
                    if now != last {
                        (last, since) = (now, Instant::now());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                seen.store(last, Ordering::SeqCst);
            }
        }
        if command != "app.export" {
            return Ok(json!({}));
        }
        let hook = self.hook.as_mut().ok_or("an export has a progress hook")?;
        let began = Instant::now();
        loop {
            let answered = self.pinged.load(Ordering::SeqCst);
            if !hook(0, 2, "photo.png") {
                return Ok(json!({"cancelled": true}));
            }
            if answered {
                return Ok(json!({"cancelled": false}));
            }
            if began.elapsed() > PATIENCE {
                return Err("the sentinel ping was never answered".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn has_ui(&self) -> bool {
        false
    }

    fn describe(&self) -> String {
        "test".into()
    }

    fn set_progress(&mut self, hook: Option<ProgressHook>) {
        self.hook = hook;
    }
}

fn lines(messages: &[Value]) -> Vec<u8> {
    messages.iter().flat_map(|m| format!("{m}\n").into_bytes()).collect()
}

fn run(id: impl Into<Value>, command: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id.into(),"method":"tools/call","params":{"name":"run_command","arguments":{"command":command}}})
}

fn export(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"export","arguments":{"dir":"unused"}}})
}

fn cancel(id: impl Into<Value>) -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id.into()}})
}

fn sentinel() -> Value {
    json!({"jsonrpc":"2.0","id":"sentinel","method":"ping"})
}

/// A request for a method the server has not got: cheap to answer, and answered only once it runs.
fn nothing(id: u64, pad: usize) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"x/nothing","params":{"pad":"a".repeat(pad)}})
}

/// Serve `first`, then `rest` once the backend has been entered. Returns (commands run, replies).
fn staged(first: Value, rest: Vec<u8>) -> (Vec<String>, Vec<Value>) {
    let (started_tx, started_rx) = channel();
    let ran = Arc::new(Mutex::new(Vec::new()));
    let out = Watched::default();
    let input = Staged {
        chunks: VecDeque::from([(None, Cursor::new(lines(&[first]))), (Some(started_rx), Cursor::new(rest))]),
        pulled: Arc::default(),
        ended: None,
    };
    let backend = Script { ran: ran.clone(), started: started_tx, pinged: out.pinged.clone(), hook: None, first: FirstCall::Returns };
    Server::new(Box::new(backend)).serve(BufReader::new(input), out.clone()).unwrap();
    let ran = lock(&ran).clone();
    (ran, out.replies())
}

fn reply(replies: &[Value], id: impl Into<Value>) -> Option<&Value> {
    let id = id.into();
    replies.iter().find(|r| r["id"] == id)
}

fn plain(input: Vec<u8>) -> Vec<Value> {
    let out = Watched::default();
    let (started, _) = channel();
    let backend = Script { ran: Arc::default(), started, pinged: out.pinged.clone(), hook: None, first: FirstCall::Returns };
    Server::new(Box::new(backend)).serve(Cursor::new(input), out.clone()).unwrap();
    out.replies()
}

/// A line that is not UTF-8 gets a parse error and the session goes on.
#[test]
fn a_line_that_is_not_utf8_is_answered_and_the_session_goes_on() {
    let mut input = lines(&[nothing(1, 0)]);
    input.extend_from_slice(b"{\"id\":\xff}\n");
    input.extend(lines(&[sentinel()]));
    let replies = plain(input);
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert_eq!((replies[1]["id"].clone(), replies[1]["error"]["code"].clone()), (Value::Null, json!(-32700)), "{replies:?}");
    assert!(replies[1]["error"]["message"].as_str().unwrap().contains("UTF-8"), "{replies:?}");
    assert_eq!(replies[2]["id"], "sentinel");
}

/// The line cap, at, below and above it; the line ending is not counted.
#[test]
fn a_line_longer_than_the_cap_is_refused_and_the_next_is_read() {
    let frame = nothing(1, 0).to_string().len();
    for (length, read) in [(LINE_CAP - 1, true), (LINE_CAP, true), (LINE_CAP + 1, false), (LINE_CAP + 2, false), (LINE_CAP + 70_000, false)] {
        for ending in ["\n", "\r\n"] {
            let mut input = nothing(1, length - frame).to_string().into_bytes();
            assert_eq!(input.len(), length);
            input.extend_from_slice(ending.as_bytes());
            input.extend(lines(&[sentinel()]));
            let replies = plain(input);
            assert_eq!(replies.len(), 2, "{length} {ending:?}");
            let got = (replies[0]["id"].clone(), replies[0]["error"]["code"].clone());
            if read {
                assert_eq!(got, (json!(1), json!(-32601)), "{length} {ending:?}");
            } else {
                assert_eq!(got, (Value::Null, json!(-32600)), "{length} {ending:?}");
                assert!(replies[0]["error"]["message"].as_str().unwrap().contains("longer than"), "{length} {ending:?}");
            }
            assert_eq!(replies[1]["id"], "sentinel", "{length}");
        }
    }
    // the last line need not end in a newline, whichever side of the cap it is on
    for (length, code) in [(LINE_CAP, -32601), (LINE_CAP + 1, -32600)] {
        let replies = plain(nothing(1, length - frame).to_string().into_bytes());
        assert_eq!((replies.len(), replies[0]["error"]["code"].clone()), (1, json!(code)), "{length}");
    }
}

/// Stdin is not read ahead without limit while a call runs.
#[test]
fn stdin_is_left_unread_while_a_call_runs() {
    let big = json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"pad":"a".repeat(1 << 20)}});
    let mut input = lines(&[run(1, "slow")]);
    for _ in 0..80 {
        input.extend(lines(std::slice::from_ref(&big)));
    }
    let total = input.len();
    let pulled = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicUsize::new(0));
    let out = Watched::default();
    let (started, _keep) = channel();
    let first = FirstCall::UntilReadingStops(pulled.clone(), seen.clone());
    let backend = Script { ran: Arc::default(), started, pinged: out.pinged.clone(), hook: None, first };
    let reader = Staged { chunks: VecDeque::from([(None, Cursor::new(input))]), pulled: pulled.clone(), ended: None };
    Server::new(Box::new(backend)).serve(BufReader::new(reader), out.clone()).unwrap();
    let seen = seen.load(Ordering::SeqCst);
    // what may be held: the queue (32 MiB and one line) and a few lines on their way to it
    assert!(seen > 0 && seen < QUEUE_BYTES + (10 << 20), "read {seen} of {total} bytes while the first call ran");
    assert_eq!(pulled.load(Ordering::SeqCst), total, "all of it is read once there is room");
    assert!(out.replies().iter().any(|r| r["id"] == 1));
}

/// Stdout nobody reads until the gate opens.
struct Stalled {
    gate: Option<Receiver<()>>,
}

impl Write for Stalled {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Some(gate) = self.gate.take() {
            gate.recv_timeout(PATIENCE).map_err(std::io::Error::other)?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A client that does not read its replies stops the server taking on more, so they do not pile up.
#[test]
fn unread_replies_hold_back_further_requests() {
    let input = lines(&(0..500).map(|i| run(i, "work")).collect::<Vec<_>>());
    let ran = Arc::new(Mutex::new(Vec::new()));
    let (open, gate) = channel();
    let (started, _keep) = channel();
    let backend = Script { ran: ran.clone(), started, pinged: Arc::default(), hook: None, first: FirstCall::Returns };
    let held = std::thread::scope(|scope| {
        let watch = scope.spawn(|| {
            let began = Instant::now();
            let (mut last, mut since) = (0, Instant::now());
            while (last == 0 || since.elapsed() < Duration::from_millis(500)) && began.elapsed() < PATIENCE {
                let now = lock(&ran).len();
                if now != last {
                    (last, since) = (now, Instant::now());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = open.send(());
            last
        });
        Server::new(Box::new(backend)).serve(Cursor::new(input), Stalled { gate: Some(gate) }).unwrap();
        watch.join().unwrap()
    });
    // 64 replies waiting, one being written and one waiting to join them
    assert!((1..=70).contains(&held), "{held} calls ran with nobody reading");
    assert_eq!(lock(&ran).len(), 500, "all of them run once the client reads");
}

/// A flood during an export: requests beyond the queue's limit are refused with their ids, and a
/// cancel behind them is still read.
#[test]
fn requests_beyond_the_queue_limit_are_refused_and_a_cancel_behind_them_is_read() {
    for extra in [0, 1, 3] {
        let n = (QUEUE_CAP + extra) as u64;
        let mut rest: Vec<Value> = (0..n).map(|i| nothing(100 + i, 0)).collect();
        rest.push(cancel(1));
        rest.push(sentinel());
        let (ran, replies) = staged(export(1), lines(&rest));
        assert_eq!(ran, ["app.export"]);
        assert!(reply(&replies, 1).is_none(), "{extra}: the export was cancelled, so it has no reply");
        let code = |i: u64| reply(&replies, 100 + i).map(|r| r["error"]["code"].clone());
        assert_eq!(code(0), Some(json!(-32601)), "{extra}");
        assert_eq!(code(QUEUE_CAP as u64 - 1), Some(json!(-32601)), "{extra}: the last that fits runs");
        for i in QUEUE_CAP as u64..n {
            assert_eq!(code(i), Some(json!(-32000)), "{extra}: request {i} is refused");
            assert!(reply(&replies, 100 + i).unwrap()["error"]["message"].as_str().unwrap().contains("waiting"));
        }
        assert_eq!(replies.len(), n as usize + 1, "every request but the cancelled one is answered once");
    }
}

/// The queue's byte limit refuses a request that would not fit, whatever their number.
#[test]
fn requests_beyond_the_queue_byte_limit_are_refused() {
    let pad = 4 << 20;
    let fits = (QUEUE_BYTES / nothing(100, pad).to_string().len()) as u64;
    let mut rest: Vec<Value> = (0..fits + 1).map(|i| nothing(100 + i, pad)).collect();
    rest.push(sentinel());
    let (_, replies) = staged(export(1), lines(&rest));
    let code = |i: u64| reply(&replies, 100 + i).map(|r| r["error"]["code"].clone());
    assert_eq!(code(fits - 1), Some(json!(-32601)));
    assert_eq!(code(fits), Some(json!(-32000)));
}

/// A cancel for a request still waiting behind an export withdraws it: it never runs and is never
/// answered. The others wait their turn as before.
#[test]
fn a_cancel_withdraws_a_request_waiting_behind_an_export() {
    let rest = lines(&[run(2, "photo.delete"), run("2", "keep.string"), run(3, "keep.number"), cancel(2), sentinel()]);
    let (ran, replies) = staged(export(1), rest);
    assert_eq!(ran, ["app.export", "keep.string", "keep.number"]);
    assert!(reply(&replies, 2).is_none(), "{replies:?}");
    for id in [json!(1), json!("2"), json!(3)] {
        assert!(reply(&replies, id.clone()).is_some(), "{id}: {replies:?}");
    }
}

/// The same inside a batch (older clients): the withdrawn request is left out of it.
#[test]
fn a_cancel_withdraws_a_request_from_a_waiting_batch() {
    let batch = json!([run(2, "photo.delete"), run(3, "keep.me")]);
    let (ran, replies) = staged(export(1), lines(&[batch, cancel(2), sentinel()]));
    assert_eq!(ran, ["app.export", "keep.me"]);
    let batch = replies.iter().find_map(Value::as_array).unwrap();
    assert_eq!(batch.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(), [json!(3)]);
    // a batch with nothing left in it is not sent at all
    let (ran, replies) = staged(export(1), lines(&[json!([run(2, "photo.delete")]), cancel(2), sentinel()]));
    assert_eq!(ran, ["app.export"]);
    assert_eq!(replies.len(), 2, "{replies:?}");
}

/// A cancel that arrived while an ordinary call ran also reaches the request queued behind it.
#[test]
fn a_cancel_withdraws_a_request_waiting_behind_an_ordinary_call() {
    let (started_tx, started_rx) = channel();
    let (ended_tx, ended_rx) = channel();
    let ran = Arc::new(Mutex::new(Vec::new()));
    let out = Watched::default();
    let input = Staged {
        chunks: VecDeque::from([
            (None, Cursor::new(lines(&[run(1, "slow")]))),
            (Some(started_rx), Cursor::new(lines(&[run(2, "photo.delete"), cancel(2), run(3, "keep.me")]))),
        ]),
        pulled: Arc::default(),
        ended: Some(ended_tx),
    };
    let first = FirstCall::UntilInputEnds(ended_rx);
    let backend = Script { ran: ran.clone(), started: started_tx, pinged: out.pinged.clone(), hook: None, first };
    Server::new(Box::new(backend)).serve(BufReader::new(input), out.clone()).unwrap();
    assert_eq!(*lock(&ran), ["slow", "keep.me"]);
    let replies = out.replies();
    assert!(reply(&replies, 2).is_none() && reply(&replies, 1).is_some() && reply(&replies, 3).is_some(), "{replies:?}");
}

/// Only a cancel notification naming the running request stops it: not one naming another request,
/// the same digits as a string, or nothing, and not a message that carries an `id` of its own.
#[test]
fn only_a_cancel_notification_naming_the_running_request_stops_it() {
    let mut with_an_id = cancel(1);
    with_an_id["id"] = json!(9);
    let nameless = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{}});
    let other_method = json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"requestId":1}});
    for message in [cancel(2), cancel("1"), with_an_id, nameless, other_method] {
        let (_, replies) = staged(export(1), lines(&[message.clone(), sentinel()]));
        let done = reply(&replies, 1).unwrap_or_else(|| panic!("{message} stopped the export: {replies:?}"));
        assert_eq!(done["result"]["structuredContent"]["cancelled"], false, "{message}");
    }
    // the one that does stop it
    let (_, replies) = staged(export(1), lines(&[cancel(1), sentinel()]));
    assert!(reply(&replies, 1).is_none(), "{replies:?}");
}
