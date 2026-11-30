# libtorrent 补丁

该 SDK 通过 **libtorrent-rasterbar 2.1.3.0** 使用 BitTorrent v2。开箱即用的话，libtorrent 对 Nodestone 一无所知，而且它的三个内建假设对 NCP 种子来说是错误的：

1. **它在每个文件路径前加上 `info["name"]`。** libtorrent 对多文件种子的 `file_path()` 是 `<save_path>/<info name>/<path inside torrent>`。Nodestone 种子的 `file tree` 已经以源**主机名**开头，因此真实 URL 是 `<scheme><host>/<subpath>`——种子名称没有插足之地。
2. **它只服务列在种子顶层（`url-list`）或传给 `add_torrent_params::url_seeds` 的 Web 种子。** Nodestone 将镜像列表保留在 info 字典*内部*，位于 `info["ns-mirrors"]` 中，将 scheme 列表保留在 `info["ns-schemes"]` 中，因为它们是已签名种子标识的一部分，客户端不得重新计算。
3. **它每个 Web 种子只有一个 URL。** Nodestone 希望同一个文件有多个源：官方主机加上任意镜像，并行请求或作为回退。

补丁恰好教会 libtorrent 这三件事，再加上一处 TLS 证书定位的修正，仅此而已。它是**六个文件中 396 行插入、11 行删除**，全部为增量式：原版种子的行为与之前完全一致。其中五个文件是 WebSeed 拼接本身，第六个（`src/session_impl.cpp`）是 Windows 上的 TLS 证书定位修正，见下文。

补丁文件位于
[`cmake/patches/libtorrent-nodestone-webseed.patch`](../cmake/patches/libtorrent-nodestone-webseed.patch)。
如何应用见 [`building.md`](building.md) 第 1 节。

## 每个文件改了什么

### `include/libtorrent/torrent_info.hpp`

为 `torrent_info` 增加四个公共访问器和四个私有成员：

```cpp
std::vector<std::string> const& ns_schemes() const;      // info["ns-schemes"]
std::map<std::string, std::vector<std::string>> const& ns_mirrors() const;  // info["ns-mirrors"]
bool has_ns_metadata() const;                            // 任一键存在
std::vector<std::vector<std::string>> const& ns_file_paths() const;         // 原始叶子路径
```

`ns_file_paths()` 是最重要的一个：它是每个文件的**未转义、未清理**路径，拆分为段，与种子 `file tree` 中出现的完全一致。`file_storage` 无法提供这个，因为它已经将路径通过 `sanitize_append_path_element()` 处理过（该函数会重写 Windows 上非法的字符）并在前面加上了种子名称。重建 URL 需要原始字节。

### `src/torrent_info.cpp`

* `extract_files2()`——遍历 v2 `file tree` 的函数——获得一个可选的 `std::vector<std::vector<std::string>>* ncp_paths` 输出参数，以及其 `stack_frame` 上的一个 `raw_path` 字段。当到达每个叶子时，它将原始段追加到 `m_ns_file_paths`。当参数为 `nullptr` 时行为不变。
* `parse_info_section_impl()` 读取 `info["ns-schemes"]`（字符串列表）和 `info["ns-mirrors"]`（主机 → 前缀列表的字典），忽略格式错误的值而不是使种子失败，并设置 `m_has_ns_metadata`。
* `extract_files2()` 调用点传入 `&m_ns_file_paths`。

### `include/libtorrent/aux_/torrent.hpp`

向 `aux::web_seed_t` 添加一个字段：

```cpp
std::map<file_index_t, std::string> ns_paths;  // 文件索引 -> 已编码路径
```

…并在仅在 `_GLIBCXX_DEBUG` 下存在的手写移动赋值中镜像它。它还声明了 `void torrent::add_ns_web_seeds();`。

### `src/torrent.cpp`

这是补丁的核心。

* 四个辅助函数规范化种子的元数据：`ns_normalize_scheme`（修剪、去掉尾部 `:`/`/`、转小写、回退到 `https`）、`ns_normalize_prefix`（修剪、去掉尾部 `/`）、`ns_normalize_host`（修剪 + 转小写）和 `ns_escape_subpath`（跳过主机段，然后对每个剩余段执行 `escape_path()` 并用 `/` 连接）。
* `torrent::add_ns_web_seeds()` 遍历每个真实（非 pad）文件，并为每个不同的 `(host, scheme)` 和 `(host, mirror-prefix)` 对添加一个**临时** Web 种子，其基础 URL 为 `<scheme>://<host>/` 或 `<prefix>/`。它记录 `web->ns_paths[file] = <escaped subpath>`，以便请求构建器知道确切路径，并设置 `web->have_files`，使该种子只被请求它能提供的文件。pad 被跳过，密集的 `ns_file_paths` 向量用其自己的游标遍历，而不是按 `file_index_t` 索引（pad 会使两者错位）。
* `torrent::init()` 在元数据完成后调用 `add_ns_web_seeds()`。这涵盖了“种子文件预先提供”和“元数据从 swarm 到达”（磁力链接）两条路径，因为 `set_metadata()` 会重新运行 `init()`。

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

