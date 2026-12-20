#!/usr/bin/env bash
# Verify the archives in a release dist directory before they are published.
#
# Usage: scripts/verify-package.sh <dist-dir>
#
# The release workflow runs this once per platform artifact. It checks archive
# integrity, package layout, the ABI-0 library/header identities, runtime
# dependency closure and that no pre-0.5 names or migration wording leaked in.
set -euo pipefail

dist="${1:-}"
if [ -z "$dist" ] || [ ! -d "$dist" ]; then
    echo "usage: $0 <dist-dir>" >&2
    exit 2
fi
dist="$(cd "$dist" && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-verify.XXXXXX")"
trap 'rm -rf "$work"' EXIT

fail() {
    echo "verify-package: FAIL: $*" >&2
    exit 1
}

sha256_check() {
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$dist" && sha256sum -c "$1")
    else
        (cd "$dist" && shasum -a 256 -c "$1")
    fi
}

check_archive_names() {
    local member
    if tar -tzf "$1" > "$work/members.txt" 2>/dev/null; then
        while IFS= read -r member; do
            case "$member" in
                /*|*..*)
                    case "$member" in
                        */../*|../*|*/..) fail "unsafe tar member '$member' in $(basename "$1")" ;;
                    esac
                    case "$member" in
                        /*) fail "absolute tar member '$member' in $(basename "$1")" ;;
                    esac
                    ;;
            esac
        done < "$work/members.txt"
    else
        python3 - "$1" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    for name in z.namelist():
        if name.startswith("/") or ".." in name.split("/"):
            raise SystemExit(f"unsafe zip member {name!r} in {sys.argv[1]}")
PY
    fi
}

extract_archive() {
    local archive="$1" dest="$2"
    mkdir -p "$dest"
    case "$archive" in
        *.tar.gz) tar -xzf "$archive" -C "$dest" ;;
        *.zip)
            python3 -m zipfile -e "$archive" "$dest"
            ;;
        *) fail "unknown archive type: $archive" ;;
    esac
    if find "$dest" -type l -print0 | xargs -0 -r -n1 readlink | grep -qE '^/|(^|/)\.\.(/|$)'; then
        fail "absolute or escaping symlink in $(basename "$archive")"
    fi
}

check_readme() {
    local dir="$1"
    [ -f "$dir/README.md" ] || fail "missing README.md in $dir"
    [ -f "$dir/LICENSE" ] || fail "missing LICENSE in $dir"
    if grep -qE 'nodestone5|ns5_|ABI 5|C\+\+|0\.4|migration|迁移' "$dir/README.md"; then
        fail "old naming or migration wording in $dir/README.md"
    fi
}

check_header() {
    local dir="$1"
    local header="$dir/include/nodestone/nodestone.h"
    [ -f "$header" ] || fail "missing include/nodestone/nodestone.h in $dir"
    grep -q '#define NODESTONE_ABI_VERSION 0u' "$header" ||
        fail "header does not declare NODESTONE_ABI_VERSION 0u"
    if grep -qE 'nodestone5|ns5_' "$header"; then
        fail "old naming in $header"
    fi
}

elf_info() {
    local file="$1" kind="$2"
    readelf -d "$file" 2>/dev/null | sed -n "s/.*($kind).*\[\(.*\)\]/\1/p"
}

check_elf_library() {
    local dir="$1" file="$2" expect_soname="${3:-}"
    local base dep soname
    base="$(basename "$file")"
    if [ -n "$expect_soname" ]; then
        soname="$(elf_info "$file" SONAME | head -n1)"
        [ "$soname" = "$expect_soname" ] ||
            fail "$base: SONAME '$soname' (expected '$expect_soname')"
    fi
    if ! readelf -d "$file" 2>/dev/null | grep -qE '\((RPATH|RUNPATH)\).*\$ORIGIN'; then
        fail "$base: missing \$ORIGIN RPATH/RUNPATH"
    fi
    while IFS= read -r dep; do
        [ -z "$dep" ] && continue
        case "$dep" in
            */*) fail "$base: NEEDED entry contains a path: $dep" ;;
        esac
        case "$dep" in
            libc.so.*|libm.so.*|libdl.so.*|libpthread.so.*|librt.so.*|ld-linux*.so.*|\
            libresolv.so.*|libutil.so.*|libjvm.so|libjawt.so)
                continue
                ;;
        esac
        [ -e "$dir/$dep" ] || fail "$base: missing runtime dependency $dep"
    done < <(elf_info "$file" NEEDED)
}

