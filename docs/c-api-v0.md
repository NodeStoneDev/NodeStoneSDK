# C ABI 0 参考

本文档描述公开 C ABI 0 的库名、头文件、导出函数、JSON 模式与调用约定。头文件是接口的最终来源，文件位于 `include/nodestone/nodestone.h`。

## 库与头文件

| 平台 | 共享库 | 链接与安装信息 |
| --- | --- | --- |
| Windows | `nodestone.dll` | MinGW/clang 导入库 `libnodestone.dll.a`、MSVC 导入库 `nodestone.lib` |
| Linux | `libnodestone.so.0` | SONAME 为 `libnodestone.so.0`，附带 `libnodestone.so` 符号链接 |
| macOS | `libnodestone.0.dylib` | install name 为 `@rpath/libnodestone.0.dylib`，附带 `libnodestone.dylib` 符号链接 |

调用方包含头文件后链接 `nodestone`：

Windows 的 MinGW/clang 工具链链接 `lib/libnodestone.dll.a`，MSVC 工具链把 `lib` 加入链接器搜索路径并链接 `nodestone.lib`；两者都加载同一个 `bin/nodestone.dll`。

```c
#include <nodestone/nodestone.h>
```

## 版本与 ABI 策略

SDK 当前稳定版本为 0.5.4，ABI 版本为 0：宏 `NODESTONE_ABI_VERSION` 的值为 `0u`，`nodestone_abi_version()` 返回同一数值。ABI 0 是稳定契约，同一 ABI 版本内的导出符号与 JSON 结构保持兼容；任何不兼容的调整都必须提升 ABI 版本，并同步更新各平台的库名、SONAME、install name 与 Windows DLL 命名规则。

`nodestone_version()` 返回产品版本字符串（如 `0.5.4`），它是软件版本而非 ABI 版本；集成方判断二进制兼容性时应检查 `nodestone_abi_version()` 是否等于编译期宏 `NODESTONE_ABI_VERSION`。

## 类型与回调

公开头文件只暴露不透明句柄、标量返回码、UTF-8 JSON 字符串与回调函数类型，不暴露任何 Rust 或 C 结构体布局：

- `nodestone_client`：客户端不透明句柄，由 `nodestone_client_open` 创建，由 `nodestone_client_close` 释放。
- `nodestone_cancel`：取消句柄，由 `nodestone_cancel_new` 创建，由 `nodestone_cancel_free` 释放；多个线程可共享同一句柄。
- `nodestone_progress_callback`：进度回调，签名 `void (*)(void *user, const char *progress_json)`。
- `nodestone_log_callback`：日志回调，签名 `void (*)(void *user, const char *log_json)`。

## 导出函数

同步接口如下；异步任务接口（`nodestone_job_submit`、`nodestone_job_wait`、`nodestone_job_is_done`、`nodestone_job_cancel`、`nodestone_job_free`）属于同一 ABI 0，见 [async-api.md](async-api.md)。

```c
uint32_t nodestone_abi_version(void);
const char *nodestone_version(void);
const char *nodestone_libtorrent_version(void);
const char *nodestone_error_code_name(int32_t code);
const char *nodestone_ncp_version(void);
const char *nodestone_default_compass_url(void);
const char *nodestone_default_metadata_base_url(void);

int32_t nodestone_nsfid_for_url(const char *orig_url,
                                char **out_nsfid,
                                char **error_json);
void nodestone_string_free(char *string);

nodestone_client *nodestone_client_open(const char *config_json,
                                        char **error_json);
void nodestone_client_close(nodestone_client *client);
void nodestone_client_set_log_callback(nodestone_client *client,
                                       nodestone_log_callback callback,
                                       void *user);
int32_t nodestone_client_call(nodestone_client *client,
                              const char *op_json,
                              nodestone_progress_callback progress_cb,
                              nodestone_log_callback log_cb,
                              void *user,
                              nodestone_cancel *cancel,
                              char **out_json);

nodestone_cancel *nodestone_cancel_new(void);
void nodestone_cancel_cancel(nodestone_cancel *cancel);
int32_t nodestone_cancel_is_cancelled(nodestone_cancel *cancel);
void nodestone_cancel_free(nodestone_cancel *cancel);
```

各函数语义如下：

