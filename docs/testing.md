# 测试说明

本文记录 `0.5.0-pre.1` 预发布工作树的测试分层、真实命令、环境要求、当前覆盖范围与已知缺口。测试数量与状态以 2026-12-19 的仓库为准。

## 测试分层

| 层 | 位置 | 说明 |
| --- | --- | --- |
| 核心单元测试 | `crates/nodestone-core/src` | 各模块内的 `#[test]`，覆盖配置、错误码、URL/NSFID、清单、签名、版本、种子解析、取消与存储辅助逻辑 |
| 核心集成测试 | `crates/nodestone-core/tests` | `client_direct.rs`、`client_torrent.rs`、`client_seed.rs`、`http_config.rs` 与 `torrent_protocol.rs`，使用本地临时目录、离线夹具与回环网络 |
| 引擎集成测试 | `crates/nodestone-engine/tests/engine.rs` | 真实链接 libtorrent 的会话测试，使用无 Tracker 的 v1 双文件夹具与回环做种/下载 |
| C ABI 测试 | `crates/nodestone-capi/src/tests.rs` | 通过 JSON 操作调用 `nodestone5`，覆盖 ABI 版本、结构化错误、批量结果、进度终帧、取消、并发句柄、回调生命周期与日志 |
| Client 仓库本地测试 | `C:/build/wt-client-050` 的 `nodestone-cli` 与 `nodestone-matrix` | 命令行、矩阵单元测试、本地矩阵与超时测试；不访问真实网络 |
| 真实网络矩阵 | Client 仓库的 `nodestone matrix run` | 手动发布前门槛，不属于自动化单元/集成测试 |

最新本地运行结果（2026-12-19）：`nodestone-core` 库单元测试 44 项、集成测试 `client_direct` 1 项、`client_seed` 4 项、`client_torrent` 4 项、`http_config` 6 项、`torrent_protocol` 5 项，`nodestone-engine` 7 项与 `nodestone-capi` 11 项均通过；Client 工作区 33 项本地测试通过。测试环境需要下列工具链；`nodestone-core` 依赖 `nodestone-engine`，因此即使只运行核心测试，也会构建并链接引擎与 libtorrent。

## 环境准备

- Windows + MinGW（MSYS2 UCRT64 提供的 `g++` 等工具；仅支持 `*-windows-gnu` 目标）。
- Rust 1.74 及以上。
- libtorrent 安装与依赖、Boost、OpenSSL 位于工具链根目录。默认根目录为 `_toolchain`，可用 `NODESTONE_TOOLCHAIN_ROOT` 覆盖；C++ 编译器可用 `CXX` 指定。`crates/nodestone-engine/build.rs` 负责编译 `native/engine/ns5e_engine.cpp`、动态链接 `torrent-rasterbar`、OpenSSL 与系统库，并把运行时 DLL 复制到测试可执行文件旁。
- 在 SDK 仓库根目录（本工作树为 `C:/build/wt-sdk-050`）运行 Cargo 命令。真实网络矩阵另需网络与清单源。

```bash
export NODESTONE_TOOLCHAIN_ROOT="C:/path/to/toolchain"
```

## 运行命令

### SDK 工作区

```bash
cd /c/build/wt-sdk-050
cargo test --workspace
```

按包单独运行：

```bash
cargo test -p nodestone-core --lib          # 核心单元测试
cargo test -p nodestone-core --tests        # 核心集成测试（direct/torrent/seed/protocol）
cargo test -p nodestone-engine --tests      # 引擎集成测试
cargo test -p nodestone-capi                # C ABI 测试
```

### Client 仓库本地测试

```bash
cd /c/build/wt-client-050
cargo test --workspace
```

当前本地测试共 33 个：CLI 10 个、矩阵单元测试 8 个、`tests/matrix.rs` 13 个、`tests/timeout.rs` 2 个。它们不访问真实网络；矩阵的运行参数、输出与夹具说明见该仓库的 `docs/matrix.md`。

### 真实网络矩阵（手动发布前门槛）

在 Client 仓库中构建并运行矩阵（`plain` 为 ureq 并行 HTTP 引擎，`ns` 为 SDK 引擎）：

```bash
cd /c/build/wt-client-050
cargo build --release --target x86_64-pc-windows-gnu
./target/x86_64-pc-windows-gnu/release/nodestone.exe matrix info
./target/x86_64-pc-windows-gnu/release/nodestone.exe matrix run --engine plain --sources origin
./target/x86_64-pc-windows-gnu/release/nodestone.exe matrix run --engine ns --sources origin
```

