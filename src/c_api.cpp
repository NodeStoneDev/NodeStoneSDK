/*
 * Nodestone Client SDK — C ABI implementation.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * This file is deliberately mechanical: every entry point translates its
 * arguments into C++ types, calls the C++ API, and translates the outcome back.
 * Keeping it mechanical is what makes the bindings (Java JNI, C# P/Invoke)
 * thin and predictable.
 */

#include "nodestone/c_api.h"

#include "internal.h"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <memory>
#include <new>
#include <string>

namespace {

using namespace nodestone;

/** Copies `text` into a fixed-size, NUL-terminated UTF-8 field. */
void copy_into(char* destination, std::size_t capacity, std::string const& text)
{
    if (capacity == 0) return;
    std::size_t const length = std::min(text.size(), capacity - 1);
    std::memcpy(destination, text.data(), length);
    destination[length] = '\0';
}

/** Records a failure in the caller's error struct, when one was supplied. */
void set_error(NodestoneError* out, int code, std::string const& message,
               std::string const& orig_url = {}, std::string const& nsfid = {},
               long long local_revision = -1)
{
    if (out == nullptr) return;
    out->code = code;
    copy_into(out->message, sizeof(out->message), message);
    copy_into(out->orig_url, sizeof(out->orig_url), orig_url);
    copy_into(out->nsfid, sizeof(out->nsfid), nsfid);
    out->local_revision = local_revision;
}

void clear_error(NodestoneError* out)
{
    if (out == nullptr) return;
    out->code = NS_OK;
    out->message[0] = '\0';
    out->orig_url[0] = '\0';
    out->nsfid[0] = '\0';
    out->local_revision = -1;
}

/** Runs `body`, converting every exception into a C status code. */
template <typename Body>
int guard(NodestoneError* out, Body&& body)
{
    clear_error(out);
    try
    {
        return body();
    }
    catch (Error const& error)
    {
        set_error(out, static_cast<int>(error.code()), error.what(), error.orig_url(),
                  error.nsfid(), error.local_revision());
        return static_cast<int>(error.code());
    }
    catch (std::bad_alloc const&)
    {
        set_error(out, NS_ERROR_INTERNAL, "out of memory");
        return NS_ERROR_INTERNAL;
    }
    catch (std::exception const& error)
    {
        set_error(out, NS_ERROR_INTERNAL, error.what());
        return NS_ERROR_INTERNAL;
    }
    catch (...)
    {
        set_error(out, NS_ERROR_INTERNAL, "unknown error");
        return NS_ERROR_INTERNAL;
    }
}

/** A string the caller owns, allocated with new[] and freed by the SDK. */
char* duplicate(std::string const& text)
{
    char* out = new (std::nothrow) char[text.size() + 1];
    if (out == nullptr) return nullptr;
    std::memcpy(out, text.data(), text.size());
    out[text.size()] = '\0';
    return out;
}

/**
 * The C-facing client. The C++ `Client` cannot be exposed directly because the
 * C ABI needs a place to hang the callbacks and the cancellation bridge.
 */
struct ClientHandle {
    std::unique_ptr<Client> client;

    NodestoneLogCallback log_callback = nullptr;
    void* log_user = nullptr;

    NodestoneProgressCallback progress_callback = nullptr;
    void* progress_user = nullptr;

    std::string last_text;

    // Backing storage for the const char* fields of a NodestoneSeedStatus so a
    // caller can read them until the next seed-status call on this client.
    std::string seed_hash_text;
    std::string seed_name_text;
};

/**
 * Installs a progress callback for the duration of one call and restores the
 * previous pair on every exit path.
 *
 * Restoring by hand after `guard(...)` misses the throwing path, and the
 * consequence is not a leaked pointer but a call through one: bindings release
 * their delegate as soon as the call returns (a .NET
 * `Marshal.GetFunctionPointerForDelegate` target, a JNI global ref), so a
 * callback left installed here fires into freed memory on the next progress
 * tick.
 */
struct ProgressScope {
    ClientHandle* handle;
    NodestoneProgressCallback previous_callback;
    void* previous_user;

    ProgressScope(ClientHandle* h, NodestoneProgressCallback callback, void* user)
        : handle(h)
        , previous_callback(h->progress_callback)
        , previous_user(h->progress_user)
    {
        handle->progress_callback = callback;
        handle->progress_user = user;
    }

    ~ProgressScope()
    {
        // Progress is delivered on the client's dispatcher thread. Flush before
        // restoring the callback so no frame can arrive after the caller has
        // returned and released its delegate.
        try
        {
            handle->client->flushCallbacks();
        }
        catch (...)
        {
        }
        handle->progress_callback = previous_callback;
        handle->progress_user = previous_user;
    }

    ProgressScope(ProgressScope const&) = delete;
    ProgressScope& operator=(ProgressScope const&) = delete;
};

/** Maps a state string to a static literal, so the C struct can point at it. */
char const* seed_state_literal(std::string const& state)
{
    if (state == "checking") return "checking";
    if (state == "downloading") return "downloading";
    if (state == "seeding") return "seeding";
    if (state == "finished") return "finished";
    if (state == "stalled") return "stalled";
    if (state == "error") return "error";
    return "unknown";
}

/** Copies a C++ `SeedStatus` into the C struct, parking strings on `handle`. */
void fill_seed_status(ClientHandle& handle, NodestoneSeedStatus& out, SeedStatus const& status)
{
    handle.seed_hash_text = status.torrenthash;
    handle.seed_name_text = status.name;
    out.torrenthash = handle.seed_hash_text.c_str();
    out.name = handle.seed_name_text.c_str();
    out.state = seed_state_literal(status.state);
    out.progress = status.progress;
    out.total_size = status.total_size;
    out.total_done = status.total_done;
    out.total_upload = status.total_upload;
    out.total_download = status.total_download;
    out.upload_rate = status.upload_rate;
    out.download_rate = status.download_rate;
    out.num_peers = status.num_peers;
    out.num_seeds = status.num_seeds;
    out.num_complete = status.num_complete;
}

} // anonymous namespace

/* ------------------------------------------------------------------------- */
/* Errors                                                                     */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API const char* nodestone_error_code_name(int code)
{
    return nodestone::error_code_name(static_cast<ErrorCode>(code));
}

/* ------------------------------------------------------------------------- */
/* Options                                                                    */
/* ------------------------------------------------------------------------- */

