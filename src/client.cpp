/*
 * Nodestone Client SDK — the client itself.
 *
 * This file implements the state machine described by the protocol's
 * "client recommended implementation" document:
 *
 *   * manifest fetch with the four verification checks and source failover,
 *     performed independently for every registered provider,
 *   * NCP v0.11 entry-index (`nsci`) resolution, digest-verified and cached,
 *   * NSFID computation and the three-step cache-miss recovery,
 *   * torrent acquisition for all three delivery shapes, plus whole-file
 *     `direct_file` payloads,
 *   * `file tree` expansion committed in the same transaction as
 *     `torrents_state.is_expanded = 1`,
 *   * batched downloads grouped by torrent so each torrent's file priorities
 *     are set exactly once.
 *
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include "nlohmann/json.hpp"

#include <algorithm>
#include <array>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <deque>
#include <filesystem>
#include <fstream>
#include <limits>
#include <mutex>
#include <optional>
#include <set>
#include <thread>

namespace nodestone {

using namespace nodestone::detail;

namespace {

/**
 * The path a manifest lives at below its source:
 * `<base>/<NCP path version>/<namespace>/latest.json`.
 *
 * The version segment comes from `NODESTONE_NCP_PATH_VERSION` rather than being
 * spelled out, because it tracks the protocol revision that `filetype` names:
 * an SDK that fetches one generation's path and accepts another generation's
 * document would be a subtle way of accepting a downgrade. It is deliberately
 * not `NODESTONE_NCP_VERSION`: the path has always dropped the dot (`/v010/`),
 * so an SDK that asked for `/v0.11/` would get a 404 from every server.
 */
std::string manifest_url(std::string const& base, std::string const& namespace_id)
{
    std::string url = base;
    while (!url.empty() && url.back() == '/') url.pop_back();
    url += "/";
    url += NODESTONE_NCP_PATH_VERSION;
    url += "/";
    url += namespace_id;
    url += "/latest.json";
    return url;
}

/** The final URL path element of a URL, used to name raw-file downloads. */
std::string url_file_name(std::string const& url)
{
    std::string path = url;
    auto const cut = path.find_first_of("?#");
    if (cut != std::string::npos) path.erase(cut);
    auto const slash = path.find_last_of('/');
    if (slash != std::string::npos) path.erase(0, slash + 1);
    if (path.empty()) return std::string("download.bin");
    // The provider chose this segment, not the caller: `.../con` or `.../a:b`
    // is a fine URL and an impossible file name on Windows, and a direct file
    // has no other name to fall back to.
    return make_portable_segment(path);
}

/**
 * The `source_filter` knob in words, for diagnostics().
 *
 * `0` is a meaningful setting here (origin and mirrors), not "unset", so the
 * switch has to name it rather than print a bare number the reader has to look
 * up in the header.
 */
char const* source_filter_name(ClientOptions::SourceFilter filter)
{
    switch (filter)
    {
    case ClientOptions::SourceFilter::Both: return "origin and mirrors";
    case ClientOptions::SourceFilter::MirrorOnly: return "mirrors only";
    case ClientOptions::SourceFilter::OriginOnly: return "origin only";
    }
    return "unknown";
}

/**
 * Whether a declared `filetype` is one this SDK can read.
 *
 * `parse_manifest()` has already refused anything it does not understand; this
 * gate exists so a document that verifies but describes a protocol generation
 * this build cannot apply is refused with a message naming what was expected,
 * instead of being half-applied. The bare `nscl` is accepted because every
 * pre-v0.11 publisher still writes it, and the two documents are structurally
 * distinguishable (`Manifest::v011`).
 */
bool is_supported_filetype(std::string const& filetype)
{
    return filetype == NODESTONE_NCP_FILETYPE || filetype == NODESTONE_NCP_FILETYPE_LEGACY;
}

/** True when `text` is exactly 64 lowercase hex characters. */
bool is_hex64(std::string const& text)
{
    if (text.size() != 64) return false;
    for (char const c : text)
    {
        bool const digit = c >= '0' && c <= '9';
        bool const lower = c >= 'a' && c <= 'f';
        if (!digit && !lower) return false;
    }
    return true;
}

/**
 * The 64-hex digest out of a v0.11 `nsci` reference, which the protocol spells
 * `sha256:<hex>`.
 *
 * The parser validates the shape too, but this digest is what the lookup and
 * the on-disk cache are keyed on, so it is re-checked here rather than trusted:
 * a malformed pointer has to fail the refresh, not quietly index nothing.
 */
std::string nsci_digest(std::string const& reference)
{
    std::string const prefix = "sha256:";
    if (!starts_with(reference, prefix))
        throw Error(ErrorCode::ManifestRejected,
                    "the manifest's entry index is not a 'sha256:' reference: " + reference);

    std::string const digest = ascii_lower(trim(reference.substr(prefix.size())));
    if (!is_hex64(digest))
        throw Error(ErrorCode::ManifestRejected,
                    "the manifest's entry index is not a 64-hex SHA-256: " + reference);
    return digest;
}

/**
 * Lowercase-hex SHA-256 of a file, or "" when it cannot be read.
 *
 * Streamed in 64 KiB blocks: a direct file may be an entire version jar, so
 * reading it into memory just to hash it would defeat the point of keeping it
 * on disk in the first place.
 */
std::string file_sha256(std::string const& path)
{
    std::ifstream in(native(to_path(path)), std::ios::binary);
    if (!in) return {};

    Sha256Stream hasher;
    std::array<char, 64 * 1024> buffer{};
    while (in)
    {
        in.read(buffer.data(), static_cast<std::streamsize>(buffer.size()));
        std::streamsize const got = in.gcount();
        if (got > 0) hasher.update(buffer.data(), static_cast<std::size_t>(got));
    }
    if (in.bad()) return {};
    return to_hex(hasher.final());
}

/**
 * Whether an HTTP status means "this link is gone or no longer authorized".
 *
 * A direct file's URL may carry a query-string signature, so a launcher that
 * wakes up after a long sleep gets a clean 401/403 rather than a broken
 * transfer. Those statuses — plus 404/410 for a mirror that dropped the payload
 * — are exactly the ones a fresh `latest.json` can fix.
 */
bool is_expired_link_status(long status)
{
    return status == 401 || status == 403 || status == 404 || status == 410;
}

/** A cached integer meta value, or `fallback` when absent or malformed. */
long long meta_number(std::optional<std::string> const& value, long long fallback)
{
    if (!value) return fallback;
    try
    {
        return std::stoll(*value);
    }
    catch (std::exception const&)
    {
        return fallback;
    }
}

} // anonymous namespace

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

Provider Provider::minecraft()
{
    Provider provider;
    provider.namespace_id = "minecraft";
    provider.urls = {defaults::kCompassSourceUrl};
    provider.minisign_keys = {"RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"};
    return provider;
}

// ---------------------------------------------------------------------------
// Impl
// ---------------------------------------------------------------------------

/**
 * What `Impl::obtain()` produced for one Target Hash: either a fully expanded
 * torrent, or the path of a single whole file that was delivered inline,
 * downloaded, or already present on disk.
 */
struct Obtained {
    bool direct_file = false;
    std::string local_path;
    TorrentInspection inspection;
    bool from_cache = false;
    std::string delivery_kind;
};

/**
 * The thing the caller asked for, together with whatever the index knew about
 * it.
 *
 * `rel_path` and `orig_url` come from `nsci_cache` and may both be empty:
 * `getTorrent()` is called with a bare Target Hash, so there is nothing to
 * describe it with, and a direct file then has to be named from its URL.
 */
struct Target {
    std::string hash;
    std::string nsfid;
    std::string rel_path;
    std::string orig_url;
};

/**
 * One provider's live state.
 *
 * `revision` is deliberately kept next to, rather than only inside, `manifest`:
 * it is the anti-rollback floor and must survive on its own, because a cached
 * body can be missing (an interrupted write, an SDK upgrade) while the revision
 * that body asserted is still the newest thing this client may accept.
 */
struct ProviderState {
    Provider provider;
    Manifest manifest;
    bool has_manifest = false;
    long long revision = -1;
    std::int64_t fetched_at = 0;
    std::string last_error;
    /** Why the last refresh of this provider failed; Ok when it never did. */
    ErrorCode last_error_code = ErrorCode::Ok;
};

/**
 * Runs the caller's callbacks on a thread of the SDK's own.
 *
 * Two things go wrong when the sink is called from whichever thread produced
 * the event. A slow sink — a launcher that repaints synchronously, or a .NET
 * delegate that blocks on the UI thread — stalls the engine's poller, so the
 * torrent loses time it cannot get back (the web-seed demotion timers keep
 * running while nothing is serviced). And a sink that calls back into the
 * client re-enters whatever lock the caller happened to hold.
 *
 * One thread per client, started on the first callback and joined on shutdown.
 * Delivery stays ordered, `flush()` makes a public call's callbacks observable
 * before it returns, and progress is coalesced by the caller so a fast download
 * cannot queue more of it than the sink can consume.
 */
class CallbackDispatcher {
public:
    using Task = std::function<void()>;

    CallbackDispatcher() = default;
    CallbackDispatcher(CallbackDispatcher const&) = delete;
    CallbackDispatcher& operator=(CallbackDispatcher const&) = delete;

    ~CallbackDispatcher() { stop(); }

    void post(Task task)
    {
        {
            std::lock_guard<std::mutex> guard(mutex_);
            if (stopped_) return;
            // The first callback creates the thread; nothing is spent on a
            // client that never registers one.
            if (!thread_.joinable()) thread_ = std::thread([this] { run(); });
            if (std::this_thread::get_id() != thread_.get_id())
            {
                if (queue_.size() >= kMaxQueued) { ++dropped_; return; }
                queue_.push_back(std::move(task));
                wake_.notify_one();
                return;
            }
        }
        // Called by the dispatcher itself — a sink that re-enters the client.
        // Running inline keeps the order and stops `flush()` waiting on itself.
        run_inline(std::move(task));
    }

    /** Waits until every queued task has been delivered. */
    void flush()
    {
        std::unique_lock<std::mutex> lock(mutex_);
        if (!thread_.joinable() || stopped_) return;
        if (std::this_thread::get_id() == thread_.get_id()) return;
        idle_.wait(lock, [this] { return queue_.empty() && !busy_; });
    }

    void stop()
    {
        std::thread worker;
        {
            std::lock_guard<std::mutex> guard(mutex_);
            stopped_ = true;
            if (!thread_.joinable()) return;
            stopping_ = true;
            if (thread_.get_id() == std::this_thread::get_id())
            {
                // Called from a callback on the dispatcher itself: let this
                // task finish and the loop exit, but keep `thread_` so a later
                // stop() (or the destructor) on another thread can join it.
                wake_.notify_all();
                return;
            }
            worker = std::move(thread_);
        }
        wake_.notify_all();
        worker.join();
        std::lock_guard<std::mutex> guard(mutex_);
        queue_.clear();
    }

    /** True while running on the callback dispatcher's own thread. */
    bool on_thread() const
    {
        std::lock_guard<std::mutex> guard(mutex_);
        return dispatcher_id_ != std::thread::id() &&
               dispatcher_id_ == std::this_thread::get_id();
    }

    /** How many callbacks were dropped because the queue was full. */
    std::size_t dropped() const
    {
        std::lock_guard<std::mutex> guard(mutex_);
        return dropped_;
    }

private:
    /**
     * Deep enough for a burst of log lines, bounded so a sink that never
     * returns cannot turn into unbounded memory. Progress does not compete for
     * these slots: the caller coalesces it before posting.
     */
    static constexpr std::size_t kMaxQueued = 4096;

    void run()
    {
        {
            std::lock_guard<std::mutex> guard(mutex_);
            dispatcher_id_ = std::this_thread::get_id();
        }
        for (;;)
        {
            Task task;
            {
                std::unique_lock<std::mutex> lock(mutex_);
                wake_.wait(lock, [this] { return stopping_ || !queue_.empty(); });
                if (stopping_) return;
                if (queue_.empty())
                {
                    continue;
                }
                task = std::move(queue_.front());
                queue_.pop_front();
                busy_ = true;
            }
            run_inline(std::move(task));
            std::lock_guard<std::mutex> guard(mutex_);
            busy_ = false;
            if (queue_.empty()) idle_.notify_all();
        }
    }

    static void run_inline(Task task)
    {
        try
        {
            task();
        }
        catch (...)
        {
            // A throwing callback must not take the dispatcher down.
        }
    }

    mutable std::mutex mutex_;
    std::condition_variable wake_;
    std::condition_variable idle_;
    std::deque<Task> queue_;
    std::thread thread_;
    std::thread::id dispatcher_id_;
    std::size_t dropped_ = 0;
    bool stopping_ = false;
    bool busy_ = false;
    bool stopped_ = false;
};

struct Client::Impl {
    /** Per-provider state, in resolution order. */
    std::vector<ProviderState> providers;

    ClientOptions options;
    /**
     * Set before shutdown waits for `mutex`. Blocking loops hold `mutex` for
     * their whole call, so they cannot observe `shut_down` (which needs that
     * lock); this atomic flag is what makes them return and release it.
     */
    std::atomic<bool> shutting_down{false};
    /** Completion gate for concurrent or re-entrant shutdown callers. */
    std::atomic<bool> shutdown_done{false};
    std::mutex shutdown_mutex;
    std::condition_variable shutdown_cv;
    std::string store_root;
    std::string download_dir;

    std::unique_ptr<Store> store;
    std::unique_ptr<TorrentEngine> engine;
    HttpClient http;

    LogCallback log;
    /**
     * Guards `log` alone.
     *
     * The log sink is replaced from whichever thread the launcher uses to switch
     * panels while downloads run, so the `std::function` must never be read and
     * assigned at the same time: `std::function`'s small-object buffer is not
     * atomic, and a concurrent assignment is a rare access violation.
     */
    mutable std::mutex log_mutex;

    /**
     * Runs the launcher's callbacks, one thread per client.
     *
     * Mutable because `emit()` is const: reporting a line is not a state change
     * of ours, and const methods are exactly where the engine thread reports
     * from.
     */
    mutable CallbackDispatcher callbacks;

    /**
     * The newest progress value not yet handed to the caller.
     *
     * Progress is produced faster than a launcher repaints, so the queue keeps
     * one slot rather than one entry per tick: a report replaces the pending
     * value, and a task is posted only when none is in flight. Without this, a
     * sink slower than the poller would turn a download into an ever-growing
     * backlog of stale percentages.
     */
    std::mutex progress_mutex;
    std::optional<Progress> pending_progress;
    ProgressCallback pending_progress_sink;
    bool progress_task_posted = false;

    /**
     * Recursive because `refreshManifest()` is called from inside the cache-miss
     * recovery, which already holds the lock, and because a progress callback
     * may legitimately call back into the client.
     *
     * The lock serialises *calls*: two threads that both call `downloadFiles()`
     * take turns. It does not serialise the torrents inside one call — those
     * run concurrently on the single poller that call owns — so one worker
     * thread per Client is still the intended shape.
     */
    std::recursive_mutex mutex;

    /**
     * Unix time of the last refresh attempt, successful or not.
     *
     * Attempts are throttled to one per wall-clock second so that a burst of
     * lookups inside a single API call cannot stampede the sources when the
     * TTL says every entry is stale (`manifest_ttl_seconds == 0`). The gate is
     * deliberately not the retry cooldown: a same-second repeat of a *success*
     * is just as pointless as a same-second repeat of a failure.
     */
    std::int64_t last_attempt_at = 0;
    /**
     * Why the last refresh pass failed; Ok when the last one refreshed at
     * least one provider.
     *
     * Kept next to `refresh_retry_after` because a caller that only sees
     * `NotFound` needs to know whether the miss was answered from a manifest
     * that was actually current or from one that could not be refreshed.
     */
    ErrorCode last_error_code = ErrorCode::Ok;
    std::string last_error_message;
    /**
     * Unix time before which a cache miss must not try the network again.
     *
     * The per-provider cooldown above only covers sources that answered. A
     * source that timed out has no `fetched_at` to cool down from, so a batch
     * resolving hundreds of unknown URLs would otherwise pay a connect timeout
     * for every one of them.
     */
    std::int64_t refresh_retry_after = 0;
    /** Torrent hashes currently added to the engine. */
    std::set<std::string> added;

    bool shut_down = false;

    bool stop_requested(CancellationToken const& cancel) const noexcept
    {
        return shutting_down.load(std::memory_order_acquire) || cancel.cancelled();
    }

    void emit(int level, std::string const& message) const
    {
        // Copied under the lock, then handed to the dispatcher: the sink
        // belongs to the launcher, so it is neither read while another thread
        // replaces it nor called while we hold anything of ours.
        LogCallback sink;
        {
            std::lock_guard<std::mutex> guard(log_mutex);
            sink = log;
        }
        if (!sink) return;
        callbacks.post([sink = std::move(sink), level, message] {
            try
            {
                sink(level, message);
            }
            catch (...)
            {
                // A throwing log sink must not break the SDK.
            }
        });
    }

    /** Coalesces one progress tick and posts it if nothing is in flight. */
    void report_progress(Progress value, ProgressCallback const& sink)
    {
        {
            std::lock_guard<std::mutex> guard(progress_mutex);
            pending_progress = std::move(value);
            pending_progress_sink = sink;
            if (progress_task_posted) return;
            progress_task_posted = true;
        }
        callbacks.post([this] { deliver_progress(); });
    }

    void deliver_progress()
    {
        Progress value;
        ProgressCallback sink;
        {
            std::lock_guard<std::mutex> guard(progress_mutex);
            if (!pending_progress)
            {
                progress_task_posted = false;
                return;
            }
            value = std::move(*pending_progress);
            pending_progress.reset();
            sink = pending_progress_sink;
            progress_task_posted = false;
        }
        if (!sink) return;
        try
        {
            sink(value);
        }
        catch (...)
        {
            // Same rule as the log sink: the caller's callback is not our
            // failure path.
        }
    }

    /** Waits until every queued callback has been delivered. */
    void flush_callbacks() const { callbacks.flush(); }

    void require_running() const
    {
        if (shut_down || shutting_down.load(std::memory_order_acquire))
            throw Error(ErrorCode::NotInitialised, "the client has been shut down");
    }

    // -- resolution helpers ------------------------------------------------

    static std::string nsfid_of(std::string const& orig_url)
    {
        std::string const normalized = normalize_url(trim(orig_url));
        if (normalized.empty())
            throw Error(ErrorCode::InvalidArgument, "empty URL");
        UrlParts parts;
        if (!split_url(normalized, parts))
            throw Error(ErrorCode::InvalidArgument,
                        "not an absolute URL, cannot compute an NSFID: " + orig_url);
        return "url:" + base64_encode(normalized);
    }

    static std::string orig_url_of(std::string const& nsfid)
    {
        if (!starts_with(nsfid, "url:")) return {};
        std::string decoded;
        if (!base64_decode(std::string_view(nsfid).substr(4), decoded)) return {};
        return decoded;
    }

    /** Accepts either an NSFID or an origin URL, as launchers pass both. */
    static std::string nsfid_from_input(std::string const& input)
    {
        if (starts_with(input, "url:") || starts_with(input, "sha256:")) return input;
        return nsfid_of(input);
    }

    /** True when at least one provider has a manifest in memory. */
    bool has_manifest() const
    {
        for (ProviderState const& state : providers)
            if (state.has_manifest) return true;
        return false;
    }

