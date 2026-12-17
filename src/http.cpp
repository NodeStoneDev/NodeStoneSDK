/*
 * Nodestone Client SDK — blocking HTTP client on top of Boost.Beast.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Two unrelated responsibilities live here, in this order:
 *
 *   1. Trust anchors. TLS verification starts from, and only from, the
 *      operating system's own trust store — the Windows ROOT store on Windows,
 *      the compiled-in default paths elsewhere. Nothing has to be shipped or
 *      configured for HTTPS to verify: see load_trust_anchors() below.
 *
 *   2. The transport. HTTP/1.1 over Boost.Beast, which the SDK already depends
 *      on for libtorrent's public headers — Beast is header-only, so it costs
 *      no new shared library. The public surface (`get`, `download_to_file`)
 *      blocks the calling thread; the implementation drives an io_context to
 *      completion for the duration of one request, which is what makes Beast's
 *      stream timers usable. The synchronous free functions in Beast ignore
 *      the configured expiry, so a read that hangs would never be interrupted;
 *      the asynchronous operations honour it and give us connect, idle and
 *      total deadlines that actually fire.
 */

#include "internal.h"

#include <boost/asio/connect.hpp>
#include <boost/asio/io_context.hpp>
#include <boost/asio/ip/tcp.hpp>
#include <boost/asio/post.hpp>
#include <optional>
#include <boost/asio/read.hpp>
#include <boost/asio/ssl.hpp>
#include <boost/asio/ssl/host_name_verification.hpp>
#include <boost/asio/steady_timer.hpp>
#include <boost/asio/write.hpp>
#include <boost/beast/core.hpp>
#include <boost/beast/http.hpp>
#include <boost/beast/ssl.hpp>

#include <algorithm>
#include <array>
#include <cerrno>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <ctime>
#include <filesystem>
#include <functional>
#include <iomanip>
#include <limits>
#include <memory>
#include <openssl/pem.h>

#include <sstream>
#include <string>
#include <system_error>
#include <thread>
#include <type_traits>
#include <vector>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
// The ROOT store walk below; wincrypt.h must follow windows.h.
#include <wincrypt.h>
// RegOpenKeyExW / RegQueryValueExW for the Windows system proxy.
#include <winreg.h>
#endif

#include <openssl/ssl.h>
#include <openssl/x509.h>
#include <openssl/x509_vfy.h>

namespace nodestone {
namespace detail {

// TLS trust anchors come from the operating system, and only from it: the
// Windows ROOT store on Windows, OpenSSL's compiled-in default paths elsewhere
// (see load_trust_anchors() below). There is no CA bundle to ship, find or
// configure any more; the old search over NODESTONE_CA_BUNDLE, CURL_CA_BUNDLE
// and SSL_CERT_FILE, and the bundle files probed beside the library, are gone.
//
// ErrorCode::CaBundleMissing (= 42) stays in the public enums and in
// error_code_name(): the number is part of the C ABI and launchers already
// handle it, so it is retained for ABI compatibility only and no code path
// produces it any more.

// ---------------------------------------------------------------------------
// Proxy configuration
// ---------------------------------------------------------------------------
//
// Curl's environment conventions, which launchers written against the libcurl
// builds already rely on:
//
//   * the lowercase name wins. `HTTP_PROXY` is inherited by CGI scripts from the
//     request header named `Proxy`, which is why curl prefers `http_proxy` and
//     why the order here is not alphabetical;
//   * an empty value counts as unset, because that is how a launcher disables a
//     proxy it inherited from the parent process;
//   * `all_proxy` is the fallback for both schemes.
//
// http://, socks5:// and socks5h:// proxies are understood; the scheme names
// the transport, and the variable still names the target. `socks5` resolves the
// origin locally and `socks5h` hands the host name to the proxy, which is the
// same split curl implements. Any other scheme (https://, socks4://) is an
// error rather than something to skip: silently connecting directly would send
// the request around a proxy that was configured on purpose.
//
// Credentials go where curl reads them from and nowhere else: `user:password@`
// in the value itself, for either transport. `socks5://user:password@host:1080`
// means RFC 1929 user name / password auth; `http://user:password@host:8080`
// means the Proxy-Authorization the existing CONNECT / absolute-form path
// already sends.

namespace {

/** One environment variable's value, with the name it came from. */
struct EnvValue {
    std::string value;
    std::string name;

    bool empty() const { return value.empty(); }
};

/**
 * The first non-empty value among `names`.
 *
 * The names are tried in the order given, so a caller expresses precedence by
 * the argument order rather than by extra branches.
 */
EnvValue first_env(std::initializer_list<char const*> names)
{
    for (char const* name : names) {
        char const* const value = std::getenv(name);
        if (value == nullptr || value[0] == '\0') continue;
        return EnvValue{std::string(value), std::string(name)};
    }
    return {};
}

int hex_value(char c)
{
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

/** Decodes %XX triplets; a triplet that is not valid hex is kept as written. */
std::string percent_decode(std::string const& text)
{
    std::string out;
    out.reserve(text.size());
    for (std::size_t i = 0; i < text.size(); ++i) {
        if (text[i] == '%' && i + 2 < text.size()) {
            int const hi = hex_value(text[i + 1]);
            int const lo = hex_value(text[i + 2]);
            if (hi >= 0 && lo >= 0) {
                out.push_back(static_cast<char>((hi << 4) | lo));
                i += 2;
                continue;
            }
        }
        out.push_back(text[i]);
    }
    return out;
}

/**
 * Parses a decimal port. Returns -1 when it is not a port, and 0 for an empty
 * string, which means "take the default".
 */
int parse_port(std::string_view text)
{
    if (text.empty()) return 0;
    int value = 0;
    for (char const c : text) {
        if (c < '0' || c > '9') return -1;
        value = value * 10 + (c - '0');
        if (value > 65535) return -1;
    }
    return value == 0 ? -1 : value;
}

/**
 * Splits an authority ("host", "host:port", "[::1]:port") into its parts.
 *
 * `port` is 0 when the authority named none, and the return value is false when
 * it is malformed. Shared by the proxy parser and the `no_proxy` matcher, which
 * accept the same shapes.
 */
bool split_authority(std::string const& authority, std::string& host, int& port)
{
    port = 0;
    host.clear();
    if (authority.empty()) return false;

    if (authority.front() == '[') {
        auto const close = authority.find(']');
        if (close == std::string::npos) return false;
        host = authority.substr(1, close - 1);
        std::string const tail = authority.substr(close + 1);
        if (tail.empty()) return !host.empty();
        if (tail.front() != ':') return false;
        port = parse_port(std::string_view(tail).substr(1));
        return port >= 0 && !host.empty();
    }

    auto const colon = authority.rfind(':');
    if (colon == std::string::npos) {
        host = authority;
        return !host.empty();
    }
    host = authority.substr(0, colon);
    port = parse_port(std::string_view(authority).substr(colon + 1));
    return port >= 0 && !host.empty();
}

/** Glob-style match used by the Windows `ProxyOverride` wildcard entries. */
bool wildcard_match(std::string_view pattern, std::string_view text)
{
    std::size_t p = 0;
    std::size_t t = 0;
    std::size_t star = std::string_view::npos;
    std::size_t mark = 0;
    while (t < text.size()) {
        if (p < pattern.size() && (pattern[p] == '?' || pattern[p] == text[t])) {
            ++p;
            ++t;
        } else if (p < pattern.size() && pattern[p] == '*') {
            star = p++;
            mark = t;
        } else if (star != std::string_view::npos) {
            p = star + 1;
            t = ++mark;
        } else {
            return false;
        }
    }
    while (p < pattern.size() && pattern[p] == '*') ++p;
    return p == pattern.size();
}

} // namespace

bool parse_proxy_endpoint(std::string const& value, std::string const& source,
                          ProxyEndpoint& out, std::string& detail)
{
    std::string rest = trim(value);
    std::string scheme = "http";
    if (auto const marker = rest.find("://"); marker != std::string::npos) {
        scheme = ascii_lower(rest.substr(0, marker));
        rest.erase(0, marker + 3);
    }

    // The scheme selects the transport; the variable still selects the target.
    // A deliberate value this build cannot speak is named back to the operator,
    // because "we only do http" is an answer they can act on, while silently
    // going direct is not.
    ProxyKind kind = ProxyKind::Http;
    bool remote_dns = false;
    int default_port = 80;
    if (scheme == "http") {
        // default above
    } else if (scheme == "socks5" || scheme == "socks5h") {
        kind = ProxyKind::Socks5;
        remote_dns = scheme == "socks5h";
        default_port = 1080; // the port every SOCKS5 deployment uses by default
    } else {
        detail = "the proxy in " + source + " uses the \"" + scheme +
            "://\" scheme, but only http://, socks5:// and socks5h:// proxies are supported";
        return false;
    }

    // A proxy is an authority; anything after a slash or a query separator is
    // not part of the endpoint and would otherwise leak into the host name.
    if (auto const cut = rest.find_first_of("/?#"); cut != std::string::npos) rest.erase(cut);

    std::string userinfo;
    if (auto const at = rest.rfind('@'); at != std::string::npos) {
        userinfo = rest.substr(0, at);
        rest.erase(0, at + 1);
    }

    std::string host;
    int port = 0;
    if (!split_authority(rest, host, port)) {
        detail = "the proxy in " + source + " is not a usable \"host[:port]\": " + value;
        return false;
    }

    out.host = ascii_lower(host);
    // An http proxy without a port is port 80, which is what curl assumes and
    // what every "http_proxy=host" line in a shell profile means. SOCKS5 uses
    // 1080 the same way.
    out.port = port == 0 ? default_port : port;
    out.user.clear();
    out.password.clear();
    out.source = source;
    out.kind = kind;
    out.remote_dns = remote_dns;
    if (!userinfo.empty()) {
        auto const colon = userinfo.find(':');
        out.user = percent_decode(userinfo.substr(0, colon));
        if (colon != std::string::npos) out.password = percent_decode(userinfo.substr(colon + 1));
    }

    if (kind == ProxyKind::Socks5) {
        // RFC 1929 carries both fields behind a one-byte length, so anything
        // longer would be truncated on the wire and rejected by the proxy with
        // a message about a credential the operator never typed.
        if (out.user.size() > 255 || out.password.size() > 255) {
            detail = "the proxy in " + source +
                " has credentials longer than the 255 bytes SOCKS5 authentication allows";
            return false;
        }
        if (out.user.empty() && !out.password.empty()) {
            detail = "the proxy in " + source +
                " carries a password without a user name, which SOCKS5 cannot send";
            return false;
        }
    }
    return true;
}

bool proxy_bypasses(std::string const& no_proxy_list, std::string const& host, int port)
{
    if (no_proxy_list.empty()) return false;
    std::string const target = ascii_lower(host);

    std::size_t begin = 0;
    while (begin <= no_proxy_list.size()) {
        auto const comma = no_proxy_list.find(',', begin);
        std::size_t const end = comma == std::string::npos ? no_proxy_list.size() : comma;
        std::string token = ascii_lower(trim(no_proxy_list.substr(begin, end - begin)));
        begin = end + 1;

        if (token.empty()) continue;
        if (token == "*") return true;

        // "*." is a common spelling of the leading-dot form; both mean "this
        // domain and everything under it".
        if (starts_with(token, "*.")) token.erase(0, 1);
        if (!token.empty() && token.front() == '.') token.erase(0, 1);
        if (token.empty()) continue;

        std::string entry_host;
        int entry_port = 0;
        if (!split_authority(token, entry_host, entry_port)) continue;
        entry_host = ascii_lower(entry_host);

        // An entry with a port only covers that port; one without covers every
        // port, which is the only reading that makes "no_proxy=host" useful.
        if (entry_port != 0 && entry_port != port) continue;

        if (target == entry_host) return true;
        // Subdomain match on a dot boundary, so "ample.com" cannot cover
        // "example.com" while "example.com" covers "cdn.example.com".
        if (ends_with(target, "." + entry_host)) return true;
    }
    return false;
}

bool parse_windows_proxy_server(std::string const& value, bool tls, std::string& out,
                                std::string& detail)
{
    out.clear();
    detail.clear();
    std::string const text = trim(value);
    if (text.empty()) return true;

    if (text.find('=') == std::string::npos) {
        if (text.find(';') != std::string::npos || text.find(',') != std::string::npos) {
            detail = "the Windows system proxy server value is not a single host:port or a "
                     "scheme=host:port list: " + text;
            return false;
        }
        out = text;
        return true;
    }

    std::string const wanted = tls ? "https" : "http";
    bool socks_seen = false;
    std::size_t begin = 0;
    while (begin <= text.size()) {
        auto const semi = text.find(';', begin);
        std::size_t const end = semi == std::string::npos ? text.size() : semi;
        std::string const token = trim(text.substr(begin, end - begin));
        begin = end + 1;
        if (token.empty()) continue;

        auto const eq = token.find('=');
        if (eq == std::string::npos) {
            detail = "the Windows system proxy server value mixes a bare server with "
                     "scheme=server entries: " + text;
            return false;
        }
        std::string const key = ascii_lower(trim(token.substr(0, eq)));
        std::string const item = trim(token.substr(eq + 1));
        if (item.empty()) continue;
        if (key == "http" || key == "https") {
            if (key == wanted) {
                if (!out.empty()) {
                    detail = "the Windows system proxy server value names " + key + " more than once";
                    return false;
                }
                out = item;
            }
        } else if (key == "socks") {
            socks_seen = true;
        }
    }
    if (out.empty() && socks_seen) {
        detail = "the Windows system proxy uses a socks= server, which this build does not "
                 "support; configure an HTTP proxy or set http_proxy/https_proxy";
        return false;
    }
    return true;
}

bool windows_proxy_bypasses(std::string const& override_list, std::string const& host, int port)
{
    if (override_list.empty()) return false;
    std::string const target = ascii_lower(host);

    std::size_t begin = 0;
    while (begin <= override_list.size()) {
        auto const sep = override_list.find_first_of(";,", begin);
        std::size_t const end = sep == std::string::npos ? override_list.size() : sep;
        std::string token = ascii_lower(trim(override_list.substr(begin, end - begin)));
        begin = end + 1;
        if (token.empty()) continue;

        if (token == "*") return true;
        if (token == "<local>") {
            if (target.find('.') == std::string::npos && target.find(':') == std::string::npos)
                return true;
            continue;
        }

        if (starts_with(token, "*.")) token.erase(0, 1);
        if (!token.empty() && token.front() == '.') token.erase(0, 1);
        if (token.empty()) continue;

        std::string entry_host;
        int entry_port = 0;
        if (!split_authority(token, entry_host, entry_port)) continue;
        if (entry_port != 0 && entry_port != port) continue;
        entry_host = ascii_lower(entry_host);

        if (target == entry_host) return true;
        if (entry_host.find('*') != std::string::npos || entry_host.find('?') != std::string::npos) {
            if (wildcard_match(entry_host, target)) return true;
        } else if (ends_with(target, "." + entry_host)) {
            return true;
        }
    }
    return false;
}

std::string windows_proxy_no_proxy(std::string const& override_list)
{
    std::string out;
    std::size_t begin = 0;
    while (begin <= override_list.size()) {
        auto const sep = override_list.find_first_of(";,", begin);
        std::size_t const end = sep == std::string::npos ? override_list.size() : sep;
        std::string token = ascii_lower(trim(override_list.substr(begin, end - begin)));
        begin = end + 1;
        if (token.empty() || token == "<local>") continue;
        if (token == "*") return "*";
        if (starts_with(token, "*.")) token.erase(0, 1);
        if (!token.empty() && token.front() == '.') token.erase(0, 1);
        if (token.empty() || token.find('*') != std::string::npos ||
            token.find('?') != std::string::npos)
            continue;
        std::string entry_host;
        int entry_port = 0;
        if (!split_authority(token, entry_host, entry_port)) continue;
        if (!out.empty()) out += ", ";
        out += token;
    }
    return out;
}

namespace {

/** What the environment says about one hop. */
struct ProxyDecision {
    bool use = false;
    bool failed = false;
    std::string detail;
    ProxyEndpoint endpoint;
};

/**
 * Names the variable that carries the proxy for one scheme.
 *
 * The scheme-specific names come first and `all_proxy` follows, which is what
 * curl does. The lowercase name wins within a pair for the reason given at the
 * top of this section.
 */
EnvValue proxy_value_for(bool tls)
{
    return tls ? first_env({"https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"})
               : first_env({"http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"});
}

/** True when NODESTONE_SYSTEM_PROXY disables the OS proxy lookup. */
bool system_proxy_opt_out()
{
    char const* const raw = std::getenv("NODESTONE_SYSTEM_PROXY");
    if (raw == nullptr) return false;
    std::string const value = ascii_lower(trim(raw));
    return value == "0" || value == "off" || value == "false" || value == "no" ||
        value == "disable" || value == "disabled";
}

struct SystemProxySettings {
    bool enabled = false;
    bool pac = false;
    std::string server;
    std::string override_list;
    std::string detail;
};

#ifdef _WIN32
std::string registry_string(HKEY key, wchar_t const* name)
{
    DWORD type = 0;
    DWORD bytes = 0;
    if (RegQueryValueExW(key, name, nullptr, &type, nullptr, &bytes) != ERROR_SUCCESS) return {};
    if ((type != REG_SZ && type != REG_EXPAND_SZ) || bytes == 0) return {};

    std::wstring buffer(static_cast<std::size_t>(bytes / sizeof(wchar_t)) + 1, L'\0');
    DWORD size = bytes;
    if (RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<LPBYTE>(buffer.data()),
                        &size) != ERROR_SUCCESS)
        return {};
    buffer.resize(static_cast<std::size_t>(size / sizeof(wchar_t)));
    while (!buffer.empty() && buffer.back() == L'\0') buffer.pop_back();
    if (buffer.empty()) return {};

