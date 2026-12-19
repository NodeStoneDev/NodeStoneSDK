/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;

/**
 * A smallest-possible end-to-end check that the JNI glue is wired correctly.
 *
 * <p>It deliberately touches nothing that needs the network: creating a client
 * only opens the local cache directory, and the three version accessors come
 * straight out of the native library. If this class runs, the library loaded,
 * the symbol names matched, and {@code new}/`{@code destroy}` both work.
 *
 * <p>Run it with the native library on the search path:
 *
 * <pre>
 * javac -d out src/main/java/io/nodestone/sdk/*.java src/test/java/io/nodestone/sdk/SmokeTest.java
 * java -Djava.library.path=&lt;build dir&gt; -cp out io.nodestone.sdk.SmokeTest
 * </pre>
 *
 * <p>Exit status is 0 on success and 1 on failure, so it is usable from a CI
 * script without a test framework.
 */
public final class SmokeTest {

    private SmokeTest() {
        // Static entry point only.
    }

    public static void main(String[] args) throws IOException {
        // A throwaway directory keeps the check from writing into the checkout.
        Path tempDir = Files.createTempDirectory("nodestone-smoke");
        Path cacheDir = tempDir.resolve("cache");
        Path downloadDir = tempDir.resolve("downloads");
        Files.createDirectories(cacheDir);
        Files.createDirectories(downloadDir);

        // System.exit() does not unwind the stack, so the exit code is decided
        // here and applied after the cleanup in `finally`.
        boolean ok = false;
        try {
            System.out.println("nodestone smoke test");
            System.out.println("  sdkVersion()        = " + Nodestone.sdkVersion());
            System.out.println("  libtorrentVersion() = " + Nodestone.libtorrentVersion());
            require(!Nodestone.ncpVersion().isEmpty(), "ncpVersion is empty");
            require(!Nodestone.defaultCompassUrl().isEmpty(), "defaultCompassUrl is empty");
            require(!Nodestone.defaultMetadataBaseUrl().isEmpty(),
                    "defaultMetadataBaseUrl is empty");
            require(!Nodestone.nsfidForUrl("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
                    .isEmpty(), "nsfidForUrl returned empty");
            try {
                Nodestone.nsfidForUrl("not-a-url");
                throw new AssertionError("invalid URL should throw");
            } catch (NodestoneException expected) {
                // expected
            }

            Provider provider = Provider.minecraft();
            System.out.println("  provider namespace  = " + provider.namespaceId());
            System.out.println("  provider urls       = " + provider.urls());

            // The client is created with non-default options so that the
            // JNI bridge has to serialise every supported option rather than
            // accepting only the empty-config path. A second client is
            // deliberately avoided — tearing down one libtorrent session per
            // process is enough.
            Options options = Options.builder()
                    .maxWebSeedConnections(7)
                    .sourceFilter(SourceFilter.ORIGIN_ONLY)
                    .build();

            // Creating and closing a client exercises create/destroy and proves
            // the handle lifecycle is not use-after-free. close() is called
            // twice on purpose: it must be idempotent.
            NodestoneClient client = NodestoneClient.create(provider, cacheDir, downloadDir, options);
            try {
                System.out.println("  client created, localRevision = " + client.localRevision());
                System.out.println("  cacheSize = " + client.cacheSize() + " bytes");
                System.out.println("  uploadedToday = " + client.uploadedToday() + " bytes");

                // Lifecycle-independent operations round-trip through the JSON C
                // ABI and prove the native calls and response parsing both work.
                System.out.println("  uploadPolicy = " + client.uploadPolicy());
                client.setUploadPolicy(UploadPolicy.of(true, false, true));
                System.out.println("  uploadPolicy (after set) = " + client.uploadPolicy());
                client.setNetworkCost("unmetered");
                System.out.println("  networkCost = " + client.networkCost());
                client.setUploadLimits(UploadLimits.of(1024, 4096));
                System.out.println("  uploadLimits = " + client.uploadLimits());
                System.out.println("  remainingDailyUpload = " + client.remainingDailyUpload());
                System.out.println("  optionsJson = " + client.optionsJson());
                client.setOptions(Options.builder()
                        .maxWebSeedConnections(3)
                        .maxParallelTorrents(2)
                        .build());
                String updated = client.optionsJson();
                require(updated.contains("3"), "setOptions did not update max_web_seed_connections");
                require(client.uploadLimits().equals(UploadLimits.of(1024, 4096)),
                        "setOptions unexpectedly changed uploadLimits");
                client.prune();
                require(!client.diagnostics().isEmpty(), "diagnostics returned empty");
                System.out.println("  operations round-trip = ok");
            } finally {
                client.shutdown();
                client.close();
                System.out.println("  client closed (first call)");
                client.close();
                System.out.println("  client closed (second call, idempotent)");
            }

            System.out.println("OK");
            ok = true;
        } catch (Throwable t) {
            System.err.println("SMOKE TEST FAILED: " + t);
            t.printStackTrace();
        } finally {
            // Best-effort cleanup; a failure here must not mask the result.
            deleteRecursively(tempDir);
        }
        if (!ok) {
            System.exit(1);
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
