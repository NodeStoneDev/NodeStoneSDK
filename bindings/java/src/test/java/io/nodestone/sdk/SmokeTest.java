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
            System.out.println("  ncpVersion()        = " + Nodestone.ncpVersion());
            System.out.println("  libtorrentVersion() = " + Nodestone.libtorrentVersion());

            Provider provider = Provider.minecraft();
            System.out.println("  provider namespace  = " + provider.namespaceId());
            System.out.println("  provider urls       = " + provider.urls());

            // The client is created with non-default options so that the
            // diagnostics it prints prove the JNI bridge marshalled them: each
            // field is handed to the C struct by name, and one the bridge
            // forgets would be dropped silently, leaving every other assertion
            // in this file green. A second client is deliberately avoided —
            // tearing down one libtorrent session per process is enough.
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

                String diagnostics = client.diagnostics();
                requireContains(diagnostics, "7 connection(s) per torrent", "maxWebSeedConnections");
                requireContains(diagnostics, "origin only", "sourceFilter");
                System.out.println("  options round-trip    = ok");
            } finally {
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

    private static void requireContains(String haystack, String needle, String what) {
        if (!haystack.contains(needle)) {
            throw new AssertionError(what + ": diagnostics() lacks \"" + needle + "\"\n" + haystack);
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
