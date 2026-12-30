# NodeStone SDK 文档

本目录收录 NodeStone SDK 的接入指南、构建与发布说明、C ABI 参考、测试与设计文档，面向接入 C ABI 0 的调用方与维护者。

## 入门与接入

| 文档 | 内容 |
| --- | --- |
| [../README.md](../README.md) | 项目概览、仓库结构与快速命令 |
| [quickstart.md](quickstart.md) | 五分钟快速开始：Rust、Java、.NET、C ABI 的最小下载示例 |
| [building.md](building.md) | 环境前置、固定提交 libtorrent、Rust/C/Java/.NET 构建与测试 |
| [client-guide.md](client-guide.md) | C ABI 0 客户端配置、操作信封、错误处理、回调、取消与完整示例 |
| [launcher-integration.md](launcher-integration.md) | 启动器调用顺序、清单刷新、下载接口选型、缓存清理、做种准备、生命周期、打包、两种推荐上传配置与自查清单 |
| [seeding.md](seeding.md) | 做种准入、本地校验、版本目录做种、上传限速与每日额度 |

## 参考与维护

| 文档 | 内容 |
| --- | --- |
| [architecture.md](architecture.md) | Rust 核心、引擎垫片、C ABI 边界、绑定与数据流 |
| [c-api-v0.md](c-api-v0.md) | C ABI 0 头文件、函数、JSON 模式、错误码与并发规则 |
| [testing.md](testing.md) | 测试分层、工具链要求与本地验证命令 |
| [real-network-acceptance.md](real-network-acceptance.md) | 发布前真实网络、干净安装、长时做种与性能人工验收清单 |
| [release-playbook.md](release-playbook.md) | 版本发布、六平台打包、产物布局与失败处理 |
| [reproducible-build.md](reproducible-build.md) | 可复现构建范围、验证流程与已知不确定因素 |
| [openssl-minimal.md](openssl-minimal.md) | Windows x64 最小静态 OpenSSL 的固定源码、裁剪范围与构建接线 |
| [roadmap.md](roadmap.md) | 已完成能力、平台覆盖现状与后续待办 |
| [libtorrent-patch.md](libtorrent-patch.md) | libtorrent 固定提交来源、补丁目录与升级流程 |
| [../cmake/fork-pending/README.md](../cmake/fork-pending/README.md) | 补丁应用与解锁流程 |

## 设计与协议

| 文档 | 内容 |
| --- | --- |
| [design/protocol-mapping.md](design/protocol-mapping.md) | Compass、NCP 概念到核心模块与 C ABI 0 操作、字段的映射 |
| [design/manifest.md](design/manifest.md) | 清单格式、签名校验、修订号与缓存恢复 |
| [design/multi-provider.md](design/multi-provider.md) | 多提供方注册、清单并集、回退与优先级 |
| [design/resolution.md](design/resolution.md) | NSFID、URL 规范化、条目解析与路径决策 |
| [design/webseed.md](design/webseed.md) | web seed、HTTP 来源、校验与失败处理 |
| [design/download-scheduler.md](design/download-scheduler.md) | HTTP web seed 速率感知调度器、多 lane 与模拟器 |
| [design/http-stack.md](design/http-stack.md) | HTTP 客户端、代理、超时、重定向与取消 |

## 术语约定

- **NCP**：NodeStone Compass Protocol，清单与内容定位协议，当前修订见 `nodestone_ncp_version()`。
- **NSFID**：由规范化 URL 派生的内容标识，格式为 `url:` 加 URL 的 Base64。
- **C ABI 0**：公开 C 接口，头文件为 `include/nodestone/nodestone.h`，共享库名为 `nodestone`。SDK 0.5.4 为当前稳定版本，ABI 版本为 0，由 `NODESTONE_ABI_VERSION` 与 `nodestone_abi_version()` 报告。
- **核心**：`crates/nodestone-core`，负责清单、HTTP、存储、下载编排与做种策略。
- **引擎垫片**：`crates/nodestone-engine/native/engine/` 与 `crates/nodestone-engine/src`，通过私有边界封装 libtorrent 会话。

## 编写约定

- 文档使用简体中文叙述，表格、命令与代码示例使用原文。
- SDK 仓库内文档不写版本与核对日期页脚；官网同步脚本可另行生成版本与同步时间。
- 文档中的本地链接必须是相对路径且指向存在的文件或锚点。
- 修改文档后运行 `python3 scripts/docs-lint.py` 检查行数预算、链接、围栏语言与术语。
- 对外版本号以 `Cargo.toml` 工作区版本为准，引用时使用 `<SDK 版本>` 或完整预发布版本字符串。
