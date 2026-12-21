//! Build script for `nodestone-engine`.
//!
//! Compiles the callback-free native shim (`native/engine/nse_engine.cpp`) with
//! `cc` against a prebuilt libtorrent 2.x / Boost / OpenSSL toolchain and links
//! the import libraries dynamically. On Windows GNU targets it also stages the
//! runtime DLLs (libtorrent, OpenSSL, the MinGW runtime) into
//! `<target>/<profile>` and `<target>/<profile>/deps`, which is where cargo
//! puts this crate's test binaries and the workspace test binaries.
//!
//! Toolchain discovery: `NODESTONE_TOOLCHAIN_ROOT` (default
//! `C:/Users/Redstix/Code/NodeStone/Client/_toolchain`) must contain
//! `libtorrent-856-install`, `libtorrent-856` (for deps headers), `boost/ucrt64`
//! and `openssl-3.6.2/ucrt64`.
//!
//! Compiler: the `CXX` environment variable when set, otherwise `g++` from
//! `PATH` (what `cc` itself uses for windows-gnu). The MinGW runtime DLLs are
//! taken from the directory of the compiler that was actually used, so they
//! always match the test binary built with it.
//!
//! Supported targets:
//!   * `*-windows-gnu`: defaults to the developer toolchain layout above
//!     (still overridable with the prefix variables below).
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

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Default libtorrent/Boost/OpenSSL toolchain used by the Windows dev setup.
const DEFAULT_TOOLCHAIN_ROOT: &str = "C:/Users/Redstix/Code/NodeStone/Client/_toolchain";

/// Static library name produced by `cc`.
const SHIM_LIB_NAME: &str = "nodestone_engine_nse";

fn main() {
    println!("cargo:rerun-if-env-changed=NODESTONE_TOOLCHAIN_ROOT");
    println!("cargo:rerun-if-env-changed=NODESTONE_LIBTORRENT_PREFIX");
    println!("cargo:rerun-if-env-changed=NODESTONE_BOOST_PREFIX");
    println!("cargo:rerun-if-env-changed=NODESTONE_OPENSSL_PREFIX");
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

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // crates/nodestone-engine -> workspace root -> native/engine
    let native_dir = manifest_dir
        .join("..")
        .join("..")
        .join("native")
        .join("engine");

    let env_prefix = |name: &str| {
        env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
    };
    let toolchain = PathBuf::from(
        env::var("NODESTONE_TOOLCHAIN_ROOT").unwrap_or_else(|_| DEFAULT_TOOLCHAIN_ROOT.to_string()),
    );
    let default_lt = toolchain.join("libtorrent-856-install");
    let default_lt_deps = toolchain.join("libtorrent-856").join("deps");
    let default_boost = toolchain.join("boost").join("ucrt64");
    let default_openssl = toolchain.join("openssl-3.6.2").join("ucrt64");

    let lt_prefix = env_prefix("NODESTONE_LIBTORRENT_PREFIX").unwrap_or_else(|| {
        if is_windows_gnu {
            default_lt.clone()
        } else {
            panic!(
                "nodestone-engine: set NODESTONE_LIBTORRENT_PREFIX to an installed \
                 libtorrent 2.x prefix on {target}"
            )
        }
    });
    let boost_prefix = env_prefix("NODESTONE_BOOST_PREFIX").or_else(|| {
        if is_windows_gnu {
            Some(default_boost.clone())
        } else {
            None
        }
    });
    let openssl_prefix = env_prefix("NODESTONE_OPENSSL_PREFIX").or_else(|| {
        if is_windows_gnu {
            Some(default_openssl.clone())
        } else {
            None
        }
    });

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
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .file(native_dir.join("nse_engine.cpp"))
        .std("c++17")
        .include(&native_dir)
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
        .warnings(false);
    if is_windows_gnu && lt_prefix == default_lt {
        build.include(&default_lt_deps);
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
        if let Some(openssl_prefix) = &openssl_prefix {
            // The DLLs live in `bin`, not `lib`; these search paths also put the
            // DLL directories on the test process's library search path.
            link_dirs.push(openssl_prefix.join("bin"));
        }
        link_dirs.push(lt_prefix.join("bin"));
    }
    for dir in link_dirs.iter().filter(|dir| dir.is_dir()) {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    println!("cargo:rustc-link-lib=dylib=torrent-rasterbar");
    if is_windows {
        for lib in ["ssl", "crypto"] {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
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

    let openssl_prefix = openssl_prefix.expect("windows targets always have an OpenSSL prefix");

    // --- stage runtime DLLs beside the test binaries ----------------------
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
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
    // was built against instead of hardcoding the major.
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
