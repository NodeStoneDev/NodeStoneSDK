# 测试说明

本文记录 `0.5.0-pre.1` 预发布工作树的测试分层、真实命令、环境要求、当前覆盖范围与已知缺口。测试数量与状态以 2026-12-19 的仓库为准。

## 测试分层

| 层 | 位置 | 说明 |
| --- | --- | --- |
| 核心单元测试 | `crates/nodestone-core/src` | 各模块内的 `#[test]`，覆盖配置、错误码、URL/NSFID、清单、签名、版本、种子解析、取消与存储辅助逻辑 |
| 核心集成测试 | `crates/nodestone-core/tests` | `client_direct.rs`、`client_torrent.rs`、`client_seed.rs`、`client_parity.rs`、`config_parity.rs`、`http_config.rs`、`http_parity.rs`、`metadata_parity.rs` 与 `torrent_protocol.rs`，使用本地临时目录、离线夹具与回环网络 |
| 引擎集成测试 | `crates/nodestone-engine/tests/engine.rs` | 真实链接 libtorrent 的会话测试，使用无 Tracker 的 v1 双文件夹具与回环做种/下载 |
| C ABI 测试 | `crates/nodestone-capi/src/tests.rs` | 通过 JSON 操作调用 `nodestone5`，覆盖 ABI 版本、结构化错误、批量结果、进度终帧、取消、并发句柄、回调生命周期与日志 |
| Client 仓库本地测试 | `C:/build/wt-client-050` 的 `nodestone-cli` 与 `nodestone-matrix` | 命令行、矩阵单元测试、本地矩阵与超时测试；不访问真实网络 |
| 真实网络矩阵 | Client 仓库的 `nodestone matrix run` | 手动发布前门槛，不属于自动化单元/集成测试 |

最新本地运行结果（2026-12-19）：`cargo test --workspace` 全量通过，共 133 个测试函数——`nodestone-core` 库单元测试 54 项；集成测试 `client_direct` 1 项、`client_parity` 7 项、`client_seed` 5 项、`client_torrent` 4 项、`config_parity` 4 项、`http_config` 6 项、`http_parity` 19 项、`metadata_parity` 2 项、`torrent_protocol` 5 项；`nodestone-engine` 12 项与 `nodestone-capi` 14 项（12 个 C ABI 测试函数加 2 个 wire 单元测试）。Client 工作区 33 项本地测试通过。发布时的 Linux x64、Windows x64、macOS arm64 0.5 CI（run `50366553952`）与三平台 release dry-run（run `50366664539`）均通过：Linux/Windows 覆盖 C、Java、.NET 冒烟，macOS 覆盖 Rust 与 C 冒烟，发布流水线三平台均覆盖 Java/.NET。`nodestone-core` 依赖 `nodestone-engine`，因此即使只运行核心测试，也会构建并链接引擎与 libtorrent。

## 环境准备

- Rust 1.74 及以上。
- CMake、Ninja、C++17 工具链，以及 libtorrent（`torrent-rasterbar`）、Boost、OpenSSL、SQLite、zlib。
- Windows 本地开发使用 MSYS2 UCRT64 + MinGW：libtorrent、Boost、OpenSSL 位于工具链根目录（默认 `_toolchain`，可用 `NODESTONE_TOOLCHAIN_ROOT` 覆盖，C++ 编译器可用 `CXX` 指定），`build.rs` 会把运行时 DLL 复制到测试可执行文件旁。Linux/macOS 可用 `NODESTONE_LIBTORRENT_PREFIX`、`NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX` 指向依赖；三平台 CI 脚本会从固定版本源码构建 libtorrent 并设置这些变量。
- 在 SDK 仓库根目录（本工作树为 `C:/build/wt-sdk-050`）运行 Cargo 命令。真实网络矩阵另需网络与清单源。

```bash
export NODESTONE_TOOLCHAIN_ROOT="C:/path/to/toolchain"
```

CI 的三平台环境与命令以 `.github/workflows/ci.yml` 为准；本地 Linux/macOS 可参考其中的 `Install native dependencies`、`Build pinned libtorrent (shared)` 与 `RUSTFLAGS` 步骤。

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

### C ABI 冒烟

三平台 CI 以 `c/tests/smoke.c` 独立验证 C 头文件与动态库；本地在 SDK 根目录可用编译后的 `libnodestone5` 运行：

```bash
cc -std=c11 -Wall -Wextra -Werror c/tests/smoke.c -Iinclude -Ltarget/debug -lnodestone5 -o c-smoke
./c-smoke /tmp/nodestone-smoke-root
```

Windows 下需把 `target/debug` 与 libtorrent/OpenSSL 的 DLL 目录加入 `PATH`。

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

2026-12-19 已完成的真实网络验收：

