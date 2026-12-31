// nse_engine.cpp - the narrow, callback-free native shim over libtorrent.
//
// See nse.h for the ABI contract. This file contains only mechanics:
//   * one libtorrent session per nse_session handle,
//   * adding / removing / pausing / resuming / rechecking torrents,
//   * file priorities, add-time renames, initial peers, file listing,
//   * polling snapshots and a bounded fastresume/session-state save on stop.
//
// Nothing here calls back into Rust, keeps pointers passed by the caller
// after a call returns, or implements product policy (selection, seeding state
// machine, upload quota, fastresume fingerprints).

#include "nse.h"
#include "nse_layout.h"
#include "nse_layout_fingerprint.h"

#include <libtorrent/add_torrent_params.hpp>
#include <libtorrent/alert.hpp>
#include <libtorrent/alert_types.hpp>
#include <libtorrent/download_priority.hpp>
#include <libtorrent/error_code.hpp>
#include <libtorrent/file_storage.hpp>
#include <libtorrent/info_hash.hpp>
#include <libtorrent/ip_filter.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/magnet_uri.hpp>
#include <libtorrent/portmap.hpp>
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
#include <type_traits>
#include <atomic>
#include <cctype>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <exception>
#include <filesystem>
#include <fstream>
#include <initializer_list>
#include <map>
#include <memory>
#include <mutex>
#include <sstream>
#include <string>
#include <string_view>
#include <system_error>
#include <thread>
#include <utility>
#include <vector>
#include <iomanip>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0601 // Network List Manager (Windows 7 API).
#endif
#include <windows.h>
#include <objbase.h>
#include <initguid.h>
#include <netlistmgr.h>
#include <io.h>
#include <process.h>
#else
#include <cerrno>
#include <fcntl.h>
#include <unistd.h>
#endif

// The engine is written against the stable libtorrent 2.x ABI.
#if defined(TORRENT_ABI_VERSION) && TORRENT_ABI_VERSION != 2
#error "nse_engine.cpp requires libtorrent built with TORRENT_ABI_VERSION=2"
#endif

#if !defined(NSE_LAYOUT_TRIM_LEVEL) || !defined(NSE_TRIM_LEVEL)
#error "nse_engine.cpp requires the generated nse_layout.h and NSE_TRIM_LEVEL"
#endif
static_assert(NSE_LAYOUT_TRIM_LEVEL == NSE_TRIM_LEVEL,
              "libtorrent trim level stamp does not match the SDK trim level");

namespace lt = libtorrent;
namespace fs = std::filesystem;

namespace {
// libtorrent-ns added ns_tls_ca_bundle after the published 2.1.3-ns.3 sys
// payload; only settings_pack values it defines are referenced so the shim
// still builds against both header sets.
template <typename T, typename = void>
struct has_ns_tls_ca_bundle : std::false_type
{
};

template <typename T>
struct has_ns_tls_ca_bundle<T, std::void_t<decltype(T::ns_tls_ca_bundle)>> : std::true_type
{
};

template <typename Pack>
void set_ns_tls_ca_bundle(Pack& pack, std::string const& bundle_path)
{
    if constexpr (has_ns_tls_ca_bundle<Pack>::value)
        pack.set_str(Pack::ns_tls_ca_bundle, bundle_path);
}

constexpr lt::alert_category_t kDefaultAlertMask =
    lt::alert_category::error | lt::alert_category::status | lt::alert_category::storage
    | lt::alert_category::port_mapping;
constexpr lt::alert_category_t kDiagnosticAlertMask =
    kDefaultAlertMask | lt::alert_category::peer | lt::alert_category::connect
    | lt::alert_category::tracker | lt::alert_category::file_progress
    | lt::alert_category::piece_progress | lt::alert_category::block_progress;
constexpr int kDefaultAlertQueueSize = 2000;
constexpr int kDiagnosticAlertQueueSize = 10000;
constexpr std::size_t kDiagnosticEventLimit = 10000;

} // namespace

// Opaque handles named by nse.h. They live in the global namespace so the
// Rust side can treat them as plain pointers.
struct nse_torrent_info
{
    struct FileRow
    {
        nse_file_entry entry;
        std::string path; // relative to save path, '/' separators
    };

    std::string name;
    std::string hash_v1; // lowercase hex, empty when absent
    std::string hash_v2; // lowercase hex, empty when absent
    std::int64_t total_size = 0;
    std::int32_t piece_length = 0;
    std::vector<FileRow> files;
};

struct nse_session
{
    // Serializes every call on this handle. libtorrent's own session is
    // thread-safe, but the torrent table and the shutdown transition are not.
    std::mutex mutex;
    std::unique_ptr<lt::session> session;
    std::map<std::string, lt::torrent_handle> torrents;
    std::vector<std::string> extra_trackers;
    std::string state_dir;
    bool shut_down = false;
    int32_t nat_traversal = NSE_NAT_OFF;
    int32_t port_mapping_mapped = 0;
    int32_t port_mapping_transport = 0;
    int32_t port_mapping_external_port = 0;
    std::string port_mapping_last_error;
    std::string port_mapping_external_address;
    bool diagnostics_enabled = false;
    std::deque<std::string> diagnostic_events;
};

namespace {

void capture_diagnostic_alerts(nse_session& self, std::vector<lt::alert*> const& alerts);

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
        return static_cast<R>(set_error(NSE_ERR_LIBTORRENT, std::string("libtorrent operation failed: ") + e.what()));
    }
    catch (std::exception const& e)
    {
        return static_cast<R>(set_error(NSE_ERR_INTERNAL, std::string("engine operation failed: ") + e.what()));
    }
    catch (...)
    {
        return static_cast<R>(set_error(NSE_ERR_INTERNAL, "engine operation failed: unknown native exception"));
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

// Implements the string copy convention from nse.h. Validation of the
// buffer happens here; on a bad capacity the error is stored and returned.
int32_t copy_string_result(std::string const& s, char* buffer, int32_t capacity)
{
    if (capacity < 0) return set_error(NSE_ERR_INVALID_ARGUMENT, "buffer capacity must be non-negative");
    if (capacity > 0 && !buffer) return set_error(NSE_ERR_INVALID_ARGUMENT, "buffer is null");
    if (s.size() > static_cast<std::size_t>(INT32_MAX))
        return set_error(NSE_ERR_OUT_OF_RANGE, "string is too long for a 32-bit length");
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
    // Never share a fixed ".tmp" name: two clients may persist resume data
    // at the same time, and a crash must never leave a half-written target.
    static std::atomic<unsigned long long> sequence{0};
    fs::path tmp = target;
#ifdef _WIN32
    unsigned long const pid = static_cast<unsigned long>(_getpid());
#else
    unsigned long const pid = static_cast<unsigned long>(::getpid());
#endif
    tmp += ".tmp." + std::to_string(pid) + "." +
           std::to_string(sequence.fetch_add(1, std::memory_order_relaxed));

#ifdef _WIN32
    FILE* file = _wfopen(tmp.c_str(), L"wb");
#else
    FILE* file = std::fopen(tmp.c_str(), "wb");
#endif
    if (!file)
    {
        if (error) *error = "cannot open temporary file for " + path_utf8;
        return false;
    }
    bool ok = data.empty() ||
              std::fwrite(data.data(), 1, data.size(), file) == data.size();
    ok = ok && std::fflush(file) == 0;
#ifdef _WIN32
    ok = ok && _commit(_fileno(file)) == 0;
#else
    ok = ok && ::fsync(fileno(file)) == 0;
#endif
    ok = (std::fclose(file) == 0) && ok;
    if (!ok)
    {
        if (error) *error = "cannot sync " + path_utf8;
        std::error_code cleanup;
        fs::remove(tmp, cleanup);
        return false;
    }

#ifdef _WIN32
    // MoveFileEx replaces the target atomically; std::filesystem::rename
    // cannot overwrite an existing file on Windows.
    if (!MoveFileExW(tmp.c_str(), target.c_str(),
                     MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH))
    {
        if (error)
        {
            *error = "cannot replace " + path_utf8 + ": " +
                     std::error_code(static_cast<int>(GetLastError()),
                                     std::system_category())
                         .message();
        }
        std::error_code cleanup;
        fs::remove(tmp, cleanup);
        return false;
    }
#else
    fs::rename(tmp, target, ec);
    if (ec)
    {
        if (error) *error = "cannot replace " + path_utf8 + ": " + ec.message();
        std::error_code cleanup;
        fs::remove(tmp, cleanup);
        return false;
    }
    // Rename is atomic, but the directory entry itself is not durable until
    // the parent directory is synced. Best effort for filesystems that do
    // not support directory fsync.
    fs::path const parent = target.parent_path().empty() ? fs::path(".")
                                                          : target.parent_path();
    int const dir_fd = ::open(parent.c_str(), O_RDONLY);
    if (dir_fd >= 0)
    {
        int const rc = ::fsync(dir_fd);
        int const saved = errno;
        ::close(dir_fd);
        if (rc != 0 && saved != EINVAL && saved != ENOTSUP && saved != EROFS)
        {
            if (error)
                *error = "cannot sync directory for " + path_utf8 + ": " +
                         std::error_code(saved, std::generic_category()).message();
            return false;
        }
    }
#endif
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
        case lt::torrent_status::checking_files: return NSE_TORRENT_STATE_CHECKING_FILES;
        case lt::torrent_status::checking_resume_data: return NSE_TORRENT_STATE_CHECKING_RESUME_DATA;
        case lt::torrent_status::downloading_metadata: return NSE_TORRENT_STATE_DOWNLOADING_METADATA;
        case lt::torrent_status::downloading: return NSE_TORRENT_STATE_DOWNLOADING;
        case lt::torrent_status::finished: return NSE_TORRENT_STATE_FINISHED;
        case lt::torrent_status::seeding: return NSE_TORRENT_STATE_SEEDING;
        default: return NSE_TORRENT_STATE_UNKNOWN;
    }
}

