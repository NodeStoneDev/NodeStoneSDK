// ns5e_engine.cpp - the narrow, callback-free C++ shim over libtorrent.
//
// See ns5e.h for the ABI contract. This file contains only mechanics:
//   * one libtorrent session per ns5e_session handle,
//   * adding / removing / pausing / resuming / rechecking torrents,
//   * file priorities, add-time renames, initial peers, file listing,
//   * polling snapshots and a bounded fastresume/session-state save on stop.
//
// Nothing here calls back into Rust, keeps pointers passed by the caller
// after a call returns, or implements product policy (selection, seeding state
// machine, upload quota, fastresume fingerprints).

#include "ns5e.h"

#include <libtorrent/add_torrent_params.hpp>
#include <libtorrent/alert.hpp>
#include <libtorrent/alert_types.hpp>
#include <libtorrent/download_priority.hpp>
#include <libtorrent/error_code.hpp>
#include <libtorrent/file_storage.hpp>
#include <libtorrent/info_hash.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/magnet_uri.hpp>
#include <libtorrent/read_resume_data.hpp>
#include <libtorrent/session.hpp>
#include <libtorrent/session_handle.hpp>
#include <libtorrent/session_params.hpp>
#include <libtorrent/settings_pack.hpp>
#include <libtorrent/span.hpp>
#include <libtorrent/torrent_flags.hpp>
#include <libtorrent/torrent_handle.hpp>
#include <libtorrent/torrent_info.hpp>
#include <libtorrent/torrent_status.hpp>
#include <libtorrent/version.hpp>
#include <libtorrent/write_resume_data.hpp>

#include <boost/asio/ip/address.hpp>
#include <boost/asio/ip/tcp.hpp>
#include <boost/system/error_code.hpp>

#include <algorithm>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <exception>
#include <filesystem>
#include <fstream>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <system_error>
#include <thread>
#include <utility>
#include <vector>

// The engine is written against the stable libtorrent 2.x ABI.
#if defined(TORRENT_ABI_VERSION) && TORRENT_ABI_VERSION != 2
#error "ns5e_engine.cpp requires libtorrent built with TORRENT_ABI_VERSION=2"
#endif

namespace lt = libtorrent;
namespace fs = std::filesystem;

// Opaque handles named by ns5e.h. They live in the global namespace so the
// Rust side can treat them as plain pointers.
struct ns5e_torrent_info
{
    struct FileRow
    {
        ns5e_file_entry entry;
        std::string path; // relative to save path, '/' separators
    };

    std::string name;
    std::string hash_v1; // lowercase hex, empty when absent
    std::string hash_v2; // lowercase hex, empty when absent
    std::int64_t total_size = 0;
    std::int32_t piece_length = 0;
    std::vector<FileRow> files;
};

struct ns5e_session
{
    // Serializes every call on this handle. libtorrent's own session is
    // thread-safe, but the torrent table and the shutdown transition are not.
    std::mutex mutex;
    std::unique_ptr<lt::session> session;
    std::map<std::string, lt::torrent_handle> torrents;
    std::vector<std::string> extra_trackers;
    std::string state_dir;
    bool shut_down = false;
};

