/*
 * NodeStone 0.5 C ABI (ABI generation 5, library "nodestone5").
 *
 * This header is the binding contract for the C ABI exposed by the
 * nodestone-capi crate. All structured data crosses the boundary as UTF-8
 * JSON strings. No Rust layout is exposed: handles are opaque pointers and
 * only scalar return codes, callbacks and NUL-terminated strings appear here.
 *
 * Threading and callback contract
 * -------------------------------
 * - Handles (ns5_client, ns5_cancel) may be used concurrently from multiple
 *   threads as long as one thread does not free a handle while another still
 *   uses it. Ref-counted internal state keeps a call in flight alive even if
 *   ns5_client_close or ns5_cancel_free is called from another thread, but
 *   callers must not dereference a freed handle.
 * - Progress callbacks run synchronously on the thread that called
 *   ns5_client_call, before that call returns. The library retains no
 *   callback pointer or user pointer after the call returns, and never
 *   invokes a callback after ns5_client_call has returned.
 * - For operations with progress (see the operation table), a provided
 *   progress callback receives exactly one frame with "terminal": true as
 *   its last frame, including error, cancellation and early-validation
 *   paths. Events after a terminal frame are suppressed. Operations without
 *   progress never invoke the progress callback even when one is supplied.
 * - Callback strings are valid only for the duration of the callback. Copy
 *   any data you need to keep. Callbacks may call ns5_cancel_cancel or
 *   ns5_client_close; long-running callbacks block the operation because
 *   callbacks are synchronous.
 * - log_cb receives core log events emitted synchronously during the call.
 *   It uses the same thread and user pointer as progress_cb; events are never
 *   delivered after ns5_client_call returns and are not retained. Each event
 *   is a JSON object {"level": u8, "level_name": "info"|"warn"|"error"|
 *   "debug", "message": string}. Level 0 is info, 1 warn, 2 error.
 * - A NULL cancel argument means an uncancelled per-call handle. A
 *   pre-cancelled handle makes ns5_client_call fail with Cancelled (33) before
 *   the core operation runs.
 *
 * Ownership
 * ---------
 * - Strings returned through `char **` outputs (error_json and out_json) and
 *   from ns5_cancel_new / ns5_client_open handles are library allocations.
 *   Free returned strings with ns5_string_free (NULL is a no-op). Each
 *   returned string must be freed exactly once. Never free with free().
 * - ns5_version and ns5_libtorrent_version return static strings that must
 *   not be freed.
 * - ns5_client_call always populates *out_json on return when out_json is
 *   non-NULL, for both success (return 0) and failure (return nonzero).
 * - Input config_json and op_json are borrowed for the duration of the call
 *   only. Input strings must be NUL-terminated valid UTF-8; config_json and
 *   op_json must be nonempty and at most 16 MiB (16777216 bytes, excluding the
 *   NUL terminator). Invalid UTF-8, NULL, empty or oversized inputs are
 *   rejected with InvalidArgument (1). Error messages never contain NUL.
 * - ns5_client_open returns an opaque handle on success and NULL on failure.
 *   On success *error_json is set to NULL; on failure, when error_json is
 *   non-NULL, it receives a caller-owned error object.
 *
 * Limits and validation
 * ---------------------
 * - Maximum JSON input size: 16 MiB (NS5_MAX_JSON_BYTES).
 * - Operation names are 1..128 bytes.
 * - Unknown fields are rejected by serde's deny_unknown_fields in config,
 *   provider, options, upload limits, operation envelope and operation args.
 *   `args` may be omitted or null (treated as {}).
 * - JSON strings are ordinary JSON; use \\u0000 if you need to represent a
 *   NUL codepoint inside data. Path strings are passed to the core as paths.
 *
 * Error object (error_json / failed out_json)
 * -------------------------------------------
 * {
 *   "code": 1,                 // int32, same value returned by the function
 *   "code_name": "InvalidArgument",
 *   "message": "human-readable detail",
 *   "phase": "parse" | "http" | "io" | "engine" | "verify" | "unknown",
 *   "orig_url": string | null,
 *   "nsfid": string | null,
 *   "retryable": bool
 * }
 *
 * Numeric core error codes
 * ------------------------
 * 0 Ok, 1 InvalidArgument, 2 NotInitialised, 10 SourceUnreachable,
 * 11 ManifestRejected, 12 NoUsableSource, 13 RevisionRollback,
 * 14 IntegrityFailure, 20 NotFound, 30 TorrentUnavailable, 31 TorrentInvalid,
 * 32 DownloadFailed, 33 Cancelled, 40 StorageFailure, 41 SignatureFailure,
 * 42 CaBundleMissing, 43 UploadDisabled, 44 MetadataUnavailable, 45 DiskFull,
 * 99 InternalError.
 *
 * Config JSON schema
 * -----------------
 * {
 *   "cache_dir": "/path/to/cache",       // required, nonempty
 *   "download_dir": "/path/to/downloads",// required, nonempty
 *   "providers": [Provider],             // optional, default []
 *   "options": Options                   // optional, default {}
 * }
 *
 * Provider object:
 * {
 *   "namespace": "minecraft",            // required, nonempty (trimmed)
 *   "urls": ["https://..."],             // required, nonempty
 *   "keys": ["<base64 public key>"],     // required, nonempty
 *   "allow_legacy_signatures": false     // optional, default false
 * }
 *
 * Options object (all fields optional; zero/unset keeps core defaults):
 * {
 *   "enable_dht": true | false,
 *   "enable_lsd": true | false,
 *   "fail_fast": true | false,
 *   "listen_port_start": 0,              // i32, 0 = default
 *   "listen_port_end": 0,                // i32, 0 = default
 *   "extra_trackers": ["udp://..."],     // array<string>
 *   "user_agent": "string",
 *   "session_state_path": "/path",
 *   "client_id": "string",
 *   "max_web_seed_connections": 0,       // i32 >= 0, 0 = default 32
 *   "source_filter": "both" | "mirror" | "origin", // default "both"
 *   "stall_timeout_seconds": 0,          // i32, 0 = default 30; negative disables
 *   "max_parallel_torrents": 0,          // i32, 0 = default 8; negative = unlimited
 *   "upload_limits": {"rate_limit": 0, "daily_limit": 0}, // i64 >= 0, 0 = unlimited
 *   "upload_policy": {"seed_on_metered": false,
 *                     "upload_while_downloading": true,
 *                     "detect_network_cost": true},
 *   "proxy": {"mode": "auto" | "disabled" | "explicit", // default "auto"
 *             "url": "http://proxy:8080",  // explicit only; http/https/socks5/socks5h
 *             "no_proxy": "localhost,.example.com"}, // explicit only
 *   "tls": {"extra_root_certificates": ["/path/ca.pem"]} // extra PEM roots
 * }
 * "auto" uses proxy environment variables plus the OS proxy settings (Windows
 * registry / macOS), "disabled" never proxies, and "explicit" uses only "url"
 * (and optional "no_proxy"). Explicit mode requires "url"; other modes reject
 * "url"/"no_proxy". Invalid proxy settings or unreadable/non-PEM extra root
 * certificates fail client open as InvalidArgument.
 * Negative upload_limits values and negative max_web_seed_connections are
 * rejected by this ABI as InvalidArgument (parse). Core open validates the
 * remaining option combinations.
 *
 * Operation envelope (op_json)
 * ----------------------------
 * {
 *   "op": "download_files",  // required, 1..128 bytes
 *   "args": { ... },         // optional object; omitted/null => {}
 *   "schema_version": 1      // optional; if present must be 1
 * }
 *
 * Unknown envelope fields, unknown operation names and malformed args return
 * InvalidArgument (1) with phase "parse" (except set_options below).
 *
 * Operation table
 * ---------------
 * All successful results are JSON objects. Keys are shown as JSON snippets.
 *
 *   refresh_manifest          args {}                     -> {"revision": i64}
 *       Explicitly refreshes every provider manifest. Honors cancel.
 *   list_torrents             args {}                     -> {"torrents": [TorrentListing]}
 *       TorrentListing: {"torrenthash": string, "name": string,
 *         "delivery_kind": string, "torrent_url": string|null,
 *         "magnet": string|null, "total_size": i64}
 *   download_files            args {"requests": [FileRequest]} -> {"results": [BatchItem]}
 *       FileRequest: {"nsfid_or_url": string, "target_path": string|null (optional)}
 *       Progress: scope "file" events then terminal scope "batch".
 *   fetch_files               args {"urls": [string]}     -> {"results": [BatchItem]}
 *       Progress: scope "file"/"batch" like download_files.
 *   get_file                  args {"nsfid_or_url": string} -> {"local_path": string}
 *       Single-file convenience; no progress callback events. Failure is a
 *       top-level error object.
 *   get_files                 args {"inputs": [string]}   -> {"results": [BatchItem]}
 *       Progress: scope "file"/"batch"; equivalent to fetch_files.
 *   get_torrent               args {"torrenthash": string,
 *                               "target_path": string optional}
 *       -> {"delivery": Delivery}
 *       `target_path` is an optional direct-file destination; it is ignored
 *       for torrent deliveries and rejected for a non-64-hex hash.
 *   get_torrent_for_url       args {"orig_url": string}  -> {"delivery": Delivery}
 *   seed_status               args {}                    -> {"seeds": [SeedStatus]}
 *       SeedStatus: {"torrenthash": string, "name": string, "state": string,
 *         "progress": number, "total_size": i64, "total_done": i64,
 *         "total_upload": i64, "total_download": i64, "upload_rate": number,
 *         "download_rate": number, "num_peers": i32, "num_seeds": i32,
 *         "num_complete": i32}
 *   seed_torrent              args {"path": string, "content_path": string optional}
 *                                                            -> {"torrenthash": string}
 *   seed_version              args {"version_json": string,
 *                               "seed_dir": string optional,
 *                               "assets_dir": string optional,
 *                               "libraries_dir": string optional,
 *                               "fetch_missing_metadata": bool optional}
 *       -> {"version_id": string, "torrents_added": integer,
 *           "files_seeded": integer, "files_missing": integer,
 *           "files_unknown": integer, "torrent_hashes": [string],
 *           "missing": [string], "unknown": [string]}
 *       Seeds the files of an installed Minecraft version in place. Every
 *       file is matched through its published URL/NSFID to a cached torrent;
 *       only regular files matching the document's size (when given) are
 *       selected, missing files are reported and left untouched. `seed_dir`
 *       is the version directory and defaults to the directory holding
 *       `version_json`; `assets_dir` and `libraries_dir` default to the
 *       conventional directories below `seed_dir`. `fetch_missing_metadata`
 *       defaults to true and permits fetching the asset index when no local
 *       copy exists. The call shares the seeding admission gate and returns
 *       UploadDisabled (43) on a forbidden metered link without checking or
 *       uploading. No progress callback frames are emitted.
 *   service_seed              args {"torrenthash": string} -> {}
 *       Progress: scope "seed". Services the seeded torrent until it reaches
 *       "seeding"/"finished" (or fails with DownloadFailed on error/stalled);
 *       an unknown hash returns TorrentUnavailable. Honors cancel and always
 *       emits a terminal frame before returning.
 *   seed_state                args {"torrenthash": string}
 *       -> {"state": "checking"|"downloading"|"seeding"|"finished"|"stalled"|"error"|"unknown"}
 *   pause_seed                args {"torrenthash": string} -> {}
 *   resume_seed               args {"torrenthash": string} -> {}
 *   stop_seed                 args {"torrenthash": string} -> {}
 *   set_upload_limits         args {"rate_limit": i64, "daily_limit": i64} -> {}
 *       Both values must be >= 0; 0 means unlimited.
 *   upload_policy             args {}                    -> {"upload_policy": UploadPolicy}
 *   set_upload_policy         args UploadPolicy          -> {}
 *       All three UploadPolicy fields are optional booleans with the defaults
 *       shown in the Options object; unknown fields are rejected. Applies the
 *       policy to the active engine immediately.
 *   network_cost              args {}                    -> {"network_cost": string}
 *       string is "unknown", "unmetered" or "metered".
 *   set_network_cost          args {"network_cost": string} -> {}
 *       Updates the network cost and immediately re-evaluates seeding
 *       admission and upload policy.
 *   add_provider              args Provider                -> {}
 *   provider_count            args {}                    -> {"count": integer}
 *   provider_at               args {"index": integer >= 0} -> {"provider": Provider}
 *   provider_revision         args {"namespace": string} -> {"revision": i64}
 *   local_revision            args {}                    -> {"revision": i64}
 *   uploaded_today            args {}                    -> {"bytes": i64}
 *   cache_size                args {}                    -> {"bytes": u64}
 *   set_options               args ignored -> error InvalidArgument (1), phase "unknown",
 *       message "operation 'set_options' is not supported by nodestone-core 0.5.0-pre.1"
 *
 * BatchItem (one per requested file, in request order):
 *   success: {"ok": true, "nsfid": string, "local_path": string,
 *             "orig_url": string|null, "torrenthash": string|null}
 *   failure: {"ok": false, "input": string, "nsfid_or_url": string,
 *             "code": i32, "code_name": string, "message": string,
 *             "phase": string}
 * A batch call returns 0 at the ABI level when the core produced a batch
 * outcome, even if individual items failed. A nonzero return means the whole
 * operation failed and out_json is an error object instead.
 *
 * Delivery object:
 * {
 *   "kind": "direct_file" | "torrent",
 *   "meta": {                      // TorrentMeta; for a direct file this is
 *                                  // synthetic metadata with
 *                                  // delivery_kind="raw_file",
 *                                  // file_count=real_file_count=1
 *     "torrenthash": string,
 *     "name": string,
 *     "torrent_file": string,      // empty for direct_file
 *     "delivery_kind": "raw_file" | "integrated" | "url" | "magnetic" | "unknown",
 *     "file_count": i32,
 *     "real_file_count": i32,
 *     "total_size": i64,
 *     "from_cache": bool,
 *     "files": [{
 *       "index": i32, "size": i64, "pad_file": bool,
 *       "rel_path": string, "orig_url": string | null, "nsfid": string | null
 *     }]
 *   },
 *   "local_path": string | null    // set only for a direct_file delivery
 * }
 * A direct-file delivery has already been verified and saved at local_path;
 * a torrent delivery has local_path null and meta describing the cached
 * torrent file and its file tree.
 *
 * Progress JSON (progress_json)
 * -----------------------------
 * {
 *   "files_done": i32,
 *   "files_total": i32,
 *   "bytes_done": i64,
 *   "bytes_total": i64,
 *   "rate": number,
 *   "upload_rate": number,
 *   "download_rate": number,
 *   "num_peers": i32,
 *   "num_seeds": i32,
 *   "torrent_count": i32,
 *   "total_upload": i64,
 *   "total_download": i64,
 *   "scope": "file" | "batch" | "seed",
 *   "item_index": integer | null,
 *   "terminal": bool
 * }
 * The last frame is always terminal=true for a progress-bearing call. If the
 * core fails or returns early before emitting a terminal frame, the ABI
 * synthesizes one from the last observed counters with the operation's scope,
 * item_index=null, and terminal=true. If no progress was observed, counters
 * are zero.
 *
 * Log JSON (log_json)
 * -------------------
 * {"level": u8, "level_name": "info"|"warn"|"error"|"debug",
 *  "message": string}
 * Log events are emitted synchronously on the thread executing the call and
 * never after it returns. A log callback that is NULL suppresses log events.
 */

