# 构建 Nodestone 客户端 SDK

本文档涵盖从干净检出开始的完整构建过程：先从 fork 构建 libtorrent，然后构建
SDK、其测试和绑定。

参考平台是 Windows 10 搭配 MSYS2/MinGW-w64，因为 SDK 正是在该平台上开发和测试的。CMake 是平台中立的，代码仅使用可移植的 C++17——只要 libtorrent 来自 Nodestone 的 fork（第 1 节），Linux 构建以发行版的 libtorrent/OpenSSL/Boost/sqlite 包即可同样工作。

## 0. 先决条件

| 工具 | 用途 | 测试版本 |
| --- | --- | --- |
| CMake | 配置/构建 | 4.5.0-rc1（要求 `>= 3.20`） |
| Ninja | 生成器 | 任意 |
| MinGW-w64 GCC | 编译器 | 16.2.0（MSYS2 **`ucrt64`** 环境） |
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
```

这两行分别对应 CMake 的两步探测：「有没有 Nodestone 的 Web 种子元数据」与
「是不是新到 SDK 要求的版本」。前者有、后者无，说明这棵树来自某个旧快照，
`src/torrent_engine.cpp` 会编译不过。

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
-- libtorrent         : Nodestone NCP extensions detected (ns-schemes/ns-mirrors, ns_source_filter)
```

**失败是硬失败，不是警告。** 头文件里缺 Nodestone 接口时配置会直接终止，
并区分两种情况："原版 libtorrent"（四个访问器都没有）与"旧的打过补丁的树"
（有访问器但没有 `ns_source_filter`）。两种都会给出 fork 的 clone 命令和锁文件
位置。之所以不能降级成警告：`src/torrent_engine.cpp` 无条件使用这些接口，
库不对就是编译不过，配置阶段说清楚比编译到一半报 `no member named
'ns_file_paths'` 有用得多。

### 构建选项

| 选项 | 默认值 | 含义 |
| --- | --- | --- |
| `NODESTONE_BUILD_SHARED` | `ON` | 将 `nodestone` 构建为共享库（否则为静态） |
| `NODESTONE_BUILD_TESTS` | `ON` | 构建单元测试和端到端测试 |
| `NODESTONE_BUILD_BINDINGS` | `ON` | 构建 Java 和 .NET 绑定 |
| `NODESTONE_WARNINGS_AS_ERRORS` | `OFF` | `-Werror` / `/WX` |

### 产物

* `nodestone.dll`（+ 导入库）—— SDK。
* `tests/nodestone_unit_tests.exe`、`tests/nodestone_e2e_tests.exe`。
* `bindings/java/nodestone_jni.dll`，以及通过 `jar` 目标生成的 `nodestone-sdk.jar`。
* `bindings/dotnet/Nodestone.Sdk/bin/.../Nodestone.Sdk.dll`，通过
  `nodestone_dotnet` 目标生成。程序集版本由 CMake 以
  `-p:NodestoneSdkVersion=${PROJECT_VERSION}` 传给 `dotnet build`，派生规则见
  `bindings/dotnet/Directory.Build.props`；不经过 CMake 直接 `dotnet build`
  时该属性为空，构建会给出警告而不是自己编一个版本号。

## 3. 运行测试

```bash
ctest --test-dir /c/build/nodestone-sdk --output-on-failure
```

预期：61 个单元测试用例和 23 个端到端测试用例全部通过；用例矩阵、夹具与那次
Boost.Asio ODR 崩溃的完整记录见 [`design/testing.md`](design/testing.md)。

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
防火墙例外。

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

自包含构建（`-DNODESTONE_SELF_CONTAINED=ON`）与 LTO 的体积收益、构建代价和
可复现性结论见 [`release-playbook.md`](release-playbook.md)。

## 故障排除

