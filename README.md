# Nodestone 客户端 SDK

**Nodestone 指南针协议（NCP）v0.11** 的客户端实现，面向 Minecraft：Java 版启动器。

该 SDK 将整个下载路径隐藏在少数几个调用之后：你交给它 Mojang 的**原始** URL，它会根据一个已签名的清单来决定每个文件位于哪个 BitTorrent v2 种子中，仅通过该种子的 HTTP Web 种子（源站加上打包者声明的任意镜像）获取你所请求的分片，并依据种子的 Merkle 树对每一个字节进行校验。

它是一个具有稳定 C ABI 的 C++17 库，并附带 Java（JNI）和 .NET（P/Invoke）绑定。除了下载，它也能把磁盘上已有的载荷校验后作为 **BT v2 种子**对外做种（经 DHT / PEX），为客户端做成“下载即做种”的分发节点。

0.3.0 起还有三件事：上传带宽与每日上传额度由 SDK 自己执行（`UploadLimits`，字节/秒加上每 UTC 日的字节数，额度用尽后把速率压到 1 B/s 而不暂停做种）；一个客户端可以承载多个 Provider，也就是多个命名空间，各自独立刷新清单；TLS 信任锚只取自操作系统的信任库，发行包里不再有 CA 证书，也没有 `NODESTONE_CA_BUNDLE` 可以配。

```
launcher ──► Nodestone SDK ──► signed latest.json  (manifest)
                    │
                    ├──► nsci document  (NSFID → hash, in assets.direct_file)
                    │
                    ├──► .torrent  (BitTorrent v2, BEP-52)
                    │
                    └──► HTTP web seeds:  origin host  +  ns-mirrors
```

## 它解决了什么问题

原版启动器一次一个 HTTPS 请求地下载库和资源。Nodestone 将其替换为 BitTorrent v2 种子，这些种子携带一棵**以原始主机名为键的文件树**，因此单个种子就能描述分布在 `libraries.minecraft.net`、`piston-data.mojang.com`、`resources.download.minecraft.net` 等主机上的文件。SDK 读取该文件树，将每个叶子节点还原为启动器本应请求的 URL，并通过引擎的 Range 请求进行下载——这意味着分块传输、镜像回退和 Merkle 校验全部免费获得。

该协议的两条硬性规则记录在
[`include/nodestone/client.h`](include/nodestone/client.h) 中，并由测试强制执行：

1. **交给 SDK 的是 Mojang 的官方 URL**，绝不是镜像 URL。选择镜像
   是 SDK 的职责，由 `info["ns-mirrors"]` 驱动。
2. **在下载某个游戏版本的任何文件之前，先通过 SDK 请求该版本的
   `<version>.json` 和 `<asset_index>.json`。** 正是这两个文件触发大型版本种子的获取与展开，从而使得来自同一种子的众多小文件能够被解析。

## 目录结构

| 路径 | 内容 |
| --- | --- |
| `include/nodestone/` | 公共头文件：`client.h`（C++）、`types.h`、`c_api.h`（C ABI）、`export.h`（版本宏来自构建时生成的 `nodestone_version.h`） |
| `src/` | 实现；`internal.h` 是各翻译单元之间的私有契约 |
| `bindings/java/` | Java API + JNI 胶水代码，打包为 `nodestone-sdk.jar` |
| `bindings/dotnet/` | 基于 C ABI 的 `netstandard2.0` 托管库，外加一个 `net8.0` 冒烟控制台程序 |
| `tests/` | 白盒单元测试，以及一套运行本地清单源和镜像的端到端测试 |
| `cmake/` | 构建脚本、`libtorrent-ns.lock`（构建用的 fork 提交号）；`fork-pending/` 装待合入 fork 的补丁（现在为空），由 `scripts/fetch-libtorrent.sh` apply 并记入 `native.json` |
| `docs/` | 构建说明、libtorrent 补丁理由、启动器集成、C API 参考、版本迭代手册 |

## libtorrent 补丁

