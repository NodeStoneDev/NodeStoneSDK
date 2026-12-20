#!/usr/bin/env python3
"""Create deterministic release archives from a staged directory.

The same staged tree packs to the same bytes regardless of file mtimes, the
current timezone, umask, uid/gid or directory enumeration order:

* entries are sorted by their UTF-8 archive path;
* file modes are normalised (0644, or 0755 when any execute bit is set);
  directory modes are 0755 and symlinks 0777;
* mtimes come from --epoch / SOURCE_DATE_EPOCH (0 by default), never from the
  filesystem;
* uid/gid are 0 and user/group names are empty in tar archives;
* gzip headers carry no file name and mtime 0;
* zip entries use a fixed DOS timestamp derived from the epoch.

Only the Python standard library is used, so the script runs unchanged on
Linux, macOS and Windows (Git Bash / MSYS2).
"""

import argparse
import gzip
import io
import os
import stat
import sys
import tarfile
import time
import zipfile

MIN_ZIP_EPOCH = 315532800  # 1980-01-01T00:00:00Z, the earliest zip timestamp
MAX_ZIP_EPOCH = 4354819199  # 2107-12-31T23:59:59Z
MODE_FILE = 0o644
MODE_EXEC = 0o755
MODE_DIR = 0o755
MODE_LINK = 0o777


def _posix(path):
    return path.replace(os.sep, "/").replace("\\", "/")


def _norm_rel(rel):
    rel = rel.strip("/")
    if not rel or rel == ".":
        return ""
    parts = rel.split("/")
    if any(p in ("", ".", "..") for p in parts):
        raise SystemExit("invalid relative path component in %r" % rel)
    return rel


def _check_link(rel, target):
    if target.startswith("/") or target.startswith("\\"):
        raise SystemExit("refusing absolute symlink: %s -> %s" % (rel, target))
    if len(target) > 1 and target[1] == ":":
        raise SystemExit("refusing drive-qualified symlink: %s -> %s" % (rel, target))
    base = rel.rsplit("/", 1)[0] if "/" in rel else ""
    depth = 0
    for part in (base.split("/") if base else []) + target.replace("\\", "/").split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            depth -= 1
            if depth < 0:
                raise SystemExit("refusing symlink escaping archive root: %s -> %s" % (rel, target))
        else:
            depth += 1


def collect(root, prefix):
    """Return sorted (kind, rel, mode, payload) entries below root."""
    if not os.path.isdir(root):
        raise SystemExit("stage root is not a directory: %s" % root)
    entries = []

    def walk(abs_dir, rel_dir):
        with os.scandir(abs_dir) as it:
            items = sorted(it, key=lambda e: e.name)
        for item in items:
            rel = item.name if not rel_dir else rel_dir + "/" + item.name
            if item.is_symlink():
                target = os.readlink(item.path)
                _check_link(rel, target)
                entries.append(("symlink", rel, MODE_LINK, target))
            elif item.is_dir(follow_symlinks=False):
                entries.append(("dir", rel, MODE_DIR, None))
                walk(item.path, rel)
            elif item.is_file(follow_symlinks=False):
                st = item.stat(follow_symlinks=False)
                mode = MODE_EXEC if (st.st_mode & 0o111) else MODE_FILE
                with open(item.path, "rb") as fh:
                    data = fh.read()
                entries.append(("file", rel, mode, data))
            else:
                raise SystemExit("unsupported filesystem entry in stage: %s" % item.path)

    walk(root, "")
    prefix = _norm_rel(prefix) if prefix else ""
    entries.sort(key=lambda e: e[1].encode("utf-8"))
    if prefix:
        entries.insert(0, ("dir", "", MODE_DIR, None))
    return entries, prefix


def _arcname(prefix, rel):
    if not rel:
        return prefix
    return prefix + "/" + rel if prefix else rel


