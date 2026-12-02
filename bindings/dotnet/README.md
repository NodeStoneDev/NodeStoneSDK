<!--
  Nodestone Client SDK — .NET binding documentation.
  Copyright (c) Nodestone contributors
  SPDX-License-Identifier: Apache-2.0
-->

# Nodestone Client SDK — .NET binding

Managed C# wrapper over the Nodestone Client SDK's C ABI (`nodestone.dll`).
Targets **`netstandard2.0`**, so the same assembly loads from launchers on
.NET Framework 4.7.2+ and from .NET 6 / 7 / 8 applications.

```
dotnet/
├── Nodestone.Sdk/            # the binding (netstandard2.0 class library)
├── Nodestone.Sdk.Smoke/      # console smoke test (net8.0)
├── CMakeLists.txt            # optional CMake hook (see "Building via CMake")
└── README.md
```

## Requirements

* The .NET SDK (any 6.0+ SDK can build a `netstandard2.0` library; the smoke
  project needs a `net8.0` runtime or a newer one via `RollForward`).
* The native `nodestone` shared library:
  * Windows — `nodestone.dll`
  * Linux — `libnodestone.so`
  * macOS — `libnodestone.dylib`

  It is produced by the main C++ build (see the SDK root `CMakeLists.txt`).

## Building

```bash
# from this directory
dotnet build Nodestone.Sdk/Nodestone.Sdk.csproj -c Release
dotnet build Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -c Release
```

The first build restores `NETStandard.Library.Ref` from NuGet; on an offline
machine run `dotnet restore` once while connected, then build with
`--no-restore`.

### The assembly version comes from CMake

The SDK version is written in exactly one place: `project(NodestoneSDK VERSION
...)` in the SDK root `CMakeLists.txt`. CMake passes it to `dotnet build` as
`-p:NodestoneSdkVersion=<version>`, and `Directory.Build.props` turns it into
`<Version>` plus `AssemblyVersion` / `FileVersion` (`x.y.z` → `x.y.z.0`).

```bash
cmake --build <build> --target nodestone_dotnet        # version filled in
```

A bare `dotnet build` above does not know the version, so the assembly carries
no SDK version and the build prints a warning saying so. That is deliberate:
inventing a number there is how the 0.1.0 drift happened. To build without
CMake and still get a version, pass it explicitly:

```bash
dotnet build Nodestone.Sdk/Nodestone.Sdk.csproj -c Release -p:NodestoneSdkVersion=0.2.0
```

## Making the native library loadable

The managed assembly P/Invokes the library by its bare name (`[DllImport("nodestone")]`),
so the OS loader must be able to find `nodestone.dll` / `libnodestone.so` /
`libnodestone.dylib`. Three ways, in order of convenience:

1. **Copy it next to the managed output.** Place `nodestone.dll` beside
   `Nodestone.Sdk.dll` in the application's output directory. This is what the
   smoke project does: set `NODESTONE_NATIVE_DIR` to the directory that
   contains the native binary and the build copies it into `bin/<cfg>/<tfm>/`.

   ```bash
   NODESTONE_NATIVE_DIR=/path/to/native/build dotnet build Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj
   ```

2. **Point the runtime at a directory.** On .NET Core / .NET 5+ set
   `NATIVE_DLL_SEARCH_DIRECTORIES` (or the individual
   `DOTNET_`/`CORECLR_` probing variables) to the folder holding the native
   library:

   ```bash
   NATIVE_DLL_SEARCH_DIRECTORIES=/path/to/native/build dotnet run ...
   ```

   In `*.runtimeconfig.json` you can also add it under
   `configProperties.NATIVE_DLL_SEARCH_DIRECTORIES`.

3. **Put it on the OS search path** (`PATH` on Windows, `LD_LIBRARY_PATH` /
   `DYLD_LIBRARY_PATH` on Linux/macOS) or install it into a system location.

If the library cannot be found you get a `DllNotFoundException` naming
`nodestone`; if it is found but a symbol is missing, an
`EntryPointNotFoundException`. The smoke test maps a load failure to exit code
`2` with a hint.

## Minimal usage

