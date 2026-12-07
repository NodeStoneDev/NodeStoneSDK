# 可复现构建与来源追溯

本文写给**不准备无条件信任 NodeStone 官方**的人：一次发布里的二进制，凭什么相信它真的是那份源码编出来的。

结论先放在最前面：本项目现在的目标是**可验证**，而不是"请相信我们"。你能做到的全部事情是——

1. 把发布包里 `native.json` 记录的 libtorrent commit、补丁 sha256、工具链版本，和你自己 `git checkout` 出来的源码逐项对上；
2. 用同一份输入自己编一遍，把产物的 sha256 和官方 `.sha256` 文件对比；
3. 如果两者不一致，本文最后一节列出了**已知会导致不一致的原因**，你可以据此判断是构建环境差异还是官方动了手脚。

做不到这一点的部分，本文也直说，不假装做到了（见「已知不可复现的边界」）。

---

## 1. 构建输入是怎么确定的

### 1.1 `cmake/libtorrent-ns.lock`

唯一记录构建输入的文件：

```bash
NS_LIBTORRENT_REPOSITORY=https://github.com/NodeStoneDev/libtorrent-ns
NS_LIBTORRENT_BRANCH=NS
NS_LIBTORRENT_COMMIT=f61b2fbf07685e1f40ae214dba809ca829707c8e
NS_LIBTORRENT_TRY_SIGNAL_COMMIT=105cce59972f925a33aa6b1c3109e4cd3caf583d
```

它是 POSIX shell 赋值，可以直接 source，也可以肉眼读。锁的是**完整 40 位 commit**，不是分支名，不是 tag，不是 `--depth 1` 拿到的分支头。

改这个文件是本仓库里**唯一**能改变 libtorrent 构建输入的操作。分支 tip 只是提示（脚本会把它记进 `.pin.json` 的 `libtorrent_branch_tip` 与 `libtorrent_branch_ahead_by`，好让审查者看出 pin 落后了多远），锁文件才是输入。

为什么必须锁 commit 而不是分支：`native-v0.1.3` 与 `native-v0.1.4` 之间，fork 的 `NS` 分支前进了若干提交；同一个 tag 号在两次 workflow 运行里可以拉到不同的树。commit 不会移动。

### 1.2 `scripts/fetch-libtorrent.sh`

四个工作流（`ci.yml` 与 `native-release.yml` 各自的 Windows/Linux job）都调这一个脚本，没有别处再写 `git clone`：

```bash
scripts/fetch-libtorrent.sh <destination-dir>
```

它做的事，按顺序：

1. source 锁文件，校验 commit 是 40 位十六进制；
2. `git init` + `git remote add` + `git fetch --depth 1 origin <sha>` —— **直接抓那一个 commit**，不抓分支头。commit 已经不是 tip 也能抓到；
3. 断言 `git rev-parse FETCH_HEAD` 等于锁文件里的 sha，不等就退出 1；
4. `git checkout --detach <sha>`，**再断言一次** `git rev-parse HEAD`；
5. `git submodule update --init --depth 1 deps/try_signal`，并核对 gitlink 等于 `NS_LIBTORRENT_TRY_SIGNAL_COMMIT`；
6. 按字典序 `git apply` `cmake/fork-pending/*.patch` 里的每一个补丁，任何一个打不上就退出 1（并说明"锁和补丁对不上"）；
7. 用 `awk` 从 `include/libtorrent/version.hpp` 里读 `LIBTORRENT_VERSION_MAJOR/MINOR/TINY`、`LIBTORRENT_VERSION`、`LIBTORRENT_VERSION_NUM`、`LIBTORRENT_REVISION`，析出 libtorrent 版本号；
8. 额外 `git fetch --depth 200` 取分支 tip，算出「tip 比锁定的 commit 前进了几个提交」，**仅作为诊断**写进元数据，不参与构建；
9. 把以上全部写进 `<destination-dir>/.pin.json`，同时在 stdout 打印 key=value，若设置了 `$GITHUB_ENV` 也追加进去。

第 3 步和第 4 步都断言，是因为 `git fetch <sha>` + `checkout` 之间理论上还能出岔子（浅历史、ref 重写）；两次独立读 HEAD 交叉验证的成本接近于零。

第 6 步的"可反复运行"是有意设计的：先 `git checkout -- .` 清掉上一轮的补丁痕迹，再重新 apply。同一目录跑两次结果一致，这一点在测试里验过。

### 1.3 `cmake/fork-pending/`

fork 上还没合并、但发布必须带的补丁放在这里。**目录现在是空的**：三份历史补丁
的修复都已合入 fork，逐条按退出条件删除——

| 曾经的文件 | 作用 | 合入它的 fork 提交 |
| --- | --- | --- |
| `libtorrent-abi2-test.patch` | `test/test_nodestone.cpp` 在 `TORRENT_ABI_VERSION < 4` 下 `p.ti = ti;` 类型不匹配 | `405eed1a8`（2026-12-01） |
| `libtorrent-cert-store.patch` | `src/session_impl.cpp` 用 `SSL_CTX_set_cert_store()` 顶掉默认信任锚 | `7e53019e7`（2026-12-03） |
| `libtorrent-have-files.patch` | 修 `src/torrent.cpp` 里 `add_ns_web_seeds()` 的 `have_files` 掩码算错的问题 | `f61b2fbf0`（2026-12-04） |

