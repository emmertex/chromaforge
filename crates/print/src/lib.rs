//! Print backend: layout settings (`job`), shaped text (`text`), PDF/JPEG output (`output`),
//! printer ICC/adjustments (`color`), pure-Rust IPP/1.1 (`ipp`), job submission (`send`), and virtual printer (`testprinter`).
//! Sources: own design; IPP after RFC 8010/8011.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod color;
pub mod ipp;
pub mod job;
pub mod output;
pub mod review;
pub mod send;
pub mod testprinter;
pub mod text;

pub use job::{
    CutGuides, Destination, ImageSettings, LayoutStyle, PackageSpec, PageOptions, PrintColor, PrintIntent, PrintMedia, PrintSettings, PrintSharpening,
};

/// Errors from building, rendering or sending a print.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum PrintError {
    #[error("print settings: {0}")]
    Invalid(String),
    #[error(transparent)]
    Layout(#[from] lcc_layout::LayoutError),
    #[error("print output: {0}")]
    Output(String),
    #[error("printer: {0}")]
    Ipp(String),
    #[error("print cancelled")]
    Cancelled,
    /// An `ipps://` printer's certificate is not trusted (printers usually sign their own). The
    /// fingerprint is what the user compares with the printer's status page before trusting it.
    #[error(
        "the printer {printer} has a certificate this computer doesn't trust (printers usually make their own). Its SHA-256 fingerprint is {fingerprint}. Compare it with the one on the printer's status or web page, then choose Trust Certificate in the Print Job panel (or run printui.trustCertificate), or turn on trusting printer certificates on first use"
    )]
    UntrustedCertificate { printer: String, fingerprint: String },
}

pub type Result<T> = std::result::Result<T, PrintError>;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ipps;
#[cfg(test)]
mod tests_mockprinter;
#[cfg(test)]
mod tests_robust;
