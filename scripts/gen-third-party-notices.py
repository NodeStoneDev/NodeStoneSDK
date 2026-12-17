#!/usr/bin/env python3
"""Assemble the third-party notice file that ships inside a native bundle.

An SBOM says *which* components are in the box; it does not satisfy the
obligation to reproduce their licence texts. Apache-2.0 section 4(d), the BSD
and MIT clauses, and LGPL section 4 all require that a copy of the licence
travels with the binaries. This script produces that copy:

  THIRD-PARTY-NOTICES.txt   human-readable inventory + the LGPL statement
  licenses/<file>           the full licence texts, copied verbatim

Inputs are the CycloneDX SBOM that scripts/gen-sbom.py writes (so the notice and
the SBOM can never disagree about the component list) and one or more licence
roots on the build machine -- MSYS2 keeps them in <prefix>/share/licenses/, and
Debian in /usr/share/doc/<pkg>/copyright plus /usr/share/common-licenses/.

A licence text that cannot be found is reported as MISSING rather than skipped.
A notice file that silently omits the GPL runtime exception it is supposed to
carry is worse than no notice file at all.

Usage:
  scripts/gen-third-party-notices.py \
      --sbom dist/nodestone-native-windows-x64/sbom.cdx.json \
      --out dist/nodestone-native-windows-x64/THIRD-PARTY-NOTICES.txt \
      --licenses-dir dist/nodestone-native-windows-x64/licenses \
      --license-root C:/msys64/ucrt64/share/licenses \
      --license-root C:/msys64/mingw64/share/licenses \
      --product "NodestoneSDK native bundle" --version 0.1.4
"""

import argparse
import datetime
import glob
import json
import os
import re
import shutil
import sys

import msyspath

TOOL_VERSION = "1.0.0"

# Component name -> candidate package names, tried in order against each
# licence root. Covers the MSYS2 package names (which carry a family prefix)
# and the Debian package names for the same libraries.
PACKAGE_ALIASES = {
    "NodestoneSDK": [],
    "libtorrent": ["libtorrent-rasterbar"],
    "OpenSSL": ["openssl", "libssl3", "libssl1.1"],
    "curl": ["curl", "libcurl4"],
    "SQLite": ["sqlite", "sqlite3", "libsqlite3-0"],
    "zlib": ["zlib", "zlib1g"],
    "zstd": ["zstd", "libzstd1"],
    "libssh2": ["libssh2", "libssh2-1"],
    "nghttp2": ["nghttp2", "libnghttp2-14"],
    "nghttp3": ["nghttp3", "libnghttp3-9"],
    "ngtcp2": ["ngtcp2", "libngtcp2-16"],
    "ngtcp2-crypto": ["ngtcp2"],
    "brotli": ["brotli", "libbrotli1"],
    "libpsl": ["libpsl", "libpsl5"],
    "libidn2": ["libidn2", "libidn2-0"],
    "libunistring": ["libunistring", "libunistring2"],
    "libiconv": ["libiconv", "libiconv-hook"],
    "gettext-runtime": ["gettext-runtime", "gettext-base"],
    "GCC libstdc++": ["libstdc++", "gcc-libs", "libstdc++6"],
    "GCC libgcc": ["libgcc", "gcc-libs", "libgcc-s1"],
    "GCC libatomic": ["libatomic", "gcc-libs", "libatomic1"],
    "GCC libgomp": ["libgomp", "gcc-libs", "libgomp1"],
    "mingw-w64 winpthreads": ["crt", "mingw-w64-common"],
    # Windows arm64 links MSYS2's CLANGARM64 LLVM runtime instead of GCC's.
    "LLVM libc++": ["libc++"],
    "LLVM compiler-rt": ["compiler-rt"],
    "LLVM libunwind": ["libunwind"],
    "LLVM libc++abi": ["libc++abi"],
    "Boost": ["boost", "libboost-dev"],
    "nlohmann/json": ["nlohmann-json", "nlohmann-json3-dev"],
    "GnuTLS": ["gnutls", "libgnutls30"],
    "nettle": ["nettle", "libnettle8"],
    "GMP": ["gmp", "libgmp10"],
    "libtasn1": ["libtasn1", "libtasn1-6"],
    "p11-kit": ["p11-kit", "libp11-kit0"],
    "libffi": ["libffi", "libffi8"],
    "MIT Kerberos": ["krb5", "libkrb5-3"],
    "keyutils": ["keyutils", "libkeyutils1"],
    "libssh": ["libssh", "libssh-4"],
    "Cyrus SASL": ["cyrus-sasl", "libsasl2-2"],
    "OpenLDAP": ["openldap", "libldap-2.5-0"],
    "librtmp": ["rtmpdump", "librtmp1"],
}

