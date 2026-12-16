# Nodestone Client SDK — Java 绑定

## 1. 产物与安装

`io.nodestone.sdk` 是对 Nodestone C ABI（`include/nodestone/c_api.h`）的 JNI 薄封装：Java 类只是数据载体加一个 `AutoCloseable` 客户端，实际工作都在 `src/main/native/nodestone_jni.cpp` 里。

构建产物：

* `build/bindings/java/nodestone_jni.dll`（Windows；目标名特意不带 `lib` 前缀，好让 `System.loadLibrary("nodestone_jni")` 能找到）。
* `build/bindings/java/nodestone-sdk.jar`（只有找到 `jar` 工具时才生成这个目标）。
* `build/bindings/java/classes` 与 `build/bindings/java/test-classes`。

native 库加载顺序：`-Dnodestone.jni.path=/绝对路径/nodestone_jni.dll` → `System.loadLibrary("nodestone_jni")`（即 `java.library.path`）→ jar 所在目录。三条都失败时 `UnsatisfiedLinkError` 会列出试过的每个位置。

```bash
cmake --build build --target nodestone_jni
```

需要 JDK 11 或更新（含 JNI 头文件与导入库）；`find_package(JNI)` 找不到 JDK 时 Java 绑定会被跳过，SDK 其余部分照常构建。完整步骤见 [构建文档](../../docs/building.md)。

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
| `NodestoneClient.create(provider, cacheDir, downloadDir, options?)` | 打开会话；目录不存在会创建。 |
| `refreshManifest()` / `localRevision()` | 拉取并校验 `latest.json`；返回当前修订号。 |
| `getFile(url)` / `getFile(url, targetPath)` | 解析单个文件，返回落盘路径。 |
| `getFiles(urls)` / `downloadFiles(requests, listener?)` / `fetchFiles(requests, listener?)` | 批量下载三态入口。 |
| `getTorrentForUrl(url)` / `getTorrent(hash, targetPath?)` | 返回 `DeliveryResult`；`isTorrent()` 区分种子与直接文件。 |
| `seedTorrent` / `seedStatus` / `serviceSeed` / `pauseSeed` / `resumeSeed` / `stopSeed` | 做种，见第 6 节。 |
| `seedVersion(versionJson, seedDir, fetchMetadata?)` | 按版本批量做种，返回 `SeedVersionResult`，见第 6.1 节。 |
| `listTorrents()` | 按清单顺序列出可解析的种子（不展开文件树），见第 7 节。 |
| `setOptions(options)` / `optionsJson()` | 运行时改配置；读当前生效的配置。见第 8 节。 |
| `diagnostics()` / `prune()` / `cacheSize()` | 诊断快照、清理缓存、缓存字节数。 |
| `setUploadLimits(limits)` / `uploadLimits()` / `uploadedToday()` | 上传限速、每日额度与当日用量。 |
| `close()` / `isClosed()` | 关闭会话（幂等）。 |
| `Nodestone.sdkVersion()` / `ncpVersion()` / `libtorrentVersion()` | 进程级版本串。 |
| `Nodestone.nsfidForUrl(url)` | 预计算 NSFID。 |
| `NodestoneException` | 非受检异常，带 `errorCode()` / `rawCode()` / `origUrl()` / `nsfid()` / `localRevision()`。 |

## 4. 错误码映射

失败以 `NodestoneException`（`RuntimeException`）抛出；`errorCode()` 给枚举，`rawCode()` 给数字。批量调用的逐项失败不抛，在 `batch.failures()` 里，`batch.rawFailureCodes()` 保留原始数字。

| `ErrorCode` | 值 | 在本绑定中的表现 |
| --- | --- | --- |
| `INVALID_ARGUMENT` | 1 | 参数为空或不合法 |
| `NOT_INITIALISED` | 2 | `shutdown()` 之后再做下载 |
| `SOURCE_UNREACHABLE` | 10 | 清单源不可达；TLS 证书校验失败也归这里 |
| `NO_USABLE_SOURCE` | 12 | 所有源都没通过清单校验 |
| `NOT_FOUND` | 20 | URL 不在清单；异常带 `origUrl()` / `nsfid()` / `localRevision()` |
| `TORRENT_UNAVAILABLE` | 30 | 种子取不到，或 `hash` 已不在会话里 |
| `TORRENT_INVALID` | 31 | `.torrent` 解析失败，或不含 v2 info-hash |
| `CANCELLED` | 33 | 监听器返回 `false`，或传输被取消 |
| `STORAGE_FAILURE` | 40 | 缓存/目标目录不可写 |
| `METADATA_UNAVAILABLE` | 44 | 清单里没有该版本的任何文件（`seedVersion`）；通常意味着清单覆盖的是另一套发行版 |
| `DISK_FULL` | 45 | 目标盘空间不足（下载前预检或写入时遇到磁盘已满） |
| `INTERNAL` | 99 | 未归类的内部错误 |

