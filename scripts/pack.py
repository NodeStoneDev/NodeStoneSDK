#!/usr/bin/env python3
"""Pack a bundle directory into a byte-for-byte reproducible archive.

`zip -r` and `tar -czf` both put the wall clock into the archive: zip stores each
file's mtime and, by default, a varying set of extra attributes; gzip stores the
time it ran and the archive's own filename in its header. Two runs of the release
workflow a minute apart therefore produce different SHA-256 sums for the same
inputs, which destroys the only cheap check a sceptical user has -- "download the
archive twice, compare the hash".

This script fixes every one of those fields:

  * names are sorted bytewise (LC_ALL=C equivalent) so directory traversal order
    on the build machine cannot leak into the archive;
  * every mtime is SOURCE_DATE_EPOCH, every uid/gid is 0, every user/group name
    is empty;
  * zip entries are written with a fixed external attribute set and a fixed
    compression level, and `create_system` is forced to 3 (Unix) so the archive
    does not change shape depending on which OS packed it;
  * the gzip header carries mtime 0 and no embedded filename.

Symlinks are stored as links (the Linux bundle relies on SONAME symlinks), never
followed, so the archive cannot silently grow duplicates.

Usage:
  scripts/pack.py --root <dir> --out <archive> --epoch <seconds> [--prefix <name>]

`--prefix` is the directory name the bundle should have inside the archive,
defaulting to the basename of --root.

Exit codes: 1 on a missing root, an unsupported format, or a symlink whose target
escapes the archive root (which would make the archive non-relocatable).
"""

import argparse
import gzip
import io
import os
import posixpath
import stat
import sys

import msyspath
import tarfile
import zipfile

# Fixed mtime for every member. Zip cannot represent dates before 1980, and a
# zero epoch would be clamped by unzip implementations anyway.
MIN_ZIP_EPOCH = 315532800  # 1980-01-01T00:00:00Z

# What the file type bits mean for the archive. Keeping these fixed is what makes
# the external_attr column identical between builds and between platforms.
MODE_FILE = 0o644
MODE_EXEC = 0o755
MODE_DIR = 0o755
MODE_LINK = 0o777


def die(msg):
    sys.stderr.write("pack: %s\n" % msg)
    raise SystemExit(1)


def collect(root):
    """Every entry under root, as sorted (archive_name, kind, source_path).

    os.walk order is filesystem-dependent, so the results are sorted before use.
    Symlinks are recorded as links and never descended into: a link to a
    directory would otherwise duplicate a whole subtree under a second name.
    """
    entries = []
    root = os.path.abspath(root)
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        rel_dir = os.path.relpath(dirpath, root)
        if rel_dir == ".":
            rel_dir = ""
        for name in sorted(dirnames):
            p = os.path.join(dirpath, name)
            rel = posixpath.join(rel_dir.replace(os.sep, "/"), name)
            if os.path.islink(p):
                entries.append((rel, "link", p))
                dirnames.remove(name)  # do not descend through a link
            else:
                entries.append((rel, "dir", p))
        for name in sorted(filenames):
            p = os.path.join(dirpath, name)
            rel = posixpath.join(rel_dir.replace(os.sep, "/"), name)
            kind = "link" if os.path.islink(p) else "file"
            entries.append((rel, kind, p))
    entries.sort(key=lambda e: e[0].encode("utf-8"))
    return entries


def check_links(root, entries):
    """Reject links that point outside the archive.

    A bundle is unpacked somewhere else than it was built, so a link that
    resolves only on the build machine is a defect that surfaces at runtime on
    the user's machine. Catching it here turns that into a build failure.
    """
    root = os.path.abspath(root)
    for rel, kind, p in entries:
        if kind != "link":
            continue
        target = os.readlink(p)
        if os.path.isabs(target):
            die("%s is an absolute symlink (%s); the archive would not be "
                "relocatable" % (rel, target))
        resolved = posixpath.normpath(
            posixpath.join(posixpath.dirname(rel), target.replace(os.sep, "/")))
        if resolved.startswith(".."):
            die("%s points outside the archive (%s)" % (rel, target))


def mode_for(kind, p):
    if kind == "dir":
        return MODE_DIR
    if kind == "link":
        return MODE_LINK
    st = os.lstat(p)
    # Only the executable bit is meaningful and portable; everything else is
    # normalised so a umask difference between runners cannot change the hash.
    return MODE_EXEC if (st.st_mode & stat.S_IXUSR) else MODE_FILE


