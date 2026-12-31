# Nodestone Client SDK — Java 绑定

## 1. 产物与安装

`io.nodestone.sdk` 是对 Nodestone JSON C ABI（`include/nodestone/nodestone.h`，动态库 `nodestone`）的 JNI 薄封装：Java 类负责构造配置/参数 JSON 和承载结果，实际工作都在 `src/main/native/nodestone_jni.cpp` 里。`nodestone` 库由 Cargo 构建（`cargo build -p nodestone-capi`）。

Java 绑定由 CI 在 Linux 和 Windows 上构建 JNI 并运行 smoke 测试（`.github/workflows/ci.yml`）；`native-release.yml` 还会在 Linux/Windows/macOS 上构建并打包。本地验证状态见第 11 节。

构建产物位于所选构建目录（例如 `build-binding-java`）：

* `nodestone_jni.dll`（Windows；目标名特意不带 `lib` 前缀，好让 `System.loadLibrary("nodestone_jni")` 能找到）；CMake 会把 `nodestone.dll` 复制到它旁边。
* `nodestone-sdk.jar`（由 `cmake --build <构建目录> --target jar` 生成；只有找到 `jar` 工具时才有这个目标）。
* `classes` 与 `test-classes`。

native 库加载顺序：`-Dnodestone.jni.path=/绝对路径/nodestone_jni.dll`（Linux 为 `libnodestone_jni.so`，macOS 为 `libnodestone_jni.dylib`）→ `System.loadLibrary("nodestone_jni")`（即 `java.library.path`）→ jar 所在目录。三条都失败时 `UnsatisfiedLinkError` 会列出试过的每个位置。

```bash
cargo build -p nodestone-capi                 # 先构建 nodestone（target/debug 或 target/release）
cmake -S bindings/java -B build-binding-java -G Ninja
cmake --build build-binding-java --target nodestone_jni
```

需要 JDK 17 或更新（CI 使用 17；含 JNI 头文件与导入库；生成的 Java 类文件目标版本为 17）。`find_package(JNI REQUIRED)` 找不到 JDK 时配置直接失败；找到 JNI 但没有 `javac`/`jar` 时只构建 native `nodestone_jni`，跳过 Java 类与测试目标。CMake 在 `target/debug`、`target/release`、`build` 下查找 `nodestone` 导入库，也可用 `-DNODESTONE_LIBRARY=<路径>` 指定。普通 Cargo 构建会从 crates.io 获取 `libtorrent-ns-sys` 的预编译原生包，不需要手工设置 libtorrent/Boost/OpenSSL 前缀，也不需要 `NODESTONE_TRIM_LEVEL`；裁剪级别由原生包记录。需要自建原生包或指定自定义前缀（`NODESTONE_LIBTORRENT_NS_PREFIX` 等）时见仓库的 [docs/building.md](../../docs/building.md)。

## 2. 最小可运行示例

```java
import io.nodestone.sdk.*;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.List;
import java.util.Map;

Path cacheDir = Paths.get("./cache");
Path downloadDir = Paths.get("./downloads");
String jarTarget = downloadDir.toAbsolutePath().resolve("libs/brigadier-1.0.0.jar").toString();

Provider provider = Provider.minecraft();
Options options = Options.builder()
        .maxWebSeedConnections(64)
        .sourceFilter(SourceFilter.MIRRORS_ONLY)
        .build();

try (NodestoneClient client = NodestoneClient.create(provider, cacheDir, downloadDir, options)) {
    System.out.println(client.getFile("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"));

    BatchResult batch = client.downloadFiles(
            List.of(
                    FileRequest.to("https://libraries.minecraft.net/com/mojang/brigadier/1.0.0/brigadier-1.0.0.jar", jarTarget),
                    FileRequest.of("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")),
            progress -> {
                System.out.println(progress.filesDone() + "/" + progress.filesTotal());
                return true;
            });

    for (FileResult file : batch.files())
        System.out.println(file.nsfid() + " -> " + file.localPath());
    for (Map.Entry<String, ErrorCode> entry : batch.failures().entrySet())
        System.out.println("FAILED " + entry.getKey() + ": " + entry.getValue());
}
```

`FileRequest.of(url)` 让 SDK 从 URL 推导目标路径，`FileRequest.to(url, path)` 用你给的绝对路径；两者可以混在同一个列表里。

