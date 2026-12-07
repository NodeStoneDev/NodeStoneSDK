# 测试与稳定性

本篇说明 SDK 的测试分层、端到端套件覆盖了哪些场景、夹具从哪来、怎么加用例，
以及端到端套件曾经那次随机退出的根因和结论。构建命令见
[`../building.md`](../building.md) 第 3 节。

## 测试分层

| 层 | 命令 | 位置 | 覆盖 |
| --- | --- | --- | --- |
| 单元测试 | `ctest -R nodestone.unit` | `tests/unit_tests.cpp` | 签名与清单解析、缓存与路由、路径规范化、zlib 解码、错误码映射 |
| 端到端测试 | `ctest -R nodestone.e2e` | `tests/e2e/e2e_test.cpp` | 用本地 HTTP 服务器与本地种子服务器造出完整链路 |
| 绑定冒烟 | `ctest -R nodestone.dotnet` / `nodestone.java` | `bindings/*/` | 托管层能加载原生库、跑通一次下载 |
| 做种冒烟 | `ctest -R nodestone.*seeding*` | `bindings/test-fixtures/seeding/` | 无网络时从磁盘重新哈希到 `seeding` |

单元测试与端到端测试是两个可执行文件，共用 `tests/test_framework.h` 提供的最小
框架（`NSTEST_CASE`、`NSTEST_CHECK*`、`NSTEST_CHECK_THROWS`）。

## 端到端覆盖的场景

端到端套件在同进程内连续创建与销毁与用例数相同数量的 libtorrent 会话，因此它
同时也是会话生命周期与粘性状态的压力测试。

- **清单与签名**：验证并缓存签名清单、拒绝被篡改的清单、拒绝跨命名空间的签名、
  拒绝修订号回滚、`NotFound` 的协议诊断、列出清单里发布的所有种子。
- **解析**：把 URL 解析成本地路径而不下载；批量里不可解析的条目进
  `BatchResult::failures` 而不是抛异常。
- **下载**：经镜像 Web 种子下载；同一文件第二次下载完全不碰网络；raw_file 校验
  摘要；HTTP 上的种子落盘；种子字节与哈希不符时报告失败；同一哈希同时以 URL 与
  磁力链接发布；显式 `target_path`；以 NSFID 代替 URL；取消；`prune` 与
  `cacheSize` 反映种子库；清单不再列出的种子被清掉。
- **清单校验反例**：同一交付同时内联与引用、直接文件条目上挂磁力链接、缺少直接
  文件容器、同一哈希出现在两个容器里。
- **做种**：`seedTorrent()` 重新校验磁盘并到达 `seeding`；经 tracker 把字节传给
  第二个客户端。
- **HTTP 传输**：解码 gzip 压缩的种子、拒绝提前结束的压缩体、经配置的代理取
  Web 种子、`no_proxy` 生效。

## 夹具

- `tests/fixture_gen.cpp` 生成测试用的 BT v2 种子与载荷；夹具的目录结构和重新
  生成的方法见 [`../../bindings/test-fixtures/seeding/README.md`](../../bindings/test-fixtures/seeding/README.md)。
- 端到端用的清单、签名与 HTTP 服务器在 `tests/e2e/test_support.cpp` 里就地构造，
  不依赖外网，因此可以在断网机器上跑。
- 载荷按主机名分层（`payload/<host>/<path>`），与 SDK 下载时的落点一致，这样
  重新做种时传 `content_path = <download_dir>` 就能自洽，见
  [`../seeding.md`](../seeding.md)。

## 加一个用例

1. 在 `tests/e2e/e2e_test.cpp` 里用 `NSTEST_CASE(e2e, <snake_case_描述>)` 起头。
2. 用 `test_support.h` 起一个本地服务器与临时目录，别写死路径。
3. 断言优先用 `NSTEST_CHECK_EQ`；期望抛异常时用
   `NSTEST_CHECK_THROWS(expr, Error, "子串")`，子串选错误信息里真正有诊断价值的那一段。
