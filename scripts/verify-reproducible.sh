#!/usr/bin/env bash
#
# Check that a native bundle is reproducible.
#
# Two independent questions, answered separately because they fail for different
# reasons and are fixed in different places:
#
#   1. Packaging determinism (this script, always checked)
#      Pack the same directory twice and compare the archives byte for byte.
#      A failure here means an archive field still carries the wall clock, the
#      packing user, or an unstable ordering -- see scripts/pack.py.
#
#   2. Build determinism (checked when --against is given)
#      Compare two bundles produced by two separate builds of the same commit.
#      A failure here means the compiler, linker or strip(1) put something
#      machine-specific into the objects; the first differing file usually names
#      the culprit (PE TimeDateStamp, an absolute path, a build id).
#
# Usage:
#   scripts/verify-reproducible.sh --bundle dist/nodestone-native-windows-x64
#   scripts/verify-reproducible.sh --bundle build-a/x64 --against build-b/x64 \
#       --format zip --epoch 1764500000
#
# Exit codes:
#   0  both checks passed
#   1  a check failed (the failing file names are printed)
#   2  bad usage or a missing input

set -euo pipefail

die() { printf 'verify-reproducible: %s\n' "$*" >&2; exit 1; }
note() { printf 'verify-reproducible: %s\n' "$*" >&2; }

BUNDLE=""
AGAINST=""
FORMAT=""
EPOCH=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --bundle)  BUNDLE="${2:-}"; shift 2 ;;
        --against) AGAINST="${2:-}"; shift 2 ;;
        --format)  FORMAT="${2:-}"; shift 2 ;;
        --epoch)   EPOCH="${2:-}"; shift 2 ;;
        -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

[[ -n "$BUNDLE" ]] || die "--bundle is required"
[[ -d "$BUNDLE" ]] || die "bundle directory not found: $BUNDLE"

# The epoch must be the same for any two runs being compared, so it is an input
# rather than something this script invents. Fall back to SOURCE_DATE_EPOCH,
# which is what the workflows export.
if [[ -z "$EPOCH" ]]; then
    EPOCH="${SOURCE_DATE_EPOCH:-}"
fi
[[ -n "$EPOCH" ]] || die "no --epoch and no SOURCE_DATE_EPOCH: two packs of different epochs are expected to differ"
[[ "$EPOCH" =~ ^[0-9]+$ ]] || die "--epoch must be an integer, got '$EPOCH'"

if [[ -z "$FORMAT" ]]; then
    case "$(basename "$BUNDLE")" in
        *windows*) FORMAT="zip" ;;
        *)         FORMAT="tar.gz" ;;
    esac
fi
case "$FORMAT" in
    zip|tar.gz) ;;
    *) die "--format must be zip or tar.gz, got '$FORMAT'" ;;
esac

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PACK="$HERE/pack.py"
[[ -f "$PACK" ]] || die "pack.py not found next to this script: $PACK"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

PREFIX="$(basename "$BUNDLE")"

pack_once() {  # <out>
    local out="$1"
    if [[ "$FORMAT" == "zip" ]]; then
        python3 "$PACK" --root "$BUNDLE" --prefix "$PREFIX" \
            --out "$out" --format zip --epoch "$EPOCH" >/dev/null
    else
        python3 "$PACK" --root "$BUNDLE" --prefix "$PREFIX" \
            --out "$out" --format tar.gz --epoch "$EPOCH" >/dev/null
    fi
}

sha_of() { python3 - "$1" <<'PY'
import hashlib, sys
h = hashlib.sha256()
with open(sys.argv[1], "rb") as fh:
    for chunk in iter(lambda: fh.read(1 << 20), b""):
        h.update(chunk)
print(h.hexdigest())
PY
}

# ---------------------------------------------------------------------------
# 1. Packaging determinism
# ---------------------------------------------------------------------------
note "packaging $BUNDLE twice at epoch $EPOCH as $FORMAT"
pack_once "$WORK/a.$FORMAT"
# A sleep is not needed and would be noise: pack.py reads the epoch from the
# argument, never from the clock, so a second pass started in the same wall-clock
# second would be a weaker test, not a stronger one.
pack_once "$WORK/b.$FORMAT"

