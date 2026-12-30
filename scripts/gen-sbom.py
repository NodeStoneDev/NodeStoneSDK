#!/usr/bin/env python3
"""Generate a deterministic CycloneDX 1.5 SBOM for a staged SDK package.

The document always contains the SDK itself, every registry package recorded in
Cargo.lock, the pinned libtorrent fork, every runtime library that is actually
shipped inside the bundle, and build-time linked third-party components that
are compiled into the native libraries (Boost and nlohmann/json, plus SQLite
when the bundled rusqlite build is part of Cargo.lock). Windows x64 release
builds also statically link a minimal OpenSSL into libtorrent; when
NODESTONE_OPENSSL_STATIC is enabled that build input is recorded as a static
component instead of a shipped DLL.

Only the Python standard library is required.  Sort order, the serial number
and the timestamp are derived from stable inputs (no wall clock, no filesystem
mtimes), so packing the same inputs twice produces the same document.

Usage:
  gen-sbom.py --bundle-dir STAGE --out STAGE/sbom.cdx.json \\
      --name nodestone-sdk --sdk-version 0.5.0 --sdk-commit <sha> \\
      --target windows-x64 --abi 0 --ncp-version v0.11 \\
      --cargo-lock Cargo.lock --repo-root . --pin-json .pin.json \\
      --source-date-epoch 1700000000
"""

import argparse
import hashlib
import json
import os
import re
import sys
import time
import uuid
from pathlib import Path