def write_zip(root, out, epoch, prefix, level):
    when = max(epoch, MIN_ZIP_EPOCH)
    import time
    stamp = time.gmtime(when)[:6]  # (Y, M, D, h, m, s), all >= 1980
    entries = collect(root)
    check_links(root, entries)

    with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED,
                         compresslevel=level) as zf:
        for rel, kind, p in entries:
            arcname = prefix + "/" + rel if prefix else rel
            if kind == "dir":
                # An explicit directory entry keeps empty directories and makes
                # the member list independent of which files happen to be inside.
                zi = zipfile.ZipInfo(arcname + "/", date_time=stamp)
                zi.create_system = 3
                zi.external_attr = ((stat.S_IFDIR | MODE_DIR) << 16) | 0x10
                zi.compress_type = zipfile.ZIP_STORED
                zf.writestr(zi, b"")
                continue
            if kind == "link":
                target = os.readlink(p).replace(os.sep, "/")
                zi = zipfile.ZipInfo(arcname, date_time=stamp)
                zi.create_system = 3
                zi.external_attr = (stat.S_IFLNK | MODE_LINK) << 16
                zi.compress_type = zipfile.ZIP_STORED
                zf.writestr(zi, target.encode("utf-8"))
                continue
            zi = zipfile.ZipInfo(arcname, date_time=stamp)
            zi.create_system = 3
            zi.external_attr = (stat.S_IFREG | mode_for(kind, p)) << 16
            zi.compress_type = zipfile.ZIP_DEFLATED
            # No extra field: zipfile would otherwise add a UT/ux timestamp that
            # varies per build.
            zi.extra = b""
            with open(p, "rb") as fh:
                zf.writestr(zi, fh.read())
    return len(entries)


def write_targz(root, out, epoch, prefix):
    entries = collect(root)
    check_links(root, entries)

    # The gzip header must not carry the run time or the output filename.
    raw = open(out, "wb")
    gz = gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9)
    try:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tf:
            for rel, kind, p in entries:
                arcname = prefix + "/" + rel if prefix else rel
                ti = tarfile.TarInfo(arcname)
                ti.mtime = epoch
                ti.uid = ti.gid = 0
                ti.uname = ti.gname = ""
                if kind == "dir":
                    ti.type = tarfile.DIRTYPE
                    ti.mode = MODE_DIR
                    ti.size = 0
                    tf.addfile(ti)
                elif kind == "link":
                    ti.type = tarfile.SYMTYPE
                    ti.mode = MODE_LINK
                    ti.linkname = os.readlink(p).replace(os.sep, "/")
                    ti.size = 0
                    tf.addfile(ti)
                else:
                    ti.type = tarfile.REGTYPE
                    ti.mode = mode_for(kind, p)
                    ti.size = os.path.getsize(p)
                    with open(p, "rb") as fh:
                        tf.addfile(ti, fh)
    finally:
        gz.close()
        raw.close()
    return len(entries)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--root", required=True, help="bundle directory to pack")
    ap.add_argument("--out", required=True, help="archive to write")
    ap.add_argument("--epoch", type=int, required=True,
                    help="SOURCE_DATE_EPOCH: the one timestamp any member may have")
    ap.add_argument("--prefix", help="directory name inside the archive")
    ap.add_argument("--format", choices=["zip", "tar.gz"],
                    help="default: inferred from --out")
    ap.add_argument("--level", type=int, default=6,
                    help="deflate level for zip members (fixed on purpose)")
    args = ap.parse_args(
        msyspath.normalize_all(sys.argv[1:] if argv is None else argv))

    root = os.path.abspath(args.root)
    if not os.path.isdir(root):
        die("bundle directory not found: %s" % root)

    fmt = args.format
    if fmt is None:
        fmt = "zip" if args.out.lower().endswith(".zip") else "tar.gz"

    prefix = args.prefix
    if prefix is None:
        prefix = os.path.basename(root.rstrip("/\\"))

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    # Remove first: appending to an existing archive would carry its old members.
    if os.path.exists(args.out):
        os.remove(args.out)

    if fmt == "zip":
        n = write_zip(root, args.out, args.epoch, prefix, args.level)
    else:
        n = write_targz(root, args.out, args.epoch, prefix)

    size = os.path.getsize(args.out)
    print("packed %d entries from %s -> %s (%s, %d bytes, mtime %d)"
          % (n, root, args.out, fmt, size, args.epoch))
    return 0


if __name__ == "__main__":
    sys.exit(main())
