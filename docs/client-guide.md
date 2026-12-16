# C++ 客户端指南

`docs/launcher-integration.md` 讲的是接入路线（先做什么、后做什么），`docs/c-api.md` 是 C ABI 的逐函数参考。这一份是 **C++ 头文件**的参考：`include/nodestone/client.h` 里的每个类型、每个方法、它读哪些配置、会抛哪些错误码。

所有示例都假设：

```cpp
#include <nodestone/client.h>
using namespace nodestone;
```

## 0. 形状与约定

- **一个客户端管一切。** `Client` 拥有一个 libtorrent 会话、一个 SQLite 缓存、一份清单映射，可以承载多个命名空间（`Provider`）。不要为每个命名空间或每个版本各建一个客户端。
- **对象是独占的。** `Client` 不可拷贝，用 `std::unique_ptr<Client>` 持有；`Client::create()` 失败时抛异常而不是返回空指针。
- **调用是串行的。** 同一个 `Client` 上的调用内部有锁保护，但语义上应当由一个线程驱动（下载那一路是“一个轮询器推进所有种子”）。跨线程只允许：`CancellationToken::cancel()`、日志回调、进度回调里读字段。
- **错误是异常。** 失败抛 `Error`，携带 `ErrorCode`、`message`，以及（视情况）`orig_url()` / `nsfid()` / `local_revision()`。C ABI 把同样的信息折成状态码 + 出参。
- **配置是补丁式的（C 侧）与整体式的（C++ 侧）。** `Client::setOptions()` 接收完整 `ClientOptions`，未赋值字段取默认值；只想改一个字段就先 `options()` 取现值。

## 1. 创建与配置

### `Provider`

```cpp
struct Provider
{
    std::string namespace_id;                 // 清单里必须自称这个名字
    std::vector<std::string> urls;            // 有序：前面的源不可用就换下一个
    std::vector<std::string> minisign_keys;   // 只认这些公钥签的清单
    bool allow_legacy_signatures = false;     // 过渡用：也接受旧的 Ed 签名

    static Provider minecraft();              // 官方源 + 官方公钥
};
```

- `urls` **有序**，解析优先级就是注册顺序；`Provider` 没有优先级字段，要调整顺序就把 `Provider` 按顺序传给 `create()`，或先 `addProvider()` 追加。
- 每个 `Provider` 的公钥是独立信任根：命名空间必须等于 `namespace_id`，A 源无法冒充 B 命名空间的清单。
- `Provider::minecraft()` 的清单源取自 `include/nodestone/defaults.h` 的 `defaults::kCompassSourceUrl`，公钥硬编码在实现里。这个头文件是 SDK 的写入点，不是给调用方 include 的——要拿内置端点字符串，用 C ABI 的 `nodestone_default_compass_url()` / `nodestone_default_metadata_base_url()`（静态存储，不要 free）。

### `ClientOptions`

| 字段 | 默认 | 说明 |
| --- | --- | --- |
| `manifest_ttl_seconds` | 60 | 未命中后多久允许重新拉清单 |
| `connect_timeout_seconds` | 10 | HTTP 连接超时 |
| `request_timeout_seconds` | 60 | 单次请求总超时；文件下载的响应体按空闲超时计，每收到一块字节重新计时 |
| `stall_timeout_seconds` | 30 | 按**载荷字节进展**判停滞的窗口；`0` 关闭 |
| `max_manifest_bytes` / `max_torrent_bytes` | 32 MiB | 单个响应体上限 |
| `max_sources_to_try` | 4 | 一次刷新最多试几个源就放弃 |
| `session_state_path` | `<cache>/.nodestone/session` | 会话与 DHT 状态、上传计数、种子级 fastresume 的落盘目录；正常关闭时写入，重启后文件大小与 mtime 未变则跳过重新校验 |
| `listen_port_start` / `listen_port_end` | 6881 / 6891 | BT 监听端口范围 |
| `extra_trackers` | 空 | 追加的 tracker |
| `enable_dht` / `enable_lsd` | `true` / `false` | 本地发现关闭是有意的 |
| `max_web_seed_connections` | 32 | 每个种子的 HTTP 源并发；`0` 表示用默认 32 |
| `web_seed_stall_timeout_seconds` | 15 | 一个源多久不出字节就换掉；`0` 关闭 |
| `web_seed_stall_rate_bytes` | 1 | 窗口内至少要出多少字节（**每窗口**，不是每秒） |
| `web_seed_dwell_seconds` | 8 | 被降级的源让位多久 |
| `web_seed_stall_limit` | 24 | 同一源降级多少次后不再连它（`0` = 不限） |
| `max_parallel_torrents` | 8 | 一个批次里同时传的种子数；`<= 0` 不限 |
| `upload_limits` | `{0, 0}` | 上传速率（B/s）与每日配额（字节/UTC 日），`0` = 不限 |
| `source_filter` | `Both` | `MirrorOnly` / `OriginOnly` 可强制只走一边，用于对比测速 |
| `metadata_verification` | `Auto` | 额外校验：`Disabled` / `Mojang` / `Bmclapi` / `Auto` |
| `metadata_base_url` | 空 | 非空则**只**用它取版本元数据 |
| `metadata_timeout_seconds` | 15 | 元数据请求超时 |
| `version_metadata_ids` | 空 | 要校验/做种的版本 id，空 = 不校验 |
| `fail_fast` | `true` | 批次里第一个失败就抛，还是跑完再汇总 |
| `user_agent` | `NodestoneSDK/<版本>` | |
| `client_id` | 空 | 非空时覆盖诊断信息里报告的 SDK 版本串 |

