/*
 * Nodestone Client SDK — public value types and error codes.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#ifndef NODESTONE_TYPES_H
#define NODESTONE_TYPES_H

#include "nodestone/export.h"

#include <cstdint>
#include <map>
#include <stdexcept>
#include <string>
#include <vector>

namespace nodestone {

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/**
 * Stable error codes. These are part of the ABI: launchers switch on them, so
 * values must never be renumbered. New codes are appended.
 */
enum class ErrorCode : int {
    Ok = 0,

    /** Invalid argument supplied by the caller (null path, empty NSFID, ...). */
    InvalidArgument = 1,
    /** The SDK was used before initialisation, or after shutdown(). */
    NotInitialised = 2,

    /** No configured manifest source could be reached. */
    SourceUnreachable = 10,
    /** The fetched manifest failed one of the four verification steps. */
    ManifestRejected = 11,
    /** Every source rejected the manifest; `orig_url` says which was tried. */
    NoUsableSource = 12,
    /** A manifest tried to roll the cache back to an older revision. */
    RevisionRollback = 13,
    /** The fetched bytes did not match their expected SHA-256 / info-hash. */
    IntegrityFailure = 14,

    /**
     * The requested NSFID is not in the manifest.
     *
     * The protocol forbids silently falling back to plain HTTP here: the
     * launcher must decide what to do, so this error carries the original URL,
     * the NSFID and the manifest revision that was consulted.
     */
    NotFound = 20,

    /** The torrent referenced by the manifest could not be obtained. */
    TorrentUnavailable = 30,
    /** The torrent was obtained but is not a valid BitTorrent v2 torrent. */
    TorrentInvalid = 31,
    /** The download of a file failed or did not finish in time. */
    DownloadFailed = 32,
    /** The operation was cancelled through a CancellationToken. */
    Cancelled = 33,

    /** Filesystem or SQLite failure. See the message for detail. */
    StorageFailure = 40,
    /** A signature could not be verified with any configured key. */
    SignatureFailure = 41,
    /**
     * Retained for ABI compatibility only; the SDK no longer emits it.
     *
     * Earlier releases shipped and searched for a `ca-bundle.crt` and reported
     * this when none was found. TLS verification now starts from the operating
     * system trust store, so there is no bundle to ship, find or configure. The
     * enumerator keeps its value (and its name in `error_code_name()`) so that
     * binaries built against an older header keep working.
     */
    CaBundleMissing = 42,

    /**
     * Uploading is disabled by the upload policy for the current network.
     *
     * Raised by `Client::seedTorrent()` when the link is detected (or was
     * declared) as metered and `UploadPolicy::seed_on_metered` is off. The
     * torrent is not added at all: joining a swarm with upload turned off would
     * still announce to trackers, DHT and LSD, which is exactly the traffic the
     * policy exists to avoid.
     */
    UploadDisabled = 43,

    /**
     * The Minecraft version metadata a call needed is not available.
     *
     * `Client::seedVersion()` raises this when it could not read the version's
     * `versions/<id>/<id>.json`, could not reach the configured metadata source,
     * or reached it and got a document that does not describe any file the
     * manifest publishes — in every case there is nothing to seed, and guessing
     * would seed the wrong bytes.
     *
     * Numbered after UploadDisabled because both arrived in 0.4.0: the seeding
     * side of the tree took 43 first, and a published code cannot move once a
     * caller has compared against it.
     */
    MetadataUnavailable = 44,

    /**
     * The filesystem ran out of space, or a pre-download free-space check
     * showed too little room for the requested files.
     */
    DiskFull = 45,

    /** Anything not covered above. */
    InternalError = 99,
};

/**
 * The exception type thrown by the C++ API. The C ABI reports the same
 * information through a status code plus an out-parameter message.
 */
class NS_API Error : public std::runtime_error {
public:
    Error(ErrorCode code, std::string message, std::string orig_url = {},
          std::string nsfid = {}, long long local_revision = -1);