namespace {

/*
 * The options struct has grown between releases, so its size is part of the
 * ABI: a caller compiled against an older header passes a smaller struct, and
 * touching a byte past what it declared would corrupt its stack or heap. Every
 * entry point that takes options therefore works from a size the caller states
 * (the `_ex` variants) or from this header's size (the plain ones), and never
 * reads or writes beyond it. Fields the caller's struct does not have keep
 * their documented defaults, which is exactly what a zeroed field means.
 */
std::size_t bounded_options_size(std::size_t declared)
{
    if (declared == 0) return sizeof(NodestoneOptions);
    return declared < sizeof(NodestoneOptions) ? declared : sizeof(NodestoneOptions);
}

/** Copies the caller's declared prefix into a zeroed full-size struct. */
NodestoneOptions read_options(NodestoneOptions const* in, std::size_t declared)
{
    NodestoneOptions copy{};
    if (in == nullptr) return copy;
    std::size_t const size = bounded_options_size(declared);
    std::memcpy(&copy, in, size < sizeof copy ? size : sizeof copy);
    return copy;
}

/** The documented defaults, in a struct the caller may only copy a prefix of. */
NodestoneOptions default_options()
{
    ClientOptions const defaults;
    NodestoneOptions out{};

    out.manifest_ttl_seconds = defaults.manifest_ttl_seconds;
    out.connect_timeout_seconds = defaults.connect_timeout_seconds;
    out.request_timeout_seconds = defaults.request_timeout_seconds;
    out.max_manifest_bytes = defaults.max_manifest_bytes;
    out.max_torrent_bytes = defaults.max_torrent_bytes;
    out.max_sources_to_try = defaults.max_sources_to_try;
    out.session_state_path = nullptr; /* derive from cache_dir */
    out.listen_port_start = defaults.listen_port_start;
    out.listen_port_end = defaults.listen_port_end;
    out.extra_trackers = nullptr;
    out.extra_tracker_count = 0;
    out.enable_dht = defaults.enable_dht ? NODESTONE_ON : NODESTONE_OFF;
    out.enable_lsd = defaults.enable_lsd ? NODESTONE_ON : NODESTONE_OFF;
    out.max_web_seed_connections = defaults.max_web_seed_connections;
    out.source_filter = 1 + int(defaults.source_filter);
    out.fail_fast = defaults.fail_fast ? NODESTONE_ON : NODESTONE_OFF;
    out.user_agent = nullptr; /* derive from SDK version */
    out.client_id = nullptr;
    out.stall_timeout_seconds = defaults.stall_timeout_seconds;
    out.max_parallel_torrents = defaults.max_parallel_torrents;
    out.upload_rate_limit = static_cast<int>(defaults.upload_limits.rate_limit);
    out.upload_limits.rate_limit = defaults.upload_limits.rate_limit;
    out.upload_limits.daily_limit = defaults.upload_limits.daily_limit;
    out.metadata_verification = NODESTONE_VERIFY_AUTO;
    out.metadata_base_url = nullptr;
    out.metadata_timeout_seconds = defaults.metadata_timeout_seconds;
    out.version_metadata_ids = nullptr;
    out.version_metadata_id_count = 0;
    out.web_seed_stall_timeout_seconds = defaults.web_seed_stall_timeout_seconds;
    out.web_seed_stall_rate_bytes = defaults.web_seed_stall_rate_bytes;
    out.web_seed_dwell_seconds = defaults.web_seed_dwell_seconds;
    out.web_seed_stall_limit = defaults.web_seed_stall_limit;
    return out;
}

} // namespace

extern "C" NS_C_API std::size_t nodestone_options_size(void)
{
    return sizeof(NodestoneOptions);
}

extern "C" NS_C_API void nodestone_options_init_ex(NodestoneOptions* options,
                                                   std::size_t struct_size)
{
    if (options == nullptr) return;
    NodestoneOptions const defaults = default_options();
    std::size_t const size = bounded_options_size(struct_size);
    std::memcpy(options, &defaults, size < sizeof defaults ? size : sizeof defaults);
}

extern "C" NS_C_API void nodestone_options_init(NodestoneOptions* options)
{
    nodestone_options_init_ex(options, sizeof(NodestoneOptions));
}