#ifndef NODESTONE5_NS5_H
#define NODESTONE5_NS5_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define NS5_ABI_VERSION 5u
#define NS5_MAX_JSON_BYTES 16777216u

typedef struct ns5_client ns5_client;
typedef struct ns5_cancel ns5_cancel;

typedef void (*ns5_progress_callback)(void *user, const char *progress_json);
typedef void (*ns5_log_callback)(void *user, const char *log_json);

/* Returns NS5_ABI_VERSION (5). */
uint32_t ns5_abi_version(void);

/* Returns the SDK crate version as a static string; do not free. */
const char *ns5_version(void);

/* Returns the linked libtorrent version, or "unknown" when not linked.
 * The returned string is static and must not be freed. */
const char *ns5_libtorrent_version(void);

/* Frees a string previously returned through an output pointer.
 * Passing NULL is a no-op. Do not free strings returned by ns5_version or
 * ns5_libtorrent_version with this function. */
void ns5_string_free(char *string);

/* Opens a client from config_json (see Config JSON schema above).
 * Returns an opaque handle on success and sets *error_json to NULL.
 * Returns NULL on failure and, when error_json is non-NULL, stores a
 * caller-owned JSON error object in *error_json.
 * The returned handle is owned by the caller and must be released with
 * ns5_client_close when no longer used. */
