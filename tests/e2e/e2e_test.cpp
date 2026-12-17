/*
 * Nodestone Client SDK — end-to-end test.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * This starts a complete, self-contained Nodestone deployment on the loopback
 * interface and drives the real client against it:
 *
 *   * a manifest signed with a freshly generated minisign key,
 *   * a genuine BitTorrent v2 torrent carrying `ns-schemes` / `ns-mirrors`,
 *     with its file tree rooted at origin host names exactly as the protocol
 *     specifies,
 *   * two HTTP origins standing in for "the official host" and "a mirror".
 *
 * Nothing here reaches the internet, and the real compass source is never
 * contacted, so the test is deterministic and can run in CI.
 *
 * What is proven, and why it is worth proving:
 *
 *   * the four manifest checks actually gate the cache (signature, filetype,
 *     namespace, anti-rollback) — including that a valid signature over a
 *     manifest whose trusted comment names a different namespace is refused,
 *     because the namespace lives in the trusted comment;
 *   * NSFIDs are computed over RFC 3986-normalized URLs, so the mapping the
 *     publisher computed matches the one the client computes;
 *   * the bytes really arrive over the torrent's HTTP web seeds, and the
 *     request paths are `<mirror prefix>/<path below the origin host>` — i.e.
 *     the `info["name"]` level is skipped and each origin host is mapped to
 *     its own mirror, which is the whole reason libtorrent is patched;
 *   * a raw-file delivery is verified against its SHA-256 and written out;
 *   * a torrent that the next manifest stops listing is cleaned up;
 *   * NCP v0.11's split containers are honoured: the entry index (`nsci`) is a
 *     digest-addressed `direct_file`, the manifest has to publish the container
 *     it points into, and a delivery may not both embed and reference a payload;
 *   * two real clients, wired together by a loopback tracker, move bytes from a
 *     seeder to a downloader with the web seed pointing at nothing at all, and
 *     the seeding side's upload meter accounts for them.
 */

#include "test_framework.h"
#include "test_support.h"
#include <atomic>
#include <chrono>
#include <thread>

#include "../src/internal.h"

#include <nlohmann/json.hpp>

#include <libtorrent/bencode.hpp>
#include <libtorrent/create_torrent.hpp>
#include <libtorrent/entry.hpp>
#include <libtorrent/error_code.hpp>
#include <libtorrent/file_storage.hpp>
#include <libtorrent/hasher.hpp>
#include <libtorrent/hex.hpp>
#include <libtorrent/info_hash.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/sha1_hash.hpp>
#include <libtorrent/span.hpp>

#include <algorithm>
#include <cstdlib>
#include <filesystem>
#include <map>
#include <stdexcept>
#include <string>
#include <vector>

namespace lt = libtorrent;

using namespace nodestone;
using nodestone_test::Compression;
using nodestone_test::HttpServer;

namespace {

/**
 * Clears the proxy environment before the loopback deployment starts.
 *
 * Every origin this test stands up lives on 127.0.0.1, but `HttpClient` honours
 * `http_proxy`/`https_proxy` exactly as curl does, and curl does not exempt
 * loopback either. A developer with a proxy exported in their shell would
 * therefore see every case fail with "connecting to the proxy ... failed", which
 * reads as a broken proxy feature rather than a polluted environment.
 *
 * Unsetting the variables here is the fix, not teaching the client to bypass
 * loopback: that would diverge from curl, and a proxy on loopback is a real
 * deployment (an SSH tunnel, a local sidecar).
 */
void clear_proxy_environment()
{
    for (char const* name : {"http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY",
                             "all_proxy", "ALL_PROXY", "no_proxy", "NO_PROXY"}) {
#ifdef _WIN32
        _putenv_s(name, "");
#else
        unsetenv(name);
#endif
    }
    // A developer's Windows system proxy must not leak into the fixture servers:
    // the e2e cases exercise explicit proxy configurations only.
#ifdef _WIN32
    _putenv_s("NODESTONE_SYSTEM_PROXY", "off");
#else
    setenv("NODESTONE_SYSTEM_PROXY", "off", 1);
#endif
}

std::string join(std::string const& a, std::string const& b)
{
    return (std::filesystem::path(a) / b).string();
}

std::string dirname_of(std::string const& p)
{
    return std::filesystem::path(p).parent_path().string();
}

/**
 * Total size of the cached .torrent files under a client cache directory.
 *
 * This is what "reclaiming disk space" actually means for the torrent store,
 * and unlike Client::cacheSize() it is not polluted by the SQLite database and
 * its write-ahead log, which grow while a manifest is applied.
 */
std::int64_t torrent_dir_size(std::string const& cache_dir)
{
    std::string const dir = join(cache_dir, ".nodestone/torrents");
    std::error_code ec;
    if (!std::filesystem::is_directory(dir, ec)) return 0;
    std::int64_t total = 0;
    for (auto const& entry : std::filesystem::directory_iterator(dir, ec))
    {
        if (!entry.is_regular_file(ec)) continue;
        total += static_cast<std::int64_t>(entry.file_size(ec));
    }
    return total;
}

/** One file that goes into the fixture torrent, and onto the served origin. */
struct FixtureFile {
    /** Path below the torrent name, with the origin host as first element. */
    std::string rel_path;
    std::string content;
};

/** A torrent this test built, plus the facts needed to publish it. */
struct BuiltTorrent {
    std::string torrenthash;
    std::string bytes;
    std::vector<std::string> rel_paths;
};

/** Smallest power of two that is >= n (the Merkle leaf count for n blocks). */
int num_leafs_for(int blocks)
{
    int n = 1;
    while (n < blocks) n <<= 1;
    return n;
}

lt::sha256_hash hash_pair(lt::sha256_hash const& left, lt::sha256_hash const& right)
{
    lt::hasher256 hasher;
    hasher.update(left.data(), lt::sha256_hash::size());
    hasher.update(right.data(), lt::sha256_hash::size());
    return hasher.final();
}

/** Merkle root over the given leaf hashes (count must be a power of two). */
lt::sha256_hash merkle_root_of(std::vector<lt::sha256_hash> leaves)
{
    while (leaves.size() > 1)
    {
        std::vector<lt::sha256_hash> next;
        next.reserve(leaves.size() / 2);
        for (std::size_t i = 0; i + 1 < leaves.size(); i += 2)
            next.push_back(hash_pair(leaves[i], leaves[i + 1]));
        leaves.swap(next);
    }
    return leaves.empty() ? lt::sha256_hash{} : leaves.front();
}

/**
 * Computes and installs the v2 per-piece hashes for `creator` from the file
 * contents held in `contents` (keyed by the file's path inside the torrent).
 *
 * This mirrors what libtorrent's set_piece_hashes() does, but in-memory and
 * single-threaded, to avoid the disk-io thread pool in this library build.
 */
void fill_v2_piece_hashes(lt::create_torrent& creator,
                          std::map<std::string, std::string> const& contents)
{
    int const piece_size = 16 * 1024;
    int const block_size = 16 * 1024;
    int const blocks_per_piece = piece_size / block_size;

    auto const& file_list = creator.file_list();
    for (lt::file_index_t file(0); file < file_list.end_index(); ++file)
    {
        if (file_list[file].flags & lt::file_storage::flag_pad_file) continue;

        auto const found = contents.find(file_list[file].filename);
        if (found == contents.end())
            throw std::runtime_error("no content for fixture file " + file_list[file].filename);
        std::string const& data = found->second;

        std::size_t const total_blocks = (data.size() + block_size - 1) / block_size;
        int const num_leafs = num_leafs_for(static_cast<int>(total_blocks));
        int const piece_count = static_cast<int>((data.size() + piece_size - 1) / piece_size);

        for (int piece = 0; piece < piece_count; ++piece)
        {
            int const padded = data.size() < static_cast<std::size_t>(piece_size)
                ? num_leafs : blocks_per_piece;
            std::vector<lt::sha256_hash> leaves(static_cast<std::size_t>(padded));
            for (int block = 0; block < blocks_per_piece; ++block)
            {
                std::size_t const offset =
                    static_cast<std::size_t>(piece) * piece_size +
                    static_cast<std::size_t>(block) * block_size;
                if (offset >= data.size()) break;
                std::size_t const length =
                    std::min<std::size_t>(block_size, data.size() - offset);
                lt::hasher256 hasher(lt::span<char const>(data.data() + offset, length));
                leaves[static_cast<std::size_t>(block)] = hasher.final();
            }
            creator.set_hash2(file, lt::piece_index_t::diff_type(piece),
                              merkle_root_of(std::move(leaves)));
        }
    }
}

/**
 * Builds a BitTorrent v2 torrent with the Nodestone info-dictionary extension
 * keys, hashing real bytes so the client's Merkle verification is exercised.
 *
 * `workspace` is scratch space; the torrent's files are materialised below
 * `<workspace>/<name>/...` because libtorrent's hasher reads them from disk.
 */
BuiltTorrent build_torrent(std::string const& workspace, std::string const& name,
                           std::vector<FixtureFile> const& files,
                           std::vector<std::string> const& schemes,
                           std::map<std::string, std::vector<std::string>> const& mirrors,
                           bool materialise = true)
{
    std::vector<lt::create_file_entry> entries;
    entries.reserve(files.size());
    for (FixtureFile const& file : files)
    {
        std::string const torrent_path = name + "/" + file.rel_path;
        if (materialise)
        {
            std::string const on_disk = join(workspace, torrent_path);
            nodestone_test::make_dirs(dirname_of(on_disk));
            nodestone_test::write_file(on_disk, file.content);
        }
        entries.emplace_back(torrent_path, static_cast<std::int64_t>(file.content.size()));
    }

    // 16 KiB pieces: the minimum BitTorrent v2 allows, so the fixture torrent
    // has several pieces and therefore real Merkle verification work.
    lt::create_torrent creator(std::move(entries), 16 * 1024, lt::create_torrent::v2_only);

    // Fill in the v2 piece hashes by hand.
    //
    // libtorrent ships set_piece_hashes(), which reads the files from disk with
    // a background disk-io thread pool. That thread pool corrupts the heap in
    // this build of the library (an intermittent access violation that was
    // tracked down with a debugger), and the fixture only has a handful of tiny
    // files anyway, so it is simpler and more robust to hash the in-memory
    // contents directly. The SDK itself never calls set_piece_hashes -- it only
    // parses torrents -- so this affects the test fixture alone.
    std::map<std::string, std::string> contents;
    for (FixtureFile const& file : files)
        contents.emplace(name + "/" + file.rel_path, file.content);
    fill_v2_piece_hashes(creator, contents);

    lt::error_code ec;

    // `generate()` returns the bencode tree, which is where the protocol's
    // extension keys are spliced in. They live inside `info`, so they are
    // covered by both the v2 info-hash and the Merkle roots above.
    lt::entry torrent = creator.generate();
    lt::entry& info = torrent["info"];

    lt::entry scheme_list(lt::entry::list_type{});
    for (std::string const& scheme : schemes)
        scheme_list.list().push_back(lt::entry(scheme));
    info["ns-schemes"] = std::move(scheme_list);

    lt::entry mirror_dict(lt::entry::dictionary_type{});
    for (auto const& [host, prefixes] : mirrors)
    {
        lt::entry prefixes_entry(lt::entry::list_type{});
        for (std::string const& prefix : prefixes)
            prefixes_entry.list().push_back(lt::entry(prefix));
        mirror_dict[host] = std::move(prefixes_entry);
    }
    info["ns-mirrors"] = std::move(mirror_dict);

    std::vector<char> const encoded = lt::bencode(torrent);

    BuiltTorrent out;
    out.bytes.assign(encoded.begin(), encoded.end());
    for (FixtureFile const& file : files) out.rel_paths.push_back(file.rel_path);

    // The info-hash has to be read back from the final bytes: injecting the
    // extension keys changed it, and the manifest must publish the value a
    // client will compute.
    lt::load_torrent_limits limits;
    auto atp = lt::load_torrent_buffer(
        lt::span<char const>(out.bytes.data(), out.bytes.size()), ec, limits);
    if (ec) throw std::runtime_error("re-parsing the fixture torrent failed: " + ec.message());
    if (!atp.ti || !atp.ti->info_hashes().has_v2())
        throw std::runtime_error("the fixture torrent has no v2 info-hash");
    // `to_string()` returns the raw 32 digest bytes; the protocol spells the
    // Target Hash as lowercase hex.
    out.torrenthash = nodestone::detail::to_hex(atp.ti->info_hashes().v2.to_string());
    return out;
}

/**
 * The whole fake deployment, built once and shared by every case.
 *
 * Tests run sequentially, and the servers keep running for the lifetime of the
 * process, so a single lazily-created world keeps the expensive setup (torrent
 * creation, key generation, listener startup) out of the individual cases.
 */
struct World {
    nstest::TempDir temp;
    HttpServer origin;   // stands in for the host a file tree names
    HttpServer data;     // a second host, to prove per-host mirror routing

    nodestone_test::Ed25519Key key;

    std::string origin_root;
    std::string data_root;

    BuiltTorrent torrent;       // the multi-file torrent
    BuiltTorrent small_torrent; // a one-file torrent, delivered by URL
    BuiltTorrent seed_torrent;  // a one-file torrent whose payload only a peer has

    /** `url:<Base64(...)>` for each origin URL, computed by the test itself. */
    std::map<std::string, std::string> nsfid_by_url;

    std::string raw_file_nsfid;
    std::string raw_file_hash;
    std::string raw_file_url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
    std::string raw_file_body = "{\"versions\":[]}";

    std::string client_json_url;
    std::string jar_url;
    std::string manifest_url;

    /**
     * A payload that is published but never served.
     *
     * `seed_torrent` names this file in its file tree, and its web seed points
     * at the fixture origin — where the file deliberately does not exist. The
     * only place its bytes can come from is a client that seeds them, which is
     * what makes the peer-to-peer case meaningful rather than a second web-seed
     * test.
     */
    std::string seed_payload_url;
    std::string seed_payload_body;

    World() : temp("e2e")
    {
        origin_root = temp.sub("origin");
        data_root = temp.sub("data");
        nodestone_test::make_dirs(origin_root);
        nodestone_test::make_dirs(data_root);

        origin.start(origin_root);
        data.start(data_root);

        key = nodestone_test::generate_key();

        std::string const origin_host = "127.0.0.1";
        std::string const data_host = "127.0.0.2";

        // Payloads. The jar is deliberately larger than one 16 KiB piece so the
        // download spans several pieces and the piece layers are exercised.
        std::string const client_json = "{\"id\":\"1.21\",\"type\":\"release\"}";
        std::string const jar = nodestone_test::make_blob(0xA1B2C3D4, 40 * 1024 + 123);
        std::string const version_manifest = "{\"latest\":{\"release\":\"1.21\"}}";

        std::string const client_json_rel =
            origin_host + "/v1/packages/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/client.json";
        std::string const jar_rel =
            origin_host + "/v1/packages/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/logging/1.1.1/logging-1.1.1.jar";
        std::string const version_manifest_rel = data_host + "/mc/game/version_manifest_v2.json";

        // Map each origin host onto the loopback server that serves its
        // contents. The origin URLs keep the host names from the file tree, so
        // the NSFIDs are the ones a real publisher would compute.
        std::map<std::string, std::vector<std::string>> mirrors{
            {origin_host, {"http://127.0.0.1:" + std::to_string(origin.port())}},
            {data_host, {"http://127.0.0.2:" + std::to_string(data.port())}},
        };

        std::string const build_dir = temp.sub("build");
        torrent = build_torrent(build_dir, "minecraft-1.21-full",
                                {{client_json_rel, client_json},
                                 {jar_rel, jar},
                                 {version_manifest_rel, version_manifest}},
                                {"https"}, mirrors);

        small_torrent = build_torrent(build_dir, "minecraft-1.21-assets",
                                      {{origin_host + "/assets/objects/1/1a/1abc", "small asset\n"}},
                                      {"https"}, mirrors);

        // A third torrent whose payload is deliberately *not* copied onto any
        // origin below: the web seed for it 404s, so only a peer can serve it.
        seed_payload_body = nodestone_test::make_blob(0x5EEDBEEF, 48 * 1024 + 7);
        std::string const seed_rel = origin_host + "/seedtest/only-peer-payload.bin";
        seed_torrent = build_torrent(build_dir, "nodestone-seed-test",
                                     {{seed_rel, seed_payload_body}}, {"https"}, mirrors);
        seed_payload_url = "https://" + seed_rel;

        // Put the payloads where the servers can serve them: below the origin
        // host directory's *contents*, i.e. the path after the host element.
        nodestone_test::write_file(join(origin_root, "v1/packages/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/client.json"),
                                   client_json);
        nodestone_test::write_file(join(origin_root, "v1/packages/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/logging/1.1.1/logging-1.1.1.jar"),
                                   jar);
        nodestone_test::write_file(join(data_root, "mc/game/version_manifest_v2.json"),
                                   version_manifest);

        // Torrent files served over HTTP, for the `url` delivery shape.
        nodestone_test::write_file(join(origin_root, "torrents/small.torrent"), small_torrent.bytes);
        // ... and the one asset that torrent's web seed will request.
        nodestone_test::write_file(join(origin_root, "assets/objects/1/1a/1abc"),
                                   "small asset\n");

        client_json_url = "https://" + client_json_rel;
        jar_url = "https://" + jar_rel;
        manifest_url = "https://" + version_manifest_rel;

        for (std::string const& url : {client_json_url, jar_url, manifest_url, raw_file_url})
            nsfid_by_url[url] = "url:" + nodestone_test::base64_encode(url);

        raw_file_hash = nodestone::detail::to_hex(nodestone::detail::sha256(raw_file_body));
        raw_file_nsfid = "url:" + nodestone_test::base64_encode(raw_file_url);
        nsfid_by_url[raw_file_url] = raw_file_nsfid;
        nsfid_by_url[seed_payload_url] = "url:" + nodestone_test::base64_encode(seed_payload_url);
    }

