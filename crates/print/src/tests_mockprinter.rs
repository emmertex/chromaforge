//! A misbehaving IPP printer on loopback (completion plan 2.13). The well-behaved virtual printer
//! ([`crate::testprinter`]) covers the happy path; this one answers Get-Printer-Attributes normally and then
//! does something wrong with the Print-Job: an IPP error status, an HTTP error, a closed connection, a reply
//! that is not IPP, an oversized reply. Every case is an error naming what happened, never a panic or a hang.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::ipp::{Attribute, DriverOptions, Group, JobTicket, Message, Value};
use crate::job::builtin_templates;
use crate::send::SendOptions;
use crate::tests::{Gradient, send_opts};
use crate::text::ShapedText;

const GET_PRINTER_ATTRIBUTES: u16 = 0x000B;

fn ipp_reply(code: u16, groups: Vec<Group>) -> Vec<u8> {
    let mut m = Message::request(0, 1, "ipp://x/");
    m.code = code;
    m.groups.extend(groups);
    m.encode().unwrap()
}

fn printer_attributes() -> Vec<u8> {
    ipp_reply(
        0,
        vec![Group {
            tag: 0x04,
            attrs: vec![
                Attribute { tag: 0x42, name: "printer-name".into(), values: vec![Value::Text("Mock".into())] },
                Attribute { tag: 0x23, name: "printer-state".into(), values: vec![Value::Int(3)] },
                Attribute { tag: 0x49, name: "document-format-supported".into(), values: vec![Value::Text("application/pdf".into())] },
                Attribute { tag: 0x44, name: "media-supported".into(), values: vec![Value::Text("iso_a4_210x297mm".into())] },
            ],
        }],
    )
}

fn http(status: &str, body: &[u8]) -> Vec<u8> {
    let mut v =
        format!("HTTP/1.1 {status}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    v.extend_from_slice(body);
    v
}

/// A printer whose Print-Job answer is `job` (raw HTTP bytes; `None` = close without a word). Returns its URI
/// and how many Print-Jobs arrived.
fn mock_printer(job: Option<Vec<u8>>) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let uri = format!("ipp://127.0.0.1:{}/printers/mock", l.local_addr().unwrap().port());
    let jobs = Arc::new(AtomicUsize::new(0));
    let j = jobs.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (job, j) = (job.clone(), j.clone());
            std::thread::spawn(move || answer(s, job.as_deref(), &j));
        }
    });
    (uri, jobs)
}

fn answer(mut s: TcpStream, job: Option<&[u8]>, jobs: &AtomicUsize) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
    while buf.len() < head_end + len {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let op = buf.get(head_end + 2..head_end + 4).map(|b| u16::from_be_bytes([b[0], b[1]])).unwrap_or(0);
    let out = if op == GET_PRINTER_ATTRIBUTES {
        http("200 OK", &printer_attributes())
    } else {
        jobs.fetch_add(1, Ordering::SeqCst);
        match job {
            Some(b) => b.to_vec(),
            None => return, // dropped: the connection closes
        }
    };
    let _ = s.write_all(&out);
    let _ = s.flush();
}

fn print_to(uri: &str) -> crate::Result<crate::send::Sent> {
    let s = builtin_templates().into_iter().find(|(n, _)| n == "2×2 Cells").map(|(_, s)| s).unwrap_or_default();
    let ids: Vec<String> = (0..2).map(|i| format!("IMG_{i:04}")).collect();
    let doc = s.build(&ids).unwrap();
    crate::send::send_to_printer(uri, &doc, &s, &Gradient, &ShapedText::new(), &send_opts(), &mut |_, _| true)
}

/// A reply whose body is a valid acceptance of job 1 padded to `len` bytes (an IPP reader ignores what follows).
fn accepted_of_len(len: usize) -> Vec<u8> {
    let job = Group { tag: 0x02, attrs: vec![Attribute { tag: 0x21, name: "job-id".into(), values: vec![Value::Int(1)] }] };
    let mut body = ipp_reply(0, vec![job]);
    body.resize(len, 0);
    http("200 OK", &body)
}

/// The read cap on a printer's reply.
const CAP: usize = 16 * 1024 * 1024;

