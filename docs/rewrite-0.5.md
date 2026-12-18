# 0.5 重写路线与状态

本文档概述 0.5 系列把核心改写为 Rust 的路线、当前完成度与已知缺口，状态以 `2026-12-19` 的仓库为准。完整的计划与验收门槛位于 NodeStoneClient 仓库的 `docs/0.5.0-rust-core.md`（不在本仓库内，因此这里不提供相对链接）。预发布标识为 `0.5.0-pre.1`，尚不稳定。

## 目标与约束

- 用 Rust 核心替换 0.4 的 C++ 客户端逻辑：协议清单/签名/版本、HTTP、SQLite 存储、清单注册表、下载解析、做种状态与客户端门面。
- 唯一保留的 C++ 是 `native/engine` 中基于 libtorrent 的薄 shim；Rust 侧通过私有 `ns5e` C ABI 调用它，跨边界不注册回调、只同步调用并轮询状态。
- 对外统一为 JSON C ABI `nodestone5`（generation 5），C、Java（JNI）、.NET 等绑定不再依赖 C++ 结构体布局；0.4 的 C++ 核心、旧 ABI 与旧文档冻结在仓库中，0.5 不再承诺 0.4 ABI 兼容。
- 0.4.x 分支冻结；0.5 不做默认自动做种；不做 PAC 脚本求值（由显式代理配置决定）；验收标准包括真实 Minecraft 下载与做种、绑定行为一致、CI 覆盖 Linux/Windows、以及不遗留跨调用回调。

## 阶段状态