    /** The directory one source publishes `<version>/<namespace>/latest.json` in. */
    std::string source_dir(std::string const& source_name) const
    {
        return join(origin_root,
                    "src/" + source_name + "/" + NODESTONE_NCP_PATH_VERSION + "/minecraft");
    }

    /**
     * Writes a signed manifest into its own source directory, so each case can
     * publish a different revision without disturbing the others.
     *
     * `side_files` are written next to `latest.json` first — they are what a
     * `url` delivery points at, and publishing one is exactly what a real
     * publisher does: the manifest only ever references bytes that are already
     * in place.
     */
    std::string publish(std::string const& source_name, std::string const& manifest_json,
                        std::string const& trusted_comment,
                        std::map<std::string, std::string> const& side_files = {})
    {
        std::string const dir = source_dir(source_name);
        nodestone_test::make_dirs(dir);
        for (auto const& [name, body] : side_files)
            nodestone_test::write_file(join(dir, name), body);
        nodestone_test::write_file(join(dir, "latest.json"), manifest_json);
        nodestone_test::write_file(join(dir, "latest.json.minisig"),
                                   nodestone_test::minisign_sign(manifest_json, key,
                                                                 trusted_comment));
        return "http://127.0.0.1:" + std::to_string(origin.port()) + "/src/" + source_name;
    }

    std::string trusted_comment(long long revision) const
    {
        return "namespace:minecraft revision:" + std::to_string(revision) +
               " date:2026-01-01T00:00:00Z";
    }
};

World& world()
{
    static World instance;
    return instance;
}

/** Provider pointing at one test source, with the fixture key as trust root. */
Provider provider_for(std::string const& source_base)
{
    Provider provider;
    provider.namespace_id = "minecraft";
    provider.urls = {source_base};
    provider.minisign_keys = {world().key.public_key_b64};
    return provider;
}

/** A client whose cache and download directories are private to one case. */
struct Sandbox {
    std::string cache_dir;
    std::string download_dir;
    // `log` is declared before `client` on purpose: members are destroyed in
    // reverse order, so this guarantees the client (and its log callback, which
    // captures `this` and appends to `log`) is torn down before the vector it
    // writes into. Declaring `log` last would let a shutdown-time log message
    // touch a freed vector.
    std::vector<std::string> log;
    std::unique_ptr<Client> client;

    Sandbox(std::string const& label, std::string const& source_base,
            ClientOptions options = ClientOptions{}, int manifest_ttl_seconds = 3600)
        : cache_dir(world().temp.sub("cache-" + label)),
          download_dir(world().temp.sub("download-" + label))
    {
        open(source_base, options, manifest_ttl_seconds);
    }

    /**
     * The same client, with the directories chosen by the caller: a case about
     * path handling has to be able to name them itself.
     */
    Sandbox(std::string const& source_base, std::string cache, std::string download,
            ClientOptions options = ClientOptions{}, int manifest_ttl_seconds = 3600)
        : cache_dir(cache), download_dir(download)
    {
        open(source_base, options, manifest_ttl_seconds);
    }

private:
    void open(std::string const& source_base, ClientOptions options, int manifest_ttl_seconds)
    {
        nodestone_test::make_dirs(cache_dir);
        nodestone_test::make_dirs(download_dir);

        // No peer discovery: the fixture only has HTTP origins, and reaching
        // the real DHT would make the test depend on the internet.
        options.enable_dht = false;
        options.enable_lsd = false;
        options.connect_timeout_seconds = 10;
        options.request_timeout_seconds = 30;
        // A long TTL by default: these cases call refreshManifest() when they
        // want a new view, so an implicit refresh would only add requests. The
        // case that tests freshness itself passes its own value.
        options.manifest_ttl_seconds = manifest_ttl_seconds;

        client = Client::create(provider_for(source_base), cache_dir, download_dir, options);
        client->setLogCallback([this](int level, std::string const& message) {
            log.push_back(std::to_string(level) + ": " + message);
        });
    }
};

/** A client with an explicit request timeout, for timeout-behavior cases. */
std::unique_ptr<Client> direct_client_with_timeout(std::string const& source_base,
                                                   std::string const& label,
                                                   int request_timeout_seconds)
{
    std::string const cache_dir = world().temp.sub("cache-" + label);
    std::string const download_dir = world().temp.sub("download-" + label);
    nodestone_test::make_dirs(cache_dir);
    nodestone_test::make_dirs(download_dir);

    ClientOptions options;
    options.enable_dht = false;
    options.enable_lsd = false;
    options.connect_timeout_seconds = 10;
    options.request_timeout_seconds = request_timeout_seconds;
    options.manifest_ttl_seconds = 3600;
    return Client::create(provider_for(source_base), cache_dir, download_dir, options);
}

/** Defined with the other delivery builders, below. */
nlohmann::json integrated_delivery(std::string const& payload);

/**
 * Builds an NCP v0.11 manifest from torrent entries, raw-file entries and the
 * NSFID mapping.
 *
 * The shape is the one the protocol requires, and the fixture has to produce it
 * by hand because the SDK deliberately only *reads* manifests:
 *
 *   * the entry index is a document of its own (`{"raw_kv": {...}}`), published
 *     as a `direct_file` entry whose key is the document's whole-file SHA-256;
 *   * `nsci` is a pointer to that entry, spelled `sha256:<hex>`;
 *   * `assets.torrents` is keyed by BitTorrent v2 info-hash and
 *     `assets.direct_file` by whole-file SHA-256, and the latter is always
 *     present even when it only carries the entry index;
 *   * a hash appears in exactly one of the two containers.
 *
 * The entry-index document is compact JSON on purpose: the key is the digest of
 * the exact bytes, so a publisher that pretty-printed it and a client that
 * re-serialized it before hashing would disagree forever.
 */
std::string make_manifest(long long revision,
                          std::map<std::string, nlohmann::json> const& torrents,
                          std::map<std::string, std::string> const& raw_kv,
                          std::map<std::string, nlohmann::json> const& direct_files = {})
{
    nlohmann::json nsci_doc;
    nlohmann::json raw = nlohmann::json::object();
    for (auto const& [nsfid, hash] : raw_kv) raw[nsfid] = hash;
    nsci_doc["raw_kv"] = raw;

    std::string const nsci_bytes = nsci_doc.dump();
    std::string const nsci_hash = nodestone::detail::to_hex(nodestone::detail::sha256(nsci_bytes));

    nlohmann::json doc;
    doc["filetype"] = NODESTONE_NCP_FILETYPE;
    doc["namespace"] = "minecraft";
    doc["revision"] = revision;
    doc["generatedBy"] = "nodestone-sdk-e2e";
    doc["generateDate"] = "2026-01-01T00:00:00Z";
    doc["nsci"] = "sha256:" + nsci_hash;

    nlohmann::json torrents_doc = nlohmann::json::object();
    for (auto const& [hash, delivery] : torrents)
        torrents_doc[hash] = nlohmann::json{{"delivery", delivery}};

    nlohmann::json direct_doc = nlohmann::json::object();
    for (auto const& [hash, delivery] : direct_files)
        direct_doc[hash] = nlohmann::json{{"delivery", delivery}};

    // The entry index is itself a published direct file: an `integrated`
    // delivery whose payload is the exact bytes that were just hashed.
    direct_doc[nsci_hash] = nlohmann::json{{"delivery", integrated_delivery(nsci_bytes)}};

    nlohmann::json assets = nlohmann::json::object();
    assets["torrents"] = torrents_doc;
    assets["direct_file"] = direct_doc;
    doc["assets"] = assets;

    return doc.dump(2);
}

/**
 * The `integrated` delivery: the payload travels inside the manifest itself.
 *
 * v0.11 has no `type` member here — the container the entry sits in decides
 * what the payload is (`assets.torrents` => a .torrent, `assets.direct_file` =>
 * a whole file). Both helpers below produce the same JSON for that reason; they
 * exist so a call site still reads as "this is a torrent" / "this is a raw
 * file", and so that a future protocol revision that does add a discriminating
 * field has one place to change per kind.
 */
nlohmann::json integrated_delivery(std::string const& payload)
{
    return nlohmann::json{{"integrated", {{"payload", nodestone_test::base64_encode(payload)}}}};
}

nlohmann::json integrated_torrent_delivery(std::string const& torrent_bytes)
{
    return integrated_delivery(torrent_bytes);
}

nlohmann::json integrated_raw_file_delivery(std::string const& body)
{
    return integrated_delivery(body);
}

/** The `url` delivery: a list of places the payload can be fetched from. */
nlohmann::json url_delivery(std::vector<std::string> const& urls)
{
    return nlohmann::json{{"url", urls}};
}

/** The `magnetic` delivery: a magnet link, which only makes sense for torrents. */
nlohmann::json magnetic_delivery(std::string const& magnet)
{
    return nlohmann::json{{"magnetic", magnet}};
}

/** A v2 magnet for `torrenthash`, with the display name the listing reports. */
std::string magnet_for(std::string const& torrenthash, std::string const& display_name)
{
    return "magnet:?xt=urn:btmh:1220" + torrenthash + "&dn=" + display_name;
}

/** Re-serializes a manifest without the `assets.direct_file` container. */
std::string without_direct_file_container(std::string const& manifest_json)
{
    nlohmann::json doc = nlohmann::json::parse(manifest_json);
    doc["assets"].erase("direct_file");
    return doc.dump(2);
}

/**
 * Writes a two-level Mojang-style version metadata tree under the data server
 * and returns the base URL a client can point `metadata_base_url` at.
 */
std::string write_version_metadata(World& w, std::string const& root_name,
                                   std::string const& version_id,
                                   std::string const& artifact_path,
                                   std::string const& artifact_url,
                                   std::string const& artifact_sha1,
                                   std::int64_t artifact_size)
{
    std::string const root = join(w.data_root, root_name);
    nlohmann::json manifest;
    manifest["versions"] = nlohmann::json::array(
        {{{"id", version_id},
          {"url", "https://piston-meta.mojang.com/v1/packages/verify/" +
                      version_id + ".json"}}});
    nodestone_test::make_dirs(join(root, "mc/game"));
    nodestone_test::write_file(join(root, "mc/game/version_manifest_v2.json"),
                               manifest.dump());

    nlohmann::json document;
    document["id"] = version_id;
    document["type"] = "release";
    document["libraries"] = nlohmann::json::array(
        {{{"name", "com.example:verify:1.0"},
          {"downloads",
           {{"artifact",
             {{"path", artifact_path},
              {"url", artifact_url},
              {"sha1", artifact_sha1},
              {"size", artifact_size}}}}}}});
    nodestone_test::make_dirs(join(root, "v1/packages/verify"));
    nodestone_test::write_file(join(root, "v1/packages/verify/" + version_id + ".json"),
                               document.dump());

    return "http://127.0.0.1:" + std::to_string(w.data.port()) + "/" + root_name;
}

} // anonymous namespace

// ---------------------------------------------------------------------------
// Manifest handling
// ---------------------------------------------------------------------------

NSTEST_CASE(e2e, refresh_verifies_and_caches_a_signed_manifest)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.jar_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.manifest_url], w.torrent.torrenthash},
         {w.raw_file_nsfid, w.raw_file_hash}},
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});

    Sandbox sandbox("manifest", w.publish("manifest", manifest, w.trusted_comment(1)));

    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), 1LL);

    // Re-fetching the same revision must be accepted (the check is "not older
    // than", not "strictly newer"), otherwise every launch would fail once a
    // source stopped publishing.
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);

    std::string const diagnostics = sandbox.client->diagnostics();
    NSTEST_CHECK(diagnostics.find("minecraft") != std::string::npos);
    NSTEST_CHECK(diagnostics.find(w.torrent.torrenthash) != std::string::npos);
}

NSTEST_CASE(e2e, a_lookup_past_the_ttl_refreshes_the_manifest_first)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    std::string const source = w.publish("ttl", manifest, w.trusted_comment(1));
    std::string const manifest_path =
        "/src/ttl/" + std::string(NODESTONE_NCP_PATH_VERSION) + "/minecraft/latest.json";

    // One second makes staleness observable without a long sleep, and a cache
    // directory of this case's own guarantees the first lookup is a cold start.
    Sandbox sandbox("ttl", source, ClientOptions{}, 1);

    sandbox.client->getFile(w.client_json_url, {});
    int const after_cold = w.origin.count_path(manifest_path);
    NSTEST_CHECK(after_cold >= 1);

    // Inside the TTL the cached manifest answers: the second lookup must not pay
    // another round trip, which is what the TTL is for.
    sandbox.client->getFile(w.client_json_url, {});
    NSTEST_CHECK_EQ(w.origin.count_path(manifest_path), after_cold);

    // Past the TTL the cached copy is no longer authoritative, so the lookup
    // refreshes before answering. Without this the client would serve a stale
    // manifest until the process restarted, which is the failure this fixes.
    std::this_thread::sleep_for(std::chrono::milliseconds(1200));
    sandbox.client->getFile(w.client_json_url, {});
    NSTEST_CHECK_EQ(w.origin.count_path(manifest_path), after_cold + 1);
}

NSTEST_CASE(e2e, rejects_a_tampered_manifest)
{
    World& w = world();
    std::string manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}}, {});
    std::string const base = w.publish("tampered", manifest, w.trusted_comment(1));

    // Rewrite the manifest after it was signed. A client that checked the
    // signature over the wrong bytes, or not at all, would accept this.
    manifest.replace(manifest.find("nodestone-sdk-e2e"), 17, "attacker-payload");
    nodestone_test::write_file(join(w.source_dir("tampered"), "latest.json"), manifest);

    Sandbox sandbox("tampered", base);
    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error, "signature");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
}

NSTEST_CASE(e2e, rejects_a_signature_over_another_namespace)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}}, {});

    // A perfectly valid signature — but the trusted comment names a different
    // namespace, so this manifest must not be usable for "minecraft".
    std::string const base = w.publish("other-namespace", manifest,
                                       "namespace:someoneelse revision:1 date:2026-01-01T00:00:00Z");

    Sandbox sandbox("other-namespace", base);
    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error, "namespace");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
}

NSTEST_CASE(e2e, refuses_a_revision_rollback)
{
    World& w = world();
    std::string const newer = make_manifest(
        5, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}}, {});
    std::string const older = make_manifest(
        2, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}}, {});

    std::string const base = w.publish("rollback", newer, w.trusted_comment(5));
    Sandbox sandbox("rollback", base);
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 5LL);

    // The source now serves an older manifest. A stale mirror must never be
    // able to erase newer state.
    w.publish("rollback", older, w.trusted_comment(2));
    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error, "rollback");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), 5LL);
}

