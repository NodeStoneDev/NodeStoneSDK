# Rust 核心 HTTP 栈

本文说明 SDK 0.5 的 Rust 核心 HTTP 客户端（`crates/nodestone-core/src/http.rs`、`config.rs`、`error.rs`）的配置、请求行为、代理、TLS、限制与错误映射。该栈用于清单、签名、索引、种子元数据、磁力以外的直链交付和版本元数据；种子与 web seed 的实际网络传输由 libtorrent 引擎执行，代理设置另经 `ns_no_proxy` 传入引擎。

## 执行模型与默认值

`HttpClient` 是共享的阻塞门面，内部持有固定 2 个工作线程的 Tokio 运行时和一个 Reqwest 客户端缓存。每次调用在当前线程阻塞等待；取消、重试等待和响应体读取都通过 `CancelHandle` 轮询（约 50 毫秒间隔）。客户端在 `Client::open` 创建普通与元数据两个实例，并在打开时重载全部设置；代理与 TLS 配置不在运行中热更新。

底层使用 Reqwest 0.12，启用 `native-tls`、`socks`、`json`、`system-proxy`，未启用 gzip、brotli、deflate 等自动解压特性。TLS 握手由平台后端完成：Windows 使用 Schannel，macOS 使用 Security.framework，Linux 使用 OpenSSL。请求仅支持 `GET`。实现主动禁用 Reqwest 自动重定向（`Policy::none()`），在核心内逐跳处理。

| 设置 | 默认值 | 说明 |
| --- | --- | --- |
| `connect_timeout_seconds` | 10 | 单跳连接/解析超时；0 时回退到请求预算，再回退到 10 秒 |
| `request_timeout_seconds` | 60 | 普通请求总预算；不大于 0 表示关闭预算 |
| `metadata_timeout_seconds` | 15 | 版本元数据请求预算；不大于 0 时仍采用 15 秒 |
| `stall_timeout_seconds` | 30 | 同时映射为 HTTP 每读超时；不大于 0 时关闭 |
| 重定向上限 | 8 | `HttpSettings` 固定默认，`Options` 不提供独立配置 |
| 内存响应上限 | 32 MiB | `max_body_bytes`；核心按清单上限、种子上限和元数据上限的最大值传入 |
| 文件下载硬上限 | 64 GiB | `max_file_bytes` 默认值，核心按文件规格另设 `max_bytes`/`exact_size` |
| 用户代理 | `NodestoneSDK/<SDK 版本>` | 空白 `user_agent` 使用该默认值 |

## 请求、重试与重定向

- 每次只发出 `GET`，附加 `Accept-Encoding: identity`。由于未启用解码特性且不协商压缩内容编码，响应体按原始字节交给调用方，不进行 gzip、brotli 或 deflate 透明解压；大小限制与哈希同样作用于这些原始字节。
- `get_response` 把非 2xx 状态原样作为 `HttpResponse` 返回（响应体为空），供协议层区分错误；`get` 则要求状态码为 200，否则返回 `SourceUnreachable`，消息为 `HTTP <status> from <url>`。
- 可重试传输错误包括解析、连接、发送、读取响应头、读取响应体前缀的失败，可重试状态码为 429、502、503、504。每个调用最多重试 2 次（共 3 次尝试）。无 `Retry-After` 时按 500 毫秒起指数退避；有秒数或 HTTP 日期形式的 `Retry-After` 时等待其值，服务端给出的上限为 3600 秒，实际等待封顶 10 秒，并同时受剩余总预算与取消约束。
- 301、302、303、307、308 由核心手动跟随：按当前 URL 解析相对 `Location`，只接受 `http`/`https`；空 `Location` 视为当前 URL；无效或超限分别返回传输错误或 `SourceUnreachable`。每跳重新选择代理，最多 8 次重定向。文件下载的每次重试都会重置重定向计数与临时文件。
- TLS 握手错误由错误链中的平台 TLS 标记（`native-tls`、Schannel、OpenSSL、Rustls）、握手或 Schannel 负 `SEC_E` 错误码等识别；可重试的握手中断按传输错误重试，证书、协议等永久性失败（含 Schannel 证书与 `SEC_E` 错误码）不参与重试。

## 超时、取消与响应体限制

普通 `get`/`get_response` 的总预算覆盖连接、每次重试、重定向及响应体读取，预算耗尽返回 `SourceUnreachable`（阶段 `http`）。文件下载把总预算转为空闲限制：收到响应头、重定向以及每次读到响应体块后都重新计时；配置的 `stall_timeout_seconds` 还作为 Reqwest 的每读超时。若启用总预算，对于声明长度超过 5 MiB 或长度未知且已运行满一个窗口的传输，还检查低速下限（每窗口至少 `max(64 KiB, 16 KiB/s × 已过秒数)` 的进展）。

`get`/`get_response` 的内存上限取调用参数与配置 `max_body_bytes` 中较小的非零值（一方为 0 时取另一方）。声明长度超限或流式接收超限都返回 `IntegrityFailure`（阶段 `http`）；204、304 或声明长度为 0 时直接完成。读取不完整的响应体返回 `SourceUnreachable`。

