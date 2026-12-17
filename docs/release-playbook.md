# 版本迭代操作手册

本文是「改一次代码 → 出一个新版本」的完整操作清单，覆盖三个仓库的依赖方向、每一步的验证点、版本号写在哪里，以及发布后该核对什么。

## 0. 三个仓库的分工

```text
NodeStoneDev/libtorrent-ns            NodeStoneDev/NodeStoneSDK             NodeStoneDev/NodeStoneClient
  分支 NS（唯一长期分支）                main                                 main
  BitTorrent v2 + NCP 补丁       →    C/C++ SDK + Java/.NET 绑定       →    Rust 客户端（CLI/daemon）
  无 release 资产                      打 native-v* tag 发原生包              打 v* tag 发客户端包
  只被 SDK 从源码编译消费              原生包被客户端下载                      下载原生包，不编 C++
```

依赖是**单向**的，且第一段是「从源码」、第二段是「从预编译包」：

- SDK 的 `ci.yml` 与 `native-release.yml` 都是现场从源码编译 libtorrent-ns，但**构建输入不是 NS 分支的 tip，而是 `cmake/libtorrent-ns.lock` 里 pin 的完整 commit**。`scripts/fetch-libtorrent.sh` 按 SHA 取那一棵树，校验两次 HEAD、校验 `deps/try_signal` 的 gitlink、再按序 apply `cmake/fork-pending/*.patch`。fork 那边合入新提交后，SDK 要**主动**改锁文件才会吃到——这是刻意的，否则同一个 `native-v*` tag 隔一天重打就可能是另一个二进制。
- 客户端不编译 C++，只下载 SDK 的 `native-v*` 预编译包，用 `.github/native-tag` 这个单行文件锁定版本。

因此一次迭代固定是「自下而上」：fork → SDK → 客户端，每一层都要等上层的产出存在了才能动。

## 1. 每一步在哪验证

| 仓库 | 触发事件 | 工作流 | 验证内容 | 产出 |
| --- | --- | --- | --- | --- |
| libtorrent-ns | push 到 `NS` | `.github/workflows/nodestone.yml` | Linux + Windows(UCRT64) 各一次 `asserts=ON` + `build_tests=ON` 构建；跑 `test_nodestone`（NCP 扩展的回归测试）与 `test_torrent_info`、`test_create_torrent` | 无 |
| NodeStoneSDK | push/PR 到 `main` | `.github/workflows/ci.yml` | 从源码编 libtorrent NS + SDK，`ctest`（单元 + e2e，不重试：崩溃即失败） | 无 |
| NodeStoneSDK | push tag `native-v*`（或任意分支 `workflow_dispatch`） | `.github/workflows/native-release.yml` | 四组 job（7 个 matrix 任务）并发：`bundle`（`windows-latest` 的 x64 与 `windows-11-arm` 的 arm64 矩阵）、`bundle-linux`（`ubuntu-22.04` 的 x64 与 arm64 矩阵）、`bundle-macos-slice`（`macos-15-intel` 的 x86_64 与 `macos-15` 的 arm64 矩阵）、`bundle-macos`（合并 universal2）；每个 job 各自编 libtorrent + SDK 并组包。tag 上发布 release 资产，分支上只上传 workflow artifact | release `native-v*` 下的五平台原生包 + `.sha256`；分支 dispatch 下的同名 workflow artifact |
| NodeStoneSDK | 手动 `workflow_dispatch` | `.github/workflows/platform-tests.yml` | 只覆盖非常规 CI 的四个平台：`macos-15`（macOS arm64）、`macos-15-intel`（macOS x86_64）、`ubuntu-22.04-arm`（Linux arm64 原生）、`windows-11-arm`（Windows arm64 MSYS2 CLANGARM64）。按发版形状（自包含、裁减 libtorrent、LTO）从源码构建并跑 `ctest`；`platforms` 输入可挑选单个平台，默认 `all`。**没有 push/PR 自动触发** | 无（测试工作流） |
| NodeStoneClient | push/PR 到 `main` | `.github/workflows/ci.yml` | 下载原生包并校验 sha256，跑 `fmt` / `clippy -D warnings` / `build` / `test` / 真源冒烟；Linux 额外校验 `$ORIGIN` 的 `DT_RPATH` 并按发布布局补 SONAME 后做运行时冒烟 | 无 |
| NodeStoneClient | push tag `v*` | `.github/workflows/release.yml` | 同上取包与校验，编 release 二进制并组包 | release `v*` 下的四平台客户端包 + `.sha256` |

