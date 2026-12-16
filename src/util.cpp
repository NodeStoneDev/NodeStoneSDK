/*
 * Nodestone Client SDK — utility implementation.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include <openssl/evp.h>
#include <openssl/sha.h>

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <fcntl.h>
#include <unistd.h>
#endif

#include <algorithm>
#include <array>
#include <atomic>
#include <cctype>
#include <cerrno>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <limits>
#include <memory>
#include <vector>

namespace fs = std::filesystem;

namespace nodestone {

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

Error::Error(ErrorCode code, std::string message, std::string orig_url,
             std::string nsfid, long long local_revision)
    : std::runtime_error(std::move(message))
    , m_code(code)
    , m_orig_url(std::move(orig_url))
    , m_nsfid(std::move(nsfid))
    , m_local_revision(local_revision)
{
}

char const* error_code_name(ErrorCode code) noexcept
{
    switch (code) {
    case ErrorCode::Ok: return "Ok";
    case ErrorCode::InvalidArgument: return "InvalidArgument";
    case ErrorCode::NotInitialised: return "NotInitialised";
    case ErrorCode::SourceUnreachable: return "SourceUnreachable";
    case ErrorCode::ManifestRejected: return "ManifestRejected";
    case ErrorCode::NoUsableSource: return "NoUsableSource";
    case ErrorCode::RevisionRollback: return "RevisionRollback";
    case ErrorCode::IntegrityFailure: return "IntegrityFailure";
    case ErrorCode::NotFound: return "NotFound";
    case ErrorCode::TorrentUnavailable: return "TorrentUnavailable";
    case ErrorCode::TorrentInvalid: return "TorrentInvalid";
    case ErrorCode::DownloadFailed: return "DownloadFailed";
    case ErrorCode::Cancelled: return "Cancelled";
    case ErrorCode::StorageFailure: return "StorageFailure";
    case ErrorCode::SignatureFailure: return "SignatureFailure";
    case ErrorCode::CaBundleMissing: return "CaBundleMissing";
    case ErrorCode::UploadDisabled: return "UploadDisabled";
    case ErrorCode::MetadataUnavailable: return "MetadataUnavailable";
    case ErrorCode::DiskFull: return "DiskFull";
    case ErrorCode::InternalError: return "InternalError";
    }
    return "Unknown";
}

// ---------------------------------------------------------------------------
// DeliveryResult
// ---------------------------------------------------------------------------

DeliveryResult DeliveryResult::makeTorrent(TorrentMeta meta)
{
    DeliveryResult r;
    r.m_kind = Kind::Torrent;
    r.m_torrent = std::move(meta);
    return r;
}

DeliveryResult DeliveryResult::makeDirectFile(std::string local_path)
{
    DeliveryResult r;
    r.m_kind = Kind::DirectFile;
    r.m_path = std::move(local_path);
    return r;
}

TorrentMeta const& DeliveryResult::torrent() const
{
    if (m_kind != Kind::Torrent)
        throw Error(ErrorCode::InternalError, "DeliveryResult is not a torrent");
    return m_torrent;
}

std::string const& DeliveryResult::localPath() const
{
    if (m_kind != Kind::DirectFile)
        throw Error(ErrorCode::InternalError, "DeliveryResult is not a direct file");
    return m_path;
}

namespace detail {

// ---------------------------------------------------------------------------
// text helpers
// ---------------------------------------------------------------------------

namespace {
char const* const kHexChars = "0123456789abcdef";
}

std::string to_hex(std::uint8_t const* data, std::size_t size)
{
    std::string out;
    out.resize(size * 2);
    for (std::size_t i = 0; i < size; ++i) {
        out[i * 2] = kHexChars[data[i] >> 4];
        out[i * 2 + 1] = kHexChars[data[i] & 0x0f];
    }
    return out;
}

bool from_hex(std::string_view hex, std::string& out)
{
    if (hex.size() % 2 != 0) return false;
    auto const nibble = [](char c) -> int {
        if (c >= '0' && c <= '9') return c - '0';
        if (c >= 'a' && c <= 'f') return c - 'a' + 10;
        if (c >= 'A' && c <= 'F') return c - 'A' + 10;
        return -1;
    };
    out.clear();
    out.reserve(hex.size() / 2);
    for (std::size_t i = 0; i < hex.size(); i += 2) {
        int const hi = nibble(hex[i]);
        int const lo = nibble(hex[i + 1]);
        if (hi < 0 || lo < 0) return false;
        out.push_back(static_cast<char>((hi << 4) | lo));
    }
    return true;
}

std::string base64_encode(std::string_view bytes)
{
    static char const* const alphabet =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    std::string out;
    out.reserve(((bytes.size() + 2) / 3) * 4);
    std::size_t i = 0;
    for (; i + 2 < bytes.size(); i += 3) {
        auto const a = static_cast<unsigned char>(bytes[i]);
        auto const b = static_cast<unsigned char>(bytes[i + 1]);
        auto const c = static_cast<unsigned char>(bytes[i + 2]);
        out.push_back(alphabet[a >> 2]);
        out.push_back(alphabet[((a & 0x03) << 4) | (b >> 4)]);
        out.push_back(alphabet[((b & 0x0f) << 2) | (c >> 6)]);
        out.push_back(alphabet[c & 0x3f]);
    }
    if (i + 1 == bytes.size()) {
        auto const a = static_cast<unsigned char>(bytes[i]);
        out.push_back(alphabet[a >> 2]);
        out.push_back(alphabet[(a & 0x03) << 4]);
        out.append("==");
    } else if (i + 2 == bytes.size()) {
        auto const a = static_cast<unsigned char>(bytes[i]);
        auto const b = static_cast<unsigned char>(bytes[i + 1]);
        out.push_back(alphabet[a >> 2]);
        out.push_back(alphabet[((a & 0x03) << 4) | (b >> 4)]);
        out.push_back(alphabet[(b & 0x0f) << 2]);
        out.push_back('=');
    }
    return out;
}

bool base64_decode(std::string_view text, std::string& out)
{
    auto const value = [](char c) -> int {
        if (c >= 'A' && c <= 'Z') return c - 'A';
        if (c >= 'a' && c <= 'z') return c - 'a' + 26;
        if (c >= '0' && c <= '9') return c - '0' + 52;
        if (c == '+' || c == '-') return 62;
        if (c == '/' || c == '_') return 63;
        return -1;
    };

    // skip whitespace, honour padding, accept both alphabets
    std::string clean;
    clean.reserve(text.size());
    for (char const c : text) {
        if (c == '\r' || c == '\n' || c == ' ' || c == '\t') continue;
        if (c == '=') break;
        clean.push_back(c);
    }
    if (clean.size() % 4 == 1) return false;

    out.clear();
    out.reserve((clean.size() / 4) * 3 + 3);

    std::uint32_t buffer = 0;
    int bits = 0;
    for (char const c : clean) {
        int const v = value(c);
        if (v < 0) return false;
        buffer = (buffer << 6) | static_cast<std::uint32_t>(v);
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            out.push_back(static_cast<char>((buffer >> bits) & 0xff));
        }
    }
    return true;
}

std::string ascii_lower(std::string s)
{
    for (char& c : s)
        if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
    return s;
}

bool starts_with(std::string_view s, std::string_view prefix)
{
    return s.size() >= prefix.size() && s.substr(0, prefix.size()) == prefix;
}

bool ends_with(std::string_view s, std::string_view suffix)
{
    return s.size() >= suffix.size() && s.substr(s.size() - suffix.size()) == suffix;
}

std::string_view trim_view(std::string_view s)
{
    auto const is_space = [](char c) {
        return c == ' ' || c == '\t' || c == '\r' || c == '\n' || c == '\f' || c == '\v';
    };
    while (!s.empty() && is_space(s.front())) s.remove_prefix(1);
    while (!s.empty() && is_space(s.back())) s.remove_suffix(1);
    return s;
}

std::string trim(std::string_view s)
{
    auto const t = trim_view(s);
    return std::string(t.data(), t.size());
}

// ---------------------------------------------------------------------------
// filesystem paths
// ---------------------------------------------------------------------------

namespace {

#if defined(_WIN32)
std::wstring wide_from_utf8(std::string const& utf8)
{
    if (utf8.empty()) return std::wstring();
    int const size = ::MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, utf8.data(),
                                           static_cast<int>(utf8.size()), nullptr, 0);
    if (size <= 0) return std::wstring();
    std::wstring out(static_cast<std::size_t>(size), L'\0');
    ::MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, utf8.data(),
                          static_cast<int>(utf8.size()), out.data(), size);
    return out;
}

std::string utf8_from_wide(std::wstring const& wide)
{
    if (wide.empty()) return std::string();
    int const size = ::WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()),
                                           nullptr, 0, nullptr, nullptr);
    if (size <= 0) return std::string();
    std::string out(static_cast<std::size_t>(size), '\0');
    ::WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()), out.data(), size,
                          nullptr, nullptr);
    return out;
}
#endif

/**
 * Offset of the first byte that keeps `text` from being valid UTF-8, or
 * std::string::npos. Overlong forms, UTF-16 surrogates and code points past
 * U+10FFFF are rejected too: the OS would accept all of them as something else
 * and the caller would never learn that its path meant nothing.
 */
