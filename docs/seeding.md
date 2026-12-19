# 做种

SDK 不只是下载器。磁盘上已有的载荷，校验通过后可以作为 **BitTorrent v2 种子**对外供给，经 DHT、PEX 与 `extra_trackers` 参与 swarm。启动器因此能变成分发节点：下载过的版本文件不再只能自己用。

本页讲清三件事：做种的三个步骤、`content_path` 的语义、以及上传额度（`UploadLimits`）如何参与做种。清单与解析的细节见 [`design/manifest.md`](design/manifest.md) 与 [`design/resolution.md`](design/resolution.md)。

## 第一步：把载荷挂上去

```cpp
std::string hash = client->seedTorrent(
    "C:/launcher/.nodestone-cache/.nodestone/torrents/<hash>.torrent",
    /*save_path=*/{},
    /*content_path=*/"C:/launcher/game");
```

`seedTorrent()` 返回种子的 v2 info-hash（64 位小写十六进制），并立刻返回——哈希校验在后台进行。第三个参数 `content_path` 指向**载荷本身**：单文件种子指向那个文件，多文件种子指向文件树所在的根目录。给了它，`save_path` 就不再参与，磁盘上的文件名以它为准。种子文件就在 SDK 自己的缓存里：`<cache>/.nodestone/torrents/<hash>.torrent`，用 `getTorrentForUrl()` 或 `getFiles()` 解析出哈希后即可找到。

正常关闭客户端时，SDK 会在 `<session_state_path>/fastresume/` 下为每个会话内种子写入 `<hash>.resume`（libtorrent 的完成状态）和 `<hash>.fingerprint.json`（参与文件的大小与 mtime）。下次把同一个种子加入会话时，只要这些文件都还在且指纹完全一致，就复用完成状态、跳过全量哈希校验；文件缺失、大小/mtime 变化或 resume 文件损坏都会让缓存失效并退回完整校验。缓存不保存路径映射与优先级，这两项始终以本次 `seedTorrent()` / `seedVersion()` 调用为准；`stopSeed()` 会删除该种子的缓存。

## 第二步：推进

```cpp
for (;;) {
    SeedStatus st = client->serviceSeed(hash, 1000);   // 最多推进 1 秒
    if (st.state == "seeding") break;                  // 校验完成，已在对外服务
    if (st.state == "error") { /* 见下方「排障」 */ }
}
```

`serviceSeed()` 是那个后台的驱动器：它弹出 libtorrent 的告警、推进校验与传输，然后返回一份状态快照。不调它，种子会永远停在 `checking`——SDK 不替你起线程，推进节奏由调用方决定。`seedStatus()` 只读快照、不推进，适合在界面上定时刷新。单次 `run_for_ms` 最长推进指定时长（负值按 0，默认 1000 毫秒），遇到 `seeding`/`finished` 可提前返回；守护进程用循环反复调用，自行控制单次时长。

## 第三步：限流

```cpp
UploadLimits limits;
limits.rate_limit  = 512 * 1024;    // 字节/秒，0 = 不限
limits.daily_limit = 5ull << 30;    // 字节/UTC 日，0 = 不限
client->setUploadLimits(limits);
```

两个上限都由 SDK 执行，作用于会话内所有种子，包含做种产生的上传。`daily_limit` 按 UTC 日期归零，计数写在缓存目录里，重启启动器不会白送一份新额度。额度用尽后会话不断连接：种子还在、Tracker 与 Peer 仍在线、重新校验照常，只是上传被压到 1 B/s；调大额度或跨过 UTC 零点后自动恢复。

`uploadedToday()` 与 `remainingDailyUpload()`（无上限时返回 `-1`）直接读计数，界面上显示它们即可，不要自己再统计一遍。

## `content_path` 必须指向 SDK 下载时用的那个目录

SDK 下载时把每个文件写到 `<download_dir>/<host>/<subpath>`——路径的第一段是原始主机名，两个主机发布相同子路径也不会在磁盘上撞车。做种时，多文件分支把每个文件重命名到 `<content_path>/<host>/<subpath>`，剥掉的正是种子里 `info["name"]` 那一层。

两边落到同一个位置，所以**重新做种自己下载过的载荷，传 `content_path = download_dir` 就对了**：

```cpp
// 下载到 "C:/launcher/game"，之后原样做种
client->seedTorrent(torrent_file, {}, "C:/launcher/game");
```

单文件种子是例外：它没有文件树，要传那个文件自己的绝对路径。

路径必须规范化后传入（绝对路径、不解析 `..`、不含符号链接跳转）。传一个含 `..` 或指向别处的路径，表现为种子加入成功、`state` 长期停在 `downloading` 且 `progress` 为 0——libtorrent 不解路径，它只是永远找不到数据。这是做种最常见的一次性错误。

## 状态机

`SeedStatus::state` 是稳定的字符串分类：

| 状态 | 含义 |
| --- | --- |
| `checking` | 正在对磁盘上已有的数据做哈希校验 |
| `downloading` | 数据还不完整，正在补齐 |
| `seeding` | 完整并已在对外服务 |
| `finished` | 完整，但当前没有连接的对等体 |
| `stalled` | 没有连接的对等体，也没有进展 |
| `error` | 种子出错，细节看 `setLogCallback()` 的日志 |

`progress`、`total_done`、`total_size`、`num_peers`、`num_seeds`、`upload_rate` 都来自同一份快照。做种成功的判据是 `state == "seeding"`，不是 `progress == 1.0`——后者在 `finished` 时也成立，但那时还没有对外服务。

## 排障

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| `Error(InvalidArgument)`：needs either a save_path or a content_path | 两个路径都没给 | 至少传 `content_path` |
| `Error(TorrentInvalid)` | 文件不是 BT v2 种子，或没有 v2 info-hash | 确认用的是 SDK 缓存的 `.torrent`，不是 v1 种子 |
| 长期 `checking`，`progress` 不动 | 没调 `serviceSeed()` | 在循环里推进它 |
| 长期 `downloading`，`progress` 为 0 | `content_path` 指错，或路径含 `..` | 改成载荷目录的规范绝对路径 |
| `seeding` 但 `num_peers` 恒为 0 | 没有可达的对等体 | 确认 `enable_dht` 开着、端口未被防火墙拦截，或配置 `extra_trackers` |

## 绑定里的入口

Java 与 .NET 暴露同一组方法：Java 有 `seedTorrent(torrent)`、`seedTorrent(torrent, savePath)`、`seedTorrent(torrent, savePath, contentPath)` 三个重载；.NET 是单个带可选参数的 `SeedTorrent(string torrentFile, string? savePath = null, string? contentPath = null)`。两者还有 `SeedStatus`、`PauseSeed`、`ResumeSeed`、`ServiceSeed`、`StopSeed`。异常/错误码语义与 C++ 一致；细节见 [`../bindings/java/README.md`](../bindings/java/README.md) 与 [`../bindings/dotnet/README.md`](../bindings/dotnet/README.md)。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
