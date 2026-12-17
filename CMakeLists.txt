#
# Nodestone Client SDK — build script.
# Copyright (c) Nodestone contributors
# SPDX-License-Identifier: Apache-2.0
#
# The SDK is self-contained except for four third-party dependencies:
#
#   libtorrent   a Nodestone-patched libtorrent-rasterbar build, produced from
#                the NodeStoneDev/libtorrent-ns fork (see
#                docs/libtorrent-patch.md). That fork is the only supported
#                source: the SDK calls ns_schemes() / ns_mirrors() /
#                ns_file_paths() / has_ns_metadata() and sets
#                settings_pack::ns_source_filter, none of which exist in a
#                stock libtorrent. A stock build does not compile, which is
#                what the probe below enforces.
#   Boost        HTTP, over Boost.Beast, plus the Boost.Asio types libtorrent's
#                public headers already expose. Beast is header-only, so this
#                adds no shared library of its own to the release bundle —
#                which is exactly why the SDK no longer links libcurl.
#   OpenSSL      SHA-256 and Ed25519 + BLAKE2b, used for manifest signature
#                verification and for content addressing, and the TLS stack
#                under Beast.
#   HTTP client  the manifest, .torrent files and mirror probing go through the
#                implementation in src/http.cpp. Which library backs it is that
#                file's business and is deliberately not fixed here.
#   SQLite       the `nsci_cache` index.
#
# nlohmann/json is vendored under third_party/, so the build works offline.
#
# Typical Windows/MSYS2 invocation (see docs/building.md):
#
#   cmake -S . -B build -G Ninja
#         -DCMAKE_BUILD_TYPE=Release
#         -DCMAKE_PREFIX_PATH="C:/msys64/ucrt64"
#         -DOPENSSL_ROOT_DIR="C:/msys64/ucrt64"
#         -DNODESTONE_LIBTORRENT_ROOT="C:/build/lt-ns"
#

cmake_minimum_required(VERSION 3.20)

project(NodestoneSDK
    VERSION 0.4.0
    DESCRIPTION "Nodestone Compass Protocol (NCP) client SDK for Minecraft launchers"
    LANGUAGES CXX)

# macOS bundles are universal2 (x86_64 + arm64) with a floor of macOS 11.0,
# the first release that runs arm64. Both slices must use the same target or
# lipo -create refuses to combine them. An explicit -DCMAKE_OSX_DEPLOYMENT_TARGET
# from the caller still wins.
if(APPLE AND NOT CMAKE_OSX_DEPLOYMENT_TARGET)
    set(CMAKE_OSX_DEPLOYMENT_TARGET "11.0" CACHE STRING "Minimum macOS deployment target" FORCE)
endif()

# ---------------------------------------------------------------------------
# SDK version — single source of truth
# ---------------------------------------------------------------------------
#
# The VERSION above is the only place the SDK version is written down. Every
# other occurrence is derived from it:
#
#   nodestone_version.h        generated right below, installed with the headers
#   export.h                   includes the generated header
#   client.h / http.cpp        default User-Agent, from NODESTONE_SDK_VERSION_STRING
#   src/client.cpp, c_api.cpp  version reporting, from the same macros
#   library file name, SONAME  VERSION / SOVERSION target properties
#   NodestoneSDKConfigVersion  write_basic_package_version_file()
#   .NET assembly version      passed to `dotnet build` from here
#
# Do not reintroduce a literal: bump the VERSION above and nothing else.
message(STATUS "Nodestone SDK version: ${PROJECT_VERSION}")

set(NODESTONE_GENERATED_INCLUDE_DIR "${CMAKE_CURRENT_BINARY_DIR}/include")
file(MAKE_DIRECTORY "${NODESTONE_GENERATED_INCLUDE_DIR}/nodestone")
configure_file(
    cmake/nodestone_version.h.in
    "${NODESTONE_GENERATED_INCLUDE_DIR}/nodestone/nodestone_version.h"
    @ONLY)

option(NODESTONE_BUILD_SHARED "Build the SDK as a shared library" ON)
option(NODESTONE_BUILD_TESTS "Build the SDK's own test programs" ON)
option(NODESTONE_BUILD_BINDINGS "Build the language bindings" ON)
option(NODESTONE_WARNINGS_AS_ERRORS "Treat compiler warnings as errors" OFF)

# --- release bundle shape ---------------------------------------------------
#
# SELF_CONTAINED puts every runtime dependency that is not part of Windows
# itself inside the one library this project builds: libtorrent, OpenSSL, SQLite
# and the C++/GCC runtime are linked in, so the bundle ships a single DLL
# instead of eight. Everything else -- no separate .edata/.idata sections, no
# per-DLL relocation tables, no duplicate import stubs -- disappears with the
# other seven images, and they are the part that does not compress.
#
# TRIM_LIBTORRENT switches off the libtorrent features this SDK has no use for.
# It is a matched pair: the same TORRENT_DISABLE_* macros have to reach both the
# libtorrent build and every translation unit here that includes its headers,
# because two of them (logging, i2p) remove members and virtuals from classes
# declared in the public headers. A mismatch compiles and then misbehaves.
#
# LTO compiles the whole program at once, so the inliner sees across the
# libtorrent/SDK boundary that static linking puts in a single image anyway.
# Measured on the Windows bundle: 1,750 KB off the linked image
# (14,630,400 -> 12,880,384) and 9.2% off the compressed archive. It is off by
# default because it costs a 3-minute serial LTRANS link and a 100 MB
# intermediate archive for libtorrent.
#
# This is a matched pair in the same way TRIM_LIBTORRENT is, and for a harder
# reason: mixing -flto objects with ordinary ones is not merely slower, it does
# not link. libtorrent inlined into a non-LTO translation unit leaves two
# definitions of Boost.Asio's keyword_tss_ptr<...>::value_, and the link stops
# on "multiple definition". The libtorrent build must pass the same switch.
option(NODESTONE_SELF_CONTAINED
    "Link libtorrent, OpenSSL, SQLite and the C++ runtime into a single library (release bundle)" OFF)
option(NODESTONE_TRIM_LIBTORRENT
    "Disable unused libtorrent features (the libtorrent build must use the same switches)" OFF)
option(NODESTONE_LTO
    "Compile and link with link-time optimisation (the libtorrent build must use it too)" OFF)

