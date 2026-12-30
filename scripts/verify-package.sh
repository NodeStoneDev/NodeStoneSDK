#!/usr/bin/env bash
# Verify the archives in a release dist directory before they are published.
#
# Usage: scripts/verify-package.sh <dist-dir>
#
# The release workflow runs this once per platform artifact. It checks archive
# integrity, package layout, the ABI-0 library/header identities, runtime
# dependency closure, release metadata (SBOM, notices, licenses, native.json,
# checksums) and that no pre-0.5 names or migration wording leaked in.
set -euo pipefail

dist="${1:-}"
if [ -z "$dist" ] || [ ! -d "$dist" ]; then
    echo "usage: $0 <dist-dir>" >&2
    exit 2
fi
dist="$(cd "$dist" && pwd)"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/nodestone-verify.XXXXXX")"
trap 'rm -rf "$work"' EXIT

fail() {
    echo "verify-package: FAIL: $*" >&2
    exit 1
}

if [ -n "${PYTHON:-}" ] && command -v "$PYTHON" >/dev/null 2>&1; then
    python_cmd="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    python_cmd=python3
elif command -v python >/dev/null 2>&1; then
    python_cmd=python
else
    fail "python 3 is required (set PYTHON to the interpreter)"
fi
"$python_cmd" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' ||
    fail "python 3.8 or newer is required (set PYTHON to the interpreter)"

py_path() {
    case "$(uname -s)" in
        MINGW*|MSYS*|CYGWIN*) cygpath -m "$1" 2>/dev/null || printf '%s\n' "$1" ;;
        *) printf '%s\n' "$1" ;;
    esac
}