`matrix run` 支持 `--rounds`、`--sources origin|mirror|both`、`--max-files`、`--max-bytes`、`--timeout`（默认 600，0 表示不设超时）、`--stall-timeout`（仅 `ns`，0 表示默认 30 秒，负值关闭停滞判定）、`--keep`、`--out`、`--dry-run`、`-v`/`-vv` 与 `--work-dir`（或环境变量 `NODESTONE_MATRIX_WORK`）。构建与运行矩阵需要与 SDK 相同的 MinGW 与引擎工具链环境。

2026-12-19 已完成的本地真实网络验证：Client `manifest` 成功刷新真实 compass 清单，revision 5（25 个 torrents）；`matrix ... files minecraft-1.0-full` 得到 487 个文件、共 51.3 MiB；`matrix run` 实际下载 3 个文件共 2.3 MiB（`ns` cells 3/32/64/128 与 `plain` 对比）成功。完整 51.3 MiB 版本下载、另一客户端回取与至少 30 分钟做种尚未运行。

## 当前覆盖内容

- 核心集成：`client_direct.rs` 1 个测试；`client_torrent.rs` 4 个；`client_seed.rs` 4 个；`http_config.rs` 6 个；`torrent_protocol.rs` 5 个。它们使用离线夹具与本地回环，验证直接文件、HTTP 配置与代理/TLS 选项、种子协议、客户端下载与做种流程。
- 引擎：`tests/engine.rs` 共 7 个测试，覆盖版本与静态断言、夹具解析与垃圾输入拒绝、会话生命周期与错误映射、文件选择对所需字节数的影响、快速恢复与会话状态持久化、回环做种与下载、带删除文件的移除以及恢复数据与错误种子的拒绝。
- C ABI：11 个测试函数，覆盖 ABI 与版本字符串、基本操作的打开与结构化错误、`download_files` 的顺序结果与进度终帧、取消句柄的预检查与在回调中取消、错误/关闭调用期间进度终帧与在回调中关闭、NULL/非法 UTF-8/畸形 JSON/超大输入、共享句柄的并发调用、`seed_version` 的操作接线与输入校验、上传策略与网络计费状态操作接线、代理/TLS 选项解析与校验，以及日志回调在调用线程同步触发且返回后不再回调。
- 绑定：Java 与 .NET 绑定已迁移到 `nodestone5` 并在 Windows 本地验证：Java 编译与 smoke 通过；.NET SDK 10.0.405 下编译通过，`Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 退出码 0。两者尚未纳入 0.5 CI，Linux/macOS 未验证。
- 引擎测试夹具是无 Tracker 的 v1 双文件种子；核心种子协议测试覆盖 v2 解析。测试不需要外部网络或真实 Mojang 服务。

## 已知缺口

- 计划文档中的离线端到端矩阵（包括多 Provider 清单、代理与 SOCKS5、低速与超时、混合批处理、CLI 流程、重启恢复、每日额度边界、进度线程归属等）尚未形成完整自动化套件，当前只有上述核心、引擎、C ABI 与 Client 本地测试。
- 真实网络验收目前只完成部分本地验证（compass 清单刷新到 revision 5、`files minecraft-1.0-full` 列出 487 个文件 / 51.3 MiB、`matrix run` 下载 3 个文件共 2.3 MiB）；完整 51.3 MiB 版本下载、另一客户端回取、至少 30 分钟做种稳定性、性能/进度回归对比以及发布前完整 workspace/绑定复跑仍待完成，也未纳入自动化套件。
- Java 与 .NET 绑定已迁移到 `nodestone5` 并在 Windows 本地通过编译/smoke 验证，但尚未纳入 0.5 CI，Linux/macOS 未验证，也没有绑定层压力/跨语言验收测试。C 层没有独立的 C 冒烟测试（目前由 Rust 编写的 C ABI 测试覆盖）。
- 0.5 的 Linux/macOS 引擎构建与 CI 工作流尚未添加，现有工作流仍是 0.4 配置。
- 未实现的功能没有对应测试：`fail_fast` 与 `max_parallel_torrents` 尚未生效，`detect_network_cost` 不做自动探测，磁力链接投递被明确拒绝，`set_options` 返回“不支持”错误；测试不应假定这些行为已经存在。
- 0.4 遗留文档存在若干预置的 lint 报错与警告（行数预算、旧语言标签、旧版本字面量等），不属于 0.5 测试范围。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