```csharp
using Nodestone;

// 1. Pick a provider. Minecraft() is the built-in preset
//    (namespace "minecraft", compass.nodestone.asxz.one, baked-in signing key).
Provider provider = Provider.Minecraft();

// 2. Create a client. cacheDir stores manifests/.torrents, downloadDir is where
//    files land. Both directories are created by the caller.
NodestoneOptions options = new NodestoneOptions
{
    ManifestTtlSeconds = 300,
    EnableLsd = false,                 // false -> explicitly disabled (-1 to native)
    ExtraTrackers = new[] { "udp://tracker.example:6969" },
    MaxWebSeedConnections = 64,        // null or 0 -> SDK default (32)
    SourceFilter = SourceFilterMode.MirrorsOnly,
};

using NodestoneClient client = NodestoneClient.Create(
    provider, cacheDir: "./cache", downloadDir: "./downloads", options);

// 3. Fetch a file by origin URL. Returns the local path it was written to.
string path = client.GetFile("https://piston-meta.mojang.com/.../1.21.json");

// 4. Batches: DownloadFiles takes explicit (nsfid|url, targetPath) requests and
//    reports byte-level progress.
BatchResult batch = client.DownloadFiles(
    new[]
    {
        new FileRequest("url:AAAA...", "assets/a.json"),
        new FileRequest("https://example/asset.bin"),   // path derived by SDK
    },
    (sender, e) =>
    {
        Console.WriteLine($"{e.Progress.FilesDone}/{e.Progress.FilesTotal} " +
                          $"{e.Progress.Fraction:P0} @ {e.Progress.Rate:F0} B/s");
        return true;             // return false or set e.Cancel = true to abort
    });

foreach (FileResult f in batch.Files)
    Console.WriteLine($"{f.Nsfid} -> {f.LocalPath}");
foreach (var kv in batch.Failures)
    Console.WriteLine($"FAILED {kv.Key}: {kv.Value}");
```

### Key types

| Type | Purpose |
| --- | --- |
| `Provider` | Trust root: namespace id, manifest source URLs, minisign public keys. `Provider.Minecraft()` is the built-in preset. |
| `NodestoneOptions` | Optional tuning. Every numeric property is nullable: leave it `null` (or 0) for the SDK default; set a `bool?` to `false` to explicitly disable a feature (`-1` on the wire). |
| `SourceFilterMode` | Which HTTP sources may act as web seeds: `All` (default), `MirrorsOnly`, `OriginOnly`. |
| `NodestoneClient` | `IDisposable` session. `Create`, `RefreshManifest`, `LocalRevision`, `GetTorrentForUrl`, `GetTorrent`, `GetFile`, `GetFiles`, `DownloadFiles`, `FetchFiles`, `Prune`, `CacheSize`, `Diagnostics`, `Shutdown`, `SetLogCallback`, `SeedTorrent`, `SeedStatus`, `PauseSeed`, `ResumeSeed`, `ServiceSeed`, `StopSeed`. |
| `SeedStatus` | Seeding snapshot: `TorrentHash`, `Name`, `State`, `Progress`, `TotalSize`, `TotalDone`, `TotalUpload`, `TotalDownload`, `UploadRate`, `DownloadRate`, `NumPeers`, `NumSeeds`, `NumComplete`, `Fraction`, `IsSeeding`. |
| `TorrentMeta` / `TorrentFile` | Parsed `.torrent` metadata and its file list. |
| `DeliveryResult` | Union: `Kind` is `Torrent` (has `Torrent`) or `DirectFile` (has `LocalPath`). |
| `BatchResult` | `Files` written plus `Failures` (`Nsfid → ErrorCode`). |
| `Progress` / `ProgressEventArgs` / `ProgressCallback` | Download progress; return `false` or set `Cancel` to abort. |
| `CancellationFlag` | An unmanaged cancellation flag you can flip from another thread and pass to `DownloadFiles`/`FetchFiles`. |
| `NodestoneSdk` | Static `SdkVersion`, `NcpVersion`, `LibtorrentVersion`, `NsfidForUrl(url)`. |
| `NodestoneException` | Thrown on any non-zero native status; carries `Code`, `OrigUrl`, `Nsfid`, `LocalRevision`. |