# Distributions that put the architecture or ABI in front of the package name,
# so that "openssl" is shipped as "mingw-w64-ucrt-x86_64-openssl". Only these
# prefixes are allowed in front of an alias; a bare "lib" prefix would let
# "libaprutil1-dbd-sqlite3" pass as "sqlite3".
PACKAGE_PREFIXES = ("mingw-w64-", "lib32-", "lib64-")

# Files inside a package's licence directory that are licence texts. Anything
# else (README, examples) is left out: the notice file is not a source dump.
# The optional digit group catches "COPYING3" and "COPYINGv2", which are how GCC
# and libidn2 name the GPLv3 text.
LICENSE_FILE_PATTERN = re.compile(
    r"^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE)([._-]?[A-Za-z0-9._-]+)?$",
    re.IGNORECASE,
)

# A licence directory can nest one or two levels (libiconv/libcharset,
# gettext-runtime/intl). Deeper than that starts pulling in unrelated material.
MAX_LICENSE_DEPTH = 2

# Notices that have to be stated in prose, not implied by a licence identifier.
LGPL_NOTE = """\
LGPL 组件与动态链接说明
=======================

本发布包内以下组件采用 GNU 宽松通用公共许可证（LGPL）授权：

{components}

这些组件以**未修改的动态链接库**（Windows 为 .dll，Linux 为 .so）形式随包分发。
NodestoneSDK 与 libtorrent 通过动态链接调用它们，不把它们的代码静态并入本产品，
因此不构成 LGPL 意义上的衍生作品；本产品的源代码无需按 LGPL 公开。

LGPL 第 4 条要求分发者仍须满足以下义务，本包已按此准备：

1. **许可证文本随包分发** —— 见本文件同目录 licenses/ 下的完整文本。
2. **可替换性**（LGPL-3.0 第 4(d)(0) 条 / LGPL-2.1 第 6 条）—— 以动态链接库形式
   使用，使用方可以自行替换这些库文件而无需重新链接本产品。这是选择动态链接
   而非静态链接的原因。
3. **源码获取途径** —— LGPL 组件的源码可从各自上游地址获取（见下表 upstream
   列）。本产品不修改这些组件，因此分发的是未经修改的上游源码所编出的二进制。

如需与本包二进制完全对应的 LGPL 组件源代码，可通过上述上游地址获取相同版本的
发布源码；本项目的构建流程（见 docs/reproducible-build.md）记录了构建这些二进制
时使用的确切发行版版本号，可用于定位对应源码。
"""

# GPL components shipped as runtime objects. Distributing them is lawful only
# because of the GCC runtime exception, and saying so is the point.
GCC_NOTE = """\
GCC 运行时库说明
================

本发布包内以下组件采用 GPL-3.0-or-later 授权，但附带 **GCC Runtime Library
Exception 3.1**：

{components}

该例外条款（见 licenses/ 下的 COPYING.RUNTIME）明确允许把 GCC 运行时库与任何
许可的独立模块一起编译、链接并分发，不因此使该模块落入 GPL 的传染范围。这意味着
随包分发这些 .dll/.so 不要求本产品源码按 GPL 公开；但分发这些库文件本身时，必须
同时提供 GPL 文本与例外条款文本，本包已附带。
"""


def read_licence_files(root, candidates):
    """Find licence texts for one component under a licence root.

    Returns a list of (package_name, path) pairs, in a deterministic order.
    """
    found = []
    for pkg in candidates:
        for entry in sorted(glob.glob(os.path.join(root, "*"))):
            if not os.path.isdir(entry):
                continue
            base = os.path.basename(entry)
            # MSYS2 names packages "mingw-w64-ucrt-x86_64-openssl"; Debian names
            # directories after the source package. A suffix match covers the
            # first, but it has to be gated on the prefix: an unanchored suffix
            # match on "sqlite3" also selects "php8.1-sqlite3" and
            # "libaprutil1-dbd-sqlite3" on a Debian runner, and "openssl"
            # selects "python3-openssl" and "libxmlsec1-openssl". Those are
            # packages the runner happens to have installed; shipping their
            # licence texts would attribute code this bundle does not contain.
            if base != pkg and not (
                base.startswith(PACKAGE_PREFIXES) and base.endswith("-" + pkg)
            ):
                continue
            for rel in sorted(walk_licence_files(entry)):
                found.append((base, rel))
    return found


