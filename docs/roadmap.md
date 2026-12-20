# 维护路线与待办

本文从维护者视角列出当前已完成能力、平台与持续集成现状以及后续待办。验证命令、测试分层与本地环境要求见 [testing.md](testing.md)，模块职责与边界见 [architecture.md](architecture.md)。当前版本为预发布 `0.5.0-pre.2`，状态核对日期为 2026-12-20。

## 已完成能力

- **Rust 核心**：`crates/nodestone-core` 提供清单解析与签名校验、URL 与 NSFID、种子解析、HTTP 客户端、SQLite 存储、多提供方注册表、下载编排、做种策略、上传额度与客户端状态，并对接私有引擎边界。
- **引擎与固定依赖**：`crates/nodestone-engine` 与 `native/engine` 封装 libtorrent 2.x 会话，采用无回调的私有接口；libtorrent 源码通过锁定文件与拉取脚本固定在 fork 提交，机制见 [libtorrent-patch.md](libtorrent-patch.md)。
- **C ABI 0**：`include/nodestone/nodestone.h` 与 `crates/nodestone-capi` 导出 `nodestone_*` 符号，以 JSON 信封传递请求与结果；句柄、取消、同步回调、进度终态帧与错误映射已有自动化测试，C 冒烟测试可在三平台独立编译运行。
- **语言绑定**：Java JNI 绑定与 .NET `Nodestone.Sdk` 绑定均已构建，并带有冒烟与做种冒烟测试工程。
- **离线测试与基线**：`crates/nodestone-core/tests/e2e_offline_matrix.rs` 与 `e2e_recovery.rs` 覆盖多提供方、缓存、代理、限速、计费、批量并发、做种、重启恢复与磁盘空间预检；`crates/nodestone-capi/tests/` 与 `scripts/benchmark.sh` 提供 C ABI 集成测试和回环性能基线。
- **发布与打包**：`scripts/package-050.sh` 负责把已构建产物整理为 native、java、dotnet 三类发布包并收集运行时依赖；发布工作流覆盖 Linux x64/arm64、Windows x64 与 macOS arm64/x64，标签发布时调用打包脚本，由 `verify` 任务校验归档后再创建预发布或正式发布。

## 平台与验证现状

| 范围 | Linux x64 / arm64 | Windows x64 | macOS arm64 / x64 |
| --- | --- | --- | --- |
| 持续集成 `ci.yml` | Rust 格式、Clippy 与工作区测试；C 冒烟；Java 与 .NET 绑定构建及冒烟 | 与 Linux 相同的 Rust、C 与绑定步骤 | 与 Linux 相同的 Rust、C 与绑定步骤 |
| 发布 `native-release.yml` | release 构建与测试；C 冒烟；Java 与 .NET 构建测试；打包 | 同左 | 同左 |
| 发布产物 | native、java、dotnet 三类归档及校验文件 | 同左 | 同左 |

发布工作流在推送 `native-v*` 标签时执行打包、逐平台归档校验并发布；手动触发只构建、校验并上传工作流产物，不创建发布。带后缀的版本号会自动标记为预发布。持续集成还覆盖分支推送与拉取请求，当前在 Linux x64/arm64、Windows x64 与 macOS arm64/x64 上执行。

## 待办与缺口

### 平台与发布

1. **Windows arm64 与其他平台**：当前构建与发布矩阵为 Linux x64/arm64、Windows x64、macOS arm64/x64；Windows arm64 等平台尚未验证或发布，构建脚本只声明支持 Windows GNU、Linux 与 macOS 目标。需要评估工具链与交叉构建方案后再加入工作流。
2. **归档安装冒烟**：`verify` 任务已解包检查布局、动态库标识、运行时依赖闭包与 ABI 标识，但尚未在干净环境实际编译并运行 C/Java/.NET 冒烟；可继续扩展为安装后的运行验证。

### 离线端到端测试

3. **剩余异常与长时场景**：现有离线矩阵已覆盖多提供方回退、缓存与修订回滚、代理与超时、限速、计费、批量并发、上传额度、跨进程恢复、反复创建销毁、磁盘空间不足预检与 `service_seed` 停滞；仍需补充长时间做种稳定性、真实磁盘配额下的 ENOSPC、已有元数据且低速豁免边界的组合场景，以及在慢速或不可靠网络上运行完整离线矩阵的定期任务。
4. **强化绑定层一致性与压力测试**：Java 与 .NET 原有冒烟工程之外，需要把跨语言结果与错误映射一致性、共享句柄并发调用、跨线程取消、回调隔离与大 JSON 边界输入固化为可重复执行的离线测试，并在三平台 CI 中运行。

### 真实网络与稳定发布

5. **沉淀人工真实网络验收**：真实清单刷新、完整下载、回环做种回取、长时间做种与跨公网对等节点仍主要靠人工验收，自动化测试保持离线。应把人工验收整理为可重复执行的检查清单或脚本，记录网络环境、命令、耗时与结果，并明确 Linux 与 macOS 的真实网络验证缺口；如需定期运行，应使用独立于常规持续集成的任务并显式允许公网访问。
6. **建立性能回归门槛**：`scripts/benchmark.sh` 已提供回环 HTTP 与 libtorrent 的 JSON 基线；后续应在固定硬件与参数下采集各平台数据，确定吞吐、进度帧频率、回调开销与做种上传速率的可接受波动范围，再决定是否纳入发布前检查。
7. **筹备首个稳定版本**：当前仍为预发布，稳定版本发布前需要关闭上述覆盖缺口，复核 C ABI 0 的接口与错误码稳定性，在干净环境验证三平台归档，并同步更新文档与检查项。若需要不兼容调整，应在稳定发布前提升 ABI 版本并同步更新库名与文档。

适用 SDK 0.5.0-pre.2 · 最后核对 2026-12-20
