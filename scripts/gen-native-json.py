#!/usr/bin/env python3
"""Generate the deterministic native.json manifest and sha256sums.txt.

The manifest describes everything inside one SDK release archive:

* SDK version/commit and ABI/NCP versions;
* the pinned libtorrent source identity (.pin.json or lock-file fallback);
* the build toolchain and builder metadata passed by the caller;
* SBOM / third-party notices metadata (path, format, size and SHA-256);
* every bundled file with its size and SHA-256.

`native.json` and `sha256sums.txt` describe each other without including
themselves, so generation is ordered as:
payload -> sbom -> notices/licenses -> native.json -> sha256sums.txt.

Only the Python 3 standard library is used and JSON output is byte-stable
(sorted keys, two-space indent, trailing newline, fixed epoch-based time).
"""

import argparse
import datetime
import hashlib
import json
import os
import re
import sys


SELF_REFERENTIAL = ("native.json", "sha256sums.txt")
SCHEMA = "nodestone-native/3"
SCHEMA_VERSION = 3

TRIM_PROFILES = {
    0: ("none", []),
    1: ("conservative", [
        "TORRENT_DISABLE_STREAMING",
        "TORRENT_DISABLE_SUPERSEEDING",
        "TORRENT_DISABLE_SHARE_MODE",
    ]),
    2: ("full-0.4", [
        "TORRENT_DISABLE_STREAMING",
        "TORRENT_DISABLE_SUPERSEEDING",
        "TORRENT_DISABLE_SHARE_MODE",
        "TORRENT_DISABLE_LOGGING",
        "TORRENT_DISABLE_MUTABLE_TORRENTS",
        "TORRENT_USE_I2P=0",
        "TORRENT_HAVE_MMAP=0",
        "TORRENT_HAVE_MAP_VIEW_OF_FILE=0",
    ]),
}


