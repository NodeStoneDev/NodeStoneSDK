/*
 * Nodestone Client SDK — the libtorrent session.
 *
 * The whole point of this file is to stay small. All Nodestone-specific
 * behaviour (reading `info["ns-schemes"]` / `info["ns-mirrors"]`, skipping the
 * `info["name"]` path level, and pinning each file's request path) lives inside
 * the patched libtorrent, so this wrapper only has to:
 *
 *   * open a session that can actually do network I/O,
 *   * add a torrent and restrict it to the files the caller asked for,
 *   * wait for exactly those files,
 *   * turn the v2 file tree back into origin URLs so NSFIDs can be computed.
 *
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include <libtorrent/add_torrent_params.hpp>
#include <libtorrent/alert.hpp>
#include <libtorrent/alert_types.hpp>
#include <libtorrent/download_priority.hpp>
#include <libtorrent/error_code.hpp>
#include <libtorrent/file_storage.hpp>
#include <libtorrent/fwd.hpp>
#include <libtorrent/hex.hpp>
#include <libtorrent/info_hash.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/magnet_uri.hpp>
#include <libtorrent/read_resume_data.hpp>
#include <libtorrent/session.hpp>
#include <libtorrent/session_params.hpp>
#include <libtorrent/settings_pack.hpp>
#include <libtorrent/sha1_hash.hpp>
#include <libtorrent/span.hpp>
#include <libtorrent/torrent_flags.hpp>
#include <libtorrent/torrent_handle.hpp>
#include <libtorrent/torrent_info.hpp>
#include <libtorrent/torrent_status.hpp>
#include <libtorrent/version.hpp>
#include <libtorrent/write_resume_data.hpp>

#include <nlohmann/json.hpp>

#include <algorithm>
#include <cerrno>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <filesystem>
#include <map>
#include <mutex>
#include <set>
#include <system_error>
#include <thread>

namespace nodestone {
namespace detail {
namespace {

namespace lt = libtorrent;

int connection_limit_for(ClientOptions const& options)
{
    int const web_seeds =
        options.max_web_seed_connections > 0 ? options.max_web_seed_connections : 32;
    int const parallel = options.max_parallel_torrents > 0 ? options.max_parallel_torrents : 32;
    long long const desired =
        static_cast<long long>(web_seeds) * static_cast<long long>(parallel) + 128;
    return static_cast<int>(std::max<long long>(512, std::min<long long>(4096, desired)));
}

/**
 * Applies the Nodestone web-seed switch cost.
 *
 * A Nodestone torrent is pure HTTP and normally carries several URL seeds per
 * file, so a source that stops delivering payload is worth abandoning rather
 * than waiting out its request timeout: the seed is disconnected after
 * `web_seed_stall_timeout_seconds` of no payload, held back for
 * `web_seed_dwell_seconds` so the next source is tried first, and the whole
 * torrent may do that at most `web_seed_stall_limit` times. `web_seed_stall_rate`
 * is the byte/second floor that counts as progress.
 *
 * All four live in the patched libtorrent (see docs/libtorrent-patch.md); the
 * configure step fails when the tree under `NODESTONE_LIBTORRENT_INCLUDE_DIR`
 * predates them, so an old library cannot silently lose the behaviour.
 */
void apply_web_seed_switch_settings(lt::settings_pack& pack, ClientOptions const& options)
{
    pack.set_int(lt::settings_pack::ns_web_seed_stall_timeout,
                 options.web_seed_stall_timeout_seconds);
    pack.set_int(lt::settings_pack::ns_web_seed_stall_rate, options.web_seed_stall_rate_bytes);
    pack.set_int(lt::settings_pack::ns_web_seed_dwell, options.web_seed_dwell_seconds);
    pack.set_int(lt::settings_pack::ns_web_seed_stall_limit, options.web_seed_stall_limit);
}

/** The protocol's default when `info["ns-schemes"]` is absent. */
char const* const kDefaultScheme = "https";

/**
 * Normalizes a scheme the way the reference implementation does: trim, strip
 * trailing ':' and '/', lowercase, and fall back to HTTPS for anything that is
 * not explicitly http or https.
 */
std::string normalize_ns_scheme(std::string_view raw)
{
    std::string s = ascii_lower(trim(raw));
    while (!s.empty() && (s.back() == ':' || s.back() == '/')) s.pop_back();
    if (s.empty()) return kDefaultScheme;
    if (s != "http" && s != "https") return kDefaultScheme;
    return s;
}

/**
 * Rebuilds the origin URL of one file from its raw file tree path.
 *
 * The first path element is the origin host (`<host>[:<port>]`); the rest is
 * the URL path, percent-encoded per RFC 3986 with only the unreserved set left
 * literal — exactly what `urllib.parse.quote(segment, safe="-._~")` does in the
 * reference implementation, and what the packer used to derive the NSFIDs that
 * the manifest publishes.
 */
std::string build_origin_url(std::string const& scheme, std::string const& host,
                             std::vector<std::string> const& segments)
{
    std::string url = scheme;
    url += "://";
    url += host;
    url += '/';
    for (std::size_t i = 1; i < segments.size(); ++i)
    {
        if (i > 1) url += '/';
        url += encode_path_segment(segments[i]);
    }
    return url;
}

/**
 * Joins file tree segments with '/'. `segments[0]` is the origin host; with
 * `skip_host` the directory between the host and the file is left out so the
 * result is the URL path a server actually serves.
 */
std::string build_rel_path(std::vector<std::string> const& segments, bool skip_host)
{
    std::string out;
    for (std::size_t i = skip_host ? 1 : 0; i < segments.size(); ++i)
    {
        if (!out.empty()) out += '/';
        out += segments[i];
    }
    return out;
}

std::string nsfid_of(std::string const& orig_url)
{
    return "url:" + base64_encode(normalize_url(orig_url));
}

/**
 * Resolves a destination path against `base` when it is relative.
 *
 * A relative target is relative to the torrent's save path, never to the
 * process's working directory: a launcher that seeds a Minecraft install hands
 * the engine paths like `libraries/foo/bar.jar` and its working directory is
 * wherever it happens to run from, which is not the game directory. Resolving
 * against the cwd made seeding silently depend on being launched from inside
 * the install -- the torrent stayed in `checking` forever when it was not.
 *
 * libtorrent treats a rename destination as "relative to save_path" unless it
 * is a complete path, so a caller-supplied relative destination would silently
 * end up nested one level deeper (`<save_path>/<target_path>`). Resolving the
 * destination against the current directory before handing it over keeps
 * `downloadFiles()` writing exactly where it reports it will.
 */
std::string absolute_target(std::string const& path, std::string const& base = std::string())
{
    // What goes over the ABI is UTF-8 with ordinary separators and no
    // long-path prefix of our own: libtorrent adds that prefix itself when it
    // opens the file, and a prefixed path would stop it from doing so. Keep
    // the destination absolute and free of `..`, because libtorrent resolves
    // it against the process working directory.
    std::filesystem::path target = to_path(path);
    if (!target.is_absolute() && !base.empty())
        target = to_path(base) / target;
    std::error_code ec;
    auto const resolved = std::filesystem::absolute(target, ec);
    if (ec) return to_utf8(target.lexically_normal());
    return to_utf8(resolved.lexically_normal());
}

constexpr std::int64_t kMaxResumeBytes = 64LL * 1024 * 1024;

std::string fastresume_path(std::string const& state_dir, std::string const& torrenthash,
                            char const* suffix)
{
    return join_path(join_path(state_dir, "fastresume"), torrenthash + suffix);
}

void discard_fastresume(std::string const& state_dir, std::string const& torrenthash)
{
    if (state_dir.empty()) return;
    remove_file(fastresume_path(state_dir, torrenthash, ".resume"));
    remove_file(fastresume_path(state_dir, torrenthash, ".fingerprint.json"));
}

struct FastresumeStamp
{
    int index = -1;
    std::string path;
    std::int64_t size = -1;
    std::int64_t mtime = -1;
};

std::vector<FastresumeStamp> compute_fingerprint(
    lt::file_storage const& fs, lt::renamed_files const& renames,
    std::string const& save_path, std::vector<lt::download_priority_t> const& priorities)
{
    std::vector<FastresumeStamp> out;
    for (lt::file_index_t const index : fs.file_range())
    {
        if (fs.pad_file_at(index)) continue;
        std::size_t const i = static_cast<std::size_t>(static_cast<int>(index));
        if (i < priorities.size() &&
            priorities[i] == lt::download_priority_t(lt::dont_download))
            continue;
        std::string const path =
            absolute_target(renames.file_path(fs, index, save_path), std::string());
        out.push_back({static_cast<int>(index), path, file_size(path), file_mtime_ticks(path)});
    }
    return out;
}

void write_fastresume(std::string const& state_dir, std::string const& torrenthash,
                      lt::add_torrent_params const& params, lt::torrent_handle const& handle)
{
    if (state_dir.empty() || !handle.is_valid()) return;
    std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
    if (!ti) return;

    lt::torrent_status const status =
        handle.status(lt::torrent_handle::query_save_path | lt::torrent_handle::query_renamed_files);
    std::vector<FastresumeStamp> const files =
        compute_fingerprint(ti->layout(), status.renamed_files, status.save_path,
                            params.file_priorities);
    if (files.empty()) return;
    // `std::filesystem::file_time_type` counts can legitimately be negative on
    // MinGW, where the file clock's epoch makes the current count overflow a
    // signed 64-bit value. Only -1 is the helper's error sentinel.
    for (FastresumeStamp const& file : files)
        if (file.size < 0 || file.mtime == -1) return;

    nlohmann::json stamp;
    stamp["version"] = 1;
    stamp["torrenthash"] = torrenthash;
    stamp["files"] = nlohmann::json::array();
    for (FastresumeStamp const& file : files)
        stamp["files"].push_back({{"index", file.index},
                                  {"path", file.path},
                                  {"size", file.size},
                                  {"mtime", file.mtime}});

    std::vector<char> const bytes = lt::write_resume_data_buf(params);
    if (bytes.empty()) return;

    std::string const resume_path = fastresume_path(state_dir, torrenthash, ".resume");
    std::string const stamp_path =
        fastresume_path(state_dir, torrenthash, ".fingerprint.json");
    // Never leave the previous resume paired with a newer fingerprint when the
    // process dies halfway through writing the pair.
    remove_file(resume_path);
    write_file_atomic(stamp_path, stamp.dump());
    write_file_atomic(resume_path, std::string_view(bytes.data(), bytes.size()));
}

