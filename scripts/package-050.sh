#!/usr/bin/env bash
# Package NodeStone SDK 0.5 release artifacts from an existing cargo build.
#
# Usage:
#   scripts/package-050.sh native <version> [dist-dir]
#   scripts/package-050.sh java   <version> [dist-dir]
#   scripts/package-050.sh dotnet <version> [dist-dir]
#   scripts/package-050.sh <kind> [dist-dir]   (version from $VERSION or Cargo.toml)
#
# Inputs (environment):
#   NODESTONE_TARGET_DIR   cargo profile directory (default: <repo>/target/release)
#   NODESTONE_LIBTORRENT_PREFIX  installed libtorrent prefix for dependency lookup
#   NODESTONE_TRIM_LEVEL         libtorrent trim level recorded in native.json (default 0)
#   NODESTONE_LIBTORRENT_PIN     libtorrent .pin.json (default: prefix/.pin.json,
#                                fallback: cmake/libtorrent-ns.lock)
#   NODESTONE_MSVC_IMPORT_LIB    Windows MSVC import library (.lib) to include
#                                as lib/nodestone.lib (required for Windows
#                                native packages)
#   NODESTONE_PACKAGE_LIB_DIRS   additional colon-separated library directories
#   VERSION                      release version when the positional arg is omitted
#   GITHUB_SHA / GITHUB_REF_NAME / GITHUB_WORKFLOW_REF / ImageOS
#                                recorded in release metadata when present
#   SOURCE_DATE_EPOCH            fixed timestamp for metadata and archive entries
#                                (default: HEAD commit time, else 0)
#   PYTHON                       Python 3.8+ interpreter (default: python3, python)
#   JAVA_JNI_LIB / JAVA_JAR      required for `java`
#   DOTNET_DLL                   required for `dotnet`
#
# The script only packages files already built by the release workflow; it never
# runs cargo or compiles anything itself.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"
kind="${1:-}"
version="${2:-${VERSION:-}}"
out_dir="${3:-$root/dist}"
profile_dir="${NODESTONE_TARGET_DIR:-$root/target/release}"
lt_prefix="${NODESTONE_LIBTORRENT_PREFIX:-}"

if [ -z "$version" ] && [ -f "$root/Cargo.toml" ]; then
    version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$root/Cargo.toml" | head -n 1)"
fi
if [ -z "$kind" ] || [ -z "$version" ]; then
    echo "usage: $0 {native|java|dotnet} <version> [dist-dir] (or set VERSION)" >&2
    exit 2
fi

mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

os="${PKG_OS:-}"
if [ -z "$os" ]; then
    case "$(uname -s)" in
        MINGW*|MSYS*|CYGWIN*) os=windows ;;
        Linux*) os=linux ;;
        Darwin*) os=macos ;;
        *) echo "unsupported platform: $(uname -s)" >&2; exit 1 ;;
    esac
fi
arch="${PKG_ARCH:-}"
if [ -z "$arch" ]; then
    case "$(uname -m)" in
        x86_64|amd64) arch=x64 ;;
        aarch64|arm64) arch=arm64 ;;
        *) arch="$(uname -m)" ;;
    esac
fi

cargo_native=""
native_file=""
native_link=""
native_layout=""
jni_name=""
import_lib=""
java_sep=":"
case "$os" in
    windows)
        cargo_native=nodestone.dll
        native_file=nodestone.dll
        jni_name=nodestone_jni.dll
        import_lib=libnodestone.dll.a
        native_layout='`nodestone.dll`'
        java_sep=";"
        archive_ext=zip
        ;;
    linux)
        cargo_native=libnodestone.so
        native_file=libnodestone.so.0
        native_link=libnodestone.so
        jni_name=libnodestone_jni.so
        import_lib=
        native_layout='`libnodestone.so.0`（SONAME `libnodestone.so.0`）及符号链接 `libnodestone.so`'
        archive_ext=tar.gz
        ;;
    macos)
        cargo_native=libnodestone.dylib
        native_file=libnodestone.0.dylib
        native_link=libnodestone.dylib
        jni_name=libnodestone_jni.dylib
        import_lib=
        native_layout='`libnodestone.0.dylib`（install name `@rpath/libnodestone.0.dylib`）及符号链接 `libnodestone.dylib`'
        archive_ext=tar.gz
        ;;
    *)
        echo "unsupported PKG_OS: $os" >&2
        exit 1
        ;;
esac

# ---------------------------------------------------------------------------
# Metadata inputs and Python interpreter
# ---------------------------------------------------------------------------

python_cmd="${PYTHON:-}"
if [ -z "$python_cmd" ]; then
    for cand in python3 python; do
        if command -v "$cand" >/dev/null 2>&1 &&
            "$cand" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' >/dev/null 2>&1; then
            python_cmd="$cand"
            break
        fi
    done
fi
if [ -z "$python_cmd" ] || ! "$python_cmd" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' >/dev/null 2>&1; then
    echo "Python 3.8+ is required for release metadata (set PYTHON=/path/to/python3)" >&2
    exit 1
fi

# Git Bash/MSYS native Windows Python needs Windows paths; MSYS/Cygwin Python
# (os.name == "posix") needs POSIX paths. Detect the interpreter flavor once.
python_os_name="$("$python_cmd" -c 'import os; print(os.name)' 2>/dev/null || true)"
py_path() {
    if [ "$os" = windows ] && command -v cygpath >/dev/null 2>&1; then
        if [ "$python_os_name" = posix ]; then
            cygpath -u "$1"
        else
            cygpath -m "$1"
        fi
    else
        printf '%s\n' "$1"
    fi
}