#[test]
fn a_misbehaving_printer_is_an_error_naming_what_happened() {
    let cases: Vec<(&str, Option<Vec<u8>>, &str)> = vec![
        ("format refused", Some(http("200 OK", &ipp_reply(0x040A, vec![]))), "0x040a"),
        ("busy", Some(http("200 OK", &ipp_reply(0x0507, vec![]))), "0x0507"),
        ("http 500", Some(http("500 Internal Server Error", b"oops")), "http 500"),
        ("http 401", Some(http("401 Unauthorized", b"")), "password"),
        ("http 426", Some(http("426 Upgrade Required", b"")), "ipps://"),
        ("redirect", Some(http("301 Moved Permanently", b"")), "redirects"),
        ("not found", Some(http("404 Not Found", b"")), "path"),
        ("closed", None, "closed"),
        ("not ipp", Some(http("200 OK", b"<html>printer web page</html>")), "malformed ipp"),
        ("no http", Some(b"\0\0garbage\r\n\r\n".to_vec()), "unexpected response"),
        ("truncated", Some(b"HTTP/1.1 200 OK\r\nContent-Length: 400\r\n\r\n\x01\x01".to_vec()), "closed"),
        ("over the cap", Some(accepted_of_len(CAP + 1)), "larger than"),
    ];
    for (what, job, want) in cases {
        let (uri, jobs) = mock_printer(job);
        let e = print_to(&uri).expect_err(what);
        let msg = e.to_string().to_ascii_lowercase();
        assert!(msg.contains(want), "{what}: {msg}");
        assert_eq!(jobs.load(Ordering::SeqCst), 1, "{what}: the job was sent once, not retried");
    }
}

/// A reply exactly at the cap is read, and so is a chunked one.
#[test]
fn replies_at_the_cap_and_chunked_replies_are_read() {
    let (uri, _) = mock_printer(Some(accepted_of_len(CAP)));
    assert_eq!(print_to(&uri).unwrap().jobs, [1]);
    let job = Group { tag: 0x02, attrs: vec![Attribute { tag: 0x21, name: "job-id".into(), values: vec![Value::Int(5)] }] };
    let ipp = ipp_reply(0, vec![job]);
    let (a, b) = ipp.split_at(7);
    let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
    for part in [a, b] {
        chunked.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        chunked.extend_from_slice(part);
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    let (uri, _) = mock_printer(Some(chunked));
    assert_eq!(print_to(&uri).unwrap().jobs, [5]);
}

/// A printer that accepts the job without saying its id is not followed (nothing to ask about) but is not an
/// error either: the job was taken.
#[test]
fn a_job_accepted_without_details_is_sent() {
    let (uri, jobs) = mock_printer(Some(http("200 OK", &ipp_reply(0, vec![]))));
    let sent = print_to(&uri).unwrap();
    assert_eq!(jobs.load(Ordering::SeqCst), 1);
    assert_eq!((sent.format.as_str(), sent.jobs.as_slice(), sent.state.as_ref()), ("application/pdf", [0].as_slice(), None));
    assert!(sent.warnings.iter().any(|w| w.contains("no job number")), "{:?}", sent.warnings);
}

// ---- a scripted printer: each request is answered by the test ----

/// What a scripted printer was asked: the request, and how many of that operation came before it.
type Script = Box<dyn Fn(&Message, usize) -> Vec<u8> + Send + Sync>;

struct Scripted {
    uri: String,
    seen: Arc<Mutex<Vec<Message>>>,
}

impl Scripted {
    fn start(script: impl Fn(&Message, usize) -> Vec<u8> + Send + Sync + 'static) -> Scripted {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let uri = format!("ipp://127.0.0.1:{}/printers/scripted", l.local_addr().unwrap().port());
        let seen: Arc<Mutex<Vec<Message>>> = Arc::default();
        let (log, script): (_, Script) = (seen.clone(), Box::new(script));
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let Some(body) = request_body(&mut s) else { continue };
                let Ok(m) = Message::decode(&body) else { continue };
                let before = {
                    let mut log = log.lock().unwrap();
                    let n = log.iter().filter(|x| x.code == m.code).count();
                    log.push(m.clone());
                    n
                };
                let _ = s.write_all(&script(&m, before));
                let _ = s.flush();
            }
        });
        Scripted { uri, seen }
    }

    fn asked(&self, op: u16) -> Vec<Message> {
        self.seen.lock().unwrap().iter().filter(|m| m.code == op).cloned().collect()
    }
}

