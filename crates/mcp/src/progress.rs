//! Stdio progress and cancellation between photos. The backend keeps its session on the
//! serving thread; only stdin and stdout move to transport threads. Other calls wait in order.
//!
//! What stdin can make the server hold is limited: a line's length ([`MAX_REQUEST_LINE`]), the
//! lines read ahead ([`INBOX_LINES`]), the requests waiting their turn ([`MAX_WAITING`],
//! [`MAX_WAITING_BYTES`]) and the replies not yet written ([`OUTBOX_LINES`]). A cancellation
//! reaches the running request and any still waiting.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{INVALID_REQUEST, PARSE_ERROR, Server, error, response};
use crate::backend::ProgressHook;

/// Longest request line read from stdin, without its line ending.
const MAX_REQUEST_LINE: usize = 16 * 1024 * 1024;
/// Lines read ahead of the serving thread; beyond that stdin is left unread.
const INBOX_LINES: usize = 4;
/// Lines waiting behind the running call, at most; during an export a further request is refused
/// (stdin is still read, for a cancel).
const MAX_WAITING: usize = 1024;
/// And the bytes of those lines.
const MAX_WAITING_BYTES: usize = 32 * 1024 * 1024;
/// Replies ahead of stdout; beyond that the serving thread waits for the client to read.
const OUTBOX_LINES: usize = 64;
/// JSON-RPC server error: too many requests are waiting.
const SERVER_BUSY: i64 = -32000;

/// Why a line of stdin is not a request to run.
enum Refusal {
    NotUtf8,
    TooLong,
}

impl Refusal {
    fn reply(&self) -> String {
        match self {
            Self::NotUtf8 => error(Value::Null, PARSE_ERROR, "parse error: the line is not UTF-8"),
            Self::TooLong => error(Value::Null, INVALID_REQUEST, format!("request line longer than {MAX_REQUEST_LINE} bytes; it was not run")),
        }
        .to_string()
    }
}

enum Input {
    Line(String),
    Refused(Refusal),
    Failed(std::io::Error),
    Closed,
    OutputFailed,
}

/// An input waiting its turn, with the ids of the requests in it (what a cancel may name).
struct Waiting {
    input: Input,
    ids: Vec<Value>,
}

impl Waiting {
    fn bytes(&self) -> usize {
        match &self.input {
            Input::Line(line) => line.len(),
            _ => 0,
        }
    }
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Waiting>,
    bytes: usize,
}

impl Queue {
    fn push(&mut self, input: Input, ids: Vec<Value>) {
        let item = Waiting { input, ids };
        self.bytes = self.bytes.saturating_add(item.bytes());
        self.items.push_back(item);
    }

    fn pop(&mut self) -> Option<Input> {
        let item = self.items.pop_front()?;
        self.bytes = self.bytes.saturating_sub(item.bytes());
        Some(item.input)
    }

    fn is_full(&self) -> bool {
        self.items.len() >= MAX_WAITING || self.bytes >= MAX_WAITING_BYTES
    }

    fn has_room_for(&self, bytes: usize) -> bool {
        self.items.len() < MAX_WAITING && self.bytes.saturating_add(bytes) <= MAX_WAITING_BYTES
    }

    /// Takes the cancelled request out: it is not run and gets no reply. A batch keeps the rest.
    fn withdraw(&mut self, id: &Value) {
        self.items.retain_mut(|item| {
            if !item.ids.contains(id) {
                return true;
            }
            let Input::Line(line) = &mut item.input else { return true };
            let Ok(Value::Array(mut batch)) = serde_json::from_str::<Value>(line) else { return false };
            batch.retain(|message| request_id(message) != Some(id));
            if batch.is_empty() {
                return false;
            }
            *line = Value::Array(batch).to_string();
            item.ids.retain(|other| other != id);
            true
        });
        self.bytes = self.items.iter().map(Waiting::bytes).sum();
    }
}

fn is_id(id: &Value) -> bool {
    id.is_string() || id.is_number()
}

/// The id of `message`, when it is a request.
fn request_id(message: &Value) -> Option<&Value> {
    message.get("method").and_then(Value::as_str)?;
    message.get("id").filter(|id| is_id(id))
}

