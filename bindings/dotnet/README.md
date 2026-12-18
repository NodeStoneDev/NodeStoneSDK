# Nodestone Client SDK — .NET 绑定

`Nodestone.Sdk` 是 Nodestone Client SDK **C ABI 5（`nodestone5`）** 的托管 C# 封装，目标框架为 `netstandard2.0`；同一个程序集可被 .NET Framework 4.7.2+ 以及 .NET 6/7/8 的启动器加载。

## 1. 原生库与加载

* native 库：`nodestone5.dll`（Windows）、`libnodestone5.so`（Linux）、`libnodestone5.dylib`（macOS），由 `crates/nodestone-capi`（ABI generation 5）构建。
* 托管代码按裸名 P/Invoke（`[DllImport("nodestone5")]`），由运行时套用各平台前缀/后缀；`NodestoneSdk.AbiVersion` 应返回 `5`。
* OS 必须能找到 native 库及其依赖（libtorrent 等）。构建或测试时设置 `NODESTONE_NATIVE_DIR` 可让 smoke 的 csproj 把 `nodestone5.dll` 复制到输出目录；也可使用 `NATIVE_DLL_SEARCH_DIRECTORIES` 或 `PATH` / `LD_LIBRARY_PATH` / `DYLD_LIBRARY_PATH`。找不到库抛 `DllNotFoundException`，缺符号抛 `EntryPointNotFoundException`。

## 2. 构建

```bash
dotnet build bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj -p:NodestoneSdkVersion=0.5.0-pre.1
```

CMake 仍提供 `nodestone_dotnet` 等自定义 target（`EXCLUDE_FROM_ALL`）；`dotnet` 不存在时自动跳过。CMake 侧在存在 `nodestone5` 共享库 target 时使用其输出目录，否则接受 `-DNODESTONE_NATIVE_DIR=<目录>`。

## 3. 公开 API 与 ABI 5 对应

ABI 5 是基于 JSON 信封的不透明句柄接口：`ns5_client_open(config_json, &error_json)`、`ns5_client_call(op_json, ...)` 等。`NativeMethods.cs` 声明 P/Invoke，`NodestoneClient` 负责构造/解析 JSON（见 `Json.cs`）。

| 托管 API | ABI 5 操作 |
| --- | --- |
| `Create(...)`, `Dispose()` | `ns5_client_open` / `ns5_client_close` |
| `RefreshManifest()`, `LocalRevision`, `ListTorrents()` | `refresh_manifest`, `local_revision`, `list_torrents` |
| `GetTorrentForUrl`, `GetTorrent`, `GetFile`, `GetFiles` | `get_torrent_for_url`, `get_torrent`, `get_file`, `get_files` |
| `DownloadFiles`, `FetchFiles` | `download_files`, `fetch_files`（进度回调与 `CancellationFlag`） |
| `SeedTorrent`, `SeedStatus`, `SeedState`, `ServiceSeed`, `PauseSeed`, `ResumeSeed`, `StopSeed` | `seed_torrent`, `seed_status`, `seed_state`, `service_seed`, `pause_seed`, `resume_seed`, `stop_seed` |
| `SeedVersion` | `seed_version` |
| `AddProvider`, `Providers`, `ProviderRevision` | `add_provider`, `provider_count`/`provider_at`, `provider_revision` |
| `SetUploadLimits`, `UploadedToday`, `CacheSize` | `set_upload_limits`, `uploaded_today`, `cache_size` |
| `GetUploadPolicy`, `SetUploadPolicy`, `GetNetworkCost`, `SetNetworkCost` | `upload_policy`, `set_upload_policy`, `network_cost`, `set_network_cost` |
| `SetLogCallback` | `ns5_client_call` 的 `log_cb`（同步、调用线程） |

### ABI 5 没有对应操作（确定性抛 `NotSupportedException`）

