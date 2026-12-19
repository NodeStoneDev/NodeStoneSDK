/*
 * ns5e - the private C ABI between the Rust `nodestone-engine` crate and the
 * C++ libtorrent shim in ns5e_engine.cpp.
 *
 * This is NOT a public SDK ABI. Both sides are compiled from this repository
 * at the same time; the header exists only so the Rust side has a stable,
 * C-compatible calling convention and type layout.
 *
 * Design rules of the shim (see docs/0.5.0-rust-core.md):
 *   - The C++ side never calls back into Rust. Every operation is a short,
 *     synchronous call that returns a result or a snapshot; waiting is done
 *     by polling from Rust, which also owns cancellation.
 *   - No pointers passed by Rust are retained after a call returns; every
 *     string or blob is copied into caller-provided buffers.
 *   - No business policy (selection plans, seed state machine, upload quota,
 *     fastresume fingerprints) lives on this side.
 *
 * Error convention
 *   Functions that can fail return an int32_t (or int64_t): NS5E_OK (0) on
 *   success, or a negative NS5E_ERR_* value. Each such function clears the
 *   calling thread's last error on entry; on failure it stores a UTF-8
 *   message that can be read with ns5e_last_error_code() /
 *   ns5e_last_error_message(). Functions returning pointers (version strings,
 *   accessors) do not touch the last error and are documented below.
 *
 * String copy convention (ns5e_last_error_message, ns5e_torrent_info_file_path)
 *   Returns the total number of bytes in the UTF-8 string, excluding the
 *   terminating NUL, or a negative NS5E_ERR_* code on failure. When buffer is
 *   non-NULL and capacity > 0, the string is copied and NUL-terminated; if it
 *   does not fit, it is truncated at a UTF-8 code point boundary. Passing
 *   buffer == NULL together with capacity == 0 only queries the length.
 */
#ifndef NS5E_H
#define NS5E_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Version of this C ABI. Bumped on incompatible layout or signature changes. */
#define NS5E_ABI_VERSION 3u

/*
 * Capacity needed to hold any torrent id (64 hex chars + NUL). Torrent ids
 * are lowercase hex: the v2 info-hash (64 chars) when the torrent has one,
 * otherwise the v1 info-hash (40 chars).
 */
#define NS5E_MAX_ID_LEN 65

/* Error codes. All failures are negative; NS5E_OK is 0. */
enum
{
    NS5E_OK = 0,
    NS5E_ERR_INVALID_ARGUMENT = -1,
    NS5E_ERR_NOT_FOUND = -2,
    NS5E_ERR_DUPLICATE = -3,
    NS5E_ERR_INVALID_TORRENT = -4,
    NS5E_ERR_LIBTORRENT = -5,
    NS5E_ERR_NOT_RUNNING = -6,
    NS5E_ERR_NO_METADATA = -7,
    NS5E_ERR_OUT_OF_RANGE = -8,
    NS5E_ERR_UNSUPPORTED = -9,
    NS5E_ERR_INTERNAL = -10,
    NS5E_ERR_RESUME_INVALID = -11,
    NS5E_ERR_IO = -12,
    NS5E_ERR_BUFFER_TOO_SMALL = -13
};

/* Bit flags for ns5e_add_torrent_params::flags. */
enum
{
    /* Add the torrent paused; it does not connect until resumed. */
    NS5E_ADD_PAUSED = 1 << 0,
    /* Assume files are already complete and skip hashing (libtorrent seed_mode). */
    NS5E_ADD_SEED_MODE = 1 << 1,
    /* Force a full hash check of existing files right after adding. */
    NS5E_ADD_FORCE_RECHECK = 1 << 2
};

/*
 * Snapshot of libtorrent's torrent state. This is the raw engine state; the
 * higher-level states (e.g. "stalled") are derived in Rust.
 */
enum
{
    NS5E_TORRENT_STATE_CHECKING_FILES = 0,
    NS5E_TORRENT_STATE_CHECKING_RESUME_DATA = 1,
    NS5E_TORRENT_STATE_DOWNLOADING_METADATA = 2,
    NS5E_TORRENT_STATE_DOWNLOADING = 3,
    NS5E_TORRENT_STATE_FINISHED = 4,
    NS5E_TORRENT_STATE_SEEDING = 5,
    NS5E_TORRENT_STATE_UNKNOWN = 6
};

