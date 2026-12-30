#!/usr/bin/env bash
#
# Build the NodeStoneSDK Android AAR for the shipped arm64-v8a ABI. The
# test-only x86_64 ABI (used by the emulator instrumentation job) stops after
# staging its JNI libraries when --jni-only is passed.
#
# Usage:
#   scripts/build-android.sh [--skip-native] [--with-sample] [--jni-only]
#
# Environment:
#   ANDROID_NDK_ROOT        NDK r28c or newer (required)
#   ANDROID_HOME / ANDROID_SDK_ROOT  Android SDK used by Gradle (required)
#   JAVA_HOME               JDK 17 (required by Gradle/AGP)
#   GRADLE                  Gradle executable (default: gradle, version 8.9+)
#   NODESTONE_BOOST_INCLUDE Boost header root (default: /usr/include)
#   NODESTONE_TRIM_LEVEL    libtorrent trim level (default: 2)
#   NODESTONE_ANDROID_WORK  build directory (default: <repo>/build-android)
#   NODESTONE_RELEASE_VERSION  version used for the AAR name and Gradle
#                           metadata (default: Cargo.toml workspace version)
#   NODESTONE_ANDROID_ABI   arm64-v8a (default, shipped) or x86_64 (tests only;
#                           requires --jni-only)
#
# With --skip-native the script reuses an existing native build:
#   NODESTONE_LIBTORRENT_NS_PREFIX  complete sys prefix (headers + lib)
#   NODESTONE_LIBTORRENT_PREFIX     libtorrent install prefix (lib/)
#   OPENSSL_PREFIX                  static OpenSSL prefix for openssl-sys
#
# Steps: static OpenSSL -> libtorrent -> staged sys prefix -> cargo capi ->
# JNI -> jniLibs -> Gradle AAR -> static verification.

set -euo pipefail

die() { printf 'build-android: %s\n' "$*" >&2; exit 1; }
note() { printf 'build-android: %s\n' "$*" >&2; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SKIP_NATIVE=0
WITH_SAMPLE=0
JNI_ONLY=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-native) SKIP_NATIVE=1 ;;
        --with-sample) WITH_SAMPLE=1 ;;
        --jni-only) JNI_ONLY=1 ;;
        -h|--help)
            sed -n '2,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

ABI="${NODESTONE_ANDROID_ABI:-arm64-v8a}"
case "$ABI" in
    arm64-v8a)
        RUST_TARGET="aarch64-linux-android"
        CLANG_TRIPLE="aarch64-linux-android"
        ;;
    x86_64)
        RUST_TARGET="x86_64-linux-android"
        CLANG_TRIPLE="x86_64-linux-android"
        ;;
    *)
        printf 'build-android: unsupported NODESTONE_ANDROID_ABI=%s (expected arm64-v8a or x86_64)\n' "$ABI" >&2
        exit 1
        ;;
esac
if [[ "$ABI" != "arm64-v8a" && "$JNI_ONLY" != 1 ]]; then
    printf 'build-android: NODESTONE_ANDROID_ABI=%s is test-only; pass --jni-only (the shipped ABI is arm64-v8a)\n' "$ABI" >&2
    exit 1
fi
TARGET_UNDERSCORE="${RUST_TARGET//-/_}"
TARGET_KEY="$(printf '%s' "$RUST_TARGET" | tr 'a-z-' 'A-Z_')"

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

NDK_ROOT="$(native_path "${ANDROID_NDK_ROOT:-${ANDROID_NDK_HOME:-}}")"
[[ -n "$NDK_ROOT" && -d "$NDK_ROOT" ]] \
    || die "set ANDROID_NDK_ROOT to an installed Android NDK (r28c or newer)"
[[ -f "$NDK_ROOT/build/cmake/android.toolchain.cmake" ]] \
    || die "invalid ANDROID_NDK_ROOT: CMake toolchain not found under $NDK_ROOT"

