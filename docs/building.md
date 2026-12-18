# 构建 Nodestone 客户端 SDK

本文档涵盖从干净检出开始的完整构建过程：先从 fork 构建 libtorrent，然后构建
SDK、其测试和绑定。

参考平台是 Windows 10 搭配 MSYS2/MinGW-w64，因为 SDK 正是在该平台上开发和测试的。CMake 是平台中立的，代码仅使用可移植的 C++17——只要 libtorrent 来自 Nodestone 的 fork（第 1 节），Linux 构建以发行版的 libtorrent/OpenSSL/Boost/sqlite 包即可同样工作；macOS（x86_64 与 arm64，最低 macOS 11.0，发版为 universal2）见 2.2。

## 0. 先决条件

| 工具 | 用途 | 测试版本 |
| --- | --- | --- |
| CMake | 配置/构建 | 4.5.0-rc1（要求 `>= 3.20`） |
| Ninja | 生成器 | 任意 |
| MinGW-w64 GCC | 编译器 | 16.2.0（MSYS2 **`ucrt64`** 环境） |
| MinGW-w64 Clang（可选） | Windows arm64 的编译器 | MSYS2 **`clangarm64`** 环境，见 2.1 |
| GCC aarch64 交叉工具链（可选） | Linux arm64 的交叉编译 | `gcc-aarch64-linux-gnu`，见 2.1 |
| Apple Clang（可选） | macOS（x86_64 / arm64）的编译器 | Xcode Command Line Tools，见 2.2 |
| Boost 头文件 | 公共头文件要用 Boost.Asio，HTTP 走 Boost.Beast | 1.92.0 |
| OpenSSL | SHA-256、Ed25519、BLAKE2b、TLS | 3.6.2（`libcrypto`；`mingw64` 线为 4.1.0） |
| zlib | 解 gzip/deflate 响应体（`src/inflate.cpp`） | 1.3.2（要求 `>= 1.2.3`）；发版从 `cmake/zlib-ns.lock` 的 pin 现编，见 [`design/http-stack.md`](design/http-stack.md) |
| SQLite3 | NSCI 缓存 | 3.53.0 |
| JDK（可选） | Java 绑定 | Zulu 21 |
| .NET SDK（可选） | .NET 绑定 | 8.0 |
| nlohmann/json | 已内置，无需安装 | `third_party/` 中的 3.11.3 |

### 用 `ucrt64`，不要用 `mingw64`

两者都能编译，但 `mingw64`（msvcrt）工具链有一个会让 SDK 在进程退出阶段
偶发崩溃的缺陷：非平凡析构的 `thread_local` 对象在 `tls_atexit.c` 的
`run_dtor_list()` 里被释放，而 libtorrent 的 I/O 线程此时可能仍在运行。
十行最小复现（两个线程各构造一个 `thread_local std::string`）在 `mingw64`
上 8/10 次崩溃、同代码在 `ucrt64` 上 0/10。因此**推荐 `ucrt64`**，本文档
与全部验证结果均基于它。

```bash
export PATH=/c/msys64/ucrt64/bin:$PATH
# 所需包：
#   /c/msys64/usr/bin/pacman.exe -S \
#       mingw-w64-ucrt-x86_64-gcc mingw-w64-ucrt-x86_64-cmake mingw-w64-ucrt-x86_64-ninja \
#       mingw-w64-ucrt-x86_64-openssl mingw-w64-ucrt-x86_64-sqlite3 \
#       mingw-w64-ucrt-x86_64-zlib
```

Boost 头文件需要单独取（`ucrt64` 的完整 boost 包会与已安装的 `gcc-libs`
冲突，所以只解包头文件与 CMake 配置）：

```bash
/c/msys64/usr/bin/pacman.exe -Sw --noconfirm --cachedir /c/build/pkgs mingw-w64-ucrt-x86_64-boost
mkdir -p /c/build/ucrt-extra && cd /c/build/ucrt-extra \
  && tar --zstd -xf /c/build/pkgs/mingw-w64-ucrt-x86_64-boost-1.92.0-4-any.pkg.tar.zst
# 之后把 C:/build/ucrt-extra/ucrt64 加进 CMAKE_PREFIX_PATH
```

## 1. 构建 libtorrent（fork 的 NS 分支）

SDK 链接 libtorrent-rasterbar 2.1.3.0，并且需要 **Nodestone 分支**：上游对
NCP 种子的三个假设是错的（种子名称前缀、镜像列表在 info 里、每个 Web 种子只能
一个 URL）。这些扩展只存在于 fork
`https://github.com/NodeStoneDev/libtorrent-ns` 的 `NS` 分支——**构建输入只有
它一个**，没有可选的补丁文件。原因与逐文件说明见
[`libtorrent-patch.md`](libtorrent-patch.md)。

CI 和发布流程同样只 clone 这个 fork（`.github/workflows/ci.yml`、
`native-release.yml` 都是 `git clone --branch NS`），两者都不自己 `git apply`
任何东西：唯一可能 apply 补丁的地方是 `scripts/fetch-libtorrent.sh`，它按
`cmake/libtorrent-ns.lock` 取 pin 的提交，再把 `cmake/fork-pending/*.patch`
按序打上去，失败即 die。**那个目录现在是空的**——三份历史补丁的修复都已合入
fork（见 [`libtorrent-patch.md`](libtorrent-patch.md)「已知限制」），所以 pin 的
提交就是完整的构建输入。本地按下面做就与官方产物同源。

要用的提交号记在 `cmake/libtorrent-ns.lock`。**不要**用分支头飘着构建：发布
流水线从 `NS` 分支头 clone，然后把**实际构建的** HEAD 写进产物元数据
（`LIBTORRENT_COMMIT`），正是因为这个原因——同一个 `native-v*` 版本号完全
可能由不同提交重建出来。构建前先对齐：锁文件里的提交应当等于即将发布的那
一个，不一致就说明锁文件没跟上，先改锁文件。

```bash
# 1. 取 fork 并切到锁定的提交
git clone --branch NS https://github.com/NodeStoneDev/libtorrent-ns
cd libtorrent-ns
git checkout <cmake/libtorrent-ns.lock 里记录的提交>

# 2. 只需要这一个子模块
git submodule update --init --depth 1 deps/try_signal

# 3. 配置与构建
cmake -S . -B /c/build/lt-ns -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_COMPILER=C:/msys64/ucrt64/bin/g++.exe \
    -Dwebtorrent=OFF \
    -Dbuild_tests=OFF -Dbuild_examples=OFF -Dbuild_tools=OFF -Dpython-bindings=OFF \
    -DCMAKE_PREFIX_PATH="C:/msys64/ucrt64;C:/build/ucrt-extra/ucrt64" \
    -DOPENSSL_ROOT_DIR="C:/msys64/ucrt64"
cmake --build /c/build/lt-ns
```

注意：

* `-Dwebtorrent=OFF` 是必需的：WebTorrent 会拉入 `deps/libdatachannel`，
  一个 SDK 不需要的子模块。
* `OPENSSL_ROOT_DIR` 必须是 **Windows 风格**路径（`C:/msys64/ucrt64`）。
* 配置 SDK 自身时同样要用盘符路径（`cmake -S C:/.../Client -B C:/.../Client/build`）。
  在 MSYS 里 `cd` 到 `/c/...` 再 `cmake -S . -B build`，CMake 会把 `/c/...` 记进
  构建树，所有生成路径都带这个前缀：`ctest` 里 Java 的 `System.load()` 直接拒绝
  这种形式，.NET 报 `0x8007007E`，四支绑定测试全红而代码其实没问题。配置期检测到
  这种路径会给出警告，但只有重新配置才能修好。

  MSYS 风格的 `/c/...` 路径无法被识别，OpenSSL 会显示为 `NOTFOUND`。
* 只有 `deps/try_signal` 需要初始化。`deps/asio-gnutls` 只在 GnuTLS 后端下被
  引用（`CMakeLists.txt:809-821` 的 `if(GNUTLS_FOUND)` 分支），而这里用
  OpenSSL，所以它不需要。`deps/libdatachannel` 由 `-Dwebtorrent=OFF` 排除。
