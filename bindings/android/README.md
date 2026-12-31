# Nodestone Client SDK — Android 绑定

这是一个 Gradle 工程，产物是 `nodestone-sdk-android-<version>-arm64-v8a.aar`：包含 `io.nodestone.sdk` Java 绑定、Android 专用的信任锚桥接与做种前台服务辅助类，以及 `arm64-v8a` 的 `libnodestone.so`、`libnodestone_jni.so`、`libtorrent-rasterbar.so`、`libc++_shared.so`。

当前范围：

- ABI 只有 `arm64-v8a`；`minSdk 26`，`compileSdk 35`，`targetSdk 35`（示例应用）。
- 不发布 Maven 坐标、AAB、armv7 或 x86_64 产物；宿主把 AAR 作为本地依赖引入。x86_64 只由 CI 仪器测试任务以 `--jni-only` 生成临时 JNI 库，不组装 AAR、不进入发布。
- HTTP 与 libtorrent 继续使用 OpenSSL（不切换到 rustls 或 BoringSSL）；Android 上的 OpenSSL 3.6.2 由 `scripts/build-openssl-android.sh` 从源码构建为静态库，同一份前缀同时供 libtorrent 与 Rust `openssl-sys` 使用。
- Android 没有可用的系统 PEM CA 文件，信任锚由 `AndroidTrust` 从应用的 `X509TrustManager` 导出；libtorrent 通过 `ns_tls_ca_bundle` 会话设置（已并入 fork 的 `NS` 分支，锁定的提交包含它）加载同一个文件。

## 1. 构建

需要：Linux（推荐 `ubuntu-24.04`，CI 环境）、JDK 17、Android SDK（platform 35、build-tools 35.0.0）、NDK r28c（`28.2.13676358`）、Gradle 8.9+、CMake、Ninja、Perl、`patchelf`、Boost 头文件（默认 `/usr/include`）、Rust stable 及 `aarch64-linux-android` 目标。

```bash
rustup target add aarch64-linux-android
export ANDROID_NDK_ROOT="$ANDROID_SDK_ROOT/ndk/28.2.13676358"
scripts/build-android.sh --with-sample
```

脚本依次执行：

1. `scripts/fetch-openssl.sh` 拉取固定版本 OpenSSL 3.6.2，`build-openssl-android.sh` 以 `android-arm64`、`-D__ANDROID_API__=26` 与 `no-shared` 及最小特性集构建静态前缀。
2. `scripts/fetch-libtorrent.sh` 拉取 `cmake/libtorrent-ns.lock` 固定的提交并应用 `cmake/fork-pending/*.patch`（当前目录为空，`ns_tls_ca_bundle` 已并入 fork 的 `NS` 分支并包含在固定提交中），`build-libtorrent-android.sh` 用 NDK 工具链构建 libtorrent，关闭 webtorrent、tests、examples、tools 与 python-bindings，并把装好的带版本号的库复制为无版本 `libtorrent-rasterbar.so`、用 `patchelf --set-soname` 修正 SONAME。
3. `scripts/stage-sys-prefix.sh` 组装完整 sys 前缀（Boost、OpenSSL 头文件），以 `NODESTONE_LIBTORRENT_NS_PREFIX`、`NODESTONE_LIBTORRENT_PREFIX` 覆盖 `libtorrent-ns-sys` 的预编译包查找。
4. `cargo build --release --target aarch64-linux-android -p nodestone-capi` 构建 `libnodestone.so`；`OPENSSL_DIR` 指向静态 OpenSSL，`OPENSSL_STATIC=1`，`CXXSTDLIB=c++_shared`。
5. CMake 用 NDK 构建 `libnodestone_jni.so`（Android 分支不链接 libjvm），把四个 `.so` 放到 `build-android/jniLibs/arm64-v8a/`。
6. Gradle 组装 AAR，并运行示例应用的 debug/release 构建；最后 `scripts/verify-android.py` 校验 ELF ABI、16KB `PT_LOAD` 对齐、SONAME、`DT_NEEDED` 白名单、不导出 OpenSSL 符号，以及 AAR 布局和必需类。

