#!/usr/bin/env bash
# Run the offline nodestone-core performance baseline and print or save its
# JSON report.
#
# Usage:
#   scripts/benchmark.sh [-o|--output FILE] [-- <benchmark args>]
#
# The benchmark is an example (`crates/nodestone-core/examples/benchmark.rs`)
# and is never compiled or executed by `cargo test`. Every network path inside
# it stays on 127.0.0.1. The report goes to stdout (the terminal) by default;
# `-o FILE` writes it to a file instead, so nothing is added to the repository
# unless the caller asks for it.

set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/benchmark.sh [-o|--output FILE] [-- <benchmark args>]

Runs: cargo run --release --offline -p nodestone-core --example benchmark

Options:
  -o, --output FILE   Write the JSON report to FILE (stdout is left untouched).
  -h, --help          Show this help.

Benchmark arguments (after --):
  --http-iterations N      Loopback HTTP direct-download samples (default 3)
  --loopback-iterations N  Loopback libtorrent seed/download samples (default 3)
  --download-mib N         Size of the generated direct-download file (default 8)

Environment:
  CARGO, RUSTC              Override the Cargo/Rust compiler binaries.
  NODESTONE_TOOLCHAIN_ROOT  Explicit toolchain root for the engine build script
                            (the directory containing libtorrent-856-install/,
                            libtorrent-856/, boost/ and openssl-*).
  NODESTONE_LIBTORRENT_PREFIX
                            Explicit libtorrent prefix (include/ + lib/ or lib64/)
                            when not using the bundled toolchain layout.
  NODESTONE_TOOLCHAIN_SEARCH_DIR
                            Optional extra directory to probe for a `_toolchain`
                            folder before the built-in candidates.
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Cargo hands environment values to the Rust build script as native paths.
# Under MSYS/Git Bash a POSIX path such as /c/Users/... is not understood by
# native Windows programs, so convert candidates before exporting them.
native_path() {
    local path="$1"
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -m -- "${path}"
    elif [[ "${path}" =~ ^/[a-zA-Z]/ ]]; then
        local drive="${path:1:1}"
        drive="$(printf '%s' "${drive}" | tr '[:lower:]' '[:upper:]')"
        printf '%s:/%s\n' "${drive}" "${path:3}"
    else
        printf '%s\n' "${path}"
    fi
}

output=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        -o|--output)
            if [[ $# -lt 2 ]]; then
                echo "benchmark.sh: $1 requires a file argument" >&2
                exit 2
            fi
            output="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        --)
            shift
            break
            ;;
        *)
            echo "benchmark.sh: unexpected argument: $1 (pass benchmark arguments after --)" >&2
            usage >&2
            exit 2
            ;;
    esac
done

CARGO_BIN="${CARGO:-cargo}"
if ! command -v "${CARGO_BIN}" >/dev/null 2>&1 && [[ ! -x "${CARGO_BIN}" ]]; then
    echo "benchmark.sh: cargo not found (set CARGO or install a Rust toolchain)" >&2
    exit 1
fi
# Windows/MSYS developer machines keep a bundled libtorrent toolchain in a
# `_toolchain` directory. The engine build script already has its own default;
# this probe only helps portable checkouts and linked worktrees without
# hard-coding an absolute machine path. An explicit environment setting always
# wins, and directories that do not exist are never exported.
if [[ -z "${NODESTONE_TOOLCHAIN_ROOT:-}" && -z "${NODESTONE_LIBTORRENT_PREFIX:-}" ]]; then
    toolchain_candidates=()
    if [[ -n "${NODESTONE_TOOLCHAIN_SEARCH_DIR:-}" ]]; then
        toolchain_candidates+=("${NODESTONE_TOOLCHAIN_SEARCH_DIR}/_toolchain")
    fi
    toolchain_candidates+=("${REPO_ROOT}/_toolchain" "${REPO_ROOT}/../_toolchain")

    # For a git linked worktree, the toolchain usually sits next to the main
    # checkout's `.git` directory rather than inside the worktree.
    if command -v git >/dev/null 2>&1; then
        common_git_dir="$(git -C "${REPO_ROOT}" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)"
        if [[ -n "${common_git_dir}" ]]; then
            main_checkout="$(cd "$(dirname -- "${common_git_dir}")" 2>/dev/null && pwd || true)"
            if [[ -n "${main_checkout}" ]]; then
                toolchain_candidates+=("${main_checkout}/_toolchain")
                toolchain_candidates+=("${main_checkout}/../_toolchain")
            fi
        fi
    fi

    for candidate in "${toolchain_candidates[@]}"; do
        if [[ -d "${candidate}/libtorrent-856-install" ]]; then
            canonical_candidate="$(cd "${candidate}" 2>/dev/null && pwd || true)"
            if [[ -z "${canonical_candidate}" ]]; then
                canonical_candidate="${candidate}"
            fi
            NODESTONE_TOOLCHAIN_ROOT="$(native_path "${canonical_candidate}")"
            export NODESTONE_TOOLCHAIN_ROOT
            break
        fi
    done
fi

cargo_args=(
    run --release --offline
    --manifest-path "${REPO_ROOT}/Cargo.toml"
    -p nodestone-core --example benchmark --
)
if [[ -n "${output}" ]]; then
    mkdir -p "$(dirname -- "${output}")"
    # Keep stderr attached to the terminal so Cargo diagnostics stay visible,
    # and only write the JSON report to the requested path.
    "${CARGO_BIN}" "${cargo_args[@]}" "$@" > "${output}"
    echo "benchmark.sh: wrote JSON report to ${output}" >&2
else
    exec "${CARGO_BIN}" "${cargo_args[@]}" "$@"
fi
