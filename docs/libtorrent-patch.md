# libtorrent 补丁

该 SDK 通过 **libtorrent-rasterbar 2.1.3.0** 使用 BitTorrent v2。开箱即用的话，libtorrent 对 Nodestone 一无所知，而且它的三个内建假设对 NCP 种子来说是错误的：

1. **它在每个文件路径前加上 `info["name"]`。** libtorrent 对多文件种子的 `file_path()` 是 `<save_path>/<info name>/<path inside torrent>`。Nodestone 种子的 `file tree` 已经以源**主机名**开头，因此真实 URL 是 `<scheme><host>/<subpath>`——种子名称没有插足之地。
2. **它只服务列在种子顶层（`url-list`）或传给 `add_torrent_params::url_seeds` 的 Web 种子。** Nodestone 将镜像列表保留在 info 字典*内部*，位于 `info["ns-mirrors"]` 中，将 scheme 列表保留在 `info["ns-schemes"]` 中，因为它们是已签名种子标识的一部分，客户端不得重新计算。
3. **它每个 Web 种子只有一个 URL。** Nodestone 希望同一个文件有多个源：官方主机加上任意镜像，并行请求或作为回退。

这些扩展**只存在于 fork 里**：它们构成了
[`NodeStoneDev/libtorrent-ns`](https://github.com/NodeStoneDev/libtorrent-ns)
的 `NS` 分支相对上游 `ed67c9f96`（"fix stringop warning"）的全部差异。

## 唯一真相：fork

**SDK 仓库里不再有补丁文件的副本。** 曾经有一份
`cmake/patches/libtorrent-nodestone-webseed.patch`，作为「同一套改动的参考副本」
存在，CI 和发布流程从不 `git apply` 它。它已经被删除，原因有三条，每一条都
足以致命：

* **它已经和 fork 不一致，而且是双向不一致。** 它缺少 `ns_source_filter`
  （fork 的 `include/libtorrent/settings_pack.hpp` 加了 10 行、
  `src/settings_pack.cpp` 加了 2 行删了 1 行）——而 SDK 的
  `src/torrent_engine.cpp:236` 无条件设置这个选项，所以拿它打出来的树
  **编译不过**。反过来，它多了一段 fork 没有的 `SSL_CTX_get_cert_store()`
  改写（见下文「TLS 证书定位」），因为那段修正从未合入 fork。两份东西谁都
  修不好另一份。
* **没人验证它。** 没有任何工作流、脚本或测试 apply 过它，它唯一的消费者是
  照着 `docs/building.md` 手工执行的读者——也就是说，它是专门为「走错路的人」
  准备的一条错路。
* **它给出了错误的心智模型。** 副本的存在让"改接口要顺手同步 patch"看起来
  是一项必要义务（`docs/release-playbook.md` 曾经这么写），从而把真正的规则
  ——**fork 是唯一构建输入，改它就行**——埋掉了。

现在只剩一条规则：**要改 libtorrent 行为，就改 fork 的 `NS` 分支。** 构建时
CMake 会探测头文件里是否存在这些接口，不存在就直接 `FATAL_ERROR` 并指向 fork
（见下面「验证补丁是否生效」）。

### fork 相对上游到底改了什么

`git -C <libtorrent-ns> diff --stat ed67c9f96..HEAD`（实测于 2026-12-04，当时的
pin 是 `f61b2fbf0`）：

```text
 .github/workflows/nodestone.yml                 |  139 ++++
 CMakeLists.txt                                  |   22 +
 Jamfile                                         |   11 +
 include/libtorrent/aux_/parse_url.hpp           |   27 +
 include/libtorrent/aux_/torrent.hpp             |   24 +
 include/libtorrent/aux_/web_connection_base.hpp |   18 +-
 include/libtorrent/settings_pack.hpp            |   34 +
 include/libtorrent/torrent_info.hpp             |   46 +
 src/parse_url.cpp                               |  120 +-
 src/session_impl.cpp                            |   30 +-
 src/settings_pack.cpp                           |    4 +-
 src/torrent.cpp                                 |  262 +-
 src/torrent_info.cpp                            |   76 +-
 src/web_connection_base.cpp                     |   26 +-
 src/web_peer_connection.cpp                     |   23 +-
 test/test_nodestone.cpp                         | 1021 +++++++++++++++++
 16 files changed, 1883 insertions(+), 34 deletions(-)
```

> **这张表是 `f61b2fbf0` 时的快照，不是当前 pin 的。** 0.4.0 把 pin 推到了
> `856f367c3`（"feat(web_seed): switch away from a source that stops
> delivering"）。那一个提交**没有引入新文件**——它只在已经列在下表中的三个
> 文件里加东西：`settings_pack.hpp` / `src/settings_pack.cpp`（四个
> `ns_web_seed_stall_*` 枚举项与默认值）、`aux_/torrent.hpp`（`web_seed_t` 的
> 逐源停滞状态）、`src/torrent.cpp`（`check_web_seed_stalls()` 的扫描与降级
> 辅助函数）。所以上表的**文件清单仍然准确，行数是下界**；要精确数字就在
> `856f367c3` 上重跑这条命令。

其中 **12 个是 `include/` 和 `src/` 下的源码文件，合计 690 行插入、34 行删除**
（下面「变基触点清单」说的就是这 12 个）；另外四处是 fork 自己的构建接线与
回归网——`CMakeLists.txt`（+22）、`Jamfile`（+11）、
`.github/workflows/nodestone.yml`（+139）与 `test/test_nodestone.cpp`（+1021）——
它们不进入 SDK 编译出来的库。这 12 个源码文件按用途分四组：

* 五个负责 Web 种子路径拼接（`aux_/torrent.hpp`、`torrent_info.hpp`、
  `src/torrent.cpp`、`src/torrent_info.cpp`、`src/web_peer_connection.cpp`），
  其中 `have_files` 掩码那条修复（`f61b2fbf0`）与 0.4.0 的停滞扫描
  （`856f367c3`）都在 `src/torrent.cpp`；
* 四个实现 `ns_source_filter`、`ns_no_proxy` 与 `ns_web_seed_stall_*` 三组
  session 设置（`settings_pack.hpp`、`src/settings_pack.cpp`，以及 `ns_no_proxy`
  的匹配器所在的 `aux_/parse_url.hpp`、`src/parse_url.cpp`）；
* 两个把代理判定接到 web 种子连接上（`aux_/web_connection_base.hpp`、
  `src/web_connection_base.cpp`）；
* `src/session_impl.cpp`（+30/−4）是 Windows 上的 TLS 证书库语义修正。

`CMakeLists.txt` 与 `Jamfile`（+33）不属于 NCP 功能，是 2026-12-01 加的构建
修正：把 Boost.Asio 的线程后端在命令行钉死，否则 mingw 下同一个库里会同时存在
两套后端并随机崩溃——详见 `docs/building.md`「关于端到端套件曾经的随机退出」。
它同样值得并进上游，因为缺陷本身在上游就有。

`src/session_impl.cpp` 的 +30 **不含** CA bundle 环境变量循环：`d5b8ee6` 加的
那一段在 `ebe7ef592` 删掉了，所以这个文件的净增量比合入前那版少了 25 行左右。

> 上面的数字是**实测值，不是从旧文档抄的**。旧版这份文档写的是"六个文件中
> 396 行插入、11 行删除"——那是被删掉的那个 patch 文件的统计，不是 fork 的。

## 每个文件改了什么

### `include/libtorrent/torrent_info.hpp`

为 `torrent_info` 增加四个公共访问器和四个私有成员：

```cpp
std::vector<std::string> const& ns_schemes() const;                        // info["ns-schemes"]
std::map<std::string, std::vector<std::string>> const& ns_mirrors() const; // info["ns-mirrors"]
bool has_ns_metadata() const;                                              // 任一键存在
std::vector<std::vector<std::string>> const& ns_file_paths() const;        // 原始叶子路径
```

`ns_file_paths()` 是最重要的一个：它是每个文件的**未转义、未清理**路径，拆分为段，与种子 `file tree` 中出现的完全一致。`file_storage` 无法提供这个，因为它已经将路径通过 `sanitize_append_path_element()` 处理过（该函数会重写 Windows 上非法的字符）并在前面加上了种子名称。重建 URL 需要原始字节。

### `src/torrent_info.cpp`

* `extract_files2()`——遍历 v2 `file tree` 的函数——获得一个可选的 `std::vector<std::vector<std::string>>* ncp_paths` 输出参数（默认 `nullptr`），以及其 `stack_frame` 上的一个 `raw_path` 字段。当到达每个叶子时，它将原始段追加到 `m_ns_file_paths`；进入子目录时把该目录名压入 `raw_path`。当参数为 `nullptr` 时行为不变。
* `parse_info_section_impl()` 读取 `info["ns-schemes"]`（字符串列表）和 `info["ns-mirrors"]`（主机 → 前缀列表的字典），忽略格式错误的值而不是使种子失败，并设置 `m_has_ns_metadata`。
* `extract_files2()` 调用点传入 `&m_ns_file_paths`。

### `include/libtorrent/aux_/torrent.hpp`

向 `aux::web_seed_t` 添加一个字段：

```cpp
std::map<file_index_t, std::string> ns_paths;  // 文件索引 -> 已编码路径
```

…并在仅在 `_GLIBCXX_DEBUG` 下存在的手写移动赋值中镜像它。它还声明了 `void torrent::add_ns_web_seeds();`。

### `include/libtorrent/settings_pack.hpp` + `src/settings_pack.cpp`

新增一个枚举项与它的默认值：

```cpp
// settings_pack.hpp，紧跟 max_webtorrent_offers
// 0 = both origin and mirrors (the default), 1 = mirrors only, 2 = origin only.
ns_source_filter,
```

```cpp
// settings_pack.cpp
SET(ns_source_filter, 0, nullptr)
```

它的作用是让调用方**只走一条投递路径**：启动器想比较源站与镜像的实际带宽时，
可以整条丢掉另一条，而不必靠 DNS 或防火墙把对方弄成不可达。SDK 通过
`ClientOptions::source_filter`（`include/nodestone/client.h:149`，
`enum class SourceFilter { Both = 0, MirrorOnly = 1, OriginOnly = 2 }`）暴露它，
在 `src/torrent_engine.cpp:236` 写进 `settings_pack`。

这一项是**被删掉的 patch 里完全没有的**，也是"probe 通过但编译失败"的来源：
旧探测只检查 `torrent_info` 上的四个访问器，而这一项在 `settings_pack` 里。

#### 切换成本：`ns_web_seed_stall_*` 四项（`856f367c3`）

libtorrent 的 `settings_pack::request_timeout` 只作用于 BitTorrent 对等体：
`web_peer_connection` 从来不查它。于是一个接上 TCP、然后一个字节都不发的
HTTP 源（黑洞主机、中间盒、过载的镜像）会一直占着 `max_web_seed_connections`
里的一个槽位，直到整个种子看起来停滞为止——在一个纯 HTTP、每个文件挂好几个
镜像的 Nodestone 种子里，这意味着一个慢镜像能把整颗种子拖住。

fork 为此加了四个设置，把"什么时候放弃一个源"变成逐源的字节进展判断，而不是
等请求超时：

```cpp
// settings_pack.hpp
// 一个已连接的 web 种子在这么多秒内没有交付载荷就被判为停滞并断开。
// 0 关闭这项判断。
ns_web_seed_stall_timeout,     // 默认 15
// 停滞窗口内至少要交付这么多字节才算有进展（按"字节/窗口"，不是"字节/秒"）。
ns_web_seed_stall_rate,        // 默认 1
// 被降级的源在这么多秒内排到后面，先把槽位让给还没被判过的源。
ns_web_seed_dwell,             // 默认 8
// 同一个源被降级这么多次之后就不再连它（0 = 不限次数）。
ns_web_seed_stall_limit,       // 默认 24
```

四个值分别从 `ClientOptions::web_seed_stall_timeout_seconds` /
`web_seed_stall_rate_bytes` / `web_seed_dwell_seconds` / `web_seed_stall_limit`
下发（`src/torrent_engine.cpp:76` 的 `apply_web_seed_switch_settings()`，在会话
启动与 `apply_options()` 两处调用），并且是**无条件设置**的——这就是
CMakeLists 多出第三个探测、把头文件早于这个提交的树判成配置错误的原因。

四项的语义要连起来读：`timeout` 只数"当前这次连接"，连接建立时清零；被判停滞
的源不是被永久踢掉，而是降级——它排到候选队列后面（`dwell` 秒内先试别的源），
再被判一次就再降一级，到 `limit` 次才彻底不连。因此一个只是**慢**的源仍然会
被反复试用，而一个**死**的源在十几秒内就让出槽位。这一层在
`torrent::check_web_seed_stalls()` 里，挂在种子的 `second_tick` 上，所以它推进
的前提是种子的会话还在转；纯下载、没有 `service_seed()` 的启动器，靠的仍然是
`downloadFiles()` 的进度轮询。

### `ns_no_proxy`：web 种子的逐条代理豁免（`5bf5eafb4`）

第二个新增的字符串设置，解决一个结构性问题：libtorrent 的代理是 **session
级**的、没有 per-torrent 覆盖，而一个 Nodestone torrent 按协议就带着**每个 host
一个 HTTP 源**（origin 加 `ns-mirrors` 的每个前缀），同一个 session 里还可能有
来自不同 origin 的 torrent。所以"这个 host 走不走代理"只能在**判断每条 web 种子
连接**时定，不能交给引擎。

```cpp
// settings_pack.hpp，紧跟 webtorrent_stun_server
ns_no_proxy,
```

```cpp
// settings_pack.cpp
SET(ns_no_proxy, "", nullptr)
```

语法与 curl 的 `no_proxy` 一致，匹配器（`aux::ns_no_proxy_matches` /
`ns_no_proxy_matches_url`，实现放在 `src/parse_url.cpp` 里）支持 `*`、裸
`example.com` 覆盖其子域但按标签边界匹配（不命中 `notexample.com`）、前导点与
`*.` 等价、可带端口、逗号分隔、大小写不敏感。解析不出来的 URL 返回"不豁免"，
即失败时保持走代理而不是偷偷直连。

**最要紧的一处是实现结构**：判定必须在"连接分类"那一处做一次然后复用。请求行
（只有在走明文 HTTP 代理时才用绝对 URI）和 `Proxy-Authorization` 头都从同一个
判定派生；如果在下游从 session 设置重新推导，被豁免的种子就仍然会向源站发绝对
URI 并带上代理凭据。所以 `web_connection_base` 保存了自己的一份
`aux::proxy_settings`（ctor 里从 session 设置解析，再过
`aux::ns_apply_no_proxy`），`web_peer_connection` 与 `torrent` 都查这份副本，
而不是 `m_ses.proxy()`。

对等体与 tracker 连接**不动**：`ns_no_proxy` 说的是 torrent 自己指定的 HTTP 源，
不是 swarm 连通性。

回归用例在 fork 的 `test/test_nodestone.cpp`（`ns_no_proxy_*` 共 11 个，含
`ns_apply_no_proxy_clears_the_proxy_when_exempt` 断言凭据被清空）；
端到端在 `NodeStoneSDK/tests/e2e/e2e_test.cpp` 的
`fetches_web_seeds_through_the_configured_proxy` 与
`honours_no_proxy_for_web_seeds`——后者用一个真的转发代理，证明豁免之后请求
确实绕过了它。

### `src/torrent.cpp`

这是补丁的核心。

* 四个辅助函数规范化种子的元数据：`ns_normalize_scheme`（修剪、去掉尾部 `:`/`/`、转小写、回退到 `https`）、`ns_normalize_prefix`（修剪、去掉尾部 `/`）、`ns_normalize_host`（修剪 + 转小写）和 `ns_escape_subpath`（跳过主机段，然后对每个剩余段执行 `escape_path()` 并用 `/` 连接）。
* `torrent::add_ns_web_seeds()` 读取 `ns_source_filter` 决定要不要注入源站、要不要注入镜像，然后遍历每个真实（非 pad）文件，为每个不同的 `(host, scheme)` 和 `(host, mirror-prefix)` 对添加一个**临时** Web 种子，其基础 URL 为 `<scheme>://<host>/` 或 `<prefix>/`。它记录 `web->ns_paths[file] = <escaped subpath>`，以便请求构建器知道确切路径，并设置 `web->have_files`，使该种子只被请求它能提供的文件。pad 被跳过，密集的 `ns_file_paths` 向量用其自己的游标遍历，而不是按 `file_index_t` 索引（pad 会使两者错位）。
* `torrent::init()` 在元数据完成后调用 `add_ns_web_seeds()`。这涵盖了"种子文件预先提供"和"元数据从 swarm 到达"（磁力链接）两条路径，因为 `set_metadata()` 会重新运行 `init()`。
* `torrent::check_web_seed_stalls()`（`856f367c3`）在种子的 `second_tick` 上跑一遍已连接的 web 种子：某个源在当前这次连接里既没交付到 `ns_web_seed_stall_rate` 字节、又已经空了 `ns_web_seed_stall_timeout` 秒，就断开它并降级——`ns_web_seed_demote()` 抬高它的排序罚分（让 `maybe_connect_web_seeds()` 先连别的源）、把 `dwell` 记在这次连接上，累计降级次数到 `ns_web_seed_stall_limit` 才把它标成不再尝试。判停滞只认**载荷字节**，不认"连接还活着"。

### `src/web_peer_connection.cpp`

* `single_file_request` 决策现在还要求 `ns_paths` 为空，因此单文件的 Nodestone 种子仍然走多文件请求路径。
* 在 `write_request()` 中，每文件查找获得一个最高优先级分支：

  ```cpp
  auto const ns_path = m_web->ns_paths.find(f.file_index);
  if (ns_path != m_web->ns_paths.end()) {
      if (!using_proxy) request += m_path;   // m_path 以 '/' 结尾
      request += ns_path->second;            // 已预编码，不要再次转义
  } else if (redirection != m_web->redirects.end()) {
      ...现有重定向处理...
  } else {
      ...现有 escape_file_path() 路径...
  }
  ```

因为路径已由 `ns_escape_subpath()` 进行了百分号编码，所以**不得**再次转义——那会将 `%` 变成 `%25`。

### `src/session_impl.cpp`

这一处与 NCP 协议无关：一处是**信任锚的合并**，一处是**磁盘线程的 join**。

> **曾经还有第三处：CA bundle 环境变量循环，已于 fork `ebe7ef592` 删除。**
> `d5b8ee6` 加过一段在系统证书库导入之后按 `NODESTONE_CA_BUNDLE` /
> `CURL_CA_BUNDLE` / `SSL_CERT_FILE` 顺序 `load_verify_file()` 的代码，理由是
> 「二进制搬到别的盘之后编译期烧进去的默认路径就错了」。这个理由站不住：下面
> 会说明 OpenSSL 烧进去的是绝对路径，当年测到的相对路径属于 curl。更直接的
> 问题是 SDK 0.3.0（`d14e31c`）把喂这个变量的那一段也删了——`ca_bundle_path()`
> 与 `src/torrent_engine.cpp` 里那次 `_putenv_s()` 都不在了，循环只剩「部署方
> 自己手工设了变量」这一种命中方式，而它头顶的注释还在说 SDK 会把会话指向自己
> 附带的 bundle。删掉不损失能力：`SSL_CERT_FILE` 本来就是 OpenSSL 自己的变量，
> `set_default_verify_paths()` 会认它。

libtorrent 在 `session_impl::start_session()` 里做两件事来决定 HTTPS Web 种子信任哪些根证书：

* `SSL_CTX_set_default_verify_paths()` —— 走 TLS 后端编译期烧进去的路径。这里要纠正一个常见的误记：**相对盘符的坏路径是 curl 的问题，不是 OpenSSL 的。** 本机实测 MSYS2 `ucrt64` 的 OpenSSL 3.6.2 烧进去的是绝对路径（`C:/msys64/ucrt64/etc/ssl/cert.pem` 与 `.../certs`），调用之后上下文里有 **121** 个信任锚；而同一个环境里 curl 的 `CURLINFO_CAINFO` 才是相对的 `/ucrt64/etc/ssl/certs/ca-bundle.crt`。
* 在 Windows 上再尝试 `CertOpenSystemStoreA(0, "ROOT")` 导入系统证书库。本机实测这个调用**成功**，导入 59 张证书（去重后 56 个锚点）；在受限账户上它会返回 `NULL`（`GetLastError() == 5`）。

`settings_pack` 并没有可以注入 CA 的选项。上面两步就是 `start_session()` 现在
全部的信任锚来源：默认路径（OpenSSL 自己的变量如 `SSL_CERT_FILE` 在这一步生效）
加 Windows ROOT 存储的导入。`ebe7ef592` 之后 fork 里不再有读 CA bundle 环境变量
的代码，SDK 侧也不再有搜索、附带或发布 bundle 的代码，两边一致。

注意系统证书库导入是往 context **已有的** store 里追加，而不是替换——这正是
「已知限制 / 3」要讲的问题，也是 `7e53019e7` 修的地方。

另外 `abort_stage2()` 里的 `m_disk_thread->abort(false)` 改成了 `abort(true)`：默认的 `false` 意味着磁盘 I/O 线程被 detach 而不是 join，会话析构返回时它们可能还活着，进程内反复创建/销毁会话（例如一次下载多个版本）时偶发在退出阶段崩溃。已核对上游实现：`disk_io_thread_pool::abort(bool wait)`（`src/disk_io_thread_pool.cpp:84`）在 `wait` 为真时 `join()`、否则 `detach()`；`pread_disk_io::abort(bool)`（`src/pread_disk_io.cpp:449`）同理走 `m_tick.join()` / `m_tick.abort()`。

> **上游的 `X509_STORE` 替换缺陷：已在 fork 修掉。** 上游那段代码**新建**一个
> `X509_STORE`，导入系统证书库，然后无条件 `SSL_CTX_set_cert_store()`——这个
> 调用会**替换**掉上下文原有的 store，而那个 store 正装着
> `SSL_CTX_set_default_verify_paths()` 刚刚找到的证书。实测在这台机器上
> 信任锚从 121 掉到 56，而 `CertOpenSystemStoreA()` 失败的账户上是 0。
>
> 修复由 fork 的 `7e53019e7` 带来，随 `cmake/libtorrent-ns.lock` 的 pin 进入
> 构建（原先是一份 `cmake/fork-pending/` 补丁，合入后已删除——留着的版本只会
> 变成第二份真相）。现在改为往 context 已有的 store 里导入，只有确实没有
> store 时才自建。完整症状、实测数字与处置说明见下面「已知限制 / 3」。


## 为什么不复用现有的重定向机制？

`web_seed_t::redirects` 已经将 `file_index_t` 映射到替换路径，理论上 SDK 可以预先填充它而不是添加 `ns_paths`。没有这样做的两个原因：

* `redirects` 的值来自 HTTP `Location:` 头，并且始终被视为**服务器绝对**路径（前导 `/`），因此它们替换整个请求目标（包括基础路径）。Nodestone 路径相对于种子的基础 URL（`<scheme>://<host>/` + 子路径），不适合。
* `redirects` 也由重定向处理器在运行时写入；与静态派生的路径共享它会导致两者互相覆盖。

单独的映射使两个关注点保持分离，并且在 `write_request()` 中只需一行分支。

## 验证补丁是否生效

配置时会针对头文件编译探测程序（在 `CMakeLists.txt` 的
「libtorrent must come from the NodeStoneDev/libtorrent-ns fork」注释块之后），
并打印以下之一：

```text
-- libtorrent         : Nodestone NCP extensions detected (ns-schemes/ns-mirrors, ns_source_filter, web-seed switch cost)
```

或一条 `FATAL_ERROR`，说明头文件里缺哪一组接口，以及去哪拿正确的构建。

探测分三步，因为 SDK 需要的三组接口是分三批进来的：

| 探测 | 内容 | 缺失时的含义 |
| --- | --- | --- |
| `NODESTONE_LIBTORRENT_HAS_NS_METADATA` | `torrent_info::ns_schemes()` / `ns_mirrors()` / `ns_file_paths()` / `has_ns_metadata()` | 原版 libtorrent |
| `NODESTONE_LIBTORRENT_HAS_NS_SOURCE_FILTER` | `settings_pack::ns_source_filter` 枚举项 | 比 SDK 要求更旧的打过补丁的树（例如用被删掉的那份 patch 打出来的） |
| `NODESTONE_LIBTORRENT_HAS_NS_WEB_SEED_STALL` | `settings_pack::ns_web_seed_stall_timeout` / `ns_web_seed_dwell` | 早于 `856f367c3` 的 fork 树：有前两组、可编译旧代码，但没有"放弃不发数据的源"这层行为 |

三项都通过才算就绪（`NODESTONE_LIBTORRENT_IS_PATCHED` 是三项的与）。**探测失败
是 `FATAL_ERROR`，不是 `WARNING`**，因为 SDK 真的编译不过：
`src/torrent_engine.cpp:596` 调 `ns_file_paths()`、`:599` 调 `ns_schemes()`、
`:443`/`:1623` 设 `ns_source_filter`、`:448`/`:1627` 经
`apply_web_seed_switch_settings()` 设四个 `ns_web_seed_stall_*`，全都没有条件
编译保护。旧版这里发的是警告并说"SDK 仍会构建，只是用不上 Web 种子"——那是
patch 还很小的年代留下的说法，早就不成立了。

端到端测试 `downloads_through_the_mirror_web_seeds` 更进一步：它断言源站和镜像
循环各自收到对其自身文件的请求，并且没有任何请求路径包含种子名称
（`minecraft-1.21-full`）。如果任一断言失败，说明构建用的不是 fork。

## 已知限制

以下四条都是**真实行为**，不是待办清单上的猜测。文档如实记下来，是因为它们
都不会报错——出问题时用户只会看到"某些文件很慢"、"fork 的测试是绿的"或者
"证书验证失败"，而这三句话都不足以定位。

按当前状态分三类，读的时候别把三者混为一谈：

| # | 状态 | 修复在哪 |
| --- | --- | --- |
| 1 `have_files` 降级 | 已修 | fork `f61b2fbf0`，补丁已删（`cmake/fork-pending/` 现在是空的） |
| 2 fork 测试的 ABI 配置 | 已修 | fork `405eed1a8`（`test_nodestone.cpp` 自带 ABI 分支），补丁已删 |
| 3 `SSL_CTX_set_cert_store()` 顶掉默认锚点 | 已修 | fork `7e53019e7`，补丁已删 |

三条修复现在都在 fork 里，所以下面描述的都是**fork `NS` 分支头**的行为，构建
链上没有补丁了。验收依据也一并上移：fork 自己的 CI 用
`-Ddeprecated-functions=OFF`（ABI 100）跑，SDK 这条腿另以
`-Ddeprecated-functions=ON`（ABI 2，即出货配置）重编 `test_nodestone` 验证过，
用例逐个单跑全部通过。

> **验收方式（2026-12-01 更新）。** 早先这里写的是「`test_nodestone` 整套一起
> 跑会随机 SEGFAULT，这是 fork 自带的缺陷」。那个崩溃的根因已经找到并修掉
> （Boost.Asio 线程后端 ODR 不一致，见 `docs/building.md`「关于端到端套件曾经
> 的随机退出」），修复在 fork 的 `405eed1a8`。**现在整套跑是稳定的**：修复后
> 精确复刻 fork CI 配置 30 次全过、ABI 2 + 两份补丁 20 次全过，`win_thread`
> 符号从 207 归零。原来的对照实验（pristine `cfdf9e5b6` 在 fork 自己 CI 的配置
> 下 3 次里崩 2 次）保留在 `cmake/fork-pending/README.md`，作为「崩溃不是这些
> 补丁引入的」的证据。

### 1. `have_files` 的语义会静默降级一个「拥有全部文件」的 Web 种子

**问题。** `have_files` 是一个 `typed_bitfield`，而它的**空**状态含义是
"拥有全部文件"，不是"一个文件都没有"：

```cpp
// src/web_peer_connection.cpp:201
if (!m_web->have_files.empty() && m_web->have_files.none_set())
```

```cpp
// src/web_peer_connection.cpp:223
if (!m_web->have_files.empty())
```

两处都是 `!empty()` 才去看具体位。所以一个 `have_files` 为空的 Web 种子会被
当作"这个服务器上有整个种子的所有文件"，会被请求任意文件。

Nodestone 的注入器需要在**同一个** `web_seed_t` 上表达"这个种子只有这几个
文件"，因此它必须先把空的 `have_files` 变成全 0 的位图，再点亮当前文件——
`add_ns_web_seeds()` 的 `attach` lambda（`src/torrent.cpp:10683-10699`）：

```cpp
web_seed_t* web = add_web_seed(base, {}, {}, ephemeral);
if (web == nullptr) return;

if (web->have_files.empty())
{
    // a web seed we're adding now only has the files we're
    // explicitly marking. Starting from "none" means the seed is
    // not considered interesting until at least one file is
    // marked, so we must mark this one before returning.
    web->have_files.resize(fs.num_files(), false);
}
if (!web->have_files.get_bit(file))
{
    web->have_files.set_bit(file);
    ++num_added;
}
web->ns_paths[file] = rel_path;
```

那段注释恰好暴露了问题：它假设这个种子是**"we're adding now"**（本次新建的），
但代码从来没有验证过这一点——`add_web_seed()` 命中既有条目时同样返回一个非空
指针，于是这个"新建"假设就落到了一个"早就存在、而且可能服务全部文件"的种子
上面。

**触发条件。** `add_web_seed()` 按**完整 URL 相等**去重
（`include/libtorrent/web_seed_entry.hpp:48`，`bool operator==(...) const { return url == e.url; }`），
命中时**返回既有条目**而不是新建。于是：如果种子的顶层 `url-list` 里已经有一个
Web 种子，其 URL 与注入器要算出来的那个**逐字节相同**（例如
`https://origin.example/`），`attach()` 拿到的就是这个已存在的条目——它的
`have_files` 是**空的**，也就是"拥有全部文件"。

**后果。** 上面那段 `if (web->have_files.empty())` 于是把"全部文件"重写成
"只有当前这一个文件"，然后点亮它。那个本来能服务整个镜像的 Web 种子，被
**静默降级**成只服务一个文件。该主机上其余文件不再走 HTTP，退回 BT 对等节点
（Nodestone 场景里通常没有别的 peer），用户看到的现象是"有些文件很慢"或者
"卡在 3/184"，而**没有任何能定位到这里的信号**：

* 没有 alert，没有 stderr 输出，`have_files` 的变化不发生任何事件。
* 唯一相关的日志是 `src/torrent.cpp:10736-10742` 里那条
  `debug_log("added Nodestone web seeds: %d file mappings (%d hosts)", num_added, int(m_web_seeds.size()))`。
  它数的是**文件映射数**，不是种子数；而且降级恰恰会让 `num_added` 正常地加一
  （因为这次确实点亮了一个位）。所以这条日志在缺陷触发时打印的内容与正常情况
  一模一样，看不出任何异常。它还需要 `TORRENT_DISABLE_LOGGING` 未定义且会话
  打开了日志才可见。

当前 `url-list` 与 `ns-schemes`/`ns-mirrors` 同时出现且 URL 恰好重合的概率不高，
所以这不是一个正在爆发的故障；但它是**静默**的，一旦被源运营方的部署方式
撞上，排查成本极高。这不是假想的部署形态：为了让原版客户端也能下载，源运营方
本来就会部署一个无状态 307 网关并在种子顶层放一条指向它的 `url-list`
（见 [`design/webseed.md`](design/webseed.md) 的「为什么不用 `url-list`」）。只要那个
网关地址与某个 `ns-mirrors` 前缀写成同一个字符串，本条就会触发——而"同一个
字符串"恰恰是运营方最容易做出来的形态。

**修复**：fork 的 `f61b2fbf0`（"fix(web_seed): stop have_files from downgrading a seed that serves every file"），随 `cmake/libtorrent-ns.lock` 的 pin 进入构建。原先的 `cmake/fork-pending/libtorrent-have-files.patch` 已随之删除。

缺陷有两个方向，补丁必须同时覆盖，否则修一个造一个：

1. **降级既有种子**：`add_web_seed()` 按完整 URL 去重，种子顶层 `url-list` 已经
   放进去的条目会被复用；此时把它的空 `have_files` 改成"只有当前文件"，就是
   把"全部"降级成"一个"。
2. **漏标自己新建的种子**：新建的种子在**第一个**文件时创建，之后每个文件都
   走 `add_web_seed()` 的去重分支。如果用"本次调用是否新建"作判据，从第二个
   文件起判据恒为假，位永远点不亮 —— 结果 `have_files` 只剩文件 #1，而
   `web_peer_connection::on_connected()` 会把所有未标记文件对应的 piece 全部
   `clear_bit()`，于是**除了第一个文件，其余全部回退到 BT 对等体**。这正是
   `native-v0.2.0` 首发包里发生的事：客户端报
   `no progress and no connected peers for 180s`，而镜像本身完好。（那是当时
   的字面报错；现在的窗口是 30 秒，见 `ClientOptions::stall_timeout_seconds`。）

所以补丁用一个 `std::set<std::string> ns_owned_seeds` 记录**本函数**创建过的
seed URL（不是"本次调用"创建的），`ns_owned_seeds.count(base) != 0` 才
`resize(..., false)` 与 `set_bit()`；`ns_paths[file] = rel_path` 两种情况都写。
判据不能用"`have_files` 是否为空"（空恰好是"全部"），也不能用容器尺寸的
**前后差**（那只回答"本次调用新建了吗"）。

回归测试三个，缺一不可：

* `ns_web_seeds_cover_every_file` —— 两文件 torrent，断言掩码覆盖每一个真实
  文件。旧代码在这里给出 `1000…`，修好后是全 1。期望值必须按
  `fs.file_range()` + `fs.pad_file_at(i)` 算，**不能硬编码**：pad 文件会插在
  真实文件之间，本例实测掩码是 `1010` 而不是 `11`。
* `ns_web_seeds_preexisting_keeps_all_files` —— 预置 `p.url_seeds` 同 URL，
  断言掩码保持空串（= 全部文件）。
* `ns_web_seeds_existing_url_seed_not_downgraded` —— 只断言"种子数量为 1"的
  版本，保留作为冒烟；它**抓不到**上面的缺陷（降级后数量仍是 1），所以不能
  作为唯一回归。

为了让测试能看见掩码，补丁还给 `aux::torrent` 加了
`ns_web_seed_masks()`（`aux_` 不在 ABI 内）。`url_seeds()` 只暴露 URL，看不出
一个种子是"全部"还是"一个"，这是当初这个缺陷能溜过去的原因。读它必须
`post()` 到 session 线程——`aux::torrent` 非线程安全，在测试线程直接读会让
**其它**用例随机崩。

留作上游化讨论的**更彻底方向**（本次不做）：给 `web_seed_t` 一个显式的
`have_all_files` 语义位，或让 `have_files` 用 `std::optional` 表示
"未指定 = 全部"，把"空位图 = 无文件"和"无位图 = 全部文件"分开。这需要改上游
代码，适合与上游化一起做；`f61b2fbf0` 是与之兼容的过渡形态（按 URL 记录「本函数创建的种子」，不动既有种子的空位图语义）。

### 2. fork 的回归测试从未在 SDK 实际使用的 ABI 下编译过

**问题。** fork 的 CI（`.github/workflows/nodestone.yml`）用
`-Ddeprecated-functions=OFF` 配置，而 libtorrent 的 `CMakeLists.txt:743-746`
把这个选项映射成 ABI 版本：

```cmake
target_optional_compile_definitions(torrent-rasterbar PUBLIC FEATURE NAME deprecated-functions DEFAULT ON
	ENABLED TORRENT_ABI_VERSION=2
	DISABLED TORRENT_ABI_VERSION=100)
```

即 `deprecated-functions=OFF` ⇒ `TORRENT_ABI_VERSION=100`。而 SDK 的
`CMakeLists.txt:185-186` 在 `NODESTONE_LIBTORRENT_DEFINITIONS` 里固定写
`TORRENT_ABI_VERSION=2`（与 `native-release.yml` 编出来的库一致——那两个工作流
根本不传 `-Ddeprecated-functions`，默认值就是 `ON` ⇒ ABI 2）。两者对
`add_torrent_params::ti` 的类型定义不同
（`include/libtorrent/add_torrent_params.hpp:123-127`）：

```cpp
#if TORRENT_ABI_VERSION < 4
		std::shared_ptr<torrent_info> ti;
#else
		std::shared_ptr<torrent_info const> ti;
#endif
```

而 fork 的测试辅助函数（`test/test_nodestone.cpp:260`，即在
`cfdf9e5b6` 里的形态；`405eed1a8` 之后已带 ABI 分支）签名是
`torrent_handle ns_add(session& ses, std::shared_ptr<torrent_info const> const& ti)`，
在 `:263` 直接 `p.ti = ti;`。

**复现。** 在 ABI 2 下编译该测试即失败：

```text
test/test_nodestone.cpp:263:24: error: no match for 'operator=' (operand types are
'std::shared_ptr<libtorrent::torrent_info>' and 'const std::shared_ptr<const libtorrent::torrent_info>')
```

同一份文件在 `TORRENT_ABI_VERSION=100` 下 `-fsyntax-only` 通过。

**为什么 CI 没发现。** fork 的 `nodestone.yml` 只在自己那套配置下编译自己那份
测试，用的 ABI 恰好是 100，永远踩不到。SDK 的 `ci.yml` / `native-release.yml`
虽然用 ABI 2 编 libtorrent，但只编库和 SDK，**不编 fork 的测试**
（`build_tests=OFF`）。两套流水线各看一半，接缝正好落在缺陷上。

**后果与约束。** fork 那 779 行 NCP 回归测试（含 `ns_metadata_*`、
`ns_web_seeds_*`、`ns_source_filter_*`）在此前**从未在 SDK 实际使用的 ABI 下验证过**。
因此在那之前：**说「fork 的测试全绿」必须加限定语——「在其自身 CI 的 ABI 配置下
（`TORRENT_ABI_VERSION=100`）全绿」**。这不影响库本身的行为（缺陷在测试代码里，
不在 `src/`），但它削弱过"fork 是唯一真相"这句话的证据强度：唯一一套针对
NCP 行为的自动化断言，和真正出货的二进制不在同一个 ABI 下。fork 的
`405eed1a8` 之后这个缺口已经补上，**且锁文件 pin 已于 2026-12-01 移到该提交**，
所以构建链上不再需要 `fork-pending` 里的那份补丁。

**修复（已进 fork）。** fork 的 `405eed1a8` 直接给
`test/test_nodestone.cpp` 的 `p.ti = ti;` 加上了与上游一致的 ABI 分支：

```cpp
#if TORRENT_ABI_VERSION < 4
		p.ti = std::const_pointer_cast<torrent_info>(ti);
#else
		p.ti = ti;
#endif
```

实测 fork 这个提交在 `-Ddeprecated-functions=ON`（ABI 2）下完整重编
`test_nodestone` 并跑 20 次：**20/20 通过**。

> **`cmake/fork-pending/libtorrent-abi2-test.patch` 已于 2026-12-01 删除。** 它修的是
> 旧 pin 的 `cfdf9e5b6`，那个提交里还没有这段分支。`cmake/libtorrent-ns.lock`
> 移到 `405eed1a8` 之后，这份补丁 apply 失败（`fetch-libtorrent.sh` 会 die），
> 所以按 `cmake/fork-pending/README.md` 的退出条件（fork 合入即删）移除了它。
> `libtorrent-have-files.patch` 在 2026-12-04 随 fork 的 `f61b2fbf0` 合入而删除，
> 至此 `cmake/fork-pending/` 是空目录（`libtorrent-cert-store.patch` 于 2026-12-03
> 随 fork 的 `7e53019e7` 合入而删除，见下一条）。

### 3. `SSL_CTX_set_cert_store()` 会顶掉默认信任锚——**已在 fork 修掉**

**问题。** `session_impl::start_session()` 在 Windows 上的顺序是：

1. `m_ssl_ctx.set_default_verify_paths()` —— 从 TLS 后端编译进去的路径装载
   信任锚；
2. 新建一个 `X509_STORE`，把 Windows `ROOT` 证书库导入进去；
3. `SSL_CTX_set_cert_store(ssl_ctx, store)` —— **无条件**把第 2 步那个 store
   装上去。

`SSL_CTX_set_cert_store()` 的语义是**替换**（并接管所有权），所以第 1 步装进
上下文的那些锚点在第 3 步全部被丢掉。最终生效的信任集只有"ROOT 导入"这一份。

fork `405eed1a8` 的 `src/session_impl.cpp:584-615` 就是上游原样的这三步
（`X509_STORE* store = X509_STORE_new();` 在 `:592`，
`SSL_CTX_set_cert_store(ssl_ctx, store);` 在 `:615`），
`grep -c SSL_CTX_get_cert_store` 当时是 0。**现在不是了**：`7e53019e7` 改成
先 `SSL_CTX_get_cert_store(ssl_ctx)` 取已有的 store（`src/session_impl.cpp:604`），
只有在它为 `nullptr` 时才 `X509_STORE_new()`（`:606`），末尾
`if (own_store && store) SSL_CTX_set_cert_store(...)`（`:628`）。

**实测数据**（Windows 10 / MSYS2 `ucrt64`，OpenSSL 3.6.2，本机测得）：

| 量 | 值 |
| --- | --- |
| `SSL_CTX_set_default_verify_paths()` 之后的信任锚 | **121** |
| 从 `ROOT` 成功导入的证书 | 59（`X509_STORE_add_cert` 成功 59） |
| 导入后的新 store 里的信任锚 | **56** |
| 替换之后实际生效 | 56（原 121 个全部丢失） |

所以在这台正常账户的机器上，替换的代价是 **121 → 56**。而在
`CertOpenSystemStoreA()` 返回 `NULL` 的场合（非交互 / 受限账户，
`GetLastError() == 5` 拒绝访问），导入是 0 张，替换上去的是空 store，
信任锚直接变成 **0** —— 每一次 HTTPS Web 种子握手都会失败，报
`unable to get local issuer certificate`。

注意 56 < 59：`ROOT` 库里同一个主题的多张证书在导入时会被
`X509_STORE_add_cert()` 按主题去重，所以导入张数不等于可用锚点数。

**为什么这一条比前两条更要紧。** 前两条要特定部署形态才触发，这一条在
**每一台 Windows 机器上都会发生**，而且现在没有兜底：SDK 已经不再搜索或附带
任何 CA bundle，两段都只从操作系统信任库取锚点（见
[`design/http-stack.md`](design/http-stack.md) 的「TLS 根证书」）。
所以正常账户上下限是 121 → 56，受限账户下直接归零、每次握手都失败。

**处置：已修在 fork 里，随 pin 进入构建。** fork 的 `7e53019e7`
（"fix(ssl): import the Windows ROOT store into the context's store instead of
replacing it"）就是这一条：`SSL_CTX_get_cert_store()` 就地追加、只在没有 store
时才新建、并且 `if (own_store && store) SSL_CTX_set_cert_store(...)`。
`cmake/libtorrent-ns.lock` 的 pin 已移到它，原先那份
`cmake/fork-pending/libtorrent-cert-store.patch` 随之删除。

这就是 `fork-pending/` 的退出条件在真实工作里的样子：修复合入 fork、pin 移动、
补丁删除，三者是同一个动作。三份补丁都走完了这条路，**目录现在是空的**——
`scripts/fetch-libtorrent.sh` 对空目录输出
`fork_pending_patches: []` 与 `fork_pending_patches_count=0`，
`scripts/gen-native-json.py` 也要求这个键必须存在（缺键视为错误），所以
「没有补丁」本身是一件在发布包里看得见的事实。下面关于这类文件的定位说明仍然
成立，只是暂时没有文件适用。

关于这类文件的定位，有四点是刻意设计出来的：

* **apply 由 `scripts/fetch-libtorrent.sh` 统一负责，不在 `CMakeLists.txt` 里。**
  构建输入只有一个所有者。脚本按 `LC_ALL=C` 排序依次 `git apply`，任一失败即
  die——所以"pin 的提交"和"补丁集"要么一起成立，要么构建直接失败，不存在
  静默跳过。
* **它是被记录、被校验的输入，不是暗改。** 每个补丁的文件名与 sha256 都写进
  `<DEST>/.pin.json`，并出现在发布包的 `native.json` 的
  `fork_pending_patches` 字段里（现在是空数组）。任何人拿到发布包都能反推出
  "这个二进制是 `f61b2fbf0`，没有未合入的补丁"。
* **每份都有独立的退出条件。** 锁文件 pin 的提交带上某个修复之后，删掉对应
  那一个文件即可；`--check` 失败就是"fork 已经动过这段"的信号。
* 这和「消除三份真相」不冲突：被删掉的那份 `libtorrent-nodestone-webseed.patch`
  是**整套改动的第二份副本**（和 fork 双向漂移、没人验证、却被文档当成
  "完整的替代品"教给读者）。`fork-pending/` 是**逐条未合入修复的最小补丁**，
  消费者只有 `fetch-libtorrent.sh` 一个、每条的语义与退出条件都写在
  `README.md` 里，并且会进 SBOM/`native.json`。区别不在于"是不是文件"，
  而在于"是不是第二份真相"。把修复藏起来（只写文档不生效）反而是更糟的选择：
  那等于明知有缺陷还让二进制带着它出货。

### 4. 变基触点清单

如果将来把 fork 变基到更新的 libtorrent，需要重新对齐的是上面那 12 个源码
文件。`ns_no_proxy` 那三处（`parse_url` 的匹配器、`web_connection_base` 的
代理副本、`torrent.cpp` 的四个调用点）是彼此耦合的：只搬其中一处会让"请求行
用绝对 URI"与"带不带 `Proxy-Authorization`"重新各自推导，也就是回到本补丁要
避免的那个凭据泄露形态。`ns_web_seed_stall_*` 同理：`settings_pack` 里的四个
枚举项与 `src/torrent.cpp` 里读它们的扫描是一体的，只搬设置就等于交出一组没人
读的旋钮——客户端会以为自己配了"15 秒放弃死源"，实际什么也没发生。唯一脆弱的
编辑是 `aux_/torrent.hpp` 中 `_GLIBCXX_DEBUG` 下的手写移动
赋值——它必须与 `web_seed_t` 的字段列表保持同步，而该字段列表只在一个
`#if` 分支里出现，普通编译（release、CI）根本不会检查它。

## 上游化

该变更刻意保持最小且自包含。它有可能作为通用的"每文件 Web 种子 URL 模板"功能上游化，但 Nodestone 特定的键名（`ns-schemes`、`ns-mirrors`）使其目前仍是本地补丁。`ns_source_filter` 的命名同样偏产品化，上游化时应改成更中性的名字（例如按 `url_seed_filter` 的方向），或者干脆不带上游、只在 fork 里维护。
