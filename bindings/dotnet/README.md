# Nodestone Client SDK — .NET 绑定

## 1. 产物与安装

`Nodestone.Sdk` 是 Nodestone Client SDK C ABI（`nodestone.dll`）的托管 C# 封装，目标框架为 `netstandard2.0`；同一个程序集可被 .NET Framework 4.7.2+ 以及 .NET 6/7/8 的启动器加载。

构建产物：

* `bindings/dotnet/Nodestone.Sdk/bin/Release/netstandard2.0/Nodestone.Sdk.dll`（`Debug` 同名），以及同名的 XML 文档。
* `Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 两个控制台冒烟程序。
* native 库 `nodestone.dll`（Windows）、`libnodestone.so`（Linux）、`libnodestone.dylib`（macOS），由 C++ 主构建产出。

托管程序集按裸名 P/Invoke（`[DllImport("nodestone")]`），OS 必须能找到 native 库。三个办法按省事程度排列：把库复制到输出目录（构建时设 `NODESTONE_NATIVE_DIR` 会自动复制）→ 设 `NATIVE_DLL_SEARCH_DIRECTORIES` → 放进 `PATH` / `LD_LIBRARY_PATH`。找不到库抛 `DllNotFoundException`，找到库但缺符号抛 `EntryPointNotFoundException`。

```bash
dotnet build Nodestone.Sdk/Nodestone.Sdk.csproj -c Release
cmake --build build --target nodestone_dotnet   # 版本号由 CMake 注入
```

版本号只在 SDK 根 `CMakeLists.txt` 的 `project(... VERSION ...)` 定义，CMake 通过 `-p:NodestoneSdkVersion=x.y.z` 传入（`x.y.z` 即 SDK 版本）；不走 CMake 直接 `dotnet build` 会因缺版本号而警告。完整步骤见 [构建文档](../../docs/building.md)。

## 2. 最小可运行示例

`Provider.Minecraft()` 是内置预置；下面的示例创建客户端、取一个文件，再批量下载两个文件并打印结果。

```csharp
using System;
using System.IO;
using Nodestone;

Provider provider = Provider.Minecraft();
NodestoneOptions options = new NodestoneOptions { MaxWebSeedConnections = 64 };

using NodestoneClient client = NodestoneClient.Create(
    provider, cacheDir: "./cache", downloadDir: "./downloads", options: options);