NSTEST_CASE(e2e, reports_not_found_with_the_protocol_diagnostics)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("not-found", w.publish("not-found", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    std::string const unknown = "https://libraries.minecraft.net/com/mojang/absent/9.9/absent-9.9.jar";
    try
    {
        sandbox.client->getFile(unknown, {});
        NSTEST_FAIL("getFile() should have thrown for a URL the manifest does not describe");
    }
    catch (Error const& error)
    {
        NSTEST_CHECK_EQ(error.code(), ErrorCode::NotFound);
        // The protocol requires the failure to carry enough context to be
        // logged and reported: which URL, which NSFID, which local revision.
        NSTEST_CHECK_EQ(error.orig_url(), unknown);
        NSTEST_CHECK_EQ(error.nsfid(), "url:" + nodestone_test::base64_encode(unknown));
        NSTEST_CHECK_EQ(error.local_revision(), 1LL);
    }
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

NSTEST_CASE(e2e, resolves_urls_to_local_paths_without_downloading)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.jar_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.manifest_url], w.torrent.torrenthash}},
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});
    Sandbox sandbox("resolve", w.publish("resolve", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // `getFile` is the cheap call a launcher makes for every asset to decide
    // whether the file is already present.
    std::string const client_json_path = sandbox.client->getFile(w.client_json_url, {});
    NSTEST_CHECK(client_json_path.find("v1/packages/") != std::string::npos);
    NSTEST_CHECK(client_json_path.find("client.json") != std::string::npos);
    NSTEST_CHECK(!nodestone_test::file_exists(client_json_path));
    NSTEST_CHECK(!nodestone_test::file_exists(sandbox.download_dir + "/v1/packages"));

    // The file tree keeps the origin host as the first path element, so two
    // hosts never collide on disk.
    std::string const manifest_path = sandbox.client->getFile(w.manifest_url, {});
    NSTEST_CHECK(manifest_path.find("127.0.0.2") != std::string::npos);

    BatchResult const batch =
        sandbox.client->getFiles({w.client_json_url, w.jar_url, w.manifest_url});
    NSTEST_CHECK_EQ(batch.files.size(), std::size_t(3));
    NSTEST_CHECK(batch.failures.empty());
    for (auto const& [nsfid, file] : batch.files)
    {
        NSTEST_CHECK_EQ(file.torrenthash, w.torrent.torrenthash);
        NSTEST_CHECK(!file.local_path.empty());
    }
}

NSTEST_CASE(e2e, reports_an_unresolvable_url_as_a_batch_failure)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("batch-failure", w.publish("batch-failure", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    std::string const unknown = "https://resources.download.minecraft.net/00/0000000000000000";
    BatchResult const batch = sandbox.client->getFiles({w.client_json_url, unknown});
    NSTEST_CHECK_EQ(batch.files.size(), std::size_t(1));
    NSTEST_CHECK_EQ(batch.failures.size(), std::size_t(1));
    NSTEST_CHECK_EQ(batch.failures.begin()->first,
                    "url:" + nodestone_test::base64_encode(unknown));
    NSTEST_CHECK_EQ(batch.failures.begin()->second, ErrorCode::NotFound);
}

// ---------------------------------------------------------------------------
// Downloading
// ---------------------------------------------------------------------------

NSTEST_CASE(e2e, downloads_through_the_mirror_web_seeds)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.jar_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.manifest_url], w.torrent.torrenthash}});
    // This case exercises web-seed *routing* (each origin host must be reached
    // through its own mirror prefix), not throughput. The fixture's last file
    // is a 29-byte payload that shares the torrent's final piece with implicit
    // v2 tail padding and lives on a different host from the previous file;
    // at the production default of 32 concurrent web-seed connections
    // libtorrent's per-file web-seed request logic never issues the request for
    // that trailing piece, so the download stalls with that one file missing.
    // Real multi-file torrents (hundreds of files) complete cleanly at 32 — see
    // the download benchmarks — so pin this routing test to the stock libtorrent
    // limit of 3 and leave the throughput path to the benchmark suite.
    ClientOptions routing_options;
    routing_options.max_web_seed_connections = 3;
    Sandbox sandbox("download", w.publish("download", manifest, w.trusted_comment(1)),
                    routing_options);
    sandbox.client->refreshManifest();

    w.origin.clear_log();
    w.data.clear_log();

    // The documented launcher flow: the version manifest first, which is what
    // makes the big torrent get fetched and expanded, then the payloads.
    // Which hosts were reached, and what the client logged, is what separates
    // "the mirror never got the request" from "the wrong path was asked for"
    // when this routing case fails, so both fetches below turn a thrown Error
    // into an assertion that carries that evidence.
    auto failure_text = [&](std::exception const& error) {
        std::string text = error.what();
        text += "\n  origin requests:";
        for (std::string const& path : w.origin.request_log()) text += "\n    " + path;
        text += "\n  data requests:";
        for (std::string const& path : w.data.request_log()) text += "\n    " + path;
        std::size_t const begin = sandbox.log.size() > 40 ? sandbox.log.size() - 40 : 0;
        text += "\n  client log:";
        for (std::size_t i = begin; i < sandbox.log.size(); ++i)
            text += "\n    " + sandbox.log[i];
        return text;
    };
    BatchResult first;
    try
    {
        first = sandbox.client->fetchFiles({w.client_json_url});
    }
    catch (std::exception const& e)
    {
        NSTEST_FAIL(failure_text(e));
    }
    NSTEST_CHECK(first.failures.empty());
    std::string const client_json_path = first.files.at(w.nsfid_by_url[w.client_json_url]).local_path;
    NSTEST_CHECK(nodestone_test::file_exists(client_json_path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(client_json_path),
                    std::string("{\"id\":\"1.21\",\"type\":\"release\"}"));

    BatchResult second;
    try
    {
        second = sandbox.client->fetchFiles({w.jar_url, w.manifest_url});
    }
    catch (std::exception const& e)
    {
        NSTEST_FAIL(failure_text(e));
    }
    NSTEST_CHECK(second.failures.empty());
    std::string const jar_path = second.files.at(w.nsfid_by_url[w.jar_url]).local_path;
    NSTEST_CHECK(nodestone_test::file_exists(jar_path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(jar_path),
                    nodestone_test::make_blob(0xA1B2C3D4, 40 * 1024 + 123));

    std::string const manifest_path = second.files.at(w.nsfid_by_url[w.manifest_url]).local_path;
    NSTEST_CHECK(nodestone_test::file_exists(manifest_path));

    // This is the assertion that the libtorrent patch matters: the requests
    // must be `<mirror prefix>/<path below the origin host>`, with the
    // torrent's `info["name"]` level absent, and each origin host routed to
    // its own mirror.
    NSTEST_CHECK(w.origin.saw_path("/v1/packages/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/client.json"));
    NSTEST_CHECK(w.origin.saw_path("/v1/packages/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/logging/1.1.1/logging-1.1.1.jar"));
    NSTEST_CHECK(w.data.saw_path("/mc/game/version_manifest_v2.json"));

    // The origin hosts themselves (the file tree's first level) must never
    // leak into the request path.
    for (std::string const& path : w.origin.request_log())
        NSTEST_CHECK(path.find("minecraft-1.21-full") == std::string::npos);
    for (std::string const& path : w.data.request_log())
        NSTEST_CHECK(path.find("minecraft-1.21-full") == std::string::npos);
}

NSTEST_CASE(e2e, a_second_download_of_a_complete_file_touches_the_network_not_at_all)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("idempotent", w.publish("idempotent", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    BatchResult const first = sandbox.client->fetchFiles({w.client_json_url});
    NSTEST_CHECK(first.failures.empty());

    w.origin.clear_log();
    BatchResult const second = sandbox.client->fetchFiles({w.client_json_url});
    NSTEST_CHECK(second.failures.empty());
    NSTEST_CHECK_EQ(second.files.at(w.nsfid_by_url[w.client_json_url]).local_path,
                    first.files.at(w.nsfid_by_url[w.client_json_url]).local_path);
    for (std::string const& path : w.origin.request_log())
        NSTEST_CHECK(path.find("client.json") == std::string::npos);
}

NSTEST_CASE(e2e, refetches_a_truncated_file_instead_of_reporting_it_done)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("wrong-size", w.publish("wrong-size", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    BatchResult const first = sandbox.client->fetchFiles({w.client_json_url});
    NSTEST_CHECK(first.failures.empty());
    std::string const path = first.files.at(w.nsfid_by_url[w.client_json_url]).local_path;
    std::string const complete = nodestone_test::read_file(path);
    NSTEST_CHECK(!complete.empty());

    // A truncated file left by an interrupted run has the cache's name but not
    // its bytes. The next call must replace it, not count it as already done.
    nodestone_test::write_file(path, complete.substr(0, complete.size() / 2));
    w.origin.clear_log();

    BatchResult const second = sandbox.client->fetchFiles({w.client_json_url});
    NSTEST_CHECK(second.failures.empty());
    NSTEST_CHECK_EQ(second.files.size(), std::size_t(1));
    NSTEST_CHECK_EQ(second.files.at(w.nsfid_by_url[w.client_json_url]).local_path, path);
    NSTEST_CHECK_EQ(nodestone_test::read_file(path), complete);
    NSTEST_CHECK(w.origin.saw_path("/v1/packages/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/client.json"));
}

NSTEST_CASE(e2e, delivers_a_raw_file_and_verifies_its_digest)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {}, {{w.raw_file_nsfid, w.raw_file_hash}},
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});
    Sandbox sandbox("raw-file", w.publish("raw-file", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // A raw file has no file tree, so `getFile` has to materialise it and hand
    // back the path.
    std::string const path = sandbox.client->getFile(w.raw_file_url, {});
    NSTEST_CHECK(nodestone_test::file_exists(path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(path), w.raw_file_body);

    DeliveryResult const result = sandbox.client->getTorrentForUrl(w.raw_file_url);
    NSTEST_CHECK_EQ(result.kind(), DeliveryResult::Kind::DirectFile);
    NSTEST_CHECK_EQ(result.localPath(), path);
}

NSTEST_CASE(e2e, delivers_a_torrent_over_http_and_writes_the_requested_file)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" +
                                      std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});
    Sandbox sandbox("url-delivery", w.publish("url-delivery", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    BatchResult const result =
        sandbox.client->fetchFiles({"https://127.0.0.1/assets/objects/1/1a/1abc"});
    NSTEST_CHECK(result.failures.empty());
    std::string const path = result.files.begin()->second.local_path;
    NSTEST_CHECK(nodestone_test::file_exists(path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(path), std::string("small asset\n"));

    // The torrent itself must have been cached under the documented layout.
    std::string const cached = join(sandbox.cache_dir, ".nodestone/torrents/" +
                                                          w.small_torrent.torrenthash +
                                                          ".torrent");
    NSTEST_CHECK(nodestone_test::file_exists(cached));
}

NSTEST_CASE(e2e, reports_a_torrent_whose_bytes_do_not_match_its_hash)
{
    World& w = world();
    // Publish a plausible-looking torrent payload under the wrong hash: the
    // client must refuse it rather than caching something unverifiable.
    std::string const wrong_hash(64, 'e');
    std::string const manifest = make_manifest(
        1, {{wrong_hash, integrated_torrent_delivery(w.small_torrent.bytes)}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          wrong_hash}});
    Sandbox sandbox("wrong-hash", w.publish("wrong-hash", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    try
    {
        sandbox.client->getTorrent(wrong_hash, {});
        NSTEST_FAIL("getTorrent() should have rejected a torrent that hashes differently");
    }
    catch (Error const& error)
    {
        NSTEST_CHECK_EQ(error.code(), ErrorCode::IntegrityFailure);
    }

    std::string const cached =
        join(sandbox.cache_dir, ".nodestone/torrents/" + wrong_hash + ".torrent");
    NSTEST_CHECK(!nodestone_test::file_exists(cached));
}

NSTEST_CASE(e2e, rejects_torrents_with_unportable_or_case_colliding_paths)
{
    World& w = world();
    auto mirrors = std::map<std::string, std::vector<std::string>>{
        {"127.0.0.1", {"http://127.0.0.1:" + std::to_string(w.origin.port())}}};
    std::string const build_dir = w.temp.sub("build");

    BuiltTorrent const bad_path = build_torrent(
        build_dir, "bad-path", {{"127.0.0.1/bad:name.txt", "bad\n"}}, {"https"},
        mirrors, false);
    std::string const bad_manifest = make_manifest(
        1, {{bad_path.torrenthash, integrated_torrent_delivery(bad_path.bytes)}}, {});
    Sandbox bad_sandbox("bad-path", w.publish("bad-path", bad_manifest, w.trusted_comment(1)));
    try
    {
        bad_sandbox.client->getTorrent(bad_path.torrenthash, {});
        NSTEST_FAIL("getTorrent() should reject a non-portable file path");
    }
    catch (Error const& error)
    {
        NSTEST_CHECK_EQ(error.code(), ErrorCode::TorrentInvalid);
        NSTEST_CHECK(std::string(error.what()).find("non-portable") != std::string::npos);
    }

    BuiltTorrent const collision = build_torrent(
        build_dir, "collision",
        {{"127.0.0.1/A.txt", "a\n"}, {"127.0.0.1/a.txt", "b\n"}}, {"https"},
        mirrors, false);
    std::string const collision_manifest = make_manifest(
        1, {{collision.torrenthash, integrated_torrent_delivery(collision.bytes)}}, {});
    Sandbox collision_sandbox(
        "collision", w.publish("collision", collision_manifest, w.trusted_comment(1)));
    try
    {
        collision_sandbox.client->getTorrent(collision.torrenthash, {});
        NSTEST_FAIL("getTorrent() should reject case-colliding file paths");
    }
    catch (Error const& error)
    {
        NSTEST_CHECK_EQ(error.code(), ErrorCode::TorrentInvalid);
        NSTEST_CHECK(std::string(error.what()).find("case-colliding") != std::string::npos);
    }
}

// ---------------------------------------------------------------------------
// NCP v0.11 delivery shape
// ---------------------------------------------------------------------------
//
// These four documents are signed with the fixture key, so the signature check
// passes and the only thing standing between them and the cache is the shape
// validator. That is the point: a manifest a client cannot act on must be
// refused at refresh time rather than half-applied and then failing at
// download time, where the error would name a file instead of the publisher's
// bug.

NSTEST_CASE(e2e, rejects_a_delivery_that_embeds_and_references_at_once)
{
    World& w = world();

    // `integrated` and `url` are alternatives: a payload is either carried by
    // the manifest or fetched from somewhere, and a client that silently picked
    // one would hide a broken publisher behind whichever branch it tried first.
    nlohmann::json const contradictory =
        nlohmann::json{{"integrated",
                        {{"payload", nodestone_test::base64_encode(w.torrent.bytes)}}},
                       {"url", {"http://127.0.0.1:1/torrents/never-fetched.torrent"}}};

    std::string const manifest = make_manifest(1, {{w.torrent.torrenthash, contradictory}}, {});
    Sandbox sandbox("mixed-delivery",
                    w.publish("mixed-delivery", manifest, w.trusted_comment(1)));

    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error,
                        "cannot also be referenced");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
}

NSTEST_CASE(e2e, rejects_a_magnet_on_a_direct_file_entry)
{
    World& w = world();

    // A magnet names a swarm, and a direct file has none: there is no info-hash
    // to join, so the entry could never be resolved. The parser has to say so
    // instead of handing the caller a delivery it cannot use.
    std::string const manifest = make_manifest(
        1, {}, {{w.raw_file_nsfid, w.raw_file_hash}},
        {{w.raw_file_hash,
          magnetic_delivery(magnet_for(w.raw_file_hash, "raw"))}});
    Sandbox sandbox("direct-file-magnet",
                    w.publish("direct-file-magnet", manifest, w.trusted_comment(1)));

    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error,
                        "not allowed in assets.direct_file");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
}

NSTEST_CASE(e2e, rejects_a_manifest_without_the_direct_file_container)
{
    World& w = world();

    // The container is mandatory in v0.11 even when there is nothing to put in
    // it, because the entry index always lives there. A manifest that omits it
    // is not "an empty direct-file set", it is unusable.
    std::string const complete = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}}, {});
    std::string const manifest = without_direct_file_container(complete);
    NSTEST_CHECK(manifest.find("direct_file") == std::string::npos);

    Sandbox sandbox("no-direct-file",
                    w.publish("no-direct-file", manifest, w.trusted_comment(1)));

    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error, "assets.direct_file");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
}

NSTEST_CASE(e2e, rejects_a_hash_published_in_both_containers)
{
    World& w = world();

    // One hash, two containers, two incompatible meanings (a v2 info-hash and a
    // whole-file SHA-256). Whichever the client honoured, the other would be a
    // silent misinterpretation, so this is ambiguous by construction.
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}}, {},
        {{w.torrent.torrenthash, integrated_raw_file_delivery("colliding body")}});
    Sandbox sandbox("ambiguous-hash",
                    w.publish("ambiguous-hash", manifest, w.trusted_comment(1)));

    NSTEST_CHECK_THROWS(sandbox.client->refreshManifest(), Error, "published in both");
    NSTEST_CHECK_EQ(sandbox.client->localRevision(), -1LL);
}

NSTEST_CASE(e2e, downloads_a_torrent_published_by_url_and_magnet_at_once)
{
    World& w = world();

    // The shape the reference publisher emits: the same torrent referenced by a
    // URL *and* by a magnet, so a client can fall back to the swarm. The magnet
    // below has no tracker and DHT is off, so a client that preferred it could
    // not possibly get the torrent: only the URL can produce the bytes.
    nlohmann::json delivery = url_delivery(
        {"http://127.0.0.1:" + std::to_string(w.origin.port()) + "/torrents/small.torrent"});
    delivery["magnetic"] = magnet_for(w.small_torrent.torrenthash, "minecraft-1.21-assets");

    std::string const asset_url = "https://127.0.0.1/assets/objects/1/1a/1abc";
    std::string const manifest = make_manifest(
        1, {{w.small_torrent.torrenthash, delivery}},
        {{"url:" + nodestone_test::base64_encode(asset_url), w.small_torrent.torrenthash}});

    Sandbox sandbox("url-and-magnet",
                    w.publish("url-and-magnet", manifest, w.trusted_comment(1)));

    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);

    // Both references are reported, and `url` is the kind that was chosen.
    std::vector<TorrentListing> const listing = sandbox.client->listTorrents();
    NSTEST_CHECK_EQ(listing.size(), std::size_t(1));
    if (!listing.empty())
    {
        NSTEST_CHECK_EQ(listing[0].delivery_kind, std::string("url"));
        NSTEST_CHECK(!listing[0].torrent_url.empty());
        NSTEST_CHECK_EQ(listing[0].magnet.substr(0, 8), std::string("magnet:?"));
        NSTEST_CHECK_EQ(listing[0].name, std::string("minecraft-1.21-assets"));
    }

    // ... and the download really went through the URL.
    BatchResult const result = sandbox.client->fetchFiles({asset_url});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));
    std::string const path = result.files.begin()->second.local_path;
    NSTEST_CHECK(nodestone_test::file_exists(path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(path), std::string("small asset\n"));
}

// ---------------------------------------------------------------------------
// Explicit requests and progress
// ---------------------------------------------------------------------------

NSTEST_CASE(e2e, download_files_honours_an_explicit_target_path)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("target-path", w.publish("target-path", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // A launcher that manages its own directory layout (or wants to place a
    // file outside the download dir) passes an explicit destination. It is
    // taken verbatim -- no rel_path is appended -- so the caller owns it.
    std::string const explicit_path = w.temp.sub("elsewhere/custom-name.json");
    std::vector<Progress> progress;
    BatchResult const result = sandbox.client->downloadFiles(
        {FileRequest{w.nsfid_by_url[w.client_json_url], explicit_path}},
        [&](Progress const& p) { progress.push_back(p); });
    sandbox.client->flushCallbacks();

    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));
    NSTEST_CHECK_EQ(result.files.begin()->second.local_path, explicit_path);
    NSTEST_CHECK(nodestone_test::file_exists(explicit_path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(explicit_path),
                    std::string("{\"id\":\"1.21\",\"type\":\"release\"}"));

    // Progress must have been reported at least once and must be monotonic in
    // the file counter, ending with every requested file done.
    NSTEST_CHECK(!progress.empty());
    for (Progress const& p : progress)
    {
        NSTEST_CHECK_EQ(p.files_total, 1);
        NSTEST_CHECK(p.files_done <= p.files_total);
        NSTEST_CHECK(p.bytes_total >= 0);
    }
}