### 创建

```cpp
auto client = Client::create(Provider::minecraft(),
                             "/path/to/cache",     // .nodestone/ 在这里
                             "/path/to/game");     // 文件落在这里

// 多个命名空间：
auto multi = Client::create({ Provider::minecraft(), myPack }, cache, game, options);
```

会抛 `InvalidArgument` 的情况（`message` 就是括号里那句）：

- `at least one provider must be registered`
- `provider.namespace_id must not be empty`
- `provider '<ns>' must list at least one source`
- `provider '<ns>' must list at least one public key`
- `two providers share the namespace '<ns>'`
- `cache_dir must not be empty` / `download_dir must not be empty`

`create()` 不联网。

## 2. 清单与解析

```cpp
long long revision = client->refreshManifest();        // 拉取并校验，返回修订号
long long local     = client->localRevision();         // 无缓存为 -1，从不抛
```

`refreshManifest()` 逐个 `Provider` 刷新，返回所有命名空间里最高的修订号；只有**所有**源都没有可用清单时才抛（`SourceUnreachable` / `NoUsableSource` / `ManifestRejected`）。某个源给出更低修订号、并且这一轮没有一个命名空间成功时抛 `RevisionRollback`。

解析三件套：

```cpp
DeliveryResult byUrl = client->getTorrentForUrl(orig_url);   // 一个 URL 属于哪个种子
DeliveryResult byHash = client->getTorrent(torrenthash);     // 已知哈希
std::string path      = client->getFile(orig_url);           // 文件将占据的路径（未必已下载）
BatchResult mapped    = client->getFiles(urls);              // 批量映射，不联网下载
```

`DeliveryResult::kind()` 是 `Kind::Torrent` 或 `Kind::DirectFile`：前者给 `torrent()`（`TorrentMeta`：哈希、名字、`.torrent` 路径、交付类型、文件数、总大小），后者给 `localPath()`。查不到抛 `NotFound`，并带上 `orig_url` / `nsfid` / `local_revision`。

注意 `getFile()` / `getFiles()` **只解析路径，不保证文件已经下载**（直接文件在给了 `target_path` 时会顺带写下来）；要真的取字节用 `downloadFiles()` / `fetchFiles()`。`getFiles()` 返回的 `BatchResult` 里，`files` 是 `nsfid → FileResult`，`failures` 是 `nsfid → ErrorCode`——单个 URL 不在清单里不会让整批失败。

## 3. 下载

```cpp
std::vector<FileRequest> requests;
requests.push_back({ orig_url, /*target_path=*/{} });   // 空 = 用默认布局

BatchResult result = client->downloadFiles(
    requests,
    [](Progress const& p) {
        double pct = p.bytes_total > 0 ? 100.0 * double(p.bytes_done) / double(p.bytes_total) : 0.0;
        fprintf(stderr, "\r%.1f%%", pct);
    },
    cancel,                       // 唯一的取消手段，可默认构造
    { "1.21.4" });                // 可选的额外校验版本 id

BatchResult fetched = client->fetchFiles(urls, progress, cancel);  // 解析 + 下载
```

