#!/usr/bin/env bash
# Generate a Microsoft import library (COFF .lib) for nodestone.dll.
#
# Usage:
#   scripts/make-msvc-import-lib.sh <nodestone.dll> <x64|arm64> <out.lib> [header]
#
# The export names come from the C ABI header, after checking them against the
# DLL export table read by MSVC dumpbin. MSVC lib.exe and dumpbin.exe are
# located through vswhere unless NODESTONE_VC_LIB points at an explicit lib.exe.
# Runs under Windows Git Bash or MSYS2; the resulting archive can be linked by
# cl/link from any Windows host.
#
# Environment:
#   NODESTONE_VC_LIB   explicit Windows path to MSVC lib.exe (dumpbin.exe must
#                      be in the same directory)
#   NODESTONE_DUMPBIN  optional explicit dumpbin executable overriding the
#                      sibling of NODESTONE_VC_LIB
#   NODESTONE_VSWHERE  explicit Windows path to vswhere.exe
#
# Exit codes: 0 on success, 1 on failure, 2 on usage error.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"

die() {
    printf 'make-msvc-import-lib: %s\n' "$*" >&2
    exit 1
}

if [ $# -lt 3 ] || [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    echo "usage: $0 <nodestone.dll> <x64|arm64> <out.lib> [header]" >&2
    exit 2
fi

dll="$1"
arch="$2"
out="$3"
header="${4:-$root/include/nodestone/nodestone.h}"

case "$arch" in
    x64) machine=X64; machine_label=x64 ;;
    arm64) machine=ARM64; machine_label=ARM64 ;;
    *) die "arch must be x64 or arm64 (got: $arch)" ;;
esac

[ -f "$dll" ] || die "DLL not found: $dll"
[ -f "$header" ] || die "header not found: $header"
[ "$(head -c2 "$dll")" = "MZ" ] || die "not a PE DLL: $dll"
command -v cygpath >/dev/null 2>&1 || die "run under Windows Git Bash or MSYS2 (cygpath is required)"

dll_abs="$(cd "$(dirname "$dll")" && pwd)/$(basename "$dll")"
out_parent="$(dirname "$out")"
mkdir -p "$out_parent"
out_abs="$(cd "$out_parent" && pwd)/$(basename "$out")"

find_vswhere() {
    local explicit="${NODESTONE_VSWHERE:-}" candidate
    if [ -n "$explicit" ]; then
        candidate="$(cygpath -u "$explicit" 2>/dev/null || printf '%s\n' "$explicit")"
        [ -f "$candidate" ] || die "NODESTONE_VSWHERE not found: $explicit"
        printf '%s\n' "$candidate"
        return 0
    fi
    for candidate in \
        "/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe" \
        "/c/Program Files/Microsoft Visual Studio/Installer/vswhere.exe"; do
        if [ -f "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    if command -v vswhere.exe >/dev/null 2>&1; then
        command -v vswhere.exe
        return 0
    fi
    return 1
}

find_lib_exe() {
    local explicit="${NODESTONE_VC_LIB:-}" vswhere host_arch paths preferred matches candidate
    if [ -n "$explicit" ]; then
        candidate="$(cygpath -u "$explicit" 2>/dev/null || printf '%s\n' "$explicit")"
        [ -f "$candidate" ] || die "NODESTONE_VC_LIB not found: $explicit"
        printf '%s\n' "$explicit"
        return 0
    fi

    vswhere="$(find_vswhere)" || die "vswhere.exe not found; install Visual Studio with the C++ build tools"
    case "$(uname -m)" in
        x86_64|amd64) host_arch=x64 ;;
        aarch64|arm64) host_arch=arm64 ;;
        *) host_arch=x64 ;;
    esac

    paths="$("$vswhere" -latest -products '*' -find 'VC\Tools\MSVC\**\bin\**\lib.exe' 2>/dev/null | tr -d '\r' || true)"
    matches="$(printf '%s\n' "$paths" | grep -i -E "\\\\${arch}\\\\lib\\.exe$" || true)"
    [ -n "$matches" ] || die "MSVC lib.exe for $arch not found under the latest Visual Studio installation"
    preferred="$(printf '%s\n' "$matches" | grep -i -E "\\\\Host${host_arch}\\\\${arch}\\\\lib\\.exe$" | head -n 1 || true)"
    candidate="${preferred:-$(printf '%s\n' "$matches" | head -n 1)}"
    printf '%s\n' "$candidate"
}

