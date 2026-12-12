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
└── src/test/java/io/nodestone/sdk/    SmokeTest + SeedingSmokeTest (no network)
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

The CMake targets build the same thing, plus the tests, into the build tree:

```sh
cmake --build <build> --target nodestone_java_classes       # -> build/bindings/java/classes
cmake --build <build> --target nodestone_java_test_classes  # -> build/bindings/java/test-classes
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
java -cp out -Dnodestone.jni.path=<build>/bindings/java/nodestone_jni.dll \
     io.nodestone.sdk.SmokeTest
```

Expected output ends in `OK`; the exit status is 0 on success and 1 on failure.

> The JNI library is located through the `nodestone.jni.path` system property,
> which is passed straight to `System.load()`. Prefer it to
> `-Djava.library.path`: the JVM's own library-path search does not reliably
> resolve an absolute Windows path to this DLL, and fails with the misleading
> "no nodestone_jni in java.library.path" even when the file is exactly where it
> was pointed. `Nodestone.ensureLoaded()` reads the property first and only falls
> back to `System.loadLibrary` when it is unset.

Both smoke tests are registered with CTest, which sets the property and the
`PATH` entries they need:

```sh
ctest -R nodestone.java --output-on-failure
```

## Seeding

`NodestoneClient` can also act as a BitTorrent v2 seed. The six seeding methods
mirror the C ABI one-for-one; `SeedStatus` is the returned snapshot.

```java
try (NodestoneClient client = NodestoneClient.builder(provider)
        .cacheDir(cacheDir).downloadDir(downloadDir).build()) {

    // Join a torrent and re-hash whatever is already on disk. The optional
    // contentPath points at a directory laid out like the torrent's file tree,
    // so a payload downloaded earlier is verified instead of re-fetched.
    String hash = client.seedTorrent("pack.torrent", payloadDir.toString());

    // Drive the torrent forward, then read where it got to.
    SeedStatus status = client.serviceSeed(hash, 1000);
    if (status.isSeeding()) {
        System.out.println(hash + " is serving " + status.totalSize() + " bytes");
    }

    client.pauseSeed(hash);    // stays loaded, stops talking to peers
    client.resumeSeed(hash);   // back to seeding
    client.stopSeed(hash);     // removed from the session; files stay on disk
}
```

| Method | Purpose |
| --- | --- |
| `seedTorrent(torrentFile, savePath, contentPath)` | Join and verify a torrent; returns its v2 info-hash. `savePath` and `contentPath` may be `null`. |
| `seedTorrent(torrentFile, contentPath)` | Same, with `savePath = null`. |
| `seedTorrent(torrentFile)` | Same, letting the SDK pick both directories. |
| `seedStatus(hash)` | Current status. Does not advance the torrent. |
| `serviceSeed(hash, runForMs)` | Advance that torrent for up to `runForMs` ms (clamped to 60 000) and return the status. |
| `serviceSeed(hash)` | Same, with the SDK's one-second default. |
| `pauseSeed(hash)` / `resumeSeed(hash)` | Pause and resume. Immediate: no re-verification. |
| `stopSeed(hash)` | Remove from the session. The payload stays on disk. |

`SeedStatus` exposes `torrenthash()`, `name()`, `state()`, `progress()`,
`totalSize()`, `totalDone()`, `totalUpload()`, `totalDownload()`,
`uploadRate()`, `downloadRate()`, `numPeers()`, `numSeeds()`, `numComplete()`,
plus `fraction()` (progress clamped to 0..1) and `isSeeding()`.

`state()` is one of `SeedStatus.STATE_CHECKING` (`"checking"`, re-hashing the
disk), `STATE_DOWNLOADING` (`"downloading"`, not complete yet), `STATE_SEEDING`
(`"seeding"`, complete and being announced), `STATE_FINISHED` (`"finished"`,
complete but no peers right now), `STATE_STALLED` (`"stalled"`, no peers and no
progress) or `STATE_ERROR` (`"error"`).