std::size_t utf8_error_offset(std::string const& text)
{
    std::size_t i = 0;
    while (i < text.size()) {
        auto const lead = static_cast<unsigned char>(text[i]);
        if (lead < 0x80) {
            ++i;
            continue;
        }

        std::size_t extra = 0;
        std::uint32_t value = 0;
        std::uint32_t minimum = 0;
        if ((lead & 0xE0) == 0xC0) {
            extra = 1;
            value = lead & 0x1Fu;
            minimum = 0x80;
        } else if ((lead & 0xF0) == 0xE0) {
            extra = 2;
            value = lead & 0x0Fu;
            minimum = 0x800;
        } else if ((lead & 0xF8) == 0xF0) {
            extra = 3;
            value = lead & 0x07u;
            minimum = 0x10000;
        } else {
            return i;
        }

        if (text.size() - i <= extra) return i;
        for (std::size_t k = 1; k <= extra; ++k) {
            auto const cont = static_cast<unsigned char>(text[i + k]);
            if ((cont & 0xC0) != 0x80) return i;
            value = (value << 6) | (cont & 0x3Fu);
        }
        if (value < minimum || value > 0x10FFFF) return i;
        if (value >= 0xD800 && value <= 0xDFFF) return i;
        i += extra + 1;
    }
    return std::string::npos;
}