`ErrorCode.fromCode(int)` 从不抛异常：不认识的数字返回 `UNKNOWN(-1)`，这是 Java 独有的常量。完整表见 [C API 文档](../../docs/c-api.md)。

## 5. 线程与生命周期

* 进度与日志回调在 SDK 自己的回调线程上触发，不在调用线程；不要直接碰 Swing/JavaFX/Android UI。
* 监听器里不要回调同一个客户端：批调用会串行化，重入会死锁。
* `onProgress` 返回 `false` 中止传输，表现为 `CANCELLED`。
* 监听器抛异常不会被静默吞掉：JNI 层先把它当作中止，再在调用 `downloadFiles()` 的线程上重新抛出。
* `close()` 幂等：取消正在进行的操作，并等待在飞 native 调用退出后释放句柄；之后的新调用抛 `IllegalStateException`。

## 6. 做种

`seedTorrent(torrentFile, savePath?, contentPath?)` 加入种子，立即返回 v2 info-hash；首次加入或文件指纹失效时会重新哈希磁盘上已有的数据，客户端正常关闭后若文件大小/mtime 未变则复用 `<session_state_path>/fastresume/` 中的 resume 状态跳过校验。`serviceSeed(hash, runForMs)` 推进它并返回快照（不调用就一直停在 `checking`）；`seedStatus` 只读；`pauseSeed` / `resumeSeed` 立即生效、不重新校验；`stopSeed` 把种子移出会话并删除它的 fastresume 缓存，文件留在磁盘。

`contentPath` 指向**载荷本身**：多文件种子给文件树的根目录，单文件种子给那个文件的绝对路径；重新做种自己下载过的数据时传 `downloadDir`。路径必须是规范化的绝对路径——含 `..` 时 libtorrent 根本不解析，表现为种子加入成功、`progress()` 一直为 `0`。

载荷与种子不匹配不抛异常：种子正常加入，`state()` 停在 `downloading` 去补缺失分片。详见 [做种文档](../../docs/seeding.md)。

### 按版本批量做种

`seedVersion(versionJson, seedDir, fetchMissingMetadata)` 是整版做种的批形态（C ABI 的 `nodestone_client_seed_version`），返回 `SeedVersionResult`：

```java
SeedVersionResult result = client.seedVersion(versionJson, seedDir.toString(), true);
System.out.println(result.versionId() + "：" + result.torrentsAdded() + " 个种子、"
        + result.filesSeeded() + " 个文件已进入会话，" + result.filesMissing() + " 个缺失");

result.torrentHashes();  // 进会话的 v2 info-hash
result.missing();        // 磁盘上没有、因此做不了种的文件
result.unknown();        // 元数据里查不到哈希、无法判断的文件
```

`fetchMissingMetadata = true` 时先补齐该版本需要的元数据再做种。清单里一个该版本的文件都没有时抛 `METADATA_UNAVAILABLE`（44）——通常说明这份清单覆盖的是另一套 Minecraft 发行版，或这个版本文档从父版本继承文件；它和“安装完整、只是没有可做种的文件”是两件事，所以是异常而不是一份全零的结果。

## 7. 枚举清单与默认地址

`listTorrents()` 按清单顺序列出当前可解析的全部种子：

```java
for (TorrentListing listing : client.listTorrents()) {
    System.out.println(listing.torrentHash() + " " + listing.name() + " "
            + listing.deliveryKind() + " " + listing.totalSize());
}
```

每条给出 info-hash、磁力显示名、投递方式（`integrated` / `url` / `magnetic` / `raw_file`）、第一个 `.torrent` 地址与磁力链接。它是“清单”，不是 `TorrentMeta`：**不展开文件树**，所以枚举整份清单很便宜；`totalSize()` 在 `getTorrent(...)` 展开该种子之前一直是 `-1`。数据来自已验签的清单（缓存里没有时先刷新并验签），因此列出来的东西此刻都能被 `getTorrent()` 解析。

`Nodestone.defaultCompassUrl()` 与 `Nodestone.defaultMetadataBaseUrl()` 报告 `Options` 没指定时 SDK 回退到的地址，用来在设置页或日志里显示，而不是自己抄一份会漂移的字面量。

## 8. 调参：`Options`

`Options.builder()` 覆盖全部可调项，逐项语义见 [C API 文档](../../docs/c-api.md)「运行时配置」。对下载/做种影响最大的几项：

