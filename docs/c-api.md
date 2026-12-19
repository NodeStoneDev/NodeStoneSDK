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
| `NS_ERROR_METADATA_UNAVAILABLE` | 44 | 清单发布不了该版本的任何文件（`seedVersion()` 的 `torrents_added == 0 && files_seeded == 0`） |
| `NS_ERROR_DISK_FULL` | 45 | 目标盘空间不足（下载前预检或写入时遇到磁盘已满） |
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

整个结构只有一条规则：**数值字段 `0` = 未设置，字符串 / 数组 `NULL` = 未设置。** 对 `nodestone_client_create()` 来说“未设置”就是取文档里的默认值；对 `nodestone_client_set_options()` 来说“未设置”就是**保持当前运行值**——正是这一条让启动器只改一个旋钮而不必重述另外二十个。

`nodestone_options_init()` 把这些默认值**显式**写进结构体：60 秒清单 TTL、10 秒连接 / 60 秒请求超时、30 秒停滞窗口、8 个并发种子、32 MiB 清单和种子上限、4 个源、端口 6881–6891、`max_web_seed_connections = 32`、切换成本四项 `15 / 1 / 8 / 24`、`metadata_timeout_seconds = 15`，以及 `enable_dht = NODESTONE_ON`、`enable_lsd = NODESTONE_OFF`、`fail_fast = NODESTONE_ON`、`source_filter = NODESTONE_SOURCE_ORIGIN_AND_MIRRORS`、`metadata_verification = NODESTONE_VERIFY_AUTO`；`session_state_path` / `user_agent` / `client_id` / `metadata_base_url` / 数组留 `NULL`，由 SDK 按各自规则推导。用户代理是 `NodestoneSDK/<SDK 版本>`（`<SDK 版本>` 即 `project(... VERSION ...)` 的值）。

“关掉恰好是 0”的旋钮因此用**命名常量**而不是 0/1：`NODESTONE_ON` / `NODESTONE_OFF`（`enable_dht` / `enable_lsd` / `fail_fast`）、`NODESTONE_SOURCE_*`（`source_filter`）、`NODESTONE_VERIFY_*`（`metadata_verification`）。例外只有三个需要表达“关闭 / 不限”的秒数字段：`stall_timeout_seconds`、`max_parallel_torrents`、`web_seed_stall_timeout_seconds`——`0` 是未设置，**负数**才是关闭 / 不限，正数是取值。逐字段的完整规则见「运行时配置」。

### 命名常量

`c_api.h` 里这些值是 `#define` 宏（不是 C 枚举类型，结构体字段仍然是 `int`）。语义上它们都是「用命名值，别写 0」——`0` 是那条「未设置」约定。

| 字段 | 常量 | 值 | 含义 |
| --- | --- | --- | --- |
| `enable_dht` / `enable_lsd` / `fail_fast` | `NODESTONE_ON` | 1 | 打开 |
| 同上 | `NODESTONE_OFF` | 2 | 关闭（**不是 0**，0 被「未设置」占掉了） |
| `source_filter` | `NODESTONE_SOURCE_ORIGIN_AND_MIRRORS` | 1 | 源站与镜像都试（`create()` 的默认） |
| `source_filter` | `NODESTONE_SOURCE_MIRRORS_ONLY` | 2 | 只走镜像 |
| `source_filter` | `NODESTONE_SOURCE_ORIGIN_ONLY` | 3 | 只走源站 |
| `metadata_verification` | `NODESTONE_VERIFY_AUTO` | 4 | 默认：先 Mojang，失败再 BMCLAPI（`nodestone_options_init()` 写的默认值） |
| `metadata_verification` | `NODESTONE_VERIFY_MOJANG` | 2 | 用 Mojang 的元数据主机 |
| `metadata_verification` | `NODESTONE_VERIFY_BMCLAPI` | 3 | 用 BMCLAPI（中国大陆常用镜像） |
| `metadata_verification` | `NODESTONE_VERIFY_AUTO` | 4 | 先 Mojang，失败再 BMCLAPI |

两处偏移必须记住，它们是把这份 ABI 接到别的语言上时最常见的错：

