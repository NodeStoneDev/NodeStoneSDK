/*
 * Nodestone Client SDK — the client itself.
 *
 * This file implements the state machine described by the protocol's
 * "client recommended implementation" document:
 *
 *   * manifest fetch with the four verification checks and source failover,
 *   * NSFID computation and the three-step cache-miss recovery,
 *   * torrent acquisition for all three delivery shapes,
 *   * `file tree` expansion committed in the same transaction as
 *     `torrents_state.is_expanded = 1`,
 *   * batched downloads grouped by torrent so each torrent's file priorities
 *     are set exactly once.
 *
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include <algorithm>
#include <mutex>
#include <set>

namespace nodestone {

using namespace nodestone::detail;

namespace {

/**
 * The path a manifest lives at below its source:
 * `<base>/v010/<namespace>/latest.json`.
 */
std::string manifest_url(std::string const& base, std::string const& namespace_id)
{
    std::string url = base;
    while (!url.empty() && url.back() == '/') url.pop_back();
    url += "/v010/";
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
    return path.empty() ? std::string("download.bin") : path;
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

} // anonymous namespace

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

Provider Provider::minecraft()
{
    Provider provider;
    provider.namespace_id = "minecraft";
    provider.urls = {"https://compass.nodestone.asxz.one"};
    provider.minisign_keys = {"RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"};
    return provider;
}

// ---------------------------------------------------------------------------
// Impl
// ---------------------------------------------------------------------------

/**
 * What `Impl::obtain()` produced for one Target Hash: either a fully expanded
 * torrent, or the path of a single raw file that was delivered inline.
 */
struct Obtained {
    bool direct_file = false;
    std::string local_path;
    TorrentInspection inspection;
    bool from_cache = false;
    std::string delivery_kind;
};

struct Client::Impl {
    Provider provider;
    ClientOptions options;
    std::string store_root;
    std::string download_dir;

    std::unique_ptr<Store> store;
    std::unique_ptr<TorrentEngine> engine;
    HttpClient http;

    LogCallback log;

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

    /** The manifest currently in effect, when one has been fetched this run. */
    std::optional<Manifest> manifest;
    /** Unix time of the last successful manifest fetch, for the cooldown. */
    std::int64_t last_fetch = 0;
    /** Torrent hashes currently added to the engine. */
    std::set<std::string> added;

    bool shut_down = false;

    void emit(int level, std::string const& message) const
    {
        if (!log) return;
        try
        {
            log(level, message);
        }
        catch (...)
        {
            // A throwing log sink must not break the SDK.
        }
    }

