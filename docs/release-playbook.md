# 版本迭代操作手册

本文是「改一次代码 → 出一个新版本」的完整操作清单，覆盖三个仓库的依赖方向、每一步的验证点、版本号写在哪里，以及发布后该核对什么。

## 0. 三个仓库的分工

```
NodeStoneDev/libtorrent-ns            NodeStoneDev/NodeStoneSDK             NodeStoneDev/NodeStoneClient
  分支 NS（唯一长期分支）                main                                 main
  BitTorrent v2 + NCP 补丁       →    C/C++ SDK + Java/.NET 绑定       →    Rust 客户端（CLI/daemon）
  无 release 资产                      打 native-v* tag 发原生包              打 v* tag 发客户端包
  只被 SDK 从源码编译消费              原生包被客户端下载                      下载原生包，不编 C++
```

依赖是**单向**的，且第一段是「从源码」、第二段是「从预编译包」：

- SDK 的 `ci.yml` 与 `native-release.yml` 都是 `git clone --branch NS` 现场编译 libtorrent-ns，所以 **NS 分支的 tip 就是构建输入**。fork 那边合入任何提交，SDK 下一次 CI/打包就自动吃到。
- 客户端不编译 C++，只下载 SDK 的 `native-v*` 预编译包，用 `.github/native-tag` 这个单行文件锁定版本。

因此一次迭代固定是「自下而上」：fork → SDK → 客户端，每一层都要等上层的产出存在了才能动。

## 1. 每一步在哪验证

| 仓库 | 触发事件 | 工作流 | 验证内容 | 产出 |
| --- | --- | --- | --- | --- |
| libtorrent-ns | push 到 `NS` | `.github/workflows/nodestone.yml` | Linux + Windows(UCRT64) 各一次 `asserts=ON` + `build_tests=ON` 构建；跑 `test_nodestone`（NCP 扩展的回归测试）与 `test_torrent_info`、`test_create_torrent` | 无 |
| NodeStoneSDK | push/PR 到 `main` | `.github/workflows/ci.yml` | 从源码编 libtorrent NS + SDK，`ctest`（单元 + e2e，`--repeat until-pass:3`） | 无 |
| NodeStoneSDK | push tag `native-v*` | `.github/workflows/native-release.yml` | 两个 job 并发（`windows-latest` / `ubuntu-22.04`），各自编 libtorrent + SDK 并组包 | release `native-v*` 下的双平台原生包 + `.sha256` |
| NodeStoneClient | push/PR 到 `main` | `.github/workflows/ci.yml` | 下载原生包并校验 sha256，跑 `fmt` / `clippy -D warnings` / `build` / `test` / 真源冒烟；Linux 额外校验 `$ORIGIN` 的 `DT_RPATH` 并按发布布局补 SONAME 后做运行时冒烟 | 无 |
| NodeStoneClient | push tag `v*` | `.github/workflows/release.yml` | 同上取包与校验，编 release 二进制并组包 | release `v*` 下的双平台客户端包 + `.sha256` |

fork 里的上游继承工作流（`linux.yml` / `windows.yml` / `macos.yml` / `abi-check.yml` 等 15 个）触发条件都限定在 `RC_2_1` / `master`，在只有 `NS` 分支的 fork 上**永远不会触发**，不要指望它们。`nodestone.yml` 是唯一真正跑的。

## 2. 操作步骤

### 2.1 改 libtorrent fork

```bash
cd <checkout>/libtorrent-ns           # remote: NodeStoneDev/libtorrent-ns
# 在 NS 分支上直接提交，不要另开分支：SDK 与 CI 都只认 NS 的 tip
git commit -S -m "feat(ns): ..."
git push origin NS
```

push 之后 `Nodestone` 工作流会自动起一次双平台构建 + 测试。要加自己的回归断言，直接改 `test/test_nodestone.cpp`：`test/CMakeLists.txt` 用 `file(GLOB test_*.cpp)` 收目标，新增文件不需要改 CMake。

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

`cmake/patches/libtorrent-nodestone-webseed.patch`（在 SDK 仓库里）是**同一套改动的参考副本**，自动化从不 apply 它。改了 fork 的接口（`ns_schemes()` / `ns_mirrors()` / `ns_file_paths()` / `has_ns_metadata()`）就要顺手同步这份 patch 与 `docs/libtorrent-patch.md` 的变基触点说明，否则下次有新人照着文档打补丁会对不上。

