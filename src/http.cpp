/*
 * Nodestone Client SDK — blocking HTTP client on top of Boost.Beast.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Two unrelated responsibilities live here, in this order:
 *
 *   1. Trust anchors. TLS verification starts from the operating system's own
 *      trust store — the Windows ROOT store on Windows, the compiled-in
 *      default paths elsewhere — and an optional CA bundle found on disk (or
 *      named by an environment variable) is added on top. A bundle is a
 *      convenience for deployments that cannot read the system store, not a
 *      requirement: see tls_context() below.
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
#include <boost/asio/ssl.hpp>
#include <boost/asio/ssl/host_name_verification.hpp>
#include <boost/asio/steady_timer.hpp>
#include <boost/beast/core.hpp>
#include <boost/beast/http.hpp>
#include <boost/beast/ssl.hpp>

#include <algorithm>
#include <array>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <functional>
#include <memory>
#include <string>
#include <system_error>
#include <type_traits>
#include <vector>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
// The ROOT store walk below; wincrypt.h must follow windows.h.
#include <wincrypt.h>
#endif

#include <openssl/ssl.h>
#include <openssl/x509.h>
#include <openssl/x509_vfy.h>

namespace nodestone {
namespace detail {

namespace {

namespace fs = std::filesystem;

/** Directory that holds the loaded module containing \c symbol, or empty. */
fs::path module_directory(void* symbol)
{
#ifdef _WIN32
    HMODULE module = nullptr;
    if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                               | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                           reinterpret_cast<LPCWSTR>(symbol), &module)
        == 0)
        return {};
    wchar_t buffer[MAX_PATH] = {0};
    DWORD const length = GetModuleFileNameW(module, buffer, MAX_PATH);
    if (length == 0 || length >= MAX_PATH) return {};
    return fs::path(std::wstring(buffer, buffer + length)).parent_path();
#else
    // On POSIX systems we cannot ask for "the shared object containing this
    // address" without dladdr(), and the answer would be useless anyway: the
    // release layout puts the library in `lib/` next to the bundle, not on top
    // of it. Returning the empty path leaves the search to the executable
    // below, which is where both the release archives and a launcher put it.
    (void)symbol;
    return {};
#endif
}

/** Directory that holds the running executable, or empty. */
fs::path executable_directory()
{
#ifdef _WIN32
    wchar_t buffer[MAX_PATH] = {0};
    DWORD const length = GetModuleFileNameW(nullptr, buffer, MAX_PATH);
    if (length == 0 || length >= MAX_PATH) return {};
    return fs::path(std::wstring(buffer, buffer + length)).parent_path();
#else
    // Linux: /proc/self/exe. Fall back to the current directory, which is what
    // a launcher that does not want to depend on /proc would expect.
    std::error_code ec;
    fs::path exe = fs::read_symlink("/proc/self/exe", ec);
    if (!ec) return exe.parent_path();
    fs::path cwd = fs::current_path(ec);
    return ec ? fs::path{} : cwd;
#endif
}

bool is_readable_file(fs::path const& candidate)
{
    if (candidate.empty()) return false;
    std::error_code ec;
    return fs::is_regular_file(candidate, ec);
}

fs::path first_existing(std::vector<fs::path> const& candidates)
{
    for (fs::path const& candidate : candidates) {
        if (is_readable_file(candidate)) return candidate;
    }
    return {};
}

/** The file names a bundle is published under, relative to a search root. */
std::vector<fs::path> bundle_relative_paths()
{
    std::vector<fs::path> out;
    for (std::string const& name : ca_bundle_file_names()) out.emplace_back(name);
    return out;
}

/**
 * The per-machine locations a bundle may live at when the application did not
 * ship one. These are the distribution defaults of the platforms the SDK
 * supports, not developer-machine paths: MSYS2 (whose OpenSSL build points at
 * a prefix that only exists inside the MSYS2 installation), and the Debian and
 * RHEL bundle names on Unix.
 */
