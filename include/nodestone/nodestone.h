/*
 * NodeStone C ABI (ABI version 0, library "nodestone").
 *
 * This header is the binding contract for the C ABI exposed by the
 * nodestone-capi crate. All structured data crosses the boundary as UTF-8
 * JSON strings. No Rust layout is exposed: handles are opaque pointers and
 * only scalar return codes, callbacks and NUL-terminated strings appear here.
 *
 * Threading and callback contract
 * -------------------------------
 * - Handles (nodestone_client, nodestone_cancel) may be used concurrently from multiple
 *   threads as long as one thread does not free a handle while another still
 *   uses it. Ref-counted internal state keeps a call in flight alive even if
 *   nodestone_client_close or nodestone_cancel_free is called from another thread, but
 *   callers must not dereference a freed handle.
 * - Progress callbacks run synchronously on the thread that called
 *   nodestone_client_call, before that call returns. The library retains no
 *   progress callback pointer or user pointer after the call returns, and
 *   never invokes a progress callback after nodestone_client_call has returned.
 * - For operations with progress (see the operation table), a provided
 *   progress callback receives exactly one frame with "terminal": true as
 *   its last frame, including error, cancellation and early-validation
 *   paths. Events after a terminal frame are suppressed. Operations without
 *   progress never invoke the progress callback even when one is supplied.
 * - Callback strings are valid only for the duration of the callback. Copy
 *   any data you need to keep. Callbacks may call nodestone_cancel_cancel or
 *   nodestone_client_close; long-running callbacks block the operation because
 *   callbacks are synchronous.
 * - A client may have one persistent log callback installed with
 *   nodestone_client_set_log_callback. Unlike the per-call log_cb, it is
 *   retained with its user pointer until replaced, cleared with a NULL
 *   callback, or cleared by nodestone_client_close. It receives every core
 *   log event emitted by that client, including events emitted outside any
 *   nodestone_client_call (for example from engine or background threads);
 *   the callback can run on any thread that emits a log event. The callback
 *   is invoked without internal locks held, so it may register, replace or
 *   clear the callback, request cancellation, or close the same client.
 *   Closing from inside a callback is safe: the outer close marks the handle
 *   as closing before shutdown, the final "client shut down" log may
 *   re-enter the callback, and a nested close of the same handle issued from
 *   the callback returns as a no-op instead of freeing it twice. Reentrant calls into the
 *   same client from a callback are allowed but may recurse. Blocking in a
 *   callback blocks log delivery on the emitting thread and may block a
 *   concurrent registration change.
 * - Registering, replacing or clearing the persistent callback waits for
 *   callbacks of the previous registration already in flight on other
 *   threads; callback frames already running on the calling thread (a
 *   reentrant registration from inside a callback) finish on their own, but
 *   no new event is delivered to the old callback once the call returns.
 *   nodestone_client_close returns only after in-flight persistent callbacks
 *   on other threads have returned, and never invokes the persistent callback
 *   again after it returns. The user pointer must stay valid until the
 *   registration is replaced, cleared or the client is closed.
 * - log_cb receives core log events emitted synchronously during the call.
 *   It uses the same thread and user pointer as progress_cb; events are never
 *   delivered to log_cb after nodestone_client_call returns and it is not
 *   retained. When a persistent callback is also registered, each event is
 *   delivered once to log_cb and once to the persistent callback; when log_cb
 *   is NULL, events still go to the persistent callback. Each event is a JSON
 *   object {"level": u8, "level_name": "info"|"warn"|"error"|"debug",
 *   "message": string}. Level 0 is info, 1 warn, 2 error.
 * - A NULL cancel argument means an uncancelled per-call handle. A
 *   pre-cancelled handle makes nodestone_client_call fail with Cancelled (33) before
 *   the core operation runs.
 *
 * Ownership
 * ---------
 * - Strings returned through `char **` outputs (error_json, out_json, and
 *   nodestone_nsfid_for_url's out_nsfid/error_json) and strings owned by
 *   nodestone_cancel_new / nodestone_client_open handles are library allocations.
 *   Free returned strings with nodestone_string_free (NULL is a no-op). Each
 *   returned string must be freed exactly once. Never free with free().
 * - nodestone_version, nodestone_ncp_version, nodestone_libtorrent_version,
 *   nodestone_error_code_name, nodestone_default_compass_url and
 *   nodestone_default_metadata_base_url return static strings that must not be freed.
 * - nodestone_client_call always populates *out_json on return when out_json is
 *   non-NULL, for both success (return 0) and failure (return nonzero).
 * - Input config_json and op_json are borrowed for the duration of the call
 *   only. Input strings must be NUL-terminated valid UTF-8; config_json and
 *   op_json must be nonempty and at most 16 MiB (16777216 bytes, excluding the
 *   NUL terminator). Invalid UTF-8, NULL, empty or oversized inputs are
 *   rejected with InvalidArgument (1). Error messages never contain NUL.
 * - nodestone_client_open returns an opaque handle on success and NULL on failure.
 *   On success *error_json is set to NULL; on failure, when error_json is
 *   non-NULL, it receives a caller-owned error object.
 *
 * Limits and validation
 * ---------------------
 * - Maximum JSON input size: 16 MiB (NODESTONE_MAX_JSON_BYTES).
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
 *   "retryable": bool,
 *   "local_revision": i64    // client revision, or -1 when unavailable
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
 *   "providers": [Provider],             // required, nonempty; unique namespaces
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
 * Options object (all fields optional; omitted fields keep their current
 * value, or the core default when specified in config or set via set_options):
 * {
 *   "enable_dht": true | false,          // default true
 *   "enable_lsd": true | false,          // default false
 *   "fail_fast": true | false,           // default false
 *   "listen_port_start": 6881,           // i32, 0 normalizes to 6881
 *   "listen_port_end": 6891,             // i32, 0 normalizes to 6891
 *   "extra_trackers": ["udp://..."],     // array<string>
 *   "user_agent": "string",
 *   "session_state_path": "/path",
 *   "client_id": "string",
 *   "max_web_seed_connections": 0,       // i32 >= 0, 0 and omitted = default 64
 *   "download_rate_limit": 0,            // i64 0..=2147483647, 0 = unlimited
 *   "enable_peers": true,                // bool, default true
 *   "enable_web_seeds": true,            // bool, default true
 *   "enable_trackers": true,             // bool, default true
 *   "source_filter": "both" | "mirror" | "origin", // default "both"
 *   "stall_timeout_seconds": 0,          // i32, 0 and omitted = default 30; negative disables
 *   "max_parallel_torrents": 0,          // i32, 0 and omitted = default 8; negative = unlimited
 *   "upload_limits": {"rate_limit": 0, "daily_limit": 0}, // i64 >= 0, 0 = unlimited
 *   "upload_policy": {"seed_on_metered": false,
 *                     "upload_while_downloading": true,
 *                     "detect_network_cost": true},
 *     // upload_while_downloading=false hard-blocks piece payload uploads on
 *     // every network type while a torrent download runs; it never throttles
 *     // downloads. Peer wire control and metadata traffic stay available. It
 *     // does not disable explicit seeding after the download ends.
 *   "proxy": {"mode": "auto" | "disabled" | "explicit", // default "auto"
 *             "url": "http://proxy:8080",  // explicit only; http/https/socks5/socks5h
 *             "no_proxy": "localhost,.example.com"}, // explicit only
 *   "tls": {"extra_root_certificates": ["/path/ca.pem"]}, // extra PEM roots
 *   "manifest_ttl_seconds": 60,          // i64
 *   "connect_timeout_seconds": 10,       // i32
 *   "request_timeout_seconds": 60,       // i32
 *   "max_manifest_bytes": 33554432,      // i64
 *   "max_torrent_bytes": 33554432,       // i64
 *   "max_sources_to_try": 4,              // i32
 *   "web_seed_stall_timeout_seconds": 15, // i32
 *   "web_seed_stall_rate_bytes": 1,       // i32
 *   "web_seed_dwell_seconds": 8,          // i32
 *   "web_seed_stall_limit": 24,           // i32
 *   "metadata_verification": "disabled" | "mojang" | "bmclapi" | "auto",
 *                                        // default "auto"
 *   "metadata_base_url": "",              // string, empty = built-in mirrors
 *   "metadata_timeout_seconds": 15,      // i32
 *   "version_metadata_ids": []           // array<string>
 * }
 * The zero-default normalization applies both at create and set_options,
 * including when one of these fields is explicitly set to 0 in a patch.
 * source_filter also accepts the numeric enum values 1/2/3 (both/mirror/
 * origin) and metadata_verification accepts 1/2/3/4 (disabled/mojang/
 * bmclapi/auto).
 * config "options" applies the supplied fields over core defaults.
 * set_options applies supplied fields as a patch over the client's current
 * options, preserving omitted fields; it does not reset omitted fields.
 * options_json reports effective values (e.g. dht/lsd/fail_fast booleans,
 * effective stall/connection/parallel limits, numeric enum constants, and
 * proxy/tls objects).
 * "auto" uses proxy environment variables plus the OS proxy settings (Windows
 * registry / macOS), "disabled" never proxies, and "explicit" uses only "url"
 * (and optional "no_proxy"). Explicit mode requires "url"; other modes reject
 * "url"/"no_proxy". Invalid proxy settings or unreadable/non-PEM extra root
 * certificates fail client open as InvalidArgument.
 * Negative upload_limits values and negative max_web_seed_connections are
 * rejected by this ABI as InvalidArgument (parse). Core open validates the
 * remaining option combinations. download_rate_limit limits libtorrent peer
 * and web-seed traffic for the whole session; direct HTTP downloads are not
 * affected. enable_peers and enable_web_seeds take effect immediately and
 * keep the underlying web-seed candidates so a later re-enable can reuse them.
 * enable_trackers takes effect immediately; disabling suppresses tracker
 * announces and scrapes without disabling peers, web seeds, DHT or LSD.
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
 * InvalidArgument (1) with phase "parse".
 *
 * Operation table
 * ---------------
 * All successful results are JSON objects. Keys are shown as JSON snippets.
 *
 *   refresh_manifest          args {}                     -> {"revision": i64}
 *       Explicitly refreshes every provider manifest. Honors cancel.
 *   list_torrents             args {}                     -> {"torrents": [TorrentListing]}
 *       TorrentListing: {"namespace": string, "torrenthash": string,
 *         "name": string, "delivery_kind": string,
 *         "torrent_url": string|null, "magnet": string|null, "total_size": i64}
 *       "namespace" is the provider that published the torrent, e.g.
 *       "minecraft" or "modloader_fabric". Torrents from every configured
 *       provider are listed in provider order; a torrent carried by more
 *       than one namespace appears once, under the first.
 *   download_files            args {"requests": [FileRequest],
 *                                   "version_metadata_ids": [string] (optional)}
 *                                                            -> {"results": [BatchItem],
 *                                                                "files_verified": i32,
 *                                                                "files_unverifiable": i32}
 *       FileRequest: {"nsfid_or_url": string, "target_path": string|null (optional)}
 *       `version_metadata_ids` are appended to the client option's list for
 *       this call only and deduplicated; omitting it uses only the client
 *       option list.
 *       Progress: scope "file" events then terminal scope "batch".
 *   fetch_files               args {"urls": [string],
 *                                   "version_metadata_ids": [string] (optional)}
 *                                                            -> {"results": [BatchItem],
 *                                                                "files_verified": i32,
 *                                                                "files_unverifiable": i32}
 *       Per-call `version_metadata_ids` have the same append-and-deduplicate
 *       semantics as download_files.
 *       Progress: scope "file"/"batch" like download_files.
 *   get_file                  args {"nsfid_or_url": string,
 *                                   "target_path": string optional} -> {"local_path": string}
 *       Optional arg {"target_path": string} selects the direct-file
 *       destination. Resolves the path without fetching file payload bytes.
 *       Single-file convenience; no progress callback events. Failure is a
 *       top-level error object.
 *   get_files                 args {"inputs": [string]}   -> {"results": [BatchItem],
 *                                                            "files_verified": 0,
 *                                                            "files_unverifiable": 0}
 *       Resolves local paths without fetching file payload bytes (torrent
 *       metadata is obtained to know paths; direct-file paths are computed).
 *       Results are in input order. Per-item failures are BatchItem failures;
 *       cancellation returns a top-level Cancelled error. No progress events.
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
 *   seed_torrent              args {"path": string,
 *                                  "save_path": string optional,
 *                                  "content_path": string optional}
 *                                                            -> {"torrenthash": string}
 *       A new hash requires save_path or content_path. A hash already seeding
 *       in this session is returned immediately without checking either path.
 *   plan_seed                 args {"torrenthash": string} -> {"plan": SeedPlan}
 *       SeedPlan: {"torrenthash": string, "name": string,
 *         "content_path": string, "files": [SeedFilePlan],
 *         "missing": [i32], "size_mismatch": [i32]}
 *       SeedFilePlan: {"file_index": i32, "rel_path": string,
 *         "expected_path": string, "size": i64, "actual_size": i64,
 *         "present": bool}
 *   seed_downloaded           args {"torrenthash": string}
 *       -> {"torrenthash": string}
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
 *   service_seed              args {"torrenthash": string,
 *                                  "run_for_ms": i32 optional} -> {"status": SeedStatus}
 *       run_for_ms defaults to 1000; negative values are treated as 0.
 *       Progress:
 *       scope "seed". Serves for that duration (or until status changes); an
 *       unknown hash returns TorrentUnavailable. Honors cancel and always
 *       emits a terminal frame before returning.
 *   seed_state                args {"torrenthash": string}
 *       -> {"state": "checking"|"downloading"|"seeding"|"finished"|"stalled"|"error"|"unknown"}
 *   pause_seed                args {"torrenthash": string} -> {}
 *   resume_seed               args {"torrenthash": string} -> {}
 *   stop_seed                 args {"torrenthash": string} -> {}
 *   set_upload_limits         args {"rate_limit": i64, "daily_limit": i64} -> {}
 *       Both values must be >= 0; 0 means unlimited.
 *   set_download_rate_limit   args {"rate_limit": i64} -> {}
 *       Applies to libtorrent peer and web-seed traffic; must be within
 *       0..=2147483647; 0 means unlimited.
 *   set_download_threads      args {"threads": i32} -> {}
 *       Sets max_web_seed_connections for subsequent connections; 0 selects
 *       the default 64; negative is rejected. Lowering the value does not
 *       cancel blocks already in flight.
 *   set_peers_enabled         args {"enabled": bool} -> {}
 *       Enables or disables BitTorrent peer transport at runtime.
 *   set_web_seeds_enabled     args {"enabled": bool} -> {}
 *       Enables or disables HTTP web seeds at runtime; candidates are kept
 *       for a later re-enable.
 *   set_trackers_enabled      args {"enabled": bool} -> {}
 *       Enables or disables tracker announces and scrapes at runtime without
 *       changing peer, web-seed, DHT or LSD settings.
 *   upload_policy             args {}                    -> {"upload_policy": UploadPolicy}
 *   set_upload_policy         args UploadPolicy          -> {}
 *       All three UploadPolicy fields are optional booleans with the defaults
 *       shown in the Options object; unknown fields are rejected. Applies the
 *       policy to the active engine immediately. Setting
 *       upload_while_downloading to false hard-blocks piece payload uploads on
 *       every network type while this client has an active torrent download;
 *       the block lifts when the download ends and does not reject seed_*.
 *   network_cost              args {}                    -> {"network_cost": string}
 *       string is "unknown", "unmetered" or "metered".
 *   set_network_cost          args {"network_cost": string} -> {}
 *       Updates the network cost and immediately re-evaluates seeding
 *       admission and upload policy.
 *   add_provider              args Provider                -> {}
 *   provider_count            args {}                    -> {"count": integer}
 *   provider_at               args {"index": integer >= 0} -> {"provider": Provider}
 *   providers                 args {}                    -> {"providers": [Provider]}
 *       Returns a snapshot list in registration order. No progress events.
 *   provider_revision         args {"namespace": string} -> {"revision": i64}
 *   local_revision            args {}                    -> {"revision": i64}
 *   uploaded_today            args {}                    -> {"bytes": i64}
 *   remaining_daily_upload    args {}                    -> {"bytes": i64}
 *   upload_limits             args {}                    -> {"upload_limits": {"rate_limit": i64, "daily_limit": i64}}
 *       Daily upload counts libtorrent torrent upload bytes in UTC and is
 *       persisted across sessions. Reaching daily_limit hard-blocks piece
 *       payload uploads; peer wire control and metadata traffic stay
 *       available so downloads can continue. Those small non-piece bytes can
 *       still appear in upload counters.
 *   cache_size                args {}                    -> {"bytes": u64}
 *   prune                     args {}                    -> {}
 *   diagnostics               args {}                    -> {"diagnostics": Diagnostics}
 *       Diagnostics fields: {"sdk_version", "ncp_version", "libtorrent_version",
 *         "proxy_mode", "tls_extra_root_certificates", "source_filter",
 *         "max_web_seed_connections", "stall_timeout_seconds",
 *         "max_parallel_torrents", "seed_on_metered",
 *         "upload_while_downloading", "detect_network_cost", "cache_dir",
 *         "download_dir", "revision", "manifest_ttl_seconds",
 *         "manifest_generated_by", "manifest_generate_date", "manifest_nsci",
 *         "metadata_verification", "providers": [string],
 *         "torrents": [string], "direct_files": [string], "entries": i64,
 *         "uploaded_today": i64, "rate_limit": i64, "daily_limit": i64,
 *         "network_cost": string, "shut_down": bool}
 *   shutdown                  args {}                    -> {}
 *       Shuts down the client and stops active work (not cancellation).
 *   options_json              args {}                    -> {"options": Options}
 *       Reported effective options are described above.
 *   set_options               args Options patch          -> {}
 *       Applies the supplied fields over current options and updates the
 *       session where supported. Unknown fields are rejected as InvalidArgument.
 *
 * BatchItem (one per requested file, in request order):
 *   success: {"ok": true, "nsfid": string, "local_path": string,
 *             "orig_url": string|null, "torrenthash": string|null}
 *   failure: {"ok": false, "input": string, "nsfid_or_url": string,
 *             "code": i32, "code_name": string, "message": string,
 *             "phase": string}
 * Batch result objects also carry "files_verified" and "files_unverifiable":
 * how many delivered files matched version metadata and how many had no
 * comparable metadata. Both are 0 when metadata verification did not run.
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
 *   "current_nsfid": string | null, // current item's id; null on terminal
 *   "terminal": bool
 * }
 * The last frame is always terminal=true for a progress-bearing call. If the
 * core fails or returns early before emitting a terminal frame, the ABI
 * synthesizes one from the last observed counters with the operation's scope,
 * item_index=null, current_nsfid=null, and terminal=true. If no progress was
 * observed, counters are zero. Non-terminal frames set current_nsfid to the
 * current batch item's NSFID when one can be derived from its URL or input.
 *
 * Log JSON (log_json)
 * -------------------
 * {"level": u8, "level_name": "info"|"warn"|"error"|"debug",
 *  "message": string}
 * Log events are emitted synchronously on the thread executing the call and
 * never after it returns. A log callback that is NULL suppresses log events.
 */

