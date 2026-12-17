#!/usr/bin/env bash
#
# Build the pinned OpenSSL as static libraries for a macOS slice.
#
# The macOS bundle is self-contained: libcrypto.a and libssl.a are linked into
# libnodestone.dylib, so both are built from the pin in cmake/openssl-ns.lock
# with `no-shared`. The host architecture picks the OpenSSL Configure target
# (darwin64-arm64-cc on the arm64 runner, darwin64-x86_64-cc on the Intel one),
# which is why each slice runs this on its own runner instead of cross-building.
#
# Usage:
#   scripts/fetch-openssl.sh <output-dir>
#
# Produces, in <output-dir>:
#   lib/libcrypto.a, lib/libssl.a   static archives (no .dylib, no .pc needed)
#   include/openssl/*.h             public headers
#   LICENSE.txt                     licence text shipped in the bundle
#   .pin.json                       {version, url, sha256, target, archive bytes}
#
# and prints the same facts as key=value pairs for callers that capture stdout:
#   openssl_version=<n>
#   openssl_root=<abs path>
#   openssl_license=<abs path>
#   openssl_libcrypto_sha256=<hex>
#   openssl_libssl_sha256=<hex>
#
# Environment:
#   GITHUB_ENV  if set, the KEY=VALUE lines are additionally appended to it
#               (OPENSSL_VERSION, OPENSSL_ROOT_DIR, OPENSSL_LICENSE, OPENSSL_PREFIX)
#
# Exit codes: 1 on checksum mismatch, unsupported host, or build failure.

set -euo pipefail

die() { printf 'fetch-openssl: %s\n' "$*" >&2; exit 1; }
note() { printf 'fetch-openssl: %s\n' "$*" >&2; }

[[ $# -eq 1 ]] || die "usage: $0 <output-dir>"
DEST="$1"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCK="$ROOT/cmake/openssl-ns.lock"
[[ -f "$LOCK" ]] || die "lock file not found: $LOCK"

NS_OPENSSL_VERSION=""
NS_OPENSSL_URL=""
NS_OPENSSL_SHA256=""
NS_OPENSSL_DIRNAME=""
# shellcheck disable=SC1090
. "$LOCK"

for v in NS_OPENSSL_VERSION NS_OPENSSL_URL NS_OPENSSL_SHA256 NS_OPENSSL_DIRNAME; do
    [[ -n "${!v}" ]] || die "$v is not set by $LOCK"
done

# Same fallback chain as fetch-sqlite.sh / fetch-zlib.sh: GNU coreutils first,
# shasum on stock macOS, openssl as the last resort. This script runs only on
# macOS, where sha256sum is usually absent.
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        openssl dgst -sha256 "$1" | awk '{print $NF}'
    fi
}

# Host architecture -> OpenSSL Configure target. No cross-build: the slice must
# be compiled by the compiler that will be named in native.json.
case "$(uname -s)-$(uname -m)" in
    Darwin-arm64)  OS_TARGET="darwin64-arm64-cc" ;;
    Darwin-x86_64) OS_TARGET="darwin64-x86_64-cc" ;;
    *) die "unsupported host $(uname -s)/$(uname -m); fetch-openssl.sh builds macOS static archives only" ;;
esac

# X509_STORE_set_default_paths() (HttpClient and libtorrent's HTTPS web seeds)
# reads $OPENSSLDIR/cert.pem. On macOS that system bundle is /etc/ssl/cert.pem;
# fail early instead of publishing a bundle that cannot verify HTTPS.
[[ -f /etc/ssl/cert.pem ]] || die "macOS system CA bundle /etc/ssl/cert.pem not found"

command -v cc >/dev/null 2>&1 || die "no C compiler (cc) on PATH"
command -v make >/dev/null 2>&1 || die "no make on PATH"

mkdir -p "$DEST"
DEST="$(cd "$DEST" && pwd)"

WORK="$DEST/.work"
rm -rf "$WORK"
mkdir -p "$WORK"
# The source tree is several hundred MB; keep it only for the duration of the
# build. On failure the log is left under $DEST/.build.log (see below) so a
# failed CI run still has something to read.
trap 'rm -rf "$WORK"' EXIT

TARBALL="$WORK/openssl.tar.gz"
note "downloading $NS_OPENSSL_URL"
curl -fsSL --retry 5 --retry-delay 2 --retry-all-errors -o "$TARBALL" "$NS_OPENSSL_URL" \
    || die "download failed: $NS_OPENSSL_URL"

