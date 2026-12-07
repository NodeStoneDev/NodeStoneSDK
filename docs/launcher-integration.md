# 将 SDK 集成到启动器

本指南是从预配置常量到首次成功下载的“最短可行路径”，以**本 SDK 的** API 表述。关于协议理由，请参见协议概览以及 Compass 仓库中的客户端参考实现。

## 0. 启动器随附的三项内容

| 项目 | 值 |
| --- | --- |
| 命名空间 | `minecraft` |
| 清单源 | `https://compass.nodest.one` |
| minisign 公钥 | 由源提供（示例：`RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk`） |

在 SDK 中，这些已作为 `Provider::minecraft()` 捆绑提供。要固定你自己的源列表和密钥，请自行构建一个 `Provider`：

```cpp
Provider provider;
provider.namespace_id = "minecraft";
provider.urls         = { "https://compass.nodest.one", "https://mirror.example.com" };
provider.minisign_keys = { "<key 1>", "<key 2>" };
```

`urls` 是有序的：每个未能通过清单检查（见第 2 节）的源都会被放弃，转而尝试下一个。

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

这会获取 `<source>/v011/minecraft/latest.json` 及其 `.minisig`，并应用下面的检查，任何一项失败都会使其转到下一个源：

1. **签名**——先验签，再解析，顺序不可颠倒。`latest.json.minisig` 必须是 `ED` 形式（minisign 的默认：Ed25519 over BLAKE2b-512 预哈希）；旧的 `Ed` 形式只有把 `provider.allow_legacy_signatures` 打开才接受。签名里的 keynum 必须命中 `provider.minisign_keys` 中的某一把，`trusted comment` 必须点名 `minecraft`，覆盖 `trusted comment` 的 `global_sig` 必须存在且通过。
2. **文件类型**——`filetype == "nscl/v0.11"`。裸的 `"nscl"` 仍被接受，按 v0.10 的内联形状解析，供过渡期的旧文档使用。
3. **命名空间**——`namespace == provider.namespace_id`。
4. **防回滚**——`revision >= 本地缓存的修订版本`。
5. **结构**——`assets.direct_file` 必须存在：空对象 `{}` 是“没有直接文件”的显式写法，省略这个键则判无效（`assets.torrents` 可省略，缺席与 `{}` 等价）。同一个哈希同时出现在两个容器里、`delivery` 里出现未知成员、`integrated` 与 `url`/`magnetic` 并存、`magnetic` 出现在直接文件条目里，都判该清单无效。

v0.11 把入口索引（`NSFID → 哈希`）移出了清单：`latest.json` 里只有 `"nsci": "sha256:<64 位小写十六进制>"`，指向一份 `{"raw_kv": {...}}` 文档，而这份文档以真身发布在 `assets.direct_file` 中同名 SHA-256 的条目下，由 `integrated`（Base64 内联）或 `url` 交付。SDK 在清单通过上面五项检查之后取回它，核对整份文件的 SHA-256 与指针一致，再缓存其中的 `raw_kv`。这一步失败（取不到、哈希不符、`nsci` 不是小写 64 位十六进制、指针指向的 SHA 不在 `assets.direct_file` 里）同样等于清单不可用，继续试下一个源——否则会出现一份“已验证但没有映射”的清单。

成功后，它**先清理再写入**：新清单不再列出的种子哈希会从 SQLite 缓存中删除（其 `.torrent` 文件也会被移除），不再被引用的直接文件记账也一并清掉（磁盘上的载荷本身保留），然后把新的 `raw_kv` 合并进映射（重复条目会覆盖哈希，但保留已知的 `rel_path`/`orig_url`）。注册了多个 Provider 时，清理以**所有** Provider 引用的并集为准——只被 A 列出的种子不会因为 B 不列它而被删（见第 9 节）。每次启动调用一次是安全的；如果查找未命中，SDK 也会按需刷新。

## 3. 获取第一个文件：`version_manifest_v2.json`

启动器请求其 Mojang URL；SDK 在内部计算 NSFID：

```cpp
std::string path = client->getFile(
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
```

对于直接文件条目，SDK 按 `assets.direct_file` 里该 SHA-256 的 `delivery` 交付：`integrated` 是 Base64 内联载荷，`url` 是一组直链——直链允许带查询串，签名链接正是这么用的，代价是它们不可能成为 `url:` NSFID。无论走哪条路，写完文件后都用整份文件的 SHA-256 复核磁盘上的结果，不符就删掉文件并抛 `Error(IntegrityFailure)`，然后返回路径；磁盘上已有一份哈希正确的副本时直接复用，不联网。

