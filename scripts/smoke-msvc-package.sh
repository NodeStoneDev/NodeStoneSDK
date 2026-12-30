#!/usr/bin/env bash
# Build and run the plain-C ABI smoke test against an extracted Windows native
# package using the Microsoft C toolchain.
#
# Usage:
#   scripts/smoke-msvc-package.sh <package-dir> [smoke.c] [smoke-root]
#
# The package must contain include/nodestone/nodestone.h, bin/nodestone.dll
# (plus runtime DLLs) and lib/nodestone.lib. cl/link come from the Visual
# Studio installation located through vswhere. Nothing from the Rust build tree
# is used.
#
# Environment:
#   NODESTONE_MSVC_ARCH  x64 or arm64 (default: inferred from host architecture)
#   NODESTONE_VSDEVCMD   explicit path to VsDevCmd.bat
#   NODESTONE_VSWHERE    explicit path to vswhere.exe
#   NODESTONE_CC         override the MSVC compiler executable (default cl)
#
# Exit codes: 0 on success, 1 on failure, 2 on usage error.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"

die() {
    printf 'smoke-msvc-package: %s\n' "$*" >&2
    exit 1
}

if [ $# -lt 1 ] || [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    echo "usage: $0 <package-dir> [smoke.c] [smoke-root]" >&2
    exit 2
fi

[ -d "$1" ] || die "package directory not found: $1"
stage="$(cd "$1" && pwd)"
smoke_c="${2:-$root/c/tests/smoke.c}"
smoke_root="${3:-$stage/smoke-root}"

[ -f "$stage/include/nodestone/nodestone.h" ] || die "missing include/nodestone/nodestone.h in $stage"
[ -f "$stage/bin/nodestone.dll" ] || die "missing bin/nodestone.dll in $stage"
[ -f "$stage/lib/nodestone.lib" ] || die "missing lib/nodestone.lib in $stage"
[ -f "$smoke_c" ] || die "smoke source not found: $smoke_c"
command -v cygpath >/dev/null 2>&1 || die "run under Windows Git Bash or MSYS2 (cygpath is required)"

case "${NODESTONE_MSVC_ARCH:-}" in
    "") arch="";;
    x64|X64|amd64) arch=x64 ;;
    arm64|ARM64|aarch64) arch=arm64 ;;
    *) die "NODESTONE_MSVC_ARCH must be x64 or arm64" ;;
esac
if [ -z "$arch" ]; then
    case "${MSYSTEM:-}" in
        CLANGARM64|MINGWARM64) arch=arm64 ;;
        CLANG64|MINGW64|UCRT64) arch=x64 ;;
        *) arch="" ;;
    esac
fi
if [ -z "$arch" ]; then
    case "$(uname -m)" in
        x86_64|amd64) arch=x64 ;;
        aarch64|arm64) arch=arm64 ;;
        *) die "cannot infer MSVC target architecture from $(uname -m); set NODESTONE_MSVC_ARCH" ;;
    esac
fi

find_vsdevcmd() {
    local explicit="${NODESTONE_VSDEVCMD:-}" vswhere install_path install_posix candidate
    if [ -n "$explicit" ]; then
        candidate="$(cygpath -u "$explicit" 2>/dev/null || printf '%s\n' "$explicit")"
        [ -f "$candidate" ] || die "NODESTONE_VSDEVCMD not found: $explicit"
        printf '%s\n' "$candidate"
        return 0
    fi
    if [ -n "${NODESTONE_VSWHERE:-}" ]; then
        vswhere="$(cygpath -u "$NODESTONE_VSWHERE" 2>/dev/null || printf '%s\n' "$NODESTONE_VSWHERE")"
    else
        vswhere=""
        for candidate in \
            "/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe" \
            "/c/Program Files/Microsoft Visual Studio/Installer/vswhere.exe"; do
            if [ -f "$candidate" ]; then
                vswhere="$candidate"
                break
            fi
        done
        if [ -z "$vswhere" ] && command -v vswhere.exe >/dev/null 2>&1; then
            vswhere="$(command -v vswhere.exe)"
        fi
    fi
    [ -n "$vswhere" ] && [ -f "$vswhere" ] || die "vswhere.exe not found; install Visual Studio with the C++ build tools"
    install_path="$("$vswhere" -latest -products '*' -property installationPath 2>/dev/null | tr -d '\r' | head -n 1 || true)"
    [ -n "$install_path" ] || die "vswhere found no Visual Studio installation"
    install_posix="$(cygpath -u "$install_path")"
    candidate="$install_posix/Common7/Tools/VsDevCmd.bat"
    [ -f "$candidate" ] || die "VsDevCmd.bat not found under $install_posix"
    printf '%s\n' "$candidate"
}