# Snapshot of the license expression declared by each Cargo.lock package.  The
# generator prefers the Cargo.toml of the crate in the local cargo registry;
# this table is the offline fallback for lock entries that were not downloaded
# for the current target (for example a foreign-platform crate), so packaging
# never depends on network access.  Regenerate it when Cargo.lock changes.
CARGO_LICENSES = {
    'adler2@2.0.1': '0BSD OR MIT OR Apache-2.0',
    'ahash@0.8.17': 'MIT OR Apache-2.0',
    'atomic-waker@1.1.2': 'Apache-2.0 OR MIT',
    'base64@0.22.1': 'MIT OR Apache-2.0',
    'base64@0.23.1': 'MIT OR Apache-2.0',
    'base64ct@1.8.3': 'Apache-2.0 OR MIT',
    'bitflags@2.13.2': 'MIT OR Apache-2.0',
    'blake2@0.10.6': 'MIT OR Apache-2.0',
    'block-buffer@0.10.4': 'MIT OR Apache-2.0',
    'block-buffer@0.12.3': 'MIT OR Apache-2.0',
    'bumpalo@3.20.4': 'MIT OR Apache-2.0',
    'bytes@1.12.2': 'MIT',
    'cc@1.15.0': 'MIT OR Apache-2.0',
    'cfg-if@1.0.5': 'MIT OR Apache-2.0',
    'cfg_aliases@0.2.2': 'MIT',
    'chacha20@0.10.2': 'MIT OR Apache-2.0',
    'const-oid@0.9.6': 'Apache-2.0 OR MIT',
    'core-foundation@0.10.1': 'MIT OR Apache-2.0',
    'core-foundation-sys@0.8.7': 'MIT OR Apache-2.0',
    'cpufeatures@0.2.17': 'MIT OR Apache-2.0',
    'cpufeatures@0.3.2': 'MIT OR Apache-2.0',
    'crc32fast@1.5.6': 'MIT OR Apache-2.0',
    'crypto-common@0.1.7': 'MIT OR Apache-2.0',
    'crypto-common@0.2.2': 'MIT OR Apache-2.0',
    'curve25519-dalek@4.1.3': 'BSD-3-Clause',
    'curve25519-dalek@5.1.0': 'BSD-3-Clause',
    'curve25519-dalek-derive@0.1.1': 'MIT/Apache-2.0',
    'der@0.7.10': 'Apache-2.0 OR MIT',
    'digest@0.10.7': 'MIT OR Apache-2.0',
    'digest@0.11.3': 'MIT OR Apache-2.0',
    'displaydoc@0.2.7': 'MIT OR Apache-2.0',
    'ed25519@2.2.3': 'Apache-2.0 OR MIT',
    'ed25519@3.0.0': 'Apache-2.0 OR MIT',
    'ed25519-dalek@2.2.0': 'BSD-3-Clause',
    'ed25519-dalek@3.0.0': 'BSD-3-Clause',
    'errno@0.3.15': 'MIT OR Apache-2.0',
    'fallible-iterator@0.3.0': 'MIT/Apache-2.0',
    'fallible-streaming-iterator@0.1.9': 'MIT/Apache-2.0',
    'fastrand@2.5.0': 'Apache-2.0 OR MIT',
    'fiat-crypto@0.2.9': 'MIT OR Apache-2.0 OR BSD-1-Clause',
    'fiat-crypto@0.3.0': 'MIT OR Apache-2.0 OR BSD-1-Clause',
    'find-msvc-tools@0.1.18': 'MIT OR Apache-2.0',
    'flate2@1.1.11': 'MIT OR Apache-2.0',
    'foldhash@0.2.0': 'Zlib',
    'foreign-types@0.3.2': 'MIT/Apache-2.0',
    'foreign-types-shared@0.1.1': 'MIT/Apache-2.0',
    'form_urlencoded@1.2.3': 'MIT OR Apache-2.0',
    'futures-channel@0.3.34': 'MIT OR Apache-2.0',
    'futures-core@0.3.34': 'MIT OR Apache-2.0',
    'futures-task@0.3.34': 'MIT OR Apache-2.0',
    'futures-util@0.3.34': 'MIT OR Apache-2.0',
    'generic-array@0.14.7': 'MIT',
    'getrandom@0.2.17': 'MIT OR Apache-2.0',
    'getrandom@0.4.4': 'MIT OR Apache-2.0',
    'hashbrown@0.14.5': 'MIT OR Apache-2.0',
    'hashbrown@0.17.2': 'MIT OR Apache-2.0',
    'hashlink@0.12.3': 'MIT OR Apache-2.0',
    'hashlink@0.9.1': 'MIT OR Apache-2.0',
    'http@1.6.0': 'MIT OR Apache-2.0',
    'http-body@1.1.0': 'MIT',
    'http-body-util@0.1.5': 'MIT',
    'httparse@1.10.1': 'MIT OR Apache-2.0',
    'hybrid-array@0.4.16': 'MIT OR Apache-2.0',
    'hyper@1.13.1': 'MIT',
    'hyper-rustls@0.27.11': 'Apache-2.0 OR ISC OR MIT',
    'hyper-tls@0.6.0': 'MIT/Apache-2.0',
    'hyper-util@0.1.22': 'MIT',
    'icu_collections@2.4.0': 'Unicode-3.0',
    'icu_locale_core@2.4.0': 'Unicode-3.0',
    'icu_normalizer@2.4.0': 'Unicode-3.0',
    'icu_normalizer_data@2.4.0': 'Unicode-3.0',
    'icu_properties@2.4.0': 'Unicode-3.0',
    'icu_properties_data@2.4.0': 'Unicode-3.0',
    'icu_provider@2.4.0': 'Unicode-3.0',
    'idna@1.1.0': 'MIT OR Apache-2.0',
    'idna_adapter@1.2.2': 'Apache-2.0 OR MIT',
    'ipnet@2.12.3': 'MIT OR Apache-2.0',
    'itoa@1.0.19': 'MIT OR Apache-2.0',
    'js-sys@0.3.107': 'MIT OR Apache-2.0',
    'libc@0.2.191': 'MIT OR Apache-2.0',
    # Platform crates are target-specific and usually absent from the local
    # registry when packaging another platform. They all declare the same
    # combined license; the parent crate itself is BSD-3-Clause.
    'libtorrent-ns-sys@2.1.3-ns.3': 'BSD-3-Clause',
    'libtorrent-ns-sys-linux-arm64@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libtorrent-ns-sys-linux-x64@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libtorrent-ns-sys-macos-arm64@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libtorrent-ns-sys-macos-x64@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libtorrent-ns-sys-windows-arm64@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libtorrent-ns-sys-windows-x64@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libtorrent-ns-sys-windows-x64-msvc@2.1.3-ns.3': 'BSD-3-Clause AND BSL-1.0 AND Apache-2.0',
    'libsqlite3-sys@0.30.1': 'MIT',
    'libsqlite3-sys@0.39.1': 'MIT',
    'linux-raw-sys@0.12.1': 'Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT',
    'litemap@0.8.3': 'Unicode-3.0',
    'log@0.4.35': 'MIT OR Apache-2.0',
    'lru-slab@0.1.3': 'MIT OR Apache-2.0 OR Zlib',
    'memchr@2.8.4': 'Unlicense OR MIT',
    'miniz_oxide@0.9.1': 'MIT OR Zlib OR Apache-2.0',
    'mio@1.2.6': 'MIT',
    'native-tls@0.2.18': 'MIT OR Apache-2.0',
    'once_cell@1.21.4': 'MIT OR Apache-2.0',
    'openssl@0.10.83': 'Apache-2.0',
    'openssl-macros@0.1.2': 'MIT OR Apache-2.0',
    'openssl-probe@0.2.2': 'MIT OR Apache-2.0',
    'openssl-sys@0.9.119': 'MIT',
    'percent-encoding@2.3.2': 'MIT OR Apache-2.0',
    'pin-project-lite@0.2.19': 'Apache-2.0 OR MIT',
    'pkcs8@0.10.2': 'Apache-2.0 OR MIT',
    'pkg-config@0.3.34': 'MIT OR Apache-2.0',
    'potential_utf@0.1.6': 'Unicode-3.0',
    'proc-macro2@1.0.107': 'MIT OR Apache-2.0',
    'quinn@0.11.12': 'MIT OR Apache-2.0',
    'quinn-proto@0.11.19': 'MIT OR Apache-2.0',
    'quinn-udp@0.5.16': 'MIT OR Apache-2.0',
    'quote@1.0.47': 'MIT OR Apache-2.0',
    'r-efi@7.2.0': 'MIT OR Apache-2.0 OR LGPL-2.1-or-later',
    'rand@0.10.5': 'MIT OR Apache-2.0',
    'rand_core@0.10.1': 'MIT OR Apache-2.0',
    'rand_core@0.6.4': 'MIT OR Apache-2.0',
    'rand_pcg@0.10.3': 'MIT OR Apache-2.0',
    'reqwest@0.12.28': 'MIT OR Apache-2.0',
    'ring@0.17.14': 'Apache-2.0 AND ISC',
    'rsqlite-vfs@0.2.0': 'MIT',
    'rusqlite@0.32.1': 'MIT',
    'rusqlite@0.41.1': 'MIT',
    'rustc-hash@2.1.5': 'Apache-2.0 OR MIT',
    'rustc_version@0.4.1': 'MIT OR Apache-2.0',
    'rustix@1.1.6': 'Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT',
    'rustls@0.23.49': 'Apache-2.0 OR ISC OR MIT',
    'rustls-native-certs@0.8.5': 'Apache-2.0 OR ISC OR MIT',
    'rustls-pki-types@1.16.0': 'MIT OR Apache-2.0',
    'rustls-webpki@0.103.17': 'ISC',
    'rustversion@1.0.23': 'MIT OR Apache-2.0',
    'ryu@1.0.23': 'Apache-2.0 OR BSL-1.0',
    'schannel@0.1.31': 'MIT',
    'security-framework@3.7.0': 'MIT OR Apache-2.0',
    'security-framework-sys@2.17.0': 'MIT OR Apache-2.0',
    'semver@1.0.28': 'MIT OR Apache-2.0',
    'serde@1.0.230': 'MIT OR Apache-2.0',
    'serde_core@1.0.230': 'MIT OR Apache-2.0',
    'serde_derive@1.0.230': 'MIT OR Apache-2.0',
    'serde_json@1.0.157': 'MIT OR Apache-2.0',
    'serde_urlencoded@0.7.1': 'MIT/Apache-2.0',
    'sha2@0.10.9': 'MIT OR Apache-2.0',
    'sha2@0.11.3': 'MIT OR Apache-2.0',
    'shlex@2.0.1': 'MIT OR Apache-2.0',
    'signature@2.2.0': 'Apache-2.0 OR MIT',
    'signature@3.0.0': 'Apache-2.0 OR MIT',
    'simd-adler32@0.3.10': 'MIT',
    'slab@0.4.12': 'MIT',
    'smallvec@1.16.6': 'MIT OR Apache-2.0',
    'socket2@0.6.7': 'MIT OR Apache-2.0',
    'spki@0.7.3': 'Apache-2.0 OR MIT',
    'sqlite-wasm-rs@0.6.3': 'MIT',
    'stable_deref_trait@1.2.1': 'MIT OR Apache-2.0',
    'subtle@2.6.1': 'BSD-3-Clause',
    'syn@2.0.119': 'MIT OR Apache-2.0',
    'syn@3.0.10': 'MIT OR Apache-2.0',
    'sync_wrapper@1.0.3': 'Apache-2.0',
    'synstructure@0.14.0': 'MIT',
    'system-configuration@0.8.0': 'MIT OR Apache-2.0',
    'system-configuration-sys@0.6.0': 'MIT OR Apache-2.0',
    'tempfile@3.27.0': 'MIT OR Apache-2.0',
    'thiserror@2.0.21': 'MIT OR Apache-2.0',
    'thiserror-impl@2.0.21': 'MIT OR Apache-2.0',
    'tinystr@0.8.5': 'Unicode-3.0',
    'tinyvec@1.13.3': 'Zlib OR Apache-2.0 OR MIT',
    'tokio@1.54.2': 'MIT',
    'tokio-macros@2.7.2': 'MIT',
    'tokio-native-tls@0.3.1': 'MIT',
    'tokio-rustls@0.26.6': 'MIT OR Apache-2.0',
    'tower@0.5.3': 'MIT',
    'tower-http@0.6.11': 'MIT',
    'tower-layer@0.3.3': 'MIT',
    'tower-service@0.3.3': 'MIT',
    'tracing@0.1.45': 'MIT',
    'tracing-core@0.1.37': 'MIT',
    'try-lock@0.2.5': 'MIT',
    'typenum@1.20.1': 'MIT OR Apache-2.0',
    'unicode-ident@1.0.27': '(MIT OR Apache-2.0) AND Unicode-3.0',
    'untrusted@0.9.0': 'ISC',
    'url@2.5.9': 'MIT OR Apache-2.0',
    'utf8_iter@1.1.0': 'Apache-2.0 OR MIT',
    'utf_types@1.0.0': 'Apache-2.0 OR MIT',
    'vcpkg@0.2.15': 'MIT/Apache-2.0',
    'version_check@0.9.5': 'MIT/Apache-2.0',
    'want@0.3.2': 'MIT',
    'wasi@0.11.1+wasi-snapshot-preview1': 'Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT',
    'wasm-bindgen@0.2.130': 'MIT OR Apache-2.0',
    'wasm-bindgen-futures@0.4.80': 'MIT OR Apache-2.0',
    'wasm-bindgen-macro@0.2.130': 'MIT OR Apache-2.0',
    'wasm-bindgen-macro-support@0.2.130': 'MIT OR Apache-2.0',
    'wasm-bindgen-shared@0.2.130': 'MIT OR Apache-2.0',
    'web-sys@0.3.107': 'MIT OR Apache-2.0',
    'web-time@1.1.0': 'MIT OR Apache-2.0',
    'windows-link@0.101.0': 'MIT OR Apache-2.0',
    'windows-link@0.2.1': 'MIT OR Apache-2.0',
    'windows-registry@0.101.0': 'MIT OR Apache-2.0',
    'windows-result@0.101.0': 'MIT OR Apache-2.0',
    'windows-strings@0.101.0': 'MIT OR Apache-2.0',
    'windows-sys@0.52.0': 'MIT OR Apache-2.0',
    'windows-sys@0.61.2': 'MIT OR Apache-2.0',
    'windows-targets@0.52.6': 'MIT OR Apache-2.0',
    'windows_aarch64_gnullvm@0.52.6': 'MIT OR Apache-2.0',
    'windows_aarch64_msvc@0.52.6': 'MIT OR Apache-2.0',
    'windows_i686_gnu@0.52.6': 'MIT OR Apache-2.0',
    'windows_i686_gnullvm@0.52.6': 'MIT OR Apache-2.0',
    'windows_i686_msvc@0.52.6': 'MIT OR Apache-2.0',
    'windows_x86_64_gnu@0.52.6': 'MIT OR Apache-2.0',
    'windows_x86_64_gnullvm@0.52.6': 'MIT OR Apache-2.0',
    'windows_x86_64_msvc@0.52.6': 'MIT OR Apache-2.0',
    'writeable@0.6.4': 'Unicode-3.0',
    'yoke@0.8.4': 'Unicode-3.0',
    'yoke-derive@0.8.4': 'Unicode-3.0',
    'zerocopy@0.8.66': 'BSD-2-Clause OR Apache-2.0 OR MIT',
    'zerocopy-derive@0.8.66': 'BSD-2-Clause OR Apache-2.0 OR MIT',
    'zerofrom@0.1.8': 'Unicode-3.0',
    'zerofrom-derive@0.1.8': 'Unicode-3.0',
    'zeroize@1.9.2': 'Apache-2.0 OR MIT',
    'zerotrie@0.2.5': 'Unicode-3.0',
    'zerovec@0.11.9': 'Unicode-3.0',
    'zerovec-derive@0.11.7': 'Unicode-3.0',
    'zlib-rs@0.6.10': 'Zlib',
    'zmij@1.0.23': 'MIT',
}

