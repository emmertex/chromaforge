//! Crate error type.

use thiserror::Error;

/// Fallible operation error (parsers never panic).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PsdError {
    /// Truncated input.
    #[error("unexpected end of data at offset {offset} (needed {needed} more bytes)")]
    UnexpectedEof {
        /// Section-relative start offset.
        offset: usize,
        /// Missing byte count.
        needed: usize,
    },
    /// Four-byte signature mismatch.
    #[error("invalid signature {found:?}, expected {expected}")]
    InvalidSignature {
        /// Expected signature(s).
        expected: &'static str,
        /// Actual bytes.
        found: [u8; 4],
    },
    /// Header version != 1 (PSD) or 2 (PSB).
    #[error("unsupported file version {0}")]
    UnsupportedVersion(u16),
    /// Dimension, count, or allocation exceeded safety limit.
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    /// Structurally invalid data.
    #[error("invalid data: {0}")]
    Invalid(String),
    /// Decompression failure.
    #[error("decompression failed: {0}")]
    Decompress(String),
    /// The caller asked to stop ([`crate::PsdBuilder::build_cancellable`]).
    #[error("cancelled")]
    Cancelled,
    /// Unsupported feature or encoding.
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl PsdError {
    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        PsdError::Invalid(msg.into())
    }
}

/// Convenience alias.
pub type Result<T, E = PsdError> = std::result::Result<T, E>;
