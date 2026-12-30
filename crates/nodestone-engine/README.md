# nodestone-engine

NodeStone SDK 的 libtorrent 引擎边界，供 `nodestone-core` 使用。crate 内含无回调的 C++17 垫片（`native/engine/`），构建时用 `cc` 编译，并通过 `libtorrent-ns-sys` 提供的预编译原生包动态链接 libtorrent-ns（含匹配的 Boost 与 OpenSSL 头文件）。

`libtorrent-ns-sys` 负责按目标平台选择并校验原生包，构建脚本只读取 Cargo 导出的 `DEP_LIBTORRENT_NS_SYS_*` 元数据，不再扫描 `_toolchain` 或依赖手工前缀布局。原生包不包含 Rust FFI 绑定，C ABI 仍由本 crate 的垫片提供。

## 前置依赖

- Rust 1.89 及以上；
- `libtorrent-ns-sys = "=2.1.3-ns.3"` 支持的目标平台：Linux x64、Linux arm64、Windows x64 MSVC、Windows x64 GNU、Windows arm64 gnullvm、macOS x64 与 arm64；
- 支持 C++17 标准的编译器：Windows MSVC 使用 Visual Studio Build Tools 的 `cl`（需要“使用 C++ 的桌面开发”工作负载和 Windows SDK，Rust 使用 `x86_64-pc-windows-msvc` 目标），Windows GNU 使用 MinGW `g++`，Windows gnullvm 使用 clang，Linux/macOS 使用系统编译器。`cc` 与 Rust 会自动定位已安装的 MSVC，无需在普通终端手工执行 `vcvars`。

## 构建

```bash
cargo build
```

`libtorrent-ns-sys` 会从 crates.io 下载当前平台的原生包，无需手工设置前缀。Windows 构建脚本会把 libtorrent、动态链接的 OpenSSL 以及编译器运行库 DLL 暂存到 Cargo 可执行文件旁，`cargo run` 与 `cargo test` 可直接运行。发布自己的可执行文件时，需要把 libtorrent DLL 和编译器运行库 DLL 放到可执行文件同目录：

- MSVC：`torrent-rasterbar.dll`，加上 `msvcp140.dll`、`vcruntime140.dll`、`vcruntime140_1.dll` 等 VC++ 运行库（目标机已安装 VC++ Redistributable 时可省略运行库）；
- GNU/gnullvm：`libtorrent-rasterbar.dll`，加上 `libstdc++-6.dll`、`libgcc_s_seh-1.dll`、`libwinpthread-1.dll` 等 MinGW 运行库。

这些 DLL 位于 `libtorrent-ns-sys` 原生包的 `bin/`，也就是构建后暂存到 `target/<profile>` 的那一份。

| 变量 | 说明 |
| --- | --- |
| `NODESTONE_LIBTORRENT_NS_PREFIX` | 可选：改用自行构建的完整原生前缀，由 `libtorrent-ns-sys` 校验；需包含 `include/libtorrent`、`include/boost`、`include/openssl`、库文件与运行时 DLL。MSVC 前缀的库为 `lib/torrent-rasterbar.lib`、运行时为 `bin/torrent-rasterbar.dll` 及 VC++ 运行库。旧名 `NODESTONE_LIBTORRENT_PREFIX` 仅作为别名接受，前者优先；仅设置旧名但缺少 Boost/OpenSSL 头文件会失败 |
| `CXX` | 覆盖 C++17 编译器；Windows 按目标选择 `cl`（MSVC）、`g++`（GNU）或 `clang++`（gnullvm） |

`NODESTONE_TRIM_LEVEL`、`NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX` 与 `NODESTONE_OPENSSL_STATIC` 不再由本 crate 读取；裁剪级别来自 `libtorrent-ns-sys` 元数据，OpenSSL 是否动态链接由原生包里的导入库决定。`NODESTONE_TRIM_LEVEL` 只供重建 libtorrent 原生包的脚本使用。

libtorrent-ns 的源码锁定与补丁流程仍见 SDK 仓库的 `cmake/libtorrent-ns.lock` 与 `cmake/fork-pending/`。详细依赖构建方法、裁剪开关和发布流程见 [NodeStoneSDK 仓库](https://github.com/NodeStoneDev/NodeStoneSDK)。

## 许可证

Apache-2.0，见 `LICENSE`。