    ErrorCode code() const noexcept { return m_code; }
    /** The Mojang-original URL this NSFID stands for, if known. */
    std::string const& orig_url() const noexcept { return m_orig_url; }
    /** The NSFID that could not be resolved, if applicable. */
    std::string const& nsfid() const noexcept { return m_nsfid; }
    /** The manifest revision the SDK had at the time of failure, or -1. */
    long long local_revision() const noexcept { return m_local_revision; }

private:
    ErrorCode m_code;
    std::string m_orig_url;
    std::string m_nsfid;
    long long m_local_revision;
};

/** Human-readable, stable name of an error code. */
NS_API char const* error_code_name(ErrorCode code) noexcept;

// ---------------------------------------------------------------------------
// Torrent metadata
// ---------------------------------------------------------------------------

/**
 * Description of a torrent the SDK resolved from `latest.json`.
 *
 * The torrent itself already lives in the SDK's store; the launcher never has
 * to parse a .torrent file or build magnet links.
 */
struct NS_API TorrentMeta {
    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    std::string torrenthash;
    /** `info["name"]`, e.g. "minecraft-1.21-full". */
    std::string name;
    /** Local path of the .torrent file, if the delivery carried one. */
    std::string torrent_file;
    /** How the torrent was obtained: "integrated", "url" or "magnetic". */
    std::string delivery_kind;
    /** Number of files in the expanded file tree. */
    int file_count = 0;
    /** Number of files that carry payload (i.e. excluding pad files). */
    int real_file_count = 0;
    /** Sum of all file sizes, in bytes. */
    std::int64_t total_size = 0;
    /** True when this torrent is already present locally and expanded. */
    bool from_cache = false;
};

/**
 * The result of `getTorrent()`. A torrent entry in the manifest names either a
 * BitTorrent v2 torrent or a single raw file, so the result is a tagged union.
 */
class NS_API DeliveryResult {
public:
    enum class Kind {
        /** The entry is a torrent; use `torrent()`. */
        Torrent,
        /** The entry is a single file; `localPath()` is ready to use. */
        DirectFile,
    };

    static DeliveryResult makeTorrent(TorrentMeta meta);
    static DeliveryResult makeDirectFile(std::string local_path);

    Kind kind() const noexcept { return m_kind; }

    /** Valid when kind() == Kind::Torrent. */
    TorrentMeta const& torrent() const;
    /** Valid when kind() == Kind::DirectFile. */
    std::string const& localPath() const;

private:
    Kind m_kind;
    TorrentMeta m_torrent;
    std::string m_path;
};

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/**
 * One entry of a batch request. `nsfid` is the identifier the launcher wants
 * resolved; `target_path` is where the bytes must end up (empty means "derive
 * from the URL path below the origin host").
 */
struct NS_API FileRequest {
    std::string nsfid;
    std::string target_path;
};

/**
 * One successful entry of a batch result.
 */
struct NS_API FileResult {
    /** Local path holding the requested bytes. */
    std::string local_path;
    /** The Mojang-original URL this file was published at. */
    std::string orig_url;
    /** The torrent the file came from, if it came from one. */
    std::string torrenthash;
};

/**
 * The outcome of a batch. Entries are keyed by NSFID. Requests that failed are
 * reported in `failures` rather than aborting the whole batch, so a launcher
 * can still start the game when a single optional file is missing.
 */
struct NS_API BatchResult {
    std::map<std::string, FileResult> files;
    /**
     * Per-request failures, keyed by NSFID. A request whose text could not be
     * turned into an NSFID at all is keyed by the text that was passed in, so
     * every input the caller supplied is accounted for exactly once.
     */
    std::map<std::string, ErrorCode> failures;
    /**
     * How the extra metadata check went, when `MetadataVerification` is on.
     * `files_verified` counts files whose bytes matched a metadata document;
     * `files_unverifiable` counts files no document described, which is not a
     * failure — most assets are only named by the published asset index.
     */
    int files_verified = 0;
    int files_unverifiable = 0;
};

} // namespace nodestone

#endif /* NODESTONE_TYPES_H */
