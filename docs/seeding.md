# 做种与上传控制指南

本文说明如何用 Nodestone 为已有内容做种、检查本地文件、驱动引擎并控制上传速率与每日额度。做种能力围绕引擎会话按需创建：只有添加了种子后才会启动引擎，`service_seed` 在限定时间内驱动会话并回报状态，工作完成后会话不常驻。操作与字段的完整定义见 [c-api-v0.md](c-api-v0.md)，启动器整体流程见 [launcher-integration.md](launcher-integration.md)，底层结构见 [architecture.md](architecture.md)。

## 1. 准入与总体行为

做种受网络计费与上传策略控制。当网络被判定为计费网络且 `upload_policy.seed_on_metered` 为 `false` 时，`seed_torrent`、`seed_downloaded`、`seed_version` 与 `resume_seed` 会以 `UploadDisabled`（43）失败，错误阶段为 `engine`，消息说明计费网络与上传策略禁止做种。对 `seed_torrent` 与 `seed_version`，检查发生在读取种子路径或版本文档之前；`seed_downloaded` 会先在本地生成计划，再在添加种子时检查。被拒绝时不会上传，也不会产生进度帧。`seed_status`、`plan_seed`、`seed_state`、`pause_seed` 与 `stop_seed` 不受此准入检查限制。

已加入会话的种子按小写十六进制哈希索引；未知哈希在需要会话条目的操作中返回 `TorrentUnavailable`（30）。种子添加成功不代表内容立即通过校验：引擎会检查本地分片，缺失或大小不符的部分可能进入 `downloading` 状态补全数据，因此启动器可以先用 `plan_seed` 或 `seed_version` 确认本地文件完整，再决定是否做种。

## 2. 添加种子与路径要求

`seed_torrent` 接收 `.torrent` 文件路径 `path`，以及可选的 `save_path` 与 `content_path`。若 `path` 不是存在的文件但恰好是 64 位十六进制哈希，则按哈希查找缓存目录中的种子文件；文件不存在时返回 `TorrentUnavailable`（30）。新哈希必须至少提供 `save_path` 或 `content_path`，两者都省略时返回 `InvalidArgument`；同时提供时 `content_path` 优先。路径应使用规范化的绝对路径：`content_path` 对多文件种子指向内容根目录，对单文件种子指向文件本身；`save_path` 指向保存位置的父目录。路径中含 `..` 时引擎可能无法解析并导致进度长期为零，应在传入前自行规范化。

```json
{
  "op": "seed_torrent",
  "args": {
    "path": "C:/Nodestone/cache/torrents/6f1d2c9a4b8e7f0a1b2c3d4e5f60718293a4b5c6d7e8f901234567890abcdef1.torrent",
    "content_path": "C:/Nodestone/downloads"
  }
}
```

若该哈希已在当前会话做种，操作直接返回哈希而不再检查 `save_path` 与 `content_path`；此时修改这两个路径不会生效，需要先 `stop_seed` 再重新添加。本地内容与种子清单不一致不会在添加时报错：引擎只是保持或进入下载状态补全缺失分片，因此做种前应核对文件。成功结果为 `{"torrenthash": "..."}`。

## 3. 规划与下载后做种

`plan_seed` 针对缓存目录中已存在的 `.torrent` 检查 `download_dir` 下的文件布局，返回 `SeedPlan`。没有缓存的种子时返回 `NotFound`（20），应先通过下载流程取得种子。计划包含 `torrenthash`、`name`、`content_path`、`files`、`missing` 与 `size_mismatch`：每个 `SeedFilePlan` 给出 `file_index`、`rel_path`、`expected_path`、`size`、`actual_size` 与 `present`，填充文件会被跳过。单文件种子的 `content_path` 是期望文件路径，多文件种子是下载根目录。

```json
{"op": "plan_seed", "args": {"torrenthash": "6f1d2c9a4b8e7f0a1b2c3d4e5f60718293a4b5c6d7e8f901234567890abcdef1"}}
```

