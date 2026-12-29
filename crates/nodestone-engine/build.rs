//! Build script for `nodestone-engine`.
//!
//! Compiles the callback-free native shim (`native/engine/nse_engine.cpp`) with
//! `cc` against a prebuilt libtorrent 2.x / Boost / OpenSSL toolchain and links
//! the import libraries dynamically. On Windows GNU targets it also stages the
//! runtime DLLs (libtorrent, OpenSSL, the MinGW runtime) into
//! `<target>/<profile>` and `<target>/<profile>/deps`, which is where cargo
//! puts this crate's test binaries and the workspace test binaries.
//!
//! When libtorrent was built against a static OpenSSL (for example the minimal
//! Windows x64 prefix produced by `scripts/build-openssl-minimal.sh`), set
//! `NODESTONE_OPENSSL_STATIC=1`. The shim still compiles against the OpenSSL
//! headers, but the SDK no longer links the `ssl`/`crypto` import libraries or
//! stages their DLLs; OpenSSL is already inside libtorrent.
//!
//! Toolchain discovery: `NODESTONE_LIBTORRENT_PREFIX` is the canonical way to
//! point at an installed NodeStone libtorrent-ns prefix. Windows GNU developers
//! may instead set `NODESTONE_TOOLCHAIN_ROOT`, or rely on a `_toolchain`
//! directory beside the checkout, containing `libtorrent-856-install`,
//! `libtorrent-856` (for deps headers), `boost/ucrt64` and
//! `openssl-3.6.2/ucrt64`. Published source packages do not bundle libtorrent.
//!
//! Compiler: the `CXX` environment variable when set, otherwise `g++` from
//! `PATH` (what `cc` itself uses for windows-gnu). The MinGW runtime DLLs are
//! taken from the directory of the compiler that was actually used, so they
//! always match the test binary built with it.
//!
//! Supported targets:
//!   * `*-windows-gnu`: uses `NODESTONE_LIBTORRENT_PREFIX` or the developer
//!     toolchain layout above (still overridable with the prefix variables
//!     below).
//!   * `*-windows-gnullvm` (e.g. `aarch64-pc-windows-gnullvm`): requires
//!     explicit `NODESTONE_LIBTORRENT_PREFIX`, `NODESTONE_BOOST_PREFIX` and
//!     `NODESTONE_OPENSSL_PREFIX`; the C++ shim is compiled with clang and the
//!     clang runtime DLLs are staged instead of the MinGW g++ runtime.
//!   * Linux (`*-linux-*`) and macOS (`*-apple-darwin`): set
//!     `NODESTONE_LIBTORRENT_PREFIX` to an installed libtorrent 2.x prefix
//!     (headers in `include/`, shared library in `lib/` or `lib64/`).
//!     `NODESTONE_BOOST_PREFIX` and `NODESTONE_OPENSSL_PREFIX` are optional
//!     and only needed when those headers/libraries are not in the compiler's
//!     default search paths.
//!
//! Explicit prefix overrides (all targets):
//!   * `NODESTONE_LIBTORRENT_PREFIX` — libtorrent include + library prefix.
//!   * `NODESTONE_BOOST_PREFIX` — Boost include prefix.
//!   * `NODESTONE_OPENSSL_PREFIX` — OpenSSL include + library prefix.
//!   * `NODESTONE_OPENSSL_STATIC` — `1`/`true` when libtorrent statically
//!     links OpenSSL (currently used by the Windows x64 release build).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Static library name produced by `cc`.
const SHIM_LIB_NAME: &str = "nodestone_engine_nse";

/// Compile definitions shared by the shim and the layout probe. They must
/// match the prebuilt libtorrent toolchain; trim macros are added separately.
const BASE_DEFINES: &[(&str, Option<&str>)] = &[
    ("TORRENT_ABI_VERSION", Some("2")),
    ("TORRENT_USE_OPENSSL", None),
    ("TORRENT_SSL_PEERS", None),
    ("TORRENT_USE_LIBCRYPTO", None),
    ("TORRENT_USE_RTC", Some("0")),
    ("BOOST_ASIO_NO_DEPRECATED", None),
    ("BOOST_EXCEPTION_DISABLE", None),
    ("BOOST_ASIO_HAS_PTHREADS", Some("1")),
    ("OPENSSL_NO_SSL2", None),
    ("OPENSSL_NO_SSL3", None),
    ("OPENSSL_NO_TLS1", None),
    ("OPENSSL_NO_TLS1_1", None),
    ("OPENSSL_NO_DTLS1", None),
];