- Client `manifest` 成功刷新真实 compass 清单，revision 5（25 个 torrents）；`matrix ... files minecraft-1.0-full` 得到 487 个文件。
- Client CLI 完成 `minecraft-1.0-full` 的完整 487 个文件下载：实际落盘 53,782,490 字节，失败 0；报告中的 `total_size` 79,364,096 是种子元数据口径（含 padding 条目），与有效文件字节数不同。
- 做种/回取：服务端进程对 `minecraft-1.0` 做种；通过 loopback-only IP filter 排除清单中的 Web 种子源后，第二个客户端重新下载同一版本仍成功（487 个文件）。服务端 Windows IO `ReadTransferCount` 从 474,738,326 增至 528,520,816，增量恰为 53,782,490 字节，证明数据来自本地做种进程而非 Web 种子。做种 30 分钟（02:35:16–03:05:16）期间进程保持存活、无崩溃，结束时约 27 MB 工作集、12 线程、303 句柄，累计 CPU 约 9 秒；测试后已正常停止。
- 未覆盖：跨公网的其他做种客户端、Linux/macOS 上的真实网络下载、性能对比与大文件压力矩阵。

## 当前覆盖内容

- 核心集成：`client_direct.rs` 1 个测试；`client_parity.rs` 7 个；`client_seed.rs` 5 个；`client_torrent.rs` 4 个；`config_parity.rs` 4 个；`http_config.rs` 6 个；`http_parity.rs` 19 个；`metadata_parity.rs` 2 个；`torrent_protocol.rs` 5 个。它们使用离线夹具与本地回环，验证直接文件、批量/并行与 fail-fast 语义、选项默认值与运行时更新、HTTP 重试/低速/重定向/磁盘预检、元数据校验缓存、种子协议、客户端下载与做种流程。
- 引擎：`tests/engine.rs` 共 12 个测试，覆盖版本与静态断言、夹具解析与垃圾输入拒绝、会话生命周期与错误映射、会话配置、文件选择对所需字节数的影响、快速恢复与会话状态持久化、回环做种与下载、带删除文件的移除、恢复数据与错误种子的拒绝、网络成本探测与自动代理错误路径。
- C ABI：12 个测试函数，覆盖 ABI 与版本字符串、基本操作的打开与结构化错误、`download_files` 的顺序结果与进度终帧、取消句柄的预检查与在回调中取消、错误/关闭调用期间进度终帧与在回调中关闭、NULL/非法 UTF-8/畸形 JSON/超大输入、共享句柄的并发调用、`seed_version` 的操作接线与输入校验、上传策略与网络计费状态操作接线、代理/TLS 选项解析与校验，以及日志回调在调用线程同步触发且返回后不再回调；另有 2 个 wire 单元测试覆盖监听端口归一化与批量结果校验计数的序列化。
- C 冒烟：`c/tests/smoke.c` 在三平台 CI 与三平台 release 流水线中编译运行，覆盖版本、空批量的终帧输出和基本错误路径。
- 绑定：Java 与 .NET 在 Linux/Windows CI 与三平台 release 流水线中构建并运行 smoke；Windows 本地另外用 .NET SDK 10.0.405 验证 `Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke` 退出码 0，Java 本地也验证了 Smoke/SeedingSmoke。
- 引擎测试夹具是无 Tracker 的 v1 双文件种子；核心种子协议测试覆盖 v2 解析。测试不需要外部网络或真实 Mojang 服务。

## 已知缺口

- 计划文档中的离线端到端矩阵（包括多 Provider 清单、代理与 SOCKS5、低速与超时、混合批处理、CLI 流程、重启恢复、每日额度边界、进度线程归属等）尚未形成完整自动化套件，当前只有上述核心、引擎、C ABI 与 Client 本地测试。
- 真实网络验收已完成上述完整下载、回环做种/回取与 30 分钟做种，但仍是手动门槛，未纳入自动化；性能/进度回归对比、跨公网对等节点和 Linux/macOS 真实网络验证仍待完成。
- Java 与 .NET 绑定虽已进入三平台 CI/release 流程，但没有绑定层压力/跨语言一致性专项测试；macOS CI 只运行 Rust 与 C 冒烟，Java/.NET 在 macOS 仅由 release 流水线构建与 smoke。
- 尚无端到端自动化覆盖的行为：`max_parallel_torrents` 的真实并行上限、`service_seed` 持续无进度后进入 `Stalled`、跨进程重启的完整下载恢复、C ABI 并发调用下的回调隔离与绑定层压力测试；这些行为的底层单元测试或局部集成测试已存在，但不能替代上述场景。
- 0.4 遗留文档存在若干预置的 lint 报错与警告（行数预算、旧语言标签、旧版本字面量等），不属于 0.5 测试范围。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