`url` 交付遇到 401/403/404/410 会先刷新一次 `latest.json` 再重试一轮（签名链接通常就过期在这几个状态上），**只重试一次**。第二次仍失败则抛 `Error(DownloadFailed)`，message 里带每个候选 URL 的失败原因。

此步骤**不**经过 BitTorrent 引擎，也不会在 `.nodestone/` 下留下以哈希为键的历史副本。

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

这里有两个互不相干的转义器，不要把它们的输出当成同一个东西。NSFID 一侧按 NCP-URL 规范化（v0.11 起的字面集合是 `A-Za-z0-9 - _ . ~ ! * ( )`，其余字节按**大写** `%HH` 编码），它只负责路径与文件名的规范化，不改变投递方式；fork 一侧在构建 Web 种子请求时用的是 libtorrent 自己的 `escape_path()`。同一份 URL 在两侧的字面结果因此不保证逐字节相同。

带 Query String 或 Fragment 的 URL 不能作为 NSFID 标识：NCP-URL 只覆盖 scheme、host 与 path。这类文件要发布成种子，或发布成 `assets.direct_file` 里的直接文件——两条路都允许，按运营需要任选其一。

> **原版客户端。** 未打补丁的 BitTorrent 客户端会忽略 `info["ns-mirrors"]`。如果源运营方部署了一个无状态 307 网关，将 `/<info.name>/<host>/<subpath>` 重定向到源站（例如 `https://webseed.nodest.one/`），则种子的顶层会携带一个指向它的 `url-list`；没有该端点就没有 `url-list`。

## 6. 缓存未命中时会发生什么

如果启动器跳过了前置的版本清单请求（例如它仅对尚未拥有的文件运行 SDK），则子文件映射不会被展开，查找会未命中。SDK 在 `resolve()` 内按顺序处理三个规定步骤：

1. **重新展开未展开的种子**——扫描 `.nodestone/torrents/` 中 `torrents_state.is_expanded = 0` 的种子，展开其 `file tree`，并再次查找。
2. **刷新 `latest.json`**——如果仍然未命中，且缓存为空或上次获取早于 `manifest_ttl_seconds`（默认 60 秒），则再次获取清单，连同它 `nsci` 指向的索引文档一起（清理过时哈希并更新 `raw_kv`），再查找一次。
3. **显式失败**——抛出携带 `orig_url`、`nsfid` 和 `local_revision` 的 `Error(NotFound)`，以便启动器决定中止或回退到普通 HTTPS。

直接文件不走这三步：清单里查到某个 `sha256:` 之后，SDK 先看磁盘上有没有该哈希的已知副本，有且哈希对就直接返回路径，没有才按 `delivery` 去取（见第 3 节）。对直接文件来说，“缓存命中”的意思是“文件在、哈希对”，与 `manifest_ttl_seconds` 无关。

> **不要静默回退。** 未命中意味着前置条件被跳过或本地状态不一致。吞掉错误并回退到直接 HTTPS 请求会将“协议接线错误”伪装成“网络缓慢”，日后极难调试。

## 7. 上传带宽与每日上传上限

做种的启动器需要同时管住“多快传”和“一天最多传多少”。两者都由 SDK 执行，启动器只需在设置变化时下发一次：

```cpp
UploadLimits limits;
limits.rate_limit   = 512 * 1024;   // 字节/秒；0 = 不限速
limits.daily_limit  = 5ull << 30;   // 字节/UTC 日；0 = 每日不限
client->setUploadLimits(limits);

std::int64_t used      = client->uploadedToday();       // 今日已上传字节数
std::int64_t remaining = client->remainingDailyUpload(); // -1 = 没有每日上限
```

