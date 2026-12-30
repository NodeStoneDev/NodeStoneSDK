#!/usr/bin/env bash
#
# Build the shared libtorrent-ns used by the Android SDK against a static
# OpenSSL prefix. arm64-v8a is the shipped ABI; x86_64 is built only for the
# emulator instrumentation tests.
#
# Usage:
#   scripts/build-libtorrent-android.sh <source-dir> <build-dir> <install-prefix> \
#       <openssl-prefix> <boost-include>
#
# Environment:
#   ANDROID_NDK_ROOT  required; NDK r28c or newer
#   ANDROID_API       optional API level (default 26)
#   NODESTONE_ANDROID_ABI  arm64-v8a (default) or x86_64 (tests only)
#   NODESTONE_TRIM_LEVEL  libtorrent trim level (default 2)
#   JOBS              parallel build jobs (default nproc)
#
# The installed library is renamed to an unversioned libtorrent-rasterbar.so
# with a matching SONAME, because Android's APK packager and dynamic loader
# expect unversioned library names. OpenSSL is linked statically and its
# symbols are hidden from the shared library's dynamic symbol table.

set -euo pipefail

die() { printf 'build-libtorrent-android: %s\n' "$*" >&2; exit 1; }
note() { printf 'build-libtorrent-android: %s\n' "$*" >&2; }

[[ $# -eq 5 ]] || die "usage: $0 <source-dir> <build-dir> <install-prefix> <openssl-prefix> <boost-include>"
: "${ANDROID_NDK_ROOT:?ANDROID_NDK_ROOT is required (NDK r28c or newer)}"

native_path() {
    if command -v cygpath >/dev/null 2>&1; then
        case "$1" in
            [A-Za-z]:*|/*) cygpath -m "$1" ;;
            *) printf '%s\n' "$1" ;;
        esac
    else
        printf '%s\n' "$1"
    fi
}

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="$(native_path "$1")"
BUILD="$(native_path "$2")"
PREFIX="$(native_path "$3")"
OPENSSL="$(native_path "$4")"
BOOST_INC="$(native_path "$5")"
NDK="$(native_path "$ANDROID_NDK_ROOT")"
ANDROID_API="${ANDROID_API:-26}"
TRIM_LEVEL="${NODESTONE_TRIM_LEVEL:-2}"
JOBS="${JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)}"
ABI="${NODESTONE_ANDROID_ABI:-arm64-v8a}"
case "$ABI" in
    arm64-v8a|x86_64) ;;
    *) die "unsupported NODESTONE_ANDROID_ABI=$ABI (expected arm64-v8a or x86_64)" ;;
esac

[[ -f "$SRC/CMakeLists.txt" ]] || die "libtorrent source not found under $SRC"
[[ -f "$NDK/build/cmake/android.toolchain.cmake" ]] \
    || die "NDK CMake toolchain not found under $NDK/build/cmake"
[[ -f "$OPENSSL/lib/libssl.a" && -f "$OPENSSL/lib/libcrypto.a" ]] \
    || die "static OpenSSL archives not found under $OPENSSL/lib"
[[ -d "$BOOST_INC/boost" ]] || die "Boost headers not found under $BOOST_INC/boost"
command -v cmake >/dev/null 2>&1 || die "cmake not found"
command -v patchelf >/dev/null 2>&1 || die "patchelf not found"

TRIM_CMAKE=()
while IFS= read -r line; do
    [[ -n "$line" ]] && TRIM_CMAKE+=("$line")
done < <(bash "$ROOT/scripts/libtorrent-trim.sh" cmake-args "$TRIM_LEVEL")
[[ ${#TRIM_CMAKE[@]} -gt 0 ]] || die "libtorrent-trim.sh produced no CMake arguments"

mkdir -p "$BUILD" "$PREFIX"

note "configuring libtorrent-ns for Android $ABI (API $ANDROID_API, trim $TRIM_LEVEL)"
cmake -S "$SRC" -B "$BUILD" -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI="$ABI" \
    -DANDROID_PLATFORM="android-${ANDROID_API}" \
    -DANDROID_STL=c++_shared \
    -DCMAKE_BUILD_TYPE=MinSizeRel \
    -DCMAKE_INSTALL_PREFIX="$PREFIX" \
    -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=ON \
    -Dwebtorrent=OFF -Dbuild_tests=OFF -Dbuild_examples=OFF \
    -Dbuild_tools=OFF -Dpython-bindings=OFF \
    "${TRIM_CMAKE[@]}" \
    -DOPENSSL_ROOT_DIR="$OPENSSL" \
    -DOPENSSL_INCLUDE_DIR="$OPENSSL/include" \
    -DOPENSSL_CRYPTO_LIBRARY="$OPENSSL/lib/libcrypto.a" \
    -DOPENSSL_SSL_LIBRARY="$OPENSSL/lib/libssl.a" \
    -DOPENSSL_USE_STATIC_LIBS=ON \
    -DBOOST_ROOT="$(dirname "$BOOST_INC")" \
    -DBoost_NO_SYSTEM_PATHS=ON \
    -DBOOST_INCLUDEDIR="$BOOST_INC" \
    -DBoost_INCLUDE_DIR="$BOOST_INC" \
    -DCMAKE_PREFIX_PATH="$OPENSSL" \
    -DCMAKE_SHARED_LINKER_FLAGS="-Wl,--exclude-libs,ALL"

note "building libtorrent-ns"
cmake --build "$BUILD" --parallel "$JOBS"
note "installing libtorrent-ns"
cmake --install "$BUILD"

[[ -f "$PREFIX/include/libtorrent/ns_version.hpp" ]] \
    || die "installed prefix is missing include/libtorrent/ns_version.hpp"

# CMake installs versioned shared objects and symlinks. Android expects the
# plain libtorrent-rasterbar.so name, both on disk and in DT_SONAME.
VERSIONED="$(find "$PREFIX/lib" -maxdepth 1 -type f -name 'libtorrent-rasterbar.so.*' | head -1)"
UNVERSIONED="$PREFIX/lib/libtorrent-rasterbar.so"
if [[ -n "$VERSIONED" ]]; then
    cp -f "$VERSIONED" "$UNVERSIONED"
elif [[ ! -f "$UNVERSIONED" ]]; then
    die "installed libtorrent shared library not found under $PREFIX/lib"
fi
patchelf --set-soname libtorrent-rasterbar.so "$UNVERSIONED"
find "$PREFIX/lib" -maxdepth 1 \( -type f -o -type l \) \
    \( -name 'libtorrent-rasterbar.so.*' -o -name 'libtorrent-rasterbar.so.2*' \) -delete

bash "$ROOT/scripts/libtorrent-trim.sh" stamp "$PREFIX" "$TRIM_LEVEL"
mkdir -p "$PREFIX/share/nodestone"
cp -f "$SRC/COPYING" "$PREFIX/LICENSE"

if command -v readelf >/dev/null 2>&1; then
    if readelf -d "$UNVERSIONED" | grep -qE 'NEEDED.*lib(ssl|crypto)\.so'; then
        die "libtorrent-rasterbar.so still depends on a shared OpenSSL library"
    fi
fi

note "done: $PREFIX/lib/libtorrent-rasterbar.so (trim level $TRIM_LEVEL)"
