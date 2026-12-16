/*
 * Nodestone Client SDK — support code for the end-to-end test.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Two things the e2e test needs that a real deployment would get from the
 * outside world:
 *
 *   - an HTTP origin to download from, so the SDK's web seeds and manifest
 *     fetching have somewhere to talk to. Several independent servers are used
 *     so the test can tell "official source" apart from "mirror" and prove that
 *     each file was requested from the host it belongs to.
 *
 *   - a minisign key pair, so `latest.json` can actually be signed and the
 *     client's verification path is the real one rather than a bypass.
 *
 *   - an HTTP tracker, so two clients in this process can find each other and
 *     the peer-to-peer path can be proven without a web seed, the DHT or the
 *     internet being involved at all.
 *
 * Everything here is deliberately independent of the SDK's own helpers: the
 * test must not pass because the code under test agrees with itself.
 */

#ifndef NODESTONE_TEST_SUPPORT_H
#define NODESTONE_TEST_SUPPORT_H

#include <atomic>
#include <chrono>
#include <cstdint>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace nodestone_test {

// ---------------------------------------------------------------------------
// A tiny HTTP/1.1 origin server
// ---------------------------------------------------------------------------

/**
 * How the fixture server encodes the responses it can safely encode.
 *
 * The mode is process-wide state on a server that lives for the whole run, so
 * the cases that use it restore it; see CompressionGuard in e2e_test.cpp.
 */
enum class Compression {
    off,
    /** gzip, as a real mirror does for a client that offered it. */
    gzip,
    /** gzip with the trailer cut off: a body that claims to be whole. */
    gzip_truncated,
};

/**
 * Serves a directory over HTTP on 127.0.0.1, on an ephemeral port.
 *
 * Supports single `Range` requests (web seeds issue those) and closes the
 * connection after one response, so no keep-alive state has to be maintained.
 * Every request path is recorded, which is how the test inspects the URLs the
 * SDK actually produced.
 */
class HttpServer {
public:
    HttpServer();
    ~HttpServer();
    HttpServer(HttpServer const&) = delete;
    HttpServer& operator=(HttpServer const&) = delete;

    /** Binds an ephemeral port and starts serving `root`. Throws on failure. */
    void start(std::string root);
    void stop();

    int port() const { return m_port; }
    /** The origin, e.g. `http://127.0.0.1:54321`, with no trailing slash. */
    std::string base() const;

    /** Snapshot of the request paths seen so far, in arrival order. */
    std::vector<std::string> request_log() const;
    void clear_log();
    bool saw_path(std::string const& path) const;
    int count_path(std::string const& path) const;

    /**
     * Serves whole-file responses gzip-encoded when the request advertises
     * `Accept-Encoding: gzip` -- the way a real mirror does, which is the only
     * way to exercise the decode path end to end.
     *
     * A range request is never compressed, because the byte range a client asks
     * for addresses the resource and not its stored form.
     */
    void set_compression(Compression mode) { m_compress = mode; }
    Compression compression() const { return m_compress.load(); }
    /**
     * Trickles responses whose request path starts with `prefix`: the head is
     * sent at once and each body chunk waits `delay` first. Other paths and a
     * zero chunk size keep the normal whole-response behavior.
     */
    void set_chunked_response(std::string prefix, std::size_t chunk_bytes,
                              std::chrono::milliseconds delay);
    /**
     * Answers the next `failures` requests whose path starts with `prefix`
     * with `status` (and optional Retry-After) instead of serving the file.
     * Used to prove transient HTTP failures are retried and permanent ones are
     * not.
     */
    void set_transient_status(std::string prefix, int failures, unsigned status,
                              std::string retry_after = {});
    /** The Accept-Encoding header of the last request, or "" when absent. */
    std::string last_accept_encoding() const;

private:
    void accept_loop();
    void handle_connection(std::uintptr_t socket_handle);
    void record(std::string const& path);

    std::string m_root;
    int m_port = 0;
    std::uintptr_t m_listener = static_cast<std::uintptr_t>(-1);
    std::atomic<bool> m_stopping{false};
    std::atomic<Compression> m_compress{Compression::off};
    std::thread m_thread;
    std::vector<std::string> m_log;
    mutable std::mutex m_mutex;
    std::string m_last_accept_encoding;
    std::string m_chunk_prefix;
    std::size_t m_chunk_bytes = 0;
    std::chrono::milliseconds m_chunk_delay{0};
    std::string m_transient_prefix;
    int m_transient_remaining = 0;
    unsigned m_transient_status = 0;
    std::string m_transient_retry_after;
};

/**
 * A forwarding HTTP proxy, so the engine's proxy path is exercised for real.
 *
 * It only speaks what an HTTP proxy must for plain (non-TLS) traffic: it
 * accepts absolute-form requests, `GET http://host:port/path HTTP/1.1`, and
 * relays them to the named origin. That is exactly the shape libtorrent uses
 * for a web seed behind `settings_pack::proxy_type = http`, so a request that
 * arrives here proves the engine actually went through the proxy rather than
 * connecting directly.
 *
 * CONNECT is refused on purpose: the fixture's web seeds are plain HTTP, and
 * refusing makes an accidental TLS path visible instead of silently working.
 */