* **C 层从 1 起，C++ 层从 0 起。** 这两个枚举字段的值进到 C++ 侧各减 1：`NODESTONE_SOURCE_*` 的 1–3 对应 `ClientOptions::SourceFilter` 的 0–2，`NODESTONE_VERIFY_*` 的 1–4 对应 `MetadataVerification` 的 0–3。理由和上面一样：把 0 留给「未设置」。
* **绑定层在 1 基之上再偏移一次。** Java 的 `Options.VERIFY_DISABLED..VERIFY_AUTO` 是 **0..3**，由 `Options.verificationWireValue()` 过 C ABI 时 **+1** 变成 1..4；.NET 的 `NodestoneOptions.VerifyDisabled..VerifyAuto` 直接就是 ABI 的 **1..4**，不再偏移。所以跨层搬代码时先确认自己那一侧是哪套编号——把 0 原样传下来只会被当成「保持当前值」，校验开关看起来设上了其实没设。

另外 `nodestone_client_options_json()` 读回来的 `source_filter` / `metadata_verification` **和入参是同一套编号**（1..3 / 1..4，三个开关字段则是 JSON 布尔），所以 JSON 可以直接改完再喂回 `nodestone_client_set_options()`；`0` 在两边都只表示「未设置」，不会被当成某个枚举值。

两个与批次行为相关的整数字段：

* `stall_timeout_seconds`（默认 30）——**按载荷字节进展**计算，任何一字节的进展都会重置窗口。超过该窗口没有新字节就以 `NS_ERROR_DOWNLOAD_FAILED` 结束该种子：没有对等体时报 `no progress and no connected peers for <N>s`，有对等体（或挂着一条永不发送数据的 web 种子 TCP 连接）时报 `no progress for <N>s despite <peer> connected peer(s)`。这里的取值与 C++ 侧**符号相反**，小心别照抄：C 侧 `0` 表示“未设置”（`create()` 取 30 秒、`set_options()` 保持当前值），**负数**才表示关闭这项检查（C++ 侧是 `0` 关闭），因为 `0` 已经被“未设置”这条约定占掉了。关闭后一个真的卡死的种子只能靠调用方自己设的取消标志收场。
* `max_parallel_torrents`（默认 8）——一次 `download_files()` 里同时在传的种子数上限。填**负数**表示不设限（`0` 是“未设置”），此时一个包含几百份版本的大批次会一次性把它们全部放进会话，网络负载也随之上不封顶。

`NodestoneProvider` 末尾的 `allow_legacy_signatures` 省略即 `0`：只接受 v0.11 的 `ED` 签名，旧的 `Ed` 形式被拒绝。只有源还在发旧签名时才置 `1`，并且那是过渡手段，不是常态。

### Web 种子的切换成本

Nodestone 种子是纯 HTTP 的，每个文件常见好几个 URL 种子。一个接上了 TCP 却一个字节都不发的源（黑洞主机、中间盒、过载的镜像）如果只能等 `request_timeout_seconds`，就会占着一个 `max_web_seed_connections` 槽位干耗——libtorrent 的请求超时只作用于 BT 对等体，web 种子这条路上没人看它。0.4.0 让 SDK 用逐源字节进展来判断该不该换源：

| 字段 | 默认 | 含义 |
| --- | --- | --- |
| `web_seed_stall_timeout_seconds` | 15 | 一个已连接的源在这么多秒内没交付载荷就判停滞、断开并降到候选队列后面；**负数**关闭这项判断（`0` 是「未设置」） |
| `web_seed_stall_rate_bytes` | 1 | 停滞窗口内至少要交付这么多字节才算有进展。注意单位是**每窗口字节数**，不是每秒 |
| `web_seed_dwell_seconds` | 8 | 被降级的源在这段时间里排到后面，先让没被判过的源拿槽位 |
| `web_seed_stall_limit` | 24 | 同一个源被降级这么多次后不再连它。这一项的 C 侧只认 `> 0`，`0` 是「未设置」——想让某个源永不被永久放弃得给一个大数，C 层表达不了「不限次数」（C++ 的 `0` = 不限） |

四项都落在 fork 的 `settings_pack` 上（见 [`libtorrent-patch.md`](libtorrent-patch.md)「切换成本」），并且**只在构建时探测到 fork 有它们时才编译通过**——拿早于 `fc9e4963c` 的头文件构建会在配置阶段就失败。

三个必须知道的边界：

* 这是"换源"，不是"取消"。被断开的源仍然在种子的候选列表里，只是排在后面；下一次 `maybe_connect_web_seeds()` 轮到时还会被试用。真正被永久放弃的只有降级次数到达 `web_seed_stall_limit` 的那些。
* 判停滞只认**载荷字节**，不认"连接还活着"，也不认"服务器回了 200 但 body 空"。慢但一直在出数据的源不会被断开。
* 扫描挂在种子的 `second_tick` 上，所以它需要会话在转：只做种、不跑下载循环的守护进程要像往常一样调 `nodestone_client_service_seed()`；纯下载则由 `nodestone_client_download_files()` 的进度轮询推进。