METADATA_FILES = {
    "sbom.cdx.json",
    "THIRD-PARTY-NOTICES.txt",
    "native.json",
    "sha256sums.txt",
    "LICENSE",
    "README.md",
}
SDK_LIB_PREFIXES = (
    "nodestone",
    "libnodestone",
    "nodestone_jni",
    "nodestone-sdk-",
)
SKIP_SUFFIXES = (".dll.a", ".a", ".lib", ".pdb", ".jar", ".h", ".hpp", ".md", ".txt", ".json")
RUNTIME_SUFFIXES = (".dll", ".so", ".dylib")
# Libraries whose license text was selected by classify_library.
KB_RULES = [
    # (matcher prefix/pattern, component name, license expression, website)
    (r"^(lib)?torrent-rasterbar", "libtorrent", None, "https://www.libtorrent.org/"),
    (r"^(lib)?ssl(?:[-.]|$)", "openssl", "Apache-2.0", "https://www.openssl.org/"),
    (r"^(lib)?crypto(?:[-.]|$)", "openssl", "Apache-2.0", "https://www.openssl.org/"),
    (r"^libstdc\+\+", "libstdc++", "GPL-3.0-or-later WITH GCC-exception-3.1", "https://gcc.gnu.org/"),
    (r"^libgcc_s", "libgcc", "GPL-3.0-or-later WITH GCC-exception-3.1", "https://gcc.gnu.org/"),
    (r"^libgomp", "libgomp", "GPL-3.0-or-later WITH GCC-exception-3.1", "https://gcc.gnu.org/"),
    (r"^libatomic", "libatomic", "GPL-3.0-or-later WITH GCC-exception-3.1", "https://gcc.gnu.org/"),
    (r"^libssp", "libssp", "GPL-3.0-or-later WITH GCC-exception-3.1", "https://gcc.gnu.org/"),
    (r"^libwinpthread", "libwinpthread", "MIT AND BSD-3-Clause", "https://gcc.gnu.org/"),
    (r"^libc\+\+abi", "libc++abi", "Apache-2.0 WITH LLVM-exception", "https://libcxxabi.llvm.org/"),
    (r"^libc\+\+", "libc++", "Apache-2.0 WITH LLVM-exception", "https://libcxx.llvm.org/"),
    (r"^libunwind", "libunwind", "Apache-2.0 WITH LLVM-exception", "https://libunwind.llvm.org/"),
    (r"^libomp", "libomp", "Apache-2.0 WITH LLVM-exception", "https://openmp.llvm.org/"),
    (r"^(lib)?z(?:lib|\.so|\.1\.dylib|dll)", "zlib", "Zlib", "https://zlib.net/"),
    (r"^(lib)?sqlite3", "sqlite", "blessing", "https://www.sqlite.org/"),
    (r"^(lib)?boost", "boost", "BSL-1.0", "https://www.boost.org/"),
    (r"^(lib)?iconv", "libiconv", "LGPL-2.1-or-later", "https://www.gnu.org/software/libiconv/"),
    (r"^(lib)?intl(?:[-.]|$)", "libintl", "LGPL-2.1-or-later", "https://www.gnu.org/software/gettext/"),
    (r"^(lib)?lzma", "liblzma", "0BSD", "https://tukaani.org/xz/"),
    (r"^(lib)?bz2", "libbz2", "bzip2-1.0.6", "https://sourceware.org/bzip2/"),
    (r"^(lib)?curl", "libcurl", "curl", "https://curl.se/"),
]
STATIC_COMPONENTS = [
    ("boost", "unknown", "BSL-1.0", "https://www.boost.org/", "header/static build input"),
    ("nlohmann-json", "unknown", "MIT", "https://github.com/nlohmann/json",
     "header-only build input"),
]


