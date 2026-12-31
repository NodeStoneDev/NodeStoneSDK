# 协议映射：Compass、NCP 与 C ABI 0

本文把 Compass 分发协议中的概念、清单字段与交付方式映射到当前 Rust 核心模块和公开的 C ABI 0 操作。公开入口、返回码与信封格式以 [C ABI 0 参考](../c-api-v0.md) 和 [架构说明](../architecture.md) 为准；头文件位于 `include/nodestone/nodestone.h`。

## 映射原则

协议解析、签名校验、修订号比较、缓存与交付选择都在 `nodestone-core` 内完成。C ABI 0 不暴露清单原文、增量同步或按阶段拆分的协议调用，而是提供刷新、查询、解析、下载与做种等端到端操作。一次操作可能完成多次清单请求、条目索引下载或种子元数据获取，调用方只能看到最终结果或错误对象。

所有操作共用 `nodestone_client_call` 信封：`op` 指定操作名，`args` 是参数对象，`schema_version` 可选且出现时必须为 1。清单相关错误通过错误码、`phase`、`orig_url`、`nsfid` 与 `local_revision` 表达，不返回未公开的内部状态。

## 协议概念到公开操作

| 协议概念 | C ABI 0 操作或字段 | 核心入口 | 说明 |
| --- | --- | --- | --- |
| 拉取并校验提供方清单 | `refresh_manifest` | `Client::refresh_manifest_with_cancel`、`registry::fetch_provider` | 强制刷新全部已注册提供方，返回聚合修订号；响应取消 |
| 按缓存有效期自动刷新 | 由查询与下载操作隐式触发 | `Client::ensure_manifest_fresh`、`Registry` 状态 | 无单独“检查清单”操作；本地未知标识、缓存过期或 TTL 为 0 时刷新 |
| 读取清单来源的修订号 | `local_revision`、`provider_revision` | `Registry` 与 `Store` | 按命名空间返回修订号；读取不清空错误，也不触发强制刷新 |
| 查看清单生成信息与索引引用 | `diagnostics` | `Client::diagnostics_snapshot` | 输出 `revision`、`manifest_generated_by`、`manifest_generate_date`、`manifest_nsci` 与 `entries` |
| 注册与枚举提供方 | `add_provider`、`provider_at`、`provider_count`、`providers` | `Registry` | 注册后参与后续刷新与并集；按注册顺序返回 |
| 清单并集与文件条目查询 | `list_torrents`、`get_file`、`get_files`、`download_files`、`fetch_files` | `Client::resolve`、`union_manifest`、`direct_delivery` | 条目索引与提供方条目合并后按标识解析；不公开原始并集对象 |
| URL 规范化与 NSFID 计算 | `nodestone_nsfid_for_url`，以及接受 URL 的解析与下载操作 | `protocol::url::normalize_url`、`nsfid_from_url` | 纯结构化辅助函数；URL 输入在请求解析阶段换算成 NSFID |
| 清单交付条目解析 | 隐式发生在查询与下载中 | `protocol::manifest::parse_manifest`、`parse_delivery` | 内嵌、URL 与磁力交付都归入统一条目模型 |
| 条目索引（`raw_kv`）获取与验证 | 隐式发生在刷新与缓存恢复中 | `registry::install_nsci`、`protocol::nsci::parse_verified_nsci` | 引用的索引文档先按 SHA-256 校验再解析，通常由 `.torrent` 展开补齐条目索引 |
| 直链文件交付 | `download_files`、`fetch_files`、`get_file` | `Client::download_one`、`resolve_direct`、`Client::download_arbitrary` | `get_file` 只计算目标路径，不下载；批量下载会落盘，清单声明哈希的条目默认校验，任意 URL 走无哈希层级 |
| 种子元数据交付 | `get_torrent`、`get_torrent_for_url`、`list_torrents` | `Client::get_torrent_internal`、`materialize_torrent` | 内嵌、URL 或缓存种子元数据物化到缓存并返回文件树 |
| 下载种子内文件 | `download_files`、`fetch_files` | `Client::resolve_torrent`、`download_torrent_file`、`download_torrent_group` | 以清单或条目索引中的 NSFID/URL 定位种子文件，交给引擎下载 |
| 版本元数据文件校验 | `download_files`、`fetch_files` 的 `version_metadata_ids` 与选项 | `metadata` 模块、`Client::verify_downloaded_files` | 用已发布版本元数据比对下载结果的摘要；结果附带 `files_verified` 与 `files_unverifiable` |
| 种子与做种服务 | `seed_torrent`、`seed_downloaded`、`seed_version`、`plan_seed`、`seed_status`、`seed_state`、`service_seed`、`pause_seed`、`resume_seed`、`stop_seed` | `Client` 的做种方法与 `engine` | 独立于清单解析的做种控制面；按需创建引擎会话 |
| 取消、进度与日志 | `nodestone_cancel`、进度回调、日志回调 | `cancel::CancelHandle`、`Client` 进度编排 | 取消在请求、轮询与批次边界检查；进度以文件帧和批次终态帧上报 |

