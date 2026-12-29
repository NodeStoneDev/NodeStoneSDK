# 启动器接入指南

本文面向启动器与桌面客户端维护者，按一次完整会话的顺序说明如何准备目录、配置提供方、刷新清单、解析 URL 与 NSFID、选择下载接口、处理进度与取消、清理缓存、准备做种并关闭客户端。字段级定义以 [c-api-v0.md](c-api-v0.md) 为准，C 侧接入约定见 [client-guide.md](client-guide.md)，做种细节见 [seeding.md](seeding.md)，内部结构见 [architecture.md](architecture.md)。

## 1. 启动顺序

启动器在打开客户端前应确定两个可写目录：`cache_dir` 存放校验数据库、种子缓存与会话恢复数据，`download_dir` 是未指定目标路径时的默认落盘目录。两个目录应位于本地可写位置，不要指向只读安装目录或随后会被整体删除的临时目录。配置至少包含一个 Provider，每个 Provider 需要唯一的 `namespace`、一个或多个 `urls`，以及至少一个 Base64 minisign 公钥；可选的 `options` 用于调整并发、超时、代理、TLS 与上传策略，字段与默认值见参考文档。

```json
{
  "cache_dir": "C:/Nodestone/cache",
  "download_dir": "C:/Nodestone/downloads",
  "providers": [
    {
      "namespace": "minecraft",
      "urls": ["https://compass.nodest.one"],
      "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]
    }
  ],
  "options": {
    "max_parallel_torrents": 8,
    "upload_policy": {
      "seed_on_metered": false,
      "upload_while_downloading": false,
      "detect_network_cost": true
    }
  }
}
```

上面的示例采用第 10 节的配置 1，必须显式写入 `"upload_while_downloading": false`。SDK 为兼容既有接入仍将该字段的出厂默认保留为 `true`，启动器不能靠省略字段来表达默认不上传。

加载动态库后先核对 `nodestone_abi_version()` 与 `NODESTONE_ABI_VERSION`，再调用 `nodestone_client_open()`。打开过程会加载本地已有的缓存清单与状态数据库，但不要求网络立即可达；若配置非法、目录不可用或额外根证书无法读取，打开失败并通过 `error_json` 返回错误对象。打开后可用 `provider_count`、`providers` 与 `options_json` 核对生效配置。

## 2. 刷新并读取清单

启动时先调用 `local_revision` 读取本地修订号，没有可用清单时结果为 `-1`。需要确认最新内容时调用 `refresh_manifest`，它会强制刷新所有提供方并返回新修订号；该操作可能访问网络，应放在后台线程执行，并绑定取消句柄与超时选项。日常查询不必每次强制刷新：清单在缓存有效期内直接复用，过期或缺失时才重新拉取。`list_torrents` 返回清单中的种子列表，适合展示内容目录；`provider_revision` 可读取单个提供方的修订号。

```json
{"op": "local_revision", "args": {}}
```

```json
{"op": "refresh_manifest", "args": {}}
```

刷新失败时返回非零错误码，例如 `SourceUnreachable`（10）、`ManifestRejected`（11）或 `Cancelled`（33），错误对象中的 `local_revision` 会带去当前可用的本地修订号。旧缓存仍可继续服务离线查询，因此启动器可以把刷新失败提示为非阻塞警告，而不是阻止本地启动。

## 3. URL 与 NSFID 解析

输入既可以是原始 HTTP(S) URL，也可以是 NSFID。NSFID 形如 `url:` 加规范化 URL 的 Base64 文本；`nodestone_nsfid_for_url()` 可在客户端之外计算它，结果写入调用方提供的 `out_nsfid`，失败时通过 `error_json` 返回原因。规范化会忽略首尾空白、将协议与主机名转为小写并去掉默认端口，同时拒绝危险路径段与不可打印字符。清单匹配与下载缓存都以 NSFID 为主键，因此同一文件的不同 URL 写法应归一到同一 NSFID。

`get_torrent_for_url` 通过清单把原始 URL 映射为交付对象，返回的 `delivery.kind` 区分 `direct_file` 与 `torrent`。直链交付带合成元数据 `raw_file`，调用会实际取得并校验该文件后给出 `local_path`；种子交付的 `local_path` 为 `null`，`meta` 包含种子哈希、文件树与 `torrent_file` 等字段。启动器可在需要展示文件树或判断交付类型时调用它，但要注意直链交付不是只读查询。

```json
{"op": "get_torrent_for_url", "args": {"orig_url": "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"}}
```

