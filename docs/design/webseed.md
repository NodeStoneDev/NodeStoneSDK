# Web 种子

Nodestone 的每个文件都是一条 HTTP 源，而不是一个 BT 种子加一堆全局 Web 种子。
本篇讲清楚这个映射是怎么做出来的、镜像前缀怎么参与、源过滤在哪一层生效，以及
为什么不复用 `url-list`。

## 种子里的 Nodestone 元数据

种子的 `info` 字典里有两样上游不认识的键，它们和文件树一样都是**已签名标识的
一部分**：

| 键 | 形态 | 含义 |
| --- | --- | --- |
| `ns-schemes` | 字符串列表 | 允许的 scheme，只认 `http` 与 `https`，其余忽略 |
| `ns-mirrors` | 主机 → 前缀列表 | 该主机的镜像前缀（通常是一个 CDN 网关） |

路径本身不需要额外的键：它就是 v2 文件树，每段原样保留。但 `file_storage` 给
不了原始字节——它已经过 `sanitize_append_path_element()`（会重写 Windows 上非法
的字符）并在前面加过种子名。所以 fork 在解析文件树时另外收集一份未转义、未清理
的叶子路径（`torrent_info::ns_file_paths()`），重建 URL 靠它。

这份收集是**稠密**的，一个叶子一条；而 `file_storage` 会在叶子之间插入合成的
pad 文件。两者不能用文件索引对齐，必须各用一个游标。
## 每个文件一个 HTTP 源

对每个非 pad 叶子，SDK 按下面三步产出一条 origin URL：

1. 取路径第一段为 host（去空白、转小写）。
2. 取 scheme：`ns-schemes` 去重后的每一项；列表为空时用 `https`。
3. 拼 `scheme://host/<其余路径段>`，每段做百分号编码。

于是 `libraries.minecraft.net/a/b.jar` 在默认 scheme 下得到
`https://libraries.minecraft.net/a/b.jar`，同时它是该文件在磁盘上的相对路径。
宿主机名保留在路径里，是为了让两个主机发布相同子路径时不打架——这一点在做种
时同样成立，见 [`../seeding.md`](../seeding.md)。

## 镜像前缀

`ns-mirrors` 给的是"同一个主机的内容还能从哪个前缀取"。它不是主机替换，而是
前缀拼接：一个文件在 origin 与每个镜像前缀下各有一条可连接的 Web 种子。因此
单个版本可能带着几十条互相独立的 URL 种子，这也是默认并发上限被调高到 32 的
直接原因（见下）。

镜像前缀由 libtorrent 侧展开，SDK 只把整张表交给引擎。这样做的代价是引擎必须
认识 Nodestone 元数据，这也是必须用 fork 的 libtorrent 的原因，见
[`../libtorrent-patch.md`](../libtorrent-patch.md)。

## 源过滤

`ClientOptions::source_filter` 决定一条种子可以用哪几类来源：

| 取值 | 含义 |
| --- | --- |
| `Both`（0） | origin 与镜像都用，默认 |
| `MirrorOnly`（1） | 只用镜像前缀 |
| `OriginOnly`（2） | 只用 origin |

过滤在 libtorrent 的 web 种子连接判定处生效（`settings_pack::ns_source_filter`），
不在 SDK 里删 URL 列表。区别在于：只在 SDK 侧删，镜像连接仍会被建起来再被放弃，
既浪费连接也污染统计；在引擎侧判定，连接根本不会被发起。

`0` 是有效取值而不是"未设置"，所以 `diagnostics()` 里打印的是名字而不是裸数字。

## 并发

`max_web_seed_connections` 默认 32（传 0 也取 32），上游默认是 3。这不是拍脑袋
调大的：在 251 MB / 184 文件的 Minecraft 1.21 集合上做过交错 A/B（3 轮，全部
184/184 文件、0 失败），cap 3 约 31 MiB/s，cap 32 约 50 MiB/s，约 1.6 倍。

原因很直接：纯 HTTP 源没有 swarm，吞吐完全靠同时在飞的 range 请求数。上游的 3
把几十条独立 URL 种子串行成几条 TCP 流，剩下的带宽就空着。会话级的
`connections_limit`（默认 512，随并发种子数与每种子连接数在 512–4096 间动态取值）与 `active_limit`（40）是另一层约束，别把它们和这个
每种子上限混为一谈。

## 为什么不用 `url-list`

`url-list`（BEP 19）是 torrent 顶层的全局字段：所有文件共用同一组基址。而
Nodestone 的映射是**每文件一个主机**，用全局字段表达不了。把每文件的完整 URL
塞进 `url-list` 也不行——它位于 `info` 之外，不受信息哈希保护，发布方改了也没
人发现；放进 `info` 又会破坏与上游种子的兼容性。所以镜像与 scheme 都留在
`info` 里由签名覆盖，引擎侧再展开。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
