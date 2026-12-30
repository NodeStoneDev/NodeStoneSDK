# 发布手册

本文面向拥有仓库写权限的维护者，说明如何通过 [native-release.yml](../.github/workflows/native-release.yml) 构建、打包并发布 NodeStone SDK 的原生库、Java 绑定与 .NET 绑定，并把 `nodestone-engine` 与 `nodestone-core` 发布到 crates.io（仅正式版）。发布工作流当前覆盖 Linux x64、Linux arm64、Windows x64、Windows arm64（MSYS2 CLANGARM64、gnullvm 工具链）、macOS arm64/x64 与 Android arm64 七个目标；Android 只产出 `arm64-v8a` AAR 与同名 `.sha256`，不进入归档校验的 native/java/dotnet 包集合。Rust 引擎另支持 Windows x64 MSVC（`libtorrent-ns-sys` 2.1.3-ns.3 起提供预编译原生包，`ci.yml` 的 `windows-msvc` 任务在 MSVC 工具链上验证），Windows 发布包同时附带供 MSVC 链接的导入库。发布内容由工作流生成，只描述本次标签对应的产物；每个归档还会生成并携带 SBOM、第三方声明、`native.json` 与 `sha256sums.txt`。

## 版本与标签
- 版本的唯一来源是根目录 `Cargo.toml` 中 `[workspace.package]` 的 `version`，工作区各 crate、Java JAR 名和 .NET 程序集版本都应与之相同。`crates/nodestone-core/Cargo.toml` 对 `nodestone-engine` 的精确版本依赖（`version = "=<version>"`）也必须随每次发版同步修改，否则 crates.io 发布校验会失败。GitHub Release 打包阶段只使用标签或手动输入中的版本字符串；`publish-crates` 会校验 `native-v` 后缀与 `nodestone-core` 版本一致，不一致时不发布 crates.io。维护者仍必须自行确保所有产物版本一致。
- 触发自动发布的标签格式为 `native-v<SDK 版本>`，例如当前版本的标签是 `native-v0.5.4`。推送该格式的标签会运行平台构建任务（预发布只构建 Linux x64、Windows x64 与 Android arm64）与归档校验任务，全部成功后才执行发布任务。
- 预发布判断基于去掉 `native-v` 前缀后的版本字符串：包含连字符 `-` 时，发布任务自动传入 `--prerelease`；不含连字符时按正式版本发布。标签名前缀不参与该判断。
- 手动试运行（`workflow_dispatch`）用于验证六平台构建、打包与归档校验。在 Actions 页面选择 `native-release`，填入 `version` 后运行即可；此时发布任务的条件不满足，不会创建或修改 GitHub Release，只会上传六个平台的构建产物。合并发布前应先完成一次手动试运行，或确认分支上的提交已有通过的发布工作流记录。
- 不要用 `ci.yml` 的普通分支构建代替发布验证：`ci.yml` 的默认门槛在 Linux x64、Linux arm64 与 Windows x64 上检查 Rust 与 C 冒烟测试，以及 Java 与 .NET 绑定构建和冒烟，另有 `windows-msvc` 任务用 MSVC 工具链运行 Rust 格式、Clippy 与工作区测试；Windows arm64 与 macOS 只在 `native-release.yml` 中构建。`ci.yml` 不生成发布压缩包，也不执行归档校验。

