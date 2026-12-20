# 做种测试夹具

## 1. 产物与安装

本目录是 Java 与 .NET 做种冒烟测试的离线夹具：一个两文件的 BitTorrent v2 种子，加磁盘上已经就位的载荷；libtorrent 只靠重新哈希 `payload/` 就能到 `seeding`，全程不联网。

* `fixture.torrent`：BT v2，name 为 `nodestone-seed-fixture`，2 个文件共 65 字节；`torrenthash.txt` 是它的 v2 info-hash `a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0`，分片 16 KiB。
* `payload/libraries.minecraft.net/fixture/alpha.txt`（33 字节）与 `payload/piston-meta.mojang.com/fixture/beta.txt`（32 字节）就是那两个文件。

## 2. 最小可运行示例

```bash
# Java 绑定（bindings/java 的独立 CMake 构建目录）
ctest --test-dir build-java -R nodestone.java.seeding --output-on-failure

# .NET 绑定
dotnet build bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj -p:NodestoneSdkVersion=0.5.0-pre.3
dotnet run --project bindings/dotnet/Nodestone.Sdk.SeedingSmoke/Nodestone.Sdk.SeedingSmoke.csproj --no-build -- bindings/test-fixtures/seeding
```

测试把 `payload/` 的绝对路径交给 `seedTorrent`，轮询 `serviceSeed` 到 `state()` 为 `seeding` 即通过；夹具缺失时打印 `SKIP` 并以 0 退出。

## 3. API 表

| 成员 | 用途 |
| --- | --- |
| `fixture.torrent` | 夹具种子：两个文件、v2 info-hash 见 `torrenthash.txt`。 |
| `payload/libraries.minecraft.net/fixture/alpha.txt` | 第一个文件的 33 字节载荷。 |
| `payload/piston-meta.mojang.com/fixture/beta.txt` | 第二个文件的 32 字节载荷。 |
| `torrenthash.txt` | 夹具种子的 v2 info-hash（十六进制，单行）。 |

## 4. 错误码映射

两文件都对上才到 `seeding`；对不上不抛异常，只停在 `downloading`。

| `ErrorCode` | 值 | 在本夹具里的触发条件 |
| --- | --- | --- |
| `TORRENT_INVALID` | 31 | `fixture.torrent` 被改动或截断 |
| `STORAGE_FAILURE` | 40 | `payload/` 缺文件或读不出来 |
| `NOT_FOUND` | 20 | 用错 hash 调 `seedStatus` |

## 5. 线程与生命周期

* 冒烟测试先 `seedTorrent` 再循环 `serviceSeed`，不调 `serviceSeed` 种子不会从 `checking` 前进一步；路径由测试自行规范化（Java `toRealPath()`、.NET `GetFullPath()`），CTest 注册时也用 `file(REAL_PATH ...)` 预先解析。

## 6. 做种

`contentPath` 传 `payload/` 的绝对路径——它是载荷根，不是保存目录；`savePath` 用测试自己的临时目录。传成非规范路径时种子照样加入，但 `state()` 永远 `downloading`、`progress()` 为 `0`。详见 [做种文档](../../../docs/seeding.md)。

## 7. 夹具约束与注意点

* **按域名铺开是故意的。** Nodestone 种子按 `<host>/<子路径>` 索引相对路径；夹具照抄这个形状，才走到真实清单的同一条代码路径。
* **固定哈希。** `fixture.torrent` 与 `payload/` 的字节共同决定 info-hash；改动任一侧都要同步重新生成 `torrenthash.txt`，并更新测试与文档中引用的值。
* **直接签入、不重新生成。** 夹具作为固定二进制放在仓库里，构建流程不生成也不改写它；测试只读使用。

## 8. 平台与架构

* 分片 16 KiB、载荷合计 65 字节；Windows 与 Linux 共用同一份夹具，路径一律用正斜杠。
* 夹具只读：测试不写回 `payload/`，临时目录由测试自建。

---

适用 SDK 0.5.0-pre.3 · 最后核对 2026-12-21