- `nodestone_abi_version()`：返回 `NODESTONE_ABI_VERSION`，当前为 0。
- `nodestone_version()`：返回产品版本字符串的静态指针，不得释放。
- `nodestone_libtorrent_version()`：返回所链接 libtorrent 的版本字符串；未链接或无法获取时返回 `"unknown"`，不得释放。
- `nodestone_error_code_name(code)`：返回错误码的符号名，未知数值返回 `"Unknown"`，不得释放。
- `nodestone_ncp_version()`：返回实现的 NCP 修订（当前为 `v0.12`），不得释放。
- `nodestone_default_compass_url()` 与 `nodestone_default_metadata_base_url()`：返回内置清单源与 Mojang 元数据镜像地址，不得释放。
- `nodestone_nsfid_for_url()`：计算输入 URL 的 NSFID（`url:` 加规范化 HTTP(S) URL 的 Base64），忽略首尾空白。成功时向 `out_nsfid` 写入由 `nodestone_string_free` 释放的字符串，将非空的 `error_json` 置为 `NULL` 并返回 0；失败时将 `out_nsfid` 置为 `NULL`，在非空的 `error_json` 中写入错误对象并返回错误码。`out_nsfid` 必须是有效非空指针，`error_json` 可为 `NULL`。
- `nodestone_string_free()`：释放通过 `char **` 输出或由 `nodestone_nsfid_for_url` 返回的字符串；传入 `NULL` 无操作。不得用于释放静态字符串，也不得重复释放。
- `nodestone_client_open()`：按配置 JSON 打开客户端。成功返回句柄并将非空 `error_json` 置为 `NULL`；失败返回 `NULL`，并在非空 `error_json` 中写入调用方持有的错误对象。
- `nodestone_client_close()`：关闭并释放客户端句柄，传入 `NULL` 无操作；外层 close 返回后不得再解引用该指针。其他线程正在执行中的调用由内部引用保持有效；持久日志回调会被清除，其他线程上正在执行的回调在返回前等待结束，返回后不再触发。在持久回调内调用 close 是安全的：外层 close 会先标记句柄正在关闭，`shutdown` 产生的最后一条 `"client shut down"` 日志可能再次进入该回调，此时同一线程上对同一句柄的嵌套 close 直接返回，不会二次释放。多线程并发调用 close 需由调用方串行化，仅支持回调线程上的重入 close。
- `nodestone_client_set_log_callback()`：注册、替换或清除客户端的持久日志回调，`callback` 为 `NULL` 时清除，`client` 为 `NULL` 无操作。回调与 `user` 保留到被替换、清除或 `nodestone_client_close()` 返回；它接收该客户端的全部核心日志，包括调用返回后由引擎或后台线程产生的事件，可在任意触发日志的线程上运行。回调不持内部锁执行，可重入调用本函数、`nodestone_cancel_cancel()` 或 `nodestone_client_close()`；阻塞回调会阻塞触发线程并可能阻塞并发的注册变更。注册、替换或清除会等待旧注册在其他线程上已开始执行的回调返回，当前线程上正在执行的回调帧除外，但本函数返回后旧回调不再收到新事件。
- `nodestone_client_call()`：执行一个操作信封。`client` 为 `NULL` 时返回 `NotInitialised`（2）；`op_json` 必须是以 NUL 结尾的合法 UTF-8 JSON，非空且不超过 `NODESTONE_MAX_JSON_BYTES`；`out_json` 必须为非空指针，否则返回 `InvalidArgument`（1）。每次调用都会在返回前填充非空的 `*out_json`，成功与失败均返回调用方持有的 JSON 字符串。Rust 侧的 panic 在边界处被捕获并映射为 `InternalError`（99）。
- `nodestone_cancel_new()`：创建未取消的取消句柄，分配失败返回 `NULL`。
- `nodestone_cancel_cancel()`：请求取消，可从任意线程或进度回调中调用；传入 `NULL` 无操作。
- `nodestone_cancel_is_cancelled()`：已请求取消时返回 1，否则返回 0；传入 `NULL` 时按头文件约定返回 1。
- `nodestone_cancel_free()`：释放取消句柄，传入 `NULL` 无操作。

## 内存与所有权

- 通过 `char **` 输出返回的字符串（`out_json`、`error_json`、`out_nsfid`）均由库分配，调用方必须通过 `nodestone_string_free` 释放且仅释放一次，不得使用 `free()`。
- `nodestone_version`、`nodestone_ncp_version`、`nodestone_libtorrent_version`、`nodestone_error_code_name`、`nodestone_default_compass_url` 与 `nodestone_default_metadata_base_url` 返回静态字符串，不得释放。
- 输入的 `config_json` 与 `op_json` 只在调用期间借用，返回后库不再持有指针；错误消息中不会出现 NUL 字符。
- 回调收到的 JSON 字符串只在回调执行期间有效，需要保留的数据必须自行复制。