## 清单与交付字段映射

`protocol::manifest` 解析两类 `latest.json`：当前格式 `nscl/v0.12` 与兼容的合并式 `nscl`。`nscl/v0.12` 把条目索引引用放在顶层 `nsci`，把交付容器放在 `assets.torrents` 与 `assets.direct_file`；`nscl` 直接携带 `nsci.raw_kv`。解析后的 `Manifest` 统一持有修订号、生成信息、索引映射、两个条目容器与可选的 `web_seed_mirrors` 镜像表。

| 清单字段或结构 | 核心模型 | C ABI 0 可见结果 | 校验要点 |
| --- | --- | --- | --- |
| `filetype` | `Manifest.filetype`、`v012` | `diagnostics` 的清单信息 | 只接受 `nscl/v0.12` 与 `nscl`；未知标识拒绝 |
| `namespace` | `Manifest.namespace_id` | 提供方命名空间与条目解析范围 | 非空；拉取过程中必须等于提供方配置的命名空间 |
| `revision` | `Manifest.revision` | `revision`、`local_revision`、`provider_revision` | 非负整数；低于本地修订号的来源触发 `RevisionRollback` |
| `generatedBy`、`generateDate` | `Manifest.generated_by`、`generate_date` | `diagnostics.manifest_generated_by`、`manifest_generate_date` | 必填字符串，原样保留 |
| `nsci`（v0.12） | `Manifest.nsci` 与索引摘要 | `diagnostics.manifest_nsci` | 必须为 `sha256:` 加 64 位小写十六进制摘要，并指向 `assets.direct_file` 中的同摘要条目 |
| `web_seed_mirrors` | `Manifest.web_seed_mirrors`（`protocol::mirrors::WebSeedMirrors`） | 无（Rust API 供引擎集成使用） | 主机到挂载项列表；非法主机列表不回退 legacy，顶层非对象按缺省处理 |
| `nsci.raw_kv`（兼容格式） | `Manifest.raw_kv` | `entries` 计数与解析结果 | 键只能是 `url:` 或 `sha256:` 前缀标识，值为 64 位小写十六进制哈希，目标必须由资产容器描述 |
| `assets.torrents.<hash>` | `Manifest.torrents` | `TorrentListing`、`Delivery.meta` | 键为 64 位小写十六进制哈希；每个条目带 `delivery`；`TorrentListing.namespace` 取所属提供方的命名空间，按提供方配置顺序列出、同一哈希先到先得 |
| `assets.direct_file.<hash>` | `Manifest.direct_files`、`DirectFileEntry.size` | 直链交付与 `files` 元数据 | 键为 64 位小写十六进制 SHA-256；`size` 可省略，省略、类型不符或为负数时客户端忽略该字段并按未知（-1）处理 |
| `delivery.integrated` | `DeliveryKind::Integrated` 与载荷字节 | 缓存种子文件或直链内容 | `payload` 必须是非空合法 Base64；声明的 `type` 必须与容器推导的类型一致 |
| `delivery.url` | `DeliveryKind::Url` 与 URL 列表 | 候选来源，参与下载与元数据获取 | 字符串或非空字符串数组；数组中出现空项即拒绝 |
| `delivery.magnetic` | `DeliveryKind::Magnetic` 与 `magnet` | `TorrentListing.magnet`、种子元数据来源 | 必须以 `magnet:?` 开头；`assets.direct_file` 中不允许磁力交付 |

