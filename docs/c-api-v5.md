# C ABI v5 参考（`nodestone5`）

本文档描述 `0.5.0-pre.1` 预发布的 `nodestone5` C ABI。权威定义是头文件 [include/nodestone5/ns5.h](../include/nodestone5/ns5.h)，实现位于 `crates/nodestone-capi`；如果本文与头文件不一致，以头文件为准。该 ABI 与 0.4 的 `nodestone` ABI 不兼容，旧库和旧头文件不能混用。

## ABI 与版本

- 库名为 `nodestone5`，由 `crates/nodestone-capi` 同时生成动态库与静态库；头文件位置为 `include/nodestone5/ns5.h`。
- 当前 ABI generation 为 5：`NS5_ABI_VERSION` 为 `5u`；`ns5_abi_version()` 返回运行库的 generation，调用方应在加载后与 `NS5_ABI_VERSION` 比对。`NS5_MAX_JSON_BYTES` 为 `16777216u`（16 MiB）。
- 所有结构化数据都以 UTF-8 JSON 字符串跨边界传递，不暴露任何 Rust 结构体布局。句柄是不透明指针，边界上只出现标量返回码、回调与 NUL 结尾字符串。
- `ns5_version()` 返回 SDK 版本文本，`ns5_libtorrent_version()` 返回依赖的 libtorrent 版本文本；两者都是静态字符串，不得释放。

| 函数 | 说明 |
| --- | --- |
| `uint32_t ns5_abi_version(void)` | 返回 ABI generation（当前 5） |
| `const char *ns5_version(void)` | 返回静态 SDK 版本字符串 |
| `const char *ns5_libtorrent_version(void)` | 返回静态 libtorrent 版本字符串 |
| `void ns5_string_free(char *value)` | 释放库分配的返回字符串；`NULL` 为空操作 |
| `ns5_client *ns5_client_open(const char *config_json, char **error_json)` | 用配置 JSON 打开客户端；成功返回句柄且 `*error_json = NULL`，失败返回 `NULL` 并在非空 `error_json` 中返回由调用方持有的错误对象 |
| `void ns5_client_close(ns5_client *client)` | 释放客户端句柄；正在进行的调用会通过内部引用保持状态存活 |
| `int32_t ns5_client_call(ns5_client *client, const char *op_json, ns5_progress_callback progress_cb, ns5_log_callback log_cb, void *user, ns5_cancel *cancel, char **out_json)` | 执行一次 JSON 操作；返回 0 表示成功产出结果，非零为错误码并在非空 `out_json` 中写入错误对象 |
| `ns5_cancel *ns5_cancel_new(void)` | 创建未取消的取消句柄；分配失败返回 `NULL` |
| `void ns5_cancel_cancel(ns5_cancel *cancel)` | 请求取消；可在任意线程或进度回调中调用；`NULL` 为空操作 |
| `int32_t ns5_cancel_is_cancelled(ns5_cancel *cancel)` | 已请求取消返回 1；`NULL` 视为已取消并返回 1 |
| `void ns5_cancel_free(ns5_cancel *cancel)` | 释放取消句柄；`NULL` 为空操作 |

### 回调类型与所有权

```c
typedef void (*ns5_progress_callback)(void *user, const char *progress_json);
typedef void (*ns5_log_callback)(void *user, const char *log_json);
```

- `config_json` 与 `op_json` 只在调用期间借用，必须是 NUL 结尾的合法 UTF-8，且非空、不超过 16 MiB（不含结尾 NUL）；`NULL`、空串、非法 UTF-8 或超限输入返回 `InvalidArgument`（1）。`ns5_client_open` 的配置与 `ns5_client_call` 的操作结构、操作参数都会拒绝未知字段。
- 通过 `char **` 返回的字符串（`error_json` 与 `out_json`）是库分配的内存，必须且只能用 `ns5_string_free` 释放一次（`NULL` 为空操作），不得使用 `free()`。`ns5_client_call` 在 `out_json` 非 NULL 时无论成功失败都会写入一个 JSON 对象；`out_json` 为 NULL 时返回 `InvalidArgument`（1）。
- 句柄可在多个线程中并发使用，条件是一个线程不得在其他线程仍使用某个句柄时释放它。内部引用计数让正在进行的调用在 `ns5_client_close` 或 `ns5_cancel_free` 从另一线程被调用时仍保持状态存活，但调用方不得解引用已经释放的句柄。