    /** The highest revision any loaded provider asserts, or 0 when none is. */
    long long highest_revision() const
    {
        long long revision = 0;
        for (ProviderState const& state : providers)
            if (state.has_manifest && state.revision > revision) revision = state.revision;
        return revision;
    }

    /** True when some loaded provider publishes `hash`, as a torrent or a file. */
    bool publishes_target(std::string const& hash) const
    {
        for (ProviderState const& state : providers)
        {
            if (!state.has_manifest) continue;
            if (state.manifest.torrents.find(hash) != state.manifest.torrents.end()) return true;
            if (state.manifest.direct_files.find(hash) != state.manifest.direct_files.end())
                return true;
        }
        return false;
    }

    // -- manifest ----------------------------------------------------------

    void load_cached_manifest(ProviderState& state);
    void load_cached_manifests();
    void persist_provider(ProviderState const& state, std::string const& body);

    /**
     * Resolves the v0.11 entry index a manifest points at, leaving the resulting
     * NSFID mapping in `manifest.raw_kv`.
     *
     * `allow_network` is false while restoring cached state, so a cold start
     * never reaches the network just to rebuild a mapping whose document is
     * already on disk; a document that then has to be fetched is reported as
     * SourceUnreachable so the caller can decide whether that is tolerable.
     */
    void install_nsci(Manifest& manifest, bool allow_network);

    /** The union of every loaded provider's manifest, in registration order. */
    Manifest union_manifest() const;

    /**
     * Re-applies the union to the store: unreferenced torrents and rows are
     * dropped, the published NSFID mapping becomes authoritative, and stale
     * direct-file bookkeeping is pruned.
     */
    void apply_store_state();

    /** Every direct-file digest the loaded providers still publish. */
    std::set<std::string> direct_file_keep_set() const;

    /** Refreshes one provider from its own sources; returns its revision.
     *
     * `deadline` bounds the whole pass that owns this call: a provider that
     * could not be refreshed before it is reported as failed instead of
     * spending another connect timeout.
     */
    long long refresh_provider(ProviderState& state, CancellationToken const& cancel,
                               std::chrono::steady_clock::time_point deadline);

    /** What one refresh pass achieved, so a caller can tell "refreshed" from
     * "kept the cached copy". */
    struct RefreshReport {
        long long revision = 0;
        bool refreshed = false;
    };

    /** Refreshes every provider, keeping cached state on failure. */
    RefreshReport refresh_manifests(CancellationToken const& cancel);

    /**
     * Makes the loaded manifests fresh enough to answer a lookup.
     *
     * Returns true when it refreshed, false when it served the cached state.
     * Throws `Cancelled` (the caller's decision) and, when nothing is cached
     * at all, the reason the sources were rejected: a cold client with a dead
     * network has no answer to give, and pretending otherwise would turn a
     * configuration error into a silent `NotFound`.
     */
    bool ensure_manifest_fresh(CancellationToken const& cancel);

    /**
     * The batch-entry variant: reports the failure instead of throwing, so one
     * attempt covers every entry of the batch and the code can be mapped onto
     * each entry that could not be resolved.
     */
    ErrorCode ensure_manifests_for_entries(CancellationToken const& cancel);

    // -- resolution --------------------------------------------------------

    NsciRow resolve(std::string const& nsfid, CancellationToken const& cancel);

    Obtained obtain(Target const& target, std::string const& target_path,
                    CancellationToken const& cancel,
                    std::function<void(std::int64_t, std::int64_t)> const& on_progress = {});
    Obtained obtain_torrent(std::size_t provider_index, Target const& target,
                            CancellationToken const& cancel);
    Obtained obtain_direct(std::size_t provider_index, Target const& target,
                           std::string const& target_path, CancellationToken const& cancel,
                           std::function<void(std::int64_t, std::int64_t)> const& on_progress = {});

    /** The delivery for one whole-file payload, or null when it is gone. */
    Delivery const* direct_delivery(std::size_t provider_index, std::string const& sha);
    /** Where a direct file belongs on disk, most specific source first. */
    std::string direct_target_path(Target const& target, std::string const& explicit_path);
    /** Verifies a written payload against its digest and records its location. */
    Obtained finish_direct(std::string const& sha, std::string const& path,
                           std::string const& kind, std::string const& orig_url);
    void record_direct_file(std::string const& sha, std::string const& path);
    /** The status a URL answers with, or 0 when the request cannot be made. */
    long probe_status(std::string const& url, CancellationToken const& cancel);

    void expand_pending_torrents();
    void delete_dropped(std::vector<std::string> const& hashes);

    // -- extra metadata verification (Mojang / BMCLAPI) --------------------

    /**
     * One parsed version document plus when it was read.
     *
     * Documents are shared rather than copied: a full vanilla library list
     * runs to a few thousand entries and lives for the whole session, and the
     * cache is consulted once per downloaded file.
     */
    struct MetadataSlot {
        std::shared_ptr<VersionMetadata const> meta;
        std::int64_t fetched_at = 0;
    };

    /** Parsed documents, keyed by "<base url>|<version id>". */
    std::map<std::string, MetadataSlot> metadata_cache;
    /** `<base url>` -> (version id -> that version's document URL). */
    std::map<std::string, std::map<std::string, std::string>> metadata_manifest_index;

    struct VerificationCacheEntry {
        std::int64_t size = -1;
        std::int64_t mtime = 0;
        std::string sha1;
    };
    /** Verified SHA-1 files, keyed by their generic path under download_dir. */
    std::map<std::string, VerificationCacheEntry> verification_cache;
    bool verification_cache_loaded = false;
    bool verification_cache_dirty = false;

    void load_verification_cache();
    void flush_verification_cache();

    bool verification_enabled() const
    {
        return options.metadata_verification != MetadataVerification::Disabled;
    }

    /** The bases to try, in order, for the current mode. */
    std::vector<std::string> metadata_bases() const;
    /** `<store root>/metadata`, where fetched documents are cached. */
    std::string metadata_cache_dir() const;
    /**
     * Rewrites an absolute Mojang URL onto `base`, keeping scheme and path.
     *
     * BMCLAPI serves the same tree as piston-data/resources under its own host,
     * so a document fetched from the mirror still names Mojang hosts for the
     * asset index and for every asset object; those follow-up requests have to
     * be pointed back at whichever host actually answered.
     */
    static std::string mirror_url(std::string const& base, std::string const& url);
    /** GETs a metadata URL; returns "" for any non-2xx answer. */
    std::string metadata_get(std::string const& url, CancellationToken const& cancel);
    /** Resolves a version id to its document URL through version_manifest_v2. */
    std::string metadata_version_url(std::string const& base, std::string const& id,
                                     CancellationToken const& cancel);
    /**
     * The metadata for `id`, from memory, from disk, or from the network.
     *
     * Throws Error(SourceUnreachable) when no base answers and nothing is
     * cached; callers that treat verification as an add-on catch that.
     */
    std::shared_ptr<VersionMetadata const> metadata_for(std::string const& id,
                                                        CancellationToken const& cancel);

    enum class Verdict {
        /** Verification is off, or no id was named: nothing was checked. */
        Skipped,
        /** The metadata is loaded but says nothing about this URL. */
        Unknown,
        Match,
        Mismatch,
    };

    struct VerifyOutcome {
        Verdict verdict = Verdict::Skipped;
        std::string expected;
        std::string actual;
        /** The version id whose document answered, for the log line. */
        std::string source;
    };

    /**
     * Checks one file on disk against every named version's metadata.
     *
     * A file that no document mentions is `Unknown`, never a failure: version
     * documents list exactly the files Mojang ships, and an optional mod file
     * the launcher asked for has no SHA-1 there. The first document that does
     * mention the URL decides.
     */
    VerifyOutcome verify_file(std::vector<std::string> const& ids,
                              std::string const& orig_url, std::string const& path,
                              CancellationToken const& cancel);

    std::string default_local_path(NsciRow const& row, std::string const& target_path) const
    {
        std::string path;
        if (!target_path.empty()) {
            // An explicit relative destination belongs to the configured
            // download directory, just like a derived one. Absolute paths are
            // returned verbatim so callers keep their own spelling.
            path = to_path(target_path).is_relative() ? join_path(download_dir, target_path)
                                                      : target_path;
        } else if (row.rel_path.empty()) {
            path = join_path(download_dir, url_file_name(row.orig_url));
        } else {
            // `rel_path` is published by the provider, so it is fenced: a `..`
            // there must not place a download outside the caller's download_dir.
            try {
                path = join_under(download_dir, row.rel_path);
            }
            catch (Error const&) {
                path = join_path(download_dir, url_file_name(row.orig_url));
            }
        }
        // The engine resolves relative wanted-file destinations against its
        // session save path, and the completion checks below use the returned
        // path. Make a relative result absolute once, against the process's
        // working directory, so every layer agrees on the same file.
        if (to_path(path).is_relative()) {
            std::error_code ec;
            std::filesystem::path const absolute =
                std::filesystem::absolute(to_path(path), ec);
            if (!ec) return to_utf8(absolute.lexically_normal());
        }
        return path;
    }
};

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

long long Client::refreshManifest(CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    // An explicit refresh is a statement that the caller wants the network
    // consulted now, so it bypasses both the TTL and the retry cooldown. That
    // is what makes it a usable escape hatch after a failed background refresh.
    d.refresh_retry_after = 0;
    return d.refresh_manifests(cancel).revision;
}

Client::Impl::RefreshReport Client::Impl::refresh_manifests(CancellationToken const& cancel)
{
    bool usable = false;
    bool refreshed = false;
    ErrorCode first_code = ErrorCode::NoUsableSource;
    std::string first_message;
    long long first_revision = -1;
    std::string rollback_message;
    long long rollback_revision = -1;
    ErrorCode last_code = ErrorCode::Ok;
    std::string last_message;

    // One pass has one wall-clock budget. Several providers, each with several
    // sources, would otherwise keep a launcher waiting for every connect
    // timeout in turn -- and a cold start has nothing else to answer with.
    std::chrono::steady_clock::time_point const deadline =
        std::chrono::steady_clock::now() + std::chrono::seconds(kManifestRefreshBudgetSeconds);

    // Recorded up front rather than on success: the same-second gate in
    // `ensure_manifest_fresh()` exists to stop a repeat of a *failed* attempt,
    // which would otherwise pay the timeout twice within one API call.
    last_attempt_at = now_seconds();

    for (std::size_t i = 0; i < providers.size(); ++i)
    {
        ProviderState& state = providers[i];
        if (stop_requested(cancel)) throw Error(ErrorCode::Cancelled, "download cancelled");
        try
        {
            refresh_provider(state, cancel, deadline);
            refreshed = true;
            state.last_error_code = ErrorCode::Ok;
        }
        catch (Error const& error)
        {
            // Cancellation is the caller's answer, not a source outage.
            // Folding it into "kept its cached manifest" would swallow it.
            if (error.code() == ErrorCode::Cancelled) throw;

            state.last_error_code = error.code();
            last_code = error.code();
            last_message = error.what();
            if (i == 0)
            {
                first_code = error.code();
                first_message = error.what();
                first_revision = state.revision;
            }
            if (error.code() == ErrorCode::RevisionRollback && rollback_message.empty())
            {
                rollback_message = error.what();
                rollback_revision = state.revision;
            }
            // Keeping the cached manifest is the whole point of registering a
            // provider: a launcher must still start when a source is down.
            emit(1, "provider '" + state.provider.namespace_id +
                        "' kept its cached manifest: " + error.what());
        }
        if (state.has_manifest) usable = true;
    }

    if (!usable)
    {
        last_error_code = first_code;
        last_error_message = first_message;
        throw Error(first_code,
                    first_message.empty() ? "no manifest source is configured" : first_message,
                    {}, {}, first_revision);
    }

    // A rollback is a refusal, not an outage. Surfacing it even though a cached
    // manifest kept the client usable is what makes a mirror that rewinds the
    // namespace visible instead of silently pinned. Real servers do restart
    // with a lower revision, so it is only fatal when nothing refreshed at all.
    if (!refreshed && !rollback_message.empty())
    {
        last_error_code = ErrorCode::RevisionRollback;
        last_error_message = rollback_message;
        throw Error(ErrorCode::RevisionRollback, rollback_message, {}, {},
                    rollback_revision >= 0 ? rollback_revision : first_revision);
    }

    // A pass where every provider kept its cache is a failure that the caller
    // still has data for; remember why, so diagnostics can explain a stale
    // answer without re-reading the log.
    last_error_code = refreshed ? ErrorCode::Ok : last_code;
    last_error_message = refreshed ? std::string{} : last_message;

    RefreshReport report;
    report.revision = highest_revision();
    report.refreshed = refreshed;
    return report;
}

bool Client::Impl::ensure_manifest_fresh(CancellationToken const& cancel)
{
    std::int64_t const now = now_seconds();

    bool any_stale = false;
    for (ProviderState const& state : providers)
    {
        if (manifest_is_stale(options.manifest_ttl_seconds, state.has_manifest, state.fetched_at,
                              now))
        {
            any_stale = true;
            break;
        }
    }
    // Nothing to do: every provider is inside its TTL. This is the common path,
    // and it must stay free of both a lock-free store read and a network call.
    if (!any_stale) return false;

    // The sources were tried already: either the retry cooldown is running
    // after a failure, or this very wall-clock second saw an attempt. Repeating
    // it would not produce a different answer, and would make one API call pay
    // the timeout twice.
    if (now < refresh_retry_after) return false;
    if (now <= last_attempt_at) return false;

    if (!has_manifest())
    {
        // Cold client: there is no cached answer to serve, so the failure is
        // the result. Letting it escape here is what keeps "the SDK is offline
        // and nothing is cached" distinguishable from "this entry is gone".
        refresh_manifests(cancel);
        return true;
    }

    try
    {
        RefreshReport const report = refresh_manifests(cancel);
        return report.refreshed;
    }
    catch (Error const& error)
    {
        // Cancellation is the caller's decision and a rewound mirror is a
        // refusal worth surfacing: neither is "keep the stale copy". Anything
        // else is an outage, and an outage must not fail a launch that still
        // has a usable mapping.
        if (error.code() == ErrorCode::Cancelled ||
            error.code() == ErrorCode::RevisionRollback)
            throw;

        refresh_retry_after = now_seconds() + manifest_retry_delay(options.manifest_ttl_seconds);
        emit(1, "manifest refresh failed, serving the cached copy: " + std::string(error.what()));
        return false;
    }
}

ErrorCode Client::Impl::ensure_manifests_for_entries(CancellationToken const& cancel)
{
    try
    {
        ensure_manifest_fresh(cancel);
    }
    catch (Error const& error)
    {
        // The batch maps this code onto every entry it could not resolve. A
        // cancellation still ends the batch, and a rollback is reported to the
        // caller as the reason its entries are missing instead of NotFound.
        if (error.code() == ErrorCode::Cancelled) throw;
        emit(1, "manifest refresh before a batch failed: " + std::string(error.what()));
        return error.code();
    }
    return ErrorCode::Ok;
}

