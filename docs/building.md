# 构建指南

本文面向从源码构建 NodeStone SDK 的开发者与维护者。项目由 Rust 工作区、C ABI 0 共享库以及 Java、.NET 绑定组成：Rust 部分由 Cargo 构建，CMake 只用于构建固定提交的 libtorrent 和 Java JNI 绑定。模块划分见 [architecture.md](architecture.md)，测试分层见 [testing.md](testing.md)。

持续集成与发布当前验证六个目标：Linux x64、Linux arm64、Windows x64（GNU 工具链）、Windows arm64（gnullvm 工具链）、macOS arm64 和 macOS x64。`crates/nodestone-engine/build.rs` 接受 `*-windows-gnu`、`*-windows-gnullvm`、`*-linux-*` 与 `*-apple-darwin` 目标；MSVC 目标会被拒绝。Windows arm64 需要 MSYS2 CLANGARM64、clang 工具链以及显式设置的 `NODESTONE_LIBTORRENT_PREFIX`、`NODESTONE_BOOST_PREFIX` 与 `NODESTONE_OPENSSL_PREFIX`。Linux 发布归档在 Ubuntu 24.04 上构建，运行时需要 glibc 2.39 或更新版本。

## 环境前置

| 组件 | 要求 | 用途 |
| --- | --- | --- |
| Rust | 1.89 或更新，带 `rustfmt` 与 `clippy` | 构建和测试整个工作区 |
| CMake / Ninja | CMake 3.20 或更新，使用 Ninja 生成器 | 构建 libtorrent 与 Java JNI |
| C 工具链 | Linux 使用 GCC 或 Clang，Windows 使用 MSYS2 UCRT64 GCC；还需一个 `CXX` 可调用的编译器（默认 `g++`） | 编译 C 冒烟测试与引擎垫片 |
| libtorrent | 2.x 共享库开发前缀，或由锁文件拉取的源码 | BitTorrent 会话引擎 |
| Boost / OpenSSL | 开发头文件与库；Linux CI 另装 `libsqlite3-dev`、`zlib1g-dev` | libtorrent 的构建与链接依赖 |
| JDK | 17，包含 JNI 头文件与导入库 | 构建、测试 Java 绑定 |
| .NET SDK | 8.0.x（CI 验证版本） | 构建与运行 .NET 绑定和冒烟项目 |
| 其他工具 | Git、Python 3.8+；Linux 打包时另需 `patchelf` | 拉取脚本写 `.pin.json`；打包脚本生成 SBOM、NOTICES、`native.json` 与归档 |

Linux CI 的完整依赖集合为 `build-essential cmake ninja-build git pkg-config libboost-dev libssl-dev libsqlite3-dev zlib1g-dev`；macOS CI 使用 Homebrew 的 `cmake`、`ninja`、`boost`、`openssl@3`；Windows x64 CI 在 MSYS2 UCRT64 中安装 GCC、CMake、Ninja、make、Perl、SQLite、zlib、Boost、Python 与 Git，并从锁定源码构建最小静态 OpenSSL；Windows arm64 CI 在 MSYS2 CLANGARM64 中安装 clang、lld、CMake、Ninja、OpenSSL、SQLite、zlib、Boost、Python 与 Git。Rust 使用 `stable` 工具链并安装 `rustfmt`、`clippy` 组件；Windows x64 使用 `stable-x86_64-pc-windows-gnu`，Windows arm64 使用 `stable` 并安装 `aarch64-pc-windows-gnullvm` 目标。

## 拉取与构建固定提交的 libtorrent

`cmake/libtorrent-ns.lock` 记录 libtorrent 仓库、分支、固定提交与子模块提交。不要直接克隆分支；用 [fetch-libtorrent.sh](../scripts/fetch-libtorrent.sh) 拉取锁定的提交，脚本会核对提交、按文件名顺序应用 `cmake/fork-pending/*.patch`，并把实际输入写入目标目录的 `.pin.json`。补丁目录当前为空时，`.pin.json` 中的 `fork_pending_patches` 为空数组。补丁约定见 [fork-pending/README.md](../cmake/fork-pending/README.md)。

以下命令在仓库根目录执行，并假设 shell 仍保留 `LT_SRC`、`LT_PREFIX` 等变量：