* 结果是在构建树顶层生成 `libtorrent-rasterbar.dll` 和
  `libtorrent-rasterbar.dll.a`，头文件则**留在源码目录**的
  `include/`——第 2 节会同时指向这两个位置。
* 不要 `-Ddeprecated-functions=OFF`。fork 自己的 CI 加了这个开关（因此它的
  回归测试在 ABI 100 下编译），而 SDK 固定用 `TORRENT_ABI_VERSION=2`；库这边
  保持默认（`deprecated-functions` 为 `ON`）才与官方发布产物一致。细节见
  [`libtorrent-patch.md`](libtorrent-patch.md) 的「已知限制 / 2」。

构建完先确认拿到的是 fork 而不是上游（`> 0` 即可）：

```bash
grep -c ns_schemes /path/to/libtorrent-ns/include/libtorrent/torrent_info.hpp   # > 0
```

再确认接口齐全，否则第 2 节的 CMake 配置会直接报错：

```bash
grep -c ns_source_filter /path/to/libtorrent-ns/include/libtorrent/settings_pack.hpp   # > 0
grep -c ns_web_seed_stall_timeout /path/to/libtorrent-ns/include/libtorrent/settings_pack.hpp   # > 0
```

这三行分别对应 CMake 的三步探测：「有没有 Nodestone 的 Web 种子元数据」、
「是不是新到 SDK 要求的版本」与「有没有 0.4.0 起必需的切换成本四个设置」。
任何一步有、后一步无，都说明这棵树来自某个旧快照，`src/torrent_engine.cpp`
会编译不过——所以配置阶段就停住，而不是编译到一半才报 `no member named
'ns_web_seed_stall_timeout'`。

## 2. 配置并构建 SDK

需要告诉 CMake 两件事：libtorrent 的**库**在哪，以及它的**头文件**在哪。因为
libtorrent 的构建树把库放在构建目录顶层、头文件留在源码目录，两点通常不是
同一个目录：

```bash
cd /path/to/NodestoneSDK
export PATH=/c/msys64/ucrt64/bin:$PATH

cmake -S . -B /c/build/nodestone-sdk -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_COMPILER=C:/msys64/ucrt64/bin/g++.exe \
    -DNODESTONE_LIBTORRENT_ROOT=C:/build/lt-ns \
    -DNODESTONE_LIBTORRENT_INCLUDE_DIR=/path/to/libtorrent-ns/include \
    -DCMAKE_PREFIX_PATH="C:/msys64/ucrt64;C:/build/ucrt-extra/ucrt64" \
    -DOPENSSL_ROOT_DIR=C:/msys64/ucrt64

cmake --build /c/build/nodestone-sdk
```

使用 **分离的** libtorrent 构建树（库在构建目录、头文件在源码目录）时，只需要
额外传 `-DNODESTONE_LIBTORRENT_INCLUDE_DIR`。**不必**显式传
`-DNODESTONE_LIBTORRENT_LIBRARY`：`find_library()` 的 `NAMES torrent-rasterbar
libtorrent-rasterbar` 已经涵盖 `libtorrent-rasterbar.dll.a`，并且会直接在
`NODESTONE_LIBTORRENT_ROOT` 指向的目录顶查找（`PATH_SUFFIXES lib lib64 bin`
是第一轮，找不到时同一路径本身也会被查）。两者都传当然也可以，只是冗余。

如果你把 libtorrent 装进一个普通前缀（`include/` + `lib/` 都在前缀下），
则仅 `-DNODESTONE_LIBTORRENT_ROOT=<prefix>` 就够了——上面的验收就是这样跑通的
（该测试树里 `include/`、`libtorrent-rasterbar.dll`、`.dll.a` 平铺在同一目录，
CMake 自动找到了头文件和库，没有任何 `LIBRARY`/`INCLUDE_DIR` 参数）。

成功的配置会打印：

```text
-- libtorrent headers : .../libtorrent-ns/include
-- libtorrent library : C:/build/lt-ns/libtorrent-rasterbar.dll.a
-- libtorrent         : Nodestone NCP extensions detected (ns-schemes/ns-mirrors, ns_source_filter, web-seed switch cost)
```

**失败是硬失败，不是警告。** 头文件里缺 Nodestone 接口时配置会直接终止，
并区分三种情况："原版 libtorrent"（四个访问器都没有）、"旧的打过补丁的树"
（有访问器但没有 `ns_source_filter`），以及"只差切换成本的 fork 树"（有前两组、
但没有 `ns_web_seed_stall_timeout` / `ns_web_seed_dwell`，即早于 `fc9e4963c`）。
三种都会给出 fork 的 clone 命令和锁文件位置。之所以不能降级成警告：
`src/torrent_engine.cpp` 无条件使用这些接口，库不对就是编译不过，配置阶段
说清楚比编译到一半报 `no member named 'ns_file_paths'` 有用得多。

### 构建选项

| 选项 | 默认值 | 含义 |
| --- | --- | --- |
| `NODESTONE_BUILD_SHARED` | `ON` | 将 `nodestone` 构建为共享库（否则为静态） |
| `NODESTONE_BUILD_TESTS` | `ON` | 构建单元测试和端到端测试 |
| `NODESTONE_BUILD_BINDINGS` | `ON` | 构建 Java 和 .NET 绑定 |
| `NODESTONE_WARNINGS_AS_ERRORS` | `OFF` | `-Werror` / `/WX` |

### 产物

* `nodestone.dll`（+ 导入库）—— SDK。
* `tests/nodestone_unit_tests.exe`、`tests/nodestone_e2e_tests.exe`、
  `tests/nodestone_c_api_tests.exe`（后者链接真正的 `nodestone.dll`，只包含公开
  头文件，专门验证 C ABI 自己的契约：`0` 字段的语义、命名常量的编号、
  `set_options()` 拒绝哪些字段、结构体尺寸）。
* `bindings/java/nodestone_jni.dll`，以及通过 `jar` 目标生成的 `nodestone-sdk.jar`。
* `bindings/dotnet/Nodestone.Sdk/bin/.../Nodestone.Sdk.dll`，通过
  `nodestone_dotnet` 目标生成。程序集版本由 CMake 以
  `-p:NodestoneSdkVersion=${PROJECT_VERSION}` 传给 `dotnet build`，派生规则见
  `bindings/dotnet/Directory.Build.props`；不经过 CMake 直接 `dotnet build`
  时该属性为空，构建会给出警告而不是自己编一个版本号。

### 2.1 其他架构

发布矩阵覆盖 `windows-x64`、`windows-arm64`、`linux-x64`、`linux-arm64`、
`macos-universal2`，命名、目标三元组与 ABI 见 `native-release.yml` 的矩阵：

| 产物 | 目标三元组 | ABI | 工具链 |
| --- | --- | --- | --- |
| `nodestone-native-windows-x64` | `x86_64-pc-windows-gnu` | `gnu-ucrt64` | MSYS2 `ucrt64`（GCC），链接 GNU libstdc++/libgcc |
| `nodestone-native-windows-arm64` | `aarch64-w64-mingw32` | `clang-clangarm64` | MSYS2 `clangarm64`（Clang），链接 libc++/libc++abi/compiler-rt |
| `nodestone-native-linux-x64` | `x86_64-unknown-linux-gnu` | `gnu` | `ubuntu-22.04` 原生 GCC |
| `nodestone-native-linux-arm64` | `aarch64-unknown-linux-gnu` | `gnu` | `ubuntu-22.04` + `gcc-aarch64-linux-gnu` 交叉，glibc 基线同 x64 |
| `nodestone-native-macos-universal2` | `universal2-apple-darwin` | `darwin` | `macos-15-intel` + `macos-15` 各编一 slice，`lipo -create` 合并，最低 macOS 11.0 |

