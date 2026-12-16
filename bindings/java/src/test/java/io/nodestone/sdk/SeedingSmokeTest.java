/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;

/**
 * End-to-end check of the seeding API, against a checked-in fixture.
 *
 * <p>{@link SmokeTest} deliberately avoids everything but client creation. This
 * one is the counterpart for the one part of the surface that can be exercised
 * without a network: seeding a torrent whose payload is already on disk. The
 * payload is re-hashed from disk, so reaching {@code "seeding"} is itself the
 * proof — libtorrent will not claim that state unless the bytes match the
 * torrent's own Merkle roots.
 *
 * <p>Run it with the fixture directory as the single argument (default:
 * {@code bindings/test-fixtures/seeding} relative to the working directory):
 *
 * <pre>
 * java -Djava.library.path=&lt;build dir&gt; -cp out \
 *      io.nodestone.sdk.SeedingSmokeTest bindings/test-fixtures/seeding
 * </pre>
 *
 * <p>Exit status is 0 on success, 1 on failure and 0 with a printed skip when
 * the fixture is absent, so a checkout without it does not fail CI.
 */
public final class SeedingSmokeTest {

    /** How long to keep servicing before giving up on reaching "seeding". */
    private static final long VERIFY_TIMEOUT_MILLIS = 60_000;

    private SeedingSmokeTest() {
        // Static entry point only.
    }

    public static void main(String[] args) throws IOException {
        Path fixtureDir = Paths.get(args.length > 0 ? args[0] : "bindings/test-fixtures/seeding");
        // Canonicalise instead of toAbsolutePath(): the fixture path is assembled
        // by the build with a ".." in it, and libtorrent's own path handling
        // rejects the result on disk — the torrent then loads but never
        // re-checks the payload, and the test hangs in "downloading" until it
        // times out. Everything downstream gets a clean, symlink-free path.
        fixtureDir = fixtureDir.toRealPath();
        Path torrentFile = fixtureDir.resolve("fixture.torrent");
        Path payload = fixtureDir.resolve("payload");
        Path expectedHashFile = fixtureDir.resolve("torrenthash.txt");

        if (!Files.isRegularFile(torrentFile) || !Files.isDirectory(payload)) {
            System.out.println("SKIP: no seeding fixture under " + fixtureDir.toAbsolutePath());
            return;
        }

        Path tempDir = Files.createTempDirectory("nodestone-seeding");
        Path cacheDir = tempDir.resolve("cache");
        Path downloadDir = tempDir.resolve("downloads");
        Files.createDirectories(cacheDir);
        Files.createDirectories(downloadDir);

        boolean ok = false;
        try {
            System.out.println("nodestone seeding smoke test");
            System.out.println("  fixture   = " + fixtureDir.toAbsolutePath());

            Options options = Options.builder()
                    // Seeding needs a listening socket, not the internet.
                    .enableDht(Options.TriState.DISABLED)
                    .enableLsd(Options.TriState.DISABLED)
                    .manifestTtlSeconds(0)
                    .build();

            NodestoneClient client = NodestoneClient.create(
                    Provider.minecraft(), cacheDir, downloadDir, options);
            try {
                run(client, torrentFile, payload, expectedHashFile);
            } finally {
                client.close();
            }
            System.out.println("OK");
            ok = true;
        } catch (Throwable t) {
            System.err.println("SEEDING SMOKE TEST FAILED: " + t);
            t.printStackTrace();
        } finally {
            deleteRecursively(tempDir);
        }
        if (!ok) {
            System.exit(1);
        }
    }

    private static void run(NodestoneClient client, Path torrentFile, Path payload,
                            Path expectedHashFile) throws IOException {
        // An unreadable .torrent must fail loudly rather than seeding nothing.
        // The SDK reads it through read_file(), which reports a missing path as
        // StorageFailure rather than NotFound.
        try {
            client.seedTorrent(torrentFile.resolveSibling("does-not-exist.torrent").toString());
            throw new AssertionError("seeding a missing .torrent should have thrown");
        } catch (NodestoneException expected) {
            require(expected.errorCode() == ErrorCode.STORAGE_FAILURE
                            || expected.errorCode() == ErrorCode.INVALID_ARGUMENT,
                    "missing .torrent should report STORAGE_FAILURE or INVALID_ARGUMENT, got "
                            + expected.errorCode());
            System.out.println("  missing .torrent   -> " + expected.errorCode());
        }

        // The `contentPath` form: the payload is re-seeded from a directory laid
        // out independently of the torrent's own info["name"].
        String hash = client.seedTorrent(torrentFile.toString(), null, payload.toString());

        if (Files.isRegularFile(expectedHashFile)) {
            String expected = new String(Files.readAllBytes(expectedHashFile), "UTF-8").trim();
            if (!expected.isEmpty()) {
                require(expected.equals(hash),
                        "seedTorrent returned " + hash + ", fixture says " + expected);
            }
        }
        System.out.println("  torrenthash        = " + hash);

        SeedStatus status = null;
        long deadline = System.currentTimeMillis() + VERIFY_TIMEOUT_MILLIS;
        while (System.currentTimeMillis() < deadline) {
            status = client.serviceSeed(hash, 100);
            if (SeedStatus.STATE_SEEDING.equals(status.state())) {
                break;
            }
        }
        require(status != null, "serviceSeed never returned a status");
        System.out.println("  state              = " + status.state()
                + " (" + status.fraction() + " done)");

        require(SeedStatus.STATE_SEEDING.equals(status.state()),
                "the payload never verified; the last state was " + status.state());
        require(hash.equals(status.torrenthash()),
                "status reported " + status.torrenthash() + " for " + hash);
        require(status.progress() >= 1.0f, "verified torrent reported progress " + status.progress());
        require(status.totalSize() > 0, "verified torrent reported no size");
        require(status.totalDone() == status.totalSize(),
                "verified torrent has " + status.totalDone() + " of " + status.totalSize());
        System.out.println("  total              = " + status.totalDone() + "/" + status.totalSize()
                + " bytes, " + status.numPeers() + " peers");

        // The daemon's control surface: none of these may throw for a torrent
        // that is genuinely loaded.
        client.pauseSeed(hash);
        System.out.println("  paused");
        client.resumeSeed(hash);
        System.out.println("  resumed");
        client.stopSeed(hash);
        System.out.println("  stopped");

        try {
            client.seedStatus(hash);
            throw new AssertionError("seedStatus after stopSeed should have thrown");
        } catch (NodestoneException expected) {
            require(expected.errorCode() == ErrorCode.TORRENT_UNAVAILABLE,
                    "seedStatus after stopSeed should report TORRENT_UNAVAILABLE, got "
                            + expected.errorCode());
            System.out.println("  seedStatus(released) -> " + expected.errorCode());
        }
    }

    private static void require(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    private static void deleteRecursively(Path root) {
        try (var walk = Files.walk(root)) {
            walk.sorted(java.util.Comparator.reverseOrder()).forEach(p -> {
                try {
                    Files.deleteIfExists(p);
                } catch (IOException ignored) {
                    // Temporary directory: leaving a file behind is harmless.
                }
            });
        } catch (IOException ignored) {
            // Nothing to clean up, or the directory is already gone.
        }
    }
}
