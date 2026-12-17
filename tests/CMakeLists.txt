#
# Nodestone Client SDK — test programs.
# Copyright (c) Nodestone contributors
# SPDX-License-Identifier: Apache-2.0
#
# Two programs:
#
#   nodestone_unit_tests   protocol rules that need no network or engine:
#                          URL normalization, minisign, manifest strictness,
#                          the SQLite store's transactions.
#
#   nodestone_e2e_tests    the full client against a Nodestone source that this
#                          test builds locally: a signed latest.json, a real
#                          BEP-52 torrent, and HTTP origins standing in for the
#                          official host and mirrors. Nothing leaves the
#                          machine, and the real compass source is never
#                          contacted.
#
# Both are white-box tests: they include `src/internal.h` and call the `detail`
# layer directly. The installed shared library hides those symbols (they are an
# implementation detail, and `CXX_VISIBILITY_PRESET hidden` is deliberate), so
# the tests build their own copy of the core translation units instead of
# linking `Nodestone::SDK`. Only `c_api.cpp` is left out — nothing tests the C
# ABI here, and it would drag in the shared-library import shims.
#

set(NODESTONE_TEST_CORE_SOURCES
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/util.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/url.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/minisign.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/http.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/inflate.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/manifest.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/store.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/net_cost.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/torrent_engine.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/minecraft_metadata.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/client.cpp)

add_library(nodestone_test_core STATIC ${NODESTONE_TEST_CORE_SOURCES})

