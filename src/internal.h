/*
 * Nodestone Client SDK — internal declarations shared by the implementation
 * translation units. Not installed, not part of the public API.
 *
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#ifndef NODESTONE_INTERNAL_H
#define NODESTONE_INTERNAL_H

#include "nodestone/client.h"
#include "nodestone/types.h"

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <filesystem>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <system_error>
#include <vector>

namespace nodestone {
namespace detail {

// ---------------------------------------------------------------------------
// util
// ---------------------------------------------------------------------------

/** Lowercase hex encoding of arbitrary bytes. */
std::string to_hex(std::uint8_t const* data, std::size_t size);
inline std::string to_hex(std::string const& bytes)
{
    return to_hex(reinterpret_cast<std::uint8_t const*>(bytes.data()), bytes.size());
}

/** Decodes lowercase or uppercase hex. Returns false on malformed input. */
bool from_hex(std::string_view hex, std::string& out);

std::string base64_encode(std::string_view bytes);
/** Accepts both standard and URL-safe alphabets, with or without padding. */
bool base64_decode(std::string_view text, std::string& out);

/** Raw SHA-256 of a byte range. */
std::string sha256(std::string_view bytes);
/** Streaming SHA-256, for hashing files without loading them. */
class Sha256Stream {
public:
    Sha256Stream();
    ~Sha256Stream();
    Sha256Stream(Sha256Stream const&) = delete;
    Sha256Stream& operator=(Sha256Stream const&) = delete;

    void update(void const* data, std::size_t size);
    std::string final();

private:
    struct Impl;
    std::unique_ptr<Impl> m_impl;
};

/**
 * Lowercase hex SHA-1 of a byte range.
 *
 * SHA-1 is only used by the extra metadata verification: Mojang and BMCLAPI
 * publish SHA-1 for every file they describe, and nothing in NCP itself does.
 */
std::string sha1(std::string_view bytes);
/** Lowercase hex SHA-1 of a file; empty when the file cannot be read. */
std::string sha1_file(std::string const& path);
/** True when `text` is exactly 40 lowercase hex characters. */
bool is_hex_sha1(std::string_view text);
/** True for exactly 64 lowercase hex characters. */
bool is_hex_sha256(std::string_view text);

/** Lowercases ASCII in place. */
std::string ascii_lower(std::string s);
bool starts_with(std::string_view s, std::string_view prefix);
bool ends_with(std::string_view s, std::string_view suffix);
std::string_view trim_view(std::string_view s);
std::string trim(std::string_view s);

/** Reads a whole file into a string. Throws Error(StorageFailure). */
std::string read_file(std::string const& path);
/**
 * Writes a file atomically (tmp file + rename). Throws Error(DiskFull) when
 * the filesystem reports no space, otherwise Error(StorageFailure).
 */
void write_file_atomic(std::string const& path, std::string_view bytes);
/**
 * Flushes a file's bytes to stable storage (fsync / FlushFileBuffers).
 * Throws Error(DiskFull) when the filesystem reports no space, otherwise
 * Error(StorageFailure), when the file cannot be opened or synced.
 */
void sync_file(std::string const& path);
/** True when `ec` means the filesystem or device ran out of space. */
bool is_no_space_error(std::error_code const& ec) noexcept;
/**
 * Throws Error(DiskFull) when the filesystem holding `path` does not have
 * room for `needed` additional bytes plus the safety margin. A filesystem
 * that cannot report free space is left to the write path to reject.
 */
void require_free_space(std::string const& path, std::int64_t needed);
/**
 * Best-effort flush of the directory containing `path`, so a preceding rename
 * is durable on POSIX. No-op on Windows.
 */
void sync_parent_directory(std::string const& path);
/** Creates a directory and all missing parents. */
void make_directories(std::string const& path);
bool path_exists(std::string const& path);
bool is_directory(std::string const& path);
/** True when `path` names an existing regular file (not a directory or device). */
bool is_regular_file(std::string const& path);
std::int64_t file_size(std::string const& path);
/** Seconds since a file was last written, or -1 when it does not exist. */
std::int64_t file_age_seconds(std::string const& path);
/** Opaque modification-time ticks for change detection, or -1 on error. */
std::int64_t file_mtime_ticks(std::string const& path);
std::vector<std::string> list_directory(std::string const& path);

/** Joins path fragments with the platform separator. */
std::string join_path(std::string const& a, std::string const& b);
/**
 * Joins `relative` below `root`, refusing anything that would escape it.
 *
 * Throws Error(InvalidArgument) when `relative` is absolute, names a drive, or
 * climbs out with `..`. Every path built from a remote document (a mirror's
 * metadata, a URL's path component) goes through here: those documents decide
 * what the client writes, and a torrent built over a file outside the seed
 * directory would upload something the user never agreed to share.
 */
std::string join_under(std::string const& root, std::string const& relative);
/** Returns the parent directory of a path, or "" if there is none. */
std::string parent_path(std::string const& path);
/** Returns the final component of a path. */
std::string file_name(std::string const& path);
/** Strips a leading "./" and normalizes separators to '/'. */
std::string to_posix_path(std::string path);

// ---------------------------------------------------------------------------
// filesystem paths
// ---------------------------------------------------------------------------
//
// The API speaks UTF-8; the OS does not. These are the only functions that
// cross between the two, because the conversion rules disagree: libstdc++ reads
// a narrow std::string as UTF-8, while the CRT reads a narrow fopen() argument
// as the ANSI code page. Mixed, a Chinese directory name creates one file and
// writes another one next to it.

/** UTF-8 API string to a path. Invalid UTF-8 throws Error(InvalidArgument). */
std::filesystem::path to_path(std::string const& utf8);
/** The UTF-8 form of a path, for handing back to callers. */
std::string to_utf8(std::filesystem::path const& path);
/**
 * A path the OS can be handed directly: absolute, lexically normalized, with
 * '\\' separators, and carrying the \\?\ prefix on Windows (which is what lifts
 * the 260-character limit). Identity on POSIX. Idempotent, so an already
 * prefixed path comes back unchanged.
 */
std::filesystem::path native(std::filesystem::path const& path);
/** native() as text. Keeps the prefix, so it is for diagnostics, not callers. */
std::string native_string(std::filesystem::path const& path);
/** UTF-8 text for an error code (ec.message() is ANSI-encoded on Windows). */
std::string describe(std::error_code const& ec);
/** Removes a file, including one past MAX_PATH or with a non-ASCII name. */
bool remove_file(std::string const& path);
/** Opens a file for binary writing. Returns null on failure. */
std::FILE* open_binary_for_write(std::string const& path);

