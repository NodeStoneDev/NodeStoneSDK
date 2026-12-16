/*
 * Nodestone Client SDK — public C++ API.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * This is the interface a Minecraft: Java Edition launcher talks to. The flow
 * a launcher goes through is:
 *
 *   1. Build a Provider from the constants the launcher was compiled with
 *      (namespace, manifest sources, minisign public keys).
 *   2. Client::create() with a cache directory and a download directory.
 *   3. client->refreshManifest() once per launch (or let the SDK do it on
 *      demand).
 *   4. client->getFile(url) / client->getFiles(urls) for everything the
 *      launcher needs to download, passing Mojang's ORIGINAL URLs.
 *   5. client->downloadFiles(requests) to fetch the bytes.
 *   6. optionally client->seedTorrent() plus setUploadLimits() to give
 *      something back without blowing a metered uplink.
 *
 * A client can hold several providers at once. Each provider pins its own
 * namespace and trust root, so a launcher that ships the official Minecraft
 * manifest and a self-hosted one registers both and the SDK resolves every
 * URL against whichever provider publishes it, in registration order.
 *
 * Two rules the SDK cannot enforce for the launcher, and which the protocol
 * requires:
 *
 *   - URLs handed to the SDK must be the official Mojang ones, never a mirror
 *     URL. The SDK itself decides which mirror to use.
 *   - Before downloading any file belonging to a game version, the launcher
 *     must first request that version's `<version>.json` and
 *     `<asset_index>.json` through the SDK. Those two files are what cause the
 *     large version torrent to be fetched and expanded, so smaller files from
 *     the same torrent can then be resolved.
 */

#ifndef NODESTONE_CLIENT_H
#define NODESTONE_CLIENT_H

#include "nodestone/defaults.h"
#include "nodestone/export.h"
#include "nodestone/types.h"

#include <atomic>
#include <functional>
#include <map>
#include <memory>
#include <string>
#include <vector>

namespace nodestone {

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

/**
 * The static description of one Nodestone-manifest publisher.
 *
 * A launcher ships these constants. They are the trust root: the namespace
 * pins which manifest may be used, and the public keys pin who may sign it.
 */
struct NS_API Provider {
    /**
     * The manifest namespace to use, e.g. "minecraft". Every fetched manifest
     * must declare exactly this value, otherwise it is rejected.
     */
    std::string namespace_id;

    /**
     * Ordered list of manifest base URLs, e.g.
     * "https://compass.nodest.one". The SDK requests
     * `<base>/v011/<namespace>/latest.json` from each in turn until one
     * verifies.
     */
    std::vector<std::string> urls;

    /**
     * Base64 minisign public keys ("RW..."), any one of which may sign the
     * manifest. Rotating a key means shipping a release that lists both the
     * old and the new key.
     */
    std::vector<std::string> minisign_keys;

    /**
     * Whether a legacy minisign signature may sign this provider's manifest.
     *
     * NCP v0.11 signs the BLAKE2b-512 prehash of `latest.json` (minisign's
     * "ED" algorithm). The legacy "Ed" variant, which signs the file bytes
     * directly, is exactly what an attacker can produce without re-hashing a
     * manifest they tampered with, so the protocol requires rejecting it. The
     * switch exists only so an operator running an old publisher can opt back
     * in; leave it off.
     */
    bool allow_legacy_signatures = false;

    /** The provider used for the official Minecraft namespace. */
    static Provider minecraft();
};

/**
 * What the current network link costs the user.
 *
 * The SDK reads this from the operating system on Windows (Network List
 * Manager) and otherwise only learns it from `Client::setNetworkCost()`. A
 * value of `Unknown` never changes behaviour: an undetected cost must not turn
 * uploads off for somebody on an ordinary connection.
 */
enum class NetworkCost : int {
    /** Nothing is known: no probe ran, or it failed, or it cannot answer here. */
    Unknown = 0,
    /** An ordinary, unmetered link. */
    Unmetered = 1,
    /** A billed or otherwise expensive link (mobile data, roaming, a data cap). */
    Metered = 2,
};

/**
 * The upload budget a launcher may set at runtime.
 *
 * Both limits are enforced against the BitTorrent session, so they cover peer
 * uploads for every torrent the client seeds. Web-seed traffic is
 * download-only and is never affected.
 *
 * `daily_limit` is counted in UTC days and persists across process restarts,
 * so restarting a launcher does not hand a user a fresh upload allowance. When
 * the day's budget is exhausted the session keeps its connections but stops
 * uploading until the next UTC midnight, at which point the configured
 * `rate_limit` is restored automatically.
 */
struct NS_API UploadLimits {
    /** Aggregate upload payload cap in bytes per second. 0 = unlimited. */
    std::int64_t rate_limit = 0;
    /** Maximum payload bytes uploaded per UTC day. 0 = unlimited. */
    std::int64_t daily_limit = 0;
};

/**
 * Whether this client may upload on the current network.
 *
 * The upload budget above cannot express "do not upload at all": throttling the
 * session to 1 B/s leaves DHT, tracker announces and LSD untouched, and a
 * 1 B/s peer connection cannot even finish a BitTorrent handshake before the
 * 10 s handshake timeout. The only way to actually stay off the wire is to not
 * be in the swarm, which is what this policy does — it pauses seeding torrents
 * and refuses new ones while the link is metered.
 *
 * The defaults are safe for a launcher that says nothing: seeding on a metered
 * link is off, uploads for torrents that are still downloading are kept (an
 * upload-free leecher gets choked by tit-for-tat, and the magnet fallback has
 * nothing but peers to fetch from), and the cost is probed from the OS.
 */
struct NS_API UploadPolicy {
    /**
     * Whether seeding is allowed on a metered link.
     *
     * `false` (the default) pauses every torrent that is already seeding and
     * makes `Client::seedTorrent()` fail with `ErrorCode::UploadDisabled`.
     * Torrents paused this way are resumed by the SDK when the link stops being
     * metered; torrents the launcher paused itself are left alone.
     */
    bool seed_on_metered = false;