fork 里的上游继承工作流（`linux.yml` / `windows.yml` / `macos.yml` / `abi-check.yml` 等 15 个）触发条件都限定在 `RC_2_1` / `master`，在只有 `NS` 分支的 fork 上**永远不会触发**，不要指望它们。`nodestone.yml` 是唯一真正跑的。

## 2. 操作步骤

### 2.1 改 libtorrent fork

```bash
cd <checkout>/libtorrent-ns           # remote: NodeStoneDev/libtorrent-ns
# 在 NS 分支上直接提交，不要另开分支：锁文件指向的提交必须长期可解析
# （不要求是 tip——但提交一旦被 force-push 掉，所有引用它的 tag 就再也复现不了）
git commit -S -m "feat(ns): ..."
git push origin NS
```

push 之后 `Nodestone` 工作流会自动起一次双平台构建 + 测试。要加自己的回归断言，直接改 `test/test_nodestone.cpp`：`test/CMakeLists.txt` 用 `file(GLOB test_*.cpp)` 收目标，新增文件不需要改 CMake。

> 该工作流用 `-Ddeprecated-functions=OFF` 配置，即 `TORRENT_ABI_VERSION=100`，
> 而 SDK 固定用 ABI 2。所以「CI 全绿」只意味着「在 ABI 100 下全绿」，别把它
> 当成 SDK 语境下的保证。（`405eed1a8` 之后 `test_nodestone.cpp` 已按
> `TORRENT_ABI_VERSION` 分支，ABI 2 下也能编译并通过；但上游工作流仍然只跑
> ABI 100，两个语境依旧不等价。）细节与复现见
> [`libtorrent-patch.md`](libtorrent-patch.md) 的「已知限制 / 2」。

本地最小复现（Windows / MSYS2）：

```bash
"/c/Program Files/CMake/bin/cmake.exe" -S . -B /c/build/lt-ns-assert -G Ninja \
  -DCMAKE_MAKE_PROGRAM=C:/msys64/ucrt64/bin/ninja.exe \
  -DCMAKE_C_COMPILER=C:/msys64/mingw64/bin/gcc.exe \
  -DCMAKE_CXX_COMPILER=C:/msys64/mingw64/bin/g++.exe \
  -DCMAKE_PREFIX_PATH=C:/msys64/mingw64 -DOPENSSL_ROOT_DIR=C:/msys64/mingw64 \
  -DCMAKE_BUILD_TYPE=RelWithDebInfo -Dasserts=ON \
  -Dbuild_tests=ON -Dbuild_examples=OFF -Dbuild_tools=OFF \
  -Dwebtorrent=OFF -Dpython-bindings=OFF -Ddeprecated-functions=OFF
cmake --build /c/build/lt-ns-assert --target test_nodestone -j8
# 测试 exe 在 build/test/，libtorrent-rasterbar.dll 在 build/ 根，必须把根加进 PATH
PATH="/c/build/lt-ns-assert:/c/msys64/mingw64/bin:$PATH" /c/build/lt-ns-assert/test/test_nodestone.exe
```

三个坑：`ninja` 只在 `ucrt64/bin`（要显式给 `CMAKE_MAKE_PROGRAM`）；不指定 `CMAKE_PREFIX_PATH`/`OPENSSL_ROOT_DIR` 会找不到 OpenSSL；不加 PATH 直接跑 exe 会以 `-1073741515`（STATUS_DLL_NOT_FOUND）退出。