if(NODESTONE_LTO)
    # CheckIPOSupported is only consulted when the option is on: a toolchain
    # that cannot do IPO should still be able to build the SDK the ordinary way.
    include(CheckIPOSupported)
    check_ipo_supported(RESULT _ns_ipo_ok OUTPUT _ns_ipo_why LANGUAGES CXX)
    if(NOT _ns_ipo_ok)
        message(FATAL_ERROR
            "NODESTONE_LTO=ON but this toolchain cannot do IPO: ${_ns_ipo_why}")
    endif()
    # Applies to every target in this directory and below, tests and bindings
    # included. A test core built without LTO cannot link against a libtorrent
    # archive that has it, which is the failure described above.
    set(CMAKE_INTERPROCEDURAL_OPTIMIZATION ON)
endif()

if(NODESTONE_SELF_CONTAINED)
    # Every section gets its own COMDAT so --gc-sections can drop what the SDK
    # never calls. Measured on the Windows bundle: 649 KB off the linked image
    # (15,289,856 -> 14,640,640) and 3.9% off the compressed zip.
    add_compile_options(-ffunction-sections -fdata-sections)
endif()

if(NODESTONE_SELF_CONTAINED AND WIN32 AND NOT MSVC)
    # The static libs have to sit between the objects and the Windows import
    # libraries, and only this variable lands them there. -static-libgcc /
    # -static-libstdc++ alone still leave an import of libwinpthread-1.dll:
    # MinGW resolves std::thread through it, and `-lpthread` on the shared
    # linker line is too early to win against the implicit one.
    #
    # Which C++ runtime gets folded in depends on the MSYS2 environment, not on
    # the machine width: UCRT64 (gcc, x86_64) ships libstdc++, CLANGARM64
    # (clang, aarch64 -- the only Windows arm64 toolchain in the release
    # matrix, where CMAKE_SYSTEM_PROCESSOR is ARM64) ships libc++ and has no
    # libstdc++.a at all, so asking for -lstdc++ there is a hard link failure.
    # The compiler is what actually picks the runtime, so it drives the choice;
    # the import-library list after -Bdynamic is the MinGW driver default and is
    # the same for both. The MSVC branch above is untouched: MSVC has neither
    # -Bstatic nor these library names.
    set(_ns_win_import_libs
        "-lkernel32 -luser32 -lgdi32 -lwinspool -lshell32 -lole32 -loleaut32 -luuid -lcomdlg32 -ladvapi32")
    if(CMAKE_CXX_COMPILER_ID MATCHES "Clang")
        # libc++abi holds the C++ ABI (__cxa_*, operator new) and libunwind the
        # unwinder; neither comes from libgcc here. -static-libstdc++ is left out
        # on purpose: it would name a library this toolchain does not provide.
        set(CMAKE_CXX_STANDARD_LIBRARIES
            "-Wl,-Bstatic -lc++ -lc++abi -lunwind -lwinpthread -Wl,-Bdynamic ${_ns_win_import_libs}"
            CACHE STRING "Standard libraries for a self-contained build" FORCE)
        set(CMAKE_SHARED_LINKER_FLAGS
            "${CMAKE_SHARED_LINKER_FLAGS} -Wl,--gc-sections -static-libgcc")
    else()
        set(CMAKE_CXX_STANDARD_LIBRARIES
            "-Wl,-Bstatic -lstdc++ -lwinpthread -Wl,-Bdynamic ${_ns_win_import_libs}"
            CACHE STRING "Standard libraries for a self-contained build" FORCE)
        set(CMAKE_SHARED_LINKER_FLAGS
            "${CMAKE_SHARED_LINKER_FLAGS} -Wl,--gc-sections -static-libgcc -static-libstdc++")
    endif()
elseif(NODESTONE_SELF_CONTAINED AND APPLE)
    # macOS keeps the system libc++ dynamic: the OS ships it and plugins are
    # meant to share the one copy. Everything else (libtorrent, OpenSSL,
    # SQLite, zlib) is a static archive linked into the single dylib. Apple's
    # ld64 has no --gc-sections; the equivalent is -dead_strip.
    set(CMAKE_SHARED_LINKER_FLAGS
        "${CMAKE_SHARED_LINKER_FLAGS} -Wl,-dead_strip")
elseif(NODESTONE_SELF_CONTAINED)
    # glibc stays dynamic (a static libc breaks NSS and dlopen); the C++ runtime
    # can be folded in, provided every consumer links with the same libstdc++.
    set(CMAKE_SHARED_LINKER_FLAGS
        "${CMAKE_SHARED_LINKER_FLAGS} -Wl,--gc-sections -static-libgcc -static-libstdc++")
endif()

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
    set(CMAKE_BUILD_TYPE Release CACHE STRING "Build type" FORCE)
endif()

include(GNUInstallDirs)

# ---------------------------------------------------------------------------
# Third-party dependencies
# ---------------------------------------------------------------------------

# A self-contained bundle links the crypto library in rather than loading it.
# OpenSSL is Apache-2.0, so static linking needs no extra terms; the tradeoff is
# that a system OpenSSL security update no longer reaches the bundle, which is
# why this is a release-build choice and not the default.
if(NODESTONE_SELF_CONTAINED)
    set(OPENSSL_USE_STATIC_LIBS TRUE)
endif()

find_package(OpenSSL REQUIRED)

# SQLite: required, and required to be the library that is actually linked.
#
# The same failure this file prevents for zlib happened here first, and more
# quietly: with NODESTONE_SELF_CONTAINED the bundle is supposed to depend on
# nothing but the platform, but the SDK linked whatever import library
# FindSQLite3 found first, so the "self-contained" nodestone.dll still imported
# libsqlite3-0.dll. The release workflow's closure walk then copied that DLL
# into the bundle, so the bundle looked complete while the library was not
# self-contained at all.
#
# FindSQLite3's `SQLite3_LIBRARY` variable is not a parameter the way FindZLIB's
# is: the module drops it from the cache at its start and finds on its own, so
# -DSQLite3_LIBRARY=... was accepted and then silently ignored. The search is
# therefore done here, ahead of the module -- explicit path first, then the
# module -- and a -DSQLite3_LIBRARY that is not what gets found aborts the
# configure, because the SBOM, THIRD-PARTY-NOTICES.txt and native.json all
# describe whatever the workflow said it linked.
#
# FindSQLite3 searches the prefix only when it is told nothing: its find_path
# looks for the header and skips the library when the header is already in
# SQLite3_INCLUDE_DIR, so a session that exports Sqlite3_INCLUDE_DIR (toolchains
# do) makes it report "missing: SQLite3_LIBRARY;SQLite3_INCLUDE_DIR". The header
# is only needed together with the archive this file collects, so it is derived
# below rather than left to the module.
set(_ns_sqlite_asked "${SQLite3_LIBRARY}")
set(_ns_sqlite_include_asked "${SQLite3_INCLUDE_DIR}")
unset(SQLite3_LIBRARY)
unset(SQLite3_LIBRARY CACHE)
unset(SQLite3_INCLUDE_DIR)
unset(SQLite3_INCLUDE_DIR CACHE)
# Explicit override first. The archive name check below does the trust; this
# only answers "which file", never "is it usable".
if(_ns_sqlite_asked)
    if(NOT EXISTS "${_ns_sqlite_asked}")
        message(FATAL_ERROR
            "SQLite3_LIBRARY points at ${_ns_sqlite_asked}, which does not exist. "
            "Build the pinned amalgamation with scripts/fetch-sqlite.sh <dir>.")
    endif()
    set(SQLite3_LIBRARY "${_ns_sqlite_asked}")