| 阶段 | 内容 | 当前状态 |
| --- | --- | --- |
| 0 | 可行性论证与目标冻结 | 完成（见计划文档） |
| 1 | Cargo 工作区骨架、核心协议与基础类型 | 完成：错误、URL/NSFID、签名、清单（`nscl/v0.11` 与 legacy）、NSCI、版本解析、严格 v2 种子解析及单元测试 |
| 2 | HTTP、SQLite 存储、清单注册表与文件解析 | 核心实现完成：阻塞 HTTP 门面、rustls、代理/TLS 选项、SQLite 缓存表、多 Provider 验签合并与防回滚；HTTP 自动重试/退避未做 |
| 3 | 直接文件与种子下载、引擎 shim | 完成核心实现：直接文件（直链/内嵌/URL）与 v2 种子下载、批量序贯结果、`nodestone-engine` 封装、`native/engine` 会话 shim 与 7 个集成测试；磁力链接投递未启用，引擎仅 Windows GNU |
| 4 | 做种、状态机、快速恢复、额度与策略 | 核心路径完成：`seed_torrent`、`seed_version`、`service_seed`、状态查询/暂停/恢复/停止、fastresume 指纹、每日上传额度、全局限速、上传策略与网络计费准入；`detect_network_cost` 自动探测未实现 |
| 5 | NodeStoneClient 切换到新核心 | 已切换到本地 path 依赖与 0.5.0-pre.1，Client 工作区 33 项本地测试通过；真实网络已验证 compass 清单刷新（revision 5，25 个种子）、`matrix ... files minecraft-1.0-full` 列出 487 个文件 / 51.3 MiB，以及 `matrix run` 在 `ns` 与 `plain` 下下载 3 个文件共 2.3 MiB；完整版本下载、30 分钟做种与固定发布来源仍待完成 |
| 6 | C ABI generation 5 与绑定迁移 | C ABI 头文件、实现与测试完成（11 项已验证测试）；Java 迁移完成并通过 Windows 本地编译与 smoke；.NET 迁移完成，.NET SDK 10.0.405 下编译通过，`Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 均以退出码 0 通过；绑定尚未纳入 CI，Linux/macOS 未验证 |
| 7 | 打包与 0.5.0-pre.1 发布 | 未完成：0.5 CI 工作流、预发布产物与发布检查尚未落地；本组 0.5 文档已补充 |
| 8 | 稳定 0.5.0 | 未开始 |

计划文档第 12 节已按 2026-12-19 的进度更新；此前列为待办的日志回调、`seed_version`、代理、快速恢复等已在当前工作树实现，状态以本文档与头文件 [ns5.h](../include/nodestone5/ns5.h) 为准。计划文档中关于 C ABI 的早期描述以当前头文件为准。

## 已完成

- Rust 核心库 `crates/nodestone-core`：清单与签名、NSCI、版本与 URL、严格 v2 种子解析、HTTP 门面、SQLite 存储、多 Provider 注册表、取消、配置/错误/类型、阻塞客户端门面（清单刷新、直接文件与种子下载、批量结果、做种、快速恢复、上传额度/策略/网络计费状态）。
- 引擎封装 `crates/nodestone-engine` 与 C++ shim `native/engine`：会话生命周期、添加/解析种子、文件优先级、暂停/恢复/校验、移除、限速、状态轮询、会话状态与 fastresume；`ns5e` 私有 ABI 无回调。
- C ABI `crates/nodestone-capi` 与 [include/nodestone5/ns5.h](../include/nodestone5/ns5.h)：JSON 操作信封、配置 schema、结构化错误对象、每调用日志回调、同步取消句柄、进度终帧兜底、panic 捕获与完整操作表。
- 测试：核心单元测试 44 个与集成测试（`client_direct` 1、`client_seed` 4、`client_torrent` 4、`http_config` 6、`torrent_protocol` 5）、引擎 7 个集成测试、C ABI 11 个测试函数、Client 工作区 33 个本地测试通过；细节见[测试说明](testing.md)。
- NodeStoneClient 已切换到本重写核心的本地 path 依赖（临时状态）；Client 端的 `plain`/`ns` 矩阵工具已接入 `ns` 引擎。真实网络已验证 compass 清单刷新（revision 5，25 个种子）、`matrix ... files minecraft-1.0-full` 列出 487 个文件 / 51.3 MiB，以及 `matrix run` 下载 3 个文件共 2.3 MiB；完整版本下载与 30 分钟做种尚未运行。
- 文档：本组 0.5 文档（[架构说明](architecture.md)、[测试说明](testing.md)、[C ABI v5 参考](c-api-v5.md)、本文档）以及更新后的根目录 [README](../README.md) 与[文档索引](README.md)；Java（JNI）与 .NET 绑定已迁移到 `nodestone5` 并完成本地验证。

## 仍待完成与已知缺口

- **引擎平台**：`native/engine` 与 `crates/nodestone-engine/build.rs` 当前只支持 `*-windows-gnu`，Linux 与 macOS 的引擎构建尚未实现或验证。
- **绑定**：Java 与 .NET 绑定均已迁移到 `nodestone5` 并在 Windows 本地通过验证（Java 编译与 smoke；.NET SDK 10.0.405 编译、`Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 退出码 0），但尚未纳入 0.5 CI，Linux/macOS 未验证，提交后的完整复跑与绑定层压力/跨语言验收测试仍待完成。缺少独立的 C 冒烟测试（当前由 Rust 编写的 C ABI 测试覆盖）。
- **CI 与发布**：仓库中的 GitHub Actions 仍只有 0.4 流水线，0.5 的 Linux/Windows/macOS 工作流、标签 `native-v0.5.0-pre.1`/`v0.5.0-pre.1`、发布产物与审计均待补；Client 对核心的本地 path 依赖必须在发布前替换为固定发布来源。
- **验收门槛**：离线端到端矩阵尚未自动化（多 Provider、代理/SOCKS5、低速与超时、混合批处理、CLI 流程、重启、每日额度边界、进度线程与终帧检查等）；真实网络仅完成部分验证：compass 清单刷新到 revision 5（25 个种子）、`matrix ... files minecraft-1.0-full` 列出 487 个文件 / 51.3 MiB、`matrix run` 在 `ns` 与 `plain` 下下载 3 个文件共 2.3 MiB。完整版本下载、另一客户端回取、至少 30 分钟做种稳定性、性能与进度回归对比，以及发布前完整 workspace/绑定复跑仍待完成。
- **未实现的行为**：`fail_fast` 与 `max_parallel_torrents` 会被配置接受但尚未生效（批处理顺序执行、保留逐项结果）；`client_id` 未被核心使用；`detect_network_cost` 不做自动探测；`set_options` 返回不支持错误；磁力链接投递不启用；HTTP 层不自动重试与退避。
- **文档与技术债**：0.4 遗留文档（`docs/` 中的 building、c-api、seeding、design 等）保留为历史参考，存在预置的 lint 报错/警告，未在 0.5 范围内修复；Java 与 .NET 绑定 README 已按 ABI 5 更新。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
