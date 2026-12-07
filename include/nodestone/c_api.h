/*
 * Nodestone Client SDK — C ABI.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * A flat, C89-compatible surface over the C++ API, meant for launchers written
 * in C#, Java (via JNI), Rust, Go, or C. Everything here maps onto exactly one
 * C++ call.
 *
 * Conventions
 * -----------
 *  - Every function returns `NodestoneErrorCode` as an int. 0 (NS_OK) means
 *    success; anything else is an error, and `NodestoneError*` is filled in.
 *  - `NodestoneError*` may be NULL when the caller does not care about detail.
 *  - Handles are opaque pointers. Free them with the matching `_destroy()`.
 *  - Strings returned to the caller are owned by the caller and must be
 *    released with `nodestone_string_free()`, unless documented otherwise.
 *  - All inputs are treated as UTF-8. Paths are converted to the platform's
 *    native form at the filesystem boundary and, on Windows, handed to the OS
 *    with the \\?\ prefix, so names such as `C:\游戏\缓存` and paths beyond
 *    MAX_PATH work. The cache root is the one exception: SQLite cannot open a
 *    database path of MAX_PATH characters or more, so an oversized `cache_dir`
 *    is rejected up front with InvalidArgument.
 */

#ifndef NODESTONE_C_API_H
#define NODESTONE_C_API_H

#include <stddef.h>

#if defined(_WIN32) || defined(__CYGWIN__)
#  if defined(NODESTONE_STATIC)
#    define NS_C_API
#  elif defined(NODESTONE_BUILDING)
#    define NS_C_API __declspec(dllexport)
#  else
#    define NS_C_API __declspec(dllimport)
#  endif
#else
#  define NS_C_API __attribute__((visibility("default")))
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ------------------------------------------------------------------------- */
/* Error codes                                                                */
/* ------------------------------------------------------------------------- */

/*
 * Mirrors nodestone::ErrorCode. Values are part of the ABI and never change.
 */
enum NodestoneErrorCode {
    NS_OK = 0,

    NS_ERROR_INVALID_ARGUMENT = 1,
    NS_ERROR_NOT_INITIALISED = 2,

    NS_ERROR_SOURCE_UNREACHABLE = 10,
    NS_ERROR_MANIFEST_REJECTED = 11,
    NS_ERROR_NO_USABLE_SOURCE = 12,
    NS_ERROR_REVISION_ROLLBACK = 13,
    NS_ERROR_INTEGRITY_FAILURE = 14,

    NS_ERROR_NOT_FOUND = 20,

    NS_ERROR_TORRENT_UNAVAILABLE = 30,
    NS_ERROR_TORRENT_INVALID = 31,
    NS_ERROR_DOWNLOAD_FAILED = 32,
    NS_ERROR_CANCELLED = 33,

    NS_ERROR_STORAGE_FAILURE = 40,
    NS_ERROR_SIGNATURE_FAILURE = 41,
    NS_ERROR_CA_BUNDLE_MISSING = 42,
    /* Seeding was refused because the current network is metered. */
    NS_ERROR_UPLOAD_DISABLED = 43,

    NS_ERROR_INTERNAL = 99
};

/* Buffer sizes inside NodestoneError, exposed so callers can size their own. */
#define NS_ERROR_MESSAGE_CAPACITY 1024
#define NS_ERROR_URL_CAPACITY 1024
#define NS_ERROR_NSFID_CAPACITY 2048

/**
 * The detail of a failed call. `orig_url` and `nsfid` are only meaningful for
 * `NS_ERROR_NOT_FOUND` and the torrent failures.
 *
 * Filled in only on failure and only when the caller passes a non-NULL
 * pointer; the previous contents are always overwritten.
 */
typedef struct NodestoneError {
    int code;                                /* NodestoneErrorCode value */
    char message[NS_ERROR_MESSAGE_CAPACITY]; /* NUL-terminated, UTF-8 */
    char orig_url[NS_ERROR_URL_CAPACITY];
    char nsfid[NS_ERROR_NSFID_CAPACITY];
    long long local_revision; /* -1 when unknown */
} NodestoneError;

/** Stable human-readable name of an error code, e.g. "NotFound". */
NS_C_API const char* nodestone_error_code_name(int code);

/* ------------------------------------------------------------------------- */
/* Provider and options                                                       */
/* ------------------------------------------------------------------------- */