class HttpProxy {
public:
    HttpProxy();
    ~HttpProxy();
    HttpProxy(HttpProxy const&) = delete;
    HttpProxy& operator=(HttpProxy const&) = delete;

    /** Binds an ephemeral port and starts serving. Throws on failure. */
    void start();
    void stop();

    int port() const { return m_port; }
    /** `http://127.0.0.1:<port>`, the value to export as `http_proxy`. */
    std::string base() const;

    /**
     * Requires `Proxy-Authorization: Basic base64(user:password)` on every
     * request, answering 407 otherwise. Empty user disables the check.
     */
    void set_auth(std::string user, std::string password);

    /** Absolute URLs (`http://host:port/path`) seen so far, in arrival order. */
    std::vector<std::string> request_log() const;
    void clear_log();
    bool saw_url_containing(std::string const& fragment) const;
    int count_containing(std::string const& fragment) const;
    /** How many requests carried a well-formed Proxy-Authorization header. */
    int authorized_requests() const;

private:
    void accept_loop();
    void handle_connection(std::uintptr_t socket_handle);
    std::string relay(std::string const& request);

    int m_port = 0;
    std::uintptr_t m_listener = static_cast<std::uintptr_t>(-1);
    std::atomic<bool> m_stopping{false};
    std::thread m_thread;
    std::vector<std::string> m_log;
    mutable std::mutex m_mutex;
    std::string m_user;
    std::string m_password;
    int m_authorized = 0;
};

// ---------------------------------------------------------------------------
// A minimal SOCKS5 proxy
// ---------------------------------------------------------------------------

/**
 * A SOCKS5 (RFC 1928) proxy with optional username/password auth (RFC 1929),
 * so the proxy path is exercised for real rather than assumed.
 *
 * It records every CONNECT it is asked for. A fetch that completes while
 * leaving this log empty proves the client ignored the proxy, and a fetch that
 * arrives with an unauthenticated greeting proves the credentials were not
 * sent -- both are the failures a case needs to see.
 *
 * With `start_origin` it also plays the origin: a tunnel aimed back at the
 * fixture's own port is answered in place from that directory, so a URL naming
 * the proxy's own authority can only be satisfied through a real CONNECT.
 */
class Socks5Proxy {
public:
    Socks5Proxy();
    ~Socks5Proxy();
    Socks5Proxy(Socks5Proxy const&) = delete;
    Socks5Proxy& operator=(Socks5Proxy const&) = delete;

    /** Binds an ephemeral port and starts serving. Throws on failure. */
    void start();
    /**
     * Also answers connections to this fixture's own port from `root`, so the
     * listener is both the proxy and the origin behind it. Call before start().
     */
    void start_origin(std::string root);
    void stop();

    int port() const { return m_port; }
    /** `socks5://127.0.0.1:<port>`, or the socks5h variant when asked for. */
    std::string base(std::string const& scheme = "socks5h") const;

    void set_auth(std::string user, std::string password);

    /** How many CONNECT requests arrived and completed the handshake. */
    int tunnels() const;
    /** Host part of every CONNECT target, in arrival order. */
    std::vector<std::string> targets() const;
    /** How many CONNECTs named the origin by name rather than by address. */
    int named_targets() const;
    void clear_log();
    /** Request paths served as the origin, in arrival order. */
    std::vector<std::string> request_log() const;
    bool saw_path(std::string const& path) const;
    /** True when a served request asked for a path containing `fragment`. */
    bool saw_url_containing(std::string const& fragment) const;

private:
    void accept_loop();
    void handle_connection(std::uintptr_t socket_handle);
    /** Answers one request head from `m_origin_root`. */
    std::string serve_origin_request(std::string const& request);
    /** The path of a request target, absolute-form or origin-form. */
    static std::string target_path(std::string const& target);
    /** Answers a plain, non-proxy connection with the origin's files. */
    void serve_origin_plain(std::uintptr_t client, unsigned char first);
    /**
     * Runs a greeting whose version byte is already in `greeting` up to the
     * CONNECT request, then relays between the client and the dialled target.
     */
    void serve_socks_tunnel(std::uintptr_t client, std::vector<unsigned char> const& greeting);
    /** Same handshake, with this fixture answering as the origin itself. */
    void serve_origin_through_socks(std::uintptr_t client, std::vector<unsigned char> const& greeting);
    /** Consumes greeting, auth and CONNECT request; answers them, leaving the tunnel up. */
    void accept_connect_request(
        std::uintptr_t client, std::vector<unsigned char> const& greeting, std::string& target,
        std::string& port);