/**
 * A filesystem path with '/' separators, keeping its root exactly as given.
 *
 * `to_posix_path()` is for URL-derived identifiers (NSFIDs), which are always
 * relative: it strips every leading '/'. That is the wrong tool for a path that
 * names a directory on disk -- on POSIX it turns `/home/x/game` into
 * `home/x/game`, i.e. a relative path that libtorrent resolves against the
 * process's working directory. Windows never noticed, because `C:/...` has no
 * leading separator to strip; on Linux it made seeding look for the caller's
 * files somewhere else entirely.
 */
std::string to_generic_path(std::string const& path);

/** Current time as seconds since the Unix epoch. */
std::int64_t now_seconds();

// ---------------------------------------------------------------------------
// manifest freshness policy
// ---------------------------------------------------------------------------

/**
 * Retry floor after a failed manifest refresh, in seconds.
 *
 * A source that just timed out is not retried on the very next lookup: a batch
 * resolving hundreds of unknown URLs would otherwise pay a connect timeout for
 * every one of them.
 */
constexpr std::int64_t kManifestRetryFloorSeconds = 60;

/**
 * Retry ceiling, in seconds.
 *
 * The delay follows the TTL, but a TTL measured in hours must not keep a
 * source that has come back silent until the client restarts.
 */
constexpr std::int64_t kManifestRetryCeilingSeconds = 900;

/**
 * Wall-clock budget for one refresh pass over every provider, in seconds.
 *
 * A refresh tries the configured sources in order, so without a budget a dead
 * network would cost the sum of every connect timeout before a single entry is
 * answered.
 */
constexpr std::int64_t kManifestRefreshBudgetSeconds = 90;

/**
 * Whether a provider's manifest must be fetched again before it may be
 * trusted to answer a lookup.
 *
 * `manifest_ttl_seconds` has three regimes, and conflating them is what makes
 * a client answer from a stale cache forever:
 *
 *   > 0  the manifest is authoritative for that many seconds after it was
 *        fetched. Past that it is refreshed on demand, and the cached copy
 *        keeps answering when the refresh fails;
 *   = 0  every entry is stale the moment it is written, so every lookup that
 *        is allowed to reach the network refreshes first;
 *   < 0  the SDK never refreshes on its own. Only an explicit
 *        `refreshManifest()` call - or the one-shot retry that recovers an
 *        expired direct-file URL - reaches the network.
 *
 * A provider with no manifest is always stale: there is nothing to trust.
 */
bool manifest_is_stale(int ttl_seconds, bool has_manifest, std::int64_t fetched_at,
                       std::int64_t now);

/**
 * How long a failed refresh must wait before another attempt: the TTL, raised
 * to the retry floor when it is shorter, and clamped to the ceiling.
 */
std::int64_t manifest_retry_delay(int ttl_seconds);

// ---------------------------------------------------------------------------
// url
// ---------------------------------------------------------------------------

/**
 * NCP-URL normalization, as required for computing NSFIDs (NCP v0.11 §3.4).
 *
 * This is deliberately *not* RFC 3986 §6.2.2 generic normalization. The
 * identifier layer has its own rules, and the differences are load-bearing:
 *
 *   - only absolute http/https URLs qualify; userinfo, a Query String, a
 *     Fragment, a non-default port or an IPv6 literal make a URL unusable as
 *     an identifier, because `url:` NSFIDs must compare byte for byte;
 *   - the host is lowercased, IDNA-mapped to its A-label form, stripped of a
 *     trailing dot, and loses a `:80`/`:443` default port; an empty path
 *     becomes `/`;
 *   - every path segment is percent-decoded to raw UTF-8, and a segment that
 *     decodes to `.` or `..`, contains NUL or a control character, or contains
 *     `%2F`/`%5C` makes the URL invalid;
 *   - each segment is then re-encoded keeping exactly
 *     `A-Za-z0-9 - _ . ~ ! * ( )` literal and turning every other byte into an
 *     UPPERCASE `%HH` triplet. Uppercase matters: `%2b` and `%2B` are
 *     different strings, and the Base64 of the normalized URL is the NSFID.
 *
 * The function is idempotent. Throws Error(InvalidArgument) for input that
 * cannot be an identifier.
 */
std::string normalize_url(std::string const& url);

/** Percent-decodes one path segment. Returns false on malformed input. */
bool decode_path_segment(std::string_view segment, std::string& out);

/**
 * Whether a decoded segment is safe as a filesystem path element.
 *
 * NCP-URL treats this as a separate concern from identifier validity: `a:b` is
 * a perfectly good identifier segment that cannot be written to disk on
 * Windows, so the file tree keeps it decoded and callers sanitize on write.
 */
bool is_portable_segment(std::string_view decoded);

/**
 * Rewrites a name that is not a portable path element into one that is.
 *
 * The counterpart to `is_portable_segment()`: a caller that has to write a name
 * it did not choose — the last segment of a `direct_file` URL, say — has no
 * option to reject it, so the forbidden bytes become `_`, a trailing space or
 * dot is dropped, and a reserved device name gains a leading `_`. A name that
 * is already portable is returned unchanged, and an input that sanitizes to
 * nothing falls back to `download.bin` rather than producing an empty name.
 */
std::string make_portable_segment(std::string_view decoded);

/**
 * Percent-encodes a single path element the way NCP-URL §3.4 requires:
 * the unreserved set plus the sub-delimiters `! * ( )` stay literal and every
 * other byte becomes an uppercase `%HH` triplet.
 */
std::string encode_path_segment(std::string_view segment);

/** Splits a URL into scheme://host[:port] and the path+query. */
struct UrlParts {
    std::string scheme;   // "https"
    std::string host;     // lowercase, no port
    int port = -1;        // -1 when absent
    std::string path;     // begins with '/'
};
bool split_url(std::string const& url, UrlParts& out);

/** The directory portion of a URL's path, without a trailing slash. */
std::string url_directory(std::string const& url);

// ---------------------------------------------------------------------------
// minisign
// ---------------------------------------------------------------------------

/**
 * The decoded form of the signature file that accompanies `latest.json`:
 *
 *   untrusted comment: ...
 *   <base64: 2-byte algorithm || 8-byte key id || 64-byte signature>
 *   trusted comment: ...
 *   <base64: 64-byte signature over (signature || trusted comment)>
 */
struct MinisignSignature {
    std::string algorithm;         // "Ed" or "ED"
    std::string key_id;            // 8 raw bytes
    std::string signature;         // 64 raw bytes
    std::string trusted_comment;   // may be empty
    std::string global_signature;  // 64 raw bytes, may be empty
};

/** Parses a .minisig file's text. Throws Error(SignatureFailure). */
MinisignSignature parse_minisign_signature(std::string const& text);

/** Decodes a base64 public key string ("RW...") into its 32 raw key bytes. */
bool decode_minisign_public_key(std::string_view base64_key, std::string& key_id,
                                std::string& public_key);

/**
 * Verifies `signature` over `message` with `public_key`.
 *
 * When the signature carries a trusted comment, the comment's own signature is
 * verified too, so a forged comment cannot be spliced onto a valid signature.
 */
