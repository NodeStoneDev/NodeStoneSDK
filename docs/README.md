# NodeStone SDK 文档索引

本仓库同时保存 0.5 预发布的新文档与 0.4 时期的遗留文档。0.5 状态以 `2026-12-19` 为准；0.5 的构建、测试与发布不使用 0.4 的 C++ 核心、旧 C ABI（`nodestone`）与旧 CMake 构建，遗留文档仅作历史参考。

## 0.5 文档（`0.5.0-pre.1` 预发布）

- [架构说明](architecture.md)：Rust 核心边界、libtorrent 引擎 shim、存储、HTTP、清单/签名/版本、线程与回调契约、取消、批量结果、做种与快速恢复。
- [测试说明](testing.md)：测试分层、环境准备、真实命令、当前覆盖范围与已知缺口。
- [C ABI v5 参考](c-api-v5.md)：`nodestone5` 的 ABI/版本、通用 JSON 操作、配置/选项 schema、回调生命周期、操作表、错误码、限制及 Java/.NET 接入方式。
- [0.5 重写路线与状态](rewrite-0.5.md)：阶段状态、已完成与剩余工作、已知缺口。
- [项目首页](../README.md)：0.5 预发布概览、已实现能力、工作区布局与快速构建/测试。

## 0.4 遗留文档

以下内容描述冻结的 0.4 C++ 实现，其中提到的 C++ 源码、`nodestone` C ABI、CMake 构建与旧绑定命令行均不代表 0.5 行为。

- 用户文档：[launcher-integration.md](launcher-integration.md)、[seeding.md](seeding.md)、[c-api.md](c-api.md)、[client-guide.md](client-guide.md)。
- 维护者文档：[building.md](building.md)、[libtorrent-patch.md](libtorrent-patch.md)、[release-playbook.md](release-playbook.md)、[reproducible-build.md](reproducible-build.md)。
- 设计文档：[design/](design/) 目录下的清单、Web 种子、HTTP 栈、解析、多提供方、协议映射与测试说明。

## 编写约定

- 中文正文，API 标识符与代码保留英文，中英文之间留半角空格；文件使用相对链接，本地目标必须可解析。
- 代码围栏只使用 `cpp`、`c`、`csharp`、`java`、`bash`、`cmake`、`json`、`text`、`markdown`。
- 文档末尾使用页脚 `适用 SDK <版本> · 最后核对 YYYY-MM-DD`。
- 提交前运行 `python3 scripts/docs-lint.py` 检查行数预算、围栏语言、链接、英文段落、版本字面量与页脚。

适用 SDK 0.5.0-pre.1 · 最后核对 2026-12-19