NSTEST_CASE(e2e, prioritize_resolves_relative_targets_against_the_save_path)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.jar_url], w.torrent.torrenthash}});
    Sandbox sandbox("prioritize-path",
                    w.publish("prioritize-path", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // First call adds the torrent with one file; the second call reaches the
    // already-added path and reprioritises it with a relative destination.
    BatchResult const first = sandbox.client->downloadFiles(
        {FileRequest{w.client_json_url, {}}});
    NSTEST_CHECK(first.failures.empty());

    std::string const relative_target = "prioritized-second-file.jar";
    std::string const expected = join(sandbox.download_dir, relative_target);
    std::error_code ignored;
    std::filesystem::remove(std::filesystem::path(relative_target), ignored);

    BatchResult const second = sandbox.client->downloadFiles(
        {FileRequest{w.jar_url, relative_target}});
    NSTEST_CHECK(second.failures.empty());
    NSTEST_CHECK(second.files.count(w.nsfid_by_url[w.jar_url]) == 1);
    NSTEST_CHECK_EQ(second.files.at(w.nsfid_by_url[w.jar_url]).local_path, expected);
    NSTEST_CHECK(nodestone_test::file_exists(expected));
    NSTEST_CHECK_EQ(nodestone_test::read_file(expected),
                    nodestone_test::read_file(join(w.origin_root,
                        "v1/packages/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/"
                        "logging/1.1.1/logging-1.1.1.jar")));
    NSTEST_CHECK(!nodestone_test::file_exists(relative_target));
}

NSTEST_CASE(e2e, download_files_reports_monotonic_progress_and_a_terminal_frame)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash},
         {w.nsfid_by_url[w.jar_url], w.torrent.torrenthash}});
    Sandbox sandbox("progress-terminal",
                    w.publish("progress-terminal", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    std::vector<Progress> progress;
    BatchResult const result = sandbox.client->fetchFiles(
        {w.client_json_url, w.jar_url}, [&](Progress const& p) { progress.push_back(p); });
    sandbox.client->flushCallbacks();

    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(2));
    NSTEST_CHECK(!progress.empty());
    std::int64_t last_bytes = -1;
    int last_files = -1;
    for (Progress const& p : progress)
    {
        NSTEST_CHECK(p.bytes_done >= last_bytes);
        NSTEST_CHECK(p.files_done >= last_files);
        NSTEST_CHECK(p.files_done <= p.files_total);
        NSTEST_CHECK(p.bytes_total >= p.bytes_done);
        last_bytes = p.bytes_done;
        last_files = p.files_done;
    }
    if (!progress.empty())
    {
        Progress const& final = progress.back();
        NSTEST_CHECK_EQ(final.files_done, 2);
        NSTEST_CHECK_EQ(final.files_total, 2);
        NSTEST_CHECK_EQ(final.bytes_done, final.bytes_total);
        NSTEST_CHECK(final.current_nsfid.empty());
        NSTEST_CHECK_EQ(final.torrents, 1);
    }
}

NSTEST_CASE(e2e, download_files_accepts_an_nsfid_as_well_as_a_url)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("nsfid-input", w.publish("nsfid-input", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // `FileRequest::nsfid` is named for the NSFID because that is the canonical
    // key, but a launcher that only has the URL can pass it straight through.
    BatchResult const result =
        sandbox.client->downloadFiles({FileRequest{w.nsfid_by_url[w.client_json_url], {}}});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));
    NSTEST_CHECK(nodestone_test::file_exists(result.files.begin()->second.local_path));
}

NSTEST_CASE(e2e, a_cancelled_download_reports_cancelled)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.jar_url], w.torrent.torrenthash}});
    Sandbox sandbox("cancelled", w.publish("cancelled", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    CancellationToken token;
    token.cancel();  // already tripped: the first step must observe it

    try
    {
        sandbox.client->downloadFiles(
            {FileRequest{w.nsfid_by_url[w.jar_url], {}}}, {}, token);
        NSTEST_FAIL("a pre-cancelled download must not run");
    }
    catch (Error const& error)
    {
        NSTEST_CHECK_EQ(error.code(), ErrorCode::Cancelled);
    }
}

NSTEST_CASE(e2e, a_trickling_direct_download_keeps_an_idle_timeout_and_reports_progress)
{
    World& w = world();

    // 160 KiB in 16 KiB chunks, one chunk every 350 ms: the complete transfer
    // takes far longer than the one-second request timeout, but no gap between
    // body chunks does. A total transfer deadline would fail it; an idle body
    // timeout must let it finish.
    std::string const body = nodestone_test::make_blob(0xD1EC7, 160 * 1024 + 17);
    std::string const rel = "slow/trickle.bin";
    nodestone_test::make_dirs(join(w.origin_root, "slow"));
    nodestone_test::write_file(join(w.origin_root, rel), body);
    w.origin.set_chunked_response("/" + rel, 16 * 1024, std::chrono::milliseconds(350));

    std::string const url =
        "http://127.0.0.1:" + std::to_string(w.origin.port()) + "/" + rel;
    std::string const hash =
        nodestone::detail::to_hex(nodestone::detail::sha256(body));
    std::string const nsfid = "url:" + nodestone_test::base64_encode(url);
    std::string const manifest =
        make_manifest(1, {}, {{nsfid, hash}}, {{hash, url_delivery({url})}});
    std::string const source = w.publish("slow-direct", manifest, w.trusted_comment(1));

    std::unique_ptr<Client> const client = direct_client_with_timeout(source, "slow-direct", 1);
    NSTEST_CHECK_EQ(client->refreshManifest(), 1LL);

    std::vector<Progress> progress;
    BatchResult const result = client->fetchFiles(
        {url}, [&](Progress const& p) { progress.push_back(p); });
    client->flushCallbacks();
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));
    if (!result.files.empty())
        NSTEST_CHECK_EQ(nodestone_test::read_file(result.files.begin()->second.local_path),
                        body);

    NSTEST_CHECK(!progress.empty());
    std::int64_t last_bytes = -1;
    bool saw_partial = false;
    for (Progress const& p : progress)
    {
        NSTEST_CHECK(p.bytes_done >= last_bytes);
        last_bytes = p.bytes_done;
        if (p.bytes_done > 0 && p.bytes_done < static_cast<std::int64_t>(body.size()))
            saw_partial = true;
    }
    NSTEST_CHECK(saw_partial);
    if (!progress.empty())
    {
        NSTEST_CHECK_EQ(progress.back().bytes_done, static_cast<std::int64_t>(body.size()));
        NSTEST_CHECK_EQ(progress.back().bytes_total, static_cast<std::int64_t>(body.size()));
        NSTEST_CHECK_EQ(progress.back().files_done, 1LL);
    }
}

NSTEST_CASE(e2e, a_stalled_direct_body_still_times_out)
{
    World& w = world();

    // Headers arrive immediately, then the first body chunk is held for longer
    // than the request timeout. The idle deadline must still fire while nothing
    // is arriving, instead of turning the timeout into "unlimited".
    std::string const body = nodestone_test::make_blob(0x57A11, 8 * 1024 + 3);
    std::string const rel = "slow/stalled.bin";
    nodestone_test::make_dirs(join(w.origin_root, "slow"));
    nodestone_test::write_file(join(w.origin_root, rel), body);
    w.origin.set_chunked_response("/" + rel, 4 * 1024, std::chrono::milliseconds(1500));

    std::string const url =
        "http://127.0.0.1:" + std::to_string(w.origin.port()) + "/" + rel;
    std::string const hash =
        nodestone::detail::to_hex(nodestone::detail::sha256(body));
    std::string const nsfid = "url:" + nodestone_test::base64_encode(url);
    std::string const manifest =
        make_manifest(1, {}, {{nsfid, hash}}, {{hash, url_delivery({url})}});
    std::string const source = w.publish("stalled-direct", manifest, w.trusted_comment(1));

    std::unique_ptr<Client> const client =
        direct_client_with_timeout(source, "stalled-direct", 1);
    NSTEST_CHECK_EQ(client->refreshManifest(), 1LL);

    auto const started = std::chrono::steady_clock::now();
    bool failed = false;
    try
    {
        client->fetchFiles({url});
    }
    catch (Error const& error)
    {
        failed = error.code() == ErrorCode::DownloadFailed;
    }
    auto const elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now() - started);

    NSTEST_CHECK(failed);
    NSTEST_CHECK(elapsed.count() >= 900);
    NSTEST_CHECK(elapsed.count() < 4000);
}

NSTEST_CASE(e2e, http_get_retries_transient_status_then_succeeds)
{
    World& w = world();
    nodestone_test::make_dirs(join(w.origin_root, "transient"));
    nodestone_test::write_file(join(w.origin_root, "transient/retry.txt"), "recovered");

    detail::HttpClient client;
    client.configure("nodestone-test", 2, 10, 1024 * 1024);
    std::string const url = w.origin.base() + "/transient/retry.txt";
    w.origin.clear_log();
    // Two 503s with Retry-After: 0, then the real response.
    w.origin.set_transient_status("/transient/retry.txt", 2, 503, "0");

    detail::HttpResponse const response = client.get(url);
    NSTEST_CHECK_EQ(response.status, 200L);
    NSTEST_CHECK_EQ(response.body, std::string("recovered"));
    NSTEST_CHECK_EQ(w.origin.count_path("/transient/retry.txt"), 3);
}

NSTEST_CASE(e2e, http_get_does_not_retry_permanent_status)
{
    World& w = world();
    detail::HttpClient client;
    client.configure("nodestone-test", 2, 10, 1024 * 1024);
    w.origin.clear_log();
    w.origin.set_transient_status("/transient/permanent.txt", 4, 404);

    detail::HttpResponse const response =
        client.get(w.origin.base() + "/transient/permanent.txt");
    NSTEST_CHECK_EQ(response.status, 404L);
    NSTEST_CHECK_EQ(w.origin.count_path("/transient/permanent.txt"), 1);
}

NSTEST_CASE(e2e, http_get_does_not_wait_past_the_request_budget)
{
    World& w = world();
    detail::HttpClient client;
    client.configure("nodestone-test", 2, 1, 1024 * 1024);
    w.origin.clear_log();
    // Retry-After exceeds the one-second total budget: the client must return
    // the 503 promptly instead of sleeping for ten seconds or retrying anyway.
    w.origin.set_transient_status("/transient/budget.txt", 1, 503, "30");

    auto const started = std::chrono::steady_clock::now();
    detail::HttpResponse const response = client.get(w.origin.base() + "/transient/budget.txt");
    auto const elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now() - started);

    NSTEST_CHECK_EQ(response.status, 503L);
    NSTEST_CHECK_EQ(w.origin.count_path("/transient/budget.txt"), 1);
    NSTEST_CHECK(elapsed.count() < 3000);
}

NSTEST_CASE(e2e, http_download_reports_the_path_on_write_failure)
{
    World& w = world();
    nodestone_test::write_file(join(w.origin_root, "transient/write-failure.txt"), "payload");
    std::string const target = w.temp.sub("write-failure.bin");
    // A directory where the .part file would be makes opening it fail.
    nodestone_test::make_dirs(target + ".part");

    detail::HttpClient client;
    client.configure("nodestone-test", 2, 10, 1024 * 1024);
    bool failed = false;
    try
    {
        client.download_to_file(w.origin.base() + "/transient/write-failure.txt", target, {});
    }
    catch (Error const& error)
    {
        failed = error.code() == ErrorCode::StorageFailure &&
                 std::string(error.what()).find("cannot open for writing: " + target + ".part") !=
                     std::string::npos;
    }
    NSTEST_CHECK(failed);
}

NSTEST_CASE(e2e, client_create_rejects_invalid_listen_port_ranges)
{
    World& w = world();
    std::string const cache = w.temp.sub("cache-invalid-ports");
    std::string const download = w.temp.sub("download-invalid-ports");
    nodestone_test::make_dirs(cache);
    nodestone_test::make_dirs(download);

    auto rejects = [&](int start, int end, std::string const& expected) {
        ClientOptions options;
        options.enable_dht = false;
        options.enable_lsd = false;
        options.listen_port_start = start;
        options.listen_port_end = end;
        bool rejected = false;
        try
        {
            (void)Client::create(provider_for("http://127.0.0.1:1"), cache, download, options);
        }
        catch (Error const& error)
        {
            rejected = error.code() == ErrorCode::InvalidArgument &&
                       std::string(error.what()).find(expected) != std::string::npos;
        }
        NSTEST_CHECK(rejected);
    };
    rejects(70000, 70000, "listen port");

    // An end below the start leaves the historical default in place when only
    // listen_port_start is customized; it must remain usable as a single port
    // instead of becoming an error.
    ClientOptions options;
    options.enable_dht = false;
    options.enable_lsd = false;
    options.listen_port_start = nodestone_test::free_loopback_port();
    options.listen_port_end = options.listen_port_start - 1;
    NSTEST_CHECK(Client::create(provider_for("http://127.0.0.1:1"), cache, download, options) !=
                 nullptr);
}

NSTEST_CASE(e2e, default_verification_checks_metadata_and_caches_sha1)
{
    World& w = world();
    std::string const artifact_path = "com/example/verify/1.0/verify-1.0.jar";
    std::string const payload = nodestone_test::make_blob(0x5A1A, 9 * 1024 + 17);
    std::string const sha1 = nodestone::detail::sha1(payload);
    std::string const official_url = "https://libraries.minecraft.net/" + artifact_path;

    nodestone_test::make_dirs(dirname_of(join(w.origin_root, artifact_path)));
    nodestone_test::write_file(join(w.origin_root, artifact_path), payload);
    std::string const local_url =
        "http://127.0.0.1:" + std::to_string(w.origin.port()) + "/" + artifact_path;

    std::string const metadata_base =
        write_version_metadata(w, "verify-default-meta", "verify-default", artifact_path,
                               official_url, sha1,
                               static_cast<std::int64_t>(payload.size()));
    std::string const hash =
        nodestone::detail::to_hex(nodestone::detail::sha256(payload));
    std::string const nsfid = "url:" + nodestone_test::base64_encode(official_url);
    std::string const manifest = make_manifest(
        1, {}, {{nsfid, hash}}, {{hash, url_delivery({local_url})}});
    std::string const source =
        w.publish("verify-default", manifest, w.trusted_comment(1));

    ClientOptions options;
    NSTEST_CHECK_EQ(options.metadata_verification, MetadataVerification::Auto);
    options.metadata_base_url = metadata_base;
    options.version_metadata_ids = {"verify-default"};
    Sandbox sandbox("verify-default", source, options);
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);

    BatchResult const first = sandbox.client->fetchFiles({official_url});
    NSTEST_CHECK(first.failures.empty());
    NSTEST_CHECK_EQ(first.files.size(), std::size_t(1));
    if (!first.files.empty())
        NSTEST_CHECK_EQ(nodestone_test::read_file(first.files.begin()->second.local_path),
                        payload);
    NSTEST_CHECK_EQ(first.files_verified, 1);
    NSTEST_CHECK_EQ(first.files_unverifiable, 0);

    std::string const cache_path = join(sandbox.download_dir, ".nsverify.json");
    NSTEST_CHECK(nodestone_test::file_exists(cache_path));
    bool cached = false;
    if (nodestone_test::file_exists(cache_path))
    {
        nlohmann::json const cache =
            nlohmann::json::parse(nodestone_test::read_file(cache_path));
        auto const files = cache.find("files");
        if (files != cache.end() && files->is_object())
        {
            for (auto const& entry : files->items())
            {
                if (entry.value().value("sha1", std::string()) == sha1 &&
                    entry.value().value("size", std::int64_t{-1}) ==
                        static_cast<std::int64_t>(payload.size()))
                {
                    cached = true;
                }
            }
        }
    }
    NSTEST_CHECK(cached);

    BatchResult const second = sandbox.client->fetchFiles({official_url});
    NSTEST_CHECK(second.failures.empty());
    NSTEST_CHECK_EQ(second.files.size(), std::size_t(1));
    NSTEST_CHECK_EQ(second.files_verified, 1);
}

NSTEST_CASE(e2e, metadata_mismatch_removes_the_verified_file)
{
    World& w = world();
    std::string const artifact_path = "com/example/verify-bad/1.0/verify-bad-1.0.jar";
    std::string const payload = nodestone_test::make_blob(0xBAD5EED, 4 * 1024 + 11);
    std::string const wrong_sha1 = nodestone::detail::sha1("different bytes");
    std::string const official_url = "https://libraries.minecraft.net/" + artifact_path;

    nodestone_test::make_dirs(dirname_of(join(w.origin_root, artifact_path)));
    nodestone_test::write_file(join(w.origin_root, artifact_path), payload);
    std::string const local_url =
        "http://127.0.0.1:" + std::to_string(w.origin.port()) + "/" + artifact_path;

    std::string const metadata_base =
        write_version_metadata(w, "verify-bad-meta", "verify-bad", artifact_path,
                               official_url, wrong_sha1,
                               static_cast<std::int64_t>(payload.size()));
    std::string const hash =
        nodestone::detail::to_hex(nodestone::detail::sha256(payload));
    std::string const nsfid = "url:" + nodestone_test::base64_encode(official_url);
    std::string const manifest = make_manifest(
        1, {}, {{nsfid, hash}}, {{hash, url_delivery({local_url})}});
    std::string const source =
        w.publish("verify-bad", manifest, w.trusted_comment(1));

    ClientOptions options;
    options.fail_fast = false;
    options.metadata_base_url = metadata_base;
    options.version_metadata_ids = {"verify-bad"};
    Sandbox sandbox("verify-bad", source, options);
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);

    BatchResult const result = sandbox.client->fetchFiles({official_url});
    NSTEST_CHECK(result.files.empty());
    NSTEST_CHECK_EQ(result.failures.size(), std::size_t(1));
    if (!result.failures.empty())
        NSTEST_CHECK_EQ(result.failures.begin()->second, ErrorCode::IntegrityFailure);

    std::string const expected_path =
        join(sandbox.download_dir, "verify-bad-1.0.jar");
    NSTEST_CHECK(!nodestone_test::file_exists(expected_path));
}