`libtorrent-cert-store.patch` 的背景仍值得记：
当时 fork 的 `NS` tip 里，这段代码把 `set_default_verify_paths()` 刚装好的 store
整个换成 `CertOpenSystemStoreA(0, "ROOT")` 的结果。在服务账户/受限账户下这个
调用会返回 NULL，store 变空，于是**所有 TLS 校验失败**——不是"证书不对"，是
"根本没有可信根"。现在这段代码改为往已有 store 里导入。

补丁的每个文件都会记进 `native.json`（有补丁时它长这样，每个条目是
`{bytes, name, sha256}`）：

```json
"fork_pending_patches": [
  { "bytes": 9585,
    "name": "<patch-name>.patch",
    "sha256": "…" }
]
```

**目录为空时写空数组 `[]`，不省略这个键。**"一个补丁都没打"是审阅者需要能查证的事实；键缺失和"老版本没记这个字段"长得一模一样。0.3.0 的发布包里这个字段就是 `[]`，`fetch-libtorrent.sh` 的对应输出是 `fork_pending_patches_count=0`。

注意这里有个边界：这些补丁是**发布侧**的临时措施。真正修在 fork 里、并且向前滚到锁文件之后，`cmake/fork-pending/` 就该是空目录。补丁长期存在说明 fork 那边还没有跟进修——0.3.0 正好是「补丁清零」的那一刻。

### 1.4 `cmake/zlib-ns.lock`

zlib 同样是现编的，理由和 SQLite 不同：不是体积，而是**发行版的归档用不了**。
自包含构建把 zlib 链进 `libnodestone.so`，而 ELF 上静态库里的每个目标文件都必须
是 `-fPIC` 编的；Ubuntu 的 `/usr/lib/x86_64-linux-gnu/libz.a` 不是，链接就停在

