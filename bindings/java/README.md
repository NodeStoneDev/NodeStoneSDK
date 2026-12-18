# Nodestone Client SDK — Java 绑定

## 1. 产物与安装

`io.nodestone.sdk` 是对 Nodestone 5 JSON C ABI（`include/nodestone5/ns5.h`，动态库 `nodestone5`）的 JNI 薄封装：Java 类负责构造配置/参数 JSON 和承载结果，实际工作都在 `src/main/native/nodestone_jni.cpp` 里。`ns5` 库由 Cargo 构建（`cargo build -p nodestone-capi`），不是旧的 `nodestone` CMake 目标。

当前 Java 绑定已迁移到 `nodestone5`，并在 Windows 本地通过编译与 smoke 验证（本地已验证）；尚未纳入 0.5 CI，Linux/macOS 未验证。

构建产物：

* `build/bindings/java/nodestone_jni.dll`（Windows；目标名特意不带 `lib` 前缀，好让 `System.loadLibrary("nodestone_jni")` 能找到）；CMake 会把 `nodestone5.dll` 复制到它旁边。
* `build/bindings/java/nodestone-sdk.jar`（只有找到 `jar` 工具时才生成这个目标）。
* `build/bindings/java/classes` 与 `build/bindings/java/test-classes`。

native 库加载顺序：`-Dnodestone.jni.path=/绝对路径/nodestone_jni.dll` → `System.loadLibrary("nodestone_jni")`（即 `java.library.path`）→ jar 所在目录。三条都失败时 `UnsatisfiedLinkError` 会列出试过的每个位置。

```bash
cargo build -p nodestone-capi                 # 先构建 nodestone5（target/debug 或 target/release）
cmake -S . -B build
cmake --build build --target nodestone_jni
```

需要 JDK 11 或更新（含 JNI 头文件与导入库）；`find_package(JNI)` 找不到 JDK 时 Java 绑定会被跳过，SDK 其余部分照常构建。CMake 在 `target/debug`、`target/release`、`build` 下查找 `nodestone5` 导入库，也可用 `-DNODESTONE5_LIBRARY=<路径>` 指定。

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

## 3. API 表

| 成员 | 用途 |
| --- | --- |
| `NodestoneClient.create(provider(s), cacheDir, downloadDir, options?)` | 打开会话，发送一次 `ns5_client_open` 配置 JSON。 |
| `refreshManifest()` / `localRevision()` | 刷新清单；返回当前修订号。 |
| `getFile(url)` / `getFile(url, targetPath)` | 解析单个文件，返回落盘路径。带 `targetPath` 时走 `download_files` 单请求。 |
| `getFiles(urls)` / `downloadFiles(requests, listener?)` / `fetchFiles(urls, listener?)` | 批量下载入口；逐项失败保留在 `BatchResult` 中。 |
| `getTorrentForUrl(url)` / `getTorrent(hash, targetPath?)` | 返回 `DeliveryResult`；`isTorrent()` 区分种子与直接文件。 |
| `seedTorrent(torrentFile[, savePath][, contentPath])` | 加入做种，见第 6 节；只有传 `contentPath`（或都不传 `savePath`）才受支持。 |
| `seedStatus` / `serviceSeed(hash)` / `pauseSeed` / `resumeSeed` / `stopSeed` | 做种控制，见第 6 节。`serviceSeed` 会阻塞直到 `seeding`/`finished` 或失败。 |
| `seedVersion(versionJson, seedDir, fetchMetadata?)` | 按版本批量做种，返回 `SeedVersionResult`，见第 6.1 节。 |
| `listTorrents()` | 按清单顺序列出可解析的种子（不展开文件树），见第 7 节。 |
| `setUploadLimits(limits)` / `uploadLimits()` / `uploadedToday()` / `remainingDailyUpload()` | 上传限速、每日额度与当日用量；额度值由客户端侧记录。 |
| `uploadPolicy()` / `setUploadPolicy(policy)` / `networkCost()` / `setNetworkCost(cost)` | 上传策略与网络计费状态（ns5 新增）。 |
| `cacheSize()` | 缓存字节数（ns5 `cache_size`）。 |
| `close()` / `isClosed()` | 关闭会话（幂等），取消在飞操作并释放句柄。 |
| `Nodestone.sdkVersion()` / `libtorrentVersion()` | 进程级版本串（`ns5_version()` / `ns5_libtorrent_version()`）。 |
| `NodestoneException` | 非受检异常，带 `errorCode()` / `rawCode()` / `origUrl()` / `nsfid()` / `localRevision()`。 |

