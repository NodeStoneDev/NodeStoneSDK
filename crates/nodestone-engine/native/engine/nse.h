/*
 * nse - the private C ABI between the Rust `nodestone-engine` crate and the
 * native libtorrent shim in nse_engine.cpp.
 *
 * This is NOT a public SDK ABI. Both sides are compiled from this repository
 * at the same time; the header exists only so the Rust side has a stable,
 * C-compatible calling convention and type layout.
 *
 * Design rules of the shim:
 *   - The native side never calls back into Rust. Every operation is a short,
 *     synchronous call that returns a result or a snapshot; waiting is done
 *     by polling from Rust, which also owns cancellation.
 *   - No pointers passed by Rust are retained after a call returns; every
 *     string or blob is copied into caller-provided buffers.
 *   - No business policy (selection plans, seed state machine, upload quota,
 *     fastresume fingerprints) lives on this side.
 *
 * Error convention
 *   Functions that can fail return an int32_t (or int64_t): NSE_OK (0) on
 *   success, or a negative NSE_ERR_* value. Each such function clears the
 *   calling thread's last error on entry; on failure it stores a UTF-8
 *   message that can be read with nse_last_error_code() /
 *   nse_last_error_message(). Functions returning pointers (version strings,
 *   accessors) do not touch the last error and are documented below.
 *
 * String copy convention (nse_last_error_message, nse_torrent_info_file_path)
 *   Returns the total number of bytes in the UTF-8 string, excluding the
 *   terminating NUL, or a negative NSE_ERR_* code on failure. When buffer is
 *   non-NULL and capacity > 0, the string is copied and NUL-terminated; if it
 *   does not fit, it is truncated at a UTF-8 code point boundary. Passing
 *   buffer == NULL together with capacity == 0 only queries the length.
 */
#ifndef NSE_H
#define NSE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Version of this C ABI. Bumped on incompatible layout or signature changes. */
#define NSE_ABI_VERSION 3u

/*
 * Capacity needed to hold any torrent id (64 hex chars + NUL). Torrent ids
 * are lowercase hex: the v2 info-hash (64 chars) when the torrent has one,
 * otherwise the v1 info-hash (40 chars).
 */
#define NSE_MAX_ID_LEN 65

/* Error codes. All failures are negative; NSE_OK is 0. */
enum
{
    NSE_OK = 0,
    NSE_ERR_INVALID_ARGUMENT = -1,
    NSE_ERR_NOT_FOUND = -2,
    NSE_ERR_DUPLICATE = -3,
    NSE_ERR_INVALID_TORRENT = -4,
    NSE_ERR_LIBTORRENT = -5,
    NSE_ERR_NOT_RUNNING = -6,
    NSE_ERR_NO_METADATA = -7,
    NSE_ERR_OUT_OF_RANGE = -8,
    NSE_ERR_UNSUPPORTED = -9,
    NSE_ERR_INTERNAL = -10,
    NSE_ERR_RESUME_INVALID = -11,
    NSE_ERR_IO = -12,
    NSE_ERR_BUFFER_TOO_SMALL = -13,
    /* The SDK shim and its libtorrent build disagree on layout/trim level. */
    NSE_ERR_ABI_MISMATCH = -14
};

/* Bit flags for nse_add_torrent_params::flags. */
enum
{
    /* Add the torrent paused; it does not connect until resumed. */
    NSE_ADD_PAUSED = 1 << 0,
    /* Assume files are already complete and skip hashing (libtorrent seed_mode). */
    NSE_ADD_SEED_MODE = 1 << 1,
    /* Force a full hash check of existing files right after adding. */
    NSE_ADD_FORCE_RECHECK = 1 << 2
};

/*
 * Snapshot of libtorrent's torrent state. This is the raw engine state; the
 * higher-level states (e.g. "stalled") are derived in Rust.
 */
enum
{
    NSE_TORRENT_STATE_CHECKING_FILES = 0,
    NSE_TORRENT_STATE_CHECKING_RESUME_DATA = 1,
    NSE_TORRENT_STATE_DOWNLOADING_METADATA = 2,
    NSE_TORRENT_STATE_DOWNLOADING = 3,
    NSE_TORRENT_STATE_FINISHED = 4,
    NSE_TORRENT_STATE_SEEDING = 5,
    NSE_TORRENT_STATE_UNKNOWN = 6
};

