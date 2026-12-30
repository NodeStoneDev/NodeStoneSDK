#
# Nodestone Client SDK — Java (JNI) binding.
# Copyright (c) Nodestone contributors
# SPDX-License-Identifier: Apache-2.0
#
# Produces `nodestone_jni` (nodestone_jni.dll on Windows), the native half of
# io.nodestone.sdk. It is a thin translation layer: all protocol logic stays in
# the SDK library it links against.
#
# The Java sources are compiled by a `javac` target rather than by CMake, and
# the `jar` target that packages them is optional — a machine can build the DLL
# without a JDK on PATH as long as the JNI headers are reachable.
#

# The binding is configured standalone:
#   cmake -S bindings/java -B build-binding-java -G Ninja
cmake_minimum_required(VERSION 3.20)
project(NodestoneJavaBinding LANGUAGES CXX)
enable_testing()

# ---------------------------------------------------------------------------
# Locate the JDK
# ---------------------------------------------------------------------------
#
# JNI headers and the JVM library come from the installed JDK.
#
# Android is different: jni.h ships in the NDK sysroot, the app process already
# provides the JVM, and the JNI library must not link libjvm. The AAR's Java
# classes are built by Gradle, so the javac/jar section at the bottom is
# skipped for Android as well.
if(ANDROID)
    if(NOT DEFINED ENV{ANDROID_NDK_ROOT} AND NOT DEFINED ENV{ANDROID_NDK_HOME})
        message(FATAL_ERROR "ANDROID_NDK_ROOT must point at the NDK used for this build")
    endif()
    if(DEFINED ENV{ANDROID_NDK_ROOT})
        file(TO_CMAKE_PATH "$ENV{ANDROID_NDK_ROOT}" _nodestone_android_ndk)
    else()
        file(TO_CMAKE_PATH "$ENV{ANDROID_NDK_HOME}" _nodestone_android_ndk)
    endif()
    file(GLOB _nodestone_jni_include_dirs
        "${_nodestone_android_ndk}/toolchains/llvm/prebuilt/*/sysroot/usr/include")
    if(NOT _nodestone_jni_include_dirs)
        message(FATAL_ERROR
            "jni.h not found under ${_nodestone_android_ndk}/toolchains/llvm/prebuilt/*/sysroot/usr/include")
    endif()
    set(JNI_INCLUDE_DIRS "${_nodestone_jni_include_dirs}")
    set(NODESTONE_JVM_LIBRARY "")
    set(NODESTONE_JAVA_HOME_HINT "")
    message(STATUS "Java JNI includes (Android NDK): ${JNI_INCLUDE_DIRS}")
else()
    find_package(JNI REQUIRED)

    # JAVA_HOME, when set, is where `javac` and `jar` are looked for below.
    if(DEFINED ENV{JAVA_HOME})
        file(TO_CMAKE_PATH "$ENV{JAVA_HOME}" NODESTONE_JAVA_HOME_HINT)
    else()
        set(NODESTONE_JAVA_HOME_HINT "")
    endif()

    message(STATUS "Java JNI includes : ${JNI_INCLUDE_DIRS}")
    message(STATUS "Java JNI libraries: ${JNI_LIBRARIES}")

    # -----------------------------------------------------------------------
    # The JVM import library
    # -----------------------------------------------------------------------

    # Newer CMake exports JNI::JVM; older ones only provide JNI_LIBRARIES, in
    # which the jvm library is listed alongside jawt. Prefer the imported target
    # and fall back to picking the AWT-free member, because a JNI library has
    # no reason to depend on the AWT.
    if(TARGET JNI::JVM)
        set(NODESTONE_JVM_LIBRARY JNI::JVM)
    else()
        set(NODESTONE_JVM_LIBRARY "")
        foreach(_jni_library IN LISTS JNI_LIBRARIES)
            get_filename_component(_jni_name "${_jni_library}" NAME_WE)
            string(TOLOWER "${_jni_name}" _jni_name)
            if(_jni_name MATCHES "^jvm$")
                set(NODESTONE_JVM_LIBRARY "${_jni_library}")
            endif()
        endforeach()
        if(NOT NODESTONE_JVM_LIBRARY)
            # Last resort: the first entry, so the configure still succeeds with
            # a useful link error later rather than failing here with none.
            list(GET JNI_LIBRARIES 0 NODESTONE_JVM_LIBRARY)
        endif()
        message(STATUS "Java JVM library  : ${NODESTONE_JVM_LIBRARY}")
    endif()
