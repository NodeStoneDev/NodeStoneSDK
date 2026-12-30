//! Build script for `nodestone-engine`.
//!
//! Compiles the callback-free native shim (`native/engine/nse_engine.cpp`) with
//! `cc` against the libtorrent-ns headers selected by the `libtorrent-ns-sys`
//! dependency, and links its prebuilt library dynamically. The payload
//! already contains the matching Boost and OpenSSL headers, so developers no
//! longer point this script at a `_toolchain` directory.
//!
//! On Windows targets the script also stages the runtime DLLs (libtorrent,
//! shared OpenSSL, and either the C++ runtime matching `CXX` or the MSVC CRT
//! shipped in the payload) into
//! `<target>/<profile>` and `<target>/<profile>/deps`, where Cargo places this
//! crate's test binaries and the workspace test binaries. Whether OpenSSL is
//! shared is inferred from the payload's import libraries.
//!
//! Compiler: `CXX` when set, otherwise `g++` for windows-gnu, `clang++` for
//! windows-gnullvm, and MSVC `cl` for windows-msvc (what `cc` itself uses).
//! The MinGW or clang runtime DLLs are taken from the directory of the compiler
//! that was actually used; MSVC builds stage the CRT DLLs from the payload bin.
//!
//! Supported targets: `*-windows-gnu`, `*-windows-gnullvm` (for example
//! `aarch64-pc-windows-gnullvm`), `*-windows-msvc`, `*-linux-*`, and
//! `*-apple-darwin`.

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
    ("OPENSSL_NO_SSL2", None),
    ("OPENSSL_NO_SSL3", None),
    ("OPENSSL_NO_TLS1", None),
    ("OPENSSL_NO_TLS1_1", None),
    ("OPENSSL_NO_DTLS1", None),
];