fork 是 libtorrent 的唯一真相，SDK 仓库里**没有** fork 源码的第二份副本（那份 `cmake/patches/libtorrent-nodestone-webseed.patch` 已经删掉了，正是因为它永远同步不完）。`cmake/fork-pending/` 是另一回事：它装**尚未合入 fork 的修复**，由 `fetch-libtorrent.sh` 统一 apply，失败即 die，文件名与 sha256 记进 `native.json` 的 `fork_pending_patches`。**这个目录现在是空的**（`libtorrent-have-files.patch` 于 2026-12-04 随 fork 的 `f61b2fbf0` 合入而删除），空目录在产物里表现为 `"fork_pending_patches": []` 与 `fork_pending_patches_count=0`，那是「没有补丁」这一事实的可见形态，不是缺字段。改完 fork 要做三件事：① 把 `cmake/libtorrent-ns.lock` 的提交号更新成刚 push 的那个 ② 对照 `docs/libtorrent-patch.md` 的变基触点清单确认那 12 个源码文件没有漂移 ③ 如果 push 的内容正好包含某条 fork-pending 修复，把对应补丁从 `cmake/fork-pending/` 删掉（每条都有退出条件，写在 `cmake/fork-pending/README.md`），否则它会因为「已在树里」而 apply 失败——那正是脚本用 die 而不是跳过想让你看到的。

### 2.2 SDK 层

平时：push 到 `main`，`ci.yml` 会从源码重编整条链并跑 `ctest`。这一步是原生层唯一的自动化回归网。注意 `ci.yml` 用的是**默认配置**（动态库、8 个 DLL），不是发版配置；发版配置的形状由 `native-release.yml` 决定，两者用同一份 `CMakeLists.txt` 和同一套 `NODESTONE_LIBTORRENT_DEFINITIONS`，差异只有 `-DNODESTONE_SELF_CONTAINED=ON -DNODESTONE_TRIM_LIBTORRENT=ON` 与静态 SQLite。

要发新原生包时：

```bash
cd <checkout>/NodeStoneSDK
# 1) 确认 main 上的 ci.yml 已经绿了
# 2) 把 CMakeLists.txt 里的 project(NodestoneSDK VERSION ...) 改成本次要发的版本号
#    这是 SDK 版本唯一的写入点，tag 名只是它的镜像，两者必须一致
# 3) 打带注释的签名 tag，版本号自增
git tag -s native-v0.4.0 -m "native bundle v0.4.0: <一句话说明>"
git push origin native-v0.4.0
```

> 第 2 步不能忘。tag 只决定文件名和 `native.json` 里的 `sdk_version`，
> 编译进 `.dll` / `.so` 的 `NODESTONE_SDK_VERSION_STRING` 完全来自
> `project(... VERSION ...)`。漏改这一步，包会自称旧版本——这正是 0.1.0
> 那次事故的成因。

tag 触发 `native-release.yml`：四组 job（7 个 matrix 任务）并发编译打包，发布步骤只在
`refs/tags/native-v*` 上执行：先 `gh release view || gh release create --title
"Nodestone native bundle $GITHUB_REF_NAME" --notes "$RELEASE_NOTES" || true`
确保 release 存在（兄弟 job 先创建时 `create` 失败被吞掉，不影响下一步），再用
`gh release upload --clobber` 各自上传自己的资产与 `.sha256`，因此并发安全。
在**非 tag 引用**上 `workflow_dispatch` 时发布步骤被 `if` 跳过，不建 release，
只把同样的包上传为 workflow artifact（同名；tag 推送时 artifact 也照常上传），
用于发版前验证。资产：

- `nodestone-native-windows-x64.zip` + `.zip.sha256`
- `nodestone-native-windows-arm64.zip` + `.zip.sha256`
- `nodestone-native-linux-x64.tar.gz` + `.tar.gz.sha256`
- `nodestone-native-linux-arm64.tar.gz` + `.tar.gz.sha256`
- `nodestone-native-macos-universal2.tar.gz` + `.tar.gz.sha256`

