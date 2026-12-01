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


def normalize_all(argv=None):
    """Normalize every argument that names a path, in place, and return argv.

    Options are matched by name so that free-form values (a version, a commit)
    are never rewritten; an unknown option's value is left alone.
    """
    argv = list(sys.argv if argv is None else argv)
    path_options = {
        "--bundle-dir", "--out", "--deps-json", "--sbom", "--notices",
        "--ca-bundle", "--pin-json", "--libtorrent-artifacts", "--prefix",
        "--root", "--licenses-dir", "--license-root", "--license-file",
        "--checksums-out", "--tag", "--toolchain",
    }
    # Options whose value is "name=path": only the part after the first "=" is a
    # path, and the name half must survive untouched (it is a component name, an
    # artifact tag or a toolchain key).
    component_prefixed = {"--license-file", "--tag", "--toolchain"}

    index = 1
    while index < len(argv):
        token = argv[index]
        name, sep, inline = token.partition("=")
        if name in path_options:
            if sep:
                argv[index] = name + "=" + normalize_value(name, inline, component_prefixed)
            elif index + 1 < len(argv):
                argv[index + 1] = normalize_value(name, argv[index + 1], component_prefixed)
                index += 1
        index += 1
    return argv


def normalize_value(option, value, component_prefixed):
    if option in component_prefixed:
        component, sep, path = value.partition("=")
        if sep:
            return component + "=" + normalize(path)
    return normalize(value)