tool_version() {
    local out
    out="$("$@" 2>&1 | head -n 1 | tr -d '\r' || true)"
    printf '%s\n' "${out:-unavailable}"
}

sdk_commit="${GITHUB_SHA:-}"
if [ -z "$sdk_commit" ] && command -v git >/dev/null 2>&1; then
    sdk_commit="$(git -C "$root" rev-parse HEAD 2>/dev/null || true)"
fi
sdk_commit="${sdk_commit:-unknown}"

sdk_tag="${NODESTONE_SDK_TAG:-}"
if [ -z "$sdk_tag" ] && [ "${GITHUB_REF_TYPE:-}" = "tag" ]; then
    sdk_tag="${GITHUB_REF_NAME:-}"
fi
if [ -z "$sdk_tag" ] && command -v git >/dev/null 2>&1; then
    sdk_tag="$(git -C "$root" describe --tags --exact-match HEAD 2>/dev/null || true)"
fi

sdk_tree_dirty="${NODESTONE_SDK_TREE_DIRTY:-}"
if [ -z "$sdk_tree_dirty" ]; then
    if command -v git >/dev/null 2>&1 &&
        git -C "$root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        if [ -n "$(git -C "$root" status --porcelain --untracked-files=no 2>/dev/null || true)" ]; then
            sdk_tree_dirty=true
        else
            sdk_tree_dirty=false
        fi
    else
        sdk_tree_dirty=unknown
    fi
fi

source_date_epoch="${SOURCE_DATE_EPOCH:-}"
if [ -z "$source_date_epoch" ]; then
    if command -v git >/dev/null 2>&1; then
        source_date_epoch="$(git -C "$root" log -1 --format=%ct 2>/dev/null || true)"
    fi
    source_date_epoch="${source_date_epoch:-0}"
fi
case "$source_date_epoch" in
    ''|*[!0-9]*)
        echo "SOURCE_DATE_EPOCH must be an integer: $source_date_epoch" >&2
        exit 1
        ;;
esac
export SOURCE_DATE_EPOCH="$source_date_epoch"

abi_version="${NODESTONE_ABI_VERSION:-}"
if [ -z "$abi_version" ] && [ -f "$root/include/nodestone/nodestone.h" ]; then
    abi_version="$(sed -n 's/^#define[[:space:]][[:space:]]*NODESTONE_ABI_VERSION[[:space:]][[:space:]]*\([0-9][0-9]*\)u\{0,1\}.*/\1/p' "$root/include/nodestone/nodestone.h" | head -n 1)"
fi
abi_version="${abi_version:-0}"

ncp_version="${NODESTONE_NCP_VERSION:-}"
if [ -z "$ncp_version" ] && [ -f "$root/crates/nodestone-core/src/lib.rs" ]; then
    ncp_version="$(sed -n 's/.*NCP_VERSION[^"]*"\([^"]*\)".*/\1/p' "$root/crates/nodestone-core/src/lib.rs" | head -n 1)"
fi

pin_json="${NODESTONE_LIBTORRENT_PIN:-}"
if [ -z "$pin_json" ] && [ -n "$lt_prefix" ]; then
    for cand in "$lt_prefix/.pin.json" "$lt_prefix/../.pin.json" "$root/build/libtorrent/.pin.json"; do
        if [ -f "$cand" ]; then
            pin_json="$cand"
            break
        fi
    done
fi

stage="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-pkg.XXXXXX")"
trap 'rm -rf "$stage"' EXIT

include_root="$root/include"
license="$root/LICENSE"

if [ "$os" = windows ]; then
    if [ -n "$lt_prefix" ] && [[ "$lt_prefix" == [A-Za-z]:* ]]; then
        lt_prefix="$(cygpath -u "$lt_prefix")"
    fi
fi

# ---------------------------------------------------------------------------
# Runtime dependency collection
# ---------------------------------------------------------------------------

search_path="$profile_dir"
if [ -n "$lt_prefix" ]; then
    if [ "$os" = windows ]; then
        search_path="$search_path:$lt_prefix/bin"
    else
        search_path="$search_path:$lt_prefix/lib:$lt_prefix/lib64"
    fi
fi
if [ -n "${NODESTONE_PACKAGE_LIB_DIRS:-}" ]; then
    search_path="$search_path:$NODESTONE_PACKAGE_LIB_DIRS"
fi
if [ "$os" = linux ]; then
    export LD_LIBRARY_PATH="$search_path${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
elif [ "$os" = macos ]; then
    export DYLD_LIBRARY_PATH="$search_path${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}"
fi