else()
    find_package(SQLite3 REQUIRED)
endif()
if(_ns_sqlite_include_asked)
    set(SQLite3_INCLUDE_DIR "${_ns_sqlite_include_asked}")
elseif(NOT SQLite3_INCLUDE_DIR)
    get_filename_component(_ns_sqlite_asked_dir "${SQLite3_LIBRARY}" DIRECTORY)
    if(EXISTS "${_ns_sqlite_asked_dir}/sqlite3.h")
        set(SQLite3_INCLUDE_DIR "${_ns_sqlite_asked_dir}")
    endif()
    unset(_ns_sqlite_asked_dir)
endif()
message(STATUS "sqlite             : ${SQLite3_LIBRARY} (${SQLite3_VERSION})")

# The explicit path above skips FindSQLite3, and that module is what normally
# creates the imported target the link lines below name. A tree that already
# carried a -DSQLite3_LIBRARY therefore configured once and then failed to
# regenerate with "Target nodestone links to SQLite3::SQLite3, but the target
# was not found". Both routes end in the same target here.
if(NOT TARGET SQLite3::SQLite3)
    add_library(SQLite3::SQLite3 UNKNOWN IMPORTED)
    set_target_properties(SQLite3::SQLite3 PROPERTIES
        IMPORTED_LOCATION             "${SQLite3_LIBRARY}"
        INTERFACE_INCLUDE_DIRECTORIES "${SQLite3_INCLUDE_DIR}")
endif()

# zlib: gzip/deflate response decoding (src/inflate.cpp).
#
# The SDK advertises `Accept-Encoding: gzip, deflate` unconditionally, so the
# dependencies table said this had to be unconditional too. A build without
# zlib would have to either stop offering compression -- a silent downgrade that
# looks identical to a working client while every mirror transfer runs
# uncompressed -- or fail at run time on the first compressed response. Neither
# is acceptable, so a missing zlib is a configuration error and nothing else:
#   * REQUIRED, so `find_package` itself fails with the full diagnostic.
#   * A version floor is checked because zlib < 1.2.3 lacks the gzip window bits
#     this decoder relies on, and an ancient zlib found by accident would
#     otherwise fail at run time instead.
#   * A self-contained bundle must link the static archive, and the variable
#     that asks FindZLIB for one only exists from CMake 3.24 on. On an older
#     CMake it would be ignored without a word, producing a "self-contained"
#     bundle that still loads zlib1.dll at run time -- refused outright below.
#
# Deliberately NOT the zlib inside OpenSSL: OpenSSL 3's c_zlib loads zlib1.dll
# at run time through its DSO layer, so `BIO_f_zlib()` returns NULL on a machine
# without that DLL (measured) while the link still succeeded. That is precisely
# the failure this check exists to prevent.
if(NODESTONE_SELF_CONTAINED)
    if(CMAKE_VERSION VERSION_LESS 3.24)
        message(FATAL_ERROR
            "NODESTONE_SELF_CONTAINED needs CMake >= 3.24 to link zlib statically "
            "(ZLIB_USE_STATIC_LIBS was added in 3.24); this is CMake "
            "${CMAKE_VERSION}. Either build with a newer CMake, or pass "
            "-DZLIB_LIBRARY=<path to a static libz.a> explicitly.")
    endif()
    set(ZLIB_USE_STATIC_LIBS TRUE)
endif()

# A -DZLIB_LIBRARY=... has to be the archive that is actually linked, and
# FindZLIB does not guarantee that: it consults ZLIB_LIBRARY only when its own
# ZLIB_LIBRARY_RELEASE/DEBUG cache entries are empty, and those survive from any
# earlier configure of the same build directory that ran without it. The result
# is a build that links the import library it found back then while every check
# here reads the path that was asked for -- the silent downgrade this whole block
# exists to prevent, arriving through the cache instead of the search. Dropping
# the stale entries forces FindZLIB down its manual branch, where ZLIB_LIBRARY is
# the answer. Only done when ZLIB_LIBRARY is set, so a plain build is untouched.
if(ZLIB_LIBRARY)
    unset(ZLIB_LIBRARY_RELEASE CACHE)
    unset(ZLIB_LIBRARY_DEBUG CACHE)
endif()

find_package(ZLIB REQUIRED)
if(ZLIB_VERSION_STRING VERSION_LESS 1.2.3)
    message(FATAL_ERROR
        "zlib ${ZLIB_VERSION_STRING} is too old; the SDK needs >= 1.2.3 for the "
        "gzip window bits that src/inflate.cpp uses. Found at ${ZLIB_INCLUDE_DIR} "
        "(library ${ZLIB_LIBRARY}).")
endif()
# A self-contained bundle must not leave a load-time dependency behind. The
# variable above asks FindZLIB for a static archive, but it only *prefers* one:
# on a system that ships no libz.a it falls back to the import library and says
# nothing, and the "self-contained" bundle then needs zlib1.dll at run time --
# the same silent downgrade the REQUIRED above exists to prevent. A Windows
# import library is the .dll.a suffix (WhatWG builds use .lib), so that is what
# is checked; on ELF the module already restricts the search to .a.
if(NODESTONE_SELF_CONTAINED AND WIN32)
    get_filename_component(_zlib_library_name "${ZLIB_LIBRARY}" NAME)
    if(_zlib_library_name MATCHES "\\.(dll\\.a|lib)$")
        message(FATAL_ERROR
            "NODESTONE_SELF_CONTAINED found the zlib import library "
            "${_zlib_library_name}, not a static archive. The bundle would still "
            "need zlib1.dll at run time. Install a static zlib (e.g. "
            "mingw-w64-ucrt-x86_64-zlib provides libz.a) or pass "
            "-DZLIB_LIBRARY=<path to libz.a>.")
    endif()
    unset(_zlib_library_name)
