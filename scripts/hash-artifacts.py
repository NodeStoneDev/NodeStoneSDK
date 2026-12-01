#!/usr/bin/env python3
"""Hash the build outputs that a bundle carries, as a JSON list.

native.json records the libtorrent source pin (commit + patches) and the
compiler, but a source pin is not a binary: the same commit built with a
different compiler, a different -O level, or a different OpenSSL produces
different bytes. The only way to close that gap is to hash what the build
actually emitted, before it is copied into the bundle.

Usage:
  scripts/hash-artifacts.py --out lt-artifacts.json \
      --tag libtorrent=/c/build/lt-ucrt/libtorrent-rasterbar.dll \
      --tag libtorrent=/c/build/lt-ucrt/libtorrent-rasterbar.dll.a

Each output row is {path, name, bytes, sha256, tag}; paths are reduced to their
basename so the record does not pin the builder's directory layout.

Exit codes: 1 when a listed file is missing (a build product that vanished is a
fact worth failing on, not skipping).
"""

import argparse
import hashlib
import json
import os
import sys

import msyspath


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--out", required=True)
    ap.add_argument("--tag", action="append",
                    help="tag=path, repeatable; the tag groups outputs by project")
    args = ap.parse_args(
        msyspath.normalize_all(sys.argv[1:] if argv is None else argv))

    rows = []
    for item in args.tag or []:
        tag, sep, path = item.partition("=")
        if not sep or not path:
            sys.stderr.write("hash-artifacts: --tag expects tag=path, got %r\n" % item)
            return 1
        if not os.path.isfile(path):
            sys.stderr.write("hash-artifacts: missing build output %s\n" % path)
            return 1
        rows.append({
            "tag": tag,
            "name": os.path.basename(path),
            "bytes": os.path.getsize(path),
            "sha256": sha256_of(path),
        })

    rows.sort(key=lambda r: (r["tag"], r["name"]))
    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(rows, fh, indent=2, sort_keys=True)
        fh.write("\n")
    print("wrote %s: %d artifact(s)" % (args.out, len(rows)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