## 工作流阶段
1. **触发与并发。** 工作流由 `native-v*` 标签推送或 `workflow_dispatch` 触发；仓库默认权限为只读，只有 `publish` 任务申请 `contents: write`。工作流使用 `native-release-${{ github.ref }}` 并发组并关闭自动取消，避免同一标签的发布任务互相打断。
2. **版本解析。** 每个平台任务先运行版本解析步骤：标签触发时从 `github.ref_name` 去掉 `native-v`，手动触发时取 `inputs.version`，结果作为该任务的 `version` 输出，后续打包、Java 与 .NET 构建以及发布说明都使用它。
3. **六平台构建、测试与打包。** `linux`（x64 与 arm64）、`windows`（x64）、`windows-arm64`、`macos`（arm64 与 x64）六个平台任务并行执行，步骤顺序基本一致（Windows x64 在构建 libtorrent 前额外构建最小静态 OpenSSL；Windows arm64 只运行 Rust 构建与测试，不运行 Clippy）：
  - 拉取锁定的 libtorrent 提交，按 [building.md](building.md) 的级别 2 开关构建并安装共享库，执行 `scripts/libtorrent-trim.sh stamp`，设置 `NODESTONE_LIBTORRENT_PREFIX` 与 `NODESTONE_TRIM_LEVEL=2`；
  - Windows x64 从锁定的 OpenSSL 3.6.2 源码构建最小静态 OpenSSL，设置 `NODESTONE_OPENSSL_PREFIX` 与 `NODESTONE_OPENSSL_STATIC=1`，并以 `OPENSSL_ROOT_DIR`、`OPENSSL_USE_STATIC_LIBS=ON` 构建 libtorrent；其余平台继续使用系统 OpenSSL；
   - 安装稳定版 Rust，执行 Clippy 检查、Release 工作区构建和测试，并编译、运行 Release 版 C 冒烟测试；
   - 构建 Java JNI 库、Java 类、测试类与 `nodestone-sdk-<version>.jar`，运行 `ctest`；构建 .NET Release 程序集与两个冒烟项目并运行；Windows 任务先用 [make-msvc-import-lib.sh](../scripts/make-msvc-import-lib.sh) 从构建出的 `nodestone.dll` 导出表生成 `nodestone.lib`，再通过 `NODESTONE_MSVC_IMPORT_LIB` 交给打包脚本；
   - 调用 [package-050.sh](../scripts/package-050.sh) 分别生成 `native`、`java`、`dotnet` 三种包，把归档与校验文件放入 `dist`，上传为 `release-linux-x64`、`release-linux-arm64`、`release-windows-x64`、`release-windows-arm64`、`release-macos-arm64`、`release-macos-x64`。上传步骤设置 `if-no-files-found: error`，缺少产物即失败。打包任务设置 `GITHUB_SHA`，在打包前导出 `SOURCE_DATE_EPOCH`（默认取当前提交时间），并通过 `NODESTONE_LIBTORRENT_PIN` 指向拉取脚本写出的 `.pin.json`；Linux 与 macOS 任务由 `actions/setup-python` 提供 Python 3，Windows 任务使用 MSYS2 的 Python。
   - 打包脚本在暂存完成后按“载荷文件 → `sbom.cdx.json` → `THIRD-PARTY-NOTICES.txt` 与 `licenses/` → `native.json` → `sha256sums.txt`”的顺序生成元数据，再调用 [pack.py](../scripts/pack.py) 生成确定性归档；`README.md` 会列出这些文件及其用途。
4. **归档校验。** `verify` 任务（显示名 `verify-<平台>`）依赖六个平台任务，在 Ubuntu 24.04 上逐平台下载 artifact，并对其运行 [verify-package.sh](../scripts/verify-package.sh)。脚本检查归档命名与 `.sha256`、归档成员和符号链接安全、`README.md` / `LICENSE` 与头文件中的 ABI 标识、native/java/dotnet 三种包的目录布局、ELF 的 SONAME/`$ORIGIN`/依赖闭包与 Mach-O 的 install name/`@loader_path`/依赖闭包，并确认每个平台三类包齐全且没有旧库名或旧版措辞。脚本还会解包核对每个包必需的 `sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`：校验和清单中的文件必须存在且哈希一致，`native.json` 的随包文件哈希必须与实际文件一致，SBOM 必须是含基本字段的合法 JSON，NOTICES 引用的许可证文件必须存在，`README.md` 必须列出实际包含的元数据文件。
5. **发布。** `publish` 任务（显示名 `publish-github-release`）只对 `refs/tags/native-v` 运行，依赖 `verify` 全部成功。预发布会跳过部分平台任务，依赖链中含 skipped 任务时 GitHub 不会仅凭 `github.event_name` 运行下游任务，因此该任务的 `if` 使用 `!cancelled()` 并显式检查 `needs.verify.result == 'success'`；`publish-crates` 同样显式检查 `needs.publish.result == 'success'`。它下载并合并六个平台的 artifact 到 `dist`，生成发布说明后调用 `gh release`：
   - 标签还没有 Release 时，用 `gh release create` 创建 Release，标题为 `Nodestone native bundle <标签>`，并上传 `dist/*`；
   - 标签已有 Release 时，用 `gh release edit` 更新标题和说明，再用 `gh release upload --clobber` 覆盖上传 `dist/*`；
   - 版本字符串含连字符时，创建或编辑 Release 均附加 `--prerelease`。
