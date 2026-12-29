# nodestone-core

NodeStone SDK 的 Rust 核心：NCP 清单与资源协议、HTTP 下载、libtorrent 种子/web-seed 下载编排、本地缓存、做种/上传策略与客户端状态。

## 构建依赖

`nodestone-core` 依赖同版本的 [`nodestone-engine`](https://crates.io/crates/nodestone-engine)，后者构建时需要 NodeStone 自有的 [libtorrent-ns](https://github.com/NodeStoneDev/libtorrent-ns) 开发前缀、Boost 与 OpenSSL：

```bash
export NODESTONE_LIBTORRENT_PREFIX=/path/to/libtorrent-ns-prefix
# 按实际安装位置补充：
# export NODESTONE_BOOST_PREFIX=/path/to/boost-prefix
# export NODESTONE_OPENSSL_PREFIX=/path/to/openssl-prefix
# export NODESTONE_OPENSSL_STATIC=1   # libtorrent 静态链接 OpenSSL 时

cargo build -p nodestone-core
```

`nodestone-engine` 的 README 列出了全部构建变量及裁剪级别要求。crates.io 上的 crate 只包含源码，不附带 libtorrent、Boost、OpenSSL 的预编译库。

本 crate 为纯 Rust 库；稳定的跨语言入口在 `nodestone-capi`（C ABI 0），Java 与 .NET 绑定位于 NodeStoneSDK 仓库。

## 许可证

Apache-2.0，见 `LICENSE`。