## 线程与回调规则

- `nodestone_client` 与 `nodestone_cancel` 可在多个线程并发使用，但调用方不得在一线程仍使用句柄时释放它；内部引用计数保证另一线程关闭句柄时进行中的调用仍然安全。
- 进度回调与单次调用的 `log_cb` 都在调用 `nodestone_client_call` 的线程上同步执行，调用返回后不再触发，库也不保留这两个回调指针或它们的 `user` 指针。
- 持久日志回调由 `nodestone_client_set_log_callback()` 注册，保留到被替换、清除或客户端关闭；它可在任意线程触发，不保证与调用线程相同，且可能在调用返回后继续收到引擎或后台线程的日志。`user` 指针必须保持有效直到注册被替换、清除或客户端关闭。
- 带进度的操作保证最后一个进度帧满足 `"terminal": true`，包括出错、取消与提前校验失败路径；终态帧之后的事件会被抑制。不带进度的操作即使传入回调也不会触发进度回调。
- 进度回调与单次 `log_cb` 中可以调用 `nodestone_cancel_cancel` 或 `nodestone_client_close`；由于回调同步执行，耗时较长的回调会阻塞当前操作。持久回调在无内部锁状态下执行，可重入注册、取消或关闭同一客户端，但重入操作可能递归；回调内 close 触发的关闭日志重入回调时，再次 close 为无操作。
- 单次 `log_cb` 与持久回调各收到一次同一事件，不会重复投递；`log_cb` 为 `NULL` 时事件仍投递给持久回调，两者都未注册时日志事件被丢弃。持久回调返回后，旧注册不会再收到新事件；`nodestone_client_close()` 返回后不再触发该客户端的任何日志回调。

## 错误处理

失败调用返回非零错误码，并通过 `out_json` 或 `error_json` 返回错误对象：

```json
{
  "code": 1,
  "code_name": "InvalidArgument",
  "message": "human-readable detail",
  "phase": "parse",
  "orig_url": null,
  "nsfid": null,
  "retryable": false,
  "local_revision": -1
}
```

`phase` 取值为 `parse`、`http`、`io`、`engine`、`verify`、`unknown` 之一；`local_revision` 在不可用时为 -1。

| 数值 | 符号名 | 含义 |
| --- | --- | --- |
| 0 | `Ok` | 成功 |
| 1 | `InvalidArgument` | 参数、JSON 或选项非法 |
| 2 | `NotInitialised` | 句柄为空或客户端未初始化 |
| 10 | `SourceUnreachable` | 清单源或下载源不可达 |
| 11 | `ManifestRejected` | 清单格式或内容被拒绝 |
| 12 | `NoUsableSource` | 没有可用来源 |
| 13 | `RevisionRollback` | 清单修订号回退 |
| 14 | `IntegrityFailure` | 内容摘要或完整性校验失败 |
| 20 | `NotFound` | 条目或本地文件不存在 |
| 30 | `TorrentUnavailable` | 种子不在会话中或元数据不可得 |
| 31 | `TorrentInvalid` | 种子元数据非法 |
| 32 | `DownloadFailed` | 下载失败或做种服务异常 |
| 33 | `Cancelled` | 操作已取消 |
| 40 | `StorageFailure` | 状态库或文件系统错误 |
| 41 | `SignatureFailure` | 清单签名或密钥校验失败 |
| 42 | `CaBundleMissing` | 缺少可用 CA 证书 |
| 43 | `UploadDisabled` | 上传或做种被策略或计费状态禁止 |
| 44 | `MetadataUnavailable` | 版本元数据不可用 |
| 45 | `DiskFull` | 磁盘空间不足 |
| 99 | `InternalError` | 内部错误或边界处捕获的 panic |

## 限制与校验

- JSON 输入上限为 16 MiB（`NODESTONE_MAX_JSON_BYTES` = 16777216 字节，不含结尾 NUL）。
- 操作名长度为 1 至 128 字节；客户端配置与操作参数都拒绝未知字段。
- 操作信封中的 `args` 可省略或为 `null`，等价于 `{}`；`schema_version` 可省略，出现时必须为 1。
- 路径以 JSON 字符串传递，由核心按本地路径处理；数据中的 NUL 码点使用 `\u0000` 表示。
- 负数 `upload_limits` 与负数 `max_web_seed_connections` 在解析阶段被拒绝为 `InvalidArgument`；其余选项组合在打开客户端时校验。

