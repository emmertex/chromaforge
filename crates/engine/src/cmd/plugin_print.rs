//! The plug-ins' `print.*` host calls ([`lcc_plugins::print`]) on the Print module's IPP client
//! ([`lcc_print::ipp`], [`lcc_print::send::submit_document`]): run on the caller's thread (a
//! worker for hooks and jobs; no session needed). An `ipps://` printer's certificate is trusted by
//! the app's list (what the Print module keeps, and its trust-on-first-use setting) or by the
//! fingerprints the user trusted for the plug-in, which are used for that request only.

use lcc_plugins::print::{PrintFailure, PrintJob, PrintTarget};
use lcc_print::PrintError;
use lcc_print::ipp::{self, DriverOptions, JobState, JobTicket, PrinterInfo};
use serde_json::{Value, json};

/// Who a plug-in's jobs are sent as: the person logged in, as the Print module sends them.
fn user() -> String {
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| "user".into())
}

fn failure(e: PrintError) -> PrintFailure {
    match e {
        PrintError::UntrustedCertificate { fingerprint, .. } => PrintFailure::Untrusted { fingerprint },
        e => PrintFailure::Failed(e.to_string()),
    }
}

/// Points, rounded to hundredths.
fn pt(v: f32) -> Value {
    json!((f64::from(v) * 100.0).round() / 100.0)
}

fn state_name(state: i32) -> &'static str {
    match state {
        3 => "idle",
        4 => "processing",
        5 => "stopped",
        _ => "unknown",
    }
}