/**
 * The trust root: which namespace may be used, where the manifest may be
 * fetched from, and who may have signed it.
 *
 * All pointers are borrowed for the duration of `nodestone_client_create()`
 * only; the SDK copies out of them, so the caller may release them afterwards.
 */
typedef struct NodestoneProvider {
    /* e.g. "minecraft". Mandatory. */
    const char* namespace_id;
    /* Ordered manifest base URLs; any one may fail over. At least one. */
    const char** urls;
    size_t url_count;
    /* Base64 minisign public keys ("RW..."). At least one. */
    const char** minisign_keys;
    size_t key_count;
    /*
     * 1 = also accept the legacy (pre-v0.11) "Ed" minisign signature, which
     * signs the manifest bytes directly instead of their BLAKE2b-512 prehash.
     * 0 = reject it (default; what the protocol requires). Leave this 0 unless
     * an operator is running an old publisher.
     *
     * ABI: appended after all of the original fields, so every field above
     * keeps its offset and size; on x64 the struct only grows, 40 -> 48 bytes.
     * The SDK *reads* this struct rather than filling it in, so appending is
     * transparent in one direction only: a caller built against this header
     * still works against an older SDK, which simply never looks at the new
     * field. A consumer prebuilt against the older 40-byte layout must be
     * rebuilt against this header before it is handed to this SDK; otherwise
     * the four bytes this field occupies lie past the end of its struct. Every
     * binding in this repository is compiled from these headers, so only an
     * out-of-tree prebuilt consumer is exposed to that.
     */
    int allow_legacy_signatures;
} NodestoneProvider;

/**
 * The upload budget: how much the client may upload while it seeds.
 *
 * Both limits cover peer uploads for every seeded torrent and are enforced by
 * the BitTorrent session; web-seed traffic is download-only and unaffected.
 * `daily_limit` is counted in UTC days and persisted in the cache directory,
 * so restarting the process does not hand out a fresh allowance. Zero means
 * "no limit" for either field, which is the default.
 *
 * Mirrors `nodestone::UploadLimits`; the two 64-bit fields have the same size
 * and order, so a binding may declare it as `long long rate_limit; long long
 * daily_limit;` (16 bytes, 8-byte aligned) and pass it by pointer.
 */
typedef struct NodestoneUploadLimits {
    /* Aggregate upload payload cap in bytes per second. 0 = unlimited. */
    long long rate_limit;
    /* Maximum payload bytes uploaded per UTC day. 0 = unlimited. */
    long long daily_limit;
} NodestoneUploadLimits;

/**
 * Which kind of network the client is on.
 *
 * `NS_NETWORK_COST_METERED` covers every link the user pays for by the byte or
 * has a data cap on: mobile data, tethering, roaming, hotel Wi-Fi. Detection
 * answers this on Windows; elsewhere a launcher sets it explicitly with
 * `nodestone_client_set_network_cost()`.
 */
typedef enum NodestoneNetworkCost {
    /* No probe ran, or it failed, or the platform cannot tell. */
    NS_NETWORK_COST_UNKNOWN = 0,
    /* An ordinary, unmetered link. */
    NS_NETWORK_COST_UNMETERED = 1,
    /* A billed or otherwise expensive link. */
    NS_NETWORK_COST_METERED = 2
} NodestoneNetworkCost;

/**
 * How much the client may upload on the current network.
 *
 * "Metered" means a link the user pays for by the byte or has a cap on:
 * mobile data, a tethered phone, hotel Wi-Fi. Seeding on such a link is off by
 * default, and off means the torrents are *paused*, not throttled: a
 * rate-limited torrent stays in the swarm and still spends data on handshakes,
 * DHT, tracker announces and local peer discovery.
 *
 * `struct_size` must be `sizeof(NodestoneUploadPolicy)`. It exists so a newer
 * SDK can append fields without breaking an older caller; a smaller value is
 * rejected with `NS_ERROR_INVALID_ARGUMENT`.
 */
typedef struct NodestoneUploadPolicy {
    /* sizeof(NodestoneUploadPolicy). Required. */
    size_t struct_size;
    /* Non-zero allows seeding on a metered link. Default 0. */
    int seed_on_metered;
    /* Zero clamps the whole session to 1 B/s on a metered link. Default 1. */
    int upload_while_downloading;
    /* Non-zero lets the platform report the cost (Windows NLM). Default 1. */
    int detect_network_cost;
} NodestoneUploadPolicy;

