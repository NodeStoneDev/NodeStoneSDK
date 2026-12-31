# NodeStone SDK

NodeStone SDK 是一套以 Rust 为核心的 Minecraft 内容分发与种子下载工具链，提供稳定的 C ABI、Java 绑定与 .NET 绑定，供启动器与桌面客户端集成。

## 能力概览

- **清单分发**：解析签名的 NCP 清单，按命名空间聚合多个清单源，校验 Ed25519 签名并在源不可用时按顺序回退。
- **命名空间与 modloader**：内置官方 `minecraft` 与 `modloader_fabric`、`modloader_forge`、`modloader_neoforge` 四个提供方预设（`Provider::official()`、`Config::official()`），一个客户端可同时服务原版与 modloader 文件；`list_torrents` 的每条 `TorrentListing` 带 `namespace` 字段。
- **直链与种子下载**：通过 libtorrent 2.x 下载磁力链接、`.torrent` 种子与 web seed，支持断点续传、本地缓存和完整性校验。
- **上传与做种**：支持下载期上传开关、网络计费状态、上传速率与每日配额控制，支持种子计划、版本目录就地做种与恢复。
- **多语言接入**：C ABI 0 动态库 `nodestone`，Java JNI 绑定 `nodestone_jni`，.NET 绑定 `Nodestone.Sdk`。

## 仓库结构

| 路径 | 说明 |
| --- | --- |
| `crates/nodestone-core/` | 协议、HTTP、存储、下载编排、做种策略与客户端状态（Rust） |
| `crates/nodestone-engine/` | 封装 libtorrent 的本机引擎垫片绑定（Rust `cc` 构建），内含 `native/engine/` 无回调垫片源码 |
| `crates/nodestone-capi/` | 公开 C ABI 0，导出 `nodestone_*` 符号与 JSON 接口 |
| `c/` | C 语言冒烟测试 `c/tests/smoke.c` |
| `bindings/java/` | Java JNI 绑定与 `SmokeTest`、`SeedingSmokeTest` |
| `bindings/android/` | Android arm64 AAR 的 Gradle 工程、信任锚桥接与做种前台服务辅助类 |
| `bindings/dotnet/` | .NET 绑定 `Nodestone.Sdk` 与冒烟测试工程 |
| `bindings/test-fixtures/` | 绑定测试使用的离线夹具 |
| `include/nodestone/nodestone.h` | 公开 C ABI 头文件 |
| `cmake/` | libtorrent 锁定信息与补丁目录 `fork-pending/` |
| `scripts/` | 拉取 libtorrent、打包发布产物与文档检查脚本 |

## C ABI 0

公开 ABI 的头文件是 `include/nodestone/nodestone.h`，库名为 `nodestone`。SDK 当前稳定版本为 0.5.4，ABI 版本为 0：

| 平台 | 共享库 | 说明 |
| --- | --- | --- |
| Windows | `nodestone.dll` | MinGW/clang 导入库 `libnodestone.dll.a`、MSVC 导入库 `nodestone.lib` |
| Linux | `libnodestone.so.0` | SONAME 为 `libnodestone.so.0`，附带 `libnodestone.so` 符号链接 |
| macOS | `libnodestone.0.dylib` | install name 为 `@rpath/libnodestone.0.dylib`，附带 `libnodestone.dylib` 符号链接 |

`nodestone_abi_version()` 返回 `NODESTONE_ABI_VERSION`（值为 `0`）。ABI 0 内的符号与 JSON 模式保持稳定；任何不兼容变更都必须提升 ABI 版本。调用约定见 [docs/c-api-v0.md](docs/c-api-v0.md)。

下载控制沿用 ABI 0 的 JSON 增量扩展：`download_rate_limit` 限制 libtorrent 的 peer/web-seed 流量（直链 HTTP 不受影响）；`enable_peers` 与 `enable_web_seeds` 可独立开关，关闭后断开对应连接并保留 web-seed 候选源；默认 `max_web_seed_connections` 为 64。运行期可用 `set_download_rate_limit`、`set_download_threads`、`set_peers_enabled`、`set_web_seeds_enabled` 调整，参数与行为见 [docs/c-api-v0.md](docs/c-api-v0.md)。

公开 C ABI 只提供 `diagnostics` 操作返回快照（字段见 [docs/c-api-v0.md](docs/c-api-v0.md)）。更细的诊断只通过 Rust `nodestone-core` 的 `Client` 提供，不进入公开 C ABI：`set_diagnostic_sink` 接收直链 HTTP 的 hop、重定向、响应与重试事件；`live_diagnostics` 返回会话、torrent、peer、web seed 与 NS 调度器快照；`set_engine_diagnostics`、`take_engine_diagnostics_events` 与 `active_http_requests` 分别用于 libtorrent 事件队列、增量事件和进行中的直链请求。诊断关闭时不启动采样、不保留事件；Client 的日志格式与持久化由上层负责。

## 构建

