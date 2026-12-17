//! Links the Nodestone SDK C ABI and stages its runtime libraries next to the
//! binary.
//!
//! * Windows: stages every `.dll` the bundle ships in `bin/` into the target
//!   profile dir and its `deps` dir so `cargo run`/`cargo test` work without a
//!   manual PATH edit.
//! * Linux: links `libnodestone.so` from the bundle's `lib/` dir and stages the
//!   bundle's `.so` closure into the target profile dir and its `deps` dir; at
//!   release time the closure also sits beside the executable (rpath `$ORIGIN`,
//!   set on the CLI binary) or is reachable via `LD_LIBRARY_PATH=<bundle>/lib`.
//!   No Windows DLLs are touched.
//! * macOS: links `libnodestone.dylib` from the bundle's `lib/` dir and stages
//!   the `.dylib` closure (symlinks preserved) into the target profile dir and
//!   its `deps` dir.
//!
//! The runtime set is *whatever the bundle contains* — see `stage_runtime_libs`.
//! No library names are enumerated here: the SDK's dependency closure changes
//! with its internals (e.g. dropping libcurl for Boost.Beast), and a client that
//! pins yesterday's closure silently ships a broken package tomorrow.
//!
//! Resolution order for the SDK directory (`NODESTONE_SDK_DIR` wins):
//!   1. `$NODESTONE_SDK_DIR`            — explicit override
//!   2. in-repo SDK                     — when this crate lives at
//!      `<sdk>/bindings/rust/nodestone-sys`, `<sdk>` or its CMake build tree
//!      (`<sdk>/build`, `build/Release`, `build/Debug`) when the checkout carries
//!      the public header and a built artifact
//!   3. `<repo>/sdk`                    — vendored/prebuilt SDK dropped into the repo
//!   4. `<repo>/../NodeStoneSDK`        — sibling checkout next to this repo
//!   5. `<repo>/../NodeStoneSDK/build`  — sibling checkout's build tree
//!
//! From the SDK dir we look for the import library under `build/`, `lib/`, or the
//! dir itself. On Windows the runtime is `nodestone.dll` plus its dependency DLL
//! closure (libtorrent, libstdc++, openssl, ...). `cargo:rustc-link-search` feeds
//! the link step, and the DLLs are staged into `target/<profile>` (which Cargo
//! puts on the runtime search path) and `target/<profile>/deps` (the older
//! layout) so `cargo run`/`cargo test` can load them without a manual PATH edit.
//!
//! `ca-bundle.crt` is no longer part of the contract: the SDK verifies TLS
//! against the system trust store by default and only uses a bundle when one is
//! present, so a bundle that is absent is staged as "nothing to copy", never as
//! an error.
//!
//! Nothing here panics on a missing optional piece: a clear `cargo:warning` tells
//! the user what to set, and the link ultimately fails with the SDK recipe.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=NODESTONE_SDK_DIR");
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.clone());

    let sdk_dir = locate_sdk(&manifest_dir, &repo_root);

    let Some(sdk_dir) = sdk_dir else {
        println!(
            "cargo:warning=Nodestone SDK not found. Set NODESTONE_SDK_DIR to a NodeStoneSDK \
             checkout (with a built nodestone.dll/libnodestone), or drop a prebuilt SDK into \
             <repo>/sdk. See bindings/rust/README.md."
        );
        // Still allow `cargo metadata`/`cargo check` of downstream crates that do
        // not touch the FFI by pointing at a nonexistent dir; the link step will
        // produce the actionable error.
        return;
    };
    println!("cargo:warning=Using Nodestone SDK at {}", sdk_dir.display());

    // Where the import library lives.
    let import_dirs = candidate_import_dirs(&sdk_dir);
    for dir in &import_dirs {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if target_os == "windows" {
        // Windows: stage runtime DLLs so tests/examples can load them. The import
        // library is usually `lib/`; `bin/` must be on the search path too because
        // MSYS2 gcc accepts the DLL itself in place of a `.dll.a`.
        for dir in candidate_runtime_dirs(&sdk_dir, &repo_root) {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
        stage_runtime_libs(
            &sdk_dir,
            &sdk_runtime_candidates(&sdk_dir),
            LibraryKind::Windows,
        );

        // The gnu toolchain supplies the C runtime; these are the Win32 system
        // libs the C ABI actually references.
        println!("cargo:rustc-link-lib=dylib=ws2_32");
        println!("cargo:rustc-link-lib=dylib=wsock32");
        println!("cargo:rustc-link-lib=dylib=crypt32");
    } else if target_os == "macos" {
        // macOS: same as Unix, but the runtime closure is `.dylib` (usually
        // `libfoo.4.dylib`, with `libfoo.dylib -> libfoo.4.dylib` symlinks).
        let lib_dir = sdk_dir.join("lib");
        if lib_dir.is_dir() {
            println!("cargo:rustc-link-search=native={}", lib_dir.display());
        }
        if !has_macos_dylib(&sdk_dir) {
            println!(
                "cargo:warning=libnodestone.dylib not found under {} — set NODESTONE_SDK_DIR to a \
                 macOS native bundle (with include/ and lib/libnodestone.dylib).",
                sdk_dir.display()
            );
        }
        let lib_candidates = sdk_runtime_candidates(&sdk_dir);
        stage_runtime_libs(&sdk_dir, &lib_candidates, LibraryKind::MacOs);
        println!("cargo:rerun-if-env-changed=DYLD_LIBRARY_PATH");
    } else {
        // Linux / other Unix: link `libnodestone.so` from the bundle's `lib/` dir.
        // `candidate_import_dirs` above already adds `lib/`, but make the intent
        // explicit and warn early if the shared library is missing.
        let lib_dir = sdk_dir.join("lib");
        if lib_dir.is_dir() {
            println!("cargo:rustc-link-search=native={}", lib_dir.display());
        }
        let has_so = lib_dir.join("libnodestone.so").is_file()
            || lib_dir.join("libnodestone.so.0").is_file()
            || sdk_dir.join("libnodestone.so").is_file();
        if !has_so {
            println!(
                "cargo:warning=libnodestone.so not found under {} — set NODESTONE_SDK_DIR to a \
                 Linux native bundle (with include/ and lib/libnodestone.so).",
                sdk_dir.display()
            );
        }
        // Stage the bundle's `.so` closure into target/<profile> and its deps
        // dir so `cargo test`/`cargo run` can load it. The shipped layout still
        // resolves the closure next to the executable (rpath `$ORIGIN`) or via
        // LD_LIBRARY_PATH=<bundle>/lib.
        let lib_candidates = sdk_runtime_candidates(&sdk_dir);
        stage_runtime_libs(&sdk_dir, &lib_candidates, LibraryKind::Unix);
        println!("cargo:rerun-if-env-changed=LD_LIBRARY_PATH");
    }
}

fn locate_sdk(manifest_dir: &Path, repo_root: &Path) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("NODESTONE_SDK_DIR") {
        let p = PathBuf::from(explicit);
        if p.is_dir() {
            return Some(p);
        }
        println!(
            "cargo:warning=NODESTONE_SDK_DIR={} is not a directory; ignoring it.",
            p.display()
        );
    }
    if let Some(in_repo) = find_in_repo_sdk(manifest_dir) {
        return Some(in_repo);
    }
    let candidates = [
        repo_root.join("sdk"),
        repo_root
            .parent()
            .map(|p| p.join("NodeStoneSDK"))
            .unwrap_or_default(),
        repo_root
            .parent()
            .map(|p| p.join("NodeStoneSDK").join("build"))
            .unwrap_or_default(),
    ];
    for c in candidates {
        if !c.as_os_str().is_empty() && c.is_dir() {
            // A usable SDK dir must contain the public header and *some* nodestone
            // artifact (import lib / dll).
            if c.join("include")
                .join("nodestone")
                .join("c_api.h")
                .is_file()
                || has_nodestone_artifact(&c)
            {
                return Some(c);
            }
        }
    }
    None
}

