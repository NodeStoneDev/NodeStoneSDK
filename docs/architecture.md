# 架构

本文描述 NodeStone SDK 当前的分层结构、模块职责与主要数据流。

## 总览

SDK 以 Rust 工作区为核心，向上暴露稳定的 C ABI 0 与两种语言绑定，向下通过私有的本机引擎垫片驱动 libtorrent：

```text
Java 应用        .NET 应用        C / 其他语言
   |                |                 |
nodestone_jni   Nodestone.Sdk         |
   \________________|_________________/
                    |
              C ABI 0（nodestone 动态库）
                    |
             crates/nodestone-capi
                    |
             crates/nodestone-core
                    |
           crates/nodestone-engine
                    |
     crates/nodestone-engine/native/engine 垫片（nse_*）
                    |
             libtorrent 2.x
```

所有跨语言结构化数据都以 UTF-8 JSON 字符串传递，公开头文件只暴露不透明句柄、标量返回码、回调类型与字符串，不暴露任何 Rust 内存布局。

## 工作区组成

| 路径 | 职责 |
| --- | --- |
| `crates/nodestone-core/` | 纯 Rust 核心：协议解析、HTTP、存储、下载编排、做种策略、客户端状态 |
| `crates/nodestone-engine/` | Rust 侧引擎绑定，内含 `native/engine/` 无回调本机垫片源码 |
| `crates/nodestone-capi/` | 公开 C ABI 0：JSON 编解码、句柄管理、回调与取消、错误映射 |
| `include/nodestone/nodestone.h` | 公开 C 头文件，版本 `NODESTONE_ABI_VERSION` 为 0 |
| `c/tests/smoke.c` | 纯 C 冒烟测试，验证头文件可由 C 编译并完成最小调用 |
| `bindings/java/` | JNI 包装层、Java 类与 ctest 测试 |
| `bindings/dotnet/` | `Nodestone.Sdk` 托管程序集与冒烟测试工程 |

## Rust 核心模块

`nodestone-core` 按职责拆分模块：

| 模块 | 职责 |
| --- | --- |
| `config` | 配置结构、默认值、选项校验与补丁合并 |
| `error` | 错误码、阶段与可重试标记 |
| `cancel` | 基于原子标志的取消句柄，可跨线程共享 |
| `protocol::manifest` | 清单解析、格式识别与交付条目模型 |
| `protocol::nsci` | NSFI 索引与本地缓存记录模型 |
| `protocol::sign` | Ed25519 清单签名校验与密钥解析 |
| `protocol::url` | URL 规范化、NSFID 计算与路径安全校验 |
| `protocol::torrent` | `.torrent` 元数据解析、信息哈希与文件树展开 |
| `protocol::version` | 启动器版本 JSON 与资源索引解析 |
| `registry` | 多提供方清单聚合、修订号与缓存 TTL 管理 |
| `http` | 基于 `reqwest` 与平台 TLS 后端（Windows Schannel、macOS Security.framework、Linux OpenSSL）的 HTTP 客户端，支持代理、超时与重试 |
| `store` | SQLite 状态库与缓存种子文件管理 |
| `metadata` | 文件元数据校验，按配置对接 Mojang 与 BMCLAPI 镜像 |
| `client` | 对外操作编排：刷新清单、下载、查询、种子与上传控制 |
| `types` | 操作参数、结果、进度、诊断等序列化类型 |
| `util` | 哈希、时间、路径等通用工具 |

核心不依赖任何 GUI 或运行时框架，测试可在无网络条件下用本地夹具运行。

## 引擎垫片与私有边界

`crates/nodestone-engine/native/engine/` 用 `cc` 在构建期与 libtorrent 2.x、Boost、OpenSSL 一起编译为静态库，Rust 绑定位于 `crates/nodestone-engine/src`。双方只通过 `nse.h` 声明的 C 接口交互，约定如下：

