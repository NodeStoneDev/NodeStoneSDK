#!/usr/bin/env python3
"""Self-check for scripts/msyspath.py.

Both halves of the release toolchain have to agree on how a path is spelled, and
the failure mode when they do not is a confusing ENOENT far from the argument
that caused it. That happened twice: once because ``$RUNNER_TEMP`` is
``D:\\a\\_temp`` on a Windows runner while the MSYS python resolves paths with
POSIX rules, and once because the normalization walked a hand-maintained list of
"which options are paths" that had gaps.

These cases pin both halves of the contract: a drive-letter path is rewritten to
the form the running interpreter understands, and nothing that is not a path is
touched. Run it on any platform:

  scripts/test-msyspath.py

Exit code 1 on any failure.
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import msyspath  # noqa: E402

WIN_BUNDLE = r"D:\a\NodeStoneSDK\NodeStoneSDK/dist/nodestone-native-windows-x64"
POSIX_BUNDLE = "/d/a/NodeStoneSDK/NodeStoneSDK/dist/nodestone-native-windows-x64"
WIN_TEMP = r"D:\a\_temp/x.json"
POSIX_TEMP = "/d/a/_temp/x.json"

failures = []


def check(name, got, want):
    if got == want:
        return
    failures.append(name)
    sys.stderr.write("FAIL %s\n  got  %r\n  want %r\n" % (name, got, want))


def as_msys(fn):
    """Run fn with the MSYS branch forced on."""
    original = msyspath._is_msys
    msyspath._is_msys = lambda: True
    try:
        return fn()
    finally:
        msyspath._is_msys = original


def as_native(fn):
    """Run fn with the MSYS branch forced off (i.e. native Windows rules)."""
    original = msyspath._is_msys
    msyspath._is_msys = lambda: False
    try:
        return fn()
    finally:
        msyspath._is_msys = original


# ---- MSYS: drive-letter paths must become /d/... ---------------------------

def msys_cases():
    check("msys backslash", msyspath.normalize(WIN_TEMP), POSIX_TEMP)
    check("msys forward slash", msyspath.normalize("D:/a/_temp/x.json"), POSIX_TEMP)
    check("msys mixed separators", msyspath.normalize(WIN_BUNDLE), POSIX_BUNDLE)
    check("msys posix passthrough", msyspath.normalize("/usr/share/doc"), "/usr/share/doc")
    check("msys relative passthrough", msyspath.normalize("third_party/x.txt"),
          "third_party/x.txt")
    check("msys empty", msyspath.normalize(""), "")

    # The bug that shipped: the first option was skipped because the scan
    # assumed argv[0] was a program name.
    check("msys first-position option",
          msyspath.normalize_all(["--bundle-dir", WIN_BUNDLE, "--out", WIN_TEMP])[1],
          POSIX_BUNDLE)
    check("msys inline value",
          msyspath.normalize_all(["--out=" + WIN_TEMP])[0],
          "--out=" + POSIX_TEMP)
    check("msys tag form",
          msyspath.normalize_all(["--tag", "libtorrent=" + WIN_TEMP])[1],
          "libtorrent=" + POSIX_TEMP)
    check("msys license-file form",
          msyspath.normalize_all(["--license-file", "Boost=" + WIN_TEMP])[1],
          "Boost=" + POSIX_TEMP)
    check("msys toolchain form",
          msyspath.normalize_all(["--toolchain", "cc=" + WIN_TEMP])[1],
          "cc=" + POSIX_TEMP)

    # Non-path values must survive, including ones that contain a slash or a
    # colon without being drive-letter absolute paths.
    untouched = [
        ("--workflow-ref", "NodeStoneDev/NodeStoneSDK/.github/workflows/x.yml@abc123"),
        ("--sdk-version", "0.2.0"),
        ("--libtorrent-commit", "cfdf9e5b6d463f39bd171e00d8523ae60addc1cf"),
        ("--source-date-epoch", "1796084076"),
        ("--target", "x86_64-pc-windows-gnu"),
        ("--builder", "ci=GitHub Actions"),
        ("--runner-image", "ubuntu-22.04"),
        ("--name", "nodestone-native-windows-x64"),
    ]
    for option, value in untouched:
        check("msys untouched " + option,
              msyspath.normalize_all([option, value])[1], value)

    # A URL must not be mistaken for a drive-letter path ("https:" is not "h:").
    url = "https://example.com/x.zip"
    check("msys url untouched", msyspath.normalize(url), url)


# ---- native Windows: /c/... must become C:/... -----------------------------

def native_cases():
    if os.name != "nt":
        return
    check("native posix drive", msyspath.normalize("/c/Users/x"), "C:/Users/x")
    check("native drive passthrough", msyspath.normalize(WIN_TEMP), WIN_TEMP)
    check("native first-position option",
          msyspath.normalize_all(["--bundle-dir", "/c/build/x"])[1], "C:/build/x")
    # A POSIX path that only looks like a drive ("/usr" is not "/u/sr").
    check("native usr untouched", msyspath.normalize("/usr/share/doc"), "/usr/share/doc")


as_msys(msys_cases)
as_native(native_cases)

if failures:
    sys.stderr.write("\n%d check(s) failed\n" % len(failures))
    sys.exit(1)
print("msyspath: all checks passed")