/// Locate the SDK checkout this crate belongs to (if any).
///
/// The crate lives at `<sdk>/bindings/rust/nodestone-sys`, so walk the ancestors
/// of `manifest_dir` until one carries `include/nodestone/c_api.h`. From that
/// checkout, prefer a CMake build tree that already has a built artifact, then
/// the checkout itself (a release-style bundle with `bin/` and `lib/`).
fn find_in_repo_sdk(manifest_dir: &Path) -> Option<PathBuf> {
    for ancestor in manifest_dir.ancestors().skip(1) {
        if !ancestor
            .join("include")
            .join("nodestone")
            .join("c_api.h")
            .is_file()
        {
            continue;
        }
        for rel in ["build", "build/Release", "build/Debug"] {
            let candidate = ancestor.join(rel);
            if has_nodestone_artifact(&candidate) {
                return Some(candidate);
            }
        }
        if has_nodestone_artifact(ancestor) {
            return Some(ancestor.to_path_buf());
        }
        // The SDK checkout exists but has not been built yet. Return it so the
        // warning names the directory the user needs to build.
        return Some(ancestor.to_path_buf());
    }
    None
}

/// Subdirectories (relative to an SDK directory) that may hold the import
/// library and runtime libraries, across release bundles and CMake build trees
/// (including multi-config generators).
const LIBRARY_SUBDIRS: &[&str] = &[
    "",
    "bin",
    "lib",
    "lib64",
    "build",
    "Release",
    "Debug",
    "build/Release",
    "build/Debug",
];