- 也可以在创建时通过 `ClientOptions::upload_limits` 直接给出，省掉一次额外调用；之后随时可用 `setUploadLimits()` 调整，**正在做种时也安全**。
- `rate_limit` 直接作用于 libtorrent 会话，覆盖该客户端加载的所有种子。
- `daily_limit` 由 SDK 自行计量（libtorrent 没有这个能力）：按 **UTC 日期** 归零，跨重启保留（计数写在 `<cache>/.nodestone/session/upload-usage.txt`，`session_state_path` 非空时写到那个目录下），每个种子按 `total_upload` 的增量累加，因此重复添加/移除种子也不会重复计数。
- 当日额度用尽后，会话**不会断开连接**：种子仍在会话里、Tracker 与 Peer 仍在线、重新校验照常进行，但上传被压到几乎为零（`upload_rate_limit = 1` B/s）。启动器调大 `daily_limit` 或跨过 UTC 零点后自动恢复。
- 计量挂在推进下载的路径上：`downloadFiles()` / `fetchFiles()` 每次上报进度都会顺带采样一次，另在 `shutdown()` / 引擎停止时补采一次，启动器无需自己开定时器。`uploadedToday()` 只读取上一次采样值，不做采样——只做种、不跑下载循环的守护进程，这个数字要到进程收尾时才更新。
- 界面上的“今日已用 3.2 GiB / 5 GiB”直接用 `uploadedToday()` 与 `remainingDailyUpload()` 即可，不要自己再统计一遍——两套计数器一定会漂移。

## 8. 把下载过的内容重新做种

下载器和做种器常常是同一个客户端：一个版本下载完，顺手继续传给别的玩家。这里有一个容易踩空的地方——**下载布局和做种布局是两套规则**，而它们只在“做种的根目录就是下载目录本身”时才重合。

- **下载布局**：`downloadFiles()` 把种子里的每个文件改名为 `<download_dir>/<host>/<sub/path>`（种子文件树中最外层的那一段被丢掉），单文件种子直接落成 `<download_dir>/<name>`。
- **做种布局**：`seedTorrent()` 按种子文件树给每个文件重新算路径，并且会切掉每个路径的第一段（通常是目录形式的种子名）。因此它期望的根目录是下载目录**本身**，而不是 `<download_dir>/<name>` 这种多一层的目录。

把下载目录原样传给 `seedTorrent()` 的 `content_path` 正好满足这个条件；换成任何“看起来更像”的父目录，所有目标路径都会指向不存在的文件，而 libtorrent 不会因此报错——种子会安静地停在 `progress == 0`。

`planSeed()` / `seedDownloaded()` 把这条规则固化进 SDK，调用方不必自己拼路径：

```cpp
SeedPlan plan = client->planSeed(hash);   // 只读缓存里的 .torrent，不建会话
if (!plan.complete()) {
    // plan.missing / plan.size_mismatch 是要显示给用户的诊断信息
}
std::string seeded = client->seedDownloaded(hash);  // 用同一个客户端做种
```

- `planSeed()` 把缓存 `.torrent` 的文件树按下载布局展开：每个文件给出**期望**落点（`files[i].expected_path`）、实际大小（`actual_size`，`-1` 表示磁盘上没有这个文件）以及是否匹配；`missing` / `size_mismatch` 是文件索引列表。没有缓存的 `.torrent` 时抛 `Error(NotFound)`——这说明该哈希从未下载过，不是布局问题。
- `seedDownloaded()` 就是 `planSeed()` + `seedTorrent(torrent_file, {}, plan.content_path)`，并根据单文件/多文件自动选好根目录。
- 两者都不读取文件内容、也不触发校验：真正的重哈希仍由加入会话后的第一次 recheck 完成，`seedStatus()` 会看到 `checking` → `seeding`。
- 文件缺失或大小不对时 `seedDownloaded()` 不会失败：种子照常加入，libtorrent 会去补缺失的分片，状态停在 `downloading`。想要“要么完整要么不做”，调用前先看 `planSeed().complete()`。

C ABI 对应 `nodestone_client_plan_seed()` / `nodestone_seed_plan_free()` / `nodestone_client_seed_downloaded()`，见 `docs/c-api.md`。

## 9. 与协议参考 API 的映射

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

v0.11 之后 `raw_kv` 位于清单之外的独立文档里（`nsci` 指针所指），因此 `nsGetFile(aNSFID)` 在本 SDK 里的实际步骤是：先经 `raw_kv` 把 NSFID 映射到哈希，再看这个哈希落在 `assets.torrents` 还是 `assets.direct_file`——前者给 `Kind::Torrent`，后者给 `Kind::DirectFile`。同一个条目在跨修订版本时于两个容器之间搬家，启动器不需要改代码，只有拿到的 `DeliveryResult` 种类会跟着变。

## 10. 一个客户端，多个 Provider