    /**
     * Whether uploads stay allowed while a torrent is downloading on a metered
     * link. Turn this off to clamp the whole session to 1 B/s on such a link.
     *
     * This is session-wide, not per state: with it off, seeding is degraded
     * too, so it only makes sense together with `seed_on_metered = false`.
     */
    bool upload_while_downloading = true;

    /**
     * Whether the SDK should ask the operating system about the link cost.
     *
     * Windows only: the Network List Manager reports mobile, roaming and
     * data-capped connections. Elsewhere the cost stays `Unknown` until the
     * launcher calls `Client::setNetworkCost()`.
     */
    bool detect_network_cost = true;
};

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------

/**
 * Whether downloaded files are cross-checked against the SHA-1 hashes in
 * Minecraft's own version metadata.
 *
 * The manifest already proves what a file is *supposed* to be: every entry
 * carries a torrent hash and a path, and the torrent's piece hashes are
 * verified by the BitTorrent engine. This switch adds a second, independent
 * witness, fetched from Mojang (or a mirror of it) rather than from the
 * Nodestone source, which is what catches a manifest publisher that is
 * authoritative but wrong, and a mirror serving truncated bytes.
 *
 * The check only covers URLs whose identity can be derived from the official
 * metadata: library JARs (`kMojangLibrariesHost`), asset objects
 * (`kMojangResourcesHost`), the client JAR, and the version's own
 * `.json`/asset-index documents. Anything else is downloaded unverified and
 * counted in `Client::diagnostics()`.
 *
 * `Auto` is the default. Verification actually runs when at least one version
 * id is supplied; it costs one small metadata fetch per version id and a one
 * time SHA-1 pass per downloaded file (results are cached in
 * `<download_dir>/.nsverify.json`).
 */
enum class MetadataVerification {
    /** No extra verification. The manifest and the torrents are the only check. */
    Disabled = 0,
    /** Verify against `kMojangMetadataBaseUrl`. */
    Mojang = 1,
    /** Verify against `kBmclapiMetadataBaseUrl`. */
    Bmclapi = 2,
    /** Try Mojang first and fall back to BMCLAPI when it is unreachable. */
    Auto = 3,
};

/**
 * Tuning knobs. The defaults are what a launcher should use; they exist so
 * that tests can shrink timeouts and so that a self-hosted deployment can be
 * tuned without forking the SDK.
 *
 * Every field here is re-appliable at runtime through `Client::setOptions()`
 * except the ones the client's identity depends on (the providers, the cache
 * directory and the manifest sources); `setOptions()` documents that split and
 * rejects the immutable half with `Error(InvalidArgument)` instead of ignoring
 * it.
 */
struct NS_API ClientOptions {
    /** How long a fetched manifest stays authoritative, in seconds. */
    int manifest_ttl_seconds = 60;

    /** Per-source HTTP connect timeout and total timeout, in seconds. */
    int connect_timeout_seconds = 10;
    int request_timeout_seconds = 60;

    /**
     * How long a torrent may go without payload progress before it is
     * abandoned, in seconds. 0 disables the check.
     *
     * This is a payload-byte-progress window, not a "no peers" window: any byte
     * of progress resets it, and connected peers that transfer nothing still
     * count as a stall. A web seed holding a live TCP connection open while it
     * serves no bytes is exactly the case this catches — `request_timeout_seconds`
     * never fires for it, because the connection is never idle at the socket
     * level, and `num_peers` stays non-zero.
     */
    int stall_timeout_seconds = 30;

    /** Largest `latest.json` the SDK will accept, in bytes. */
    std::int64_t max_manifest_bytes = 32 * 1024 * 1024;

    /** Largest .torrent the SDK will accept, in bytes. */
    std::int64_t max_torrent_bytes = 32 * 1024 * 1024;

    /** How many manifest sources to try before giving up. */
    int max_sources_to_try = 4;

    /**
     * Directory holding the libtorrent session's own state.
     *
     * The session's settings and DHT state live here, together with per-torrent
     * fastresume data and a fingerprint of the files it covers. A restarted
     * client reuses that completion state only while every covered file still
     * has the recorded size and modification time; anything else forces a full
     * hash check. Callers still re-add downloads and seeds after constructing
     * the client, as before.
     */
    std::string session_state_path;

    /**
     * TCP port range for the BitTorrent peer listener: libtorrent tries
     * `listen_port_start` first and then increments up to `listen_port_end`
     * when a port is taken. 0 for `listen_port_start` picks an ephemeral port;
     * 0 for `listen_port_end` (or an end below the start) means "do not try a
     * range": only `listen_port_start` is used.
     */
    int listen_port_start = 6881;
    int listen_port_end = 6891;

    /**
     * Extra trackers appended to every torrent the SDK adds. Nodestone
     * torrents are designed to work without trackers (they are web-seed
     * driven), but peer exchange and a DHT bootstrap improve throughput.
     */
    std::vector<std::string> extra_trackers;

    /** Whether the BitTorrent DHT may be used to find peers. */
    bool enable_dht = true;
    /** Whether LSD (local peer discovery) may be used. */
    bool enable_lsd = false;