copy_windows_closure() {
    local source="$1" dest="$2" skip_jvm="${3:-0}" line dep resolved base lower lowerpath
    mkdir -p "$dest"
    while IFS= read -r line; do
        case "$line" in *"=>"*) ;; *) continue ;; esac
        dep="${line#*=> }"
        dep="${dep%% *}"
        [ "$dep" = "not found" ] || [ -z "$dep" ] && continue
        dep="${dep//\\//}"
        if [[ "$dep" == [A-Za-z]:/* ]]; then
            resolved="$(cygpath -u "$dep")"
        else
            resolved="$dep"
        fi
        resolved="${resolved%$'\r'}"
        base="${resolved##*/}"
        lower="$(printf '%s' "$base" | tr '[:upper:]' '[:lower:]')"
        case "$lower" in
            api-ms-win-*|ucrtbase.dll|msvcrt.dll|kernel32.dll|kernelbase.dll|ntdll.dll|\
            user32.dll|advapi32.dll|gdi32.dll|shell32.dll|ole32.dll|oleaut32.dll|\
            ws2_32.dll|bcrypt.dll|bcryptprimitives.dll|crypt32.dll|secur32.dll|\
            ncrypt.dll|iphlpapi.dll|mswsock.dll|winmm.dll|userenv.dll|ktmw32.dll|\
            rpcrt4.dll|combase.dll|shlwapi.dll|version.dll|psapi.dll|dbghelp.dll|\
            winhttp.dll|wininet.dll|setupapi.dll|cfgmgr32.dll|powrprof.dll|\
            devobj.dll|wintrust.dll)
                continue
                ;;
            nodestone.dll|nodestone_jni.dll)
                continue
                ;;
            jvm.dll|jawt.dll)
                if [ "$skip_jvm" = 1 ]; then continue; fi
                ;;
        esac
        lowerpath="$(printf '%s' "$resolved" | tr '[:upper:]' '[:lower:]')"
        case "$lowerpath" in */windows/*|*/windows) continue ;; esac
        if [ -f "$resolved" ] && [ "$base" != "$(basename "$source")" ]; then
            cp -L "$resolved" "$dest/$base"
        fi
    done < <(PATH="$search_path:$PATH" ldd "$source" 2>/dev/null || true)
}

copy_linux_closure() {
    local source="$1" dest="$2" skip_jvm="${3:-0}" line dep base lower
    mkdir -p "$dest"
    while IFS= read -r line; do
        dep="$(printf '%s\n' "$line" | sed -n 's/^[[:space:]]*[^ ]* => \(\/[^ ]*\).*/\1/p')"
        [ -z "$dep" ] && continue
        base="${dep##*/}"
        lower="$(printf '%s' "$base" | tr '[:upper:]' '[:lower:]')"
        case "$lower" in
            libc.so*|libm.so*|libdl.so*|libpthread.so*|librt.so*|ld-linux*|linux-vdso*|libresolv.so*|libutil.so*)
                continue
                ;;
            libnodestone.so*|libnodestone_jni.so*)
                continue
                ;;
            libjvm.so*|libjawt.so*)
                if [ "$skip_jvm" = 1 ]; then continue; fi
                ;;
        esac
        if [ -f "$dep" ] && [ "$base" != "$(basename "$source")" ]; then
            cp -L "$dep" "$dest/$base"
        fi
    done < <(ldd "$source" 2>/dev/null || true)
}

resolve_mac_dependency() {
    local dep="$1" base cand dir
    base="${dep##*/}"
    [ -f "$dep" ] && { printf '%s\n' "$dep"; return; }
    case "$dep" in
        @rpath/*)
            for dir in ${NODESTONE_PACKAGE_LIB_DIRS//:/ } $lt_prefix/lib $lt_prefix/lib64 "$(dirname "$dep")"; do
                cand="$dir/$base"
                [ -f "$cand" ] && { printf '%s\n' "$cand"; return; }
            done
            ;;
        @loader_path/*)
            cand="$(dirname "$dep" 2>/dev/null)/$base"
            [ -f "$cand" ] && { printf '%s\n' "$cand"; return; }
            ;;
    esac
}

copy_mac_closure() {
    local source="$1" dest="$2" skip_jvm="${3:-0}" file dep base lower resolved
    local -a queue
    mkdir -p "$dest"
    queue=("$source")
    while [ "${#queue[@]}" -gt 0 ]; do
        file="${queue[0]}"
        queue=("${queue[@]:1}")
        while IFS= read -r dep; do
            [ -z "$dep" ] && continue
            base="${dep##*/}"
            lower="$(printf '%s' "$base" | tr '[:upper:]' '[:lower:]')"
            case "$base" in
                libSystem.B.dylib|libc++.1.dylib|libobjc.A.dylib|libc.dylib|libnodestone*.dylib) continue ;;
            esac
            case "$lower" in
                libjvm.dylib|libjawt.dylib)
                    if [ "$skip_jvm" = 1 ]; then continue; fi
                    ;;
            esac
            case "$dep" in
                /usr/lib/*|/System/*) continue ;;
            esac
            resolved="$(resolve_mac_dependency "$dep" || true)"
            [ -z "$resolved" ] && continue
            if [ "$base" != "$(basename "$source")" ] && [ ! -f "$dest/$base" ]; then
                cp -L "$resolved" "$dest/$base"
                queue+=("$dest/$base")
            fi
        done < <(otool -L "$file" 2>/dev/null | awk 'NR>1 {print $1}')
    done
}

copy_runtime_closure() {
    local source="$1" dest="$2" skip_jvm="${3:-0}"
    case "$os" in
        windows) copy_windows_closure "$source" "$dest" "$skip_jvm" ;;
        linux) copy_linux_closure "$source" "$dest" "$skip_jvm" ;;
        macos) copy_mac_closure "$source" "$dest" "$skip_jvm" ;;
    esac
}

# On Windows the engine build script stages every runtime DLL next to the
# cdylib. Copying that known-closed set avoids relying on ldd's PATH lookup
# for DLLs loaded from a staging directory.
copy_windows_profile_dlls() {
    local dest="$1" file base lower
    mkdir -p "$dest"
    for file in "$profile_dir"/*.dll; do
        [ -f "$file" ] || continue
        base="${file##*/}"
        lower="$(printf '%s' "$base" | tr '[:upper:]' '[:lower:]')"
        case "$lower" in
            jvm.dll|jawt.dll) continue ;;
            nodestone*.dll) continue ;;
        esac
        cp -L "$file" "$dest/$base"
    done
}