std::unique_ptr<nse_torrent_info> make_torrent_info(lt::torrent_info const& ti)
{
    auto out = std::make_unique<nse_torrent_info>();
    out->name = ti.name();
    lt::info_hash_t const& hashes = ti.info_hashes();
    if (hashes.has_v1()) out->hash_v1 = hex_of(hashes.v1.to_string());
    if (hashes.has_v2()) out->hash_v2 = hex_of(hashes.v2.to_string());
    out->total_size = static_cast<std::int64_t>(ti.total_size());
    out->piece_length = static_cast<std::int32_t>(ti.piece_length());
    lt::file_storage const& fs = ti.layout();
    for (lt::file_index_t const index : fs.file_range())
    {
        nse_torrent_info::FileRow row;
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
lt::torrent_handle& find_handle_locked(nse_session& self, char const* id)
{
    if (!self.session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
    if (!id) throw_error(NSE_ERR_INVALID_ARGUMENT, "torrent id is null");
    auto it = self.torrents.find(std::string(id));
    if (it == self.torrents.end()) throw_error(NSE_ERR_NOT_FOUND, std::string("torrent not found: ") + id);
    if (!it->second.is_valid()) throw_error(NSE_ERR_NOT_FOUND, std::string("torrent handle is no longer valid: ") + id);
    return it->second;
}

void apply_nat_traversal(lt::settings_pack& pack, int32_t nat_traversal)
{
    pack.set_bool(lt::settings_pack::enable_upnp,
                  nat_traversal == NSE_NAT_AUTO || nat_traversal == NSE_NAT_UPNP);
    pack.set_bool(lt::settings_pack::enable_natpmp,
                  nat_traversal == NSE_NAT_AUTO || nat_traversal == NSE_NAT_NATPMP);
}

void copy_fixed_text(char* destination, std::size_t capacity, std::string const& source)
{
    if (capacity == 0) return;
    std::size_t const length = std::min(source.size(), capacity - 1);
    std::memcpy(destination, source.data(), length);
    destination[length] = '\0';
}

void update_port_mapping_from_alerts(nse_session& self, std::vector<lt::alert*> const& alerts)
{
    for (lt::alert* raw : alerts)
    {
        if (auto const* mapped = lt::alert_cast<lt::portmap_alert>(raw))
        {
            self.port_mapping_transport = mapped->map_transport == lt::portmap_transport::upnp ? 2 : 1;
            if (mapped->map_protocol == lt::portmap_protocol::tcp)
            {
                self.port_mapping_mapped = 1;
                self.port_mapping_external_port = mapped->external_port;
            }
            self.port_mapping_last_error.clear();
        }
        else if (auto const* failed = lt::alert_cast<lt::portmap_error_alert>(raw))
        {
            self.port_mapping_transport = failed->map_transport == lt::portmap_transport::upnp ? 2 : 1;
            self.port_mapping_last_error = failed->error.message();
            if (self.port_mapping_last_error.empty()) self.port_mapping_last_error = failed->message();
        }
        else if (auto const* external = lt::alert_cast<lt::external_ip_alert>(raw))
        {
            std::string const text = external->external_address.to_string();
            if (!text.empty()) self.port_mapping_external_address = text;
        }
    }
}

// Stop the session: ask every live torrent for fresh resume data (bounded
// wait, at most 1 second), write <state_dir>/fastresume/<id>.resume and
// session.state, release all handles and destroy the lt::session. Idempotent.
int32_t shutdown_locked(nse_session& self)
{
    if (self.shut_down) return NSE_OK;
    self.shut_down = true;
    bool persist_ok = true;
    std::string persist_error;

    if (self.session)
    {
        if (self.nat_traversal != NSE_NAT_OFF)
        {
            // Ask libtorrent to stop the UPnP/NAT-PMP threads before tearing
            // the session down; a router that never answers must not make
            // shutdown wait for the mapping timeout.
            lt::settings_pack pack;
            apply_nat_traversal(pack, NSE_NAT_OFF);
            self.session->apply_settings(pack);
            std::this_thread::sleep_for(std::chrono::milliseconds(100));
        }
        if (!self.state_dir.empty())
        {
            // Drop alerts queued before shutdown so they cannot be matched
            // against the save-resume requests below.
            std::vector<lt::alert*> alerts;
            self.session->pop_alerts(&alerts);
            capture_diagnostic_alerts(self, alerts);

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
                capture_diagnostic_alerts(self, incoming);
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
        return set_error(NSE_ERR_IO, "session state could not be saved: " + persist_error);
    return NSE_OK;
}

// ---------------------------------------------------------------------------
// Proxy configuration (environment / Windows system proxy / explicit)
// ---------------------------------------------------------------------------

std::string trim(std::string_view text)
{
    while (!text.empty() && std::isspace(static_cast<unsigned char>(text.front()))) text.remove_prefix(1);
    while (!text.empty() && std::isspace(static_cast<unsigned char>(text.back()))) text.remove_suffix(1);
    return std::string(text);
}

std::string ascii_lower(std::string text)
{
    for (char& c : text)
    {
        if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
    }
    return text;
}

bool starts_with(std::string_view text, std::string_view prefix)
{
    return text.size() >= prefix.size() && text.substr(0, prefix.size()) == prefix;
}

bool ends_with(std::string_view text, std::string_view suffix)
{
    return text.size() >= suffix.size() && text.substr(text.size() - suffix.size()) == suffix;
}

struct EnvValue
{
    std::string value;
    std::string name;

    bool empty() const { return value.empty(); }
};

std::string env_string(char const* name)
{
#ifdef _WIN32
    std::wstring const wide_name(name, name + std::strlen(name));
    DWORD const needed = GetEnvironmentVariableW(wide_name.c_str(), nullptr, 0);
    if (needed == 0) return {};
    std::wstring buffer(needed, L'\0');
    DWORD const written = GetEnvironmentVariableW(wide_name.c_str(), buffer.data(), needed);
    if (written == 0 || written >= needed) return {};
    buffer.resize(written);
    int const utf8_len = WideCharToMultiByte(CP_UTF8, 0, buffer.data(),
        static_cast<int>(buffer.size()), nullptr, 0, nullptr, nullptr);
    if (utf8_len <= 0) return {};
    std::string out(static_cast<std::size_t>(utf8_len), '\0');
    WideCharToMultiByte(CP_UTF8, 0, buffer.data(), static_cast<int>(buffer.size()), out.data(),
        utf8_len, nullptr, nullptr);
    return out;
#else
    char const* const value = std::getenv(name);
    return value ? std::string(value) : std::string();
#endif
}

EnvValue first_env(std::initializer_list<char const*> names)
{
    for (char const* name : names)
    {
        std::string value = env_string(name);
        if (value.empty()) continue;
        return EnvValue{std::move(value), std::string(name)};
    }
    return {};
}

int hex_value(char c)
{
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

std::string percent_decode(std::string const& text)
{
    std::string out;
    out.reserve(text.size());
    for (std::size_t i = 0; i < text.size(); ++i)
    {
        if (text[i] == '%' && i + 2 < text.size())
        {
            int const hi = hex_value(text[i + 1]);
            int const lo = hex_value(text[i + 2]);
            if (hi >= 0 && lo >= 0)
            {
                out.push_back(static_cast<char>((hi << 4) | lo));
                i += 2;
                continue;
            }
        }
        out.push_back(text[i]);
    }
    return out;
}

int parse_port(std::string_view text)
{
    if (text.empty()) return 0;
    int value = 0;
    for (char const c : text)
    {
        if (c < '0' || c > '9') return -1;
        value = value * 10 + (c - '0');
        if (value > 65535) return -1;
    }
    return value == 0 ? -1 : value;
}

bool split_authority(std::string const& authority, std::string& host, int& port)
{
    port = 0;
    host.clear();
    if (authority.empty()) return false;

    if (authority.front() == '[')
    {
        auto const close = authority.find(']');
        if (close == std::string::npos) return false;
        host = authority.substr(1, close - 1);
        std::string const tail = authority.substr(close + 1);
        if (tail.empty()) return !host.empty();
        if (tail.front() != ':') return false;
        port = parse_port(std::string_view(tail).substr(1));
        return port >= 0 && !host.empty();
    }

    auto const colon = authority.rfind(':');
    if (colon == std::string::npos)
    {
        host = authority;
        return !host.empty();
    }
    host = authority.substr(0, colon);
    port = parse_port(std::string_view(authority).substr(colon + 1));
    return port >= 0 && !host.empty();
}

enum class ProxyKind
{
    Http,
    Socks5
};

struct ProxyEndpoint
{
    std::string host;
    int port = 0;
    std::string user;
    std::string password;
    std::string source;
    ProxyKind kind = ProxyKind::Http;
    bool remote_dns = false;
};

bool parse_proxy_endpoint(std::string const& value, std::string const& source,
                          ProxyEndpoint& out, std::string& detail)
{
    std::string rest = trim(value);
    std::string scheme = "http";
    if (auto const marker = rest.find("://"); marker != std::string::npos)
    {
        scheme = ascii_lower(rest.substr(0, marker));
        rest.erase(0, marker + 3);
    }

    ProxyKind kind = ProxyKind::Http;
    bool remote_dns = false;
    int default_port = 80;
    if (scheme == "http")
    {
    }
    else if (scheme == "socks5" || scheme == "socks5h")
    {
        kind = ProxyKind::Socks5;
        remote_dns = scheme == "socks5h";
        default_port = 1080;
    }
    else
    {
        detail = "the proxy in " + source + " uses the \"" + scheme +
            "://\" scheme, but only http://, socks5:// and socks5h:// proxies are supported";
        return false;
    }

    if (auto const cut = rest.find_first_of("/?#"); cut != std::string::npos) rest.erase(cut);

    std::string userinfo;
    if (auto const at = rest.rfind('@'); at != std::string::npos)
    {
        userinfo = rest.substr(0, at);
        rest.erase(0, at + 1);
    }

    std::string host;
    int port = 0;
    if (!split_authority(rest, host, port))
    {
        detail = "the proxy in " + source + " is not a usable \"host[:port]\": " + value;
        return false;
    }

    out.host = ascii_lower(host);
    out.port = port == 0 ? default_port : port;
    out.user.clear();
    out.password.clear();
    out.source = source;
    out.kind = kind;
    out.remote_dns = remote_dns;
    if (!userinfo.empty())
    {
        auto const colon = userinfo.find(':');
        out.user = percent_decode(userinfo.substr(0, colon));
        if (colon != std::string::npos) out.password = percent_decode(userinfo.substr(colon + 1));
    }

    if (kind == ProxyKind::Socks5)
    {
        if (out.user.size() > 255 || out.password.size() > 255)
        {
            detail = "the proxy in " + source +
                " has credentials longer than the 255 bytes SOCKS5 authentication allows";
            return false;
        }
        if (out.user.empty() && !out.password.empty())
        {
            detail = "the proxy in " + source +
                " carries a password without a user name, which SOCKS5 cannot send";
            return false;
        }
    }
    return true;
}

bool parse_windows_proxy_server(std::string const& value, bool tls, std::string& out,
                                std::string& detail)
{
    out.clear();
    detail.clear();
    std::string const text = trim(value);
    if (text.empty()) return true;

    if (text.find('=') == std::string::npos)
    {
        if (text.find(';') != std::string::npos || text.find(',') != std::string::npos)
        {
            detail = "the Windows system proxy server value is not a single host:port or a "
                     "scheme=host:port list: " + text;
            return false;
        }
        out = text;
        return true;
    }

    std::string const wanted = tls ? "https" : "http";
    bool socks_seen = false;
    std::size_t begin = 0;
    while (begin <= text.size())
    {
        auto const semi = text.find(';', begin);
        std::size_t const end = semi == std::string::npos ? text.size() : semi;
        std::string const token = trim(text.substr(begin, end - begin));
        begin = end + 1;
        if (token.empty()) continue;

        auto const eq = token.find('=');
        if (eq == std::string::npos)
        {
            detail = "the Windows system proxy server value mixes a bare server with "
                     "scheme=server entries: " + text;
            return false;
        }
        std::string const key = ascii_lower(trim(token.substr(0, eq)));
        std::string const item = trim(token.substr(eq + 1));
        if (item.empty()) continue;
        if (key == "http" || key == "https")
        {
            if (key == wanted)
            {
                if (!out.empty())
                {
                    detail = "the Windows system proxy server value names " + key + " more than once";
                    return false;
                }
                out = item;
            }
        }
        else if (key == "socks")
        {
            socks_seen = true;
        }
    }
    if (out.empty() && socks_seen)
    {
        detail = "the Windows system proxy uses a socks= server, which this build does not "
                 "support; configure an HTTP proxy or set http_proxy/https_proxy";
        return false;
    }
    return true;
}

std::string windows_proxy_no_proxy(std::string const& override_list)
{
    std::string out;
    std::size_t begin = 0;
    while (begin <= override_list.size())
    {
        auto const sep = override_list.find_first_of(";,", begin);
        std::size_t const end = sep == std::string::npos ? override_list.size() : sep;
        std::string token = ascii_lower(trim(override_list.substr(begin, end - begin)));
        begin = end + 1;
        if (token.empty() || token == "<local>") continue;
        if (token == "*") return "*";
        if (starts_with(token, "*.")) token.erase(0, 1);
        if (!token.empty() && token.front() == '.') token.erase(0, 1);
        if (token.empty() || token.find('*') != std::string::npos ||
            token.find('?') != std::string::npos)
            continue;
        std::string entry_host;
        int entry_port = 0;
        if (!split_authority(token, entry_host, entry_port)) continue;
        if (!out.empty()) out += ", ";
        out += token;
    }
    return out;
}

bool system_proxy_opt_out()
{
    std::string const raw = env_string("NODESTONE_SYSTEM_PROXY");
    if (raw.empty()) return false;
    std::string const value = ascii_lower(trim(raw));
    return value == "0" || value == "off" || value == "false" || value == "no" ||
        value == "disable" || value == "disabled";
}

struct SystemProxySettings
{
    bool enabled = false;
    bool pac = false;
    std::string server;
    std::string override_list;
    std::string detail;
};

#ifdef _WIN32
std::string registry_string(HKEY key, wchar_t const* name)
{
    DWORD type = 0;
    DWORD bytes = 0;
    if (RegQueryValueExW(key, name, nullptr, &type, nullptr, &bytes) != ERROR_SUCCESS) return {};
    if ((type != REG_SZ && type != REG_EXPAND_SZ) || bytes == 0) return {};

    std::wstring buffer(static_cast<std::size_t>(bytes / sizeof(wchar_t)) + 1, L'\0');
    DWORD size = bytes;
    if (RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<LPBYTE>(buffer.data()),
                        &size) != ERROR_SUCCESS)
        return {};
    buffer.resize(static_cast<std::size_t>(size / sizeof(wchar_t)));
    while (!buffer.empty() && buffer.back() == L'\0') buffer.pop_back();
    if (buffer.empty()) return {};

    int const needed = WideCharToMultiByte(CP_UTF8, 0, buffer.data(),
        static_cast<int>(buffer.size()), nullptr, 0, nullptr, nullptr);
    if (needed <= 0) return {};
    std::string out(static_cast<std::size_t>(needed), '\0');
    WideCharToMultiByte(CP_UTF8, 0, buffer.data(), static_cast<int>(buffer.size()), out.data(),
        needed, nullptr, nullptr);
    return out;
}

DWORD registry_dword(HKEY key, wchar_t const* name)
{
    DWORD type = 0;
    DWORD value = 0;
    DWORD bytes = sizeof(value);
    if (RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<LPBYTE>(&value), &bytes) !=
        ERROR_SUCCESS)
        return 0;
    if (type != REG_DWORD || bytes != sizeof(value)) return 0;
    return value;
}
#endif

SystemProxySettings read_system_proxy()
{
    SystemProxySettings out;
    if (system_proxy_opt_out()) return out;
#ifdef _WIN32
    HKEY key = nullptr;
    if (RegOpenKeyExW(HKEY_CURRENT_USER,
            L"Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings", 0,
            KEY_QUERY_VALUE, &key) != ERROR_SUCCESS)
        return out;

    DWORD const enabled = registry_dword(key, L"ProxyEnable");
    std::string const server = trim(registry_string(key, L"ProxyServer"));
    std::string const override_list = trim(registry_string(key, L"ProxyOverride"));
    std::string const pac_url = trim(registry_string(key, L"AutoConfigURL"));
    RegCloseKey(key);

    if (!pac_url.empty())
    {
        out.pac = true;
        out.detail = "the Windows system proxy is configured by AutoConfigURL (PAC), which this "
                     "SDK does not evaluate; configure a static ProxyServer, set http_proxy/https_proxy, "
                     "or set NODESTONE_SYSTEM_PROXY=off to ignore the system proxy";
        return out;
    }
    if (enabled == 0 || server.empty()) return out;
    out.enabled = true;
    out.server = server;
    out.override_list = override_list;
#endif
    return out;
}

struct EngineProxySettings
{
    bool enabled = false;
    ProxyEndpoint endpoint;
    std::string no_proxy;
};

bool engine_proxy_settings(int32_t mode, char const* proxy_url, char const* no_proxy,
                           EngineProxySettings& out, std::string& detail)
{
    detail.clear();
    out = EngineProxySettings{};
    if (mode == NSE_PROXY_DISABLED) return true;

    EnvValue const bypass = first_env({"no_proxy", "NO_PROXY"});
    if (mode == NSE_PROXY_EXPLICIT)
    {
        std::string const value = proxy_url ? std::string(proxy_url) : std::string();
        if (!parse_proxy_endpoint(value, "proxy_url", out.endpoint, detail)) return false;
        out.enabled = true;
        out.no_proxy = no_proxy ? std::string(no_proxy) : std::string();
        return true;
    }

    EnvValue const configured =
        first_env({"https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"});
    if (!configured.empty())
    {
        if (!parse_proxy_endpoint(configured.value, configured.name, out.endpoint, detail))
            return false;
        out.enabled = true;
        SystemProxySettings const system = read_system_proxy();
        out.no_proxy = !bypass.empty()
            ? bypass.value
            : (system.enabled ? windows_proxy_no_proxy(system.override_list) : std::string());
        return true;
    }

    SystemProxySettings const system = read_system_proxy();
    if (system.pac)
    {
        detail = system.detail;
        return false;
    }
    if (!system.enabled)
    {
        out.no_proxy = !bypass.empty() ? bypass.value : std::string();
        return true;
    }

    std::string server;
    if (!parse_windows_proxy_server(system.server, true, server, detail)) return false;
    if (server.empty())
    {
        server.clear();
        if (!parse_windows_proxy_server(system.server, false, server, detail)) return false;
    }
    if (server.empty())
    {
        out.no_proxy = !bypass.empty() ? bypass.value : windows_proxy_no_proxy(system.override_list);
        return true;
    }
    if (!parse_proxy_endpoint(server, "Windows system proxy", out.endpoint, detail)) return false;
    out.enabled = true;
    out.no_proxy = !bypass.empty() ? bypass.value : windows_proxy_no_proxy(system.override_list);
    return true;
}

void apply_proxy_settings(lt::settings_pack& pack, EngineProxySettings const& proxy)
{
    if (!proxy.enabled)
    {
        pack.set_int(lt::settings_pack::proxy_type, lt::settings_pack::none);
        return;
    }
    ProxyEndpoint const& endpoint = proxy.endpoint;
    bool const authenticated = !endpoint.user.empty();
    if (endpoint.kind == ProxyKind::Socks5)
    {
        pack.set_int(lt::settings_pack::proxy_type,
                     authenticated ? lt::settings_pack::socks5_pw : lt::settings_pack::socks5);
    }
    else
    {
        pack.set_int(lt::settings_pack::proxy_type,
                     authenticated ? lt::settings_pack::http_pw : lt::settings_pack::http);
    }
    pack.set_str(lt::settings_pack::proxy_hostname, endpoint.host);
    pack.set_int(lt::settings_pack::proxy_port, endpoint.port);
    pack.set_str(lt::settings_pack::proxy_username, endpoint.user);
    pack.set_str(lt::settings_pack::proxy_password, endpoint.password);
    pack.set_bool(lt::settings_pack::proxy_hostnames, endpoint.remote_dns);
    pack.set_bool(lt::settings_pack::proxy_peer_connections, true);
    pack.set_bool(lt::settings_pack::proxy_tracker_connections, true);
    pack.set_str(lt::settings_pack::ns_no_proxy, proxy.no_proxy);
}

#ifdef _WIN32
bool cost_is_metered(DWORD cost)
{
    DWORD const expensive = NLM_CONNECTION_COST_FIXED | NLM_CONNECTION_COST_VARIABLE |
                            NLM_CONNECTION_COST_OVERDATALIMIT |
                            NLM_CONNECTION_COST_APPROACHINGDATALIMIT |
                            NLM_CONNECTION_COST_ROAMING;
    return (cost & expensive) != 0;
}

HRESULT windows_internet_connected(INetworkListManager* manager, VARIANT_BOOL* connected)
{
    // The Windows SDK exposes the IDispatch property getter with its get_
    // prefix, while MinGW declares the same vtable slot without it.
#if defined(_MSC_VER)
    return manager->get_IsConnectedToInternet(connected);
#else
    return manager->IsConnectedToInternet(connected);
#endif
}

uint32_t probe_windows_network_cost()
{
    // A library must not assume it owns the thread's COM apartment. Ask for an
    // MTA; RPC_E_CHANGED_MODE means the host chose STA, which still works for
    // this in-process object, so carry on without uninitialising for it.
    HRESULT const started = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    bool const owned = SUCCEEDED(started);
    if (FAILED(started) && started != RPC_E_CHANGED_MODE)
        return NSE_NETWORK_COST_UNKNOWN;

    uint32_t result = NSE_NETWORK_COST_UNKNOWN;
    INetworkListManager* manager = nullptr;
    INetworkCostManager* cost_manager = nullptr;
    HRESULT const hr = CoCreateInstance(CLSID_NetworkListManager, nullptr, CLSCTX_ALL,
                                        IID_INetworkListManager,
                                        reinterpret_cast<void**>(&manager));
    if (SUCCEEDED(hr) && manager != nullptr)
    {
        VARIANT_BOOL connected = VARIANT_FALSE;
        if (SUCCEEDED(windows_internet_connected(manager, &connected)) &&
            connected == VARIANT_FALSE)
        {
            // No link can upload, so an offline machine must never look metered.
            result = NSE_NETWORK_COST_UNMETERED;
        }
        else if (SUCCEEDED(manager->QueryInterface(
                     IID_INetworkCostManager, reinterpret_cast<void**>(&cost_manager))) &&
                 cost_manager != nullptr)
        {
            // A null destination asks for the machine's current connection.
            DWORD cost = NLM_CONNECTION_COST_UNKNOWN;
            if (SUCCEEDED(cost_manager->GetCost(&cost, nullptr)))
            {
                result = cost_is_metered(cost) ? NSE_NETWORK_COST_METERED
                                               : NSE_NETWORK_COST_UNMETERED;
            }
        }
    }
    if (cost_manager != nullptr) cost_manager->Release();
    if (manager != nullptr) manager->Release();
    if (owned) CoUninitialize();
    return result;
}
#endif

std::string diagnostics_json_escape(std::string_view value)
{
    static char const hex[] = "0123456789abcdef";
    std::string out;
    out.reserve(value.size() + 16);
    for (unsigned char c : value)
    {
        switch (c)
        {
        case '"': out += "\\\""; break;
        case '\\': out += "\\\\"; break;
        case '\b': out += "\\b"; break;
        case '\f': out += "\\f"; break;
        case '\n': out += "\\n"; break;
        case '\r': out += "\\r"; break;
        case '\t': out += "\\t"; break;
        default:
            if (c < 0x20)
            {
                out += "\\u00";
                out += hex[(c >> 4) & 0x0f];
                out += hex[c & 0x0f];
            }
            else
            {
                out += static_cast<char>(c);
            }
            break;
        }
    }
    return out;
}

std::string diagnostics_json_double(double value)
{
    if (!std::isfinite(value)) return "null";
    std::ostringstream out;
    out << std::setprecision(9) << value;
    return out.str();
}

void capture_diagnostic_alerts(nse_session& self, std::vector<lt::alert*> const& alerts)
{
    if (!self.diagnostics_enabled) return;
    for (lt::alert* raw : alerts)
    {
        if (!raw) continue;
        std::string event;
        event.reserve(64 + raw->message().size());
        event += "{\"type\":\"";
        event += diagnostics_json_escape(raw->what() ? raw->what() : "alert");
        event += "\",\"message\":\"";
        event += diagnostics_json_escape(raw->message());
        event += "\"}";
        while (self.diagnostic_events.size() >= kDiagnosticEventLimit)
            self.diagnostic_events.pop_front();
        self.diagnostic_events.push_back(std::move(event));
    }
}

} // namespace

// ---------------------------------------------------------------------------
// Exported C ABI
// ---------------------------------------------------------------------------

extern "C" {

uint32_t nse_last_error_code(void)
{
    return t_last_error_code;
}

int32_t nse_last_error_message(char* buffer, int32_t capacity)
{
    if (capacity < 0) return NSE_ERR_INVALID_ARGUMENT;
    if (capacity > 0 && !buffer) return NSE_ERR_INVALID_ARGUMENT;
    if (t_last_error_message.size() > static_cast<std::size_t>(INT32_MAX)) return NSE_ERR_OUT_OF_RANGE;
    copy_c_string_trunc(t_last_error_message, buffer, capacity);
    return static_cast<int32_t>(t_last_error_message.size());
}

void nse_last_error_clear(void)
{
    clear_last_error();
}

uint32_t nse_abi_version(void)
{
    return NSE_ABI_VERSION;
}

const char* nse_libtorrent_version(void)
{
    return LIBTORRENT_VERSION;
}

int32_t nse_probe_network_cost(uint32_t* out_cost)
{
    return call<int32_t>([&]() -> int32_t {
        if (!out_cost) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_cost is null");
        uint32_t cost = NSE_NETWORK_COST_UNKNOWN;
#ifdef _WIN32
        cost = probe_windows_network_cost();
#endif
        *out_cost = cost;
        return NSE_OK;
    });
}

int32_t nse_session_create(nse_session_config const* config, nse_session** out_session)
{
    return call<int32_t>([&]() -> int32_t {
#if defined(NSE_LAYOUT_VERIFIED) && NSE_LAYOUT_VERIFIED
        if (nse_layout::fingerprint() != static_cast<std::uint64_t>(NSE_LAYOUT_FINGERPRINT))
        {
            throw_error(NSE_ERR_ABI_MISMATCH,
                        "libtorrent/SDK layout fingerprint mismatch (trim level " +
                            std::to_string(static_cast<int>(NSE_LAYOUT_TRIM_LEVEL)) +
                            "); rebuild the SDK and libtorrent with the same NODESTONE_TRIM_LEVEL");
        }
#endif
        if (!out_session) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_session is null");
        *out_session = nullptr;
        if (!config) throw_error(NSE_ERR_INVALID_ARGUMENT, "config is null");
        if (!config->download_dir || !*config->download_dir)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "download_dir is required");
        if (config->extra_tracker_count < 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "extra_tracker_count must be non-negative");
        if (config->extra_tracker_count > 0 && !config->extra_trackers)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "extra_trackers is null");
        if (config->listen_port_start < 0 || config->listen_port_start > 65535 ||
            config->listen_port_end < 0 || config->listen_port_end > 65535)
            throw_error(NSE_ERR_OUT_OF_RANGE, "listen port must be within 0..=65535");
        if (config->upload_rate_limit < 0 || config->upload_rate_limit > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NSE_ERR_OUT_OF_RANGE, "upload_rate_limit must be within 0..=2147483647");
        if (config->download_rate_limit < 0 || config->download_rate_limit > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NSE_ERR_OUT_OF_RANGE, "download_rate_limit must be within 0..=2147483647");
        if (config->source_filter < 0 || config->source_filter > 2)
            throw_error(NSE_ERR_OUT_OF_RANGE, "source_filter must be 0, 1, or 2");
        if (config->max_web_seed_connections < 0)
            throw_error(NSE_ERR_OUT_OF_RANGE, "max_web_seed_connections must not be negative");
        if (config->web_seed_stall_timeout_seconds < 0 ||
            config->web_seed_stall_rate_bytes < 0 ||
            config->web_seed_dwell_seconds < 0 ||
            config->web_seed_stall_limit < 0)
            throw_error(NSE_ERR_OUT_OF_RANGE, "web-seed stall settings must not be negative");
        if (config->nat_traversal < NSE_NAT_OFF || config->nat_traversal > NSE_NAT_NATPMP)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "nat_traversal must be 0 (off), 1 (auto), 2 (upnp), or 3 (natpmp)");
        if (config->proxy_mode < NSE_PROXY_AUTO || config->proxy_mode > NSE_PROXY_EXPLICIT)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "proxy_mode must be 0 (auto), 1 (disabled), or 2 (explicit)");
        if (config->proxy_mode == NSE_PROXY_EXPLICIT)
        {
            if (!config->proxy_url || !*config->proxy_url)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "proxy_url is required in explicit proxy mode");
        }
        else if (config->proxy_url || config->no_proxy)
        {
            throw_error(NSE_ERR_INVALID_ARGUMENT,
                        "proxy_url and no_proxy must be null unless proxy_mode is explicit");
        }

        EngineProxySettings proxy_settings;
        std::string proxy_detail;
        if (!engine_proxy_settings(config->proxy_mode, config->proxy_url, config->no_proxy,
                                   proxy_settings, proxy_detail))
            throw_error(NSE_ERR_INVALID_ARGUMENT, proxy_detail);

        std::vector<std::string> trackers;
        for (int32_t i = 0; i < config->extra_tracker_count; ++i)
        {
            char const* tracker = config->extra_trackers[i];
            if (!tracker || !*tracker)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "extra_trackers contains an empty entry");
            trackers.emplace_back(tracker);
        }

        // 0 means the OS picks the listen port (matching 0.4's "0.0.0.0:0").
        int32_t const listen_start = config->listen_port_start;
        int32_t const listen_end = config->listen_port_end > listen_start ? config->listen_port_end : listen_start;

        std::string err;
        if (!ensure_directory(config->download_dir, &err))
            throw_error(NSE_ERR_IO, err);
        std::string const state_dir = config->state_dir && *config->state_dir ? std::string(config->state_dir) : std::string();
        if (!state_dir.empty() && !ensure_directory(state_dir, &err))
            throw_error(NSE_ERR_IO, err);

        std::string const tls_ca_bundle =
            config->tls_ca_bundle && *config->tls_ca_bundle ? std::string(config->tls_ca_bundle) : std::string();
        if (!tls_ca_bundle.empty())
        {
            std::error_code fs_ec;
            if (!fs::is_regular_file(fs::u8path(tls_ca_bundle), fs_ec))
                throw_error(NSE_ERR_INVALID_ARGUMENT, "tls_ca_bundle is not a readable file");
        }

        lt::settings_pack pack;
        pack.set_str(lt::settings_pack::listen_interfaces,
                     "0.0.0.0:" + std::to_string(listen_start) + ",[::]:" + std::to_string(listen_start));
        pack.set_int(lt::settings_pack::max_retry_port_bind,
                     listen_start > 0 ? listen_end - listen_start : 0);
        // If the configured port is taken, let the OS pick one instead of
        // running with no sockets at all.
        pack.set_bool(lt::settings_pack::listen_system_port_fallback, true);
        pack.set_int(lt::settings_pack::alert_mask, kDefaultAlertMask);
        pack.set_int(lt::settings_pack::alert_queue_size, kDefaultAlertQueueSize);
        pack.set_bool(lt::settings_pack::enable_dht, config->enable_dht != 0);
        pack.set_bool(lt::settings_pack::enable_lsd, config->enable_lsd != 0);
        apply_nat_traversal(pack, config->nat_traversal);
        pack.set_int(lt::settings_pack::active_limit, 40);
        pack.set_bool(lt::settings_pack::allow_multiple_connections_per_ip, true);
        pack.set_int(lt::settings_pack::ns_source_filter, config->source_filter);
        pack.set_int(lt::settings_pack::max_web_seed_connections,
                     config->max_web_seed_connections > 0
                         ? config->max_web_seed_connections
                         : 64);
        pack.set_bool(lt::settings_pack::ns_enable_peers, config->enable_peers != 0);
        pack.set_bool(lt::settings_pack::ns_enable_web_seeds, config->enable_web_seeds != 0);
        pack.set_bool(lt::settings_pack::ns_enable_trackers, config->enable_trackers != 0);
        pack.set_bool(lt::settings_pack::ns_block_upload, config->block_upload != 0);
        if (!tls_ca_bundle.empty())
            set_ns_tls_ca_bundle(pack, tls_ca_bundle);
        pack.set_int(lt::settings_pack::download_rate_limit,
                     static_cast<int>(config->download_rate_limit));
        pack.set_int(lt::settings_pack::ns_web_seed_stall_timeout,
                     config->web_seed_stall_timeout_seconds);
        pack.set_int(lt::settings_pack::ns_web_seed_stall_rate, config->web_seed_stall_rate_bytes);
        pack.set_int(lt::settings_pack::ns_web_seed_dwell, config->web_seed_dwell_seconds);
        pack.set_int(lt::settings_pack::ns_web_seed_stall_limit, config->web_seed_stall_limit);
        if (config->upload_rate_limit > 0)
            pack.set_int(lt::settings_pack::upload_rate_limit, static_cast<int>(config->upload_rate_limit));
        if (config->user_agent && *config->user_agent)
            pack.set_str(lt::settings_pack::user_agent, config->user_agent);
        apply_proxy_settings(pack, proxy_settings);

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

        auto created = std::make_unique<nse_session>();
        created->state_dir = state_dir;
        created->extra_trackers = std::move(trackers);
        created->nat_traversal = config->nat_traversal;
        created->session = std::make_unique<lt::session>(std::move(params));
        {
            // libtorrent's constructor assigns loopback/LAN peers to the
            // unlimited local peer class. Replace that mapping with the
            // global class so configured rate limits apply to every peer.
            // This must happen before any torrent is added.
            lt::ip_filter filter;
            std::uint32_t const global_class = std::uint32_t{1}
                << static_cast<std::uint32_t>(lt::session_handle::global_peer_class_id);
            filter.add_rule(lt::make_address("0.0.0.0"),
                            lt::make_address("255.255.255.255"), global_class);
            filter.add_rule(lt::make_address("::"),
                            lt::make_address("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
                            global_class);
            created->session->set_peer_class_filter(filter);
        }
        *out_session = created.release();
        return NSE_OK;
    });
}

