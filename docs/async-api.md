# Asynchronous jobs (C ABI)

`nodestone_job_*` runs one operation JSON envelope on a background thread. It
is the C ABI foundation for asynchronous bindings; the synchronous
`nodestone_client_call` remains available unchanged.

## Functions

| Function | Purpose |
| --- | --- |
| `nodestone_job_submit(client, op_json, progress_cb, log_cb, user, cancel, out_job, error_json)` | Validate and start the operation; returns a job handle immediately |
| `nodestone_job_wait(job, timeout_ms, out_json)` | Wait (`0` polls, `UINT32_MAX` blocks); returns `NODESTONE_JOB_WAIT_TIMEOUT (-1)` while running, otherwise the result code and writes result/error JSON |
| `nodestone_job_is_done(job)` | 1 when finished, 0 while running |
| `nodestone_job_cancel(job)` | Request cancellation (same as cancelling the passed `nodestone_cancel`) |
| `nodestone_job_free(job)` | Cancel if still running, wait for the worker thread, release the handle |

## Example

```c
nodestone_cancel *cancel = nodestone_cancel_new();
nodestone_job *job = NULL;
char *err = NULL;
job = nodestone_job_submit(client,
    "{\"op\":\"refresh_manifest\",\"args\":{}}",
    NULL, NULL, NULL, cancel, &job, &err);
if (!job) { /* inspect err JSON, free with nodestone_string_free */ }

char *out = NULL;
for (;;) {
    int rc = nodestone_job_wait(job, 200, &out);
    if (rc == NODESTONE_JOB_WAIT_TIMEOUT) continue;   /* still running */
    /* rc == 0 success; nonzero error code, out holds JSON */
    nodestone_string_free(out);
    break;
}
nodestone_job_free(job);
nodestone_cancel_free(cancel);
```

## Semantics and lifetimes

- Input `op_json` is copied before `submit` returns; the caller may free it.
- `progress_cb`, `log_cb` and `user` are retained until the job finishes.
  Keep them valid until `nodestone_job_wait` reports completion or
  `nodestone_job_free` returns. Callbacks run on the worker thread, never
  after completion, and never after `nodestone_job_free` returns.
- `cancel` is cloned at submission; the caller may free or cancel it
  independently. `nodestone_job_cancel` cancels the same token.
- Results follow `nodestone_client_call` semantics: the same operation
  envelope, progress frames, error JSON shape and revision field.
- `nodestone_job_wait` may be called repeatedly; it never frees the job.
- `nodestone_job_free` blocks until the worker has stopped (requesting
  cancellation first), so no callbacks can arrive after it returns. Do not
  call it from the job's own callback/thread.
- A job holds an internal reference to the client state, so closing the
  client while a job runs is safe; the job still needs its own completion or
  `nodestone_job_free` to release its handle.
- A pre-cancelled `nodestone_cancel` makes the job fail with `Cancelled (33)`
  without performing work.

## Bindings

- .NET exposes `Task`/`Task<T>` wrappers on `NodestoneClient` for refresh,
  file resolution, downloads, fetching and seed lifecycle operations
  (`RefreshManifestAsync`, `GetFileAsync`, `GetFilesAsync`,
  `DownloadFilesAsync`, `FetchFilesAsync`, `SeedTorrentAsync`,
  `SeedDownloadedAsync`, `PlanSeedAsync`, `SeedStatusAsync`, `SeedStateAsync`,
  `PauseSeedAsync`, `ResumeSeedAsync`, `StopSeedAsync`, `ServiceSeedAsync`,
  `SeedVersionAsync`). Each runs the matching synchronous call on a
  thread-pool thread; the task completes with the same result or exception.
  `CancellationFlag` cancels the native operation; `CancellationToken` only
  prevents a queued operation from starting.
- Java exposes `CompletableFuture` wrappers on `NodestoneClient` for the same
  operations (`refreshManifestAsync`, `getFileAsync`, `getFilesAsync`,
  `downloadFilesAsync`, `fetchFilesAsync`, `seedTorrentAsync`,
  `seedDownloadedAsync`, `planSeedAsync`, `seedStatusAsync`, `seedStateAsync`,
  `pauseSeedAsync`, `resumeSeedAsync`, `stopSeedAsync`, `seedVersionAsync`).
  The future completes exceptionally with the same `NodestoneException` the
  synchronous method throws. Progress listeners passed to async methods run
  on the worker thread.
- `nodestone-core` provides dependency-free future wrappers: `spawn_blocking`,
  `open_async`, `AsyncTask`, and `Client::*_async` methods taking
  `&Arc<Client>` (refresh, get file/files, download/fetch, seed start/status/
  pause/resume/stop, plan/seed_version/service, plus
  `download_files_async_with_progress`). They run the blocking core call on a
  dedicated background thread and can be awaited on any executor; Rust callers
  that want a particular async runtime can wrap the same `*_async` methods.
- The C ABI `nodestone_job_*` functions remain the lowest-level asynchronous
  interface for bindings or custom integrations that need explicit polling,
  wait timeouts, or worker cancellation.