#ifndef NODESTONE_NODESTONE_H
#define NODESTONE_NODESTONE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define NODESTONE_ABI_VERSION 0u
#define NODESTONE_MAX_JSON_BYTES 16777216u

typedef struct nodestone_client nodestone_client;
typedef struct nodestone_cancel nodestone_cancel;

typedef void (*nodestone_progress_callback)(void *user, const char *progress_json);
typedef void (*nodestone_log_callback)(void *user, const char *log_json);

/* Returns NODESTONE_ABI_VERSION (0). */
uint32_t nodestone_abi_version(void);

/* Returns the SDK crate version as a static string; do not free. */
const char *nodestone_version(void);

/* Returns the linked libtorrent version, or "unknown" when not linked.
 * The returned string is static and must not be freed. */
const char *nodestone_libtorrent_version(void);

/* Returns the stable symbolic name for a numeric core error code, or
 * "Unknown" for values not known to this build. Static string; do not free. */
const char *nodestone_error_code_name(int32_t code);

/* Returns the implemented NCP revision (for example "v0.12") as a static
 * NUL-terminated string; do not free. */
const char *nodestone_ncp_version(void);

/* Returns the built-in Compass source URL as a static NUL-terminated string;
 * do not free. */
const char *nodestone_default_compass_url(void);

