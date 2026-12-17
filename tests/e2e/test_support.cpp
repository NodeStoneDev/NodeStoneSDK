/*
 * Nodestone Client SDK — support code for the end-to-end test.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "test_support.h"

#include <openssl/evp.h>
#include <openssl/rand.h>
#include <zlib.h>

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>

#ifdef _WIN32
#  include <winsock2.h>
#  include <ws2tcpip.h>
#  include <windows.h>
#  define NS_SOCK SOCKET
#  define NS_INVALID INVALID_SOCKET
#  define NS_CLOSE closesocket
#  define NS_SHUT_BOTH SD_BOTH
#else
#  include <arpa/inet.h>
#  include <netdb.h>
#  include <netinet/in.h>
#  include <sys/socket.h>
#  include <sys/time.h>
#  include <unistd.h>
#  define NS_SOCK int
#  define NS_INVALID (-1)
#  define NS_CLOSE ::close
#  define NS_SHUT_BOTH SHUT_RDWR
#endif

namespace nodestone_test {
namespace {

void throw_system_error(char const* what)
{
    throw std::runtime_error(std::string(what));
}

#ifdef _WIN32
/** Windows needs Winsock started exactly once per process. */
void ensure_winsock()
{
    static std::once_flag once;
    std::call_once(once, [] {
        WSADATA data;
        if (WSAStartup(MAKEWORD(2, 2), &data) != 0)
            throw std::runtime_error("WSAStartup failed");
    });
}
#endif

/** Base64 with the standard alphabet; minisign uses it for keys and signatures. */
char const kBase64Chars[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

std::string base64_raw(std::string const& bytes)
{
    std::string out;
    out.reserve(((bytes.size() + 2) / 3) * 4);
    std::size_t i = 0;
    auto const* data = reinterpret_cast<unsigned char const*>(bytes.data());

    while (i + 2 < bytes.size())
    {
        unsigned const v = (unsigned(data[i]) << 16) | (unsigned(data[i + 1]) << 8)
            | unsigned(data[i + 2]);
        out += kBase64Chars[(v >> 18) & 0x3F];
        out += kBase64Chars[(v >> 12) & 0x3F];
        out += kBase64Chars[(v >> 6) & 0x3F];
        out += kBase64Chars[v & 0x3F];
        i += 3;
    }

    std::size_t const rest = bytes.size() - i;
    if (rest == 1)
    {
        unsigned const v = unsigned(data[i]) << 16;
        out += kBase64Chars[(v >> 18) & 0x3F];
        out += kBase64Chars[(v >> 12) & 0x3F];
        out += "==";
    }
    else if (rest == 2)
    {
        unsigned const v = (unsigned(data[i]) << 16) | (unsigned(data[i + 1]) << 8);
        out += kBase64Chars[(v >> 18) & 0x3F];
        out += kBase64Chars[(v >> 12) & 0x3F];
        out += kBase64Chars[(v >> 6) & 0x3F];
        out += '=';
    }
    return out;
}

/** Ed25519 sign over a raw 32-byte secret key. Returns 64 raw bytes. */
std::string ed25519_sign(std::string const& message, std::string const& private_key)
{
    EVP_PKEY* key = EVP_PKEY_new_raw_private_key(
        EVP_PKEY_ED25519, nullptr,
        reinterpret_cast<unsigned char const*>(private_key.data()), private_key.size());
    if (key == nullptr) throw_system_error("EVP_PKEY_new_raw_private_key failed");

    EVP_MD_CTX* ctx = EVP_MD_CTX_new();
    std::string signature(64, '\0');
    std::size_t signature_size = signature.size();
    bool ok = ctx != nullptr
        && EVP_DigestSignInit(ctx, nullptr, nullptr, nullptr, key) == 1
        && EVP_DigestSign(ctx, reinterpret_cast<unsigned char*>(&signature[0]),
                          &signature_size,
                          reinterpret_cast<unsigned char const*>(message.data()),
                          message.size())
            == 1;

    if (ctx) EVP_MD_CTX_free(ctx);
    EVP_PKEY_free(key);
    if (!ok || signature_size != 64) throw_system_error("Ed25519 signing failed");
    return signature;
}

/** BLAKE2b-512, which is what minisign's default "ED" algorithm pre-hashes with. */
std::string blake2b512(std::string const& bytes)
{
    std::string digest(64, '\0');
    unsigned int length = 0;

    EVP_MD_CTX* ctx = EVP_MD_CTX_new();
    bool ok = ctx != nullptr
        && EVP_DigestInit_ex(ctx, EVP_blake2b512(), nullptr) == 1
        && EVP_DigestUpdate(ctx, bytes.data(), bytes.size()) == 1
        && EVP_DigestFinal_ex(ctx, reinterpret_cast<unsigned char*>(&digest[0]), &length)
            == 1;

    if (ctx) EVP_MD_CTX_free(ctx);
    if (!ok || length != 64) throw_system_error("BLAKE2b-512 failed");
    return digest;
}

namespace {

/**
 * The path in the form this file's own reads need.
 *
 * The helpers below have to be able to look at what the SDK wrote, including
 * a path longer than MAX_PATH; Win32 only reaches those with the \\?\ prefix,
 * and nothing here can borrow the SDK's helper for it without making the test
 * agree with the code under test by construction. Only absolute paths long
 * enough to need it are rewritten, so every other case is untouched.
 */
std::filesystem::path readable_path(std::string const& utf8)
{
    // Every caller passes UTF-8 bytes. `path(const char*)` reads the system
    // ANSI code page on Windows instead (libc++ does), which turns a Chinese
    // name into mojibake before the prefix rewrite below even sees it.
    std::filesystem::path path = std::filesystem::u8path(utf8);
#if defined(_WIN32)
    std::wstring text = path.native();
    bool const prefixed = text.size() >= 4 && text[0] == L'\\' && text[1] == L'\\' &&
                          (text[2] == L'?' || text[2] == L'.') && text[3] == L'\\';
    if (!prefixed && text.size() > 240)
    {
        for (wchar_t& c : text)
            if (c == L'/') c = L'\\';
        if (text.size() >= 2 && text[0] == L'\\' && text[1] == L'\\')
            return std::filesystem::path(L"\\\\?\\UNC\\" + text.substr(2));
        return std::filesystem::path(L"\\\\?\\" + text);
    }
#endif
    return path;
}

} // namespace

std::string read_whole_file(std::string const& path)
{
    // Through fs::path: the narrow fstream constructor reads the bytes in the
    // ANSI code page, and the cases under test create paths that are not
    // representable there. This helper has to be able to name them.
    std::ifstream in(readable_path(path), std::ios::binary);
    if (!in) throw std::runtime_error("cannot open " + path);
    std::ostringstream buffer;
    buffer << in.rdbuf();
    return buffer.str();
}

/** Splits `Range: bytes=a-b` into [first, last], or [0,-1] when absent. */
void parse_range_header(std::string const& request, long long& first, long long& last)
{
    first = 0;
    last = -1;

    std::string lower(request);
    std::transform(lower.begin(), lower.end(), lower.begin(), [](unsigned char c) {
        return static_cast<char>(std::tolower(c));
    });

    std::size_t const at = lower.find("range:");
    if (at == std::string::npos) return;

    std::size_t eq = request.find('=', at);
    if (eq == std::string::npos) return;
    ++eq;

    std::size_t const dash = request.find('-', eq);
    if (dash == std::string::npos) return;

    try
    {
        first = std::stoll(request.substr(eq, dash - eq));
    }
    catch (...)
    {
        first = 0;
        return;
    }

    std::size_t const end = request.find_first_of("\r\n", dash + 1);
    std::string const tail = request.substr(dash + 1, end == std::string::npos
            ? std::string::npos
            : end - dash - 1);
    if (!tail.empty())
    {
        try
        {
            last = std::stoll(tail);
        }
        catch (...)
        {
            last = -1;
        }
    }
}

std::string ascii_lower(std::string value)
{
    std::transform(value.begin(), value.end(), value.begin(), [](unsigned char c) {
        return static_cast<char>(std::tolower(c));
    });
    return value;
}

std::string trim(std::string const& value)
{
    std::size_t const first = value.find_first_not_of(" \t");
    if (first == std::string::npos) return {};
    std::size_t const last = value.find_last_not_of(" \t");
    return value.substr(first, last - first + 1);
}

/** Value of a request header, trimmed, or "" when absent. */
std::string header_value(std::string const& request, std::string const& name)
{
    std::string const needle = ascii_lower(name) + ":";
    std::size_t at = 0;
    while (at < request.size())
    {
        std::size_t const eol = request.find("\r\n", at);
        std::string const line =
            request.substr(at, eol == std::string::npos ? std::string::npos : eol - at);
        // The request line and the blank line both simply fail this test.
        if (line.size() > needle.size() && ascii_lower(line.substr(0, needle.size())) == needle)
            return trim(line.substr(needle.size()));
        if (eol == std::string::npos) break;
        at = eol + 2;
    }
    return {};
}

/**
 * True when `value` offers gzip with a quality above zero.
 *
 * Deliberately as literal as a real server: `gzip`, `GZIP`, `gzip;q=0.5` and
 * `deflate, gzip` all count; `gzip;q=0` and `identity` do not.
 */
bool accepts_gzip(std::string const& value)
{
    std::string const lowered = ascii_lower(value);
    std::size_t at = 0;
    while (at <= lowered.size())
    {
        std::size_t const comma = lowered.find(',', at);
        std::string const element =
            lowered.substr(at, comma == std::string::npos ? std::string::npos : comma - at);
        at = comma == std::string::npos ? lowered.size() + 1 : comma + 1;

        std::size_t const semi = element.find(';');
        std::string const name = trim(element.substr(0, semi));
        if (name != "gzip" && name != "x-gzip") continue;
        if (semi == std::string::npos) return true;

        // `;q=` may be absent on a gzip element that also carries other
        // parameters (rare, but legal); only an explicit zero refuses.
        std::string const params = element.substr(semi);
        std::size_t const q = params.find("q=");
        if (q == std::string::npos) return true;
        std::string const number = trim(params.substr(q + 2));
        try
        {
            if (std::stod(number) > 0.0) return true;
        }
        catch (...)
        {
            return true; // unparseable quality: treat as offered, the SDK decides
        }
    }
    return false;
}

/** gzip (RFC 1952) of `body`. */
std::string gzip_compress(std::string const& body)
{
    z_stream stream{};
    if (deflateInit2(&stream, Z_BEST_COMPRESSION, Z_DEFLATED, 15 + 16, 8, Z_DEFAULT_STRATEGY)
        != Z_OK)
        throw std::runtime_error("deflateInit2 failed");

    std::string out;
    char chunk[16 * 1024];
    stream.next_in = reinterpret_cast<Bytef*>(const_cast<char*>(body.data()));
    stream.avail_in = static_cast<uInt>(body.size());

    for (;;)
    {
        stream.next_out = reinterpret_cast<Bytef*>(chunk);
        stream.avail_out = static_cast<uInt>(sizeof chunk);
        int const rc = deflate(&stream, Z_FINISH);
        out.append(chunk, sizeof chunk - stream.avail_out);
        if (rc == Z_STREAM_END) break;
        if (rc != Z_OK)
        {
            deflateEnd(&stream);
            throw std::runtime_error("deflate failed");
        }
    }
    deflateEnd(&stream);
    return out;
}

/** Percent-decodes a request target, rejecting anything that escapes the root. */
bool decode_target(std::string const& target, std::string& relative)
{
    relative.clear();
    std::size_t const query = target.find('?');
    std::string const path = target.substr(0, query == std::string::npos ? target.size()
                                                                        : query);

    for (std::size_t i = 0; i < path.size(); ++i)
    {
        char const c = path[i];
        if (c == '%' && i + 2 < path.size())
        {
            auto hex = [](char h) -> int {
                if (h >= '0' && h <= '9') return h - '0';
                if (h >= 'a' && h <= 'f') return h - 'a' + 10;
                if (h >= 'A' && h <= 'F') return h - 'A' + 10;
                return -1;
            };
            int const hi = hex(path[i + 1]);
            int const lo = hex(path[i + 2]);
            if (hi < 0 || lo < 0) return false;
            relative += static_cast<char>((hi << 4) | lo);
            i += 2;
        }
        else
        {
            relative += c;
        }
    }

    // The server only ever serves files below `root`, so a traversal attempt is
    // a 404 rather than a chance to read the host filesystem.
    if (relative.find("..") != std::string::npos) return false;
    while (!relative.empty() && relative.front() == '/') relative.erase(relative.begin());
    return true;
}

std::string http_date()
{
    return "Sat, 01 Jan 2000 00:00:00 GMT";
}

/** Splits a request target into its path and its query, either may be empty. */
void split_target(std::string const& target, std::string& path, std::string& query)
{
    std::size_t const at = target.find('?');
    path = target.substr(0, at == std::string::npos ? target.size() : at);
    query = at == std::string::npos ? std::string() : target.substr(at + 1);
}

/**
 * Percent-decodes one query value, byte for byte.
 *
 * `+` is left alone: it only means a space in form encoding, and libtorrent
 * percent-encodes every byte outside the unreserved set, so a raw `+` in an
 * `info_hash` is a literal 0x2B (which can, and in a 20-byte hash regularly
 * does, occur).
 */
std::string percent_decode(std::string const& text)
{
    auto hex = [](char h) -> int {
        if (h >= '0' && h <= '9') return h - '0';
        if (h >= 'a' && h <= 'f') return h - 'a' + 10;
        if (h >= 'A' && h <= 'F') return h - 'A' + 10;
        return -1;
    };

    std::string out;
    out.reserve(text.size());
    for (std::size_t i = 0; i < text.size(); ++i)
    {
        if (text[i] == '%' && i + 2 < text.size())
        {
            int const hi = hex(text[i + 1]);
            int const lo = hex(text[i + 2]);
            if (hi >= 0 && lo >= 0)
            {
                out += static_cast<char>((hi << 4) | lo);
                i += 2;
                continue;
            }
        }
        out += text[i];
    }
    return out;
}

/** Looks one parameter up in an already-split query string. */
bool query_value(std::string const& query, std::string const& name, std::string& value)
{
    std::size_t at = 0;
    while (at < query.size())
    {
        std::size_t const amp = query.find('&', at);
        std::string const pair =
            query.substr(at, amp == std::string::npos ? std::string::npos : amp - at);
        std::size_t const eq = pair.find('=');
        if (eq != std::string::npos && pair.compare(0, eq, name) == 0)
        {
            value = percent_decode(pair.substr(eq + 1));
            return true;
        }
        if (amp == std::string::npos) break;
        at = amp + 1;
    }
    return false;
}

std::string lowercase_hex(std::string const& raw)
{
    static char const digits[] = "0123456789abcdef";
    std::string out;
    out.reserve(raw.size() * 2);
    for (unsigned char const c : raw)
    {
        out += digits[(c >> 4) & 0x0F];
        out += digits[c & 0x0F];
    }
    return out;
}

} // namespace