/// True when `name` is the Nodestone shared/import library or one of its
/// versioned Unix names (`libnodestone.so.0`, `libnodestone.4.dylib`, ...).
fn is_nodestone_library(name: &str) -> bool {
    if name == "nodestone.dll" || name == "libnodestone.dll.a" {
        return true;
    }
    ["libnodestone.so", "libnodestone.dylib"]
        .iter()
        .any(|stem| {
            name == *stem
                || name
                    .strip_prefix(stem)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
}

fn has_nodestone_artifact(dir: &Path) -> bool {
    LIBRARY_SUBDIRS.iter().any(|rel| {
        let d = dir.join(rel);
        std::fs::read_dir(&d)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    let name = entry.file_name();
                    name.to_str()
                        .is_some_and(|n| is_nodestone_library(n) && d.join(&name).is_file())
                })
            })
            .unwrap_or(false)
    })
}

fn candidate_import_dirs(sdk_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for rel in ["", "build", "lib", "lib64", "bin", "Release", "Debug"] {
        let d = if rel.is_empty() {
            sdk_dir.to_path_buf()
        } else {
            sdk_dir.join(rel)
        };
        if d.is_dir() {
            out.push(d);
        }
    }
    out
}

/// Directories that may carry `nodestone.dll` and its dependency DLL closure.
///
/// Only used for `cargo:rustc-link-search` on Windows; staging no longer reads
/// from these (see `stage_runtime_libs`), so this list can stay generous without
/// turning into a package contract.
fn candidate_runtime_dirs(sdk_dir: &Path, repo_root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_dir() && !out.contains(&p) {
            out.push(p);
        }
    };
    push(sdk_dir.to_path_buf());
    push(sdk_dir.join("build"));
    push(sdk_dir.join("bin"));
    // Optional user-provided dependency bundle.
    push(repo_root.join("runtime-deps"));
    push(repo_root.join("sdk").join("runtime-deps"));
    // Well-known developer locations for the patched libtorrent + msys2 ucrt DLLs.
    if let Ok(lt) = std::env::var("NODESTONE_LIBTORRENT_DIR") {
        push(PathBuf::from(lt));
    }
    push(PathBuf::from("C:/build/lt-ucrt"));
    push(PathBuf::from("C:/msys64/ucrt64/bin"));
    out
}

/// Directories *inside* the SDK to stage runtime libraries from, in preference
/// order: a prebuilt bundle's `bin/` then `lib/`, then an SDK build tree.
///
/// Deliberately limited to the SDK directory. The broader link-search list in
/// `candidate_runtime_dirs` includes ambient developer locations (MSYS2, a local
/// libtorrent build); staging from those would silently substitute a different
/// DLL set for the one the bundle actually ships, which is exactly the mistake
/// this code exists to prevent.
fn sdk_runtime_candidates(sdk_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    // `bin/` and `lib/` first (release bundle), then build trees; the directory
    // itself is tried last.
    for rel in LIBRARY_SUBDIRS
        .iter()
        .copied()
        .filter(|rel| !rel.is_empty())
    {
        let dir = sdk_dir.join(rel);
        if dir.is_dir() && !out.contains(&dir) {
            out.push(dir);
        }
    }
    if sdk_dir.is_dir() && !out.contains(&sdk_dir.to_path_buf()) {
        out.push(sdk_dir.to_path_buf());
    }
    out
}