```text
relocation R_X86_64_PC32 against symbol `z_errmsg' can not be used when making
a shared object; recompile with -fPIC
```

`native-v0.3.0` 的 Linux job 就是这样失败的，那个 release 至今没有 Linux 资产。
文件名和版本号都看不出「这个归档不能进共享库」，所以：

- `CMakeLists.txt` 在 `UNIX AND NOT APPLE` 且自包含时**验证**而不是假设：拿这个
  归档编一个最小的 shared object，编不过就报错并打印链接器原文；
- 发版流程用 `scripts/fetch-zlib.sh` 从 pin 现编一份，`-fPIC` 无条件带上。

锁文件的形状与另外两份一致（POSIX shell 赋值）：

```bash
NS_ZLIB_VERSION=1.4
NS_ZLIB_URL=https://github.com/madler/zlib/releases/download/v1.4/zlib-1.4.tar.gz
NS_ZLIB_SHA256=02dd159783677a749c04adbdd02b55b8a2bcc7e054f51b76b549199a916ad584
NS_ZLIB_DIRNAME=zlib-1.4
NS_ZLIB_CFLAGS="-O2 -DNDEBUG -ffunction-sections -fdata-sections -D_LARGEFILE64_SOURCE=1"
```

`-D_LARGEFILE64_SOURCE=1` 不是装饰：`gzguts.h` 只有经由 `zconf.h` 的这个分支
才会包含 `<unistd.h>`，少了它 `gzread`/`gzwrite`/`gzlib` 会在没有声明的情况下
调用 `read()`/`write()`/`lseek()`，编译器按 `int` 推断并截断 64 位偏移。SDK
自己不用 `gz*`，但这些目标文件在归档里。脚本因此带 `-Wall -Wextra` 且**零警告
才通过**——有警告就说明 pin 或开关需要看一眼。

Windows job 也从同一份 pin 编，尽管 `ucrt64` 的 `libz.a` 恰好能用：两个平台发
的必须是同一个 zlib，否则"同一个版本在两边解压行为不同"这种问题不会有人发现。

---

## 2. 发布包里有哪些可追溯的东西

`native.json`（schema `nodestone-native/2`）由 `scripts/gen-native-json.py` 生成，不是工作流里的 heredoc。这一点很关键：之前的版本用 heredoc 写死了 `"libtorrent_version": "2.1.3.0"` 和 `"sdk_version": "$VERSION"`，其中 `VERSION` 在非 tag 触发时回落到硬编码 `0.1.0`，而 DLL 里编译进去的是 CMakeLists 里的 `0.2.0`——**元数据和二进制对不上，而且是静默的**。

现在生成器的三条原则写在文件头：

- 每个字段都来自成品 bundle、`.pin.json` 或 `CMakeLists.txt`，工作流里**没有任何字面量版本号**；
- SDK 版本以 CMake 为准，tag 是"声明"，两者不一致直接 fail；
- 输出确定性：键排序、文件排序、LF 换行、时间戳取自 `SOURCE_DATE_EPOCH`。

### 2.1 字段清单

```json
{
  "schema": "nodestone-native/2",
  "name": "nodestone-native-windows-x64",
  "target": "x86_64-pc-windows-gnu",
  "abi": "gnu-ucrt64",
  "ncp_version": "v0.11",
  "sdk_version": "0.3.0",
  "sdk_commit": "7a3412a19...",
  "sdk_tree_dirty": "false",
  "sdk_version_source": "CMakeLists.txt project(NodestoneSDK VERSION ...)",
  "libtorrent": {
    "repository": "https://github.com/NodeStoneDev/libtorrent-ns",
    "branch": "NS",
    "commit": "f61b2fbf07685e1f40ae214dba809ca829707c8e",
    "branch_tip_at_build": "f61b2fbf07685e1f40ae214dba809ca829707c8e",
    "branch_ahead_by": 0,
    "version": "2.1.3.0",
    "version_num": 20103,
    "version_revision": "93946d603",
    "version_source": "include/libtorrent/version.hpp at the pinned commit",
    "try_signal_commit": "105cce59972f925a33aa6b1c3109e4cd3caf583d",
    "fork_pending_patches": [],
    "built_artifacts": [
      { "tag": "libtorrent", "name": "libtorrent-rasterbar.dll",
        "bytes": 6342656,
        "sha256": "..." }
    ]
  },
  "source_date_epoch": 1764500000,
  "built_utc": "2025-11-30T10:53:20Z",
  "toolchain": {
    "target_triple": "x86_64-pc-windows-gnu",
    "cc": "C:/msys64/ucrt64/bin/gcc.exe",
    "cxx": "C:/msys64/ucrt64/bin/g++.exe",
    "compiler": "g++.exe (Rev3, Built by MSYS2 project) 16.2.0",
    "linker": "(GNU Binutils) 2.46 (C:/msys64/ucrt64/.../ld.exe)",
    "cmake": "cmake version 4.5.0-rc1",
    "ninja": "1.13.1",
    "python": "3.12.10"
  },
  "builder": {
    "ci": "GitHub Actions",
    "runner_os": "Windows",
    "runner_arch": "X64",
    "runner_image": "win22-20251130",
    "workflow": "NodeStoneDev/NodeStoneSDK/.github/workflows/native-release.yml"
  },
  "linkage": {
    "static_cxx_runtime": "yes",
    "static_libtorrent": "lto",
    "static_openssl": "yes",
    "static_sqlite": "pinned-amalgamation",
    "static_zlib": "pinned-source",
    "trimmed_libtorrent": "yes"
  },
  "sbom": {
    "path": "sbom.cdx.json",
    "format": "CycloneDX",
    "spec_version": "1.5",
    "serial_number": "urn:uuid:...",
    "sha256": "..."
  },
  "notices": { "path": "THIRD-PARTY-NOTICES.txt", "sha256": "..." },
  "dependencies": [
    { "name": "OpenSSL", "version": "3.6.2", "license": "Apache-2.0",
      "linkage": "dynamic", "purl": "pkg:generic/openssl@3.6.2",
      "bundled_file": "bin/libcrypto-3-x64.dll", "sha256": "..." }
  ],
  "build_environment": {
    "schema": "nodestone-build-deps/1",
    "toolchain": { "...": "..." },
    "components": { "OpenSSL": "3.6.2", "...": "..." },
    "packages": { "mingw-w64-ucrt-x86_64-openssl": "3.6.2-2" },
    "mismatches": [],
    "unresolved": {}
  },
  "files": [ { "path": "bin/nodestone.dll", "bytes": 543232, "sha256": "..." } ]
}
```

几个字段值得单独说明：

- **`libtorrent.version` 不是手写的。** 它从锁定的那棵树的 `include/libtorrent/version.hpp` 里 awk 出来。上一版硬编码 `"2.1.3.0"`，fork 一升级版本号就会开始撒谎。
- **`libtorrent.built_artifacts`** 记录构建实际产出的 `libtorrent-rasterbar.dll` / `.dll.a` 的 sha256。原因是：commit + 补丁只确定**源码**，编译器、优化级别、链接的 OpenSSL 一起才确定**二进制**。审阅者拿这个和 `files[]` 里的同一个文件对比，可以看出「进 bundle 之前 strip 掉了多少」。自 v0.2.1 起 SDK 链接的是 `libtorrent-rasterbar.a`（静态），`built_artifacts` 记的就是这个归档的哈希；DLL 不再随包发，但归档仍会被构建出来，因此两者都在。
- **`dependencies` 从 SBOM 反推**，不是从 `collect-deps.py` 的探测列表枚举。探测器列表描述的是构建机上装了什么，会列出根本没进 bundle 的库；SBOM 描述的是盒子里的东西。
- **`build_environment` 才是"构建机上装了什么"**，包括头部版本、pkg-config 版本、包管理器版本，以及三者之间的 `mismatches`。复现者需要的是这一块。
  这一块里会出现 `curl`、`zstd`、`libssh2` 之类**根本不在包里**的名字，那不是错误：MSYS2 的 `mingw-w64-ucrt-x86_64-cmake` 依赖 `curl`，所以只要有 cmake 就有 curl 头。Linux 侧因为把 `libcurl4-openssl-dev` 从安装列表里去掉而不会出现同样的条目——两侧的 `build_environment` 因此**本来就不对称**，比较时看 `dependencies` 而不是这一块。
- **`linkage` 记录静态化的形状。** 只发一个文件的包看不出自己是怎么来的：同样
  的 `sdk_commit`、同样的工具链，换一组链接开关，产物体积能差出几 MB，而
  `files[]` 只有一个哈希，说不出差别在哪。这块是工作流传进来的显式声明
  （`--linkage`），不是从二进制反推的——反推不出来，`strip -s` 之后静态库的
  痕迹只剩代码本身。
  `static_sqlite` 与 `static_zlib` 都是 `pinned-*`，因为两者都不是发行版给的
  那个库：SQLite 是 amalgamation 现编，zlib 是 pin 现编（见 1.4 节）。它们的
  **版本**另有 `dependencies[]` 与 SBOM 记录，这一块只说明"是静态的、而且不是
  系统那个"。
- **`sdk_tree_dirty`**：从脏工作区编出来的东西对应不上任何 commit。tag 触发时不可能脏；`workflow_dispatch` 时可能，所以必须显式记下来而不是假装干净。

### 2.2 SBOM

`sbom.cdx.json`，**CycloneDX 1.5**，纯标准库的 `scripts/gen-sbom.py` 生成，不依赖 `pefile` / `objdump` / `readelf`——脚本自己解析 PE 的导入表、版本资源和 ELF 的 `DT_NEEDED` / `DT_SONAME`。

它枚举的是 bundle 里**每一个对象**：

- 组件身份（上游项目名，不是 MSYS2 包名）、版本、SPDX 许可标识、purl、上游 URL；
- 每个对象的 sha256；
- `dependencies` 关系图，来自实际的导入表；
- 无法被 bundle 内对象满足的导入（`KERNEL32.dll`、`api-ms-win-*`、glibc 等）作为 OS 组件单独列出，**不假装它们是打包进来的库**。

生成器里有一张 `KNOWLEDGE_BASE` 白名单，正则 → 组件名/许可/上游。遇到白名单外的对象**直接退出**：

```text
unknown bundled object bin/libfoo.dll: add a KNOWLEDGE_BASE entry to gen-sbom.py
rather than shipping an unidentified binary
```

这条规则是为了让"新加了一个没登记的动态库"变成构建失败，而不是悄悄出现在一个看起来合规的 SBOM 里。实测中它确实抓到了两个平台的缺口：Windows 上 `libbrotlicommon.dll`、`libzstd.dll`、`libgcc_s_seh-1.dll` 这类**无分隔符**的裸名，Linux 上一次暴露 17 个（GnuTLS、nettle、GMP、libtasn1、p11-kit、libffi、MIT Kerberos、keyutils、libssh、Cyrus SASL、OpenLDAP、librtmp）——都是发行版把 curl 的完整 TLS/SASL/LDAP 闭包带进来的。

### 2.2.1 静态链接的组件也要进 SBOM

自 v0.2.1 起 bundle 里只有 `bin/nodestone.dll` 一个二进制，libtorrent、OpenSSL、
SQLite、zlib 和 MinGW 运行时都被静态链接进它。这对 SBOM 是个陷阱：那五个库不再以
文件形式存在，枚举文件的做法会把它们**静默丢掉**，于是 SBOM 比 bundle 少了
一半组件，而它看起来完全正常。

zlib 是新加进来的那一层，它还有一个只有它会踩的坑：**默认（非自包含）构建里
它是动态的**，`zlib1.dll` 会作为独立对象出现在 bundle 里，由 2.1 节的对象规则
（`^(zlib1|libz)([-.].*)?\.(dll|so)`）认领；一旦改成自包含构建，那个文件消失，
`--linked-static "zlib@..."` 就成了唯一记录。两者同时出现会被"已经随包发了"
那条检查拦下来，所以工作流的声明只对自包含配置成立——而工作流只跑这一种配置。

zlib 的版本号也因此不能再用 `pkg-config --modversion zlib`：那个值来自 runner
上装的发行版包（Windows 是 1.3.2，Linux 是 apt 的版本），而实际链进二进制的是
`cmake/zlib-ns.lock` 里 pin 的那份（见 `scripts/fetch-zlib.sh`，它把
`ZLIB_VERSION` 写进 `$GITHUB_ENV`）。用 pkg-config 会让 SBOM 记下一个**没有
进过二进制**的版本，而且两个平台各记一个不同的错值。所以声明写
`--linked-static "zlib@${ZLIB_VERSION:-unknown}"`。

同理，`collect-deps.py` 的 `--prefix` 列表**故意不含** zlib 的 pin 目录：那一步
是"编译器看到的头文件版本"与"发行版包版本"的交叉核对，把 pin 加进去等于拿
1.4 去对 runner 的 1.3.2 包，每次运行都产生一条永远为真的警告。

所以工作流显式声明它们：

```bash
--linked-static "libtorrent@$LIBTORRENT_VERSION" \
--linked-static "OpenSSL@$(pkg-config --modversion libcrypto)" \
--linked-static "SQLite@$SQLITE_VERSION" \
--linked-static "zlib@${ZLIB_VERSION:-unknown}" \
--linked-static "GCC libstdc++@$(g++ -dumpversion)" \
--linked-static "GCC libgcc@$(gcc -dumpversion)" \
--linked-static "mingw-w64 winpthreads@$(pacman -Q ... | awk '{print $2}')"
```

分隔符是 `@`（`NAME@VERSION`），因为组件名里带空格（`GCC libstdc++`）。
每个名字必须在脚本的 `STATIC_LINK_KNOWLEDGE` 表里，否则退出：

```text
--linked-static libfoo: add an entry to STATIC_LINK_KNOWLEDGE in gen-sbom.py
rather than declaring an unidentified component
```

如果该组件同时作为文件出现在 bundle 里，也退出——声明成静态又随包发一份
`libssl.dll`，等于把同一份代码数了两次：

```text
--linked-static OpenSSL: the bundle already ships it as an object;
declaring it static as well would double-count it
```

生成的组件 `bom-ref` 是 `static:<name>`（例如 `static:openssl`、
`static:gcc-libstdc`），带 `nodestone:linkage=static` 属性；许可证与上游 URL
来自同一张表。`native.json` 的 `dependencies[]` 里它们因此表现为
`{"linkage": "static", "bundled_file": null}` —— `bundled_file` 为 null 不是
缺失信息，而是「这个组件没有独立文件，它就在 `bin/nodestone.dll` 里」。

确定性：`serialNumber` 是 `uuid5(NAMESPACE_URL, "nodestone-sbom:" + 内容摘要)`，时间戳取 `SOURCE_DATE_EPOCH`，JSON `sort_keys=True`。同一棵树跑两次，字节相同（实测 sha256 一致）。

### 2.3 `THIRD-PARTY-NOTICES.txt` + `licenses/`

SBOM 只说明"有哪些组件"，不满足"随附许可证文本"的义务（Apache-2.0 第 4(d) 条、MIT/BSD 的条款保留要求、LGPL 第 4 条的可替换性说明）。`scripts/gen-third-party-notices.py` 从**同一份 SBOM** 生成通知文件，这样两份清单不可能互相矛盾。

缺失任何一份应当随附的文本时脚本 **exit 1**（除非显式 `--allow-missing`）。理由：悄悄漏掉 GCC Runtime Library Exception 比没有通知文件更糟，因为它看起来是合规的。

许可文本来源按优先级：

1. `--license-file Component=path`（仓库内 `third_party/licenses/` 里的副本，用于发行版没带文本的组件，例如 MSYS2 的 `share/licenses/libidn2/` 是**空目录**）；
2. `--license-root`（Windows 上是 `$PREFIX/share/licenses`，Linux 上是 `/usr/share/doc`）；
3. 两者的并集。

输出目录里的文件名是 `<包名>-<原文件名>`（`openssl-LICENSE`、`gcc-libs-COPYING.RUNTIME`、`crt-COPYING.MinGW-w64-runtime.txt`），因为所有包都叫 `LICENSE`/`COPYING`，不这样会互相覆盖——这个问题实际发生过。

文件里有两段中文散文，是脚本里的模块常量，不在模板里手写：

- **LGPL 说明**：哪些组件是 LGPL、本项目**未修改**它们、以动态链接方式使用、不构成衍生作品、用户可以通过替换 bundle 里的 `.so`/`.dll` 获得修改版本（LGPL-3.0 第 4(d)(0) 条 / LGPL-2.1 第 6 条），源码从上游获取。
- **GCC 运行时例外说明**：`libgcc` / `libstdc++` 是 GPL-3.0-or-later **WITH GCC-exception-3.1**，例外条款允许与任何许可的独立模块链接分发、不传染，但必须同时提供 GPL 文本与例外条款文本（`gcc-libs-COPYING3` + `gcc-libs-COPYING.RUNTIME`）。

### 2.4 `sha256sums.txt`

bundle 根目录下，覆盖树里除自己以外的每个文件，按路径排序。生成在 `native.json` 之后、打包之前。Windows 上对符号链接（没有）和目录做了跳过；Linux 上 `sha256sums.txt` 用 follow 语义读 SONAME 链接的目标内容——链接本身没有内容，加载器真正映射的也是目标。

---

## 3. 可复现性

### 3.1 时间戳只有一个来源

`SOURCE_DATE_EPOCH` 取自 **commit 的提交时间**（`git log -1 --format=%ct`），不是构建时刻。这是全部确定性的根：同一 commit 在任何时候、任何机器上重编，都应该看到同一个时间。

它同时喂给四个地方：

| 消费者 | 用途 |
| --- | --- |
| 编译器 | GCC/Clang 原生读它来填 `__DATE__` / `__TIME__`（无需 `-D`） |
| 链接器 | `-Wl,--no-insert-timestamp` 关掉 PE 头的 `TimeDateStamp` |
| `strip` | binutils 用它填 PE 头的时间字段（见下） |
| `pack.py` / `gen-sbom.py` / `gen-native-json.py` | 归档成员时间、SBOM 时间戳、`built_utc` |

### 3.2 编译与链接参数

`cmake/ReproducibleBuild.cmake` 是这些参数的"家"，逐个写了理由：

```text
-ffile-prefix-map=<build-dir>=. -ffile-prefix-map=<source-dir>=. -ffile-prefix-map=<prefix>=/toolchain
-frandom-seed=nodestone
-fno-record-gcc-switches
-Wl,--no-insert-timestamp            # 仅 Windows
-Wno-builtin-macro-redefined
-D__TIMESTAMP__=__DATE__             # 无空格，为了活着穿过 CMake/ninja/argv
```

`-ffile-prefix-map` 是这里最重要的一条。官方 `native-v0.1.4` 的 `libtorrent-rasterbar.dll` 里能直接 `strings` 出：

```text
D:/a/_temp/msys64/ucrt64/include/boost/asio/...
D:/W/B/src/mingw-w64/mingw-w64-crt/crt/tls_atexit.c
```

这些都是 runner 的构建机路径。它们不影响功能，但会把"在哪台机器上编的"永久烤进二进制，也让两次构建无法逐字节相同。

**`__DATE__` / `__TIME__` 不需要 `-D`。** GCC 和 Clang 已经原生读 `SOURCE_DATE_EPOCH` 来填它们（本机实测：epoch `1764500000` → `Nov 30 2025` / `10:53:20`）。

这里踩过一个坑，值得记下来：早期版本写的是 `-D__DATE__="Jan  1 1970"`，看起来更"显式"，实际是坏的。那个带空格的引号串要依次活着穿过 CMake 的 flag 拆分、生成的 ninja 命令行、最后是 `argv`——它穿不过去。`gcc` 实际收到的是 `-D__DATE__=Jan` 和 `1` 和 `1970`，报：

```text
<command-line>: error: 'Jan' was not declared in this scope
```

`-D__TIMESTAMP__` 是唯一的例外：它展开成 ctime 风格字符串，**即便设了 `SOURCE_DATE_EPOCH`，GCC 仍然用墙上时间**（实测 `Tue Dec  1 01:13:21 2026`）。今天 SDK 和 libtorrent 里没有任何翻译单元展开它，但将来某个头文件可能会，所以钉成 `-D__TIMESTAMP__=__DATE__`——用 `__DATE__` 而不是字面量，正因为它不含空格，不需要引号也能抵达。

**重要：`cmake/ReproducibleBuild.cmake` 目前没有被 `CMakeLists.txt` include。** 因为 `CMakeLists.txt` 正在另一个分支上改，本分支不碰它。现在两个工作流是通过 `-DCMAKE_C_FLAGS` / `-DCMAKE_CXX_FLAGS` 把同一组参数传进去的。合并时应当：

1. 在 `CMakeLists.txt` 里加一行 `include(cmake/ReproducibleBuild.cmake)`；
2. 把工作流里的 `-DCMAKE_C_FLAGS` / `-DCMAKE_CXX_FLAGS` 删掉（否则参数重复，虽然无害）。

在此之前，`cmake/ReproducibleBuild.cmake` 不是死文件：它是参数的规范来源和解释，工作流里的字符串与它保持一致。

### 3.3 `strip` 与 `SOURCE_DATE_EPOCH` 的耦合（实测）

这一条容易踩坑，所以给出实测数据。

官方发布包**从来没有 strip 过**。`native-v0.1.4` 的 `libtorrent-rasterbar.dll` 是 11,704,696 字节，其中 **5,364,088 字节是 COFF 符号表**（74,176 个符号，占 45.8%）；`nodestone.dll` 749,383 字节里有 216,391 字节。符号表除了体积，还带着编译单元名和内部符号。

用 `strip -s` 之后（实测）：

| 文件 | strip 前 | strip 后 |
| --- | --- | --- |
| `nodestone.dll`（v0.1.4，动态） | 763,933 | 543,232 |
| `libtorrent-rasterbar.dll`（v0.1.4，动态） | 12,005,713 | 6,342,656 |
| `nodestone.dll`（v0.2.1，自包含单 DLL） | 29,570,693 | 14,630,400 |
| `nodestone.dll`（v0.2.1，同上，CI runner 构建） | — | 14,841,344 |
| `nodestone.dll`（自包含 + `NODESTONE_LTO=ON`，本地） | 22,441,552 | 12,880,384 |
| `nodestone.dll`（同上，CI runner 构建） | 22,314,197 | 13,089,792 |

导出表完好：`objdump -p` 前后导出条目都是 **139** 条。strip 后的 `nodestone.dll` 仍可 `LoadLibrary` 并调用，`nodestone_ncp_version()` 返回编译期常量（测这一条时是 `v0.10`，现在是 `v0.11`）。

**但是 `strip` 默认不确定。** 同一输入 strip 两次（间隔 1 秒），sha256 不同，`cmp -l` 只差 3 个字节，其中一个是 PE 头的 `TimeDateStamp`（`e_lfanew = 0x80`，字段在 `e+8`），从 `0x6b0da9fe` 变成 `0x6b0daa00`。

**导出 `SOURCE_DATE_EPOCH` 就确定。** binutils 2.46 的 `strip` 原生支持这个变量（`strings strip.exe | grep -ci source_date_epoch` = 2）；两个不同时刻的 strip 输出 sha256 完全一致，`cmp` 通过，`TimeDateStamp` 变成 `0x692c2220` = `2025-11-30T10:53:20Z`（即 epoch）。

这就是为什么两个工作流里的 strip 步骤都先断言：

```bash
[[ -n "${SOURCE_DATE_EPOCH:-}" ]] || { echo "SOURCE_DATE_EPOCH must be set before stripping" >&2; exit 1; }
```

**不导出该变量而 strip，等于主动放弃可复现性。**

LTO 没有破坏这条链路。同一个 `SOURCE_DATE_EPOCH` 下连续两次完整 LTO 构建
（每次含 91 个 LTRANS 作业的串行编译）加 strip，产物逐字节相同、sha256 一致。
不设 epoch 时两次之间只差 6 个字节：PE 头 `0x88` 的 `TimeDateStamp`、`0xd8` 的
`CheckSum`，以及 `.edata` 开头 `0xc2fc04` 处的导出表时间戳——`strip` 不改写那
一处，它是链接器写进去的，同样取自 epoch。

### 3.4 处理顺序（不可交换）

```text
assemble → strip → 计算 sha256 → 写 native.json / SBOM → 写 sha256sums.txt → 打包
```

对 strip 之后的二进制计算哈希，`native.json` 的 `files[]` 描述的才是用户实际下载到的字节。反过来做，发布的就是一个"文件里没有的校验和"。

工作流里这体现为六个独立 step，顺序固定，每一步的名字就是它做的事。

### 3.5 打包

`scripts/pack.py` 替代 `zip -qr` 和 `tar -czf`。系统 zip 的两个不确定来源：

1. 每个成员的修改时间取当前时钟；
2. 成员顺序取文件系统返回的顺序。

`pack.py` 的做法：

- 成员按 UTF-8 相对路径排序；
- zip：`ZipInfo.date_time` 取 `gmtime(epoch)`，`create_system = 3`（Unix），`external_attr` 写 `(S_IFREG|0644)<<16`，**`extra = b""`**（`zipfile` 默认会往 `extra` 里塞 UT/ux 扩展时间戳，不显式清空的话两次打包必然不同），目录条目用 `ZIP_STORED`；
- tar.gz：`gzip.GzipFile(mtime=0)` + `format=GNU_FORMAT`，每个成员的 `mtime = epoch`、`uid = gid = 0`、`uname = gname = ""`；
- 符号链接写成 `SYMTYPE` 且 `linkname` 是**相对目标**（Linux bundle 的 SONAME 链依赖这一点）；
- 拒绝绝对路径符号链接和逃出根目录的相对链接。

同一棵树连打两次，实测：

| 目标 | 两次 sha256 |
| --- | --- |
| Windows zip（36 条目，11,024,386 B） | `8ade981f160c3993…` / 一致 |
| Linux tar.gz（55 条目，14,029,785 B） | `6ef1cd1187b26fae…` / 一致 |

### 3.6 `scripts/verify-reproducible.sh`

回答两个不同的问题，因为它们失败的原因和修的地方不一样：

```bash
# 只查打包确定性（任何 bundle 都能跑，10 秒内）
scripts/verify-reproducible.sh --bundle dist/nodestone-native-windows-x64

