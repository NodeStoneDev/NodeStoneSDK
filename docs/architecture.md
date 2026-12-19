# 0.5 Rust 核心架构

本文描述 `0.5.0-pre.1` 预发布的客户端架构。0.4 的 C++ 核心实现已冻结并保留在仓库中，仅作历史参考，0.5 的构建与测试不再使用它。设计目标与阶段划分见 [0.5 重写路线与状态](rewrite-0.5.md)。

## 分层与边界

```text
启动器 / 绑定（C、Java/JNI、.NET）
        │ JSON 操作 + C ABI（nodestone5，generation 5）
        ▼
crates/nodestone-capi        JSON 编解码、操作分发、进度终帧兜底、panic 捕获
        │ Rust API（阻塞调用，调用线程内同步回调）
        ▼
crates/nodestone-core        协议、清单/签名、HTTP、SQLite 存储、注册表、客户端门面
        │ 私有 ns5e C ABI（无回调、同步、轮询状态）
        ▼
crates/nodestone-engine ── native/engine（C++ libtorrent 会话 shim）
```

- `crates/nodestone-capi` 只负责 JSON 层：解析配置与操作信封、校验字段、把操作转交给核心、把结果或错误序列化为 JSON，并在 ABI 层保证进度终帧。它不实现清单、下载或做种策略。
- `crates/nodestone-core` 包含全部产品逻辑，公开 API 是阻塞式的：调用在调用方线程执行，进度与日志回调也在该线程同步触发。
- `crates/nodestone-engine` 是唯一链接 libtorrent 的 crate，通过私有的 `ns5e` C ABI 与 C++ shim 交互；`native/engine` 只做 libtorrent 会话的机械操作。

## 为什么不再保留 C++ 核心

- 0.5 不再承诺 0.4 C++ ABI 的源码兼容，公共边界统一为 JSON C ABI（generation 5），旧 `nodestone` ABI 与 0.4 C++ 核心冻结在仓库中。
- 核心、引擎 shim 包装、C ABI 以及它们的测试都在同一个 Cargo workspace 中构建和运行，避免维护两套客户端状态机。
- 回调生命周期、线程归属、取消语义与跨语言错误码等约束集中在 Rust 核心和 ABI 契约中；绑定层只负责编解码与转发，不需要复刻客户端逻辑。
- 唯一必须保留 C++ 的部分是 libtorrent 适配层。`native/engine` 不跨边界注册回调、不向调用方暴露 libtorrent 对象指针，产品策略都留在 Rust 侧。

## Rust 核心模块

| 模块 | 职责 |
| --- | --- |
| `protocol::manifest`、`protocol::nsci`、`protocol::sign` | 解析 `nscl/v0.11` 与 legacy `nscl` 清单；校验 minisign/Ed25519 签名；解析 NS 签名与签名容器 |
| `protocol::url` | NSFID 编解码与 URL 归一化，拒绝不安全的路径段 |
| `protocol::torrent` | 严格 bencode 与 BitTorrent v2 解析、种子信息哈希、文件顺序与垫片文件处理 |
| `protocol::version` | 解析启动器版本 JSON 与可选资源索引 JSON，供 `seed_version` 匹配文件 |
| `registry` | 多 Provider 清单缓存、拉取、验签、修订号下限与合并；清单限制为 16 MiB、最多 4 个 URL |
| `http` | 阻塞式 HTTP 门面，封装客户端自有的 tokio 运行时与 reqwest 客户端 |
| `store` | SQLite 缓存数据库与种子缓存目录访问 |
| `config`、`cancel`、`error`、`types` | 配置与选项、取消句柄、错误码与错误对象、进度与结果类型 |
| `client` | 公开的阻塞客户端门面：清单刷新、下载、做种、快速恢复、上传额度与策略 |
| `util` | 通用辅助函数 |

## 引擎 shim

`crates/nodestone-engine` 的安全封装覆盖 `Session`、`TorrentInfo`、`TorrentStatus` 等类型，以及会话创建与关闭、添加种子或磁力链接、暂停/恢复/强制校验、设置文件优先级、重命名文件、移除种子（可选删除文件）、设置上传限速、轮询状态、解析种子与读取元数据、保存与恢复会话状态。`Session` 与 `TorrentInfo` 可以跨线程传递，但 shim 内部将调用串行化。

