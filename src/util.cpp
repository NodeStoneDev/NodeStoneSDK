/*
 * Nodestone Client SDK — utility implementation.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include <openssl/evp.h>
#include <openssl/sha.h>

#include <algorithm>
#include <atomic>
#include <cctype>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <array>
#include <memory>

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
    case ErrorCode::MetadataUnavailable: return "MetadataUnavailable";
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

std::string read_file(std::string const& path)
{
    std::ifstream in(path, std::ios::binary);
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
    fs::create_directories(fs::path(path), ec);
    if (ec && !fs::is_directory(fs::path(path)))
        throw Error(ErrorCode::StorageFailure,
                    "cannot create directory " + path + ": " + ec.message());
}

void write_file_atomic(std::string const& path, std::string_view bytes)
{
    auto const dir = parent_path(path);
    if (!dir.empty()) make_directories(dir);

    // a per-call suffix keeps concurrent writers from colliding
    static std::atomic<unsigned> counter{0};
    std::string const tmp = path + ".tmp" + std::to_string(counter.fetch_add(1));

    {
        std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
        if (!out) throw Error(ErrorCode::StorageFailure, "cannot open for writing: " + tmp);
        out.write(bytes.data(), static_cast<std::streamsize>(bytes.size()));
        out.flush();
        if (!out) {
            std::error_code ignored;
            fs::remove(fs::path(tmp), ignored);
            throw Error(ErrorCode::StorageFailure, "write failed: " + tmp);
        }
    }

    std::error_code ec;
    fs::rename(fs::path(tmp), fs::path(path), ec);
    if (ec) {
        // Windows refuses to replace an existing file with rename(); fall back
        // to remove-then-rename, which is fine because the destination is
        // always something we own.
        std::error_code ignored;
        fs::remove(fs::path(path), ignored);
        fs::rename(fs::path(tmp), fs::path(path), ec);
        if (ec) {
            fs::remove(fs::path(tmp), ignored);
            throw Error(ErrorCode::StorageFailure,
                        "cannot replace " + path + ": " + ec.message());
        }
    }
}

bool path_exists(std::string const& path)
{
    std::error_code ec;
    return fs::exists(fs::path(path), ec);
}

bool is_directory(std::string const& path)
{
    std::error_code ec;
    return fs::is_directory(fs::path(path), ec);
}

std::int64_t file_size(std::string const& path)
{
    std::error_code ec;
    auto const size = fs::file_size(fs::path(path), ec);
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

std::vector<std::string> list_directory(std::string const& path)
{
    std::vector<std::string> out;
    std::error_code ec;
    for (auto const& entry : fs::directory_iterator(fs::path(path), ec)) {
        if (ec) break;
        out.push_back(entry.path().string());
    }
    return out;
}

std::string join_path(std::string const& a, std::string const& b)
{
    if (a.empty()) return b;
    if (b.empty()) return a;
    return (fs::path(a) / fs::path(b)).string();
}

std::string parent_path(std::string const& path)
{
    auto const p = fs::path(path).parent_path();
    return p.empty() ? std::string() : p.string();
}

std::string file_name(std::string const& path)
{
    auto const p = fs::path(path).filename();
    return p.empty() ? std::string() : p.string();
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
