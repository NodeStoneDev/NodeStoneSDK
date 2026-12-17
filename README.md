# Nodestone 客户端 SDK

**Nodestone 指南针协议（NCP）v0.11** 的客户端实现，面向 Minecraft：Java 版启动器。你交给它 Mojang 的**原始** URL，它按一份已签名的清单决定每个文件落在哪个 BitTorrent v2 种子里，只通过该种子的 HTTP Web 种子（源站加打包者声明的镜像）取回你要的分片，并按种子的 Merkle 树逐字节校验。

C++17 库，带稳定的 C ABI，另有 Java（JNI）与 .NET（P/Invoke）绑定。除下载外，它也能把磁盘上已有的载荷校验后作为 BT v2 种子对外做种，让客户端成为「下载即做种」的分发节点。

## 能力

- 用 Mojang 原始 URL 取任意文件，落点、镜像与校验由 SDK 决定；批量解析与下载：先映射几百条 URL，只下缺的那部分。
- 清单签名验证、防回滚、多源回退；多个 Provider（命名空间）可共存于一个客户端。
- 做种：`seedTorrent` 加入并校验，`serviceSeed` 循环推进，可暂停/恢复/停止；上传带宽与每日额度由 SDK 执行（`UploadLimits`）。
- TLS 信任锚只取操作系统信任库，发行包里没有 CA 证书。

## 快速开始（C++）

```cpp
#include <nodestone/client.h>
#include <filesystem>

using namespace nodestone;

int main() {
    auto client = Client::create(Provider::minecraft(),
                                 "/path/to/cache",    // 缓存，<cache>/.nodestone/
                                 "/path/to/game");    // 文件落点
    try {
        // 一次清单刷新；查找未命中时 SDK 也会按需刷新。
        client->refreshManifest();

        // 先取清单本身；这个固定地址是真实的。
        client->getFile("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");

        // 其余地址由启动器从清单解析：版本 json 是 versions[i].url，资源索引是
        // 版本 json 的 assetIndex.url，形如 /v1/packages/<sha1>/<id>.json
        std::string version_json_url = "https://piston-meta.mojang.com/v1/packages/<sha1>/1.21.4.json";
        std::string asset_index_url = "https://piston-meta.mojang.com/v1/packages/<sha1>/<asset_index_id>.json";
        std::string client_jar_url = "https://piston-meta.mojang.com/v1/packages/<sha1>/client.jar";

        // 必须先请求这两个，才会展开该版本的种子。
        client->getFile(version_json_url);
        client->getFile(asset_index_url);

        // 直接交给 fetchFiles：SDK 会按清单、哈希与元数据校验缺失或损坏的文件。
        BatchResult got = client->fetchFiles({version_json_url, client_jar_url});
        client->shutdown();
    } catch (Error const& e) {
        // e.code() 用来分支，e.message() 只写日志。
        return static_cast<int>(e.code());
    }
}
```

## 快速开始（C）

```c
#include <nodestone/c_api.h>

NodestoneProvider provider = {
    .namespace_id  = "minecraft",
    .urls          = (const char*[]){ "https://compass.nodest.one" },
    .url_count     = 1,
    .minisign_keys = (const char*[]){ "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk" },
    .key_count     = 1,
};

NodestoneOptions options;
nodestone_options_init(&options);

NodestoneError error;
NodestoneClient* client = nodestone_client_create(&provider, "/path/to/cache",
                                                  "/path/to/game", &options, &error);
if (!client) { /* 看 error.code 与 error.message */ }
```

每个入口点返回 `0` 或一个 `NS_ERROR_*` 码，失败时填充 `NodestoneError`；返回的字符串用 `nodestone_string_free()` 释放。

## 语言绑定

| 绑定 | 产物 | 入口 |
| --- | --- | --- |
| Java | `nodestone_jni` 原生库 + `nodestone-sdk.jar` | [`bindings/java/README.md`](bindings/java/README.md) |
| .NET | `Nodestone.Sdk.dll`（netstandard2.0） | [`bindings/dotnet/README.md`](bindings/dotnet/README.md) |

## 文档

| 文档 | 读者 |
| --- | --- |
| [`docs/README.md`](docs/README.md) | 全部文档的索引，按角色选入口 |
| [`docs/launcher-integration.md`](docs/launcher-integration.md) | 启动器开发者：从常量到首次下载 |
| [`docs/c-api.md`](docs/c-api.md) | C ABI 参考与错误码全表 |
| [`docs/seeding.md`](docs/seeding.md) | 做种契约与 `content_path` 语义 |
| [`docs/building.md`](docs/building.md) | 从源码构建、跑测试 |
| [`docs/design/`](docs/design/) | 维护者：清单、Web 种子、HTTP 栈等设计细节 |

## 平台

| 平台 | 预编译原生包 | 说明 |
| --- | --- | --- |
| Windows x64 | `nodestone-native-windows-x64.zip` | MSYS2 UCRT64（GCC），自包含 `nodestone.dll` |
| Windows arm64 | `nodestone-native-windows-arm64.zip` | MSYS2 CLANGARM64（Clang），自包含 `nodestone.dll` |
| Linux x64 | `nodestone-native-linux-x64.tar.gz` | glibc 2.35 基线（`ubuntu-22.04`），`libnodestone.so` |
| Linux arm64 | `nodestone-native-linux-arm64.tar.gz` | glibc 2.35 基线（`ubuntu-22.04`），`libnodestone.so` |
| macOS universal2 | `nodestone-native-macos-universal2.tar.gz` | x86_64 + arm64 单文件 `libnodestone.dylib`，最低 macOS 11.0；仅 ad-hoc 签名，不使用 Developer ID、未公证 |

原生包由 `native-v*` tag 触发的 `native-release.yml` 一体构建；源码构建在 macOS 上同样可行，步骤见 [`docs/building.md`](docs/building.md)。

## 构建与测试

```bash
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build
ctest --test-dir build --output-on-failure
```

依赖、libtorrent fork 的取用与各平台注意事项见 [`docs/building.md`](docs/building.md)。

## 许可证

见 [`LICENSE`](LICENSE)。