namespace {

// ---------------------------------------------------------------------------
// Thread-local last error
// ---------------------------------------------------------------------------

thread_local std::uint32_t t_last_error_code = 0;
thread_local std::string t_last_error_message;

int32_t set_error(int32_t code, std::string const& message)
{
    t_last_error_code = static_cast<std::uint32_t>(code);
    t_last_error_message = message;
    return code;
}

void clear_last_error()
{
    t_last_error_code = 0;
    t_last_error_message.clear();
}

// Internal error carrier; translated to set_error() at the C boundary.
struct shim_error
{
    int32_t code;
    std::string message;
};

[[noreturn]] void throw_error(int32_t code, std::string message)
{
    throw shim_error{code, std::move(message)};
}

template <typename R, typename Fn>
R call(Fn&& fn)
{
    clear_last_error();
    try
    {
        return fn();
    }
    catch (shim_error const& e)
    {
        return static_cast<R>(set_error(e.code, e.message));
    }
    catch (std::system_error const& e)
    {
        return static_cast<R>(set_error(NS5E_ERR_LIBTORRENT, std::string("libtorrent operation failed: ") + e.what()));
    }
    catch (std::exception const& e)
    {
        return static_cast<R>(set_error(NS5E_ERR_INTERNAL, std::string("engine operation failed: ") + e.what()));
    }
    catch (...)
    {
        return static_cast<R>(set_error(NS5E_ERR_INTERNAL, "engine operation failed: unknown C++ exception"));
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

std::string hex_of(std::string const& raw)
{
    static char const digits[] = "0123456789abcdef";
    std::string out(raw.size() * 2, '\0');
    std::size_t i = 0;
    for (unsigned char const c : raw)
    {
        out[i++] = digits[c >> 4];
        out[i++] = digits[c & 0x0f];
    }
    return out;
}

// Torrent ids are the lowercase v2 info-hash when the torrent has one,
// otherwise the v1 info-hash.
std::string id_from_hashes(lt::info_hash_t const& hashes)
{
    if (hashes.has_v2()) return hex_of(hashes.v2.to_string());
    return hex_of(hashes.v1.to_string());
}

std::string error_code_message(lt::error_code const& ec)
{
    if (!ec) return std::string();
    return ec.message() + " (code " + std::to_string(ec.value()) + ")";
}

// Copy a UTF-8 string into a caller buffer, truncating at a code point
// boundary and always NUL-terminating when the buffer has room.
void copy_c_string_trunc(std::string const& s, char* buffer, int32_t capacity)
{
    if (!buffer || capacity <= 0) return;
    std::size_t const max_bytes = static_cast<std::size_t>(capacity - 1);
    std::size_t n = std::min(s.size(), max_bytes);
    if (n < s.size())
    {
        while (n > 0 && (static_cast<unsigned char>(s[n]) & 0xC0) == 0x80) --n;
    }
    if (n > 0) std::memcpy(buffer, s.data(), n);
    buffer[n] = '\0';
}

// Implements the string copy convention from ns5e.h. Validation of the
// buffer happens here; on a bad capacity the error is stored and returned.
int32_t copy_string_result(std::string const& s, char* buffer, int32_t capacity)
{
    if (capacity < 0) return set_error(NS5E_ERR_INVALID_ARGUMENT, "buffer capacity must be non-negative");
    if (capacity > 0 && !buffer) return set_error(NS5E_ERR_INVALID_ARGUMENT, "buffer is null");
    if (s.size() > static_cast<std::size_t>(INT32_MAX))
        return set_error(NS5E_ERR_OUT_OF_RANGE, "string is too long for a 32-bit length");
    copy_c_string_trunc(s, buffer, capacity);
    return static_cast<int32_t>(s.size());
}

// ---------------------------------------------------------------------------
// Filesystem helpers. All paths travel as UTF-8 and are converted with
// fs::u8path so non-ASCII paths survive on Windows.
// ---------------------------------------------------------------------------

bool ensure_directory(std::string const& path_utf8, std::string* error)
{
    std::error_code ec;
    fs::path const p = fs::u8path(path_utf8);
    if (fs::exists(p, ec))
    {
        if (fs::is_directory(p, ec)) return true;
        if (error) *error = "path exists but is not a directory: " + path_utf8;
        return false;
    }
    fs::create_directories(p, ec);
    if (ec)
    {
        if (error) *error = "cannot create directory " + path_utf8 + ": " + ec.message();
        return false;
    }
    return true;
}

bool ensure_parent_directory(std::string const& target_path_utf8, std::string* error)
{
    fs::path const p = fs::u8path(target_path_utf8);
    if (!p.has_parent_path()) return true;
    std::string const parent = p.parent_path().u8string();
    if (parent.empty()) return true;
    return ensure_directory(parent, error);
}

bool write_file_atomic(std::string const& path_utf8, std::string_view data, std::string* error)
{
    fs::path const target = fs::u8path(path_utf8);
    std::error_code ec;
    if (target.has_parent_path())
    {
        fs::create_directories(target.parent_path(), ec);
        if (ec)
        {
            if (error) *error = "cannot create directory for " + path_utf8 + ": " + ec.message();
            return false;
        }
    }
    fs::path tmp = target;
    tmp += ".tmp";
    {
        std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
        if (!out)
        {
            if (error) *error = "cannot open " + path_utf8 + " for writing";
            return false;
        }
        out.write(data.data(), static_cast<std::streamsize>(data.size()));
        out.flush();
        if (!out)
        {
            if (error) *error = "cannot write " + path_utf8;
            out.close();
            std::error_code cleanup;
            fs::remove(tmp, cleanup);
            return false;
        }
    }
    fs::rename(tmp, target, ec);
    if (ec)
    {
        // Windows refuses to rename over an existing file.
        std::error_code ignored;
        fs::remove(target, ignored);
        ec.clear();
        fs::rename(tmp, target, ec);
        if (ec)
        {
            if (error) *error = "cannot replace " + path_utf8 + ": " + ec.message();
            std::error_code cleanup;
            fs::remove(tmp, cleanup);
            return false;
        }
    }
    return true;
}

bool read_file_binary(std::string const& path_utf8, std::string* out)
{
    std::ifstream in(fs::u8path(path_utf8), std::ios::binary);
    if (!in) return false;
    in.seekg(0, std::ios::end);
    std::streamoff const end = in.tellg();
    if (end < 0) return false;
    in.seekg(0, std::ios::beg);
    out->resize(static_cast<std::size_t>(end));
    if (end > 0) in.read(&(*out)[0], end);
    return static_cast<bool>(in) || end == 0;
}

std::string resume_file_path(std::string const& state_dir, std::string const& id)
{
    fs::path p = fs::u8path(state_dir);
    p /= "fastresume";
    p /= id + ".resume";
    return p.u8string();
}

// Parse a numeric "ip:port" / "[ipv6]:port" peer. Host names are rejected on
// purpose: resolving them would need a blocking resolver inside the shim.
bool parse_numeric_endpoint(std::string const& text, boost::asio::ip::tcp::endpoint* out, std::string* error)
{
    std::string host;
    std::string port_text;
    if (!text.empty() && text[0] == '[')
    {
        std::size_t const close = text.find(']');
        if (close == std::string::npos || close + 1 >= text.size() || text[close + 1] != ':')
        {
            if (error) *error = "invalid peer '" + text + "': expected [ipv6]:port";
            return false;
        }
        host = text.substr(1, close - 1);
        port_text = text.substr(close + 2);
    }
    else
    {
        std::size_t const colon = text.rfind(':');
        if (colon == std::string::npos)
        {
            if (error) *error = "invalid peer '" + text + "': expected ip:port";
            return false;
        }
        host = text.substr(0, colon);
        port_text = text.substr(colon + 1);
    }
    if (host.empty() || port_text.empty())
    {
        if (error) *error = "invalid peer '" + text + "': missing host or port";
        return false;
    }
    unsigned long port = 0;
    for (char const c : port_text)
    {
        if (c < '0' || c > '9' || port > 65535)
        {
            if (error) *error = "invalid peer '" + text + "': bad port";
            return false;
        }
        port = port * 10 + static_cast<unsigned long>(c - '0');
    }
    if (port == 0 || port > 65535)
    {
        if (error) *error = "invalid peer '" + text + "': port out of range";
        return false;
    }
    boost::system::error_code ec;
    auto const addr = boost::asio::ip::make_address(host, ec);
    if (ec)
    {
        if (error) *error = "invalid peer address '" + text + "': a numeric IP address is required";
        return false;
    }
    *out = boost::asio::ip::tcp::endpoint(addr, static_cast<unsigned short>(port));
    return true;
}

int32_t map_state(lt::torrent_status::state_t state)
{
    switch (state)
    {
        case lt::torrent_status::checking_files: return NS5E_TORRENT_STATE_CHECKING_FILES;
        case lt::torrent_status::checking_resume_data: return NS5E_TORRENT_STATE_CHECKING_RESUME_DATA;
        case lt::torrent_status::downloading_metadata: return NS5E_TORRENT_STATE_DOWNLOADING_METADATA;
        case lt::torrent_status::downloading: return NS5E_TORRENT_STATE_DOWNLOADING;
        case lt::torrent_status::finished: return NS5E_TORRENT_STATE_FINISHED;
        case lt::torrent_status::seeding: return NS5E_TORRENT_STATE_SEEDING;
        default: return NS5E_TORRENT_STATE_UNKNOWN;
    }
}

std::unique_ptr<ns5e_torrent_info> make_torrent_info(lt::torrent_info const& ti)
{
    auto out = std::make_unique<ns5e_torrent_info>();
    out->name = ti.name();
    lt::info_hash_t const& hashes = ti.info_hashes();
    if (hashes.has_v1()) out->hash_v1 = hex_of(hashes.v1.to_string());
    if (hashes.has_v2()) out->hash_v2 = hex_of(hashes.v2.to_string());
    out->total_size = static_cast<std::int64_t>(ti.total_size());
    out->piece_length = static_cast<std::int32_t>(ti.piece_length());
    lt::file_storage const& fs = ti.layout();
    for (lt::file_index_t const index : fs.file_range())
    {
        ns5e_torrent_info::FileRow row;
        row.entry.index = static_cast<int32_t>(static_cast<int>(index));
        row.entry.pad_file = fs.pad_file_at(index) ? 1 : 0;
        row.entry.offset = static_cast<int64_t>(fs.file_offset(index));
        row.entry.size = static_cast<int64_t>(fs.file_size(index));
        row.path = fs.file_path(index);
        for (char& c : row.path)
            if (c == '\\') c = '/';
        out->files.push_back(std::move(row));
    }
    return out;
}

// Look up a live torrent handle or throw a descriptive shim_error.
lt::torrent_handle& find_handle_locked(ns5e_session& self, char const* id)
{
    if (!self.session) throw_error(NS5E_ERR_NOT_RUNNING, "session is shut down");
    if (!id) throw_error(NS5E_ERR_INVALID_ARGUMENT, "torrent id is null");
    auto it = self.torrents.find(std::string(id));
    if (it == self.torrents.end()) throw_error(NS5E_ERR_NOT_FOUND, std::string("torrent not found: ") + id);
    if (!it->second.is_valid()) throw_error(NS5E_ERR_NOT_FOUND, std::string("torrent handle is no longer valid: ") + id);
    return it->second;
}

// Stop the session: ask every live torrent for fresh resume data (bounded
// wait, at most 1 second), write <state_dir>/fastresume/<id>.resume and
// session.state, release all handles and destroy the lt::session. Idempotent.
int32_t shutdown_locked(ns5e_session& self)
{
    if (self.shut_down) return NS5E_OK;
    self.shut_down = true;
    bool persist_ok = true;
    std::string persist_error;

    if (self.session)
    {
        if (!self.state_dir.empty())
        {
            // Drop alerts queued before shutdown so they cannot be matched
            // against the save-resume requests below.
            std::vector<lt::alert*> alerts;
            self.session->pop_alerts(&alerts);

            std::vector<std::pair<std::string, lt::torrent_handle>> pending;
            for (auto& entry : self.torrents)
            {
                lt::torrent_handle const& handle = entry.second;
                if (!handle.is_valid()) continue;
                // A stale resume blob must not survive if the save below fails.
                std::error_code ec;
                fs::remove(fs::u8path(resume_file_path(self.state_dir, entry.first)), ec);
                try
                {
                    handle.save_resume_data();
                    pending.emplace_back(entry.first, handle);
                }
                catch (std::exception const&)
                {
                    // A torrent that cannot provide resume data simply starts
                    // from a fresh check next time.
                }
            }

            auto const deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
            std::vector<lt::alert*> incoming;
            while (!pending.empty() && std::chrono::steady_clock::now() < deadline)
            {
                incoming.clear();
                self.session->pop_alerts(&incoming);
                for (lt::alert* raw : incoming)
                {
                    if (auto const* saved = lt::alert_cast<lt::save_resume_data_alert>(raw))
                    {
                        lt::info_hash_t const hashes = saved->handle.info_hashes();
                        for (auto it = pending.begin(); it != pending.end(); ++it)
                        {
                            if (it->second.info_hashes() == hashes)
                            {
                                try
                                {
                                    std::vector<char> const bytes = lt::write_resume_data_buf(saved->params);
                                    if (!bytes.empty())
                                    {
                                        std::string err;
                                        if (!write_file_atomic(resume_file_path(self.state_dir, it->first),
                                                               std::string_view(bytes.data(), bytes.size()), &err))
                                        {
                                            persist_ok = false;
                                            persist_error = err;
                                        }
                                    }
                                }
                                catch (std::exception const& e)
                                {
                                    persist_ok = false;
                                    persist_error = e.what();
                                }
                                pending.erase(it);
                                break;
                            }
                        }
                    }
                    else if (auto const* failed = lt::alert_cast<lt::save_resume_data_failed_alert>(raw))
                    {
                        lt::info_hash_t const hashes = failed->handle.info_hashes();
                        for (auto it = pending.begin(); it != pending.end(); ++it)
                        {
                            if (it->second.info_hashes() == hashes)
                            {
                                pending.erase(it);
                                break;
                            }
                        }
                    }
                }
                if (!pending.empty()) std::this_thread::sleep_for(std::chrono::milliseconds(10));
            }

            try
            {
                lt::session_params const state = self.session->session_state(lt::save_state_flags_t::all());
                std::vector<char> const bytes = lt::write_session_params_buf(state, lt::save_state_flags_t::all());
                if (!bytes.empty())
                {
                    std::string err;
                    if (!write_file_atomic((fs::u8path(self.state_dir) / "session.state").u8string(),
                                           std::string_view(bytes.data(), bytes.size()), &err))
                    {
                        persist_ok = false;
                        persist_error = err;
                    }
                }
            }
            catch (std::exception const& e)
            {
                persist_ok = false;
                persist_error = e.what();
            }
        }

        // libtorrent torrent handles must be released before the session
        // object is destroyed; they hold references into the session.
        self.torrents.clear();
        try
        {
            self.session.reset();
        }
        catch (std::exception const& e)
        {
            persist_ok = false;
            persist_error = e.what();
        }
    }
    else
    {
        self.torrents.clear();
    }

    if (!persist_ok)
        return set_error(NS5E_ERR_IO, "session state could not be saved: " + persist_error);
    return NS5E_OK;
}

} // namespace

// ---------------------------------------------------------------------------
// Exported C ABI
// ---------------------------------------------------------------------------

extern "C" {

uint32_t ns5e_last_error_code(void)
{
    return t_last_error_code;
}

int32_t ns5e_last_error_message(char* buffer, int32_t capacity)
{
    if (capacity < 0) return NS5E_ERR_INVALID_ARGUMENT;
    if (capacity > 0 && !buffer) return NS5E_ERR_INVALID_ARGUMENT;
    if (t_last_error_message.size() > static_cast<std::size_t>(INT32_MAX)) return NS5E_ERR_OUT_OF_RANGE;
    copy_c_string_trunc(t_last_error_message, buffer, capacity);
    return static_cast<int32_t>(t_last_error_message.size());
}

void ns5e_last_error_clear(void)
{
    clear_last_error();
}

uint32_t ns5e_abi_version(void)
{
    return NS5E_ABI_VERSION;
}

const char* ns5e_libtorrent_version(void)
{
    return LIBTORRENT_VERSION;
}

int32_t ns5e_session_create(ns5e_session_config const* config, ns5e_session** out_session)
{
    return call<int32_t>([&]() -> int32_t {
        if (!out_session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "out_session is null");
        *out_session = nullptr;
        if (!config) throw_error(NS5E_ERR_INVALID_ARGUMENT, "config is null");
        if (!config->download_dir || !*config->download_dir)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "download_dir is required");
        if (config->extra_tracker_count < 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "extra_tracker_count must be non-negative");
        if (config->extra_tracker_count > 0 && !config->extra_trackers)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "extra_trackers is null");
        if (config->listen_port_start < 0 || config->listen_port_start > 65535 ||
            config->listen_port_end < 0 || config->listen_port_end > 65535)
            throw_error(NS5E_ERR_OUT_OF_RANGE, "listen port must be within 0..=65535");
        if (config->upload_rate_limit < 0 || config->upload_rate_limit > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NS5E_ERR_OUT_OF_RANGE, "upload_rate_limit must be within 0..=2147483647");
        if (config->source_filter < 0 || config->source_filter > 2)
            throw_error(NS5E_ERR_OUT_OF_RANGE, "source_filter must be 0, 1, or 2");
        if (config->max_web_seed_connections < 0)
            throw_error(NS5E_ERR_OUT_OF_RANGE, "max_web_seed_connections must not be negative");

        std::vector<std::string> trackers;
        for (int32_t i = 0; i < config->extra_tracker_count; ++i)
        {
            char const* tracker = config->extra_trackers[i];
            if (!tracker || !*tracker)
                throw_error(NS5E_ERR_INVALID_ARGUMENT, "extra_trackers contains an empty entry");
            trackers.emplace_back(tracker);
        }

        int32_t const listen_start = config->listen_port_start > 0 ? config->listen_port_start : 6881;
        int32_t const listen_end = config->listen_port_end > listen_start ? config->listen_port_end : listen_start;

        std::string err;
        if (!ensure_directory(config->download_dir, &err))
            throw_error(NS5E_ERR_IO, err);
        std::string const state_dir = config->state_dir && *config->state_dir ? std::string(config->state_dir) : std::string();
        if (!state_dir.empty() && !ensure_directory(state_dir, &err))
            throw_error(NS5E_ERR_IO, err);

        lt::settings_pack pack;
        pack.set_str(lt::settings_pack::listen_interfaces,
                     "0.0.0.0:" + std::to_string(listen_start) + ",[::]:" + std::to_string(listen_start));
        pack.set_int(lt::settings_pack::max_retry_port_bind, listen_end - listen_start);
        // If the configured port is taken, let the OS pick one instead of
        // running with no sockets at all.
        pack.set_bool(lt::settings_pack::listen_system_port_fallback, true);
        pack.set_int(lt::settings_pack::alert_mask,
                     lt::alert_category::error | lt::alert_category::status | lt::alert_category::storage);
        pack.set_bool(lt::settings_pack::enable_dht, config->enable_dht != 0);
        pack.set_bool(lt::settings_pack::enable_lsd, config->enable_lsd != 0);
        pack.set_bool(lt::settings_pack::allow_multiple_connections_per_ip, true);
        pack.set_int(lt::settings_pack::ns_source_filter, config->source_filter);
        pack.set_int(lt::settings_pack::max_web_seed_connections,
                     config->max_web_seed_connections > 0
                         ? config->max_web_seed_connections
                         : 32);
        // Match the 0.4.x web-seed switch defaults for installs built
        // outside the legacy SDK settings path.
        pack.set_int(lt::settings_pack::ns_web_seed_stall_timeout, 15);
        pack.set_int(lt::settings_pack::ns_web_seed_stall_rate, 1);
        pack.set_int(lt::settings_pack::ns_web_seed_stall_limit, 24);
        if (config->upload_rate_limit > 0)
            pack.set_int(lt::settings_pack::upload_rate_limit, static_cast<int>(config->upload_rate_limit));
        if (config->user_agent && *config->user_agent)
            pack.set_str(lt::settings_pack::user_agent, config->user_agent);

        lt::session_params params(std::move(pack));
        if (!state_dir.empty())
        {
            // Pick up where a previous run left off (DHT nodes, listen port).
            // A corrupt state file is ignored; settings always stay ours.
            std::string buf;
            if (read_file_binary((fs::u8path(state_dir) / "session.state").u8string(), &buf) && !buf.empty())
            {
                try
                {
                    lt::session_params restored = lt::read_session_params(
                        lt::span<char const>(buf.data(), buf.size()), lt::save_state_flags_t::all());
                    restored.settings = params.settings;
                    params = std::move(restored);
                }
                catch (std::exception const&)
                {
                }
            }
        }

        auto created = std::make_unique<ns5e_session>();
        created->state_dir = state_dir;
        created->extra_trackers = std::move(trackers);
        created->session = std::make_unique<lt::session>(std::move(params));
        *out_session = created.release();
        return NS5E_OK;
    });
}

int32_t ns5e_session_shutdown(ns5e_session* session)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        return shutdown_locked(*session);
    });
}