一个启动器常常要同时服务几个互不相关的命名空间（官方 `minecraft`、自建整合包源、第三方镜像）。不要为每个 Provider 各开一个 `Client`：每个实例都会启动自己的 libtorrent 会话、自己的数据库连接和自己的 DHT 状态。一个客户端可以承载任意多个 Provider：

```cpp
Provider official = Provider::minecraft();
Provider selfhosted;
selfhosted.namespace_id  = "my-pack";
selfhosted.urls          = { "https://pack.example.com" };
selfhosted.minisign_keys = { "<my-pack key>" };

auto client = Client::create(std::vector<Provider>{official, selfhosted},
                             "/path/to/cache", "/path/to/game");

client->addProvider(another);              // 也可以运行时追加
for (Provider const& p : client->providers()) { /* 按解析顺序 */ }
long long minecraft_rev = client->providerRevision("minecraft");  // 无缓存时 -1
```

规则：

- **顺序即优先级。** `providers()` 返回的顺序就是 URL 解析的顺序：某个 `url:` NSFID 在哪个命名空间的 `raw_kv` 里先命中，就用那个命名空间。两个命名空间发布同一个 URL 时以靠前的为准。
- **信任根互不串用。** 每个 Provider 有自己的 `minisign_keys`，清单的命名空间又必须与 `namespace_id` 一致，因此一个源无法冒充另一个命名空间的清单。
- **刷新互不连累。** `refreshManifest()` 逐个刷新，返回所有命名空间的最高修订号；某个源不可达只影响它自己，其余命名空间继续工作；只有当**所有** Provider 都没有可用清单时才抛错。`providerRevision()` 给出单个命名空间的本地版本，适合在设置页里逐个显示。唯一的例外是回滚：某个源给出更低的修订号、而这一轮没有任何命名空间刷新成功时，即使旧清单仍可用，`refreshManifest()` 也抛 `Error(RevisionRollback)`——回滚是拒绝，不是故障，静默沿用旧缓存会让一个倒退的镜像永远藏起来。
- **`addProvider()` 之后**该命名空间的磁盘缓存立即可用，网络刷新要等到下一次 `refreshManifest()`。
- 命名空间必须唯一，重复注册同一命名空间会抛 `Error(InvalidArgument)`。
- 清理（`prune()` 与刷新后的自动清理）以**所有** Provider 的并集为准：只被 A 引用的种子不会因为 B 的清单不列它而被删。

## 11. 自检清单

- [ ] 至少一个源可达，且其签名和命名空间检查通过
- [ ] 获取 `latest.json` 后，不在 `assets.torrents` 中的种子哈希被清理
- [ ] `revision` 严格防回滚；切换源绝不会降低它
- [ ] 在下载某版本的文件之前，该版本的 `<version>.json` 和 `<asset_index>.json` 已通过 SDK 请求
- [ ] 种子文件落盘和 `file tree` 展开在同一事务中完成
- [ ] 交给 SDK 的 URL 是 Mojang 的原始 URL，绝不是镜像 URL
- [ ] 使用批量调用，按 `torrenthash` 分组
- [ ] 引擎的 Web 种子路径构建器读取 `info["ns-schemes"]` 和 `info["ns-mirrors"]` 并跳过 `info["name"]` 层级
- [ ] 未命中路径有日志和错误码，且不静默回退
- [ ] 做种前已调用 `setUploadLimits()`（或通过 `ClientOptions::upload_limits` 传入），并把 `uploadedToday()` / `remainingDailyUpload()` 直接显示给用户
- [ ] 只有一个客户端实例：`Client::create(std::vector<Provider>)` 承载所有命名空间，不要为每个 Provider 各开一个客户端（那样每个实例都会启动一个小型 libtorrent 会话）
- [ ] 重新做种前先看 `planSeed()`：缺失或大小不符的文件要么补齐、要么明确告诉用户，不要指望 `seedDownloaded()` 替你判断完整性

第 1–3 项和第 6–9 项由 SDK 强制执行并由端到端测试覆盖；第 4–5 项是启动器的责任（第 4 项是启动器最可能出错的地方，因此在你自己的集成测试中断言它）。第 10–11 项的能力由 SDK 提供（额度执行、多 Provider），开关在启动器手里：不调 `setUploadLimits()` 就没有上限，不用 `create(std::vector<Provider>)` 就没有多命名空间。