## 配置 JSON

```json
{
  "cache_dir": "/path/to/cache",
  "download_dir": "/path/to/downloads",
  "providers": [
    {
      "namespace": "minecraft",
      "urls": ["https://example.invalid/manifest.json"],
      "keys": ["<base64 public key>"],
      "allow_legacy_signatures": false
    }
  ],
  "options": {}
}
```

`cache_dir`、`download_dir`、`providers` 必填且非空；`providers` 的 `namespace` 必须非空且唯一，`urls` 与 `keys` 至少各有一项；`options` 可省略，默认 `{}`。

`Options` 字段全部可选，省略时保留当前值，在配置中首次出现时取核心默认值；`set_options` 会把提供的字段作为补丁合并，不重置未提供的字段：

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `enable_dht` | `true` | 是否启用 DHT |
| `enable_lsd` | `false` | 是否启用本地服务发现 |
| `fail_fast` | `false` | 批量操作中单个文件失败时是否中止整批并返回顶层错误；关闭（默认）时失败写入逐项结果 |
| `resume` | `true` | 直链下载是否从稳定的 `.part` 与 `.part.meta` 续传（Range/If-Range）；`NODESTONE_RESUME=off` 可强制关闭 |
| `nat_traversal` | `"auto"` | 内置端口映射：`"off"`、`"auto"`、`"upnp"` 或 `"natpmp"`。`auto` 同时尝试 UPnP 与 NAT-PMP；`NODESTONE_NAT=off` 可强制关闭 |
| `listen_port_start` | `6881` | 监听起始端口；0 由系统分配 |
| `listen_port_end` | `6891` | 监听结束端口；小于起始端口时只用起始端口；起始端口为 0 时不启用端口范围 |
| `extra_trackers` | 空 | 额外 tracker 列表 |
| `user_agent` | 核心默认 | HTTP 用户代理 |
| `session_state_path` | 核心默认 | 会话恢复数据目录 |
| `client_id` | 核心默认 | 客户端标识 |
| `max_web_seed_connections` | `64` | web seed 连接上限，非负；0 视为默认值 |
| `download_rate_limit` | `0` | libtorrent 会话级下载限速（字节/秒），范围 `0..=2147483647`；0 表示不限。只限制 peer 与 web seed 流量，不影响直链 HTTP |
| `enable_peers` | `true` | 是否允许 BitTorrent peer 传输；关闭时断开已有 peer 连接，tracker、DHT、LSD 的发现设置不受影响 |
| `enable_web_seeds` | `true` | 是否允许 HTTP web seed（含种子 url-list 与 NS 注入源）；关闭时立即断连并保留候选，重新开启后复用 |
| `enable_trackers` | `true` | 是否允许 tracker announce 与 scrape；关闭时立即停止后续请求及定时器，重新开启后恢复调度，不影响 peer、web seed、DHT 与 LSD |
| `source_filter` | `"both"` | `"both"`、`"mirror"` 或 `"origin"`；兼容整数 1/2/3 |
| `stall_timeout_seconds` | `30` | 停滞判定秒数，0 视为默认值，负数禁用 |
| `max_parallel_torrents` | `8` | 并行种子数上限，0 视为默认值，负数不限 |
| `upload_limits` | 均 0 | `rate_limit` 与 `daily_limit` 非负 i64，0 表示不限 |
| `upload_policy` | 见下文 | `seed_on_metered`、`upload_while_downloading`、`detect_network_cost` 三个布尔值 |
| `proxy` | `mode: "auto"` | `auto` 使用环境变量与系统设置，`disabled` 直连，`explicit` 使用 `url` 与可选 `no_proxy` |
| `tls` | 空 | `extra_root_certificates` 为额外 PEM 根证书路径列表 |
| `manifest_ttl_seconds` | `60` | 清单缓存秒数 |
| `connect_timeout_seconds` | `10` | 连接超时秒数 |
| `request_timeout_seconds` | `60` | 请求超时秒数 |
| `max_manifest_bytes` | `33554432` | 清单大小上限 |
| `max_torrent_bytes` | `33554432` | 种子元数据大小上限 |
| `max_sources_to_try` | `4` | 单个条目最多尝试的来源数 |
| `web_seed_stall_timeout_seconds` | `15` | web seed 停滞超时 |
| `web_seed_stall_rate_bytes` | `1` | web seed 停滞判定速率 |
| `web_seed_dwell_seconds` | `8` | web seed 切换驻留秒数 |
| `web_seed_stall_limit` | `24` | web seed 停滞切换上限 |
| `metadata_verification` | `"auto"` | `"disabled"`、`"mojang"`、`"bmclapi"` 或 `"auto"`；兼容整数 1/2/3/4 |
| `metadata_base_url` | `""` | 空字符串表示内置镜像 |
| `metadata_timeout_seconds` | `15` | 元数据请求超时秒数 |
| `version_metadata_ids` | 空 | 版本元数据标识列表 |

