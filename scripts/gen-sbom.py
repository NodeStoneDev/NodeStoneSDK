#!/usr/bin/env python3
"""Generate a CycloneDX 1.5 SBOM for a Nodestone native bundle.

Why this exists
---------------
A release bundle is a zip of a shared library plus its transitive DLL/.so
closure. Without an inventory, "what is actually in the box" is unknowable
except by hand-running `objdump`/`ldd`, which is not evidence a third party can
check offline. This script produces that inventory in a standard format, so a
reviewer can diff two releases, feed the result to a scanner, and see exactly
which upstream component each bundled object is.

Design constraints
------------------
* Standard format only. The output validates against the official CycloneDX 1.5
  JSON schema (`schema/bom-1.5.schema.json` upstream); nothing here invents
  fields.
* Runs anywhere. Pure Python 3.8+, standard library only. No CI, no network, no
  `objdump`, no `readelf`, no `pefile`. PE and ELF are parsed directly.
* Deterministic. The same bundle in produces the same bytes out: the timestamp
  comes from SOURCE_DATE_EPOCH, the serial number is a UUIDv5 over the sorted
  component set, and the JSON is emitted with sorted keys. Two builds of the same
  commit therefore produce identical SBOMs, which is what makes the file worth
  anything as a comparison baseline.
* Versions come from the binaries where the binary carries them (PE version
  resource, ELF SONAME), and from an explicit knowledge base otherwise. The
  knowledge base is data, in this file, reviewable in a diff.

Usage
-----
    scripts/gen-sbom.py --bundle-dir dist/nodestone-native-windows-x64 \
        --out dist/bom.json --checksums-out dist/checksums.txt

    # Explicit versions when the platform does not embed them (Linux .so files
    # usually do not), typically produced by the CI dependency step:
    scripts/gen-sbom.py --bundle-dir DEST --out bom.json \
        --deps-json build/deps.json

`--deps-json` is a flat {"<filename>": {"version": "...", ...}} map that
overrides or supplements what the binaries report. Anything still unknown is
reported as version "unknown" rather than guessed — an honest gap is useful, a
fabricated version is not.

Exit codes: 0 success, 1 on an unreadable bundle or a component that cannot be
identified, 2 on bad arguments.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import struct
import sys

import msyspath
import uuid

TOOL_NAME = "nodestone-gen-sbom"
TOOL_VERSION = "1.0.0"

# Rendered into every SBOM so the file explains its own conventions.
KB_NOTE = (
    "Component identity (name, licence, upstream) is resolved from a table held in "
    "scripts/gen-sbom.py; versions come from the binary itself where it carries one "
    "(PE version resource, ELF SONAME) and from --deps-json otherwise. "
    "An 'unknown' version means the binary did not report one."
)


# ---------------------------------------------------------------------------
# Knowledge base: bundled-object basename -> component identity.
#
# Ordered: the first matching pattern wins, so put the specific patterns first.
# Each entry: (regex, component name, SPDX licence expression, upstream URL,
#              purl namespace/name hint)
#
# Names are the upstream projects, not the MSYS2/distro package names, because a
# consumer scanning the SBOM cares about "OpenSSL 3.6.2", not
# "mingw-w64-ucrt-x86_64-openssl".
# ---------------------------------------------------------------------------
KNOWLEDGE_BASE = [
    # --- the SDK and its immediate dependency -----------------------------
    (r"^nodestone\.(dll|so|dylib)$", "NodestoneSDK", "Apache-2.0",
     "https://github.com/NodeStoneDev/NodeStoneSDK", "nodestone"),
    (r"^libnodestone\.", "NodestoneSDK", "Apache-2.0",
     "https://github.com/NodeStoneDev/NodeStoneSDK", "nodestone"),
    (r"^libtorrent-rasterbar\.", "libtorrent", "BSD-3-Clause",
     "https://github.com/NodeStoneDev/libtorrent-ns", "libtorrent"),

    # --- TLS / crypto -----------------------------------------------------
    # OpenSSL 3.x relicensed to Apache-2.0 (the 1.1.x line was dual
    # OpenSSL/SSLeay, which is why the version matters for the licence claim).
    (r"^(libssl|libcrypto)([-.].*)?\.(dll|so)", "OpenSSL", "Apache-2.0",
     "https://github.com/openssl/openssl", "openssl"),

    # --- HTTP -------------------------------------------------------------
    (r"^libcurl([-.].*)?\.(dll|so)", "curl", "curl",
     "https://github.com/curl/curl", "curl"),
    (r"^libnghttp2([-.].*)?\.(dll|so)", "nghttp2", "MIT",
     "https://github.com/nghttp2/nghttp2", "nghttp2"),
    (r"^libnghttp3([-.].*)?\.(dll|so)", "nghttp3", "MIT",
     "https://github.com/ngtcp2/nghttp3", "nghttp3"),
    (r"^libngtcp2([-.].*)?\.(dll|so)", "ngtcp2", "MIT",
     "https://github.com/ngtcp2/ngtcp2", "ngtcp2"),
    # A separate object: the OpenSSL glue for ngtcp2's TLS calls.
    (r"^libngtcp2_crypto_(ossl|gnutls|wolfssl)([-.].*)?\.(dll|so)", "ngtcp2-crypto",
     "MIT", "https://github.com/ngtcp2/ngtcp2", "ngtcp2"),
    (r"^libssh2([-.].*)?\.(dll|so)", "libssh2", "BSD-3-Clause",
     "https://github.com/libssh2/libssh2", "libssh2"),

    # --- content encodings ------------------------------------------------
    (r"^(zlib1|libz)([-.].*)?\.(dll|so)", "zlib", "Zlib",
     "https://github.com/madler/zlib", "zlib"),
    (r"^libzstd([-.].*)?\.(dll|so)", "zstd", "BSD-3-Clause",
     "https://github.com/facebook/zstd", "zstd"),
    # The three brotli objects carry no separator between the component name and
    # the sublibrary (libbrotlicommon.dll, libbrotlidec.dll), so the separator
    # group has to be optional here.
    (r"^libbrotli(common|dec|enc)([-.].*)?\.(dll|so)", "brotli", "MIT",
     "https://github.com/google/brotli", "brotli"),

    # --- storage ----------------------------------------------------------
    (r"^libsqlite3([-.].*)?\.(dll|so)", "SQLite", "blessing",
     "https://sqlite.org/", "sqlite3"),

    # --- public-suffix / IDN ---------------------------------------------
    (r"^libpsl([-.].*)?\.(dll|so)", "libpsl", "MIT",
     "https://github.com/rockdaboot/libpsl", "libpsl"),
    # LGPL: see docs/reproducible-build.md, "LGPL 与打包" — dynamic linking only.
    (r"^libidn2([-.].*)?\.(dll|so)", "libidn2", "LGPL-3.0-or-later",
     "https://gitlab.com/libidn/libidn2", "libidn2"),
    (r"^libunistring([-.].*)?\.(dll|so)", "libunistring", "LGPL-3.0-or-later",
     "https://git.savannah.gnu.org/git/libunistring.git", "libunistring"),
    (r"^libiconv([-.].*)?\.(dll|so)", "libiconv", "LGPL-2.1-or-later",
     "https://git.savannah.gnu.org/git/libiconv.git", "libiconv"),
    (r"^libcharset([-.].*)?\.(dll|so)", "libiconv", "LGPL-2.1-or-later",
     "https://git.savannah.gnu.org/git/libiconv.git", "libiconv"),
    (r"^libintl([-.].*)?\.(dll|so)", "gettext-runtime", "LGPL-2.1-or-later",
     "https://git.savannah.gnu.org/git/gettext.git", "gettext"),

    # --- toolchain runtime ------------------------------------------------
    # Shipped because MinGW links these dynamically. GPLv3 with the GCC Runtime
    # Library Exception; the exception is what makes redistribution of a
    # proprietary/other-licensed program linked against them lawful. Named here
    # so the SBOM does not silently omit two GPL-licensed objects.
    (r"^libstdc\+\+([-.].*)?\.(dll|so)", "GCC libstdc++", "GPL-3.0-or-later WITH GCC-exception-3.1",
     "https://gcc.gnu.org/", "gcc"), 
    (r"^libgcc_s([-_.].*)?\.(dll|so)", "GCC libgcc", "GPL-3.0-or-later WITH GCC-exception-3.1",
     "https://gcc.gnu.org/", "gcc"),
    (r"^libwinpthread([-.].*)?\.(dll|so)", "mingw-w64 winpthreads", "MIT AND BSD-3-Clause",
     "https://github.com/mingw-w64/mingw-w64", "mingw-w64"),
    (r"^libgomp([-.].*)?\.(dll|so)", "GCC libgomp", "GPL-3.0-or-later WITH GCC-exception-3.1",
     "https://gcc.gnu.org/", "gcc"),
    (r"^libatomic([-.].*)?\.(dll|so)", "GCC libatomic", "GPL-3.0-or-later WITH GCC-exception-3.1",
     "https://gcc.gnu.org/", "gcc"),

    # --- Linux-only chain ---------------------------------------------------
    # The Linux bundle picks up curl's full TLS/SASL/LDAP closure from the
    # distro, which the Windows build does not. Every one of these is a licence
    # obligation, so each is named rather than lumped into "system libraries".
    (r"^libgnutls([-.].*)?\.(dll|so)", "GnuTLS", "LGPL-2.1-or-later",
     "https://www.gnutls.org/", "gnutls"),
    (r"^libnettle([-.].*)?\.(dll|so)", "nettle", "LGPL-3.0-or-later",
     "https://www.lysator.liu.se/~nisse/nettle/", "nettle"),
    (r"^libhogweed([-.].*)?\.(dll|so)", "nettle", "LGPL-3.0-or-later",
     "https://www.lysator.liu.se/~nisse/nettle/", "nettle"),
    (r"^libgmp([-.].*)?\.(dll|so)", "GMP", "LGPL-3.0-or-later",
     "https://gmplib.org/", "gmp"),
    (r"^libtasn1([-.].*)?\.(dll|so)", "libtasn1", "LGPL-2.1-or-later",
     "https://www.gnu.org/software/libtasn1/", "libtasn1"),
    (r"^libp11-kit([-.].*)?\.(dll|so)", "p11-kit", "BSD-3-Clause",
     "https://p11-glue.github.io/p11-glue/p11-kit.html", "p11-kit"),
    (r"^libffi([-.].*)?\.(dll|so)", "libffi", "MIT",
     "https://github.com/libffi/libffi", "libffi"),
    # MIT Kerberos: the krb5/gssapi set is under the MIT licence, not GPL.
    (r"^libkrb5([-.].*)?\.(dll|so)", "MIT Kerberos", "MIT",
     "https://web.mit.edu/kerberos/", "krb5"),
    (r"^libk5crypto([-.].*)?\.(dll|so)", "MIT Kerberos", "MIT",
     "https://web.mit.edu/kerberos/", "krb5"),
    (r"^libkrb5support([-.].*)?\.(dll|so)", "MIT Kerberos", "MIT",
     "https://web.mit.edu/kerberos/", "krb5"),
    (r"^libgssapi_krb5([-.].*)?\.(dll|so)", "MIT Kerberos", "MIT",
     "https://web.mit.edu/kerberos/", "krb5"),
    (r"^libcom_err([-.].*)?\.(dll|so)", "MIT Kerberos", "MIT",
     "https://web.mit.edu/kerberos/", "krb5"),
    (r"^libkeyutils([-.].*)?\.(dll|so)", "keyutils", "LGPL-2.1-or-later",
     "https://git.kernel.org/pub/scm/linux/kernel/git/dhowells/keyutils.git", "keyutils"),
    (r"^libssh([-.].*)?\.(dll|so)", "libssh", "LGPL-2.1-or-later",
     "https://www.libssh.org/", "libssh"),
    (r"^libsasl2([-.].*)?\.(dll|so)", "Cyrus SASL", "BSD-4-Clause-UC",
     "https://www.cyrusimap.org/sasl/", "cyrus-sasl"),
    (r"^libldap([-.].*)?\.(dll|so)", "OpenLDAP", "OLDAP-2.8",
     "https://www.openldap.org/", "openldap"),
    (r"^liblber([-.].*)?\.(dll|so)", "OpenLDAP", "OLDAP-2.8",
     "https://www.openldap.org/", "openldap"),
    (r"^librtmp([-.].*)?\.(dll|so)", "librtmp", "LGPL-2.1-or-later",
     "https://rtmpdump.mplayerhq.hu/", "rtmpdump"),
]

# Components that are compiled INTO the bundle but have no separate object:
# header-only or statically linked. Listed because a bundle with no file for them
# would otherwise read as "does not contain Boost", which is false -- and Boost is
# the single largest third-party code contribution now that the SDK's HTTP client
# is Boost.Beast rather than libcurl.
STATIC_COMPONENTS = [
    {
        "name": "Boost",
        "license": "BSL-1.0",
        "upstream": "https://www.boost.org/",
        "purl": "pkg:generic/boost",
        "scope": "required",
        "note": ("headers-only: Boost.Beast and Boost.Asio are compiled into "
                 "nodestone/libnodestone, Boost.System and the rest into "
                 "libtorrent. No Boost shared object ships, so this component "
                 "cannot be found by scanning the bundle."),
    },
    {
        "name": "nlohmann/json",
        "license": "MIT",
        "upstream": "https://github.com/nlohmann/json",
        "purl": "pkg:generic/nlohmann-json@3.11.3",
        "version": "3.11.3",
        "scope": "required",
        "note": "headers-only: vendored at third_party/nlohmann/json.hpp; compiled into the SDK.",
    },
]


# ---------------------------------------------------------------------------
# Components that a self-contained build links *into* the SDK library.
#
# These are the same projects that ship as separate objects in the default
# bundle, so they must not vanish from the SBOM when they stop being separate
# files: what a scanner reads is the inventory of code in the box, not the list
# of files. The workflow names them explicitly (--linked-static) rather than
# this script guessing from the build flags, so a bundle can never claim a
# component its build did not actually link.
# ---------------------------------------------------------------------------
# name -> (licence, upstream, purl name)
STATIC_LINK_KNOWLEDGE = {
    "libtorrent": ("BSD-3-Clause", "https://github.com/NodeStoneDev/libtorrent-ns", "libtorrent"),
    "OpenSSL": ("Apache-2.0", "https://github.com/openssl/openssl", "openssl"),
    "SQLite": ("blessing", "https://sqlite.org/", "sqlite3"),
    # zlib decodes gzip/deflate response bodies (src/inflate.cpp). A default
    # build imports zlib1.dll and the object rule above catches it; a
    # self-contained build links libz.a into nodestone.dll, which leaves no
    # file to scan and makes this entry the only record of the component.
    "zlib": ("Zlib", "https://github.com/madler/zlib", "zlib"),
    "GCC libstdc++": ("GPL-3.0-or-later WITH GCC-exception-3.1",
                      "https://gcc.gnu.org/", "libstdc++"),
    "GCC libgcc": ("GPL-3.0-or-later WITH GCC-exception-3.1",
                   "https://gcc.gnu.org/", "libgcc"),
    "mingw-w64 winpthreads": ("MIT AND BSD-3-Clause",
                              "https://github.com/mingw-w64/mingw-w64", "winpthreads"),
    # The Windows arm64 bundle is built in MSYS2's CLANGARM64, which links the
    # llvm-mingw C++ runtime instead of GNU's: libc++ (LLVM, with the standard
    # exception clause), compiler-rt builtins, and libunwind, which is the
    # MSYS2 package the release workflow and docs name (LLVM license too).
    "LLVM libc++": ("Apache-2.0 WITH LLVM-exception",
                    "https://libcxx.llvm.org/", "libcxx"),
    "LLVM compiler-rt": ("Apache-2.0 WITH LLVM-exception",
                         "https://compiler-rt.llvm.org/", "compiler-rt"),
    "LLVM libunwind": ("Apache-2.0 WITH LLVM-exception",
                       "https://github.com/llvm/llvm-project/tree/main/libunwind",
                       "libunwind"),
    # Clang's C++ drivers add these two to every link; they are not optional
    # parts of the SDL's runtime the way libc++ is.
    "LLVM libc++abi": ("Apache-2.0 WITH LLVM-exception",
                       "https://libcxxabi.llvm.org/", "libcxxabi"),
    "LLVM C++ headers": ("Apache-2.0 WITH LLVM-exception",
                         "https://libcxx.llvm.org/", "libcxx"),
}


# ---------------------------------------------------------------------------
# PE (Windows DLL) parsing: version resource + import table.
# ---------------------------------------------------------------------------

def _pe_sections(data, pe_off):
    """Return (sections, size_of_headers) for a PE image, or ([], 0)."""
    num_sections = struct.unpack_from("<H", data, pe_off + 6)[0]
    opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
    opt_off = pe_off + 24
    magic = struct.unpack_from("<H", data, opt_off)[0]
    # PE32+ is 0x20b, PE32 is 0x10b; DataDirectory sits at a different offset.
    dd_off = opt_off + (112 if magic == 0x20b else 96)
    sections = []
    sec_off = opt_off + opt_size
    for i in range(num_sections):
        base = sec_off + i * 40
        if base + 40 > len(data):
            break
        name = data[base:base + 8].rstrip(b"\0").decode("latin-1", "replace")
        vsize, vaddr, rawsize, rawptr = struct.unpack_from("<IIII", data, base + 8)
        sections.append({
            "name": name, "vaddr": vaddr, "vsize": vsize,
            "rawptr": rawptr, "rawsize": rawsize,
        })
    return sections, dd_off


def _rva_to_off(sections, rva):
    for s in sections:
        span = max(s["vsize"], s["rawsize"])
        if s["vaddr"] <= rva < s["vaddr"] + span:
            return s["rawptr"] + (rva - s["vaddr"])
    return None


def pe_imports(data):
    """DT_NEEDED equivalent for PE: the sorted set of imported DLL names."""
    if data[:2] != b"MZ":
        return []
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_off:pe_off + 4] != b"PE\0\0":
        return []
    sections, dd_off = _pe_sections(data, pe_off)
    # Data directory 1 = import table.
    imp_rva, imp_size = struct.unpack_from("<II", data, dd_off + 8)
    if not imp_rva:
        return []
    off = _rva_to_off(sections, imp_rva)
    if off is None:
        return []
    names = []
    while off + 20 <= len(data):
        orig, _ts, _fwd, name_rva, first = struct.unpack_from("<IIIII", data, off)
        if name_rva == 0 and first == 0:
            break
        no = _rva_to_off(sections, name_rva)
        if no is None:
            break
        end = data.find(b"\0", no)
        if end < 0:
            break
        names.append(data[no:end].decode("latin-1", "replace"))
        off += 20
    return sorted(set(names))


def _pe_version_strings(data, sections, rsrc_off):
    """Pull FileVersion/ProductVersion strings out of a PE version resource.

    Walks the resource tree properly (root -> type 16 -> name -> language) rather
    than scanning for the UTF-16 literal, because a .dll can carry several
    version blocks and only the first belongs to the module itself.
    """
    def entries(off, level):
        # IMAGE_RESOURCE_DIRECTORY is 16 bytes, then 8 bytes per entry.
        if off + 16 > len(data) or level > 3:
            return
        named, ids = struct.unpack_from("<HH", data, off + 12)
        pos = off + 16
        for _ in range(named + ids):
            if pos + 8 > len(data):
                return
            name_or_id, offset = struct.unpack_from("<II", data, pos)
            pos += 8
            is_dir = bool(offset & 0x80000000)
            sub = rsrc_off + (offset & 0x7FFFFFFF)
            if is_dir:
                yield from entries(sub, level + 1)
            else:
                yield sub  # IMAGE_RESOURCE_DATA_ENTRY

    result = {}
    for data_entry in entries(rsrc_off, 0):
        if data_entry + 16 > len(data):
            continue
        rva, size = struct.unpack_from("<II", data, data_entry)
        blob_off = _rva_to_off(sections, rva)
        if blob_off is None or not size:
            continue
        blob = data[blob_off:blob_off + size]
        # The StringFileInfo block is a run of NUL-terminated UTF-16LE pairs.
        for key in (b"FileVersion", b"ProductVersion", b"FileDescription"):
            idx = blob.find(key.decode("ascii").encode("utf-16-le"))
            if idx < 0:
                continue
            # Skip the key, its terminating NUL, then padding to a 4-byte bound.
            p = idx + len(key) * 2
            while p + 1 < len(blob) and blob[p:p + 2] == b"\0\0":
                p += 2
            end = p
            while end + 1 < len(blob) and blob[end:end + 2] != b"\0\0":
                end += 2
            try:
                val = blob[p:end].decode("utf-16-le").strip()
            except UnicodeDecodeError:
                continue
            if val and key.decode() not in result:
                result[key.decode()] = val
    return result


def pe_version(data):
    """Best-effort module version: PE FileVersion/ProductVersion, else None."""
    if data[:2] != b"MZ":
        return None
    try:
        pe_off = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe_off:pe_off + 4] != b"PE\0\0":
            return None
        sections, dd_off = _pe_sections(data, pe_off)
        # Data directory 2 = resource table.
        rsrc_rva, _rsrc_size = struct.unpack_from("<II", data, dd_off + 16)
        if not rsrc_rva:
            return None
        rsrc_off = _rva_to_off(sections, rsrc_rva)
        if rsrc_off is None:
            return None
        info = _pe_version_strings(data, sections, rsrc_off)
    except (struct.error, IndexError, ValueError):
        return None
    # ProductVersion is the upstream project's version, FileVersion the
    # distributor's build stamp; prefer the former, it is what an SBOM means.
    for key in ("ProductVersion", "FileVersion"):
        raw = info.get(key, "")
        if not raw:
            continue
        # MSYS2 stamps "3.6.2" or "2.1.3.0"; some tools emit commas instead.
        norm = re.sub(r"[\s,]+", ".", raw.strip()).strip(".")
        if re.fullmatch(r"\d+(\.\d+)+", norm):
            return norm
        return raw.strip()
    return None


# ---------------------------------------------------------------------------
# ELF (Linux .so) parsing: DT_NEEDED, DT_SONAME.
# ---------------------------------------------------------------------------

def elf_dynamic(data):
    """Return (needed[], soname|None) from an ELF64/ELF32 object."""
    if data[:4] != b"\x7fELF":
        return [], None
    is64 = data[4] == 2
    little = data[5] == 1
    end = "<" if little else ">"
    try:
        if is64:
            e_phoff = struct.unpack_from(end + "Q", data, 0x20)[0]
            e_phentsize, e_phnum = struct.unpack_from(end + "HH", data, 0x36)
        else:
            e_phoff = struct.unpack_from(end + "I", data, 0x1C)[0]
            e_phentsize, e_phnum = struct.unpack_from(end + "HH", data, 0x2A)

        loads, dyn = [], None
        for i in range(e_phnum):
            base = e_phoff + i * e_phentsize
            if is64:
                p_type = struct.unpack_from(end + "I", data, base)[0]
                p_offset = struct.unpack_from(end + "Q", data, base + 8)[0]
                p_vaddr = struct.unpack_from(end + "Q", data, base + 16)[0]
                p_filesz = struct.unpack_from(end + "Q", data, base + 32)[0]
            else:
                p_type = struct.unpack_from(end + "I", data, base)[0]
                p_offset = struct.unpack_from(end + "I", data, base + 4)[0]
                p_vaddr = struct.unpack_from(end + "I", data, base + 8)[0]
                p_filesz = struct.unpack_from(end + "I", data, base + 16)[0]
            if p_type == 1:            # PT_LOAD
                loads.append((p_vaddr, p_offset, p_filesz))
            elif p_type == 2:          # PT_DYNAMIC
                dyn = (p_offset, p_filesz)

        if dyn is None:
            return [], None

        def vaddr_to_off(vaddr):
            for p_vaddr, p_offset, p_filesz in loads:
                if p_vaddr <= vaddr < p_vaddr + p_filesz:
                    return p_offset + (vaddr - p_vaddr)
            return None

        fmt, size = (end + "qQ", 16) if is64 else (end + "iI", 8)
        needed, strtab_vaddr, soname_off = [], None, None
        d_off, d_size = dyn
        for off in range(d_off, d_off + d_size, size):
            tag, val = struct.unpack_from(fmt, data, off)
            if tag == 0:               # DT_NULL
                break
            if tag == 1:               # DT_NEEDED
                needed.append(val)
            elif tag == 5:             # DT_STRTAB
                strtab_vaddr = val
            elif tag == 14:            # DT_SONAME
                soname_off = val
        if strtab_vaddr is None:
            return [], None
        strtab = vaddr_to_off(strtab_vaddr)
        if strtab is None:
            return [], None

        def read_str(idx):
            end_i = data.find(b"\0", strtab + idx)
            return data[strtab + idx:end_i].decode("latin-1", "replace")

        names = sorted({read_str(i) for i in needed})
        soname = read_str(soname_off) if soname_off is not None else None
        return names, soname
    except (struct.error, IndexError, ValueError):
        return [], None


# ---------------------------------------------------------------------------
# Mach-O (macOS .dylib) parsing: LC_ID_DYLIB, LC_LOAD_DYLIB (and friends).
# ---------------------------------------------------------------------------

_MACHO_CPU_NAMES = {
    0x01000007: "x86_64",
    0x0100000C: "arm64",
    7: "i386",
    12: "arm",
}


def _macho_slice(data, base):
    """Parse one thin Mach-O image at base -> (needed[], install_name, cputype)."""
    if base + 28 > len(data):
        return [], None, None
    magic = struct.unpack_from("<I", data, base)[0]
    if magic not in (0xFEEDFACF, 0xFEEDFACE):
        return [], None, None
    is64 = magic == 0xFEEDFACF
    cputype = struct.unpack_from("<I", data, base + 4)[0]
    ncmds = struct.unpack_from("<I", data, base + 16)[0]
    off = base + (32 if is64 else 28)
    needed, install_name = [], None
    for _ in range(ncmds):
        if off + 8 > len(data):
            break
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        if cmdsize < 8:
            break
        if cmd in (0x0C, 0x18, 0x1F):   # LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB
            name_off = struct.unpack_from("<I", data, off + 8)[0]
            end = data.find(b"\0", off + name_off)
            if end > 0:
                needed.append(data[off + name_off:end].decode("utf-8", "replace"))
        elif cmd == 0x0D:               # LC_ID_DYLIB
            name_off = struct.unpack_from("<I", data, off + 8)[0]
            end = data.find(b"\0", off + name_off)
            if end > 0:
                install_name = data[off + name_off:end].decode("utf-8", "replace")
        off += cmdsize
    return needed, install_name, cputype


def macho_dynamic(data):
    """Return (needed_basenames[], install_name|None, archs[]) from a Mach-O dylib.

    Handles a thin image (one arch) and a fat/universal file written by lipo.
    Needed entries carry @rpath/@loader_path prefixes; the dependency graph is
    matched on the basename, the same way the ELF and PE paths do it.
    """
    if len(data) < 8:
        return [], None, []
    magic_be = struct.unpack_from(">I", data, 0)[0]
    slices = []
    if magic_be == 0xCAFEBABE:          # FAT_MAGIC: big-endian arch table
        nfat = struct.unpack_from(">I", data, 4)[0]
        for i in range(nfat):
            rec = 8 + i * 20
            if rec + 20 > len(data):
                break
            cputype, _sub, offset, _size, _align = struct.unpack_from(">IIIII", data, rec)
            slices.append((offset, cputype))
    else:
        slices.append((0, None))

    needed, install_name, archs = [], None, []
    for offset, fat_cpu in slices:
        try:
            n, ident, cpu = _macho_slice(data, offset)
        except (struct.error, IndexError, ValueError):
            continue
        if cpu is None:
            cpu = fat_cpu
        arch = _MACHO_CPU_NAMES.get(cpu)
        if arch and arch not in archs:
            archs.append(arch)
        for item in n:
            dep = item.rsplit("/", 1)[-1]
            if dep not in needed:
                needed.append(dep)
        if install_name is None and ident:
            install_name = ident
    return sorted(needed), install_name, archs


# ---------------------------------------------------------------------------
# Component classification
# ---------------------------------------------------------------------------

def load_overrides(path):
    """Read --deps-json into (per_file_overrides, per_component_versions).

    Two shapes are accepted. A flat {"<filename>": {"version": ...}} map is the
    hand-written form. The nodestone-build-deps/1 document that
    scripts/collect-deps.py writes is the automated form; it carries component
    versions keyed by component name, which is what the object names in the
    bundle map onto, so both are merged here rather than at every call site.
    """
    with open(path, "r", encoding="utf-8") as fh:
        doc = json.load(fh)
    if not isinstance(doc, dict):
        sys.exit("--deps-json must contain a JSON object: %s" % path)

    if doc.get("schema") == "nodestone-build-deps/1":
        per_file = {k: v for k, v in (doc.get("files") or {}).items()
                    if isinstance(v, dict)}
        per_component = dict(doc.get("components") or {})
        return per_file, per_component

    # Flat form: a value that names a component applies to that component, a
    # value with only a version applies to the one file it is keyed by.
    per_file = {}
    per_component = {}
    for k, v in doc.items():
        if not isinstance(v, dict):
            continue
        if v.get("name") and not v.get("version"):
            per_component[v["name"]] = v.get("version")
        else:
            per_file[k] = v
            if v.get("name") and v.get("version"):
                per_component[v["name"]] = v["version"]
    return per_file, per_component


# Component names whose version the build machine reports under a different key,
# because the object and the package do not share a name.
VERSION_ALIASES = {
    "ngtcp2-crypto": "ngtcp2",
    "Boost.Asio / Boost.System": "Boost",
}


def normalise_version(raw):
    """Reduce a version string the binary reports to a comparable dotted form.

    PE version resources are free text: MSYS2's nghttp2 reports
    "1.71.0.0 (MSVC release)". The dotted prefix is the version; the rest is a
    build remark. Keeping the remark would make the version uncomparable with
    the package database and pointless in a purl.
    """
    if not raw:
        return raw
    m = re.match(r"^\s*([0-9]+(?:\.[0-9]+)*)", raw)
    return m.group(1) if m else raw.strip()


def classify(basename, version_hint, overrides, component_versions=None):
    """Map a bundled object to a component record."""
    override = overrides.get(basename, {})
    ident = None
    for pattern, name, lic, upstream, purl_name in KNOWLEDGE_BASE:
        if re.search(pattern, basename, re.IGNORECASE):
            ident = (name, lic, upstream, purl_name)
            break
    if override.get("name"):
        ident = (
            override["name"],
            override.get("license", ident[1] if ident else "NOASSERTION"),
            override.get("upstream", ident[2] if ident else ""),
            override.get("purl_name", ident[3] if ident else None),
        )
    if ident is None:
        return None, None
    name, lic, upstream, purl_name = ident
    # Precedence: an explicit per-file version, then the version the binary
    # reports about itself, then the build-machine component version. The binary
    # wins over the build machine because it is the thing being shipped.
    machine_version = (component_versions or {}).get(name) or \
        (component_versions or {}).get(VERSION_ALIASES.get(name))
    version = (override.get("version") or version_hint
               or machine_version or "unknown")
    return (name, lic, upstream, purl_name), normalise_version(version)


def version_from_soname(basename, soname):
    """Linux libraries usually carry their version only in the SONAME.

    libcurl.so.4.7.0 -> 4.7.0, libssl.so.3 -> 3. The ".so.N" that ABI policy
    guarantees is a major version, not the release, so this is a floor, not the
    truth; --deps-json from the build machine takes precedence.

    A bundle usually ships both libcurl.so.4 (the SONAME symlink) and
    libcurl.so.4.7.0 (the real file). Both are read here and the longer version
    wins, so the SONAME does not drag a full version back down to its major.
    """
    best = None
    for candidate in (soname or "", basename):
        m = re.match(r"^.*?\.so\.([0-9][0-9.]*)$", candidate)
        if not m:
            continue
        found = m.group(1).rstrip(".")
        if best is None or found.count(".") > best.count("."):
            best = found
    return best


def version_from_dylib(basename, install_name):
    """macOS dylibs carry their release in the file name: libfoo.0.4.0.dylib.

    The install name only has the major (libfoo.0.dylib), so like the Linux
    SONAME path the candidate with the longer version wins.
    """
    best = None
    for candidate in (install_name or "", basename):
        m = re.match(r"^.*?\.([0-9][0-9.]*)\.dylib$", candidate)
        if not m:
            continue
        found = m.group(1).rstrip(".")
        if best is None or found.count(".") > best.count("."):
            best = found
    return best


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def is_binary_object(name):
    low = name.lower()
    return low.endswith(".dll") or ".so" in low or low.endswith(".dylib")


# ---------------------------------------------------------------------------
# SBOM assembly
# ---------------------------------------------------------------------------

def build_bom(args):
    bundle = os.path.abspath(args.bundle_dir)
    if not os.path.isdir(bundle):
        sys.exit("bundle directory not found: %s" % bundle)

    overrides = {}
    component_versions = {}
    if args.deps_json:
        overrides, component_versions = load_overrides(args.deps_json)

    # Locate the directory that holds the runtime objects.
    objdir = None
    for cand in ("bin", "lib"):
        p = os.path.join(bundle, cand)
        if os.path.isdir(p):
            objdir = p
            break
    if objdir is None:
        sys.exit("bundle has neither bin/ nor lib/: %s" % bundle)

    objects = {}
    for root, _dirs, files in os.walk(bundle):
        for f in files:
            p = os.path.join(root, f)
            if os.path.islink(p):
                continue
            objects[os.path.relpath(p, bundle).replace(os.sep, "/")] = p

    # Every bundled runtime object, plus anything else shipped (headers, CA
    # bundle). Shipped-but-not-code files still get a hash, because "what bytes
    # are in the box" is the question an SBOM answers.
    components = []
    checksums = []
    edges = {}          # bom-ref -> set(needed library basenames)

    for rel in sorted(objects):
        path = objects[rel]
        basename = os.path.basename(rel)
        digest = sha256_of(path)
        size = os.path.getsize(path)
        checksums.append((digest, rel, size))

        if not is_binary_object(basename):
            continue

        with open(path, "rb") as fh:
            data = fh.read()

        if data[:2] == b"MZ":
            version_hint = pe_version(data)
            needed = pe_imports(data)
            soname = None
            macho_archs = []
        elif data[:4] in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe",
                          b"\xca\xfe\xba\xbe"):
            needed, soname, macho_archs = macho_dynamic(data)
            version_hint = version_from_dylib(basename, soname)
        else:
            needed, soname = elf_dynamic(data)
            version_hint = version_from_soname(basename, soname)
            macho_archs = []

        ident, version = classify(basename, version_hint, overrides,
                                  component_versions)
        if ident is None:
            sys.exit(
                "unknown bundled object %s: add a KNOWLEDGE_BASE entry to %s "
                "rather than shipping an unidentified binary" % (rel, os.path.basename(__file__))
            )
        name, lic, upstream, purl_name = ident

        purl = None
        if purl_name:
            purl = "pkg:generic/%s@%s" % (purl_name, version)

        ref = "obj:" + rel
        component = {
            "type": "library",
            "bom-ref": ref,
            "name": name,
            "version": version,
            "hashes": [{"alg": "SHA-256", "content": digest}],
            "licenses": [{"expression": lic}],
            "properties": [
                {"name": "nodestone:path", "value": rel},
                {"name": "nodestone:bytes", "value": str(size)},
            ],
        }
        if purl:
            component["purl"] = purl
        if upstream:
            component["externalReferences"] = [{"type": "website", "url": upstream}]
        if soname and soname != basename:
            component["properties"].append({"name": "nodestone:soname", "value": soname})
        if macho_archs:
            component["properties"].append({
                "name": "nodestone:architectures",
                "value": ", ".join(macho_archs),
            })
        if version == "unknown":
            component["properties"].append({
                "name": "nodestone:version_source",
                "value": "not embedded in the binary and not supplied via --deps-json",
            })
        components.append(component)
        edges[ref] = set(needed)

    if not components:
        sys.exit("no identifiable runtime objects found under %s" % objdir)

    # Components that were linked in rather than shipped as objects. The
    # workflow lists them; anything it names but this table does not know is an
    # error, because an SBOM that silently drops a component is worse than one
    # that refuses to build.
    shipped_names = {c["name"] for c in components if c["bom-ref"].startswith("obj:")}
    for spec in getattr(args, "linked_static", None) or []:
        name, _, version = spec.partition("@")
        name = name.strip()
        version = version.strip()
        if not name:
            sys.exit("--linked-static needs a component name")
        if name not in STATIC_LINK_KNOWLEDGE:
            sys.exit(
                "--linked-static %s: add an entry to STATIC_LINK_KNOWLEDGE in %s "
                "rather than declaring an unidentified component"
                % (name, os.path.basename(__file__)))
        if name in shipped_names:
            sys.exit(
                "--linked-static %s: the bundle already ships it as an object; "
                "declaring it static as well would double-count it" % name)
        lic, upstream, purl_name = STATIC_LINK_KNOWLEDGE[name]
        ref = "static:" + re.sub(r"[^A-Za-z0-9._-]+", "-", name).lower().strip("-")
        comp = {
            "type": "library",
            "bom-ref": ref,
            "name": name,
            "version": version or "unknown",
            "licenses": [{"expression": lic}],
            "externalReferences": [{"type": "website", "url": upstream}],
            "properties": [
                {"name": "nodestone:linkage", "value": "static"},
                {"name": "nodestone:note",
                 "value": "linked into the SDK library; no separate file exists to hash"},
            ],
        }
        if purl_name and version:
            comp["purl"] = "pkg:generic/%s@%s" % (purl_name, version)
        components.append(comp)

    # Header-only / statically linked dependencies, as first-class components.
    for spec in STATIC_COMPONENTS:
        ref = "static:" + re.sub(r"[^A-Za-z0-9._-]+", "-", spec["name"]).lower()
        version = spec.get("version") or component_versions.get(
            spec["name"]) or component_versions.get(
                VERSION_ALIASES.get(spec["name"])) or "unknown"
        comp = {
            "type": "library",
            "bom-ref": ref,
            "name": spec["name"],
            "version": version,
            "licenses": [{"expression": spec["license"]}],
            "scope": spec["scope"],
            "properties": [{"name": "nodestone:linkage", "value": "static/header-only"}],
        }
        if spec.get("upstream"):
            comp["externalReferences"] = [{"type": "website", "url": spec["upstream"]}]
        if spec.get("purl"):
            comp["purl"] = re.sub(r"@[^@]*$", "", spec["purl"])
            if version != "unknown":
                comp["purl"] += "@" + version
        if spec.get("note"):
            comp["properties"].append({"name": "nodestone:note", "value": spec["note"]})
        components.append(comp)

    # Versions that are known from the build inputs rather than from the object
    # itself. libtorrent's DLL carries no version resource, and the SDK's own
    # version is a CMake project() value, so neither can be read out of the
    # bytes; leaving them "unknown" would understate what the SBOM knows.
    known_versions = {
        "libtorrent": args.libtorrent_version,
        "NodestoneSDK": args.sdk_version,
    }
    for comp in components:
        if comp.get("version", "unknown") != "unknown":
            continue
        known = known_versions.get(comp["name"])
        if not known:
            continue
        comp["version"] = known
        if comp.get("purl"):
            comp["purl"] = re.sub(r"@[^@]*$", "@" + known, comp["purl"])
        comp["properties"] = [
            p for p in comp.get("properties", [])
            if p["name"] != "nodestone:version_source"
        ]
        comp["properties"].append({
            "name": "nodestone:version_source",
            "value": "declared by the build inputs (native.json), not embedded "
                     "in the object",
        })

    # Resolve dependency edges: a NEEDED/import name that matches a bundled
    # basename becomes an edge; anything else is an OS component and is recorded
    # as such rather than silently dropped.
    by_basename = {os.path.basename(c["bom-ref"][4:]): c["bom-ref"]
                   for c in components if c["bom-ref"].startswith("obj:")}
    deps = []
    unresolved = set()
    for ref in sorted(edges):
        targets = []
        for need in sorted(edges[ref]):
            hit = by_basename.get(need)
            if hit and hit != ref:
                targets.append(hit)
            elif not hit:
                unresolved.add(need)
        deps.append({"ref": ref, "dependsOn": sorted(set(targets))})

    # The bundle itself, and the SDK object as the root.
    sdk_ref = None
    for c in components:
        ref_l = c["bom-ref"].lower()
        if c["name"] == "NodestoneSDK" and (
                "so" in ref_l or ref_l.endswith(".dll") or ref_l.endswith(".dylib")):
            sdk_ref = c["bom-ref"]
            break
    if sdk_ref is None:
        sdk_ref = next(c["bom-ref"] for c in components if c["name"] == "NodestoneSDK")

    metadata_props = []
    for key in ("sdk_commit", "libtorrent_commit", "libtorrent_version",
                "libtorrent_version_revision", "target", "abi", "ncp_version",
                "workflow_ref", "runner_image"):
        val = getattr(args, key, None)
        if val:
            metadata_props.append({"name": "nodestone:" + key, "value": str(val)})
    metadata_props.append({"name": "nodestone:identity_source", "value": KB_NOTE})

    # Deterministic timestamp: SOURCE_DATE_EPOCH if set, else the newest mtime in
    # the bundle (a property of the input, not of the machine running this).
    epoch = args.source_date_epoch
    if epoch is None:
        newest = max(os.path.getmtime(p) for p in objects.values())
        epoch = int(newest)
    stamp = datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc)
    timestamp = stamp.strftime("%Y-%m-%dT%H:%M:%SZ")

    # Deterministic serial: UUIDv5 over the sorted component identity set. Two
    # builds of the same tree get the same serial, so an SBOM diff is meaningful.
    # Hashless entries (header-only / statically linked components) have no file
    # to hash, so their purl plus version is their identity.
    def _identity(c):
        if c.get("hashes"):
            return "%s@%s:%s" % (c["name"], c.get("version", ""),
                                 c["hashes"][0]["content"])
        return "%s@%s:%s" % (c["name"], c.get("version", ""),
                             c.get("purl", "%s" % c["bom-ref"]))

    seed = "\n".join(
        _identity(c) for c in sorted(components, key=lambda c: c["bom-ref"])
    )
    serial = uuid.uuid5(uuid.NAMESPACE_URL, "nodestone-sbom:" + seed)

    bom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": "urn:uuid:%s" % serial,
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": [{
                "vendor": "Nodestone",
                "name": TOOL_NAME,
                "version": TOOL_VERSION,
            }],
            "component": {
                "type": "application",
                "bom-ref": "bundle",
                "name": args.name,
                "version": args.sdk_version,
                "properties": metadata_props,
            },
            "properties": [{"name": "nodestone:schema", "value":
                            "http://cyclonedx.org/schema/bom-1.5.schema.json"}],
        },
        "components": sorted(components, key=lambda c: c["bom-ref"]),
        "dependencies": sorted(deps, key=lambda d: d["ref"]) + [
            {"ref": "bundle", "dependsOn": [sdk_ref]}
        ],
    }
    # Imports that no bundled object satisfies are OS components (KERNEL32.dll,
    # api-ms-win-*, the glibc set). Recording them keeps the dependency graph
    # honest: an edge that goes nowhere is a fact about the bundle, not a defect
    # in this script, and leaving it out would make the graph look complete.
    if unresolved:
        bom["metadata"]["properties"].append({
            "name": "nodestone:os_components",
            "value": ", ".join(sorted(unresolved)),
        })

    return bom, checksums


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--bundle-dir", required=True,
                    help="directory of the assembled bundle (contains bin/ or lib/)")
    ap.add_argument("--out", required=True, help="CycloneDX JSON output path")
    ap.add_argument("--checksums-out", help="optional sha256sum-compatible listing")
    ap.add_argument("--deps-json",
                    help='{"<filename>": {"version": "..."}} overrides')
    ap.add_argument("--name", default="nodestone-native")
    ap.add_argument("--sdk-version", default="0.0.0")
    ap.add_argument("--sdk-commit")
    ap.add_argument("--libtorrent-commit")
    ap.add_argument("--libtorrent-version")
    ap.add_argument("--libtorrent-version-revision", dest="libtorrent_version_revision")
    ap.add_argument("--target")
    ap.add_argument("--abi")
    ap.add_argument("--ncp-version", dest="ncp_version")
    ap.add_argument("--workflow-ref", dest="workflow_ref")
    ap.add_argument("--runner-image", dest="runner_image")
    ap.add_argument("--linked-static", dest="linked_static", action="append",
                    metavar="NAME[@VERSION]",
                    help="component linked into the SDK library rather than shipped "
                         "as a separate object (repeatable); the build must actually "
                         "link it")
    ap.add_argument("--source-date-epoch", type=int,
                    help="timestamp for metadata (defaults to SOURCE_DATE_EPOCH)")
    args = ap.parse_args(
        msyspath.normalize_all(sys.argv[1:] if argv is None else argv))

    if args.source_date_epoch is None:
        env = os.environ.get("SOURCE_DATE_EPOCH")
        if env:
            args.source_date_epoch = int(env)

    bom, checksums = build_bom(args)

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(bom, fh, indent=2, sort_keys=True)
        fh.write("\n")

    if args.checksums_out:
        with open(args.checksums_out, "w", encoding="utf-8", newline="\n") as fh:
            for digest, rel, _size in sorted(checksums, key=lambda r: r[1]):
                fh.write("%s  %s\n" % (digest, rel))

    print("wrote %s: %d components, serial urn:uuid:%s"
          % (args.out, len(bom["components"]), bom["serialNumber"].split(":")[-1]))
    if args.checksums_out:
        print("wrote %s: %d files" % (args.checksums_out, len(checksums)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