每个平台包的顶层目录与包名相同（例如 `nodestone-native-macos-universal2/`），
包含 `include/nodestone/*.h`、原生库、`VERSION`、`native.json`、
`sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt`、`licenses/` 与 `sha256sums.txt`。
macOS 包的 `lib/` 里是 `libnodestone.<sdk_version>.dylib`（`x86_64` + `arm64`
两个 slice 的 universal2 文件，安装名 `@rpath/libnodestone.<major>.dylib`）与
`libnodestone.<major>.dylib`、`libnodestone.dylib` 两个软链。macOS 包只做 ad-hoc
签名（`codesign --force --sign -`），不使用 Developer ID、不公证，最低 macOS 11.0。

发布说明对所有平台共用同一份中文模板，定义在 `native-release.yml` 顶层的
`env.RELEASE_NOTES`（各 job 只引用这一个变量，不重复写文本）：

```text
此为 NodeStoneClient 预构建的原生层

- Windows x64 / arm64：一个自包含的 nodestone.dll，外加头文件和导入库
- Linux x64 / arm64：libnodestone.so 外加头文件
- macOS universal2：libnodestone.dylib 外加头文件

每个包都包含：
- native.json（包含完整的构建溯源信息：SDK 提交、libtorrent 提交及补丁、工具链、逐文件 SHA-256）
- sbom.cdx.json（CycloneDX 1.5）
- THIRD-PARTY-NOTICES.txt
- licenses
```

release 标题固定为 `Nodestone native bundle $GITHUB_REF_NAME`。

发版前先用 `gh workflow run platform-tests.yml --ref <branch>` 在新增平台上验证
（四个平台串行/并行跑完约 15–40 分钟，libtorrent 从 pin 编译是主要耗时）；也可
先 `gh workflow run native-release.yml --ref <branch>` 看七项打包构建的
artifact 形状。`platform-tests.yml` 在进入默认分支之前无法从 `main` 上
`gh workflow run`（工作流必须已经在 ref 上），需要先在特性分支上验证。

包里没有 CA 证书：TLS 信任锚取自操作系统的信任库（Windows 用 ROOT 存储，
Linux 用发行版 OpenSSL 的默认路径，macOS 用静态 OpenSSL 编译期指向的系统
`/etc/ssl/cert.pem`），没有 `NODESTONE_CA_BUNDLE` 可设，也没有任何需要打包或
校验的 `ca-bundle.crt`。`NS_ERROR_CA_BUNDLE_MISSING`（42）留在枚举里只为 ABI
兼容，没有代码路径会返回它。

> **0.2.x → 0.3.0 的 C ABI 变大了。** `NodestoneProvider` 从 40 字节涨到 48
> （末尾追加 `allow_legacy_signatures`），`NodestoneOptions` 从 112 涨到 144
> （末尾追加 `upload_rate_limit` 标量别名与 `upload_limits`），
> `NodestoneProgress` 从 40 涨到 88（追加 7 个速率/计数成员），另外新增
> `NodestoneUploadLimits`（16 字节）。112 比的是最近一个发布 tag
> `native-v0.2.2`；`main` 上那个已含 `stall_timeout_seconds` /
> `max_parallel_torrents` 却从未发版的中间态是 120，不在支持矩阵里。
> 追加意味着按新头文件编出来的代码里，旧字段的偏移一个都没动；但库无法从指针
> 判断调用方传进来的结构体有多大，所以按 0.2.x 头文件编好的启动器必须重新
> 编译、重新链接，**不能只换 DLL**。客户端仓库就是这样的调用方——切
> `.github/native-tag` 之后要整包重编，替换单个 `.dll` 会在运行期读到调用方
> 栈上并不存在的字段。