/**
 * Tuning. Always initialise with `nodestone_options_init()` and then override
 * individual fields; that keeps this struct forward-compatible, because a zero
 * field means "use the default" for every numeric knob and NULL means "use the
 * default" for every string.
 */
typedef struct NodestoneOptions {
    /* 0 = default (60). */
    int manifest_ttl_seconds;
    /* 0 = default (10 / 60). */
    int connect_timeout_seconds;
    int request_timeout_seconds;
    /* 0 = default (32 MiB each). */
    long long max_manifest_bytes;
    long long max_torrent_bytes;
    /* 0 = default (4). */
    int max_sources_to_try;
    /* NULL = default (`<cache_dir>/.nodestone/session`). */
    const char* session_state_path;
    /* 0 = default (6881); 0 for both = default range. */
    int listen_port_start;
    int listen_port_end;
    /* NULL-terminated list of extra trackers, or NULL for none. */
    const char** extra_trackers;
    size_t extra_tracker_count;
    /* -1 = default. 0 = disabled, 1 = enabled. */
    int enable_dht;
    int enable_lsd;
    /*
     * Max concurrent HTTP web-seed connections per torrent. 0 = default (32).
     * Nodestone torrents are pure-HTTP and expose many URL seeds; raising this
     * is the main lever on download throughput.
     */
    int max_web_seed_connections;
    /*
     * Which HTTP sources torrents may use as web seeds.
     * 0 = origin and mirrors (default), 1 = mirrors only, 2 = origin only.
     */
    int source_filter;
    /* -1 = default (enabled). */
    int fail_fast;
    /* NULL = default ("NodestoneSDK/<version>"). */
    const char* user_agent;
    /* NULL = default. */
    const char* client_id;
    /*
     * Payload-byte-progress window for torrents, in seconds. 0 = default (30);
     * a negative value disables the check, which the C++ side spells as 0.
     * Any byte of progress resets the window; connected peers that transfer
     * nothing still count as a stall, which is how a hung web seed is caught.
     */
    int stall_timeout_seconds;
    /*
     * Max torrents downloaded at once within one batch call.
     * 0 = default (8); a negative value means no limit.
     */
    int max_parallel_torrents;
    /*
     * Deprecated alias for `upload_limits.rate_limit`, kept so that caller
     * source built against the older header keeps compiling unchanged.
     * `upload_limits` wins when both are set; prefer it. Aggregate upload
     * cap in bytes/s; 0 = unlimited (default).
     */
    int upload_rate_limit;
    /*
     * The upload budget applied at construction time. Launchers normally
     * leave this at zero here and call
     * `nodestone_client_set_upload_limits()` once the user's settings are
     * known.
     *
     * ABI: appended after `upload_rate_limit`, so every field above keeps its
     * offset and size and the struct only grows. The caveat is one-way: a
     * caller built against this header works against an older SDK, but a
     * consumer prebuilt against an older, smaller layout must be rebuilt before
     * it is passed here, because the SDK reads past what that build reserved.
     * `upload_rate_limit` above keeps the old callers' *source* and field
     * offsets intact; it cannot make an old binary safe. Measured struct sizes
     * are in docs/c-api.md.
     */
    NodestoneUploadLimits upload_limits;

} NodestoneOptions;

/** Fills `options` with the documented defaults. */
NS_C_API void nodestone_options_init(NodestoneOptions* options);

/* ------------------------------------------------------------------------- */
/* Result types                                                               */
/* ------------------------------------------------------------------------- */

/** One mapped file inside a torrent. */
typedef struct NodestoneTorrentFile {
    int file_index;
    long long size;
    /* 1 when this is a BEP 47 padding file. */
    int pad_file;
    /*
     * `<host>/<sub/path>` exactly as the file tree carries it — this is what
     * the SDK's `nsci_cache.rel_path` holds and what the torrent indexes.
     * Owned by the result; released with `nodestone_torrent_meta_free()`.
     */
    const char* rel_path;
    /* The origin URL for the torrent's first scheme, or NULL. */
    const char* orig_url;
    /* The `url:<Base64>` NSFID for that URL, or NULL. */
    const char* nsfid;
} NodestoneTorrentFile;

/**
 * A resolved torrent entry. Always released with
 * `nodestone_torrent_meta_free()`, which frees the file array and every string
 * inside it.
 */