需要 Fabric、Forge、NeoForge 文件时，用 `Provider.modloaderFabric()`、`Provider.modloaderForge()`、`Provider.modloaderNeoforge()` 取代 `Provider.minecraft()`，或把多个 Provider 一起传给 `NodestoneClient.create(List<Provider>, ...)`；`TorrentListing.namespace()` 标出每条种子来自哪个命名空间。

`BatchResult.filesVerified()` / `filesUnverifiable()` 来自 ABI 批量结果顶层的 `files_verified` / `files_unverifiable`；未启用元数据校验时两者均为 0。

## 3. API 表

| 成员 | 用途 |
| --- | --- |
| `NodestoneClient.create(provider(s), cacheDir, downloadDir, options?)` | 打开会话，发送一次 `nodestone_client_open` 配置 JSON。 |
| `refreshManifest()` / `localRevision()` | 刷新清单；返回当前修订号。 |
| `getFile(url)` / `getFile(url, targetPath)` | 只解析本地落盘路径，不下载或校验内容；`targetPath` 仅作为目标路径传给 `get_file`。 |
| `getFiles(urls)` / `downloadFiles(requests, listener?)` / `fetchFiles(urls, listener?)` | 批量下载入口；逐项失败保留在 `BatchResult` 中。 |
| `getTorrentForUrl(url)` / `getTorrent(hash, targetPath?)` | 返回 `DeliveryResult`；`isTorrent()` 区分种子与直接文件。 |
| `seedTorrent(torrentFile[, savePath][, contentPath])` | 加入做种；新 hash 的 `savePath` 与 `contentPath` 至少提供一个，已在会话中的 hash 直接返回，见第 6 节。 |
| `planSeed(hash)` / `seedDownloaded(hash)` | 规划本地做种 / 对已下载缓存直接做种。 |
| `seedStatus` / `serviceSeed(hash[, runForMs])` / `pauseSeed` / `resumeSeed` / `stopSeed` | 做种控制，见第 6 节。`serviceSeed` 最多推进 `runForMs` 毫秒（默认 1000）并返回状态快照。 |
| `seedVersion(versionJson, seedDir[, fetchMetadata])` / `seedVersion(versionJson, seedDir, assetsDir, librariesDir[, fetchMetadata])` | 按版本批量做种，返回 `SeedVersionResult`，见第 6.1 节。 |
| `seedState(hash)` | 查询单个种子的状态名（`checking`、`downloading`、`seeding`、`finished`、`stalled`、`error` 或 `unknown`）。 |
| `listTorrents()` | 按清单顺序列出可解析的种子（不展开文件树），见第 7 节。 |
| `setUploadLimits(limits)` / `uploadLimits()` / `uploadedToday()` / `remainingDailyUpload()` | 上传限速、每日额度与当日用量；按 UTC 累计并持久化，达到每日额度后硬阻断种子分片负载上传。 |
| `uploadPolicy()` / `setUploadPolicy(policy)` / `networkCost()` / `setNetworkCost(cost)` | 上传策略与网络计费状态。 |
| `setOptions(options)` / `optionsJson()` | 运行中修改选项（未设置字段保持原值）与读取生效选项 JSON。 |
| `setDownloadRateLimit(bytesPerSecond)` / `setDownloadThreads(n)` | 运行中调整 libtorrent 下载限速（0 不限）与 web-seed 并发预算（0 使用默认 64）。 |
| `setPeersEnabled(enabled)` / `setWebSeedsEnabled(enabled)` | 运行中独立开关 BitTorrent peer 与 HTTP web seed；关闭会断开对应连接，重开保留候选源。 |
| `setTrackersEnabled(enabled)` | 运行中开关 tracker announce 与 scrape；关闭立即停止后续请求与定时器，重开恢复，不影响 peer、web seed、DHT 或 LSD。 |
| `prune()` / `diagnostics()` / `shutdown()` / `cacheSize()` | 清理过期缓存、诊断 JSON、提前关闭会话、缓存字节数。 |
| `setLogListener(listener)` | 持久日志监听器，接收调用期间及后台线程产生的日志，传 `null` 清除。 |
| `close()` / `isClosed()` | 关闭会话（幂等），取消在飞操作并释放句柄。 |
| `Nodestone.sdkVersion()` / `ncpVersion()` / `libtorrentVersion()` / `nsfidForUrl(url)` / `defaultCompassUrl()` / `defaultMetadataBaseUrl()` | 进程级版本、NSFID 与默认地址。 |
| `NodestoneException` | 非受检异常，带 `errorCode()` / `rawCode()` / `origUrl()` / `nsfid()` / `localRevision()`。 |