void ns5e_session_destroy(ns5e_session* session)
{
    if (!session) return;
    {
        // Nothing can race with destroy by contract (the caller releases its
        // handle), but the lock keeps the shutdown transition consistent.
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->shut_down) shutdown_locked(*session);
    }
    delete session;
}

int32_t ns5e_session_listen_port(ns5e_session* session)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NS5E_ERR_NOT_RUNNING, "session is shut down");
        unsigned short const port = session->session->listen_port();
        return static_cast<int32_t>(port);
    });
}

int32_t ns5e_session_set_upload_rate_limit(ns5e_session* session, int64_t bytes_per_second)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (bytes_per_second < 0 || bytes_per_second > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NS5E_ERR_OUT_OF_RANGE, "upload rate limit must be within 0..=2147483647");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NS5E_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        pack.set_int(lt::settings_pack::upload_rate_limit, static_cast<int>(bytes_per_second));
        session->session->apply_settings(pack);
        return NS5E_OK;
    });
}

int32_t ns5e_session_add_torrent(ns5e_session* session, ns5e_add_torrent_params const* params,
                                 char* id_buffer, int32_t id_capacity)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (!params) throw_error(NS5E_ERR_INVALID_ARGUMENT, "params is null");
        if (!id_buffer) throw_error(NS5E_ERR_INVALID_ARGUMENT, "id_buffer is null");
        // Validate the output buffer before adding anything: a torrent that
        // was added but whose id the caller cannot learn would be unreachable.
        if (id_capacity < NS5E_MAX_ID_LEN)
            throw_error(NS5E_ERR_BUFFER_TOO_SMALL, "id_buffer must hold at least NS5E_MAX_ID_LEN bytes");
        id_buffer[0] = '\0';

        bool const has_bytes = params->torrent_bytes != nullptr;
        if (has_bytes && params->torrent_bytes_len <= 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "torrent_bytes_len must be positive");
        if (!has_bytes && params->torrent_bytes_len != 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "torrent_bytes_len is set but torrent_bytes is null");
        bool const has_magnet = params->magnet_uri && *params->magnet_uri;
        if (has_bytes == has_magnet)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "provide exactly one of torrent_bytes and magnet_uri");
        if (!params->save_path || !*params->save_path)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "save_path is required");
        if (params->flags & ~(NS5E_ADD_PAUSED | NS5E_ADD_SEED_MODE | NS5E_ADD_FORCE_RECHECK))
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "unknown add flag bits");
        if (params->selected_file_count < 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "selected_file_count must be non-negative");
        if (params->selected_file_count > 0 && !params->selected_files)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "selected_files is null");
        if (params->rename_count < 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "rename_count must be non-negative");
        if (params->rename_count > 0 && !params->renames)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "renames is null");
        if (params->resume_data_len < 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "resume_data_len must be non-negative");
        if (params->resume_data_len > 0 && !params->resume_data)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "resume_data is null");
        if (params->initial_peer_count < 0)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "initial_peer_count must be non-negative");
        if (params->initial_peer_count > 0 && !params->initial_peers)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "initial_peers is null");

        std::lock_guard<std::mutex> lock(session->mutex);
        ns5e_session& self = *session;
        if (!self.session) throw_error(NS5E_ERR_NOT_RUNNING, "session is shut down");

        std::string err;
        if (!ensure_directory(params->save_path, &err)) throw_error(NS5E_ERR_IO, err);

        lt::add_torrent_params atp;
        if (has_bytes)
        {
            lt::error_code ec;
            lt::load_torrent_limits limits{};
            atp = lt::load_torrent_buffer(
                lt::span<char const>(reinterpret_cast<char const*>(params->torrent_bytes),
                                     static_cast<std::size_t>(params->torrent_bytes_len)),
                ec, limits);
            if (ec || !atp.ti || !atp.ti->is_valid())
                throw_error(NS5E_ERR_INVALID_TORRENT,
                            "invalid torrent: " + (ec ? error_code_message(ec) : std::string("missing torrent info")));
            if (!atp.info_hashes.has_v1() && !atp.info_hashes.has_v2())
                atp.info_hashes = atp.ti->info_hashes();

            int32_t const num_files = atp.ti->num_files();
            if (params->selected_files != nullptr)
            {
                atp.file_priorities.assign(static_cast<std::size_t>(num_files), lt::dont_download);
                for (int32_t i = 0; i < params->selected_file_count; ++i)
                {
                    int32_t const index = params->selected_files[i];
                    if (index < 0 || index >= num_files)
                        throw_error(NS5E_ERR_OUT_OF_RANGE, "selected file index out of range: " + std::to_string(index));
                    atp.file_priorities[static_cast<std::size_t>(index)] = lt::default_priority;
                }
            }
            for (int32_t i = 0; i < params->rename_count; ++i)
            {
                ns5e_file_rename const& rename = params->renames[i];
                if (rename.file_index < 0 || rename.file_index >= num_files)
                    throw_error(NS5E_ERR_OUT_OF_RANGE, "rename file index out of range: " + std::to_string(rename.file_index));
                if (!rename.target_path || !*rename.target_path)
                    throw_error(NS5E_ERR_INVALID_ARGUMENT, "rename target_path is empty");
                if (!ensure_parent_directory(rename.target_path, &err)) throw_error(NS5E_ERR_IO, err);
                atp.renamed_files[lt::file_index_t(static_cast<int>(rename.file_index))] = rename.target_path;
            }
        }
        else
        {
            if (params->flags & NS5E_ADD_SEED_MODE)
                throw_error(NS5E_ERR_INVALID_ARGUMENT, "seed_mode requires a .torrent (a magnet has no metadata)");
            if (params->flags & NS5E_ADD_FORCE_RECHECK)
                throw_error(NS5E_ERR_INVALID_ARGUMENT, "force_recheck requires a .torrent");
            if (params->selected_files != nullptr || params->selected_file_count > 0)
                throw_error(NS5E_ERR_INVALID_ARGUMENT, "file selection requires a .torrent");
            if (params->rename_count > 0)
                throw_error(NS5E_ERR_INVALID_ARGUMENT, "renames require a .torrent");
            if (params->resume_data_len > 0)
                throw_error(NS5E_ERR_INVALID_ARGUMENT, "resume data requires a .torrent");

            lt::error_code ec;
            atp = lt::parse_magnet_uri(std::string_view(params->magnet_uri), ec);
            if (ec)
                throw_error(NS5E_ERR_INVALID_TORRENT, "invalid magnet URI: " + error_code_message(ec));
            if (!atp.info_hashes.has_v1() && !atp.info_hashes.has_v2())
                throw_error(NS5E_ERR_INVALID_TORRENT, "magnet URI contains no info-hash");
        }

        atp.save_path = params->save_path;

        if (params->resume_data_len > 0)
        {
            lt::error_code ec;
            lt::add_torrent_params resume = lt::read_resume_data(
                lt::span<char const>(reinterpret_cast<char const*>(params->resume_data),
                                     static_cast<std::size_t>(params->resume_data_len)),
                ec);
            if (ec)
                throw_error(NS5E_ERR_RESUME_INVALID, "invalid resume data: " + error_code_message(ec));
            if (!(resume.info_hashes == atp.info_hashes))
                throw_error(NS5E_ERR_RESUME_INVALID, "resume data info-hash does not match the torrent");
            // A resume blob is untrusted input: keep only completion/verification
            // state. Save path, renames, priorities and trackers stay as passed.
            atp.have_pieces = std::move(resume.have_pieces);
            atp.unfinished_pieces = std::move(resume.unfinished_pieces);
            atp.verified_pieces = std::move(resume.verified_pieces);
            atp.merkle_trees = std::move(resume.merkle_trees);
            atp.merkle_tree_mask = std::move(resume.merkle_tree_mask);
            atp.verified_leaf_hashes = std::move(resume.verified_leaf_hashes);
        }

        for (int32_t i = 0; i < params->initial_peer_count; ++i)
        {
            char const* peer = params->initial_peers[i];
            if (!peer) throw_error(NS5E_ERR_INVALID_ARGUMENT, "initial_peers contains a null entry");
            boost::asio::ip::tcp::endpoint endpoint;
            std::string peer_error;
            if (!parse_numeric_endpoint(peer, &endpoint, &peer_error))
                throw_error(NS5E_ERR_INVALID_ARGUMENT, peer_error);
            atp.peers.push_back(endpoint);
        }

        for (std::string const& tracker : self.extra_trackers)
        {
            atp.trackers.push_back(tracker);
            atp.tracker_tiers.push_back(0);
        }

        atp.flags |= lt::torrent_flags::duplicate_is_error;
        atp.flags &= ~lt::torrent_flags::paused;
        atp.flags &= ~lt::torrent_flags::auto_managed;
        if (params->flags & NS5E_ADD_PAUSED) atp.flags |= lt::torrent_flags::paused;
        if (params->flags & NS5E_ADD_SEED_MODE) atp.flags |= lt::torrent_flags::seed_mode;

        std::string const id = id_from_hashes(atp.info_hashes);
        if (self.torrents.count(id)) throw_error(NS5E_ERR_DUPLICATE, "torrent is already added: " + id);

        lt::error_code ec;
        lt::torrent_handle handle = self.session->add_torrent(std::move(atp), ec);
        if (ec)
        {
            if (ec.value() == static_cast<int>(lt::errors::duplicate_torrent))
                throw_error(NS5E_ERR_DUPLICATE, "torrent is already added: " + id);
            throw_error(NS5E_ERR_INVALID_TORRENT, "torrent could not be added: " + error_code_message(ec));
        }

        std::string const key = id_from_hashes(handle.info_hashes());
        if (self.torrents.count(key))
        {
            // libtorrent handed back an already-present torrent (a v1/v2 alias
            // of one of ours); reject without touching the existing entry.
            throw_error(NS5E_ERR_DUPLICATE, "torrent is already added: " + key);
        }

        if (params->flags & NS5E_ADD_FORCE_RECHECK) handle.force_recheck();
        self.torrents.emplace(key, handle);

        if (key.size() >= static_cast<std::size_t>(NS5E_MAX_ID_LEN))
            throw_error(NS5E_ERR_INTERNAL, "torrent id is longer than NS5E_MAX_ID_LEN");
        std::memcpy(id_buffer, key.data(), key.size());
        id_buffer[key.size()] = '\0';
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_status(ns5e_session* session, char const* id,
                                    ns5e_torrent_status* out_status, char* error_buffer,
                                    int32_t error_capacity)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (!id) throw_error(NS5E_ERR_INVALID_ARGUMENT, "torrent id is null");
        if (!out_status) throw_error(NS5E_ERR_INVALID_ARGUMENT, "out_status is null");
        if (error_capacity < 0) throw_error(NS5E_ERR_INVALID_ARGUMENT, "error_capacity must be non-negative");
        if (error_capacity > 0 && !error_buffer)
            throw_error(NS5E_ERR_INVALID_ARGUMENT, "error_buffer is null with non-zero capacity");
        if (error_buffer && error_capacity > 0) error_buffer[0] = '\0';
        *out_status = ns5e_torrent_status{};

        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        // Accurate counters include partially downloaded blocks in total_done.
        lt::torrent_status const st = handle.status(lt::torrent_handle::query_accurate_download_counters);
        bool const paused = static_cast<bool>(handle.flags() & lt::torrent_flags::paused);

        out_status->state = map_state(st.state);
        out_status->has_metadata = st.has_metadata ? 1 : 0;
        out_status->is_seeding = st.is_seeding ? 1 : 0;
        out_status->is_finished = st.is_finished ? 1 : 0;
        out_status->is_paused = paused ? 1 : 0;
        out_status->errc = st.errc ? st.errc.value() : 0;
        out_status->progress = st.progress;
        out_status->num_peers = st.num_peers;
        out_status->num_seeds = st.num_seeds;
        out_status->num_complete = st.num_complete;
        out_status->num_incomplete = st.num_incomplete;
        out_status->total = static_cast<std::int64_t>(st.total);
        out_status->total_done = static_cast<std::int64_t>(st.total_done);
        out_status->total_wanted = static_cast<std::int64_t>(st.total_wanted);
        out_status->total_wanted_done = static_cast<std::int64_t>(st.total_wanted_done);
        out_status->total_upload = static_cast<std::int64_t>(st.total_upload);
        out_status->total_download = static_cast<std::int64_t>(st.total_download);
        out_status->upload_payload_rate = st.upload_payload_rate;
        out_status->download_payload_rate = st.download_payload_rate;
        std::string const message = st.errc ? error_code_message(st.errc) : std::string();
        copy_c_string_trunc(message, error_buffer, error_capacity);
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_info(ns5e_session* session, char const* id, ns5e_torrent_info** out_info)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (!out_info) throw_error(NS5E_ERR_INVALID_ARGUMENT, "out_info is null");
        *out_info = nullptr;
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NS5E_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
        *out_info = make_torrent_info(*ti).release();
        return NS5E_OK;
    });
}