# 两个独立构建逐文件对比
scripts/verify-reproducible.sh --bundle build-a/nodestone-native-windows-x64 \
    --against build-b/nodestone-native-windows-x64 \
    --format zip --epoch 1764500000
```

第一项失败说明归档里还有字段不是内容的函数（时钟、打包用户、不稳定的排序）。
第二项失败会列出**具体哪几个文件不同**，并提示最常见的原因（PE `TimeDateStamp` / build-id 没有固定）。只报"archive hash 不同"是没有用的，那不会告诉你去修哪里。

没有 `--epoch` 也没有 `SOURCE_DATE_EPOCH` 时脚本拒绝运行——用两个不同的 epoch 打包然后宣称"不一致"，是自我实现的失败。

---

## 4. 你自己复现一遍

### 4.1 对 Windows 包

```bash
git clone https://github.com/NodeStoneDev/NodeStoneSDK
cd NodeStoneSDK
git checkout <native.json 里的 sdk_commit>
export SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)

scripts/fetch-libtorrent.sh /c/build/libtorrent-ns
diff <(python3 -c "import json;print(json.load(open('/c/build/libtorrent-ns/.pin.json'))['libtorrent_commit'])") \
     <(python3 -c "import json;print(json.load(open('<解包目录>/native.json'))['libtorrent']['commit'])")
