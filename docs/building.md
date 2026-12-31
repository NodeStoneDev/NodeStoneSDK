# 构建指南

本文面向从源码构建 NodeStone SDK 的开发者与维护者。项目由 Rust 工作区、C ABI 0 共享库以及 Java、.NET 绑定组成：Rust 部分由 Cargo 构建，libtorrent、Boost 与 OpenSSL 的预编译原生包由 `libtorrent-ns-sys` 获取，CMake 只用于重建 libtorrent 原生包和构建 Java JNI 绑定。模块划分见 [architecture.md](architecture.md)，测试分层见 [testing.md](testing.md)。

持续集成与发布当前验证六个目标：Linux x64、Linux arm64、Windows x64（GNU 工具链）、Windows arm64（gnullvm 工具链）、macOS arm64 和 macOS x64。`libtorrent-ns-sys` 按目标平台下载并校验对应的预编译原生包，`crates/nodestone-engine/build.rs` 只读取该 crate 导出的元数据；目标不受支持或原生包缺失时构建失败。Windows arm64 使用 MSYS2 CLANGARM64 的 clang 工具链编译引擎垫片。Linux 发布归档在 Ubuntu 24.04 上构建，运行时需要 glibc 2.39 或更新版本。

从 SDK 0.5.4（`libtorrent-ns-sys` 2.1.3-ns.3）起，Rust 工作区额外支持 **Windows x64 MSVC**：原生包 `libtorrent-ns-sys-windows-x64-msvc` 提供 MSVC 导入库 `torrent-rasterbar.lib`、DLL `torrent-rasterbar.dll` 与 VC++ 运行库，Rust 默认的 `x86_64-pc-windows-msvc` 工具链可直接 `cargo build`/`cargo test`，不需要 MSYS2。该平台包由 libtorrent-ns 仓库的 `sys-release.yml`（`windows-x64-msvc` 任务）用 MSVC 构建和验证；SDK 的 C ABI/Java/.NET 发布归档仍在上述六个平台构建。

## 环境前置

| 组件 | 要求 | 用途 |
| --- | --- | --- |
| Rust | 1.89 或更新，带 `rustfmt` 与 `clippy` | 构建和测试整个工作区 |
| CMake / Ninja | CMake 3.20 或更新，使用 Ninja 生成器 | 构建 libtorrent 与 Java JNI |
| C 工具链 | Linux 使用 GCC 或 Clang；Windows x64 可用 MSVC（Visual Studio Build Tools 的 MSVC 桌面开发工作负载，含 Windows SDK，`cl.exe` 目标架构 x64）或 MSYS2 UCRT64 GCC；arm64 使用 MSYS2 CLANGARM64 clang。引擎垫片需要 `CXX` 可调用的编译器（MSVC 为 `cl`，Windows GNU 为 `g++`，gnullvm 为 clang） | 编译 C 冒烟测试、C 测试与引擎垫片 |
| libtorrent | 由 `libtorrent-ns-sys` 原生包提供；仅重建原生包时需要锁定的源码 | BitTorrent 会话引擎 |
| Boost / OpenSSL | 由 `libtorrent-ns-sys` 原生包提供头文件与运行库；仅重建原生包时需要开发包 | libtorrent 的构建与链接依赖 |
| JDK | 17，包含 JNI 头文件与导入库 | 构建、测试 Java 绑定 |
| .NET SDK | 8.0.x（CI 验证版本） | 构建与运行 .NET 绑定和冒烟项目 |
| Android 工具链 | 仅构建 Android AAR 时需要：JDK 17、Gradle 8.9+、Android SDK platform 35 / build-tools 35.0.0、NDK r28c（`28.2.13676358`）、Rust `aarch64-linux-android` 目标、Perl、`patchelf` 与 Boost 头文件 | 构建 arm64-v8a AAR、示例应用与仪器测试编译 |
| 其他工具 | Git、Python 3.8+；Linux 打包时另需 `patchelf` | 拉取脚本写 `.pin.json`；打包脚本生成 SBOM、NOTICES、`native.json` 与归档 |

Linux CI 与发布任务的完整依赖集合为 `build-essential cmake ninja-build git pkg-config libboost-dev libssl-dev libsqlite3-dev zlib1g-dev`；macOS 发布任务使用 Homebrew 的 `cmake`、`ninja`、`boost`、`openssl@3`；Windows x64 CI 在 MSYS2 UCRT64 中安装 GCC、CMake、Ninja、make、Perl、SQLite、zlib、Boost、Python 与 Git，并从锁定源码构建最小静态 OpenSSL；Windows arm64 发布任务在 MSYS2 CLANGARM64 中安装 clang、lld、CMake、Ninja、OpenSSL、SQLite、zlib、Boost、Python 与 Git。Rust 使用 `stable` 工具链并安装 `rustfmt`、`clippy` 组件；Windows x64 使用 `stable-x86_64-pc-windows-gnu`，Windows arm64 使用 `stable` 并安装 `aarch64-pc-windows-gnullvm` 目标。

## 重建固定提交的 libtorrent（发布原生包时）