`ns5e` 是私有 ABI（当前 generation 1）：没有回调参数、没有异常穿过 C ABI，每个操作同步返回，状态通过后续轮询读取。shim 只负责 libtorrent 会话的机械操作；下载与做种调度、元数据解析、会话状态与快速恢复文件的原生读写都由 libtorrent 完成。

构建方面，`crates/nodestone-engine/build.rs` 用 C++ 编译器编译 `native/engine/ns5e_engine.cpp`，并链接 libtorrent（`torrent-rasterbar`）、OpenSSL、SQLite、zlib 与系统库。Windows GNU 目标使用 `NODESTONE_TOOLCHAIN_ROOT`（默认 `_toolchain`）查找工具链，可通过 `CXX` 指定编译器，并把运行时 DLL 放到可执行文件旁；Linux 与 macOS 通过 `NODESTONE_LIBTORRENT_PREFIX`、`NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX` 指定依赖路径。三平台的依赖安装、libtorrent 固定版本构建和测试命令由 `.github/workflows/ci.yml` 与 `.github/workflows/native-release.yml` 给出。

## 存储

- SQLite 数据库位于 `<cache_dir>/.nodestone/cache/nsci.db`，种子缓存目录位于 `<cache_dir>/.nodestone/torrents`，沿用 0.4 的缓存布局与表结构。
- 关键表包括 `meta_state`、`torrents_state`、`nsci_cache`、`entry_index_documents` 与 `direct_files_state`，用于保存修订号与清单缓存、每日上传量、清单展开索引和直接文件状态。
- 数据库只保存元数据与状态，不保存下载的文件内容；下载结果位于 `download_dir` 或请求指定的目标路径。
- 每日上传量与做种指纹等状态跨进程重启保留；快速恢复数据由引擎保存在会话状态目录中，核心层另外保存指纹文件。

## HTTP

- 核心提供阻塞式 HTTP 门面，内部封装客户端自有的 tokio 运行时。连接与读取期间会轮询取消标志（间隔约 50 毫秒），使取消能够中断正在等待的网络操作。
- 客户端基于 reqwest 与 rustls，使用系统原生根证书；默认使用 `system-proxy` 探测操作系统代理设置。
- 连接超时为 20 秒。静默读取超时与做种停滞检测共用 `stall_timeout_seconds`：负值关闭超时，0 表示默认 30 秒，正值为秒数。HTTP 读取与做种轮询都使用该上限。
- 代理通过 `proxy` 配置：`auto` 使用环境变量与操作系统代理设置（Windows 注册表或 macOS 设置）；`disabled` 不使用代理；`explicit` 只使用配置的 `url`（`http`、`https`、`socks5`、`socks5h`）及可选 `no_proxy`。显式模式缺少 `url`，或其他模式携带 `url`/`no_proxy`，都会在打开客户端时报错。
- TLS 可通过 `tls.extra_root_certificates` 追加 PEM 根证书路径；代理设置无效或额外根证书不可读、不是 PEM 时，打开客户端返回 `InvalidArgument`。
- HTTP 层对可重试状态/传输错误自动重试并退避（`Retry-After` 优先，否则 500ms 起指数退避，最多 2 次重试）；重定向逐跳截断目标文件，响应体有上限；错误对象通过 `retryable` 标记最终错误是否可重试。

## 清单、签名与版本

- 清单解析支持 `nscl/v0.11` 与 legacy `nscl`。v0.11 使用拆分容器，文件条目通过 `sha256:<64 位小写十六进制>` 引用 `nsci` 文档；legacy 清单把 `nsci` 内联在 `raw_kv` 中。
- 注册表只在分离式清单签名通过校验后才解析清单内容。校验会检查配置的公钥、Provider 命名空间与修订号下限；发生回滚时返回 `RevisionRollback`。是否接受 legacy 签名由 Provider 的 `allow_legacy_signatures` 控制。
- 签名采用 minisign 格式与 Ed25519。`ED` 算法对 BLAKE2b-512 预哈希值签名，`Ed` 为旧式直接签名；全局签名覆盖 `signature || trusted_comment`。
- 多 Provider 的清单按命名空间合并为联合视图，客户端缓存清单并在 900 秒 TTL 内复用；`refresh_manifest` 会逐个 Provider 拉取与验证后更新缓存。
- 版本模块解析启动器的版本 JSON 与可选的资源索引 JSON，把版本声明的文件映射到发布 URL/NSFID 与大小，供 `seed_version` 在本地查找可做种文件；该模块不做网络访问或写入。
- URL 模块负责 NSFID 的编解码与归一化：协议与主机名小写、去掉默认端口、拒绝 `.`、`..`、路径分隔符、控制字符与 NUL 等不安全段。种子模块遵循严格的 bencode 与 BitTorrent v2 规则，按 libtorrent 的文件顺序展开条目并合成垫片文件，从原始 file tree 路径提取原始 URL，默认补全为 HTTPS。