int64_t ns5e_session_torrent_export(ns5e_session* session, char const* id, uint8_t* buffer, int64_t capacity)
{
    return call<int64_t>([&]() -> int64_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (capacity < 0) throw_error(NS5E_ERR_INVALID_ARGUMENT, "capacity must be non-negative");
        if (capacity > 0 && !buffer) throw_error(NS5E_ERR_INVALID_ARGUMENT, "buffer is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NS5E_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);

        lt::add_torrent_params tmp;
        tmp.ti = std::const_pointer_cast<lt::torrent_info>(ti);
        std::vector<char> const bytes = lt::write_torrent_file_buf(tmp, lt::write_flags::allow_missing_piece_layer);
        std::int64_t const needed = static_cast<std::int64_t>(bytes.size());
        if (buffer && capacity > 0 && !bytes.empty())
        {
            std::size_t const to_copy = static_cast<std::size_t>(std::min<std::int64_t>(capacity, needed));
            std::memcpy(buffer, bytes.data(), to_copy);
        }
        return needed;
    });
}

int32_t ns5e_session_torrent_pause(ns5e_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        handle.pause();
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_resume(ns5e_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        // The SDK drives torrents itself; libtorrent's queue must not resume a
        // torrent the caller paused.
        handle.unset_flags(lt::torrent_flags::auto_managed);
        handle.resume();
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_force_recheck(ns5e_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        handle.force_recheck();
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_set_file_priorities(ns5e_session* session, char const* id,
                                                 int32_t const* selected_files, int32_t selected_count)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (selected_count < 0) throw_error(NS5E_ERR_INVALID_ARGUMENT, "selected_count must be non-negative");
        if (selected_count > 0 && !selected_files) throw_error(NS5E_ERR_INVALID_ARGUMENT, "selected_files is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NS5E_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
        int32_t const num_files = ti->num_files();
        std::vector<lt::download_priority_t> priorities(static_cast<std::size_t>(num_files), lt::dont_download);
        if (!selected_files)
        {
            std::fill(priorities.begin(), priorities.end(), lt::default_priority);
        }
        else
        {
            for (int32_t i = 0; i < selected_count; ++i)
            {
                int32_t const index = selected_files[i];
                if (index < 0 || index >= num_files)
                    throw_error(NS5E_ERR_OUT_OF_RANGE, "selected file index out of range: " + std::to_string(index));
                priorities[static_cast<std::size_t>(index)] = lt::default_priority;
            }
        }
        handle.prioritize_files(priorities);
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_rename_file(ns5e_session* session, char const* id,
                                         int32_t file_index, char const* target_path)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        if (file_index < 0) throw_error(NS5E_ERR_OUT_OF_RANGE, "file_index must be non-negative");
        if (!target_path || !*target_path) throw_error(NS5E_ERR_INVALID_ARGUMENT, "target_path is empty");
        std::string err;
        if (!ensure_parent_directory(target_path, &err)) throw_error(NS5E_ERR_IO, err);
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NS5E_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
        if (file_index >= ti->num_files())
            throw_error(NS5E_ERR_OUT_OF_RANGE, "file index out of range: " + std::to_string(file_index));
        // Asynchronous inside libtorrent; completion is reported via alerts
        // that this callback-free shim intentionally does not surface.
        handle.rename_file(lt::file_index_t(static_cast<int>(file_index)), std::string(target_path));
        return NS5E_OK;
    });
}

int32_t ns5e_session_torrent_remove(ns5e_session* session, char const* id, int32_t delete_files)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NS5E_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        if (delete_files)
            session->session->remove_torrent(handle, lt::session_handle::delete_files);
        else
            session->session->remove_torrent(handle);
        session->torrents.erase(std::string(id));
        return NS5E_OK;
    });
}