Windows arm64 跑在 `windows-11-arm` 上原生构建：`windows-latest` 是 x86_64，而且
没有 `aarch64-w64-mingw32` 的 sysroot，在上面交叉不出 MSYS2 的 arm64 包。Linux
arm64 反过来是交叉编译：用 arm64 跑者就失去 `ubuntu-22.04` 这个 glibc 基线，
而交叉工具链来自同一个发行版，gcc 与 libstdc++ 版本和 x64 任务完全一致。

Linux arm64 的构建产物在 CI 里从不执行：依赖闭包扫描读 ELF 的 `DT_NEEDED`
（`readelf -d`）而不是调 `ldd`（`ldd` 会去执行被检查的对象），并且逐个核对
`readelf -h` 的 `Machine` 字段，确保没有任何 x64 文件混进 arm64 包。

本地交叉编译 Linux arm64 可以直接复刻：

```bash
sudo dpkg --add-architecture arm64
sudo apt-get update
sudo apt-get install -y gcc-aarch64-linux-gnu g++-aarch64-linux-gnu \
  libssl-dev:arm64 libboost-dev:arm64 libsqlite3-dev:arm64 libz-dev:arm64
export PKG_CONFIG_LIBDIR=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig
cmake -S . -B build-arm64 -G Ninja \
  -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=aarch64 \
  -DCMAKE_C_COMPILER=aarch64-linux-gnu-gcc \
  -DCMAKE_CXX_COMPILER=aarch64-linux-gnu-g++ \
  -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER \
  -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY \
  -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY \
  -DNODESTONE_LIBTORRENT_ROOT=<libtorrent 构建目录>
```

**32 位（`i686`/`x86`）不发布。** libtorrent、OpenSSL、SQLite 在本生态里到处
都是 64 位构建，也没有任何启动器发 x86 二进制；一个没人用、没人测的矩阵项不如
没有。要真加，需要：libtorrent fork 与 pinned SQLite/zlib 的 `i686-w64-mingw32`
构建、MSYS2 `mingw32`/`clang32` 环境里的一套 Boost 与 OpenSSL，以及至少一个
跑得起来的 x86 启动器或 e2e 宿主——最后这条目前不存在。

新增的四个平台（`macos-arm64`、`macos-x86_64`、`linux-arm64`、`windows-arm64`）的
从源码构建 + `ctest` 由手动工作流 `.github/workflows/platform-tests.yml` 覆盖：
只有 `workflow_dispatch` 触发（没有 push/PR 自动触发），可用 `platforms` 输入选择
单个平台或 `all`。它按发版配置（自包含静态依赖、裁减 libtorrent、LTO）构建，
但打开测试并运行 `ctest`。常规 push/PR CI 仍然只有 `windows-latest` 与
`ubuntu-latest`。

### 2.2 macOS（universal2）

macOS 上 SDK 以 dylib 形式发布，目标是一个同时含 `x86_64` 与 `arm64` 两个 slice
的 `libnodestone.dylib`（`lipo -create` 合并），最低部署目标 **macOS 11.0**。
发版包**不签名、不公证**；首次运行被 Gatekeeper 拦住时由使用者去掉 quarantine
属性（`xattr -d com.apple.quarantine /path/to/libnodestone.dylib`，或签名后
`codesign --force --sign - libnodestone.dylib` 做 ad-hoc 签名）。

依赖与 Windows/Linux 同源：libtorrent 来自 `cmake/libtorrent-ns.lock` 的 pin，
SQLite 与 zlib 来自各自 `cmake/*-ns.lock` 的 pin，全部静态、带 `-fPIC`；
OpenSSL 没有在 macOS runner 上可用的静态 Homebrew 归档，因此由
`scripts/fetch-openssl.sh` 按 `cmake/openssl-ns.lock` 现编静态
`libcrypto.a`/`libssl.a`（`no-shared no-tests no-docs`，`darwin64-arm64-cc` /
`darwin64-x86_64-cc`）。静态 OpenSSL 以 `--openssldir=/etc/ssl` 配置，编码进
`libcrypto.a` 的默认 CA 路径因此是 macOS 系统信任包
`/etc/ssl/cert.pem`；`HttpClient` 与 libtorrent 的 HTTPS web 种子都靠它装载
信任锚，不要改回构建前缀内的 `ssl/` 目录，那样编译期临时目录里的证书为空，
所有 HTTPS 校验都会失败。Boost 只要头文件与一个最小的 CMake 配置：Homebrew
的 boost formula 没有 x86_64 macOS bottle（Intel runner 只能源码编译几十分钟），
因此由 `scripts/fetch-boost.sh` 按 `cmake/boost-ns.lock` 解包固定版本的 Boost
头文件并生成只含 `Boost::headers` 的 `BoostConfig.cmake`。libc++ 与
libSystem 动态链接（系统自带），其余全部进 dylib。

本地单架构（`arch` 取 `arm64` 或 `x86_64`）：

```bash
brew install cmake ninja
export MACOSX_DEPLOYMENT_TARGET=11.0
export CC=clang CXX=clang++

# 1) 静态 OpenSSL（pin）、静态 SQLite/zlib 与 Boost 头文件（pin）
scripts/fetch-openssl.sh "$PWD/deps/openssl-ns"
EXTRA_CFLAGS=-fPIC scripts/fetch-sqlite.sh "$PWD/deps/sqlite-ns"
EXTRA_CFLAGS=-fPIC scripts/fetch-zlib.sh "$PWD/deps/zlib-ns"
scripts/fetch-boost.sh "$PWD/deps/boost-ns"
# 2) libtorrent（pin，静态 + trim + LTO）
scripts/fetch-libtorrent.sh "$PWD/deps/libtorrent-ns"
cmake -S deps/libtorrent-ns -B deps/lt-build -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=11.0 -DCMAKE_OSX_ARCHITECTURES=$arch \
  -DCMAKE_PREFIX_PATH="$(brew --prefix)" -DBoost_ROOT="$PWD/deps/boost-ns" \
  -DOPENSSL_ROOT_DIR="$PWD/deps/openssl-ns" \
  -DBUILD_SHARED_LIBS=OFF -Dwebtorrent=OFF -Dlogging=OFF \
  -Dbuild_tests=OFF -Dbuild_examples=OFF -Dbuild_tools=OFF -Dpython-bindings=OFF \
  -DCMAKE_INTERPROCEDURAL_OPTIMIZATION=ON
cmake --build deps/lt-build
# 3) SDK（自包含 + trim + LTO）
cmake -S . -B deps/sdk-build -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=11.0 -DCMAKE_OSX_ARCHITECTURES=$arch \
  -DCMAKE_BUILD_WITH_INSTALL_NAME_DIR=ON \
  -DCMAKE_PREFIX_PATH="$(brew --prefix)" -DBoost_ROOT="$PWD/deps/boost-ns" \
  -DOPENSSL_ROOT_DIR="$PWD/deps/openssl-ns" \
  -DNODESTONE_LIBTORRENT_ROOT="$PWD/deps/lt-build" \
  -DNODESTONE_LIBTORRENT_LIBRARY="$PWD/deps/lt-build/libtorrent-rasterbar.a" \
  -DNODESTONE_LIBTORRENT_INCLUDE_DIR="$PWD/deps/libtorrent-ns/include" \
  -DNODESTONE_SELF_CONTAINED=ON -DNODESTONE_TRIM_LIBTORRENT=ON -DNODESTONE_LTO=ON \
  -DSQLite3_LIBRARY="$PWD/deps/sqlite-ns/libsqlite3ns.a" \
  -DSQLite3_INCLUDE_DIR="$PWD/deps/sqlite-ns" \
  -DZLIB_LIBRARY="$PWD/deps/zlib-ns/libzns.a" \
  -DZLIB_INCLUDE_DIR="$PWD/deps/zlib-ns/include" \
  -DNODESTONE_BUILD_TESTS=ON -DNODESTONE_BUILD_BINDINGS=OFF
cmake --build deps/sdk-build
ctest --test-dir deps/sdk-build --output-on-failure
```