A_SHA="$(sha_of "$WORK/a.$FORMAT")"
B_SHA="$(sha_of "$WORK/b.$FORMAT")"
A_SIZE="$(stat -c%s "$WORK/a.$FORMAT")"
B_SIZE="$(stat -c%s "$WORK/b.$FORMAT")"
printf '  run 1: %s  %s bytes\n' "$A_SHA" "$A_SIZE"
printf '  run 2: %s  %s bytes\n' "$B_SHA" "$B_SIZE"

packaging_ok=1
if [[ "$A_SHA" != "$B_SHA" ]]; then
    packaging_ok=0
    note "FAIL: two packs of the same tree differ; something in the archive is not a function of the content"
fi

# ---------------------------------------------------------------------------
# 2. Build determinism (optional)
# ---------------------------------------------------------------------------
build_ok=1
build_checked=0
if [[ -n "$AGAINST" ]]; then
    [[ -d "$AGAINST" ]] || die "--against directory not found: $AGAINST"
    build_checked=1
    note "comparing $BUNDLE against $AGAINST"

    # Compare the trees first: a differing file is the actionable finding, and a
    # differing archive hash alone would not say which file to look at.
    LISTA="$WORK/list-a.txt"
    LISTB="$WORK/list-b.txt"
    ( cd "$BUNDLE"  && find . -type f -print0 | xargs -0 -r sha256sum 2>/dev/null | sed 's|\./||' | LC_ALL=C sort -k2 ) > "$LISTA" || true
    ( cd "$AGAINST" && find . -type f -print0 | xargs -0 -r sha256sum 2>/dev/null | sed 's|\./||' | LC_ALL=C sort -k2 ) > "$LISTB" || true

    DIFF="$WORK/diff.txt"
    if ! diff -u "$LISTA" "$LISTB" > "$DIFF"; then
        build_ok=0
        differing="$(awk '/^---|^\+\+\+/ {next} /^[-+]/ {print $2}' "$DIFF" | LC_ALL=C sort -u)"
        count="$(printf '%s\n' "$differing" | grep -c . || true)"
        if [[ "$count" -eq 0 ]]; then
            # A diff with no parseable path means the two listings differ in a
            # way this extraction does not understand; say so instead of
            # reporting "0 files differ" next to a failure.
            note "FAIL: the file listings differ but no path could be extracted;"
            note "      inspect the diff below"
            sed 's/^/    /' "$DIFF" >&2
            differing="(unparsed)"
        else
            note "FAIL: $count file(s) differ between the two builds:"
            printf '%s\n' "$differing" | head -20 | sed 's/^/    /' >&2
            if [[ "$count" -gt 20 ]]; then
                note "    ... and $((count - 20)) more"
            fi
        fi
        # The two most common causes, stated where the failure is read rather
        # than buried in the docs.
        case "$differing" in
            *".dll"*|*".so"*)
                note "    hint: a differing binary usually means the PE TimeDateStamp" \
                     "or a build-id was not pinned; export SOURCE_DATE_EPOCH before strip" \
                     "and pass -Wl,--no-insert-timestamp when linking"
                ;;
        esac
    else
        note "all $(grep -c . "$LISTA" || true) files are byte-identical"
    fi
fi

# ---------------------------------------------------------------------------
# Verdict
# ---------------------------------------------------------------------------
if [[ "$packaging_ok" -eq 1 && "$build_ok" -eq 1 ]]; then
    if [[ "$build_checked" -eq 1 ]]; then
        echo "REPRODUCIBLE: packaging deterministic, two builds byte-identical"
    else
        echo "PACKAGING DETERMINISTIC: two packs of this tree are identical"
        echo "  (build determinism not checked; pass --against <second build> to compare two independently built trees)"
    fi
    exit 0
fi

[[ "$packaging_ok" -eq 1 ]] || echo "NOT REPRODUCIBLE: packaging differs between two packs of the same tree" >&2
[[ "$build_ok" -eq 1 ]] || echo "NOT REPRODUCIBLE: two builds of the same inputs differ" >&2
exit 1
