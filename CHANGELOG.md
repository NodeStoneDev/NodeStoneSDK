# 变更记录

## 0.4.0

> **升级到 0.4.0 必须同步升级原生库（`NodestoneOptions` 结构体长度变化）。** 用 0.4.0 头文件编译的调用方不能配 0.3.0 的 `.dll`/`.so`，反过来也一样：旧库只写前 144 字节，额外校验与切换成本的设置会被静默忽略；新库读旧调用方那块 144 字节的结构体会越过内存边界。没有版本握手，只能重编。

### Added

- **额外校验（对照官方元数据）**：`ClientOptions::metadata_verification`（`Disabled` / `Mojang` / `Bmclapi` / `Auto`，默认 `Auto`）、`metadata_base_url`、`metadata_timeout_seconds`、`version_metadata_ids`；`downloadFiles()` 与 `fetchFiles()` 增加第四个参数，可在单次调用上追加版本 id。哈希不符的文件被删除并报 `IntegrityFailure`，官方元数据未描述的文件计为"无法校验"而不是失败；首次 SHA-1 校验通过后写入 `<download_dir>/.nsverify.json` 以免重复哈希。C ABI 对应 `NodestoneOptions` 的五个新字段。
- **`BatchResult::files_verified` / `files_unverifiable`**（C ABI：`NodestoneBatchResult` 两个新字段），用于区分"校验通过"与"没有元数据可核对"。
- **`Client::seedVersion()`**：给一份 `versions/<id>/<id>.json`，SDK 推出这个版本的全部文件、用 NSFID 在清单里找到种子、按磁盘现状原地做种——不复制、不硬链接、不额外占盘。配套 `SeedVersionOptions` / `SeedVersionResult`，C ABI 为 `nodestone_client_seed_version()` / `NodestoneSeedVersionResult` / `nodestone_seed_version_result_free()`。
- **Web 源切换成本**：`max_web_seed_connections` 之外新增四个旋钮 `web_seed_stall_timeout_seconds`（15）、`web_seed_stall_rate_bytes`（1）、`web_seed_dwell_seconds`（8）、`web_seed_stall_limit`（24）。一个源在窗口内没有交付到规定字节数就被降级、让位一段时间，累计降级到上限后不再连它。需要 libtorrent fork 的 `856f367c3`（配置期硬检查）。
- **运行时改设置**：`Client::setOptions()` / `Client::options()`，C ABI 的 `nodestone_client_set_options()` / `nodestone_client_options_json()`。HTTP 超时、各种上限、`user_agent`、DHT/LSD、web 种子连接数与切换成本、并发种子数、额外校验、上传配额都能在线改；端口与会话目录不能。
- **`NodestoneOptions` 的新约定**：数值字段 `0` = 未设置（`create()` 取默认值，`set_options()` 保持当前运行值），字符串 / 列表 `NULL` = 未设置，`nodestone_options_init()` 把默认值显式写满。于是“关闭值恰好是 0”的旋钮改用命名常量：`NODESTONE_ON` / `NODESTONE_OFF`（`enable_dht` / `enable_lsd` / `fail_fast`）、`NODESTONE_SOURCE_*`（`source_filter`，1–3）、`NODESTONE_VERIFY_*`（`metadata_verification`，1–4）。只有 `stall_timeout_seconds` / `max_parallel_torrents` / `web_seed_stall_timeout_seconds` 用负数表示关闭 / 不限。
- **`nodestone_default_compass_url()` / `nodestone_default_metadata_base_url()`**：把 SDK 内置的清单源与元数据主机以静态字符串暴露给绑定层，省掉每种语言各抄一份字面量。
- **`include/nodestone/defaults.h`**：把官方主机名收成一组 `inline constexpr` 常量，`Provider::minecraft()` 与元数据主机选择都从这里取值。
- `NodestoneOptions::web_seed_stall_*` / `metadata_*` / `version_metadata_ids` 等字段（追加在末尾，见下方 ABI 一节）。
- 文档：新增 `docs/client-guide.md`（C++ 头文件参考），`docs/c-api.md` 增「运行时配置」「额外校验」「按版本做种」三节并重写「结构体尺寸与 ABI」，`docs/launcher-integration.md` 增第 10–12 节与三条自检项，`docs/building.md` / `docs/libtorrent-patch.md` 补切换成本的配置探测与 fork 实现。
- **跨平台原生包与 Rust 绑定**：`native-release.yml` 在 tag 上并行构建 Windows x64/arm64、Linux x64/arm64 与 macOS universal2（x86_64+arm64，最低 macOS 11.0，仅 ad-hoc 签名、未公证）五个原生包（7 个 matrix 任务），五平台共用一份中文发布说明；`platform-tests.yml` 提供 macOS arm64/x86_64、Linux arm64、Windows arm64 的手动发版形状构建与 `ctest`。Rust 绑定（`nodestone-sys` + `nodestone-core`，对齐 0.4.0 ABI）迁入 `bindings/rust/`，由 SDK CI 在 Windows/Linux x64 上运行 fmt/clippy/test。

