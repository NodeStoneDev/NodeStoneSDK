#!/usr/bin/env bash
#
# Fetch and pin the Nodestone libtorrent fork at the commit recorded in
# cmake/libtorrent-ns.lock.
#
# Every workflow (native-release.yml on both platforms, ci.yml on both platforms)
# goes through this script instead of `git clone --branch NS`, so there is exactly
# one place where the build input is decided, and one place that can fail loudly.
#
# Usage:
#   scripts/fetch-libtorrent.sh <destination-dir>
#
# On success it writes <destination-dir>/.pin.json with the facts the release
# metadata needs, and prints the same key=value pairs on stdout for callers that
# would rather capture them directly:
#
#   libtorrent_commit=<40-hex>
#   libtorrent_branch_tip=<40-hex>      # tip of NS as observed right now
#   libtorrent_branch_ahead_by=<n>      # commits the tip is ahead of the pin
#   libtorrent_version=<x.y.z.w>        # read from include/libtorrent/version.hpp
#   libtorrent_version_num=<int>
#   libtorrent_version_revision=<hex|empty>
#   try_signal_commit=<40-hex>
#   fork_pending_patches_count=<n>
#
# <destination-dir>/.pin.json additionally carries fork_pending_patches: an array
# of {name, sha256, bytes} for every cmake/fork-pending/*.patch applied on top of
# the pin, empty when none were. GITHUB_ENV also receives
# FORK_PENDING_PATCHES_JSON holding that array as one line of JSON.
#
# Environment:
#   GITHUB_ENV  if set, the KEY=VALUE lines are additionally appended to it.
#
# Exit codes: 1 on any pin mismatch, missing commit, or unreadable version header.

set -euo pipefail

die() { printf 'fetch-libtorrent: %s\n' "$*" >&2; exit 1; }
note() { printf 'fetch-libtorrent: %s\n' "$*" >&2; }