| 症状 | 原因 | 修复 |
| --- | --- | --- |
| 配置时 `OpenSSL NOTFOUND` | MSYS 风格路径 | 使用 `-DOPENSSL_ROOT_DIR=C:/msys64/ucrt64` |
| `libtorrent library not found` | `NODESTONE_LIBTORRENT_ROOT` 下没有库（例如指向了源码目录而不是构建目录） | 确认 `NODESTONE_LIBTORRENT_ROOT` 指向**构建**目录，或直接传 `-DNODESTONE_LIBTORRENT_LIBRARY=...libtorrent-rasterbar.dll.a` |
| `libtorrent headers not found` | 构建树把头文件留在源码目录，`ROOT` 下没有 `include/` | 传 `-DNODESTONE_LIBTORRENT_INCLUDE_DIR=<libtorrent 源码>/include`（只传 `ROOT` 时 CMake 会自动搜索，但搜不到源码目录） |
| 配置时报 “do not carry the Nodestone NCP extensions” | 原版 libtorrent | 按第 1 节构建 fork，并让它成为 `NODESTONE_LIBTORRENT_INCLUDE_DIR` |
| 配置时报 “carry the Nodestone web-seed metadata ... but not settings_pack::ns_source_filter” | 旧的打过补丁的树（含被删掉的那份 patch 打出来的） | 同上；这棵树缺 12 行 `settings_pack` 改动，编译一定会失败 |
| `error: compiling with TORRENT_USE_RTC requires ...` | 缺少 `TORRENT_USE_OPENSSL` 等 | 这些定义由 CMake 目标设置；不要在没有它们的情况下手动编译源码 |
| 测试以 `-1073741515` 退出 | 找不到运行时 DLL | 将 `C:/msys64/ucrt64/bin` 添加到 `PATH` |
| 进程退出阶段偶发 `0xC0000005`，栈里是 `tls_atexit.c` / `run_dtor_list` 或 `boost::asio` 的线程入口 | 不是 `thread_local` 析构缺陷，也不是工具链问题：是 Boost.Asio 线程后端 ODR 不一致破坏堆之后的后果（详见「关于端到端套件曾经的随机退出」） | 换工具链没有用（`mingw64` 和 `ucrt64` 都复现）。用带 `BOOST_ASIO_HAS_PTHREADS=1` 修复的 libtorrent fork 重建，见 `docs/libtorrent-patch.md` |
| TLS、代理、HTTP 压缩相关的报错 | 这些机制不在本篇 | 见 [`design/http-stack.md`](design/http-stack.md) 的「故障排除」一节 |
| 做种加进来但 `progress` 一直是 0、状态停在 `downloading` | 路径没有规范化 | 见 [`seeding.md`](seeding.md) 的路径要求 |
| `SQLite::SQLite3` 目标缺失 | CMake ≥ 3.31 重命名了它 | CMake 已使用 `SQLite3::SQLite3` |
| 配置时 `Could NOT find ZLIB` | 没装 zlib 开发包 | 安装 `mingw-w64-ucrt-x86_64-zlib`（Windows）或 `libz-dev`（Debian/Ubuntu）；故意不在可选项里，见 [`design/http-stack.md`](design/http-stack.md) |
| 配置时报 `NODESTONE_SELF_CONTAINED found the zlib import library ...` | 只找到 `libz.dll.a`，没有静态 `libz.a` | 装带静态库的 zlib 包，或传 `-DZLIB_LIBRARY=<path to libz.a>` |
| 配置时报 `NODESTONE_SELF_CONTAINED: ... cannot be linked into a shared object` | ELF 上的 `libz.a` 不是 `-fPIC` 编的（Ubuntu 的就不是），链接器报 `relocation R_X86_64_PC32 ... recompile with -fPIC` | 用 `scripts/fetch-zlib.sh <dir>` 现编一份并传 `-DZLIB_LIBRARY=<dir>/libzns.a -DZLIB_INCLUDE_DIR=<dir>`；见 [`design/http-stack.md`](design/http-stack.md) |
| 自包含构建后 `nodestone.dll` 的导入表里仍有 `zlib1.dll` | 传了 `-DZLIB_LIBRARY`，但构建目录里留着更早一次配置写下的 `ZLIB_LIBRARY_RELEASE` 缓存项，`FindZLIB` 只在它为空时才看 `ZLIB_LIBRARY` | 重新配置即可：`CMakeLists.txt` 在给了 `-DZLIB_LIBRARY` 时会清掉那两个过期缓存项。要自查就看 `grep ^ZLIB_LIBRARY build/CMakeCache.txt` |

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