/* Proxy selection modes for ns5e_session_config::proxy_mode. */
enum
{
    /* Environment variables, then the Windows system proxy when enabled. */
    NS5E_PROXY_AUTO = 0,
    /* Never use a proxy and ignore all proxy configuration. */
    NS5E_PROXY_DISABLED = 1,
    /* Always use proxy_url (http, socks5 or socks5h) plus optional no_proxy. */
    NS5E_PROXY_EXPLICIT = 2
};

/* Network cost reported by ns5e_probe_network_cost. */
enum
{
    NS5E_NETWORK_COST_UNKNOWN = 0,
    NS5E_NETWORK_COST_UNMETERED = 1,
    NS5E_NETWORK_COST_METERED = 2
};

typedef struct ns5e_session ns5e_session;
typedef struct ns5e_torrent_info ns5e_torrent_info;

typedef struct ns5e_session_config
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
    /* Maximum concurrent web seed connections; 0 uses the SDK default (32). */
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
    /* NS5E_PROXY_*. */
    int32_t proxy_mode;
    /* Explicit-only: proxy URL (http://, socks5://, socks5h://, optional
     * user:password@ and port). Must be NULL in auto/disabled mode. */
    const char *proxy_url;
    /* Explicit-only: comma-separated no_proxy exemptions for web seeds.
     * Must be NULL in auto/disabled mode. */
    const char *no_proxy;
} ns5e_session_config;

typedef struct ns5e_file_rename
{
    /* File index inside the torrent. */
    int32_t file_index;
    /* New absolute target path (UTF-8). */
    const char *target_path;
} ns5e_file_rename;

typedef struct ns5e_add_torrent_params
{
    /* .torrent bytes; mutually exclusive with magnet_uri. */
    const uint8_t *torrent_bytes;
    int64_t torrent_bytes_len;
    /* Magnet URI; mutually exclusive with torrent_bytes. */
    const char *magnet_uri;
    /* Required: save path for this torrent (UTF-8; created if missing). */
    const char *save_path;
    /* NS5E_ADD_* flags. */
    int32_t flags;
    /* Selected file indices; NULL selects every file, a non-NULL array with
     * count 0 selects no file. */
    const int32_t *selected_files;
    int32_t selected_file_count;
    /* Per-file rename targets; requires torrent_bytes. */
    const ns5e_file_rename *renames;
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
} ns5e_add_torrent_params;

typedef struct ns5e_file_entry
{
    int32_t index;
    /* Non-zero for BEP-47 padding files. */
    int32_t pad_file;
    /* Byte offset of the file inside the torrent. */
    int64_t offset;
    int64_t size;
} ns5e_file_entry;

typedef struct ns5e_torrent_status
{
    /* NS5E_TORRENT_STATE_*. */
    int32_t state;
    int32_t has_metadata;
    int32_t is_seeding;
    int32_t is_finished;
    int32_t is_paused;
    /* libtorrent error code value; 0 = no error. The message is copied into
     * the caller's error buffer of ns5e_session_torrent_status(). */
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
} ns5e_torrent_status;

/* Aggregate snapshot over every torrent in the session. */
typedef struct ns5e_totals
{
    int32_t torrent_count;
    int32_t num_peers;
    int32_t num_seeds;
    int64_t total_upload;
    int64_t total_download;
    int64_t upload_rate;
    int64_t download_rate;
} ns5e_totals;

/* Cumulative upload bytes for one active torrent. The id is a 40/64-byte
 * lowercase hex string and is NUL-terminated. */
typedef struct ns5e_torrent_upload
{
    char id[NS5E_MAX_ID_LEN];
    int64_t total_upload;
} ns5e_torrent_upload;

/* Mutable session tuning knobs (the fields of ns5e_session_config that 0.4
 * allowed changing through Client::setOptions). */