endif()

# On ELF a static archive may only be linked into a shared object if every
# object in it was compiled with -fPIC, and the distributions' libz.a is not.
# native-v0.3.0 failed exactly here, in the Linux half of the release workflow:
#
#   /usr/lib/x86_64-linux-gnu/libz.a(zutil.o): relocation R_X86_64_PC32 against
#   symbol `z_errmsg' can not be used when making a shared object; recompile
#   with -fPIC
#
# A filename check cannot see that, and neither can a version check: the archive
# is real, it is static, and it is simply unusable in this configuration. So the
# property is *proved* instead, by compiling and linking the thinnest possible
# shared object against it -- the same link the library will eventually do.
# scripts/fetch-zlib.sh builds the pinned zlib with -fPIC for callers that have
# no suitable archive (Ubuntu's runner has none), and the workflow passes its
# output in through -DZLIB_LIBRARY.
if(NODESTONE_SELF_CONTAINED AND UNIX)
    get_filename_component(_zlib_library_name "${ZLIB_LIBRARY}" NAME)
    if(NOT _zlib_library_name MATCHES "\\.a$")
        message(FATAL_ERROR
            "NODESTONE_SELF_CONTAINED needs the zlib *static* archive, but found "
            "${_zlib_library_name}. A shared libz would be a load-time dependency "
            "of a bundle that is supposed to have none.\n"
            "Build the pinned one with scripts/fetch-zlib.sh <dir> and pass "
            "-DZLIB_LIBRARY=<dir>/libzns.a -DZLIB_INCLUDE_DIR=<dir>.")
    endif()
    unset(_zlib_library_name)

    set(_zlib_probe_dir "${CMAKE_BINARY_DIR}/CMakeFiles/zlib-pic-probe")
    # Cached against the archive path: the probe links a real shared object, and
    # re-running it on every reconfigure would punish a developer for editing a
    # line of their own source. A different ZLIB_LIBRARY (the only thing the
    # answer depends on) invalidates it.
    if(NOT NODESTONE_ZLIB_PIC_PROBED_LIBRARY STREQUAL "${ZLIB_LIBRARY}"
       OR NOT DEFINED NODESTONE_ZLIB_PIC_OK)
        file(MAKE_DIRECTORY "${_zlib_probe_dir}")
        # C++, not C, and that is not a preference: this project declares
        # LANGUAGES CXX only, and a try_compile() sub-project may not enable a
        # language the parent does not have ("The test project needs language C
        # which is not enabled"). zlib.h carries its own extern "C" guards, so
        # the probe compiles and links exactly the same archive either way, and
        # the archive's position independence is what is being tested -- not the
        # language of the caller.
        file(WRITE "${_zlib_probe_dir}/probe.cpp"
            "#include <zlib.h>\n"
            "extern \"C\" int nodestone_zlib_pic_probe(void) {\n"
            "    z_stream s;\n"
            "    s.zalloc = 0; s.zfree = 0; s.opaque = 0;\n"
            "    if (inflateInit(&s) != Z_OK) return 1;\n"
            "    inflateEnd(&s);\n"
            "    return 0;\n"
            "}\n")
        # A throwaway project, because try_compile()'s in-source form can only
        # build an executable or a static library -- and a static library does
        # not link at all, which is the one thing the probe has to do. Only a
        # real project can declare a SHARED library.
        file(WRITE "${_zlib_probe_dir}/CMakeLists.txt"
            "cmake_minimum_required(VERSION 3.20)\n"
            "project(zlib_pic_probe CXX)\n"
            "add_library(probe SHARED probe.cpp)\n"
            "target_link_libraries(probe PRIVATE \"\${PROBE_ZLIB_LIBRARY}\")\n"
            "target_include_directories(probe PRIVATE \"\${PROBE_ZLIB_INCLUDE_DIR}\")\n")
        unset(_zlib_pic_ok CACHE)
        try_compile(_zlib_pic_ok "${_zlib_probe_dir}/build"
            "${_zlib_probe_dir}" zlib_pic_probe
            CMAKE_FLAGS
                "-DPROBE_ZLIB_LIBRARY:FILEPATH=${ZLIB_LIBRARY}"
                "-DPROBE_ZLIB_INCLUDE_DIR:PATH=${ZLIB_INCLUDE_DIR}"
            OUTPUT_VARIABLE _zlib_probe_out)
        set(NODESTONE_ZLIB_PIC_PROBED_LIBRARY "${ZLIB_LIBRARY}" CACHE INTERNAL
            "zlib archive path the -fPIC link probe was last run against")
        set(NODESTONE_ZLIB_PIC_OK "${_zlib_pic_ok}" CACHE INTERNAL
            "whether that archive links into a shared object")
    endif()

    # Read from the cache, not from the probe's local result: on a reconfigure
    # the probe is skipped, and testing an unset variable would read as "this
    # archive is broken" and fail a build that is in fact fine.
    set(_zlib_pic_ok "${NODESTONE_ZLIB_PIC_OK}")
    if(NOT _zlib_pic_ok)
        message(FATAL_ERROR
            "NODESTONE_SELF_CONTAINED: ${ZLIB_LIBRARY} cannot be linked into a "
            "shared object, which is exactly what this configuration produces. "
            "The usual cause is a distribution libz.a built without -fPIC.\n"
            "Build the pinned zlib with scripts/fetch-zlib.sh <dir> and pass "
            "-DZLIB_LIBRARY=<dir>/libzns.a -DZLIB_INCLUDE_DIR=<dir>.\n"
            "--- probe output ---\n${_zlib_probe_out}")
    endif()
    unset(_zlib_pic_ok)
    unset(_zlib_probe_out)
    unset(_zlib_probe_dir)
endif()
message(STATUS "zlib               : ${ZLIB_LIBRARY} (${ZLIB_VERSION_STRING})")

# libtorrent: the caller points at a build tree (or an install prefix).
#
# A libtorrent *build tree* (as produced by `cmake -B build` on the source) has
# the library at the top level but keeps its headers in the source directory,
# so both locations are searched and either can be overridden explicitly.
set(NODESTONE_LIBTORRENT_ROOT "" CACHE PATH
    "Directory containing libtorrent-rasterbar (build tree or install prefix)")
set(NODESTONE_LIBTORRENT_INCLUDE_DIR "" CACHE PATH
    "Directory containing libtorrent/session.hpp (override for build trees)")
