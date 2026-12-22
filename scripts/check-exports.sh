#!/usr/bin/env bash
# Check that a built nodestone C ABI shared library exports exactly the
# functions declared in include/nodestone/nodestone.h.
#
# Usage:
#   scripts/check-exports.sh <library> [header]
#   scripts/check-exports.sh --list [header]
#
# Supported build artifacts:
#   Linux    nm -D --defined-only         (e.g. target/debug/libnodestone.so)
#   macOS    nm -gU                       (e.g. target/debug/libnodestone.dylib)
#   Windows  objdump -p export table      (e.g. target/debug/nodestone.dll);
#            falls back to llvm-nm/nm when objdump is unavailable.
#
# Environment:
#   NM        override the nm binary
#   OBJDUMP   override the objdump binary used for Windows PE exports
#   LLVM_NM   override the llvm-nm fallback binary on Windows
#
# Exit codes: 0 when the export set matches the header, 1 on mismatch or tool
# failure, 2 on usage error.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"
default_header="$root/include/nodestone/nodestone.h"

die() {
    printf 'check-exports: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Usage: scripts/check-exports.sh <library> [header]
       scripts/check-exports.sh --list [header]

Compare the exported C ABI function symbols of <library> with the function
prototypes declared in include/nodestone/nodestone.h. --list prints the
expected symbols parsed from the header without inspecting a library.
EOF
}

header_symbols() {
    local header="$1"
    [ -f "$header" ] || die "header not found: $header"
    awk '
        function emit(decl,    p, pre, n, parts, name) {
            if (decl ~ /^[[:space:]]*$/) return
            if (decl ~ /(^|[^A-Za-z_])typedef([^A-Za-z_]|$)/) return
            p = index(decl, "(")
            if (p == 0) return
            pre = substr(decl, 1, p - 1)
            gsub(/[[:space:]]+/, " ", pre)
            sub(/^ /, "", pre)
            sub(/ $/, "", pre)
            n = split(pre, parts, " ")
            name = parts[n]
            gsub(/[^A-Za-z0-9_]/, "", name)
            if (name ~ /^[A-Za-z_][A-Za-z0-9_]*$/ && name != "extern") print name
        }
        BEGIN { in_comment = 0; inside = 0; decl = "" }
        {
            line = $0
            gsub(/\r/, "", line)
            out = ""
            while (line != "") {
                if (in_comment) {
                    p = index(line, "*/")
                    if (p == 0) { line = ""; break }
                    line = substr(line, p + 2)
                    in_comment = 0
                } else {
                    p = index(line, "/*")
                    q = index(line, "//")
                    if (q > 0 && (p == 0 || q < p)) {
                        out = out substr(line, 1, q - 1)
                        line = ""
                        break
                    }
                    if (p > 0) {
                        out = out substr(line, 1, p - 1)
                        line = substr(line, p + 2)
                        in_comment = 1
                    } else {
                        out = out line
                        line = ""
                    }
                }
            }
            if (out ~ /^[[:space:]]*#/) next
            if (out ~ /^[[:space:]]*$/) next

            if (!inside) {
                if (out ~ /extern[[:space:]]*"C"[[:space:]]*\{/) {
                    inside = 1
                    sub(/^.*extern[[:space:]]*"C"[[:space:]]*\{/, "", out)
                    if (out ~ /^[[:space:]]*$/) next
                } else {
                    next
                }
            }
            if (inside && out ~ /^[[:space:]]*}[[:space:]]*$/) {
                inside = 0
                next
            }
            decl = decl " " out
            while ((p = index(decl, ";")) > 0) {
                emit(substr(decl, 1, p - 1))
                decl = substr(decl, p + 1)
            }
        }
        END {
            if (decl !~ /^[[:space:]]*$/) emit(decl)
        }
    ' "$header" | tr -d '\r' | LC_ALL=C sort -u
}

kind_of() {
    local lib="$1"
    case "$(basename "$lib")" in
        *.dll|*.dll.a) printf 'windows\n' ;;
        *.dylib|*.dylib.*) printf 'macos\n' ;;
        *.so|*.so.*) printf 'linux\n' ;;
        *)
            case "$(uname -s)" in
                MINGW*|MSYS*|CYGWIN*) printf 'windows\n' ;;
                Darwin*) printf 'macos\n' ;;
                *) printf 'linux\n' ;;
            esac
            ;;
    esac
}