## 通用 JSON 操作

操作信封（`op_json`）：

```json
{
  "op": "download_files",
  "args": { "requests": [] },
  "schema_version": 1
}
```

- `op` 必填，长度 1..128 字节；`args` 可省略或为 `null`（视为空对象 `{}`）；`schema_version` 可选，若出现必须为 `1`。
- 信封、配置、Provider、Options、上传限额与各操作参数对象都拒绝未知字段。未知操作名或畸形参数返回 `InvalidArgument`（1），阶段为 `"parse"`。
- 所有成功结果都是 JSON 对象。若核心正常产出了一批结果（即使其中若干项失败），`ns5_client_call` 返回 0，`out_json` 是结果对象；否则返回非零错误码，`out_json` 是错误对象，返回码与错误对象的 `code` 相同。
- 预取消的取消句柄会在核心操作运行前失败并返回 `Cancelled`（33）；`cancel` 为 NULL 表示本次调用不取消。

### 错误对象与错误码

错误对象（`error_json` 或失败时的 `out_json`）：

```json
{
  "code": 1,
  "code_name": "InvalidArgument",
  "message": "human-readable detail",
  "phase": "parse",
  "orig_url": null,
  "nsfid": null,
  "retryable": false
}
```

`phase` 取值为 `"parse"`、`"http"`、`"io"`、`"engine"`、`"verify"`、`"unknown"`；`orig_url` 与 `nsfid` 可为 `null`；`retryable` 表示错误是否可重试（例如 HTTP 状态 408/429/5xx 与超时）。

| 数值 | 名称 | 含义 |
| ---: | --- | --- |
| 0 | `Ok` | 成功，不表示错误 |
| 1 | `InvalidArgument` | 参数、配置、JSON 或选项无效 |
| 2 | `NotInitialised` | 客户端未初始化或句柄无效（如 `ns5_client_call` 收到 NULL 客户端） |
| 10 | `SourceUnreachable` | 清单源不可达 |
| 11 | `ManifestRejected` | 清单被拒绝 |
| 12 | `NoUsableSource` | 没有可用来源 |
| 13 | `RevisionRollback` | 修订号回滚 |
| 14 | `IntegrityFailure` | 完整性校验失败 |
| 20 | `NotFound` | 未找到文件或资源 |
| 30 | `TorrentUnavailable` | 种子不可用或未知 |
| 31 | `TorrentInvalid` | 种子文件无效 |
| 32 | `DownloadFailed` | 下载失败 |
| 33 | `Cancelled` | 操作已取消 |
| 40 | `StorageFailure` | 存储失败 |
| 41 | `SignatureFailure` | 签名校验失败 |
| 42 | `CaBundleMissing` | 缺少 CA 证书束 |
| 43 | `UploadDisabled` | 上传或做种被策略禁用 |
| 44 | `MetadataUnavailable` | 元数据不可用 |
| 45 | `DiskFull` | 磁盘空间不足 |
| 99 | `InternalError` | 内部错误（含 ABI 边界捕获的 panic） |

## 配置与选项 schema

```json
{
  "cache_dir": "/path/to/cache",
  "download_dir": "/path/to/downloads",
  "providers": [],
  "options": {}
}
```

| 配置字段 | 必填 | 说明 |
| --- | --- | --- |
| `cache_dir` | 是 | 非空路径，缓存数据库位于 `<cache_dir>/.nodestone/cache/nsci.db` |
| `download_dir` | 是 | 非空路径，默认下载目录 |
| `providers` | 否 | Provider 数组，默认 `[]`；当前 ABI 不强制至少一个 Provider |
| `options` | 否 | 选项对象，默认 `{}`，所有字段可选 |

Provider 对象：

```json
{
  "namespace": "minecraft",
  "urls": ["https://..."],
  "keys": ["<base64 public key>"],
  "allow_legacy_signatures": false
}
```

`namespace` 必填且去除空白后非空；`urls` 必填且非空；`keys` 必填且非空（base64 公钥）；`allow_legacy_signatures` 可选，默认 `false`。清单验签要求公钥、Provider 命名空间与修订号下限匹配，即使签名合法也不会接受其他命名空间的清单。