    /**
     * Maximum number of concurrent HTTP web-seed connections per torrent.
     *
     * Nodestone torrents are downloaded over pure-HTTP web seeds: every file
     * is mapped to one or more URL seeds (its origin host plus any ns-mirrors
     * configured for that host), so a single version can expose dozens of
     * independently connectable seeds. libtorrent's stock default of 3 caps
     * the engine to three TCP streams, which leaves most of a fast HTTP source
     * idle. Raising this drives many parallel range requests and is the single
     * biggest lever on pure-HTTP download throughput; 0 selects the SDK
     * default (32).
     */
    int max_web_seed_connections = 32;

    /**
     * How long a web seed may hold a connection open without delivering one
     * byte before it is treated as stalled, in seconds. 0 disables the check.
     *
     * This is the per-source counterpart of `stall_timeout_seconds`, which is
     * per torrent and only ever fails a download. A stalled web seed is instead
     * demoted: its connection is dropped immediately, the source that was
     * waiting behind it takes the free slot, and the torrent keeps going. That
     * asymmetry is deliberate — one slow mirror is normal, and failing the
     * whole download over it is what `stall_timeout_seconds` used to do.
     *
     * The default is short on purpose. A healthy HTTP source delivers its
     * first block within a second or two; waiting the full request timeout
     * behind a black-holed host is what makes a download feel stuck.
     */
    int web_seed_stall_timeout_seconds = 15;

    /**
     * Payload bytes a web seed must deliver within one stall window to count
     * as healthy. Defaults to 1: any progress at all keeps a seed alive.
     *
     * Raise it to demote seeds that trickle. Note that this is compared per
     * `web_seed_stall_timeout_seconds` window, not per second: 10 with a
     * 15-second window means "at least 10 bytes per 15 seconds".
     */
    int web_seed_stall_rate_bytes = 1;

    /**
     * Grace period after a web seed connects during which the stall policy does
     * not apply, in seconds. Keeps a source that is merely slow to start
     * (TLS handshake, cold CDN) from being demoted before it has had a chance.
     */
    int web_seed_dwell_seconds = 8;

    /**
     * How many times one web seed may be demoted before it is dropped for the
     * rest of the session. Each demotion moves it behind every seed with a
     * lower count, so a source that keeps stalling ends up last and eventually
     * stops being tried at all.
     */
    int web_seed_stall_limit = 24;

    /**
     * Maximum number of torrents downloaded at the same time within one
     * `downloadFiles()` call. 0 or less means no limit.
     *
     * Each torrent in flight contributes up to `max_web_seed_connections` HTTP
     * streams, so this is the knob that bounds aggregate network load: 8
     * torrents is 256 potential connections by default, which a launcher with a
     * handful of large version files will saturate before the server does.
     */
    int max_parallel_torrents = 8;

    /**
     * Upload budget applied when the client starts. Launchers normally leave
     * this alone at construction time and call `Client::setUploadLimits()`
     * once the user's settings are known.
     */
    UploadLimits upload_limits;

    /**
     * Which HTTP sources a torrent may use as web seeds when a launcher wants
     * to constrain delivery to one path.
     *
     * Nodestone torrents map every file to its origin URL and, through the
     * torrent's ``ns-mirrors`` metadata, to mirror prefixes serving the same
     * bytes. Both are registered as web seeds by default, which is what a
     * normal download wants: whichever source answers first wins.
     */
    enum class SourceFilter {
        /** Origin and mirrors both compete. The default. */
        Both = 0,
        /** Only the ``ns-mirrors`` prefixes; the origin is never contacted. */
        MirrorOnly = 1,
        /** Only origin hosts; mirrors are never contacted. */
        OriginOnly = 2,
    };

    SourceFilter source_filter = SourceFilter::Both;

    /**
     * Whether to cross-check downloaded files against Mojang's or BMCLAPI's
     * SHA-1 hashes. See `MetadataVerification`; enabled by default when
     * version metadata ids are supplied.
     */
    MetadataVerification metadata_verification = MetadataVerification::Auto;

    /**
     * Base URL the version metadata is fetched from. Empty means "the endpoint
     * `metadata_verification` implies": `defaults::kMojangMetadataBaseUrl`,
     * `defaults::kBmclapiMetadataBaseUrl`, or Mojang with BMCLAPI as the
     * fallback for `Auto`. Point it at a local mirror to keep verification
     * working on a network where neither is reachable.
     */
    std::string metadata_base_url;

    /** Timeout for one metadata document fetch, in seconds. */
    int metadata_timeout_seconds = 15;

    /**
     * Version ids whose metadata is loaded up front, e.g. {"1.20.4"}.
     *
     * Verification needs the version document, and the SDK cannot always infer
     * the id from a URL. Listing ids here makes verification reach every file
     * of those versions, including libraries whose URLs do not name a version.
     * Ids are loaded lazily anyway when `downloadFiles()` or `seedVersion()`
     * names them explicitly, so this is an optimization, not a requirement.
     */
    std::vector<std::string> version_metadata_ids;

    /**
     * When true, a failed file download fails the whole `downloadFiles()`
     * call. When false, per-file failures are collected in `BatchResult`.
     */
    bool fail_fast = true;

    /**
     * User agent for manifest and .torrent fetches.
     *
     * Built from NODESTONE_SDK_VERSION_STRING by the preprocessor, so the
     * default tracks the SDK version and stays a compile-time constant.
     */
    std::string user_agent = "NodestoneSDK/" NODESTONE_SDK_VERSION_STRING;