### Changed

- **macOS 信任锚路径**：macOS 原生包的静态 OpenSSL 改用 `--openssldir=/etc/ssl`，使 `HttpClient` 与 libtorrent 的 HTTPS web 种子从系统 `/etc/ssl/cert.pem` 装载信任锚；此前编译期默认路径落在临时构建目录，macOS 上所有 HTTPS 请求都会以 `certificate verify failed` 失败。
- **HTTP 瞬时失败重试与低速判定**：连接/传输瞬时失败及 429/502/503/504 最多重试 2 次（遵循 `Retry-After`，最多等 10 秒）；响应体大于 5 MiB 时，低速中止按 60 秒窗口的 `max(64 KiB, 16 KiB/s × 窗口)` 字节进展判定，不超过 5 MiB 的响应豁免。重试仍受总超时预算约束，每次重试前重置连接超时。
- **磁盘空间预检与 `DiskFull`**：下载前按 `需求 + 10% + 512 MiB` 预检目标盘可用空间（空间查询失败不拦截），写入路径遇到 ENOSPC 映射为新增错误码 `DiskFull`（45，C ABI `NS_ERROR_DISK_FULL`）；Java 与 .NET 同步新增 `DISK_FULL` / `DiskFull`。
- **停滞自动重连**：种子停滞窗口首次触发时调用 `force_reannounce(0)` 一次并重置窗口，第二次停滞才按 `DownloadFailed` 失败；`cache_flushed_alert` 保留底层错误码，磁盘已满也会归为 `DiskFull`。
- **会话连接上限与监听端口**：libtorrent 的 `connections_limit` 从固定 200 改为按并发种子数与每种子 Web 连接数动态计算（`clamp(512, 4096, max_parallel × max_web_seed + 128)`，默认 512）；`listen_port_end` 小于 `listen_port_start` 时按单端口处理，不再直接拒绝。
- **批次进度与绑定补齐**：下载进度改为单调递增并在返回前补发终态帧；Java 的 `close()` 会取消在飞操作，`seedTorrent(torrent, savePath)` 第二参数语义与 C++/.NET 对齐，`Progress` / `Options` 补齐聚合字段与 `toBuilder()` 字段；.NET `NodestoneOptions` 补齐 `StallTimeoutSeconds` / `MaxParallelTorrents`。`MetadataUnavailable` 的错误码文档修正为 44。
- **做种 fastresume**：正常关闭（`shutdown()` 与析构）时，把会话内每个种子的 libtorrent resume 完成状态与参与文件的大小/mtime 指纹分别写到 `<session_state_path>/fastresume/<hash>.resume` / `.fingerprint.json`；再次 `seedTorrent()` / `seedVersion()` 时全部指纹匹配就跳过全量哈希校验，任一文件缺失、大小/mtime 变化或缓存损坏都会丢弃两份缓存并重新校验。恢复只合并完成位图与 Merkle 状态，路径、文件名映射、优先级与 tracker 以本次调用为准；`stopSeed()` 删除对应缓存。
- **落盘一致性**：直链下载继续使用 `<target>.part` 临时文件，并在 rename 前执行 `fsync` / `FlushFileBuffers`；清单、元数据与校验缓存的原子写同样先同步临时文件；种子文件在 libtorrent 报告磁盘缓存已刷新后、向调用方报告成功前逐个同步。POSIX 下 rename 后还会尽力 `fsync` 父目录。不新增公开配置项。
- **`seedVersion()` 的存在性判定**：只有普通文件且大小与版本文档/资源索引登记的一致才算已安装；同名目录、设备或截断/大小不符的文件计入 `files_missing`，不再伪装成已做种。
- **上传配额改为结构化**：`ClientOptions::upload_limits`（`{rate_limit, daily_limit}`）成为唯一入口，`upload_rate_limit` 降级为兼容别名（`upload_limits.rate_limit` 优先）。计量按 UTC 日归零、跨重启保留（`<session_state_path>/upload-usage.txt`），额度用尽时上传速率降到 1 B/s——种子不暂停、不断连，只是不再出载荷。
- **多 Provider 的解析顺序即优先级**：`Provider` 没有单独的优先级字段，`create()` 的传入顺序 / `addProvider()` 的追加顺序就是解析顺序。
- **`seedVersion()` 的错误契约**：清单发布不了这个版本的任何文件（`torrents_added == 0 && files_seeded == 0`）现在抛 `Error(MetadataUnavailable)`（错误码 44），不再返回一份全 0 的结果——"清单覆盖不到这个版本"和"这份安装已经没有可做种的文件"是两件事，启动器必须能分开处理。`version_json` 为空 / 不存在 / 版本文档读不出来仍然是 `InvalidArgument`；这个接口**不抛** `ParseError`。`CaBundleMissing`（42）仍然只是保留值。
- **`seedVersion()` 的路径解析**：交给引擎的每个文件目标都是**相对 `save_path`** 的路径（`save_path` 由 `seed_dir` / `assets_dir` / `libraries_dir` 的公共前缀算出），引擎按 `save_path` 拼接，不再与进程的当前工作目录（CWD）相关——从哪个目录启动都得到同一个结果。
- **不可移植或大小写冲突的相对路径**：torrent 解析时把每个文件的 `rel_path` 按段校验（拒绝空段、控制字符、`\/:*?"<>|`、尾随点/空格、Windows 设备名等），并按 ASCII 小写检测大小写折叠冲突；发现问题时抛出 `ErrorCode::TorrentInvalid`（错误码 31），消息中给出具体路径或冲突的两条路径。
- **已加入会话的 torrent 重设优先级时统一解析基准**：`prioritize()` 现在与 `add()` 一样把相对目标路径解析到该批次的 `save_path`（即 `download_dir`），不再落到进程当前工作目录；显式传入相对 `FileRequest::target_path` 的续批下载会写到调用方预期的位置。
- **Windows 系统代理回退**：未设置代理环境变量时，`HttpClient` 与 web 种子引擎回退到当前用户的静态系统代理（`ProxyEnable` / `ProxyServer` / `ProxyOverride`）；`NODESTONE_SYSTEM_PROXY=off` 可关闭回退。`AutoConfigURL`（PAC）不评估，检测到即明确报错；`socks=` 与 `https://` 代理明确报错；Linux/macOS 仍只读环境变量。环境变量代理优先，且 `no_proxy` 对系统代理同样生效。诊断中的 `proxy:` / `web seed proxy:` 会显示生效来源。
- **命名常量的编号口径**：`NODESTONE_SOURCE_*`（1–3）与 `NODESTONE_VERIFY_*`（1–4）在 C 层从 1 起，对应的 C++ 枚举从 0 起（进 C++ 时减 1）；Java 绑定的 `Options.VERIFY_*` 是 0..3、过 C ABI 时 +1，.NET 的 `NodestoneOptions.Verify*` 直接就是 1..4；`nodestone_client_options_json()` 读回的 `source_filter` / `metadata_verification` 与入参同一套编号（1..3 / 1..4），JSON 可以原样改完再写回。
- `CMakeLists.txt` 版本 0.3.0 → 0.4.0；`NODESTONE_LIBTORRENT_IS_PATCHED` 现在同时要求 `NS_METADATA`、`NS_SOURCE_FILTER`、`NS_WEB_SEED_STALL` 三步探测，缺任何一步都是硬失败。
- Java / .NET 绑定跟进：`Options` 增加 `metadataVerification` 与 `versionMetadataIds`，`BatchResult` 增加两个校验计数，新增 `SeedVersionResult` 与 `seedVersion()`，`SourceFilter` / `SourceFilterMode` 改用命名值（底层 1–3），`NodestoneOptions` 的开关类字段改用同样的命名常量。