universal2 就是把这个流程在 `x86_64` 与 `arm64` 上各跑一遍
（`native-release.yml` 的 `bundle-macos-slice` 矩阵：`macos-15-intel` 出
`x86_64`、`macos-15` 出 `arm64`），然后在 `bundle-macos` 里
`lipo -create` 合并两个 slice 为 `libnodestone.0.4.0.dylib`，再建
`libnodestone.0.dylib`、`libnodestone.dylib` 两个软链（与 Linux 的 SONAME 版本
链同形），strip 并 ad-hoc `codesign --force --sign -`，最后用 `otool -arch`
逐 slice 校验 `LC_ID_DYLIB` = `@rpath/libnodestone.0.dylib`、最高 `minos` 为
11.0。CMake 侧在 Apple 上：`INSTALL_NAME_DIR` 为 `@rpath`、`MACOSX_RPATH=ON`，
自包含开关加 `-Wl,-dead_strip`（对应 GNU ld 的 `--gc-sections`），不加
`-static-libstdc++`/`-static-libgcc`（Apple 平台没有这两个库，libc++ 与
libSystem 走系统动态）。

要在 GitHub Actions 上验证 macOS 测试（以及 Linux arm64、Windows arm64）：

```bash
gh workflow run platform-tests.yml --ref <branch>
gh workflow run platform-tests.yml --ref <branch> -f platforms=macos-arm64,macos-x86_64
```

## 3. 运行测试

```bash
ctest --test-dir /c/build/nodestone-sdk --output-on-failure
```

预期：全部单元、端到端与 C ABI 用例通过；用例矩阵、夹具与那次 Boost.Asio ODR 崩溃的完整记录见 [`design/testing.md`](design/testing.md)。

macOS（以及 Linux arm64、Windows arm64）上的 `ctest` 由手动工作流
`.github/workflows/platform-tests.yml` 覆盖（见 2.1、2.2）；本地在 2.2 的
`cmake --build` 之后同样跑 `ctest --test-dir deps/sdk-build --output-on-failure`。
macOS 的测试可执行文件通过 `@rpath` 运行时查找构建树里的 `libnodestone.dylib`，
不需要额外设置 `DYLD_LIBRARY_PATH`。macOS 默认只在 `lo0` 上配置 `127.0.0.1`，
端到端夹具的 data host `127.0.0.2` 需要先加回环别名：
`sudo ifconfig lo0 alias 127.0.0.2 up`（`platform-tests-macos.yml` 已这样做）。

### 在 Windows 上运行测试

测试可执行文件需要 `libtorrent-rasterbar.dll`、OpenSSL 和 SQLite
位于其旁边。构建会自动将从 fork 构建的 libtorrent DLL 复制过去。如果
`ctest` 仍报告 `STATUS_DLL_NOT_FOUND`（`-1073741515`），请先将 MSYS2
`ucrt64/bin` 目录放到 `PATH` 上：

```bash
export PATH=/c/msys64/ucrt64/bin:$PATH
ctest --test-dir /c/build/nodestone-sdk --output-on-failure
```

端到端套件在 `127.0.0.1` 和
`127.0.0.2`（两者都在 `127.0.0.0/8` 内）上绑定回环 HTTP 监听器，因此不需要网络访问，也不需要
防火墙例外（macOS 默认未配置 `127.0.0.2`，见 2.2 的回环别名说明）。

## 4. 构建绑定

当 `NODESTONE_BUILD_BINDINGS=ON` 且找到相关工具链时，两个绑定都是主构建的一部分；
未找到时各自降级为“跳过”。

```bash
# Java：编译源码、构建 JNI 库、打包 jar
cmake --build /c/build/nodestone-sdk --target nodestone_jni jar

# .NET：构建 netstandard2.0 托管程序集
cmake --build /c/build/nodestone-sdk --target nodestone_dotnet

# .NET 冒烟控制台（net8.0）
cmake --build /c/build/nodestone-sdk --target nodestone_dotnet_smoke
```

JNI 库静态链接 MinGW 运行时，因此 JVM 无需在其搜索路径上包含 MinGW 的 `bin`
目录即可加载它；SDK DLL 本身会被复制到 `nodestone_jni.dll` 旁边，连同其
依赖闭包。加载器细节见绑定 README。

## 5. 安装

```bash
cmake --install /c/build/nodestone-sdk --prefix /some/prefix
```

安装 `bin/nodestone.dll`（及其导入库 `lib/libnodestone.dll.a`）、
`include/nodestone/` 下的五个公共头文件（其中 `nodestone_version.h` 是 CMake
从 `project(NodestoneSDK VERSION ...)` 生成的，`export.h` 包含它），以及
`lib/cmake/NodestoneSDK/` 下的 CMake 包配置。

macOS 上的安装产物是 `lib/libnodestone.<sdk_version>.dylib`（安装名
`@rpath/libnodestone.<major>.dylib`，与发版包一致）及 CMake 生成的
`libnodestone.<major>.dylib`、`libnodestone.dylib` 软链，外加同一组头文件与
`lib/cmake/NodestoneSDK/` 包配置；使用方链接 `-lnodestone` 并把 rpath 指到
安装前缀的 `lib/` 即可。

下游项目随后只需：

```cmake
find_package(NodestoneSDK CONFIG REQUIRED)
target_link_libraries(my-launcher PRIVATE Nodestone::SDK)
```

```bash
cmake -S . -B build -G Ninja \
  -DCMAKE_PREFIX_PATH="/some/prefix;C:/msys64/ucrt64" \
  -DOPENSSL_ROOT_DIR="C:/msys64/ucrt64"
```

`NodestoneSDKConfig.cmake` 会为 OpenSSL、Boost、SQLite3 和 zlib 重新运行
`find_dependency()`，并导出其构建所针对的 libtorrent 位置为
`NodestoneSDK_LIBTORRENT_ROOT` / `NodestoneSDK_LIBTORRENT_INCLUDE_DIR`。这些
是信息性的：已安装的目标已携带 libtorrent 头文件所需的所有编译
定义，且 SDK 的公共头文件不包含任何 libtorrent 头文件。

请记得随启动器一起分发 `nodestone.dll` **及其**依赖闭包（libtorrent、
OpenSSL、SQLite3、zlib、MinGW C/C++ 运行时），或将它们保留在
`PATH` 上；Windows 启动器不能依赖构建机器上的 MSYS2
安装存在。

**用 `-DNODESTONE_SELF_CONTAINED=ON` 构建则没有闭包这回事**：libtorrent、
OpenSSL、SQLite、zlib 和 MinGW 运行时全部链进 `nodestone.dll`，`bin/` 下只有它一个
文件，导入表只剩 Windows 系统 DLL 与 UCRT。发版用的就是这个配置，详见
[`release-playbook.md`](release-playbook.md)。该配置要求 zlib 的**静态库**
（`libz.a`）：`ZLIB_USE_STATIC_LIBS` 只是"优先"，找不到静态库时会退回导入库
而不作声，配置阶段会据此直接报错。代价是单文件 raw 体积从约
1.9 MB 涨到 14.6 MB，但不再需要分发另外七个 DLL，压缩后的包反而小 25%。

再叠一层 `-DNODESTONE_LTO=ON`（libtorrent 那边同样要
`-DCMAKE_INTERPROCEDURAL_OPTIMIZATION=ON`）还能再降一档：跨 libtorrent/SDK
边界做内联后本地 raw 从 14,630,400 降到 12,880,384，同一棵包树打出的 zip 从
5,832,592 降到 5,311,092（−10.1%）；CI 上 `.zip` 从 5,909,334 降到 5,395,077。
默认关着，因为它让链接变成一次 3 分钟、91 个 LTRANS 作业的串行编译，而
libtorrent 的归档中间产物会涨到 100 MB。可复现性不受影响：同一个
`SOURCE_DATE_EPOCH` 下两次完整 LTO 链接逐字节相同，CI 连跑两次归档
sha256 也一致。