以上成员均已映射到 `nodestone` C ABI；`Nodestone.defaultCompassUrl()` 和 `Nodestone.defaultMetadataBaseUrl()` 返回 SDK 内置默认值，`Nodestone.nsfidForUrl(url)` 可直接计算 NSFID。

## 4. 错误码映射

失败以 `NodestoneException`（`RuntimeException`）抛出；`errorCode()` 给枚举，`rawCode()` 给数字。批量调用的逐项失败不抛，在 `batch.failures()` 里，`batch.rawFailureCodes()` 保留原始数字。单次操作错误对象中的 `orig_url` / `nsfid` 分别映射到 `origUrl()` / `nsfid()`；`localRevision()` 返回错误对象携带的 `local_revision`，未知时为 `-1`。

| `ErrorCode` | 值 | 在本绑定中的表现 |
| --- | --- | --- |
| `INVALID_ARGUMENT` | 1 | 参数为空、JSON 解析失败或不合法 |
| `NOT_INITIALISED` | 2 | 客户端未初始化或句柄无效 |
| `SOURCE_UNREACHABLE` | 10 | 清单源不可达；TLS 证书校验失败也归这里 |
| `MANIFEST_REJECTED` | 11 | 清单验签/格式被拒 |
| `NO_USABLE_SOURCE` | 12 | 所有源都没通过清单校验 |
| `REVISION_ROLLBACK` | 13 | 清单修订号回退 |
| `INTEGRITY_FAILURE` | 14 | 内容完整性校验失败 |
| `NOT_FOUND` | 20 | URL 不在清单 |
| `TORRENT_UNAVAILABLE` | 30 | 种子取不到，或 `hash` 已不在会话里 |
| `TORRENT_INVALID` | 31 | `.torrent` 解析失败，或不含 v2 info-hash |
| `DOWNLOAD_FAILED` | 32 | 下载失败（`service_seed` 的 error/stalled 作为状态返回） |
| `CANCELLED` | 33 | 监听器返回 `false`，或传输被取消 |
| `STORAGE_FAILURE` | 40 | 缓存/目标目录不可写 |
| `SIGNATURE_FAILURE` | 41 | 清单签名验证失败 |
| `CA_BUNDLE_MISSING` | 42 | 缺少 CA 证书 |
| `UPLOAD_DISABLED` | 43 | 当前网络/策略禁止上传（如计量网络下关闭做种） |
| `METADATA_UNAVAILABLE` | 44 | 清单里没有该版本的任何文件（`seedVersion`）；通常意味着清单覆盖的是另一套发行版 |
| `DISK_FULL` | 45 | 目标盘空间不足 |
| `INTERNAL` | 99 | 未归类的内部错误 |

`ErrorCode.fromCode(int)` 从不抛异常：不认识的数字返回 `UNKNOWN(-1)`，这是 Java 独有的常量。完整表见 [C ABI 文档](../../include/nodestone/nodestone.h)。

## 5. 线程与生命周期

* 进度回调在**发起调用的线程上同步触发**，native 调用返回后不会再回调。日志监听器是持久的：注册后接收该客户端的所有日志，包括调用返回后由引擎或后台线程产生的日志，直到被替换、传 `null` 清除或 `close()`。它可在任意触发日志的 native 线程上执行，JNI 会按需把线程 attach 到 JVM（守护线程）并在返回后 detach，因此监听器必须线程安全、不要阻塞，也不要回调同一客户端（包括 `close()`）。
* `onProgress` 返回 `false` 时，JNI 通过该次调用的 cancel 句柄取消操作，最终表现为 `CANCELLED`。
* 监听器抛异常不会被静默吞掉：JNI 层先清零 JVM 异常，把它当作中止继续清理，再在调用线程重抛同一个异常。
* 日志监听器抛出的异常会被 JNI 层描述并吞掉，不影响 SDK 调用。`setLogListener` 替换或清除监听器时会等待旧监听器在其他线程上已开始执行的回调返回；`close()` 先清除持久回调并等待在飞回调，再释放句柄和全局引用，返回后不会再回调 Java。
* `close()` 幂等：先对在飞调用发出取消，等 native 调用返回后再释放句柄；之后的新调用抛 `IllegalStateException`。在飞调用返回 `CANCELLED`。
* `nodestone_client_close` 不等待在飞调用结束，而是由正在执行的调用持有内部引用保持状态存活；Java 绑定仍在关闭前主动取消，避免长时间阻塞。