/// The ids of the requests in a line, one message or a batch.
fn request_ids(line: &Value) -> Vec<Value> {
    match line {
        Value::Array(batch) => batch.iter().filter_map(request_id).cloned().collect(),
        message => request_id(message).cloned().into_iter().collect(),
    }
}

/// The request a `notifications/cancelled` names. A message with an `id` of its own is not one.
fn cancelled_request(message: &Value) -> Option<&Value> {
    if message.get("method").and_then(Value::as_str) != Some("notifications/cancelled") || message.get("id").is_some() {
        return None;
    }
    message.get("params")?.get("requestId").filter(|id| is_id(id))
}

/// A `ping` that can be answered ahead of the queue.
fn is_ping(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("ping")
        && request_id(message).is_some()
        && message.get("params").is_none_or(|p| p.is_null() || p.is_object())
}

/// The replies to a line that found no room: one per request in it, by id. Notifications get none,
/// and a line that is neither is answered without an id.
fn busy_replies(line: &Value) -> Option<Value> {
    let busy = |id: Value| error(id, SERVER_BUSY, "too many requests are waiting for the running call; send it again when that has ended");
    if let Value::Array(batch) = line {
        let replies: Vec<Value> = batch.iter().filter_map(request_id).cloned().map(busy).collect();
        return (!replies.is_empty()).then_some(Value::Array(replies));
    }
    match request_id(line) {
        Some(id) => Some(busy(id.clone())),
        None if line.get("method").is_some() => None,
        None => Some(busy(Value::Null)),
    }
}

/// The request a backend is running between two photo boundaries.
#[derive(Clone, Copy)]
struct Running<'a> {
    id: &'a Value,
    cancelled: &'a AtomicBool,
}

#[derive(Clone)]
pub(super) struct Wire {
    /// `None` once serving has ended: the reader's next send then fails and it stops, even while a
    /// backend still holds a progress hook.
    inbox: Arc<Mutex<Option<Receiver<Input>>>>,
    out: SyncSender<Option<String>>,
    failed: Arc<AtomicBool>,
    waiting: Arc<Mutex<Queue>>,
}

impl Wire {
    fn send(&self, reply: String) -> std::io::Result<()> {
        self.out.send(Some(reply)).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "MCP output closed"))
    }

    /// Files one input. A cancel acts at once, on the running request or a waiting one. While a
    /// call runs, `ping` is answered at once and what finds no room is refused. Everything else
    /// waits its turn.
    fn take(&self, input: Input, running: Option<Running>) {
        let line = match input {
            Input::Line(line) => line,
            Input::Refused(refusal) => {
                let full = running.is_some() && !lock(&self.waiting).has_room_for(0);
                if full {
                    let _ = self.send(refusal.reply());
                } else {
                    lock(&self.waiting).push(Input::Refused(refusal), Vec::new());
                }
                return;
            }
            end => {
                lock(&self.waiting).push(end, Vec::new());
                return;
            }
        };
        let message: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if let Some(id) = cancelled_request(&message) {
            match running {
                Some(running) if running.id == id => running.cancelled.store(true, Ordering::Relaxed),
                _ => lock(&self.waiting).withdraw(id),
            }
            return;
        }
        if running.is_some() {
            // (a send fails only once stdout has, which the hook sees in `failed`)
            if is_ping(&message) {
                let _ = self.send(response(message["id"].clone(), json!({})).to_string());
                return;
            }
            if !lock(&self.waiting).has_room_for(line.len()) {
                if let Some(reply) = busy_replies(&message) {
                    let _ = self.send(reply.to_string());
                }
                return;
            }
        }
        let ids = request_ids(&message);
        lock(&self.waiting).push(Input::Line(line), ids);
    }

    /// Takes in what stdin has delivered, without waiting for more. Between calls it stops at a
    /// full queue and leaves the rest unread; during one it reads on, so that a cancel is seen.
    fn take_delivered(&self, running: Option<Running>) {
        loop {
            if self.failed.load(Ordering::Acquire) || (running.is_none() && lock(&self.waiting).is_full()) {
                return;
            }
            let next = match lock(&self.inbox).as_ref() {
                Some(inbox) => inbox.try_recv(),
                None => return,
            };
            match next {
                Ok(input) => self.take(input, running),
                // (the writer keeps a sender, so a reader that ends always says so first)
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return,
            }
        }
    }

    /// The next input, waiting for stdin.
    fn receive(&self) -> std::io::Result<Input> {
        let inbox = lock(&self.inbox);
        let received = inbox.as_ref().and_then(|inbox| inbox.recv().ok());
        received.ok_or_else(|| std::io::Error::other("MCP input disconnected without EOF"))
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One line of `input` without its ending; `None` at the end of input. A line longer than `max` is
/// read to its end and dropped, holding no more than `max` of it.
fn read_request(input: &mut impl BufRead, max: usize) -> std::io::Result<Option<Result<String, Refusal>>> {
    let mut line = Vec::new();
    // room for the longest line and its "\r\n"
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(2);
    if (&mut *input).take(limit).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    let ended = line.last() == Some(&b'\n');
    if ended {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    if line.len() > max {
        if !ended {
            skip_line(input)?;
        }
        return Ok(Some(Err(Refusal::TooLong)));
    }
    line.shrink_to_fit();
    Ok(Some(String::from_utf8(line).map_err(|_| Refusal::NotUtf8)))
}

/// Reads past the next newline (or to the end), keeping nothing.
fn skip_line(input: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let buffered = match input.fill_buf() {
            Ok(buffered) => buffered,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buffered.is_empty() {
            return Ok(());
        }
        let newline = buffered.iter().position(|&b| b == b'\n');
        let used = newline.map_or(buffered.len(), |at| at.saturating_add(1));
        input.consume(used);
        if newline.is_some() {
            return Ok(());
        }
    }
}

fn read_input(mut input: impl BufRead, tx: SyncSender<Input>) {
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            let next = match read_request(&mut input, MAX_REQUEST_LINE) {
                Ok(Some(Ok(line))) => Input::Line(line),
                Ok(Some(Err(refusal))) => Input::Refused(refusal),
                Ok(None) => Input::Closed,
                Err(e) => Input::Failed(e),
            };
            let last = matches!(next, Input::Closed | Input::Failed(_));
            if tx.send(next).is_err() || last {
                return;
            }
        }
    }));
    if read.is_err() {
        let _ = tx.send(Input::Failed(std::io::Error::other("MCP input thread panicked")));
    }
}