fn request_body(s: &mut TcpStream) -> Option<Vec<u8>> {
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))?;
    while buf.len() < head_end + len {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    Some(buf.split_off(head_end))
}

const PRINT_JOB: u16 = 0x0002;
const GET_JOB: u16 = 0x0009;

fn attributes(formats: &[&str]) -> Vec<u8> {
    let mut attrs = vec![Attribute { tag: 0x42, name: "printer-name".into(), values: vec![Value::Text("Scripted".into())] }];
    if !formats.is_empty() {
        let values = formats.iter().map(|f| Value::Text((*f).into())).collect();
        attrs.push(Attribute { tag: 0x49, name: "document-format-supported".into(), values });
    }
    http("200 OK", &ipp_reply(0, vec![Group { tag: 0x04, attrs }]))
}

fn took(job: i32) -> Vec<u8> {
    let job = Group { tag: 0x02, attrs: vec![Attribute { tag: 0x21, name: "job-id".into(), values: vec![Value::Int(job)] }] };
    http("200 OK", &ipp_reply(0, vec![job]))
}

fn job_is(state: i32) -> Vec<u8> {
    let job = Group { tag: 0x02, attrs: vec![Attribute { tag: 0x23, name: "job-state".into(), values: vec![Value::Int(state)] }] };
    http("200 OK", &ipp_reply(0, vec![job]))
}

/// A printer of `formats` that takes every job and completes it.
fn plain(formats: &'static [&'static str]) -> Scripted {
    Scripted::start(move |m, before| match m.code {
        PRINT_JOB => took(before as i32 + 1),
        GET_JOB => job_is(9),
        _ => attributes(formats),
    })
}

/// Two A4 pages of one photo each.
fn two_pages() -> (crate::PrintSettings, lcc_layout::Document) {
    let mut s = crate::PrintSettings::default();
    s.job.dpi = 72.0;
    let doc = s.build(&["a".to_string(), "b".to_string()]).unwrap();
    assert_eq!(doc.pages.len(), 2);
    (s, doc)
}

fn send(uri: &str, s: &crate::PrintSettings, doc: &lcc_layout::Document, opt: &SendOptions) -> crate::Result<crate::send::Sent> {
    crate::send::send_to_printer(uri, doc, s, &Gradient, &ShapedText::new(), opt, &mut |_, _| true)
}

fn text_of(m: &Message, name: &str) -> String {
    m.attr(0x01, name).and_then(|a| a.values.first()).and_then(Value::as_str).unwrap_or_default().to_string()
}

#[test]
fn a_printer_that_lists_no_formats_is_sent_pdf_by_both_ways_of_printing() {
    let printer = plain(&[]);
    let (s, doc) = two_pages();
    assert_eq!(send(&printer.uri, &s, &doc, &send_opts()).unwrap().format, "application/pdf");
    let d = DriverOptions::default();
    let t = JobTicket { user: "u", name: "n", format: "image/jpeg", copies: 1, driver: &d, media: None };
    assert_eq!(crate::send::submit_document(&printer.uri, &t, b"jpeg", &[]).unwrap().job, 2);
}

#[test]
fn a_printer_that_cannot_be_asked_is_sent_the_job_with_a_warning() {
    let printer = Scripted::start(|m, _| if m.code == PRINT_JOB { took(3) } else { http("200 OK", &ipp_reply(0x0500, vec![])) });
    let (s, doc) = two_pages();
    let mut opt = send_opts();
    opt.wait = Duration::ZERO;
    let sent = send(&printer.uri, &s, &doc, &opt).unwrap();
    assert_eq!((sent.format.as_str(), sent.jobs.as_slice(), sent.state), ("application/pdf", [3].as_slice(), None));
    assert!(sent.warnings.iter().any(|w| w.contains("could not ask")), "{:?}", sent.warnings);
    assert!(printer.asked(GET_JOB).is_empty(), "no wait, no polling");
}