```

两个 commit 必须相同。然后按 `.github/workflows/native-release.yml` 的 Windows job 顺序配置、编译、assemble、strip、打包。工具链必须与 `native.json` 的 `toolchain` 一致——`compiler` 字符串要一模一样，包括 `Rev3` 这种发行版修订号。

### 4.2 只验元数据自洽（不需要编译，任何人 2 分钟可做）

```bash
cd <解包目录>
sha256sum -c sha256sums.txt          # 树内每个文件都对得上
python3 - <<'PY'
import json
d = json.load(open('native.json'))
for f in d["files"]:
    print(f["path"], f["sha256"][:16])
PY
```

把 `files[].sha256` 和 `sha256sums.txt` 交叉对一遍，能查出一份被改过单个 DLL 的包。

再验 SBOM：

```bash
uv tool run --python 3.12 jsonschema -i sbom.cdx.json <CycloneDX 1.5 schema>
```

### 4.3 验签名与校验和

`native-v*` release 除了两个归档，还各带一个 `.sha256`。归档本身的完整性靠它；归档内部每个文件的完整性靠 `sha256sums.txt`；源码身份靠 `native.json`。三层互相独立，任何一层被改都需要同时改另外两层才不会自相矛盾。

---

## 5. 已知不可复现的边界

**这一节是本文最重要的部分。** 下列每一条都是当前确实做不到的，不是"未来会做"。

### 5.1 Linux 的系统库版本没有锁定

Linux job 用 `apt-get install` 装 `libssl-dev libboost-dev libsqlite3-dev`（Beast 之后不再需要 `libcurl4-openssl-dev`），**没有 pin 版本，也没有用容器镜像**。`ubuntu-22.04` runner 的 apt 源随时间更新，同一 commit 隔几个月重编，链接到的 OpenSSL 版本可能已经变了。

结果：Linux 包在**同一镜像的同一时期**可复现，跨时间不可复现。

可行的修法（未做）：pin 到一个 digest 固定的容器镜像，或者记录 `dpkg-query -W` 的全量版本并在构建时校验。目前 `build_environment.packages` 里记录了实际版本，所以**事后可以查出差异来自哪里**，但事前无法保证一致。

### 5.1.1 发布矩阵的四个产物各自独立

Windows 与 Linux 各有两个架构任务（`windows-x64`、`windows-arm64`、`linux-x64`、
`linux-arm64`），它们**不是**彼此的复现：`windows-arm64` 用的是 `clangarm64`
（Clang + libc++/libc++abi/compiler-rt），`windows-x64` 用的是 `ucrt64`（GCC +
libstdc++/libgcc），同一个提交也必然产出不同的 `.dll`，而且两个 C++ 运行时
在 `native.json` 的 `toolchain` / `linkage` 里记的是不同名字。`linux-arm64` 由
`ubuntu-22.04` 上的 `aarch64-linux-gnu` 交叉工具链编出，glibc 基线与 x64 相同，
但 5.1 的漂移结论对它同样成立。

### 5.2 Windows 的 MSYS2 包同理

`msys2/setup-msys2@v2` 带 `update: true`，每次都滚到最新。`build_environment.packages` 记录了 pacman 包的完整版本（如 `mingw-w64-ucrt-x86_64-openssl 3.6.2-2`），但没有 pin。

### 5.3 Windows 上的符号链接无法验证

Linux bundle 的 `.so` 闭包依赖 SONAME 符号链接（`libstdc++.so.6` → `libstdc++.so.6.0.30`）。`pack.py` 的 `SYMTYPE` 分支**只能在 Linux 上验证**：Windows 上创建符号链接需要特权，实测 `ln -s` 报 `Operation not permitted`。

这意味着 Windows 本地跑 `verify-reproducible.sh --format tar.gz` 的结果不能当作 Linux CI 的结果。tar.gz 的确定性在 Linux 上实测过（见 3.5），但那条路径的本地可验证性缺失。

### 5.4 `strip` 之后的调试信息是空的

strip 掉的正是符号表。发布包不是给调试用的；如果需要定位崩溃，需要用同一 commit 自己编一份 unstripped 的。这是刻意取舍，不是疏漏。

### 5.5 编译器版本漂移

`toolchain.compiler` 现在记的是 `g++.exe (Rev3, Built by MSYS2 project) 16.2.0` 这样的完整 banner。MSYS2 重打包同一个 GCC 版本会改 `Rev` 号，二进制就可能变。复现者必须用完全相同的工具链包版本，而不只是"16.2.0"。

`windows-arm64` 的 banner 来自 `clang++.exe`，同一道理：MSYS2 重打 `mingw-w64-clang-aarch64-clang` 会改 `Rev` 或 patch 级别，二进制可能随之变化。

### 5.6 本仓库自身的历史不可追溯

`native-v0.1.0` 到 `native-v0.1.4` 的发布包**没有** `libtorrent_commit`、没有 SBOM、没有 `files[]`、没有 strip。它们的 `native.json` 只有 8 个字段，其中 `libtorrent_version` 是硬编码的，`sdk_version` 在非 tag 触发时回落到 `0.1.0`。

更要紧的是：`native-v0.1.3` 的 libtorrent 里没有 `ns_source_filter` 这个设置项（`strings` 计数为 0），而 `native-v0.1.4` 的 tag 指向的 SDK commit `bd08b29` 暴露了这个选项——也就是说 **`native-v0.1.3` 与它声称配套的 SDK 并不匹配**。`native-v0.1.4` 已经重打并带上了该设置（`strings` 计数为 1）。

对旧包而言，"透明构建"这项保证不成立，只能说"无法证伪"。本文描述的机制从下一个 `native-v*` 起生效。

### 5.7 没有做到的事：可复现的**输入**本身不可验证

`native.json` 说 libtorrent commit 是 `cfdf9e5b6...`，这句话可以被验证，因为那个 commit 在公共仓库里。但如果有人把 fork 的仓库历史重写（force-push 覆盖 `NS` 分支），锁文件里的 sha 依然存在、依然能 fetch 到——除非它被彻底删除。`git` 的不可变性只保护"内容不变"，不保护"内容存在"。

缓解措施是：`fork_pending_patches` 的 sha256 记在 SDKB 仓库里、`sdk_commit` 记在 native.json 里，这些都在**不相关的仓库**里留下了交叉引用。要同时篡改三处而彼此仍自洽，成本高得多。但这只是提高成本，不是数学证明。

---

## 6. 摘要：怎么读一个发布包

| 你想知道 | 看哪里 |
| --- | --- |
| 这份 SDK 是哪个 commit 编的 | `native.json` → `sdk_commit` |
| libtorrent 是哪个 commit 编的 | `native.json` → `libtorrent.commit`（对照 `cmake/libtorrent-ns.lock`） |
| fork 上有哪些临时补丁 | `native.json` → `libtorrent.fork_pending_patches[]`（空数组 = 没有） |
| 用什么编的 | `native.json` → `toolchain`（`compiler` 全串）+ `build_environment.packages` |
| 这个 DLL 是不是原样 | `native.json` → `files[].sha256`，或 `sha256sum -c sha256sums.txt` |
| 里面有哪些第三方代码、什么许可 | `sbom.cdx.json` + `THIRD-PARTY-NOTICES.txt` + `licenses/` |
| 某个 GPL 组件为什么能分发 | `THIRD-PARTY-NOTICES.txt` 的 GCC 例外段 / LGPL 段 |
| 归档本身有没有被改 | 同名 `.sha256` 文件 |
| 官方所说的可复现是否成立 | 按第 4 节自己编一遍，比 `.sha256`；不一致时先读第 5 节 |