lib_win="$(find_lib_exe)"
lib_posix="$(cygpath -u "$lib_win")"
[ -f "$lib_posix" ] || die "MSVC lib.exe not found: $lib_win"
dumpbin_posix="${NODESTONE_DUMPBIN:-$(dirname "$lib_posix")/dumpbin.exe}"
if [ -n "${NODESTONE_DUMPBIN:-}" ]; then
    dumpbin_posix="$(cygpath -u "$NODESTONE_DUMPBIN" 2>/dev/null || printf '%s\n' "$NODESTONE_DUMPBIN")"
fi
[ -f "$dumpbin_posix" ] || die "MSVC dumpbin.exe not found: $dumpbin_posix"

tmp="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-msvc-lib.XXXXXX")"
trap 'rm -rf "$tmp" 2>/dev/null || true' EXIT
def="$tmp/nodestone.def"

# Expected exports are the C ABI prototypes parsed by the existing helper.
mapfile -t exports < <(bash "$script_dir/check-exports.sh" --list "$header" | LC_ALL=C sort -u)
[ "${#exports[@]}" -gt 0 ] || die "no exported symbols found in $header"
for symbol in "${exports[@]}"; do
    [[ "$symbol" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || die "invalid export name: $symbol"
done
printf '%s\n' "${exports[@]}" | LC_ALL=C sort -u > "$tmp/expected.txt"

# Read the actual export table with MSVC dumpbin, avoiding any dependency on
# MSYS2's objdump/llvm-nm when the package is generated on arm64.
dll_win="$(cygpath -w "$dll_abs")"
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$dumpbin_posix" \
    /nologo /exports "$dll_win" > "$tmp/exports.txt"
tr -d '\r' < "$tmp/exports.txt" |
    awk '
        $1 ~ /^[0-9]+$/ &&
        $2 ~ /^[0-9A-Fa-f]+$/ &&
        $3 ~ /^[0-9A-Fa-f]+$/ &&
        $4 ~ /^[A-Za-z_][A-Za-z0-9_]*$/ { print $4 }
    ' | LC_ALL=C sort -u > "$tmp/actual.txt"
[ -s "$tmp/actual.txt" ] || die "dumpbin reported no exports for $dll"
declare -A expected_set=() actual_set=()
for symbol in "${exports[@]}"; do
    expected_set["$symbol"]=1
done
while IFS= read -r symbol; do
    actual_set["$symbol"]=1
done < "$tmp/actual.txt"
mismatch=0
for symbol in "${!expected_set[@]}"; do
    if [ -z "${actual_set[$symbol]+present}" ]; then
        printf 'make-msvc-import-lib: missing from DLL exports: %s\n' "$symbol" >&2
        mismatch=1
    fi
done
for symbol in "${!actual_set[@]}"; do
    if [ -z "${expected_set[$symbol]+present}" ]; then
        printf 'make-msvc-import-lib: unexpected DLL export: %s\n' "$symbol" >&2
        mismatch=1
    fi
done
[ "$mismatch" -eq 0 ] || die "DLL exports do not match the C ABI header: $header"

{
    printf 'LIBRARY nodestone.dll\nEXPORTS\n'
    printf '    %s\n' "${exports[@]}"
} > "$def"

def_win="$(cygpath -w "$def")"
out_win="$(cygpath -w "$out_abs")"
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$lib_posix" \
    /nologo /BREPRO "/def:$def_win" "/machine:$machine" "/out:$out_win"

[ -f "$out_abs" ] || die "MSVC lib.exe did not create $out"
[ "$(head -c7 "$out_abs" 2>/dev/null || true)" = "!<arch>" ] ||
    die "output is not a COFF archive: $out"

# Read the generated archive back with MSVC tools: the members must target the
# requested architecture and export every C ABI symbol from the header.
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$dumpbin_posix" \
    /nologo /headers "$out_win" > "$tmp/lib_headers.txt" ||
    { rm -f "$out_abs"; die "dumpbin failed to read generated library: $out"; }
if ! grep -Fqi "machine ($machine_label)" "$tmp/lib_headers.txt"; then
    rm -f "$out_abs"
    die "generated import library does not target $machine_label: $out"
fi
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$dumpbin_posix" \
    /nologo /exports "$out_win" > "$tmp/lib_exports.txt" ||
    { rm -f "$out_abs"; die "dumpbin failed to list generated library exports: $out"; }
for symbol in "${exports[@]}"; do
    LC_ALL=C grep -Fwq -- "$symbol" "$tmp/lib_exports.txt" ||
        { rm -f "$out_abs"; die "generated import library is missing export $symbol: $out"; }
done

printf 'make-msvc-import-lib: wrote %s (%s, %d exports)\n' "$out" "$arch" "${#exports[@]}"