long long Client::Impl::refresh_provider(ProviderState& state, CancellationToken const& cancel,
                                         std::chrono::steady_clock::time_point deadline)
{
    Provider const& provider = state.provider;
    long long const local_revision = state.revision;

    int tried = 0;
    std::string last_message;
    ErrorCode last_code = ErrorCode::NoUsableSource;
    bool saw_rollback = false;

    for (std::string const& base : provider.urls)
    {
        if (tried >= options.max_sources_to_try) break;
        // The budget belongs to the pass, not to this provider: once it is
        // spent, the remaining sources are reported as unavailable rather than
        // tried, because the caller is waiting on a lookup that the network is
        // evidently not going to answer.
        if (std::chrono::steady_clock::now() >= deadline)
        {
            emit(1, "manifest refresh budget spent before trying " + base);
            last_message = "manifest refresh budget (" +
                           std::to_string(kManifestRefreshBudgetSeconds) +
                           " s) spent before trying " + base;
            last_code = ErrorCode::SourceUnreachable;
            break;
        }
        ++tried;

        // A cancelled batch must not spend its remaining budget walking the
        // source list, so the token is observed before every fetch.
        if (stop_requested(cancel)) throw Error(ErrorCode::Cancelled, "download cancelled");

        std::string const url = manifest_url(base, provider.namespace_id);
        std::string manifest_body;
        std::string signature_body;

        try
        {
            // The token goes into the fetch as well: a manifest source that
            // accepts the connection and then stalls would otherwise hold the
            // whole refresh past the caller's deadline.
            HttpResponse const response = http.get(url, cancel);
            if (response.status != 200)
            {
                emit(1, "manifest source returned HTTP " +
                             std::to_string(response.status) + ": " + url);
                last_message = "HTTP " + std::to_string(response.status) + " from " + url;
                last_code = ErrorCode::SourceUnreachable;
                continue;
            }
            manifest_body = response.body;

            HttpResponse const signature = http.get(url + ".minisig", cancel);
            if (signature.status != 200)
            {
                emit(1, "manifest signature returned HTTP " +
                             std::to_string(signature.status) + ": " + url + ".minisig");
                last_message = "no signature available from " + url;
                last_code = ErrorCode::SignatureFailure;
                continue;
            }
            signature_body = signature.body;
        }
        catch (Error const& error)
        {
            // A cancelled transfer is the caller's decision; reporting it as an
            // unreachable source would make the batch look like a network
            // outage and hide the cancellation.
            if (error.code() == ErrorCode::Cancelled) throw;
            emit(1, "manifest source unreachable: " + url + " (" + error.what() + ")");
            last_message = error.what();
            last_code = ErrorCode::SourceUnreachable;
            continue;
        }

        // Check 1 starts here: the detached signature is parsed before anything
        // else, because a source whose signature is missing or malformed is
        // void, and the next source is tried instead.
        MinisignSignature signature;
        try
        {
            signature = parse_minisign_signature(signature_body);
        }
        catch (Error const& error)
        {
            emit(1, "malformed signature from " + url + ": " + error.what());
            last_message = error.what();
            last_code = ErrorCode::SignatureFailure;
            continue;
        }

        // The v0.11 verifier is tried first because it is the stricter of the
        // two: Ed25519 only unless the provider allows legacy keys, a trusted
        // comment together with its global signature, and the namespace named
        // inside that comment. A document published before v0.11 is still
        // signed the old way, so the legacy verifier is the fallback — it also
        // requires one of the configured keys, which is the property that
        // actually matters. Either way this happens before a single byte is
        // parsed as a manifest.
        bool verified = false;
        bool key_matched = false;
        std::string detail;
        for (std::string const& key_text : provider.minisign_keys)
        {
            std::string key_id;
            std::string public_key;
            if (!decode_minisign_public_key(key_text, key_id, public_key)) continue;
            // Spec §4.4 requires the signature's keynum to name a preconfigured
            // key. Verifying with a key the signature was not made by cannot
            // succeed, so skipping is not a shortcut — it is the check.
            if (key_id != signature.key_id) continue;
            key_matched = true;
            if (verify_minisign_v011(manifest_body, signature, public_key,
                                     provider.allow_legacy_signatures,
                                     provider.namespace_id, &detail) ||
                verify_minisign(manifest_body, signature, public_key))
            {
                verified = true;
                break;
            }
        }
        if (!verified)
        {
            // A trusted comment that does not name the namespace is the failure
            // a publisher can actually act on — and the one key rotation
            // usually gets wrong — so it is reported ahead of the blanket
            // "did not verify", which is all a caller can do with the rest.
            if (signature.trusted_comment.find(provider.namespace_id) == std::string::npos)
            {
                emit(2, "trusted comment does not name namespace '" +
                              provider.namespace_id + "': " + url);
                last_message = "trusted comment does not mention namespace '" +
                               provider.namespace_id + "'";
                last_code = ErrorCode::ManifestRejected;
                continue;
            }
            if (!key_matched)
            {
                emit(2, "no configured public key matches the signature keynum: " + url);
                last_message = "no configured key matches the signature keynum for " + url;
                last_code = ErrorCode::SignatureFailure;
                continue;
            }
            emit(2, "manifest signature did not verify: " + url);
            last_message = "signature verification failed for " + url;
            if (!detail.empty()) last_message += ": " + detail;
            last_code = ErrorCode::SignatureFailure;
            continue;
        }

        // Only now are these bytes treated as a document at all.
        Manifest manifest;
        try
        {
            manifest = parse_manifest(manifest_body);
        }
        catch (Error const& error)
        {
            emit(2, "signed document from " + url + " is not a manifest: " + error.what());
            last_message = error.what();
            last_code = ErrorCode::ManifestRejected;
            continue;
        }
        manifest.source_url = url;

        // Spec §4.4 also binds the signature to the namespace. The v0.11
        // verifier enforces it; repeating it here keeps the guarantee for a
        // document that only passed the legacy verifier.
        if (signature.trusted_comment.find(provider.namespace_id) == std::string::npos)
        {
            emit(2, "trusted comment does not name namespace '" + provider.namespace_id +
                          "': " + url);
            last_message = "trusted comment does not mention namespace '" +
                           provider.namespace_id + "'";
            last_code = ErrorCode::ManifestRejected;
            continue;
        }

        // Checks 2 and 3.
        if (!is_supported_filetype(manifest.filetype))
        {
            emit(2, "unexpected filetype '" + manifest.filetype + "' from " + url);
            last_message = "filetype is '" + manifest.filetype + "', expected '" +
                           NODESTONE_NCP_FILETYPE "' or '" NODESTONE_NCP_FILETYPE_LEGACY "'";
            last_code = ErrorCode::ManifestRejected;
            continue;
        }
        if (manifest.namespace_id != provider.namespace_id)
        {
            emit(2, "namespace mismatch ('" + manifest.namespace_id + "' != '" +
                          provider.namespace_id + "') from " + url);
            last_message = "namespace is '" + manifest.namespace_id + "', expected '" +
                           provider.namespace_id + "'";
            last_code = ErrorCode::ManifestRejected;
            continue;
        }

        // Check 4: anti-rollback. A stale mirror must never erase newer state.
        if (local_revision >= 0 && manifest.revision < local_revision)
        {
            emit(2, "revision rollback refused: source has " +
                          std::to_string(manifest.revision) + ", cache has " +
                          std::to_string(local_revision));
            last_message = "revision rollback refused: source revision " +
                           std::to_string(manifest.revision) +
                           " is older than the cached revision " +
                           std::to_string(local_revision);
            last_code = ErrorCode::RevisionRollback;
            saw_rollback = true;
            continue;
        }

        // A v0.11 manifest carries the mapping out of line, in a document this
        // one only points at. Resolving it here means a manifest never becomes
        // current without the mapping that makes it usable.
        try
        {
            install_nsci(manifest, /*allow_network=*/true);
        }
        catch (Error const& error)
        {
            if (error.code() == ErrorCode::Cancelled) throw;
            emit(2, "entry index refused for " + url + ": " + error.what());
            last_message = error.what();
            last_code = error.code();
            continue;
        }

        // Verified. Commit it, then expire dead hashes and write the mapping.
        state.manifest = std::move(manifest);
        state.has_manifest = true;
        state.revision = state.manifest.revision;
        state.fetched_at = now_seconds();
        state.last_error.clear();
        state.last_error_code = ErrorCode::Ok;

        // Caching is best-effort: a read-only cache directory must not turn a
        // verified manifest into a failed launch.
        try
        {
            persist_provider(state, manifest_body);
        }
        catch (Error const& error)
        {
            emit(1, "cannot cache the manifest for '" + provider.namespace_id + "': " +
                          error.what());
        }

        apply_store_state();

        emit(0, "manifest revision " + std::to_string(state.revision) + " loaded from " + url +
                      " for namespace '" + provider.namespace_id + "' (" +
                      std::to_string(state.manifest.torrents.size()) + " torrents, " +
                      std::to_string(state.manifest.direct_files.size()) + " direct files, " +
                      std::to_string(state.manifest.raw_kv.size()) + " entries)");
        return state.revision;
    }

    state.last_error = last_message.empty() ? "no manifest source is configured" : last_message;
    emit(1, "provider '" + provider.namespace_id + "' is unusable: " + state.last_error);
    if (saw_rollback || last_code == ErrorCode::RevisionRollback)
        throw Error(ErrorCode::RevisionRollback, state.last_error, {}, {}, local_revision);
    // Report the reason the last source was rejected rather than a blanket
    // NoUsableSource: a caller that sees SignatureFailure knows to check its
    // key list, while ManifestRejected points at the publisher. A rollout that
    // hit several different problems still ends up with the last one, and the
    // message carries the detail either way.
    throw Error(last_code, state.last_error, {}, {}, local_revision);
}

void Client::Impl::persist_provider(ProviderState const& state, std::string const& body)
{
    std::string const prefix = "manifest." + state.provider.namespace_id + ".";
    store->set_meta(prefix + "json", body);
    store->set_meta(prefix + "source_url", state.manifest.source_url);
    store->set_meta(prefix + "fetched_at", std::to_string(state.fetched_at));
    // The revision is written last, so an interrupted refresh cannot leave a
    // floor that the body it describes does not justify.
    store->set_meta(prefix + "revision", std::to_string(state.revision));
}

void Client::Impl::load_cached_manifest(ProviderState& state)
{
    std::string const ns = state.provider.namespace_id;
    std::string const prefix = "manifest." + ns + ".";

    std::optional<std::string> const stored_revision = store->get_meta(prefix + "revision");
    if (stored_revision)
    {
        state.revision = meta_number(stored_revision, -1);
    }
    else
    {
        // A pre-v0.11 SDK cached only the revision, under global keys. Carrying
        // it over matters more than the body ever could: it is the floor that
        // stops a downgrade after an upgrade.
        std::optional<std::string> const legacy_namespace = store->get_meta("namespace");
        if (legacy_namespace && *legacy_namespace == ns) state.revision = store->get_revision();
    }

    state.fetched_at = meta_number(store->get_meta(prefix + "fetched_at"), 0);

    std::optional<std::string> const body = store->get_meta(prefix + "json");
    if (!body || body->empty()) return;

    try
    {
        Manifest manifest = parse_manifest(*body);
        if (manifest.namespace_id != ns)
            throw Error(ErrorCode::ManifestRejected,
                        "the cached manifest declares namespace '" + manifest.namespace_id +
                            "', expected '" + ns + "'");

        std::optional<std::string> const source = store->get_meta(prefix + "source_url");
        if (source) manifest.source_url = *source;

        try
        {
            install_nsci(manifest, /*allow_network=*/false);
        }
        catch (Error const& error)
        {
            // The bytes were verified when they were cached, so a document that
            // is merely absent from the cache is not a reason to throw the
            // manifest away: the torrents and direct files it lists are still
            // usable, and the next refresh fills the mapping in.
            if (error.code() != ErrorCode::SourceUnreachable) throw;
            emit(1, "the entry index for '" + ns +
                          "' is not cached yet; the mapping will be resolved on the next "
                          "refresh (" + error.what() + ")");
        }

        // The body's own revision wins over the stored one only when it is
        // newer, so a torn write cannot lower the floor.
        state.revision = std::max(state.revision, manifest.revision);
        state.manifest = std::move(manifest);
        state.has_manifest = true;
        state.last_error.clear();
        emit(0, "cached manifest revision " + std::to_string(state.revision) +
                      " restored for namespace '" + ns + "'");
    }
    catch (Error const& error)
    {
        // A body that no longer parses (an older SDK's format, a truncated
        // write) is dropped rather than repaired: the revision survives, so the
        // next refresh still cannot be talked backwards.
        emit(1, "ignoring the cached manifest for '" + ns + "': " + error.what());
        store->set_meta(prefix + "json", std::string());
    }
}

void Client::Impl::load_cached_manifests()
{
    for (ProviderState& state : providers) load_cached_manifest(state);
}

void Client::Impl::install_nsci(Manifest& manifest, bool allow_network)
{
    // A pre-v0.11 document publishes the mapping inline, so `raw_kv` is already
    // populated and there is nothing to resolve.
    if (!manifest.v011) return;

    std::string const digest = nsci_digest(manifest.nsci);

    // The pointer must name an entry of this same manifest. A document that
    // points at bytes it does not publish is inconsistent by construction, and
    // that is a publisher bug rather than a network problem.
    auto const entry = manifest.direct_files.find(digest);
    if (entry == manifest.direct_files.end())
        throw Error(ErrorCode::ManifestRejected,
                    "the manifest's entry index " + digest +
                        " is not published in assets.direct_file",
                    manifest.source_url);

    Delivery const& delivery = entry->second.delivery;

    // A refresh that names the same document is the common case — a launcher
    // restarts many times a day — so verified bytes already on disk are reused
    // instead of being downloaded again. The digest is the cache key and is
    // re-checked, because the cache is still just a file on disk.
    std::optional<std::string> bytes;
    std::string const cached = store->nsci_document(digest);
    if (!cached.empty() && to_hex(sha256(cached)) == digest) bytes = cached;

    if (!bytes)
    {
        switch (delivery.kind)
        {
        case Delivery::Kind::Integrated:
            bytes = delivery.payload;
            break;

        case Delivery::Kind::Url:
        {
            if (!allow_network)
                throw Error(ErrorCode::SourceUnreachable,
                            "the entry index " + digest + " is not cached and cannot be "
                            "downloaded without the network",
                            manifest.source_url);

            std::string last_error;
            for (std::string const& candidate : delivery.urls)
            {
                try
                {
                    HttpResponse const response = http.get(candidate);
                    if (response.status != 200)
                    {
                        last_error = "HTTP " + std::to_string(response.status) + " from " +
                                     candidate;
                        continue;
                    }
                    bytes = response.body;
                    break;
                }
                catch (Error const& error)
                {
                    last_error = error.what();
                }
            }
            if (!bytes)
                throw Error(ErrorCode::SourceUnreachable,
                            "no entry-index source delivered " + digest + ": " + last_error,
                            manifest.source_url);
            break;
        }

        case Delivery::Kind::Magnetic:
            // A `direct_file` entry is a whole file by definition, and the
            // parser already refuses a magnet here; this only guards a future
            // protocol change.
            throw Error(ErrorCode::ManifestRejected,
                        "the entry index must not be delivered by magnet", manifest.source_url);
        }
    }

    std::string const actual = to_hex(sha256(*bytes));
    if (actual != digest)
        throw Error(ErrorCode::IntegrityFailure,
                    "the entry index hashes to " + actual + ", but the manifest published " +
                        digest,
                    manifest.source_url);

    NsciDocument const document = parse_nsci_document(*bytes);
    store->cache_nsci_document(digest, *bytes);
    manifest.raw_kv = document.raw_kv;
    emit(0, "entry index " + digest + " resolved (" + std::to_string(manifest.raw_kv.size()) +
                  " entries)");
}

Manifest Client::Impl::union_manifest() const
{
    Manifest merged;
    bool have_identity = false;

    for (ProviderState const& state : providers)
    {
        if (!state.has_manifest) continue;
        Manifest const& manifest = state.manifest;

        if (!have_identity)
        {
            // Identity comes from the first provider that contributes anything:
            // `Store::apply_manifest()` records it under the legacy single-
            // namespace meta keys, and "first provider" is also what
            // `localRevision()` reports.
            merged.filetype = manifest.filetype;
            merged.namespace_id = manifest.namespace_id;
            merged.generated_by = manifest.generated_by;
            merged.generate_date = manifest.generate_date;
            merged.source_url = manifest.source_url;
            merged.v011 = manifest.v011;
            have_identity = true;
        }
        if (manifest.revision > merged.revision) merged.revision = manifest.revision;

        // `insert()` keeps the existing element on a duplicate key, so the
        // first registered provider wins — exactly the order `obtain()` uses.
        merged.raw_kv.insert(manifest.raw_kv.begin(), manifest.raw_kv.end());
        merged.torrents.insert(manifest.torrents.begin(), manifest.torrents.end());
        merged.direct_files.insert(manifest.direct_files.begin(), manifest.direct_files.end());
    }

    return merged;
}

std::set<std::string> Client::Impl::direct_file_keep_set() const
{
    std::set<std::string> keep;
    for (ProviderState const& state : providers)
    {
        if (!state.has_manifest) continue;
        for (auto const& entry : state.manifest.direct_files) keep.insert(entry.first);

        // A pre-v0.11 manifest delivers a whole file through `assets.torrents`
        // with an inline `raw_file` payload. Its Target Hash is a file digest,
        // so the bookkeeping has to be kept for exactly the same reason.
        for (auto const& entry : state.manifest.torrents)
        {
            Delivery const& delivery = entry.second.delivery;
            if (delivery.kind == Delivery::Kind::Integrated &&
                delivery.integrated_type == "raw_file")
                keep.insert(entry.first);
        }
    }
    return keep;
}

void Client::Impl::apply_store_state()
{
    // An empty union looks exactly like "the publisher dropped everything", so
    // it must never be applied: that would wipe a usable cache for nothing.
    if (!has_manifest()) return;

    Manifest const merged = union_manifest();
    delete_dropped(store->apply_manifest(merged));

    // The published mapping is authoritative for the *union*, so refreshing
    // one provider can neither strand nor delete another provider's entries.
    // The exception is a v0.11 document that has not been resolved yet — an
    // offline start with a cached manifest and no cached document — because
    // "publish nothing" and "could not read the document" are not the same
    // statement, and only one of them may erase the cache.
    bool const mapping_known = [this] {
        for (ProviderState const& state : providers)
            if (state.has_manifest && !state.manifest.raw_kv.empty()) return true;
        return false;
    }();
    if (mapping_known)
        store->replace_nsci(merged.raw_kv);
    else
        emit(1, "no published NSFID mapping is available yet; keeping the cached one");

    // Direct-file bookkeeping for payloads nobody publishes any more. The
    // payloads themselves are the launcher's files and are left alone.
    std::vector<std::string> const dropped = store->prune_direct_files(direct_file_keep_set());
    if (!dropped.empty())
        emit(0, "dropped bookkeeping for " + std::to_string(dropped.size()) +
                      " unpublished direct file(s)");
}

long long Client::localRevision() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    if (d.providers.empty()) return -1;
    // The first provider's revision is the client's headline number, which is
    // what a single-provider launcher expects to see.
    return d.providers.front().revision;
}

long long Client::providerRevision(std::string const& namespace_id) const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    for (ProviderState const& state : d.providers)
        if (state.provider.namespace_id == namespace_id) return state.revision;
    return -1;
}

// ---------------------------------------------------------------------------
// Cache-miss recovery
// ---------------------------------------------------------------------------

void Client::Impl::expand_pending_torrents()
{
    // Step 1 of the recovery procedure: a previous run may have written a
    // .torrent but died before expanding its file tree (or the expansion
    // transaction rolled back). Expanding is idempotent, so this is safe.
    for (std::string const& hash : store->unexpanded_torrents())
    {
        std::string const path = store->torrent_path(hash);
        if (!path_exists(path)) continue;
        try
        {
            TorrentInspection const inspection = engine->inspect(path);
            std::vector<NsciRow> rows;
            for (TorrentFileEntry const& file : inspection.files)
            {
                if (file.pad_file) continue;
                for (std::size_t i = 0; i < file.nsfids.size(); ++i)
                {
                    NsciRow row;
                    row.nsfid = file.nsfids[i];
                    row.torrenthash = inspection.torrenthash;
                    row.rel_path = file.rel_path;
                    row.orig_url = file.orig_urls[i];
                    rows.push_back(std::move(row));
                }
            }
            store->record_expansion(hash, rows);
            emit(0, "recovered unexpanded torrent " + hash + " (" +
                        std::to_string(rows.size()) + " entries)");
        }
        catch (Error const& error)
        {
            emit(1, "cannot expand cached torrent " + hash + ": " + error.what());
        }
    }
}

NsciRow Client::Impl::resolve(std::string const& nsfid, CancellationToken const& cancel)
{
    // Cheap path: the entry is already indexed. That is not the same as current,
    // though: a source that published a new revision rewrites the very row this
    // lookup is about to return, so an entry older than the TTL is refreshed
    // first. A failed refresh deliberately falls through to the cached row --
    // serving yesterday's mapping beats failing a launch.
    if (auto const row = store->lookup(nsfid))
    {
        try
        {
            ensure_manifest_fresh(cancel);
        }
        catch (Error const& error)
        {
            if (error.code() == ErrorCode::Cancelled) throw;
            // Only a rewound mirror gets here; the entry itself is still
            // published by the copy we have, so it stays answerable.
            emit(1, "manifest refresh before resolving " + nsfid + " failed: " + error.what());
        }
        if (auto const refreshed_row = store->lookup(nsfid)) return *refreshed_row;
        return *row;
    }

    expand_pending_torrents();
    if (auto const row = store->lookup(nsfid)) return *row;

    // Step 2: the entry is not indexed, so ask the sources -- but only when the
    // TTL says the manifest we hold may be out of date. A miss against a fresh
    // manifest is a genuine miss, and fetching anyway would turn a batch of
    // unknown URLs into a batch of connect attempts.
    //
    // Unlike the hit path this one lets the failure escape: with nothing cached
    // the caller has no answer to fall back on, and the reason (unreachable,
    // rejected, rolled back) is the useful part of the result.
    ensure_manifest_fresh(cancel);

    if (auto const row = store->lookup(nsfid)) return *row;

    // Step 3: report the miss, with everything the launcher needs to log it.
    std::string const orig_url = orig_url_of(nsfid);
    long long const revision = store->get_revision();
    emit(1, "NSFID not in the manifest: " + nsfid + " (orig_url=" + orig_url +
                ", local_revision=" + std::to_string(revision) + ")");
    throw Error(ErrorCode::NotFound,
                "not present in the Nodestone manifest: " +
                    (orig_url.empty() ? nsfid : orig_url),
                orig_url, nsfid, revision);
}

// ---------------------------------------------------------------------------
// Torrent and whole-file acquisition
// ---------------------------------------------------------------------------

void Client::Impl::delete_dropped(std::vector<std::string> const& hashes)
{
    for (std::string const& hash : hashes)
    {
        std::string const path = store->torrent_path(hash);
        if (!path_exists(path)) continue;
        // The index rows are already gone; a leftover .torrent is only wasted
        // disk space, so failures here are not worth escalating.
        if (remove_file(path))
            emit(0, "removed stale torrent " + hash);
    }
}

