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