# NOTE: NODESTONE_LIBTORRENT_LIBRARY is deliberately *not* declared as a cache
# variable up front. find_library() treats an existing-but-empty cache entry as
# an answer already given and silently skips the search, so an early
# `set(... "" CACHE FILEPATH ...)` made `-DNODESTONE_LIBTORRENT_ROOT=...` alone
# fail with "libtorrent library not found". The cache entry is created by
# find_library() itself below, or by the caller passing -D explicitly.
# NODESTONE_LIBTORRENT_INCLUDE_DIR is declared (so it shows up as an option) but
# unset again right before find_path(), which has the same short-circuit.

if(NOT NODESTONE_LIBTORRENT_ROOT AND NOT NODESTONE_LIBTORRENT_LIBRARY)
    message(FATAL_ERROR
        "NODESTONE_LIBTORRENT_ROOT is required.\n"
        "Point it at a libtorrent build or install prefix, e.g.\n"
        "  -DNODESTONE_LIBTORRENT_ROOT=C:/build/lt-ns\n"
        "See docs/libtorrent-patch.md for how that build is produced.")
endif()

if(NOT NODESTONE_LIBTORRENT_INCLUDE_DIR AND NODESTONE_LIBTORRENT_ROOT)
    # find_path()/find_library() treat an existing-but-empty cache entry as an
    # answer already given and skip the search entirely, so the placeholder
    # declared above would defeat both calls below. Drop it first; the calls
    # re-create the entry with the value they found.
    unset(NODESTONE_LIBTORRENT_INCLUDE_DIR CACHE)
    find_path(NODESTONE_LIBTORRENT_INCLUDE_DIR
        NAMES libtorrent/session.hpp
        HINTS "${NODESTONE_LIBTORRENT_ROOT}"
        PATH_SUFFIXES include include/libtorrent
        NO_DEFAULT_PATH)
    if(NOT NODESTONE_LIBTORRENT_INCLUDE_DIR)
        find_path(NODESTONE_LIBTORRENT_INCLUDE_DIR NAMES libtorrent/session.hpp)
    endif()
endif()
if(NOT NODESTONE_LIBTORRENT_INCLUDE_DIR)
    message(FATAL_ERROR
        "libtorrent headers not found.\n"
        "If NODESTONE_LIBTORRENT_ROOT points at a build tree, also pass the source "
        "directory:\n"
        "  -DNODESTONE_LIBTORRENT_INCLUDE_DIR=<libtorrent source>/include")
endif()

if(NOT NODESTONE_LIBTORRENT_LIBRARY AND NODESTONE_LIBTORRENT_ROOT)
    unset(NODESTONE_LIBTORRENT_LIBRARY CACHE)
    find_library(NODESTONE_LIBTORRENT_LIBRARY
        NAMES torrent-rasterbar libtorrent-rasterbar
        HINTS "${NODESTONE_LIBTORRENT_ROOT}"
        PATH_SUFFIXES lib lib64 bin
        NO_DEFAULT_PATH)
    if(NOT NODESTONE_LIBTORRENT_LIBRARY)
        find_library(NODESTONE_LIBTORRENT_LIBRARY NAMES torrent-rasterbar libtorrent-rasterbar)
    endif()
endif()
if(NOT NODESTONE_LIBTORRENT_LIBRARY)
    message(FATAL_ERROR "libtorrent library not found under ${NODESTONE_LIBTORRENT_ROOT}")
endif()

# libtorrent's headers include `<libtorrent/aux_/try_signal.hpp>` when built with
# its bundled try_signal; keep that dependency discoverable from the same root.
set(NODESTONE_LIBTORRENT_DEPS_DIR "${NODESTONE_LIBTORRENT_INCLUDE_DIR}/../deps" CACHE PATH
    "libtorrent's deps/ directory (try_signal, asio-gnutls)")
if(NOT EXISTS "${NODESTONE_LIBTORRENT_DEPS_DIR}/try_signal")
    set(NODESTONE_LIBTORRENT_DEPS_DIR "")
endif()

message(STATUS "libtorrent headers : ${NODESTONE_LIBTORRENT_INCLUDE_DIR}")
message(STATUS "libtorrent library : ${NODESTONE_LIBTORRENT_LIBRARY}")

# Where libtorrent's runtime DLL lives. The bindings' smoke tests launch a JVM or
# the .NET host with this directory on PATH, because neither loader searches the
# MinGW directories the SDK links against. The import library and the DLL are
# normally siblings; when they are not, the build tree's own output directory is
# the fallback.
get_filename_component(NODESTONE_LIBTORRENT_RUNTIME_DIR
    "${NODESTONE_LIBTORRENT_LIBRARY}" DIRECTORY)
set(NODESTONE_LIBTORRENT_RUNTIME_DIR "${NODESTONE_LIBTORRENT_RUNTIME_DIR}" CACHE PATH
    "Directory containing libtorrent's runtime library, put on PATH by the binding smoke tests")

# Boost is required, not incidental: libtorrent's public headers use Boost.Asio
# types, and the SDK's own HTTP client is built on Boost.Beast. Only the headers
# are needed (Beast is header-only), and they are normally already on the
# compiler's default search path (MSYS2/Homebrew/system).
#
# Looked up in CONFIG mode only: CMake 3.30 removed the FindBoost module
# (policy CMP0167), and modern Boost ships BoostConfig.cmake. Failing loudly
# here is the right outcome — without Beast the SDK cannot fetch a manifest.
find_package(Boost CONFIG REQUIRED)

# ---------------------------------------------------------------------------
# libtorrent must come from the NodeStoneDev/libtorrent-ns fork.
#
# The SDK does not merely *benefit* from the fork's NCP extensions, it does not
# compile without them: src/torrent_engine.cpp calls torrent_info::ns_file_paths()
# and ns_schemes() unconditionally and passes settings_pack::ns_source_filter to
# the session. So the check below is a hard requirement, not a hint, and a
# failure is FATAL_ERROR rather than a warning. Reporting "it builds but is
# slower" used to be accurate for an older, smaller patch; it has not been true
# since the SDK started reading the file tree's raw paths.
#
# Two probes, because the two things the SDK needs arrived at different times:
#   * has_ns_metadata()/ns_*() on torrent_info -- the original web-seed support.
#   * settings_pack::ns_source_filter         -- lets a caller pin the origin or
#                                                the mirrors. A build from the
#                                                old in-tree patch snapshot has
#                                                the first and not the second,
#                                                and used to pass this check
#                                                while failing to compile.
# Probing both means the error message names the actual problem: a stock
# libtorrent, or a stale patched one.
# ---------------------------------------------------------------------------

