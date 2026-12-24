//! Minisign signature parsing and Ed25519 verification.
//!
//! The wire format is four lines: an untrusted comment, a Base64 signature
//! blob, an optional trusted comment, and a global signature over
//! `signature || trusted_comment`. `ED` signs BLAKE2b-512(message); `Ed` is
//! the legacy mode that signs the message bytes directly.

use blake2::{Blake2b512, Digest};
use ed25519_dalek::{Signature, VerifyingKey};

use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::util::base64_decode;

/// Decoded contents of a `.minisig` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinisignSignature {
    /// `Ed` (legacy, direct message) or `ED` (prehashed with BLAKE2b-512).
    pub algorithm: String,
    /// 8 raw bytes.
    pub key_id: Vec<u8>,
    /// 64 raw bytes over the message (or its prehash).
    pub signature: Vec<u8>,
    /// Trusted comment text, possibly empty.
    pub trusted_comment: String,
    /// 64 raw bytes over `signature || trusted_comment`, possibly empty.
    pub global_signature: Vec<u8>,
}

fn signature_error(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::SignatureFailure, message).with_phase(ErrorPhase::Verify)
}

fn signature_bytes(signature: &[u8]) -> Option<Signature> {
    if signature.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 64];
    bytes.copy_from_slice(signature);
    Some(Signature::from_bytes(&bytes))
}

fn verify_ed25519(message: &[u8], signature: &[u8], public_key: &[u8]) -> bool {
    if public_key.len() != 32 {
        return false;
    }
    let Some(signature) = signature_bytes(signature) else {
        return false;
    };
    let mut key_bytes = [0u8; 32];
    key_bytes.copy_from_slice(public_key);
    let Ok(key) = VerifyingKey::from_bytes(&key_bytes) else {
        return false;
    };
    key.verify_strict(message, &signature).is_ok()
}

fn blake2b512(message: &[u8]) -> Vec<u8> {
    let mut hasher = Blake2b512::new();
    hasher.update(message);
    hasher.finalize().to_vec()
}

fn signed_payload(message: &[u8], algorithm: &str, allow_legacy: bool) -> Option<Vec<u8>> {
    match algorithm {
        "ED" => Some(blake2b512(message)),
        "Ed" if allow_legacy => Some(message.to_vec()),
        _ => None,
    }
}

/// Parses a `.minisig` text file.
pub fn parse_minisign_signature(text: &str) -> Result<MinisignSignature> {
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }

    if lines.len() < 2 {
        return Err(signature_error(
            "signature file is truncated (needs at least 2 lines)",
        ));
    }

    let comment = lines[0].trim();
    if !comment.starts_with("untrusted comment:") {
        return Err(signature_error(
            "signature file does not start with an untrusted comment line",
        ));
    }

    let encoded = lines[1].trim();
    let Some(blob) = base64_decode(encoded) else {
        return Err(signature_error("signature payload is not valid base64"));
    };
    if blob.len() != 2 + 8 + 64 {
        return Err(signature_error(format!(
            "signature payload has unexpected length {}",
            blob.len()
        )));
    }

    let algorithm = String::from_utf8_lossy(&blob[..2]).to_string();
    if algorithm != "Ed" && algorithm != "ED" {
        return Err(signature_error(format!(
            "unsupported signature algorithm '{algorithm}'"
        )));
    }

    let mut result = MinisignSignature {
        algorithm,
        key_id: blob[2..10].to_vec(),
        signature: blob[10..74].to_vec(),
        trusted_comment: String::new(),
        global_signature: Vec::new(),
    };

    if lines.len() >= 3 {
        let line = lines[2].trim();
        if let Some(comment) = line.strip_prefix("trusted comment:") {
            result.trusted_comment = comment.trim().to_string();
            if let Some(global_line) = lines.get(3) {
                if let Some(global) = base64_decode(global_line.trim()) {
                    if global.len() == 64 {
                        result.global_signature = global;
                    }
                }
            }
        }
    }

    Ok(result)
}