def write_zip(entries, prefix, out_path, epoch, level):
    dt = tuple(time.gmtime(max(MIN_ZIP_EPOCH, min(epoch, MAX_ZIP_EPOCH)))[:6])
    tmp_path = out_path + ".tmp"
    with zipfile.ZipFile(tmp_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=level) as zf:
        for kind, rel, mode, payload in entries:
            arc = _arcname(prefix, rel)
            if kind == "dir":
                zi = zipfile.ZipInfo(arc + "/", date_time=dt)
                zi.create_system = 3
                zi.external_attr = ((stat.S_IFDIR | MODE_DIR) << 16) | 0x10
                zi.compress_type = zipfile.ZIP_STORED
                zf.writestr(zi, b"")
            elif kind == "symlink":
                zi = zipfile.ZipInfo(arc, date_time=dt)
                zi.create_system = 3
                zi.external_attr = (stat.S_IFLNK | MODE_LINK) << 16
                zf.writestr(zi, payload.encode("utf-8"), compress_type=zipfile.ZIP_DEFLATED,
                            compresslevel=level)
            else:
                zi = zipfile.ZipInfo(arc, date_time=dt)
                zi.create_system = 3
                zi.external_attr = (stat.S_IFREG | mode) << 16
                zf.writestr(zi, payload, compress_type=zipfile.ZIP_DEFLATED, compresslevel=level)
    os.replace(tmp_path, out_path)


def write_targz(entries, prefix, out_path, epoch):
    tmp_path = out_path + ".tmp"
    with open(tmp_path, "wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9) as gz:
            with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tf:
                for kind, rel, mode, payload in entries:
                    arc = _arcname(prefix, rel)
                    ti = tarfile.TarInfo(arc + "/" if kind == "dir" else arc)
                    ti.mtime = epoch
                    ti.uid = 0
                    ti.gid = 0
                    ti.uname = ""
                    ti.gname = ""
                    if kind == "dir":
                        ti.type = tarfile.DIRTYPE
                        ti.mode = MODE_DIR
                        ti.size = 0
                        tf.addfile(ti, io.BytesIO())
                    elif kind == "symlink":
                        ti.type = tarfile.SYMTYPE
                        ti.mode = MODE_LINK
                        ti.linkname = payload
                        ti.size = 0
                        tf.addfile(ti, io.BytesIO())
                    else:
                        ti.type = tarfile.REGTYPE
                        ti.mode = mode
                        ti.size = len(payload)
                        tf.addfile(ti, io.BytesIO(payload))
    os.replace(tmp_path, out_path)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Create a deterministic zip or tar.gz archive.")
    parser.add_argument("--root", required=True, help="staged directory to archive")
    parser.add_argument("--out", required=True, help="output archive path")
    parser.add_argument("--format", choices=("zip", "tar.gz"), default=None)
    parser.add_argument("--prefix", default="", help="optional top-level directory inside the archive")
    parser.add_argument("--epoch", type=int, default=None,
                        help="fixed mtime in seconds (default: SOURCE_DATE_EPOCH or 0)")
    parser.add_argument("--level", type=int, default=9, help="zip compression level (default: 9)")
    args = parser.parse_args(argv)

    fmt = args.format
    if fmt is None:
        fmt = "zip" if args.out.lower().endswith(".zip") else "tar.gz"
    epoch = args.epoch
    if epoch is None:
        raw = os.environ.get("SOURCE_DATE_EPOCH", "").strip()
        epoch = int(raw) if raw else 0
    if epoch < 0:
        raise SystemExit("--epoch must be non-negative")
    if not 0 <= args.level <= 9:
        raise SystemExit("--level must be between 0 and 9")

    entries, prefix = collect(args.root, args.prefix)
    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    if os.path.exists(args.out):
        os.remove(args.out)
    if fmt == "zip":
        write_zip(entries, prefix, args.out, epoch, args.level)
    else:
        write_targz(entries, prefix, args.out, epoch)
    print("packed %s (%d entries, epoch %d)" % (args.out, len(entries), epoch))
    return 0


if __name__ == "__main__":
    sys.exit(main())