`-1` 在 C 侧是「显式关闭」：`web_seed_stall_timeout_seconds = -1` 等价于 C++ 的 `0`。整个结构里只有这个字段和 `stall_timeout_seconds` / `max_parallel_torrents` 这三处用负数表达关闭 / 不限；其余数值字段的 `0` 一律是“未设置”，给负数与给 `0` 同效（别依赖这一点）。

## 运行时配置

0.4.0 把“改一个设置”从“重建客户端”里拆出来了：`nodestone_client_set_options()` 在已经跑起来的客户端上套用一份新的 `NodestoneOptions`，`nodestone_client_options_json()` 把当前生效的值读回来。启动器的设置页只需要这两个调用。

```c
/* 补丁：零初始化只填要改的字段，其余 0 / NULL 表示"不动"。 */
NodestoneOptions patch = {0};
patch.max_parallel_torrents = 16;
patch.web_seed_stall_timeout_seconds = 10;
NodestoneError error;
if (nodestone_client_set_options(client, &patch, &error) != NS_OK) {
    fprintf(stderr, "%s: %s\n", nodestone_error_code_name(error.code), error.message);
}

char* json = NULL;
if (nodestone_client_options_json(client, &json, &error) == NS_OK) {
    printf("%s\n", json);          /* 当前生效的全部设置，扁平 JSON */
    nodestone_string_free(json);
}
```

**`set_options` 从“当前生效的值”出发，不是从 `nodestone_options_init()` 的默认值出发。** 这是它能被安全地当成补丁用的原因：传 `0` / `NULL` 的字段保持原值，不会被重置回出厂默认。想把某个字段**改回**默认，就显式写上默认值。

**别拿 `nodestone_options_init()` 当补丁的起点。** 它把默认值显式写满整个结构体，于是 `set_options()` 会把没打算改的字段一起改回出厂默认；如果创建时设过自定义 `listen_port_*`，端口被重置还会直接返回 `NS_ERROR_INVALID_ARGUMENT`（固定字段只在**值不同**时才报错）。init 的用途是“全部显式”的 `create()`，或者先 `options_json()` 读出当前值、改完再整体传回。

逐字段的取值规则：

| 字段类别 | 传什么 | 效果 |
| --- | --- | --- |
| 秒数 / 字节数 / 计数（`manifest_ttl_seconds`、`connect_timeout_seconds`、`request_timeout_seconds`、`metadata_timeout_seconds`、`max_*_bytes`、`max_sources_to_try`、`max_web_seed_connections`、`web_seed_stall_rate_bytes`、`web_seed_dwell_seconds`、`web_seed_stall_limit`） | `> 0` / `0` | `> 0` 生效；`0` 保持不动 |
| 三个“可关掉的检查”（`stall_timeout_seconds`、`max_parallel_torrents`、`web_seed_stall_timeout_seconds`） | `> 0` / `0` / `< 0` | `> 0` 生效；`0` 保持不动；`< 0` 关掉（并发那一项是“不限”） |
| 三态开关（`enable_dht`、`enable_lsd`、`fail_fast`） | `0` / `NODESTONE_ON` / `NODESTONE_OFF` | 两个命名值生效；`0` 保持不动；其他值也保持不动 |
| 枚举（`source_filter` = `NODESTONE_SOURCE_*` 1–3、`metadata_verification` = `NODESTONE_VERIFY_*` 1–4） | 合法值 / `0` / 越界 | 合法值生效；`0` 与越界都保持不动 |
| 字符串（`user_agent`、`client_id`、`metadata_base_url`） | `NULL` / 非 `NULL` | `NULL` 保持不动，非 `NULL` 覆盖（`metadata_base_url` 传空串 = 清空，回到按 `metadata_verification` 选主机） |
| `version_metadata_ids` | `NULL` / 非 `NULL` | `NULL` 保持不动；**非 `NULL` 就整体替换**，传空的数组（非 `NULL` 指针 + 计数 0）表示清空 |
| `upload_limits` | `> 0` / `0` | `rate_limit > 0` 时用结构化值，否则退回废弃别名 `upload_rate_limit > 0`；`daily_limit > 0` 才生效 |
| `extra_trackers` | 数组 | **追加**到现有列表（不会替换），空字符串条目被跳过 |

哪些字段能在线改、哪些不能：