/* Proxy selection modes for nse_session_config::proxy_mode. */
enum
{
    /* Environment variables, then the Windows system proxy when enabled. */
    NSE_PROXY_AUTO = 0,
    /* Never use a proxy and ignore all proxy configuration. */
    NSE_PROXY_DISABLED = 1,
    /* Always use proxy_url (http, socks5 or socks5h) plus optional no_proxy. */
    NSE_PROXY_EXPLICIT = 2
};

/* NAT traversal selection for nse_session_config::nat_traversal. */
enum
{
    /* No router port mapping is attempted. */
    NSE_NAT_OFF = 0,
    /* Try both UPnP and NAT-PMP (the default). */
    NSE_NAT_AUTO = 1,
    /* UPnP IGD only. */
    NSE_NAT_UPNP = 2,
    /* NAT-PMP only. */
    NSE_NAT_NATPMP = 3
};

/* Snapshot of the router port-mapping state, refreshed from libtorrent
 * alerts. Strings are fixed-size UTF-8 buffers, always NUL-terminated. */
typedef struct nse_port_mapping_state
{
    /* Effective nat_traversal value (NSE_NAT_*). */
    int32_t nat_traversal;
    /* 1 when a TCP mapping has been reported as successful. */
    int32_t mapped;
    /* 0 none, 1 NAT-PMP/PCP, 2 UPnP IGD (of the last mapping alert). */
    int32_t transport;
    /* External TCP port of the mapping, 0 when unknown. */
    int32_t external_port;
    /* Last port-mapping error text (empty when none). */
    char last_error[256];
    /* Last external IP reported by libtorrent (empty when unknown). */
    char external_address[64];
} nse_port_mapping_state;

/* Network cost reported by nse_probe_network_cost. */
enum
{
    NSE_NETWORK_COST_UNKNOWN = 0,
    NSE_NETWORK_COST_UNMETERED = 1,
    NSE_NETWORK_COST_METERED = 2
};

typedef struct nse_session nse_session;
typedef struct nse_torrent_info nse_torrent_info;

typedef struct nse_session_config
{
    /* Required: directory new torrents are saved in by default (UTF-8). */
    const char *download_dir;
    /* Optional: directory for session.state and fastresume/*.resume (UTF-8). */
    const char *state_dir;
    /* Optional: libtorrent user agent override (NULL/empty = default). */
    const char *user_agent;
    /* Optional: extra tracker URLs appended to every added torrent. */
    const char *const *extra_trackers;
    int32_t extra_tracker_count;
    /* Listen port range. 0 for start means libtorrent's default (6881);
     * end < start (or 0) means "single port". */
    int32_t listen_port_start;
    int32_t listen_port_end;
    /* Non-zero enables DHT; non-zero enables LSD. Both are off when 0. */
    int32_t enable_dht;
    int32_t enable_lsd;
    /* Session-wide upload rate limit in bytes/second; 0 = unlimited. */
    int64_t upload_rate_limit;
    /* Web seed source filter: 0 = origin and mirrors, 1 = mirrors only,
     * 2 = origin only. */
    int32_t source_filter;
    /* Maximum concurrent web seed connections; 0 uses the SDK default (64). */
    int32_t max_web_seed_connections;
    /* Web-seed switch cost: seconds without payload progress before a seed is
     * demoted; 0 disables the stall check. */
    int32_t web_seed_stall_timeout_seconds;
    /* Payload bytes per second a web seed must sustain over the stall window. */
    int32_t web_seed_stall_rate_bytes;
    /* Seconds a demoted seed stays behind healthy candidates; 0 = no dwell. */
    int32_t web_seed_dwell_seconds;
    /* Demotions before a seed is retired; 0 = unlimited. */
    int32_t web_seed_stall_limit;
    /* NSE_PROXY_*. */
    int32_t proxy_mode;
    /* Explicit-only: proxy URL (http://, socks5://, socks5h://, optional
     * user:password@ and port). Must be NULL in auto/disabled mode. */
    const char *proxy_url;
    /* Explicit-only: comma-separated no_proxy exemptions for web seeds.
     * Must be NULL in auto/disabled mode. */
    const char *no_proxy;
    /* NSE_NAT_*. Default (zeroed) is NSE_NAT_OFF; callers normally pass
     * NSE_NAT_AUTO explicitly. */
    int32_t nat_traversal;
    /* Session-wide download rate limit in bytes/second for libtorrent peer
     * and web-seed traffic; 0 = unlimited. Direct HTTP downloads are not
     * affected. Must be within 0..=2147483647. */
    int64_t download_rate_limit;
    /* Non-zero allows BitTorrent peer transport. */
    int32_t enable_peers;
    /* Non-zero allows HTTP web seeds (torrent url-list and NS web seeds). */
    int32_t enable_web_seeds;
    /* Non-zero enables tracker announces and scrapes. */
    int32_t enable_trackers;
    /* Non-zero suppresses torrent piece payload uploads. Peer wire control,
     * requests and metadata traffic remain available so downloads progress. */
    int32_t block_upload;
    /* Optional: PEM bundle with extra CA certificates for libtorrent's TLS
     * connections (trackers and web seeds). NULL or empty keeps the default
     * system trust store only. */
    const char *tls_ca_bundle;
} nse_session_config;