### Removed

- `ClientOptions::upload_rate_limit` 的独立语义（仍可作为别名使用，但不再是文档化的入口）。
- `SeedVersionOptions::natives_dir` 与 `SeedVersionOptions::include_logging`（0.4.0 开发期字段，从未进过任何发布）：原生库不需要单独目录——版本文档给它们的 URL 就是 Maven 布局，落在 `libraries_dir` 下，同一个 jar 既用于加载也用于做种；诊断输出统一走日志回调，不在选项里单开开关。`SeedVersionOptions` 最终只有 `version_json` / `seed_dir` / `assets_dir` / `libraries_dir` / `fetch_missing_metadata` 五个字段。
- 文档里对 `ca-bundle.crt` 的残留说明（`CaBundleMissing` 枚举值保留，SDK 早已不再产生它）。

### ABI

| 结构体 | 0.3.0 | 0.4.0 | 追加的成员 |
| --- | --- | --- | --- |
| `NodestoneOptions` | 144 | 200 | `metadata_verification`、`metadata_base_url`、`metadata_timeout_seconds`、`version_metadata_ids`、`version_metadata_id_count`、`web_seed_stall_timeout_seconds`、`web_seed_stall_rate_bytes`、`web_seed_dwell_seconds`、`web_seed_stall_limit` |
| `NodestoneBatchResult` | 40 | 48 | `files_verified`、`files_unverifiable` |
| `NodestoneSeedVersionResult` | — | 88（新增） | 见 `docs/c-api.md` |

x64 上新字段从偏移 144 开始；0.3.0 那批偏移（`client_id` 104、`stall_timeout_seconds` 112、`max_parallel_torrents` 116、`upload_rate_limit` 120、`upload_limits` 128）一个都没动。
