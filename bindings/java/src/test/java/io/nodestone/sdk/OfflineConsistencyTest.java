/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import static io.nodestone.sdk.BindingTestSupport.LOCAL_COMPASS;
import static io.nodestone.sdk.BindingTestSupport.MINISIGN_KEY;
import static io.nodestone.sdk.BindingTestSupport.URL_A;
import static io.nodestone.sdk.BindingTestSupport.expectNodestoneException;
import static io.nodestone.sdk.BindingTestSupport.require;
import static io.nodestone.sdk.BindingTestSupport.requireEquals;

import java.nio.file.Path;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;

/**
 * Offline consistency checks against the C ABI contract shared by the Java,
 * .NET and Rust suites.
 *
 * <p>No network is used: the single provider points at a refused loopback
 * address with a one-second timeout, so the same inputs produce the same error
 * codes and names here as they do in {@code crates/nodestone-capi/tests/
 * offline_conformance.rs} and the .NET {@code OfflineTests}.
 */
public final class OfflineConsistencyTest {

    private static final String URL_UNICODE =
            "https://example.invalid/\u6587\u4ef6-\u03b1\u03b2-\ud83d\ude00.bin";
    private static final String ZERO_HASH =
            "0000000000000000000000000000000000000000000000000000000000000000";

    private OfflineConsistencyTest() {
    }

    public static void main(String[] args) {
        Path root = null;
        try {
            root = BindingTestSupport.freshDir("consistency");
            checkStaticHelpersAndErrorNames();
            checkOfflineMatrix(root);
            checkAsyncWrappers(root);
            checkClosedClient(root);
            System.out.println("OfflineConsistencyTest passed");
        } catch (Throwable error) {
            error.printStackTrace();
            System.exit(1);
        } finally {
            BindingTestSupport.deleteTree(root);
        }
    }

    private static void checkStaticHelpersAndErrorNames() {
        requireEquals(0, Nodestone.abiVersion(), "C ABI version");

        String sdk = Nodestone.sdkVersion();
        require(sdk != null && !sdk.isEmpty(), "sdkVersion is empty");
        require(sdk.indexOf('\ufffd') < 0, "sdkVersion contains U+FFFD: " + sdk);
        for (int i = 0; i < sdk.length(); i++) {
            char c = sdk.charAt(i);
            require(c >= 0x20 && c < 0x7f, "sdkVersion is not printable ASCII: " + sdk);
        }
        require(Nodestone.ncpVersion() != null && !Nodestone.ncpVersion().isEmpty(),
                "ncpVersion is empty");
        require(Nodestone.libtorrentVersion() != null && !Nodestone.libtorrentVersion().isEmpty(),
                "libtorrentVersion is empty");
        require(Nodestone.defaultCompassUrl().startsWith("http"), "defaultCompassUrl is not an http URL");
        require(Nodestone.defaultMetadataBaseUrl().startsWith("http"),
                "defaultMetadataBaseUrl is not an http URL");

        requireEquals(BindingTestSupport.expectedNsfid(URL_A), Nodestone.nsfidForUrl(URL_A),
                "nsfidForUrl(URL_A)");
        // Non-ASCII URL paths are percent-encoded before hashing; verify the
        // ASCII-safe result is intact and matches the failure key below.
        String unicodeNsfid = Nodestone.nsfidForUrl(URL_UNICODE);
        require(unicodeNsfid.startsWith("url:"), "nsfidForUrl(unicode) prefix: " + unicodeNsfid);
        require(unicodeNsfid.indexOf('\ufffd') < 0, "nsfidForUrl(unicode) contains U+FFFD");
        NodestoneException invalidUrl = expectNodestoneException(
                ErrorCode.INVALID_ARGUMENT, () -> Nodestone.nsfidForUrl("not-a-url"),
                "nsfidForUrl(not-a-url)");
        requireEquals(1, invalidUrl.rawCode(), "nsfidForUrl raw code");
        require(invalidUrl.getMessage().toLowerCase().contains("url"),
                "nsfidForUrl error message should mention the URL: " + invalidUrl.getMessage());

        // Symbolic error names mirror the C ABI's table exactly (including the
        // unknown fallback for -1).
        String[][] names = {
                {"0", "Ok"}, {"1", "InvalidArgument"}, {"2", "NotInitialised"},
                {"10", "SourceUnreachable"}, {"11", "ManifestRejected"},
                {"12", "NoUsableSource"}, {"13", "RevisionRollback"},
                {"14", "IntegrityFailure"}, {"20", "NotFound"}, {"30", "TorrentUnavailable"},
                {"31", "TorrentInvalid"}, {"32", "DownloadFailed"}, {"33", "Cancelled"},
                {"40", "StorageFailure"}, {"41", "SignatureFailure"}, {"42", "CaBundleMissing"},
                {"43", "UploadDisabled"}, {"44", "MetadataUnavailable"}, {"45", "DiskFull"},
                {"99", "InternalError"}, {"-1", "Unknown"},
        };
        for (String[] entry : names) {
            int code = Integer.parseInt(entry[0]);
            ErrorCode mapped = ErrorCode.fromCode(code);
            requireEquals(entry[1], mapped.wireName(), "wireName for code " + code);
        }
        requireEquals("Unknown", ErrorCode.fromCode(12345).wireName(), "wireName for unknown code");
    }