std::vector<fs::path> system_bundle_candidates()
{
    std::vector<fs::path> out;
#ifdef _WIN32
    // MSYS2 / MinGW-w64. The SDK is built against the UCRT64 environment, which
    // is where its OpenSSL comes from; the other MSYS2 environments follow.
    for (char const* root : {"C:/msys64/ucrt64", "C:/msys64/mingw64", "C:/msys64/clang64",
                             "D:/msys64/ucrt64", "D:/msys64/mingw64", "D:/msys64/clang64"}) {
        out.emplace_back(fs::path(root) / "etc/ssl/certs/ca-bundle.crt");
        out.emplace_back(fs::path(root) / "ssl/certs/ca-bundle.crt");
    }
#else
    // Debian/Ubuntu/Alpine: only /etc/ssl/certs/ca-certificates.crt carries the
    // full set on these distributions.
    out.emplace_back("/etc/ssl/certs/ca-certificates.crt");
    // RHEL/Fedora/CentOS.
    out.emplace_back("/etc/pki/tls/certs/ca-bundle.crt");
    // Upstream OpenSSL, Alpine, and anything using the SSL_CERT_FILE default.
    out.emplace_back("/etc/ssl/certs/ca-bundle.crt");
    out.emplace_back("/etc/ssl/cert.pem");
    // macOS: OpenSSL never reads the keychain, and Homebrew ships its own file.
    out.emplace_back("/usr/local/etc/ca-certificates/cert.pem");
    out.emplace_back("/opt/homebrew/etc/ca-certificates/cert.pem");
#endif
    return out;
}

/** Directories that are searched for a bundle published beside the binary. */
std::vector<fs::path> application_bundle_directories(void* symbol)
{
    std::vector<fs::path> directories;
    fs::path const module_dir = module_directory(symbol);
    fs::path const exe_dir = executable_directory();
    for (fs::path const& directory : {module_dir, exe_dir}) {
        if (directory.empty()) continue;
        directories.push_back(directory);
        // A launcher may lay the runtime out either beside the library or in a
        // `runtime/` sibling directory.
        directories.push_back(directory.parent_path() / "runtime");
        // The native release archives put the bundle one level up from `bin/`
        // (Windows) or `lib/` (Linux), and the Rust and .NET bindings stage it
        // next to the managed assemblies. Cover both.
        directories.push_back(directory.parent_path());
        // A Linux launcher runs from `<prefix>/bin` while the archive publishes
        // the bundle as `<prefix>/lib/ca-bundle.crt`, which is two levels
        // sideways rather than up. module_directory() cannot help there, so the
        // conventional library directories are probed explicitly.
        directories.push_back(directory.parent_path() / "lib");
        directories.push_back(directory.parent_path() / "lib64");
    }
    return directories;
}

/**
 * Probes every candidate and returns the first bundle that exists.
 *
 * Split out from locate_ca_bundle() so a test can drive the search with a
 * private list of directories instead of mutating the process environment.
 */
fs::path resolve_ca_bundle(std::vector<fs::path> const& candidates)
{
    return first_existing(candidates);
}

/** Every file the search will consider, in resolution order. */
std::vector<fs::path> ca_bundle_candidates(void* symbol)
{
    std::vector<fs::path> candidates;
    for (fs::path const& directory : application_bundle_directories(symbol)) {
        for (fs::path const& name : bundle_relative_paths()) candidates.push_back(directory / name);
    }
    for (fs::path const& candidate : system_bundle_candidates()) candidates.push_back(candidate);
    return candidates;
}

/**
 * Locates a CA certificate bundle.
 *
 * Historical note, kept because it explains why this search is shaped the way
 * it is: MSYS2's *libcurl* baked a configure-time prefix (originally
 * "/mingw64/...") into the binary, and Windows resolves that against the
 * current drive, so the value was wrong for anyone not running from the MSYS2
 * installation root. That is what made a shipped bundle necessary in the first
 * place. The current code path does not go through libcurl and does not inherit
 * that defect -- OpenSSL's own default paths resolve correctly here (121
 * anchors on a stock MSYS2 install) -- so the bundle is now additive.
 *
 * A bundle is now an *optional overlay*, not a requirement: the trust anchors
 * come from the platform (see load_trust_anchors()), and a bundle only adds to
 * them. This function still exists because an operator may want a private CA
 * honoured, and because existing launchers already point these variables at a
 * file. Resolution order:
 *   1. NODESTONE_CA_BUNDLE, then CURL_CA_BUNDLE, then SSL_CERT_FILE
 *      (the CURL_CA_BUNDLE name is still honoured: it is what launchers written
 *      against the libcurl-based builds already set)
 *   2. conventional file names beside the loaded nodestone library, its parent
 *      (so the example binary next to "nodestone.dll" also finds "runtime/"),
 *      and beside the executable
 *   3. the platform's own well-known locations
 *
 * An empty result means "no overlay configured", which is the normal case on
 * a stock machine: the platform anchors are already loaded by
 * load_trust_anchors(), so nothing here treats an empty path as an error.
 */