    void require_running() const
    {
        if (shut_down)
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

    /** Fetches, verifies and applies `latest.json`; returns its revision. */
    long long fetch_manifest(CancellationToken const& cancel);

    NsciRow resolve(std::string const& nsfid, CancellationToken const& cancel);

    Obtained obtain(std::string const& torrenthash, std::string const& target_path,
                    std::string const& orig_url, CancellationToken const& cancel);

    void expand_pending_torrents();
    void delete_dropped(std::vector<std::string> const& hashes);

    std::string default_local_path(NsciRow const& row, std::string const& target_path) const
    {
        if (!target_path.empty()) return target_path;
        if (row.rel_path.empty())
            return join_path(download_dir, url_file_name(row.orig_url));
        return join_path(download_dir, row.rel_path);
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
    return d.fetch_manifest(cancel);
}

long long Client::Impl::fetch_manifest(CancellationToken const& cancel)
{
    Impl& d = *this;

    long long const local_revision = d.store->get_revision();

    int tried = 0;
    std::string last_message;
    ErrorCode last_code = ErrorCode::NoUsableSource;
    bool saw_rollback = false;

    for (std::string const& base : d.provider.urls)
    {
        if (tried >= d.options.max_sources_to_try) break;
        ++tried;

        // A cancelled batch must not spend its remaining budget walking the
        // source list, so the token is observed before every fetch.
        if (cancel.cancelled()) throw Error(ErrorCode::Cancelled, "download cancelled");

        std::string const url = manifest_url(base, d.provider.namespace_id);
        std::string manifest_body;
        std::string signature_body;

        try
        {
            HttpResponse const response = d.http.get(url, cancel);
            if (response.status != 200)
            {
                d.emit(1, "manifest source returned HTTP " +
                              std::to_string(response.status) + ": " + url);
                last_message = "HTTP " + std::to_string(response.status) + " from " + url;
                last_code = ErrorCode::SourceUnreachable;
                continue;
            }
            manifest_body = response.body;

            HttpResponse const signature = d.http.get(url + ".minisig", cancel);
            if (signature.status != 200)
            {
                d.emit(1, "manifest signature returned HTTP " +
                              std::to_string(signature.status) + ": " + url + ".minisig");
                last_message = "no signature available from " + url;
                last_code = ErrorCode::SignatureFailure;
                continue;
            }
            signature_body = signature.body;
        }
        catch (Error const& error)
        {
            // Cancellation is the caller's decision, not a source failure: it
            // must escape rather than be retried against the next mirror.
            if (error.code() == ErrorCode::Cancelled) throw;
            d.emit(1, "manifest source unreachable: " + url + " (" + error.what() + ")");
            last_message = error.what();
            last_code = ErrorCode::SourceUnreachable;
            continue;
        }

        // Check 1: minisign signature, and the namespace inside the trusted
        // comment. The comment is covered by the global signature, so it
        // cannot be swapped onto an unrelated (but valid) signature file.
        MinisignSignature signature;
        try
        {
            signature = parse_minisign_signature(signature_body);
        }
        catch (Error const& error)
        {
            d.emit(1, "malformed signature from " + url + ": " + error.what());
            last_message = error.what();
            last_code = ErrorCode::SignatureFailure;
            continue;
        }

        bool verified = false;
        for (std::string const& key_text : d.provider.minisign_keys)
        {
            std::string key_id;
            std::string public_key;
            if (!decode_minisign_public_key(key_text, key_id, public_key)) continue;
            if (verify_minisign(manifest_body, signature, public_key))
            {
                verified = true;
                break;
            }
        }
        if (!verified)
        {
            d.emit(2, "manifest signature did not verify: " + url);
            last_message = "signature verification failed for " + url;
            last_code = ErrorCode::SignatureFailure;
            continue;
        }
        if (signature.trusted_comment.find(d.provider.namespace_id) == std::string::npos)
        {
            d.emit(2, "trusted comment does not name namespace '" +
                          d.provider.namespace_id + "': " + url);
            last_message = "trusted comment does not mention namespace '" +
                           d.provider.namespace_id + "'";
            last_code = ErrorCode::ManifestRejected;
            continue;
        }

        Manifest manifest;
        try
        {
            manifest = parse_manifest(manifest_body);
        }
        catch (Error const& error)
        {
            d.emit(2, "manifest rejected: " + url + ": " + error.what());
            last_message = error.what();
            last_code = ErrorCode::ManifestRejected;
            continue;
        }
        manifest.source_url = url;

        // Checks 2 and 3.
        if (manifest.filetype != NODESTONE_NCP_FILETYPE)
        {
            d.emit(2, "unexpected filetype '" + manifest.filetype + "' from " + url);
            last_message = "filetype is '" + manifest.filetype + "', expected '" +
                           NODESTONE_NCP_FILETYPE + "'";
            last_code = ErrorCode::ManifestRejected;
            continue;
        }
        if (manifest.namespace_id != d.provider.namespace_id)
        {
            d.emit(2, "namespace mismatch ('" + manifest.namespace_id + "' != '" +
                          d.provider.namespace_id + "') from " + url);
            last_message = "namespace is '" + manifest.namespace_id + "', expected '" +
                           d.provider.namespace_id + "'";
            last_code = ErrorCode::ManifestRejected;
            continue;
        }

        // Check 4: anti-rollback. A stale mirror must never erase newer state.
        if (local_revision >= 0 && manifest.revision < local_revision)
        {
            d.emit(2, "revision rollback refused: source has " +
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

        // Verified. Apply it: expire dead hashes, then write the new mapping.
        std::vector<std::string> const dropped = d.store->apply_manifest(manifest);
        d.delete_dropped(dropped);

        d.manifest = manifest;
        d.last_fetch = now_seconds();
        d.emit(0, "manifest revision " + std::to_string(manifest.revision) + " loaded from " +
                      url + " (" + std::to_string(manifest.torrents.size()) + " torrents, " +
                      std::to_string(manifest.raw_kv.size()) + " entries)");
        return manifest.revision;
    }

    if (saw_rollback)
        throw Error(ErrorCode::RevisionRollback, last_message, {}, {}, local_revision);
    // Report the reason the last source was rejected rather than a blanket
    // NoUsableSource: a caller that sees SignatureFailure knows to check its
    // key list, while ManifestRejected points at the publisher. A rollout that
    // hit several different problems still ends up with the last one, and the
    // message carries the detail either way.
    throw Error(last_code,
                last_message.empty() ? "no manifest source is configured" : last_message, {},
                {}, local_revision);
}

long long Client::localRevision() const
{
    return m_impl->store->get_revision();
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
    // Cheap path: the entry is already indexed.
    if (auto const row = store->lookup(nsfid)) return *row;

    expand_pending_torrents();
    if (auto const row = store->lookup(nsfid)) return *row;

    // Step 2: refresh the manifest, but not more often than the cooldown —
    // otherwise a launcher asking for a few hundred URLs that genuinely are
    // not in the manifest would hammer the source.
    long long const revision = store->get_revision();
    bool const empty = revision < 0;
    bool const cooling_down =
        !empty && (now_seconds() - last_fetch) < options.manifest_ttl_seconds;
    if (empty || !cooling_down)
    {
        try
        {
            fetch_manifest(cancel);
        }
        catch (Error const& error)
        {
            // A cancelled caller wants out, not a NotFound for the entry it
            // happened to be asking about when the cancel arrived.
            if (error.code() == ErrorCode::Cancelled) throw;
            // A refresh that fails leaves the cache as it was; the miss is
            // still reported below with the revision we actually have.
            emit(1, std::string("manifest refresh during a cache miss failed: ") +
                        error.what());
        }
    }

    if (auto const row = store->lookup(nsfid)) return *row;

    // Step 3: report the miss, with everything the launcher needs to log it.
    std::string const orig_url = orig_url_of(nsfid);
    emit(1, "NSFID not in the manifest: " + nsfid + " (orig_url=" + orig_url +
                ", local_revision=" + std::to_string(store->get_revision()) + ")");
    throw Error(ErrorCode::NotFound,
                "not present in the Nodestone manifest: " +
                    (orig_url.empty() ? nsfid : orig_url),
                orig_url, nsfid, store->get_revision());
}

// ---------------------------------------------------------------------------
// Torrent acquisition
// ---------------------------------------------------------------------------

void Client::Impl::delete_dropped(std::vector<std::string> const& hashes)
{
    for (std::string const& hash : hashes)
    {
        std::string const path = store->torrent_path(hash);
        if (!path_exists(path)) continue;
        // The index rows are already gone; a leftover .torrent is only wasted
        // disk space, so failures here are not worth escalating.
        if (std::remove(path.c_str()) == 0)
            emit(0, "removed stale torrent " + hash);
    }
}

Obtained Client::Impl::obtain(std::string const& torrenthash, std::string const& target_path,
                              std::string const& orig_url, CancellationToken const& cancel)
{
    Obtained out;
    std::string const path = store->torrent_path(torrenthash);

    // Already expanded and on disk: no network work at all.
    if (store->is_expanded(torrenthash) && path_exists(path))
    {
        out.inspection = engine->inspect(path);
        out.from_cache = true;
        out.delivery_kind = "cache";
        return out;
    }

    if (!manifest)
        throw Error(ErrorCode::TorrentUnavailable,
                    "no manifest is loaded; call refreshManifest() first");

    auto const entry = manifest->torrents.find(torrenthash);
    if (entry == manifest->torrents.end())
        throw Error(ErrorCode::TorrentUnavailable,
                    "torrent " + torrenthash + " is not in the current manifest");

    Delivery const& delivery = entry->second.delivery;

    auto write_and_expand = [&](std::string const& bytes, std::string const& kind) -> Obtained {
        write_file_atomic(path, bytes);
        TorrentInspection inspection;
        try
        {
            inspection = engine->inspect(path);
        }
        catch (Error const&)
        {
            std::remove(path.c_str());
            throw;
        }
        if (inspection.torrenthash != torrenthash)
        {
            std::remove(path.c_str());
            throw Error(ErrorCode::IntegrityFailure,
                        "torrent from " + kind + " hashes to " + inspection.torrenthash +
                            ", expected " + torrenthash, orig_url);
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
        store->record_expansion(torrenthash, rows);

        Obtained result;
        result.inspection = std::move(inspection);
        result.from_cache = false;
        result.delivery_kind = kind;
        emit(0, "expanded torrent " + torrenthash + " from " + kind + " (" +
                    std::to_string(rows.size()) + " entries)");
        return result;
    };

    if (delivery.kind == Delivery::Kind::Integrated)
    {
        if (delivery.integrated_type == "raw_file")
        {
            // A single file carried inline. It is not a torrent: its Target
            // Hash is the SHA-256 of the whole payload.
            // The Target Hash is spelled as lowercase hex, so the raw digest
            // has to be hex-encoded before it can be compared.
            std::string const digest = to_hex(sha256(delivery.payload));
            if (digest != torrenthash)
            {
                throw Error(ErrorCode::IntegrityFailure,
                            "inline payload hashes to " + digest + ", expected " + torrenthash,
                            orig_url);
            }
            std::string destination = target_path;
            if (destination.empty())
                destination = join_path(download_dir, url_file_name(orig_url));
            write_file_atomic(destination, delivery.payload);
            out.direct_file = true;
            out.local_path = destination;
            out.delivery_kind = "integrated";
            emit(0, "delivered raw file " + torrenthash + " -> " + destination);
            return out;
        }

        return write_and_expand(delivery.payload, "integrated");
    }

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
                    "no torrent URL delivered " + torrenthash + ": " + last_error, orig_url);
    }

    // Kind::Magnetic — the swarm has to supply the metadata first.
    std::string const bytes = engine->fetch_torrent_from_magnet(
        delivery.magnet, options.request_timeout_seconds, cancel);
    return write_and_expand(bytes, "magnetic");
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

    // A torrent hash we have never seen may belong to a manifest published
    // after this client last refreshed.
    if (!d.manifest || d.manifest->torrents.find(torrenthash) == d.manifest->torrents.end())
    {
        if (!d.store->is_expanded(torrenthash)) refreshManifest(cancel);
    }

    Obtained const obtained = d.obtain(torrenthash, target_path, orig_url, cancel);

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
    Obtained const obtained = d.obtain(row.torrenthash, target_path, effective_orig_url, cancel);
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
    for (std::string const& url : orig_urls)
    {
        if (cancel.cancelled()) throw Error(ErrorCode::Cancelled, "download cancelled");
        std::string nsfid;
        try
        {
            nsfid = Impl::nsfid_of(url);
            NsciRow row = d.resolve(nsfid, cancel);
            std::string const orig = row.orig_url.empty() ? Impl::orig_url_of(nsfid)
                                                         : row.orig_url;
            // The rel_path only exists once the torrent has been expanded; do
            // that here (no file bytes are transferred) so the reported paths
            // match what `downloadFiles` will later produce.
            Obtained const obtained = d.obtain(row.torrenthash, {}, orig, cancel);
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
            if (!nsfid.empty())
                result.failures[nsfid] = error.code();
            else
                d.emit(1, "cannot resolve " + url + ": " + error.what());
        }
    }
    return result;
}

// ---------------------------------------------------------------------------
// Batched download
// ---------------------------------------------------------------------------

BatchResult Client::downloadFiles(std::vector<FileRequest> const& requests,
                                  ProgressCallback const& on_progress,
                                  CancellationToken const& cancel)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    BatchResult result;

    struct Item {
        std::string nsfid;
        std::string orig_url;
        NsciRow row;
        std::string target_path;
    };
    std::vector<Item> items;

    // -- 1. resolve --------------------------------------------------------
    for (FileRequest const& request : requests)
    {
        if (cancel.cancelled()) throw Error(ErrorCode::Cancelled, "download cancelled");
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
            if (!nsfid.empty()) result.failures[nsfid] = error.code();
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

    auto report = [&](std::string const& current) {
        if (!on_progress) return;
        Progress progress;
        progress.files_done = files_done;
        progress.files_total = files_total;
        progress.bytes_done = bytes_done;
        progress.bytes_total = bytes_total;
        progress.current_nsfid = current;
        on_progress(progress);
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

        if (cancel.cancelled()) throw Error(ErrorCode::Cancelled, "download cancelled");

        Obtained obtained;
        try
        {
            obtained = d.obtain(hash, {}, items[indexes.front()].orig_url, cancel);
        }
        catch (Error const& error)
        {
            if (error.code() == ErrorCode::Cancelled) throw;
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
            for (std::size_t const index : indexes)
            {
                FileResult file;
                file.local_path = obtained.local_path;
                file.orig_url = items[index].orig_url;
                result.files[items[index].nsfid] = std::move(file);
                ++files_done;
            }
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
            if (path_exists(destination))
            {
                FileResult file;
                file.local_path = destination;
                file.orig_url = item.orig_url;
                file.torrenthash = hash;
                result.files[item.nsfid] = std::move(file);
                ++files_done;
                continue;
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

    // -- 5. wait for every torrent from one poller -------------------------
    // One `wait_for_all` for the whole batch: it keeps up to
    // `max_parallel_torrents` groups in flight and polls all of them from this
    // thread. Several threads in `wait_for` would be wrong — each drains the
    // session's alert queue and would steal the others' alerts, leaving the
    // cache-flush wait to sit out its full budget.
    if (!wait_groups.empty())
    {
        std::vector<WaitOutcome> const outcomes = d.engine->wait_for_all(
            wait_groups, d.options.max_parallel_torrents, files_done, files_total, bytes_done,
            bytes_total, on_progress, cancel);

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

    return result;
}

BatchResult Client::fetchFiles(std::vector<std::string> const& orig_urls,
                               ProgressCallback const& on_progress,
                               CancellationToken const& cancel)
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

    return downloadFiles(requests, on_progress, cancel);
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

    std::string const hash = d.engine->seed(path, save_path, content_path);
    d.added.insert(hash);
    d.emit(0, "seeding torrent " + hash + " from " + path);
    return hash;
}

SeedStatus Client::seedStatus(std::string const& torrenthash)
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();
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
    return to_seed_status(d.engine->seed_service(torrenthash, run_for_ms));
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

std::vector<TorrentListing> Client::listTorrents()
{
    Impl& d = *m_impl;
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    d.require_running();

    // Listing is a local read; it has no token, so an un-cancellable one is
    // fine here and keeps the signature stable for launchers that poll it.
    if (!d.manifest) d.fetch_manifest(CancellationToken{});

    std::vector<TorrentListing> out;
    if (!d.manifest) return out;
    out.reserve(d.manifest->torrents.size());

    for (auto const& [hash, entry] : d.manifest->torrents)
    {
        TorrentListing listing;
        listing.torrenthash = hash;

        Delivery const& delivery = entry.delivery;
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
                  std::to_string(d.manifest->revision));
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
        if (std::remove(path.c_str()) == 0)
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
    std::lock_guard<std::recursive_mutex> guard(d.mutex);
    if (d.shut_down) return;
    d.shut_down = true;
    d.added.clear();
    // Client::create can fail before the engine exists and the destructor then
    // unwinds through here, so the engine has to be checked rather than assumed.
    if (!d.engine) return;
    try
    {
        d.engine->stop();
    }
    catch (...)
    {
        // Shutting down must not throw; state flushing is best-effort.
    }
}

void Client::setLogCallback(LogCallback callback)
{
    m_impl->log = std::move(callback);
}

std::string Client::diagnostics() const
{
    Impl const& d = *m_impl;

    std::string out;
    out += "Nodestone SDK ";
    out += NODESTONE_SDK_VERSION_STRING;
    out += "\n  NCP version:   ";
    out += NODESTONE_NCP_VERSION;
    out += "\n  libtorrent:    ";
    out += TorrentEngine::libtorrent_version();
    out += "\n  namespace:     ";
    out += d.provider.namespace_id;
    out += "\n  sources:       ";
    for (std::size_t i = 0; i < d.provider.urls.size(); ++i)
    {
        if (i > 0) out += ", ";
        out += d.provider.urls[i];
    }
    out += "\n  public keys:   ";
    out += std::to_string(d.provider.minisign_keys.size());
    out += "\n  ca bundle:     ";
    if (std::string const& bundle = ca_bundle_path(); !bundle.empty())
        out += bundle;
    else
        out += "none (using the system trust store)";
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
    out += "\n  cache dir:     ";
    out += d.store_root;
    out += "\n  download dir:  ";
    out += d.download_dir;
    out += "\n  revision:      ";
    out += std::to_string(d.store->get_revision());
    if (d.manifest)
    {
        out += "\n  manifest:      ";
        out += d.manifest->source_url;
        out += " (generated ";
        out += d.manifest->generate_date;
        out += " by ";
        out += d.manifest->generated_by;
        out += ")\n  torrents:      ";
        out += std::to_string(d.manifest->torrents.size());
        out += " (";
        bool first_hash = true;
        for (auto const& torrent : d.manifest->torrents)
        {
            if (!first_hash) out += ", ";
            out += torrent.first;
            first_hash = false;
        }
        out += ")\n  entries:       ";
        out += std::to_string(d.manifest->raw_kv.size());
    }
    else
    {
        out += "\n  manifest:      not loaded this session";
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
    if (provider.namespace_id.empty())
        throw Error(ErrorCode::InvalidArgument, "provider.namespace_id must not be empty");
    if (provider.urls.empty())
        throw Error(ErrorCode::InvalidArgument, "provider.urls must list at least one source");
    if (provider.minisign_keys.empty())
        throw Error(ErrorCode::InvalidArgument,
                    "provider.minisign_keys must list at least one public key");
    if (cache_dir.empty())
        throw Error(ErrorCode::InvalidArgument, "cache_dir must not be empty");
    if (download_dir.empty())
        throw Error(ErrorCode::InvalidArgument, "download_dir must not be empty");

    // Kept as a hook, and deliberately silent: TLS verification now starts
    // from the operating system's trust store, so a missing ca-bundle.crt no
    // longer predicts a failed handshake and must not refuse to create a
    // client. A deployment without network-level trust surfaces as
    // SourceUnreachable from fetch_manifest(), with the OpenSSL reason in the
    // error text, which is the honest report.
    require_ca_bundle(provider.urls);

    std::unique_ptr<Client> client(new Client());
    Impl& d = *client->m_impl;

    d.provider = provider;
    d.options = options;
    // The protocol's on-disk layout: everything lives under `.nodestone/`.
    d.store_root = join_path(cache_dir, ".nodestone");
    d.download_dir = download_dir;

    make_directories(d.store_root);
    make_directories(d.download_dir);

    d.store.reset(new Store(d.store_root));
    d.engine.reset(new TorrentEngine());

    d.http.configure(options.user_agent, options.connect_timeout_seconds,
                     options.request_timeout_seconds,
                     std::max(options.max_manifest_bytes, options.max_torrent_bytes));

    std::string const state_dir =
        options.session_state_path.empty() ? join_path(d.store_root, "session")
                                           : options.session_state_path;
    d.engine->start(options, state_dir);

    d.emit(0, "Nodestone SDK " NODESTONE_SDK_VERSION_STRING " ready (libtorrent " +
                  TorrentEngine::libtorrent_version() + ")");
    return client;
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
