/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.io.IOException;
import java.io.UncheckedIOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Base64;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.stream.Stream;

/**
 * Shared helpers for the offline binding tests.
 *
 * <p>Everything here is deterministic and network-free: clients point only at
 * loopback addresses that either refuse connections or stall locally, so no
 * assertion depends on an external service or on timing beyond a generous
 * timeout.
 */
final class BindingTestSupport {

    /** A syntactically valid HTTP(S) URL that is never fetched. */
    static final String URL_A = "https://example.invalid/x";

    /** A base64 minisign public key; offline tests never verify a signature. */
    static final String MINISIGN_KEY =
            "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";

    /** Loopback address that refuses connections immediately on every platform. */
    static final String LOCAL_COMPASS = "http://127.0.0.1:1/compass.json";

    /** Metadata base URL on the same refused loopback port. */
    static final String LOCAL_METADATA = "http://127.0.0.1:1/metadata/";

    private BindingTestSupport() {
    }

    /**
     * Computes the NSFID wire key for an origin URL independently of the SDK:
     * {@code "url:" + base64(utf8(url))}. Using an independent oracle keeps a
     * UTF-8 corruption bug in the JNI bridge from hiding behind a matching
     * corrupted call into {@link Nodestone#nsfidForUrl(String)}.
     */
    static String expectedNsfid(String url) {
        return "url:" + Base64.getEncoder().encodeToString(url.getBytes(StandardCharsets.UTF_8));
    }

