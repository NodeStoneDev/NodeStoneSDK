#!/usr/bin/env python3
"""Write the native.json provenance record for an assembled bundle.

The published native.json used to say which version the bundle claimed to be and
little else: no SDK commit, no libtorrent revision read from the tree, no
compiler, no per-file hashes. That is not enough to answer the question the file
exists for -- "which source produced these exact bytes?" -- so it is replaced by
a record that is derived from the artifact and from the pinned inputs rather than
typed in by hand.

Three rules govern the contents:

  * Everything here is either read out of the finished bundle (file list, sizes,
    hashes, SBOM serial) or out of the pinned build inputs (.pin.json produced by
    scripts/fetch-libtorrent.sh). Nothing is a literal in the workflow.
  * The SDK version comes from CMakeLists.txt, because that is what the shared
    library was actually compiled with. A tag is a name someone gave a commit; it
    is checked against the CMake value and the run fails on a mismatch rather
    than publishing a bundle whose binary and metadata disagree.
  * The document is deterministic: sorted keys, sorted file list, LF endings, and
    a timestamp that comes from SOURCE_DATE_EPOCH. Two builds of the same inputs
    produce the same native.json, so a checksum of it is meaningful.

Exit codes: 1 on a version mismatch, on a missing required input, or when the
bundle contains no runtime objects.
"""

import argparse
import datetime
import hashlib
import json
import os
import platform
import re
import subprocess
import sys

import msyspath

TOOL_NAME = "gen-native-json.py"
TOOL_VERSION = "1.0.0"

# Files this script writes into the bundle, or that the workflow writes after it.
# They cannot hash themselves, and a hash of a hash adds nothing.
SELF_REFERENTIAL = ("native.json", "sha256sums.txt")


def die(msg):
    sys.stderr.write("gen-native-json: %s\n" % msg)
    raise SystemExit(1)


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def read_json(path):
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return json.load(fh)
    except FileNotFoundError:
        die("missing %s" % path)
    except ValueError as exc:
        die("%s is not valid JSON: %s" % (path, exc))


def parse_pairs(values, what):
    out = {}
    for item in values or []:
        key, sep, val = item.partition("=")
        if not sep or not key:
            die("%s expects key=value, got %r" % (what, item))
        out[key] = val
    return out


def tree_files(bundle, exclude):
    """Every regular file in the bundle, relative and sorted."""
    found = {}
    for root, dirs, files in os.walk(bundle):
        dirs.sort()
        for f in sorted(files):
            p = os.path.join(root, f)
            if os.path.islink(p):
                continue
            rel = os.path.relpath(p, bundle).replace(os.sep, "/")
            if rel in exclude:
                continue
            found[rel] = p
    return found


def is_runtime_object(rel):
    low = rel.lower()
    return low.endswith(".dll") or ".so" in low


def components_from_sbom(path):
    """The dependency list, as the SBOM sees it.

    Deliberately derived from the SBOM rather than from a probe list in the build
    script: a probe list describes what the build machine happens to have
    installed, and would name libraries that were never copied into the bundle.
    The SBOM enumerates what is in the box, so this cannot drift from the files.
    """
    doc = read_json(path)
    rows = []
    for comp in doc.get("components", []):
        ref = comp.get("bom-ref", "")
        hashes = comp.get("hashes") or []
        linkage = "dynamic" if hashes else "static/header-only"
        rows.append({
            "name": comp.get("name"),
            "version": comp.get("version", "unknown"),
            "license": (comp.get("licenses") or [{}])[0].get(
                "expression") or (comp.get("licenses") or [{}])[0].get("license", {}).get("id"),
            "linkage": linkage,
            "purl": comp.get("purl"),
            "bundled_file": ref[4:] if ref.startswith("obj:") else None,
            "sha256": hashes[0]["content"] if hashes else None,
        })
    rows.sort(key=lambda r: (r["name"] or "", r["version"] or ""))
    return rows


def run(cmd):
    """Best effort: toolchain probing must never fail the build."""
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    except Exception:
        return None
    if proc.returncode != 0:
        return None
    return (proc.stdout or "").strip() or None