typedef struct NodestoneTorrentMeta {
    /* 64 lowercase hex characters. */
    const char* torrenthash;
    /* `info["name"]`, e.g. "minecraft-1.21-full". */
    const char* name;
    /* Local path of the .torrent file. */
    const char* torrent_file;
    /* "integrated", "url", "magnetic" or "cache". */
    const char* delivery_kind;
    int file_count;
    int real_file_count;
    long long total_size;
    /* Non-zero when the torrent was already expanded locally. */
    int from_cache;

    NodestoneTorrentFile* files;
    size_t file_array_size;
} NodestoneTorrentMeta;

/** Releases everything inside a `NodestoneTorrentMeta` returned by the SDK. */
NS_C_API void nodestone_torrent_meta_free(NodestoneTorrentMeta* meta);

/**
 * The result of a torrent lookup: either a torrent or a single file.
 *
 * A manifest entry names a torrent or one raw file, so the caller must check
 * `kind` before touching either member.
 */
typedef struct NodestoneDeliveryResult {
    /* 0 = torrent, 1 = direct file. */
    int kind;
    NodestoneTorrentMeta torrent; /* valid when kind == 0 */
    char* local_path;             /* valid when kind == 1; owned by caller */
} NodestoneDeliveryResult;

/** Releases whatever a `NodestoneDeliveryResult` holds. */
NS_C_API void nodestone_delivery_result_free(NodestoneDeliveryResult* result);

/** One requested file. */
typedef struct NodestoneFileRequest {
    /* An NSFID or an origin URL; both are accepted. */
    const char* nsfid_or_url;
    /* Absolute destination, or NULL to derive it from the URL path. */
    const char* target_path;
} NodestoneFileRequest;

/** One successfully delivered file. */
typedef struct NodestoneFileResult {
    /* Owned by the batch; valid until `nodestone_batch_result_free()`. */
    const char* nsfid;
    const char* local_path;
    const char* orig_url;
    const char* torrenthash;
} NodestoneFileResult;

/**
 * The outcome of a batch. Files that failed appear in `failures` rather than
 * aborting the whole batch, so a launcher can still start when one optional
 * file is missing.
 */
typedef struct NodestoneBatchResult {
    NodestoneFileResult* files;
    size_t file_count;

    /* Parallel arrays: the NSFID that failed and its NodestoneErrorCode. */
    const char** failed_nsfids;
    int* failed_codes;
    size_t failure_count;
} NodestoneBatchResult;

/** Releases a batch result. Safe on a zeroed struct. */
NS_C_API void nodestone_batch_result_free(NodestoneBatchResult* result);

/** Progress of a batch download. */
typedef struct NodestoneProgress {
    int files_done;
    int files_total;
    long long bytes_done;
    long long bytes_total;
    /* Owned by the callback invocation; copy it if you need to keep it. */
    const char* current_nsfid;
    double rate;
    /* Aggregate swarm state across every torrent in the session. */
    double upload_rate;
    double download_rate;
    int num_peers;
    int num_seeds;
    int torrent_count;
    long long total_upload;
    long long total_download;
} NodestoneProgress;

/**
 * Progress callback. Return 0 to continue, non-zero to abort the download
 * (which surfaces as NS_ERROR_CANCELLED).
 */
typedef int (*NodestoneProgressCallback)(const NodestoneProgress* progress, void* user);

/** Log levels passed to `NodestoneLogCallback`. */
enum NodestoneLogLevel {
    NS_LOG_INFO = 0,
    NS_LOG_WARNING = 1,
    NS_LOG_ERROR = 2
};

typedef void (*NodestoneLogCallback)(int level, const char* message, void* user);

/* ------------------------------------------------------------------------- */
/* Client                                                                     */
/* ------------------------------------------------------------------------- */

/** Opaque client handle. */
typedef struct NodestoneClient NodestoneClient;

/**
 * Creates a client.
 *
 * @param provider      namespace, sources and public keys (borrowed).
 * @param cache_dir     where `.nodestone/` is created (borrowed, UTF-8).
 * @param download_dir  where resolved files are written (borrowed, UTF-8).
 * @param options       tuning, or NULL for defaults (borrowed).
 * @param out_error     receives failure detail, or NULL.
 * @return a handle, or NULL when `out_error->code` explains why.
 */
NS_C_API NodestoneClient* nodestone_client_create(const NodestoneProvider* provider,
                                                  const char* cache_dir,
                                                  const char* download_dir,
                                                  const NodestoneOptions* options,
                                                  NodestoneError* out_error);