list_exports_linux() {
    local lib="$1" tool="${NM:-}"
    if [ -z "$tool" ]; then
        tool="$(command -v nm || true)"
    fi
    [ -n "$tool" ] || die "nm was not found (set NM)"
    "$tool" -D --defined-only "$lib" 2>/dev/null | awk '
        {
            type = $2
            name = $3
            sub(/@.*/, "", name)
            if (type ~ /^[TW]$/ && name != "") print name
        }
    '
}

list_exports_macos() {
    local lib="$1" tool="${NM:-}"
    if [ -z "$tool" ]; then
        tool="$(command -v nm || true)"
    fi
    [ -n "$tool" ] || die "nm was not found (set NM)"
    "$tool" -gU "$lib" 2>/dev/null | awk '
        {
            type = $2
            name = $3
            sub(/^_/, "", name)
            if (type ~ /^[TW]$/ && name != "") print name
        }
    '
}

list_exports_windows() {
    local lib="$1" obj="${OBJDUMP:-}" out="" tool=""
    if [ -z "$obj" ]; then
        obj="$(command -v objdump || true)"
    fi
    if [ -n "$obj" ] && [ -x "$obj" ]; then
        out="$("$obj" -p "$lib" 2>/dev/null | awk '
            /\[Ordinal\/Name Pointer\] Table/ { in_table = 1; next }
            in_table && /^[[:space:]]*$/ { in_table = 0 }
            in_table && /^[[:space:]]*\[[[:space:]]*[0-9]+\]/ {
                name = $NF
                sub(/\r$/, "", name)
                print name
            }
        ')"
        if [ -n "$out" ]; then
            printf '%s\n' "$out"
            return 0
        fi
    fi
    # Fallback: symbol-table readers. Restrict to nodestone_* text symbols so
    # PE-only symbol tables do not report internal Rust symbols as exports.
    for tool in "${LLVM_NM:-}" "$(command -v llvm-nm || true)" "$(command -v nm || true)"; do
        [ -n "$tool" ] || continue
        out="$("$tool" -g --defined-only "$lib" 2>/dev/null | awk '
            {
                type = $2
                name = $3
                sub(/^_/, "", name)
                if (type ~ /^[TW]$/ && name ~ /^nodestone_/) print name
            }
        ')"
        if [ -n "$out" ]; then
            printf '%s\n' "$out"
            return 0
        fi
    done
    die "no usable PE export reader (need objdump, llvm-nm or nm)"
}

mode="check"
lib=""
header="$default_header"
case "${1:-}" in
    ""|-h|--help)
        usage
        [ -n "${1:-}" ] || exit 2
        exit 0
        ;;
    --list)
        mode="list"
        header="${2:-$default_header}"
        [ $# -le 2 ] || { usage >&2; exit 2; }
        ;;
    *)
        lib="$1"
        header="${2:-$default_header}"
        [ $# -le 2 ] || { usage >&2; exit 2; }
        ;;
esac

if [ "$mode" = "list" ]; then
    header_symbols "$header"
    exit 0
fi

[ -f "$lib" ] || die "library not found: $lib"

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-exports.XXXXXX")"
trap 'rm -rf "$tmp_dir"' EXIT
expected="$tmp_dir/expected.txt"
actual="$tmp_dir/actual.txt"

header_symbols "$header" > "$expected"
[ -s "$expected" ] || die "no exported prototypes parsed from $header"

kind="$(kind_of "$lib")"
case "$kind" in
    linux) list_exports_linux "$lib" ;;
    macos) list_exports_macos "$lib" ;;
    windows) list_exports_windows "$lib" ;;
esac | tr -d '\r' | LC_ALL=C sort -u > "$actual"

if [ ! -s "$actual" ]; then
    die "no exported function symbols found in $lib (kind=$kind)"
fi

missing="$(comm -23 "$expected" "$actual")"
extra="$(comm -13 "$expected" "$actual")"

status=0
if [ -n "$missing" ]; then
    echo "check-exports: FAIL: header declares symbols missing from $lib:" >&2
    printf '  %s\n' $missing >&2
    status=1
fi
if [ -n "$extra" ]; then
    echo "check-exports: FAIL: $lib exports symbols not declared in $header:" >&2
    printf '  %s\n' $extra >&2
    status=1
fi
if [ "$status" -ne 0 ]; then
    exit 1
fi
count="$(wc -l < "$actual" | tr -d '[:space:]')"
echo "check-exports: OK ($count exported C ABI functions match $header)"