- 文件按种子分组，只选择被请求的那些文件，其余 `dont_download`；不同种子并行（`max_parallel_torrents`），进度按整批聚合。
- **进度回调返回 `void`，不能用返回值中止**：C++ 侧唯一的取消通道是 `CancellationToken`（C ABI 的进度回调返回 `int`，非零即中止）。回调在 SDK 的回调线程上异步执行；需要确认已排队的进度都送达时调用 `flushCallbacks()`，不要在回调里再调 `Client` 的方法（`shutdown()` 例外）。进度在批内单调不回退，结束时发出终帧（`files_done == files_total`、`current_nsfid` 为空）；`rate`/聚合字段随帧填充。
- 取消会在约 50 ms 内传到 HTTP 层：卡住的 DNS、TLS 握手、正在拉的清单或 `.torrent` 都会被打断。
- 落盘保证：直链下载先写 `<target>.part`，在 `fsync` / `FlushFileBuffers` 后 rename 到目标；清单、元数据缓存与校验缓存经临时文件 + rename 并同步落盘；种子文件在 libtorrent 报告磁盘缓存已刷新后、向调用方报告成功前逐个同步。POSIX 下 rename 后还会尽力 `fsync` 父目录。
- `BatchResult::files` 是成功项，`failures` 是失败项（`ErrorCode`），`files_verified` / `files_unverifiable` 是额外校验的两个计数（没开校验时都是 0）。
- `fail_fast = true`（默认）时第一个失败就抛 `Error`；`false` 时整批跑完，失败留在 `failures` 里。

## 4. 额外校验

```cpp
ClientOptions options = client->options();
options.metadata_verification = MetadataVerification::Auto;   // 先 Mojang，失败再 BMCLAPI
options.version_metadata_ids  = { "1.21.4" };
options.metadata_base_url     = "";                            // 空 = 按 verification 选主机
client->setOptions(options);
```

- `Auto`（默认）/ `Disabled` / `Mojang` / `Bmclapi`。`metadata_base_url` 非空时独占，其余隐含主机让位。
- 校验发生在字节落盘之后：取元数据里描述该 URL 的 SHA-1 与本地 SHA-1 比较，**不额外下载**。磁盘上原有的文件同样会被校验。
- 不匹配：删文件、记 `IntegrityFailure`；`fail_fast` 决定立刻抛还是继续。匹配：`files_verified++`。元数据没描述该 URL：`files_unverifiable++`，**不算失败**（第三方文件本来就不在官方元数据里）。
- 首次 SHA-1 校验通过后，路径、大小、mtime 与 SHA-1 写入 `<download_dir>/.nsverify.json`；文件未变时下次直接命中缓存，不重新哈希。
- 开着校验但 `version_metadata_ids` 为空时只记一条警告，什么也不校验。
- `downloadFiles()` / `fetchFiles()` 的第四个参数是"本次调用追加的 id"，与 `options.version_metadata_ids` 合并去重。

## 5. 做种

```cpp
std::string hash = client->seedTorrent("x.torrent", save_path);        // 加一个种子
SeedVersionResult seeded = client->seedVersion(opts);                  // 加一整个版本

SeedStatus st = client->serviceSeed(hash, 1000);   // 推进至多 1000 ms 并读状态
client->pauseSeed(hash);  client->resumeSeed(hash);  client->stopSeed(hash);
```

正常关闭（`shutdown()` 或析构）时，引擎把每个会话内种子的 libtorrent resume 数据与参与文件的大小/mtime 指纹写到 `<session_state_path>/fastresume/<hash>.resume` 和 `.fingerprint.json`。再次把同一个种子加入会话时，只有所有指纹都匹配才复用这份完成状态、跳过全量重哈希；任何文件缺失、大小或 mtime 变化，或缓存损坏，都会丢弃这两份文件并回到 `checking` 做完整校验。恢复只信任完成位图与 Merkle 状态，保存路径、文件名映射、优先级和 tracker 仍以本次调用为准；`stopSeed()` 会删除对应的缓存文件。

### `seedVersion()`

```cpp
SeedVersionOptions opts;
opts.version_json = "/game/versions/1.21.4/1.21.4.json";
opts.seed_dir     = "";        // 空 = version JSON 的父目录
opts.assets_dir   = "";        // 空 = <game>/assets，再退到 <game 的父>/assets
opts.libraries_dir = "";       // 同上，libraries；原生库（natives）也在这一层
opts.fetch_missing_metadata = true;   // 缺 assets/indexes/*.json 时允许取一次
```

`SeedVersionOptions` 只有这五个字段。原生库**没有**单独的目录参数：版本文档给 natives 的 URL 就是 Maven 布局，它们与普通 library 落在同一个 `libraries_dir` 下，同一个 jar 既用于加载也用于做种（解压出来的 DLL 不在清单里，不参与做种）。也没有「记录日志」之类的开关，诊断信息统一走 `setLogCallback()`。

