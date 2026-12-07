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
| `NS_ERROR_UPLOAD_DISABLED` | 43 | 计费链路策略禁止做种（见「计费网络」） |
| `NS_ERROR_INTERNAL` | 99 | 意外的内部错误 |

`nodestone_error_code_name(code)` 为上述任一代码返回一个静态字符串。

## TLS 信任库

信任锚只来自操作系统：Windows 上是 ROOT 证书存储，其他平台是 OpenSSL 编译期烧进去的默认路径（发行版 `/etc/ssl/certs` 那一套）。SDK 不随包附带 `ca-bundle.crt`，不读 `NODESTONE_CA_BUNDLE` / `CURL_CA_BUNDLE` / `SSL_CERT_FILE`，也不在 DLL 所在目录或任何平台默认路径里搜索 CA 文件——没有需要配置的 bundle。

校验失败（证书过期、主机名不符、自签名）表现为 `NS_ERROR_SOURCE_UNREACHABLE`，`message` 里带 OpenSSL 的 `certificate verify failed` 原文。

`NS_ERROR_CA_BUNDLE_MISSING`（42）只为 ABI 兼容保留：Java 的 `ErrorCode.CA_BUNDLE_MISSING`、.NET 的 `ErrorCode.CaBundleMissing` 都绑着这个数字，删掉会让它们对不上号。当前版本没有任何代码路径返回它。这两处绑定的注释还写着「找不到 CA 证书包」，那是 0.2.x 的语义，已经作废。

## 生命周期

