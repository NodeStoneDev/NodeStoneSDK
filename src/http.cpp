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

/** Directory that holds the loaded module containing \c symbol, or empty. */
std::string module_directory(void* symbol)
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
    return std::filesystem::path(std::wstring(buffer, buffer + length)).parent_path().string();
#else
    (void)symbol;
    return {};
#endif
}

/** Directory that holds the running executable, or empty. */
std::string executable_directory()
{
#ifdef _WIN32
    wchar_t buffer[MAX_PATH] = {0};
    DWORD const length = GetModuleFileNameW(nullptr, buffer, MAX_PATH);
    if (length == 0 || length >= MAX_PATH) return {};
    return std::filesystem::path(std::wstring(buffer, buffer + length)).parent_path().string();
#else
    return {};
#endif
}

std::string existing_file(std::string const& candidate)
{
    if (candidate.empty()) return {};
    std::error_code ec;
    return std::filesystem::is_regular_file(candidate, ec) ? candidate : std::string{};
}

std::string first_existing(std::vector<std::string> const& candidates)
{
    for (std::string const& candidate : candidates) {
        if (std::string const found = existing_file(candidate); !found.empty()) return found;
    }
    return {};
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
 *   3. the well-known MSYS2 / Git for Windows / Linux locations
 */
std::string locate_ca_bundle()
{
    for (char const* name : {"NODESTONE_CA_BUNDLE", "CURL_CA_BUNDLE", "SSL_CERT_FILE"}) {
        char const* value = std::getenv(name);
        if (value == nullptr) continue;
        if (std::string const found = existing_file(value); !found.empty()) return found;
    }

    constexpr char const* names[] = {
        "ca-bundle.crt",
        "cacert.pem",
        "certs/ca-bundle.crt",
        "etc/ssl/certs/ca-bundle.crt",
    };

    std::vector<std::string> candidates;
    std::vector<std::string> directories;
    for (std::string const& directory :
         {module_directory(reinterpret_cast<void*>(&locate_ca_bundle)), executable_directory()}) {
        if (directory.empty()) continue;
        directories.push_back(directory);
        // a launcher may lay the runtime out either beside or above the library
        directories.push_back(join_path(parent_path(directory), "runtime"));
    }
    for (std::string const& directory : directories) {
        for (char const* name : names) candidates.push_back(join_path(directory, name));
    }
    if (std::string const found = first_existing(candidates); !found.empty()) return found;

    return first_existing({
#ifdef _WIN32
        "C:/msys64/mingw64/etc/ssl/certs/ca-bundle.crt",
        "C:/Program Files/Git/mingw64/etc/ssl/certs/ca-bundle.crt",
        "C:/Program Files/Git/mingw64/ssl/certs/ca-bundle.crt",
        "C:/Program Files/curl/ca-bundle.crt",
#else
        "/etc/ssl/certs/ca-bundle.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
#endif
    });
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

} // namespace

std::string const& ca_bundle_path()
{
    static std::string const path = locate_ca_bundle();
    return path;
}

struct HttpClient::Impl {
    CURL* handle = nullptr;
    std::string user_agent = "NodestoneSDK/0.1.0";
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
        // locate_ca_bundle above), so an explicit bundle always wins. Only when
        // none can be found do we ask for the Windows certificate store, which
        // is a best effort on this libcurl build.
        if (std::string const& ca_bundle = ca_bundle_path(); !ca_bundle.empty()) {
            curl_easy_setopt(handle, CURLOPT_CAINFO, ca_bundle.c_str());
        } else {
#if defined(_WIN32) && defined(CURLSSLOPT_NATIVE_CA)
            curl_easy_setopt(handle, CURLOPT_SSL_OPTIONS,
                             static_cast<long>(CURLSSLOPT_NATIVE_CA));
#endif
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
