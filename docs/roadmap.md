# 维护路线与待办

本文从维护者视角列出当前已完成能力、平台与持续集成现状以及后续待办。验证命令、测试分层与本地环境要求见 [testing.md](testing.md)，模块职责与边界见 [architecture.md](architecture.md)。

## 已完成能力

- **Rust 核心**：`crates/nodestone-core` 提供清单解析与签名校验、URL 与 NSFID、种子解析、HTTP 客户端、SQLite 存储、多提供方注册表、下载编排、做种策略、上传额度与客户端状态，并对接私有引擎边界。
- **引擎与固定依赖**：`crates/nodestone-engine`（含 `native/engine` 垫片）封装 libtorrent 2.x 会话，采用无回调的私有接口；libtorrent 源码通过锁定文件与拉取脚本固定在 fork 提交，机制见 [libtorrent-patch.md](libtorrent-patch.md)。
- **分级裁剪与布局自检**：`scripts/libtorrent-trim.sh` 提供三级裁剪（0 不裁剪、1 保守裁剪、2 完整裁剪集，发布默认），`build.rs` 生成布局指纹并在 `nse_session_create` 校验，不一致返回 `NSE_ERR_ABI_MISMATCH`；`native.json` 记录 `libtorrent_trim`。
- **C ABI 0**：`include/nodestone/nodestone.h` 与 `crates/nodestone-capi` 导出 `nodestone_*` 符号，以 JSON 信封传递请求与结果；句柄、取消、同步回调、进度终态帧与错误映射已有自动化测试，C 冒烟测试可在三平台独立编译运行。
- **语言绑定**：Java JNI 绑定与 .NET `Nodestone.Sdk` 绑定均已构建，并提供跨调用持久日志监听、做种控制面、冒烟、离线一致性、压力与做种冒烟测试工程。
- **离线测试与基线**：`crates/nodestone-core/tests/` 下的离线矩阵、恢复、HTTP 编解码、清单生命周期、代理路径、做种回取与传输失败测试覆盖多提供方、缓存、修订回滚、代理、限速、计费、批量并发、取消、重启恢复与磁盘空间预检；`crates/nodestone-capi/tests/` 与 `scripts/benchmark.sh` 提供 C ABI 集成测试和回环性能基线。
- **发布与打包**：`scripts/package-050.sh` 负责把已构建产物整理为 native、java、dotnet 三类发布包，收集运行时依赖并生成 `sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`；发布工作流覆盖 Linux x64/arm64、Windows x64/arm64、macOS arm64/x64 与 Android arm64，用规范化 `pack.py` 生成归档，由 `verify` 任务解包校验后再创建预发布或正式发布。
- **Android（arm64-v8a AAR）**：`bindings/android` Gradle 工程与 `scripts/build-android.sh` 产出 `nodestone-sdk-android-<version>-arm64-v8a.aar`（`minSdk 26`），内含 Java 绑定、静态 OpenSSL 3.6.2 的 `libnodestone.so`/`libnodestone_jni.so`/`libtorrent-rasterbar.so` 与 NDK `libc++_shared.so`。`AndroidTrust` 从默认 `TrustManager` 导出 PEM 信任锚，经 `tlsExtraRootCertificates` 同时供 HTTP 与 libtorrent（`ns_tls_ca_bundle` 会话设置）使用；`NodestoneSeedService` 提供可选的 `dataSync` 做种前台服务。`verify-android.py` 校验 ELF ABI、16KB 对齐、SONAME、`DT_NEEDED`、OpenSSL 符号隐藏与 AAR 内容。

## 平台与验证现状

| 范围 | Linux x64 / arm64 | Windows x64 | Windows arm64 | macOS arm64 / x64 | Android arm64 |
| --- | --- | --- | --- | --- | --- |
| 持续集成 `ci.yml` | Rust 格式、Clippy 与工作区测试；C 冒烟；Java 与 .NET 绑定构建及冒烟 | 与 Linux 相同的 Rust、C 与绑定步骤 | 不在默认门槛（发布工作流构建） | 不在默认门槛（发布工作流构建） | `android-instrumented`：x86_64 模拟器仪器测试（每个 PR）；`android-arm64`：构建 AAR 与示例、lint、仪器测试编译（仅 main 推送与手动触发） |
| 发布 `native-release.yml` | release 构建与测试；C 冒烟；Java 与 .NET 构建测试；打包 | 同左 | 同左 | 同左 | `android-arm64`：构建 AAR 与示例、校验静态约束并随包发布 |
| 发布产物 | native、java、dotnet 三类归档及校验文件 | 同左 | 同左 | 同左 | `nodestone-sdk-android-<version>-arm64-v8a.aar` 与 `.sha256` |

