# 将 SDK 集成到启动器

从常量到首次成功下载的最短路径。协议细节见 [`design/manifest.md`](design/manifest.md)，完整接口见 [`c-api.md`](c-api.md)。

## 1. 启动器只需记住三个常量

| 项目 | 值 |
| --- | --- |
| 命名空间 | `minecraft` |
| 清单源 | `https://compass.nodest.one` |
| minisign 公钥 | `RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk` |

这三个值已由 `Provider::minecraft()` 内置。要加自建镜像或换密钥才需要自己构造 `Provider`：

```cpp
Provider provider = Provider::minecraft();
provider.urls.push_back("https://mirror.example.com");  // 按顺序回退
```

## 2. 创建客户端

```cpp
auto client = Client::create(provider,
                             "/path/to/cache",   // .nodestone/ 存放于此
                             "/path/to/game");   // 解析出的文件落于此
```

两个目录不存在时由 `create()` 创建；缓存布局是 `<cache>/.nodestone/`。`create()` 只打开本地缓存并启动引擎，**不联网**。

## 3. 取第一个文件

```cpp
std::string path = client->getFile(
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
```

传的是 Mojang 原始 URL。`getFile()` 查映射、取回、按整份文件的 SHA-256 复核后返回本地路径；磁盘上已有哈希正确的副本时直接复用，不联网。

## 4. 解析版本并批量下载

在要该版本的任何文件之前，**先经 SDK 请求 `<version>.json` 和 `<asset_index>.json`**。请求它们才会展开这个版本的种子，之后 `client.jar`、`libraries` 和每个 `assets/objects` 条目才能解析出来。

这两个地址都从清单里解析：版本 json 是 `version_manifest_v2.json` 里的 `versions[i].url`，资源索引是版本 json 里的 `assetIndex.url`，形如 `https://piston-meta.mojang.com/v1/packages/<sha1>/<id>.json`。

```cpp
client->getFile(version_json_url);
client->getFile(asset_index_url);

BatchResult mapped = client->getFiles(library_and_asset_urls);
std::vector<std::string> missing;
for (auto const& [nsfid, file] : mapped.files) {
    if (!std::filesystem::exists(file.local_path))
        missing.push_back(file.orig_url);
}
BatchResult got = client->fetchFiles(missing);
```

**始终用批量调用。** 一个版本有数百到数万个文件，逐文件调用会让查找与调度成本成倍增长。`fetchFiles()` 按种子分组，每个种子只设一次优先级，不同种子并行下载——整批的墙钟时间取决于最慢的那个种子，而不是所有种子之和。`target_path` 可选；不填时落点由 URL 推出（见第 6 节）。

## 5. 错误处理

所有失败都抛 `Error`，带 `code()`、`message()`、`orig_url()`、`nsfid()`、`local_revision()`。错误码是判断依据，`message()` 只写日志。

| 错误码 | 值 | 常见原因 | 建议动作 |
| --- | --- | --- | --- |
| `NotFound` | 20 | 没先请求该版本的 `version.json` / `asset_index.json` | 补上前置请求后重试，**不要**直接降级 |
| `SourceUnreachable` | 10 | 清单源连不上（DNS、TLS、超时） | 提示网络问题，可等下次刷新 |
| `NoUsableSource` | 12 | 所有源都返回了不可用的清单 | 同上，并检查源列表是否过期 |
| `ManifestRejected` | 11 | 清单结构不合法 | 报告给源运营方，不要重试 |
| `SignatureFailure` | 41 | 签名、受信注释或密钥不匹配 | 视为攻击或配错密钥，不要回退到 HTTP |
| `IntegrityFailure` | 14 | 下载结果哈希与清单不符 | 删掉该文件重下一次 |
| `DownloadFailed` | 32 | 整批里某个文件的所有来源都失败 | 看 `BatchResult::failures` 定位具体 URL |
| `StorageFailure` | 40 | 磁盘满、权限、路径过长 | 提示用户清理或换目录 |

`NotFound` 几乎总是接入顺序错，不是网络问题。**任何情况下都不要静默回退到普通 HTTPS 下载**：回退会把校验、签名和加速一起丢掉，而且用户无从察觉。

批量下载的失败不抛异常，装在 `BatchResult::failures`（`std::map<std::string, ErrorCode>`）里，按 NSFID 索引；`fail_fast` 打开时才会在第一个失败处抛 `DownloadFailed`。

## 6. 路径与编码

全部字符串是 UTF-8。Windows 上 SDK 内部会转成宽字符再调系统 API，调用方不要自己转。默认落点是 `<download_dir>/<原始主机名>/<子路径>`，这样两个主机发布相同子路径也不会在磁盘上冲突。

自己填 `target_path` 时必须是**规范化**路径：不得含 `..`，不得是相对路径。引擎不解 `..`，带上去的表现是文件下完了但对不上，做种时永远重新校验。

## 7. 做种

```cpp
client->seedTorrent(torrent_file, /*save_path=*/{}, /*content_path=*/download_dir);
while (running) client->serviceSeed(hash, /*run_for_ms=*/1000);
```

`serviceSeed()` 必须被循环调用才会推进上传；`seedStatus()` 只读状态、不推进。完整契约见 [`seeding.md`](seeding.md)。

## 8. 线程模型与生命周期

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

## 9. 把下载过的内容重新做种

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

- 一个 `Client` 一个工作线程即可；批量调用内部会串行化，不需要额外加锁。
- 进度回调与日志回调在调用线程上执行，**不要在回调里再调 `Client`**。
- `downloadFiles()` 在其调用线程上轮询整批，是阻塞调用，请放到后台线程。
- 退出前调 `shutdown()`，它会确定性地刷盘会话状态。
- `close` / `Dispose` 幂等，重复调用无副作用。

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

## 12. 自检清单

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
第 1–3 项和第 6–9 项由 SDK 强制执行并由端到端测试覆盖（第 4 项是启动器最可能出错的地方，因此在你自己的集成测试中断言它）。第 7（上传额度）、11（多 Provider）和 12（重新做种）项的能力由 SDK 提供，开关在启动器手里：不调 `setUploadLimits()` 就没有上限，不用 `create(std::vector<Provider>)` 就没有多命名空间。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-08