`download_to_file` 先创建目标同目录的隐藏 `.part` 文件，每次重试、重定向或新尝试都截断重来。大小校验按 `min(max_bytes, exact_size)` 限制响应声明与写入初值，另受 `max_file_bytes` 硬上限约束：超过规格上限或声明长度超限返回 `IntegrityFailure`；实际发送超过声明长度或硬上限返回 `SourceUnreachable`；最终长度不等于 `exact_size` 或 SHA-256 不符返回 `IntegrityFailure`（阶段 `verify`）。校验通过后执行刷新、`sync_all` 并原子重命名为目标，失败则清理 `.part`。磁盘空间预检或写入失败映射为 `StorageFailure` 或 `DiskFull`。

取消在连接、等待、重试及响应体读取期间生效，返回 `Cancelled`（阶段 `http`），并删除 `.part`。超时、取消与连接错误均保留 `orig_url`，便于诊断。

## 代理模式

`proxy.mode` 默认 `auto`；另支持 `disabled` 与 `explicit`。非 `explicit` 模式若提供 `url` 或 `no_proxy` 会在打开客户端时返回 `InvalidArgument`。`disabled` 忽略所有环境变量与系统代理，直连目标。`explicit` 必须提供非空 `url`，实现仅接受 `http`、`socks5`、`socks5h` 三种协议；其他协议（包括 `https`）返回 `InvalidArgument`。`explicit` 的 `no_proxy` 为逗号分隔豁免列表，每跳都会判断：支持 `*`、精确主机、以 `.` 或 `*.` 开头的域名后缀以及可选的 `:port` 限定；匹配主机时忽略大小写，带端口项只在端口一致时生效。

`auto` 顺序如下：

1. 若设置 `NODESTONE_DISABLE_SYSTEM_PROXY=1`，直接连接。
2. 按目标协议查环境变量：HTTPS 依次查 `https_proxy`、`HTTPS_PROXY`、`all_proxy`、`ALL_PROXY`；HTTP 依次查 `http_proxy`、`HTTP_PROXY`、`all_proxy`、`ALL_PROXY`，取首个非空值。`no_proxy`/`NO_PROXY` 的豁免判断先于代理 URL 解析，语法同显式列表。环境变量命中时不再读取系统代理。
3. 否则读取系统代理：Windows 上读取当前用户 `Internet Settings` 的静态 `ProxyEnable`、`ProxyServer` 与 `ProxyOverride`，支持单服务器与 `http=...;https=...` 列表。`AutoConfigURL`（PAC）当前不支持，命中时返回说明性错误而非回退直连。非 Windows 平台不读取系统代理，直接连接。
4. `NODESTONE_SYSTEM_PROXY` 取 `0`、`off`、`false`、`no`、`disable` 或 `disabled`（忽略大小写）时忽略系统代理。

代理在每次请求与每一跳重新选择。显式代理 URL 初始化失败在打开客户端时返回 `InvalidArgument`；自动模式或按跳构建客户端失败映射为 `SourceUnreachable`。

## TLS 与额外根证书

默认信任系统本机根证书（通过 `rustls-native-certs` 读取后显式加入平台 TLS 后端），并叠加 `tls.extra_root_certificates` 指定的 PEM 文件。每个额外文件必须可读、为 UTF-8 文本、至少包含一个格式正确的 `CERTIFICATE` PEM 块、Base64 有效且可解析为证书；否则 `Client::open` 返回 `InvalidArgument`。额外根证书只在打开客户端时加载，不能替代系统根证书，也未提供关闭证书校验、客户端证书、自定义密码套件或按主机名固定证书的选项。

为兼容旧版 OpenSSL 栈，打开客户端时还会按顺序增量加载以下可选 CA 来源：`NODESTONE_CA_BUNDLE` 指定的 PEM 文件、Windows 上 SDK 模块同目录的 `nodestone-ca.pem`、`SSL_CERT_FILE` 指定的 PEM 文件。每个文件可包含多个证书块，能解析出的证书全部追加到系统根证书与显式 `tls.extra_root_certificates` 之后；文件缺失、不可读或无法解析时该来源贡献零个证书，不会导致打开失败。空环境变量视为未设置。

握手或证书校验失败返回 `SourceUnreachable`，消息前缀为 `TLS handshake failed:`，`retryable` 为假。需要注意：错误码表中保留了 `CaBundleMissing`（42），但当前 Rust HTTP 栈不会产生该错误码；额外根证书文件问题落到 `InvalidArgument`，握手与校验失败落到 `SourceUnreachable`。

## 当前限制

- 仅支持 `GET`；不提供自动解压、HTTP/2 显式配置、Cookie 会话、请求头自定义或流式内存读取接口。
- 重定向上限固定为 8，不随 `Options` 调整；不重试 500、501、505 等未列入 429/502/503/504 的状态码。
- 代理不支持 `https://` 代理协议与 PAC 求值；Windows 系统代理仅读取当前用户静态注册表项。
- 本 HTTP 栈不管理 libtorrent 的 tracker、peer、DHT 或 web seed 连接；这些连接使用引擎自身网络栈和会话代理设置。相关参数约束见 [webseed.md](webseed.md)，完整选项表见 [c-api-v0.md](../c-api-v0.md)。

适用 SDK 0.5.0 · 最后核对 2026-12-22