// ---------------------------------------------------------------------------
// HttpServer
// ---------------------------------------------------------------------------

HttpServer::HttpServer() = default;

HttpServer::~HttpServer()
{
    try
    {
        stop();
    }
    catch (...)
    {
    }
}

void HttpServer::start(std::string root)
{
#ifdef _WIN32
    ensure_winsock();
#endif

    m_root = std::move(root);

    NS_SOCK listener = ::socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (listener == NS_INVALID) throw_system_error("socket() failed");

    int yes = 1;
    setsockopt(listener, SOL_SOCKET, SO_REUSEADDR,
               reinterpret_cast<char const*>(&yes), sizeof(yes));

    sockaddr_in address{};
    address.sin_family = AF_INET;
    // Bind to the wildcard on loopback: the test distinguishes file-tree origin
    // hosts by address (127.0.0.1 vs 127.0.0.2), and on every platform the
    // whole 127.0.0.0/8 block is loopback, so both must reach this listener.
    address.sin_addr.s_addr = htonl(INADDR_ANY);
    address.sin_port = 0; // ephemeral

    if (::bind(listener, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("bind() failed");
    }
    if (::listen(listener, 16) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("listen() failed");
    }

    sockaddr_in bound{};
#ifdef _WIN32
    int length = sizeof(bound);
#else
    socklen_t length = sizeof(bound);
#endif
    if (getsockname(listener, reinterpret_cast<sockaddr*>(&bound), &length) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("getsockname() failed");
    }

    m_port = ntohs(bound.sin_port);
    m_listener = static_cast<std::uintptr_t>(listener);
    m_stopping = false;

    m_thread = std::thread([this] { accept_loop(); });
}

void HttpServer::stop()
{
    if (m_listener == static_cast<std::uintptr_t>(-1))
    {
        if (m_thread.joinable()) m_thread.join();
        return;
    }

    // The accept loop polls with a 100 ms select() timeout, so it notices
    // m_stopping on its own. Join first, then close the socket from this thread
    // only, so no other thread is ever touching it.
    m_stopping = true;
    if (m_thread.joinable()) m_thread.join();

    NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
    m_listener = static_cast<std::uintptr_t>(-1);
    NS_CLOSE(listener);
}

std::string HttpServer::base() const
{
    return "http://127.0.0.1:" + std::to_string(m_port);
}

void HttpServer::accept_loop()
{
    for (;;)
    {
        if (m_stopping) return;
        NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
        if (listener == NS_INVALID) return;

        // Closing a socket that another thread is blocked in accept() on is not
        // portable (Windows in particular may abort the whole process), so poll
        // with select() instead: the short timeout lets the loop notice
        // m_stopping and exit cleanly.
        fd_set read_set;
        FD_ZERO(&read_set);
        FD_SET(listener, &read_set);
        timeval timeout{};
        timeout.tv_sec = 0;
        timeout.tv_usec = 100 * 1000;
        int const ready = ::select(static_cast<int>(listener) + 1, &read_set, nullptr, nullptr, &timeout);
        if (ready <= 0) continue;

        sockaddr_in peer{};
#ifdef _WIN32
        int length = sizeof(peer);
#else
        socklen_t length = sizeof(peer);
#endif
        NS_SOCK client = ::accept(listener, reinterpret_cast<sockaddr*>(&peer), &length);
        if (client == NS_INVALID)
        {
            if (m_stopping) return;
            continue;
        }

        // One connection at a time keeps the request log strictly ordered, which
        // makes the assertions about "which host served which file" exact.
        try
        {
            handle_connection(static_cast<std::uintptr_t>(client));
        }
        catch (...)
        {
            // A malformed or abruptly closed request must not escape the accept
            // thread: an exception crossing a thread boundary calls
            // std::terminate and takes the whole test process down (fatal app
            // exit in libstdc++). Swallow it and keep serving.
            NS_CLOSE(client);
        }
    }
}

void HttpServer::handle_connection(std::uintptr_t socket_handle)
{
    NS_SOCK client = static_cast<NS_SOCK>(socket_handle);

    std::string request;
    char buffer[8192];
    while (request.find("\r\n\r\n") == std::string::npos)
    {
        int const got = ::recv(client, buffer, sizeof(buffer), 0);
        if (got <= 0) break;
        request.append(buffer, static_cast<std::size_t>(got));
        if (request.size() > 65536) break;
    }

    auto send_all = [&](std::string const& payload) {
        std::size_t sent = 0;
        while (sent < payload.size())
        {
            int const wrote = ::send(client, payload.data() + sent,
                                     static_cast<int>(payload.size() - sent), 0);
            if (wrote <= 0) break;
            sent += static_cast<std::size_t>(wrote);
        }
    };
    auto respond = [&](std::string const& head, std::string const& body) {
        send_all(head + body);
    };

    if (request.compare(0, 3, "GET") != 0)
    {
        respond("HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n"
                "Connection: close\r\n\r\n", {});
        NS_CLOSE(client);
        return;
    }

    std::size_t const first_space = request.find(' ');
    std::size_t const second_space = request.find(' ', first_space + 1);
    std::string const target =
        request.substr(first_space + 1, second_space - first_space - 1);

    record(target);

    bool scripted = false;
    unsigned scripted_status = 0;
    std::string scripted_retry_after;
    {
        std::lock_guard<std::mutex> guard(m_mutex);
        if (m_transient_remaining > 0 && !m_transient_prefix.empty() &&
            target.compare(0, m_transient_prefix.size(), m_transient_prefix) == 0)
        {
            --m_transient_remaining;
            scripted = true;
            scripted_status = m_transient_status;
            scripted_retry_after = m_transient_retry_after;
        }
    }
    if (scripted)
    {
        std::string reason = scripted_status == 429 ? "Too Many Requests"
                           : scripted_status == 502 ? "Bad Gateway"
                           : scripted_status == 503 ? "Service Unavailable"
                           : scripted_status == 504 ? "Gateway Timeout"
                           : scripted_status == 404 ? "Not Found"
                                                     : "Error";
        std::string head = "HTTP/1.1 " + std::to_string(scripted_status) + " " + reason + "\r\n";
        if (!scripted_retry_after.empty())
            head += "Retry-After: " + scripted_retry_after + "\r\n";
        head += "Content-Length: 0\r\nConnection: close\r\n\r\n";
        respond(head, {});
        NS_CLOSE(client);
        return;
    }

    std::string relative;
    if (!decode_target(target, relative))
    {
        respond("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", {});
        NS_CLOSE(client);
        return;
    }

#ifdef _WIN32
    std::string const separator = "\\";
#else
    std::string const separator = "/";
#endif
    std::string file_path = m_root;
    // `m_root` has no trailing separator, so insert one between it and the
    // request path or the first element would be glued onto the root name.
    if (!file_path.empty() && file_path.back() != '/' && file_path.back() != '\\')
        file_path += separator;
    for (char& c : relative)
    {
        if (c == '/') file_path += separator;
        else file_path += c;
    }

    std::string body;
    try
    {
        body = read_whole_file(file_path);
    }
    catch (...)
    {
        respond("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", {});
        NS_CLOSE(client);
        return;
    }

    std::string const accept_encoding = header_value(request, "Accept-Encoding");
    {
        std::lock_guard<std::mutex> guard(m_mutex);
        m_last_accept_encoding = accept_encoding;
    }

    long long first = 0;
    long long last = -1;
    parse_range_header(request, first, last);

    long long const total = static_cast<long long>(body.size());
    bool const partial = last >= 0 || first > 0;

    if (first < 0 || first > total || (last >= 0 && last < first))
    {
        respond("HTTP/1.1 416 Range Not Satisfiable\r\n"
                "Content-Range: bytes */" + std::to_string(total) + "\r\n"
                "Content-Length: 0\r\nConnection: close\r\n\r\n", {});
        NS_CLOSE(client);
        return;
    }

    if (last < 0 || last >= total) last = total - 1;
    std::string slice = body.substr(static_cast<std::size_t>(first),
                                    static_cast<std::size_t>(last - first + 1));

    // Compression, when the client asked for it and the request is not a range:
    // a range addresses the stored resource, so its offsets would no longer
    // mean anything after encoding.
    Compression const mode = m_compress.load();
    std::string const encoding =
        (!partial && mode != Compression::off && accepts_gzip(accept_encoding)) ? "gzip" : "";
    if (!encoding.empty())
    {
        slice = gzip_compress(slice);
        if (mode == Compression::gzip_truncated && slice.size() > 12)
            slice.resize(slice.size() - 8); // drop the CRC32 + ISIZE trailer
    }

    std::ostringstream head;
    if (partial)
    {
        head << "HTTP/1.1 206 Partial Content\r\n"
             << "Content-Range: bytes " << first << '-' << last << '/' << total << "\r\n";
    }
    else
    {
        head << "HTTP/1.1 200 OK\r\n";
    }
    head << "Content-Type: application/octet-stream\r\n"
         << "Accept-Ranges: bytes\r\n";
    if (!encoding.empty()) head << "Content-Encoding: " << encoding << "\r\n";
    head << "Content-Length: " << slice.size() << "\r\n"
         << "Date: " << http_date() << "\r\n"
         << "Connection: close\r\n\r\n";

    std::string chunk_prefix;
    std::size_t chunk_bytes = 0;
    std::chrono::milliseconds chunk_delay{0};
    {
        std::lock_guard<std::mutex> guard(m_mutex);
        chunk_prefix = m_chunk_prefix;
        chunk_bytes = m_chunk_bytes;
        chunk_delay = m_chunk_delay;
    }
    if (!chunk_prefix.empty() && chunk_bytes > 0 &&
        target.compare(0, chunk_prefix.size(), chunk_prefix) == 0)
    {
        send_all(head.str());
        for (std::size_t offset = 0; offset < slice.size(); offset += chunk_bytes)
        {
            if (chunk_delay.count() > 0) std::this_thread::sleep_for(chunk_delay);
            send_all(slice.substr(offset, chunk_bytes));
        }
    }
    else
    {
        respond(head.str(), slice);
    }
    NS_CLOSE(client);
}

void HttpServer::set_chunked_response(std::string prefix, std::size_t chunk_bytes,
                                      std::chrono::milliseconds delay)
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_chunk_prefix = std::move(prefix);
    m_chunk_bytes = chunk_bytes;
    m_chunk_delay = delay;
}

