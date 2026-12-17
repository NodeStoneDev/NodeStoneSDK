#!/usr/bin/env python3
"""Collect the exact versions of every third-party dependency in a build.

Two consumers read the result:

* scripts/gen-sbom.py --deps-json  (per-file versions for the SBOM)
* .github/workflows/native-release.yml (the `dependencies` block of native.json)

The point is that these numbers are *observed*, not written down. The released
native.json used to carry a hardcoded "libtorrent_version": "2.1.3.0"; a value a
human typed is a claim, a value read out of the header the compiler actually saw
is evidence. Every field this script emits comes from one of:

  * a C header in the build prefix that defines the version macro
    (OPENSSL_VERSION_STR, SQLITE_VERSION, LIBCURL_VERSION, BOOST_VERSION, ...)
  * a `*.pc` pkg-config file in the build prefix
  * the distribution package database (pacman on MSYS2, dpkg on Debian/Ubuntu,
    rpm on RHEL) — which is what pins the *package revision*, the part of the
    toolchain a rebuild on another day would otherwise silently change
  * the ELF/PE object itself (SONAME, version resource)

Anything that cannot be observed is reported as null with a reason in
`unresolved`, never guessed. A wrong version in a provenance file is worse than
a missing one: it is a false statement that survives review.

Usage
-----
    scripts/collect-deps.py --out build/deps.json
    scripts/collect-deps.py --prefix C:/msys64/ucrt64 \\
        --bundle-dir dist/nodestone-native-windows-x64 --out build/deps.json \\
        --json-only

Exit codes: 0 success (even with unresolved entries — they are reported, not
fatal), 2 on bad arguments.
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys

import msyspath

# Headers whose macros give an authoritative version, with the component name
# used in the SBOM / native.json.
HEADER_PROBES = [
    ("OpenSSL", "include/openssl/opensslv.h", [r'OPENSSL_VERSION_STR\s+"([^"]+)"']),
    ("SQLite", "include/sqlite3.h", [r'#\s*define\s+SQLITE_VERSION\s+"([^"]+)"']),
    ("curl", "include/curl/curlver.h", [r'#\s*define\s+LIBCURL_VERSION\s+"([^"]+)"']),
    ("zlib", "include/zlib.h", [r'#\s*define\s+ZLIB_VERSION\s+"([^"]+)"']),
    ("zstd", "include/zstd.h", [r'ZSTD_VERSION_STRING\s+"([^"]+)"']),
    ("libssh2", "include/libssh2.h", [r'LIBSSH2_VERSION\s+"([^"]+)"']),
    ("nghttp2", "include/nghttp2/nghttp2ver.h", [r'NGHTTP2_VERSION\s+"([^"]+)"']),
    ("nghttp3", "include/nghttp3/version.h", [r'NGHTTP3_VERSION\s+"([^"]+)"']),
    ("ngtcp2", "include/ngtcp2/version.h", [r'NGTCP2_VERSION\s+"([^"]+)"']),
    ("libpsl", "include/libpsl.h", [r'LIBPSL_VERSION\s+"([^"]+)"',
                                   r'#\s*define\s+PSL_VERSION\s+"([^"]+)"']),
    ("libidn2", "include/idn2.h", [r'IDN2_VERSION\s+"([^"]+)"']),
    ("libunistring", "include/unistring/version.h", [r'_LIBUNISTRING_VERSION\s+(0x[0-9A-Fa-f]+)']),
]

# Version macros that are not decimal dotted strings. Each entry is applied to
# the raw captured token and returns a human version string or None.
VERSION_TRANSFORMS = {
    # GNU libunistring packs major/minor/patch into 0xMMmmpp: 0x010402 -> 1.4.2
    "libunistring": lambda raw: (
        "%d.%d.%d" % ((int(raw, 16) >> 16) & 0xFF,
                      (int(raw, 16) >> 8) & 0xFF,
                      int(raw, 16) & 0xFF)
        if raw.lower().startswith("0x") else raw
    ),
}

# Base package names (MSYS2 family prefix already stripped) whose distro revision
# belongs in the provenance record. Exact matches only: a substring test happily
# equates "mingw-w64-ucrt-x86_64-SDL2" with "crt", which is exactly the kind of
# silent misattribution this file exists to prevent.
PACMAN_PACKAGES = set("""
openssl curl sqlite3 boost zlib zstd libssh2 nghttp2 nghttp3 ngtcp2 brotli
libpsl libidn2 libunistring libiconv gettext gettext-runtime gcc gcc-libs
binutils crt cmake ninja python python3 git zip unzip make
""".split())

# MSYS-side packages (no mingw family prefix) that take part in the build. Only
# these are recorded under their bare name, so an MSYS library that happens to
# share a name with a mingw one cannot be mistaken for the one that was linked.
PACMAN_HOST_PACKAGES = set("""
cmake ninja make git zip unzip python python3
""".split())

# Family prefix -> name of the environment it belongs to. A machine routinely has
# several installed; only the one the build used may be recorded, or the record
# says the build linked a curl that it never linked.
PACMAN_FAMILY_OF_PREFIX = {
    "ucrt64": "mingw-w64-ucrt-x86_64-",
    "mingw64": "mingw-w64-x86_64-",
    "clang64": "mingw-w64-clang-x86_64-",
    # CLANGARM64, the llvm-mingw environment the Windows arm64 bundle is built
    # in. It is the same toolchain family as clang64 with an aarch64 target.
    "clangarm64": "mingw-w64-clang-aarch64-",
}

DPKG_PACKAGES = {
    "OpenSSL": "libssl-dev", "curl": "libcurl4-openssl-dev",
    "SQLite": "libsqlite3-dev", "Boost": "libboost-dev", "zlib": "zlib1g-dev",
    "libssh2": "libssh2-1-dev", "nghttp2": "libnghttp2-dev",
    "brotli": "libbrotli-dev", "libpsl": "libpsl-dev", "libidn2": "libidn2-dev",
    "libunistring": "libunistring-dev", "gettext": "gettext",
}

# Component name -> base package name inside the build's MSYS2 environment, used
# to cross-check a header version against the package database.
COMPONENT_PACKAGE = {
    "OpenSSL": "openssl", "curl": "curl", "SQLite": "sqlite3", "Boost": "boost",
    "zlib": "zlib", "zstd": "zstd", "libssh2": "libssh2", "nghttp2": "nghttp2",
    "nghttp3": "nghttp3", "ngtcp2": "ngtcp2", "brotli": "brotli",
    "libpsl": "libpsl", "libidn2": "libidn2", "libunistring": "libunistring",
    "libiconv": "libiconv", "gettext": "gettext-runtime",
}


def run(cmd):
    """Run a command, returning stripped stdout or None. Never raises."""
    try:
        out = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.SubprocessError):
        return None
    if out.returncode != 0:
        return None
    return out.stdout.strip()


def normalise_prefix(prefix):
    """Accept C:/x, /c/x, and a bare path; return a native path or None."""
    if not prefix:
        return None
    p = prefix
    if re.fullmatch(r"/[a-zA-Z]/.*", p):     # MSYS /c/msys64 -> C:/msys64
        p = p[1].upper() + ":" + p[2:]
    return p if os.path.isdir(p) else None


# ---------------------------------------------------------------------------
# Header probes
# ---------------------------------------------------------------------------

def from_headers(prefix, unresolved):
    found = {}
    for name, rel, patterns in HEADER_PROBES:
        path = os.path.join(prefix, rel)
        if not os.path.isfile(path):
            continue
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as fh:
                text = fh.read(200000)
        except OSError:
            continue
        for pat in patterns:
            m = re.search(pat, text)
            if not m or not m.groups():
                continue
            raw = m.group(1)
            transform = VERSION_TRANSFORMS.get(name)
            value = transform(raw) if transform else raw
            if value:
                found[name] = value
            break
    return found


def boost_version(prefix):
    """Boost is header-only for us; BOOST_VERSION is an integer like 109200."""
    for rel in ("include/boost/version.hpp",):
        path = os.path.join(prefix, rel)
        if not os.path.isfile(path):
            continue
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            text = fh.read(20000)
        m = re.search(r"#\s*define\s+BOOST_VERSION\s+(\d+)", text)
        if m:
            n = int(m.group(1))
            return "%d.%d.%d" % (n // 100000, (n // 100) % 1000, n % 100)
    return None


def pkgconfig_versions(prefix):
    """Parse *.pc files: authoritative for whatever the project publishes."""
    found = {}
    pc_dirs = [os.path.join(prefix, "lib", "pkgconfig"),
               os.path.join(prefix, "share", "pkgconfig")]
    names = {
        "openssl": "OpenSSL", "libcurl": "curl", "sqlite3": "SQLite",
        "libssh2": "libssh2", "libnghttp2": "nghttp2", "libnghttp3": "nghttp3",
        "libngtcp2": "ngtcp2", "libbrotlidec": "brotli", "libpsl": "libpsl",
        "libidn2": "libidn2", "libunistring": "libunistring", "zlib": "zlib",
        "libzstd": "zstd",
    }
    for d in pc_dirs:
        for pc in glob.glob(os.path.join(d, "*.pc")):
            stem = os.path.basename(pc)[:-3]
            key = names.get(stem)
            if not key or key in found:
                continue
            try:
                with open(pc, "r", encoding="utf-8", errors="replace") as fh:
                    for line in fh:
                        m = re.match(r"\s*Version:\s*(\S+)", line)
                        if m:
                            found[key] = m.group(1)
                            break
            except OSError:
                continue
    return found


# ---------------------------------------------------------------------------
# Distribution package database: the part of the image that drifts
# ---------------------------------------------------------------------------

def _resolve_exe(name, *fallbacks):
    """Find an executable, tolerating MSYS-style '/usr/bin/x' on Windows.

    shutil.which() happily returns '/usr/bin/pacman' inside Git Bash / MSYS2
    shells, but that POSIX path is not executable from a native Windows process,
    which is what this script is. Try the MSYS root the shell reports, then any
    explicit fallback, and finally give up.
    """
    candidates = []
    hit = shutil.which(name)
    if hit:
        candidates.append(hit)
    msys_root = os.environ.get("MSYSTEM_PREFIX") or ""
    for root in (os.environ.get("MSYSTEM_MINGW_PREFIX"), msys_root):
        if root:
            candidates.append(os.path.join(os.path.dirname(root.rstrip("/\\")),
                                           "usr", "bin", name + ".exe"))
    candidates.extend(fallbacks)
    candidates.extend([r"C:\msys64\usr\bin\%s.exe" % name,
                       r"D:\msys64\usr\bin\%s.exe" % name])
    for c in candidates:
        if c and os.path.isfile(c):
            # Translate /c/... and /usr/... forms into something the OS can exec.
            if re.fullmatch(r"/[a-zA-Z]/.*", c):
                c = c[1].upper() + ":" + c[2:]
            if os.path.isfile(c):
                return c
    return None


def msystem_family(prefixes):
    """Which MSYS2 environment the build used, as (family_name, package_prefix).

    Decided by the prefix the compiler lives in, because that is what CMake would
    have searched. Returns (None, None) when the caller gave no MSYS-shaped prefix.
    """
    for p in prefixes or []:
        base = os.path.basename(os.path.normpath(p)).lower()
        if base in PACMAN_FAMILY_OF_PREFIX:
            return base, PACMAN_FAMILY_OF_PREFIX[base]
    env = (os.environ.get("MSYSTEM") or "").lower()
    if env in PACMAN_FAMILY_OF_PREFIX:
        return env, PACMAN_FAMILY_OF_PREFIX[env]
    return None, None


def pacman_packages(family_prefix):
    """{'mingw-w64-ucrt-x86_64-openssl': '3.6.2-2', ...} for the packages we track.

    Two disjoint groups: packages of the MSYS2 environment the build used (exact
    base-name match after the family prefix), and host-side build tools recorded
    under their bare name. Everything else installed on the machine is ignored --
    recording it would misrepresent what went into the binaries.
    """
    exe = _resolve_exe("pacman", r"C:\msys64\usr\bin\pacman.exe")
    if not exe:
        return None
    out = run([exe, "-Q"])
    if out is None:
        return None
    found = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) != 2:
            continue
        pkg, ver = parts
        if family_prefix and pkg.startswith(family_prefix):
            if pkg[len(family_prefix):] in PACMAN_PACKAGES:
                found[pkg] = ver
        elif pkg in PACMAN_HOST_PACKAGES:
            found[pkg] = ver
    return found or None


def dpkg_packages(names):
    exe = shutil.which("dpkg-query")
    if not exe:
        return None
    found = {}
    for comp, pkg in names.items():
        out = run([exe, "-W", "-f=${Version}", pkg])
        if out:
            found[pkg] = out
    return found or None


def brew_packages():
    """{'openssl@3': '3.6.2', 'boost': '1.88.0', ...} from Homebrew, if present.

    macOS runners have no pacman/dpkg; Homebrew is the package database the
    image's build tools come from, so record every installed formula with its
    version string (Homebrew is already a pinned toolchain on the runner).
    """
    exe = shutil.which("brew")
    if not exe:
        return None
    out = run([exe, "list", "--versions"])
    if not out:
        return None
    found = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 2:
            found[parts[0]] = " ".join(parts[1:])
    return found or None


# ---------------------------------------------------------------------------
# Object-level versions, for the SBOM overrides
# ---------------------------------------------------------------------------

def pe_version_strings(data):
    """Cheap PE version-resource probe (kept in sync with gen-sbom.py)."""
    if data[:2] != b"MZ":
        return None
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    try:
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "_sbom", os.path.join(os.path.dirname(os.path.abspath(__file__)), "gen-sbom.py"))
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod.pe_version(data)
    except Exception:
        return None


def file_versions(bundle_dir):
    """Map bundled object filename -> {'version': ...} where a version exists."""
    out = {}
    if not bundle_dir or not os.path.isdir(bundle_dir):
        return out
    for root, _dirs, files in os.walk(bundle_dir):
        for f in files:
            low = f.lower()
            if not (low.endswith(".dll") or ".so" in low or low.endswith(".dylib")):
                continue
            p = os.path.join(root, f)
            if os.path.islink(p):
                continue
            try:
                with open(p, "rb") as fh:
                    data = fh.read()
            except OSError:
                continue
            v = pe_version_strings(data)
            if v:
                out[f] = {"version": v}
    return out


# ---------------------------------------------------------------------------

def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--prefix", action="append",
                    help="build prefix holding include/ and lib/. Repeatable: the "
                         "first prefix that defines a version wins, so an extra "
                         "header-only prefix (Boost) can be added alongside the "
                         "toolchain one. Default: derived from the compiler on PATH")
    ap.add_argument("--bundle-dir", help="assembled bundle, for per-object versions")
    ap.add_argument("--out", required=True)
    ap.add_argument("--cc", default="cc", help="compiler to query for --version")
    ap.add_argument("--json-only", action="store_true",
                    help="print the JSON document to stdout as well")
    args = ap.parse_args(
        msyspath.normalize_all(sys.argv[1:] if argv is None else argv))

    unresolved = {}

    # One or more prefixes. A compiler-derived prefix is used only when the caller
    # named none, so an explicitly minimal prefix is never silently widened.
    prefixes = []
    for raw in (args.prefix or []):
        np = normalise_prefix(raw)
        if np is None:
            unresolved.setdefault("prefix", "ignored, not a directory: %s" % raw)
        else:
            prefixes.append(np)
    if not prefixes:
        which = shutil.which(args.cc)
        if which:
            np = normalise_prefix(os.path.dirname(os.path.dirname(which)))
            if np:
                prefixes.append(np)

    components = {}
    if prefixes:
        # First prefix wins for each component, so the toolchain prefix must be
        # listed before a supplementary header-only one.
        for p in prefixes:
            for k, v in from_headers(p, unresolved).items():
                components.setdefault(k, v)
            bv = boost_version(p)
            if bv:
                components.setdefault("Boost", bv)
            for k, v in pkgconfig_versions(p).items():
                components.setdefault(k, v)
    else:
        unresolved["headers"] = "no build prefix found (pass --prefix)"

    # Components the SDK cannot be built without. curl was on this list until the
    # HTTP client moved to Boost.Beast; leaving it here would fail every build on
    # a machine that (correctly) has no libcurl development package installed.
    missing = [k for k in ("OpenSSL", "SQLite", "Boost") if k not in components]

    # Toolchain: the compiler banner is the only reliable statement of which
    # gcc built the objects, and it embeds the distro revision.
    cc_path = shutil.which(args.cc)
    cc_version = None
    if cc_path:
        cc_version = run([cc_path, "--version"])
    cmake_version = None
    cmake = shutil.which("cmake")
    if cmake:
        cmake_version = run([cmake, "--version"])

    family, family_prefix = msystem_family(prefixes)
    packages = None
    packages_db = None
    pk = pacman_packages(family_prefix)
    if pk:
        packages, packages_db = pk, "pacman"
        if family_prefix is None:
            unresolved["packages_family"] = (
                "no MSYS2 environment prefix was given, so only host-side build "
                "tools could be recorded; pass --prefix .../ucrt64 to record the "
                "linked mingw packages")
    else:
        dk = dpkg_packages(DPKG_PACKAGES)
        if dk:
            packages, packages_db = dk, "dpkg"
        else:
            br = brew_packages()
            if br:
                packages, packages_db = br, "homebrew"

    if packages is None:
        unresolved["packages"] = ("no pacman/dpkg/brew; dependency package revisions "
                                  "are not recorded, so a rebuild cannot prove it used "
                                  "the same image")

    # Cross-check: where a package database entry and a header disagree, say so
    # loudly. This is the signal that the header is from a different install than
    # the shared objects being shipped. Matching is by explicit base name inside
    # the build's own environment, never by substring over every installed
    # package: the host's own curl/openssl are unrelated to the linked ones.
    mismatches = []
    if packages:
        for comp, header_ver in components.items():
            base_name = COMPONENT_PACKAGE.get(comp)
            if not base_name:
                continue
            keys = ([family_prefix + base_name] if family_prefix
                    else [k for k in packages if k == base_name])
            for pkg in keys:
                ver = packages.get(pkg)
                if not ver:
                    continue
                pkg_base = ver.split("-")[0]
                if pkg_base != header_ver:
                    mismatches.append({
                        "component": comp, "header_version": header_ver,
                        "package": pkg, "package_version": ver,
                    })
                break

    doc = {
        "schema": "nodestone-build-deps/1",
        "platform": sys.platform,
        "prefixes": prefixes,
        "generated_utc": None,       # filled by the caller from SOURCE_DATE_EPOCH
        "toolchain": {
            "compiler_path": cc_path,
            "compiler_version": cc_version.splitlines()[0] if cc_version else None,
            "cmake_version": (cmake_version.splitlines()[0]
                              if cmake_version else None),
        },
        "components": dict(sorted(components.items())),
        "packages": dict(sorted(packages.items())) if packages else None,
        "packages_db": packages_db,
        "files": dict(sorted(file_versions(args.bundle_dir).items())),
        "mismatches": mismatches,
        "unresolved": {k: v for k, v in unresolved.items() if v is not None},
        "missing_required": missing,
    }

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")

    if args.json_only:
        json.dump(doc, sys.stdout, indent=2, sort_keys=True)
        sys.stdout.write("\n")
    else:
        print("wrote %s: %d components, %d packages, %d object versions"
              % (args.out, len(doc["components"]), len(packages or {}), len(doc["files"])))
        if missing:
            print("WARNING: required components not observed: %s" % ", ".join(missing),
                  file=sys.stderr)
        for m in mismatches:
            print("WARNING: %(component)s header says %(header_version)s but "
                  "%(package)s is %(package_version)s" % m, file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