typedef struct nse_file_rename
{
    /* File index inside the torrent. */
    int32_t file_index;
    /* New absolute target path (UTF-8). */
    const char *target_path;
} nse_file_rename;

/* One mount entry of a prepared Nodestone web_seed_mirrors host list.
 *
 * `from` is the literal prefix matched against the NCP-URL-encoded file
 * subpath within the host directory (empty matches every subpath). `to` holds
 * expanded, validated absolute http(s) mirror base URLs without a trailing
 * slash, userinfo, query or fragment. The SDK core performs variable
 * expansion and validation. */
typedef struct nse_web_seed_mirror_mount
{
    const char *from;
    const char *const *to;
    int32_t to_count;
} nse_web_seed_mirror_mount;

/* One host entry of the prepared web_seed_mirrors table. The host is the
 * normalized origin host (`host` or `host:port`) as it appears in the file
 * tree's first level. A host present in the table with no mounts (or an
 * invalid host list) yields no mirrors and suppresses the legacy
 * info["ns-mirrors"] fallback for that host. Hosts absent from the table keep
 * the legacy fallback when the torrent carries one. */
typedef struct nse_web_seed_mirror_host
{
    const char *host;
    const nse_web_seed_mirror_mount *mounts;
    int32_t mount_count;
} nse_web_seed_mirror_host;

typedef struct nse_add_torrent_params
{
    /* .torrent bytes; mutually exclusive with magnet_uri. */
    const uint8_t *torrent_bytes;
    int64_t torrent_bytes_len;
    /* Magnet URI; mutually exclusive with torrent_bytes. */
    const char *magnet_uri;
    /* Required: save path for this torrent (UTF-8; created if missing). */
    const char *save_path;
    /* NSE_ADD_* flags. */
    int32_t flags;
    /* Selected file indices; NULL selects every file, a non-NULL array with
     * count 0 selects no file. */
    const int32_t *selected_files;
    int32_t selected_file_count;
    /* Per-file rename targets; requires torrent_bytes. */
    const nse_file_rename *renames;
    int32_t rename_count;
    /* Optional libtorrent fastresume blob (see read_resume_data); requires
     * torrent_bytes. Only piece-completion state is taken from it: save
     * path, renames, priorities and trackers always come from this call. */
    const uint8_t *resume_data;
    int64_t resume_data_len;
    /* Optional initial peers as numeric "ip:port" strings (IPv6 as
     * "[addr]:port"); requires no tracker/DHT to connect. */
    const char *const *initial_peers;
    int32_t initial_peer_count;
    /* Optional prepared web_seed_mirrors table from the signed manifest;
     * requires torrent_bytes. NULL/0 means the table was absent. */
    const nse_web_seed_mirror_host *web_seed_mirror_hosts;
    int32_t web_seed_mirror_host_count;
    /* Per-torrent connection limit. Positive values are written to
     * libtorrent's add_torrent_params::max_connections; <= 0 leaves the
     * libtorrent default (session-wide limits apply). This is the total
     * torrent connection cap, covering HTTP web seeds, ordinary peers and
     * seeding connections alike. */
    int32_t max_connections;
} nse_add_torrent_params;