void HttpServer::set_transient_status(std::string prefix, int failures, unsigned status,
                                      std::string retry_after)
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_transient_prefix = std::move(prefix);
    m_transient_remaining = failures;
    m_transient_status = status;
    m_transient_retry_after = std::move(retry_after);
}

void HttpServer::record(std::string const& path)
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_log.push_back(path);
}

std::vector<std::string> HttpServer::request_log() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_log;
}

void HttpServer::clear_log()
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_log.clear();
}

bool HttpServer::saw_path(std::string const& path) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return std::find(m_log.begin(), m_log.end(), path) != m_log.end();
}

int HttpServer::count_path(std::string const& path) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return static_cast<int>(std::count(m_log.begin(), m_log.end(), path));
}

std::string HttpServer::last_accept_encoding() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_last_accept_encoding;
}

// ---------------------------------------------------------------------------
// A forwarding HTTP proxy
// ---------------------------------------------------------------------------

namespace {

/** Opens a TCP connection to `host:port`, or throws. */
NS_SOCK connect_to(std::string const& host, std::string const& port)
{
    addrinfo hints{};
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_TCP;

    addrinfo* found = nullptr;
    if (::getaddrinfo(host.c_str(), port.c_str(), &hints, &found) != 0 || found == nullptr)
        throw std::runtime_error("proxy cannot resolve " + host + ":" + port);

    NS_SOCK socket_handle = NS_INVALID;
    for (addrinfo* candidate = found; candidate != nullptr; candidate = candidate->ai_next)
    {
        socket_handle = ::socket(candidate->ai_family, candidate->ai_socktype, candidate->ai_protocol);
        if (socket_handle == NS_INVALID) continue;
        if (::connect(socket_handle, candidate->ai_addr,
                      static_cast<int>(candidate->ai_addrlen))
            == 0)            break;
        NS_CLOSE(socket_handle);
        socket_handle = NS_INVALID;
    }
    ::freeaddrinfo(found);
    if (socket_handle == NS_INVALID)
        throw std::runtime_error("proxy cannot connect to " + host + ":" + port);

    // A wedged origin must fail the case rather than hang the run.
#ifdef _WIN32
    DWORD const timeout_ms = 10000;
    setsockopt(socket_handle, SOL_SOCKET, SO_RCVTIMEO,
               reinterpret_cast<char const*>(&timeout_ms), sizeof(timeout_ms));
    setsockopt(socket_handle, SOL_SOCKET, SO_SNDTIMEO,
               reinterpret_cast<char const*>(&timeout_ms), sizeof(timeout_ms));
#else
    timeval timeout{};
    timeout.tv_sec = 10;
    setsockopt(socket_handle, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    setsockopt(socket_handle, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
#endif
    return socket_handle;
}

/** Sends every byte of `payload`, or throws. */
void send_all(NS_SOCK socket_handle, std::string const& payload)
{
    std::size_t sent = 0;
    while (sent < payload.size())
    {
        int const wrote = ::send(socket_handle, payload.data() + sent,
                                 static_cast<int>(payload.size() - sent), 0);
        if (wrote <= 0) throw std::runtime_error("proxy: send failed");
        sent += static_cast<std::size_t>(wrote);
    }
}

/** Reads until the peer closes. */
std::string read_to_close(NS_SOCK socket_handle)
{
    std::string bytes;
    char buffer[16384];
    for (;;)
    {
        int const got = ::recv(socket_handle, buffer, sizeof(buffer), 0);
        if (got <= 0) break;
        bytes.append(buffer, static_cast<std::size_t>(got));
    }
    return bytes;
}

/** Splits `http://host:port/path` into its parts. */
bool split_absolute_target(std::string const& target, std::string& host, std::string& port,
                           std::string& path)
{
    std::string const lowered = ascii_lower(target);
    if (lowered.compare(0, 7, "http://") != 0) return false;

    std::string const rest = target.substr(7);
    std::size_t const slash = rest.find_first_of("/?");
    std::string const authority = rest.substr(0, slash);
    path = slash == std::string::npos ? "/" : rest.substr(slash);
    if (path.front() == '?') path.insert(0, "/");

    if (authority.empty()) return false;
    std::size_t const colon = authority.rfind(':');
    if (colon == std::string::npos)
    {
        host = authority;
        port = "80";
    }
    else
    {
        host = authority.substr(0, colon);
        port = authority.substr(colon + 1);
    }
    return !host.empty() && !port.empty();
}

} // namespace

HttpProxy::HttpProxy() = default;

HttpProxy::~HttpProxy() { stop(); }

void HttpProxy::start()
{
#ifdef _WIN32
    ensure_winsock();
#endif

    NS_SOCK listener = ::socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (listener == NS_INVALID) throw_system_error("socket() failed");

    int yes = 1;
    setsockopt(listener, SOL_SOCKET, SO_REUSEADDR,
               reinterpret_cast<char const*>(&yes), sizeof(yes));

    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    address.sin_port = 0;
    if (::bind(listener, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("proxy bind() failed");
    }
    if (::listen(listener, 16) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("proxy listen() failed");
    }

    sockaddr_in bound{};
#ifdef _WIN32
    int length = sizeof(bound);
#else
    socklen_t length = sizeof(bound);
#endif
    if (getsockname(listener, reinterpret_cast<sockaddr*>(&bound), &length) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("proxy getsockname() failed");
    }

    m_port = ntohs(bound.sin_port);
    m_listener = static_cast<std::uintptr_t>(listener);
    m_stopping = false;
    m_thread = std::thread([this] { accept_loop(); });
}

void HttpProxy::stop()
{
    if (m_listener == static_cast<std::uintptr_t>(-1))
    {
        if (m_thread.joinable()) m_thread.join();
        return;
    }
    m_stopping = true;
    if (m_thread.joinable()) m_thread.join();
    NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
    m_listener = static_cast<std::uintptr_t>(-1);
    NS_CLOSE(listener);
}

std::string HttpProxy::base() const
{
    return "http://127.0.0.1:" + std::to_string(m_port);
}

void HttpProxy::set_auth(std::string user, std::string password)
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_user = std::move(user);
    m_password = std::move(password);
}

std::vector<std::string> HttpProxy::request_log() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_log;
}

void HttpProxy::clear_log()
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_log.clear();
    m_authorized = 0;
}