    int m_port = 0;
    std::uintptr_t m_listener = static_cast<std::uintptr_t>(-1);
    bool started_ = false;
    std::thread m_thread;
    std::string m_origin_root;
    std::vector<std::string> m_paths;
    std::vector<std::string> m_targets;
    std::vector<bool> m_named;
    int m_tunnels = 0;
    mutable std::mutex m_mutex;
    std::string m_user;
    std::string m_password;
};

// ---------------------------------------------------------------------------
// A tiny HTTP tracker
// ---------------------------------------------------------------------------

/**
 * Answers `GET /announce` with a compact peer list, on 127.0.0.1, ephemeral
 * port.
 *
 * The SDK's peer-to-peer path needs a rendezvous point: both clients announce,
 * each learns the other's listening address, and libtorrent connects to it
 * directly. Only the sliver of BEP 3 a swarm of two needs is implemented — the
 * `info_hash`, `peer_id` and `port` parameters, and a compact `peers` string —
 * which is exactly the contract the client under test has to honour.
 *
 * The `info_hash` (and `peer_id`) arrive as raw binary bytes, percent-encoded.
 * They are decoded byte for byte rather than assumed to be ASCII: a v2
 * info-hash is 32 random bytes and its first 20 are almost never printable.
 */
class TrackerServer {
public:
    /** One decoded announce. `info_hash` keeps its raw 20 bytes. */
    struct Announce {
        std::string info_hash;
        std::string peer_id;
        int port = 0;
    };

    TrackerServer();
    ~TrackerServer();
    TrackerServer(TrackerServer const&) = delete;
    TrackerServer& operator=(TrackerServer const&) = delete;

    /** Binds an ephemeral port on 127.0.0.1 and starts answering. Throws. */
    void start();
    void stop();

    int port() const { return m_port; }
    /** The announce endpoint a client is configured with, e.g. `http://127.0.0.1:1/announce`. */
    std::string announce_url() const;

    /** Snapshot of the announces decoded so far, in arrival order. */
    std::vector<Announce> announces() const;
    /** How many announces named this torrent (identified by 40 hex chars). */
    int announce_count(std::string const& info_hash_hex) const;
    /** Distinct listening ports that announced this torrent, sorted. */
    std::vector<int> announcing_ports(std::string const& info_hash_hex) const;

private:
    void accept_loop();
    void handle_connection(std::uintptr_t socket_handle);
    void record(Announce const& announce);

    int m_port = 0;
    std::uintptr_t m_listener = static_cast<std::uintptr_t>(-1);
    std::atomic<bool> m_stopping{false};
    std::thread m_thread;
    std::vector<Announce> m_announces;
    mutable std::mutex m_mutex;
};

// ---------------------------------------------------------------------------
// Ed25519 + minisign
// ---------------------------------------------------------------------------

/** An Ed25519 key pair, in the shapes minisign uses. */
struct Ed25519Key {
    /** Base64 "RW..." public key, i.e. base64(alg || key_id || public key). */
    std::string public_key_b64;
    /** The 32 raw public key bytes. */
    std::string raw_public;
    /** The 32 raw secret key bytes. */
    std::string raw_private;
    /** The 8-byte key id minisign writes into both key and signature. */
    std::string key_id;
};

/** Generates a fresh key pair. Throws on failure. */
Ed25519Key generate_key();

/**
 * Produces a `.minisig` file body, exactly as `minisign -S` would:
 *
 *   untrusted comment: <text>
 *   base64(alg || key_id || signature over BLAKE2b-512(message))
 *   trusted comment: <trusted_comment>
 *   base64(signature over (signature || trusted_comment))
 *
 * The caller supplies the trusted comment because that is where the protocol
 * puts the namespace.
 */
std::string minisign_sign(std::string const& message, Ed25519Key const& key,
                          std::string const& trusted_comment);

// ---------------------------------------------------------------------------
// Small filesystem and encoding helpers
// ---------------------------------------------------------------------------

std::string base64_encode(std::string const& bytes);
std::string url_encode_path_segment(std::string const& segment);

/**
 * Finds a port that is free *right now* on 127.0.0.1.
 *
 * Binds an ephemeral socket, reads the assigned port back and closes it again.
 * Nothing keeps the port reserved — another process may claim it a microsecond
 * later — so the result is a hint, not a guarantee. A caller that needs a
 * specific listening port must therefore tolerate the OS giving it another one
 * (the torrent engine falls back to an ephemeral port when its bind fails, and
 * announces whatever it actually bound).
 */
int free_loopback_port();

void write_file(std::string const& path, std::string const& bytes);
std::string read_file(std::string const& path);
bool file_exists(std::string const& path);
void remove_tree(std::string const& path);
void make_dirs(std::string const& path);

/**
 * Deterministic pseudo-random payload, so a corrupted download is detectable
 * without shipping fixture files in the repository.
 */
std::string make_blob(std::uint32_t seed, std::size_t size);

} // namespace nodestone_test

#endif /* NODESTONE_TEST_SUPPORT_H */