普通 SDK 构建直接使用 `libtorrent-ns-sys` 从 crates.io 下载的原生包，不需要执行本节。只有更新 libtorrent-ns 版本、裁剪级别或 OpenSSL 配置并重发原生包时，才需要在 `libtorrent-ns` 仓库中拉取并构建锁定源码。

`cmake/libtorrent-ns.lock` 记录 libtorrent 仓库、分支、固定提交与子模块提交。不要直接克隆分支；用 [fetch-libtorrent.sh](../scripts/fetch-libtorrent.sh) 拉取锁定的提交，脚本会核对提交、按文件名顺序应用 `cmake/fork-pending/*.patch`，并把实际输入写入目标目录的 `.pin.json`。没有待应用补丁时，`.pin.json` 中的 `fork_pending_patches` 为空数组。补丁约定见 [fork-pending/README.md](../cmake/fork-pending/README.md)。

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

0.5 提供三级 libtorrent 功能裁剪，由 `scripts/libtorrent-trim.sh` 统一生成 CMake 开关与预处理器宏：级别 0 不裁剪（本地旧工具链兼容），不追加裁剪开关，libtorrent 前缀不要求 stamp；级别 1 为保守裁剪，关闭 streaming、super-seeding、share-mode；级别 2 为完整裁剪集（发布默认），在级别 1 基础上关闭 logging、mutable-torrents、I2P、mmap 磁盘读写。

重建原生包时用 `NODESTONE_TRIM_LEVEL`（0/1/2，未设置时为 0）选择 libtorrent 裁剪级别；级别 1 与 2 要求前缀写入 `share/nodestone/libtorrent-trim.txt` stamp，预编译平台包在打包时把级别记录到 `native.json` 的 `libtorrent_trim` 字段。普通 Cargo 构建使用平台包记录的级别（0.5.3 官方平台包为级别 2）；显式设置 `NODESTONE_LIBTORRENT_NS_PREFIX` 时由 `libtorrent-ns-sys` 从该前缀的 stamp 读取级别。`crates/nodestone-engine/build.rs` 会编译并运行布局探针，把 libtorrent 结构布局与裁剪开关指纹写入生成的 `nse_layout.h`；`nse_session_create` 会再次计算指纹，不一致时返回 `NSE_ERR_ABI_MISMATCH`。修改裁剪级别后必须同时重建 libtorrent 与 SDK。CI 和发布工作流的源码构建默认使用级别 2，并通过显式 override 把源构建前缀交给 `libtorrent-ns-sys`；`native.json` 的 `libtorrent_trim` 字段记录级别、标签与宏列表。发布默认关闭 logging、mutable-torrents、I2P 与 mmap 磁盘 I/O；依赖这些能力的下游需要显式使用级别 1 构建。

## 指定原生包

`crates/nodestone-engine/build.rs` 不再扫描 `_toolchain` 或读取旧前缀变量。依赖 crate `libtorrent-ns-sys` 默认从 crates.io 下载当前平台的原生包，并用构建脚本导出的 `DEP_LIBTORRENT_NS_SYS_*` 元数据提供前缀、头文件、库目录与裁剪级别：

| 变量 | 含义 |
| --- | --- |
| `NODESTONE_LIBTORRENT_NS_PREFIX` | 可选：改用自行构建并安装的原生前缀，由 `libtorrent-ns-sys` 校验；需包含 `include/libtorrent`、`include/boost`、`include/openssl`、库文件与 Windows 运行时 DLL。MSVC 前缀的库文件为 `lib/torrent-rasterbar.lib`，`bin/` 需含 `torrent-rasterbar.dll` 与 VC++ 运行库 |
| `CXX` | 覆盖引擎垫片使用的编译器。MSVC 目标默认 `cl`，Windows GNU 默认 `g++`，gnullvm 目标使用 clang；MSVC 下 `build.rs` 从原生包 `bin/` 暂存 libtorrent 与 VC++ 运行库 DLL，GNU/gnullvm 下从编译器目录暂存对应的标准库运行库 DLL |

旧名 `NODESTONE_LIBTORRENT_PREFIX` 仅作为 `NODESTONE_LIBTORRENT_NS_PREFIX` 的别名，同样必须指向包含 Boost 与 OpenSSL 头文件的完整前缀；`NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX` 与 `NODESTONE_TRIM_LEVEL` 不再参与 Cargo 构建。CI 与发布工作流仍从锁定源码构建 libtorrent 以验证引擎，再用 `scripts/stage-sys-prefix.sh` 把 Boost/OpenSSL 头文件及（共享 OpenSSL 时的）库和 DLL 组装进该前缀并导出 `NODESTONE_LIBTORRENT_NS_PREFIX`，因此覆盖了与预编译包消费者相同的 `libtorrent-ns-sys`/引擎构建路径。