> The static entry-point class is `NodestoneSdk`, not `Nodestone`: a type named
> `Nodestone` inside the namespace `Nodestone` would be shadowed by the
> namespace at the call site (`Nodestone.SdkVersion` would not compile from the
> global namespace). `NodestoneSdk.SdkVersion` reads naturally and always
> resolves.

`MaxWebSeedConnections` is the single biggest lever on download throughput:
Nodestone torrents are pure-HTTP and expose many URL seeds per version, so
libtorrent's stock default of 3 leaves most of a fast source idle.
`SourceFilter` decides which of those seeds may be contacted — `All` (the default)
lets the origin and every mirror compete, `MirrorsOnly` never touches the origin,
`OriginOnly` ignores mirrors.

Because `NodestoneOptions` is marshalled field by field into the native struct,
a field with no counterpart on one side is a real defect, not a no-op. The smoke
test guards it: it creates the client with `MaxWebSeedConnections = 7` and
`SourceFilter = OriginOnly`, then asserts that `client.Diagnostics()` reports
both — a dropped or misaligned field fails the test.

### Seeding

`NodestoneClient` can also act as a BitTorrent v2 seed. The six seeding methods
mirror the C ABI one-for-one; `SeedStatus` is the returned snapshot.

```csharp
using Nodestone;

using NodestoneClient client = NodestoneClient.Create(provider, cacheDir, downloadDir);

// Join a torrent and re-hash whatever is already on disk. The optional
// contentPath points at a directory laid out like the torrent's file tree, so a
// payload downloaded earlier is verified instead of re-fetched.
string hash = client.SeedTorrent("pack.torrent", contentPath: payloadDir);

// Drive the torrent forward, then read where it got to.
SeedStatus status = client.ServiceSeed(hash, 1000);
if (status.IsSeeding)
    Console.WriteLine($"{hash} is serving {status.TotalSize} bytes");

client.PauseSeed(hash);    // stays loaded, stops talking to peers
client.ResumeSeed(hash);   // back to seeding
client.StopSeed(hash);     // removed from the session; files stay on disk
```

| Method | Purpose |
| --- | --- |
| `SeedTorrent(torrentFile, savePath, contentPath)` | Join and verify a torrent; returns its v2 info-hash. `savePath` and `contentPath` are optional (`null`). |
| `SeedStatus(hash)` | Current status. Does not advance the torrent. |
| `ServiceSeed(hash, runForMs = 1000)` | Advance that torrent for up to `runForMs` ms (clamped to 60 000) and return the status. |
| `PauseSeed(hash)` / `ResumeSeed(hash)` | Pause and resume. Immediate: no re-verification. |
| `StopSeed(hash)` | Remove from the session. The payload stays on disk. |

`SeedStatus` exposes `TorrentHash`, `Name`, `State`, `Progress`, `TotalSize`,
`TotalDone`, `TotalUpload`, `TotalDownload`, `UploadRate`, `DownloadRate`,
`NumPeers`, `NumSeeds`, `NumComplete`, plus `Fraction` (progress clamped to 0..1)
and `IsSeeding`.

`State` is one of `SeedStatus.StateChecking` (`"checking"`, re-hashing the disk),
`StateDownloading` (`"downloading"`, not complete yet), `StateSeeding`
(`"seeding"`, complete and being announced), `StateFinished` (`"finished"`,
complete but no peers right now), `StateStalled` (`"stalled"`, no peers and no
progress) or `StateError` (`"error"`).

#### Error codes worth knowing

| Situation | `ErrorCode` (on `NodestoneException.Code`) |
| --- | --- |
| `.torrent` file missing or unreadable | `StorageFailure` |
| `.torrent` unparseable, or carries no v2 info-hash | `TorrentInvalid` |
| `hash` is not in the session (never seeded, paused-out, or stopped) | `TorrentUnavailable` |

A `SeedTorrent` whose content does **not** match the torrent does not throw: the
torrent joins and `State` stays `downloading` while it fetches the missing
pieces. Verification failure is a status, not an exception.

#### Seeding smoke test