```bash
LT_SRC="$HOME/src/libtorrent-ns"
LT_BUILD="$HOME/src/libtorrent-build"
LT_PREFIX="$HOME/.local/lt-install"
scripts/fetch-libtorrent.sh "$LT_SRC"
LT_TRIM_CMAKE=($(scripts/libtorrent-trim.sh cmake-args 2))
cmake -S "$LT_SRC" -B "$LT_BUILD" -G Ninja \
  -DCMAKE_BUILD_TYPE=MinSizeRel \
  -DCMAKE_INSTALL_PREFIX="$LT_PREFIX" \
  -DCMAKE_INSTALL_LIBDIR=lib \
  -DBUILD_SHARED_LIBS=ON \
  -Dwebtorrent=OFF -Dbuild_tests=OFF -Dbuild_examples=OFF \
  -Dbuild_tools=OFF -Dpython-bindings=OFF ${LT_TRIM_CMAKE[@]}
cmake --build "$LT_BUILD"
cmake --install "$LT_BUILD"
scripts/libtorrent-trim.sh stamp "$LT_PREFIX" 2
```

CI 使用同一组开关：`MinSizeRel` 构建类型、共享库、关闭 webtorrent、测试、示例、工具和 Python 绑定，并安装到独立前缀。Boost 或 OpenSSL 位于非默认位置时，再向 CMake 传 `-DCMAKE_PREFIX_PATH="<boost>;<openssl>"`，并在下一步设置对应的环境变量。Windows 上在 MSYS2 中可用 `cygpath -m` 把路径转成 Windows 形式，避免 CMake 把 `/c/...` 误认为相对路径。Windows x64 的 CI 与发布构建使用最小静态 OpenSSL，见 [openssl-minimal.md](openssl-minimal.md)。

### 分级裁剪与布局自检

0.5 提供三级 libtorrent 功能裁剪，由 `scripts/libtorrent-trim.sh` 统一生成 CMake 开关与预处理器宏：

| 级别 | 含义 | 主要差异 |
| --- | --- | --- |
| 0 | 不裁剪（本地旧工具链兼容） | 不追加裁剪开关，libtorrent 前缀不要求 stamp |
| 1 | 保守裁剪 | 关闭 streaming、super-seeding、share-mode |
| 2 | 完整裁剪集（发布默认） | 在 1 基础上关闭 logging、mutable-torrents、I2P、mmap 磁盘读写 |

构建 SDK 时设置 `NODESTONE_TRIM_LEVEL`（0/1/2，未设置时为 0）。级别 1 与 2 要求 libtorrent 前缀存在 `share/nodestone/libtorrent-trim.txt` stamp，且级别与 `NODESTONE_TRIM_LEVEL` 一致；`crates/nodestone-engine/build.rs` 会编译并运行布局探针，把 libtorrent 结构布局与裁剪开关指纹写入生成的 `nse_layout.h`。`nse_session_create` 会再次计算指纹，不一致时返回 `NSE_ERR_ABI_MISMATCH`。修改裁剪级别后必须同时重建 libtorrent 与 SDK。CI 和发布工作流默认使用级别 2，并额外用 `trim-matrix` 在 Linux x64 上测试级别 0、1、2；`native.json` 的 `libtorrent_trim` 字段记录级别、标签与宏列表。发布默认关闭 logging、mutable-torrents、I2P 与 mmap 磁盘 I/O；依赖这些能力的下游需要显式使用级别 1 构建。

## 指定依赖前缀

`crates/nodestone-engine/build.rs` 通过环境变量定位本机依赖，不执行联网下载。变量变化会触发重新运行构建脚本：

| 变量 | 适用平台 | 含义 |
| --- | --- | --- |
| `NODESTONE_TOOLCHAIN_ROOT` | Windows GNU | 开发工具链根目录。未设置时回退到当前开发目录 `C:/Users/Redstix/Code/NodeStone/Client/_toolchain`（简称 `_toolchain`）；换机器或换路径时必须显式设置 |
| `NODESTONE_LIBTORRENT_PREFIX` | 全部 | libtorrent 前缀，包含 `include/libtorrent/session.hpp`；库位于 `lib` 或 `lib64`，Windows 的 DLL 位于 `bin`。Linux 与 macOS 必填 |
| `NODESTONE_BOOST_PREFIX` | 全部 | Boost 前缀，头文件位于 `include/boost`。Linux/macOS 仅当编译器默认搜索路径找不到时设置；Windows 默认取根目录下 `boost/ucrt64` |
| `NODESTONE_OPENSSL_PREFIX` | 全部 | OpenSSL 前缀，提供 `include/openssl`；动态链接时还提供库与 Windows DLL，静态模式只需头文件（静态库由 libtorrent 链接）。Linux/macOS 可选；Windows 默认取根目录下 `openssl-3.6.2/ucrt64` |
| `CXX` | 全部 | 覆盖引擎垫片使用的编译器，默认 `g++`。Windows 还从该编译器所在目录收集 MinGW/GCC 运行库 DLL，因此该目录必须包含编译器所需的运行库 |