fn info_json(i: &PrinterInfo) -> Value {
    let o = &i.options;
    json!({
        "name": i.name,
        "state": state_name(i.state),
        "stateCode": i.state,
        "formats": i.formats,
        "media": i.media.iter().map(|m| json!({
            "name": m.name,
            "width": pt(m.size.w),
            "height": pt(m.size.h),
            "margins": m.margins.iter().map(|v| pt(*v)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "mediaDefault": i.media_default,
        "options": {
            "mediaTypes": o.media_types,
            "mediaTypeDefault": o.media_type_default,
            "mediaSources": o.media_sources,
            "mediaSourceDefault": o.media_source_default,
            "qualities": o.qualities,
            "qualityDefault": o.quality_default,
            "sides": o.sides,
            "sidesDefault": o.sides_default,
        },
    })
}

fn state_json(job: i32, s: &JobState) -> Value {
    json!({"job": job, "state": s.label(), "stateCode": s.state, "final": s.is_final(), "reasons": s.reasons, "message": s.message})
}

/// `print.printers`: the printers CUPS server `server` shares.
pub(super) fn printers(server: &str) -> Result<Value, String> {
    let list = ipp::cups_printers(server).map_err(|e| e.to_string())?;
    Ok(Value::Array(list.into_iter().map(|p| json!({"name": p.name, "uri": p.uri, "info": p.info})).collect()))
}

/// `t`, when the printer client reads the host the plug-in host checked from its address: a
/// call is never sent anywhere else.
fn checked(t: &PrintTarget) -> Result<&PrintTarget, PrintFailure> {
    let norm = |h: &str| h.parse::<std::net::Ipv6Addr>().map_or_else(|_| h.to_ascii_lowercase(), |ip| ip.to_string());
    let read = ipp::IppUri::parse(&t.uri).map_err(failure)?;
    if norm(&read.host) != norm(&t.host) {
        return Err(PrintFailure::Failed(format!("{}: the printer's host reads as {:?}, not {:?}; nothing was sent", t.uri, read.host, t.host)));
    }
    Ok(t)
}

/// `print.info`: what the printer says about itself.
pub(super) fn info(t: &PrintTarget) -> Result<Value, PrintFailure> {
    let t = checked(t)?;
    ipp::printer_info_pinned(&t.uri, &t.pins).map(|i| info_json(&i)).map_err(failure)
}

/// `print.send`: the file as it is, with its copies and options → `{job, warnings}`.
pub(super) fn send(t: &PrintTarget, job: &PrintJob) -> Result<Value, PrintFailure> {
    let t = checked(t)?;
    let o = &job.options;
    let driver = DriverOptions {
        media_type: o.media_type.clone(),
        media_source: o.media_source.clone(),
        print_quality: o.print_quality,
        sides: o.sides.clone(),
    };
    let user = user();
    let ticket = JobTicket { user: &user, name: &job.name, format: job.format, copies: job.copies, driver: &driver, media: None };
    let sent = lcc_print::send::submit_document(&t.uri, &ticket, &job.document, &t.pins).map_err(failure)?;
    Ok(json!({"job": sent.job, "warnings": sent.warnings}))
}

/// `print.status`: job `job`'s state on the printer.
pub(super) fn status(t: &PrintTarget, job: i32) -> Result<Value, PrintFailure> {
    let t = checked(t)?;
    ipp::job_state_pinned(&t.uri, &user(), job, &t.pins).map(|s| state_json(job, &s)).map_err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_plugins::print::PrintOptions;
    use lcc_print::testprinter::{TestPrinter, TestPrinterConfig};

    fn target(uri: &str) -> PrintTarget {
        PrintTarget { uri: uri.into(), host: "127.0.0.1".into(), pins: Vec::new() }
    }

    /// The virtual IPP printer: listed as a CUPS server's, its attributes read, a PDF sent with its
    /// copies and options, and the job followed.
    #[test]
    fn a_plugin_prints_on_the_virtual_printer() {
        let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
        let server = printer.uri().trim_start_matches("ipp://").split('/').next().unwrap().to_string();
        let list = printers(&server).unwrap();
        assert_eq!(list[0]["uri"], printer.uri());
        let t = target(printer.uri());
        let i = info(&t).unwrap();
        assert_eq!((i["name"].as_str(), i["state"].as_str()), (Some("Test"), Some("idle")));
        assert!(i["media"].as_array().unwrap().iter().any(|m| m["name"] == "iso_a4_210x297mm" && m["width"].as_f64().unwrap() > 595.0));
        assert_eq!(i["options"]["qualities"], json!([4, 3, 5]));
        let job = PrintJob {
            name: "Sheet".into(),
            format: "application/pdf",
            copies: 3,
            options: PrintOptions { media_type: Some("photographic-matte".into()), media_source: Some("velvet-tray".into()), ..Default::default() },
            document: b"%PDF-1.7 sheet".to_vec(),
        };
        let sent = send(&t, &job).unwrap();
        let n = i32::try_from(sent["job"].as_i64().unwrap()).unwrap();
        assert!(sent["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("velvet-tray")), "{sent}");
        let got = &printer.jobs()[0];
        assert_eq!(
            (got.name.as_str(), got.copies, got.media_type.as_deref(), got.media_source.as_deref()),
            ("Sheet", 3, Some("photographic-matte"), None)
        );
        assert_eq!(got.document, b"%PDF-1.7 sheet");
        let st = status(&t, n).unwrap();
        assert_eq!((st["state"].as_str(), st["final"].as_bool()), (Some("completed"), Some(true)));
        assert!(matches!(status(&t, n + 100), Err(PrintFailure::Failed(_))));
    }

    /// A printer that isn't there, and a format the printer doesn't take, are errors naming why.
    #[test]
    fn failures_say_why() {
        let pdf_only = TestPrinter::start(TestPrinterConfig { formats: vec!["application/pdf".into()], ..TestPrinterConfig::default() }).unwrap();
        let job =
            PrintJob { name: "j".into(), format: "image/jpeg", copies: 1, options: PrintOptions::default(), document: b"\xFF\xD8\xFF".to_vec() };
        match send(&target(pdf_only.uri()), &job) {
            Err(PrintFailure::Failed(e)) => assert!(e.contains("image/jpeg"), "{e}"),
            other => panic!("{other:?}"),
        }
        assert!(pdf_only.jobs().is_empty());
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(matches!(info(&target(&format!("ipp://127.0.0.1:{closed}/"))), Err(PrintFailure::Failed(_))));
        assert!(printers(&format!("127.0.0.1:{closed}")).is_err());
    }

    /// The host the plug-in host checked is the one the printer client contacts, or nothing is sent.
    #[test]
    fn a_printer_address_must_name_the_host_that_was_checked() {
        let other = PrintTarget { uri: "ipp://printer?.evil.example/".into(), host: "printer".into(), pins: Vec::new() };
        assert!(matches!(info(&other), Err(PrintFailure::Failed(e)) if e.contains("nothing was sent")));
        let v6 = PrintTarget { uri: "ipps://[FE80:0::1]:631/x".into(), host: "fe80::1".into(), pins: Vec::new() };
        assert!(checked(&v6).is_ok());
    }
}