namespace {

/**
 * Turns the C options struct into the C++ one, starting from `base`.
 *
 * A zero numeric field means "leave it alone" so that a caller who merely
 * zero-initialised the struct still gets sane behaviour: `create` starts from
 * the documented defaults, and `set_options` starts from what the client is
 * already running, which is what makes one knob changeable without restating
 * the other twenty. The knobs whose natural "off" is 0 are spelled with the
 * NODESTONE_ON / NODESTONE_OFF / NODESTONE_SOURCE_* / NODESTONE_VERIFY_*
 * values instead, so the rule has no exceptions among them.
 */
ClientOptions to_client_options(NodestoneOptions const* in, ClientOptions base = ClientOptions{})
{
    ClientOptions out = std::move(base);
    if (in == nullptr) return out;

    if (in->manifest_ttl_seconds > 0) out.manifest_ttl_seconds = in->manifest_ttl_seconds;
    if (in->connect_timeout_seconds > 0)
        out.connect_timeout_seconds = in->connect_timeout_seconds;
    if (in->request_timeout_seconds > 0)
        out.request_timeout_seconds = in->request_timeout_seconds;
    if (in->max_manifest_bytes > 0) out.max_manifest_bytes = in->max_manifest_bytes;
    if (in->max_torrent_bytes > 0) out.max_torrent_bytes = in->max_torrent_bytes;
    if (in->max_sources_to_try > 0) out.max_sources_to_try = in->max_sources_to_try;
    if (in->session_state_path != nullptr) out.session_state_path = in->session_state_path;
    if (in->listen_port_start > 0) out.listen_port_start = in->listen_port_start;
    if (in->listen_port_end > 0) out.listen_port_end = in->listen_port_end;
    if (in->enable_dht == NODESTONE_ON) out.enable_dht = true;
    else if (in->enable_dht == NODESTONE_OFF) out.enable_dht = false;
    if (in->enable_lsd == NODESTONE_ON) out.enable_lsd = true;
    else if (in->enable_lsd == NODESTONE_OFF) out.enable_lsd = false;
    if (in->max_web_seed_connections > 0)
        out.max_web_seed_connections = in->max_web_seed_connections;
    if (in->source_filter >= 1 && in->source_filter <= 3)
        out.source_filter =
            static_cast<ClientOptions::SourceFilter>(in->source_filter - 1);
    if (in->fail_fast == NODESTONE_ON) out.fail_fast = true;
    else if (in->fail_fast == NODESTONE_OFF) out.fail_fast = false;
    if (in->user_agent != nullptr) out.user_agent = in->user_agent;
    if (in->client_id != nullptr) out.client_id = in->client_id;
    // Both knobs need a value the C side can express that the "0 = default"
    // convention would otherwise swallow: a disabled stall check and "no
    // parallelism limit". Passing a negative number means exactly that, and the
    // C++ side already speaks 0 for "off" and <= 0 for "unlimited".
    if (in->stall_timeout_seconds > 0) out.stall_timeout_seconds = in->stall_timeout_seconds;
    else if (in->stall_timeout_seconds < 0) out.stall_timeout_seconds = 0;
    if (in->max_parallel_torrents > 0) out.max_parallel_torrents = in->max_parallel_torrents;
    else if (in->max_parallel_torrents < 0) out.max_parallel_torrents = 0;
    /*
     * The structured budget wins; the historical scalar keeps working as an
     * alias so that a caller built against the older header is not silently
     * left unlimited.
     */
    if (in->upload_limits.rate_limit > 0)
        out.upload_limits.rate_limit = in->upload_limits.rate_limit;
    else if (in->upload_rate_limit > 0)
        out.upload_limits.rate_limit = in->upload_rate_limit;
    if (in->upload_limits.daily_limit > 0)
        out.upload_limits.daily_limit = in->upload_limits.daily_limit;

    if (in->metadata_verification >= NODESTONE_VERIFY_DISABLED &&
        in->metadata_verification <= NODESTONE_VERIFY_AUTO)
        out.metadata_verification =
            static_cast<MetadataVerification>(in->metadata_verification - 1);
    if (in->metadata_base_url != nullptr) out.metadata_base_url = in->metadata_base_url;
    if (in->metadata_timeout_seconds > 0)
        out.metadata_timeout_seconds = in->metadata_timeout_seconds;
    // A non-null list replaces the ids; an empty list (non-null pointer, zero
    // count) clears them, which a plain "0 = keep" rule could not express.
    if (in->version_metadata_ids != nullptr)
    {
        out.version_metadata_ids.clear();
        for (std::size_t i = 0; i < in->version_metadata_id_count; ++i)
        {
            char const* id = in->version_metadata_ids[i];
            if (id == nullptr || id[0] == '\0') continue;
            out.version_metadata_ids.push_back(id);
        }
    }
    // Same "0 = default, negative = explicitly off" contract as the stall check,
    // with the upper bounds below applied first: these values go straight into
    // libtorrent's settings_pack, and a launcher that passes a stray
    // milliseconds figure would otherwise disable the guard entirely (a stall
    // timeout of 15000 seconds is indistinguishable from "never").
    if (in->web_seed_stall_timeout_seconds > 0)
        out.web_seed_stall_timeout_seconds =
            std::min<std::int32_t>(in->web_seed_stall_timeout_seconds, 3600);
    else if (in->web_seed_stall_timeout_seconds < 0)
        out.web_seed_stall_timeout_seconds = 0;
    if (in->web_seed_stall_rate_bytes > 0)
        out.web_seed_stall_rate_bytes =
            std::min<std::int32_t>(in->web_seed_stall_rate_bytes, 1024 * 1024);
    if (in->web_seed_dwell_seconds > 0)
        out.web_seed_dwell_seconds = std::min<std::int32_t>(in->web_seed_dwell_seconds, 3600);
    if (in->web_seed_stall_limit > 0)
        out.web_seed_stall_limit = std::min<std::int32_t>(in->web_seed_stall_limit, 256);

    for (std::size_t i = 0; i < in->extra_tracker_count; ++i)
    {
        if (in->extra_trackers == nullptr) break;
        char const* tracker = in->extra_trackers[i];
        if (tracker == nullptr || tracker[0] == '\0') continue;
        out.extra_trackers.push_back(tracker);
    }
    return out;
}

Provider to_provider(NodestoneProvider const* in)
{
    if (in == nullptr)
        throw Error(ErrorCode::InvalidArgument, "provider must not be null");

    Provider out;
    if (in->namespace_id != nullptr) out.namespace_id = in->namespace_id;
    for (std::size_t i = 0; i < in->url_count; ++i)
    {
        if (in->urls == nullptr) break;
        if (in->urls[i] == nullptr) continue;
        out.urls.push_back(in->urls[i]);
    }
    for (std::size_t i = 0; i < in->key_count; ++i)
    {
        if (in->minisign_keys == nullptr) break;
        if (in->minisign_keys[i] == nullptr) continue;
        out.minisign_keys.push_back(in->minisign_keys[i]);
    }
    out.allow_legacy_signatures = in->allow_legacy_signatures != 0;
    return out;
}

/**
 * Fills a `NodestoneTorrentMeta` from the C++ one, transferring ownership.
 *
 * `torrent_file` is re-read to expose the per-file list, which the compact C++
 * `TorrentMeta` deliberately does not carry. Re-reading is cheap (a few hundred
 * kilobytes at most) and keeps the C surface self-describing.
 */
void fill_meta(NodestoneTorrentMeta& out, TorrentMeta const& meta)
{
    std::memset(&out, 0, sizeof(out));
    out.torrenthash = duplicate(meta.torrenthash);
    out.name = duplicate(meta.name);
    out.torrent_file = duplicate(meta.torrent_file);
    out.delivery_kind = duplicate(meta.delivery_kind);
    out.file_count = meta.file_count;
    out.real_file_count = meta.real_file_count;
    out.total_size = meta.total_size;
    out.from_cache = meta.from_cache ? 1 : 0;

    if (meta.torrent_file.empty()) return;

    std::vector<nodestone::detail::TorrentFileEntry> files;
    try
    {
        nodestone::detail::TorrentEngine reader;
        files = reader.inspect(meta.torrent_file).files;
    }
    catch (Error const&)
    {
        // The files are a convenience; a truncated listing must not fail the
        // whole call when the torrent itself resolved fine.
        return;
    }

    if (files.empty()) return;

    out.files = new (std::nothrow) NodestoneTorrentFile[files.size()];
    if (out.files == nullptr) return;
    out.file_array_size = files.size();

    for (std::size_t i = 0; i < files.size(); ++i)
    {
        NodestoneTorrentFile& target = out.files[i];
        std::memset(&target, 0, sizeof(target));
        target.file_index = files[i].file_index;
        target.size = files[i].size;
        target.pad_file = files[i].pad_file ? 1 : 0;
        target.rel_path = duplicate(files[i].rel_path);
        if (!files[i].orig_urls.empty()) target.orig_url = duplicate(files[i].orig_urls.front());
        if (!files[i].nsfids.empty()) target.nsfid = duplicate(files[i].nsfids.front());
    }
}

} // anonymous namespace

/* ------------------------------------------------------------------------- */
/* Result types                                                               */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API void nodestone_torrent_meta_free(NodestoneTorrentMeta* meta)
{
    if (meta == nullptr) return;
    delete[] const_cast<char*>(meta->torrenthash);
    delete[] const_cast<char*>(meta->name);
    delete[] const_cast<char*>(meta->torrent_file);
    delete[] const_cast<char*>(meta->delivery_kind);
    for (std::size_t i = 0; i < meta->file_array_size; ++i)
    {
        delete[] const_cast<char*>(meta->files[i].rel_path);
        delete[] const_cast<char*>(meta->files[i].orig_url);
        delete[] const_cast<char*>(meta->files[i].nsfid);
    }
    delete[] meta->files;
    std::memset(meta, 0, sizeof(*meta));
}

extern "C" NS_C_API void nodestone_delivery_result_free(NodestoneDeliveryResult* result)
{
    if (result == nullptr) return;
    nodestone_torrent_meta_free(&result->torrent);
    delete[] result->local_path;
    std::memset(result, 0, sizeof(*result));
}

extern "C" NS_C_API void nodestone_batch_result_free(NodestoneBatchResult* result)
{
    if (result == nullptr) return;
    for (std::size_t i = 0; i < result->file_count; ++i)
    {
        delete[] const_cast<char*>(result->files[i].nsfid);
        delete[] const_cast<char*>(result->files[i].local_path);
        delete[] const_cast<char*>(result->files[i].orig_url);
        delete[] const_cast<char*>(result->files[i].torrenthash);
    }
    delete[] result->files;
    for (std::size_t i = 0; i < result->failure_count; ++i)
        delete[] const_cast<char*>(result->failed_nsfids[i]);
    delete[] result->failed_nsfids;
    delete[] result->failed_codes;
    std::memset(result, 0, sizeof(*result));
}