NSTEST_CASE(e2e, cancelling_a_direct_download_interrupts_the_transfer)
{
    World& w = world();

    // Slow enough that cancellation has to interrupt an in-flight body, not
    // merely meet an already-finished download.
    std::string const body = nodestone_test::make_blob(0xCA11CE, 256 * 1024 + 5);
    std::string const rel = "slow/cancel.bin";
    nodestone_test::make_dirs(join(w.origin_root, "slow"));
    nodestone_test::write_file(join(w.origin_root, rel), body);
    w.origin.set_chunked_response("/" + rel, 8 * 1024, std::chrono::milliseconds(150));

    std::string const url =
        "http://127.0.0.1:" + std::to_string(w.origin.port()) + "/" + rel;
    std::string const hash =
        nodestone::detail::to_hex(nodestone::detail::sha256(body));
    std::string const nsfid = "url:" + nodestone_test::base64_encode(url);
    std::string const manifest =
        make_manifest(1, {}, {{nsfid, hash}}, {{hash, url_delivery({url})}});
    std::string const source = w.publish("cancel-direct", manifest, w.trusted_comment(1));

    std::unique_ptr<Client> const client =
        direct_client_with_timeout(source, "cancel-direct", 5);
    NSTEST_CHECK_EQ(client->refreshManifest(), 1LL);

    CancellationToken token;
    std::thread canceller([&] {
        std::this_thread::sleep_for(std::chrono::milliseconds(400));
        token.cancel();
    });

    auto const started = std::chrono::steady_clock::now();
    bool cancelled = false;
    try
    {
        client->fetchFiles({url}, {}, token);
    }
    catch (Error const& error)
    {
        cancelled = error.code() == ErrorCode::Cancelled;
    }
    auto const elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now() - started);
    canceller.join();

    NSTEST_CHECK(cancelled);
    NSTEST_CHECK(elapsed.count() < 2500);
}

NSTEST_CASE(e2e, shutdown_cancels_an_in_flight_direct_download_and_returns_promptly)
{
    World& w = world();

    // Long enough that shutdown has to interrupt the body transfer instead of
    // merely outlasting it.
    std::string const body = nodestone_test::make_blob(0x5D07, 320 * 1024 + 9);
    std::string const rel = "slow/shutdown.bin";
    nodestone_test::make_dirs(join(w.origin_root, "slow"));
    nodestone_test::write_file(join(w.origin_root, rel), body);
    w.origin.set_chunked_response("/" + rel, 8 * 1024, std::chrono::milliseconds(100));

    std::string const url =
        "http://127.0.0.1:" + std::to_string(w.origin.port()) + "/" + rel;
    std::string const hash =
        nodestone::detail::to_hex(nodestone::detail::sha256(body));
    std::string const nsfid = "url:" + nodestone_test::base64_encode(url);
    std::string const manifest =
        make_manifest(1, {}, {{nsfid, hash}}, {{hash, url_delivery({url})}});
    std::string const source =
        w.publish("shutdown-direct", manifest, w.trusted_comment(1));

    std::unique_ptr<Client> const client =
        direct_client_with_timeout(source, "shutdown-direct", 30);
    NSTEST_CHECK_EQ(client->refreshManifest(), 1LL);

    std::atomic<std::int64_t> bytes_seen{0};
    std::atomic<bool> finished{false};
    ErrorCode worker_code = ErrorCode::Ok;
    std::thread worker([&] {
        try
        {
            client->fetchFiles({url}, [&](Progress const& p) {
                bytes_seen.store(p.bytes_done, std::memory_order_relaxed);
            });
        }
        catch (Error const& error)
        {
            worker_code = error.code();
        }
        catch (...)
        {
            worker_code = ErrorCode::StorageFailure;
        }
        finished.store(true, std::memory_order_release);
    });

    auto const wait_started = std::chrono::steady_clock::now();
    while (!finished.load(std::memory_order_acquire) &&
           bytes_seen.load(std::memory_order_relaxed) == 0 &&
           std::chrono::steady_clock::now() - wait_started < std::chrono::seconds(5))
    {
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    NSTEST_CHECK(bytes_seen.load(std::memory_order_relaxed) > 0);
    NSTEST_CHECK(!finished.load(std::memory_order_acquire));

    auto const started = std::chrono::steady_clock::now();
    client->shutdown();
    auto const shutdown_elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now() - started);
    worker.join();

    NSTEST_CHECK(finished.load(std::memory_order_acquire));
    NSTEST_CHECK_EQ(worker_code, ErrorCode::Cancelled);
    NSTEST_CHECK(shutdown_elapsed.count() < 2500);

    bool rejected = false;
    try
    {
        (void)client->refreshManifest();
    }
    catch (Error const& error)
    {
        rejected = error.code() == ErrorCode::NotInitialised;
    }
    NSTEST_CHECK(rejected);
}

// ---------------------------------------------------------------------------
// Housekeeping
// ---------------------------------------------------------------------------

NSTEST_CASE(e2e, prune_and_cache_size_reflect_the_torrent_store)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1, {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash}});
    Sandbox sandbox("prune", w.publish("prune", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // Fetching the file forces the torrent to be cached on disk.
    BatchResult const fetched = sandbox.client->fetchFiles({w.client_json_url});
    NSTEST_CHECK(fetched.failures.empty());

    std::int64_t const with_torrent = sandbox.client->cacheSize();
    std::int64_t const with_torrent_dir = torrent_dir_size(sandbox.cache_dir);
    NSTEST_CHECK(with_torrent > 0);
    NSTEST_CHECK(with_torrent_dir > 0);

    // `prune()` is the "reclaim disk space" button. There is nothing to reclaim
    // here because the current manifest still references this torrent, so the
    // store must survive intact rather than being emptied.
    sandbox.client->prune();
    // Compared on the torrent store, not on `cacheSize()`: pruning re-applies
    // the providers' state first, which writes manifest bookkeeping into the
    // SQLite database, so the cache total legitimately grows while the store
    // that matters here is left untouched.
    NSTEST_CHECK_EQ(torrent_dir_size(sandbox.cache_dir), with_torrent_dir);
    NSTEST_CHECK(nodestone_test::file_exists(
        join(sandbox.cache_dir, ".nodestone/torrents/" + w.torrent.torrenthash + ".torrent")));

    // A retired torrent, on the other hand, is really gone after `prune()`:
    // publish a manifest that no longer lists it, refresh, and the cached
    // .torrent must have disappeared from the store.
    std::string const without_torrent = make_manifest(
        2, {}, {{w.raw_file_nsfid, w.raw_file_hash}},
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});
    w.publish("prune", without_torrent, w.trusted_comment(2));
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 2LL);
    sandbox.client->prune();

    NSTEST_CHECK(!nodestone_test::file_exists(
        join(sandbox.cache_dir, ".nodestone/torrents/" + w.torrent.torrenthash + ".torrent")));
    // Measured on the torrent store rather than through cacheSize(): the whole
    // cache directory also holds the SQLite database, whose -wal file grows
    // while the manifest is being applied, so a comparison of total bytes can
    // legitimately go up even though the retired .torrent was reclaimed.
    NSTEST_CHECK_EQ(torrent_dir_size(sandbox.cache_dir), 0);
}

NSTEST_CASE(e2e, drops_the_torrent_file_once_the_manifest_stops_listing_it)
{
    World& w = world();
    std::string const with_torrent = make_manifest(
        1,
        {{w.torrent.torrenthash, integrated_torrent_delivery(w.torrent.bytes)}},
        {{w.nsfid_by_url[w.client_json_url], w.torrent.torrenthash},
         {w.raw_file_nsfid, w.raw_file_hash}},
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});

    std::string const base = w.publish("retire", with_torrent, w.trusted_comment(1));
    Sandbox sandbox("retire", base);
    sandbox.client->refreshManifest();
    NSTEST_CHECK(sandbox.client->getFile(w.client_json_url, {}).find("client.json") !=
                 std::string::npos);

    std::string const torrent_path =
        join(sandbox.cache_dir, ".nodestone/torrents/" + w.torrent.torrenthash + ".torrent");
    NSTEST_CHECK(nodestone_test::file_exists(torrent_path));

    // The next manifest retires that torrent. Its cache rows, its state row and
    // its .torrent file must all go, or the store would grow without bound.
    std::string const without_torrent = make_manifest(
        2, {}, {{w.raw_file_nsfid, w.raw_file_hash}},
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});
    w.publish("retire", without_torrent, w.trusted_comment(2));
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 2LL);

    NSTEST_CHECK(!nodestone_test::file_exists(torrent_path));
    NSTEST_CHECK_THROWS(sandbox.client->getFile(w.client_json_url, {}), Error, "not present");
}

// ---------------------------------------------------------------------------
// Seeding
// ---------------------------------------------------------------------------

// The seeding path turns the client into a seeder for a torrent whose payload is
// already on disk: it adds the torrent with every file wanted, forces a real
// hash check, and only then reports itself as `seeding`. Reaching that state is
// itself the correctness proof — libtorrent refuses to claim `seeding` unless
// the bytes on disk hash to the torrent's own hashes. This case exercises the
// `content_path` form, where the payload is re-seeded from a directory laid out
// independently of the torrent's own `info["name"]`, because that rename path is
// where a wrong separator or a mis-stripped top-level component would silently
// produce an empty-but-"finished" torrent.
NSTEST_CASE(e2e, seed_torrent_rechecks_disk_and_reaches_seeding)
{
    World& w = world();

    // The fixture torrent's payload was materialised by build_torrent() below
    // `<build>/<name>/...`; that directory is what we hand back as content_path.
    std::string const build_root = w.temp.sub("build");
    std::string const payload_root = join(build_root, "minecraft-1.21-full");

    std::string const torrent_dir = w.temp.sub("seed-torrents");
    nodestone_test::make_dirs(torrent_dir);
    std::string const torrent_file = join(torrent_dir, "fixture.torrent");
    nodestone_test::write_file(torrent_file, w.torrent.bytes);

    // A client whose cache/download dirs are private, with peer discovery off:
    // seeding only needs a listening socket, not the internet.
    std::string const cache_dir = w.temp.sub("cache-seed");
    std::string const dl_dir = w.temp.sub("download-seed");
    nodestone_test::make_dirs(cache_dir);
    nodestone_test::make_dirs(dl_dir);
    ClientOptions options;
    options.enable_dht = false;
    options.enable_lsd = false;
    options.manifest_ttl_seconds = 3600;
    auto client = Client::create(provider_for("http://127.0.0.1:1/unused"), cache_dir, dl_dir, options);

    std::string const hash = client->seedTorrent(torrent_file, {}, payload_root);
    NSTEST_CHECK_EQ(hash, w.torrent.torrenthash);

    // Service the torrent until it has verified the disk and begun seeding.
    std::string state;
    SeedStatus status;
    for (int i = 0; i < 100; ++i)
    {
        status = client->serviceSeed(hash, 100);
        state = status.state;
        if (state == "seeding") break;
    }
    NSTEST_CHECK_EQ(state, std::string("seeding"));
    NSTEST_CHECK_EQ(status.torrenthash, hash);
    NSTEST_CHECK(status.progress >= 1.0f);
    NSTEST_CHECK(status.total_size > 0);
    NSTEST_CHECK_EQ(status.total_done, status.total_size);

    // Pause/resume/stop are the daemon's control surface; none may throw for a
    // torrent that is genuinely loaded.
    client->pauseSeed(hash);
    client->resumeSeed(hash);
    client->stopSeed(hash);
    NSTEST_CHECK_THROWS(client->seedStatus(hash), Error, "not in the session");
}

// A restart is allowed to skip the hash check only while the bytes it verified
// are still the bytes on disk. The fingerprint covers every file the torrent
// was given, so a changed file invalidates the cached completion state and the
// seed falls back to a full check instead of advertising stale data.
NSTEST_CASE(e2e, seeding_reuses_fastresume_and_rechecks_changed_files)
{
    World& w = world();

    std::string const build_root = w.temp.sub("fastresume-build");
    std::string const payload_root = join(build_root, "fastresume-seed");
    FixtureFile const file{"127.0.0.1/fastresume/payload.bin", w.seed_payload_body};
    BuiltTorrent const fixture =
        build_torrent(build_root, "fastresume-seed", {file}, {"https"}, {});
    std::string const payload_path =
        join(payload_root, "127.0.0.1/fastresume/payload.bin");

    std::string const torrent_dir = w.temp.sub("fastresume-torrents");
    nodestone_test::make_dirs(torrent_dir);
    std::string const torrent_file = join(torrent_dir, "fastresume.torrent");
    nodestone_test::write_file(torrent_file, fixture.bytes);

    std::string const cache_dir = w.temp.sub("fastresume-cache");
    std::string const dl_dir = w.temp.sub("fastresume-download");
    std::vector<std::string> logs;

    auto open = [&]() {
        ClientOptions options;
        options.enable_dht = false;
        options.enable_lsd = false;
        options.manifest_ttl_seconds = 3600;
        options.listen_port_start = 0;
        options.listen_port_end = 0;
        auto client = Client::create(provider_for("http://127.0.0.1:1/unused"), cache_dir,
                                     dl_dir, options);
        client->setLogCallback([&logs](int, std::string const& message) {
            logs.push_back(message);
        });
        return client;
    };
    auto said_resumed = [&logs]() {
        return std::any_of(logs.begin(), logs.end(), [](std::string const& line) {
            return line.find("(resumed)") != std::string::npos;
        });
    };
    auto wait_for_seeding = [](Client& client, std::string const& hash) {
        std::string state;
        for (int i = 0; i < 100; ++i)
        {
            SeedStatus const status = client.serviceSeed(hash, 100);
            state = status.state;
            if (state == "seeding") break;
        }
        return state;
    };

    auto client = open();
    std::string const hash = client->seedTorrent(torrent_file, {}, payload_root);
    NSTEST_CHECK_EQ(hash, fixture.torrenthash);
    client->flushCallbacks();
    NSTEST_CHECK(!said_resumed());
    NSTEST_CHECK_EQ(wait_for_seeding(*client, hash), std::string("seeding"));
    client->shutdown();
    client.reset();

    std::string const fastresume_dir = join(cache_dir, ".nodestone/session/fastresume");
    std::string const resume_path = join(fastresume_dir, hash + ".resume");
    std::string const stamp_path = join(fastresume_dir, hash + ".fingerprint.json");
    NSTEST_CHECK(nodestone_test::file_exists(resume_path));
    NSTEST_CHECK(nodestone_test::file_exists(stamp_path));

    // Same bytes and timestamps: the second process trusts the saved state.
    logs.clear();
    client = open();
    client->seedTorrent(torrent_file, {}, payload_root);
    client->flushCallbacks();
    NSTEST_CHECK(said_resumed());
    NSTEST_CHECK_EQ(wait_for_seeding(*client, hash), std::string("seeding"));
    client->shutdown();
    client.reset();

    // Touch the payload without changing its size. The fingerprint mismatch
    // must discard the resume and force libtorrent to verify the file again.
    std::error_code ec;
    auto const previous_mtime = std::filesystem::last_write_time(payload_path, ec);
    NSTEST_CHECK(!ec);
    std::filesystem::last_write_time(payload_path, previous_mtime + std::chrono::seconds(2), ec);
    NSTEST_CHECK(!ec);

    logs.clear();
    client = open();
    client->seedTorrent(torrent_file, {}, payload_root);
    client->flushCallbacks();
    NSTEST_CHECK(!said_resumed());
    NSTEST_CHECK_EQ(wait_for_seeding(*client, hash), std::string("seeding"));
    client->shutdown();
    client.reset();
}