int32_t nse_session_shutdown(nse_session* session)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        return shutdown_locked(*session);
    });
}

void nse_session_destroy(nse_session* session)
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

int32_t nse_session_listen_port(nse_session* session)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        unsigned short const port = session->session->listen_port();
        return static_cast<int32_t>(port);
    });
}

int32_t nse_session_set_upload_rate_limit(nse_session* session, int64_t bytes_per_second)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (bytes_per_second < 0 || bytes_per_second > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NSE_ERR_OUT_OF_RANGE, "upload rate limit must be within 0..=2147483647");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        pack.set_int(lt::settings_pack::upload_rate_limit, static_cast<int>(bytes_per_second));
        session->session->apply_settings(pack);
        return NSE_OK;
    });
}

int32_t nse_session_set_upload_state(nse_session* session, int64_t bytes_per_second,
                                     int32_t block_upload)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (bytes_per_second < 0 || bytes_per_second > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NSE_ERR_OUT_OF_RANGE, "upload rate limit must be within 0..=2147483647");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        pack.set_int(lt::settings_pack::upload_rate_limit, static_cast<int>(bytes_per_second));
        pack.set_bool(lt::settings_pack::ns_block_upload, block_upload != 0);
        session->session->apply_settings(pack);
        return NSE_OK;
    });
}