namespace {

/** Converts a C++ batch into the C one, transferring ownership of the strings. */
int fill_batch(NodestoneBatchResult& out, BatchResult const& batch)
{
    std::memset(&out, 0, sizeof(out));

    if (!batch.files.empty())
    {
        out.files = new (std::nothrow) NodestoneFileResult[batch.files.size()];
        if (out.files == nullptr) return NS_ERROR_INTERNAL;
        out.file_count = batch.files.size();
        std::size_t index = 0;
        for (auto const& entry : batch.files)
        {
            NodestoneFileResult& target = out.files[index++];
            std::memset(&target, 0, sizeof(target));
            target.nsfid = duplicate(entry.first);
            target.local_path = duplicate(entry.second.local_path);
            target.orig_url = duplicate(entry.second.orig_url);
            target.torrenthash = duplicate(entry.second.torrenthash);
        }
    }

    if (!batch.failures.empty())
    {
        out.failed_nsfids = new (std::nothrow) char const*[batch.failures.size()];
        out.failed_codes = new (std::nothrow) int[batch.failures.size()];
        if (out.failed_nsfids == nullptr || out.failed_codes == nullptr) return NS_ERROR_INTERNAL;
        out.failure_count = batch.failures.size();
        std::size_t index = 0;
        for (auto const& entry : batch.failures)
        {
            out.failed_nsfids[index] = duplicate(entry.first);
            out.failed_codes[index] = static_cast<int>(entry.second);
            ++index;
        }
    }

    out.files_verified = batch.files_verified;
    out.files_unverifiable = batch.files_unverifiable;
    return NS_OK;
}

/**
 * Bridges the C progress callback (which may return non-zero to abort) and the
 * `int const*` cancel flag into the C++ cancellation token.
 */
ProgressCallback make_progress_callback(ClientHandle& handle, CancellationToken const& cancel,
                                        int const* cancel_flag)
{
    return [&handle, cancel, cancel_flag](Progress const& progress) {
        if (cancel_flag != nullptr && *cancel_flag != 0) cancel.cancel();
        if (handle.progress_callback == nullptr) return;
        NodestoneProgress converted;
        converted.files_done = progress.files_done;
        converted.files_total = progress.files_total;
        converted.bytes_done = progress.bytes_done;
        converted.bytes_total = progress.bytes_total;
        converted.current_nsfid = progress.current_nsfid.c_str();
        converted.rate = progress.rate;
        converted.upload_rate = progress.upload_rate;
        converted.download_rate = progress.download_rate;
        converted.num_peers = progress.num_peers;
        converted.num_seeds = progress.num_seeds;
        converted.torrent_count = progress.torrents;
        converted.total_upload = progress.total_upload;
        converted.total_download = progress.total_download;
        if (handle.progress_callback(&converted, handle.progress_user) != 0) cancel.cancel();
    };
}

} // anonymous namespace

/* ------------------------------------------------------------------------- */
/* Client                                                                     */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API NodestoneClient* nodestone_client_create(const NodestoneProvider* provider,
                                                             const char* cache_dir,
                                                             const char* download_dir,
                                                             const NodestoneOptions* options,
                                                             NodestoneError* out_error)
{
    /* Kept as its own entry point so that the historical error message for a
     * missing provider survives; the work is the multi-provider path. */
    if (provider == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "provider must not be null");
        return nullptr;
    }
    return nodestone_client_create_multi(provider, 1, cache_dir, download_dir, options,
                                         out_error);
}

extern "C" NS_C_API NodestoneClient* nodestone_client_create_multi(
    const NodestoneProvider* providers, size_t provider_count, const char* cache_dir,
    const char* download_dir, const NodestoneOptions* options, NodestoneError* out_error)
{
    return nodestone_client_create_multi_ex(providers, provider_count, cache_dir, download_dir,
                                            options, sizeof(NodestoneOptions), out_error);
}

extern "C" NS_C_API NodestoneClient* nodestone_client_create_ex(
    const NodestoneProvider* provider, const char* cache_dir, const char* download_dir,
    const NodestoneOptions* options, std::size_t options_size, NodestoneError* out_error)
{
    if (provider == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "provider must not be null");
        return nullptr;
    }
    return nodestone_client_create_multi_ex(provider, 1, cache_dir, download_dir, options,
                                            options_size, out_error);
}

extern "C" NS_C_API NodestoneClient* nodestone_client_create_multi_ex(
    const NodestoneProvider* providers, size_t provider_count, const char* cache_dir,
    const char* download_dir, const NodestoneOptions* options, std::size_t options_size,
    NodestoneError* out_error)
{
    clear_error(out_error);
    try
    {
        if (providers == nullptr)
            throw Error(ErrorCode::InvalidArgument, "providers must not be null");
        if (provider_count == 0)
            throw Error(ErrorCode::InvalidArgument, "at least one provider is required");
        if (cache_dir == nullptr || download_dir == nullptr)
            throw Error(ErrorCode::InvalidArgument,
                        "cache_dir and download_dir must not be null");

        std::vector<Provider> cpp_providers;
        cpp_providers.reserve(provider_count);
        for (std::size_t i = 0; i < provider_count; ++i)
            cpp_providers.push_back(to_provider(&providers[i]));

        // Read only the bytes the caller declared; a struct from an older
        // header simply leaves the newer knobs at their defaults.
        NodestoneOptions const declared = read_options(options, options_size);
        ClientOptions const cpp_options = to_client_options(&declared);

        std::unique_ptr<ClientHandle> handle(new ClientHandle());
        handle->client = Client::create(cpp_providers, cache_dir, download_dir, cpp_options);
        return reinterpret_cast<NodestoneClient*>(handle.release());
    }
    catch (Error const& error)
    {
        set_error(out_error, static_cast<int>(error.code()), error.what(), error.orig_url(),
                  error.nsfid(), error.local_revision());
    }
    catch (std::exception const& error)
    {
        set_error(out_error, NS_ERROR_INTERNAL, error.what());
    }
    catch (...)
    {
        set_error(out_error, NS_ERROR_INTERNAL, "unknown error during client creation");
    }
    return nullptr;
}

extern "C" NS_C_API void nodestone_client_destroy(NodestoneClient* client)
{
    if (client == nullptr) return;
    delete reinterpret_cast<ClientHandle*>(client);
}

extern "C" NS_C_API int nodestone_client_refresh_manifest(NodestoneClient* client,
                                                          long long* out_revision,
                                                          NodestoneError* out_error)
{
    if (client == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client must not be null");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        long long const revision = handle->client->refreshManifest();
        if (out_revision != nullptr) *out_revision = revision;
        return NS_OK;
    });
}

extern "C" NS_C_API long long nodestone_client_local_revision(NodestoneClient* client)
{
    if (client == nullptr) return -1;
    return reinterpret_cast<ClientHandle*>(client)->client->localRevision();
}