- 接口无回调、无共享内存、无跨边界异常；每个调用同步返回，错误通过返回码与错误信息缓冲区传递。
- 会话以不透明句柄表示，创建时传入序列化配置；句柄释放由引擎侧统一管理。
- 下载状态、进度与统计通过轮询获取；libtorrent 的异步事件不会直接跨入 Rust 或 C ABI。
- 垫片提供会话创建与关闭、种子与磁力添加、元数据导出、文件优先级、暂停与恢复、重新校验、上传限速、代理设置、状态与统计查询、会话状态保存与恢复等能力。
- 构建脚本按目标平台定位依赖：显式设置 `NODESTONE_LIBTORRENT_PREFIX`，必要时再加 `NODESTONE_BOOST_PREFIX` 与 `NODESTONE_OPENSSL_PREFIX`；Windows GNU 开发检出若仓库根或上一级目录存在 `_toolchain`，也可自动使用开发工具链布局，或用 `NODESTONE_TOOLCHAIN_ROOT` 指定。

## C ABI 边界

`nodestone-capi` 负责把核心的强类型 API 转换为 C ABI 0：

- 导出符号统一以 `nodestone_` 开头，句柄类型为 `nodestone_client` 与 `nodestone_cancel`。
- 每次操作接收一个 JSON 信封，返回 JSON 结果字符串；失败时返回非零错误码并写入错误对象。
- 核心 panic 在 ABI 边界被捕获并映射为 `InternalError`，不会越过 C 边界展开。
- 进度与日志回调只在调用线程同步执行，调用返回后不再触发；带进度的操作保证最后一个进度帧的 `terminal` 为 `true`。
- 句柄内部使用引用计数，另一线程在调用进行中关闭句柄不会破坏正在执行的操作。

完整的函数签名、模式与错误码见 [c-api-v0.md](c-api-v0.md)。

## 绑定

- **Java**：`bindings/java` 编译 JNI 动态库 `nodestone_jni`，Java 类调用 C ABI 并返回强类型对象。测试覆盖基本调用与做种场景。
- **.NET**：`bindings/dotnet/Nodestone.Sdk` 目标框架为 `netstandard2.0`，通过 `DllImport("nodestone")` 调用 C ABI，期望 ABI 版本为 0；测试工程包含快速冒烟与做种冒烟。
- 绑定层只做句柄生命周期、JSON 编解码与异常/错误码转换，不复制核心业务逻辑。

## 数据流

### 清单与解析

提供方清单由 `registry` 拉取并校验：每个提供方包含命名空间、一个或多个清单 URL 与 Base64 公钥。清单从 `/v012/<namespace>/latest.json` 获取，格式标识为 `nscl/v0.12`（兼容 `nscl`），签名由 Ed25519 校验且签名文件按未验签修订号定位为 `latest.json.<revision>.minisig`，同一命名空间内多个提供方的条目与 `web_seed_mirrors` 镜像表合并后应用缓存 TTL。`refresh_manifest` 强制刷新全部提供方；其余操作在缓存过期或本地缺失时按需刷新。

输入可以是完整 URL、NSFID（`url:` 前缀加规范化 URL 的 Base64）或版本元数据引用。URL 规范化统一小写协议与主机、移除默认端口、拒绝危险路径段与控制字符；NSFID 由规范化后的 URL 计算，因此等价 URL 得到同一标识。

### 下载

1. 解析输入并定位交付条目：直链文件、`integrated` 种子、`url` 种子或 `magnetic` 种子。
2. 直链文件按清单记录的大小与摘要下载并校验，落盘到 `download_dir` 或调用方指定的 `target_path`。
3. 种子优先使用 `<cache_dir>/.nodestone/torrents/` 中的缓存 `.torrent`，缺失时通过 HTTP 或磁力元数据获取；随后交给引擎垫片添加并轮询状态。
4. 下载过程按文件与批次发出进度帧；启用元数据校验时，`download_files` 与 `fetch_files` 的结果附带已校验与无法校验的文件数量。`fetch_files` 对清单/NSCL 中声明哈希的文件默认按声明校验，对没有声明哈希的任意 HTTP(S) URL 直接下载且不做哈希校验；`download_files` 的未知请求同样在无法解析时按任意 URL 直接下载。
5. `get_file`、`get_files`、`get_torrent` 与 `get_torrent_for_url` 只解析路径或交付元数据，不主动下载文件负载。

