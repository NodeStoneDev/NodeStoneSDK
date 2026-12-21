# 真实网络与安装验收清单

本清单用于稳定版本发布前的人工验收，覆盖持续集成刻意不做的公网访问、干净环境安装与长时运行。所有步骤都是可重复执行的命令或记录项；结果按文末表格记录并随发布记录归档。自动化测试仍保持离线，详见 [testing.md](testing.md)。

## 1. 环境与前提

- 在 Linux x64 与 macOS arm64（或可用的 macOS x64）各选一台干净虚拟机，Windows x64 至少保留一台；记录操作系统版本、CPU、内存、可用磁盘与网络类型（直连、系统代理或显式代理）。
- 使用该平台发布归档中的 native、java、dotnet 包，而不是仓库内的 `target/` 产物；解包后先运行 `scripts/verify-package.sh <归档目录>` 确认布局、ABI 标识与依赖闭包。
- 真实公网验收需要显式允许访问节点提供的清单源与内容镜像；不要把带真实节点的截图、Cookie 或日志写入仓库。

## 2. 安装冒烟（干净环境）

对解包后的 native 包含执行：

```bash
c/tests/smoke.c                                            # 按包内头文件与库路径编译并运行
bindings/java/README.md                                     # 按 Java 包 README 编译 SmokeTest 并运行
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke    # 按 .NET 包 README 使用归档 SDK 运行
```

记录每个平台通过或失败的首个命令、退出码与耗时；失败时保留完整 stderr。Java 与 .NET 需记录所用 JDK / .NET SDK 版本。

## 3. 真实网络下载与做种

1. 新建临时 `cache_dir` 与 `download_dir`，配置一个真实清单提供方，调用 `refresh_manifest`，记录返回的修订号与耗时。
2. 选择一个较小的版本，运行 `download_files` 或 `fetch_files`，记录总耗时、文件数与最终 `BatchOutcome`；重复运行一次，确认缓存命中不重复下载。
3. 用 `seed_version` 对已下载版本做种，通过 `seed_status` 与 `service_seed` 观察状态进入 `seeding`；等待至少 30 分钟，记录上传字节、对等节点数与 `num_complete`，确认没有停滞或异常退出。
4. 如有第二台公网或不同局域网机器，让其通过 `seed_torrent` 或 `download_files` 回取同一内容，记录下载耗时与校验结果；同机回环回取只能算连通性检查，不能替代跨节点验证。
5. 结束时调用 `stop_seed`，确认种子从 `seed_status` 移除，且本地文件保留。

## 4. 异常与长期场景

- 下载中取消：调用 `nodestone_cancel_cancel` 或 `stop_seed`，确认下载在数秒内以 `Cancelled` 结束，随后可重新下载。
- 断网与恢复：下载中断网 30 秒再恢复，确认重试与恢复完成；记录错误码与是否进入停滞。
- 磁盘不足：在可用空间小于目标文件大小的临时盘上下载，确认返回 `DiskFull`（45）而不是损坏已有文件。
- 长时间做种：连续运行至少 6 小时，期间调用 `service_seed` 或定期 `seed_status`，记录内存、句柄数与上传累计的增长趋势。

## 5. 性能记录

性能门槛需要固定硬件上的基线，不在常规持续集成中设置。抽查时可运行 `scripts/benchmark.sh`，记录 JSON 输出中的回环 HTTP、libtorrent 下载与做种上传指标，并与上一版本在同一台机器上的数据比较。只有在至少三组同机数据上确认波动范围后，才在后续版本中把它写成门槛。

## 6. 已知平台缺口

- Linux 与 macOS 的真实公网下载与做种尚无人工验收记录；Windows 系统代理的回退逻辑见 [design/http-stack.md](design/http-stack.md)，但真实代理环境下的 `NODESTONE_SYSTEM_PROXY=off`、PAC 拒绝对比仍需在受控环境复测。
- 三平台归档的「编译并运行」冒烟目前以人工执行本清单为准；`verify` 任务仅做解包与布局校验。
- Windows 与 macOS 的裁剪体积基线尚未采集；在固定 runner 上记录 level 0/1/2 体积后再设置回归阈值。

## 7. 记录模板

| 日期 | 平台/版本 | 安装冒烟 | 清单刷新 | 下载/缓存 | 跨节点做种 | 长时做种 | 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
|  |  |  |  |  |  |  |  |

适用 SDK 0.5.0-pre.7 · 最后核对 2026-12-22