> **0.3.0 → 0.4.0 的 C ABI 又变大了。** `NodestoneOptions` 从 144 涨到 200
> （末尾追加 `metadata_verification`、`metadata_base_url`、
> `metadata_timeout_seconds`、`version_metadata_ids` / `_count`、
> `web_seed_stall_timeout_seconds`、`web_seed_stall_rate_bytes`、
> `web_seed_dwell_seconds`、`web_seed_stall_limit`），`NodestoneBatchResult`
> 从 40 涨到 48（追加 `files_verified` / `files_unverifiable`），并新增
> `NodestoneSeedVersionResult`（88 字节）。新字段从偏移 144 起，0.3.0 那批
> 偏移一个都没动。两个方向都不兼容：新库读 0.3.0 调用方那块 144 字节的结构体
> 会越界；0.4.0 头文件编的调用方配 0.3.0 的库时，库只写前 144 字节，额外校验
> 与切换成本四项被静默忽略——这种组合不崩，更难查。规则同上一轮：**重编，
> 不要只换 `.dll`。** 发布包还要一并更新 `CHANGELOG.md` 的 `## 0.4.0` 一节。

Windows 包里只有**一个** `bin/nodestone.dll`。libtorrent、OpenSSL、SQLite、
zlib、libstdc++、libgcc、winpthread 全部静态链进它（`NODESTONE_SELF_CONTAINED=ON`），
导入表只剩 Windows 自带的系统 DLL 和 UCRT 的 `api-ms-win-crt-*`。
自 v0.2.1 起如此；`native-v0.2.0` 及以前是 8 个 DLL 的动态闭包。
加了 `NODESTONE_LTO` 这个 option 之后，两个 job 另外传 `-DNODESTONE_LTO=ON`，
libtorrent 那边同时传 `-DCMAKE_INTERPROCEDURAL_OPTIMIZATION=ON`——这对开关只能
一起开，否则链接报
`multiple definition of boost::asio::detail::keyword_tss_ptr<...>::value_`。

两个 job 都会在拷贝进 `$DEST` 之后、打包之前 strip 一遍（Windows 用
`$PREFIX/bin/strip.exe -s`，Linux 用 `strip --strip-unneeded`），**只 strip
拷贝出来的那份**，不动构建树里的原件。自 v0.1.4 及以前这条步骤是缺的，
每个 DLL/`.so` 都背着完整符号表：`libtorrent-rasterbar.dll` 有
5,364,088 / 11,704,696 字节（45.8%）是 COFF 符号表，`nodestone.dll` 是
216,391 / 749,383（28.9%）。补上之后 raw 体积降约 18%，压缩资产约降 5%，
导出表与导入表不受影响。

静态化把体积从 7,780,357 降到 **5,909,337 字节的 `.zip`**（−24.0%），Linux 侧
`5,303,262` 字节的 `.tar.gz`。代价是单个 DLL 的 raw 体积从 1,929,216 涨到
14,841,344——压缩前看起来变大了，压缩后变小，因为所有重复的 `.idata`/重定位/
对齐填充被合并成一份，且 libtorrent 的未用代码被 `-ffunction-sections` +
`--gc-sections` 丢掉。

LTO 在这一档上再省一层。本地同一棵包树 raw 14,630,400 → 12,880,384、zip
5,832,592 → 5,311,092（−10.1%）；CI 实测 `.zip` 从 5,909,334 降到
**5,395,077**（−8.7%），`nodestone.dll` 从 14,841,344 降到 **13,089,792**，
Linux `.tar.gz` 从 5,303,258 降到 **5,075,883**（−4.3%）。比例比静态化那步小，
是因为此时包里已经没有重复的导入/重定位结构可合并，LTO 能做的只有跨边界内联掉
libtorrent→OpenSSL/Boost 的那一层调用与随之而来的死代码。两个平台各连跑两次
`workflow_dispatch`，归档 sha256 逐字节相同。

上面两个数来自 CI 产物。本地 MSYS2 构建同一份源码得到 5,832,162，差 77 KB：
runner 的 OpenSSL 与 Boost 版本和本机不同，链接进去的代码量跟着变。**以 CI
数字为准**，因为它才是用户下载到的字节；本地数字只用来判断改动方向。