/// Decodes a Minisign public key line into `(key_id, raw_public_key)`.
///
/// Returns `None` when the Base64, length, or algorithm is wrong.
pub fn decode_minisign_public_key(base64_key: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let blob = base64_decode(base64_key)?;
    if blob.len() != 2 + 8 + 32 {
        return None;
    }
    let algorithm = &blob[..2];
    if algorithm != b"Ed" && algorithm != b"ED" {
        return None;
    }
    Some((blob[2..10].to_vec(), blob[10..42].to_vec()))
}

/// Verifies a parsed signature over `message` with a raw 32-byte key.
///
/// Unlike [`verify_minisign_v012`], this accepts the legacy `Ed` algorithm and
/// does not require a trusted comment. A present global signature is always
/// verified.
pub fn verify_minisign(message: &[u8], signature: &MinisignSignature, public_key: &[u8]) -> bool {
    let Some(payload) = signed_payload(message, &signature.algorithm, true) else {
        return false;
    };
    if !verify_ed25519(&payload, &signature.signature, public_key) {
        return false;
    }
    if !signature.global_signature.is_empty() {
        let mut global_message =
            Vec::with_capacity(signature.signature.len() + signature.trusted_comment.len());
        global_message.extend_from_slice(&signature.signature);
        global_message.extend_from_slice(signature.trusted_comment.as_bytes());
        if !verify_ed25519(&global_message, &signature.global_signature, public_key) {
            return false;
        }
    }
    true
}

/// NCP v0.12 verification: algorithm, trusted comment, namespace, message and
/// global signatures.
///
/// Returns a one-line reason on failure.
pub fn verify_minisign_v012(
    message: &[u8],
    signature: &MinisignSignature,
    public_key: &[u8],
    allow_legacy: bool,
    required_namespace: &str,
) -> std::result::Result<(), String> {
    if signature.algorithm == "Ed" && !allow_legacy {
        return Err(
            "manifest is signed with the legacy 'Ed' algorithm, which NCP v0.12 rejects; re-sign with minisign's default 'ED' mode"
                .to_string(),
        );
    }
    if signature.trusted_comment.is_empty() {
        return Err("signature has no trusted comment, so it cannot bind a namespace".to_string());
    }
    if signature.global_signature.is_empty() {
        return Err("signature has no global signature over its trusted comment".to_string());
    }
    if !required_namespace.is_empty() && !signature.trusted_comment.contains(required_namespace) {
        return Err(format!(
            "trusted comment does not name the namespace '{required_namespace}'"
        ));
    }

    let payload = match signature.algorithm.as_str() {
        "ED" => Some(blake2b512(message)),
        "Ed" if allow_legacy => Some(message.to_vec()),
        _ => None,
    };
    let Some(payload) = payload else {
        return Err("unsupported signature algorithm".to_string());
    };
    if !verify_ed25519(&payload, &signature.signature, public_key) {
        return Err("signature does not verify against any configured public key".to_string());
    }

    let mut global_message =
        Vec::with_capacity(signature.signature.len() + signature.trusted_comment.len());
    global_message.extend_from_slice(&signature.signature);
    global_message.extend_from_slice(signature.trusted_comment.as_bytes());
    if !verify_ed25519(&global_message, &signature.global_signature, public_key) {
        return Err("global signature over the trusted comment does not verify".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_shape_signature_files() {
        let text = "untrusted comment: test\nAAAA\n";
        let error = parse_minisign_signature(text).unwrap_err();
        assert!(error.message.contains("signature"));

        let text = "not an untrusted comment\nAAAA\n";
        let error = parse_minisign_signature(text).unwrap_err();
        assert!(error.message.contains("untrusted comment"));

        let mut blob = b"XX".to_vec();
        blob.extend_from_slice(&[0u8; 8]);
        blob.extend_from_slice(&[1u8; 64]);
        let text = format!(
            "untrusted comment: test\n{}\n",
            crate::util::base64_encode(&blob)
        );
        let error = parse_minisign_signature(&text).unwrap_err();
        assert!(error.message.contains("algorithm"));
    }

    #[test]
    fn rejects_a_public_key_of_the_wrong_length() {
        let encoded = crate::util::base64_encode(&[0u8; 10]);
        assert!(decode_minisign_public_key(&encoded).is_none());
    }
}
