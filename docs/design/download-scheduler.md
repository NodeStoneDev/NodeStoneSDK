# HTTP Web Seed 下载调度器（试验）

本文记录 Nodestone 为 HTTP web seed 增加的第一版速率感知调度器。它只在 libtorrent fork 中生效，不改变普通 BitTorrent peer、tracker、DHT 或非 Nodestone web seed 的行为。当前仍是试验实现，尚未暴露新的 SDK 选项。

## 要解决的问题

libtorrent 对每个 web seed URL 只建立一条 HTTP 连接，并由 `request_queue_time` 与 `prefer_contiguous_blocks` 控制请求队列。在 Nodestone 的 `ns-schemes` / `ns-mirrors` 场景下，这会造成两个问题：

- 一个 URL 只有一个 HTTP 连接，单条连接无法充分利用服务端带宽；即使 `max_web_seed_connections` 允许更多连接，也不会自动给同一来源开更多 lane。
- 慢来源和快来源共用同一套队列模型时，慢来源可能占用在途请求；来源停滞检测又是按单个 URL 统计的，无法反映同源多连接的总进展。

## 算法

纯核心位于 `include/libtorrent/aux_/ns_scheduler.hpp`，只依赖标准库，同时被 libtorrent 和独立模拟器包含。

### 速率估计

每个连接是一个 entry，输入是该连接累计的 `total_payload_download()` 字节数。调度器以 1 秒左右的间隔采样，维护：

- `rate_short`：约 1 秒时间常数的短 EWMA，用于在途预算；
- `rate_long`：约 6 秒时间常数的长 EWMA，用于慢来源判定；
- 首次出现正速率时直接用实测速率初始化，避免从 0 缓慢爬升；速率长期为 0 的 entry 不会伪装成“已知慢源”。

### 在途预算

每个连接的允许在途字节数为：

```text
inflight_cap_i = clamp(rate_short_i * horizon, min_inflight, max_inflight)
```

默认 `horizon=1000ms`、`min_inflight=256KiB`、`max_inflight=4MiB`。每个 block 按 16 KiB 计算，预算换算为 block 数后写入 `peer_connection::set_ns_sched_queue_size()`。请求循环在 scheduler 管理的连接上不再允许 `prefer_contiguous_blocks` 超发，因此快来源可以占用更多队列，慢来源不会堆积请求。

### 多 HTTP lane

同一 `ns_lane_group`（当前等于 Nodestone 注入的 web seed base URL）共享一个 source group。目标 lane 数由该组的在途预算决定：

```text
lanes = clamp(ceil(group_rate * horizon / lane_target_bytes), 1, max_lanes_per_group)
```

默认 `lane_target_bytes=512KiB`、`max_lanes_per_group=8`。所有组先各得 1 条 lane，剩余全局 lane 预算按 `rate / lanes` 的边际收益分配给需求最大的组；全局上限取 `max_web_seed_connections`（0 按 100 处理）。慢来源（long rate 低于最快组 long rate 的 5%，且低于 32 KiB/s，并经过 4 秒宽限期）固定 1 条 lane，不淘汰，只限制其占用。

在 libtorrent 中，主 entry 的 `ns_lane=0`，额外 lane 是从主 entry 复制的 ephemeral clone，复用同一 URL、认证、`ns_paths`、`have_files` 与 HTTP 头；clone 使用独立的 `peer_info`、重试时间与连接。`maybe_connect_web_seeds()` 会为每个 clone 建立独立 HTTP 连接。目标 lane 下降时只回收没有连接、也没有解析中的 clone，避免打断正在传输的连接。

### 停滞与组聚合

fork 已有的 `check_web_seed_stalls()` 在调度器接入后对 `ns_lane_group` 按组汇总所有已连接 lane 的 payload 增量：组内只要还有总进展就重置采样；连续低于阈值的组会一次性断开所有 lane，并给整组设置 dwell 重试。普通 web seed 仍走原来的单 URL 逻辑。

## libtorrent 集成点

本次 fork 变更位于 `NodeStoneDev/libtorrent-ns` 分支 `feat/ns-download-scheduler`，提交 `2d5120b26e566b855c105245f1409099adefc62c`（PR #1）。主要改动：