产物在 `build-android/dist/nodestone-sdk-android-<version>-arm64-v8a.aar`，旁边有同名 `.sha256`。`--skip-native` 可复用已有的原生构建，需提供 `NODESTONE_LIBTORRENT_NS_PREFIX`、`NODESTONE_LIBTORRENT_PREFIX`、`OPENSSL_PREFIX`。测试用的 x86_64 原生构建用 `NODESTONE_ANDROID_ABI=x86_64 scripts/build-android.sh --jni-only`，只产出 `build-android/jniLibs/x86_64/`，会被脚本拒绝组装或发布 AAR。

### 构建口径与限制

- **布局探针**：交叉编译无法执行目标架构的布局探针，`build-android.sh` 按现有跨架构构建约定设置 `NODESTONE_ALLOW_UNVERIFIED_LAYOUT=1`，生成的 `nse_layout.h` 中 `NSE_LAYOUT_VERIFIED=0`，运行期指纹校验关闭。`build-libtorrent-android.sh` 会写入与 SDK 相同的裁剪级别 stamp，`build.rs` 仍会核对两者一致；设备和模拟器冒烟测试是这类构建的必需验收项。
- **静态 OpenSSL 符号**：libtorrent 的 CMake 共享链接标志和 Rust 目标链接参数都加 `-Wl,--exclude-libs,ALL`，`libnodestone.so` 与 `libtorrent-rasterbar.so` 都静态包含 OpenSSL，但导出表不得出现 `SSL_`/`OPENSSL_`/`ossl_` 符号（`verify-android.py` 校验）。
- **C++ 运行时**：JNI、引擎垫片、libtorrent 统一使用 NDK r28c 的 `c++_shared`，AAR 带该 NDK 的 `libc++_shared.so`，避免应用同时带两份 libc++。
- **fork 补丁**：`ns_tls_ca_bundle` 已并入 `NodeStoneDev/libtorrent-ns` 的 `NS` 分支（`c5ac27fc2`，`612abd0b9` 合并），`cmake/fork-pending/` 当前为空；后续补丁仍按 `fetch-libtorrent.sh` 的流程处理。
- **NDK 模块**：Gradle 不配置 `externalNativeBuild`，原生库由脚本预先放入 `jniLibs`；`nodestoneJniLibsDir` 可指向外部目录，其下按 `<abi>/<name>.so` 组织（即脚本产出的 `build-android/jniLibs`）。需要本机已有可用 NDK 仅用于脚本构建，Gradle 本身不需要 AGP 下载 NDK。

## 2. 接入 AAR

把 AAR 放到应用模块的 `libs/`：

```kotlin
android {
    defaultConfig {
        minSdk = 26
        ndk {
            abiFilters += "arm64-v8a"
        }
    }
}

dependencies {
    implementation(files("libs/nodestone-sdk-android-0.5.4-arm64-v8a.aar"))
}
```

AAR 的清单自动合并 `NodestoneSeedService`（`exported=false`、`foregroundServiceType="dataSync"`）；库自身不声明权限、不申请权限、不自动启动任何服务。`consumer-rules.pro` 已随 AAR 提供，开启 R8 时保留 `io.nodestone.sdk.**` 与 native 方法。

Java 类在 `io.nodestone.sdk`（与桌面 Java 绑定同源），Android 辅助类在 `io.nodestone.sdk.android`。

## 3. 最小示例

```java
Context app = context.getApplicationContext();
Path bundle = AndroidTrust.exportTrustBundle(app); // 可在后台线程调用
File root = app.getFilesDir();
File downloads = new File(app.getExternalFilesDir(null) != null
        ? app.getExternalFilesDir(null) : root, "nodestone/downloads");

Options options = Options.builder()
        .tlsExtraRootCertificates(Collections.singletonList(bundle.toString()))
        .build();

// create() 与 getFile() 是阻塞调用，放到工作线程；UI 代码用 getFileAsync 等异步 API。
NodestoneClient client = NodestoneClient.create(
        Provider.minecraft(),
        new File(root, "nodestone/cache").toPath(),
        downloads.toPath(),
        options);
String path = client.getFile("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
```