    int const needed = WideCharToMultiByte(CP_UTF8, 0, buffer.data(),
        static_cast<int>(buffer.size()), nullptr, 0, nullptr, nullptr);
    if (needed <= 0) return {};
    std::string out(static_cast<std::size_t>(needed), '\0');
    WideCharToMultiByte(CP_UTF8, 0, buffer.data(), static_cast<int>(buffer.size()), out.data(),
        needed, nullptr, nullptr);
    return out;
}

DWORD registry_dword(HKEY key, wchar_t const* name)
{
    DWORD type = 0;
    DWORD value = 0;
    DWORD bytes = sizeof(value);
    if (RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<LPBYTE>(&value), &bytes) !=
        ERROR_SUCCESS)
        return 0;
    if (type != REG_DWORD || bytes != sizeof(value)) return 0;
    return value;
}
#endif

SystemProxySettings read_system_proxy()
{
    SystemProxySettings out;
    if (system_proxy_opt_out()) return out;
#ifdef _WIN32
    HKEY key = nullptr;
    if (RegOpenKeyExW(HKEY_CURRENT_USER,
            L"Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings", 0,
            KEY_QUERY_VALUE, &key) != ERROR_SUCCESS)
        return out;

    DWORD const enabled = registry_dword(key, L"ProxyEnable");
    std::string const server = trim(registry_string(key, L"ProxyServer"));
    std::string const override_list = trim(registry_string(key, L"ProxyOverride"));
    std::string const pac_url = trim(registry_string(key, L"AutoConfigURL"));
    RegCloseKey(key);

    if (!pac_url.empty()) {
        out.pac = true;
        out.detail = "the Windows system proxy is configured by AutoConfigURL (PAC), which this "
                     "SDK does not evaluate; configure a static ProxyServer, set http_proxy/https_proxy, "
                     "or set NODESTONE_SYSTEM_PROXY=off to ignore the system proxy";
        return out;
    }
    if (enabled == 0 || server.empty()) return out;
    out.enabled = true;
    out.server = server;
    out.override_list = override_list;
#endif
    return out;
}

/**
 * Chooses the proxy for one hop, or reports why it cannot.
 *
 * Read per hop rather than once per client, so a redirect that crosses schemes
 * picks up the variable that matches the scheme it is now using.
 */
ProxyDecision decide_proxy(bool tls, std::string const& host, int port)
{
    ProxyDecision out;

    EnvValue const configured = proxy_value_for(tls);
    EnvValue const bypass = first_env({"no_proxy", "NO_PROXY"});
    if (!configured.empty()) {
        // no_proxy is consulted before the value is parsed: an exclusion list is
        // how a launcher reaches an intranet host, and a malformed proxy setting
        // must not stop that host from being fetched directly.
        if (!bypass.empty() && proxy_bypasses(bypass.value, host, port)) return out;
        if (!parse_proxy_endpoint(configured.value, configured.name, out.endpoint, out.detail)) {
            out.failed = true;
            return out;
        }
        out.use = true;
        return out;
    }

    SystemProxySettings const system = read_system_proxy();
    if (!system.enabled && !system.pac) return out;
    if (!bypass.empty() && proxy_bypasses(bypass.value, host, port)) return out;
    if (system.pac) {
        out.failed = true;
        out.detail = system.detail;
        return out;
    }
    if (windows_proxy_bypasses(system.override_list, host, port)) return out;

    std::string server;
    std::string detail;
    if (!parse_windows_proxy_server(system.server, tls, server, detail)) {
        out.failed = true;
        out.detail = detail;
        return out;
    }
    if (server.empty()) return out;
    if (!parse_proxy_endpoint(server, "Windows system proxy", out.endpoint, out.detail)) {
        out.failed = true;
        return out;
    }
    out.use = true;
    return out;
}

/** The Proxy-Authorization value for `endpoint`, or empty when it has no user. */
std::string proxy_authorization_header(ProxyEndpoint const& endpoint)
{
    if (endpoint.user.empty() && endpoint.password.empty()) return {};
    // Basic credentials are a user name and a password joined by a colon; the
    // base64 helper is the same one the minisign code uses.
    return "Basic " + base64_encode(endpoint.user + ":" + endpoint.password);
}

/** Authority-form target for CONNECT: the port is always explicit. */
std::string connect_authority(UrlParts const& parts, int port)
{
    std::string const host =
        parts.host.find(':') != std::string::npos ? "[" + parts.host + "]" : parts.host;
    return host + ":" + std::to_string(port);
}

} // namespace

bool engine_proxy_settings(EngineProxy& out, std::string& detail)
{
    // One proxy for the engine, so the scheme split of the HTTP client cannot
    // be reproduced: prefer https_proxy, because an https:// source is the one
    // a proxy is most often deployed for, and fall back through the rest of the
    // chain the HTTP client uses for http sources.
    EnvValue const configured =
        first_env({"https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"});
    detail.clear();
    std::string value;
    std::string source;
    if (!configured.empty()) {
        value = configured.value;
        source = configured.name;
    } else {
        SystemProxySettings const system = read_system_proxy();
        if (system.pac) {
            detail = system.detail;
            return false;
        }
        if (!system.enabled) return false;
        std::string server;
        if (!parse_windows_proxy_server(system.server, true, server, detail)) return false;
        if (server.empty()) {
            server.clear();
            if (!parse_windows_proxy_server(system.server, false, server, detail)) return false;
        }
        if (server.empty()) return false;
        value = server;
        source = "Windows system proxy";
    }

    ProxyEndpoint endpoint;
    if (!parse_proxy_endpoint(value, source, endpoint, detail)) {
        // Left for the caller to report: the alternative is an engine that
        // quietly connects directly, which is exactly what an operator who
        // configured a proxy is trying to prevent.
        return false;
    }

    out.host = endpoint.host;
    out.port = endpoint.port;
    out.user = endpoint.user;
    out.password = endpoint.password;
    out.kind = endpoint.kind;
    out.remote_dns = endpoint.remote_dns;
    return true;
}

std::string engine_no_proxy()
{
    EnvValue const value = first_env({"no_proxy", "NO_PROXY"});
    if (!value.empty()) return value.value;
    SystemProxySettings const system = read_system_proxy();
    if (system.enabled) return windows_proxy_no_proxy(system.override_list);
    return {};
}

namespace {

std::string describe_proxy_endpoint(ProxyEndpoint const& endpoint, std::string const& source)
{
    std::string out = endpoint.kind == ProxyKind::Socks5
        ? (endpoint.remote_dns ? "socks5h://" : "socks5://")
        : "http://";
    if (!endpoint.user.empty()) {
        // The user name is worth seeing — it identifies which credential a
        // deployment is using — but the password never is.
        out += endpoint.user;
        out += ":***@";
    }
    out += endpoint.host;
    out += ":";
    out += std::to_string(endpoint.port);
    out += " (from ";
    out += source;
    out += ")";
    return out;
}

} // namespace

std::string proxy_status_summary()
{
    // There is no request in flight when diagnostics are asked for, so the
    // variables are reported in the order a reader would expect to see them
    // applied to an https source first: that is where a misconfigured proxy
    // hurts most, and it is the one the report should name.
    struct Candidate {
        char const* lowercase;
        char const* uppercase;
    };
    for (Candidate const& candidate : {Candidate{"https_proxy", "HTTPS_PROXY"},
                                       Candidate{"http_proxy", "HTTP_PROXY"},
                                       Candidate{"all_proxy", "ALL_PROXY"}}) {
        EnvValue const found = first_env({candidate.lowercase, candidate.uppercase});
        if (found.empty()) continue;

        ProxyEndpoint endpoint;
        std::string detail;
        if (!parse_proxy_endpoint(found.value, found.name, endpoint, detail)) return detail;
        return describe_proxy_endpoint(endpoint, found.name);
    }

    SystemProxySettings const system = read_system_proxy();
    if (system.pac) return system.detail;
    if (!system.enabled) return "none";

    std::string server;
    std::string detail;
    if (!parse_windows_proxy_server(system.server, true, server, detail)) return detail;
    if (server.empty()) {
        server.clear();
        if (!parse_windows_proxy_server(system.server, false, server, detail)) return detail;
    }
    if (server.empty()) return "none";
    ProxyEndpoint endpoint;
    if (!parse_proxy_endpoint(server, "Windows system proxy", endpoint, detail)) return detail;
    return describe_proxy_endpoint(endpoint, "Windows system proxy");
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

namespace {

namespace beast = boost::beast;
// Declared before the trust-anchor helpers, which name ssl::context and
// system_error_code in their signatures.
namespace net = boost::asio;
namespace ssl = net::ssl;
using system_error_code = boost::system::error_code;

/**
 * Cancellation as seen by one request: the caller's token plus the client's
 * shutdown flag. A separate type keeps the public CancellationToken ABI
 * untouched while still letting every polling loop stop promptly on shutdown.
 */
struct CancelGate {
    CancellationToken const& token;
    std::atomic<bool> const* stop = nullptr;

    bool cancelled() const noexcept
    {
        return token.cancelled() ||
               (stop != nullptr && stop->load(std::memory_order_relaxed));
    }
};

/**
 * Number of objects (certificates and CRLs) currently held by `store`.
 *
 * Every source below reports how many anchors it contributed by measuring this
 * count before and after: adding a certificate the store already trusts leaves
 * the count unchanged, so the delta is exactly the number of new anchors.
 */
int store_object_count(::X509_STORE* store)
{
    if (store == nullptr) return 0;
    STACK_OF(X509_OBJECT)* const objects = ::X509_STORE_get0_objects(store);
    return objects != nullptr ? sk_X509_OBJECT_num(objects) : 0;
}

/**
 * Adds every certificate in a PEM file to `store`.
 *
 * A missing or unreadable file is not an error: each bundle is an optional
 * extra source, loaded after the system stores have already gone in.
 */
int add_pem_file_certificates(::X509_STORE* store, std::string const& path)
{
    if (store == nullptr || path.empty()) return 0;
    ::BIO* bio = ::BIO_new_file(path.c_str(), "rb");
    if (bio == nullptr) return 0;
    int const before = store_object_count(store);
    for (;;) {
        ::X509* certificate = ::PEM_read_bio_X509(bio, nullptr, nullptr, nullptr);
        if (certificate == nullptr) break;
        // A duplicate (same subject and key) is expected and is not a failure.
        ::X509_STORE_add_cert(store, certificate);
        ::X509_free(certificate);
    }
    ::BIO_free(bio);
    return store_object_count(store) - before;
}

#ifdef _WIN32
/**
 * Opens a certificate store for reading, without going through the user profile.
 *
 * CertOpenSystemStoreA() is the obvious call, but it opens "ROOT" as the current
 * user: it resolves the store through the profile and asks for write access. In
 * a restricted, service, or sandboxed process the profile is not loaded (or not
 * writable), the call fails with ERROR_ACCESS_DENIED (5), and the process
 * silently continues with no system anchors at all -- which is exactly how
 * "certificate verify failed" reaches a launcher on a user's machine while the
 * developer's machine verifies the same host.
 *
 * CertOpenStore(CERT_STORE_PROV_SYSTEM_W, ...) names the location explicitly and
 * CERT_STORE_READONLY_FLAG asks for read access only, which the machine store
 * grants without a profile. `location` is CERT_SYSTEM_STORE_LOCAL_MACHINE or
 * CERT_SYSTEM_STORE_CURRENT_USER.
 */
HCERTSTORE open_readonly_system_store(DWORD location, wchar_t const* name)
{
    return ::CertOpenStore(CERT_STORE_PROV_SYSTEM_W, 0, 0,
                           location | CERT_STORE_READONLY_FLAG, name);
}

/**
 * Adds every certificate in an open store to `store`.
 *
 * `seen` receives how many certificates the store held, which is what tells
 * "the store was empty" apart from "the store could not be opened": the latter
 * leaves `seen` at zero with a non-zero error on the caller's side.
 *
 * CertEnumCertificatesInStore() *releases* the context passed to it, so the loop
 * must not free it as well -- doing both is a double free inside crypt32, and
 * the enumeration callback is exactly where it crashes.
 */
int add_certificates_from_store(::X509_STORE* store, HCERTSTORE system_store, int& seen)
{
    seen = 0;
    if (store == nullptr || system_store == nullptr) return 0;
    int const before = store_object_count(store);
    ::PCCERT_CONTEXT context = nullptr;
    while ((context = ::CertEnumCertificatesInStore(system_store, context)) != nullptr) {
        ++seen;
        // d2i_X509() advances the pointer it is given, so hand it a local copy.
        unsigned char const* der = context->pbCertEncoded;
        ::X509* certificate = ::d2i_X509(nullptr, &der, static_cast<long>(context->cbCertEncoded));
        if (certificate != nullptr) {
            // X509_STORE_add_cert() takes its own reference.
            ::X509_STORE_add_cert(store, certificate);
            ::X509_free(certificate);
        }
    }
    return store_object_count(store) - before;
}

/**
 * The directory of the module this code is linked into (the DLL, or the
 * executable when the SDK is linked statically), as UTF-8.
 *
 * Empty when it cannot be determined, in which case the bundle lookup beside
 * the module is simply skipped.
 */
std::string module_directory()
{
    // The address of a static object in this translation unit identifies the
    // module that contains it without hard-coding a file name.
    static int const module_marker = 0;
    HMODULE module = nullptr;
    if (!::GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                  GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                              reinterpret_cast<LPCWSTR>(&module_marker), &module))
        return {};

    wchar_t path[MAX_PATH] = {};
    DWORD const length = ::GetModuleFileNameW(module, path, MAX_PATH);
    if (length == 0 || length >= MAX_PATH) return {};

    std::wstring const directory = std::filesystem::path(path).parent_path().wstring();
    if (directory.empty()) return {};
    int const size = ::WideCharToMultiByte(CP_UTF8, 0, directory.c_str(),
                                           static_cast<int>(directory.size()), nullptr, 0,
                                           nullptr, nullptr);
    if (size <= 0) return {};
    std::string out(static_cast<std::size_t>(size), '\0');
    ::WideCharToMultiByte(CP_UTF8, 0, directory.c_str(), static_cast<int>(directory.size()),
                          out.data(), size, nullptr, nullptr);
    return out;
}
#endif

/**
 * Seeds `context` with the operating system's trust anchors.
 *
 * The sources are additive, in this order, and each one is optional:
 *
 *   1. OpenSSL's compiled-in default paths -- the whole answer on Linux, and
 *      usually nothing on Windows because MSYS2 bakes in a path that resolves
 *      against the current drive,
 *   2. the Windows ROOT store in the machine location,
 *   3. the same store in the current-user location (the retry that still works
 *      when the machine store is restricted),
 *   4. a PEM file named by NODESTONE_CA_BUNDLE,
 *   5. `nodestone-ca.pem` beside the SDK module,
 *   6. a PEM file named by SSL_CERT_FILE.
 *
 * Nothing replaces the store: a source that cannot be read contributes zero
 * anchors, and the sources that could be read stay trusted. The returned counts
 * are what `diagnostics()` reports, because "verification failed" cannot be
 * diagnosed without knowing which sources were actually consulted.
 */
TrustAnchorReport load_trust_anchors(ssl::context& context)
{
    TrustAnchorReport report;
    ::X509_STORE* const store = ::SSL_CTX_get_cert_store(context.native_handle());
    if (store == nullptr) return report;

    // 1. Compiled-in defaults. X509_STORE_set_default_paths() is the call
    //    ssl::context::set_default_verify_paths() makes; its return value is the
    //    only way to tell whether it found a file or directory at all.
    report.counts.default_paths_ok = ::X509_STORE_set_default_paths(store) == 1;
    report.counts.default_paths = store_object_count(store);

    // 2./3. The platform store. A launcher ships on machines with no MSYS2
    //       installation, so the CA file compiled into OpenSSL is often absent
    //       and the ROOT store is all there is.
#ifdef _WIN32
    if (HCERTSTORE const machine =
            open_readonly_system_store(CERT_SYSTEM_STORE_LOCAL_MACHINE, L"ROOT")) {
        report.counts.machine_root_opened = true;
        report.counts.machine_root =
            add_certificates_from_store(store, machine, report.counts.machine_root_seen);
        ::CertCloseStore(machine, 0);
    } else {
        report.counts.machine_root_error = ::GetLastError();
    }

    if (HCERTSTORE const user =
            open_readonly_system_store(CERT_SYSTEM_STORE_CURRENT_USER, L"ROOT")) {
        report.counts.user_root_opened = true;
        report.counts.user_root =
            add_certificates_from_store(store, user, report.counts.user_root_seen);
        ::CertCloseStore(user, 0);
    } else {
        report.counts.user_root_error = ::GetLastError();
    }
#endif

    // 4. An explicit bundle, for deployments that ship a private CA.
    if (char const* bundle = std::getenv("NODESTONE_CA_BUNDLE");
        bundle != nullptr && *bundle != '\0') {
        report.ca_bundle_path = bundle;
        report.counts.ca_bundle = add_pem_file_certificates(store, report.ca_bundle_path);
    }

#ifdef _WIN32
    // 5. A bundle dropped next to the SDK: the launcher-friendly alternative to
    //    an environment variable, which a desktop app cannot always expect.
    std::string const directory = module_directory();
    if (!directory.empty()) {
        std::string const candidate = directory + "\\nodestone-ca.pem";
        if (std::filesystem::exists(candidate)) {
            report.dll_bundle_path = candidate;
            report.counts.dll_bundle = add_pem_file_certificates(store, candidate);
        }
    }
#endif

    // 6. OpenSSL's own override variable, honoured last so it can top up a
    //    machine that sets it for other software.
    if (char const* cert_file = std::getenv("SSL_CERT_FILE");
        cert_file != nullptr && *cert_file != '\0') {
        report.ssl_cert_file_path = cert_file;
        report.counts.ssl_cert_file = add_pem_file_certificates(store, report.ssl_cert_file_path);
    }

    return report;
}


namespace http = beast::http;
using tcp = net::ip::tcp;

using Clock = std::chrono::steady_clock;
using TimePoint = Clock::time_point;

/** Curl's CURLOPT_MAXREDIRS: eight hops, then the request fails. */
constexpr int kMaxRedirects = 8;

/** Two retries (three attempts) for transient HTTP failures. */
constexpr int kMaxRetries = 2;

/**
 * Bodies up to this size skip the low-speed floor. A five-megabyte file that
 * takes a minute is slow but not broken, while the same floor on a tiny asset
 * would reject a perfectly healthy short transfer before it starts.
 */
constexpr std::int64_t kLowSpeedExemptBytes = 5LL * 1024 * 1024;

/** The generic low-speed floor for larger transfers: 16 KiB/s over the window. */
constexpr std::int64_t kLowSpeedMinBytes = 64LL * 1024;
constexpr std::int64_t kLowSpeedBytesPerSecond = 16LL * 1024;

/**
 * Ceiling for a file body that arrives without a usable length.
 *
 * A file download has no `max_body_bytes` guard -- the caller expects whole
 * jars, not documents -- so without a ceiling a server that never stops writing
 * fills the disk. Sixty-four GiB is above anything a Minecraft asset or library
 * reaches and below "the process dies of a full volume".
 */
constexpr std::int64_t kMaxFileBytes = 64LL * 1024 * 1024 * 1024;

/** One TLS stream type serves both schemes: plain HTTP simply never handshakes. */
using TlsStream = ssl::stream<beast::tcp_stream>;

/** Per-client knobs, mirroring the subset of CURLOPT the SDK used to set. */
struct Settings {
    // The version comes from the one place that defines it, so a release bump
    // does not leave the HTTP user agent claiming an older SDK.
    std::string user_agent = "NodestoneSDK/" NODESTONE_SDK_VERSION_STRING;
    int connect_timeout = 10;
    int total_timeout = 60;
    std::int64_t max_body_bytes = 32 * 1024 * 1024;
    ssl::context* tls = nullptr;
};

/**
 * Consumes the response body as it arrives.
 *
 * `on_data` returns false to abort the transfer, which is how a cancelled
 * download unwinds. `on_total` is called once, after the header, with the
 * Content-Length or -1 when the server did not announce one.
 */
struct BodySink {
    std::function<bool(char const*, std::size_t)> on_data;
    std::function<void(std::int64_t)> on_total;
};

/** Everything one request — one redirect hop — produced. */
struct HopResult {
    unsigned status = 0;
    std::int64_t total = -1;
    long retry_after = -1;
    bool redirect = false;
    bool cancelled = false;
    bool failed = false;
    std::string location;
    std::string effective_url;
    std::string detail;
};

bool retryable_status(unsigned status)
{
    return status == 429 || status == 502 || status == 503 || status == 504;
}

/** Failures that say "try again", excluding TLS, proxy and body-limit errors. */
bool retryable_transport(std::string const& detail)
{
    static constexpr char const* prefixes[] = {
        "resolving ", "connecting to ", "sending the request",
        "reading the response header", "receiving the response body",
    };
    for (char const* prefix : prefixes) {
        if (detail.rfind(prefix, 0) == 0) return true;
    }
    return false;
}

/** Retry-After: seconds or an IMF-fixdate; -1 means the header is absent/bad. */
long parse_retry_after(std::string const& raw)
{
    std::string const value = trim(raw);
    if (value.empty()) return -1;

    bool digits = true;
    for (char c : value) {
        if (c < '0' || c > '9') {
            digits = false;
            break;
        }
    }
    if (digits) {
        long long const seconds = std::strtoll(value.c_str(), nullptr, 10);
        return seconds > 3600 ? 3600 : static_cast<long>(seconds);
    }

    std::istringstream in(value);
    in.imbue(std::locale::classic());
    std::tm tm{};
    in >> std::get_time(&tm, "%a, %d %b %Y %H:%M:%S");
    if (in.fail()) return -1;
#if defined(_WIN32)
    std::time_t const when = _mkgmtime(&tm);
#else
    std::time_t const when = timegm(&tm);
#endif
    if (when == static_cast<std::time_t>(-1)) return -1;
    std::time_t const now = std::time(nullptr);
    if (when <= now) return 0;
    long long const seconds = static_cast<long long>(when - now);
    return seconds > 3600 ? 3600 : static_cast<long>(seconds);
}

std::chrono::milliseconds retry_delay(long retry_after_seconds, int attempt)
{
    if (retry_after_seconds >= 0) {
        return std::chrono::seconds(std::min<long>(retry_after_seconds, 10));
    }
    return std::chrono::milliseconds(500 * (1 << std::min(attempt, 4)));
}

enum class RetryWait { Ready, Cancelled, NoBudget };

int effective_port(UrlParts const& parts, bool tls)
{
    if (parts.port > 0) return parts.port;
    return tls ? 443 : 80;
}

/** The value of the Host header; an IPv6 literal keeps its brackets. */
std::string host_header(UrlParts const& parts, int port, bool tls)
{
    std::string host =
        parts.host.find(':') != std::string::npos ? "[" + parts.host + "]" : parts.host;
    bool const default_port = tls ? port == 443 : port == 80;
    if (!default_port) host += ":" + std::to_string(port);
    return host;
}

/** Beast 1.92 dropped string_view::to_string(); this is the explicit form. */
std::string to_std_string(beast::string_view view)
{
    return std::string(view.data(), view.size());
}

/** Origin-form request target: path and query, with any fragment dropped. */
std::string request_target(std::string const& path)
{
    std::string target = path;
    if (auto const cut = target.find('#'); cut != std::string::npos) target.erase(cut);
    if (target.empty()) target = "/";
    return target;
}

/**
 * Resolves a Location header against the URL that produced it. RFC 7231 allows
 * a relative reference there, and real mirrors use them for directory
 * redirects ("/redirected/..." or a bare file name).
 */
std::string resolve_location(std::string const& base, std::string const& location)
{
    std::string const target = trim(location);
    if (target.empty()) return base;

    std::string const lower = ascii_lower(target);
    if (starts_with(lower, "http://") || starts_with(lower, "https://")) return target;

    UrlParts parts;
    if (!split_url(base, parts)) return target;

    bool const tls = parts.scheme == "https";
    std::string const origin = parts.scheme + "://" + host_header(parts, effective_port(parts, tls), tls);

    // Network-path reference: "//host/path" inherits the scheme.
    if (starts_with(target, "//")) return parts.scheme + ":" + target;
    if (target.front() == '/') return origin + target;
    return url_directory(base) + "/" + target;
}

/** SNI plus certificate chain and host name verification, exactly as curl did. */
bool prepare_tls(TlsStream& stream, std::string const& host, std::string& detail)
{
    // A shared front end (Cloudflare, GitHub Pages) answers with the wrong
    // certificate when SNI is missing, so this is not optional.
    if (::SSL_set_tlsext_host_name(stream.native_handle(), host.c_str()) != 1) {
        detail = "cannot set the TLS server name for " + host;
        return false;
    }
    stream.set_verify_mode(ssl::verify_peer);
    stream.set_verify_callback(ssl::host_name_verification(host));
    return true;
}

/**
 * The two deadlines one hop runs under.
 *
 * Curl kept them apart too: CURLOPT_CONNECTTIMEOUT bounded name resolution plus
 * the TCP/TLS setup, and CURLOPT_TIMEOUT bounded the whole request. The total
 * budget normally stays an absolute instant counted from the moment the call
 * starts. File downloads instead move it forward whenever body bytes arrive,
 * so it becomes an idle limit and a slow but progressing download can finish.
 */
struct Deadlines {
    bool total_limited = false;
    TimePoint total{};
    TimePoint connect{};
};

Deadlines make_deadlines(Settings const& settings)
{
    auto const now = Clock::now();
    Deadlines out;
    out.total_limited = settings.total_timeout > 0;
    out.total = now + std::chrono::seconds(settings.total_timeout);

    // A connect timeout of zero means "no separate limit", so the total budget
    // takes over; it must never become an unbounded wait.
    int const connect_seconds =
        settings.connect_timeout > 0 ? settings.connect_timeout : settings.total_timeout;
    out.connect = now + std::chrono::seconds(connect_seconds);
    if (out.total_limited) out.connect = std::min(out.connect, out.total);
    return out;
}

/** A retry is a fresh connection; give its connect phase a fresh slice while
 *  keeping the call's overall total deadline. */
Deadlines renewed_connect_deadline(Settings const& settings, Deadlines const& current)
{
    Deadlines out = current;
    auto const now = Clock::now();
    int const connect_seconds =
        settings.connect_timeout > 0 ? settings.connect_timeout : settings.total_timeout;
    out.connect = now + std::chrono::seconds(connect_seconds);
    if (out.total_limited) out.connect = std::min(out.connect, out.total);
    return out;
}

RetryWait wait_before_retry(CancelGate const& gate, Deadlines const& deadlines,
                            std::chrono::milliseconds delay)
{
    if (gate.cancelled()) return RetryWait::Cancelled;
    auto const until = Clock::now() + delay;
    if (deadlines.total_limited && until >= deadlines.total) return RetryWait::NoBudget;

    while (Clock::now() < until) {
        if (gate.cancelled()) return RetryWait::Cancelled;
        auto const left = until - Clock::now();
        std::this_thread::sleep_for(
            std::min(std::chrono::duration_cast<std::chrono::milliseconds>(left),
                     std::chrono::milliseconds(20)));
    }
    return gate.cancelled() ? RetryWait::Cancelled : RetryWait::Ready;
}

/**
 * How long the first address family gets before the other one is tried, when a
 * name resolves to both IPv4 and IPv6. This is the head start RFC 8305 asks a
 * client to give its preferred family; 250 ms is within the range that document
 * recommends and is also roughly one retransmit of a SYN.
 */
constexpr auto kFirstFamilySlice = std::chrono::milliseconds(250);

/**
 * Resolves a host and connects to it under a real connect deadline.
 *
 * DNS gets its own timer because Beast's stream expiry only covers the socket
 * operations it performs itself; a resolver that never answers (a black-holed
 * DNS server is the common case behind a broken VPN) would otherwise hang the
 * call for the operating system's own multi-second retry budget.
 *
 * A dual-stack answer is connected the way a browser does it (RFC 8305,
 * "Happy Eyeballs"): the first family gets a short head start and the other one
 * is tried the moment that slice expires. Handing the whole list to a single
 * async_connect looks equivalent and is not — the composed operation walks the
 * list one address at a time, spending the *whole* connect budget on the first
 * entry. On a machine that has a global IPv6 address and a default route but a
 * black-holed IPv6 uplink (common on home connections and on VPS networks with
 * a broken tunnel), that entry is an AAAA, the v4 addresses listed right behind
 * it are never reached, and a host that answers in 3 ms is reported as
 * unreachable. Measured here: 10 s of budget burned on the first AAAA, then
 * "connecting to compass.nodest.one timed out", while the same request
 * over v4 completed in 3 ms.
 */
class Connector : public std::enable_shared_from_this<Connector> {
public:
    /**
     * `label` names the peer in failure messages. For a direct connection it is
     * the origin host, so the message reads exactly as it always did. Behind a
     * proxy it is "the proxy at host:port", because "connection refused" on the
     * proxy port must not be reported as if the origin were unreachable.
     */
    Connector(net::io_context& ioc, beast::tcp_stream& stream, Deadlines deadlines,
              std::string host, std::string port, std::string label)
        : m_resolver(ioc)
        , m_timer(ioc)
        , m_stream(stream)
        , m_deadlines(deadlines)
        , m_host(std::move(host))
        , m_port(std::move(port))
        , m_label(std::move(label))
    {
    }

    void start()
    {
        // The resolver race is armed with the connect deadline: a slow lookup
        // is a slow connect, and the caller's budget is one number.
        m_timer.expires_at(m_deadlines.connect);
        auto self = shared_from_this();
        m_timer.async_wait([self](system_error_code ec) { self->on_timeout(ec); });
        m_resolver.async_resolve(m_host, m_port,
                                 [self](system_error_code ec, tcp::resolver::results_type results) {
                                     self->on_resolve(ec, std::move(results));
                                 });
    }

    bool failed() const { return m_failed; }
    std::string const& detail() const { return m_detail; }

private:
    void on_timeout(system_error_code ec)
    {
        if (m_finished || m_failed) return;
        if (ec == net::error::operation_aborted) return;
        m_finished = true;
        m_failed = true;
        m_detail = "resolving " + m_label + " timed out";
        m_resolver.cancel();
    }

    void on_resolve(system_error_code ec, tcp::resolver::results_type results)
    {
        if (m_finished || m_failed) return;
        if (ec) {
            finish("resolving " + m_label, ec);
            return;
        }
        m_timer.cancel();

        // The list is split by family, keeping the resolver's own order inside
        // each group: that order is what the operating system means by "prefer
        // this one", and it must survive the split.
        for (auto const& entry : results) {
            tcp::endpoint const& endpoint = entry.endpoint();
            (endpoint.address().is_v6() ? m_v6 : m_v4).push_back(endpoint);
        }

        if (m_v6.empty() || m_v4.empty()) {
            // A single-family answer has nothing to race against, so the whole
            // remaining budget goes to it and the failure reads exactly as it
            // always did.
            begin_attempt(m_v6.empty() ? m_v4 : m_v6, m_deadlines.connect);
            return;
        }

        // Both families answered: give the first one the short head start.
        begin_attempt(m_v6, std::min(Clock::now() + kFirstFamilySlice, m_deadlines.connect));
    }

    /**
     * Starts one connect attempt with `until` as its expiry, over `endpoints`.
     *
     * Each slice needs its own beast expiry. The stream's expiry is not a
     * budget that survives a cancelled operation — the timeout handler closes
     * the socket, so the next attempt has to re-arm it or it fires the instant
     * it is polled and every later family is reported as a slow connect.
     */
    void begin_attempt(std::vector<tcp::endpoint> const& endpoints, TimePoint until)
    {
        m_stream.expires_at(until);
        m_attempts += 1;
        auto self = shared_from_this();
        m_stream.async_connect(endpoints,
                               [self](system_error_code connect_ec, tcp::endpoint const&) {
                                   self->on_connect(connect_ec);
                               });
    }

    void on_connect(system_error_code ec)
    {
        if (m_finished || m_failed) return;

        // A failed attempt that still had budget was either the head-start
        // slice running out or the preferred family refusing outright; both
        // mean "try the other family", not "give up". A single-family answer
        // has no other family, so it ends here.
        if (ec && m_attempts < 2 && !next_family().empty()
            && Clock::now() < m_deadlines.connect) {
            // The timeout handler closed the socket, so the next attempt needs
            // a fresh one before it can connect at all.
            system_error_code ignored;
            m_stream.socket().close(ignored);
            begin_attempt(next_family(), m_deadlines.connect);
            return;
        }

        m_finished = true;
        if (ec) finish("connecting to " + m_label, ec);
    }

    std::vector<tcp::endpoint> const& next_family() const
    {
        return m_attempts == 1 ? m_v4 : m_v6;
    }

    void finish(std::string const& stage, system_error_code ec)
    {
        m_finished = true;
        m_failed = true;
        m_detail = ec == beast::error::timeout ? stage + " timed out"
                                              : stage + ": " + ec.message();
    }

    tcp::resolver m_resolver;
    net::steady_timer m_timer;
    beast::tcp_stream& m_stream;
    Deadlines m_deadlines;
    std::string m_host;
    std::string m_port;
    std::string m_label;
    std::vector<tcp::endpoint> m_v6;
    std::vector<tcp::endpoint> m_v4;
    int m_attempts = 0;
    bool m_finished = false;
    bool m_failed = false;
    std::string m_detail;
};

/**
 * One HTTP exchange on an already connected stream: write the request, read the
 * header, stream the body into the sink.
 *
 * Templated on the stream type so the plain and TLS paths share every line of
 * logic; the only difference is the handshake, which `std::is_same` guards.
 */
template <class Stream>
class Exchange : public std::enable_shared_from_this<Exchange<Stream>> {
public:
    Exchange(Stream& stream, Settings const& settings, Deadlines deadlines,
             std::int64_t body_limit, HopResult& hop, bool idle_body_timeout)
        : m_stream(stream)
        , m_settings(settings)
        , m_deadlines(deadlines)
        , m_body_limit(body_limit)
        , m_hop(hop)
        , m_idle_body_timeout(idle_body_timeout)
    {
    }

    void start(std::string target, std::string host_value, std::string effective_url,
               std::string proxy_authorization, BodySink sink)
    {
        m_target = std::move(target);
        m_host_header = std::move(host_value);
        m_proxy_authorization = std::move(proxy_authorization);
        m_sink = std::move(sink);
        m_hop.effective_url = std::move(effective_url);
        m_window_start = Clock::now();

        // The body limit doubles as the response size cap: curl enforced the
        // same number through CURLOPT_MAXFILESIZE_LARGE for `get`, and not at
        // all for downloads.
        if (m_body_limit > 0) {
            m_parser.body_limit(static_cast<std::uint64_t>(m_body_limit));
        } else {
            // Boost.Beast 1.74 (the Boost shipped by Ubuntu 22.04) compares the
            // declared Content-Length against a disengaged body_limit as
            // "greater than none" and reports http::error::body_limit. Cap at
            // the largest representable value instead of boost::none so
            // "unlimited" behaves the same with every Boost version.
            m_parser.body_limit((std::numeric_limits<std::uint64_t>::max)());
        }

        arm_deadline();

        if constexpr (std::is_same<Stream, TlsStream>::value) {
            auto self = this->shared_from_this();
            m_stream.async_handshake(ssl::stream_base::client, [self](system_error_code ec) {
                if (ec) {
                    self->fail("the TLS handshake with " + self->m_host_header, ec);
                    return;
                }
                self->send();
            });
        } else {
            send();
        }
    }

private:
    beast::tcp_stream& lowest() { return beast::get_lowest_layer(m_stream); }

    /**
     * Re-arms the absolute deadline before every operation. The instant never
     * moves, which is what CURLOPT_TIMEOUT meant; a transfer that trickles
     * along does not get to extend it.
     */
    void arm_deadline()
    {
        if (m_deadlines.total_limited) lowest().expires_at(m_deadlines.total);
        else lowest().expires_never();
    }

    void close()
    {
        system_error_code ignored;
        lowest().socket().close(ignored);
    }

    void send()
    {
        m_request.method(http::verb::get);
        m_request.target(m_target);
        m_request.version(11);
        m_request.set(http::field::host, m_host_header);
        m_request.set(http::field::user_agent, m_settings.user_agent);
        // Only present when the proxy URL carried credentials. Set for a plain
        // http request, and — for an https target — on the CONNECT that opened
        // the tunnel, never on the request inside it: that one is end-to-end
        // and the proxy is not allowed to read it.
        if (!m_proxy_authorization.empty())
            m_request.set(http::field::proxy_authorization, m_proxy_authorization);
        // No keep-alive: the SDK fetches a handful of small objects per session
        // and a fresh connection keeps the redirect loop trivially correct.
        m_request.set(http::field::connection, "close");
        // Compression is offered because the traffic is repetitive and a
        // mirror's throughput is the slow part of a session; it is offered
        // unconditionally because a build that silently stopped offering it
        // would look exactly like a working one. Every body is decoded through
        // ContentDecoder (src/inflate.cpp), which verifies the gzip trailer
        // rather than trusting the bytes it produces.
        m_request.set(http::field::accept_encoding, "gzip, deflate");

        arm_deadline();
        auto self = this->shared_from_this();
        http::async_write(m_stream, m_request, [self](system_error_code ec, std::size_t) {
            if (ec) {
                self->fail("sending the request", ec);
                return;
            }
            self->read_header();
        });
    }

    void read_header()
    {
        arm_deadline();
        auto self = this->shared_from_this();
        http::async_read_header(m_stream, m_buffer, m_parser,
                                [self](system_error_code ec, std::size_t) {
                                    if (ec) {
                                        self->fail("reading the response header", ec);
                                        return;
                                    }
                                    self->on_header();
                                });
    }

    void on_header()
    {
        auto const& response = m_parser.get();
        unsigned const status = response.result_int();
        m_hop.status = status;
        for (auto const& field : response) {
            if (ascii_lower(to_std_string(field.name_string())) == "retry-after") {
                m_hop.retry_after = parse_retry_after(to_std_string(field.value()));
            }
        }

        bool const redirect =
            status == 301 || status == 302 || status == 303 || status == 307 || status == 308;
        if (redirect) {
            auto const location = response.find(http::field::location);
            if (location != response.end()) {
                // The body of a redirect is never used, so the connection is
                // dropped instead of being drained.
                m_hop.redirect = true;
                m_hop.location = to_std_string(location->value());
                close();
                return;
            }
        }

        // The body may arrive compressed. Any token this client did not offer is
        // a server fault — storing those bytes as if they were the payload would
        // corrupt the cache — so it fails here, before a single body byte is
        // consumed. `identity` and an absent header both mean "as sent".
        std::string encoding_value;
        if (auto const encoding = response.find(http::field::content_encoding);
            encoding != response.end()) {
            encoding_value = to_std_string(encoding->value());
        }
        std::string decode_detail;
        if (!m_decoder.configure(parse_content_encodings(encoding_value), decode_detail)) {
            m_hop.failed = true;
            m_hop.detail = decode_detail;
            close();
            return;
        }

        // Content-Length counts the bytes on the wire. With a decoder in play
        // that is not the size the caller will receive, and progress reported
        // against it would run past 100%; indeterminate is the truthful answer.
        if (m_decoder.active())
            m_hop.total = -1;
        else if (auto const length = m_parser.content_length())
            m_hop.total = static_cast<std::int64_t>(*length);
        if (m_sink.on_total) m_sink.on_total(m_hop.total);

        if (m_parser.is_done()) {
            // 204, 304, or a Content-Length of zero: nothing will be read. A 304
            // legitimately carries the Content-Encoding of the representation it
            // stands in for, so an encoding here means "no body", not "empty
            // stream" -- close() without finishing the decoder is the honest
            // reading, and a decoder that never saw a byte has nothing to flush.
            close();
            return;
        }
        // A download's total budget is an idle timeout while the body is read:
        // headers arriving, then every body chunk, restart it. Ordinary
        // requests keep the absolute budget documented on Deadlines.
        if (m_idle_body_timeout && m_deadlines.total_limited)
            m_deadlines.total = Clock::now() + std::chrono::seconds(m_settings.total_timeout);
        m_window_start = Clock::now();
        read_body();
    }

    void read_body()
    {
        auto& body = m_parser.get().body();
        body.data = m_chunk.data();
        body.size = m_chunk.size();

        arm_deadline();
        auto self = this->shared_from_this();
        http::async_read_some(m_stream, m_buffer, m_parser,
                              [self](system_error_code ec, std::size_t) { self->on_body(ec); });
    }

    void on_body(system_error_code ec)
    {
        std::size_t const produced = m_chunk.size() - m_parser.get().body().size;
        // A full buffer is the normal way a buffer_body parse pauses, not an
        // error: the caller supplies a fresh buffer and continues.
        if (ec == http::error::need_buffer) ec = {};

        if (produced > 0) {
            m_received += produced;
            // `m_received` is the wire count, which is what the low-speed abort
            // has to measure; the sink only ever sees decoded bytes. With no
            // decoder in play the chunk goes straight through: pushing it would
            // copy it twice for nothing, on the path that carries the payload.
            bool const delivered = m_decoder.active() ? push_decoded(produced) : deliver(m_chunk.data(), produced);
            if (!delivered) return;
            if (!speed_is_acceptable()) return;
            if (m_idle_body_timeout && m_deadlines.total_limited)
                m_deadlines.total = Clock::now() + std::chrono::seconds(m_settings.total_timeout);
        }

        if (ec) {
            fail("receiving the response body", ec);
            return;
        }
        if (m_parser.is_done()) {
            // The transfer is framed as complete either way (Content-Length or
            // the chunked terminator), which says nothing about whether the
            // compressed stream inside it was. That is finish()'s question, and
            // a truncated body has to fail here rather than be stored as a
            // short-but-plausible file.
            if (!flush_decoder()) return;
            close();
            return;
        }
        read_body();
    }

    /**
     * Hands one decoded (or, without a decoder, one raw) block to the sink.
     * Returns false when the transfer must stop, having already recorded why.
     */
    bool deliver(char const* data, std::size_t size)
    {
        if (size == 0 || !m_sink.on_data) return true;
        if (m_sink.on_data(data, size)) return true;
        m_hop.cancelled = true;
        close();
        return false;
    }

    /** Runs one wire chunk through the decode chain and on to the sink. */
    bool push_decoded(std::size_t produced)
    {
        std::string text;
        if (!m_decoder.push(m_chunk.data(), produced, text, m_decode_detail)) {
            fail_decode();
            return false;
        }
        if (!decoded_within_limit()) return false;
        return deliver(text.data(), text.size());
    }

    /**
     * Holds a decoded body to the same cap the parser applies to the wire
     * bytes. Without this a small compressed body could expand without bound,
     * which is exactly the shape of a decompression bomb; the parser's own
     * `body_limit` cannot see it, because it counts bytes off the socket.
     */
    bool decoded_within_limit()
    {
        if (m_body_limit <= 0) return true;
        if (static_cast<std::int64_t>(m_decoder.decoded_bytes()) <= m_body_limit) return true;

        m_hop.failed = true;
        m_hop.detail = "the decoded body is larger than the configured limit of " +
            std::to_string(m_body_limit) + " bytes";
        close();
        return false;
    }

    /** Runs the tail of the decode chain and hands it to the sink. */
    bool flush_decoder()
    {
        if (!m_decoder.active()) return true;

        std::string text;
        if (!m_decoder.finish(text, m_decode_detail)) {
            fail_decode();
            return false;
        }
        if (!decoded_within_limit()) return false;
        return deliver(text.data(), text.size());
    }

    void fail_decode()
    {
        m_hop.failed = true;
        m_hop.detail = m_decode_detail;
        close();
    }

    /**
     * Curl's low-speed abort, expressed as a sliding window: a transfer whose
     * average over the last whole total_timeout period stayed under 512 B/s is
     * dropped, which is what turns "timed out" into an actionable "this mirror
     * is too slow". The window only starts once the body does, so a slow
     * handshake is not mistaken for a slow transfer.
     */
    bool speed_is_acceptable()
    {
        if (m_settings.total_timeout <= 0) return true;
        if (m_hop.total > 0 && m_hop.total <= kLowSpeedExemptBytes) return true;

        auto const now = Clock::now();
        double const elapsed = std::chrono::duration<double>(now - m_window_start).count();
        if (elapsed < static_cast<double>(m_settings.total_timeout)) return true;

        std::int64_t const gained = m_received - m_window_bytes;
        std::int64_t const needed = std::max<std::int64_t>(
            kLowSpeedMinBytes, static_cast<std::int64_t>(kLowSpeedBytesPerSecond * elapsed));
        if (gained >= needed) {
            m_window_start = now;
            m_window_bytes = m_received;
            return true;
        }

        m_hop.failed = true;
        m_hop.detail = "the transfer received " + std::to_string(gained) +
            " bytes in " + std::to_string(static_cast<long long>(elapsed)) +
            " s, below the low-speed floor of " + std::to_string(needed) + " bytes";
        close();
        return false;
    }

    void fail(std::string const& stage, system_error_code ec)
    {
        m_hop.failed = true;
        if (ec == beast::error::timeout) {
            m_hop.detail = stage + " timed out";
        } else if (ec == http::error::body_limit) {
            // Beast enforces the limit while parsing Content-Length, so this
            // arrives during the header read; naming that stage would only
            // confuse, so the two sizes are stated outright.
            if (auto const length = m_parser.content_length())
                m_hop.detail = "the response declares " + std::to_string(*length) +
                    " bytes, over the configured limit of " + std::to_string(m_body_limit) +
                    " bytes";
            else
                m_hop.detail = "the response is larger than the configured limit of " +
                    std::to_string(m_body_limit) + " bytes";
        } else {
            m_hop.detail = stage + ": " + ec.message();
        }
        close();
    }

    Stream& m_stream;
    Settings const& m_settings;
    Deadlines m_deadlines;
    std::int64_t m_body_limit;
    HopResult& m_hop;
    bool m_idle_body_timeout = false;

    http::request<http::empty_body> m_request;
    http::response_parser<http::buffer_body> m_parser;
    beast::flat_buffer m_buffer{8 * 1024};
    std::array<char, 64 * 1024> m_chunk{};

    BodySink m_sink;
    ContentDecoder m_decoder;
    std::string m_decode_detail;
    std::string m_target;
    std::string m_host_header;
    std::string m_proxy_authorization;
    std::int64_t m_received = 0;
    TimePoint m_window_start{};
    std::int64_t m_window_bytes = 0;
};

/** The pieces of a URL a request needs. */
struct AbsoluteUrl {
    bool tls = false;
    UrlParts parts;
    int port = 80;
    std::string target;
    std::string host_header;
    std::string effective_url;
};

/**
 * Opens a CONNECT tunnel through `proxy` to the origin.
 *
 * `socket` is already connected to the proxy: the caller's connect phase did
 * that, so the CONNECT exchange and the TLS handshake that follows run on the
 * same TCP stream the connect budget already paid for. The whole tunnel setup —
 * sending CONNECT, reading the proxy's answer — stays on `deadlines.connect`,
 * because that is the budget curl's CURLOPT_CONNECTTIMEOUT covered and a proxy
 * that stalls here is a slow connect, not a slow transfer.
 *
 * The exchange is asynchronous on purpose. `beast::tcp_stream` only applies
 * `expires_at` to asynchronous operations, so a blocking `http::write` here
 * would hang forever against a proxy that accepts the TCP connection and then
 * never answers — measured, not theorised: a sync version ignored both the 5 s
 * connect budget and the 20 s total budget and had to be killed at 40 s.
 *
 * Any non-2xx answer fails the hop and quotes the status the proxy returned:
 * "the proxy refused the CONNECT (HTTP 407)" is actionable, a bare "connection
 * failed" is not.
 */
class Tunnel : public std::enable_shared_from_this<Tunnel> {
public:
    Tunnel(beast::tcp_stream& socket, Settings const& settings, Deadlines deadlines,
           std::string proxy_label, std::string authority, std::string authorization,
           HopResult& hop)
        : m_socket(socket)
        , m_settings(settings)
        , m_deadlines(deadlines)
        , m_proxy_label(std::move(proxy_label))
        , m_authority(std::move(authority))
        , m_authorization(std::move(authorization))
        , m_hop(hop)
    {
    }

    void start()
    {
        m_request.method(http::verb::connect);
        m_request.target(m_authority);
        m_request.version(11);
        m_request.set(http::field::host, m_authority);
        m_request.set(http::field::user_agent, m_settings.user_agent);
        if (!m_authorization.empty())
            m_request.set(http::field::proxy_authorization, m_authorization);

        // A proxy answers CONNECT with a header and no body. Accepting one is
        // harmless and keeps a chatty proxy from failing the request.
        m_parser.body_limit(0);

        // The tunnel setup is a connect, not a transfer, so it runs on the
        // connect budget even when the request's total budget is longer.
        m_socket.expires_at(m_deadlines.connect);

        auto self = this->shared_from_this();
        http::async_write(m_socket, m_request, [self](system_error_code ec, std::size_t) {
            if (ec) {
                self->fail("sending CONNECT to " + self->m_proxy_label, ec);
                return;
            }
            self->read_reply();
        });
    }

    bool failed() const { return m_hop.failed; }

private:
    void fail(std::string const& what, system_error_code ec)
    {
        m_hop.failed = true;
        m_hop.detail = ec == beast::error::timeout
            ? what + " timed out"
            : what + ": " + ec.message();
    }

    void read_reply()
    {
        auto self = this->shared_from_this();
        http::async_read_header(m_socket, m_buffer, m_parser,
                                [self](system_error_code ec, std::size_t) {
                                    if (ec) {
                                        self->fail("reading the CONNECT answer from " +
                                                       self->m_proxy_label, ec);
                                        return;
                                    }
                                    self->on_reply();
                                });
    }

    void on_reply()
    {
        unsigned const status = m_parser.get().result_int();
        if (status < 200 || status >= 300) {
            m_hop.failed = true;
            m_hop.detail = m_proxy_label + " refused the CONNECT to " + m_authority +
                " (HTTP " + std::to_string(status) + ")";
            return;
        }

        // Anything the proxy sent after the CONNECT reply belongs to the tunnel
        // and is not ours to read: the TLS handshake starts at the next byte.
        if (m_buffer.size() > 0) {
            m_hop.failed = true;
            m_hop.detail = m_proxy_label + " sent data after the CONNECT reply";
        }
    }

    beast::tcp_stream& m_socket;
    Settings const& m_settings;
    Deadlines m_deadlines;
    std::string m_proxy_label;
    std::string m_authority;
    std::string m_authorization;
    HopResult& m_hop;

    http::request<http::empty_body> m_request;
    http::response_parser<http::empty_body> m_parser;
    beast::flat_buffer m_buffer{8 * 1024};
};

/**
 * Drives `ioc` until its handlers are spent, checking `cancel` in between.
 *
 * Returns false when the token tripped, in which case the caller reports
 * `hop.cancelled` and lets the public entry points raise Error(Cancelled).
 *
 * This replaces the bare `ioc.run()` the hop used to call. A single run() blocks
 * for as long as the operation can, and a hung DNS lookup or a TLS handshake
 * against a black-holed peer keeps the context busy for the whole
 * request-timeout budget — no amount of checking the token between hops could
 * interrupt that, because control never came back to the caller. Slicing the
 * drive into 50 ms turns the token into something observable *during* a hop
 * while keeping the blocking, drive-to-completion model: there is still no
 * background io thread, and the only cost is a timer wakeup per slice.
 *
 * `run_for` returns the number of handlers executed, so an idle context exits
 * the loop through `stopped()` exactly as a plain `run()` would have.
 */
/**
 * Settles one asynchronous step: `done` is set when its handler runs, `error`
 * names why it did not.
 *
 * Every step of a handshake has to answer *why* it continued, so that the
 * subsequent code never has to guess whether a handler ran or whether the
 * context was simply empty.
 */
struct Step {
    bool done = false;
    std::string error;
};

/**
 * Runs `step` to completion, giving up when the caller cancels or `until`
 * passes.
 *
 * `on_cancel` delivers the reason -- the ``cancelled` flag the caller checks, or
 * the detail the proxy gave. A proxy that stops talking mid-handshake never
 * times out on its own -- an async read waits for an expiry that only an
 * operation arms -- so the poll below is what keeps a cancel from hanging the
 * request, and a post keeps a cancelled socket from outliving the context. The
 * deadline is checked here for the same reason the socket timer alone is not
 * enough: once the write has finished, the handler that delivers the expiry is
 * queued behind this loop and never runs.
 */
template <typename StepFn, typename CancelFn>
Step await_step(net::io_context& ioc, CancelGate const& cancel, TimePoint until,
                StepFn&& step, CancelFn&& on_cancel)
{
    // Shared with the handler: the operation may still complete after this
    // function gave up on it, and it must not write into a dead local.
    auto state = std::make_shared<Step>();
    step([state](system_error_code ec, std::size_t) {
        // Only the handler closes a step. An expiry that fires before it (the
        // socket timer above) is the operation failing, not the step ending.
        if (state->done) return;
        if (ec) state->error = ec.message();
        state->done = true;
    });
    for (;;) {
        // The last run_for() drains the handlers the completion posted.
        ioc.run_for(std::chrono::milliseconds(20));
        if (state->done) return *state;
        if (until != TimePoint::max() && Clock::now() >= until) {
            Step timed_out;
            timed_out.error = "timed out";
            return timed_out;
        }
        if (!cancel.cancelled()) continue;
        Step cancelled;
        cancelled.error = on_cancel();
        if (!state->done) {
            net::post(ioc, [] {});
            ioc.run_for(std::chrono::milliseconds(20));
        }
        return cancelled;
    }
}

bool drive(net::io_context& ioc, CancelGate const& cancel)
{
    while (!ioc.stopped()) {
        if (cancel.cancelled()) {
            // stop() makes the pending run_for return promptly; the handlers
            // left in the queue are dropped, which is what abandoning the
            // transfer means. The socket still dies with the context.
            ioc.stop();
            return false;
        }
        ioc.run_for(std::chrono::milliseconds(50));
    }
    return !cancel.cancelled();
}

/**
 * Opens a SOCKS5 tunnel (RFC 1928) through `proxy`, authenticating with a user
 * name and password (RFC 1929) when the environment supplied one.
 *
 * Beast speaks HTTP proxies and nothing else, and libtorrent's socks5_stream is
 * an internal of the fork — http.cpp has to stay usable against the public
 * libtorrent headers alone, so the handshake is spelled out here. It is short:
 * a greeting, a method answer, optionally one credential exchange, one CONNECT
 * request and its reply. After that the socket is an opaque byte stream and the
 * rest of the hop does not know a proxy was involved.
 *
 * DNS is where `socks5://` and `socks5h://` differ. The first resolves the
 * origin here and sends the address (the proxy never learns the name); the
 * second sends the name and lets the proxy resolve it, which is what curl means
 * by the `h` and what a machine with a broken local resolver or a split tunnel
 * needs.
 *
 * Like Tunnel, every step is bounded by `deadlines.connect`: a proxy that
 * accepts the TCP connection and then stops talking is a slow connect. The
 * steps wait in run() below rather than in nested completion chains, so the
 * caller gets back one verdict instead of a request it can no longer stop.
 */
class Socks5Handshake {
public:
    Socks5Handshake(beast::tcp_stream& socket, Deadlines deadlines, ProxyEndpoint proxy,
                    std::string origin_host, int origin_port, CancelGate cancel,
                    net::io_context& ioc)
        : m_socket(socket)
        , m_deadlines(deadlines)
        , m_proxy(std::move(proxy))
        , m_origin_host(std::move(origin_host))
        , m_origin_port(origin_port)
        , m_label("the SOCKS5 proxy at " + m_proxy.host + ":" + std::to_string(m_proxy.port))
        , m_cancel(cancel)
        , m_ioc(ioc)
        , m_resolver(socket.get_executor())
    {
        // The connect phase left its expiry armed, and an expiry fires on its
        // own: left as it was, it would fire during this handshake and close a
        // socket that is already connected.
        socket.expires_never();
    }

    /**
     * Negotiates the tunnel and reports whether the socket now carries the
     * origin's bytes.
     *
     * Every step runs to completion inside this call, so the caller never
     * inherits a context that still holds handlers for a request it has
     * already decided about. `detail` receives the one-line reason on failure.
     */
    bool run(std::string& detail)
    {
        // Greeting, then credentials when asked for, then CONNECT. Three steps
        // at most, so a plain loop bounds it without relying on the protocol.
        for (int step = 0; step < 3; ++step) {
            if (m_step == Phase::Done) return true;
            if (!negotiate_step(detail)) return false;
        }
        if (m_step == Phase::Done) return true;
        detail = m_label + " did not finish a SOCKS5 greeting the session supports";
        return false;
    }

private:
    enum class Phase { Greeting, Credentials, Request, Done };

    bool negotiate_step(std::string& detail)
    {
        switch (m_step) {
        case Phase::Greeting: {
            // What this client is willing to speak: "no authentication" and,
            // when a credential exists, user name / password. GSSAPI would mean
            // a Kerberos exchange this client has no business starting.
            m_out.clear();
            m_out.push_back('\x05');
            if (m_proxy.user.empty()) {
                m_out.push_back('\x01');
                m_out.push_back('\x00');
            } else {
                m_out.push_back('\x02');
                m_out.push_back('\x02');
                m_out.push_back('\x00');
            }
            if (!exchange("the SOCKS5 greeting to " + m_label, 2, detail)) return false;
            return accept_method(detail);
        }

        case Phase::Credentials: {
            m_out.clear();
            m_out.push_back('\x01'); // RFC 1929 sub-negotiation
            m_out.push_back(static_cast<char>(m_proxy.user.size()));
            m_out += m_proxy.user;
            m_out.push_back(static_cast<char>(m_proxy.password.size()));
            m_out += m_proxy.password;
            // The buffer is scrubbed before the answer is inspected: an error
            // message or a log line is exactly where a password should not be.
            bool const ok = exchange("the credentials for " + m_label, 2, detail);
            m_out.clear();
            if (!ok) return false;
            bool const acc = accept_credentials(detail);
            return acc;
        }

        case Phase::Request: {
            if (m_proxy.remote_dns) {
                if (m_origin_host.size() > 255) {
                    detail = "the host name " + m_origin_host +
                        " does not fit in a SOCKS5 request";
                    return false;
                }
            } else {
                // socks5:// resolves here and sends the address, so the proxy
                // never learns the name; socks5h:// skips this entirely.
                system_error_code address_ec;
                net::ip::address const literal = net::ip::make_address(m_origin_host, address_ec);
                if (address_ec) {
                    m_socket.expires_at(m_deadlines.connect);
                    tcp::resolver::results_type results;
                    Step resolved = await_step(
                        m_ioc, m_cancel, m_deadlines.connect,
                        [this, &results](auto&& handler) {
                            // async_resolve answers (error, results); the
                            // shared step only needs the first.
                            m_resolver.async_resolve(
                                m_origin_host, std::to_string(m_origin_port),
                                [&results, handler](system_error_code ec,
                                                    tcp::resolver::results_type found) mutable {
                                    results = std::move(found);
                                    handler(ec, 0);
                                });
                        },
                        [this] {
                            return "resolving " + m_origin_host +
                                " before the SOCKS5 request was cancelled";
                        });
                    if (!resolved.done) {
                        detail = resolved.error;
                        return false;
                    }
                    if (!resolved.error.empty() || results.empty()) {
                        detail = "resolving " + m_origin_host +
                            " locally before a SOCKS5 request failed" +
                            (resolved.error.empty() ? std::string() : ": " + resolved.error) +
                            " (use socks5h:// to let the proxy resolve it)";
                        return false;
                    }
                    m_address = results.begin()->endpoint().address();
                } else {
                    m_address = literal;
                }
            }

            m_out.clear();
            m_out.push_back('\x05');
            m_out.push_back('\x01'); // CONNECT
            m_out.push_back('\x00');
            if (m_proxy.remote_dns) {
                m_out.push_back('\x03'); // a name, resolved by the proxy
                m_out.push_back(static_cast<char>(m_origin_host.size()));
                m_out += m_origin_host;
            } else if (m_address.is_v4()) {
                m_out.push_back('\x01');
                auto const bytes = m_address.to_v4().to_bytes();
                m_out.append(reinterpret_cast<char const*>(bytes.data()), bytes.size());
            } else {
                m_out.push_back('\x04');
                auto const bytes = m_address.to_v6().to_bytes();
                m_out.append(reinterpret_cast<char const*>(bytes.data()), bytes.size());
            }
            // The port is big-endian on the wire; the order the machine uses
            // has no meaning here.
            m_out.push_back(static_cast<char>((m_origin_port >> 8) & 0xFF));
            m_out.push_back(static_cast<char>(m_origin_port & 0xFF));

            return read_reply(detail);
        }

        default:
            detail = m_label + " did not finish a SOCKS5 greeting the session supports";
            return false;
        }
    }

    /**
     * Sends `m_out`, then reads `read_size` bytes into `m_in` unless that is 0.
     *
     * Each half runs to completion, so on return `m_in` holds the whole answer
     * and the socket is idle and ready for the next step -- or the call failed
     * and `detail` says why. A read counts the buffer as the whole message, so
     * a step must never ask for more bytes than its own answer holds, or the
     * next answer's first bytes are consumed here.
     */
    bool exchange(std::string const& what, std::size_t read_size, std::string& detail)
    {
        // Both helpers drop whatever handlers a previous step left behind, so
        // the step about to start is the only one the context can serve.
        restart();
        m_socket.expires_at(m_deadlines.connect);
        Step wrote = await_step(
            m_ioc, m_cancel, m_deadlines.connect,
            [this](auto&& handler) { net::async_write(m_socket, net::buffer(m_out), handler); },
            [this, &what] { return "sending " + what + " was cancelled"; });
        if (!wrote.done) {
            detail = wrote.error;
            return false;
        }
        if (!wrote.error.empty()) {
            detail = "sending " + what + " failed: " + wrote.error;
            return false;
        }

        if (read_size == 0) return true;

        restart();
        m_socket.expires_at(m_deadlines.connect);
        Step read = await_step(
            m_ioc, m_cancel, m_deadlines.connect,
            [this, read_size](auto&& handler) {
                net::async_read(m_socket, net::buffer(m_in.data(), read_size), handler);
            },
            [this, &what] { return "waiting for " + what + " to answer was cancelled"; });
        // A failed wait leaves its read pending on the context. It has to be
        // cancelled before anything else touches the socket, and the context
        // has to run afterwards for stream teardown: a pending timer that is
        // merely dropped keeps being armed each time the context is restarted,
        // and the next step then fails the instant it begins.
        if (!read.done || !read.error.empty()) {
            m_socket.cancel();
            m_ioc.run_for(std::chrono::milliseconds(20));
        }
        if (!read.done) {
            detail = read.error;
            return false;
        }
        if (!read.error.empty()) {
            detail = "reading the answer to " + what + " failed: " + read.error;
            return false;
        }
        return true;
    }

    /** Interprets the two-byte method answer in `m_in`. */
    bool accept_method(std::string& detail)
    {
        if (static_cast<unsigned char>(m_in[0]) != 0x05) {
            detail = m_label + " answered with something that is not SOCKS5";
            return false;
        }
        switch (static_cast<unsigned char>(m_in[1])) {
        case 0x00:
            m_step = Phase::Request;
            return true;
        case 0x02:
            if (m_proxy.user.empty()) {
                detail = m_label +
                    " asked for a user name and password, but the proxy setting carried none"
                    " [DBG user='" + m_proxy.user + "' pw='" + m_proxy.password + "']";
                return false;
            }
            m_step = Phase::Credentials;
            return true;
        case 0xFF:
            detail = m_label + " accepted none of the authentication methods this client offered";
            return false;
        default:
            detail = m_label + " chose an authentication method that was not offered";
            return false;
        }
    }

    /** Interprets the two-byte answer to the user name and password. */
    bool accept_credentials(std::string& detail)
    {
        if (static_cast<unsigned char>(m_in[1]) == 0x00) {
            m_step = Phase::Request;
            return true;
        }
        detail = m_label + " rejected the user name and password";
        return false;
    }

    /**
     * Reads exactly `count` wire bytes into `m_tail`, telling `detail` why the
     * wait failed the way exchange() does.
     *
     * The answer to a CONNECT request is read into its own buffer: `m_in` is
     * only ever as large as the message being read, so a reply that overran it
     * cannot happen -- and separating the two keeps the expected reply from
     * being blocked by anything that came before it.
     */
    bool read_reply_frame(std::size_t count)
    {
        if (count == 0) return true;
        restart();
        std::size_t const offset = m_reply_filled;
        // The tail is at most a bound IPv6 address and its port (18 bytes), so
        // one read covers it. async_read with a plain buffer counts the buffer
        // as the whole message, so the read ends exactly at the frame's edge
        // and never eats into the origin's first response byte.
        m_socket.expires_at(m_deadlines.connect);
        Step read = await_step(
            m_ioc, m_cancel, m_deadlines.connect,
            [this, count, offset](auto&& handler) {
                net::async_read(m_socket, net::buffer(m_reply.data() + offset, count), handler);
            },
            [this] { return "reading the SOCKS5 reply from " + m_label + " was cancelled"; });
        if (!read.done) {
            m_failure = read.error;
            return false;
        }
        if (!read.error.empty()) {
            m_failure = "reading the SOCKS5 reply from " + m_label + " failed: " + read.error;
            return false;
        }
        m_reply_filled = offset + count;
        return true;
    }

    /**
     * Makes the context runnable again before a step starts.
     *
     * Each step's wait below runs the context with a short timeout, and a run
     * that found nothing to do leaves the context stopped. Without a restart
     * the next step's handler is queued into a stopped context and the wait
     * spins on it until the deadline, which is how a handshake that should cost
     * one round trip times out on its second step. The restart counts only once
     * run() has returned, so the zero-length run here completes it.
     */
    void restart()
    {
        if (m_ioc.stopped()) m_ioc.restart();
        m_ioc.run_for(std::chrono::milliseconds(0));
    }

    /** Reports a failed reply read and hands its reason to the caller. */
    bool fail(std::string& detail) const
    {
        detail = m_failure;
        return false;
    }

    /**
     * How many bytes the rest of the reply occupies after its ATYP byte: the
     * bound address and port, whose length depends on the address type.
     *
     * Only the length matters -- the bound address says nothing the client
     * needs -- but it has to be consumed, or the first HTTP bytes would be read
     * as if they were still SOCKS. Called with `type` as read from the wire.
     */
    static std::size_t reply_tail_size(unsigned char type, unsigned char first_tail)
    {
        switch (type) {
        case 0x01: return 4 + 2;
        case 0x04: return 16 + 2;
        case 0x03: return 1 + static_cast<std::size_t>(first_tail) + 2;
        default: return 0;
        }
    }

    /**
     * Reads the whole answer to the request: the four-byte head, the address
     * type, then the bound address and port.
     *
     * Reading in these units is what keeps the reply from eating the bytes that
     * follow it: the HTTP response starts immediately after the bound address,
     * so any over-read would be data that never reaches the caller.
     */
    bool read_reply(std::string& detail)
    {
        // The request is written without reading anything back, so the stream
        // is refilled for the first time at the reply's first byte. Each frame
        // is read on its own: a read that covered both would decide the split
        // by how the bytes happened to arrive.
        if (!exchange("the SOCKS5 request to " + m_label, 0, detail)) return false;
        m_reply_filled = 0;
        if (!read_reply_frame(4)) return fail(detail);
        if (static_cast<unsigned char>(m_reply[0]) != 0x05) {
            detail = m_label + " answered the SOCKS5 request with something that is not SOCKS5";
            return false;
        }
        std::size_t tail = 0;
        switch (static_cast<unsigned char>(m_reply[3])) {
        case 0x01:
            tail = 4 + 2; // an IPv4 address and the port
            break;
        case 0x04:
            tail = 16 + 2; // an IPv6 address and the port
            break;
        case 0x03:
            // The name's length is its own byte, so it is read first and the
            // name then read exactly.
            if (!read_reply_frame(1)) return fail(detail);
            tail = static_cast<std::size_t>(m_reply[4]) + 2;
            break;
        default:
            detail = m_label + " sent a SOCKS5 reply with an unknown address type";
            return false;
        }
        if (!read_reply_frame(tail)) return fail(detail);
        unsigned char const code = static_cast<unsigned char>(m_reply[1]);
        if (code != 0x00) {
            detail = m_label + " refused the connection to " + origin() + " (" +
                reply_reason(code) + ")";
            return false;
        }
        m_step = Phase::Done;
        return true;
    }

    std::string origin() const
    {
        return m_origin_host + ":" + std::to_string(m_origin_port);
    }

    static char const* reply_reason(unsigned char code)
    {
        switch (code) {
        case 0x01: return "general failure";
        case 0x02: return "connection not allowed by ruleset";
        case 0x03: return "network unreachable";
        case 0x04: return "host unreachable";
        case 0x05: return "connection refused";
        case 0x06: return "TTL expired";
        case 0x07: return "command not supported";
        case 0x08: return "address type not supported";
        default: return "unexpected reply code";
        }
    }

    beast::tcp_stream& m_socket;
    Deadlines m_deadlines;
    ProxyEndpoint m_proxy;
    std::string const m_origin_host;
    int const m_origin_port;
    std::string const m_label;
    CancelGate m_cancel;
    net::io_context& m_ioc;
    tcp::resolver m_resolver;
    net::ip::address m_address;
    Phase m_step = Phase::Greeting;
    std::array<unsigned char, 64> m_in{};
    // The bound address and port of the reply: at most a named address plus
    // its port, which is 258 bytes, and `m_tail_filled` says how much of it is
    // readable.
    std::array<unsigned char, 512> m_reply{};
    std::size_t m_reply_filled = 0;
    std::string m_failure;
    std::string m_out;
};


void open_tunnel(net::io_context& ioc, Settings const& settings, Deadlines deadlines,
                 ProxyEndpoint const& proxy, AbsoluteUrl const& absolute,
                 beast::tcp_stream& socket, HopResult& hop, CancelGate const& cancel)
{
    std::string const proxy_label = "the proxy at " + proxy.host + ":" +
        std::to_string(proxy.port);

    auto tunnel = std::make_shared<Tunnel>(socket, settings, deadlines, proxy_label,
                                           connect_authority(absolute.parts, absolute.port),
                                           proxy_authorization_header(proxy), hop);
    tunnel->start();
    // The CONNECT is one request/response round trip, and it is exactly where a
    // proxy that accepts the TCP connection but never answers would hang.
    if (!drive(ioc, cancel)) {
        hop.cancelled = true;
        hop.failed = true;
        hop.detail = "request cancelled";
        return;
    }
    ioc.restart();
}

bool parse_absolute_url(std::string const& url, AbsoluteUrl& out, std::string& detail)
{
    if (!split_url(url, out.parts)) {
        detail = "malformed URL";
        return false;
    }
    if (out.parts.scheme != "http" && out.parts.scheme != "https") {
        detail = "unsupported URL scheme \"" + out.parts.scheme + "\"";
        return false;
    }
    out.tls = out.parts.scheme == "https";
    out.port = effective_port(out.parts, out.tls);
    out.target = request_target(out.parts.path);
    out.host_header = host_header(out.parts, out.port, out.tls);
    out.effective_url =
        out.parts.scheme + "://" + out.host_header + out.target;
    return true;
}

/**
 * Runs one request, following nothing: the caller drives the redirect loop.
 *
 * `deadlines` is shared by the whole public call rather than by the hop, so a
 * redirect chain cannot multiply the budget the way curl's CURLOPT_TIMEOUT did
 * not either.
 */
void run_hop(Settings const& settings, Deadlines deadlines, std::string const& url,
             std::int64_t body_limit, BodySink const& sink, HopResult& hop,
             CancelGate const& cancel, bool idle_body_timeout)
{
    // A token that has already tripped must not cost a DNS lookup, a TCP
    // handshake or a request; the caller asked to stop before anything started.
    if (cancel.cancelled()) {
        hop.cancelled = true;
        hop.failed = true;
        hop.detail = "request cancelled";
        return;
    }

    AbsoluteUrl absolute;
    if (!parse_absolute_url(url, absolute, hop.detail)) {
        hop.failed = true;
        return;
    }

    // The hop's own budget may already have run out on an earlier redirect.
    if (deadlines.total_limited && Clock::now() >= deadlines.total) {
        hop.failed = true;
        hop.detail = "no time left in the " + std::to_string(settings.total_timeout) +
            " s budget for this request";
        return;
    }

    // Decided per hop, so a redirect from https:// to http:// consults the
    // variable that matches the scheme it is now using.
    ProxyDecision const proxy = decide_proxy(absolute.tls, absolute.parts.host, absolute.port);
    if (proxy.failed) {
        // A proxy that cannot be used is fatal on purpose: falling back to a
        // direct connection would route around a setting the operator made.
        hop.failed = true;
        hop.detail = proxy.detail;
        return;
    }

    net::io_context ioc;
    beast::tcp_stream socket(ioc);

    // Behind a proxy the TCP peer is the proxy; a failure to reach it says so,
    // instead of claiming the origin is unreachable.
    std::string const peer_host = proxy.use ? proxy.endpoint.host : absolute.parts.host;
    int const peer_port = proxy.use ? proxy.endpoint.port : absolute.port;
    std::string const peer_label = proxy.use
        ? "the proxy at " + peer_host + ":" + std::to_string(peer_port)
        : absolute.parts.host;

    auto connector = std::make_shared<Connector>(ioc, socket, deadlines, peer_host,
                                                 std::to_string(peer_port), peer_label);
    connector->start();
    if (!drive(ioc, cancel)) {
        hop.cancelled = true;
        hop.failed = true;
        hop.detail = "request cancelled";
        return;
    }
    if (connector->failed()) {
        hop.failed = true;
        hop.detail = connector->detail();
        return;
    }

    // The connect phase finished and its handlers are spent, so the context can
    // be driven again for the exchange itself.
    ioc.restart();

    if (proxy.use && proxy.endpoint.kind == ProxyKind::Socks5) {
        // SOCKS5 is a transparent byte-stream tunnel, so it is negotiated once
        // here and everything after it -- the TLS handshake, the request, the
        // body -- runs unchanged. That is also why it applies to http:// as
        // well as https://, unlike the CONNECT tunnel below.
        //
        // run() drives its own steps on `ioc`, so no step is left pending when
        // it returns -- not even on a cancel or a failure, which matters because
        // the caller below returns on those paths and `ioc` then dies with the
        // request.
        Socks5Handshake handshake(socket, deadlines, proxy.endpoint, absolute.parts.host,
                                  absolute.port, cancel, ioc);
        std::string detail;
        bool const opened = handshake.run(detail);
        // The handshake leaves the connect expiry armed either way -- it re-arms
        // it per step, and a step that gave up may have left its timer pending.
        // The exchange arms its own, so this count has to go: a timer that is
        // merely dropped keeps being re-armed whenever the context is restarted,
        // and the next step would then fail the instant it begins.
        socket.expires_never();
        if (!opened) {
            hop.cancelled = cancel.cancelled();
            hop.failed = true;
            hop.detail = hop.cancelled ? "request cancelled" : detail;
            return;
        }
    }
    // The handshake drove `ioc` to completion for itself; the exchange below
    // would post into a stopped context and never run, so the context starts
    // again exactly as it does after the CONNECT tunnel.
    ioc.restart();

    // An http:// proxy fronts the connection with a CONNECT tunnel, and only
    // for TLS: a plain http:// request goes to it verbatim, in absolute-URI
    // form. Neither rule applies to SOCKS5, which is already tunnelled above.
    bool const via_http = proxy.use && proxy.endpoint.kind == ProxyKind::Http;

    if (via_http && absolute.tls) {
        // The tunnel must exist before the handshake: TLS is end-to-end, and the
        // SNI plus the certificate checks below are for the origin host, never
        // for the proxy that happens to carry the bytes.
        open_tunnel(ioc, settings, deadlines, proxy.endpoint, absolute, socket, hop, cancel);
        if (hop.failed) return;
    }

    if (absolute.tls) {
        if (settings.tls == nullptr) {
            hop.failed = true;
            hop.detail = "no TLS context is available for an https:// request";
            return;
        }
        // socket is moved inside the TLS stream, which then owns it; the
        // exchange drives the same io_context and the same underlying socket.
        // Inside a tunnel this handshake runs over the proxied connection.
        TlsStream stream(std::move(socket), *settings.tls);
        if (!prepare_tls(stream, absolute.parts.host, hop.detail)) {
            hop.failed = true;
            return;
        }
        // The request inside a tunnel is origin-form, so it carries no proxy
        // credentials: those were spent on the CONNECT and the proxy must not
        // be able to read the request it is merely relaying.
        auto exchange =
            std::make_shared<Exchange<TlsStream>>(stream, settings, deadlines, body_limit, hop,
                                                  idle_body_timeout);
        exchange->start(absolute.target, absolute.host_header, absolute.effective_url,
                        std::string(), sink);
        // The handshake and the body share this drive: both are places where a
        // peer can hold the socket open and send nothing.
        if (!drive(ioc, cancel)) {
            hop.cancelled = true;
            hop.failed = true;
            hop.detail = "request cancelled";
        }
    } else {
        // An http proxy is spoken to in absolute-URI form ("GET http://host/path"),
        // which is what lets one connection front many origins. A SOCKS5 proxy
        // is a tunnel and gets origin-form with no credentials: there is
        // nothing for it to route on and nothing to authenticate with.
        std::string const target = via_http ? absolute.effective_url : absolute.target;
        std::string const authorization =
            via_http ? proxy_authorization_header(proxy.endpoint) : std::string();
        auto exchange =
            std::make_shared<Exchange<beast::tcp_stream>>(socket, settings, deadlines, body_limit,
                                                          hop, idle_body_timeout);
        exchange->start(target, absolute.host_header, absolute.effective_url, authorization, sink);
        if (!drive(ioc, cancel)) {
            hop.cancelled = true;
            hop.failed = true;
            hop.detail = "request cancelled";
        }
    }
}

} // namespace

struct HttpClient::Impl {
    Settings settings;
    std::unique_ptr<ssl::context> tls;
    std::atomic<bool> const* stop = nullptr;

