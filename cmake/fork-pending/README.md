# fork-pending

这里保存**尚未合入** `NodeStoneDev/libtorrent-ns`（`NS` 分支）的修复。

## 现状：空目录

**目录里现在是零份补丁，这是刻意的终态，不是忘了放东西。** 三份历史补丁的
修复都已经进了 fork，按各自的退出条件逐条删除：

| 曾经的文件 | 修的什么 | 合入它的 fork 提交 |
| --- | --- | --- |
| `libtorrent-abi2-test.patch` | `test/test_nodestone.cpp` 的 `p.ti = ti;` 在 `TORRENT_ABI_VERSION < 4` 下类型不匹配（`shared_ptr<torrent_info>` 与 `shared_ptr<torrent_info const>` 无可用赋值运算符），fork 自己 CI 用 ABI 100 编不出来 | `405eed1a8`（2026-12-01 删除补丁） |
| `libtorrent-cert-store.patch` | `src/session_impl.cpp` 用 `SSL_CTX_set_cert_store()` 把 `set_default_verify_paths()` 刚填好的信任锚整个替换掉 | `7e53019e7`（2026-12-03 删除补丁） |
| `libtorrent-have-files.patch` | `src/torrent.cpp`：`add_ns_web_seeds()` 的 `attach` 把 `have_files` 掩码算错，两个方向都错——既把「已存在且服务全部文件」的种子降级成「只有这一个文件」，又把注入器自己新建的种子只标上第一个文件 | `f61b2fbf0`（2026-12-04 删除补丁） |

最后一份的症状值得留档，因为它**不报错**：种子顶层 `url-list` 的 URL 与注入器
的计算结果相同时，其余文件回退到 BT 对等体；新建种子则只有第一个文件能被下载，
其余全部回退，无 alert、无日志，客户端表现为「no progress and no connected
peers」。`native-v0.2.0` 首发包里撞上的就是这一条。

另外有一处**既不在这个目录、也不在 fork 里**的改动：`d5b8ee6` 曾往 fork 的
`session_impl.cpp` 加过一段按 `NODESTONE_CA_BUNDLE` / `CURL_CA_BUNDLE` /
`SSL_CERT_FILE` 顺序 `load_verify_file()` 的代码，`ebe7ef592` 把它删了。那不是
「合入修复」而是**删掉一段已经无法被喂食的代码**：SDK 0.3.0 的 `d14e31c` 删掉了
`ca_bundle_path()` 与 `src/torrent_engine.cpp` 里那次 `_putenv_s()`，变量从此只有
部署方手工设置才会命中。删掉不损失能力——`SSL_CERT_FILE` 本来就是 OpenSSL 自己的
变量，`set_default_verify_paths()` 认它。

## 这个目录仍然存在的原因

`scripts/fetch-libtorrent.sh` 要能处理「零份补丁」，而「零」和「这个机制不在了」
必须是两件能分开看的事——所以它区分得很清楚：
`<DEST>/.pin.json` 里 `fork_pending_patches` 是 `[]` 而不是缺这个键（缺键要被
`scripts/gen-native-json.py` 当成错误拒绝），命令行输出是
`fork_pending_patches_count=0`，并且会打一行
`no fork-pending patches under ...`。留下目录、留下这份 README，是为了下次有
未合入修复时，放下第一个 `.patch` 不需要重建任何约定。

## 怎么用

新建补丁时只做一件事：把 `git format-patch` 或 `git diff` 的输出放进本目录，
文件名随意（按 `LC_ALL=C` 字典序 apply）。脚本按序 `git apply`，任一失败即
die——所以「pin 的提交」和「补丁集」要么一起成立，要么构建直接失败，不存在
静默跳过；每份补丁的文件名与 sha256 都会写进 `<DEST>/.pin.json` 和发布包
`native.json` 的 `fork_pending_patches` 字段。

```bash
for p in cmake/fork-pending/*.patch; do
  git -C <libtorrent-ns> apply --check "$p" || { echo "cannot apply $p"; exit 1; }
  git -C <libtorrent-ns> apply "$p"
done
```

如果 `--check` 失败，说明 fork 已经动过对应代码段——先看 fork 是不是已经把它
合进去了。

## 三件必须知道的事

1. **fork 的 `NS` 分支没有本目录里的东西。** 那是它们的定义，也是它们存在的
   理由；`cmake/libtorrent-ns.lock` 里 pin 的提交替代不了。
2. **apply 由 `scripts/fetch-libtorrent.sh` 统一负责，不在 `CMakeLists.txt` 里。**
   构建输入只有一个所有者。第二次运行会先 `git checkout -- .` 回到干净树，所以
   重复执行不会因为「已经打过了」而失败。
3. **fork 合入后逐条删除。** 每条都有独立退出条件；锁文件 pin 的提交带上修复
   之后，对应文件的存在理由就消失了。

## 验证状态

现存的验证记录针对的是已合入的那三份修复：补丁 apply 到当时的 pin 之后，以
`-Ddeprecated-functions=ON`（`TORRENT_ABI_VERSION=2`，即 SDK 实际使用的 ABI）完整
重新编译 `test_nodestone`，用例**逐个单跑全部通过**。这些用例现在都在 fork 的
`test/test_nodestone.cpp` 里，随 fork 的 CI 跑（`.github/workflows/nodestone.yml`），
不再需要本目录参与。

`ns_no_proxy`（fork 的 `5bf5eafb4`）从来没有在这个目录里待过——它一进来就是 fork
的一部分。覆盖它的 11 个 `TORRENT_TEST(ns_no_proxy_*)` / `ns_apply_no_proxy_*` 用例
在 `test/test_nodestone.cpp` 里；端到端验证在 SDK 的 `nodestone_e2e_tests`（两个走
真实转发代理的用例）。

### 整套跑曾是随机 SEGFAULT——现在已不是（2026-12-01）

**这一节原先写的是「整套跑会随机 SEGFAULT，且这是 fork 自带的」。根因已经找到
并修掉，症状随之消失。**

崩溃是 Boost.Asio 线程后端 ODR 不一致：mingw-w64 把 `_POSIX_THREADS` 定义在
`<pthread.h>` 里而不是预定义宏，Boost.Asio 据此推导 `BOOST_ASIO_HAS_PTHREADS`，
从而决定 `detail::thread` 是 `posix_thread` 还是 `win_thread`。include 顺序不同
的编译单元会选到不同后端；两套类型 sizeof 一样，所以两套都进了同一个 DLL 而
链接器没有告警，跨后端的 join 就把堆写坏。修复在 fork 的 `CMakeLists.txt` /
`Jamfile` 里用命令行把后端钉死（提交 `405eed1a8`），细节见
`docs/building.md` 的「关于端到端套件曾经的随机退出」与
`docs/libtorrent-patch.md`。

历史对照（保留，作为「这不是补丁引入的」的证据；全部测于 `405eed1a8` 之前，
当时的"三份补丁"包含现已删除的 `abi2-test`）：

| 被测树 | 配置 | 结果 |
| --- | --- | --- |
| pristine `cfdf9e5b6` | fork CI 配置（ABI 100，`Release` + `asserts=ON`） | 3 次里 2 次崩 |
| 三份补丁全打 | ABI 2，`RelWithDebInfo` + `asserts=ON` | 6 次里 2 次通过 |
| 三份补丁全打 | ABI 100 | 5 次全崩 |
| `405eed1a8` + 两份补丁 | ABI 2 + `asserts=ON` | 20 次全过 |
| `405eed1a8`（fork CI 精确复刻） | ABI 100 | 30 次全过 |