    /** Overrides the SDK version string reported in diagnostics. */
    std::string client_id;
};

// ---------------------------------------------------------------------------
// Cancellation and progress
// ---------------------------------------------------------------------------

/**
 * A cooperative cancellation flag. Copyable so a caller can hand a copy to a
 * worker thread and still cancel from the UI thread.
 */
class NS_API CancellationToken {
public:
    CancellationToken() : m_flag(std::make_shared<std::atomic<bool>>(false)) {}
    void cancel() const { m_flag->store(true); }
    bool cancelled() const { return m_flag->load(); }

private:
    std::shared_ptr<std::atomic<bool>> m_flag;
};

/** Progress of a batch download. */
struct NS_API Progress {
    /** Files completed so far, and the total the batch asked for. */
    int files_done = 0;
    int files_total = 0;
    /**
     * Bytes downloaded so far, and the batch's total expected payload.
     * `bytes_done` is monotonic across a batch; the terminal frame reports
     * `files_done == files_total` and `current_nsfid` empty.
     */
    std::int64_t bytes_done = 0;
    std::int64_t bytes_total = 0;
    /**
     * The first still-pending file, for a status line. Empty once the batch
     * has finished (the terminal frame), including when every file failed.
     */
    std::string current_nsfid;
    /** Downloads per second, smoothed. */
    double rate = 0.0;

    // -- aggregate swarm state (all torrents in this client's session) -----
    //
    // Filled from the session on every progress frame. These exist so a
    // launcher can show BitTorrent-specific detail (peers, seeds, upload rate)
    // without having to add a second, cross-thread query API: the download
    // holds the client's mutex for its whole duration, so anything that called
    // into the client from the UI thread would block until the batch finished.
    /** Current upload payload rate, in bytes per second. */
    double upload_rate = 0.0;
    /** Current download payload rate, in bytes per second. */
    double download_rate = 0.0;
    /** Connected peers and connected seeds across the session. */
    int num_peers = 0;
    int num_seeds = 0;
    /** Torrents currently loaded in the session. */
    int torrents = 0;
    /** Lifetime uploaded / downloaded payload, in bytes. */
    std::int64_t total_upload = 0;
    std::int64_t total_download = 0;
};

/**
 * The live state of one torrent a client is seeding.
 *
 * `state` is a stable, human-readable classification: "checking" (hashing data
 * that is already on disk), "downloading" (still completing), "seeding"
 * (complete and serving peers), "finished" (complete but no peers yet),
 * "stalled" (no connected peers and no progress) or "error".
 */
struct NS_API SeedStatus {
    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    std::string torrenthash;
    /** `info["name"]`. */
    std::string name;
    /** "checking", "downloading", "seeding", "finished", "stalled" or "error". */
    std::string state;
    /** Completion in [0, 1]. */
    float progress = 0.0f;
    /** Payload size of the whole torrent, in bytes. */
    std::int64_t total_size = 0;
    /** Bytes already verified on disk. */
    std::int64_t total_done = 0;
    /** Bytes uploaded / downloaded since the torrent was added, in bytes. */
    std::int64_t total_upload = 0;
    std::int64_t total_download = 0;
    /** Current upload / download payload rates, in bytes per second. */
    double upload_rate = 0.0;
    double download_rate = 0.0;
    /** Connected peers, connected seeds, and peers that report being complete. */
    int num_peers = 0;
    int num_seeds = 0;
    int num_complete = 0;
};

// ---------------------------------------------------------------------------
// Seeding a whole game version
// ---------------------------------------------------------------------------

/**
 * Where a launcher keeps one Minecraft version, for `Client::seedVersion()`.
 *
 * The launcher knows the layout of its own directory; the SDK knows which of
 * those files the manifest publishes. This struct is the handshake: the
 * launcher names the version and the roots, the SDK works out the individual
 * files, matches them against the manifest and seeds them where they lie.
 *
 * Nothing is copied, moved or hard-linked. The files stay the launcher's, and
 * a version the user later deletes simply drops out of the swarm.
 */
struct NS_API SeedVersionOptions {
    /**
     * Path to the version's `<version_id>.json` (the document inside the
     * version folder, not the global version manifest). Required: it is what
     * names the client JAR, the libraries, the asset index and the natives.
     */
    std::string version_json;

    /**
     * The version directory: the one holding `<version_id>.jar`,
     * `<version_id>.json` and typically `libraries/` and `natives/`. Empty
     * means "the directory `version_json` is in", which is the layout every
     * launcher in the ecosystem uses.
     */
    std::string seed_dir;

    /**
     * The assets root (the directory containing `indexes/` and `objects/`).
     * Empty means `<seed_dir>/../assets` when that exists, else
     * `<seed_dir>/assets`. The fallback matters because some launchers keep
     * assets per version and some share one root for all versions.
     */
    std::string assets_dir;

    /** The libraries root. Empty means `<seed_dir>/libraries`. */
    std::string libraries_dir;

    /**
     * Fetch the version document and asset index from Mojang/BMCLAPI when the
     * local copy does not name every file (for example a launcher that keeps
     * only the URLs the manifest gave it). One small request per version, and
     * never a game file. Turn it off on a fully offline machine.
     */
    bool fetch_missing_metadata = true;
};

/**
 * What `Client::seedVersion()` managed to seed.
 *
 * Counts are per file, not per torrent: `files_seeded` is how many files of the
 * version are now advertised, which is the number a launcher should show as
 * "seeding N files". `missing`, `unknown` and the per-torrent `torrent_hashes`
 * are diagnostics and are capped; they exist so a launcher can tell a user why
 * a version contributes less than expected without parsing logs.
 */
struct NS_API SeedVersionResult {
    /** The version id taken from the document, e.g. "1.20.4". */
    std::string version_id;

    /** How many torrents were added to the session. */
    std::size_t torrents_added = 0;

    /** How many files were matched to a manifest entry and exist on disk. */
    std::size_t files_seeded = 0;

    /** How many files the manifest covers but which are not on disk. */
    std::size_t files_missing = 0;

    /** How many files exist on disk but which no manifest entry covers. */
    std::size_t files_unknown = 0;