Obtained Client::Impl::obtain(Target const& target, std::string const& target_path,
                              CancellationToken const& cancel,
                              std::function<void(std::int64_t, std::int64_t)> const& on_progress)
{
    std::string const path = store->torrent_path(target.hash);

    // Already expanded and on disk: no network work at all.
    if (store->is_expanded(target.hash) && path_exists(path))
    {
        Obtained out;
        out.inspection = engine->inspect(path);
        out.from_cache = true;
        out.delivery_kind = "cache";
        return out;
    }

    // Resolution order is the provider order: the first provider that publishes
    // the hash owns it. That is what keeps a self-hosted provider registered
    // after the official one from shadowing (or being shadowed by) it.
    for (std::size_t i = 0; i < providers.size(); ++i)
    {
        ProviderState const& state = providers[i];
        if (!state.has_manifest) continue;

        if (state.manifest.direct_files.find(target.hash) != state.manifest.direct_files.end())
            return obtain_direct(i, target, target_path, cancel, on_progress);

        auto const entry = state.manifest.torrents.find(target.hash);
        if (entry == state.manifest.torrents.end()) continue;

        // A pre-v0.11 `raw_file` entry: a whole file carried inline in the
        // torrents container. Its Target Hash is the file's SHA-256, so it
        // belongs on the direct-file path.
        Delivery const& delivery = entry->second.delivery;
        if (delivery.kind == Delivery::Kind::Integrated &&
            delivery.integrated_type == "raw_file")
            return obtain_direct(i, target, target_path, cancel, on_progress);

        return obtain_torrent(i, target, cancel);
    }

    throw Error(ErrorCode::TorrentUnavailable,
                "target " + target.hash + " is not published by any registered provider",
                target.orig_url, target.nsfid, store->get_revision());
}

Obtained Client::Impl::obtain_torrent(std::size_t provider_index, Target const& target,
                                      CancellationToken const& cancel)
{
    Obtained out;

    ProviderState const& state = providers[provider_index];
    auto const entry = state.manifest.torrents.find(target.hash);
    if (entry == state.manifest.torrents.end())
        throw Error(ErrorCode::TorrentUnavailable,
                    "torrent " + target.hash + " is not in the manifest of provider '" +
                        state.provider.namespace_id + "'",
                    target.orig_url);

    Delivery const& delivery = entry->second.delivery;
    std::string const path = store->torrent_path(target.hash);

    auto write_and_expand = [&](std::string const& bytes, std::string const& kind) -> Obtained {
        write_file_atomic(path, bytes);
        TorrentInspection inspection;
        try
        {
            inspection = engine->inspect(path);
        }
        catch (Error const&)
        {
            remove_file(path);
            throw;
        }
        if (inspection.torrenthash != target.hash)
        {
            remove_file(path);
            throw Error(ErrorCode::IntegrityFailure,
                        "torrent from " + kind + " hashes to " + inspection.torrenthash +
                            ", expected " + target.hash,
                        target.orig_url);
        }

        // The index rows and the `is_expanded` flag are committed together, so
        // a crash can never leave a torrent marked expanded with a half-written
        // file tree.
        std::vector<NsciRow> rows;
        for (TorrentFileEntry const& file : inspection.files)
        {
            if (file.pad_file) continue;
            for (std::size_t i = 0; i < file.nsfids.size(); ++i)
            {
                NsciRow row;
                row.nsfid = file.nsfids[i];
                row.torrenthash = inspection.torrenthash;
                row.rel_path = file.rel_path;
                row.orig_url = file.orig_urls[i];
                rows.push_back(std::move(row));
            }
        }
        store->record_expansion(target.hash, rows);

        Obtained result;
        result.inspection = std::move(inspection);
        result.from_cache = false;
        result.delivery_kind = kind;
        emit(0, "expanded torrent " + target.hash + " from " + kind + " (" +
                    std::to_string(rows.size()) + " entries)");
        return result;
    };

    if (delivery.kind == Delivery::Kind::Integrated)
        return write_and_expand(delivery.payload, "integrated");

    if (delivery.kind == Delivery::Kind::Url)
    {
        std::string last_error;
        for (std::string const& candidate : delivery.urls)
        {
            try
            {
                HttpResponse const response = http.get(candidate, cancel);
                if (response.status != 200)
                {
                    last_error = "HTTP " + std::to_string(response.status) + " from " + candidate;
                    continue;
                }
                if (static_cast<std::int64_t>(response.body.size()) > options.max_torrent_bytes)
                {
                    last_error = "torrent at " + candidate + " is larger than the configured limit";
                    continue;
                }
                return write_and_expand(response.body, "url");
            }
            catch (Error const& error)
            {
                // Cancellation ends the batch; a dead candidate only moves on
                // to the next URL.
                if (error.code() == ErrorCode::Cancelled) throw;
                last_error = error.what();
            }
        }
        throw Error(ErrorCode::TorrentUnavailable,
                    "no torrent URL delivered " + target.hash + ": " + last_error,
                    target.orig_url);
    }

    // Kind::Magnetic — the swarm has to supply the metadata first.
    std::string const bytes = engine->fetch_torrent_from_magnet(
        delivery.magnet, options.request_timeout_seconds, cancel);
    return write_and_expand(bytes, "magnetic");
}

Delivery const* Client::Impl::direct_delivery(std::size_t provider_index,
                                              std::string const& sha)
{
    if (provider_index >= providers.size()) return nullptr;
    ProviderState const& state = providers[provider_index];
    if (!state.has_manifest) return nullptr;

    auto const entry = state.manifest.direct_files.find(sha);
    if (entry != state.manifest.direct_files.end()) return &entry->second.delivery;

    // The pre-v0.11 spelling: a whole file carried inline in `assets.torrents`.
    auto const legacy = state.manifest.torrents.find(sha);
    if (legacy != state.manifest.torrents.end())
    {
        Delivery const& delivery = legacy->second.delivery;
        if (delivery.kind == Delivery::Kind::Integrated &&
            delivery.integrated_type == "raw_file")
            return &delivery;
    }
    return nullptr;
}

std::string Client::Impl::direct_target_path(Target const& target,
                                             std::string const& explicit_path)
{
    if (!explicit_path.empty()) return explicit_path;

    // Where a previous run put it. That location was verified against this same
    // digest, so it wins over anything derived — and it is what makes the
    // returned path stable between `getFile()` and `getTorrent()`.
    if (auto const state = store->direct_file_state(target.hash))
    {
        if (!state->local_path.empty()) return state->local_path;
    }

    // `nsci_cache.rel_path` is only filled in by a torrent expansion, so this
    // covers the case where the entry index put the file below a directory the
    // URL alone cannot describe.
    if (!target.rel_path.empty()) {
        try {
            return join_under(download_dir, target.rel_path);
        }
        catch (Error const&) {
            // A published rel_path that climbs out of download_dir is treated
            // as no hint at all rather than an error: the digest still decides
            // what the file must be, and the URL still names it.
        }
    }

    // Last resort: the file name the origin URL implies.
    return join_path(download_dir, url_file_name(target.orig_url));
}

Obtained Client::Impl::finish_direct(std::string const& sha, std::string const& path,
                                     std::string const& kind, std::string const& orig_url)
{
    // The digest is computed from the bytes on disk, not from the buffer that
    // produced them: the point of the check is that the file the launcher will
    // read is the file the manifest published.
    std::string const digest = file_sha256(path);
    if (digest.empty())
        throw Error(ErrorCode::StorageFailure,
                    "cannot read back the direct file at " + path, orig_url);
    if (digest != sha)
    {
        remove_file(path);
        throw Error(ErrorCode::IntegrityFailure,
                    "direct file at " + path + " hashes to " + digest + ", expected " + sha,
                    orig_url);
    }

    record_direct_file(sha, path);

    Obtained out;
    out.direct_file = true;
    out.local_path = path;
    out.delivery_kind = kind;
    emit(0, "delivered direct file " + sha + " -> " + path + " (" + kind + ")");
    return out;
}

void Client::Impl::record_direct_file(std::string const& sha, std::string const& path)
{
    Store::DirectFileState state;
    state.sha256 = sha;
    std::int64_t const size = file_size(path);
    state.size = size > 0 ? size : 0;
    state.local_path = path;
    state.last_used_at = now_seconds();
    store->set_direct_file_state(state);
}

long Client::Impl::probe_status(std::string const& url, CancellationToken const& cancel)
{
    // `download_to_file()` reports success or failure only, so a caller that
    // has to tell "this signed link expired" from "the mirror is down" needs
    // one follow-up request. Only a failed download reaches this, so the extra
    // request costs nothing on the happy path.
    try
    {
        return http.get(url, cancel).status;
    }
    catch (Error const& error)
    {
        if (error.code() == ErrorCode::Cancelled) throw;
        return 0;
    }
}

// ---------------------------------------------------------------------------
// Extra metadata verification (Mojang / BMCLAPI)
// ---------------------------------------------------------------------------

namespace
{

/** How long a fetched version document stays usable without a refetch. */
constexpr std::int64_t kMetadataTtlSeconds = 24 * 60 * 60;

/** A directory name that is safe to create for one metadata base URL. */
std::string metadata_dir_name(std::string const& base)
{
    UrlParts parts;
    if (!split_url(base, parts) || parts.host.empty()) return "custom";
    std::string name = parts.host;
    if (parts.port >= 0) name += "_" + std::to_string(parts.port);
    return name;
}

/** Appends one path segment to a base URL that may or may not end in '/'. */
std::string append_url_path(std::string base, std::string const& path)
{
    while (!base.empty() && base.back() == '/') base.pop_back();
    if (path.empty()) return base;
    if (path.front() != '/') return base + "/" + path;
    return base + path;
}

} // namespace

std::vector<std::string> Client::Impl::metadata_bases() const
{
    std::vector<std::string> bases;
    if (!options.metadata_base_url.empty()) {
        // An explicit base is the whole answer: a launcher pointing the SDK at
        // its own mirror does not want two more hosts contacted behind it.
        bases.push_back(options.metadata_base_url);
        return bases;
    }
    switch (options.metadata_verification) {
    case MetadataVerification::Mojang:
        bases.push_back(defaults::kMojangMetadataBaseUrl);
        break;
    case MetadataVerification::Bmclapi:
        bases.push_back(defaults::kBmclapiMetadataBaseUrl);
        break;
    case MetadataVerification::Auto:
        bases.push_back(defaults::kMojangMetadataBaseUrl);
        bases.push_back(defaults::kBmclapiMetadataBaseUrl);
        break;
    case MetadataVerification::Disabled:
    default:
        break;
    }
    return bases;
}

std::string Client::Impl::metadata_cache_dir() const
{
    return join_path(store_root, "metadata");
}

void Client::Impl::load_verification_cache()
{
    if (verification_cache_loaded) return;
    verification_cache_loaded = true;
    std::string const cache_path = join_path(download_dir, ".nsverify.json");
    if (!path_exists(cache_path)) return;
    try
    {
        nlohmann::json const doc = nlohmann::json::parse(read_file(cache_path));
        if (!doc.is_object()) return;
        auto const files = doc.find("files");
        if (files == doc.end() || !files->is_object()) return;
        for (auto it = files->begin(); it != files->end(); ++it)
        {
            if (!it.value().is_object()) continue;
            VerificationCacheEntry entry;
            entry.size = it.value().value("size", std::int64_t{-1});
            entry.mtime = it.value().value("mtime", std::int64_t{0});
            entry.sha1 = it.value().value("sha1", std::string{});
            if (entry.size >= 0 && !entry.sha1.empty())
                verification_cache[it.key()] = std::move(entry);
        }
    }
    catch (...)
    {
        // A damaged or foreign cache is simply ignored; verification still
        // re-hashes the file when the metadata mentions it.
        verification_cache.clear();
    }
}

void Client::Impl::flush_verification_cache()
{
    if (!verification_cache_loaded || !verification_cache_dirty) return;
    verification_cache_dirty = false;
    try
    {
        nlohmann::json files = nlohmann::json::object();
        for (auto const& item : verification_cache)
        {
            files[item.first] = nlohmann::json{{"size", item.second.size},
                                               {"mtime", item.second.mtime},
                                               {"sha1", item.second.sha1}};
        }
        nlohmann::json const doc{{"version", 1}, {"files", std::move(files)}};
        write_file_atomic(join_path(download_dir, ".nsverify.json"), doc.dump());
    }
    catch (Error const& error)
    {
        emit(1, "cannot save verification cache: " + std::string(error.what()));
    }
    catch (std::exception const& error)
    {
        emit(1, "cannot save verification cache: " + std::string(error.what()));
    }
    catch (...)
    {
        emit(1, "cannot save verification cache");
    }
}

std::string Client::Impl::mirror_url(std::string const& base, std::string const& url)
{
    UrlParts want;
    UrlParts have;
    if (!split_url(base, want) || !split_url(url, have)) return url;
    if (ascii_lower(want.host) == ascii_lower(have.host)) return url;
    std::string trimmed = base;
    while (!trimmed.empty() && trimmed.back() == '/') trimmed.pop_back();
    std::string const path = have.path.empty() ? std::string("/") : have.path;
    return trimmed + path;
}

std::string Client::Impl::metadata_get(std::string const& url, CancellationToken const& cancel)
{
    // Metadata is a cross-check, not the payload: it gets its own, much shorter
    // budget and never fails the caller's download, so a slow piston-meta
    // cannot turn a working version install into a timeout.
    struct Restore {
        HttpClient& http;
        int seconds;
        ~Restore() { http.set_total_timeout_seconds(seconds); }
    } restore{http, http.total_timeout_seconds()};
    if (options.metadata_timeout_seconds > 0)
        http.set_total_timeout_seconds(options.metadata_timeout_seconds);

    try {
        HttpResponse const response = http.get(url, cancel);
        if (response.status < 200 || response.status >= 300) return {};
        return response.body;
    }
    catch (Error const& error) {
        if (error.code() == ErrorCode::Cancelled) throw;
        return {};
    }
}

std::string Client::Impl::metadata_version_url(std::string const& base, std::string const& id,
                                               CancellationToken const& cancel)
{
    std::string const dir = join_path(metadata_cache_dir(), metadata_dir_name(base));
    std::string const cached_path = join_path(dir, "version_manifest_v2.json");
    auto& index = metadata_manifest_index[base];

    if (!index.empty()) {
        auto const hit = index.find(id);
        if (hit != index.end()) return hit->second;
    }

    auto load_cached = [&]() {
        try {
            index = parse_version_manifest(read_file(cached_path));
        }
        catch (Error const&) {
            index.clear();
        }
    };

    if (path_exists(cached_path)) {
        std::int64_t const age = file_age_seconds(cached_path);
        if (age >= 0 && age < kMetadataTtlSeconds) load_cached();
    }

    std::string const url = append_url_path(base, "mc/game/version_manifest_v2.json");
    if (index.empty()) {
        std::string const body = metadata_get(url, cancel);
        if (!body.empty()) {
            try {
                index = parse_version_manifest(body);
                make_directories(dir);
                write_file_atomic(cached_path, body);
            }
            catch (Error const&) {
                // An unusable or unwritable cache is not fatal: the parsed
                // index in memory is all this call needs.
            }
        }
        else if (path_exists(cached_path)) {
            load_cached();
        }
    }

    auto const hit = index.find(id);
    if (hit == index.end())
        throw Error(ErrorCode::SourceUnreachable,
                    "version metadata: " + base + " does not list version " + id, url);
    return hit->second;
}

std::shared_ptr<VersionMetadata const> Client::Impl::metadata_for(std::string const& id,
                                                                 CancellationToken const& cancel)
{
    std::string last_error;
    std::string bases_joined;
    for (auto const& base : metadata_bases()) {
        if (!bases_joined.empty()) bases_joined += ", ";
        bases_joined += base;
    }

    for (auto const& base : metadata_bases()) {
        std::string const key = base + "|" + id;
        auto const memory = metadata_cache.find(key);
        if (memory != metadata_cache.end() &&
            now_seconds() - memory->second.fetched_at < kMetadataTtlSeconds)
            return memory->second.meta;

        std::string const dir = join_path(metadata_cache_dir(), metadata_dir_name(base));
        // `id` reaches us from the caller or from a fetched document, so it is
        // fenced like any other remote name: `..` must not choose the file.
        std::string doc_path;
        std::string assets_path;
        try {
            doc_path = join_under(dir, id + ".json");
            assets_path = join_under(dir, id + ".assets.json");
        }
        catch (Error const&) {
            last_error = "metadata id " + id + " is not a plain file name";
            continue;
        }

        auto fresh = [](std::string const& path) {
            if (!path_exists(path)) return false;
            std::int64_t const age = file_age_seconds(path);
            return age >= 0 && age < kMetadataTtlSeconds;
        };
        auto try_read = [](std::string const& path) {
            try {
                return read_file(path);
            }
            catch (Error const&) {
                return std::string();
            }
        };

        std::string doc;
        if (fresh(doc_path)) doc = try_read(doc_path);

        if (doc.empty()) {
            std::string document_url;
            try {
                document_url = metadata_version_url(base, id, cancel);
            }
            catch (Error const& error) {
                if (error.code() == ErrorCode::Cancelled) throw;
                last_error = error.what();
            }
            if (!document_url.empty()) {
                std::string const body = metadata_get(mirror_url(base, document_url), cancel);
                if (!body.empty()) {
                    doc = body;
                    try {
                        make_directories(dir);
                        write_file_atomic(doc_path, body);
                    }
                    catch (Error const&) {
                    }
                }
            }
            // A stale document beats no document: an offline launcher still
            // gets verification for versions it has already installed once.
            if (doc.empty() && path_exists(doc_path)) doc = try_read(doc_path);
        }

        if (doc.empty()) {
            if (last_error.empty()) last_error = "no cached document for version " + id;
            continue;
        }

        try {
            auto meta = std::make_shared<VersionMetadata>(parse_version_document(doc));

            std::string assets_json;
            if (fresh(assets_path)) assets_json = try_read(assets_path);
            if (assets_json.empty() && !meta->asset_index_url.empty()) {
                std::string const body =
                    metadata_get(mirror_url(base, meta->asset_index_url), cancel);
                if (!body.empty()) {
                    assets_json = body;
                    try {
                        make_directories(dir);
                        write_file_atomic(assets_path, body);
                    }
                    catch (Error const&) {
                    }
                }
                else if (path_exists(assets_path)) {
                    assets_json = try_read(assets_path);
                }
            }
            if (!assets_json.empty()) apply_asset_index(*meta, assets_json);

            metadata_cache[key] = MetadataSlot{meta, now_seconds()};
            return meta;
        }
        catch (Error const& error) {
            if (error.code() == ErrorCode::Cancelled) throw;
            last_error = error.what();
        }
    }

    std::string message = "version metadata for " + id + " is unavailable";
    if (!bases_joined.empty()) message += " (" + bases_joined + ")";
    if (!last_error.empty()) message += ": " + last_error;
    throw Error(ErrorCode::SourceUnreachable, std::move(message));
}