```c
NodestoneOptions options;
nodestone_options_init(&options);         // 始终从默认值开始

NodestoneProvider provider = {
    .namespace_id  = "minecraft",
    .urls          = (const char*[]){ "https://compass.nodest.one" },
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

* `stall_timeout_seconds`（默认 30）——**按载荷字节进展**计算，任何一字节的进展都会重置窗口。超过该窗口没有新字节就以 `NS_ERROR_DOWNLOAD_FAILED` 结束该种子：没有对等体时报 `no progress and no connected peers for <N>s`，有对等体（或挂着一条永不发送数据的 web 种子 TCP 连接）时报 `no progress for <N>s despite <peer> connected peer(s)`。这里的三态与 C++ 侧**符号相反**，小心别照抄：C 侧 `0` 表示"用默认的 30 秒"、**负数**才表示关闭这项检查（C++ 侧才是 `0` 关闭），因为 `0` 已经被"取默认值"这条约定占掉了。关闭后一个真的卡死的种子只能靠调用方自己设的取消标志收场。
* `max_parallel_torrents`（默认 8）——一次 `download_files()` 里同时在传的种子数上限。填 `0`（或负数）表示不设限，此时一个包含几百份版本的大批次会一次性把它们全部放进会话，网络负载也随之上不封顶。

`NodestoneProvider` 末尾的 `allow_legacy_signatures` 省略即 `0`：只接受 v0.11 的 `ED` 签名，旧的 `Ed` 形式被拒绝。只有源还在发旧签名时才置 `1`，并且那是过渡手段，不是常态。

## 清单

```c
long long revision;
if (nodestone_client_refresh_manifest(client, &revision, &error) != NS_OK) { /* ... */ }
```

`nodestone_client_local_revision(client)` 返回缓存的修订版本或 `-1`，且从不报告错误。

多个 Provider 时，`nodestone_client_refresh_manifest()` 逐个独立刷新，返回其中最高的修订号，只有所有 Provider 都没有可用清单才失败——规则见「多 Provider」。

v0.11 把入口索引（`NSFID → 哈希`）移出了清单本身：`latest.json` 只携带 `"nsci": "sha256:<64 位小写十六进制>"`，指向一份 `{"raw_kv": {...}}` 文档，该文档以真身发布在 `assets.direct_file` 里。SDK 在验完清单签名与结构检查之后按需取回它、核对整份文件的 SHA-256、再缓存其中的 `raw_kv`；任何一步失败都会把该源判为不可用。因此 `refresh_manifest()` 成功返回时映射已经可用，启动器不需要额外一步。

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

`nodestone_client_list_torrents()` 返回当前清单发布的每一个种子，数据来自已经过 minisign/命名空间校验的清单（尚未加载时会先拉取并校验），因此不会暴露未经验证的数据。`delivery_kind` 为 `integrated`（清单内联的 .torrent）、`url`（从 `torrent_url` 拉取）、`magnetic`（仅发布 magnet）或 `raw_file`（内联单个原始文件，不是种子）。`name` 取自 magnet 链接的 `dn`（显示名），没有则为空。`total_size` 为 `-1`：只有真正解析并展开某个种子后才知道大小，本接口刻意不触发展开。结果按 torrenthash 排序，用 `nodestone_torrent_listing_free()` 释放。v0.11 里发布在 `assets.direct_file` 的独立文件不出现在这个列表中——它们按整份文件的 SHA-256 索引，没有 InfoHash；要它们的落盘路径用 `nodestone_client_get_file()`。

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
| `nodestone_client_plan_seed(client, hash, &plan, &err)` | 按下载布局算出每个文件的期望路径与缺失/大小不符清单；不加入会话 |
| `nodestone_seed_plan_free(&plan)` | 释放 `plan` 内的字符串与数组（全零结构体也安全） |
| `nodestone_client_seed_downloaded(client, hash, &hash_out, &err)` | 把本客户端下载过的内容按下载布局重新做种；返回 v2 info-hash（拥有） |

`NodestoneSeedStatus.state` 是以下静态字符串之一（无需释放）：`checking`（校验磁盘）、`downloading`（尚未完成）、`seeding`（已完成并对外做种）、`finished`（已完成但暂无对等体）、`stalled`（无对等体且无进展）、`error`。`NodestoneSeedStatus` 中的 `torrenthash` / `name` 指针在下一次对该 client 的种子状态调用前有效。

错误码：`.torrent` 不存在或不可读返回 `NS_ERROR_STORAGE_FAILURE`（读文件在底层直接抛 `StorageFailure`，不是 NotFound）；`.torrent` 无法解析或不含 v2 info-hash 返回 `NS_ERROR_TORRENT_INVALID`；`hash` 不在会话中返回 `NS_ERROR_TORRENT_UNAVAILABLE`。载荷与种子不匹配不会让 `nodestone_client_seed_torrent` 失败——种子正常加入，`state` 停在 `downloading` 并去补齐缺失分片，校验失败是一个状态而不是异常。

`nodestone_client_plan_seed()` 是 `nodestone_client_seed_downloaded()` 的“先看再做”版本：它不加入会话，只把缓存里的 `.torrent` 文件树按下载布局展开成 `NodestoneSeedPlan`——每个文件的 `file_index` / `rel_path` / `expected_path` / `size` / `actual_size`（`-1` 表示磁盘上没有这个文件）/ `present`，外加 `missing` 与 `size_mismatch` 两个文件索引列表。`missing_count == 0 && size_mismatch_count == 0` 时 `nodestone_client_seed_downloaded()` 可以直接做种；否则种子照样加入、状态停在 `downloading`。缓存里没有该哈希的 `.torrent` 时两个调用都返回 `NS_ERROR_NOT_FOUND`。`NodestoneSeedPlan` 内的指针由 SDK 分配（`new[]`），用完必须调用 `nodestone_seed_plan_free()`，对全零结构体调用同样安全。

`bindings/test-fixtures/seeding/` 里有一个离线测试夹具（2 文件、65 字节的 BT v2 种子 + 已落盘的 payload），Java 与 .NET 的 `*SeedingSmokeTest` 都用它验证整条链路：传参时必须给**规范路径**（不能带 `..` 段），否则 libtorrent 无法解析该路径，种子的 payload 不会被重新哈希，`state` 会一直停在 `downloading` 且 `progress == 0`。

## 上传带宽与每日上限

两个独立的闸门：`rate_limit` 是字节/秒的瞬时带宽，`daily_limit` 是每个 UTC 日累计上传的字节数，各自 `0` 表示不限。两者都作用在该客户端加载的所有种子上；Web 种子流量只下载，不计入。

```c
NodestoneUploadLimits limits = {
    .rate_limit  = 512 * 1024,     /* 字节/秒；0 = 不限速 */
    .daily_limit = 5LL << 30,      /* 字节/UTC 日；0 = 每日不限 */
};
if (nodestone_client_set_upload_limits(client, &limits, &error) != NS_OK) { /* ... */ }