def die(message):
    sys.stderr.write("gen-sbom: %s\n" % message)
    raise SystemExit(1)


def posix_rel(path, root):
    return path.relative_to(root).as_posix()


def parse_cargo_lock(path):
    if not path.is_file():
        die("Cargo.lock not found: %s" % path)
    packages = []
    current = None
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line == "[[package]]":
            current = {}
            packages.append(current)
            continue
        if current is None:
            continue
        if line.startswith("["):
            current = None
            continue
        m = re.match(r'^(name|version|source|checksum)\s*=\s*"([^"]*)"\s*$', line)
        if m:
            current[m.group(1)] = m.group(2)
    return [p for p in packages if p.get("name") and p.get("version")]


def section_value(text, section, key):
    in_section = False
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("[") and line.endswith("]"):
            in_section = line == "[%s]" % section
            continue
        if in_section:
            m = re.match(r'^%s\s*=\s*"([^"]*)"' % re.escape(key), line)
            if m:
                return m.group(1)
    return None


def package_license(toml_path):
    try:
        text = toml_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    in_package = False
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("[") and line.endswith("]"):
            in_package = line == "[package]"
            continue
        if not in_package:
            continue
        m = re.match(r'^license\s*=\s*"([^"]+)"', line)
        if m:
            return m.group(1).strip()
    return None