extern "C" NS_C_API int nodestone_client_add_provider(NodestoneClient* client,
                                                       const NodestoneProvider* provider,
                                                       NodestoneError* out_error)
{
    if (client == nullptr || provider == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and provider are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        handle->client->addProvider(to_provider(provider));
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_set_options(NodestoneClient* client,
                                                      const NodestoneOptions* options,
                                                      NodestoneError* out_error)
{
    return nodestone_client_set_options_ex(client, options, sizeof(NodestoneOptions), out_error);
}

extern "C" NS_C_API int nodestone_client_set_options_ex(NodestoneClient* client,
                                                         const NodestoneOptions* options,
                                                         std::size_t options_size,
                                                         NodestoneError* out_error)
{
    if (client == nullptr || options == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and options are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        // Starting from the live options is what makes a zero field "leave it
        // alone" rather than "reset it to the default" — the difference between
        // a launcher changing one knob and clobbering the other twenty.
        NodestoneOptions const declared = read_options(options, options_size);
        handle->client->setOptions(to_client_options(&declared, handle->client->options()));
        return NS_OK;
    });
}

/** Appends `text` as a JSON string literal, escaping what JSON requires. */
void append_json_string(std::string& out, std::string const& text)
{
    out.push_back('"');
    for (char const c : text)
    {
        switch (c)
        {
        case '"': out += "\\\""; break;
        case '\\': out += "\\\\"; break;
        case '\n': out += "\\n"; break;
        case '\r': out += "\\r"; break;
        case '\t': out += "\\t"; break;
        default:
            if (static_cast<unsigned char>(c) < 0x20)
            {
                char buffer[7];
                std::snprintf(buffer, sizeof(buffer), "\\u%04x", static_cast<unsigned char>(c));
                out += buffer;
            }
            else
                out.push_back(c);
        }
    }
    out.push_back('"');
}

extern "C" NS_C_API int nodestone_client_options_json(NodestoneClient* client, char** out_json,
                                                      NodestoneError* out_error)
{
    if (client == nullptr || out_json == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_json are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    *out_json = nullptr;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        ClientOptions const options = handle->client->options();
        std::string json = "{";
        json += "\"manifest_ttl_seconds\":" + std::to_string(options.manifest_ttl_seconds);
        json += ",\"connect_timeout_seconds\":" + std::to_string(options.connect_timeout_seconds);
        json += ",\"request_timeout_seconds\":" + std::to_string(options.request_timeout_seconds);
        json += ",\"stall_timeout_seconds\":" + std::to_string(options.stall_timeout_seconds);
        json += ",\"max_manifest_bytes\":" + std::to_string(options.max_manifest_bytes);
        json += ",\"max_torrent_bytes\":" + std::to_string(options.max_torrent_bytes);
        json += ",\"max_sources_to_try\":" + std::to_string(options.max_sources_to_try);
        json += ",\"session_state_path\":";
        append_json_string(json, options.session_state_path);
        json += ",\"listen_port_start\":" + std::to_string(options.listen_port_start);
        json += ",\"listen_port_end\":" + std::to_string(options.listen_port_end);
        json += ",\"extra_trackers\":[";
        for (std::size_t i = 0; i < options.extra_trackers.size(); ++i)
        {
            if (i != 0) json.push_back(',');
            append_json_string(json, options.extra_trackers[i]);
        }
        json += "],\"enable_dht\":";
        json += options.enable_dht ? "true" : "false";
        json += ",\"enable_lsd\":";
        json += options.enable_lsd ? "true" : "false";
        json += ",\"max_web_seed_connections\":";
        json += std::to_string(options.max_web_seed_connections);
        json += ",\"web_seed_stall_timeout_seconds\":";
        json += std::to_string(options.web_seed_stall_timeout_seconds);
        json += ",\"web_seed_stall_rate_bytes\":";
        json += std::to_string(options.web_seed_stall_rate_bytes);
        json += ",\"web_seed_dwell_seconds\":" + std::to_string(options.web_seed_dwell_seconds);
        json += ",\"web_seed_stall_limit\":" + std::to_string(options.web_seed_stall_limit);
        // Emitted in the same numbering `set_options()` reads: a zero field
        // means "unset" there, so reporting the raw C++ value would make a JSON
        // round-trip silently change the meaning of `Both`/`Disabled`.
        json += ",\"source_filter\":" + std::to_string(1 + int(options.source_filter));
        json += ",\"max_parallel_torrents\":" + std::to_string(options.max_parallel_torrents);
        json += ",\"upload_limits\":{\"rate_limit\":" +
                std::to_string(options.upload_limits.rate_limit) + ",\"daily_limit\":" +
                std::to_string(options.upload_limits.daily_limit) + "}";
        json += ",\"metadata_verification\":";
        json += std::to_string(1 + int(options.metadata_verification));
        json += ",\"metadata_base_url\":";
        append_json_string(json, options.metadata_base_url);
        json += ",\"metadata_timeout_seconds\":";
        json += std::to_string(options.metadata_timeout_seconds);
        json += ",\"version_metadata_ids\":[";
        for (std::size_t i = 0; i < options.version_metadata_ids.size(); ++i)
        {
            if (i != 0) json.push_back(',');
            append_json_string(json, options.version_metadata_ids[i]);
        }
        json += "],\"fail_fast\":";
        json += options.fail_fast ? "true" : "false";
        json += ",\"user_agent\":";
        append_json_string(json, options.user_agent);
        json += ",\"client_id\":";
        append_json_string(json, options.client_id);
        json += "}";

        *out_json = duplicate(json);
        if (*out_json == nullptr) return NS_ERROR_INTERNAL;
        return NS_OK;
    });
}

extern "C" NS_C_API size_t nodestone_client_provider_count(NodestoneClient* client)
{
    if (client == nullptr) return 0;
    try
    {
        return reinterpret_cast<ClientHandle*>(client)->client->providers().size();
    }
    catch (...)
    {
        return 0;
    }
}

extern "C" NS_C_API void nodestone_provider_info_free(NodestoneProviderInfo* info)
{
    if (info == nullptr) return;
    delete[] const_cast<char*>(info->namespace_id);
    if (info->urls != nullptr)
    {
        for (std::size_t i = 0; i < info->url_count; ++i)
            delete[] const_cast<char*>(info->urls[i]);
        delete[] const_cast<char**>(info->urls);
    }
    if (info->minisign_keys != nullptr)
    {
        for (std::size_t i = 0; i < info->key_count; ++i)
            delete[] const_cast<char*>(info->minisign_keys[i]);
        delete[] const_cast<char**>(info->minisign_keys);
    }
    std::memset(info, 0, sizeof(*info));
}

extern "C" NS_C_API int nodestone_client_provider_at(NodestoneClient* client, size_t index,
                                                      NodestoneProviderInfo* out_info,
                                                      NodestoneError* out_error)
{
    if (client == nullptr || out_info == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_info are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_info, 0, sizeof(*out_info));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        std::vector<Provider> const all = handle->client->providers();
        if (index >= all.size())
        {
            set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "provider index out of range");
            return NS_ERROR_INVALID_ARGUMENT;
        }
        Provider const& provider = all[index];
        out_info->namespace_id = duplicate(provider.namespace_id);
        out_info->allow_legacy_signatures = provider.allow_legacy_signatures ? 1 : 0;

        if (!provider.urls.empty())
        {
            auto** urls = new (std::nothrow) const char*[provider.urls.size()];
            if (urls == nullptr) throw std::bad_alloc();
            for (std::size_t i = 0; i < provider.urls.size(); ++i)
                urls[i] = duplicate(provider.urls[i]);
            out_info->urls = urls;
            out_info->url_count = provider.urls.size();
        }
        if (!provider.minisign_keys.empty())
        {
            auto** keys = new (std::nothrow) const char*[provider.minisign_keys.size()];
            if (keys == nullptr) throw std::bad_alloc();
            for (std::size_t i = 0; i < provider.minisign_keys.size(); ++i)
                keys[i] = duplicate(provider.minisign_keys[i]);
            out_info->minisign_keys = keys;
            out_info->key_count = provider.minisign_keys.size();
        }
        return NS_OK;
    });
}

extern "C" NS_C_API long long nodestone_client_provider_revision(NodestoneClient* client,
                                                                  const char* namespace_id)
{
    if (client == nullptr || namespace_id == nullptr) return -1;
    try
    {
        return reinterpret_cast<ClientHandle*>(client)->client->providerRevision(namespace_id);
    }
    catch (...)
    {
        return -1;
    }
}