NodestoneUploadLimits current;
if (nodestone_client_upload_limits(client, &current, &error) == NS_OK) {
    printf("速率 %lld B/s，日上限 %lld B\n", current.rate_limit, current.daily_limit);
}

long long used      = nodestone_client_uploaded_today(client);          /* 今日已上传字节 */
long long remaining = nodestone_client_remaining_daily_upload(client);  /* -1 = 无日上限，0 = 已用尽 */
```

- 负数被拒绝（`NS_ERROR_INVALID_ARGUMENT`），`0` 才是“不限”；正在做种时调用也安全，改动立即作用于会话。创建时也可以直接用 `NodestoneOptions::upload_limits` 给出。`NodestoneOptions::upload_rate_limit` 是它的废弃别名，仅在 `upload_limits.rate_limit` 为 `0` 时生效，新代码不要再写它。
- 计量由 SDK 自己做（libtorrent 没有日额度这个概念）：按 **UTC 日期**归零，跨重启保留，计数落在 `<cache_dir>/.nodestone/session/upload-usage.txt`（`NodestoneOptions::session_state_path` 非空时落在那个目录下），非强制写入最多每 5 秒一次。每个种子按 `total_upload` 的增量累加，第一次见到某个种子时只记基线，因此重复加入/移除种子不会重复计数。
- 额度用尽后**不暂停、不断连**：种子仍在会话里，Tracker 与 Peer 仍在线，重新校验照常，但会话的上传速率被压到 `1` B/s，几乎不出数据；调大 `daily_limit` 或跨过 UTC 零点后恢复。
- 采样挂在推进下载的路径上，不是独立定时器：`nodestone_client_download_files()` / `nodestone_client_fetch_files()` 每次上报进度都会顺带采样，另在 `nodestone_client_shutdown()` / `nodestone_client_destroy()` 时补采一次。`nodestone_client_uploaded_today()` 只返回上一次采样的值，自身不采样——只做种、不跑下载循环的守护进程，这个数字要到进程收尾时才更新。

### 计费网络（metered link）

「没超出额度」不等于「不上传」：把会话压到 1 B/s 只是让 Peer 连握手都完不成（10 s 超时），DHT、Tracker 与 LSD 的报文照发。要真正在计费网络上不出上行，只能用策略把种子移出做种状态。

```c
NodestoneUploadPolicy policy = {
    .struct_size              = sizeof(NodestoneUploadPolicy),
    .seed_on_metered          = 0,   /* 1 = 计费链路上也允许做种 */
    .upload_while_downloading = 1,   /* 0 = 计费链路上把上传压到 1 B/s */
    .detect_network_cost      = 1,   /* 1 = 由 SDK 探测链路费用 */
};
nodestone_client_set_upload_policy(client, &policy, &error);

