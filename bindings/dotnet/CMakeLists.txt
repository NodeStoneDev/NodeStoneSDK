#
# Nodestone Client SDK — .NET binding build rules.
# Copyright (c) Nodestone contributors
# SPDX-License-Identifier: Apache-2.0
#
# The managed binding is built by the .NET SDK, not by CMake. This file only
# wires it into the CMake build so that a developer who already runs
# `cmake --build` also gets a way to build the binding, without making the .NET
# SDK a configure-time requirement for everyone else.
#
# Rules obeyed here:
#   - `dotnet` is looked up, never required. A machine without the .NET SDK can
#     still configure and build the C++ SDK.
#   - the target is EXCLUDE_FROM_ALL, so a plain `cmake --build .` does not run
#     it; `cmake --build . --target nodestone_dotnet` does.
#   - nothing here runs at configure time beyond find_program().

if(NOT NODESTONE_BUILD_SHARED)
    # The managed binding binds the shared library's C ABI; a static build has no
    # import library to load at runtime, so the hint below would be misleading.
    message(STATUS "Nodestone .NET binding: static SDK build, the managed assembly will "
                   "need an explicitly supplied nodestone shared library")
endif()

# Say up front how the managed assembly is produced, whether or not this machine
# can produce it right now.
message(STATUS "Nodestone .NET binding: the managed assembly is built with `dotnet build` "
               "(bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj)")

find_program(DOTNET_EXECUTABLE dotnet)

if(NOT DOTNET_EXECUTABLE)
    message(STATUS "Nodestone .NET binding: `dotnet` not found — skipped. "
                   "Install the .NET SDK and run `dotnet build` in "
                   "bindings/dotnet/Nodestone.Sdk to build the binding.")
    return()
endif()

message(STATUS "Nodestone .NET binding: built with `dotnet build` using ${DOTNET_EXECUTABLE}")

set(NODESTONE_DOTNET_SOURCE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/Nodestone.Sdk")
set(NODESTONE_DOTNET_PROJECT "${NODESTONE_DOTNET_SOURCE_DIR}/Nodestone.Sdk.csproj")

if(NOT EXISTS "${NODESTONE_DOTNET_PROJECT}")
    message(WARNING "Nodestone .NET binding: ${NODESTONE_DOTNET_PROJECT} is missing; "
                    "the nodestone_dotnet target is not available.")
    return()
endif()

# `dotnet build` without -c honours the csproj's default (Debug). Give it the
# same configuration CMake is building so a Release SDK build produces a Release
# assembly, and pass the native library's location through so the smoke test can
# copy it next to the managed output.
set(NODESTONE_DOTNET_CONFIGURATION "Debug")
if(CMAKE_BUILD_TYPE)
    string(TOUPPER "${CMAKE_BUILD_TYPE}" _nodestone_build_type)
    if(_nodestone_build_type STREQUAL "RELEASE" OR
       _nodestone_build_type STREQUAL "RELWITHDEBINFO" OR
       _nodestone_build_type STREQUAL "MINSIZEREL")
        set(NODESTONE_DOTNET_CONFIGURATION "Release")
    endif()
endif()

add_custom_target(nodestone_dotnet
    COMMAND "${DOTNET_EXECUTABLE}" build "${NODESTONE_DOTNET_PROJECT}"
            --configuration "${NODESTONE_DOTNET_CONFIGURATION}"
            "-p:NodestoneSdkVersion=${PROJECT_VERSION}"
    WORKING_DIRECTORY "${NODESTONE_DOTNET_SOURCE_DIR}"
    COMMENT "Building the Nodestone .NET binding (${NODESTONE_DOTNET_CONFIGURATION}, SDK ${PROJECT_VERSION})"
    VERBATIM
    USES_TERMINAL)

# Build the smoke test too when it exists: it is the cheapest end-to-end check
# that the binding still compiles against the current public surface.
set(NODESTONE_DOTNET_SMOKE_PROJECT
    "${CMAKE_CURRENT_SOURCE_DIR}/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj")
if(EXISTS "${NODESTONE_DOTNET_SMOKE_PROJECT}")
    add_custom_target(nodestone_dotnet_smoke
        COMMAND "${DOTNET_EXECUTABLE}" build "${NODESTONE_DOTNET_SMOKE_PROJECT}"
                --configuration "${NODESTONE_DOTNET_CONFIGURATION}"
                "-p:NodestoneSdkVersion=${PROJECT_VERSION}"
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
        COMMENT "Building the Nodestone .NET binding smoke test"
        VERBATIM
        USES_TERMINAL)
    add_dependencies(nodestone_dotnet_smoke nodestone_dotnet)
endif()

# Both targets are custom targets, so they never participate in `all` and a
# missing .NET SDK can never break the C++ build. State that explicitly in case a
# future CMake default changes.
set_target_properties(nodestone_dotnet PROPERTIES EXCLUDE_FROM_ALL TRUE)