typedef struct nse_file_entry
{
    int32_t index;
    /* Non-zero for BEP-47 padding files. */
    int32_t pad_file;
    /* Byte offset of the file inside the torrent. */
    int64_t offset;
    int64_t size;
} nse_file_entry;

typedef struct nse_torrent_status
{
    /* NSE_TORRENT_STATE_*. */
    int32_t state;
    int32_t has_metadata;
    int32_t is_seeding;
    int32_t is_finished;
    int32_t is_paused;
    /* libtorrent error code value; 0 = no error. The message is copied into
     * the caller's error buffer of nse_session_torrent_status(). */
    int32_t errc;
    float progress;
    int32_t num_peers;
    int32_t num_seeds;
    /* Swarm counts; -1 means "unknown". */
    int32_t num_complete;
    int32_t num_incomplete;
    int64_t total;
    int64_t total_done;
    int64_t total_wanted;
    int64_t total_wanted_done;
    int64_t total_upload;
    int64_t total_download;
    int64_t upload_payload_rate;
    int64_t download_payload_rate;
} nse_torrent_status;

/* Aggregate snapshot over every torrent in the session. */
typedef struct nse_totals
{
    int32_t torrent_count;
    int32_t num_peers;
    int32_t num_seeds;
    int64_t total_upload;
    int64_t total_download;
    int64_t upload_rate;
    int64_t download_rate;
} nse_totals;

/* Cumulative upload bytes for one active torrent. The id is a 40/64-byte
 * lowercase hex string and is NUL-terminated. */
typedef struct nse_torrent_upload
{
    char id[NSE_MAX_ID_LEN];
    int64_t total_upload;
} nse_torrent_upload;

/* Mutable session tuning knobs (fields of nse_session_config that
 * may be changed on a running session). */
typedef struct nse_runtime_settings
{
    /* NULL/empty leaves the current user agent unchanged. */
    const char *user_agent;
    int32_t enable_dht;
    int32_t enable_lsd;
    int32_t source_filter;
    int32_t max_web_seed_connections;
    int32_t web_seed_stall_timeout_seconds;
    int32_t web_seed_stall_rate_bytes;
    int32_t web_seed_dwell_seconds;
    int32_t web_seed_stall_limit;
    /* 0 leaves libtorrent's default; callers normally pass the computed cap. */
    int32_t connections_limit;
    /* NSE_NAT_*. Applied to the running session. */
    int32_t nat_traversal;
    /* Session-wide download rate limit in bytes/second; 0 = unlimited. */
    int64_t download_rate_limit;
    /* Runtime peer and web-seed transport switches. */
    int32_t enable_peers;
    int32_t enable_web_seeds;
    int32_t enable_trackers;
    /* Non-zero suppresses torrent piece payload uploads. Peer wire control,
     * requests and metadata traffic remain available so downloads progress. */
    int32_t block_upload;
} nse_runtime_settings;

/* ------------------------------------------------------------------------ */
/* Last error (thread-local)                                                 */
/* ------------------------------------------------------------------------ */

/* Error code of the last failed call on this thread (0 = none). */
uint32_t nse_last_error_code(void);
/* Copy the last error message; see the string copy convention above. */
int32_t nse_last_error_message(char *buffer, int32_t capacity);
/* Forget the last error without running another engine call. */
void nse_last_error_clear(void);

/* ------------------------------------------------------------------------ */
/* Engine identity                                                           */
/* ------------------------------------------------------------------------ */

/* NSE_ABI_VERSION compiled into the shim. */
uint32_t nse_abi_version(void);
/* Static libtorrent version string (e.g. "2.1.3.0"); never NULL. */
const char *nse_libtorrent_version(void);

/* Probe the platform's current network cost and store one of
 * NSE_NETWORK_COST_* in *out_cost. On Windows this asks the Network List
 * Manager (INetworkCostManager::GetCost); an offline machine is Unmetered,
 * and COM/NLM failures are Unknown. Other platforms always report Unknown.
 * Returns NSE_ERR_INVALID_ARGUMENT when out_cost is NULL, otherwise
 * NSE_OK. The probe has no session and may be called from any thread. */
int32_t nse_probe_network_cost(uint32_t *out_cost);

/* ------------------------------------------------------------------------ */
/* Session                                                                   */
/* ------------------------------------------------------------------------ */