ANDROID_API="${ANDROID_API:-26}"
TRIM_LEVEL="${NODESTONE_TRIM_LEVEL:-2}"
WORK="$(native_path "${NODESTONE_ANDROID_WORK:-$ROOT/build-android}")"
GRADLE="${GRADLE:-gradle}"
BC="${NODESTONE_BOOST_INCLUDE:-/usr/include}"

PREBUILT="$(find "$NDK_ROOT/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | head -1)"
[[ -n "$PREBUILT" ]] || die "NDK LLVM toolchain not found under $NDK_ROOT/toolchains/llvm/prebuilt"
TOOLBIN="$PREBUILT/bin"
CLANG="$TOOLBIN/${CLANG_TRIPLE}${ANDROID_API}-clang"
CLANGXX="$TOOLBIN/${CLANG_TRIPLE}${ANDROID_API}-clang++"
[[ -x "$CLANG" && -x "$CLANGXX" ]] \
    || die "NDK API ${ANDROID_API} C/C++ drivers not found in $TOOLBIN"
READELF="$TOOLBIN/llvm-readelf"
NM="$TOOLBIN/llvm-nm"
AR_BIN="$TOOLBIN/llvm-ar"
RANLIB_BIN="$TOOLBIN/llvm-ranlib"
[[ -x "$READELF" && -x "$NM" && -x "$AR_BIN" && -x "$RANLIB_BIN" ]] \
    || die "NDK llvm-readelf/llvm-nm/llvm-ar/llvm-ranlib not found in $TOOLBIN"

for tool in cargo cmake ninja python3 patchelf; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
command -v "$GRADLE" >/dev/null 2>&1 || die "Gradle not found (set GRADLE or install gradle 8.9+)"

OPENSSL_PREFIX=""
LT_PREFIX=""
SYS_PREFIX=""
if [[ "$SKIP_NATIVE" == 0 ]]; then
    for tool in perl make; do
        command -v "$tool" >/dev/null 2>&1 || die "$tool is required for the native build"
    done
    [[ -d "$BC/boost" ]] || die "Boost headers not found under $BC/boost (set NODESTONE_BOOST_INCLUDE)"

    OPENSSL_SRC="$WORK/openssl-src"
    OPENSSL_BUILD="$WORK/openssl-build-$ABI"
    OPENSSL_PREFIX="$WORK/openssl-$ABI"
    LT_SRC="$WORK/libtorrent-src"
    LT_BUILD="$WORK/libtorrent-build-$ABI"
    LT_PREFIX="$WORK/libtorrent-$ABI"
    SYS_PREFIX="$WORK/sys-prefix-$ABI"
    mkdir -p "$WORK"

    if [[ ! -f "$OPENSSL_SRC/Configure" ]]; then
        note "fetching OpenSSL 3.6.2"
        bash "$ROOT/scripts/fetch-openssl.sh" "$OPENSSL_SRC"
    fi
    note "building static OpenSSL for Android $ABI"
    ANDROID_API="$ANDROID_API" NODESTONE_ANDROID_ABI="$ABI" \
        bash "$ROOT/scripts/build-openssl-android.sh" \
        "$OPENSSL_SRC" "$OPENSSL_BUILD" "$OPENSSL_PREFIX"

    note "fetching pinned libtorrent"
    bash "$ROOT/scripts/fetch-libtorrent.sh" "$LT_SRC"
    # CMake treats /usr/include as an implicit host include directory and omits
    # it from cross-compile command lines, so the NDK compiler never finds
    # Boost there. Stage the headers under a non-system prefix instead.
    BOOST_STAGE="$WORK/boost-headers"
    rm -rf "$BOOST_STAGE"
    mkdir -p "$BOOST_STAGE"
    cp -a "$BC/boost" "$BOOST_STAGE/boost"
    note "building libtorrent for Android $ABI"
    ANDROID_API="$ANDROID_API" NODESTONE_ANDROID_ABI="$ABI" NODESTONE_TRIM_LEVEL="$TRIM_LEVEL" \
        bash "$ROOT/scripts/build-libtorrent-android.sh" \
        "$LT_SRC" "$LT_BUILD" "$LT_PREFIX" "$OPENSSL_PREFIX" "$BOOST_STAGE"

    note "staging the complete libtorrent-ns sys prefix"
    bash "$ROOT/scripts/stage-sys-prefix.sh" "$LT_PREFIX" "$SYS_PREFIX" "$BOOST_STAGE" "$OPENSSL_PREFIX" >/dev/null
    export NODESTONE_LIBTORRENT_NS_PREFIX="$SYS_PREFIX"
    export NODESTONE_LIBTORRENT_PREFIX="$LT_PREFIX"