6. **发布 crates.io 源码包（仅正式版）。** `publish-crates` 任务（显示名 `publish-crates-io`）只在标签触发且 `release-meta` 判定版本字符串不含连字符（正式版）时运行，依赖 GitHub Release `publish` 成功；预发布（如 `0.6.0-pre.1`）完全跳过该任务。它使用 `id-token: write` 权限与 `rust-lang/crates-io-auth-action@v1` 换取短期 crates.io token，不保存长期 API token。任务在 Ubuntu 24.04 上按级别 2 构建锁定的 libtorrent-ns，校验版本后依次发布 `nodestone-engine` 与 `nodestone-core`（crate 内包含 `native/engine` 垫片源码，但不包含 libtorrent/Boost/OpenSSL 二进制）。已存在的同版本 crate 会跳过，`nodestone-core` 在等待新建的 engine 进入索引时会重试。

### crates.io Trusted Publishing 配置
首次发布 crate 只能使用 API token；crate 创建后，在 crates.io 的 `nodestone-engine` 与 `nodestone-core` 各自页面进入 **Settings → Trusted Publishing → Add**，平台选 GitHub，填写：

| 字段 | 值 |
| --- | --- |
| Repository owner | `NodeStoneDev` |
| Repository name | `NodeStoneSDK` |
| Workflow filename | `native-release.yml` |
| Environment | 留空（工作流未声明 environment） |

两个 crate 都要配置。配置后无需在 GitHub 仓库添加 `CARGO_REGISTRY_TOKEN` secret；该 job 从 GitHub OIDC 获取短期 token。crates.io 版本不可覆盖，若已发布的版本有缺陷，应修复并提升版本后重新发布，旧版本只能 yank，不能替换文件。

## 产物与包内布局
包名统一为 `nodestone-sdk-<kind>-<version>-<os>-<arch>.<ext>`，其中 `kind` 为 `native`、`java` 或 `dotnet`，`os` 为 `linux`、`windows` 或 `macos`，`arch` 为 `x64` 或 `arm64`。Windows 归档为 `.zip`，Linux 与 macOS 归档为 `.tar.gz`；每个归档旁都有同名 `.sha256` 文件。归档由 `pack.py` 生成：条目按路径排序，mtime 取自 `SOURCE_DATE_EPOCH`，tar 的属主为 `0`、gzip 头不写文件名且 mtime 为 `0`，zip 使用固定时间戳，权限统一归一化并保留可执行位与符号链接。当前工作流产生 `linux-x64`、`linux-arm64`、`windows-x64`、`windows-arm64`、`macos-arm64` 与 `macos-x64` 六组目标。Linux 归档在 Ubuntu 24.04 上构建，运行时需要 glibc 2.39 或更新版本。

三种包的根目录还会包含同一组发布元数据与校验文件：`sbom.cdx.json`（CycloneDX 1.5，列出 SDK、`Cargo.lock` 中的 Rust 依赖、锁定的 libtorrent 提交、随包共享库及各自许可证与 SHA-256；Windows x64 还把静态链接的 OpenSSL 记录为 `static:openssl` 构建输入，不把它误报为随包 DLL）、`THIRD-PARTY-NOTICES.txt`（逐组件声明，并引用 `licenses/` 中的许可证文本）、`licenses/`（实际随包第三方组件的许可证文本，Windows x64 含 `openssl-LICENSE.txt`）、`native.json`（SDK 与 ABI/NCP 版本、提交与标签、构建工具链、libtorrent `.pin.json`、`libtorrent_trim` 字段、随包文件清单及 SBOM/NOTICES 摘要）与 `sha256sums.txt`（包内全部文件除自身外的 SHA-256 清单）。`native.json` 的 `files` 不包含自身与 `sha256sums.txt` 以避免循环；`sha256sums.txt` 覆盖载荷、SBOM、NOTICES、`licenses/`、`native.json` 与 `README.md`。解包后可用 `sha256sum -c sha256sums.txt`（macOS 用 `shasum -a 256 -c sha256sums.txt`）核对包内文件。

