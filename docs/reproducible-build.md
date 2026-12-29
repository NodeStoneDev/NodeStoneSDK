# 可复现构建

本文面向需要审计或比较发布产物的维护者，说明 NodeStone SDK 当前受控的构建输入、仍受环境影响的环节、发布包携带的元数据，以及验证两次构建一致性的方法。这里的“可复现”指在相同输入、相同工具链与相同系统依赖下，并固定 `SOURCE_DATE_EPOCH` 后，同一暂存目录经 [pack.py](../scripts/pack.py) 生成的归档字节一致；项目不承诺跨机器、跨时间或跨平台得到完全相同的字节。每个发布包都会生成并携带 `sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt`、`licenses/`、`native.json` 与 `sha256sums.txt`。

## 已受控的构建输入

- **Rust 依赖锁定。** 根目录 [Cargo.lock](../Cargo.lock) 提交在仓库中，记录工作区各 crate 解析到的精确版本与校验和；[Cargo.toml](../Cargo.toml) 的 `[workspace.dependencies]` 给出依赖范围。CI 中的 `cargo build`、`cargo test` 与 `cargo clippy` 没有传 `--locked`，Cargo 在清单变化时可以更新锁文件；验证构建时建议显式使用 `--locked`，并确认源清单修改已同步提交锁文件差异。
- **libtorrent 固定提交与补丁摘要。** [cmake/libtorrent-ns.lock](../cmake/libtorrent-ns.lock) 固定 libtorrent 仓库、分支、提交与 `try_signal` 子模块提交；[fetch-libtorrent.sh](../scripts/fetch-libtorrent.sh) 按锁文件拉取并二次核对提交，然后按文件名顺序应用 `cmake/fork-pending/*.patch`。脚本把 `libtorrent_commit`、`libtorrent_version`、`try_signal_commit`，以及本轮实际应用的补丁摘要列表 `fork_pending_patches`（每项含 `name`、`sha256`、`bytes`）写入目标目录的 `.pin.json`；没有 `*.patch` 时该数组为 `[]`。`.pin.json` 另外记录抓取时观察到的 `libtorrent_branch_tip` 与 `libtorrent_branch_ahead_by`，它们只是分支状态的观测值，不是固定输入。
- **Rust Release 配置。** 根 `Cargo.toml` 的 `[profile.release]` 固定了 `opt-level = "s"`、`lto = "fat"`、`codegen-units = 1`、`debug = false`、`strip = "debuginfo"`、`incremental = false` 与 `panic = "unwind"`。其中 `panic = "unwind"` 与 C ABI 边界处捕获展开的约定配套，不应为追求产物差异而随意改动。
- **libtorrent 构建选项。** 当前 CI 与发布工作流不启用裁剪宏（`TORRENT_DISABLE_*`、`TORRENT_USE_I2P=0`、`TORRENT_HAVE_MMAP=0` 等）；`crates/nodestone-engine/build.rs` 也按未裁剪的公共头布局编译引擎垫片。自行构建 libtorrent fork 时必须保持与 CI 相同的选项，不得单独开启会改变公共类型布局的裁剪宏，否则垫片与 libtorrent 的动态库 ABI 不一致。
- **打包规范化与元数据。** [package-050.sh](../scripts/package-050.sh) 负责移除或替换打包阶段的路径与调试信息：Linux 使用 `patchelf` 清除构建期 RPATH，把 SONAME 设为 `libnodestone.so.0` 并加入 `$ORIGIN`；macOS 用 `install_name_tool` 改写依赖路径并做 ad-hoc 签名；Windows 收集导入库与运行库。共享库会执行 `strip`，剥离符号与调试信息；Rust Release 构建本身已带 `strip = "debuginfo"`。元数据生成顺序为载荷文件、`sbom.cdx.json`、`THIRD-PARTY-NOTICES.txt` 与 `licenses/`、`native.json`、`sha256sums.txt`。SBOM 是 CycloneDX 1.5 JSON，列出 SDK 自身、`Cargo.lock` 中的 Rust 依赖、锁定的 libtorrent 提交与随包共享库的 SHA-256；NOTICES 引用 `licenses/` 中实际存在的许可证文本；`native.json` 记录 SDK/ABI/NCP 版本、提交、工具链、libtorrent 固定信息、随包文件哈希以及 SBOM 与 NOTICES 摘要。所有生成脚本只使用 Python 标准库。
- **归档步骤。** 所有归档由 [pack.py](../scripts/pack.py) 生成：条目按路径排序、权限归一化（普通文件 `0644`，带执行位 `0755`，目录 `0755`，符号链接 `0777`）、tar 的 uid/gid 为 `0` 且用户与组名为空、mtime 取自 `SOURCE_DATE_EPOCH`（未设置时取当前提交时间，取不到则为 `0`）、gzip 头不写原文件名且 mtime 为 `0`、zip 使用固定的 DOS 时间戳。因此相同暂存目录与 epoch 会得到相同的压缩包；每个压缩包旁仍生成同名 `.sha256` 文件。