bool load_fastresume(lt::add_torrent_params& atp, std::string const& torrenthash,
                     std::string const& state_dir)
{
    if (state_dir.empty() || !atp.ti) return false;
    std::string const resume_path = fastresume_path(state_dir, torrenthash, ".resume");
    std::string const stamp_path =
        fastresume_path(state_dir, torrenthash, ".fingerprint.json");
    try
    {
        if (!path_exists(resume_path) || !path_exists(stamp_path))
        {
            discard_fastresume(state_dir, torrenthash);
            return false;
        }
        std::int64_t const resume_size = file_size(resume_path);
        std::int64_t const stamp_size = file_size(stamp_path);
        if (resume_size <= 0 || resume_size > kMaxResumeBytes || stamp_size <= 0 ||
            stamp_size > kMaxResumeBytes)
        {
            discard_fastresume(state_dir, torrenthash);
            return false;
        }

        lt::renamed_files renames;
        renames.import_filenames(atp.ti->layout(), atp.renamed_files);
        std::vector<FastresumeStamp> const expected =
            compute_fingerprint(atp.ti->layout(), renames, atp.save_path, atp.file_priorities);
        if (expected.empty()) return false;

        nlohmann::json const stamp = nlohmann::json::parse(read_file(stamp_path));
        if (stamp.value("version", 0) != 1 ||
            stamp.value("torrenthash", std::string()) != torrenthash)
            throw std::runtime_error("fingerprint header mismatch");
        auto const& files = stamp.at("files");
        if (!files.is_array() || files.size() != expected.size())
            throw std::runtime_error("fingerprint file count mismatch");
        for (std::size_t i = 0; i < expected.size(); ++i)
        {
            auto const& file = files.at(i);
            if (file.value("index", -1) != expected[i].index ||
                file.value("path", std::string()) != expected[i].path ||
                file.value("size", std::int64_t(-1)) != expected[i].size ||
                file.value("mtime", std::int64_t(-1)) != expected[i].mtime)
                throw std::runtime_error("fingerprint file mismatch");
        }

        std::string const bytes = read_file(resume_path);
        lt::error_code ec;
        lt::add_torrent_params resume =
            lt::read_resume_data(lt::span<char const>(bytes.data(), bytes.size()), ec);
        if (ec || !(resume.info_hashes == atp.ti->info_hashes()))
            throw std::runtime_error("resume data mismatch");

        // A resume file is untrusted input: keep only the completion state it
        // carries. Save paths, renames, priorities and trackers stay exactly as
        // the caller and the manifest specified.
        atp.have_pieces = std::move(resume.have_pieces);
        atp.unfinished_pieces = std::move(resume.unfinished_pieces);
        atp.verified_pieces = std::move(resume.verified_pieces);
        atp.merkle_trees = std::move(resume.merkle_trees);
        atp.merkle_tree_mask = std::move(resume.merkle_tree_mask);
        atp.verified_leaf_hashes = std::move(resume.verified_leaf_hashes);
        return true;
    }
    catch (...)
    {
        discard_fastresume(state_dir, torrenthash);
        return false;
    }
}

} // anonymous namespace

// ---------------------------------------------------------------------------
// Impl
// ---------------------------------------------------------------------------

/** Today's date in UTC as `YYYY-MM-DD`: the day boundary the upload quota uses. */
std::string utc_day();

struct TorrentEngine::Impl {
    std::unique_ptr<lt::session> session;
    std::string state_dir;
    /**
     * The listen port we asked libtorrent to bind. Kept so `stop()` can tell
     * whether `start()` succeeded.
     */
    int listen_port = 0;
    bool running = false;
    /** Client-wide shutdown flag; blocking waits observe it alongside cancel. */
    std::atomic<bool> const* stop = nullptr;

    bool stop_requested() const noexcept
    {
        return stop != nullptr && stop->load(std::memory_order_relaxed);
    }

    /**
     * Trackers every added torrent inherits. A Nodestone torrent is normally
     * fetched from web seeds alone, but trackers let a swarm supply the
     * metadata of a `magnetic` delivery, so they are merged in when present.
     */
    std::vector<std::string> extra_trackers;

    /** Every torrent this engine added, by lower-case hex v2 info-hash. */
    std::map<std::string, lt::torrent_handle> torrents;

    /**
     * Torrents whose `total_wanted` has been observed to reflect the current
     * `downloadFiles()` batch. A reprioritise leaves the status counters
     * pointing at the previous batch for a few ticks, so the byte-level
     * completion fallback must not trust them until they have caught up.
     */
    std::set<std::string> saw_fresh_total;

    /**
     * Why the engine is not using the proxy the environment names, empty when
     * it is using it or when none is configured. Reported by `diagnostics()`
     * so a download that went direct for the wrong reason is visible.
     */
    std::string proxy_detail;

    /** The proxy the engine was started with, for `diagnostics()`. */
    std::string proxy_summary;

    /**
     * How long a torrent may produce no payload bytes before the wait gives up.
     * 0 disables the check. Read from `ClientOptions::stall_timeout_seconds` in
     * `start()` and kept here so `wait_for_all()` does not have to hold onto a
     * ClientOptions.
     */
    int stall_timeout_seconds = 30;

    /**
     * The upload limits in force for this session. `rate_limit` is applied to
     * libtorrent directly; `daily_limit` has no libtorrent counterpart, so the
     * SDK meters it itself (see `accumulate_upload_usage`).
     */
    UploadLimits limits;

    /**
     * How many bytes this client uploaded during `day` (a UTC date).
     *
     * libtorrent's own counters are per-torrent and restart at zero whenever a
     * handle is re-added, so metering needs an SDK-side watermark per torrent:
     * each pass adds the growth since the previous watermark to `bytes`.
     */
    struct UploadUsage
    {
        std::string day;
        std::int64_t bytes = 0;
        std::map<std::string, std::int64_t> watermark;
        std::chrono::steady_clock::time_point saved_at{};
    };
    UploadUsage usage;

    /** True while the daily allowance is spent and uploads are throttled. */
    bool budget_spent = false;

    /** The upload policy in force; the defaults suit a launcher that sets none. */
    UploadPolicy policy;

    /** The link cost the policy is evaluated against. */
    NetworkCost cost = NetworkCost::Unknown;

    /** Where `cost` comes from when detection is on; null without a platform probe. */
    std::unique_ptr<NetworkCostSource> cost_source;

    /** When `cost_source` was last polled, so detection costs one probe per interval. */
    std::chrono::steady_clock::time_point cost_probed_at{};

    /** Set by Client::set_network_cost(); stops detection from overwriting it. */
    bool cost_declared = false;

    /** The torrents paused by the policy, never by the caller. */
    SeedGate gate;

    lt::torrent_handle const* find(std::string const& torrenthash) const
    {
        auto const i = torrents.find(torrenthash);
        if (i == torrents.end()) return nullptr;
        if (!i->second.is_valid()) return nullptr;
        return &i->second;
    }

    std::string usage_path() const
    {
        if (state_dir.empty()) return std::string();
        return join_path(state_dir, "upload-usage.txt");
    }

    /** Reads the persisted usage for today, ignoring anything from another day. */
    void load_upload_usage()
    {
        usage = UploadUsage{};
        usage.day = utc_day();
        std::string const path = usage_path();
        if (path.empty() || !path_exists(path)) return;
        try
        {
            std::string const text = read_file(path);
            char const* const first_line_end = std::strchr(text.c_str(), '\n');
            std::string const line =
                first_line_end == nullptr ? text : text.substr(0, std::size_t(first_line_end - text.c_str()));
            auto const space = line.find(' ');
            if (space == std::string::npos) return;
            std::string const day = line.substr(0, space);
            if (day != usage.day) return; // a new UTC day starts from zero
            usage.bytes = std::strtoll(line.c_str() + space + 1, nullptr, 10);
            if (usage.bytes < 0) usage.bytes = 0;
        }
        catch (Error const&)
        {
            // An unreadable usage file only costs the caller its used-up quota
            // accounting for this run; it must not stop the session.
        }
    }

    void save_upload_usage(bool force)
    {
        std::string const path = usage_path();
        if (path.empty() || usage.day.empty()) return;
        auto const now = std::chrono::steady_clock::now();
        if (!force && usage.saved_at.time_since_epoch().count() != 0
            && now - usage.saved_at < std::chrono::seconds(5))
            return;
        try
        {
            write_file_atomic(path, usage.day + " " + std::to_string(usage.bytes) + "\n");
            usage.saved_at = now;
        }
        catch (Error const&)
        {
            // Persisting metering is best effort; the in-memory figure stands.
        }
    }

    /**
     * Folds the bytes uploaded since the last call into today's total, rolling
     * the counter over at a UTC midnight and re-applying the rate limit when
     * the daily allowance is spent or restored.
     */
    void accumulate_upload_usage()
    {
        std::string const today = utc_day();
        if (today != usage.day)
        {
            usage.day = today;
            usage.bytes = 0;
            usage.watermark.clear();
            save_upload_usage(true);
        }

        for (auto const& entry : torrents)
        {
            lt::torrent_handle const& handle = entry.second;
            if (!handle.is_valid()) continue;
            std::int64_t const uploaded =
                static_cast<std::int64_t>(handle.status(lt::torrent_handle::query_accurate_download_counters).total_upload);
            auto const previous = usage.watermark.find(entry.first);
            if (previous == usage.watermark.end())
            {
                // First sighting: the handle's counter starts at zero when it
                // is added, so whatever it reports now predates this session
                // and must not be billed against today.
                usage.watermark[entry.first] = uploaded;
                continue;
            }
            if (uploaded > previous->second) usage.bytes += uploaded - previous->second;
            previous->second = uploaded;
        }

        save_upload_usage(false);
        apply_budget();
    }

    /** Pushes `limits` into libtorrent, honouring a spent daily allowance. */
    void apply_budget()
    {
        if (!running || !session) return;
        budget_spent = limits.daily_limit > 0 && usage.bytes >= limits.daily_limit;

        // libtorrent treats 0 as "unlimited", which is why the policy function
        // returns the configured limit unchanged instead of converting it. A
        // spent allowance becomes 1 B/s: the torrents stay live (peers,
        // trackers, rechecks keep working) but no payload leaves the machine.
        int const rate = static_cast<int>(effective_upload_rate(limits, budget_spent, cost, policy));

        // Settings packs are the ABI-stable way to change this at runtime; the
        // member setters are deprecated shims.
        lt::settings_pack pack;
        pack.set_int(lt::settings_pack::upload_rate_limit, rate);
        session->apply_settings(std::move(pack));

        apply_seed_gate();
    }

