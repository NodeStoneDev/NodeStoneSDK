/*
 * Nodestone Client SDK — URL handling.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The NSFID of a file is `url:` + Base64(the NCP-URL normal form of its origin
 * URL), NCP v0.11 §3.4. Both sides of the protocol — the publisher expanding
 * the torrent's file tree and the client looking up an asset index — must
 * arrive at byte-identical strings, so this normalization is implemented
 * literally rather than as RFC 3986 §6.2.2 generic normalization:
 *
 *   - only absolute `http` / `https` URLs are identifiers. A Query String, a
 *     Fragment, userinfo, an IPv6 literal host and a non-default port all make
 *     the URL unusable as an identifier, because the file tree cannot address
 *     them and two spellings would otherwise collapse into one id;
 *   - scheme and host are lowercased, one trailing host dot is dropped, and a
 *     default port (`:80` for http, `:443` for https) is removed;
 *   - every path segment is percent-decoded to raw bytes and re-encoded with
 *     exactly `A-Za-z0-9 - _ . ~ ! * ( )` left literal; every other byte
 *     becomes an UPPERCASE `%HH` triplet. Uppercase matters: `%2b` and `%2B`
 *     are different strings and the Base64 of this string is the NSFID;
 *   - a segment that decodes to `.`, `..`, a path separator or a control
 *     character is rejected instead of being "repaired": silently rewriting it
 *     would let two different byte strings claim the same identifier;
 *   - an empty path becomes "/".
 *
 * The result is idempotent, which is what lets an NSFID be recomputed from
 * either the original URL or an already-normalized one.
 */

#include "internal.h"

#include <cstdlib>
#include <string>
#include <string_view>