/* Returns the built-in Mojang metadata base URL as a static NUL-terminated
 * string; do not free. */
const char *nodestone_default_metadata_base_url(void);

/* Computes the NSFID ("url:" + Base64 of the normalized HTTP(S) URL) for
 * orig_url. Leading/trailing whitespace is ignored.
 * On success writes a caller-owned string to *out_nsfid (free with
 * nodestone_string_free), sets *error_json to NULL when non-NULL, and returns 0.
 * On failure sets *out_nsfid to NULL, writes a caller-owned JSON error object
 * to *error_json when non-NULL, and returns the error code (InvalidArgument
 * for NULL/invalid/empty/unsupported URL input, InternalError on panic).
 * out_nsfid must be a valid non-NULL pointer; error_json may be NULL. */
int32_t nodestone_nsfid_for_url(const char *orig_url,
                          char **out_nsfid,
                          char **error_json);

/* Frees a string previously returned through an output pointer.
 * Passing NULL is a no-op. Do not free static strings returned by nodestone_version,
 * nodestone_ncp_version, nodestone_libtorrent_version, nodestone_default_compass_url or
 * nodestone_default_metadata_base_url with this function. */
void nodestone_string_free(char *string);

/* Opens a client from config_json (see Config JSON schema above).
 * Returns an opaque handle on success and sets *error_json to NULL.
 * Returns NULL on failure and, when error_json is non-NULL, stores a
 * caller-owned JSON error object in *error_json.
 * The returned handle is owned by the caller and must be released with
 * nodestone_client_close when no longer used. */