bool verify_minisign(std::string_view message, MinisignSignature const& signature,
                     std::string const& public_key);

/**
 * NCP v0.11 signature verification.
 *
 * Stricter than `verify_minisign()` in the three ways the protocol requires:
 *
 *   - the algorithm must be `ED`, i.e. the signature covers the BLAKE2b-512
 *     prehash of `latest.json`. A legacy `Ed` signature is rejected unless
 *     `allow_legacy` is set, because signing the file bytes directly is what
 *     lets an attacker republish a forged manifest under a valid signature;
 *   - the trusted comment must exist and its own signature must verify — a
 *     signature file without them cannot bind the namespace;
 *   - `required_namespace`, when non-empty, must appear in the trusted comment.
 *
 * On failure `detail` (when given) receives a one-line reason suitable for a
 * log or an Error message.
 */
bool verify_minisign_v011(std::string_view message, MinisignSignature const& signature,
                          std::string const& public_key, bool allow_legacy,
                          std::string_view required_namespace, std::string* detail);

// ---------------------------------------------------------------------------
// http
// ---------------------------------------------------------------------------

struct HttpResponse {
    long status = 0;
    std::string body;
    std::string effective_url;
};

/**
 * Splits a `Content-Encoding` header value into the transformations it names,
 * in the order the sender applied them, with `identity` and parameters dropped
 * and tokens lowercased. An empty result means the body was not transformed.
 */
std::vector<std::string> parse_content_encodings(std::string_view value);

/**
 * Undoes `Content-Encoding` for a response body that arrives in pieces.
 *
 * Decoding is where the SDK earns the right to advertise `Accept-Encoding: gzip`
 * (src/http.cpp), so it is not a best-effort pass: `push` and `finish` report a
 * failure for a body that is truncated, corrupted, or not the encoding it was
 * labelled with, and the caller is expected to fail the transfer rather than
 * hand the bytes on. zlib validates the gzip CRC32 and ISIZE trailer as part of
 * inflating, and `finish` additionally requires that the stream reached its end.
 *
 * A decoder is single-use per response: `configure` names the encodings, then
 * every body chunk goes through `push`, then `finish` drains the tail.
 */
class ContentDecoder {
public:
    ContentDecoder();
    ~ContentDecoder();
    ContentDecoder(ContentDecoder const&) = delete;
    ContentDecoder& operator=(ContentDecoder const&) = delete;

    /**
     * Prepares the stages for `encodings` (see parse_content_encodings).
     * Returns false, with `detail` naming the offending token, for an encoding
     * this client never offered — which is a server fault, not a client one.
     */
    bool configure(std::vector<std::string> const& encodings, std::string& detail);

    /** Whether any stage was configured, i.e. whether bodies need decoding. */
    bool active() const;

    /** Decodes `size` bytes, appending the readable result to `out`. */
    bool push(char const* data, std::size_t size, std::string& out, std::string& detail);

    /** Completes the stream, appending anything still buffered to `out`. */
    bool finish(std::string& out, std::string& detail);

    /** Total number of decoded bytes handed out so far, for the size cap. */
    std::size_t decoded_bytes() const;

private:
    struct Impl;
    std::unique_ptr<Impl> m_impl;
};

/**
 * How the proxy is spoken to. The scheme of the environment value selects it:
 * `http://` (also the default when no scheme is written), `socks5://` and
 * `socks5h://`. `https://` and `socks4://` proxies do not exist in this build,
 * and are rejected rather than skipped.
 */
enum class ProxyKind { Http, Socks5 };

/**
 * A proxy read from the environment, as `scheme://[user:pass@]host[:port]`.
 *
 * A value that names a transport this build does not speak is rejected by
 * parse_proxy_endpoint() instead of being ignored, because falling back to a
 * direct connection would send the request around a proxy an operator
 * configured on purpose — which is worse than failing.
 */
struct ProxyEndpoint {
    std::string host;     // lowercase, no brackets, no port
    int port = 0;
    std::string user;     // percent-decoded, empty when the URL had no userinfo
    std::string password; // percent-decoded, empty when absent
    std::string source;   // the environment variable the value came from
    ProxyKind kind = ProxyKind::Http;

    /**
     * SOCKS5 only: send the origin host name to the proxy (ATYP 3) instead of
     * resolving it locally first. `socks5h://` sets this, matching curl -- the
     * `h` stands for "host name at the proxy", which keeps DNS off the local
     * resolver entirely.
     */
    bool remote_dns = false;
};

/**
 * Parses one proxy value. The `http://` prefix is optional, a trailing path is
 * ignored, and an empty host or out-of-range port is rejected.
 *
 * `detail` receives a message that names `source`, so a failure reads
 * "the proxy in https_proxy uses the "socks4://" scheme" rather than a bare
 * syntax error the user cannot act on.
 */
bool parse_proxy_endpoint(std::string const& value, std::string const& source,
                          ProxyEndpoint& out, std::string& detail);

/**
 * Whether a `no_proxy` list excludes `host:port`.
 *
 * The list is comma-separated and case-insensitive, `*` bypasses everything, an
 * entry may carry a port, and a leading dot is accepted (and not required) for
 * subdomain matching: "example.com" covers "cdn.example.com" either way.
 */
bool proxy_bypasses(std::string const& no_proxy_list, std::string const& host, int port);

/**
 * Reads one scheme out of a Windows `ProxyServer` registry value.
 *
 * The value is either a single `host:port` (the "same proxy for every
 * protocol" checkbox) or a semicolon-separated `scheme=host:port` list.
 * `out` is empty when the value does not configure `tls`; `detail` is filled
 * when the value cannot be used at all (for example a `socks=` entry, which
 * this build does not speak). Exposed for tests, like the parser above.
 */
bool parse_windows_proxy_server(std::string const& value, bool tls, std::string& out,
                                std::string& detail);

/**
 * Whether a Windows `ProxyOverride` list bypasses `host:port`.
 *
 * The list is semicolon- or comma-separated. Entries are case-insensitive,
 * `<local>` covers single-label host names, and `*` acts as a wildcard within
 * an entry (`127.*`, `*.corp.example`), as the Windows proxy dialog uses it.
 */
bool windows_proxy_bypasses(std::string const& override_list, std::string const& host, int port);

/**
 * Translates a Windows `ProxyOverride` list into a `no_proxy` list understood
 * by the libtorrent fork's `ns_no_proxy` setting.
 *
 * The fork understands `*`, bare domains (and their subdomains) and
 * `host[:port]`, but not arbitrary wildcard patterns or `<local>`; those
 * entries are dropped. The HTTP client applies the full Windows semantics.
 */
std::string windows_proxy_no_proxy(std::string const& override_list);