`seed_downloaded` 是便捷入口：它先执行同样的计划，再把计划得到的 `content_path` 作为内容路径加入做种，返回哈希。它同样受准入检查控制，适合在 `download_files` 或 `fetch_files` 完成后把已落盘内容转为做种；若用户移动过文件，应改用 `seed_torrent` 显式指定新的内容路径。

## 4. 本地版本目录做种

`seed_version` 根据版本 JSON 与本地已安装目录建立做种映射。`version_json` 是版本文档路径，`seed_dir` 省略时取其所在目录；`assets_dir` 与 `libraries_dir` 显式传入时按给定路径使用，省略时依次尝试 `seed_dir` 下的同名子目录、`seed_dir` 上一级目录下的同名目录，最后回退到 `seed_dir` 下的路径。核心读取版本 JSON，把其中通过已发布 URL 与 NSFID 能对应到缓存种子的普通文件按大小匹配，只选择大小一致的文件映射到原有位置；缺失文件保持不动，不会被创建或移动。资源索引优先使用本地 `assets_dir` 中的副本，本地不存在且 `fetch_missing_metadata` 为真时才尝试下载元数据；资源索引获取失败不会阻止其余已识别文件做种。

```json
{
  "op": "seed_version",
  "args": {
    "version_json": "C:/Nodestone/game/versions/1.20.1/1.20.1.json",
    "seed_dir": "C:/Nodestone/game/versions/1.20.1",
    "assets_dir": "C:/Nodestone/game/assets",
    "libraries_dir": "C:/Nodestone/game/libraries",
    "fetch_missing_metadata": true
  }
}
```

结果包含 `version_id`、`torrents_added`、`files_seeded`、`files_missing`、`files_unknown`、`torrent_hashes`、`missing` 与 `unknown`。`missing` 是匹配到种子但本地缺失的文件，`unknown` 是无法从已发布信息映射到种子的文件。若版本没有任何文件能映射到缓存种子且没有选中任何文件，操作返回 `MetadataUnavailable`（44）或此前记录的错误。C ABI 中省略 `fetch_missing_metadata` 时默认为 `true`；Java 与 .NET 的旧重载默认传入 `false`，需要开启抓取时要显式传参。该操作受准入检查控制，返回 `UploadDisabled` 时不会扫描文件也不会添加种子。

## 5. 服务做种、状态与生命周期

`seed_status` 返回当前会话中所有种子的 `SeedStatus` 数组，包含名称、`state`、`progress`、总量、上传与下载累计、速率、节点数与完成数；它是只读查询，不会创建引擎会话。`seed_state` 查询单个哈希的状态名，取值为 `checking`、`downloading`、`seeding`、`finished`、`stalled`、`error` 或 `unknown`，哈希不在会话中时返回 `TorrentUnavailable`。

`service_seed` 在限定时间内驱动做种。`run_for_ms` 默认为 `1000`，负数按 `0` 处理；它阻塞轮询并每 50 毫秒左右上报一条 `scope: "seed"` 的进度帧，直到状态进入 `seeding`、`finished`、`stalled`、`error` 之一或者等待时间用尽。此时最后一条进度帧带 `"terminal": true`，并返回当前 `SeedStatus`。即使状态为 `stalled` 或 `error`，操作本身仍返回成功并把状态放在结果中；未知哈希返回 `TorrentUnavailable`，取消或关闭引起的终止返回 `Cancelled`（33）。

```json
{"op": "service_seed", "args": {"torrenthash": "6f1d2c9a4b8e7f0a1b2c3d4e5f60718293a4b5c6d7e8f901234567890abcdef1", "run_for_ms": 1000}}
```

`pause_seed` 将指定种子暂停并标记为显式暂停；`resume_seed` 会重新执行准入检查，通过后恢复被显式或策略暂停的种子；`stop_seed` 把种子从会话移除但保留磁盘文件，同时丢弃其恢复数据与指纹。三者对不存在的哈希都返回 `TorrentUnavailable`。停止后若想再次做种，需要重新调用 `seed_torrent` 或 `seed_downloaded`。若该哈希仍在进行下载，`stop_seed` 会同时取消该下载并返回成功；下载调用以 `Cancelled`（33）结束并提示下载已停止，随后该哈希不再处于做种或下载注册状态，再次 `stop_seed` 返回 `TorrentUnavailable`。