# Install the Cargo-built C ABI library under its packaged name. On Linux and
# macOS the real file carries the ABI-versioned filename and the unversioned
# linker/dependency name is a symlink next to it; Windows uses the DLL as-is.
install_native_library() {
    local dest="$1" src="$profile_dir/$cargo_native"
    if [ ! -f "$src" ]; then
        echo "missing built library: $src" >&2
        exit 1
    fi
    mkdir -p "$dest"
    cp "$src" "$dest/$native_file"
    if [ -n "$native_link" ]; then
        ln -s "$native_file" "$dest/$native_link"
    fi
}

# Strip local/debug symbols from packaged shared libraries (never from the
# Windows import library or managed assemblies). Failures are non-fatal so a
# toolchain without a matching strip still produces a working archive.
strip_one() {
    local file="$1" strip_bin="${STRIP:-strip}"
    if ! command -v "$strip_bin" >/dev/null 2>&1; then
        return 0
    fi
    case "$os" in
        windows)
            "$strip_bin" -s "$file" 2>/dev/null || true
            ;;
        linux)
            "$strip_bin" --strip-unneeded "$file" 2>/dev/null || true
            ;;
        macos)
            "$strip_bin" -x "$file" 2>/dev/null || true
            ;;
    esac
}

strip_runtime_libs() {
    local dir="$1" file
    [ -d "$dir" ] || return 0
    case "$os" in
        windows)
            for file in "$dir"/*.dll; do
                [ -f "$file" ] && [ ! -L "$file" ] || continue
                strip_one "$file"
            done
            ;;
        linux)
            for file in "$dir"/*.so "$dir"/*.so.*; do
                [ -f "$file" ] && [ ! -L "$file" ] || continue
                strip_one "$file"
            done
            ;;
        macos)
            for file in "$dir"/*.dylib; do
                [ -f "$file" ] && [ ! -L "$file" ] || continue
                strip_one "$file"
            done
            ;;
    esac
}

# Patch relative load paths after all files are in one directory. Linux sets
# the ABI-versioned SONAME on the real C ABI library and an $ORIGIN RPATH on
# every shared object; macOS sets the install name on the real C ABI library
# and rewrites dependencies present in the same directory to @loader_path.
fix_runtime_paths() {
    local dir="$1" file dep base needed
    case "$os" in
        linux)
            if ! command -v patchelf >/dev/null 2>&1; then
                echo "patchelf is required for Linux packaging" >&2
                exit 1
            fi
            for file in "$dir"/*.so "$dir"/*.so.*; do
                [ -f "$file" ] || continue
                [ -L "$file" ] && continue
                if [ "$(basename "$file")" = "$native_file" ]; then
                    patchelf --set-soname "$native_file" "$file"
                fi
                patchelf --set-rpath '$ORIGIN' "$file" 2>/dev/null || true
                needed="$(patchelf --print-needed "$file" 2>/dev/null || true)"
                while IFS= read -r dep; do
                    [ -z "$dep" ] && continue
                    base="${dep##*/}"
                    if [ -e "$dir/$base" ] && [ "$dep" != "$base" ]; then
                        patchelf --replace-needed "$dep" "$base" "$file" 2>/dev/null || true
                    fi
                done <<< "$needed"
            done
            ;;
        macos)
            for file in "$dir"/*.dylib; do
                [ -f "$file" ] || continue
                [ -L "$file" ] && continue
                if [ "$(basename "$file")" = "$native_file" ]; then
                    install_name_tool -id "@rpath/$native_file" "$file"
                fi
                needed="$(otool -L "$file" 2>/dev/null | awk 'NR>1 {print $1}')"
                while IFS= read -r dep; do
                    [ -z "$dep" ] && continue
                    base="${dep##*/}"
                    [ "$base" = "$(basename "$file")" ] && continue
                    if [ -e "$dir/$base" ] && [ "$dep" != "@loader_path/$base" ]; then
                        install_name_tool -change "$dep" "@loader_path/$base" "$file" 2>/dev/null || true
                    fi
                done <<< "$needed"
            done
            ;;
    esac
}