impl Server {
    /// Serve process stdin once, writing replies to `output` (normally stdout).
    ///
    /// The caller must finish the process after this returns. On output failure, the single
    /// stdin worker can remain blocked until process exit; it owns no backend or borrowed data.
    /// Further calls are refused, including after EOF, so blocked readers cannot accumulate.
    pub fn serve_stdio(&mut self, output: impl Write + Send) -> std::io::Result<()> {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if STARTED.swap(true, Ordering::AcqRel) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "MCP stdin already claimed"));
        }
        let (in_tx, in_rx) = std::sync::mpsc::sync_channel(INBOX_LINES);
        let reader_tx = in_tx.clone();
        let reader = match std::thread::Builder::new().name("mcp-input".into()).spawn(move || read_input(BufReader::new(std::io::stdin()), reader_tx))
        {
            Ok(reader) => reader,
            Err(error) => {
                STARTED.store(false, Ordering::Release);
                return Err(error);
            }
        };
        let served = self.serve_messages(in_rx, in_tx, output);
        let read = if reader.is_finished() { reader.join().map_err(|_| std::io::Error::other("MCP input thread panicked")) } else { Ok(()) };
        served.and(read)
    }

    pub(super) fn serve_wire(&mut self, input: impl BufRead + Send, output: impl Write + Send) -> std::io::Result<()> {
        std::thread::scope(|scope| {
            let (in_tx, in_rx) = std::sync::mpsc::sync_channel(INBOX_LINES);
            let reader_tx = in_tx.clone();
            let reader = std::thread::Builder::new().name("mcp-input".into()).spawn_scoped(scope, move || read_input(input, reader_tx))?;
            let served = self.serve_messages(in_rx, in_tx, output);
            let read = reader.join().map_err(|_| std::io::Error::other("MCP input thread panicked"));
            served.and(read)
        })
    }

    fn serve_messages(&mut self, in_rx: Receiver<Input>, in_tx: SyncSender<Input>, output: impl Write + Send) -> std::io::Result<()> {
        std::thread::scope(|scope| {
            let (out_tx, out_rx) = std::sync::mpsc::sync_channel::<Option<String>>(OUTBOX_LINES);
            let failed = Arc::new(AtomicBool::new(false));
            let wire = Wire { inbox: Arc::new(Mutex::new(Some(in_rx))), out: out_tx, failed: failed.clone(), waiting: Arc::new(Mutex::default()) };
            let writer = std::thread::Builder::new().name("mcp-output".into()).spawn_scoped(scope, move || -> std::io::Result<()> {
                let mut output = output;
                let written = (|| -> std::io::Result<()> {
                    while let Ok(Some(line)) = out_rx.recv() {
                        output.write_all(line.as_bytes())?;
                        output.write_all(b"\n")?;
                        output.flush()?;
                    }
                    Ok(())
                })();
                if written.is_err() {
                    failed.store(true, Ordering::Release);
                    // wakes a serving thread waiting for stdin; a full inbox means it is not waiting
                    let _ = in_tx.try_send(Input::OutputFailed);
                }
                written
            })?;
            self.wire = Some(wire.clone());
            let served = (|| -> std::io::Result<()> {
                loop {
                    // a cancel already delivered withdraws its request before that is taken up
                    wire.take_delivered(None);
                    if wire.failed.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let waiting = lock(&wire.waiting).pop();
                    let Some(input) = waiting else {
                        let input = wire.receive()?;
                        wire.take(input, None);
                        continue;
                    };
                    match input {
                        Input::Line(line) => {
                            if let Some(reply) = self.handle_line(&line) {
                                wire.send(reply)?;
                            }
                        }
                        Input::Refused(refusal) => wire.send(refusal.reply())?,
                        Input::Failed(e) => return Err(e),
                        Input::Closed | Input::OutputFailed => return Ok(()),
                    }
                }
            })();
            self.wire = None;
            lock(&wire.inbox).take();
            // A backend that panicked while clearing its progress hook may still hold a sender.
            let _ = wire.out.send(None);
            drop(wire);
            let written = writer.join().map_err(|_| std::io::Error::other("MCP output thread panicked")).and_then(|r| r);
            written.and(served)
        })
    }

    /// Called at photo boundaries, including completion. EOF finishes the pending export;
    /// cancellation stops before the next photo. No file scan or output deletion is needed:
    /// the existing writer replaces each whole file atomically.
    pub(super) fn progress_hook(&self) -> Option<ProgressHook> {
        let wire = self.wire.clone()?;
        let (id, token) = self.current.clone()?;
        let suppress = self.suppress.clone();
        let mut last = None;
        let mut reported: Option<Instant> = None;
        Some(Box::new(move |done, total, name| {
            wire.take_delivered(Some(Running { id: &id, cancelled: &suppress }));
            if suppress.load(Ordering::Relaxed) || wire.failed.load(Ordering::Acquire) {
                suppress.store(true, Ordering::Relaxed);
                return false;
            }
            if let Some(token) = &token
                && total > 0
                && last.is_none_or(|last| done > last)
                && (done == total || reported.is_none_or(|at| at.elapsed() >= Duration::from_millis(100)))
            {
                last = Some(done);
                reported = Some(Instant::now());
                let message = if done < total {
                    format!("Exporting {name} ({} of {total})", done.saturating_add(1))
                } else {
                    format!("Exported {total} photo(s)")
                };
                let notification = json!({"jsonrpc":"2.0","method":"notifications/progress",
                    "params":{"progressToken":token,"progress":done,"total":total,"message":message}});
                let _ = wire.send(notification.to_string());
            }
            true
        }))
    }
}

#[cfg(test)]
#[path = "progress_tests.rs"]
mod shutdown_tests;

#[cfg(test)]
#[path = "progress_queue_tests.rs"]
mod queue_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_lock_recovers_after_panic() {
        let state = Arc::new(Mutex::new(VecDeque::new()));
        let held = state.clone();
        let _ = std::thread::spawn(move || {
            held.lock().unwrap().push_back(7);
            let _guard = held.lock().unwrap();
            panic!("synthetic transport panic");
        })
        .join();
        assert_eq!(lock(&state).pop_front(), Some(7));
        lock(&state).push_back(8);
        assert_eq!(lock(&state).pop_front(), Some(8));
    }
}
