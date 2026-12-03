# C API 参考

`include/nodestone/c_api.h` 是 SDK 稳定的 `extern "C"` 接口层。它是 Java 和 .NET 绑定所调用的接口，也是任何其他语言应当面向的目标。它仅为头文件声明；实现位于 `src/c_api.cpp`。

全文使用的约定：

* 每个可能失败的调用都返回 `int`：**成功时为 `0`**，失败时为一个 `NS_ERROR_*` 代码。
* 失败详情写入一个可选的 `NodestoneError`（传 `NULL` 可忽略它）。它携带一个代码、一个人类可读的 `message`，并且——对于 `NOT_FOUND`——还携带 `orig_url`、`nsfid` 和 `local_revision`。
* 库返回的字符串**归调用方所有**，必须用 `nodestone_string_free()` 释放，除非注释另有说明（版本字符串是静态的，不得释放）。
* 输入仅在调用期间借用。
* 客户端句柄是线程安全的，但**调用之间**是串行化的：两个线程同时调 `nodestone_client_download_files()` 会排队，而不是并行跑两批。一次调用内部，不同的种子最多 `max_parallel_torrents` 个同时下载，但轮询仍在这一个线程上完成，所以一个 client 仍然只该配一个 worker 线程。

## 错误码

| 常量 | 值 | 含义 |
| --- | --- | --- |
| `NS_OK` | 0 | 成功 |
| `NS_ERROR_INVALID_ARGUMENT` | 1 | NULL/空白必需参数、错误的 torrenthash 等 |
| `NS_ERROR_NOT_INITIALISED` | 2 | 客户端已关闭 |
| `NS_ERROR_SOURCE_UNREACHABLE` | 10 | 无法获取某个源 |
| `NS_ERROR_MANIFEST_REJECTED` | 11 | `latest.json` 未通过结构检查 |
| `NS_ERROR_NO_USABLE_SOURCE` | 12 | 所有源均未通过检查 |
| `NS_ERROR_REVISION_ROLLBACK` | 13 | 某个源提供了较旧的修订版本 |
| `NS_ERROR_INTEGRITY_FAILURE` | 14 | 字节哈希与预期不符 |
| `NS_ERROR_NOT_FOUND` | 20 | URL/哈希不在清单中 |
| `NS_ERROR_TORRENT_UNAVAILABLE` | 30 | 无法获取种子 |
| `NS_ERROR_TORRENT_INVALID` | 31 | 种子格式错误或没有 v2 info-hash |
| `NS_ERROR_DOWNLOAD_FAILED` | 32 | 传输失败（对等节点静默等） |
| `NS_ERROR_CANCELLED` | 33 | 调用方的取消标志被触发 |
| `NS_ERROR_STORAGE_FAILURE` | 40 | 无法写入文件/目录 |
| `NS_ERROR_SIGNATURE_FAILURE` | 41 | minisign 校验失败 |
| `NS_ERROR_CA_BUNDLE_MISSING` | 42 | 保留值；当前版本不再产生（TLS 默认使用系统信任库） |
| `NS_ERROR_INTERNAL` | 99 | 意外的内部错误 |

`nodestone_error_code_name(code)` 为上述任一代码返回一个静态字符串。

## 生命周期

```c
NodestoneOptions options;
nodestone_options_init(&options);         // 始终从默认值开始

NodestoneProvider provider = {
    .namespace_id  = "minecraft",
    .urls          = (const char*[]){ "https://compass.nodestone.asxz.one" },
    .url_count     = 1,
    .minisign_keys = (const char*[]){ "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk" },
    .key_count     = 1,
};

NodestoneError error;
NodestoneClient* client = nodestone_client_create(
    &provider, cache_dir, download_dir, &options, &error);
if (!client) {
    fprintf(stderr, "%s: %s\n", nodestone_error_code_name(error.code), error.message);
    return 1;
}
/* ... 使用客户端 ... */
nodestone_client_destroy(client);   // 同时调用 shutdown()；NULL 是空操作
```

`nodestone_options_init()` 填充与 C++ `ClientOptions` 相同的默认值（60 秒清单 TTL、10 秒连接 / 60 秒请求超时、30 秒停滞窗口、8 个并发种子、32 MiB 清单和种子上限、4 个源、端口 6881–6891、DHT 开启、LSD 关闭、快速失败开启、`NodestoneSDK/<SDK 版本>` 用户代理（`<SDK 版本>` 即 `project(... VERSION ...)` 的值））。只覆盖你关心的字段；整数中 `0` 表示“默认”，字符串中 `NULL` 表示“默认”，`-1` 显式禁用三态布尔值。

两个与批次行为相关的整数字段：

* `stall_timeout_seconds`（默认 30）——**按载荷字节进展**计算，任何一字节的进展都会重置窗口。超过该窗口没有新字节就以 `NS_ERROR_DOWNLOAD_FAILED` 结束该种子：没有对等体时报 `no progress and no connected peers for <N>s`，有对等体（或挂着一条永不发送数据的 web 种子 TCP 连接）时报 `no progress for <N>s despite <peer> connected peer(s)`。填 `0` 关闭这项检查，此时一个真的卡死的种子只能靠调用方自己设的取消标志收场。
* `max_parallel_torrents`（默认 8）——一次 `download_files()` 里同时在传的种子数上限。填 `0`（或负数）表示不设限，此时一个包含几百份版本的大批次会一次性把它们全部放进会话，网络负载也随之上不封顶。