#if defined(_WIN32)
// Resolves "." and ".." in a backslash separated path. The first `keep`
// segments belong to the root (server and share for a UNC path) and are never
// popped: libstdc++ has no network-root model, so \\server\share has to be
// taken apart by hand.
std::wstring normalize_segments(std::wstring const& text, std::size_t keep)
{
    std::vector<std::wstring> segments;
    std::wstring current;
    for (wchar_t c : text) {
        if (c == L'\\') {
            if (!current.empty()) {
                segments.push_back(current);
                current.clear();
            }
        } else {
            current.push_back(c);
        }
    }
    if (!current.empty()) segments.push_back(current);

    std::vector<std::wstring> resolved;
    for (std::wstring const& segment : segments) {
        if (segment == L".") continue;
        if (segment == L"..") {
            if (resolved.size() > keep) resolved.pop_back();
            continue;
        }
        resolved.push_back(segment);
    }

    std::wstring out;
    for (std::wstring const& segment : resolved) {
        if (!out.empty()) out.push_back(L'\\');
        out += segment;
    }
    return out;
}
#endif

} // namespace

fs::path to_path(std::string const& utf8)
{
    if (std::size_t const bad = utf8_error_offset(utf8); bad != std::string::npos)
        throw Error(ErrorCode::InvalidArgument,
                    "path is not valid UTF-8 (byte 0x" +
                        to_hex(reinterpret_cast<std::uint8_t const*>(utf8.data()) + bad, 1) +
                        " at offset " + std::to_string(bad) + ")");
#if defined(_WIN32)
    return fs::path(wide_from_utf8(utf8));
#else
    return fs::path(utf8);
#endif
}

