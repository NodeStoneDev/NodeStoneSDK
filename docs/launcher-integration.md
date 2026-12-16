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

这三项连同后面所有的默认值都能被覆盖，覆盖入口汇总在第 14 节。

## 1. 创建客户端

```cpp
auto client = Client::create(provider,
                             "/path/to/cache",     // .nodestone/ 存放于此
                             "/path/to/game");     // 解析后的文件落于此

// 需要调默认值时，第四个参数是完整的 ClientOptions（第 14 节有逐项说明）：
auto tuned = Client::create(provider, cache, game, options);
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

成功后，它**先清理再写入**：新清单不再列出的种子哈希会从 SQLite 缓存中删除（其 `.torrent` 文件也会被移除），不再被引用的直接文件记账也一并清掉（磁盘上的载荷本身保留），然后把新的 `raw_kv` 合并进映射（重复条目会覆盖哈希，但保留已知的 `rel_path`/`orig_url`）。注册了多个 Provider 时，清理以**所有** Provider 引用的并集为准——只被 A 列出的种子不会因为 B 不列它而被删（见第 11 节）。每次启动调用一次是安全的；如果查找未命中，SDK 也会按需刷新。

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

第四件事在 0.4.0 补上：**一个源不交付数据时换掉它**。libtorrent 的请求超时只作用于 BT 对等体，`web_peer_connection` 从不查它，所以一个接上 TCP 却不发字节的源会一直占着 `max_web_seed_connections` 的槽位。fork 现在按“逐源字节进展”判断：`web_seed_stall_timeout_seconds`（默认 15 秒）内没交付到 `web_seed_stall_rate_bytes`（默认 1 字节）就把这个源降到候选队列后面（`web_seed_dwell_seconds`，默认 8 秒内先试别的），降级累计到 `web_seed_stall_limit`（默认 24 次）才不再连它。判停滞只认载荷字节，所以慢但在出数据的源不会被动；被换掉的源也没有消失，下一轮仍会被试用。四个值都能在线改，语义见 [`c-api.md`](c-api.md)「Web 种子的切换成本」，fork 侧的实现见 [`libtorrent-patch.md`](libtorrent-patch.md)「切换成本」。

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

## 7. 路径与编码
全部字符串是 UTF-8。Windows 上 SDK 内部会转成宽字符再调系统 API，调用方不要自己转。默认落点是 `<download_dir>/<原始主机名>/<子路径>`，这样两个主机发布相同子路径也不会在磁盘上冲突。

自己填 `target_path` 时必须是**规范化**路径：不得含 `..`，不得是相对路径。引擎不解 `..`，带上去的表现是文件下完了但对不上，做种时永远重新校验。

## 8. 上传带宽与每日上传上限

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

## 9. 做种
```cpp
client->seedTorrent(torrent_file, /*save_path=*/{}, /*content_path=*/download_dir);
while (running) client->serviceSeed(hash, /*run_for_ms=*/1000);
```

`serviceSeed()` 必须被循环调用才会推进上传；`seedStatus()` 只读状态、不推进。完整契约见 [`seeding.md`](seeding.md)。

### 把下载过的内容重新做种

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

## 10. 与协议参考 API 的映射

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

表里三行之外的能力都不属于协议参考 API，而是本 SDK 的扩展：配置（`setOptions` / `optionsJson`）、上传配额、多 Provider、额外校验、按版本做种。它们各自的签名与语义见 [`c-api.md`](c-api.md) 与 [`client-guide.md`](client-guide.md)。

## 11. 一个客户端，多个 Provider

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

## 12. 额外校验：对照官方元数据

前面各节的信任链止于“源码作者签过这份清单”。0.4.0 可以再加一道：把下载结果与 Mojang / BMCLAPI 发布的版本元数据里的 SHA-1 对照。它防的不是源站被攻破，而是**清单里混进了不该有的字节**——一个整合包源把某个 library JAR 换成了自己的版本，种子里的 Merkle 树完全正确，只有官方的 SHA-1 能发现。

```cpp
ClientOptions options;
options.metadata_verification = MetadataVerification::Auto;   // 默认就是 Auto
options.version_metadata_ids  = { "1.21.4" };                 // version 清单里的 id
client->setOptions(options);                                  // 或建客户端时直接给

BatchResult result = client->downloadFiles(requests, on_progress, cancel,
                                           { "1.21.4" });     // 第四个参数：本次追加的 id
printf("通过 %d，无法校验 %d，失败 %zu\n",
       result.files_verified, result.files_unverifiable, result.failures.size());