同一交付对象中若同时出现 `url` 与 `magnetic`，核心保留 `url` 作为交付类型，同时留下磁力链接文本；`integrated` 不能与其它变体同时出现。`integrated.payload` 的载荷类型由所在容器决定：`assets.torrents` 推导为 `torrent`，`assets.direct_file` 推导为 `raw_file`，绝不按调用方或载荷内容猜测。同一哈希同时出现在 `assets.torrents` 与 `assets.direct_file` 时整份清单被拒绝。

## 直链、种子与磁力交付的落点

| 清单交付 | 解析与路径行为 | 下载或物化结果 | 失败与回退 |
| --- | --- | --- | --- |
| `direct_file` 内嵌载荷 | 以哈希定位直链条目，目标路径由请求、缓存记录、相对路径或 URL 文件名决定 | 下载操作解码 Base64，核对大小与 SHA-256 后原子写入；`get_file` 只给出路径 | 载荷或校验不符返回 `IntegrityFailure` |
| `direct_file` URL 来源 | 同一路径决策；不访问网络时也能给出路径 | 依次尝试条目中的 URL，校验大小与 SHA-256 后落盘 | 单个来源失败切换下一个；全部失败返回最后错误或 `DownloadFailed` |
| `torrent` 内嵌或 URL 种子 | 先物化 `.torrent` 并校验其 v2 信息哈希，再按文件索引定位 | `get_torrent` 返回文件树与缓存路径；下载操作只选目标文件交给引擎，默认强制重新校验 | 缓存可用时优先复用；来源失败时依次尝试 URL；磁力以外的元数据均需通过校验 |
| `torrent` 磁力交付 | 清单只发布磁力链接时，目标种子元数据需要由磁力获取 | 在引擎中获得元数据后展开文件并缓存；直链或内嵌条目优先 | 只有磁力链接且无法获得元数据时返回种子不可用或下载失败 |
| 版本元数据校验 | 条目按规范化 URL 生成的 NSFID 与版本 JSON 的资源 URL 对应 | 下载结束后比对声明的 SHA-1/SHA-256；结果进入批量计数字段 | 不匹配删除文件并计为失败；缺少可比对摘要时计入 `files_unverifiable` |

## 仅由核心内部处理的能力

- 多种清单格式的字段歧义、未知交付字段、容器类型不一致与重复哈希在解析阶段统一转化为 `ManifestRejected`。
- 清单签名、提供方密钥匹配、命名空间绑定与回退顺序在 `registry` 与 `protocol::sign` 内处理，只通过 `refresh_manifest` 的最终修订号或错误暴露。
- 修订号只增不减：再次刷新或从缓存恢复时保留已观察到的最高修订号，来源修订更低不会覆盖现有清单。
- 条目索引的获取与验证不单独暴露；`raw_kv` 只作为解析与缓存数据参与条目查找，`entries` 反映并集规模。
- 种子元数据缓存、文件树展开、NSFID 与直链条目的联动由核心写入状态库，调用方通过 `get_torrent`、`list_torrents` 与批量结果读取。
- 交付候选的尝试、大小限制、摘要校验、重定向、超时与重试由核心 HTTP 层和客户端编排统一决定，C ABI 不提供逐来源控制。