### 2.2 SDK 层

平时：push 到 `main`，`ci.yml` 会从源码重编整条链并跑 `ctest`。这一步是原生层唯一的自动化回归网。

要发新原生包时：

```bash
cd <checkout>/NodeStoneSDK
# 1) 确认 main 上的 ci.yml 已经绿了
# 2) 打带注释的签名 tag，版本号自增
git tag -s native-v0.1.4 -m "native bundle v0.1.4: <一句话说明>"
git push origin native-v0.1.4
```

tag 触发 `native-release.yml`：两个平台 job 并发编译打包，`gh release view || gh release create`，再 `gh release upload --clobber` 各自上传，因此并发安全。资产：

- `nodestone-native-windows-x64.zip` + `.zip.sha256`
- `nodestone-native-linux-x64.tar.gz` + `.tar.gz.sha256`

两个 job 都会在拷贝进 `$DEST` 之后、打包之前 strip 一遍（Windows 用
`$PREFIX/bin/strip.exe -s`，Linux 用 `strip --strip-unneeded`），**只 strip
拷贝出来的那份**，不动构建树里的原件。自 v0.1.4 及以前这条步骤是缺的，
每个 DLL/`.so` 都背着完整符号表：`libtorrent-rasterbar.dll` 有
5,364,088 / 11,704,696 字节（45.8%）是 COFF 符号表，`nodestone.dll` 是
216,391 / 749,383（28.9%）。补上之后 raw 体积降约 18%，压缩资产约降 5%，
导出表与导入表不受影响。

包里的 `native.json` 记录这次构建的输入与身份，其中 `libtorrent_commit` 是 fork 的完整 commit SHA：

```json
{
  "sdk_version": "0.1.4",
  "ncp_version": "v0.10",
  "libtorrent_version": "2.1.3.0",
  "libtorrent_commit": "<libtorrent-ns NS 分支上的 commit>",
  "target": "x86_64-unknown-linux-gnu",
  "built_utc": "..."
}
```

`libtorrent_commit` 是从 `git rev-parse HEAD` 现取的，不是手写常量。它的意义是：`native-v*` 号本身**不锁定** libtorrent 的输入（clone 取的是 NS 的 tip，同一个 tag 可以从不同 commit 重打），只有这个 SHA 能事后回答「这个二进制到底是哪份补丁编出来的」。

### 2.3 客户端层

切换原生包版本只需要改一个文件：

```bash
cd <checkout>/NodeStoneClient
printf 'native-v0.1.4\n' > .github/native-tag
```

`ci.yml` 与 `release.yml` 都从这个文件读 tag（它们的 `Fetch prebuilt native bundle` 步骤），所以两个工作流不可能再出现「CI 用一个版本、release 用另一个版本」的情况。不要往工作流里重新引入 `NATIVE_TAG` 环境变量。

下载后两个平台都会先比对 release 上的 `.sha256` 再解包，不一致直接失败。这层校验的意义在于：原生包里的 `.dll` / `.so` 会被链接进最终产物并随客户端分发，一个被截断或被替换的下载必须在解包前就炸掉，而不是变成后面莫名其妙的链接错误或运行时崩溃。

改完 `.github/native-tag` 之后：push 到 `main`，等 `ci.yml` 绿。要发版时：

```bash
# Cargo.toml 的 [workspace.package] version 仍然手改
git commit -S -m "chore: release 0.1.3"
git tag -s v0.1.3 -m "NodeStoneClient 0.1.3: <一句话说明>（native-v0.1.4）"
git push origin main
git push origin v0.1.3
```

tag 的说明里写上配套的 `native-v*`，这是发布记录里唯一能把两者对起来的地方。资产是 `nodestone-<ver>-windows-x64.zip` 与 `nodestone-<ver>-linux-x64.tar.gz`，各带 `.sha256`。

## 3. 版本号写在哪

