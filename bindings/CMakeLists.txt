#
# Nodestone Client SDK — language bindings.
# Copyright (c) Nodestone contributors
# SPDX-License-Identifier: Apache-2.0
#
# The bindings are thin wrappers over the C ABI in include/nodestone/c_api.h,
# so they deliberately live outside the SDK target: nothing here is required to
# use the SDK from C or C++.
#
# Each binding is optional and detected independently. A machine without a JDK
# still gets a build, and a machine without the .NET SDK still gets a build;
# missing toolchains are reported as a status line rather than a configure
# error. That keeps `cmake -S . -B build` working on a plain CI runner.
#
# Every subdirectory is included only if its own CMakeLists.txt exists and its
# toolchain was found, so a checkout that ships only some of the bindings, or a
# machine that only has some of the toolchains, configures cleanly.
#

# --- build-tree path shape -------------------------------------------------
#
# The test commands below hand the loader absolute paths. Configured from an
# MSYS2 shell with a POSIX build directory, CMake records `/c/Users/...` and
# every generated path inherits it: `System.load()` rejects that form outright
# and the .NET host fails with 0x8007007E, so four green tests look like a
# broken binding. Nothing in the build can repair the recorded root, so say
# what happened instead of leaving it to be rediscovered.
if(WIN32 AND CMAKE_CURRENT_BINARY_DIR MATCHES "^/[A-Za-z]/")
    message(WARNING
        "This build tree was configured with a POSIX path "
        "(${CMAKE_CURRENT_BINARY_DIR}). The Java and .NET test entries pass "
        "absolute paths to the loader and will fail; reconfigure from a "
        "drive-letter path (cmake -S C:/... -B C:/.../build) to run them.")
endif()

# --- Java (JNI) ------------------------------------------------------------
if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/java/CMakeLists.txt")
    find_package(JNI QUIET)
    if(JNI_FOUND)
        message(STATUS "binding 'java'     : enabled")
        add_subdirectory(java)
    else()
        message(STATUS "binding 'java'     : skipped (no JDK / JNI headers found)")
    endif()
else()
    message(STATUS "binding 'java'     : not present, skipped")
endif()

# --- .NET ------------------------------------------------------------------
# The .NET binding is built by `dotnet build`, not by CMake; its
# CMakeLists.txt only adds convenience targets and looks for `dotnet` itself.
if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/dotnet/CMakeLists.txt")
    message(STATUS "binding 'dotnet'   : enabled")
    add_subdirectory(dotnet)
else()
    message(STATUS "binding 'dotnet'   : not present, skipped")
endif()