/**
 * The proxy the environment would use, for `diagnostics()`.
 *
 * "none" when nothing is configured, otherwise
 * `scheme://[user:***@]host:port (from NAME)`, with the scheme spelled out so a
 * support engineer can tell which transport a machine is actually using.
 * A password never appears: it is printed as `***`.
 */
std::string proxy_status_summary();

/**
 * The proxy the *engine* (libtorrent, and therefore every HTTP web seed) should
 * use, read from the same variables the HTTP client reads. Keeping the kind and
 * the DNS side in one struct keeps the call site from having to re-derive them
 * from the raw environment a second time.
 */
struct EngineProxy {
    std::string host;
    int port = 0;
    std::string user;
    std::string password;
    ProxyKind kind = ProxyKind::Http;
    bool remote_dns = false;
};

/**
 * Fills `out` with the proxy the engine should use. Returns false when no proxy
 * is configured, which leaves the engine's proxy settings untouched.
 * `https_proxy` wins over `http_proxy` because libtorrent has one proxy for
 * both schemes and TLS sources are the ones a deployment cares about; a setup
 * that points them at different servers cannot be represented here, and the
 * HTTP client remains the only place that can.
 *
 * `http`, `socks5` and `socks5h` are all understood, and the engine maps each
 * to the matching libtorrent proxy type (including RFC 1929 authentication).
 * A value this build cannot use is reported through `detail` and leaves the
 * engine direct, instead of silently sending traffic around a proxy an operator
 * configured on purpose. `detail` is also where a malformed value is explained.
 */
bool engine_proxy_settings(EngineProxy& out, std::string& detail);

/**
 * The `no_proxy` list, as given in the environment, for the engine's per-web-
 * seed filter.
 *
 * libtorrent's proxy is a session-wide setting, while a Nodestone torrent has
 * one source per host, so the engine applies this list per web seed (see
 * settings_pack::ns_no_proxy in the libtorrent fork).
 */
std::string engine_no_proxy();

/**
 * Where the TLS trust anchors came from.
 *
 * "certificate verify failed" cannot be diagnosed without knowing which sources
 * were consulted: a machine whose profile could not be loaded has fewer anchors
 * than one that merely carries an old store, and the two need different fixes.
 */
struct TrustAnchorCounts {
    bool default_paths_ok = false;
    int default_paths = 0;
    bool machine_root_opened = false;
    int machine_root = 0;
    int machine_root_seen = 0;
    unsigned long machine_root_error = 0;
    bool user_root_opened = false;
    int user_root = 0;
    int user_root_seen = 0;
    unsigned long user_root_error = 0;
    int ca_bundle = 0;
    int dll_bundle = 0;
    int ssl_cert_file = 0;
};

/** The counts plus the paths that were actually consulted, for diagnostics. */
struct TrustAnchorReport {
    TrustAnchorCounts counts;
    std::string ca_bundle_path;
    std::string dll_bundle_path;
    std::string ssl_cert_file_path;
};

/**
 * A minimal blocking HTTP client. Redirects are followed, the response is size
 * capped, and a non-2xx status is reported through `status` rather than an
 * exception so callers can distinguish "404 on one mirror" from "offline".
 */
class HttpClient {
public:
    HttpClient();
    ~HttpClient();
    HttpClient(HttpClient const&) = delete;
    HttpClient& operator=(HttpClient const&) = delete;

    /** Sets the user agent and per-request timeouts. */
    void configure(std::string user_agent, int connect_timeout_seconds,
                   int total_timeout_seconds, std::int64_t max_body_bytes);

    /**
     * Builds the TLS context if it has not been built yet and reports where its
     * trust anchors came from. For diagnostics: never throws, and a store that
     * could not be opened shows up as zero counts with the platform error.
     */
    TrustAnchorReport trustAnchors();

    /**
     * The total per-request timeout in force, and a way to override it for the
     * duration of one class of requests.
     *
     * The metadata fetches want a much shorter budget than a manifest or
     * `.torrent` download, and they run under the client's lock, so the caller
     * saves the configured value and restores it when the request returns.
     */
    int total_timeout_seconds() const;
    void set_total_timeout_seconds(int seconds);

    /**
     * Performs a GET. Throws Error(SourceUnreachable) on transport failure and
     * Error(Cancelled) when `cancel` trips mid-flight.
     *
     * `cancel` is polled from the same thread that runs this call: the hop is
     * driven in short slices rather than as one `io_context::run()`, so a hung
     * DNS lookup or a TLS handshake against a black-holed peer returns control
     * within about 50 ms instead of at the request timeout. There is no
     * background io thread, so a caller must not block its own thread harder
     * than that if it expects the cancel to be seen promptly.
     */
    HttpResponse get(std::string const& url, CancellationToken const& cancel = CancellationToken{});

    /**
     * Downloads `url` into `target_path`, reporting progress. The file is
     * written atomically. Returns false when the server answered non-2xx.
     *
     * Throws Error(Cancelled) when `cancel` trips or when `on_progress` returns
     * false; in both cases the partial `.part` file is removed first, so an
     * aborted download never leaves a half-written file behind. The token is
     * observed by the same in-hop polling `get()` uses.
     */
    bool download_to_file(std::string const& url, std::string const& target_path,
                          std::function<bool(std::int64_t, std::int64_t)> const& on_progress,
                          CancellationToken const& cancel = CancellationToken{});

    /**
     * Makes every request observe a client-wide shutdown flag in addition to
     * its cancellation token, so blocking calls return promptly on shutdown.
     * The pointer must outlive this object.
     */
    void set_stop_flag(std::atomic<bool> const* stop);

private:
    struct Impl;
    std::unique_ptr<Impl> m_impl;
};

// ---------------------------------------------------------------------------
// manifest
// ---------------------------------------------------------------------------

/** One `assets.*[hash].delivery` variant. */
struct Delivery {
    enum class Kind { Integrated, Url, Magnetic };
    Kind kind = Kind::Integrated;
    /**
     * "torrent" or "raw_file", derived from the container the delivery was
     * found in — never read from the JSON. NCP v0.11 removed the `type` field
     * from `delivery.integrated` precisely so a manifest cannot claim a payload
     * is something other than what the container says it is.
     */
    std::string integrated_type;
    /** Decoded `integrated.payload`. */
    std::string payload;
    /** Candidate URLs from `delivery.url`. */
    std::vector<std::string> urls;
    /** The full magnet link. */
    std::string magnet;
};

struct TorrentEntry {
    std::string torrenthash;
    Delivery delivery;
};

/** One entry of the v0.11 `assets.direct_file` container. */
struct DirectFileEntry {
    /** 64 lowercase hex characters: whole-file SHA-256. */
    std::string sha256;
    /** Payload size when the manifest publishes one, else -1. */
    std::int64_t size = -1;
    Delivery delivery;
};