int32_t nse_session_set_connections_limit(nse_session* session, int32_t connections_limit)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (connections_limit < 0)
            throw_error(NSE_ERR_OUT_OF_RANGE, "connections_limit must not be negative");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        pack.set_int(lt::settings_pack::connections_limit, connections_limit);
        session->session->apply_settings(pack);
        return NSE_OK;
    });
}

int32_t nse_session_port_mapping_state(nse_session* session, nse_port_mapping_state* out_state)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!out_state) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_state is null");
        *out_state = nse_port_mapping_state{};
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        std::vector<lt::alert*> alerts;
        session->session->pop_alerts(&alerts);
        capture_diagnostic_alerts(*session, alerts);
        update_port_mapping_from_alerts(*session, alerts);
        out_state->nat_traversal = session->nat_traversal;
        out_state->mapped = session->port_mapping_mapped;
        out_state->transport = session->port_mapping_transport;
        out_state->external_port = session->port_mapping_external_port;
        copy_fixed_text(out_state->last_error, sizeof(out_state->last_error),
                        session->port_mapping_last_error);
        copy_fixed_text(out_state->external_address, sizeof(out_state->external_address),
                        session->port_mapping_external_address);
        return NSE_OK;
    });
}

int32_t nse_session_set_proxy(nse_session* session, int32_t proxy_mode,
                               char const* proxy_url, char const* no_proxy)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (proxy_mode < NSE_PROXY_AUTO || proxy_mode > NSE_PROXY_EXPLICIT)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "proxy_mode must be 0 (auto), 1 (disabled), or 2 (explicit)");
        if (proxy_mode == NSE_PROXY_EXPLICIT)
        {
            if (!proxy_url || !*proxy_url)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "proxy_url is required in explicit proxy mode");
        }
        else if (proxy_url || no_proxy)
        {
            throw_error(NSE_ERR_INVALID_ARGUMENT,
                        "proxy_url and no_proxy must be null unless proxy_mode is explicit");
        }

        EngineProxySettings proxy;
        std::string detail;
        if (!engine_proxy_settings(proxy_mode, proxy_url, no_proxy, proxy, detail))
            throw_error(NSE_ERR_INVALID_ARGUMENT, detail);

        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        apply_proxy_settings(pack, proxy);
        session->session->apply_settings(pack);
        return NSE_OK;
    });
}