fs::path locate_ca_bundle()
{
    for (char const* name : {"NODESTONE_CA_BUNDLE", "CURL_CA_BUNDLE", "SSL_CERT_FILE"}) {
        char const* value = std::getenv(name);
        if (value == nullptr || value[0] == '\0') continue;
        if (fs::path const path(value); is_readable_file(path)) return path;
    }

    return resolve_ca_bundle(ca_bundle_candidates(reinterpret_cast<void*>(&locate_ca_bundle)));
}

/**
 * Converts a path to the UTF-8 narrow form every consumer expects.
 *
 * Two properties matter. The bytes must be UTF-8, because `path::string()`
 * narrows with the ANSI code page and silently mangles any non-ASCII directory
 * ("C:\Users\张三\...") into a path that does not exist. And the separators are
 * `/`, so the value is a valid path on every platform and reads the same in
 * diagnostics as it does in `NODESTONE_CA_BUNDLE`; Windows accepts forward
 * slashes in every API the path reaches.
 */
std::string path_to_utf8(fs::path const& path)
{
#ifdef _WIN32
    // In C++17 `u8string()` returns std::string holding exactly those bytes.
    return path.generic_u8string();
#else
    return path.generic_string();
#endif
}

} // namespace

std::string const& ca_bundle_path()
{
    static std::string const path = path_to_utf8(locate_ca_bundle());
    return path;
}

std::vector<std::string> const& ca_bundle_file_names()
{
    static std::vector<std::string> const names = {
        "ca-bundle.crt",
        "cacert.pem",
        "certs/ca-bundle.crt",
        "etc/ssl/certs/ca-bundle.crt",
    };
    return names;
}

std::string ca_bundle_in_directories(std::vector<std::string> const& directories)
{
    std::vector<fs::path> candidates;
    for (std::string const& directory : directories) {
        if (directory.empty()) continue;
        for (std::string const& name : ca_bundle_file_names())
            candidates.push_back(fs::path(directory) / name);
    }
    return path_to_utf8(first_existing(candidates));
}

bool ca_bundle_ok(std::vector<std::string> const& source_urls, bool bundle_found)
{
    // TLS is always possible now: verification starts from the operating
    // system's trust store, which every supported platform provides, so a
    // bundle sitting next to the library is a convenience rather than a
    // precondition. The parameters are kept because the question "is TLS
    // possible here?" is still the right one to ask — a platform without a
    // usable system store would answer differently — and because callers and
    // tests already pass them.
    (void)source_urls;
    (void)bundle_found;
    return true;
}

bool ca_bundle_ok(std::vector<std::string> const& source_urls)
{
    return ca_bundle_ok(source_urls, !ca_bundle_path().empty());
}

void require_ca_bundle(std::vector<std::string> const& source_urls, std::string const& bundle)
{
    // Deliberately a no-op. This used to throw CaBundleMissing when an
    // https:// source was configured and no bundle could be found, on the
    // theory that the alternative was a silent "every source is unreachable".
    // That reasoning no longer holds: the system trust store is loaded first
    // and unconditionally, so the absence of a bundle says nothing about
    // whether a handshake will succeed.
    (void)source_urls;
    (void)bundle;
}

