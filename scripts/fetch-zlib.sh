#!/usr/bin/env bash
#
# Build the pinned zlib from source with the switches the release bundle needs.
#
# Every workflow goes through this script instead of linking whatever libz the
# runner ships, for the same reason scripts/fetch-sqlite.sh exists: there is one
# place where the build input is decided and one place that can fail loudly.
#
# The specific problem this solves: NODESTONE_SELF_CONTAINED links zlib into the
# SDK library, and on ELF a static archive can only go into a shared object if it
# was compiled with -fPIC. Ubuntu's libz.a is not, so the link stops with
#
#     relocation R_X86_64_PC32 against symbol `z_errmsg' can not be used when
#     making a shared object; recompile with -fPIC
#
# compiling from source here is the only way to get a position-independent
# archive on a runner that does not ship one.
#
# Usage:
#   scripts/fetch-zlib.sh <output-dir>
#
# Produces, in <output-dir>:
#   libzns.a          static archive with -fPIC objects
#   include/zlib.h    public headers, laid out as an install prefix would be
#   include/zconf.h   (scripts/collect-deps.py probes <prefix>/include/zlib.h,
#                     so the pin has to look like a prefix to be recorded)
#   .pin.json         {version, url, sha256, cflags, archive_bytes}
#
# and prints the same facts as key=value pairs for callers that capture stdout:
#   zlib_version=<n>
#   zlib_library=<abs path>
#   zlib_include_dir=<abs path>
#   zlib_prefix=<abs path of <output-dir>>
#   zlib_archive_sha256=<hex>
#
# Environment:
#   CC            compiler to use (default: gcc on PATH, else clang)
#   EXTRA_CFLAGS  appended after the lock's NS_ZLIB_CFLAGS. The release workflow
#                 also passes its reproducibility flags through here so that zlib
#                 carries the same -ffile-prefix-map as everything else.
#   GITHUB_ENV    if set, the KEY=VALUE lines are additionally appended to it
#
# Exit codes: 1 on checksum mismatch, missing source file, or compile failure.

set -euo pipefail

die() { printf 'fetch-zlib: %s\n' "$*" >&2; exit 1; }
note() { printf 'fetch-zlib: %s\n' "$*" >&2; }

[[ $# -eq 1 ]] || die "usage: $0 <output-dir>"
DEST="$1"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCK="$ROOT/cmake/zlib-ns.lock"
[[ -f "$LOCK" ]] || die "lock file not found: $LOCK"

# The lock is shell assignments; clear the variables first so a lock that stops
# defining one of them cannot silently inherit a value from the environment.
NS_ZLIB_VERSION=""
NS_ZLIB_URL=""
NS_ZLIB_SHA256=""
NS_ZLIB_DIRNAME=""
NS_ZLIB_CFLAGS=""
# shellcheck disable=SC1090
. "$LOCK"

for v in NS_ZLIB_VERSION NS_ZLIB_URL NS_ZLIB_SHA256 NS_ZLIB_DIRNAME NS_ZLIB_CFLAGS; do
    [[ -n "${!v}" ]] || die "$v is not set by $LOCK"
done

if [[ -z "${CC:-}" ]]; then
    if command -v gcc >/dev/null 2>&1; then
        CC=gcc
    else
        # CLANGARM64 (Windows arm64) ships clang without a gcc.
        CC=clang
    fi
fi
command -v "$CC" >/dev/null 2>&1 || die "no C compiler: $CC"
AR="${AR:-ar}"
command -v "$AR" >/dev/null 2>&1 || die "no archiver: $AR"

# sha256sum is GNU coreutils; macOS only ships shasum (Perl). Prefer the former
# so existing Linux/Windows builds keep the same tool, fall back to the latter.
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        openssl dgst -sha256 "$1" | awk '{print $NF}'
    fi
}

mkdir -p "$DEST"
DEST="$(cd "$DEST" && pwd)"

WORK="$DEST/.work"
rm -rf "$WORK"
mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT

TARBALL="$WORK/zlib.tar.gz"
note "downloading $NS_ZLIB_URL"
# --retry: the release host occasionally answers 503 to a burst of CI runners.
curl -fsSL --retry 5 --retry-delay 2 --retry-all-errors -o "$TARBALL" "$NS_ZLIB_URL" \
    || die "download failed: $NS_ZLIB_URL"

ACTUAL="$(sha256_of "$TARBALL")"
[[ "$ACTUAL" == "$NS_ZLIB_SHA256" ]] \
    || die "checksum mismatch for $NS_ZLIB_URL: expected $NS_ZLIB_SHA256, got $ACTUAL"

( cd "$WORK" && tar xzf zlib.tar.gz ) || die "cannot unpack $TARBALL"
SRCDIR="$WORK/$NS_ZLIB_DIRNAME"
[[ -f "$SRCDIR/zlib.h" ]] || die "zlib.h not found in $NS_ZLIB_DIRNAME"
[[ -f "$SRCDIR/zconf.h" ]] || die "zconf.h not found in $NS_ZLIB_DIRNAME"

# The zlib version is only in the header, and the human form ("1.4") is what the
# SBOM and native.json have to say -- not whatever the URL happens to spell.
ZLIB_HUMAN_VERSION="$(
    sed -n 's/^#define ZLIB_VERSION  *"\([^"]*\)".*/\1/p' "$SRCDIR/zlib.h" | head -n 1
)"
[[ -n "$ZLIB_HUMAN_VERSION" ]] \
    || die "cannot read ZLIB_VERSION from $NS_ZLIB_DIRNAME/zlib.h"
