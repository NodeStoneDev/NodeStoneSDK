# 构建 Nodestone 客户端 SDK

本文档涵盖从干净检出开始的完整构建过程：先构建（并打补丁）libtorrent，然后构建 SDK、其测试和绑定。

参考平台是 Windows 10 搭配 MSYS2/MinGW-w64，因为 SDK 正是在该平台上开发和测试的。CMake 是平台中立的，代码仅使用可移植的 C++17——只要应用了 libtorrent 补丁，Linux 构建以发行版的 libtorrent/OpenSSL/Boost/sqlite 包即可同样工作。

## 0. 先决条件

| 工具 | 用途 | 测试版本 |
| --- | --- | --- |
| CMake | 配置/构建 | 4.5.0-rc1（要求 `>= 3.20`） |
| Ninja | 生成器 | 任意 |
| MinGW-w64 GCC | 编译器 | 16.2.0（MSYS2 **`ucrt64`** 环境） |
| Boost 头文件 | 公共头文件要用 Boost.Asio，HTTP 走 Boost.Beast | 1.92.0 |
| OpenSSL | SHA-256、Ed25519、BLAKE2b | 3.6.2（`libcrypto`；`mingw64` 线为 4.1.0） |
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
#       mingw-w64-ucrt-x86_64-openssl mingw-w64-ucrt-x86_64-sqlite3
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
  `nodestone_dotnet` 目标生成。

## 3. 运行测试

```bash
ctest --test-dir /c/build/nodestone-sdk --output-on-failure
```

预期：45 个单元测试用例和 19 个端到端测试用例，全部通过。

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

测试可执行文件需要 `libtorrent-rasterbar.dll`、OpenSSL 和 SQLite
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
`include/nodestone/` 下的四个公共头文件，以及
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

`NodestoneSDKConfig.cmake` 会为 OpenSSL、Boost 和
SQLite3 重新运行 `find_dependency()`，并导出其构建所针对的 libtorrent 位置为
`NodestoneSDK_LIBTORRENT_ROOT` / `NodestoneSDK_LIBTORRENT_INCLUDE_DIR`。这些
是信息性的：已安装的目标已携带 libtorrent 头文件所需的所有编译
定义，且 SDK 的公共头文件不包含任何 libtorrent 头文件。

请记得随启动器一起分发 `nodestone.dll` **及其**依赖闭包（libtorrent、
OpenSSL、SQLite3、MinGW C/C++ 运行时），或将它们保留在
`PATH` 上；Windows 启动器不能依赖构建机器上的 MSYS2
安装存在。

## 6. TLS 根证书

SDK 有**两条独立的 TLS 链路**，两边都以操作系统自己的信任库为默认信任
来源，随包的 `ca-bundle.crt` 是可选的补充，不再是必需条件。

### A 段：`HttpClient`（清单、`.torrent`、raw_file、镜像探测）

`HttpClient` 的 `ssl::context` 按这个顺序装载信任锚，**每一步都是追加**，
任何一步失败都不影响已装载的部分：

1. OpenSSL 编译期默认路径（`set_default_verify_paths()`）。Unix 上这通常
   就够了；Windows 上一般找不到东西。
2. Windows **ROOT 证书库**：用 `CertOpenSystemStoreA(0, "ROOT")` 枚举，每张
   证书经 `d2i_X509()` 后 `X509_STORE_add_cert()` 加进
   `SSL_CTX_get_cert_store()` 返回的那一个 store。**不调用
   `SSL_CTX_set_cert_store()`**——它是替换语义，会把第 1 步刚装载的锚点整个
   丢掉（libtorrent fork 早年正是踩了这个坑）。受限账户下
   `CertOpenSystemStoreA()` 返回 NULL（`GetLastError() == 5`），此时该步
   静默跳过，不作致命错误。
3. 可选的 CA bundle：找得到就用 `load_verify_file()` 追加。搜索顺序见下。

本机实测（OpenSSL 3.6.2 / Windows 10）：仅第 2 步导入 **59** 张系统根证书，
`www.example.com` 与 `piston-meta.mojang.com` 的完整校验链均通过
（`X509_V_OK`）。把 `ucrt64` 和 `mingw64` 两个环境的 `ca-bundle.crt` 全部
移走、并清空三个 CA 环境变量后，`HttpClient::get()` 对
`https://piston-meta.mojang.com/...`、`https://www.example.com/`、
`https://api.github.com/` 仍返回 200——即**没有随包 bundle 也能工作**。
同时 `self-signed.badssl.com`、`expired.badssl.com`、`wrong.host.badssl.com`
仍然被拒绝（`certificate verify failed`），说明放宽的只是锚点来源，不是
校验本身。

CA bundle 的搜索顺序保持不变（仍然只是"如果存在就追加"）：

