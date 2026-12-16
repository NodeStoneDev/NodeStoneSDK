# HTTP 传输

本篇是 SDK 出网链路的设计参考：TLS 信任锚从哪来、代理怎么配置、压缩怎么协商与
解码。日常接入不需要读它：代理与 TLS 对调用方不可见，出问题时按文末「故障
排除」查，错误码见 [`../c-api.md`](../c-api.md)。

## TLS 根证书

SDK 有**两条独立的 TLS 链路**，两边都以操作系统自己的信任库为唯一信任
来源：没有随包的 CA 证书文件，也没有需要配置的 bundle。

### A 段：`HttpClient`（清单、`.torrent`、raw_file、镜像探测）

`HttpClient` 的 `ssl::context` 只从这两步装载信任锚，**每一步都是追加**，
任何一步失败都不影响已装载的部分：

1. OpenSSL 编译期默认路径（`set_default_verify_paths()`）。Unix 上这通常
   就够了；Windows 上一般找不到东西。
2. Windows **ROOT 证书库**：用 `CertOpenSystemStoreA(0, "ROOT")` 枚举，每张
   证书经 `d2i_X509()` 后 `X509_STORE_add_cert()` 加进
   `SSL_CTX_get_cert_store()` 返回的那一个 store。**不调用
   `SSL_CTX_set_cert_store()`**——它是替换语义，会把第 1 步刚装载的锚点整个
   丢掉（libtorrent fork 早年正是踩了这个坑）。受限账户下
   `CertOpenSystemStoreA()` 返回 NULL（`GetLastError() == 5`），此时该步
   静默跳过，不作致命错误。

本机实测（OpenSSL 3.6.2 / Windows 10）：仅第 2 步导入 **59** 张系统根证书，
`www.example.com` 与 `piston-meta.mojang.com` 的完整校验链均通过
（`X509_V_OK`）。`HttpClient::get()` 对
`https://piston-meta.mojang.com/...`、`https://www.example.com/`、
`https://api.github.com/` 均返回 200。
同时 `self-signed.badssl.com`、`expired.badssl.com`、`wrong.host.badssl.com`
仍然被拒绝（`certificate verify failed`），说明放宽的只是锚点来源，不是
校验本身。

TLS 校验使用操作系统的信任库，没有需要配置的 bundle：SDK 不读
`NODESTONE_CA_BUNDLE` / `CURL_CA_BUNDLE` / `SSL_CERT_FILE`，也不在
DLL 所在目录或平台默认路径里搜索任何 CA 文件。

`ErrorCode::CaBundleMissing`（C ABI 的 `NS_ERROR_CA_BUNDLE_MISSING`，值 **42**）
的枚举值保留不动（C ABI / Java / .NET / Rust 都绑了这个数字），只是为了 ABI
兼容：TLS 不再读任何 bundle，`Client::create()` 也不会因为它拒绝创建客户端。

### B 段：libtorrent 的 HTTPS Web 种子

这条链路走 fork 自己 `lt::session` 的 `m_ssl_ctx`，与 `HttpClient` 完全
无关。

信任锚的装载方式**曾经**是个缺口，现在已修在 fork 里：pin 的提交之前，
`start_session()` 先 `set_default_verify_paths()` 再用
`SSL_CTX_set_cert_store()` 装一个私有 store——那是替换而非合并语义，常规
Windows 账户下 121 个锚点塌成 56 个，`CertOpenSystemStoreA` 本身失败时（受限
或非交互账户，`GetLastError() == 5`）直接归零。现在改为往 context 已有的 store
里导入，只有确实没有 store 时才自建。修复随 `cmake/libtorrent-ns.lock` 的 pin
一起进来（`7e53019e7`），不再是一份 `cmake/fork-pending/` 补丁。

发行包不再附带 `ca-bundle.crt`，SDK 的 `Client::create()` 也不再向环境发布任何
bundle 路径：两段都只从操作系统信任库取信任锚，没有 bundle 可以配置。B 段的锚点
合并修复已随 fork 的 pin 进入构建（`7e53019e7`），所以受限账户下也不再需要 bundle
兜底；`native-release.yml` 与 `nodestone-sys/build.rs` 里不再有与 bundle 相关的
打包或校验步骤。

## HTTP 代理