Client::Impl::VerifyOutcome Client::Impl::verify_file(std::vector<std::string> const& ids,
                                                      std::string const& orig_url,
                                                      std::string const& path,
                                                      CancellationToken const& cancel)
{
    VerifyOutcome outcome;
    if (!verification_enabled() || ids.empty()) {
        outcome.verdict = Verdict::Skipped;
        return outcome;
    }

    // Hashed on demand: the document decides which digest is compared, and a
    // file that turns out to be SHA-256 checked should not also be read twice.
    std::string sha1_hex;
    std::string sha256_hex;
    auto digest = [&](bool want_sha256) -> std::string const& {
        if (want_sha256) {
            if (sha256_hex.empty()) sha256_hex = file_sha256(path);
            return sha256_hex;
        }
        if (sha1_hex.empty()) sha1_hex = sha1_file(path);
        return sha1_hex;
    };

    std::string last_error;
    for (auto const& id : ids) {
        std::shared_ptr<VersionMetadata const> meta;
        try {
            meta = metadata_for(id, cancel);
        }
        catch (Error const& error) {
            if (error.code() == ErrorCode::Cancelled) throw;
            if (last_error.empty()) last_error = error.what();
            continue;
        }

        auto const file = meta->find_by_url(orig_url);
        if (!file) continue;
        // SHA-256 first: a document that carries both is checked against the
        // stronger digest. Vanilla's documents carry SHA-1 only.
        bool const use_sha256 = !file->sha256.empty();
        if (!use_sha256 && file->sha1.empty()) continue;

        outcome.expected = ascii_lower(use_sha256 ? file->sha256 : file->sha1);
        outcome.source = id;
        std::string const cache_key = use_sha256 ? std::string{} : to_generic_path(path);
        std::int64_t cached_size = -1;
        std::int64_t cached_mtime = -1;
        if (!use_sha256)
        {
            load_verification_cache();
            cached_size = file_size(path);
            cached_mtime = file_mtime_ticks(path);
            auto const cached = verification_cache.find(cache_key);
            if (cached_size >= 0 && cached_mtime != -1 && cached != verification_cache.end() &&
                cached->second.size == cached_size && cached->second.mtime == cached_mtime &&
                cached->second.sha1 == outcome.expected)
            {
                outcome.actual = outcome.expected;
                outcome.verdict = Verdict::Match;
                return outcome;
            }
        }
        outcome.actual = digest(use_sha256);
        if (outcome.actual.empty()) {
            outcome.verdict = Verdict::Unknown;
            outcome.source = "the file could not be read";
            return outcome;
        }
        outcome.verdict =
            outcome.actual == outcome.expected ? Verdict::Match : Verdict::Mismatch;
        if (!use_sha256)
        {
            if (outcome.verdict == Verdict::Match && cached_size >= 0 && cached_mtime != -1)
            {
                verification_cache[cache_key] =
                    VerificationCacheEntry{cached_size, cached_mtime, outcome.actual};
                verification_cache_dirty = true;
            }
            else if (outcome.verdict == Verdict::Mismatch &&
                     verification_cache.erase(cache_key) > 0)
            {
                verification_cache_dirty = true;
            }
        }
        return outcome;
    }

    outcome.verdict = Verdict::Unknown;
    outcome.source =
        last_error.empty() ? std::string("no metadata names this URL") : last_error;
    return outcome;
}
Obtained Client::Impl::obtain_direct(std::size_t provider_index, Target const& target,
                                     std::string const& target_path,
                                     CancellationToken const& cancel,
                                     std::function<void(std::int64_t, std::int64_t)> const& on_progress)
{
    std::string const destination = direct_target_path(target, target_path);
    std::string const parent = parent_path(destination);
    if (!parent.empty()) make_directories(parent);

    std::int64_t expected_size = -1;
    auto const& direct_files = providers[provider_index].manifest.direct_files;
    if (auto const entry = direct_files.find(target.hash); entry != direct_files.end())
        expected_size = entry->second.size;

    std::function<bool(std::int64_t, std::int64_t)> progress_sink;
    if (on_progress)
        progress_sink = [&on_progress](std::int64_t done, std::int64_t total) {
            on_progress(done, total);
            return true;
        };

    // A verified copy already on disk is the whole point of a content-addressed
    // store: no network work, and no chance of serving a truncated file.
    if (path_exists(destination) && file_sha256(destination) == target.hash)
    {
        record_direct_file(target.hash, destination);
        Obtained cached;
        cached.direct_file = true;
        cached.local_path = destination;
        cached.from_cache = true;
        cached.delivery_kind = "cache";
        return cached;
    }

    // One retry at most. A signed URL that has expired is fixed by a fresh
    // manifest and nothing else is, so a second failure is reported rather than
    // looped on: an unbounded retry would turn a permanently withdrawn payload
    // into a download loop.
    bool refreshed = false;
    std::string last_error;

    for (;;)
    {
        Delivery const* delivery = direct_delivery(provider_index, target.hash);
        if (!delivery)
        {
            // The entry disappeared while we were refreshing, which is the one
            // case in which a signed-URL failure really is a miss.
            if (refreshed)
                throw Error(ErrorCode::NotFound,
                            "the manifest no longer publishes " + target.hash,
                            target.orig_url, target.nsfid, store->get_revision());
            throw Error(ErrorCode::TorrentUnavailable,
                        "no loaded manifest publishes " + target.hash, target.orig_url);
        }

        if (delivery->kind == Delivery::Kind::Integrated)
        {
            // A single file carried inline. It is not a torrent: its Target Hash
            // is the SHA-256 of the whole payload, and the Target Hash is
            // spelled in lowercase hex, so the raw digest is hex-encoded before
            // it can be compared.
            std::string const digest = to_hex(sha256(delivery->payload));
            if (digest != target.hash)
                throw Error(ErrorCode::IntegrityFailure,
                            "inline payload hashes to " + digest + ", expected " + target.hash,
                            target.orig_url);
            require_free_space(destination, static_cast<std::int64_t>(delivery->payload.size()));
            write_file_atomic(destination, delivery->payload);
            return finish_direct(target.hash, destination, "integrated", target.orig_url);
        }

        if (delivery->kind == Delivery::Kind::Url)
        {
            if (expected_size > 0) require_free_space(destination, expected_size);
            if (on_progress && expected_size > 0) on_progress(0, expected_size);
            bool expired = false;
            last_error.clear();
            for (std::string const& candidate : delivery->urls)
            {
                try
                {
                    if (http.download_to_file(candidate, destination, progress_sink, cancel))
                        return finish_direct(target.hash, destination, "url", target.orig_url);

                    long const status = probe_status(candidate, cancel);
                    last_error = "HTTP " + std::to_string(status) + " from " + candidate;
                    if (is_expired_link_status(status)) expired = true;
                }
                catch (Error const& error)
                {
                    // A cancelled transfer is the caller's decision, and a full
                    // disk will not become emptier by trying the next mirror.
                    if (error.code() == ErrorCode::Cancelled ||
                        error.code() == ErrorCode::DiskFull)
                        throw;
                    last_error = error.what();
                }
            }

            if (expired && !refreshed)
            {
                refreshed = true;
                // The one-shot retry is a lookup, so it obeys the same budget as
                // any other refresh pass: a dead source must not hold a batch
                // open for the sum of every connect timeout.
                std::chrono::steady_clock::time_point const deadline =
                    std::chrono::steady_clock::now() +
                    std::chrono::seconds(kManifestRefreshBudgetSeconds);
                // A failed pass just set the cooldown; retrying through it would
                // pay the timeout twice for the same answer. The caller is told
                // the download failed instead, and an explicit refreshManifest()
                // clears the cooldown.
                if (now_seconds() < refresh_retry_after)
                {
                    throw Error(ErrorCode::DownloadFailed,
                                "no direct-file URL delivered " + target.hash + ": " +
                                    last_error + " (manifest refresh retry is cooling down)",
                                target.orig_url, target.nsfid, store->get_revision());
                }
                emit(1, "direct file " + target.hash + " is not downloadable from its published "
                              "links (" + last_error + "); refreshing the manifest once");
                try
                {
                    refresh_provider(providers[provider_index], cancel, deadline);
                    // The retry succeeded, so the cooldown a previous failure
                    // installed no longer describes this provider.
                    refresh_retry_after = 0;
                }
                catch (Error const& error)
                {
                    // The retry below then fails on the same expired links and
                    // is reported as DownloadFailed, which is the honest result.
                    // Cancellation is the caller's answer, not a source outage.
                    if (error.code() == ErrorCode::Cancelled) throw;
                    // A burst of expired URLs must not pay one refresh each, so
                    // the failure installs the same cooldown the implicit path
                    // uses. It is the floor rather than the TTL-following delay:
                    // one expired link is often a rotated CDN origin and the
                    // caller may retry the download in a minute, not in fifteen.
                    refresh_retry_after = now_seconds() + kManifestRetryFloorSeconds;
                    emit(1, "refresh before retrying " + target.hash + " failed: " +
                                  error.what());
                }
                continue;
            }

            throw Error(ErrorCode::DownloadFailed,
                        "no direct-file URL delivered " + target.hash + ": " + last_error,
                        target.orig_url, target.nsfid, store->get_revision());
        }

        // Kind::Magnetic cannot describe a whole file, and the parser refuses
        // it; this only guards against a future protocol change.
        throw Error(ErrorCode::ManifestRejected,
                    "direct file " + target.hash + " must not be delivered by magnet",
                    target.orig_url);
    }
}

// ---------------------------------------------------------------------------
// Public resolution API
// ---------------------------------------------------------------------------

DeliveryResult Client::getTorrentForUrl(std::string const& orig_url, CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    std::string const nsfid = Impl::nsfid_of(orig_url);
    NsciRow const row = d.resolve(nsfid, cancel);
    std::string const orig = row.orig_url.empty() ? Impl::orig_url_of(nsfid) : row.orig_url;
    return getTorrentFrom(row.torrenthash, {}, orig, cancel);
}

DeliveryResult Client::getTorrent(std::string const& torrenthash, std::string const& target_path,
                                  CancellationToken const& cancel)
{
    return getTorrentFrom(torrenthash, target_path, {}, cancel);
}

DeliveryResult Client::getTorrentFrom(std::string const& torrenthash,
                                      std::string const& target_path,
                                      std::string const& orig_url,
                                      CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    if (torrenthash.size() != 64)
        throw Error(ErrorCode::InvalidArgument, "a Target Hash is 64 hex characters");

    // A hash we have never seen may belong to a manifest published after this
    // client last looked. Anything already expanded needs no manifest at all.
    // Asking for an unknown hash is not by itself a reason to force a fetch:
    // the TTL decides, so calling this in a loop does not turn into one fetch
    // per hash.
    if (!d.publishes_target(torrenthash) && !d.store->is_expanded(torrenthash))
        d.ensure_manifest_fresh(cancel);

    Target target;
    target.hash = torrenthash;
    target.orig_url = orig_url;

    Obtained const obtained = d.obtain(target, target_path, cancel);

    if (obtained.direct_file)
        return DeliveryResult::makeDirectFile(obtained.local_path);

    TorrentMeta meta;
    meta.torrenthash = obtained.inspection.torrenthash;
    meta.name = obtained.inspection.name;
    meta.torrent_file = d.store->torrent_path(torrenthash);
    meta.delivery_kind = obtained.delivery_kind;
    meta.file_count = int(obtained.inspection.files.size());
    meta.total_size = obtained.inspection.total_size;
    for (TorrentFileEntry const& file : obtained.inspection.files)
    {
        if (!file.pad_file) ++meta.real_file_count;
    }
    meta.from_cache = obtained.from_cache;
    return DeliveryResult::makeTorrent(std::move(meta));
}

std::string Client::getFile(std::string const& orig_url, std::string const& target_path,
                            CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    std::string const nsfid = Impl::nsfid_of(orig_url);
    NsciRow row = d.resolve(nsfid, cancel);

    // `nsci_cache.orig_url` is still NULL for an entry that has never been
    // expanded (the manifest only carries the NSFID -> hash mapping), so fall
    // back to decoding it from the NSFID. Without this a raw file would be
    // named "download.bin" instead of after its URL.
    std::string const effective_orig_url = row.orig_url.empty() ? Impl::orig_url_of(nsfid)
                                                               : row.orig_url;

    // `getFile` reports where a file *would* live without fetching its bytes,
    // but the path comes from the torrent's file tree, so the torrent has to be
    // obtained (added + expanded) first. `obtain` never downloads file content.
    Target target;
    target.hash = row.torrenthash;
    target.nsfid = nsfid;
    target.rel_path = row.rel_path;
    target.orig_url = effective_orig_url;

    Obtained const obtained = d.obtain(target, target_path, cancel);
    if (obtained.direct_file) return obtained.local_path;

    // Expansion filled in the rel_path; read it back for an accurate location.
    if (auto const refreshed = d.store->lookup(nsfid)) row = *refreshed;
    return d.default_local_path(row, target_path);
}

BatchResult Client::getFiles(std::vector<std::string> const& orig_urls,
                             CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    BatchResult result;

    // One freshness decision for the whole batch: resolving each entry would
    // otherwise make the same call again per URL, and with a short TTL that is
    // one connect timeout per missing entry.
    ErrorCode const ensure_code = d.ensure_manifests_for_entries(cancel);

    for (std::string const& url : orig_urls)
    {
        if (d.stop_requested(cancel)) throw Error(ErrorCode::Cancelled, "download cancelled");
        std::string nsfid;
        try
        {
            nsfid = Impl::nsfid_of(url);
            NsciRow row = d.resolve(nsfid, cancel);
            std::string const orig = row.orig_url.empty() ? Impl::orig_url_of(nsfid)
                                                         : row.orig_url;

            Target target;
            target.hash = row.torrenthash;
            target.nsfid = nsfid;
            target.rel_path = row.rel_path;
            target.orig_url = orig;

            // The rel_path only exists once the torrent has been expanded; do
            // that here (no file bytes are transferred) so the reported paths
            // match what `downloadFiles` will later produce.
            Obtained const obtained = d.obtain(target, {}, cancel);
            FileResult file;
            file.orig_url = orig;
            file.torrenthash = row.torrenthash;
            if (obtained.direct_file)
            {
                file.local_path = obtained.local_path;
            }
            else
            {
                if (auto const refreshed = d.store->lookup(nsfid)) row = *refreshed;
                file.local_path = d.default_local_path(row, {});
            }
            result.files[nsfid] = std::move(file);
        }
        catch (Error const& error)
        {
            if (error.code() == ErrorCode::Cancelled) throw;
            // A miss is only a miss when the manifest behind it was actually
            // current. When the batch could not refresh, the reason it could
            // not is the honest answer for every entry it failed to resolve.
            ErrorCode const code = (error.code() == ErrorCode::NotFound &&
                                    ensure_code != ErrorCode::Ok)
                                       ? ensure_code
                                       : error.code();
            if (!nsfid.empty())
                result.failures[nsfid] = code;
            else
            {
                // A URL that is not even an NSFID has no identifier of its own,
                // so it is reported under the text the caller passed: dropping
                // it silently would leave the launcher unable to tell a typo
                // from a file the provider stopped publishing.
                result.failures[url] = error.code();
                d.emit(1, "cannot resolve " + url + ": " + error.what());
            }
        }
    }
    return result;
}

// ---------------------------------------------------------------------------
// Batched download
// ---------------------------------------------------------------------------