## 6. 做种

`seedTorrent(torrentFile, savePath, contentPath)` 加入种子，立即返回 v2 info-hash；首次加入或文件指纹失效时会重新哈希磁盘上已有的数据。`seed_torrent` 的 `save_path` 与 `content_path` 都支持，新 hash 至少提供一个：两个参数都为空（包括单参数 `seedTorrent(file)` 和 `seedTorrent(file, null)`）会以 `InvalidArgument` 拒绝；`content_path` 优先于 `save_path`。已在本会话中做种的 hash 会直接返回其 info-hash，不要求目标路径。

`serviceSeed(hash[, runForMs])` 调用 `service_seed`，最多推进 `runForMs` 毫秒（默认 1000）后返回 `SeedStatus` 快照；遇到 `seeding` 或 `finished` 可提前返回，`error`/`stalled` 也会体现在返回的 `state()` 中，未知 hash 抛 `TorrentUnavailable`。`seedStatus` 只读；`pauseSeed` / `resumeSeed` 立即生效；`stopSeed` 把种子移出会话，文件留在磁盘。

`contentPath` 指向**载荷本身**：多文件种子给文件树的根目录，单文件种子给那个文件的绝对路径；重新做种自己下载过的数据时传 `downloadDir`。路径必须是规范化的绝对路径——含 `..` 时 libtorrent 根本不解析，表现为种子加入成功、`progress()` 一直为 `0`。

载荷与种子不匹配不抛异常：种子正常加入，`state()` 停在 `downloading` 去补缺失分片。详见 [做种文档](../../docs/seeding.md)。

### 按版本批量做种

`seedVersion(versionJson, seedDir, fetchMissingMetadata)` 调用 `seed_version` 操作，返回 `SeedVersionResult`：

```java
SeedVersionResult result = client.seedVersion(versionJson, seedDir.toString(), true);
System.out.println(result.versionId() + "：" + result.torrentsAdded() + " 个种子、"
        + result.filesSeeded() + " 个文件已进入会话，" + result.filesMissing() + " 个缺失");

result.torrentHashes();  // 进会话的 v2 info-hash
result.missing();        // 磁盘上没有、因此做不了种的文件
result.unknown();        // 元数据里查不到哈希、无法判断的文件
```

`seed_version` 还接受 `assets_dir` 与 `libraries_dir`：使用 `seedVersion(versionJson, seedDir, assetsDir, librariesDir, fetchMissingMetadata)` 显式传入，或使用四参数重载 `seedVersion(versionJson, seedDir, assetsDir, librariesDir)`（`fetchMissingMetadata` 为 `false`）；任一目录传 `null` 时由核心按 `seedDir` 下的默认目录查找。旧的三参数与两参数重载保留，`fetchMissingMetadata` 仍默认为 `false`（C ABI 省略该字段时为 `true`），需要抓取缺失元数据时必须显式传 `true`。`seedDir` 省略时核心把 `version_json` 所在目录当作做种根目录。该操作与普通做种共用上传准入，网络/策略不允许上传时抛 `UPLOAD_DISABLED`（43）。

## 7. 枚举清单与默认地址

`listTorrents()` 按清单顺序列出当前可解析的全部种子：

```java
for (TorrentListing listing : client.listTorrents()) {
    System.out.println(listing.torrentHash() + " " + listing.name() + " "
            + listing.deliveryKind() + " " + listing.totalSize());
}
```

每条给出所属命名空间（`namespace()`）、info-hash、磁力显示名、投递方式（`integrated` / `url` / `magnetic`）、第一个 `.torrent` 地址与磁力链接；多个 Provider 的种子按 Provider 顺序列出，同一哈希只出现一次。它是“清单”，不是 `TorrentMeta`：**不展开文件树**；`totalSize()` 在 `getTorrent(...)` 展开该种子之前可能是 `-1`。数据来自已验签的清单（缓存里没有时先刷新并验签），因此列出来的东西此刻都能被 `getTorrent()` 解析。

`Nodestone.defaultCompassUrl()` 与 `Nodestone.defaultMetadataBaseUrl()` 返回 SDK 内置默认地址；`Nodestone.nsfidForUrl(url)` 可直接计算 NSFID。

## 8. 调参：`Options`