/// Cargo metadata from a canonicalized override prefix uses Windows verbatim
/// paths (`\\?\C:\...`), which MinGW g++ does not resolve for `-I` arguments.
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
            return PathBuf::from(format!("\\\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix("\\\\?\\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn main() {
    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-env-changed=PATH");

    let target = env::var("TARGET").expect("TARGET is set by cargo");
    let is_windows_gnu = target.ends_with("-windows-gnu");
    let is_windows_gnullvm = target.ends_with("-windows-gnullvm");
    let is_windows_msvc = target.ends_with("-windows-msvc");
    let is_windows = is_windows_gnu || is_windows_gnullvm || is_windows_msvc;
    let is_unix = target.contains("-linux-") || target.ends_with("-apple-darwin");
    if !is_windows && !is_unix {
        panic!(
            "nodestone-engine: unsupported target `{target}`; supported targets are \
             *-windows-gnu, *-windows-gnullvm, *-windows-msvc, *-linux-* and *-apple-darwin"
        );
    }
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let native_dir = manifest_dir.join("native").join("engine");

    let meta = |key: &str| {
        env::var(format!("DEP_LIBTORRENT_NS_SYS_{key}")).unwrap_or_else(|_| {
            panic!(
                "nodestone-engine: libtorrent-ns-sys did not provide DEP_LIBTORRENT_NS_SYS_{key}; \
                 add libtorrent-ns-sys 2.1.3-ns.3 or newer to [dependencies]"
            )
        })
    };
    let lt_prefix = strip_verbatim_prefix(PathBuf::from(meta("PREFIX")));
    let include_dir = strip_verbatim_prefix(PathBuf::from(meta("INCLUDE")));
    let lib_dir = strip_verbatim_prefix(PathBuf::from(meta("LIB_DIR")));
    let trim_level: u32 = meta("TRIM_LEVEL")
        .parse()
        .unwrap_or_else(|e| panic!("nodestone-engine: invalid libtorrent-ns-sys trim level: {e}"));
    let ns_target = meta("TARGET");
    if ns_target != target {
        panic!("nodestone-engine: libtorrent-ns-sys selected {ns_target} for target {target}");
    }
    let shared_openssl = is_windows && has_openssl_import_libs(&lib_dir);

    require(&native_dir.join("nse.h"), "shim header");
    require(&native_dir.join("nse_engine.cpp"), "shim source");
    require(
        &include_dir.join("libtorrent").join("session.hpp"),
        "libtorrent headers",
    );
    require(
        &include_dir.join("boost").join("version.hpp"),
        "Boost headers",
    );
    require(
        &include_dir.join("openssl").join("opensslv.h"),
        "OpenSSL headers",
    );

    println!("cargo:rerun-if-changed={}", native_dir.display());

    // --- compile the shim -------------------------------------------------
    let cxx = env::var("CXX").ok().filter(|s| !s.trim().is_empty());
    check_trim_stamp(&lt_prefix, trim_level);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    write_layout_header(
        &out_dir,
        &native_dir,
        &include_dir,
        &lib_dir,
        &lt_prefix.join("bin"),
        is_windows,
        is_windows_msvc,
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
        .include(&include_dir)
        // Must match how the prebuilt libtorrent was configured.
        .define("TORRENT_ABI_VERSION", "2")
        .define("TORRENT_USE_OPENSSL", None)
        .define("TORRENT_SSL_PEERS", None)
        .define("TORRENT_USE_LIBCRYPTO", None)
        .define("TORRENT_USE_RTC", "0")
        .define("BOOST_ASIO_NO_DEPRECATED", None)
        .define("BOOST_EXCEPTION_DISABLE", None)
        .define("OPENSSL_NO_SSL2", None)
        .define("OPENSSL_NO_SSL3", None)
        .define("OPENSSL_NO_TLS1", None)
        .define("OPENSSL_NO_TLS1_1", None)
        .define("OPENSSL_NO_DTLS1", None)
        .define("NSE_TRIM_LEVEL", trim_level_text.as_str())
        .warnings(false);
    // MinGW/Clang on Windows use the pthread backend; MSVC uses the native
    // Windows thread backend, matching the prebuilt MSVC payload.
    if !is_windows_msvc {
        build.define("BOOST_ASIO_HAS_PTHREADS", "1");
    } else {
        // Boost disables its exception templates without /EHsc, which leaves
        // inline libtorrent code requiring an undefined throw_exception.
        build.flag("/EHsc");
    }
    for (name, value) in trim_defines(trim_level) {
        build.define(name, value);
    }
    if is_windows {
        build.define("BOOST_ASIO_ENABLE_CANCELIO", None);
    } else {
        build.flag_if_supported("-fPIC");
    }
    if let Some(cxx) = &cxx {
        build.compiler(cxx.trim());
    }
    if is_windows {
        for key in ["TMPDIR", "TMP", "TEMP"] {
            build.env(key, &out_dir);
        }
    }
    build.compile(SHIM_LIB_NAME);

    // --- link libtorrent dynamically --------------------------------------
    let mut link_dirs: Vec<PathBuf> = vec![lib_dir];
    if is_windows {
        if shared_openssl {
            for lib in ["ssl", "crypto"] {
                println!("cargo:rustc-link-lib=dylib={lib}");
            }
        }
        // The DLLs live in `bin`; these search paths also put the DLL
        // directories on the test process's library search path.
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
        dlls.extend(dlls_matching(&lt_prefix.join("bin"), "torrent-rasterbar"));
    }
    if dlls.is_empty() {
        panic!(
            "nodestone-engine: no libtorrent-rasterbar*.dll or torrent-rasterbar*.dll under {}",
            lt_prefix.join("bin").display()
        );
    }
    // OpenSSL runtime. Distros differ in the ABI major in the DLL name, so
    // discover whatever `libssl*` / `libcrypto*` the payload ships instead of
    // hardcoding the major. A static OpenSSL is inside libtorrent, so there is
    // nothing to stage.
    if shared_openssl {
        for prefix in ["libssl", "libcrypto"] {
            let found = dlls_matching(&lt_prefix.join("bin"), prefix);
            if found.is_empty() {
                panic!(
                    "nodestone-engine: no {prefix}*.dll under {}",
                    lt_prefix.join("bin").display()
                );
            }
            dlls.extend(found);
        }
    }
    if is_windows_msvc {
        // MSVC payloads ship the libtorrent DLL and the app-local CRT runtime
        // (for example msvcp140.dll and vcruntime140.dll) together in bin.
        // Stage every DLL the payload carries; nothing comes from the compiler
        // installation directory.
        if let Ok(entries) = fs::read_dir(lt_prefix.join("bin")) {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dll = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("dll"))
                    .unwrap_or(false);
                if is_dll && !dlls.contains(&path) {
                    dlls.push(path);
                }
            }
        }
    } else {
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

/// Windows payloads built with shared OpenSSL ship `ssl`/`crypto` import
/// libraries next to `libtorrent-rasterbar`; the static-OpenSSL payload only has
/// the libtorrent import library.
fn has_openssl_import_libs(lib_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(lib_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        (name.starts_with("libssl") || name.starts_with("libcrypto"))
            && (name.ends_with(".a") || name.ends_with(".lib"))
    })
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
                "nodestone-engine: libtorrent-ns-sys selected trim level {level} but {} is missing; \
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
             libtorrent-ns-sys selected trim level {level}; rebuild both with the same level",
            lt_prefix.display()
        );
    }
}

