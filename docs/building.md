# 构建 Nodestone 客户端 SDK

本文档涵盖从干净检出开始的完整构建过程：先构建（并打补丁）libtorrent，然后构建 SDK、其测试和绑定。

参考平台是 Windows 10 搭配 MSYS2/MinGW-w64，因为 SDK 正是在该平台上开发和测试的。CMake 是平台中立的，代码仅使用可移植的 C++17——只要应用了 libtorrent 补丁，Linux 构建以发行版的 libtorrent/OpenSSL/curl/sqlite 包即可同样工作。

## 0. 先决条件

| 工具 | 用途 | 测试版本 |
| --- | --- | --- |
| CMake | 配置/构建 | 4.5.0-rc1（要求 `>= 3.20`） |
| Ninja | 生成器 | 任意 |
| MinGW-w64 GCC | 编译器 | 16.2.0（MSYS2 **`ucrt64`** 环境） |
| Boost 头文件 | libtorrent 公共头文件所需 | 1.92.0 |
| OpenSSL | SHA-256、Ed25519、BLAKE2b | 3.6.2（`libcrypto`；`mingw64` 线为 4.1.0） |
| libcurl | HTTP | 8.22.0（MSYS2 `mingw-w64-ucrt-x86_64-curl`） |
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
#       mingw-w64-ucrt-x86_64-openssl mingw-w64-ucrt-x86_64-curl mingw-w64-ucrt-x86_64-sqlite3
```

Boost 头文件需要单独取（`ucrt64` 的完整 boost 包会与已安装的 `gcc-libs`
冲突，所以只解包头文件与 CMake 配置）：

```bash
/c/msys64/usr/bin/pacman.exe -Sw --noconfirm --cachedir /c/build/pkgs mingw-w64-ucrt-x86_64-boost
mkdir -p /c/build/ucrt-extra && cd /c/build/ucrt-extra \
  && tar --zstd -xf /c/build/pkgs/mingw-w64-ucrt-x86_64-boost-1.92.0-4-any.pkg.tar.zst
# 之后把 C:/build/ucrt-extra/ucrt64 加进 CMAKE_PREFIX_PATH
```

## 1. 使用 Nodestone 补丁构建 libtorrent

SDK 链接 libtorrent-rasterbar 2.1.3.0，并应用了一个小型补丁
（`cmake/patches/libtorrent-nodestone-webseed.patch`）。补丁存在的原因见
[`libtorrent-patch.md`](libtorrent-patch.md)；本节介绍具体操作。

```bash
# 在 libtorrent 2.1.x 源码树中
git submodule update --init deps/try_signal deps/asio-gnutls
git apply /path/to/NodestoneSDK/cmake/patches/libtorrent-nodestone-webseed.patch

cmake -S . -B /c/build/lt-ucrt -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_COMPILER=C:/msys64/ucrt64/bin/g++.exe \
    -Dwebtorrent=OFF \
    -Dbuild_tests=OFF -Dbuild_examples=OFF -Dbuild_tools=OFF -Dpython-bindings=OFF \
    -DCMAKE_PREFIX_PATH="C:/msys64/ucrt64;C:/build/ucrt-extra/ucrt64" \
    -DOPENSSL_ROOT_DIR="C:/msys64/ucrt64"
cmake --build /c/build/lt-ucrt
```

注意：

* `-Dwebtorrent=OFF` 是必需的：WebTorrent 会拉入 `deps/libdatachannel`，
  一个 SDK 不需要的子模块。
* `OPENSSL_ROOT_DIR` 必须是 **Windows 风格**路径（`C:/msys64/mingw64`）。
  MSYS 风格的 `/c/...` 路径无法被识别，OpenSSL 会显示为
  `NOTFOUND`。
* 只有 `deps/try_signal` 和 `deps/asio-gnutls` 需要初始化。
* 结果是在构建树顶层生成 `libtorrent-rasterbar.dll` 和
  `libtorrent-rasterbar.dll.a`。

你可以通过检查构建出的头文件中是否包含 `ns_schemes` 来确认补丁存在：

```bash
grep -c ns_schemes /path/to/libtorrent-ns/include/libtorrent/torrent_info.hpp   # > 0
```

## 2. 配置并构建 SDK

需要告诉 CMake libtorrent 的位置，因为 libtorrent **构建树**将头文件保留在
源码目录中，而库位于构建目录的顶层。需要同时指向两者：

```bash
cd /path/to/NodestoneSDK
export PATH=/c/msys64/ucrt64/bin:$PATH

