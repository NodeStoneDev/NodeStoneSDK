# libtorrent 固定提交与补丁

本文说明 SDK 构建输入中 libtorrent 源码的固定方式、拉取校验流程、附加补丁机制与本地复现方法。内容以当前锁定文件、拉取脚本、引擎垫片源码与持续集成配置为准。

## 唯一来源：锁定文件

`cmake/libtorrent-ns.lock` 是 libtorrent 源码版本的唯一来源，采用无引号的 POSIX shell 赋值格式。持续集成与发布任务统一调用 `scripts/fetch-libtorrent.sh` 读取该文件并拉取源码，不直接克隆分支；移动固定提交只需要修改锁文件。

| 项目 | 当前锁定值 |
| --- | --- |
| 仓库 | `https://github.com/NodeStoneDev/libtorrent-ns` |
| 分支 | `NS` |
| 固定提交 | `614d077cb0b74886e6b854441a770323b839d813` |
| 子模块 `deps/try_signal` 提交 | `105cce59972f925a33aa6b1c3109e4cd3caf583d` |

选择固定 fork 与固定提交，是因为 SDK 依赖 fork 在 `NS` 分支提供的设置项、`add_torrent_params` 扩展和诊断快照接口，而不是跟随分支顶端。锁文件注释说明，提交 `fc9e4963c` 引入了 SDK 需要的 `ns_web_seed_stall_*` 设置，提交 `d0c3489f0` 合入 NS HTTP web seed 调度器（动态 lane、速率感知在途上限与组级停滞处理，见 [design/download-scheduler.md](design/download-scheduler.md)），提交 `49bf469bb` 让调度器使用全局 lane 预算并优化尾部重试，提交 `d70acb0e8` 加入 `ns_enable_peers`、`ns_enable_web_seeds`、默认 64 的 web-seed 连接数以及 `torrent_handle::ns_diagnostics` 快照接口，提交 `60498515a` 修复下载连接被重置后清理空闲 web seed lane 导致的崩溃；当前提交 `614d077cb` 合入两笔修复：一个 web-seed 端点失败时，若还有排队端点则跳过 30 秒重试退避并立即调度，同时覆盖 TLS 握手失败；Windows 上以只读方式打开机器和当前用户的 ROOT 证书存储并导入现有 OpenSSL 存储；早于包含这些改动的提交无法通过构建。当前引擎垫片还会无条件引用 `ns_source_filter` 与 `ns_no_proxy`（见下文清单）。拉取脚本只把 `deps/try_signal` 作为必需子模块初始化，因为构建关闭了 webtorrent 并改用 OpenSSL。该子模块的 gitlink 由固定提交的源码树决定，锁文件中的对应记录用于审核；若两者不一致，脚本打印警告并以源码树内的 gitlink 为准。

## 拉取与校验流程

`scripts/fetch-libtorrent.sh <destination-dir>` 执行以下步骤：

1. 读取锁文件前清空仓库、分支、固定提交与子模块变量，避免从环境继承旧值；检查前三项非空，并要求固定提交为小写化后的完整 40 位十六进制值，否则以非零状态退出。
2. 删除并重建目标目录，初始化仓库、添加 `origin`，用 `git fetch --depth 1 origin <commit>` 只拉取固定提交；校验 `FETCH_HEAD` 与锁定提交一致后分离检出，再校验 `HEAD` 一致。提交不可达或任何不一致都会立即失败。
3. 若锁文件记录了 `deps/try_signal` 提交，将其与固定树中的 gitlink 比较，不一致时仅警告且以 gitlink 为准；随后执行 `git submodule update --init --depth 1 deps/try_signal`，初始化失败即中止。
4. 收集 `cmake/fork-pending/*.patch`；文件多于一个时用 `LC_ALL=C sort` 按字节序排序，保证各机器应用顺序一致。没有补丁时打印说明；存在补丁时先执行 `git checkout -- .` 还原已跟踪文件，再逐个以 `git apply --whitespace=nowarn` 应用，任一补丁无法干净应用即中止并指出补丁名。
5. 为每个已应用补丁计算文件名、SHA-256 与字节数，写入目标目录下的 `.pin.json` 字段 `fork_pending_patches`；没有补丁时该字段为空数组而不是缺失，便于确认“没有补丁”这一事实。同时始终写入 `fork_pending_patches_count`。
6. 从固定树的 `include/libtorrent/version.hpp` 读取版本宏；头文件缺失或无法读取主次修订号即失败。展示版本字符串与数值组件不一致时打印警告并改用数值组件；数值字段无法直接使用时按组件合成。
7. 尽力浅拉取 `NS` 分支并统计固定提交之后领先的提交数，仅写入诊断字段与警告，不改变构建输入。
8. 将结果写入 `<destination-dir>/.pin.json`，并在标准输出打印键值对；若设置了 `GITHUB_ENV`，同时追加对应大写环境变量与单行 JSON 形式的 `FORK_PENDING_PATCHES_JSON`。

