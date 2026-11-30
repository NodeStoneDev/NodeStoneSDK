# 构建 Nodestone 客户端 SDK

本文档涵盖从干净检出开始的完整构建过程：先从 fork 构建 libtorrent，然后构建
SDK、其测试和绑定。

参考平台是 Windows 10 搭配 MSYS2/MinGW-w64，因为 SDK 正是在该平台上开发和测试的。CMake 是平台中立的，代码仅使用可移植的 C++17——只要 libtorrent 来自 Nodestone 的 fork（第 1 节），Linux 构建以发行版的 libtorrent/OpenSSL/curl/sqlite 包即可同样工作。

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

## 1. 构建 libtorrent（fork 的 NS 分支）

SDK 链接 libtorrent-rasterbar 2.1.3.0，并且需要 **Nodestone 分支**：上游对
NCP 种子的三个假设是错的（种子名称前缀、镜像列表在 info 里、每个 Web 种子只能
一个 URL）。这些扩展只存在于 fork
`https://github.com/NodeStoneDev/libtorrent-ns` 的 `NS` 分支——**构建输入只有
它一个**，没有可选的补丁文件。原因与逐文件说明见
[`libtorrent-patch.md`](libtorrent-patch.md)。

CI 和发布流程同样只 clone 这个 fork（`.github/workflows/ci.yml`、
`native-release.yml` 都是 `git clone --branch NS`），没有任何一处 `git apply`
补丁文件，所以本地按下面做就与官方产物同源。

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

```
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

预期：44 个单元测试用例和 19 个端到端测试用例，全部通过。（下面的稳定性
观察是在端到端套件还只有 17 个用例时做的，用例数量变了，但结论没变。）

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

一个常见的误传是"Windows 上必须随包 `ca-bundle.crt`，否则 TLS 一定失败"。
**在本机实测下来这个说法不成立**：系统信任库默认是可用的，随包 bundle 只是
一个可选的覆盖手段。但两条 TLS 腿的情况不同，而且当前代码仍然把 bundle
当成硬要求——这两件事必须分开讲，下面逐条说清。

### 6.1 系统信任库实测可用

| 项 | 实测值（Windows 10 / MSYS2 `ucrt64`，OpenSSL 3.6.2，curl 8.22.0） |
| --- | --- |
| OpenSSL 编译期默认 CA 文件 | `C:/msys64/ucrt64/etc/ssl\cert.pem` |
| OpenSSL 编译期默认 CA 目录 | `C:/msys64/ucrt64/etc/ssl\certs` |
| `set_default_verify_paths()` 之后的信任锚 | **121** |
| curl 报告的 `CURLINFO_CAINFO` | `/ucrt64/etc/ssl/certs/ca-bundle.crt`（**相对当前盘符**） |
| 不设 `CURLOPT_CAINFO`，直接请求 `https://example.com/` | `rc=0`（成功） |
| 显式把上面那个相对路径设给 `CURLOPT_CAINFO` | `rc=77` `Problem with the SSL CA cert` |
| 显式设一个不存在的文件 | `rc=77` 同上 |

关键点是中间两行：curl 烧进去的默认值是**相对当前盘符**的，看起来像是个
坏值；但只要**不显式设置** `CURLOPT_CAINFO`，curl 就把校验交给 OpenSSL 自己
的默认路径，而那是绝对路径、指向真实的 MSYS2 安装，于是验证成功。一旦把这个
相对值显式塞回去（或者塞一个读不到的文件），立刻 `rc=77`。

`src/http.cpp` 的 `locate_ca_bundle()` 因此刻意遵守一条规则：**只有真的找到
一个可读的 bundle 文件，才设置 `CURLOPT_CAINFO`**。这条规则是它没踩坑的原因，
不是因为它"总能找到 bundle"。

### 6.2 libtorrent 那条腿仍会掉锚点

HTTPS Web 种子走的是 libtorrent 自己的 `SSL_CTX`，问题在别处：fork 沿用上游
的写法，在导入 Windows `ROOT` 证书库之后**无条件** `SSL_CTX_set_cert_store()`
替换掉上下文原有的 store，于是 `set_default_verify_paths()` 刚装进去的 121 个
锚点被丢弃，只剩 ROOT 导入那一份（本机 56 个）：

| store 配置 | 信任锚 | 对 `example.com` / `github.com` / `www.cloudflare.com` 的握手 |
| --- | --- | --- |
| 当前 fork（替换 store） | 56 | 全部 `verify=0`（OK）——正常账户下**看不出来** |
| `CertOpenSystemStoreA()` 返回 NULL（受限账户） | 0 | 全部失败，`unable to get local issuer certificate` |
| 应用 `cmake/fork-pending/libtorrent-cert-store.patch` | 156 | 全部 `verify=0`（OK） |

所以正常账户上这块是**静默**的：能连，但只有 56 个锚点；受限账户上则是
0 个锚点、每个 https 种子都握手失败。完整分析见
`docs/libtorrent-patch.md` 的「已知限制 / 3」。