def utc_from_epoch(epoch):
    return datetime.datetime.fromtimestamp(
        int(epoch), datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def read_json(path):
    with open(path, "r", encoding="utf-8") as fh:
        return json.load(fh)


def parse_kv(items, what):
    result = {}
    for item in items or []:
        if "=" not in item:
            raise SystemExit("error: %s must be KEY=VALUE: %r" % (what, item))
        key, value = item.split("=", 1)
        key = key.strip()
        if not key:
            raise SystemExit("error: %s has an empty key: %r" % (what, item))
        result[key] = value
    return result


def cargo_workspace_version(repo_root):
    path = os.path.join(repo_root, "Cargo.toml")
    if not os.path.isfile(path):
        return None
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        text = fh.read()
    for section in (r"\[workspace\.package\]", r"\[package\]"):
        match = re.search(section + r"(.*?)(?=^\s*\[|\Z)", text,
                          re.MULTILINE | re.DOTALL)
        if match:
            version = re.search(
                r'^\s*version\s*=\s*"([^"]+)"', match.group(1), re.MULTILINE)
            if version:
                return version.group(1)
    return None


def load_lock_pin(path):
    values = {}
    with open(path, "r", encoding="utf-8") as fh:
        for raw in fh:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("set("):
                continue
            if "=" not in line:
                continue
            key, value = line.split("=", 1)
            value = value.strip().rstrip(")").strip()
            if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                value = value[1:-1]
            values[key.strip()] = value
    return {
        "libtorrent_commit": values.get("NS_LIBTORRENT_COMMIT", "unknown"),
        "libtorrent_repository": values.get("NS_LIBTORRENT_REPOSITORY", ""),
        "libtorrent_branch": values.get("NS_LIBTORRENT_BRANCH", ""),
        "libtorrent_branch_tip": None,
        "libtorrent_branch_ahead_by": None,
        "libtorrent_version": "unknown",
        "libtorrent_version_num": None,
        "libtorrent_version_revision": None,
        "try_signal_commit": values.get("NS_LIBTORRENT_TRY_SIGNAL_COMMIT", ""),
        "fork_pending_patches_count": 0,
        "fork_pending_patches": [],
        "pin_source": "lock-file",
        "pin_path": "cmake/libtorrent-ns.lock",
        "pin_sha256": None,
    }


def load_pin(args, repo_root):
    pin_sha = None
    if args.pin_json:
        path = args.pin_json
        if not os.path.isfile(path):
            raise SystemExit("error: libtorrent pin not found: %s" % path)
        with open(path, "rb") as fh:
            pin_sha = sha256_bytes(fh.read())
        raw = read_json(path)
        if not isinstance(raw, dict):
            raise SystemExit("error: pin JSON is not an object: %s" % path)
        for required in ("libtorrent_commit", "libtorrent_version",
                         "fork_pending_patches"):
            if required not in raw:
                raise SystemExit(
                    "error: pin JSON is missing %r: %s" % (required, path))
        pending = raw.get("fork_pending_patches") or []
        pin = {
            "repository": raw.get("libtorrent_repository", ""),
            "branch": raw.get("libtorrent_branch", ""),
            "commit": raw.get("libtorrent_commit", "unknown"),
            "version": raw.get("libtorrent_version", "unknown") or "unknown",
            "version_num": raw.get("libtorrent_version_num"),
            "version_revision": raw.get("libtorrent_version_revision"),
            "try_signal_commit": raw.get("try_signal_commit", ""),
            "branch_tip_at_build": raw.get("libtorrent_branch_tip"),
            "branch_ahead_by": raw.get("libtorrent_branch_ahead_by"),
            "fork_pending_patches_count": raw.get(
                "fork_pending_patches_count", len(pending)),
            "fork_pending_patches": pending,
            "pin_source": "pin.json",
            "pin_path": os.path.basename(path),
            "pin_sha256": pin_sha,
        }
    else:
        lock = args.pin_lock or os.path.join(
            repo_root, "cmake", "libtorrent-ns.lock")
        if not os.path.isfile(lock):
            raise SystemExit(
                "error: neither --pin-json nor lock file found: %s" % lock)
        with open(lock, "rb") as fh:
            lock_sha = sha256_bytes(fh.read())
        converted = load_lock_pin(lock)
        converted["pin_sha256"] = lock_sha
        pin = {
            "repository": converted["libtorrent_repository"],
            "branch": converted["libtorrent_branch"],
            "commit": converted["libtorrent_commit"],
            "version": converted["libtorrent_version"],
            "version_num": converted["libtorrent_version_num"],
            "version_revision": converted["libtorrent_version_revision"],
            "try_signal_commit": converted["try_signal_commit"],
            "branch_tip_at_build": converted["libtorrent_branch_tip"],
            "branch_ahead_by": converted["libtorrent_branch_ahead_by"],
            "fork_pending_patches_count": 0,
            "fork_pending_patches": [],
            "pin_source": "lock-file",
            "pin_path": "cmake/libtorrent-ns.lock",
            "pin_sha256": lock_sha,
        }
    return pin


def file_digest(path):
    """Return (kind, size, sha256, link_target) for a file or symlink.

    For symlinks the digest and size follow the link target, matching what
    `sha256sum -c` computes for the symlink path in sha256sums.txt.
    """
    if os.path.islink(path):
        target = os.readlink(path)
        try:
            st = os.stat(path)
        except OSError as exc:
            raise SystemExit("error: broken symlink %s -> %s: %s" % (
                path, target, exc))
        h = hashlib.sha256()
        with open(path, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        return "symlink", st.st_size, h.hexdigest(), target
    h = hashlib.sha256()
    size = 0
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
            size += len(chunk)
    return "file", size, h.hexdigest(), None


def collect_files(bundle_dir, exclude):
    rows = []
    for root, dirs, files in os.walk(bundle_dir, followlinks=False):
        dirs.sort()
        files.sort()
        for name in files:
            full = os.path.join(root, name)
            rel = os.path.relpath(full, bundle_dir).replace(os.sep, "/")
            if rel in exclude:
                continue
            kind, size, digest, target = file_digest(full)
            row = {"path": rel, "bytes": size, "sha256": digest}
            if kind == "symlink":
                row["type"] = "symlink"
                row["link_target"] = target
            rows.append(row)
    rows.sort(key=lambda r: r["path"].encode("utf-8"))
    return rows


def sbom_dependencies(sbom):
    rows = []
    components = sbom.get("components", [])
    for comp in components:
        props = {}
        for prop in comp.get("properties", []) or []:
            if isinstance(prop, dict) and "name" in prop:
                props[prop["name"]] = prop.get("value")
        hashes = {}
        for item in comp.get("hashes", []) or []:
            if isinstance(item, dict) and item.get("alg") == "SHA-256":
                hashes["sha256"] = item.get("content")
        rows.append({
            "name": comp.get("name", ""),
            "version": comp.get("version", ""),
            "license": license_expression(comp),
            "purl": comp.get("purl", ""),
            "bom_ref": comp.get("bom-ref", ""),
            "kind": props.get("nodestone:kind", ""),
            "bundled_file": props.get("nodestone:path"),
            "linkage": props.get("nodestone:linkage"),
            "sha256": hashes.get("sha256"),
        })
    rows.sort(key=lambda r: (
        r["kind"], r["name"], r["version"], r["bom_ref"]))
    return rows


def license_expression(comp):
    for entry in comp.get("licenses", []) or []:
        if isinstance(entry, dict):
            if entry.get("expression"):
                return entry["expression"]
            lic = entry.get("license")
            if isinstance(lic, dict):
                return lic.get("id") or lic.get("name") or ""
    return ""


def write_checksums(bundle_dir, out_path):
    rows = []
    for row in collect_files(bundle_dir, {"sha256sums.txt"}):
        rows.append("%s  %s\n" % (row["sha256"], row["path"]))
    data = "".join(rows).encode("utf-8")
    with open(out_path, "wb") as fh:
        fh.write(data)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle-dir", required=True)
    parser.add_argument("--out", default=None,
                        help="default: <bundle-dir>/native.json")
    parser.add_argument("--checksums-out", default=None,
                        help="default: <bundle-dir>/sha256sums.txt")
    parser.add_argument("--name", default="nodestone-sdk")
    parser.add_argument("--sdk-version", default=None)
    parser.add_argument("--sdk-commit", default=None)
    parser.add_argument("--sdk-tag", default=None)
    parser.add_argument("--sdk-tree-dirty", default="unknown",
                        choices=("true", "false", "unknown"))
    parser.add_argument("--abi", default="0")
    parser.add_argument("--ncp-version", default=None)
    parser.add_argument("--trim-level", default=None,
                        help="libtorrent trim level (0, 1 or 2; default: "
                             "NODESTONE_TRIM_LEVEL or 0)")
    parser.add_argument("--target", default=None,
                        help="e.g. windows-x64, linux-arm64")
    parser.add_argument("--pin-json", default=None)
    parser.add_argument("--pin-lock", default=None)
    parser.add_argument("--libtorrent-version", default=None,
                        help="fallback version when pin has no version")
    parser.add_argument("--libtorrent-version-num", default=None)
    parser.add_argument("--libtorrent-version-revision", default=None)
    parser.add_argument("--repo-root", default=None)
    parser.add_argument("--source-date-epoch", default=None)
    parser.add_argument("--toolchain", action="append", default=[])
    parser.add_argument("--builder", action="append", default=[])
    parser.add_argument("--sbom-path", default="sbom.cdx.json")
    parser.add_argument("--notices-path", default="THIRD-PARTY-NOTICES.txt")
    parser.add_argument("--licenses-dir", default="licenses")
    parser.add_argument("--checksums-path", default="sha256sums.txt")
    parser.add_argument("--workflow-ref", default=None)
    parser.add_argument("--runner-image", default=None)
    args = parser.parse_args(argv)

    script_dir = os.path.dirname(os.path.abspath(__file__))
    repo_root = os.path.abspath(args.repo_root or os.path.dirname(script_dir))
    bundle_dir = os.path.abspath(args.bundle_dir)
    out_path = os.path.abspath(
        args.out or os.path.join(bundle_dir, "native.json"))
    checksums_out = os.path.abspath(
        args.checksums_out or os.path.join(bundle_dir, args.checksums_path))
    if not os.path.isdir(bundle_dir):
        raise SystemExit("error: bundle directory not found: %s" % bundle_dir)

    sdk_version = args.sdk_version or cargo_workspace_version(repo_root)
    if not sdk_version:
        raise SystemExit(
            "error: SDK version unknown; pass --sdk-version or add Cargo.toml")
    sdk_commit = args.sdk_commit or "unknown"
    dirty = {"true": True, "false": False}.get(args.sdk_tree_dirty, None)
    version_source = "cli" if args.sdk_version else "Cargo.toml"

    if args.source_date_epoch is None:
        if os.environ.get("SOURCE_DATE_EPOCH"):
            args.source_date_epoch = os.environ["SOURCE_DATE_EPOCH"]
        else:
            args.source_date_epoch = "0"
    try:
        epoch = int(args.source_date_epoch)
    except ValueError:
        raise SystemExit("error: SOURCE_DATE_EPOCH must be an integer")

    trim_raw = args.trim_level
    if trim_raw is None or str(trim_raw).strip() == "":
        trim_raw = os.environ.get("NODESTONE_TRIM_LEVEL", "0")
    try:
        trim_level = int(str(trim_raw).strip())
    except ValueError:
        raise SystemExit("error: --trim-level must be 0, 1 or 2 (got %r)" % trim_raw)
    if trim_level not in TRIM_PROFILES:
        raise SystemExit("error: --trim-level must be 0, 1 or 2 (got %r)" % trim_raw)
    trim_label, trim_macros = TRIM_PROFILES[trim_level]

    pin = load_pin(args, repo_root)
    if (not pin.get("version") or pin.get("version") == "unknown") \
            and args.libtorrent_version:
        pin["version"] = args.libtorrent_version
    if pin.get("version_num") in (None, "") and args.libtorrent_version_num:
        pin["version_num"] = (int(args.libtorrent_version_num)
                              if str(args.libtorrent_version_num).isdigit()
                              else args.libtorrent_version_num)
    if not pin.get("version_revision") and args.libtorrent_version_revision:
        pin["version_revision"] = args.libtorrent_version_revision

    sbom_rel = args.sbom_path.replace(os.sep, "/")
    notices_rel = args.notices_path.replace(os.sep, "/")
    licenses_rel = args.licenses_dir.replace(os.sep, "/").rstrip("/")
    sbom_abs = os.path.join(bundle_dir, *sbom_rel.split("/"))
    notices_abs = os.path.join(bundle_dir, *notices_rel.split("/"))
    licenses_abs = os.path.join(bundle_dir, *licenses_rel.split("/"))
    sbom = read_json(sbom_abs)
    if sbom.get("bomFormat") != "CycloneDX":
        raise SystemExit("error: SBOM is not a CycloneDX document: %s" % sbom_abs)
    sbom_bytes = open(sbom_abs, "rb").read()
    notices_bytes = open(notices_abs, "rb").read()
    license_files = []
    if os.path.isdir(licenses_abs):
        for name in sorted(os.listdir(licenses_abs)):
            full = os.path.join(licenses_abs, name)
            if os.path.isfile(full):
                license_files.append({
                    "path": "%s/%s" % (licenses_rel, name),
                    "bytes": os.path.getsize(full),
                    "sha256": sha256_bytes(open(full, "rb").read()),
                })
    if not license_files:
        raise SystemExit("error: no license files found in %s" % licenses_abs)

    toolchain = parse_kv(args.toolchain, "--toolchain")
    builder = parse_kv(args.builder, "--builder")
    if args.workflow_ref:
        builder.setdefault("workflow_ref", args.workflow_ref)
    if args.runner_image:
        builder.setdefault("runner_image", args.runner_image)

    files = collect_files(bundle_dir, set(SELF_REFERENTIAL))
    # native.json is rewritten below; remove its old entry if it already existed
    # (collect_files excludes it anyway because it is in SELF_REFERENTIAL).
    target = args.target or ""
    os_name, _, arch = target.partition("-")

    doc = {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "name": args.name,
        "target": target,
        "os": os_name or None,
        "arch": arch or None,
        "abi": args.abi,
        "abi_version": int(args.abi) if str(args.abi).isdigit() else args.abi,
        "ncp_version": args.ncp_version or "",
        "libtorrent_trim": {
            "level": trim_level,
            "label": trim_label,
            "macros": trim_macros,
        },
        "sdk_version": sdk_version,
        "sdk_version_source": version_source,
        "sdk_commit": sdk_commit,
        "sdk_tag": args.sdk_tag or None,
        "sdk_tree_dirty": dirty,
        "source_date_epoch": epoch,
        "built_utc": utc_from_epoch(epoch),
        "libtorrent": pin,
        "toolchain": toolchain,
        "builder": builder,
        "build_environment": {
            "source_date_epoch": epoch,
            "workflow_ref": args.workflow_ref,
            "runner_image": args.runner_image,
        },
        "sbom": {
            "path": sbom_rel,
            "format": "CycloneDX",
            "spec_version": sbom.get("specVersion", "1.5"),
            "serial_number": sbom.get("serialNumber", ""),
            "sha256": sha256_bytes(sbom_bytes),
            "bytes": len(sbom_bytes),
            "component_count": len(sbom.get("components", []) or []),
            "dependency_count": len(sbom.get("dependencies", []) or []),
        },
        "notices": {
            "path": notices_rel,
            "sha256": sha256_bytes(notices_bytes),
            "bytes": len(notices_bytes),
            "licenses_dir": licenses_rel,
            "license_files": license_files,
        },
        "checksums": {
            "path": args.checksums_path,
            "format": "sha256sum",
            "algorithm": "SHA-256",
            "entries": len(files) + 1,  # files + native.json
        },
        "dependencies": sbom_dependencies(sbom),
        "files": files,
    }

    payload = json.dumps(doc, indent=2, sort_keys=True, ensure_ascii=False,
                         separators=(",", ": ")) + "\n"
    with open(out_path, "wb") as fh:
        fh.write(payload.encode("utf-8"))

    write_checksums(bundle_dir, checksums_out)
    print("native.json: %s (%d files, %d bytes)" % (
        out_path, len(files), os.path.getsize(out_path)))
    print("checksums: %s" % checksums_out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