* **能改**：HTTP 超时与 TTL、各种上限、`user_agent` / `client_id`、`source_filter`、DHT / LSD / 快速失败、`max_web_seed_connections` 与切换成本四项、`max_parallel_torrents`、额外校验相关字段、上传配额。
* **不能改**：`session_state_path`、`listen_port_start`、`listen_port_end`、`extra_trackers`。这四项在会话建起来之后就固定了，试图修改会让 `nodestone_client_set_options()` 返回 `NS_ERROR_INVALID_ARGUMENT`，`message` 形如 `<字段> is fixed when the client starts; it can only be changed by creating the client again`。想换端口或换会话目录，只能销毁客户端重来。
* 负数上传配额（`upload_limits` 或 `upload_rate_limit`）返回 `NS_ERROR_INVALID_ARGUMENT`，`message` 是 `upload limits cannot be negative`；`0` 才是“不限”。

`nodestone_client_options_json()` 输出一个**扁平**对象（`upload_limits` 是唯一嵌套的一层），字段名与 `NodestoneOptions` 一一对应，三个开关字段是 `true`/`false`（不是 `NODESTONE_ON` / `NODESTONE_OFF`），`source_filter` / `metadata_verification` 是**与入参相同的 1 基值**（见「命名常量」），`session_state_path` 为空时是 `null`，`extra_trackers` 与 `version_metadata_ids` 是数组。它读的是客户端当前生效的值，用于设置页回显或写进错误报告；解析失败不存在（它由 SDK 自己拼出来），唯一的失败是分配内存时的 `NS_ERROR_INTERNAL`。

C++ 侧对等的是 `Client::setOptions()` 与 `Client::options()`。注意两者不是同一套语义：C++ 的 `setOptions()` 接收一个**完整**的 `ClientOptions`，你没显式赋值的字段取的是 `ClientOptions` 的默认值——所以想只改一个旋钮，先 `options()` 拿当前值、改完再传回去，否则其余字段会被默认值覆盖。C 侧之所以能直接当补丁用，是因为 `nodestone_client_set_options()` 在内部先取了当前值再按上表逐字段合并。C++ 没有 `optionsJson()`，需要 JSON 就到 C ABI 这一层来拿。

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

`nsfid_or_url` 接受完整的 NSFID（`url:...` / `sha256:...`）或普通的源 URL。文件在内部按种子分组，仅选择所请求的文件；其余为 `dont_download`。最多 `max_parallel_torrents` 个种子同时传输，进度按整批聚合上报（`Progress.current_nsfid` 是当前第一个仍在等待的项）。`nodestone_client_fetch_files()` 是同一机制上的一站式“解析 + 下载”包装。

### 进度

```c
static int on_progress(const NodestoneProgress* p, void* user) {
    printf("\r%d/%d  %lld/%lld bytes  %.0f B/s",
           p->files_done, p->files_total, p->bytes_done, p->bytes_total, p->rate);
    return 0;   // 返回非零以取消
}
nodestone_client_download_files(client, requests, n, on_progress, NULL, NULL, &batch, &error);
```

从进度回调返回非零（或设置 `*cancel_flag`）会以 `NS_ERROR_CANCELLED` 中止下载。取消不再只在一个种子结束处生效：它会在约 50 ms 内传到 HTTP 层，所以卡住的 DNS 查询、卡住的 TLS 握手、正在拉取清单、`.torrent` 或直链文件的请求都会被打断，而不用等整个 `request_timeout_seconds` 走完。文件下载的请求超时按响应体空闲时间计，只要还有字节持续到达，慢速传输不会因总时长超过 `request_timeout_seconds` 被误杀。已经取消的种子会被移出会话，未完成的 `.part` 文件会被删掉。

进度回调在该客户端的回调线程上执行，`nodestone_client_download_files()` / `nodestone_client_fetch_files()` 返回前会冲刷已排队的回调，因此它们返回后不会再收到属于这次调用的进度。传输结束（无论成功还是失败）会发出终帧：`files_done == files_total`、`current_nsfid == NULL`；整批结果仍以 `NodestoneBatchResult` 为准。`bytes_done` 和 `files_done` 在批内不回退；聚合字段（`upload_rate`、`download_rate`、`num_peers`、`num_seeds`、`torrent_count`、`total_upload`、`total_download`）来自当前会话中所有种子。

落盘一致性：直链先写 `<target>.part`，同步（`fsync` / `FlushFileBuffers`）后再 rename 到目标；清单、元数据与校验缓存的原子写同样在 rename 前同步；种子文件在 libtorrent 报告磁盘缓存已刷新后、报告成功前逐个同步。POSIX 下 rename 后还会尽力 `fsync` 父目录。

