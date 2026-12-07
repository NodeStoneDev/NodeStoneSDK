# 文档索引

按「你是谁」选入口，不要从头读。

| 你的角色 | 先读 | 想深入时 |
| --- | --- | --- |
| 启动器开发者 | [`launcher-integration.md`](launcher-integration.md) | [`c-api.md`](c-api.md)、[`design/`](design/) |
| 做种节点运营者 | [`seeding.md`](seeding.md) | [`launcher-integration.md`](launcher-integration.md) §7 |
| Java 绑定使用者 | [`../bindings/java/README.md`](../bindings/java/README.md) | [`c-api.md`](c-api.md) |
| .NET 绑定使用者 | [`../bindings/dotnet/README.md`](../bindings/dotnet/README.md) | [`c-api.md`](c-api.md) |
| 维护者 | [`building.md`](building.md) | [`design/`](design/)、[`libtorrent-patch.md`](libtorrent-patch.md) |
| 发版负责人 | [`release-playbook.md`](release-playbook.md) | [`reproducible-build.md`](reproducible-build.md) |

## 用户文档

* [`launcher-integration.md`](launcher-integration.md)——接入指南：从三个常量到首次成功下载，10 节。
* [`seeding.md`](seeding.md)——做种契约：`content_path` 的语义、状态机、上传额度。
* [`c-api.md`](c-api.md)——`extern "C"` 接口的完整参考，Java / .NET 绑定之下就是它。

## 维护者文档

* [`building.md`](building.md)——构建 libtorrent fork 与 SDK、运行测试、构建绑定、安装、故障排除。
* [`libtorrent-patch.md`](libtorrent-patch.md)——fork 相对上游改了什么，为什么必须用 fork。
* [`release-playbook.md`](release-playbook.md)——三个仓库如何串起来发版，版本号写在哪。
* [`reproducible-build.md`](reproducible-build.md)——可复现构建的证据与校验方式。

## 设计文档

[`design/`](design/) 记录协议细节与实现理由，面向维护者，可以比用户文档长。

* [`design/manifest.md`](design/manifest.md)——清单的签名、五项检查、`nsci` 指针与清理。
* [`design/webseed.md`](design/webseed.md)——Web 种子 URL 的构造，以及为什么必须用 fork。
* [`design/http-stack.md`](design/http-stack.md)——TLS 信任锚、HTTP 代理、`Accept-Encoding`。
* [`design/resolution.md`](design/resolution.md)——URL 如何解析到种子，未命中的恢复路径，停滞、取消与并发。
* [`design/multi-provider.md`](design/multi-provider.md)——一个客户端承载多个命名空间。
* [`design/protocol-mapping.md`](design/protocol-mapping.md)——与协议参考 API（`nsGetFile` 等）的对应关系。
* [`design/testing.md`](design/testing.md)——单元与端到端测试的形状，如何加用例。

## 文档约定

* 正文中文；API 名、类型名、错误码保持英文。
* 中英文之间一个半角空格，中文标点用全角。
* 代码围栏必须带语言，允许 `cpp`、`c`、`csharp`、`java`、`bash`、`cmake`、`json`、`text`、`markdown`。
* 链接用相对路径；每页页脚一行 `适用 SDK <SDK 版本> · 最后核对 YYYY-MM-DD`。
* 改完文档跑一次 `python3 scripts/docs-lint.py`。

---

适用 SDK <SDK 版本> · 最后核对 2026-12-07