## 清单

```c
long long revision;
if (nodestone_client_refresh_manifest(client, &revision, &error) != NS_OK) { /* ... */ }
```

`nodestone_client_local_revision(client)` 返回缓存的修订版本或 `-1`，且从不报告错误。

### 列出清单中的全部种子

```c
NodestoneTorrentListingResult listing;
if (nodestone_client_list_torrents(client, &listing, &error) == NS_OK) {
    for (size_t i = 0; i < listing.count; ++i) {
        /* torrenthash / name / delivery_kind / torrent_url / magnet / total_size */
        printf("%s  %s  (%s)\n", listing.torrents[i].torrenthash,
               listing.torrents[i].name, listing.torrents[i].delivery_kind);
    }
    nodestone_torrent_listing_free(&listing);
}
```

`nodestone_client_list_torrents()` 返回当前清单发布的每一个种子，数据来自已经过 minisign/命名空间校验的清单（尚未加载时会先拉取并校验），因此不会暴露未经验证的数据。`delivery_kind` 为 `integrated`（清单内联的 .torrent）、`url`（从 `torrent_url` 拉取）、`magnetic`（仅发布 magnet）或 `raw_file`（内联单个原始文件，不是种子）。`name` 取自 magnet 链接的 `dn`（显示名），没有则为空。`total_size` 为 `-1`：只有真正解析并展开某个种子后才知道大小，本接口刻意不触发展开。结果按 torrenthash 排序，用 `nodestone_torrent_listing_free()` 释放。

## 解析

```c
NodestoneDeliveryResult result;
nodestone_client_get_torrent_for_url(client, orig_url, &result, &error);
if (result.kind == 0) {           /* 一个种子，见 result.torrent */
    printf("%s has %d files\n", result.torrent.torrenthash, result.torrent.file_count);
} else {                          /* 一个内联原始文件，见 result.local_path */
    printf("wrote %s\n", result.local_path);
}
nodestone_delivery_result_free(&result);
```

`NodestoneDeliveryResult.torrent` 是一个 `NodestoneTorrentMeta`，包含哈希、名称、磁盘上的 `.torrent` 路径、交付类型、文件计数、总大小，以及一个 `NodestoneTorrentFile` 条目数组（索引、大小、`pad_file`、`rel_path`、`orig_url`、`nsfid`）。用 `nodestone_delivery_result_free()` 释放它。

对于轻量的“这个文件会存放在哪里？”调用：

```c
char* local_path = NULL;
if (nodestone_client_get_file(client, orig_url, NULL, &local_path, &error) == NS_OK) {
    printf("%s\n", local_path);
    nodestone_string_free(local_path);
}
```

`nodestone_client_get_files()` 一次性解析多个 URL 到一个 `NodestoneBatchResult`；不在清单中的 URL 会出现在其 `failed_nsfids` / `failed_codes` 数组中，而不是使整个调用失败。

## 下载

```c
NodestoneFileRequest requests[2] = {
    { .nsfid_or_url = url_a, .target_path = NULL },
    { .nsfid_or_url = url_b, .target_path = "/custom/place/b.bin" },
};
NodestoneBatchResult batch;
int cancel_flag = 0;   // 从另一线程设为 1 以中止
nodestone_client_download_files(client, requests, 2, NULL, NULL, &cancel_flag, &batch, &error);
/* 检查 batch.files / batch.failure_count ... */
nodestone_batch_result_free(&batch);
```

`nsfid_or_url` 接受完整的 NSFID（`url:...` / `sha256:...`）或普通的源 URL。文件在内部按种子分组，仅选择所请求的文件；其余为 `dont_download`。最多 `max_parallel_torrents` 个种子同时传输，进度按整批聚合上报（`Progress.current_nsfid` 是当前第一个仍在等待的种子）。`nodestone_client_fetch_files()` 是同一机制上的一站式“解析 + 下载”包装。

### 进度

```c
static int on_progress(const NodestoneProgress* p, void* user) {
    printf("\r%d/%d  %lld/%lld bytes  %.0f B/s",
           p->files_done, p->files_total, p->bytes_done, p->bytes_total, p->rate);
    return 0;   // 返回非零以取消
}
nodestone_client_download_files(client, requests, n, on_progress, NULL, NULL, &batch, &error);
```

从进度回调返回非零（或设置 `*cancel_flag`）会以 `NS_ERROR_CANCELLED` 中止下载。取消不再只在一个种子结束处生效：它会在约 50 ms 内传到 HTTP 层，所以卡住的 DNS 查询、卡住的 TLS 握手、正在拉取清单或 `.torrent` 的请求都会被打断，而不用等整个 `request_timeout_seconds` 走完。已经取消的种子会被移出会话，未完成的 `.part` 文件会被删掉。

## 做种