`upload_policy` 三个字段的默认值为 `seed_on_metered: false`、`upload_while_downloading: true`、`detect_network_cost: true`。`upload_while_downloading` 的出厂默认 `true` 用于兼容既有接入；需要下载期不上传的启动器必须显式传入 `false`，两种推荐配方见[启动器接入指南](launcher-integration.md)。显式代理模式必须提供 `url`（支持 `http`、`https`、`socks5`、`socks5h`），其他模式拒绝 `url` 与 `no_proxy`；代理配置非法或额外根证书不可读、非 PEM 时，打开客户端返回 `InvalidArgument`。系统根证书之外还可增量加载 `NODESTONE_CA_BUNDLE`、Windows 模块旁 `nodestone-ca.pem` 与 `SSL_CERT_FILE` 中的 PEM 证书，这类兼容来源缺失或无效时忽略。`options_json` 返回生效后的选项值，其中包括归一化后的数值枚举常量、生效上限与 `proxy`、`tls` 对象。

`enable_peers=false` 只关闭 peer 传输，不会自动关闭 tracker、DHT 或 LSD；需要纯 HTTP 下载时应在打开客户端时同时配置 `enable_trackers=false`、`enable_dht=false`、`enable_lsd=false` 与 `nat_traversal="off"`，并保留 `enable_web_seeds=true`。运行期可用 `set_peers_enabled`、`set_web_seeds_enabled` 与 `set_trackers_enabled` 切换对应开关。

`upload_limits.rate_limit` 是 libtorrent 上传通道的速率上限，`daily_limit` 是每日上传字节上限，两者均为 0 时表示不限。每日用量按 UTC 日切，持久化保存且跨会话累计；统计口径是 libtorrent 各种子的上传字节之和，不含 DHT、tracker 等控制流量。达到 `daily_limit` 后，SDK 硬阻断种子分片负载上传，停止读取和发送分片数据，并保持到 UTC 日切、调高额度或取消额度。硬阻断仍放行握手、请求、控制消息与元数据扩展，以便下载继续进行，这些少量非分片字节仍可能计入 libtorrent 上传统计，因此不能把该状态理解成所有链路字节严格为 0。额度在下载进度与做种服务的轮询采样点累计，达到额度前的最后一个采样间隔可能略有超出，不能当作严格的实时上限。

`upload_while_downloading=false` 时，只要客户端存在活动 torrent 下载，SDK 就对任意网络类型（`unmetered`、`metered` 与 `unknown`）硬阻断种子分片上传，不依赖网络计费状态；下载结束后解除该临时阻断。此字段不是全局上传总开关：它不禁止显式 `seed_*`，下载完成后的做种仍由 `seed_on_metered` 与准入控制决定。该阻断不改变 `rate_limit` 或下载速率，与每日额度的硬阻断独立生效。具体推荐配方与风险披露见[启动器接入指南](launcher-integration.md)。

四个 `web_seed_*` 数值遵循旧 C ABI 约定：`0` 保留当前值（打开客户端时为默认值），正数按上限 `3600` 秒、`1048576` 字节、`3600` 秒、`256` 次钳制；`web_seed_stall_timeout_seconds` 为负数时关闭停滞切换，其余三个字段的负数忽略。

`nat_traversal` 默认由库内的 libtorrent 会话尝试 UPnP/NAT-PMP 端口映射，并在关闭会话时停止映射，不阻塞调用方；可通过 `set_options` 动态修改（`off`/`auto`/`upnp`/`natpmp`），`NODESTONE_NAT=off` 会强制关闭端口映射（优先于选项）。映射失败不会阻塞下载或种子；诊断快照中的 `nat_traversal`、`port_mapping_*` 与 `nat_hint` 用于展示当前与建议的手动端口转发状态。