## 线程与回调契约

- 公开的客户端 API 是阻塞式的：一次调用完成一个操作，进度与日志回调在调用方线程同步触发。不存在由后台线程延迟投递的回调。
- 核心不保留回调参数，也不在调用返回后触发回调或引用回调中的数据。C ABI 中回调收到的字符串只在回调执行期间有效，调用方若需保留必须自行复制。
- 带有进度的操作（`download_files`、`fetch_files`、`get_files`、`service_seed`）即使提供了进度回调，也只会收到以 `"terminal": true` 结尾的最后一帧；错误、取消和提前校验失败同样会产生终帧。没有进度的操作即使传入回调也不会调用它。ABI 层会抑制终帧之后的事件；若核心因提前失败而没有发出终帧，ABI 层会根据最后一次采样或全零计数合成终帧。
- 属于某次调用的 `log_cb` 通过作用域日志汇安装，只在调用期间生效，并保证返回后不再触发；Rust 侧还提供进程级日志汇与作用域日志汇。日志事件包含级别、级别名与消息，级别为 0 信息、1 警告、2 错误。
- 回调在调用线程上运行，因此回调阻塞会阻塞正在执行的操作。回调中可以调用 `ns5_cancel_cancel` 或 `ns5_client_close`；句柄可在多线程中并发使用，但不得在另一线程仍使用该句柄时释放它。已经在执行的调用通过内部引用保持状态存活。
- C ABI 边界捕获 Rust panic 并转换为 `InternalError`（99）错误对象，避免 unwind 穿过 C ABI。

## 取消模型

- 取消句柄 `CancelHandle` 是对 `Arc<AtomicBool>` 的封装；克隆共享同一个取消标志，取消操作幂等且线程安全。
- C ABI 在进入核心前检查取消句柄：传入已取消的句柄时不会执行核心操作，而是直接返回 `Cancelled`（33）。未传入（NULL）视为未取消。
- 当前会把取消句柄传入核心的操作包括 `refresh_manifest`、`download_files`、`fetch_files`、`get_file`、`get_files`、`seed_version` 与 `service_seed`。
- 取消是协作式的：HTTP 在连接与读取期间轮询取消标志；批量下载在项目之间检查取消；做种服务循环在每次轮询前检查取消；刷新清单也会检查取消。libtorrent 会话调用本身是同步的，取消在两次轮询之间生效。
- 对批量下载而言，取消是操作级错误：整个调用返回 `Cancelled`，不会把某项结果标记为“已取消”。`service_seed` 在收到取消时返回 `Cancelled`，ABI 仍保证先发出进度终帧。

## 批量结果

- `download_files`、`fetch_files` 与 `get_files` 返回一个 `results` 数组，长度与输入一致且顺序相同；每个输入对应一个 `BatchItem`。
- 成功项包含 `ok: true`、`nsfid`、`local_path`、可选的 `orig_url` 与 `torrenthash`。失败项包含 `ok: false`、原始输入、归一化后的输入、错误码、错误名、消息与阶段；单项失败不会终止后续项。
- 只要核心正常产出了一批结果，整次调用就算成功（C ABI 返回 0），即使其中若干项失败；只有整个操作无法产出结果时（例如参数无效或调用被取消），才返回非零错误码与顶层错误对象。
- 批处理支持 `fail_fast`（默认开启；关闭后单项失败继续，逐项结果全部保留）与 `max_parallel_torrents`（限制同时活跃的种子下载数）；直接文件请求按输入顺序返回结果。`client_id` 用于诊断信息中的客户端标识。
- `get_file` 是单文件便捷操作，内部复用单请求下载，但不触发进度回调，失败时返回顶层错误对象。