include(CheckCXXSourceCompiles)

# libtorrent's public headers refuse to compile without the same definitions the
# SDK target uses (config.hpp errors out if TORRENT_USE_RTC is set without an
# SSL backend), so the probe must see them too, along with the deps/ directory
# that supplies try_signal.
set(NODESTONE_LIBTORRENT_DEFINITIONS
    TORRENT_ABI_VERSION=2
    TORRENT_USE_OPENSSL
    TORRENT_SSL_PEERS
    TORRENT_USE_LIBCRYPTO
    TORRENT_USE_RTC=0
    BOOST_ASIO_ENABLE_CANCELIO
    BOOST_ASIO_HAS_STD_CHRONO
    BOOST_ASIO_NO_DEPRECATED
    BOOST_EXCEPTION_DISABLE
    OPENSSL_NO_SSL2
    OPENSSL_NO_SSL3
    OPENSSL_NO_TLS1
    OPENSSL_NO_TLS1_1
    OPENSSL_NO_DTLS1)

# Boost.Asio picks its thread backend at compile time: config.hpp turns
# _POSIX_THREADS into BOOST_ASIO_HAS_PTHREADS, and detail/thread.hpp then aliases
# detail::thread to posix_thread instead of win_thread. On mingw-w64
# _POSIX_THREADS is not a predefined macro -- it comes from pthread_unistd.h,
# reached through <pthread.h> -- so the choice depends on include order within
# each translation unit. The two backends are distinct types that happen to have
# identical size, so mixing them links cleanly and then corrupts the heap when a
# thread created through one is joined through the other (0xC0000005 at thread
# exit).
#
# libtorrent-ns pins this in its own CMake as a PUBLIC definition
# (405eed1a8), but the SDK links the archive by path rather than through that
# target, so the usage requirement never reaches this tree. Pin it here too; the
# SDK compiles its own asio code (src/http.cpp) and must land on the same
# backend as the archive it links against.
if(WIN32 AND NOT MSVC)
    list(APPEND NODESTONE_LIBTORRENT_DEFINITIONS BOOST_ASIO_HAS_PTHREADS=1)
endif()

# The libtorrent feature switches, as macros.
#
# These must match how the libtorrent archive was compiled. Two of them are
# visible in the public headers -- TORRENT_DISABLE_LOGGING removes two pure
# virtuals from peer_connection_interface, TORRENT_USE_I2P removes members from
# peer_info and an enumerator from settings_pack::proxy_type -- so a library
# built with them and a translation unit compiled without them disagree about
# class layout. The SDK itself touches none of those types, which is exactly why
# the mismatch would survive testing and then bite a future change. Defining
# them here keeps the two sides in one place.
if(NODESTONE_TRIM_LIBTORRENT)
    list(APPEND NODESTONE_LIBTORRENT_DEFINITIONS
        TORRENT_DISABLE_LOGGING
        TORRENT_DISABLE_MUTABLE_TORRENTS
        TORRENT_DISABLE_SHARE_MODE
        TORRENT_DISABLE_STREAMING
        TORRENT_DISABLE_SUPERSEEDING
        TORRENT_USE_I2P=0
        TORRENT_HAVE_MMAP=0
        TORRENT_HAVE_MAP_VIEW_OF_FILE=0)
endif()

set(CMAKE_REQUIRED_INCLUDES
    "${NODESTONE_LIBTORRENT_INCLUDE_DIR}"
    "${NODESTONE_LIBTORRENT_DEPS_DIR}")
# libtorrent's public headers include <boost/...> directly, so the probe needs
# the same Boost include directories the real target gets. They are only
# implicit when Boost happens to live on the compiler's default search path
# (the MSYS2 mingw64 case); a Boost root passed through CMAKE_PREFIX_PATH is
# not, and the probe would then fail to compile and wrongly report that the
# patch is missing.
get_target_property(_ns_boost_includes Boost::headers INTERFACE_INCLUDE_DIRECTORIES)
if(_ns_boost_includes)
    list(APPEND CMAKE_REQUIRED_INCLUDES ${_ns_boost_includes})
endif()
# CMAKE_REQUIRED_DEFINITIONS wants compiler flags, i.e. an explicit -D prefix.
set(_ns_probe_definitions "")
foreach(_ns_def IN LISTS NODESTONE_LIBTORRENT_DEFINITIONS)
    list(APPEND _ns_probe_definitions "-D${_ns_def}")
endforeach()
set(CMAKE_REQUIRED_DEFINITIONS ${_ns_probe_definitions})
if(WIN32)
    # Boost.Asio drags in Winsock even for a header-only probe.
    set(CMAKE_REQUIRED_LIBRARIES ws2_32)
endif()
check_cxx_source_compiles([[
#include <libtorrent/torrent_info.hpp>
int main() {
    libtorrent::torrent_info const* ti = nullptr;
    if (ti) {
        auto const& s = ti->ns_schemes();
        auto const& m = ti->ns_mirrors();
        auto const& p = ti->ns_file_paths();
        (void)s; (void)m; (void)p;
        (void)ti->has_ns_metadata();
    }
    return 0;
}
]] NODESTONE_LIBTORRENT_HAS_NS_METADATA)

if(NODESTONE_LIBTORRENT_HAS_NS_METADATA)
    # Second probe, in its own translation unit: ns_source_filter lives in
    # settings_pack.hpp, which torrent_info.hpp does not include.
    #
    # This one must stay compile-only. Merely *naming* the enumerator needs no
    # symbol, but constructing a settings_pack or calling set_int() would need
    # the library to be linked into the probe, and settings_pack has
    # out-of-line members (its vtable, set_int()). check_cxx_source_compiles()
    # links, so an ODR use here fails with "undefined reference to vtable for
    # libtorrent::settings_pack" even when the header is perfectly good. The
    # enum value is a compile-time constant, so referencing it that way is
    # exactly the check we want and nothing else.
    check_cxx_source_compiles([[
#include <libtorrent/settings_pack.hpp>
int main() {
    int const filter = int(libtorrent::settings_pack::ns_source_filter);
    return filter < 0 ? 1 : 0;
}
]] NODESTONE_LIBTORRENT_HAS_NS_SOURCE_FILTER)

    # Since 0.4: the web-seed switch cost. Same trick, one enum value.
    check_cxx_source_compiles([[
#include <libtorrent/settings_pack.hpp>
int main() {
    int const timeout = int(libtorrent::settings_pack::ns_web_seed_stall_timeout);
    int const dwell = int(libtorrent::settings_pack::ns_web_seed_dwell);
    return (timeout < 0 || dwell < 0) ? 1 : 0;
}
]] NODESTONE_LIBTORRENT_HAS_NS_WEB_SEED_STALL)
endif()

