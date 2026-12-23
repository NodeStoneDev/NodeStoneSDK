#!/usr/bin/env bash
#
# Build the minimal static OpenSSL linked into the Windows x64 libtorrent.
#
# Usage:
#   scripts/build-openssl-minimal.sh <source-dir> <build-dir> <install-prefix>
#
# The script is intended for an MSYS2 UCRT64 shell: it configures OpenSSL for
# the `mingw64` target with the GCC toolchain on PATH. It installs headers and
# static archives only (no shared libraries and no apps/tests/docs), so the
# resulting prefix can be passed as NODESTONE_OPENSSL_PREFIX when building the
# SDK with NODESTONE_OPENSSL_STATIC=1.
#
# Environment:
#   PERL   Perl interpreter used by OpenSSL's Configure/Makefile (default: perl)
#   MAKE   make program (default: make)
#   JOBS   parallel build jobs (default: nproc)
#
# The option set removes modules the SDK does not use (QUIC/DTLS, engines,
# legacy algorithms, PKI-only helpers, etc.) while retaining TLS 1.2/1.3,
# X.509 verification and the common cipher/hash families. See
# docs/openssl-minimal.md for the supported-scope notes.

set -euo pipefail

die() { printf 'build-openssl-minimal: %s\n' "$*" >&2; exit 1; }
note() { printf 'build-openssl-minimal: %s\n' "$*" >&2; }

[[ $# -eq 3 ]] || die "usage: $0 <source-dir> <build-dir> <install-prefix>"

# OpenSSL's generated Makefiles and MSYS2 compilers are happiest with
# Windows-style forward-slash paths; accept either POSIX or drive-letter paths
# from callers and normalize them.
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

[[ -f "$SRC/Configure" ]] || die "OpenSSL Configure not found under $SRC"

PERL="${PERL:-perl}"
MAKE="${MAKE:-make}"
JOBS="${JOBS:-$(nproc)}"

command -v "$PERL" >/dev/null 2>&1 || die "Perl interpreter not found: $PERL"
command -v "$MAKE" >/dev/null 2>&1 || die "make not found: $MAKE"

prefix_arg="$PREFIX"

mkdir -p "$BUILD"
cd "$BUILD"

note "configuring OpenSSL for mingw64 with prefix $prefix_arg"
export CFLAGS="-Os -ffunction-sections -fdata-sections -fno-ident"
"$PERL" "$SRC/Configure" mingw64 \
    no-shared no-apps no-tests no-docs no-demos no-module no-legacy \
    no-engine no-dso no-comp no-cmp no-cms no-ct no-ocsp no-srp no-psk no-ts \
    no-http no-quic no-dtls no-ssl3 no-tls1 no-tls1_1 no-ssl-trace no-trace \
    no-nextprotoneg no-sctp no-tfo no-afalgeng no-capieng no-padlockeng \
    no-devcryptoeng no-idea no-rc2 no-rc4 no-rc5 no-bf no-cast no-seed \
    no-md2 no-md4 no-mdc2 no-rmd160 no-whirlpool no-des no-sm2 no-sm3 no-sm4 \
    no-aria no-camellia no-ocb no-siv no-ec2m no-argon2 no-scrypt no-rfc3779 \
    no-filenames no-autoerrinit \
    --prefix="$prefix_arg" --libdir=lib --openssldir="$prefix_arg/ssl"

note "building OpenSSL libraries"
# Build and install only the libraries and headers. In particular, avoid the
# default `build_sw`/`install_sw` targets, which create convenience symlinks
# (util/opensslwrap.sh, apps/openssl.cnf) that require symlink privileges on
# Windows and are not needed by the static prefix.
"$MAKE" -j"$JOBS" build_libs PERL="$PERL"

note "installing OpenSSL (headers and static archives only)"
"$MAKE" install_dev PERL="$PERL"

[[ -f "$PREFIX/lib/libssl.a" && -f "$PREFIX/lib/libcrypto.a" ]] \
    || die "static OpenSSL archives were not installed under $PREFIX/lib"

note "done: $PREFIX/lib/libssl.a and libcrypto.a"