typedef struct ns5e_runtime_settings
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
} ns5e_runtime_settings;

/* ------------------------------------------------------------------------ */
/* Last error (thread-local)                                                 */
/* ------------------------------------------------------------------------ */

/* Error code of the last failed call on this thread (0 = none). */
uint32_t ns5e_last_error_code(void);
/* Copy the last error message; see the string copy convention above. */
int32_t ns5e_last_error_message(char *buffer, int32_t capacity);
/* Forget the last error without running another engine call. */
void ns5e_last_error_clear(void);

/* ------------------------------------------------------------------------ */
/* Engine identity                                                           */
/* ------------------------------------------------------------------------ */

/* NS5E_ABI_VERSION compiled into the shim. */
uint32_t ns5e_abi_version(void);
/* Static libtorrent version string (e.g. "2.1.3.0"); never NULL. */
const char *ns5e_libtorrent_version(void);

/* Probe the platform's current network cost and store one of
 * NS5E_NETWORK_COST_* in *out_cost. On Windows this asks the Network List
 * Manager (INetworkCostManager::GetCost); an offline machine is Unmetered,
 * and COM/NLM failures are Unknown. Other platforms always report Unknown.
 * Returns NS5E_ERR_INVALID_ARGUMENT when out_cost is NULL, otherwise
 * NS5E_OK. The probe has no session and may be called from any thread. */
int32_t ns5e_probe_network_cost(uint32_t *out_cost);

/* ------------------------------------------------------------------------ */
/* Session                                                                   */
/* ------------------------------------------------------------------------ */

/* Create a session. On success stores the new handle in *out_session. */
int32_t ns5e_session_create(const ns5e_session_config *config, ns5e_session **out_session);
/* Stop the session and persist state (session.state + fastresume/<id>.resume
 * under state_dir, when configured). Idempotent and NULL-safe: calling it on
 * an already stopped session returns NS5E_OK. If persisting state fails the
 * session is still stopped and the call returns NS5E_ERR_IO. */
int32_t ns5e_session_shutdown(ns5e_session *session);
/* Shut the session down if needed and free the handle. NULL-safe. */
void ns5e_session_destroy(ns5e_session *session);
/* Actual bound listen port (0 when not listening). */
int32_t ns5e_session_listen_port(ns5e_session *session);
/* Apply a new session-wide upload rate limit (bytes/second, 0 = unlimited). */
int32_t ns5e_session_set_upload_rate_limit(ns5e_session *session, int64_t bytes_per_second);
/* Apply the runtime-mutable subset of ns5e_session_config. */
int32_t ns5e_session_apply_settings(ns5e_session *session,
                                    const ns5e_runtime_settings *settings);
/* Apply proxy settings to a running session. mode is NS5E_PROXY_*.
 * proxy_url and no_proxy must be NULL unless mode is NS5E_PROXY_EXPLICIT. */
int32_t ns5e_session_set_proxy(ns5e_session *session, int32_t proxy_mode,
                               const char *proxy_url, const char *no_proxy);
/* Apply a new session-wide connection limit. 0 restores libtorrent's default. */
int32_t ns5e_session_set_connections_limit(ns5e_session *session, int32_t connections_limit);
/* Aggregate rates, transfer totals and swarm counts over all torrents. */
int32_t ns5e_session_totals(ns5e_session *session, ns5e_totals *out_totals);
/* Snapshot the cumulative upload counter of every active torrent. On entry
 * *out_count receives the number of active torrents. If out_entries is NULL
 * or capacity is smaller than that count, no entries are written and the
 * function returns NS5E_ERR_BUFFER_TOO_SMALL; pass a buffer of at least
 * *out_count entries and call again. */
int32_t ns5e_session_upload_snapshot(ns5e_session *session,
                                     ns5e_torrent_upload *out_entries,
                                     int32_t capacity, int32_t *out_count);

/* Add a .torrent (from bytes) or magnet URI. id_buffer must hold at least
 * NS5E_MAX_ID_LEN bytes and receives the new torrent's id. Duplicate add is
 * rejected with NS5E_ERR_DUPLICATE; malformed input with NS5E_ERR_INVALID_TORRENT. */