```

- 三种模式：`Mojang`（只用官方元数据主机）、`Bmclapi`（只用 BMCLAPI，中国大陆更稳）、`Auto`（先 Mojang、失败再 BMCLAPI）。`metadata_base_url` 非空时**只**用它，其余隐含主机全部让位——自建镜像走这里。
- **不额外下载任何文件。** 校验发生在字节落盘之后：取元数据里描述该 URL 的 SHA-1，与本地算出的 SHA-1 比较。磁盘上原有的文件同样会被校验，所以升级后第一次跑会把旧文件也过一遍。
- **不符就删。** 哈希不符时删掉文件、记进 `failures`（`ErrorCode::IntegrityFailure`）；`fail_fast = true`（默认）直接抛 `Error(IntegrityFailure)`，设成 `false` 则整批跑完再一起报。
- **元数据没描述的文件不算失败**，计进 `files_unverifiable` 并照常接受。官方元数据只描述与版本相关的东西，第三方文件本来就不在里面。
- 开着校验却没给 id 时，SDK 只记一条警告（`extra verification is enabled but no version id was given; files are checked against the torrent only`）然后什么也不做——别指望“打开开关就自动挑版本”。
- 首次校验通过后会在 `<download_dir>/.nsverify.json` 缓存路径、大小、mtime 与 SHA-1，文件未变时后续不重复哈希；不提供 `version_metadata_ids` 时即使默认 `Auto` 也不执行额外校验。

## 13. 按版本做种

启动器想把自己装好的版本贡献回去时，不需要自己遍历 `.torrent`：给 SDK 那份版本文档，它把整批种子加进会话，并在**原地**做种——不复制、不硬链接、不额外占磁盘。

```cpp
SeedVersionOptions options;
options.version_json = "/data/mc/versions/1.21.4/1.21.4.json";
options.seed_dir     = "";      // 空 = 用 version JSON 的父目录
options.fetch_missing_metadata = true;   // 缺 assets/indexes/*.json 时允许取一次

SeedVersionResult seeded = client->seedVersion(options);
printf("%s：%zu 个种子、%zu 个文件做种，缺 %zu、未知 %zu\n",
       seeded.version_id.c_str(), seeded.torrents_added, seeded.files_seeded,
       seeded.files_missing, seeded.files_unknown);

/* 之后按守护进程循环推进它们，一次一个也行，一次一批也行 */
for (std::string const& hash : seeded.torrent_hashes) {
    SeedStatus status = client->serviceSeed(hash, 1000);
    if (status.state == "seeding") { /* 已被校验、正在对外供数据 */ }
}
```

- `assets` / `libraries` 两个目录默认从版本目录推出来：先看版本目录下的同名子目录，再看版本目录旁边的同名目录（Minecraft 的标准布局里它们与 `versions/` 平级）。布局不标准就显式给 `assets_dir` / `libraries_dir`——`SeedVersionOptions` 只有 `version_json` / `seed_dir` / `assets_dir` / `libraries_dir` / `fetch_missing_metadata` 这五个字段。
- 交给引擎的每个文件目标都是**相对 `save_path`** 的路径（`save_path` 由三个根目录的公共前缀算出），引擎按 `save_path` 解析、不看进程 CWD，所以从哪个工作目录调 `seedVersion()` 都不影响结果。
- 只对**磁盘上存在且是普通文件、大小与版本文档/资源索引一致**的文件做种：不满足的标成 `dont_download` 并计入 `files_missing`，所以“装了一半的版本”也能立刻开始做种，缺的部分或大小异常的条目不会让校验失败，也不会被修复或下载。
- 原生库（natives）不需要单独指定目录：版本文档给它们的 URL 就是 Maven 布局，`libraries_dir` 下的同一个 jar 既用于加载也用于做种；解压出来的 DLL 不在清单里，SDK 不会去广告它们。
- 单个种子加不进去只记日志，不影响其余；用 `torrents_added` 与 `torrent_hash_count` 判断“是不是都进去了”。
- 错误契约：`version_json` 为空、文件不存在或版本文档读不出来，抛 `Error(InvalidArgument)`（**不会**抛 `ParseError`）；清单发布不了这个版本的任何文件时抛 `Error(MetadataUnavailable)`（44，`torrents_added == 0 && files_seeded == 0`）。后者不再表现为「返回一堆 0」——启动器要把它和「本来就装完了、没有可做种的文件」区分开：前者提示用户换源或换版本，后者是正常结果。
- C ABI 对应的是 `nodestone_client_seed_version()`，它只暴露 `version_json` / `seed_dir` / `fetch_missing_metadata` 三个参数，其余取默认。

## 14. 默认常量与覆盖方式

SDK 里每一处“官方地址”都能被覆盖，区别只在覆盖的入口。启动器要换源、要自建镜像、要做灰度，都走这张表：

| 常量 / 默认 | 值 | 怎么覆盖 |
| --- | --- | --- |
| 清单源 `https://compass.nodest.one` | 官方源（`defaults::kCompassSourceUrl`） | 构造自己的 `Provider`：`provider.urls = { "https://your-mirror" }`。`Provider::minecraft()` 读的是 `defaults.h` 的常量，那是编译期值——运行时要换成你自己的 `Provider` |
| 命名空间 `minecraft` | 官方命名空间 | `Provider::namespace_id`；一个客户端可以同时挂多个命名空间 |
| minisign 公钥 | 官方源那把 | `Provider::minisign_keys`（每个 Provider 各自一组，互不串用） |
| 元数据主机 `https://piston-meta.mojang.com` | Mojang | `ClientOptions::metadata_base_url`（非空即独占）或 `metadata_verification = Bmclapi` 换到 `https://bmclapi2.bangbang93.com` |
| Web 种子连接数 32 | 每种子 | `ClientOptions::max_web_seed_connections`（`0` = 用默认值）；C 侧 `NodestoneOptions::max_web_seed_connections` |
| 切换成本 15 秒 / 1 字节 / 8 秒 / 24 次 | 见 [`c-api.md`](c-api.md)「Web 种子的切换成本」 | `web_seed_stall_timeout_seconds` / `web_seed_stall_rate_bytes` / `web_seed_dwell_seconds` / `web_seed_stall_limit`，四个都能在线改 |
| 停滞窗口 30 秒、并发 8 个种子 | 批次行为 | `stall_timeout_seconds`（`0` = 关）、`max_parallel_torrents`（`<= 0` = 不限） |
| 监听端口 6881–6891、会话目录 `<cache>/.nodestone/session` | 会话 | 只在创建时生效：`listen_port_start` / `listen_port_end` / `session_state_path`，运行中改会抛 `InvalidArgument` |
| 上传配额（速率 / 每日） | 都无限 | `ClientOptions::upload_limits`、`setUploadLimits()`；见第 8 节 |
| 用户代理 `NodestoneSDK/<版本>` | — | `ClientOptions::user_agent` |
| 清单 TTL 60 秒、连接 10 秒 / 请求 60 秒、清单与种子 32 MiB | HTTP | `manifest_ttl_seconds`、`connect_timeout_seconds`、`request_timeout_seconds`、`max_manifest_bytes`、`max_torrent_bytes` |