# Stripping or install_name_tool invalidates the linker's ad-hoc signature on
# arm64 macOS; re-sign the modified copies ad hoc before archiving.
adhoc_sign_dir() {
    local dir="$1" file
    if ! command -v codesign >/dev/null 2>&1; then
        return 0
    fi
    for file in "$dir"/*.dylib; do
        [ -f "$file" ] || continue
        [ -L "$file" ] && continue
        codesign --force --sign - "$file"
    done
}

finalize_runtime_libs() {
    local dir="$1"
    strip_runtime_libs "$dir"
    fix_runtime_paths "$dir"
    if [ "$os" = macos ]; then
        adhoc_sign_dir "$dir"
    fi
}

copy_license() {
    if [ -f "$license" ]; then
        cp "$license" "$1/LICENSE"
    fi
}

append_metadata_readme() {
    cat >> "$1/README.md" <<'EOF'

## 发布元数据与合规文件

本包还包含以下发布元数据与合规文件：

- `sbom.cdx.json`：CycloneDX 1.5 JSON 软件物料清单，列出 SDK、Cargo.lock 中的 Rust 依赖、锁定的 libtorrent 以及随包原生库及其 SHA-256。
- `THIRD-PARTY-NOTICES.txt`：随包第三方组件声明与许可证表达式。
- `licenses/`：声明中引用的许可证文本。
- `native.json`：确定性包清单，记录 SDK 版本/提交/标签、ABI/NCP 版本、工具链、libtorrent 固定信息、SBOM 与声明摘要，以及包内全部文件的 SHA-256。
- `sha256sums.txt`：包内全部文件（不含自身）的 SHA-256 校验和；Linux/Windows 可用 `sha256sum -c sha256sums.txt`，macOS 可用 `shasum -a 256 -c sha256sums.txt` 校验。
EOF
}

generate_metadata() {
    local stage_win root_win pin_win cargo_home cargo_cand registry_root
    local spec name file brew_prefix client_os
    local lt_version_override="" lt_version_num_override=""
    local lt_version_revision_override="" lt_header lt_major lt_minor lt_tiny
    local lt_revision_raw
    local -a pin_args registry_args workflow_args license_args tag_args
    local -a toolchain_args builder_args
    stage_win="$(py_path "$stage")"
    root_win="$(py_path "$root")"

    if [ -n "$pin_json" ] && [ -f "$pin_json" ]; then
        pin_win="$(py_path "$pin_json")"
        pin_args=(--pin-json "$pin_win")
    else
        pin_args=(--pin-lock "$root_win/cmake/libtorrent-ns.lock")
        # The lock file records the commit only; derive version fields from
        # the installed development headers when a local prefix is present.
        if [ -n "$lt_prefix" ] && [ -f "$lt_prefix/include/libtorrent/version.hpp" ]; then
            lt_header="$lt_prefix/include/libtorrent/version.hpp"
            lt_version_override="$(sed -n 's/^[[:space:]]*#[[:space:]]*define[[:space:]][[:space:]]*LIBTORRENT_VERSION[[:space:]][[:space:]]*"\([^"]*\)".*/\1/p' "$lt_header" | head -n 1)"
            lt_version_num_override="$(sed -n 's/^[[:space:]]*#[[:space:]]*define[[:space:]][[:space:]]*LIBTORRENT_VERSION_NUM[[:space:]][[:space:]]*\([0-9][0-9]*\).*/\1/p' "$lt_header" | head -n 1)"
            lt_revision_raw="$(sed -n 's/^[[:space:]]*#[[:space:]]*define[[:space:]][[:space:]]*LIBTORRENT_REVISION[[:space:]][[:space:]]*"\([^"]*\)".*/\1/p' "$lt_header" | head -n 1)"
            lt_version_revision_override="${lt_revision_raw#0x}"
            if [ -z "$lt_version_override" ] || [ -z "$lt_version_num_override" ]; then
                lt_major="$(sed -n 's/^[[:space:]]*#[[:space:]]*define[[:space:]][[:space:]]*LIBTORRENT_VERSION_MAJOR[[:space:]][[:space:]]*\([0-9][0-9]*\).*/\1/p' "$lt_header" | head -n 1)"
                lt_minor="$(sed -n 's/^[[:space:]]*#[[:space:]]*define[[:space:]][[:space:]]*LIBTORRENT_VERSION_MINOR[[:space:]][[:space:]]*\([0-9][0-9]*\).*/\1/p' "$lt_header" | head -n 1)"
                lt_tiny="$(sed -n 's/^[[:space:]]*#[[:space:]]*define[[:space:]][[:space:]]*LIBTORRENT_VERSION_TINY[[:space:]][[:space:]]*\([0-9][0-9]*\).*/\1/p' "$lt_header" | head -n 1)"
                if [ -n "$lt_major" ] && [ -n "$lt_minor" ] && [ -n "$lt_tiny" ]; then
                    if [ -z "$lt_version_override" ]; then
                        lt_version_override="${lt_major}.${lt_minor}.${lt_tiny}"
                    fi
                    if [ -z "$lt_version_num_override" ]; then
                        lt_version_num_override="$((lt_major * 10000 + lt_minor * 100 + lt_tiny))"
                    fi
                fi
            fi
            if [ -n "$lt_version_override" ]; then
                pin_args+=(--libtorrent-version "$lt_version_override")
            fi
            if [ -n "$lt_version_num_override" ]; then
                pin_args+=(--libtorrent-version-num "$lt_version_num_override")
            fi
            if [ -n "$lt_version_revision_override" ]; then
                pin_args+=(--libtorrent-version-revision "$lt_version_revision_override")
            fi
        fi
    fi

    workflow_args=()
    if [ -n "${GITHUB_WORKFLOW_REF:-}" ]; then
        workflow_args+=(--workflow-ref "$GITHUB_WORKFLOW_REF")
    fi
    if [ -n "${ImageOS:-}" ]; then
        workflow_args+=(--runner-image "$ImageOS")
    fi

    registry_args=()
    local -a cargo_candidates
    cargo_candidates=()
    [ -n "${CARGO_HOME:-}" ] && cargo_candidates+=("$CARGO_HOME")
    [ -n "${HOME:-}" ] && cargo_candidates+=("$HOME/.cargo")
    [ -n "${USERPROFILE:-}" ] && cargo_candidates+=("$USERPROFILE/.cargo")
    for cargo_cand in ${cargo_candidates[@]+"${cargo_candidates[@]}"}; do
        if [ "$os" = windows ] && [[ "$cargo_cand" == [A-Za-z]:* ]]; then
            cargo_cand="$(cygpath -u "$cargo_cand")"
        fi
        if [ -d "$cargo_cand/registry/src" ]; then
            registry_root="$(py_path "$cargo_cand/registry/src")"
            registry_args=(--cargo-registry "$registry_root")
            break
        fi
    done

    tag_args=()
    if [ -n "$sdk_tag" ]; then
        tag_args=(--sdk-tag "$sdk_tag")
    fi

    "$python_cmd" "$script_dir/gen-sbom.py" \
        --bundle-dir "$stage_win" \
        --out "$(py_path "$stage/sbom.cdx.json")" \
        --name nodestone-sdk \
        --sdk-version "$version" \
        --sdk-commit "$sdk_commit" \
        --target "${os}-${arch}" \
        --abi "$abi_version" \
        --ncp-version "$ncp_version" \
        --cargo-lock "$(py_path "$root/Cargo.lock")" \
        --cargo-toml "$(py_path "$root/Cargo.toml")" \
        --repo-root "$root_win" \
        ${pin_args[@]+"${pin_args[@]}"} \
        ${registry_args[@]+"${registry_args[@]}"} \
        ${workflow_args[@]+"${workflow_args[@]}"} \
        --source-date-epoch "$source_date_epoch"

    license_args=()
    for spec in "libtorrent:libtorrent-LICENSE.txt" "boost:boost-LICENSE.txt" \
        "zlib:zlib-LICENSE.txt" "sqlite:sqlite-LICENSE.txt" \
        "nlohmann-json:nlohmann-json-LICENSE.txt" "openssl:openssl-LICENSE.txt"; do
        name="${spec%%:*}"
        file="$root/third_party/licenses/${spec#*:}"
        if [ -f "$file" ]; then
            license_args+=(--license-file "$name=$(py_path "$file")")
        fi
    done
    license_args+=(--license-root "$(py_path "$root/third_party/licenses")")
    local license_seen=" $root/third_party/licenses " extra_dir toolchain_dir
    local -a toolchain_dirs=()
    if [ -n "${NODESTONE_TOOLCHAIN_ROOT:-}" ]; then
        toolchain_dirs+=("$NODESTONE_TOOLCHAIN_ROOT")
    fi
    for toolchain_dir in "$root/_toolchain" "$root/../_toolchain" "$PWD/_toolchain"; do
        if [ -d "$toolchain_dir" ]; then
            toolchain_dirs+=("$toolchain_dir")
        fi
    done
    for toolchain_dir in ${toolchain_dirs[@]+"${toolchain_dirs[@]}"}; do
        if [ "$os" = windows ] && [[ "$toolchain_dir" == [A-Za-z]:* ]]; then
            toolchain_dir="$(cygpath -u "$toolchain_dir")"
        fi
        for extra_dir in "$toolchain_dir" "$toolchain_dir"/* "$toolchain_dir"/*/*; do
            [ -d "$extra_dir/share/licenses" ] || continue
            extra_dir="$extra_dir/share/licenses"
            case "$license_seen" in
                *" $extra_dir "*) continue ;;
            esac
            license_seen="$license_seen$extra_dir "
            license_args+=(--license-root "$(py_path "$extra_dir")")
        done
    done
    for extra_dir in "${lt_prefix:-}" "${NODESTONE_BOOST_PREFIX:-}" "${NODESTONE_OPENSSL_PREFIX:-}"; do
        [ -n "$extra_dir" ] || continue
        if [ "$os" = windows ] && [[ "$extra_dir" == [A-Za-z]:* ]]; then
            extra_dir="$(cygpath -u "$extra_dir")"
        fi
        if [ -d "$extra_dir/share/licenses" ]; then
            case "$license_seen" in
                *" $extra_dir/share/licenses "*) ;;
                *)
                    license_seen="$license_seen$extra_dir/share/licenses "
                    license_args+=(--license-root "$(py_path "$extra_dir/share/licenses")")
                    ;;
            esac
        fi
    done
    case "$os" in
        windows)
            for file in "${MINGW_PREFIX:-/ucrt64}/share/licenses" \
                "/ucrt64/share/licenses" "/usr/share/licenses"; do
                if [ -d "$file" ]; then
                    license_args+=(--license-root "$(py_path "$file")")
                fi
            done
            ;;
        linux)
            for file in /usr/share/doc /usr/share/licenses; do
                if [ -d "$file" ]; then
                    license_args+=(--license-root "$(py_path "$file")")
                fi
            done
            ;;
        macos)
            brew_prefix=""
            if command -v brew >/dev/null 2>&1; then
                brew_prefix="$(brew --prefix 2>/dev/null || true)"
            fi
            if [ -n "$brew_prefix" ]; then
                for file in "$brew_prefix/share/licenses" "$brew_prefix/Cellar"; do
                    if [ -d "$file" ]; then
                        license_args+=(--license-root "$(py_path "$file")")
                    fi
                done
            fi
            if [ -d /usr/share/doc ]; then
                license_args+=(--license-root "/usr/share/doc")
            fi
            ;;
    esac

    "$python_cmd" "$script_dir/gen-third-party-notices.py" \
        --sbom "$stage_win/sbom.cdx.json" \
        --out "$stage_win/THIRD-PARTY-NOTICES.txt" \
        --licenses-dir "$stage_win/licenses" \
        --product "NodeStone SDK" \
        --version "$version" \
        --commit "$sdk_commit" \
        --source-date-epoch "$source_date_epoch" \
        ${registry_args[@]+"${registry_args[@]}"} \
        ${license_args[@]+"${license_args[@]}"}

    toolchain_args=(
        --toolchain "rustc=$(tool_version rustc --version)"
        --toolchain "cargo=$(tool_version cargo --version)"
        --toolchain "python=$(tool_version "$python_cmd" --version)"
    )
    builder_args=(
        --builder "ci=${CI:-false}"
        --builder "os=$os"
        --builder "arch=$arch"
    )
    if [ -n "${GITHUB_WORKFLOW_REF:-}" ]; then
        builder_args+=(--builder "workflow_ref=$GITHUB_WORKFLOW_REF")
    fi
    if [ -n "${ImageOS:-}" ]; then
        builder_args+=(--builder "runner_image=$ImageOS")
    fi

    "$python_cmd" "$script_dir/gen-native-json.py" \
        --bundle-dir "$stage_win" \
        --out "$stage_win/native.json" \
        --checksums-out "$stage_win/sha256sums.txt" \
        --name nodestone-sdk \
        --sdk-version "$version" \
        --sdk-commit "$sdk_commit" \
        --sdk-tree-dirty "$sdk_tree_dirty" \
        --target "${os}-${arch}" \
        --abi "$abi_version" \
        --ncp-version "$ncp_version" \
        --trim-level "${NODESTONE_TRIM_LEVEL:-0}" \
        --repo-root "$root_win" \
        --source-date-epoch "$source_date_epoch" \
        ${pin_args[@]+"${pin_args[@]}"} \
        ${tag_args[@]+"${tag_args[@]}"} \
        ${toolchain_args[@]+"${toolchain_args[@]}"} \
        ${builder_args[@]+"${builder_args[@]}"} \
        ${workflow_args[@]+"${workflow_args[@]}"}
}