## 6. 上传限速、每日额度与策略

`set_upload_limits` 同时设置 `rate_limit` 与 `daily_limit`，两者均须为非负整数，0 表示不限制。`upload_limits` 读取当前设置，`uploaded_today` 返回当日已上传字节数，`remaining_daily_upload` 返回当日剩余额度。每日用量按 UTC 日切，统计 libtorrent 各种子的上传字节之和（不含 DHT、tracker 等控制流量），保存在状态数据库中并跨会话累计。若设置了每日额度且当日上传已达到额度，SDK 会硬阻断种子分片负载上传，停止读取和发送分片数据，直到 UTC 日切或调高、取消额度；额度由轮询采样结算，最后一个采样间隔可能少量超出。硬阻断仍允许握手、请求、控制消息与元数据扩展，以保证下载能继续，这些少量非分片字节仍可能计入 libtorrent 上传统计。若 `upload_while_downloading` 为 `false`，只要客户端存在活动 torrent 下载，SDK 就对任意网络类型硬阻断分片上传，不依赖计费状态，下载结束后解除该临时阻断；此字段不禁止显式 `seed_*`，后续是否做种仍由 `seed_on_metered` 与准入控制决定。该阻断不改变 `rate_limit` 或下载速率，与每日额度的硬阻断独立生效；其余情况按 `rate_limit` 上传，0 表示不限。

`upload_policy` 读取策略，`set_upload_policy` 设置策略，三个布尔字段为 `seed_on_metered`（默认 `false`）、`upload_while_downloading`（默认 `true`）与 `detect_network_cost`（默认 `true`）。`upload_while_downloading=false` 会在任意网络类型的活动下载期间硬阻断分片上传，修改该字段立即生效；推荐启动器按配置 1 显式传入 `false`，不能依赖省略字段。策略修改立即生效：当策略拒绝在计费网络做种时，正在运行的种子会被策略暂停；策略恢复允许后，被策略暂停的种子会自动恢复，但显式暂停的种子保持暂停。`network_cost` 返回 `unknown`、`unmetered` 或 `metered`；`set_network_cost` 可以声明当前网络类型，传 `unknown` 会清除声明并交回自动探测。探测仅在未声明且启用 `detect_network_cost` 时进行，且最多每 30 秒一次；网络类型变化会立即重新计算准入与上传速率。

```json
{"op": "set_upload_limits", "args": {"rate_limit": 1048576, "daily_limit": 10737418240}}
```

```json
{"op": "set_upload_policy", "args": {"seed_on_metered": false, "upload_while_downloading": true, "detect_network_cost": true}}
```

```json
{"op": "network_cost", "args": {}}
```

## 7. 恢复数据与文件指纹

恢复数据保存在 `session_state_path` 配置的目录，默认由核心决定；单个种子对应 `fastresume/<hash>.resume` 与 `fastresume/<hash>.fingerprint.json`。指纹记录版本、种子哈希以及每个目标文件的索引、相对路径、绝对路径、大小与修改时间纳秒值。只有目标文件全部存在且大小匹配时才会写入指纹；启动加载时仅当指纹一致且恢复数据大小在 1 到 32 MiB 之间才尝试使用恢复数据；若引擎判定恢复数据无法解析，会丢弃它并回退到强制重新校验。文件被移动、替换或修改时间变化会使指纹失效，做过种内容移动后首次校验可能较慢，这是预期行为。不要在客户端运行期间手工编辑或删除这些文件；需要重置时先停止对应种子或关闭客户端。

```json
{"op": "seed_status", "args": {}}
```

```json
{"op": "seed_state", "args": {"torrenthash": "6f1d2c9a4b8e7f0a1b2c3d4e5f60718293a4b5c6d7e8f901234567890abcdef1"}}
```

## 8. Java 与 .NET 对应方法

