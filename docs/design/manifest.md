# 清单格式、签名与刷新

本文说明 `nodestone-core` 解析的 Compass 清单结构、交付条目、签名校验、缓存刷新与来源拒绝规则。公开操作名和错误码见 [C ABI 0 参考](../c-api-v0.md)，模块划分见 [架构说明](../architecture.md)。

## 获取路径与格式标识

每个提供方按 `namespace` 请求 `<base>/v012/<namespace>/latest.json`，再从 `<base>/v012/<namespace>/latest.json.<revision>.minisig` 获取分离签名，其中 `<revision>` 只从未验签的清单字节中按最短十进制 JSON 整数读取（无负号、小数点、指数或引号，否则清单无效且不得改写后再定位）。`base` 是提供方注册时配置的来源 URL，去掉末尾斜杠后使用；来源按配置顺序尝试，最多尝试 `max_sources_to_try` 个（默认 4，非正数按 4 处理）。清单与签名响应都受 `max_manifest_bytes` 限制，默认 32 MiB，非正数按 32 MiB 处理；缓存恢复阶段为条目索引的网络获取设置 16 MiB 上限。

`filetype` 只接受两个值：

- `nscl/v0.12`：当前结构，顶层 `nsci` 为 `sha256:<64 位小写十六进制>` 引用，交付条目索引放在 `assets` 中。
- `nscl`：兼容结构，顶层 `nsci` 是对象，`nsci.raw_kv` 内联 NSFID 到哈希的映射；`assets` 可省略，出现时与当前结构一样解析 `torrents` 与 `direct_file` 容器。

顶层公共字段：`filetype`、`namespace`、`revision`、`generatedBy`、`generateDate`。`namespace` 去除首尾空白后不能为空，且必须等于提供方配置的命名空间；`revision` 必须是非负整数；`generatedBy` 与 `generateDate` 必须是字符串。`nscl/v0.12` 还必须有 `nsci` 字符串与 `assets` 对象；`assets.torrents` 与 `assets.direct_file` 都必须存在，发布空对象也合法。可选的顶层 `web_seed_mirrors` 按 §3.5 镜像挂载规则解析，顶层值不是对象时等价于缺省。

## 交付条目与资产引用

`assets.torrents` 与 `assets.direct_file` 都是“64 位小写十六进制 SHA-256 哈希 → 条目对象”的映射。同一个哈希同时出现在两个容器中时，整份清单被拒绝。`assets.direct_file.<hash>` 可带可选整数 `size`；省略或缺失时记为 `-1`，不允许负数。

每个条目通过 `delivery` 描述获取方式，且只能属于以下三种形态之一：

- `integrated`：内嵌对象，包含非空合法 Base64 的 `payload`，可选 `type`；若填写 `type`，必须与容器推导值一致（`assets.torrents` 为 `torrent`，`assets.direct_file` 为 `raw_file`）。
- `url`：单个非空字符串或非空字符串数组；数组中出现空项即拒绝。
- `magnetic`：以 `magnet:?` 开头的磁力链接字符串；`assets.direct_file` 中不允许出现。

`delivery` 不能为空，也不能同时出现 `integrated` 与 `url` 或 `magnetic`。`url` 与 `magnetic` 同时存在时保留 `url` 作为交付类型，同时记录磁力链接。清单解析不按扩展名猜测载荷类型。

`raw_kv` 的键只能是 `url:` 或 `sha256:` 前缀标识，值必须是 64 位小写十六进制哈希，且每个目标都必须出现在资产容器中。`nscl/v0.12` 的条目索引必须指向 `assets.direct_file` 中由 `nsci` 摘要标识的条目：优先复用状态库中摘要匹配的缓存索引，否则从内嵌载荷或 URL 交付获取；索引交付不允许使用磁力，获取到的字节必须与 `nsci` 的 SHA-256 一致后才解析并缓存 `raw_kv`。索引文档的 `raw_kv` 键值与清单同一格式，可带可选 `filetype` 与 `revision`。清单验签通过后，解析得到的顶层 `revision` 必须与定位签名文件时读取的修订号一致。

## 签名校验与提供方配置

分离签名按行解析：首行以 `untrusted comment:` 开头，第二行是 Base64 签名块，长度固定为 `2 + 8 + 64` 字节，包含算法标识、8 字节 key id 与 64 字节签名；可选第三行 `trusted comment:` 与第四行 64 字节全局签名。支持算法 `ED`（对清单字节的 BLAKE2b-512 摘要签名）与 `Ed`；`Ed` 仅在提供方 `allow_legacy_signatures` 为真时接受。校验要求可信注释非空、全局签名存在且可信注释包含提供方命名空间，并核对全局签名；缺失全局签名、可信注释不匹配或签名文件名与实际修订号不一致都会失败。