std::string to_utf8(fs::path const& path)
{
#if defined(_WIN32)
    return utf8_from_wide(path.native());
#else
    return path.string();
#endif
}

fs::path native(fs::path const& path)
{
#if defined(_WIN32)
    if (path.empty()) return path;

    // One separator spelling throughout: the checks below key off backslashes,
    // and a caller may well have built the path with forward slashes.
    std::wstring text = path.native();
    for (wchar_t& c : text)
        if (c == L'/') c = L'\\';

    bool const prefixed = text.size() >= 4 && text[0] == L'\\' && text[1] == L'\\' &&
                          (text[2] == L'?' || text[2] == L'.') && text[3] == L'\\';
    if (!prefixed) {
        // The prefix turns off Win32's own normalization, so `..` has to be
        // gone before it is added -- otherwise it names a literal directory.
        // libstdc++ has no network-root model: it reads \\server\share as a
        // root-directory relative path and lexically_normal() eats one of the
        // leading backslashes, so those are resolved here instead.
        if (text.size() >= 2 && text[0] == L'\\' && text[1] == L'\\') {
            text = L"\\\\" + normalize_segments(text.substr(2), 2);
        } else {
            std::error_code ec;
            fs::path const absolute = path.is_absolute() ? path : fs::absolute(path, ec);
            text = (ec ? path : absolute).lexically_normal().native();
        }
    }

    if (prefixed) return fs::path(text);
    if (text.size() >= 2 && text[0] == L'\\' && text[1] == L'\\')
        return fs::path(L"\\\\?\\UNC\\" + text.substr(2));
    return fs::path(L"\\\\?\\" + text);
#else
    return path;
#endif
}

std::string native_string(fs::path const& path) { return to_utf8(native(path)); }

std::string describe(std::error_code const& ec)
{
#if defined(_WIN32)
    // A Win32 code reaches ec.message() through strerror(), which returns bytes
    // in the ANSI code page; a C# or Java caller then renders mojibake. Ask
    // Windows for UTF-16 and convert that instead. The generic category holds
    // ASCII text already, so leave it alone.
    if (ec.category() != std::generic_category()) {
        wchar_t* buffer = nullptr;
        DWORD const length = ::FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS |
                FORMAT_MESSAGE_ALLOCATE_BUFFER,
            nullptr, static_cast<DWORD>(ec.value()), MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT),
            reinterpret_cast<wchar_t*>(&buffer), 0, nullptr);
        if (length != 0 && buffer != nullptr) {
            std::wstring text(buffer, length);
            ::LocalFree(buffer);
            while (!text.empty() &&
                   (text.back() == L'\r' || text.back() == L'\n' || text.back() == L' '))
                text.pop_back();
            if (!text.empty()) return utf8_from_wide(text);
        }
        return "win32 error " + std::to_string(ec.value());
    }
#endif
    return ec.message();
}

bool remove_file(std::string const& path)
{
#if defined(_WIN32)
    // The narrow CRT API would re-encode the UTF-8 name as ANSI; the wide one
    // takes the name as it is.
    return ::_wremove(native(to_path(path)).c_str()) == 0;
#else
    return std::remove(native_string(to_path(path)).c_str()) == 0;
#endif
}

std::FILE* open_binary_for_write(std::string const& path)
{
#if defined(_WIN32)
    return ::_wfopen(native(to_path(path)).c_str(), L"wb");
#else
    return std::fopen(native_string(to_path(path)).c_str(), "wb");
#endif
}

