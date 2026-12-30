# fork-pending：libtorrent 附加补丁

本目录存放需要在固定 libtorrent 提交之上额外应用的补丁。当前没有待应用补丁。`ns_enable_trackers` 与 `ns_block_upload` 已随提交 `92ea6227c` 并入 fork 的 `NS` 分支；`ns_tls_ca_bundle` 会话设置由 `c5ac27fc2` 引入，并经合并提交 `612abd0b9` 进入 `NS`。`cmake/libtorrent-ns.lock` 固定的提交已包含该设置。`ns_block_upload` 只硬阻断种子分片负载上传，握手、请求、控制消息与元数据交换保持可用，以免连带停住下载。

`ns_tls_ca_bundle`（默认空）在 `session_impl::start_session()` 调用 `set_default_verify_paths()` 之后以 `load_verify_file()` 追加一个 PEM 根证书文件。Android 上的系统 CA 由应用通过 `TrustManager` 导出，没有固定路径可让 OpenSSL 默认搜索；SDK 侧由 `nse_session_config::tls_ca_bundle` / `TlsConfig::extra_root_certificates` 传入合并后的文件。

## 固定提交

`cmake/libtorrent-ns.lock` 是 libtorrent 源码版本的唯一来源，记录仓库、分支、固定提交与子模块 `deps/try_signal` 的提交。持续集成与发布工作流都通过 `scripts/fetch-libtorrent.sh` 拉取源码，并在检出后断言 `HEAD` 与固定提交一致，不一致直接失败。

## 补丁约定

- 只识别本目录下的 `*.patch` 文件，按文件名字节序（`LC_ALL=C sort`）依次应用，保证不同机器上的应用顺序一致。
- 建议使用 `NNNN-简短说明.patch` 命名，编号体现预期顺序。
- 补丁以固定提交的源码树根目录为基准，由 `git apply --whitespace=nowarn` 应用；任一补丁无法干净应用即中止脚本。
- 补丁文件与 `cmake/libtorrent-ns.lock` 中的固定提交必须匹配；升级固定提交时需要同步重做或删除补丁。

## 拉取与应用流程

`scripts/fetch-libtorrent.sh <destination-dir>` 执行以下步骤：

1. 读取锁文件，初始化仓库并按固定提交浅拉取源码，初始化 `deps/try_signal` 子模块。
2. 收集 `cmake/fork-pending/*.patch` 并按上述顺序排序。
3. 若存在补丁，先对目标目录执行 `git checkout -- .` 恢复干净源码，再逐个应用；重复运行不会因已应用的改动而失败。
4. 计算每个补丁的 `name`、`sha256` 与 `bytes`，写入 `<destination-dir>/.pin.json` 的 `fork_pending_patches` 字段。没有补丁时该字段为空数组而不是缺失，便于确认“没有补丁”这一事实。
5. 在标准输出打印 `fork_pending_patches_count=<n>` 等键值，并在设置 `GITHUB_ENV` 时导出 `FORK_PENDING_PATCHES_JSON`。

## 新增或移除补丁

新增补丁时，把 `.patch` 文件放入本目录，运行一次 `scripts/fetch-libtorrent.sh` 确认可干净应用，再执行工作区测试与发布构建验证。移除补丁时直接删除对应文件，确认 `.pin.json` 中的 `fork_pending_patches` 为空数组且 `fork_pending_patches_count=0`。

新设置如需继续演进，应直接在 fork 的 `NS` 分支修改并更新固定提交，不再回填到本目录。