`web_seed_mirrors` 把官方源主机（含非默认端口时带 `:port`）映射到挂载项 `{from?, to, note?}` 列表。同一主机的 `from` 不得重复，任何类型不符、缺少 `to` 或列表无效都会使该主机的挂载列表无效且不回退 legacy；`from` 以 `/` 开头、含空段或 `.`/`..` 段时视为永不匹配。路径按最长匹配的 `from` 唯一选取，展开各 `to` 模板后校验为无 userinfo、Query、Fragment 且末尾无 `/` 的绝对 `http(s)` 基地址，再以 `基地址 + "/" + tail` 拼接（`tail` 为空时只取基地址）；无匹配、`to` 为空或全部基地址无效时不产生镜像 URL。官方 URL 与镜像 URL 去重且官方 URL 始终保留。Rust API 见 `nodestone_core::protocol::mirrors`（`WebSeedMirrors::parse`、`mirror_urls`、`webseed_urls`、`LegacyMirrors`）。核心通过 `Client::web_seed_mirror_sources` 读取各提供方已验证清单的镜像表，在添加种子时整理成 `AddTorrentOptions.web_seed_mirrors` 传给引擎（主机项按提供方顺序先到先得、保留“存在但无效”的主机键；完整规则见 [webseed.md](webseed.md#引擎镜像表交接)）；`Client::web_seed_candidates` 保留聚合后的官方加镜像候选查询。

提供方配置包含 `namespace`、`urls`、`keys` 与 `allow_legacy_signatures`（默认 false）。`urls` 至少一项，每项必须是 `http` 或 `https` 绝对 URL 且不重复；`keys` 至少一项，每项必须是可解码为 8 字节 key id 和 32 字节公钥的 Base64 minisign 公钥且不重复；`namespace` 不能为空或带首尾空白。内置 `minecraft` 提供方使用 `https://compass.nodest.one` 与随版本发布的一把公钥，不启用兼容签名。

校验顺序固定：先获取清单与签名并验证签名，再检查 UTF-8、解析 JSON、核对命名空间与修订号下限、安装条目索引。签名失败或 key id 不匹配返回 `SignatureFailure`；清单结构、命名空间或可信注释问题返回 `ManifestRejected`；索引摘要不符返回 `IntegrityFailure`。任一清单来源失败时可以继续尝试下一个来源，但错误码反映最后一次失败的原因。

## 修订号、生成信息与缓存

`generatedBy`、`generateDate` 原样保存在每份已加载清单中，可通过 `diagnostics` 读取 `manifest_generated_by`、`manifest_generate_date` 与 `manifest_nsci`。聚合清单采用首个有清单提供方的身份与生成信息，修订号取所有已加载提供方的最大值。

刷新遵守单调修订号：来源清单 `revision` 小于该提供方缓存的修订号时拒绝该来源并记录 `RevisionRollback`，继续尝试后续来源；若全部来源都因回滚失败，返回 `RevisionRollback`。成功后提供方修订号取旧值与新值的最大值，同时更新 `fetched_at` 并清除 `last_error`。刷新期间只有刷新操作互斥，清单拉取不受普通直链下载阻塞；取消检查发生在每个来源、每次索引请求与 HTTP 轮询中，取消返回 `Cancelled`。

状态库以 `manifest.<namespace>.json`、`source_url`、`revision`、`fetched_at` 保存每个提供方的已校验清单和来源；启动或注册提供方时尽力恢复缓存清单，损坏或命名空间不符的缓存文件会被清空而不会阻止启动。聚合结果另存全局 `revision` 与 `revision_fetched_at` 供 TTL 判定和刷新结果使用；`local_revision` 读取最先注册提供方的修订号（定义见 [多提供方](multi-provider.md)）。持久化失败不会使已加载到内存的清单失效，只记录错误。

每次成功应用聚合清单时，状态库同时清理不再发布的状态：聚合清单中已不存在的种子会删除其状态行与 `<cache_dir>/.nodestone/torrents/<hash>.torrent` 缓存文件；存在已发布的 `raw_kv` 时用它整体替换 NSFID 到哈希的索引（没有任何已发布映射时保留旧索引并记录警告）；不再属于任一提供方直链或内嵌 `raw_file` 条目的 `direct_files_state` 记录会被删除。仍在并集中的状态保持不变。展开状态为 0 且缓存文件仍在的种子会在解析、批量下载或刷新前从缓存 `.torrent` 读取并重新展开索引，单个文件缺失或损坏时记录警告并跳过，不使启动或查询失败。

## 刷新触发与不可用来源回退

`refresh_manifest` 主动刷新全部已注册提供方并返回聚合修订号；任一提供方成功即算刷新成功，其余提供方的失败记录到各自 `last_error`，全部失败才向调用方返回最后错误。`list_torrents`、未知标识解析，以及目标既非直链条目又未展开缓存种子的 `get_torrent` 会触发按需刷新。

按需刷新由 `manifest_ttl_seconds` 决定（默认 60 秒）：`0` 表示每次检查都刷新，负值关闭按时间过期，聚合清单为空、从未记录刷新时间或距上次刷新达到 TTL 时视为过期。尚无任何已加载清单时，按需刷新失败会直接返回错误；已有清单时刷新失败被忽略并继续在现有清单与缓存中查找，已知缓存标识也会在刷新后复查缓存。单次提供方内，清单、签名、签名校验、解析、命名空间核对与索引安装依次尝试，来源不可达、签名缺失或不可信、格式不符合约定、命名空间不符、修订号回退和索引完整性失败分别转换为对应错误；取消立即终止当前刷新，不会在后续来源上重试。

适用 SDK 0.5.0 · 最后核对 2026-12-24