`.pin.json` 的主要字段包括固定提交、仓库、分支、分支顶端提交与领先数、libtorrent 版本串与数值及修订号、`try_signal_commit`、补丁数量与补丁清单。补丁清单中的每一项包含 `name`、`sha256` 与 `bytes`，构建产物元数据可据此追溯实际输入。

## fork-pending 补丁机制

- `cmake/fork-pending/` 存放固定提交之上需要额外应用的补丁与[说明文件](../cmake/fork-pending/README.md)。当前包含 `0001-tracker-switch-and-upload-hard-block.patch`；没有 `*.patch` 时构建输入就是锁文件记录的提交本身。
- 只识别 `*.patch` 文件，建议使用 `NNNN-简短说明.patch` 命名；补丁以固定提交的源码树根目录为基准。
- 应用顺序固定为文件名字节序，结果与运行机器区域设置无关；补丁与固定提交必须匹配，升级固定提交时需同步重做或删除补丁。
- 已有补丁进入 fork 的 `NS` 分支后，应删除对应文件并移动固定提交，避免锁文件与补丁文件形成两份事实来源。

当前事实：固定提交为 `614d077cb0b74886e6b854441a770323b839d813`，`cmake/fork-pending/` 中有且仅有一个补丁 `0001-tracker-switch-and-upload-hard-block.patch`（7582 字节，SHA-256 `dfe1dc743315aa359682309bb247f76709591fe873c84b5abe138bf397644205`）。拉取脚本应输出 `fork_pending_patches_count=1`，并在 `.pin.json` 的 `fork_pending_patches` 中记录该文件的名称、摘要与字节数。该补丁已对固定提交执行 `git apply --check --whitespace=nowarn` 通过；合入 fork 的 `NS` 分支后应删除补丁并更新固定提交。清理空闲 lane 时改走 `remove_web_seed_iter()` 的修复已随该提交进入 fork 的 `NS` 分支：它在释放 `web_seed_t` 前先通过 `picker().clear_peer()` 清除分片选择器中的 peer 引用，避免下载连接被重置后 `torrent::piece_passed()` 解引用已释放的内存（SDK issue #19）。当前固定提交还包含 web-seed 失败端点立即切换与 Windows ROOT 证书存储只读遍历修复。

## 当前 SDK 依赖的 fork 能力

以下设置项由当前引擎垫片在会话创建、运行期设置更新或代理配置时直接引用；头文件缺少对应项会导致编译失败：

| 设置项 | 使用位置与含义 |
| --- | --- |
| `ns_source_filter` | 会话创建与运行期设置；值为 0 表示源站与镜像都使用，1 仅镜像，2 仅源站，对应 SDK 选项 `source_filter` |
| `ns_web_seed_stall_timeout` | 会话创建与运行期设置；web seed 停滞超时秒数，SDK 默认 15，0 关闭判定 |
| `ns_web_seed_stall_rate` | 会话创建与运行期设置；停滞窗口内要求的最低载荷进展，SDK 默认 1 |
| `ns_web_seed_dwell` | 会话创建与运行期设置；被降级 web seed 的驻留秒数，SDK 默认 8 |
| `ns_web_seed_stall_limit` | 会话创建与运行期设置；最大降级次数，SDK 默认 24，0 表示不限 |
| `ns_no_proxy` | 显式代理配置；向 web seed 传递逐条代理豁免列表，取自代理选项的 `no_proxy` |
| `ns_enable_peers` | 会话运行期设置；BitTorrent peer 开关，关闭时暂停接入与连出并立即断开现有 peer 连接，默认开启 |
| `ns_enable_web_seeds` | 会话运行期设置；torrent web seed 与 NS 镜像 web seed 开关，关闭时立即断开并保留候选列表，默认开启 |
| `ns_enable_trackers` | 由待应用补丁新增；会话运行期设置，控制 tracker announce 与 scrape，关闭时取消定时器并抑制显式重新 announce，重新开启后恢复，默认开启 |
| `ns_block_upload` | 由待应用补丁新增；会话运行期设置，每日额度耗尽或上传策略关闭下载期上传（`upload_while_downloading=false` 且存在活动下载）时硬阻断种子分片负载上传：保留握手、请求、控制消息与元数据交换，只暂停分片读取和发送，解除后继续处理排队请求，默认关闭 |

锁定提交延续了 `d70acb0e8` 在 `add_torrent_params` 中的 `web_seed_mirrors`（归一化源主机到已展开、已校验的 `from` 挂载项列表的映射），供引擎垫片把 manifest 的 WebSeed 镜像表在添加种子时交给 libtorrent。键存在即对该主机生效：空挂载列表或无效挂载会禁止该主机的 legacy `info["ns-mirrors"]` 回退；键缺失的主机保留 legacy 回退。Nodestone 种子忽略顶层 `url-list`，官方源 WebSeed 始终保留，镜像 URL 按最长 `from` 匹配拼接。对应 SDK 接口为 `AddTorrentOptions::web_seed_mirrors`（`WebSeedMirrorHost` / `WebSeedMirrorMount`）。

