/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Supplier;

/**
 * The SDK handle: one client per cache directory, backed by the Nodestone
 * JSON C ABI ({@code include/nodestone/nodestone.h}).
 *
 * <p>Every operation is a JSON request/response through
 * {@code nodestone_client_call()}. Progress callbacks are synchronous on the
 * calling thread and never fire after the native call returns. A log listener
 * installed with {@link #setLogListener(LogListener)} is persistent: it
 * receives every log event emitted by this client, including events emitted
 * by engine or background threads after an operation has returned, until it is
 * replaced, cleared or the client is closed.
 *
 * <p><b>Lifetime.</b> {@code create()} opens a native client. {@link #close()}
 * is idempotent, cancels all in-flight operations through
 * {@code nodestone_cancel_cancel}, and lets the native handle be closed once the
 * last in-flight Java call has returned. Calls made after {@code close()} throw
 * {@link IllegalStateException} rather than touching freed memory.
 */
public final class NodestoneClient implements AutoCloseable {

    // -- lifecycle --------------------------------------------------------

    /** Guards {@link #handle}, {@link #inFlight} and {@link #closeRequested}. */
    private final Object lifecycle = new Object();

    /** The native {@code nodestone_client*}, or 0 once destroyed. */
    private long handle;

    /** Number of native calls currently executing for this client. */
    private int inFlight;

    /** Set by {@link #close()}; the handle is freed after the last call returns. */
    private boolean closeRequested;

    /** The upload budget this client currently has in force. */
    private volatile UploadLimits uploadLimits = UploadLimits.unlimited();

    private NodestoneClient(long handle) {
        this.handle = handle;
    }

    /**
     * Creates a client with the default {@link Options}.
     *
     * @param provider    the trust root, typically {@link Provider#minecraft()}
     * @param cacheDir    where the SDK keeps its cache, session and torrent data; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(Provider provider, Path cacheDir, Path downloadDir) {
        return create(provider, cacheDir, downloadDir, Options.defaults());
    }

    /**
     * Creates a client.
     *
     * @param provider    the trust root, typically {@link Provider#minecraft()}
     * @param cacheDir    where the SDK keeps its cache, session and torrent data; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @param options     tuning, or null for the defaults
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(Provider provider, Path cacheDir, Path downloadDir,
                                         Options options) {
        Objects.requireNonNull(provider, "provider");
        return create(Collections.singletonList(provider), cacheDir, downloadDir, options);
    }

    /** Creates a client that serves several providers, with the default {@link Options}. */
    public static NodestoneClient create(List<Provider> providers, Path cacheDir,
                                         Path downloadDir) {
        return create(providers, cacheDir, downloadDir, Options.defaults());
    }

    /**
     * Creates a client that serves several providers.
     *
     * <p>Each provider keeps its own namespace, source list and trust root, so
     * the official Minecraft manifest can be served alongside a self-hosted one
     * without either being able to impersonate the other.
     *
     * @param providers   the providers to serve, in resolution order; at least one
     * @param cacheDir    where the SDK keeps its cache, session and torrent data; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @param options     tuning, or null for the defaults
     * @throws IllegalArgumentException when the list is empty or holds a null entry
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(List<Provider> providers, Path cacheDir,
                                         Path downloadDir, Options options) {
        Objects.requireNonNull(providers, "providers");
        Objects.requireNonNull(cacheDir, "cacheDir");
        Objects.requireNonNull(downloadDir, "downloadDir");
        if (providers.isEmpty()) {
            throw new IllegalArgumentException("at least one provider is required");
        }
        Options effective = options == null ? Options.defaults() : options;
        Nodestone.ensureLoaded();

        StringBuilder config = new StringBuilder();
        config.append("{\"cache_dir\":")
                .append(Json.quote(cacheDir.toAbsolutePath().toString()))
                .append(",\"download_dir\":")
                .append(Json.quote(downloadDir.toAbsolutePath().toString()))
                .append(",\"providers\":[");
        for (int i = 0; i < providers.size(); i++) {
            if (i > 0) {
                config.append(',');
            }
            Provider provider = Objects.requireNonNull(providers.get(i), "providers[" + i + "]");
            config.append(provider.toJson());
        }
        config.append("],\"options\":").append(effective.toJson()).append('}');

        long handle = nativeCreate(config.toString());
        NodestoneClient client = new NodestoneClient(handle);
        client.uploadLimits = effective.uploadLimits();
        return client;
    }

    // -- manifest ---------------------------------------------------------

    /**
     * Fetches and verifies {@code latest.json}, replacing the cached state.
     *
     * @return the revision now in effect
     * @throws NodestoneException with {@link ErrorCode#NO_USABLE_SOURCE} when
     *         every source failed
     */
    public long refreshManifest() {
        long h = acquire();
        try {
            return nativeRefreshManifest(h);
        } finally {
            release();
        }
    }