三件事顺带说明：

- `include/nodestone/defaults.h` 里那些 `inline constexpr char[]` 是 SDK 自己的**唯一写入点**：`Provider::minecraft()` 的清单源、`metadata_base_url` 为空时选中的元数据主机都来自这里。你自己写的代码不要 include 这个头文件去取字面量——C ABI 提供了两个函数 `nodestone_default_compass_url()` / `nodestone_default_metadata_base_url()`（返回静态存储，**不要 free**），绑定层用它避免每种语言各抄一份字面量。要改运行时行为仍然走客户端选项，不要改头文件——那需要重编 SDK。
- 在线改设置：`client->setOptions()` 接受完整的 `ClientOptions`，你没赋值的字段会取默认值而不是保持现值；只想动一个旋钮就先用 `options()` 取当前值。C ABI 的 `nodestone_client_set_options()` 是补丁式的（`0` / `NULL` = 不动），设置页用那个更方便。哪些字段能在线改、哪些不能，见 [`c-api.md`](c-api.md)「运行时配置」。
- `nodestone_client_options_json()`（C ABI）能把当前生效的全部设置读成一串 JSON，适合直接塞进日志或错误报告；C++ 侧没有等价物。

## 15. 自检清单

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
- [ ] 需要对整合包做防篡改时，`metadata_verification` 与 `version_metadata_ids` 成对给出，并把 `files_verified` / `files_unverifiable` 显示出来（否则“校验通过”和“什么都没校验”在界面上长得一样）
- [ ] 按版本做种用 `seedVersion()`，不自己遍历 `.torrent`；做种目录就是安装目录，先确认 `files_missing` 不是异常值
- [ ] 设置页的每个旋钮都走 `setOptions()` / `nodestone_client_set_options()`，并且知道哪四个字段必须重建客户端（端口与会话目录相关的那些）

第 1–3 项和第 6–9 项由 SDK 强制执行并由端到端测试覆盖；第 4–5 项是启动器的责任（第 4 项是启动器最可能出错的地方，因此在你自己的集成测试中断言它）。第 10–11 项的能力由 SDK 提供（额度执行、多 Provider），开关在启动器手里：不调 `setUploadLimits()` 就没有上限，不用 `create(std::vector<Provider>)` 就没有多命名空间。第 12–14 项同样是开关式的：不开就什么都不发生，开了就要有地方显示结果。