else
    : "${NODESTONE_LIBTORRENT_NS_PREFIX:?required with --skip-native}"
    : "${NODESTONE_LIBTORRENT_PREFIX:?required with --skip-native}"
    : "${OPENSSL_PREFIX:?required with --skip-native}"
    NODESTONE_LIBTORRENT_NS_PREFIX="$(native_path "$NODESTONE_LIBTORRENT_NS_PREFIX")"
    NODESTONE_LIBTORRENT_PREFIX="$(native_path "$NODESTONE_LIBTORRENT_PREFIX")"
    OPENSSL_PREFIX="$(native_path "$OPENSSL_PREFIX")"
    LT_PREFIX="$NODESTONE_LIBTORRENT_PREFIX"
    SYS_PREFIX="$NODESTONE_LIBTORRENT_NS_PREFIX"
    export NODESTONE_LIBTORRENT_NS_PREFIX NODESTONE_LIBTORRENT_PREFIX
    [[ -f "$SYS_PREFIX/include/libtorrent/ns_version.hpp" ]] \
        || die "NODESTONE_LIBTORRENT_NS_PREFIX is not a staged libtorrent-ns prefix"
    [[ -f "$LT_PREFIX/lib/libtorrent-rasterbar.so" ]] \
        || die "NODESTONE_LIBTORRENT_PREFIX has no lib/libtorrent-rasterbar.so"
    [[ -f "$OPENSSL_PREFIX/lib/libssl.a" && -f "$OPENSSL_PREFIX/lib/libcrypto.a" ]] \
        || die "OPENSSL_PREFIX has no static libssl.a/libcrypto.a"
fi

note "building nodestone-capi for $RUST_TARGET"
# Bash cannot export names containing hyphens, so only the underscore form of
# the target is used; cc-rs and openssl-sys look it up first.
export "CC_${TARGET_UNDERSCORE}=$CLANG"
export "CXX_${TARGET_UNDERSCORE}=$CLANGXX"
export "AR_${TARGET_UNDERSCORE}=$AR_BIN"
export "RANLIB_${TARGET_UNDERSCORE}=$RANLIB_BIN"
export "CARGO_TARGET_${TARGET_KEY}_LINKER=$CLANG"
export "CARGO_TARGET_${TARGET_KEY}_AR=$AR_BIN"
export CXXSTDLIB=c++_shared
export OPENSSL_DIR="$OPENSSL_PREFIX"
export OPENSSL_STATIC=1
export NODESTONE_ALLOW_UNVERIFIED_LAYOUT=1
TARGET_RUSTFLAGS_VAR="CARGO_TARGET_${TARGET_KEY}_RUSTFLAGS"
TARGET_RUSTFLAGS="${!TARGET_RUSTFLAGS_VAR:-}"
TARGET_RUSTFLAGS="$TARGET_RUSTFLAGS -L native=$LT_PREFIX/lib -C link-arg=-Wl,--exclude-libs,ALL"
export "$TARGET_RUSTFLAGS_VAR=$TARGET_RUSTFLAGS"

