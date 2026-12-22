//! NCP-URL identifier normalization.
//!
//! An NSFID for a URL is `url:` plus the Base64 of the normalized form. The
//! rules are intentionally narrower than RFC 3986 generic normalization:
//! scheme and host are lowercased, one trailing host dot is removed, default
//! ports are dropped, and every path segment is decoded and re-encoded with
//! exactly `A-Za-z0-9-_.~!*()` left literal. Segments that decode to `.`,
//! `..`, a separator, a control byte, or a NUL are rejected instead of repaired.

use base64::Engine as _;

use crate::error::{Error, ErrorCode, Result};

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_literal_segment_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'!' | b'*' | b'(' | b')')
}

fn is_control_byte(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7f
}

/// Percent-encodes one path segment for the NCP-URL identifier layer.
///
/// Non-ASCII bytes are encoded as uppercase `%HH` triplets; the output is
/// byte-oriented because a decoded URL path is not necessarily UTF-8.
pub fn encode_path_segment(segment: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for &byte in segment {
        if is_literal_segment_byte(byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// Percent-decodes one path segment to raw bytes.
///
/// Returns `None` on malformed `%` escapes or an embedded NUL. Dot segments and
/// separators are left for the caller; this function is also used on storage
/// path elements that are not identifiers.
pub fn decode_path_segment(segment: &str) -> Option<Vec<u8>> {
    decode_segment(segment.as_bytes())
}

fn decode_segment(segment: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(segment.len());
    let mut i = 0;
    while i < segment.len() {
        let byte = segment[i];
        if byte == 0 {
            return None;
        }
        if byte != b'%' {
            decoded.push(byte);
            i += 1;
            continue;
        }
        if i + 2 >= segment.len() {
            return None;
        }
        let hi = hex_value(segment[i + 1])?;
        let lo = hex_value(segment[i + 2])?;
        let decoded_byte = (hi << 4) | lo;
        if decoded_byte == 0 {
            return None;
        }
        decoded.push(decoded_byte);
        i += 3;
    }
    Some(decoded)
}

fn normalize_path(raw_path: &str, url: &str) -> Result<String> {
    if raw_path.is_empty() {
        return Ok("/".to_string());
    }
    let mut out = String::with_capacity(raw_path.len());
    for segment in raw_path.split('/').skip(1) {
        let Some(decoded) = decode_segment(segment.as_bytes()) else {
            return Err(invalid(format!(
                "path segment is not valid percent-encoding or contains a NUL: {segment:?} in {url}"
            )));
        };
        if decoded.as_slice() == b"." || decoded.as_slice() == b".." {
            return Err(invalid(format!(
                "path segment decodes to a dot segment (\".\" or \"..\"): {segment:?} in {url}"
            )));
        }
        for &byte in &decoded {
            if is_control_byte(byte) {
                return Err(invalid(format!(
                    "path segment decodes to a control character: {segment:?} in {url}"
                )));
            }
            if byte == b'/' || byte == b'\\' {
                return Err(invalid(format!(
                    "path segment decodes to a path separator (%2F or %5C): {segment:?} in {url}"
                )));
            }
        }
        out.push('/');
        out.push_str(&encode_path_segment(&decoded));
    }
    Ok(out)
}

/// Normalizes a URL into the NCP-URL identifier form.
///
/// Only absolute `http` and `https` URLs without a query or fragment are
/// accepted. The result is a fixed point of this function.
pub fn normalize_url(url: &str) -> Result<String> {
    let Some(scheme_end) = url.find("://") else {
        return Err(invalid(format!(
            "not an absolute http(s) URL, so it has no identifier form: {url}"
        )));
    };

    let scheme = url[..scheme_end].to_ascii_lowercase();
    let default_port: i32 = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => {
            return Err(invalid(format!(
                "only http and https URLs are identifiers, not scheme \"{scheme}\": {url}"
            )));
        }
    };

    if url.contains('?') {
        return Err(invalid(format!(
            "a Query String is not part of an identifier URL: {url}"
        )));
    }
    if url.contains('#') {
        return Err(invalid(format!(
            "a Fragment is not part of an identifier URL: {url}"
        )));
    }

    let authority_begin = scheme_end + 3;
    let path_begin = url[authority_begin..]
        .find('/')
        .map(|i| authority_begin + i);
    let authority = match path_begin {
        Some(end) => &url[authority_begin..end],
        None => &url[authority_begin..],
    };

    if authority.contains('@') {
        return Err(invalid(format!(
            "userinfo (user@host) is not part of an identifier URL: {url}"
        )));
    }
    if authority.starts_with('[') {
        return Err(invalid(format!(
            "an IPv6 literal host is not an identifier: {url}"
        )));
    }

    let mut host = authority;
    let mut port = -1;
    if let Some(colon) = authority.rfind(':') {
        host = &authority[..colon];
        let port_text = &authority[colon + 1..];
        if port_text.is_empty() {
            return Err(invalid(format!("URL has an empty port: {url}")));
        }
        let mut value: u32 = 0;
        for byte in port_text.bytes() {
            if !byte.is_ascii_digit() {
                return Err(invalid(format!(
                    "URL has a malformed port, which cannot be part of an identifier: {url}"
                )));
            }
            value = value * 10 + u32::from(byte - b'0');
            if value > 65535 {
                return Err(invalid(format!("URL port is out of range: {url}")));
            }
        }
        if value as i32 != default_port {
            port = value as i32;
        }
    }

    let mut host = host.to_ascii_lowercase();
    if host.ends_with('.') {
        host.pop();
    }
    if host.is_empty() {
        return Err(invalid(format!("URL host is empty: {url}")));
    }
    if host.ends_with('.') {
        return Err(invalid(format!(
            "URL host has more than one trailing dot: {url}"
        )));
    }
    for byte in host.bytes() {
        if byte >= 0x80 {
            return Err(invalid(format!(
                "URL host contains a non-ASCII byte; only A-label (punycode) hosts are identifiers: {url}"
            )));
        }
        if byte <= 0x20 || byte == 0x7f {
            return Err(invalid(format!(
                "URL host contains a control character or space: {url}"
            )));
        }
        if matches!(byte, b':' | b'[' | b']') {
            return Err(invalid(format!("URL host is malformed: {url}")));
        }
    }

    let mut out = String::with_capacity(url.len());
    out.push_str(&scheme);
    out.push_str("://");
    out.push_str(&host);
    if port >= 0 {
        out.push(':');
        out.push_str(&port.to_string());
    }
    let raw_path = path_begin.map(|index| &url[index..]).unwrap_or("");
    out.push_str(&normalize_path(raw_path, url)?);
    Ok(out)
}

/// Computes the NSFID (`url:` + Base64) for an origin URL.
pub fn nsfid_from_url(url: &str) -> Result<String> {
    let normalized = normalize_url(url)?;
    Ok(format!(
        "url:{}",
        base64::engine::general_purpose::STANDARD.encode(normalized.as_bytes())
    ))
}

fn equals_ascii_ci(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Whether a decoded segment is safe as one filesystem path element on both
/// Windows and POSIX. Empty segments, control bytes, Windows-forbidden
/// characters, trailing spaces/dots, and device names are rejected.
pub fn is_portable_segment(decoded: &[u8]) -> bool {
    if decoded.is_empty() {
        return false;
    }
    for &byte in decoded {
        if is_control_byte(byte) {
            return false;
        }
        if matches!(
            byte,
            b'\\' | b'/' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
        ) {
            return false;
        }
    }
    if matches!(decoded.last(), Some(b' ' | b'.')) {
        return false;
    }

    let base_end = decoded
        .iter()
        .position(|&byte| byte == b'.')
        .unwrap_or(decoded.len());
    let mut base_end = base_end;
    while base_end > 0 && decoded[base_end - 1] == b' ' {
        base_end -= 1;
    }
    let base = &decoded[..base_end];
    if ["con", "prn", "aux", "nul"]
        .iter()
        .any(|name| equals_ascii_ci(base, name.as_bytes()))
    {
        return false;
    }
    if base.len() == 4
        && (b'1'..=b'9').contains(&base[3])
        && (equals_ascii_ci(&base[..3], b"com") || equals_ascii_ci(&base[..3], b"lpt"))
    {
        return false;
    }
    true
}

/// Rewrites a decoded segment into something Windows and POSIX can store.
pub fn make_portable_segment(decoded: &[u8]) -> Vec<u8> {
    if is_portable_segment(decoded) {
        return decoded.to_vec();
    }
    let mut out = Vec::with_capacity(decoded.len() + 1);
    for &byte in decoded {
        if is_control_byte(byte)
            || matches!(
                byte,
                b'\\' | b'/' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
            )
        {
            out.push(b'_');
        } else {
            out.push(byte);
        }
    }
    while matches!(out.last(), Some(b' ' | b'.')) {
        out.pop();
    }
    if out.is_empty() {
        return b"download.bin".to_vec();
    }
    if !is_portable_segment(&out) {
        out.insert(0, b'_');
    }
    out
}

/// A lenient parser for the HTTP layer. Unlike [`normalize_url`], it accepts
/// userinfo and IPv6 literals and preserves query strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub scheme: String,
    pub host: String,
    pub port: i32,
    pub path: String,
}

fn atoi(value: &str) -> i32 {
    let trimmed = value.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let mut total: i64 = 0;
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        total = (total * 10 + i64::from(byte - b'0')).min(i64::from(i32::MAX));
    }
    let value = total as i32;
    if negative {
        -value
    } else {
        value
    }
}

/// Splits a URL into scheme, host, port and path for the HTTP layer.
pub fn split_url(url: &str) -> Option<UrlParts> {
    let scheme_end = url.find("://")?;
    let scheme = url[..scheme_end].to_ascii_lowercase();
    let authority_begin = scheme_end + 3;
    let authority_end = url[authority_begin..]
        .find(['/', '?', '#'])
        .map(|i| authority_begin + i)
        .unwrap_or(url.len());
    let mut authority = &url[authority_begin..authority_end];
    if let Some(at) = authority.rfind('@') {
        authority = &authority[at + 1..];
    }

    let mut host;
    let mut port = -1;
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        host = rest[..close].to_ascii_lowercase();
        let after = &rest[close + 1..];
        if let Some(port_text) = after.strip_prefix(':') {
            port = atoi(port_text);
        }
    } else {
        let mut host_port = authority;
        if let Some(colon) = authority.rfind(':') {
            host_port = &authority[..colon];
            port = atoi(&authority[colon + 1..]);
        }
        host = host_port.to_ascii_lowercase();
    }
    if host.is_empty() {
        return None;
    }
    if host.ends_with('.') {
        // The HTTP parser is lenient; it does not collapse trailing dots.
        host = host.trim_end_matches('.').to_string() + &host[host.len() - 1..];
    }

    let mut path = url[authority_end..].to_string();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    Some(UrlParts {
        scheme,
        host,
        port,
        path,
    })
}