    /** The revision currently cached locally, or -1 when nothing is cached. */
    public long localRevision() {
        long h = acquire();
        try {
            return nativeLocalRevision(h);
        } finally {
            release();
        }
    }

    // -- providers --------------------------------------------------------

    /**
     * Registers one more provider on this client.
     *
     * @param provider the provider to add
     * @throws IllegalArgumentException when {@code provider} is null
     * @throws NodestoneException with {@link ErrorCode#INVALID_ARGUMENT} when a
     *         provider with the same namespace is already registered
     */
    public void addProvider(Provider provider) {
        Objects.requireNonNull(provider, "provider");
        long h = acquire();
        try {
            nativeAddProvider(h, provider.toJson());
        } finally {
            release();
        }
    }

    /** The providers this client serves, in resolution order. */
    public List<Provider> providers() {
        long h = acquire();
        try {
            return decodeProviders(nativeProviderRecords(h));
        } finally {
            release();
        }
    }

    /**
     * The manifest revision cached for one namespace, or -1 when nothing is
     * cached.
     */
    public long providerRevision(String namespaceId) {
        Objects.requireNonNull(namespaceId, "namespaceId");
        long h = acquire();
        try {
            return nativeProviderRevision(h, namespaceId);
        } finally {
            release();
        }
    }

    // -- resolution -------------------------------------------------------

    /** Resolves an official URL to a torrent entry, or to an inline file. */
    public DeliveryResult getTorrentForUrl(String origUrl) {
        Objects.requireNonNull(origUrl, "origUrl");
        long h = acquire();
        try {
            return nativeGetTorrentForUrl(h, origUrl);
        } finally {
            release();
        }
    }