    /** v2 info-hashes of the torrents added, in the order they were added. */
    std::vector<std::string> torrent_hashes;

    /** Paths of up to 32 files that are covered by the manifest but absent. */
    std::vector<std::string> missing;

    /** Paths of up to 32 files that are present but not in the manifest. */
    std::vector<std::string> unknown;
};

/**
 * Where one file of a downloaded torrent is expected on disk.
 *
 * See `SeedPlan` and `Client::planSeed()` for how the path is derived.
 */
struct NS_API SeedFilePlan {
    /** Index of the file in the torrent's file tree. */
    int file_index = -1;
    /**
     * The torrent-relative path the downloader writes below the download
     * directory, `<host>/<sub/path>`. Empty for a single-file torrent.
     */
    std::string rel_path;
    /** `rel_path` made absolute against the download directory. */
    std::string expected_path;
    /** The size the torrent declares, in bytes. */
    std::int64_t size = 0;
    /** The size on disk, in bytes, or -1 when the file is absent. */
    std::int64_t actual_size = -1;
    /** True when the file exists with exactly `size` bytes. */
    bool present = false;
};

/**
 * Where a downloaded torrent's files are expected, and which are not usable.
 *
 * This is what `Client::planSeed()` returns: a diagnosis of one torrent's
 * on-disk state under the client's download directory, computed from the
 * torrent's own file tree without starting a session.
 */
struct NS_API SeedPlan {
    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    std::string torrenthash;
    /** `info["name"]`. */
    std::string name;
    /**
     * What to pass as `content_path` when seeding: the download directory for
     * a multi-file torrent, the payload file for a single-file one.
     */
    std::string content_path;
    /** One entry per payload file, in file-tree order; pad files are skipped. */
    std::vector<SeedFilePlan> files;
    /** `file_index` of every file that is absent. */
    std::vector<int> missing;
    /** `file_index` of every file that is present with the wrong size. */
    std::vector<int> size_mismatch;

    /** True when every payload file is present with the right size. */
    bool complete() const { return missing.empty() && size_mismatch.empty(); }
};

/**
 * One torrent the current manifest publishes.
 *
 * A launcher uses this to show "which versions can I download" and to pick the
 * newest one without having to re-implement the (signature-verified) manifest
 * parser. The listing is derived from the manifest the client already fetched
 * and verified, so it never exposes unverified data.
 */
struct NS_API TorrentListing {
    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    std::string torrenthash;
    /**
     * A human-readable name, e.g. "minecraft-1.21-full". Taken from the magnet
     * link's `dn` (`display name`) parameter when the manifest carries one;
     * empty otherwise.
     */
    std::string name;
    /**
     * How the torrent is delivered: "integrated" (inline payload in the
     * manifest), "url" (fetched from `torrent_url`), "magnetic" (only a magnet
     * link is published) or "raw_file" (an inline single file, not a torrent).
     */
    std::string delivery_kind;
    /** The first `.torrent` URL, or empty when none is published. */
    std::string torrent_url;
    /** The magnet link, or empty when none is published. */
    std::string magnet;
    /** Size of the torrent payload in bytes, or -1 when not yet known. */
    std::int64_t total_size = -1;
};

using ProgressCallback = std::function<void(Progress const&)>;
using LogCallback = std::function<void(int level, std::string const& message)>;

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/**
 * The SDK handle. One Client per cache directory; the object is thread-safe
 * but its batch calls are serialised, so a launcher should use one Client and
 * one worker thread.
 *
 * A batch call is parallel *across torrents*, not across calls: `downloadFiles()`
 * keeps up to `options.max_parallel_torrents` torrents downloading at once and
 * polls all of them from the calling thread, which is why wall time scales with
 * the slowest torrent rather than with their sum. There is still exactly one
 * libtorrent session and one poller, so the "one Client, one worker thread"
 * rule stands — two threads calling `downloadFiles()` take turns on the client
 * mutex rather than sharing the session.
 *
 * Cancellation reaches the network layer, not just the loop between torrents:
 * a cancelled `downloadFiles()` also aborts an in-flight manifest fetch,
 * `.torrent` fetch and web-seed transfer within about 50 ms.
 *
 * Lifetime: `create()` starts a libtorrent session that runs a background
 * thread until the Client is destroyed. Call `shutdown()` before process exit
 * to flush session state deterministically.
 */
class NS_API Client {
public:
    /**
     * Creates the client.
     *
     * @param provider  namespace, sources and public keys.
     * @param cache_dir where `.nodestone/` lives (database and torrent files).
     * @param download_dir where resolved files are written.
     * @param options   tuning; see ClientOptions.
     *
     * @throws Error on invalid arguments or if the cache cannot be opened.
     */
    static std::unique_ptr<Client> create(Provider const& provider,
                                          std::string const& cache_dir,
                                          std::string const& download_dir,
                                          ClientOptions const& options = ClientOptions{});

    /**
     * Creates a client that serves several providers at once.
     *
     * Providers are consulted in the order given: a URL published by an
     * earlier provider is resolved against it, and only if no provider knows
     * it does the lookup fail. Every provider keeps its own namespace, source
     * list and trust root, so one client can serve the official Minecraft
     * manifest alongside a self-hosted one without either being able to
     * impersonate the other.
     *
     * @throws Error(InvalidArgument) when `providers` is empty, two entries
     *         share a namespace, or a provider is otherwise malformed.
     */
    static std::unique_ptr<Client> create(std::vector<Provider> const& providers,
                                          std::string const& cache_dir,
                                          std::string const& download_dir,
                                          ClientOptions const& options = ClientOptions{});

    ~Client();
    Client(Client const&) = delete;
    Client& operator=(Client const&) = delete;

