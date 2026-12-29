# Windows x64 的最小静态 OpenSSL

Windows x64 的 CI 与发布构建不使用系统 OpenSSL DLL，而是从锁定源码编译一个最小静态 OpenSSL 并链接进 libtorrent；其余平台继续使用系统 OpenSSL。[fetch-openssl.sh](../scripts/fetch-openssl.sh) 固定 OpenSSL 3.6.2 的源码包 URL 与 SHA-256，[build-openssl-minimal.sh](../scripts/build-openssl-minimal.sh) 以 `mingw64` 目标构建，关闭 QUIC/DTLS、TLS 1.0/1.1 与 SSL 3、engine/module、动态 provider、弱算法以及不需要的 PKI 工具，只安装头文件与 `libssl.a`/`libcrypto.a`。启用列表与裁剪理由见脚本注释。

在 MSYS2 UCRT64 中，先准备源码与静态前缀，再用该前缀构建 libtorrent 原生包。普通 SDK 构建直接使用 `libtorrent-ns-sys` 中预编译好的 Windows x64 原生包，不需要执行本节。

```bash
OPENSSL_SRC="$(cygpath -u "$RUNNER_TEMP")/openssl-src"
OPENSSL_BUILD="$(cygpath -u "$RUNNER_TEMP")/openssl-build"
OPENSSL_PREFIX_WIN="$(cygpath -m "$RUNNER_TEMP")/openssl-min"
scripts/fetch-openssl.sh "$OPENSSL_SRC"
bash scripts/build-openssl-minimal.sh "$OPENSSL_SRC" "$OPENSSL_BUILD" "$OPENSSL_PREFIX_WIN"

export NODESTONE_OPENSSL_PREFIX="$OPENSSL_PREFIX_WIN"
export NODESTONE_OPENSSL_STATIC=1
# 构建 libtorrent 时额外传入：
#   -DCMAKE_PREFIX_PATH="<Boost>;$NODESTONE_OPENSSL_PREFIX"
#   -DOPENSSL_ROOT_DIR="$NODESTONE_OPENSSL_PREFIX"
#   -DOPENSSL_USE_STATIC_LIBS=ON
```

`NODESTONE_OPENSSL_STATIC=1` 用于构建 libtorrent 原生包本身；Windows x64 的原生包只携带 OpenSSL 头文件，不打包 OpenSSL DLL。[nodestone-engine/build.rs](../crates/nodestone-engine/build.rs) 根据原生包 `lib` 中是否存在 OpenSSL 导入库决定是否链接或暂存 OpenSSL DLL，因此静态链接时只需携带 libtorrent 与编译器运行库 DLL。SDK 打包脚本 `scripts/gen-sbom.py` 在该变量存在时把构建输入记录为 `static:openssl`（Apache-2.0），许可证文本来自 `third_party/licenses/openssl-LICENSE.txt`。该模式当前仅在 Windows x64 验证；Linux、macOS 与 Windows arm64 不使用。被裁掉的协议、算法与动态加载能力不属于支持范围，需要时应修改脚本并重新验证 TLS tracker/webseed 路径。构建环境变量的完整列表见 [构建指南](building.md)。

打包时可选变量 `NODESTONE_OPENSSL_VERSION` 用于静态 OpenSSL 写入 SBOM 的版本；`fetch-openssl.sh` 在 CI 中写入该变量，未设置时为 `3.6.2`。source 与版本也记录在 `native.json` 所引用的 SBOM 组件中；只安装头文件与两个静态库的前缀不提供 OpenSSL 许可证文件，因此许可证随包显式来自仓库内的 `third_party/licenses/openssl-LICENSE.txt`。