int32_t nse_session_apply_settings(nse_session* session, nse_runtime_settings const* settings)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!settings) throw_error(NSE_ERR_INVALID_ARGUMENT, "settings is null");
        if (settings->source_filter < 0 || settings->source_filter > 2)
            throw_error(NSE_ERR_OUT_OF_RANGE, "source_filter must be 0, 1, or 2");
        if (settings->max_web_seed_connections < 0)
            throw_error(NSE_ERR_OUT_OF_RANGE, "max_web_seed_connections must not be negative");
        if (settings->web_seed_stall_timeout_seconds < 0 ||
            settings->web_seed_stall_rate_bytes < 0 ||
            settings->web_seed_dwell_seconds < 0 ||
            settings->web_seed_stall_limit < 0)
            throw_error(NSE_ERR_OUT_OF_RANGE, "web-seed stall settings must not be negative");
        if (settings->connections_limit < 0)
            throw_error(NSE_ERR_OUT_OF_RANGE, "connections_limit must not be negative");
        if (settings->download_rate_limit < 0 || settings->download_rate_limit > static_cast<std::int64_t>(INT32_MAX))
            throw_error(NSE_ERR_OUT_OF_RANGE, "download_rate_limit must be within 0..=2147483647");
        if (settings->nat_traversal < NSE_NAT_OFF || settings->nat_traversal > NSE_NAT_NATPMP)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "nat_traversal must be 0 (off), 1 (auto), 2 (upnp), or 3 (natpmp)");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        if (settings->user_agent && *settings->user_agent)
            pack.set_str(lt::settings_pack::user_agent, settings->user_agent);
        pack.set_bool(lt::settings_pack::enable_dht, settings->enable_dht != 0);
        pack.set_bool(lt::settings_pack::enable_lsd, settings->enable_lsd != 0);
        pack.set_int(lt::settings_pack::ns_source_filter, settings->source_filter);
        pack.set_int(lt::settings_pack::max_web_seed_connections,
                     settings->max_web_seed_connections > 0
                         ? settings->max_web_seed_connections
                         : 64);
        pack.set_bool(lt::settings_pack::ns_enable_peers, settings->enable_peers != 0);
        pack.set_bool(lt::settings_pack::ns_enable_web_seeds, settings->enable_web_seeds != 0);
        pack.set_bool(lt::settings_pack::ns_enable_trackers, settings->enable_trackers != 0);
        pack.set_bool(lt::settings_pack::ns_block_upload, settings->block_upload != 0);
        pack.set_int(lt::settings_pack::download_rate_limit,
                     static_cast<int>(settings->download_rate_limit));
        pack.set_int(lt::settings_pack::ns_web_seed_stall_timeout,
                     settings->web_seed_stall_timeout_seconds);
        pack.set_int(lt::settings_pack::ns_web_seed_stall_rate,
                     settings->web_seed_stall_rate_bytes);
        pack.set_int(lt::settings_pack::ns_web_seed_dwell,
                     settings->web_seed_dwell_seconds);
        pack.set_int(lt::settings_pack::ns_web_seed_stall_limit,
                     settings->web_seed_stall_limit);
        if (settings->connections_limit > 0)
            pack.set_int(lt::settings_pack::connections_limit, settings->connections_limit);
        apply_nat_traversal(pack, settings->nat_traversal);
        session->nat_traversal = settings->nat_traversal;
        session->session->apply_settings(pack);
        return NSE_OK;
    });
}