def normalize_license(expr):
    if not expr:
        return "NOASSERTION"
    expr = re.sub(r"\s*/\s*", " OR ", expr.strip())
    expr = re.sub(r"\s+(or|and|with)\s+", lambda m: " " + m.group(1).upper() + " ", expr)
    expr = re.sub(r"\s+", " ", expr).strip()
    return expr or "NOASSERTION"


def license_tokens(expr):
    tokens = []
    for part in re.split(r"[()\s]+", expr or ""):
        if not part or part in ("AND", "OR", "WITH", "and", "or", "with"):
            continue
        if part not in tokens:
            tokens.append(part)
    return tokens


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def crate_dir(roots, name, version):
    target = "%s-%s" % (name, version)
    for root in roots:
        direct = root / target
        if (direct / "Cargo.toml").is_file():
            return direct
        if root.is_dir():
            for child in sorted(root.iterdir()):
                candidate = child / target
                if (candidate / "Cargo.toml").is_file():
                    return candidate
    return None


def parse_shell_lock(path):
    values = {}
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)=(.*)$", line)
        if m:
            values[m.group(1)] = m.group(2).strip().strip('"').strip("'")
    return values


def load_pin(pin_json, lock_path, version_override=None,
             version_num_override=None, version_revision_override=None):
    pin = {
        "repository": None,
        "branch": None,
        "commit": None,
        "try_signal_commit": None,
        "version": "unknown",
        "version_num": None,
        "version_revision": None,
        "branch_tip_at_build": None,
        "branch_ahead_by": None,
        "fork_pending_patches": [],
        "fork_pending_patches_count": 0,
        "pin_source": "lock-file",
        "pin_sha256": None,
        "pin_path": None,
    }
    if pin_json is not None:
        if not pin_json.is_file():
            die("pin JSON not found: %s" % pin_json)
        raw = pin_json.read_bytes()
        try:
            data = json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeDecodeError) as exc:
            die("invalid pin JSON %s: %s" % (pin_json, exc))
        if not isinstance(data, dict):
            die("pin JSON must be an object: %s" % pin_json)
        pin.update({
            "repository": data.get("libtorrent_repository") or data.get("repository"),
            "branch": data.get("libtorrent_branch") or data.get("branch"),
            "commit": data.get("libtorrent_commit") or data.get("commit"),
            "try_signal_commit": data.get("try_signal_commit"),
            "version": data.get("libtorrent_version") or "unknown",
            "version_num": data.get("libtorrent_version_num"),
            "version_revision": data.get("libtorrent_version_revision"),
            "branch_tip_at_build": data.get("libtorrent_branch_tip")
            or data.get("branch_tip_at_build"),
            "branch_ahead_by": data.get("libtorrent_branch_ahead_by")
            if "libtorrent_branch_ahead_by" in data else data.get("branch_ahead_by"),
            "fork_pending_patches": data.get("fork_pending_patches") or [],
            "fork_pending_patches_count": len(data.get("fork_pending_patches") or []),
            "pin_source": "pin-json",
            "pin_sha256": sha256_bytes(raw),
            "pin_path": pin_json.name,
        })
    elif lock_path is not None and lock_path.is_file():
        lock = parse_shell_lock(lock_path)
        pin["repository"] = lock.get("NS_LIBTORRENT_REPOSITORY")
        pin["branch"] = lock.get("NS_LIBTORRENT_BRANCH")
        pin["commit"] = lock.get("NS_LIBTORRENT_COMMIT")
        pin["try_signal_commit"] = lock.get("NS_LIBTORRENT_TRY_SIGNAL_COMMIT")
        pin["pin_path"] = lock_path.name
    else:
        die("no libtorrent pin available (pass --pin-json or --pin-lock)")
    # The lock file only pins the commit. When a local build prefix is
    # available, callers may supply the version macros from its installed
    # libtorrent/version.hpp; never overwrite values from a pin JSON.
    if (not pin.get("version") or pin.get("version") == "unknown") \
            and version_override:
        pin["version"] = version_override
    if pin.get("version_num") in (None, "") and version_num_override:
        pin["version_num"] = (int(version_num_override)
                              if str(version_num_override).isdigit()
                              else version_num_override)
    if not pin.get("version_revision") and version_revision_override:
        pin["version_revision"] = version_revision_override
    commit = (pin.get("commit") or "").strip()
    if not re.match(r"^[0-9a-fA-F]{40}$", commit):
        die("libtorrent pin commit must be a 40-hex SHA, got %r" % (pin.get("commit"),))
    pin["commit"] = commit.lower()
    if not isinstance(pin["fork_pending_patches"], list):
        die("fork_pending_patches must be a list")
    pin["fork_pending_patches_count"] = len(pin["fork_pending_patches"])
    return pin