## 做种与快速恢复

- 做种入口包括 `seed_torrent`、`seed_version` 与 `resume_seed`，它们共享同一个准入检查：当网络计费状态为 `metered` 且 `upload_policy.seed_on_metered` 为 false 时拒绝做种并返回 `UploadDisabled`（43）。
- 引擎会话懒创建，配置来自 `Options`：下载目录、会话状态目录（`session_state_path` 或 `<cache_dir>/session`）、监听端口、上传限速、DHT（默认开启）、LSD（默认关闭）、额外 Tracker、来源过滤（both/mirror/origin）与 Web 种子连接上限。
- 有效上传限速由 `upload_limits`、`upload_policy` 与网络计费状态在每次变化时重新计算：达到每日上传额度，或网络计费且策略禁止边下边传时，限速设为每秒 1 字节；否则使用配置的 `rate_limit`（0 表示不限）。`set_network_cost` 与 `set_upload_policy` 会立即暂停或恢复受策略影响的种子，不覆盖显式暂停。
- 每日已上传字节数由 SQLite 持久化；`effective_upload_rate` 与 `uploaded_today` 用同一份记录。`upload_policy.detect_network_cost` 开启且启动器未声明网络类型时，核心通过平台网络成本探测（Windows NLM / 其他平台对应检测）更新状态；`set_network_cost` 可声明或交回自动判断，探测有 30 秒节流。
- 快速恢复文件保存在 `<session_state_dir>/fastresume/<hash>.resume` 与 `<hash>.fingerprint.json`。指纹由种子标识、重命名、文件选择与常规文件大小构成；只有指纹匹配时才加载恢复数据，否则丢弃恢复文件并强制校验。没有恢复数据时以强制校验模式添加种子。
- `seed_version` 不复制文件：它解析版本文档，优先使用本地资源索引，缺失且 `fetch_missing_metadata` 为 true 时尝试下载；随后按发布 URL/NSFID 把文件匹配到已缓存的 v2 种子，只选择大小与文档匹配的常规文件，返回已做种、缺失与未知文件列表；无法访问元数据或计费网络被禁时同样受准入检查约束。
- `service_seed` 轮询种子状态并采样上传速率，状态为 `seeding`/`finished` 时发出终帧并成功返回；`error`/`stalled` 时发出终帧并返回 `DownloadFailed`；未知种子返回 `TorrentUnavailable`。停滞判定使用 `stall_timeout_seconds`，负值关闭判定。`seed_torrent`、`seed_version` 与 `service_seed` 不会自动在后台启动；默认不做自动做种。

## 哪些仍留在 C++

`native/engine`（`ns5e_engine.cpp`）只封装 libtorrent 相关机制：会话创建/关闭与配置、添加种子和磁力链接、解析 `.torrent` 与读取元数据、文件优先级、重命名、暂停/恢复/强制校验、移除种子与可选删除文件、设置上传限速、轮询种子状态与统计、会话状态保存与恢复（含快速恢复数据）。libtorrent 的调度、对等连接、Web 种子读取、校验与磁盘写入都在 C++ 库内部。

其余部分都在 Rust 侧：清单与签名、修订号与缓存、URL/NSFID/版本/种子文件解析、HTTP、SQLite 状态、路径与目标目录选择、文件落盘与校验、做种准入策略、上传额度与网络计费、快速恢复指纹、进度语义、取消检查、错误映射以及 JSON C ABI。

## 预发布已知边界

- 引擎已在 Linux x64、Windows x64、macOS arm64 的 0.5 CI 中构建并通过测试；三平台发布流水线亦已验证打包。其他目标架构未发布。
- 磁力链接投递已启用：`get_torrent` 与以磁力形式投递的文件会通过引擎 `add_magnet` 拉取并校验元数据，再走种子下载/转存路径；元数据等待受 `request_timeout_seconds` 限制。空或非法磁力链接会返回明确错误。
- `set_options` 以补丁方式应用运行期可调选项并拒绝修改启动固定项（会话状态目录、监听端口、额外 Tracker）；哈希校验、进度与计费状态等仍按文档语义立即生效。
- 真实网络完整下载、回环做种/回取与 30 分钟做种稳定性已手动验收（见[测试说明](testing.md)）；这些真实网络门槛尚未纳入自动化测试，离线端到端矩阵仍需继续补强。