BatchResult Client::downloadFiles(std::vector<FileRequest> const& requests,
                                  ProgressCallback const& on_progress,
                                  CancellationToken const& cancel,
                                  std::vector<std::string> const& version_metadata_ids)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    // getFiles may return early per entry but downloadFiles is the path that
    // hashes files, so its cache writes must land even when the batch throws.
    struct VerificationCacheFlush {
        Impl& client;
        ~VerificationCacheFlush() { client.flush_verification_cache(); }
    } verification_cache_flush{d};

    BatchResult result;

    struct Item {
        std::string nsfid;
        std::string orig_url;
        NsciRow row;
        std::string target_path;
    };
    std::vector<Item> items;

    // -- extra verification ------------------------------------------------
    //
    // The ids come from the options and from the call, in that order and
    // deduplicated: a launcher that already set `version_metadata_ids` still
    // passes the version it is installing, and checking the same document twice
    // would spend a second SHA-1 pass per file for the same answer.
    std::vector<std::string> metadata_ids = d.options.version_metadata_ids;
    for (std::string const& id : version_metadata_ids)
        if (std::find(metadata_ids.begin(), metadata_ids.end(), id) == metadata_ids.end())
            metadata_ids.push_back(id);
    bool const check_bytes = d.verification_enabled() && !metadata_ids.empty();
    if (d.verification_enabled() && metadata_ids.empty())
        d.emit(1, "extra verification is enabled but no version id was given; files are "
                  "checked against the torrent only");

    /**
     * Applies the extra check to one finished file and keeps the counts.
     * Returns false only when the file failed it; that file is already deleted
     * here, so the caller must not hand its path to the launcher.
     */
    auto accept = [&](Item const& item, std::string const& path) {
        if (!check_bytes) return true;
        Impl::VerifyOutcome const outcome =
            d.verify_file(metadata_ids, item.orig_url, path, cancel);
        if (outcome.verdict == Impl::Verdict::Match)
        {
            ++result.files_verified;
            return true;
        }
        if (outcome.verdict == Impl::Verdict::Mismatch)
        {
            d.emit(1, item.orig_url + " failed extra verification: " + outcome.source +
                          " expects SHA-1 " + outcome.expected + ", the file has " +
                          outcome.actual);
            std::error_code ignored;
            std::filesystem::remove(std::filesystem::path(path), ignored);
            return false;
        }
        if (outcome.verdict == Impl::Verdict::Unknown) ++result.files_unverifiable;
        return true;
    };

    /**
     * Whether a file already on disk is the wrong length, and removes it.
     *
     * The name is the cache key, so a file that is present was assumed correct.
     * One stat is enough to catch the cases that actually happen — a truncated
     * download, a half-copied file, a different revision that reused the name —
     * and it costs nothing per entry. Proving the bytes still needs the extra
     * verification above; this only refuses the ones that are provably wrong.
     */
    enum class SizeCheck {
        InRange,
        Removed,
        RemoveFailed,
    };
    auto wrong_size = [&](Item const& item, std::string const& path,
                          std::int64_t expected) -> SizeCheck {
        if (expected <= 0) return SizeCheck::InRange;
        std::int64_t const actual = file_size(path);
        if (actual < 0 || actual == expected) return SizeCheck::InRange;
        d.emit(1, item.orig_url + " is " + std::to_string(actual)
                      + " bytes on disk but the manifest says " + std::to_string(expected)
                      + "; fetching it again");
        std::error_code ec;
        std::filesystem::remove(native(to_path(path)), ec);
        if (ec) {
            d.emit(1, "cannot remove " + path + " before fetching it again: " + describe(ec));
            return SizeCheck::RemoveFailed;
        }
        return SizeCheck::Removed;
    };

    // -- 1. resolve --------------------------------------------------------
    // One freshness decision for the whole batch; see `getFiles()`.
    ErrorCode const ensure_code = d.ensure_manifests_for_entries(cancel);
    for (FileRequest const& request : requests)
    {
        if (d.stop_requested(cancel)) throw Error(ErrorCode::Cancelled, "download cancelled");
        std::string nsfid;
        try
        {
            nsfid = Impl::nsfid_from_input(request.nsfid);
            NsciRow row = d.resolve(nsfid, cancel);
            std::string orig = row.orig_url;
            if (orig.empty()) orig = Impl::orig_url_of(nsfid);
            items.push_back(Item{nsfid, orig, std::move(row), request.target_path});
        }
        catch (Error const& error)
        {
            // Cancellation is not a per-file failure: the whole batch is over.
            if (error.code() == ErrorCode::Cancelled) throw;
            ErrorCode const code = (error.code() == ErrorCode::NotFound &&
                                    ensure_code != ErrorCode::Ok)
                                       ? ensure_code
                                       : error.code();
            if (!nsfid.empty()) result.failures[nsfid] = code;
            if (d.options.fail_fast) throw;
        }
    }

    // -- 2. group by torrent ----------------------------------------------
    std::map<std::string, std::vector<std::size_t>> groups;
    for (std::size_t i = 0; i < items.size(); ++i) groups[items[i].row.torrenthash].push_back(i);

    int const files_total = int(items.size());
    int files_done = 0;
    std::int64_t bytes_total = 0;
    std::int64_t bytes_done = 0;
    std::int64_t reported_bytes = 0;
    std::chrono::steady_clock::time_point report_time = std::chrono::steady_clock::now();
    std::int64_t report_bytes = 0;
    double report_rate = 0.0;

    // The engine owns upload metering, and the daily cap has to be enforced
    // while the client is downloading too — not only while it seeds. This is
    // the cheap tick that folds the session's upload delta into the persisted
    // counter, so it rides along with progress reporting.
    auto tick = [&] {
        try
        {
            d.engine->service_upload_budget();
        }
        catch (Error const&)
        {
            // Budget bookkeeping must never fail a download.
        }
    };

    auto report = [&](std::string const& current) {
        tick();
        if (!on_progress) return;
        std::chrono::steady_clock::time_point const now = std::chrono::steady_clock::now();
        double const elapsed = std::chrono::duration<double>(now - report_time).count();
        if (elapsed >= 0.1)
        {
            std::int64_t const delta = bytes_done - report_bytes;
            if (delta >= 0) report_rate = double(delta) / elapsed;
            report_time = now;
            report_bytes = bytes_done;
        }
        Progress progress;
        progress.files_done = files_done;
        progress.files_total = files_total;
        progress.bytes_done = std::max(bytes_done, reported_bytes);
        reported_bytes = progress.bytes_done;
        progress.bytes_total = std::max(bytes_total, progress.bytes_done);
        progress.current_nsfid = current;
        progress.rate = report_rate;
        d.engine->fill_aggregate(progress);
        // Delivered on the dispatcher thread: the poller must not wait for a
        // launcher that repaints synchronously.
        d.report_progress(std::move(progress), on_progress);
    };

    // -- 3. and 4. obtain every torrent and map entries to file indexes ----
    // Both steps now run for the whole batch before anything is polled. The
    // poller needs every group up front so it can hold several torrents in
    // flight: doing this per group inside one loop is what used to make the
    // download one torrent at a time, so wall time was the sum of all of them
    // and the progress bar only moved when a torrent finished.
    struct PlanEntry {
        std::size_t item = 0;   // index into `items`
        std::int64_t size = 0;  // payload bytes this file is worth
    };
    struct GroupPlan {
        std::string torrenthash;
        std::vector<PlanEntry> downloadable;
    };

    // Parallel to `wait_groups`, so outcome `g` belongs to `plans[g]`.
    std::vector<WaitGroup> wait_groups;
    std::vector<GroupPlan> plans;

    for (auto const& group : groups)
    {
        std::string const& hash = group.first;
        std::vector<std::size_t> const& indexes = group.second;

        if (d.stop_requested(cancel)) throw Error(ErrorCode::Cancelled, "download cancelled");

        std::int64_t const bytes_done_base = bytes_done;
        std::int64_t const bytes_total_base = bytes_total;
        std::int64_t direct_total = 0;
        std::int64_t direct_high = 0;
        std::int64_t direct_reported = -1;
        std::string const current_nsfid = items[indexes.front()].nsfid;
        auto direct_progress = [&](std::int64_t done, std::int64_t total) {
            if (total > 0 && direct_total == 0) {
                direct_total = total;
                bytes_total += total;
            }
            if (done < 0) done = 0;
            if (total > 0 && done > total) done = total;
            if (done < direct_high) done = direct_high;
            direct_high = done;
            bytes_done = bytes_done_base + done;
            if (bytes_total < bytes_done) bytes_total = bytes_done;
            bool const final = total > 0 && done >= total;
            if (!final && direct_reported >= 0 && done - direct_reported < 64 * 1024) return;
            direct_reported = done;
            report(current_nsfid);
        };

        Obtained obtained;
        try
        {
            Item const& first = items[indexes.front()];
            Target target;
            target.hash = hash;
            target.nsfid = first.nsfid;
            target.rel_path = first.row.rel_path;
            target.orig_url = first.orig_url;
            obtained = d.obtain(target, {}, cancel, direct_progress);
        }
        catch (Error const& error)
        {
            if (error.code() == ErrorCode::Cancelled) throw;
            bytes_done = bytes_done_base;
            bytes_total = bytes_total_base;
            for (std::size_t const index : indexes)
            {
                result.failures[items[index].nsfid] = error.code();
                ++files_done;
            }
            if (d.options.fail_fast) throw;
            continue;
        }

        if (obtained.direct_file)
        {
            std::int64_t const delivered_size = file_size(obtained.local_path);
            if (delivered_size >= 0) {
                if (direct_total == 0) {
                    if (delivered_size > 0) bytes_total += delivered_size;
                } else if (delivered_size != direct_total) {
                    bytes_total += delivered_size - direct_total;
                }
                direct_total = delivered_size;
                direct_high = std::max(direct_high, delivered_size);
                bytes_done = bytes_done_base + direct_high;
                if (bytes_total < bytes_done) bytes_total = bytes_done;
                report(current_nsfid);
            }

            // A direct_file payload is one whole file, so it is checked once
            // even when several requests resolved to the same NSFID.
            bool const direct_ok = accept(items[indexes.front()], obtained.local_path);
            for (std::size_t const index : indexes)
            {
                if (!direct_ok)
                {
                    result.failures[items[index].nsfid] = ErrorCode::IntegrityFailure;
                    ++files_done;
                    continue;
                }
                FileResult file;
                file.local_path = obtained.local_path;
                file.orig_url = items[index].orig_url;
                result.files[items[index].nsfid] = std::move(file);
                ++files_done;
            }
            if (!direct_ok && d.options.fail_fast)
                throw Error(ErrorCode::IntegrityFailure,
                            obtained.local_path + " failed extra verification",
                            items[indexes.front()].orig_url, items[indexes.front()].nsfid,
                            d.store->get_revision());
            report({});
            continue;
        }

        // -- 4. map entries to file indexes, and set priorities once --------
        // Obtaining the torrent just expanded its file tree, so re-read the
        // rows: the ones gathered in step 1 predate the expansion and may not
        // carry a rel_path yet.
        for (std::size_t const index : indexes)
        {
            if (auto const refreshed = d.store->lookup(items[index].nsfid))
                items[index].row = *refreshed;
        }

        std::map<std::string, TorrentFileEntry const*> by_rel_path;
        for (TorrentFileEntry const& file : obtained.inspection.files)
        {
            if (file.pad_file || file.rel_path.empty()) continue;
            by_rel_path[file.rel_path] = &file;
        }

        WaitGroup wait_group;
        wait_group.torrenthash = hash;
        wait_group.torrent_file = d.store->torrent_path(hash);
        wait_group.save_path = d.download_dir;
        // A torrent this client already put in the session is only
        // reprioritised; adding it again would be a duplicate. `wait_for_all`
        // does both, so the decision is carried in the group.
        wait_group.already_added = d.added.find(hash) != d.added.end();

        GroupPlan plan;
        plan.torrenthash = hash;

        for (std::size_t const index : indexes)
        {
            Item& item = items[index];
            std::string const destination = d.default_local_path(item.row, item.target_path);
            item.target_path = destination;

            auto const found = by_rel_path.find(item.row.rel_path);
            if (found == by_rel_path.end())
            {
                d.emit(2, "torrent " + hash + " no longer contains " + item.row.rel_path +
                              "; refresh the manifest");
                result.failures[item.nsfid] = ErrorCode::NotFound;
                ++files_done;
                if (d.options.fail_fast)
                    throw Error(ErrorCode::NotFound,
                                "torrent " + hash + " does not contain " +
                                    item.row.rel_path + "; the manifest may be stale",
                                item.orig_url, item.nsfid, d.store->get_revision());
                continue;
            }

            // Already on disk: the whole point of a content-addressed cache.
            // The extra check still runs — a file some other tool dropped in
            // place is no evidence that its bytes are right — and a file that
            // fails it has already been deleted, so the download below
            // replaces it.
            if (path_exists(destination))
            {
                // A wrong-length file is deleted here and then fetched again
                // below. Without this, a truncated file from an interrupted run
                // stayed "done" for every later call because the cache trusted
                // the name. A file that cannot be removed must not be accepted
                // as present either: accept() would still trust it when extra
                // verification is off.
                SizeCheck const check = wrong_size(item, destination, found->second->size);
                if (check == SizeCheck::RemoveFailed)
                {
                    result.failures[item.nsfid] = ErrorCode::StorageFailure;
                    ++files_done;
                    if (d.options.fail_fast)
                        throw Error(ErrorCode::StorageFailure,
                                    "cannot remove " + destination +
                                        " before fetching it again",
                                    item.orig_url, item.nsfid, d.store->get_revision());
                    continue;
                }
                if (check == SizeCheck::InRange && accept(item, destination))
                {
                    FileResult file;
                    file.local_path = destination;
                    file.orig_url = item.orig_url;
                    file.torrenthash = hash;
                    result.files[item.nsfid] = std::move(file);
                    ++files_done;
                    continue;
                }
            }

            WantedFile request;
            request.file_index = found->second->file_index;
            request.target_path = destination;
            wait_group.wanted.push_back(std::move(request));
            plan.downloadable.push_back(PlanEntry{index, found->second->size});
            bytes_total += found->second->size;
        }

        report({});
        if (wait_group.wanted.empty()) continue;

        // The first file of the group labels the whole torrent in Progress,
        // exactly as the single-group path did.
        wait_group.nsfid = items[plan.downloadable.front().item].nsfid;
        // What this group must produce is what the caller counted as missing;
        // `bytes_total` has grown by exactly that much for this group.
        for (PlanEntry const& entry : plan.downloadable) wait_group.expected_total += entry.size;

        wait_groups.push_back(std::move(wait_group));
        plans.push_back(std::move(plan));
    }

    if (!wait_groups.empty())
    {
        std::int64_t needed = 0;
        constexpr std::int64_t kMax = std::numeric_limits<std::int64_t>::max();
        for (WaitGroup const& group : wait_groups) {
            if (group.expected_total <= 0) continue;
            if (needed > kMax - group.expected_total) {
                needed = kMax;
                break;
            }
            needed += group.expected_total;
        }
        require_free_space(d.download_dir, needed);
    }

    // -- 5. wait for every torrent from one poller -------------------------
    // One `wait_for_all` for the whole batch: it keeps up to
    // `max_parallel_torrents` groups in flight and polls all of them from this
    // thread. Several threads in `wait_for` would be wrong — each drains the
    // session's alert queue and would steal the others' alerts, leaving the
    // cache-flush wait to sit out its full budget.
    if (!wait_groups.empty())
    {
        ProgressCallback engine_progress;
        if (on_progress)
        {
            engine_progress = [&](Progress const& update) {
                tick();
                Progress progress = update;
                progress.bytes_done = std::max(progress.bytes_done, reported_bytes);
                reported_bytes = progress.bytes_done;
                progress.bytes_total = std::max(progress.bytes_total, progress.bytes_done);
                // Keep every frame on the dispatcher, like the direct-file
                // frames, so progress order matches the order it was queued.
                d.report_progress(std::move(progress), on_progress);
            };
        }
        std::vector<WaitOutcome> const outcomes = d.engine->wait_for_all(
            wait_groups, d.options.max_parallel_torrents, files_done, files_total, bytes_done,
            bytes_total, engine_progress, cancel);

        // -- 6. book the outcome of each group -----------------------------
        // Both halves of the session bookkeeping happen here, for every group,
        // before any `fail_fast` throw below. `d.added` is the only record of
        // "this client put that torrent in the session" (`wait_for_all` did the
        // adding), and a batch that aborts on its second group must not leave
        // the third and later groups in the session with nothing tracking them:
        // the next call would try to add them again and libtorrent would reject
        // the duplicates. A torrent that failed is removed for the same reason
        // the old per-group loop removed it — a stalled or cancelled torrent
        // should not keep hogging the session, and must not poison later work.
        for (std::size_t g = 0; g < wait_groups.size(); ++g)
        {
            std::string const& hash = wait_groups[g].torrenthash;
            WaitOutcome const& outcome = outcomes[g];
            bool const in_session = outcome.added || wait_groups[g].already_added;

            if (outcome.code == ErrorCode::Ok)
            {
                if (outcome.added) d.added.insert(hash);
                continue;
            }

            d.added.erase(hash);
            // remove() is idempotent, so calling it for a group that never made
            // it into the session costs nothing but tells the engine nothing
            // new; skipping it keeps the "nothing was added" case honest.
            if (in_session) d.engine->remove(hash);
        }

        for (std::size_t g = 0; g < wait_groups.size(); ++g)
        {
            std::string const& hash = wait_groups[g].torrenthash;
            WaitOutcome const& outcome = outcomes[g];

            if (outcome.code != ErrorCode::Ok)
            {
                for (PlanEntry const& entry : plans[g].downloadable)
                {
                    Item const& item = items[entry.item];
                    if (result.files.find(item.nsfid) != result.files.end()) continue;
                    result.failures[item.nsfid] = outcome.code;
                    ++files_done;
                }
                if (d.options.fail_fast)
                    throw Error(outcome.code, outcome.message);
                continue;
            }

            std::int64_t group_bytes = 0;
            for (PlanEntry const& entry : plans[g].downloadable)
            {
                Item& item = items[entry.item];
                if (!path_exists(item.target_path))
                {
                    // The engine only reports completion once the payload is
                    // being written, so a missing file means the disk lied or
                    // something else removed it: report it instead of claiming
                    // success.
                    result.failures[item.nsfid] = ErrorCode::DownloadFailed;
                    ++files_done;
                    if (d.options.fail_fast)
                        throw Error(ErrorCode::DownloadFailed,
                                    "libtorrent reported completion but " + item.target_path +
                                        " is missing",
                                    item.orig_url, item.nsfid, d.store->get_revision());
                    continue;
                }
                // The torrent proved the bytes are the ones its own metadata
                // describes; this is the independent second opinion.
                if (!accept(item, item.target_path))
                {
                    result.failures[item.nsfid] = ErrorCode::IntegrityFailure;
                    ++files_done;
                    if (d.options.fail_fast)
                        throw Error(ErrorCode::IntegrityFailure,
                                    item.target_path + " failed extra verification",
                                    item.orig_url, item.nsfid, d.store->get_revision());
                    continue;
                }
                FileResult file;
                file.local_path = item.target_path;
                file.orig_url = item.orig_url;
                file.torrenthash = hash;
                result.files[item.nsfid] = std::move(file);
                ++files_done;
                group_bytes += entry.size;
            }
            bytes_done += group_bytes;
            report({});
        }
    }

    report({});
    return result;
}

BatchResult Client::fetchFiles(std::vector<std::string> const& orig_urls,
                               ProgressCallback const& on_progress,
                               CancellationToken const& cancel,
                               std::vector<std::string> const& version_metadata_ids)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    std::vector<FileRequest> requests;
    requests.reserve(orig_urls.size());
    for (std::string const& url : orig_urls)
    {
        // Resolve first: `downloadFiles()` works on NSFIDs, and a bad URL must
        // be reported as a per-file failure rather than aborting the batch.
        std::string nsfid;
        try
        {
            nsfid = Impl::nsfid_of(url);
        }
        catch (Error const&)
        {
            continue;
        }
        FileRequest request;
        request.nsfid = nsfid;
        requests.push_back(std::move(request));
    }

    return downloadFiles(requests, on_progress, cancel, version_metadata_ids);
}

// ---------------------------------------------------------------------------
// Seeding
// ---------------------------------------------------------------------------

namespace {

/** Turns the engine's numeric classification into the public `state` string. */
char const* seed_state_name(int state)
{
    switch (state)
    {
    case 0: return "checking";
    case 1: return "downloading";
    case 2: return "seeding";
    case 3: return "finished";
    case 4: return "stalled";
    case 5: return "error";
    default: return "unknown";
    }
}

SeedStatus to_seed_status(detail::TorrentSeedState const& in)
{
    SeedStatus out;
    out.torrenthash = in.torrenthash;
    out.name = in.name;
    out.state = seed_state_name(in.state);
    out.progress = in.progress;
    out.total_size = in.total_size;
    out.total_done = in.total_done;
    out.total_upload = in.total_upload;
    out.total_download = in.total_download;
    out.upload_rate = in.upload_rate;
    out.download_rate = in.download_rate;
    out.num_peers = in.num_peers;
    out.num_seeds = in.num_seeds;
    out.num_complete = in.num_complete;
    return out;
}

} // anonymous namespace

std::string Client::seedTorrent(std::string const& torrent_file, std::string const& save_path,
                                std::string const& content_path)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    if (torrent_file.empty())
        throw Error(ErrorCode::InvalidArgument, "torrent_file must not be empty");

    // A NodeStone torrent flow gives the caller a .torrent path; a caller that
    // only has the hash can hand us the cached copy by name too.
    std::string path = torrent_file;
    if (!path_exists(path) && torrent_file.size() == 64)
    {
        std::string const cached = d.store->torrent_path(torrent_file);
        if (path_exists(cached)) path = cached;
    }

    bool resumed = false;
    std::string const hash = d.engine->seed(path, save_path, content_path, &resumed);
    d.added.insert(hash);
    d.emit(0, "seeding torrent " + hash + " from " + path +
                  (resumed ? " (resumed)" : ""));
    return hash;
}

SeedStatus Client::seedStatus(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    // A seeding-only process never reaches the download tick, so this is where
    // its uploaded bytes are sampled. Without it the daily allowance would read
    // as untouched no matter how much this client uploaded.
    d.engine->service_upload_budget();
    return to_seed_status(d.engine->seed_status(torrenthash));
}

void Client::pauseSeed(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    d.engine->pause_seed(torrenthash);
}

void Client::resumeSeed(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    d.engine->resume_seed(torrenthash);
}

SeedStatus Client::serviceSeed(std::string const& torrenthash, int run_for_ms)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    SeedStatus status = to_seed_status(d.engine->seed_service(torrenthash, run_for_ms));
    // The seeding daemon loop is the only tick a seed-only client has, so the
    // upload meter is advanced here as well as on the download path.
    d.engine->service_upload_budget();
    return status;
}

void Client::stopSeed(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    d.engine->remove(torrenthash);
    d.added.erase(torrenthash);
    d.emit(0, "stopped seeding torrent " + torrenthash);
}

SeedPlan Client::planSeed(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    if (torrenthash.empty())
        throw Error(ErrorCode::InvalidArgument, "planSeed needs a torrenthash");
    // The cached .torrent is the only record of the torrent's file tree, so a
    // hash whose torrent was never downloaded has no layout to describe.
    std::string const torrent_file = d.store->torrent_path(torrenthash);
    if (!path_exists(torrent_file))
        throw Error(ErrorCode::NotFound,
                    "no cached torrent for " + torrenthash + "; download it first");
    return detail::build_seed_plan(d.engine->inspect(torrent_file), d.download_dir);
}