ns5_client *ns5_client_open(const char *config_json, char **error_json);

/* Closes and releases a client handle. NULL is a no-op. The pointer must not
 * be used again after this call returns. Calls already in flight on other
 * threads remain safe because they retain internal references. */
void ns5_client_close(ns5_client *client);

/* Executes one operation JSON envelope.
 * client: opaque handle; NULL returns NotInitialised (2).
 * op_json: NUL-terminated UTF-8 JSON envelope (required, <= NS5_MAX_JSON_BYTES).
 * progress_cb: optional callback for progress-bearing operations.
 * log_cb: optional callback for synchronous core log events (see Log JSON).
 * user: opaque context passed to callbacks; never retained after return.
 * cancel: optional cancellation handle; NULL means uncancelled.
 * out_json: required output pointer; on return receives a caller-owned JSON
 *   string (success object or error object). Must be freed with
 *   ns5_string_free. If out_json is NULL, returns InvalidArgument (1).
 * Returns 0 on success, or a nonzero core/ABI error code on failure.
 * Every call catches Rust panics at the ABI boundary and reports
 * InternalError (99) rather than unwinding into C. */
int32_t ns5_client_call(ns5_client *client,
                        const char *op_json,
                        ns5_progress_callback progress_cb,
                        ns5_log_callback log_cb,
                        void *user,
                        ns5_cancel *cancel,
                        char **out_json);

/* Creates an independent cancellation handle (not cancelled). Returns NULL
 * on allocation failure. Free with ns5_cancel_free. Handles may be shared
 * across threads for ns5_client_call / ns5_cancel_cancel / is_cancelled. */
ns5_cancel *ns5_cancel_new(void);

/* Requests cancellation through the handle. Safe to call from any thread or
 * from inside a progress callback. NULL is a no-op. */
void ns5_cancel_cancel(ns5_cancel *cancel);

/* Returns 1 if cancellation has been requested or cancel is NULL, otherwise
 * 0. */
int32_t ns5_cancel_is_cancelled(ns5_cancel *cancel);

/* Releases a cancellation handle. NULL is a no-op. The pointer must not be
 * used again after this returns. */
void ns5_cancel_free(ns5_cancel *cancel);

#ifdef __cplusplus
}
#endif

#endif /* NODESTONE5_NS5_H */