## 6. TLS 根证书

SDK 有**两条独立的 TLS 链路**，两边都以操作系统自己的信任库为唯一信任
来源：没有随包的 CA 证书文件，也没有需要配置的 bundle。

### A 段：`HttpClient`（清单、`.torrent`、raw_file、镜像探测）

`HttpClient` 的 `ssl::context` 只从这两步装载信任锚，**每一步都是追加**，
任何一步失败都不影响已装载的部分：

1. OpenSSL 编译期默认路径（`set_default_verify_paths()`）。Unix 上这通常
   就够了：Linux 用发行版 OpenSSL 的默认路径，macOS 上由
   `--openssldir=/etc/ssl` 指向系统 `/etc/ssl/cert.pem`（见 2.2）；Windows 上
   一般找不到东西。
2. Windows **ROOT 证书库**：用 `CertOpenSystemStoreA(0, "ROOT")` 枚举，每张
   证书经 `d2i_X509()` 后 `X509_STORE_add_cert()` 加进
   `SSL_CTX_get_cert_store()` 返回的那一个 store。**不调用
   `SSL_CTX_set_cert_store()`**——它是替换语义，会把第 1 步刚装载的锚点整个
   丢掉（libtorrent fork 早年正是踩了这个坑）。受限账户下
   `CertOpenSystemStoreA()` 返回 NULL（`GetLastError() == 5`），此时该步
   静默跳过，不作致命错误。

本机实测（OpenSSL 3.6.2 / Windows 10）：仅第 2 步导入 **59** 张系统根证书，
`www.example.com` 与 `piston-meta.mojang.com` 的完整校验链均通过
（`X509_V_OK`）。`HttpClient::get()` 对
`https://piston-meta.mojang.com/...`、`https://www.example.com/`、
`https://api.github.com/` 均返回 200。
同时 `self-signed.badssl.com`、`expired.badssl.com`、`wrong.host.badssl.com`
仍然被拒绝（`certificate verify failed`），说明放宽的只是锚点来源，不是
校验本身。

TLS 校验使用操作系统的信任库，没有需要配置的 bundle：SDK 不读
`NODESTONE_CA_BUNDLE` / `CURL_CA_BUNDLE` / `SSL_CERT_FILE`，也不在
DLL 所在目录或平台默认路径里搜索任何 CA 文件。

`ErrorCode::CaBundleMissing`（C ABI 的 `NS_ERROR_CA_BUNDLE_MISSING`，值 **42**）
的枚举值保留不动（C ABI / Java / .NET / Rust 都绑了这个数字），只是为了 ABI
兼容：TLS 不再读任何 bundle，`Client::create()` 也不会因为它拒绝创建客户端。

### B 段：libtorrent 的 HTTPS Web 种子

这条链路走 fork 自己 `lt::session` 的 `m_ssl_ctx`，与 `HttpClient` 完全
无关。

信任锚的装载方式**曾经**是个缺口，现在已修在 fork 里：pin 的提交之前，
`start_session()` 先 `set_default_verify_paths()` 再用
`SSL_CTX_set_cert_store()` 装一个私有 store——那是替换而非合并语义，常规
Windows 账户下 121 个锚点塌成 56 个，`CertOpenSystemStoreA` 本身失败时（受限
或非交互账户，`GetLastError() == 5`）直接归零。现在改为往 context 已有的 store
里导入，只有确实没有 store 时才自建。修复随 `cmake/libtorrent-ns.lock` 的 pin
一起进来（`7e53019e7`），不再是一份 `cmake/fork-pending/` 补丁。

发行包不再附带 `ca-bundle.crt`，SDK 的 `Client::create()` 也不再向环境发布任何
bundle 路径：两段都只从操作系统信任库取信任锚，没有 bundle 可以配置。B 段的锚点
合并修复已随 fork 的 pin 进入构建（`7e53019e7`），所以受限账户下也不再需要 bundle
兜底；`native-release.yml` 与 `nodestone-sys/build.rs` 里不再有与 bundle 相关的
打包或校验步骤。

## 7. 代理（HTTP / SOCKS5）

SDK 有两条完全独立的网络链路，两条都读同一套代理环境变量：`HttpClient`
（清单、`.torrent`、raw_file、镜像探测）和 libtorrent 的 web 种子。前者按 curl
的约定实现得比较完整（CONNECT、逐跳处理、重定向预算），后者只能利用
libtorrent 的 `settings_pack::proxy_*`——它是 **session 级**的，没有 per-torrent
覆盖，也没有 `no_proxy`，所以豁免是在 fork 里按每条 web 种子单独判定的。

环境变量优先。没有配置任何代理环境变量时，Windows 上两条链路都会回退到当前用户
「Internet 选项」里的静态系统代理（`HKCU\Software\Microsoft\Windows\CurrentVersion\
Internet Settings` 的 `ProxyEnable` / `ProxyServer` / `ProxyOverride`）。Linux 与
macOS 不读取系统代理，只用环境变量。设置 `NODESTONE_SYSTEM_PROXY=off`（也接受
`0` / `false` / `no` / `disable` / `disabled`，大小写不敏感）可关闭 Windows 系统
代理回退；环境变量代理仍照常生效。

Windows 的 `AutoConfigURL`（PAC）**不会被评估**。只要检测到它，请求就明确失败并在
错误信息里说明 PAC 不受支持，而不会忽略它改走直连或改用静态值；要使用代理请配置
静态 `ProxyServer` 或 `http_proxy` / `https_proxy`。`ProxyServer` 支持单个
`host:port`，也支持 `http=host:port;https=host:port` 的分 scheme 写法（按目标
scheme 选择）；`socks=` 会明确报不支持。`ProxyOverride` 支持分号或逗号分隔、
`<local>`、`*` 通配、域名后缀以及可选的 `:port`。引擎只有一个 session 级代理：
系统代理为分 scheme 写法时优先取 `https`，没有 `https` 才取 `http`；转换给
libtorrent 的 `ns_no_proxy` 时只保留 fork 能表示的项（`*`、域名、`host:port`），
`<local>` 与任意字符通配会被丢弃。

### 变量与优先级

| 目标 | 依次尝试 | 说明 |
| --- | --- | --- |
| `http://` | `http_proxy` → `HTTP_PROXY` → `all_proxy` → `ALL_PROXY` | 小写优先 |
| `https://` | `https_proxy` → `HTTPS_PROXY` → `all_proxy` → `ALL_PROXY` | 小写优先 |

`HttpClient` 严格按目标 scheme 选；引擎只有一份设置，所以按
`https_proxy` → `HTTPS_PROXY` → `http_proxy` → `HTTP_PROXY` → `all_proxy` →
`ALL_PROXY` 的顺序取第一个，`https_proxy` 优先是因为它覆盖面更广（TLS 源）。
两条链路的 `no_proxy` 语义完全一致。

* **小写优先**：两个大小写形式都存在时用小的那个，这是 curl 的选择，也让
  "全局设了 `HTTP_PROXY`、只想给这一个进程换掉"成为可能。
* **空串等于未设置**：`http_proxy=` 不会把请求导向空地址，而是当作没配，
  继续往下找。这样"临时清掉"不必 `unset`。
* **`http://` 前缀可有可无**：`proxy.corp:3128` 与
  `http://proxy.corp:3128` 等价；省略端口时按 http 默认的 80。
* **支持的 scheme 只有三种**：`http://`（可省略）、`socks5://`、`socks5h://`。
  省略端口时 SOCKS5 按 1080。值是 `socks4://`、`https://`（代理自身走 TLS，
  本 SDK 不支持）或其他 scheme 时，请求**直接失败**并说明原因，不会退回直连
  ——绕过运维设定的代理把流量发到外网，比失败更糟。
* **`socks5://` 与 `socks5h://` 的差别在谁解析域名**：前者在本地解析、只把
  IP 发给代理（代价是 DNS 泄漏到本机，但代理看不到你访问谁）；后者把域名交给
  代理（`ATYP=0x03`），适合本机解析不到目标名、或本机 DNS 被污染的环境。这与
  curl 的同名 scheme 语义一致。

