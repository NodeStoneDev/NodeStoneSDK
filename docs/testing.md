# 测试

本文说明各层测试的组织方式、依赖工具链与本地验证方法。所有自动化测试都在离线夹具或本机回环网络上运行，不访问公网。

## 工具链要求

| 组件 | 要求 |
| --- | --- |
| Rust | 1.74 及以上（`rust-toolchain` 未固定时以工作区 `Cargo.toml` 的 `rust-version` 为准） |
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
- **核心集成测试**：位于 `crates/nodestone-core/tests/`，包括 `client_direct`、`client_parity`、`client_seed`、`client_torrent`、`config_parity`、`http_config`、`http_parity`、`metadata_parity`、`torrent_protocol`；使用本地夹具与回环 HTTP 服务模拟清单源、直链与种子下载。
- **引擎测试**：`crates/nodestone-engine/tests/engine.rs` 使用真实 libtorrent 会话与本地构造的种子文件，覆盖会话生命周期、文件选择、代理配置、统计与状态轮询。
- **C ABI 测试**：`crates/nodestone-capi/src/tests.rs` 直接调用导出函数，覆盖 ABI 与版本字符串、错误对象结构、批量结果顺序、进度终态帧、取消、回调内关闭句柄、并发句柄、同步日志回调以及代理与 TLS 选项校验。

### C 冒烟测试

`c/tests/smoke.c` 以普通 C 编译，用于验证头文件可由 C 编译器独立包含、导出符号可链接且最小调用链可用。测试不访问网络：使用一个不可达的夹具提供方打开客户端，检查版本号与 ABI 版本，执行若干只读操作、空请求批处理的进度终态帧以及未知操作返回的 JSON 错误。

```bash
cc -std=c11 -Wall -Wextra -Werror c/tests/smoke.c -Iinclude -Ltarget/debug -lnodestone -o c-smoke
./c-smoke /tmp/nodestone-smoke-root
```

在 Windows（MSYS2）中同样使用 `cc` 编译，需要把 `target/debug` 与 libtorrent 依赖 DLL 所在目录加入 `PATH`；链接目标为 `libnodestone.dll.a`。Linux 与 macOS 运行时需让 `target/debug` 中的动态库可被加载，例如设置 `LD_LIBRARY_PATH` 或 `DYLD_LIBRARY_PATH`。

### Java 绑定测试

Java 测试通过 CMake 构建后由 ctest 运行：

```bash
cmake -S bindings/java -B build/java -G Ninja
cmake --build build/java --target nodestone_jni nodestone_java_classes nodestone_java_test_classes
ctest --test-dir build/java --output-on-failure
```

- `SmokeTest`：无网络、无夹具，验证 JNI 库加载与基本调用。
- `SeedingSmokeTest`：基于 `bindings/test-fixtures/seeding` 验证做种相关接口。

运行 ctest 时需把 `target/debug` 与 libtorrent 依赖库目录加入加载器搜索路径；Windows 使用 `PATH`，Linux 使用 `LD_LIBRARY_PATH`。若 `nodestone` 不在 `target/debug` 或 `target/release`，配置时传入 `-DNODESTONE_LIBRARY=<路径>`。

### .NET 绑定测试

```bash
dotnet build bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj -c Release -p:NodestoneSdkVersion=0.5.0-pre.1
dotnet build bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -c Release -p:NodestoneSdkVersion=0.5.0-pre.1
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -c Release -p:NodestoneSdkVersion=0.5.0-pre.1
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke --no-build
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke --no-build -- bindings/test-fixtures/seeding
```

`Nodestone.Sdk.Smoke` 验证 ABI 版本为 0、基本调用与错误映射；`Nodestone.Sdk.SeedingSmoke` 使用做种夹具验证做种控制面。运行前需让 `nodestone` 动态库位于加载器搜索路径；Windows 上可设置 `NODESTONE_NATIVE_DIR=target/debug`，构建冒烟测试时会把 `nodestone.dll` 复制到输出目录。

## 持续集成

`.github/workflows/ci.yml` 包含三个任务：

| 任务 | 运行内容 |
| --- | --- |
| `linux-x64` | 拉取并构建锁定版本 libtorrent；`cargo fmt`、`cargo clippy`、`cargo test --workspace`；C 冒烟测试；Java 绑定构建与 ctest；.NET 绑定构建与冒烟测试 |
| `windows-x64` | MSYS2 UCRT64 环境执行与 Linux 相同的 Rust、C、Java、.NET 步骤 |
| `macos-arm64` | Homebrew 安装依赖并构建 libtorrent；运行 Rust 检查与测试以及 C 冒烟测试 |

发布工作流 `.github/workflows/native-release.yml` 在 `native-v*` 标签上执行三平台构建、测试与打包，详见根目录 [README.md](../README.md)。

## 本地环境

- **Windows**：在 MSYS2 UCRT64 中安装 `gcc`、`cmake`、`ninja`、`openssl`、`sqlite3`、`zlib`、`boost` 与 Rust GNU 工具链。libtorrent 依赖目录中默认使用 `_toolchain`，也可用 `NODESTONE_TOOLCHAIN_ROOT` 指向自定义目录；跨平台构建时设置 `NODESTONE_LIBTORRENT_PREFIX` 等前缀变量。
- **Linux**：准备 `build-essential`、`cmake`、`ninja-build`、`git`、`pkg-config`、`libboost-dev`、`libssl-dev`、`libsqlite3-dev` 与 `zlib1g-dev` 等开发包；设置 `NODESTONE_LIBTORRENT_PREFIX`，必要时设置 `NODESTONE_BOOST_PREFIX` 与 `NODESTONE_OPENSSL_PREFIX`。
- **macOS**：通过 Homebrew 安装 `cmake`、`ninja`、`boost`、`openssl@3`；环境变量同上。当前 macOS 持续集成任务只运行 Rust 测试与 C 冒烟测试，Java 与 .NET 绑定测试在 Linux 与 Windows 上执行。
- 本地开发时可在 `PATH` 前端加入 `target/debug` 与 libtorrent 依赖的 `bin` 目录，避免运行时找不到动态库。

## 文档检查

文档修改后运行内置检查脚本（仅依赖 Python 标准库）：

```bash
python3 scripts/docs-lint.py
python3 scripts/docs-lint.py --strict
python3 scripts/docs-lint.py --only link-check
python3 scripts/docs-lint.py --list
```

脚本检查行数预算、代码围栏语言、中文占比、纯英文段落、本地链接与锚点、禁止出现的术语、版本字面量以及文档末尾的版本/日期页脚。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-20