nodestone_client *nodestone_client_open(const char *config_json, char **error_json);

/* Closes and releases a client handle. NULL is a no-op. The pointer must not
 * be used again after the outer close returns. Calls already in flight on
 * other threads remain safe because they retain internal references. A
 * persistent log callback is cleared: callbacks already running on other
 * threads are awaited before this returns, and no callback is invoked
 * afterwards. Closing from inside a persistent callback is allowed; the
 * final "client shut down" log emitted during shutdown may re-enter that
 * callback, and a nested close of the same handle issued from the callback
 * returns without freeing it a second time. Callers must serialize close from
 * multiple threads; only a reentrant close from the callback thread is
 * supported. */
void nodestone_client_close(nodestone_client *client);

/* Installs, replaces or clears the persistent log callback of client.
 * callback: NULL clears the registration; otherwise the callback and user are
 *   retained until replaced, cleared, or nodestone_client_close returns.
 * user: opaque context passed to every invocation of callback while
 *   registered; must remain valid until replaced, cleared or closed.
 * The callback receives every core log event of this client, including
 * events emitted outside nodestone_client_call (for example from engine or
 * background threads). It may be invoked on any thread that emits a log
 * event, not necessarily the registering thread or the operation's thread.
 * Each event is one NUL-terminated UTF-8 JSON string with the same shape as
 * the per-call log_cb event; the string is valid only during the callback.
 * Registering, replacing or clearing waits for callbacks of the previous
 * registration already in flight on other threads; frames already running on
 * the calling thread (a reentrant change from inside a callback) are not
 * waited for, but no new event goes to the old callback after this returns.
 * The callback runs without internal locks held, so it may call this
 * function, nodestone_cancel_cancel or nodestone_client_close on the same
 * client; reentrant operations on the same client may recurse. A close
 * issued from the callback marks the handle as closing before shutdown, and
 * a nested close triggered by the shutdown log returns as a no-op. Passing
 * a NULL client is a no-op. */
