//! Small byte and text helpers shared by the protocol layer.

use base64::Engine as _;

/// Encodes bytes with the standard Base64 alphabet and padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decodes Base64 leniently: standard or URL-safe alphabet, padding optional.
///
/// This mirrors the protocol's historical decoder, which accepted both
/// alphabets because URLs and signature files are not always generated with
/// padding. A trailing one-character group cannot represent a byte and is
/// rejected.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut normalized: String = text
        .trim()
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    if normalized.is_empty() {
        return Some(Vec::new());
    }
    if !normalized.is_ascii() {
        return None;
    }
    let remainder = normalized.len() % 4;
    if remainder == 1 {
        return None;
    }
    if remainder != 0 {
        normalized.push_str(&"=".repeat(4 - remainder));
    }
    base64::engine::general_purpose::STANDARD
        .decode(normalized.as_bytes())
        .ok()
}

/// Lowercase hexadecimal encoding of arbitrary bytes.
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decodes lowercase or uppercase hexadecimal, returning `None` on malformed
/// input (odd length or a non-hex character).
pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_and_accepts_both_alphabets() {
        let samples: &[&[u8]] = &[
            b"",
            b"a",
            b"ab",
            b"abc",
            b"abcd",
            &[0, 1, 2, 0xff, 0xfe],
            b"https://libraries.minecraft.net/com/mojang/logging/1.1.1/logging-1.1.1.jar",
        ];
        for sample in samples {
            let encoded = base64_encode(sample);
            assert_eq!(base64_decode(&encoded).unwrap(), *sample);
        }
        assert_eq!(base64_encode(br#"{"versions":[]}"#), "eyJ2ZXJzaW9ucyI6W119");
        assert_eq!(base64_decode("Pz8-").unwrap(), b"??>");
        assert_eq!(base64_decode("Pz8+").unwrap(), b"??>");
        assert_eq!(base64_decode("Pz8").unwrap(), b"??");
        assert!(base64_decode("A").is_none());
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(to_hex(&[0, 0x0f, 0xf0, 0xff]), "000ff0ff");
        assert_eq!(from_hex("000FF0ff").unwrap(), vec![0, 0x0f, 0xf0, 0xff]);
        assert!(from_hex("00zz").is_none());
        assert!(from_hex("0").is_none());
    }
}