### 做种与上传

做种能力按需创建引擎会话，不自动在后台常驻。`seed_torrent` 接纳单个种子，`seed_version` 扫描已安装版本目录并把命中的文件就地映射到已缓存种子，`service_seed` 在限定时间内驱动会话并上报状态，`seed_downloaded` 标记已下载内容可做种。

准入控制由网络计费状态与上传策略共同决定：当网络被判定为计费且策略禁止计费网络做种时，操作返回 `UploadDisabled`（43）。达到每日配额后，引擎硬阻断种子分片负载上传；`upload_while_downloading=false` 时，不论网络类型，只要客户端有活动 torrent 下载也同样硬阻断，下载结束后解除该临时阻断。`upload_while_downloading` 不参与显式做种准入，是否继续做种仍由 `seed_on_metered` 与计费状态决定。下载期阻断不改变上传限速或下载速率。硬阻断仅停止分片负载，握手、请求、控制消息与元数据扩展仍可通行，否则下载本身也会停住；这些少量非分片字节仍可能计入 libtorrent 上传统计。已上传字节数持久化在状态库中。

引擎会话恢复状态保存在 `session_state_path` 下的 `fastresume` 目录，每个种子对应 `.resume` 与指纹文件；指纹不匹配、恢复数据损坏或引擎拒绝解析时丢弃恢复数据并强制重新校验。

## 存储布局

| 路径 | 内容 |
| --- | --- |
| `<cache_dir>/.nodestone/cache/nsci.db` | SQLite 状态库 |
| `<cache_dir>/.nodestone/torrents/<hash>.torrent` | 缓存的种子元数据 |
| `<cache_dir>/.nodestone/metadata/` | 版本元数据校验缓存 |
| `<cache_dir>/.nodestone/session/fastresume/` | 默认引擎会话恢复数据与指纹（可由 `session_state_path` 覆盖） |
| `download_dir` | 默认下载目录，可在每个请求中覆盖目标路径 |

状态库包含以下主要表：`meta_state` 保存清单修订与生成时间等元数据；`torrents_state` 记录种子展开状态；`nsci_cache` 缓存清单条目；`entry_index_documents` 建立入口索引；`direct_files_state` 记录直链文件的本地路径、大小与最近使用时间。`prune` 清理过期的未使用缓存条目。

## 并发、取消与错误

- 公开句柄可在多个线程并发使用，但调用方不得在另一线程仍使用句柄时释放它；正在执行的调用由内部引用保持有效。
- 取消通过 `nodestone_cancel` 传播到核心的原子取消标志，核心在请求、轮询与批次边界检查取消；预先取消的句柄会在进入核心前返回 `Cancelled`（33）。
- 每个操作返回 0 或 `ErrorCode` 数值；错误对象携带错误码、符号名、阶段、可重试标记与相关 URL/NSFID。
- 日志事件在调用线程同步投递，调用返回后不再投递。

## 代理、TLS 与元数据源

代理模式支持 `auto`、`disabled` 与 `explicit`：自动模式读取代理环境变量与操作系统代理设置，禁用模式直连，显式模式只使用配置的 URL 与 `no_proxy`。TLS 默认使用系统根证书，可通过额外 PEM 根证书扩展，并兼容旧版的 `NODESTONE_CA_BUNDLE`、模块旁 `nodestone-ca.pem` 与 `SSL_CERT_FILE` 增量来源。

版本元数据校验支持 `disabled`、`mojang`、`bmclapi` 与 `auto` 四种模式；`auto` 按可用性选择镜像，`metadata_base_url` 为空时使用内置镜像地址。