### 额外校验：对照 Mojang / BMCLAPI 的官方哈希

种子里的 Merkle 树能证明“这份字节就是种子作者发布的字节”，但证明不了“种子作者发布的就是 Mojang 发布的那份”。0.4.0 补上了这一层：拿官方的版本元数据（`versions/<id>/<id>.json` 与 `assets/indexes/<id>.json`）里的 SHA-1 去核对下载结果。

```c
NodestoneOptions options;
nodestone_options_init(&options);
options.metadata_verification = NODESTONE_VERIFY_AUTO;   /* 0 = 不动；其余见 NODESTONE_VERIFY_* */
options.metadata_timeout_seconds = 15;          /* 0 表示用默认值 */
const char* ids[] = { "1.21.4" };               /* version 清单里的 id，可以给多个 */
options.version_metadata_ids = ids;
options.version_metadata_id_count = 1;
nodestone_client_set_options(client, &options, &error);

NodestoneBatchResult batch;
nodestone_client_download_files(client, requests, n, NULL, NULL, NULL, &batch, &error);
printf("校验通过 %d，无法校验 %d，失败 %zu\n",
       batch.files_verified, batch.files_unverifiable, batch.failure_count);
```

`metadata_verification` 用命名常量取值：`NODESTONE_VERIFY_MOJANG`（只用 Mojang 的元数据主机）、`NODESTONE_VERIFY_BMCLAPI`（只用 BMCLAPI，中国大陆常用镜像）、`NODESTONE_VERIFY_AUTO`（先 Mojang、失败再 BMCLAPI）；`0` 表示不改动，`nodestone_options_init()` 写的是 `NODESTONE_VERIFY_AUTO`（默认开启）；要显式关闭用 `NODESTONE_VERIFY_DISABLED`。`metadata_base_url` 非空时**只**用它，上面三种的隐含主机全部让位——自建元数据镜像走这条路。

语义上有四件事必须知道：

* **它不额外下载任何文件。** 校验只发生在“字节已经落盘”之后：取一条元数据里描述该 URL 的 SHA-1（`verify_file`，`src/client.cpp:1757`），与本地的 SHA-1 比较。磁盘上本来就有的文件也会被校验，所以升级 SDK 后第一次下载会顺带把旧文件也过一遍。
* **不匹配就删。** 哈希不符时 SDK 记录一条日志（`... failed extra verification: <id> expects SHA-1 <exp>, the file has <act>`）、删掉这个文件、把它记进 `failed_nsfids` / `failed_codes`（`NS_ERROR_INTEGRITY_FAILURE`）；`fail_fast = NODESTONE_OFF` 时整批继续，`NODESTONE_ON`（默认）时抛出 `Error(IntegrityFailure)` 带上 `orig_url` / `nsfid` / `local_revision`。
* **元数据没描述的文件不算失败。** 有些 URL 官方元数据根本不提（最典型的是只在 asset index 里出现的物件，以及任何不属于该版本的第三方文件），它们被计进 `files_unverifiable` 并**照常接受**。想区分“没核对”和“核对通过”，就看这两个计数。
* **它需要版本 id。** `version_metadata_ids` 为空而 `metadata_verification` 开着时，SDK 记一条 `extra verification is enabled but no version id was given; files are checked against the torrent only` 然后什么也不校验；`downloadFiles()` / `fetchFiles()` 的第四个参数可以在单次调用上追加 id（C++ 0.4 的 C ABI 只认 `NodestoneOptions` 里的列表；0.5 的 C ABI v5 在 `download_files` / `fetch_files` 参数中也接受并追加去重 `version_metadata_ids`）。

首次通过 SHA-1 校验后，SDK 在 `<download_dir>/.nsverify.json` 记录文件路径、大小、mtime 与 SHA-1；后续大小与 mtime 未变时直接命中缓存，不再重复读取大文件。要完全关闭额外校验，请显式设 `metadata_verification = Disabled` / `NODESTONE_VERIFY_DISABLED`；只设默认 `Auto` 但不提供 `version_metadata_ids` 时只记警告，不执行额外校验。

开销：每个没有缓存命中的被校验文件多一次版本元数据查找（第一次会取 `version_manifest_v2.json` 与该版本的 `.json`，之后按 `metadata_base_url` 的 host 缓存），加上一次本地 SHA-1 计算。一个完整版本是几万个文件，SHA-1 的开销是千兆字节级别的顺序读——已有 `.nsverify.json` 记录的文件可避免重复开销。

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

