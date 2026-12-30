#!/usr/bin/env bash
#
# Build a complete prefix for the explicit libtorrent-ns-sys override from a
# source-built libtorrent install plus system/package-manager Boost and OpenSSL
# headers. This keeps the SDK's source-build CI and release jobs exercising the
# same prebuilt-sys build path as crate consumers.
#
# Usage:
#   scripts/stage-sys-prefix.sh <libtorrent-prefix> <output> \
#       <boost-prefix-or-include-root> <openssl-prefix-or-include-root> \
#       [--copy-libs <lib-dir>] [--copy-dlls <bin-dir>]
#
# The Boost and OpenSSL arguments may be either an install prefix containing
# include/<name> or an include root containing <name> directly (for example
# /usr/include). Copying DLL directories is only needed when the source build
# links a shared OpenSSL, because libtorrent-ns-sys discovers and stages those
# runtime files from the payload.
set -euo pipefail

die() { printf 'stage-sys-prefix: %s\n' "$*" >&2; exit 2; }

usage() {
    printf 'usage: %s <libtorrent-prefix> <output> <boost-root> <openssl-root> [--copy-libs <dir>] [--copy-dlls <dir>]\n' \
        "$0" >&2
    exit 2
}

[ "$#" -ge 4 ] || usage
lt_prefix="$1"
out="$2"
boost_root="$3"
openssl_root="$4"
shift 4
copy_libs=()
copy_dlls=()
copy_libs_count=0
copy_dlls_count=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --copy-libs)
            [ "$#" -ge 2 ] || usage
            copy_libs+=("$2")
            copy_libs_count=$((copy_libs_count + 1))
            shift 2
            ;;
        --copy-dlls)
            [ "$#" -ge 2 ] || usage
            copy_dlls+=("$2")
            copy_dlls_count=$((copy_dlls_count + 1))
            shift 2
            ;;
        *) usage ;;
    esac
done

[ -d "$lt_prefix" ] || die "libtorrent prefix does not exist: $lt_prefix"
[ -d "$boost_root" ] || die "Boost root does not exist: $boost_root"
[ -d "$openssl_root" ] || die "OpenSSL root does not exist: $openssl_root"

case "$out" in
    ""|"/"|"\\") die "refusing to use '$out' as the output directory" ;;
esac
mkdir -p "$out"
out="$(cd "$out" && pwd)"
lt_abs="$(cd "$lt_prefix" && pwd)"
[ "$out" != "$lt_abs" ] || die "output must not be the libtorrent prefix"
[ "$out" != "/" ] || die "refusing to use / as the output directory"

rm -rf "$out"
mkdir -p "$out"
cp -a "$lt_prefix/." "$out/"
[ -f "$out/include/libtorrent/session.hpp" ] || \
    die "$lt_prefix does not look like a libtorrent install (include/libtorrent/session.hpp missing)"

stage_headers() {
    local root="$1" name="$2" src
    if [ -d "$root/include/$name" ]; then
        src="$root/include/$name"
    elif [ -d "$root/$name" ]; then
        src="$root/$name"
    else
        die "cannot find $name headers under $root (looked for include/$name and $name)"
    fi
    rm -rf "$out/include/$name"
    cp -a "$src" "$out/include/$name"
}

stage_headers "$boost_root" boost
stage_headers "$openssl_root" openssl

copy_patterns() {
    local src_dir="$1" dest_dir="$2"
    shift 2
    local pattern files
    [ -d "$src_dir" ] || die "copy source does not exist: $src_dir"
    mkdir -p "$dest_dir"
    for pattern in "$@"; do
        files=("$src_dir"/$pattern)
        [ "${#files[@]}" -gt 0 ] || die "no files match $pattern under $src_dir"
        cp -a "${files[@]}" "$dest_dir/"
    done
}

if [ "$copy_libs_count" -gt 0 ]; then
    for dir in "${copy_libs[@]}"; do
        copy_patterns "$dir" "$out/lib" 'libssl*' 'libcrypto*'
    done
fi
if [ "$copy_dlls_count" -gt 0 ]; then
    for dir in "${copy_dlls[@]}"; do
        copy_patterns "$dir" "$out/bin" 'libssl*.dll' 'libcrypto*.dll'
    done
fi

printf '%s\n' "$out"