/**
 * Creates a client that serves several providers at once.
 *
 * Providers are consulted in the order given: a URL published by an earlier
 * provider is resolved against it, and only when no provider knows it does the
 * lookup fail. Every provider keeps its own namespace, source list and trust
 * root, so one client can serve the official Minecraft manifest alongside a
 * self-hosted one without either being able to impersonate the other.
 *
 * All pointers are borrowed for the duration of this call only.
 *
 * @param providers      array of `provider_count` provider descriptors.
 * @param provider_count at least one; the namespaces must be distinct.
 * @param cache_dir      where `.nodestone/` is created (borrowed, UTF-8).
 * @param download_dir   where resolved files are written (borrowed, UTF-8).
 * @param options        tuning, or NULL for defaults (borrowed).
 * @param out_error      receives failure detail, or NULL.
 * @return a handle, or NULL when `out_error->code` explains why.
 */
NS_C_API NodestoneClient* nodestone_client_create_multi(const NodestoneProvider* providers,
                                                       size_t provider_count,
                                                       const char* cache_dir,
                                                       const char* download_dir,
                                                       const NodestoneOptions* options,
                                                       NodestoneError* out_error);

/** Stops the BitTorrent session and releases the handle. NULL is a no-op. */
NS_C_API void nodestone_client_destroy(NodestoneClient* client);

/** Fetches and verifies `latest.json`. On success `out_revision` gets the new revision. */
NS_C_API int nodestone_client_refresh_manifest(NodestoneClient* client, long long* out_revision,
                                               NodestoneError* out_error);

/** The revision currently cached, or -1. Does not report errors. */
NS_C_API long long nodestone_client_local_revision(NodestoneClient* client);

/**
 * Registers one more provider on a live client.
 *
 * Its manifest is not fetched until the next
 * `nodestone_client_refresh_manifest()`, but its cached state (if any) is
 * usable immediately. Fails with `NS_ERROR_INVALID_ARGUMENT` when a provider
 * with the same namespace is already registered.
 */
NS_C_API int nodestone_client_add_provider(NodestoneClient* client,
                                           const NodestoneProvider* provider,
                                           NodestoneError* out_error);

/** How many providers the client serves, in resolution order. */
NS_C_API size_t nodestone_client_provider_count(NodestoneClient* client);

/**
 * One provider the client serves.
 *
 * Every string and both arrays are copied out and owned by the caller;
 * release them with `nodestone_provider_info_free()`.
 */
typedef struct NodestoneProviderInfo {
    /* e.g. "minecraft". Owned by the result. */
    const char* namespace_id;
    /* Ordered manifest base URLs. Owned by the result. */
    const char** urls;
    size_t url_count;
    /* Base64 minisign public keys. Owned by the result. */
    const char** minisign_keys;
    size_t key_count;
    /* 1 when legacy signatures are accepted for this provider. */
    int allow_legacy_signatures;
} NodestoneProviderInfo;

/** Releases everything a `nodestone_client_provider_at()` call copied out. */
NS_C_API void nodestone_provider_info_free(NodestoneProviderInfo* info);

/**
 * Copies one provider the client serves, in resolution order.
 *
 * Fails with `NS_ERROR_INVALID_ARGUMENT` when `index` is out of range, which
 * also zeroes `*out_info`.
 */
NS_C_API int nodestone_client_provider_at(NodestoneClient* client, size_t index,
                                          NodestoneProviderInfo* out_info,
                                          NodestoneError* out_error);

/** The revision cached for one namespace, or -1 when nothing is cached. */
NS_C_API long long nodestone_client_provider_revision(NodestoneClient* client,
                                                      const char* namespace_id);

/** Resolves an origin URL to a torrent or an inline file. */
NS_C_API int nodestone_client_get_torrent_for_url(NodestoneClient* client, const char* orig_url,
                                                  NodestoneDeliveryResult* out_result,
                                                  NodestoneError* out_error);

/** Resolves a 64-hex Target Hash. `target_path` may be NULL. */
NS_C_API int nodestone_client_get_torrent(NodestoneClient* client, const char* torrenthash,
                                         const char* target_path,
                                         NodestoneDeliveryResult* out_result,
                                         NodestoneError* out_error);

/**
 * Resolves one origin URL to the local path it occupies.
 *
 * The file is *not* necessarily downloaded; use
 * `nodestone_client_download_files()` for that. The returned string is owned
 * by the caller (release with `nodestone_string_free`).
 */