### 按版本做种：`nodestone_client_seed_version`

一个个找 `.torrent`、逐个 `seed_torrent()` 太笨：一个游戏版本由几十到几百个种子组成，而启动器手上只有一个 `versions/<id>/<id>.json`。0.4.0 让 SDK 自己把那份版本文档翻成种子集合，并在**原地**做种——不复制、不移动、不额外占磁盘。

```c
NodestoneSeedVersionResult seeded;
/* version_json 指向本地的 versions/1.21.4/1.21.4.json；
 * seed_dir 传 NULL 表示"就用这份 JSON 所在的目录"。 */
int rc = nodestone_client_seed_version(client, "/data/mc/versions/1.21.4/1.21.4.json",
                                       NULL,      /* seed_dir */
                                       1,         /* fetch_missing_metadata */
                                       &seeded, &error);
if (rc != NS_OK) {
    fprintf(stderr, "%s: %s\n", nodestone_error_code_name(error.code), error.message);
} else {
    printf("%s: %zu 个种子、%zu 个文件在做种，缺 %zu、未知 %zu\n",
           seeded.version_id, seeded.torrents_added, seeded.files_seeded,
           seeded.files_missing, seeded.files_unknown);
    for (size_t i = 0; i < seeded.missing_count; ++i)
        printf("  缺: %s\n", seeded.missing[i]);       /* 最多 32 条示例 */
    nodestone_seed_version_result_free(&seeded);
}
```

它做的事，按顺序：

1. 读并解析 `version_json`。这是启动器自己的元数据（`client` 指向 `<id>.jar`，`libraries` 给 maven 坐标与路径，`assetIndex` 给资源索引），不需要联网。
2. 定出三个根目录。`seed_dir` 优先；为 `NULL` 时用 version JSON 的**父目录**（也就是 `versions/<id>/`，标准布局）。`assets` / `libraries` 各自先看显式参数，再看版本目录下的同名子目录，再看版本目录**旁边**的同名目录——Minecraft 的标准布局里它们都在 `.minecraft/` 下，与 `versions/` 平级。原生库（natives）不需要单独指定目录：版本文档给它们的 URL 就是 Maven 布局，它们落在 `libraries_dir` 下，同一个 jar 既用于加载也用于做种（解压出来的 DLL 不在清单里，不参与做种）。
3. 把版本文档里的每个 URL 换成 NSFID，用这些 NSFID 到本地清单里查对应的种子哈希（`nsci` 索引）。`<id>.json`、`<asset_index>.json` 这类**直接文件**（不是种子）会被跳过并计入 `unknown`。
4. 每个命中的种子按“磁盘上已经有哪些文件”修剪：只有**普通文件且大小与版本文档/资源索引一致**的才算在，作为 `have_files` 交给引擎；路径不存在、是目录/设备或大小不符的一律标成 `dont_download` 并计入 `files_missing`。所以缺文件或文件损坏的版本也能做种，缺的部分不会让校验失败，也不会被修复或下载。
5. 用 `seed_dir` / `assets_dir` / `libraries_dir` 的公共前缀算出 `save_path`，一次性把整批种子加进会话。交给引擎的每个文件目标都是**相对 `save_path`** 的路径——引擎只把这份形如 `<相对路径> -> <目标>` 的映射直接拼到 `save_path` 后面，不做二次解析，所以启动器从哪个工作目录（CWD）去调这个接口都不影响结果；缺省 `seed_dir` 时相对基准就是 `versions/<id>/`。

| 调用 | 效果 |
| --- | --- |
| `nodestone_client_seed_version(client, version_json, seed_dir, fetch_missing_metadata, &result, &err)` | 按一个版本做种；`&result` 归调用方，用 `nodestone_seed_version_result_free()` 释放 |
| `nodestone_seed_version_result_free(&result)` | 释放 `version_id`、`torrent_hashes`、`missing`、`unknown` 及其内部字符串 |

`NodestoneSeedVersionResult` 的字段：`version_id`、`torrents_added`、`files_seeded`、`files_missing`、`files_unknown`、`torrent_hashes` / `torrent_hash_count`（本次加进去的种子哈希，可以直接喂给 `nodestone_client_seed_status()`）、`missing` / `missing_count`、`unknown` / `unknown_count`。`missing` 与 `unknown` 是**示例列表，最多各 32 条**；总数看 `files_*` 计数，不要数数组长度。