void nodestone_client_set_log_callback(nodestone_client *client,
                        nodestone_log_callback callback,
                        void *user);

/* Executes one operation JSON envelope.
 * client: opaque handle; NULL returns NotInitialised (2).
 * op_json: NUL-terminated UTF-8 JSON envelope (required, <= NODESTONE_MAX_JSON_BYTES).
 * progress_cb: optional callback for progress-bearing operations.
 * log_cb: optional per-call callback for synchronous core log events (see
 *   Log JSON); events are also delivered to the persistent callback when one
 *   is registered, once per callback, and log_cb is never retained.
 * user: opaque context passed to callbacks; never retained after return for
 *   progress_cb and log_cb (the persistent callback uses its own user pointer).
 * cancel: optional cancellation handle; NULL means uncancelled.
 * out_json: required output pointer; on return receives a caller-owned JSON
 *   string (success object or error object). Must be freed with
 *   nodestone_string_free. If out_json is NULL, returns InvalidArgument (1).
 * Returns 0 on success, or a nonzero core/ABI error code on failure.
 * Every call catches Rust panics at the ABI boundary and reports
 * InternalError (99) rather than unwinding into C. */
int32_t nodestone_client_call(nodestone_client *client,
                        const char *op_json,
                        nodestone_progress_callback progress_cb,
                        nodestone_log_callback log_cb,
                        void *user,
                        nodestone_cancel *cancel,
                        char **out_json);

