# fork-pending

这里保存**尚未合入** `NodeStoneDev/libtorrent-ns`（`NS` 分支）的修复。

## 这是什么东西

三份补丁，全部针对锁文件 pin 的提交
`cfdf9e5b6d463f39bd171e00d8523ae60addc1cf` 生成，只用 LF：

| 文件 | 修的什么 | 症状 |
| --- | --- | --- |
| `libtorrent-cert-store.patch` | `src/session_impl.cpp`：Windows 上把 `set_default_verify_paths()` 刚装进上下文的信任锚整个替换掉，改成 `SSL_CTX_get_cert_store()` 就地追加 | 常规账户 121 → 56 个锚点（能连，看不出来）；受限账户 `CertOpenSystemStoreA()` 返回 NULL 时归零，每个 https 种子握手失败 |
| `libtorrent-have-files.patch` | `src/torrent.cpp`：`add_ns_web_seeds()` 的 `attach` 把「已存在且服务全部文件」的 Web 种子静默降级成「只有这一个文件」 | 种子顶层 `url-list` 的 URL 与注入器的计算结果逐字节相同时，其余文件全部回退到 BT 对等体，无 alert、无日志 |
| `libtorrent-abi2-test.patch` | `test/test_nodestone.cpp`：`p.ti = ti;` 在 `TORRENT_ABI_VERSION < 4` 下类型不匹配 | fork 自己的 CI 用 `-Ddeprecated-functions=OFF`（ABI 100），SDK 固定 ABI 2，所以那 770 行回归测试从未在 SDK 实际使用的 ABI 下编译过 |

`cert-store` 那份对应 SDK 仓库的 `b7bd766`（"fix(tls): fail loudly when no CA
bundle exists, and stop libtorrent blanking its store"）。那段修正在 `b7bd766`
里是随 `cmake/patches/libtorrent-nodestone-webseed.patch` 一起带的；那个补丁副本
已经删除（理由见 `docs/libtorrent-patch.md` 的「唯一真相：fork」），所以把这个
hunk 单独留下来，避免修复从这个仓库消失。

## 三件必须知道的事

1. **fork 的 `NS` 分支没有它们。** `cmake/libtorrent-ns.lock` 里 pin 的提交
   **不包含**这些修复，所以锁文件不能替代它们。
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

三份补丁一起 apply 到 pin 的提交、以 `-Ddeprecated-functions=ON`
（`TORRENT_ABI_VERSION=2`，即 SDK 实际使用的 ABI）完整重新编译
`test_nodestone`：**21 passed / 0 failed**，连续三次。包含新增的
`ns_web_seeds_existing_url_seed_not_downgraded` 回归用例。

未打 `abi2-test` 时，`test_nodestone.cpp:263` 在 ABI 2 下报
`error: no match for 'operator=' (operand types are
'std::shared_ptr<libtorrent::torrent_info>' and
'const std::shared_ptr<const libtorrent::torrent_info>')`——根因是
`include/libtorrent/add_torrent_params.hpp:123-127` 在 `TORRENT_ABI_VERSION < 4`
时把 `ti` 声明成非 const 的 `shared_ptr`。

## 这和「三份真相」不冲突

被删掉的 `libtorrent-nodestone-webseed.patch` 是**整套改动的第二份副本**：和
fork 双向漂移、没有任何自动化验证、却被文档当成构建输入教给读者。

这个目录是**单个未合入修复的挂号单**：一处改动、一个明确的退出条件（fork 合入
即删）、不被任何自动化路径消费。区别不在于"是不是文件"，而在于"是不是又被
当成第二份真相"。

背景与实测数据见 `docs/libtorrent-patch.md` 的「已知限制」。
