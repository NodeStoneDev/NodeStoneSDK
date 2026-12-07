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

- 一个 `Client` 一个工作线程即可；批量调用内部会串行化，不需要额外加锁。
- 进度回调与日志回调在调用线程上执行，**不要在回调里再调 `Client`**。
- `downloadFiles()` 在其调用线程上轮询整批，是阻塞调用，请放到后台线程。
- 退出前调 `shutdown()`，它会确定性地刷盘会话状态。
- `close` / `Dispose` 幂等，重复调用无副作用。

## 9. 自检清单

1. 传的是 Mojang 原始 URL，没有自己拼镜像地址。
2. 每个版本都先请求 `version.json` 和 `asset_index.json`。
3. 用 `getFiles` / `fetchFiles`，没有逐文件循环调用 `getFile`。
4. `NotFound` 时补前置请求，没有静默回退 HTTPS。
5. 缓存目录与下载目录都是规范化的绝对路径。
6. 退出前调了 `shutdown()`。

## 10. 下一步

- 清单、签名与回滚：[`design/manifest.md`](design/manifest.md)
- 完整接口与 C ABI：[`c-api.md`](c-api.md)
- 做种与上传额度：[`seeding.md`](seeding.md)

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
