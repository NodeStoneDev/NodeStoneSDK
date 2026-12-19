# Nodestone 客户端 SDK（Rust 核心预发布）

**状态：`0.5.0-pre.1` 预发布，尚不稳定。** 0.5 系列把核心改写为 Rust：`nodestone-core` 负责协议、清单、HTTP、存储、解析、做种状态与客户端门面；`nodestone-engine` 通过一层极薄的 C++ shim（`native/engine`，基于 libtorrent）提供 BitTorrent 会话；对外保留一个窄的 JSON C ABI（`nodestone5`，generation 5）。清单签名、NSFID 归一化、NCP 协议与文件解析语义保持不变，0.4 的 C++ 实现与旧 ABI 冻结在仓库中，仅作历史参考。

0.4 的 C++ 核心、C ABI（`nodestone`）与旧文档仍在仓库中，但 0.5 的构建、测试与发布不再使用它们。Java 与 .NET 绑定均已迁移到 `nodestone5`；Linux x64 与 Windows x64 CI 会构建并运行 C、Java、.NET 冒烟，macOS arm64 CI 运行 Rust 与 C 冒烟，三平台发布流水线另会构建并打包 Java 与 .NET 绑定。Windows 本地也已在 .NET SDK 10.0.405 下验证 `Nodestone.Sdk.Smoke` 与 `Nodestone.Sdk.SeedingSmoke`。

## 已实现能力

- 清单与防回滚：多 Provider 命名空间合并，minisign/Ed25519 验签后才解析，带修订号下限与本地缓存；`refresh_manifest`。
- 文件解析与下载：按已签名清单把 Mojang 原始 URL 解析为文件落点；支持整文件（直链、内嵌、URL 形式）与 BitTorrent v2 种子；批量请求按输入顺序返回逐项结果，支持 `fail_fast`、`max_parallel_torrents` 与磁力元数据投递，单项失败不终止整批（除非开启 `fail_fast`）。
- BitTorrent 引擎：窄 shim 只负责 libtorrent 会话的机械操作，Rust 侧轮询状态，跨 C ABI 无回调、不保留传入指针。
- 做种：`seed_torrent`、`seed_version`、`service_seed`；快速恢复（fastresume）带指纹校验；按日上传额度、全局限速、计费网络准入策略与 `detect_network_cost` 自动探测；`pause_seed`/`resume_seed`/`stop_seed` 与状态查询。
- HTTP：reqwest + rustls 系统根证书；系统代理或显式 HTTP/SOCKS5 代理；额外 PEM 根证书；连接与静默读取超时；取消可中断连接与读取；可重试状态/传输错误按 `Retry-After` 或退避重试，下载带低速与磁盘空间检查。
- 取消与进度：所有阻塞调用在调用线程同步执行，回调也在调用线程同步触发、返回后不再回调；取消通过 `CancelHandle` 协作式生效，进度最终以 `terminal:true` 帧收尾。
- 存储：SQLite 缓存（`<cache_dir>/.nodestone/cache/nsci.db`）与种子缓存目录沿用 0.4 布局；记录修订号、每日上传量与展开结果。
- C ABI：`include/nodestone5/ns5.h` 暴露 JSON 操作与 JSON 结果，供 C、Java（JNI）、.NET 等绑定使用。

## 预发布已知限制

- 当前版本仍为 `0.5.0-pre.1`，预发布期间 API/ABI 仍可能调整；0.4 的旧 C++ 核心与旧 ABI 仅作历史参考，不与 0.5 混用。
- BitTorrent 引擎与运行时已在 Linux x64、Windows x64、macOS arm64 的 0.5 CI/发布流水线中构建并通过测试；其他目标架构未发布。
- Java/.NET 绑定已完成本地与 Linux/Windows CI 冒烟，macOS 仅在 release 流水线构建并 smoke；绑定层压力与跨语言一致性测试仍有限。
- 真实公网对等节点、Linux/macOS 真实网络下载、性能回归与部分离线端到端矩阵仍是手动或未覆盖项；测试细节见[测试说明](docs/testing.md)。

## 工作区布局

| 路径 | 说明 |
| --- | --- |
| `crates/nodestone-core` | Rust 核心库：协议清单/签名/版本/URL/种子、HTTP、SQLite 存储、注册表、客户端 |
| `crates/nodestone-engine` | libtorrent 的私有 `ns5e` C ABI 安全封装（唯一链接 libtorrent 的 crate） |
| `crates/nodestone-capi` | `nodestone5` C ABI 动态库与静态库（JSON 操作分发） |
| `native/engine` | C++ libtorrent 会话 shim 与私有头文件 `ns5e.h` |
| `include/nodestone5/ns5.h` | 对外 C ABI 头文件（generation 5） |
| `bindings/` | Java、.NET 绑定（均已迁移到 `nodestone5` 并在 Windows 本地验证）；`bindings/rust` 是 0.4 包装，已排除在 0.5 workspace 之外 |
| `src/`、`CMakeLists.txt`、`include/nodestone/` | 冻结的 0.4 C++ 核心、旧 ABI、旧 CMake 构建 |
| `docs/` | 文档索引；0.5 新文档与 0.4 遗留文档并列 |

## 构建与测试

环境要求：Rust 1.74 及以上、CMake/Ninja、C++17 工具链，以及 libtorrent（`torrent-rasterbar`）、Boost、OpenSSL、SQLite、zlib。Linux、macOS、Windows 的准确依赖安装与构建命令见 `.github/workflows/ci.yml` 与 `.github/workflows/native-release.yml`。Windows 本地开发使用 MSYS2 UCRT64 + MinGW，工具链根目录默认 `_toolchain`（可用 `NODESTONE_TOOLCHAIN_ROOT` 覆盖，C++ 编译器可用 `CXX` 指定）；也可用 `NODESTONE_LIBTORRENT_PREFIX`、`NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX` 分别指定库路径。

```bash
export NODESTONE_TOOLCHAIN_ROOT="C:/path/to/toolchain"
cargo build --workspace
cargo test --workspace
```

当前工作区的 Rust 测试全部通过。`cargo test --workspace` 覆盖 `nodestone-core` 的单元、与 0.4 对照的 parity 集成测试、`nodestone-engine` 集成测试与 `nodestone-capi` 测试；测试细节与真实网络矩阵见[测试说明](docs/testing.md)。

## CI 与发布

- `.github/workflows/ci.yml`：Linux x64 与 Windows x64 构建固定版本的 libtorrent、运行 fmt/clippy/全部 Rust 测试、C ABI 冒烟、Java 与 .NET 绑定冒烟；macOS arm64 运行构建、fmt/clippy、全部 Rust 测试与 C ABI 冒烟。
- `.github/workflows/native-release.yml`：推送 `native-v*` 标签时在三平台构建 Release 测试与打包产物，并由 `publish-github-release` 发布 GitHub Release；`workflow_dispatch` 无 `release_tag` 时仅做 dry-run，不上传发布物。
- 2026-12-19 的三平台 CI 与 release dry-run 均通过。0.5 流水线不依赖 0.4 的 `NODESTONE_BUILD_BINDINGS` 开关。

## 文档

- [架构说明](docs/architecture.md)
- [测试说明](docs/testing.md)
- [C ABI v5 参考](docs/c-api-v5.md)
- [0.5 重写路线与状态](docs/rewrite-0.5.md)
- [文档索引（含 0.4 遗留文档）](docs/README.md)

## 许可证

Apache-2.0。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