// The point of the seeding path, end to end: bytes leave one client and arrive
// at another, with no web seed anywhere that could have served them.
//
// Every other download case in this file succeeds because an HTTP origin has
// the bytes. Here the fixture's file tree still names `127.0.0.1/seedtest/...`
// — so the web seed URL exists and is tried — but nothing is written to the
// origin, so it 404s. The payload exists on exactly one disk, inside the
// seeder. A correct download therefore proves the peer path: tracker announce,
// peer connection, piece transfer, and the seeder's own upload counter moving.
//
// The upload meter is asserted here too, because "the seeder uploaded" and "the
// client knows it uploaded" are different claims and only the second one makes
// the daily cap enforceable.
NSTEST_CASE(e2e, seeds_bytes_to_a_second_client_over_a_tracker)
{
    World& w = world();

    // -- the rendezvous point ------------------------------------------------
    nodestone_test::TrackerServer tracker;
    tracker.start();
    std::string const tracker_url = tracker.announce_url();

    std::string const hash = w.seed_torrent.torrenthash;
    std::string const nsfid = w.nsfid_by_url[w.seed_payload_url];

    // Nothing serves these bytes: this is what makes the case a peer test.
    NSTEST_CHECK(!nodestone_test::file_exists(
        join(w.origin_root, "seedtest/only-peer-payload.bin")));

    std::string const manifest = make_manifest(
        1, {{hash, integrated_torrent_delivery(w.seed_torrent.bytes)}}, {{nsfid, hash}});
    std::string const base = w.publish("seeding", manifest, w.trusted_comment(1));

    std::string const build_root = w.temp.sub("build");
    std::string const torrent_dir = w.temp.sub("seed-p2p");
    nodestone_test::make_dirs(torrent_dir);
    std::string const torrent_file = join(torrent_dir, "seeding.torrent");
    nodestone_test::write_file(torrent_file, w.seed_torrent.bytes);

    std::int64_t const daily_limit = 1024 * 1024;

    // -- the seeder ---------------------------------------------------------
    //
    // The listening port is a *hint*: the engine falls back to an ephemeral one
    // if the port was taken in the meantime, and announces whichever port it
    // really bound, so the downloader still finds it through the tracker.
    ClientOptions seeder_options;
    seeder_options.enable_dht = false;
    seeder_options.enable_lsd = false;
    seeder_options.manifest_ttl_seconds = 3600;
    seeder_options.connect_timeout_seconds = 10;
    seeder_options.request_timeout_seconds = 30;
    seeder_options.extra_trackers = {tracker_url};
    seeder_options.listen_port_start = nodestone_test::free_loopback_port();
    seeder_options.upload_limits.daily_limit = daily_limit;
    seeder_options.upload_limits.rate_limit = 0;

    // `seeder_log` outlives the client whose callback writes into it.
    std::vector<std::string> seeder_log;
    std::string const seeder_cache = w.temp.sub("cache-p2p-seeder");
    std::string const seeder_download = w.temp.sub("download-p2p-seeder");
    nodestone_test::make_dirs(seeder_cache);
    nodestone_test::make_dirs(seeder_download);

    // A provider URL nothing listens on: this client is never asked to refresh
    // a manifest, only to seed, so it must not need the network for anything
    // beyond the tracker.
    std::string const unreachable = "http://127.0.0.1:1/unused";
    std::unique_ptr<Client> seeder = Client::create(
        provider_for(unreachable), seeder_cache, seeder_download, seeder_options);
    seeder->setLogCallback([&seeder_log](int level, std::string const& message) {
        seeder_log.push_back(std::to_string(level) + ": " + message);
    });

    NSTEST_CHECK_EQ(seeder->seedTorrent(torrent_file, {}, join(build_root, "nodestone-seed-test")),
                    hash);

    std::string state;
    SeedStatus seeder_status;
    auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(60);
    for (;;)
    {
        seeder_status = seeder->serviceSeed(hash, 100);
        state = seeder_status.state;
        if (state == "seeding") break;
        if (std::chrono::steady_clock::now() >= deadline) break;
    }
    NSTEST_CHECK_EQ(state, std::string("seeding"));
    NSTEST_CHECK(seeder_status.progress >= 1.0f);

    // -- the downloader -----------------------------------------------------
    ClientOptions downloader_options;
    downloader_options.extra_trackers = {tracker_url};
    downloader_options.listen_port_start = nodestone_test::free_loopback_port();
    Sandbox downloader("p2p-downloader", base, downloader_options);
    NSTEST_CHECK_EQ(downloader.client->refreshManifest(), 1LL);

    // The download runs on a worker so the seeder can keep servicing its
    // torrent — that is the daemon loop, and libtorrent only accepts incoming
    // connections while the session is being driven. Assertions must not be
    // raised from the worker (an exception there would terminate the process),
    // so the failure is captured and reported after the join.
    CancellationToken cancel;
    std::atomic<bool> finished{false};
    BatchResult result;
    std::string worker_error;
    std::thread worker([&] {
        try
        {
            result = downloader.client->downloadFiles({FileRequest{nsfid, {}}}, {}, cancel);
        }
        catch (Error const& error)
        {
            worker_error = error.what();
        }
        catch (std::exception const& error)
        {
            worker_error = error.what();
        }
        catch (...)
        {
            worker_error = "unknown failure";
        }
        finished = true;
    });

    deadline = std::chrono::steady_clock::now() + std::chrono::seconds(60);
    while (!finished.load() && std::chrono::steady_clock::now() < deadline)
    {
        seeder->serviceSeed(hash, 100);
        // serviceSeed returns as soon as the torrent is seeding, so without a
        // pause this loop would be a hot spin for the length of the download.
        std::this_thread::sleep_for(std::chrono::milliseconds(20));
    }
    if (!finished.load()) cancel.cancel();
    worker.join();

    if (!worker_error.empty())
        NSTEST_FAIL("the peer-to-peer download failed: " + worker_error);
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));

    // The bytes are the fixture's, and they cannot have come from anywhere but
    // the seeder: the origin has no copy of the file at all.
    std::string const downloaded = result.files.begin()->second.local_path;
    NSTEST_CHECK(nodestone_test::file_exists(downloaded));
    std::string const downloaded_bytes = nodestone_test::read_file(downloaded);
    NSTEST_CHECK_EQ(downloaded_bytes.size(), w.seed_payload_body.size());
    NSTEST_CHECK(downloaded_bytes == w.seed_payload_body);

    // -- it really was a peer transfer --------------------------------------
    SeedStatus const after_transfer = seeder->seedStatus(hash);
    NSTEST_CHECK(after_transfer.total_upload > 0);
    NSTEST_CHECK_EQ(after_transfer.state, std::string("seeding"));

    // Both clients announced the torrent, so the swarm the downloader joined
    // was one the tracker knew about; distinct listening ports mean two real
    // peers rather than one client talking to itself.
    // A BT v2 InfoHash is 32 bytes, but an HTTP announce carries the truncated
    // 20-byte form that BEP-52 defines, so the tracker's record is the first 40
    // hex characters of the v2 hash.
    std::string const announced_hash = hash.substr(0, 40);
    NSTEST_CHECK(tracker.announce_count(announced_hash) > 0);
    std::vector<int> const announcing = tracker.announcing_ports(announced_hash);
    NSTEST_CHECK(announcing.size() >= 2);

    // -- the downloader can seed what it just downloaded --------------------
    //
    // The bytes are on the downloader's own disk, under the download layout
    // (`<download_dir>/<host>/<sub>`, with no directory named after the
    // torrent). `planSeed()` is the SDK's description of that layout, and the
    // paths it derives must be the files the download actually wrote -- that is
    // the self-consistency the seeding contract rests on.
    SeedPlan const reseed_plan = downloader.client->planSeed(hash);
    NSTEST_CHECK(reseed_plan.complete());
    NSTEST_CHECK_EQ(reseed_plan.torrenthash, hash);
    NSTEST_CHECK(!reseed_plan.files.empty());
    for (SeedFilePlan const& file : reseed_plan.files)
        NSTEST_CHECK(nodestone_test::file_exists(file.expected_path));

    // Seeding from that plan reaches `seeding` without the caller supplying a
    // single path: libtorrent only claims that state after hashing the payload,
    // so a layout mistake would surface here as a torrent stuck at 0%.
    NSTEST_CHECK_EQ(downloader.client->seedDownloaded(hash), hash);
    std::string reseed_state;
    auto reseed_deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);
    for (;;)
    {
        reseed_state = downloader.client->serviceSeed(hash, 100).state;
        if (reseed_state == "seeding") break;
        if (std::chrono::steady_clock::now() >= reseed_deadline) break;
    }
    NSTEST_CHECK_EQ(reseed_state, std::string("seeding"));
    downloader.client->stopSeed(hash);

    // A hash this client never downloaded has no cached `.torrent`, so there is
    // no layout to describe; the plan call says so instead of inventing paths.
    NSTEST_CHECK_THROWS(downloader.client->planSeed(std::string(64, '0')), Error,
                        "no cached torrent");

    // -- upload metering ----------------------------------------------------
    //
    // `uploadedToday()` is the meter, not the raw libtorrent counter, and it is
    // folded in by the client's service tick — so poll it while servicing,
    // instead of reading it the instant the transfer ends.
    std::int64_t uploaded = 0;
    deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);
    while (std::chrono::steady_clock::now() < deadline)
    {
        uploaded = seeder->uploadedToday();
        if (uploaded > 0) break;
        seeder->serviceSeed(hash, 100);
        std::this_thread::sleep_for(std::chrono::milliseconds(20));
    }
    if (uploaded <= 0)
        NSTEST_FAIL(
            "the seeder uploaded " + std::to_string(after_transfer.total_upload) +
            " bytes, but uploadedToday() is still 0: the seeding loop has to fold the "
            "session's upload delta into the meter (TorrentEngine::service_upload_budget(), "
            "as Client::downloadFiles already does), otherwise the daily cap can never be "
            "enforced while a client is only seeding");

    NSTEST_CHECK(uploaded > 0);
    NSTEST_CHECK(seeder->uploadedToday() == uploaded);
    NSTEST_CHECK_EQ(seeder->remainingDailyUpload(), daily_limit - uploaded);

    // A client without a daily allowance reports "unlimited" rather than a
    // number, so a launcher can tell the two apart.
    Sandbox unlimited("p2p-unlimited", base);
    NSTEST_CHECK_EQ(unlimited.client->remainingDailyUpload(), -1LL);
    NSTEST_CHECK_EQ(unlimited.client->uploadedToday(), 0LL);

    // -- the counter survives a restart -------------------------------------
    //
    // The meter is flushed to disk at most every ~5 s, so a counter read
    // immediately after a transfer may not be on disk yet. Wait past that
    // window, tick once more, and only then tear the client down.
    std::this_thread::sleep_for(std::chrono::seconds(6));
    seeder->serviceSeed(hash, 100);
    std::int64_t const before_restart = seeder->uploadedToday();
    NSTEST_CHECK(before_restart > 0);

    seeder.reset(); // destroys the client, which writes its state out

    std::unique_ptr<Client> reloaded = Client::create(
        provider_for(unreachable), seeder_cache, seeder_download, seeder_options);
    std::int64_t const after_restart = reloaded->uploadedToday();
    NSTEST_CHECK(after_restart > 0);
    // Not equality: a flush between the last tick and the shutdown may have
    // been skipped, in which case the reloaded counter is behind by design.
    NSTEST_CHECK(after_restart <= before_restart);
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------
// `listTorrents()` is what a launcher uses to show "which versions can I get"
// and to pick the newest one. It must reflect the signature-verified manifest —
// every published torrent, delivered by URL or inline, with the display name
// pulled from the magnet link — and must not require resolving any of them.
NSTEST_CASE(e2e, set_options_reconfigures_a_running_client)
{
    World& w = world();
    std::string const manifest = make_manifest(1, {}, {});
    std::string const base = w.publish("set-options", manifest, w.trusted_comment(1));
    Sandbox sandbox("set-options", base);

    // Every knob a launcher's settings screen touches, changed in one call. If
    // `setOptions()` only stored the struct, the engine and the HTTP client
    // would still run the old values and the accessor would lie.
    ClientOptions next = sandbox.client->options();
    next.upload_limits.rate_limit = 262144;
    next.upload_limits.daily_limit = std::int64_t(3) << 30;
    next.connect_timeout_seconds = 11;
    next.request_timeout_seconds = 44;
    next.stall_timeout_seconds = 7;
    next.max_parallel_torrents = 2;
    next.web_seed_stall_timeout_seconds = 5;
    next.web_seed_dwell_seconds = 2;
    next.metadata_verification = MetadataVerification::Mojang;
    next.source_filter = ClientOptions::SourceFilter::MirrorOnly;
    sandbox.client->setOptions(next);

    ClientOptions const after = sandbox.client->options();
    NSTEST_CHECK_EQ(after.upload_limits.rate_limit, 262144LL);
    NSTEST_CHECK_EQ(after.upload_limits.daily_limit, std::int64_t(3) << 30);
    NSTEST_CHECK_EQ(after.connect_timeout_seconds, 11);
    NSTEST_CHECK_EQ(after.request_timeout_seconds, 44);
    NSTEST_CHECK_EQ(after.stall_timeout_seconds, 7);
    NSTEST_CHECK_EQ(after.max_parallel_torrents, 2);
    NSTEST_CHECK_EQ(after.web_seed_stall_timeout_seconds, 5);
    NSTEST_CHECK_EQ(after.metadata_verification, MetadataVerification::Mojang);

    // The quota is re-derived in the engine, not just remembered here.
    NSTEST_CHECK_EQ(sandbox.client->uploadLimits().rate_limit, 262144LL);
    NSTEST_CHECK_EQ(sandbox.client->uploadLimits().daily_limit, std::int64_t(3) << 30);
    NSTEST_CHECK_EQ(sandbox.client->remainingDailyUpload(), std::int64_t(3) << 30);

    // A setting the session was built from is refused, not silently accepted:
    // the sockets are already open, so "it worked" would be a lie.
    {
        ClientOptions bad = sandbox.client->options();
        bad.session_state_path = bad.session_state_path + "-elsewhere";
        bool threw = false;
        try { sandbox.client->setOptions(bad); }
        catch (Error const& error) {
            threw = true;
            NSTEST_CHECK(error.code() == ErrorCode::InvalidArgument);
            NSTEST_CHECK(std::string(error.what()).find("session_state_path") != std::string::npos);
        }
        NSTEST_CHECK(threw);
    }
    // And so is a negative quota.
    {
        ClientOptions bad = sandbox.client->options();
        bad.upload_limits.rate_limit = -1;
        NSTEST_CHECK_THROWS(sandbox.client->setOptions(bad), Error, "negative");
    }

    // A refused call must leave the previous values in place.
    NSTEST_CHECK_EQ(sandbox.client->options().upload_limits.rate_limit, 262144LL);
}

NSTEST_CASE(e2e, lists_every_published_torrent_from_the_verified_manifest)
{
    World& w = world();

    // One torrent delivery carrying a display name in its magnet *and* a URL —
    // v0.11 allows both to be published together and the client prefers the
    // URL, so this is the shape a real publisher emits — plus one inline raw
    // file, which lives in the separate `assets.direct_file` container.
    std::vector<std::string> const torrent_urls{"http://127.0.0.1:1/torrents/x.torrent"};
    nlohmann::json both_deliveries = url_delivery(torrent_urls);
    both_deliveries["magnetic"] =
        "magnet:?xt=urn:btmh:1220" + w.torrent.torrenthash +
        "&dn=minecraft-1.21-full&tr=http%3A%2F%2F127.0.0.1%3A1%2Fannounce";

    std::map<std::string, std::string> raw_kv;
    raw_kv.insert({w.nsfid_by_url[w.jar_url], w.torrent.torrenthash});
    raw_kv.insert({w.raw_file_nsfid, w.raw_file_hash});

    std::string const manifest = make_manifest(
        1,
        {{w.torrent.torrenthash, both_deliveries}},
        raw_kv,
        {{w.raw_file_hash, integrated_raw_file_delivery(w.raw_file_body)}});

    Sandbox sandbox("listing", w.publish("listing", manifest, w.trusted_comment(1)));

    // Listing before any explicit refresh must fetch and verify the manifest.
    //
    // Only the torrent appears: `assets.direct_file` is keyed by whole-file
    // SHA-256, not by InfoHash, so its entries have no swarm and are not
    // torrents. A listing that reported them would promise a seedable torrent
    // that does not exist, which is why the published raw file is here.
    std::vector<TorrentListing> const listing = sandbox.client->listTorrents();
    NSTEST_CHECK_EQ(listing.size(), std::size_t(1));
    NSTEST_CHECK_EQ(listing[0].torrenthash, w.torrent.torrenthash);
    NSTEST_CHECK_EQ(listing[0].delivery_kind, std::string("url"));
    NSTEST_CHECK_EQ(listing[0].name, std::string("minecraft-1.21-full"));
    NSTEST_CHECK(!listing[0].torrent_url.empty());
    NSTEST_CHECK_EQ(listing[0].magnet.substr(0, 8), std::string("magnet:?"));
    NSTEST_CHECK_EQ(listing[0].total_size, -1LL);

    // The direct file is still reachable by the URL the launcher knows; it is
    // simply not a torrent listing.
    std::string const raw_local = sandbox.client->getFile(w.raw_file_url);
    NSTEST_CHECK(nodestone_test::file_exists(raw_local));
}

// ---------------------------------------------------------------------------
// Content encoding
// ---------------------------------------------------------------------------

namespace {

/**
 * Sets the origin's compression mode for the duration of a case.
 *
 * The servers live for the whole process, so a case that forgot to restore this
 * would change what every later case receives.
 */
struct CompressionGuard {
    CompressionGuard(HttpServer& server, Compression mode)
        : m_server(server), m_previous(server.compression())
    {
        m_server.set_compression(mode);
    }
    ~CompressionGuard() { m_server.set_compression(m_previous); }
    CompressionGuard(CompressionGuard const&) = delete;
    CompressionGuard& operator=(CompressionGuard const&) = delete;

private:
    HttpServer& m_server;
    Compression m_previous;
};

} // namespace