[[ $# -eq 1 ]] || die "usage: $0 <destination-dir>"
DEST="$1"

LOCK="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/cmake/libtorrent-ns.lock"
[[ -f "$LOCK" ]] || die "lock file not found: $LOCK"

# The lock is shell-assignments; clear the variables first so a lock that stops
# defining one of them cannot silently inherit a value from the environment.
NS_LIBTORRENT_REPOSITORY=""
NS_LIBTORRENT_BRANCH=""
NS_LIBTORRENT_COMMIT=""
NS_LIBTORRENT_TRY_SIGNAL_COMMIT=""
set -a
# shellcheck disable=SC1090
. "$LOCK"
set +a

for v in NS_LIBTORRENT_REPOSITORY NS_LIBTORRENT_BRANCH NS_LIBTORRENT_COMMIT; do
    [[ -n "${!v:-}" ]] || die "$v is not set in $LOCK"
done

EXPECTED="$(printf '%s' "$NS_LIBTORRENT_COMMIT" | tr 'A-Z' 'a-z')"
[[ "$EXPECTED" =~ ^[0-9a-f]{40}$ ]] \
    || die "NS_LIBTORRENT_COMMIT must be a full 40-hex SHA, got '$NS_LIBTORRENT_COMMIT'"

note "repository=$NS_LIBTORRENT_REPOSITORY branch=$NS_LIBTORRENT_BRANCH"
note "pinned commit=$EXPECTED"

rm -rf "$DEST"
mkdir -p "$(dirname "$DEST")"

# Fetch the pinned commit directly rather than cloning the branch and hoping:
# `git fetch <url> <sha>` works for any commit a server has reachable, including
# one that is no longer the branch tip, and it transfers only that history.
git init -q "$DEST"
git -C "$DEST" remote add origin "$NS_LIBTORRENT_REPOSITORY"
git -C "$DEST" fetch -q --depth 1 origin "$EXPECTED" \
    || die "cannot fetch commit $EXPECTED from $NS_LIBTORRENT_REPOSITORY (is it pushed to a reachable ref?)"

ACTUAL="$(git -C "$DEST" rev-parse FETCH_HEAD)"
[[ "$ACTUAL" = "$EXPECTED" ]] \
    || die "fetched commit $ACTUAL does not match the locked $EXPECTED"

git -C "$DEST" checkout -q --detach "$EXPECTED"
CHECKOUT="$(git -C "$DEST" rev-parse HEAD)"
[[ "$CHECKOUT" = "$EXPECTED" ]] \
    || die "checked out $CHECKOUT but the lock says $EXPECTED"

# Submodule: the gitlink is part of the pinned tree, so it is inherited, not
# chosen. Only deps/try_signal is needed (webtorrent=OFF, OpenSSL not GnuTLS).
if [[ -n "${NS_LIBTORRENT_TRY_SIGNAL_COMMIT:-}" ]]; then
    PINNED_SUB="$(git -C "$DEST" rev-parse HEAD:deps/try_signal 2>/dev/null || true)"
    if [[ -n "$PINNED_SUB" && "$PINNED_SUB" != "$NS_LIBTORRENT_TRY_SIGNAL_COMMIT" ]]; then
        note "WARNING: deps/try_signal gitlink is $PINNED_SUB, lock records $NS_LIBTORRENT_TRY_SIGNAL_COMMIT"
        note "WARNING: the tree (the gitlink) wins; update cmake/libtorrent-ns.lock to match"
    fi
    git -C "$DEST" submodule update -q --init --depth 1 deps/try_signal \
        || die "cannot initialise deps/try_signal"
    ACTUAL_SUB="$(git -C "$DEST" rev-parse HEAD:deps/try_signal)"
    [[ "$ACTUAL_SUB" = "${PINNED_SUB:-$ACTUAL_SUB}" ]] \
        || die "deps/try_signal checked out at $ACTUAL_SUB, expected ${PINNED_SUB}"
fi

# ---------------------------------------------------------------------------
# Patches applied on top of the pin.
#
# The pin names a commit, but the real build input is "that commit plus the
# patches this tree carries". Recording only the commit would let someone drop a
# file into cmake/fork-pending/ and ship a binary that no commit describes, and
# would make the two builds of the same tag diverge with nothing in the metadata
# to explain why. So the patches are applied in a fixed (lexicographic, byte
# order) sequence, a failed application is fatal, and every applied file is
# recorded by name and sha256 in .pin.json and native.json.
#
# An empty directory yields an empty array rather than an absent key: "there
# were no patches" is itself a fact worth being able to see in a shipped
# artifact, and a missing key is indistinguishable from an old workflow that
# never looked.
# ---------------------------------------------------------------------------
PATCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/cmake/fork-pending"
PATCH_FILES=()
if [[ -d "$PATCH_DIR" ]]; then
    shopt -s nullglob
    for p in "$PATCH_DIR"/*.patch; do PATCH_FILES+=("$p"); done
    shopt -u nullglob
fi
if (( ${#PATCH_FILES[@]} > 1 )); then
    # sort(1) under LC_ALL=C, not the shell's locale collation: the apply order
    # has to be identical on every machine, including ones where "ä" sorts
    # differently from "z". Read back line by line instead of mapfile(1):
    # macOS ships bash 3.2, which has no mapfile.
    _sorted_patches=()
    while IFS= read -r p; do _sorted_patches+=("$p"); done \
        < <(printf '%s\n' "${PATCH_FILES[@]}" | LC_ALL=C sort)
    PATCH_FILES=("${_sorted_patches[@]}")
    unset _sorted_patches
fi

if (( ${#PATCH_FILES[@]} == 0 )); then
    note "no fork-pending patches under $PATCH_DIR"
else
    # Idempotence: a second run against a dirty destination must not fail on
    # an already-applied hunk, so start from the pristine tree.
    git -C "$DEST" checkout -q -- .
    for p in "${PATCH_FILES[@]}"; do
        pname="$(basename "$p")"
        git -C "$DEST" apply --whitespace=nowarn "$p" \
            || die "cannot apply fork-pending patch $pname to $EXPECTED; the pin and the patch disagree"
        note "applied fork-pending patch $pname"
    done
fi

FORK_PATCHES_JSON="$(python3 - "${PATCH_FILES[@]+"${PATCH_FILES[@]}"}" <<'PY'
import hashlib, json, os, sys

entries = []
for path in sys.argv[1:]:
    with open(path, "rb") as fh:
        data = fh.read()
    entries.append({
        "name": os.path.basename(path),
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
    })
print(json.dumps(entries, sort_keys=True, separators=(",", ":")))
PY
)"

# ---------------------------------------------------------------------------
# libtorrent's own version, read from the pinned tree's header.
#
# The released native.json used to carry a hardcoded "2.1.3.0" literal. That is
# not evidence of anything: a fork can change code without touching its version
# header, and a typo in the workflow would never be caught. Reading the header
# makes the reported version a property of the pinned commit.
# ---------------------------------------------------------------------------
VERSION_HPP="$DEST/include/libtorrent/version.hpp"
[[ -f "$VERSION_HPP" ]] || die "missing $VERSION_HPP in the pinned tree"

macro_of() {
    # $1 = macro name; prints the token after it, empty when undefined.
    # Tolerates both "#define X 1" and "#  define X 1" spellings.
    awk -v name="$1" '
        {
            rest = $0
            sub(/^[[:space:]]*#[[:space:]]*define[[:space:]]+/, "", rest)
            if (rest == $0) next                 # not a #define line at all
            split(rest, f, /[[:space:]]+/)
            if (f[1] != name) next
            v = f[2]
            sub(/(\/\/|\/\*).*$/, "", v)         # drop trailing comments
            sub(/[[:space:]]+$/, "", v)
            gsub(/"/, "", v)                     # LIBTORRENT_VERSION is a C string
            print v
            exit
        }
    ' "$VERSION_HPP"
}

LT_MAJOR="$(macro_of LIBTORRENT_VERSION_MAJOR)"
LT_MINOR="$(macro_of LIBTORRENT_VERSION_MINOR)"
LT_TINY="$(macro_of LIBTORRENT_VERSION_TINY)"
LT_STR="$(macro_of LIBTORRENT_VERSION)"
LT_NUM="$(macro_of LIBTORRENT_VERSION_NUM)"
LT_REV="$(macro_of LIBTORRENT_REVISION)"

[[ -n "$LT_MAJOR" && -n "$LT_MINOR" && -n "$LT_TINY" ]] \
    || die "cannot read LIBTORRENT_VERSION_{MAJOR,MINOR,TINY} from $VERSION_HPP"

# LIBTORRENT_VERSION is the presentation string (e.g. 2.1.3.0). Trust it only if
# it agrees with the numeric components; otherwise synthesise from the numbers.
DERIVED="${LT_MAJOR}.${LT_MINOR}.${LT_TINY}"
if [[ -n "$LT_STR" && "$LT_STR" == "$DERIVED"* ]]; then
    LT_VERSION="$LT_STR"
else
    note "WARNING: LIBTORRENT_VERSION='$LT_STR' disagrees with $DERIVED; reporting $DERIVED"
    LT_VERSION="$DERIVED"
fi

# LIBTORRENT_VERSION_NUM is (major*10000 + minor*100 + tiny). The header spells it
# out as a macro expression, so the extracted token is not a number; synthesise
# from the components instead and only accept the header value when it is digital.
if [[ ! "${LT_NUM:-}" =~ ^[0-9]+$ ]]; then
    LT_NUM=$(( LT_MAJOR * 10000 + LT_MINOR * 100 + LT_TINY ))
fi

# ---------------------------------------------------------------------------
# How far the branch tip has moved past the pin. This is diagnostic only: it
# tells a reviewer "the pin is N commits behind NS", it never changes the build.
# Needs an unshallow fetch of the branch, which is cheap (one commit graph).
# ---------------------------------------------------------------------------
BRANCH_TIP=""
AHEAD=""
if git -C "$DEST" fetch -q --depth 200 origin "+refs/heads/$NS_LIBTORRENT_BRANCH:refs/remotes/origin/$NS_LIBTORRENT_BRANCH" 2>/dev/null; then
    BRANCH_TIP="$(git -C "$DEST" rev-parse "refs/remotes/origin/$NS_LIBTORRENT_BRANCH" 2>/dev/null || true)"
    if [[ -n "$BRANCH_TIP" ]]; then
        if [[ "$BRANCH_TIP" == "$EXPECTED" ]]; then
            AHEAD=0
        else
            AHEAD="$(git -C "$DEST" rev-list --count "$EXPECTED..$BRANCH_TIP" 2>/dev/null || true)"
            if [[ -n "$AHEAD" && "$AHEAD" != "0" ]]; then
                note "WARNING: pin is $AHEAD commit(s) behind $NS_LIBTORRENT_BRANCH ($BRANCH_TIP);"
                note "WARNING: the build still uses $EXPECTED, by design"
            fi
        fi
    fi
fi

TRY_SIGNAL="$(git -C "$DEST" rev-parse HEAD:deps/try_signal 2>/dev/null || true)"

EMIT=(
    "libtorrent_commit=$EXPECTED"
    "libtorrent_repository=$NS_LIBTORRENT_REPOSITORY"
    "libtorrent_branch=$NS_LIBTORRENT_BRANCH"
    "libtorrent_branch_tip=$BRANCH_TIP"
    "libtorrent_branch_ahead_by=$AHEAD"
    "libtorrent_version=$LT_VERSION"
    "libtorrent_version_num=$LT_NUM"
    "libtorrent_version_revision=${LT_REV#0x}"
    "try_signal_commit=$TRY_SIGNAL"
    "fork_pending_patches_count=${#PATCH_FILES[@]}"
)

# Machine-readable sidecar, so later steps do not have to re-parse log output.
# The patch list is passed out of band: it is a JSON array, and the EMIT lines
# are a flat KEY=VALUE stream.
FORK_PATCHES_JSON="$FORK_PATCHES_JSON" python3 - "$DEST/.pin.json" "${EMIT[@]}" <<'PY'
import json, os, sys

path, pairs = sys.argv[1], sys.argv[2:]
out = {}
for p in pairs:
    k, _, v = p.partition("=")
    out[k] = v or None
# Integer fields stay integers; a value we could not determine stays null.
for k in ("libtorrent_version_num", "libtorrent_branch_ahead_by",
          "fork_pending_patches_count"):
    if out.get(k) is not None:
        try:
            out[k] = int(out[k])
        except ValueError:
            out[k] = None
# Always present, empty when nothing was applied.
out["fork_pending_patches"] = json.loads(os.environ.get("FORK_PATCHES_JSON") or "[]")
with open(path, "w", encoding="utf-8", newline="\n") as fh:
    json.dump(out, fh, indent=2, sort_keys=True)
    fh.write("\n")
PY

for line in "${EMIT[@]}"; do
    printf '%s\n' "$line"
    if [[ -n "${GITHUB_ENV:-}" ]]; then
        # Uppercase keys for the workflow environment.
        key="${line%%=*}"
        upper="$(printf '%s' "$key" | tr 'a-z' 'A-Z')"
        printf '%s=%s\n' "$upper" "${line#*=}" >> "$GITHUB_ENV"
    fi
done

# The patch list is JSON, so it cannot ride the KEY=VALUE stream above; export it
# as a single-line JSON document instead. Still always present.
if [[ -n "${GITHUB_ENV:-}" ]]; then
    printf 'FORK_PENDING_PATCHES_JSON=%s\n' "$FORK_PATCHES_JSON" >> "$GITHUB_ENV"
fi

note "ok: $DEST is at $EXPECTED (libtorrent $LT_VERSION, ${#PATCH_FILES[@]} fork-pending patch(es))"