`Nodestone.Sdk.SeedingSmoke` drives the whole surface against the checked-in
fixture in `bindings/test-fixtures/seeding`. No network is involved — the payload
is already on disk, so reaching `State == "seeding"` only requires libtorrent to
re-hash and agree. It prints `SKIP` and exits 0 when the fixture is absent.

```sh
dotnet run --project Nodestone.Sdk.SeedingSmoke -- ../test-fixtures/seeding
```

```
== Nodestone .NET seeding smoke test ==
Fixture:                    .../bindings/test-fixtures/seeding
Missing .torrent:           StorageFailure
Torrenthash:                a3a3a7…ee0
State:                      seeding (1.000 done)
Total:                      65/65 bytes, 0 peers
SeedStatus:                 agrees with ServiceSeed
Paused
Paused again (idempotent)
Resumed
Stopped
SeedStatus after stop:      TorrentUnavailable
SeedTorrent(null):          ArgumentNullException
== seeding smoke test passed ==
```

Both smoke tests are registered with CTest:

```sh
ctest -R nodestone.dotnet --output-on-failure
```

> **Fixture paths must be canonical.** Pass `bindings/test-fixtures/seeding`, not
> a path with a `..` segment in it. libtorrent does not resolve such a path, and
> the failure is silent and confusing: the torrent joins, reports `downloading`
> with `Progress == 0`, and never re-hashes the bytes that are plainly on disk.
> Both smoke tests call `GetFullPath()` / `toRealPath()` on their argument for
> this reason.

## Ownership and threading

* Every string returned by native code is freed with `nodestone_string_free`;
  every `NodestoneTorrentMeta` / `NodestoneDeliveryResult` / `NodestoneBatchResult`
  with its matching `nodestone_*_free`. The binding copies everything into fully
  managed objects **before** freeing, and does so in `try`/`finally`, so a throw
  in the middle of decoding cannot leak.
* `NodestoneClient` keeps the managed log and progress delegates in private
  fields for its whole lifetime. Native code stores a raw function pointer, which
  the GC cannot see; holding the delegate roots the thunk so it is never
  collected while native code can still call it.
* All strings cross the boundary as **UTF-8** bytes. The binding allocates inputs
  with `Marshal.AllocHGlobal` and frees them in `finally`; it deliberately avoids
  `ByValTStr`/`CharSet.Ansi` and `PtrToStringAnsi`, which would decode through the
  Windows ANSI code page and corrupt non-ASCII paths. See the class-level comment
  in `NativeMethods.cs` and `NodestoneOptions.cs` for the full rationale.
* `Dispose()` is idempotent and zeroes the native handle before destroying it, so
  a double dispose (or a dispose racing a call) throws
  `ObjectDisposedException` instead of touching freed memory. `Shutdown()` may be
  called before `Dispose()` without double-shutting-down the native client.

## Building via CMake (optional)

`CMakeLists.txt` hooks the binding into the main SDK build *without* making the
.NET SDK a hard requirement: it runs `find_program(DOTNET_EXECUTABLE dotnet)`
and simply returns (with a `STATUS` message) when no `dotnet` is present, so a
machine that only wants the C++ library still configures and builds cleanly.

When `dotnet` is found it adds three custom targets. They are custom (not `ALL`)
targets, so they never run on a plain `cmake --build` — you ask for them by
name:

```bash
cmake --build . --target nodestone_dotnet                # builds Nodestone.Sdk
cmake --build . --target nodestone_dotnet_smoke          # the no-network smoke test
cmake --build . --target nodestone_dotnet_seeding_smoke  # the seeding smoke test
```

Both smoke targets invoke `dotnet build` with the configuration derived from
`CMAKE_BUILD_TYPE` (`Release` for Release/RelWithDebInfo/MinSizeRel, `Debug`
otherwise).

Each smoke project is also registered with CTest. The test entry puts the SDK's
output directory and `NODESTONE_LIBTORRENT_RUNTIME_DIR` on `PATH` — nodestone.dll
needs libtorrent, and the CLR's own probing does not look there:

```bash
ctest -R nodestone.dotnet --output-on-failure
```