void require_ca_bundle(std::vector<std::string> const& source_urls)
{
    require_ca_bundle(source_urls, ca_bundle_path());
}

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
// Only http:// proxies are understood. A socks5:// or https:// value is an
// error rather than something to skip: silently connecting directly would send
// the request around a proxy that was configured on purpose.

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

    // "socks5://" and "https://" are named explicitly instead of being treated
    // as a syntax error: the operator set something deliberate, and the answer
    // they need is "this build only speaks http proxies".
    if (scheme != "http") {
        detail = "the proxy in " + source + " uses the \"" + scheme +
            "://\" scheme, but only http:// proxies are supported";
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
    // what every "http_proxy=host" line in a shell profile means.
    out.port = port == 0 ? 80 : port;
    out.user.clear();
    out.password.clear();
    out.source = source;
    if (!userinfo.empty()) {
        auto const colon = userinfo.find(':');
        out.user = percent_decode(userinfo.substr(0, colon));
        if (colon != std::string::npos) out.password = percent_decode(userinfo.substr(colon + 1));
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

namespace {

/** What the environment says about one hop. */
struct ProxyDecision {
    bool use = false;
    bool failed = false;
    std::string detail;
    ProxyEndpoint endpoint;
};

/**
 * Chooses the proxy for one hop, or reports why it cannot.
 *
 * Read per hop rather than once per client, so a redirect that crosses schemes
 * picks up the variable that matches the scheme it is now using.
 */
ProxyDecision decide_proxy(bool tls, std::string const& host, int port)
{
    ProxyDecision out;

    EnvValue const configured = tls
        ? first_env({"https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"})
        : first_env({"http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"});
    if (configured.empty()) return out;

    // no_proxy is consulted before the value is parsed: an exclusion list is
    // how a launcher reaches an intranet host, and a malformed proxy setting
    // must not stop that host from being fetched directly.
    EnvValue const bypass = first_env({"no_proxy", "NO_PROXY"});
    if (!bypass.empty() && proxy_bypasses(bypass.value, host, port)) return out;

    if (!parse_proxy_endpoint(configured.value, configured.name, out.endpoint, out.detail)) {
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

bool engine_proxy_settings(std::string& host, int& port, std::string& user,
                           std::string& password, std::string& detail)
{
    // One proxy for the engine, so the scheme split of the HTTP client cannot
    // be reproduced: prefer https_proxy, because an https:// source is the one
    // a proxy is most often deployed for, and fall back through the rest of the
    // chain the HTTP client uses for http sources.
    EnvValue const configured =
        first_env({"https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"});
    if (configured.empty()) {
        detail.clear();
        return false;
    }

    ProxyEndpoint endpoint;
    if (!parse_proxy_endpoint(configured.value, configured.name, endpoint, detail)) {
        // Left for the caller to report: the alternative is an engine that
        // quietly connects directly, which is exactly what an operator who
        // configured a proxy is trying to prevent.
        return false;
    }

    host = endpoint.host;
    port = endpoint.port;
    user = endpoint.user;
    password = endpoint.password;
    return true;
}

std::string engine_no_proxy()
{
    EnvValue const value = first_env({"no_proxy", "NO_PROXY"});
    return value.value;
}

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

        std::string out = "http://";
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
        out += found.name;
        out += ")";
        return out;
    }
    return "none";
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

#ifdef _WIN32
/**
 * Adds every certificate in a Windows certificate store to `store`.
 *
 * The certificates are *added* to the store OpenSSL already has, never
 * installed over it. ssl::context::set_default_verify_paths() has just filled
 * that store from the CA file compiled into OpenSSL — a path that MSYS2 bakes
 * in at build time and that resolves against the current drive on Windows, so
 * it frequently holds nothing. Replacing the store would discard whatever those
 * default paths did find; adding to it can only widen trust.
 *
 * A store that cannot be opened is not an error. CertOpenSystemStoreA() returns
 * NULL for a restricted or non-interactive account (GetLastError() == 5), and
 * the caller still has the default paths and any bundle. Refusing to start
 * there would turn "fewer anchors than usual" into "no TLS at all".
 *
 * Returns the number of certificates added, for diagnostics and tests.
 */
int add_windows_root_certificates(::X509_STORE* store, char const* store_name)
{
    if (store == nullptr) return 0;

    HCERTSTORE const system_store = ::CertOpenSystemStoreA(0, store_name);
    if (system_store == nullptr) return 0;

    int added = 0;
    ::PCCERT_CONTEXT context = nullptr;
    // CertEnumCertificatesInStore() *releases* the context passed to it, so the
    // loop must not free it as well — doing both is a double free inside
    // crypt32, and the enumeration callback is exactly where it crashes.
    while ((context = ::CertEnumCertificatesInStore(system_store, context)) != nullptr) {
        // d2i_X509() advances the pointer it is given, so hand it a local copy.
        unsigned char const* der = context->pbCertEncoded;
        ::X509* certificate = ::d2i_X509(nullptr, &der, static_cast<long>(context->cbCertEncoded));
        if (certificate != nullptr) {
            // X509_STORE_add_cert() takes its own reference; a duplicate is
            // expected for a certificate already present and is not a failure.
            ::X509_STORE_add_cert(store, certificate);
            ::X509_free(certificate);
            ++added;
        }
    }
    ::CertCloseStore(system_store, 0);
    return added;
}
#endif

/**
 * Seeds `context` with every trust anchor the platform offers.
 *
 * Order matters only in that nothing here is destructive: the compiled-in
 * default paths go in first, then the operating system's own store, then an
 * optional bundle. Each step can fail without invalidating the previous ones,
 * which is what makes a machine with an unreadable bundle still able to reach
 * an https source.
 */
void load_trust_anchors(ssl::context& context)
{
    // 1. OpenSSL's compiled-in default paths. On a normal Unix install this is
    //    the whole answer; on Windows it usually finds nothing.
    system_error_code ignored;
    context.set_default_verify_paths(ignored);

    // 2. The platform store. This is the difference between "works on the
    //    developer's machine" and "works on a user's machine": a launcher
    //    ships on machines that have no MSYS2 installation and therefore no
    //    ca-bundle.crt at any of the paths the search below knows about.
#ifdef _WIN32
    if (::X509_STORE* store = ::SSL_CTX_get_cert_store(context.native_handle()))
        add_windows_root_certificates(store, "ROOT");
#endif

    // 3. An explicit bundle, when one was found or named. load_verify_file()
    //    adds to the store rather than replacing it.
    if (std::string const& bundle = ca_bundle_path(); !bundle.empty())
        context.load_verify_file(bundle); // throws when the file is unusable
}
namespace http = beast::http;
using tcp = net::ip::tcp;

using Clock = std::chrono::steady_clock;
using TimePoint = Clock::time_point;

/** Curl's CURLOPT_LOW_SPEED_LIMIT, kept so the abort threshold does not move. */
constexpr std::int64_t kLowSpeedLimit = 512;

/** Curl's CURLOPT_MAXREDIRS: eight hops, then the request fails. */
constexpr int kMaxRedirects = 8;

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
    bool redirect = false;
    bool cancelled = false;
    bool failed = false;
    std::string location;
    std::string effective_url;
    std::string detail;
};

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
 * the TCP/TLS setup, and CURLOPT_TIMEOUT bounded the whole request. Both are
 * absolute instants counted from the moment the hop starts, so a transfer that
 * keeps trickling cannot push its own deadline out.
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
 * "connecting to compass.nodestone.asxz.one timed out", while the same request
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
             std::int64_t body_limit, HopResult& hop)
        : m_stream(stream)
        , m_settings(settings)
        , m_deadlines(deadlines)
        , m_body_limit(body_limit)
        , m_hop(hop)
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
            m_parser.body_limit(boost::optional<std::uint64_t>());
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

        auto const now = Clock::now();
        double const elapsed = std::chrono::duration<double>(now - m_window_start).count();
        if (elapsed < static_cast<double>(m_settings.total_timeout)) return true;

        double const rate = static_cast<double>(m_received - m_window_bytes) / elapsed;
        if (rate >= static_cast<double>(kLowSpeedLimit)) {
            m_window_start = now;
            m_window_bytes = m_received;
            return true;
        }

        m_hop.failed = true;
        m_hop.detail = "the transfer averaged " + std::to_string(static_cast<long long>(rate)) +
            " bytes/s for " + std::to_string(static_cast<long long>(elapsed)) +
            " s, below the " + std::to_string(kLowSpeedLimit) + " bytes/s floor";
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
bool drive(net::io_context& ioc, CancellationToken const& cancel)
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

void open_tunnel(net::io_context& ioc, Settings const& settings, Deadlines deadlines,
                 ProxyEndpoint const& proxy, AbsoluteUrl const& absolute,
                 beast::tcp_stream& socket, HopResult& hop, CancellationToken const& cancel)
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
             CancellationToken const& cancel)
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

    if (proxy.use && absolute.tls) {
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
            std::make_shared<Exchange<TlsStream>>(stream, settings, deadlines, body_limit, hop);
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
        // A proxy is spoken to in absolute-URI form ("GET http://host/path"),
        // which is what lets one connection front many origins.
        std::string const target = proxy.use ? absolute.effective_url : absolute.target;
        std::string const authorization =
            proxy.use ? proxy_authorization_header(proxy.endpoint) : std::string();
        auto exchange =
            std::make_shared<Exchange<beast::tcp_stream>>(socket, settings, deadlines, body_limit,
                                                          hop);
        exchange->start(target, absolute.host_header, absolute.effective_url, authorization, sink);
        if (!drive(ioc, cancel)) {
            hop.cancelled = true;
            hop.failed = true;
            hop.detail = "request cancelled";
        }
    }
}

} // namespace