NSTEST_CASE(e2e, decodes_a_gzip_encoded_torrent_from_an_http_source)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" + std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});

    // Encoding is on for the manifest fetch too, so the small documents the
    // client reads on every launch are covered by the same code path as the
    // torrent itself.
    CompressionGuard const compression(w.origin, Compression::gzip);
    Sandbox sandbox("gzip", w.publish("gzip", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // The offer is what makes the server encode at all; without it this case
    // would silently test nothing.
    NSTEST_CHECK(w.origin.last_accept_encoding().find("gzip") != std::string::npos);

    BatchResult const result =
        sandbox.client->fetchFiles({"https://127.0.0.1/assets/objects/1/1a/1abc"});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(nodestone_test::read_file(result.files.begin()->second.local_path),
                    std::string("small asset\n"));

    // The decoded torrent still had to hash to its advertised Target Hash, so
    // reaching this point means the bytes were reconstructed exactly.
    std::string const cached = join(sandbox.cache_dir, ".nodestone/torrents/" +
                                                           w.small_torrent.torrenthash +
                                                           ".torrent");
    NSTEST_CHECK(nodestone_test::file_exists(cached));
    NSTEST_CHECK_EQ(nodestone_test::read_file(cached), w.small_torrent.bytes);
}

NSTEST_CASE(e2e, refuses_a_compressed_body_that_ended_early)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" + std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});

    Sandbox sandbox("gzip-truncated", w.publish("gzip-truncated", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // Only from here on is the body truncated: the manifest above had to load
    // normally or this case would fail for the wrong reason.
    CompressionGuard const compression(w.origin, Compression::gzip_truncated);

    try
    {
        sandbox.client->getTorrent(w.small_torrent.torrenthash, {});
        NSTEST_FAIL("getTorrent() should have rejected a body that ended mid-stream");
    }
    catch (Error const& error)
    {
        // The gzip stream never reported its end, so the payload is not known
        // to be complete and must not be cached as if it were.
        NSTEST_CHECK_EQ(error.code(), ErrorCode::TorrentUnavailable);
        NSTEST_CHECK(std::string(error.what()).find("ended before the stream did")
                     != std::string::npos);
    }

    std::string const cached = join(sandbox.cache_dir, ".nodestone/torrents/" +
                                                           w.small_torrent.torrenthash +
                                                           ".torrent");
    NSTEST_CHECK(!nodestone_test::file_exists(cached));
}

// ---------------------------------------------------------------------------
// Proxy
// ---------------------------------------------------------------------------

namespace {

/**
 * Exports proxy settings for the duration of a case.
 *
 * The engine reads them once, when the session starts, so the variables must be
 * in place before the Sandbox (and therefore the client) is created. They are
 * restored afterwards because every other case in the file assumes a direct
 * connection.
 */
struct ProxyEnvironment {
    explicit ProxyEnvironment(std::string http_proxy_value, std::string no_proxy_value = {})
    {
        set("http_proxy", http_proxy_value);
        set("HTTP_PROXY", http_proxy_value);
        set("no_proxy", no_proxy_value);
        set("NO_PROXY", no_proxy_value);
    }
    ~ProxyEnvironment()
    {
        for (char const* name : {"http_proxy", "HTTP_PROXY", "no_proxy", "NO_PROXY"})
            set(name, {});
    }
    ProxyEnvironment(ProxyEnvironment const&) = delete;
    ProxyEnvironment& operator=(ProxyEnvironment const&) = delete;

private:
    static void set(char const* name, std::string const& value)
    {
#ifdef _WIN32
        _putenv_s(name, value.c_str());
#else
        if (value.empty()) unsetenv(name);
        else setenv(name, value.c_str(), 1);
#endif
    }
};

/**
 * Clears the engine's proxy selection for the case's lifetime.
 *
 * `parse_proxy_endpoint` only accepts http, socks5 and socks5h, so pointing the
 * engine at the http fixture is just the way to turn its proxy setting off.
 * Without this the engine would follow `all_proxy` and sit behind an
 * unreachable proxy, which is not what a web-seed case is testing.
 */
struct EngineProxyEnvironment {
    explicit EngineProxyEnvironment(std::string value)
    {
        set(value);
    }
    ~EngineProxyEnvironment()
    {
        set({});
    }
    EngineProxyEnvironment(EngineProxyEnvironment const&) = delete;
    EngineProxyEnvironment& operator=(EngineProxyEnvironment const&) = delete;

private:
    static void set(std::string const& value)
    {
#ifdef _WIN32
        _putenv_s("all_proxy", value.c_str());
        _putenv_s("ALL_PROXY", value.c_str());
#else
        if (value.empty())
        {
            unsetenv("all_proxy");
            unsetenv("ALL_PROXY");
        }
        else
        {
            setenv("all_proxy", value.c_str(), 1);
            setenv("ALL_PROXY", value.c_str(), 1);
        }
#endif
    }
};

} // namespace

NSTEST_CASE(e2e, fetches_web_seeds_through_the_configured_proxy)
{
    World& w = world();

    // The proxy stands in front of the origin, so a request arriving there with
    // an absolute URL is proof that the engine relayed web-seed traffic instead
    // of connecting to the origin itself.
    nodestone_test::HttpProxy proxy;
    proxy.start();

    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" + std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});

    ProxyEnvironment const environment(proxy.base());
    Sandbox sandbox("proxy", w.publish("proxy", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // The manifest fetch itself is HttpClient's path, already covered; what this
    // case is about starts after it.
    proxy.clear_log();

    BatchResult const result =
        sandbox.client->fetchFiles({"https://127.0.0.1/assets/objects/1/1a/1abc"});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(nodestone_test::read_file(result.files.begin()->second.local_path),
                    std::string("small asset\n"));

    // Absolute-form request for the web seed, i.e. the payload was pulled
    // through the proxy rather than directly.
    NSTEST_CHECK(proxy.saw_url_containing("/assets/objects/1/1a/1abc"));

    // And the diagnostics agree with what actually happened.
    std::string const diagnostics = sandbox.client->diagnostics();
    NSTEST_CHECK(diagnostics.find("web seed proxy:") != std::string::npos);
    NSTEST_CHECK(diagnostics.find(proxy.base()) != std::string::npos);
}

NSTEST_CASE(e2e, honours_no_proxy_for_web_seeds)
{
    World& w = world();

    nodestone_test::HttpProxy proxy;
    proxy.start();

    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" + std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});

    // A proxy is configured, but every web seed lives on 127.0.0.1, which this
    // no_proxy exempts. The engine has one proxy setting for the whole session,
    // so the exemption has to be applied per web seed -- that is the behaviour
    // under test.
    ProxyEnvironment const environment(proxy.base(), "127.0.0.1");
    // Keep the engine itself off the proxy: this case is about the web seeds.
    EngineProxyEnvironment const engine_environment({});
    Sandbox sandbox("no-proxy", w.publish("no-proxy", manifest, w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    proxy.clear_log();
    w.origin.clear_log();

    BatchResult const result =
        sandbox.client->fetchFiles({"https://127.0.0.1/assets/objects/1/1a/1abc"});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(nodestone_test::read_file(result.files.begin()->second.local_path),
                    std::string("small asset\n"));

    // Nothing at all should have reached the proxy for the payload.
    NSTEST_CHECK_EQ(proxy.count_containing("/assets/objects/1/1a/1abc"), 0);
    // ... and the payload really was fetched, so "no proxy" did not mean "no
    // download": the origin served the object directly.
    NSTEST_CHECK(w.origin.saw_path("/assets/objects/1/1a/1abc"));
}

NSTEST_CASE(e2e, fetches_web_seeds_through_a_socks5_proxy)
{
    World& w = world();

    // The fixture is both the proxy and the origin: the signed lock and the
    // manifest it names are published under its own authority, so the only way
    // the bytes can arrive is a SOCKS5 CONNECT it unwraps itself. The origin's
    // HTTP server is not used at all.
    //
    // The payload travels inside the manifest (an `integrated` raw file), which
    // keeps this case to exactly one proxied hop -- the manifest GET -- rather
    // than also covering the HTTP client's other paths.
    nodestone_test::Socks5Proxy proxy;
    proxy.start_origin(w.origin_root);
    proxy.start();

    // The payload the engine pulls is served by the ordinary origin; the web
    // seed the manifest names is the fixture, because that is what the engine
    // dials and therefore what the tunnel has to carry.
    std::string const body = "small asset\n";
    std::string const object_url = "https://127.0.0.1/assets/objects/1/1a/1abc";
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" + std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode(object_url), w.small_torrent.torrenthash}});

    // The lock, its manifest and the engine all go through the same proxy, the
    // way one exported socks5:// setting covers them. Only the proxy's own
    // authority is exempt: that is the origin.
    ProxyEnvironment const environment(proxy.base("socks5"),
                                       "127.0.0.1:" + std::to_string(proxy.port()));
    EngineProxyEnvironment const engine_environment(proxy.base("socks5"));
    Sandbox sandbox("socks5", w.publish("socks5", manifest, w.trusted_comment(1)));
    // The log is cleared before the refresh: the manifest GET is the hop under
    // test, so it has to be the traffic that gets recorded.
    proxy.clear_log();
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);

    BatchResult const result = sandbox.client->fetchFiles({object_url});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));
    if (!result.files.empty())
        NSTEST_CHECK_EQ(nodestone_test::read_file(result.files.begin()->second.local_path), body);

    // The web seed itself was fetched down the tunnel.
    NSTEST_CHECK(proxy.saw_url_containing("/assets/objects/1/1a/1abc"));
    NSTEST_CHECK(proxy.tunnels() >= 1);

    // The manifest was fetched through a tunnel: socks5:// resolves names here,
    // so the target arrives as an address.
    NSTEST_CHECK(proxy.saw_path("/src/socks5/" NODESTONE_NCP_PATH_VERSION "/minecraft/latest.json"));
    NSTEST_CHECK(proxy.tunnels() >= 1);
    std::vector<std::string> const targets = proxy.targets();
    NSTEST_CHECK(!targets.empty());
    if (!targets.empty()) NSTEST_CHECK_EQ(targets.front(), std::string("127.0.0.1"));

    // And the diagnostics agree with what actually happened for web seeds.
    std::string const diagnostics = sandbox.client->diagnostics();
    NSTEST_CHECK(diagnostics.find("web seed proxy:") != std::string::npos);
    NSTEST_CHECK(diagnostics.find(proxy.base("socks5")) != std::string::npos);
}

NSTEST_CASE(e2e, sends_socks5_credentials_to_the_proxy)
{
    World& w = world();

    nodestone_test::Socks5Proxy proxy;
    proxy.start_origin(w.origin_root);
    proxy.start();
    proxy.set_auth("nodestone", "s3cret");

    // The payload the engine pulls is served by the ordinary origin; the web
    // seed the manifest names is the fixture, because that is what the engine
    // dials and therefore what the tunnel has to carry.
    std::string const body = "small asset\n";
    std::string const object_url = "https://127.0.0.1/assets/objects/1/1a/1abc";
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" + std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode(object_url), w.small_torrent.torrenthash}});

    // The proxy refuses a greeting that does not offer method 0x02 and a frame
    // that does not match, so a completed fetch is proof that the user name and
    // password reached the wire in RFC 1929 form.
    std::string const proxy_url =
        "socks5://nodestone:s3cret@127.0.0.1:" + std::to_string(proxy.port());
    ProxyEnvironment const environment(proxy_url, "127.0.0.1:" + std::to_string(proxy.port()));
    EngineProxyEnvironment const engine_environment(proxy_url);
    Sandbox sandbox("socks5-auth", w.publish("socks5-auth", manifest, w.trusted_comment(1)));
    // The log is cleared before the refresh: the manifest GET is the hop under
    // test, so it has to be the traffic that gets recorded.
    proxy.clear_log();
    NSTEST_CHECK_EQ(sandbox.client->refreshManifest(), 1LL);

    BatchResult const result = sandbox.client->fetchFiles({object_url});
    NSTEST_CHECK(result.failures.empty());
    NSTEST_CHECK_EQ(result.files.size(), std::size_t(1));
    if (!result.files.empty())
        NSTEST_CHECK_EQ(nodestone_test::read_file(result.files.begin()->second.local_path), body);

    // The web seed itself was fetched down the tunnel, through the credential.
    NSTEST_CHECK(proxy.saw_url_containing("/assets/objects/1/1a/1abc"));
    NSTEST_CHECK(proxy.tunnels() >= 1);
    NSTEST_CHECK(proxy.saw_path("/src/socks5-auth/" NODESTONE_NCP_PATH_VERSION "/minecraft/latest.json"));
    // socks5:// resolves names here, so the tunnel target is an address.
    NSTEST_CHECK(proxy.tunnels() >= 1);
    NSTEST_CHECK_EQ(proxy.named_targets(), 0);
}

// ---------------------------------------------------------------------------
// Path handling
// ---------------------------------------------------------------------------

/** Copies a directory tree; the fixture has no helper for it. */
void copy_tree(std::string const& from, std::string const& to)
{
    std::error_code ec;
    std::filesystem::create_directories(to, ec);
    for (auto const& entry : std::filesystem::recursive_directory_iterator(from, ec))
    {
        std::string const relative = entry.path().lexically_relative(from).string();
        std::string const target = join(to, relative);
        if (entry.is_directory())
            std::filesystem::create_directories(target, ec);
        else
            std::filesystem::copy_file(entry.path(), target, ec);
    }
}

// The delivery path with Chinese directory names: one character the ANSI code
// page cannot spell is enough to make a file unopenable later, so this is the
// case that used to leave the client convinced a download had failed after it
// had actually written every byte somewhere else.
NSTEST_CASE(e2e, delivers_into_a_chinese_directory)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" +
                                      std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});

    // 中文 / 缓存 / 下载, spelled as UTF-8 bytes rather than as wide literals so
    // the test binary's source encoding cannot matter.
    std::string const root = w.temp.sub("\xE4\xB8\xAD\xE6\x96\x87");
    std::string const download = join(root, "\xE4\xB8\x8B\xE8\xBD\xBD");
    Sandbox sandbox(w.publish("chinese-delivery", manifest, w.trusted_comment(1)),
                    join(root, "\xE7\xBC\x93\xE5\xAD\x98"), download);
    sandbox.client->refreshManifest();

    BatchResult const result =
        sandbox.client->fetchFiles({"https://127.0.0.1/assets/objects/1/1a/1abc"});
    NSTEST_CHECK(result.failures.empty());
    std::string const path = result.files.begin()->second.local_path;
    NSTEST_CHECK(nodestone_test::file_exists(path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(path), std::string("small asset\n"));

    // The bytes landed where the caller asked, not where a re-encoding put them.
    NSTEST_CHECK(path.find(download) == 0);
    // The cache database was created under the Chinese root as well.
    NSTEST_CHECK(nodestone_test::file_exists(
        join(sandbox.cache_dir, ".nodestone/cache/nsci.db")));
}

#if defined(_WIN32)
// MAX_PATH is where unprefixed Win32 stops, and a download directory below it
// is the case that used to build a tree nothing could read back: libtorrent
// added the prefix for its own writes, the SDK did not for its reads, and the
// client reported a complete file as missing forever.
NSTEST_CASE(e2e, downloads_into_a_path_beyond_max_path)
{
    World& w = world();
    std::string const manifest = make_manifest(
        1,
        {{w.small_torrent.torrenthash,
          nlohmann::json{{"url", {"http://127.0.0.1:" +
                                      std::to_string(w.origin.port()) +
                                      "/torrents/small.torrent"}}}}},
        {{"url:" + nodestone_test::base64_encode("https://127.0.0.1/assets/objects/1/1a/1abc"),
          w.small_torrent.torrenthash}});

    // Only the download directory is long: the cache root has its own budget
    // (SQLite cannot open a database path of MAX_PATH or more).
    std::string const root = w.temp.deep(300);
    Sandbox sandbox(w.publish("long-delivery", manifest, w.trusted_comment(1)),
                    w.temp.sub("cache-long"), join(root, "download"));
    NSTEST_CHECK(sandbox.download_dir.size() > 260);

    sandbox.client->refreshManifest();
    BatchResult const result =
        sandbox.client->fetchFiles({"https://127.0.0.1/assets/objects/1/1a/1abc"});
    NSTEST_CHECK(result.failures.empty());
    std::string const path = result.files.begin()->second.local_path;
    NSTEST_CHECK(path.size() > 260);
    NSTEST_CHECK(nodestone_test::file_exists(path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(path), std::string("small asset\n"));
}
#endif

// Seeding reads the payload back off disk before it can serve it, so a payload
// under a Chinese path exercises the same conversion from the other direction.
NSTEST_CASE(e2e, seeds_from_a_chinese_content_path)
{
    World& w = world();

    std::string const payload_root = join(w.temp.sub("build"), "minecraft-1.21-full");
    std::string const chinese_root = join(w.temp.sub("\xE4\xB8\xAD\xE6\x96\x87"), "minecraft");
    copy_tree(payload_root, chinese_root);

    std::string const torrent_dir = w.temp.sub("seed-torrents-chinese");
    nodestone_test::make_dirs(torrent_dir);
    std::string const torrent_file = join(torrent_dir, "fixture.torrent");
    nodestone_test::write_file(torrent_file, w.torrent.bytes);

    std::string const cache_dir = w.temp.sub("cache-seed-chinese");
    std::string const dl_dir = w.temp.sub("download-seed-chinese");
    ClientOptions options;
    options.enable_dht = false;
    options.enable_lsd = false;
    options.manifest_ttl_seconds = 0;
    auto client = Client::create(provider_for("http://127.0.0.1:1/unused"), cache_dir, dl_dir,
                                 options);

    std::string const hash = client->seedTorrent(torrent_file, {}, chinese_root);
    NSTEST_CHECK_EQ(hash, w.torrent.torrenthash);

    std::string state;
    SeedStatus status;
    for (int i = 0; i < 100; ++i)
    {
        status = client->serviceSeed(hash, 100);
        state = status.state;
        if (state == "seeding") break;
    }
    // "seeding" is only reachable once every piece has been read back and
    // hashed, so this is the assertion that the Chinese path was readable.
    NSTEST_CHECK_EQ(state, std::string("seeding"));
    NSTEST_CHECK(status.progress >= 1.0f);
    NSTEST_CHECK_EQ(status.total_done, status.total_size);
}

// ---------------------------------------------------------------------------
// Seeding an installed version in place
// ---------------------------------------------------------------------------
//
// `seedVersion()` is the launcher-facing half of the seeding API: it takes the
// `versions/<id>/<id>.json` a launcher already has on disk and turns the
// installed tree into a seeder. What makes that claim testable rather than
// merely plausible:
//
//   * the fixture installs the three kinds of file a version really consists of
//     (client JAR, Maven library, asset object named only by the asset index) at
//     the paths a launcher uses, and the torrent's file tree spells the
//     Mojang-original URLs of exactly those files. A correct run therefore means
//     the URL -> NSFID -> torrent mapping the client computed agreed with the one
//     the publisher computed;
//   * nothing tells the SDK which files to seed: the version document is the
//     only input, so every file that gets advertised was re-derived from it;
//   * the install is asserted to be untouched afterwards (same SHA-1s, same
//     sizes, and no byte-identical second copy anywhere in the cache), because
//     "nothing is copied, nothing is hard-linked" is part of what the call
//     promises.
//
// The client hands the engine per-file targets relative to the shared save path,
// and the engine resolves them against that save path -- so the cases below say
// nothing about the process working directory and pass from any directory.
namespace {

/** Sum of the sizes of every regular file below `dir`, recursively. */
std::int64_t bytes_under(std::string const& dir)
{
    std::error_code ec;
    if (!std::filesystem::is_directory(dir, ec)) return 0;
    std::int64_t total = 0;
    for (auto const& entry : std::filesystem::recursive_directory_iterator(dir, ec))
    {
        if (!entry.is_regular_file(ec)) continue;
        total += static_cast<std::int64_t>(entry.file_size(ec));
    }
    return total;
}

/**
 * True when some regular file below `dir` holds exactly `content`.
 *
 * This is how "seeding copies nothing" is proven: a growth bound alone would not
 * distinguish a stray payload copy from SQLite's own write-ahead log.
 */
bool holds_a_copy_of(std::string const& dir, std::string const& content)
{
    std::error_code ec;
    if (!std::filesystem::is_directory(dir, ec)) return false;
    for (auto const& entry : std::filesystem::recursive_directory_iterator(dir, ec))
    {
        if (!entry.is_regular_file(ec)) continue;
        if (static_cast<std::int64_t>(entry.file_size(ec)) !=
            static_cast<std::int64_t>(content.size()))
            continue;
        try {
            if (nodestone_test::read_file(entry.path().string()) == content) return true;
        }
        catch (std::exception const&) {
            continue;
        }
    }
    return false;
}

/**
 * Services `torrenthash` until it reports `wanted_state`, or fails after 60 s.
 *
 * The states come from libtorrent and both mean "the payload on disk has been
 * verified": a torrent whose every piece is wanted reports "seeding", one whose
 * pieces are partly filtered out (`dont_download`) reports "finished". Neither is
 * an error; being stuck in "downloading" is, because nothing here has a peer or
 * a web seed to fetch the missing pieces from.
 */
SeedStatus service_until(Client& client, std::string const& torrenthash,
                         std::string const& wanted_state)
{
    auto const deadline = std::chrono::steady_clock::now() + std::chrono::seconds(60);
    SeedStatus status;
    while (std::chrono::steady_clock::now() < deadline)
    {
        status = client.serviceSeed(torrenthash, 100);
        if (status.state == wanted_state) return status;
        if (status.state == "error") break;
    }
    if (status.state != wanted_state)
        NSTEST_FAIL("torrent " + torrenthash + " never reported \"" + wanted_state +
                    "\" within 60 s (last state: " + status.state + ")");
    return status;
}

/**
 * A launcher-shaped install of one version, plus the torrent that carries it.
 *
 * Layout (what every launcher in the ecosystem produces):
 *
 *   <root>/versions/1.21.4/1.21.4.json   the version document
 *   <root>/versions/1.21.4/1.21.4.jar    downloads.client
 *   <root>/libraries/com/example/lib/1.0/lib-1.0.jar
 *   <root>/assets/indexes/1.21.json      downloads.assetIndex
 *   <root>/assets/objects/<ab>/<sha1>    the one object that index names
 */
struct SeedVersionFixture {
    nstest::TempDir temp;

    std::string root;
    std::string version_id;
    std::string version_json;
    std::string jar_path;
    std::string library_path;
    std::string asset_path;
    std::string asset_index_path;

    /**
     * The version directory (`<root>/versions/1.21.4`): `SeedVersionOptions::
     * seed_dir` names this one, not the game root, and the client JAR is
     * resolved as `<seed_dir>/<id>.jar` from it.
     */
    std::string version_dir;
    /** The shared roots that live next to `versions/` in a launcher install. */
    std::string assets_root;
    std::string libraries_root;

    /** The Mojang-original URLs the version document publishes. */
    std::string jar_url;
    std::string library_url;
    std::string asset_url;

    /** The same files as the torrent spells them: origin host + URL path. */
    std::string jar_rel_path;
    std::string library_rel_path;
    std::string asset_rel_path;

    /** Byte content and SHA-1 of the installed payload, for later comparison. */
    std::string jar_body;
    std::string library_body;
    std::string asset_body;
    std::string jar_sha1;

    BuiltTorrent torrent;

    /** The size `seedVersion()` should advertise: every installed file. */
    std::int64_t installed_size = 0;

    explicit SeedVersionFixture(std::string const& label) : temp(label), version_id("1.21.4")
    {
        root = temp.sub("game");
        assets_root = join(root, "assets");
        libraries_root = join(root, "libraries");

        version_dir = join(root, "versions/" + version_id);
        version_json = join(version_dir, version_id + ".json");
        jar_path = join(version_dir, version_id + ".jar");
        library_path = join(libraries_root, "com/example/lib/1.0/lib-1.0.jar");
        asset_index_path = join(assets_root, "indexes/1.21.json");

        // The JAR is deliberately several pieces long: the seeder has to verify
        // real data, not one tiny Merkle leaf.
        jar_body = nodestone_test::make_blob(0x1D2C3B4A, 40 * 1024 + 123);
        library_body = "a maven artifact\n";
        asset_body = "an asset object, named only by its sha1\n";
        jar_sha1 = nodestone::detail::sha1(jar_body);

        // An asset object is only knowable through the asset index: its name *is*
        // the digest of its bytes, and the index is the only document that lists
        // it, so the object cannot be discovered any other way.
        std::string const asset_hash = nodestone::detail::sha1(asset_body);
        std::string const asset_below = asset_hash.substr(0, 2) + "/" + asset_hash;
        asset_path = join(assets_root, "objects/" + asset_below);

        nlohmann::json index;
        index["objects"] = nlohmann::json::object();
        index["objects"]["minecraft/sounds/step.ogg"] = {
            {"hash", asset_hash}, {"size", static_cast<std::int64_t>(asset_body.size())}};
        std::string const asset_index = index.dump();

        nodestone_test::make_dirs(version_dir);
        nodestone_test::make_dirs(dirname_of(library_path));
        nodestone_test::make_dirs(dirname_of(asset_path));
        nodestone_test::make_dirs(dirname_of(asset_index_path));
        nodestone_test::write_file(jar_path, jar_body);
        nodestone_test::write_file(library_path, library_body);
        nodestone_test::write_file(asset_path, asset_body);
        nodestone_test::write_file(asset_index_path, asset_index);

        jar_url = "https://127.0.0.1/versions/" + version_id + "/" + version_id + ".jar";
        library_url = "https://127.0.0.1/libraries/com/example/lib/1.0/lib-1.0.jar";
        // The SDK builds asset URLs against the resources host itself, so the
        // fixture has to use the same spelling for the object to be resolvable.
        asset_url = "https://resources.download.minecraft.net/" + asset_below;

        jar_rel_path = "127.0.0.1/versions/" + version_id + "/" + version_id + ".jar";
        library_rel_path = "127.0.0.1/libraries/com/example/lib/1.0/lib-1.0.jar";
        asset_rel_path = "resources.download.minecraft.net/" + asset_below;

        nlohmann::json document;
        document["id"] = version_id;
        document["type"] = "release";
        document["assets"] = "1.21";
        document["downloads"] = {
            {"client",
             {{"url", jar_url},
              {"sha1", jar_sha1},
              {"size", static_cast<std::int64_t>(jar_body.size())}}},
            {"assetIndex",
             {{"id", "1.21"},
              // Never fetched: the local copy of the index is what a real
              // install has, and the SDK prefers it.
              {"url", "https://127.0.0.1/v1/packages/" + std::string(40, 'c') + "/1.21.json"},
              {"sha1", nodestone::detail::sha1(asset_index)},
              {"size", static_cast<std::int64_t>(asset_index.size())}}},
        };
        document["libraries"] = nlohmann::json::array(
            {{{"name", "com.example:lib:1.0"},
              {"downloads",
               {{"artifact",
                 {{"path", "com/example/lib/1.0/lib-1.0.jar"},
                  {"url", library_url},
                  {"sha1", nodestone::detail::sha1(library_body)},
                  {"size", static_cast<std::int64_t>(library_body.size())}}}}}}});
        nodestone_test::write_file(version_json, document.dump(2));

        // `mirrors` stays empty: seeding never downloads, so the torrent does not
        // have to say where its payload could be fetched from.
        torrent = build_torrent(temp.sub("build"),
                                "minecraft-" + version_id + "-seedversion",
                                {{jar_rel_path, jar_body},
                                 {library_rel_path, library_body},
                                 {asset_rel_path, asset_body}},
                                {"https"}, {});

        installed_size = static_cast<std::int64_t>(jar_body.size() + library_body.size() +
                                                   asset_body.size());
    }
};

/** The manifest that publishes `fixture`'s torrent under its three NSFIDs. */
std::string seed_version_manifest(SeedVersionFixture const& fixture, long long revision)
{
    std::map<std::string, std::string> raw_kv;
    for (std::string const& url : {fixture.jar_url, fixture.library_url, fixture.asset_url})
        raw_kv["url:" + nodestone_test::base64_encode(url)] = fixture.torrent.torrenthash;

    return make_manifest(
        revision,
        {{fixture.torrent.torrenthash, integrated_torrent_delivery(fixture.torrent.bytes)}},
        raw_kv);
}

} // namespace

NSTEST_CASE(e2e, seed_version_advertises_the_installed_files_in_place)
{
    World& w = world();
    SeedVersionFixture fixture("seed-version");

    Sandbox sandbox("seed-version",
                    w.publish("seed-version", seed_version_manifest(fixture, 1),
                              w.trusted_comment(1)));
    sandbox.client->refreshManifest();

    // `seedVersion()` seeds what the manifest already published, so the torrent
    // has to be in the store first -- which is exactly the state a launcher is in
    // right after it installed the version through this SDK.
    DeliveryResult const obtained = sandbox.client->getTorrentForUrl(fixture.jar_url);
    NSTEST_CHECK_EQ(int(obtained.kind()), int(DeliveryResult::Kind::Torrent));
    NSTEST_CHECK_EQ(obtained.torrent().torrenthash, fixture.torrent.torrenthash);
    NSTEST_CHECK_EQ(obtained.torrent().real_file_count, 3);

    std::int64_t const cache_before = bytes_under(sandbox.cache_dir);

    // `seed_dir` names the version directory; the asset and library roots are
    // siblings of `versions/`, which the document cannot express, so a launcher
    // passes them.
    SeedVersionOptions options;
    options.version_json = fixture.version_json;
    options.seed_dir = fixture.version_dir;
    options.assets_dir = fixture.assets_root;
    options.libraries_dir = fixture.libraries_root;

    SeedVersionResult const result = sandbox.client->seedVersion(options);

    // The document's own id, not something inferred from the file names.
    NSTEST_CHECK_EQ(result.version_id, fixture.version_id);
    NSTEST_CHECK_EQ(result.torrents_added, std::size_t(1));
    NSTEST_CHECK_EQ(result.torrent_hashes.size(), std::size_t(1));
    NSTEST_CHECK_EQ(result.torrent_hashes.front(), fixture.torrent.torrenthash);

    // The client JAR, the library and the asset object: every file the version is
    // made of, and nothing else (the asset index is metadata, not payload).
    NSTEST_CHECK_EQ(result.files_seeded, std::size_t(3));
    NSTEST_CHECK_EQ(result.files_missing, std::size_t(0));
    NSTEST_CHECK_EQ(result.files_unknown, std::size_t(0));
    NSTEST_CHECK(result.missing.empty());
    NSTEST_CHECK(result.unknown.empty());

    // Nothing was copied: the install is byte-identical, and no second copy of
    // the payload appeared in the store or the download directory.
    NSTEST_CHECK_EQ(nodestone::detail::sha1(nodestone_test::read_file(fixture.jar_path)),
                    fixture.jar_sha1);
    NSTEST_CHECK_EQ(nodestone_test::read_file(fixture.library_path), fixture.library_body);
    NSTEST_CHECK_EQ(nodestone_test::read_file(fixture.asset_path), fixture.asset_body);
    NSTEST_CHECK(!holds_a_copy_of(sandbox.cache_dir, fixture.jar_body));
    NSTEST_CHECK(!holds_a_copy_of(sandbox.download_dir, fixture.jar_body));
    // The store legitimately grows (a .torrent, SQLite pages, resume data), but
    // not by the size of a payload.
    NSTEST_CHECK(bytes_under(sandbox.cache_dir) - cache_before < fixture.installed_size);

    // Seeding starts as a recheck of what is already on disk and ends as a swarm
    // member: every wanted piece verified, nothing downloaded.
    SeedStatus const status = service_until(*sandbox.client, fixture.torrent.torrenthash,
                                            "seeding");
    NSTEST_CHECK_EQ(status.torrenthash, fixture.torrent.torrenthash);
    NSTEST_CHECK(status.progress >= 1.0f);
    NSTEST_CHECK_EQ(status.total_size, fixture.installed_size);
    NSTEST_CHECK_EQ(status.total_done, fixture.installed_size);
    NSTEST_CHECK_EQ(status.total_download, std::int64_t(0));
    NSTEST_CHECK_EQ(status.total_upload, std::int64_t(0));

    // The status surface a daemon polls agrees with what the call returned.
    NSTEST_CHECK_EQ(sandbox.client->seedStatus(fixture.torrent.torrenthash).torrenthash,
                    fixture.torrent.torrenthash);

    sandbox.client->stopSeed(fixture.torrent.torrenthash);
    NSTEST_CHECK_THROWS(sandbox.client->seedStatus(fixture.torrent.torrenthash), Error,
                        "not in the session");
}

NSTEST_CASE(e2e, seed_version_reports_installed_files_that_are_missing)
{
    World& w = world();
    SeedVersionFixture fixture("seed-version-missing");

    // A half-installed version: the library was never unpacked, or a cleaner
    // removed it. Everything else is present.
    std::error_code ec;
    NSTEST_CHECK(std::filesystem::remove(fixture.library_path, ec));
    NSTEST_CHECK(!nodestone_test::file_exists(fixture.library_path));

    Sandbox sandbox("seed-version-missing",
                    w.publish("seed-version-missing", seed_version_manifest(fixture, 1),
                              w.trusted_comment(1)));
    sandbox.client->refreshManifest();
    sandbox.client->getTorrentForUrl(fixture.jar_url);

    SeedVersionOptions options;
    options.version_json = fixture.version_json;
    options.seed_dir = fixture.version_dir;
    options.assets_dir = fixture.assets_root;
    options.libraries_dir = fixture.libraries_root;

    SeedVersionResult const result = sandbox.client->seedVersion(options);

    // One absent file does not stop the version from being seeded, but it is
    // reported: a launcher shows it as "N files missing" instead of silently
    // claiming the whole version is being served.
    NSTEST_CHECK_EQ(result.torrents_added, std::size_t(1));
    NSTEST_CHECK_EQ(result.files_seeded, std::size_t(2));
    NSTEST_CHECK_EQ(result.files_missing, std::size_t(1));
    NSTEST_CHECK_EQ(result.files_unknown, std::size_t(0));
    NSTEST_CHECK_EQ(result.missing.size(), std::size_t(1));
    NSTEST_CHECK_EQ(result.missing.front(), fixture.library_rel_path);

    // The absent file is marked `dont_download`, so the swarm only ever
    // advertises what is actually on disk -- and libtorrent reports that filtered
    // torrent as "finished" rather than "seeding", which is the honest state for
    // "complete for the wanted subset".
    std::int64_t const wanted =
        fixture.installed_size - static_cast<std::int64_t>(fixture.library_body.size());
    SeedStatus const status =
        service_until(*sandbox.client, fixture.torrent.torrenthash, "finished");
    NSTEST_CHECK_EQ(status.total_size, wanted);
    NSTEST_CHECK_EQ(status.total_done, wanted);
    NSTEST_CHECK_EQ(status.total_download, std::int64_t(0));

    // The present files are still exactly where they were, and the missing one
    // was not re-created.
    NSTEST_CHECK_EQ(nodestone::detail::sha1(nodestone_test::read_file(fixture.jar_path)),
                    fixture.jar_sha1);
    NSTEST_CHECK_EQ(nodestone_test::read_file(fixture.asset_path), fixture.asset_body);
    NSTEST_CHECK(!nodestone_test::file_exists(fixture.library_path));

    sandbox.client->stopSeed(fixture.torrent.torrenthash);
}

NSTEST_CASE(e2e, seed_version_does_not_count_directories_or_wrong_sized_files)
{
    World& w = world();
    SeedVersionFixture fixture("seed-version-wrong-shape");

    // A directory in place of a library and a truncated asset object: both
    // names exist, but neither is the regular file of the documented size.
    std::error_code ec;
    NSTEST_CHECK(std::filesystem::remove(fixture.library_path, ec));
    nodestone_test::make_dirs(fixture.library_path);
    NSTEST_CHECK(std::filesystem::is_directory(fixture.library_path));
    nodestone_test::write_file(fixture.asset_path, "too short");

    Sandbox sandbox("seed-version-wrong-shape",
                    w.publish("seed-version-wrong-shape",
                              seed_version_manifest(fixture, 1), w.trusted_comment(1)));
    sandbox.client->refreshManifest();
    sandbox.client->getTorrentForUrl(fixture.jar_url);

    SeedVersionOptions options;
    options.version_json = fixture.version_json;
    options.seed_dir = fixture.version_dir;
    options.assets_dir = fixture.assets_root;
    options.libraries_dir = fixture.libraries_root;

    SeedVersionResult const result = sandbox.client->seedVersion(options);

    NSTEST_CHECK_EQ(result.torrents_added, std::size_t(1));
    NSTEST_CHECK_EQ(result.files_seeded, std::size_t(1));
    NSTEST_CHECK_EQ(result.files_missing, std::size_t(2));
    NSTEST_CHECK_EQ(result.files_unknown, std::size_t(0));
    NSTEST_CHECK_EQ(result.missing.size(), std::size_t(2));
    NSTEST_CHECK(std::find(result.missing.begin(), result.missing.end(),
                           fixture.library_rel_path) != result.missing.end());
    NSTEST_CHECK(std::find(result.missing.begin(), result.missing.end(),
                           fixture.asset_rel_path) != result.missing.end());

    // Only the JAR is wanted; neither malformed path is repaired or downloaded.
    SeedStatus const status =
        service_until(*sandbox.client, fixture.torrent.torrenthash, "finished");
    std::int64_t const jar_size = static_cast<std::int64_t>(fixture.jar_body.size());
    NSTEST_CHECK_EQ(status.total_size, jar_size);
    NSTEST_CHECK_EQ(status.total_done, jar_size);
    NSTEST_CHECK_EQ(status.total_download, std::int64_t(0));
    NSTEST_CHECK(std::filesystem::is_directory(fixture.library_path));
    NSTEST_CHECK_EQ(nodestone_test::read_file(fixture.asset_path), std::string("too short"));

    sandbox.client->stopSeed(fixture.torrent.torrenthash);
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------
int main(int argc, char** argv)
{
    clear_proxy_environment();
    return nstest::run_all(argc, argv);
}