- 读版本文档 → 推出文件清单 → 用 NSFID 在清单里查种子 → 每个种子按磁盘现状修剪（普通文件且大小与文档一致 = `have_files`，否则 = `dont_download` 并计入 `files_missing`）→ 用 `seed_dir` / `assets_dir` / `libraries_dir` 的公共前缀算出 `save_path` 一次性加入。
- 交给引擎的文件目标是**相对 `save_path`** 的路径（引擎把映射直接拼上去，不再解析），所以调 `seedVersion()` 时进程的当前工作目录（CWD）不参与任何路径计算——从哪里启动都一样。
- **不复制、不硬链接、不额外占盘。** 缺的文件计入 `files_missing`，做种照常成立。
- `SeedVersionResult`：`version_id`、`torrents_added`、`files_seeded`、`files_missing`、`files_unknown`、`torrent_hashes`、`missing` / `unknown`（示例列表，**各最多 32 条**，总数看计数）。
- 抛 `InvalidArgument`（`version_json` 为空 / 文件不存在 / 版本文档读不出来——不会抛 `ParseError`）；抛 `MetadataUnavailable`（清单发布不了这个版本的任何文件，即 `torrents_added == 0 && files_seeded == 0`，通常是清单属于另一种发行版、或该版本的文件全部继承自父版本）；`fetch_missing_metadata` 取不到资源索引时**静默忽略**，只影响 `files_unknown`。
- 单个种子加不进去只记日志（`failed to seed <hash>: ...`），不影响返回值。

### `SeedStatus`

`state` 是 `checking` / `downloading` / `seeding` / `finished` / `stalled` / `error` 之一，另有 `progress`、`total_size`、`total_done`、`total_upload`、`total_download`、`upload_rate`、`download_rate`、`num_peers`、`num_seeds`、`num_complete`。载荷与种子不匹配**不会**让 `seedTorrent()` 失败——种子正常加入，`state` 停在 `downloading` 并去补齐缺失分片。

## 6. 上传配额

```cpp
UploadLimits limits;
limits.rate_limit  = 512 * 1024;    // B/s，0 = 不限
limits.daily_limit = 5LL << 30;     // 字节/UTC 日，0 = 不限
client->setUploadLimits(limits);

UploadLimits now = client->uploadLimits();
std::int64_t used      = client->uploadedToday();
std::int64_t remaining = client->remainingDailyUpload();   // -1 = 无日上限
```

额度用尽后**不断连、不暂停**：种子仍在会话里，重新校验照常，只是上传速率被压到 1 B/s。计量按 UTC 日归零、跨重启保留，落在 `session_state_path` 下的 `upload-usage.txt`；采样挂在下载进度与服务收尾上，`uploadedToday()` 只读上次采样值。

## 7. 多 Provider

```cpp
client->addProvider(another);                                  // 运行时追加
std::vector<Provider> all = client->providers();               // 按解析顺序
long long rev = client->providerRevision("minecraft");         // 无缓存 -1
```

- 顺序即优先级：某个 `url:` NSFID 在哪个命名空间的 `raw_kv` 里先命中就用那个。
- `addProvider()` 之后该命名空间的磁盘缓存立即可用，网络刷新要等下一次 `refreshManifest()`。命名空间重复抛 `InvalidArgument`。
- 清理（`prune()` 与刷新后的自动清理）以所有 Provider 的并集为准。

## 8. 运行时配置

```cpp
ClientOptions current = client->options();   // 生效值快照
current.max_parallel_torrents = 16;
client->setOptions(current);                 // 只有这四个字段会抛
```

- **能在线改**：HTTP 超时与 TTL、各种上限、`user_agent` / `client_id`、`source_filter`、DHT / LSD / `fail_fast`、web 种子的连接数与切换成本、`max_parallel_torrents`、额外校验、上传配额。
- **不能改**（抛 `InvalidArgument`，`message` 形如 `<字段> is fixed when the client starts; it can only be changed by creating the client again`）：`session_state_path`、`listen_port_start`、`listen_port_end`、`extra_trackers`。
- 负的上传配额也抛 `InvalidArgument`（`upload limits cannot be negative`）。
- C ABI 的同名字段语义不同：那边 `0` 一律表示「未设置」（`create()` 取默认、`set_options()` 保持当前值），开关类字段用 `NODESTONE_ON` / `NODESTONE_OFF`、`NODESTONE_SOURCE_*`、`NODESTONE_VERIFY_*` 命名常量，只有三个秒数字段用负数表达关闭 / 不限。见 [`c-api.md`](c-api.md)「运行时配置」。
- 因为 C++ 的 `setOptions()` 接收的是完整对象，**先 `options()` 再改**是把"补丁"写对的唯一方式；否则没写的字段会被默认值覆盖。