def extract_version(name, basename):
    lower = basename.lower()
    probe = lower[3:] if lower.startswith("lib") else lower
    if probe.startswith(name.lower()):
        rest = probe[len(name):]
    else:
        rest = probe
    m = re.search(r"(\d+(?:[._]\d+)*)", rest)
    if m:
        return m.group(1).replace("_", ".")
    return "unknown"


def classify_library(rel, pin):
    base = os.path.basename(rel)
    lower = base.lower()
    if lower.endswith(SKIP_SUFFIXES):
        return None
    if not lower.endswith(RUNTIME_SUFFIXES) and ".so." not in lower and ".dylib" not in lower:
        return None
    stem = lower
    for prefix in SDK_LIB_PREFIXES:
        if stem.startswith(prefix):
            return None
    if lower in ("nodestone.dll",) or lower.startswith("nodestone-sdk-"):
        return None
    for pattern, name, license_expr, website in KB_RULES:
        if re.search(pattern, lower):
            version = pin["version"] if name == "libtorrent" else extract_version(name, base)
            if version in (None, "", "unknown"):
                version = "unknown"
            return {
                "name": name,
                "version": str(version),
                "license": license_expr or "BSD-3-Clause",
                "website": website,
                "is_libtorrent": name == "libtorrent",
            }
    return {"unknown": True, "basename": base}


def walk_regular_files(root):
    result = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        dirnames[:] = [d for d in dirnames if not os.path.islink(os.path.join(dirpath, d))]
        for name in filenames:
            path = Path(dirpath) / name
            if path.is_symlink() or not path.is_file():
                continue
            result.append(posix_rel(path, root))
    return sorted(result)