    // -- configuration ----------------------------------------------------

    /**
     * Re-applies tuning knobs on a live client.
     *
     * Most of `ClientOptions` is safe to change while the client is running:
     * timeouts, the upload budget, the web-seed stall policy, the metadata
     * verification switch, the parallel-torrent cap, and so on. The settings
     * the client's identity is built from are not — the
     * provider list (use `addProvider()`), the cache directory, and the
     * manifest source set. Passing a value that differs from the current one
     * for any of those throws `Error(InvalidArgument)` naming the field, rather
     * than silently keeping the old value.
     *
     * @throws Error(InvalidArgument) when an immutable field changed, or when a
     *         mutable one is out of range.
     */
    void setOptions(ClientOptions const& options);

    /** The options currently in force, including the ones set at construction. */
    ClientOptions options() const;

    // -- providers --------------------------------------------------------

    /**
     * Registers one more provider.
     *
     * Its manifest is not fetched until the next `refreshManifest()`, but its
     * cached state (if any) is usable immediately.
     *
     * @throws Error(InvalidArgument) when a provider with the same namespace is
     *         already registered.
     */
    void addProvider(Provider const& provider);

    /** The providers this client serves, in resolution order. */
    std::vector<Provider> providers() const;

    /** The revision cached for one namespace, or -1 when nothing is cached. */
    long long providerRevision(std::string const& namespace_id) const;

    // -- upload budget ----------------------------------------------------

    /**
     * Sets the upload budget and applies it to the running session.
     *
     * `rate_limit` takes effect immediately. `daily_limit` is checked on every
     * progress/service tick and against the persisted counter for the current
     * UTC day, so lowering it mid-day can stop uploading at once and raising it
     * resumes without a restart. Persisted state lives in the cache directory,
     * which is why restarting a launcher does not reset the day's allowance.
     */
    void setUploadLimits(UploadLimits const& limits);

    /** The limits currently in force. */
    UploadLimits uploadLimits() const;

    /** Payload bytes uploaded during the current UTC day, across all torrents. */
    std::int64_t uploadedToday() const;

    /**
     * Payload bytes still allowed today, or -1 when no daily limit is set.
     *
     * Returns 0 once the budget is spent.
     */
    std::int64_t remainingDailyUpload() const;

    // -- network cost and upload policy -----------------------------------

    /**
     * Replaces the upload policy and applies it to the running session.
     *
     * Turning seeding on while the current link is metered does not start
     * anything by itself: the recorded torrents are resumed, and
     * `seedTorrent()` works again on the next call.
     */
    void setUploadPolicy(UploadPolicy const& policy);

    /** The policy currently in force. */
    UploadPolicy uploadPolicy() const;

    /**
     * Declares what the current network costs and applies the policy at once.
     *
     * A launcher that knows better than the OS — a phone's own data-usage
     * accounting, a user toggle — calls this instead of relying on detection.
     * Passing `NetworkCost::Unknown` hands the decision back to detection.
     */
    void setNetworkCost(NetworkCost cost);

    /**
     * The cost in force for the current link, as last detected or declared.
     *
     * `Unknown` means no probe has run yet, detection is off or unavailable
     * (it is Windows-only), or the probe failed. `Unknown` never disables
     * uploading: it is treated as unmetered everywhere.
     */
    NetworkCost networkCost() const;

    // -- manifest ---------------------------------------------------------

    /**
     * Fetches and verifies `latest.json`, replacing the cached state.
     *
     * Applies all four protocol checks (signature, filetype, namespace, and
     * the anti-rollback revision comparison) against every configured source
     * until one passes. A source that fails any check is abandoned and the
     * next is tried.
     *
     * With several providers registered, each one is refreshed independently:
     * a provider whose sources are all unreachable keeps its cached manifest
     * and logs a warning, because offline tolerance matters more than
     * freshness for a launcher. When no provider ends up with a usable
     * manifest — every source failed and nothing was cached — the error from
     * the first provider is thrown (NoUsableSource, ManifestRejected, ...).
     *
     * @return the highest revision now in effect, or 0 when nothing is cached.
     * @throws Error(Cancelled) when `cancel` trips.
     */
    long long refreshManifest(CancellationToken const& cancel = CancellationToken{});

    /** The revision currently cached locally, or -1 when nothing is cached. */
    long long localRevision() const;

    // -- resolution -------------------------------------------------------

    /**
     * Resolves one Mojang-original URL to a torrent entry.
     *
     * This does not download the file. It is the call to use when a launcher
     * only wants the torrent (for example to pre-fetch a whole game version).
     *
     * @param orig_url  an official URL, e.g.
     *                  "https://piston-meta.mojang.com/v1/packages/....json"
     */
    DeliveryResult getTorrentForUrl(std::string const& orig_url,
                                    CancellationToken const& cancel = CancellationToken{});

    /**
     * Resolves a torrent hash from the current manifest.
     *
     * When `target_path` is given and the entry turns out to be a raw file,
     * the file is written there.
     */
    DeliveryResult getTorrent(std::string const& torrenthash,
                              std::string const& target_path = {},
                              CancellationToken const& cancel = CancellationToken{});

    /**
     * Looks up which local file a Mojang-original URL maps to.
     *
     * Returns the path the file will occupy — the file is not necessarily
     * downloaded yet; use `downloadFiles()` for that.
     *
     * This is for one-off lookups. A launcher walking an asset index should use
     * the batch form `getFiles()` instead: each call here takes the client lock
     * and runs its own manifest query, so a few thousand entries turn into a few
     * thousand round trips. `getFiles()` resolves the same set in one pass and
     * reports the misses in a `BatchResult` instead of throwing per entry.
     *
     * @throws Error(NotFound) when the URL is not in the manifest. The error
     *         carries `orig_url`, `nsfid` and `local_revision`; the protocol
     *         explicitly forbids falling back to plain HTTP here.
     */
    std::string getFile(std::string const& orig_url, std::string const& target_path = {},
                        CancellationToken const& cancel = CancellationToken{});