target_include_directories(nodestone_test_core PUBLIC
    ${CMAKE_CURRENT_SOURCE_DIR}/../include
    ${NODESTONE_GENERATED_INCLUDE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/../src
    ${CMAKE_CURRENT_SOURCE_DIR}/../third_party
    ${NODESTONE_LIBTORRENT_INCLUDE_DIR}
    ${NODESTONE_LIBTORRENT_DEPS_DIR})

# The same definitions the real target needs; see CMakeLists.txt. Without the
# TORRENT_* ones libtorrent refuses to compile its own headers.
#
# The list itself is imported rather than repeated. Two of the TORRENT_DISABLE_*
# switches in NODESTONE_LIBTORRENT_DEFINITIONS change the layout of classes
# declared in libtorrent's public headers, so the tests have to see exactly what
# the library was built with -- and a copy of the list here is a copy that will
# drift the first time a switch is added.
target_compile_definitions(nodestone_test_core PUBLIC
    NODESTONE_STATIC
    NODESTONE_BUILDING
    ${NODESTONE_LIBTORRENT_DEFINITIONS})
if(WIN32)
    target_compile_definitions(nodestone_test_core PUBLIC
        WIN32_LEAN_AND_MEAN _WIN32_WINNT=0x0A00 NOMINMAX)
endif()

# libtorrent comes first on purpose. It is a static archive whose objects
# reference OpenSSL, and GNU ld resolves archives left to right, so an OpenSSL
# import library listed before it is already spent by the time the linker pulls
# the libtorrent objects that need it. Listing libtorrent first keeps the
# OpenSSL libraries downstream of those references.
target_link_libraries(nodestone_test_core PUBLIC
    ${NODESTONE_LIBTORRENT_LIBRARY}
    OpenSSL::Crypto
    OpenSSL::SSL
    SQLite3::SQLite3
    ZLIB::ZLIB
    Boost::headers)
if(WIN32)
    # iphlpapi/mswsock are libtorrent's own (ip_notifier, AcceptEx). They only
    # need listing here because the test core links libtorrent statically; when
    # libtorrent is a DLL it imports them itself. The real target in
    # CMakeLists.txt lists them for the same reason.
    #
    # bcrypt is the same story one layer down: OpenSSL's Windows RNG calls
    # BCryptGenRandom, and with a static libcrypto those references land in
    # the test executable. The real target in CMakeLists.txt lists it already;
    # llvm-mingw (Windows arm64) needs it here too.
    target_link_libraries(nodestone_test_core PUBLIC ws2_32 crypt32 iphlpapi mswsock
        bcrypt ole32 oleaut32 advapi32)
endif()
if(APPLE)
    # Same reason as the WIN32 block: the test core links the libtorrent
    # archive directly, and libtorrent's ip_change_notifier on macOS is built
    # on SystemConfiguration and CoreFoundation. Every test executable links
    # nodestone_test_core, so listing them here covers unit, e2e and c_api.
    target_link_libraries(nodestone_test_core PUBLIC
        "-framework CoreFoundation" "-framework SystemConfiguration")
endif()

# --- shared bits -----------------------------------------------------------

add_library(nodestone_test_framework STATIC test_framework.cpp)
# The framework builds its scratch paths with the SDK's own helpers, so it needs
# the same headers the implementation sees.
target_include_directories(nodestone_test_framework PUBLIC
    ${CMAKE_CURRENT_SOURCE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/../include
    ${NODESTONE_GENERATED_INCLUDE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/../src)
target_compile_definitions(nodestone_test_framework PUBLIC NODESTONE_STATIC)

# --- unit ------------------------------------------------------------------

add_executable(nodestone_unit_tests unit_tests.cpp)
target_link_libraries(nodestone_unit_tests PRIVATE
    nodestone_test_framework nodestone_test_core)
add_test(NAME nodestone.unit COMMAND nodestone_unit_tests)

# The tests load libtorrent at run time, and on Windows the DLL that sits next
# to the executable wins over anything on PATH. Copy the configured (patched)
# library in on every build so a stale DLL can never be picked up.
if(WIN32 AND NODESTONE_LIBTORRENT_LIBRARY)
    get_filename_component(_ns_lt_dir "${NODESTONE_LIBTORRENT_LIBRARY}" DIRECTORY)
    file(GLOB _ns_lt_dlls "${_ns_lt_dir}/*.dll")
    if(_ns_lt_dlls)
        add_custom_command(TARGET nodestone_unit_tests POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different ${_ns_lt_dlls}
                    $<TARGET_FILE_DIR:nodestone_unit_tests>)
    endif()
endif()

# --- end to end ------------------------------------------------------------

add_executable(nodestone_e2e_tests
    e2e/e2e_test.cpp
    e2e/test_support.cpp)
target_include_directories(nodestone_e2e_tests PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/e2e)
target_link_libraries(nodestone_e2e_tests PRIVATE
    nodestone_test_framework nodestone_test_core)
add_test(NAME nodestone.e2e COMMAND nodestone_e2e_tests)

# Same reasoning as the unit test: keep the patched DLL beside the executable.
if(WIN32 AND NODESTONE_LIBTORRENT_LIBRARY)
    get_filename_component(_ns_lt_dir_e2e "${NODESTONE_LIBTORRENT_LIBRARY}" DIRECTORY)
    file(GLOB _ns_lt_dlls_e2e "${_ns_lt_dir_e2e}/*.dll")
    if(_ns_lt_dlls_e2e)
        add_custom_command(TARGET nodestone_e2e_tests POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different ${_ns_lt_dlls_e2e}
                    $<TARGET_FILE_DIR:nodestone_e2e_tests>)
    endif()
endif()

# The e2e test starts HTTP listeners and a libtorrent session; give it room but
# not unbounded time, so a hang in CI fails instead of blocking forever.
set_tests_properties(nodestone.e2e PROPERTIES TIMEOUT 600)

# --- the C ABI -------------------------------------------------------------
#
# Everything above links a private copy of the core, because the installed
# library hides it. This one is the exception: it links the real target and
# includes only the public headers, so what it exercises is the ABI a launcher
# sees — exported symbols, `NodestoneOptions` layout, and the meaning of a zero
# field.

add_executable(nodestone_c_api_tests c_api_tests.cpp)
target_link_libraries(nodestone_c_api_tests PRIVATE
    nodestone_test_framework Nodestone::SDK)
add_test(NAME nodestone.c_api COMMAND nodestone_c_api_tests)

# The library and libtorrent are DLLs on Windows; the test has to run against
# exactly the build in this tree, not whatever an earlier install left behind.
if(WIN32)
    add_custom_command(TARGET nodestone_c_api_tests POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:Nodestone::SDK>
                $<TARGET_FILE_DIR:nodestone_c_api_tests>)
    if(NODESTONE_LIBTORRENT_LIBRARY)
        get_filename_component(_ns_lt_dir2 "${NODESTONE_LIBTORRENT_LIBRARY}" DIRECTORY)
        file(GLOB _ns_lt_dlls2 "${_ns_lt_dir2}/*.dll")
        if(_ns_lt_dlls2)
            add_custom_command(TARGET nodestone_c_api_tests POST_BUILD
                COMMAND ${CMAKE_COMMAND} -E copy_if_different ${_ns_lt_dlls2}
                        $<TARGET_FILE_DIR:nodestone_c_api_tests>)
        endif()
    endif()
endif()