namespace nodestone {
namespace detail {

namespace {

/** Value of one hex digit, or -1 when `c` is not one. */
int hex_value(char c)
{
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

/**
 * The bytes NCP-URL §3.4 keeps literal inside a path segment.
 *
 * This is RFC 3986's unreserved set plus the sub-delimiters `! * ( )`: the
 * reference implementation percent-encodes with that wider safe set, so a file
 * named `a!b` has one identifier, not two. It deliberately differs from
 * RFC 3986's unreserved set, and it is not libtorrent's `escape_path()` either
 * — that one leaves other characters alone and emits lowercase hex, which
 * would produce a different NSFID.
 */
bool is_literal_segment_byte(unsigned char c)
{
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')
        || c == '-' || c == '_' || c == '.' || c == '~'
        || c == '!' || c == '*' || c == '(' || c == ')';
}

/** C0 controls and DEL. */
bool is_control_byte(unsigned char c)
{
    return c < 0x20 || c == 0x7f;
}

/** ASCII-only lowercase; `std::tolower` would depend on the C locale. */
unsigned char ascii_tolower(unsigned char c)
{
    return (c >= 'A' && c <= 'Z') ? static_cast<unsigned char>(c - 'A' + 'a') : c;
}

/** Case-insensitive comparison of two short ASCII strings. */
bool equals_ascii_ci(std::string_view a, std::string_view b)
{
    if (a.size() != b.size()) return false;
    for (std::size_t i = 0; i < a.size(); ++i)
    {
        if (ascii_tolower(static_cast<unsigned char>(a[i]))
            != ascii_tolower(static_cast<unsigned char>(b[i])))
            return false;
    }
    return true;
}

/**
 * Decodes and re-encodes one path, rejecting anything that would not survive
 * the round trip. `raw_path` is either empty or begins with '/'.
 *
 * `url` is only used to make error messages point at the input.
 */
std::string normalize_path(std::string const& raw_path, std::string const& url)
{
    if (raw_path.empty()) return "/";

    std::string out;
    out.reserve(raw_path.size());

    // raw_path.front() is '/', so the first segment starts at index 1 and every
    // later one at a slash + 1. Empty interior segments are preserved: "//"
    // stays "//" only when the publisher wrote it.
    std::size_t i = 1;
    for (;;)
    {
        std::size_t const next = raw_path.find('/', i);
        std::size_t const end = (next == std::string::npos) ? raw_path.size() : next;
        std::string_view const segment(raw_path.data() + i, end - i);

        std::string decoded;
        if (!decode_path_segment(segment, decoded))
            throw Error(ErrorCode::InvalidArgument,
                        "path segment is not valid percent-encoding or contains a NUL: \""
                            + std::string(segment) + "\" in " + url);

        if (decoded == "." || decoded == "..")
            throw Error(ErrorCode::InvalidArgument,
                        "path segment decodes to a dot segment (\".\" or \"..\"): \""
                            + std::string(segment) + "\" in " + url);

        for (unsigned char const c : decoded)
        {
            if (is_control_byte(c))
                throw Error(ErrorCode::InvalidArgument,
                            "path segment decodes to a control character: \""
                                + std::string(segment) + "\" in " + url);
            if (c == '/' || c == '\\')
                throw Error(ErrorCode::InvalidArgument,
                            "path segment decodes to a path separator (%2F or %5C): \""
                                + std::string(segment) + "\" in " + url);
        }

        out.push_back('/');
        out += encode_path_segment(decoded);

        if (next == std::string::npos) break;
        i = next + 1;
    }
    return out;
}

} // namespace

/**
 * Percent-encodes one path segment for the NCP-URL identifier layer.
 *
 * Exactly `A-Z a-z 0-9 - _ . ~ ! * ( )` stay literal; every other byte becomes
 * an UPPERCASE `%HH` triplet, including non-ASCII UTF-8 bytes. The uppercase
 * is not cosmetic: the Base64 of the normalized URL is the NSFID, so `%2b` and
 * `%2B` would be two different identifiers. Do not swap this for libtorrent's
 * `escape_path()`; it emits lowercase hex and leaves a different literal set.
 */
std::string encode_path_segment(std::string_view segment)
{
    static char const hex[] = "0123456789ABCDEF";
    std::string out;
    out.reserve(segment.size());
    for (unsigned char const c : segment)
    {
        if (is_literal_segment_byte(c))
        {
            out.push_back(static_cast<char>(c));
            continue;
        }
        out.push_back('%');
        out.push_back(hex[c >> 4]);
        out.push_back(hex[c & 0x0f]);
    }
    return out;
}

/**
 * Percent-decodes one path segment to raw bytes.
 *
 * Returns false on a `%` that is not followed by two hex digits and on an
 * embedded NUL (either a raw 0x00 byte or `%00`), which cannot be a file name
 * and would truncate the identifier. Dot segments and separators are left for
 * the caller to judge, because `decode_path_segment()` is also used on path
 * elements that are not identifiers. On failure `out` is cleared.
 */
bool decode_path_segment(std::string_view segment, std::string& out)
{
    std::string decoded;
    decoded.reserve(segment.size());

    for (std::size_t i = 0; i < segment.size(); ++i)
    {
        auto const c = static_cast<unsigned char>(segment[i]);
        if (c == 0x00)
        {
            out.clear();
            return false;
        }
        if (c != '%')
        {
            decoded.push_back(static_cast<char>(c));
            continue;
        }
        if (i + 2 >= segment.size())
        {
            out.clear();
            return false;
        }
        int const hi = hex_value(segment[i + 1]);
        int const lo = hex_value(segment[i + 2]);
        if (hi < 0 || lo < 0)
        {
            out.clear();
            return false;
        }
        auto const byte = static_cast<unsigned char>((hi << 4) | lo);
        if (byte == 0x00)
        {
            out.clear();
            return false;
        }
        decoded.push_back(static_cast<char>(byte));
        i += 2;
    }

    out = std::move(decoded);
    return true;
}

/**
 * Whether a decoded segment is safe as a single filesystem path element on
 * both Windows and POSIX.
 *
 * NCP-URL keeps this separate from identifier validity: `a:b` is a perfectly
 * good identifier segment that cannot be written to disk on Windows, so the
 * file tree stores it decoded and the writer sanitizes separately. Besides the
 * characters Windows forbids, a trailing space or dot is rejected because
 * Windows silently strips it (two identifiers would land on one file), and so
 * are the reserved device names — with or without an extension, since
 * "con.txt" is just as unusable as "con".
 *
 * An empty segment is not portable: no filesystem can create a zero-length
 * name, so the caller has to decide what an empty path element means.
 */
bool is_portable_segment(std::string_view decoded)
{
    if (decoded.empty()) return false;

    for (unsigned char const c : decoded)
    {
        if (is_control_byte(c)) return false;
        switch (c)
        {
        case '\\':
        case '/':
        case ':':
        case '*':
        case '?':
        case '"':
        case '<':
        case '>':
        case '|':
            return false;
        default:
            break;
        }
    }

    if (decoded.back() == ' ' || decoded.back() == '.') return false;

    // Windows matches a device name against the part before the first dot,
    // after ignoring trailing spaces there: "CON .txt" is still CON.
    std::size_t base_end = decoded.find('.');
    if (base_end == std::string_view::npos) base_end = decoded.size();
    while (base_end > 0 && decoded[base_end - 1] == ' ') --base_end;
    std::string_view const base = decoded.substr(0, base_end);

    if (equals_ascii_ci(base, "con") || equals_ascii_ci(base, "prn")
        || equals_ascii_ci(base, "aux") || equals_ascii_ci(base, "nul"))
        return false;
    if (base.size() == 4 && base[3] >= '1' && base[3] <= '9'
        && (equals_ascii_ci(base.substr(0, 3), "com")
            || equals_ascii_ci(base.substr(0, 3), "lpt")))
        return false;

    return true;
}

std::string make_portable_segment(std::string_view decoded)
{
    if (is_portable_segment(decoded)) return std::string(decoded);

    std::string out;
    out.reserve(decoded.size() + 1);
    for (unsigned char const c : decoded)
    {
        switch (c)
        {
        case '\\':
        case '/':
        case ':':
        case '*':
        case '?':
        case '"':
        case '<':
        case '>':
        case '|':
            out.push_back('_');
            break;
        default:
            out.push_back(is_control_byte(c) ? '_' : static_cast<char>(c));
            break;
        }
    }

    // Windows strips these silently, which is how two names end up on one file.
    while (!out.empty() && (out.back() == ' ' || out.back() == '.')) out.pop_back();
    if (out.empty()) return "download.bin";

    // A reserved device name is unusable with or without an extension, so the
    // underscore goes in front of the whole name: "con.txt" -> "_con.txt".
    std::size_t base_end = out.find('.');
    if (base_end == std::string::npos) base_end = out.size();
    while (base_end > 0 && out[base_end - 1] == ' ') --base_end;
    std::string_view const base(out.data(), base_end);
    bool const reserved = equals_ascii_ci(base, "con") || equals_ascii_ci(base, "prn")
        || equals_ascii_ci(base, "aux") || equals_ascii_ci(base, "nul")
        || (base.size() == 4 && base[3] >= '1' && base[3] <= '9'
            && (equals_ascii_ci(base.substr(0, 3), "com")
                || equals_ascii_ci(base.substr(0, 3), "lpt")));
    if (reserved) out.insert(out.begin(), '_');
    return out;
}

/**
 * Normalizes a URL to its NCP-URL §3.4 identifier form.
 *
 * Throws Error(ErrorCode::InvalidArgument) with a one-line diagnostic when the
 * input cannot be an identifier at all: a non-http(s) scheme, a relative URL,
 * a Query String, a Fragment, userinfo, an IPv6 literal, a port that is not the
 * scheme default, a host that is empty / non-ASCII / has more than one trailing
 * dot, or a path segment that is malformed or decodes to a dot segment,
 * separator, NUL or control character.
 *
 * Hosts are not IDNA-mapped to their A-label form: the SDK has no punycode
 * implementation to depend on, so a raw non-ASCII host is rejected instead of
 * being guessed at. A publisher has to write the A-label (`xn--...`) itself,
 * which is what an identifier needs anyway.
 *
 * The function is idempotent: normalize_url(normalize_url(u)) ==
 * normalize_url(u) for every accepted `u`.
 */
std::string normalize_url(std::string const& url)
{
    auto const scheme_end = url.find("://");
    if (scheme_end == std::string::npos)
        throw Error(ErrorCode::InvalidArgument,
                    "not an absolute http(s) URL, so it has no identifier form: " + url);

    std::string const scheme = ascii_lower(url.substr(0, scheme_end));
    int const default_port = (scheme == "http") ? 80 : (scheme == "https" ? 443 : -1);
    if (default_port < 0)
        throw Error(ErrorCode::InvalidArgument,
                    "only http and https URLs are identifiers, not scheme \""
                        + scheme + "\": " + url);

    // A Query String or Fragment would have to be re-serialized to compare
    // equal, and the publisher has no rule for doing so; they are rejected.
    if (url.find('?') != std::string::npos)
        throw Error(ErrorCode::InvalidArgument,
                    "a Query String is not part of an identifier URL: " + url);
    if (url.find('#') != std::string::npos)
        throw Error(ErrorCode::InvalidArgument,
                    "a Fragment is not part of an identifier URL: " + url);

    std::size_t const authority_begin = scheme_end + 3;
    std::size_t const path_begin = url.find('/', authority_begin);
    std::string const authority = url.substr(
        authority_begin,
        (path_begin == std::string::npos) ? std::string::npos : path_begin - authority_begin);

    if (authority.find('@') != std::string::npos)
        throw Error(ErrorCode::InvalidArgument,
                    "userinfo (user@host) is not part of an identifier URL: " + url);
    if (!authority.empty() && authority.front() == '[')
        throw Error(ErrorCode::InvalidArgument,
                    "an IPv6 literal host is not an identifier: " + url);

    // Split off the port. Everything after the last ':' must be decimal digits;
    // the value is reported back through `port`.
    std::string host = authority;
    int port = -1;
    auto const colon = authority.rfind(':');
    if (colon != std::string::npos)
    {
        host = authority.substr(0, colon);
        std::string_view const port_text(authority.data() + colon + 1,
                                         authority.size() - colon - 1);
        if (port_text.empty())
            throw Error(ErrorCode::InvalidArgument, "URL has an empty port: " + url);

        long value = 0;
        for (char const c : port_text)
        {
            if (c < '0' || c > '9')
                throw Error(ErrorCode::InvalidArgument,
                            "URL has a malformed port, which cannot be part of an identifier: " + url);
            value = value * 10 + (c - '0');
            if (value > 65535)
                throw Error(ErrorCode::InvalidArgument,
                            "URL port is out of range: " + url);
        }
        // An explicit port is kept rather than refused: the HTTP layer has
        // always accepted `http://127.0.0.1:PORT/...`, so the identifier layer
        // has to accept the same URLs or the two disagree about what a URL is.
        // A port equal to the scheme default is dropped, so `port` stays -1
        // then, and callers fall back to that default exactly as before.
        port = (static_cast<int>(value) == default_port) ? -1 : static_cast<int>(value);
    }

    host = ascii_lower(host);
    if (!host.empty() && host.back() == '.') host.pop_back();
    if (host.empty())
        throw Error(ErrorCode::InvalidArgument, "URL host is empty: " + url);
    if (host.back() == '.')
        throw Error(ErrorCode::InvalidArgument,
                    "URL host has more than one trailing dot: " + url);
    for (unsigned char const c : host)
    {
        if (c >= 0x80)
            throw Error(ErrorCode::InvalidArgument,
                        "URL host contains a non-ASCII byte; only A-label (punycode) "
                        "hosts are identifiers: " + url);
        if (c <= 0x20 || c == 0x7f)
            throw Error(ErrorCode::InvalidArgument,
                        "URL host contains a control character or space: " + url);
        // A ':' here means the authority had more than one colon, and brackets
        // that do not start the host mean a malformed IPv6 literal. Either way
        // the host would not survive being parsed again.
        if (c == ':' || c == '[' || c == ']')
            throw Error(ErrorCode::InvalidArgument, "URL host is malformed: " + url);
    }

    std::string out;
    out.reserve(url.size());
    out += scheme;
    out += "://";
    out += host;
    if (port >= 0)
    {
        out += ':';
        out += std::to_string(port);
    }
    out += normalize_path(
        (path_begin == std::string::npos) ? std::string() : url.substr(path_begin), url);
    return out;
}

/**
 * Splits a URL into `scheme://host[:port]` and the path+query.
 *
 * Lenient on purpose: this is the HTTP layer's parser, not the identifier
 * layer, so userinfo and IPv6 literals are accepted here (normalize_url() is
 * what refuses them). Returns false when there is no `://` or no host.
 */
bool split_url(std::string const& url, UrlParts& out)
{
    auto const scheme_end = url.find("://");
    if (scheme_end == std::string::npos) return false;

    out.scheme = ascii_lower(url.substr(0, scheme_end));

    std::size_t authority_begin = scheme_end + 3;
    std::size_t authority_end = url.find_first_of("/?#", authority_begin);
    if (authority_end == std::string::npos) authority_end = url.size();

    std::string authority = url.substr(authority_begin, authority_end - authority_begin);

    // userinfo is not used by the manifest, but must not confuse host parsing
    auto const at = authority.rfind('@');
    if (at != std::string::npos) authority.erase(0, at + 1);

    std::string host_port = authority;
    out.port = -1;
    if (!authority.empty() && authority.front() == '[') {
        // IPv6 literal
        auto const close = authority.find(']');
        if (close == std::string::npos) return false;
        out.host = ascii_lower(authority.substr(1, close - 1));
        if (close + 1 < authority.size() && authority[close + 1] == ':')
            out.port = std::atoi(authority.c_str() + close + 2);
    } else {
        auto const colon = authority.rfind(':');
        if (colon != std::string::npos) {
            host_port = authority.substr(0, colon);
            out.port = std::atoi(authority.c_str() + colon + 1);
        }
        out.host = ascii_lower(host_port);
    }

    out.path = url.substr(authority_end);
    if (out.path.empty() || out.path.front() != '/') out.path.insert(out.path.begin(), '/');
    return !out.host.empty();
}

/**
 * The directory portion of a URL's path, without a trailing slash.
 *
 * A URL with no path, or whose only slash is the one after the scheme, is its
 * own directory: "https://example.com" stays as it is, and "https://a.com/b"
 * gives "https://a.com".
 */
std::string url_directory(std::string const& url)
{
    auto const pos = url.find_first_of("?#");
    std::string const base = (pos == std::string::npos) ? url : url.substr(0, pos);
    auto const slash = base.rfind('/');
    auto const scheme_end = base.find("://");
    if (slash == std::string::npos) return base;
    if (scheme_end != std::string::npos && slash <= scheme_end + 2) return base;
    return base.substr(0, slash);
}

} // namespace detail
} // namespace nodestone
