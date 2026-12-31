# Nodestone Client SDK — .NET 绑定

`Nodestone.Sdk` 是 Nodestone Client SDK **C ABI（`nodestone`）** 的托管 C# 封装，目标框架为 `netstandard2.0`；同一个程序集可被 .NET Framework 4.7.2+ 以及 .NET 6/7/8 的启动器加载。

## 1. 原生库与加载

* native 库：`nodestone.dll`（Windows）、`libnodestone.so`（Linux）、`libnodestone.dylib`（macOS），由 `crates/nodestone-capi` 构建。
* 托管代码按裸名 P/Invoke（`[DllImport("nodestone")]`），由运行时套用各平台前缀/后缀；`NodestoneSdk.AbiVersion` 应返回 `0`。调用 `NodestoneSdk.NsfidForUrl` 或创建 `NodestoneClient` 时会校验 `nodestone_abi_version() == 0`，不匹配抛出 `NodestoneException`（`ErrorCode.Internal`）。
* OS 必须能找到 native 库及其依赖（libtorrent 等）。构建或测试时设置 `NODESTONE_NATIVE_DIR` 可让 smoke 的 csproj 把该目录下平台对应的原生库（Windows `nodestone.dll`，Linux/macOS `libnodestone.so*` 或 `libnodestone.dylib`）复制到输出目录；依赖库（libtorrent、OpenSSL 等）仍要另外能被加载器找到。运行时的加载器搜索路径：应用输出目录（`NATIVE_DLL_SEARCH_DIRECTORIES`）、Linux 的 `LD_LIBRARY_PATH`、macOS 的 `DYLD_LIBRARY_PATH`、Windows 的 `PATH`；`PATH` 在 Linux/macOS 上对 .NET 的 P/Invoke 查找不生效。找不到库抛 `DllNotFoundException`，缺符号抛 `EntryPointNotFoundException`。

## 2. 构建

```bash
dotnet build bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj -p:NodestoneSdkVersion=0.5.4
```

`NodestoneSdkVersion` 建议显式传成根 `Cargo.toml` 的 workspace 版本（上例为 `0.5.4`）；不传时构建只发警告，程序集不带版本号。smoke 项目可通过 `-p:NODESTONE_NATIVE_DIR=<目录>`（或同名环境变量）把 `nodestone.dll` 复制到输出目录。

## 3. 公开 API 与 C ABI 对应

C ABI 是基于 JSON 信封的不透明句柄接口：`nodestone_client_open(config_json, &error_json)`、`nodestone_client_call(op_json, ...)` 等。`NativeMethods.cs` 声明 P/Invoke，`NodestoneClient` 负责构造/解析 JSON（见 `Json.cs`）。

| 托管 API | C ABI 操作 |
| --- | --- |
| `Create(...)`, `Dispose()`, `Shutdown()` | `nodestone_client_open` / `nodestone_client_close` / `shutdown` |
| `RefreshManifest()`, `LocalRevision`, `ListTorrents()` | `refresh_manifest`, `local_revision`, `list_torrents` |
| `GetTorrentForUrl`, `GetTorrent`, `GetFile`, `GetFiles` | `get_torrent_for_url`, `get_torrent`, `get_file`, `get_files` |
| `DownloadFiles`, `FetchFiles` | `download_files`, `fetch_files`（进度回调与 `CancellationFlag`） |
| `SeedTorrent`, `PlanSeed`, `SeedDownloaded`, `SeedStatus`, `SeedState`, `ServiceSeed`, `PauseSeed`, `ResumeSeed`, `StopSeed` | `seed_torrent`, `plan_seed`, `seed_downloaded`, `seed_status`, `seed_state`, `service_seed`, `pause_seed`, `resume_seed`, `stop_seed` |
| `SeedVersion`（含 `assetsDir`/`librariesDir` 重载） | `seed_version` |
| `AddProvider`, `Providers`, `ProviderRevision` | `add_provider`, `provider_count`/`provider_at`, `provider_revision` |
| `SetOptions`, `OptionsJson` | `set_options`, `options_json` |
| `SetDownloadRateLimit`, `SetDownloadThreads` | `set_download_rate_limit`, `set_download_threads` |
| `SetPeersEnabled`, `SetWebSeedsEnabled` | `set_peers_enabled`, `set_web_seeds_enabled` |
| `SetTrackersEnabled` | `set_trackers_enabled` |
| `SetUploadLimits`, `UploadLimits`, `UploadedToday`, `RemainingDailyUpload`, `CacheSize` | `set_upload_limits`, `upload_limits`, `uploaded_today`, `remaining_daily_upload`, `cache_size` |
| `GetUploadPolicy`, `SetUploadPolicy`, `GetNetworkCost`, `SetNetworkCost` | `upload_policy`, `set_upload_policy`, `network_cost`, `set_network_cost` |
| `Prune`, `Diagnostics` | `prune`, `diagnostics` |
| `SetLogCallback` | `nodestone_client_set_log_callback`（持久回调，可在任意日志线程触发） |
| `NodestoneSdk.AbiVersion` / `SdkVersion` / `LibtorrentVersion` / `NcpVersion` / `DefaultCompassUrl` / `DefaultMetadataBaseUrl` / `NsfidForUrl` | `nodestone_abi_version` / `nodestone_version` / `nodestone_libtorrent_version` / `nodestone_ncp_version` / 默认地址 / `nodestone_nsfid_for_url` |