int32_t ns5e_session_add_torrent(ns5e_session *session, const ns5e_add_torrent_params *params,
                                 char *id_buffer, int32_t id_capacity);

/* Snapshot a torrent's status. When error_buffer is non-NULL and
 * error_capacity > 0, the torrent's libtorrent error message (empty when
 * errc == 0) is copied there, NUL-terminated and truncated if needed. */
int32_t ns5e_session_torrent_status(ns5e_session *session, const char *id,
                                    ns5e_torrent_status *out_status, char *error_buffer,
                                    int32_t error_capacity);

/* Build a torrent-info object for an added torrent (requires metadata; fails
 * with NS5E_ERR_NO_METADATA while a magnet is still fetching it). */
int32_t ns5e_session_torrent_info(ns5e_session *session, const char *id,
                                  ns5e_torrent_info **out_info);

/* Serialize a torrent's .torrent file. Copies min(capacity, needed) bytes into
 * buffer and returns the total needed byte count, or a negative NS5E_ERR_*. */
int64_t ns5e_session_torrent_export(ns5e_session *session, const char *id, uint8_t *buffer,
                                    int64_t capacity);

/* Pause / resume a torrent. Resume also clears libtorrent's auto_managed flag. */
int32_t ns5e_session_torrent_pause(ns5e_session *session, const char *id);
int32_t ns5e_session_torrent_resume(ns5e_session *session, const char *id);
/* Force a full hash check of all files. */
int32_t ns5e_session_torrent_force_recheck(ns5e_session *session, const char *id);
/* Request an immediate tracker reannounce. */
int32_t ns5e_session_torrent_force_reannounce(ns5e_session *session, const char *id);
/* Set file priorities: selected files get default priority, all others
 * dont_download. NULL selected_files selects every file; a non-NULL array
 * with selected_count 0 selects no file. */
int32_t ns5e_session_torrent_set_file_priorities(ns5e_session *session, const char *id,
                                                 const int32_t *selected_files,
                                                 int32_t selected_count);
/* Rename a file; the rename itself completes asynchronously inside libtorrent. */
int32_t ns5e_session_torrent_rename_file(ns5e_session *session, const char *id,
                                         int32_t file_index, const char *target_path);
/* Remove a torrent from the session. When delete_files is non-zero libtorrent
 * also deletes the torrent's files from disk. */
int32_t ns5e_session_torrent_remove(ns5e_session *session, const char *id, int32_t delete_files);

/* ------------------------------------------------------------------------ */
/* Torrent info objects (owned by the caller; free with ns5e_torrent_info_free) */
/* ------------------------------------------------------------------------ */

/* Parse .torrent bytes without touching any session. */
int32_t ns5e_torrent_parse(const uint8_t *bytes, int64_t length, ns5e_torrent_info **out_info);
void ns5e_torrent_info_free(ns5e_torrent_info *info);

/* The accessors below never fail for a valid object; NULL input returns a
 * safe empty value. Returned string pointers live until the object is freed. */
const char *ns5e_torrent_info_name(const ns5e_torrent_info *info);
/* Lowercase hex info-hash, or "" when the torrent has no such hash. */
const char *ns5e_torrent_info_hash_v1(const ns5e_torrent_info *info);
const char *ns5e_torrent_info_hash_v2(const ns5e_torrent_info *info);
int64_t ns5e_torrent_info_total_size(const ns5e_torrent_info *info);
int32_t ns5e_torrent_info_piece_length(const ns5e_torrent_info *info);
int32_t ns5e_torrent_info_num_files(const ns5e_torrent_info *info);

/* Scalars for one file; returns NS5E_OK or a negative error (-8 out of range). */
int32_t ns5e_torrent_info_file(const ns5e_torrent_info *info, int32_t file_index,
                               ns5e_file_entry *out_entry);
/* Path relative to the save path, using '/' separators. String copy convention. */
int32_t ns5e_torrent_info_file_path(const ns5e_torrent_info *info, int32_t file_index,
                                    char *buffer, int32_t capacity);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* NS5E_H */