    /** Filled in when the context is built; read by trustAnchors(). */
    TrustAnchorReport anchors;

    /**
     * The TLS context is built once per client, on first use. Doing it lazily
     * keeps an HTTP-only deployment from paying for (or failing on) a trust-store
     * load it never needs, and keeping it alive across requests shares OpenSSL's
     * loaded trust store and session cache between them.
     */
    ssl::context& tls_context()
    {
        if (tls) return *tls;

        auto context = std::make_unique<ssl::context>(ssl::context::tls_client);
        context->set_options(ssl::context::default_workarounds);
        anchors = load_trust_anchors(*context);

        tls = std::move(context);
        return *tls;
    }

    /** Performs one hop with the client's settings, TLS context included. */
    void perform(std::string const& url, Deadlines const& deadlines, std::int64_t body_limit,
                 BodySink const& sink, HopResult& hop, CancelGate const& cancel,
                 bool idle_body_timeout)
    {
        Settings local = settings;
        // run_hop dispatches on the scheme; the context is built here so a
        // failure to seed it from the OS trust store is reported as a TLS
        // problem instead of surfacing later as a mysterious transport error.
        if (starts_with(ascii_lower(url), "https://")) {
            try {
                local.tls = &tls_context();
            } catch (std::exception const& error) {
                hop.failed = true;
                hop.detail = std::string("cannot load the operating system trust store: ")
                    + error.what();
                return;
            }
        }
        run_hop(local, deadlines, url, body_limit, sink, hop, cancel, idle_body_timeout);
    }
};

HttpClient::HttpClient() : m_impl(new Impl) {}

HttpClient::~HttpClient() = default;

void HttpClient::set_stop_flag(std::atomic<bool> const* stop)
{
    m_impl->stop = stop;
}

TrustAnchorReport HttpClient::trustAnchors()
{
    // Building the context is what loads the anchors, and it is cached; a caller
    // asking for the report is asking for exactly that side effect.
    try {
        (void)m_impl->tls_context();
    } catch (std::exception const&) {
        // The report is the useful output here: a store that could not be
        // loaded is zero counts with the platform error recorded.
    }
    return m_impl->anchors;
}

void HttpClient::configure(std::string user_agent, int connect_timeout_seconds,
                           int total_timeout_seconds, std::int64_t max_body_bytes)
{
    m_impl->settings.user_agent = std::move(user_agent);
    m_impl->settings.connect_timeout = connect_timeout_seconds;
    m_impl->settings.total_timeout = total_timeout_seconds;
    m_impl->settings.max_body_bytes = max_body_bytes;
}

int HttpClient::total_timeout_seconds() const
{
    return m_impl->settings.total_timeout;
}

void HttpClient::set_total_timeout_seconds(int seconds)
{
    // Zero and negatives keep the configured value: a budget of "no time" would
    // turn every request into an immediate timeout.
    if (seconds > 0) m_impl->settings.total_timeout = seconds;
}

HttpResponse HttpClient::get(std::string const& url, CancellationToken const& cancel)
{
    CancelGate const gate{cancel, m_impl->stop};
    std::string current = url;
    // One budget for the whole call: curl's CURLOPT_TIMEOUT also spanned the
    // redirect chain, not each hop.
    Deadlines deadlines = make_deadlines(m_impl->settings);
    int retries = 0;
    int redirects = 0;

    for (;;) {
        std::string body;
        BodySink sink;
        sink.on_data = [&body](char const* data, std::size_t size) {
            body.append(data, size);
            return true;
        };

        HopResult hop;
        m_impl->perform(current, deadlines, m_impl->settings.max_body_bytes, sink, hop, gate,
                        false);

        // Either the sink refused the bytes or the token tripped mid-hop; both
        // mean "the caller asked to stop", and the partial body is discarded.
        if (hop.cancelled) throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
        if (hop.failed) {
            if (retries < kMaxRetries && retryable_transport(hop.detail)) {
                auto const wait =
                    wait_before_retry(gate, deadlines, retry_delay(-1, retries));
                if (wait == RetryWait::Cancelled)
                    throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
                if (wait == RetryWait::Ready) {
                    ++retries;
                    deadlines = renewed_connect_deadline(m_impl->settings, deadlines);
                    continue;
                }
            }
            throw Error(ErrorCode::SourceUnreachable, "GET " + url + " failed: " + hop.detail);
        }

        if (!hop.redirect) {
            if (retries < kMaxRetries && retryable_status(hop.status)) {
                auto const wait =
                    wait_before_retry(gate, deadlines, retry_delay(hop.retry_after, retries));
                if (wait == RetryWait::Cancelled)
                    throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
                if (wait == RetryWait::Ready) {
                    ++retries;
                    deadlines = renewed_connect_deadline(m_impl->settings, deadlines);
                    continue;
                }
            }
            HttpResponse out;
            out.status = static_cast<long>(hop.status);
            out.body = std::move(body);
            out.effective_url = hop.effective_url;
            return out;
        }

        if (redirects >= kMaxRedirects)
            throw Error(ErrorCode::SourceUnreachable,
                        "GET " + url + " failed: maximum (" + std::to_string(kMaxRedirects) +
                            ") redirects followed");

        current = resolve_location(current, hop.location);
        ++redirects;
    }
}

bool HttpClient::download_to_file(
    std::string const& url, std::string const& target_path,
    std::function<bool(std::int64_t, std::int64_t)> const& on_progress,
    CancellationToken const& cancel)
{
    CancelGate const gate{cancel, m_impl->stop};
    auto const directory = parent_path(target_path);
    if (!directory.empty()) make_directories(directory);

    // download next to the destination, then rename: an interrupted transfer
    // must never leave a truncated file that looks complete
    std::string const partial = target_path + ".part";
    errno = 0;
    std::FILE* file = open_binary_for_write(partial);
    if (file == nullptr) {
        std::error_code const ec(errno != 0 ? errno : EIO, std::generic_category());
        throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot open for writing: " + partial + ": " + describe(ec));
    }

    struct FileState {
        std::FILE* file = nullptr;
        std::function<bool(std::int64_t, std::int64_t)> const* on_progress = nullptr;
        std::int64_t written = 0;
        std::int64_t total = 0;
        bool cancelled = false;
        // A failing fwrite is a storage problem, not a cancellation; curl
        // reported it as a transport error and so does this.
        bool write_failed = false;
        int write_error = 0;
        // The body outran the length it announced, or the ceiling above: a
        // broken or hostile server, not a short read.
        bool oversized = false;
    } state;
    state.file = file;
    state.on_progress = &on_progress;

    BodySink sink;
    sink.on_total = [&state](std::int64_t total) { state.total = total < 0 ? 0 : total; };
    sink.on_data = [&state](char const* data, std::size_t size) {
        if (std::fwrite(data, 1, size, state.file) != size) {
            state.write_failed = true;
            state.write_error = errno != 0 ? errno : EIO;
            return false;
        }
        state.written += static_cast<std::int64_t>(size);
        if (state.total > 0 && state.written > state.total) {
            state.oversized = true;
            return false;
        }
        if (state.written > kMaxFileBytes) {
            state.oversized = true;
            return false;
        }
        if (state.on_progress && *state.on_progress) {
            if (!(*state.on_progress)(state.written, state.total)) {
                state.cancelled = true;
                return false;
            }
        }
        return true;
    };

    std::string current = url;
    HopResult hop;
    Deadlines deadlines = make_deadlines(m_impl->settings);
    int retries = 0;
    for (;;) {
        for (int redirects = 0;; ++redirects) {
            if (redirects > 0) {
                // A redirect restarts the body: whatever the previous hop wrote is
                // a landing page, not the file.
                std::fseek(file, 0, SEEK_SET);
                state.written = 0;
            }

            hop = HopResult{};
            m_impl->perform(current, deadlines, -1, sink, hop, gate, true);

            if (hop.failed || hop.cancelled) break;
            if (!hop.redirect) break;

            if (redirects >= kMaxRedirects) {
                hop.failed = true;
                hop.detail = "maximum (" + std::to_string(kMaxRedirects) + ") redirects followed";
                break;
            }
            current = resolve_location(current, hop.location);
        }

        bool retry = false;
        std::chrono::milliseconds delay{0};
        if (retries < kMaxRetries && !state.write_failed && !state.oversized &&
            !state.cancelled) {
            if (hop.failed && !hop.cancelled && retryable_transport(hop.detail)) {
                retry = true;
                delay = retry_delay(-1, retries);
            } else if (!hop.failed && !hop.cancelled && retryable_status(hop.status)) {
                retry = true;
                delay = retry_delay(hop.retry_after, retries);
            }
        }
        if (!retry) break;

        auto const wait = wait_before_retry(gate, deadlines, delay);
        if (wait == RetryWait::Cancelled) {
            hop.cancelled = true;
            hop.detail = "request cancelled";
            break;
        }
        if (wait == RetryWait::NoBudget) break;

        ++retries;
        deadlines = renewed_connect_deadline(m_impl->settings, deadlines);
        std::fclose(file);
        errno = 0;
        file = open_binary_for_write(partial);
        if (file == nullptr) {
            std::error_code const ec(errno != 0 ? errno : EIO, std::generic_category());
            std::error_code ignored;
            std::filesystem::remove(native(to_path(partial)), ignored);
            throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                        "cannot open for writing: " + partial + ": " + describe(ec));
        }
        state.file = file;
        state.written = 0;
        state.total = 0;
        state.cancelled = false;
        state.write_failed = false;
        state.write_error = 0;
        state.oversized = false;
        current = url;
    }