/* Create a session. On success stores the new handle in *out_session. */
int32_t nse_session_create(const nse_session_config *config, nse_session **out_session);
/* Stop the session and persist state (session.state + fastresume/<id>.resume
 * under state_dir, when configured). Idempotent and NULL-safe: calling it on
 * an already stopped session returns NSE_OK. If persisting state fails the
 * session is still stopped and the call returns NSE_ERR_IO. */
int32_t nse_session_shutdown(nse_session *session);
/* Shut the session down if needed and free the handle. NULL-safe. */
void nse_session_destroy(nse_session *session);
/* Actual bound listen port (0 when not listening). */
int32_t nse_session_listen_port(nse_session *session);
/* Apply a new session-wide upload rate limit (bytes/second, 0 = unlimited). */
int32_t nse_session_set_upload_rate_limit(nse_session *session, int64_t bytes_per_second);
/* Atomically apply the upload rate limit and the piece payload upload block.
 * When block_upload is non-zero, piece reads and sends pause while queued
 * requests, peer wire control and metadata traffic remain available; direct
 * HTTP downloads are unaffected and resume when the flag is cleared. */
int32_t nse_session_set_upload_state(nse_session *session, int64_t bytes_per_second,
                                      int32_t block_upload);
/* Apply the runtime-mutable subset of nse_session_config. */
int32_t nse_session_apply_settings(nse_session *session,
                                    const nse_runtime_settings *settings);
/* Apply proxy settings to a running session. mode is NSE_PROXY_*.
 * proxy_url and no_proxy must be NULL unless mode is NSE_PROXY_EXPLICIT. */
int32_t nse_session_set_proxy(nse_session *session, int32_t proxy_mode,
                               const char *proxy_url, const char *no_proxy);
/* Apply a new session-wide connection limit. 0 restores libtorrent's default. */
int32_t nse_session_set_connections_limit(nse_session *session, int32_t connections_limit);
/* Snapshot the router port-mapping state. Drains queued libtorrent alerts to
 * refresh the snapshot; call it from the thread that also drives shutdown /
 * flush so resume-data alerts are not consumed elsewhere. */
int32_t nse_session_port_mapping_state(nse_session *session,
                                       nse_port_mapping_state *out_state);
/* Aggregate rates, transfer totals and swarm counts over all torrents. */
int32_t nse_session_totals(nse_session *session, nse_totals *out_totals);
/* Serialize live diagnostics (per-torrent libtorrent status, peers,
 * web-seed state and NS scheduler state) as UTF-8 JSON. Returns the total
 * required byte count including the terminating NUL, or a negative NSE_ERR_*.
 * When buffer is non-NULL and capacity > 0, copies at most capacity - 1 bytes
 * and NUL-terminates. Pass buffer = NULL and capacity = 0 to query the size. */
int64_t nse_session_diagnostics_json(nse_session *session, char *buffer, int64_t capacity);
/* Enable or disable engine diagnostic event capture (default disabled). While
 * enabled, libtorrent alerts are queued for nse_session_diagnostics_events_json.
 * Diagnostic capture uses a reduced alert mask (no debug/log chatter) and a
 * larger alert queue; disabling restores the default mask and clears events. */
int32_t nse_session_set_diagnostics_enabled(nse_session *session, int32_t enabled);
/* Drain queued diagnostic alerts as a JSON array of {"type","message"}.
 * Returns the total byte count including NUL, or negative NSE_ERR_*.
 * A size query (buffer == NULL, capacity == 0) does not clear the queue;
 * a successful copy clears it. */
int64_t nse_session_diagnostics_events_json(nse_session *session, char *buffer, int64_t capacity);
/* Snapshot the cumulative upload counter of every active torrent. On entry
 * *out_count receives the number of active torrents. If out_entries is NULL
 * or capacity is smaller than that count, no entries are written and the
 * function returns NSE_ERR_BUFFER_TOO_SMALL; pass a buffer of at least
 * *out_count entries and call again. */
int32_t nse_session_upload_snapshot(nse_session *session,
                                     nse_torrent_upload *out_entries,
                                     int32_t capacity, int32_t *out_count);