`Options` 接受与 C ABI 同名的一组顶层键；未知字段会被核心拒绝（`INVALID_ARGUMENT`）。`Options.builder()` 覆盖全部字段，未设置的字段不发送 JSON；除有独立含义的字段外，`0`、`null` 与 `TriState.DEFAULT` 按未设置处理。`downloadRateLimit` 用单独的 `hasDownloadRateLimit()` 区分“未设置”和显式 `0`（不限）：

```java
Options options = Options.builder()
        .manifestTtlSeconds(0)                         // 0 = 默认
        .connectTimeoutSeconds(10)
        .requestTimeoutSeconds(20)
        .maxManifestBytes(33554432L)
        .maxTorrentBytes(33554432L)
        .maxSourcesToTry(4)
        .enableDht(Options.TriState.ENABLED)           // DEFAULT / ENABLED / DISABLED
        .enableLsd(Options.TriState.DISABLED)
        .failFast(Options.TriState.DEFAULT)
        .listenPorts(6881, 6889)
        .extraTrackers(List.of("udp://tracker.example:80/announce"))
        .sessionStatePath("./state")
        .userAgent("MyClient/1.0")
        .clientId("my-client")
        .maxWebSeedConnections(64)                     // 0 = 默认（64）
        .downloadRateLimit(0)                          // 显式 0 = 不限；不调用则不发送
        .enablePeers(Options.TriState.ENABLED)         // DEFAULT / ENABLED / DISABLED
        .enableWebSeeds(Options.TriState.ENABLED)
        .enableTrackers(Options.TriState.ENABLED)
        .sourceFilter(SourceFilter.ALL)                // ALL / MIRRORS_ONLY / ORIGIN_ONLY
        .stallTimeoutSeconds(45)                       // 0 = 默认（30），<0 = 关闭
        .maxParallelTorrents(4)                        // 0 = 默认（8），<0 = 不限
        .uploadLimits(UploadLimits.of(1024, 0))         // 0 = 不限
        .uploadPolicy(UploadPolicy.of(false, true, true))
        .metadataVerification(Options.VERIFY_AUTO)      // DISABLED / MOJANG / BMCLAPI / AUTO
        .metadataBaseUrl("https://example.invalid/metadata")
        .metadataTimeoutSeconds(15)
        .versionMetadataIds("1.20.1")
        .webSeedStallTimeoutSeconds(30)
        .webSeedStallRateBytes(512)
        .webSeedDwellSeconds(60)
        .webSeedStallLimit(3)
        .proxy("auto", null, null)                     // auto / disabled / explicit
        .tlsExtraRootCertificates(List.of("/path/ca.pem"))
        .build();
```

* `maxWebSeedConnections` 是吞吐的第一杠杆：Nodestone 的种子是纯 HTTP、暴露大量 URL 种子；默认 64。
* `downloadRateLimit` 只限制 libtorrent 的 peer/web-seed 流量，直链 HTTP 不受影响；`enablePeers` / `enableWebSeeds` 可独立关闭，关闭后对应连接会被断开，重新开启保留候选源；`enableTrackers` 控制 announce 与 scrape，不改变其他发现和传输开关。
* `sourceFilter` 的 Java 枚举经绑定映射为 `"mirror"` / `"origin"`，`ALL` 不发送该字段（核心默认 `"both"`）。
* `uploadPolicy` 对应核心 `upload_policy`（`seed_on_metered`、`upload_while_downloading`、`detect_network_cost`）；`Options.uploadPolicy()` 默认 `UploadPolicy.DEFAULT`（`false/true/true`），该字段的默认值用于兼容既有接入。需要下载期不上传时必须在 `UploadPolicy` 中显式传入 `uploadWhileDownloading=false`；SDK 会在任意网络类型的活动下载期间硬阻断分片上传，此字段不禁止显式做种，两种推荐配方见核心文档的启动器接入指南。
* 每日上传额度按 UTC 日切并跨会话累计，统计 libtorrent 种子上传字节；达到额度后硬阻断种子分片负载上传，直到日切或调高、取消额度。硬阻断仍放行握手、请求、控制消息与元数据扩展，以便下载继续，这些少量非分片字节仍可能计入上传统计。`upload_while_downloading=false` 时客户端有活动 torrent 下载期间硬阻断分片上传，下载结束后解除该临时阻断，后续是否做种仍由 `seed_on_metered` 与准入控制决定；不改变上传限速或下载速率。额度按轮询采样，达到前最后一个间隔可能少量超出。
* `setOptions(options)` 只修改本次设置的字段，`optionsJson()` 返回当前生效的选项 JSON；启动后不可变的字段（如监听端口）在运行期修改会被核心拒绝。`metadataVerification` 使用 `Options.VERIFY_*` 常量，`proxy` 的 `explicit` 模式必须提供 URL 且其他模式拒绝 URL/no_proxy。