`fetch_missing_metadata` 为 `0` 时只认本地文件：版本文档里提到的资源索引文件（`assets/indexes/<id>.json`）不存在就直接跳过，不联网。为 `1` 时允许按版本文档里的 `assetIndex.url` 去取一份——注意那是个普通 HTTPS 请求，会走 SDK 的 HTTP 栈与代理设置，但**不**走 BT 引擎。想在完全离线的机器上做种就传 `0`。

错误码：`version_json` 为空或文件不存在返回 `NS_ERROR_INVALID_ARGUMENT`（`message` 分别是 `version_json must name the version's JSON document` 与 `version document not found: <path>`）；JSON 解析失败同样是 `NS_ERROR_INVALID_ARGUMENT`（`message` 形如 `<path>: <细节>`）——这个接口不抛 `ParseError`，版本文档读不出来一律是参数错误；磁盘不可写返回 `NS_ERROR_STORAGE_FAILURE`。**清单发布不了这个版本的任何文件时返回 `NS_ERROR_METADATA_UNAVAILABLE`（44）**：判据是 `torrents_added == 0 && files_seeded == 0`，最常见的成因是清单覆盖的是另一种 Minecraft 发行版，其次是这份版本文档的文件全部继承自父版本。它不是“已经装完了”那种成功——前者要提示用户换源或换版本，后者只是没东西可做种，启动器必须能区分，所以 0.4.0 起改成了错误。取不到资源索引**不是**错误：`fetch_missing_metadata` 开着但取不到、或取回的文件解析不了，都会被静默忽略（唯一例外是取消，它会向上抛 `NS_ERROR_CANCELLED`；`client.h` 的 `@throws Error(SourceUnreachable)` 与实现不符，实际代码把这类失败吞掉了），代价是那些只被索引描述的资源被计入 `files_unknown`——这时做种仍然成立，只是少了资源对象那一批文件。

单个种子的失败不会让整个调用失败：加不进去的种子只记一条日志（`failed to seed <hash>: ...`），其余继续，返回值仍是 `NS_OK`。要确认“我以为都进去了”的话，比对 `torrents_added` 与 `torrent_hash_count` 同自己算出的期望值。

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
- 注意「0 是不限」只对 `nodestone_client_set_upload_limits()` 成立；`NodestoneOptions::upload_limits` 里的 `0` 按整个结构体的统一规则是**未设置**（`create()` 取默认的不限，`set_options()` 保持当前值）。所以要把已经设过的配额改回不限，得用 `nodestone_client_set_upload_limits()` 传 `{0, 0}`，在 `set_options()` 里填 0 什么也不会发生。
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
| `nodestone_client_shutdown` | 停止会话、取消进行中的操作并等待其退出；可重复调用，句柄在 `_destroy` 前仍有效 |
| `nodestone_client_diagnostics` | 用于错误报告的多行快照（拥有的字符串） |
| `nodestone_client_set_log_callback` | 安装/移除 `(level, message, user)` 接收器 |
| `nodestone_client_set_options` | 在线套用一份配置补丁（见「运行时配置」） |
| `nodestone_client_options_json` | 读出生效配置的扁平 JSON（拥有的字符串） |
| `nodestone_client_uploaded_today` / `_remaining_daily_upload` | 今日已上传字节数 / 今日剩余额度（`-1` = 无日上限） |

## 工具函数

| 调用 | 返回 |
| --- | --- |
| `nodestone_sdk_version()` | 构建时的 SDK 版本，形如 `"1.2.3"`（静态；由 CMake `project(... VERSION ...)` 决定） |
| `nodestone_ncp_version()` | `"v0.11"`（静态） |
| `nodestone_libtorrent_version()` | 例如 `"2.1.3.0"`（静态） |
| `nodestone_nsfid_for_url(url, &out, &err)` | `url:<Base64(normalize_url(url))>`（拥有） |
| `nodestone_default_compass_url()` | 内置清单源 `"https://compass.nodest.one"`（静态；**不要 free**） |
| `nodestone_default_metadata_base_url()` | 内置元数据主机 `"https://piston-meta.mojang.com"`（静态；**不要 free**） |
| `nodestone_string_free(s)` | 释放 SDK 返回的字符串 |

## 结构体尺寸与 ABI

每一次追加都只往结构体**末尾**加成员，这是这条 ABI 唯一的安全加法。

**0.3.0 — 0.4.0（当前）**

