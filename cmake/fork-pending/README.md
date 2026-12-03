# fork-pending

这里保存**尚未合入** `NodeStoneDev/libtorrent-ns`（`NS` 分支）的修复。

## 这是什么东西

一份补丁，基线是 `405eed1a8447d57cd33630d7688c6d44f3ba2b41` 生成，只用 LF；
它向后兼容锁文件当前的 pin（`5bf5eafb4`）——移动 pin 时用
`git apply --check` 验过仍然干净，不需要重新生成：

| 文件 | 修的什么 | 症状 |
| --- | --- | --- |
| `libtorrent-have-files.patch` | `src/torrent.cpp`：`add_ns_web_seeds()` 的 `attach` 把 `have_files` 掩码算错，两个方向都错——既把「已存在且服务全部文件」的种子降级成「只有这一个文件」，又把注入器自己新建的种子只标上第一个文件 | 种子顶层 `url-list` 的 URL 与注入器的计算结果相同时，其余文件回退到 BT 对等体；新建种子则**只有第一个文件**能被下载，其余全部回退，无 alert、无日志，客户端表现为「no progress and no connected peers」 |

### 已合入并删除的

`libtorrent-cert-store.patch`（`src/session_impl.cpp` 用 `SSL_CTX_set_cert_store()`
把 `set_default_verify_paths()` 刚填好的信任锚整个替换掉）**已于 2026-12-03
删除**：fork 的 `7e53019e7` 合入了同一处修正，`cmake/libtorrent-ns.lock` 的 pin
随之移过去。留在这里的版本已是第二份真相，而修复本身不会从仓库消失——它在
lock 文件里被指名。

`libtorrent-abi2-test.patch`（`test/test_nodestone.cpp` 的
`p.ti = ti;` 在 `TORRENT_ABI_VERSION < 4` 下类型不匹配）**已于 2026-12-01
删除**：fork 在 `405eed1a8` 里把同一处改掉了，补丁的存在理由随之消失。它只对旧
pin 的 `cfdf9e5b6` 有意义。

`libtorrent-have-files.patch` 在移到 `405eed1a8` 时重新生成过：它原先基于
`cfdf9e5b6` 的 `test_nodestone.cpp`，而 `405eed1a8` 改了同一文件的 `ns_add()`，
旧补丁的上下文行对不上（裸 `git apply` 报 `patch does not apply`）。重生成后
的版本直接以新 pin 为基线，`scripts/fetch-libtorrent.sh` 裸 apply 一份补丁即可，
不需要 `-C1` 这类降低匹配严格度的手段。

## 三件必须知道的事

1. **fork 的 `NS` 分支没有它。** `cmake/libtorrent-ns.lock` 里 pin 的提交
   `5bf5eafb4` **不包含**这处修复，所以锁文件不能替代它。
2. **apply 由 `scripts/fetch-libtorrent.sh` 统一负责，不在 `CMakeLists.txt` 里。**
   构建输入只有一个所有者。脚本按 `LC_ALL=C` 排序依次 `git apply`，任一失败
   即 die（"pin 和补丁对不上"），所以不存在静默跳过。每个补丁的文件名与
   sha256 会写进 `<DEST>/.pin.json` 和发布包 `native.json` 的
   `fork_pending_patches` 字段——这是可追溯的输入，不是暗改。
3. **fork 合入后逐条删除。** 每条都有独立退出条件；锁文件 pin 的提交带上修复
   之后，对应文件的存在理由就消失了。

## 怎么用

```bash
for p in cmake/fork-pending/*.patch; do
  git -C <libtorrent-ns> apply --check "$p" || { echo "cannot apply $p"; exit 1; }
  git -C <libtorrent-ns> apply "$p"
done
```

如果 `--check` 失败，说明 fork 已经动过对应代码段——先看 fork 是不是已经把它
合进去了。

## 验证状态

补丁 apply 到 pin 的提交、以 `-Ddeprecated-functions=ON`
（`TORRENT_ABI_VERSION=2`，即 SDK 实际使用的 ABI）完整重新编译
`test_nodestone`：用例**逐个单跑全部通过**。包含三个与 `have_files`
掩码有关的回归用例（`ns_web_seeds_existing_url_seed_not_downgraded`、
`ns_web_seeds_cover_every_file`、`ns_web_seeds_preexisting_keeps_all_files`）。
（当时是两份：cert-store 那份此后已合入 fork 并删除，见上。）

`ns_no_proxy`（pin `5bf5eafb4`）不在这个目录里——它已经是 fork 的一部分。
覆盖它的 11 个 `TORRENT_TEST(ns_no_proxy_*)` / `ns_apply_no_proxy_*` 用例在
fork 的 `test/test_nodestone.cpp` 里；端到端验证在 SDK 的
`nodestone_e2e_tests`（两个走真实转发代理的用例）。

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
| 三份补丁全打 | ABI 2，`RelWithDebInfo` + `asserts=ON` | 6 次里 2 次通过 |
| 只打 abi2 + cert-store | ABI 2 | 3 次里 2 次通过 |
| **一个补丁都不打**（pristine `cfdf9e5b6`） | ABI 100，`RelWithDebInfo` + `asserts=ON`（fork 自己 CI 的配置） | **3 次里 1 次通过，2 次 SEGFAULT** |
| 三份补丁全打 | ABI 100 | 5 次全崩 |

修复后同一套配置：精确复刻 fork CI 配置 30 次全过，ABI 2 + 补丁 20 次全过，
`win_thread` 符号从 207 归零。所以**现在可以用「整套跑通过」当验收依据了**，
`ci.yml` 里原来的 `--repeat until-pass:3` 已经删掉：它存在的唯一理由就是掩盖这个缺陷，留着等于给未来的回归留一扇门。

SDK 自己的端到端套件在同一次修复后的实测（2026-12-01，ucrt64 Release，ABI 2、
`SELF_CONTAINED=ON`、`TRIM_LIBTORRENT=ON`）：修复前 6 次里 3 次
`0xC0000005`，修复后 12 次连跑全部 `19 passed, 0 failed`，`nodestone.dll` 里
`win_thread` 符号 0 个、`posix_thread` 269 个。

未打 `abi2-test` 时，`test_nodestone.cpp:263` 在 ABI 2 下报
`error: no match for 'operator=' (operand types are
'std::shared_ptr<libtorrent::torrent_info>' and
'const std::shared_ptr<const libtorrent::torrent_info>')`——根因是
`include/libtorrent/add_torrent_params.hpp:123-127` 在 `TORRENT_ABI_VERSION < 4`
时把 `ti` 声明成非 const 的 `shared_ptr`。`405eed1a8` 已在
`test/test_nodestone.cpp` 里用 `#if TORRENT_ABI_VERSION < 4` 分支处理掉，不再
需要补丁。

## 这和「三份真相」不冲突

被删掉的 `libtorrent-nodestone-webseed.patch` 是**整套改动的第二份副本**：和
fork 双向漂移、没有任何自动化验证、却被文档当成构建输入教给读者。

这个目录是**单个未合入修复的挂号单**：一处改动、一个明确的退出条件（fork 合入
即删）、由唯一的那个构建输入所有者（`scripts/fetch-libtorrent.sh`）apply 并记进
发布元数据。区别不在于"是不是文件"，而在于"是不是又被当成第二份真相"：fork
里的代码是真相，这里是等 fork 合入的差异，两者不会各自演进。

背景与实测数据见 `docs/libtorrent-patch.md` 的「已知限制」。