4. 需要新夹具时改 `tests/fixture_gen.cpp` 并重新生成，别手改二进制。

## 那次 Boost.Asio ODR 崩溃（已修复）

`nodestone.e2e` 会在**同一进程里连续创建/销毁与用例数相同数量的 libtorrent
会话**。在这条链路的早期（libtorrent fork 还没打上下面的修复时），Windows 上
约有 3/40 的概率整个进程提前退出（`0xC0000005`），崩溃点落在 `boost::asio`
的线程入口，看起来与具体用例无关：

* 每个用例单独跑（`--filter=<case>`，一个进程一个 Client）30 次，0 崩溃；
* 用 `Client::create()` + `shutdown()` 做 17 轮会话摆动、不带任何下载，15 次 0 崩溃；
* 真实的启动器式负载（3 个 URL、跨 2 个种子、含 raw_file，进程只建一次
  Client）连跑 10 次，0 失败。

**根因不是 libtorrent 的线程收尾逻辑，也不是 SDK 逻辑缺陷，而是 Boost.Asio
的线程后端在同一个库里 ODR 不一致。** mingw-w64 把 `_POSIX_THREADS` 定义在
`<pthread.h>` 里而不是预定义宏，Boost.Asio 据此推导
`BOOST_ASIO_HAS_PTHREADS`，进而决定 `detail::thread` 是 `posix_thread` 还是
`win_thread`。于是**同一个编译单元的 include 顺序就决定了用哪套后端**，而
libtorrent 两种编译单元都有。两套后端类型不同、内联函数体不同、但 sizeof
一样，所以两套都被实例化进同一个 DLL 而链接器毫无告警；用一个后端建的线程
被另一个后端 join 时，后者读取并释放自己不认识的状态，破坏堆，最终在线程
退出时崩在 `_endthreadex`。

修复在 libtorrent fork 的 `CMakeLists.txt` / `Jamfile` 里，用命令行把后端钉死
（`BOOST_ASIO_HAS_PTHREADS=1`，PUBLIC 传播），使其不再依赖 include 顺序。
修复后 `libtorrent-rasterbar.dll` 里 `win_thread` 符号归零，实测：

* 精确复刻 fork CI 配置、修复前：`test_nodestone` 20 次里崩 7 次；
* 同配置、修复后：30 次全过；
* SDK e2e，同源码同 ABI，修复前 6 次里崩 3 次，修复后 11 次全过；
* 本次发版的构建（`SELF_CONTAINED=ON`、`TRIM_LIBTORRENT=ON`）：e2e 连跑 12 次
  全部 `19 passed, 0 failed`，`nodestone.dll` 里 `win_thread` 符号 0 个、
  `posix_thread` 269 个。
* 加上 `NODESTONE_LTO=ON` 之后复测：e2e 连跑 10 次、unit 连跑 5 次全部退出码 0，
  `ctest` 2/2 通过。LTO 不重新引入这个问题。

**SDK 侧必须自己加这个宏。** fork 里的 `PUBLIC` 传播只对通过 CMake target
链接的消费者生效，而本项目的 `CMakeLists.txt` 是按路径直接链接
`libtorrent-rasterbar.a` 的，拿不到那份 usage requirement。`src/http.cpp`
自己有 `net::io_context`，所以 SDK 的翻译单元也得落在同一个后端上——
`CMakeLists.txt` 的 `NODESTONE_LIBTORRENT_DEFINITIONS` 在
`WIN32 AND NOT MSVC` 时追加 `BOOST_ASIO_HAS_PTHREADS=1`，与 fork 保持同一条
命令行定义。只改一边会把这个 ODR 缺陷请回来。

**这里原先写着“不影响实际使用”，那个结论下得过满。** 该不一致造成的是堆
损坏，不是一次干净的退出：堆损坏的后果可能是稍后任意位置的其他症状。当时
那句判断基于“启动器长驻、会话少”的经验观察，方向没错，但不足以支撑“没有
影响”。现在症状和根因都已被消除，无需再给 e2e 用例逐个起进程或整轮重试。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