## 9. 错误码

`ErrorCode`（`include/nodestone/types.h`），`Error::code()` 取值：

| 值 | 名称 | 什么时候 |
| --- | --- | --- |
| 1 | `InvalidArgument` | 参数非法、固定字段被改、负配额、版本元数据解析失败 |
| 2 | `NotInitialised` | 客户端已 `shutdown()` |
| 10 | `SourceUnreachable` | 某个源取不到 |
| 11 | `ManifestRejected` | 清单没过签名 / 结构 / 命名空间检查 |
| 12 | `NoUsableSource` | 所有源都被拒 |
| 13 | `RevisionRollback` | 源给出更低修订号且本轮无成功刷新 |
| 14 | `IntegrityFailure` | 字节哈希不符（含额外校验失败） |
| 20 | `NotFound` | URL / 哈希不在清单里（带 `orig_url` / `nsfid` / `local_revision`） |
| 30 | `TorrentUnavailable` | 种子取不到 / 不在会话里 |
| 31 | `TorrentInvalid` | 种子格式错误或没有 v2 info-hash |
| 32 | `DownloadFailed` | 传输失败（含停滞窗口超时） |
| 33 | `Cancelled` | 取消令牌触发 |
| 40 | `StorageFailure` | 文件系统 / SQLite 失败 |
| 41 | `SignatureFailure` | minisign 校验失败 |
| 42 | `CaBundleMissing` | 保留值，当前不产生 |
| 43 | `UploadDisabled` | 计费链路策略禁止做种（见第 8 节「计费网络」） |
| 44 | `MetadataUnavailable` | `seedVersion()` 时清单发布不了该版本的任何文件（`torrents_added == 0 && files_seeded == 0`） |
| 45 | `DiskFull` | 预检发现目标盘空间不足，或写入时遇到磁盘已满 |
| 99 | `InternalError` | 其他 |

`Error` 还有 `orig_url()` / `nsfid()` / `local_revision()`，未设置时为空串/`-1`。

## 10. 维护与诊断

```cpp
client->prune();                       // 删掉清单不再列出的缓存种子
std::int64_t bytes = client->cacheSize();
client->setLogCallback([](int level, std::string const& msg) {
    if (level >= 1) fprintf(stderr, "%s\n", msg.c_str());   // 0 info / 1 warning / 2 error
});
std::string snapshot = client->diagnostics();   // 多行快照，适合贴进 issue
client->shutdown();                             // 取消在飞操作、停会话、刷会话状态；析构前仍可用
std::vector<TorrentListing> all = client->listTorrents();
```

## 11. 最小可用流程

```cpp
auto client = Client::create(Provider::minecraft(), "/cache", "/game");

client->refreshManifest();                                     // 1. 清单

// 2. 先取两份文档：它们本身是"直接文件"，不是种子
BatchResult docs = client->fetchFiles({ version_json_url, asset_index_url });
std::string version_json = docs.files.at(version_json_nsfid_or_url).local_path;

// 3. 从版本文档与资源索引里收集 URL，直接批量解析并下载；
//    SDK 会按清单、哈希与元数据校验缺失或损坏的文件。
std::vector<std::string> urls = collect_urls(version_json);
BatchResult done = client->fetchFiles(urls, on_progress, cancel);
```

安装完之后想把自己这台机器的版本贡献回去，接着调 `seedVersion()`（第 5 节）。

## 12. 线程与生命周期

- `Client` 的方法内部串行化，但**不要**在两个线程里同时推进两批下载：一个轮询器推进所有种子是设计前提。
- 可以从别的线程调 `CancellationToken::cancel()`，那是唯一被文档化的跨线程写操作。
- 回调（进度、日志）在 SDK 自己的回调线程上执行；不要在回调里再调 `Client` 的方法（会阻塞在该操作持有的锁上），但 `shutdown()` 例外，可用来中断当前操作。
- `shutdown()` 会取消正在进行的操作并等待它们退出；之后句柄仍可析构，但任何操作抛 `NotInitialised`。