    /**
     * Batch form of `getFile()`. Resolves every URL, then returns the mapping.
     *
     * URLs that are not in the manifest are reported in the returned map's
     * `failures`; the call itself only throws for SDK-level problems.
     */
    BatchResult getFiles(std::vector<std::string> const& orig_urls,
                         CancellationToken const& cancel = CancellationToken{});

    // -- download ---------------------------------------------------------

    /**
     * Downloads a set of resolved files.
     *
     * Files are grouped by torrent so that each torrent's file priorities are
     * set once, with everything not needed marked `dont_download`. Pieces come
     * from the torrent's HTTP web seeds (the origin plus any mirrors declared
     * in the torrent) and, when available, from BitTorrent peers.
     *
     * Both the `.json` prerequisites and the asset payloads can be passed in
     * one call; the SDK orders them internally.
     *
     * Torrents download in parallel, up to `options.max_parallel_torrents` at
     * once, with all of them polled from this thread — so progress reports
     * advance for the whole batch instead of one torrent at a time. A torrent
     * that finishes makes room for the next one in the same call.
     *
     * @throws Error(Cancelled) when `cancel` trips, including from inside an
     *         in-flight HTTP fetch.
     * @throws Error(DownloadFailed) when `options.fail_fast` is set and any
     *         file fails.
     */
    BatchResult downloadFiles(std::vector<FileRequest> const& requests,
                              ProgressCallback const& on_progress = {},
                              CancellationToken const& cancel = CancellationToken{},
                              std::vector<std::string> const& version_metadata_ids = {});

    /**
     * Convenience wrapper: resolve and download every URL in one call.
     *
     * Use this for the "download the whole game" path. Use the two-step form
     * when the launcher wants to show progress per manifest section.
     */
    BatchResult fetchFiles(std::vector<std::string> const& orig_urls,
                           ProgressCallback const& on_progress = {},
                           CancellationToken const& cancel = CancellationToken{},
                           std::vector<std::string> const& version_metadata_ids = {});

    // -- seeding ----------------------------------------------------------

    // Seeding layout contract.
    //
    // `downloadFiles()` does not reproduce the torrent's own directory
    // structure. Every file is renamed to `<download_dir>/<host>/<sub/path>`:
    // the torrent-relative path with the torrent's outer directory dropped, so
    // the payload does not sit under `info["name"]`. A single-file torrent
    // lands as `<download_dir>/<name>`.
    //
    // `seedTorrent()` maps a payload root back onto that layout by taking each
    // file's torrent-relative path and cutting off its first component. The two
    // schemes agree if and only if `content_path == download_dir`: then every
    // file resolves to the path `downloadFiles()` wrote. Any other root — a
    // `save_path`, a directory named after the torrent, a launcher's own
    // staging directory — yields paths that do not exist, and libtorrent
    // silently reports the torrent as 0% complete.
    //
    // `planSeed()` and `seedDownloaded()` apply that rule instead of leaving it
    // to the caller: both derive the content path from the download layout of a
    // torrent this client downloaded.

    /**
     * Seeds one torrent that is already present on disk.
     *
     * This turns the client into a seeder: the torrent is added with every file
     * wanted, the payload already on disk is hash-checked, and once complete the
     * session serves the torrent to peers over the BitTorrent v2 swarm (DHT,
     * PEX and any trackers configured in `ClientOptions`). A clean shutdown
     * saves libtorrent resume data plus a size/mtime fingerprint of every file
     * under `session_state_path/fastresume/`; a later call reuses it, skipping
     * the recheck, only while all those files are unchanged.
     *
     * @param torrent_file  the `.torrent` to seed (raw bytes, not a magnet).
     * @param save_path     the directory whose torrent-layout children are the
     *                      payload; used when `content_path` is empty.
     * @param content_path  optional. The payload itself: the file, for a
     *                      single-file torrent, or the root directory a
     *                      multi-file torrent's files live under. When given, it
     *                      wins over `save_path` and the on-disk names are taken
     *                      from it, so a tree laid out by this SDK's per-file
     *                      rename scheme can be re-seeded.
     *
     * @return the torrent's v2 info-hash (64 lowercase hex characters).
     * @throws Error(TorrentInvalid) when the file is not a BT v2 torrent.
     * @throws Error(UploadDisabled) when the link is metered and the upload
     *         policy forbids seeding there. Nothing is added in that case, so
     *         no tracker announce, DHT or LSD traffic is produced either.
     */
    std::string seedTorrent(std::string const& torrent_file, std::string const& save_path = {},
                            std::string const& content_path = {});

    /**
     * Seeds a whole installed Minecraft version, in one call.
     *
     * This is the launcher-facing form of `seedTorrent()`. Given the version's
     * `.json` and the directory it lives in, the SDK reads the document,
     * reconstructs the file list the version consists of (client JAR, asset
     * index, asset objects, libraries, natives), resolves each of those files
     * to its manifest entry, and adds every torrent it needs with the files
     * mapped onto the paths they already occupy. Nothing is copied, nothing is
     * hard-linked, and files the manifest covers but which are not installed
     * are marked `dont_download`, so seeding never grows the disk.
     *
     * The call returns as soon as the torrents are added; hashing runs in the
     * session, so `seedStatus()` reports "checking" first and "seeding" once a
     * torrent's data has been verified (unless a matching fastresume entry
     * skips the check). A launcher typically calls
     * `seedVersion()` once after an install or on startup, then `serviceSeed()`
     * from its worker loop.
     *
     * @throws Error(InvalidArgument) when `version_json` is empty, missing, or
     *         not a version document this SDK can read.
     * @throws Error(MetadataUnavailable) when the manifest covers none of the
     *         version's files, which usually means the manifest is for a
     *         different Minecraft distribution.
     */
    SeedVersionResult seedVersion(SeedVersionOptions const& options,
                                  CancellationToken const& cancel = CancellationToken{});