/* Add a .torrent (from bytes) or magnet URI. id_buffer must hold at least
 * NSE_MAX_ID_LEN bytes and receives the new torrent's id. Duplicate add is
 * rejected with NSE_ERR_DUPLICATE; malformed input with NSE_ERR_INVALID_TORRENT. */
int32_t nse_session_add_torrent(nse_session *session, const nse_add_torrent_params *params,
                                 char *id_buffer, int32_t id_capacity);

/* Snapshot a torrent's status. When error_buffer is non-NULL and
 * error_capacity > 0, the torrent's libtorrent error message (empty when
 * errc == 0) is copied there, NUL-terminated and truncated if needed. */
int32_t nse_session_torrent_status(nse_session *session, const char *id,
                                    nse_torrent_status *out_status, char *error_buffer,
                                    int32_t error_capacity);

/* Build a torrent-info object for an added torrent (requires metadata; fails
 * with NSE_ERR_NO_METADATA while a magnet is still fetching it). */
int32_t nse_session_torrent_info(nse_session *session, const char *id,
                                  nse_torrent_info **out_info);

/* Serialize a torrent's .torrent file. Copies min(capacity, needed) bytes into
 * buffer and returns the total needed byte count, or a negative NSE_ERR_*. */
int64_t nse_session_torrent_export(nse_session *session, const char *id, uint8_t *buffer,
                                    int64_t capacity);

/* Pause / resume a torrent. Resume also clears libtorrent's auto_managed flag. */
int32_t nse_session_torrent_pause(nse_session *session, const char *id);
int32_t nse_session_torrent_resume(nse_session *session, const char *id);
/* Force a full hash check of all files. */
int32_t nse_session_torrent_force_recheck(nse_session *session, const char *id);
/* Flush the disk cache of a torrent and wait up to timeout_ms for the
 * cache_flushed_alert. Returns 0 when the flush completed or the timeout
 * elapsed; non-zero when the session or torrent is unavailable. */
int32_t nse_session_torrent_flush(nse_session *session, const char *id, int32_t timeout_ms);
/* Request an immediate tracker reannounce. */
int32_t nse_session_torrent_force_reannounce(nse_session *session, const char *id);
/* Set file priorities: selected files get default priority, all others
 * dont_download. NULL selected_files selects every file; a non-NULL array
 * with selected_count 0 selects no file. */
int32_t nse_session_torrent_set_file_priorities(nse_session *session, const char *id,
                                                 const int32_t *selected_files,
                                                 int32_t selected_count);
/* Rename a file; the rename itself completes asynchronously inside libtorrent. */
int32_t nse_session_torrent_rename_file(nse_session *session, const char *id,
                                         int32_t file_index, const char *target_path);
/* Remove a torrent from the session. When delete_files is non-zero libtorrent
 * also deletes the torrent's files from disk. */
int32_t nse_session_torrent_remove(nse_session *session, const char *id, int32_t delete_files);

/* ------------------------------------------------------------------------ */
/* Torrent info objects (owned by the caller; free with nse_torrent_info_free) */
/* ------------------------------------------------------------------------ */

/* Parse .torrent bytes without touching any session. */
int32_t nse_torrent_parse(const uint8_t *bytes, int64_t length, nse_torrent_info **out_info);
void nse_torrent_info_free(nse_torrent_info *info);

/* The accessors below never fail for a valid object; NULL input returns a
 * safe empty value. Returned string pointers live until the object is freed. */
const char *nse_torrent_info_name(const nse_torrent_info *info);
/* Lowercase hex info-hash, or "" when the torrent has no such hash. */
const char *nse_torrent_info_hash_v1(const nse_torrent_info *info);
const char *nse_torrent_info_hash_v2(const nse_torrent_info *info);
int64_t nse_torrent_info_total_size(const nse_torrent_info *info);
int32_t nse_torrent_info_piece_length(const nse_torrent_info *info);
int32_t nse_torrent_info_num_files(const nse_torrent_info *info);

/* Scalars for one file; returns NSE_OK or a negative error (-8 out of range). */
int32_t nse_torrent_info_file(const nse_torrent_info *info, int32_t file_index,
                               nse_file_entry *out_entry);
/* Path relative to the save path, using '/' separators. String copy convention. */
int32_t nse_torrent_info_file_path(const nse_torrent_info *info, int32_t file_index,
                                    char *buffer, int32_t capacity);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* NSE_H */