/** The parsed and verified content of a `latest.json`. */
struct Manifest {
    /** `filetype`: "nscl/v0.11", or "nscl" for a pre-v0.11 document. */
    std::string filetype;
    std::string namespace_id;
    long long revision = 0;
    std::string generated_by;
    std::string generate_date;

    /** True when the document is NCP v0.11: `nsci` present, split containers. */
    bool v011 = false;

    /**
     * v0.11 only: `"sha256:<64 hex>"`, the whole-file digest of the entry-index
     * document that carries the NSFID mapping. Empty for a v0.10 manifest,
     * which publishes the mapping inline in `raw_kv`.
     */
    std::string nsci;

    /**
     * The raw NSFID -> target-hash mapping. For a v0.10 manifest this comes
     * from the document itself; for v0.11 it is empty until the referenced
     * entry-index document has been fetched and verified (see
     * `parse_nsci_document()`).
     */
    std::map<std::string, std::string> raw_kv;

    /** torrenthash -> entry, from `assets.torrents`. */
    std::map<std::string, TorrentEntry> torrents;
    /** v0.11: sha256 -> entry, from `assets.direct_file`. */
    std::map<std::string, DirectFileEntry> direct_files;

    /** The source URL this manifest came from, for diagnostics. */
    std::string source_url;
};

/** Parses `latest.json`. Throws Error(ManifestRejected) on malformed input. */
Manifest parse_manifest(std::string const& json);

/**
 * The entry-index document a v0.11 manifest points at with `nsci`.
 *
 * Its bytes are verified against the digest the manifest published, so an
 * attacker who can serve the document but not sign the manifest cannot inject
 * entries.
 */
struct NsciDocument {
    /** 64 lowercase hex characters: the digest the bytes were verified under. */
    std::string sha256;
    /** `revision` when the document carries one, else -1. */
    long long revision = -1;
    /** NSFID -> target hash (torrent v2 info-hash or whole-file SHA-256). */
    std::map<std::string, std::string> raw_kv;
};

/** Parses an entry-index document. Throws Error(ManifestRejected). */
NsciDocument parse_nsci_document(std::string const& json);

// ---------------------------------------------------------------------------
// store (SQLite)
// ---------------------------------------------------------------------------

/** The cached NSFID -> torrent mapping, plus the expansion state. */
struct NsciRow {
    std::string nsfid;
    std::string torrenthash;
    std::string rel_path;
    std::string orig_url;
};

/**
 * The `.nodestone` on-disk state: a SQLite database plus the torrent files.
 *
 * All writes that must stay consistent (updating `nsci_cache` while flipping
 * `torrents_state.is_expanded`) are issued inside a single transaction.
 */
class Store {
public:
    /** Opens (creating if needed) `<root>/cache/nsci.db`. */
    explicit Store(std::string root);
    ~Store();
    Store(Store const&) = delete;
    Store& operator=(Store const&) = delete;

    std::string const& root() const { return m_root; }
    std::string torrents_dir() const;
    std::string torrent_path(std::string const& torrenthash) const;

    // -- meta_state -------------------------------------------------------
    std::optional<std::string> get_meta(std::string const& key);
    void set_meta(std::string const& key, std::string const& value);
    /** The cached manifest revision, or -1 when nothing is cached yet. */
    long long get_revision();
    /** Writes the revision plus the time it was fetched. */
    void set_revision(long long revision);

    // -- torrents_state ---------------------------------------------------
    bool is_expanded(std::string const& torrenthash);
    void mark_expanded(std::string const& torrenthash);
    /** Every torrenthash with `is_expanded == 0`. */
    std::vector<std::string> unexpanded_torrents();

    /** Every torrenthash the store still knows about, expanded or not. */
    std::vector<std::string> torrent_hashes();

    // -- nsci_cache -------------------------------------------------------
    std::optional<NsciRow> lookup(std::string const& nsfid);

    /**
     * Applies a freshly fetched manifest: replaces the `raw_kv` mapping, drops
     * every cache row and torrent state that is no longer referenced, and
     * records the new revision — all in one transaction.
     *
     * Returns the torrent hashes whose on-disk `.torrent` files became
     * unreferenced, so the caller can delete them asynchronously.
     */
    std::vector<std::string> apply_manifest(Manifest const& manifest);

    /**
     * Records the files an expanded torrent contributes. `rows` are written
     * and the torrent is flagged as expanded in the same transaction.
     */
    void record_expansion(std::string const& torrenthash, std::vector<NsciRow> const& rows);

    // -- v0.11 entry-index documents --------------------------------------

    /**
     * Replaces the entire `nsci_cache` with `kv` (NSFID -> target hash).
     *
     * v0.11 makes the published mapping authoritative: an entry that is no
     * longer in it must stop resolving, so this is a replace rather than an
     * upsert. Expansion bookkeeping (`rel_path`/`orig_url` for torrents already
     * on disk) is preserved for targets that survive, and dropped for the rest.
     */
    void replace_nsci(std::map<std::string, std::string> const& kv);

    /** Cached entry-index document bytes for `sha256`, or "" when absent. */
    std::string nsci_document(std::string const& sha256);
    /** Stores the verified bytes of an entry-index document. */
    void cache_nsci_document(std::string const& sha256, std::string_view bytes);

    // -- direct files ------------------------------------------------------

    /** Bookkeeping for one `assets.direct_file` payload kept on disk. */
    struct DirectFileState {
        std::string sha256;      // 64 lowercase hex characters
        std::int64_t size = 0;
        std::string local_path;
        std::int64_t last_used_at = 0;
    };

    std::optional<DirectFileState> direct_file_state(std::string const& sha256);
    void set_direct_file_state(DirectFileState const& state);
    /** Drops bookkeeping for every direct file outside `keep`. Returns removed hashes. */
    std::vector<std::string> prune_direct_files(std::set<std::string> const& keep);

private:
    struct Impl;
    std::unique_ptr<Impl> m_impl;
    std::string m_root;
};

// ---------------------------------------------------------------------------
// Minecraft version metadata (extra verification, seedVersion)
// ---------------------------------------------------------------------------

/**
 * One file a Minecraft version needs, as its own metadata describes it.
 *
 * `kind` names where the file belongs in a launcher's layout:
 *   "client"      — `versions/<id>/<id>.jar`
 *   "library"     — `libraries/<path>`
 *   "native"      — an extracted native, kept for completeness, never seeded
 *   "asset"       — `assets/objects/<ab>/<hash>`
 *   "asset_index" — `assets/indexes/<id>.json`
 */