    /**
     * Pauses (or resumes) seeding torrents according to the policy.
     *
     * A metered link is handled by leaving the swarm rather than by throttling:
     * a 1 B/s session cannot finish a BitTorrent handshake inside libtorrent's
     * ten second timeout, so keeping it alive only wastes a socket and still
     * leaves DHT, tracker announces and LSD running. Only torrents paused here
     * are ever resumed, so a seed the launcher paused on purpose stays paused.
     */
    void apply_seed_gate()
    {
        if (!running || !session) return;
        if (SeedGate::refusal(cost, policy) != nullptr)
        {
            std::set<std::string> seeding;
            for (auto const& entry : torrents)
            {
                lt::torrent_handle const& handle = entry.second;
                if (!handle.is_valid()) continue;
                if (!handle.status().is_seeding) continue;
                seeding.insert(entry.first);
                handle.pause();
            }
            gate.remember(seeding);
            return;
        }
        if (gate.paused().empty()) return;
        std::set<std::string> const paused = gate.paused();
        gate.clear();
        for (std::string const& torrenthash : paused)
        {
            lt::torrent_handle const* handle = find(torrenthash);
            if (handle == nullptr) continue;
            // `resume()` alone can be overruled by the auto-manager, so the flag
            // is cleared explicitly: the policy no longer stands in the way.
            handle->unset_flags(lt::torrent_flags::auto_managed);
            handle->resume();
        }
    }

    /** How often the platform probe may run while detection is on. */
    static constexpr int cost_probe_interval_seconds = 30;

    /** Refreshes `cost` from the platform probe, at most once per interval. */
    void refresh_network_cost()
    {
        if (!running || !policy.detect_network_cost || cost_declared || !cost_source) return;
        auto const now = std::chrono::steady_clock::now();
        if (cost_probed_at.time_since_epoch().count() != 0
            && now - cost_probed_at < std::chrono::seconds(cost_probe_interval_seconds))
            return;
        cost_probed_at = now;
        NetworkCost probed = NetworkCost::Unknown;
        try
        {
            probed = cost_source->probe();
        }
        catch (...)
        {
            // A probe that throws is a broken probe, not a reason to stop.
            probed = NetworkCost::Unknown;
        }
        if (probed == cost) return;
        cost = probed;
        apply_budget();
    }
};

/** Today's date in UTC as `YYYY-MM-DD`, the day boundary the quota uses. */
std::string utc_day()
{
    std::time_t const now = std::time(nullptr);
    std::tm parts{};
    // gmtime, not localtime: a launcher's quota must not depend on the host's
    // time zone, or it would reset at an arbitrary hour of the day.
#ifdef _WIN32
    gmtime_s(&parts, &now);
#else
    gmtime_r(&now, &parts);
#endif
    char buffer[16] = {};
    std::snprintf(buffer, sizeof(buffer), "%04d-%02d-%02d", parts.tm_year + 1900,
                  parts.tm_mon + 1, parts.tm_mday);
    return buffer;
}

TorrentEngine::TorrentEngine() : m_impl(new Impl()) {}

TorrentEngine::~TorrentEngine()
{
    try
    {
        stop();
    }
    catch (...)
    {
        // A destructor must not throw; a failing session shutdown is not
        // something the caller can act on.
    }
}

void TorrentEngine::start(ClientOptions const& options, std::string const& state_dir)
{
    stop();

    make_directories(state_dir);
    m_impl->state_dir = state_dir;
    m_impl->listen_port = options.listen_port_start;
    m_impl->extra_trackers = options.extra_trackers;
    m_impl->stall_timeout_seconds = options.stall_timeout_seconds;

    // A Nodestone client downloads via HTTP web seeds, and libtorrent disables
    // *all* networking when listen_interfaces is empty — including outgoing
    // HTTP. So a listen interface must always be configured, even though the
    // listening port itself is irrelevant for web-seed downloads.
    lt::settings_pack pack;
    pack.set_str(lt::settings_pack::user_agent, options.user_agent);
    pack.set_str(lt::settings_pack::listen_interfaces,
                 "0.0.0.0:" + std::to_string(options.listen_port_start) + ",[::]:" +
                     std::to_string(options.listen_port_start));
    int const listen_end =
        (options.listen_port_start > 0 && options.listen_port_end > options.listen_port_start)
            ? options.listen_port_end
            : options.listen_port_start;
    pack.set_int(lt::settings_pack::max_retry_port_bind, listen_end - options.listen_port_start);
    // If the configured port is taken (very common: 6881 is the first port any
    // other torrent client grabs), let the OS pick one instead of running with
    // no sockets at all.
    pack.set_bool(lt::settings_pack::listen_system_port_fallback, true);
    pack.set_int(lt::settings_pack::alert_mask,
                 lt::alert_category::error | lt::alert_category::status |
                     lt::alert_category::storage);
    pack.set_bool(lt::settings_pack::enable_dht, options.enable_dht);
    pack.set_bool(lt::settings_pack::enable_lsd, options.enable_lsd);
    pack.set_bool(lt::settings_pack::allow_multiple_connections_per_ip, true);
    pack.set_int(lt::settings_pack::connections_limit, connection_limit_for(options));
    pack.set_int(lt::settings_pack::active_limit, 40);
    // A Nodestone torrent maps each file to one or more HTTP web seeds (origin
    // host plus any ns-mirrors), so a single version can carry dozens of
    // independently connectable URL seeds. libtorrent's default cap of 3
    // concurrent web-seed connections serialises that parallelism into a
    // handful of TCP streams and leaves most of the available bandwidth idle.
    // Raising the cap lets the engine drive many range requests in parallel,
    // which is what actually saturates a pure-HTTP source. Measured on the
    // 251 MB / 184-file Minecraft 1.21 set (interleaved A/B, 3 rounds, all
    // 184/184 files, 0 failures): stock cap 3 -> ~31 MiB/s, cap 32 -> ~50 MiB/s
    // (~1.6x). 0 means "use the SDK default".
    // Which delivery paths a torrent may use. Nodestone torrents carry both
    // an origin URL and any ns-mirrors prefixes for every file, and a caller
    // may want to constrain delivery to just one of them.
    pack.set_int(lt::settings_pack::ns_source_filter, static_cast<int>(options.source_filter));
    pack.set_int(lt::settings_pack::max_web_seed_connections,
                 options.max_web_seed_connections > 0
                     ? options.max_web_seed_connections
                     : 32);
    apply_web_seed_switch_settings(pack, options);
    // Optional user-facing upload cap. 0 leaves libtorrent's default (no cap).
    // Applied at session level, so it covers every torrent the client loads.
    if (options.upload_limits.rate_limit > 0)
        pack.set_int(lt::settings_pack::upload_rate_limit, options.upload_limits.rate_limit);

    // A Nodestone download is nothing but HTTP web seed traffic, so the engine
    // is the one that actually needs the proxy an operator configured — the
    // HTTP client's own proxy support (see http.cpp) only covers manifest and
    // .torrent fetches. libtorrent has a single proxy for the whole session,
    // which is why the per-host part of no_proxy cannot be applied here and is
    // instead handed to the engine's web-seed filter below.
    {
        EngineProxy engine_proxy;
        std::string detail;
        m_impl->proxy_detail.clear();
        m_impl->proxy_summary.clear();
        if (engine_proxy_settings(engine_proxy, detail)) {
            bool const socks = engine_proxy.kind == ProxyKind::Socks5;
            // libtorrent's socks5_pw only sends a user name when one is set; a
            // password on its own would be dropped, so it counts as no
            // credentials and the handshake fails loudly at the proxy instead.
            bool const authenticated = !engine_proxy.user.empty();
            lt::settings_pack::proxy_type_t type = lt::settings_pack::none;
            if (socks) {
                type = authenticated ? lt::settings_pack::socks5_pw : lt::settings_pack::socks5;
            } else {
                type = authenticated ? lt::settings_pack::http_pw : lt::settings_pack::http;
            }
            pack.set_int(lt::settings_pack::proxy_type, type);
            pack.set_str(lt::settings_pack::proxy_hostname, engine_proxy.host);
            pack.set_int(lt::settings_pack::proxy_port, engine_proxy.port);
            pack.set_str(lt::settings_pack::proxy_username, engine_proxy.user);
            pack.set_str(lt::settings_pack::proxy_password, engine_proxy.password);
            // The DNS side must match what the HTTP client does for the same
            // value, or a manifest fetched through socks5 and a web seed for
            // the same host would resolve from two different places. socks5h
            // is the only form that hands the name to the proxy.
            pack.set_bool(lt::settings_pack::proxy_hostnames, engine_proxy.remote_dns);
            pack.set_bool(lt::settings_pack::proxy_peer_connections, true);
            pack.set_bool(lt::settings_pack::proxy_tracker_connections, true);
            // The password never appears in a diagnostic report; only the
            // scheme, the server, the port and whether a credential is in use.
            m_impl->proxy_summary = socks
                ? (engine_proxy.remote_dns ? "socks5h://" : "socks5://")
                : "http://";
            m_impl->proxy_summary += engine_proxy.host + ":" +
                std::to_string(engine_proxy.port);
            if (authenticated) m_impl->proxy_summary += " (authenticated)";
        } else if (!detail.empty()) {
            // A proxy was configured but cannot be used. Failing the whole
            // client would be worse than downloading: the HTTP client still
            // honours the setting, and reporting it through diagnostics is how
            // the operator finds out the engine went direct.
            m_impl->proxy_detail = detail;
        }
        pack.set_str(lt::settings_pack::ns_no_proxy, engine_no_proxy());
    }

    lt::session_params params(std::move(pack));
    // Pick up where a previous run left off (DHT nodes, and the listen port).
    std::string const state_file = join_path(state_dir, "session.state");
    if (path_exists(state_file))
    {
        try
        {
            auto const buf = read_file(state_file);
            if (!buf.empty())
            {
                lt::error_code ec;
                lt::session_params restored = lt::read_session_params(
                    lt::span<char const>(buf.data(), buf.size()),
                    lt::save_state_flags_t::all());
                if (!ec)
                {
                    // Settings are ours, not the previous run's: only inherit
                    // the parts of the state that cannot hurt.
                    restored.settings = params.settings;
                    params = std::move(restored);
                }
            }
        }
        catch (Error const&)
        {
            // A corrupt or unreadable session state is not fatal; a fresh
            // session works fine, it just re-bootstraps DHT.
        }
    }

    m_impl->session.reset(new lt::session(std::move(params)));
    m_impl->running = true;
    m_impl->torrents.clear();
    m_impl->limits = options.upload_limits;
    if (m_impl->policy.detect_network_cost && !m_impl->cost_source)
        m_impl->cost_source = make_platform_network_cost_source();
    m_impl->load_upload_usage();
    m_impl->apply_budget();
}

