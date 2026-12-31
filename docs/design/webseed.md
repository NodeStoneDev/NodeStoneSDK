# Web Seed 来源与选项

本文说明当前 Rust 核心与 libtorrent 引擎垫片之间与 web seed 相关的约定、来源过滤模式、参数边界及默认值。核心侧实现见 `crates/nodestone-core/src/protocol/torrent.rs`、`config.rs` 与 `client.rs`；引擎侧实现见 `crates/nodestone-engine/src/lib.rs` 与 `crates/nodestone-engine/native/engine` 目录。种子内的 web seed 传输由 libtorrent 会话执行，核心 HTTP 客户端不直接承担 web seed 下载。

## `ns-schemes` 与文件树来源

对于 BitTorrent v2 种子，核心读取 `info` 字典中的 `ns-schemes`（字节串列表）。每个方案先去除 ASCII 空白（空格、制表、回车、换行、0x0b、0x0c），转小写，再剥掉结尾连续的 `:` 与 `/`；只有结果恰为 `http` 时采用 `http`，其他值一律归入默认方案 `https`。核心保持出现顺序去重；列表缺失、为空或没有任何有效项时使用单个默认方案 `https`。

种子文件树的每个文件路径以首段作为主机名（转小写并修剪 ASCII 空白），其余段作为路径段进行百分号编码。核心按已选方案逐项合成 `http://` 或 `https://` 源站 URL，并为每个 URL 计算 `nsfid_from_url`；同一文件的多个方案 URL 与 NSFID 以平行数组保存，供清单映射、直链与哈希解析使用。路径段仍须通过可移植文件名校验，否则整个种子以 `TorrentInvalid` 拒绝。

核心**不在生产路径解析 `info["ns-mirrors"]`**：`protocol::mirrors::LegacyMirrors` 提供了严格按字符串前缀形态解析的辅助函数，供引擎集成在镜像表缺少主机键时选择性回退，但当前核心自身不读取该键。镜像前缀与源站的竞争由固定提交的 libtorrent fork 处理；本仓库只能核实 SDK 传给引擎的 `ns_source_filter`、`ns_no_proxy` 与停滞相关设置，不能核实 fork 内部如何枚举镜像。

NCP v0.12 起，核心在清单模型中解析顶层 `web_seed_mirrors`（`Manifest.web_seed_mirrors`），并按协议 §3.5 提供纯 Rust API：`WebSeedMirrors::parse` 做严格类型解析（非法主机列表保留为“存在但无效”，以阻止 legacy 回退；顶层非对象按缺省处理），`mirror_urls` 对给定官方 WebSeed URL 返回按最长 `from` 前缀匹配、展开 `${VAR}` 并校验后的有序镜像 URL，`webseed_urls` 返回去重后的官方 URL 加镜像 URL 列表，`expand_url_template` 实现 §2.1 变量展开。核心还通过 `Client::web_seed_mirror_sources` 暴露各已加载清单的镜像表与 `UrlVars`，并通过 `Client::web_seed_candidates` 返回聚合后的官方加镜像候选列表。

## 引擎镜像表交接

核心把已验证清单的 `web_seed_mirrors` 整理成引擎可用的主机挂载表，通过 Rust 引擎 API 的 `AddTorrentOptions.web_seed_mirrors` 在 `add_torrent` 时交给 fork；该交接不改变 C ABI，核心仍不直接发起 WebSeed 下载。当前所有从清单内容添加种子的下载路径、显式做种路径与版本做种路径都会在添加种子时读取当前已验证清单并带上该表；通过磁力链接添加种子不带表。表由添加种子时的清单快照生成，之后的清单刷新不会改写已经添加的种子，新的添加或重新添加才使用新快照。

表的构造规则：

- 按提供方顺序遍历各 `web_seed_mirror_sources()`；每个提供方清单中出现的每个主机键都生成一个主机项，包括“存在但无效”的键与空挂载列表（这两类生成的主机项挂载列表为空）。
- 不同提供方出现同一主机时，先出现的提供方获胜（包括先出现的是无效项）；后续提供方的同名主机被忽略。
- 对有效挂载，`from` 原样保留，`to` 模板使用拥有该主机的提供方的 `UrlVars` 展开；未知变量或未通过 `valid_mirror_base` 的基地址逐条丢弃，同一挂载内重复的展开结果按出现顺序去重。即使挂载的 `to` 全部被丢弃，仍保留该挂载。
- 清单没有 `web_seed_mirrors` 或其表为空时不贡献主机项。整理结果为空时引擎选项保持空表（引擎按“无外部表”处理，可回退 legacy）。

存在的主机键对引擎是权威的：主机项存在时（即使挂载列表为空）该主机不再回退 `info["ns-mirrors"]`，官方源站 URL 仍保留，由 `source_filter` 决定是否联系。`from` 匹配、模板展开与基地址校验的具体规则见 [manifest.md](manifest.md)。

## `source_filter` 三种模式