extern "C" NS_C_API int nodestone_client_get_torrent_for_url(NodestoneClient* client,
                                                             const char* orig_url,
                                                             NodestoneDeliveryResult* out_result,
                                                             NodestoneError* out_error)
{
    if (client == nullptr || orig_url == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client, url and result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_result, 0, sizeof(*out_result));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        DeliveryResult result = handle->client->getTorrentForUrl(orig_url);
        if (result.kind() == DeliveryResult::Kind::DirectFile)
        {
            out_result->kind = 1;
            out_result->local_path = duplicate(result.localPath());
            return NS_OK;
        }
        out_result->kind = 0;
        std::memset(&out_result->torrent, 0, sizeof(out_result->torrent));
        fill_meta(out_result->torrent, result.torrent());
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_get_torrent(NodestoneClient* client,
                                                     const char* torrenthash,
                                                     const char* target_path,
                                                     NodestoneDeliveryResult* out_result,
                                                     NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, torrenthash and result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_result, 0, sizeof(*out_result));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        DeliveryResult result = handle->client->getTorrent(
            torrenthash, target_path == nullptr ? std::string() : std::string(target_path));
        if (result.kind() == DeliveryResult::Kind::DirectFile)
        {
            out_result->kind = 1;
            out_result->local_path = duplicate(result.localPath());
            return NS_OK;
        }
        out_result->kind = 0;
        std::memset(&out_result->torrent, 0, sizeof(out_result->torrent));
        fill_meta(out_result->torrent, result.torrent());
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_get_file(NodestoneClient* client, const char* orig_url,
                                                  const char* target_path,
                                                  char** out_local_path,
                                                  NodestoneError* out_error)
{
    if (client == nullptr || orig_url == nullptr || out_local_path == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, url and out_local_path are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    *out_local_path = nullptr;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        std::string const path = handle->client->getFile(
            orig_url, target_path == nullptr ? std::string() : std::string(target_path));
        *out_local_path = duplicate(path);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_get_files(NodestoneClient* client,
                                                   const char** orig_urls, size_t url_count,
                                                   NodestoneBatchResult* out_result,
                                                   NodestoneError* out_error)
{
    if (client == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_result, 0, sizeof(*out_result));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        std::vector<std::string> urls;
        urls.reserve(url_count);
        for (std::size_t i = 0; i < url_count; ++i)
        {
            if (orig_urls == nullptr || orig_urls[i] == nullptr) continue;
            urls.push_back(orig_urls[i]);
        }
        return fill_batch(*out_result, handle->client->getFiles(urls));
    });
}

extern "C" NS_C_API int nodestone_client_download_files(NodestoneClient* client,
                                                        const NodestoneFileRequest* requests,
                                                        size_t request_count,
                                                        NodestoneProgressCallback on_progress,
                                                        void* progress_user,
                                                        const int* cancel_flag,
                                                        NodestoneBatchResult* out_result,
                                                        NodestoneError* out_error)
{
    if (client == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_result, 0, sizeof(*out_result));
    auto* handle = reinterpret_cast<ClientHandle*>(client);

    ProgressScope progress_scope(handle, on_progress, progress_user);

    return guard(out_error, [&] {
        std::vector<FileRequest> converted;
        converted.reserve(request_count);
        for (std::size_t i = 0; i < request_count; ++i)
        {
            if (requests == nullptr || requests[i].nsfid_or_url == nullptr) continue;
            FileRequest request;
            request.nsfid = requests[i].nsfid_or_url;
            if (requests[i].target_path != nullptr) request.target_path = requests[i].target_path;
            converted.push_back(std::move(request));
        }

        CancellationToken cancel;
        ProgressCallback const progress = make_progress_callback(*handle, cancel, cancel_flag);
        BatchResult const batch = handle->client->downloadFiles(converted, progress, cancel);


        // `fail_fast` throws on the first failure; a partial batch still has to
        // be reported, so the callback is only cleared after the call returns.
        return fill_batch(*out_result, batch);
    });
}

extern "C" NS_C_API int nodestone_client_fetch_files(NodestoneClient* client,
                                                     const char** orig_urls, size_t url_count,
                                                     NodestoneProgressCallback on_progress,
                                                     void* progress_user, const int* cancel_flag,
                                                     NodestoneBatchResult* out_result,
                                                     NodestoneError* out_error)
{
    if (client == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_result, 0, sizeof(*out_result));
    auto* handle = reinterpret_cast<ClientHandle*>(client);

    ProgressScope progress_scope(handle, on_progress, progress_user);

    return guard(out_error, [&] {
        std::vector<std::string> urls;
        urls.reserve(url_count);
        for (std::size_t i = 0; i < url_count; ++i)
        {
            if (orig_urls == nullptr || orig_urls[i] == nullptr) continue;
            urls.push_back(orig_urls[i]);
        }

        CancellationToken cancel;
        ProgressCallback const progress = make_progress_callback(*handle, cancel, cancel_flag);
        BatchResult const batch = handle->client->fetchFiles(urls, progress, cancel);


        return fill_batch(*out_result, batch);
    });
}

/* ------------------------------------------------------------------------- */
/* Seeding                                                                    */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API void nodestone_seed_version_result_free(NodestoneSeedVersionResult* result)
{
    if (result == nullptr) return;
    delete[] result->version_id;
    for (std::size_t i = 0; i < result->torrent_hash_count; ++i)
        delete[] result->torrent_hashes[i];
    delete[] result->torrent_hashes;
    for (std::size_t i = 0; i < result->missing_count; ++i) delete[] result->missing[i];
    delete[] result->missing;
    for (std::size_t i = 0; i < result->unknown_count; ++i) delete[] result->unknown[i];
    delete[] result->unknown;
    std::memset(result, 0, sizeof(*result));
}

extern "C" NS_C_API int nodestone_client_seed_version(NodestoneClient* client,
                                                      const char* version_json,
                                                      const char* seed_dir,
                                                      int fetch_missing_metadata,
                                                      NodestoneSeedVersionResult* out_result,
                                                      NodestoneError* out_error)
{
    if (client == nullptr || version_json == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, version_json and out_result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_result, 0, sizeof(*out_result));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        SeedVersionOptions options;
        options.version_json = version_json;
        if (seed_dir != nullptr) options.seed_dir = seed_dir;
        options.fetch_missing_metadata = fetch_missing_metadata != 0;

        CancellationToken cancel;
        SeedVersionResult const seeded = handle->client->seedVersion(options, cancel);

        out_result->version_id = duplicate(seeded.version_id);
        out_result->torrents_added = seeded.torrents_added;
        out_result->files_seeded = seeded.files_seeded;
        out_result->files_missing = seeded.files_missing;
        out_result->files_unknown = seeded.files_unknown;

        auto copy_list = [](std::vector<std::string> const& from, char**& to,
                            std::size_t& count) {
            if (from.empty()) return true;
            to = new (std::nothrow) char*[from.size()];
            if (to == nullptr) return false;
            count = from.size();
            for (std::size_t i = 0; i < from.size(); ++i)
            {
                to[i] = duplicate(from[i]);
                if (to[i] == nullptr) return false;
            }
            return true;
        };
        if (!copy_list(seeded.torrent_hashes, out_result->torrent_hashes,
                       out_result->torrent_hash_count) ||
            !copy_list(seeded.missing, out_result->missing, out_result->missing_count) ||
            !copy_list(seeded.unknown, out_result->unknown, out_result->unknown_count))
            return NS_ERROR_INTERNAL;
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_seed_torrent(NodestoneClient* client,
                                                      const char* torrent_file,
                                                      const char* save_path,
                                                      const char* content_path,
                                                      char** out_torrenthash,
                                                      NodestoneError* out_error)
{
    if (client == nullptr || torrent_file == nullptr || out_torrenthash == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, torrent_file and out_torrenthash are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    *out_torrenthash = nullptr;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        std::string const hash = handle->client->seedTorrent(
            torrent_file, save_path != nullptr ? save_path : "",
            content_path != nullptr ? content_path : "");
        *out_torrenthash = duplicate(hash);
        if (*out_torrenthash == nullptr)
        {
            set_error(out_error, NS_ERROR_INTERNAL, "out of memory");
            return NS_ERROR_INTERNAL;
        }
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_seed_status(NodestoneClient* client,
                                                     const char* torrenthash,
                                                     NodestoneSeedStatus* out_status,
                                                     NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr || out_status == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, torrenthash and out_status are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_status, 0, sizeof(*out_status));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        SeedStatus const status = handle->client->seedStatus(torrenthash);
        fill_seed_status(*handle, *out_status, status);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_pause_seed(NodestoneClient* client,
                                                    const char* torrenthash,
                                                    NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and torrenthash are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        handle->client->pauseSeed(torrenthash);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_resume_seed(NodestoneClient* client,
                                                     const char* torrenthash,
                                                     NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and torrenthash are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        handle->client->resumeSeed(torrenthash);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_service_seed(NodestoneClient* client,
                                                      const char* torrenthash, int run_for_ms,
                                                      NodestoneSeedStatus* out_status,
                                                      NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr || out_status == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, torrenthash and out_status are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_status, 0, sizeof(*out_status));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        SeedStatus const status = handle->client->serviceSeed(torrenthash, run_for_ms);
        fill_seed_status(*handle, *out_status, status);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_stop_seed(NodestoneClient* client,
                                                   const char* torrenthash,
                                                   NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and torrenthash are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        handle->client->stopSeed(torrenthash);
        return NS_OK;
    });
}

namespace {

/**
 * Copies `plan` into the C struct. Every string is duplicated with new[],
 * because the C ABI has no container to hang them on; the counts recorded here
 * are what `nodestone_seed_plan_free()` walks to release them again.
 */
void fill_seed_plan(NodestoneSeedPlan& out, SeedPlan const& plan)
{
    out.torrenthash = duplicate(plan.torrenthash);
    out.name = duplicate(plan.name);
    out.content_path = duplicate(plan.content_path);
    out.file_count = plan.files.size();
    out.missing_count = plan.missing.size();
    out.size_mismatch_count = plan.size_mismatch.size();

    if (!plan.files.empty())
    {
        auto* files = new NodestoneSeedFilePlan[plan.files.size()];
        for (std::size_t i = 0; i < plan.files.size(); ++i)
        {
            SeedFilePlan const& from = plan.files[i];
            NodestoneSeedFilePlan& to = files[i];
            std::memset(&to, 0, sizeof(to));
            to.file_index = from.file_index;
            to.rel_path = duplicate(from.rel_path);
            to.expected_path = duplicate(from.expected_path);
            to.size = from.size;
            to.actual_size = from.actual_size;
            to.present = from.present ? 1 : 0;
        }
        out.files = files;
    }
    if (!plan.missing.empty())
    {
        auto* ids = new int[plan.missing.size()];
        for (std::size_t i = 0; i < plan.missing.size(); ++i) ids[i] = plan.missing[i];
        out.missing = ids;
    }
    if (!plan.size_mismatch.empty())
    {
        auto* ids = new int[plan.size_mismatch.size()];
        for (std::size_t i = 0; i < plan.size_mismatch.size(); ++i) ids[i] = plan.size_mismatch[i];
        out.size_mismatch = ids;
    }
}

} // anonymous namespace

extern "C" NS_C_API int nodestone_client_plan_seed(NodestoneClient* client, const char* torrenthash,
                                                   NodestoneSeedPlan* out_plan,
                                                   NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr || out_plan == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, torrenthash and out_plan are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_plan, 0, sizeof(*out_plan));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        SeedPlan const plan = handle->client->planSeed(torrenthash);
        fill_seed_plan(*out_plan, plan);
        if (out_plan->torrenthash == nullptr || out_plan->name == nullptr
            || out_plan->content_path == nullptr)
            throw Error(ErrorCode::InternalError, "out of memory");
        return NS_OK;
    });
}

extern "C" NS_C_API void nodestone_seed_plan_free(NodestoneSeedPlan* plan)
{
    if (plan == nullptr) return;
    delete[] plan->torrenthash;
    delete[] plan->name;
    delete[] plan->content_path;
    for (std::size_t i = 0; i < plan->file_count; ++i)
    {
        delete[] plan->files[i].rel_path;
        delete[] plan->files[i].expected_path;
    }
    delete[] plan->files;
    delete[] plan->missing;
    delete[] plan->size_mismatch;
    std::memset(plan, 0, sizeof(*plan));
}

extern "C" NS_C_API int nodestone_client_seed_downloaded(NodestoneClient* client,
                                                         const char* torrenthash,
                                                         char** out_torrenthash,
                                                         NodestoneError* out_error)
{
    if (client == nullptr || torrenthash == nullptr || out_torrenthash == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "client, torrenthash and out_torrenthash are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    *out_torrenthash = nullptr;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        std::string const hash = handle->client->seedDownloaded(torrenthash);
        *out_torrenthash = duplicate(hash);
        if (*out_torrenthash == nullptr)
            throw Error(ErrorCode::InternalError, "out of memory");
        return NS_OK;
    });
}

