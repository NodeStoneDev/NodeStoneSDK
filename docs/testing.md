# 测试

本文说明各层测试的组织方式、依赖工具链与本地验证方法。所有自动化测试都在离线夹具或本机回环网络上运行，不访问公网。

## 工具链要求

| 组件 | 要求 |
| --- | --- |
| Rust | 1.89 及以上（`rust-toolchain` 未固定时以工作区 `Cargo.toml` 的 `rust-version` 为准） |
| C 编译器 | 支持 C11 的 GCC 或 Clang；Windows 使用 MSYS2 UCRT64 的 GCC |
| CMake 与 Ninja | CMake 3.20 及以上；Java 绑定与 libtorrent 构建使用 Ninja 生成器 |
| libtorrent 依赖 | libtorrent 2.x、Boost 与 OpenSSL 3；可用 `scripts/fetch-libtorrent.sh` 拉取锁定提交后自行构建 |
| Java | JDK 17（编译 JNI 与运行 ctest） |
| .NET | .NET SDK 8 及以上（冒烟测试目标框架为 `net8.0`） |

## 测试分层

### Rust 工作区测试

```bash
cargo test --workspace
```

- **核心单元测试**：位于 `crates/nodestone-core/src` 各模块内，覆盖 URL 规范化与 NSFID、清单解析与签名、种子元数据、存储事务、配置合并、HTTP 重试与取消、上传策略等。
- **核心集成测试**：位于 `crates/nodestone-core/tests/`，包括 `async_api`、`client_direct`、`client_parity`、`client_seed`、`client_torrent`、`config_parity`、`cache_layout`、`http_config`、`http_parity`、`http_trace`、`metadata_parity`、`torrent_protocol`；使用本地夹具与回环 HTTP 服务模拟清单源、直链与种子下载，`async_api` 覆盖不依赖异步运行时的 future 封装。
- **离线端到端测试**：`e2e_offline_matrix`、`e2e_recovery`、`e2e_http_codec`、`e2e_manifest_lifecycle`、`e2e_proxy_paths`、`e2e_tracker_seed`、`e2e_transfer_failure` 与 `e2e_resume` 组合多个提供方、gzip/deflate 解码、HTTP 重定向与代理路径、清单刷新清理与未展开种子恢复、损坏的 `.resume`、指纹不匹配重检、跨进程重启、反复创建销毁、传输中断与磁盘空间不足预检；`e2e_recovery` 通过子进程 helper 模拟重启；`e2e_resume` 覆盖直链断点续传（Range/If-Range、200/416 回退与单次完整性重试）。
- **引擎测试**：`crates/nodestone-engine/tests/engine.rs` 使用真实 libtorrent 会话与本地构造的种子文件，覆盖会话生命周期、文件选择、代理配置、统计与状态轮询。
- **C ABI 测试**：`crates/nodestone-capi/src/tests.rs` 直接调用导出函数，覆盖 ABI 与版本字符串、错误对象结构、批量结果顺序、进度终态帧、取消、回调内关闭句柄、并发句柄、同步日志回调以及代理与 TLS 选项校验；`crates/nodestone-capi/tests/` 下的集成测试编译真实的 C 调用入口并覆盖离线一致性、字符串释放与重复调用，`async_jobs` 覆盖异步任务句柄的一致性。

### C 冒烟测试

`c/tests/smoke.c` 以普通 C 编译，用于验证头文件可由 C 编译器独立包含、导出符号可链接且最小调用链可用。测试不访问网络：使用一个不可达的夹具提供方打开客户端，检查版本号与 ABI 版本，执行若干只读操作、空请求批处理的进度终态帧以及未知操作返回的 JSON 错误。

```bash
cc -std=c11 -Wall -Wextra -Werror c/tests/smoke.c -Iinclude -Ltarget/debug -lnodestone -o c-smoke
./c-smoke /tmp/nodestone-smoke-root
```

在 Windows（MSYS2）中同样使用 `cc` 编译，需要把 `target/debug` 与 libtorrent 依赖 DLL 所在目录加入 `PATH`；MinGW/GCC 链接 `libnodestone.dll.a`。`scripts/smoke-package.sh` 在检测到 MSVC 时还会用 `nodestone.lib` 与打包的头文件、DLL 编译并运行同一份 C 冒烟测试；[smoke-msvc-package.sh](../scripts/smoke-msvc-package.sh) 也可单独对一个解包目录执行该检查。Linux 与 macOS 运行时需让 `target/debug` 中的动态库可被加载，例如设置 `LD_LIBRARY_PATH` 或 `DYLD_LIBRARY_PATH`。

### Java 绑定测试

Java 测试通过 CMake 构建后由 ctest 运行：

```bash
cmake -S bindings/java -B build/java -G Ninja
cmake --build build/java --target nodestone_jni nodestone_java_classes nodestone_java_test_classes
ctest --test-dir build/java --output-on-failure
```

- `SmokeTest`：无网络、无夹具，验证 JNI 库加载与基本调用。
- `SeedingSmokeTest`：基于 `bindings/test-fixtures/seeding` 验证做种相关接口。
- `OfflineConsistencyTest`：通过本地回环服务与夹具校验 Java 与 C ABI 的 ABI 版本、静态信息、错误码、NSFID 规范化、离线失败矩阵与设置项回显。
- `StressTest`：覆盖同一与多个客户端的并发调用、跨线程取消、关闭竞态、回调隔离、大 JSON 与字符串释放路径。
- `PersistentLogAndSeedTest`：覆盖跨调用持久日志监听、监听器重入与关闭，以及 `seedState` 和带 `assets_dir`/`libraries_dir` 的 `seedVersion` 重载。

