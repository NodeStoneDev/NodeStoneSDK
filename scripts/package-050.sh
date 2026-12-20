#!/usr/bin/env bash
# Package NodeStone SDK 0.5 release artifacts from an existing cargo build.
#
# Usage:
#   scripts/package-050.sh native <version> [dist-dir]
#   scripts/package-050.sh java   <version> [dist-dir]
#   scripts/package-050.sh dotnet <version> [dist-dir]
#
# Inputs (environment):
#   NODESTONE_TARGET_DIR   cargo profile directory (default: <repo>/target/release)
#   NODESTONE_LIBTORRENT_PREFIX  installed libtorrent prefix for dependency lookup
#   NODESTONE_PACKAGE_LIB_DIRS   additional colon-separated library directories
#   JAVA_JNI_LIB / JAVA_JAR      required for `java`
#   DOTNET_DLL                   required for `dotnet`
#
# The script only packages files already built by the release workflow; it never
# runs cargo or compiles anything itself.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"
kind="${1:-}"
version="${2:-}"
out_dir="${3:-$root/dist}"
profile_dir="${NODESTONE_TARGET_DIR:-$root/target/release}"
lt_prefix="${NODESTONE_LIBTORRENT_PREFIX:-}"

if [ -z "$kind" ] || [ -z "$version" ]; then
    echo "usage: $0 {native|java|dotnet} <version> [dist-dir]" >&2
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

write_native_readme() {
    cat > "$1/README.md" <<EOF
# NodeStone SDK ${version} native (${os}-${arch})

本包包含 ABI 0 的 C 库 \`nodestone\` 与头文件：

- 头文件：\`include/nodestone/nodestone.h\`
- Windows：\`bin/nodestone.dll\`、运行时依赖 DLL、导入库 \`lib/libnodestone.dll.a\`
- Linux：\`lib/libnodestone.so.0\`（SONAME \`libnodestone.so.0\`）、符号链接 \`lib/libnodestone.so\` 及其运行时依赖
- macOS：\`lib/libnodestone.0.dylib\`（install name \`@rpath/libnodestone.0.dylib\`）、符号链接 \`lib/libnodestone.dylib\` 及其运行时依赖

使用方式：

- Windows：把 \`bin\` 加入 \`PATH\`，编译时包含 \`include\` 并链接 \`lib/libnodestone.dll.a\`。
- Linux：直接链接 \`-Llib -lnodestone\`；库已设置 \`\$ORIGIN\` RPATH，加载其同目录依赖。
- macOS：链接 \`lib/libnodestone.dylib\`；库使用 \`@loader_path\` 引用同目录依赖。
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
    case "$os" in
        windows)
            if command -v zip >/dev/null 2>&1; then
                (cd "$stage" && zip -9 -qr "$dest" .)
            else
                /c/Windows/System32/tar.exe -a -cf "$(cygpath -w "$dest")" \
                    -C "$(cygpath -w "$stage")" .
            fi
            ;;
        *)
            (cd "$stage" && COPYFILE_DISABLE=1 tar -cf - .) | gzip -9 -n > "$dest"
            ;;
    esac
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$out_dir" && sha256sum "$name.$archive_ext" > "$name.$archive_ext.sha256")
    else
        (cd "$out_dir" && shasum -a 256 "$name.$archive_ext" > "$name.$archive_ext.sha256")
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
把所有 \`bin/\` 中的文件复制到应用输出目录，或者把 \`bin\` 加入 \`PATH\`。
需要 .NET Framework 4.7.2+ 或 .NET 6+。
接口声明与 ABI 版本见仓库 \`include/nodestone/nodestone.h\`（ABI 0）和 \`bindings/dotnet/README.md\`。
EOF
        archive_stage "nodestone-sdk-dotnet-${version}-${os}-${arch}"
        ;;

    *)
        echo "unknown package kind: $kind" >&2
        exit 2
        ;;
esac