### `no_proxy`

逗号分隔，大小写不敏感，命中就走直连：

* `*` 匹配一切，等于关掉代理；
* `example.com` 匹配 `example.com` 本身和它下面的所有子域（`cdn.example.com`），
  但**不**匹配 `notexample.com`，也不匹配 `example.com.evil.net`——按标签边界
  比对，不做裸后缀匹配；
* 前导点 `.example.com` 与 `*.example.com` 都是同一意思，写不写都行；
* `example.com:8080` 只在该端口命中，`example.com` 则任意端口都命中。

`no_proxy` 的判定在解析代理值**之前**完成，所以一个写坏的代理变量不会连累
被排除的内网主机——它照样直连。

**`127.0.0.1` / `localhost` 不会被自动绕过。** 设了代理，连本地源也会走代理。
这是 curl 的语义，不是缺陷：代理端口在 loopback 上是真实部署（SSH 隧道、本机
sidecar 都这么用），自动豁免会让那类部署静默失效。要在本地开发时直连，显式写
`no_proxy=127.0.0.1,localhost`。

这一条对 SDK 自己的端到端测试同样成立，所以 `tests/e2e/e2e_test.cpp` 在启动
本地源之前会清掉全部八个代理变量，并设置 `NODESTONE_SYSTEM_PROXY=off`
（`clear_proxy_environment()`），单元测试的代理环境守卫也做同样处理。否则开发者
shell 里导出的代理或 Windows 系统代理会让整套用例全部报"连不上代理"，看起来像是
代理功能坏了，实际只是环境被污染。清变量的是测试，不是客户端——客户端保持与
curl 一致。

### 引擎侧的 `no_proxy`：一条种子一个判定

libtorrent 的代理是 session 级设置，但一个 Nodestone torrent 按协议就带着
**每个 host 一个 HTTP 源**：它的 origin，加上 `ns-mirrors` 里的每个前缀；同一个
session 里还可能有来自不同 origin 的 torrent。所以"这个 host 走不走代理"只能在
建每条 web 种子连接时判，不能交给引擎。

fork 为此加了 `settings_pack::ns_no_proxy`（字符串，语法与本节的 `no_proxy`
相同），在 `torrent_engine.cpp` 里由同一批环境变量填入。命中的种子会：
TCP 直连目标、请求行用 origin-form、并且**不**带 `Proxy-Authorization`——
最后一条是关键，否则代理凭据会被送给源站。

对等体（peer）与 tracker 连接不受影响：`ns_no_proxy` 说的是 torrent 自己指定的
HTTP 源，不是 swarm 连通性。

一个引擎侧的副作用值得知道：一旦配了代理，libtorrent 会按
`proxy_peer_connections` 改开一个代理用的 UDP 监听 socket，BT 的入站形态随之
变化。对以 web 种子为主的 Nodestone 下载影响可接受，但如果同一进程既做种又
要求 BT 入站可连，就把 `no_proxy` 写全、或干脆别在设了代理的 session 上做种。

### 两种代理方式

* **`http://` 目标**：请求行用绝对 URI 形式
  （`GET http://host/path HTTP/1.1`），TCP 连到代理。
* **`https://` 目标**：先发 `CONNECT host:443 HTTP/1.1` 建隧道，代理回 2xx
  之后在同一条 TCP 流上做 TLS 握手。**SNI 和证书校验都针对目标主机，不是
  代理**，所以中间人拿不到明文；隧道内的请求回到 origin-form，不再带代理
  凭据。代理回非 2xx（例如 407）时错误信息里带上状态码。

SOCKS5 则是另一种形态：它是一条**透明字节流**隧道，握手一次之后 TLS 握手、
请求、响应体全部原样跑在同一条流上。所以 SOCKS5 对 `http://` 目标同样生效
（不像 CONNECT 只用在 `https://` 上），也没有"绝对 URI 形式"这一说。

### 代理认证

`http://user:pass@proxy.corp:3128` 里的 userinfo 会生成
`Proxy-Authorization: Basic <base64>`。凭据**只花在 CONNECT 上**，不进隧道
内部，代理看不到它转发的请求内容。用户名和密码都支持百分号转义
（`p%40ss` 之类）。

`socks5://user:pass@proxy.example.com:1080` 则走 RFC 1929 用户名/密码子协商：
客户端在方法协商里同时给出 `0x00`（无认证）与 `0x02`（用户名密码），代理选哪个
就用哪个；代理两个都不接受时请求失败并说明原因，不会悄悄直连。密码在缓冲区里
用完后立即清零，错误信息与诊断里都不出现。

### SOCKS5 握手做了什么

握手是**同步完成的**，与同一次请求里随后那个异步 exchange 相比，它多占的
只有一次往返的时间：

1. `VER=0x05`，方法表按"有无凭据"给出 `[0x02, 0x00]` 或 `[0x00]`；
2. 代理选 `0x02` 时发 RFC 1929 子协商；
3. `CONNECT` 请求：`socks5h://` 发域名（`ATYP=0x03`），`socks5://` 先本地解析
   再发 `ATYP=0x01`/`0x04`；
4. 回复按帧读：先 4 字节头，再按 `ATYP` 读剩下的 BND 地址与端口，**一个字节都
   不多读**——否则 origin 的第一段响应会被吞进握手缓冲区，表现为请求超时。

回复不是 `0x00` 时报错，并给出可读的原因（规则拒绝、主机不可达等）。握手之后
的连接与直连等价，`connect_timeout` 覆盖整段握手。

### 诊断

`Client::diagnostics()` 会多两行：

```text
  proxy:         http://proxy.corp:3128 (from https_proxy)
  web seed proxy: proxy.corp:3128
```

`proxy:` 是 `HttpClient` 认的值（from 后面是命中的变量名）。`web seed proxy:`
是引擎实际生效的代理，只写 `host:port`，有用户名时追加
`(authenticated)`，**从不含密码**；没配代理时是 `none`。引擎拿到的一个坏值
不会被藏起来——那一行会写成 `none (configured proxy unused: <原因>)`，因为
客户端仍能下载（走直连），静默降级才是真正的问题。

密码永远打成 `***`，用户名保留——用户名不是秘密，而且能告诉支持人员是哪个
账号被代理拒了。值是坏的 scheme 时，这一行直接写出原因，与请求失败的信息
一致。

### 既有契约在代理路径上同样成立

* **CONNECT 的时间算在连接预算里**（`connect_timeout`），不是总预算。一个
  接得住 TCP 却永不回应 CONNECT 的代理，算"连得慢"，不算"传得慢"。
* **整条重定向链共用总预算**（`total_timeout`），代理路径不会让预算翻倍。
* 低速中止：响应体超过 5 MiB 时，`total_timeout` 窗口内的字节进展不足 `max(64 KiB, 16 KiB/s × 窗口)` 即失败；32 MiB 文档响应上限、最多 8 次重定向不变。连接/传输瞬时失败与 429/502/503/504 最多重试 2 次（遵循 `Retry-After`，上限 10 秒）。
* 连不上代理时报的是"连不上代理 `host:port`"，不会误报目标源不可达。

### 没做的事

* **SOCKS4 / SOCKS4a**：SOCKS5 的部署面已经完全覆盖它，多一种 scheme 只是多
  一条需要维护的握手路径；配了 `socks4://` 会明确报错，不会静默直连。
* **`https://` 形式的代理**（HTTP/1.1 over TLS 到代理本身）：要额外一层 TLS
  到代理，且真实部署极少；同样显式报错。
* **PAC / WPAD 自动配置**：要嵌一个 JS 引擎，代价远超收益；检测到 `AutoConfigURL`
  会明确报错，不会静默直连。
* **Linux / macOS 的系统代理**：只读环境变量。Windows 的静态系统代理支持见上面的
  章节；`NODESTONE_SYSTEM_PROXY=off` 可让它完全不读注册表。

