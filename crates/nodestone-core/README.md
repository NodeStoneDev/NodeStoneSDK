# nodestone-core

NodeStone SDK 的 Rust 核心：NCP 清单与资源协议、HTTP 下载、libtorrent 种子/web-seed 下载编排、本地缓存、做种/上传策略与客户端状态。

## 构建依赖

`nodestone-core` 依赖同版本的 [`nodestone-engine`](https://crates.io/crates/nodestone-engine)，后者通过 `libtorrent-ns-sys` 从 crates.io 获取当前平台的预编译原生包（libtorrent-ns、Boost 与 OpenSSL 的头文件、库和运行时 DLL），不需要手工准备前缀，也不需要本机安装 libtorrent：

```bash
cargo build -p nodestone-core
```

只需要 Rust 1.89 及以上和一个支持 C++17 标准的 C 系编译器：Windows 支持 MSVC（安装 Visual Studio Build Tools 的 MSVC 桌面开发工作负载与 Windows SDK，使用 `x86_64-pc-windows-msvc` 目标）以及 GNU/gnullvm 工具链；Linux 与 macOS 使用系统编译器。Windows 上构建脚本会把 libtorrent 与运行库 DLL 暂存到 Cargo 可执行文件旁，发布程序时需随可执行文件一起分发。支持的目标平台、运行时 DLL 与可覆盖的构建变量见 [`nodestone-engine`](https://crates.io/crates/nodestone-engine) 的说明。

本 crate 为纯 Rust 库；稳定的跨语言入口在 `nodestone-capi`（C ABI 0），Java 与 .NET 绑定位于 NodeStoneSDK 仓库。

## 许可证

Apache-2.0，见 `LICENSE`。
