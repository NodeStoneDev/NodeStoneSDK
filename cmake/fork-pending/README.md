# fork-pending

这里保存**尚未合入** `NodeStoneDev/libtorrent-ns`（`NS` 分支）的修复。

## 这是什么东西

`libtorrent-cert-store.patch` 修的是 libtorrent 在 Windows 上把
`SSL_CTX_set_default_verify_paths()` 刚装进上下文的信任锚整个替换掉的问题
（`src/session_impl.cpp`，改成 `SSL_CTX_get_cert_store()` 就地追加）。

对应 SDK 仓库的 `b7bd766`（"fix(tls): fail loudly when no CA bundle exists, and
stop libtorrent blanking its store"）。那段修正在 `b7bd766` 里是随
`cmake/patches/libtorrent-nodestone-webseed.patch` 一起带的；那个补丁副本已经
删除（理由见 `docs/libtorrent-patch.md` 的「唯一真相：fork」），所以把这个 hunk
单独留下来，避免修复从这个仓库消失。

## 三件必须知道的事

1. **fork 的 `NS` 分支没有它。** `cmake/libtorrent-ns.lock` 里 pin 的提交
   **不包含**这个修复，所以锁文件不能替代它。
2. **它必须由构建入口在取完源码后 apply。** 构建输入由
   `scripts/fetch-libtorrent.sh` 统一负责，apply 逻辑属于那里——**不要**在
   `CMakeLists.txt` 里 apply，那会把构建输入的所有权切成两半。
3. **fork 合入后删除整个目录。** 届时锁文件 pin 的提交自然带着修复，这个目录
   的存在理由就消失了。

## 怎么用

```bash
git -C <libtorrent-ns> apply --check cmake/fork-pending/libtorrent-cert-store.patch   # 先验证
git -C <libtorrent-ns> apply         cmake/fork-pending/libtorrent-cert-store.patch
```

补丁针对 fork 提交 `cfdf9e5b6d463f39bd171e00d8523ae60addc1cf` 生成，只用 LF。
如果 `--check` 失败，说明 fork 已经动过 `src/session_impl.cpp` 这一段——先看
fork 是不是已经把它合进去了。

## 这和「三份真相」不冲突

被删掉的 `libtorrent-nodestone-webseed.patch` 是**整套改动的第二份副本**：和
fork 双向漂移、没有任何自动化验证、却被文档当成构建输入教给读者。

这个目录是**单个未合入修复的挂号单**：一处改动、一个明确的退出条件（fork 合入
即删）、不被任何自动化路径消费。区别不在于"是不是文件"，而在于"-是不是又被
当成第二份真相"。

背景与实测数据见 `docs/libtorrent-patch.md` 的「已知限制 / 3」。