std::string Client::seedDownloaded(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    // `planSeed()` re-takes the same recursive mutex, rejects an empty hash and
    // produces the content path the seeding layout contract calls for.
    SeedPlan const plan = planSeed(torrenthash);
    // Like `seedTorrent()`, trust the hash the engine computed from the torrent
    // itself rather than the one the caller passed in.
    bool resumed = false;
    std::string const seeded =
        d.engine->seed(d.store->torrent_path(torrenthash), {}, plan.content_path, &resumed);
    d.added.insert(seeded);
    d.emit(0, "seeding downloaded torrent " + seeded + " from " + plan.content_path +
                  (resumed ? " (resumed)" : ""));
    return seeded;
}

// ---------------------------------------------------------------------------
// Upload budget
// ---------------------------------------------------------------------------

void Client::setUploadLimits(UploadLimits const& limits)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    // The engine owns enforcement, including rejecting a negative value, so
    // nothing is re-validated here: a second opinion would only invent a
    // different message for the same argument.
    d.engine->set_upload_limits(limits);
}

UploadLimits Client::uploadLimits() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    if (!d.engine) return d.options.upload_limits;
    return d.engine->upload_limits();
}

void Client::setUploadPolicy(UploadPolicy const& policy)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    // The engine owns enforcement, including the pause/resume of torrents that
    // are already seeding, so nothing is re-validated here.
    d.engine->set_upload_policy(policy);
    d.emit(0, "upload policy updated");
}

UploadPolicy Client::uploadPolicy() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    if (!d.engine) return UploadPolicy{};
    return d.engine->upload_policy();
}

void Client::setNetworkCost(NetworkCost cost)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
    d.engine->set_network_cost(cost);
    d.emit(0, std::string("network cost is now ") + network_cost_name(cost));
}

NetworkCost Client::networkCost() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    if (!d.engine) return NetworkCost::Unknown;
    return d.engine->network_cost();
}

std::int64_t Client::uploadedToday() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    if (!d.engine) return 0;
    return d.engine->uploaded_today();
}

std::int64_t Client::remainingDailyUpload() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);

    UploadLimits const limits = d.engine ? d.engine->upload_limits() : d.options.upload_limits;
    if (limits.daily_limit <= 0) return -1;

    std::int64_t const used = d.engine ? d.engine->uploaded_today() : 0;
    return used >= limits.daily_limit ? 0 : limits.daily_limit - used;
}

// ---------------------------------------------------------------------------
// Manifest listing
// ---------------------------------------------------------------------------

namespace {

/** Pulls the `dn` (display name) out of a magnet link, percent-decoded. */
std::string magnet_display_name(std::string const& magnet)
{
    std::string const key = "dn=";
    auto const at = magnet.find(key);
    if (at == std::string::npos) return {};
    std::size_t start = at + key.size();
    std::size_t end = magnet.find('&', start);
    std::string raw = magnet.substr(start, end == std::string::npos ? std::string::npos : end - start);
    // Percent-decode; display names are plain ASCII in practice but a stray
    // %20 should not leak into the listing.
    std::string out;
    out.reserve(raw.size());
    for (std::size_t i = 0; i < raw.size(); ++i)
    {
        if (raw[i] == '%' && i + 2 < raw.size())
        {
            auto hex = [](char c) -> int {
                if (c >= '0' && c <= '9') return c - '0';
                if (c >= 'a' && c <= 'f') return c - 'a' + 10;
                if (c >= 'A' && c <= 'F') return c - 'A' + 10;
                return -1;
            };
            int const hi = hex(raw[i + 1]);
            int const lo = hex(raw[i + 2]);
            if (hi >= 0 && lo >= 0)
            {
                out.push_back(static_cast<char>(hi * 16 + lo));
                i += 2;
                continue;
            }
        }
        if (raw[i] == '+') { out.push_back(' '); continue; }
        out.push_back(raw[i]);
    }
    return out;
}

} // namespace

namespace detail {

bool manifest_is_stale(int ttl_seconds, bool has_manifest, std::int64_t fetched_at,
                       std::int64_t now)
{
    // A negative TTL is the opt-out: the manifest only changes when the caller
    // says so. Checked before anything else, because "no manifest" would
    // otherwise force a fetch the caller explicitly disabled.
    if (ttl_seconds < 0) return false;
    // Nothing to trust, however recent the (absent) fetch looks.
    if (!has_manifest) return true;
    // A cached manifest restored without its timestamp cannot be dated; using
    // it would mean trusting a body of unknown age forever.
    if (fetched_at <= 0) return true;
    // TTL 0 is "always stale": the caller wants every lookup that may reach the
    // network to see a freshly verified manifest.
    if (ttl_seconds == 0) return true;
    return (now - fetched_at) >= ttl_seconds;
}

std::int64_t manifest_retry_delay(int ttl_seconds)
{
    // The delay follows the TTL so a fast-changing namespace retries quickly,
    // but a TTL below the floor is indistinguishable from "always stale", and
    // retrying that often against a dead source is what the floor prevents.
    std::int64_t const requested = ttl_seconds > 0 ? ttl_seconds : kManifestRetryFloorSeconds;
    std::int64_t const floored = std::max(requested, kManifestRetryFloorSeconds);
    return std::min(floored, kManifestRetryCeilingSeconds);
}

} // namespace detail

std::vector<TorrentListing> Client::listTorrents()
{
    return listTorrents(CancellationToken{});
}

std::vector<TorrentListing> Client::listTorrents(CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    // Listing reads the union of the loaded manifests, so it goes through the
    // same freshness rule as a lookup: a cached manifest older than the TTL is
    // refreshed first, and an unreachable source falls back to it.
    d.ensure_manifest_fresh(cancel);

    std::vector<TorrentListing> out;
    Manifest const manifest = d.union_manifest();
    out.reserve(manifest.torrents.size());

    for (auto const& entry : manifest.torrents)
    {
        std::string const& hash = entry.first;
        TorrentListing listing;
        listing.torrenthash = hash;

        Delivery const& delivery = entry.second.delivery;
        switch (delivery.kind)
        {
        case Delivery::Kind::Integrated:
            listing.delivery_kind =
                delivery.integrated_type == "raw_file" ? "raw_file" : "integrated";
            break;
        case Delivery::Kind::Url: listing.delivery_kind = "url"; break;
        case Delivery::Kind::Magnetic: listing.delivery_kind = "magnetic"; break;
        }

        if (!delivery.urls.empty()) listing.torrent_url = delivery.urls.front();
        listing.magnet = delivery.magnet;
        listing.name = magnet_display_name(delivery.magnet);
        listing.total_size = -1;

        out.push_back(std::move(listing));
    }

    d.emit(0, "listed " + std::to_string(out.size()) + " torrents from manifest revision " +
                  std::to_string(manifest.revision));
    return out;
}

// ---------------------------------------------------------------------------
// Housekeeping
// ---------------------------------------------------------------------------

void Client::prune()
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    // Re-apply what the providers still publish first, so the sweep below runs
    // against the union rather than against whatever a single provider last
    // wrote. This is also where direct-file bookkeeping nobody references any
    // more is dropped — the payloads themselves belong to the launcher and are
    // never deleted here.
    d.apply_store_state();

    std::set<std::string> const known = [&] {
        std::set<std::string> set;
        for (std::string const& hash : d.store->torrent_hashes()) set.insert(hash);
        return set;
    }();

    std::int64_t removed = 0;
    for (std::string const& path : list_directory(d.store->torrents_dir()))
    {
        std::string const name = file_name(path);
        if (!ends_with(name, ".torrent")) continue;
        std::string const hash = name.substr(0, name.size() - 8);
        if (known.find(hash) != known.end()) continue;
        if (remove_file(path))
        {
            ++removed;
            d.emit(0, "pruned stale torrent " + hash);
        }
    }
    if (removed > 0) d.emit(0, "pruned " + std::to_string(removed) + " torrent file(s)");
}

std::int64_t Client::cacheSize() const
{
    Impl const& d = *m_impl;

    std::int64_t total = 0;
    std::function<void(std::string const&)> walk = [&](std::string const& dir) {
        // `list_directory()` returns absolute paths, so recurse on them as-is.
        for (std::string const& path : list_directory(dir))
        {
            if (is_directory(path))
            {
                walk(path);
                continue;
            }
            std::int64_t const size = file_size(path);
            if (size > 0) total += size;
        }
    };
    walk(d.store_root);
    return total;
}

void Client::shutdown()
{
    Impl& d = *m_impl;
    bool const first = !d.shutting_down.exchange(true, std::memory_order_acq_rel);
    if (first)
    {
        {
            // In-flight calls hold this lock for their whole blocking loop.
            // They see `shutting_down` through their cancellation polling and
            // release it; waiting here is what guarantees none is still using
            // the engine or callbacks when the lock finally returns.
            std::unique_lock<std::recursive_mutex> guard(d.mutex);
            if (!d.shut_down)
            {
                d.shut_down = true;
                d.added.clear();
                // Client::create can fail before the engine exists and the
                // destructor then unwinds through here, so check it.
                if (d.engine)
                {
                    try
                    {
                        d.engine->stop();
                    }
                    catch (...)
                    {
                        // Shutting down must not throw; state flushing is
                        // best-effort.
                    }
                }
            }
        }
        // Join callbacks without holding `mutex`: a callback that calls back
        // into the client can then acquire the lock, observe `shutting_down`
        // and fail fast instead of deadlocking the join.
        d.callbacks.stop();
        {
            std::lock_guard<std::mutex> lock(d.shutdown_mutex);
            d.shutdown_done.store(true, std::memory_order_release);
        }
        d.shutdown_cv.notify_all();
        return;
    }

    // A callback running on the dispatcher cannot wait for its own thread to
    // be joined by the shutdown it is observing.
    if (d.callbacks.on_thread()) return;
    std::unique_lock<std::mutex> lock(d.shutdown_mutex);
    d.shutdown_cv.wait(lock, [&d] {
        return d.shutdown_done.load(std::memory_order_acquire);
    });
}

void Client::flushCallbacks() { m_impl->flush_callbacks(); }

void Client::setLogCallback(LogCallback callback)
{
    std::lock_guard<std::mutex> guard(m_impl->log_mutex);
    m_impl->log = std::move(callback);
}

namespace {

/**
 * One line describing which trust sources contributed.
 *
 * A verify failure cannot be diagnosed without it: a profile that did not load
 * and a store that merely holds fewer roots both look like "no anchors".
 */
std::string trust_anchor_summary(TrustAnchorReport const& report)
{
    TrustAnchorCounts const& c = report.counts;
    std::string out = "system trust store, ";
    out += std::to_string(c.default_paths + c.machine_root + c.user_root + c.ca_bundle +
                          c.dll_bundle + c.ssl_cert_file);
    out += " anchor(s): default paths ";
    out += c.default_paths_ok ? "found" : "missing";
    out += " (";
    out += std::to_string(c.default_paths);
    out += ")";
#ifdef _WIN32
    out += ", machine ROOT ";
    if (c.machine_root_opened) {
        out += std::to_string(c.machine_root);
        out += " of ";
        out += std::to_string(c.machine_root_seen);
    } else {
        out += "unavailable (error ";
        out += std::to_string(c.machine_root_error);
        out += ")";
    }
    out += ", user ROOT ";
    if (c.user_root_opened) {
        out += std::to_string(c.user_root);
        out += " of ";
        out += std::to_string(c.user_root_seen);
    } else {
        out += "unavailable (error ";
        out += std::to_string(c.user_root_error);
        out += ")";
    }
#endif
    if (!report.ca_bundle_path.empty()) {
        out += ", NODESTONE_CA_BUNDLE ";
        out += report.ca_bundle_path;
    }
    if (!report.dll_bundle_path.empty()) {
        out += ", module bundle ";
        out += report.dll_bundle_path;
    }
    if (!report.ssl_cert_file_path.empty()) {
        out += ", SSL_CERT_FILE ";
        out += report.ssl_cert_file_path;
    }
    return out;
}

} // namespace

std::string Client::diagnostics() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);

    std::string out;
    out += "Nodestone SDK ";
    out += NODESTONE_SDK_VERSION_STRING;
    out += "\n  NCP version:   ";
    out += NODESTONE_NCP_VERSION;
    out += "\n  libtorrent:    ";
    out += TorrentEngine::libtorrent_version();
    // A verify failure cannot be diagnosed without knowing which sources were
    // consulted: a profile that did not load and a store that merely holds fewer
    // roots both look like "no anchors", and they need different fixes.
    out += "\n  TLS:           ";
    out += trust_anchor_summary(d.http.trustAnchors());
    out += "\n  proxy:         ";
    out += proxy_status_summary();
    // The engine (web seeds) reads the same variables but keeps its own
    // setting, so a report that showed only the HTTP client's proxy would
    // claim the download is proxied while the bytes come from a direct
    // connection — or the other way round.
    out += "\n  web seed proxy: ";
    if (d.engine) {
        out += d.engine->proxy_summary();
        if (std::string const& problem = d.engine->proxy_problem(); !problem.empty()) {
            out += " (configured proxy unused: ";
            out += problem;
            out += ")";
        }
    } else {
        out += "none (engine not running)";
    }
    // Both of these change where bytes come from, so a bug report that omits
    // them cannot be reasoned about: "the download is slow" and "the download
    // never started" have different causes depending on the filter.
    out += "\n  web seeds:     ";
    out += std::to_string(d.options.max_web_seed_connections);
    out += " connection(s) per torrent";
    out += "\n  source filter: ";
    out += source_filter_name(d.options.source_filter);
    // Both new limits decide how a slow batch behaves rather than where the
    // bytes come from, but a report that omits them cannot distinguish "it gave
    // up after 30 s" from "it never tried": 0 here means the check is off.
    out += "\n  stall timeout: ";
    if (d.options.stall_timeout_seconds > 0)
    {
        out += std::to_string(d.options.stall_timeout_seconds);
        out += "s without payload progress";
    }
    else
    {
        out += "disabled";
    }
    out += "\n  parallel:      ";
    if (d.options.max_parallel_torrents > 0)
        out += std::to_string(d.options.max_parallel_torrents);
    else
        out += "no limit";
    out += " torrent(s) at a time";
    // A metered link changes what the SDK refuses to do, so a report that omits
    // it cannot explain "seeding stopped by itself".
    out += "\n  upload policy: ";
    if (d.engine)
    {
        UploadPolicy const policy = d.engine->upload_policy();
        out += policy.seed_on_metered ? "seeding on metered links allowed" : "seeding on metered links refused";
        out += policy.upload_while_downloading ? ", uploads during download allowed" : ", uploads during download refused";
        out += policy.detect_network_cost ? ", cost detection on" : ", cost detection off";
        out += "\n  network cost:  ";
        out += network_cost_name(d.engine->network_cost());
        out += " (policy paused ";
        out += std::to_string(d.engine->policy_paused_count());
        out += " torrent(s))";
    }
    else
    {
        out += "engine not running";
    }
    out += "\n  cache dir:     ";
    out += d.store_root;
    out += "\n  download dir:  ";
    out += d.download_dir;
    out += "\n  revision:      ";
    out += std::to_string(d.store->get_revision());

    // Manifest freshness decides whether a lookup answers from cache or
    // reaches the network, which is the first thing to know when entries look
    // stale or a launch stalls.
    out += "\n  manifest TTL:  ";
    if (d.options.manifest_ttl_seconds < 0)
        out += "manual refresh only";
    else
    {
        out += std::to_string(d.options.manifest_ttl_seconds);
        out += "s";
    }
    std::int64_t const now = now_seconds();
    out += "\n  last refresh:  ";
    if (d.last_attempt_at <= 0)
        out += "never attempted";
    else
    {
        std::int64_t const age = now - d.last_attempt_at;
        out += std::to_string(age > 0 ? age : 0);
        out += "s ago";
    }
    out += "\n  refresh retry: ";
    if (now >= d.refresh_retry_after)
        out += "not scheduled";
    else
    {
        out += "in ";
        out += std::to_string(d.refresh_retry_after - now);
        out += "s";
    }

    out += "\n  providers:     ";
    out += std::to_string(d.providers.size());
    for (std::size_t i = 0; i < d.providers.size(); ++i)
    {
        ProviderState const& state = d.providers[i];
        out += "\n    [";
        out += std::to_string(i);
        out += "] namespace ";
        out += state.provider.namespace_id;
        out += ", revision ";
        out += std::to_string(state.revision);
        out += state.has_manifest ? ", manifest loaded" : ", no manifest";
        if (state.has_manifest)
        {
            if (state.fetched_at > 0)
            {
                std::int64_t const age = now - state.fetched_at;
                out += ", fetched ";
                out += std::to_string(age > 0 ? age : 0);
                out += "s ago";
            }
            else
            {
                out += ", fetch time unknown";
            }
        }
        if (!state.last_error.empty())
        {
            out += ", last error: ";
            out += state.last_error;
        }
        out += "\n        sources: ";
        for (std::size_t j = 0; j < state.provider.urls.size(); ++j)
        {
            if (j > 0) out += ", ";
            out += state.provider.urls[j];
        }
        out += "\n        public keys: ";
        out += std::to_string(state.provider.minisign_keys.size());
    }

    Manifest const manifest = d.union_manifest();
    if (d.has_manifest())
    {
        out += "\n  manifest:      revision ";
        out += std::to_string(manifest.revision);
        out += " (generated ";
        out += manifest.generate_date;
        out += " by ";
        out += manifest.generated_by;
        out += ")\n  torrents:      ";
        out += std::to_string(manifest.torrents.size());
        out += " (";
        bool first_hash = true;
        for (auto const& torrent : manifest.torrents)
        {
            if (!first_hash) out += ", ";
            out += torrent.first;
            first_hash = false;
        }
        out += ")";
        out += "\n  direct files:  ";
        out += std::to_string(manifest.direct_files.size());
        out += "\n  entries:       ";
        out += std::to_string(manifest.raw_kv.size());
        out += "\n  entry index:   ";
        out += !manifest.nsci.empty() ? manifest.nsci : std::string("inline (pre-v0.11)");
    }
    else
    {
        out += "\n  manifest:      not loaded this session";
    }

    out += "\n  upload:        ";
    if (d.engine)
    {
        UploadLimits const limits = d.engine->upload_limits();
        out += std::to_string(d.engine->uploaded_today());
        out += " bytes today, rate ";
        out += limits.rate_limit > 0 ? std::to_string(limits.rate_limit) + " B/s"
                                     : std::string("unlimited");
        out += ", daily ";
        out += limits.daily_limit > 0 ? std::to_string(limits.daily_limit) + " B"
                                      : std::string("unlimited");
    }
    else
    {
        out += "unknown (no session)";
    }

    out += "\n  state:         ";
    out += d.shut_down ? "shut down" : "running";
    return out;
}

// ---------------------------------------------------------------------------
// Construction / destruction
// ---------------------------------------------------------------------------

Client::Client() : m_impl(new Impl()) {}

std::unique_ptr<Client> Client::create(Provider const& provider, std::string const& cache_dir,
                                       std::string const& download_dir,
                                       ClientOptions const& options)
{
    // The single-provider form is the common case and stays a thin wrapper: one
    // implementation means the two entry points cannot drift apart.
    std::vector<Provider> providers;
    providers.push_back(provider);
    return create(providers, cache_dir, download_dir, options);
}

