#!/usr/bin/env bash
#
# Build the pinned SQLite amalgamation with the extension modules this SDK does
# not use switched off.
#
# Every workflow goes through this script instead of linking whatever libsqlite3
# the distro ships, so there is one place where the SQLite build input is
# decided and one place that can fail loudly. The pin lives in
# cmake/sqlite-ns.lock; the archive checksum is verified before compiling.
#
# Usage:
#   scripts/fetch-sqlite.sh <output-dir>
#
# Produces, in <output-dir>:
#   libsqlite3ns.a        static archive with the trimmed object
#   sqlite3.h             header (the write API is unchanged by the trimming)
#   .pin.json             {version, url, sha256, cflags, archive_bytes}
#
# and prints the same facts as key=value pairs for callers that capture stdout:
#   sqlite_version=<n>
#   sqlite_library=<abs path>
#   sqlite_include_dir=<abs path>
#   sqlite_archive_sha256=<hex>
#
# Environment:
#   CC          compiler to use (default: gcc on PATH, else clang)
#   EXTRA_CFLAGS  appended after the lock's NS_SQLITE_CFLAGS. This is where
#               -fPIC goes on ELF platforms, where the archive is linked into a
#               shared library; it cannot live in the lock because the same lock
#               is shared with Windows, which has no such flag.
#   GITHUB_ENV  if set, the KEY=VALUE lines are additionally appended to it
#
# Exit codes: 1 on checksum mismatch, missing archive member, or compile failure.

set -euo pipefail

die() { printf 'fetch-sqlite: %s\n' "$*" >&2; exit 1; }
note() { printf 'fetch-sqlite: %s\n' "$*" >&2; }

[[ $# -eq 1 ]] || die "usage: $0 <output-dir>"
DEST="$1"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCK="$ROOT/cmake/sqlite-ns.lock"
[[ -f "$LOCK" ]] || die "lock file not found: $LOCK"

# The lock is shell assignments; clear the variables first so a lock that stops
# defining one of them cannot silently inherit a value from the environment.
NS_SQLITE_VERSION=""
NS_SQLITE_URL=""
NS_SQLITE_SHA256=""
NS_SQLITE_DIRNAME=""
NS_SQLITE_CFLAGS=""
# shellcheck disable=SC1090
. "$LOCK"

for v in NS_SQLITE_VERSION NS_SQLITE_URL NS_SQLITE_SHA256 NS_SQLITE_DIRNAME NS_SQLITE_CFLAGS; do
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

ZIP="$WORK/sqlite.zip"
note "downloading $NS_SQLITE_URL"
# --retry: the release host occasionally answers 503 to a burst of CI runners.
curl -fsSL --retry 5 --retry-delay 2 --retry-all-errors -o "$ZIP" "$NS_SQLITE_URL" \
    || die "download failed: $NS_SQLITE_URL"

ACTUAL="$(sha256_of "$ZIP")"
[[ "$ACTUAL" == "$NS_SQLITE_SHA256" ]] \
    || die "checksum mismatch for $NS_SQLITE_URL: expected $NS_SQLITE_SHA256, got $ACTUAL"

( cd "$WORK" && unzip -q sqlite.zip ) || die "cannot unpack $ZIP"
SRCDIR="$WORK/$NS_SQLITE_DIRNAME"
[[ -f "$SRCDIR/sqlite3.c" ]] || die "sqlite3.c not found in $NS_SQLITE_DIRNAME"
[[ -f "$SRCDIR/sqlite3.h" ]] || die "sqlite3.h not found in $NS_SQLITE_DIRNAME"

# The pin names the release by its amalgamation number ("3510100"), which is an
# encoding of the version rather than the version: 3.51.1, not 3510100. Anything
# user-facing -- the SBOM, the notices, native.json -- has to say 3.51.1, so read
# it from the header we are about to compile instead of decoding the pin.
SQLITE_HUMAN_VERSION="$(
    sed -n 's/^#define SQLITE_VERSION  *"\([^"]*\)".*/\1/p' "$SRCDIR/sqlite3.h" | head -n 1
)"
[[ -n "$SQLITE_HUMAN_VERSION" ]] \
    || die "cannot read SQLITE_VERSION from $NS_SQLITE_DIRNAME/sqlite3.h"

note "compiling sqlite3.c with: $NS_SQLITE_CFLAGS"
EXTRA_CFLAGS="${EXTRA_CFLAGS:-}"
CFLAGS_ALL="$NS_SQLITE_CFLAGS $EXTRA_CFLAGS"
note "extra cflags: ${EXTRA_CFLAGS:-<none>}"
# shellcheck disable=SC2086  # the switch list is deliberately word-split
( cd "$SRCDIR" && "$CC" -c sqlite3.c -o sqlite3-ns.o $CFLAGS_ALL ) \
    || die "sqlite3.c failed to compile"

# A single-member archive: the amalgamation is one translation unit, so there is
# nothing to split. ar is used rather than `ld -r` to keep the archive format the
# platform's linker expects.
rm -f "$DEST/libsqlite3ns.a"
# CLANGARM64 (Windows arm64) may ship llvm-ar without a plain `ar`; accept
# either, preferring `ar` (and $AR when the caller set it) so existing builds
# are unchanged.
if [[ -n "${AR:-}" ]]; then
    command -v "$AR" >/dev/null 2>&1 || die "no archiver: $AR"
elif command -v ar >/dev/null 2>&1; then
    AR=ar
elif command -v llvm-ar >/dev/null 2>&1; then
    AR=llvm-ar
else
    die "no archiver: ar"
fi
"$AR" rcs "$DEST/libsqlite3ns.a" "$SRCDIR/sqlite3-ns.o" || die "ar failed"
cp "$SRCDIR/sqlite3.h" "$DEST/sqlite3.h"

BYTES="$(stat -c%s "$ZIP" 2>/dev/null || wc -c < "$ZIP")"
cat > "$DEST/.pin.json" <<JSON
{
  "sqlite_version": "$SQLITE_HUMAN_VERSION",
  "sqlite_amalgamation": "$NS_SQLITE_VERSION",
  "sqlite_url": "$NS_SQLITE_URL",
  "sqlite_archive_sha256": "$NS_SQLITE_SHA256",
  "sqlite_archive_bytes": $BYTES,
  "sqlite_dirname": "$NS_SQLITE_DIRNAME",
  "sqlite_cflags": "$CFLAGS_ALL"
}
JSON

printf 'sqlite_version=%s\n' "$SQLITE_HUMAN_VERSION"
printf 'sqlite_library=%s\n' "$DEST/libsqlite3ns.a"
printf 'sqlite_include_dir=%s\n' "$DEST"
printf 'sqlite_archive_sha256=%s\n' "$NS_SQLITE_SHA256"

if [[ -n "${GITHUB_ENV:-}" ]]; then
    {
        printf 'SQLITE_VERSION=%s\n' "$SQLITE_HUMAN_VERSION"
        printf 'SQLITE_LIBRARY=%s\n' "$DEST/libsqlite3ns.a"
        printf 'SQLITE_INCLUDE_DIR=%s\n' "$DEST"
    } >> "$GITHUB_ENV"
fi