bool HttpProxy::saw_url_containing(std::string const& fragment) const
{
    return count_containing(fragment) > 0;
}

int HttpProxy::count_containing(std::string const& fragment) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    int count = 0;
    for (std::string const& url : m_log)
        if (url.find(fragment) != std::string::npos) ++count;
    return count;
}

int HttpProxy::authorized_requests() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_authorized;
}

void HttpProxy::accept_loop()
{
    for (;;)
    {
        if (m_stopping) return;
        NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
        if (listener == NS_INVALID) return;

        fd_set read_set;
        FD_ZERO(&read_set);
        FD_SET(listener, &read_set);
        timeval timeout{};
        timeout.tv_sec = 0;
        timeout.tv_usec = 100 * 1000;
        int const ready = ::select(static_cast<int>(listener) + 1, &read_set, nullptr, nullptr, &timeout);
        if (ready <= 0) continue;

        NS_SOCK client = ::accept(listener, nullptr, nullptr);
        if (client == NS_INVALID)
        {
            if (m_stopping) return;
            continue;
        }
        try
        {
            handle_connection(static_cast<std::uintptr_t>(client));
        }
        catch (...)
        {
            NS_CLOSE(client);
        }
    }
}

void HttpProxy::handle_connection(std::uintptr_t socket_handle)
{
    NS_SOCK client = static_cast<NS_SOCK>(socket_handle);

    std::string request;
    char buffer[8192];
    while (request.find("\r\n\r\n") == std::string::npos)
    {
        int const got = ::recv(client, buffer, sizeof(buffer), 0);
        if (got <= 0) break;
        request.append(buffer, static_cast<std::size_t>(got));
        if (request.size() > 65536) break;
    }

    auto respond = [&](std::string const& head, std::string const& body) {
        try
        {
            send_all(client, head + body);
        }
        catch (...)
        {
        }
        NS_CLOSE(client);
    };

    // Only GET over absolute form is relayed; CONNECT would mean the client
    // expected a tunnel, which this fixture deliberately does not provide.
    std::size_t const first_space = request.find(' ');
    if (request.compare(0, 3, "GET") != 0 || first_space == std::string::npos)
    {
        respond("HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n"
                "Connection: close\r\n\r\n", {});
        return;
    }
    std::size_t const second_space = request.find(' ', first_space + 1);
    if (second_space == std::string::npos)
    {
        respond("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", {});
        return;
    }
    std::string const target =
        request.substr(first_space + 1, second_space - first_space - 1);

    {
        std::lock_guard<std::mutex> guard(m_mutex);
        m_log.push_back(target);
    }

    // Authentication, when the case asked for it.
    {
        std::lock_guard<std::mutex> guard(m_mutex);
        if (!m_user.empty())
        {
            std::string const expected = "Basic " + base64_encode(m_user + ":" + m_password);
            std::string const offered = header_value(request, "Proxy-Authorization");
            if (trim(offered) != expected)
            {
                respond("HTTP/1.1 407 Proxy Authentication Required\r\n"
                        "Proxy-Authenticate: Basic realm=\"nodestone-e2e\"\r\n"
                        "Content-Length: 0\r\nConnection: close\r\n\r\n", {});
                return;
            }
            ++m_authorized;
        }
    }

    std::string host;
    std::string port;
    std::string path;
    if (!split_absolute_target(target, host, port, path))
    {
        respond("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", {});
        return;
    }

    // Rebuild the request in origin form, dropping the headers that belong to
    // the proxy hop and must not reach the origin.
    std::string upstream = "GET " + path + " HTTP/1.1\r\n";
    std::vector<std::string> const hop_by_hop{
        "proxy-authorization", "proxy-connection", "connection"};
    std::size_t at = request.find("\r\n") + 2;
    while (at < request.size())
    {
        std::size_t const end = request.find("\r\n", at);
        if (end == std::string::npos || end == at) break;
        std::string const line = request.substr(at, end - at);
        at = end + 2;

        std::size_t const colon = line.find(':');
        if (colon == std::string::npos) continue;
        std::string const name = ascii_lower(trim(line.substr(0, colon)));

        bool skip = false;
        for (std::string const& hop : hop_by_hop)
            if (name == hop) skip = true;
        if (skip) continue;
        upstream += line + "\r\n";
    }
    upstream += "Connection: close\r\n\r\n";

    std::string response;
    try
    {
        NS_SOCK origin = connect_to(host, port);
        send_all(origin, upstream);
        response = read_to_close(origin);
        NS_CLOSE(origin);
    }
    catch (...)
    {
        respond("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", {});
        return;
    }

    respond("", response);
}

