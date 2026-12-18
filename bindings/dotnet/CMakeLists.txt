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

# Build the smoke tests too when they exist: they are the cheapest end-to-end
# check that the binding still compiles against the current public surface.
#
#   Nodestone.Sdk.Smoke          no network, no fixtures: proves the assembly
#                                loads, a client is created, disposed twice.
#   Nodestone.Sdk.SeedingSmoke   drives the whole seeding surface against the
#                                checked-in fixture in bindings/test-fixtures.
#
# Canonical fixture path: the natural spelling carries a ".." segment, and a
# path libtorrent cannot resolve makes seeding silently fail to re-check the
# payload (see bindings/test-fixtures/seeding/README.md).
file(REAL_PATH "${CMAKE_CURRENT_SOURCE_DIR}/../test-fixtures/seeding"
    _nodestone_seeding_fixture)

# Whether the SDK provides a loadable native library at all. A generator
# expression naming a target that does not exist breaks the configure, so this
# is decided once, here, rather than inside the loop.
set(_nodestone_native_dll_dir "")
if(TARGET nodestone5)
    get_target_property(_nodestone_sdk_type nodestone5 TYPE)
    if(_nodestone_sdk_type STREQUAL "SHARED_LIBRARY")
        set(_nodestone_native_dll_dir "$<TARGET_FILE_DIR:nodestone5>")
    endif()
elseif(DEFINED NODESTONE_NATIVE_DIR AND NOT "${NODESTONE_NATIVE_DIR}" STREQUAL "")
    # Cargo builds nodestone5 without a CMake target; accept an explicit directory.
    set(_nodestone_native_dll_dir "${NODESTONE_NATIVE_DIR}")
endif()

foreach(_nodestone_dotnet_smoke
        "Nodestone.Sdk.Smoke;nodestone_dotnet_smoke;nodestone.dotnet.smoke"
        "Nodestone.Sdk.SeedingSmoke;nodestone_dotnet_seeding_smoke;nodestone.dotnet.seeding")
    list(GET _nodestone_dotnet_smoke 0 _smoke_dir)
    list(GET _nodestone_dotnet_smoke 1 _smoke_target)
    list(GET _nodestone_dotnet_smoke 2 _smoke_test_name)

    set(_smoke_project
        "${CMAKE_CURRENT_SOURCE_DIR}/${_smoke_dir}/${_smoke_dir}.csproj")
    if(NOT EXISTS "${_smoke_project}")
        continue()
    endif()

    # Pass the native directory through so the csproj can copy nodestone5.dll next
    # to the assembly — which is where the loader looks first. Undefined, the
    # csproj copies nothing and the assembly resolves it the ordinary way.
    set(_nodestone_native_prop "")
    if(_nodestone_native_dll_dir)
        set(_nodestone_native_prop
            "-p:NODESTONE_NATIVE_DIR=${_nodestone_native_dll_dir}")
    endif()

    add_custom_target("${_smoke_target}"
        COMMAND "${DOTNET_EXECUTABLE}" build "${_smoke_project}"
                --configuration "${NODESTONE_DOTNET_CONFIGURATION}"
                "-p:NodestoneSdkVersion=${PROJECT_VERSION}"
                ${_nodestone_native_prop}
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
        COMMENT "Building ${_smoke_dir}"
        VERBATIM
        USES_TERMINAL)
    add_dependencies("${_smoke_target}" nodestone_dotnet)

    if(NOT _nodestone_native_dll_dir)
        continue()
    endif()

    # Locate the built assembly without hardcoding a target framework: read the
    # one the csproj declares, so bumping it is a one-line change.
    file(READ "${_smoke_project}" _smoke_csproj)
    string(REGEX MATCH "<TargetFramework>([^<]+)</TargetFramework>"
        _smoke_tfm_match "${_smoke_csproj}")
    set(_smoke_tfm "${CMAKE_MATCH_1}")
    if(NOT _smoke_tfm)
        message(WARNING "Nodestone .NET binding: ${_smoke_dir} declares no "
                        "TargetFramework; its CTest entry is not registered.")
        continue()
    endif()

    # nodestone5.dll must be findable at run time, and so must *its* dependencies:
    # libtorrent is a separate DLL that neither the .NET host nor the Windows
    # loader finds on its own. Both directories go on PATH.
    add_test(NAME "${_smoke_test_name}"
        COMMAND "${CMAKE_COMMAND}" -E env
                "PATH=${_nodestone_native_dll_dir};${NODESTONE_LIBTORRENT_RUNTIME_DIR};$ENV{PATH}"
                "${DOTNET_EXECUTABLE}"
                "${CMAKE_CURRENT_SOURCE_DIR}/${_smoke_dir}/bin/${NODESTONE_DOTNET_CONFIGURATION}/${_smoke_tfm}/${_smoke_dir}.dll"
                "${_nodestone_seeding_fixture}")
    set_tests_properties("${_smoke_test_name}" PROPERTIES
        TIMEOUT 300
        LABELS "binding;dotnet")
endforeach()

# Both targets are custom targets, so they never participate in `all` and a
# missing .NET SDK can never break the C++ build. State that explicitly in case a
# future CMake default changes.
set_target_properties(nodestone_dotnet PROPERTIES EXCLUDE_FROM_ALL TRUE)