nodestone_client_set_network_cost(client, NS_NETWORK_COST_METERED, &error);
NodestoneNetworkCost cost = nodestone_client_network_cost(client);
```

- 计费链路上禁止做种时，SDK 用 `pause()` 把种子移出 swarm，而不是限速：1 B/s 连 BT 握手都完不成，限速只会占着连接不干活。恢复时只 `resume()` 它自己暂停的那些种子，启动器手动暂停的不会被带起来。
- 默认策略是 `seed_on_metered = 0`、`upload_while_downloading = 1`、`detect_network_cost = 1`。下载中的种子保留上传是刻意的：完全不回传的 leecher 会被 tit-for-tat 掐住，magnet 回退也只剩 Peer 一个来源。
- `NodestoneUploadPolicy::struct_size` 必须等于 `sizeof(NodestoneUploadPolicy)`，小于它的结构体按 `NS_ERROR_INVALID_ARGUMENT` 拒绝，给后续扩字段留余地。
- 自动探测只在 Windows 上存在：走 Network List Manager 的 `INetworkCostManager::GetCost`，每 30 秒一次，结果变化才重新应用策略。探测失败、COM 调用出错、非 Windows 一律归为 `NS_NETWORK_COST_UNKNOWN` 并 fail-open（当作非计费链路），不会因为探不到就把上传关掉。其它平台由启动器调用 `nodestone_client_set_network_cost()` 上报；显式设置过非 `UNKNOWN` 值后 SDK 停止探测，再传回 `UNKNOWN` 才交还探测。
- 计费链路禁止做种时，`nodestone_client_seed_torrent()` 直接返回 `NS_ERROR_UPLOAD_DISABLED`（43），`message` 说明原因；已经做种的种子被暂停而不是移除，载荷与校验状态都保留。
- 日额度用尽的优先级更高：仍按老行为「保持连接、压到 1 B/s」处理，不受这条策略影响。

## 多 Provider

一个客户端可以承载多个命名空间（官方源、自建整合包源、第三方镜像）。不要为每个命名空间各建一个客户端：每个实例都会启动自己的 libtorrent 会话、SQLite 连接和 DHT 状态。

```c
NodestoneProvider providers[2] = { official, selfhosted };   /* 初始化见「生命周期」一节；顺序即解析优先级 */
NodestoneClient* client = nodestone_client_create_multi(
    providers, 2, cache_dir, download_dir, &options, &error);
/* ... */
nodestone_client_add_provider(client, &another, &error);     /* 运行时追加 */

size_t count = nodestone_client_provider_count(client);
for (size_t i = 0; i < count; ++i) {
    NodestoneProviderInfo info;
    if (nodestone_client_provider_at(client, i, &info, &error) == NS_OK) {
        printf("%s（%zu 个源，%zu 个密钥，legacy 签名 %s）\n", info.namespace_id,
               info.url_count, info.key_count,
               info.allow_legacy_signatures ? "允许" : "拒绝");
        nodestone_provider_info_free(&info);   /* 连嵌套数组一起释放 */
    }
}