string path = client.GetFile("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
Console.WriteLine(path);

BatchResult batch = client.DownloadFiles(
    new[]
    {
        new FileRequest("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
                        Path.GetFullPath("meta/version_manifest_v2.json")),
        new FileRequest("https://libraries.minecraft.net/com/mojang/brigadier/1.0.0/brigadier-1.0.0.jar"),
    },
    (sender, e) =>
    {
        Console.WriteLine($"{e.Progress.FilesDone}/{e.Progress.FilesTotal} {e.Progress.Fraction:P0}");
        return true;
    });

foreach (FileResult f in batch.Files)
    Console.WriteLine($"{f.Nsfid} -> {f.LocalPath}");
foreach (var kv in batch.Failures)
    Console.WriteLine($"FAILED {kv.Key}: {kv.Value}");
```

## 3. API 表

| 成员 | 用途 |
| --- | --- |
| `NodestoneClient.Create(provider, cacheDir, downloadDir, options?)` | 打开会话；`options` 传 `null` 用默认值。 |
| `RefreshManifest()` / `LocalRevision` | 拉取并校验 `latest.json`；返回当前修订号。 |
| `GetFile(url, targetPath?)` | 解析单个文件，返回落盘路径。 |
| `GetFiles(urls)` / `DownloadFiles(requests, onProgress?, cancel?)` / `FetchFiles(requests, onProgress?, cancel?)` | 批量下载：只给 URL、给 `(NSFID 或 URL, 目标路径)`，或“整包拉取”。 |
| `GetTorrentForUrl(url)` / `GetTorrent(hash, targetPath?)` | 返回 `DeliveryResult`，`Kind` 为 `Torrent` 或 `DirectFile`。 |
| `SeedTorrent` / `SeedStatus` / `ServiceSeed` / `PauseSeed` / `ResumeSeed` / `StopSeed` | 做种接口，见第 6 节。 |
| `Diagnostics()` / `Prune()` / `CacheSize` | 诊断快照、清理缓存、缓存字节数。 |
| `SetUploadLimits(limits)` / `UploadLimits` | 上传限速与每日额度。 |
| `NodestoneSdk.SdkVersion` / `NcpVersion` / `LibtorrentVersion` | 进程级版本串。 |
| `NodestoneSdk.NsfidForUrl(url)` | 预计算 NSFID，不必先建客户端。 |
| `NodestoneException` | 非零 native 状态的异常，带 `Code` / `OrigUrl` / `Nsfid` / `LocalRevision`。 |

## 4. 错误码映射

单次调用失败抛 `NodestoneException`，`Code` 是 `ErrorCode`；批量调用的失败**不抛异常**，而是落在 `BatchResult.Failures`（`IReadOnlyDictionary<string, ErrorCode>`）。最常见的一些：

| `ErrorCode` | 值 | 在本绑定中的表现 |
| --- | --- | --- |
| `InvalidArgument` | 1 | 参数为空或不合法（空 NSFID、非法 URL、重复命名空间） |
| `NotInitialised` | 2 | `Shutdown()` 之后再做下载 |
| `SourceUnreachable` | 10 | 清单源不可达；TLS 证书校验失败也归这里 |
| `NoUsableSource` | 12 | 所有源都没通过清单校验 |
| `NotFound` | 20 | URL 不在清单；异常带 `OrigUrl` / `Nsfid` / `LocalRevision` |
| `TorrentUnavailable` | 30 | 种子取不到，或 `hash` 已不在会话里 |
| `TorrentInvalid` | 31 | `.torrent` 解析失败，或不含 v2 info-hash |
| `Cancelled` | 33 | 进度回调返回 `false`，或 `CancellationFlag` 被置位 |
| `StorageFailure` | 40 | 缓存/目标目录不可写，或 `.torrent` 文件读不了 |
| `DiskFull` | 45 | 目标盘空间不足（下载前预检或写入时遇到磁盘已满） |
| `Internal` | 99 | 未归类的内部错误 |

注意 `99` 在 .NET 枚举里叫 `Internal`，C++ 枚举里叫 `InternalError`。完整表见 [C API 文档](../../docs/c-api.md)。

## 5. 线程与生命周期

* 进度与日志回调在 SDK 自己的回调线程上触发，不在调用线程；碰 UI 要自己 marshal 回 UI 线程。
* 进度回调返回 `false`（或把 `e.Cancel` 置为 `true`）会中止传输，并以 `Cancelled` 收尾。
* 绑定把 `ProgressCallback` / `LogCallback` 委托保存在客户端的私有字段里；自行保存裸函数指针时必须由调用方 root 住委托，否则 GC 回收后回调会崩。
* `Dispose()` 幂等：先把 native 句柄置零再销毁，重复调用直接返回；`Dispose()` 之后再调用成员抛 `ObjectDisposedException`。
* `Shutdown()` 只停会话、不释放句柄，可重复调用；之后再做下载由 native 返回 `NotInitialised`。
* 同一客户端的批调用会串行排队，不要指望并发调用提速。

## 6. 做种

`NodestoneClient` 也能作为 BitTorrent v2 种子。六个方法与 C ABI 一一对应：

`SeedTorrent(torrentFile, savePath?, contentPath?)` 加入种子并返回 v2 info-hash；首次加入或文件指纹失效时会重新哈希磁盘上已有的数据，客户端正常关闭后若文件大小/mtime 未变则复用 `<session_state_path>/fastresume/` 中的 resume 状态跳过校验。`ServiceSeed(hash, runForMs)` 推进它并返回快照（不调用就一直停在 `checking`）；`SeedStatus(hash)` 只读；`PauseSeed` / `ResumeSeed` 立即生效、不重新校验；`StopSeed` 把种子移出会话并删除它的 fastresume 缓存，文件留在磁盘。

`content_path` 指向**载荷本身**：多文件种子给文件树的根目录，单文件种子给那个文件的绝对路径；重新做种自己下载过的数据时传 `downloadDir` 即可。路径必须是规范化的绝对路径——含 `..` 时 libtorrent 根本不会解析，表现为种子加入成功、`Progress` 一直为 `0`。

载荷与种子不匹配不抛异常：种子正常加入，`State` 停在 `downloading` 去补缺失分片。详见 [做种文档](../../docs/seeding.md)。

## 7. 与 C++ 的差异与坑

* **命名冲突。** 命名空间叫 `Nodestone`，静态类叫 `NodestoneSdk`：若静态类型也叫 `Nodestone`，从全局命名空间写 `Nodestone.SdkVersion` 会被解析成命名空间成员而编译失败（CS0234）。入口是 `NodestoneClient.Create(...)`，版本串走 `NodestoneSdk.SdkVersion`。
* **三态参数。** `bool?` 的 `null` 表示“用默认值”，`false` 表示显式关闭（线上传 `-1`）；数值型 `null` 或 `0` 表示默认。
* **批量失败不抛。** 逐项结果在 `BatchResult.Files`，失败在 `BatchResult.Failures`；只有整体性错误才抛 `NodestoneException`。
* **字符串手工 UTF-8 编组。** 输入用 `Marshal.AllocHGlobal` 分配、在 `finally` 释放；绝不能用 `Encoding.Default`，Windows ANSI 代码页会毁掉非 ASCII 路径。
* **错误枚举名。** 99 在 .NET 是 `Internal`，在 C++ 是 `InternalError`；比较时别按名字照抄。
* **逐字段编组。** `NodestoneOptions` 一个字段一个字段送进 native 结构体，两边靠字段顺序与名字对齐，没有编译期校验。冒烟测试用 `MaxWebSeedConnections = 7` 加 `OriginOnly` 建客户端，再断言 `Diagnostics()` 能读回这两项。
* **吞吐杠杆。** `MaxWebSeedConnections` 是单项影响最大的旋钮：Nodestone 种子是纯 HTTP 的，每个版本带很多 URL 种子，libtorrent 默认的 3 会让大部分源闲着。
* **`SourceFilter`。** `All` 让 origin 与镜像竞争，`MirrorsOnly` 不碰 origin，`OriginOnly` 忽略镜像。
* **做种状态是字符串。** 用 `SeedStatus.StateSeeding` 等常量比较，不要自己拼字面量。

## 8. 平台与架构

* `netstandard2.0` 程序集：.NET Framework 4.7.2+ 与 .NET 6/7/8+ 都能加载；冒烟工程目标为 `net8.0`。
* native 库位数必须与宿主进程一致：x64 进程配 x64 的 `nodestone.dll`，arm64 同理。
* Windows 用 `PATH` 找 `nodestone.dll`；Linux 用 `LD_LIBRARY_PATH` 找 `libnodestone.so`；macOS 用 `DYLD_LIBRARY_PATH` 找 `libnodestone.dylib`。
* 只有检测到 `dotnet` 时 CMake 才注册 `nodestone_dotnet` 等目标；没有 .NET SDK 的机器仍可只构建 C++ 库。
* 加载失败分两类：`DllNotFoundException` 是根本没找到库，`EntryPointNotFoundException` 是找到了但符号对不上（版本不匹配）。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