write_native_readme() {
    cat > "$1/README.md" <<EOF
# NodeStone SDK ${version} native (${os}-${arch})

本包包含 ABI 0 的 C 库 \`nodestone\` 与头文件：

- 头文件：\`include/nodestone/nodestone.h\`
- Windows：\`bin/nodestone.dll\`、运行时依赖 DLL、MinGW/clang 导入库 \`lib/libnodestone.dll.a\`、MSVC 导入库 \`lib/nodestone.lib\`
- Linux：\`lib/libnodestone.so.0\`（SONAME \`libnodestone.so.0\`）、符号链接 \`lib/libnodestone.so\` 及其运行时依赖
- macOS：\`lib/libnodestone.0.dylib\`（install name \`@rpath/libnodestone.0.dylib\`）、符号链接 \`lib/libnodestone.dylib\` 及其运行时依赖

使用方式：

- Windows：把 \`bin\` 加入 \`PATH\`，编译时包含 \`include\`；MinGW/clang 链接 \`lib/libnodestone.dll.a\`，MSVC 链接 \`lib/nodestone.lib\`。
- Linux：直接链接 \`-Llib -lnodestone\`；库已设置 \`\$ORIGIN\` RPATH，加载其同目录依赖。
- macOS：链接 \`lib/libnodestone.dylib\`；库使用 \`@loader_path\` 引用同目录依赖。
- 运行时让加载器找到核心库：Linux 设置 \`LD_LIBRARY_PATH\` 指向 \`lib/\`（或在链接可执行文件时加 \`-Wl,-rpath,<lib 目录>\`），macOS 用 \`DYLD_LIBRARY_PATH\`，Windows 把 \`bin\` 加入 \`PATH\`。核心库自己用 RPATH/\`@loader_path\` 找同目录依赖。
- 其他语言：Java 绑定使用 JNI 库 \`nodestone_jni\`，.NET 绑定按 P/Invoke 名 \`nodestone\` 加载原生库。

验证：用 C11 编译器编译并运行一个调用 \`nodestone_*\` 的小程序；接口声明与 ABI 版本见
\`include/nodestone/nodestone.h\`。完整文档见仓库 \`docs/\` 目录。
本包由 CI 从同一版本 \`${version}\` 构建并打包。
EOF
}

archive_stage() {
    local name="$1" dest
    dest="$out_dir/$name.$archive_ext"
    rm -f "$dest" "$dest.sha256"
    "$python_cmd" "$script_dir/pack.py" \
        --root "$(py_path "$stage")" \
        --out "$(py_path "$dest")" \
        --format "$archive_ext" \
        --epoch "$source_date_epoch"
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$out_dir" && sha256sum "$name.$archive_ext" > "$name.$archive_ext.sha256")
    elif command -v shasum >/dev/null 2>&1; then
        (cd "$out_dir" && shasum -a 256 "$name.$archive_ext" > "$name.$archive_ext.sha256")
    else
        "$python_cmd" -c 'import hashlib, os, sys; p, out = sys.argv[1], sys.argv[2]; h = hashlib.sha256(); f = open(p, "rb"); [h.update(c) for c in iter(lambda: f.read(1 << 20), b"")]; f.close(); open(out, "w", encoding="utf-8", newline="\n").write("%s  %s\n" % (h.hexdigest(), os.path.basename(p)))' \
            "$(py_path "$dest")" "$(py_path "$dest.sha256")"
    fi
    echo "packaged: $dest"
}

case "$kind" in
    native)
        if [ "$os" = windows ]; then
            mkdir -p "$stage/bin" "$stage/lib" "$stage/include"
            install_native_library "$stage/bin"
            copy_windows_profile_dlls "$stage/bin"
            if [ ! -f "$profile_dir/$import_lib" ]; then
                echo "missing import library: $profile_dir/$import_lib" >&2
                exit 1
            fi
            cp "$profile_dir/$import_lib" "$stage/lib/$import_lib"
            if [ -z "${NODESTONE_MSVC_IMPORT_LIB:-}" ]; then
                echo "NODESTONE_MSVC_IMPORT_LIB is required for Windows native packages" >&2
                exit 1
            fi
            if [ ! -f "$NODESTONE_MSVC_IMPORT_LIB" ]; then
                echo "missing MSVC import library: $NODESTONE_MSVC_IMPORT_LIB" >&2
                exit 1
            fi
            cp "$NODESTONE_MSVC_IMPORT_LIB" "$stage/lib/nodestone.lib"
            finalize_runtime_libs "$stage/bin"
        else
            mkdir -p "$stage/lib" "$stage/include"
            install_native_library "$stage/lib"
            copy_runtime_closure "$stage/lib/$native_file" "$stage/lib"
            finalize_runtime_libs "$stage/lib"
        fi
        if [ ! -f "$include_root/nodestone/nodestone.h" ]; then
            echo "missing C ABI header: $include_root/nodestone/nodestone.h" >&2
            exit 1
        fi
        cp -R "$include_root/nodestone" "$stage/include/nodestone"
        copy_license "$stage"
        write_native_readme "$stage"
        append_metadata_readme "$stage"
        generate_metadata
        archive_stage "nodestone-sdk-native-${version}-${os}-${arch}"
        ;;

    java)
        [ -n "${JAVA_JNI_LIB:-}" ] || { echo "JAVA_JNI_LIB is required" >&2; exit 1; }
        [ -n "${JAVA_JAR:-}" ] || { echo "JAVA_JAR is required" >&2; exit 1; }
        [ -f "$JAVA_JNI_LIB" ] || { echo "missing JAVA_JNI_LIB: $JAVA_JNI_LIB" >&2; exit 1; }
        [ -f "$JAVA_JAR" ] || { echo "missing JAVA_JAR: $JAVA_JAR" >&2; exit 1; }
        jni_file="$(basename "$JAVA_JNI_LIB")"
        if [ "$jni_file" != "$jni_name" ]; then
            echo "unexpected JNI library name: $jni_file (expected $jni_name)" >&2
            exit 1
        fi
        cp "$JAVA_JAR" "$stage/nodestone-sdk-${version}.jar"
        cp "$JAVA_JNI_LIB" "$stage/$jni_file"
        install_native_library "$stage"
        if [ "$os" = windows ]; then
            copy_windows_profile_dlls "$stage"
        else
            copy_runtime_closure "$stage/$jni_file" "$stage" 1
            copy_runtime_closure "$stage/$native_file" "$stage"
        fi
        finalize_runtime_libs "$stage"
        copy_license "$stage"
        cat > "$stage/README.md" <<EOF
# NodeStone SDK ${version} Java binding (${os}-${arch})

- \`nodestone-sdk-${version}.jar\`：Java 类库
- 同目录的 \`$jni_file\`：JNI 原生库
- C ABI 库 \`nodestone\`（${native_layout}），以及同目录的运行时依赖库

把 jar 与所有原生库放在同一目录，然后：

\`\`\`sh
java -cp nodestone-sdk-${version}.jar${java_sep}your-app.jar ...
\`\`\`

若启动器把原生库放在别处，可用系统属性显式指定 JNI 库：
\`-Dnodestone.jni.path=/absolute/path/to/$jni_file\`。
Windows 需要让同目录的运行时 DLL 可被加载（把该目录加入 \`PATH\`）。
OpenJDK 17 或更新版本；需要 JDK/JRE 自带 JVM 动态库。
接口声明与 ABI 版本见仓库 \`include/nodestone/nodestone.h\`（ABI 0）和 \`bindings/java/README.md\`。
EOF
        append_metadata_readme "$stage"
        generate_metadata
        archive_stage "nodestone-sdk-java-${version}-${os}-${arch}"
        ;;

    dotnet)
        [ -n "${DOTNET_DLL:-}" ] || { echo "DOTNET_DLL is required" >&2; exit 1; }
        [ -f "$DOTNET_DLL" ] || { echo "missing DOTNET_DLL: $DOTNET_DLL" >&2; exit 1; }
        mkdir -p "$stage/lib/netstandard2.0" "$stage/bin"
        cp "$DOTNET_DLL" "$stage/lib/netstandard2.0/Nodestone.Sdk.dll"
        install_native_library "$stage/bin"
        if [ "$os" = windows ]; then
            copy_windows_profile_dlls "$stage/bin"
        else
            copy_runtime_closure "$stage/bin/$native_file" "$stage/bin"
        fi
        finalize_runtime_libs "$stage/bin"
        copy_license "$stage"
        cat > "$stage/README.md" <<EOF
# NodeStone SDK ${version} .NET binding (${os}-${arch})

- \`lib/netstandard2.0/Nodestone.Sdk.dll\`：.NET Standard 2.0 托管程序集
- \`bin/\`：C ABI 原生库 \`nodestone\`（${native_layout}），以及运行时依赖库

引用 \`Nodestone.Sdk.dll\`。原生库按 P/Invoke 名 \`nodestone\` 解析：
把所有 \`bin/\` 中的文件复制到应用输出目录，或者设置 \`NATIVE_DLL_SEARCH_DIRECTORIES\` 指向 \`bin/\`（Linux 也可用 \`LD_LIBRARY_PATH\`，macOS 用 \`DYLD_LIBRARY_PATH\`，Windows 用 \`PATH\`）。
需要 .NET Framework 4.7.2+ 或 .NET 6+。
接口声明与 ABI 版本见仓库 \`include/nodestone/nodestone.h\`（ABI 0）和 \`bindings/dotnet/README.md\`。
EOF
        append_metadata_readme "$stage"
        generate_metadata
        archive_stage "nodestone-sdk-dotnet-${version}-${os}-${arch}"
        ;;

    *)
        echo "unknown package kind: $kind" >&2
        exit 2
        ;;
esac