`android:extractNativeLibs="false"`（AGP 对 minSdk 23+ 的默认值）下，`System.loadLibrary("nodestone_jni")` 从应用 native 库目录解析同目录的 `libnodestone.so`、`libtorrent-rasterbar.so` 与 `libc++_shared.so`；不要只把 JNI 库单独拷到别处。示例应用在 `sample/`，演示创建客户端、下载清单、做种已缓存种子、切换前台服务与网络计费回调。

## 4. 信任锚桥接

Android 应用没有可供 OpenSSL 默认搜索的 PEM 文件；`TrustManagerFactory` 初始化为空 KeyStore 时得到的是应用生效的默认信任配置，会应用应用的 `network_security_config`（包括 debug-overrides 与声明信任用户 CA 的配置）。

`AndroidTrust.exportTrustBundle(context)`：

- 读取默认 `TrustManagerFactory` 中所有 `X509TrustManager.getAcceptedIssuers()`，去重后把每个证书按 64 列 Base64 写成一个 PEM 块，合并到 `<filesDir>/nodestone/trust-bundle.pem`；
- 同目录临时文件写完后原子替换；没有 X.509 信任锚时抛 `IllegalStateException`，写文件失败抛 `IOException`；
- 是一份**信任锚快照**，不是逐握手回调 `TrustManager`：`network_security_config` 的 `pin-set`、自定义 `TrustManager`、`cleartextTrafficPermitted` 策略对原生 HTTP/libtorrent 连接不生效；明文 HTTP 与 libtorrent 协议由 SDK 自己的配置决定。需要证书固定的应用应使用 SDK 的 `tlsExtraRootCertificates` 传入自己的根证书/中间证书，并在应用层校验结果。

同一个路径同时传给 HTTP（`TlsConfig::extra_root_certificates`，支持单文件多张 PEM 证书）与 libtorrent（`ns_tls_ca_bundle` 调用 `SSL_CTX` 的 `load_verify_file`）。`extra_root_certificates` 在 `create()` 时合并到 `<session_state>/extra-root-cas.pem`；`setOptions()` 修改 `tls` 会被拒绝，信任配置变化后需重新导出 bundle 并重建客户端（或调用 `setOptions` 之外的生命周期重建流程）。libtorrent 的证书校验按 OpenSSL 默认规则进行。

## 5. 做种与前台服务

SDK 的做种 API（`seedTorrent`、`seedDownloaded`、`seedVersion`、`seedStatus` 等）在 Android 上与桌面一致可用；`NodestoneSeedService` 是可选辅助类，只负责让进程在前台服务状态、持有 `PARTIAL_WAKE_LOCK` 并在已授权时持有一个 Wi-Fi `MulticastLock`（本地发现）。它不创建或关闭 `NodestoneClient`，也不替宿主决定何时做种。

宿主需要声明：

```xml
<uses-permission android:name="android.permission.INTERNET" />
<uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
<uses-permission android:name="android.permission.FOREGROUND_SERVICE" />
<uses-permission android:name="android.permission.FOREGROUND_SERVICE_DATA_SYNC" />
<uses-permission android:name="android.permission.POST_NOTIFICATIONS" /> <!-- Android 13+ -->
<uses-permission android:name="android.permission.WAKE_LOCK" />
<uses-permission android:name="android.permission.CHANGE_WIFI_MULTICAST_STATE" />
```

```java
// 先创建客户端并通过用户同意的策略开启做种，再切前台服务。
client.seedDownloadedAsync(torrentHash).get();
NodestoneSeedService.start(context, "我的启动器", "正在分享缓存文件", 0);
// 停止：
NodestoneSeedService.stop(context); // 或客户端 close() 前由宿主自行停止
```