固定提交 `d0c3489f0` 合入的调度器仅对 Nodestone 元数据种子启用。它不增加 SDK 设置项，但会按连接速率限制在途请求、为同一来源增加最多 8 条 HTTP lane，并按来源组聚合停滞检测。普通 BitTorrent peer 与非 NS web seed 不受影响；实现说明与模拟器结果见 [design/download-scheduler.md](design/download-scheduler.md)。

锁定提交还提供 `torrent_handle::ns_diagnostics(ns_torrent_diagnostic&)`（头文件 `include/libtorrent/ns_diagnostics.hpp`）：返回 torrent 的 web-seed 状态、NS scheduler 组/条目、lane 目标、peer 优先级与停滞次数，供引擎垫片的 `nse_session_diagnostics_json` 组装只读快照。该接口是同步调用，不改变 torrent 行为。默认 `max_web_seed_connections` 为 64，SDK 的 ABI 线协议同样把 0 映射到 64。peer 与 web seed 开关由会话级布尔设置控制，切换时立即断开对应连接；重新打开不会重新创建 peer，但会保留 web-seed 候选并允许再次连接。

可核实范围：本仓库不包含 fork 的源码树，本文对锁定提交行为的描述以当前锁定的 `614d077cb` 及引擎测试为准；待应用补丁中的 `ns_enable_trackers` 与 `ns_block_upload` 由 `0001-tracker-switch-and-upload-hard-block.patch` 提供，未打补丁的固定提交不含这两个设置项。当前可核实的事实还包括锁文件记录、拉取脚本行为、补丁目录内容与上述校验摘要、垫片引用的设置项，以及持续集成与发布工作流从固定提交加补丁构建。

## 本地复现拉取与构建

以下命令与持续集成中的共享库构建方式一致，可在仓库根目录执行：

```bash
scripts/fetch-libtorrent.sh /tmp/libtorrent-ns
cat /tmp/libtorrent-ns/.pin.json
cmake -S /tmp/libtorrent-ns -B /tmp/libtorrent-build -G Ninja \
  -DCMAKE_BUILD_TYPE=MinSizeRel \
  -DCMAKE_INSTALL_PREFIX=/tmp/libtorrent-prefix \
  -DCMAKE_INSTALL_LIBDIR=lib \
  -DBUILD_SHARED_LIBS=ON \
  -Dwebtorrent=OFF -Dbuild_tests=OFF -Dbuild_examples=OFF \
  -Dbuild_tools=OFF -Dpython-bindings=OFF
cmake --build /tmp/libtorrent-build
cmake --install /tmp/libtorrent-build
export NODESTONE_LIBTORRENT_PREFIX=/tmp/libtorrent-prefix
cargo build --workspace
cargo test --workspace
```

macOS 需通过 `CMAKE_PREFIX_PATH` 传入 OpenSSL 3 与 Boost 前缀，并设置 `NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX`；Windows 的 MSYS2 UCRT64 环境还需提供 Boost 与 OpenSSL 前缀，也可按 [测试说明](testing.md) 与 [架构说明](architecture.md) 使用已有工具链目录。Windows x64 的 CI 与发布构建改用锁定源码构建的最小静态 OpenSSL，具体步骤见 [最小静态 OpenSSL](openssl-minimal.md)。完整测试分层、C 冒烟与绑定验证命令见 [testing.md](testing.md)。

## 升级固定提交

1. 将 `cmake/libtorrent-ns.lock` 中的 `NS_LIBTORRENT_COMMIT` 改为 `NS` 分支上存在且远端可达的完整 40 位提交；若固定树中 `deps/try_signal` 的 gitlink 变化，同步更新 `NS_LIBTORRENT_TRY_SIGNAL_COMMIT`。
2. 重新运行拉取脚本，核对目标目录 `HEAD`、`.pin.json` 中的固定提交、子模块提交与 libtorrent 版本；若出现补丁或分支领先警告，确认其是否预期。
3. 检查 `cmake/fork-pending/*.patch` 是否能干净应用：已进入 fork 的补丁应删除，不再适用的补丁应重做；任一步失败都会使拉取中止。
4. 按上一节重建 libtorrent，运行工作区测试、C 冒烟与 Java、.NET 绑定验证，并更新引用旧提交或旧行为的文档与测试；修改文档后运行 `python3 scripts/docs-lint.py`，最后把锁文件与相关改动一起提交。

## 新增或移除补丁

新增补丁时，把以固定提交源码树根目录为基准的 `.patch` 文件放入 `cmake/fork-pending/`，运行拉取脚本确认可干净应用，并核对 `.pin.json` 中 `fork_pending_patches_count` 与数组记录包含文件名、`sha256` 与字节数；随后运行完整测试与打包验证。移除补丁时直接删除对应文件，重新拉取并确认补丁数量为 0、数组为空。补丁只用于尚未合入 fork 的临时修复；修复进入 `NS` 分支后，应移动固定提交并删除补丁，使发布产物元数据与源码保持一一对应。