cmake -S . -B /c/build/nodestone-sdk -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_COMPILER=C:/msys64/ucrt64/bin/g++.exe \
    -DNODESTONE_LIBTORRENT_ROOT=C:/build/lt-ucrt \
    -DNODESTONE_LIBTORRENT_LIBRARY=C:/build/lt-ucrt/libtorrent-rasterbar.dll.a \
    -DNODESTONE_LIBTORRENT_INCLUDE_DIR=D:/path/to/libtorrent-ns/include \
    -DCMAKE_PREFIX_PATH="C:/msys64/ucrt64;C:/build/ucrt-extra/ucrt64" \
    -DOPENSSL_ROOT_DIR=C:/msys64/ucrt64

cmake --build /c/build/nodestone-sdk
```

使用 libtorrent 构建树时，必须显式传入
`-DNODESTONE_LIBTORRENT_LIBRARY`：`find_library(NAMES torrent-rasterbar)` 仅在
你指定名称时才匹配 `libtorrent-rasterbar.dll.a`。如果你将 libtorrent 安装到
普通前缀，则仅 `-DNODESTONE_LIBTORRENT_ROOT=<prefix>` 就足够了。

成功的配置会打印：

```
-- libtorrent headers : .../libtorrent-ns/include
-- libtorrent library : C:/build/lt-ucrt/libtorrent-rasterbar.dll.a
-- libtorrent         : Nodestone patch detected (ns-schemes/ns-mirrors supported)
```

如果它反而警告 *“does not carry the Nodestone patch”*，SDK 仍会构建，
但不会使用 HTTP Web 种子。检测是通过针对头文件编译一个探测程序完成的，
因此这通常意味着 `NODESTONE_LIBTORRENT_INCLUDE_DIR` 指向了未打补丁的树。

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

预期：37 个单元测试用例和 17 个端到端测试用例，全部通过。

### 关于端到端套件的已知不稳定

`nodestone.e2e` 在**同一进程里连续创建/销毁 17 个 libtorrent 会话**，在
Windows 上约有 3/40 的概率整个进程提前退出（`0xC0000005`，崩溃点落在
`boost::asio` 的线程入口）。已确认这与具体用例无关：

* 每个用例单独跑（`--filter=<case>`，一个进程一个 Client）30 次，0 崩溃；
* 用 `Client::create()` + `shutdown()` 做 17 轮会话摆动、不带任何下载，15 次 0 崩溃；
* 真实的启动器式负载（3 个 URL、跨 2 个种子、含 raw_file，进程只建一次
  Client）连跑 10 次，0 失败。

崩溃栈显示 libtorrent 的 I/O 线程在会话析构后仍在运行析构回调，属于
libtorrent/Asio 在 Windows 上的线程收尾问题，不是 SDK 逻辑缺陷。启动器
进程通常长驻、会话数远少于此，因此不影响实际使用；如果你在 CI 里想要
完全确定的结果，请给 e2e 用例逐个起进程（`--filter`）或重试整轮。

### 在 Windows 上运行测试

测试可执行文件需要 `libtorrent-rasterbar.dll`、OpenSSL、curl 和 SQLite
位于其旁边。构建会自动将打好补丁的 libtorrent DLL 复制过去。如果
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

`NodestoneSDKConfig.cmake` 会为 OpenSSL、curl 和
SQLite3 重新运行 `find_dependency()`，并导出其构建所针对的 libtorrent 位置为
`NodestoneSDK_LIBTORRENT_ROOT` / `NodestoneSDK_LIBTORRENT_INCLUDE_DIR`。这些
是信息性的：已安装的目标已携带 libtorrent 头文件所需的所有编译
定义，且 SDK 的公共头文件不包含任何 libtorrent 头文件。

请记得随启动器一起分发 `nodestone.dll` **及其**依赖闭包（libtorrent、
OpenSSL、curl、SQLite3、MinGW C/C++ 运行时），或将它们保留在
`PATH` 上；Windows 启动器不能依赖构建机器上的 MSYS2
安装存在。

## 6. Windows 上的 TLS 根证书

B 段下载走两条独立的 TLS 实现，两边都拿不到系统根证书，所以 SDK 显式
定位一个 CA bundle：

* **libcurl**（清单、`.torrent`、raw_file）：`HttpClient` 依次查找环境变量
  `NODESTONE_CA_BUNDLE`、`CURL_CA_BUNDLE`、`SSL_CERT_FILE`；再找 DLL/EXE
  自身目录、其 `../runtime` 兄弟目录及其**上一级目录**（覆盖 `bin/`、
  `lib/` 的发布布局和平铺布局），文件名依次为 `ca-bundle.crt`、
  `cacert.pem`、`certs/ca-bundle.crt`、`etc/ssl/certs/ca-bundle.crt`；
  最后回落到平台默认位置（Windows 上是 MSYS2 各环境的
  `etc/ssl/certs/ca-bundle.crt`，Unix 上是
  `/etc/ssl/certs/ca-certificates.crt`、`/etc/pki/tls/certs/ca-bundle.crt`
  等发行版路径）。
* **libtorrent**（HTTPS Web 种子）：补丁在 `session_impl` 里读同样三个
  环境变量并 `load_verify_file()`。

`Client::create()` 会把找到的路径发布到 `NODESTONE_CA_BUNDLE`，因此只要
SDK 能找到 bundle，两段就都用它。**发行时请把 `ca-bundle.crt` 放在
`nodestone.dll` 旁边**（本次验证用的是
`/c/msys64/ucrt64/etc/ssl/certs/ca-bundle.crt`，185 KB）。

找不到 bundle 时的行为是明确的，不会伪装成网络故障：如果配置的源里有
任何 `https://` URL，`Client::create()` 直接抛
`ErrorCode::CaBundleMissing`（C ABI 的 `NS_ERROR_CA_BUNDLE_MISSING`，值 42），
消息里写明三条出路；纯 `http://` 的部署不需要 bundle，照常工作。没有这一
检查的话，每个 https 源都会在握手上失败，被 `fetch_manifest()` 记成
`SourceUnreachable`，最后报"所有源都不可达"——把打包错误读成网络故障。
`diagnostics()` 里有一行 `ca bundle:`，报告实际用到的路径，或说明缺失是
必需的（有 https 源）还是无所谓的（全 http）。

