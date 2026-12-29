# 客户端接入指南

本文面向直接接入 Nodestone C ABI 0 的开发者，说明如何引入动态库 `nodestone`、打开与关闭客户端、处理操作信封、错误、回调与取消，并给出可运行的 C 示例及 Java、.NET 绑定的最短示例。操作名、字段、错误码、限制与取消语义的完整定义见 [c-api-v0.md](c-api-v0.md)，内部结构见 [architecture.md](architecture.md)，构建与测试见 [testing.md](testing.md) 与 [README](<../README.md>)。本文是入门与约定，字段有疑问时以参考文档和 [nodestone.h](<../include/nodestone/nodestone.h>) 为准。

## 1. 集成方式

公开头文件为 `include/nodestone/nodestone.h`，实现位于动态库 `nodestone`。程序先包含头文件再链接该库，运行时必须能找到动态库及其依赖。

| 平台 | 动态库 | 链接方式 |
| --- | --- | --- |
| Windows | `nodestone.dll`、MinGW/clang 导入库 `libnodestone.dll.a` 与 MSVC 导入库 `nodestone.lib` | 按工具链链接对应导入库，运行时把库目录加入 `PATH` |
| Linux | `libnodestone.so.0` 与符号链接 `libnodestone.so` | `-lnodestone`，必要时设置 `LD_LIBRARY_PATH` |
| macOS | `libnodestone.0.dylib` 与符号链接 `libnodestone.dylib` | `-lnodestone`，必要时设置 `DYLD_LIBRARY_PATH` |

```bash
cargo build -p nodestone-capi
cc -std=c11 -Wall -Wextra app.c -Iinclude -Ltarget/debug -lnodestone -o app
```

头文件定义 `NODESTONE_ABI_VERSION` 为 `0`、`NODESTONE_MAX_JSON_BYTES` 为 `16777216`。启动时用 `nodestone_abi_version()` 核对版本，再用 `nodestone_version()`、`nodestone_ncp_version()` 与 `nodestone_libtorrent_version()` 读取版本信息；这些函数返回静态字符串，不得释放。

## 2. 打开客户端

`nodestone_client_open()` 接收配置 JSON，成功返回不透明句柄，失败返回 `NULL` 并在可选的 `error_json` 中写入错误对象。`cache_dir` 保存缓存、数据库与种子文件，`download_dir` 是未指定目标路径时的默认下载目录，两者都必须是非空字符串。`providers` 不能为空，每个提供方的 `namespace` 在配置内唯一，`urls` 是清单源地址列表，`keys` 是 Base64 minisign 公钥列表且至少一个；可选的 `allow_legacy_signatures` 默认为 `false`。`options` 可省略，省略等价于默认值，选项字段与默认值见 [c-api-v0.md](c-api-v0.md)。

```json
{
  "cache_dir": "C:/nodestone/cache",
  "download_dir": "C:/nodestone/downloads",
  "providers": [
    {
      "namespace": "minecraft",
      "urls": ["https://compass.nodest.one"],
      "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]
    }
  ]
}
```

打开客户端不要求网络可达：核心会加载并校验本地已缓存的清单，刷新由后续的 `refresh_manifest` 触发。配置中的未知字段会被拒绝，路径以 UTF-8 字符串传递，Windows 反斜杠需要在 JSON 中转义，示例统一使用正斜杠。

## 3. 操作信封与结果

打开之后，功能都通过 `nodestone_client_call()` 发送操作信封来执行。信封用 `op` 指定操作名，`args` 放参数，两者之外可以有可选的 `schema_version`；它出现时必须是 `1`。`args` 可以省略或写成 `null`，都等价于 `{}`；操作名长度为 1 到 128 字节，配置、参数与选项对象都拒绝未知字段。例如 `{"schema_version": 1, "op": "local_revision", "args": {}}` 是合法的信封。每次调用都必须提供非空的 `out_json`，无论成功还是失败，返回前都会把一段由库分配的 JSON 写入 `*out_json`。成功时函数返回 `0`，结果形如 `{"revision": 42}`；失败时返回非零错误码，`*out_json` 中是错误对象：

```json
{
  "code": 20,
  "code_name": "NotFound",
  "message": "the URL is not covered by the manifest",
  "phase": "parse",
  "orig_url": "https://example.invalid/missing.jar",
  "retryable": false,
  "local_revision": 42
}
```