def first_line(text):
    if not text:
        return None
    for line in text.splitlines():
        line = line.strip()
        if line:
            return line
    return None


def linker_version(cxx):
    """The linker's own banner and version.

    `c++ -Wl,--version` is not usable: GCC prints a "collect2 version" line and
    the entire ld command line before anything useful. Asking the compiler for
    the linker's path and running that binary is closer, but the MSYS2 build of
    binutils 2.46 prints only its copyright block -- no "GNU ld (GNU Binutils)
    2.46" line at all. So the identity string is read out of the linker binary,
    which is also the only form that survives a localised build: the version
    lives in a constant, not in a message catalogue.
    """
    prog = run([cxx, "-print-prog-name=ld"])
    if not prog:
        return None
    prog = prog.strip()
    try:
        with open(prog, "rb") as fh:
            blob = fh.read()
    except OSError:
        return prog
    # Prefer the most specific marker, then fall back to the generic one.
    for marker in (b"(GNU Binutils)", b"GNU ld", b"LLD "):
        idx = blob.find(marker)
        if idx < 0:
            continue
        tail = blob[idx:idx + 64]
        end = 0
        while end < len(tail) and 32 <= tail[end] < 127:
            end += 1
        text = tail[:end].decode("ascii", "replace").strip()
        if text:
            return "%s (%s)" % (text, prog)
    return prog