fn arch_of(triple: &str) -> &str {
    triple.split('-').next().unwrap_or(triple)
}

fn probe_defines(
    level: u32,
    is_windows: bool,
    is_windows_msvc: bool,
) -> Vec<(&'static str, Option<&'static str>)> {
    let mut out = BASE_DEFINES.to_vec();
    if is_windows {
        out.push(("BOOST_ASIO_ENABLE_CANCELIO", None));
    }
    if !is_windows_msvc {
        out.push(("BOOST_ASIO_HAS_PTHREADS", Some("1")));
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

fn write_layout_header(
    out_dir: &Path,
    native_dir: &Path,
    include_dir: &Path,
    lib_dir: &Path,
    runtime_bin: &Path,
    is_windows: bool,
    is_windows_msvc: bool,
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
                include_dir,
                lib_dir,
                runtime_bin,
                is_windows,
                is_windows_msvc,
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

fn run_layout_probe(
    out_dir: &Path,
    native_dir: &Path,
    include_dir: &Path,
    lib_dir: &Path,
    runtime_bin: &Path,
    is_windows: bool,
    is_windows_msvc: bool,
    level: u32,
    cxx: Option<&str>,
) -> u64 {
    let mut compiler = cc::Build::new();
    compiler.cpp(true).std("c++17").warnings(false);
    if let Some(cxx) = cxx {
        compiler.compiler(cxx.trim());
    }
    let includes = vec![native_dir.to_path_buf(), include_dir.to_path_buf()];
    let defines = probe_defines(level, is_windows, is_windows_msvc);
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
    if is_windows {
        for key in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env(key, out_dir);
        }
    }
    if tool.is_like_msvc() {
        cmd.arg("/nologo").arg("/std:c++17").arg("/w");
        if is_windows_msvc {
            cmd.arg("/EHsc");
        }
        for include in &includes {
            cmd.arg(format!("/I{}", include.display()));
        }
        for (name, value) in &defines {
            match value {
                Some(v) => cmd.arg(format!("/D{name}={v}")),
                None => cmd.arg(format!("/D{name}")),
            };
        }
        cmd.arg(format!("/Fo{}\\", out_dir.display()))
            .arg(format!("/Fe{}", exe.display()))
            .arg(native_dir.join("nse_layout_probe.cpp"));
        if is_windows_msvc {
            // MSVC's Boost.Asio headers reference boost::throw_exception,
            // which the payload's import library resolves from libtorrent.
            cmd.arg("/link")
                .arg(format!("/LIBPATH:{}", lib_dir.display()))
                .arg("torrent-rasterbar.lib")
                .arg("ws2_32.lib");
        } else if is_windows {
            cmd.arg("/link").arg("ws2_32.lib");
        }
    } else {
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
    }
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("nodestone-engine: cannot run the layout probe compiler: {e}"));
    if !output.status.success() {
        panic!(
            "nodestone-engine: layout probe compilation failed ({}, `{}` arguments {:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            cmd.get_program().to_string_lossy(),
            cmd.get_args().collect::<Vec<_>>(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut run = Command::new(&exe);
    if let Some(dir) = tool.path().parent() {
        let mut paths = vec![dir.to_path_buf()];
        if is_windows_msvc {
            // The probe resolves boost::throw_exception from libtorrent, so
            // load the payload's DLLs (and CRT) from its bin directory.
            paths.insert(0, runtime_bin.to_path_buf());
        }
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
            "nodestone-engine: layout probe execution failed ({}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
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
            "nodestone-engine: missing {what} at {}; the selected libtorrent-ns-sys payload \
             is incomplete (or set NODESTONE_LIBTORRENT_NS_PREFIX to a complete self-built prefix)",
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
