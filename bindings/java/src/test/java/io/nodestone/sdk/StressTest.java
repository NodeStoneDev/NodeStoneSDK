/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import static io.nodestone.sdk.BindingTestSupport.LOCAL_METADATA;
import static io.nodestone.sdk.BindingTestSupport.MINISIGN_KEY;
import static io.nodestone.sdk.BindingTestSupport.URL_A;
import static io.nodestone.sdk.BindingTestSupport.expectNodestoneException;
import static io.nodestone.sdk.BindingTestSupport.expectedNsfid;
import static io.nodestone.sdk.BindingTestSupport.require;
import static io.nodestone.sdk.BindingTestSupport.requireEquals;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Offline stress, concurrency, large-JSON and callback-isolation checks for the
 * Java binding.
 *
 * <p>All clients point at refused loopback addresses or at a local stalling
 * server, so nothing touches the network. Timing assertions are only coarse
 * upper bounds (seconds against operations that would otherwise block for ten
 * seconds), never lower bounds on how fast something must happen.
 */
public final class StressTest {

    private static final String ZERO_HASH =
            "0000000000000000000000000000000000000000000000000000000000000000";

    private StressTest() {
    }

    public static void main(String[] args) {
        Path root = null;
        try {
            root = BindingTestSupport.freshDir("stress");
            final Path base = root;
            runPhase("callbacks", () -> checkProgressAndLogCallbacks(base.resolve("callbacks")));
            runPhase("isolation", () -> checkCallbackExceptionIsolation(base.resolve("isolation")));
            runPhase("large", () -> checkLargeJsonAndFreePath(base.resolve("large")));
            runPhase("shared", () -> checkSharedClientConcurrency(base.resolve("shared")));
            runPhase("multi", () -> checkMultiClientParallel(base.resolve("multi")));
            runPhase("cancel", () -> checkCrossThreadCancel(base.resolve("cancel")));
            runPhase("races", () -> checkShutdownAndCloseRaces(base.resolve("races")));
            System.out.println("StressTest passed");
        } catch (Throwable error) {
            error.printStackTrace();
            System.exit(1);
        } finally {
            BindingTestSupport.deleteTree(root);
        }
    }

    // ------------------------------------------------------------------
    // Progress / log callback ordering
    // ------------------------------------------------------------------

    @FunctionalInterface
    private interface Phase {
        void run() throws Exception;
    }

    private static void runPhase(String name, Phase phase) throws Exception {
        long started = System.nanoTime();
        System.out.println("StressTest phase: " + name);
        phase.run();
        System.out.println("StressTest phase " + name + " ok in "
                + ((System.nanoTime() - started) / 1_000_000L) + " ms");
    }

