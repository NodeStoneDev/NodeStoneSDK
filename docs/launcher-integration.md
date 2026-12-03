# 将 SDK 集成到启动器

本指南是从预配置常量到首次成功下载的“最短可行路径”，以**本 SDK 的** API 表述。关于协议理由，请参见协议概览以及 Compass 仓库中的客户端参考实现。

## 0. 启动器随附的三项内容

| 项目 | 值 |
| --- | --- |
| 命名空间 | `minecraft` |
| 清单源 | `https://compass.nodestone.asxz.one` |
| minisign 公钥 | 由源提供（示例：`RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk`） |

在 SDK 中，这些已作为 `Provider::minecraft()` 捆绑提供。要固定你自己的源列表和密钥，请自行构建一个 `Provider`：

```cpp
Provider provider;
provider.namespace_id = "minecraft";
provider.urls         = { "https://compass.nodestone.asxz.one", "https://mirror.example.com" };
provider.minisign_keys = { "<key 1>", "<key 2>" };
```

`urls` 是有序的：每个未能通过四项检查中任意一项的源都会被放弃，转而尝试下一个。

## 1. 创建客户端

```cpp
auto client = Client::create(provider,
                             "/path/to/cache",     // .nodestone/ 存放于此
                             "/path/to/game");     // 解析后的文件落于此
```

`create()` 打开 `<cache>/.nodestone/cache/nsci.db` 下的 SQLite 缓存，创建 `<cache>/.nodestone/torrents/`，并启动 libtorrent 会话。它不访问网络。

## 2. 刷新清单

```cpp
long long revision = client->refreshManifest();
```

这会获取 `<source>/v010/minecraft/latest.json` 及其 `.minisig`，并应用四项检查，任何一项失败都会使其转到下一个源：

1. **签名**——`provider.minisign_keys` 中的某个条目验证 `latest.json.minisig`，且其 `trusted comment` 包含 `minecraft`。
2. **文件类型**——`filetype == "nscl/v0.10"`。
3. **命名空间**——`namespace == provider.namespace_id`。
4. **防回滚**——`revision >= 本地缓存的修订版本`。

成功后，它**先清理再写入**：新清单不再列出的种子哈希会从 SQLite 缓存中删除（其 `.torrent` 文件也会被移除），然后对 `nsci.raw_kv` 进行 upsert（重复条目会覆盖哈希，但保留已知的 `rel_path`/`orig_url`）。每次启动调用一次是安全的；如果查找未命中，SDK 也会按需刷新。

## 3. 获取第一个文件：`version_manifest_v2.json`

启动器请求其 Mojang URL；SDK 在内部计算 NSFID：

```cpp
std::string path = client->getFile(
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
```

对于原始文件条目，SDK 从清单中解码内联负载，依据清单哈希验证其 SHA-256，写入文件，并返回路径。此步骤**不**经过 BitTorrent 引擎，也不会在 `.nodestone/` 下留下以哈希为键的历史副本。

## 4. 解析版本并批量下载

`<version>.json` 和 `<asset_index>.json` 必须各自在该版本的任何具体文件**之前**通过 SDK 请求。请求它们正是触发大型版本种子（例如 `minecraft-1.21-full`）被获取并展开其 `file tree` 的原因；之后，`client.jar`、`libraries` 以及每个 `assets/objects` 条目都会从同一种子解析。

```cpp
// 这两个调用会展开版本种子。
std::string version_json = client->getFile(version_json_url);
std::string asset_index  = client->getFile(asset_index_url);

// 映射你需要的每个 URL，然后只下载缺失的部分。
BatchResult mapped = client->getFiles(library_and_asset_urls);
std::vector<std::string> missing;
for (auto const& [nsfid, file] : mapped.files) {
    if (!std::filesystem::exists(file.local_path))
        missing.push_back(file.orig_url);
}
BatchResult downloaded = client->fetchFiles(missing);
```

**始终使用批量调用。** 一个版本有数百到数万个 `libraries`/`assets` 文件，逐文件调用会使查找和调度成本成倍增加。`fetchFiles()` 一次性解析并下载，并按种子对文件分组，使每个种子的优先级只设置一次——仅选择你所请求的文件，其余均为 `dont_download`。不同种子之间是并行下载的（默认最多 8 个，见 `ClientOptions::max_parallel_torrents`），所以整批的墙钟时间取决于最慢的那个种子，而不是所有种子之和；进度回调也是按整批聚合上报的。

## 5. 下载如何被加速

SDK 依赖 BitTorrent 引擎原生的 Range 调度、Merkle 校验和对等节点交换——它**不**编写自己的 HTTP 下载器，也**不**启动本地代理。加速来自 Nodestone 的 libtorrent fork（[`libtorrent-patch.md`](libtorrent-patch.md)），根据客户端参考实现，它会：

1. 在加载种子时读取 `info["ns-schemes"]`（默认 `["https://"]`）和 `info["ns-mirrors"]`（主机 → 镜像前缀列表）；
2. 在构建 Web 种子请求时跳过 `info["name"]` 层级，将文件路径拆分为一级主机加子路径；
3. 将源 URL 构建为 `<scheme><host>/<escaped subpath>`，并为每个镜像前缀构建一个附加 URL 为 `<mirror_prefix>/<escaped subpath>`。