[[ "$ZLIB_HUMAN_VERSION" == "$NS_ZLIB_VERSION" ]] \
    || die "lock says zlib $NS_ZLIB_VERSION but the header says $ZLIB_HUMAN_VERSION"

# Every translation unit the archive needs. The gz* family is the stdio wrapper
# around the deflate stream; the SDK calls none of it, but it is what
# libtorrent/OpenSSL may reference when they are linked against this same build,
# and leaving those objects out turns a link error into a build-order puzzle.
# -ffunction-sections plus --gc-sections in the final link drops them anyway.
SOURCES="adler32.c compress.c crc32.c deflate.c gzclose.c gzlib.c gzread.c
         gzwrite.c infback.c inffast.c inflate.c inftrees.c trees.c uncompr.c
         zutil.c"

EXTRA_CFLAGS="${EXTRA_CFLAGS:-}"
# -Wall -Wextra is not cosmetic here: the pin is a source build whose switches we
# choose, so a missing define shows up as an implicit-declaration warning (the
# gz* objects would silently truncate off_t to int). The build is warning-free
# today, so any new warning means the pin or the flags have to be looked at; the
# grep below turns that into a failure instead of scrollback nobody reads.
CFLAGS_ALL="$NS_ZLIB_CFLAGS -fPIC -Wall -Wextra $EXTRA_CFLAGS"
note "compiling zlib $ZLIB_HUMAN_VERSION with: $CFLAGS_ALL"
note "extra cflags: ${EXTRA_CFLAGS:-<none>}"

# -fPIC is unconditional here, not caller-supplied: the only reason this script
# exists is that a non-PIC archive cannot be linked into the shared library the
# release publishes, and a caller who forgets to pass it would get exactly the
# failure this replaces. It is harmless on Windows (GCC ignores it there).
rm -f "$DEST/libzns.a"
# The log lives in DEST, not WORK: the EXIT trap deletes WORK, and the one time
# anyone wants this file is after a failure.
BUILD_LOG="$DEST/.build.log"
# shellcheck disable=SC2086  # the switch list is deliberately word-split
if ! ( cd "$SRCDIR" && "$CC" -c $SOURCES $CFLAGS_ALL ) >"$BUILD_LOG" 2>&1; then
    sed -n '1,40p' "$BUILD_LOG" >&2
    die "zlib failed to compile (full log: $BUILD_LOG)"
fi
if [[ -s "$BUILD_LOG" ]]; then
    sed -n '1,40p' "$BUILD_LOG" >&2
    die "zlib compiled with warnings; the pin is expected to be warning-free (full log: $BUILD_LOG)"
fi
rm -f "$BUILD_LOG"

# An archive member list, not `ar rcs *.o`: a glob would pick up anything else
# that happens to produce an object file and silently change the input.
OBJECTS="adler32.o compress.o crc32.o deflate.o gzclose.o gzlib.o gzread.o
         gzwrite.o infback.o inffast.o inflate.o inftrees.o trees.o uncompr.o
         zutil.o"
# shellcheck disable=SC2086
( cd "$SRCDIR" && "$AR" rcs "$DEST/libzns.a" $OBJECTS ) || die "ar failed"

# Headers go under include/, not next to the archive, so the output directory is
# shaped like an install prefix. That is not cosmetic: scripts/collect-deps.py
# records a component by probing <prefix>/include/zlib.h, and a pin whose header
# it cannot find would leave the SBOM reporting the runner's zlib instead of the
# one that was actually linked.
mkdir -p "$DEST/include"
cp "$SRCDIR/zlib.h" "$SRCDIR/zconf.h" "$DEST/include/"

BYTES="$(stat -c%s "$TARBALL" 2>/dev/null || wc -c < "$TARBALL")"
cat > "$DEST/.pin.json" <<JSON
{
  "zlib_version": "$ZLIB_HUMAN_VERSION",
  "zlib_url": "$NS_ZLIB_URL",
  "zlib_archive_sha256": "$NS_ZLIB_SHA256",
  "zlib_archive_bytes": $BYTES,
  "zlib_dirname": "$NS_ZLIB_DIRNAME",
  "zlib_cflags": "$CFLAGS_ALL"
}
JSON

printf 'zlib_version=%s\n' "$ZLIB_HUMAN_VERSION"
printf 'zlib_library=%s\n' "$DEST/libzns.a"
printf 'zlib_include_dir=%s\n' "$DEST/include"
printf 'zlib_prefix=%s\n' "$DEST"
printf 'zlib_archive_sha256=%s\n' "$NS_ZLIB_SHA256"

if [[ -n "${GITHUB_ENV:-}" ]]; then
    {
        printf 'ZLIB_VERSION=%s\n' "$ZLIB_HUMAN_VERSION"
        printf 'ZLIB_LIBRARY=%s\n' "$DEST/libzns.a"
        printf 'ZLIB_INCLUDE_DIR=%s\n' "$DEST/include"
        # The pin prefix goes on the metadata step's --prefix list so that
        # collect-deps.py reads the pinned zlib.h rather than the runner's.
        printf 'ZLIB_PREFIX=%s\n' "$DEST"
    } >> "$GITHUB_ENV"
fi