unset(CMAKE_REQUIRED_INCLUDES)
unset(CMAKE_REQUIRED_DEFINITIONS)
unset(CMAKE_REQUIRED_LIBRARIES)

# One combined flag for anything downstream that wants it; the error message
# below distinguishes the cases.
if(NODESTONE_LIBTORRENT_HAS_NS_METADATA AND NODESTONE_LIBTORRENT_HAS_NS_SOURCE_FILTER
   AND NODESTONE_LIBTORRENT_HAS_NS_WEB_SEED_STALL)
    set(NODESTONE_LIBTORRENT_IS_PATCHED TRUE)
else()
    set(NODESTONE_LIBTORRENT_IS_PATCHED FALSE)
endif()

# Kept as one literal per message(): CMake re-wraps message text and renders
# every explicit newline as a paragraph break, so a sentence that trails off one
# argument and resumes in the next would be joined without even a space. The
# two-line command block is the one intentional newline; it comes out indented
# and readable because it starts a fresh wrapped paragraph.
set(_ns_lt_fix
    " Build libtorrent from the NodeStoneDev/libtorrent-ns fork (branch NS) at the commit recorded in cmake/libtorrent-ns.lock, then configure and build it as described in docs/building.md section 1:\n  git clone --branch NS https://github.com/NodeStoneDev/libtorrent-ns\n  git -C libtorrent-ns checkout <commit from cmake/libtorrent-ns.lock>\nFinally point NODESTONE_LIBTORRENT_ROOT (plus NODESTONE_LIBTORRENT_INCLUDE_DIR when pointing at a build tree) at that result. Background: docs/libtorrent-patch.md.")

if(NODESTONE_LIBTORRENT_IS_PATCHED)
    message(STATUS "libtorrent         : Nodestone NCP extensions detected (ns-schemes/ns-mirrors, ns_source_filter, web-seed switch cost)")
elseif(NODESTONE_LIBTORRENT_HAS_NS_METADATA AND NODESTONE_LIBTORRENT_HAS_NS_SOURCE_FILTER)
    message(FATAL_ERROR
        "The libtorrent headers at ${NODESTONE_LIBTORRENT_INCLUDE_DIR} carry the NCP web-seed metadata and settings_pack::ns_source_filter but not the web-seed switch-cost settings (ns_web_seed_stall_timeout/ns_web_seed_dwell), so they predate this SDK version. src/torrent_engine.cpp sets those unconditionally, because abandoning a stalled source is what keeps one slow mirror from stalling a whole torrent.${_ns_lt_fix}")
elseif(NODESTONE_LIBTORRENT_HAS_NS_METADATA)
    message(FATAL_ERROR
        "The libtorrent headers at ${NODESTONE_LIBTORRENT_INCLUDE_DIR} carry the Nodestone web-seed metadata (ns_schemes/ns_mirrors/ns_file_paths) but not settings_pack::ns_source_filter, so they predate the SDK's current requirement. src/torrent_engine.cpp sets that setting unconditionally and would not compile against them. A tree patched with the retired in-tree patch snapshot fails exactly this way.${_ns_lt_fix}")
else()
    message(FATAL_ERROR
        "The libtorrent headers at ${NODESTONE_LIBTORRENT_INCLUDE_DIR} do not carry the Nodestone NCP extensions, so this is a stock (or otherwise unpatched) libtorrent. The SDK cannot use it: src/torrent_engine.cpp calls torrent_info::ns_file_paths() and ns_schemes() unconditionally, and a stock libtorrent has neither, so linking would fail anyway. It would also never fetch a Nodestone torrent's HTTP web seeds, which is where the bandwidth comes from.${_ns_lt_fix}")
endif()

# ---------------------------------------------------------------------------
# The SDK target
# ---------------------------------------------------------------------------

set(NODESTONE_SOURCES
    src/util.cpp
    src/url.cpp
    src/minisign.cpp
    src/http.cpp
    src/inflate.cpp
    src/manifest.cpp
    src/minecraft_metadata.cpp
    src/store.cpp
    src/net_cost.cpp
    src/torrent_engine.cpp
    src/client.cpp
    src/c_api.cpp)

set(NODESTONE_PUBLIC_HEADERS
    include/nodestone/export.h
    include/nodestone/defaults.h
    include/nodestone/types.h
    include/nodestone/client.h
    include/nodestone/c_api.h
    # Generated, not in the source tree: export.h includes it, so it is part of
    # the installed public header set and must be listed here.
    "${NODESTONE_GENERATED_INCLUDE_DIR}/nodestone/nodestone_version.h")

if(NODESTONE_BUILD_SHARED)
    add_library(nodestone SHARED ${NODESTONE_SOURCES})
    target_compile_definitions(nodestone PRIVATE NODESTONE_BUILDING)
else()
    add_library(nodestone STATIC ${NODESTONE_SOURCES})
    # Consumers of a static build must define NODESTONE_STATIC as well; the
    # definition is propagated through the interface target below.
    target_compile_definitions(nodestone PUBLIC NODESTONE_STATIC)
endif()

add_library(Nodestone::SDK ALIAS nodestone)

# The alias above only exists in the build tree. Export the same name so that
# `find_package(NodestoneSDK CONFIG)` consumers can link `Nodestone::SDK`
# instead of the internal target name.
set_target_properties(nodestone PROPERTIES EXPORT_NAME SDK)

target_include_directories(nodestone
    PUBLIC
        $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>
        $<BUILD_INTERFACE:${NODESTONE_GENERATED_INCLUDE_DIR}>
        $<INSTALL_INTERFACE:${CMAKE_INSTALL_INCLUDEDIR}>
    PRIVATE
        ${CMAKE_CURRENT_SOURCE_DIR}/src
        ${CMAKE_CURRENT_SOURCE_DIR}/third_party
        ${NODESTONE_LIBTORRENT_INCLUDE_DIR}
        ${NODESTONE_LIBTORRENT_DEPS_DIR})

# libtorrent's public headers require these to be visible to consumers too, so
# they are PUBLIC rather than PRIVATE.
target_compile_definitions(nodestone PUBLIC ${NODESTONE_LIBTORRENT_DEFINITIONS})
if(WIN32)
    target_compile_definitions(nodestone PUBLIC
        WIN32_LEAN_AND_MEAN _WIN32_WINNT=0x0A00 NOMINMAX)