发布工作流在推送 `native-v*` 标签时执行打包、逐平台归档校验并发布；手动触发只构建、校验并上传工作流产物，不创建发布。带后缀的版本号会自动标记为预发布。持续集成和发布工作流当前都在 Linux x64/arm64、Windows x64、Windows arm64、macOS arm64/x64 与 Android arm64 上执行；Android 的仪器测试由 `android-instrumented` 任务用 x86_64 模拟器在每次 PR 与 main 推送时运行，arm64 AAR 构建只在 main 推送与手动触发时运行，arm64 真机/16KB 页设备验收仍需单独执行。

`ci.yml` 另有 `windows-x64-msvc` 任务，在 MSVC 工具链上使用 `libtorrent-ns-sys` 的 `windows-x64-msvc` 预编译原生包运行 Rust 格式、Clippy 与工作区测试。

`ci.yml` 另有 `windows-x64-msvc` 任务，在 MSVC 工具链上使用 `libtorrent-ns-sys` 的 `windows-x64-msvc` 预编译原生包运行 Rust 格式、Clippy 与工作区测试。

## 待办与缺口

### 平台与发布

1. **其他平台**：发布构建与打包矩阵为 Linux x64/arm64、Windows x64、Windows arm64（MSYS2 CLANGARM64、`aarch64-pc-windows-gnullvm`）、macOS arm64/x64 与 Android arm64（仅 AAR、`minSdk 26`，不含 x86_64/armv7）；Rust 引擎在 0.5.4 起额外支持 Windows x64 MSVC，由 `libtorrent-ns-sys` 原生包与 `ci.yml` 的 `windows-msvc` 任务覆盖。Windows native 发布包附带 MSVC 导入库 `nodestone.lib`，供 MSVC 程序链接并消费现有 C ABI。
2. **归档安装冒烟**：`verify` 任务已解包检查布局、动态库标识、运行时依赖闭包与 ABI 标识，但尚未在干净环境实际编译并运行 C/Java/.NET 冒烟；验收步骤已整理在 [real-network-acceptance.md](real-network-acceptance.md)，仍需按平台实际执行并记录结果。
3. **裁剪体积基线**：Linux、Windows 与 macOS 的库体积基线和回归阈值尚未在固定 runner 上采集，需记录后再设阈值。

### 离线端到端测试

4. **剩余异常与长时场景**：现有离线测试已覆盖多提供方回退、缓存与修订回滚、代理与超时、gzip/deflate 解码、清单清理与未展开种子恢复、限速、计费、批量并发、上传额度、跨进程与传输中断恢复、反复创建销毁、磁盘空间不足预检与 `service_seed` 停滞；仍需补充长时间做种稳定性、真实磁盘配额下的 ENOSPC、已有元数据且低速豁免边界的组合场景，以及在慢速或不可靠网络上运行完整离线矩阵的定期任务。

### 真实网络与稳定发布

5. **沉淀人工真实网络验收**：真实清单刷新、完整下载、回环做种回取、长时间做种与跨公网对等节点仍主要靠人工验收，自动化测试保持离线。检查项、命令与记录模板见 [real-network-acceptance.md](real-network-acceptance.md)；Linux 与 macOS 的真实网络验证仍待按清单执行并归档结果，如需定期运行，应使用独立于常规持续集成的任务并显式允许公网访问。
6. **建立性能回归门槛**：`scripts/benchmark.sh` 已提供回环 HTTP 与 libtorrent 的 JSON 基线；后续应在固定硬件与参数下采集各平台数据，确定吞吐、进度帧频率、回调开销与做种上传速率的可接受波动范围，再决定是否纳入发布前检查。
7. **稳定版本后的维护**：0.5.x 为当前稳定版本线（最新 0.5.4）；后续仍需按 [real-network-acceptance.md](real-network-acceptance.md) 完成尚未记录的真实网络验收，补充安装冒烟与裁剪/性能基线。若需要不兼容调整，必须提升 ABI 版本并同步更新库名与文档。
8. **Android 设备验收**：`android-arm64` CI（仅 main 推送与手动触发）与发布任务只做交叉构建、静态校验、lint 与仪器测试编译；`android-instrumented`（每个 PR 与 main 推送）在 x86_64 API 35 模拟器上运行 `AndroidTrustTest` 与 `ClientSmokeTest`。arm64 真机/16KB 页设备验证、HTTPS 下载、`AndroidTrust` 正反例、`NodestoneSeedService` 前台通知/`onTimeout()` 停止与 release 混淆示例冒烟仍待补记到 [bindings/android/README.md](../bindings/android/README.md)。
