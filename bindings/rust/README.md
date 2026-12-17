# Nodestone Client SDK — Rust 绑定

## 1. 布局

Rust 绑定位于 SDK 仓库的 `bindings/rust/` 下，根目录的 `Cargo.toml` 把它们组成一个 Cargo workspace：

* `bindings/rust/nodestone-sys` — 手写的 FFI 镜像，逐字段对应 `include/nodestone/c_api.h`（不依赖 bindgen/libclang）。`build.rs` 负责定位 native SDK、链接 `nodestone` 并把运行时库（`nodestone.dll` 及其依赖闭包、`libnodestone.so*`、`libnodestone.dylib*`）复制到目标目录的 `target/<profile>` 及其 `deps/`（`cargo test` 只把前者放进运行时搜索路径）。`tests/layout.rs` 固定 64 位平台上各结构体的大小与字段偏移。
* `bindings/rust/nodestone-core` — 安全封装（`Config`、`Options`、`Provider`、`Client`、`Progress` 等）。0.4.0 只更新了 ABI 语义和构造路径，公开 API 与默认值保持不变。

两个 crate 的版本号跟随 SDK 的 `[workspace.package]`，当前为 `0.4.0`，与 C ABI 0.4.0 对齐。

## 2. 构建与测试

`nodestone-sys` 的 `build.rs` 需要找到 native SDK。最直接的方式是设置 `NODESTONE_SDK_DIR` 指向一个预构建 bundle：

```bash
export NODESTONE_SDK_DIR=/path/to/nodestone-sdk
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Windows 使用 MinGW gnu 工具链构建时加 `--target x86_64-pc-windows-gnu`：

```bash
cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo test --workspace --target x86_64-pc-windows-gnu
```

在 Cargo 1.100 及之后，测试可执行文件位于 `target/<triple>/<profile>/build/<crate>/<hash>/out/` 而不是 `deps/`；此时需要把运行时库目录加入加载器搜索路径：

* Windows：把 `<bundle>/bin`（非自包含构建时再加 libtorrent 构建目录）加入 `PATH`。
* Linux：把 `<bundle>/lib`（非自包含构建时再加 libtorrent 构建目录）加入 `LD_LIBRARY_PATH`。
* macOS：把 `<bundle>/lib`（非自包含构建时再加 libtorrent 构建目录）加入 `DYLD_LIBRARY_PATH`。

发布 bundle 是自包含的（Windows 只有 `nodestone.dll`，Linux 只有 `libnodestone.so*`，macOS 只有 `libnodestone.dylib*`），CI 会自动把 staging 目录的 `bin/` 或 `lib/` 加入搜索路径。

发布 bundle 的目录布局：

| 平台 | 头文件 | 运行时库 | 导入库 |
| --- | --- | --- | --- |
| Windows | `include/nodestone/*.h` | `bin/nodestone.dll`（及同目录依赖 DLL） | `lib/libnodestone.dll.a` |
| Linux | `include/nodestone/*.h` | `lib/libnodestone.so*`（含依赖闭包） | — |
| macOS | `include/nodestone/*.h` | `lib/libnodestone.dylib*`（含依赖闭包） | — |

`NODESTONE_SDK_DIR` 也接受扁平布局（例如 `include/nodestone/*.h`、`nodestone.dll`、`libnodestone.dll.a` 都在同一层，或库位于 `build/`）。头文件需包含公开头与构建生成的 `nodestone_version.h`（在 SDK 构建树里位于 `build/include/nodestone/`）。

未设置 `NODESTONE_SDK_DIR` 时，`build.rs` 会从 crate 所在目录向上逐级查找 SDK 源码树及其 CMake 构建树：因此直接在本仓库内（`<sdk>/bindings/rust/nodestone-sys`）构建时，只要 SDK 已经在 `<sdk>/build` 中构建过（或产物已放到 `bin/`、`lib/`），无需额外环境变量即可找到头文件与库。设置 `NODESTONE_SDK_DIR` 时优先使用该目录。

CI 在 Windows 与 Linux x64 的 `build-test` 任务中都会在 SDK 构建完成后自动运行上述三条命令；Windows 上先按本地/CI 构建结果拼出一个 staging 目录（`include/nodestone` 公开头 + 生成的 `nodestone_version.h` + `nodestone.dll` + `libnodestone.dll.a`），再导出 `NODESTONE_SDK_DIR`。

## 3. 客户端如何引用

客户端仓库（NodeStoneClient）不再维护自己的 `crates/nodestone-sys` / `crates/nodestone-core`，改为按下述方式通过 SDK 的 `native-v0.4.0` git tag 引用本 workspace 中的 crate：

```toml
[dependencies]
nodestone-core = { git = "https://github.com/NodeStoneDev/NodeStoneSDK", tag = "native-v0.4.0" }
```

客户端仍需自行提供 native SDK（设置 `NODESTONE_SDK_DIR`，或按上面的查找顺序放置），Rust 代码本身不包含任何 native 二进制。

## 4. 0.4.0 ABI 说明

* `NodestoneOptions` 从 144 字节增至 200 字节，在 `upload_limits` 之后按 C 顺序追加 `metadata_verification`、`metadata_base_url`、`metadata_timeout_seconds`、`version_metadata_ids`、`version_metadata_id_count`、`web_seed_stall_timeout_seconds`、`web_seed_stall_rate_bytes`、`web_seed_dwell_seconds`、`web_seed_stall_limit`；既有字段偏移不变。
* `NodestoneBatchResult` 从 40 字节增至 48 字节，尾部追加 `files_verified`、`files_unverifiable`。
* 新增 `NodestoneUploadPolicy`（24 字节）、`NodestoneSeedVersionResult`（88 字节）、`NodestoneSeedFilePlan`（48 字节）、`NodestoneSeedPlan`（72 字节），以及错误码 `NS_ERROR_UPLOAD_DISABLED`（43）、`NS_ERROR_METADATA_UNAVAILABLE`（44）、`NS_ERROR_DISK_FULL`（45）。
* 0.4.0 的数值选项统一以 `0` 表示“未设置”，显式布尔值改用 `NODESTONE_ON`（1）/`NODESTONE_OFF`（2），`source_filter` 使用 `NODESTONE_SOURCE_*`（1 = 源站+镜像，2 = 仅镜像，3 = 仅源站）。`nodestone-core` 的 `SourceFilter` 映射与 `enable_dht`/`enable_lsd`/`fail_fast` 三态映射已相应更新，公开行为不变。
* `nodestone-core` 使用带 `struct_size` 的入口（`nodestone_options_init_ex` 与 `nodestone_client_create_multi_ex`，传入 `size_of::<NodestoneOptions>()`），避免调用方与 SDK 的结构体大小不一致时越界读写。
* 0.4.0 新增的元数据校验、按版本做种、运行时 `set_options`、上传策略与网络计费等功能目前只在 `nodestone-sys` 中声明 FFI，`nodestone-core` 暂不提供封装。
