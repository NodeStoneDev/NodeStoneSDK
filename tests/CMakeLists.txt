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
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/manifest.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/store.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../src/torrent_engine.cpp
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
target_compile_definitions(nodestone_test_core PUBLIC
    NODESTONE_STATIC
    NODESTONE_BUILDING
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
if(WIN32)
    target_compile_definitions(nodestone_test_core PUBLIC
        WIN32_LEAN_AND_MEAN _WIN32_WINNT=0x0A00 NOMINMAX)
endif()

target_link_libraries(nodestone_test_core PUBLIC
    OpenSSL::Crypto
    CURL::libcurl
    SQLite3::SQLite3
    ${NODESTONE_LIBTORRENT_LIBRARY})
if(TARGET Boost::headers)
    target_link_libraries(nodestone_test_core PUBLIC Boost::headers)
endif()
if(WIN32)
    target_link_libraries(nodestone_test_core PUBLIC ws2_32)
endif()

# --- shared bits -----------------------------------------------------------

add_library(nodestone_test_framework STATIC test_framework.cpp)
target_include_directories(nodestone_test_framework PUBLIC ${CMAKE_CURRENT_SOURCE_DIR})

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