    static void require(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    static void requireEquals(Object expected, Object actual, String message) {
        if (expected == null ? actual != null : !expected.equals(actual)) {
            throw new AssertionError(message + ": expected <" + expected + "> but was <" + actual + ">");
        }
    }

    static NodestoneException expectNodestoneException(
            ErrorCode expected, ThrowingRunnable action, String label) {
        try {
            action.run();
        } catch (NodestoneException error) {
            if (error.errorCode() != expected || error.rawCode() != expected.code()) {
                throw new AssertionError(
                        label + ": expected " + expected + "/" + expected.code()
                                + " but got " + error.errorCode() + "/" + error.rawCode()
                                + " (" + error.getMessage() + ")",
                        error);
            }
            require(error.getMessage() != null && !error.getMessage().isEmpty(),
                    label + ": error message is empty");
            return error;
        } catch (Throwable other) {
            throw new AssertionError(
                    label + ": expected NodestoneException(" + expected + ") but got " + other, other);
        }
        throw new AssertionError(
                label + ": expected NodestoneException(" + expected + ") but the call succeeded");
    }

    static Path freshDir(String prefix) throws IOException {
        return Files.createTempDirectory("nodestone-" + prefix + "-");
    }

    static void deleteTree(Path path) {
        if (path == null || !Files.exists(path)) {
            return;
        }
        try (Stream<Path> walk = Files.walk(path)) {
            List<Path> paths = new ArrayList<>();
            walk.forEach(paths::add);
            for (int i = paths.size() - 1; i >= 0; i--) {
                try {
                    Files.deleteIfExists(paths.get(i));
                } catch (IOException ignored) {
                    // Best effort cleanup of a temp directory.
                }
            }
        } catch (IOException | UncheckedIOException ignored) {
            // Best effort cleanup of a temp directory.
        }
    }

    /** Options that keep every network path local and short. */
    static Options offlineOptions(int timeoutSeconds) {
        return Options.builder()
                .metadataBaseUrl(LOCAL_METADATA)
                .connectTimeoutSeconds(timeoutSeconds)
                .requestTimeoutSeconds(timeoutSeconds)
                .enableDht(Options.TriState.DISABLED)
                .enableLsd(Options.TriState.DISABLED)
                .build();
    }

    static Provider offlineProvider(String... urls) {
        List<String> urlList = new ArrayList<>();
        if (urls.length == 0) {
            urlList.add(LOCAL_COMPASS);
        } else {
            urlList.addAll(List.of(urls));
        }
        return new Provider("offline", urlList, List.of(MINISIGN_KEY));
    }

    static NodestoneClient offlineClient(Path root, String... providerUrls) throws IOException {
        Path cache = Files.createDirectories(root.resolve("cache"));
        Path download = Files.createDirectories(root.resolve("download"));
        return NodestoneClient.create(offlineProvider(providerUrls), cache, download, offlineOptions(1));
    }

    /** Offline client with fail_fast enabled (the C conformance matrix default). */
    static NodestoneClient offlineFailFastClient(Path root, String... providerUrls) throws IOException {
        Path cache = Files.createDirectories(root.resolve("cache"));
        Path download = Files.createDirectories(root.resolve("download"));
        Options options = Options.builder()
                .metadataBaseUrl(LOCAL_METADATA)
                .connectTimeoutSeconds(1)
                .requestTimeoutSeconds(1)
                .enableDht(Options.TriState.DISABLED)
                .enableLsd(Options.TriState.DISABLED)
                .failFast(Options.TriState.ENABLED)
                .build();
        return NodestoneClient.create(offlineProvider(providerUrls), cache, download, options);
    }

    /**
     * Options for batch/loop-heavy stress tests: like {@link #offlineOptions}
     * but with manifest refresh disabled (-1). With the default TTL every
     * unresolved URL in getFiles() would retry the offline manifest fetch and
     * wait out connectTimeoutSeconds, turning large batches into minutes of
     * retries; disabling refresh keeps the lookup a fast NotFound(20).
     */
    static Options offlineFastOptions(int timeoutSeconds) {
        return Options.builder()
                .metadataBaseUrl(LOCAL_METADATA)
                .connectTimeoutSeconds(timeoutSeconds)
                .requestTimeoutSeconds(timeoutSeconds)
                .enableDht(Options.TriState.DISABLED)
                .enableLsd(Options.TriState.DISABLED)
                .manifestTtlSeconds(-1)
                .build();
    }

    static NodestoneClient offlineFastClient(Path root, String... providerUrls) throws IOException {
        Path cache = Files.createDirectories(root.resolve("cache"));
        Path download = Files.createDirectories(root.resolve("download"));
        return NodestoneClient.create(offlineProvider(providerUrls), cache, download, offlineFastOptions(1));
    }

    /**
     * A loopback TCP listener that accepts connections and never replies.
     *
     * <p>Used to make an in-flight HTTP operation block deterministically until
     * the client cancels it (via {@code close()} or {@code shutdown()}); the
     * test asserts on cancellation latency, not on a sleep-derived race.
     */
    static final class StallingServer implements AutoCloseable {
        private final ServerSocket server;
        private final List<Socket> sockets = new ArrayList<>();
        private final AtomicInteger accepted = new AtomicInteger();
        private final Thread acceptor;

        StallingServer() throws IOException {
            server = new ServerSocket(0, 16, InetAddress.getLoopbackAddress());
            acceptor = new Thread(() -> {
                while (!server.isClosed()) {
                    try {
                        Socket socket = server.accept();
                        accepted.incrementAndGet();
                        synchronized (sockets) {
                            sockets.add(socket);
                        }
                    } catch (IOException error) {
                        return;
                    }
                }
            }, "nodestone-stall-accept");
            acceptor.setDaemon(true);
            acceptor.start();
        }

        String baseUrl() {
            return "http://127.0.0.1:" + server.getLocalPort();
        }

        /** Waits until at least {@code count} connections were accepted locally. */
        boolean awaitAccepted(int count, long timeoutMillis) throws InterruptedException {
            long deadline = System.nanoTime() + timeoutMillis * 1_000_000L;
            while (accepted.get() < count) {
                if (System.nanoTime() >= deadline) {
                    return false;
                }
                Thread.sleep(2L);
            }
            return true;
        }

        @Override
        public void close() {
            try {
                server.close();
            } catch (IOException ignored) {
                // Closing an already-closed listener is fine.
            }
            synchronized (sockets) {
                for (Socket socket : sockets) {
                    try {
                        socket.close();
                    } catch (IOException ignored) {
                        // Best effort cleanup.
                    }
                }
                sockets.clear();
            }
        }
    }

    interface ThrowingRunnable {
        void run() throws Exception;
    }
}
