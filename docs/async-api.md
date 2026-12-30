# 异步任务（C ABI）

`nodestone_job_*` 在一个后台线程上执行一份操作 JSON 信封。它是各语言绑定做异步的 C ABI 基础；同步的 `nodestone_client_call` 保持不变，仍然可用。

## 函数

| 函数 | 作用 |
| --- | --- |
| `nodestone_job_submit(client, op_json, progress_cb, log_cb, user, cancel, out_job, error_json)` | 校验并启动操作，立刻返回一个任务句柄 |
| `nodestone_job_wait(job, timeout_ms, out_json)` | 等待（`0` 为轮询，`UINT32_MAX` 为一直阻塞）；运行中返回 `NODESTONE_JOB_WAIT_TIMEOUT (-1)`，否则返回结果码并写出结果或错误 JSON |
| `nodestone_job_is_done(job)` | 完成返回 1，运行中返回 0 |
| `nodestone_job_cancel(job)` | 请求取消，效果等同于取消传入的 `nodestone_cancel` |
| `nodestone_job_free(job)` | 若仍在运行则先取消，等工作线程退出，再释放句柄 |

## 示例

```c
nodestone_cancel *cancel = nodestone_cancel_new();
nodestone_job *job = NULL;
char *err = NULL;
job = nodestone_job_submit(client,
    "{\"op\":\"refresh_manifest\",\"args\":{}}",
    NULL, NULL, NULL, cancel, &job, &err);
if (!job) { /* 检查 err 里的 JSON，用 nodestone_string_free 释放 */ }

char *out = NULL;
for (;;) {
    int rc = nodestone_job_wait(job, 200, &out);
    if (rc == NODESTONE_JOB_WAIT_TIMEOUT) continue;   /* 仍在运行 */
    /* rc == 0 表示成功；非 0 为错误码，out 里是对应的 JSON */
    nodestone_string_free(out);
    break;
}
nodestone_job_free(job);
nodestone_cancel_free(cancel);
```

## 语义与生命周期

- 输入的 `op_json` 在 `submit` 返回前已经复制，调用方可以随即释放。
- `progress_cb`、`log_cb` 和 `user` 会保留到任务结束。在 `nodestone_job_wait` 报告完成或 `nodestone_job_free` 返回之前，要保证它们有效。回调在工作线程上执行，任务完成后不会再调用，`nodestone_job_free` 返回之后也不会。
- `cancel` 在提交时被克隆，调用方可以自行释放或取消它。`nodestone_job_cancel` 取消的是同一个令牌。
- 结果遵循 `nodestone_client_call` 的语义：同样的操作信封、进度帧、错误 JSON 结构和修订号字段。
- `nodestone_job_wait` 可以反复调用，它不会释放任务。
- `nodestone_job_free` 会一直阻塞到工作线程停止（先请求取消），所以它返回之后不会再有任何回调到来。不要在任务自己的回调或线程里调用它。
- 任务在内部持有客户端状态的引用，所以任务运行期间关闭客户端是安全的；但任务仍然要等到自己完成或调用 `nodestone_job_free`，句柄才会释放。
- 传入一个已经取消的 `nodestone_cancel`，任务会直接以 `Cancelled (33)` 失败，不执行任何工作。

## 各语言绑定

- .NET 在 `NodestoneClient` 上为刷新、文件解析、下载、抓取和做种生命周期操作提供了 `Task`/`Task<T>` 封装（`RefreshManifestAsync`、`GetFileAsync`、`GetFilesAsync`、`DownloadFilesAsync`、`FetchFilesAsync`、`SeedTorrentAsync`、`SeedDownloadedAsync`、`PlanSeedAsync`、`SeedStatusAsync`、`SeedStateAsync`、`PauseSeedAsync`、`ResumeSeedAsync`、`StopSeedAsync`、`ServiceSeedAsync`、`SeedVersionAsync`）。每一个都在线程池线程上运行对应的同步调用，任务以同样的结果或异常结束。`CancellationFlag` 会取消原生操作；`CancellationToken` 只是阻止排队中的操作开始执行。
- Java 在 `NodestoneClient` 上为同一批操作提供了 `CompletableFuture` 封装（`refreshManifestAsync`、`getFileAsync`、`getFilesAsync`、`downloadFilesAsync`、`fetchFilesAsync`、`seedTorrentAsync`、`seedDownloadedAsync`、`planSeedAsync`、`seedStatusAsync`、`seedStateAsync`、`pauseSeedAsync`、`resumeSeedAsync`、`stopSeedAsync`、`seedVersionAsync`）。任务以同步方法抛出的同一个 `NodestoneException` 异常结束。传给异步方法的进度监听器在工作线程上运行。
- `nodestone-core` 提供不依赖任何异步运行时的 future 封装：`spawn_blocking`、`open_async`、`AsyncTask`，以及接受 `&Arc<Client>` 的 `Client::*_async` 方法（刷新、取文件、下载与抓取、做种的启动、状态、暂停、恢复、停止，plan、seed_version、service，以及 `download_files_async_with_progress`）。它们在一个专用的后台线程上执行阻塞的核心调用，可以在任何执行器上等待；需要特定异步运行时的 Rust 调用方，可以直接包装同样的 `*_async` 方法。下载与抓取的异步方法接受 `Option<CancelHandle>`：传入已取消的句柄时任务以 `ErrorCode::Cancelled` 结束，取消后 `AsyncTask` 的结果同样是 `Err(Error)`；错误对象上的 `retryable` 与 `is_transient()` 用于判断是否重试，`BatchItem::Failure` 按错误码判断。
- C ABI 的 `nodestone_job_*` 函数仍然是最低层的异步接口，供需要显式轮询、带超时的等待或工作线程取消的绑定或自定义集成使用。