// ---------------------------------------------------------------------------
// Socks5Proxy
// ---------------------------------------------------------------------------

namespace {

/** Reads exactly `count` bytes; throws when the peer closes early. */
void read_exact(NS_SOCK socket_handle, void* out, std::size_t count, char const* what)
{
    std::size_t got = 0;
    while (got < count)
    {
        int const read = ::recv(socket_handle, static_cast<char*>(out) + got,
                                static_cast<int>(count - got), 0);
        if (read <= 0) throw std::runtime_error(std::string("socks5: peer closed during ") + what);
        got += static_cast<std::size_t>(read);
    }
}

void write_exact(NS_SOCK socket_handle, void const* data, std::size_t count)
{
    std::size_t sent = 0;
    while (sent < count)
    {
        int const wrote = ::send(socket_handle, static_cast<char const*>(data) + sent,
                                 static_cast<int>(count - sent), 0);
        if (wrote <= 0) throw std::runtime_error("socks5: send failed");
        sent += static_cast<std::size_t>(wrote);
    }
}

/**
 * Runs one connection; a malformed one fails only itself, so the fixture keeps
 * serving and a later request can still show what the client actually sent.
 */
void trace_errors(void (Socks5Proxy::*body)(std::uintptr_t), Socks5Proxy* proxy,
                  std::uintptr_t socket_handle)
{
    try
    {
        (proxy->*body)(socket_handle);
    }
    catch (std::exception const& e)
    {
    }
    catch (...)
    {
    }
}

/** Copies bytes both ways until one side closes. */
void pump(NS_SOCK a, NS_SOCK b)
{
    char buffer[16384];
    for (;;)
    {
        fd_set read_set;
        FD_ZERO(&read_set);
        FD_SET(a, &read_set);
        FD_SET(b, &read_set);
        int const highest = static_cast<int>(a > b ? a : b);
        timeval timeout{};
        timeout.tv_sec = 30;
        int const ready = ::select(highest + 1, &read_set, nullptr, nullptr, &timeout);
        if (ready <= 0) return;

        for (int side = 0; side < 2; ++side)
        {
            NS_SOCK from = side == 0 ? a : b;
            NS_SOCK to = side == 0 ? b : a;
            if (!FD_ISSET(from, &read_set)) continue;
            int const got = ::recv(from, buffer, sizeof(buffer), 0);
            if (got <= 0) return;
            write_exact(to, buffer, static_cast<std::size_t>(got));
        }
    }
}

} // namespace

/** Reads exactly `count` bytes at the HTTP head of a request, one byte at a time. */
std::string read_http_head(NS_SOCK socket)
{
    std::string head;
    for (;;)
    {
        char byte = 0;
        int const n = ::recv(socket, &byte, 1, 0);
        if (n <= 0) throw std::runtime_error("socks5: client closed before the request head");
        head.push_back(byte);
        if (head.size() >= 4 && head.compare(head.size() - 4, 4, "\r\n\r\n") == 0) return head;
        if (head.size() > 65536) throw std::runtime_error("socks5: request head is too long");
    }
}

/** Reads a length-prefixed (one byte) string. */
std::string read_exact_string(NS_SOCK socket_handle, unsigned char length, char const* what)
{
    std::string text(length, '\0');
    if (length > 0)
        read_exact(socket_handle, static_cast<void*>(&text[0]), length, what);
    return text;
}

Socks5Proxy::Socks5Proxy() = default;

Socks5Proxy::~Socks5Proxy()
{
    try
    {
        stop();
    }
    catch (...)
    {
    }
}

void Socks5Proxy::start()
{
    // Whatever the fixture was told to serve before start() is kept; only the
    // runtime state starts fresh.
    if (started_) return;

#ifdef _WIN32
    ensure_winsock();
#endif

    NS_SOCK listener = ::socket(AF_INET, SOCK_STREAM, 0);
    if (listener == NS_INVALID) throw std::runtime_error("socks5: socket() failed");

    int yes = 1;
    setsockopt(listener, SOL_SOCKET, SO_REUSEADDR,
               reinterpret_cast<char const*>(&yes), sizeof(yes));

    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    address.sin_port = 0;
    if (::bind(listener, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0)
    {
        NS_CLOSE(listener);
        throw std::runtime_error("socks5: bind() failed");
    }
    if (::listen(listener, 16) != 0)
    {
        NS_CLOSE(listener);
        throw std::runtime_error("socks5: listen() failed");
    }

    sockaddr_in bound{};
    socklen_t length = sizeof(bound);
    if (getsockname(listener, reinterpret_cast<sockaddr*>(&bound), &length) != 0)
    {
        NS_CLOSE(listener);
        throw std::runtime_error("socks5: getsockname() failed");
    }

    m_port = ntohs(bound.sin_port);
    m_listener = static_cast<std::uintptr_t>(listener);
    started_ = true;
    m_thread = std::thread([this] { accept_loop(); });
}

void Socks5Proxy::start_origin(std::string root)
{
    m_origin_root = std::move(root);
}

void Socks5Proxy::stop()
{
    if (!started_) return;
    started_ = false;
    // Closing the listener is what unblocks accept(); the accept loop observes
    // the failure and returns, so the join below cannot hang.
    NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
    m_listener = static_cast<std::uintptr_t>(-1);
    if (listener != NS_INVALID) shutdown(listener, NS_SHUT_BOTH), NS_CLOSE(listener);
    if (m_thread.joinable()) m_thread.join();
}

std::string Socks5Proxy::base(std::string const& scheme) const
{
    return scheme + "://127.0.0.1:" + std::to_string(m_port);
}

void Socks5Proxy::set_auth(std::string user, std::string password)
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_user = std::move(user);
    m_password = std::move(password);
}