NS_C_API int nodestone_client_get_file(NodestoneClient* client, const char* orig_url,
                                       const char* target_path, char** out_local_path,
                                       NodestoneError* out_error);

/**
 * Resolves many origin URLs at once. The returned batch has no failures for
 * URLs that resolved; unresolved URLs land in `failures`.
 */
NS_C_API int nodestone_client_get_files(NodestoneClient* client, const char** orig_urls,
                                        size_t url_count, NodestoneBatchResult* out_result,
                                        NodestoneError* out_error);

/**
 * Downloads a set of resolved files, grouped by torrent internally.
 *
 * `on_progress` may be NULL. `cancel_flag` may be NULL; otherwise the download
 * stops as soon as `*cancel_flag` becomes non-zero (read from any thread).
 */
NS_C_API int nodestone_client_download_files(NodestoneClient* client,
                                             const NodestoneFileRequest* requests,
                                             size_t request_count,
                                             NodestoneProgressCallback on_progress,
                                             void* progress_user,
                                             const int* cancel_flag,
                                             NodestoneBatchResult* out_result,
                                             NodestoneError* out_error);

/** Resolves and downloads in one call. */
NS_C_API int nodestone_client_fetch_files(NodestoneClient* client, const char** orig_urls,
                                          size_t url_count, NodestoneProgressCallback on_progress,
                                          void* progress_user, const int* cancel_flag,
                                          NodestoneBatchResult* out_result,
                                          NodestoneError* out_error);

/* ------------------------------------------------------------------------- */
/* Seeding                                                                    */
/* ------------------------------------------------------------------------- */

/**
 * The live state of one seeded torrent. Mirrors `nodestone::SeedStatus`.
 *
 * `state` is one of the static strings "checking", "downloading", "seeding",
 * "finished", "stalled" or "error"; it never needs freeing.
 */
typedef struct NodestoneSeedStatus {
    /* 64 lowercase hex characters. */
    const char* torrenthash;
    /* `info["name"]`. */
    const char* name;
    /* "checking" | "downloading" | "seeding" | "finished" | "stalled" | "error". */
    const char* state;
    float progress;
    long long total_size;
    long long total_done;
    long long total_upload;
    long long total_download;
    double upload_rate;
    double download_rate;
    int num_peers;
    int num_seeds;
    int num_complete;
} NodestoneSeedStatus;

/**
 * Seeds a torrent that is already present on disk and returns its v2
 * info-hash. `save_path` and `content_path` may be NULL; when `content_path`
 * is given it names the payload directly (a file for a single-file torrent, or
 * the root directory of a multi-file torrent) and overrides `save_path`.
 *
 * On success the returned string is owned by the caller and must be released
 * with `nodestone_string_free()`.
 */
NS_C_API int nodestone_client_seed_torrent(NodestoneClient* client, const char* torrent_file,
                                           const char* save_path, const char* content_path,
                                           char** out_torrenthash, NodestoneError* out_error);

/** Fills `out_status` with the live state of a seeded torrent. */
NS_C_API int nodestone_client_seed_status(NodestoneClient* client, const char* torrenthash,
                                          NodestoneSeedStatus* out_status,
                                          NodestoneError* out_error);

/** Pauses serving a seeded torrent (keeps it loaded). */
NS_C_API int nodestone_client_pause_seed(NodestoneClient* client, const char* torrenthash,
                                         NodestoneError* out_error);

/** Resumes a paused seed. */
NS_C_API int nodestone_client_resume_seed(NodestoneClient* client, const char* torrenthash,
                                          NodestoneError* out_error);

/**
 * Advances one seeded torrent for at most `run_for_ms` milliseconds (clamped to
 * [0, 60000]) and writes its status to `out_status`. A daemon calls this in a
 * loop so every torrent makes progress without blocking indefinitely.
 */
NS_C_API int nodestone_client_service_seed(NodestoneClient* client, const char* torrenthash,
                                           int run_for_ms, NodestoneSeedStatus* out_status,
                                           NodestoneError* out_error);

/** Stops seeding a torrent and removes it from the session (payload is kept). */
NS_C_API int nodestone_client_stop_seed(NodestoneClient* client, const char* torrenthash,
                                        NodestoneError* out_error);

/**
 * Where one file of a downloaded torrent is expected on disk. Mirrors
 * `nodestone::SeedFilePlan`. Every string belongs to the plan and is released
 * with `nodestone_seed_plan_free()`.
 */