补充约定：

* `GetTorrent(..., targetPath)` 把 `targetPath` 映射到 `get_torrent` 的可选 `target_path`（仅用于 direct-file 投递）；`GetTorrentForUrl` 没有目标路径参数。
* `Provider.ModloaderFabric()`、`Provider.ModloaderForge()`、`Provider.ModloaderNeoforge()` 对应官方三个 modloader 命名空间，可与 `Provider.Minecraft()` 一起传给 `NodestoneClient.Create(IEnumerable<Provider>, ...)`；`TorrentListing.Namespace` 标出每条种子来自哪个命名空间。
* `GetFile(url, targetPath)` 与 `GetFiles` 只调用 `get_file` / `get_files` 解析本地路径，不下载或校验文件内容；`targetPath` 只用于选择解析得到的目标路径。
* `SetOptions` 只修改本次 `NodestoneOptions` 中设置的字段；`OptionsJson()` 返回当前生效的选项 JSON。启动后不可变的字段在运行期修改会被核心拒绝。
* `NodestoneOptions` 覆盖全部选项字段，所有属性可空，`null` 保持核心默认值：`ManifestTtlSeconds`、`ConnectTimeoutSeconds`、`RequestTimeoutSeconds`、`MaxManifestBytes`、`MaxTorrentBytes`、`MaxSourcesToTry`、`StallTimeoutSeconds`、`MaxParallelTorrents`、`SessionStatePath`、`ListenPortStart`、`ListenPortEnd`、`ExtraTrackers`、`EnableDht`、`EnableLsd`、`MaxWebSeedConnections`（默认 64）、`DownloadRateLimit`（0 不限，只限制 libtorrent peer/web-seed）、`EnablePeers`、`EnableWebSeeds`、`EnableTrackers`、`SourceFilter`、`UploadRateLimit`、`UploadLimits`、`FailFast`、`UserAgent`、`ClientId`、`MetadataVerification`（`VerifyDisabled` … `VerifyAuto`）、`MetadataBaseUrl`、`MetadataTimeoutSeconds`、`VersionMetadataIds`、`WebSeedStallTimeoutSeconds`、`WebSeedStallRateBytes`、`WebSeedDwellSeconds`、`WebSeedStallLimit`、`UploadPolicy`、`ProxyMode`、`ProxyUrl`、`ProxyNoProxy`、`TlsExtraRootCertificates`。
* `SetDownloadRateLimit(0)` 取消限速；`SetDownloadThreads(0)` 恢复默认 64；`SetPeersEnabled(false)` / `SetWebSeedsEnabled(false)` 断开对应连接但不丢失候选源，重开即重新连接；`SetTrackersEnabled(false)` 停止后续 tracker announce/scrape，不影响 peer、web seed、DHT 或 LSD。直链 HTTP 不受下载限速影响。
* 每日上传额度按 UTC 日切并跨会话累计，统计 libtorrent 种子上传字节；达到额度后硬阻断种子分片负载上传，直到日切或调高、取消额度。硬阻断仍放行握手、请求、控制消息与元数据扩展，以便下载继续，这些少量非分片字节仍可能计入上传统计。`UploadPolicy.UploadWhileDownloading` 的 SDK 默认值为 `true`（兼容既有接入）；需要下载期不上传时应在 `UploadPolicy` 中显式设为 `false`，SDK 会在任意网络类型的活动下载期间硬阻断分片上传，下载结束后解除该临时阻断，后续是否做种仍由 `SeedOnMetered` 与准入控制决定。此字段不禁止显式做种，也不改变上传限速或下载速率；额度按轮询采样，达到前最后一个间隔可能少量超出，推荐配方见核心文档的启动器接入指南。

## 4. 进度与取消