ACTUAL="$(sha256_of "$TARBALL")"
[[ "$ACTUAL" == "$NS_OPENSSL_SHA256" ]] \
    || die "checksum mismatch for $NS_OPENSSL_URL: expected $NS_OPENSSL_SHA256, got $ACTUAL"

( cd "$WORK" && tar xzf openssl.tar.gz ) || die "cannot unpack $TARBALL"
SRCDIR="$WORK/$NS_OPENSSL_DIRNAME"
[[ -f "$SRCDIR/Configure" ]] || die "Configure not found in $NS_OPENSSL_DIRNAME"

JOBS="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"
BUILD_LOG="$DEST/.build.log"
rm -f "$BUILD_LOG"

# no-shared: static archives only -- the bundle links them into the dylib.
# no-tests / no-docs: nothing that is not compiled into the bundle.
# install_dev skips apps and man pages; the archives and headers land in the
# prefix-shaped layout scripts/collect-deps.py already knows how to probe.
# --openssldir=/etc/ssl: point OpenSSL's compiled-in default verify path at the
# macOS system trust bundle. Using a directory under $DEST would leave the
# temporary build prefix with no certificates, so every HTTPS request would fail
# certificate verification (the macOS runner has no other CA source here).
note "configuring OpenSSL $NS_OPENSSL_VERSION ($OS_TARGET)"
if ! (
    cd "$SRCDIR"
    ./Configure "$OS_TARGET" no-shared no-tests no-docs \
        --prefix="$DEST" --openssldir=/etc/ssl \
        && make -j"$JOBS" build_libs \
        && make install_dev
) >"$BUILD_LOG" 2>&1; then
    tail -n 60 "$BUILD_LOG" >&2
    die "OpenSSL build failed (full log: $BUILD_LOG)"
fi
rm -f "$BUILD_LOG"

for lib in libcrypto.a libssl.a; do
    [[ -f "$DEST/lib/$lib" ]] || die "$lib was not installed under $DEST/lib"
done
[[ -f "$DEST/include/openssl/opensslv.h" ]] || die "OpenSSL headers were not installed"
[[ -f "$SRCDIR/LICENSE.txt" ]] || die "LICENSE.txt not found in $NS_OPENSSL_DIRNAME"
cp "$SRCDIR/LICENSE.txt" "$DEST/LICENSE.txt"

LIBCRYPTO_SHA="$(sha256_of "$DEST/lib/libcrypto.a")"
LIBSSL_SHA="$(sha256_of "$DEST/lib/libssl.a")"
BYTES="$(stat -c%s "$TARBALL" 2>/dev/null || wc -c < "$TARBALL" | tr -d ' ')"

cat > "$DEST/.pin.json" <<JSON
{
  "openssl_version": "$NS_OPENSSL_VERSION",
  "openssl_url": "$NS_OPENSSL_URL",
  "openssl_archive_sha256": "$NS_OPENSSL_SHA256",
  "openssl_archive_bytes": $BYTES,
  "openssl_dirname": "$NS_OPENSSL_DIRNAME",
  "openssl_target": "$OS_TARGET",
  "openssl_libcrypto_sha256": "$LIBCRYPTO_SHA",
  "openssl_libssl_sha256": "$LIBSSL_SHA"
}
JSON

printf 'openssl_version=%s\n' "$NS_OPENSSL_VERSION"
printf 'openssl_root=%s\n' "$DEST"
printf 'openssl_license=%s\n' "$DEST/LICENSE.txt"
printf 'openssl_libcrypto_sha256=%s\n' "$LIBCRYPTO_SHA"
printf 'openssl_libssl_sha256=%s\n' "$LIBSSL_SHA"

if [[ -n "${GITHUB_ENV:-}" ]]; then
    {
        printf 'OPENSSL_VERSION=%s\n' "$NS_OPENSSL_VERSION"
        printf 'OPENSSL_ROOT_DIR=%s\n' "$DEST"
        printf 'OPENSSL_LICENSE=%s\n' "$DEST/LICENSE.txt"
        # Prefix for collect-deps.py: it reads include/openssl/opensslv.h here
        # rather than whatever openssl@3 brew may have installed.
        printf 'OPENSSL_PREFIX=%s\n' "$DEST"
    } >> "$GITHUB_ENV"
fi