Options 对象（字段全部可选，零值或未设置表示核心默认）：

| 字段 | 类型 | 默认与说明 |
| --- | --- | --- |
| `enable_dht` | bool | 核心默认 `true` |
| `enable_lsd` | bool | 核心默认 `false` |
| `fail_fast` | bool | 默认 `true`；为 `true` 时批次遇到首个失败即中止并返回顶层错误，为 `false` 时继续处理并在 `results` 中保留每个失败项 |
| `listen_port_start`、`listen_port_end` | i32 | 创建时 `0` 归一化为 `6881` / `6891`；归一化后再校验范围，`options_json` 返回有效值 |
| `extra_trackers` | string 数组 | 额外 Tracker 列表 |
| `user_agent` | string | HTTP 用户代理 |
| `session_state_path` | string | 会话状态目录；未设置时为 `<cache_dir>/session` |
| `client_id` | string | 写入 diagnostics 的客户端标识 |
| `max_web_seed_connections` | i32 >= 0 | `0` 表示默认 32；负值被 ABI 以 `InvalidArgument`（parse）拒绝 |
| `source_filter` | `"both"` / `"mirror"` / `"origin"` | 默认 `"both"` |
| `stall_timeout_seconds` | i32 | `0` 表示默认 30；负值关闭；同时约束 HTTP 静默读取与做种停滞判定 |
| `max_parallel_torrents` | i32 | `0` 默认 8，负值不限；限制一次批处理中同时活跃的种子下载数，直接文件结果仍按输入顺序返回 |
| `upload_limits` | 对象 | `{"rate_limit": 0, "daily_limit": 0}`，均为 i64 >= 0，`0` 表示不限；负值被 ABI 以 `InvalidArgument`（parse）拒绝 |
| `upload_policy` | 对象 | 默认 `{"seed_on_metered": false, "upload_while_downloading": true, "detect_network_cost": true}`，见下文 |
| `proxy` | 对象 | 默认 `{"mode": "auto"}`；`url` 仅 `explicit` 模式允许，`no_proxy` 仅 `explicit` 模式允许 |
| `tls` | 对象 | `{"extra_root_certificates": [路径...]}`，追加 PEM 根证书 |

`proxy.mode` 取值：`"auto"` 使用代理环境变量与操作系统代理设置（Windows 注册表 / macOS）；`"disabled"` 不使用代理；`"explicit"` 只使用配置的 `url`（`http`、`https`、`socks5`、`socks5h`）及可选 `no_proxy`。显式模式缺少 `url`，或其他模式携带 `url`/`no_proxy` 都会失败。代理设置无效或额外根证书不可读、不是 PEM 时，`ns5_client_open` 返回 `InvalidArgument`。

`upload_policy` 的实际行为：网络计费状态为 `metered` 且 `seed_on_metered` 为 false 时，做种入口被拒绝并返回 `UploadDisabled`（43）；网络计费且 `upload_while_downloading` 为 false，或当日上传额度已用尽时，有效上传限速变为每秒 1 字节；否则使用 `rate_limit`。网络计费状态默认为 `unknown`；`detect_network_cost` 开启且启动器未声明网络类型时，核心会自动探测并按 30 秒节流更新状态，`set_network_cost` 可显式声明或交回自动判断。`set_options` 可在运行期以补丁方式修改除 `session_state_path`、监听端口与 `extra_trackers` 之外的选项；这些固定项传入不同值会返回 `InvalidArgument`。

## 回调生命周期与并发契约

