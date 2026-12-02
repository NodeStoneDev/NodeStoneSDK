# Seeding test fixture

Copyright (c) Nodestone contributors
SPDX-License-Identifier: Apache-2.0

A two-file BitTorrent v2 torrent plus its payload, already on disk. The Java and
.NET seeding smoke tests join this torrent and drive it to `seeding` **without
any network**: libtorrent reaches that state purely by re-hashing the files it
finds under `payload/`, so the test proves the seeding path end to end while
staying offline and deterministic.

```
seeding/
├── fixture.torrent     BT v2, name = "nodestone-seed-fixture", 2 files, 65 bytes
├── torrenthash.txt     the torrent's v2 info-hash, one line, no trailing space
└── payload/            the same bytes, laid out like the torrent's file tree
    ├── libraries.minecraft.net/fixture/alpha.txt
    └── piston-meta.mojang.com/fixture/beta.txt
```

The two host-shaped subdirectories are deliberate: Nodestone torrents index
`<host>/<sub/path>` relative paths, so a fixture that mirrors that shape
exercises the same code path a real manifest produces.

## Regenerating

`tests/fixture_gen.cpp` regenerates all three artefacts deterministically. It is
not part of the CMake build — it is a one-off tool, kept in the tree so the
fixture is reproducible rather than an opaque binary.

```sh
# with the patched libtorrent (docs/building.md section 1)
LT=<libtorrent-prefix>
g++ -std=c++17 -O1 -o fixture_gen tests/fixture_gen.cpp \
    -DTORRENT_USE_OPENSSL=1 -DTORRENT_USE_LIBCRYPTO=1 -DTORRENT_ABI_VERSION=2 \
    -I"$LT/include" -L"$LT/lib" -ltorrent-rasterbar -lws2_32 -lwsock32
./fixture_gen bindings/test-fixtures/seeding
```

`-lws2_32 -lwsock32` are required on Windows (libtorrent pulls in Winsock) and
harmless elsewhere. The generator writes `torrenthash.txt` itself, so if you
regenerate, update the hashes quoted in the two READMEs and in
`bindings/java/src/test/.../SeedingSmokeTest.java` if they differ.

## Why the generator does its own hashing

It computes the Merkle piece layers in process instead of calling
`create_torrent::set_piece_hashes()`. The patched libtorrent this SDK builds
against has a disk-io thread pool that corrupts the heap when used from a short-
lived standalone program, so `set_piece_hashes()` is never called anywhere in
this project — see the equivalent logic in `tests/e2e/e2e_test.cpp`. The
generator mirrors it for the same reason.

## A path caveat that costs an hour

Always pass the fixture directory as a **canonical** path — for example
`bindings/test-fixtures/seeding`, never something like
`bindings/java/../test-fixtures/seeding`.

libtorrent does not resolve a `..` segment inside a path on Windows. The failure
is silent in the worst possible way: the torrent loads, the hash is correct, and
the status reports `downloading` with `progress == 0` forever, because the
re-check never looks at the bytes that are plainly sitting in `payload/`. Both
smoke tests therefore canonicalise their argument (`toRealPath()` /
`GetFullPath()`), and the CMake test registration passes an already-resolved
path via `file(REAL_PATH ...)`.
