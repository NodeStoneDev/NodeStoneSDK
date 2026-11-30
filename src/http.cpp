/*
 * Nodestone Client SDK — blocking HTTP client on top of libcurl.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include <curl/curl.h>

#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <mutex>
#include <string>
#include <system_error>
#include <vector>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

namespace nodestone {
namespace detail {

namespace {

/** libcurl's global init is reference counted so that several clients can coexist. */
void global_curl_init()
{
    static std::once_flag once;
    std::call_once(once, [] {
        if (curl_global_init(CURL_GLOBAL_DEFAULT) != CURLE_OK)
            throw Error(ErrorCode::InternalError, "curl_global_init failed");
    });
}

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
 * supports, not developer-machine paths: MSYS2 (whose libcurl hard-codes a
 * broken /mingw64/... prefix), schannel-aware Windows builds, and the Debian
 * and RHEL bundle names on Unix.
 */
std::vector<fs::path> system_bundle_candidates()
{
    std::vector<fs::path> out;
#ifdef _WIN32
    // MSYS2 / MinGW-w64. The SDK is built against the UCRT64 environment, which
    // is where its libcurl comes from; the other MSYS2 environments follow.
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

/** Whether any source URL is https, i.e. whether TLS will be used at all. */
bool any_https_source(std::vector<std::string> const& source_urls)
{
    for (std::string const& url : source_urls) {
        if (starts_with(ascii_lower(url), "https://")) return true;
    }
    return false;
}

/**
 * Locates a CA certificate bundle.
 *
 * MSYS2's libcurl bakes a configure-time default of
 * "/mingw64/etc/ssl/certs/ca-bundle.crt" into the binary. Windows resolves that
 * against the current drive, so the value is wrong for anyone who is not
 * running from the MSYS2 installation root and every TLS handshake dies with
 * "error adding trust anchors from file".
 *
 * CURLSSLOPT_NATIVE_CA is not a usable fallback on this build: with the option
 * set, and even with CURLOPT_CAINFO cleared first, libcurl 8.23.0 / OpenSSL
 * 4.1.0 as shipped by MSYS2 still fails (CURLE_SSL_CACERT_BADFILE, then
 * CURLE_PEER_FAILED_VERIFICATION). Both were measured, not assumed.
 *
 * The shipped runtime therefore carries its own bundle and this function finds
 * it. Resolution order:
 *   1. NODESTONE_CA_BUNDLE, then CURL_CA_BUNDLE, then SSL_CERT_FILE
 *   2. conventional file names beside the loaded nodestone library, its parent
 *      (so the example binary next to "nodestone.dll" also finds "runtime/"),
 *      and beside the executable
 *   3. the platform's own well-known locations
 *
 * An empty result is not a fallback situation: see ca_bundle_ok().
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

std::size_t write_to_string(char* ptr, std::size_t size, std::size_t nmemb, void* userdata)
{
    auto* out = static_cast<std::string*>(userdata);
    std::size_t const total = size * nmemb;
    // hard stop well before any plausible manifest size, so a hostile or
    // broken server cannot make us allocate without bound
    if (out->size() + total > 512ull * 1024 * 1024) return 0;
    out->append(ptr, total);
    return total;
}

struct FileSink {
    std::FILE* file = nullptr;
    std::int64_t written = 0;
    std::int64_t total = 0;
    std::function<bool(std::int64_t, std::int64_t)> const* on_progress = nullptr;
    bool cancelled = false;
};

std::size_t write_to_file(char* ptr, std::size_t size, std::size_t nmemb, void* userdata)
{
    auto* sink = static_cast<FileSink*>(userdata);
    std::size_t const total = size * nmemb;
    if (std::fwrite(ptr, 1, total, sink->file) != total) return 0;
    sink->written += static_cast<std::int64_t>(total);
    if (sink->on_progress && *sink->on_progress) {
        if (!(*sink->on_progress)(sink->written, sink->total)) {
            sink->cancelled = true;
            return 0; // aborts the transfer
        }
    }
    return total;
}

/**
 * Converts a path to the UTF-8 narrow form libcurl and libtorrent expect.
 *
 * Two properties matter. The bytes must be UTF-8, because `path::string()`
 * narrows with the ANSI code page and silently mangles any non-ASCII directory
 * ("C:\Users\张三\...") into a path that does not exist; libcurl converts
 * CURLOPT_CAINFO from UTF-8 to UTF-16 itself, so UTF-8 is the correct wire
 * format. And the separators are `/`, so the value is a valid URL-independent
 * path on every platform and reads the same in diagnostics as it does in
 * `NODESTONE_CA_BUNDLE`; Windows accepts forward slashes in every API the
 * path reaches.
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
    // A bundle that is present always satisfies the requirement; a missing one
    // only matters when the session actually speaks TLS.
    return bundle_found || !any_https_source(source_urls);
}

bool ca_bundle_ok(std::vector<std::string> const& source_urls)
{
    return ca_bundle_ok(source_urls, !ca_bundle_path().empty());
}

void require_ca_bundle(std::vector<std::string> const& source_urls, std::string const& bundle)
{
    if (ca_bundle_ok(source_urls, !bundle.empty())) return;
    throw Error(ErrorCode::CaBundleMissing,
                "no CA certificate bundle was found but the configured sources include an "
                "https:// URL, so every TLS handshake would fail with a certificate error; "
                "set NODESTONE_CA_BUNDLE, ship ca-bundle.crt next to the library, or use "
                "http:// sources");
}

void require_ca_bundle(std::vector<std::string> const& source_urls)
{
    require_ca_bundle(source_urls, ca_bundle_path());
}

struct HttpClient::Impl {
    CURL* handle = nullptr;
    std::string user_agent = "NodestoneSDK/" NODESTONE_SDK_VERSION_STRING;
    int connect_timeout = 10;
    int total_timeout = 60;
    std::int64_t max_body_bytes = 32 * 1024 * 1024;

    Impl()
    {
        global_curl_init();
        handle = curl_easy_init();
        if (handle == nullptr)
            throw Error(ErrorCode::InternalError, "curl_easy_init failed");
    }

    ~Impl()
    {
        if (handle) curl_easy_cleanup(handle);
    }

    /** Resets per-request state to the configured defaults. */
    void reset()
    {
        curl_easy_reset(handle);
        curl_easy_setopt(handle, CURLOPT_USERAGENT, user_agent.c_str());
        curl_easy_setopt(handle, CURLOPT_CONNECTTIMEOUT, static_cast<long>(connect_timeout));
        curl_easy_setopt(handle, CURLOPT_TIMEOUT, static_cast<long>(total_timeout));
        curl_easy_setopt(handle, CURLOPT_FOLLOWLOCATION, 1L);
        curl_easy_setopt(handle, CURLOPT_MAXREDIRS, 8L);
        curl_easy_setopt(handle, CURLOPT_FAILONERROR, 0L);
        curl_easy_setopt(handle, CURLOPT_ACCEPT_ENCODING, "");
        curl_easy_setopt(handle, CURLOPT_NOSIGNAL, 1L);
        curl_easy_setopt(handle, CURLOPT_LOW_SPEED_LIMIT, 512L);
        curl_easy_setopt(handle, CURLOPT_LOW_SPEED_TIME, static_cast<long>(total_timeout));

        // libcurl's built-in CA location cannot be trusted on Windows (see
        // locate_ca_bundle above), so an explicit bundle always wins. A missing
        // bundle is not papered over here: Client::create() refuses to build a
        // TLS-speaking session without one, and a plain-HTTP session never needs
        // to verify anything.
        if (std::string const& ca_bundle = ca_bundle_path(); !ca_bundle.empty()) {
            curl_easy_setopt(handle, CURLOPT_CAINFO, ca_bundle.c_str());
        }
    }
};