std::unique_ptr<Client> Client::create(std::vector<Provider> const& providers,
                                       std::string const& cache_dir,
                                       std::string const& download_dir,
                                       ClientOptions const& options)
{
    if (providers.empty())
        throw Error(ErrorCode::InvalidArgument,
                    "at least one provider must be registered");
    if (options.listen_port_start < 0 || options.listen_port_start > 65535 ||
        options.listen_port_end < 0 || options.listen_port_end > 65535)
        throw Error(ErrorCode::InvalidArgument,
                    "listen ports must be between 0 and 65535");
    std::set<std::string> namespaces;
    for (Provider const& provider : providers)
    {
        if (provider.namespace_id.empty())
            throw Error(ErrorCode::InvalidArgument, "provider.namespace_id must not be empty");
        if (provider.urls.empty())
            throw Error(ErrorCode::InvalidArgument, "provider '" + provider.namespace_id +
                                                        "' must list at least one source");
        if (provider.minisign_keys.empty())
            throw Error(ErrorCode::InvalidArgument, "provider '" + provider.namespace_id +
                                                        "' must list at least one public key");
        if (!namespaces.insert(provider.namespace_id).second)
            throw Error(ErrorCode::InvalidArgument, "two providers share the namespace '" +
                                                        provider.namespace_id + "'");
    }
    if (cache_dir.empty())
        throw Error(ErrorCode::InvalidArgument, "cache_dir must not be empty");
    if (download_dir.empty())
        throw Error(ErrorCode::InvalidArgument, "download_dir must not be empty");

#if defined(_WIN32)
    {
        // The cache is one SQLite database under the cache root, and SQLite's
        // Windows VFS still cannot open a path of MAX_PATH characters or more.
        // The database adds a fixed "/.nodestone/cache/nsci.db" below
        // cache_dir, so a longer root would fail much later, inside a library
        // that reports it as a corrupt cache. Say no up front instead.
        constexpr std::size_t kDatabaseTail = 25;  // "/.nodestone/cache/nsci.db"
        constexpr std::size_t kMaxPath = 260;       // MAX_PATH, terminator included
        std::error_code ec;
        std::filesystem::path const absolute = std::filesystem::absolute(to_path(cache_dir), ec);
        std::size_t const length = to_utf8(ec ? to_path(cache_dir) : absolute).size();
        if (length + kDatabaseTail >= kMaxPath)
            throw Error(ErrorCode::InvalidArgument,
                        "cache_dir is too long for the Windows cache database: " +
                            std::to_string(length) + " characters, but at most " +
                            std::to_string(kMaxPath - kDatabaseTail - 1) +
                            " fit before the database path reaches MAX_PATH");
    }
#endif

    // TLS verification now starts from the operating system's trust store, so
    // there is no ca-bundle.crt to insist on: a deployment without
    // network-level trust surfaces as SourceUnreachable from the manifest
    // fetch, with the OpenSSL reason in the error text, which is the honest
    // report.

    std::unique_ptr<Client> client(new Client());
    Impl& d = *client->m_impl;

    d.options = options;
    // The protocol's on-disk layout: everything lives under `.nodestone/`.
    d.store_root = join_path(cache_dir, ".nodestone");
    d.download_dir = download_dir;

    make_directories(d.store_root);
    make_directories(d.download_dir);

    d.store.reset(new Store(d.store_root));
    d.engine.reset(new TorrentEngine());
    d.http.set_stop_flag(&d.shutting_down);
    d.engine->set_stop_flag(&d.shutting_down);

    d.http.configure(options.user_agent, options.connect_timeout_seconds,
                     options.request_timeout_seconds,
                     std::max(options.max_manifest_bytes, options.max_torrent_bytes));

    for (Provider const& provider : providers)
    {
        ProviderState state;
        state.provider = provider;
        d.providers.push_back(std::move(state));
    }

    // Whatever the previous run verified is usable immediately, so a launch that
    // cannot reach any source still resolves yesterday's mapping.
    d.load_cached_manifests();

    std::string const state_dir =
        options.session_state_path.empty() ? join_path(d.store_root, "session")
                                           : options.session_state_path;
    d.engine->start(options, state_dir);
    // The engine enforces the budget, so the options apply as soon as the
    // session exists — before any torrent can be added.
    d.engine->set_upload_limits(options.upload_limits);

    d.emit(0, "Nodestone SDK " NODESTONE_SDK_VERSION_STRING " ready (libtorrent " +
                  TorrentEngine::libtorrent_version() + ")");
    return client;
}

void Client::setOptions(ClientOptions const& options)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    auto immutable = [](auto const& next, auto const& current, char const* name) {
        if (!(next == current))
            throw Error(ErrorCode::InvalidArgument,
                        std::string(name) + " is fixed when the client starts; it can only be "
                                             "changed by creating the client again");
    };
    // Everything the session bound at start(): the listening sockets are open,
    // the state directory is in use, and the trackers were already copied into
    // `TorrentEngine`. Silently accepting new values here would leave a caller
    // believing a change took effect.
    immutable(options.session_state_path, d.options.session_state_path, "session_state_path");
    immutable(options.listen_port_start, d.options.listen_port_start, "listen_port_start");
    immutable(options.listen_port_end, d.options.listen_port_end, "listen_port_end");
    immutable(options.extra_trackers, d.options.extra_trackers, "extra_trackers");

    if (options.upload_limits.rate_limit < 0 || options.upload_limits.daily_limit < 0)
        throw Error(ErrorCode::InvalidArgument, "upload limits cannot be negative");

    d.options = options;

    // The HTTP client keeps its own copy of the timeouts and the user agent, so
    // the two have to be reconfigured together or a settings change would only
    // reach half the traffic.
    d.http.configure(options.user_agent, options.connect_timeout_seconds,
                     options.request_timeout_seconds,
                     std::max(options.max_manifest_bytes, options.max_torrent_bytes));
    d.engine->apply_options(options);
    // Deliberately not part of `apply_options`: the daily quota is re-derived in
    // exactly one place, so a spent allowance cannot be re-enabled by accident.
    d.engine->set_upload_limits(options.upload_limits);

    d.emit(0, "options applied");
}

ClientOptions Client::options() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    return d.options;
}

SeedVersionResult Client::seedVersion(SeedVersionOptions const& options,
                                      CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    if (options.version_json.empty())
        throw Error(ErrorCode::InvalidArgument,
                    "version_json must name the version's JSON document");
    if (!path_exists(options.version_json))
        throw Error(ErrorCode::InvalidArgument,
                    "version document not found: " + options.version_json, options.version_json);

    std::string const document = read_file(options.version_json);
    VersionMetadata metadata;
    try {
        metadata = parse_version_document(document);
    }
    catch (Error const& error) {
        if (error.code() == ErrorCode::Cancelled) throw;
        throw Error(ErrorCode::InvalidArgument,
                    options.version_json + ": " + error.what(), options.version_json);
    }

    SeedVersionResult result;
    result.version_id = metadata.id;

    // -- where the version lives ------------------------------------------
    //
    // A launcher hands over `versions/<id>/<id>.json` and nothing else: the
    // assets and libraries trees are siblings of `versions/`, so the default is
    // the version directory plus the conventional neighbours. Anything the
    // launcher overrides is used as given.
    std::string const game_dir =
        options.seed_dir.empty() ? parent_path(options.version_json) : options.seed_dir;

    auto pick_dir = [](std::string const& explicit_path, std::string const& game,
                       char const* name) {
        if (!explicit_path.empty()) return explicit_path;
        std::string const candidate = join_path(game, name);
        if (is_directory(candidate)) return candidate;
        std::string const sibling = join_path(parent_path(game), name);
        if (is_directory(sibling)) return sibling;
        return candidate;
    };

    std::string const assets_dir = pick_dir(options.assets_dir, game_dir, "assets");
    std::string const libraries_dir = pick_dir(options.libraries_dir, game_dir, "libraries");

    // -- asset index -------------------------------------------------------
    //
    // Asset objects are only known through `assets/indexes/<id>.json`; without
    // it a vanilla install contributes no assets at all, which is most of the
    // file count and most of the bytes.
    std::string index_rel;
    for (MetadataFile const& file : metadata.files) {
        if (file.kind == "asset_index") {
            index_rel = file.path;
            break;
        }
    }
    if (!index_rel.empty() && !assets_dir.empty()) {
        std::string const rel = to_posix_path(index_rel);
        std::string const below = starts_with(rel, "assets/") ? rel.substr(7) : rel;
        std::string local_index;
        try {
            local_index = join_under(assets_dir, below);
        }
        catch (Error const&) {
            local_index.clear();
        }
        std::string index_text;
        if (path_exists(local_index)) {
            try {
                index_text = read_file(local_index);
            }
            catch (Error const&) {
                index_text.clear();
            }
        }
        if (index_text.empty() && options.fetch_missing_metadata &&
            !metadata.asset_index_url.empty()) {
            try {
                HttpResponse const response = d.http.get(metadata.asset_index_url, cancel);
                if (response.status >= 200 && response.status < 300) index_text = response.body;
            }
            catch (Error const& error) {
                if (error.code() == ErrorCode::Cancelled) throw;
            }
        }
        if (!index_text.empty()) {
            try {
                apply_asset_index(metadata, index_text);
            }
            catch (Error const&) {
                // A malformed index is a launcher problem, not a reason to stop
                // seeding the files that are still identifiable.
            }
        }
    }

    // -- map every file onto the installed tree ----------------------------
    struct Candidate {
        std::string orig_url;
        std::string local_path;
        std::string torrenthash;
        std::string rel_path;
        std::int64_t expected_size = -1;
    };

    auto url_rel_path = [](std::string const& url) {
        UrlParts parts;
        if (!split_url(url, parts)) return std::string();
        std::string path = to_posix_path(parts.path);
        while (!path.empty() && path.front() == '/') path.erase(path.begin());
        if (path.empty()) return std::string();
        std::string out = ascii_lower(parts.host);
        if (parts.port >= 0) out += ":" + std::to_string(parts.port);
        return out + "/" + path;
    };

    auto local_path_for = [&](MetadataFile const& file) -> std::string {
        UrlParts parts;
        std::string path;
        if (split_url(file.url, parts)) {
            path = to_posix_path(parts.path);
            while (!path.empty() && path.front() == '/') path.erase(path.begin());
        }
        // Every join below is fenced: the document naming these files comes from
        // a mirror, so a `..` segment would otherwise point the seeder at a file
        // outside the directories the caller chose to share.
        try {
            if (file.kind == "client") return join_under(game_dir, metadata.id + ".jar");
            if (file.kind == "asset_index")
                return assets_dir.empty()
                           ? std::string()
                           : join_under(assets_dir, "indexes/" + file_name(file.path));
            if (file.kind == "asset") {
                if (assets_dir.empty() || path.empty()) return std::string();
                return join_under(assets_dir, "objects/" + path);
            }
            // Libraries and natives both live under `libraries/`, and the URL path
            // already is the Maven layout, so no classifier reconstruction is
            // needed: take the path the document published.
            if (libraries_dir.empty() || path.empty()) return std::string();
            if (starts_with(path, "libraries/")) path = path.substr(10);
            return join_under(libraries_dir, path);
        }
        catch (Error const&) {
            return std::string();
        }
    };

    std::vector<Candidate> candidates;
    std::vector<std::string> unknown;
    std::size_t unknown_total = 0;
    std::size_t missing_total = 0;
    std::size_t seeded_total = 0;
    for (MetadataFile const& file : metadata.files) {
        if (file.kind == "asset_index") continue;
        if (file.url.empty()) {
            ++unknown_total;
            if (unknown.size() < 32) unknown.push_back(file.path);
            continue;
        }
        std::string const local = local_path_for(file);
        if (local.empty()) {
            ++unknown_total;
            if (unknown.size() < 32) unknown.push_back(file.path);
            continue;
        }

        // The store is what ties a URL to a torrent: `nsci_cache` holds the
        // provider-published NSFID -> (torrenthash, rel_path) mapping, and the
        // URL is how the launcher's document names the file.
        std::string nsfid;
        try {
            nsfid = Impl::nsfid_of(file.url);
        }
        catch (Error const&) {
            ++unknown_total;
            if (unknown.size() < 32) unknown.push_back(file.path);
            continue;
        }
        std::optional<NsciRow> const row = d.store->lookup(nsfid);
        if (!row || row->torrenthash.empty()) {
            ++unknown_total;
            if (unknown.size() < 32) unknown.push_back(file.path);
            continue;
        }

        Candidate candidate;
        candidate.orig_url = file.url;
        candidate.local_path = local;
        candidate.torrenthash = row->torrenthash;
        candidate.rel_path = row->rel_path.empty() ? url_rel_path(file.url) : row->rel_path;
        candidate.expected_size = file.size;
        if (candidate.rel_path.empty()) {
            ++unknown_total;
            if (unknown.size() < 32) unknown.push_back(file.path);
            continue;
        }
        candidates.push_back(std::move(candidate));
    }

    // -- one save path for all torrents ------------------------------------
    //
    // libtorrent concatenates `save_path` with each file's (possibly renamed)
    // path, so a single tree is required per torrent even though the version's
    // files are spread over `versions/`, `assets/` and `libraries/`. Their
    // common ancestor is the launcher's game directory, and every file is
    // renamed to its path below that ancestor.
    std::vector<std::string> roots{game_dir};
    if (!assets_dir.empty()) roots.push_back(assets_dir);
    if (!libraries_dir.empty()) roots.push_back(libraries_dir);

    std::string save_path = to_generic_path(roots.front());
    for (std::size_t i = 1; i < roots.size(); ++i) {
        std::string const other = to_generic_path(roots[i]);
        std::size_t n = 0;
        std::size_t const limit = std::min(save_path.size(), other.size());
        while (n < limit && save_path[n] == other[n]) ++n;
        save_path.resize(n);
    }
    if (auto const sep = save_path.find_last_of('/'); sep != std::string::npos)
        save_path.resize(sep);
    else
        save_path.clear();
    if (save_path.empty()) save_path = to_generic_path(game_dir);

    auto relative_to_save = [&](std::string const& path) {
        std::string const p = to_generic_path(path);
        std::string const root = to_generic_path(save_path);
        if (!starts_with(p, root)) return std::string();
        std::size_t skip = root.size();
        while (skip < p.size() && p[skip] == '/') ++skip;
        return p.substr(skip);
    };

    // -- group by torrent and seed -----------------------------------------
    std::map<std::string, std::vector<Candidate const*>> groups;
    for (Candidate const& candidate : candidates) groups[candidate.torrenthash].push_back(&candidate);

    for (auto const& [torrenthash, group] : groups) {
        std::string const torrent_file = d.store->torrent_path(torrenthash);
        if (!path_exists(torrent_file)) continue;

        TorrentInspection inspection;
        try {
            inspection = d.engine->inspect(torrent_file);
        }
        catch (Error const& error) {
            if (error.code() == ErrorCode::Cancelled) throw;
            continue;
        }

        std::map<std::string, int> index_of_rel_path;
        for (TorrentFileEntry const& entry : inspection.files)
            index_of_rel_path.emplace(to_posix_path(entry.rel_path), entry.file_index);

        std::vector<WantedFile> present;
        std::vector<int> absent;
        std::vector<std::string> rel_paths;
        for (Candidate const* candidate : group) {
            auto const index = index_of_rel_path.find(to_posix_path(candidate->rel_path));
            if (index == index_of_rel_path.end()) continue;

            // Only a regular file of the size the document describes counts as
            // installed. A directory or device with the same name, or a
            // truncated/wrong-size file, must be reported missing: otherwise
            // the engine checks something that cannot seed the torrent.
            bool usable = is_regular_file(candidate->local_path);
            if (usable && candidate->expected_size >= 0)
                usable = file_size(candidate->local_path) == candidate->expected_size;
            if (usable) {
                WantedFile wanted;
                wanted.file_index = index->second;
                wanted.target_path = candidate->local_path;
                present.push_back(std::move(wanted));
                rel_paths.push_back(candidate->rel_path);
            }
            else {
                absent.push_back(index->second);
                ++missing_total;
                if (result.missing.size() < 32) result.missing.push_back(candidate->rel_path);
            }
        }

        if (present.empty()) continue;

        // The engine wants paths below the save path, not absolute ones: its
        // rename map is concatenated, never resolved.
        for (WantedFile& wanted : present)
            wanted.target_path = relative_to_save(wanted.target_path);

        try {
            std::string const hash = d.engine->seed_mapped(torrent_file, save_path, present, absent);
            result.torrent_hashes.push_back(hash);
            seeded_total += rel_paths.size();
        }
        catch (Error const& error) {
            if (error.code() == ErrorCode::Cancelled) throw;
            d.emit(1, "seeding " + torrenthash + " failed: " + error.what());
        }
    }

    result.files_seeded = seeded_total;
    result.files_missing = missing_total;
    result.files_unknown = unknown_total;
    result.unknown = std::move(unknown);
    result.torrents_added = result.torrent_hashes.size();

    // Nothing matched at all: the manifest does not publish this version. That
    // is a different failure from "this install is complete", and a launcher
    // needs to be able to tell them apart, so it is an error rather than a
    // result full of zeros.
    if (result.torrents_added == 0 && result.files_seeded == 0) {
        throw Error(ErrorCode::MetadataUnavailable,
                    "the manifest publishes none of the files of " + result.version_id +
                        " (usually because the manifest covers a different Minecraft "
                        "distribution, or because this version document inherits its "
                        "files from a parent version)");
    }

    d.emit(1, "version " + result.version_id + ": seeding " +
                  std::to_string(result.files_seeded) + " files in " +
                  std::to_string(result.torrents_added) + " torrents, " +
                  std::to_string(result.files_missing) + " missing, " +
                  std::to_string(result.files_unknown) + " unknown");
    return result;
}

void Client::addProvider(Provider const& provider)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    if (provider.namespace_id.empty())
        throw Error(ErrorCode::InvalidArgument, "provider.namespace_id must not be empty");
    for (ProviderState const& state : d.providers)
    {
        if (state.provider.namespace_id == provider.namespace_id)
            throw Error(ErrorCode::InvalidArgument, "a provider with the namespace '" +
                                                        provider.namespace_id +
                                                        "' is already registered");
    }
    if (provider.urls.empty())
        throw Error(ErrorCode::InvalidArgument,
                    "provider '" + provider.namespace_id + "' must list at least one source");
    if (provider.minisign_keys.empty())
        throw Error(ErrorCode::InvalidArgument, "provider '" + provider.namespace_id +
                                                    "' must list at least one public key");

    d.providers.push_back(ProviderState{});
    ProviderState& state = d.providers.back();
    state.provider = provider;

    // Its cached state is usable right away and nothing is fetched here: the
    // next `refreshManifest()` is what talks to the new provider.
    d.load_cached_manifest(state);
    d.apply_store_state();

    d.emit(0, "provider '" + provider.namespace_id + "' registered (cached revision " +
                  std::to_string(state.revision) + ")");
}

std::vector<Provider> Client::providers() const
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);

    std::vector<Provider> out;
    out.reserve(d.providers.size());
    for (ProviderState const& state : d.providers) out.push_back(state.provider);
    return out;
}

Client::~Client()
{
    try
    {
        shutdown();
    }
    catch (...)
    {
        // Never throw from a destructor.
    }
}

} // namespace nodestone