## 操作信封与操作表

`op_json` 采用统一信封：

```json
{"op": "local_revision", "args": {}, "schema_version": 1}
```

未知信封字段、未知操作名或格式错误的参数返回 `InvalidArgument`（1）且 `phase` 为 `parse`。成功结果为 JSON 对象，下表按用途列出全部操作：

| 操作 | 参数 | 结果 |
| --- | --- | --- |
| `refresh_manifest` | `{}` | `{"revision": i64}`，强制刷新全部提供方，响应取消 |
| `list_torrents` | `{}` | `{"torrents": [TorrentListing]}`，按提供方配置顺序列出全部命名空间，同一哈希只出现一次 |
| `download_files` | `{"requests": [FileRequest], "version_metadata_ids"?: [string]}` | `{"results": [BatchItem], "files_verified": i32, "files_unverifiable": i32}` |
| `fetch_files` | `{"urls": [string], "version_metadata_ids"?: [string]}` | 同 `download_files` |
| `get_file` | `{"nsfid_or_url": string, "target_path"?: string}` | `{"local_path": string}`，只解析路径不下载内容，无进度事件 |
| `get_files` | `{"inputs": [string]}` | `{"results": [BatchItem], "files_verified": 0, "files_unverifiable": 0}`，无进度事件 |
| `get_torrent` | `{"torrenthash": string, "target_path"?: string}` | `{"delivery": Delivery}` |
| `get_torrent_for_url` | `{"orig_url": string}` | `{"delivery": Delivery}` |
| `seed_status` | `{}` | `{"seeds": [SeedStatus]}` |
| `seed_torrent` | `{"path": string, "save_path"?: string, "content_path"?: string}` | `{"torrenthash": string}` |
| `plan_seed` | `{"torrenthash": string}` | `{"plan": SeedPlan}` |
| `seed_downloaded` | `{"torrenthash": string}` | `{"torrenthash": string}` |
| `seed_version` | `{"version_json": string, "seed_dir"?: string, "assets_dir"?: string, "libraries_dir"?: string, "fetch_missing_metadata"?: bool}` | `{"version_id": string, "torrents_added": integer, "files_seeded": integer, "files_missing": integer, "files_unknown": integer, "torrent_hashes": [string], "missing": [string], "unknown": [string]}` |
| `service_seed` | `{"torrenthash": string, "run_for_ms"?: i32}` | `{"status": SeedStatus}` |
| `seed_state` | `{"torrenthash": string}` | `{"state": "checking"\|"downloading"\|"seeding"\|"finished"\|"stalled"\|"error"\|"unknown"}` |
| `pause_seed` / `resume_seed` / `stop_seed` | `{"torrenthash": string}` | `{}` |
| `set_upload_limits` | `{"rate_limit": i64, "daily_limit": i64}` | `{}`，两项均须大于等于 0 |
| `set_download_rate_limit` | `{"rate_limit": i64}` | `{}`，范围 `0..=2147483647`，0 表示不限；只影响 peer 与 web seed 流量 |
| `set_download_threads` | `{"threads": i32}` | `{}`，负数拒绝，0 视为默认值 64；只影响后续新建连接，不中止在途分块 |
| `set_peers_enabled` | `{"enabled": bool}` | `{}`，立即生效；关闭时断开已有 peer 连接 |
| `set_web_seeds_enabled` | `{"enabled": bool}` | `{}`，立即生效；关闭时断连并保留候选，重新开启后可复用 |
| `set_trackers_enabled` | `{"enabled": bool}` | `{}`，立即生效；关闭时停止后续 announce/scrape 与定时器，重新开启后恢复，不改 peer、web seed、DHT 或 LSD |
| `upload_policy` | `{}` | `{"upload_policy": UploadPolicy}` |
| `set_upload_policy` | `UploadPolicy` | `{}` |
| `network_cost` | `{}` | `{"network_cost": "unknown"\|"unmetered"\|"metered"}` |
| `set_network_cost` | `{"network_cost": string}` | `{}` |
| `add_provider` | `Provider` | `{}` |
| `provider_count` | `{}` | `{"count": integer}` |
| `provider_at` | `{"index": integer}` | `{"provider": Provider}` |
| `providers` | `{}` | `{"providers": [Provider]}`，按注册顺序返回 |
| `provider_revision` | `{"namespace": string}` | `{"revision": i64}` |
| `local_revision` | `{}` | `{"revision": i64}` |
| `uploaded_today` | `{}` | `{"bytes": i64}` |
| `remaining_daily_upload` | `{}` | `{"bytes": i64}` |
| `upload_limits` | `{}` | `{"upload_limits": {"rate_limit": i64, "daily_limit": i64}}` |
| `cache_size` | `{}` | `{"bytes": u64}` |
| `prune` | `{}` | `{}` |
| `diagnostics` | `{}` | `{"diagnostics": Diagnostics}` |
| `shutdown` | `{}` | `{}`，停止活动工作但不视为取消 |
| `options_json` | `{}` | `{"options": Options}` |
| `set_options` | `Options` 补丁 | `{}` |