/// The directory part of a URL, without a trailing slash. Query and fragment
/// are ignored while finding the last slash.
pub fn url_directory(url: &str) -> String {
    let pos = url.find(['?', '#']);
    let base = match pos {
        Some(index) => &url[..index],
        None => url,
    };
    let Some(slash) = base.rfind('/') else {
        return base.to_string();
    };
    if let Some(scheme_end) = base.find("://") {
        if slash <= scheme_end + 2 {
            return base.to_string();
        }
    }
    base[..slash].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercases_scheme_and_host_and_drops_default_ports() {
        assert_eq!(
            normalize_url("HTTPS://Libraries.Minecraft.NET/foo/Bar.jar").unwrap(),
            "https://libraries.minecraft.net/foo/Bar.jar"
        );
        assert_eq!(
            normalize_url("https://libraries.minecraft.net./foo").unwrap(),
            "https://libraries.minecraft.net/foo"
        );
        assert_eq!(
            normalize_url("https://example.com:443/a").unwrap(),
            "https://example.com/a"
        );
        assert_eq!(
            normalize_url("http://example.com:80/a").unwrap(),
            "http://example.com/a"
        );
        assert_eq!(
            normalize_url("https://example.com:80/a").unwrap(),
            "https://example.com:80/a"
        );
        assert_eq!(
            normalize_url("http://example.com:8080/a").unwrap(),
            "http://example.com:8080/a"
        );
    }

    #[test]
    fn canonicalizes_percent_encoding_and_literals() {
        let table = [
            ("https://example.com/%41%62%63", "https://example.com/Abc"),
            ("https://example.com/%7Euser", "https://example.com/~user"),
            ("https://example.com/a%20b", "https://example.com/a%20b"),
            (
                "https://example.com/caf%c3%a9",
                "https://example.com/caf%C3%A9",
            ),
            ("https://example.com/café", "https://example.com/caf%C3%A9"),
            (
                "https://example.com/a!b*c(d)",
                "https://example.com/a!b*c(d)",
            ),
            (
                "https://example.com/a%21b%2Ac%28d%29",
                "https://example.com/a!b*c(d)",
            ),
            ("https://example.com/a+b", "https://example.com/a%2Bb"),
            ("https://example.com/a%25b", "https://example.com/a%25b"),
            ("https://example.com", "https://example.com/"),
            ("https://example.com/", "https://example.com/"),
        ];
        for (input, expected) in table {
            assert_eq!(normalize_url(input).unwrap(), expected, "input {input}");
        }
        assert_eq!(
            normalize_url("https://example.com/a//b").unwrap(),
            "https://example.com/a//b"
        );
        assert_eq!(
            normalize_url("https://example.com/a/").unwrap(),
            "https://example.com/a/"
        );
    }

    #[test]
    fn normalization_is_idempotent() {
        let accepted = [
            "https://example.com",
            "https://example.com/",
            "HTTPS://Libraries.Minecraft.NET/com/mojang/logging/1.1.1/logging-1.1.1.jar",
            "https://example.com:443/a",
            "http://example.com:80/a",
            "https://example.com./a",
            "https://example.com/%41%62%63",
            "https://example.com/%7Euser",
            "https://example.com/caf%c3%a9",
            "https://example.com/café",
            "https://example.com/a!b*c(d)",
            "https://example.com/a%21b%2Ac%28d%29",
            "https://example.com/a+b",
            "https://example.com/a%20b",
            "https://example.com/a//b",
            "https://example.com/a/",
        ];
        for input in accepted {
            let once = normalize_url(input).unwrap();
            let twice = normalize_url(&once).unwrap();
            assert_eq!(twice, once, "not idempotent for {input}");
        }
    }

    #[test]
    fn rejects_ambiguous_or_unsafe_identifiers() {
        let cases = [
            ("https://example.com/a?x=1", "Query String"),
            ("https://example.com/a#frag", "Fragment"),
            ("https://user@example.com/a", "userinfo"),
            ("https://[::1]/a", "IPv6"),
            ("ftp://example.com/a", "only http and https"),
            ("com/mojang/x.jar", "not an absolute"),
            ("https://example.com/a%2Fb", "path separator"),
            ("https://example.com/a%5Cb", "path separator"),
            ("https://example.com/a/./b", "dot segment"),
            ("https://example.com/a/../b", "dot segment"),
            ("https://example.com/%2E%2E/b", "dot segment"),
            ("https://example.com/%ZZ", "percent-encoding"),
            ("https://example.com/a%2", "percent-encoding"),
            ("https://example.com/%00", "percent-encoding"),
            ("https://exämple.com/a", "A-label"),
            ("https://example.com../a", "trailing dot"),
        ];
        for (input, needle) in cases {
            let error = normalize_url(input).expect_err(input);
            assert_eq!(error.code, ErrorCode::InvalidArgument);
            assert!(
                error.message.contains(needle),
                "{input}: {} doesn't contain {needle}",
                error.message
            );
        }
    }

    #[test]
    fn decode_and_encode_round_trip() {
        let raw: &[&[u8]] = &[
            b"logging-1.1.1.jar",
            b"-_.~",
            b"a b",
            b"a+b",
            b"a%b",
            b"a!b*c(d)",
            b"a/b",
            b"a\\b",
            b"a:b",
            b"a?b",
            b"a#b",
            b"a\"b",
            b"a<b>c|d",
            "café".as_bytes(),
            "中".as_bytes(),
        ];
        for segment in raw {
            let encoded = encode_path_segment(segment);
            let decoded = decode_path_segment(&encoded).expect("encoded segment decodes");
            assert_eq!(&decoded, segment);
            assert_eq!(encode_path_segment(&decoded), encoded);
        }
        assert!(decode_path_segment("a\0b").is_none());
        assert!(decode_path_segment("a%00b").is_none());
        assert!(decode_path_segment("a%2").is_none());
        assert!(decode_path_segment("a%ZZ").is_none());
    }

    #[test]
    fn portable_segments_match_windows_rules() {
        assert!(is_portable_segment(b"assets"));
        assert!(is_portable_segment(b"logging-1.1.1.jar"));
        assert!(is_portable_segment("café".as_bytes()));
        for bad in [
            b"con".as_slice(),
            b"CON.txt",
            b"Lpt9.log",
            b"a:b",
            b"a\\b",
            b"a*b",
            b"a?b",
            b"a\"b",
            b"trailing.",
            b"trailing ",
            b"",
        ] {
            assert!(!is_portable_segment(bad), "expected non-portable: {bad:?}");
        }
        assert_eq!(
            make_portable_segment(b"logging-1.1.1.jar"),
            b"logging-1.1.1.jar"
        );
        assert_eq!(make_portable_segment(b"a:b"), b"a_b");
        assert_eq!(make_portable_segment(b"a\\b"), b"a_b");
        assert_eq!(make_portable_segment(b"con"), b"_con");
        assert_eq!(make_portable_segment(b"CON.txt"), b"_CON.txt");
        assert_eq!(make_portable_segment(b"Lpt9.log"), b"_Lpt9.log");
        assert_eq!(make_portable_segment(b"trailing."), b"trailing");
        assert_eq!(make_portable_segment(b"trailing "), b"trailing");
        assert_eq!(make_portable_segment(b".."), b"download.bin");
        assert_eq!(make_portable_segment(b""), b"download.bin");
        assert!(is_portable_segment(&make_portable_segment(b"lpt9:a")));
        assert!(is_portable_segment(&make_portable_segment(b"a?b*c|d")));
    }

    #[test]
    fn split_and_directory_handle_http_forms() {
        let parts = split_url("https://libraries.minecraft.net/com/mojang/x.jar").unwrap();
        assert_eq!(parts.scheme, "https");
        assert_eq!(parts.host, "libraries.minecraft.net");
        assert_eq!(parts.port, -1);
        assert_eq!(parts.path, "/com/mojang/x.jar");

        let with_port = split_url("http://example.com:8080/a/b").unwrap();
        assert_eq!(with_port.port, 8080);
        assert_eq!(with_port.host, "example.com");
        assert!(split_url("com/mojang/x.jar").is_none());

        let userinfo = split_url("https://user:pass@example.com:8443/a").unwrap();
        assert_eq!(userinfo.host, "example.com");
        assert_eq!(userinfo.port, 8443);
        assert_eq!(userinfo.path, "/a");

        let six = split_url("https://[::1]:8080/a").unwrap();
        assert_eq!(six.host, "::1");
        assert_eq!(six.port, 8080);

        assert_eq!(
            url_directory("https://example.com/a/b.jar"),
            "https://example.com/a"
        );
        assert_eq!(
            url_directory("https://example.com/a/b/"),
            "https://example.com/a/b"
        );
        assert_eq!(url_directory("https://example.com"), "https://example.com");
        assert_eq!(
            url_directory("https://example.com/x?q=1"),
            "https://example.com"
        );
    }

    #[test]
    fn nsfid_is_base64_of_the_normalized_url() {
        let nsfid = nsfid_from_url("https://example.com/a").unwrap();
        assert_eq!(nsfid, "url:aHR0cHM6Ly9leGFtcGxlLmNvbS9h");
    }
}