int trust_anchor_count()
{
    // Built through the same path a real client uses, so this counts exactly
    // the anchors a handshake would have available. A zero here means no
    // https:// source can ever verify, which is worth catching in a test rather
    // than in a bug report that reads "every source is unreachable".
    ssl::context context(ssl::context::tls_client);
    load_trust_anchors(context);
    ::X509_STORE* const store = ::SSL_CTX_get_cert_store(context.native_handle());
    if (store == nullptr) return 0;
    // STACK_OF() pastes its argument into a type name, so it cannot be given a
    // qualified id: the macro would form "stack_st_::X509_OBJECT".
    STACK_OF(X509_OBJECT)* const objects = ::X509_STORE_get0_objects(store);
    return objects == nullptr ? 0 : ::sk_X509_OBJECT_num(objects);
}

struct HttpClient::Impl {
    Settings settings;
    std::unique_ptr<ssl::context> tls;

    /**
     * The TLS context is built once per client, on first use. Doing it lazily
     * keeps an HTTP-only deployment from paying for (or failing on) a CA load it
     * never needs, and keeping it alive across requests shares OpenSSL's loaded
     * trust store and session cache between them.
     */
    ssl::context& tls_context()
    {
        if (tls) return *tls;

        auto context = std::make_unique<ssl::context>(ssl::context::tls_client);
        context->set_options(ssl::context::default_workarounds);
        load_trust_anchors(*context);

        tls = std::move(context);
        return *tls;
    }