struct MetadataFile {
    std::string kind;
    /** Origin URL exactly as the metadata document spells it. */
    std::string url;
    /** Path below the game directory, '/' separated. */
    std::string path;
    /** Lowercase hex SHA-1; empty when the document publishes no hash. */
    std::string sha1;
    /**
     * Lowercase hex SHA-256, when the document publishes one.
     *
     * Mojang's and BMCLAPI's documents normally carry SHA-1 only; a mirror that
     * also publishes SHA-256 gets the stronger digest checked instead. Kept as
     * its own field so that "the document has no hash" and "the document has a
     * hash this SDK cannot check" stay distinguishable.
     */
    std::string sha256;
    std::int64_t size = -1;
};

/**
 * The verifiable part of one Minecraft version: its client jar, its asset
 * index, the libraries and natives selected for this platform, and every asset
 * object the index names.
 *
 * Parsing applies the version document's `rules` for the platform this SDK was
 * built for, so a document written on Linux and read on Windows (or the other
 * way round) selects the same libraries a launcher would.
 */
struct VersionMetadata {
    std::string id;
    /** URL of the version's asset index, as the version document named it. */
    std::string asset_index_url;
    std::vector<MetadataFile> files;

    /** Index by lowercased URL and by lowercased basename; see `rebuild_index`. */
    std::map<std::string, std::size_t> by_url;
    std::map<std::string, std::vector<std::size_t>> by_basename;

    /**
     * The identity of the file a URL names, or nothing when this version does
     * not describe it.
     *
     * The lookup is mirror tolerant: an exact URL hit wins, otherwise the URL's
     * path is matched against the metadata paths by trailing segments. A file
     * fetched from `bmclapi2.bangbang93.com/assets/ab/<hash>` therefore still
     * verifies against a Mojang asset index, because both end in `ab/<hash>`.
     */
    std::optional<MetadataFile> find_by_url(std::string const& url) const;
    /** Same, for a path below the game directory. */
    std::optional<MetadataFile> find_by_path(std::string const& path) const;

    /** Rebuilds the lookup indexes; call after adding files by hand. */
    void rebuild_index();
};

/**
 * Parses a launcher's `versions/<id>/<id>.json`, applying its `rules` for this
 * platform. Throws Error(InvalidArgument) when the document is not usable.
 */
VersionMetadata parse_version_document(std::string const& json);
/**
 * Parses `mc/game/version_manifest_v2.json` into a version id -> document URL
 * map. Throws Error(ManifestRejected) when the document is not usable.
 */
std::map<std::string, std::string> parse_version_manifest(std::string const& json);
/**
 * Adds the asset objects named by an asset index (`assets/indexes/<id>.json`).
 * Throws Error(InvalidArgument) when the index is not usable.
 */
void apply_asset_index(VersionMetadata& metadata, std::string const& asset_index_json);

/** The host platform as version documents spell it ("windows", "linux", "osx"). */
std::string host_os_name();
/** The host architecture as version documents spell it ("x86", "x86_64", "arm64"). */
std::string host_os_arch();

// ---------------------------------------------------------------------------
// torrent engine (libtorrent)
// ---------------------------------------------------------------------------

/** One file, as recovered from an expanded BitTorrent v2 file tree. */
struct TorrentFileEntry {
    int file_index = -1;
    /**
     * The raw file tree path below the torrent, i.e. `<host>/<sub/path>`,
     * stored exactly as the packer wrote it (percent-decoded, unsanitized).
     * This is what `nsci_cache.rel_path` holds.
     */
    std::string rel_path;
    /**
     * The origin URL of this file, one per entry of `info["ns-schemes"]`
     * (defaulting to HTTPS). These are the URLs whose NSFIDs index this file.
     */
    std::vector<std::string> orig_urls;
    /** `url:<Base64(normalize_url(orig_url))>`, parallel to `orig_urls`. */
    std::vector<std::string> nsfids;
    std::int64_t size = 0;
    /** True for BEP 47 padding files, which carry no payload. */
    bool pad_file = false;
    /** Where this file lives on disk under the save path ("" for pad files). */
    std::string local_path;
};

/** What `TorrentEngine::inspect()` recovered from a .torrent file. */
struct TorrentInspection {
    /** Lowercase hex v2 info-hash; the protocol's "torrenthash"/Target Hash. */
    std::string torrenthash;
    std::string name;
    /** Every file in the torrent, including pad files. */
    std::vector<TorrentFileEntry> files;
    std::int64_t total_size = 0;
};

/**
 * Rejects file tree paths that cannot be stored safely on every supported
 * platform, and paths that collide once case-folded. Throws TorrentInvalid.
 */
void validate_torrent_file_paths(std::string const& torrent_file,
                                 std::vector<TorrentFileEntry> const& files);

/**
 * Works out where a downloaded torrent's files are expected on disk and whether
 * they are all there.
 *
 * `download_dir` is the client's download directory; the paths in the result are
 * absolute and built exactly like the destinations `downloadFiles()` hands to
 * libtorrent, so the plan describes where this SDK's own downloader wrote the
 * payload. Pure: it stats files but opens no session and uses no network.
 */
SeedPlan build_seed_plan(TorrentInspection const& inspection, std::string const& download_dir);

/** One file the caller wants from a torrent, and where it should land. */
struct WantedFile {
    int file_index = -1;
    /**
     * Absolute destination. When empty, the file keeps the layout the torrent
     * itself describes, under the session's save path.
     */
    std::string target_path;
};

/**
 * One torrent's share of a parallel batch.
 *
 * This carries everything `add()` needs, not just the torrent hash: the engine
 * owns the add/prioritize sequence so that only `max_active` torrents are ever
 * in the session at once. Adding all of them up front would defeat the limit —
 * libtorrent would happily run every one of them against its own
 * `active_limit`/`connections_limit`, and `max_web_seed_connections` is a
 * per-torrent budget, so the aggregate HTTP load would scale with the batch
 * size rather than with the concurrency the caller asked for.
 *
 * `already_added` decides how a group joins the session: false means `add()`
 * (the normal batch path), true means `prioritize()`, which is what the
 * single-group `wait_for()` path and a re-used torrent need — adding a torrent
 * the session still holds is rejected by libtorrent as a duplicate.
 */
struct WaitGroup {
    std::string torrenthash;
    /** Path to the .torrent that `add()` must read; unused when already added. */
    std::string torrent_file;
    std::string save_path;
    std::vector<WantedFile> wanted;
    /** Payload bytes this group must produce, as the caller counted them. */
    std::int64_t expected_total = 0;
    /** Label for Progress::current_nsfid while this group drives the batch. */
    std::string nsfid;
    /**
     * True when the caller has already put this torrent into the session, so
     * `wait_for_all` must only reprioritise it. Re-adding a torrent the session
     * still holds would be rejected by libtorrent as a duplicate, and the
     * single-group `wait_for()` path relies on this to stay a pure wait.
     */
    bool already_added = false;
};

/** Result of waiting on one group; code == Ok means its files are on disk. */
struct WaitOutcome {
    ErrorCode code = ErrorCode::Ok;
    std::string message;
    /**
     * True when this call added the torrent to the session, so the caller knows
     * a failed group needs removing rather than merely forgetting about it.
     */
    bool added = false;
};