* `SetOptions` / `OptionsJson`：核心从 0.5.0-pre.1 起不支持 `set_options` / `options_json`；请通过 `Create(..., NodestoneOptions)` 一次性传入选项。
* `Prune`、`Diagnostics`、`Shutdown`、`UploadLimits` getter、`RemainingDailyUpload`。
* `NodestoneSdk.NcpVersion`、`DefaultCompassUrl`、`DefaultMetadataBaseUrl`、`NsfidForUrl`。`NodestoneSdk.SdkVersion`、`LibtorrentVersion` 和新增的 `AbiVersion` 可用。
* `NodestoneOptions` 中无 ABI 5 字段的属性（`ManifestTtlSeconds`、`ConnectTimeoutSeconds`、`RequestTimeoutSeconds`、`MaxManifestBytes`、`MaxTorrentBytes`、`MaxSourcesToTry`、`UploadRateLimit`、`MetadataVerification`、`MetadataBaseUrl`、`MetadataTimeoutSeconds`、`VersionMetadataIds`、`WebSeedStallTimeoutSeconds`、`WebSeedStallRateBytes`、`WebSeedDwellSeconds`、`WebSeedStallLimit`）若设置为非 null，会在 `Create` 时抛 `NotSupportedException`；ABI 5 支持的选项包括 `EnableDht`、`EnableLsd`、`FailFast`、`ListenPortStart/End`、`ExtraTrackers`、`UserAgent`、`SessionStatePath`、`ClientId`、`MaxWebSeedConnections`、`SourceFilter`、`StallTimeoutSeconds`、`MaxParallelTorrents`、`UploadLimits`、`UploadPolicy`。
* `SeedTorrent(torrentFile, savePath: 非 null)`：ABI 5 只有 `path` 与 `content_path`，没有 `savePath`，非 null 时抛 `NotSupportedException`。
* `GetTorrent(..., targetPath)` 和 `GetTorrentForUrl` 的 `targetPath` 已映射到 ABI 5 `get_torrent` 可选 `target_path`（仅用于 direct-file）。
* `GetFile(url, targetPath)` 在 `targetPath == null` 时使用 `get_file`；`targetPath != null` 时通过 `download_files` 携带 `target_path` 实现（会下载文件）。

## 4. 进度与取消

* 进度回调在调用线程同步触发，`ns5_client_call` 返回后不再回调；终态帧 `terminal=true` 保证出现（含错误/取消）。
* 回调抛出异常会记录并在 native 调用返回后重新抛出。
* `Progress.CurrentNsfid` 在 ABI 5 进度 JSON 中没有对应字段，恒为空字符串。
* `CancellationFlag` 现为纯托管标志；取消时调用 `ns5_cancel_cancel`；每个调用拥有独立的 `ns5_cancel` 句柄。
* 进度 JSON 映射：`files_done/files_total/bytes_done/bytes_total/rate/upload_rate/download_rate/num_peers/num_seeds/torrent_count/total_upload/total_download`；`scope`、`item_index`、`terminal` 仅供内部解析。

## 5. 做种

`SeedTorrent(path, contentPath?)` 返回 v2 info-hash。`ServiceSeed(hash, runForMs)` 在 ABI 5 中通过定时器取消 `service_seed` 来模拟旧的“推进 runForMs 后返回快照”语义；`ServiceSeed(hash, 0)` 表示阻塞到完成/失败。`SeedStatus(hash)` 通过 `seed_status` 列表查找，未知 hash 抛 `TorrentUnavailable`。`SeedState(hash)` 直接调用 `seed_state`。

## 6. 注意事项

* ABI 5 错误对象不含 `local_revision`，因此托管 `NodestoneException.LocalRevision` 恒为 `-1`；新增 `Phase` 与 `Retryable` 属性。
* 批量失败条目只有错误码与消息，`BatchResult.FilesVerified/FilesUnverifiable` 恒为 `0`（ABI 5 无对应字段）。
## 7. 本地验证状态

2026-12-19 在 Windows 本地使用 .NET SDK 10.0.405 验证：托管绑定编译通过；`Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 均以退出码 0 通过（SeedingSmoke 使用仓库内的 `bindings/test-fixtures/seeding` 夹具）。尚未纳入 0.5 CI，Linux/macOS 构建与运行未验证。

示例命令（需先构建 `nodestone5.dll` 及其 libtorrent/OpenSSL 依赖；可用 `NODESTONE_NATIVE_DIR` 让 smoke 项目复制 `nodestone5.dll`，再把其依赖目录加入 `PATH`）：

```bash
dotnet build bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -p:NodestoneSdkVersion=0.5.0-pre.1
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj --no-build
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -p:NodestoneSdkVersion=0.5.0-pre.1
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj --no-build -- bindings/test-fixtures/seeding
```

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