    private static void checkProgressAndLogCallbacks(Path root) throws Exception {
        Files.createDirectories(root);
        try (NodestoneClient client = BindingTestSupport.offlineFastClient(root)) {
            List<String> logs = Collections.synchronizedList(new ArrayList<>());
            client.setLogListener((level, message) -> {
                require(level >= 0 && level <= 2, "unexpected log level " + level);
                require(message != null && !message.isEmpty(), "empty log message");
                logs.add(level + ":" + message);
            });

            List<Progress> events = Collections.synchronizedList(new ArrayList<>());
            String[] abiSeen = new String[1];
            client.setOptions(Options.builder().maxWebSeedConnections(4).build());
            BatchResult result = client.fetchFiles(List.of(), progress -> {
                events.add(progress);
                // Reentrancy from inside a callback: pure static SDK helpers and
                // Java-side helpers must not deadlock or re-enter the client.
                abiSeen[0] = Nodestone.nsfidForUrl(URL_A) + "|" + Nodestone.abiVersion();
                return true;
            });
            requireEquals(0, result.failures().size(), "fetchFiles(empty) failures");
            require(!events.isEmpty(), "progress callback was never invoked");
            Progress terminal = events.get(events.size() - 1);
            requireEquals(0, terminal.filesDone(), "terminal filesDone");
            requireEquals(0, terminal.filesTotal(), "terminal filesTotal");
            requireEquals(0L, terminal.bytesDone(), "terminal bytesDone");
            requireEquals(0L, terminal.bytesTotal(), "terminal bytesTotal");
            requireEquals(expectedNsfid(URL_A) + "|0", abiSeen[0], "reentrant static helpers");

            require(!logs.isEmpty(), "log callback was never invoked");
            int optionsIndex = -1;
            int finishedIndex = -1;
            for (int i = 0; i < logs.size(); i++) {
                String entry = logs.get(i);
                require(entry.indexOf('\ufffd') < 0, "log message contains U+FFFD: " + entry);
                if (entry.contains("options applied") && optionsIndex < 0) {
                    optionsIndex = i;
                }
                if (entry.contains("finished") && finishedIndex < 0) {
                    finishedIndex = i;
                }
            }
            require(optionsIndex >= 0, "missing 'options applied' log; got " + logs);
            require(finishedIndex >= 0, "missing batch-finished log; got " + logs);
            require(optionsIndex < finishedIndex,
                    "log events out of call order: options@" + optionsIndex + " finished@" + finishedIndex);

            // Callbacks are synchronous: nothing fires after the native call returned.
            int eventCount = events.size();
            int logCount = logs.size();
            Thread.sleep(80L);
            requireEquals(eventCount, events.size(), "progress callback fired after return");
            requireEquals(logCount, logs.size(), "log callback fired after return");

            // optionsJson reflects state set from the reentrant callback scenario.
            require(client.optionsJson().contains("\"max_web_seed_connections\":4"),
                    "optionsJson missing max_web_seed_connections=4");
            client.setLogListener(null);
        }
    }

    // ------------------------------------------------------------------
    // Callback exception isolation
    // ------------------------------------------------------------------

    private static void checkCallbackExceptionIsolation(Path root) throws Exception {
        Files.createDirectories(root);
        try (NodestoneClient client = BindingTestSupport.offlineFastClient(root)) {
            // A throwing progress listener is rethrown on the caller after the
            // native call unwinds; the client must remain usable.
            try {
                client.fetchFiles(List.of(), progress -> {
                    throw new IllegalStateException("progress-boom");
                });
                throw new AssertionError("throwing progress listener did not surface an exception");
            } catch (IllegalStateException expected) {
                requireEquals("progress-boom", expected.getMessage(), "progress exception message");
            }
            BatchResult afterThrow = client.fetchFiles(List.of(), ProgressListener.IGNORE);
            requireEquals(0, afterThrow.rawFailureCodes().size(), "fetchFiles(empty) after throw");
            requireEquals(-1L, client.localRevision(), "client healthy after progress throw");
            requireEquals(-1L, client.localRevision(), "client revision after progress throw");

            // Non-empty batches resolve against the manifest; with manifest
            // refresh disabled and no cached manifest they report NotFound (20)
            // per file and must stay usable afterwards.
            BatchResult afterBatchThrow = client.getFiles(List.of(URL_A));
            requireEquals(20, (int) afterBatchThrow.rawFailureCodes().get(expectedNsfid(URL_A)),
                    "getFiles(URL_A) after progress throw");
            requireEquals(-1L, client.providerRevision("does-not-exist"),
                    "providerRevision after batch throw");

            // Returning false aborts the batch: the typed binding reports
            // Cancelled (33) and the client stays usable.
            expectNodestoneException(ErrorCode.CANCELLED,
                    () -> client.fetchFiles(List.of(), progress -> false),
                    "fetchFiles aborted by progress listener");
            requireEquals(0, client.fetchFiles(List.of(), ProgressListener.IGNORE)
                    .rawFailureCodes().size(), "fetchFiles(empty) after abort");
            requireEquals(-1L, client.localRevision(), "client healthy after abort");

            // A throwing log listener must never fail the SDK call, and must
            // not poison later callbacks or ops.
            client.setLogListener((level, message) -> {
                throw new IllegalStateException("log-boom");
            });
            client.setOptions(Options.builder().maxWebSeedConnections(5).build());
            require(client.optionsJson().contains("\"max_web_seed_connections\":5"),
                    "setOptions failed because log listener threw");
            BatchResult afterLogThrow = client.fetchFiles(List.of(), ProgressListener.IGNORE);
            requireEquals(0, afterLogThrow.rawFailureCodes().size(), "fetchFiles after log throw");
            requireEquals(-1L, client.localRevision(), "client healthy after log throw");

            // Reentrant pure helper calls from the log callback are safe.
            int[] reentrantAbi = {-1};
            List<String> logs = Collections.synchronizedList(new ArrayList<>());
            client.setLogListener((level, message) -> {
                reentrantAbi[0] = Nodestone.abiVersion();
                logs.add(message);
            });
            client.setOptions(Options.builder().maxWebSeedConnections(6).build());
            requireEquals(0, reentrantAbi[0], "log callback reentrant abiVersion");
            require(!logs.isEmpty(), "log callback not invoked with normal listener");
            client.setLogListener((level, message) -> {
                throw new IllegalStateException("log-boom-2");
            });
            client.setLogListener((level, message) -> logs.add(message));
            client.fetchFiles(List.of(), ProgressListener.IGNORE);
            require(logs.size() >= 2, "healthy log listener stopped receiving events");
            client.setLogListener(null);
            requireEquals(-1L, client.localRevision(), "client healthy at end of isolation test");
        }
    }