    bool const close_failed = std::fclose(file) != 0;
    int const close_error = close_failed ? (errno != 0 ? errno : EIO) : 0;

    if (state.oversized) {
        std::error_code ec;
        std::filesystem::remove(native(to_path(partial)), ec);
        throw Error(ErrorCode::SourceUnreachable,
                    "GET " + url + " sent more than the " +
                        (state.total > 0 ? "announced length" : "accepted maximum") +
                        "; stopped at " + std::to_string(state.written) + " bytes");
    }

    if (hop.failed || hop.cancelled) {
        std::error_code ec;
        std::filesystem::remove(native(to_path(partial)), ec);
        // Three ways to stop early, and they must not be confused: a failing
        // fwrite is a storage problem, `on_progress` returning false and a
        // tripped token are both cancellations. The `.part` file is already
        // gone, so a later retry starts clean instead of resuming a half file.
        if (state.write_failed) {
            std::error_code const write_ec(state.write_error, std::generic_category());
            throw Error(is_no_space_error(write_ec) ? ErrorCode::DiskFull
                                                     : ErrorCode::StorageFailure,
                        "cannot write to: " + partial + ": " + describe(write_ec));
        }
        if (state.cancelled || hop.cancelled)
            throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
        throw Error(ErrorCode::SourceUnreachable, "GET " + url + " failed: " + hop.detail);
    }