bool is_no_space_error(std::error_code const& ec) noexcept
{
    if (ec == std::errc::no_space_on_device || ec.value() == ENOSPC) return true;
#if defined(_WIN32)
    if (ec.value() == ERROR_DISK_FULL || ec.value() == ERROR_HANDLE_DISK_FULL) return true;
#endif
    return false;
}

std::string read_file(std::string const& path)
{
    std::ifstream in(native(to_path(path)), std::ios::binary);
    if (!in) throw Error(ErrorCode::StorageFailure, "cannot open for reading: " + path);
    std::string out;
    in.seekg(0, std::ios::end);
    auto const size = in.tellg();
    if (size > 0) out.reserve(static_cast<std::size_t>(size));
    in.seekg(0, std::ios::beg);
    out.assign(std::istreambuf_iterator<char>(in), std::istreambuf_iterator<char>());
    if (in.bad()) throw Error(ErrorCode::StorageFailure, "read failed: " + path);
    return out;
}

void make_directories(std::string const& path)
{
    if (path.empty()) return;
    std::error_code ec;
    fs::path const target = native(to_path(path));
    fs::create_directories(target, ec);
    if (ec && !fs::is_directory(target))
        throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot create directory " + path + ": " + describe(ec));
}

void sync_file(std::string const& path)
{
#if defined(_WIN32)
    HANDLE handle = CreateFileW(native(to_path(path)).c_str(), GENERIC_WRITE,
                                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr,
                                OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (handle == INVALID_HANDLE_VALUE) {
        std::error_code const ec(static_cast<int>(GetLastError()), std::system_category());
        throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot open " + path + " to flush: " + ec.message());
    }
    BOOL const synced = FlushFileBuffers(handle);
    DWORD const error = synced ? 0 : GetLastError();
    CloseHandle(handle);
    if (!synced) {
        std::error_code const ec(static_cast<int>(error), std::system_category());
        throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot flush " + path + " to disk: " + ec.message());
    }
#else
    int const fd = ::open(native(to_path(path)).c_str(), O_RDONLY);
    if (fd < 0) {
        std::error_code const ec(errno, std::generic_category());
        throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot open " + path + " to flush: " + ec.message());
    }
    int const synced = ::fsync(fd);
    int const error = errno;
    ::close(fd);
    if (synced != 0) {
        std::error_code const ec(error, std::generic_category());
        throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                    "cannot flush " + path + " to disk: " + ec.message());
    }
#endif
}

void sync_parent_directory(std::string const& path)
{
#if !defined(_WIN32)
    auto const dir = parent_path(path);
    if (dir.empty()) return;
    int const fd = ::open(native(to_path(dir)).c_str(), O_RDONLY | O_DIRECTORY);
    if (fd < 0) return;
    (void)::fsync(fd);
    ::close(fd);
#else
    (void)path;
#endif
}

void write_file_atomic(std::string const& path, std::string_view bytes)
{
    auto const dir = parent_path(path);
    if (!dir.empty()) make_directories(dir);

    // a per-call suffix keeps concurrent writers from colliding
    static std::atomic<unsigned> counter{0};
    std::string const tmp = path + ".tmp" + std::to_string(counter.fetch_add(1));

    {
        errno = 0;
        std::ofstream out(native(to_path(tmp)), std::ios::binary | std::ios::trunc);
        if (!out) {
            std::error_code const ec(errno != 0 ? errno : EIO, std::generic_category());
            throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                        "cannot open for writing: " + tmp);
        }
        errno = 0;
        out.write(bytes.data(), static_cast<std::streamsize>(bytes.size()));
        out.flush();
        if (!out) {
            std::error_code const ec(errno != 0 ? errno : EIO, std::generic_category());
            std::error_code ignored;
            fs::remove(native(to_path(tmp)), ignored);
            throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                        "write failed: " + tmp);
        }
    }

    try {
        sync_file(tmp);
    }
    catch (...) {
        std::error_code ignored;
        fs::remove(native(to_path(tmp)), ignored);
        throw;
    }

    std::error_code ec;
    fs::rename(native(to_path(tmp)), native(to_path(path)), ec);
    if (ec) {
        // Windows refuses to replace an existing file with rename(); fall back
        // to remove-then-rename, which is fine because the destination is
        // always something we own.
        std::error_code ignored;
        fs::remove(native(to_path(path)), ignored);
        fs::rename(native(to_path(tmp)), native(to_path(path)), ec);
        if (ec) {
            fs::remove(native(to_path(tmp)), ignored);
            throw Error(is_no_space_error(ec) ? ErrorCode::DiskFull : ErrorCode::StorageFailure,
                        "cannot replace " + path + ": " + describe(ec));
        }
    }
    sync_parent_directory(path);
}