/**
 * A snapshot of one torrent's seeding activity.
 *
 * `state` is a coarse, stable classification callers can switch on:
 *   0 = checking (hashing existing data), 1 = downloading (still completing),
 *   2 = seeding (complete, serving peers), 3 = finished (complete, idle),
 *   4 = stalled (no peers / no progress), 5 = error.
 */
struct TorrentSeedState {
    std::string torrenthash;
    std::string name;
    int state = 0;
    float progress = 0.0f;
    std::int64_t total_size = 0;
    std::int64_t total_done = 0;
    std::int64_t total_upload = 0;
    std::int64_t total_download = 0;
    double upload_rate = 0.0;
    double download_rate = 0.0;
    int num_peers = 0;
    int num_seeds = 0;
    int num_complete = 0;
};

/**
 * Where a link cost comes from.
 *
 * The engine only ever polls this on its own tick thread, so an implementation
 * may be slow but must not block forever and must not throw: anything other
 * than a definite answer becomes `NetworkCost::Unknown`, which fails open.
 */
class NetworkCostSource {
public:
    virtual ~NetworkCostSource() = default;

    /** Probes the cost of the link right now. */
    virtual NetworkCost probe() = 0;
};

/** A source that always answers the same way: the seam unit tests use. */
class StaticNetworkCostSource final : public NetworkCostSource {
public:
    explicit StaticNetworkCostSource(NetworkCost cost = NetworkCost::Unknown);

    NetworkCost probe() override;

    /** Changes the answer, so one test can walk a link from metered to not. */
    void set(NetworkCost cost);

private:
    NetworkCost m_cost;
};

/**
 * The platform probe, or null when this platform has none.
 *
 * Windows returns a source backed by the Network List Manager; every other
 * platform returns null, because there is no cost signal without pulling in
 * D-Bus, and the SDK does not take dependencies for this. Launchers on those
 * platforms report the cost through `Client::setNetworkCost()`.
 */
std::unique_ptr<NetworkCostSource> make_platform_network_cost_source();

/**
 * The upload rate limit the session should run at.
 *
 * A spent daily budget wins over everything: 1 B/s keeps the connection up
 * without moving payload. On a metered link the policy decides, and only the
 * two extremes exist because throttling is not a policy — a rate of 1 B/s
 * cannot complete a handshake, so it only wastes a connection.
 */
std::int64_t effective_upload_rate(UploadLimits const& limits, bool budget_spent,
                                   NetworkCost cost, UploadPolicy const& policy);

/** Stable lowercase name for logs and diagnostics: "unknown", "unmetered", "metered". */
char const* network_cost_name(NetworkCost cost) noexcept;

/**
 * Which torrents seeding must be off for right now.
 *
 * Owns the record of torrents *it* paused, so restoring never resurrects a seed
 * the launcher paused on purpose.
 */
class SeedGate {
public:
    /**
     * Why seeding is refused, or null when it is allowed.
     *
     * Only the link cost can refuse. A spent daily budget deliberately keeps
     * the older behaviour -- connections stay up at 1 B/s until UTC midnight --
     * because that is what the upload-budget contract promises callers.
     */
    static char const* refusal(NetworkCost cost, UploadPolicy const& policy);

    /** Records `torrenthashes` as paused by this gate, returning how many were. */
    std::size_t remember(std::set<std::string> const& torrenthashes);

    /** Stops tracking one torrent (it was removed); true when it was tracked. */
    bool forget(std::string const& torrenthash);

    /** Stops tracking everything, e.g. when the engine is re-created. */
    void clear();

    /** The hashes this gate paused. */
    std::set<std::string> const& paused() const;

private:
    std::set<std::string> m_paused;
};

/**
 * A single libtorrent session shared by one `Client`.
 *
 * The engine is a thin, deliberately small wrapper: it adds torrents, restricts
 * them to the files the caller actually asked for, waits for completion, and
 * reports progress. All of the NCP-specific URL construction lives inside the
 * patched libtorrent (see `docs/libtorrent-patch.md`), so nothing here has to
 * know about `ns-schemes` or `ns-mirrors`.
 */
class TorrentEngine {
public:
    TorrentEngine();
    ~TorrentEngine();
    TorrentEngine(TorrentEngine const&) = delete;
    TorrentEngine& operator=(TorrentEngine const&) = delete;

    /**
     * Starts the session and binds a listen port in
     * [`options.listen_port_start`, `options.listen_port_end`].
     *
     * A Nodestone client talks HTTP to web seeds, so the session needs a
     * *valid* listen interface — an empty `listen_interfaces` would disable
     * networking entirely. The port is only used for peer connections.
     */
    void start(ClientOptions const& options, std::string const& state_dir);
    /** Pauses, saves session state, and destroys the session. Idempotent. */
    void stop();

    /** Reads a .torrent file's v2 info-hash and file tree without adding it. */
    TorrentInspection inspect(std::string const& torrent_file) const;

    /**
     * Adds `torrent_file` to the session, saving payload under `save_path`,
     * with only `wanted` files at download priority. Files carrying a
     * `target_path` are written exactly there.
     */
    void add(std::string const& torrenthash, std::string const& torrent_file,
             std::string const& save_path, std::vector<WantedFile> const& wanted);

    /** Adjusts which files of an already-added torrent are wanted. */
    void prioritize(std::string const& torrenthash, std::string const& save_path,
                    std::vector<WantedFile> const& wanted);

    /**
     * Blocks until every wanted file of `torrenthash` is complete.
     *
     * `on_progress` is invoked periodically and may return false to abort, in
     * which case Error(Cancelled) is thrown. Throws Error(DownloadFailed) or
     * Error(TorrentInvalid) if the torrent cannot make progress.
     */
    void wait_for(std::string const& torrenthash, std::vector<WantedFile> const& wanted,
                  ProgressCallback const& on_progress,
                  CancellationToken const& cancel, std::string const& current_nsfid,
                  std::int64_t expected_total);

    /**
     * Waits for many torrents at once, polling them from this one thread.
     *
     * At most `max_active` groups are in flight; a group that finishes makes
     * room for the next. A group is "in flight" once it has been added (or
     * prioritized) and is still transferring, so the session never holds more
     * than `max_active` simultaneous downloads. `max_active <= 0` means no
     * limit — every group joins the session immediately.
     *
     * Progress is aggregated: `files_done_base`/`bytes_done_base` are added to
     * the live counters, and `bytes_total`/`files_total` are the batch-wide
     * totals the caller already knows. `Progress::current_nsfid` names the
     * first still-pending group, since one `Progress` cannot describe several
     * torrents at once.
     *
     * Returns one outcome per group, in the input order — including groups that
     * never got a slot. Cancellation is reported as a Cancelled outcome for the
     * groups that were still pending, not as a throw, so the caller can record
     * per-file failures and keep the bookkeeping for the groups that did
     * finish. A group whose `add()` throws is reported as a failed outcome and
     * consumes no slot.
     */
    std::vector<WaitOutcome> wait_for_all(std::vector<WaitGroup> const& groups, int max_active,
                                          int files_done_base, int files_total,
                                          std::int64_t bytes_done_base, std::int64_t bytes_total,
                                          ProgressCallback const& on_progress,
                                          CancellationToken const& cancel);