    private static void checkOfflineMatrix(Path root) throws Exception {
        try (NodestoneClient client = BindingTestSupport.offlineFailFastClient(root)) {
            // A failed loopback manifest fetch maps to SourceUnreachable (10) and
            // must leave the client fully usable.
            long started = System.nanoTime();
            NodestoneException unreachable = expectNodestoneException(
                    ErrorCode.SOURCE_UNREACHABLE, client::refreshManifest, "refreshManifest(loopback)");
            long elapsedMs = (System.nanoTime() - started) / 1_000_000L;
            require(elapsedMs < 30_000L, "refreshManifest took too long: " + elapsedMs + " ms");
            require(unreachable.localRevision() == -1,
                    "SourceUnreachable localRevision should be -1, was " + unreachable.localRevision());
            requireEquals(-1L, client.localRevision(), "localRevision after failed refresh");
            BatchResult getEmptyAsync = client.getFilesAsync(Collections.emptyList())
                    .get(30, TimeUnit.SECONDS);
            requireEquals(0, getEmptyAsync.files().size(), "getFilesAsync(empty) files");
            requireEquals(0, getEmptyAsync.failures().size(), "getFilesAsync(empty) failures");
            CompletableFuture<Long> refreshAsync = client.refreshManifestAsync();
            try {
                refreshAsync.get(30, TimeUnit.SECONDS);
                throw new AssertionError("refreshManifestAsync: expected SourceUnreachable");
            } catch (ExecutionException failure) {
                require(failure.getCause() instanceof NodestoneException,
                        "refreshManifestAsync cause: " + failure.getCause());
                NodestoneException error = (NodestoneException) failure.getCause();
                requireEquals(ErrorCode.SOURCE_UNREACHABLE, error.errorCode(),
                        "refreshManifestAsync error code");
            }
            // No manifest could be fetched, so listing torrents retries the
            // provider and reports the same SourceUnreachable (10), never a
            // false empty list.
            expectNodestoneException(ErrorCode.SOURCE_UNREACHABLE, client::listTorrents,
                    "listTorrents after failed refresh");

            // Provider / upload defaults.
            requireEquals(1, client.providers().size(), "provider count");
            requireEquals("offline", client.providers().get(0).namespaceId(), "provider namespace");
            requireEquals(-1L, client.providerRevision("does-not-exist"), "providerRevision(unknown)");
            requireEquals(UploadLimits.of(0, 0), client.uploadLimits(), "default upload limits");
            requireEquals(0L, client.uploadedToday(), "uploadedToday");
            requireEquals(-1L, client.remainingDailyUpload(), "remainingDailyUpload");
            String defaultNetworkCost = client.networkCost();
            require(defaultNetworkCost.equals("unknown") || defaultNetworkCost.equals("unmetered")
                    || defaultNetworkCost.equals("metered"),
                    "networkCost default: " + defaultNetworkCost);
            UploadPolicy policy = client.uploadPolicy();
            requireEquals(false, policy.seedOnMetered(), "upload policy seedOnMetered");
            requireEquals(true, policy.uploadWhileDownloading(), "upload policy uploadWhileDownloading");
            requireEquals(true, policy.detectNetworkCost(), "upload policy detectNetworkCost");
            require(client.optionsJson().startsWith("{"), "optionsJson should be a JSON object");

            // getFiles: per-file failures are results, not exceptions.
            BatchResult one = client.getFiles(List.of(URL_A));
            requireEquals(0, one.files().size(), "getFiles(URL_A) files");
            requireEquals(1, one.failures().size(), "getFiles(URL_A) failures");
            requireEquals(ErrorCode.SOURCE_UNREACHABLE, one.failures().get(BindingTestSupport.expectedNsfid(URL_A)),
                    "getFiles(URL_A) failure code");
            requireEquals(10, (int) one.rawFailureCodes().get(BindingTestSupport.expectedNsfid(URL_A)),
                    "getFiles(URL_A) raw failure code");

            BatchResult unicode = client.getFiles(List.of(URL_UNICODE));
            requireEquals(1, unicode.rawFailureCodes().size(), "getFiles(unicode) failures");
            String unicodeNsfid = Nodestone.nsfidForUrl(URL_UNICODE);
            requireEquals(10, (int) unicode.rawFailureCodes().get(unicodeNsfid),
                    "getFiles(unicode) failure code / UTF-8 key");
            String decodedUnicodeKey = new String(java.util.Base64.getDecoder().decode(
                    unicodeNsfid.substring("url:".length())), java.nio.charset.StandardCharsets.US_ASCII);
            require(decodedUnicodeKey.contains("%E6%96%87%E4%BB%B6"),
                    "unicode NSFID key lost UTF-8 bytes: " + decodedUnicodeKey);
            require(decodedUnicodeKey.contains("%F0%9F%98%80"),
                    "unicode NSFID key lost emoji bytes: " + decodedUnicodeKey);

            requireEquals(0, client.getFiles(List.of()).rawFailureCodes().size(),
                    "getFiles(empty)");
            BatchResult fetchEmpty = client.fetchFiles(List.of(), ProgressListener.IGNORE);
            requireEquals(0, fetchEmpty.rawFailureCodes().size(), "fetchFiles(empty)");
            BatchResult downloadEmpty = client.downloadFiles(List.of(), ProgressListener.IGNORE);
            requireEquals(0, downloadEmpty.rawFailureCodes().size(), "downloadFiles(empty)");

            // Non-empty batches need a manifest to resolve identifiers; with the
            // loopback provider unreachable that fails as a whole call (10).
            expectNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    () -> client.fetchFiles(List.of(URL_A), ProgressListener.IGNORE),
                    "fetchFiles(URL_A)");
            expectNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    () -> client.downloadFiles(List.of(FileRequest.of(URL_A)), ProgressListener.IGNORE),
                    "downloadFiles(URL_A)");