包里的 `native.json` 记录这次构建的输入与身份，其中 `libtorrent_commit` 是 fork 的完整 commit SHA：

```json
{
  "sdk_version": "0.4.0",
  "ncp_version": "v0.11",
  "libtorrent_version": "2.1.3.0",
  "libtorrent_commit": "<libtorrent-ns NS 分支上的 commit>",
  "target": "x86_64-unknown-linux-gnu",
  "built_utc": "..."
}
```

`libtorrent_commit` 来自 `cmake/libtorrent-ns.lock`（经 `scripts/fetch-libtorrent.sh` 校验后写进 `.pin.json`，再由 `scripts/gen-native-json.py` 抄进 `native.json`），不是手写常量、也不是 `rev-parse` 现取。它的意义是：`native-v*` 号本身**不锁定** libtorrent 的输入，只有这个 SHA 能事后回答「这个二进制到底是哪份补丁编出来的」。同一个 tag 从同一份锁文件重打必须得到同样的字节，这是 `scripts/verify-reproducible.sh` 的验收内容。

### 2.3 客户端层

切换原生包版本只需要改一个文件：

```bash
cd <checkout>/NodeStoneClient
printf 'native-v0.4.0\n' > .github/native-tag
```

`ci.yml` 与 `release.yml` 都从这个文件读 tag（它们的 `Fetch prebuilt native bundle` 步骤），所以两个工作流不可能再出现「CI 用一个版本、release 用另一个版本」的情况。不要往工作流里重新引入 `NATIVE_TAG` 环境变量。

下载后每个平台都会先比对 release 上的 `.sha256` 再解包，不一致直接失败。这层校验的意义在于：原生包里的 `.dll` / `.so` / `.dylib` 会被链接进最终产物并随客户端分发，一个被截断或被替换的下载必须在解包前就炸掉，而不是变成后面莫名其妙的链接错误或运行时崩溃。

改完 `.github/native-tag` 之后：push 到 `main`，等 `ci.yml` 绿。要发版时：

```bash
# Cargo.toml 的 [workspace.package] version 仍然手改
git commit -S -m "chore: release 0.4.0"
git tag -s v0.4.0 -m "NodeStoneClient 0.4.0: <一句话说明>（native-v0.4.0）"
git push origin main
git push origin v0.4.0
```

tag 的说明里写上配套的 `native-v*`，这是发布记录里唯一能把两者对起来的地方。资产是 `nodestone-<ver>-windows-x64.zip`、`nodestone-<ver>-linux-x64.tar.gz`、`nodestone-<ver>-linux-arm64.tar.gz` 与 `nodestone-<ver>-macos-universal2.tar.gz`，各带 `.sha256`。

## 3. 版本号写在哪

### 3.1 SDK 自身：`CMakeLists.txt` 一处

SDK 版本只有一个写入点：

```cmake
project(NodestoneSDK
    VERSION 0.4.0          # <-- 唯一的真源
    ...)
```

改这一个数字，其余全部自动跟随，**不要再手改任何别的地方**：

| 位置 | 怎么来的 |
| --- | --- |
| `build/include/nodestone/nodestone_version.h` | `configure_file(cmake/nodestone_version.h.in)` 从 `PROJECT_VERSION*` 生成 |
| `nodestone_sdk_version()`（C ABI） | 返回上面生成的 `NODESTONE_SDK_VERSION_STRING` |
| 默认 User-Agent `NodestoneSDK/x.y.z` | `client.h` / `http.cpp` 用 `"NodestoneSDK/" NODESTONE_SDK_VERSION_STRING` 编译期拼接 |
| 日志与 `Client::diagnostics()` | 同一个宏 |
| `nodestone.dll` / `libnodestone.so.x.y.z`、SONAME `libnodestone.so.<major>` | 目标属性 `VERSION` / `SOVERSION` |
| `libnodestone.x.y.z.dylib`（安装名 `@rpath/libnodestone.<major>.dylib`，软链 `libnodestone.<major>.dylib` / `libnodestone.dylib`） | 同上，macOS 上由 `VERSION` / `SOVERSION` 与 `INSTALL_NAME_DIR=@rpath` 生成 |
| `NodestoneSDKConfigVersion.cmake` | `write_basic_package_version_file(... VERSION ${PROJECT_VERSION})` |
| .NET 程序集的 `Version` / `AssemblyVersion` / `FileVersion` | CMake 以 `-p:NodestoneSdkVersion=${PROJECT_VERSION}` 传给 `dotnet build`，由 `bindings/dotnet/Directory.Build.props` 派生出 `x.y.z.0` |