def add_component(components, comp):
    components.append(comp)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Generate deterministic CycloneDX 1.5 SBOM.")
    parser.add_argument("--bundle-dir", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--name", default="nodestone-sdk")
    parser.add_argument("--sdk-version", default=None)
    parser.add_argument("--sdk-commit", default="")
    parser.add_argument("--target", default="unknown")
    parser.add_argument("--abi", default="0")
    parser.add_argument("--ncp-version", default="")
    parser.add_argument("--cargo-lock", default=None)
    parser.add_argument("--cargo-registry", action="append", default=[])
    parser.add_argument("--cargo-toml", default=None)
    parser.add_argument("--repo-root", default=None)
    parser.add_argument("--pin-json", default=None)
    parser.add_argument("--pin-lock", default=None)
    parser.add_argument("--libtorrent-version", default=None,
                        help="fallback version when pin has no version")
    parser.add_argument("--libtorrent-version-num", default=None)
    parser.add_argument("--libtorrent-version-revision", default=None)
    parser.add_argument("--workflow-ref", default="")
    parser.add_argument("--runner-image", default="")
    parser.add_argument("--source-date-epoch", type=int, default=None)
    args = parser.parse_args(argv)

    bundle = Path(args.bundle_dir).resolve()
    if not bundle.is_dir():
        die("bundle dir not found: %s" % bundle)
    script_repo = Path(__file__).resolve().parent.parent
    repo_root = Path(args.repo_root) if args.repo_root else script_repo
    cargo_toml = Path(args.cargo_toml) if args.cargo_toml else repo_root / "Cargo.toml"
    sdk_version = args.sdk_version
    if not sdk_version and cargo_toml.is_file():
        sdk_version = section_value(cargo_toml.read_text(encoding="utf-8"), "workspace.package", "version")
    if not sdk_version:
        die("SDK version not provided and not found in %s" % cargo_toml)
    cargo_lock = Path(args.cargo_lock) if args.cargo_lock else repo_root / "Cargo.lock"
    pin_json = Path(args.pin_json) if args.pin_json else None
    if args.pin_json and not pin_json.is_file():
        die("pin JSON not found: %s" % args.pin_json)
    pin_lock = Path(args.pin_lock) if args.pin_lock else repo_root / "cmake" / "libtorrent-ns.lock"
    pin = load_pin(pin_json, pin_lock, args.libtorrent_version,
                   args.libtorrent_version_num,
                   args.libtorrent_version_revision)

    epoch = args.source_date_epoch
    if epoch is None:
        env_epoch = os.environ.get("SOURCE_DATE_EPOCH", "").strip()
        epoch = int(env_epoch) if env_epoch.isdigit() else 0
    timestamp = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(epoch))

    # Locate cargo registry roots.
    registry_roots = []
    for item in args.cargo_registry:
        registry_roots.extend(Path(p) for p in item.split(os.pathsep) if p)
    if not registry_roots:
        cargo_home = os.environ.get("CARGO_HOME")
        home = Path(cargo_home) if cargo_home else Path.home() / ".cargo"
        src = home / "registry" / "src"
        if src.is_dir():
            registry_roots.extend(sorted(p for p in src.iterdir() if p.is_dir()))
    missing_license = []

    components = []
    identities = []

    # 1. Cargo.lock registry dependencies.
    lock_packages = parse_cargo_lock(cargo_lock)
    rust_pkgs = [p for p in lock_packages if p.get("source", "").startswith("registry+")]
    for pkg in sorted(rust_pkgs, key=lambda p: (p["name"], p["version"], p.get("source", ""))):
        name, version = pkg["name"], pkg["version"]
        cdir = crate_dir(registry_roots, name, version)
        expr = None
        if cdir is not None:
            expr = package_license(cdir / "Cargo.toml")
        if not expr:
            expr = CARGO_LICENSES.get("%s@%s" % (name, version))
        if not expr:
            die("license unknown for Cargo crate %s %s (not in registry and not in fallback table)" % (name, version))
        expr = normalize_license(expr)
        bom_ref = "cargo:%s@%s" % (name, version)
        comp = {
            "type": "library",
            "bom-ref": bom_ref,
            "name": name,
            "version": version,
            "licenses": [{"expression": expr}],
            "purl": "pkg:cargo/%s@%s" % (name, version),
            "externalReferences": [{"type": "distribution", "url": "https://crates.io/crates/%s" % name}],
            "properties": [
                {"name": "nodestone:kind", "value": "cargo"},
                {"name": "nodestone:source", "value": pkg.get("source", "")},
            ],
        }
        if pkg.get("checksum"):
            comp["properties"].append({"name": "nodestone:lock_checksum", "value": pkg["checksum"]})
        if cdir is None:
            comp["properties"].append({"name": "nodestone:metadata_source", "value": "fallback-table"})
        add_component(components, comp)
        identities.append(bom_ref)

    # 2. Runtime libraries actually present in the staged bundle.
    runtime_names = set()
    libtorrent_files = []
    for rel in walk_regular_files(bundle):
        info = classify_library(rel, pin)
        if not info:
            # Files outside runtime libraries (headers, docs, metadata) are
            # intentionally not SBOM components.
            continue
        if info.get("unknown"):
            die("unrecognised bundled runtime library %s (%s); add it to KB_RULES in gen-sbom.py"
                % (rel, info["basename"]))
        data = (bundle / rel).read_bytes()
        digest = sha256_bytes(data)
        runtime_names.add(info["name"])
        bom_ref = "obj:%s" % rel
        props = [
            {"name": "nodestone:kind", "value": "bundled-library"},
            {"name": "nodestone:path", "value": rel},
            {"name": "nodestone:bytes", "value": str(len(data))},
            {"name": "nodestone:linkage", "value": "dynamic"},
        ]
        if info["is_libtorrent"]:
            libtorrent_files.append(rel)
            props.extend([
                {"name": "nodestone:libtorrent_commit", "value": pin["commit"]},
                {"name": "nodestone:libtorrent_version", "value": str(pin["version"])},
                {"name": "nodestone:libtorrent_version_revision", "value": str(pin.get("version_revision"))},
                {"name": "nodestone:libtorrent_branch", "value": str(pin.get("branch") or "")},
                {"name": "nodestone:libtorrent_pin_source", "value": pin["pin_source"]},
                {"name": "nodestone:libtorrent_pin_sha256", "value": str(pin.get("pin_sha256") or "")},
                {"name": "nodestone:libtorrent_fork_pending_patches",
                 "value": json.dumps(pin["fork_pending_patches"], sort_keys=True, separators=(",", ":"))},
            ])
        comp = {
            "type": "library",
            "bom-ref": bom_ref,
            "name": info["name"],
            "version": info["version"],
            "hashes": [{"alg": "SHA-256", "content": digest}],
            "licenses": [{"expression": info["license"]}],
            "purl": "pkg:generic/%s@%s" % (info["name"], info["version"]),
            "externalReferences": [{"type": "website", "url": info["website"]}],
            "properties": props,
        }
        add_component(components, comp)
        identities.append(bom_ref)

    if not libtorrent_files:
        die("bundle contains no libtorrent runtime library")

    # 3. Deterministic libtorrent pin component (even if its file has a
    #    different name the pin facts are recorded once in a stable place).
    pin_ref = "libtorrent:pin"
    pin_props = [
        {"name": "nodestone:kind", "value": "libtorrent-pin"},
        {"name": "nodestone:libtorrent_repository", "value": str(pin.get("repository") or "")},
        {"name": "nodestone:libtorrent_branch", "value": str(pin.get("branch") or "")},
        {"name": "nodestone:libtorrent_commit", "value": pin["commit"]},
        {"name": "nodestone:libtorrent_version", "value": str(pin["version"])},
        {"name": "nodestone:libtorrent_version_revision", "value": str(pin.get("version_revision"))},
        {"name": "nodestone:libtorrent_try_signal_commit", "value": str(pin.get("try_signal_commit") or "")},
        {"name": "nodestone:libtorrent_branch_tip_at_build", "value": str(pin.get("branch_tip_at_build") or "")},
        {"name": "nodestone:libtorrent_branch_ahead_by", "value": str(pin.get("branch_ahead_by"))},
        {"name": "nodestone:libtorrent_pin_source", "value": pin["pin_source"]},
        {"name": "nodestone:libtorrent_pin_path", "value": str(pin.get("pin_path") or "")},
        {"name": "nodestone:libtorrent_pin_sha256", "value": str(pin.get("pin_sha256") or "")},
        {"name": "nodestone:libtorrent_fork_pending_patches",
         "value": json.dumps(pin["fork_pending_patches"], sort_keys=True, separators=(",", ":"))},
    ]
    components.append({
        "type": "library",
        "bom-ref": pin_ref,
        "name": "libtorrent",
        "version": str(pin["version"]),
        "licenses": [{"expression": "BSD-3-Clause"}],
        "purl": "pkg:generic/libtorrent@%s" % pin["version"],
        "externalReferences": [{"type": "website", "url": "https://www.libtorrent.org/"}],
        "properties": pin_props,
    })
    identities.append(pin_ref)

    # 4. Statically compiled third-party build inputs.
    static_candidates = list(STATIC_COMPONENTS)
    if os.environ.get("NODESTONE_OPENSSL_STATIC", "").strip().lower() in (
        "1", "true", "yes", "on",
    ):
        static_candidates.append((
            "openssl", os.environ.get("NODESTONE_OPENSSL_VERSION") or "3.6.2",
            "Apache-2.0", "https://www.openssl.org/",
            "minimal static build linked into libtorrent",
        ))
    if any(p["name"] == "libsqlite3-sys" for p in rust_pkgs):
        static_candidates.append((
            "sqlite", "bundled", "blessing", "https://www.sqlite.org/",
            "compiled in through rusqlite/libsqlite3-sys bundled feature",
        ))
    if not any(c.get("name") == "zlib" for c in components):
        static_candidates.append((
            "zlib", "unknown", "Zlib", "https://zlib.net/",
            "linked into libtorrent or the SDK runtime",
        ))
    for name, version, license_expr, website, note in static_candidates:
        if name in runtime_names and name not in ("boost",):
            continue
        if name == "boost" and any(c.get("name") == "boost" for c in components):
            continue
        bom_ref = "static:%s" % name
        if name == "nlohmann-json":
            header = repo_root / "third_party" / "nlohmann" / "json.hpp"
            if header.is_file():
                head = header.read_text(encoding="utf-8", errors="replace")[:20000]
                parts = []
                for macro in ("MAJOR", "MINOR", "PATCH"):
                    m = re.search(r"#define NLOHMANN_JSON_VERSION_%s (\d+)" % macro, head)
                    parts.append(m.group(1) if m else None)
                if all(parts):
                    version = ".".join(parts)
        components.append({
            "type": "library",
            "bom-ref": bom_ref,
            "name": name,
            "version": version,
            "licenses": [{"expression": license_expr}],
            "purl": "pkg:generic/%s@%s" % (name, version),
            "externalReferences": [{"type": "website", "url": website}],
            "properties": [
                {"name": "nodestone:kind", "value": "static-build-input"},
                {"name": "nodestone:linkage", "value": "static"},
                {"name": "nodestone:note", "value": note},
            ],
        })
        identities.append(bom_ref)

    components.sort(key=lambda c: c["bom-ref"])
    identities = sorted(set(identities))
    seed = "nodestone-sbom-v1|%s|%s|%s|%s" % (
        sdk_version, args.sdk_commit, args.target, "|".join(identities))
    serial = "urn:uuid:%s" % uuid.uuid5(uuid.NAMESPACE_URL, seed)

    root_component = {
        "type": "application",
        "bom-ref": "sdk",
        "name": args.name,
        "version": sdk_version,
        "licenses": [{"expression": "Apache-2.0"}],
        "purl": "pkg:generic/%s@%s" % (args.name, sdk_version),
        "externalReferences": [
            {"type": "vcs", "url": "https://github.com/NodeStoneDev/NodeStoneSDK"},
        ],
        "properties": [
            {"name": "nodestone:sdk_version", "value": sdk_version},
            {"name": "nodestone:sdk_commit", "value": args.sdk_commit},
            {"name": "nodestone:target", "value": args.target},
            {"name": "nodestone:abi", "value": str(args.abi)},
            {"name": "nodestone:ncp_version", "value": args.ncp_version},
            {"name": "nodestone:libtorrent_commit", "value": pin["commit"]},
            {"name": "nodestone:libtorrent_version", "value": str(pin["version"])},
            {"name": "nodestone:libtorrent_version_revision", "value": str(pin.get("version_revision"))},
            {"name": "nodestone:libtorrent_pin_source", "value": pin["pin_source"]},
            {"name": "nodestone:libtorrent_pin_sha256", "value": str(pin.get("pin_sha256") or "")},
            {"name": "nodestone:workflow_ref", "value": args.workflow_ref},
            {"name": "nodestone:runner_image", "value": args.runner_image},
        ],
    }

    doc = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": serial,
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": {
                "components": [{
                    "type": "application",
                    "author": "NodeStone",
                    "name": "nodestone-gen-sbom",
                    "version": "1.0.0",
                }]
            },
            "component": root_component,
        },
        "components": components,
        "dependencies": [{
            "ref": "sdk",
            "dependsOn": [c["bom-ref"] for c in components],
        }],
    }

    out = Path(args.out)
    if out.parent and not out.parent.exists():
        out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(doc, sort_keys=True, separators=(",", ":")) + "\n",
                   encoding="utf-8", newline="\n")
    print("sbom: %s (%d components)" % (out, len(components)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
