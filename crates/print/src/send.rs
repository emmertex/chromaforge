//! Sending a print to an IPP printer: pick the format the printer takes (PDF, else one JPEG job
//! per page), submit with the copy count, then follow the job until it finishes or `wait` runs out.
//! On Windows a printer named by its system name (what the Windows Print dialog shows, e.g.
//! `HP OfficeJet` or `\\server\printer`) goes through the print spooler instead
//! ([`lcc_winspool`]): each page is rendered at the job's resolution and drawn on the printer.
//!
//! Sources: RFC 8011 (Print-Job, Get-Job-Attributes, job states). Own design.

use std::time::Duration;
use web_time::Instant;

use lcc_layout::render::{PhotoSource, RenderOptions, render_page};
use lcc_layout::{Document, PT_PER_INCH};

use crate::ipp::{self, JobState};
use crate::output::{PdfOptions, to_jpeg_icc, to_pdf};
use crate::text::ShapedText;
use crate::{PrintError, PrintSettings, Result};

/// How a job went to the printer.
#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    /// `application/pdf` or `image/jpeg`.
    pub format: String,
    /// One job id per submitted document.
    pub jobs: Vec<i32>,
    pub pages: usize,
    pub copies: u32,
    /// The last job's state when the wait ended (`None` when the printer did not say).
    pub state: Option<JobState>,
    pub warnings: Vec<String>,
}

/// Who sends, and how long to follow the job.
#[derive(Clone, Debug)]
pub struct SendOptions {
    pub user: String,
    pub title: String,
    pub pdf: PdfOptions,
    /// How long to poll the job state after submitting (zero: don't poll).
    pub wait: Duration,
    pub poll: Duration,
}

/// Whether `printer` is a system printer name (the Windows print spooler) rather than a URI.
pub fn is_system_printer(printer: &str) -> bool {
    let p = printer.trim();
    !p.is_empty() && !p.contains("://")
}

/// Checks `printer` before anything is rendered: an `ipp://` / `ipps://` URI, or on Windows a
/// system printer name.
pub fn check_printer(printer: &str) -> Result<()> {
    if is_system_printer(printer) && lcc_winspool::AVAILABLE {
        return Ok(());
    }
    ipp::IppUri::parse(printer).map(|_| ())
}

/// The printers to offer: on Windows the system's printers first (by name, the default first),
/// then those the CUPS / IPP `server` shares. A CUPS server that doesn't answer is an error only
/// when there are no system printers either.
pub fn find_printers(server: &str) -> Result<Vec<ipp::PrinterEntry>> {
    merge_printers(lcc_winspool::printers(), || ipp::cups_printers(server))
}

/// The system's printers, then the CUPS server's. A source that fails is an error when the other gave nothing to
/// offer: "no printers" is never how a failed listing reads.
fn merge_printers(
    system: lcc_winspool::Result<Vec<lcc_winspool::Printer>>,
    cups: impl FnOnce() -> Result<Vec<ipp::PrinterEntry>>,
) -> Result<Vec<ipp::PrinterEntry>> {
    let (mut out, failed): (Vec<ipp::PrinterEntry>, _) = match system {
        Ok(list) => (
            list.into_iter()
                .map(|p| ipp::PrinterEntry {
                    info: if p.default { "(Windows, default)".into() } else { "(Windows)".into() },
                    uri: p.name.clone(),
                    name: p.name,
                })
                .collect(),
            None,
        ),
        // there is no system print spooler on this platform
        Err(lcc_winspool::Error::Unsupported) => (Vec::new(), None),
        Err(e) => (Vec::new(), Some(e)),
    };
    match cups() {
        Ok(more) => out.extend(more),
        Err(e) if out.is_empty() => {
            return Err(match failed {
                Some(w) => PrintError::Ipp(format!("{w}; the CUPS server: {e}")),
                None => e,
            });
        }
        Err(e) => log::warn!("the CUPS server didn't list its printers: {e}"),
    }
    match failed {
        Some(w) if out.is_empty() => Err(PrintError::Ipp(w.to_string())),
        Some(w) => {
            log::warn!("{w}");
            Ok(out)
        }
        None => Ok(out),
    }
}