这一处与 NCP 协议无关，是**运行时环境的修正**，但没有它，Nodestone 种子在 Windows 上完全无法下载。

libtorrent 在 `session_impl::start_session()` 里做两件事来决定 HTTPS Web 种子信任哪些根证书：

* `SSL_CTX_set_default_verify_paths()` —— 走 TLS 后端编译期烧进去的路径。MSYS2 的 OpenSSL 把它编译成 `/mingw64/etc/ssl/certs/ca-bundle.crt`，这个路径在 Windows 上会按**当前盘符**解析，于是变成 `D:/.../etc/ssl/certs/ca-bundle.crt` 之类，几乎必然不存在。
* 在 Windows 上再尝试 `CertOpenSystemStoreA(0, "ROOT")` 导入系统证书库。实测在 libtorrent 的启动路径里这个调用会返回 `NULL`（`GetLastError() == 5`，拒绝访问），导入的 `X509_STORE` 是空的。

两者叠加的结果是：会话没有任何可信根证书，所有 HTTPS Web 种子在握手阶段就 `certificate verify failed`，而 `libtorrent` 2.1 的 `settings_pack` 并没有可以注入 CA 的选项，客户端无从补救。

上游这里还有第二个缺陷，它把"默认路径不可用"放大成"一条根证书都没有"：那段代码**新建**一个 `X509_STORE`，导入系统证书库，然后无条件调用 `SSL_CTX_set_cert_store()`。这个函数会**替换**掉上下文原有的证书库，而那个库里正装着 `SSL_CTX_set_default_verify_paths()` 刚刚找到的证书。于是即使默认路径本身可用（例如用户已经设了 `SSL_CERT_FILE`），只要 `CertOpenSystemStoreA()` 失败，替换上去的空 store 就会把这些信任锚全部丢弃。

补丁把这一段改成向**上下文已有的** store 里导入：

```cpp
X509_STORE* store = SSL_CTX_get_cert_store(ssl_ctx);
bool const own_store = store == nullptr;
if (own_store) store = X509_STORE_new();
if (store) { /* 原有的 CertOpenSystemStoreA 导入循环，逐字未改 */ }
if (own_store && store) SSL_CTX_set_cert_store(ssl_ctx, store);
```

只有上下文原本没有 store 时才新建并安装（这种情形下 `set_cert_store()` 是必需的），否则就地追加。修好之后 `SSL_CTX_set_default_verify_paths()` 的结果不再被摧毁，OpenSSL 自带的 `SSL_CERT_FILE` / `SSL_CERT_DIR` 也就恢复了作用。

补丁紧接着读取环境变量 `NODESTONE_CA_BUNDLE`、`CURL_CA_BUNDLE`、`SSL_CERT_FILE`（按顺序取第一个非空的），对命中的路径调用 `m_ssl_ctx.load_verify_file()`。这一块**不再是绕过上游缺陷的补丁**：它现在是一层显式的、与 TLS 后端无关的定位机制，用来覆盖上面"编译期路径在 Windows 上按盘符解析"的问题，因此不依赖任何执行顺序——`load_verify_file()` 追加到既有 store，失败时只设 `error_code` 而不动 store。

另外 `abort_stage2()` 里的 `m_disk_thread->abort(false)` 改成了 `abort(true)`：默认的 `false` 意味着磁盘 I/O 线程被 detach 而不是 join，会话析构返回时它们可能还活着，进程内反复创建/销毁会话（例如一次下载多个版本）时偶发在退出阶段崩溃。

## 为什么不复用现有的重定向机制？

`web_seed_t::redirects` 已经将 `file_index_t` 映射到替换路径，理论上 SDK 可以预先填充它而不是添加 `ns_paths`。没有这样做的两个原因：

* `redirects` 的值来自 HTTP `Location:` 头，并且始终被视为**服务器绝对**路径（前导 `/`），因此它们替换整个请求目标（包括基础路径）。Nodestone 路径相对于种子的基础 URL（`<scheme>://<host>/` + 子路径），不适合。
* `redirects` 也由重定向处理器在运行时写入；与静态派生的路径共享它会导致两者互相覆盖。

单独的映射使两个关注点保持分离，并且在 `write_request()` 中只需一行分支。

## 验证补丁是否生效

构建会针对头文件编译一个探测程序（见 `CMakeLists.txt`）并打印以下之一：

```
-- libtorrent         : Nodestone patch detected (ns-schemes/ns-mirrors supported)
```

或一条警告，说明不会使用 Web 种子。端到端测试
`downloads_through_the_mirror_web_seeds` 更进一步：它断言源站和镜像循环各自收到对其自身文件的请求，并且没有任何请求路径包含种子名称（`minecraft-1.21-full`）。如果任一断言失败，补丁未生效。

## 上游化

该变更刻意保持最小且自包含。它有可能作为通用的“每文件 Web 种子 URL 模板”功能上游化，但 Nodestone 特定的键名（`ns-schemes`、`ns-mirrors`）使其目前仍是本地补丁。如果你变基到更新的 libtorrent，接触点恰好是上述六个文件；唯一脆弱的编辑是 `aux_/torrent.hpp` 中的 `_GLIBCXX_DEBUG` 移动赋值，它必须与 `web_seed_t` 的字段保持同步。