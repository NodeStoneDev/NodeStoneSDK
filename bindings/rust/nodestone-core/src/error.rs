//! Error type shared across the safe wrapper.
//!
//! Every SDK call funnels through [`Error::from_sdk`], which snapshots the
//! `NodestoneError` detail (code, code name, message, original URL, nsfid) into
//! owned Rust data before the FFI buffer goes out of scope.

use std::fmt;

use nodestone_sys as sys;

/// Re-exported numeric SDK error codes for matching on [`Error::code`].
pub mod codes {
    pub use nodestone_sys::{
        NS_ERROR_CANCELLED as CANCELLED, NS_ERROR_CA_BUNDLE_MISSING as CA_BUNDLE_MISSING,
        NS_ERROR_DOWNLOAD_FAILED as DOWNLOAD_FAILED,
        NS_ERROR_INTEGRITY_FAILURE as INTEGRITY_FAILURE, NS_ERROR_INTERNAL as INTERNAL,
        NS_ERROR_INVALID_ARGUMENT as INVALID_ARGUMENT,
        NS_ERROR_MANIFEST_REJECTED as MANIFEST_REJECTED, NS_ERROR_NOT_FOUND as NOT_FOUND,
        NS_ERROR_NOT_INITIALISED as NOT_INITIALISED, NS_ERROR_NO_USABLE_SOURCE as NO_USABLE_SOURCE,
        NS_ERROR_REVISION_ROLLBACK as REVISION_ROLLBACK,
        NS_ERROR_SIGNATURE_FAILURE as SIGNATURE_FAILURE,
        NS_ERROR_SOURCE_UNREACHABLE as SOURCE_UNREACHABLE,
        NS_ERROR_STORAGE_FAILURE as STORAGE_FAILURE, NS_ERROR_TORRENT_INVALID as TORRENT_INVALID,
        NS_ERROR_TORRENT_UNAVAILABLE as TORRENT_UNAVAILABLE, NS_OK as OK,
    };
}

/// Result alias for the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// A failure reported by the Nodestone SDK, or a local wrapper fault.
#[derive(Debug, Clone)]
pub struct Error {
    /// Numeric SDK error code (`NS_OK` = 0, never stored here).
    pub code: i32,
    /// Stable symbolic name, e.g. `"NotFound"`, `"IntegrityFailure"`.
    pub code_name: String,
    /// Human-readable message from the SDK.
    pub message: String,
    /// The original URL involved, when the SDK reports one.
    pub orig_url: Option<String>,
    /// The nsfid involved, when the SDK reports one.
    pub nsfid: Option<String>,
}

impl Error {
    /// Capture the detail currently held in `err`. Call only after a non-`NS_OK`
    /// return, while `err` is still owned by the caller.
    pub fn from_sdk(err: &sys::NodestoneError) -> Self {
        let orig_url = {
            let s = err.orig_url_str();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        };
        let nsfid = {
            let s = err.nsfid_str();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        };
        Error {
            code: err.code,
            code_name: err.code_name().to_string(),
            message: err.message_str(),
            orig_url,
            nsfid,
        }
    }

    /// A wrapper-side error that never touched the SDK.
    pub fn local(message: impl Into<String>) -> Self {
        Error {
            code: sys::NS_ERROR_INTERNAL,
            code_name: "Internal".to_string(),
            message: message.into(),
            orig_url: None,
            nsfid: None,
        }
    }

    /// True when the failure is a transient source/network problem worth retrying.
    pub fn is_transient(&self) -> bool {
        matches!(
            self.code,
            sys::NS_ERROR_SOURCE_UNREACHABLE | sys::NS_ERROR_NO_USABLE_SOURCE
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code_name)?;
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
