# 解析、停滞与取消

本篇讲一次 `downloadFiles()` 内部怎么推进：URL 先被解析成哪个本地路径，卡住时
怎么判定失败，取消怎么生效，以及多个种子怎么在一个线程上共享一个轮询器。
接入时需要知道的只有结论，见 [`../launcher-integration.md`](../launcher-integration.md)。

## URL 解析：从原始 URL 到磁盘路径

解析阶段不下载任何东西，只把清单里的 URL 变成调用方将来会看到的本地路径。这条
路径同时是下载的落点，所以两边必须由同一个函数算出来，否则「解析说会写到 A、
下载写到了 B」。

- **NSFID**：`"url:" + base64(规范化后的 URL)`。同一 URL 换个写法（默认端口、
  主机名大小写、百分号编码差异）会折叠到同一个 NSFID。
- **相对路径**：取自种子的文件树，`segments[0]` 是**原始主机名**，于是
  `libraries.minecraft.net/a/b.jar` 落到
  `<download_dir>/libraries.minecraft.net/a/b.jar`。保留主机名这一层，是为了让
  两个主机发布相同子路径时不打架。
- **落点**：调用方给了 `target_path` 就用它，否则用相对路径；raw_file 没有文件
  树，取 URL 最后一段当文件名（`?`/`#` 之后丢掉，取不到就用 `download.bin`）。
- **绝对化**：libtorrent 把重命名目标当作「相对 `save_path`」，所以 SDK 在交给
  它之前先把目标解析成绝对路径，否则 `downloadFiles()` 会写到比它报告的位置深
  一层的地方。

## 停滞窗口 `stall_timeout_seconds`

判据是**载荷字节有没有进展**，与连了几个对等体无关：`total_wanted_done` 涨了
就重置窗口，否则窗口走完即失败。这样才盖得住旧判据漏掉的形态——对等体连着、
或者一条 web 种子的 TCP 连接明明活着，却一个字节都不来；从传输层看连接从没
空闲过，任何 socket 级超时都不会触发。所以错误信息分成两条：`no connected
peers` 与 `despite N connected peer(s)`，调用方一眼能看出该查网络还是该查源。
默认 30 秒。C++ 侧填 `0` 关闭这项检查；C ABI 侧填**负数**关闭、填 `0` 是
"用默认值"，因为 `0` 在那里已经被"取默认值"的约定占掉了（见
[`c-api.md`](../c-api.md)）。

## 取消真的能打断 HTTP

`HttpClient::get` / `download_to_file` 不再用裸 `ioc.run()` 跑到完成，而是每
50 ms 让出一次并检查 token（`drive()`）。因此卡住的 DNS 解析、卡住的 TLS
握手、正在拉取的 `latest.json` / `.minisig` / `.torrent` 都会在下一个 50 ms
切片被打断，报 `NS_ERROR_CANCELLED`，而不是先把 `total_timeout` 走满。这里
**没有**引入后台 io 线程：仍然是阻塞、驱动到完成，只是驱动改成了带截止的循环。

## 并发下载：一个轮询器，多个种子

`downloadFiles()` 先把整批的种子都 `add()` 进去（或对已在会话里的
`prioritize()`），然后**一次** `wait_for_all()` 把最多 `max_parallel_torrents`
个种子放在同一个线程上轮询；一个完成就补下一个。

不能靠"多开几个线程各调 `wait_for()`"来并行：会话只有一条告警队列，每个线程
`pop_alerts()` 都会抢走别人的告警，于是等待 `cache_flushed_alert` 的那段会空转
满 60 秒预算。并发上限也不能只写在轮询器里——libtorrent 的 `active_limit`（40）
和动态计算的 `connections_limit`（`max_parallel_torrents × max_web_seed_connections + 128`，夹在 512–4096，默认 512）是会话级的，`max_web_seed_connections` 是**每种子**
的，所以把一整批种子提前全加进会话，就等于让它们全部同时传输。这也是为什么
`add()`/`prioritize()` 被搬进了 `wait_for_all()`，由它按上限逐个放行。

`Progress` 是整批聚合的：`bytes_done`/`files_done` 是已完成组的累计加上在飞
组的实时值，`bytes_total`/`files_total` 是调用方已知的批次总量。
`current_nsfid` 取第一个仍在等待的种子的 NSFID——结构体本身没动（它镜像在 C
ABI 里），一个回调也带不了多个种子名。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