| 结构体 | 尺寸（x64） | 追加的成员 |
| --- | --- | --- |
| `NodestoneOptions` | 144 → 200 | `int metadata_verification`、`const char* metadata_base_url`、`int metadata_timeout_seconds`、`const char** version_metadata_ids`、`size_t version_metadata_id_count`、`int web_seed_stall_timeout_seconds`、`int web_seed_stall_rate_bytes`、`int web_seed_dwell_seconds`、`int web_seed_stall_limit` |
| `NodestoneBatchResult` | 40 → 48 | `int files_verified` / `int files_unverifiable`（额外校验的两个计数） |
| `NodestoneSeedVersionResult` | 88（新增） | `nodestone_client_seed_version()` 的返回结构，配 `nodestone_seed_version_result_free()` |

新字段在 x64 上的偏移：`metadata_verification` 144、`metadata_base_url` 152、
`metadata_timeout_seconds` 160、`version_metadata_ids` 168、
`version_metadata_id_count` 176、`web_seed_stall_timeout_seconds` 184、
`web_seed_stall_rate_bytes` 188、`web_seed_dwell_seconds` 192、
`web_seed_stall_limit` 196。原有字段一个都没动：0.3.0 那批偏移（`client_id` 104、
`stall_timeout_seconds` 112、`max_parallel_torrents` 116、`upload_rate_limit` 120、
`upload_limits` 128）在 0.4.0 里完全一样。

**0.2.x — 0.3.0（上一轮）**

| 结构体 | 尺寸（x64） | 追加的成员 |
| --- | --- | --- |
| `NodestoneProvider` | 40 → 48 | `int allow_legacy_signatures`（0 = 只接受 v0.11 的 `ED` 签名，1 = 也接受旧的 `Ed`） |
| `NodestoneOptions` | 112 → 144 | `int upload_rate_limit`（兼容用的标量别名）与 `NodestoneUploadLimits upload_limits` |
| `NodestoneUploadLimits` | 16（新增） | `long long rate_limit` / `long long daily_limit` |
| `NodestoneProgress` | 40 → 88 | `upload_rate` / `download_rate` / `num_peers` / `num_seeds` / `torrent_count` / `total_upload` / `total_download` |

那一轮比的是**最近一个发布 tag**——`native-v0.2.1` 与 `native-v0.2.2` 的
`NodestoneOptions` 都是 112 字节。之间还有一个**从未发过版**的形态：`main` 上
`10ae5dc` 已经追加了 `stall_timeout_seconds` 与 `max_parallel_torrents`，把它推到
120 字节，但那个提交既没打 tag 也没进过任何原生包。所以按发布版算，0.2.x →
0.3.0 的跨度是 **112 → 144**；如果你手上有一份直接跟着 `main` 编出来的中间态
（只有那两个字段、没有上传配额），它是 120，不在支持矩阵里。

**跨版本不兼容，这是设计上的取舍。** 追加成员让**新编译的**代码保持原有字段
偏移不变，但不等于旧二进制能配新库：用 0.3.0 头文件编译出来的启动器交给 DLL 的
是一块 144 字节的结构体，而 0.4.0 的库读到 `metadata_verification` 时已经越过
调用方分配的内存边界；反过来，用 0.4.0 头文件编译的启动器配 0.3.0 的 DLL，
库只写前 144 字节——恰好不崩，但额外校验与切换成本四项会被静默忽略，这种
"看起来能用"的组合比崩溃更难查。SDK 既不做结构体尺寸探测，也没有版本握手
（`NodestoneOptions` 里没有 size 字段），所以它无法判断调用方给的是哪一版。

规则只有一条：**升级 SDK 时，只要你的代码编译过 C ABI 头文件，就重编一遍。**
只换 `.dll` 不动调用方是不安全的，两个方向都不安全。

## 内存所有权一览

| 对象 | 释放方式 |
| --- | --- |
| `NodestoneClient*` | `nodestone_client_destroy` |
| 任何 `out_*` 字符串返回的 `char*` | `nodestone_string_free` |
| `NodestoneDeliveryResult` | `nodestone_delivery_result_free` |
| `NodestoneTorrentMeta`（独立） | `nodestone_torrent_meta_free` |
| `NodestoneBatchResult` | `nodestone_batch_result_free` |
| `NodestoneSeedVersionResult` | `nodestone_seed_version_result_free` |
| `NodestoneTorrentListingResult` | `nodestone_torrent_listing_free` |
| `NodestoneProviderInfo` | `nodestone_provider_info_free`（连内部的字符串数组一起） |
| 版本字符串 | 永不——静态存储 |

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