- 进度回调只对带进度的操作触发：`download_files`、`fetch_files`（scope 为 `file`/`batch`）与 `service_seed`（scope 为 `seed`）。其他操作即使传入 `progress_cb` 也不会调用。
- 所有回调在调用 `ns5_client_call` 的线程上同步执行，并在该调用返回之前完成。库在调用返回后不保留 `progress_cb`、`log_cb` 或 `user` 指针，也绝不在返回后触发回调。
- 回调收到的字符串只在回调执行期间有效；需要保留的数据必须由调用方复制。回调中调用 `ns5_cancel_cancel` 或 `ns5_client_close` 是允许的；由于回调是同步的，回调长时间阻塞会阻塞正在执行的操作。
- 带进度的操作保证收到且仅收到一帧 `terminal: true` 作为最后一帧，错误、取消与提前校验失败路径也一样；终帧之后的事件会被 ABI 抑制。若核心在发出终帧前失败，ABI 会用最后一次观测到的计数合成终帧：scope 为该操作的 scope，`item_index` 为 `null`，`terminal` 为 `true`；如果从未观测到进度，计数全为 0。
- `log_cb` 接收调用期间核心同步发出的日志事件，与进度回调使用相同线程与 `user` 指针，调用返回后不再投递也不保留；`log_cb` 为 NULL 会抑制日志事件。日志 JSON 为 `{"level": u8, "level_name": "info"|"warn"|"error"|"debug", "message": string}`，其中级别 0 为 info、1 为 warn、2 为 error。
- 取消句柄与客户端句柄都可在多线程中并发使用，但不得在其他线程仍使用句柄时释放它。进行中的调用持有内部引用，因此另一线程调用 `ns5_client_close` 不会使正在运行的操作失效；调用方仍不得解引用已释放的句柄。
- `ns5_client_call` 的 Rust panic 会在 ABI 边界被捕获并转换为 `InternalError`（99）错误对象，不会穿过 C ABI。

## 进度与日志对象

```json
{
  "files_done": 0,
  "files_total": 0,
  "bytes_done": 0,
  "bytes_total": 0,
  "rate": 0.0,
  "upload_rate": 0.0,
  "download_rate": 0.0,
  "num_peers": 0,
  "num_seeds": 0,
  "torrent_count": 0,
  "total_upload": 0,
  "total_download": 0,
  "scope": "file",
  "item_index": null,
  "terminal": true
}
```

`scope` 为 `"file"`、`"batch"` 或 `"seed"`；`item_index` 对批量中的文件事件为整数，对 batch/seed 终帧为 `null`。以上为零值示例，字段含义与名称一致。

## 操作表

全部操作的结果均为 JSON 对象；下表列出参数与结果的主结构。取消列表示该操作是否会把取消句柄传入核心执行路径；所有操作都会在进入核心前检查预取消句柄。