#[test]
fn one_job_per_page_is_numbered_followed_and_reported_when_cut_short() {
    let jpeg: &[&str] = &["image/jpeg"];
    let (mut s, doc) = two_pages();
    let printer = plain(jpeg);
    let sent = send(&printer.uri, &s, &doc, &send_opts()).unwrap();
    assert_eq!(sent.jobs, [1, 2]);
    let names: Vec<String> = printer.asked(PRINT_JOB).iter().map(|m| text_of(m, "job-name")).collect();
    assert_eq!(names, ["Contact sheet (1/2)", "Contact sheet (2/2)"]);
    assert_eq!(printer.asked(GET_JOB).len(), 2, "every job is followed");
    assert!(!sent.warnings.iter().any(|w| w.contains("collated")), "{:?}", sent.warnings);

    // copies of one job per page come out page by page, and that is said
    s.job.copies = 3;
    let sent = send(&plain(jpeg).uri, &s, &doc, &send_opts()).unwrap();
    assert!(sent.warnings.iter().any(|w| w.contains("collated")), "{:?}", sent.warnings);

    // the first page's job aborts although the last completes
    let printer = Scripted::start(move |m, before| match m.code {
        PRINT_JOB => took(before as i32 + 1),
        GET_JOB => job_is(if before == 0 { 8 } else { 9 }),
        _ => attributes(jpeg),
    });
    let e = send(&printer.uri, &s, &doc, &send_opts()).unwrap_err().to_string();
    assert!(e.contains("aborted") && e.contains("page 1 of 2"), "{e}");

    // canceled counts too
    let printer = Scripted::start(move |m, _| match m.code {
        PRINT_JOB => took(4),
        GET_JOB => job_is(7),
        _ => attributes(jpeg),
    });
    assert!(send(&printer.uri, &s, &doc, &send_opts()).unwrap_err().to_string().contains("canceled"));

    // the second page is refused: what is already with the printer is named
    let printer = Scripted::start(move |m, before| match m.code {
        PRINT_JOB if before == 0 => took(41),
        PRINT_JOB => http("200 OK", &ipp_reply(0x0507, vec![])),
        _ => attributes(jpeg),
    });
    let e = send(&printer.uri, &s, &doc, &send_opts()).unwrap_err().to_string();
    assert!(e.contains("page 2 of 2") && e.contains("0x0507") && e.contains("jobs 41"), "{e}");
}

#[test]
fn following_a_job_ends_with_the_wait() {
    let printer = Scripted::start(|m, _| match m.code {
        PRINT_JOB => took(1),
        GET_JOB => job_is(5),
        _ => attributes(&["application/pdf"]),
    });
    let (s, doc) = two_pages();
    let mut opt = send_opts();
    opt.wait = Duration::from_millis(150);
    opt.poll = Duration::ZERO;
    let sent = send(&printer.uri, &s, &doc, &opt).unwrap();
    assert_eq!(sent.state.map(|s| s.state), Some(5), "still processing when the wait ran out");
    let polls = printer.asked(GET_JOB).len();
    assert!((1..=16).contains(&polls), "no busy loop: {polls}");

    // a printer that stops saying how the job goes is not silent success
    let printer = Scripted::start(|m, _| match m.code {
        PRINT_JOB => took(1),
        GET_JOB => http("500 Internal Server Error", b""),
        _ => attributes(&["application/pdf"]),
    });
    let sent = send(&printer.uri, &s, &doc, &send_opts()).unwrap();
    assert!(sent.warnings.iter().any(|w| w.contains("didn't say how job 1 went")), "{:?}", sent.warnings);
}