## 尚未保证逐字节一致的因素

- **工具链未固定。** CI 和发布工作流均安装 `stable` Rust 工具链，而不是固定到某个 `rustc` 版本；CMake、Ninja、GCC/Clang、链接器、`strip`、`patchelf`、`install_name_tool`、`codesign`、JDK 17 和 .NET SDK 8.0.x 的具体补丁版本由运行器镜像或系统包管理器决定。长期运行的 `ubuntu-latest`、`windows-latest` 与 `macos-15` 镜像也会更新，因此不同时间的构建会使用不同工具链。
- **系统依赖未固定。** libtorrent 使用锁定的源码，但它通过 CMake 查找并链接宿主机的 Boost、OpenSSL、SQLite 与 zlib；具体版本、编译选项和库路径由各平台环境决定。Windows x64 是一个例外：发布构建从固定版本和 SHA-256 的 OpenSSL 3.6.2 源码构建最小静态库，因此该依赖的源码输入固定，但 GCC、Perl 与 make 的版本仍由运行器决定。Rust 构建脚本通过 `NODESTONE_BOOST_PREFIX`、`NODESTONE_OPENSSL_PREFIX` 或 pkg-config/系统搜索路径定位 Boost 与 OpenSSL，并链接系统的 sqlite3、zlib 等库；Windows 还会从编译器目录复制 MinGW 运行库，Linux 与 macOS 会从系统库目录收集 `.so`/`.dylib`。打包时的 `ldd`、`otool` 或运行库收集结果会受这些版本影响，并会反映在 SBOM 与 `native.json` 的随包文件哈希中。
- **库字节未归一化。** 归档时间戳与权限已由 `pack.py` 归一化，但随包共享库与可执行文件仍受编译器、链接器、系统库和构建路径影响；`native.json` 不记录绝对路径，但会如实记录提交、标签与工具链版本。即使元数据一致，只要主机工具链或系统依赖不同，库哈希与归档仍可能不同。
- **主机与路径状态。** 检出目录、依赖前缀、临时暂存目录和编译器绝对路径可能进入调试信息、RPATH 或构建缓存；不同机器上的用户名、挂载点与文件系统时间也会影响库内容。当前没有容器化的固定构建环境，也没有对产物计算构建证明。
- **范围限制。** 持续集成的默认门槛验证 Linux x64、Linux arm64 与 Windows x64（GNU 工具链）；发布工作流额外验证 Windows arm64（gnullvm 工具链）、macOS arm64 与 macOS x64。Rust 的 MSVC 构建目标（`*-pc-windows-msvc`）仍不构建，也不提供可复现性承诺。Windows native 发布包额外附带由 MSVC `lib.exe /BREPRO` 从现有 DLL 导出表生成的 `nodestone.lib`，供 MSVC 程序链接该 C ABI；其字节仍取决于运行器的 Visual Studio 工具版本，不保证跨工具版本一致。

## 验证两次构建

如需判断某次变更是构建输入变化、工具链变化还是元数据变化，建议在同一台机器、同一依赖前缀和同一工具链下做两次干净构建，先比较原始库，再比较打包归档。先按 [building.md](building.md) 准备好 `NODESTONE_LIBTORRENT_PREFIX` 等变量并确保工作区干净；`--locked` 是验证时额外加入的参数，不在当前 CI 命令中。两次打包应使用相同的 `SOURCE_DATE_EPOCH`、`GITHUB_SHA` 与 `.pin.json`：

```bash
SDK_VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
export SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"

# 第一遍
cargo clean
cargo build --workspace --release --locked
rm -rf dist-a
bash scripts/package-050.sh native "$SDK_VERSION" dist-a
(cd dist-a && sha256sum * > ../hashes-a.txt)
bash scripts/verify-package.sh dist-a

# 第二遍：重新编译并打包到另一个目录
cargo clean
cargo build --workspace --release --locked
rm -rf dist-b
bash scripts/package-050.sh native "$SDK_VERSION" dist-b
(cd dist-b && sha256sum * > ../hashes-b.txt)
bash scripts/verify-package.sh dist-b

diff -u hashes-a.txt hashes-b.txt
```