| 操作 | 参数 | 结果 | 进度 | 说明 |
| --- | --- | --- | --- | --- |
| `refresh_manifest` | `{}` | `{"revision": i64}` | 无 | 刷新全部 Provider 清单，支持取消 |
| `list_torrents` | `{}` | `{"torrents": [TorrentListing]}` | 无 | 清单中广告的种子 |
| `download_files` | `{"requests": [FileRequest]}` | `{"results": [BatchItem], "files_verified": i32, "files_unverifiable": i32}` | file/batch | 按输入顺序返回结果；支持取消 |
| `fetch_files` | `{"urls": [string]}` | `{"results": [BatchItem], "files_verified": i32, "files_unverifiable": i32}` | file/batch | 等价于按 URL 批量下载；支持取消 |
| `get_file` | `{"nsfid_or_url": string}` | `{"local_path": string}` | 无 | 单文件便捷操作；失败为顶层错误；支持取消 |
| `get_files` | `{"inputs": [string]}` | `{"results": [BatchItem], "files_verified": 0, "files_unverifiable": 0}` | 无 | 仅解析本地路径；支持取消 |
| `get_torrent` | `{"torrenthash": string, "target_path": string?}` | `{"delivery": Delivery}` | 无 | `target_path` 仅用于直接文件投递；非 64 位十六进制哈希会拒绝 `target_path` |
| `get_torrent_for_url` | `{"orig_url": string}` | `{"delivery": Delivery}` | 无 | 按原始 URL 解析投递 |
| `seed_status` | `{}` | `{"seeds": [SeedStatus]}` | 无 | 当前已知种子状态 |
| `seed_torrent` | `{"path": string, "save_path": string?, "content_path": string?}` | `{"torrenthash": string}` | 无 | `path` 为种子文件路径或已缓存的 64 位十六进制哈希；新 hash 的 `save_path` 与 `content_path` 至少提供一个，`content_path` 优先；已在本会话做种的 hash 直接返回 info-hash，不检查目标路径 |
| `seed_version` | `{"version_json": string, "seed_dir": string?, "assets_dir": string?, "libraries_dir": string?, "fetch_missing_metadata": bool?}` | `{"version_id", "torrents_added", "files_seeded", "files_missing", "files_unknown", "torrent_hashes", "missing", "unknown"}` | 无 | 原地为已安装版本文件做种，不复制文件；默认 `seed_dir` 为 `version_json` 所在目录，`assets_dir`/`libraries_dir` 为 `seed_dir` 下的常规目录，`fetch_missing_metadata` 为 true；支持取消；计费网络被禁时返回 `UploadDisabled`（43） |
| `service_seed` | `{"torrenthash": string, "run_for_ms": i32?}` | `{"status": SeedStatus}` | seed | 返回状态快照；`run_for_ms` 默认 1000，负值按 0，最多推进该时长，遇到 `seeding`/`finished` 可提前返回；`error`/`stalled` 作为状态返回；未知哈希返回 `TorrentUnavailable`；支持取消；始终发出终帧 |
| `seed_state` | `{"torrenthash": string}` | `{"state": "checking"/"downloading"/"seeding"/"finished"/"stalled"/"error"/"unknown"}` | 无 | 状态查询 |
| `pause_seed` | `{"torrenthash": string}` | `{}` | 无 | 显式暂停 |
| `resume_seed` | `{"torrenthash": string}` | `{}` | 无 | 恢复；仍受做种准入检查约束 |
| `stop_seed` | `{"torrenthash": string}` | `{}` | 无 | 停止并移除该种子 |
| `set_upload_limits` | `{"rate_limit": i64, "daily_limit": i64}` | `{}` | 无 | 两者必须 >= 0；0 表示不限 |
| `upload_policy` | `{}` | `{"upload_policy": UploadPolicy}` | 无 | 读取上传策略 |
| `set_upload_policy` | `UploadPolicy` | `{}` | 无 | 三个字段均可选，未知字段拒绝；立即作用于活动引擎 |
| `network_cost` | `{}` | `{"network_cost": "unknown"/"unmetered"/"metered"}` | 无 | 读取网络计费状态 |
| `set_network_cost` | `{"network_cost": string}` | `{}` | 无 | 立即重新评估做种准入与上传策略 |
| `add_provider` | `Provider` | `{}` | 无 | 增加 Provider |
| `provider_count` | `{}` | `{"count": integer}` | 无 | 已配置 Provider 数 |
| `provider_at` | `{"index": integer >= 0}` | `{"provider": Provider}` | 无 | 按索引读取 Provider |
| `provider_revision` | `{"namespace": string}` | `{"revision": i64}` | 无 | 指定命名空间的修订号 |
| `local_revision` | `{}` | `{"revision": i64}` | 无 | 本地修订号 |
| `uploaded_today` | `{}` | `{"bytes": i64}` | 无 | 当日已上传字节数 |
| `cache_size` | `{}` | `{"bytes": u64}` | 无 | 缓存大小 |
| `set_options` | Options patch | `{}` | 无 | 按当前选项叠加补丁并立即应用到活动引擎；拒绝未知字段和启动后不可变的选项 |

`seed_version` 的结果字段类型：`version_id` 为字符串；`torrents_added`、`files_seeded`、`files_missing`、`files_unknown` 为整数；`torrent_hashes`、`missing`、`unknown` 为字符串数组。

批量结果中的 `files_verified` 是交付文件里经版本元数据确认的数量，`files_unverifiable` 是元数据无法判定（未覆盖该 URL 或未给出可比较的哈希）但照常接受的数量。未启用元数据校验时两者均为 0，`get_files` 不下载文件也始终为 0。

### 数据对象

```text
FileRequest:  {"nsfid_or_url": string, "target_path": string|null (可选)}
BatchItem 成功: {"ok": true, "nsfid": string, "local_path": string,
                 "orig_url": string|null, "torrenthash": string|null}
BatchItem 失败: {"ok": false, "input": string, "nsfid_or_url": string,
                 "code": i32, "code_name": string, "message": string,
                 "phase": string}
TorrentListing: {"torrenthash": string, "name": string, "delivery_kind": string,
                 "torrent_url": string|null, "magnet": string|null,
                 "total_size": i64}
SeedStatus:   {"torrenthash": string, "name": string, "state": string,
               "progress": number, "total_size": i64, "total_done": i64,
               "total_upload": i64, "total_download": i64,
               "upload_rate": number, "download_rate": number,
               "num_peers": i32, "num_seeds": i32, "num_complete": i32}
```

