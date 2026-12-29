# nodestone-engine

NodeStone SDK 的 libtorrent 引擎边界，供 `nodestone-core` 使用。crate 内含无回调的 C++ 垫片（`native/engine/`），构建时用 `cc` 编译并动态链接 libtorrent。

本 crate 绑定的是 NodeStone 自有的 [libtorrent-ns](https://github.com/NodeStoneDev/libtorrent-ns)（`NS` 分支）：它带有 NS web-seed 调度器、peer / web-seed 独立开关、下载期上传阻断和诊断快照等扩展，**不能替换成上游 libtorrent-rasterbar**。crates.io 发布的是源码包，不包含 libtorrent、Boost 或 OpenSSL 的预编译库。

## 前置依赖

- Rust 1.89 及以上；
- 匹配当前 SDK 版本的 libtorrent-ns 开发前缀：提交见 SDK 仓库的 `cmake/libtorrent-ns.lock`（当前固定提交已包含所需扩展；如有临时补丁则按 `cmake/fork-pending/` 应用）。前缀需包含 `include/libtorrent/session.hpp` 与共享库（Windows 另有 `bin/libtorrent-rasterbar*.dll`，并需对应的导入库 `lib/libtorrent-rasterbar.dll.a`）；
- C++17 编译器（Windows GNU 下为 MinGW `g++`）；
- Boost 与 OpenSSL 头文件。若 libtorrent 动态链接 OpenSSL，还需其库和 DLL / 共享库；若静态链接，则设置 `NODESTONE_OPENSSL_STATIC=1`。

## 构建

通过环境变量指定前缀，不联网下载任何原生依赖：

```bash
export NODESTONE_LIBTORRENT_PREFIX=/path/to/libtorrent-ns-prefix
export NODESTONE_BOOST_PREFIX=/path/to/boost-prefix
export NODESTONE_OPENSSL_PREFIX=/path/to/openssl-prefix
# 仅当 libtorrent 静态链接 OpenSSL 时：
# export NODESTONE_OPENSSL_STATIC=1

cargo build
```

| 变量 | 说明 |
| --- | --- |
| `NODESTONE_LIBTORRENT_PREFIX` | libtorrent-ns 安装前缀。Linux、macOS 必须设置；Windows GNU 未设置时仅在检出仓库旁/根目录存在 `_toolchain` 开发目录时才回退 |
| `NODESTONE_BOOST_PREFIX` | Boost 前缀，头文件在 `include/boost`。默认使用编译器搜索路径；Windows GNU 开发工具链布局下回退到 `_toolchain/boost/ucrt64` |
| `NODESTONE_OPENSSL_PREFIX` | OpenSSL 前缀。默认使用系统搜索路径；Windows GNU 开发工具链布局下回退到 `_toolchain/openssl-3.6.2/ucrt64` |
| `NODESTONE_TOOLCHAIN_ROOT` | 仅 Windows GNU 开发用：`_toolchain` 根目录。未设置时若仓库根或上一级目录存在 `_toolchain` 则自动使用。crates.io 用户应直接设置上面的前缀变量 |
| `NODESTONE_OPENSSL_STATIC` | `1` 表示 libtorrent 已静态链接 OpenSSL，不再链接或复制 OpenSSL 动态库 |
| `NODESTONE_TRIM_LEVEL` | `0`（默认，不裁剪）、`1` 或 `2`。必须与编译 libtorrent 时的裁剪级别一致；级别 1/2 要求前缀内有 `share/nodestone/libtorrent-trim.txt` stamp |
| `CXX` | 覆盖 C++ 编译器，默认 `g++` |

Windows GNU 构建脚本会把 libtorrent、OpenSSL（动态链接时）和 MinGW 运行库 DLL 复制到 Cargo 可执行文件旁。详细依赖构建方法、裁剪开关和目录布局见 [NodeStoneSDK 仓库](https://github.com/NodeStoneDev/NodeStoneSDK)。

## 许可证

Apache-2.0，见 `LICENSE`。