int32_t ns5e_torrent_parse(uint8_t const* bytes, int64_t length, ns5e_torrent_info** out_info)
{
    return call<int32_t>([&]() -> int32_t {
        if (!out_info) throw_error(NS5E_ERR_INVALID_ARGUMENT, "out_info is null");
        *out_info = nullptr;
        if (!bytes) throw_error(NS5E_ERR_INVALID_ARGUMENT, "bytes is null");
        if (length <= 0) throw_error(NS5E_ERR_INVALID_TORRENT, "torrent bytes are empty");
        lt::error_code ec;
        lt::load_torrent_limits limits{};
        lt::add_torrent_params const atp = lt::load_torrent_buffer(
            lt::span<char const>(reinterpret_cast<char const*>(bytes), static_cast<std::size_t>(length)),
            ec, limits);
        if (ec || !atp.ti || !atp.ti->is_valid())
            throw_error(NS5E_ERR_INVALID_TORRENT,
                        "invalid torrent: " + (ec ? error_code_message(ec) : std::string("missing torrent info")));
        *out_info = make_torrent_info(*atp.ti).release();
        return NS5E_OK;
    });
}

void ns5e_torrent_info_free(ns5e_torrent_info* info)
{
    delete info;
}

const char* ns5e_torrent_info_name(ns5e_torrent_info const* info)
{
    return info ? info->name.c_str() : "";
}

