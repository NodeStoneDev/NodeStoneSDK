#!/usr/bin/env bash
#
# Trim profiles for the pinned libtorrent fork and the nse shim.
#
# One set of compile-time switches must reach both the libtorrent CMake build
# and crates/nodestone-engine/build.rs. This script is the shell-side source of
# that mapping; build.rs carries the same table and verifies the stamp written
# by `stamp` after installing libtorrent.
#
# Levels:
#   0  upstream defaults (local developer toolchain compatibility)
#   1  conservative release default: streaming / super-seeding / share-mode off
#   2  explicit full trim (the 0.4 set): level 1 plus logging, mutable torrents,
#      I2P, mmap disk I/O and map_view_of_file
#
# Usage:
#   scripts/libtorrent-trim.sh validate <level>
#   scripts/libtorrent-trim.sh cmake-args <level>
#   scripts/libtorrent-trim.sh defines <level>
#   scripts/libtorrent-trim.sh cxxflags <level>
#   scripts/libtorrent-trim.sh stamp <prefix> <level>
#   scripts/libtorrent-trim.sh verify-stamp <prefix> <level>
#
# `cmake-args` prints one line of -D options, `defines` one macro per line and
# `cxxflags` one line of -D options; callers word-split or read them into an
# array.
set -euo pipefail

die() { printf 'libtorrent-trim: %s\n' "$*" >&2; exit 2; }

level_args() {
    local level="$1"
    case "$level" in
        0) ;;
        1|2) ;;
        *) die "level must be 0, 1 or 2 (got '$level')" ;;
    esac
}

cmake_args_for() {
    level_args "$1"
    local args=""
    case "$1" in
        1|2) args="-Dstreaming=OFF -Dshare-mode=OFF -Dsuper-seeding=OFF" ;;
    esac
    case "$1" in
        2) args="$args -Dlogging=OFF -Dmutable-torrents=OFF -Di2p=OFF -Dmmap-disk-io=OFF" ;;
    esac
    printf '%s\n' "$args"
}

defines_for() {
    level_args "$1"
    case "$1" in
        1|2)
            printf '%s\n' TORRENT_DISABLE_STREAMING TORRENT_DISABLE_SUPERSEEDING \
                TORRENT_DISABLE_SHARE_MODE
            ;;
    esac
    case "$1" in
        2)
            printf '%s\n' TORRENT_DISABLE_LOGGING TORRENT_DISABLE_MUTABLE_TORRENTS \
                TORRENT_USE_I2P=0 TORRENT_HAVE_MMAP=0 TORRENT_HAVE_MAP_VIEW_OF_FILE=0
            ;;
    esac
}

sub="${1:-}"
case "$sub" in
    validate)
        [[ $# -eq 2 ]] || die "usage: $0 validate <level>"
        level_args "$2"
        ;;
    cmake-args)
        [[ $# -eq 2 ]] || die "usage: $0 cmake-args <level>"
        cmake_args_for "$2"
        ;;
    defines)
        [[ $# -eq 2 ]] || die "usage: $0 defines <level>"
        defines_for "$2"
        ;;
    cxxflags)
        [[ $# -eq 2 ]] || die "usage: $0 cxxflags <level>"
        out=""
        while IFS= read -r define; do
            [[ -n "$define" ]] || continue
            out="$out -D$define"
        done < <(defines_for "$2")
        printf '%s\n' "${out# }"
        ;;
    stamp)
        [[ $# -eq 3 ]] || die "usage: $0 stamp <prefix> <level>"
        prefix="$2"
        level="$3"
        level_args "$level"
        out="$(defines_for "$level" | paste -sd, -)"
        dir="$prefix/share/nodestone"
        mkdir -p "$dir"
        {
            printf 'level=%s\n' "$level"
            printf 'macros=%s\n' "$out"
        } > "$dir/libtorrent-trim.txt"
        ;;
    verify-stamp)
        [[ $# -eq 3 ]] || die "usage: $0 verify-stamp <prefix> <level>"
        prefix="$2"
        level="$3"
        level_args "$level"
        file="$prefix/share/nodestone/libtorrent-trim.txt"
        [[ -f "$file" ]] || die "missing trim stamp: $file"
        got="$(sed -n 's/^level=//p' "$file" | head -n1)"
        [[ "$got" == "$level" ]] || die "trim stamp level $got does not match requested $level"
        ;;
    *)
        die "unknown subcommand: ${sub:-<empty>}"
        ;;
esac