long long rev = nodestone_client_provider_revision(client, "minecraft");  /* 无缓存为 -1 */
```

- `providers[]` 的顺序就是解析优先级：某个 `url:` NSFID 在哪个命名空间的 `raw_kv` 里先命中就用那个。列表为空或命名空间重复时 `nodestone_client_create_multi()` 返回 `NULL`，原因写进 `NodestoneError`。
- `nodestone_client_refresh_manifest()` 逐个 Provider 独立刷新，返回所有已刷新命名空间里的最高修订号；某个源不可达只影响它自己，其余命名空间继续工作，被放弃的原因通过 `nodestone_client_set_log_callback()` 的 `provider '<ns>' kept its cached manifest: ...` 一行可见。只有在所有 Provider 都没有可用清单时才返回错误；回滚是另一种情况，见下一条。
- 防回滚也按命名空间各自计算。**例外**：某个源给出更低修订号、而这一次刷新没有任何命名空间成功时，即使旧清单仍可用，也返回 `NS_ERROR_REVISION_ROLLBACK`——回滚是拒绝，不是故障，静默沿用旧缓存会让一个倒退的镜像永远隐藏。
- 信任根互不串用：每个 Provider 有自己的 `minisign_keys`，清单里的命名空间又必须等于 `namespace_id`，因此一个源无法冒充另一个命名空间的清单。
- `nodestone_client_add_provider()` 之后该命名空间的磁盘缓存立即可用，网络刷新要等下一次 `nodestone_client_refresh_manifest()`。
- 清理（`nodestone_client_prune()` 与刷新后的自动清理）以所有 Provider 的并集为准：只被 A 引用的种子不会因为 B 不列它而被删。
- `nodestone_client_create()` 仍然保留，等价于只有一个 Provider 的 `nodestone_client_create_multi()`。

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
| `nodestone_ncp_version()` | `"v0.11"`（静态） |
| `nodestone_libtorrent_version()` | 例如 `"2.1.3.0"`（静态） |
| `nodestone_nsfid_for_url(url, &out, &err)` | `url:<Base64(normalize_url(url))>`（拥有） |
| `nodestone_string_free(s)` | 释放 SDK 返回的字符串 |

## 结构体尺寸与 ABI

0.3.0 给 C ABI 加了两个结构体成员和一个新结构体，成员都是**追加**在结构体末尾：

| 结构体 | 尺寸（x64） | 追加的成员 |
| --- | --- | --- |
| `NodestoneProvider` | 40 → 48 | `int allow_legacy_signatures`（0 = 只接受 v0.11 的 `ED` 签名，1 = 也接受旧的 `Ed`） |
| `NodestoneOptions` | 112 → 144 | `int upload_rate_limit`（兼容用的标量别名）与 `NodestoneUploadLimits upload_limits` |
| `NodestoneUploadLimits` | 16（新增） | `long long rate_limit` / `long long daily_limit` |
| `NodestoneProgress` | 40 → 88 | `upload_rate` / `download_rate` / `num_peers` / `num_seeds` / `torrent_count` / `total_upload` / `total_download` |

比的是**最近一个发布 tag**——`native-v0.2.1` 与 `native-v0.2.2` 的
`NodestoneOptions` 都是 112 字节。之间还有一个**从未发过版**的形态：`main` 上
`10ae5dc` 已经追加了 `stall_timeout_seconds` 与 `max_parallel_torrents`，把它推到
120 字节，但那个提交既没打 tag 也没进过任何原生包。所以按发布版算，0.2.x →
0.3.0 的跨度是 **112 → 144**；如果你手上有一份直接跟着 `main` 编出来的中间态
（只有那两个字段、没有上传配额），它是 120，不在支持矩阵里。

追加成员让**新编译的**代码保持原有字段偏移不变：在 x64 上 `NodestoneOptions` 的
`client_id` 仍在 104、`stall_timeout_seconds` 在 112、`max_parallel_torrents` 在
116、`upload_rate_limit` 在 120、`upload_limits` 从 128 开始。但这不等于跨版本
二进制兼容：**用旧头文件编译好的启动器二进制必须重新编译。** 它交给 DLL 的是
那块更短的老结构体（112 字节），新库读到 `upload_limits` 时会越过调用方分配的
内存边界；SDK 不做结构体尺寸探测，也没有办法判断调用方给的是哪一版。

所以升级 SDK 时，启动器只要编译过 C ABI 就重编一遍；只换 DLL、不重编调用方是不安全的。

## 内存所有权一览

| 对象 | 释放方式 |
| --- | --- |
| `NodestoneClient*` | `nodestone_client_destroy` |
| 任何 `out_*` 字符串返回的 `char*` | `nodestone_string_free` |
| `NodestoneDeliveryResult` | `nodestone_delivery_result_free` |
| `NodestoneTorrentMeta`（独立） | `nodestone_torrent_meta_free` |
| `NodestoneBatchResult` | `nodestone_batch_result_free` |
| `NodestoneProviderInfo` | `nodestone_provider_info_free`（连内部的字符串数组一起） |
| 版本字符串 | 永不——静态存储 |

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