(cd "$ROOT" && cargo build --release --target "$RUST_TARGET" -p nodestone-capi)
NODESTONE_SO="$ROOT/target/$RUST_TARGET/release/libnodestone.so"
[[ -f "$NODESTONE_SO" ]] || die "cargo did not produce $NODESTONE_SO"
# rustc's Android cdylib target omits DT_SONAME; the JNI library and the AAR
# static checks expect the dependency name to be libnodestone.so.
patchelf --set-soname libnodestone.so "$NODESTONE_SO"

note "building the JNI library"
JNI_BUILD="$WORK/jni-build-$ABI"
cmake -S "$ROOT/bindings/java" -B "$JNI_BUILD" -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$NDK_ROOT/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI="$ABI" \
    -DANDROID_PLATFORM="android-${ANDROID_API}" \
    -DANDROID_STL=c++_shared \
    -DCMAKE_BUILD_TYPE=Release \
    -DNODESTONE_LIBRARY="$NODESTONE_SO"
cmake --build "$JNI_BUILD" --target nodestone_jni --parallel
JNI_SO="$JNI_BUILD/libnodestone_jni.so"
[[ -f "$JNI_SO" ]] || die "CMake did not produce $JNI_SO"

JNILIBS="$WORK/jniLibs/$ABI"
rm -rf "$WORK/jniLibs"
mkdir -p "$JNILIBS"
cp -f "$NODESTONE_SO" "$JNILIBS/libnodestone.so"
cp -f "$JNI_SO" "$JNILIBS/libnodestone_jni.so"
cp -f "$LT_PREFIX/lib/libtorrent-rasterbar.so" "$JNILIBS/libtorrent-rasterbar.so"
LIBCXX="$PREBUILT/sysroot/usr/lib/$CLANG_TRIPLE/libc++_shared.so"
[[ -f "$LIBCXX" ]] || die "NDK libc++_shared.so not found at $LIBCXX"
cp -f "$LIBCXX" "$JNILIBS/libc++_shared.so"

if [[ "$JNI_ONLY" == 1 ]]; then
    note "test-only JNI libraries for $ABI are ready at $JNILIBS"
    exit 0
fi

VERSION="${NODESTONE_RELEASE_VERSION:-}"
if [[ -z "$VERSION" ]]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/Cargo.toml" | head -1)"
fi
[[ -n "$VERSION" ]] || die "cannot read the workspace version from Cargo.toml"

note "assembling the AAR (version $VERSION)"
GRADLE_TASKS=(":nodestone:assembleRelease")
if [[ "$WITH_SAMPLE" == 1 ]]; then
    GRADLE_TASKS+=(":sample:assembleDebug" ":sample:assembleRelease")
fi
(cd "$ROOT/bindings/android" && "$GRADLE" --no-daemon \
    -PnodestoneVersion="$VERSION" \
    -PnodestoneJniLibsDir="$WORK/jniLibs" \
    "${GRADLE_TASKS[@]}")

AAR_SRC="$ROOT/bindings/android/nodestone/build/outputs/aar/nodestone-release.aar"
[[ -f "$AAR_SRC" ]] || die "Gradle did not produce $AAR_SRC"
OUT_DIR="$WORK/dist"
mkdir -p "$OUT_DIR"
AAR="$OUT_DIR/nodestone-sdk-android-${VERSION}-${ABI}.aar"
cp -f "$AAR_SRC" "$AAR"
python3 - "$AAR" <<'PY'
import hashlib
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
digest = hashlib.sha256()
with path.open("rb") as handle:
    for chunk in iter(lambda: handle.read(1 << 20), b""):
        digest.update(chunk)
path.with_name(path.name + ".sha256").write_text(
    f"{digest.hexdigest()}  {path.name}\n", encoding="utf-8"
)
PY

note "verifying native libraries and AAR"
python3 "$ROOT/scripts/verify-android.py" \
    --jni-dir "$JNILIBS" --aar "$AAR" --toolbin "$TOOLBIN"

note "done: $AAR"