void require_free_space(std::string const& path, std::int64_t needed)
{
    if (needed <= 0) return;

    // Keep a reserve for files this API does not account for (the manifest
    // cache, SQLite, logs) and a 10% allowance for piece overhead and
    // simultaneous small writes.
    constexpr std::int64_t kReserve = 512LL * 1024 * 1024;
    constexpr std::int64_t kMax = std::numeric_limits<std::int64_t>::max();
    auto const required = needed > (kMax - kReserve) / 11 * 10
                              ? kMax
                              : needed + needed / 10 + kReserve;

    std::string const probe = path_exists(path) ? path : parent_path(path);
    if (probe.empty()) return;
    std::error_code ec;
    // std::filesystem::space() rejects the \\?\ prefix on Windows, so pass
    // the ordinary absolute path here instead of native().
    auto const info = fs::space(to_path(probe), ec);
    if (ec) return;
    if (info.available < static_cast<std::uintmax_t>(required)) {
        throw Error(ErrorCode::DiskFull,
                    "not enough free disk space for " + path + ": need " +
                        std::to_string(required) + " bytes, " +
                        std::to_string(static_cast<std::uintmax_t>(info.available)) +
                        " available");
    }
}

bool path_exists(std::string const& path)
{
    std::error_code ec;
    return fs::exists(native(to_path(path)), ec);
}

bool is_directory(std::string const& path)
{
    std::error_code ec;
    return fs::is_directory(native(to_path(path)), ec);
}

bool is_regular_file(std::string const& path)
{
    std::error_code ec;
    return fs::is_regular_file(native(to_path(path)), ec);
}

std::int64_t file_size(std::string const& path)
{
    std::error_code ec;
    auto const size = fs::file_size(native(to_path(path)), ec);
    if (ec) return -1;
    return static_cast<std::int64_t>(size);
}

std::int64_t file_age_seconds(std::string const& path)
{
    // `file_time_type`'s epoch is unspecified, so age is measured against the
    // filesystem clock's own "now" instead of pretending it is Unix time.
    std::error_code ec;
    auto const written = fs::last_write_time(fs::path(path), ec);
    if (ec) return -1;
    auto const age = fs::file_time_type::clock::now() - written;
    return static_cast<std::int64_t>(
        std::chrono::duration_cast<std::chrono::seconds>(age).count());
}

std::int64_t file_mtime_ticks(std::string const& path)
{
    std::error_code ec;
    auto const written = fs::last_write_time(native(to_path(path)), ec);
    if (ec) return -1;
    return static_cast<std::int64_t>(written.time_since_epoch().count());
}