| 文件 | 改动 |
| --- | --- |
| `include/libtorrent/aux_/ns_scheduler.hpp` | 纯调度核心与模拟器共享配置 |
| `include/libtorrent/aux_/torrent.hpp` | `web_seed_t` 增加 `ns_lane_group`、`ns_lane`；torrent 增加调度方法与状态 |
| `src/torrent` 模块 | 每秒 `ns_scheduler_tick()`、动态 clone、按组停滞检测、`ns_sync_web_seed_group()` |
| `src/peer_connection` 与 `include/libtorrent/aux_/peer_connection.hpp` | `set_ns_sched_queue_size()` 覆盖普通队列计算 |
| `src/request_blocks` 模块 | 请求前应用调度器队列上限，并禁止受管连接超发 |
| `src/web_peer_connection` 模块 | 修改 `have_files` 后同步给同组 clone |
| `tools/ns_scheduler_sim` 源码 | 可独立运行的模拟器 |

调度器只对 `torrent_file().has_ns_metadata()` 为真的种子启用；`ns_lane_group` 为空的普通 web seed 不参与。

## 模拟器

模拟器源码位于 `tools/ns_scheduler_sim`，按 50 ms 步进、64 KiB block 模拟，支持 equal、ratio321、shift、stall、lanes、slow_dead 六个场景。构建：

```bash
SIM_SRC="$(find tools -maxdepth 1 -name 'ns_scheduler_sim.*' -type f | head -n1)"
g++ -std=c++17 -O2 -I include "$SIM_SRC" -o ns_scheduler_sim
./ns_scheduler_sim --scenario all
```

当前结果（baseline → scheduler）：

| 场景 | baseline | scheduler | 说明 |
| --- | ---: | ---: | --- |
| equal | 3.45 s | 3.65 s | 三源均衡，份额约 33/33/33 |
| ratio321 | 6.65 s | 3.60 s | 快源得到更多在途预算，份额约 50/33/17 |
| shift | 4.15 s | 5.65 s | 来源速率中途变化；EWMA 适应约 5 秒，当前慢于 baseline |
| stall | 7.45 s | 4.95 s | 停滞来源被组级检测切换 |
| lanes | 12.70 s | 3.55 s | 多 lane 明显改善单 URL 多连接场景 |
| slow_dead | 320.15 s | 4.30 s | 慢源不再长期占用队列 |

模拟器包含 hedge 与队列裁剪，用于验证后续策略；当前 libtorrent 集成只实现了动态 lane、在途预算、组级停滞和请求超发抑制，尚未接入 fork 内的在途 block hedge/取消。

## 已知限制

- 首次 tick 前每个来源只有 1 条 lane；lane 需要后续 `ns_scheduler_tick()` 根据速率逐步增加，存在约数秒的爬升。
- `shift` 场景当前慢于 baseline，需要根据真实网络测试决定是否缩短 EWMA 或增加预测。
- lane 上限受 `max_web_seed_connections` 约束；每个来源最多 8 条 lane，这是试验默认值，尚未暴露给 SDK 选项。
- 本版只对 Nodestone 注入的 NS web seed 启用；不改变普通 peer 调度。
- 真实网络验证目前覆盖 Windows 本机 `minecraft-1.10-full`：1148/1148 文件、163.7 MiB、0 失败；代理日志观察到同一镜像地址出现 42 条 CONNECT，确认动态 lane 生效。跨平台与三节点性能矩阵仍待复测。

## 复现与测试

在本地工具链目录准备 fork 构建与安装：

```bash
cmake -S _toolchain/libtorrent-sched -B _toolchain/lt-sched-build -G Ninja \
  -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=_toolchain/libtorrent-sched-install \
  -DBUILD_SHARED_LIBS=ON -Dwebtorrent=OFF -Dbuild_tests=OFF -Dbuild_examples=OFF \
  -Dbuild_tools=OFF -Dpython-bindings=OFF
cmake --build _toolchain/lt-sched-build
cmake --install _toolchain/lt-sched-build
```

随后设置 `NODESTONE_LIBTORRENT_PREFIX` 指向安装前缀构建 SDK 和 Client。注意 Windows 上从工作区启动的进程可能因沙箱限制无法读取系统证书/写入 `D:/tmp`；复现真实下载时把可执行文件与 DLL 复制到可写目录（例如 `D:/tmp/nodestone-sched-bin`）运行。