/// A printer that stops answering is not asked about every job left, each of which could wait as long again.
#[test]
fn a_printer_that_stops_answering_is_not_asked_about_the_other_jobs() {
    let printer = Scripted::start(|m, before| match m.code {
        PRINT_JOB => took(before as i32 + 1),
        GET_JOB => http("500 Internal Server Error", b""),
        _ => attributes(&["image/jpeg"]),
    });
    let (s, doc) = two_pages();
    let sent = send(&printer.uri, &s, &doc, &send_opts()).unwrap();
    assert_eq!(printer.asked(GET_JOB).len(), 1);
    assert!(sent.warnings.iter().any(|w| w.contains("didn't say how job 1 went")), "{:?}", sent.warnings);
    assert!(sent.warnings.iter().any(|w| w.contains("weren't asked about: 1")), "{:?}", sent.warnings);
}

/// The paper chosen in Page Setup goes with the job, when the printer lists it.
#[test]
fn the_page_size_is_sent_as_the_printers_paper() {
    use crate::testprinter::{TestPrinter, TestPrinterConfig};
    let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
    let a4 = lcc_layout::Size::new(595.28, 841.89);
    for landscape in [false, true] {
        let mut s = crate::PrintSettings::default();
        s.set_paper(a4, landscape);
        let doc = s.build(&["a".to_string()]).unwrap();
        let sent = send(printer.uri(), &s, &doc, &send_opts()).unwrap();
        assert!(!sent.warnings.iter().any(|w| w.contains("paper")), "{:?}", sent.warnings);
        assert_eq!(printer.jobs().last().unwrap().media_size, Some([21000, 29700]), "landscape {landscape}");
    }
    // within a millimetre it is that paper; further off it is not
    for (extra, sent_as) in [(2.0, Some([21000, 29700])), (4.0, None)] {
        let mut s = crate::PrintSettings::default();
        s.set_paper(lcc_layout::Size::new(a4.w + extra, a4.h), false);
        let doc = s.build(&["a".to_string()]).unwrap();
        let sent = send(printer.uri(), &s, &doc, &send_opts()).unwrap();
        assert_eq!(printer.jobs().last().unwrap().media_size, sent_as, "{extra} pt wider");
        assert_eq!(sent.warnings.iter().any(|w| w.contains("chooses the paper")), sent_as.is_none(), "{:?}", sent.warnings);
    }
}

#[test]
fn a_printer_is_sent_crop_marks_and_a_file_in_jpeg_says_it_has_none() {
    let (mut s, _) = two_pages();
    s.options.crop_marks = true;
    let doc = s.build(&["a".to_string()]).unwrap();
    for formats in [&["application/pdf"][..], &["image/jpeg"][..]] {
        let formats: &'static [&'static str] = if formats[0] == "application/pdf" { &["application/pdf"] } else { &["image/jpeg"] };
        let sent = send(&plain(formats).uri, &s, &doc, &send_opts()).unwrap();
        assert!(!sent.warnings.iter().any(|w| w.contains("crop marks")), "{formats:?}: {:?}", sent.warnings);
    }
    let out = crate::output::to_jpeg(&doc, &s, &Gradient, &ShapedText::new(), &mut |_, _| true).unwrap();
    assert!(out.warnings.iter().any(|w| w.contains("crop marks")), "{:?}", out.warnings);
    s.options.crop_marks = false;
    let out = crate::output::to_jpeg(&doc, &s, &Gradient, &ShapedText::new(), &mut |_, _| true).unwrap();
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
}

/// The page a printer gets with Crop Marks on is the paper's size, so nothing shrinks it to fit.
#[test]
fn a_printer_gets_a_paper_sized_page_with_crop_marks_on() {
    use crate::testprinter::{TestPrinter, TestPrinterConfig};
    let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
    let mut s = crate::PrintSettings::default();
    s.options.crop_marks = true;
    let doc = s.build(&["a".to_string()]).unwrap();
    send(printer.uri(), &s, &doc, &send_opts()).unwrap();
    let pdf = lopdf::Document::load_mem(&printer.jobs().last().unwrap().document).unwrap();
    let page = *pdf.get_pages().get(&1).unwrap();
    let page = pdf.get_object(page).unwrap().as_dict().unwrap();
    let media: Vec<f32> = page.get(b"MediaBox").unwrap().as_array().unwrap().iter().map(|v| v.as_float().unwrap()).collect();
    assert_eq!(media, [0.0, 0.0, 612.0, 792.0]);
}