```bash
cargo build --workspace
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

Windows 构建脚本会把 libtorrent、共享链接时的 OpenSSL 以及编译器运行库 DLL 复制到 Cargo 可执行文件旁。MSVC 工具链复制的是 `torrent-rasterbar.dll` 与 `msvcp140.dll`、`vcruntime140.dll`、`vcruntime140_1.dll` 等 VC++ 运行库；GNU/gnullvm 复制 `libtorrent-rasterbar.dll` 与 MinGW 运行库。发布自己的程序时需要把这批 DLL 放在 exe 同目录（或安装对应运行库），详见 [quickstart.md](quickstart.md) 的 Rust 一节。Linux 与 macOS 上，测试和绑定加载共享库时仍须让动态加载器找到原生包内的 libtorrent；在开发机上可从构建脚本的 `DEP_LIBTORRENT_NS_SYS_LIB_DIR` 或 Cargo 缓存中的 `libtorrent-ns-sys` 原生包取得该 `lib` 目录，并按需设置 `LD_LIBRARY_PATH`/`DYLD_LIBRARY_PATH` 或在链接最终产物时加入 rpath。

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

运行冒烟项目前，需要让动态加载器找到 `nodestone` 及其依赖。设置 `NODESTONE_NATIVE_DIR` 后，冒烟项目的 csproj 会把该目录下平台对应的原生库（Windows `nodestone.dll`，Linux/macOS `libnodestone.so*` 或 `libnodestone.dylib`）复制到输出目录；其余依赖库仍要出现在加载器搜索路径中：Linux 用 `LD_LIBRARY_PATH`，macOS 用 `DYLD_LIBRARY_PATH`，Windows 用 `PATH`，或使用运行时的 `NATIVE_DLL_SEARCH_DIRECTORIES`。找不到库会得到 `DllNotFoundException`，缺少导出符号会得到 `EntryPointNotFoundException`；细节与 API 对照见 [bindings/dotnet/README.md](../bindings/dotnet/README.md)。

## Android arm64 AAR
仅发布 `arm64-v8a` AAR（`minSdk 26`），需 Linux、JDK 17、Gradle 8.9+、Android SDK 35、NDK r28c 与 `aarch64-linux-android` Rust 目标。运行 `scripts/build-android.sh --with-sample` 产出 `build-android/dist/nodestone-sdk-android-<version>-arm64-v8a.aar(.sha256)`：脚本构建静态 OpenSSL 3.6.2、锁定 libtorrent（`ns_tls_ca_bundle` 已包含在固定提交中）、`libnodestone.so` 与 `libnodestone_jni.so`，再由 Gradle 组装 AAR 并由 `verify-android.py` 静态校验 ABI、16KB 对齐、SONAME、`DT_NEEDED`、OpenSSL 符号隐藏与 AAR 内容。交叉编译设置 `NODESTONE_ALLOW_UNVERIFIED_LAYOUT=1`，只关闭布局探针运行期校验，裁剪 stamp 仍校验；x86_64 仅由 CI 仪器测试以 `--jni-only` 使用。CI 的 `android-arm64`、`android-instrumented` 与发布任务及真机验收见 [bindings/android/README.md](../bindings/android/README.md)。

## 发布打包与元数据

`scripts/package-050.sh` 基于已完成的构建产物生成 `native`、`java` 或 `dotnet` 归档；它不运行 Cargo，需要设置 `NODESTONE_TARGET_DIR`（默认 `target/release`）、`NODESTONE_LIBTORRENT_PREFIX`、可选 `NODESTONE_LIBTORRENT_PIN`（默认前缀下 `.pin.json` 或 `cmake/libtorrent-ns.lock`）、`SOURCE_DATE_EPOCH`（默认当前提交时间）、`GITHUB_SHA` 与 `PYTHON`（Python 3.8+，依次探测 `python3`、`python`）；Windows native 包还必须设置 `NODESTONE_MSVC_IMPORT_LIB`（MSVC 导入库，打包为 `lib/nodestone.lib`），未提供或文件缺失时打包失败。Windows 发布任务先运行 `scripts/make-msvc-import-lib.sh <nodestone.dll> <x64|arm64> <out.lib>` 生成导入库，需要安装带 MSVC 编译与链接工具的 Visual Studio；该脚本用 `vswhere` 定位 `lib.exe`，也可以单独用 `scripts/smoke-msvc-package.sh <解包目录>` 验证 MSVC 链接与运行。未提供 `.pin.json` 时回退到锁文件中的提交，并在前缀存在 `include/libtorrent/version.hpp` 时从中补充版本字段。脚本在暂存后生成 `sbom.cdx.json`（CycloneDX 1.5）、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`，再由 `pack.py` 打成确定性归档，并在归档旁写 `.sha256`。随包库的 SBOM 映射、许可证文本缺失或 Python 不可用都会使打包失败；许可证文本优先取自本机 Cargo registry、`_toolchain` 与系统许可证目录，脚本内置常用 SPDX 文本回退。元数据与确定性归档的单元测试不联网、不需要 Cargo 构建，可直接运行 `python3 scripts/test_packaging.py`。

```bash
export NODESTONE_LIBTORRENT_PREFIX="$LT_PREFIX" NODESTONE_LIBTORRENT_PIN="$LT_SRC/.pin.json"
export SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
bash scripts/package-050.sh native "$SDK_VERSION" dist
bash scripts/verify-package.sh dist
```