从 `file tree` 计算 NSFID 仍然只使用 `info["ns-schemes"]` 来重建官方 URL；镜像仅影响下载路径。

> **原版客户端。** 未打补丁的 BitTorrent 客户端会忽略 `info["ns-mirrors"]`。如果源运营方部署了一个无状态 307 网关，将 `/<info.name>/<host>/<subpath>` 重定向到源站（例如 `https://webseed.nodestone.asxz.one/`），则种子的顶层会携带一个指向它的 `url-list`；没有该端点就没有 `url-list`。

## 6. 缓存未命中时会发生什么

如果启动器跳过了前置的版本清单请求（例如它仅对尚未拥有的文件运行 SDK），则子文件映射不会被展开，查找会未命中。SDK 在 `resolve()` 内按顺序处理三个规定步骤：

1. **重新展开未展开的种子**——扫描 `.nodestone/torrents/` 中 `torrents_state.is_expanded = 0` 的种子，展开其 `file tree`，并再次查找。
2. **刷新 `latest.json`**——如果仍然未命中，且缓存为空或上次获取早于 `manifest_ttl_seconds`（默认 60 秒），则再次获取清单（清理过时哈希并更新 `raw_kv`）并再次查找。
3. **显式失败**——抛出携带 `orig_url`、`nsfid` 和 `local_revision` 的 `Error(NotFound)`，以便启动器决定中止或回退到普通 HTTPS。

> **不要静默回退。** 未命中意味着前置条件被跳过或本地状态不一致。吞掉错误并回退到直接 HTTPS 请求会将“协议接线错误”伪装成“网络缓慢”，日后极难调试。

## 7. 与协议参考 API 的映射

Compass 仓库中的客户端参考实现以 `nsGetTorrent`、`nsGetFile` 和 `nsGetFilesBatch` 来表述协议。本 SDK 恰好实现这三个操作；仅名称不同：

| 参考实现 | 本 SDK | C ABI |
| --- | --- | --- |
| `nsGetTorrent(latest, torrenthash, target_path)` | `getTorrent(torrenthash, target_path)` | `nodestone_client_get_torrent` |
| —（将 URL 解析到其种子） | `getTorrentForUrl(orig_url)` | `nodestone_client_get_torrent_for_url` |
| `nsGetFile(aNSFID, target_path)` | `getFile(orig_url, target_path)` | `nodestone_client_get_file` |
| `nsGetFilesBatch(nsfidList)` | `getFiles(orig_urls)`（仅映射）/ `downloadFiles(requests)` / `fetchFiles(orig_urls)`（映射 + 下载） | `nodestone_client_get_files` / `nodestone_client_download_files` / `nodestone_client_fetch_files` |

形态上有两处刻意差异，均不改变协议：

- **SDK 接受 URL，而非 NSFID。** `nsGetFile(aNSFID)` 接收已规范化的 NSFID。启动器没有 NSFID——它们有 Mojang URL——因此公共接口接受 URL 并在内部计算 `"url:" + base64(normalize(url))`。`FileRequest::nsfid` 也接受预先计算好的 `url:`/`sha256:` NSFID（如果你已有的话）。
- **批量被拆分为解析和下载。** 参考签名返回 `Map<NSFID, LocalFilePath>`；本 SDK 可以在不触及网络的情况下做到这一点（`getFiles`），或一次性解析并下载（`fetchFiles`）。拆分它们使启动器可以先映射数百个路径，然后再仅下载缺失的部分，这恰是参考流程所需要的。

`DeliveryResult` 一一对应：`DeliveryResult::Torrent(torrent_meta)` 对应 `DeliveryResult::makeTorrent(...)`（`kind() == Kind::Torrent`），`DeliveryResult::DirectFile(local_path)` 对应 `DeliveryResult::makeDirectFile(...)`（`kind() == Kind::DirectFile`）。

## 8. 自检清单

- [ ] 至少一个源可达，且其签名和命名空间检查通过
- [ ] 获取 `latest.json` 后，不在 `assets.torrents` 中的种子哈希被清理
- [ ] `revision` 严格防回滚；切换源绝不会降低它
- [ ] 在下载某版本的文件之前，该版本的 `<version>.json` 和 `<asset_index>.json` 已通过 SDK 请求
- [ ] 种子文件落盘和 `file tree` 展开在同一事务中完成
- [ ] 交给 SDK 的 URL 是 Mojang 的原始 URL，绝不是镜像 URL
- [ ] 使用批量调用，按 `torrenthash` 分组
- [ ] 引擎的 Web 种子路径构建器读取 `info["ns-schemes"]` 和 `info["ns-mirrors"]` 并跳过 `info["name"]` 层级
- [ ] 未命中路径有日志和错误码，且不静默回退

第 1–3 项和第 6–9 项由 SDK 强制执行并由端到端测试覆盖；第 4–5 项是启动器的责任（第 4 项是启动器最可能出错的地方，因此在你自己的集成测试中断言它）。