/// True when a macOS dylib (versioned or not) for `libnodestone` is present.
fn has_macos_dylib(sdk_dir: &Path) -> bool {
    sdk_runtime_candidates(sdk_dir).iter().any(|dir| {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    let name = entry.file_name();
                    name.to_str().is_some_and(|n| {
                        n.ends_with(".dylib")
                            && n.starts_with("libnodestone.")
                            && dir.join(&name).is_file()
                    })
                })
            })
            .unwrap_or(false)
    })
}

/// Which runtime library flavour a bundle directory carries.
#[derive(Clone, Copy)]
enum LibraryKind {
    /// Windows: every `.dll` in the bundle's `bin/`.
    Windows,
    /// Unix: every `.so` / `.so.<version>` in the bundle's `lib/`, symlinks included.
    Unix,
    /// macOS: every `.dylib` / `<version>.dylib` in the bundle's `lib/`, symlinks included.
    MacOs,
}

impl LibraryKind {
    fn matches(self, name: &str) -> bool {
        match self {
            // `.dll` bundles never ship symlinks; Windows lookup is case-insensitive.
            LibraryKind::Windows => name.to_ascii_lowercase().ends_with(".dll"),
            // `.so` symlinks matter: a bundle ships `libfoo.so.4 -> libfoo.so.4.7.0`
            // because that is the name recorded in DT_NEEDED.
            LibraryKind::Unix => name.contains(".so"),
            // macOS names versioned libraries `libfoo.4.dylib`; the
            // `libfoo.dylib -> libfoo.4.dylib` symlink is the install name.
            LibraryKind::MacOs => name.to_ascii_lowercase().ends_with(".dylib"),
        }
    }

    fn describe(self) -> &'static str {
        match self {
            LibraryKind::Windows => "Windows DLL",
            LibraryKind::Unix => "Linux .so",
            LibraryKind::MacOs => "macOS .dylib",
        }
    }
}