* 环境变量 `NODESTONE_CA_BUNDLE`、`CURL_CA_BUNDLE`、`SSL_CERT_FILE`
  （`CURL_CA_BUNDLE` 仍然认，因为对着 libcurl 版本写过的启动器已经设了它）；
* DLL/EXE 自身目录、其 `../runtime` 兄弟目录及其**上一级目录**（覆盖
  `bin/`、`lib/` 的发布布局和平铺布局），文件名依次为 `ca-bundle.crt`、
  `cacert.pem`、`certs/ca-bundle.crt`、`etc/ssl/certs/ca-bundle.crt`；
* 平台默认位置（Windows 上是 MSYS2 各环境的
  `etc/ssl/certs/ca-bundle.crt`，Unix 上是
  `/etc/ssl/certs/ca-certificates.crt`、`/etc/pki/tls/certs/ca-bundle.crt`
  等发行版路径）。

`ErrorCode::CaBundleMissing`（C ABI 的 `NS_ERROR_CA_BUNDLE_MISSING`，值 **42**）
的枚举值保留不动（C ABI / Java / .NET / Rust 都绑了这个数字），但
`Client::create()` 不再因为它拒绝创建客户端：系统信任库是无条件装载的，
缺一个 bundle 并不能推导出握手会失败。`diagnostics()` 的 `ca bundle:` 行
在找不到时显示 `none (using the system trust store)`。

### B 段：libtorrent 的 HTTPS Web 种子

这条链路走 fork 自己 `lt::session` 的 `m_ssl_ctx`，与 `HttpClient` 完全
无关。**已知缺口（不在本次改动范围内）**：`cmake/patches/libtorrent-nodestone-webseed.patch`
里已经有"追加而不是替换 store"的修复（`SSL_CTX_get_cert_store` + 仅在没有
store 时新建 + `if (own_store && store) SSL_CTX_set_cert_store(...)`），但
fork NS 分支 `cfdf9e5b6` 的 `src/session_impl.cpp` 仍是未修版
（`X509_STORE_new()` + 无条件 `SSL_CTX_set_cert_store`）。因此在
**ROOT 库可读的常规 Windows 机器**上，B 段能用 59 张系统根证书正常握手；
在受限账户（`CertOpenSystemStoreA` 返回 NULL）下，默认路径装载的锚点会被
空 store 替换掉，B 段退化为无法验证。彻底解决需要把 patch 里的修复同步
到 fork NS 分支。

`Client::create()` 仍会把找到的 bundle 路径发布到 `NODESTONE_CA_BUNDLE`
（fork 的补丁读这个变量），所以有 bundle 时两段都会用它。**发行包里带上
`ca-bundle.crt` 仍然推荐**（185 KB，`/c/msys64/ucrt64/etc/ssl/certs/ca-bundle.crt`），
它是 B 段在受限账户下唯一的兜底。

## 故障排除

| 症状 | 原因 | 修复 |
| --- | --- | --- |
| 配置时 `OpenSSL NOTFOUND` | MSYS 风格路径 | 使用 `-DOPENSSL_ROOT_DIR=C:/msys64/ucrt64` |
| `libtorrent library not found` | 构建树需要显式路径 | 传入 `-DNODESTONE_LIBTORRENT_LIBRARY=...libtorrent-rasterbar.dll.a` |
| `libtorrent headers not found` | 构建树将头文件保留在源码目录 | 传入 `-DNODESTONE_LIBTORRENT_INCLUDE_DIR=<src>/include` |
| “does not carry the Nodestone patch” 警告 | 未打补丁的 libtorrent | 应用补丁并重新构建（第 1 节） |
| `error: compiling with TORRENT_USE_RTC requires ...` | 缺少 `TORRENT_USE_OPENSSL` 等 | 这些定义由 CMake 目标设置；不要在没有它们的情况下手动编译源码 |
| 测试以 `-1073741515` 退出 | 找不到运行时 DLL | 将 `C:/msys64/ucrt64/bin` 添加到 `PATH` |
| 创建客户端即抛 `CaBundleMissing`（42） | 旧版本（≤ v0.1.4）在缺 bundle 时拒绝启动 | 已不再抛出：TLS 默认用系统信任库，见第 6 节；升级 SDK 即可 |
| 进程退出阶段偶发 `0xC0000005`，栈里是 `tls_atexit.c` / `run_dtor_list` | `mingw64`（msvcrt）工具链的 `thread_local` 析构缺陷 | 改用 `ucrt64` 工具链重建（见第 0 节） |
| `cannot load the CA certificate bundle <路径>`，或 HTTPS Web 种子 `certificate verify failed` | 显式指定的 bundle 文件读不了/格式坏掉 | 修正 `NODESTONE_CA_BUNDLE` 指向的文件，或删掉该变量改走系统信任库（见第 6 节） |
| `SQLite::SQLite3` 目标缺失 | CMake ≥ 3.31 重命名了它 | CMake 已使用 `SQLite3::SQLite3` |