`source_filter` 是 `Options` 的枚举字段，默认 `both`；C ABI 的 `options_json` 接受字符串 `both`、`mirror`、`origin`，并兼容数值 1、2、3（分别对应三者）。核心在创建引擎会话和运行期应用设置时把它映射为整数 0、1、2：

| 模式 | 选项字符串 | 传给引擎的值 | 含义 |
| --- | --- | --- | --- |
| 两者竞争 | `both` | 0 | 源站与镜像 web seed 都可使用并竞争 |
| 仅镜像 | `mirror` | 1 | 只使用镜像前缀，不主动联系源站主机 |
| 仅源站 | `origin` | 2 | 只使用源站主机，不主动联系镜像前缀 |

该过滤仅约束种子下载可用的 web seed 来源，不作用于清单、种子元数据、版本元数据或清单直链条目的 Rust HTTP 请求。引擎创建和运行期设置都会校验 `source_filter` 必须在 0 到 2 之间，越界返回参数越界错误。诊断结构的 `source_filter` 字段输出生效模式字符串。

## 引擎设置与默认值

核心把以下字段写入 `SessionConfig`，并在 `apply_runtime_settings` 中再次写入运行期设置；引擎垫片将它们映射到 fork 提供的 libtorrent 设置项。

| SDK 选项 | 默认值 | libtorrent 设置 | 边界与语义 |
| --- | --- | --- | --- |
| `source_filter` | `both` | `ns_source_filter` | 仅 0、1、2；运行期可更新 |
| `max_web_seed_connections` | 64 | `max_web_seed_connections` | 非负；核心把小于等于 0 归一化为 64；引擎拒绝负数 |
| `web_seed_stall_timeout_seconds` | 15 | `ns_web_seed_stall_timeout` | 非负；0 关闭停滞判定；引擎拒绝负数 |
| `web_seed_stall_rate_bytes` | 1 | `ns_web_seed_stall_rate` | 非负；停滞窗口内要求的最低载荷进展；0 为最低阈值；引擎拒绝负数 |
| `web_seed_dwell_seconds` | 8 | `ns_web_seed_dwell` | 非负；被降级 web seed 的驻留秒数；引擎拒绝负数 |
| `web_seed_stall_limit` | 24 | `ns_web_seed_stall_limit` | 非负；最大停滞切换次数，0 表示不限；引擎拒绝负数 |

`ns_web_seed_stall_timeout`、`ns_web_seed_stall_rate`、`ns_web_seed_dwell`、`ns_web_seed_stall_limit` 均在会话创建与运行期设置中下发。`max_web_seed_connections` 为 0 或负数时，核心在生成引擎配置前就替换为 64；诊断 JSON 与 `options_json` 反映归一化后的连接上限。`web_seed_stall_limit` 只限制停滞导致的切换次数，不是连接数上限；`max_web_seed_connections` 才是并发连接上限。

上表的边界是引擎层的要求。经 C ABI `options_json` 设置这四个字段时先按旧约定换算再交给核心：`0` 保留当前值（打开客户端时为默认值），正数按上限钳制，`web_seed_stall_timeout_seconds` 传负数表示关闭停滞切换（换算为 0），其余三个字段传负数被忽略；只有直接调用引擎垫片传负数才会得到参数错误。完整约定见 [C ABI 0 参考](../c-api-v0.md)。

## 代理豁免与作用范围

当代理模式为 `explicit` 时，`proxy.no_proxy` 同时保存在核心的 Rust HTTP 客户端配置中并经 `ns_no_proxy` 传给引擎会话，供 web seed 请求逐条判断代理豁免；`auto` 与 `disabled` 模式拒绝配置级的 `no_proxy`。引擎自身解析源站、镜像、tracker 与 web seed 连接，因此 Rust HTTP 客户端的连接超时、请求超时与 TLS 额外根证书不覆盖 libtorrent 内部 web seed 请求；这些选项只影响 SDK 自身的 HTTP 调用。

当前没有独立的 web seed 查询、列出或强制切换操作；来源选择与停滞切换完全由引擎按上述设置执行。源站与镜像候选集合由种子元数据、清单 `web_seed_mirrors` 表（核心按上文“引擎镜像表交接”生成引擎镜像表并随 `add_torrent` 传入）与引擎 fork 决定，SDK 通过 `ns-schemes`、`ns_source_filter` 与 `ns_no_proxy` 约束它们。上述驻留与停滞参数是否生效取决于所链接的固定 fork；本仓库不包含该 fork 源码，故不对其内部切换算法作超出设置项的断言。

## HTTP web seed 调度器

固定 fork 在 `ns_web_seed_stall_*` 之外还提供试验性的 NS web seed 调度器：按连接速率限制在途队列、为同一来源动态增加 HTTP lane，并按来源组聚合停滞检测。它只对 Nodestone 元数据种子启用，普通 peer 与普通 web seed 不受影响。算法、fork 集成点、模拟器结果和已知限制见 [download-scheduler.md](download-scheduler.md)。