补充说明：

- `download_files` 与 `fetch_files` 是带进度的批量操作，单项进度是 `scope: "file"` 帧，另有穿插的非终态 `scope: "batch"` 批次帧，最后以带 `"terminal": true` 的 `batch` 终态帧结束。单次调用的 `version_metadata_ids` 追加到客户端选项列表并去重，仅对本次调用生效。批量调用在核心产生批量结果时返回 0，即使个别条目失败；此时失败项以 `BatchItem` 失败对象表示。仅当整个操作失败时返回非零错误码。
- `fetch_files` 接受任意 HTTP(S) URL：URL 若映射到清单/NSCL 中声明了哈希的直链或种子文件（层级 1），默认按声明的哈希或种子元数据校验；若无法在清单中找到声明哈希的条目（层级 2），则直接下载并在存在同名目标时覆盖写入，不做哈希校验，成功项的 `torrenthash` 为 `null`、`orig_url` 为请求的 URL、`nsfid` 为 `url:` 标识。`download_files` 的输入若是合法 HTTP(S) URL 但解析不到清单条目，也按此层级 2 处理；非法非 URL 输入仍返回 `InvalidArgument`。层级 2 不写入直链清单状态，也不参与元数据哈希校验的 `files_verified`/`files_unverifiable` 计数；暂不支持断点续传。
- `get_file` 与 `get_files` 只解析本地路径，不下载文件负载；`get_torrent` 对种子交付只物化元数据并返回文件树，对直链交付则会下载并校验文件后返回 `local_path`。`get_files` 的单项失败放在 `BatchItem` 中，取消则以顶层 `Cancelled` 返回。
- `get_torrent` 的 `target_path` 只对直链文件有效，对种子被忽略；非 64 位十六进制哈希会被拒绝。`get_torrent_for_url` 通过清单将原始 URL 映射到交付对象，直链交付同样会下载并校验文件。
- `seed_torrent` 对新哈希要求提供 `save_path` 或 `content_path`，已在当前会话做种的哈希会直接返回而不再检查路径。`seed_version` 通过已发布 URL 与 NSFID 把已安装版本文件匹配到缓存种子，只选择大小匹配的普通文件，缺失文件保持不动；默认 `seed_dir` 为 `version_json` 所在目录，`assets_dir` 与 `libraries_dir` 默认位于其下的常规目录，`fetch_missing_metadata` 默认 `true`。该操作受做种准入控制，返回 `UploadDisabled`（43）时不检查也不上传，且不产生进度帧。
- `service_seed` 的 `run_for_ms` 默认为 1000，负数按 0 处理；它在指定时长内驱动做种，`scope` 为 `"seed"`，未知哈希返回 `TorrentUnavailable`，响应取消且返回前总会发送终态帧。

## 主要结果对象