check_macho_library() {
    local file="$1" dir="$2" expected_id="${3:-}"
    python3 - "$file" "$dir" "$expected_id" <<'PY'
import os, struct, sys
path, directory, expected_id = sys.argv[1], sys.argv[2], sys.argv[3]
data = open(path, "rb").read()
magic = struct.unpack_from("<I", data, 0)[0]
if magic == 0xfeedfacf:
    off = 0
elif magic in (0xbebafeca, 0xcafebabe):
    off = struct.unpack_from(">I", data, 16)[0]
    if struct.unpack_from("<I", data, off)[0] != 0xfeedfacf:
        raise SystemExit(f"{os.path.basename(path)}: unsupported fat Mach-O")
else:
    raise SystemExit(f"{os.path.basename(path)}: not a 64-bit Mach-O file")
ncmds = struct.unpack_from("<I", data, off + 16)[0]
cmd_off = off + 32
ident = None
deps = []
for _ in range(ncmds):
    cmd, cmdsize = struct.unpack_from("<II", data, cmd_off)
    if cmd in (0xC, 0x18, 0x1F, 0x23):  # LOAD / WEAK / REEXPORT / UPWARD dylib
        name_off = struct.unpack_from("<I", data, cmd_off + 8)[0]
        end = data.index(b"\0", cmd_off + name_off)
        deps.append(data[cmd_off + name_off:end].decode("utf-8", "replace"))
    elif cmd == 0xD:  # LC_ID_DYLIB
        name_off = struct.unpack_from("<I", data, cmd_off + 8)[0]
        end = data.index(b"\0", cmd_off + name_off)
        ident = data[cmd_off + name_off:end].decode("utf-8", "replace")
    cmd_off += cmdsize
base = os.path.basename(path)
if expected_id and ident != expected_id:
    raise SystemExit(f"{base}: install name {ident!r} (expected {expected_id!r})")
for dep in deps:
    if dep.startswith(("/usr/lib/", "/System/")):
        continue
    if dep.startswith("@loader_path/"):
        name = dep[len("@loader_path/"):]
        if not os.path.exists(os.path.join(directory, name)):
            raise SystemExit(f"{base}: missing runtime dependency {dep}")
        continue
    if dep.startswith("@rpath/"):
        name = dep[len("@rpath/"):]
        if os.path.exists(os.path.join(directory, name)):
            raise SystemExit(f"{base}: dependency {dep} was not rewritten to @loader_path")
        continue
    raise SystemExit(f"{base}: non-relocatable dependency {dep}")
PY
}