int64_t nse_session_diagnostics_json(nse_session* session, char* buffer, int64_t capacity)
{
    return call<int64_t>([&]() -> int64_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (capacity < 0) throw_error(NSE_ERR_INVALID_ARGUMENT, "capacity must be non-negative");
        if (capacity > 0 && !buffer) throw_error(NSE_ERR_INVALID_ARGUMENT, "buffer is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        if (session->diagnostics_enabled)
            session->session->post_session_stats();

        std::ostringstream out;
        out << "{\"torrents\":[";
        bool first_torrent = true;
        std::int64_t valid_torrents = 0;
        std::int64_t total_download = 0;
        std::int64_t total_upload = 0;
        std::int64_t num_peers = 0;
        std::int64_t num_seeds = 0;
        double download_rate = 0.0;
        double upload_rate = 0.0;

        for (auto const& entry : session->torrents)
        {
            lt::torrent_handle const& handle = entry.second;
            if (!handle.is_valid()) continue;
            lt::torrent_status const st =
                handle.status(lt::torrent_handle::query_accurate_download_counters | lt::torrent_handle::query_name);
            ++valid_torrents;
            total_download += static_cast<std::int64_t>(st.total_download);
            total_upload += static_cast<std::int64_t>(st.total_upload);
            num_peers += st.num_peers;
            num_seeds += st.num_seeds;
            download_rate += st.download_payload_rate;
            upload_rate += st.upload_payload_rate;

            if (!first_torrent) out << ',';
            first_torrent = false;
            out << "{\"id\":\"" << diagnostics_json_escape(entry.first) << "\"";
            out << ",\"name\":\"" << diagnostics_json_escape(st.name) << "\"";
            out << ",\"state\":" << map_state(st.state);
            out << ",\"paused\":"
                << ((handle.flags() & lt::torrent_flags::paused) ? "true" : "false");
            out << ",\"error\":" << static_cast<int>(st.errc.value());
            out << ",\"error_message\":\"" << diagnostics_json_escape(st.errc.message()) << "\"";
            out << ",\"progress\":" << diagnostics_json_double(st.progress);
            out << ",\"total\":" << static_cast<std::int64_t>(st.total);
            out << ",\"total_done\":" << static_cast<std::int64_t>(st.total_done);
            out << ",\"total_wanted\":" << static_cast<std::int64_t>(st.total_wanted);
            out << ",\"total_wanted_done\":" << static_cast<std::int64_t>(st.total_wanted_done);
            out << ",\"total_payload_download\":"
                << static_cast<std::int64_t>(st.total_payload_download);
            out << ",\"total_payload_upload\":"
                << static_cast<std::int64_t>(st.total_payload_upload);
            out << ",\"download_rate\":" << diagnostics_json_double(st.download_payload_rate);
            out << ",\"upload_rate\":" << diagnostics_json_double(st.upload_payload_rate);
            out << ",\"num_peers\":" << st.num_peers;
            out << ",\"num_seeds\":" << st.num_seeds;
            out << ",\"num_complete\":" << st.num_complete;
            out << ",\"num_incomplete\":" << st.num_incomplete;
            out << ",\"active_duration\":" << st.active_duration.count();

            out << ",\"peers\":[";
            std::vector<lt::peer_info> peers;
            handle.get_peer_info(peers);
            bool first_peer = true;
            for (lt::peer_info const& p : peers)
            {
                if (!first_peer) out << ',';
                first_peer = false;
                char const* connection = "bittorrent";
                if ((p.connection_type & lt::peer_info::web_seed) != lt::peer_info::connection_type_t{})
                    connection = "web_seed";
                else if ((p.connection_type & lt::peer_info::http_seed) != lt::peer_info::connection_type_t{})
                    connection = "http_seed";
                lt::tcp::endpoint const ep = p.remote_endpoint();
                out << "{\"ip\":\"" << diagnostics_json_escape(ep.address().to_string()) << "\"";
                out << ",\"port\":" << ep.port();
                out << ",\"client\":\"" << diagnostics_json_escape(p.client) << "\"";
                out << ",\"connection_type\":\"" << connection << "\"";
                out << ",\"outgoing\":"
                    << ((p.flags & lt::peer_info::outgoing_connection) ? "true" : "false");
                out << ",\"seed\":" << ((p.flags & lt::peer_info::seed) ? "true" : "false");
                out << ",\"remote_choked\":"
                    << ((p.flags & lt::peer_info::remote_choked) ? "true" : "false");
                out << ",\"upload_only\":" << ((p.flags & lt::peer_info::upload_only) ? "true" : "false");
                out << ",\"utp_socket\":" << ((p.flags & lt::peer_info::utp_socket) ? "true" : "false");
                out << ",\"ssl_socket\":" << ((p.flags & lt::peer_info::ssl_socket) ? "true" : "false");
                out << ",\"source\":"
                    << static_cast<unsigned int>(static_cast<std::uint8_t>(p.source));
                out << ",\"flags\":"
                    << static_cast<unsigned int>(static_cast<std::uint32_t>(p.flags));
                out << ",\"total_download\":" << static_cast<std::int64_t>(p.total_download);
                out << ",\"total_upload\":" << static_cast<std::int64_t>(p.total_upload);
                out << ",\"download_rate\":" << diagnostics_json_double(p.payload_down_speed);
                out << ",\"upload_rate\":" << diagnostics_json_double(p.payload_up_speed);
                out << ",\"progress_ppm\":" << p.progress_ppm;
                out << ",\"queue_bytes\":" << p.queue_bytes;
                out << ",\"download_queue_length\":" << p.download_queue_length;
                out << ",\"timed_out_requests\":" << p.timed_out_requests;
                out << ",\"busy_requests\":" << p.busy_requests;
                out << ",\"requests_in_buffer\":" << p.requests_in_buffer;
                out << ",\"target_dl_queue_length\":" << p.target_dl_queue_length;
                out << ",\"pending_disk_bytes\":" << p.pending_disk_bytes;
                out << ",\"rtt\":" << p.rtt;
                out << ",\"failcount\":" << p.failcount;
                out << ",\"num_hashfails\":" << p.num_hashfails;
                out << ",\"download_rate_peak\":" << p.download_rate_peak;
                out << ",\"upload_rate_peak\":" << p.upload_rate_peak;
                out << "}";
            }

            out << "],\"web_seeds\":[";
            lt::ns_torrent_diagnostic diag;
            handle.ns_diagnostics(diag);
            bool first_web_seed = true;
            for (lt::ns_web_seed_diagnostic const& w : diag.web_seeds)
            {
                if (!first_web_seed) out << ',';
                first_web_seed = false;
                out << "{\"url\":\"" << diagnostics_json_escape(w.url) << "\"";
                out << ",\"lane_group\":\"" << diagnostics_json_escape(w.lane_group) << "\"";
                out << ",\"endpoint\":\"" << diagnostics_json_escape(w.endpoint) << "\"";
                out << ",\"lane\":" << static_cast<unsigned int>(w.lane);
                out << ",\"is_origin\":" << (w.is_origin ? "true" : "false");
                out << ",\"connected\":" << (w.connected ? "true" : "false");
                out << ",\"resolving\":" << (w.resolving ? "true" : "false");
                out << ",\"disabled\":" << (w.disabled ? "true" : "false");
                out << ",\"interesting\":" << (w.interesting ? "true" : "false");
                out << ",\"ephemeral\":" << (w.ephemeral ? "true" : "false");
                out << ",\"supports_keepalive\":" << (w.supports_keepalive ? "true" : "false");
                out << ",\"stall_samples\":" << w.stall_samples;
                out << ",\"lane_slow_samples\":" << w.lane_slow_samples;
                out << ",\"fail_count\":" << w.fail_count;
                out << ",\"redirect_depth\":" << w.redirect_depth;
                out << ",\"total_download\":" << w.total_download;
                out << ",\"total_upload\":" << w.total_upload;
                out << "}";
            }

            out << "],\"scheduler\":{\"groups\":[";
            bool first_group = true;
            for (lt::ns_scheduler_group_diagnostic const& g : diag.scheduler_groups)
            {
                if (!first_group) out << ',';
                first_group = false;
                out << "{\"group\":\"" << diagnostics_json_escape(g.group) << "\"";
                out << ",\"active\":" << g.active;
                out << ",\"rate_short\":" << diagnostics_json_double(g.rate_short);
                out << ",\"rate_long\":" << diagnostics_json_double(g.rate_long);
                out << ",\"max_long\":" << diagnostics_json_double(g.max_long);
                out << ",\"first_seen_ms\":" << g.first_seen_ms;
                out << "}";
            }
            out << "],\"entries\":[";
            bool first_entry = true;
            for (lt::ns_scheduler_entry_diagnostic const& e : diag.scheduler_entries)
            {
                if (!first_entry) out << ',';
                first_entry = false;
                out << "{\"id\":" << e.id;
                out << ",\"group\":\"" << diagnostics_json_escape(e.group) << "\"";
                out << ",\"active\":" << (e.active ? "true" : "false");
                out << ",\"laneable\":" << (e.laneable ? "true" : "false");
                out << ",\"webseed\":" << (e.webseed ? "true" : "false");
                out << ",\"rate_short\":" << diagnostics_json_double(e.rate_short);
                out << ",\"rate_long\":" << diagnostics_json_double(e.rate_long);
                out << ",\"cooldown_until\":" << e.cooldown_until;
                out << "}";
            }
            out << "],\"lane_targets\":{";
            bool first_lane = true;
            for (auto const& kv : diag.lane_targets)
            {
                if (!first_lane) out << ',';
                first_lane = false;
                out << "\"" << diagnostics_json_escape(kv.first) << "\":" << kv.second;
            }
            out << "},\"max_web_seed_connections\":" << diag.max_web_seed_connections;
            out << ",\"peer_priority\":" << (diag.peer_priority ? "true" : "false");
            out << ",\"stall_retries\":" << diag.stall_retries;
            out << "}}";
        }

        out << "],\"totals\":{\"torrent_count\":" << valid_torrents;
        out << ",\"num_peers\":" << num_peers;
        out << ",\"num_seeds\":" << num_seeds;
        out << ",\"total_download\":" << total_download;
        out << ",\"total_upload\":" << total_upload;
        out << ",\"download_rate\":" << diagnostics_json_double(download_rate);
        out << ",\"upload_rate\":" << diagnostics_json_double(upload_rate);
        out << "}}";

        std::string const result = out.str();
        std::int64_t const required = static_cast<std::int64_t>(result.size()) + 1;
        if (capacity > 0)
        {
            std::size_t const copy = std::min(result.size(), static_cast<std::size_t>(capacity - 1));
            std::memcpy(buffer, result.data(), copy);
            buffer[copy] = '\0';
        }
        return required;
    });
}

int32_t nse_session_set_diagnostics_enabled(nse_session* session, int32_t enabled)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::settings_pack pack;
        if (enabled != 0)
        {
            std::vector<lt::alert*> pending;
            session->session->pop_alerts(&pending);
            session->diagnostic_events.clear();
            session->diagnostics_enabled = true;
            pack.set_int(lt::settings_pack::alert_mask, kDiagnosticAlertMask);
            pack.set_int(lt::settings_pack::alert_queue_size, kDiagnosticAlertQueueSize);
        }
        else
        {
            session->diagnostics_enabled = false;
            session->diagnostic_events.clear();
            pack.set_int(lt::settings_pack::alert_mask, kDefaultAlertMask);
            pack.set_int(lt::settings_pack::alert_queue_size, kDefaultAlertQueueSize);
        }
        session->session->apply_settings(pack);
        return NSE_OK;
    });
}

int64_t nse_session_diagnostics_events_json(nse_session* session, char* buffer, int64_t capacity)
{
    return call<int64_t>([&]() -> int64_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (capacity < 0) throw_error(NSE_ERR_INVALID_ARGUMENT, "capacity must be non-negative");
        if (capacity > 0 && !buffer) throw_error(NSE_ERR_INVALID_ARGUMENT, "buffer is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        std::vector<lt::alert*> alerts;
        session->session->pop_alerts(&alerts);
        capture_diagnostic_alerts(*session, alerts);
        std::string out = "[";
        bool first = true;
        if (session->diagnostics_enabled)
        {
            for (auto const& event : session->diagnostic_events)
            {
                if (!first) out += ',';
                first = false;
                out += event;
            }
        }
        out += ']';
        std::int64_t const required = static_cast<std::int64_t>(out.size()) + 1;
        if (buffer && capacity > 0)
        {
            if (capacity < required)
                throw_error(NSE_ERR_BUFFER_TOO_SMALL, "diagnostics events buffer is too small");
            std::memcpy(buffer, out.data(), out.size());
            buffer[out.size()] = '\0';
            session->diagnostic_events.clear();
        }
        return required;
    });
}

int32_t nse_session_totals(nse_session* session, nse_totals* out_totals)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!out_totals) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_totals is null");
        *out_totals = nse_totals{};
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");

        std::int64_t upload_rate = 0;
        std::int64_t download_rate = 0;
        std::int64_t total_upload = 0;
        std::int64_t total_download = 0;
        std::int64_t num_peers = 0;
        std::int64_t num_seeds = 0;
        for (auto const& entry : session->torrents)
        {
            if (!entry.second.is_valid()) continue;
            lt::torrent_status const st = entry.second.status();
            upload_rate += static_cast<std::int64_t>(st.upload_payload_rate);
            download_rate += static_cast<std::int64_t>(st.download_payload_rate);
            total_upload += static_cast<std::int64_t>(st.total_upload);
            total_download += static_cast<std::int64_t>(st.total_download);
            num_peers += st.num_peers;
            num_seeds += st.num_seeds;
        }
        out_totals->torrent_count = static_cast<int32_t>(session->torrents.size());
        out_totals->num_peers = static_cast<int32_t>(num_peers);
        out_totals->num_seeds = static_cast<int32_t>(num_seeds);
        out_totals->total_upload = total_upload;
        out_totals->total_download = total_download;
        out_totals->upload_rate = upload_rate;
        out_totals->download_rate = download_rate;
        return NSE_OK;
    });
}