做种接口把客户端变成一个 BT v2 种子站：种子以“全部文件都想要”的方式加入会话，先对磁盘上已有的字节做一次真实哈希校验，校验通过后才会对外宣告 `seeding`（libtorrent 不会在没有真实数据时谎报 `seeding`），随后通过 DHT / PEX / `extra_trackers` 向对等体提供数据。

```c
char* hash = NULL;
/* torrent_file 是 .torrent 路径；content_path 直接指向载荷本身：
 * 单文件种子指向那个文件，多文件种子指向 payload 根目录。也可只给 save_path。 */
int rc = nodestone_client_seed_torrent(client, "x.torrent",
                                       NULL, "/data/minecraft-1.21-full",
                                       &hash, &error);
/* 守护进程循环推进每个种子，绝不无限阻塞： */
NodestoneSeedStatus st;
nodestone_client_service_seed(client, hash, 1000, &st, &error);
if (strcmp(st.state, "seeding") == 0) { /* 已在校验并对外做种 */ }
nodestone_client_pause_seed(client, hash, &error);   /* 暂停但仍加载 */
nodestone_client_resume_seed(client, hash, &error);  /* 恢复 */
nodestone_client_stop_seed(client, hash, &error);    /* 从会话移除，文件保留 */
nodestone_string_free(hash);
```

| 调用 | 效果 |
| --- | --- |
| `nodestone_client_seed_torrent(client, torrent_file, save_path, content_path, &hash, &err)` | 加入并校验一个种子；返回其 v2 info-hash（拥有） |
| `nodestone_client_seed_status(client, hash, &status, &err)` | 读取实时状态 |
| `nodestone_client_service_seed(client, hash, run_for_ms, &status, &err)` | 推进该种子至多 `run_for_ms` 毫秒并读状态 |
| `nodestone_client_pause_seed` / `nodestone_client_resume_seed` | 暂停 / 恢复做种 |
| `nodestone_client_stop_seed(client, hash, &err)` | 停止做种并从会话移除（磁盘文件保留） |

`NodestoneSeedStatus.state` 是以下静态字符串之一（无需释放）：`checking`（校验磁盘）、`downloading`（尚未完成）、`seeding`（已完成并对外做种）、`finished`（已完成但暂无对等体）、`stalled`（无对等体且无进展）、`error`。`NodestoneSeedStatus` 中的 `torrenthash` / `name` 指针在下一次对该 client 的种子状态调用前有效。

错误码：`.torrent` 不存在或不可读返回 `NS_ERROR_STORAGE_FAILURE`（读文件在底层直接抛 `StorageFailure`，不是 NotFound）；`.torrent` 无法解析或不含 v2 info-hash 返回 `NS_ERROR_TORRENT_INVALID`；`hash` 不在会话中返回 `NS_ERROR_TORRENT_UNAVAILABLE`。载荷与种子不匹配不会让 `nodestone_client_seed_torrent` 失败——种子正常加入，`state` 停在 `downloading` 并去补齐缺失分片，校验失败是一个状态而不是异常。

`bindings/test-fixtures/seeding/` 里有一个离线测试夹具（2 文件、65 字节的 BT v2 种子 + 已落盘的 payload），Java 与 .NET 的 `*SeedingSmokeTest` 都用它验证整条链路：传参时必须给**规范路径**（不能带 `..` 段），否则 libtorrent 无法解析该路径，种子的 payload 不会被重新哈希，`state` 会一直停在 `downloading` 且 `progress == 0`。

## 维护

| 调用 | 效果 |
| --- | --- |
| `nodestone_client_prune` | 删除当前清单不再列出的缓存种子 |
| `nodestone_client_cache_size` | `.nodestone/` 占用的字节数 |
| `nodestone_client_shutdown` | 停止会话并刷新续传数据；句柄在 `_destroy` 前仍有效 |
| `nodestone_client_diagnostics` | 用于错误报告的多行快照（拥有的字符串） |
| `nodestone_client_set_log_callback` | 安装/移除 `(level, message, user)` 接收器 |

## 工具函数

| 调用 | 返回 |
| --- | --- |
| `nodestone_sdk_version()` | 构建时的 SDK 版本，形如 `"1.2.3"`（静态；由 CMake `project(... VERSION ...)` 决定） |
| `nodestone_ncp_version()` | `"v0.10"`（静态） |
| `nodestone_libtorrent_version()` | 例如 `"2.1.3.0"`（静态） |
| `nodestone_nsfid_for_url(url, &out, &err)` | `url:<Base64(normalize_url(url))>`（拥有） |
| `nodestone_string_free(s)` | 释放 SDK 返回的字符串 |

## 内存所有权一览

| 对象 | 释放方式 |
| --- | --- |
| `NodestoneClient*` | `nodestone_client_destroy` |
| 任何 `out_*` 字符串返回的 `char*` | `nodestone_string_free` |
| `NodestoneDeliveryResult` | `nodestone_delivery_result_free` |
| `NodestoneTorrentMeta`（独立） | `nodestone_torrent_meta_free` |
| `NodestoneBatchResult` | `nodestone_batch_result_free` |
| 版本字符串 | 永不——静态存储 |