int Socks5Proxy::tunnels() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_tunnels;
}

std::vector<std::string> Socks5Proxy::targets() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_targets;
}

int Socks5Proxy::named_targets() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    int count = 0;
    for (bool const named : m_named)
        if (named) ++count;
    return count;
}

std::vector<std::string> Socks5Proxy::request_log() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_paths;
}

bool Socks5Proxy::saw_url_containing(std::string const& fragment) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return std::any_of(m_paths.begin(), m_paths.end(), [&fragment](std::string const& path) {
        return path.find(fragment) != std::string::npos;
    });
}

bool Socks5Proxy::saw_path(std::string const& path) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return std::find(m_paths.begin(), m_paths.end(), path) != m_paths.end();
}

void Socks5Proxy::clear_log()
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_targets.clear();
    m_named.clear();
    m_paths.clear();
    m_tunnels = 0;
}

std::string Socks5Proxy::serve_origin_request(std::string const& request)
{
    std::string const crlf = "\r\n";
    auto const refuse = [&](char const* status) {
        return std::string("HTTP/1.1 ") + status + crlf + "Content-Length: 0" + crlf +
            "Connection: close" + crlf + crlf;
    };

    auto const line_end = request.find("\r\n");
    if (line_end == std::string::npos) return refuse("400 Bad Request");
    std::string const line = request.substr(0, line_end);
    auto const first_space = line.find(' ');
    auto const second_space = first_space == std::string::npos
        ? std::string::npos
        : line.find(' ', first_space + 1);
    if (first_space == std::string::npos) return refuse("400 Bad Request");

    std::string const method = line.substr(0, first_space);
    std::string const target = second_space == std::string::npos
        ? line.substr(first_space + 1)
        : line.substr(first_space + 1, second_space - first_space - 1);
    if (method != "GET" || target.empty()) return refuse("405 Method Not Allowed");

    std::string const path = target_path(target);
    std::string file;
    {
        std::lock_guard<std::mutex> guard(m_mutex);
        m_paths.push_back(path);
        if (path.find("..") == std::string::npos) file = m_origin_root + path;
    }

    std::string body;
    try
    {
        body = nodestone_test::read_file(file);
    }
    catch (...)
    {
        return refuse("404 Not Found");
    }

    return std::string("HTTP/1.1 200 OK") + crlf +
        "Content-Type: application/octet-stream" + crlf +
        "Content-Length: " + std::to_string(body.size()) + crlf +
        "Connection: close" + crlf + crlf + body;
}

std::string Socks5Proxy::target_path(std::string const& target)
{
    auto const scheme_end = target.find("://");
    if (scheme_end == std::string::npos) return target;
    auto const slash = target.find('/', scheme_end + 3);
    return slash == std::string::npos ? std::string("/") : target.substr(slash);
}

void Socks5Proxy::accept_loop()
{
    // One thread per connection: a tunnel pointed back at this fixture must not
    // wait behind the connection that is carrying it.
    std::vector<std::thread> workers;
    for (;;)
    {
        sockaddr_in peer{};
        socklen_t peer_length = sizeof(peer);
        NS_SOCK client = ::accept(static_cast<NS_SOCK>(m_listener), reinterpret_cast<sockaddr*>(&peer), &peer_length);
        if (client == NS_INVALID) break;  // The listener was closed by stop().
        workers.emplace_back([this, client] {
            trace_errors(&Socks5Proxy::handle_connection, this, client);
            NS_CLOSE(client);
        });
    }
    for (auto& worker : workers)
        if (worker.joinable()) worker.join();
}

void Socks5Proxy::handle_connection(std::uintptr_t socket_handle)
{
    NS_SOCK client = static_cast<NS_SOCK>(socket_handle);

    // The first byte says which of the two roles this connection wants: a
    // SOCKS5 greeting starts with its version, anything else starts an HTTP
    // request from a client that ignored the proxy.
    unsigned char first = 0;
    read_exact(client, &first, 1, "greeting");
    bool const is_socks = first == 0x05;
    if (is_socks)
    {
        std::vector<unsigned char> offer{first};
        unsigned char method_count = 0;
        read_exact(client, &method_count, 1, "greeting");
        offer.push_back(method_count);
        if (method_count != 0)
        {
            std::vector<unsigned char> methods(method_count);
            read_exact(client, methods.data(), method_count, "methods");
            offer.insert(offer.end(), methods.begin(), methods.end());
        }
        if (m_origin_root.empty()) serve_socks_tunnel(client, offer);
        else serve_origin_through_socks(client, offer);
        return;
    }

    if (m_origin_root.empty()) throw std::runtime_error("socks5: not a SOCKS5 greeting");
    serve_origin_plain(client, first);
}

/** Answers a non-proxy connection with the origin's own files. */
void Socks5Proxy::serve_origin_plain(std::uintptr_t client, unsigned char first)
{
    std::string request(1, static_cast<char>(first));
    request += read_http_head(client);
    std::string const answer = serve_origin_request(request);
    write_exact(client, answer.data(), answer.size());
}

/**
 * Runs the conversation from the greeting already read to the tunnelled
 * request, and reports the CONNECT request the client sent. The tunnel itself
 * is the caller's business: this fixture either dials the target or answers.
 */
void Socks5Proxy::accept_connect_request(
    std::uintptr_t client, std::vector<unsigned char> const& greeting, std::string& target, std::string& port)
{
    // Greeting: VER, NMETHODS, METHODS. The version byte was read by the
    // caller, which needed it to tell a proxy client from a direct one.
    std::string user;
    std::string password;
    {
        std::lock_guard<std::mutex> guard(m_mutex);
        user = m_user;
        password = m_password;
    }

    if (greeting.size() < 2) throw std::runtime_error("socks5: truncated greeting");
    unsigned char const method_count = greeting[1];
    std::vector<unsigned char> const methods(greeting.begin() + 2, greeting.end());

    auto const offers = [&](unsigned char method) {
        return std::find(methods.begin(), methods.end(), method) != methods.end();
    };
    // No credentials configured means "no auth", never "credentials missing":
    // a fixture that demanded auth by accident would test the wrong thing.
    unsigned char const chosen = user.empty() ? 0x00 : (offers(0x02) ? 0x02 : 0xFF);
    unsigned char const method_reply[2] = {0x05, chosen};
    write_exact(client, method_reply, sizeof(method_reply));
    if (chosen == 0xFF) throw std::runtime_error("socks5: no acceptable method");

    if (chosen == 0x02)
    {

        // RFC 1929 username/password sub-negotiation.
        unsigned char sub[2] = {0, 0};
        read_exact(client, sub, 2, "credentials");
        if (sub[0] != 0x01) throw std::runtime_error("socks5: wrong sub-negotiation version");
        std::string const got_user = read_exact_string(client, sub[1], "user name");
        unsigned char password_length[1] = {0}; read_exact(client, password_length, 1, "password length");
        std::string const got_password = read_exact_string(client, password_length[0], "password");
        bool const ok = got_user == user && got_password == password;
        unsigned char const status[2] = {0x01, static_cast<unsigned char>(ok ? 0x00 : 0x01)};
        write_exact(client, status, sizeof(status));
        if (!ok) throw std::runtime_error("socks5: wrong credentials");
    }

    // Request: VER, CMD, RSV, ATYP, DST.ADDR, DST.PORT.
    unsigned char request[4] = {0, 0, 0, 0};
    read_exact(client, request, 4, "request");
    if (request[0] != 0x05) throw std::runtime_error("socks5: wrong request version");
    if (request[1] != 0x01) throw std::runtime_error("socks5: only CONNECT is supported");

    bool named = false;
    switch (request[3])
    {
    case 0x01:
    {
        in_addr address{};
        read_exact(client, &address, 4, "address");
        char text[INET_ADDRSTRLEN] = {0};
        ::inet_ntop(AF_INET, &address, text, sizeof(text));
        target = text;
        break;
    }
    case 0x03:
    {
        unsigned char length = 0;
        read_exact(client, &length, 1, "address length");
        target = read_exact_string(client, length, "address");
        named = true;
        break;
    }
    case 0x04:
    {
        in6_addr address{};
        read_exact(client, &address, 16, "address");
        char text[INET6_ADDRSTRLEN] = {0};
        ::inet_ntop(AF_INET6, &address, text, sizeof(text));
        target = text;
        break;
    }
    default:
        throw std::runtime_error("socks5: unknown address type");
    }

    unsigned char port_bytes[2] = {0, 0};
    read_exact(client, port_bytes, 2, "port");
    port = std::to_string((port_bytes[0] << 8) | port_bytes[1]);

    {
        std::lock_guard<std::mutex> guard(m_mutex);
        ++m_tunnels;
        m_targets.push_back(target);
        m_named.push_back(named);
    }

    unsigned char const success[10] = {0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0};
    write_exact(client, success, sizeof(success));
}