## 9. 使用要点与坑

* **入口在哪。** 没有 `NodestoneClient.builder(...)`，用 `NodestoneClient.create(...)`；`Nodestone` 静态类放版本串、默认地址、NSFID 和 native 加载。
* **未知错误码。** `ErrorCode.fromCode(int)` 永不抛，未知数字返回 `UNKNOWN(-1)`；这个常量不会送到 native 层。
* **三态布尔。** `enableDht` / `enableLsd` / `enablePeers` / `enableWebSeeds` / `enableTrackers` / `failFast` 用 `TriState` 区分“用默认值”与“显式关闭”。
* **字符串编码。** Java `String` 以 UTF-16 取出后转成严格 UTF-8，不走 `GetStringUTFChars` 的 modified UTF-8——后者会破坏 BMP 之外的字符。
* **路径。** 一律用 `Path`，不要手拼反斜杠分隔符；需要交给 native 的路径用 `toAbsolutePath()`，且不能含 `..`。
* **监听器异常。** 不会被吞：回调先当中止，异常随后在调用线程重抛，调用方要接住。
* **取消的边界。** 监听器返回 `false` 或 `close()` 都会取消；C ABI 的取消句柄不会终止线程，调用仍需返回后 Java 才能看到结果。
* **批量语义。** 整个批操作失败（如参数错误）抛 `NodestoneException`；核心返回批结果但某些项失败时，方法正常返回，失败项在 `batch.failures()`。
* **Windows 运行时。** `nodestone_jni.dll` 依赖 `nodestone.dll` 及其依赖（`libtorrent-rasterbar.dll`、OpenSSL 等）。CMake 会复制 `nodestone.dll` 到 `nodestone_jni` 旁边，但 `nodestone.dll` 自己的依赖仍需位于 `PATH` 上，CMake 的测试路径已包含构建目录；额外的依赖目录可在配置时用 `-DNODESTONE_LIBTORRENT_RUNTIME_DIR=<目录>` 加入测试 `PATH`。

## 10. 平台与架构

* JDK 17+；`nodestone_jni` 的位数必须与 JVM 一致（x64 JVM 配 x64 DLL）。
* Windows 产物是 `nodestone_jni.dll`，Linux 是 `libnodestone_jni.so`，macOS 是 `libnodestone_jni.dylib`。
* Windows 上还要能加载 `nodestone.dll`、`libtorrent-rasterbar.dll`、`libcrypto-*-x64.dll`、`libssl-*-x64.dll` 及其依赖。
* `System.loadLibrary` 依赖 `java.library.path`；Windows 上优先用 `-Dnodestone.jni.path` 指定绝对路径。
* 没有 `javac` 时 CMake 只跳过 Java 类与测试目标，`nodestone_jni` 仍可构建；缺少 JNI 头文件时配置直接失败。
* Android 不使用本 README 的桌面 jar 产物：由 [bindings/android/README.md](../android/README.md) 的 Gradle 工程输出 `arm64-v8a` AAR（`minSdk 26`），Java 源码与桌面绑定同源，JNI 用 NDK 工具链构建且不链接 `libjvm`，原生库依赖为 `libnodestone.so`、`libtorrent-rasterbar.so` 与 NDK `libc++_shared.so`，全部位于 AAR 的 `jni/arm64-v8a/`。Android 的系统 CA 需通过 `AndroidTrust` 桥接为 PEM 并传入 `tlsExtraRootCertificates`。

## 11. 本地验证状态

2026-12-21 在 Windows 本地使用 JDK 17.0.7 + MinGW g++ 16.2.0、`-DNODESTONE_LIBRARY=target/debug/libnodestone.dll.a` 配置并构建 `nodestone_jni`、`nodestone_java_classes`、`nodestone_java_test_classes`；`ctest` 的 `nodestone.java.smoke`、`nodestone.java.seeding`、`nodestone.java.consistency`、`nodestone.java.stress` 与新增 `nodestone.java.persistent` 全部通过（5/5；做种与持久日志测试使用仓库内夹具和离线路径）。`.github/workflows/ci.yml` 在 Linux/Windows 构建 JNI 并运行 `ctest` 全部测试，`native-release.yml` 在 Linux/Windows/macOS 构建、测试并打包。构建与 native 依赖要求见第 1 节。

---