    /**
     * Resolves a 64-hex Target Hash from the current manifest.
     *
     * @param torrenthash the BitTorrent v2 info-hash
     * @param targetPath  where to write the file when the entry turns out to be
     *                    a raw file, or null to let the SDK decide
     */
    public DeliveryResult getTorrent(String torrenthash, String targetPath) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeGetTorrent(h, torrenthash, targetPath);
        } finally {
            release();
        }
    }

    /** {@link #getTorrent(String, String)} with the SDK-chosen destination. */
    public DeliveryResult getTorrent(String torrenthash) {
        return getTorrent(torrenthash, null);
    }

    /** Every torrent the manifest publishes, in manifest order. */
    public List<TorrentListing> listTorrents() {
        long h = acquire();
        try {
            return Collections.unmodifiableList(Arrays.asList(nativeListTorrents(h)));
        } finally {
            release();
        }
    }

    /**
     * Resolves an official URL or NSFID to its local path without downloading.
     *
     * <p>When {@code targetPath} is supplied it is the destination for a direct
     * file. A torrent entry resolves to its cached torrent metadata and a
     * non-null local path.
     */
    public String getFile(String origUrl) {
        return getFile(origUrl, null);
    }

    /** {@link #getFile(String)} with an explicit direct-file destination. */
    public String getFile(String origUrl, String targetPath) {
        Objects.requireNonNull(origUrl, "origUrl");
        long h = acquire();
        try {
            return nativeGetFile(h, origUrl, targetPath);
        } finally {
            release();
        }
    }

    /** Batch form of {@link #getFile(String)}. */
    public BatchResult getFiles(List<String> origUrls) {
        Objects.requireNonNull(origUrls, "origUrls");
        long h = acquire();
        try {
            return nativeGetFiles(h, origUrls.toArray(new String[0]));
        } finally {
            release();
        }
    }

    /** {@link #getFiles(List)} taking varargs, for the common literal case. */
    public BatchResult getFiles(String... origUrls) {
        Objects.requireNonNull(origUrls, "origUrls");
        return getFiles(Arrays.asList(origUrls));
    }

    // -- download ---------------------------------------------------------

    /**
     * Downloads a set of resolved files, grouped by torrent internally.
     *
     * @param requests  what to download
     * @param listener  progress sink; returning false cancels the call, or null
     *                  to ignore
     * @throws NodestoneException with {@link ErrorCode#CANCELLED} when the
     *         listener aborted, or the error returned by the core
     */
    public BatchResult downloadFiles(List<FileRequest> requests, ProgressListener listener) {
        Objects.requireNonNull(requests, "requests");
        long h = acquire();
        try {
            int count = requests.size();
            String[] identifiers = new String[count];
            String[] targets = new String[count];
            for (int i = 0; i < count; i++) {
                FileRequest request = Objects.requireNonNull(requests.get(i), "requests[" + i + "]");
                identifiers[i] = request.identifier();
                targets[i] = request.targetPath();
            }
            return nativeDownloadFiles(h, identifiers, targets, listener);
        } finally {
            release();
        }
    }

    /** {@link #downloadFiles(List, ProgressListener)} without progress reporting. */
    public BatchResult downloadFiles(List<FileRequest> requests) {
        return downloadFiles(requests, null);
    }

    /** Resolves and downloads every URL in one call. */
    public BatchResult fetchFiles(List<String> origUrls, ProgressListener listener) {
        Objects.requireNonNull(origUrls, "origUrls");
        long h = acquire();
        try {
            return nativeFetchFiles(h, origUrls.toArray(new String[0]), listener);
        } finally {
            release();
        }
    }

    /** {@link #fetchFiles(List, ProgressListener)} without progress reporting. */
    public BatchResult fetchFiles(List<String> origUrls) {
        return fetchFiles(origUrls, null);
    }

    // -- async ------------------------------------------------------------

    /**
     * Shared daemon pool for the {@code *Async} methods. Blocking native calls
     * run on a worker thread while the caller's thread stays free; the
     * returned future completes exceptionally with the same
     * {@link NodestoneException} the synchronous method throws.
     */
    private static final ExecutorService ASYNC_EXECUTOR = Executors.newCachedThreadPool(runnable -> {
        Thread thread = new Thread(runnable, "nodestone-async");
        thread.setDaemon(true);
        return thread;
    });

    private static <T> CompletableFuture<T> supplyAsync(Supplier<T> work) {
        return CompletableFuture.supplyAsync(work, ASYNC_EXECUTOR);
    }

    private static CompletableFuture<Void> runAsync(Runnable work) {
        return CompletableFuture.runAsync(work, ASYNC_EXECUTOR);
    }

    /** Async wrapper for {@link #refreshManifest()}. */
    public CompletableFuture<Long> refreshManifestAsync() {
        return supplyAsync(this::refreshManifest);
    }

    /** Async wrapper for {@link #getFile(String)}. */
    public CompletableFuture<String> getFileAsync(String origUrl) {
        return supplyAsync(() -> getFile(origUrl));
    }

    /** Async wrapper for {@link #getFile(String, String)}. */
    public CompletableFuture<String> getFileAsync(String origUrl, String targetPath) {
        return supplyAsync(() -> getFile(origUrl, targetPath));
    }

    /** Async wrapper for {@link #getFiles(List)}. */
    public CompletableFuture<BatchResult> getFilesAsync(List<String> origUrls) {
        return supplyAsync(() -> getFiles(origUrls));
    }

    /** Async wrapper for {@link #downloadFiles(List, ProgressListener)}. */
    public CompletableFuture<BatchResult> downloadFilesAsync(List<FileRequest> requests,
                                                             ProgressListener listener) {
        return supplyAsync(() -> downloadFiles(requests, listener));
    }

    /** Async wrapper for {@link #downloadFiles(List)}. */
    public CompletableFuture<BatchResult> downloadFilesAsync(List<FileRequest> requests) {
        return supplyAsync(() -> downloadFiles(requests));
    }

    /** Async wrapper for {@link #fetchFiles(List, ProgressListener)}. */
    public CompletableFuture<BatchResult> fetchFilesAsync(List<String> origUrls,
                                                          ProgressListener listener) {
        return supplyAsync(() -> fetchFiles(origUrls, listener));
    }

    /** Async wrapper for {@link #fetchFiles(List)}. */
    public CompletableFuture<BatchResult> fetchFilesAsync(List<String> origUrls) {
        return supplyAsync(() -> fetchFiles(origUrls));
    }

    /** Async wrapper for {@link #seedTorrent(String, String, String)}. */
    public CompletableFuture<String> seedTorrentAsync(String torrentFile, String savePath,
                                                      String contentPath) {
        return supplyAsync(() -> seedTorrent(torrentFile, savePath, contentPath));
    }

    /** Async wrapper for {@link #seedTorrent(String)}. */
    public CompletableFuture<String> seedTorrentAsync(String torrentFile) {
        return supplyAsync(() -> seedTorrent(torrentFile));
    }

    /** Async wrapper for {@link #seedDownloaded(String)}. */
    public CompletableFuture<String> seedDownloadedAsync(String torrenthash) {
        return supplyAsync(() -> seedDownloaded(torrenthash));
    }

    /** Async wrapper for {@link #planSeed(String)}. */
    public CompletableFuture<SeedPlan> planSeedAsync(String torrenthash) {
        return supplyAsync(() -> planSeed(torrenthash));
    }

    /** Async wrapper for {@link #seedStatus(String)}. */
    public CompletableFuture<SeedStatus> seedStatusAsync(String torrenthash) {
        return supplyAsync(() -> seedStatus(torrenthash));
    }

    /** Async wrapper for {@link #seedState(String)}. */
    public CompletableFuture<String> seedStateAsync(String torrenthash) {
        return supplyAsync(() -> seedState(torrenthash));
    }

    /** Async wrapper for {@link #pauseSeed(String)}. */
    public CompletableFuture<Void> pauseSeedAsync(String torrenthash) {
        return runAsync(() -> pauseSeed(torrenthash));
    }

    /** Async wrapper for {@link #resumeSeed(String)}. */
    public CompletableFuture<Void> resumeSeedAsync(String torrenthash) {
        return runAsync(() -> resumeSeed(torrenthash));
    }

    /** Async wrapper for {@link #stopSeed(String)}. */
    public CompletableFuture<Void> stopSeedAsync(String torrenthash) {
        return runAsync(() -> stopSeed(torrenthash));
    }

    /** Async wrapper for {@link #seedVersion(String, String)}. */
    public CompletableFuture<SeedVersionResult> seedVersionAsync(String versionJson,
                                                                 String seedDir) {
        return supplyAsync(() -> seedVersion(versionJson, seedDir));
    }

    // -- seeding ----------------------------------------------------------

    /**
     * Seeds a torrent whose payload is already on disk and returns its v2
     * info-hash.
     *
     * @param torrentFile the .torrent to serve, or a bare 64-hex Target Hash
     *                    naming an SDK-cached torrent
     * @param savePath    the payload directory, or null
     * @param contentPath the payload (file or directory), or null
     * @return the 64-hex v2 info-hash
     */
    public String seedTorrent(String torrentFile, String savePath, String contentPath) {
        Objects.requireNonNull(torrentFile, "torrentFile");
        long h = acquire();
        try {
            return nativeSeedTorrent(h, torrentFile, savePath, contentPath);
        } finally {
            release();
        }
    }

    /** {@link #seedTorrent(String, String, String)} with {@code savePath} only. */
    public String seedTorrent(String torrentFile, String savePath) {
        return seedTorrent(torrentFile, savePath, null);
    }

    /** {@link #seedTorrent(String, String, String)} without a target path; only valid for a hash already seeding in this session. */
    public String seedTorrent(String torrentFile) {
        return seedTorrent(torrentFile, null, null);
    }

    /**
     * Plans seeding a torrent already cached by a download, without starting a
     * session.
     *
     * @throws NodestoneException with {@link ErrorCode#NOT_FOUND} when no
     *         cached torrent exists for the hash
     */
    public SeedPlan planSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativePlanSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Seeds a torrent already cached by a download from the download directory. */
    public String seedDownloaded(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeSeedDownloaded(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Reads the live state of a seeded torrent. */
    public SeedStatus seedStatus(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeSeedStatus(h, torrenthash);
        } finally {
            release();
        }
    }

    /**
     * Reads the coarse state name of one seeded torrent.
     *
     * @param torrenthash the 64-hex v2 info-hash
     * @return one of {@code "checking"}, {@code "downloading"},
     *         {@code "seeding"}, {@code "finished"}, {@code "stalled"},
     *         {@code "error"} or {@code "unknown"}
     * @throws NodestoneException with {@link ErrorCode#TORRENT_UNAVAILABLE} when
     *         the hash is not in the seed session
     */
    public String seedState(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeSeedState(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Stops serving a seeded torrent without unloading it. */
    public void pauseSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativePauseSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Resumes a seed paused by {@link #pauseSeed(String)}. */
    public void resumeSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativeResumeSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /**
     * Advances one seeded torrent for up to 1000 ms and returns its status snapshot.
     *
     * @param torrenthash the 64-hex v2 info-hash
     * @return the current status; error/stalled are reflected in state()
     * @throws NodestoneException with {@link ErrorCode#TORRENT_UNAVAILABLE} when
     *         the hash is not known
     */
    public SeedStatus serviceSeed(String torrenthash) {
        return serviceSeed(torrenthash, 1000);
    }

    /** Serves a seed for up to {@code runForMs} milliseconds, then snapshots it. */
    public SeedStatus serviceSeed(String torrenthash, int runForMs) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeServiceSeed(h, torrenthash, runForMs);
        } finally {
            release();
        }
    }

    /** Stops seeding a torrent and removes it from the session. */
    public void stopSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativeStopSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Seeds every file of one manifest version out of a local payload. */
    public SeedVersionResult seedVersion(String versionJson, String seedDir,
                                         boolean fetchMissingMetadata) {
        return seedVersion(versionJson, seedDir, null, null, fetchMissingMetadata);
    }

    /**
     * Seeds every file of one manifest version out of a local payload.
     *
     * <p>The assets and libraries directories are optional overrides for
     * metadata files that are not stored below the version directory. A null
     * value keeps the native lookup behaviour (the version's game directory,
     * then its parent).
     */
    public SeedVersionResult seedVersion(String versionJson, String seedDir,
                                         String assetsDir, String librariesDir,
                                         boolean fetchMissingMetadata) {
        Objects.requireNonNull(versionJson, "versionJson");
        long h = acquire();
        try {
            return nativeSeedVersion(h, versionJson, seedDir, assetsDir, librariesDir,
                    fetchMissingMetadata);
        } finally {
            release();
        }
    }

    /** {@link #seedVersion(String, String, boolean)} without metadata fetching. */
    public SeedVersionResult seedVersion(String versionJson, String seedDir) {
        return seedVersion(versionJson, seedDir, false);
    }

    /**
     * {@link #seedVersion(String, String, String, String, boolean)} without
     * metadata fetching.
     */
    public SeedVersionResult seedVersion(String versionJson, String seedDir,
                                         String assetsDir, String librariesDir) {
        return seedVersion(versionJson, seedDir, assetsDir, librariesDir, false);
    }

    // -- housekeeping -----------------------------------------------------

    /** Removes cached torrents that are no longer published. */
    public void prune() {
        long h = acquire();
        try {
            nativePrune(h);
        } finally {
            release();
        }
    }

    /** Bytes currently occupied by the SDK's state directory. */
    public long cacheSize() {
        long h = acquire();
        try {
            return nativeCacheSize(h);
        } finally {
            release();
        }
    }

    /** A human-readable diagnostic snapshot. */
    public String diagnostics() {
        long h = acquire();
        try {
            return nativeDiagnostics(h);
        } finally {
            release();
        }
    }

    /** Stops the native session; use {@link #close()} to release the handle. */
    public void shutdown() {
        long h = acquire();
        try {
            nativeShutdown(h);
        } finally {
            release();
        }
    }

    /**
     * Installs a persistent diagnostic sink, or removes it with null.
     *
     * <p>The listener receives every log event emitted by this client from the
     * moment it is registered, including events emitted by engine or
     * background threads outside any Java call, until it is replaced, cleared
     * with null, or the client is closed. It may be invoked on any thread that
     * emits a log event; implementations must be thread-safe and must not call
     * back into the client (including {@link #close()}) or block. Exceptions
     * thrown by the listener are discarded.
     */
    public void setLogListener(LogListener listener) {
        long h = acquire();
        try {
            nativeSetLogCallback(h, listener);
        } finally {
            release();
        }
    }

    /**
     * Closes the client.
     *
     * <p>Idempotent. Cancels in-flight operations through the native cancel
     * handles, then calls {@code nodestone_client_close} once the last in-flight call
     * has returned. A call already inside native code is interrupted rather than
     * left to run to completion. Do not call this from a progress or log
     * listener: waiting for the current call to unwind there would deadlock.
     */
    @Override
    public void close() {
        long toCancel;
        synchronized (lifecycle) {
            if (closeRequested) {
                return;
            }
            closeRequested = true;
            if (handle == 0) {
                return;
            }
            toCancel = handle;
            // Hold a lease so the handle cannot be destroyed before cancel-all
            // returns, even if every other in-flight call finishes meanwhile.
            inFlight++;
        }
        try {
            nativeCancelAll(toCancel);
        } finally {
            release();
        }
    }

    /** True once {@link #close()} has been called. */
    public boolean isClosed() {
        synchronized (lifecycle) {
            return closeRequested;
        }
    }

    /**
     * Registers a native call and returns the handle it may use.
     *
     * <p>The in-flight count is what makes {@code close()} safe to call from
     * another thread: the handle is never freed while a call is inside it.
     */
    private long acquire() {
        synchronized (lifecycle) {
            if (closeRequested || handle == 0) {
                throw new IllegalStateException("this NodestoneClient has been closed");
            }
            inFlight++;
            return handle;
        }
    }

    /** Unregisters a native call, freeing the handle if {@code close()} was waiting. */
    private void release() {
        long toFree = 0;
        synchronized (lifecycle) {
            inFlight--;
            if (inFlight == 0 && closeRequested && handle != 0) {
                toFree = handle;
                handle = 0;
            }
        }
        if (toFree != 0) {
            nativeDestroy(toFree);
        }
    }

    // -- upload budget and policy ----------------------------------------

    /** Applies an upload budget to the running session. */
    public void setUploadLimits(UploadLimits limits) {
        Objects.requireNonNull(limits, "limits");
        long h = acquire();
        try {
            nativeSetUploadLimits(h, limits.rateLimit(), limits.dailyLimit());
            uploadLimits = limits;
        } finally {
            release();
        }
    }

    /** The upload limits currently in force, as last configured or applied. */
    public UploadLimits uploadLimits() {
        long h = acquire();
        try {
            return uploadLimits;
        } finally {
            release();
        }
    }

    /** Payload bytes uploaded during the current UTC day, across all torrents. */
    public long uploadedToday() {
        long h = acquire();
        try {
            return nativeUploadedToday(h);
        } finally {
            release();
        }
    }

    /**
     * Payload bytes still allowed today, or -1 when no daily limit is set.
     * Returns 0 once the budget is spent.
     */
    public long remainingDailyUpload() {
        long h = acquire();
        try {
            long dailyLimit = uploadLimits.dailyLimit();
            if (dailyLimit == 0) {
                return -1;
            }
            long uploaded = nativeUploadedToday(h);
            return Math.max(0, dailyLimit - uploaded);
        } finally {
            release();
        }
    }

    /** Applies an upload behaviour policy to the running session. */
    public void setUploadPolicy(UploadPolicy policy) {
        Objects.requireNonNull(policy, "policy");
        long h = acquire();
        try {
            nativeSetUploadPolicy(h, policy.seedOnMetered(), policy.uploadWhileDownloading(),
                    policy.detectNetworkCost());
        } finally {
            release();
        }
    }

    /** The upload behaviour policy currently in force. */
    public UploadPolicy uploadPolicy() {
        long h = acquire();
        try {
            return nativeUploadPolicy(h);
        } finally {
            release();
        }
    }

    /** The current network cost classification: {@code unknown}, {@code unmetered} or {@code metered}. */
    public String networkCost() {
        long h = acquire();
        try {
            return nativeNetworkCost(h);
        } finally {
            release();
        }
    }

    /** Sets the network cost classification: {@code unknown}, {@code unmetered} or {@code metered}. */
    public void setNetworkCost(String networkCost) {
        Objects.requireNonNull(networkCost, "networkCost");
        long h = acquire();
        try {
            nativeSetNetworkCost(h, networkCost);
        } finally {
            release();
        }
    }

    // -- options ----------------------------------------------------------

    /**
     * Reconfigures the running client. Unset option fields keep their current
     * values; zero, null and {@code TriState.DEFAULT} are treated as unset.
     */
    public void setOptions(Options options) {
        if (options == null) {
            return;
        }
        long h = acquire();
        try {
            nativeSetOptions(h, options.toJson());
            if (options.hasUploadLimits()) {
                uploadLimits = options.uploadLimits();
            }
        } finally {
            release();
        }
    }

    /**
     * Applies a download rate limit in bytes per second for libtorrent peer and
     * web-seed traffic. 0 means unlimited.
     */
    public void setDownloadRateLimit(long bytesPerSecond) {
        if (bytesPerSecond < 0) {
            throw new IllegalArgumentException("bytesPerSecond must not be negative");
        }
        long h = acquire();
        try {
            nativeSetDownloadRateLimit(h, bytesPerSecond);
        } finally {
            release();
        }
    }

    /**
     * Sets the per-client web-seed connection budget (the SDK's "download
     * threads"). 0 selects the default of 64.
     */
    public void setDownloadThreads(int threads) {
        if (threads < 0) {
            throw new IllegalArgumentException("threads must not be negative");
        }
        long h = acquire();
        try {
            nativeSetDownloadThreads(h, threads);
        } finally {
            release();
        }
    }

    /** Enables or disables libtorrent peer connections in the running session. */
    public void setPeersEnabled(boolean enabled) {
        long h = acquire();
        try {
            nativeSetPeersEnabled(h, enabled);
        } finally {
            release();
        }
    }

    /** Enables or disables libtorrent web seeds in the running session. */
    public void setWebSeedsEnabled(boolean enabled) {
        long h = acquire();
        try {
            nativeSetWebSeedsEnabled(h, enabled);
        } finally {
            release();
        }
    }

    /** Enables or disables tracker announces and scrapes in the running session. */
    public void setTrackersEnabled(boolean enabled) {
        long h = acquire();
        try {
            nativeSetTrackersEnabled(h, enabled);
        } finally {
            release();
        }
    }

    /** The client's effective settings as a JSON object string. */
    public String optionsJson() {
        long h = acquire();
        try {
            return nativeOptionsJson(h);
        } finally {
            release();
        }
    }

    // -- native -----------------------------------------------------------

    private static native long nativeCreate(String configJson);

    private static native void nativeDestroy(long handle);

    private static native void nativeCancelAll(long handle);

    private static native long nativeRefreshManifest(long handle);

    private static native long nativeLocalRevision(long handle);

    private static native DeliveryResult nativeGetTorrentForUrl(long handle, String origUrl);

    private static native DeliveryResult nativeGetTorrent(long handle, String torrenthash,
                                                          String targetPath);

    private static native TorrentListing[] nativeListTorrents(long handle);

    private static native String nativeGetFile(long handle, String origUrl, String targetPath);

    private static native BatchResult nativeGetFiles(long handle, String[] origUrls);

    private static native BatchResult nativeDownloadFiles(long handle, String[] identifiers,
                                                          String[] targetPaths,
                                                          ProgressListener listener);

    private static native BatchResult nativeFetchFiles(long handle, String[] origUrls,
                                                       ProgressListener listener);

    private static native String nativeSeedTorrent(long handle, String torrentFile,
                                                   String savePath, String contentPath);

    private static native SeedPlan nativePlanSeed(long handle, String torrenthash);

    private static native String nativeSeedDownloaded(long handle, String torrenthash);

    private static native SeedStatus nativeSeedStatus(long handle, String torrenthash);

    private static native String nativeSeedState(long handle, String torrenthash);

    private static native void nativePauseSeed(long handle, String torrenthash);

    private static native void nativeResumeSeed(long handle, String torrenthash);

    private static native SeedStatus nativeServiceSeed(long handle, String torrenthash,
                                                       int runForMs);

    private static native void nativeStopSeed(long handle, String torrenthash);

    private static native SeedVersionResult nativeSeedVersion(long handle, String versionJson,
                                                              String seedDir,
                                                              String assetsDir,
                                                              String librariesDir,
                                                              boolean fetchMissingMetadata);

    private static native long nativeCacheSize(long handle);

    private static native void nativePrune(long handle);

    private static native String nativeDiagnostics(long handle);

    private static native void nativeShutdown(long handle);

    private static native void nativeSetLogCallback(long handle, LogListener listener);

    private static native void nativeAddProvider(long handle, String providerJson);

    /*
     * One record per provider, flattened: {namespaceId, legacy flag ("1"/"0"),
     * urlCount, urls..., keys...}.
     */
    private static native String[][] nativeProviderRecords(long handle);

    private static native long nativeProviderRevision(long handle, String namespaceId);

    private static native void nativeSetUploadLimits(long handle, long rateLimit,
                                                     long dailyLimit);

    private static native long nativeUploadedToday(long handle);

    private static native void nativeSetUploadPolicy(long handle, boolean seedOnMetered,
                                                     boolean uploadWhileDownloading,
                                                     boolean detectNetworkCost);

    private static native UploadPolicy nativeUploadPolicy(long handle);

    private static native String nativeNetworkCost(long handle);

    private static native void nativeSetNetworkCost(long handle, String networkCost);

    private static native void nativeSetOptions(long handle, String optionsJson);

    private static native String nativeOptionsJson(long handle);

    private static native void nativeSetDownloadRateLimit(long handle, long bytesPerSecond);

    private static native void nativeSetDownloadThreads(long handle, int threads);

    private static native void nativeSetPeersEnabled(long handle, boolean enabled);

    private static native void nativeSetWebSeedsEnabled(long handle, boolean enabled);

    private static native void nativeSetTrackersEnabled(long handle, boolean enabled);

    // -- private helpers --------------------------------------------------

    /** Rebuilds {@link Provider} objects from {@link #nativeProviderRecords(long)}. */
    private static List<Provider> decodeProviders(String[][] records) {
        List<Provider> providers = new ArrayList<>(records.length);
        for (String[] record : records) {
            String namespaceId = record[0];
            boolean legacy = "1".equals(record[1]);
            int urlCount = Integer.parseInt(record[2]);
            List<String> urls = Arrays.asList(record).subList(3, 3 + urlCount);
            List<String> keys = Arrays.asList(record).subList(3 + urlCount, record.length);
            providers.add(new Provider(namespaceId, urls, keys, legacy));
        }
        return Collections.unmodifiableList(providers);
    }
}