endif()

# ---------------------------------------------------------------------------
# The native library
# ---------------------------------------------------------------------------

add_library(nodestone_jni SHARED
    src/main/native/nodestone_jni.cpp)

set_target_properties(nodestone_jni PROPERTIES
    CXX_STANDARD 17
    CXX_STANDARD_REQUIRED ON
    CXX_EXTENSIONS OFF)

set(NODESTONE_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../..")
set(NODESTONE_RUNTIME_DIR "")
set(NODESTONE_LIBTORRENT_RUNTIME_DIR "" CACHE PATH
    "Optional directory containing the libtorrent runtime libraries (prepended to test PATH)")
find_library(NODESTONE_LIBRARY
    NAMES nodestone
    HINTS
        "${NODESTONE_ROOT}/target/debug"
        "${NODESTONE_ROOT}/target/release"
        "${NODESTONE_ROOT}/target/aarch64-linux-android/release"
        "${NODESTONE_ROOT}/build"
    DOC "The nodestone C ABI import library (built by cargo)")
if(NOT NODESTONE_LIBRARY)
    message(FATAL_ERROR
        "nodestone library not found. Build it first with "
        "`cargo build -p nodestone-capi`, or pass -DNODESTONE_LIBRARY=<path>.")
endif()
get_filename_component(NODESTONE_LIBRARY_DIR "${NODESTONE_LIBRARY}" DIRECTORY)

set(NODESTONE_RUNTIME_NAME "")
if(WIN32)
    set(NODESTONE_RUNTIME_NAME "nodestone.dll")
elseif(APPLE)
    set(NODESTONE_RUNTIME_NAME "libnodestone.dylib")
else()
    set(NODESTONE_RUNTIME_NAME "libnodestone.so")
endif()
find_file(NODESTONE_RUNTIME_LIBRARY
    NAMES "${NODESTONE_RUNTIME_NAME}"
    HINTS "${NODESTONE_LIBRARY_DIR}" "${NODESTONE_ROOT}/target/debug"
          "${NODESTONE_ROOT}/target/release")
if(NODESTONE_RUNTIME_LIBRARY)
    get_filename_component(NODESTONE_RUNTIME_DIR
        "${NODESTONE_RUNTIME_LIBRARY}" DIRECTORY)
endif()

set(NODESTONE_JNI_LINK_LIBRARIES "${NODESTONE_LIBRARY}")
if(NOT ANDROID)
    list(APPEND NODESTONE_JNI_LINK_LIBRARIES ${NODESTONE_JVM_LIBRARY})
endif()
target_link_libraries(nodestone_jni PRIVATE ${NODESTONE_JNI_LINK_LIBRARIES})

target_include_directories(nodestone_jni PRIVATE
    ${JNI_INCLUDE_DIRS}
    "${NODESTONE_ROOT}/include"
    "${NODESTONE_ROOT}/third_party")

# The SDK sets a hidden visibility preset; the JNI entry points carry
# JNIEXPORT, but saying so here keeps the exports visible under any toolchain.
set_target_properties(nodestone_jni PROPERTIES
    OUTPUT_NAME "nodestone_jni"
    CXX_VISIBILITY_PRESET default
    VISIBILITY_INLINES_HIDDEN OFF)

if(WIN32)
    # MinGW's default is `lib<nodestone_jni>.dll`, which System.loadLibrary()
    # would never find: it maps "nodestone_jni" to nodestone_jni.dll on Windows
    # and does not consider a `lib` prefix. MSVC already produces the bare name,
    # so this only changes anything for the GNU toolchain.
    set_target_properties(nodestone_jni PROPERTIES PREFIX "")
endif()

if(MSVC)
    target_compile_options(nodestone_jni PRIVATE /W4 /permissive- /utf-8)
else()
    target_compile_options(nodestone_jni PRIVATE -Wall -Wextra)
endif()

# A JNI library is loaded into an existing process, so it must not pull in a
# native runtime copy of its own beyond what the SDK already needs; on MinGW the
# static variant avoids a second libstdc++ in the launcher's address space.
#
# The whole MinGW runtime is linked statically. Left dynamic, libwinpthread and
# libstdc++ become hard dependencies of this DLL, and the JVM's loader does not
# search the MinGW bin directory, so System.load() fails with the very
# unhelpful "Can't find dependent libraries" even though the file exists right
# next to the DLL. `-static` — rather than -static-libgcc/-static-libstdc++
# plus -Bstatic -lwinpthread, which the driver resolves back to the import
# library — is the form that actually yields a self-contained DLL here.
if(MINGW)
    target_link_options(nodestone_jni PRIVATE -static)
endif()

# nodestone is built by Cargo, so CMake cannot copy it through a target
# expression. Copy the runtime library next to nodestone_jni when it is found,
# so System.load() of nodestone_jni resolves its dependency without PATH help.
if(WIN32 AND NODESTONE_RUNTIME_LIBRARY)
    add_custom_command(TARGET nodestone_jni POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${NODESTONE_RUNTIME_LIBRARY}"
                "$<TARGET_FILE_DIR:nodestone_jni>"
        COMMENT "Copying nodestone.dll next to nodestone_jni")
endif()

# ---------------------------------------------------------------------------
# The Java sources (optional: only when a JDK toolchain is present)
# ---------------------------------------------------------------------------

if(NOT ANDROID)
find_package(Java COMPONENTS Development QUIET)

if(Java_JAVAC_EXECUTABLE)
    set(NODESTONE_JAVA_SOURCE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/src/main/java")
    set(NODESTONE_JAVA_CLASSES_DIR "${CMAKE_CURRENT_BINARY_DIR}/classes")

    file(GLOB_RECURSE NODESTONE_JAVA_SOURCES CONFIGURE_DEPENDS
        "${NODESTONE_JAVA_SOURCE_DIR}/*.java")

    add_custom_target(nodestone_java_classes
        COMMAND "${CMAKE_COMMAND}" -E make_directory "${NODESTONE_JAVA_CLASSES_DIR}"
        COMMAND "${Java_JAVAC_EXECUTABLE}" -encoding UTF-8
                -d "${NODESTONE_JAVA_CLASSES_DIR}"
                ${NODESTONE_JAVA_SOURCES}
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
        COMMENT "Compiling io.nodestone.sdk"
        VERBATIM)
    add_dependencies(nodestone_jni nodestone_java_classes)

    # -----------------------------------------------------------------------
    # Smoke tests
    # -----------------------------------------------------------------------
    #
    # Two entry points, sourced from the same directory:
    #
    #   SmokeTest        no network, no fixtures — proves the JNI library loads
    #                    and a client can be created and closed.
    #   SeedingSmokeTest exercises the whole seeding surface against the
    #                    checked-in fixture in bindings/test-fixtures/seeding.
    #                    Without the fixture it prints SKIP and exits 0.
    #
    # The tests live in src/test and are compiled into their own output
    # directory so they never end up in the shipped jar.
    set(NODESTONE_JAVA_TEST_SOURCE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/src/test/java")
    if(EXISTS "${NODESTONE_JAVA_TEST_SOURCE_DIR}")
        set(NODESTONE_JAVA_TEST_CLASSES_DIR "${CMAKE_CURRENT_BINARY_DIR}/test-classes")
        file(GLOB_RECURSE NODESTONE_JAVA_TEST_SOURCES CONFIGURE_DEPENDS
            "${NODESTONE_JAVA_TEST_SOURCE_DIR}/*.java")

        add_custom_target(nodestone_java_test_classes
            COMMAND "${CMAKE_COMMAND}" -E make_directory "${NODESTONE_JAVA_TEST_CLASSES_DIR}"
            COMMAND "${Java_JAVAC_EXECUTABLE}" -encoding UTF-8
                    -d "${NODESTONE_JAVA_TEST_CLASSES_DIR}"
                    -cp "${NODESTONE_JAVA_CLASSES_DIR}"
                    ${NODESTONE_JAVA_TEST_SOURCES}
            DEPENDS nodestone_java_classes
            WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
            COMMENT "Compiling io.nodestone.sdk smoke tests"
            VERBATIM)

        # The JVM is told where nodestone_jni lives through a system property,
        # not java.library.path: the loader's own path handling does not resolve
        # an absolute Windows path reliably, while a property handed straight to
        # System.load() does. The classpath needs BOTH directories — the main
        # classes the tests refer to, and the tests themselves.
        #
        # PATH carries the directories of every DLL the loader must resolve
        # transitively: nodestone_jni's own dependencies (libstdc++/libwinpthread
        # live in the MinGW bin directory) and nodestone.dll's (libtorrent).
        if(WIN32)
            set(_nodestone_java_sep ";")
        else()
            set(_nodestone_java_sep ":")
        endif()
        set(_nodestone_java_test_path
            "$<TARGET_FILE_DIR:nodestone_jni>${_nodestone_java_sep}${NODESTONE_RUNTIME_DIR}${_nodestone_java_sep}${NODESTONE_LIBTORRENT_RUNTIME_DIR}${_nodestone_java_sep}$ENV{PATH}")
        set(_nodestone_java_test_cp
            "${NODESTONE_JAVA_TEST_CLASSES_DIR}${_nodestone_java_sep}${NODESTONE_JAVA_CLASSES_DIR}")

        # Canonical path: this one is built with a ".." in it, and a path that
        # libtorrent cannot resolve makes seeding silently fail to re-check.
        file(REAL_PATH "${CMAKE_CURRENT_SOURCE_DIR}/../test-fixtures/seeding"
            _nodestone_seeding_fixture)

        foreach(_nodestone_java_test
                "io.nodestone.sdk.SmokeTest;nodestone.java.smoke"
                "io.nodestone.sdk.SeedingSmokeTest;nodestone.java.seeding"
                "io.nodestone.sdk.OfflineConsistencyTest;nodestone.java.consistency"
                "io.nodestone.sdk.StressTest;nodestone.java.stress"
                "io.nodestone.sdk.PersistentLogAndSeedTest;nodestone.java.persistent")
            list(GET _nodestone_java_test 0 _test_class)
            list(GET _nodestone_java_test 1 _test_name)
            add_test(NAME "${_test_name}"
                COMMAND "${CMAKE_COMMAND}" -E env
                        "PATH=${_nodestone_java_test_path}"
                        "${Java_JAVA_EXECUTABLE}"
                        "-Dnodestone.jni.path=$<TARGET_FILE:nodestone_jni>"
                        -cp "${_nodestone_java_test_cp}"
                        "${_test_class}"
                        "${_nodestone_seeding_fixture}")
            set_tests_properties("${_test_name}" PROPERTIES
                TIMEOUT 300
                LABELS "binding;java")
        endforeach()
    endif()

    # -----------------------------------------------------------------------
    # Packaging (best effort)
    # -----------------------------------------------------------------------
    #
    # A jar is a convenience for trying the binding out, not a deliverable: the
    # project deliberately has no pom.xml, so this target is skipped rather
    # than fatal when `jar` is not on PATH.
    find_program(NODESTONE_JAR_EXECUTABLE NAMES jar
        HINTS "${NODESTONE_JAVA_HOME_HINT}/bin"
        DOC "The JDK's jar tool, used by the optional `jar` target")

    if(NODESTONE_JAR_EXECUTABLE)
        set(NODESTONE_JAVA_JAR "${CMAKE_CURRENT_BINARY_DIR}/nodestone-sdk.jar")
        add_custom_target(jar
            COMMAND "${NODESTONE_JAR_EXECUTABLE}" --create
                    --file "${NODESTONE_JAVA_JAR}"
                    -C "${NODESTONE_JAVA_CLASSES_DIR}" .
            DEPENDS nodestone_java_classes
            COMMENT "Packaging ${NODESTONE_JAVA_JAR}"
            VERBATIM)
    else()
        message(STATUS "jar not found — the optional `jar` target is disabled")
    endif()
else()
    message(STATUS "javac not found — the Java sources will not be compiled "
                   "(the native library can still be built)")
endif()
endif()