`BatchItem` 与请求输入一一对应且保持顺序；`results` 的长度等于输入数量。

Delivery 对象：

```text
{"kind": "direct_file" | "torrent",
 "meta": {"torrenthash": string, "name": string, "torrent_file": string,
          "delivery_kind": "raw_file"|"integrated"|"url"|"magnetic"|"unknown",
          "file_count": i32, "real_file_count": i32, "total_size": i64,
          "from_cache": bool,
          "files": [{"index": i32, "size": i64, "pad_file": bool,
                     "rel_path": string, "orig_url": string|null,
                     "nsfid": string|null}]},
 "local_path": string | null}
```

`kind` 为 `direct_file` 时 `local_path` 有值，`meta` 是合成的直接文件元数据（`delivery_kind` 为 `raw_file`、`file_count` 与 `real_file_count` 为 1、`torrent_file` 为空字符串）；`kind` 为 `torrent` 时 `local_path` 为 `null`，`meta` 描述已缓存的种子文件及其文件树。磁力链接投递已启用：只有磁力链接的种子会通过引擎添加磁力并拉取、校验元数据，再返回缓存后的种子文件信息。

## 限制与校验

- 输入 JSON 最大 16 MiB（`NS5_MAX_JSON_BYTES`）；操作名 1..128 字节；`schema_version` 只接受 `1`。
- 配置、Provider、Options、上传限额、操作信封与各操作参数都拒绝未知字段；`args` 可省略或为 `null`，视为 `{}`。
- 配置与操作路径字符串会原样传给核心；配置中的 `cache_dir`、`download_dir` 要求非空且不含 NUL。JSON 字符串可使用 `\u0000` 表示 NUL 字符。
- `max_web_seed_connections` 与 `upload_limits` 的负值在 ABI 解析层被拒绝为 `InvalidArgument`（parse）；其他选项组合由核心打开时校验。
- 批处理默认在首个失败处中止（`fail_fast: true`），关闭后逐项收集结果；`max_parallel_torrents` 限制种子并发，`client_id` 出现在 diagnostics，`detect_network_cost` 驱动平台网络成本探测，`set_options` 支持运行期调优（不可变字段除外）。
- 当前引擎与发布流水线覆盖 Linux x64、Windows x64 与 macOS arm64；其他目标架构未发布。

## Java 与 .NET 如何使用

Java 与 .NET 绑定都只通过本 JSON C ABI 访问客户端，不直接调用 Rust 或 libtorrent 接口：

- **Java**：`bindings/java` 已迁移到 `nodestone5`，在 Linux x64 与 Windows x64 CI 以及三平台 release 流水线中完成编译与 smoke 验证（Windows 本地同样验证）。JNI 桥接 `nodestone_jni.cpp` 包含 `nodestone5/ns5.h`，调用 `ns5_client_open`、`ns5_client_call`、`ns5_cancel_new`、`ns5_cancel_cancel`、`ns5_cancel_free`、`ns5_string_free` 与 `ns5_version`，并在 UTF-16 与 UTF-8 之间显式转换。`NodestoneClient` 按缓存目录持有一个客户端；每个操作都是 JSON 请求/响应信封；进度与日志回调在调用线程同步执行。`close()` 是幂等的：它会通过 `ns5_cancel_cancel` 取消在途操作，在最后一次在途调用返回后释放本地句柄，关闭后的调用抛出 `IllegalStateException`。`Options` 负责构造传给 `ns5_client_open` 的配置 JSON，`Json` 提供 JSON 编解码。
- **.NET**：`bindings/dotnet` 已迁移到 `ns5_*` JSON C ABI；Linux x64 与 Windows x64 CI 以及三平台 release 流水线均完成构建与 smoke，Windows 本地还在 .NET SDK 10.0.405 下验证 `Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 均以退出码 0 通过。迁移后的绑定遵循相同的所有权规则：只用 `ns5_string_free` 释放返回字符串，不释放静态版本字符串，回调只在调用期间有效且不保留指向回调数据的指针，并在 `ns5_client_call` 返回后不再访问回调字符串。

两侧绑定均已纳入 0.5 三平台验证；具体状态与剩余项见 [0.5 重写路线与状态](rewrite-0.5.md)。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