Java 绑定通过 `seedTorrent(path, savePath, contentPath)` 添加种子，`planSeed`、`seedDownloaded`、`seedVersion(versionJson, seedDir, fetchMissingMetadata)`、`seedStatus`、`seedState(hash)`、`serviceSeed(hash, runForMs)`、`pauseSeed`、`resumeSeed` 与 `stopSeed` 对应同名操作；上传控制方法为 `uploadLimits`、`setUploadLimits(UploadLimits)`、`uploadedToday`、`remainingDailyUpload`、`uploadPolicy`、`setUploadPolicy(UploadPolicy)`、`networkCost` 与 `setNetworkCost(String)`。Java 的 `seedVersion` 另有 `(versionJson, seedDir, assetsDir, librariesDir, fetchMissingMetadata)` 与四参数便捷重载，`assetsDir` 或 `librariesDir` 为 `null` 时由核心按默认目录查找；`seedState` 返回状态名，未知哈希抛 `TorrentUnavailable`。

.NET 绑定中对应的是 `SeedTorrent`、`PlanSeed`、`SeedDownloaded`、`SeedVersion(versionJson, seedDir, fetchMissingMetadata)`、`SeedVersion(versionJson, seedDir, assetsDir, librariesDir, fetchMissingMetadata)`、`SeedStatus`、`SeedState`、`ServiceSeed(hash, runForMs)`、`PauseSeed`、`ResumeSeed`、`StopSeed`，以及 `UploadLimits`、`SetUploadLimits`、`UploadedToday`、`RemainingDailyUpload`、`GetUploadPolicy`、`SetUploadPolicy`、`GetNetworkCost`、`SetNetworkCost`。两个绑定在未显式指定时都把 `fetchMissingMetadata` 设为 `false`，而 C ABI 省略 `fetch_missing_metadata` 时默认为 `true`，跨语言复现行为时需显式传参；新重载的 `assetsDir`/`librariesDir` 为 `null` 时由核心按默认目录查找。

## 9. 建议的本地版本做种流程

1. 确认对应种子已在缓存目录中，必要时先完成一次下载流程。
2. 调用 `plan_seed` 查看本地文件是否完整，修正 `missing` 或 `size_mismatch` 后再继续。
3. 使用 `seed_version` 扫描版本目录，检查结果中的 `files_seeded`、`files_missing` 与 `unknown`。
4. 周期性调用 `service_seed` 驱动会话并更新界面；需要暂停时调用 `pause_seed`，结束时调用 `stop_seed`。
5. 退出前停止所有做种并关闭客户端；恢复数据会在下次添加同一内容时自动尝试复用。

## 10. 两种推荐配置中的上传与做种口径

完整配置与启动器责任见[启动器接入指南](launcher-integration.md)的两种推荐配置。SDK 为兼容既有接入仍将 `upload_while_downloading` 的出厂默认保留为 `true`，启动器应按所选配方显式传值。

配置 1 是推荐默认：启用 peer、web seed、tracker、DHT、LSD 与自动端口映射，从 peer 下载，并将 `upload_while_downloading` 设为 `false`。在存在活动 torrent 下载时，SDK 对任意网络类型硬阻断种子分片上传，不依赖计费状态；启动器在整个产品流程中不得调用任何 `seed_*`，因此下载完成后不会继续上传。这个字段不是全局上传总开关，显式做种仍只由 `seed_on_metered` 与计费状态准入；严格关闭上传必须同时不调用 `seed_*`。非分片控制与元数据流量仍可能产生少量上传统计。

配置 2 只在启动器向用户说明 BitTorrent 的互助共享原则与上传风险、并取得明确同意后使用（用户可随时关闭，关闭后下载速度不受影响）：除同样启用上述连接方式外，设置 `upload_while_downloading: true`，并推荐 `upload_limits` 为 `rate_limit: 1048576`（1 MiB/s）、`daily_limit: 838860800`（800 MiB/日），同时保留 `seed_on_metered: false` 与 `detect_network_cost: true`。下载完成后若要继续做种，启动器必须在用户同意的范围内显式调用 `seed_*`；计费网络默认仍拒绝手动做种。限额口径（1 MiB/s 来自 `rate_limit`、UTC 日切、硬阻断边界）以第 6 节为准。完整的披露口径与责任边界见[启动器接入指南](launcher-integration.md)第 11 节；启动器不得默认启用配置 2，也不得在未获用户明确同意时调用 `seed_*`。