/* Creates an independent cancellation handle (not cancelled). Returns NULL
 * on allocation failure. Free with nodestone_cancel_free. Handles may be shared
 * across threads for nodestone_client_call / nodestone_cancel_cancel / is_cancelled. */
nodestone_cancel *nodestone_cancel_new(void);

/* Requests cancellation through the handle. Safe to call from any thread or
 * from inside a progress callback. NULL is a no-op. */
void nodestone_cancel_cancel(nodestone_cancel *cancel);

/* Returns 1 if cancellation has been requested or cancel is NULL, otherwise
 * 0. */
int32_t nodestone_cancel_is_cancelled(nodestone_cancel *cancel);

/* Releases a cancellation handle. NULL is a no-op. The pointer must not be
 * used again after this returns. */
void nodestone_cancel_free(nodestone_cancel *cancel);

/* Asynchronous jobs. Jobs run one operation on a background thread with the
 * same semantics as nodestone_client_call; the caller polls or waits for the
 * result. */
typedef struct nodestone_job nodestone_job;

#define NODESTONE_JOB_WAIT_TIMEOUT (-1)

/* Submits one operation JSON envelope for asynchronous execution and returns
 * a job handle immediately, or NULL on invalid input/allocation failure (with
 * *error_json populated when error_json is non-NULL). progress_cb, log_cb and
 * user are retained until the job finishes and must stay valid until
 * nodestone_job_free returns. cancel is cloned at submission and may be freed
 * or cancelled by the caller; nodestone_job_cancel also cancels the job. */