typedef struct NodestoneSeedFilePlan {
    int file_index;
    /** `<host>/<sub/path>`; "" (never NULL) for a single-file torrent. */
    const char* rel_path;
    /** Absolute path the downloader writes this file to. */
    const char* expected_path;
    long long size;
    /** Bytes on disk, or -1 when the file is absent. */
    long long actual_size;
    /** 1 when the file exists with exactly `size` bytes. */
    int present;
} NodestoneSeedFilePlan;

/**
 * Where a downloaded torrent's files are expected, and which are missing or the
 * wrong size. Mirrors `nodestone::SeedPlan`.
 *
 * `missing` and `size_mismatch` hold `file_index` values and may be NULL when
 * their count is 0. Release the whole plan with `nodestone_seed_plan_free()`.
 */
typedef struct NodestoneSeedPlan {
    const char* torrenthash;
    const char* name;
    /** Pass as `content_path` to the seeding calls. */
    const char* content_path;
    const NodestoneSeedFilePlan* files;
    size_t file_count;
    const int* missing;
    size_t missing_count;
    const int* size_mismatch;
    size_t size_mismatch_count;
} NodestoneSeedPlan;

/**
 * Fills `out_plan` with where the torrent `torrenthash` was expected to land on
 * disk and whether it is all there.
 *
 * `torrenthash` names a torrent this client downloaded; its cached `.torrent` is
 * what identifies the files. The check is a stat() per file: nothing is
 * fetched, deleted or modified. Call it before
 * `nodestone_client_seed_downloaded()` to find out whether seeding can serve
 * the whole torrent.
 *
 * Returns NS_ERROR_NOT_FOUND when no `.torrent` for the hash is cached.
 */
NS_C_API int nodestone_client_plan_seed(NodestoneClient* client, const char* torrenthash,
                                        NodestoneSeedPlan* out_plan, NodestoneError* out_error);

/** Releases a plan filled by `nodestone_client_plan_seed()` (safe on a zeroed one). */
NS_C_API void nodestone_seed_plan_free(NodestoneSeedPlan* plan);

/**
 * Seeds a torrent whose payload this client downloaded, deriving the content
 * path from the download layout instead of asking the caller for one.
 *
 * Equivalent to taking `content_path` from `nodestone_client_plan_seed()` and
 * calling `nodestone_client_seed_torrent()`. The returned string is the v2
 * info-hash, owned by the caller and released with `nodestone_string_free()`.
 */
NS_C_API int nodestone_client_seed_downloaded(NodestoneClient* client, const char* torrenthash,
                                              char** out_torrenthash, NodestoneError* out_error);

/* ------------------------------------------------------------------------- */
/* Upload budget                                                              */
/* ------------------------------------------------------------------------- */

/**
 * Applies an upload budget to a running client.
 *
 * `rate_limit` takes effect immediately. `daily_limit` is checked against the
 * persisted counter for the current UTC day, so lowering it mid-day can stop
 * uploading at once and raising it resumes without a restart. Seeded torrents
 * are not removed either way; they simply stop uploading.
 *
 * Both fields are "0 = unlimited"; negative values are rejected with
 * `NS_ERROR_INVALID_ARGUMENT`.
 */
NS_C_API int nodestone_client_set_upload_limits(NodestoneClient* client,
                                                const NodestoneUploadLimits* limits,
                                                NodestoneError* out_error);

/** Copies the upload limits currently in force into `out_limits`. */
NS_C_API int nodestone_client_upload_limits(NodestoneClient* client,
                                            NodestoneUploadLimits* out_limits,
                                            NodestoneError* out_error);

/** Payload bytes uploaded during the current UTC day, across all torrents. */
NS_C_API long long nodestone_client_uploaded_today(NodestoneClient* client);

/**
 * Payload bytes still allowed today, or -1 when no daily limit is set.
 * Returns 0 once the budget is spent.
 */
NS_C_API long long nodestone_client_remaining_daily_upload(NodestoneClient* client);

/**
 * Replaces the upload policy for this client.
 *
 * Takes effect immediately: turning seeding off on a metered link pauses every
 * torrent that is currently seeding, and turning it back on resumes exactly the
 * torrents the SDK paused -- not the ones the launcher paused itself. Requires
 * a started client and returns `NS_ERROR_NOT_INITIALISED` otherwise.
 */