    // ------------------------------------------------------------------
    // Large JSON and string-free stress
    // ------------------------------------------------------------------

    private static void checkLargeJsonAndFreePath(Path root) throws Exception {
        Files.createDirectories(root);
        // Disable manifest refresh for this batch-heavy phase: with the default
        // TTL every unresolved URL in getFiles() re-attempts an offline manifest
        // fetch and waits out connectTimeoutSeconds, turning thousands of
        // lookup misses into hours of retries.
        Options fastOptions = Options.builder()
                .metadataBaseUrl(LOCAL_METADATA)
                .connectTimeoutSeconds(1)
                .requestTimeoutSeconds(1)
                .enableDht(Options.TriState.DISABLED)
                .enableLsd(Options.TriState.DISABLED)
                .manifestTtlSeconds(-1)
                .build();
        Path cache = Files.createDirectories(root.resolve("cache"));
        Path download = Files.createDirectories(root.resolve("download"));
        try (NodestoneClient client = NodestoneClient.create(
                BindingTestSupport.offlineProvider(), cache, download, fastOptions)) {
            // >64 KiB response path: 1200 Unicode URLs, every failure key decoded.
            int unicodeCount = 1200;
            List<String> unicodeUrls = new ArrayList<>(unicodeCount);
            for (int i = 0; i < unicodeCount; i++) {
                unicodeUrls.add("https://example.invalid/\u6587\u4ef6-" + i
                        + "-\u03b1\u03b2-\ud83d\ude00.bin");
            }
            BatchResult unicode = client.getFiles(unicodeUrls);
            requireEquals(unicodeCount, unicode.failures().size(), "unicode failures size");
            requireEquals(unicodeCount, unicode.rawFailureCodes().size(), "unicode raw size");
            long expectedKeyChars = 0;
            for (Map.Entry<String, ErrorCode> entry : unicode.failures().entrySet()) {
                requireEquals(ErrorCode.NOT_FOUND, entry.getValue(), "unicode failure code");
                require(entry.getKey().startsWith("url:"), "unicode failure key prefix");
                require(entry.getKey().indexOf('\ufffd') < 0,
                        "unicode failure key contains U+FFFD: " + entry.getKey());
                String decoded = new String(java.util.Base64.getDecoder().decode(
                        entry.getKey().substring(4)), java.nio.charset.StandardCharsets.US_ASCII);
                require(decoded.contains("%E6%96%87%E4%BB%B6"),
                        "unicode failure key lost UTF-8 path bytes: " + decoded);
                expectedKeyChars += entry.getKey().length();
            }
            require(expectedKeyChars > 64L * 1024L,
                    "test bug: unicode batch keys should exceed 64 KiB");
            // Each URL must have produced its own distinct key: recompute the
            // expected key through the binding and look it up in the batch map.
            for (int i = 0; i < unicodeCount; i += 97) {
                String key = Nodestone.nsfidForUrl(unicodeUrls.get(i));
                require(unicode.failures().containsKey(key),
                        "unicode failure key missing at index " + i);
            }
            System.out.println("StressTest large: unicode batch done");

            // Large response path: 6,000 origin URLs in one call. Keeping the
            // batch bounded keeps this suite fast enough for routine CI while
            // still exercising a response well above 64 KiB.
            int hugeCount = 6_000;
            List<String> hugeUrls = new ArrayList<>(hugeCount);
            long hugeKeyChars = 0L;
            for (int i = 0; i < hugeCount; i++) {
                String url = "https://example.invalid/file-" + i + ".bin";
                hugeUrls.add(url);
                hugeKeyChars += expectedNsfid(url).length();
            }
            require(hugeKeyChars > 256L * 1024L,
                    "test bug: huge batch keys should exceed 256 KiB");
            long started = System.nanoTime();
            BatchResult huge = client.getFiles(hugeUrls);
            long hugeMs = (System.nanoTime() - started) / 1_000_000L;
            System.out.println("StressTest large: huge batch done in " + hugeMs + " ms");
            requireEquals(hugeCount, huge.rawFailureCodes().size(), "huge raw size");
            requireEquals(hugeCount, huge.failures().size(), "huge failures size");
            require(hugeMs < 90_000L, "huge getFiles took too long: " + hugeMs + " ms");
            for (int i = 0; i < hugeCount; i++) {
                Integer code = huge.rawFailureCodes().get(expectedNsfid(hugeUrls.get(i)));
                if (code == null || code != 20) {
                    throw new AssertionError("huge failure missing/wrong at index " + i + ": " + code);
                }
            }
            for (String key : huge.rawFailureCodes().keySet()) {
                require(key.indexOf('\ufffd') < 0, "huge failure key contains U+FFFD");
            }

            // Many returned strings all take the free path; heap corruption or a
            // double free would show up as a crash or a corrupt later result.
            for (int i = 0; i < 400; i++) {
                requireEquals(expectedNsfid(URL_A), Nodestone.nsfidForUrl(URL_A), "loop nsfidForUrl");
            }
            for (int i = 0; i < 150; i++) {
                require(!Nodestone.sdkVersion().isEmpty(), "loop sdkVersion");
            }
            for (int i = 0; i < 120; i++) {
                String json = client.optionsJson();
                require(json.startsWith("{") && json.endsWith("}"), "loop optionsJson shape");
            }
            for (int i = 0; i < 120; i++) {
                NodestoneException error = expectNodestoneException(
                        ErrorCode.NOT_FOUND, () -> client.getFile(URL_A), "loop getFile(URL_A)");
                require(error.getMessage() != null && !error.getMessage().isEmpty(), "loop error message");
            }
            for (int i = 0; i < 150; i++) {
                expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                        () -> Nodestone.nsfidForUrl("not-a-url"), "loop nsfidForUrl(bad)");
            }
            for (int i = 0; i < 80; i++) {
                BatchResult one = client.getFiles(List.of(URL_A));
                requireEquals(20, (int) one.rawFailureCodes().get(expectedNsfid(URL_A)),
                        "loop getFiles(URL_A)");
                require(client.diagnostics() != null, "loop diagnostics");
                require(client.cacheSize() >= 0L, "loop cacheSize");
                requireEquals(-1L, client.localRevision(), "loop localRevision");
            }
            System.out.println("StressTest large: free-path loops done");
            requireEquals(-1L, client.localRevision(), "client healthy after free-path loops");
        }
    }

    // ------------------------------------------------------------------
    // Concurrency
    // ------------------------------------------------------------------

    private static void checkSharedClientConcurrency(Path root) throws Exception {
        Files.createDirectories(root);
        try (NodestoneClient client = BindingTestSupport.offlineFastClient(root)) {
            runThreads(8, 12, (worker) -> {
                for (int i = 0; i < 12; i++) {
                    requireEquals(-1L, client.localRevision(), "shared localRevision");
                    require(client.optionsJson().startsWith("{"), "shared optionsJson 2");
                    requireEquals(-1L, client.providerRevision("does-not-exist"),
                            "shared providerRevision");
                    BatchResult batch = client.getFiles(List.of(URL_A));
                    requireEquals(1, batch.rawFailureCodes().size(), "shared getFiles size");
                    requireEquals(20, (int) batch.rawFailureCodes().get(expectedNsfid(URL_A)),
                            "shared getFiles code");
                    require(client.optionsJson().startsWith("{"), "shared optionsJson");
                    requireEquals(0L, client.uploadedToday(), "shared uploadedToday");
                    requireEquals(-1L, client.remainingDailyUpload(), "shared remainingDailyUpload");
                    String sharedNetworkCost = client.networkCost();
                    require(sharedNetworkCost.equals("unknown") || sharedNetworkCost.equals("unmetered")
                            || sharedNetworkCost.equals("metered"),
                            "shared networkCost: " + sharedNetworkCost);
                    requireEquals(UploadLimits.of(0, 0), client.uploadLimits(), "shared uploadLimits");
                    requireEquals(expectedNsfid(URL_A), Nodestone.nsfidForUrl(URL_A),
                            "shared static nsfid");
                }
            });
            requireEquals(-1L, client.localRevision(), "shared client healthy after threads");
        }
    }

    private static void checkMultiClientParallel(Path root) throws Exception {
        int workers = 3;
        Files.createDirectories(root);
        List<NodestoneClient> clients = new ArrayList<>();
        try {
            for (int i = 0; i < workers; i++) {
                Path dir = Files.createDirectories(root.resolve("client-" + i));
                clients.add(BindingTestSupport.offlineFastClient(dir));
            }
            runThreads(workers, 4, (worker) -> {
                NodestoneClient client = clients.get(worker);
                for (int iteration = 0; iteration < 4; iteration++) {
                    List<String> urls = new ArrayList<>(200);
                    for (int j = 0; j < 200; j++) {
                        urls.add("https://example.invalid/multi-" + worker + "-" + iteration + "-" + j);
                    }
                    BatchResult batch = client.getFiles(urls);
                    requireEquals(200, batch.rawFailureCodes().size(), "multi getFiles size");
                    requireEquals(200, batch.failures().size(), "multi failures size");
                    for (Map.Entry<String, Integer> entry : batch.rawFailureCodes().entrySet()) {
                        requireEquals(20, entry.getValue(), "multi failure code");
                    }
                    requireEquals(-1L, client.localRevision(), "multi localRevision");
                    require(client.optionsJson().startsWith("{"), "multi optionsJson");
                }
            });
        } finally {
            for (NodestoneClient client : clients) {
                try {
                    client.close();
                } catch (RuntimeException ignored) {
                    // Best effort cleanup.
                }
            }
        }
    }

    private static void checkCrossThreadCancel(Path root) throws Exception {
        Files.createDirectories(root);
        try (BindingTestSupport.StallingServer server = new BindingTestSupport.StallingServer()) {
            // 1. close() from another thread cancels a manifest fetch blocked on
            //    a loopback server that never replies.
            NodestoneClient client = stalledClient(root.resolve("close"), server);
            ExecutorService pool = Executors.newSingleThreadExecutor();
            try {
                Future<Throwable> worker = pool.submit(() -> {
                    try {
                        client.refreshManifest();
                        return null;
                    } catch (Throwable error) {
                        return error;
                    }
                });
                require(server.awaitAccepted(1, 5_000L),
                        "worker never connected to the stalling loopback server (close test)");
                long started = System.nanoTime();
                client.close();
                long closeMs = (System.nanoTime() - started) / 1_000_000L;
                require(closeMs < 4_000L, "close() blocked for " + closeMs + " ms");
                Throwable outcome = getOutcome(worker, 5_000L, "close cancel");
                require(outcome instanceof NodestoneException,
                        "close cancel: expected NodestoneException, got " + outcome);
                requireEquals(ErrorCode.CANCELLED, ((NodestoneException) outcome).errorCode(),
                        "close cancel outcome");
                require(client.isClosed(), "client should be closed after close()");
            } finally {
                pool.shutdownNow();
                try { client.close(); } catch (RuntimeException ignored) { }
            }
        }
        try (BindingTestSupport.StallingServer server = new BindingTestSupport.StallingServer()) {
            // 2. shutdown() from another thread cancels an in-flight call.
            NodestoneClient client = stalledClient(root.resolve("shutdown"), server);
            ExecutorService workerPool = Executors.newSingleThreadExecutor();
            ExecutorService shutdownPool = Executors.newSingleThreadExecutor();
            try {
                Future<Throwable> worker = workerPool.submit(() -> {
                    try {
                        client.refreshManifest();
                        return null;
                    } catch (Throwable error) {
                        return error;
                    }
                });
                require(server.awaitAccepted(1, 5_000L),
                        "worker never connected to the stalling loopback server (shutdown test)");
                Future<?> shutdown = shutdownPool.submit(client::shutdown);
                Throwable outcome = getOutcome(worker, 5_000L, "shutdown cancel");
                if (outcome != null) {
                    require(outcome instanceof NodestoneException,
                            "shutdown cancel: expected NodestoneException, got " + outcome);
                    ErrorCode code = ((NodestoneException) outcome).errorCode();
                    require(code == ErrorCode.CANCELLED || code == ErrorCode.NOT_INITIALISED,
                            "shutdown cancel: unexpected error code " + code + " (" + outcome.getMessage() + ")");
                }
                shutdown.get(5, TimeUnit.SECONDS);
                expectNodestoneException(ErrorCode.NOT_INITIALISED, client::listTorrents,
                        "listTorrents after shutdown cancel");
            } finally {
                workerPool.shutdownNow();
                shutdownPool.shutdownNow();
                try { client.close(); } catch (RuntimeException ignored) { }
            }
        }
    }

    private static NodestoneClient stalledClient(Path root, BindingTestSupport.StallingServer server)
            throws IOException {
        Options options = Options.builder()
                .metadataBaseUrl(LOCAL_METADATA)
                .connectTimeoutSeconds(10)
                .requestTimeoutSeconds(10)
                .enableDht(Options.TriState.DISABLED)
                .enableLsd(Options.TriState.DISABLED)
                .build();
        Path cache = Files.createDirectories(root.resolve("cache"));
        Path download = Files.createDirectories(root.resolve("download"));
        Provider provider = new Provider("offline",
                List.of(server.baseUrl() + "/compass.json"), List.of(MINISIGN_KEY));
        return NodestoneClient.create(provider, cache, download, options);
    }

    // ------------------------------------------------------------------
    // Shutdown / close races with in-flight calls
    // ------------------------------------------------------------------

    private static void checkShutdownAndCloseRaces(Path root) throws Exception {
        Files.createDirectories(root);
        for (int round = 0; round < 3; round++) {
            Path dir = Files.createDirectories(root.resolve("shutdown-" + round));
            NodestoneClient client = BindingTestSupport.offlineFastClient(dir);
            AtomicBoolean started = new AtomicBoolean(false);
            List<String> outcomes = Collections.synchronizedList(new ArrayList<>());
            ExecutorService pool = Executors.newSingleThreadExecutor();
            try {
                Future<?> worker = pool.submit(() -> {
                    for (int i = 0; i < 25; i++) {
                        started.set(true);
                        try {
                            BatchResult batch = client.getFiles(raceUrls(i));
                            if (batch.rawFailureCodes().size() != 150) {
                                throw new AssertionError("shutdown race: unexpected result size "
                                        + batch.rawFailureCodes().size());
                            }
                            outcomes.add("ok");
                        } catch (NodestoneException error) {
                            if (error.errorCode() != ErrorCode.CANCELLED
                                    && error.errorCode() != ErrorCode.NOT_INITIALISED) {
                                throw new AssertionError("shutdown race: unexpected error "
                                        + error.errorCode() + " (" + error.getMessage() + ")", error);
                            }
                            outcomes.add("err:" + error.errorCode());
                        }
                    }
                    return null;
                });
                waitStarted(started, 5_000L, "shutdown race");
                client.shutdown();
                worker.get(30, TimeUnit.SECONDS);
                require(!outcomes.isEmpty(), "shutdown race produced no outcomes");
                expectNodestoneException(ErrorCode.NOT_INITIALISED, client::listTorrents,
                        "listTorrents after shutdown race");
            } finally {
                pool.shutdownNow();
                try { client.close(); } catch (RuntimeException ignored) { }
            }

            Path dir2 = Files.createDirectories(root.resolve("close-" + round));
            NodestoneClient client2 = BindingTestSupport.offlineFastClient(dir2);
            AtomicBoolean started2 = new AtomicBoolean(false);
            List<String> outcomes2 = Collections.synchronizedList(new ArrayList<>());
            ExecutorService pool2 = Executors.newSingleThreadExecutor();
            try {
                Future<?> worker = pool2.submit(() -> {
                    for (int i = 0; i < 25; i++) {
                        started2.set(true);
                        try {
                            BatchResult batch = client2.getFiles(raceUrls(i));
                            if (batch.rawFailureCodes().size() != 150) {
                                throw new AssertionError("close race: unexpected result size "
                                        + batch.rawFailureCodes().size());
                            }
                            outcomes2.add("ok");
                        } catch (NodestoneException error) {
                            if (error.errorCode() != ErrorCode.CANCELLED
                                    && error.errorCode() != ErrorCode.NOT_INITIALISED) {
                                throw new AssertionError("close race: unexpected error "
                                        + error.errorCode() + " (" + error.getMessage() + ")", error);
                            }
                            outcomes2.add("err:" + error.errorCode());
                        } catch (IllegalStateException closed) {
                            outcomes2.add("closed");
                        }
                    }
                    return null;
                });
                waitStarted(started2, 5_000L, "close race");
                client2.close();
                worker.get(30, TimeUnit.SECONDS);
                require(!outcomes2.isEmpty(), "close race produced no outcomes");
                require(client2.isClosed(), "client should be closed after close race");
            } finally {
                pool2.shutdownNow();
                try { client2.close(); } catch (RuntimeException ignored) { }
            }
        }
    }

    private static List<String> raceUrls(int iteration) {
        List<String> urls = new ArrayList<>(150);
        for (int i = 0; i < 150; i++) {
            urls.add("https://example.invalid/race-" + iteration + "-" + i);
        }
        return urls;
    }

    // ------------------------------------------------------------------
    // Thread helpers
    // ------------------------------------------------------------------

    private interface Worker {
        void run(int workerIndex) throws Exception;
    }

    private static void runThreads(int threads, int unusedPerWorker, Worker worker) throws Exception {
        ExecutorService pool = Executors.newFixedThreadPool(threads);
        CountDownLatch start = new CountDownLatch(1);
        List<Future<Void>> futures = new ArrayList<>();
        try {
            for (int t = 0; t < threads; t++) {
                final int index = t;
                futures.add(pool.submit(() -> {
                    start.await();
                    worker.run(index);
                    return null;
                }));
            }
            start.countDown();
            long deadline = System.nanoTime() + 90_000_000_000L;
            for (Future<Void> future : futures) {
                long remainingMs = Math.max(1L, (deadline - System.nanoTime()) / 1_000_000L);
                try {
                    future.get(remainingMs, TimeUnit.MILLISECONDS);
                } catch (ExecutionException error) {
                    Throwable cause = error.getCause();
                    if (cause instanceof Exception) {
                        throw (Exception) cause;
                    }
                    throw new AssertionError("worker failed: " + cause, cause);
                } catch (TimeoutException timeout) {
                    throw new AssertionError("worker threads did not finish within 90s", timeout);
                }
            }
        } finally {
            pool.shutdownNow();
            pool.awaitTermination(5, TimeUnit.SECONDS);
        }
    }

    private static void waitStarted(AtomicBoolean started, long timeoutMillis, String label)
            throws InterruptedException {
        long deadline = System.nanoTime() + timeoutMillis * 1_000_000L;
        while (!started.get()) {
            if (System.nanoTime() >= deadline) {
                throw new AssertionError(label + ": worker never started");
            }
            Thread.sleep(1L);
        }
    }

    private static Throwable getOutcome(Future<Throwable> future, long timeoutMillis, String label)
            throws Exception {
        try {
            return future.get(timeoutMillis, TimeUnit.MILLISECONDS);
        } catch (TimeoutException timeout) {
            throw new AssertionError(label + ": in-flight operation was not cancelled within "
                    + timeoutMillis + " ms", timeout);
        } catch (ExecutionException error) {
            throw new AssertionError(label + ": worker failed unexpectedly: " + error.getCause(),
                    error.getCause());
        }
    }
}