vsdevcmd_posix="$(find_vsdevcmd)"
vsdevcmd_win="$(cygpath -w "$vsdevcmd_posix")"
vs_install_posix="$(cd "$(dirname "$vsdevcmd_posix")/../.." && pwd)"

# VsDevCmd may silently fall back to an installed host toolset, so pick a host
# architecture whose cross/native cl.exe for the requested target actually exists.
find_msvc_cl() {
    local host="$1" candidate best=""
    for candidate in "$vs_install_posix"/VC/Tools/MSVC/*/bin/Host"$host"/"$arch"/cl.exe; do
        [ -f "$candidate" ] || continue
        if [ -z "$best" ] || [ "$candidate" \> "$best" ]; then
            best="$candidate"
        fi
    done
    printf '%s\n' "$best"
}

preferred_host=""
case "$(uname -m)" in
    aarch64|arm64) preferred_host=arm64 ;;
    x86_64|amd64) preferred_host=x64 ;;
esac
host_arch=""
msvc_cl_posix=""
for candidate_host in $preferred_host x64 arm64 x86; do
    [ -n "$candidate_host" ] || continue
    [ "$candidate_host" != "$host_arch" ] || continue
    found_cl="$(find_msvc_cl "$candidate_host")"
    if [ -n "$found_cl" ] && [ -f "$found_cl" ]; then
        host_arch="$candidate_host"
        msvc_cl_posix="$found_cl"
        break
    fi
done
[ -n "$host_arch" ] || die "MSVC cl.exe for $arch not found under $vs_install_posix/VC/Tools/MSVC"

msvc_cc="${NODESTONE_CC:-$(cygpath -w "$msvc_cl_posix")}"
if [ "$msvc_cc" != "cl" ] && [ "$msvc_cc" != "cl.exe" ]; then
    cc_base="$(basename "$msvc_cc")"
    if [ "$cc_base" != "cl" ] && [ "$cc_base" != "cl.exe" ]; then
        die "NODESTONE_CC must name cl/cl.exe for the MSVC smoke test"
    fi
fi
echo "smoke-msvc-package: target $arch with Host$host_arch $msvc_cc"

stage_win="$(cygpath -w "$stage")"
smoke_c_win="$(cygpath -w "$smoke_c")"
root_win="$(cygpath -w "$smoke_root")"

mkdir -p "$smoke_root" "$stage/bin"
work="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-msvc-smoke.XXXXXX")"
trap 'rm -rf "$work" 2>/dev/null || true' EXIT
bat="$work/run-msvc-smoke.cmd"
exe="$work/c-smoke-msvc.exe"
exe_win="$(cygpath -w "$exe")"

{
    printf '%s\r\n' '@echo off'
    printf '%s\r\n' 'setlocal'
    printf 'call "%s" -no_logo -arch=%s -host_arch=%s >nul\r\n' \
        "$vsdevcmd_win" "$arch" "$host_arch"
    printf '%s\r\n' 'if errorlevel 1 exit /b %errorlevel%'
    printf '"%s" /nologo /std:c11 /W3 /I"%s\\include" "%s" /Fe:"%s" /link /LIBPATH:"%s\\lib" nodestone.lib\r\n' \
        "$msvc_cc" "$stage_win" "$smoke_c_win" "$exe_win" "$stage_win"
    printf '%s\r\n' 'if errorlevel 1 exit /b %errorlevel%'
    printf 'set "PATH=%s\\bin;%%PATH%%"\r\n' "$stage_win"
    printf '"%s" "%s"\r\n' "$exe_win" "$root_win"
    printf '%s\r\n' 'exit /b %errorlevel%'
} > "$bat"

bat_win="$(cygpath -w "$bat")"
if ! MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' cmd.exe /d /c "$bat_win"; then
    die "MSVC smoke test failed for $stage (compiler output above)"
fi
[ -f "$exe" ] || die "MSVC compiler did not produce $exe"

echo "smoke-msvc-package: OK (MSVC $arch clean-directory smoke passed for $(basename "$stage"))"