    /** Performs one hop with the client's settings, TLS context included. */
    void perform(std::string const& url, Deadlines const& deadlines, std::int64_t body_limit,
                 BodySink const& sink, HopResult& hop, CancellationToken const& cancel)
    {
        Settings local = settings;
        // run_hop dispatches on the scheme; the context is built here so a CA
        // bundle that cannot be loaded reports the path it tried.
        if (starts_with(ascii_lower(url), "https://")) {
            try {
                local.tls = &tls_context();
            } catch (std::exception const& error) {
                hop.failed = true;
                hop.detail = "cannot load the CA certificate bundle " + ca_bundle_path() + ": " +
                    error.what();
                return;
            }
        }
        run_hop(local, deadlines, url, body_limit, sink, hop, cancel);
    }
};

HttpClient::HttpClient() : m_impl(new Impl) {}

HttpClient::~HttpClient() = default;

void HttpClient::configure(std::string user_agent, int connect_timeout_seconds,
                           int total_timeout_seconds, std::int64_t max_body_bytes)
{
    m_impl->settings.user_agent = std::move(user_agent);
    m_impl->settings.connect_timeout = connect_timeout_seconds;
    m_impl->settings.total_timeout = total_timeout_seconds;
    m_impl->settings.max_body_bytes = max_body_bytes;
}