fn main() {
    println!("cargo:rerun-if-env-changed=NODESTONE_TOOLCHAIN_ROOT");
    println!("cargo:rerun-if-env-changed=NODESTONE_LIBTORRENT_PREFIX");
    println!("cargo:rerun-if-env-changed=NODESTONE_BOOST_PREFIX");
    println!("cargo:rerun-if-env-changed=NODESTONE_OPENSSL_PREFIX");
    println!("cargo:rerun-if-env-changed=NODESTONE_OPENSSL_STATIC");
    println!("cargo:rerun-if-env-changed=NODESTONE_TRIM_LEVEL");
    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-env-changed=PATH");

    let target = env::var("TARGET").expect("TARGET is set by cargo");
    let is_windows_gnu = target.ends_with("-windows-gnu");
    let is_windows_gnullvm = target.ends_with("-windows-gnullvm");
    let is_windows = is_windows_gnu || is_windows_gnullvm;
    let is_unix = target.contains("-linux-") || target.ends_with("-apple-darwin");
    if !is_windows && !is_unix {
        panic!(
            "nodestone-engine: unsupported target `{target}`; supported targets are \
             *-windows-gnu, *-windows-gnullvm, *-linux-* and *-apple-darwin"
        );
    }
    let trim_level = trim_level();
    let openssl_static = env_flag("NODESTONE_OPENSSL_STATIC");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let native_dir = manifest_dir.join("native").join("engine");

    let env_prefix = |name: &str| {
        env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
    };
    let toolchain = find_toolchain(&manifest_dir);
    let default_lt = toolchain
        .as_ref()
        .map(|root| root.join("libtorrent-856-install"));
    let default_lt_deps = toolchain
        .as_ref()
        .map(|root| root.join("libtorrent-856").join("deps"));
    let default_boost = toolchain
        .as_ref()
        .map(|root| root.join("boost").join("ucrt64"));
    let default_openssl = toolchain
        .as_ref()
        .map(|root| root.join("openssl-3.6.2").join("ucrt64"));

    let lt_prefix = env_prefix("NODESTONE_LIBTORRENT_PREFIX")
        .or_else(|| {
            if is_windows_gnu {
                default_lt.clone()
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            panic!(
                "nodestone-engine: set NODESTONE_LIBTORRENT_PREFIX to an installed \
                 NodeStone libtorrent-ns 2.x prefix on {target} (expected \
                 include/libtorrent/session.hpp and the shared library); crates.io \
                 source packages do not bundle libtorrent"
            )
        });
    let boost_prefix = env_prefix("NODESTONE_BOOST_PREFIX").or_else(|| {
        if is_windows_gnu {
            default_boost.clone()
        } else {
            None
        }
    });
    let openssl_prefix = env_prefix("NODESTONE_OPENSSL_PREFIX").or_else(|| {
        if is_windows_gnu {
            default_openssl.clone()
        } else {
            None
        }
    });
    let use_dev_layout = is_windows_gnu && default_lt.as_ref().is_some_and(|p| p == &lt_prefix);

    require(&native_dir.join("nse.h"), "shim header");
    require(&native_dir.join("nse_engine.cpp"), "shim source");
    require(
        &lt_prefix
            .join("include")
            .join("libtorrent")
            .join("session.hpp"),
        "libtorrent headers",
    );
    if let Some(boost_prefix) = &boost_prefix {
        require(
            &boost_prefix
                .join("include")
                .join("boost")
                .join("version.hpp"),
            "Boost headers",
        );
    }
    if let Some(openssl_prefix) = &openssl_prefix {
        require(
            &openssl_prefix
                .join("include")
                .join("openssl")
                .join("opensslv.h"),
            "OpenSSL headers",
        );
    }

    println!("cargo:rerun-if-changed={}", native_dir.display());

    // --- compile the shim -------------------------------------------------
    let cxx = env::var("CXX").ok().filter(|s| !s.trim().is_empty());
    check_trim_stamp(&lt_prefix, trim_level);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    write_layout_header(
        &out_dir,
        &native_dir,
        &lt_prefix,
        if use_dev_layout {
            default_lt_deps.as_deref()
        } else {
            None
        },
        boost_prefix.as_deref(),
        openssl_prefix.as_deref(),
        is_windows,
        trim_level,
        cxx.as_deref(),
    );
    let mut build = cc::Build::new();
    let trim_level_text = trim_level.to_string();
    build
        .cpp(true)
        .file(native_dir.join("nse_engine.cpp"))
        .std("c++17")
        .include(&native_dir)
        .include(&out_dir)
        .include(lt_prefix.join("include"))
        // Must match how the prebuilt libtorrent was configured.
        .define("TORRENT_ABI_VERSION", "2")
        .define("TORRENT_USE_OPENSSL", None)
        .define("TORRENT_SSL_PEERS", None)
        .define("TORRENT_USE_LIBCRYPTO", None)
        .define("TORRENT_USE_RTC", "0")
        .define("BOOST_ASIO_NO_DEPRECATED", None)
        .define("BOOST_EXCEPTION_DISABLE", None)
        .define("BOOST_ASIO_HAS_PTHREADS", "1")
        .define("OPENSSL_NO_SSL2", None)
        .define("OPENSSL_NO_SSL3", None)
        .define("OPENSSL_NO_TLS1", None)
        .define("OPENSSL_NO_TLS1_1", None)
        .define("OPENSSL_NO_DTLS1", None)
        .define("NSE_TRIM_LEVEL", trim_level_text.as_str())
        .warnings(false);
    for (name, value) in trim_defines(trim_level) {
        build.define(name, value);
    }
    if use_dev_layout {
        if let Some(deps) = &default_lt_deps {
            build.include(deps);
        }
    }
    if let Some(boost_prefix) = &boost_prefix {
        build.include(boost_prefix.join("include"));
    }
    if let Some(openssl_prefix) = &openssl_prefix {
        build.include(openssl_prefix.join("include"));
    }
    if is_windows {
        build.define("BOOST_ASIO_ENABLE_CANCELIO", None);
    } else {
        build.flag_if_supported("-fPIC");
    }
    if let Some(cxx) = &cxx {
        build.compiler(cxx.trim());
    }
    build.compile(SHIM_LIB_NAME);

    // --- link libtorrent dynamically --------------------------------------
    let mut link_dirs: Vec<PathBuf> = vec![lt_prefix.join("lib"), lt_prefix.join("lib64")];
    if let Some(openssl_prefix) = &openssl_prefix {
        link_dirs.push(openssl_prefix.join("lib"));
    }
    if let Some(boost_prefix) = &boost_prefix {
        link_dirs.push(boost_prefix.join("lib"));
    }
    if is_windows {
        if !openssl_static {
            for lib in ["ssl", "crypto"] {
                println!("cargo:rustc-link-lib=dylib={lib}");
            }
        }
        if !openssl_static {
            if let Some(openssl_prefix) = &openssl_prefix {
                // The DLLs live in `bin`, not `lib`; these search paths also put the
                // DLL directories on the test process's library search path.
                link_dirs.push(openssl_prefix.join("bin"));
            }
        }
        link_dirs.push(lt_prefix.join("bin"));
    }
    for dir in link_dirs.iter().filter(|dir| dir.is_dir()) {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    println!("cargo:rustc-link-lib=dylib=torrent-rasterbar");
    if is_windows {
        // Win32 import libraries the linked object files reference. (sqlite3 and z
        // are statically linked into libtorrent-rasterbar.dll and have no import
        // library in this toolchain layout.)
        for lib in [
            "ws2_32", "crypt32", "iphlpapi", "mswsock", "bcrypt", "ole32", "oleaut32", "advapi32",
            "winmm",
        ] {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    }

    if !is_windows {
        return;
    }

    // --- stage runtime DLLs beside the test binaries ----------------------
    // OUT_DIR = <target>/<profile>/build/<pkg>-<hash>/out
    let profile_dir = out_dir
        .ancestors()
        .nth(4)
        .unwrap_or_else(|| panic!("unexpected OUT_DIR layout: {}", out_dir.display()))
        .to_path_buf();
    let deps_dir = profile_dir.join("deps");
    println!("cargo:rustc-link-search=native={}", profile_dir.display());
    println!("cargo:rustc-link-search=native={}", deps_dir.display());
    fs::create_dir_all(&deps_dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", deps_dir.display()));

    let mut dlls: Vec<PathBuf> = Vec::new();
    // libtorrent itself.
    dlls.extend(dlls_matching(
        &lt_prefix.join("bin"),
        "libtorrent-rasterbar",
    ));
    if dlls.is_empty() {
        panic!(
            "nodestone-engine: no libtorrent-rasterbar*.dll under {}",
            lt_prefix.join("bin").display()
        );
    }
    // OpenSSL runtime. Distros differ in the ABI major in the DLL name
    // (MSYS2 UCRT64 currently ships OpenSSL 4 while local toolchains may be
    // OpenSSL 3), so discover whatever `libssl-*` / `libcrypto-*` the prefix
    // was built against instead of hardcoding the major. A static OpenSSL is
    // linked into libtorrent, so there is nothing to stage.
    if !openssl_static {
        let openssl_prefix =
            openssl_prefix.expect("windows targets with shared OpenSSL require an OpenSSL prefix");
        for prefix in ["libssl-", "libcrypto-"] {
            let found = dlls_matching(&openssl_prefix.join("bin"), prefix);
            if found.is_empty() {
                panic!(
                    "nodestone-engine: no {prefix}*.dll under {}",
                    openssl_prefix.join("bin").display()
                );
            }
            dlls.extend(found);
        }
    }
    // C++ runtime matching the compiler cc actually used: MinGW's g++ runtime
    // for *-windows-gnu, or clang's libc++/libunwind for *-windows-gnullvm.
    let compiler = cxx.clone().unwrap_or_else(|| {
        if is_windows_gnullvm {
            "clang++".to_string()
        } else {
            "g++".to_string()
        }
    });
    let compiler_path = resolve_program(compiler.trim()).unwrap_or_else(|| {
        panic!(
            "nodestone-engine: cannot locate compiler `{}` on PATH; set CXX to the full \
             path of the g++ that built the shim",
            compiler.trim()
        )
    });
    let compiler_dir = compiler_path
        .parent()
        .unwrap_or_else(|| {
            panic!(
                "compiler path has no directory: {}",
                compiler_path.display()
            )
        })
        .to_path_buf();
    if is_windows_gnullvm {
        let libcxx = dlls_matching(&compiler_dir, "libc++");
        if libcxx.is_empty() {
            panic!(
                "nodestone-engine: no libc++*.dll next to the compiler {}; set CXX to the \
                 clang++ whose bin directory holds the C++ runtime DLLs",
                compiler_path.display()
            );
        }
        dlls.extend(libcxx);
        dlls.extend(dlls_matching(&compiler_dir, "libunwind"));
    } else {
        let stdcpp = compiler_dir.join("libstdc++-6.dll");
        if !stdcpp.is_file() {
            panic!(
                "nodestone-engine: {} not found next to the compiler {}; set CXX to the \
                 MinGW g++ whose bin directory holds the runtime DLLs",
                stdcpp.display(),
                compiler_path.display()
            );
        }
        dlls.push(stdcpp);
    }
    // Put the compiler's `bin` directory on the test process's DLL search path.
    println!("cargo:rustc-link-search=native={}", compiler_dir.display());
    if !is_windows_gnullvm {
        for runtime in ["libgcc_s_seh-1.dll", "libwinpthread-1.dll"] {
            let candidate = compiler_dir.join(runtime);
            if candidate.is_file() {
                dlls.push(candidate);
            } else {
                println!(
                    "cargo:warning=nodestone-engine: {runtime} not found in {}; the test binary \
                     will need it on PATH",
                    compiler_dir.display()
                );
            }
        }
    }

    // Stage beside every executable directory this crate can produce:
    //  * `<target>/<profile>` and `<target>/<profile>/deps` (classic layout),
    //  * the build script's own OUT_DIR (unit-test executable),
    //  * sibling unit OUT_DIRs under `<target>/<profile>/build/<pkg>/<unit>/out`
    //    (newer cargo layouts put integration-test executables there).
    let mut destinations: Vec<PathBuf> =
        vec![profile_dir.clone(), deps_dir.clone(), out_dir.clone()];
    if let Some(pkg_build_dir) = out_dir.parent().and_then(|p| p.parent()) {
        if let Ok(entries) = fs::read_dir(pkg_build_dir) {
            for entry in entries.flatten() {
                let sibling_out = entry.path().join("out");
                if sibling_out.is_dir()
                    && sibling_out != out_dir
                    && !destinations.contains(&sibling_out)
                {
                    destinations.push(sibling_out);
                }
            }
        }
    }
    for dest in &destinations {
        for src in &dlls {
            copy_if_changed(src, dest);
        }
    }
}

fn env_flag(name: &str) -> bool {
    match env::var(name) {
        Err(_) => false,
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "false" | "no" | "off" => false,
            "1" | "true" | "yes" | "on" => true,
            other => panic!(
                "nodestone-engine: {name} must be 0 or 1 (got `{other}`); \
                 set it to 1 only when libtorrent was built with static OpenSSL"
            ),
        },
    }
}

/// Locate the Windows developer toolchain only when one actually exists.
///
/// Standard NodeStone checkouts keep `_toolchain` either in the repository
/// root or beside it (the `Client/NodeStoneSDK` layout). A crate unpacked from
/// crates.io has neither, so callers must pass the prefix variables instead.
fn find_toolchain(manifest_dir: &Path) -> Option<PathBuf> {
    if let Some(root) = env::var("NODESTONE_TOOLCHAIN_ROOT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
    {
        return Some(root);
    }
    let repo_root = manifest_dir.parent()?.parent()?;
    let candidates = [
        repo_root.join("_toolchain"),
        repo_root.parent()?.join("_toolchain"),
    ];
    candidates.into_iter().find(|root| root.is_dir())
}

fn trim_level() -> u32 {
    let raw = env::var("NODESTONE_TRIM_LEVEL").unwrap_or_default();
    match raw.trim() {
        "" | "0" => 0,
        "1" => 1,
        "2" => 2,
        other => panic!(
            "nodestone-engine: NODESTONE_TRIM_LEVEL must be 0, 1 or 2 (got `{other}`); \
             see scripts/libtorrent-trim.sh"
        ),
    }
}

/// Trim macros shared with scripts/libtorrent-trim.sh. Level 2 is the release
/// default; level 1 is the conservative subset.
fn trim_defines(level: u32) -> Vec<(&'static str, Option<&'static str>)> {
    let mut out = Vec::new();
    if level >= 1 {
        out.extend([
            ("TORRENT_DISABLE_STREAMING", None),
            ("TORRENT_DISABLE_SUPERSEEDING", None),
            ("TORRENT_DISABLE_SHARE_MODE", None),
        ]);
    }
    if level >= 2 {
        out.extend([
            ("TORRENT_DISABLE_LOGGING", None),
            ("TORRENT_DISABLE_MUTABLE_TORRENTS", None),
            ("TORRENT_USE_I2P", Some("0")),
            ("TORRENT_HAVE_MMAP", Some("0")),
            ("TORRENT_HAVE_MAP_VIEW_OF_FILE", Some("0")),
        ]);
    }
    out
}

fn check_trim_stamp(lt_prefix: &Path, level: u32) {
    let stamp = lt_prefix
        .join("share")
        .join("nodestone")
        .join("libtorrent-trim.txt");
    println!("cargo:rerun-if-changed={}", stamp.display());
    if !stamp.is_file() {
        if level > 0 {
            panic!(
                "nodestone-engine: NODESTONE_TRIM_LEVEL={level} but {} is missing; \
                 rebuild libtorrent with scripts/libtorrent-trim.sh (cmake-args + stamp) \
                 or use the same level as the installed prefix",
                stamp.display()
            );
        }
        return;
    }
    let text = fs::read_to_string(&stamp)
        .unwrap_or_else(|e| panic!("nodestone-engine: cannot read {}: {e}", stamp.display()));
    let stamped = text
        .lines()
        .find_map(|line| line.strip_prefix("level="))
        .map(str::trim)
        .unwrap_or("");
    if stamped != level.to_string() {
        panic!(
            "nodestone-engine: libtorrent at {} was built with trim level `{stamped}` but \
             this SDK build selects NODESTONE_TRIM_LEVEL={level}; rebuild both with the same level",
            lt_prefix.display()
        );
    }
}

fn arch_of(triple: &str) -> &str {
    triple.split('-').next().unwrap_or(triple)
}

fn probe_defines(level: u32, is_windows: bool) -> Vec<(&'static str, Option<&'static str>)> {
    let mut out = BASE_DEFINES.to_vec();
    if is_windows {
        out.push(("BOOST_ASIO_ENABLE_CANCELIO", None));
    }
    out.extend(trim_defines(level));
    out
}

fn define_flag(name: &str, value: Option<&str>) -> String {
    match value {
        Some(v) => format!("-D{name}={v}"),
        None => format!("-D{name}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_layout_header(
    out_dir: &Path,
    native_dir: &Path,
    lt_prefix: &Path,
    deps_dir: Option<&Path>,
    boost_prefix: Option<&Path>,
    openssl_prefix: Option<&Path>,
    is_windows: bool,
    level: u32,
    cxx: Option<&str>,
) {
    let host = env::var("HOST").unwrap_or_default();
    let target = env::var("TARGET").unwrap_or_default();
    let same_arch = arch_of(&host) == arch_of(&target);
    let allow_unverified = env::var_os("NODESTONE_ALLOW_UNVERIFIED_LAYOUT").is_some();
    let (fingerprint, verified) = if same_arch {
        (
            run_layout_probe(
                out_dir,
                native_dir,
                lt_prefix,
                deps_dir,
                boost_prefix,
                openssl_prefix,
                is_windows,
                level,
                cxx,
            ),
            true,
        )
    } else if allow_unverified {
        (0, false)
    } else {
        panic!(
            "nodestone-engine: cannot execute a layout probe when building for {target} on {host}; \
             build on a host of the target architecture or set NODESTONE_ALLOW_UNVERIFIED_LAYOUT=1"
        )
    };
    let header = format!(
        "/* generated by crates/nodestone-engine/build.rs */\n\
         #ifndef NSE_LAYOUT_H\n\
         #define NSE_LAYOUT_H\n\
         #define NSE_LAYOUT_TRIM_LEVEL {level}\n\
         #define NSE_LAYOUT_VERIFIED {verified}\n\
         #define NSE_LAYOUT_FINGERPRINT 0x{fingerprint:016x}ULL\n\
         #endif\n"
    );
    let path = out_dir.join("nse_layout.h");
    fs::write(&path, header)
        .unwrap_or_else(|e| panic!("nodestone-engine: cannot write {}: {e}", path.display()));
}

#[allow(clippy::too_many_arguments)]
fn run_layout_probe(
    out_dir: &Path,
    native_dir: &Path,
    lt_prefix: &Path,
    deps_dir: Option<&Path>,
    boost_prefix: Option<&Path>,
    openssl_prefix: Option<&Path>,
    is_windows: bool,
    level: u32,
    cxx: Option<&str>,
) -> u64 {
    let mut compiler = cc::Build::new();
    compiler.cpp(true).std("c++17").warnings(false);
    if let Some(cxx) = cxx {
        compiler.compiler(cxx.trim());
    }
    let mut includes = vec![native_dir.to_path_buf(), lt_prefix.join("include")];
    if let Some(deps) = deps_dir {
        includes.push(deps.to_path_buf());
    }
    if let Some(boost) = boost_prefix {
        includes.push(boost.join("include"));
    }
    if let Some(openssl) = openssl_prefix {
        includes.push(openssl.join("include"));
    }
    let defines = probe_defines(level, is_windows);
    for include in &includes {
        compiler.include(include);
    }
    for (name, value) in &defines {
        compiler.define(name, *value);
    }
    let tool = compiler.try_get_compiler().unwrap_or_else(|e| {
        panic!("nodestone-engine: cannot locate the C++ compiler for the layout probe: {e}")
    });
    let exe = out_dir.join(if is_windows {
        "nse_layout_probe.exe"
    } else {
        "nse_layout_probe"
    });
    let mut cmd = tool.to_command();
    cmd.arg("-std=c++17").arg("-w");
    for include in &includes {
        cmd.arg(format!("-I{}", include.display()));
    }
    for (name, value) in &defines {
        cmd.arg(define_flag(name, *value));
    }
    cmd.arg(native_dir.join("nse_layout_probe.cpp"))
        .arg("-o")
        .arg(&exe);
    if is_windows {
        cmd.arg("-lws2_32");
    }
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("nodestone-engine: cannot run the layout probe compiler: {e}"));
    if !output.status.success() {
        panic!(
            "nodestone-engine: layout probe compilation failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut run = Command::new(&exe);
    if let Some(dir) = tool.path().parent() {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(path) = env::var_os("PATH") {
            paths.extend(env::split_paths(&path));
        }
        if let Ok(joined) = env::join_paths(paths) {
            run.env("PATH", joined);
        }
    }
    let output = run
        .output()
        .unwrap_or_else(|e| panic!("nodestone-engine: cannot execute the layout probe: {e}"));
    if !output.status.success() {
        panic!(
            "nodestone-engine: layout probe execution failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = stdout.trim();
    u64::from_str_radix(text, 16)
        .unwrap_or_else(|e| panic!("nodestone-engine: invalid layout probe output `{text}`: {e}"))
}

fn require(path: &Path, what: &str) {
    if !path.exists() {
        panic!(
            "nodestone-engine: missing {what} at {}; set NODESTONE_TOOLCHAIN_ROOT to the \
             directory containing libtorrent-856-install, libtorrent-856, boost and openssl-3.6.2",
            path.display()
        );
    }
}

/// All `*.dll` files in `dir` whose lowercased name starts with `prefix`.
fn dlls_matching(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.starts_with(&prefix.to_ascii_lowercase())
            && name.ends_with(".dll")
            && path.is_file()
        {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// Resolve a compiler command name (or path) to an existing file.
fn resolve_program(program: &str) -> Option<PathBuf> {
    let direct = Path::new(program);
    if direct.components().count() > 1 || direct.is_absolute() {
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        let with_exe = PathBuf::from(format!("{program}.exe"));
        if with_exe.is_file() {
            return Some(with_exe);
        }
        return None;
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        for ext in ["", ".exe"] {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Copy `src` into `dest_dir` unless an identical file is already there.
fn copy_if_changed(src: &Path, dest_dir: &Path) {
    let name = src
        .file_name()
        .unwrap_or_else(|| panic!("DLL path has no file name: {}", src.display()));
    let dest = dest_dir.join(name);
    if let (Ok(src_meta), Ok(dest_meta)) = (fs::metadata(src), fs::metadata(&dest)) {
        if src_meta.len() == dest_meta.len() {
            if let (Ok(a), Ok(b)) = (fs::read(src), fs::read(&dest)) {
                if a == b {
                    return;
                }
            }
        }
    }
    fs::copy(src, &dest).unwrap_or_else(|e| {
        panic!(
            "nodestone-engine: cannot copy runtime DLL {} -> {}: {e}",
            src.display(),
            dest.display()
        )
    });
}
