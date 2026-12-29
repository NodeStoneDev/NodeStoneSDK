// Compile-time layout fingerprint for the libtorrent public types the SDK
// crosses the shared-library boundary with.
//
// The fingerprint is computed at build time by nse_layout_probe.cpp (compiled
// with the same trim defines and installed headers as the shim) and embedded
// in the generated nse_layout.h consumed by nse_engine.cpp. nse_session_create
// recomputes it at runtime and returns NSE_ERR_ABI_MISMATCH when the shim and
// the expected layout disagree.
#ifndef NSE_LAYOUT_FINGERPRINT_H
#define NSE_LAYOUT_FINGERPRINT_H

#include <cstddef>
#include <cstdint>

#include <libtorrent/add_torrent_params.hpp>
#include <libtorrent/alert.hpp>
#include <libtorrent/peer_connection_interface.hpp>
#include <libtorrent/peer_info.hpp>
#include <libtorrent/session_params.hpp>
#include <libtorrent/settings_pack.hpp>
#include <libtorrent/torrent_handle.hpp>
#include <libtorrent/torrent_status.hpp>

namespace nse_layout
{
inline void mix(std::uint64_t& hash, std::uint64_t value)
{
    hash ^= value;
    hash *= 1099511628211ULL; // FNV-1a prime
}

template <typename T>
inline void type(std::uint64_t& hash)
{
    mix(hash, static_cast<std::uint64_t>(sizeof(T)));
    mix(hash, static_cast<std::uint64_t>(alignof(T)));
}

inline std::uint64_t fingerprint()
{
    std::uint64_t hash = 1469598103934665603ULL; // FNV-1a offset basis
    // The feature macros change vtable shape and enum members even where
    // sizeof/offsetof happen to stay the same, so mix the compile-time
    // configuration itself first.
#ifdef TORRENT_DISABLE_STREAMING
    mix(hash, 0x11);
#endif
#ifdef TORRENT_DISABLE_SUPERSEEDING
    mix(hash, 0x12);
#endif
#ifdef TORRENT_DISABLE_SHARE_MODE
    mix(hash, 0x13);
#endif
#ifdef TORRENT_DISABLE_LOGGING
    mix(hash, 0x14);
#endif
#ifdef TORRENT_DISABLE_MUTABLE_TORRENTS
    mix(hash, 0x15);
#endif
#ifdef TORRENT_USE_I2P
    mix(hash, 0x100 | static_cast<std::uint64_t>(TORRENT_USE_I2P & 1));
#else
    mix(hash, 0x101);
#endif
#ifdef TORRENT_HAVE_MMAP
    mix(hash, 0x100 | static_cast<std::uint64_t>(TORRENT_HAVE_MMAP & 1));
#else
    mix(hash, 0x101);
#endif
#ifdef TORRENT_HAVE_MAP_VIEW_OF_FILE
    mix(hash, 0x100 | static_cast<std::uint64_t>(TORRENT_HAVE_MAP_VIEW_OF_FILE & 1));
#else
    mix(hash, 0x101);
#endif
    type<libtorrent::peer_info>(hash);
    type<libtorrent::peer_connection_interface>(hash);
    type<libtorrent::settings_pack>(hash);
    type<libtorrent::session_params>(hash);
    type<libtorrent::add_torrent_params>(hash);
    type<libtorrent::torrent_handle>(hash);
    type<libtorrent::torrent_status>(hash);
    type<libtorrent::alert>(hash);
    mix(hash, static_cast<std::uint64_t>(offsetof(libtorrent::add_torrent_params, flags)));
    mix(hash, static_cast<std::uint64_t>(offsetof(libtorrent::add_torrent_params, save_path)));
    mix(hash, static_cast<std::uint64_t>(sizeof(libtorrent::settings_pack::proxy_type)));
    return hash;
}
} // namespace nse_layout

#endif // NSE_LAYOUT_FINGERPRINT_H