std::vector<std::string> list_directory(std::string const& path)
{
    std::vector<std::string> out;
    fs::path const root = to_path(path);
#if defined(_WIN32)
    // Enumerate through Win32 rather than std::filesystem: libstdc++ misreads
    // a \\?\ path here -- for a 285 character directory it listed 13 entries
    // from somewhere else entirely. Rebuild each name from the caller's
    // spelling of the root, because a \\?\ name is not something to hand back
    // to callers that will paste it into a UI or a torrent.
    std::wstring pattern = native(root).native();
    if (!pattern.empty() && pattern.back() != L'\\') pattern.push_back(L'\\');
    pattern.push_back(L'*');
    WIN32_FIND_DATAW data;
    HANDLE handle = ::FindFirstFileW(pattern.c_str(), &data);
    if (handle == INVALID_HANDLE_VALUE) return out; // missing or unreadable: nothing to list
    do {
        if (std::wcscmp(data.cFileName, L".") == 0 || std::wcscmp(data.cFileName, L"..") == 0)
            continue;
        out.push_back(to_utf8(root / fs::path(data.cFileName)));
    } while (::FindNextFileW(handle, &data));
    ::FindClose(handle);
#else
    std::error_code ec;
    for (auto const& entry : fs::directory_iterator(root, ec)) {
        if (ec) break;
        out.push_back(to_utf8(root / entry.path().filename()));
    }
#endif
    return out;
}

std::string join_path(std::string const& a, std::string const& b)
{
    if (a.empty()) return b;
    if (b.empty()) return a;
    return to_utf8(to_path(a) / to_path(b));
}

std::string join_under(std::string const& root, std::string const& relative)
{
    if (root.empty()) return relative;
    if (relative.empty()) return root;

    fs::path const rel = to_path(relative);
    // An absolute path or a drive-relative one would replace the root instead
    // of extending it, which is the whole attack this guards against.
    if (rel.is_absolute() || rel.has_root_name() || rel.has_root_directory())
        throw Error(ErrorCode::InvalidArgument,
                    "expected a path relative to " + root + ", got " + relative);

    fs::path const base = to_path(root).lexically_normal();
    fs::path const normal = rel.lexically_normal();
    fs::path const full = (base / normal).lexically_normal();

    // Compare component by component: a textual prefix test would accept
    // `seed_dir_evil` as living under `seed_dir`, and `..` has already been
    // folded away by lexically_normal().
    auto base_it = base.begin();
    auto full_it = full.begin();
    for (; base_it != base.end(); ++base_it, ++full_it)
        if (full_it == full.end() || *full_it != *base_it)
            throw Error(ErrorCode::InvalidArgument, relative + " escapes " + root);
    // The caller sees a path in the same shape join_path() would have produced,
    // so logging and comparison with a URL tail keep working: the relative part
    // keeps '/' separators rather than taking the platform's from to_utf8().
    std::string tail;
    for (auto const& part : normal)
    {
        if (!tail.empty()) tail.push_back('/');
        tail += to_utf8(part);
    }
    return tail.empty() ? root : join_path(root, tail);
}

std::string parent_path(std::string const& path)
{
    auto const p = to_path(path).parent_path();
    return p.empty() ? std::string() : to_utf8(p);
}

std::string file_name(std::string const& path)
{
    auto const p = to_path(path).filename();
    return p.empty() ? std::string() : to_utf8(p);
}

std::string to_posix_path(std::string path)
{
    while (path.size() >= 2 && path[0] == '.' && (path[1] == '/' || path[1] == '\\'))
        path.erase(0, 2);
    std::replace(path.begin(), path.end(), '\\', '/');
    while (!path.empty() && path.front() == '/') path.erase(0, 1);
    return path;
}

std::string to_generic_path(std::string const& path)
{
    if (path.empty()) return path;
    // `generic_string()` converts the platform separators to '/' and keeps the
    // root, which is what a save path or a rename target has to carry.
    return fs::path(path).generic_string();
}

std::int64_t now_seconds()
{
    using namespace std::chrono;
    return duration_cast<seconds>(system_clock::now().time_since_epoch()).count();
}

// ---------------------------------------------------------------------------
// SHA-256
// ---------------------------------------------------------------------------