    /** Fills the aggregate swarm fields of `progress` from the session. */
    void fill_aggregate(Progress& progress) const;

    /**
     * Resolves a magnet link into a complete `.torrent` and returns its bytes.
     *
     * This is the last-resort delivery path: the swarm has to hand over the
     * metadata dictionary first, from which libtorrent can then synthesise a
     * torrent file (including the `piece layers` a v2 torrent needs). Throws
     * Error(TorrentUnavailable) if the metadata never arrives.
     */
    std::string fetch_torrent_from_magnet(std::string const& magnet, int timeout_seconds,
                                          CancellationToken const& cancel);

    /** The libtorrent version this SDK was built against. */
    static std::string libtorrent_version();

    /**
     * The proxy the engine's web-seed traffic goes through, as
     * `host:port[(authenticated)]`, or "none" when the engine runs direct.
     *
     * Only meaningful once `start()` has run. When a proxy is configured in the
     * environment but cannot be used, this is "none" and `proxy_problem()`
     * says why — the engine never silently pretends it is proxied.
     */
    std::string proxy_summary() const;

    /** Why the engine is not using the configured proxy, empty when fine. */
    std::string proxy_problem() const;

    /** Removes a torrent from the session. Unknown hashes are ignored. */
    void remove(std::string const& torrenthash);

    // -- seeding -----------------------------------------------------------

    /**
     * Adds `torrent_file` to the session as a seed: every file is wanted, the
     * save path is either an explicit absolute directory (`save_path`) or the
     * directory that already holds the payload (`content_path`), and the torrent
     * is brought up to a fully-checked, complete state ready to serve peers.
     *
     * Unlike `add()`, nothing is restricted to a subset, so the whole torrent is
     * verified against the bytes on disk and then uploaded. Trackers from the
     * options and, when `options.enable_dht` is set, the DHT are both used so the
     * seed can be discovered the same way any other client finds it.
     *
     * If `content_path` names the payload itself (the file, for a single-file
     * torrent, or the directory for a multi-file one), the save path and the
     * on-disk name are taken from it; otherwise `save_path` + the torrent's own
     * name is assumed. Returns the v2 info-hash of the seeded torrent.
     */
    std::string seed(std::string const& torrent_file, std::string const& save_path,
                     std::string const& content_path, bool* resumed = nullptr);

    /**
     * Adds `torrent_file` as a seed whose files live where the caller says.
     *
     * This is what `Client::seedVersion()` uses: a Minecraft version's files are
     * spread over `versions/`, `libraries/` and `assets/objects/`, so each
     * wanted file carries its own absolute `target_path` and the torrent's own
     * layout is not used at all. Files whose index appears in `absent` are in
     * the torrent but not on this machine; they are marked do-not-download, which
     * keeps the torrent in the session (so it can still serve the pieces it has)
     * without libtorrent creating empty placeholders for them.
     *
     * Nothing is copied or linked: the files stay where the launcher already
     * put them, and the torrent only reads them.
     */
    std::string seed_mapped(std::string const& torrent_file, std::string const& save_path,
                            std::vector<WantedFile> const& present,
                            std::vector<int> const& absent, bool* resumed = nullptr);

    /** A status snapshot for one seeded torrent. Unknown hashes throw. */
    TorrentSeedState seed_status(std::string const& torrenthash);

    /** Pauses a seeded torrent so it stops serving peers but stays loaded. */
    void pause_seed(std::string const& torrenthash);

    /** Resumes a paused torrent and keeps the auto-manager from re-pausing it. */
    void resume_seed(std::string const& torrenthash);

    /**
     * Performs one bounded service cycle: drains alerts and, when the torrent
     * has not started seeding yet, waits up to `run_for_ms` for it to finish the
     * initial hash check. Returns the resulting status. This is what a daemon
     * ticks on so it never blocks the whole loop on a single torrent.
     */
    TorrentSeedState seed_service(std::string const& torrenthash, int run_for_ms);

    // -- upload budget -----------------------------------------------------

    /**
     * Sets the upload budget and applies the rate limit to the running session
     * immediately. Launchers call this from a settings dialog, so it must be
     * safe to call at any time, including while seeding.
     */
    void set_upload_limits(UploadLimits const& limits);

    /**
     * Applies the session-level half of `ClientOptions` to a running session.
     *
     * `Client::setOptions()` exists so a launcher's settings dialog can change
     * these without recreating the client, which would drop every torrent. Only
     * fields libtorrent can change at runtime belong here; the listening
     * interface and the state directory are fixed at `start()` and are rejected
     * by the caller instead.
     */
    void apply_options(ClientOptions const& options);

    /** Makes blocking waits observe a client-wide shutdown flag as well. */
    void set_stop_flag(std::atomic<bool> const* stop);

    UploadLimits upload_limits() const;

    /**
     * Rolls the UTC day over when it changed, folds the session's upload delta
     * into the day's counter, persists it, and throttles the session once the
     * daily budget is spent.
     *
     * Cheap enough to call on every progress/service tick; that is exactly what
     * a launcher's seeding loop and this SDK's download loop do. Returns the
     * payload bytes uploaded today.
     */
    std::int64_t service_upload_budget();

    /** Payload bytes uploaded today, without re-sampling the session. */
    std::int64_t uploaded_today() const;

    // -- network cost and upload policy ------------------------------------

    /** Replaces the policy and re-evaluates what the session may upload. */
    void set_upload_policy(UploadPolicy const& policy);

    UploadPolicy upload_policy() const;

    /** Declares the link cost, overriding (and stopping) detection. */
    void set_network_cost(NetworkCost cost);

    NetworkCost network_cost() const;

    /**
     * Re-probes the cost when detection is on and the last probe is older than
     * `kNetworkCostProbeIntervalSeconds`. Called from the upload-budget tick, so
     * a stalled or absent probe can never block a caller.
     */
    void refresh_network_cost();

    /** How many torrents are paused because of the upload policy, not the user. */
    std::size_t policy_paused_count() const;

private:
    /** Fills aggregate swarm counters (peers, rates, totals) into `out`. */
    void fill_swarm_stats(Progress& out);

    struct Impl;
    std::unique_ptr<Impl> m_impl;
};

} // namespace detail
} // namespace nodestone

#endif /* NODESTONE_INTERNAL_H */
