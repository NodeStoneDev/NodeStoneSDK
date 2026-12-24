//! Entry-index (`nsci`) document parsing and verification helpers.
//!
//! `parse_nsci_document` itself leaves the digest empty. The fetch path hashes
//! the verified bytes and fills it; this module holds the pure helpers that
//! the fetch path and tests share.

use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::protocol::manifest::{parse_nsci_document, NsciDocument};

/// Converts the `sha256:<64 hex>` prefix used by a v0.12 manifest into the
/// bare digest used as a `direct_file` key.
pub fn digest_from_reference(reference: &str) -> Result<&str> {
    let digest = reference.strip_prefix("sha256:").ok_or_else(|| {
        Error::new(
            ErrorCode::ManifestRejected,
            format!("nsci is '{reference}', expected the prefix 'sha256:'"),
        )
        .with_phase(ErrorPhase::Parse)
    })?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::new(
            ErrorCode::ManifestRejected,
            format!("nsci '{digest}' is not 64 lowercase hex characters"),
        )
        .with_phase(ErrorPhase::Parse));
    }
    Ok(digest)
}

/// Parses an entry-index document and binds it to the digest of its verified
/// bytes.
pub fn parse_verified_nsci(bytes: &[u8], digest: &str) -> Result<NsciDocument> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        Error::new(
            ErrorCode::ManifestRejected,
            "the entry-index document is not valid UTF-8",
        )
        .with_phase(ErrorPhase::Parse)
    })?;
    let mut document = parse_nsci_document(text)?;
    document.sha256 = digest.to_string();
    Ok(document)
}