/** Dials whatever the client asked for and forwards the bytes both ways. */
void Socks5Proxy::serve_socks_tunnel(std::uintptr_t client, std::vector<unsigned char> const& greeting)
{
    std::string target;
    std::string port;
    accept_connect_request(client, greeting, target, port);

    NS_SOCK origin = connect_to(target, port);
    try
    {
        pump(client, origin);
    }
    catch (...)
    {
        NS_CLOSE(origin);
        throw;
    }
    NS_CLOSE(origin);
}

/**
 * Serves as the origin behind a tunnel pointed back at this fixture. Dialing
 * would come straight back here, so the request is answered in place: it can
 * only have arrived once CONNECT succeeded, which is exactly what the test
 * has to observe.
 */
void Socks5Proxy::serve_origin_through_socks(std::uintptr_t client, std::vector<unsigned char> const& greeting)
{
    std::string target;
    std::string port;
    accept_connect_request(client, greeting, target, port);
    std::string const head = read_http_head(client);
    std::string const answer = serve_origin_request(head);
    write_exact(client, answer.data(), answer.size());
}

TrackerServer::TrackerServer() = default;

TrackerServer::~TrackerServer()
{
    try
    {
        stop();
    }
    catch (...)
    {
    }
}

void TrackerServer::start()
{
#ifdef _WIN32
    ensure_winsock();
#endif

    NS_SOCK listener = ::socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (listener == NS_INVALID) throw_system_error("socket() failed");

    int yes = 1;
    setsockopt(listener, SOL_SOCKET, SO_REUSEADDR,
               reinterpret_cast<char const*>(&yes), sizeof(yes));

    sockaddr_in address{};
    address.sin_family = AF_INET;
    // Loopback only: the client under test is the only peer that ever talks to
    // this tracker, and binding the wildcard would make the test reachable from
    // the network.
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    address.sin_port = 0; // ephemeral

    if (::bind(listener, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("bind() failed");
    }
    if (::listen(listener, 16) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("listen() failed");
    }

    sockaddr_in bound{};
#ifdef _WIN32
    int length = sizeof(bound);
#else
    socklen_t length = sizeof(bound);
#endif
    if (getsockname(listener, reinterpret_cast<sockaddr*>(&bound), &length) != 0)
    {
        NS_CLOSE(listener);
        throw_system_error("getsockname() failed");
    }

    m_port = ntohs(bound.sin_port);
    m_listener = static_cast<std::uintptr_t>(listener);
    m_stopping = false;

    m_thread = std::thread([this] { accept_loop(); });
}

void TrackerServer::stop()
{
    if (m_listener == static_cast<std::uintptr_t>(-1))
    {
        if (m_thread.joinable()) m_thread.join();
        return;
    }

    m_stopping = true;
    if (m_thread.joinable()) m_thread.join();

    NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
    m_listener = static_cast<std::uintptr_t>(-1);
    NS_CLOSE(listener);
}

std::string TrackerServer::announce_url() const
{
    return "http://127.0.0.1:" + std::to_string(m_port) + "/announce";
}

void TrackerServer::accept_loop()
{
    for (;;)
    {
        if (m_stopping) return;
        NS_SOCK listener = static_cast<NS_SOCK>(m_listener);
        if (listener == NS_INVALID) return;

        fd_set read_set;
        FD_ZERO(&read_set);
        FD_SET(listener, &read_set);
        timeval timeout{};
        timeout.tv_sec = 0;
        timeout.tv_usec = 100 * 1000;
        int const ready =
            ::select(static_cast<int>(listener) + 1, &read_set, nullptr, nullptr, &timeout);
        if (ready <= 0) continue;

        sockaddr_in peer{};
#ifdef _WIN32
        int length = sizeof(peer);
#else
        socklen_t length = sizeof(peer);
#endif
        NS_SOCK client = ::accept(listener, reinterpret_cast<sockaddr*>(&peer), &length);
        if (client == NS_INVALID)
        {
            if (m_stopping) return;
            continue;
        }

        try
        {
            handle_connection(static_cast<std::uintptr_t>(client));
        }
        catch (...)
        {
            // As in HttpServer: an exception crossing the thread boundary would
            // terminate the whole test process.
            NS_CLOSE(client);
        }
    }
}

void TrackerServer::handle_connection(std::uintptr_t socket_handle)
{
    NS_SOCK client = static_cast<NS_SOCK>(socket_handle);

    std::string request;
    char buffer[8192];
    while (request.find("\r\n\r\n") == std::string::npos)
    {
        int const got = ::recv(client, buffer, sizeof(buffer), 0);
        if (got <= 0) break;
        request.append(buffer, static_cast<std::size_t>(got));
        if (request.size() > 65536) break;
    }

    auto respond = [&](std::string const& head, std::string const& body) {
        std::string payload = head + body;
        std::size_t sent = 0;
        while (sent < payload.size())
        {
            int const wrote = ::send(client, payload.data() + sent,
                                     static_cast<int>(payload.size() - sent), 0);
            if (wrote <= 0) break;
            sent += static_cast<std::size_t>(wrote);
        }
    };

    auto respond_bencoded = [&](std::string const& body) {
        respond("HTTP/1.1 200 OK\r\n"
                "Content-Type: text/plain\r\n"
                "Content-Length: " + std::to_string(body.size()) + "\r\n"
                "Date: " + http_date() + "\r\n"
                "Connection: close\r\n\r\n",
                body);
    };

    // "d14:failure reason<len>:<text>e" with the length derived, never guessed:
    // a wrong length prefix makes the whole response unparseable and the client
    // reports a tracker error instead of the real problem.
    auto failure_body = [](std::string const& reason) {
        return "d14:failure reason" + std::to_string(reason.size()) + ":" + reason + "e";
    };

    if (request.compare(0, 3, "GET") != 0)
    {
        respond("HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n"
                "Connection: close\r\n\r\n", {});
        NS_CLOSE(client);
        return;
    }

    std::size_t const first_space = request.find(' ');
    std::size_t const second_space = request.find(' ', first_space + 1);
    std::string const target =
        request.substr(first_space + 1, second_space - first_space - 1);

    std::string path;
    std::string query;
    split_target(target, path, query);

    if (path != "/announce")
    {
        respond("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", {});
        NS_CLOSE(client);
        return;
    }

    Announce incoming;
    std::string port_text;
    if (!query_value(query, "info_hash", incoming.info_hash)
        || !query_value(query, "peer_id", incoming.peer_id)
        || !query_value(query, "port", port_text))
    {
        // A missing mandatory parameter is a failure response, bencoded, which
        // is what a client expects from a tracker.
        respond_bencoded(failure_body("missing info_hash, peer_id or port"));
        NS_CLOSE(client);
        return;
    }

    try
    {
        incoming.port = std::stoi(port_text);
    }
    catch (...)
    {
        incoming.port = 0;
    }

    // A 20-byte info-hash is mandatory: anything else would be a v1 tracker
    // that this test cannot serve, and answering with a peer list built from a
    // truncated key would silently "work" while proving nothing.
    if (incoming.info_hash.size() != 20)
    {
        respond_bencoded(failure_body("info_hash must be 20 bytes"));
        NS_CLOSE(client);
        return;
    }

    std::string peers;
    {
        std::lock_guard<std::mutex> guard(m_mutex);

        if (incoming.port > 0) m_announces.push_back(incoming);

        // Keep the table bounded: a long-running test could otherwise grow it
        // without limit through re-announces.
        if (m_announces.size() > 512)
            m_announces.erase(m_announces.begin(), m_announces.begin() + 256);

        // Every peer that announced this torrent, except the caller.
        // Self-connections are dropped by libtorrent anyway, but excluding the
        // requester keeps the response honest about what it is telling the
        // client.
        std::vector<std::string> seen;
        for (Announce const& other : m_announces)
        {
            if (other.info_hash != incoming.info_hash) continue;
            if (other.port <= 0) continue;
            if (other.port == incoming.port && other.peer_id == incoming.peer_id) continue;

            std::string const key = other.peer_id + "#" + std::to_string(other.port);
            if (std::find(seen.begin(), seen.end(), key) != seen.end()) continue;
            seen.push_back(key);

            // Compact peer: 4 bytes of IPv4 address, then the port big-endian.
            // Every peer in this test lives on 127.0.0.1.
            peers += '\x7F';
            peers += '\x00';
            peers += '\x00';
            peers += '\x01';
            peers += static_cast<char>((other.port >> 8) & 0xFF);
            peers += static_cast<char>(other.port & 0xFF);
        }
    }

    // d 8:interval i5e 5:peers <len>:<compact> e — a 5 second interval keeps a
    // two-peer swarm converging quickly without any polling in the test.
    std::string body = "d8:intervali5e5:peers";
    body += std::to_string(peers.size());
    body += ':';
    body += peers;
    body += 'e';

    respond_bencoded(body);
    NS_CLOSE(client);
}

void TrackerServer::record(Announce const& announce)
{
    std::lock_guard<std::mutex> guard(m_mutex);
    m_announces.push_back(announce);
}

std::vector<TrackerServer::Announce> TrackerServer::announces() const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    return m_announces;
}