Windows 默认根目录的布局是：`libtorrent-856-install/`（libtorrent 安装前缀）、`libtorrent-856/deps`（其依赖头文件，仅在 libtorrent 使用默认前缀时加入包含路径）、`boost/ucrt64/`、`openssl-3.6.2/ucrt64/`。如果本机目录结构不同，应分别设置 `NODESTONE_LIBTORRENT_PREFIX`、`NODESTONE_BOOST_PREFIX` 与 `NODESTONE_OPENSSL_PREFIX`，不要假定默认路径存在。

```bash
export NODESTONE_LIBTORRENT_PREFIX="$LT_PREFIX"
export RUSTFLAGS="-L native=$NODESTONE_LIBTORRENT_PREFIX/lib -C link-arg=-Wl,-rpath,$NODESTONE_LIBTORRENT_PREFIX/lib"
cargo build --workspace
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

Linux 与 macOS 上，Rust 测试可执行文件还需要在运行时找到 `libtorrent`；上面用 `RUSTFLAGS` 把 libtorrent 前缀写入 rpath，与 CI 的做法一致。也可以不设 `RUSTFLAGS`，改为在运行时设置加载器搜索路径；代价是每次调用 `cargo` 都要带上环境变量。Windows 不需要 rpath，构建脚本会把 libtorrent 和编译器运行库 DLL 复制到 `target/<profile>`、`target/<profile>/deps` 及构建输出目录；动态链接 OpenSSL 时还会复制 OpenSSL DLL，使用 `NODESTONE_OPENSSL_STATIC=1` 时不会。

## C 冒烟测试

`cargo build --workspace` 之后，用普通 C11 编译器编译 `c/tests/smoke.c` 并链接 `nodestone`：

```bash
cargo build -p nodestone-capi
cc -std=c11 -Wall -Wextra -Werror c/tests/smoke.c -Iinclude -Ltarget/debug -lnodestone -o c-smoke
./c-smoke /tmp/nodestone-smoke-root
```

Linux 上若运行时报找不到共享库，把 `target/debug` 和 libtorrent 的库目录加入 `LD_LIBRARY_PATH`，或在编译 C 程序时加入 `-Wl,-rpath,"$PWD/target/debug"`（只能解决 `libnodestone` 本身，libtorrent 仍需可见）；macOS 对应使用 `DYLD_LIBRARY_PATH` 与 `-Wl,-rpath`；Windows 把 `target/debug`、libtorrent 的 `bin` 与 UCRT64 的 `bin` 加入 `PATH`。接口与错误码见 [c-api-v0.md](c-api-v0.md)。

## Java 绑定

Java 绑定用 CMake 构建 JNI 库、Java 类与测试类，再用 `ctest` 执行测试。JDK 17 的 `JAVA_HOME` 应指向带 JNI 头文件与导入库的安装目录；找不到 JNI 时配置阶段直接失败。CMake 会自动在 `target/debug`、`target/release` 与 `build` 下定位 `nodestone`，也可用 `-DNODESTONE_LIBRARY=<路径>` 指定：

```bash
cmake -S bindings/java -B build/java -G Ninja
cmake --build build/java --target nodestone_jni nodestone_java_classes nodestone_java_test_classes
ctest --test-dir build/java --output-on-failure
```

运行 JNI 测试时，`nodestone` 及其 libtorrent、OpenSSL 等依赖也必须位于加载器搜索路径中：Linux 用 `LD_LIBRARY_PATH`，macOS 用 `DYLD_LIBRARY_PATH`，Windows 用 `PATH`。Windows 上 CMake 会把 `nodestone.dll` 复制到 `nodestone_jni` 旁边，但仍需让运行时依赖可见；配置时可用 `-DNODESTONE_LIBTORRENT_RUNTIME_DIR=<目录>` 把额外的依赖目录加入测试 `PATH`。完整 API 与验证记录见 [bindings/java/README.md](../bindings/java/README.md)。

## .NET 绑定

.NET 绑定目标框架为 `netstandard2.0`，冒烟项目为 `net8.0`。程序集版本来自 `NodestoneSdkVersion` 属性，应取根 `Cargo.toml` 中工作区的 `version`；不传该属性时构建只发出警告，程序集不带版本号：

```bash
SDK_VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
dotnet build bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj -c Release -p:NodestoneSdkVersion="$SDK_VERSION"
dotnet build bindings/dotnet/Nodestone.Sdk.Smoke/Nodestone.Sdk.Smoke.csproj -c Release -p:NodestoneSdkVersion="$SDK_VERSION"
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -c Release -p:NodestoneSdkVersion="$SDK_VERSION"
dotnet run --project bindings/dotnet/Nodestone.Sdk.Smoke -c Release --no-build
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke -c Release --no-build -- bindings/test-fixtures/seeding
```

运行冒烟项目前，需要让动态加载器找到 `nodestone` 及其依赖。Windows 可设置 `NODESTONE_NATIVE_DIR=target\debug`，冒烟项目的 csproj 会把 `nodestone.dll` 复制到输出目录；其余依赖库仍要出现在 `PATH` 中。Linux 与 macOS 使用 `LD_LIBRARY_PATH` / `DYLD_LIBRARY_PATH`，或使用运行时的 `NATIVE_DLL_SEARCH_DIRECTORIES`。找不到库会得到 `DllNotFoundException`，缺少导出符号会得到 `EntryPointNotFoundException`；细节与 API 对照见 [bindings/dotnet/README.md](../bindings/dotnet/README.md)。

## 发布打包与元数据

`scripts/package-050.sh` 基于已完成的构建产物生成 `native`、`java` 或 `dotnet` 归档；它不运行 Cargo，需要设置 `NODESTONE_TARGET_DIR`（默认 `target/release`）、`NODESTONE_LIBTORRENT_PREFIX`、可选 `NODESTONE_LIBTORRENT_PIN`（默认前缀下 `.pin.json` 或 `cmake/libtorrent-ns.lock`）、`SOURCE_DATE_EPOCH`（默认当前提交时间）、`GITHUB_SHA` 与 `PYTHON`（Python 3.8+，依次探测 `python3`、`python`）。未提供 `.pin.json` 时回退到锁文件中的提交，并在前缀存在 `include/libtorrent/version.hpp` 时从中补充版本字段。脚本在暂存后生成 `sbom.cdx.json`（CycloneDX 1.5）、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`，再由 `pack.py` 打成确定性归档，并在归档旁写 `.sha256`。随包库的 SBOM 映射、许可证文本缺失或 Python 不可用都会使打包失败；许可证文本优先取自本机 Cargo registry、`_toolchain` 与系统许可证目录，脚本内置常用 SPDX 文本回退。元数据与确定性归档的单元测试不联网、不需要 Cargo 构建，可直接运行 `python3 scripts/test_packaging.py`。