SDK 有两条完全独立的网络链路，两条都读同一套代理环境变量：`HttpClient`
（清单、`.torrent`、raw_file、镜像探测）和 libtorrent 的 web 种子。前者按 curl
的约定实现得比较完整（CONNECT、逐跳处理、重定向预算），后者只能利用
libtorrent 的 `settings_pack::proxy_*`——它是 **session 级**的，没有 per-torrent
覆盖，也没有 `no_proxy`，所以豁免是在 fork 里按每条 web 种子单独判定的。

环境变量优先。未设置代理环境变量时，Windows 上两条链路回退到当前用户的静态系统
代理（注册表 `Internet Settings` 的 `ProxyEnable` / `ProxyServer` /
`ProxyOverride`）；Linux 与 macOS 只用环境变量。`NODESTONE_SYSTEM_PROXY=off`
可关闭 Windows 系统代理回退。`AutoConfigURL`（PAC）不评估，检测到就明确报错；
静态 `ProxyServer` 支持全局 `host:port` 与 `http=...;https=...` 分 scheme 写法，
`socks=` 明确报不支持；`ProxyOverride` 支持分号/逗号、`<local>`、`*` 通配、域名
后缀与可选的端口。

### 变量与优先级

| 目标 | 依次尝试 | 说明 |
| --- | --- | --- |
| `http://` | `http_proxy` → `HTTP_PROXY` → `all_proxy` → `ALL_PROXY` | 小写优先 |
| `https://` | `https_proxy` → `HTTPS_PROXY` → `all_proxy` → `ALL_PROXY` | 小写优先 |

`HttpClient` 严格按目标 scheme 选；引擎只有一份设置，所以按
`https_proxy` → `HTTPS_PROXY` → `http_proxy` → `HTTP_PROXY` → `all_proxy` →
`ALL_PROXY` 的顺序取第一个，`https_proxy` 优先是因为它覆盖面更广（TLS 源）。
两条链路的 `no_proxy` 语义完全一致。

* **小写优先**：两个大小写形式都存在时用小的那个，这是 curl 的选择，也让
  "全局设了 `HTTP_PROXY`、只想给这一个进程换掉"成为可能。
* **空串等于未设置**：`http_proxy=` 不会把请求导向空地址，而是当作没配，
  继续往下找。这样"临时清掉"不必 `unset`。
* **`http://` 前缀可有可无**：`proxy.corp:3128` 与
  `http://proxy.corp:3128` 等价；省略端口时按 http 默认的 80。
* **支持的 scheme 是 `http://`（可省略）、`socks5://` 与 `socks5h://`**。
  省略端口时 HTTP 按 80、SOCKS5 按 1080。值是 `socks4://`、`https://`（代理
  自身走 TLS）或其他 scheme 时，请求**直接失败**并说明原因，不会退回直连——
  绕过运维设定的代理把流量发到外网，比失败更糟。

### `no_proxy`

逗号分隔，大小写不敏感，命中就走直连：

* `*` 匹配一切，等于关掉代理；
* `example.com` 匹配 `example.com` 本身和它下面的所有子域（`cdn.example.com`），
  但**不**匹配 `notexample.com`，也不匹配 `example.com.evil.net`——按标签边界
  比对，不做裸后缀匹配；
* 前导点 `.example.com` 与 `*.example.com` 都是同一意思，写不写都行；
* `example.com:8080` 只在该端口命中，`example.com` 则任意端口都命中。

`no_proxy` 的判定在解析代理值**之前**完成，所以一个写坏的代理变量不会连累
被排除的内网主机——它照样直连。

**`127.0.0.1` / `localhost` 不会被自动绕过。** 设了代理，连本地源也会走代理。
这是 curl 的语义，不是缺陷：代理端口在 loopback 上是真实部署（SSH 隧道、本机
sidecar 都这么用），自动豁免会让那类部署静默失效。要在本地开发时直连，显式写
`no_proxy=127.0.0.1,localhost`。

这一条对 SDK 自己的端到端测试同样成立，所以 `tests/e2e/e2e_test.cpp` 在启动
本地源之前会清掉全部八个代理变量并设置 `NODESTONE_SYSTEM_PROXY=off`
（`clear_proxy_environment()`）。否则开发者 shell 里导出的代理或 Windows 系统
代理会让整套用例全部报"连不上代理"。

