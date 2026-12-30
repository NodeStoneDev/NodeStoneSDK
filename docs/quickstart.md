# 五分钟快速开始

这一页给四种用法的最小示例：Rust、Java、.NET 和 C ABI，都只做一件事：下载 Mojang 的版本清单文件。跑通之后换成自己的文件列表就行。完整接口、调用顺序与默认值见[启动器接入指南](launcher-integration.md)。

## 准备

1. **一份发行件**。两种来源二选一：

   - **Rust**：用 crates.io 上的源码包，`cargo add nodestone-core`（引擎垫片 `nodestone-engine` 会作为依赖一并拉取）。crate 只含源码：已发布的 0.5.3 需要按 [nodestone-engine](https://crates.io/crates/nodestone-engine) 的说明自行准备 libtorrent-ns、Boost 与 OpenSSL；仓库 main 起改由 `libtorrent-ns-sys` 从 crates.io 取预编译原生包，只需支持 C++17 的编译器（Windows 限 GNU/gnullvm 工具链），随下一个版本发布。
   - **C ABI、Java、.NET**：到 [NodeStoneSDK 的 Releases](https://github.com/NodeStoneDev/NodeStoneSDK/releases) 下载对应平台的压缩包，每种用法的包名如下。

     | 用法 | 包名 |
     | --- | --- |
     | C ABI | `nodestone-sdk-native-<版本>-<平台>` |
     | Java | `nodestone-sdk-java-<版本>-<平台>`，含 `nodestone-sdk-<版本>.jar`、JNI 库和核心动态库 |
     | .NET | `nodestone-sdk-dotnet-<版本>-<平台>`，含 `Nodestone.Sdk.dll` 和核心动态库 |

     每个包里都有头文件、JAR 或托管程序集、运行时依赖、`sha256sums.txt` 和 `native.json`（版本与文件清单）。想自己编译，看[构建指南](building.md)。

2. **两个空目录**：缓存目录放清单、种子和校验数据，下载目录放文件本身。两者分开，清理缓存时才不会误删下载好的文件。

3. **一个清单源**。不自己部署的话，用官方源：

   ```json
   {
     "namespace": "minecraft",
     "urls": ["https://compass.nodest.one"],
     "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]
   }
   ```

## 先看一份配置

Java、.NET 与 C 最终都是同一份 JSON 配置；Rust 用字段含义相同的结构体。差别只在怎么拼出来：

```json
{
  "cache_dir": "/home/you/.cache/nodestone",
  "download_dir": "/home/you/downloads",
  "providers": [
    {
      "namespace": "minecraft",
      "urls": ["https://compass.nodest.one"],
      "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]
    }
  ],
  "options": {
    "enable_peers": true,
    "enable_web_seeds": true,
    "enable_trackers": true,
    "enable_dht": true,
    "enable_lsd": true,
    "nat_traversal": "auto",
    "upload_policy": {
      "seed_on_metered": false,
      "upload_while_downloading": false,
      "detect_network_cost": true
    }
  }
}
```

`upload_while_downloading` 的出厂默认是 `true`，为的是兼容早期接入；示例里显式写 `false`，表示下载时不上传分片。这是配置 1 的 `options` 部分：配置 1 还要求启动器全程不调用任何 `seed_*`，而且这个开关不是全局上传总开关。完整要求与原因见[默认推荐配置](launcher-integration.md#配置-1只下载不上传文件分片推荐默认)。

## Rust

用 crates.io 上的 `nodestone-core`，`Config::minecraft` 自带官方清单源：

```rust
use nodestone_core::{
    BatchItem, Client, Config, FileRequest, Options, UploadPolicy,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = Config::minecraft("C:/Nodestone/cache", "C:/Nodestone/downloads");
    config.options = Options {
        enable_lsd: Some(true),
        upload_policy: UploadPolicy {
            upload_while_downloading: false,
            ..Default::default()
        },
        ..Default::default()
    };

    let client = Client::open(config)?;
    client.refresh_manifest()?;

    let requests = [FileRequest {
        nsfid_or_url: "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json".to_string(),
        target_path: None,
    }];
    let mut progress = |p: nodestone_core::Progress| {
        println!("{}/{}  {:.0}%", p.files_done, p.files_total, p.fraction() * 100.0);
    };
    let outcome = client.download_files(&requests, Some(&mut progress), None)?;

    for item in &outcome.results {
        match item {
            BatchItem::File(file) => println!("{} -> {}", file.nsfid, file.local_path),
            BatchItem::Failure(failure) => {
                println!("失败 {}: {} ({})", failure.input, failure.code_name, failure.phase)
            }
        }
    }
    Ok(())
}
```

完整的 Rust 接口见 `cargo doc -p nodestone-core --open` 生成的文档。需要异步调用时，`nodestone-core` 提供不依赖异步运行时的 `AsyncTask` 与 `Client::*_async` 封装，见[异步任务](async-api.md)的“各语言绑定”一节；不想引入异步运行时的调用方直接用上面的阻塞接口即可。

## Java

仓库里有一份等价的示例（注释为英文）在 [bindings/java/examples/MinimalDownload.java](https://github.com/NodeStoneDev/NodeStoneSDK/blob/main/bindings/java/examples/MinimalDownload.java)。

```java
import io.nodestone.sdk.*;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.List;
import java.util.Map;

public class MinimalDownload {
    public static void main(String[] args) throws Exception {
        Path cacheDir = Paths.get("cache").toAbsolutePath();
        Path downloadDir = Paths.get("downloads").toAbsolutePath();
        Files.createDirectories(cacheDir);
        Files.createDirectories(downloadDir);

        String url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

        try (NodestoneClient client = NodestoneClient.create(
                Provider.minecraft(), cacheDir, downloadDir,
                Options.builder()
                        .enableLsd(Options.TriState.ENABLED)
                        .uploadPolicy(UploadPolicy.of(false, false, true))
                        .build())) {
            BatchResult batch = client.downloadFiles(
                    List.of(FileRequest.of(url)),
                    progress -> {
                        System.out.println(progress.filesDone() + "/" + progress.filesTotal()
                                + "  " + Math.round(progress.fraction() * 100) + "%");
                        return true; // 返回 false 中止下载
                    });

            for (FileResult file : batch.files()) {
                System.out.println(file.nsfid() + " -> " + file.localPath());
            }
            for (Map.Entry<String, ErrorCode> failure : batch.failures().entrySet()) {
                System.out.println("failed " + failure.getKey() + ": " + failure.getValue());
            }
        }
    }
}
```

编译和运行（路径换成自己解压出来的位置）：

```bash
VERSION=0.5.3   # 换成解压出来的版本号
javac -encoding UTF-8 -cp "nodestone-sdk-$VERSION.jar" MinimalDownload.java
java -Dnodestone.jni.path=/path/to/libnodestone_jni.so \
     -cp "nodestone-sdk-$VERSION.jar:." MinimalDownload
```

`nodestone.jni.path` 指向 JNI 库本身；不设的话 SDK 会依次尝试 `java.library.path` 和几个常见位置。Windows 上类路径分隔符是 `;`，库文件名是 `nodestone_jni.dll`。JNI 库加载时会去找同目录下的核心动态库，所以两者放在一起。

## .NET

仓库里有一份等价的示例（注释为英文）在 [bindings/dotnet/Nodestone.Sdk.Example](https://github.com/NodeStoneDev/NodeStoneSDK/tree/main/bindings/dotnet/Nodestone.Sdk.Example)，可以直接 `dotnet run`。

自己新建一个控制台项目（`net8.0` 或更新），引用 `Nodestone.Sdk`：直接用包里的 `Nodestone.Sdk.dll`，或者引用仓库里的 `bindings/dotnet/Nodestone.Sdk/Nodestone.Sdk.csproj`。

```csharp
using System;
using System.Collections.Generic;
using System.IO;
using Nodestone;

string cacheDir = Path.Combine(Directory.GetCurrentDirectory(), "cache");
string downloadDir = Path.Combine(Directory.GetCurrentDirectory(), "downloads");
Directory.CreateDirectory(cacheDir);
Directory.CreateDirectory(downloadDir);

const string url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

using NodestoneClient client = NodestoneClient.Create(
    Provider.Minecraft(),
    cacheDir,
    downloadDir,
    new NodestoneOptions
    {
        MaxWebSeedConnections = 64,
        EnableLsd = true,
        UploadPolicy = new UploadPolicy
        {
            SeedOnMetered = false,
            UploadWhileDownloading = false,
            DetectNetworkCost = true
        }
    });

BatchResult batch = client.DownloadFiles(
    new[] { new FileRequest(url) },
    (sender, e) =>
    {
        Console.WriteLine($"{e.Progress.FilesDone}/{e.Progress.FilesTotal}  {e.Progress.Fraction:P0}");
        return true; // 返回 false 中止下载
    });

foreach (FileResult file in batch.Files)
{
    Console.WriteLine($"{file.Nsfid} -> {file.LocalPath}");
}

foreach (KeyValuePair<string, ErrorCode> failure in batch.Failures)
{
    Console.WriteLine($"failed {failure.Key}: {failure.Value}");
}

return batch.HasFailures ? 1 : 0;
```

运行前让加载器找得到原生库：把 `nodestone.dll`（Linux 是 `libnodestone.so.0`，macOS 是 `libnodestone.0.dylib`）和它依赖的 libtorrent 运行时放到输出目录，或者设置 `NATIVE_DLL_SEARCH_DIRECTORIES` / `PATH` 指向那个目录。

```bash
dotnet run
```

## C ABI

C 语言接入需要自己拼两份 JSON：客户端配置和操作。示例里的 URL 直接拼进 JSON 字符串；真实项目请用现成的 JSON 库生成。

```c
#include <nodestone/nodestone.h>
#include <stdio.h>
#include <string.h>

static void on_progress(void *user, const char *progress_json) {
    (void)user;
    if (strstr(progress_json, "\"terminal\":true") != NULL)
        fputs("last progress frame\n", stdout);
}

int main(void) {
    if (nodestone_abi_version() != NODESTONE_ABI_VERSION) {
        fprintf(stderr, "ABI mismatch\n");
        return 1;
    }
    const char *config =
        "{"
        "\"cache_dir\":\"C:/Nodestone/cache\","
        "\"download_dir\":\"C:/Nodestone/downloads\","
        "\"providers\":[{"
        "  \"namespace\":\"minecraft\","
        "  \"urls\":[\"https://compass.nodest.one\"],"
        "  \"keys\":[\"RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk\"]"
        "}],"
        "\"options\":{"
        "  \"enable_peers\":true,\"enable_web_seeds\":true,\"enable_trackers\":true,"
        "  \"enable_dht\":true,\"enable_lsd\":true,\"nat_traversal\":\"auto\","
        "  \"upload_policy\":{\"seed_on_metered\":false,"
        "                      \"upload_while_downloading\":false,"
        "                      \"detect_network_cost\":true}"
        "}"
        "}";

    char *error = NULL;
    nodestone_client *client = nodestone_client_open(config, &error);
    if (client == NULL) {
        fprintf(stderr, "open failed: %s\n", error ? error : "(no detail)");
        nodestone_string_free(error);
        return 1;
    }

    const char *op =
        "{\"op\":\"download_files\",\"args\":{\"requests\":[{"
        "\"nsfid_or_url\":\"https://piston-meta.mojang.com/mc/game/version_manifest_v2.json\""
        "}]}}";

    nodestone_cancel *cancel = nodestone_cancel_new();
    char *out = NULL;
    int32_t rc = nodestone_client_call(client, op, on_progress, NULL, NULL, cancel, &out);
    nodestone_cancel_free(cancel);

    if (rc != 0) {
        fprintf(stderr, "call failed: %s\n", out ? out : "(no detail)");
    } else {
        /* out 里有 results 数组，逐项看 ok 字段；顶层 rc 为 0 不代表每个文件都成功。 */
        puts(out);
    }

    nodestone_string_free(out);
    nodestone_client_close(client);
    return rc != 0;
}
```

```bash
cc minimal.c -I/path/to/include -L/path/to/lib -Wl,-rpath,/path/to/lib -lnodestone -o minimal
./minimal
```

Linux 上运行时靠 rpath（或 `LD_LIBRARY_PATH`）找 `libnodestone.so.0` 和同目录的 libtorrent 运行时；Windows 把 `bin/` 加进 `PATH`，macOS 同样需要设置库搜索路径。

`out` 里的 `results` 每项带 `ok`；`ok:false` 时看 `code`、`code_name`、`phase` 和 `message`。只要核心产出了批量结果，`nodestone_client_call` 就返回 0，逐项检查是调用方的责任。

## 一次下载经过哪些步骤

```text
加载动态库 → 打开客户端（配置） → 同步清单 → 发起下载 → 收进度 → 校验 → 拿结果
```

| 步骤 | 做了什么 | 失败时怎么办 |
| --- | --- | --- |
| 加载动态库 | 按平台找核心库和 JNI/托管程序集 | 检查路径和运行时依赖，`ldd`/`otool -L` 看缺什么 |
| 打开客户端 | 解析配置、建缓存目录、检查 ABI 版本 | 配置错误直接返回错误 JSON，不要重试同一份配置 |
| 同步清单 | 拉取签名清单并校验，过期自动刷新 | 网络不通可以先用旧缓存继续，见[启动器接入指南](launcher-integration.md) |
| 发起下载 | 建任务，按来源调度 HTTP 镜像、官方源和 BT | 单个文件失败不影响批次里的其他文件 |
| 收进度 | `scope:"file"` 报单项，`scope:"batch"` 报整批，最后一帧带 `terminal:true` | 进度回调里不要做耗时操作 |
| 校验 | 直链按清单哈希核对，种子按 BitTorrent v2 分块校验 | 校验失败的文件看 `files_verified` 与失败列表 |
| 拿结果 | 批量结果逐项给出本地路径、来源和错误码 | 顶层成功也要逐项看 `ok` |

**取消**：界面上的取消按钮调 `nodestone_cancel_cancel()`（Java 让进度回调返回 `false`，.NET 设 `e.Cancel = true`）。当前调用以 `Cancelled`（33）返回，已经写完的文件不会回滚。取消句柄要在调用返回后再释放。

**重试**：是否重试看错误码与错误对象里的 `retryable`（.NET 用 `NodestoneException.Retryable`；Java 绑定只暴露 `errorCode()`，按错误码判断）。网络类错误一般可重试；`StorageFailure`（40）、`DiskFull`（45）这类本地问题再试也没用。分类细节见[启动器接入指南](launcher-integration.md)。

## 接下来

- [启动器接入指南](launcher-integration.md)：调用顺序、接口选型、进度与取消、生命周期、打包与版本兼容、两种推荐配置。
- [C ABI 0 参考](c-api-v0.md)：字段级定义、错误码与并发规则。
- [做种与上传](seeding.md)：上传限额、每日额度、种子文件。

跑完示例可以到 [NodeStoneSDK 的 Issues](https://github.com/NodeStoneDev/NodeStoneSDK/issues) 反馈问题，文档里找不到的接口也欢迎提。