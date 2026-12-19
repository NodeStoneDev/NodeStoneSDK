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
| 2 | HTTP、SQLite 存储、清单注册表与文件解析 | 完成：阻塞 HTTP 门面、rustls、系统/显式 HTTP/SOCKS5 代理、TLS 选项、SQLite 缓存表、多 Provider 验签合并与防回滚；自动重试/`Retry-After`、低速与下载磁盘空间检查、严格重定向与响应大小限制 |
| 3 | 直接文件与种子下载、引擎 shim | 完成：直接文件（直链/内嵌/URL）与 v2 种子下载、批量结果与 `fail_fast`/`max_parallel_torrents`、磁力元数据投递、`nodestone-engine` 封装、`native/engine` 会话 shim 与 12 个引擎集成测试；引擎已在 Linux x64、Windows x64、macOS arm64 CI 构建并通过测试 |
| 4 | 做种、状态机、快速恢复、额度与策略 | 完成：`seed_torrent`、`seed_version`、`service_seed`、状态查询/暂停/恢复/停止、fastresume 指纹、每日上传额度（下载路径同样采样）、全局限速、上传策略与网络计费准入、`detect_network_cost` 平台探测与 `set_options` 运行期调优 |
| 5 | NodeStoneClient 切换到新核心 | 完成：Client 工作区 33 项本地测试通过；真实网络 compass 清单刷新（revision 5，25 个种子）、`minecraft-1.0-full` 487 个文件完整下载（53,782,490 字节，失败 0）、回环做种/回取（服务端读计数增量与文件大小一致）与 30 分钟做种稳定运行均通过；Client 发布 pin 见 Client 计划 |
| 6 | C ABI generation 5 与绑定迁移 | 完成：C ABI 头文件、全部 JSON 操作与 12 个测试函数加 2 个 wire 单元测试通过；Java 与 .NET 绑定均已迁移到 `nodestone5`，在 Linux x64/Windows x64 CI 及三平台 release 流水线中构建与 smoke 通过；Windows 本地另完成 .NET SDK 10.0.405 Smoke/SeedingSmoke 与 Java 本地验证 |
| 7 | 打包与 0.5.0-pre.1 发布 | 完成：0.5 CI（Linux/Windows/macOS）、三平台 release dry-run、C 冒烟与打包脚本均通过；`native-v0.5.0-pre.1`/`v0.5.0-pre.1` 标签触发预发布产物 |
| 8 | 稳定 0.5.0 | 未开始 |

计划文档第 12 节已按 2026-12-19 的进度更新；此前列为待办的日志回调、`seed_version`、代理、快速恢复、批量并发/失败策略、自动重试、磁力元数据、网络计费探测与 `set_options` 均已在当前工作树实现，状态以本文档与头文件 [ns5.h](../include/nodestone5/ns5.h) 为准。计划文档中关于 C ABI 的早期描述以当前头文件为准。

## 已完成

- Rust 核心库 `crates/nodestone-core`：清单与签名、NSCI、版本与 URL、严格 v2 种子解析、HTTP 门面、SQLite 存储、多 Provider 注册表、取消、配置/错误/类型、阻塞客户端门面（清单刷新、直接文件与种子下载、批量结果、做种、快速恢复、上传额度/策略/网络计费状态）。
- 引擎封装 `crates/nodestone-engine` 与 C++ shim `native/engine`：会话生命周期、添加/解析种子、文件优先级、暂停/恢复/校验、移除、限速、状态轮询、会话状态与 fastresume；`ns5e` 私有 ABI 无回调。
- C ABI `crates/nodestone-capi` 与 [include/nodestone5/ns5.h](../include/nodestone5/ns5.h)：JSON 操作信封、配置 schema、结构化错误对象、每调用日志回调、同步取消句柄、进度终帧兜底、panic 捕获与完整操作表。
- 测试：核心单元测试 54 个与集成测试（`client_direct` 1、`client_parity` 7、`client_seed` 5、`client_torrent` 4、`config_parity` 4、`http_config` 6、`http_parity` 19、`metadata_parity` 2、`torrent_protocol` 5）、引擎 12 个集成测试、C ABI 12 个测试函数加 2 个 wire 单元测试通过；Client 工作区 33 个本地测试已在预发布前通过；Linux x64/Windows x64/macOS arm64 0.5 CI（C 冒烟三平台，Java/.NET 冒烟 Linux/Windows）与三平台 release dry-run 通过；细节见[测试说明](testing.md)。
- 0.4 行为对齐与历史坑审计：已按 0.4 的公开 API、C ABI、选项语义、HTTP 规则、引擎和 Java/.NET 绑定逐项对照，补齐 `fail_fast`/`max_parallel_torrents`、`set_options`、自动重试/低速/磁盘检查、磁力元数据、`detect_network_cost`、版本元数据 ID、C ABI 工具/诊断函数等；并修复审计确认的历史坑，包括错误大小缓存文件跳过、`seedVersion` 绕过计费准入、无效 URL 静默丢项、进度回退/聚合字段缺失、stalled 不可达、C ABI 每句柄回调竞态、早失败缺少终帧、关闭竞态、非 UTF-8 `.part` 路径与 native 原子写缺口。
- NodeStoneClient 已切换到本重写核心并完成真实网络验收：compass 清单刷新（revision 5，25 个种子）、`minecraft-1.0-full` 完整 487 文件/53,782,490 字节下载、通过 loopback-only IP filter 排除 Web 种子后的本地做种回取（服务端读计数增量 53,782,490 字节）及 30 分钟做种稳定运行；测试细节见[测试说明](testing.md)。
- 文档：本组 0.5 文档（[架构说明](architecture.md)、[测试说明](testing.md)、[C ABI v5 参考](c-api-v5.md)、本文档）以及更新后的根目录 [README](../README.md) 与[文档索引](README.md)；Java（JNI）与 .NET 绑定已迁移到 `nodestone5` 并进入 CI/release。

## 仍待完成与已知缺口

- **引擎平台**：发布流水线与 CI 已验证 Linux x64、Windows x64、macOS arm64；其他架构（Linux arm64、macOS x64、Windows arm64 等）未发布。
- **绑定**：Java 与 .NET 已进入 Linux/Windows CI 与三平台 release 流程；macOS CI 不运行绑定冒烟（release dry-run 会运行），绑定层压力与跨语言一致性测试仍缺；C 冒烟 `c/tests/smoke.c` 已加入三平台 CI。
- **CI 与发布**：0.5 三平台 CI、release dry-run（run `50366664539`）与打包验证通过；`native-v0.5.0-pre.1` 标签触发 SDK 发布，Client 发布 pin 后由 `v0.5.0-pre.1` 触发。发布前无需再改 0.5 工作流。
- **验收门槛**：离线端到端矩阵仍不完整（多 Provider、代理/SOCKS5、低速与超时、混合批处理、CLI、重启、额度的细粒度边界等）；真实网络完整下载、回环做种/回取和 30 分钟做种已手动通过，但跨公网对等节点、Linux/macOS 真实网络、性能/进度回归对比尚未覆盖。
- **文档与技术债**：0.4 遗留文档（`docs/` 中的 building、c-api、seeding、design 等）保留为历史参考，存在预置的 lint 报错/警告，未在 0.5 范围内修复；Java 与 .NET 绑定 README 已按 ABI 5 更新。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