`phase` 取值为 `parse`、`http`、`io`、`engine`、`verify`、`unknown` 之一；`local_revision` 在不可用时为 `-1`。常见错误码如下，完整列表以 [c-api-v0.md](c-api-v0.md) 为准；`nodestone_error_code_name()` 可把数字转换为符号名，未知数值返回 `"Unknown"`。

| 数值 | 符号名 | 含义 |
| --- | --- | --- |
| 1 | `InvalidArgument` | 参数、JSON 或选项非法 |
| 2 | `NotInitialised` | 句柄为空或客户端已关闭 |
| 10 | `SourceUnreachable` | 清单源或下载源不可达 |
| 11 | `ManifestRejected` | 清单格式或签名被拒绝 |
| 20 | `NotFound` | 条目不在清单中 |
| 30 | `TorrentUnavailable` | 种子不在会话中或元数据不可得 |
| 33 | `Cancelled` | 操作被取消 |
| 43 | `UploadDisabled` | 当前网络或策略禁止上传 |
| 99 | `InternalError` | 内部错误，包括边界处捕获的 panic |

批量下载有特殊约定：只要核心产生批量结果，函数就返回 `0`，个别条目的失败放在结果数组的 `BatchItem` 中；只有整个操作失败才返回非零错误码。`get_file` 与 `get_files` 只解析本地路径，不会下载文件负载；`get_torrent` 与 `get_torrent_for_url` 对种子交付只解析元数据，对直链交付会取得并校验文件后返回 `local_path`。

## 4. 字符串所有权、回调、取消与并发

通过 `char **` 返回的字符串都必须用 `nodestone_string_free()` 释放且只释放一次，不得使用 `free()`；输入字符串只在调用期间借用，返回后库不再持有其指针；静态函数返回的字符串不得释放。回调收到的 JSON 只在回调执行期间有效，需要保留的数据要自行复制。

进度回调与单次调用的 `log_cb` 都在调用 `nodestone_client_call()` 的线程上同步执行，调用返回后不再触发。只有 `download_files`、`fetch_files` 与 `service_seed` 会产生进度事件，其余操作即使传入回调也不会触发。带进度的操作保证最后一帧带有 `"terminal": true`，包括出错、取消与提前校验失败；终态帧的 `item_index` 与 `current_nsfid` 为 `null`。日志对象包含 `level`、`level_name` 与 `message`；单次 `log_cb` 可为 `NULL`，此时日志仍会送到已注册的持久回调。

需要跨调用或后台线程收日志时，用 `nodestone_client_set_log_callback()` 注册持久回调，它保留到被替换、以 `NULL` 清除或客户端关闭。持久回调可能在任意线程执行，`user` 必须保持有效到注册结束；它不持内部锁调用，可重入注册、取消或关闭，但阻塞回调会阻塞触发线程。注册、替换、清除与关闭都会等待旧回调在其他线程上的在飞调用返回；`nodestone_client_close()` 返回后不再触发该客户端的任何日志回调。同一事件会分别投递一次给单次 `log_cb` 与持久回调，不会重复。

取消使用由 `nodestone_cancel_new()` 创建的独立句柄，传 `NULL` 表示不取消。标志可在其他线程或进度回调中调用 `nodestone_cancel_cancel()` 设置；传入已取消句柄时，核心会在执行前返回 `Cancelled`（33）。回调中可以调用取消或 `nodestone_client_close()`，耗时较长的回调会阻塞当前操作。

客户端句柄可在多线程并发使用，但不能在一线程仍使用指针时从另一线程释放它；内部引用计数保证另一线程关闭句柄时进行中的调用仍然安全。`nodestone_client_close()` 幂等，传入 `NULL` 无操作，返回后不得再解引用该指针。若要确保所有调用结束，应先停止派发新调用，再等待工作线程退出并关闭。

## 5. 完整 C 示例

下面的示例打开客户端后依次执行 `local_revision`、`refresh_manifest`、`get_file` 与 `download_files`，最后关闭客户端；所有返回字符串都调用 `nodestone_string_free()`，打开失败的错误也会释放。