def walk_licence_files(top):
    """Yield licence-text paths under a licence directory, depth-limited."""
    top_depth = top.rstrip(os.sep).count(os.sep)
    for root, dirs, files in os.walk(top):
        depth = root.rstrip(os.sep).count(os.sep) - top_depth
        if depth >= MAX_LICENSE_DEPTH:
            dirs[:] = []
        dirs.sort()
        for f in sorted(files):
            if LICENSE_FILE_PATTERN.match(f):
                yield os.path.join(root, f)


def overlay_roots(args):
    """Explicit file overlays, for components the distro does not ship texts for.

    Some packagers leave a licence directory empty (MSYS2's libidn2 does), and a
    component built from source (libtorrent) has no package entry at all. Those
    texts still have to travel with the bundle, so they are supplied directly:
    --license-file Component=path.
    """
    out = {}
    for spec in (args.license_file or []):
        if "=" not in spec:
            sys.exit("--license-file takes Component=path, got: %s" % spec)
        comp, path = spec.split("=", 1)
        if not os.path.isfile(path):
            sys.exit("--license-file %s: not a file: %s" % (comp, path))
        out.setdefault(comp.strip(), []).append(path)
    return out


def debian_copyright_root():
    """Debian puts everything in /usr/share/doc/<pkg>/copyright."""
    return "/usr/share/doc" if os.path.isdir("/usr/share/doc") else None


def collect(args):
    with open(args.sbom, "r", encoding="utf-8") as fh:
        bom = json.load(fh)

    roots = list(args.license_root or [])
    deb = debian_copyright_root()
    if deb and deb not in roots:
        roots.append(deb)
    if not roots:
        sys.exit("no licence root found; pass --license-root")

    # One row per component identity, merging the several objects that can carry
    # the same component (libcrypto and libssl are both OpenSSL).
    merged = {}
    for comp in bom.get("components", []):
        name = comp["name"]
        key = (name, comp.get("version", "unknown"),
               (comp.get("licenses") or [{}])[0].get("expression", "NOASSERTION"))
        row = merged.setdefault(key, {
            "name": name, "version": key[1], "license": key[2],
            "upstream": "", "paths": [], "linkage": "dynamic",
        })
        for ref in comp.get("externalReferences") or []:
            if ref.get("type") == "website" and not row["upstream"]:
                row["upstream"] = ref["url"]
        for p in comp.get("properties") or []:
            if p["name"] == "nodestone:path":
                row["paths"].append(p["value"])
            elif p["name"] == "nodestone:linkage":
                row["linkage"] = p["value"]

    rows = sorted(merged.values(), key=lambda r: (r["name"].lower(), r["version"]))

    # Copy licence texts. Debian's per-package file is always called
    # "copyright", so it is renamed to include the package or every component
    # would overwrite the same file.
    overlays = overlay_roots(args)
    copied = {}
    missing = []
    if args.licenses_dir:
        os.makedirs(args.licenses_dir, exist_ok=True)
    for row in rows:
        # An explicit overlay wins: it is the only way to supply a text that is
        # not on the build machine at all (libtorrent, vendored json.hpp).
        explicit = overlays.get(row["name"]) or []
        candidates = PACKAGE_ALIASES.get(row["name"])
        hits = []
        if candidates:
            for root in roots:
                hits = read_licence_files(root, candidates)
                if hits:
                    break
        if not hits and not explicit:
            if candidates is None:
                missing.append((row["name"], "no package name mapping"))
            elif not candidates:
                missing.append((row["name"],
                                "first-party or vendored component with no "
                                "licence text supplied; pass --license-file "
                                "Component=path"))
            else:
                missing.append((row["name"], "no licence text under %s for %s"
                                % (", ".join(roots), "/".join(candidates))))
            row["licence_files"] = []
            continue
        names = []
        for pkg, path in hits:
            base = os.path.basename(path)
            # Every package ships a file called LICENSE or COPYING, so the
            # destination has to carry the package name or the first component
            # would own the file and every later one would silently reuse the
            # wrong licence text.
            stem = re.sub(r"^mingw-w64-(ucrt|clang|mingw)-x86_64-", "", pkg)
            dest_name = "%s-%s" % (stem, base)
            if args.licenses_dir:
                dest = os.path.join(args.licenses_dir, dest_name)
                if dest not in copied:
                    shutil.copyfile(path, dest)
                    copied[dest] = os.path.basename(path)
            names.append("licenses/" + dest_name)
        for path in explicit:
            dest_name = os.path.basename(path)
            if args.licenses_dir:
                dest = os.path.join(args.licenses_dir, dest_name)
                if dest not in copied:
                    shutil.copyfile(path, dest)
                    copied[dest] = dest_name
            names.append("licenses/" + dest_name)
        row["licence_files"] = sorted(set(names))

    return bom, rows, missing