### 6.3 当前代码仍然要求 bundle

上面两条说的是"底层其实能用系统信任"，但**`Client::create()` 现在的行为没
跟着放宽**：只要配置的源里有任何 `https://` URL，而 SDK 又没找到可读的
bundle，它就直接抛 `ErrorCode::CaBundleMissing`（C ABI 的
`NS_ERROR_CA_BUNDLE_MISSING`，值 42），消息里写明三条出路。

这个检查是**有意为之**，不是遗留物：没有它，每个 https 源都会在握手上失败，
被 `fetch_manifest()` 记成 `SourceUnreachable`，最后报"所有源都不可达"——
把打包错误读成网络故障，是这类 bug 报告里最难定位的一种。纯 `http://` 的部署
不需要 bundle，照常工作。

`diagnostics()` 里有一行 `ca bundle:`，报告实际用到的路径，或说明缺失是
必需的（有 https 源）还是无所谓的（全 http）。

### 6.4 实践建议

* **仍然建议发行时把 `ca-bundle.crt` 放在 `nodestone.dll` 旁边。** 不是因为
  系统信任不可用，而是因为放在旁边的 bundle 同时覆盖了两种边缘情况：受限
  账户（libtorrent 那条腿归零）和没有系统证书库的容器/精简镜像。
  本次验证用的是 `/c/msys64/ucrt64/etc/ssl/certs/ca-bundle.crt`（185 KB）。
* bundle 的查找顺序（`src/http.cpp` 的 `locate_ca_bundle()`）：环境变量
  `NODESTONE_CA_BUNDLE` → `CURL_CA_BUNDLE` → `SSL_CERT_FILE`；然后是 DLL/EXE
  自身目录、其 `../runtime` 兄弟目录及其**上一级目录**（覆盖 `bin/`、`lib/`
  的发布布局和平铺布局），文件名依次为 `ca-bundle.crt`、`cacert.pem`、
  `certs/ca-bundle.crt`、`etc/ssl/certs/ca-bundle.crt`；最后回落到平台默认
  位置（Windows 上是 MSYS2 各环境的 `etc/ssl/certs/ca-bundle.crt`，Unix 上是
  `/etc/ssl/certs/ca-certificates.crt`、`/etc/pki/tls/certs/ca-bundle.crt`
  等发行版路径）。
* `Client::create()` 会把找到的路径发布到 `NODESTONE_CA_BUNDLE`，fork 在
  `session_impl` 里读同样三个环境变量并 `load_verify_file()`，所以只要 SDK
  能找到一个 bundle，两条腿都用它。

> **关于 `CURLSSLOPT_NATIVE_CA`：** 本机实测（curl 8.22.0 + OpenSSL 3.6.2）
> 打开该选项后请求成功，与早先"在 MSYS2 的 curl 8.22/8.23 上无效"的记录不一致。
> 两个结论都是在各自那台机器/那套构建上测的，且该选项一旦在不同 curl 版本上
> 行为不同就会让 TLS 变成"看运气"。代码因此没有走这条路，继续用显式 bundle，
> 这里只记录分歧，不宣称哪一边绝对正确。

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
| 测试以 `-1073741515` 退出，`PATH` 正确，且 `objdump -p` 显示缺少 `libz-1.dll` | 旧 `mingw64` 线上的 `zlib` 包仅提供 `zlib1.dll`，但 curl/ssh2 导入 `libz-1.dll`（`ucrt64` 线无此问题） | `pacman -S mingw-w64-x86_64-zlib`，或将 `zlib1.dll` 复制为 `libz-1.dll` |
| 进程退出阶段偶发 `0xC0000005`，栈里是 `tls_atexit.c` / `run_dtor_list` | `mingw64`（msvcrt）工具链的 `thread_local` 析构缺陷 | 改用 `ucrt64` 工具链重建（见第 0 节） |
| HTTPS Web 种子 `certificate verify failed` / `unable to get local issuer certificate`，但普通 https 请求正常 | libtorrent 那条腿的信任锚被替换掉了（受限账户下归零） | 把 `ca-bundle.crt` 放到 `nodestone.dll` 旁，或设置 `NODESTONE_CA_BUNDLE`；根因见 `docs/libtorrent-patch.md`「已知限制 / 3」 |
| `error adding trust anchors from file: <盘符>:/.../ca-bundle.crt` | 显式设置的 CA 路径不可读 | 见第 6 节；路径应指向真实存在的 bundle 文件 |
| 创建客户端即抛 `CaBundleMissing`（42） | 源里有 `https://` 但没找到 CA bundle | 同上一行；`diagnostics()` 的 `ca bundle:` 行会说明当前路径 |
| `SQLite::SQLite3` 目标缺失 | CMake ≥ 3.31 重命名了它 | CMake 已使用 `SQLite3::SQLite3` |