void TorrentEngine::stop()
{
    if (!m_impl->running) return;
    m_impl->running = false;

    // Sampling the handles one last time keeps the persisted daily usage exact
    // when the last tick was more than a second ago. Both calls are no-ops when
    // no limit is configured, and neither can throw.
    m_impl->accumulate_upload_usage();
    m_impl->save_upload_usage(true);

    // Ask every live handle for its resume data before the session goes away.
    // libtorrent answers asynchronously through an alert, so wait briefly for
    // the batch; shutdown must not hang on a torrent that never answers.
    if (!m_impl->state_dir.empty() && m_impl->session)
    {
        struct PendingResume
        {
            std::string hash;
            lt::torrent_handle handle;
        };
        std::vector<PendingResume> pending;
        for (auto const& entry : m_impl->torrents)
        {
            if (!entry.second.is_valid()) continue;
            discard_fastresume(m_impl->state_dir, entry.first);
            try
            {
                entry.second.save_resume_data();
                pending.push_back({entry.first, entry.second});
            }
            catch (std::exception const&)
            {
                // A handle that cannot serialize simply starts cold next time.
            }
        }
        auto const deadline = std::chrono::steady_clock::now() + std::chrono::seconds(1);
        while (!pending.empty() && std::chrono::steady_clock::now() < deadline)
        {
            std::vector<lt::alert*> alerts;
            m_impl->session->pop_alerts(&alerts);
            for (lt::alert* alert : alerts)
            {
                if (auto const* saved = lt::alert_cast<lt::save_resume_data_alert>(alert))
                {
                    lt::torrent_handle const handle = saved->handle;
                    auto const i = std::find_if(
                        pending.begin(), pending.end(), [&](PendingResume const& item) {
                            return item.handle.info_hashes() == handle.info_hashes();
                        });
                    if (i == pending.end()) continue;
                    try
                    {
                        write_fastresume(m_impl->state_dir, i->hash, saved->params, handle);
                    }
                    catch (...)
                    {
                        // Resume is an optimization; a failed save must not
                        // turn shutdown into an exception.
                    }
                    pending.erase(i);
                }
                else if (auto const* failed =
                             lt::alert_cast<lt::save_resume_data_failed_alert>(alert))
                {
                    lt::torrent_handle const handle = failed->handle;
                    auto const i = std::find_if(
                        pending.begin(), pending.end(), [&](PendingResume const& item) {
                            return item.handle.info_hashes() == handle.info_hashes();
                        });
                    if (i != pending.end()) pending.erase(i);
                }
            }
            if (!pending.empty())
                std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
    }

    // Torrent handles must all be gone before the session they point into is
    // destroyed. Destroying the session first and dropping handles afterwards
    // is a use-after-free (it shows up as a rare access violation on Windows).
    m_impl->torrents.clear();

    if (m_impl->session)
    {
        try
        {
            std::string const state_file = join_path(m_impl->state_dir, "session.state");
            auto const buf = lt::write_session_params_buf(
                m_impl->session->session_state(lt::save_state_flags_t::all()));
            if (!buf.empty())
            {
                write_file_atomic(state_file,
                                  std::string_view(buf.data(), buf.size()));
            }
        }
        catch (...)
        {
            // Failing to persist session state only costs a DHT re-bootstrap.
        }
        // Destroying the session stops its threads.
        m_impl->session.reset();
    }
}

TorrentInspection TorrentEngine::inspect(std::string const& torrent_file) const
{
    std::string const bytes = read_file(torrent_file);

    lt::error_code ec;
    lt::load_torrent_limits limits;
    auto atp = lt::load_torrent_buffer(
        lt::span<char const>(bytes.data(), bytes.size()), ec, limits);
    if (ec) throw Error(ErrorCode::TorrentInvalid, "cannot parse torrent " + torrent_file);
    if (!atp.ti || !atp.ti->is_valid())
        throw Error(ErrorCode::TorrentInvalid, "invalid torrent " + torrent_file);

    TorrentInspection out;
    if (!atp.ti->info_hashes().has_v2())
        throw Error(ErrorCode::TorrentInvalid,
                    "torrent " + torrent_file + " has no BitTorrent v2 info-hash");
    out.torrenthash = to_hex(atp.ti->info_hashes().v2.to_string());
    out.name = atp.ti->name();

    lt::file_storage const& fs = atp.ti->layout();

    // The raw (unsanitized, percent-decoded) file tree paths, one per file.
    // The patched libtorrent collects them while parsing so that we never have
    // to guess at a file's URL from its on-disk name.
    auto const& file_paths = atp.ti->ns_file_paths();

    std::vector<std::string> schemes;
    for (auto const& raw : atp.ti->ns_schemes())
    {
        std::string const s = normalize_ns_scheme(raw);
        if (std::find(schemes.begin(), schemes.end(), s) == schemes.end())
            schemes.push_back(s);
    }
    if (schemes.empty()) schemes.push_back(kDefaultScheme);

    // `ns_file_paths` is dense — one entry per leaf of the file tree — while
    // `file_storage` interleaves synthesised pad files between them, so the two
    // must be matched with a separate cursor rather than by file index.
    std::size_t ns_index = 0;
    for (lt::file_index_t const i : fs.file_range())
    {
        TorrentFileEntry entry;
        entry.file_index = int(static_cast<int>(i));
        entry.size = fs.file_size(i);
        entry.pad_file = fs.pad_file_at(i);
        entry.local_path = fs.file_path(i);
        out.total_size += entry.size;

        if (entry.pad_file) continue;
        if (ns_index >= file_paths.size()) break;
        std::vector<std::string> const& segments = file_paths[ns_index];
        ++ns_index;

        if (segments.size() >= 2)
        {
            // `rel_path` keeps the origin host as its first element, so two
            // hosts that publish the same sub-path never collide on disk.
            entry.rel_path = build_rel_path(segments, /*skip_host=*/false);
            std::string const host = ascii_lower(trim(segments[0]));
            if (!host.empty())
            {
                for (auto const& scheme : schemes)
                {
                    std::string const url = build_origin_url(scheme, host, segments);
                    entry.orig_urls.push_back(url);
                    entry.nsfids.push_back(nsfid_of(url));
                }
            }
        }
        out.files.push_back(std::move(entry));
    }

    validate_torrent_file_paths(torrent_file, out.files);
    return out;
}

void validate_torrent_file_paths(std::string const& torrent_file,
                                 std::vector<TorrentFileEntry> const& files)
{
    std::map<std::string, std::string> seen;
    for (TorrentFileEntry const& file : files)
    {
        if (file.pad_file || file.rel_path.empty()) continue;

        std::size_t begin = 0;
        while (begin <= file.rel_path.size())
        {
            std::size_t const end = file.rel_path.find('/', begin);
            std::size_t const segment_end = end == std::string::npos
                                                ? file.rel_path.size() : end;
            std::string_view const segment(file.rel_path.data() + begin,
                                           segment_end - begin);
            if (!is_portable_segment(segment))
                throw Error(ErrorCode::TorrentInvalid,
                            "torrent " + torrent_file +
                                " contains a non-portable file path: " + file.rel_path);
            if (end == std::string::npos) break;
            begin = end + 1;
        }

        auto const inserted = seen.emplace(ascii_lower(file.rel_path), file.rel_path);
        if (!inserted.second)
            throw Error(ErrorCode::TorrentInvalid,
                        "torrent " + torrent_file +
                            " contains case-colliding file paths: " +
                            inserted.first->second + " and " + file.rel_path);
    }
}

SeedPlan build_seed_plan(TorrentInspection const& inspection, std::string const& download_dir)
{
    SeedPlan plan;
    plan.torrenthash = inspection.torrenthash;
    plan.name = inspection.name;
    plan.content_path = absolute_target(download_dir);

    for (auto const& entry : inspection.files)
    {
        if (entry.pad_file) continue;

        SeedFilePlan file;
        file.file_index = entry.file_index;
        file.rel_path = entry.rel_path;
        file.size = entry.size;
        // `downloadFiles()` renames every file to `<download_dir>/<host>/<sub>`;
        // a single-file torrent has no sub-path and keeps the torrent name, the
        // only place `local_path` is needed.
        std::string const target = entry.rel_path.empty()
            ? join_path(plan.content_path, file_name(entry.local_path))
            : join_path(plan.content_path, entry.rel_path);
        file.expected_path = absolute_target(target);

        std::error_code ec;
        bool const regular =
            std::filesystem::is_regular_file(std::filesystem::path(file.expected_path), ec) && !ec;
        file.actual_size = regular ? file_size(file.expected_path) : -1;
        file.present = file.actual_size >= 0 && file.actual_size == file.size;
        if (file.actual_size < 0)
            plan.missing.push_back(file.file_index);
        else if (!file.present)
            plan.size_mismatch.push_back(file.file_index);

        plan.files.push_back(std::move(file));
    }

    // A single-file torrent's payload is the one file, so the root a seeder is
    // handed is the file itself; for a multi-file torrent it is the directory
    // the per-file rename scheme writes below.
    if (plan.files.size() == 1 && plan.files.front().rel_path.empty())
        plan.content_path = plan.files.front().expected_path;

    return plan;
}

void TorrentEngine::add(std::string const& torrenthash, std::string const& torrent_file,
                        std::string const& save_path, std::vector<WantedFile> const& wanted)
{
    if (!m_impl->running || !m_impl->session)
        throw Error(ErrorCode::NotInitialised, "torrent engine is not running");

    m_impl->torrents.erase(torrenthash);

    std::string const bytes = read_file(torrent_file);
    lt::error_code ec;
    lt::load_torrent_limits limits;
    auto atp = lt::load_torrent_buffer(
        lt::span<char const>(bytes.data(), bytes.size()), ec, limits);
    if (ec) throw Error(ErrorCode::TorrentInvalid, "cannot parse torrent " + torrent_file);
    if (!atp.ti || !atp.ti->is_valid())
        throw Error(ErrorCode::TorrentInvalid, "invalid torrent " + torrent_file);

    make_directories(save_path);
    atp.save_path = save_path;

    // Default flags are `paused | auto_managed | update_subscribe |
    // apply_ip_filter | need_save_resume`; a library user drives the torrent
    // itself, so it must not be auto-managed and must not start paused.
    atp.flags &= ~lt::torrent_flags::paused;
    atp.flags &= ~lt::torrent_flags::auto_managed;

    int const num_files = atp.ti->num_files();

    // Only the requested files are fetched; everything else stays at
    // `dont_download` so no bandwidth is spent on content nobody asked for.
    std::vector<lt::download_priority_t> priorities(
        static_cast<std::size_t>(num_files), lt::download_priority_t(lt::dont_download));
    for (WantedFile const& file : wanted)
    {
        if (file.file_index < 0 || file.file_index >= num_files) continue;
        priorities[std::size_t(file.file_index)] =
            lt::download_priority_t(lt::default_priority);
        if (!file.target_path.empty())
        {
            // An absolute destination bypasses the torrent's own layout, so
            // the payload lands exactly where the launcher wants it (usually a
            // content-addressed cache path).
            std::string const destination = absolute_target(file.target_path, save_path);
            atp.renamed_files[lt::file_index_t(file.file_index)] = destination;
            make_directories(parent_path(destination));
        }
    }
    atp.file_priorities = priorities;

    std::string const fastresume_hash = to_hex(atp.ti->info_hashes().v2.to_string());
    load_fastresume(atp, fastresume_hash, m_impl->state_dir);

    for (auto const& tracker : m_impl->extra_trackers)
    {
        if (tracker.empty()) continue;
        atp.trackers.push_back(tracker);
        atp.tracker_tiers.push_back(0);
    }

    lt::torrent_handle handle = m_impl->session->add_torrent(std::move(atp), ec);
    if (ec)
    {
        throw Error(ErrorCode::TorrentUnavailable,
                    "cannot add torrent " + torrenthash + ": " + ec.message());
    }

    m_impl->torrents[torrenthash] = handle;
}

void TorrentEngine::prioritize(std::string const& torrenthash, std::string const& save_path,
                               std::vector<WantedFile> const& wanted)
{
    lt::torrent_handle const* handle = m_impl->find(torrenthash);
    if (handle == nullptr) return;

    auto const ti = handle->torrent_file();
    if (!ti) return;

    int const num_files = ti->num_files();
    std::vector<lt::download_priority_t> priorities(
        static_cast<std::size_t>(num_files), lt::download_priority_t(lt::dont_download));
    for (WantedFile const& file : wanted)
    {
        if (file.file_index < 0 || file.file_index >= num_files) continue;
        priorities[std::size_t(file.file_index)] =
            lt::download_priority_t(lt::default_priority);
        if (!file.target_path.empty())
        {
            // `prioritize_files()` only changes priorities, so a file added to a
            // torrent that is already in the session still needs its destination
            // set explicitly — otherwise libtorrent writes it under the torrent's
            // own layout instead of the requested path.
            std::string const destination = absolute_target(file.target_path, save_path);
            make_directories(parent_path(destination));
            handle->rename_file(lt::file_index_t(file.file_index), destination);
        }
    }
    handle->prioritize_files(priorities);
    // A new batch invalidates the previous batch's byte counters; make the
    // completion logic wait until `total_wanted` reflects this set.
    m_impl->saw_fresh_total.erase(torrenthash);
}

std::string TorrentEngine::fetch_torrent_from_magnet(std::string const& magnet,
                                                     int timeout_seconds,
                                                     CancellationToken const& cancel)
{
    if (!m_impl->running || !m_impl->session)
        throw Error(ErrorCode::NotInitialised, "torrent engine is not running");

    lt::error_code ec;
    lt::add_torrent_params atp = lt::parse_magnet_uri(magnet, ec);
    if (ec) throw Error(ErrorCode::TorrentUnavailable, "invalid magnet link: " + ec.message());

    // The metadata download must not write anything, and it does not need a
    // save path to succeed.
    atp.save_path = m_impl->state_dir;
    atp.flags &= ~lt::torrent_flags::paused;
    atp.flags &= ~lt::torrent_flags::auto_managed;

    lt::torrent_handle handle = m_impl->session->add_torrent(std::move(atp), ec);
    if (ec)
        throw Error(ErrorCode::TorrentUnavailable, "cannot add magnet: " + ec.message());

    using clock = std::chrono::steady_clock;
    auto const started = clock::now();

    // Phase 1: wait for the info-dictionary to arrive over ut_metadata (BEP 9).
    for (;;)
    {
        if (cancel.cancelled() || m_impl->stop_requested())
        {
            m_impl->session->remove_torrent(handle);
            throw Error(ErrorCode::Cancelled, "magnet metadata fetch cancelled");
        }
        if (clock::now() - started > std::chrono::seconds(timeout_seconds))
        {
            m_impl->session->remove_torrent(handle);
            throw Error(ErrorCode::TorrentUnavailable,
                        "timed out waiting for torrent metadata from the swarm");
        }
        lt::torrent_status const st = handle.status();
        if (st.errc)
        {
            m_impl->session->remove_torrent(handle);
            throw Error(ErrorCode::TorrentUnavailable,
                        "magnet metadata download failed: " + st.errc.message());
        }
        if (st.has_metadata) break;

        std::vector<lt::alert*> alerts;
        m_impl->session->pop_alerts(&alerts);
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }

    // Phase 2: ask libtorrent to hand back everything it knows, which — for a
    // v2 torrent — already includes the merkle trees reconstructed from the
    // verified metadata, so `write_torrent_file()` can emit the piece layers.
    handle.save_resume_data();

    std::string result;
    bool saved = false;
    auto const save_deadline = clock::now() + std::chrono::seconds(30);
    while (!saved)
    {
        if (cancel.cancelled() || m_impl->stop_requested())
        {
            m_impl->session->remove_torrent(handle);
            throw Error(ErrorCode::Cancelled, "magnet metadata fetch cancelled");
        }
        if (clock::now() > save_deadline)
        {
            m_impl->session->remove_torrent(handle);
            throw Error(ErrorCode::TorrentUnavailable,
                        "timed out assembling a .torrent from swarm metadata");
        }

        std::vector<lt::alert*> alerts;
        m_impl->session->pop_alerts(&alerts);
        for (lt::alert* alert : alerts)
        {
            auto const* resume = lt::alert_cast<lt::save_resume_data_alert>(alert);
            if (resume == nullptr) continue;
            if (!(resume->handle.info_hashes() == handle.info_hashes())) continue;
            if (!resume->params.ti) continue;
            std::vector<char> const buf =
                lt::write_torrent_file_buf(resume->params, lt::write_torrent_flags_t{});
            result.assign(buf.data(), buf.size());
            saved = true;
            break;
        }
        if (!saved) std::this_thread::sleep_for(std::chrono::milliseconds(50));
    }

    m_impl->session->remove_torrent(handle);
    return result;
}

std::string TorrentEngine::libtorrent_version()
{
    return lt::version();
}

std::string TorrentEngine::proxy_summary() const
{
    return m_impl->proxy_summary.empty() ? "none" : m_impl->proxy_summary;
}

std::string TorrentEngine::proxy_problem() const
{
    return m_impl->proxy_detail;
}

void TorrentEngine::wait_for(std::string const& torrenthash,
                             std::vector<WantedFile> const& wanted,
                             ProgressCallback const& on_progress,
                             CancellationToken const& cancel,
                             std::string const& current_nsfid,
                             std::int64_t expected_total)
{
    // A single group through the batch path: the completion rules, the stall
    // check and the cache flush live in wait_for_all() only, so there is
    // exactly one implementation of "this torrent is finished" in the tree.
    WaitGroup group;
    group.torrenthash = torrenthash;
    group.wanted = wanted;
    group.expected_total = expected_total;
    group.nsfid = current_nsfid;
    // The torrent is added by the caller here, and `already_added` says so: a
    // second add() would be rejected by the session as a duplicate.
    group.already_added = true;

    std::vector<WaitOutcome> const outcomes =
        wait_for_all({group}, 1, 0, 0, 0, expected_total, on_progress, cancel);

    WaitOutcome const& outcome = outcomes.front();
    if (outcome.code == ErrorCode::Ok) return;
    throw Error(outcome.code, outcome.message);
}

std::vector<WaitOutcome> TorrentEngine::wait_for_all(
    std::vector<WaitGroup> const& groups, int max_active, int files_done_base, int files_total,
    std::int64_t bytes_done_base, std::int64_t bytes_total, ProgressCallback const& on_progress,
    CancellationToken const& cancel)
{
    using clock = std::chrono::steady_clock;

    std::vector<WaitOutcome> outcomes(groups.size());
    if (groups.empty()) return outcomes;

    // Torrents are added here, not by the caller, so the session never holds
    // more torrents than `max_active`. That limit cannot be enforced by the
    // poller alone: libtorrent's `active_limit` and `connections_limit` are
    // session-wide, and `max_web_seed_connections` is per torrent, so adding
    // every group up front would transfer every group at once whatever this
    // loop looked at.
    struct Slot {
        std::size_t index = 0;              // position in `groups`
        lt::torrent_handle handle;
        std::int64_t done = 0;
        std::int64_t last_bytes = -1;
        clock::time_point last_change;
        // Set once the torrent reports complete: the payload may still be in
        // libtorrent's disk cache, so the slot lingers until the flush alert.
        bool flushing = false;
        clock::time_point flush_deadline;
        bool stall_retried = false;
    };

    std::vector<Slot> active;
    std::size_t next = 0;
    int const limit = max_active > 0 ? max_active : int(groups.size());

    std::int64_t completed_bytes = bytes_done_base;
    int completed_files = files_done_base;
    std::int64_t reported_bytes = bytes_done_base;

    // The batch's own byte span, for Progress. A caller that only cares about
    // one torrent (wait_for) passes 0 and gets that torrent's size instead.
    std::int64_t batch_total = bytes_total;
    if (batch_total <= 0)
    {
        for (WaitGroup const& group : groups) batch_total += group.expected_total;
    }

    auto fail = [&outcomes](std::size_t index, ErrorCode code, std::string message) {
        outcomes[index].code = code;
        outcomes[index].message = std::move(message);
    };
    auto const pending = [&outcomes](std::size_t index) {
        return outcomes[index].code == ErrorCode::Ok && outcomes[index].message.empty();
    };

    for (;;)
    {
        if (cancel.cancelled() || m_impl->stop_requested())
        {
            // Reported per group rather than thrown: the caller has per-file
            // bookkeeping to do for every group, including the ones that never
            // started, and it is the caller that decides whether a cancelled
            // batch throws.
            for (Slot const& slot : active)
            {
                if (pending(slot.index)) fail(slot.index, ErrorCode::Cancelled, "download cancelled");
            }
            for (std::size_t i = next; i < groups.size(); ++i)
            {
                if (pending(i)) fail(i, ErrorCode::Cancelled, "download cancelled");
            }
            break;
        }

        // -- fill the free slots -------------------------------------------
        while (next < groups.size() && int(active.size()) < limit)
        {
            std::size_t const index = next++;
            WaitGroup const& group = groups[index];
            try
            {
                if (!group.already_added)
                {
                    add(group.torrenthash, group.torrent_file, group.save_path, group.wanted);
                    outcomes[index].added = true;
                }
                else
                {
                    prioritize(group.torrenthash, group.save_path, group.wanted);
                    if (!group.wanted.empty())
                    {
                        // The caller only adds a wanted entry for a file that
                        // was missing, truncated or rejected. The torrent may
                        // still be in the session from an earlier batch and
                        // libtorrent still believes those pieces are present on
                        // disk; without a recheck it reports completion without
                        // fetching anything.
                        if (lt::torrent_handle const* handle = m_impl->find(group.torrenthash))
                            handle->force_recheck();
                    }
                }
            }
            catch (Error const& error)
            {
                // A torrent that cannot be added is a failed group that costs
                // no slot: the next group takes the one it would have used.
                fail(index, error.code(), error.what());
                continue;
            }

            lt::torrent_handle const* found = m_impl->find(group.torrenthash);
            if (found == nullptr)
            {
                fail(index, ErrorCode::TorrentUnavailable, "torrent is not in the session");
                continue;
            }

            Slot slot;
            slot.index = index;
            slot.handle = *found;
            slot.last_change = clock::now();
            active.push_back(std::move(slot));
        }

        if (active.empty() && next >= groups.size()) break;

        // -- one status pass over everything in flight ----------------------
        std::vector<std::size_t> finished;
        std::int64_t active_bytes = 0;
        double active_rate = 0.0;

        for (std::size_t s = 0; s < active.size(); ++s)
        {
            Slot& slot = active[s];
            WaitGroup const& group = groups[slot.index];
            std::string const& hash = group.torrenthash;

            if (slot.flushing)
            {
                // The payload is already complete; its bytes are still part of
                // the batch progress until the flush retires the slot.
                active_bytes += slot.done;
                continue;
            }

            lt::torrent_status const st = slot.handle.status(
                lt::torrent_handle::query_name |
                lt::torrent_handle::query_accurate_download_counters);

            if (st.errc)
            {
                // A storage error means the file cannot be written; a peer
                // error is usually transient and shows up as a plain stall.
                fail(slot.index, ErrorCode::DownloadFailed,
                     "torrent " + hash + ": " + st.errc.message());
                finished.push_back(s);
                continue;
            }
            if (!st.has_metadata)
            {
                // We always hand libtorrent a full .torrent, so this only
                // happens if the metadata is somehow unusable.
                fail(slot.index, ErrorCode::TorrentInvalid,
                     "torrent " + hash + " has no usable metadata");
                finished.push_back(s);
                continue;
            }

            std::int64_t const total =
                st.total_wanted > 0 ? st.total_wanted : group.expected_total;
            std::int64_t const done = st.total_wanted_done;
            slot.done = done;
            active_bytes += done;
            active_rate += double(st.download_payload_rate);

            // Done when every requested file is complete on disk. Byte counters
            // are not enough: a torrent shared between batches still has other
            // files marked, and `total_wanted_done` can lag a piece behind.
            //
            // Use the default (byte-granularity) `file_progress`, NOT the
            // `piece_granularity` variant. piece_granularity rounds each file's
            // progress down to whole pieces that ended inside the file, so a
            // small file that shares its pieces with a neighbour — the last
            // file of a batch, any file smaller than a piece — reports 0
            // forever even once the bytes are on disk. Byte granularity maps
            // have-pieces back to bytes, cannot regress (it only counts hashed
            // pieces), and is exact per file.
            //
            // The per-file check alone still misses one case: a file whose last
            // piece is shared with the implicit v2 padding at the end of the
            // torrent never sees that piece marked `have`, so its progress caps
            // one piece short forever. The torrent-wide byte counters cover
            // that — but only once `prioritize()` has propagated the new wanted
            // set. Right after a reprioritise, `total_wanted`/`total_wanted_done`
            // still describe the PREVIOUS batch (e.g. `done=30 total=30` while
            // the new files sit at 0). So the byte fallback is gated on having
            // observed `total_wanted` grow to the size this call asked for.
            auto const ti_now = slot.handle.torrent_file();
            bool complete = false;
            std::vector<WantedFile> const& wanted = group.wanted;
            if (!wanted.empty())
            {
                std::vector<std::int64_t> file_progress;
                slot.handle.file_progress(file_progress);
                if (ti_now && !file_progress.empty())
                {
                    complete = true;
                    for (WantedFile const& file : wanted)
                    {
                        int const index = file.file_index;
                        if (index < 0) continue;
                        lt::file_index_t const i(index);
                        std::size_t const slot_index = std::size_t(index);
                        if (slot_index >= file_progress.size() ||
                            file_progress[slot_index] < ti_now->layout().file_size(i))
                        {
                            complete = false;
                            break;
                        }
                    }
                }
                if (!complete && ti_now && group.expected_total > 0)
                {
                    // Catch up to this batch's wanted bytes before trusting
                    // the totals.
                    std::int64_t const pl = ti_now->piece_length();
                    if (st.total_wanted >= group.expected_total &&
                        st.total_wanted < group.expected_total + pl)
                    {
                        m_impl->saw_fresh_total.insert(hash);
                    }
                    if (m_impl->saw_fresh_total.count(hash) != 0 &&
                        (st.state == lt::torrent_status::finished ||
                         st.state == lt::torrent_status::seeding ||
                         done >= group.expected_total))
                    {
                        complete = true;
                    }
                    // Last resort, ground truth on disk. The final file of a v2
                    // torrent can share the torrent's last piece with implicit
                    // padding that libtorrent never hashes: every byte is
                    // written correctly, yet the per-file progress stops one
                    // piece short and the state never leaves `downloading`. When
                    // at most one piece is outstanding by libtorrent's own
                    // count, confirm the wanted files are actually on disk at
                    // their full size — the exact property the caller checks
                    // next.
                    if (!complete && (group.expected_total - done) <= pl)
                    {
                        bool all_on_disk = true;
                        for (WantedFile const& file : wanted)
                        {
                            int const index = file.file_index;
                            if (index < 0) continue;
                            lt::file_index_t const i(index);
                            std::int64_t const want = ti_now->layout().file_size(i);
                            std::string const path =
                                file.target_path.empty()
                                    ? join_path(st.save_path, ti_now->layout().file_path(i))
                                    : file.target_path;
                            if (!path_exists(path) || file_size(path) < want)
                            {
                                all_on_disk = false;
                                break;
                            }
                        }
                        if (all_on_disk) complete = true;
                    }
                }
            }
            else
            {
                complete = st.state == lt::torrent_status::seeding ||
                           st.state == lt::torrent_status::finished ||
                           (total > 0 && done >= total);
            }

            // While libtorrent is hashing the files on disk, its progress
            // counters still describe the previous check. Do not treat that
            // stale state as completion.
            if (st.state == lt::torrent_status::checking_files ||
                st.state == lt::torrent_status::checking_resume_data)
                complete = false;

            if (complete)
            {
                // The piece counters above are in-memory: libtorrent can report
                // a file as complete while its bytes are still sitting in the
                // disk cache. The caller verifies the files right after this
                // returns, so hand the data to the operating system first —
                // without this the download is "done" but the file does not
                // exist yet.
                slot.handle.flush_cache();
                slot.flushing = true;
                slot.flush_deadline = clock::now() + std::chrono::seconds(60);
                continue;
            }

            // Stall detection: no payload bytes for the configured window. This
            // is independent of the peer count on purpose. A hung web seed holds
            // a live TCP connection and never sends a byte, so `num_peers` is
            // non-zero and the old "no peers and no rate" test never fired;
            // meanwhile no socket-level timeout applies, because the connection
            // is never idle from the transport's point of view.
            if (done != slot.last_bytes)
            {
                slot.last_bytes = done;
                slot.last_change = clock::now();
            }
            else if (m_impl->stall_timeout_seconds > 0 &&
                     clock::now() - slot.last_change >
                         std::chrono::seconds(m_impl->stall_timeout_seconds))
            {
                if (!slot.stall_retried)
                {
                    // A peer or URL seed can go silent without closing its
                    // socket. Re-announce once and give the transfer another
                    // full window before treating the torrent as stuck.
                    slot.stall_retried = true;
                    slot.last_bytes = done;
                    slot.last_change = clock::now();
                    try
                    {
                        slot.handle.force_reannounce(
                            0, lt::torrent_handle::ignore_min_interval);
                    }
                    catch (std::exception const&)
                    {
                        // An announce failure is only advisory; the retry
                        // window still runs, and the second stall fails below.
                    }
                    continue;
                }
                std::string const window = std::to_string(m_impl->stall_timeout_seconds);
                if (st.num_peers == 0)
                {
                    fail(slot.index, ErrorCode::DownloadFailed,
                         "torrent " + hash + ": no progress and no connected peers for " +
                             window + "s");
                }
                else
                {
                    fail(slot.index, ErrorCode::DownloadFailed,
                         "torrent " + hash + ": no progress for " + window +
                             "s despite " + std::to_string(st.num_peers) +
                             " connected peer(s)");
                }
                finished.push_back(s);
            }
        }

        // -- drain alerts ---------------------------------------------------
        // One queue for the whole session, so an error has to be attributed to
        // the group that owns the handle rather than to whichever group happens
        // to be polled. This is also why the batch is polled from one thread:
        // two threads calling pop_alerts() would steal each other's alerts and
        // the cache-flush wait below would sit out its full budget.
        std::vector<lt::alert*> alerts;
        m_impl->session->pop_alerts(&alerts);
        for (lt::alert* alert : alerts)
        {
            if (auto const* flushed = lt::alert_cast<lt::cache_flushed_alert>(alert))
            {
                for (Slot& slot : active)
                {
                    if (!slot.flushing) continue;
                    if (slot.handle.info_hashes() != flushed->handle.info_hashes()) continue;
                    WaitGroup const& group = groups[slot.index];
                    try {
                        for (WantedFile const& wanted : group.wanted) {
                            std::string const path = absolute_target(wanted.target_path, group.save_path);
                            if (!path_exists(path))
                                throw Error(ErrorCode::StorageFailure,
                                            "completed file is missing: " + path);
                            sync_file(path);
                        }
                    }
                    catch (Error const& error) {
                        fail(slot.index, error.code(),
                             "torrent " + group.torrenthash + ": " + error.what());
                    }
                    finished.push_back(std::size_t(&slot - active.data()));
                }
                continue;
            }
            if (auto const* error = lt::alert_cast<lt::torrent_error_alert>(alert))
            {
                if (!error->error) continue;
                for (std::size_t s = 0; s < active.size(); ++s)
                {
                    Slot const& slot = active[s];
                    if (slot.handle.info_hashes() != error->handle.info_hashes()) continue;
                    WaitGroup const& group = groups[slot.index];
                    int const storage_value = error->error.value();
#if defined(_WIN32)
                    bool const no_space = storage_value == ENOSPC ||
                                          storage_value == 112 || storage_value == 39;
#else
                    bool const no_space = storage_value == ENOSPC;
#endif
                    fail(slot.index,
                         no_space ? ErrorCode::DiskFull : ErrorCode::DownloadFailed,
                         "torrent " + group.torrenthash + ": " + error->error.message());
                    finished.push_back(s);
                }
            }
        }

        // -- aggregate progress ---------------------------------------------
        // One Progress describes the whole batch: `current_nsfid` names the
        // first still-pending group, since a single callback cannot carry
        // several torrents at once.
        if (on_progress)
        {
            std::string current;
            for (Slot const& slot : active)
            {
                current = groups[slot.index].nsfid;
                break;
            }
            if (current.empty() && next < groups.size()) current = groups[next].nsfid;

            Progress progress;
            progress.files_done = completed_files;
            progress.files_total = files_total;
            progress.bytes_done = completed_bytes + active_bytes;
            if (progress.bytes_done < reported_bytes) progress.bytes_done = reported_bytes;
            else reported_bytes = progress.bytes_done;
            progress.bytes_total = batch_total;
            if (progress.bytes_total < progress.bytes_done) progress.bytes_total = progress.bytes_done;
            progress.current_nsfid = current;
            progress.rate = active_rate;
            fill_aggregate(progress);
            on_progress(progress);
        }

        // -- retire finished slots ------------------------------------------
        if (!finished.empty())
        {
            std::sort(finished.begin(), finished.end());
            finished.erase(std::unique(finished.begin(), finished.end()), finished.end());
            for (auto i = finished.rbegin(); i != finished.rend(); ++i)
            {
                Slot const& slot = active[*i];
                if (outcomes[slot.index].code == ErrorCode::Ok)
                {
                    // Flushed and verified: its bytes move from "live" to
                    // "already delivered", so they stop being double counted.
                    completed_bytes += slot.done;
                    completed_files += int(groups[slot.index].wanted.size());
                }
                active.erase(active.begin() + std::ptrdiff_t(*i));
            }
        }

        // The last transfer may retire before the next poll: emit a terminal
        // frame here so consumers always see files_done == files_total and
        // current_nsfid empty, even when every slot completed in one pass.
        if (on_progress && active.empty() && next >= groups.size())
        {
            Progress progress;
            progress.files_done = completed_files;
            progress.files_total = files_total;
            progress.bytes_done = std::max(completed_bytes, reported_bytes);
            reported_bytes = progress.bytes_done;
            progress.bytes_total = std::max(batch_total, progress.bytes_done);
            progress.rate = 0.0;
            fill_aggregate(progress);
            on_progress(progress);
        }

        bool const flushing = std::any_of(active.begin(), active.end(),
                                          [](Slot const& slot) { return slot.flushing; });
        if (flushing)
        {
            // A flush is a disk round trip, not a network wait: poll it at the
            // cadence the single-torrent path always used, so the flush is
            // noticed as soon as the alert arrives.
            std::this_thread::sleep_for(std::chrono::milliseconds(20));

            // Silence from the disk after 60 s is a failure, not a slow disk;
            // report it rather than wait forever.
            clock::time_point const now = clock::now();
            std::vector<bool> expired(active.size(), false);
            bool any_expired = false;
            for (std::size_t s = 0; s < active.size(); ++s)
            {
                if (!active[s].flushing || now < active[s].flush_deadline) continue;
                WaitGroup const& group = groups[active[s].index];
                fail(active[s].index, ErrorCode::DownloadFailed,
                     "torrent " + group.torrenthash +
                         ": the disk cache was not flushed within 60s");
                expired[s] = true;
                any_expired = true;
            }
            if (any_expired)
            {
                std::vector<Slot> kept;
                kept.reserve(active.size());
                for (std::size_t s = 0; s < active.size(); ++s)
                {
                    if (!expired[s]) kept.push_back(std::move(active[s]));
                }
                active.swap(kept);
            }
            continue;
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }

    return outcomes;
}

void TorrentEngine::fill_aggregate(Progress& progress) const
{
    if (!m_impl) return;
    progress.torrents = int(m_impl->torrents.size());
    for (auto const& entry : m_impl->torrents)
    {
        if (!entry.second.is_valid()) continue;
        lt::torrent_status const st = entry.second.status();
        progress.upload_rate += double(st.upload_payload_rate);
        progress.download_rate += double(st.download_payload_rate);
        progress.num_peers += int(st.num_peers);
        progress.num_seeds += int(st.num_seeds);
        progress.total_upload += std::int64_t(st.total_upload);
        progress.total_download += std::int64_t(st.total_download);
    }
}


void TorrentEngine::remove(std::string const& torrenthash)
{
    m_impl->gate.forget(torrenthash);
    discard_fastresume(m_impl->state_dir, torrenthash);
    auto const i = m_impl->torrents.find(torrenthash);
    if (i == m_impl->torrents.end()) return;
    if (m_impl->session && i->second.is_valid())
    {
        // The payload on disk is the whole point of the cache, so never ask
        // libtorrent to delete files.
        m_impl->session->remove_torrent(i->second);
    }
    m_impl->torrents.erase(i);
}

// ---------------------------------------------------------------------------
// Seeding
// ---------------------------------------------------------------------------

namespace {

/**
 * Maps a libtorrent `torrent_status::state_t` plus its seeding flag onto the
 * stable 0..5 classification the public `SeedStatus::state` string is derived
 * from. Kept in one place so the mapping cannot drift between the C++ and C ABI.
 */
int classify_seed_state(lt::torrent_status const& st)
{
    if (st.errc) return 5;
    switch (st.state)
    {
    case lt::torrent_status::checking_files:
    case lt::torrent_status::checking_resume_data:
        return 0;
    case lt::torrent_status::seeding:
        return 2;
    case lt::torrent_status::finished:
        return 3;
    default:
        break;
    }
    if (st.is_seeding) return 2;
    if (st.progress >= 1.0f) return 3;
    return 1;
}

} // anonymous namespace

std::string TorrentEngine::seed(std::string const& torrent_file, std::string const& save_path,
                                std::string const& content_path, bool* resumed_out)
{
    if (resumed_out) *resumed_out = false;
    if (!m_impl->running || !m_impl->session)
        throw Error(ErrorCode::NotInitialised, "torrent engine is not running");

    // Refusing here rather than after the hash check keeps the failure cheap and
    // the message about the network: a launcher on a metered link learns why it
    // cannot seed without a torrent file being read first.
    if (char const* why = SeedGate::refusal(m_impl->cost, m_impl->policy); why != nullptr)
        throw Error(ErrorCode::UploadDisabled, std::string("seeding is disabled: ") + why);

    std::string const bytes = read_file(torrent_file);
    lt::error_code ec;
    lt::load_torrent_limits limits;
    auto atp = lt::load_torrent_buffer(
        lt::span<char const>(bytes.data(), bytes.size()), ec, limits);
    if (ec) throw Error(ErrorCode::TorrentInvalid, "cannot parse torrent " + torrent_file);
    if (!atp.ti || !atp.ti->is_valid())
        throw Error(ErrorCode::TorrentInvalid, "invalid torrent " + torrent_file);
    if (!atp.ti->info_hashes().has_v2())
        throw Error(ErrorCode::TorrentInvalid,
                    "torrent " + torrent_file + " has no BitTorrent v2 info-hash");

    std::string const torrenthash = to_hex(atp.ti->info_hashes().v2.to_string());
    if (m_impl->torrents.count(torrenthash) != 0) return torrenthash;

    lt::file_storage const& fs = atp.ti->layout();
    int const num_files = fs.num_files();

    // A single-file torrent names its one file directly; a multi-file torrent
    // nests every file under `info["name"]`. Distinguish them so `content_path`
    // can mean "the file" or "the payload directory" without ambiguity.
    bool const single_file =
        num_files == 1 && std::string(fs.file_path(lt::file_index_t(0))).find_first_of("/\\") ==
                              std::string::npos;

    std::string effective_save;
    if (!content_path.empty())
    {
        if (single_file)
        {
            // `content_path` is the payload file itself.
            effective_save = parent_path(content_path);
            atp.renamed_files[lt::file_index_t(0)] = absolute_target(content_path, std::string());
        }
        else
        {
            // `content_path` is the directory that plays the role of the
            // torrent's root (normally equal to `info["name"]`). Rename every
            // file under it explicitly, so seeding also works when the payload
            // was laid out by this SDK's per-file rename scheme rather than by
            // the torrent's own names.
            effective_save = parent_path(content_path);
            for (lt::file_index_t const i : fs.file_range())
            {
                if (fs.pad_file_at(i)) continue;
                std::string const rel = fs.file_path(i);
                // file_path() uses the platform separator, so split on either a
                // forward slash or a backslash to strip the torrent's own
                // top-level name component.
                auto const slash = rel.find_first_of("/\\");
                std::string const below =
                    slash == std::string::npos ? rel : rel.substr(slash + 1);
                std::string const target =
                    below.empty() ? content_path : content_path + "/" + below;
                atp.renamed_files[i] = absolute_target(target, std::string());
            }
        }
    }
    else
    {
        if (save_path.empty())
            throw Error(ErrorCode::InvalidArgument,
                        "seeding needs either a save_path or a content_path");
        effective_save = save_path;
    }

    make_directories(effective_save);
    atp.save_path = effective_save;

    atp.flags &= ~lt::torrent_flags::paused;
    atp.flags &= ~lt::torrent_flags::auto_managed;
    // Do not set seed_mode: a real hash check proves the bytes are intact
    // before we advertise them, which is what a responsible seeder must do.

    // Every file is wanted; a seeder serves the whole torrent.
    atp.file_priorities.assign(std::size_t(num_files),
                               lt::download_priority_t(lt::default_priority));

    bool const resumed = load_fastresume(atp, torrenthash, m_impl->state_dir);

    for (auto const& tracker : m_impl->extra_trackers)
    {
        if (tracker.empty()) continue;
        atp.trackers.push_back(tracker);
        atp.tracker_tiers.push_back(0);
    }

    lt::torrent_handle handle = m_impl->session->add_torrent(std::move(atp), ec);
    if (ec)
        throw Error(ErrorCode::TorrentUnavailable,
                    "cannot add torrent for seeding " + torrenthash + ": " + ec.message());

    m_impl->torrents[torrenthash] = handle;
    // Verify what is on disk against the torrent's hashes so the handle reaches
    // the `seeding` state instead of claiming to have data it does not.
    if (!resumed) handle.force_recheck();
    if (resumed_out) *resumed_out = resumed;
    return torrenthash;
}

std::string TorrentEngine::seed_mapped(std::string const& torrent_file, std::string const& save_path,
                                       std::vector<WantedFile> const& present,
                                       std::vector<int> const& absent, bool* resumed_out)
{
    if (resumed_out) *resumed_out = false;
    if (!m_impl->running || !m_impl->session)
        throw Error(ErrorCode::NotInitialised, "torrent engine is not running");

    std::string const bytes = read_file(torrent_file);
    lt::error_code ec;
    lt::load_torrent_limits limits;
    auto atp = lt::load_torrent_buffer(lt::span<char const>(bytes.data(), bytes.size()), ec, limits);
    if (ec) throw Error(ErrorCode::TorrentInvalid, "cannot parse torrent " + torrent_file);
    if (!atp.ti || !atp.ti->is_valid())
        throw Error(ErrorCode::TorrentInvalid, "invalid torrent " + torrent_file);
    if (!atp.ti->info_hashes().has_v2())
        throw Error(ErrorCode::TorrentInvalid,
                    "torrent " + torrent_file + " has no BitTorrent v2 info-hash");

    std::string const torrenthash = to_hex(atp.ti->info_hashes().v2.to_string());
    // Re-seeding the same version twice is a no-op: the handle already points at
    // the caller's files, and re-adding would be rejected as a duplicate.
    if (m_impl->torrents.count(torrenthash) != 0) return torrenthash;

    lt::file_storage const& fs = atp.ti->layout();
    int const num_files = fs.num_files();

    if (present.empty())
        throw Error(ErrorCode::InvalidArgument,
                    "seed_mapped needs at least one file to seed in " + torrent_file);

    atp.file_priorities.assign(std::size_t(num_files), lt::download_priority_t(lt::dont_download));
    for (WantedFile const& want : present) {
        if (want.file_index < 0 || want.file_index >= num_files)
            throw Error(ErrorCode::InvalidArgument,
                        "file_index " + std::to_string(want.file_index) + " is out of range");
        if (want.target_path.empty())
            throw Error(ErrorCode::InvalidArgument, "every seeded file needs a target_path");
        atp.file_priorities[std::size_t(want.file_index)] =
            lt::download_priority_t(lt::default_priority);
        atp.renamed_files[lt::file_index_t(want.file_index)] =
            absolute_target(want.target_path, save_path);
    }
    for (int const index : absent) {
        if (index < 0 || index >= num_files) continue;
        atp.file_priorities[std::size_t(index)] = lt::download_priority_t(lt::dont_download);
    }

    // `save_path` is only a base: every seeded file is renamed to an absolute
    // path derived from it, so nothing is ever written below it.
    std::string effective_save = save_path;
    if (effective_save.empty())
        effective_save = parent_path(absolute_target(present.front().target_path, std::string()));
    make_directories(effective_save);
    atp.save_path = effective_save;

    atp.flags &= ~lt::torrent_flags::paused;
    atp.flags &= ~lt::torrent_flags::auto_managed;

    bool const resumed = load_fastresume(atp, torrenthash, m_impl->state_dir);

    for (auto const& tracker : m_impl->extra_trackers) {
        if (tracker.empty()) continue;
        atp.trackers.push_back(tracker);
        atp.tracker_tiers.push_back(0);
    }

    lt::torrent_handle handle = m_impl->session->add_torrent(std::move(atp), ec);
    if (ec)
        throw Error(ErrorCode::TorrentUnavailable,
                    "cannot add torrent for seeding " + torrenthash + ": " + ec.message());

    m_impl->torrents[torrenthash] = handle;
    if (!resumed) handle.force_recheck();
    if (resumed_out) *resumed_out = resumed;
    return torrenthash;
}

TorrentSeedState TorrentEngine::seed_status(std::string const& torrenthash)
{
    lt::torrent_handle const* found = m_impl->find(torrenthash);
    if (found == nullptr)
        throw Error(ErrorCode::TorrentUnavailable,
                    "torrent is not in the session: " + torrenthash);

    lt::torrent_status const st = found->status(
        lt::torrent_handle::query_name |
        lt::torrent_handle::query_accurate_download_counters);

    TorrentSeedState out;
    out.torrenthash = torrenthash;
    out.name = st.name;
    out.state = classify_seed_state(st);
    out.progress = st.progress;
    out.total_size = st.total_wanted > 0 ? st.total_wanted : st.total;
    out.total_done = st.total_wanted_done;
    out.total_upload = st.total_upload;
    out.total_download = st.total_download;
    out.upload_rate = double(st.upload_rate);
    out.download_rate = double(st.download_rate);
    out.num_peers = st.num_peers;
    out.num_seeds = st.num_seeds;
    out.num_complete = st.num_complete;
    return out;
}

void TorrentEngine::pause_seed(std::string const& torrenthash)
{
    lt::torrent_handle const* found = m_impl->find(torrenthash);
    if (found == nullptr) return;
    // An explicit call takes ownership of the pause: the policy must not resume
    // this torrent later behind the caller's back.
    m_impl->gate.forget(torrenthash);
    found->pause();
}

void TorrentEngine::resume_seed(std::string const& torrenthash)
{
    lt::torrent_handle const* found = m_impl->find(torrenthash);
    if (found == nullptr) return;
    m_impl->gate.forget(torrenthash);
    found->resume();
    // A resumed torrent must not be re-adopted by the auto-manager, which could
    // pause it again on its own schedule.
    found->unset_flags(lt::torrent_flags::auto_managed);
}

TorrentSeedState TorrentEngine::seed_service(std::string const& torrenthash, int run_for_ms)
{
    lt::torrent_handle const* found = m_impl->find(torrenthash);
    if (found == nullptr)
        throw Error(ErrorCode::TorrentUnavailable,
                    "torrent is not in the session: " + torrenthash);

    // Drain pending alerts so the queue cannot grow without bound while a
    // daemon keeps this torrent alive for hours.
    std::vector<lt::alert*> alerts;
    m_impl->session->pop_alerts(&alerts);

    if (run_for_ms > 0)
    {
        using clock = std::chrono::steady_clock;
        auto const deadline = clock::now() + std::chrono::milliseconds(run_for_ms);
        while (clock::now() < deadline && !m_impl->stop_requested())
        {
            lt::torrent_status const st = found->status();
            if (st.is_seeding || st.errc) break;
            std::this_thread::sleep_for(std::chrono::milliseconds(50));
            m_impl->session->pop_alerts(&alerts);
        }
    }
    return seed_status(torrenthash);
}

// ---------------------------------------------------------------------------
// Upload budget
// ---------------------------------------------------------------------------

void TorrentEngine::set_upload_limits(UploadLimits const& limits)
{
    if (limits.rate_limit < 0 || limits.daily_limit < 0)
        throw Error(ErrorCode::InvalidArgument, "upload limits cannot be negative");

    m_impl->limits = limits;
    // Re-deriving the effective rate here is what lets a launcher lift a spent
    // allowance (or tighten the rate) while the session is already seeding.
    m_impl->apply_budget();
    m_impl->save_upload_usage(true);
}

void TorrentEngine::apply_options(ClientOptions const& options)
{
    if (!m_impl->running || !m_impl->session) return;

    m_impl->stall_timeout_seconds = options.stall_timeout_seconds;

    lt::settings_pack pack;
    pack.set_str(lt::settings_pack::user_agent, options.user_agent);
    pack.set_bool(lt::settings_pack::enable_dht, options.enable_dht);
    pack.set_bool(lt::settings_pack::enable_lsd, options.enable_lsd);
    pack.set_int(lt::settings_pack::ns_source_filter,
                 static_cast<int>(options.source_filter));
    pack.set_int(lt::settings_pack::max_web_seed_connections,
                 options.max_web_seed_connections > 0 ? options.max_web_seed_connections : 32);
    pack.set_int(lt::settings_pack::connections_limit, connection_limit_for(options));
    apply_web_seed_switch_settings(pack, options);
    m_impl->session->apply_settings(std::move(pack));
    m_impl->apply_budget();
}

void TorrentEngine::set_stop_flag(std::atomic<bool> const* stop)
{
    m_impl->stop = stop;
}

UploadLimits TorrentEngine::upload_limits() const{
    return m_impl->limits;
}

void TorrentEngine::set_upload_policy(UploadPolicy const& policy)
{
    m_impl->policy = policy;
    if (policy.detect_network_cost)
    {
        if (!m_impl->cost_source) m_impl->cost_source = make_platform_network_cost_source();
    }
    else
    {
        // Detection off means the launcher is authoritative; whatever cost is
        // recorded now stays until the launcher changes it.
        m_impl->cost_source.reset();
    }
    m_impl->apply_budget();
}

UploadPolicy TorrentEngine::upload_policy() const
{
    return m_impl->policy;
}

void TorrentEngine::set_network_cost(NetworkCost cost)
{
    m_impl->cost = cost;
    // Unknown hands the decision back to detection, which is the only way a
    // launcher can undo an explicit answer.
    m_impl->cost_declared = cost != NetworkCost::Unknown;
    m_impl->apply_budget();
}

NetworkCost TorrentEngine::network_cost() const
{
    return m_impl->cost;
}

std::size_t TorrentEngine::policy_paused_count() const
{
    return m_impl->gate.paused().size();
}

std::int64_t TorrentEngine::service_upload_budget()
{
    if (!m_impl->running) return m_impl->usage.bytes;
    // Cost detection runs first: a link that just turned metered must pause
    // seeding in the same tick it was noticed in.
    m_impl->refresh_network_cost();
    m_impl->accumulate_upload_usage();
    return m_impl->usage.bytes;
}

std::int64_t TorrentEngine::uploaded_today() const
{
    return m_impl->usage.bytes;
}

} // namespace detail
} // namespace nodestone