`native` 包布局如下（只包含当前平台对应的库文件；`README.md`、`LICENSE` 与头文件在三个平台都提供）：

```text
LICENSE
README.md
include/nodestone/nodestone.h
bin/nodestone.dll                      # Windows
bin/<运行时依赖 DLL>                   # Windows
lib/libnodestone.dll.a, lib/nodestone.lib  # Windows MinGW/clang 与 MSVC 导入库
lib/libnodestone.so.0                  # Linux
lib/libnodestone.so -> libnodestone.so.0
lib/<运行时依赖库>                     # Linux
lib/libnodestone.0.dylib               # macOS
lib/libnodestone.dylib -> libnodestone.0.dylib
lib/<运行时依赖库>                     # macOS
```

`java` 包把所有文件放在归档根目录，包含 JAR、对应平台的 JNI 库、`nodestone` 原生库、运行时依赖库以及 `LICENSE`、`README.md`：

```text
LICENSE
README.md
nodestone-sdk-<version>.jar
nodestone_jni.dll                      # Windows
libnodestone_jni.so                    # Linux
libnodestone_jni.dylib                 # macOS
nodestone.dll                          # Windows
libnodestone.so.0 + libnodestone.so 符号链接          # Linux
libnodestone.0.dylib + libnodestone.dylib 符号链接    # macOS
<对应平台的运行时依赖库>
```

`dotnet` 包把托管程序集放在 `lib/netstandard2.0/`，把原生库与运行时依赖放在 `bin/`，根目录同样有 `LICENSE` 与 `README.md`：

```text
LICENSE
README.md
lib/netstandard2.0/Nodestone.Sdk.dll
bin/nodestone.dll                      # Windows
bin/libnodestone.so.0 + libnodestone.so 符号链接      # Linux
bin/libnodestone.0.dylib + libnodestone.dylib 符号链接 # macOS
bin/<对应平台的运行时依赖库>
```

Linux 共享库的 SONAME 为 `libnodestone.so.0`，打包时用 `patchelf` 清理构建期搜索路径并把运行时依赖目录设为 `$ORIGIN`；macOS 的 install name 为 `@rpath/libnodestone.0.dylib`，依赖使用 `@loader_path` 并执行 ad-hoc 签名；Windows 同时提供 MinGW/clang 导入库 `libnodestone.dll.a` 与 MSVC 导入库 `nodestone.lib`，并把所需 DLL 收集到对应目录。打包脚本会剥离符号与调试信息（`strip` 失败不致命，可用环境变量 `STRIP` 覆盖工具）。脚本每次用临时目录暂存文件，并在写入前删除同名归档及其 `.sha256`；每次发布仍建议从干净的 `dist` 开始。生成元数据需要 Python 3、`NODESTONE_LIBTORRENT_PIN`（或前缀下的 `.pin.json`）、`SOURCE_DATE_EPOCH` 与 `GITHUB_SHA` 等输入；缺少随包库的 SBOM 映射或无法取得许可证文本时脚本会失败，而不是生成不完整元数据。

## GitHub Release 约定
- 标题固定为 `Nodestone native bundle <标签>`，其中 `<标签>` 包含 `native-v` 前缀，例如 `Nodestone native bundle native-v0.5.4`。
- 正文由工作流内嵌的中文模板生成，不读取仓库中的其它文件。模板说明这是预构建原生层，并列出 Windows x64、Linux x64/arm64、macOS arm64/x64 的原生库与头文件，Java 绑定的 JAR、JNI 库与原生库，.NET 绑定的 `Nodestone.Sdk.dll` 与原生库，以及每个包都包含 `README.md`、`LICENSE`、对应平台库和运行时依赖，以及 `sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`。
- 同一标签重跑时，工作流会覆盖 Release 标题与正文，并重新上传 `dist/*`；手工修改过的 Release 说明不会保留。
- 预发布版本自动带 `--prerelease`，无需在标签或输入中额外声明；正式版本不应带预发布后缀。
- 上传的资产为 `dist/*`，包括三种归档及其 `.sha256` 校验文件。下载后可在同一目录校验：

```bash
sha256sum -c *.sha256
# macOS 未安装 sha256sum 时使用：shasum -a 256 -c *.sha256
```