`CURLSSLOPT_NATIVE_CA`（直接用 Windows 证书库）在 MSYS2 的 curl 8.22/8.23
上实测无效（返回 `CURLE_SSL_CACERT_BADFILE` 或 `CURLE_SSL_PEER_CERTIFICATE`），
所以没有走那条路。

## 故障排除

| 症状 | 原因 | 修复 |
| --- | --- | --- |
| 配置时 `OpenSSL NOTFOUND` | MSYS 风格路径 | 使用 `-DOPENSSL_ROOT_DIR=C:/msys64/ucrt64` |
| `libtorrent library not found` | 构建树需要显式路径 | 传入 `-DNODESTONE_LIBTORRENT_LIBRARY=...libtorrent-rasterbar.dll.a` |
| `libtorrent headers not found` | 构建树将头文件保留在源码目录 | 传入 `-DNODESTONE_LIBTORRENT_INCLUDE_DIR=<src>/include` |
| “does not carry the Nodestone patch” 警告 | 未打补丁的 libtorrent | 应用补丁并重新构建（第 1 节） |
| `error: compiling with TORRENT_USE_RTC requires ...` | 缺少 `TORRENT_USE_OPENSSL` 等 | 这些定义由 CMake 目标设置；不要在没有它们的情况下手动编译源码 |
| 测试以 `-1073741515` 退出 | 找不到运行时 DLL | 将 `C:/msys64/ucrt64/bin` 添加到 `PATH` |
| 测试以 `-1073741515` 退出，`PATH` 正确，且 `objdump -p` 显示缺少 `libz-1.dll` | 旧 `mingw64` 线上的 `zlib` 包仅提供 `zlib1.dll`，但 curl/ssh2 导入 `libz-1.dll`（`ucrt64` 线无此问题） | `pacman -S mingw-w64-x86_64-zlib`，或将 `zlib1.dll` 复制为 `libz-1.dll` |
| 进程退出阶段偶发 `0xC0000005`，栈里是 `tls_atexit.c` / `run_dtor_list` | `mingw64`（msvcrt）工具链的 `thread_local` 析构缺陷 | 改用 `ucrt64` 工具链重建（见第 0 节） |
| `error adding trust anchors from file: <盘符>:/.../ca-bundle.crt`，或 HTTPS Web 种子 `certificate verify failed` | 找不到 CA bundle | 见第 6 节；把 `ca-bundle.crt` 放到 `nodestone.dll` 旁或设置 `NODESTONE_CA_BUNDLE` |
| 创建客户端即抛 `CaBundleMissing`（42） | 源里有 `https://` 但没找到 CA bundle | 同上一行；`diagnostics()` 的 `ca bundle:` 行会说明当前路径 |
| `SQLite::SQLite3` 目标缺失 | CMake ≥ 3.31 重命名了它 | CMake 已使用 `SQLite3::SQLite3` |