def probe_toolchain(cc, cxx, target):
    tc = {
        "target_triple": target,
        "cc": cc,
        "cxx": cxx,
        "compiler": None,
        "linker": None,
        "cmake": None,
        "ninja": None,
        "python": platform.python_version(),
    }
    if cxx:
        tc["compiler"] = first_line(run([cxx, "--version"]))
        # The linker embeds its own version string in .comment; -Wl,--version
        # through the compiler reports what would actually link.
        tc["linker"] = linker_version(cxx)
    if cc:
        tc["cc_version"] = first_line(run([cc, "--version"]))
    cmake = run(["cmake", "--version"])
    if cmake:
        tc["cmake"] = first_line(cmake)
    ninja = run(["ninja", "--version"])
    if ninja:
        tc["ninja"] = ninja
    return tc


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])

    ap.add_argument("--bundle-dir", required=True)
    ap.add_argument("--out", required=True, help="path of native.json to write")

    # Identity of the bundle.
    ap.add_argument("--name", required=True)
    ap.add_argument("--target", required=True)
    ap.add_argument("--abi", required=True)
    ap.add_argument("--ncp-version", dest="ncp_version", required=True)

    # SDK identity. The CMake value is authoritative; the tag is checked.
    ap.add_argument("--cmake-version", dest="cmake_version", required=True,
                    help="PROJECT_VERSION as configured in CMakeLists.txt")
    ap.add_argument("--expected-sdk-version", dest="expected_sdk_version",
                    help="version implied by the release tag; a mismatch is fatal")
    ap.add_argument("--sdk-commit", dest="sdk_commit", required=True)
    ap.add_argument("--sdk-tree-dirty", dest="sdk_tree_dirty", default="unknown",
                    help="true/false: whether the SDK work tree had local changes")

    # libtorrent identity, straight from the pin sidecar.
    ap.add_argument("--pin-json", dest="pin_json", required=True)

    ap.add_argument("--source-date-epoch", dest="source_date_epoch", type=int,
                    required=True)
    ap.add_argument("--libtorrent-artifacts", dest="libtorrent_artifacts",
                    help="JSON list of {path, bytes, sha256} for the libtorrent "
                         "binaries this build actually produced")
    ap.add_argument("--toolchain", action="append",
                    help="key=value, repeatable; overrides probed values")
    ap.add_argument("--builder", action="append",
                    help="key=value, repeatable; where this was built")
    ap.add_argument("--linkage", action="append",
                    help="key=value, repeatable; how each third-party component "
                         "reaches the bundle (static vs dynamic, and with which "
                         "optimisation). Recorded because an archive that only "
                         "ships one file cannot show it: two bundles with the same "
                         "sdk_commit and different --linkage values differ in "
                         "size by megabytes, and nothing else about them says so.")
    ap.add_argument("--deps-json", dest="deps_json",
                    help="collect-deps.py output for the build environment")
    ap.add_argument("--sbom", help="sbom.cdx.json inside the bundle")
    ap.add_argument("--notices", help="THIRD-PARTY-NOTICES.txt inside the bundle")
    ap.add_argument("--ca-bundle", dest="ca_bundle",
                    help="bundled CA file, if the build shipped one (optional)")

    args = ap.parse_args(
        msyspath.normalize_all(sys.argv[1:] if argv is None else argv))

    bundle = os.path.abspath(args.bundle_dir)
    if not os.path.isdir(bundle):
        die("bundle directory not found: %s" % bundle)

    # ---- SDK version: CMake is the truth, the tag is a claim -----------------
    cmake_version = (args.cmake_version or "").strip()
    if not re.match(r"^[0-9]+\.[0-9]+\.[0-9]+", cmake_version):
        die("--cmake-version %r is not a version number" % cmake_version)
    if args.cmake_version and args.cmake_version != cmake_version:
        die("--cmake-version has surrounding whitespace: %r" % args.cmake_version)
    if args.expected_sdk_version:
        if args.expected_sdk_version != cmake_version:
            die("release tag says version %s but CMakeLists.txt configures %s; "
                "refusing to publish metadata that disagrees with the binary"
                % (args.expected_sdk_version, cmake_version))

    # ---- libtorrent: pin sidecar is the only source --------------------------
    pin = read_json(args.pin_json)
    for key in ("libtorrent_commit", "libtorrent_version"):
        if not pin.get(key):
            die("%s is missing the %s field; re-run scripts/fetch-libtorrent.sh"
                % (args.pin_json, key))

    # The commit plus the patch set names the source. It does not name the
    # binary: the compiler, the flags and the headers decide that. Recording the
    # hash of the libtorrent objects this build produced closes the gap between
    # "this is the source we pinned" and "these are the bytes we shipped".
    libtorrent_artifacts = None
    if args.libtorrent_artifacts:
        libtorrent_artifacts = read_json(args.libtorrent_artifacts)
        if not isinstance(libtorrent_artifacts, list) or not libtorrent_artifacts:
            die("%s must be a non-empty JSON list" % args.libtorrent_artifacts)
        for row in libtorrent_artifacts:
            if not row.get("sha256"):
                die("%s has an entry without sha256: %r"
                    % (args.libtorrent_artifacts, row))

    # fork_pending_patches is always present, even when empty: "no patches were
    # applied" is a fact a reviewer needs to be able to check, and an absent key
    # looks the same as an old bundle that never recorded the field at all.
    patches = pin.get("fork_pending_patches")
    if patches is None:
        die("%s has no fork_pending_patches field; re-run "
            "scripts/fetch-libtorrent.sh so the record is complete"
            % args.pin_json)

    # ---- the artifact's own file list ---------------------------------------
    exclude = set(SELF_REFERENTIAL)
    files = tree_files(bundle, exclude)
    if not files:
        die("bundle contains no files: %s" % bundle)

    entries = []
    has_runtime = False
    for rel in sorted(files):
        p = files[rel]
        entries.append({
            "path": rel,
            "bytes": os.path.getsize(p),
            "sha256": sha256_of(p),
        })
        if is_runtime_object(rel):
            has_runtime = True
    if not has_runtime:
        die("bundle contains no .dll/.so objects: %s" % bundle)

    # ---- optional CA bundle -------------------------------------------------
    # The SDK now prefers the system trust store, so a shipped CA file is a
    # convenience for old builds, not a runtime requirement. Record it when it is
    # there, and say plainly that it is absent when it is not, instead of leaving
    # the reader to infer it from a missing key.
    ca = None
    if args.ca_bundle:
        if os.path.isfile(args.ca_bundle):
            ca = {
                "path": os.path.relpath(os.path.abspath(args.ca_bundle), bundle).replace(os.sep, "/"),
                "bytes": os.path.getsize(args.ca_bundle),
                "sha256": sha256_of(args.ca_bundle),
                "required": False,
                "note": "optional: the SDK verifies against the platform trust "
                        "store; this file is only used when a caller points at it",
            }
        else:
            sys.stderr.write("gen-native-json: CA bundle %s not found; recording "
                             "it as absent\n" % args.ca_bundle)

    # ---- SBOM / notices sidecars -------------------------------------------
    sbom = None
    if args.sbom and os.path.isfile(args.sbom):
        doc = read_json(args.sbom)
        sbom = {
            "path": os.path.relpath(os.path.abspath(args.sbom), bundle).replace(os.sep, "/"),
            "format": "CycloneDX",
            "spec_version": doc.get("specVersion"),
            "serial_number": doc.get("serialNumber"),
            "sha256": sha256_of(args.sbom),
        }
    notices = None
    if args.notices and os.path.isfile(args.notices):
        notices = {
            "path": os.path.relpath(os.path.abspath(args.notices), bundle).replace(os.sep, "/"),
            "sha256": sha256_of(args.notices),
        }

    # ---- dependencies: from the bundle, not from the build machine ----------
    dependencies = None
    if args.sbom and os.path.isfile(args.sbom):
        dependencies = components_from_sbom(args.sbom)

    # Build environment is a separate question from "what is in the box": it says
    # which headers and packages the compiler saw, which is what a reproducer
    # needs and what the bundle cannot reveal on its own.
    build_environment = None
    if args.deps_json and os.path.isfile(args.deps_json):
        deps = read_json(args.deps_json)
        build_environment = {
            "schema": deps.get("schema"),
            "toolchain": deps.get("toolchain"),
            "components": deps.get("components"),
            "packages": deps.get("packages"),
            "mismatches": deps.get("mismatches") or [],
            "unresolved": deps.get("unresolved") or {},
        }

    # ---- toolchain / builder -----------------------------------------------
    explicit_toolchain = parse_pairs(args.toolchain, "--toolchain")
    toolchain = probe_toolchain(
        target=args.target,
        cc=explicit_toolchain.get("cc") or "cc",
        cxx=explicit_toolchain.get("cxx") or "c++",
    )
    # Explicit values win over probes: the workflow knows the exact paths it
    # configured, and a probe can pick up a differently-versioned tool earlier
    # on PATH.
    toolchain.update(explicit_toolchain)
    builder = parse_pairs(args.builder, "--builder")
    linkage = parse_pairs(args.linkage, "--linkage")

    stamp = datetime.datetime.fromtimestamp(args.source_date_epoch, datetime.timezone.utc)

    doc = {
        "schema": "nodestone-native/2",
        "name": args.name,
        "target": args.target,
        "abi": args.abi,
        "ncp_version": args.ncp_version,
        "sdk_version": cmake_version,
        "sdk_commit": args.sdk_commit,
        "sdk_tree_dirty": args.sdk_tree_dirty,
        "sdk_version_source": "CMakeLists.txt project(NodestoneSDK VERSION ...)",
        "libtorrent": {
            "repository": pin.get("libtorrent_repository"),
            "branch": pin.get("libtorrent_branch"),
            "commit": pin.get("libtorrent_commit"),
            "branch_tip_at_build": pin.get("libtorrent_branch_tip"),
            "branch_ahead_by": pin.get("libtorrent_branch_ahead_by"),
            "version": pin.get("libtorrent_version"),
            "version_num": pin.get("libtorrent_version_num"),
            "version_revision": pin.get("libtorrent_version_revision"),
            "try_signal_commit": pin.get("try_signal_commit"),
            "fork_pending_patches": patches,
            "built_artifacts": libtorrent_artifacts,
            "version_source": "include/libtorrent/version.hpp at the pinned commit",
        },
        "source_date_epoch": args.source_date_epoch,
        "built_utc": stamp.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "toolchain": toolchain,
        "builder": builder,
        "linkage": linkage,
        "ca_bundle": ca,
        "sbom": sbom,
        "notices": notices,
        "dependencies": dependencies,
        "build_environment": build_environment,
        "files": entries,
    }

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")

    print("wrote %s: %d files, sdk %s, libtorrent %s@%s"
          % (args.out, len(entries), cmake_version,
             pin.get("libtorrent_version"), (pin.get("libtorrent_commit") or "")[:12]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