`include/nodestone/export.h` 里已经没有版本号：它 `#include "nodestone_version.h"`，
生成的头与它一起安装，所以 `cmake --install` 出来的头文件树是自洽的
（`include/nodestone/` 下共 5 个文件）。

`native.json` 里的 `sdk_version` 仍然取自 tag 名而不是 `project VERSION`：
两者一致要靠发版时把 tag 写对。发完 tag 后可以用一条命令核对：

```bash
grep -n 'VERSION [0-9]' CMakeLists.txt    # 与 release tag 的 native-v<x.y.z> 对齐
```

`native.json` 的 `ncp_version` 不来自 CMake：它由 `native-release.yml` 以
`--ncp-version` 传给 `scripts/gen-native-json.py`，和 `include/nodestone/export.h`
里的 `NODESTONE_NCP_VERSION`（当前 `v0.11`）是两处独立写入。协议改版时两边
都要改，否则包里的元数据声明一个版本、二进制里编进去的却是另一个，拿
`native.json` 当依据的排查会被带偏。

### 3.2 客户端层

| 位置 | 值 | 谁来改 |
| --- | --- | --- |
| `.github/native-tag`（客户端仓库） | `native-v0.4.0` | 切原生包时手改，客户端侧**唯一来源** |
| `Cargo.toml` 的 `[workspace.package] version` | `0.4.0` | 发版时手改 |
| `native.json` 的 `sdk_version` | 取自 tag 名 | 自动 |

`nodestone --version` 打印的 `nodestone-cli` 来自 `CARGO_PKG_VERSION`，而 `sdk`
来自原生包里的 `NODESTONE_SDK_VERSION_STRING`（现在由 `project(... VERSION ...)`
决定）。两者是两套独立版本号，不同步时不会报错——发版前顺手跑一次
`nodestone version` 核对即可。

## 4. 发版后核对

```bash
# 原生包
gh release view native-v0.4.0 --repo NodeStoneDev/NodeStoneSDK \
  --json assets -q '.assets[] | "\(.name)\t\(.size)"'
# 客户端包
gh release view v0.4.0 --repo NodeStoneDev/NodeStoneClient \
  --json assets -q '.assets[] | "\(.name)\t\(.size)"'
```

再拉一份 `native.json` 确认 `libtorrent_commit` 与 fork 上预期的 commit 一致：

```bash
gh release download native-v0.4.0 --repo NodeStoneDev/NodeStoneSDK \
  -p '*windows-x64.zip' -O /tmp/n.zip --clobber
unzip -p /tmp/n.zip '*/native.json'
```

发布说明由工作流统一生成（所有平台共用同一份中文模板），不再手写；核对时至少确认
release 里五个平台的资产齐全（`windows-x64.zip`、`windows-arm64.zip`、
`linux-x64.tar.gz`、`linux-arm64.tar.gz`、`macos-universal2.tar.gz` 及各自的
`.sha256`），并记录 macOS 包的最低系统（**11.0**）、Linux 的 glibc 底线（**2.35**，
因为 Linux job 固定 `ubuntu-22.04`）、以及本次对应的 `libtorrent_commit`。
macOS 包只做 ad-hoc 签名（不使用 Developer ID、未公证），首次运行被 Gatekeeper 拦截时提示使用者
`xattr -d com.apple.quarantine libnodestone.dylib`。

## 5. 常见故障