## 发布前检查清单
- [ ] 根 `Cargo.toml` 的工作区版本已经确定，且与计划使用的 `native-v<SDK 版本>` 标签后缀一致；`Cargo.lock` 已随依赖变化提交。
- [ ] `NODESTONE_TRIM_LEVEL=2` 与 libtorrent 前缀的 `share/nodestone/libtorrent-trim.txt` stamp 一致，`native.json` 的 `libtorrent_trim.level` 为 2。
- [ ] Windows x64 包使用最小静态 OpenSSL：`NODESTONE_OPENSSL_STATIC=1`，`sbom.cdx.json` 含 `static:openssl`（3.6.2）且 `bin/` 中没有 `libssl-*`/`libcrypto-*` DLL，`licenses/` 含 OpenSSL 许可证文本。
- [ ] 目标提交上的 `ci.yml` 已通过默认平台的 Rust、C、Java、.NET 检查；分支上的 `native-release` 手动试运行已通过，六个平台 artifact 均已生成且 `verify` 任务全部通过。
- [ ] `cmake/libtorrent-ns.lock` 的提交、分支与子模块是本次预期的输入；`cmake/fork-pending/` 中的补丁集合已确认，`scripts/fetch-libtorrent.sh` 运行后生成的 `.pin.json` 与预期一致。
- [ ] 工作区干净，标签指向已通过检查的同一提交；没有未提交的打包脚本、工作流或绑定改动。
- [ ] `nodestone-engine` 与 `nodestone-core` 的 crates.io Trusted Publishing 已按上表配置（或已确认两个 crate 的同版本均已发布，任务会跳过）；若 crates.io 发布已部分完成，不要修改同版本已有产物，修复 core 后可重跑该任务。
- [ ] 抽查六个平台的包：`native` 包含头文件、导入库/共享库与符号链接；`java` 包含 JAR、JNI 库与原生库；`dotnet` 包含托管程序集与 `bin/` 下的原生库；三类包均有 `LICENSE` 与 `README.md`。
- [ ] 抽查每个包都含 `sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`，解包后校验和清单与 `native.json` 中的文件哈希均通过，`README.md` 与实际文件一致；`verify-package.sh` 已在 `dist` 上通过。
- [ ] 确认打包使用的 `SOURCE_DATE_EPOCH`、`GITHUB_SHA`、`GITHUB_REF_NAME` 与 `.pin.json` 符合预期；重复打包同一暂存内容时归档字节一致。
- [ ] 归档文件名包含正确的 `<kind>`、`<version>`、`<os>`、`<arch>`，同名 `.sha256` 校验通过。
- [ ] 预发布版本的后缀包含 `-`，正式版本不含；Release 标题、正文与预发布状态符合约定。
- [ ] 确认没有在构建后手工替换归档内容；若需要修改包内容，应修改脚本或工作流并重新运行。

## 失败与撤回处理
- **构建、测试、打包或归档校验失败。** 发布任务不会运行。若只是临时性问题，可在 Actions 页面重新运行失败的任务；若需要修改代码，先修复并验证，再重新触发。对已推送的标签，可移动标签到新提交后强制推送（`git tag -f <标签> <提交>` 后 `git push --force origin <标签>`）；若标签受保护，先删除远端标签再重新推送。
- **只需重跑发布任务。** 六个平台任务与 `verify` 均成功后，若 `publish` 失败，可在工作流运行页重跑失败任务。发布任务会识别已有 Release，更新标题与正文，并用 `--clobber` 覆盖上传 `dist/*`。但它不会删除已在 Release 中、而本次 `dist` 中不存在的多余资产；需要彻底清理时先删除 Release，再重跑六个平台任务、`verify` 与发布任务。
- **移除错误的 Release 与标签。** 在确认需要撤回后，删除 Release、远端标签与本地标签，再按修正后的提交重新打标签：

```bash
gh release delete <标签> --yes
git push origin :refs/tags/<标签>
git tag -d <标签>
```

- **只验证不发布。** 任何不确定的改动都应先用手动 `workflow_dispatch` 在分支上试运行；确认产物无误后再创建并推送 `native-v*` 标签。删除标签前不要推送同名新标签，以免触发两次并发生成 Release 的发布任务。