### 引擎侧的 `no_proxy`：一条种子一个判定

libtorrent 的代理是 session 级设置，但一个 Nodestone torrent 按协议就带着
**每个 host 一个 HTTP 源**：它的 origin，加上 `ns-mirrors` 里的每个前缀；同一个
session 里还可能有来自不同 origin 的 torrent。所以"这个 host 走不走代理"只能在
建每条 web 种子连接时判，不能交给引擎。

fork 为此加了 `settings_pack::ns_no_proxy`（字符串，语法与本节的 `no_proxy`
相同），在 `torrent_engine.cpp` 里由同一批环境变量填入。命中的种子会：
TCP 直连目标、请求行用 origin-form、并且**不**带 `Proxy-Authorization`——
最后一条是关键，否则代理凭据会被送给源站。

对等体（peer）与 tracker 连接不受影响：`ns_no_proxy` 说的是 torrent 自己指定的
HTTP 源，不是 swarm 连通性。

一个引擎侧的副作用值得知道：一旦配了代理，libtorrent 会按
`proxy_peer_connections` 改开一个代理用的 UDP 监听 socket，BT 的入站形态随之
变化。对以 web 种子为主的 Nodestone 下载影响可接受，但如果同一进程既做种又
要求 BT 入站可连，就把 `no_proxy` 写全、或干脆别在设了代理的 session 上做种。

### 两种代理方式

* **`http://` 目标**：请求行用绝对 URI 形式
  （`GET http://host/path HTTP/1.1`），TCP 连到代理。
* **`https://` 目标**：先发 `CONNECT host:443 HTTP/1.1` 建隧道，代理回 2xx
  之后在同一条 TCP 流上做 TLS 握手。**SNI 和证书校验都针对目标主机，不是
  代理**，所以中间人拿不到明文；隧道内的请求回到 origin-form，不再带代理
  凭据。代理回非 2xx（例如 407）时错误信息里带上状态码。

### 代理认证

`http://user:pass@proxy.corp:3128` 里的 userinfo 会生成
`Proxy-Authorization: Basic <base64>`。凭据**只花在 CONNECT 上**，不进隧道
内部，代理看不到它转发的请求内容。用户名和密码都支持百分号转义
（`p%40ss` 之类）。

### 诊断

`Client::diagnostics()` 会多两行：

```text
  proxy:         http://proxy.corp:3128 (from https_proxy)
  web seed proxy: proxy.corp:3128
```

`proxy:` 是 `HttpClient` 认的值（from 后面是命中的变量名）。`web seed proxy:`
是引擎实际生效的代理，只写 `host:port`，有用户名时追加
`(authenticated)`，**从不含密码**；没配代理时是 `none`。引擎拿到的一个坏值
不会被藏起来——那一行会写成 `none (configured proxy unused: <原因>)`，因为
客户端仍能下载（走直连），静默降级才是真正的问题。

密码永远打成 `***`，用户名保留——用户名不是秘密，而且能告诉支持人员是哪个
账号被代理拒了。值是坏的 scheme 时，这一行直接写出原因，与请求失败的信息
一致。

### 既有契约在代理路径上同样成立

* **CONNECT 的时间算在连接预算里**（`connect_timeout`），不是总预算。一个
  接得住 TCP 却永不回应 CONNECT 的代理，算"连得慢"，不算"传得慢"。
* **整条重定向链共用总预算**（`total_timeout`），代理路径不会让预算翻倍。
* 低速中止：响应体超过 5 MiB 时，`total_timeout` 窗口内的字节进展不足 `max(64 KiB, 16 KiB/s × 窗口)` 即失败；32 MiB 文档响应上限、最多 8 次重定向不变。连接/传输瞬时失败与 429/502/503/504 最多重试 2 次（遵循 `Retry-After`，上限 10 秒）。
* 连不上代理时报的是"连不上代理 `host:port`"，不会误报目标源不可达。

### 没做的事

* **SOCKS4 / SOCKS4a**：只支持 SOCKS5（`socks5://` / `socks5h://`）；配了
  `socks4://` 会明确报错。引擎侧仍使用 libtorrent 的 HTTP/HTTPS 代理设置，
  无法配置 SOCKS5 web 种子代理，诊断中会说明配置未被采用。