def render(args, bom, rows, missing):
    stamp = args.timestamp
    if stamp is None:
        epoch = args.source_date_epoch
        if epoch is not None:
            stamp = datetime.datetime.fromtimestamp(
                epoch, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        else:
            stamp = "(未固定)"

    out = []
    a = out.append
    a("%s 第三方组件声明" % args.product)
    a("=" * 60)
    a("")
    a("版本: %s" % args.version)
    a("生成时间: %s" % stamp)
    a("生成工具: scripts/gen-third-party-notices.py %s" % TOOL_VERSION)
    if args.commit:
        a("源码提交: %s" % args.commit)
    a("")
    a("本文件由构建流程根据同目录的 sbom.cdx.json 自动生成，两者组件清单一致。")
    a("机器可读的完整组件清单与每个文件的校验和见 sbom.cdx.json 与")
    a("sha256sums.txt；本文件负责许可证文本与法律声明部分。")
    a("")
    a("组件总览")
    a("-" * 60)
    a("")
    for i, row in enumerate(rows, 1):
        a("%2d. %s %s" % (i, row["name"], row["version"]))
        a("     许可证: %s" % row["license"])
        if row["upstream"]:
            a("     上游: %s" % row["upstream"])
        a("     链接方式: %s" % row["linkage"])
        if row["paths"]:
            a("     包内文件: %s" % ", ".join(sorted(row["paths"])))
        if row["licence_files"]:
            a("     许可证文本: %s" % ", ".join(row["licence_files"]))
        a("")

    lgpl = [r for r in rows if "LGPL" in r["license"].upper()]
    gpl = [r for r in rows if r["license"].upper().startswith("GPL")]
    if lgpl:
        a("")
        a(LGPL_NOTE.format(components="\n".join(
            "  - %s %s (%s)  %s" % (r["name"], r["version"], r["license"],
                                    r["upstream"] or "上游地址未知")
            for r in lgpl)))
    if gpl:
        a("")
        a(GCC_NOTE.format(components="\n".join(
            "  - %s %s (%s)" % (r["name"], r["version"], r["license"])
            for r in gpl)))

    if missing:
        a("")
        a("未随包附带的许可证文本")
        a("-" * 60)
        a("")
        a("以下组件的许可证文本未能从构建机提取。这是构建流程的缺陷，不是可以忽略")
        a("的细节：发布前必须补齐，或确认该组件确实不需要附带文本。")
        a("")
        for name, why in missing:
            a("  - %s: %s" % (name, why))
        a("")

    a("")
    a("NodestoneSDK 自身的许可证见包内 LICENSE（Apache-2.0）。")
    a("libtorrent 的许可证全文见 licenses/libtorrent-LICENSE.txt（BSD-3-Clause，")
    a("Copyright (c) 2003-2024 Rasterbar Software / Arvid Norberg）。")
    a("")
    return "\n".join(out) + "\n"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--sbom", required=True, help="CycloneDX JSON from gen-sbom.py")
    ap.add_argument("--out", required=True, help="THIRD-PARTY-NOTICES.txt path")
    ap.add_argument("--licenses-dir",
                    help="directory to copy full licence texts into")
    ap.add_argument("--license-root", action="append",
                    help="root holding per-package licence directories (repeatable)")
    ap.add_argument("--license-file", action="append",
                    help="Component=path for a licence text the build machine does "
                         "not carry (libtorrent, vendored json.hpp)")
    ap.add_argument("--product", default="NodestoneSDK native bundle")
    ap.add_argument("--version", default="0.0.0")
    ap.add_argument("--commit")
    ap.add_argument("--source-date-epoch", type=int)
    ap.add_argument("--timestamp", help="override the stated generation time")
    ap.add_argument("--allow-missing", action="store_true",
                    help="exit 0 even when licence texts are missing (default: "
                         "fail, because a bundle without its licence texts is "
                         "not distributable)")
    args = ap.parse_args(
        msyspath.normalize_all(sys.argv[1:] if argv is None else argv))

    if args.source_date_epoch is None:
        env = os.environ.get("SOURCE_DATE_EPOCH")
        if env:
            args.source_date_epoch = int(env)

    bom, rows, missing = collect(args)
    text = render(args, bom, rows, missing)

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(text)

    print("wrote %s: %d components, %d licence files, %d missing"
          % (args.out, len(rows),
             len([r for r in rows for _ in r["licence_files"]]), len(missing)))
    if missing:
        for name, why in missing:
            print("MISSING %s: %s" % (name, why), file=sys.stderr)
        if not args.allow_missing:
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