int TrackerServer::announce_count(std::string const& info_hash_hex) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    int count = 0;
    for (Announce const& announce : m_announces)
    {
        if (lowercase_hex(announce.info_hash) == info_hash_hex) ++count;
    }
    return count;
}

std::vector<int> TrackerServer::announcing_ports(std::string const& info_hash_hex) const
{
    std::lock_guard<std::mutex> guard(m_mutex);
    std::vector<int> ports;
    for (Announce const& announce : m_announces)
    {
        if (lowercase_hex(announce.info_hash) != info_hash_hex) continue;
        if (announce.port <= 0) continue;
        if (std::find(ports.begin(), ports.end(), announce.port) != ports.end()) continue;
        ports.push_back(announce.port);
    }
    std::sort(ports.begin(), ports.end());
    return ports;
}

// ---------------------------------------------------------------------------
// Keys and signatures
// ---------------------------------------------------------------------------

Ed25519Key generate_key()
{
    Ed25519Key key;

    EVP_PKEY* raw = EVP_PKEY_Q_keygen(nullptr, nullptr, "ED25519");
    if (raw == nullptr) throw_system_error("EVP_PKEY_Q_keygen(ED25519) failed");

    std::string public_key(32, '\0');
    std::string private_key(32, '\0');
    std::size_t public_size = public_key.size();
    std::size_t private_size = private_key.size();

    bool const ok =
        EVP_PKEY_get_raw_public_key(raw, reinterpret_cast<unsigned char*>(&public_key[0]),
                                   &public_size)
            == 1
        && EVP_PKEY_get_raw_private_key(raw, reinterpret_cast<unsigned char*>(&private_key[0]),
                                        &private_size)
            == 1;
    EVP_PKEY_free(raw);
    if (!ok || public_size != 32 || private_size != 32)
        throw_system_error("cannot extract the Ed25519 key material");

    key.raw_public = public_key;
    key.raw_private = private_key;

    // minisign's key id is a random 8-byte value; nothing verifies it, but the
    // signature format has a slot for it and the SDK parses it strictly.
    key.key_id.assign(8, '\0');
    if (RAND_bytes(reinterpret_cast<unsigned char*>(&key.key_id[0]), 8) != 1)
        throw_system_error("RAND_bytes failed");

    // The public-key blob always carries "Ed" in real minisign files, even when
    // signatures use the "ED" form; only the signature blob's algorithm field
    // matters for verification.
    key.public_key_b64 = base64_raw("Ed" + key.key_id + key.raw_public);
    return key;
}

std::string minisign_sign(std::string const& message, Ed25519Key const& key,
                          std::string const& trusted_comment)
{
    // Reproduce exactly what `minisign -S` writes, which is what the official
    // Nodestone publisher uses: algorithm "ED", signing the BLAKE2b-512 digest
    // of the message, plus a global signature over
    // (raw 64-byte signature || trusted comment without its prefix).
    std::string const digest = blake2b512(message);
    std::string const signature = ed25519_sign(digest, key.raw_private);
    std::string const global = ed25519_sign(signature + trusted_comment, key.raw_private);

    std::string out;
    out += "untrusted comment: signature from NodestoneSDK test key\n";
    out += base64_raw("ED" + key.key_id + signature);
    out += "\n";
    out += "trusted comment: " + trusted_comment + "\n";
    out += base64_raw(global);
    out += "\n";
    return out;
}

// ---------------------------------------------------------------------------
// Filesystem and encoding helpers
// ---------------------------------------------------------------------------

std::string base64_encode(std::string const& bytes)
{
    return base64_raw(bytes);
}

std::string url_encode_path_segment(std::string const& segment)
{
    static char const* hex = "0123456789ABCDEF";
    std::string out;
    for (unsigned char c : segment)
    {
        // The NCP-URL unreserved set of v0.11: A-Z a-z 0-9 - _ . ~ ! * ( ).
        // Everything else is percent-encoded with uppercase hex digits.
        bool const unreserved = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z')
            || (c >= '0' && c <= '9') || c == '-' || c == '.' || c == '_' || c == '~'
            || c == '!' || c == '*' || c == '(' || c == ')';
        if (unreserved)
        {
            out += static_cast<char>(c);
        }
        else
        {
            out += '%';
            out += hex[(c >> 4) & 0xF];
            out += hex[c & 0xF];
        }
    }
    return out;
}

int free_loopback_port()
{
#ifdef _WIN32
    ensure_winsock();
#endif

    NS_SOCK probe = ::socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (probe == NS_INVALID) throw_system_error("socket() failed");

    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    address.sin_port = 0; // ephemeral

    if (::bind(probe, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0)
    {
        NS_CLOSE(probe);
        throw_system_error("bind() failed");
    }

    sockaddr_in bound{};
#ifdef _WIN32
    int length = sizeof(bound);
#else
    socklen_t length = sizeof(bound);
#endif
    if (getsockname(probe, reinterpret_cast<sockaddr*>(&bound), &length) != 0)
    {
        NS_CLOSE(probe);
        throw_system_error("getsockname() failed");
    }

    NS_CLOSE(probe);
    return ntohs(bound.sin_port);
}

void write_file(std::string const& path, std::string const& bytes)
{
    make_dirs(path.substr(0, path.find_last_of("/\\")));
    std::ofstream out(readable_path(path), std::ios::binary | std::ios::trunc);
    if (!out) throw std::runtime_error("cannot write " + path);
    out.write(bytes.data(), static_cast<std::streamsize>(bytes.size()));
    if (!out) throw std::runtime_error("short write to " + path);
}

std::string read_file(std::string const& path)
{
    return read_whole_file(path);
}

bool file_exists(std::string const& path)
{
    std::ifstream in(readable_path(path), std::ios::binary);
    return static_cast<bool>(in);
}

void remove_tree(std::string const& path)
{
    std::error_code ec;
    std::filesystem::remove_all(readable_path(path), ec);
}

void make_dirs(std::string const& path)
{
    if (path.empty()) return;
    std::error_code ec;
    std::filesystem::create_directories(readable_path(path), ec);
}

std::string make_blob(std::uint32_t seed, std::size_t size)
{
    // xorshift32 keeps the fixture reproducible across compilers, which matters
    // because the info-hash of the generated torrent is asserted on.
    std::string out;
    out.resize(size);
    std::uint32_t state = seed == 0 ? 0x9E3779B9u : seed;
    for (std::size_t i = 0; i < size; ++i)
    {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out[i] = static_cast<char>(state & 0xFF);
    }
    return out;
}

} // namespace nodestone_test