## 4. 选择正确的调用

| 目标 | 操作 | 行为 |
| --- | --- | --- |
| 只计算本地应落盘路径 | `get_file`、`get_files` | 解析本地路径，不下载字节，无进度事件 |
| 查询交付对象与文件树 | `get_torrent`、`get_torrent_for_url` | 种子只解析元数据；直链会下载并校验文件 |
| 下载一批 URL 或 NSFID | `download_files` | 逐项下载到 `target_path` 或默认目录，带进度与取消 |
| 下载一组原始直链 | `fetch_files` | 以 URL 列表发起并返回批量结果；清单声明哈希的 URL 会校验，任意 URL 无哈希校验下载 |
| 交给引擎做种 | `seed_torrent`、`seed_version` | 见 [seeding.md](seeding.md) |

直链请求会被完整校验大小与摘要后落盘；种子请求由引擎加入会话并优先使用 `<cache_dir>/.nodestone/torrents/` 中缓存的 `.torrent`，缺少时再按清单地址获取或使用磁力链接。`get_file` 即使带 `target_path` 也只解析路径；`get_torrent` 的 `target_path` 仅对直链文件有效，种子交付会忽略它，而直链交付会下载并校验该文件。`fetch_files` 对清单中无法匹配的任意 URL 直接请求且不做哈希校验，这是明确的接口边界；需要完整性保证时，调用方必须自行校验或只接受可信来源。需要下载一批文件时使用批量接口：

```json
{
  "op": "download_files",
  "args": {
    "requests": [
      {"nsfid_or_url": "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
       "target_path": "C:/Nodestone/downloads/version_manifest_v2.json"}
    ],
    "version_metadata_ids": ["1.20.1"]
  }
}
```

成功结果包含 `results`、`files_verified` 与 `files_unverifiable`。每个 `BatchItem` 要么是 `ok: true` 并带 `nsfid`、`local_path`、`orig_url`、`torrenthash`，要么是 `ok: false` 并带 `input`、`code`、`code_name`、`message`、`phase`。只要核心产生了批量结果，函数就返回 `0`，即使存在失败项；启动器必须逐项检查 `ok` 字段，不能只看顶层返回值。只有整个操作失败（如参数非法、清单不可用或取消）才返回非零错误码。可选的 `version_metadata_ids` 只对本次调用生效，用于把已下载文件与版本元数据比对并更新 `files_verified` 计数。

## 5. 进度、取消与日志

`download_files` 与 `fetch_files` 会先以 `scope: "file"` 上报单项进度，再以 `scope: "batch"` 上报批次进度；最后一帧固定带 `"terminal": true`，其 `item_index` 与 `current_nsfid` 为 `null`。即使核心提前失败，ABI 也会用最后观察到的计数合成终态帧，因此调用方可以依赖“每个带进度的调用恰好收到一个终态帧”来收尾进度条。

取消通过 `nodestone_cancel_new()` 创建的句柄完成，可在任意线程或进度回调中设置，`NULL` 表示不取消。批量取消时当前调用以顶层 `Cancelled`（33）返回，已完成的条目已经写盘但不会回滚。若启动器需要“关闭窗口立即停止”的体验，应把取消句柄与工作线程一一对应，先设置取消并等待调用返回，再释放句柄与客户端。日志可接到本地日志文件：用 `nodestone_client_set_log_callback()` 注册的持久回调会收到跨调用以及引擎、后台线程产生的日志，可能在任意线程触发，`user` 需保持有效到替换、清除或关闭；进度与单次 `log_cb` 仍在调用线程同步触发。回调中不要执行长时间阻塞工作，持久回调可以重入注册、取消或关闭，但应避免递归操作同一客户端。

## 6. 缓存、存储与清理

SDK 自己的缓存状态都位于 `<cache_dir>/.nodestone/`：`.torrent` 在 `torrents/`，校验数据库 `nsci.db` 在 `cache/`，版本元数据在 `metadata/`，会话恢复数据与指纹在 `session/`（可用 `session_state_path` 覆盖）。`cache_size` 只统计该 `.nodestone/` 目录；`prune` 只删除不再属于当前已发布状态的 `.torrent` 缓存文件，不清理校验数据库、版本元数据或 `download_dir` 中已交付的文件，也不会删除仍被当前状态引用的 `.torrent` 文件。删除整个缓存目录应只在客户端关闭后手工进行；运行期间清空会破坏状态数据库。