/// Copy the bundle's runtime libraries into `target/<profile>` and
/// `target/<profile>/deps` so `cargo run` / `cargo test` load the bundle's
/// copies instead of whatever the ambient PATH / LD_LIBRARY_PATH happens to
/// resolve.
///
/// The set is defined by *what the bundle contains*, never by a name list. The
/// SDK's dependency closure changes with its internals — 0.2.0 drops libcurl and
/// with it libzstd/libssh2/libpsl/libidn2/libunistring/libiconv/libintl/
/// libnghttp2/libnghttp3/libngtcp2/libbrotli/zlib1 — so an enumerated list would
/// keep staging a closure the SDK no longer ships and silently miss the new one.
///
/// `candidates` are tried in order and the first directory that holds any
/// matching library wins, so a prebuilt bundle (`bin/`, `lib/`) and an SDK build
/// tree (`build/`, the dir itself) both work without naming anything.
fn stage_runtime_libs(sdk_dir: &Path, candidates: &[PathBuf], kind: LibraryKind) {
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    // OUT_DIR = target/<profile>/build/<pkg>-<hash>/out. Walk up to `build` and
    // take its parent rather than counting ancestors: counting is what put the
    // staged files in build/deps in the first place.
    let Some(profile_dir) = PathBuf::from(&out_dir)
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
    else {
        return;
    };
    let target_deps = profile_dir.join("deps");
    let _ = std::fs::create_dir_all(&target_deps);
    // Current Cargo runs test executables from target/<profile>/build/<pkg>/<hash>/out
    // and puts target/<profile> on the runtime search path; older toolchains put
    // deps/ on it. Stage into both: a non-incremental build (as in CI) imports the
    // native library from every test executable and fails to start at all when the
    // only copy lives in deps/.
    let dest_dirs = [profile_dir.clone(), target_deps.clone()];

    let (lib_dir, names) = match pick_runtime_dir(candidates, kind) {
        Some(found) => found,
        // No candidate carries a single runtime library. That means
        // NODESTONE_SDK_DIR points at something that is not a native bundle (a
        // source checkout without a build, a typo, a bundle for the other
        // platform). Fail the build: returning quietly would defer the failure to
        // an unhelpful "library not found" at run time and the log would read
        // like a success.
        None => panic!(
            "no runtime libraries ({}) found in any of [{}] for NODESTONE_SDK_DIR={}: it is not a \
             native bundle. Point it at a prebuilt bundle (bin/ on Windows, lib/ on Linux) or at an \
             SDK build tree.",
            kind.describe(),
            candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            sdk_dir.display()
        ),
    };

    let mut staged = 0usize;
    let mut refreshed = 0usize;
    for name in &names {
        let src = lib_dir.join(name);
        // `symlink_metadata` rather than `metadata`: a bundle `.so` is usually a
        // symlink to its versioned file, and `fs::copy` would follow it and
        // flatten the link the loader needs by name.
        let Ok(meta) = std::fs::symlink_metadata(&src) else {
            continue;
        };
        let mut did_copy = false;
        let mut did_refresh = false;
        for dest_dir in &dest_dirs {
            let dest = dest_dir.join(name);
            if dest.exists() && same_contents(&src, &dest) {
                continue;
            }
            let replace = dest.exists();
            // An existing copy is kept only when it is demonstrably the same file.
            // "Already exists, skip" is what let a 0.2.x `nodestone.dll` sit in
            // `deps/` across a pin change while the headers moved to 0.3.0 -- the
            // one combination the layout guards exist to prevent, and one that
            // corrupts memory rather than failing to link.
            let copied = if meta.file_type().is_symlink() {
                copy_symlink(&src, &dest).is_ok()
            } else if meta.is_file() {
                std::fs::copy(&src, &dest).is_ok()
            } else {
                false
            };
            if copied {
                if replace {
                    did_refresh = true;
                } else {
                    did_copy = true;
                }
            }
        }
        if did_refresh {
            refreshed += 1;
        }
        if did_copy {
            staged += 1;
        }
    }

    if refreshed > 0 {
        println!(
            "cargo:warning=refreshed {} of {} {} file(s) from {} into {} (and deps/; the copy there was stale)",
            refreshed,
            names.len(),
            kind.describe(),
            lib_dir.display(),
            profile_dir.display()
        );
    }

    println!(
        "cargo:warning=staged {} of {} {} file(s) from {} into {} (and deps/)",
        staged,
        names.len(),
        kind.describe(),
        lib_dir.display(),
        profile_dir.display()
    );

    // The CA bundle is optional by design: 0.2.0 verifies TLS against the system
    // trust store and only consults a bundle when one is present. Stage it when
    // the bundle carries one, copy nothing and report nothing when it does not.
    for ca in [lib_dir.join("ca-bundle.crt"), sdk_dir.join("ca-bundle.crt")] {
        if !ca.is_file() {
            continue;
        }
        let mut copied = false;
        for dest_dir in &dest_dirs {
            let dest = dest_dir.join("ca-bundle.crt");
            if !dest.is_file() && std::fs::copy(&ca, &dest).is_ok() {
                copied = true;
            }
        }
        if copied {
            println!("cargo:warning=staged ca-bundle.crt from {}", ca.display());
        }
        break;
    }
}

/// First candidate directory that actually contains runtime libraries, with the
/// sorted names to stage from it.
fn pick_runtime_dir(candidates: &[PathBuf], kind: LibraryKind) -> Option<(PathBuf, Vec<String>)> {
    for dir in candidates {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|n| kind.matches(n) && dir.join(n).is_file())
            .collect();
        if names.is_empty() {
            continue;
        }
        names.sort();
        return Some((dir.clone(), names));
    }
    None
}

/// True when `a` and `b` have the same length and the same bytes.
///
/// Compared by length first so the common "same library, already staged" case
/// costs one `stat` per file instead of reading two copies of a multi-megabyte
/// DLL. A size mismatch is proof enough that the copy is stale.
fn same_contents(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if meta_a.len() != meta_b.len() {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(bytes_a), Ok(bytes_b)) => bytes_a == bytes_b,
        _ => false,
    }
}

/// Reproduce a symlink at `dest` pointing where `src` points.
#[cfg(unix)]
fn copy_symlink(src: &Path, dest: &Path) -> std::io::Result<()> {
    // `symlink` refuses an existing destination, and a stale link is exactly the
    // case this replacement path exists for.
    let _ = std::fs::remove_file(dest);
    std::os::unix::fs::symlink(std::fs::read_link(src)?, dest)
}

/// Windows bundles ship no symlinks; copy the bytes so the name still resolves.
#[cfg(not(unix))]
fn copy_symlink(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::copy(src, dest).map(|_| ())
}
