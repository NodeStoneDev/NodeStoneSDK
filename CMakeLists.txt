#
# Nodestone Client SDK — build script.
# Copyright (c) Nodestone contributors
# SPDX-License-Identifier: Apache-2.0
#
# The SDK is self-contained except for four third-party dependencies:
#
#   libtorrent   a Nodestone-patched libtorrent-rasterbar build (see
#                docs/libtorrent-patch.md). A stock libtorrent will compile
#                against this SDK but will not be able to use the
#                `ns-schemes` / `ns-mirrors` web seeds inside a Nodestone
#                torrent, so it would fall back to peers only.
#   OpenSSL      SHA-256 and Ed25519 + BLAKE2b, used for manifest signature
#                verification and for content addressing.
#   libcurl      HTTP. The manifest, .torrent files and mirror probing all go
#                through it.
#   SQLite       the `nsci_cache` index.
#
# nlohmann/json is vendored under third_party/, so the build works offline.
#
# Typical Windows/MSYS2 invocation (see docs/building.md):
#
#   cmake -S . -B build -G Ninja
#         -DCMAKE_BUILD_TYPE=Release
#         -DCMAKE_PREFIX_PATH="C:/msys64/mingw64"
#         -DOPENSSL_ROOT_DIR="C:/msys64/mingw64"
#         -DNODESTONE_LIBTORRENT_ROOT="C:/build/lt-base"
#

cmake_minimum_required(VERSION 3.20)

project(NodestoneSDK
    VERSION 0.2.0
    DESCRIPTION "Nodestone Compass Protocol (NCP) client SDK for Minecraft launchers"
    LANGUAGES CXX)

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

find_package(OpenSSL REQUIRED)
find_package(CURL REQUIRED)
find_package(SQLite3 REQUIRED)
# SQLite3::SQLite3 exists only in CMake >= 4.3 (the rewritten FindSQLite3).
# Older CMake (e.g. Ubuntu runners ship 3.22/3.28) provides only the
# deprecated SQLite::SQLite3 target, so bridge it for portability.
if(NOT TARGET SQLite3::SQLite3 AND TARGET SQLite::SQLite3)
    add_library(SQLite3::SQLite3 ALIAS SQLite::SQLite3)
endif()

# libtorrent: the caller points at a build tree (or an install prefix).
#
# A libtorrent *build tree* (as produced by `cmake -B build` on the source) has
# the library at the top level but keeps its headers in the source directory,
# so both locations are searched and either can be overridden explicitly.
set(NODESTONE_LIBTORRENT_ROOT "" CACHE PATH
    "Directory containing libtorrent-rasterbar (build tree or install prefix)")
set(NODESTONE_LIBTORRENT_INCLUDE_DIR "" CACHE PATH
    "Directory containing libtorrent/session.hpp (override for build trees)")
set(NODESTONE_LIBTORRENT_LIBRARY "" CACHE FILEPATH
    "The libtorrent-rasterbar library to link against")

if(NOT NODESTONE_LIBTORRENT_ROOT AND NOT NODESTONE_LIBTORRENT_LIBRARY)
    message(FATAL_ERROR
        "NODESTONE_LIBTORRENT_ROOT is required.\n"
        "Point it at a libtorrent build or install prefix, e.g.\n"
        "  -DNODESTONE_LIBTORRENT_ROOT=C:/build/lt-base\n"
        "See docs/libtorrent-patch.md for how that build is produced.")
endif()

if(NOT NODESTONE_LIBTORRENT_INCLUDE_DIR AND NODESTONE_LIBTORRENT_ROOT)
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

# Boost is a libtorrent implementation detail, but its headers must be on the
# include path because libtorrent's public headers use Boost.Asio types.
#
# Only the headers matter, and they are normally already on the compiler's
# default search path (MSYS2/Homebrew/system). Boost is therefore looked up in
# CONFIG mode only: CMake 3.30 removed the FindBoost module (policy CMP0167),
# and a missing Boost package must not fail the build because the compiler may
# well find the headers on its own.
find_package(Boost CONFIG QUIET)

# ---------------------------------------------------------------------------
# The Nodestone patch is what makes a *stock* libtorrent able to serve
# Nodestone torrents at all. Detect it so users get a clear warning instead of
# a torrent that silently downloads nothing.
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

set(CMAKE_REQUIRED_INCLUDES
    "${NODESTONE_LIBTORRENT_INCLUDE_DIR}"
    "${NODESTONE_LIBTORRENT_DEPS_DIR}")
# libtorrent's public headers include <boost/...> directly, so the probe needs
# the same Boost include directories the real target gets. They are only
# implicit when Boost happens to live on the compiler's default search path
# (the MSYS2 mingw64 case); a Boost root passed through CMAKE_PREFIX_PATH is
# not, and the probe would then fail to compile and wrongly report that the
# patch is missing.
if(TARGET Boost::headers)
    get_target_property(_ns_boost_includes Boost::headers INTERFACE_INCLUDE_DIRECTORIES)
    if(_ns_boost_includes)
        list(APPEND CMAKE_REQUIRED_INCLUDES ${_ns_boost_includes})
    endif()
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
]] NODESTONE_LIBTORRENT_IS_PATCHED)
unset(CMAKE_REQUIRED_INCLUDES)
unset(CMAKE_REQUIRED_DEFINITIONS)
unset(CMAKE_REQUIRED_LIBRARIES)

if(NODESTONE_LIBTORRENT_IS_PATCHED)
    message(STATUS "libtorrent         : Nodestone patch detected (ns-schemes/ns-mirrors supported)")
else()
    message(WARNING
        "The libtorrent at ${NODESTONE_LIBTORRENT_ROOT} does not carry the Nodestone "
        "patch.\n"
        "The SDK will build, but Nodestone torrents will only be reachable through "
        "BitTorrent peers, never through their HTTP web seeds — which is where the "
        "bandwidth comes from.\n"
        "Apply cmake/patches/libtorrent-nodestone-webseed.patch and rebuild, then set "
        "NODESTONE_LIBTORRENT_ROOT to that build. See docs/libtorrent-patch.md.")
endif()

# ---------------------------------------------------------------------------
# The SDK target
# ---------------------------------------------------------------------------

set(NODESTONE_SOURCES
    src/util.cpp
    src/url.cpp
    src/minisign.cpp
    src/http.cpp
    src/manifest.cpp
    src/store.cpp
    src/torrent_engine.cpp
    src/client.cpp
    src/c_api.cpp)

set(NODESTONE_PUBLIC_HEADERS
    include/nodestone/export.h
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
        OpenSSL::Crypto
        CURL::libcurl
        SQLite3::SQLite3
        ${NODESTONE_LIBTORRENT_LIBRARY})
if(WIN32)
    # libtorrent's headers pull in Winsock through Boost.Asio; the SDK's own
    # translation units end up referencing WSAStartup/WSACleanup.
    target_link_libraries(nodestone PRIVATE ws2_32)
endif()
if(TARGET Boost::headers)
    target_link_libraries(nodestone PRIVATE Boost::headers)
endif()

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