## 8. HTTP 压缩（`Accept-Encoding`）

`HttpClient` 发出的**每一个**请求都带 `Accept-Encoding: gzip, deflate`，解压在
`src/inflate.cpp` 里，用的是 zlib 本身。

为什么值得开：SDK 拉的东西重复度极高——NSCI 载荷大半是同样几个输入的派生
产物，清单源发的 JSON 是文本、压缩比常常一个数量级——而镜像的吞吐才是会话里
真正变化的部分。压缩省下的是那一段。

### 解码在做什么

* `gzip` / `x-gzip`：按 RFC 1952 解，zlib 校验 CRC32 与 ISIZE 尾部。
* `deflate`：RFC 9110 说是 zlib 包装（RFC 1950），但线上相当一部分服务器发
  裸 deflate（RFC 1951）。两者**按头两个字节区分**（CM=8、CINFO≤7、BE 字模
  31），两种都收。这个嗅探是单向的：判成 zlib 就只按 zlib 解，判错时报错而
  不是改口去试另一种——反过来的误判会静默产出垃圾字节。
* 多重编码（`gzip, gzip`）按头部顺序**逆序**剥。
* `identity` 与缺头部都表示"原样"。

失败即失败，不留"看起来合理"的半成品：流截断（`ended before the stream
did`）、CRC 不符（`cannot decode the gzip-encoded body`）、标签与内容不符、
流结束后还有字节，全部让这次传输失败，而不是把短了的字节交给清单解析器或
写进 piece 缓存。

### 拒绝不是自己请求的编码

收到 `br`、`zstd` 之类没在 `Accept-Encoding` 里出现过的编码时直接失败，而不是
存下来。这类响应要么来自会自作主张改编码的中间层，要么来自配置错乱的源；两种
情况下把字节当成载荷都是错的。

### 解压炸弹

解析器的 `body_limit`（`get` 默认 32 MiB）数的是 **socket 上的字节**，看不到
解压后的体积，所以解码器另有一份计数：解出的字节数超过同一个上限即失败
（`the decoded body is larger than the configured limit of N bytes`）。

### 进度与 `Content-Length`

`Content-Length` 是线上字节数，解压后对不上。响应一旦带编码，`on_total`
回调拿到的就是 `-1`（长度未知），而不是一个会让进度条跑过 100% 的数字。
低速中止用的仍然是线上字节数。

### 与 `Range` 的关系

SDK 的 HTTP 请求不设 `Range`（分片由 libtorrent 的 Web 种子那条腿做，不走
`HttpClient`）。e2e 的本地源在收到 `Range` 时也不会压缩，因为字节区间寻址的是
资源本身，编码之后偏移就没有意义了——那条规则写进了本地源，作为一项回归检查。

### 构建期不变式

zlib 是**硬依赖**：`find_package(ZLIB REQUIRED)`，缺了配置阶段直接失败。
没有"悄悄不发 `Accept-Encoding`"这条退路——那样的构建看起来和正常的完全一样，
代价要等到有人抱怨"CDN 慢"才显形。

`NODESTONE_SELF_CONTAINED=ON` 还要求的是**静态库**：`ZLIB_USE_STATIC_LIBS` 只是
"优先"，找不到 `libz.a` 时会退回导入库且不作声，于是"自包含"包里又冒出
`zlib1.dll`。所以那种情况在配置阶段就被拒绝（见
`CMakeLists.txt` 里的 import-library 守卫）。

在 ELF 上还多一道：静态库里的**每个目标文件都必须是 `-fPIC` 编的**，否则
`libnodestone.so` 链接时报

```text
/usr/lib/x86_64-linux-gnu/libz.a(zutil.o): relocation R_X86_64_PC32 against
symbol `z_errmsg' can not be used when making a shared object; recompile with -fPIC
```

`native-v0.3.0` 的 Linux job 正是死在这里。发行版的 `libz.a` 就是非 PIC 的，
文件名和版本号都看不出这一点，所以 `CMakeLists.txt` 不猜而是**证**：拿这个归档
编一个最小的 shared object 出来，编不过就报错并打印链接器原文。发版流程因此
不走发行版归档，而是用 `scripts/fetch-zlib.sh` 从 pin 现编一份（无条件带
`-fPIC`），再通过 `-DZLIB_LIBRARY` 传进去。

```bash
scripts/fetch-zlib.sh /c/build/zlib-ns
# 输出 libzns.a + include/，并打印 zlib_library / zlib_include_dir
cmake -S . -B build -DZLIB_LIBRARY=/c/build/zlib-ns/libzns.a \
                     -DZLIB_INCLUDE_DIR=/c/build/zlib-ns/include