以下旧成员在 ABI 5 下没有对应操作，调用抛 `UnsupportedOperationException`：`Nodestone.ncpVersion()`、`Nodestone.nsfidForUrl(url)`、`Nodestone.defaultMetadataBaseUrl()`、`client.setOptions(...)`、`client.optionsJson()`、`client.prune()`、`client.diagnostics()`、`client.serviceSeed(hash, runForMs)`；另外 `seedTorrent(file, savePath)` 仅传 `savePath` 时也抛该异常（见第 6 节）。`Nodestone.defaultCompassUrl()` 返回绑定内置的 `https://compass.nodest.one`。

## 4. 错误码映射

失败以 `NodestoneException`（`RuntimeException`）抛出；`errorCode()` 给枚举，`rawCode()` 给数字。批量调用的逐项失败不抛，在 `batch.failures()` 里，`batch.rawFailureCodes()` 保留原始数字。单次操作错误对象中的 `orig_url` / `nsfid` 分别映射到 `origUrl()` / `nsfid()`；`localRevision()` 在 ABI 5 下为 `-1`。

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
| `DOWNLOAD_FAILED` | 32 | 下载/做种失败；`service_seed` 出错也映射到这里 |
| `CANCELLED` | 33 | 监听器返回 `false`，或传输被取消 |
| `STORAGE_FAILURE` | 40 | 缓存/目标目录不可写 |
| `SIGNATURE_FAILURE` | 41 | 清单签名验证失败 |
| `CA_BUNDLE_MISSING` | 42 | 缺少 CA 证书 |
| `UPLOAD_DISABLED` | 43 | 当前网络/策略禁止上传（如计量网络下关闭做种） |
| `METADATA_UNAVAILABLE` | 44 | 清单里没有该版本的任何文件（`seedVersion`）；通常意味着清单覆盖的是另一套发行版 |
| `DISK_FULL` | 45 | 目标盘空间不足 |
| `INTERNAL` | 99 | 未归类的内部错误 |

`ErrorCode.fromCode(int)` 从不抛异常：不认识的数字返回 `UNKNOWN(-1)`，这是 Java 独有的常量。完整表见 [C ABI 文档](../../include/nodestone5/ns5.h)。

## 5. 线程与生命周期

* ns5 的进度与日志回调在**发起调用的线程上同步触发**，native 调用返回后不会再回调；不会从 libtorrent 自己的线程调用 Java。
* `onProgress` 返回 `false` 时，JNI 通过该次调用的 cancel 句柄取消操作，最终表现为 `CANCELLED`。
* 监听器抛异常不会被静默吞掉：JNI 层先清零 JVM 异常，把它当作中止继续清理，再在调用线程重抛同一个异常。
* 日志监听器抛出的异常会被 JNI 层描述并吞掉，不影响 SDK 调用。
* `close()` 幂等：先对在飞调用发出取消，等 native 调用返回后再释放句柄；之后的新调用抛 `IllegalStateException`。在飞调用返回 `CANCELLED`。
* `ns5_client_close` 不等待在飞调用结束，而是由正在执行的调用持有内部引用保持状态存活；Java 绑定仍在关闭前主动取消，避免长时间阻塞。

## 6. 做种

`seedTorrent(torrentFile, contentPath?)` 加入种子，立即返回 v2 info-hash；首次加入或文件指纹失效时会重新哈希磁盘上已有的数据。ABI 5 的 `seed_torrent` 只有 `path` 与可选的 `content_path`，没有 `save_path`：**`seedTorrent(file, savePath)` 在 `savePath != null` 时抛 `UnsupportedOperationException`**，请改用三参数形式（第二参传 `null`）或二参数 `seedTorrent(file)`。

`serviceSeed(hash)` 调用 `service_seed`，阻塞推进直到种子到达 `seeding` 或 `finished`（出错则抛异常），然后读取 `seed_status` 返回快照；`serviceSeed(hash, runForMs)` 的毫秒轮询语义在 ABI 5 没有对应操作，抛 `UnsupportedOperationException`。`seedStatus` 只读；`pauseSeed` / `resumeSeed` 立即生效；`stopSeed` 把种子移出会话，文件留在磁盘。

