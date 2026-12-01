"""Path handling shared by the release scripts.

The release workflow runs inside MSYS2, where ``python`` is the MSYS build: it
reports ``sys.platform == "msys"`` and resolves paths with POSIX rules, so a
Windows path such as ``D:\\a\\_temp\\x.json`` is *relative* to it. ``os.path
.abspath`` then glues it onto the working directory and produces
``/d/a/repo/repo/D:\\a\\_temp``, which fails with ENOENT somewhere far from the
actual mistake.

Native Windows Python has the opposite rule, so a single spelling cannot serve
both. ``normalize`` accepts either and returns something the running
interpreter understands:

* ``D:\\a\\x`` and ``D:/a/x`` become ``/d/a/x`` under MSYS/Cygwin,
* ``/c/Users/...`` becomes ``C:/Users/...`` under native Windows Python,
* anything else is returned unchanged.

Recognition is by *shape*, not by option name. An earlier version kept a list of
which options name a path and only rewrote those; that list then drifted -- it
was missing ``--bundle-dir`` in one call shape and ``--tag``/``--toolchain``
entirely -- and every gap was silent. The drive-letter form is specific enough
that matching it anywhere in a value is a reliable signal: a version, a commit
SHA, a URL or a ``--workflow-ref`` never looks like ``X:/`` or ``X:\\``.
"""

import os
import re
import sys

_WINDOWS_DRIVE = re.compile(r"^([A-Za-z]):[\\/](.*)$")
_POSIX_DRIVE = re.compile(r"^/([A-Za-z])/(.*)$")


def _is_msys():
    return sys.platform.startswith(("msys", "cygwin"))


def normalize(path):
    """Return ``path`` spelled the way this interpreter resolves it."""
    if not path:
        return path

    if _is_msys():
        match = _WINDOWS_DRIVE.match(path)
        if match:
            drive, rest = match.groups()
            return "/" + drive.lower() + "/" + rest.replace("\\", "/")
        return path

    if os.name == "nt":
        match = _POSIX_DRIVE.match(path)
        if match:
            drive, rest = match.groups()
            return drive.upper() + ":/" + rest
    return path


def normalize_value(value):
    """Normalize a value that may be a bare path or ``name=path``.

    ``--tag libtorrent=<path>``, ``--license-file Boost=<path>`` and
    ``--toolchain cc=<path>`` carry a label before the path. Only the part after
    the first ``=`` is a path, and the label must survive untouched. The path
    half is rewritten only when ``normalize`` actually recognizes it, so a value
    like ``ci=GitHub Actions`` or ``runner_image=ubuntu-22.04`` is left alone.
    """
    if not value:
        return value
    label, sep, path = value.partition("=")
    if sep:
        normalized = normalize(path)
        if normalized != path:
            return label + "=" + normalized
    return normalize(value)


def normalize_all(argv=None):
    """Normalize every argument that looks like a filesystem path.

    ``argv`` is the argument list *without* the program name -- the call sites
    pass ``sys.argv[1:]``. Scanning therefore starts at index 0: skipping a
    presumed program name here would silently leave the first option
    unnormalized, which is exactly the shape CI uses
    (``gen-sbom.py --bundle-dir "$DEST" ...``).

    A token that is not a value is never rewritten, because the rewrite is a
    no-op for anything that is not a drive-letter path -- option names,
    ``store_true`` flags and their neighbours all fall through untouched.
    """
    argv = list(sys.argv[1:] if argv is None else argv)

    for index, token in enumerate(argv):
        if token.startswith("--") and "=" in token:
            name, _, value = token.partition("=")
            argv[index] = name + "=" + normalize_value(value)
        elif token.startswith("-"):
            continue
        else:
            argv[index] = normalize_value(token)
    return argv
