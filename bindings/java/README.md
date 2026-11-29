# Nodestone SDK — Java binding

Copyright (c) Nodestone contributors
SPDX-License-Identifier: Apache-2.0

A thin JNI wrapper over the Nodestone C ABI (`include/nodestone/c_api.h`). The
Java classes in `src/main/java/io/nodestone/sdk/` are plain data holders and
one `AutoCloseable` client; all of the actual work happens in
`src/main/native/nodestone_jni.cpp`.

## Layout

```
java/
├── CMakeLists.txt                     builds nodestone_jni + optional jar
├── src/main/java/io/nodestone/sdk/    the public Java API
├── src/main/native/nodestone_jni.cpp  the JNI glue
└── src/test/java/io/nodestone/sdk/    SmokeTest (no network needed)
```

## Building the native library

The build is driven from the SDK's top-level CMake project, which already calls
`add_subdirectory(bindings)`. From `NodestoneSDK/`:

```sh
cmake -S . -B build -G Ninja
cmake --build build --target nodestone_jni
```

That produces `build/bindings/java/nodestone_jni.dll` (on Windows; the bare
name matters — `System.loadLibrary("nodestone_jni")` does not find a
`libnodestone_jni.dll`, so a `lib` prefix is explicitly stripped).

### Requirements

* **JDK 11 or newer** with JNI headers and an import library. `find_package(JNI)`
  is used; if it cannot find a JDK, either pass
  `-DCMAKE_JAVA_INCLUDE_PATH=...` or export `JAVA_HOME`. On this machine the JDK
  is Zulu 21 at `D:/Program Files/Zulu/zulu-21`.
* A C++ toolchain able to build the SDK itself. With MinGW, `nodestone_jni` is
  linked with `-static` so the DLL has no MinGW runtime dependencies of its own
  — see *Loading* below.

If no JDK is found the Java binding is skipped with a status message and the
rest of the SDK still builds; nothing else in the project depends on it.

### Optional: package the classes

```sh
cmake --build build --target jar      # -> build/bindings/java/nodestone-sdk.jar
```

The target is only created when a `jar` executable is discovered; if it is
missing, configuring and building still succeed, the target just does not exist.

## Building the Java classes without CMake

`javac` alone is enough — there are no dependencies beyond the JDK:

```sh
javac -d out $(find src/main/java -name '*.java')
```

## Loading the library

`io.nodestone.sdk.Nodestone` loads the native library once and caches the
result. It tries, in order:

1. `-Dnodestone.jni.path=/absolute/path/to/nodestone_jni.dll`
2. `System.loadLibrary("nodestone_jni")` — i.e. `java.library.path`
3. a `nodestone_jni.dll` sitting next to the jar the classes were loaded from

If all three fail the resulting `UnsatisfiedLinkError` names every location that
was tried. Calling any entry point before the library loads is safe: the
accessors call `ensureLoaded()` first, so a load failure reports the real cause
instead of a bare "no `sdkVersion` in java.library.path".

### Windows: the SDK DLL and the MinGW runtime

`nodestone_jni.dll` depends on the SDK's `nodestone.dll`. When both are built
from this tree the build copies `nodestone.dll` next to the JNI library, so that
part is automatic.

A `nodestone.dll` produced by MinGW, however, will itself depend on
`libstdc++-6.dll` and possibly `libwinpthread-1.dll`. The JVM's library loader
does **not** search the MinGW `bin` directory, so loading fails with the
unhelpful message

```
java.lang.UnsatisfiedLinkError: ...\nodestone_jni.dll: Can't find dependent libraries
```

even though the file plainly exists. Fix it by putting the directory holding
those DLLs on `PATH` before starting the JVM:

```sh
export PATH="/c/msys64/mingw64/bin:$PATH"    # MSYS2 / MinGW
java -cp out -Dnodestone.jni.path=/abs/path/nodestone_jni.dll your.Main
```

or copy `libstdc++-6.dll`, `libgcc_s_seh-1.dll` and `libwinpthread-1.dll` next
to `nodestone_jni.dll`. The JNI library itself is linked statically, but it
loads `nodestone.dll`, so the full closure of the SDK is needed as well:
`nodestone.dll`, `libtorrent-rasterbar.dll`, `libcrypto-*-x64.dll`,
`libcurl-4.dll`, `libsqlite3-0.dll` and their own dependencies.

Note that the JVM does not look in the process working directory either, so
either use `PATH` or make sure the DLLs sit in the directory that contains
`nodestone_jni.dll` (which is where the build copies `nodestone.dll` for you).

## Smoke test

`SmokeTest` creates a client in a temporary directory, prints the three version
strings and closes — twice, to prove `close()` is idempotent. It touches no
network.

```sh
javac -d out $(find src/main/java src/test/java -name '*.java')
java -cp out -Djava.library.path=<build>/bindings/java io.nodestone.sdk.SmokeTest
```

Expected output ends in `OK`; the exit status is 0 on success and 1 on failure.

## Design notes

* **Threading.** `downloadFiles`/`fetchFiles` may invoke the
  `ProgressListener` on an SDK worker thread. The callback attaches that thread
  to the JVM and detaches it again when it is done. Returning `false` from
  `ProgressListener.onProgress` aborts the transfer and surfaces as
  `ErrorCode.CANCELLED`; a listener that throws is treated the same as returning
  `false`, and the exception is rethrown on the calling thread afterwards rather
  than being silently swallowed.
* **Lifetime.** `NodestoneClient` keeps a reference count of in-flight calls. A
  `close()` that races with a running call defers the native destroy until that
  call returns, so the handle cannot be freed under a live caller. `close()` is
  idempotent.
* **Strings.** Java `String`s are converted as UTF-16 rather than through
  `GetStringUTFChars`, whose modified UTF-8 would corrupt characters outside the
  Basic Multilingual Plane. The SDK expects strict UTF-8.
* **Errors.** Every failure comes back as a `NodestoneException` carrying the
  numeric code (see `ErrorCode`) plus the `origUrl`, `nsfid` and
  `localRevision` diagnostics the C ABI reports.