* **`https://` 形式的代理**：代理自身走 TLS 需要额外一层 TLS，当前不支持，会
  明确报错。
* **PAC / WPAD 自动配置**：要嵌一个 JS 引擎，代价远超收益；检测到
  `AutoConfigURL` 会明确报错，不会静默直连。
* **Linux / macOS 的系统代理**：只读环境变量；Windows 静态系统代理支持见上。

## HTTP 压缩（`Accept-Encoding`）

`HttpClient` 发出的**每一个**请求都带 `Accept-Encoding: gzip, deflate`，解压在
`src/inflate.cpp` 里，用的是 zlib 本身。

为什么值得开：SDK 拉的东西重复度极高——NSCI 载荷大半是同样几个输入的派生
产物，清单源发的 JSON 是文本、压缩比常常一个数量级——而镜像的吞吐才是会话里
真正变化的部分。压缩省下的是那一段。

### 解码在做什么

* `gzip` / `x-gzip`：按 RFC 1952 解，zlib 校验 CRC32 与 ISIZE 尾部。
* `deflate`：RFC 9110 说是 zlib 包装（RFC 1950），但线上相当一部分服务器发
  裸 deflate（RFC 1951）。两者**按头两个字节区分**（CM=8、CINFO≤7、BE 字模
  31），两种都收。这个嗅探是单向的：判成 zlib 就只按 zlib 解，判错时报错而
  不是改口去试另一种——反过来的误判会静默产出垃圾字节。
* 多重编码（`gzip, gzip`）按头部顺序**逆序**剥。
* `identity` 与缺头部都表示"原样"。

失败即失败，不留"看起来合理"的半成品：流截断（`ended before the stream
did`）、CRC 不符（`cannot decode the gzip-encoded body`）、标签与内容不符、
流结束后还有字节，全部让这次传输失败，而不是把短了的字节交给清单解析器或
写进 piece 缓存。

### 拒绝不是自己请求的编码

收到 `br`、`zstd` 之类没在 `Accept-Encoding` 里出现过的编码时直接失败，而不是
存下来。这类响应要么来自会自作主张改编码的中间层，要么来自配置错乱的源；两种
情况下把字节当成载荷都是错的。

### 解压炸弹

解析器的 `body_limit`（`get` 默认 32 MiB）数的是 **socket 上的字节**，看不到
解压后的体积，所以解码器另有一份计数：解出的字节数超过同一个上限即失败
（`the decoded body is larger than the configured limit of N bytes`）。

### 进度与 `Content-Length`

`Content-Length` 是线上字节数，解压后对不上。响应一旦带编码，`on_total`
回调拿到的就是 `-1`（长度未知），而不是一个会让进度条跑过 100% 的数字。
低速中止用的仍然是线上字节数。

### 与 `Range` 的关系

SDK 的 HTTP 请求不设 `Range`（分片由 libtorrent 的 Web 种子那条腿做，不走
`HttpClient`）。e2e 的本地源在收到 `Range` 时也不会压缩，因为字节区间寻址的是
资源本身，编码之后偏移就没有意义了——那条规则写进了本地源，作为一项回归检查。

### 构建期不变式

zlib 是**硬依赖**：`find_package(ZLIB REQUIRED)`，缺了配置阶段直接失败。
没有"悄悄不发 `Accept-Encoding`"这条退路——那样的构建看起来和正常的完全一样，
代价要等到有人抱怨"CDN 慢"才显形。

`NODESTONE_SELF_CONTAINED=ON` 还要求的是**静态库**：`ZLIB_USE_STATIC_LIBS` 只是
"优先"，找不到 `libz.a` 时会退回导入库且不作声，于是"自包含"包里又冒出
`zlib1.dll`。所以那种情况在配置阶段就被拒绝（见
`CMakeLists.txt` 里的 import-library 守卫）。

在 ELF 上还多一道：静态库里的**每个目标文件都必须是 `-fPIC` 编的**，否则
`libnodestone.so` 链接时报