路径参数使用规范化绝对路径，避免 `..` 与符号链接歧义。显式传入的 `target_path` 按原样使用（相对路径拼到 `download_dir`），SDK 不会把它限制在下载目录内；路径合法性与目录穿越防护是启动器调用方的责任。向无权限目录写入、磁盘空间不足或目标被占用时，批量项会以 `StorageFailure`（40）或 `DiskFull`（45）失败。网络错误通常标记为可重试；可在 UI 中按错误码与 `retryable` 决定是否允许重试。代理与 TLS 选项在打开或 `set_options` 时校验，额外根证书必须可读且为 PEM。

## 7. 做种准备

下载完成后，若希望把刚取得的直链或种子内容纳入做种，可调用 `seed_downloaded` 或使用 `seed_version` 为本地已安装的版本目录建立种子映射；做种会受准入策略限制，在计费网络且策略禁止时会返回 `UploadDisabled`（43）。启动器不需要常驻做种会话：引擎会话按需创建，用 `service_seed` 在限定时间内驱动并回报状态，再按用户设置暂停、恢复或停止。具体参数、默认值与上传限速见 [seeding.md](seeding.md)。

## 8. 关闭

退出时先停止派发新调用并取消或等待后台工作线程，再调用 `nodestone_client_close()`。关闭是幂等的，另一个线程仍在使用句柄时进行中的调用由引用计数保持安全，但调用方不应再解引用该指针；关闭会清除持久日志回调并等待其他线程上在飞的回调返回，返回后不再触发该客户端的日志回调。`shutdown` 操作会停止活动工作但不等同于取消，可用于关闭前的快速收尾；之后仍需关闭句柄。释放所有 `nodestone_string_free()` 返回的字符串，并确认没有遗留的取消句柄或回调上下文。

## 9. 推荐调用时序与最小示例

1. 校验 ABI，准备目录与 Provider，打开客户端并核对选项。
2. 读取 `local_revision`；需要在线内容时在后台线程刷新清单。
3. 对用户选中的条目调用 `get_file` 或 `get_torrent_for_url` 解析路径或交付类型。
4. 需要下载时调用 `download_files` 或 `fetch_files`，逐项检查 `BatchItem`。
5. 按需启动做种；清理缓存时调用 `prune` 或读取 `cache_size`。
6. 停止后台调用，关闭客户端。

下面的 C 片段展示如何把取消句柄与进度回调接到一次调用上；调用返回后仍需逐项检查 `out` 中的批量结果，完整可编译示例见 [client-guide.md](client-guide.md) 与 [smoke.c](<../c/tests/smoke.c>)。

```c
#include <nodestone/nodestone.h>
#include <stdio.h>
#include <string.h>

static void on_progress(void *user, const char *progress_json) {
    (void)user;
    if (strstr(progress_json, "\"terminal\":true") != NULL)
        fputs("last progress frame\n", stdout);
}

static int32_t run_download(nodestone_client *client, const char *op_json, char **out) {
    nodestone_cancel *cancel = nodestone_cancel_new();
    int32_t rc = nodestone_client_call(client, op_json, on_progress, NULL, NULL, cancel, out);
    nodestone_cancel_free(cancel);
    return rc;
}
```

若用户点击取消，界面线程应对同一个取消句柄调用 `nodestone_cancel_cancel()`；调用返回后再释放句柄。若不需要进度与取消，可向 `nodestone_client_call()` 传入 `NULL`。

## 10. 两种推荐配置与责任边界

NodeStone 基于 BitTorrent，上传能帮助其他用户更快下载，但下载与上传是两件事。NodeStone 团队无法约束第三方启动器的实际行为，下面只给出推荐配方，不是 SDK 强制模式：所有启动器默认使用配置 1；只有启动器在开启上传前向用户如实说明并取得明确同意，才使用配置 2。SDK 为兼容既有接入仍将 `upload_while_downloading` 的出厂默认保留为 `true`，启动器必须按所选配方显式传值。

### 配置 1：从 P2P 下载，但不上传文件分片（推荐默认）

启用 peer、web seed、tracker、DHT、LSD 与自动端口映射，从其他 peer 获取数据，但不向其他节点提供文件分片。打开客户端时在 `options` 中一并传入：

```json
{
  "enable_peers": true,
  "enable_web_seeds": true,
  "enable_trackers": true,
  "enable_dht": true,
  "enable_lsd": true,
  "nat_traversal": "auto",
  "upload_policy": {
    "seed_on_metered": false,
    "upload_while_downloading": false,
    "detect_network_cost": true
  }
}
```