| 症状 | 原因 | 处理 |
| --- | --- | --- |
| 客户端 CI 报 `native bundle sha256 mismatch` | release 上的资产与其 `.sha256` 不是同一次上传，或下载被中间层改写 | 重新打一次 `native-v*`（`upload --clobber` 会覆盖），或核对 `.github/native-tag` 指向 |
| 客户端 CI 报 `curl: (22) ... 404` | `.github/native-tag` 指向的 tag 还没发布，或某个平台的资产还没传完 | 等 SDK 的 `native-release.yml` 所有平台任务都完成 |
| Linux 产物的 `.so` 找不到 | 原生包里的闭包 `.so` 只带版本化文件名（`libstdc++.so.6.0.30`），SONAME 链接要现场补 | 工作流里的 `Link bundle SONAMEs` / Python 补链步骤已处理；手工验证时用 `readelf -d` |
| 客户端二进制在别的机器上 `GLIBC_2.3x not found` | 目标机 glibc 低于 2.35 | 不要动 Linux job 的 `ubuntu-22.04`，降低底线需要同时重编 SDK 原生包 |
| fork 的 `test_nodestone` 只在 Windows 上过 | 两个平台都跑同一份测试，差异通常是断言依赖了平台相关的路径/大小写 | 以 CI 为准，本地只跑一个平台不能算过 |
| `nodestone.yml` 没被触发 | 上游继承的工作流不覆盖 `NS` 分支；确认 push 的是 `NS` 而不是别的分支 | `gh run list --repo NodeStoneDev/libtorrent-ns` 看是否有 `Nodestone` 记录 |
| 启动器在建客户端时崩溃，或 `upload_limits` 读出垃圾值 | 启动器是用 0.2.x 的头文件编的（`NodestoneProvider` 40 字节、`NodestoneOptions` 112 字节），换上的 0.3.0 DLL 按 48 / 144 字节读 | 用 0.3.0 的头文件重编启动器再链接；只换 `.dll` 不行 |
| 换了 0.4.0 的 DLL，界面上的额外校验与 `web_seed_stall_*` 设置全都不生效 | 启动器是用 0.3.0 的头文件编的（`NodestoneOptions` 144 字节），0.4.0 的库只写到偏移 144 就停手——不崩，但新字段永远是默认值 | 用 0.4.0 的头文件重编；`nodestone_client_options_json()` 会显示实际生效值，可用来确认 |
| macOS 加载 `libnodestone.dylib` 被 Gatekeeper 拒绝（`code signature invalid` / 已损坏） | 发版包只做 ad-hoc 签名，未使用 Developer ID 且未公证，下载后被加上 quarantine 属性 | `xattr -d com.apple.quarantine libnodestone.dylib` |
| macOS 上 `dlopen`/链接报找不到 `libnodestone.0.dylib` | dylib 的安装名是 `@rpath/libnodestone.0.dylib`，使用方没有把 rpath 指到包内 `lib/` | 在链接命令或可执行文件的 `LC_RPATH` 里加入包内 `lib/` 目录；`otool -L` 可确认引用的是 `@rpath/libnodestone.0.dylib` |

## 6. 约定

- 三个仓库都要求**签名提交**（SSH key，`gpg.format=ssh`），tag 用 `-s` 打带注释的签名 tag。
- 不要 force-push `NS`。SDK 侧 pin 的是具体 SHA，force-push 不会让已发布的包失效，但会让「这个 commit 在 fork 上还能不能取到」变成不可靠的前提——锁文件指向的提交必须长期可解析。
- fork 上合入新提交后，**不动锁文件就等于没升级**。升级锁文件是 SDK 侧的显式动作，必须单独提交、并附上对应的 fork 提交说明。
- 提交信息前缀用 `feat:` / `fix:` / `docs:` / `ci:` / `chore:` / `merge:`，正文用中文说明动机与影响。
- 原生层的任何改动都必须先让 fork 的 `Nodestone` 与 SDK 的 `ci.yml` 都绿了，再谈打 tag。客户端仓库的 CI 是轻量模式，它验证不了原生层。