### Seeding a whole manifest version

`seedVersion(versionJson, seedDir, fetchMissingMetadata)` is the batch form —
the C ABI's `nodestone_client_seed_version` — and returns a `SeedVersionResult`:

```java
SeedVersionResult result = client.seedVersion(versionJson, seedDir.toString(), true);
System.out.println(result.versionId() + ": " + result.torrentsAdded() + " torrents joined, "
        + result.filesSeeded() + " files seeded, " + result.filesMissing() + " missing, "
        + result.filesUnknown() + " unknown");
```

`torrentHashes()` lists the v2 info-hashes that joined the session, while
`missing()` and `unknown()` name the files that could not be seeded — absent from
disk, or carrying a hash the metadata does not describe. With
`fetchMissingMetadata` the SDK downloads the metadata the version needs before it
seeds anything.

### Error codes worth knowing

| Situation | `ErrorCode` |
| --- | --- |
| `.torrent` file missing or unreadable | `StorageFailure` |
| `.torrent` unparseable, or carries no v2 info-hash | `TorrentInvalid` |
| `hash` is not in the session (never seeded, paused-out, or stopped) | `TorrentUnavailable` |

A `seedTorrent` whose content does **not** match the torrent does not throw: the
torrent joins and `state()` stays `downloading` while it fetches the missing
pieces. Verification failure is a status, not an exception.

### Seeding smoke test

`SeedingSmokeTest` drives the whole surface against the checked-in fixture in
`bindings/test-fixtures/seeding`. No network is involved — the payload is already
on disk, so reaching `state == "seeding"` only requires libtorrent to re-hash and
agree. It prints `SKIP` and exits 0 when the fixture is absent.

```sh
java -cp out io.nodestone.sdk.SeedingSmokeTest bindings/test-fixtures/seeding
```

```
nodestone seeding smoke test
  fixture   = .../bindings/test-fixtures/seeding
  missing .torrent   -> StorageFailure(40)
  torrenthash        = a3a3a7…ee0
  state              = seeding (1.0 done)
  total              = 65/65 bytes, 0 peers
  paused
  resumed
  stopped
  seedStatus(released) -> TorrentUnavailable(30)
OK
```

> **Fixture paths must be canonical.** Pass `bindings/test-fixtures/seeding`, not
> a path with a `..` segment in it. libtorrent does not resolve such a path, and
> the failure is silent and confusing: the torrent joins, reports `downloading`
> with `progress == 0`, and never re-hashes the bytes that are plainly on disk.
> Both smoke tests call `toRealPath()` / `GetFullPath()` on their argument for
> this reason.

## Enumerating the manifest

`client.listTorrents()` returns every torrent the manifest publishes, in the
order it lists them:

```java
for (TorrentListing listing : client.listTorrents()) {
    System.out.println(listing.torrentHash() + " " + listing.name()
            + " " + listing.deliveryKind() + " " + listing.totalSize());
}
```

Each entry carries the info-hash, the magnet display name, the delivery kind
(`integrated`, `url`, `magnetic` or `raw_file`), the first `.torrent` URL and the
magnet link. It is a listing, not a `TorrentMeta`: the file tree is never
expanded, which is what makes enumerating the whole manifest cheap —
`totalSize()` stays `-1` until `getTorrent(...)` expands that torrent. The list
is derived from the signature-verified manifest (refreshing and verifying it
first when the cache has none), so it names exactly what `getTorrent` can resolve
right now.

`Nodestone.defaultCompassUrl()` and `Nodestone.defaultMetadataBaseUrl()` report
the endpoints the SDK falls back to when `Options` names none, so a launcher can
log or display them instead of hard-coding a copy that may drift.

## Tuning: `Options`