std::string sha256(std::string_view bytes)
{
    unsigned char digest[SHA256_DIGEST_LENGTH];
    unsigned int length = 0;
    if (EVP_Digest(bytes.data(), bytes.size(), digest, &length, EVP_sha256(), nullptr) != 1)
        throw Error(ErrorCode::InternalError, "SHA-256 computation failed");
    return std::string(reinterpret_cast<char const*>(digest), length);
}

// ---------------------------------------------------------------------------
// SHA-1
//
// Only the extra-metadata verification uses SHA-1 (Mojang and BMCLAPI both
// publish SHA-1 for every file they describe), so it lives here beside SHA-256
// rather than growing a second hashing translation unit.
// ---------------------------------------------------------------------------

std::string sha1(std::string_view bytes)
{
    unsigned char digest[EVP_MAX_MD_SIZE];
    unsigned int length = 0;
    if (EVP_Digest(bytes.data(), bytes.size(), digest, &length, EVP_sha1(), nullptr) != 1)
        throw Error(ErrorCode::InternalError, "SHA-1 computation failed");
    return to_hex(digest, length);
}

bool is_hex_sha1(std::string_view text)
{
    if (text.size() != 40) return false;
    for (char const c : text) {
        if (!std::isxdigit(static_cast<unsigned char>(c))) return false;
        if (std::isupper(static_cast<unsigned char>(c))) return false;
    }
    return true;
}

bool is_hex_sha256(std::string_view text)
{
    if (text.size() != 64) return false;
    for (char const c : text) {
        if (!std::isxdigit(static_cast<unsigned char>(c))) return false;
        if (std::isupper(static_cast<unsigned char>(c))) return false;
    }
    return true;
}

std::string sha1_file(std::string const& path)
{
    std::ifstream in(path, std::ios::binary);
    if (!in) return {};
    std::unique_ptr<EVP_MD_CTX, void (*)(EVP_MD_CTX*)> ctx(EVP_MD_CTX_new(), &EVP_MD_CTX_free);
    if (!ctx || EVP_DigestInit_ex(ctx.get(), EVP_sha1(), nullptr) != 1) return {};
    std::array<char, 64 * 1024> buffer{};
    while (in) {
        in.read(buffer.data(), static_cast<std::streamsize>(buffer.size()));
        std::streamsize const got = in.gcount();
        if (got > 0 && EVP_DigestUpdate(ctx.get(), buffer.data(), static_cast<std::size_t>(got)) != 1)
            return {};
    }
    if (in.bad()) return {};
    unsigned char digest[EVP_MAX_MD_SIZE];
    unsigned int length = 0;
    if (EVP_DigestFinal_ex(ctx.get(), digest, &length) != 1) return {};
    return to_hex(digest, length);
}

struct Sha256Stream::Impl {
    EVP_MD_CTX* ctx = nullptr;
    Impl()
    {
        ctx = EVP_MD_CTX_new();
        if (ctx == nullptr || EVP_DigestInit_ex(ctx, EVP_sha256(), nullptr) != 1) {
            if (ctx) EVP_MD_CTX_free(ctx);
            ctx = nullptr;
            throw Error(ErrorCode::InternalError, "cannot initialise SHA-256");
        }
    }
    ~Impl()
    {
        if (ctx) EVP_MD_CTX_free(ctx);
    }
};

Sha256Stream::Sha256Stream() : m_impl(new Impl) {}

Sha256Stream::~Sha256Stream() = default;

void Sha256Stream::update(void const* data, std::size_t size)
{
    if (size == 0) return;
    if (EVP_DigestUpdate(m_impl->ctx, data, size) != 1)
        throw Error(ErrorCode::InternalError, "SHA-256 update failed");
}

std::string Sha256Stream::final()
{
    unsigned char digest[SHA256_DIGEST_LENGTH];
    unsigned int length = 0;
    if (EVP_DigestFinal_ex(m_impl->ctx, digest, &length) != 1)
        throw Error(ErrorCode::InternalError, "SHA-256 finalisation failed");
    return std::string(reinterpret_cast<char const*>(digest), length);
}

} // namespace detail
} // namespace nodestone