HttpResponse HttpClient::get(std::string const& url, CancellationToken const& cancel)
{
    std::string current = url;
    // One budget for the whole call: curl's CURLOPT_TIMEOUT also spanned the
    // redirect chain, not each hop.
    Deadlines const deadlines = make_deadlines(m_impl->settings);

    for (int redirects = 0;; ++redirects) {
        std::string body;
        BodySink sink;
        sink.on_data = [&body](char const* data, std::size_t size) {
            body.append(data, size);
            return true;
        };

        HopResult hop;
        m_impl->perform(current, deadlines, m_impl->settings.max_body_bytes, sink, hop, cancel);

        // Either the sink refused the bytes or the token tripped mid-hop; both
        // mean "the caller asked to stop", and the partial body is discarded.
        if (hop.cancelled) throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
        if (hop.failed)
            throw Error(ErrorCode::SourceUnreachable, "GET " + url + " failed: " + hop.detail);

        if (!hop.redirect) {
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
    }
}

bool HttpClient::download_to_file(
    std::string const& url, std::string const& target_path,
    std::function<bool(std::int64_t, std::int64_t)> const& on_progress,
    CancellationToken const& cancel)
{
    auto const directory = parent_path(target_path);
    if (!directory.empty()) make_directories(directory);

    // download next to the destination, then rename: an interrupted transfer
    // must never leave a truncated file that looks complete
    std::string const partial = target_path + ".part";
    std::FILE* file = std::fopen(partial.c_str(), "wb");
    if (file == nullptr)
        throw Error(ErrorCode::StorageFailure, "cannot open for writing: " + partial);

    struct FileState {
        std::FILE* file = nullptr;
        std::function<bool(std::int64_t, std::int64_t)> const* on_progress = nullptr;
        std::int64_t written = 0;
        std::int64_t total = 0;
        bool cancelled = false;
        // A failing fwrite is a storage problem, not a cancellation; curl
        // reported it as a transport error and so does this.
        bool write_failed = false;
    } state;
    state.file = file;
    state.on_progress = &on_progress;

    BodySink sink;
    sink.on_total = [&state](std::int64_t total) { state.total = total < 0 ? 0 : total; };
    sink.on_data = [&state](char const* data, std::size_t size) {
        if (std::fwrite(data, 1, size, state.file) != size) {
            state.write_failed = true;
            return false;
        }
        state.written += static_cast<std::int64_t>(size);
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
    Deadlines const deadlines = make_deadlines(m_impl->settings);
    for (int redirects = 0;; ++redirects) {
        if (redirects > 0) {
            // A redirect restarts the body: whatever the previous hop wrote is
            // a landing page, not the file.
            std::fseek(file, 0, SEEK_SET);
            state.written = 0;
        }

        hop = HopResult{};
        m_impl->perform(current, deadlines, -1, sink, hop, cancel);

        if (hop.failed || hop.cancelled) break;
        if (!hop.redirect) break;

        if (redirects >= kMaxRedirects) {
            hop.failed = true;
            hop.detail = "maximum (" + std::to_string(kMaxRedirects) + ") redirects followed";
            break;
        }
        current = resolve_location(current, hop.location);
    }

    std::fclose(file);

    if (hop.failed || hop.cancelled) {
        std::error_code ec;
        std::filesystem::remove(partial, ec);
        // Three ways to stop early, and they must not be confused: a failing
        // fwrite is a storage problem, `on_progress` returning false and a
        // tripped token are both cancellations. The `.part` file is already
        // gone, so a later retry starts clean instead of resuming a half file.
        if (state.write_failed)
            throw Error(ErrorCode::StorageFailure, "cannot write to: " + partial);
        if (state.cancelled || hop.cancelled)
            throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
        throw Error(ErrorCode::SourceUnreachable, "GET " + url + " failed: " + hop.detail);
    }

    if (hop.status < 200 || hop.status >= 300) {
        std::error_code ec;
        std::filesystem::remove(partial, ec);
        return false;
    }

    std::error_code ec;
    std::filesystem::rename(partial, target_path, ec);
    if (ec) {
        std::filesystem::remove(target_path, ec);
        std::filesystem::rename(partial, target_path, ec);
        if (ec) {
            std::error_code ignored;
            std::filesystem::remove(partial, ignored);
            throw Error(ErrorCode::StorageFailure,
                        "cannot move download into place: " + target_path);
        }
    }
    return true;
}

} // namespace detail
} // namespace nodestone