```text
/usr/lib/x86_64-linux-gnu/libz.a(zutil.o): relocation R_X86_64_PC32 against
symbol `z_errmsg' can not be used when making a shared object; recompile with -fPIC
```

`native-v0.3.0` 的 Linux job 正是死在这里。发行版的 `libz.a` 就是非 PIC 的，
文件名和版本号都看不出这一点，所以 `CMakeLists.txt` 不猜而是**证**：拿这个归档
编一个最小的 shared object 出来，编不过就报错并打印链接器原文。发版流程因此
不走发行版归档，而是用 `scripts/fetch-zlib.sh` 从 pin 现编一份（无条件带
`-fPIC`），再通过 `-DZLIB_LIBRARY` 传进去。

```bash
scripts/fetch-zlib.sh /c/build/zlib-ns
# 输出 libzns.a + include/，并打印 zlib_library / zlib_include_dir
cmake -S . -B build -DZLIB_LIBRARY=/c/build/zlib-ns/libzns.a \
                     -DZLIB_INCLUDE_DIR=/c/build/zlib-ns/include
```

脚本的编译开关在 `cmake/zlib-ns.lock`，其中 `-D_LARGEFILE64_SOURCE=1` 是
必需的：`gzguts.h` 只有经由 `zconf.h` 的这个分支才会包含 `<unistd.h>`，
少了它 `gzread`/`gzwrite`/`gzlib` 会在没有声明的情况下调用 `read()`/`write()`/
`lseek()`，编译器按 `int` 推断并截断 64 位偏移。SDK 自己不用 `gz*`，但这些
目标文件在归档里，所以脚本要求**零警告**，有警告即失败。

不用 OpenSSL 自带的 zlib：OpenSSL 3 的 `c_zlib` 是**运行期**通过 DSO 加载
`zlib1.dll` 的，机器上没有那个 DLL 时 `BIO_f_zlib()` 返回 NULL 而链接照样
成功——正是上面那条检查要防的形态。


## 故障排除

| 症状 | 原因 | 修复 |
| --- | --- | --- |
| 创建客户端即抛 `CaBundleMissing`（42） | 旧版本（≤ v0.1.4）在缺 bundle 时拒绝启动 | 已不再抛出：TLS 默认用系统信任库；升级 SDK 即可 |
| HTTPS Web 种子 `certificate verify failed` / `unable to get local issuer certificate`，但普通 https 请求正常 | libtorrent 那条腿的信任锚被替换掉了（受限账户下归零） | 没有可配置的 bundle：SDK 只从操作系统信任库取锚点。根因见 [`../libtorrent-patch.md`](../libtorrent-patch.md)「已知限制 / 3」；修复在 fork 的 `7e53019e7`，随 `cmake/libtorrent-ns.lock` 的 pin 进入构建 |
| 响应解码失败，报 `cannot decode the gzip-encoded body` / `ended before the stream did` | 镜像给的压缩体坏了，或被中间层截断、篡改 | 不是客户端问题：重试或换源。这两条**故意**不让字节过关（见「拒绝不是自己请求的编码」） |
| 请求失败并报 `the server sent a br-encoded body` | 中间层自作主张改了编码 | 把它关掉（SDK 只声明 `gzip, deflate`），或换源 |
| 设了代理却仍然直连，或错误指向 `socks4://` / `https://` 代理 | 只支持 `http://`、`socks5://`、`socks5h://`；其他 scheme 是显式错误 | 把变量改成 `http://host:port` 或 `socks5(h)://host:port`，或清掉它 |
| 未设代理变量却报 PAC / `AutoConfigURL` 相关错误 | Windows 系统代理配置了 PAC，SDK 不评估 PAC | 配置静态 `ProxyServer`、改用 `http_proxy`/`https_proxy`，或设 `NODESTONE_SYSTEM_PROXY=off` 忽略系统代理 |
| 请求走了代理，但本应直连的内网主机 | `no_proxy` 没覆盖到该主机 | 补一条 `no_proxy`（`example.com` 已覆盖其子域） |
| `the proxy at host:port refused the CONNECT ... (HTTP 407)` | 代理要认证，但变量里没有 userinfo | 写成 `http://user:pass@host:port` |
| 本地开发时请求莫名发往代理，报「连不上代理」 | 设了代理而 `127.0.0.1`/`localhost` 不会自动绕过（curl 语义） | 加 `no_proxy=127.0.0.1,localhost`，或临时清掉代理变量 |

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