check_native_common() {
    local dir="$1" os="$2"
    check_readme "$dir"
    check_header "$dir"
    if find "$dir" -name 'nodestone5*' -o -name 'ns5*' | grep -q .; then
        fail "old library name in $dir"
    fi
    case "$os" in
        windows)
            [ -f "$dir/bin/nodestone.dll" ] || fail "missing bin/nodestone.dll"
            [ -f "$dir/lib/libnodestone.dll.a" ] || fail "missing lib/libnodestone.dll.a"
            [ "$(head -c2 "$dir/bin/nodestone.dll")" = "MZ" ] || fail "nodestone.dll is not a PE file"
            ls "$dir"/bin/libtorrent-rasterbar*.dll >/dev/null 2>&1 ||
                fail "missing libtorrent runtime DLL"
            ;;
        linux)
            [ -f "$dir/lib/libnodestone.so.0" ] || fail "missing lib/libnodestone.so.0"
            [ -L "$dir/lib/libnodestone.so" ] || fail "missing lib/libnodestone.so symlink"
            [ "$(readlink "$dir/lib/libnodestone.so")" = "libnodestone.so.0" ] ||
                fail "libnodestone.so symlink target is wrong"
            check_elf_library "$dir/lib" "$dir/lib/libnodestone.so.0" "libnodestone.so.0"
            ls "$dir"/lib/libtorrent-rasterbar.so* >/dev/null 2>&1 ||
                fail "missing libtorrent runtime library"
            ;;
        macos)
            [ -f "$dir/lib/libnodestone.0.dylib" ] || fail "missing lib/libnodestone.0.dylib"
            [ -L "$dir/lib/libnodestone.dylib" ] || fail "missing lib/libnodestone.dylib symlink"
            [ "$(readlink "$dir/lib/libnodestone.dylib")" = "libnodestone.0.dylib" ] ||
                fail "libnodestone.dylib symlink target is wrong"
            check_macho_library "$dir/lib/libnodestone.0.dylib" "$dir/lib" \
                "@rpath/libnodestone.0.dylib"
            ls "$dir"/lib/libtorrent-rasterbar*.dylib >/dev/null 2>&1 ||
                fail "missing libtorrent runtime library"
            while IFS= read -r -d '' lib; do
                check_macho_library "$lib" "$dir/lib"
            done < <(find "$dir/lib" -maxdepth 1 -name '*.dylib' ! -name 'libnodestone*' -print0)
            ;;
    esac
}

check_java() {
    local dir="$1" os="$2" version="$3"
    check_readme "$dir"
    [ -f "$dir/nodestone-sdk-${version}.jar" ] || fail "missing Java jar"
    python3 -m zipfile -l "$dir/nodestone-sdk-${version}.jar" >/dev/null ||
        fail "Java jar is not a valid zip"
    case "$os" in
        windows)
            [ -f "$dir/nodestone_jni.dll" ] || fail "missing nodestone_jni.dll"
            [ -f "$dir/nodestone.dll" ] || fail "missing nodestone.dll in Java package"
            ;;
        linux)
            [ -f "$dir/libnodestone_jni.so" ] || fail "missing libnodestone_jni.so"
            [ -f "$dir/libnodestone.so.0" ] || fail "missing libnodestone.so.0"
            [ -L "$dir/libnodestone.so" ] || fail "missing libnodestone.so symlink"
            check_elf_library "$dir" "$dir/libnodestone_jni.so"
            check_elf_library "$dir" "$dir/libnodestone.so.0" "libnodestone.so.0"
            ;;
        macos)
            [ -f "$dir/libnodestone_jni.dylib" ] || fail "missing libnodestone_jni.dylib"
            [ -f "$dir/libnodestone.0.dylib" ] || fail "missing libnodestone.0.dylib"
            [ -L "$dir/libnodestone.dylib" ] || fail "missing libnodestone.dylib symlink"
            check_macho_library "$dir/libnodestone_jni.dylib" "$dir"
            check_macho_library "$dir/libnodestone.0.dylib" "$dir" \
                "@rpath/libnodestone.0.dylib"
            ;;
    esac
}