| 位置 | 值 | 谁来改 |
| --- | --- | --- |
| `.github/native-tag`（客户端仓库） | `native-v0.1.3` | 切原生包时手改，**唯一来源** |
| `Cargo.toml` 的 `[workspace.package] version`（客户端） | `0.1.2` | 发版时手改 |
| `CMakeLists.txt` 的 `project(NodestoneSDK VERSION ...)`（SDK） | `0.1.0` | 长期未动 |
| `include/nodestone/export.h` 的 `NODESTONE_SDK_VERSION_STRING` | `"0.1.0"` | 与上面同步改 |
| `native.json` 的 `sdk_version` | 取自 tag 名 | 自动 |
| `NATIVE_TAG` 环境变量 | —— | 已删除，不要加回来 |

这几个数字之间**没有**自动化的一致性检查。`nodestone --version` 打印的 `nodestone-cli` 来自 `CARGO_PKG_VERSION`，`sdk` 来自原生包里的 `NODESTONE_SDK_VERSION_STRING`，两者不同步时不会报错，只会显示不一致——发版前顺手跑一次 `nodestone version` 核对。

## 4. 发版后核对

```bash
# 原生包
gh release view native-v0.1.4 --repo NodeStoneDev/NodeStoneSDK \
  --json assets -q '.assets[] | "\(.name)\t\(.size)"'
# 客户端包
gh release view v0.1.3 --repo NodeStoneDev/NodeStoneClient \
  --json assets -q '.assets[] | "\(.name)\t\(.size)"'
```

再拉一份 `native.json` 确认 `libtorrent_commit` 与 fork 上预期的 commit 一致：

```bash
gh release download native-v0.1.4 --repo NodeStoneDev/NodeStoneSDK \
  -p '*windows-x64.zip' -O /tmp/n.zip --clobber
unzip -p /tmp/n.zip '*/native.json'
```

发布说明里至少留下：双平台资产的字节数与 sha256、Linux 的 glibc 底线（当前 **2.35**，因为 Linux job 固定 `ubuntu-22.04`）、以及本次对应的 `libtorrent_commit`。

## 5. 常见故障

| 症状 | 原因 | 处理 |
| --- | --- | --- |
| 客户端 CI 报 `native bundle sha256 mismatch` | release 上的资产与其 `.sha256` 不是同一次上传，或下载被中间层改写 | 重新打一次 `native-v*`（`upload --clobber` 会覆盖），或核对 `.github/native-tag` 指向 |
| 客户端 CI 报 `curl: (22) ... 404` | `.github/native-tag` 指向的 tag 还没发布，或两个平台的资产只传上来一个 | 等 SDK 的 `native-release.yml` 两个 job 都完成 |
| Linux 产物的 `.so` 找不到 | 原生包里的闭包 `.so` 只带版本化文件名（`libstdc++.so.6.0.30`），SONAME 链接要现场补 | 工作流里的 `Link bundle SONAMEs` / Python 补链步骤已处理；手工验证时用 `readelf -d` |
| 客户端二进制在别的机器上 `GLIBC_2.3x not found` | 目标机 glibc 低于 2.35 | 不要动 Linux job 的 `ubuntu-22.04`，降低底线需要同时重编 SDK 原生包 |
| fork 的 `test_nodestone` 只在 Windows 上过 | 两个平台都跑同一份测试，差异通常是断言依赖了平台相关的路径/大小写 | 以 CI 为准，本地只跑一个平台不能算过 |
| `nodestone.yml` 没被触发 | 上游继承的工作流不覆盖 `NS` 分支；确认 push 的是 `NS` 而不是别的分支 | `gh run list --repo NodeStoneDev/libtorrent-ns` 看是否有 `Nodestone` 记录 |

## 6. 约定

- 三个仓库都要求**签名提交**（SSH key，`gpg.format=ssh`），tag 用 `-s` 打带注释的签名 tag。
- 不要 force-push `NS`：SDK 的两个工作流都跟踪它的 tip，force-push 会让「昨天绿、今天红」无法归因。
- 提交信息前缀用 `feat:` / `fix:` / `docs:` / `ci:` / `chore:` / `merge:`，正文用中文说明动机与影响。
- 原生层的任何改动都必须先让 fork 的 `Nodestone` 与 SDK 的 `ci.yml` 都绿了，再谈打 tag。客户端仓库的 CI 是轻量模式，它验证不了原生层。
