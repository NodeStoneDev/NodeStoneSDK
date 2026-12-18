//! Stable error codes and the error type shared by the core.

use std::fmt;

/// Numeric constants for callers that match on SDK error codes directly.
///
/// The names match the 0.4 Rust wrapper so existing launchers keep compiling.
pub mod codes {
    pub const OK: i32 = 0;
    pub const INVALID_ARGUMENT: i32 = 1;
    pub const NOT_INITIALISED: i32 = 2;
    pub const SOURCE_UNREACHABLE: i32 = 10;
    pub const MANIFEST_REJECTED: i32 = 11;
    pub const NO_USABLE_SOURCE: i32 = 12;
    pub const REVISION_ROLLBACK: i32 = 13;
    pub const INTEGRITY_FAILURE: i32 = 14;
    pub const NOT_FOUND: i32 = 20;
    pub const TORRENT_UNAVAILABLE: i32 = 30;
    pub const TORRENT_INVALID: i32 = 31;
    pub const DOWNLOAD_FAILED: i32 = 32;
    pub const CANCELLED: i32 = 33;
    pub const STORAGE_FAILURE: i32 = 40;
    pub const SIGNATURE_FAILURE: i32 = 41;
    pub const CA_BUNDLE_MISSING: i32 = 42;
    pub const UPLOAD_DISABLED: i32 = 43;
    pub const METADATA_UNAVAILABLE: i32 = 44;
    pub const DISK_FULL: i32 = 45;
    pub const INTERNAL: i32 = 99;
}

/// Result alias for the core.
pub type Result<T> = std::result::Result<T, Error>;

/// Numeric error codes. The values are part of the public contract: append new
/// codes, never renumber existing ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ErrorCode {
    Ok = 0,
    InvalidArgument = 1,
    NotInitialised = 2,
    SourceUnreachable = 10,
    ManifestRejected = 11,
    NoUsableSource = 12,
    RevisionRollback = 13,
    IntegrityFailure = 14,
    NotFound = 20,
    TorrentUnavailable = 30,
    TorrentInvalid = 31,
    DownloadFailed = 32,
    Cancelled = 33,
    StorageFailure = 40,
    SignatureFailure = 41,
    CaBundleMissing = 42,
    UploadDisabled = 43,
    MetadataUnavailable = 44,
    DiskFull = 45,
    InternalError = 99,
}

impl ErrorCode {
    /// Stable symbolic name, matching the 0.4 table for existing codes.
    pub fn name(self) -> &'static str {
        match self {
            ErrorCode::Ok => "Ok",
            ErrorCode::InvalidArgument => "InvalidArgument",
            ErrorCode::NotInitialised => "NotInitialised",
            ErrorCode::SourceUnreachable => "SourceUnreachable",
            ErrorCode::ManifestRejected => "ManifestRejected",
            ErrorCode::NoUsableSource => "NoUsableSource",
            ErrorCode::RevisionRollback => "RevisionRollback",
            ErrorCode::IntegrityFailure => "IntegrityFailure",
            ErrorCode::NotFound => "NotFound",
            ErrorCode::TorrentUnavailable => "TorrentUnavailable",
            ErrorCode::TorrentInvalid => "TorrentInvalid",
            ErrorCode::DownloadFailed => "DownloadFailed",
            ErrorCode::Cancelled => "Cancelled",
            ErrorCode::StorageFailure => "StorageFailure",
            ErrorCode::SignatureFailure => "SignatureFailure",
            ErrorCode::CaBundleMissing => "CaBundleMissing",
            ErrorCode::UploadDisabled => "UploadDisabled",
            ErrorCode::MetadataUnavailable => "MetadataUnavailable",
            ErrorCode::DiskFull => "DiskFull",
            ErrorCode::InternalError => "InternalError",
        }
    }

    /// Numeric value used by the C ABI and bindings.
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    /// Looks up a code by its numeric value, including future/unknown values.
    pub fn from_i32(code: i32) -> Option<ErrorCode> {
        Some(match code {
            0 => ErrorCode::Ok,
            1 => ErrorCode::InvalidArgument,
            2 => ErrorCode::NotInitialised,
            10 => ErrorCode::SourceUnreachable,
            11 => ErrorCode::ManifestRejected,
            12 => ErrorCode::NoUsableSource,
            13 => ErrorCode::RevisionRollback,
            14 => ErrorCode::IntegrityFailure,
            20 => ErrorCode::NotFound,
            30 => ErrorCode::TorrentUnavailable,
            31 => ErrorCode::TorrentInvalid,
            32 => ErrorCode::DownloadFailed,
            33 => ErrorCode::Cancelled,
            40 => ErrorCode::StorageFailure,
            41 => ErrorCode::SignatureFailure,
            42 => ErrorCode::CaBundleMissing,
            43 => ErrorCode::UploadDisabled,
            44 => ErrorCode::MetadataUnavailable,
            45 => ErrorCode::DiskFull,
            99 => ErrorCode::InternalError,
            _ => return None,
        })
    }
}