check_dotnet() {
    local dir="$1" os="$2"
    check_readme "$dir"
    local dll="$dir/lib/netstandard2.0/Nodestone.Sdk.dll"
    [ -f "$dll" ] || fail "missing lib/netstandard2.0/Nodestone.Sdk.dll"
    [ "$(head -c2 "$dll")" = "MZ" ] || fail "Nodestone.Sdk.dll is not a PE file"
    case "$os" in
        windows)
            [ -f "$dir/bin/nodestone.dll" ] || fail "missing bin/nodestone.dll"
            ;;
        linux)
            [ -f "$dir/bin/libnodestone.so.0" ] || fail "missing bin/libnodestone.so.0"
            [ -L "$dir/bin/libnodestone.so" ] || fail "missing bin/libnodestone.so symlink"
            check_elf_library "$dir/bin" "$dir/bin/libnodestone.so.0" "libnodestone.so.0"
            ;;
        macos)
            [ -f "$dir/bin/libnodestone.0.dylib" ] || fail "missing bin/libnodestone.0.dylib"
            [ -L "$dir/bin/libnodestone.dylib" ] || fail "missing bin/libnodestone.dylib symlink"
            check_macho_library "$dir/bin/libnodestone.0.dylib" "$dir/bin" \
                "@rpath/libnodestone.0.dylib"
            ;;
    esac
}

platforms=()
found_any=0
for archive in "$dist"/nodestone-sdk-*; do
    [ -f "$archive" ] || continue
    found_any=1
    base="$(basename "$archive")"
    case "$base" in
        *.sha256) continue ;;
        *.tar.gz) stem="${base%.tar.gz}" ;;
        *.zip) stem="${base%.zip}" ;;
        *) fail "unexpected file in dist: $base" ;;
    esac
    if [[ ! "$stem" =~ ^nodestone-sdk-(native|java|dotnet)-(.+)-(windows|linux|macos)-(x64|arm64)$ ]]; then
        fail "unexpected archive name: $base"
    fi
    kind="${BASH_REMATCH[1]}"
    version="${BASH_REMATCH[2]}"
    os="${BASH_REMATCH[3]}"
    arch="${BASH_REMATCH[4]}"
    [ -f "$archive.sha256" ] || fail "missing checksum file for $base"
    sha256_check "$base.sha256" >/dev/null || fail "checksum mismatch for $base"
    case "$base" in
        *.zip) [ "$os" = windows ] || fail "zip archive for non-Windows platform: $base" ;;
        *.tar.gz) [ "$os" != windows ] || fail "tar archive for Windows: $base" ;;
    esac
    check_archive_names "$archive"
    dir="$work/$stem"
    extract_archive "$archive" "$dir"
    case "$kind" in
        native)
            check_native_common "$dir" "$os"
            ;;
        java)
            check_java "$dir" "$os" "$version"
            ;;
        dotnet)
            check_dotnet "$dir" "$os"
            ;;
    esac
    if [ "$os" != windows ]; then
        while IFS= read -r -d '' file; do
            rel="${file#"$dir"/}"
            # The .NET package ships a managed PE assembly on every platform.
            case "$rel" in
                lib/netstandard2.0/Nodestone.Sdk.dll) continue ;;
            esac
            fail "Windows binary in non-Windows archive $base: $rel"
        done < <(find "$dir" -type f \( -name '*.dll' -o -name '*.exe' \) -print0)
        if [ "$os" = linux ]; then
            find "$dir" -type f -name '*.so*' -print0 | while IFS= read -r -d '' file; do
                [ -L "$file" ] && continue
                case "$(basename "$file")" in
                    libnodestone.so.0|libnodestone_jni.so) ;;
                    *) check_elf_library "$(dirname "$file")" "$file" ;;
                esac
            done
        fi
    fi
    platforms+=("${os}-${arch}")
    echo "verified: $base"
done

[ "$found_any" = 1 ] || fail "no archives found in $dist"

mapfile -t unique_platforms < <(printf '%s\n' "${platforms[@]}" | sort -u)
for platform in "${unique_platforms[@]}"; do
    os="${platform%-*}"
    arch="${platform#*-}"
    for kind in native java dotnet; do
        ls "$dist"/nodestone-sdk-"${kind}"-*-"${os}"-"${arch}".* >/dev/null 2>&1 ||
            fail "missing $kind package for $platform"
    done
done

echo "verify-package: OK (${#unique_platforms[@]} platform(s), ${#platforms[@]} archive(s))"