/* ------------------------------------------------------------------------- */
/* Upload budget                                                              */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API int nodestone_client_set_upload_limits(NodestoneClient* client,
                                                            const NodestoneUploadLimits* limits,
                                                            NodestoneError* out_error)
{
    if (client == nullptr || limits == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and limits are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    if (limits->rate_limit < 0 || limits->daily_limit < 0)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "upload limits must not be negative (0 means unlimited)");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        UploadLimits cpp_limits;
        cpp_limits.rate_limit = limits->rate_limit;
        cpp_limits.daily_limit = limits->daily_limit;
        handle->client->setUploadLimits(cpp_limits);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_upload_limits(NodestoneClient* client,
                                                        NodestoneUploadLimits* out_limits,
                                                        NodestoneError* out_error)
{
    if (client == nullptr || out_limits == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_limits are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    std::memset(out_limits, 0, sizeof(*out_limits));
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        UploadLimits const current = handle->client->uploadLimits();
        out_limits->rate_limit = current.rate_limit;
        out_limits->daily_limit = current.daily_limit;
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_set_upload_policy(NodestoneClient* client,
                                                           const NodestoneUploadPolicy* policy,
                                                           NodestoneError* out_error)
{
    if (client == nullptr || policy == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and policy are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    if (policy->struct_size < sizeof(NodestoneUploadPolicy))
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "NodestoneUploadPolicy.struct_size is smaller than this SDK's struct");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        UploadPolicy cpp_policy;
        cpp_policy.seed_on_metered = policy->seed_on_metered != 0;
        cpp_policy.upload_while_downloading = policy->upload_while_downloading != 0;
        cpp_policy.detect_network_cost = policy->detect_network_cost != 0;
        handle->client->setUploadPolicy(cpp_policy);
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_upload_policy(NodestoneClient* client,
                                                       NodestoneUploadPolicy* out_policy,
                                                       NodestoneError* out_error)
{
    if (client == nullptr || out_policy == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_policy are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    if (out_policy->struct_size < sizeof(NodestoneUploadPolicy))
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT,
                  "NodestoneUploadPolicy.struct_size is smaller than this SDK's struct");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        UploadPolicy const current = handle->client->uploadPolicy();
        out_policy->seed_on_metered = current.seed_on_metered ? 1 : 0;
        out_policy->upload_while_downloading = current.upload_while_downloading ? 1 : 0;
        out_policy->detect_network_cost = current.detect_network_cost ? 1 : 0;
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_set_network_cost(NodestoneClient* client, int cost,
                                                          NodestoneError* out_error)
{
    if (client == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client is required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    if (cost < NS_NETWORK_COST_UNKNOWN || cost > NS_NETWORK_COST_METERED)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "unknown network cost value");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        handle->client->setNetworkCost(static_cast<NetworkCost>(cost));
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_network_cost(NodestoneClient* client, int* out_cost,
                                                      NodestoneError* out_error)
{
    if (client == nullptr || out_cost == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_cost are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        *out_cost = static_cast<int>(handle->client->networkCost());
        return NS_OK;
    });
}

extern "C" NS_C_API long long nodestone_client_uploaded_today(NodestoneClient* client)
{
    if (client == nullptr) return 0;
    try
    {
        return reinterpret_cast<ClientHandle*>(client)->client->uploadedToday();
    }
    catch (...)
    {
        return 0;
    }
}

extern "C" NS_C_API long long nodestone_client_remaining_daily_upload(NodestoneClient* client)
{
    if (client == nullptr) return -1;
    try
    {
        return reinterpret_cast<ClientHandle*>(client)->client->remainingDailyUpload();
    }
    catch (...)
    {
        return -1;
    }
}

/* ------------------------------------------------------------------------- */
/* Manifest listing                                                           */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API void nodestone_torrent_listing_free(
    NodestoneTorrentListingResult* result)
{
    if (result == nullptr) return;
    if (result->torrents != nullptr)
    {
        for (std::size_t i = 0; i < result->count; ++i)
        {
            delete[] const_cast<char*>(result->torrents[i].torrenthash);
            delete[] const_cast<char*>(result->torrents[i].name);
            delete[] const_cast<char*>(result->torrents[i].delivery_kind);
            delete[] const_cast<char*>(result->torrents[i].torrent_url);
            delete[] const_cast<char*>(result->torrents[i].magnet);
        }
        delete[] result->torrents;
    }
    result->torrents = nullptr;
    result->count = 0;
}

extern "C" NS_C_API int nodestone_client_list_torrents(
    NodestoneClient* client, NodestoneTorrentListingResult* out_result, NodestoneError* out_error)
{
    if (client == nullptr || out_result == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_result are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    out_result->torrents = nullptr;
    out_result->count = 0;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        std::vector<TorrentListing> const listing = handle->client->listTorrents();
        if (listing.empty()) return NS_OK;

        auto* out = new (std::nothrow) NodestoneTorrentListing[listing.size()];
        if (out == nullptr)
        {
            set_error(out_error, NS_ERROR_INTERNAL, "out of memory");
            return NS_ERROR_INTERNAL;
        }
        for (std::size_t i = 0; i < listing.size(); ++i)
        {
            NodestoneTorrentListing& target = out[i];
            std::memset(&target, 0, sizeof(target));
            target.torrenthash = duplicate(listing[i].torrenthash);
            target.name = duplicate(listing[i].name);
            target.delivery_kind = duplicate(listing[i].delivery_kind);
            target.torrent_url = duplicate(listing[i].torrent_url);
            target.magnet = duplicate(listing[i].magnet);
            target.total_size = listing[i].total_size;
        }
        out_result->torrents = out;
        out_result->count = listing.size();
        return NS_OK;
    });
}

extern "C" NS_C_API int nodestone_client_prune(NodestoneClient* client, NodestoneError* out_error)
{
    if (client == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client must not be null");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        handle->client->prune();
        return NS_OK;
    });
}

extern "C" NS_C_API long long nodestone_client_cache_size(NodestoneClient* client)
{
    if (client == nullptr) return -1;
    return reinterpret_cast<ClientHandle*>(client)->client->cacheSize();
}

extern "C" NS_C_API void nodestone_client_shutdown(NodestoneClient* client)
{
    if (client == nullptr) return;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    try
    {
        handle->client->shutdown();
    }
    catch (...)
    {
        // Shutdown is best-effort by definition.
    }
}

extern "C" NS_C_API void nodestone_client_set_log_callback(NodestoneClient* client,
                                                           NodestoneLogCallback callback,
                                                           void* user)
{
    if (client == nullptr) return;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    handle->log_callback = callback;
    handle->log_user = user;

    if (callback == nullptr)
    {
        handle->client->setLogCallback({});
        return;
    }
    // The lambda captures the handle, and the handle outlives the client only
    // as long as it does not dangle; `~Client()` runs inside
    // `nodestone_client_destroy()` before the handle is freed, so this is safe.
    handle->client->setLogCallback([handle](int level, std::string const& message) {
        if (handle->log_callback == nullptr) return;
        handle->log_callback(level, message.c_str(), handle->log_user);
    });
}

extern "C" NS_C_API int nodestone_client_diagnostics(NodestoneClient* client, char** out_text,
                                                     NodestoneError* out_error)
{
    if (client == nullptr || out_text == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "client and out_text are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    *out_text = nullptr;
    auto* handle = reinterpret_cast<ClientHandle*>(client);
    return guard(out_error, [&] {
        *out_text = duplicate(handle->client->diagnostics());
        return NS_OK;
    });
}

/* ------------------------------------------------------------------------- */
/* Utilities                                                                  */
/* ------------------------------------------------------------------------- */

extern "C" NS_C_API const char* nodestone_sdk_version(void)
{
    return NODESTONE_SDK_VERSION_STRING;
}

extern "C" NS_C_API const char* nodestone_ncp_version(void)
{
    return NODESTONE_NCP_VERSION;
}

extern "C" NS_C_API const char* nodestone_libtorrent_version(void)
{
    // Static storage: initialised once, on first use.
    static std::string const version = nodestone::detail::TorrentEngine::libtorrent_version();
    return version.c_str();
}

extern "C" NS_C_API int nodestone_nsfid_for_url(const char* orig_url, char** out_nsfid,
                                                NodestoneError* out_error)
{
    if (orig_url == nullptr || out_nsfid == nullptr)
    {
        set_error(out_error, NS_ERROR_INVALID_ARGUMENT, "url and out_nsfid are required");
        return NS_ERROR_INVALID_ARGUMENT;
    }
    *out_nsfid = nullptr;
    return guard(out_error, [&] {
        std::string const normalized = nodestone::detail::normalize_url(
            nodestone::detail::trim(orig_url));
        if (normalized.empty())
            throw Error(ErrorCode::InvalidArgument, "empty URL");
        nodestone::detail::UrlParts parts;
        if (!nodestone::detail::split_url(normalized, parts))
            throw Error(ErrorCode::InvalidArgument, "not an absolute URL: " + std::string(orig_url));
        *out_nsfid = duplicate("url:" + nodestone::detail::base64_encode(normalized));
        return NS_OK;
    });
}

extern "C" NS_C_API const char* nodestone_default_compass_url(void)
{
    return defaults::kCompassSourceUrl;
}

extern "C" NS_C_API const char* nodestone_default_metadata_base_url(void)
{
    return defaults::kMojangMetadataBaseUrl;
}

extern "C" NS_C_API void nodestone_string_free(char* text)
{
    delete[] text;
}