const char* ns5e_torrent_info_hash_v1(ns5e_torrent_info const* info)
{
    return info ? info->hash_v1.c_str() : "";
}

const char* ns5e_torrent_info_hash_v2(ns5e_torrent_info const* info)
{
    return info ? info->hash_v2.c_str() : "";
}

int64_t ns5e_torrent_info_total_size(ns5e_torrent_info const* info)
{
    return info ? info->total_size : 0;
}

int32_t ns5e_torrent_info_piece_length(ns5e_torrent_info const* info)
{
    return info ? info->piece_length : 0;
}

int32_t ns5e_torrent_info_num_files(ns5e_torrent_info const* info)
{
    return info ? static_cast<int32_t>(info->files.size()) : 0;
}

int32_t ns5e_torrent_info_file(ns5e_torrent_info const* info, int32_t file_index, ns5e_file_entry* out_entry)
{
    return call<int32_t>([&]() -> int32_t {
        if (!info) throw_error(NS5E_ERR_INVALID_ARGUMENT, "torrent info is null");
        if (!out_entry) throw_error(NS5E_ERR_INVALID_ARGUMENT, "out_entry is null");
        if (file_index < 0 || file_index >= static_cast<int32_t>(info->files.size()))
            throw_error(NS5E_ERR_OUT_OF_RANGE, "file index out of range: " + std::to_string(file_index));
        *out_entry = info->files[static_cast<std::size_t>(file_index)].entry;
        return NS5E_OK;
    });
}

int32_t ns5e_torrent_info_file_path(ns5e_torrent_info const* info, int32_t file_index,
                                    char* buffer, int32_t capacity)
{
    return call<int32_t>([&]() -> int32_t {
        if (!info) throw_error(NS5E_ERR_INVALID_ARGUMENT, "torrent info is null");
        if (file_index < 0 || file_index >= static_cast<int32_t>(info->files.size()))
            throw_error(NS5E_ERR_OUT_OF_RANGE, "file index out of range: " + std::to_string(file_index));
        return copy_string_result(info->files[static_cast<std::size_t>(file_index)].path, buffer, capacity);
    });
}

} // extern "C"
