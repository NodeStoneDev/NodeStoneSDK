#!/usr/bin/env bash
#
# Build the minimal static OpenSSL used by libtorrent and by the Rust
# openssl-sys dependency for Android. arm64-v8a is the shipped ABI; x86_64 is
# built only for the emulator instrumentation tests.
#
# Usage:
#   scripts/build-openssl-android.sh <source-dir> <build-dir> <install-prefix>
#
# Environment:
#   ANDROID_NDK_ROOT  required; NDK r28c or newer
#   ANDROID_API       optional API level (default 26)
#   NODESTONE_ANDROID_ABI  arm64-v8a (default) or x86_64 (tests only)
#   PERL              Perl interpreter used by OpenSSL's Configure (default: perl)
#   MAKE              make program (default: make)
#   JOBS              parallel build jobs (default: nproc)
#
# The option set is the same minimal configuration used by the Windows x64
# static OpenSSL (scripts/build-openssl-minimal.sh): TLS 1.2/1.3, X.509
# verification and the common cipher/hash families stay enabled, while QUIC,
# DTLS, engines, legacy algorithms and PKI-only helpers are removed. Only
# headers and libssl.a/libcrypto.a are installed.

set -euo pipefail

die() { printf 'build-openssl-android: %s\n' "$*" >&2; exit 1; }
note() { printf 'build-openssl-android: %s\n' "$*" >&2; }

[[ $# -eq 3 ]] || die "usage: $0 <source-dir> <build-dir> <install-prefix>"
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

SRC="$(native_path "$1")"
BUILD="$(native_path "$2")"
PREFIX="$(native_path "$3")"
ANDROID_API="${ANDROID_API:-26}"
NDK="$(native_path "$ANDROID_NDK_ROOT")"
ABI="${NODESTONE_ANDROID_ABI:-arm64-v8a}"
case "$ABI" in
    arm64-v8a)
        OPENSSL_TARGET="android-arm64"
        CLANG_TRIPLE="aarch64-linux-android"
        ;;
    x86_64)
        OPENSSL_TARGET="android-x86_64"
        CLANG_TRIPLE="x86_64-linux-android"
        ;;
    *)
        die "unsupported NODESTONE_ANDROID_ABI=$ABI (expected arm64-v8a or x86_64)"
        ;;
esac

[[ -f "$SRC/Configure" ]] || die "OpenSSL Configure not found under $SRC"
[[ -d "$NDK" ]] || die "ANDROID_NDK_ROOT does not exist: $NDK"

PREBUILT="$(find "$NDK/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | head -1)"
[[ -n "$PREBUILT" && -x "$PREBUILT/bin/clang" ]] \
    || die "NDK clang not found under $NDK/toolchains/llvm/prebuilt"
[[ -x "$PREBUILT/bin/${CLANG_TRIPLE}${ANDROID_API}-clang" ]] \
    || die "NDK API ${ANDROID_API} clang is not available in $PREBUILT/bin"

PERL="${PERL:-perl}"
MAKE="${MAKE:-make}"
JOBS="${JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)}"
command -v "$PERL" >/dev/null 2>&1 || die "Perl interpreter not found: $PERL"
command -v "$MAKE" >/dev/null 2>&1 || die "make not found: $MAKE"

mkdir -p "$BUILD"
cd "$BUILD"

# OpenSSL's android-* targets locate the NDK through ANDROID_NDK_ROOT and
# select the <triple><api>-clang wrapper found on PATH. The
# explicit -D__ANDROID_API__ keeps that API level from falling back to the
# newest platform in the NDK.
export ANDROID_NDK_ROOT="$NDK"
export PATH="$PREBUILT/bin:$PATH"
export CFLAGS="-Os -fPIC -ffunction-sections -fdata-sections -fno-ident"

note "configuring OpenSSL $OPENSSL_TARGET for $ABI (API $ANDROID_API) with prefix $PREFIX"
"$PERL" "$SRC/Configure" "$OPENSSL_TARGET" \
    -D__ANDROID_API__="$ANDROID_API" \
    no-shared no-apps no-tests no-docs no-demos no-module no-legacy \
    no-engine no-dso no-comp no-cmp no-cms no-ct no-ocsp no-srp no-psk no-ts \
    no-http no-quic no-dtls no-ssl3 no-tls1 no-tls1_1 no-ssl-trace no-trace \
    no-nextprotoneg no-sctp no-tfo no-afalgeng no-capieng no-padlockeng \
    no-devcryptoeng no-idea no-rc2 no-rc4 no-rc5 no-bf no-cast no-seed \
    no-md2 no-md4 no-mdc2 no-rmd160 no-whirlpool no-des no-sm2 no-sm3 no-sm4 \
    no-aria no-camellia no-ocb no-siv no-ec2m no-argon2 no-scrypt no-rfc3779 \
    no-filenames no-autoerrinit \
    --prefix="$PREFIX" --libdir=lib --openssldir="$PREFIX/ssl"

note "building OpenSSL libraries"
"$MAKE" -j"$JOBS" build_libs PERL="$PERL"

note "installing OpenSSL headers and static archives"
"$MAKE" install_dev PERL="$PERL"

[[ -f "$PREFIX/lib/libssl.a" && -f "$PREFIX/lib/libcrypto.a" ]] \
    || die "static OpenSSL archives were not installed under $PREFIX/lib"

note "done: $PREFIX/lib/libssl.a and libcrypto.a"