    /** The live status of one torrent added via `seedTorrent()`. */
    SeedStatus seedStatus(std::string const& torrenthash);

    /** Stops serving a seeded torrent (pauses its files) but keeps it loaded. */
    void pauseSeed(std::string const& torrenthash);

    /** Resumes a paused seed. */
    void resumeSeed(std::string const& torrenthash);

    /**
     * Advances a seeded torrent for at most `run_for_ms` milliseconds and
     * returns its status. A daemon calls this in a loop so each torrent makes
     * progress without any single call blocking indefinitely.
     */
    SeedStatus serviceSeed(std::string const& torrenthash, int run_for_ms = 1000);

    /** Stops seeding a torrent and removes it from the session (files are kept). */
    void stopSeed(std::string const& torrenthash);

    /**
     * Plans seeding one torrent this client downloaded, without touching the
     * session: it expands the torrent's cached file tree into the paths the
     * download layout should have written, and reports which of them are
     * missing or have the wrong size. The result is a diagnostic — it never
     * reads file contents, so it cannot tell good bytes from corrupted ones.
     *
     * @throws Error(NotFound) when the cache holds no `.torrent` for this hash,
     *         which means the torrent was never downloaded by this client.
     */
    SeedPlan planSeed(std::string const& torrenthash);

    /**
     * Seeds a torrent from this client's own download layout: the payload under
     * `<download_dir>/<host>/<sub/path>`, exactly where `downloadFiles()` put it.
     * Equivalent to `seedTorrent(torrent_file, {}, planSeed(hash).content_path)`
     * with the plan computed internally, so a launcher never has to spell out
     * the layout.
     *
     * Does not fail when files are incomplete: the torrent is added anyway and
     * libtorrent reports it as `downloading` until the missing pieces appear.
     * Use `planSeed()` first when the caller wants to refuse incomplete payloads.
     *
     * @return the torrent's v2 info-hash (64 lowercase hex characters).
     * @throws Error(NotFound) when the cache holds no `.torrent` for this hash.
     */
    std::string seedDownloaded(std::string const& torrenthash);

    // -- manifest listing -------------------------------------------------

    /**
     * Lists every torrent the current manifest publishes.
     *
     * Goes through the same freshness rule as a lookup: a cached manifest older
     * than `ClientOptions::manifest_ttl_seconds` is refreshed first, and an
     * unreachable source falls back to the cached copy. A client that has no
     * manifest yet refreshes before answering. The result is verified data —
     * the manifest it comes from passed the minisign/namespace checks — and is
     * sorted by torrent hash for stable output. `total_size` is -1: sizes are
     * only known once a torrent has been resolved and expanded, which this
     * listing deliberately does not trigger.
     */
    std::vector<TorrentListing> listTorrents();

    /**
     * As above, but a refresh this call triggers can be cancelled.
     *
     * Without a token the implicit refresh may spend a connect timeout against
     * every configured source before a caller that is shutting down gets the
     * lock back.
     */
    std::vector<TorrentListing> listTorrents(CancellationToken const& cancel);

    // -- housekeeping -----------------------------------------------------

    /**
     * Removes torrents and cache rows that are no longer referenced by the
     * current manifest. The SDK does this automatically after every manifest
     * refresh; this exposes it for a "reclaim disk space" button.
     */
    void prune();

    /** Total bytes currently occupied by the SDK's torrent store. */
    std::int64_t cacheSize() const;

    /**
     * Stops the libtorrent session and saves its session state.
     *
     * In-flight operations observe the shutdown and are cancelled, and this
     * call waits for them to leave the client before returning. It may be
     * called more than once and is also called by the destructor; after the
     * first call the client is unusable.
     */
    void shutdown();

    /**
     * Installs a sink for human-readable diagnostics (level: 0=info, 1=warn,
     * 2=error).
     *
     * Callbacks run on a thread the SDK owns, not on the thread that produced
     * the event: a launcher that repaints synchronously, or a binding whose
     * delegate blocks, must not stall the engine's poller. Call `flushCallbacks()`
     * to wait for what is queued.
     */
    void setLogCallback(LogCallback callback);

    /**
     * Blocks until every queued progress and log callback has run.
     *
     * The delivery is asynchronous, so a caller that asserts on what it was told
     * — a test, or a launcher writing its log to disk before exiting — needs a
     * point at which everything raised so far is observable. Call it after a
     * call returns, never from inside a callback: the callback runs on the
     * thread that would have to wait for it.
     */
    void flushCallbacks();

    /** Diagnostic snapshot, suitable for a bug report. */
    std::string diagnostics() const;

private:
    Client();
    struct Impl;
    std::unique_ptr<Impl> m_impl;

    /**
     * Shared body of `getTorrent()`. `orig_url` is only used to name a raw file
     * that is delivered inline: a raw file has no file tree, so the URL is the
     * only thing that says what the file is called. `getTorrentForUrl()` knows
     * the URL; `getTorrent()` does not.
     */
    DeliveryResult getTorrentFrom(std::string const& torrenthash,
                                 std::string const& target_path,
                                 std::string const& orig_url,
                                 CancellationToken const& cancel);
};

} // namespace nodestone

#endif /* NODESTONE_CLIENT_H */