* 进度回调在调用线程同步触发，`nodestone_client_call` 返回后不再回调；终态帧 `terminal=true` 保证出现（含错误/取消）。
* 回调抛出异常会记录并在 native 调用返回后重新抛出。
* `SetLogCallback(callback)` 安装持久日志回调，接收该客户端所有日志（含调用返回后引擎或后台线程产生的日志），可在任意触发日志的线程运行，直到被替换、传 `null` 清除或 `Dispose()`；`null` 清除注册。回调必须线程安全且不要阻塞；在活动调用线程上抛出的异常会在 native 调用返回后重新抛出，其他线程上的异常被吞掉。替换、清除与 `Dispose()` 会等待旧回调在其他线程上的在飞调用返回，`Dispose()` 返回后不再触发回调。
* `CancellationFlag` 现为纯托管标志；取消时调用 `nodestone_cancel_cancel`；每个调用拥有独立的 `nodestone_cancel` 句柄。
* 进度 JSON 映射：`files_done/files_total/bytes_done/bytes_total/rate/upload_rate/download_rate/num_peers/num_seeds/torrent_count/total_upload/total_download`，以及 `current_nsfid`；`scope`、`item_index`、`terminal` 仅供内部解析。

## 5. 做种

`SeedTorrent(path, savePath?, contentPath?)` 返回 v2 info-hash。新 hash 的 `savePath` 与 `contentPath` 至少提供一个；两个都为空（包括只传 `path`）会以 `InvalidArgument` 失败；已在本会话中做种的 hash 直接返回，不检查目标路径。`PlanSeed(hash)` 返回 `SeedPlan`，`SeedDownloaded(hash)` 直接对已下载缓存做种。

`ServiceSeed(hash, runForMs = 1000)` 调用 `service_seed` 并返回 `SeedStatus` 快照：最多推进 `runForMs` 毫秒（负值按 0），遇到 `seeding`/`finished` 可提前返回，`error`/`stalled` 也通过状态的 `State` 返回；未知 hash 抛 `TorrentUnavailable`。它把 `runForMs` 直接传给 `service_seed` 的 `run_for_ms`。`SeedStatus(hash)` 通过 `seed_status` 列表查找，未知 hash 抛 `TorrentUnavailable`。`SeedState(hash)` 直接调用 `seed_state`。

`SeedVersion(versionJson, seedDir = null, fetchMissingMetadata = false)` 保留原有默认行为；`SeedVersion(versionJson, seedDir, assetsDir, librariesDir, fetchMissingMetadata = false)` 可显式传入资源与库目录，`null` 时由核心按默认目录查找。两个重载在未显式指定时都传 `fetch_missing_metadata = false`，而 C ABI 省略该字段时为 `true`，需要抓取缺失元数据时要显式传 `true`。

## 6. 注意事项

* C ABI 错误对象包含 `local_revision`；托管 `NodestoneException.LocalRevision` 在错误携带修订号时返回该修订号，未知时为 `-1`。同时提供 `Phase` 与 `Retryable` 属性。
* `BatchResult.FilesVerified` 与 `FilesUnverifiable` 来自 ABI 批量结果顶层的 `files_verified` / `files_unverifiable`；未启用元数据校验时两者均为 `0`。
* 批量调用在 `fail_fast` 开启时失败会抛出顶层异常；关闭时逐项失败保留在 `BatchResult.Failures` 中。

## 7. 本地验证状态

2026-12-19 在 Windows 本地使用 .NET SDK 10.0.405 验证：托管绑定编译通过（0 错误）；`Nodestone.Sdk.Smoke` 报告 ABI version 0 并输出 `All smoke checks passed.`，`Nodestone.Sdk.SeedingSmoke` 使用仓库内的 `bindings/test-fixtures/seeding` 夹具做种并输出 `== seeding smoke test passed ==`，两者均以退出码 0 通过。`.github/workflows/ci.yml` 在 Linux 与 Windows 上构建并运行这两个 smoke；`native-release.yml` 在 Linux/Windows/macOS 上构建、测试并打包（CI 使用 .NET 8.0.x）。

示例命令（需先构建 `nodestone` 及其 libtorrent/OpenSSL 依赖；`NODESTONE_NATIVE_DIR` 让 smoke 项目复制平台对应的原生库，依赖库放在 `LD_LIBRARY_PATH`、`DYLD_LIBRARY_PATH` 或 Windows 的 `PATH` 里）：

```bash
export NODESTONE_NATIVE_DIR="$PWD/target/debug"
export PATH="$PWD/target/debug:$PATH"
dotnet build bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -p:NodestoneSdkVersion=0.5.4
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj --no-build
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -p:NodestoneSdkVersion=0.5.4
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj --no-build -- bindings/test-fixtures/seeding
```
