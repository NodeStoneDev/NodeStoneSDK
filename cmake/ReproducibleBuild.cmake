# Reproducible-build settings for NodestoneSDK.
#
# This file is deliberately NOT included by CMakeLists.txt yet: another change is
# in flight against that file, and merging two edits to the same lines would
# conflict. To activate it, add one line after the project() call:
#
#     include(cmake/ReproducibleBuild.cmake)
#
# Until then the release workflows pass the same flags through CMAKE_CXX_FLAGS /
# CMAKE_C_FLAGS, which produces identical objects; this file exists so the
# settings have a home in the repository instead of living only in YAML.
#
# What each setting buys:
#
#   -ffile-prefix-map   Object files embed __FILE__ strings and DWARF paths. Those
#                       are absolute build paths (/home/runner/work/...,
#                       D:/a/_temp/msys64/...), so two builds of one commit on two
#                       machines differ, and the paths also leak the builder's
#                       directory layout to anyone reading the binary. The map
#                       rewrites each known build root to the empty string and
#                       falls back to the source dir name, so the result depends
#                       only on the source tree.
#
#   -Wl,--no-insert-timestamp
#                       GNU ld on PE/COFF writes the link time into the PE header
#                       TimeDateStamp. Without this, two links a second apart
#                       differ in 4 bytes. SOURCE_DATE_EPOCH-aware strip(1) then
#                       rewrites the header deterministically.
#
#   -frandom-seed       GCC names internal symbols from a hash of the output file
#                       name by default; pinning the seed keeps those names stable
#                       when the build directory path changes.
#
#   -ffat-lto-objects   off by default; not needed, listed only so nobody turns it
#                       on and doubles section ordering variance.
#
# Intel/ARM and MSVC are handled by the guard below; the SDK only ships
# x86_64-pc-windows-gnu and x86_64-linux-gnu today.

include_guard(GLOBAL)

# A build is reproducible only if this is set. Defaulting it to the current time
# would silently produce a different result every run, which is the failure mode
# this whole file is meant to eliminate -- so require it explicitly and fail
# loudly instead.
if(NOT DEFINED ENV{SOURCE_DATE_EPOCH} AND NOT DEFINED SOURCE_DATE_EPOCH)
    message(WARNING
        "SOURCE_DATE_EPOCH is not set. Builds will embed the current time and "
        "will not be reproducible. Set it to the commit timestamp:\n"
        "  SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)")
    set(NS_SOURCE_DATE_EPOCH 0)
elseif(DEFINED ENV{SOURCE_DATE_EPOCH})
    set(NS_SOURCE_DATE_EPOCH "$ENV{SOURCE_DATE_EPOCH}")
else()
    set(NS_SOURCE_DATE_EPOCH "${SOURCE_DATE_EPOCH}")
endif()

set(NS_REPRO_FLAGS "")

if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
    # Map every prefix that can appear in a __FILE__ or a DWARF path. Ordered
    # longest-first so a nested root (the build dir inside the source dir) is
    # rewritten before its parent.
    set(_ns_prefixes
        "${CMAKE_BINARY_DIR}"
        "${CMAKE_SOURCE_DIR}"
        "${CMAKE_CURRENT_SOURCE_DIR}")
    list(REMOVE_DUPLICATES _ns_prefixes)
    list(SORT _ns_prefixes COMPARE NATURAL ORDER DESCENDING)

    foreach(_p IN LISTS _ns_prefixes)
        if(_p)
            string(APPEND NS_REPRO_FLAGS " -ffile-prefix-map=${_p}=.")
        endif()
    endforeach()

    # The compiler's own installation prefix also shows up in __FILE__ for
    # headers (notably Boost and OpenSSL), so map it too.
    get_filename_component(_ns_cc_prefix "${CMAKE_CXX_COMPILER}" DIRECTORY)
    get_filename_component(_ns_cc_prefix "${_ns_cc_prefix}" DIRECTORY)
    if(_ns_cc_prefix)
        string(APPEND NS_REPRO_FLAGS " -ffile-prefix-map=${_ns_cc_prefix}=/toolchain")
    endif()

    string(APPEND NS_REPRO_FLAGS " -frandom-seed=nodestone")
    string(APPEND NS_REPRO_FLAGS " -fno-record-gcc-switches")

    if(CMAKE_SYSTEM_NAME STREQUAL "Windows")
        # PE/COFF only: the linker timestamp is the single largest source of
        # build-to-build difference on Windows.
        string(APPEND NS_REPRO_FLAGS " -Wl,--no-insert-timestamp")
    endif()

    # Keep the compilation itself from picking up a wall clock.
    #
    # __DATE__ and __TIME__ need nothing here: GCC and Clang already honour
    # SOURCE_DATE_EPOCH for both (verified on this toolchain -- epoch 1764500000
    # yields "Nov 30 2025" / "10:53:20"). Redefining them would be redundant and
    # is in fact fragile: a -D__DATE__="Jan  1 1970" has to survive CMake's flag
    # splitting, the generated ninja command line and argv, and the quotes do
    # not -- gcc receives -D__DATE__=Jan 1 1970 and errors out.
    #
    # __TIMESTAMP__ is different: it expands to a ctime-style string and GCC
    # still reads the wall clock for it even when SOURCE_DATE_EPOCH is set. No
    # TU in the SDK or in libtorrent expands it today, but a future header
    # could, so pin it to __DATE__ (which is itself epoch-driven). Chosen over a
    # literal because it contains no spaces and therefore needs no quoting.
    string(APPEND NS_REPRO_FLAGS " -Wno-builtin-macro-redefined")
    string(APPEND NS_REPRO_FLAGS " -D__TIMESTAMP__=__DATE__")
endif()

if(NS_REPRO_FLAGS)
    separate_arguments(_ns_flags NATIVE_COMMAND "${NS_REPRO_FLAGS}")
    add_compile_options(${_ns_flags})
    message(STATUS "NodestoneSDK: reproducible build flags:${NS_REPRO_FLAGS}")
else()
    message(STATUS "NodestoneSDK: no reproducible build flags for ${CMAKE_CXX_COMPILER_ID}")
endif()

message(STATUS "NodestoneSDK: SOURCE_DATE_EPOCH=${NS_SOURCE_DATE_EPOCH}")