环境要求：Rust 1.89 及以上、支持编译引擎垫片的 C 编译器（Windows GNU 使用 MSYS2 UCRT64 的 GCC，gnullvm 使用 clang，Linux/macOS 使用系统编译器），Java 绑定需要 JDK 17；.NET 绑定构建仓库里的示例与测试需要 .NET SDK 8 及以上（`Nodestone.Sdk` 程序集本身为 `netstandard2.0`，可被 .NET Framework 4.7.2+ 与 .NET 6+ 引用）。libtorrent、Boost 与 OpenSSL 的预编译原生包由 `libtorrent-ns-sys` 获取，普通构建无需手工准备前缀。

拉取固定提交的 libtorrent 源码并按 `cmake/fork-pending/` 应用补丁：

```bash
scripts/fetch-libtorrent.sh /path/to/libtorrent-src
```

### Rust 工作区

`crates/nodestone-engine` 的构建脚本读取 `libtorrent-ns-sys` 导出的 `DEP_LIBTORRENT_NS_SYS_*` 元数据，不再扫描 `_toolchain`。`libtorrent-ns-sys` 会按目标平台下载并校验包含 libtorrent、Boost 与 OpenSSL 的原生包；可用 `NODESTONE_LIBTORRENT_NS_PREFIX` 指向自行构建的原生前缀。Windows 上构建脚本会把 libtorrent 与编译器运行库 DLL 暂存到 Cargo 可执行文件旁，便于 `cargo run`/`cargo test`；发布程序时需把这些 DLL 随 exe 一起分发。详见 [docs/building.md](docs/building.md)。

```bash
cargo build --workspace
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

### C 冒烟测试

构建工作区后，用普通 C 编译器编译 `c/tests/smoke.c` 并链接 `nodestone`：

```bash
cc -std=c11 -Wall -Wextra -Werror c/tests/smoke.c -Iinclude -Ltarget/debug -lnodestone -o c-smoke
./c-smoke /tmp/nodestone-smoke-root
```

### Java 与 .NET 绑定

Java 绑定通过 CMake 构建 JNI 库并运行 `ctest`。CMake 会自动在 `target/debug`、`target/release` 中查找 `nodestone` 动态库，非标准路径可用 `-DNODESTONE_LIBRARY=<路径>` 指定；运行时还需让 `nodestone` 及其依赖库位于加载器搜索路径中：

```bash
cargo build --workspace
cmake -S bindings/java -B build/java -G Ninja
cmake --build build/java --target nodestone_jni nodestone_java_classes nodestone_java_test_classes
ctest --test-dir build/java --output-on-failure
```

.NET 绑定构建 `Nodestone.Sdk` 及冒烟测试工程，版本号通过 `-p:NodestoneSdkVersion` 传入：

```bash
dotnet build bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet build bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke --no-build
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke --no-build -- bindings/test-fixtures/seeding
```

运行冒烟测试时设置 `NODESTONE_NATIVE_DIR=target/debug`，构建过程会把该目录下平台对应的原生库（Windows `nodestone.dll`，Linux/macOS `libnodestone.so*` 或 `libnodestone.dylib`）复制到输出目录。

## 打包与发布

`scripts/package-050.sh` 负责把已经构建好的产物整理为发布包，不执行编译。用法为 `scripts/package-050.sh <native|java|dotnet> <版本> [输出目录]`。native 包包含共享库、导入库（Windows）与头文件 `include/nodestone/nodestone.h`；java 包包含 JNI 库与 JAR；dotnet 包包含托管程序集与原生库。

持续集成由 `.github/workflows/ci.yml` 执行：每次 pull request 与推送到 `main` 时，默认在 Linux x64、Linux arm64 与 Windows x64 上运行 Rust 格式检查、Clippy、工作区测试、C 冒烟测试以及 Java 与 .NET 测试；推送到 `main`（或手动触发）时额外运行 sanitizers 与 Linux/Windows 打包布局冒烟。推送 `native-v*` 标签会触发 `.github/workflows/native-release.yml`，在 Linux x64、Linux arm64、Windows x64、Windows arm64、macOS arm64 与 macOS x64 上构建、测试并打包产物，校验归档后发布 GitHub Release；预发布 tag 仅构建 Linux x64 与 Windows x64。

## 文档

完整索引与编写约定见 [docs/README.md](docs/README.md)。常用入口按主题分组：

- 接入与使用：[五分钟快速开始](docs/quickstart.md)、[客户端指南](docs/client-guide.md)、[启动器集成](docs/launcher-integration.md)、[做种与上传控制](docs/seeding.md)
- 构建与维护：[构建指南](docs/building.md)、[测试说明](docs/testing.md)、[发布流程](docs/release-playbook.md)、[可复现构建](docs/reproducible-build.md)、[维护路线](docs/roadmap.md)
- 架构与协议：[架构说明](docs/architecture.md)、[C ABI 0 参考](docs/c-api-v0.md)、[协议映射](docs/design/protocol-mapping.md)、[libtorrent 补丁](docs/libtorrent-patch.md)

## 许可证

本项目基于 Apache License 2.0 发布，详见 [LICENSE](LICENSE)。