`contentPath` 指向**载荷本身**：多文件种子给文件树的根目录，单文件种子给那个文件的绝对路径；重新做种自己下载过的数据时传 `downloadDir`。路径必须是规范化的绝对路径——含 `..` 时 libtorrent 根本不解析，表现为种子加入成功、`progress()` 一直为 `0`。

载荷与种子不匹配不抛异常：种子正常加入，`state()` 停在 `downloading` 去补缺失分片。详见 [做种文档](../../docs/seeding.md)。

### 按版本批量做种

`seedVersion(versionJson, seedDir, fetchMissingMetadata)` 调用 ABI 5 的 `seed_version`，返回 `SeedVersionResult`：

```java
SeedVersionResult result = client.seedVersion(versionJson, seedDir.toString(), true);
System.out.println(result.versionId() + "：" + result.torrentsAdded() + " 个种子、"
        + result.filesSeeded() + " 个文件已进入会话，" + result.filesMissing() + " 个缺失");

result.torrentHashes();  // 进会话的 v2 info-hash
result.missing();        // 磁盘上没有、因此做不了种的文件
result.unknown();        // 元数据里查不到哈希、无法判断的文件
```

ABI 5 还接受 `assets_dir` / `libraries_dir`，当前 Java 绑定没有暴露这两个参数。`fetchMissingMetadata = true` 对应 `fetch_missing_metadata`；`seedDir` 省略时核心把 `version_json` 所在目录当作做种根目录。该操作与普通做种共用上传准入，网络/策略不允许上传时抛 `UPLOAD_DISABLED`（43）。

## 7. 枚举清单与默认地址

`listTorrents()` 按清单顺序列出当前可解析的全部种子：

```java
for (TorrentListing listing : client.listTorrents()) {
    System.out.println(listing.torrentHash() + " " + listing.name() + " "
            + listing.deliveryKind() + " " + listing.totalSize());
}
```

每条给出 info-hash、磁力显示名、投递方式（`integrated` / `url` / `magnetic`）、第一个 `.torrent` 地址与磁力链接。它是“清单”，不是 `TorrentMeta`：**不展开文件树**；`totalSize()` 在 `getTorrent(...)` 展开该种子之前可能是 `-1`。数据来自已验签的清单（缓存里没有时先刷新并验签），因此列出来的东西此刻都能被 `getTorrent()` 解析。

`Nodestone.defaultCompassUrl()` 仍是内置常量；旧的 `defaultMetadataBaseUrl()` 已无对应 ABI，调用抛 `UnsupportedOperationException`。

## 8. 调参：`Options`

ABI 5 的 `Options` 只接受以下顶层键；未知字段会被核心拒绝（`INVALID_ARGUMENT`）。`Options.builder()` 覆盖这些项：

```java
Options options = Options.builder()
        .enableDht(Options.TriState.ENABLED)           // DEFAULT / ENABLED / DISABLED
        .enableLsd(Options.TriState.DISABLED)
        .failFast(Options.TriState.DEFAULT)
        .listenPorts(6881, 6889)
        .extraTrackers("udp://tracker.example:80/announce")
        .sessionStatePath("./state")
        .userAgent("MyClient/1.0")
        .clientId("my-client")
        .maxWebSeedConnections(32)                     // 0 = 默认（32）
        .sourceFilter(SourceFilter.ALL)                // ALL / MIRRORS_ONLY(->"mirror") / ORIGIN_ONLY(->"origin")
        .stallTimeoutSeconds(45)                       // 0 = 默认（30），<0 = 关闭
        .maxParallelTorrents(4)                        // 0 = 默认（8），<0 = 不限
        .uploadLimits(UploadLimits.of(1024, 0))         // 0 = 不限
        .uploadPolicy(UploadPolicy.of(false, true, true))
        .build();
```