            // Typed validation errors from the C ABI.
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.getFile("not-a-url"), "getFile(not-a-url)");
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.getFile(""), "getFile(empty)");
            expectNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    () -> client.getFile(URL_A), "getFile(URL_A)");
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.getTorrent("not-a-hash"), "getTorrent(not-a-hash)");
            expectNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    () -> client.getTorrent(ZERO_HASH), "getTorrent(unknown hash, manifest unreachable)");
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.getTorrentForUrl("not-a-url"), "getTorrentForUrl(not-a-url)");
            expectNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    () -> client.getTorrentForUrl(URL_A), "getTorrentForUrl(URL_A)");

            // Seeding / version operations on unknown hashes and malformed input.
            expectNodestoneException(ErrorCode.NOT_FOUND,
                    () -> client.planSeed(ZERO_HASH), "planSeed(unknown hash)");
            expectNodestoneException(ErrorCode.NOT_FOUND,
                    () -> client.seedDownloaded(ZERO_HASH), "seedDownloaded(unknown hash)");
            expectNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.seedStatus(ZERO_HASH), "seedStatus(unknown hash)");
            expectNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.pauseSeed(ZERO_HASH), "pauseSeed(unknown hash)");
            expectNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.resumeSeed(ZERO_HASH), "resumeSeed(unknown hash)");
            expectNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.stopSeed(ZERO_HASH), "stopSeed(unknown hash)");
            expectNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.serviceSeed(ZERO_HASH, 0), "serviceSeed(unknown hash)");
            expectNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.seedTorrent(root.resolve("missing.torrent").toString()),
                    "seedTorrent(missing file)");
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.seedVersion("{", root.toString(), false),
                    "seedVersion(malformed json)");

            // addProvider: duplicate namespace rejected; a fresh namespace works.
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.addProvider(new Provider("offline",
                            List.of("http://127.0.0.1:1/other.json"), List.of(MINISIGN_KEY))),
                    "addProvider(duplicate namespace)");
            client.addProvider(new Provider("extra",
                    List.of("http://127.0.0.1:1/x"), List.of(MINISIGN_KEY)));
            List<Provider> providers = client.providers();
            requireEquals(2, providers.size(), "provider count after addProvider");
            requireEquals("offline", providers.get(0).namespaceId(), "provider[0]");
            requireEquals("extra", providers.get(1).namespaceId(), "provider[1]");

            // setOptions / optionsJson / upload / network cost round-trip.
            client.setOptions(Options.builder().maxWebSeedConnections(3).build());
            require(client.optionsJson().contains("\"max_web_seed_connections\":3"),
                    "optionsJson did not reflect max_web_seed_connections=3: " + client.optionsJson());
            client.setOptions(null);
            require(client.optionsJson().contains("\"max_web_seed_connections\":3"),
                    "setOptions(null) changed options");
            require(client.optionsJson().contains("\"enable_trackers\":true"),
                    "enable_trackers should default to true");
            client.setTrackersEnabled(false);
            require(client.optionsJson().contains("\"enable_trackers\":false"),
                    "setTrackersEnabled(false) did not update options: " + client.optionsJson());
            client.setOptions(Options.builder().enableTrackers(Options.TriState.ENABLED).build());
            require(client.optionsJson().contains("\"enable_trackers\":true"),
                    "Options.enableTrackers did not update options: " + client.optionsJson());
            client.setNetworkCost("unmetered");
            requireEquals("unmetered", client.networkCost(), "networkCost after set");
            expectNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    () -> client.setNetworkCost("bogus"), "setNetworkCost(bogus)");
            requireEquals("unmetered", client.networkCost(), "networkCost after rejected set");
            client.setUploadLimits(UploadLimits.of(1024, 4096));
            requireEquals(UploadLimits.of(1024, 4096), client.uploadLimits(), "uploadLimits after set");
            requireEquals(0L, client.uploadedToday(), "uploadedToday after limits");
            requireEquals(4096L, client.remainingDailyUpload(), "remainingDailyUpload after limits");
            client.setUploadPolicy(UploadPolicy.of(true, false, false));
            UploadPolicy updated = client.uploadPolicy();
            requireEquals(true, updated.seedOnMetered(), "updated policy seedOnMetered");
            requireEquals(false, updated.uploadWhileDownloading(), "updated policy uploadWhileDownloading");
            requireEquals(false, updated.detectNetworkCost(), "updated policy detectNetworkCost");

            // Shutdown is terminal for operations but closing still works.
            client.shutdown();
            NodestoneException shutDown = expectNodestoneException(
                    ErrorCode.NOT_INITIALISED, client::listTorrents, "listTorrents after shutdown");
            require(shutDown.getMessage().toLowerCase().contains("shut down"),
                    "shutdown error message should mention shut down: " + shutDown.getMessage());
            requireEquals(-1L, client.localRevision(), "localRevision after shutdown");
            client.close();
            require(client.isClosed(), "isClosed after close");
        }
    }

    private static void checkAsyncWrappers(Path root) throws Exception {
        try (NodestoneClient client =
                BindingTestSupport.offlineFailFastClient(root.resolve("async"))) {
            BatchResult emptyGet = client.getFilesAsync(Collections.emptyList())
                    .get(30, TimeUnit.SECONDS);
            requireEquals(0, emptyGet.files().size(), "getFilesAsync(empty) files");
            requireEquals(0, emptyGet.failures().size(), "getFilesAsync(empty) failures");
            requireEquals(0, client.fetchFilesAsync(Collections.emptyList())
                    .get(30, TimeUnit.SECONDS).failures().size(), "fetchFilesAsync(empty) failures");
            requireEquals(0, client.downloadFilesAsync(Collections.emptyList())
                    .get(30, TimeUnit.SECONDS).failures().size(),
                    "downloadFilesAsync(empty) failures");

            BatchResult urlBatch = client.getFilesAsync(List.of(URL_A)).get(30, TimeUnit.SECONDS);
            requireEquals(1, urlBatch.failures().size(), "getFilesAsync(UrlA) failures");
            requireEquals(ErrorCode.SOURCE_UNREACHABLE,
                    urlBatch.failures().get(BindingTestSupport.expectedNsfid(URL_A)),
                    "getFilesAsync(UrlA) failure code");

            expectAsyncNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    client.getFileAsync("not-a-url"), "getFileAsync(not-a-url)");
            expectAsyncNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    client.getFileAsync(URL_A), "getFileAsync(UrlA)");
            expectAsyncNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    client.fetchFilesAsync(List.of(URL_A)), "fetchFilesAsync(UrlA)");
            expectAsyncNodestoneException(ErrorCode.SOURCE_UNREACHABLE,
                    client.downloadFilesAsync(List.of(FileRequest.of(URL_A))),
                    "downloadFilesAsync(UrlA)");

            expectAsyncNodestoneException(ErrorCode.NOT_FOUND,
                    client.planSeedAsync(ZERO_HASH), "planSeedAsync(unknown hash)");
            expectAsyncNodestoneException(ErrorCode.NOT_FOUND,
                    client.seedDownloadedAsync(ZERO_HASH), "seedDownloadedAsync(unknown hash)");
            expectAsyncNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    client.seedStatusAsync(ZERO_HASH), "seedStatusAsync(unknown hash)");
            expectAsyncNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    client.pauseSeedAsync(ZERO_HASH), "pauseSeedAsync(unknown hash)");
            expectAsyncNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    client.resumeSeedAsync(ZERO_HASH), "resumeSeedAsync(unknown hash)");
            expectAsyncNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    client.stopSeedAsync(ZERO_HASH), "stopSeedAsync(unknown hash)");
            expectAsyncNodestoneException(ErrorCode.TORRENT_UNAVAILABLE,
                    client.seedTorrentAsync(root.resolve("missing.torrent").toString()),
                    "seedTorrentAsync(missing file)");
            expectAsyncNodestoneException(ErrorCode.INVALID_ARGUMENT,
                    client.seedVersionAsync("{", root.toString()),
                    "seedVersionAsync(malformed json)");
        }
    }

    private static NodestoneException expectAsyncNodestoneException(
            ErrorCode expected, CompletableFuture<?> future, String label) throws Exception {
        try {
            future.get(30, TimeUnit.SECONDS);
            throw new AssertionError(label + ": expected " + expected);
        } catch (ExecutionException failure) {
            Throwable cause = failure.getCause();
            require(cause instanceof NodestoneException,
                    label + " cause: " + cause);
            NodestoneException error = (NodestoneException) cause;
            requireEquals(expected, error.errorCode(), label + " error code");
            return error;
        }
    }

    private static void checkClosedClient(Path root) throws Exception {
        NodestoneClient client = BindingTestSupport.offlineClient(root.resolve("closed"));
        client.close();
        require(client.isClosed(), "isClosed right after close");
        client.close();
        try {
            client.localRevision();
            throw new AssertionError("closed client call did not throw");
        } catch (IllegalStateException expected) {
            require(expected.getMessage() != null && !expected.getMessage().isEmpty(),
                    "closed client message is empty");
        }
        try {
            client.optionsJson();
            throw new AssertionError("closed client optionsJson did not throw");
        } catch (IllegalStateException expected) {
            // Expected.
        }
    }
}