```java
Options options = Options.builder()
        .maxWebSeedConnections(32)                     // 0 = 默认（32）
        .sourceFilter(SourceFilter.ALL)                // ALL / MIRRORS_ONLY / ORIGIN_ONLY
        .metadataVerification(Options.VERIFY_BMCLAPI)  // 省略 = 默认 Auto（无 versionMetadataIds 时不执行）
        .metadataBaseUrl("https://bmclapi2.bangbang93.com")
        .metadataTimeoutSeconds(30)                    // 0 = 默认（15）
        .versionMetadataIds("1.21.4", "1.21.5")        // 省略 = 覆盖全部版本
        .webSeedStallTimeoutSeconds(45)                // 0 = 默认（15）
        .webSeedStallRateBytes(2048)                   // 0 = 默认（1）
        .webSeedDwellSeconds(20)                       // 0 = 默认（8）
        .webSeedStallLimit(8)                          // 0 = 默认（24）
        .stallTimeoutSeconds(45)                       // 0 = 默认（30），<0 = 关闭
        .maxParallelTorrents(4)                        // 0 = 默认（8），<0 = 不限
        .build();
```

* `maxWebSeedConnections` 是吞吐的第一杠杆：Nodestone 的种子是纯 HTTP、暴露大量 URL 种子，libtorrent 原生的 3 条会把快源闲置。
* `sourceFilter` 没有“未设置”值（`0` 在 C ABI 里表示“不携带”），`ALL` 本身就是默认。
* 四个 `webSeedStall*` 决定“连着但不出数据的源”什么时候被换到候选队列后面；只认载荷字节，慢但在出数据的源不会被动。
* `metadataVerification` 取 `VERIFY_DISABLED`(0) / `VERIFY_MOJANG`(1) / `VERIFY_BMCLAPI`(2) / `VERIFY_AUTO`(3)；空的 `versionMetadataIds()` 与省略不同——前者会把 SDK 手里的 id 清空。

创建之后还能改：

```java
client.setOptions(options);   // 0 / null 表示“保持现值”，是局部更新而不是重置
client.optionsJson();         // 当前生效的完整配置（JSON），适合贴进错误报告
```

`sessionStatePath`、`listenPorts`、`extraTrackers` 只在创建时生效，运行中改会抛 `INVALID_ARGUMENT`。`diagnostics()` 会打印每种子连接数与当前源过滤器，冒烟测试就靠这两行证明编组往返正确。

## 9. 与 C++ 的差异与坑

* **入口在哪。** 没有 `NodestoneClient.builder(...)` 这种写法，用 `NodestoneClient.create(...)`；`Nodestone` 静态类只放版本串和 `NsfidForUrl`。
* **未知错误码。** `ErrorCode.fromCode(int)` 永不抛，未知数字返回 `UNKNOWN(-1)`；这个常量不会送到 native 层。
* **三态布尔。** `enableDht` / `enableLsd` / `failFast` 用 `TriState` 区分“用默认值”与“显式关闭”；数值参数 `0` 表示默认（`maxWebSeedConnections` 默认 32）；`SourceFilter` 没有单独的默认值，`ALL`（`0`）本身就是默认。
* **字符串编码。** Java `String` 以 UTF-16 取出后转成严格 UTF-8，不走 `GetStringUTFChars` 的 modified UTF-8——后者会破坏 BMP 之外的字符。
* **路径。** 一律用 `Path`，不要手拼反斜杠分隔符；需要交给 native 的路径用 `toAbsolutePath()`，且不能含 `..`。
* **监听器异常。** 不会被吞：回调先当中止，异常随后在调用线程重抛，调用方要接住。
* **取消的边界。** 只能靠监听器返回 `false` 取消；`close()` 不会强杀在飞调用，只是不再接新调用。
* **Windows 运行时。** MinGW 产物依赖 `libstdc++-6.dll`、`libgcc_s_seh-1.dll` 与 `libwinpthread-1.dll`，JVM 不会去 MinGW 的 `bin` 目录找；必须把该目录放进 `PATH`，或把 DLL 复制到 `nodestone_jni.dll` 旁边。

## 10. 平台与架构

* JDK 11+；`nodestone_jni` 的位数必须与 JVM 一致（x64 JVM 配 x64 DLL）。
* Windows 产物是 `nodestone_jni.dll`，Linux 是 `libnodestone_jni.so`，macOS 是 `libnodestone_jni.dylib`。
* Windows 上还要能加载 `nodestone.dll`、`libtorrent-rasterbar.dll`、`libcrypto-*-x64.dll`、`libcurl-4.dll`、`libsqlite3-0.dll` 及其依赖。
* `System.loadLibrary` 依赖 `java.library.path`；Windows 上优先用 `-Dnodestone.jni.path` 指定绝对路径。
* 没有 JDK 时 CMake 跳过 Java 绑定，其余目标不受影响。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-13