NS_C_API int nodestone_client_set_upload_policy(NodestoneClient* client,
                                                const NodestoneUploadPolicy* policy,
                                                NodestoneError* out_error);

/** Copies the upload policy currently in force into `out_policy`. */
NS_C_API int nodestone_client_upload_policy(NodestoneClient* client,
                                            NodestoneUploadPolicy* out_policy,
                                            NodestoneError* out_error);

/**
 * Declares the cost of the current network, overriding detection.
 *
 * Passing `NS_NETWORK_COST_UNKNOWN` hands the decision back to platform
 * detection: it is the only way to undo an explicit answer.
 */
NS_C_API int nodestone_client_set_network_cost(NodestoneClient* client,
                                               int cost,
                                               NodestoneError* out_error);

/** The network cost the policy is currently evaluated against. */
NS_C_API int nodestone_client_network_cost(NodestoneClient* client,
                                           int* out_cost,
                                           NodestoneError* out_error);

/* ------------------------------------------------------------------------- */
/* Manifest listing                                                           */
/* ------------------------------------------------------------------------- */

/** One torrent the current manifest publishes. Mirrors `nodestone::TorrentListing`. */
typedef struct NodestoneTorrentListing {
    /* 64 lowercase hex characters. Owned by the result. */
    const char* torrenthash;
    /* Human-readable display name (magnet `dn`), or "". Owned by the result. */
    const char* name;
    /* "integrated" | "url" | "magnetic" | "raw_file". Owned by the result. */
    const char* delivery_kind;
    /* First .torrent URL, or "". Owned by the result. */
    const char* torrent_url;
    /* Magnet link, or "". Owned by the result. */
    const char* magnet;
    /* Payload size in bytes, or -1 when not expanded yet. */
    long long total_size;
} NodestoneTorrentListing;

/** A full listing, released with `nodestone_torrent_listing_free()`. */
typedef struct NodestoneTorrentListingResult {
    NodestoneTorrentListing* torrents;
    size_t count;
} NodestoneTorrentListingResult;

/** Releases every string and the array inside a listing result. */
NS_C_API void nodestone_torrent_listing_free(NodestoneTorrentListingResult* result);

/**
 * Lists every torrent the manifest publishes (fetching/verifying it first if
 * needed). The listing is derived from the signature-verified manifest.
 */
NS_C_API int nodestone_client_list_torrents(NodestoneClient* client,
                                            NodestoneTorrentListingResult* out_result,
                                            NodestoneError* out_error);

/** Deletes cached torrents that the current manifest no longer references. */
NS_C_API int nodestone_client_prune(NodestoneClient* client, NodestoneError* out_error);

/** Bytes currently occupied by the SDK's state directory. */
NS_C_API long long nodestone_client_cache_size(NodestoneClient* client);

/** Stops the session. The handle stays valid for `_destroy()`. */
NS_C_API void nodestone_client_shutdown(NodestoneClient* client);

/** Installs a diagnostic sink, or removes it with NULL. */
NS_C_API void nodestone_client_set_log_callback(NodestoneClient* client,
                                                NodestoneLogCallback callback, void* user);

/** A diagnostic snapshot owned by the caller. */
NS_C_API int nodestone_client_diagnostics(NodestoneClient* client, char** out_text,
                                          NodestoneError* out_error);

/* ------------------------------------------------------------------------- */
/* Utilities                                                                  */
/* ------------------------------------------------------------------------- */

/** The SDK version this library was built as, "major.minor.patch" (e.g.
 *  "1.2.3"). It is set by the CMake project VERSION. Static storage. */
NS_C_API const char* nodestone_sdk_version(void);

/** The NCP revision this SDK implements, e.g. "v0.11". Static storage. */
NS_C_API const char* nodestone_ncp_version(void);

/** The libtorrent version this SDK was built against. Static storage. */
NS_C_API const char* nodestone_libtorrent_version(void);

/**
 * Computes the NSFID for an origin URL: `url:<Base64(normalize_url(url))>`.
 *
 * Exposed so a launcher can pre-compute keys for its own bookkeeping. The
 * result is owned by the caller.
 */
NS_C_API int nodestone_nsfid_for_url(const char* orig_url, char** out_nsfid,
                                     NodestoneError* out_error);

/** Releases a string the SDK handed back. NULL is a no-op. */
NS_C_API void nodestone_string_free(char* text);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* NODESTONE_C_API_H */