HttpClient::HttpClient() : m_impl(new Impl) {}

HttpClient::~HttpClient() = default;

void HttpClient::configure(std::string user_agent, int connect_timeout_seconds,
                           int total_timeout_seconds, std::int64_t max_body_bytes)
{
    m_impl->user_agent = std::move(user_agent);
    m_impl->connect_timeout = connect_timeout_seconds;
    m_impl->total_timeout = total_timeout_seconds;
    m_impl->max_body_bytes = max_body_bytes;
}

HttpResponse HttpClient::get(std::string const& url)
{
    m_impl->reset();

    HttpResponse out;
    std::string body;

    char error_buffer[CURL_ERROR_SIZE] = {0};
    curl_easy_setopt(m_impl->handle, CURLOPT_URL, url.c_str());
    curl_easy_setopt(m_impl->handle, CURLOPT_WRITEFUNCTION, &write_to_string);
    curl_easy_setopt(m_impl->handle, CURLOPT_WRITEDATA, &body);
    curl_easy_setopt(m_impl->handle, CURLOPT_ERRORBUFFER, error_buffer);
    curl_easy_setopt(m_impl->handle, CURLOPT_MAXFILESIZE_LARGE,
                     static_cast<curl_off_t>(m_impl->max_body_bytes));

    CURLcode const result = curl_easy_perform(m_impl->handle);
    if (result != CURLE_OK) {
        std::string message = "GET " + url + " failed: ";
        message += error_buffer[0] != '\0' ? error_buffer : curl_easy_strerror(result);
        throw Error(ErrorCode::SourceUnreachable, std::move(message));
    }

    long status = 0;
    curl_easy_getinfo(m_impl->handle, CURLINFO_RESPONSE_CODE, &status);
    out.status = status;

    char* effective = nullptr;
    if (curl_easy_getinfo(m_impl->handle, CURLINFO_EFFECTIVE_URL, &effective) == CURLE_OK
        && effective != nullptr)
        out.effective_url = effective;

    out.body = std::move(body);
    return out;
}