启动器在整个产品流程中不得调用任何 `seed_*` 接口（包括 `seed_torrent`、`seed_downloaded`、`seed_version` 与 `resume_seed`），下载完成后只保留正常文件，不把已下载内容加入做种。`upload_while_downloading=false` 时，只要该客户端存在活动 torrent 下载，SDK 就对任意网络类型（`unmetered`、`metered` 或 `unknown`）硬阻断种子分片负载上传，不依赖网络计费探测，也不改变上传限速或下载速率。下载结束、失败或取消后临时阻断解除，但由于没有调用 `seed_*`，SDK 不会在后台继续做种。

`upload_while_downloading=false` 不是全局上传总开关：它不会让显式 `seed_*` 返回 `UploadDisabled`，也不会阻止显式做种。配置 1 的“不上传”要求启动器同时不调用 `seed_*`。硬阻断只停止分片负载，握手、请求、控制消息与元数据扩展仍需通行，否则下载会停住；这些少量非分片字节仍可能计入 libtorrent 上传统计，因此“不上传”不等于链路严格零字节发送。`upload_limits` 不能替代此开关，配置 1 无需设置上传限额。

### 配置 2：用户明确同意后开启上传

只有启动器向用户展示清晰、可拒绝的选择并取得明确同意后，才设置 `"upload_while_downloading": true`、调用 `seed_*`，或在下载完成后继续做种。配置 2 同样启用 peer、web seed、tracker、DHT、LSD 与自动端口映射，并允许在下载期间上传已下载的文件分片；下载完成后的继续做种仍由启动器在用户同意的范围内显式调用 `seed_torrent`、`seed_downloaded` 或 `seed_version`。

开启前建议向用户说明以下内容；启动器可按自己的界面调整措辞，但不应删去风险与“无法保证”的部分：

> NodeStone 基于 BitTorrent，上传可以帮助其他用户更快下载。默认不会上传文件分片；只有你明确开启后，客户端才会向其他节点提供当前下载任务的文件分片，不会读取或上传你的其他本地文件。
>
> 上传存在潜在的许可协议（EULA）风险。配置 2 将上传限速为 1 MiB/s、每日最多 800 MiB，已尽量把实际影响降到很低，国内社区关于 P2P 上传的争议也主要集中在潜在的 EULA 风险，但无法保证风险为零。Minecraft 社区的 BMCLAPI 等镜像服务已运行多年，通常不认为这类文件共享会遭到 Mojang 管理，但这不构成任何保证。你可以随时关闭上传，关闭后下载速度不受影响。

```json
{
  "enable_peers": true,
  "enable_web_seeds": true,
  "enable_trackers": true,
  "enable_dht": true,
  "enable_lsd": true,
  "nat_traversal": "auto",
  "upload_policy": {
    "seed_on_metered": false,
    "upload_while_downloading": true,
    "detect_network_cost": true
  },
  "upload_limits": {
    "rate_limit": 1048576,
    "daily_limit": 838860800
  }
}
```

这里的 1 MiB/s 与 800 MiB/日是配置 2 的推荐限额，不会改变 SDK 出厂默认（上传不限速、无每日额度）；`upload_limits` 中某项为 0 表示该项不限，不能当作关闭上传的开关。1 MiB/s 上限来自 `rate_limit`，计费网络策略不会额外限速，也不会降低下载速度。每日额度按 UTC 自然日累计 libtorrent 各 torrent 的上传字节，跨会话持久化；达到额度后引擎硬阻断种子分片负载上传，直到 UTC 日切或调高、取消额度。硬阻断仍允许握手、请求、控制消息与元数据扩展，下载可继续，这些少量非分片字节仍可能计入上传统计。额度在轮询采样点结算，达到额度前最后一个采样间隔可能少量超出，不能当作严格的实时上限。计费网络默认仍拒绝手动做种；保留 `detect_network_cost=true` 与 `seed_on_metered=false` 是配置 2 的安全边界。

调用方还需明确两项不属于 SDK 缺陷的责任：任意 URL 的 `fetch_files` 下载不带哈希校验，需要完整性时由启动器校验；显式 `target_path` 原样使用，路径规范化与穿越防护由启动器负责。是否遵守配置 1 的默认、是否在启用配置 2 前向用户如实披露并取得同意、下载完成后何时调用做种接口以及界面如何表述，均由启动器自行负责。