endif()

target_link_libraries(nodestone
    PRIVATE
        # libtorrent comes first on purpose. When it is a static archive (the
        # release build links it into nodestone.dll so the bundle carries one
        # fewer DLL), `ld` resolves archives strictly left to right: every symbol
        # libtorrent.a still needs -- SSL_get_SSL_CTX, SSL_CTX_set_cert_store,
        # SSL_shutdown, AcceptEx, CancelMibChangeNotify2 -- must be provided by a
        # *later* archive, or the link fails with "undefined reference" even
        # though the symbol is exported by a library already on the command line.
        # Listing the consumers before their providers is the correct order for
        # both the static and the shared case, so the two builds share one list.
        ${NODESTONE_LIBTORRENT_LIBRARY}
        OpenSSL::Crypto
        # Beast's TLS stream is a thin wrapper over OpenSSL's SSL_*, so the SSL
        # library is now a direct dependency and not just something libtorrent
        # happened to pull in.
        OpenSSL::SSL
        SQLite3::SQLite3
        # src/inflate.cpp decodes gzip/deflate response bodies; see the
        # find_package(ZLIB) block above for why this is not optional.
        ZLIB::ZLIB)
if(WIN32)
    # libtorrent's headers pull in Winsock through Boost.Asio; the SDK's own
    # translation units end up referencing WSAStartup/WSACleanup.
    # crypt32 is where CertOpenSystemStore lives: the TLS client imports the
    # certificates from the Windows ROOT store so that a machine without an
    # MSYS2 installation still verifies public CAs.
    # iphlpapi/mswsock are libtorrent's own (ip_notifier, AcceptEx); they were
    # only needed implicitly before, when libtorrent was a DLL that imported
    # them itself.
    #
    # bcrypt is the same story one layer down: OpenSSL's Windows RNG calls
    # BCryptGenRandom, and a shared libcrypto satisfied that from its own import
    # table. Statically linked, those references land in nodestone.dll and need a
    # provider here. It is cheap to always ask for -- bcrypt.dll is part of
    # Windows -- and leaving it out links against some builds of libcrypto.a and
    # fails on others, which is worse than the unconditional flag.
    target_link_libraries(nodestone PRIVATE ws2_32 crypt32 iphlpapi mswsock bcrypt ole32 oleaut32
        advapi32)
endif()
if(APPLE)
    # libtorrent's ip_change_notifier on macOS is built on SystemConfiguration
    # and CoreFoundation. They reach the static archive through its CMake link
    # interface, which is lost when the archive is linked by file path, so the
    # frameworks have to be named here too.
    target_link_libraries(nodestone PRIVATE
        "-framework CoreFoundation" "-framework SystemConfiguration")
endif()
target_link_libraries(nodestone PRIVATE Boost::headers)

if(MSVC)
    target_compile_options(nodestone PRIVATE /W4 /permissive- /utf-8)
    if(NODESTONE_WARNINGS_AS_ERRORS)
        target_compile_options(nodestone PRIVATE /WX)
    endif()
else()
    target_compile_options(nodestone PRIVATE -Wall -Wextra)
    if(NODESTONE_WARNINGS_AS_ERRORS)
        target_compile_options(nodestone PRIVATE -Werror)
    endif()
endif()

set_target_properties(nodestone PROPERTIES
    OUTPUT_NAME "nodestone"
    VERSION ${PROJECT_VERSION}
    SOVERSION ${PROJECT_VERSION_MAJOR}
    CXX_VISIBILITY_PRESET hidden
    VISIBILITY_INLINES_HIDDEN ON)

# MinGW would otherwise name the DLL `libnodestone.dll`. The .NET binding
# P/Invokes the bare name `nodestone`, so drop the `lib` prefix on Windows to
# produce `nodestone.dll` and match what [DllImport("nodestone")] looks for.
if(WIN32)
    set_target_properties(nodestone PROPERTIES PREFIX "")
endif()

# On macOS the dylib is loaded from wherever the consumer places it next to
# its own binary, so its install name is @rpath/libnodestone.0.dylib (same
# versioned symlink layout as the Linux SONAME: libnodestone.0.4.0.dylib,
# libnodestone.0.dylib, libnodestone.dylib). The build tree additionally gets
# an rpath to the build directory so the tests link and run against the
# freshly built library without an install step.
if(APPLE)
    set_target_properties(nodestone PROPERTIES
        INSTALL_NAME_DIR "@rpath"
        MACOSX_RPATH ON)
endif()

# ---------------------------------------------------------------------------
# Installation
# ---------------------------------------------------------------------------

install(TARGETS nodestone
    EXPORT NodestoneSDKTargets
    RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR}
    LIBRARY DESTINATION ${CMAKE_INSTALL_LIBDIR}
    ARCHIVE DESTINATION ${CMAKE_INSTALL_LIBDIR})

install(FILES ${NODESTONE_PUBLIC_HEADERS}
    DESTINATION ${CMAKE_INSTALL_INCLUDEDIR}/nodestone)

install(EXPORT NodestoneSDKTargets
    NAMESPACE Nodestone::
    DESTINATION ${CMAKE_INSTALL_LIBDIR}/cmake/NodestoneSDK)

include(CMakePackageConfigHelpers)
configure_package_config_file(
    cmake/NodestoneSDKConfig.cmake.in
    ${CMAKE_CURRENT_BINARY_DIR}/NodestoneSDKConfig.cmake
    INSTALL_DESTINATION ${CMAKE_INSTALL_LIBDIR}/cmake/NodestoneSDK)
write_basic_package_version_file(
    ${CMAKE_CURRENT_BINARY_DIR}/NodestoneSDKConfigVersion.cmake
    VERSION ${PROJECT_VERSION}
    COMPATIBILITY SameMajorVersion)
install(FILES
    ${CMAKE_CURRENT_BINARY_DIR}/NodestoneSDKConfig.cmake
    ${CMAKE_CURRENT_BINARY_DIR}/NodestoneSDKConfigVersion.cmake
    DESTINATION ${CMAKE_INSTALL_LIBDIR}/cmake/NodestoneSDK)

# ---------------------------------------------------------------------------
# Tests and bindings
# ---------------------------------------------------------------------------

if(NODESTONE_BUILD_TESTS)
    enable_testing()
    add_subdirectory(tests)
endif()

if(NODESTONE_BUILD_BINDINGS)
    add_subdirectory(bindings)
endif()