sha256_check() {
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$dist" && sha256sum -c "$1")
    elif command -v shasum >/dev/null 2>&1; then
        (cd "$dist" && shasum -a 256 -c "$1")
    else
        "$python_cmd" - "$(py_path "$dist")" "$1" <<'PY'
import hashlib, os, sys
root, name = sys.argv[1], sys.argv[2]
try:
    lines = open(os.path.join(root, name), encoding="utf-8").read().splitlines()
except OSError as exc:
    raise SystemExit(str(exc))
if not lines:
    raise SystemExit(f"empty checksum file {name}")
for line in lines:
    digest, sep, rel = line.partition("  ")
    if not sep or len(digest) != 64 or not rel:
        raise SystemExit(f"bad checksum line in {name}: {line!r}")
    path = os.path.join(root, rel)
    if not os.path.isfile(path):
        raise SystemExit(f"missing file listed in {name}: {rel}")
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    if h.hexdigest() != digest:
        raise SystemExit(f"checksum mismatch for {rel}")
PY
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
        "$python_cmd" - "$(py_path "$1")" <<'PY'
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
            "$python_cmd" -m zipfile -e "$(py_path "$archive")" "$(py_path "$dest")"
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

check_metadata() {
    local dir="$1" os="$2" kind="$3" version="$4" arch="$5"
    "$python_cmd" - "$(py_path "$dir")" "$os" "$kind" "$version" "$arch" <<'PY'
import hashlib
import json
import os
import re
import sys

root, os_name, kind, version, arch = sys.argv[1:6]


def die(message):
    raise SystemExit("metadata: " + message)


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def check_rel(path, where):
    if not isinstance(path, str) or not path:
        die("%s has an empty path" % where)
    if path.startswith("/") or "\\" in path or path.endswith("/"):
        die("%s has an unsafe path %r" % (where, path))
    if any(part in ("", ".", "..") for part in path.split("/")):
        die("%s has an unsafe path %r" % (where, path))


required = [
    "README.md",
    "LICENSE",
    "sbom.cdx.json",
    "THIRD-PARTY-NOTICES.txt",
    "native.json",
    "sha256sums.txt",
]
for name in required:
    if not os.path.isfile(os.path.join(root, name)):
        die("missing required file %s in %s/%s package" % (name, os_name, kind))

readme = open(os.path.join(root, "README.md"), encoding="utf-8").read()
for marker in ("sbom.cdx.json", "THIRD-PARTY-NOTICES.txt", "licenses/",
               "native.json", "sha256sums.txt"):
    if marker not in readme:
        die("README.md does not document %s" % marker)
if not os.path.isdir(os.path.join(root, "licenses")):
    die("missing licenses/ directory")

# Collect every real file (symlinks included) in the bundle.
actual = {}
for base, dirs, files in os.walk(root, followlinks=False):
    dirs.sort()
    for name in sorted(files):
        full = os.path.join(base, name)
        rel = os.path.relpath(full, root).replace(os.sep, "/")
        if os.path.islink(full) and not os.path.exists(full):
            die("broken symlink in bundle: %s" % rel)
        actual[rel] = full

# --- sha256sums.txt -------------------------------------------------------
sums_text = open(os.path.join(root, "sha256sums.txt"), encoding="utf-8").read()
sums = {}
sums_order = []
for number, line in enumerate(sums_text.splitlines(), 1):
    match = re.match(r"^([0-9a-f]{64})  (.+)$", line)
    if not match:
        die("sha256sums.txt:%d has an invalid line" % number)
    digest, rel = match.groups()
    check_rel(rel, "sha256sums.txt")
    if rel in sums:
        die("sha256sums.txt lists %s twice" % rel)
    if rel == "sha256sums.txt":
        die("sha256sums.txt lists itself")
    if rel not in actual:
        die("sha256sums.txt lists missing file %s" % rel)
    real = sha256(actual[rel])
    if real != digest:
        die("sha256sums.txt hash mismatch for %s" % rel)
    sums[rel] = digest
    sums_order.append(rel)
expected_sums = set(actual) - {"sha256sums.txt"}
if set(sums) != expected_sums:
    missing = sorted(expected_sums - set(sums))[:5]
    extra = sorted(set(sums) - expected_sums)[:5]
    die("sha256sums.txt does not cover the bundle (missing=%s extra=%s)"
        % (missing, extra))
if sums_order != sorted(sums_order, key=lambda value: value.encode("utf-8")):
    die("sha256sums.txt is not sorted deterministically")

# --- native.json ----------------------------------------------------------
native_path = os.path.join(root, "native.json")
native = json.load(open(native_path, encoding="utf-8"))
for key in ("schema", "schema_version", "name", "target", "os", "arch",
            "sdk_version", "sdk_commit", "abi", "abi_version", "ncp_version",
            "libtorrent", "libtorrent_trim", "toolchain", "sbom", "notices", "checksums",
            "source_date_epoch", "built_utc", "files"):
    if key not in native:
        die("native.json missing field %s" % key)
if native["schema"] != "nodestone-native/3" or native["schema_version"] != 3:
    die("native.json has unexpected schema %r/%r"
        % (native["schema"], native["schema_version"]))
if native["target"] != "%s-%s" % (os_name, arch):
    die("native.json target %r does not match archive %s-%s"
        % (native["target"], os_name, arch))
if native["os"] != os_name or native["arch"] != arch:
    die("native.json os/arch do not match archive")
if native["sdk_version"] != version:
    die("native.json sdk_version %r does not match archive version %r"
        % (native["sdk_version"], version))
if not isinstance(native["sdk_commit"], str) or not re.fullmatch(
        r"[0-9a-f]{40}", native["sdk_commit"]):
    die("native.json sdk_commit is not a 40-hex commit")
if not isinstance(native["source_date_epoch"], int) or native["source_date_epoch"] < 0:
    die("native.json source_date_epoch is invalid")
if not isinstance(native["toolchain"], dict) or not native["toolchain"].get("rustc") \
        or not native["toolchain"].get("cargo"):
    die("native.json toolchain must record rustc and cargo")
libtorrent = native["libtorrent"]
if not isinstance(libtorrent, dict):
    die("native.json libtorrent must be an object")
if not isinstance(libtorrent.get("commit"), str) or not re.fullmatch(
        r"[0-9a-f]{40}", libtorrent["commit"]):
    die("native.json libtorrent.commit is not a 40-hex commit")
if not libtorrent.get("version") or not isinstance(
        libtorrent.get("fork_pending_patches"), list):
    die("native.json libtorrent pin fields are incomplete")
trim = native["libtorrent_trim"]
if not isinstance(trim, dict) or trim.get("level") not in (0, 1, 2) \
        or not isinstance(trim.get("macros"), list):
    die("native.json libtorrent_trim fields are incomplete")

file_rows = native["files"]
if not isinstance(file_rows, list) or not file_rows:
    die("native.json files must be a non-empty list")
native_files = {}
native_order = []
for row in file_rows:
    if not isinstance(row, dict):
        die("native.json files entry is not an object")
    rel = row.get("path")
    check_rel(rel, "native.json files")
    if rel in native_files:
        die("native.json lists %s twice" % rel)
    if rel in ("native.json", "sha256sums.txt"):
        die("native.json files must exclude %s" % rel)
    if rel not in actual:
        die("native.json lists missing file %s" % rel)
    if not isinstance(row.get("bytes"), int) or row["bytes"] != os.path.getsize(actual[rel]):
        die("native.json size mismatch for %s" % rel)
    if not isinstance(row.get("sha256"), str) or not re.fullmatch(
            r"[0-9a-f]{64}", row["sha256"]):
        die("native.json sha256 is invalid for %s" % rel)
    if row["sha256"] != sha256(actual[rel]):
        die("native.json hash mismatch for %s" % rel)
    if row.get("type") == "symlink":
        if not os.path.islink(actual[rel]):
            die("native.json marks %s as a symlink but it is not" % rel)
        if row.get("link_target") != os.readlink(actual[rel]):
            die("native.json link_target mismatch for %s" % rel)
    elif os.path.islink(actual[rel]):
        die("native.json does not mark symlink %s" % rel)
    native_files[rel] = row["sha256"]
    native_order.append(rel)
expected_native_files = set(actual) - {"native.json", "sha256sums.txt"}
if set(native_files) != expected_native_files:
    missing = sorted(expected_native_files - set(native_files))[:5]
    extra = sorted(set(native_files) - expected_native_files)[:5]
    die("native.json files do not match the bundle (missing=%s extra=%s)"
        % (missing, extra))
if native_order != sorted(native_order, key=lambda value: value.encode("utf-8")):
    die("native.json files are not sorted deterministically")

# --- SBOM -----------------------------------------------------------------
sbom_path = os.path.join(root, "sbom.cdx.json")
try:
    sbom = json.load(open(sbom_path, encoding="utf-8"))
except ValueError as exc:
    die("sbom.cdx.json is not valid JSON: %s" % exc)
if sbom.get("bomFormat") != "CycloneDX":
    die("sbom.cdx.json bomFormat is not CycloneDX")
if sbom.get("specVersion") not in ("1.4", "1.5"):
    die("sbom.cdx.json has unsupported specVersion %r" % sbom.get("specVersion"))
if sbom.get("version") != 1:
    die("sbom.cdx.json version must be 1")
if not str(sbom.get("serialNumber", "")).startswith("urn:uuid:"):
    die("sbom.cdx.json serialNumber is not a URN UUID")
metadata_component = (sbom.get("metadata") or {}).get("component")
if not isinstance(metadata_component, dict) or metadata_component.get("name") != "nodestone-sdk" \
        or metadata_component.get("version") != version:
    die("sbom.cdx.json metadata.component does not describe nodestone-sdk %s" % version)
components = sbom.get("components")
if not isinstance(components, list) or not components:
    die("sbom.cdx.json has no components")
has_cargo = False
has_libtorrent = False
for component in components:
    if not isinstance(component, dict) or not component.get("name") \
            or not component.get("bom-ref") or not component.get("type"):
        die("sbom.cdx.json component is missing required fields")
    if str(component.get("purl", "")).startswith("pkg:cargo/"):
        has_cargo = True
    if "libtorrent" in str(component.get("name", "")).lower():
        has_libtorrent = True
if not has_cargo:
    die("sbom.cdx.json does not list any Cargo dependency")
if not has_libtorrent:
    die("sbom.cdx.json does not list libtorrent")
dependencies = sbom.get("dependencies")
if not isinstance(dependencies, list) or not dependencies or not any(
        isinstance(item, dict) and item.get("dependsOn") for item in dependencies):
    die("sbom.cdx.json has no dependency graph")

sbom_meta = native["sbom"]
if not isinstance(sbom_meta, dict) or sbom_meta.get("path") != "sbom.cdx.json" \
        or sbom_meta.get("format") != "CycloneDX":
    die("native.json sbom metadata is incomplete")
if sbom_meta.get("sha256") != sha256(sbom_path) \
        or sbom_meta.get("bytes") != os.path.getsize(sbom_path):
    die("native.json sbom hash/size does not match sbom.cdx.json")
if sbom_meta.get("spec_version") != sbom.get("specVersion") \
        or sbom_meta.get("serial_number") != sbom.get("serialNumber"):
    die("native.json sbom metadata does not match sbom.cdx.json")
if sbom_meta.get("component_count") != len(components):
    die("native.json sbom component_count does not match sbom.cdx.json")

# --- notices and licenses -------------------------------------------------
notices_path = os.path.join(root, "THIRD-PARTY-NOTICES.txt")
notices = open(notices_path, encoding="utf-8").read()
if not notices.strip():
    die("THIRD-PARTY-NOTICES.txt is empty")
notices_meta = native["notices"]
if not isinstance(notices_meta, dict) or notices_meta.get("path") != "THIRD-PARTY-NOTICES.txt":
    die("native.json notices metadata is incomplete")
if notices_meta.get("sha256") != sha256(notices_path) \
        or notices_meta.get("bytes") != os.path.getsize(notices_path):
    die("native.json notices hash/size does not match THIRD-PARTY-NOTICES.txt")
if notices_meta.get("licenses_dir") != "licenses":
    die("native.json notices.licenses_dir must be licenses")
license_rows = notices_meta.get("license_files")
if not isinstance(license_rows, list) or not license_rows:
    die("native.json notices.license_files is empty")
actual_licenses = {rel for rel in actual if rel.startswith("licenses/")}
if not actual_licenses:
    die("licenses/ contains no files")
listed_licenses = {}
for row in license_rows:
    if not isinstance(row, dict):
        die("native.json license_files entry is not an object")
    rel = row.get("path")
    check_rel(rel, "native.json license_files")
    if not rel.startswith("licenses/"):
        die("native.json license path %r is outside licenses/" % rel)
    if rel in listed_licenses:
        die("native.json lists %s twice" % rel)
    if rel not in actual:
        die("native.json lists missing license file %s" % rel)
    if row.get("bytes") != os.path.getsize(actual[rel]) \
            or row.get("sha256") != sha256(actual[rel]):
        die("native.json license hash/size mismatch for %s" % rel)
    listed_licenses[rel] = True
if set(listed_licenses) != actual_licenses:
    die("native.json license_files does not match licenses/ contents")

referenced = set(re.findall(r"licenses/[A-Za-z0-9._+-]+", notices))
if not referenced:
    die("THIRD-PARTY-NOTICES.txt does not reference any licenses/ file")
missing_refs = sorted(ref for ref in referenced if ref not in actual)
if missing_refs:
    die("THIRD-PARTY-NOTICES.txt references missing license files: %s"
        % missing_refs[:5])
unreferenced = sorted(actual_licenses - referenced)
if unreferenced:
    die("licenses/ files are not referenced by THIRD-PARTY-NOTICES.txt: %s"
        % unreferenced[:5])

checksums_meta = native["checksums"]
if not isinstance(checksums_meta, dict) \
        or checksums_meta.get("path") != "sha256sums.txt" \
        or checksums_meta.get("format") != "sha256sum" \
        or checksums_meta.get("entries") != len(sums):
    die("native.json checksums metadata is incomplete")
PY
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
    "$python_cmd" - "$(py_path "$file")" "$(py_path "$dir")" "$expected_id" <<'PY'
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
            [ -f "$dir/lib/nodestone.lib" ] || fail "missing lib/nodestone.lib"
            [ "$(head -c2 "$dir/bin/nodestone.dll")" = "MZ" ] || fail "nodestone.dll is not a PE file"
            [ "$(head -c7 "$dir/lib/nodestone.lib" 2>/dev/null || true)" = "!<arch>" ] ||
                fail "nodestone.lib is not a COFF archive"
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
    "$python_cmd" -m zipfile -l "$(py_path "$dir/nodestone-sdk-${version}.jar")" >/dev/null ||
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
        nodestone-sdk-android-*.aar)
            [ -f "$archive.sha256" ] || fail "missing checksum file for $base"
            sha256_check "$base.sha256" >/dev/null || fail "checksum mismatch for $base"
            "$python_cmd" "$script_dir/verify-android.py" --aar "$archive" >/dev/null ||
                fail "Android AAR verification failed: $base"
            if [[ ! "$base" =~ ^nodestone-sdk-android-[0-9][^/]*-arm64-v8a\.aar$ ]]; then
                fail "unexpected Android archive name: $base"
            fi
            continue
            ;;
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
    check_metadata "$dir" "$os" "$kind" "$version" "$arch"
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
