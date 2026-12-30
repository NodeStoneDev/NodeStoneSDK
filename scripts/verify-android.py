#!/usr/bin/env python3
"""Verify the Android arm64 shared libraries and the assembled AAR.

Checks the Android packaging invariants that a host CI can assert without a
device: ELF architecture, 16KB PT_LOAD alignment, unversioned SONAMEs, the
DT_NEEDED allowlist (no shared OpenSSL), hidden OpenSSL symbols, and the AAR
layout (single ABI, four native libraries, Java classes, consumer rules).
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import zipfile
from pathlib import Path

LIBRARIES = (
    "libnodestone.so",
    "libnodestone_jni.so",
    "libtorrent-rasterbar.so",
    "libc++_shared.so",
)

ALLOWED_NEEDED = {
    "libc.so",
    "libm.so",
    "libdl.so",
    "liblog.so",
    "libandroid.so",
    "libc++_shared.so",
    "libnodestone.so",
    "libtorrent-rasterbar.so",
}

REQUIRED_CLASSES = (
    "io/nodestone/sdk/Nodestone.class",
    "io/nodestone/sdk/NodestoneClient.class",
    "io/nodestone/sdk/Options.class",
    "io/nodestone/sdk/android/AndroidTrust.class",
    "io/nodestone/sdk/android/NodestoneSeedService.class",
)


def die(message: str) -> None:
    print(f"verify-android: {message}", file=sys.stderr)
    raise SystemExit(1)


def run(tool: str, *args: str) -> str:
    proc = subprocess.run(
        [tool, *args], check=False, capture_output=True, text=True, encoding="utf-8", errors="replace"
    )
    if proc.returncode != 0:
        die(f"{tool} {' '.join(args)} failed:\n{proc.stderr.strip()}")
    return proc.stdout


def check_library(toolbin: Path, path: Path) -> None:
    readelf = str(toolbin / "llvm-readelf")
    nm = str(toolbin / "llvm-nm")
    name = path.name

    header = run(readelf, "-h", str(path))
    if not re.search(r"Class:\s+ELF64", header) or not re.search(r"Machine:\s+AArch64", header):
        die(f"{name}: not an ELF64 AArch64 shared object")
    if not re.search(r"Type:\s+DYN", header):
        die(f"{name}: not a shared object")

    program = run(readelf, "-lW", str(path))
    load_aligns = []
    for line in program.splitlines():
        parts = line.split()
        if parts and parts[0] == "LOAD":
            load_aligns.append(int(parts[-1], 16))
    if not load_aligns:
        die(f"{name}: no PT_LOAD program headers")
    if min(load_aligns) < 0x4000:
        die(f"{name}: PT_LOAD alignment {hex(min(load_aligns))} is below 16KB (0x4000)")

    dynamic = run(readelf, "-dW", str(path))
    soname_match = re.search(r"\(SONAME\)\s+Library soname: \[([^\]]+)\]", dynamic)
    if not soname_match:
        die(f"{name}: missing DT_SONAME")
    if soname_match.group(1) != name:
        die(f"{name}: DT_SONAME is {soname_match.group(1)!r}, expected {name!r}")
    needed = re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", dynamic)
    unexpected = sorted(set(needed) - ALLOWED_NEEDED)
    if unexpected:
        die(f"{name}: unexpected DT_NEEDED entries: {', '.join(unexpected)}")

    if name in ("libnodestone.so", "libtorrent-rasterbar.so"):
        symbols = run(nm, "-D", "--defined-only", str(path))
        leaked = []
        for line in symbols.splitlines():
            columns = line.split()
            if len(columns) < 3:
                continue
            symbol = columns[-1].split("@", 1)[0]
            if symbol.startswith(("SSL_", "OPENSSL_", "ossl_")):
                leaked.append(symbol)
        if leaked:
            sample = ", ".join(sorted(set(leaked))[:5])
            die(f"{name}: exports OpenSSL symbols (for example {sample})")

    print(f"verify-android: {name}: ok (LOAD align {hex(min(load_aligns))}, needed {sorted(set(needed))})")


def check_aar(aar: Path) -> None:
    with zipfile.ZipFile(aar) as archive:
        names = set(archive.namelist())
        for required in ["AndroidManifest.xml", "classes.jar", "proguard.txt"]:
            if required not in names:
                die(f"AAR is missing {required}")
        abi_dirs = {n.split("/")[1] for n in names if n.startswith("jni/") and len(n.split("/")) >= 3}
        if abi_dirs != {"arm64-v8a"}:
            die(f"AAR must contain only the arm64-v8a ABI, found: {sorted(abi_dirs)}")
        for library in LIBRARIES:
            member = f"jni/arm64-v8a/{library}"
            if member not in names:
                die(f"AAR is missing {member}")
        classes = archive.read("classes.jar")
    import io

    with zipfile.ZipFile(io.BytesIO(classes)) as jar:
        class_names = set(jar.namelist())
        for required in REQUIRED_CLASSES:
            if required not in class_names:
                die(f"classes.jar is missing {required}")
    print(f"verify-android: AAR {aar.name}: ok")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jni-dir", type=Path, help="directory containing the four arm64 .so files")
    parser.add_argument("--aar", type=Path, help="assembled AAR to inspect")
    parser.add_argument("--toolbin", type=Path, help="NDK llvm toolchain bin directory")
    args = parser.parse_args()
    if not args.jni_dir and not args.aar:
        parser.error("at least one of --jni-dir or --aar is required")

    toolbin = args.toolbin
    if args.jni_dir:
        if not args.jni_dir.is_dir():
            die(f"JNI directory does not exist: {args.jni_dir}")
        if toolbin is None:
            die("pass --toolbin for the ELF checks")
        if not (toolbin / "llvm-readelf").exists():
            die(f"llvm-readelf not found under {toolbin}")
        for library in LIBRARIES:
            path = args.jni_dir / library
            if not path.is_file():
                die(f"missing native library: {path}")
            check_library(toolbin, path)

    if args.aar:
        if not args.aar.is_file():
            die(f"AAR does not exist: {args.aar}")
        check_aar(args.aar)
    print("verify-android: all checks passed")


if __name__ == "__main__":
    main()