    if (hop.status < 200 || hop.status >= 300) {
        std::error_code ec;
        std::filesystem::remove(native(to_path(partial)), ec);
        return false;
    }

    // A body shorter than its Content-Length is a truncated transfer; the caller
    // would otherwise hash the fragment and report an integrity failure with no
    // hint that the connection ended early.
    if (state.total > 0 && state.written != state.total) {
        std::error_code short_ec;
        std::filesystem::remove(native(to_path(partial)), short_ec);
        throw Error(ErrorCode::SourceUnreachable,
                    "GET " + url + " ended after " + std::to_string(state.written) + " of " +
                        std::to_string(state.total) + " bytes");
    }

    if (close_failed) {
        std::error_code ignored;
        std::filesystem::remove(native(to_path(partial)), ignored);
        std::error_code const close_ec(close_error, std::generic_category());
        throw Error(is_no_space_error(close_ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot close " + partial + ": " + describe(close_ec));
    }

    std::error_code ec;
    std::filesystem::path const staged = native(to_path(partial));
    std::filesystem::path const destination = native(to_path(target_path));
    try {
        sync_file(partial);
    }
    catch (...) {
        std::error_code ignored;
        std::filesystem::remove(staged, ignored);
        throw;
    }
    std::filesystem::rename(staged, destination, ec);
    if (ec) {
        std::filesystem::remove(destination, ec);
        std::filesystem::rename(staged, destination, ec);
        if (ec) {
            std::error_code ignored;
            std::filesystem::remove(staged, ignored);
            throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                        "cannot move download into place: " + target_path + ": " + describe(ec));
        }
    }
    sync_parent_directory(target_path);
    return true;
}

} // namespace detail
} // namespace nodestone