/// What went wrong in the Windows spooler, keeping what kind of failure it was.
fn spooler_error(printer: &str, e: lcc_winspool::Error) -> PrintError {
    use lcc_winspool::Error;
    match e {
        Error::Cancelled => PrintError::Cancelled,
        Error::Invalid(s) => PrintError::Invalid(format!("{printer}: {s}")),
        Error::Render(s) => PrintError::Output(s),
        e @ (Error::System(_) | Error::Unsupported) => PrintError::Ipp(format!("{printer}: {e}")),
    }
}

/// Renders `doc` and prints it on `uri`.
///
/// The printer is asked which formats it takes; when it can't be asked, PDF is sent. A job the
/// printer aborts or cancels is an error. On Windows a system printer name prints through the
/// spooler ([`send_to_system_printer`]).
pub fn send_to_printer(
    uri: &str,
    doc: &Document,
    settings: &PrintSettings,
    photos: &dyn PhotoSource,
    text: &ShapedText,
    opt: &SendOptions,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Sent> {
    if is_system_printer(uri) && lcc_winspool::AVAILABLE {
        return send_to_system_printer(uri, doc, settings, photos, text, opt, None, progress);
    }
    ipp::IppUri::parse(uri)?;
    let copies = lcc_winspool::clamp_copies(settings.job.copies);
    let mut warnings = Vec::new();
    let formats = match ipp::printer_info(uri) {
        Ok(info) => Some(info),
        Err(e) => {
            warnings.push(format!("could not ask the printer for its formats ({e}); sending PDF"));
            None
        }
    };
    let pdf_ok = formats.as_ref().is_none_or(|i| i.accepts("application/pdf"));
    let jpeg_ok = formats.as_ref().is_some_and(|i| i.accepts("image/jpeg"));
    let (format, files, pages) = if pdf_ok {
        let out = to_pdf(doc, settings, photos, text, &opt.pdf, progress)?;
        warnings.extend(out.warnings);
        ("application/pdf", out.files, out.pages)
    } else if jpeg_ok {
        let out = to_jpeg_icc(doc, settings, photos, text, opt.pdf.photo_profile.as_deref().map(Vec::as_slice), progress)?;
        warnings.extend(out.warnings);
        ("image/jpeg", out.files, out.pages)
    } else {
        let list = formats.map(|i| i.formats.join(", ")).unwrap_or_default();
        return Err(PrintError::Ipp(format!("the printer takes neither PDF nor JPEG (it takes: {list})")));
    };
    // the printer's own options, less those it says it doesn't offer
    let driver = match &formats {
        Some(info) => {
            let (d, w) = settings.job.driver.supported_by(&info.options);
            warnings.extend(w);
            d
        }
        None => settings.job.driver.clone(),
    };
    let mut jobs = Vec::new();
    let n = files.len();
    for (i, bytes) in files.iter().enumerate() {
        let name = if n > 1 { format!("{} ({}/{n})", opt.title, i + 1) } else { opt.title.clone() };
        jobs.push(ipp::print_job_with(uri, &opt.user, &name, format, copies, &driver, bytes)?);
    }
    let state = match jobs.last() {
        Some(&id) if id > 0 && !opt.wait.is_zero() => follow(uri, &opt.user, id, opt.wait, opt.poll),
        _ => None,
    };
    if let Some(s) = &state
        && (s.state == JobState::ABORTED || s.state == JobState::CANCELED)
    {
        let why = if s.message.is_empty() { s.reasons.join(", ") } else { s.message.clone() };
        return Err(PrintError::Ipp(format!("the printer {} the job: {why}", s.label())));
    }
    Ok(Sent { format: format.to_string(), jobs, pages, copies, state, warnings })
}

/// Prints `doc` on the Windows printer `name` through the spooler: every page rendered at the
/// job's resolution (8 bits; the photos already in the printer profile's space when one is set)
/// and handed to the driver with the paper size, orientation and copy count. `output` prints to
/// a file instead of the printer's port (drivers such as Microsoft Print to PDF). The spooler
/// reports no job state, and the IPP-only printer options (paper type, tray, quality, sides) are
/// set in the printer's own preferences instead.
#[allow(clippy::too_many_arguments)]
pub fn send_to_system_printer(
    name: &str,
    doc: &Document,
    settings: &PrintSettings,
    photos: &dyn PhotoSource,
    text: &ShapedText,
    opt: &SendOptions,
    output: Option<std::path::PathBuf>,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Sent> {
    doc.validate()?;
    let copies = lcc_winspool::clamp_copies(settings.job.copies);
    let pages = doc.pages.len();
    let mm = 25.4 / PT_PER_INCH;
    let job = lcc_winspool::Job {
        printer: name.trim().to_string(),
        title: opt.title.clone(),
        copies,
        pages,
        paper_mm: [doc.page.size.w * mm, doc.page.size.h * mm],
        output,
    };
    let mut warnings = Vec::new();
    if settings.job.color.bit16 {
        warnings.push("the Windows print spooler takes 8-bit pages; 16-bit output needs PDF".into());
    }
    if !settings.job.driver.is_empty() {
        warnings.push("paper type, tray, quality and two-sided printing are set in the printer's own preferences for a Windows printer".into());
    }
    let dpi = settings.job.dpi;
    let mut page_warnings = Vec::new();
    let r = lcc_winspool::print(
        &job,
        &mut |i| {
            let p = doc.pages.get(i).ok_or("no such page")?;
            let ro = RenderOptions { dpi, include_bleed: false, show_guides: false, page: i + 1, pages };
            let r = render_page(&doc.page, p, photos, text, &ro).map_err(|e| e.to_string())?;
            crate::output::source_ok(photos).map_err(|e| e.to_string())?;
            page_warnings.extend(r.warnings.into_iter().map(|w| format!("page {}: {w}", i + 1)));
            let (width, height) = (r.image.width, r.image.height);
            Ok(lcc_winspool::PageImage { rgba: r.image.data.into_flattened(), width, height })
        },
        progress,
    );
    let printed = r.map_err(|e| spooler_error(name.trim(), e))?;
    warnings.extend(page_warnings);
    warnings.extend(printed.warnings);
    // the copies the driver will make, which is not always what was asked
    Ok(Sent { format: "windows-spooler".into(), jobs: Vec::new(), pages: printed.pages, copies: printed.copies, state: None, warnings })
}

/// A ready-made document sent with [`submit_document`].
#[derive(Clone, Debug, PartialEq)]
pub struct Submitted {
    /// The printer's job id (0 when it gave none).
    pub job: i32,
    /// Options the printer doesn't offer (left to its default), or that it couldn't be asked.
    pub warnings: Vec<String>,
}

/// Prints a ready-made document (`ticket.format`: `application/pdf` or `image/jpeg`) on the IPP
/// printer at `uri`, as it is: no rendering. The printer is asked first which formats and options
/// it takes: a format it lists as not taken is an error, an option it doesn't offer is left to its
/// default with a warning, and a printer that can't be asked is sent the document anyway (with a
/// warning), except for a certificate it doesn't trust, which stops it. `pins`: certificate
/// fingerprints trusted for these requests only ([`ipp::send_pinned`]).
pub fn submit_document(uri: &str, ticket: &ipp::JobTicket<'_>, document: &[u8], pins: &[String]) -> Result<Submitted> {
    ipp::IppUri::parse(uri)?;
    if document.is_empty() {
        return Err(PrintError::Invalid("the document is empty".into()));
    }
    let mut warnings = Vec::new();
    let driver = match ipp::printer_info_pinned(uri, pins) {
        Ok(info) => {
            if !info.formats.is_empty() && !info.accepts(ticket.format) {
                return Err(PrintError::Ipp(format!("the printer doesn't take {} (it takes: {})", ticket.format, info.formats.join(", "))));
            }
            let (d, w) = ticket.driver.supported_by(&info.options);
            warnings.extend(w);
            d
        }
        Err(e @ PrintError::UntrustedCertificate { .. }) => return Err(e),
        Err(e) => {
            warnings.push(format!("could not ask the printer for its formats and options ({e}); sent as asked"));
            ticket.driver.clone()
        }
    };
    let t = ipp::JobTicket { driver: &driver, copies: lcc_winspool::clamp_copies(ticket.copies), ..*ticket };
    let job = ipp::print_job_pinned(uri, &t, document, pins)?;
    Ok(Submitted { job, warnings })
}

/// Polls the job state until it is final or `wait` passes; `None` when the printer won't say.
fn follow(uri: &str, user: &str, id: i32, wait: Duration, poll: Duration) -> Option<JobState> {
    let until = Instant::now() + wait;
    let mut last = None;
    loop {
        match ipp::job_state(uri, user, id) {
            Ok(s) => {
                let done = s.is_final();
                last = Some(s);
                if done {
                    return last;
                }
            }
            Err(_) => return last,
        }
        if Instant::now() >= until {
            return last;
        }
        std::thread::sleep(poll.min(until.saturating_duration_since(Instant::now())));
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    fn entry(name: &str) -> ipp::PrinterEntry {
        ipp::PrinterEntry { name: name.into(), uri: format!("ipp://h/printers/{name}"), info: String::new() }
    }

    /// A list that couldn't be had is an error, not "no printers".
    #[test]
    fn a_failed_listing_is_not_an_empty_one() {
        use lcc_winspool::{Error, Printer};
        let system = |n: &str| Ok(vec![Printer { name: n.into(), default: true }]);
        let down = || Err(Error::System("the spooler is stopped".into()));
        let no_cups = || Err(PrintError::Ipp("refused".into()));
        let names = |r: Result<Vec<ipp::PrinterEntry>>| r.map(|l| l.into_iter().map(|p| p.name).collect::<Vec<_>>());

        assert_eq!(names(merge_printers(system("A"), || Ok(vec![entry("B")]))), Ok(vec!["A".into(), "B".into()]));
        assert_eq!(names(merge_printers(system("A"), no_cups)), Ok(vec!["A".into()]));
        assert_eq!(names(merge_printers(Err(Error::Unsupported), || Ok(vec![]))), Ok(vec![]), "no spooler here is no failure");
        assert_eq!(merge_printers(Err(Error::Unsupported), no_cups).unwrap_err(), PrintError::Ipp("refused".into()));
        assert_eq!(names(merge_printers(down(), || Ok(vec![entry("B")]))), Ok(vec!["B".into()]));
        let e = merge_printers(down(), || Ok(vec![])).unwrap_err().to_string();
        assert!(e.contains("spooler is stopped"), "{e}");
        let e = merge_printers(down(), no_cups).unwrap_err().to_string();
        assert!(e.contains("spooler is stopped") && e.contains("refused"), "{e}");
    }

    #[test]
    fn spooler_failures_keep_their_kind() {
        use lcc_winspool::Error;
        assert_eq!(spooler_error("P", Error::Cancelled), PrintError::Cancelled);
        assert!(matches!(spooler_error("P", Error::Invalid("paper".into())), PrintError::Invalid(s) if s == "P: paper"));
        assert!(matches!(spooler_error("P", Error::Render("no photo".into())), PrintError::Output(s) if s == "no photo"));
        assert!(matches!(spooler_error("P", Error::System("x".into())), PrintError::Ipp(s) if s.starts_with("P: ")));
    }
}