运行 ctest 时需把 `target/debug` 与 libtorrent 依赖库目录加入加载器搜索路径；Windows 使用 `PATH`，Linux 使用 `LD_LIBRARY_PATH`。若 `nodestone` 不在 `target/debug` 或 `target/release`，配置时传入 `-DNODESTONE_LIBRARY=<路径>`。

### .NET 绑定测试

```bash
dotnet build bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet build bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet build bindings/dotnet/Nodestone.Sdk.OfflineTests/Nodestone.Sdk.OfflineTests.csproj -c Release -p:NodestoneSdkVersion=0.5.4
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke --no-build
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke --no-build -- bindings/test-fixtures/seeding
dotnet run --project bindings/dotnet/Nodestone.Sdk.OfflineTests --no-build
```

`Nodestone.Sdk.Smoke` 验证 ABI 版本为 0、基本调用与错误映射；`Nodestone.Sdk.SeedingSmoke` 使用做种夹具验证做种控制面；`Nodestone.Sdk.OfflineTests` 是不依赖测试框架的离线一致性与压力测试程序，退出码为 0 表示全部用例通过，覆盖 ABI/静态信息、离线错误矩阵、设置项、Unicode 大批量、回调隔离、持久日志回调与关闭重入、并发、取消与关闭竞态，以及 `SeedVersion` 重载。运行前需让 `nodestone` 动态库位于加载器搜索路径；设置 `NODESTONE_NATIVE_DIR=target/debug` 后，构建时会把该目录下平台对应的原生库（Windows `nodestone.dll`，Linux/macOS `libnodestone.so*` 或 `libnodestone.dylib`）复制到输出目录。

### 性能基线

`scripts/benchmark.sh` 运行离线基准示例（回环 HTTP 直链下载与回环 libtorrent 做种/下载），输出或保存 JSON 报告；它不会由 `cargo test` 编译或执行，也不会访问公网：

```bash
scripts/benchmark.sh -o baseline.json -- --http-iterations 3 --loopback-iterations 3 --download-mib 8
```

基准只用于本地对比与趋势观察，不在 CI 中运行。测量应固定硬件、工具链与参数；命令参数见脚本 `--help`。

## 持续集成

`.github/workflows/ci.yml` 的默认门槛在每次 pull request 与推送到 `main` 时运行 Linux x64、Linux arm64 与 Windows x64：

| 任务 | 运行内容 |
| --- | --- |
| `linux-x64`、`linux-arm64` | 拉取并构建锁定版本 libtorrent；`cargo fmt`、`cargo clippy`、`cargo test --workspace`；C 冒烟测试；Java 绑定构建与 ctest；.NET 绑定构建、冒烟与离线一致性测试 |
| `windows-x64` | MSYS2 UCRT64 环境执行与 Linux 相同的 Rust、C、Java、.NET 步骤；另用生成的 `nodestone.lib` 做 MSVC C 冒烟测试 |
| `windows-x64-msvc` | 在默认 `stable-x86_64-pc-windows-msvc` 工具链上使用 crates.io 发布的 `libtorrent-ns-sys` 预编译原生包，运行 `cargo fmt`、`cargo clippy` 与 `cargo test --workspace --locked` |
| `android-instrumented` | 构建仅测试的 x86_64 JNI 库，在 API 35 x86_64 模拟器上运行 `AndroidTrustTest` 与 `ClientSmokeTest`（不组装 AAR，不进入发布） |

推送到 `main` 或手动触发 `workflow_dispatch` 时，工作流额外运行 Linux x64 的 ASan/UBSan sanitizers 任务、Linux/Windows 打包布局冒烟任务与 `android-arm64`（交叉构建 arm64-v8a AAR 与示例应用，运行 `verify-android.py` 静态校验、lint 与仪器测试编译，不运行设备测试）；Windows 打包冒烟会同时用 MinGW 与 MSVC 链接解包后的原生包。只改动 Markdown 或 `docs/` 的 push 与 pull request 会跳过 CI。

发布工作流 `.github/workflows/native-release.yml` 在 `native-v*` 标签上执行六个平台的构建、测试与打包，随后由 `verify` 任务解包校验每个平台的归档，全部通过后才发布。详见 [release-playbook.md](release-playbook.md)。

## 本地环境

- **Windows**：x64 在 MSYS2 UCRT64 中安装 `gcc` 与 Rust GNU 工具链；arm64 在 MSYS2 CLANGARM64 中安装 clang、lld 并安装 `aarch64-pc-windows-gnullvm` 目标。libtorrent、Boost 与 OpenSSL 头文件及 DLL 由 `libtorrent-ns-sys` 原生包提供。
- **Linux**：准备 `build-essential` 与 Rust 工具链；需要自行构建原生包时再安装 `cmake`、`ninja-build`、`libboost-dev`、`libssl-dev`、`libsqlite3-dev` 与 `zlib1g-dev` 等开发包。
- **macOS**：普通构建由 `libtorrent-ns-sys` 下载原生包；只有重建原生包时才需要通过 Homebrew 安装 `cmake`、`ninja`、`boost` 与 `openssl@3`。绑定测试另需 JDK 17 与 .NET 8；macOS 在发布工作流中构建并执行 Java 与 .NET 绑定测试。
- 本地开发时可在 `PATH` 前端加入 `target/debug` 与 libtorrent 依赖的 `bin` 目录，避免运行时找不到动态库。

## 文档检查

文档修改后运行内置检查脚本（仅依赖 Python 标准库）：

```bash
python3 scripts/docs-lint.py
python3 scripts/docs-lint.py --strict
python3 scripts/docs-lint.py --only link-check
python3 scripts/docs-lint.py --list
```

脚本检查行数预算、代码围栏语言、中文占比、纯英文段落、本地链接与锚点、禁止出现的术语与版本字面量。