| 对象 | 字段 |
| --- | --- |
| `FileRequest` | `nsfid_or_url`、可选 `target_path` |
| `BatchItem`（成功） | `ok: true`、`nsfid`、`local_path`、`orig_url`、`torrenthash` |
| `BatchItem`（失败） | `ok: false`、`input`、`nsfid_or_url`、`code`、`code_name`、`message`、`phase` |
| `TorrentListing` | `namespace`、`torrenthash`、`name`、`delivery_kind`、`torrent_url`、`magnet`、`total_size`；`namespace` 是发布该种子的提供方命名空间 |
| `Delivery` | `kind`（`"direct_file"` 或 `"torrent"`）、`meta`（`TorrentMeta`）与 `local_path` |
| `TorrentMeta` | `torrenthash`、`name`、`torrent_file`、`delivery_kind`、`file_count`、`real_file_count`、`total_size`、`from_cache`、`files` 数组 |
| `SeedStatus` | `torrenthash`、`name`、`state`、`progress`、`total_size`、`total_done`、`total_upload`、`total_download`、`upload_rate`、`download_rate`、`num_peers`、`num_seeds`、`num_complete` |
| `SeedPlan` | `torrenthash`、`name`、`content_path`、`files`（`SeedFilePlan` 数组）、`missing`、`size_mismatch` |
| `SeedFilePlan` | `file_index`、`rel_path`、`expected_path`、`size`、`actual_size`、`present` |
| `Diagnostics` | `sdk_version`、`ncp_version`、`libtorrent_version`、代理与 TLS 配置、`nat_traversal`、`port_mapping_mapped`、`port_mapping_transport`、`port_mapping_external_port`、`port_mapping_external_address`、`port_mapping_last_error`、`nat_hint`、选项摘要、目录、`revision`、清单元数据、`providers`、`torrents`、`direct_files`、`entries`、上传统计、`network_cost`、`shut_down` 等字段 |

直链交付的 `TorrentMeta` 是合成元数据，`delivery_kind` 为 `"raw_file"`，文件数为 1，`local_path` 指向已校验并保存的文件；种子交付的 `local_path` 为 `null`，`meta` 描述缓存的种子文件与文件树。批结果中的 `files_verified` 与 `files_unverifiable` 表示已与版本元数据比对和缺少可比对元数据的文件数，未执行元数据校验时均为 0。

## 进度与日志 JSON

进度回调收到如下 JSON 对象：

```json
{
  "files_done": 0,
  "files_total": 0,
  "bytes_done": 0,
  "bytes_total": 0,
  "rate": 0,
  "upload_rate": 0,
  "download_rate": 0,
  "num_peers": 0,
  "num_seeds": 0,
  "torrent_count": 0,
  "total_upload": 0,
  "total_download": 0,
  "scope": "batch",
  "item_index": null,
  "current_nsfid": null,
  "terminal": true
}
```

`scope` 取值为 `"file"`、`"batch"` 或 `"seed"`。最后一个帧始终带有 `"terminal": true`；如果核心在发送终态帧前失败或提前返回，ABI 会用最后一次观察到的计数合成终态帧，`item_index` 与 `current_nsfid` 为 `null`，未观察到进度时计数为零。非终态帧在能够从输入派生时填充 `current_nsfid`。

日志回调（单次 `log_cb` 与持久回调）收到 `{"level": u8, "level_name": "info"|"warn"|"error"|"debug", "message": string}`，其中 `0` 表示 `info`、`1` 表示 `warn`、`2` 表示 `error`。回调中的字符串只在本次回调执行期间有效。

## 取消语义

- `cancel` 传入 `NULL` 表示本次调用不取消；传入已取消的句柄会在核心执行前返回 `Cancelled`（33）。
- 取消标志可在其他线程设置，也可在进度回调中设置；长耗时操作在请求、轮询与批次边界检查取消标志。
- 批量文件操作被取消时，正在执行的调用以顶层 `Cancelled` 结束，并保证发送进度终态帧。

## 示例

```c
#include <nodestone/nodestone.h>
#include <stdio.h>

static void on_log(void *user, const char *log_json) {
    (void)user;
    fprintf(stderr, "log: %s\n", log_json ? log_json : "");
}

int main(void) {
    char *error = NULL;
    const char *config =
        "{\"cache_dir\":\"/tmp/ns/cache\","
        "\"download_dir\":\"/tmp/ns/downloads\","
        "\"providers\":[{\"namespace\":\"fixture\","
        "\"urls\":[\"http://127.0.0.1:1/manifest.json\"],"
        "\"keys\":[\"<base64 公钥>\"]}]}";
    nodestone_client *client = nodestone_client_open(config, &error);
    if (client == NULL) {
        fprintf(stderr, "open failed: %s\n", error ? error : "(null)");
        nodestone_string_free(error);
        return 1;
    }

    nodestone_client_set_log_callback(client, on_log, NULL);

    char *out = NULL;
    int32_t rc = nodestone_client_call(
        client, "{\"op\":\"local_revision\",\"args\":{}}",
        NULL, NULL, NULL, NULL, &out);
    printf("abi=%u rc=%d out=%s\n",
           (unsigned)nodestone_abi_version(), (int)rc, out ? out : "");
    nodestone_string_free(out);
    nodestone_client_close(client);
    return 0;
}
```