```

脚本的编译开关在 `cmake/zlib-ns.lock`，其中 `-D_LARGEFILE64_SOURCE=1` 是
必需的：`gzguts.h` 只有经由 `zconf.h` 的这个分支才会包含 `<unistd.h>`，
少了它 `gzread`/`gzwrite`/`gzlib` 会在没有声明的情况下调用 `read()`/`write()`/
`lseek()`，编译器按 `int` 推断并截断 64 位偏移。SDK 自己不用 `gz*`，但这些
目标文件在归档里，所以脚本要求**零警告**，有警告即失败。

不用 OpenSSL 自带的 zlib：OpenSSL 3 的 `c_zlib` 是**运行期**通过 DSO 加载
`zlib1.dll` 的，机器上没有那个 DLL 时 `BIO_f_zlib()` 返回 NULL 而链接照样
成功——正是上面那条检查要防的形态。

## 9. 停滞检测、取消与并发

这三件事都落在"一次 `downloadFiles()` 怎么推进"上，放在一起说明。

### 停滞窗口 `stall_timeout_seconds`

判据是**载荷字节有没有进展**，与连了几个对等体无关：`total_wanted_done` 涨了
就重置窗口，否则窗口走完即失败。这样才盖得住旧判据漏掉的形态——对等体连着、
或者一条 web 种子的 TCP 连接明明活着，却一个字节都不来；从传输层看连接从没
空闲过，任何 socket 级超时都不会触发。所以错误信息分成两条：`no connected
peers` 与 `despite N connected peer(s)`，调用方一眼能看出该查网络还是该查源。
默认 30 秒。C++ 侧填 `0` 关闭这项检查；C ABI 侧填**负数**关闭、填 `0` 是
"用默认值"，因为 `0` 在那里已经被"取默认值"的约定占掉了（见
[`c-api.md`](c-api.md)）。

### 取消真的能打断 HTTP

`HttpClient::get` / `download_to_file` 不再用裸 `ioc.run()` 跑到完成，而是每
50 ms 让出一次并检查 token（`drive()`）。因此卡住的 DNS 解析、卡住的 TLS
握手、正在拉取的 `latest.json` / `.minisig` / `.torrent` 都会在下一个 50 ms
切片被打断，报 `NS_ERROR_CANCELLED`，而不是先把 `total_timeout` 走满。这里
**没有**引入后台 io 线程：仍然是阻塞、驱动到完成，只是驱动改成了带截止的循环。

### 并发下载：一个轮询器，多个种子

`downloadFiles()` 先把整批的种子都 `add()` 进去（或对已在会话里的
`prioritize()`），然后**一次** `wait_for_all()` 把最多 `max_parallel_torrents`
个种子放在同一个线程上轮询；一个完成就补下一个。

不能靠"多开几个线程各调 `wait_for()`"来并行：会话只有一条告警队列，每个线程
`pop_alerts()` 都会抢走别人的告警，于是等待 `cache_flushed_alert` 的那段会空转
满 60 秒预算。并发上限也不能只写在轮询器里——libtorrent 的 `active_limit`（40）
和动态计算的 `connections_limit`（`max_parallel_torrents × max_web_seed_connections + 128`，夹在 512–4096，默认 512）是会话级的，`max_web_seed_connections` 是**每种子**
的，所以把一整批种子提前全加进会话，就等于让它们全部同时传输。这也是为什么
`add()`/`prioritize()` 被搬进了 `wait_for_all()`，由它按上限逐个放行。

`Progress` 是整批聚合的：`bytes_done`/`files_done` 是已完成组的累计加上在飞
组的实时值，`bytes_total`/`files_total` 是调用方已知的批次总量。
`current_nsfid` 取第一个仍在等待的种子的 NSFID——结构体本身没动（它镜像在 C
ABI 里），一个回调也带不了多个种子名。

## 故障排除

| 症状 | 原因 | 修复 |
| --- | --- | --- |
| 配置时 `OpenSSL NOTFOUND` | MSYS 风格路径 | 使用 `-DOPENSSL_ROOT_DIR=C:/msys64/ucrt64` |
| `libtorrent library not found` | `NODESTONE_LIBTORRENT_ROOT` 下没有库（例如指向了源码目录而不是构建目录） | 确认 `NODESTONE_LIBTORRENT_ROOT` 指向**构建**目录，或直接传 `-DNODESTONE_LIBTORRENT_LIBRARY=...libtorrent-rasterbar.dll.a` |
| `libtorrent headers not found` | 构建树把头文件留在源码目录，`ROOT` 下没有 `include/` | 传 `-DNODESTONE_LIBTORRENT_INCLUDE_DIR=<libtorrent 源码>/include`（只传 `ROOT` 时 CMake 会自动搜索，但搜不到源码目录） |
| 配置时报 “do not carry the Nodestone NCP extensions” | 原版 libtorrent | 按第 1 节构建 fork，并让它成为 `NODESTONE_LIBTORRENT_INCLUDE_DIR` |
| 配置时报 “carry the Nodestone web-seed metadata ... but not settings_pack::ns_source_filter” | 旧的打过补丁的树（含被删掉的那份 patch 打出来的） | 同上；这棵树缺 12 行 `settings_pack` 改动，编译一定会失败 |
| 配置时报 “... but not the web-seed switch-cost settings (ns_web_seed_stall_timeout/ns_web_seed_dwell)” | 有前两组接口、但早于 `fc9e4963c` 的 fork 树（0.3.0 时代的 pin） | 把 `cmake/libtorrent-ns.lock` 里 pin 的提交取出来重建：0.4.0 无条件设置这四个设置，缺了就是编译失败（见 `docs/libtorrent-patch.md`「切换成本」） |
| `error: compiling with TORRENT_USE_RTC requires ...` | 缺少 `TORRENT_USE_OPENSSL` 等 | 这些定义由 CMake 目标设置；不要在没有它们的情况下手动编译源码 |
| 测试以 `-1073741515` 退出 | 找不到运行时 DLL | 将 `C:/msys64/ucrt64/bin` 添加到 `PATH` |
| 进程退出阶段偶发 `0xC0000005`，栈里是 `tls_atexit.c` / `run_dtor_list` 或 `boost::asio` 的线程入口 | 不是 `thread_local` 析构缺陷，也不是工具链问题：是 Boost.Asio 线程后端 ODR 不一致破坏堆之后的后果（详见「关于端到端套件曾经的随机退出」） | 换工具链没有用（`mingw64` 和 `ucrt64` 都复现）。用带 `BOOST_ASIO_HAS_PTHREADS=1` 修复的 libtorrent fork 重建，见 `docs/libtorrent-patch.md` |
| TLS、代理、HTTP 压缩相关的报错 | 这些机制不在本篇 | 见 [`design/http-stack.md`](design/http-stack.md) 的「故障排除」一节 |
| 做种加进来但 `progress` 一直是 0、状态停在 `downloading` | 路径没有规范化 | 见 [`seeding.md`](seeding.md) 的路径要求 |
| `SQLite::SQLite3` 目标缺失 | CMake ≥ 3.31 重命名了它 | CMake 已使用 `SQLite3::SQLite3` |
| 配置时 `Could NOT find ZLIB` | 没装 zlib 开发包 | 安装 `mingw-w64-ucrt-x86_64-zlib`（Windows）或 `libz-dev`（Debian/Ubuntu）；故意不在可选项里，见 [`design/http-stack.md`](design/http-stack.md) |
| 配置时报 `NODESTONE_SELF_CONTAINED found the zlib import library ...` | 只找到 `libz.dll.a`，没有静态 `libz.a` | 装带静态库的 zlib 包，或传 `-DZLIB_LIBRARY=<path to libz.a>` |
| 自包含构建后 `nodestone.dll` 的导入表里仍有 `zlib1.dll` | 传了 `-DZLIB_LIBRARY`，但构建目录里留着更早一次配置写下的 `ZLIB_LIBRARY_RELEASE` 缓存项，`FindZLIB` 只在它为空时才看 `ZLIB_LIBRARY` | 重新配置即可：`CMakeLists.txt` 在给了 `-DZLIB_LIBRARY` 时会清掉那两个过期缓存项。要自查就看 `grep ^ZLIB_LIBRARY build/CMakeCache.txt` |
| 配置时报 `NODESTONE_SELF_CONTAINED: ... cannot be linked into a shared object` | ELF 上的 `libz.a` 不是 `-fPIC` 编的（Ubuntu 的就不是），链接器报 `relocation R_X86_64_PC32 ... recompile with -fPIC` | 用 `scripts/fetch-zlib.sh <dir>` 现编一份并传 `-DZLIB_LIBRARY=<dir>/libzns.a -DZLIB_INCLUDE_DIR=<dir>`；见第 8 节 |
| 自包含构建后 `nodestone.dll` 的导入表里仍有 `libsqlite3-0.dll` | 发行版的 `libsqlite3.dll.a` 或 `libsqlite3.so` 是导入库，自包含也只会把它原样链进去 | 用 `scripts/fetch-sqlite.sh <dir>` 现编的静态库：`-DSQLite3_LIBRARY=<dir>/libsqlite3ns.a -DSQLite3_INCLUDE_DIR=<dir>`。给了 `SQLite3_LIBRARY` 却仍是导入库时，配置阶段会直接报错；如果构建目录里还留着旧的 `SQLITE3_*` 缓存项，重新配置会报路径不一致，清掉 `CMakeCache.txt` 即可 |
| 响应解码失败，报 `cannot decode the gzip-encoded body` / `ended before the stream did` | 镜像给的压缩体坏了，或被中间层截断/篡改 | 不是客户端问题：重试或换源。这两条**故意**不让字节过关（见第 8 节） |
| 请求失败并报 `the server sent a br-encoded body` | 中间层自作主张改了编码 | 把它关掉（SDK 只声明 `gzip, deflate`），或换源 |
| 错误里出现 `only http://, socks5:// and socks5h:// proxies are supported` | 写了 `socks4://`、`https://` 或其他不支持的 scheme；这是显式报错，不会退回直连 | 改成 `http://`、`socks5://` 或 `socks5h://`（见第 7 节） |
| `socks5://` 代理下名字解析失败，而直连正常 | `socks5://` 由本地解析 DNS，本地解析不了内网名 | 改用 `socks5h://`，让代理解析（见第 7 节） |
| 请求走了代理，但本应直连的内网主机 | `no_proxy` 没覆盖到该主机 | 按第 7 节补一条 `no_proxy`（`example.com` 已覆盖其子域，别写成裸后缀以外的形式） |
| `the proxy at host:port refused the CONNECT ... (HTTP 407)` | 代理要认证，但变量里没有 userinfo | 写成 `http://user:pass@host:port`（见第 7 节） |
| 本地开发时请求莫名发往代理，报"连不上代理" | 设了代理而 `127.0.0.1`/`localhost` 不会自动绕过（curl 语义） | 加 `no_proxy=127.0.0.1,localhost`，或临时清掉代理变量（见第 7 节） |
| 本地设了代理，`ctest` 的 e2e 全红 | 旧测试会继承 shell 的代理变量 | 已修：`clear_proxy_environment()` 在 e2e 启动本地源前清掉八个变量；升级到含该提交的版本 |

---

适用 SDK <SDK 版本> · 最后核对 2026-12-08