`NodestoneClient.create(provider, cacheDir, downloadDir, options)` takes an
`Options` built from a fluent builder. Every field mirrors a knob in the C ABI's
`NodestoneOptions`, and each one is handed to the native struct by name — so a
field the binding never marshals is unreachable from Java rather than silently
wrong. The two that matter for throughput:

```java
Options options = Options.builder()
        .maxWebSeedConnections(64)          // 0 = SDK default (32)
        .sourceFilter(SourceFilter.MIRRORS_ONLY)
        .build();
```

* `maxWebSeedConnections(int)` — how many concurrent HTTP web-seed connections
  one torrent may open. Nodestone torrents are pure-HTTP and expose many URL
  seeds, so this is the single biggest lever on download throughput: libtorrent's
  stock default of 3 leaves most of a fast HTTP source idle.
* `sourceFilter(SourceFilter)` — which HTTP sources may act as web seeds.
  `ALL` (the default, `NODESTONE_SOURCE_ORIGIN_AND_MIRRORS` = `1` on the wire)
  lets the origin and every mirror compete; `MIRRORS_ONLY` (`2`) never contacts
  the origin host; `ORIGIN_ONLY` (`3`) ignores mirrors.

Unlike the tri-state booleans (`enableDht`, `enableLsd`, `failFast`, which spell
"unset" as `0` and "off" as `NODESTONE_OFF` = `2`), `SourceFilter` has no
"unset" constant: `0` means "not carried" to the C ABI, so an `Options` instance
always states the filter the client should use.

`client.diagnostics()` prints both knobs — `web seeds: N connection(s) per
torrent` and `source filter: ...` — which is what the smoke test asserts against
to prove the marshalling round-trips.

### Changing options after creation

`client.setOptions(options)` applies the same `Options` object to a live client:
`0` and `null` mean "keep the value the client already has", so the call is a
partial update rather than a reset. Four fields are fixed at creation and are
not settable afterwards: `sessionStatePath`, `listenPortStart`,
`listenPortEnd` and `extraTrackers` are properties of the libtorrent session
that is already running, so changing them raises `ErrorCode.INVALID_ARGUMENT`.

`client.optionsJson()` returns the *effective* configuration (defaults resolved,
last `setOptions` visible) as the SDK's own JSON, which is the right thing to
attach to a bug report.

### Metadata, verification and web-seed health

```java
Options.builder()
        .metadataVerification(Options.VERIFY_BMCLAPI) // omit = unset (off)
        .metadataBaseUrl("https://bmclapi2.bangbang93.com")
        .metadataTimeoutSeconds(30)                   // 0 = SDK default (15)
        .versionMetadataIds("1.21.4", "1.21.5")       // omit = every version
        .webSeedStallTimeoutSeconds(45)               // 0 = default (15)
        .webSeedStallRateBytes(2048)                  // 0 = default (1)
        .webSeedDwellSeconds(20)                      // 0 = default (8)
        .webSeedStallLimit(8)                         // 0 = default (24)
        .stallTimeoutSeconds(45)                      // 0 = default (30), <0 = off
        .maxParallelTorrents(4)                       // 0 = default (8), <0 = no limit
        .build();
```

`metadataVerification` takes `VERIFY_DISABLED` (`0`, a real mode) through
`VERIFY_AUTO` (`3`); the wire values are shifted up by one because `0` there
means "unset". An empty `versionMetadataIds()` is not the same as omitting it:
the SDK drops every id it holds. The stall knobs decide when a web seed that is
connected but not delivering is dropped — a negative stall timeout turns that
off, which is what keeps slow-but-alive seeds in the pool.

`stallTimeoutSeconds` is a different check: it watches payload progress for the
whole downloading torrent, so a peer that stays connected without transferring
anything still trips it. Any byte of progress resets the window, and a negative
value turns the check off. `maxParallelTorrents` caps how many torrents one
batch call downloads at once — the default of 8 keeps the per-torrent
connection budget from being divided too thin when a launcher hands over a whole
version.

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
