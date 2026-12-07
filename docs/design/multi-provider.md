# 多 Provider

一个启动器常常同时服务几个互不相关的命名空间：官方 `minecraft`、自建整合包源、
第三方镜像。不要为每个 Provider 各开一个 `Client`——每个实例都会启动自己的
libtorrent 会话、自己的数据库连接和自己的 DHT 状态。一个客户端可以承载任意多个
Provider。

```cpp
Provider official = Provider::minecraft();
Provider selfhosted;
selfhosted.namespace_id  = "my-pack";
selfhosted.urls          = { "https://pack.example.com" };
selfhosted.minisign_keys = { "<my-pack key>" };

auto client = Client::create(std::vector<Provider>{official, selfhosted},
                             "/path/to/cache", "/path/to/game");

client->addProvider(another);              // 运行时追加
for (Provider const& p : client->providers()) { /* 按解析顺序 */ }
long long minecraft_rev = client->providerRevision("minecraft");  // 无缓存时 -1
```

## 注册时校验

`create()` 与 `addProvider()` 都要求：`namespace_id` 非空且在已注册集合里唯一，
`urls` 至少一条，`minisign_keys` 至少一个公钥。任一不满足抛
`Error(InvalidArgument)`，消息指名是哪个 Provider 的哪个字段。`cache_dir` 与
`download_dir` 也不能为空。

启动时把缓存里验过的清单装进内存，因此这一次启动即使一个源都连不上，昨天的映射
仍然可用。

## 顺序即优先级

`providers()` 的顺序就是解析顺序。查找是**合并**所有 Provider 的清单之后进行的
（`union_manifest()`）：

- 身份字段（`namespace`、生成器、`filetype`）取自第一个贡献了清单的 Provider——
  磁盘上沿用的是单命名空间的元键，`localRevision()` 报的也是它。
- `revision` 取所有已加载 Provider 的最大值。
- `raw_kv`、`torrents`、`direct_files` 用 `insert()` 合并：**重复键保留先注册的
  那份**，与 `obtain()` 的查找顺序一致。两个命名空间发布同一个 URL 时以靠前的
  为准。

## 信任根互不串用

每个 Provider 有自己的 `minisign_keys`，清单的受信注释又必须与 `namespace_id`
一致（见 [`manifest.md`](manifest.md)），所以一个源无法冒充另一个命名空间的清单。
命名空间重复注册会被拒绝，原因不是洁癖：两个同名命名空间的清单合并后，修订号与
回滚判定都会失去意义。

## 刷新互不连累

`refreshManifest()` 逐个刷新，返回所有命名空间的最高修订号。某个源不可达只影响
它自己，其余命名空间继续工作；只有**所有** Provider 都没有可用清单时才抛错，且抛
第一个 Provider 的错误码。`providerRevision()` 给出单个命名空间的本地版本，适合
在设置页里逐个显示。

唯一的例外是回滚：某个源给出更低的修订号、而这一轮没有任何命名空间刷新成功时，
即使旧清单仍可用，`refreshManifest()` 也抛 `Error(RevisionRollback)`。回滚是拒绝
而不是故障，静默沿用旧缓存会让一个倒退的镜像永远藏起来。

`addProvider()` 之后该命名空间的磁盘缓存立即可用，网络刷新要等到下一次
`refreshManifest()`。

## 清理看并集

`prune()` 与刷新后的自动清理以**所有** Provider 的并集为准：只被 A 引用的种子
不会因为 B 的清单里没有它而被删掉。

## 什么时候不该用多 Provider

同一个命名空间的多份镜像属于**同一个** Provider 的 `urls` 列表，不是两个
Provider。前者在清单取不到时按顺序回退，后者会因命名空间重复被直接拒绝——这个
拒绝是刻意的，它把配置错误暴露在启动时，而不是留到某次清单合并之后。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
