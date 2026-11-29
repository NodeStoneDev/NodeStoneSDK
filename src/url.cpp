/*
 * Nodestone Client SDK — URL handling.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The NSFID of a file is `url:` + Base64(the RFC 3986 §6.2.2 normalized URL).
 * Both sides of the protocol — the publisher expanding the torrent's file tree
 * and the client looking up an asset index — must arrive at byte-identical
 * strings, so this normalization has to be implemented exactly:
 *
 *   - scheme and host are lowercased;
 *   - a default port (":80" for http, ":443" for https) is removed;
 *   - percent-encoding triplets are uppercased, and triplets that encode an
 *     unreserved character are decoded;
 *   - dot segments are removed;
 *   - an empty path becomes "/".
 *
 * Query and fragment ordering is left alone: a manifest never publishes two
 * URLs that differ only that way, and reordering would require parsing the
 * query, which risks changing semantics.
 */

#include "internal.h"

#include <algorithm>
#include <cctype>
#include <cstdlib>
#include <string>
#include <vector>

namespace nodestone {
namespace detail {

namespace {

bool is_unreserved(unsigned char c)
{
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')
        || c == '-' || c == '.' || c == '_' || c == '~';
}

int hex_value(char c)
{
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

/**
 * Normalizes the percent-encoding of one URL component: uppercases the hex
 * digits and decodes triplets that stand for an unreserved character.
 *
 * `decode_all` is used for the path, where the protocol relies on decoding
 * everything the publisher decoded (the file tree stores raw UTF-8).
 */
std::string normalize_percent_encoding(std::string const& in)
{
    std::string out;
    out.reserve(in.size());
    for (std::size_t i = 0; i < in.size(); ++i) {
        if (in[i] != '%' || i + 2 >= in.size()) {
            out.push_back(in[i]);
            continue;
        }
        int const hi = hex_value(in[i + 1]);
        int const lo = hex_value(in[i + 2]);
        if (hi < 0 || lo < 0) {
            out.push_back(in[i]);
            continue;
        }
        auto const byte = static_cast<unsigned char>((hi << 4) | lo);
        if (is_unreserved(byte)) {
            out.push_back(static_cast<char>(byte));
        } else {
            out.push_back('%');
            out.push_back(static_cast<char>(std::toupper(static_cast<unsigned char>(in[i + 1]))));
            out.push_back(static_cast<char>(std::toupper(static_cast<unsigned char>(in[i + 2]))));
        }
        i += 2;
    }
    return out;
}

/** Removes "." and ".." segments as described in RFC 3986 §5.2.4. */
std::string remove_dot_segments(std::string const& path)
{
    // The input always begins with '/', so the split yields an empty first
    // element which we drop; depth is tracked so that ".." cannot escape the
    // root.
    std::vector<std::string> segments;
    std::size_t i = 0;
    bool ends_with_slash = !path.empty() && path.back() == '/';

    while (i <= path.size()) {
        std::size_t next = path.find('/', i);
        if (next == std::string::npos) next = path.size();

        std::string const segment = path.substr(i, next - i);
        i = next + 1;

        if (segment == ".") {
            // a trailing "." stands for the directory itself
            if (next == path.size()) ends_with_slash = true;
        } else if (segment == "..") {
            if (!segments.empty()) segments.pop_back();
            if (next == path.size()) ends_with_slash = true;
        } else if (!segment.empty()) {
            segments.push_back(segment);
        }

        if (next == path.size()) break;
    }

    std::string out;
    for (std::size_t k = 0; k < segments.size(); ++k) {
        out.push_back('/');
        out += segments[k];
    }
    if (out.empty()) return "/";
    if (ends_with_slash && out.back() != '/') out.push_back('/');
    return out;
}

} // namespace

std::string encode_path_segment(std::string_view segment)
{
    static char const* const hex = "0123456789ABCDEF";
    std::string out;
    out.reserve(segment.size());
    for (unsigned char const c : segment) {
        if (is_unreserved(c)) {
            out.push_back(static_cast<char>(c));
        } else {
            out.push_back('%');
            out.push_back(hex[c >> 4]);
            out.push_back(hex[c & 0x0f]);
        }
    }
    return out;
}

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

std::string normalize_url(std::string const& url)
{
    UrlParts parts;
    if (!split_url(url, parts)) {
        // not an absolute URL; nothing meaningful can be normalized, so the
        // caller's input is passed through unchanged. The lookup will simply
        // miss, which is the correct outcome.
        return url;
    }

    // separate path / query / fragment so only the path is re-normalized
    std::string path_and_rest = parts.path;
    std::string suffix;
    auto const cut = path_and_rest.find_first_of("?#");
    std::string path = path_and_rest.substr(0, cut);
    if (cut != std::string::npos) suffix = path_and_rest.substr(cut);

    path = normalize_percent_encoding(path);
    path = remove_dot_segments(path);
    suffix = normalize_percent_encoding(suffix);

    bool const default_port = (parts.scheme == "http" && parts.port == 80)
        || (parts.scheme == "https" && parts.port == 443);

    std::string out;
    out += parts.scheme;
    out += "://";
    // an IPv6 literal has to be re-bracketed
    if (parts.host.find(':') != std::string::npos) out += "[" + parts.host + "]";
    else out += parts.host;
    if (parts.port > 0 && !default_port) {
        out += ":";
        out += std::to_string(parts.port);
    }
    out += path;
    out += suffix;
    return out;
}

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