```bash
export NODESTONE_LIBTORRENT_PREFIX="$LT_PREFIX" NODESTONE_LIBTORRENT_PIN="$LT_SRC/.pin.json"
export SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
bash scripts/package-050.sh native "$SDK_VERSION" dist
bash scripts/verify-package.sh dist
```

## 常见问题

- **Windows 目标选择。** 支持 `*-windows-gnu` 与 `*-windows-gnullvm`：x64 使用 MSYS2 UCRT64 与 Rust 的 `x86_64-pc-windows-gnu` 标准库，arm64 使用 MSYS2 CLANGARM64、clang 与 Rust 的 `aarch64-pc-windows-gnullvm` 标准库；`gnullvm` 必须显式设置三个依赖前缀。MSVC 目标会在构建脚本中被拒绝。CMake 也使用 Ninja，UCRT64 与 CLANGARM64 环境分别加入 `/ucrt64/bin` 与 `/clangarm64/bin`。
- **默认工具链路径不存在。** 如果构建脚本报告缺少 libtorrent 头文件、Boost 头文件或 OpenSSL 头文件，先检查 `NODESTONE_TOOLCHAIN_ROOT`。未设置时它会读取开发机的绝对路径；请指向包含前述四个子目录的根目录，或改用三个独立前缀变量。
- **找不到动态库。** Rust 测试、C 冒烟测试、Java `ctest` 与 .NET 冒烟项目各有自己的加载时机：Linux 用 `LD_LIBRARY_PATH`，macOS 用 `DYLD_LIBRARY_PATH`，Windows 用 `PATH`。把 `target/debug`（发布构建用 `target/release`）、libtorrent 的库目录以及动态链接时的 OpenSSL 等依赖目录一起列出，或按上文为 Rust 构建添加 rpath。
- **CMake 找不到 JNI 或 `nodestone`。** 设置 `JAVA_HOME` 并确认其中有 `include/jni.h`、`javac` 与 `jar`；若 CMake 已找到 JNI 但没有 `javac`，只会构建 `nodestone_jni`，Java 类与测试目标被跳过。找不到 `nodestone` 时先构建工作区，再传 `-DNODESTONE_LIBRARY=<路径>`，Windows 通常指向 `target/debug/libnodestone.dll.a`。
- **工具组件缺失。** `cargo fmt` 或 `cargo clippy` 报错时，用 `rustup component add rustfmt clippy` 安装组件；格式化、Clippy 与测试命令应与 CI 保持一致。
- **拉取脚本失败。** 先检查网络能否访问锁文件中的仓库与提交，以及目标目录是否可写；脚本会删除并重建目标目录，并用 Python 3 生成 `.pin.json`。补丁无法干净应用时会立即中止，按 [fork-pending/README.md](../cmake/fork-pending/README.md) 处理补丁，不要跳过脚本自行改写源码。

适用 SDK 0.5.0 · 最后核对 2026-12-22