- Android 15 对 `dataSync` 前台服务有 24 小时内 6 小时的限制；系统到达限制时会回调 `onTimeout()`，服务执行 `stopSelf()`，后台做种随之停止；宿主回到前台后可再次调用 `start()`。该服务的 `foregroundServiceType` 固定为 `dataSync`，若宿主需要 `specialUse` 等其他类型，请自行声明服务或修改 AAR 集成方式。
- Android 12+ 从后台启动前台服务可能抛 `ForegroundServiceStartNotAllowedException`；`start()` 在宿主处于前台时调用（或由用户操作触发），不在后台广播里调用。
- 电池优化白名单、厂商后台策略和网络切换由宿主负责；不建议依赖做种服务在省电模式下长期运行。
- 网络计费：`NodestoneClient.setNetworkCost("metered" | "unmetered" | "unknown")`，宿主监听 `ConnectivityManager.NetworkCallback` 并按 `NET_CAPABILITY_NOT_METERED` 更新；调用放到工作线程，避免阻塞主线程。
- 网络切换后 SDK 不自动重建 libtorrent 会话；需要按应用策略暂停/恢复做种或重建客户端。
- 本地存储：缓存与做种目录应使用 `Context.getFilesDir()` 或 `Context.getExternalFilesDir(null)` 下的绝对路径；下载目录不要硬编码外部存储路径。

## 6. 平台与验证状态

- 产物只含 `arm64-v8a`，最低 Android 8.0（API 26）；示例 `targetSdk` 为 35。
- 依赖：无第三方运行时 Java 依赖；示例应用只依赖 Android 平台 API 与 SDK AAR。
- `scripts/verify-android.py --jni-dir <dir> --aar <aar> --toolbin <NDK bin>` 可单独重复构建后的静态校验（16KB 对齐、SONAME、`DT_NEEDED`、OpenSSL 符号隐藏、AAR 内容）。
- 仪器测试在 `nodestone/src/androidTest/java`：`AndroidTrustTest` 校验从平台导出的 PEM 多证书与原子替换，`ClientSmokeTest` 校验 JNI 库加载、创建客户端与网络计费设置。`ci.yml` 的 `android-instrumented` 任务用仅测试的 x86_64 JNI 库在 API 35 x86_64 模拟器上运行它们，只在推送到 `main` 和手动 `workflow_dispatch` 时运行，pull request 不跑；在 arm64 设备上运行：

```bash
cd bindings/android
gradle --no-daemon -PnodestoneVersion=0.6.0-pre.1 \
  -PnodestoneJniLibsDir="$PWD/../../build-android/jniLibs" \
  :nodestone:connectedDebugAndroidTest
```

- 当前 Windows 开发机没有 JDK、Gradle、Android SDK/NDK 或 adb，未能在本机运行上述脚本、Gradle、仪器测试或设备冒烟；已加入 `ci.yml` 的 `android-arm64` 任务（每个 PR 构建 AAR、示例、lint 与仪器测试编译）、`android-instrumented` 任务（仅 main 推送与手动触发的 x86_64 模拟器仪器测试）与 `native-release.yml` 的 `android-arm64` 发布任务。首次 CI 运行后的结果（包括 lint 与 Gradle 插件版本兼容性、真机 16KB 页与做种前台服务验证）需补记到本节。
- 真机/模拟器验收还需覆盖：API 35 的 16KB 页设备（`adb shell getconf PAGE_SIZE` 输出 16384）、下载官方 HTTPS 文件、AndroidTrust 导出的信任锚用于 HTTP 与 libtorrent HTTPS web seed、系统/用户 CA 正反例、`NodestoneSeedService` 的前台通知与 `onTimeout()` 停止、minify 后的示例 release 包。

## 7. 相关文件

- `scripts/build-openssl-android.sh`、`scripts/build-libtorrent-android.sh`、`scripts/build-android.sh`、`scripts/verify-android.py`：构建与静态校验。
- libtorrent fork 的 `NS` 分支：`ns_tls_ca_bundle` 设置由提交 `c5ac27fc2` 引入（经 `612abd0b9` 合入 `NS`），SDK 固定提交为 `c5ac27fc2`。
- `crates/nodestone-core/src/http.rs`：`decode_certificate_pem` 与多证书 `extra_root_certificates` 解析；`crates/nodestone-core/src/client.rs`：`prepare_extra_root_bundle` 与 `tls` 不可变校验。
- `crates/nodestone-engine/native/engine/nse.h`、`nse_engine.cpp`：`nse_session_config::tls_ca_bundle`。
- `bindings/android/nodestone/src/main/java/io/nodestone/sdk/android/AndroidTrust.java`、`NodestoneSeedService.java`：Android 辅助类。