nodestone_job *nodestone_job_submit(nodestone_client *client,
                                    const char *op_json,
                                    nodestone_progress_callback progress_cb,
                                    nodestone_log_callback log_cb,
                                    void *user,
                                    nodestone_cancel *cancel,
                                    nodestone_job **out_job,
                                    char **error_json);

/* Waits up to timeout_ms milliseconds: 0 polls without waiting and
 * UINT32_MAX waits indefinitely. Returns NODESTONE_JOB_WAIT_TIMEOUT (-1) while
 * still running, otherwise the operation result code (0 success, nonzero core
 * error) and writes a caller-owned result/error JSON to *out_json when
 * out_json is non-NULL. May be called repeatedly; does not free the job. */
int32_t nodestone_job_wait(nodestone_job *job,
                           uint32_t timeout_ms,
                           char **out_json);

/* Requests cancellation of the job. NULL is a no-op. */
void nodestone_job_cancel(nodestone_job *job);

/* Returns 1 when the job has finished, 0 while running or for NULL. */
int32_t nodestone_job_is_done(nodestone_job *job);

/* Releases a job handle. If still running, requests cancellation and blocks
 * until the worker thread has finished; no callback runs after it returns.
 * NULL is a no-op; do not call from the job's own callback/thread. */
void nodestone_job_free(nodestone_job *job);

#ifdef __cplusplus
}
#endif

#endif /* NODESTONE_NODESTONE_H */
