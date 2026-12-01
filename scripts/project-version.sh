#!/usr/bin/env bash
#
# Print the SDK version the compiler was actually given.
#
# The published native.json and the bundle's VERSION file used to fall back to a
# hardcoded literal when the release ref was not a native-v* tag. That is the
# same defect as the old hardcoded libtorrent version, just pointing the other
# way: CMakeLists.txt configures the shared library with one number and the
# metadata would advertise another. A bundle whose DLL says 0.2.0 and whose
# native.json says 0.1.0 is worse than one that fails to build, because nothing
# downstream can tell which half to believe.
#
# There is therefore no default. If the version cannot be established, this exits
# non-zero and the job stops.
#
# Usage:
#   scripts/project-version.sh [<cmake-build-dir>]
#
# With a configured build directory the answer comes from that directory's cache
# (CMAKE_PROJECT_VERSION), which is exactly what the build used -- including the
# case where CMakeLists.txt computes the version rather than spelling it out.
# Without one, project(... VERSION x.y.z) is parsed out of CMakeLists.txt, which
# only works for the literal spelling; that is a convenience for local use, not
# what CI relies on.

set -euo pipefail

die() { printf 'project-version: %s\n' "$*" >&2; exit 1; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${1:-}"

if [[ -n "$BUILD_DIR" ]]; then
    CACHE="$BUILD_DIR/CMakeCache.txt"
    if [[ -f "$CACHE" ]]; then
        # CMAKE_PROJECT_VERSION is written once at configure time from the
        # project() call, so it cannot disagree with the compiled library.
        VERSION="$(awk -F= '
            /^CMAKE_PROJECT_VERSION(:[A-Z]+)?=/ { print $2; exit }
        ' "$CACHE")"
        if [[ -n "$VERSION" ]]; then
            printf '%s\n' "$VERSION"
            exit 0
        fi
        die "$CACHE has no CMAKE_PROJECT_VERSION; was the project() call removed?"
    fi
    die "no CMakeCache.txt in $BUILD_DIR; configure the project first"
fi

# Fallback for local use: the literal spelling only. Tolerates the version token
# being on the line after project( as well as on the same line, which is how this
# repository writes it.
VERSION="$(awk '
    /^[[:space:]]*project[[:space:]]*\(/ { inproj = 1 }
    inproj {
        line = $0
        if (match(line, /VERSION[[:space:]]+[0-9]+\.[0-9]+(\.[0-9]+)?/)) {
            tok = substr(line, RSTART, RLENGTH)
            sub(/^VERSION[[:space:]]+/, "", tok)
            print tok
            exit
        }
        if (line ~ /\)/) inproj = 0
    }
' "$ROOT/CMakeLists.txt")"

[[ -n "$VERSION" ]] \
    || die "cannot determine the project version from $ROOT/CMakeLists.txt; \
pass a configured build directory instead of guessing"

printf '%s\n' "$VERSION"