```c
#include <nodestone/nodestone.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void on_progress(void *user, const char *progress_json) {
    (void)user;
    if (strstr(progress_json, "\"terminal\":true") != NULL)
        printf("progress: %s\n", progress_json);
}

static int run_op(nodestone_client *client, const char *op_json) {
    char *out = NULL;
    int32_t rc = nodestone_client_call(client, op_json, on_progress, NULL, NULL, NULL, &out);
    if (rc != 0) {
        fprintf(stderr, "operation failed (%d): %s\n", (int)rc, out != NULL ? out : "(null)");
        nodestone_string_free(out);
        return 1;
    }
    printf("ok: %s\n", out);
    nodestone_string_free(out);
    return 0;
}

int main(void) {
    const char *config =
        "{\"cache_dir\":\"C:/nodestone/cache\","
        "\"download_dir\":\"C:/nodestone/downloads\","
        "\"providers\":[{\"namespace\":\"minecraft\","
        "\"urls\":[\"https://compass.nodest.one\"],"
        "\"keys\":[\"RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk\"]}]}";
    char *error_json = NULL;
    nodestone_client *client = nodestone_client_open(config, &error_json);
    if (client == NULL) {
        fprintf(stderr, "open failed: %s\n", error_json != NULL ? error_json : "(no detail)");
        nodestone_string_free(error_json);
        return 1;
    }
    nodestone_string_free(error_json); /* 成功时为 NULL，释放是空操作 */

    const char *url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
    char op[1024];
    int failed = run_op(client, "{\"op\":\"local_revision\",\"args\":{}}");
    if (!failed)
        failed = run_op(client, "{\"op\":\"refresh_manifest\",\"args\":{}}");
    if (!failed) {
        snprintf(op, sizeof op, "{\"op\":\"get_file\",\"args\":{\"nsfid_or_url\":\"%s\"}}", url);
        failed = run_op(client, op);
    }
    if (!failed) {
        snprintf(op, sizeof op,
                 "{\"op\":\"download_files\",\"args\":{\"requests\":[{"
                 "\"nsfid_or_url\":\"%s\","
                 "\"target_path\":\"C:/nodestone/downloads/version_manifest_v2.json\"}]}}}",
                 url);
        failed = run_op(client, op);
    }
    nodestone_client_close(client);
    return failed;
}
```

示例中的 URL 只是演示，实际使用时换成清单覆盖的文件地址，并确保目标路径位于有写权限的位置；更小的可编译调用见 [smoke.c](<../c/tests/smoke.c>)。

## 6. Java 与 .NET 最短示例

Java 绑定 `io.nodestone.sdk` 与 .NET 绑定 `Nodestone` 都是 C ABI 的薄封装，负责拼装 JSON 与解码结果。下面只保留打开客户端、解析路径、下载一个文件、关闭客户端的最短路径；完整 API 见 [Java 绑定说明](<../bindings/java/README.md>) 与 [.NET 绑定说明](<../bindings/dotnet/README.md>)。

```java
import io.nodestone.sdk.*;
import java.nio.file.Paths;
import java.util.List;

Provider provider = Provider.minecraft();
try (NodestoneClient client = NodestoneClient.create(
        provider, Paths.get("./cache"), Paths.get("./downloads"))) {
    String localPath = client.getFile("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
    BatchResult batch = client.downloadFiles(List.of(FileRequest.to(
            "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json", localPath)));
    System.out.println(batch.files().get(0).localPath());
}
```

```csharp
using System;
using Nodestone;

var provider = Provider.Minecraft();
using var client = NodestoneClient.Create(provider, "./cache", "./downloads");
string localPath = client.GetFile("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
BatchResult batch = client.DownloadFiles(
    new[] { new FileRequest("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json", localPath) });
Console.WriteLine(batch.Files[0].LocalPath);
```

Java 的 `Provider.minecraft()` 与 .NET 的 `Provider.Minecraft()` 使用内置的官方清单源与公钥。两个绑定都把单次操作失败转换为各自的异常类型，批量调用的逐项失败保留在结果对象中而不抛异常；进度监听器返回 `false` 或者请求取消时，调用以 `Cancelled` 结束，终态回调仍会出现。

## 7. 常见接入步骤与文档分工

典型顺序是：取得动态库与头文件并核对 ABI；准备可写目录与 Provider 后打开客户端；先读本地修订号，再在后台线程刷新清单；用 `get_file` 只解析路径、用 `download_files` 或 `fetch_files` 下载字节并检查批量结果；退出前等待工作线程结束再关闭客户端。字段与错误码以 [c-api-v0.md](c-api-v0.md) 为唯一参考，本文只覆盖接入约定与最短路径；启动器的完整流程见 [launcher-integration.md](launcher-integration.md)，做种与上传控制见 [seeding.md](seeding.md)，构建与验证命令见 [testing.md](testing.md)。