bool HttpClient::download_to_file(
    std::string const& url, std::string const& target_path,
    std::function<bool(std::int64_t, std::int64_t)> const& on_progress)
{
    auto const directory = parent_path(target_path);
    if (!directory.empty()) make_directories(directory);

    // download next to the destination, then rename: an interrupted transfer
    // must never leave a truncated file that looks complete
    std::string const partial = target_path + ".part";
    std::FILE* file = std::fopen(partial.c_str(), "wb");
    if (file == nullptr)
        throw Error(ErrorCode::StorageFailure, "cannot open for writing: " + partial);

    m_impl->reset();

    FileSink sink;
    sink.file = file;
    sink.on_progress = &on_progress;

    char error_buffer[CURL_ERROR_SIZE] = {0};
    curl_easy_setopt(m_impl->handle, CURLOPT_URL, url.c_str());
    curl_easy_setopt(m_impl->handle, CURLOPT_WRITEFUNCTION, &write_to_file);
    curl_easy_setopt(m_impl->handle, CURLOPT_WRITEDATA, &sink);
    curl_easy_setopt(m_impl->handle, CURLOPT_ERRORBUFFER, error_buffer);

    CURLcode const result = curl_easy_perform(m_impl->handle);
    std::fclose(file);

    long status = 0;
    curl_easy_getinfo(m_impl->handle, CURLINFO_RESPONSE_CODE, &status);

    if (result != CURLE_OK) {
        std::error_code ec;
        std::filesystem::remove(partial, ec);
        if (sink.cancelled) throw Error(ErrorCode::Cancelled, "download cancelled: " + url);
        std::string message = "GET " + url + " failed: ";
        message += error_buffer[0] != '\0' ? error_buffer : curl_easy_strerror(result);
        throw Error(ErrorCode::SourceUnreachable, std::move(message));
    }

    if (status < 200 || status >= 300) {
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