int32_t nse_session_upload_snapshot(nse_session* session,
                                     nse_torrent_upload* out_entries,
                                     int32_t capacity, int32_t* out_count)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!out_count) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_count is null");
        if (capacity < 0) throw_error(NSE_ERR_INVALID_ARGUMENT, "capacity must not be negative");
        if (capacity > 0 && !out_entries)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "out_entries is null");

        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");

        std::vector<std::pair<std::string, std::int64_t>> snapshot;
        snapshot.reserve(session->torrents.size());
        for (auto const& entry : session->torrents)
        {
            if (!entry.second.is_valid()) continue;
            snapshot.emplace_back(entry.first,
                                  static_cast<std::int64_t>(entry.second.status().total_upload));
        }
        *out_count = static_cast<int32_t>(snapshot.size());
        if (static_cast<std::size_t>(capacity) < snapshot.size())
        {
            return NSE_ERR_BUFFER_TOO_SMALL;
        }
        for (std::size_t i = 0; i < snapshot.size(); ++i)
        {
            std::memset(&out_entries[i], 0, sizeof(out_entries[i]));
            copy_c_string_trunc(snapshot[i].first, out_entries[i].id,
                                static_cast<int32_t>(sizeof(out_entries[i].id)));
            out_entries[i].total_upload = snapshot[i].second;
        }
        return NSE_OK;
    });
}

int32_t nse_session_add_torrent(nse_session* session, nse_add_torrent_params const* params,
                                 char* id_buffer, int32_t id_capacity)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!params) throw_error(NSE_ERR_INVALID_ARGUMENT, "params is null");
        if (!id_buffer) throw_error(NSE_ERR_INVALID_ARGUMENT, "id_buffer is null");
        // Validate the output buffer before adding anything: a torrent that
        // was added but whose id the caller cannot learn would be unreachable.
        if (id_capacity < NSE_MAX_ID_LEN)
            throw_error(NSE_ERR_BUFFER_TOO_SMALL, "id_buffer must hold at least NSE_MAX_ID_LEN bytes");
        id_buffer[0] = '\0';

        bool const has_bytes = params->torrent_bytes != nullptr;
        if (has_bytes && params->torrent_bytes_len <= 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "torrent_bytes_len must be positive");
        if (!has_bytes && params->torrent_bytes_len != 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "torrent_bytes_len is set but torrent_bytes is null");
        bool const has_magnet = params->magnet_uri && *params->magnet_uri;
        if (has_bytes == has_magnet)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "provide exactly one of torrent_bytes and magnet_uri");
        if (!params->save_path || !*params->save_path)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "save_path is required");
        if (params->flags & ~(NSE_ADD_PAUSED | NSE_ADD_SEED_MODE | NSE_ADD_FORCE_RECHECK))
            throw_error(NSE_ERR_INVALID_ARGUMENT, "unknown add flag bits");
        if (params->selected_file_count < 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "selected_file_count must be non-negative");
        if (params->selected_file_count > 0 && !params->selected_files)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "selected_files is null");
        if (params->rename_count < 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "rename_count must be non-negative");
        if (params->rename_count > 0 && !params->renames)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "renames is null");
        if (params->resume_data_len < 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "resume_data_len must be non-negative");
        if (params->resume_data_len > 0 && !params->resume_data)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "resume_data is null");
        if (params->initial_peer_count < 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "initial_peer_count must be non-negative");
        if (params->initial_peer_count > 0 && !params->initial_peers)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "initial_peers is null");
        if (params->web_seed_mirror_host_count < 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirror_host_count must be non-negative");
        if (params->web_seed_mirror_host_count > 0 && !params->web_seed_mirror_hosts)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirror_hosts is null");
        if (has_magnet && params->web_seed_mirror_host_count > 0)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirrors requires a .torrent");

        std::lock_guard<std::mutex> lock(session->mutex);
        nse_session& self = *session;
        if (!self.session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");

        std::string err;
        if (!ensure_directory(params->save_path, &err)) throw_error(NSE_ERR_IO, err);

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
                throw_error(NSE_ERR_INVALID_TORRENT,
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
                        throw_error(NSE_ERR_OUT_OF_RANGE, "selected file index out of range: " + std::to_string(index));
                    atp.file_priorities[static_cast<std::size_t>(index)] = lt::default_priority;
                }
            }
            for (int32_t i = 0; i < params->rename_count; ++i)
            {
                nse_file_rename const& rename = params->renames[i];
                if (rename.file_index < 0 || rename.file_index >= num_files)
                    throw_error(NSE_ERR_OUT_OF_RANGE, "rename file index out of range: " + std::to_string(rename.file_index));
                if (!rename.target_path || !*rename.target_path)
                    throw_error(NSE_ERR_INVALID_ARGUMENT, "rename target_path is empty");
                if (!ensure_parent_directory(rename.target_path, &err)) throw_error(NSE_ERR_IO, err);
                atp.renamed_files[lt::file_index_t(static_cast<int>(rename.file_index))] = rename.target_path;
            }

            // Nodestone (NCP): prepared external mirror mount table from the
            // signed manifest. The SDK core has already expanded ${VAR}
            // variables and validated base URLs; libtorrent consumes the
            // values as given and validates them defensively.
            for (int32_t h = 0; h < params->web_seed_mirror_host_count; ++h)
            {
                nse_web_seed_mirror_host const& host = params->web_seed_mirror_hosts[h];
                if (!host.host || !*host.host)
                    throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirrors host is empty");
                if (host.mount_count < 0)
                    throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirrors mount_count must be non-negative");
                if (host.mount_count > 0 && !host.mounts)
                    throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirrors mounts is null");
                std::string const host_key(host.host);
                if (atp.web_seed_mirrors.count(host_key) != 0)
                    throw_error(NSE_ERR_INVALID_ARGUMENT,
                                "duplicate web_seed_mirrors host: " + host_key);

                std::vector<lt::web_seed_mirror_mount> mounts;
                mounts.reserve(static_cast<std::size_t>(host.mount_count));
                for (int32_t m = 0; m < host.mount_count; ++m)
                {
                    nse_web_seed_mirror_mount const& mount = host.mounts[m];
                    if (mount.to_count < 0)
                        throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirrors to_count must be non-negative");
                    if (mount.to_count > 0 && !mount.to)
                        throw_error(NSE_ERR_INVALID_ARGUMENT, "web_seed_mirrors to is null");
                    lt::web_seed_mirror_mount out;
                    if (mount.from) out.from = mount.from;
                    out.to.reserve(static_cast<std::size_t>(mount.to_count));
                    for (int32_t j = 0; j < mount.to_count; ++j)
                    {
                        if (!mount.to[j])
                            throw_error(NSE_ERR_INVALID_ARGUMENT,
                                        "web_seed_mirrors to contains a null entry");
                        out.to.emplace_back(mount.to[j]);
                    }
                    mounts.push_back(std::move(out));
                }
                atp.web_seed_mirrors.emplace(host_key, std::move(mounts));
            }

            // Nodestone torrents ignore the top-level url-list; their web
            // seeds are derived from the file tree and mirror metadata (or
            // the prepared external table) at add-torrent time. Plain
            // torrents keep the url-list seeds supplied by the .torrent.
            if (atp.ti->has_ns_metadata())
                atp.url_seeds.clear();
        }
        else
        {
            if (params->flags & NSE_ADD_SEED_MODE)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "seed_mode requires a .torrent (a magnet has no metadata)");
            if (params->flags & NSE_ADD_FORCE_RECHECK)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "force_recheck requires a .torrent");
            if (params->selected_files != nullptr || params->selected_file_count > 0)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "file selection requires a .torrent");
            if (params->rename_count > 0)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "renames require a .torrent");
            if (params->resume_data_len > 0)
                throw_error(NSE_ERR_INVALID_ARGUMENT, "resume data requires a .torrent");

            lt::error_code ec;
            atp = lt::parse_magnet_uri(std::string_view(params->magnet_uri), ec);
            if (ec)
                throw_error(NSE_ERR_INVALID_TORRENT, "invalid magnet URI: " + error_code_message(ec));
            if (!atp.info_hashes.has_v1() && !atp.info_hashes.has_v2())
                throw_error(NSE_ERR_INVALID_TORRENT, "magnet URI contains no info-hash");
        }

        atp.save_path = params->save_path;
        if (params->max_connections > 0)
            atp.max_connections = params->max_connections;

        if (params->resume_data_len > 0)
        {
            lt::error_code ec;
            lt::add_torrent_params resume = lt::read_resume_data(
                lt::span<char const>(reinterpret_cast<char const*>(params->resume_data),
                                     static_cast<std::size_t>(params->resume_data_len)),
                ec);
            if (ec)
                throw_error(NSE_ERR_RESUME_INVALID, "invalid resume data: " + error_code_message(ec));
            if (!(resume.info_hashes == atp.info_hashes))
                throw_error(NSE_ERR_RESUME_INVALID, "resume data info-hash does not match the torrent");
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
            if (!peer) throw_error(NSE_ERR_INVALID_ARGUMENT, "initial_peers contains a null entry");
            boost::asio::ip::tcp::endpoint endpoint;
            std::string peer_error;
            if (!parse_numeric_endpoint(peer, &endpoint, &peer_error))
                throw_error(NSE_ERR_INVALID_ARGUMENT, peer_error);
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
        if (params->flags & NSE_ADD_PAUSED) atp.flags |= lt::torrent_flags::paused;
        if (params->flags & NSE_ADD_SEED_MODE) atp.flags |= lt::torrent_flags::seed_mode;

        std::string const id = id_from_hashes(atp.info_hashes);
        if (self.torrents.count(id)) throw_error(NSE_ERR_DUPLICATE, "torrent is already added: " + id);

        lt::error_code ec;
        lt::torrent_handle handle = self.session->add_torrent(std::move(atp), ec);
        if (ec)
        {
            if (ec.value() == static_cast<int>(lt::errors::duplicate_torrent))
                throw_error(NSE_ERR_DUPLICATE, "torrent is already added: " + id);
            throw_error(NSE_ERR_INVALID_TORRENT, "torrent could not be added: " + error_code_message(ec));
        }

        std::string const key = id_from_hashes(handle.info_hashes());
        if (self.torrents.count(key))
        {
            // libtorrent handed back an already-present torrent (a v1/v2 alias
            // of one of ours); reject without touching the existing entry.
            throw_error(NSE_ERR_DUPLICATE, "torrent is already added: " + key);
        }

        if (params->flags & NSE_ADD_FORCE_RECHECK) handle.force_recheck();
        self.torrents.emplace(key, handle);

        if (key.size() >= static_cast<std::size_t>(NSE_MAX_ID_LEN))
            throw_error(NSE_ERR_INTERNAL, "torrent id is longer than NSE_MAX_ID_LEN");
        std::memcpy(id_buffer, key.data(), key.size());
        id_buffer[key.size()] = '\0';
        return NSE_OK;
    });
}