macOS 若没有 `sha256sum`，把两处 `sha256sum *` 换成 `shasum -a 256 *`；Windows 可在 MSYS2 中同样使用 `sha256sum`。若要比较 `java` 或 `dotnet` 包，把 `native` 换成对应参数并设置 `JAVA_JNI_LIB`、`JAVA_JAR`、`DOTNET_DLL` 等所需环境变量，然后重复同样的流程。除归档哈希外，还应比较 `target/release` 中未打包的共享库：Linux 为 `libnodestone.so`，macOS 为 `libnodestone.dylib`，Windows 为 `nodestone.dll`。如果原始共享库相同而归档不同，差异来自剥离、路径改写、依赖收集或归档元数据；如果原始共享库也不同，应优先检查 Rust 工具链、libtorrent 前缀、编译器与系统依赖。若只是 `native.json`、SBOM 或 NOTICES 不同，检查两次打包的 `SOURCE_DATE_EPOCH`、`GITHUB_SHA`、`GITHUB_REF_NAME`、`.pin.json` 与随包文件集合是否一致。

`verify-package.sh` 解包后会检查每个包携带的元数据是否自洽：`sha256sums.txt` 中每个文件存在且哈希一致，`native.json` 可解析且其中 payload 哈希与实际文件一致，SBOM 为合法 JSON 且包含基本结构，NOTICES 非空且引用的 `licenses/` 文件存在，`README.md` 列出实际文件。元数据与校验逻辑的单元测试不联网，也不依赖 Cargo 构建，可直接运行：

```bash
python3 scripts/test_packaging.py
```

核对 libtorrent 输入时，可重新运行拉取脚本并用 JSON 工具查看生成的 `.pin.json`（脚本会清空并重建目标目录，目标应由调用方自行指定）：

```bash
bash scripts/fetch-libtorrent.sh /tmp/nodestone-lt-pin-check
python3 -m json.tool /tmp/nodestone-lt-pin-check/.pin.json
```

确认 `libtorrent_commit` 与 `try_signal_commit` 等于锁文件中的值，`fork_pending_patches` 中每个补丁的 `name`、`sha256`、`bytes` 与 `cmake/fork-pending/` 当前文件一致；没有 `*.patch` 时应为 `[]`。`libtorrent_branch_tip` 与 `libtorrent_branch_ahead_by` 只说明抓取时分支远端的状态，不应作为固定输入写回锁文件。归档旁的 `.sha256` 只能证明下载后的压缩包完整，不能证明其字节可复现；包内 `sha256sums.txt` 只能证明包内文件未被替换，同样不能代替双构建比较。

## 维护者变更流程

1. **修改 Cargo 依赖或工作区清单。** 在同一提交中更新 `Cargo.toml` 与 `Cargo.lock`，检查新增或变更的包版本与校验和；验证构建时使用 `--locked`，并在需要确认归档一致性时执行两次构建比较。新增依赖会自动进入 SBOM、NOTICES 与 `licenses/`；若其许可证文本无法从本机 Cargo registry 或系统路径读取，需在 `gen-third-party-notices.py` 的内置文本表中补充标准许可证文本。
2. **更新 libtorrent 锁。** 修改 `cmake/libtorrent-ns.lock` 中的提交、子模块提交及相关字段，运行 `scripts/fetch-libtorrent.sh` 确认提交核对和版本头文件读取成功；检查 `.pin.json` 后再提交。不要直接编辑 libtorrent 源码目录来代替修改锁文件或补丁。发布工作流通过 `NODESTONE_LIBTORRENT_PIN` 把该文件传给打包脚本，本地打包时也要确保脚本能定位它。
3. **增删或修改补丁。** 只把临时补丁放入 `cmake/fork-pending/`，遵循 [fork-pending/README.md](../cmake/fork-pending/README.md) 的命名与应用顺序；每次变更后重新运行拉取脚本，确认补丁可重新应用，并由脚本生成新的 `sha256` 与 `bytes` 摘要。补丁合入锁定提交后，应删除对应补丁文件并确认 `.pin.json` 中的数组变化。
4. **修改构建、打包、元数据或工作流。** 如果改动会影响编译器参数、依赖收集、剥离、SBOM/NOTICES 生成或归档方式，至少在对应平台执行一次双构建比较，并在变更说明中记录工具链版本、系统依赖版本、比较命令与结果。运行 `python3 scripts/test_packaging.py` 与 `bash scripts/verify-package.sh <dist>`；涉及发布工作流时，按 [release-playbook.md](release-playbook.md) 先做手动试运行。
5. **保持产物可追溯。** 不在打包后手工替换归档；需要修正时修改源码、脚本或工作流并重新运行。若新增构建元数据或固定工具链机制，应同步更新本页与本页所述的生成脚本，而不是依赖未写入仓库的约定。