/// Where a failure happened. This is deliberately coarse; callers use `code`
/// for programmatic decisions and this for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorPhase {
    Parse,
    Http,
    Io,
    Engine,
    Verify,
    Unknown,
}

impl ErrorPhase {
    pub fn name(self) -> &'static str {
        match self {
            ErrorPhase::Parse => "parse",
            ErrorPhase::Http => "http",
            ErrorPhase::Io => "io",
            ErrorPhase::Engine => "engine",
            ErrorPhase::Verify => "verify",
            ErrorPhase::Unknown => "unknown",
        }
    }
}

/// A core failure. Every field is owned so the value can cross threads and
/// outlive the operation that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    pub phase: ErrorPhase,
    pub orig_url: Option<String>,
    pub nsfid: Option<String>,
    pub retryable: bool,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            phase: ErrorPhase::Unknown,
            orig_url: None,
            nsfid: None,
            retryable: false,
        }
    }

    /// Compatibility constructor for local/launcher errors. Keeps the 0.4
    /// Rust wrapper's `Error::local` spelling while the client migrates.
    pub fn local(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, message)
    }

    pub fn with_phase(mut self, phase: ErrorPhase) -> Self {
        self.phase = phase;
        self
    }

    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.orig_url = Some(url.into());
        self
    }

    pub fn with_nsfid(mut self, nsfid: impl Into<String>) -> Self {
        self.nsfid = Some(nsfid.into());
        self
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn code_name(&self) -> &'static str {
        self.code.name()
    }

    pub fn is_transient(&self) -> bool {
        matches!(
            self.code,
            ErrorCode::SourceUnreachable | ErrorCode::NoUsableSource
        ) && self.retryable
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code.name())?;
        if let Some(url) = &self.orig_url {
            write!(f, " [url {url}]")?;
        }
        if let Some(nsfid) = &self.nsfid {
            write!(f, " [nsfid {nsfid}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_keep_their_wire_values_and_names() {
        let table = [
            (ErrorCode::Ok, 0, "Ok"),
            (ErrorCode::InvalidArgument, 1, "InvalidArgument"),
            (ErrorCode::NotInitialised, 2, "NotInitialised"),
            (ErrorCode::SourceUnreachable, 10, "SourceUnreachable"),
            (ErrorCode::ManifestRejected, 11, "ManifestRejected"),
            (ErrorCode::NoUsableSource, 12, "NoUsableSource"),
            (ErrorCode::RevisionRollback, 13, "RevisionRollback"),
            (ErrorCode::IntegrityFailure, 14, "IntegrityFailure"),
            (ErrorCode::NotFound, 20, "NotFound"),
            (ErrorCode::TorrentUnavailable, 30, "TorrentUnavailable"),
            (ErrorCode::TorrentInvalid, 31, "TorrentInvalid"),
            (ErrorCode::DownloadFailed, 32, "DownloadFailed"),
            (ErrorCode::Cancelled, 33, "Cancelled"),
            (ErrorCode::StorageFailure, 40, "StorageFailure"),
            (ErrorCode::SignatureFailure, 41, "SignatureFailure"),
            (ErrorCode::CaBundleMissing, 42, "CaBundleMissing"),
            (ErrorCode::UploadDisabled, 43, "UploadDisabled"),
            (ErrorCode::MetadataUnavailable, 44, "MetadataUnavailable"),
            (ErrorCode::DiskFull, 45, "DiskFull"),
            (ErrorCode::InternalError, 99, "InternalError"),
        ];
        for (code, value, name) in table {
            assert_eq!(code.as_i32(), value);
            assert_eq!(code.name(), name);
            assert_eq!(ErrorCode::from_i32(value), Some(code));
        }
    }
}