int32_t nse_session_torrent_status(nse_session* session, char const* id,
                                    nse_torrent_status* out_status, char* error_buffer,
                                    int32_t error_capacity)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!id) throw_error(NSE_ERR_INVALID_ARGUMENT, "torrent id is null");
        if (!out_status) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_status is null");
        if (error_capacity < 0) throw_error(NSE_ERR_INVALID_ARGUMENT, "error_capacity must be non-negative");
        if (error_capacity > 0 && !error_buffer)
            throw_error(NSE_ERR_INVALID_ARGUMENT, "error_buffer is null with non-zero capacity");
        if (error_buffer && error_capacity > 0) error_buffer[0] = '\0';
        *out_status = nse_torrent_status{};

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
        return NSE_OK;
    });
}

int32_t nse_session_torrent_info(nse_session* session, char const* id, nse_torrent_info** out_info)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (!out_info) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_info is null");
        *out_info = nullptr;
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NSE_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
        *out_info = make_torrent_info(*ti).release();
        return NSE_OK;
    });
}

int64_t nse_session_torrent_export(nse_session* session, char const* id, uint8_t* buffer, int64_t capacity)
{
    return call<int64_t>([&]() -> int64_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (capacity < 0) throw_error(NSE_ERR_INVALID_ARGUMENT, "capacity must be non-negative");
        if (capacity > 0 && !buffer) throw_error(NSE_ERR_INVALID_ARGUMENT, "buffer is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is shut down");
        lt::torrent_handle handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti)
            throw_error(NSE_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
        lt::info_hash_t const target = handle.info_hashes();
        // Ask libtorrent to assemble resume data. For v2 torrents the resume
        // data carries the merkle trees reconstructed from the verified
        // metadata; exporting only the torrent_info would silently drop the
        // piece layers (or require allow_missing_piece_layer, as 0.4 did not).
        handle.save_resume_data(lt::torrent_handle::save_info_dict);

        std::vector<char> bytes;
        std::string failure;
        bool saved = false;
        auto const deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);
        while (!saved && failure.empty())
        {
            std::vector<lt::alert*> alerts;
            session->session->pop_alerts(&alerts);
            capture_diagnostic_alerts(*session, alerts);
            for (lt::alert* raw : alerts)
            {
                if (auto const* resume = lt::alert_cast<lt::save_resume_data_alert>(raw))
                {
                    if (!(resume->handle.info_hashes() == target)) continue;
                    if (!resume->params.ti) continue;
                    bytes = lt::write_torrent_file_buf(resume->params, lt::write_torrent_flags_t{});
                    saved = true;
                    break;
                }
                if (auto const* failed = lt::alert_cast<lt::save_resume_data_failed_alert>(raw))
                {
                    if (failed->handle.info_hashes() == target)
                    {
                        failure = "cannot assemble torrent metadata: "
                            + error_code_message(failed->error);
                        break;
                    }
                }
            }
            if (saved || !failure.empty()) break;
            if (std::chrono::steady_clock::now() >= deadline)
            {
                failure = "timed out assembling a .torrent from torrent metadata";
                break;
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
        if (!saved)
            throw_error(NSE_ERR_LIBTORRENT,
                        failure.empty() ? "cannot assemble torrent metadata" : failure);

        std::int64_t const needed = static_cast<std::int64_t>(bytes.size());
        if (buffer && capacity > 0 && !bytes.empty())
        {
            std::size_t const to_copy = static_cast<std::size_t>(std::min<std::int64_t>(capacity, needed));
            std::memcpy(buffer, bytes.data(), to_copy);
        }
        return needed;
    });
}

int32_t nse_session_torrent_pause(nse_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        handle.pause();
        return NSE_OK;
    });
}

int32_t nse_session_torrent_resume(nse_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        // The SDK drives torrents itself; libtorrent's queue must not resume a
        // torrent the caller paused.
        handle.unset_flags(lt::torrent_flags::auto_managed);
        handle.resume();
        return NSE_OK;
    });
}

int32_t nse_session_torrent_force_recheck(nse_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        handle.force_recheck();
        return NSE_OK;
    });
}

int32_t nse_session_torrent_flush(nse_session* session, char const* id, int32_t timeout_ms)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        if (!session->session) throw_error(NSE_ERR_NOT_RUNNING, "session is not running");
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        if (!handle.is_valid()) throw_error(NSE_ERR_NOT_FOUND, "torrent is not active");
        handle.flush_cache();
        if (timeout_ms <= 0) return NSE_OK;
        auto const deadline =
            std::chrono::steady_clock::now() + std::chrono::milliseconds(timeout_ms);
        auto const target = handle.info_hashes();
        for (;;) {
            std::vector<lt::alert*> alerts;
            session->session->pop_alerts(&alerts);
            capture_diagnostic_alerts(*session, alerts);
            for (lt::alert* raw : alerts) {
                if (auto const* flushed = lt::alert_cast<lt::cache_flushed_alert>(raw)) {
                    if (flushed->handle.is_valid()
                        && flushed->handle.info_hashes() == target) {
                        return NSE_OK;
                    }
                }
            }
            if (std::chrono::steady_clock::now() >= deadline) return NSE_OK;
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
    });
}

int32_t nse_session_torrent_force_reannounce(nse_session* session, char const* id)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        handle.force_reannounce();
        return NSE_OK;
    });
}

int32_t nse_session_torrent_set_file_priorities(nse_session* session, char const* id,
                                                 int32_t const* selected_files, int32_t selected_count)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (selected_count < 0) throw_error(NSE_ERR_INVALID_ARGUMENT, "selected_count must be non-negative");
        if (selected_count > 0 && !selected_files) throw_error(NSE_ERR_INVALID_ARGUMENT, "selected_files is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NSE_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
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
                    throw_error(NSE_ERR_OUT_OF_RANGE, "selected file index out of range: " + std::to_string(index));
                priorities[static_cast<std::size_t>(index)] = lt::default_priority;
            }
        }
        handle.prioritize_files(priorities);
        return NSE_OK;
    });
}

int32_t nse_session_torrent_rename_file(nse_session* session, char const* id,
                                         int32_t file_index, char const* target_path)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        if (file_index < 0) throw_error(NSE_ERR_OUT_OF_RANGE, "file_index must be non-negative");
        if (!target_path || !*target_path) throw_error(NSE_ERR_INVALID_ARGUMENT, "target_path is empty");
        std::string err;
        if (!ensure_parent_directory(target_path, &err)) throw_error(NSE_ERR_IO, err);
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        std::shared_ptr<lt::torrent_info const> const ti = handle.torrent_file();
        if (!ti) throw_error(NSE_ERR_NO_METADATA, std::string("torrent has no metadata yet: ") + id);
        if (file_index >= ti->num_files())
            throw_error(NSE_ERR_OUT_OF_RANGE, "file index out of range: " + std::to_string(file_index));
        // Asynchronous inside libtorrent; completion is reported via alerts
        // that this callback-free shim intentionally does not surface.
        handle.rename_file(lt::file_index_t(static_cast<int>(file_index)), std::string(target_path));
        return NSE_OK;
    });
}

int32_t nse_session_torrent_remove(nse_session* session, char const* id, int32_t delete_files)
{
    return call<int32_t>([&]() -> int32_t {
        if (!session) throw_error(NSE_ERR_INVALID_ARGUMENT, "session is null");
        std::lock_guard<std::mutex> lock(session->mutex);
        lt::torrent_handle& handle = find_handle_locked(*session, id);
        if (delete_files)
            session->session->remove_torrent(handle, lt::session_handle::delete_files);
        else
            session->session->remove_torrent(handle);
        session->torrents.erase(std::string(id));
        return NSE_OK;
    });
}

int32_t nse_torrent_parse(uint8_t const* bytes, int64_t length, nse_torrent_info** out_info)
{
    return call<int32_t>([&]() -> int32_t {
        if (!out_info) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_info is null");
        *out_info = nullptr;
        if (!bytes) throw_error(NSE_ERR_INVALID_ARGUMENT, "bytes is null");
        if (length <= 0) throw_error(NSE_ERR_INVALID_TORRENT, "torrent bytes are empty");
        lt::error_code ec;
        lt::load_torrent_limits limits{};
        lt::add_torrent_params const atp = lt::load_torrent_buffer(
            lt::span<char const>(reinterpret_cast<char const*>(bytes), static_cast<std::size_t>(length)),
            ec, limits);
        if (ec || !atp.ti || !atp.ti->is_valid())
            throw_error(NSE_ERR_INVALID_TORRENT,
                        "invalid torrent: " + (ec ? error_code_message(ec) : std::string("missing torrent info")));
        *out_info = make_torrent_info(*atp.ti).release();
        return NSE_OK;
    });
}

void nse_torrent_info_free(nse_torrent_info* info)
{
    delete info;
}

const char* nse_torrent_info_name(nse_torrent_info const* info)
{
    return info ? info->name.c_str() : "";
}

const char* nse_torrent_info_hash_v1(nse_torrent_info const* info)
{
    return info ? info->hash_v1.c_str() : "";
}

const char* nse_torrent_info_hash_v2(nse_torrent_info const* info)
{
    return info ? info->hash_v2.c_str() : "";
}

int64_t nse_torrent_info_total_size(nse_torrent_info const* info)
{
    return info ? info->total_size : 0;
}

int32_t nse_torrent_info_piece_length(nse_torrent_info const* info)
{
    return info ? info->piece_length : 0;
}

int32_t nse_torrent_info_num_files(nse_torrent_info const* info)
{
    return info ? static_cast<int32_t>(info->files.size()) : 0;
}

int32_t nse_torrent_info_file(nse_torrent_info const* info, int32_t file_index, nse_file_entry* out_entry)
{
    return call<int32_t>([&]() -> int32_t {
        if (!info) throw_error(NSE_ERR_INVALID_ARGUMENT, "torrent info is null");
        if (!out_entry) throw_error(NSE_ERR_INVALID_ARGUMENT, "out_entry is null");
        if (file_index < 0 || file_index >= static_cast<int32_t>(info->files.size()))
            throw_error(NSE_ERR_OUT_OF_RANGE, "file index out of range: " + std::to_string(file_index));
        *out_entry = info->files[static_cast<std::size_t>(file_index)].entry;
        return NSE_OK;
    });
}

int32_t nse_torrent_info_file_path(nse_torrent_info const* info, int32_t file_index,
                                    char* buffer, int32_t capacity)
{
    return call<int32_t>([&]() -> int32_t {
        if (!info) throw_error(NSE_ERR_INVALID_ARGUMENT, "torrent info is null");
        if (file_index < 0 || file_index >= static_cast<int32_t>(info->files.size()))
            throw_error(NSE_ERR_OUT_OF_RANGE, "file index out of range: " + std::to_string(file_index));
        return copy_string_result(info->files[static_cast<std::size_t>(file_index)].path, buffer, capacity);
    });
}

} // extern "C"
