#!/usr/bin/env bash
# Extract a packaged native SDK archive into a clean temporary directory and
# run the plain-C ABI smoke test against the extracted header and library.
#
# Usage:
#   scripts/smoke-package.sh <archive>
#
# The archive is the output of `scripts/package-050.sh native` (Linux/macOS
# .tar.gz, Windows .zip). Nothing from the build tree is used except
# c/tests/smoke.c and scripts/check-exports.sh; the header, library and runtime
# dependencies come from the extracted package.
#
# Environment:
#   CC      override the C compiler used to build the smoke test
#   PYTHON  python executable used for .zip extraction when unzip is absent
#
# Exit codes: 0 on success, 1 on failure, 2 on usage error.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"

die() {
    printf 'smoke-package: %s\n' "$*" >&2
    exit 1
}

if [ $# -ne 1 ] || [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    echo "usage: $0 <native-sdk-archive>" >&2
    exit 2
fi

archive="$1"
[ -f "$archive" ] || die "archive not found: $archive"
archive="$(cd "$(dirname "$archive")" && pwd)/$(basename "$archive")"
case "$(basename "$archive")" in
    *.tar.gz|*.tgz|*.zip) ;;
    *) die "unsupported archive type: $archive (expected .tar.gz or .zip)" ;;
esac

work="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-package-smoke.XXXXXX")"
trap 'rm -rf "$work" 2>/dev/null || true' EXIT

case "$archive" in
    *.zip)
        if command -v unzip >/dev/null 2>&1; then
            unzip -q "$archive" -d "$work"
        elif [ -n "${PYTHON:-}" ] && command -v "$PYTHON" >/dev/null 2>&1; then
            "$PYTHON" -m zipfile -e "$archive" "$work"
        elif command -v python3 >/dev/null 2>&1; then
            python3 -m zipfile -e "$archive" "$work"
        elif command -v python >/dev/null 2>&1; then
            python -m zipfile -e "$archive" "$work"
        else
            die "unzip (or python 3) is required to extract $archive"
        fi
        ;;
    *)
        tar -xzf "$archive" -C "$work"
        ;;
esac

header="$(find "$work" -type f -path '*/include/nodestone/nodestone.h' | LC_ALL=C sort | head -n 1)"
[ -n "$header" ] || die "archive has no include/nodestone/nodestone.h: $archive"
stage="${header%/include/nodestone/nodestone.h}"
[ -d "$stage" ] || die "cannot locate package root from header: $header"

cp "$root/c/tests/smoke.c" "$work/smoke.c"
mkdir -p "$stage/smoke-root"

cc="${CC:-}"
if [ -z "$cc" ]; then
    for cand in cc gcc clang; do
        if command -v "$cand" >/dev/null 2>&1; then
            cc="$cand"
            break
        fi
    done
fi
[ -n "$cc" ] || die "no C compiler found (set CC)"

if [ -f "$stage/bin/nodestone.dll" ]; then
    platform=windows
    [ -f "$stage/lib/libnodestone.dll.a" ] || die "missing lib/libnodestone.dll.a in package"
    ( cd "$stage" &&
        "$cc" -std=c11 -Wall -Wextra -Werror "$work/smoke.c" -Iinclude \
            -Llib -lnodestone -o c-smoke.exe &&
        export PATH="$PWD/bin:${MINGW_PREFIX:-/ucrt64}/bin:$PATH" &&
        bash "$root/scripts/check-exports.sh" "$PWD/bin/nodestone.dll" "$PWD/include/nodestone/nodestone.h" &&
        ./c-smoke.exe smoke-root )
elif [ -f "$stage/lib/libnodestone.so.0" ]; then
    platform=linux
    ( cd "$stage" &&
        "$cc" -std=c11 -Wall -Wextra -Werror "$work/smoke.c" -Iinclude \
            -Llib -lnodestone -Wl,-rpath,"$PWD/lib" -o c-smoke &&
        export LD_LIBRARY_PATH="$PWD/lib:${LD_LIBRARY_PATH:-}" &&
        bash "$root/scripts/check-exports.sh" "$PWD/lib/libnodestone.so.0" "$PWD/include/nodestone/nodestone.h" &&
        ./c-smoke smoke-root )
elif [ -f "$stage/lib/libnodestone.0.dylib" ] || [ -f "$stage/lib/libnodestone.dylib" ]; then
    platform=macos
    if [ -f "$stage/lib/libnodestone.0.dylib" ]; then
        lib_path="lib/libnodestone.0.dylib"
    else
        lib_path="lib/libnodestone.dylib"
    fi
    ( cd "$stage" &&
        "$cc" -std=c11 -Wall -Wextra -Werror "$work/smoke.c" -Iinclude \
            -Llib -lnodestone -Wl,-rpath,"$PWD/lib" -o c-smoke &&
        export DYLD_LIBRARY_PATH="$PWD/lib:${DYLD_LIBRARY_PATH:-}" &&
        bash "$root/scripts/check-exports.sh" "$PWD/$lib_path" "$PWD/include/nodestone/nodestone.h" &&
        ./c-smoke smoke-root )
else
    die "archive has no recognizable nodestone library under $stage/lib"
fi

echo "smoke-package: OK ($platform clean-directory smoke passed for $(basename "$archive"))"
