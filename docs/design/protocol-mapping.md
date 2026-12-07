# 协议操作与 API 的映射

Compass 仓库里的客户端参考实现用 `nsGetTorrent`、`nsGetFile`、`nsGetFilesBatch` 三个
操作表述协议。本 SDK 实现的正是这三个操作，只是名字与形态不同。

## 对照表

| 参考实现 | C++ | C ABI |
| --- | --- | --- |
| `nsGetTorrent(latest, torrenthash, target_path)` | `getTorrent(torrenthash, target_path)` | `nodestone_client_get_torrent` |
| —（把 URL 解析到它的种子） | `getTorrentForUrl(orig_url)` | `nodestone_client_get_torrent_for_url` |
| `nsGetFile(aNSFID, target_path)` | `getFile(orig_url, target_path)` | `nodestone_client_get_file` |
| `nsGetFilesBatch(nsfidList)` | `getFiles(orig_urls)` 仅映射<br>`downloadFiles(requests)` 映射 + 下载<br>`fetchFiles(orig_urls)` 一步到底 | `nodestone_client_get_files`<br>`nodestone_client_download_files`<br>`nodestone_client_fetch_files` |

## 两处刻意的差异

**SDK 接受 URL，而不是 NSFID。** `nsGetFile(aNSFID)` 收的是已经规范化过的 NSFID，
而启动器手里只有 Mojang URL。公共接口因此接受 URL，内部再算
`"url:" + base64(规范化后的 URL)`。需要时也可以直接传预先算好的 NSFID：
`FileRequest::nsfid` 接受 `url:` 与 `sha256:` 两种前缀。

**批量被拆成解析与下载两段。** 参考签名返回 `Map<NSFID, LocalFilePath>`；本 SDK
既能在完全不碰网络的前提下做到这一点（`getFiles`），也能一步解析并下载
（`fetchFiles`）。拆开的用处很实际：启动器可以先映射几百条路径，只下载缺的那些，
而这正是参考流程想要的顺序。

## 返回值的一一对应

`DeliveryResult` 直接对应参考实现的两个分支：

| 参考实现 | 本 SDK |
| --- | --- |
| `DeliveryResult::makeTorrent(...)` | `kind() == Kind::Torrent`，`torrent_meta()` |
| `DeliveryResult::makeDirectFile(...)` | `kind() == Kind::DirectFile`，`local_path()` |

v0.11 之后 `raw_kv` 不再内联在清单里，而在 `nsci` 指针指向的独立文档中。所以
`nsGetFile(aNSFID)` 在本 SDK 里的实际步骤是：先经 `raw_kv` 把 NSFID 映射到目标哈希，
再看这个哈希落在 `assets.torrents` 还是 `assets.direct_file`——前者给
`Kind::Torrent`，后者给 `Kind::DirectFile`。同一条目跨修订版本在容器之间搬家时，
启动器不需要改代码，只有拿到的种类会跟着变。

## C ABI 为什么不是 C++ 的头文件翻译

三处结构性差异，都不改变协议：

- **句柄加 `out_error`。** C++ 用异常携带 `ErrorCode`、原始 URL、NSFID 与本地修订号；
  C 没有异常，于是每次调用返回 `int` 错误码，诊断信息写进调用方提供的
  `NodestoneError`（先 `nodestone_error_init()`，用完 `nodestone_error_free()`）。
  只返回码不返回诊断，等于让调用方在日志里写「操作失败，代码 20」。
- **所有权的边界是显式的。** 返回的字符串一律归调用方，用
  `nodestone_string_free()` 释放；结构体结果有各自的 `*_free()`。C++ 里
  `std::string` 的所有权是类型系统的一部分，C 里只能靠约定，所以每个导出函数都在
  头文件注释里写明谁负责释放。
- **回调是函数指针加 `void*`。** 进度回调与日志回调都带用户数据指针；C++ 侧的
  `std::function` 在这里退化成一个函数指针加一个不透明指针。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