* `maxWebSeedConnections` 是吞吐的第一杠杆：Nodestone 的种子是纯 HTTP、暴露大量 URL 种子。
* 四个旧的 `webSeedStall*`、`metadataVerification`、`metadataBaseUrl`、`metadataTimeoutSeconds`、`versionMetadataIds`、`manifestTtlSeconds`、`connectTimeoutSeconds`、`requestTimeoutSeconds`、`maxManifestBytes`、`maxTorrentBytes`、`maxSourcesToTry` 在 ABI 5 已不存在：`Options` 的 getter/setter 还保留着以免调用方源码立刻编译失败，但 **`create()` 会校验并拒绝任何被设成非默认值的旧项**，抛 `UnsupportedOperationException`。`manifestTtlSeconds(0)` 等默认值仍可通过。
* `sourceFilter` 的 Java 枚举经绑定映射为 `"mirror"` / `"origin"`，`ALL` 不发送该字段（核心默认 `"both"`）。
* `uploadPolicy` 对应核心 `upload_policy`（`seed_on_metered`、`upload_while_downloading`、`detect_network_cost`）；`Options.uploadPolicy()` 默认 `UploadPolicy.DEFAULT`（`false/true/true`）。
* 运行中改配置（`setOptions` / `optionsJson`）在 ABI 5 没有操作；`prune`、`diagnostics` 同样没有对应操作。`uploadPolicy` / `networkCost` / `setUploadLimits` 可在运行中修改。

## 9. 与旧版 C ABI 的差异与坑

* **入口在哪。** 没有 `NodestoneClient.builder(...)`，用 `NodestoneClient.create(...)`；`Nodestone` 静态类只放版本串、常量地址和 native 加载。
* **未知错误码。** `ErrorCode.fromCode(int)` 永不抛，未知数字返回 `UNKNOWN(-1)`；这个常量不会送到 native 层。
* **三态布尔。** `enableDht` / `enableLsd` / `failFast` 用 `TriState` 区分“用默认值”与“显式关闭”。
* **字符串编码。** Java `String` 以 UTF-16 取出后转成严格 UTF-8，不走 `GetStringUTFChars` 的 modified UTF-8——后者会破坏 BMP 之外的字符。
* **路径。** 一律用 `Path`，不要手拼反斜杠分隔符；需要交给 native 的路径用 `toAbsolutePath()`，且不能含 `..`。
* **监听器异常。** 不会被吞：回调先当中止，异常随后在调用线程重抛，调用方要接住。
* **取消的边界。** 监听器返回 `false` 或 `close()` 都会取消；ns5 的取消句柄不是终止线程，调用仍需返回后 Java 才能看到结果。
* **批量语义。** 整个批操作失败（如参数错误）抛 `NodestoneException`；核心返回批结果但某些项失败时，方法正常返回，失败项在 `batch.failures()`。
* **Windows 运行时。** `nodestone_jni.dll` 除 MinGW 的 `libstdc++-6.dll`、`libgcc_s_seh-1.dll`、`libwinpthread-1.dll` 外，还依赖 `nodestone5.dll`。CMake 会复制 `nodestone5.dll` 到 `nodestone_jni` 旁边；`nodestone5.dll` 自己的依赖（`libtorrent-rasterbar.dll`、OpenSSL 等）仍需位于 `PATH` 上，CMake 的测试路径已包含 `NODESTONE_LIBTORRENT_RUNTIME_DIR`。

## 10. 平台与架构

* JDK 11+；`nodestone_jni` 的位数必须与 JVM 一致（x64 JVM 配 x64 DLL）。
* Windows 产物是 `nodestone_jni.dll`，Linux 是 `libnodestone_jni.so`，macOS 是 `libnodestone_jni.dylib`。
* Windows 上还要能加载 `nodestone5.dll`、`libtorrent-rasterbar.dll`、`libcrypto-*-x64.dll`、`libssl-*-x64.dll` 及其依赖。
* `System.loadLibrary` 依赖 `java.library.path`；Windows 上优先用 `-Dnodestone.jni.path` 指定绝对路径。
* 没有 JDK 时 CMake 跳过 Java 绑定，其余目标不受影响。

## 11. 本地验证状态

迁移后的 Java 绑定已在 Windows 本地完成编译并运行 smoke 测试通过（本机 JRE，本地已验证）。未纳入 0.5 CI；Linux/macOS 的 JNI 构建与运行尚未验证。构建与 native 依赖要求见第 1 节。

---

适用 SDK 0.5.0-pre.1（ABI 5） · 最后核对 2026-12-19