SDK 通过 **libtorrent** 使用 BitTorrent v2，但原版 libtorrent 并不知道
`info["ns-schemes"]` / `info["ns-mirrors"]`，而且它会在每个 Web 种子请求路径前
加上 `info["name"]`。这两点对 Nodestone 来说都是错的：文件的
Web 种子 URL 必须是 `<scheme><host>/<escaped-subpath>` 或
`<mirror-prefix>/<escaped-subpath>`，并跳过种子名称。

这些扩展由 **libtorrent 的 fork**
[`NodeStoneDev/libtorrent-ns`](https://github.com/NodeStoneDev/libtorrent-ns)
（`NS` 分支）提供，相对上游 `ed67c9f96` 改动 12 个源码文件、插入 690 行、删除
34 行：五个文件是 Web 种子路径拼接（含 `have_files` 掩码那个静默降级缺陷的
修复），四个实现 `ns_source_filter` 与 `ns_no_proxy` 两个选项（匹配器在
`aux_/parse_url.hpp` + `src/parse_url.cpp`），两个把代理判定接到 Web 种子连接上
（`aux_/web_connection_base.hpp` + `src/web_connection_base.cpp`），一个是
Windows 上的 TLS 证书库语义修正（`src/session_impl.cpp`，+30/−4），外加
`CMakeLists.txt`/`Jamfile` 的 Asio 线程后端修正；另有 fork 自己的 CI 与 1021 行
回归测试，不进入 SDK 构建。它刻意
保持增量式：解析器记录两个额外的键，种子为每个（主机，scheme/镜像）注入一个
临时 Web 种子并附带每文件路径映射，Web 对等连接使用该映射而非默认路径。原版
种子的行为不发生任何改变。

SDK 仓库里**不再保存补丁文件的副本**——它曾与 fork 双向漂移（缺少
`ns_source_filter`，因此拿它打出来的树编译不过 SDK；反过来又多了一段 fork 里
没有的 `SSL_CTX_get_cert_store()` 修正），已删除。唯一构建输入就是 fork，使用的
提交号记在 `cmake/libtorrent-ns.lock`。

`cmake/fork-pending/` 装**尚未合入 fork** 的修复，是**显式的构建输入**：由
`scripts/fetch-libtorrent.sh` 在取完 pin 的提交后按序 apply，失败即 die，补丁名与
sha256 记进 `native.json` 的 `fork_pending_patches`。**这个目录现在是空的**——
三份历史补丁都已随修复进入 fork 而删除：回归测试在 ABI 2 下编译不过
（`405eed1a8`）、TLS 证书 store 被替换（`7e53019e7`）、`have_files` 静默降级
（`f61b2fbf0`）。CA bundle 环境变量循环那条则是 `ebe7ef592` 直接删代码，因为它
唯一的数据来源已在 SDK 0.3.0 里消失。详见
[`cmake/fork-pending/README.md`](cmake/fork-pending/README.md) 与
[`docs/libtorrent-patch.md`](docs/libtorrent-patch.md) 的「已知限制」。

完整演练见 [`docs/libtorrent-patch.md`](docs/libtorrent-patch.md)，构建步骤见
[`docs/building.md`](docs/building.md) 第 1 节。

> 用原版 libtorrent，SDK 根本编译不过：`src/torrent_engine.cpp` 无条件调用
> `torrent_info::ns_file_paths()` / `ns_schemes()` 并设置
> `settings_pack::ns_source_filter`。所以配置阶段探测到缺失这些接口的头文件
> 会直接**报错终止**，并说明怎么拿到 fork 的正确构建。

## 快速开始（C++）

```cpp
#include <nodestone/client.h>

using namespace nodestone;

auto provider = Provider::minecraft();               // 命名空间 + 源 + 公钥
auto client = Client::create(provider,
                             "C:/launcher/.nodestone-cache",   // 缓存目录
                             "C:/launcher/game");              // 下载目录

client->refreshManifest();                            // 校验并缓存 latest.json

// 始终先请求版本清单和资源索引：它们会展开
// 大型版本种子。
std::string version_json = client->getFile(version_json_url);
std::string asset_index  = client->getFile(asset_index_url);

// 然后批量处理其余所有内容。
BatchResult result = client->fetchFiles({
    "https://piston-data.mojang.com/v1/objects/....jar",
    "https://libraries.minecraft.net/com/mojang/logging/1.1.1/logging-1.1.1.jar",
    /* ... */
});

for (auto const& [nsfid, file] : result.files)
    std::printf("%s -> %s\n", file.orig_url.c_str(), file.local_path.c_str());
for (auto const& [nsfid, code] : result.failures)
    std::fprintf(stderr, "%s failed: %s\n", nsfid.c_str(), error_code_name(code));
```

`getFile()` 回答“这个文件会存放在哪里？”——它解析 URL，在尚未发生的情况下
获取并展开所属种子，并返回路径而不下载文件本身。使用 `getFiles()` 映射
资源索引，然后使用 `downloadFiles()`（或 `fetchFiles()`）仅获取缺失的内容。
分步启动器演练见
[`docs/launcher-integration.md`](docs/launcher-integration.md)。

### 做种

同一个客户端也能反过来做种：把磁盘上已有的载荷校验后对外提供服务（BT v2，
经 DHT / PEX / `extra_trackers`）。`content_path` 直接指向载荷本身——单文件种子
指向那个文件，多文件种子指向 payload 根目录，因此由本 SDK 按文件重命名布局的
目录也能重新做种。守护进程用 `serviceSeed()` 循环推进，避免任何单次调用无限阻塞。

```cpp
std::string hash = client->seedTorrent("minecraft-1.21-full.torrent",
                                       /*save_path=*/{}, "/data/minecraft-1.21-full");
for (;;) {
    SeedStatus st = client->serviceSeed(hash, 1000);
    if (st.state == "seeding") break;   // 已校验通过并在对外做种
}
// pauseSeed / resumeSeed / stopSeed 控制生命周期
```

## 快速开始（C）

```c
#include <nodestone/c_api.h>

NodestoneProvider provider = {
    .namespace_id  = "minecraft",
    .urls          = (const char*[]){ "https://compass.nodestone.asxz.one" },
    .url_count     = 1,
    .minisign_keys = (const char*[]){ "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk" },
    .key_count     = 1,
};

NodestoneOptions options;
nodestone_options_init(&options);

NodestoneError error;
NodestoneClient* client = nodestone_client_create(&provider, cache_dir, download_dir,
                                                  &options, &error);
if (!client) { /* 检查 error.code / error.message */ }
```

每个入口点在成功时返回 `0` 或一个 `NS_ERROR_*` 代码，并在失败时填充
`NodestoneError`。库返回的字符串通过
`nodestone_string_free()` 释放。见 [`docs/c-api.md`](docs/c-api.md)。

## Java 和 .NET

两个绑定都镜像 C++ API 形态，并从同一 CMake 树构建：

```bash
# Java：在 nodestone-sdk.jar 旁生成 nodestone_jni.dll（或 .so）
cmake --build <build> --target nodestone_jni jar

# .NET：生成 Nodestone.Sdk.dll（netstandard2.0）
cmake --build <build> --target nodestone_dotnet
```

两者都附带冒烟测试，在不触及网络的情况下演练原生库。每个绑定有两个：一个是基础的
（创建/关闭客户端），另一个 `SeedingSmokeTest` / `Nodestone.Sdk.SeedingSmoke` 用
`bindings/test-fixtures/seeding/` 里已落盘的载荷跑完整的做种链路（校验 → seeding →
暂停 → 恢复 → 停止）。四个都由 CTest 注册：

```bash
cmake --build <build> --target nodestone_java_test_classes nodestone_dotnet_smoke nodestone_dotnet_seeding_smoke
ctest --test-dir <build> -R "nodestone.java|nodestone.dotnet" --output-on-failure
```

单独跑时：

```bash
cmake --build <build> --target nodestone_dotnet_smoke && ./Nodestone.Sdk.Smoke.exe
java -Dnodestone.jni.path=<build>/bindings/java/nodestone_jni.dll \
     -cp <classes> io.nodestone.sdk.SmokeTest
```

见 [`bindings/java/README.md`](bindings/java/README.md) 和
[`bindings/dotnet/README.md`](bindings/dotnet/README.md)。

## 构建

完整说明——包括如何从 fork 构建 libtorrent——见
[`docs/building.md`](docs/building.md)。在 Windows/MSYS2 上的简版说明：

```bash
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DNODESTONE_LIBTORRENT_ROOT=C:/build/lt-ns \
  -DNODESTONE_LIBTORRENT_LIBRARY=C:/build/lt-ns/libtorrent-rasterbar.dll.a \
  -DNODESTONE_LIBTORRENT_INCLUDE_DIR=D:/path/to/libtorrent-ns/include \
  -DCMAKE_PREFIX_PATH=C:/msys64/ucrt64 -DOPENSSL_ROOT_DIR=C:/msys64/ucrt64
cmake --build build
ctest --test-dir build --output-on-failure
```

这里的 `lt-ns` 指从 fork 构建出来的那棵树（[`docs/building.md`](docs/building.md)
第 1 节）。指向原版 libtorrent 会在配置阶段直接报错终止，那不是可以用参数
绕过的警告。

发版包用的是**自包含**配置，`bin/` 下只有一个 `nodestone.dll`：

```bash
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DNODESTONE_LIBTORRENT_ROOT=C:/build/lt-ns \
  -DNODESTONE_LIBTORRENT_LIBRARY=C:/build/lt-ns/libtorrent-rasterbar.a \
  -DNODESTONE_LIBTORRENT_INCLUDE_DIR=D:/path/to/libtorrent-ns/include \
  -DNODESTONE_SELF_CONTAINED=ON -DNODESTONE_TRIM_LIBTORRENT=ON \
  -DNODESTONE_LTO=ON \
  -DSQLite3_LIBRARY=... -DSQLite3_INCLUDE_DIR=... \
  -DCMAKE_PREFIX_PATH=C:/msys64/ucrt64 -DOPENSSL_ROOT_DIR=C:/msys64/ucrt64
```

libtorrent 必须用同一套特性开关编成**静态归档**，否则类布局不一致；
`NODESTONE_LTO` 同理，libtorrent 那边要同时传
`-DCMAKE_INTERPROCEDURAL_OPTIMIZATION=ON`，只开一边根本链接不过去（libtorrent
内联进非 LTO 的编译单元会让 Boost.Asio 的 `keyword_tss_ptr<...>::value_`
出现两个定义）。三个 option 的含义与配套的 libtorrent 配置见
[`docs/release-playbook.md`](docs/release-playbook.md)。

## 测试

* `nodestone_unit_tests` —— 白盒用例，覆盖 URL 规范化（NCP-URL）、base64、
  SHA-256、minisign 解析（含 v0.11 的 `ED` 与键号约束）、清单校验、SQLite 缓存、
  `Content-Encoding` 解码和引擎侧代理设置。
* `nodestone_e2e_tests` —— 端到端用例，在回环地址上搭建**真实的 HTTP 源、
  镜像、转发代理和一个 Tracker**，构建已签名的 v2 种子，并驱动公共 API：
  清单校验、篡改拒绝、回滚拒绝、通过 Web 种子进行镜像路由下载、显式
  `target_path` 放置、进度与取消、原始文件交付、完整性失败、gzip 响应体、
  经代理与 `no_proxy` 绕行的下载、两个客户端之间的做种传输，以及缓存清理。

端到端套件断言：文件树主机是选择服务器的依据，且种子名称永远不会出现在
Web 种子请求路径中——即 fork 的扩展确实在发挥作用。

## 版本迭代

三个仓库（libtorrent-ns → 本 SDK → NodeStoneClient）如何串起来、每一步在哪验证、
版本号写在哪里、发版后核对什么，见
[`docs/release-playbook.md`](docs/release-playbook.md)。

## 许可证

Apache-2.0。见 [`LICENSE`](LICENSE)。