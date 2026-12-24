# 解析与本地路径

本文说明 SDK 0.5 如何把 URL、NSFID 标识与版本元数据解析为交付对象和本地路径，以及路径安全、缓存布局、超时与并发约束。实现位于 `crates/nodestone-core/src/client.rs`、`protocol/url.rs`、`metadata.rs` 与 `store.rs`。

## 输入类型与规范化

`nsfid_from_input` 先裁剪首尾空白：空输入返回 `InvalidArgument`。以 `url:` 或 `sha256:` 开头的字符串按原样作为标识使用；其他字符串必须是绝对 `http` 或 `https` URL，并转换为 `url:` 后接规范化 URL 的 Base64 字节串。`sha256:` 仅在冒号后恰为 64 位十六进制字符（大小写不敏感，匹配时转小写）时被识别为直接哈希。

`normalize_url` 的规则是：拒绝含查询串或片段、userinfo、方括号 IPv6、控制字符的 URL；主机转小写并去掉一个尾点；默认端口 80/443 省略，其余端口保留并校验数值；空路径写成 `/`；逐段解码百分号转义并拒绝非法转义、NUL、`.`、`..`、控制字符、`/`、`\`；路径字节只保留 `A-Za-z0-9-_.~!*()`，其余字节以大写 `%HH` 重新编码。因此同一资源的不同书写形式会归并为同一 URL 与 NSFID。

解析只接受 URL 与 NSFID 两种输入；版本元数据不作为普通解析的输入，而是在做种规划（`seed_version`）与下载后校验（`download_files` 的 `version_metadata_ids` 与 `metadata_verification`）中把清单条目映射到本地路径。

## 解析顺序与交付类型

1. `resolve` 先查询存储中的 NSFI 索引。命中后触发一次按需清单刷新；刷新失败被忽略，再读取最新行或原行返回，避免已知缓存因网络不可用而失效。
2. 未命中时，若输入为 `sha256:` 加 64 位十六进制，则触发按需刷新并把刷新错误传播给调用方，然后重新查询。若仍无行但聚合清单的直链集合（或带内嵌原始文件的种子条目）声明了该哈希，则合成只含哈希的直接交付行。
3. 否则返回 `NotFound`。直接交付优先：`download_files` 先调用 `resolve_direct`，仅在得到 `TorrentUnavailable` 时回退到 `resolve_torrent`。`get_file` 与 `get_files` 只解析路径，不下载字节。
4. 种子解析调用 `get_torrent_internal`：必要时按需刷新清单、从内嵌、URL、磁力或已发布种子缓存取得种子并展开索引；随后按 `rel_path` 或 NSFID 匹配非填充文件。索引为负返回 `TorrentInvalid`；种子存在但未发布目标文件返回 `TorrentUnavailable`。

`fetch_files`（以及 `download_files` 中带 `orig_url` 的条目）在解析不到清单或 NSCL 条目、或按需刷新因清单不可用而失败时，会尝试把输入当作任意 HTTP(S) URL 走层级 2 直接下载：不查询声明哈希、不写入 NSCL 直链状态、不做哈希校验，目标路径取显式 `target_path` 或 `download_dir` 下的 URL 文件名。解析成功且清单声明了哈希或种子的条目保持在层级 1，后续下载失败不会降级为不校验的层级 2；`get_file`/`get_files`/`get_torrent_for_url` 的解析语义不变。

## 目标路径与安全

- 显式目标路径（`target_path` 或 `target`）非空时：绝对路径原样使用，相对路径拼接在 `download_dir` 之下；实现不对显式目标做 `safe_join` 或 `..` 清理，路径安全由调用方负责。
- 直链接收方未给目标时，依次使用直链状态中记录的 `local_path`、`safe_join(download_dir, rel_path)`，最后回退为 `download_dir` 下由来源 URL 生成的可移植文件名，或 `<torrenthash>.bin`。
- 种子文件未给目标时，先尝试 `safe_join(download_dir, rel_path)`，失败后回退到 URL 文件名或 `<torrenthash>.bin`。
- `safe_join` 要求相对路径非空、非绝对且所有组件均为普通文件名；出现 `..`、根目录、盘符或前缀即返回空并触发回退。种子解析同时拒绝不可移植的文件路径段，以及仅按 ASCII 小写折叠会冲突的路径。
- `url_file_name` 与 `make_portable_segment` 会替换非法字节、去掉结尾空格与点，并避开 Windows 保留设备名；回退文件名不会逃出下载目录。

## 版本元数据到本地路径

`seed_version` 从 `version_json` 指向的本地文件读取版本文档；`seed_dir` 为空时以该 JSON 所在目录为 `game_dir`，否则使用 `seed_dir`。`assets_dir` 与 `libraries_dir` 若显式给出则为绝对路径，否则优先使用 `game_dir/<name>`（若为目录），其次使用其同级目录 `<name>`（若为目录），最后仍取 `game_dir/<name>`。

`metadata_local_path` 的映射为：客户端文件映射到 `game_dir/<version_id>.jar`；资源对象按 URL 相对路径映射到 `assets_dir/objects/<path>`；库与本地库去掉前导 `libraries/` 后映射到 `libraries_dir/<path>`；资源索引去掉 `assets/` 后映射到 `assets_dir/<path>`。每条路径都经过 `safe_join`，无法安全映射或缺少 URL 的条目计入 `unknown`。只有文件已存在且大小匹配、并且其来源 URL 的 NSFID 能对应缓存中带种子哈希的行时，才加入做种计划；不修改已有文件。

## 缓存目录与下载目录

| 位置 | 内容与生命周期 |
| --- | --- |
| `cache_dir` | 客户端状态根目录；状态库、清单与元数据缓存、默认会话目录与种子缓存都位于 `<cache_dir>/.nodestone/` 下 |
| `download_dir` | 最终交付文件、下载中的隐藏 `.part` 文件、版本校验缓存 `.nsverify.json` |
| `session_state_path` | 覆盖默认会话恢复目录；未设置时使用 `<cache_dir>/.nodestone/session` |

`prune` 先应用当前聚合清单，再只删除 `<cache_dir>/.nodestone/torrents` 下哈希已不在已知种子集合中的 `*.torrent` 文件，不触碰其他缓存或下载目录。`cache_size` 递归统计 `<cache_dir>/.nodestone/` 的字节数，不包含 `cache_dir` 下的其他文件。

## 取消、超时与并发

所有解析、批量与下载入口接受 `CancelHandle`；取消在刷新、HTTP 连接与读取、批量迭代之间轮询，命中时返回错误码 `Cancelled`（33）。批量下载在 `fail_fast` 生效时遇到首个文件失败即返回，否则把逐项失败写入结果；成功文件在启用元数据校验时还会按 `version_metadata_ids` 与 `metadata_verification` 核对版本元数据。

`stall_timeout_seconds` 默认 30 秒，同时用作 HTTP 单次读取超时与种子停滞窗口，取值不大于 0 时关闭；`request_timeout_seconds` 默认 60 秒，`connect_timeout_seconds` 默认 10 秒，版本元数据请求使用 `metadata_timeout_seconds`（默认 15 秒）。HTTP 文件下载把总预算当作空闲限制，每次收到响应块后重新计时。

`max_parallel_torrents` 默认 8，控制单次批量下载中同时推进的种子数量；取值不大于 0 表示不限制。直链文件在批量中按解析结果串行交付，版本元数据校验与种子分组会改变实际完成顺序，但结果仍按请求顺序返回。

适用 SDK 0.5.0 · 最后核对 2026-12-22
